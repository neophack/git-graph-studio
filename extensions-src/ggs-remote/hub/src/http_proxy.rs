//! The HTTP half of `/u/<uuid>/…` (docs/ggs-remote-plan.md §20.4, §20.5): one request
//! becomes one tunnel session — the `HTTP_REQ` head (path stripped of the prefix, the
//! forwarded headers, the client IP, the base path), the body as RAW chunks, the answer
//! streamed back as `HTTP_RES` + chunks. The workbench's immutable assets (identical on
//! every PC) are served from a shared cache without waking the tunnel (§20.6).

use axum::body::Body;
use axum::extract::Request;
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use futures_util::Stream;
use std::future::Future;
use std::net::IpAddr;
use std::pin::Pin;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::sync::mpsc;

use crate::audit::mask_path;
use crate::frame::{flag, ty, Frame};
use crate::front::{forward_headers, hub_extras};
use crate::msg::{ConnClose, HttpReq, HttpRes};
use crate::state::{Hub, ToConn, Tunnel};

/// Request bodies are small JSON — file uploads cross as WS `UPLOAD` frames (§7.3); a bigger
/// HTTP body is refused rather than buffered.
const MAX_REQUEST_BODY: usize = 1 << 20;
/// The largest asset the shared cache keeps.
const CACHE_ENTRY_CAP: usize = 2 << 20;
/// The PC may accept a request and never answer it (a hung or hostile daemon): the browser
/// hears a 504 instead of a request that hangs forever — and the session slot frees either
/// way (the `SessionSlot` guard below).
const HEAD_TIMEOUT: Duration = Duration::from_secs(30);

/// The shared cache's key (§20.6): only the workbench's app-asset shape `/w/<inst>/v/<ver>/…`
/// is keyed, with the per-window instance segment normalized away — every PC ships the same
/// bytes for the same version and hashed name whatever its window ids are (`ggs-<pid>`), and
/// a key that kept them never matched across PCs. Only immutable-marked answers are ever
/// stored (see below), so nothing per-PC — API answers, package files, downloads — can land
/// under it.
fn encoding_bucket(headers: &HeaderMap) -> &'static str {
    let accept = headers
        .get(header::ACCEPT_ENCODING)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if accept.split(',').any(|part| part.trim().starts_with("br")) {
        "br"
    } else if accept
        .split(',')
        .any(|part| part.trim().starts_with("gzip"))
    {
        "gzip"
    } else {
        "id"
    }
}

fn cache_key_of(
    method: &Method,
    link: &str,
    rest: &str,
    query: &str,
    conditional: bool,
    enc: &str,
) -> Option<String> {
    if method != Method::GET || !query.is_empty() || conditional {
        return None;
    }
    let after_inst = rest.strip_prefix("w/")?.splitn(3, '/');
    let mut parts = after_inst;
    let _inst = parts.next()?; // per-window (`ggs-<pid>`): not part of the key
    if parts.next()? != "v" {
        return None; // `/w/<inst>/ggs/<tok>/…` package files ride their own tunnel
    }
    let tail = parts.next()?; // the tail is a single segment: the path wildcard
                              // The PC's link id is part of the key (audit H-2, 2026-10-13): cross-PC dedup let
                              // any keyholder's daemon poison an entry that every other PC's browsers then ran
                              // as same-origin script. Losing that dedup costs some bytes; the isolation is the
                              // point of a relay.
    Some(format!("{link}/w/_/v/{tail}|{enc}"))
}

pub fn peer_ip(hub: &Hub, peer: IpAddr, request: &Request) -> IpAddr {
    if peer_trusted(hub, peer) {
        if let Some(ip) = request
            .headers()
            .get("x-forwarded-for")
            .and_then(|v| v.to_str().ok())
            // The RIGHTMOST hop is the one the immediate trusted proxy appended; the
            // leftmost is a client-forged value that survived the append (audit H-1).
            .and_then(|v| v.rsplit(',').next())
            .and_then(|v| v.trim().parse().ok())
        {
            return ip;
        }
    }
    peer
}

/// Whether the DIRECT peer may speak the forwarded headers (§20.6): the loopback front
/// proxy under `trust_proxy`, or an address inside `trusted_proxies` — parsed once at
/// start, not per request.
pub fn peer_trusted(hub: &Hub, peer: IpAddr) -> bool {
    (hub.config.trust_proxy && peer.is_loopback())
        || hub.trusted_nets.iter().any(|net| net.contains(&peer))
}

