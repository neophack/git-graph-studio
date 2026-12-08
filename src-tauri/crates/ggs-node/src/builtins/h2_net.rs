//! Native HTTP/2 client & server engine over `tokio` + `h2` + `tokio-rustls`.
//!
//! Powers `node:http2` (`http2.connect`, `http2.createServer`, `http2.createSecureServer`)
//! and HTTP/2 fallback in `fetch`/`https.request`, reporting stream and session events
//! back to JS via [`Job::Native`] without blocking the Boa JS thread.

use std::collections::HashMap;
use std::io::BufReader;
use std::net::{SocketAddr, TcpListener as StdTcpListener};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc as std_mpsc, Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use boa_engine::{Context, JsArgs, JsResult, JsValue};
use bytes::Bytes;
use h2::Reason;
use http::{HeaderMap, HeaderName, HeaderValue, Method, Request, Response, StatusCode};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, RootCertStore, ServerConfig, SignatureScheme};
use serde_json::{json, Value};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc as tokio_mpsc;
use tokio_rustls::{TlsAcceptor, TlsConnector};

use super::support::*;
use crate::{with_state, Job, Pump};

static H2_RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
static NEXT_H2_ID: AtomicU64 = AtomicU64::new(100_000);

pub(super) fn runtime() -> &'static tokio::runtime::Runtime {
    H2_RUNTIME.get_or_init(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .thread_name("ggs-h2-tokio")
            .build()
            .expect("create HTTP/2 tokio runtime")
    })
}

pub(super) fn next_h2_id() -> u64 {
    NEXT_H2_ID.fetch_add(1, Ordering::Relaxed)
}

fn pump() -> Pump {
    with_state(|state| state.pump())
}

fn send(pump: &Pump, id: u64, event: &'static str, data: Value, bytes: Option<Vec<u8>>) {
    pump.send_job(Job::Native {
        id,
        event,
        data,
        bytes,
    });
}

/* ---------- TLS helpers ---------- */

#[derive(Debug)]
struct NoCertificateVerification;

impl ServerCertVerifier for NoCertificateVerification {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        rustls::crypto::ring::default_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

pub(super) fn build_tls_client_config_with_alpn(
    reject_unauthorized: bool,
    alpn: Vec<Vec<u8>>,
) -> Arc<ClientConfig> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let mut config = if reject_unauthorized {
        let mut root_store = RootCertStore::empty();
        root_store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        ClientConfig::builder()
            .with_root_certificates(root_store)
            .with_no_client_auth()
    } else {
        ClientConfig::builder()
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(NoCertificateVerification))
            .with_no_client_auth()
    };
    config.alpn_protocols = alpn;
    Arc::new(config)
}

fn build_tls_client_config(reject_unauthorized: bool) -> Arc<ClientConfig> {
    build_tls_client_config_with_alpn(reject_unauthorized, vec![b"h2".to_vec(), b"http/1.1".to_vec()])
}

pub(super) fn build_tls_server_config_with_alpn(
    cert_pem: &str,
    key_pem: &str,
    alpn: Vec<Vec<u8>>,
) -> Result<Arc<ServerConfig>, String> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let mut cert_reader = BufReader::new(cert_pem.as_bytes());
    let certs: Vec<CertificateDer<'static>> = rustls_pemfile::certs(&mut cert_reader)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("parse TLS cert PEM: {e}"))?;
    if certs.is_empty() {
        return Err("TLS cert PEM contains no certificates".to_owned());
    }
    let mut key_reader = BufReader::new(key_pem.as_bytes());
    let key: PrivateKeyDer<'static> = rustls_pemfile::private_key(&mut key_reader)
        .map_err(|e| format!("parse TLS key PEM: {e}"))?
        .ok_or_else(|| "TLS key PEM contains no private key".to_owned())?;
    let mut config = ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .map_err(|e| format!("build TLS server config: {e}"))?;
    config.alpn_protocols = alpn;
    Ok(Arc::new(config))
}

fn build_tls_server_config(cert_pem: &str, key_pem: &str) -> Result<Arc<ServerConfig>, String> {
    build_tls_server_config_with_alpn(cert_pem, key_pem, vec![b"h2".to_vec(), b"http/1.1".to_vec()])
}

/* ---------- Client state ---------- */

