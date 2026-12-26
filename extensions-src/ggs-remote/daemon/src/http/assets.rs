//! The instance-backed routes (docs/ggs-remote-plan.md §7.3, §10.2, §12.2): the remote
//! workbench's files under `/w/<inst>/v/<ver>/…` (cached, immutable when hashed), installed
//! packages' files under `/w/<inst>/ggs/<tok>/…` (the resource token stands in for the cookie
//! a sandboxed iframe cannot send), and one-time downloads.

use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::Response;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use super::pages::accepts_br;
use super::{safe_rel_path, session_of};
use crate::cache::{brotli, compressible, unbrotli, Entry};
use crate::control_msg::{AssetKind, ToInstance};
use crate::state::Daemon;

pub const FETCH_TIMEOUT: Duration = Duration::from_secs(30);
pub const MAX_ASSET: usize = 64 << 20;

pub struct Fetched {
    pub status: u16,
    pub content_type: String,
    pub etag: String,
    pub body: Vec<u8>,
}

/// Ask an instance for one file over the control channel and collect the chunks.
pub async fn fetch_from_instance(
    daemon: &Arc<Daemon>,
    instance: &str,
    kind: AssetKind,
    path: &str,
) -> Result<Fetched, StatusCode> {
    let (req, mut rx) = daemon
        .registry
        .open_request(instance)
        .ok_or(StatusCode::NOT_FOUND)?;
    if !daemon.registry.send(
        instance,
        ToInstance::FetchAsset {
            req,
            kind,
            path: path.to_owned(),
        },
    ) {
        daemon.registry.cancel_request(instance, req);
        return Err(StatusCode::BAD_GATEWAY);
    }
    let collect = async {
        let mut out: Option<Fetched> = None;
        while let Some(chunk) = rx.recv().await {
            let fetched = out.get_or_insert_with(|| Fetched {
                status: chunk.status,
                content_type: chunk.content_type.clone(),
                etag: chunk.etag.clone(),
                body: Vec::new(),
            });
            if fetched.body.len() + chunk.body.len() > MAX_ASSET {
                return Err(StatusCode::PAYLOAD_TOO_LARGE);
            }
            fetched.body.extend_from_slice(&chunk.body);
            if chunk.done {
                break;
            }
        }
        out.ok_or(StatusCode::BAD_GATEWAY)
    };
    let result = match tokio::time::timeout(FETCH_TIMEOUT, collect).await {
        Ok(result) => result,
        Err(_) => Err(StatusCode::GATEWAY_TIMEOUT),
    };
    if result.is_err() {
        // Every early exit — the oversize bail, the silence, the instance gone mid-answer
        // — leaves the registry's pending entry behind (a successful `done` chunk clears
        // its own), and one lingered per failure until the instance detached.
        daemon.registry.cancel_request(instance, req);
    }
    result
}

/// Files whose names carry a content hash never change: cache them for a year — the
/// remote build's and the desktop build's (`main/assets/…`, the replica's stylesheets).
fn immutable(path: &str) -> bool {
    let path = path.strip_prefix("main/").unwrap_or(path);
    path.starts_with("assets/")
        && path
            .rsplit('/')
            .next()
            .is_some_and(|name| name.contains('-'))
}