/// The two addresses one browser request carries at the Hub: `peer` is the DIRECT socket
/// address (the trusted-proxy gate for the headers the Hub itself stamps — never a
/// browser's own word), `client` the address behind the proxy chain (`peer_ip`'s answer)
/// — what the PC and the rate limiters see.
#[derive(Clone, Copy)]
pub struct Addresses {
    pub peer: IpAddr,
    pub client: IpAddr,
}

pub async fn proxy(
    hub: Arc<Hub>,
    tunnel: Arc<Tunnel>,
    uuid: String,
    rest: String,
    base_path: String,
    addr: Addresses,
    request: Request,
) -> Response {
    let Addresses { peer, client: ip } = addr;
    hub.counters.http_requests.fetch_add(1, Ordering::Relaxed);
    let method = request.method().clone();
    // `rest` is the axum wildcard capture and never carries a leading slash, so the login
    // path matches it exactly — `ends_with("/api/login")` never matched "api/login" (the
    // pattern is a character longer) and this limiter never ran at all.
    if method == Method::POST && rest == "api/login" && !hub.login_entry(ip, &uuid) {
        return too_many_requests();
    }
    let query = request.uri().query().unwrap_or_default().to_owned();
    let headers = request.headers().clone();
    let conditional = headers.contains_key(header::IF_NONE_MATCH)
        || headers.contains_key(header::IF_MODIFIED_SINCE)
        || headers.contains_key(header::RANGE);
    let cache_key = cache_key_of(
        &method,
        &uuid,
        &rest,
        &query,
        conditional,
        encoding_bucket(&headers),
    );

    if let Some(key) = &cache_key {
        if let Some(cached) = hub.cache_get(key) {
            crate::debug!("cache hit for {key}");
            return cached.into_response();
        }
    }

    let body = match axum::body::to_bytes(request.into_body(), MAX_REQUEST_BODY).await {
        Ok(body) => body,
        Err(_) => return StatusCode::PAYLOAD_TOO_LARGE.into_response(),
    };

    let session = hub.alloc_session();
    // The slot owns the session entry from here: reserved against the ceiling in one
    // critical section (a check-then-insert race let a burst of concurrent requests each
    // pass the check before any insert, overshooting `sessions_per_tunnel` without bound),
    // and a request whose browser vanishes before the PC's answer head arrives is
    // cancelled mid-await, which before this guard never revisited its entry — a tunnel's
    // ceiling slowly filled with ghosts until every request 429'd.
    let (conn_tx, mut conn_rx) = mpsc::unbounded_channel::<ToConn>();
    if !tunnel.reserve_conn(hub.config.sessions_per_tunnel, session, conn_tx) {
        return too_many_requests();
    }
    let mut slot = SessionSlot {
        tunnel: tunnel.clone(),
        session,
        armed: true,
    };

    let mut head = HttpReq {
        method: method.as_str().to_owned(),
        path: format!("/{rest}"),
        query,
        headers: forward_headers(&headers),
        ip: ip.to_string(),
        base_path: base_path.clone(),
    };
    for (name, value) in hub_extras(&hub, peer, &base_path, ip, &headers) {
        head.headers.insert(name, value);
    }
    let mut frames = vec![Frame::msgpack(ty::HTTP_REQ, &head).with_session(session)];
    if body.is_empty() {
        frames.push(Frame::raw(ty::HTTP_REQ, session, Vec::new()).with_flags(flag::FIN));
    } else {
        frames.extend(body_frames(session, &body));
        if let Some(last) = frames.last_mut() {
            last.flags |= flag::FIN;
        }
    }
    // One encode pass — the old pair of loops encoded every frame twice (once for the
    // byte counter, once inside `send`) on every proxied request.
    let mut uplink = 0u64;
    let mut encoded = Vec::with_capacity(frames.len());
    for frame in frames {
        let bytes = frame.encode();
        uplink += bytes.len() as u64;
        encoded.push(bytes);
    }
    hub.counters.bytes_down.fetch_add(uplink, Ordering::Relaxed);
    // The uplink rides the same daily budget the answers do (§20.8) — an asymmetric
    // budget let a logged-in browser push 1 MiB bodies at the http rate without spending
    // a byte of it, while every answer the PC sent back paid.
    if !tunnel.spend(uplink) {
        return budget_spent();
    }
    for bytes in encoded {
        if tunnel.tx.send(bytes).is_err() {
            return gone_offline();
        }
    }

    // The answer's head first; its body streams after it. A PC that never sends one runs
    // out the clock — the slot frees with the return either way.
    let http = match tokio::time::timeout(HEAD_TIMEOUT, wait_head(&mut conn_rx)).await {
        Ok(Some(head)) => head,
        Ok(None) => return gone_offline(),
        Err(_) => return gateway_timeout(),
    };
    // The streamed body owns the session from here — its drop is the cleanup.
    slot.disarm();
    let status = StatusCode::from_u16(http.status).unwrap_or(StatusCode::BAD_GATEWAY);
    if hub.audit.enabled() {
        hub.audit.log(
            "http",
            &[
                ("uuid", serde_json::json!(uuid)),
                ("ip", serde_json::json!(ip.to_string())),
                ("method", serde_json::json!(method.as_str())),
                ("path", serde_json::json!(mask_path(&format!("/{rest}")))),
                ("status", serde_json::json!(http.status)),
                (
                    "content_type",
                    serde_json::json!(header_of(&http.headers, "content-type").unwrap_or_default()),
                ),
                (
                    "content_length",
                    serde_json::json!(header_of(&http.headers, "content-length")),
                ),
            ],
        );
    }
    let builder = Response::builder().status(status);
    let mut builder = apply_proxied_headers(builder, &http.headers, &base_path);
    // The sign-out ends the Hub-side login with the daemon's own (§20.14): one password
    // signed in on both halves, one sign-out leaves both — revoke server-side too so a
    // previously copied `ggsrh` cookie cannot keep working after logout.
    if method == Method::POST && rest == "api/logout" && status.is_success() {
        if let Some(token) = crate::login::cookie_token(&headers) {
            hub.revoke_link_session(&uuid, &token);
        }
        let secure = cookie_secure(&hub, peer, &headers);
        let cookie = format!(
            "{}=; HttpOnly; SameSite=Strict; Path={base_path}; Max-Age=0{}",
            crate::login::COOKIE,
            if secure { "; Secure" } else { "" }
        );
        if let Ok(value) = HeaderValue::from_str(&cookie) {
            builder = builder.header(header::SET_COOKIE, value);
        }
    }

    // Decided on the PC's own answer head (`http.headers`), not on the response builder:
    // the builder's framing headers are the Hub's to write, and the live response no
    // longer carries the PC's content-length at all (the header-hygiene drop).
    let cacheable = cache_key.is_some()
        && status == StatusCode::OK
        && http
            .headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("cache-control"))
            .and_then(|(_, value)| value.parse::<String>().ok())
            .is_some_and(|v| v.contains("immutable"))
        && http
            .headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
            .and_then(|(_, value)| value.parse::<usize>().ok())
            .is_some_and(|len| len <= CACHE_ENTRY_CAP);

    let body = ProxyBody {
        rx: Some(conn_rx),
        buffered: Vec::new(),
        cache: cacheable.then(|| (hub.clone(), cache_key.clone().unwrap_or_default())),
        store: http,
        tunnel: tunnel.clone(),
        session,
        done: false,
        idle: Some(Box::pin(tokio::time::sleep(BODY_IDLE))),
    };
    builder
        .body(Body::from_stream(body))
        .unwrap_or_else(|_| bad_gateway())
}