enum ClientCmd {
    Request {
        stream_id: u64,
        method: String,
        path: String,
        scheme: String,
        authority: String,
        headers: Vec<(String, String)>,
        end_stream: bool,
        body_rx: Option<tokio_mpsc::UnboundedReceiver<ClientStreamCmd>>,
    },
    Ping {
        callback_id: u64,
        payload: [u8; 8],
    },
    Close {
        force: bool,
    },
}

enum ClientStreamCmd {
    Data(Bytes),
    End,
    Reset(u32),
}

static CLIENT_SESSIONS: OnceLock<Mutex<HashMap<u64, tokio_mpsc::UnboundedSender<ClientCmd>>>> =
    OnceLock::new();
static CLIENT_STREAMS: OnceLock<Mutex<HashMap<u64, tokio_mpsc::UnboundedSender<ClientStreamCmd>>>> =
    OnceLock::new();

fn client_sessions() -> &'static Mutex<HashMap<u64, tokio_mpsc::UnboundedSender<ClientCmd>>> {
    CLIENT_SESSIONS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn client_streams() -> &'static Mutex<HashMap<u64, tokio_mpsc::UnboundedSender<ClientStreamCmd>>> {
    CLIENT_STREAMS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// `__ggsH2Connect(url, options)` -> `sessionId`
pub(super) fn h2_connect(
    _: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let url_str = opt_string_arg(args, 0, context).unwrap_or_default();
    let options = crate::json_of(context, args.get_or_undefined(1)).unwrap_or(Value::Null);
    let parsed = url::Url::parse(&url_str)
        .map_err(|e| error(format!("ERR_INVALID_URL|invalid http2 URL {url_str}: {e}")))?;

    let scheme = parsed.scheme().to_ascii_lowercase();
    let host = parsed
        .host_str()
        .ok_or_else(|| error("ERR_INVALID_URL|http2 URL missing host"))?
        .to_owned();
    let default_port = if scheme == "https" { 443 } else { 80 };
    let port = parsed.port().unwrap_or(default_port);
    let reject_unauthorized = options["rejectUnauthorized"].as_bool().unwrap_or(true);

    let session_id = next_h2_id();
    let (cmd_tx, cmd_rx) = tokio_mpsc::unbounded_channel::<ClientCmd>();
    client_sessions()
        .lock()
        .unwrap()
        .insert(session_id, cmd_tx);

    let pump = pump();
    let is_tls = scheme == "https";
    let authority = if (is_tls && port == 443) || (!is_tls && port == 80) {
        host.clone()
    } else {
        format!("{host}:{port}")
    };

    runtime().spawn(async move {
        let outcome = run_client_session(
            session_id,
            host,
            port,
            is_tls,
            authority,
            reject_unauthorized,
            cmd_rx,
            pump.clone(),
        )
        .await;
        client_sessions().lock().unwrap().remove(&session_id);
        if let Err((code, msg)) = outcome {
            send(
                &pump,
                session_id,
                "error",
                json!({ "code": code, "message": msg }),
                None,
            );
        }
        send(&pump, session_id, "close", Value::Null, None);
    });

    Ok(JsValue::from(session_id as f64))
}