pub async fn app_asset(
    State(daemon): State<Arc<Daemon>>,
    headers: HeaderMap,
    Path((inst, ver, path)): Path<(String, String, String)>,
) -> Response {
    let base = super::base_path(&headers);
    if session_of(&daemon, &headers).is_none() {
        // A lapsed session on the shell's own navigation goes to the login (2026-10-16, the
        // owner's direction: Safari 打开 remote 直接下载了): the bare 401 this used to answer
        // — no Content-Type, empty body — is what Safari saved as a zero-byte `remote.html`.
        if super::wants_document(&headers) {
            return super::redirect(&format!("{base}login"));
        }
        return super::error(StatusCode::UNAUTHORIZED, "session required");
    }
    let document = super::wants_document(&headers);
    let Some(path) = safe_rel_path(&path) else {
        return super::error(StatusCode::NOT_FOUND, "not found");
    };
    // A navigation whose window is gone — or upgraded under it — lands on the picker, whose
    // rows carry what is running now; a loaded page's fetches keep reading the status code.
    let gone = |status: StatusCode| {
        if document {
            super::redirect(&format!("{base}windows"))
        } else {
            super::error(status, "no such window")
        }
    };
    match daemon.registry.version_of(&inst) {
        None => return gone(StatusCode::NOT_FOUND),
        // The window was upgraded under an open tab (§6.6): a 409 tells the page to reload.
        Some(running) if running != ver => return gone(StatusCode::CONFLICT),
        _ => {}
    }
    // Only content-hashed files are cached: their names change whenever their bytes do.
    // Everything else (remote.html, sw.js, the theme and icon files) is asked of the instance
    // on every load — a rebuild reinstalled under the same version number (0.1.10 → 0.1.10)
    // must reach the browser, and a version-keyed copy of remote.html kept naming the old
    // build's scripts forever (2026-10-12: a reinstalled phone shell never appeared).
    let cacheable = immutable(&path);
    let key = format!("{inst}|{ver}|{path}");
    let cached = if cacheable {
        daemon.cache.fetch(&key).await
    } else {
        None
    };
    let entry = match cached {
        Some(entry) => entry,
        None => {
            let fetched = match fetch_from_instance(&daemon, &inst, AssetKind::App, &path).await {
                Ok(f) if f.status == 200 => f,
                Ok(f) => {
                    let status = StatusCode::from_u16(f.status).unwrap_or(StatusCode::NOT_FOUND);
                    return if document {
                        super::error_page(status, "the window did not serve this file")
                    } else {
                        super::error(status, "the window did not serve this file")
                    };
                }
                Err(status) => {
                    return if document {
                        super::error_page(status, "the window did not answer in time")
                    } else {
                        super::error(status, "the window did not answer in time")
                    };
                }
            };
            let etag = if fetched.etag.is_empty() {
                format!(
                    "\"{}\"",
                    &crate::util::hex(&crate::util::sha256(&fetched.body))[..16]
                )
            } else {
                fetched.etag.clone()
            };
            let content_type = if fetched.content_type.is_empty() {
                mime_guess::from_path(&path)
                    .first_or_octet_stream()
                    .to_string()
            } else {
                fetched.content_type.clone()
            };
            let br = compressible(&content_type);
            let body = fetched.body;
            let body = if br {
                tokio::task::spawn_blocking(move || brotli(&body))
                    .await
                    .unwrap_or_default()
            } else {
                body
            };
            let entry = Entry {
                content_type,
                etag,
                body,
                br,
            };
            if cacheable {
                daemon.cache.store(&key, entry.clone()).await;
            }
            entry
        }
    };
    let cache_control = if immutable(&path) {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };
    respond(&headers, &daemon, &key, entry, cache_control).await
}