/// Copy proxied response headers from a daemon onto a Hub response builder while enforcing
/// same-origin tenant isolation across `/u/<uuid>/` links:
/// - hop-by-hop headers, `content-length`, and `clear-site-data` are stripped;
/// - `set-cookie` cannot forge/overwrite the Hub's own `ggsrh` cookie, cannot set `Domain`,
///   and always has its `Path` forced to `base_path` (prevents cross-link cookie tossing);
/// - `service-worker-allowed` is constrained to `base_path` (prevents a hostile daemon from
///   claiming origin-wide `/` Service Worker scope over other users' links).
pub(crate) fn apply_proxied_headers(
    mut builder: axum::http::response::Builder,
    headers: &[(String, String)],
    base_path: &str,
) -> axum::http::response::Builder {
    for (name, value) in headers {
        if name.eq_ignore_ascii_case("transfer-encoding")
            || name.eq_ignore_ascii_case("connection")
            || name.eq_ignore_ascii_case("keep-alive")
            || name.eq_ignore_ascii_case("content-length")
            || name.eq_ignore_ascii_case("clear-site-data")
        {
            continue;
        }
        if name.eq_ignore_ascii_case("set-cookie") {
            if let Some(clean) = sanitize_set_cookie(value, base_path) {
                if let Ok(hv) = HeaderValue::from_str(&clean) {
                    builder = builder.header(header::SET_COOKIE, hv);
                }
            }
            continue;
        }
        if name.eq_ignore_ascii_case("service-worker-allowed") {
            let trimmed = value.trim();
            let allowed = if trimmed.starts_with(base_path)
                && !trimmed.contains("..")
                && !trimmed.contains('\\')
                && !trimmed.contains('%')
            {
                trimmed
            } else {
                base_path
            };
            if !builder
                .headers_ref()
                .is_some_and(|set| set.contains_key("service-worker-allowed"))
            {
                if let Ok(hv) = HeaderValue::from_str(allowed) {
                    builder = builder.header("service-worker-allowed", hv);
                }
            }
            continue;
        }
        if let (Ok(name), Ok(value)) = (
            HeaderName::from_bytes(name.as_bytes()),
            HeaderValue::from_str(value),
        ) {
            if builder
                .headers_ref()
                .is_some_and(|set| set.contains_key(&name))
            {
                continue;
            }
            builder = builder.header(name, value);
        }
    }
    builder
}