#[allow(clippy::too_many_arguments)]
async fn run_client_session(
    session_id: u64,
    host: String,
    port: u16,
    is_tls: bool,
    authority: String,
    reject_unauthorized: bool,
    mut cmd_rx: tokio_mpsc::UnboundedReceiver<ClientCmd>,
    pump: Pump,
) -> Result<(), (String, String)> {
    let connect_addr = format!("{host}:{port}");
    let tcp = TcpStream::connect(&connect_addr).await.map_err(|e| {
        (
            "ECONNREFUSED".to_owned(),
            format!("http2 connect {connect_addr}: {e}"),
        )
    })?;
    let _ = tcp.set_nodelay(true);

    if is_tls {
        let tls_config = build_tls_client_config(reject_unauthorized);
        let connector = TlsConnector::from(tls_config);
        let server_name = ServerName::try_from(host.clone())
            .map_err(|e| ("ERR_INVALID_URL".to_owned(), format!("invalid TLS host {host}: {e}")))?;
        let tls_stream = connector.connect(server_name, tcp).await.map_err(|e| {
            (
                "ECONNRESET".to_owned(),
                format!("http2 TLS handshake {connect_addr}: {e}"),
            )
        })?;
        let (send_req, mut conn) = h2::client::handshake(tls_stream).await.map_err(|e| {
            (
                "ERR_HTTP2_SESSION_ERROR".to_owned(),
                format!("http2 handshake {connect_addr}: {e}"),
            )
        })?;
        let ping_pong = conn.ping_pong();
        let pump_conn = pump.clone();
        tokio::spawn(async move {
            if let Err(e) = conn.await {
                send(
                    &pump_conn,
                    session_id,
                    "error",
                    json!({ "code": "ERR_HTTP2_SESSION_ERROR", "message": format!("http2 session error: {e}") }),
                    None,
                );
            }
        });
        send(
            &pump,
            session_id,
            "connect",
            json!({ "alpnProtocol": "h2", "encrypted": true, "authority": authority }),
            None,
        );
        drive_client_commands(session_id, "https", &authority, send_req, ping_pong, &mut cmd_rx, &pump)
            .await;
    } else {
        let (send_req, mut conn) = h2::client::handshake(tcp).await.map_err(|e| {
            (
                "ERR_HTTP2_SESSION_ERROR".to_owned(),
                format!("http2 h2c handshake {connect_addr}: {e}"),
            )
        })?;
        let ping_pong = conn.ping_pong();
        let pump_conn = pump.clone();
        tokio::spawn(async move {
            if let Err(e) = conn.await {
                send(
                    &pump_conn,
                    session_id,
                    "error",
                    json!({ "code": "ERR_HTTP2_SESSION_ERROR", "message": format!("http2 session error: {e}") }),
                    None,
                );
            }
        });
        send(
            &pump,
            session_id,
            "connect",
            json!({ "alpnProtocol": "h2", "encrypted": false, "authority": authority }),
            None,
        );
        drive_client_commands(session_id, "http", &authority, send_req, ping_pong, &mut cmd_rx, &pump)
            .await;
    }
    Ok(())
}