async fn respond(
    headers: &HeaderMap,
    daemon: &Arc<Daemon>,
    key: &str,
    entry: Entry,
    cache_control: &str,
) -> Response {
    if headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|tag| tag == entry.etag)
    {
        return Response::builder()
            .status(StatusCode::NOT_MODIFIED)
            .header(header::ETAG, &entry.etag)
            .header(header::CACHE_CONTROL, cache_control)
            .body(Body::empty())
            .expect("valid 304");
    }
    let mut builder = Response::builder()
        .header(header::CONTENT_TYPE, &entry.content_type)
        .header(header::ETAG, &entry.etag)
        .header(header::CACHE_CONTROL, cache_control)
        .header(header::VARY, "accept-encoding");
    let body = if entry.br && accepts_br(headers) {
        builder = builder.header(header::CONTENT_ENCODING, "br");
        entry.body
    } else if entry.br {
        let packed = entry.body;
        let inflated = match tokio::task::spawn_blocking(move || unbrotli(&packed)).await {
            Ok(Some(body)) => body,
            _ => {
                daemon.cache.evict(key).await;
                return super::error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "a cached asset failed to decompress — reload",
                );
            }
        };
        if accepts_gzip(headers) && inflated.len() >= 512 {
            let raw = inflated.clone();
            if let Ok(Some(gz)) = tokio::task::spawn_blocking(move || gzip_encode(&raw)).await {
                builder = builder.header(header::CONTENT_ENCODING, "gzip");
                gz
            } else {
                inflated
            }
        } else {
            inflated
        }
    } else {
        entry.body
    };
    builder
        .body(Body::from(body))
        .expect("valid asset response")
}

fn accepts_gzip(headers: &HeaderMap) -> bool {
    headers
        .get(header::ACCEPT_ENCODING)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.split(',').any(|p| p.trim().starts_with("gzip")))
}

fn gzip_encode(bytes: &[u8]) -> Option<Vec<u8>> {
    use std::io::Write;
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::new(5));
    enc.write_all(bytes).ok()?;
    let out = enc.finish().ok()?;
    (out.len() < bytes.len()).then_some(out)
}

fn etag_matches(headers: &HeaderMap, etag: &str) -> bool {
    !etag.is_empty()
        && headers
            .get(header::IF_NONE_MATCH)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|tag| tag == etag)
}

/// Apply `br` or `gzip` compression based on `Accept-Encoding`.
async fn encode_body(
    headers: &HeaderMap,
    content_type: &str,
    body: Vec<u8>,
) -> (Vec<u8>, Option<&'static str>) {
    if !compressible(content_type) || body.len() < 512 {
        return (body, None);
    }
    if accepts_br(headers) {
        let raw = body.clone();
        if let Ok(packed) = tokio::task::spawn_blocking(move || brotli(&raw)).await {
            if packed.len() < body.len() {
                return (packed, Some("br"));
            }
        }
    } else if accepts_gzip(headers) {
        let raw = body.clone();
        if let Ok(Some(packed)) = tokio::task::spawn_blocking(move || gzip_encode(&raw)).await {
            return (packed, Some("gzip"));
        }
    }
    (body, None)
}

/// `/sw.js` (§10.2): the Service Worker comes from the remote build of whichever instance is
/// up; served at the root so its scope covers the base path. Session-gated.
pub async fn service_worker(State(daemon): State<Arc<Daemon>>, headers: HeaderMap) -> Response {
    if super::session_of(&daemon, &headers).is_none() {
        return super::error(StatusCode::UNAUTHORIZED, "session required");
    }
    let Some(first) = daemon.registry.snapshot().into_iter().next() else {
        return super::error(StatusCode::NOT_FOUND, "no window is running");
    };
    match fetch_from_instance(&daemon, &first.id, AssetKind::App, "sw.js").await {
        Ok(f) if f.status == 200 => {
            if etag_matches(&headers, &f.etag) {
                return Response::builder()
                    .status(StatusCode::NOT_MODIFIED)
                    .header(header::ETAG, &f.etag)
                    .header(header::CACHE_CONTROL, "no-cache")
                    .body(Body::empty())
                    .expect("valid sw 304");
            }
            let base = super::base_path(&headers);
            let (body, enc) = encode_body(&headers, "text/javascript; charset=utf-8", f.body).await;
            let mut builder = Response::builder()
                .header(header::CONTENT_TYPE, "text/javascript; charset=utf-8")
                .header(header::CACHE_CONTROL, "no-cache")
                .header(header::VARY, "accept-encoding")
                .header("service-worker-allowed", base);
            if !f.etag.is_empty() {
                builder = builder.header(header::ETAG, &f.etag);
            }
            if let Some(encoding) = enc {
                builder = builder.header(header::CONTENT_ENCODING, encoding);
            }
            builder.body(Body::from(body)).expect("valid sw response")
        }
        Ok(f) => super::error(
            StatusCode::from_u16(f.status).unwrap_or(StatusCode::NOT_FOUND),
            "the window did not serve this file",
        ),
        Err(status) => super::error(status, "the window did not answer in time"),
    }
}