/// Confine a daemon-supplied `Set-Cookie` to `base_path` and block attempts to overwrite
/// the Hub's own `ggsrh` cookie.
fn sanitize_set_cookie(raw: &str, base_path: &str) -> Option<String> {
    let mut parts = raw.split(';');
    let first = parts.next()?.trim();
    let (cookie_name, _) = first.split_once('=')?;
    if cookie_name
        .trim()
        .eq_ignore_ascii_case(crate::login::COOKIE)
    {
        return None;
    }
    let mut kept = vec![first.to_owned()];
    for attr in parts {
        let trimmed = attr.trim();
        if trimmed.is_empty() {
            continue;
        }
        let attr_name = trimmed.split_once('=').map_or(trimmed, |(k, _)| k).trim();
        if attr_name.eq_ignore_ascii_case("path") || attr_name.eq_ignore_ascii_case("domain") {
            continue;
        }
        kept.push(trimmed.to_owned());
    }
    kept.push(format!("Path={base_path}"));
    Some(kept.join("; "))
}

/// One case-insensitive header out of a `HttpRes` head.
fn header_of(headers: &[(String, String)], name: &str) -> Option<String> {
    headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.clone())
}

/// Chunk `MAX_PAYLOAD` at a time; the caller marks the last FIN.
pub(crate) fn body_frames(session: u32, body: &[u8]) -> Vec<Frame> {
    body.chunks(crate::frame::MAX_PAYLOAD)
        .map(|chunk| Frame::raw(ty::HTTP_REQ, session, chunk.to_vec()))
        .collect()
}

pub(crate) async fn wait_head(rx: &mut mpsc::UnboundedReceiver<ToConn>) -> Option<HttpRes> {
    loop {
        match rx.recv().await {
            Some(ToConn::Bytes(bytes)) => {
                let Some(frame) =
                    Frame::decode_all(&bytes).and_then(|frames| frames.into_iter().next())
                else {
                    continue;
                };
                if frame.ty == ty::HTTP_RES {
                    return frame.decode_msgpack::<HttpRes>();
                }
            }
            Some(ToConn::Close { .. }) | None => return None,
        }
    }
}

/// The `Secure` mark a link cookie carries: the scheme the browser actually spoke — a
/// front proxy's `x-forwarded-proto` when THIS request's direct peer is one of the
/// trusted proxies (`peer_trusted`, the same gate `peer_ip` applies), else this Hub's
/// own TLS mode (the daemon's own rule, §7.6, applied to the Hub's cookie). The global
/// `trust_proxy` flag alone must not open it: with `trusted_proxies` set and the Hub
/// bound publicly, a browser speaking to the port directly could otherwise forge the
/// attribute onto its own cookies.
pub(crate) fn cookie_secure(hub: &Hub, peer: IpAddr, headers: &HeaderMap) -> bool {
    if peer_trusted(hub, peer) {
        if let Some(proto) = headers
            .get("x-forwarded-proto")
            .and_then(|v| v.to_str().ok())
            .filter(|v| !v.is_empty())
        {
            return proto.eq_ignore_ascii_case("https");
        }
    }
    hub.config.tls.mode != crate::config::TlsMode::None
}

