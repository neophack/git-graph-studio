//! Thread-safe RFC 6265 Cookie Jar for `fetch`, `http(s).request`, and `http2`.
//!
//! Stores `Set-Cookie` headers across responses and redirect hops, and attaches matching
//! `Cookie` headers to outgoing requests according to Domain, Path, Secure, Max-Age, and
//! Expires rules.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime};

use cookie::Cookie;
use url::Url;

#[derive(Clone, Debug)]
struct StoredCookie {
    name: String,
    value: String,
    domain: String,
    host_only: bool,
    path: String,
    secure: bool,
    expires_at: Option<SystemTime>,
    creation_order: u64,
}

#[derive(Default)]
struct JarState {
    /// Keyed by `(domain, path, name)` so updates replace the exact matching cookie.
    cookies: HashMap<(String, String, String), StoredCookie>,
    seq: u64,
}

static GLOBAL_JAR: OnceLock<Mutex<JarState>> = OnceLock::new();

fn jar() -> &'static Mutex<JarState> {
    GLOBAL_JAR.get_or_init(|| Mutex::new(JarState::default()))
}

/// Parse and store all `Set-Cookie` header values received from `request_url`.
pub(crate) fn store_from_headers<'a, I>(request_url: &Url, set_cookie_values: I)
where
    I: IntoIterator<Item = &'a str>,
{
    let Some(req_host) = request_url.host_str().map(|h| h.to_ascii_lowercase()) else {
        return;
    };
    let req_path = default_cookie_path(request_url.path());
    let now = SystemTime::now();

    let mut state = jar().lock().unwrap();
    for raw in set_cookie_values {
        let Ok(parsed) = Cookie::parse(raw) else {
            continue;
        };
        let name = parsed.name().to_owned();
        if name.is_empty() {
            continue;
        }
        let value = parsed.value().to_owned();

        let (domain, host_only) = match parsed.domain() {
            Some(d) if !d.is_empty() => {
                let normalized = d.trim_start_matches('.').to_ascii_lowercase();
                if !domain_matches(&req_host, &normalized) {
                    continue;
                }
                (normalized, false)
            }
            _ => (req_host.clone(), true),
        };

        let path = match parsed.path() {
            Some(p) if p.starts_with('/') => p.to_owned(),
            _ => req_path.clone(),
        };

        // RFC 6265 §5.3: Max-Age takes precedence over Expires.
        let expires_at = if let Some(max_age) = parsed.max_age() {
            if max_age.is_negative() || max_age.is_zero() {
                state.cookies.remove(&(domain, path, name));
                continue;
            }
            let secs = max_age.whole_seconds().max(0) as u64;
            Some(now + Duration::from_secs(secs))
        } else if let Some(exp) = parsed.expires_datetime() {
            let ts = exp.unix_timestamp();
            let sys = if ts >= 0 {
                SystemTime::UNIX_EPOCH + Duration::from_secs(ts as u64)
            } else {
                SystemTime::UNIX_EPOCH
            };
            if sys <= now {
                state.cookies.remove(&(domain, path, name));
                continue;
            }
            Some(sys)
        } else {
            None
        };

        state.seq += 1;
        let seq = state.seq;
        let key = (domain.clone(), path.clone(), name.clone());
        state.cookies.insert(
            key,
            StoredCookie {
                name,
                value,
                domain,
                host_only,
                path,
                secure: parsed.secure().unwrap_or(false),
                expires_at,
                creation_order: seq,
            },
        );
    }
}

/// Build the `Cookie` header value for `request_url`, merging any caller-supplied `Cookie`
/// headers (caller-supplied pairs take precedence for identical cookie names).
pub(crate) fn cookie_header_for(request_url: &Url, explicit_cookies: &[String]) -> Option<String> {
    let req_host = request_url.host_str().map(|h| h.to_ascii_lowercase())?;
    let req_path = if request_url.path().is_empty() {
        "/"
    } else {
        request_url.path()
    };
    let is_secure = request_url.scheme().eq_ignore_ascii_case("https");
    let now = SystemTime::now();

    let mut matched: Vec<StoredCookie> = {
        let mut state = jar().lock().unwrap();
        state
            .cookies
            .retain(|_, c| c.expires_at.map_or(true, |exp| exp > now));
        state
            .cookies
            .values()
            .filter(|c| {
                let host_ok = if c.host_only {
                    req_host == c.domain
                } else {
                    domain_matches(&req_host, &c.domain)
                };
                host_ok && path_matches(req_path, &c.path) && (!c.secure || is_secure)
            })
            .cloned()
            .collect()
    };

    // RFC 6265 §5.4: longer paths first, then earlier creation order.
    matched.sort_by(|a, b| {
        b.path
            .len()
            .cmp(&a.path.len())
            .then_with(|| a.creation_order.cmp(&b.creation_order))
    });

    let mut explicit_names = Vec::new();
    let mut pairs = Vec::new();
    for raw in explicit_cookies {
        for part in raw.split(';') {
            let trimmed = part.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Some((k, _)) = trimmed.split_once('=') {
                explicit_names.push(k.trim().to_owned());
            }
            pairs.push(trimmed.to_owned());
        }
    }

    for cookie in matched {
        if !explicit_names.iter().any(|n| n == &cookie.name) {
            pairs.push(format!("{}={}", cookie.name, cookie.value));
        }
    }

    if pairs.is_empty() {
        None
    } else {
        Some(pairs.join("; "))
    }
}

fn domain_matches(host: &str, domain: &str) -> bool {
    if host == domain {
        return true;
    }
    if host.len() > domain.len() && host.ends_with(domain) {
        let prefix_end = host.len() - domain.len();
        if host.as_bytes()[prefix_end - 1] == b'.' {
            // Do not domain-match raw IPv4/IPv6 addresses.
            return host.parse::<std::net::IpAddr>().is_err();
        }
    }
    false
}

fn path_matches(req_path: &str, cookie_path: &str) -> bool {
    if req_path == cookie_path {
        return true;
    }
    if req_path.starts_with(cookie_path) {
        return cookie_path.ends_with('/')
            || req_path.as_bytes().get(cookie_path.len()) == Some(&b'/');
    }
    false
}

fn default_cookie_path(uri_path: &str) -> String {
    if uri_path.is_empty() || !uri_path.starts_with('/') {
        return "/".to_owned();
    }
    if uri_path == "/" {
        return "/".to_owned();
    }
    match uri_path.rfind('/') {
        Some(0) | None => "/".to_owned(),
        Some(idx) => uri_path[..idx].to_owned(),
    }
}