/// Normalize an extension asset path: reject leading `/`, backslashes, NUL bytes, and
/// `.` / `..` segments, while collapsing benign interior `//` (matching desktop `ggs://`
/// serving when an extension concatenates `${baseUrl}/path` onto a trailing-slash base).
fn normalize_ext_rel_path(path: &str) -> Option<String> {
    if path.is_empty() || path.starts_with('/') || path.contains('\\') || path.contains('\0') {
        return None;
    }
    let mut parts = Vec::new();
    for seg in path.split('/') {
        if seg.is_empty() {
            continue;
        }
        if seg == ".." || seg == "." {
            return None;
        }
        parts.push(seg);
    }
    if parts.is_empty() {
        return None;
    }
    Some(parts.join("/"))
}

/// An installed package's file for a sandboxed page (§12.2): the resource token is the
/// credential, and the answer allows any origin — an opaque-origin frame's module scripts
/// load CORS-checked.
pub async fn ext_asset(
    State(daemon): State<Arc<Daemon>>,
    Path((inst, tok, path)): Path<(String, String, String)>,
    headers: HeaderMap,
) -> Response {
    if !daemon.check_resource_token(&tok, &inst) {
        return super::error(StatusCode::NOT_FOUND, "not found");
    }
    let Some(path) = normalize_ext_rel_path(&path) else {
        return super::error(StatusCode::NOT_FOUND, "not found");
    };
    let fetched = match fetch_from_instance(&daemon, &inst, AssetKind::Ext, &path).await {
        Ok(f) => f,
        Err(status) => return super::error(status, "the window did not answer in time"),
    };
    if fetched.status == 200 && etag_matches(&headers, &fetched.etag) {
        return Response::builder()
            .status(StatusCode::NOT_MODIFIED)
            .header(header::ETAG, &fetched.etag)
            .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
            .header(header::CACHE_CONTROL, "private, max-age=300")
            .body(Body::empty())
            .expect("valid ext 304");
    }
    let base = format!("/w/{inst}/ggs/{tok}/");
    let mut raw_body = fetched.body;
    if fetched.content_type.starts_with("text/html") {
        raw_body = rewrite_ggs_urls(&String::from_utf8_lossy(&raw_body), &base).into_bytes();
    }
    let (body, enc) = encode_body(&headers, &fetched.content_type, raw_body).await;
    let mut builder = Response::builder()
        .status(StatusCode::from_u16(fetched.status).unwrap_or(StatusCode::OK))
        .header(header::CONTENT_TYPE, fetched.content_type)
        .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
        .header(header::VARY, "accept-encoding")
        .header(header::CACHE_CONTROL, "private, max-age=300");
    if !fetched.etag.is_empty() {
        builder = builder.header(header::ETAG, &fetched.etag);
    }
    if let Some(encoding) = enc {
        builder = builder.header(header::CONTENT_ENCODING, encoding);
    }
    builder.body(Body::from(body)).expect("valid ext response")
}