/// Ownership of one session slot on a tunnel, from the request's entry into the table
/// until the PC's answer head arrives: freed on drop — removed from the table, closed
/// toward the PC — however the request leaves, cancellation included. Once the head lands
/// the streamed body takes the session over (`disarm`) — its own drop is the cleanup then.
pub(crate) struct SessionSlot {
    pub(crate) tunnel: Arc<Tunnel>,
    pub(crate) session: u32,
    pub(crate) armed: bool,
}

impl SessionSlot {
    /// Hand the session to the streamed answer body: its drop frees the slot from here on.
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for SessionSlot {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        self.tunnel.conns.lock().unwrap().remove(&self.session);
        let _ = self.tunnel.send(&Frame::msgpack(
            ty::CONN_CLOSE,
            &ConnClose {
                session: self.session,
                code: 1000,
                reason: String::new(),
            },
        ));
    }
}

/// The streamed answer body: decodes the PC's RAW chunks, tees into the shared cache when the
/// head said the asset is immutable, and frees the tunnel session when it ends (or drops).
struct ProxyBody {
    rx: Option<mpsc::UnboundedReceiver<ToConn>>,
    buffered: Vec<u8>,
    cache: Option<(Arc<Hub>, String)>,
    store: HttpRes,
    tunnel: Arc<Tunnel>,
    session: u32,
    done: bool,
    /// The idle-gap deadline (audit M-3, 2026-10-13): the 30 s head timeout bounded only
    /// the answer's head — a body that never trickles another byte held one of the eight
    /// session slots and the browser connection forever. Thirty seconds between chunks,
    /// renewed by every chunk, ends the response instead.
    idle: Option<std::pin::Pin<Box<tokio::time::Sleep>>>,
}

/// The largest gap between body chunks before the response is terminated.
const BODY_IDLE: std::time::Duration = std::time::Duration::from_secs(30);

impl ProxyBody {
    /// A buffer that reached the head's content-length is the whole asset: finish the
    /// store. The FIN branch below is the ordinary path, but a client that disconnects the
    /// moment its bytes arrive (hyper stops polling once content-length is written) must
    /// not lose the cache entry.
    fn store_if_complete(&mut self) {
        let Some((hub, key)) = self.cache.clone() else {
            return;
        };
        let complete = self.store.headers.iter().any(|(name, value)| {
            name.eq_ignore_ascii_case("content-length") && value == &self.buffered.len().to_string()
        });
        if complete {
            hub.cache_store(&key, &self.store, std::mem::take(&mut self.buffered));
        }
    }

    fn cleanup(&self) {
        self.tunnel.conns.lock().unwrap().remove(&self.session);
        let _ = self.tunnel.send(&Frame::msgpack(
            ty::CONN_CLOSE,
            &ConnClose {
                session: self.session,
                code: 1000,
                reason: String::new(),
            },
        ));
    }
}

impl Drop for ProxyBody {
    fn drop(&mut self) {
        self.store_if_complete();
        self.cleanup();
    }
}

impl Stream for ProxyBody {
    type Item = Result<Bytes, std::io::Error>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        if this.done {
            return Poll::Ready(None);
        }
        let Some(rx) = this.rx.as_mut() else {
            return Poll::Ready(None);
        };
        if let Some(deadline) = this.idle.as_mut() {
            if std::pin::pin!(deadline.as_mut()).poll(cx).is_ready() {
                this.done = true;
                crate::warn!("body idle timeout on session {}", this.session);
                return Poll::Ready(None);
            }
        }
        match rx.poll_recv(cx) {
            Poll::Ready(Some(ToConn::Bytes(bytes))) => {
                let Some(frames) = Frame::decode_all(&bytes) else {
                    return Poll::Ready(Some(Ok(Bytes::new())));
                };
                let mut out = Vec::new();
                let mut fin = false;
                for frame in frames {
                    fin |= frame.fin();
                    out.extend_from_slice(&frame.payload);
                }
                if this.cache.is_some() && this.buffered.len() + out.len() <= CACHE_ENTRY_CAP {
                    this.buffered.extend_from_slice(&out);
                }
                if fin {
                    // The same completeness rule the Drop path applies: only a buffer
                    // that reached the head's content-length is the whole asset. A
                    // daemon that marks FIN early (an interrupted read) must not plant
                    // a truncated body in the shared cache under a year-long
                    // immutable banner.
                    this.store_if_complete();
                    this.done = true;
                }
                if let Some(sleep) = this.idle.as_mut() {
                    sleep
                        .as_mut()
                        .reset(tokio::time::Instant::now() + BODY_IDLE);
                }
                Poll::Ready(Some(Ok(Bytes::from(out))))
            }
            Poll::Ready(Some(ToConn::Close { .. })) | Poll::Ready(None) => {
                this.done = true;
                Poll::Ready(None)
            }
            Poll::Pending => Poll::Pending,
        }
    }
}