async fn drive_client_commands(
    session_id: u64,
    default_scheme: &str,
    default_authority: &str,
    send_req: h2::client::SendRequest<Bytes>,
    mut ping_pong: Option<h2::PingPong>,
    cmd_rx: &mut tokio_mpsc::UnboundedReceiver<ClientCmd>,
    pump: &Pump,
) {
    while let Some(cmd) = cmd_rx.recv().await {
        match cmd {
            ClientCmd::Request {
                stream_id,
                method,
                path,
                scheme,
                authority,
                headers,
                end_stream,
                body_rx,
            } => {
                let Ok(mut ready_req) = send_req.clone().ready().await else {
                    client_streams().lock().unwrap().remove(&stream_id);
                    send(
                        pump,
                        stream_id,
                        "error",
                        json!({ "code": "ERR_HTTP2_STREAM_CANCEL", "message": "HTTP/2 session is closed" }),
                        None,
                    );
                    send(pump, stream_id, "close", Value::Null, None);
                    continue;
                };
                let eff_scheme = if scheme.is_empty() {
                    default_scheme.to_owned()
                } else {
                    scheme
                };
                let eff_authority = if authority.is_empty() {
                    default_authority.to_owned()
                } else {
                    authority
                };
                let full_url_str = format!("{eff_scheme}://{eff_authority}{path}");
                let parsed_url = url::Url::parse(&full_url_str).ok();

                let mut req_builder = Request::builder()
                    .method(Method::from_bytes(method.as_bytes()).unwrap_or(Method::GET))
                    .uri(full_url_str.as_str());

                let mut explicit_cookies = Vec::new();
                for (k, v) in &headers {
                    let lower = k.to_ascii_lowercase();
                    if lower.starts_with(':')
                        || lower == "host"
                        || lower == "connection"
                        || lower == "transfer-encoding"
                    {
                        continue;
                    }
                    if lower == "cookie" {
                        explicit_cookies.push(v.clone());
                        continue;
                    }
                    if let (Ok(hn), Ok(hv)) = (
                        HeaderName::from_bytes(lower.as_bytes()),
                        HeaderValue::from_str(v),
                    ) {
                        req_builder = req_builder.header(hn, hv);
                    }
                }
                if let Some(ref u) = parsed_url {
                    if let Some(cookie_hdr) =
                        super::cookie_jar::cookie_header_for(u, &explicit_cookies)
                    {
                        if let Ok(hv) = HeaderValue::from_str(&cookie_hdr) {
                            req_builder = req_builder.header(http::header::COOKIE, hv);
                        }
                    }
                }

                let Ok(req) = req_builder.body(()) else {
                    send(
                        pump,
                        stream_id,
                        "error",
                        json!({ "code": "ERR_INVALID_URL", "message": "invalid HTTP/2 request headers" }),
                        None,
                    );
                    send(pump, stream_id, "close", Value::Null, None);
                    continue;
                };

                let (resp_fut, mut send_stream) = match ready_req.send_request(req, end_stream) {
                    Ok(pair) => pair,
                    Err(e) => {
                        client_streams().lock().unwrap().remove(&stream_id);
                        send(
                            pump,
                            stream_id,
                            "error",
                            json!({ "code": "ERR_HTTP2_STREAM_ERROR", "message": format!("send_request: {e}") }),
                            None,
                        );
                        send(pump, stream_id, "close", Value::Null, None);
                        continue;
                    }
                };

                if let Some(mut st_rx) = body_rx {
                    tokio::spawn(async move {
                        while let Some(scmd) = st_rx.recv().await {
                            match scmd {
                                ClientStreamCmd::Data(bytes) => {
                                    if !bytes.is_empty() {
                                        let _ = send_stream.send_data(bytes, false);
                                    }
                                }
                                ClientStreamCmd::End => {
                                    let _ = send_stream.send_data(Bytes::new(), true);
                                    break;
                                }
                                ClientStreamCmd::Reset(code) => {
                                    send_stream.send_reset(Reason::from(code));
                                    break;
                                }
                            }
                        }
                        client_streams().lock().unwrap().remove(&stream_id);
                    });
                }

                let pump_stream = pump.clone();
                let stream_url = parsed_url.clone();
                tokio::spawn(async move {
                    match resp_fut.await {
                        Ok(resp) => {
                            let status = resp.status().as_u16();
                            let mut hdr_pairs = vec![json!([":status", status])];
                            let mut set_cookies = Vec::new();
                            for (name, val) in resp.headers() {
                                let val_str = String::from_utf8_lossy(val.as_bytes()).into_owned();
                                if name == http::header::SET_COOKIE {
                                    set_cookies.push(val_str.clone());
                                }
                                hdr_pairs.push(json!([name.as_str(), val_str]));
                            }
                            if let Some(ref u) = stream_url {
                                if !set_cookies.is_empty() {
                                    let refs: Vec<&str> =
                                        set_cookies.iter().map(String::as_str).collect();
                                    super::cookie_jar::store_from_headers(u, refs);
                                }
                            }
                            send(
                                &pump_stream,
                                stream_id,
                                "response",
                                json!({ "status": status, "headers": hdr_pairs }),
                                None,
                            );

                            let mut body = resp.into_body();
                            while let Some(chunk) = body.data().await {
                                match chunk {
                                    Ok(bytes) => {
                                        let len = bytes.len();
                                        if len > 0 {
                                            send(
                                                &pump_stream,
                                                stream_id,
                                                "data",
                                                Value::Null,
                                                Some(bytes.to_vec()),
                                            );
                                            let _ = body.flow_control().release_capacity(len);
                                        }
                                    }
                                    Err(e) => {
                                        send(
                                            &pump_stream,
                                            stream_id,
                                            "error",
                                            json!({ "code": "ERR_HTTP2_STREAM_ERROR", "message": format!("stream data: {e}") }),
                                            None,
                                        );
                                        break;
                                    }
                                }
                            }
                            if let Ok(Some(trailers)) = body.trailers().await {
                                let tr_pairs: Vec<Value> = trailers
                                    .iter()
                                    .map(|(k, v)| {
                                        json!([
                                            k.as_str(),
                                            String::from_utf8_lossy(v.as_bytes())
                                        ])
                                    })
                                    .collect();
                                send(
                                    &pump_stream,
                                    stream_id,
                                    "trailers",
                                    json!({ "headers": tr_pairs }),
                                    None,
                                );
                            }
                            send(&pump_stream, stream_id, "end", Value::Null, None);
                            send(&pump_stream, stream_id, "close", Value::Null, None);
                        }
                        Err(e) => {
                            send(
                                &pump_stream,
                                stream_id,
                                "error",
                                json!({ "code": "ERR_HTTP2_STREAM_ERROR", "message": format!("http2 stream error: {e}") }),
                                None,
                            );
                            send(&pump_stream, stream_id, "close", Value::Null, None);
                        }
                    }
                });
            }
            ClientCmd::Ping {
                callback_id,
                payload,
            } => {
                if let Some(ref mut pp) = ping_pong {
                    let start = Instant::now();
                    let ok = pp.ping(h2::Ping::opaque()).await.is_ok();
                    let rtt = start.elapsed().as_secs_f64() * 1000.0;
                    send(
                        pump,
                        session_id,
                        "ping",
                        json!({ "callbackId": callback_id, "ok": ok, "rtt": rtt }),
                        Some(payload.to_vec()),
                    );
                } else {
                    send(
                        pump,
                        session_id,
                        "ping",
                        json!({ "callbackId": callback_id, "ok": false, "rtt": 0.0 }),
                        Some(payload.to_vec()),
                    );
                }
            }
            ClientCmd::Close { force } => {
                let _ = force;
                break;
            }
        }
    }
}

