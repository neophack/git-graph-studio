//! Loopback documents and local reverse proxies for webviews that embed another agent page.
//!
//! Two constraints govern nested agent iframes inside a Tauri desktop window:
//! 1. The nested page's `frame-ancestors` policy checks EVERY ancestor up to the top-level
//!    document — not only the outer webview's `about:srcdoc` / loopback URL, but also the
//!    Tauri shell's `tauri://localhost` (macOS/Linux) or `http(s)://tauri.localhost`
//!    (Windows) origin, which third-party local servers (such as Antigravity's `agy` hub)
//!    do not list in `frame-ancestors`.
//! 2. Staging the outer document on loopback gives `bridge.js` a real loopback origin, and
//!    proxying embedded loopback `<iframe src="http://127.0.0.1:<port>/...">` targets
//!    through a dedicated loopback HTTP/WebSocket proxy strips `frame-ancestors` and
//!    `X-Frame-Options` while preserving root-relative paths, WebSockets, SSE streaming,
//!    and `Host`/`Origin` expectations of the upstream loopback server.
//!
//! A third follows from the remote mirror (module 19): a loopback document is cross-origin
//! to the workbench page, so the DOM replica's recorder can only run INSIDE it — and it can
//! only descend into the nested agent page when the two share one origin. So a document that
//! embeds a loopback iframe is served by that iframe's own proxy listener: `/webview/<token>`
//! and `/asset/<token>/…` are answered there like on the document host, everything else is
//! proxied. The remote copy reaches that origin's files through `loopback_asset` — the
//! package-asset path `__loopback__/<port>/<rest>`, answered off this process's own staged
//! listeners alone.
//!
//! Documents live only in this process, behind an unguessable token, and all listeners
//! accept loopback connections alone.

use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use crate::page::{serve_ext_asset_from, serve_workspace_asset, strip_viewport_interactive_widget};

const MAX_HEAD_BYTES: usize = 64 * 1024;
const MAX_DOCUMENT_BYTES: usize = 64 * 1024 * 1024;

struct Document {
    token: String,
    html: String,
    home: PathBuf,
    workspace_roots: Vec<String>,
    csrf_token: Option<String>,
}

struct DocumentHost {
    port: u16,
    documents: Arc<Mutex<HashMap<String, Document>>>,
    proxies: Arc<Mutex<HashMap<u16, u16>>>,
}

static HOST: OnceLock<Result<DocumentHost, String>> = OnceLock::new();

fn host() -> Result<&'static DocumentHost, String> {
    HOST.get_or_init(|| {
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .map_err(|e| format!("bind the webview document host: {e}"))?;
        let port = listener
            .local_addr()
            .map_err(|e| format!("webview document host address: {e}"))?
            .port();
        let documents = Arc::new(Mutex::new(HashMap::new()));
        let proxies = Arc::new(Mutex::new(HashMap::new()));
        let accepting = Arc::clone(&documents);
        std::thread::Builder::new()
            .name("ggs-webview-documents".to_owned())
            .spawn(move || accept_loop(listener, accepting))
            .map_err(|e| format!("start the webview document host: {e}"))?;
        Ok(DocumentHost {
            port,
            documents,
            proxies,
        })
    })
    .as_ref()
    .map_err(Clone::clone)
}

/// Stage (or replace) one webview's composed document and answer its loopback URL. The
/// owner key is stable across setHtml calls, so a live frame keeps its origin and storage.
pub fn webview_document(owner: &str, html: String) -> Result<String, String> {
    stage_document(owner, html, PathBuf::new(), Vec::new())
}

/// Stage a document whose package assets must remain loadable from the loopback origin.
/// `ggs://` is an app-webview scheme, not a resource origin an HTTP page can use, so each
/// package URL crosses onto the same token-confined host as the document itself.
pub fn webview_document_with_assets(
    owner: &str,
    html: String,
    extensions_home: PathBuf,
) -> Result<String, String> {
    stage_document(owner, html, extensions_home, Vec::new())
}

/// Stage a document whose package AND workspace (`__workspace__/`) assets must remain
/// loadable from the loopback origin.
pub fn webview_document_with_workspace_assets(
    owner: &str,
    html: String,
    extensions_home: PathBuf,
    workspace_roots: Vec<String>,
) -> Result<String, String> {
    stage_document(owner, html, extensions_home, workspace_roots)
}

fn stage_document(
    owner: &str,
    html: String,
    home: PathBuf,
    workspace_roots: Vec<String>,
) -> Result<String, String> {
    if owner.trim().is_empty() {
        return Err("webview document owner is empty".to_owned());
    }
    if html.len() > MAX_DOCUMENT_BYTES {
        return Err("webview document is too large".to_owned());
    }
    let host = host()?;
    let mut documents = host.documents.lock().unwrap();
    let token = match documents.get(owner) {
        Some(existing) => existing.token.clone(),
        None => random_token()?,
    };
    let iframe_ports = extract_loopback_iframe_ports(&html, host.port);
    // Proxy any embedded loopback `<iframe src="http://(127.0.0.1|localhost):<port>...">`
    // through a local reverse proxy that strips `frame-ancestors` / `X-Frame-Options` so
    // the top-level `tauri://localhost` shell can frame it. The document itself is served
    // by the FIRST embedded server's listener: its page and that nested page then share
    // one origin, which is what lets the mirror's in-frame recorder read the nested page
    // (the module doc's third constraint).
    let home_port = match iframe_ports.first() {
        Some(&upstream) => ensure_loopback_proxy(&host.proxies, upstream, Arc::clone(&host.documents))?,
        None => host.port,
    };
    let asset_root = format!("http://127.0.0.1:{home_port}/asset/{token}/");
    let mut html = if home.as_os_str().is_empty() {
        html
    } else {
        html.replace("ggs://localhost/", &asset_root)
            .replace("http://ggs.localhost/", &asset_root)
            .replace("https://ggs.localhost/", &asset_root)
    };
    for upstream_port in iframe_ports {
        if let Ok(proxy_port) = ensure_loopback_proxy(&host.proxies, upstream_port, Arc::clone(&host.documents)) {
            html = rewrite_loopback_origin_port(&html, upstream_port, proxy_port);
        }
    }
    html = strip_viewport_interactive_widget(&html).into_owned();
    let csrf_token = bootstrap_csrf_token(&html);
    documents.insert(
        owner.to_owned(),
        Document {
            token: token.clone(),
            html,
            home,
            workspace_roots,
            csrf_token,
        },
    );
    Ok(format!("http://127.0.0.1:{home_port}/webview/{token}"))
}

/// The one-time bootstrap token an embedded agent URL carries in its hash. The native
/// webview must turn it into a cookie before the agent's main script can load.
pub fn bootstrap_csrf_token(html: &str) -> Option<String> {
    let raw = html.split("#t=").nth(1)?;
    let token = raw
        .split(['&', '"', '\'', '<', ' ', '\t', '\r', '\n'])
        .next()
        .unwrap_or_default();
    if token.is_empty() || token.len() > 512 {
        return None;
    }
    Some(token.to_owned())
}