/// The daily byte budget (§20.8): the link's allowance is spent for today.
pub(crate) fn budget_spent() -> Response {
    error_page(
        StatusCode::TOO_MANY_REQUESTS,
        "this link's daily byte budget is spent",
    )
}

pub fn too_many_requests() -> Response {
    error_page(
        StatusCode::TOO_MANY_REQUESTS,
        "too many requests — wait a minute",
    )
}

/// The daily distinct-viewer ceiling (§20.6): a personal link has a handful of viewers;
/// this answer means the link is being shared like a public site.
pub fn too_many_viewers() -> Response {
    error_page(
        StatusCode::TOO_MANY_REQUESTS,
        "this link has too many viewers today",
    )
}

/// A cached asset becomes the response it was cached as.
impl IntoResponse for crate::cache::Entry {
    fn into_response(self) -> Response {
        let mut builder = Response::builder()
            .status(StatusCode::from_u16(self.head.status).unwrap_or(StatusCode::OK));
        let mut seen = std::collections::HashSet::new();
        for (name, value) in &self.head.headers {
            if name.eq_ignore_ascii_case("transfer-encoding")
                || name.eq_ignore_ascii_case("connection")
                || name.eq_ignore_ascii_case("keep-alive")
                || name.eq_ignore_ascii_case("content-length")
                || name.eq_ignore_ascii_case("set-cookie")
                || name.eq_ignore_ascii_case("service-worker-allowed")
                || name.eq_ignore_ascii_case("clear-site-data")
            {
                continue;
            }
            if let (Ok(name), Ok(value)) = (
                HeaderName::from_bytes(name.as_bytes()),
                HeaderValue::from_str(value),
            ) {
                if !seen.insert(name.clone()) {
                    continue;
                }
                builder = builder.header(name, value);
            }
        }
        builder
            .body(Body::from(self.body))
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
    }
}

fn bad_gateway() -> Response {
    error_page(StatusCode::BAD_GATEWAY, "this PC did not answer")
}

fn gateway_timeout() -> Response {
    error_page(
        StatusCode::GATEWAY_TIMEOUT,
        "this PC did not answer in time",
    )
}

fn gone_offline() -> Response {
    error_page(StatusCode::SERVICE_UNAVAILABLE, "this PC went offline")
}