/// `__ggsH2Request(sessionId, spec)` -> `streamId`
pub(super) fn h2_request(
    _: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let session_id = args.get_or_undefined(0).to_number(context).unwrap_or(0.0) as u64;
    let spec = crate::json_of(context, args.get_or_undefined(1))
        .map_err(|e| error(format!("http2 request spec: {e}")))?;

    let method = spec["method"].as_str().unwrap_or("GET").to_uppercase();
    let path = spec["path"].as_str().unwrap_or("/").to_owned();
    let scheme = spec["scheme"].as_str().unwrap_or("").to_owned();
    let authority = spec["authority"].as_str().unwrap_or("").to_owned();
    let end_stream = spec["endStream"].as_bool().unwrap_or(false);
    let mut headers = Vec::new();
    if let Some(arr) = spec["headers"].as_array() {
        for pair in arr {
            if let (Some(k), Some(v)) = (pair[0].as_str(), pair[1].as_str()) {
                headers.push((k.to_owned(), v.to_owned()));
            }
        }
    }

    let stream_id = next_h2_id();
    let body_rx = if !end_stream {
        let (st_tx, st_rx) = tokio_mpsc::unbounded_channel::<ClientStreamCmd>();
        client_streams().lock().unwrap().insert(stream_id, st_tx);
        Some(st_rx)
    } else {
        None
    };
    let cmd = ClientCmd::Request {
        stream_id,
        method,
        path,
        scheme,
        authority,
        headers,
        end_stream,
        body_rx,
    };
    let sent = client_sessions()
        .lock()
        .unwrap()
        .get(&session_id)
        .is_some_and(|tx| tx.send(cmd).is_ok());
    if !sent {
        client_streams().lock().unwrap().remove(&stream_id);
        return Err(error("ERR_HTTP2_INVALID_SESSION|HTTP/2 session is closed"));
    }
    Ok(JsValue::from(stream_id as f64))
}

pub(super) fn h2_stream_write(
    _: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let stream_id = args.get_or_undefined(0).to_number(context).unwrap_or(0.0) as u64;
    let bytes = bytes_arg(args.get_or_undefined(1), context).unwrap_or_default();
    let sent = client_streams()
        .lock()
        .unwrap()
        .get(&stream_id)
        .is_some_and(|tx| tx.send(ClientStreamCmd::Data(Bytes::from(bytes))).is_ok());
    Ok(JsValue::from(sent))
}

pub(super) fn h2_stream_end(
    _: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let stream_id = args.get_or_undefined(0).to_number(context).unwrap_or(0.0) as u64;
    if let Some(tx) = client_streams().lock().unwrap().get(&stream_id) {
        let _ = tx.send(ClientStreamCmd::End);
    }
    Ok(JsValue::undefined())
}

pub(super) fn h2_stream_close(
    _: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let stream_id = args.get_or_undefined(0).to_number(context).unwrap_or(0.0) as u64;
    let code = args.get_or_undefined(1).to_number(context).unwrap_or(0.0) as u32;
    if let Some(tx) = client_streams().lock().unwrap().remove(&stream_id) {
        let _ = tx.send(ClientStreamCmd::Reset(code));
    }
    Ok(JsValue::undefined())
}