fn random_token() -> Result<String, String> {
    let mut bytes = [0u8; 24];
    getrandom::fill(&mut bytes).map_err(|e| format!("webview document token: {e}"))?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// The package-asset path the remote copy of a staged webview addresses its own origin's
/// files by: `__loopback__/<port>/<rest>`.
pub const LOOPBACK_ASSET: &str = "__loopback__/";

/// `__loopback__/<port>/<rest>` into its port and request target. The target is checked the
/// way a request line demands — no dot segment, no control byte, no whitespace or fragment
/// — because it is written onto another listener's request line verbatim.
pub fn parse_loopback_asset(path: &str) -> Option<(u16, String)> {
    let rest = path.strip_prefix(LOOPBACK_ASSET)?;
    let (port, tail) = rest.split_once('/')?;
    if port.is_empty() || port.len() > 5 || !port.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let port = port.parse::<u16>().ok().filter(|port| *port > 0)?;
    if tail.is_empty()
        || tail.starts_with('/')
        || tail.contains(['\r', '\n', '\t', ' ', '\0', '#'])
        || tail.split('/').any(|segment| segment == "." || segment == "..")
    {
        return None;
    }
    Some((port, tail.to_owned()))
}

/// One GET on a listener THIS process stood up — the document host's port, or a proxy's
/// (and, through it, that proxy's own upstream: the one loopback server the app found worth
/// proxying, which a page may still name by its real port) — nothing else: the route is the
/// remote copy's way to a webview's own files, never a door to whatever else listens on the
/// PC's loopback. Answers `(status, content type, body)`.
pub fn loopback_asset(port: u16, rest: &str) -> (u16, String, Vec<u8>) {
    const MAX_BYTES: usize = 32 * 1024 * 1024;
    let text = |status: u16, body: &str| {
        (
            status,
            "text/plain; charset=utf-8".to_owned(),
            body.as_bytes().to_vec(),
        )
    };

    let Ok(host) = host() else {
        return text(503, "the webview document host is not running");
    };
    let staged = port == host.port || {
        let proxies = host.proxies.lock().unwrap();
        proxies.keys().chain(proxies.values()).any(|known| *known == port)
    };
    if !staged {
        return text(404, "not a staged webview listener");
    }
    let Ok(mut stream) = TcpStream::connect(("127.0.0.1", port)) else {
        return text(502, "the staged webview listener is down");
    };
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
    let request = format!("GET /{rest} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: */*\r\nConnection: close\r\n\r\n");
    if stream.write_all(request.as_bytes()).is_err() {
        return text(502, "the staged webview listener took no request");
    }
    let mut reader = BufReader::new(stream);
    let (start_line, headers) = match read_http_head(&mut reader) {
        Ok(Some(head)) => head,
        Ok(None) => return text(502, "the staged webview listener closed without an answer"),
        Err(error) => return text(502, &format!("the staged webview listener: {error}")),
    };
    let status = start_line
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse::<u16>().ok())
        .unwrap_or(502);
    let mut content_type = String::new();
    let mut length: Option<u64> = None;
    let mut chunked = false;
    for (name, value) in &headers {
        if name.eq_ignore_ascii_case("content-type") {
            content_type = value.clone();
        } else if name.eq_ignore_ascii_case("content-length") {
            length = value.parse().ok();
        } else if name.eq_ignore_ascii_case("transfer-encoding") && value.to_ascii_lowercase().contains("chunked") {
            chunked = true;
        }
    }
    let rest_path = rest.split('?').next().unwrap_or(rest);
    if content_type.is_empty() {
        content_type = crate::page::content_type(Path::new(rest_path)).to_owned();
    }
    let failed = |why: &str| text(502, &format!("the staged webview listener's answer {why}"));
    let body = if status == 204 || status == 304 || (100..200).contains(&status) {
        Vec::new()
    } else if chunked {
        match read_chunked_body_to_vec(&mut reader, MAX_BYTES) {
            Ok(body) => body,
            Err(_) => return failed("is chunked and did not end"),
        }
    } else if let Some(length) = length {
        if length > MAX_BYTES as u64 {
            return failed("is too large");
        }
        let mut body = Vec::with_capacity(length as usize);
        if reader.take(length).read_to_end(&mut body).is_err() {
            return failed("ended inside its body");
        }
        body
    } else {
        let mut body = Vec::new();
        let read = reader.take(MAX_BYTES as u64 + 1).read_to_end(&mut body);
        match read {
            // One byte past the ceiling proves there was more: the answer is cut, not whole.
            Ok(_) if body.len() <= MAX_BYTES => body,
            Ok(_) => return failed("is too large"),
            Err(_) => return failed("ended inside its body"),
        }
    };
    // Stylesheets served through `/__loopback__/<port>/<rest>` often reference fonts or
    // icons with root-absolute `url(/...)`, which a remote browser would resolve against
    // the daemon's root instead of the loopback port's prefix. Rebase them relatively.
    let body = if status == 200
        && content_type
            .trim()
            .to_ascii_lowercase()
            .starts_with("text/css")
    {
        let depth = rest_path.matches('/').count();
        let css = String::from_utf8_lossy(&body);
        rebase_css_root_urls(&css, depth).into_bytes()
    } else {
        body
    };
    (status, content_type, body)
}

fn rebase_css_root_urls(css: &str, depth: usize) -> String {
    let up = "../".repeat(depth);
    let mut out = String::with_capacity(css.len());
    let mut rest = css;
    while let Some(at) = rest.find("url(") {
        let (head, tail) = rest.split_at(at + 4);
        out.push_str(head);
        let quote = tail.chars().next().filter(|c| *c == '"' || *c == '\'');
        let body = &tail[quote.map_or(0, char::len_utf8)..];
        if let Some(q) = quote {
            out.push(q);
        }
        if body.starts_with('/') && !body.starts_with("//") {
            out.push_str(&up);
            rest = &body[1..];
        } else {
            rest = body;
        }
    }
    out.push_str(rest);
    out
}

/// Extract distinct loopback ports referenced by `<iframe ... src="http://(127.0.0.1|localhost):<port>...">`.
fn extract_loopback_iframe_ports(html: &str, own_port: u16) -> Vec<u16> {
    let lower = html.to_ascii_lowercase();
    let mut ports = Vec::new();
    let mut cursor = 0usize;
    while let Some(rel) = lower[cursor..].find("<iframe") {
        let tag_start = cursor + rel;
        let Some(tag_end_rel) = lower[tag_start..].find('>') else {
            break;
        };
        let tag_end = tag_start + tag_end_rel + 1;
        let tag = &lower[tag_start..tag_end];
        for prefix in ["http://127.0.0.1:", "http://localhost:"] {
            let mut at = 0usize;
            while let Some(pos) = tag[at..].find(prefix) {
                let digit_start = at + pos + prefix.len();
                let digits: String = tag[digit_start..]
                    .chars()
                    .take_while(|c| c.is_ascii_digit())
                    .collect();
                if let Ok(port) = digits.parse::<u16>() {
                    if port > 0 && port != own_port && !ports.contains(&port) {
                        ports.push(port);
                    }
                }
                at = digit_start;
            }
        }
        cursor = tag_end;
    }
    ports
}

/// Replace `http(s)://(127.0.0.1|localhost):<upstream_port>` and `ws://...` occurrences
/// without matching longer port numbers sharing the same digit prefix.
fn rewrite_loopback_origin_port(html: &str, upstream_port: u16, proxy_port: u16) -> String {
    let mut out = html.to_owned();
    for (scheme, host_name) in [
        ("http://", "127.0.0.1"),
        ("http://", "localhost"),
        ("ws://", "127.0.0.1"),
        ("ws://", "localhost"),
    ] {
        let needle = format!("{scheme}{host_name}:{upstream_port}");
        let replacement = format!("{scheme}127.0.0.1:{proxy_port}");
        out = replace_port_boundary(&out, &needle, &replacement);
    }
    out
}

fn replace_port_boundary(input: &str, needle: &str, replacement: &str) -> String {
    let mut result = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(idx) = rest.find(needle) {
        let after = idx + needle.len();
        let next_is_digit = rest.as_bytes()[after..]
            .first()
            .is_some_and(u8::is_ascii_digit);
        if next_is_digit {
            result.push_str(&rest[..after]);
        } else {
            result.push_str(&rest[..idx]);
            result.push_str(replacement);
        }
        rest = &rest[after..];
    }
    result.push_str(rest);
    result
}