/// The pages a package serves address their own files as `ggs://localhost/…` and allow the
/// `ggs:` scheme in their CSP; remotely both become the token path on this origin (§12.2).
/// The extension host frame's document (`ext-host.html`) is an app asset whose build spells
/// its hashed scripts as root-absolute `/assets/…` — correct under the desktop's `ggs://`
/// origin, wrong under this origin's `/w/<inst>/ggs/<tok>/` path, where they would fall out
/// of the token route and 404 at the root (no frame extension would ever activate). The
/// same rewrite folds those references onto the token path too.
pub fn rewrite_ggs_urls(html: &str, base: &str) -> String {
    html.replace("ggs://localhost/", base)
        .replace("http://ggs.localhost/", base)
        .replace(" ggs: ", " 'self' ")
        .replace(" ggs:;", " 'self';")
        .replace("=\"/assets/", &format!("=\"{base}assets/"))
        .replace("='/assets/", &format!("='{base}assets/"))
}

pub async fn download(
    State(daemon): State<Arc<Daemon>>,
    Path(inst): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    // A one-time ticket's failure answers a page a browser can show — a download URL is a
    // navigation too, and a bare typeless status is what Safari saves as an empty file.
    let fail = |status: StatusCode| super::error_page(status, "this download link expired");
    let Some(ticket) = query
        .get("t")
        .and_then(|t| daemon.tickets.lock().unwrap().take_download(t))
    else {
        return fail(StatusCode::NOT_FOUND);
    };
    if ticket.instance != inst || !daemon.session_valid(&ticket.token_hash) {
        return fail(StatusCode::NOT_FOUND);
    }
    let Some((req, mut rx)) = daemon.registry.open_request(&inst) else {
        return fail(StatusCode::NOT_FOUND);
    };
    daemon.registry.send(
        &inst,
        ToInstance::FetchFile {
            req,
            path: ticket.path.clone(),
            zip: ticket.zip,
            paths: ticket.paths,
        },
    );
    let first = match tokio::time::timeout(FETCH_TIMEOUT, rx.recv()).await {
        Ok(Some(chunk)) => chunk,
        _ => {
            daemon.registry.cancel_request(&inst, req);
            return fail(StatusCode::GATEWAY_TIMEOUT);
        }
    };
    if first.status != 200 {
        daemon.registry.cancel_request(&inst, req);
        return fail(StatusCode::from_u16(first.status).unwrap_or(StatusCode::NOT_FOUND));
    }
    let name = first.name.clone();
    let total = first.total;
    let done = first.done;
    let head = first.body;
    let stream =
        futures_util::stream::unfold((Some(head), rx, done), |(head, mut rx, done)| async move {
            if let Some(bytes) = head {
                return Some((Ok::<_, std::io::Error>(bytes), (None, rx, done)));
            }
            if done {
                return None;
            }
            let chunk = rx.recv().await?;
            let finished = chunk.done;
            // A failure after the headers crossed (the zip build died mid-pack,
            // 2026-10-13): abort the body rather than end it — a truncated archive must
            // surface as an interrupted download, never land as a complete file.
            if chunk.status != 200 {
                return Some((
                    Err(std::io::Error::other(format!(
                        "the instance failed mid-stream ({})",
                        chunk.status
                    ))),
                    (None, rx, true),
                ));
            }
            Some((Ok(chunk.body), (None, rx, finished)))
        });
    let mut builder = Response::builder()
        .header(
            header::CONTENT_TYPE,
            if ticket.zip {
                "application/zip"
            } else {
                "application/octet-stream"
            },
        )
        .header(header::CONTENT_DISPOSITION, content_disposition(&name))
        .header(header::CACHE_CONTROL, "no-store");
    if total > 0 && !ticket.zip {
        builder = builder.header(header::CONTENT_LENGTH, total);
    }
    builder
        .body(Body::from_stream(stream))
        .expect("valid download response")
}