pub(super) fn h2_session_ping(
    _: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let session_id = args.get_or_undefined(0).to_number(context).unwrap_or(0.0) as u64;
    let callback_id = args.get_or_undefined(1).to_number(context).unwrap_or(0.0) as u64;
    let bytes = bytes_arg(args.get_or_undefined(2), context).unwrap_or_default();
    let mut payload = [0u8; 8];
    for (i, b) in bytes.iter().take(8).enumerate() {
        payload[i] = *b;
    }
    let sent = client_sessions()
        .lock()
        .unwrap()
        .get(&session_id)
        .is_some_and(|tx| {
            tx.send(ClientCmd::Ping {
                callback_id,
                payload,
            })
            .is_ok()
        });
    Ok(JsValue::from(sent))
}

pub(super) fn h2_session_close(
    _: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let session_id = args.get_or_undefined(0).to_number(context).unwrap_or(0.0) as u64;
    let force = args.get_or_undefined(1).to_boolean();
    if let Some(tx) = client_sessions().lock().unwrap().remove(&session_id) {
        let _ = tx.send(ClientCmd::Close { force });
    }
    Ok(JsValue::undefined())
}

/* ---------- Server state ---------- */

enum ServerStreamCmd {
    Respond {
        status: u16,
        headers: Vec<(String, String)>,
        end_stream: bool,
    },
    Data(Bytes),
    Trailers(Vec<(String, String)>),
    End,
    Reset(u32),
}

struct ServerEntry {
    stop: Arc<AtomicBool>,
    local: SocketAddr,
    closed: std_mpsc::Receiver<()>,
}

static SERVER_TABLE: OnceLock<Mutex<HashMap<u64, ServerEntry>>> = OnceLock::new();
static SERVER_STREAMS: OnceLock<Mutex<HashMap<u64, tokio_mpsc::UnboundedSender<ServerStreamCmd>>>> =
    OnceLock::new();

fn server_table() -> &'static Mutex<HashMap<u64, ServerEntry>> {
    SERVER_TABLE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn server_streams() -> &'static Mutex<HashMap<u64, tokio_mpsc::UnboundedSender<ServerStreamCmd>>> {
    SERVER_STREAMS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// `__ggsH2Listen({ host, port, cert, key })` -> `{ id, address, port, family }`