/// Start (or reuse) a loopback reverse proxy forwarding `127.0.0.1:<proxy_port>` to
/// `127.0.0.1:<upstream_port>` while stripping `frame-ancestors` and `X-Frame-Options`. The
/// listener also answers the staged documents (their `/webview/<token>` and
/// `/asset/<token>/…`): a page embedding this upstream is served from here, so the two
/// share one origin.
fn ensure_loopback_proxy(
    proxies: &Arc<Mutex<HashMap<u16, u16>>>,
    upstream_port: u16,
    documents: Arc<Mutex<HashMap<String, Document>>>,
) -> Result<u16, String> {
    let mut map = proxies.lock().unwrap();
    if let Some(&proxy_port) = map.get(&upstream_port) {
        return Ok(proxy_port);
    }
    let listener = TcpListener::bind(("127.0.0.1", 0))
        .map_err(|e| format!("bind webview loopback proxy for {upstream_port}: {e}"))?;
    let proxy_port = listener
        .local_addr()
        .map_err(|e| format!("webview loopback proxy address: {e}"))?
        .port();
    std::thread::Builder::new()
        .name(format!("ggs-webview-proxy-{upstream_port}"))
        .spawn(move || proxy_accept_loop(listener, proxy_port, upstream_port, documents))
        .map_err(|e| format!("start webview loopback proxy: {e}"))?;
    map.insert(upstream_port, proxy_port);
    Ok(proxy_port)
}

fn proxy_accept_loop(
    listener: TcpListener,
    proxy_port: u16,
    upstream_port: u16,
    documents: Arc<Mutex<HashMap<String, Document>>>,
) {
    for stream in listener.incoming() {
        let stream = match stream {
            Ok(stream) => stream,
            Err(_) => {
                std::thread::sleep(Duration::from_millis(50));
                continue;
            }
        };
        let documents = Arc::clone(&documents);
        let _ = std::thread::Builder::new()
            .name("ggs-webview-proxy-conn".to_owned())
            .spawn(move || {
                if let Err(error) = proxy_connection(stream, proxy_port, upstream_port, &documents) {
                    eprintln!("[ext-host] webview proxy :{upstream_port}: {error}");
                }
            });
    }
}

type HttpHead = (String, Vec<(String, String)>);