/// A download's Content-Disposition (RFC 5987): the plain `filename` is an ASCII-only
/// fallback (quotes, CR/LF and every non-ASCII byte become `_`), and the real name rides
/// `filename*` percent-encoded in UTF-8 — without it a browser reads the plain form as
/// Latin-1 and a Chinese file name downloads as mojibake.
fn content_disposition(name: &str) -> String {
    let fallback: String = name
        .chars()
        .map(|c| {
            if c.is_ascii() && c != '"' && c != '\\' && c != '\r' && c != '\n' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let mut encoded = String::new();
    for &byte in name.as_bytes() {
        match byte {
            b'A'..=b'Z'
            | b'a'..=b'z'
            | b'0'..=b'9'
            | b'!'
            | b'#'
            | b'$'
            | b'&'
            | b'+'
            | b'-'
            | b'.'
            | b'^'
            | b'_'
            | b'`'
            | b'|'
            | b'~' => encoded.push(byte as char),
            _ => encoded.push_str(&format!("%{byte:02X}")),
        }
    }
    format!("attachment; filename=\"{fallback}\"; filename*=UTF-8''{encoded}")
}

#[cfg(test)]
mod tests {
    #[test]
    fn hashed_assets_are_immutable() {
        assert!(super::immutable("assets/workbench-3f9a.js"));
        assert!(!super::immutable("remote.html"));
        assert!(!super::immutable("sw.js"));
        // The desktop build's stylesheets the replica viewer renders with.
        assert!(super::immutable("main/assets/index-9c1e.css"));
        assert!(!super::immutable("main/theme/dark-modern.css"));
    }

    #[test]
    fn ggs_urls_become_token_paths() {
        let html = r#"<meta http-equiv="Content-Security-Policy" content="default-src ggs: 'unsafe-inline'"><script src="ggs://localhost/pkg-1.0/a.js"></script>"#;
        let out = super::rewrite_ggs_urls(html, "/w/i/ggs/t/");
        assert!(out.contains(r#"src="/w/i/ggs/t/pkg-1.0/a.js""#));
        assert!(out.contains("default-src 'self' 'unsafe-inline'"));
    }

    #[test]
    fn root_absolute_app_assets_fold_onto_the_token_path() {
        // ext-host.html's shape: the main build's hashed scripts, root-absolute.
        let html = r#"<script type="module" crossorigin src="/assets/extHost-WxvcU2fk.js"></script><link rel="modulepreload" crossorigin href="/assets/modulepreload-B5Qt9EMX.js">"#;
        let out = super::rewrite_ggs_urls(html, "/w/i/ggs/t/");
        assert!(out.contains(r#"src="/w/i/ggs/t/assets/extHost-WxvcU2fk.js""#));
        assert!(out.contains(r#"href="/w/i/ggs/t/assets/modulepreload-B5Qt9EMX.js""#));
        assert!(!out.contains("src=\"/assets/"));
        // A page's own relative references stay untouched.
        let relative = r#"<script src="webview/app.js"></script><a href="/docs">docs</a>"#;
        let out = super::rewrite_ggs_urls(relative, "/w/i/ggs/t/");
        assert!(out.contains(r#"src="webview/app.js""#));
        assert!(out.contains(r#"href="/docs""#));
    }

    #[test]
    fn content_disposition_carries_utf8_names() {
        // ASCII passes through verbatim in both forms.
        assert_eq!(
            super::content_disposition("notes.txt"),
            "attachment; filename=\"notes.txt\"; filename*=UTF-8''notes.txt"
        );
        // A Chinese name: the fallback degrades to underscores, the real name rides
        // filename* percent-encoded (报 = E6 8A A5, 告 = E5 91 8A), the space included.
        let header = super::content_disposition("报告 2026.txt");
        assert!(header.starts_with("attachment; filename=\"__ 2026.txt\"; "));
        assert!(header.contains("filename*=UTF-8''%E6%8A%A5%E5%91%8A%202026.txt"));
        // Header injection is impossible: a hostile name's quotes, CR and LF never survive
        // (the fallback replaces them, the encoded form percent-escapes them).
        let hostile = super::content_disposition("a\"\r\nb.txt");
        assert_eq!(hostile.matches('"').count(), 2); // the fallback's own framing only
        assert!(!hostile.contains(['\r', '\n']));
    }
}