pub(super) fn h2_listen(
    _: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let spec = crate::json_of(context, args.get_or_undefined(0)).unwrap_or(Value::Null);
    let host_raw = spec["host"].as_str().unwrap_or("0.0.0.0");
    let host = if host_raw == "localhost" {
        "127.0.0.1"
    } else {
        host_raw
    };
    let port = spec["port"].as_u64().unwrap_or(0) as u16;
    let tls_acceptor = match (spec["cert"].as_str(), spec["key"].as_str()) {
        (Some(cert), Some(key)) if !cert.is_empty() && !key.is_empty() => {
            let cfg = build_tls_server_config(cert, key)
                .map_err(|e| error(format!("ERR_TLS_CERT_ALTNAME_INVALID|{e}")))?;
            Some(TlsAcceptor::from(cfg))
        }
        _ => None,
    };

    let std_listener = StdTcpListener::bind((host, port))
        .map_err(|e| error(format!("EADDRINUSE|listen EADDRINUSE: {e}")))?;
    std_listener
        .set_nonblocking(true)
        .map_err(|e| error(format!("EIO|set_nonblocking: {e}")))?;
    let local = std_listener
        .local_addr()
        .map_err(|e| error(format!("EIO|local_addr: {e}")))?;

    let server_id = next_h2_id();
    let stop = Arc::new(AtomicBool::new(false));
    let (closed_tx, closed_rx) = std_mpsc::channel();
    server_table().lock().unwrap().insert(
        server_id,
        ServerEntry {
            stop: Arc::clone(&stop),
            local,
            closed: closed_rx,
        },
    );

    let pump = pump();
    let stop_flag = Arc::clone(&stop);
    runtime().spawn(async move {
        if let Ok(listener) = TcpListener::from_std(std_listener) {
            loop {
                if stop_flag.load(Ordering::SeqCst) {
                    break;
                }
                match listener.accept().await {
                    Ok((tcp, _)) => {
                        if stop_flag.load(Ordering::SeqCst) {
                            break;
                        }
                        let _ = tcp.set_nodelay(true);
                        let pump_conn = pump.clone();
                        let acceptor = tls_acceptor.clone();
                        tokio::spawn(async move {
                            if let Some(acc) = acceptor {
                                if let Ok(tls) = acc.accept(tcp).await {
                                    serve_h2_connection(server_id, tls, &pump_conn).await;
                                }
                            } else {
                                serve_h2_connection(server_id, tcp, &pump_conn).await;
                            }
                        });
                    }
                    Err(_) => {
                        if stop_flag.load(Ordering::SeqCst) {
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                }
            }
        }
        let _ = closed_tx.send(());
    });

    let family = if local.is_ipv4() { "IPv4" } else { "IPv6" };
    JsValue::from_json(
        &json!({ "id": server_id, "address": local.ip().to_string(), "port": local.port(), "family": family }),
        context,
    )
}

async fn serve_h2_connection<IO>(server_id: u64, io: IO, pump: &Pump)
where
    IO: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let Ok(mut conn) = h2::server::handshake(io).await else {
        return;
    };
    while let Some(Ok((req, send_resp))) = conn.accept().await {
        let stream_id = next_h2_id();
        let (cmd_tx, mut cmd_rx) = tokio_mpsc::unbounded_channel::<ServerStreamCmd>();
        server_streams().lock().unwrap().insert(stream_id, cmd_tx);

        let mut hdr_pairs = vec![
            json!([":method", req.method().as_str()]),
            json!([
                ":path",
                req.uri()
                    .path_and_query()
                    .map(|p| p.as_str())
                    .unwrap_or("/")
            ]),
        ];
        if let Some(scheme) = req.uri().scheme_str() {
            hdr_pairs.push(json!([":scheme", scheme]));
        }
        if let Some(auth) = req.uri().authority() {
            hdr_pairs.push(json!([":authority", auth.as_str()]));
        }
        for (k, v) in req.headers() {
            hdr_pairs.push(json!([k.as_str(), String::from_utf8_lossy(v.as_bytes())]));
        }

        send(
            pump,
            server_id,
            "stream",
            json!({ "streamId": stream_id, "headers": hdr_pairs }),
            None,
        );

        // Pump incoming request body to JS.
        let pump_in = pump.clone();
        let mut recv_body = req.into_body();
        tokio::spawn(async move {
            while let Some(chunk) = recv_body.data().await {
                if let Ok(bytes) = chunk {
                    let len = bytes.len();
                    if len > 0 {
                        send(
                            &pump_in,
                            stream_id,
                            "data",
                            Value::Null,
                            Some(bytes.to_vec()),
                        );
                        let _ = recv_body.flow_control().release_capacity(len);
                    }
                }
            }
            send(&pump_in, stream_id, "end", Value::Null, None);
        });

        // Drive outgoing server response & body chunks.
        let pump_out = pump.clone();
        tokio::spawn(async move {
            let mut send_resp = send_resp;
            let mut body_stream: Option<h2::SendStream<Bytes>> = None;
            while let Some(cmd) = cmd_rx.recv().await {
                match cmd {
                    ServerStreamCmd::Respond {
                        status,
                        headers,
                        end_stream,
                    } => {
                        let mut builder = Response::builder()
                            .status(StatusCode::from_u16(status).unwrap_or(StatusCode::OK));
                        for (k, v) in headers {
                            let lower = k.to_ascii_lowercase();
                            if lower.starts_with(':') {
                                continue;
                            }
                            if let (Ok(hn), Ok(hv)) = (
                                HeaderName::from_bytes(lower.as_bytes()),
                                HeaderValue::from_str(&v),
                            ) {
                                builder = builder.header(hn, hv);
                            }
                        }
                        if let Ok(resp) = builder.body(()) {
                            if let Ok(stream) = send_resp.send_response(resp, end_stream) {
                                if end_stream {
                                    break;
                                }
                                body_stream = Some(stream);
                            } else {
                                break;
                            }
                        }
                    }
                    ServerStreamCmd::Data(bytes) => {
                        if let Some(ref mut s) = body_stream {
                            if !bytes.is_empty() && s.send_data(bytes, false).is_err() {
                                break;
                            }
                        }
                    }
                    ServerStreamCmd::Trailers(headers) => {
                        if let Some(ref mut s) = body_stream.take() {
                            let mut map = HeaderMap::new();
                            for (k, v) in headers {
                                if let (Ok(hn), Ok(hv)) = (
                                    HeaderName::from_bytes(k.to_ascii_lowercase().as_bytes()),
                                    HeaderValue::from_str(&v),
                                ) {
                                    map.append(hn, hv);
                                }
                            }
                            let _ = s.send_trailers(map);
                            break;
                        }
                    }
                    ServerStreamCmd::End => {
                        if let Some(ref mut s) = body_stream.take() {
                            let _ = s.send_data(Bytes::new(), true);
                        }
                        break;
                    }
                    ServerStreamCmd::Reset(code) => {
                        if let Some(ref mut s) = body_stream.take() {
                            s.send_reset(Reason::from(code));
                        }
                        break;
                    }
                }
            }
            server_streams().lock().unwrap().remove(&stream_id);
            send(&pump_out, stream_id, "close", Value::Null, None);
        });
    }
}

pub(super) fn h2_server_respond(
    _: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let stream_id = args.get_or_undefined(0).to_number(context).unwrap_or(0.0) as u64;
    let status = args.get_or_undefined(1).to_number(context).unwrap_or(200.0) as u16;
    let hdr_val = crate::json_of(context, args.get_or_undefined(2)).unwrap_or(Value::Array(vec![]));
    let end_stream = args.get_or_undefined(3).to_boolean();
    let mut headers = Vec::new();
    if let Some(arr) = hdr_val.as_array() {
        for pair in arr {
            if let (Some(k), Some(v)) = (pair[0].as_str(), pair[1].as_str()) {
                headers.push((k.to_owned(), v.to_owned()));
            }
        }
    }
    if let Some(tx) = server_streams().lock().unwrap().get(&stream_id) {
        let _ = tx.send(ServerStreamCmd::Respond {
            status,
            headers,
            end_stream,
        });
    }
    Ok(JsValue::undefined())
}

pub(super) fn h2_server_write(
    _: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let stream_id = args.get_or_undefined(0).to_number(context).unwrap_or(0.0) as u64;
    let bytes = bytes_arg(args.get_or_undefined(1), context).unwrap_or_default();
    let sent = server_streams()
        .lock()
        .unwrap()
        .get(&stream_id)
        .is_some_and(|tx| tx.send(ServerStreamCmd::Data(Bytes::from(bytes))).is_ok());
    Ok(JsValue::from(sent))
}

pub(super) fn h2_server_trailers(
    _: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let stream_id = args.get_or_undefined(0).to_number(context).unwrap_or(0.0) as u64;
    let hdr_val = crate::json_of(context, args.get_or_undefined(1)).unwrap_or(Value::Array(vec![]));
    let mut headers = Vec::new();
    if let Some(arr) = hdr_val.as_array() {
        for pair in arr {
            if let (Some(k), Some(v)) = (pair[0].as_str(), pair[1].as_str()) {
                headers.push((k.to_owned(), v.to_owned()));
            }
        }
    }
    if let Some(tx) = server_streams().lock().unwrap().get(&stream_id) {
        let _ = tx.send(ServerStreamCmd::Trailers(headers));
    }
    Ok(JsValue::undefined())
}

pub(super) fn h2_server_end(
    _: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let stream_id = args.get_or_undefined(0).to_number(context).unwrap_or(0.0) as u64;
    if let Some(tx) = server_streams().lock().unwrap().get(&stream_id) {
        let _ = tx.send(ServerStreamCmd::End);
    }
    Ok(JsValue::undefined())
}

pub(super) fn h2_server_close_stream(
    _: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let stream_id = args.get_or_undefined(0).to_number(context).unwrap_or(0.0) as u64;
    let code = args.get_or_undefined(1).to_number(context).unwrap_or(0.0) as u32;
    if let Some(tx) = server_streams().lock().unwrap().remove(&stream_id) {
        let _ = tx.send(ServerStreamCmd::Reset(code));
    }
    Ok(JsValue::undefined())
}

pub(super) fn h2_close_server(
    _: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let server_id = args.get_or_undefined(0).to_number(context).unwrap_or(0.0) as u64;
    if let Some(entry) = server_table().lock().unwrap().remove(&server_id) {
        entry.stop.store(true, Ordering::SeqCst);
        let wake = if entry.local.ip().is_unspecified() {
            SocketAddr::new(
                if entry.local.is_ipv4() {
                    std::net::Ipv4Addr::LOCALHOST.into()
                } else {
                    std::net::Ipv6Addr::LOCALHOST.into()
                },
                entry.local.port(),
            )
        } else {
            entry.local
        };
        let _ = std::net::TcpStream::connect_timeout(&wake, Duration::from_millis(500));
        let _ = entry.closed.recv_timeout(Duration::from_secs(2));
    }
    Ok(JsValue::undefined())
}