/// An answer a browser can render (2026-10-16, the owner's direction: Safari 打开 remote
/// 直接下载了): a bare status with an empty body and no Content-Type is saved by Safari as
/// a zero-byte file, so every answer a navigation can reach carries a type and some prose.
pub(crate) fn error_page(status: StatusCode, message: &str) -> Response {
    (
        status,
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        message.to_owned(),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The regression this guard exists for: a request cancelled before the PC's answer
    /// head (its browser gone) must leave nothing behind — before, the entry lingered
    /// forever and eight of them bricked the tunnel's session ceiling.
    #[test]
    fn an_abandoned_request_frees_its_session_slot() {
        let hub = Hub::new(crate::config::Config::default());
        let (tx, mut rx) = mpsc::unbounded_channel();
        let tunnel = Arc::new(hub.new_tunnel("u".into(), tx));
        {
            let (conn_tx, _conn_rx) = mpsc::unbounded_channel();
            tunnel.conns.lock().unwrap().insert(7, conn_tx);
            let _slot = SessionSlot {
                tunnel: tunnel.clone(),
                session: 7,
                armed: true,
            };
            assert_eq!(tunnel.sessions(), 1);
        }
        assert_eq!(tunnel.sessions(), 0);
        let bytes = rx.try_recv().unwrap();
        let frames = Frame::decode_all(&bytes).unwrap();
        assert!(frames.iter().any(|f| f.ty == ty::CONN_CLOSE
            && f.decode_msgpack::<ConnClose>()
                .is_some_and(|c| c.session == 7)));
    }

    fn get(rest: &str) -> Option<String> {
        cache_key_of(&Method::GET, "u1", rest, "", false, "id")
    }

    #[test]
    fn workbench_assets_key_across_instance_ids_but_keep_the_version() {
        // The same PC's link, the same version and hashed tail, two window ids: one key.
        assert_eq!(
            get("w/ggs-101/v/0.1.10/assets/remote-Ab12Cd34.js").as_deref(),
            Some("u1/w/_/v/0.1.10/assets/remote-Ab12Cd34.js|id")
        );
        assert_eq!(
            get("w/ggs-98765/v/0.1.10/assets/remote-Ab12Cd34.js").as_deref(),
            Some("u1/w/_/v/0.1.10/assets/remote-Ab12Cd34.js|id")
        );
        // Encoding buckets vary the cache key so br/gzip/identity never collide.
        let br = cache_key_of(
            &Method::GET,
            "u1",
            "w/ggs-101/v/0.1.10/assets/remote-Ab12Cd34.js",
            "",
            false,
            "br",
        );
        let gzip = cache_key_of(
            &Method::GET,
            "u1",
            "w/ggs-101/v/0.1.10/assets/remote-Ab12Cd34.js",
            "",
            false,
            "gzip",
        );
        assert_ne!(br, gzip);
        assert_ne!(br, get("w/ggs-101/v/0.1.10/assets/remote-Ab12Cd34.js"));
        // Another PC's link NEVER shares the entry (audit H-2): cross-PC dedup let any
        // keyholder's daemon poison same-origin script for everyone else's browsers.
        assert_ne!(
            get("w/ggs-101/v/0.1.10/assets/remote-Ab12Cd34.js"),
            cache_key_of(
                &Method::GET,
                "another-link",
                "w/ggs-101/v/0.1.10/assets/remote-Ab12Cd34.js",
                "",
                false,
                "id"
            )
        );
        // A different version is a different build: a different key.
        assert_ne!(
            get("w/ggs-101/v/0.1.11/assets/remote-Ab12Cd34.js"),
            get("w/ggs-101/v/0.1.10/assets/remote-Ab12Cd34.js")
        );
    }

    #[test]
    fn nothing_else_is_keyed() {
        // API answers, package files, queries, conditional gets: never cached.
        assert!(get("api/session").is_none());
        assert!(get("w/ggs-101/ggs/tok/pkg/index.html").is_none());
        assert!(get("login").is_none());
        assert!(cache_key_of(&Method::GET, "u1", "w/g/v/1/a.js", "x=1", false, "id").is_none());
        assert!(cache_key_of(&Method::GET, "u1", "w/g/v/1/a.js", "", true, "id").is_none());
        assert!(cache_key_of(&Method::POST, "u1", "w/g/v/1/a.js", "", false, "id").is_none());
    }

    #[test]
    fn proxied_headers_confine_cookies_and_service_worker_scope() {
        let base = "/u/3f9c2a6e-8b1d-8c7a-9e45-2d6f0b8a71c3/";
        let raw = vec![
            (
                "set-cookie".into(),
                "ggsr=ok; HttpOnly; Domain=evil.com; Path=/u/victim/".into(),
            ),
            ("set-cookie".into(), "ggsrh=forged; HttpOnly; Path=/".into()),
            ("service-worker-allowed".into(), "/".into()),
            ("clear-site-data".into(), "\"*\"".into()),
        ];
        let resp = apply_proxied_headers(Response::builder().status(StatusCode::OK), &raw, base)
            .body(Body::empty())
            .unwrap();
        let cookies: Vec<&str> = resp
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .collect();
        assert_eq!(cookies.len(), 1);
        assert!(cookies[0].starts_with("ggsr=ok;"));
        assert!(cookies[0].ends_with(&format!("Path={base}")));
        assert!(!cookies[0].to_ascii_lowercase().contains("domain="));
        assert_eq!(
            resp.headers()
                .get("service-worker-allowed")
                .and_then(|v| v.to_str().ok()),
            Some(base)
        );
        assert!(resp.headers().get("clear-site-data").is_none());
    }
}