fn read_http_head<R: BufRead>(reader: &mut R) -> Result<Option<HttpHead>, String> {
    let mut head_bytes = 0usize;
    let mut first_line = String::new();
    let read = reader
        .read_line(&mut first_line)
        .map_err(|e| format!("read HTTP start line: {e}"))?;
    if read == 0 {
        return Ok(None);
    }
    head_bytes += read;
    let start_line = first_line.trim_end_matches(['\r', '\n']).to_owned();
    if start_line.is_empty() {
        return Err("empty HTTP start line".to_owned());
    }
    let mut headers = Vec::new();
    loop {
        let mut line = String::new();
        let read = reader
            .read_line(&mut line)
            .map_err(|e| format!("read HTTP header: {e}"))?;
        if read == 0 {
            return Err("connection closed inside HTTP headers".to_owned());
        }
        head_bytes += read;
        if head_bytes > MAX_HEAD_BYTES {
            return Err("HTTP header block too large".to_owned());
        }
        if line == "\r\n" || line == "\n" {
            return Ok(Some((start_line, headers)));
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if let Some((name, value)) = trimmed.split_once(':') {
            headers.push((name.trim().to_owned(), value.trim().to_owned()));
        }
    }
}

/// Remove any `frame-ancestors` directive from a `Content-Security-Policy` header value.
/// Preserves all other directives; returns an empty string if no directives remain.
fn strip_frame_ancestors(policy: &str) -> String {
    policy
        .split(',')
        .filter_map(|single| {
            let kept: Vec<&str> = single
                .split(';')
                .map(str::trim)
                .filter(|directive| {
                    if directive.is_empty() {
                        return false;
                    }
                    let name = directive.split_whitespace().next().unwrap_or("");
                    !name.eq_ignore_ascii_case("frame-ancestors")
                })
                .collect();
            if kept.is_empty() {
                None
            } else {
                Some(kept.join("; "))
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn rewrite_origin_value(value: &str, from_port: u16, to_port: u16) -> String {
    let mut out = value.to_owned();
    for host_name in ["127.0.0.1", "localhost"] {
        let needle = format!("http://{host_name}:{from_port}");
        let replacement = format!("http://127.0.0.1:{to_port}");
        out = replace_port_boundary(&out, &needle, &replacement);
    }
    out
}

/// Strip `Secure`, `Partitioned`, and loopback `Domain` attributes from `Set-Cookie` headers
/// forwarded over the plain-HTTP `127.0.0.1` loopback proxy, and downgrade `SameSite=None` to
/// `SameSite=Lax` (WKWebView rejects `SameSite=None` cookies without `Secure`).
fn rewrite_proxy_set_cookie(value: &str) -> String {
    let mut parts = value.split(';').map(str::trim);
    let Some(name_val) = parts.next() else {
        return value.to_owned();
    };
    let mut kept = vec![name_val.to_owned()];
    for attr in parts {
        if attr.is_empty()
            || attr.eq_ignore_ascii_case("secure")
            || attr.eq_ignore_ascii_case("partitioned")
        {
            continue;
        }
        if let Some((k, v)) = attr.split_once('=') {
            let key = k.trim();
            if key.eq_ignore_ascii_case("domain") {
                continue;
            }
            if key.eq_ignore_ascii_case("samesite") && v.trim().eq_ignore_ascii_case("none") {
                kept.push("SameSite=Lax".to_owned());
                continue;
            }
        }
        kept.push(attr.to_owned());
    }
    kept.join("; ")
}

fn read_chunked_body_to_vec<R: BufRead>(reader: &mut R, max_bytes: usize) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let mut size_line = String::new();
        let n = reader.read_line(&mut size_line)?;
        if n == 0 {
            break;
        }
        let hex_part = size_line
            .trim_end_matches(['\r', '\n'])
            .split(';')
            .next()
            .unwrap_or("")
            .trim();
        let chunk_size = usize::from_str_radix(hex_part, 16)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid chunk size"))?;
        if chunk_size == 0 {
            loop {
                let mut trailer = String::new();
                let tn = reader.read_line(&mut trailer)?;
                if tn == 0 || trailer == "\r\n" || trailer == "\n" {
                    break;
                }
            }
            break;
        }
        if out.len().saturating_add(chunk_size) > max_bytes {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "chunked body too large",
            ));
        }
        let start = out.len();
        out.resize(start + chunk_size, 0);
        reader.read_exact(&mut out[start..])?;
        let mut crlf = [0u8; 2];
        let _ = reader.read_exact(&mut crlf);
    }
    Ok(out)
}

fn copy_chunked_body<R: BufRead, W: Write>(reader: &mut R, writer: &mut W) -> io::Result<()> {
    loop {
        let mut size_line = String::new();
        let n = reader.read_line(&mut size_line)?;
        if n == 0 {
            break;
        }
        writer.write_all(size_line.as_bytes())?;
        let hex_part = size_line
            .trim_end_matches(['\r', '\n'])
            .split(';')
            .next()
            .unwrap_or("")
            .trim();
        let chunk_size = usize::from_str_radix(hex_part, 16)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid chunk size"))?;
        if chunk_size == 0 {
            // Forward optional trailer headers until the terminating empty line.
            loop {
                let mut trailer = String::new();
                let tn = reader.read_line(&mut trailer)?;
                if tn == 0 {
                    break;
                }
                writer.write_all(trailer.as_bytes())?;
                if trailer == "\r\n" || trailer == "\n" {
                    break;
                }
            }
            writer.flush()?;
            break;
        }
        let mut remaining = chunk_size + 2; // payload + trailing CRLF
        let mut buf = [0u8; 8192];
        while remaining > 0 {
            let want = remaining.min(buf.len());
            let got = reader.read(&mut buf[..want])?;
            if got == 0 {
                writer.flush()?;
                return Ok(());
            }
            writer.write_all(&buf[..got])?;
            remaining -= got;
        }
        writer.flush()?;
    }
    Ok(())
}

fn proxy_connection(
    client: TcpStream,
    proxy_port: u16,
    upstream_port: u16,
    documents: &Mutex<HashMap<String, Document>>,
) -> Result<(), String> {
    let _ = client.set_nodelay(true);
    let mut client_writer = client
        .try_clone()
        .map_err(|e| format!("clone client stream: {e}"))?;
    let mut client_reader = BufReader::new(client);

    let Some((req_line, req_headers)) = read_http_head(&mut client_reader)? else {
        return Ok(());
    };
    // A staged document's own file answers from this process; the rest of the origin is
    // the upstream's.
    let mut line = req_line.split_whitespace();
    let method = line.next().unwrap_or("");
    let target = line.next().unwrap_or("");
    if let Some(response) = document_response(method, target, documents) {
        return write_response(&mut client_writer, response);
    }
    proxy_request(client_reader, client_writer, req_line, req_headers, proxy_port, upstream_port)
}

/// Forward one request (its head already read) to the upstream and the answer back, with
/// the upstream's framing policy and the `frame-ancestors` / `X-Frame-Options` removal.
fn proxy_request(
    mut client_reader: BufReader<TcpStream>,
    mut client_writer: TcpStream,
    req_line: String,
    req_headers: Vec<(String, String)>,
    proxy_port: u16,
    upstream_port: u16,
) -> Result<(), String> {
    let method = req_line.split_whitespace().next().unwrap_or("");
    let is_head = method.eq_ignore_ascii_case("HEAD");
    let has_upgrade_header = req_headers
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("upgrade"));
    let connection_has_upgrade = req_headers.iter().any(|(k, v)| {
        k.eq_ignore_ascii_case("connection") && v.to_ascii_lowercase().contains("upgrade")
    });
    let is_upgrade = has_upgrade_header && connection_has_upgrade;
    let req_content_length = req_headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, v)| v.parse::<u64>().ok())
        .unwrap_or(0);
    let req_chunked = req_headers.iter().any(|(k, v)| {
        k.eq_ignore_ascii_case("transfer-encoding") && v.to_ascii_lowercase().contains("chunked")
    });

    let mut upstream = match TcpStream::connect(("127.0.0.1", upstream_port)) {
        Ok(stream) => stream,
        Err(error) => {
            let _ = write_response(
                &mut client_writer,
                plain_response(
                    http::StatusCode::BAD_GATEWAY,
                    &format!("upstream loopback server :{upstream_port} unavailable: {error}"),
                ),
            );
            return Ok(());
        }
    };
    let _ = upstream.set_nodelay(true);

    // Forward rewritten request headers to upstream. Omit `Accept-Encoding` on HTML
    // document requests so upstream returns plain UTF-8 HTML that the proxy can sanitize
    // (stripping WebKit-rejected viewport keys) without affecting binary asset compression.
    let wants_html = !is_upgrade
        && req_headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("accept"))
            .is_none_or(|(_, v)| v.to_ascii_lowercase().contains("text/html"));
    let mut req_out = String::new();
    req_out.push_str(&req_line);
    req_out.push_str("\r\n");
    let mut saw_host = false;
    for (name, value) in &req_headers {
        if name.eq_ignore_ascii_case("host") {
            saw_host = true;
            req_out.push_str(&format!("Host: 127.0.0.1:{upstream_port}\r\n"));
        } else if name.eq_ignore_ascii_case("origin") || name.eq_ignore_ascii_case("referer") {
            let rewritten = rewrite_origin_value(value, proxy_port, upstream_port);
            req_out.push_str(&format!("{name}: {rewritten}\r\n"));
        } else if (name.eq_ignore_ascii_case("connection") && !is_upgrade)
            || (wants_html && name.eq_ignore_ascii_case("accept-encoding"))
        {
            continue;
        } else {
            req_out.push_str(&format!("{name}: {value}\r\n"));
        }
    }
    if !saw_host {
        req_out.push_str(&format!("Host: 127.0.0.1:{upstream_port}\r\n"));
    }
    if !is_upgrade {
        req_out.push_str("Connection: close\r\n");
    }
    req_out.push_str("\r\n");
    upstream
        .write_all(req_out.as_bytes())
        .map_err(|e| format!("write upstream request head: {e}"))?;

    if is_upgrade {
        let mut upstream_for_client = upstream
            .try_clone()
            .map_err(|e| format!("clone upstream stream for upgrade: {e}"))?;
        let _ = upstream.flush();
        let mut upstream_reader = BufReader::new(upstream);
        let Some((resp_line, resp_headers)) = read_http_head(&mut upstream_reader)? else {
            return Ok(());
        };
        let status_code = resp_line
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse::<u16>().ok())
            .unwrap_or(0);
        let mut resp_out = String::new();
        resp_out.push_str(&resp_line);
        resp_out.push_str("\r\n");
        for (name, value) in &resp_headers {
            if status_code != 101 {
                if name.eq_ignore_ascii_case("x-frame-options") {
                    continue;
                }
                if name.eq_ignore_ascii_case("content-security-policy")
                    || name.eq_ignore_ascii_case("content-security-policy-report-only")
                {
                    let cleaned = strip_frame_ancestors(value);
                    if !cleaned.is_empty() {
                        resp_out.push_str(&format!("{name}: {cleaned}\r\n"));
                    }
                    continue;
                }
            }
            resp_out.push_str(&format!("{name}: {value}\r\n"));
        }
        resp_out.push_str("\r\n");
        client_writer
            .write_all(resp_out.as_bytes())
            .map_err(|e| format!("write upgrade response head: {e}"))?;
        let _ = client_writer.flush();

        if status_code == 101 {
            let pump_c2u = std::thread::Builder::new()
                .name("ggs-webview-ws-c2u".to_owned())
                .spawn(move || {
                    let _ = io::copy(&mut client_reader, &mut upstream_for_client);
                    let _ = upstream_for_client.shutdown(Shutdown::Write);
                });
            let _ = io::copy(&mut upstream_reader, &mut client_writer);
            let _ = client_writer.shutdown(Shutdown::Write);
            if let Ok(handle) = pump_c2u {
                let _ = handle.join();
            }
        } else {
            let _ = io::copy(&mut upstream_reader, &mut client_writer);
        }
        return Ok(());
    }

    // Standard HTTP request: forward request body if present.
    if req_chunked {
        copy_chunked_body(&mut client_reader, &mut upstream)
            .map_err(|e| format!("forward chunked request body: {e}"))?;
    } else if req_content_length > 0 {
        io::copy(
            &mut client_reader.by_ref().take(req_content_length),
            &mut upstream,
        )
        .map_err(|e| format!("forward request body: {e}"))?;
    }
    upstream
        .flush()
        .map_err(|e| format!("flush upstream request: {e}"))?;

    // Read upstream response head and strip frame-ancestors / X-Frame-Options.
    let mut upstream_reader = BufReader::new(upstream);
    let Some((resp_line, resp_headers)) = read_http_head(&mut upstream_reader)? else {
        return Ok(());
    };
    let status_code = resp_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(200);
    let mut resp_content_length: Option<u64> = None;
    let mut resp_chunked = false;
    let mut resp_is_html = false;
    let mut resp_is_encoded = false;
    for (name, value) in &resp_headers {
        if name.eq_ignore_ascii_case("content-length") {
            resp_content_length = value.parse::<u64>().ok();
        } else if name.eq_ignore_ascii_case("transfer-encoding")
            && value.to_ascii_lowercase().contains("chunked")
        {
            resp_chunked = true;
        } else if name.eq_ignore_ascii_case("content-type") {
            resp_is_html = value.trim().to_ascii_lowercase().starts_with("text/html");
        } else if name.eq_ignore_ascii_case("content-encoding") {
            let enc = value.trim();
            resp_is_encoded = !enc.is_empty() && !enc.eq_ignore_ascii_case("identity");
        }
    }
    let has_body =
        !is_head && status_code != 204 && status_code != 304 && !(100..200).contains(&status_code);
    let rewrite_html = has_body && resp_is_html && !resp_is_encoded;

    let mut resp_out = String::new();
    resp_out.push_str(&resp_line);
    resp_out.push_str("\r\n");
    for (name, value) in &resp_headers {
        if name.eq_ignore_ascii_case("x-frame-options") || name.eq_ignore_ascii_case("connection") {
            continue;
        }
        if rewrite_html
            && (name.eq_ignore_ascii_case("content-length")
                || name.eq_ignore_ascii_case("transfer-encoding"))
        {
            continue;
        }
        if name.eq_ignore_ascii_case("content-security-policy")
            || name.eq_ignore_ascii_case("content-security-policy-report-only")
        {
            let cleaned = strip_frame_ancestors(value);
            if !cleaned.is_empty() {
                resp_out.push_str(&format!("{name}: {cleaned}\r\n"));
            }
            continue;
        }
        if name.eq_ignore_ascii_case("location")
            || name.eq_ignore_ascii_case("access-control-allow-origin")
        {
            let rewritten = rewrite_origin_value(value, upstream_port, proxy_port);
            resp_out.push_str(&format!("{name}: {rewritten}\r\n"));
            continue;
        }
        if name.eq_ignore_ascii_case("set-cookie") {
            let rewritten = rewrite_proxy_set_cookie(value);
            resp_out.push_str(&format!("{name}: {rewritten}\r\n"));
            continue;
        }
        resp_out.push_str(&format!("{name}: {value}\r\n"));
    }

    if rewrite_html {
        let raw_body = if resp_chunked {
            read_chunked_body_to_vec(&mut upstream_reader, MAX_DOCUMENT_BYTES)
                .map_err(|e| format!("read chunked HTML body: {e}"))?
        } else if let Some(len) = resp_content_length {
            let mut buf = Vec::with_capacity((len as usize).min(MAX_DOCUMENT_BYTES));
            upstream_reader
                .take(len.min(MAX_DOCUMENT_BYTES as u64))
                .read_to_end(&mut buf)
                .map_err(|e| format!("read HTML body: {e}"))?;
            buf
        } else {
            let mut buf = Vec::new();
            upstream_reader
                .take(MAX_DOCUMENT_BYTES as u64)
                .read_to_end(&mut buf)
                .map_err(|e| format!("read HTML body: {e}"))?;
            buf
        };
        let body = match String::from_utf8(raw_body) {
            Ok(text) => strip_viewport_interactive_widget(&text)
                .into_owned()
                .into_bytes(),
            Err(err) => err.into_bytes(),
        };
        resp_out.push_str(&format!(
            "Content-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        ));
        client_writer
            .write_all(resp_out.as_bytes())
            .map_err(|e| format!("write response head: {e}"))?;
        client_writer
            .write_all(&body)
            .map_err(|e| format!("write rewritten HTML body: {e}"))?;
        let _ = client_writer.flush();
        return Ok(());
    }

    resp_out.push_str("Connection: close\r\n\r\n");
    client_writer
        .write_all(resp_out.as_bytes())
        .map_err(|e| format!("write response head: {e}"))?;
    client_writer
        .flush()
        .map_err(|e| format!("flush response head: {e}"))?;

    if !has_body {
        return Ok(());
    }
    if resp_chunked {
        let _ = copy_chunked_body(&mut upstream_reader, &mut client_writer);
    } else if let Some(len) = resp_content_length {
        let _ = io::copy(&mut upstream_reader.take(len), &mut client_writer);
    } else {
        let _ = io::copy(&mut upstream_reader, &mut client_writer);
    }
    let _ = client_writer.flush();
    Ok(())
}

/// One staged document's own files, on whichever listener serves it: `GET /webview/<token>`
/// is the document, `GET /asset/<token>/<path>` a package file it loads. A name is this
/// process's when it has the token's shape (48 hex digits); any other path under the two
/// reserved roots answers `None`, so on a proxy listener it goes to the upstream instead.
fn document_response(
    method: &str,
    target: &str,
    documents: &Mutex<HashMap<String, Document>>,
) -> Option<http::Response<Vec<u8>>> {
    let path = target.split(['?', '#']).next().unwrap_or_default();
    let (asset, rest) = match path.strip_prefix("/asset/") {
        Some(rest) => (true, rest),
        None => (false, path.strip_prefix("/webview/")?),
    };
    let (token, tail) = rest.split_once('/').unwrap_or((rest, ""));
    if !is_token(token) {
        return None;
    }
    let documents = documents.lock().unwrap();
    let not_found = || Some(plain_response(http::StatusCode::NOT_FOUND, "no such webview document"));
    // A token's name under the document's root with a tail is nobody's document.
    if !asset && !tail.is_empty() {
        return not_found();
    }
    let document = match documents.values().find(|document| document.token == token) {
        Some(document) => document,
        None => return not_found(),
    };
    Some(if method != "GET" {
        plain_response(http::StatusCode::METHOD_NOT_ALLOWED, "method not allowed")
    } else if asset {
        let decoded_tail = ggs_base::fsx::percent_decode(tail.trim_start_matches('/'));
        let mut response = if decoded_tail.starts_with("__workspace__/") {
            let mut allowed = document.workspace_roots.clone();
            if let Some(parent) = document.home.parent() {
                allowed.push(parent.join("extension-data").to_string_lossy().into_owned());
            }
            serve_workspace_asset(&allowed, tail)
        } else {
            serve_ext_asset_from(&document.home, tail)
        };
        if response.status() == http::StatusCode::OK {
            response.headers_mut().insert(
                http::header::CACHE_CONTROL,
                http::HeaderValue::from_static("private, max-age=3600"),
            );
        }
        response
    } else {
        html_response(&document.html, document.csrf_token.as_deref())
    })
}

fn is_token(token: &str) -> bool {
    token.len() == 48 && token.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn accept_loop(listener: TcpListener, documents: Arc<Mutex<HashMap<String, Document>>>) {
    for stream in listener.incoming() {
        let stream = match stream {
            Ok(stream) => stream,
            Err(_) => {
                std::thread::sleep(Duration::from_millis(50));
                continue;
            }
        };
        let documents = Arc::clone(&documents);
        let _ = std::thread::Builder::new()
            .name("ggs-webview-document".to_owned())
            .spawn(move || {
                if let Err(error) = serve(stream, &documents) {
                    eprintln!("[ext-host] webview document: {error}");
                }
            });
    }
}

fn serve(stream: TcpStream, documents: &Mutex<HashMap<String, Document>>) -> Result<(), String> {
    let _ = stream.set_nodelay(true);
    let mut writer = stream
        .try_clone()
        .map_err(|e| format!("clone the document stream: {e}"))?;
    let mut reader = BufReader::new(stream);
    // Reuse a single loopback TCP connection across multiple asset requests (HTTP/1.1
    // keep-alive) so webviews loading dozens of JS/CSS/font chunks avoid per-asset TCP
    // handshakes and thread spawns.
    for req_idx in 0..64 {
        let timeout = if req_idx == 0 {
            Duration::from_secs(5)
        } else {
            Duration::from_secs(2)
        };
        let _ = reader.get_ref().set_read_timeout(Some(timeout));
        let Some((method, target, keep_alive)) = (match read_request_line(&mut reader) {
            Ok(val) => val,
            Err(_) if req_idx > 0 => return Ok(()),
            Err(e) => return Err(e),
        }) else {
            return Ok(());
        };
        let mut response = document_response(&method, &target, documents)
            .unwrap_or_else(|| plain_response(http::StatusCode::NOT_FOUND, "no such webview document"));
        if keep_alive && req_idx < 63 {
            response.headers_mut().insert(
                http::header::CONNECTION,
                http::HeaderValue::from_static("keep-alive"),
            );
        } else {
            response.headers_mut().insert(
                http::header::CONNECTION,
                http::HeaderValue::from_static("close"),
            );
        }
        write_response(&mut writer, response)?;
        let _ = writer.flush();
        if !keep_alive {
            break;
        }
    }
    Ok(())
}

fn read_request_line(
    reader: &mut BufReader<TcpStream>,
) -> Result<Option<(String, String, bool)>, String> {
    let mut head_bytes = 0usize;
    let mut line = String::new();
    let read = reader
        .read_line(&mut line)
        .map_err(|e| format!("read the document request: {e}"))?;
    if read == 0 {
        return Ok(None);
    }
    head_bytes += read;
    if line == "\r\n" || line == "\n" {
        return Err("webview document request has no request line".to_owned());
    }
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_owned();
    let target = parts.next().unwrap_or_default().to_owned();
    let version = parts.next().unwrap_or("HTTP/1.1");
    let mut keep_alive = version.eq_ignore_ascii_case("HTTP/1.1");
    if !target.starts_with("/webview/") && !target.starts_with("/asset/") {
        return Err("invalid webview document request".to_owned());
    }
    loop {
        line.clear();
        let read = reader
            .read_line(&mut line)
            .map_err(|e| format!("read the document headers: {e}"))?;
        if read == 0 {
            return Err("connection closed inside the document request head".to_owned());
        }
        head_bytes += read;
        if head_bytes > MAX_HEAD_BYTES {
            return Err("webview document request head is too large".to_owned());
        }
        if line == "\r\n" || line == "\n" {
            return Ok(Some((method, target, keep_alive)));
        }
        if let Some((name, value)) = line.trim_end_matches(['\r', '\n']).split_once(':') {
            if name.trim().eq_ignore_ascii_case("connection") {
                let v = value.trim().to_ascii_lowercase();
                if v.contains("close") {
                    keep_alive = false;
                } else if v.contains("keep-alive") {
                    keep_alive = true;
                }
            }
        }
    }
}

fn html_response(html: &str, csrf_token: Option<&str>) -> http::Response<Vec<u8>> {
    let mut response = response(
        http::StatusCode::OK,
        "text/html; charset=utf-8",
        html.as_bytes().to_vec(),
    );
    if let Some(token) = csrf_token {
        if let Ok(value) =
            http::HeaderValue::from_str(&format!("csrfToken={token}; Path=/; SameSite=Lax"))
        {
            response
                .headers_mut()
                .insert(http::header::SET_COOKIE, value);
        }
    }
    response
}

fn plain_response(status: http::StatusCode, text: &str) -> http::Response<Vec<u8>> {
    response(
        status,
        "text/plain; charset=utf-8",
        text.as_bytes().to_vec(),
    )
}

fn response(
    status: http::StatusCode,
    content_type: &'static str,
    body: Vec<u8>,
) -> http::Response<Vec<u8>> {
    http::Response::builder()
        .status(status)
        .header(http::header::CONTENT_TYPE, content_type)
        .header(http::header::CONTENT_LENGTH, body.len())
        .header(http::header::CACHE_CONTROL, "no-store")
        .header(http::header::CONNECTION, "close")
        .header(http::header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .body(body)
        .expect("a valid webview document response")
}

fn write_response(stream: &mut TcpStream, response: http::Response<Vec<u8>>) -> Result<(), String> {
    let (parts, body) = response.into_parts();
    let status = parts.status;
    let reason = status.canonical_reason().unwrap_or("Response");
    write!(stream, "HTTP/1.1 {} {reason}\r\n", status.as_u16())
        .map_err(|e| format!("write the document status: {e}"))?;
    for (name, value) in &parts.headers {
        stream
            .write_all(name.as_str().as_bytes())
            .map_err(|e| format!("write a document header: {e}"))?;
        stream
            .write_all(b": ")
            .map_err(|e| format!("write a document header: {e}"))?;
        stream
            .write_all(value.as_bytes())
            .map_err(|e| format!("write a document header: {e}"))?;
        stream
            .write_all(b"\r\n")
            .map_err(|e| format!("write a document header: {e}"))?;
    }
    stream
        .write_all(b"\r\n")
        .map_err(|e| format!("finish the document headers: {e}"))?;
    stream
        .write_all(&body)
        .map_err(|e| format!("write the document body: {e}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    /// One loopback GET as a patient HTTP client. The staged host's and the proxy's idle
    /// handlers drop a quiet connection after their read timeout, and Windows answers a
    /// drop that leaves request bytes unread with a reset rather than a FIN — so a raw
    /// one-shot socket can see `ConnectionReset` where every real webview's stack
    /// quietly re-connects. The proxy's `unavailable` 502 is retried too: a loaded runner
    /// has refused the upstream connect outright even against a bound, accepting
    /// listener, and the upstream thread still waits behind the refused attempt. Retry
    /// the idempotent GET before concluding the server broke.
    fn loopback_get(address: &str, request: &str) -> String {
        let mut last = "no attempt".to_owned();
        for attempt in 0..4 {
            if attempt > 0 {
                std::thread::sleep(Duration::from_millis(300));
            }
            let Ok(mut stream) = TcpStream::connect(address) else {
                last = "the connect failed".to_owned();
                continue;
            };
            if write!(stream, "{request}").is_err() {
                last = "the request write failed".to_owned();
                continue;
            }
            let mut answer = String::new();
            match stream.read_to_string(&mut answer) {
                Ok(_) if !answer.is_empty() => {
                    if answer.starts_with("HTTP/1.1 502")
                        && answer.contains("unavailable")
                        && attempt < 3
                    {
                        last = "the proxy could not reach its upstream".to_owned();
                        continue;
                    }
                    return answer;
                }
                Ok(_) => last = "the connection closed without an answer".to_owned(),
                Err(error) => last = error.to_string(),
            }
        }
        panic!("loopback GET {address} never answered — {last}");
    }

    #[test]
    fn a_staged_document_loads_from_loopback_and_keeps_its_url_across_replacement() {
        let owner = format!("test webview {}", std::process::id());
        let first = webview_document(&owner, "<html>first</html>".to_owned()).unwrap();
        assert!(first.starts_with("http://127.0.0.1:"));
        assert!(!first.contains(&owner));
        let second = webview_document(&owner, "<html>second</html>".to_owned()).unwrap();
        assert_eq!(second, first);

        let url = first.strip_prefix("http://").unwrap();
        let (address, path) = url.split_once('/').unwrap();
        let answer = loopback_get(
            address,
            &format!("GET /{path} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n"),
        );
        assert!(answer.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(answer.ends_with("<html>second</html>"));
        assert!(
            answer.contains("cache-control: no-store\r\n")
                || answer.contains("Cache-Control: no-store\r\n")
        );
    }

    #[test]
    fn package_assets_load_through_the_documents_token_confined_origin() {
        let home = tempfile::tempdir().unwrap();
        let package = home.path().join("acme.demo-1.0.0");
        std::fs::create_dir_all(&package).unwrap();
        std::fs::write(
            package.join("bridge.js"),
            "window.antigravityBridge = true;\n",
        )
        .unwrap();
        let owner = format!("test webview assets {}", std::process::id());
        let document_url = webview_document_with_assets(
            &owner,
            "<html><script src=\"ggs://localhost/acme.demo-1.0.0/bridge.js\"></script></html>"
                .to_owned(),
            home.path().to_path_buf(),
        )
        .unwrap();
        let token = document_url.rsplit('/').next().unwrap();
        let asset_url = format!(
            "http://127.0.0.1:{}/asset/{token}/acme.demo-1.0.0/bridge.js",
            document_url
                .strip_prefix("http://127.0.0.1:")
                .unwrap()
                .split('/')
                .next()
                .unwrap()
        );
        let url = asset_url.strip_prefix("http://").unwrap();
        let (address, path) = url.split_once('/').unwrap();
        let answer = loopback_get(
            address,
            &format!("GET /{path} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n"),
        );
        assert!(answer.starts_with("HTTP/1.1 200 OK\r\n"), "{answer}");
        assert!(
            answer.ends_with("window.antigravityBridge = true;\n"),
            "{answer}"
        );

        let url = document_url.strip_prefix("http://").unwrap();
        let (address, path) = url.split_once('/').unwrap();
        let document = loopback_get(
            address,
            &format!("GET /{path} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n"),
        );
        assert!(document.contains(&asset_url), "{document}");
        assert!(!document.contains("ggs://localhost"), "{document}");
    }

    #[test]
    fn embedded_loopback_iframe_is_proxied_and_frame_ancestors_stripped() {
        // Spin up a mock upstream server that sets a restrictive frame-ancestors CSP
        // and X-Frame-Options header.
        let upstream = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let upstream_port = upstream.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            let (mut conn, _) = upstream.accept().unwrap();
            let mut reader = BufReader::new(conn.try_clone().unwrap());
            let (req_line, headers) = read_http_head(&mut reader).unwrap().unwrap();
            assert!(req_line.starts_with("GET /?extensionView=true HTTP/1.1"));
            let host_hdr = headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("host"))
                .map(|(_, v)| v.as_str())
                .unwrap_or("");
            assert_eq!(host_hdr, format!("127.0.0.1:{upstream_port}"));
            let body = "<html>agent-ok</html>";
            write!(
                conn,
                "HTTP/1.1 200 OK\r\n\
                 Content-Type: text/html\r\n\
                 Content-Security-Policy: default-src 'self'; frame-ancestors vscode-webview: http://127.0.0.1:*; script-src 'self'\r\n\
                 X-Frame-Options: SAMEORIGIN\r\n\
                 Content-Length: {}\r\n\
                 Connection: close\r\n\r\n{}",
                body.len(),
                body
            )
            .unwrap();
        });

        let owner = format!("test webview proxy {}", std::process::id());
        let doc_url = webview_document(
            &owner,
            format!(
                "<html><iframe id=\"jetski-frame\" src=\"http://127.0.0.1:{upstream_port}/?extensionView=true#t=abc\"></iframe></html>"
            ),
        )
        .unwrap();

        // Fetch the staged document and confirm the iframe URL was rewritten to a proxy port.
        let stripped = doc_url.strip_prefix("http://").unwrap();
        let (address, path) = stripped.split_once('/').unwrap();
        let doc = loopback_get(
            address,
            &format!("GET /{path} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n"),
        );
        let upstream_origin = format!("http://127.0.0.1:{upstream_port}");
        assert!(
            !doc.contains(&upstream_origin),
            "upstream port should be rewritten: {doc}"
        );
        let proxy_start = doc.find("src=\"http://127.0.0.1:").unwrap() + "src=\"http://".len();
        let proxy_addr = doc[proxy_start..].split('/').next().unwrap().to_owned();
        // The document came from the SAME listener its nested page is proxied through: one
        // origin for the page and the agent iframe inside it (the mirror's in-frame
        // recorder reads the nested page only because the two share it).
        assert_eq!(address, proxy_addr, "the staged document and its nested iframe must share one origin");
        assert!(doc_url.starts_with(&format!("http://{proxy_addr}/webview/")));

        // Request the proxied page and verify frame-ancestors & X-Frame-Options are gone
        // while other CSP directives and the body survive intact.
        let proxied = loopback_get(
            &proxy_addr,
            &format!("GET /?extensionView=true HTTP/1.1\r\nHost: {proxy_addr}\r\nConnection: close\r\n\r\n"),
        );
        assert!(proxied.starts_with("HTTP/1.1 200 OK\r\n"), "{proxied}");
        assert!(
            !proxied.to_ascii_lowercase().contains("frame-ancestors"),
            "{proxied}"
        );
        assert!(
            !proxied.to_ascii_lowercase().contains("x-frame-options"),
            "{proxied}"
        );
        assert!(
            proxied.contains("Content-Security-Policy: default-src 'self'; script-src 'self'\r\n"),
            "{proxied}"
        );
        assert!(proxied.ends_with("<html>agent-ok</html>"), "{proxied}");
        handle.join().unwrap();
    }

    #[test]
    fn strip_frame_ancestors_handles_single_and_multi_directive_policies() {
        assert_eq!(strip_frame_ancestors("frame-ancestors 'none'"), "");
        assert_eq!(
            strip_frame_ancestors(
                "default-src 'self'; FRAME-ANCESTORS http://127.0.0.1:*; img-src data:"
            ),
            "default-src 'self'; img-src data:"
        );
        assert_eq!(
            strip_frame_ancestors("frame-ancestors 'self', default-src 'none'; script-src 'self'"),
            "default-src 'none'; script-src 'self'"
        );
    }

    #[test]
    fn bootstrap_token_comes_from_the_embedded_url_hash() {
        let html =
            "<iframe src=\"http://127.0.0.1:1234/?extensionView=true#t=one-time-token\"></iframe>";
        assert_eq!(
            bootstrap_csrf_token(html).as_deref(),
            Some("one-time-token")
        );
        assert_eq!(bootstrap_csrf_token("<html></html>"), None);
        assert_eq!(bootstrap_csrf_token("<iframe src=\"#t=\"></iframe>"), None);
    }

    #[test]
    fn bootstrap_token_response_sets_the_cookie_without_native_webview_calls() {
        let response = html_response("<html></html>", Some("one-time-token"));
        let cookie = response.headers()[http::header::SET_COOKIE]
            .to_str()
            .unwrap();
        assert!(cookie.starts_with("csrfToken=one-time-token;"), "{cookie}");
    }

    #[test]
    fn a_missing_document_is_a_bounded_404() {
        let response = plain_response(http::StatusCode::NOT_FOUND, "no such webview document");
        assert_eq!(response.status(), http::StatusCode::NOT_FOUND);
        assert_eq!(response.headers()[http::header::CONTENT_LENGTH], "24");
        assert_eq!(response.body(), b"no such webview document");
    }

    #[test]
    fn empty_and_oversized_documents_are_refused_before_the_listener_starts() {
        assert!(webview_document("", "x".to_owned()).is_err());
        assert!(webview_document("owner", "x".repeat(MAX_DOCUMENT_BYTES + 1)).is_err());
    }

    #[test]
    fn proxy_strips_secure_and_domain_from_set_cookie() {
        assert_eq!(
            rewrite_proxy_set_cookie("sid=abc123; Path=/; Domain=localhost; Secure; Partitioned; HttpOnly; SameSite=None"),
            "sid=abc123; Path=/; HttpOnly; SameSite=Lax"
        );
        assert_eq!(
            rewrite_proxy_set_cookie("csrf=xyz; Secure"),
            "csrf=xyz"
        );
    }

    #[test]
    fn proxy_strips_interactive_widget_from_proxied_html() {
        let upstream = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let upstream_port = upstream.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            let (mut conn, _) = upstream.accept().unwrap();
            let mut reader = BufReader::new(conn.try_clone().unwrap());
            let (_req_line, headers) = read_http_head(&mut reader).unwrap().unwrap();
            assert!(
                !headers
                    .iter()
                    .any(|(k, _)| k.eq_ignore_ascii_case("accept-encoding")),
                "Accept-Encoding should be stripped on HTML requests"
            );
            let body = "<!doctype html><head><meta name=\"viewport\" content=\"width=device-width, initial-scale=1, interactive-widget=resizes-content\"></head><body>ok</body>";
            write!(
                conn,
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n{}\r\n0\r\n\r\n",
                body.len(),
                body
            )
            .unwrap();
        });

        let owner = format!("test webview viewport proxy {}", std::process::id());
        let doc_url = webview_document(
            &owner,
            format!("<html><iframe src=\"http://127.0.0.1:{upstream_port}/c/test-id\"></iframe></html>"),
        )
        .unwrap();
        let stripped = doc_url.strip_prefix("http://").unwrap();
        let (address, path) = stripped.split_once('/').unwrap();
        let doc = loopback_get(
            address,
            &format!("GET /{path} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n"),
        );
        let proxy_start = doc.find("src=\"http://127.0.0.1:").unwrap() + "src=\"http://".len();
        let proxy_addr = doc[proxy_start..].split('/').next().unwrap().to_owned();

        let proxied = loopback_get(
            &proxy_addr,
            &format!(
                "GET /c/test-id HTTP/1.1\r\nHost: {proxy_addr}\r\nAccept: text/html\r\nAccept-Encoding: gzip, deflate\r\nConnection: close\r\n\r\n"
            ),
        );
        let expected_body = "<!doctype html><head><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"></head><body>ok</body>";
        assert!(!proxied.contains("interactive-widget"), "{proxied}");
        assert!(
            proxied.contains(&format!("Content-Length: {}\r\n", expected_body.len())),
            "{proxied}"
        );
        assert!(proxied.ends_with(expected_body), "{proxied}");
        handle.join().unwrap();
    }

    #[test]
    fn a_staged_documents_package_files_load_from_its_nested_servers_listener() {
        let home = tempfile::tempdir().unwrap();
        let package = home.path().join("acme.demo-1.0.0");
        std::fs::create_dir_all(&package).unwrap();
        std::fs::write(package.join("bridge.js"), "window.bridge = true;\n").unwrap();
        let upstream = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let upstream_port = upstream.local_addr().unwrap().port();
        // Exactly one request may reach the upstream — the one whose name is not a token's.
        let served = std::thread::spawn(move || {
            let (mut conn, _) = upstream.accept().unwrap();
            let mut reader = BufReader::new(conn.try_clone().unwrap());
            let (req_line, _) = read_http_head(&mut reader).unwrap().unwrap();
            let body = "upstream-owns-this-path";
            write!(
                conn,
                "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            )
            .unwrap();
            req_line
        });
        let owner = format!("test webview same-origin assets {}", std::process::id());
        let doc_url = webview_document_with_assets(
            &owner,
            format!(
                "<html><head><script src=\"ggs://localhost/acme.demo-1.0.0/bridge.js\"></script></head><body><iframe src=\"http://127.0.0.1:{upstream_port}/#t=abc\"></iframe></body></html>"
            ),
            home.path().to_path_buf(),
        )
        .unwrap();
        let token = doc_url.rsplit('/').next().unwrap();
        let address = doc_url
            .strip_prefix("http://")
            .unwrap()
            .split('/')
            .next()
            .unwrap()
            .to_owned();
        let get = |target: &str| {
            loopback_get(
                &address,
                &format!("GET {target} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n"),
            )
        };
        // The asset URL the document carries is on the nested server's listener, not the
        // document host's own port.
        let document = get(&format!("/webview/{token}"));
        assert!(document.contains(&format!("http://{address}/asset/{token}/acme.demo-1.0.0/bridge.js")), "{document}");
        assert!(!document.contains("ggs://localhost"), "{document}");
        let asset = get(&format!("/asset/{token}/acme.demo-1.0.0/bridge.js"));
        assert!(asset.starts_with("HTTP/1.1 200 OK\r\n"), "{asset}");
        assert!(asset.ends_with("window.bridge = true;\n"), "{asset}");
        // A missing package file and a token with a tail are this listener's own 404s.
        assert!(get(&format!("/asset/{token}/acme.demo-1.0.0/missing.js")).starts_with("HTTP/1.1 404"));
        assert!(get(&format!("/webview/{token}/extra")).starts_with("HTTP/1.1 404"));
        // A name that is not a token's is nobody's here: the upstream's path, proxied. (It
        // is the ONLY request that reached the upstream — the files above never did.)
        assert!(get("/webview/not-a-token").ends_with("upstream-owns-this-path"));
        assert!(served.join().unwrap().starts_with("GET /webview/not-a-token "));
        // The loopback asset route (the remote copy's way to this origin) answers off the
        // proxy LISTENER's port — the table's keys are the upstreams', its values the
        // listeners', and the copy addresses the listener — and refuses a port this process
        // never stood up before any connection is made.
        let proxy_port = address.rsplit(':').next().and_then(|port| port.parse::<u16>().ok()).unwrap();
        assert_ne!(proxy_port, upstream_port);
        assert_eq!(host().unwrap().proxies.lock().unwrap().get(&upstream_port), Some(&proxy_port));
        let (status, _, body) = loopback_asset(proxy_port, &format!("webview/{token}"));
        assert_eq!(status, 200);
        let document = String::from_utf8(body).unwrap();
        assert!(document.contains(&format!("http://{address}/asset/{token}/acme.demo-1.0.0/bridge.js")), "the staged document, off its own listener: {document}");
        let (status, _, _) = loopback_asset(1, "webview/x");
        assert_eq!(status, 404);
        // The proxy's own upstream passes the gate too (a page may still name its real
        // port): its listener is gone with the thread above, so it is the CONNECTION that
        // fails — never the refusal a port this process never stood up answers.
        let (status, _, body) = loopback_asset(upstream_port, "x");
        assert_eq!(status, 502);
        assert_eq!(String::from_utf8(body).unwrap(), "the staged webview listener is down");
    }

    #[test]
    fn loopback_asset_names_a_staged_listener_alone() {
        let owner = format!("test loopback asset {}", std::process::id());
        let doc_url = webview_document(&owner, "<html>loopback</html>".to_owned()).unwrap();
        let (port, token) = doc_url
            .strip_prefix("http://127.0.0.1:")
            .unwrap()
            .split_once("/webview/")
            .unwrap();
        let target = format!("__loopback__/{port}/webview/{token}");
        assert_eq!(
            parse_loopback_asset(&target),
            Some((port.parse::<u16>().unwrap(), format!("webview/{token}")))
        );
        // A query rides along; a fragment never does.
        assert_eq!(
            parse_loopback_asset("__loopback__/43110/jetbox.css?v=2"),
            Some((43110, "jetbox.css?v=2".to_owned()))
        );
        for refused in [
            "__loopback__/43110",
            "__loopback__/43110/",
            "__loopback__/43110//x",
            "__loopback__/43110/../x",
            "__loopback__/43110/./x",
            "__loopback__/70000/x",
            "__loopback__/12ab/x",
            "__loopback__/0/x",
            "__loopback__/43110/x\r\nHost: evil",
            "__loopback__/43110/x y",
            "__loopback__/43110/x#f",
            "assets/__loopback__/43110/x",
            "__loopback__",
        ] {
            assert_eq!(parse_loopback_asset(refused), None, "{refused:?}");
        }

        // The document host's own port is staged: its document answers.
        let (status, content_type, body) = loopback_asset(
            port.parse::<u16>().unwrap(),
            &format!("webview/{token}"),
        );
        assert_eq!(status, 200);
        assert!(content_type.starts_with("text/html"));
        assert!(String::from_utf8(body).unwrap().ends_with("<html>loopback</html>"));
        // Any other loopback port — a server this process never stood up — is refused
        // before a connection is made, whatever answers on it.
        let (status, _, body) = loopback_asset(1, "webview/x");
        assert_eq!(status, 404);
        assert_eq!(String::from_utf8(body).unwrap(), "not a staged webview listener");
    }

    #[test]
    fn loopback_css_rebases_root_absolute_urls() {
        assert_eq!(
            rebase_css_root_urls(
                "a{src:url('/fonts/a.woff2')}b{src:url(\"/img/x.svg\")}c{src:url(//cdn/y)}d{src:url(data:text/css,z)}",
                0
            ),
            "a{src:url('fonts/a.woff2')}b{src:url(\"img/x.svg\")}c{src:url(//cdn/y)}d{src:url(data:text/css,z)}"
        );
        assert_eq!(
            rebase_css_root_urls("a{src:url(/fonts/a.woff2)}", 2),
            "a{src:url(../../fonts/a.woff2)}"
        );
    }
}
