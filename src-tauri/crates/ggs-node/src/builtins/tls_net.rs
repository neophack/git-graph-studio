//! Native `node:tls` client & server sockets over `tokio` + `tokio-rustls`.
//!
//! Backs `tls.connect`, `tls.createServer`, `tls.TLSSocket`, and `https.createServer`
//! in `prelude.js`, reporting socket lifecycle events (`connect`/`secureConnect`,
//! `data`, `end`, `error`, `close`) back to JS via [`Job::Native`].

use std::collections::HashMap;
use std::net::{SocketAddr, TcpListener as StdTcpListener};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc as std_mpsc, Arc, Mutex, OnceLock};
use std::time::Duration;

use boa_engine::{Context, JsArgs, JsResult, JsValue};
use rustls::pki_types::ServerName;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc as tokio_mpsc;
use tokio_rustls::{TlsAcceptor, TlsConnector};

use super::h2_net::{build_tls_client_config_with_alpn, build_tls_server_config_with_alpn, next_h2_id, runtime};
use super::support::*;
use crate::{with_state, Job, Pump};

enum TlsSocketCmd {
    Write(Vec<u8>),
    End,
    Destroy,
}

struct TlsServerEntry {
    stop: Arc<AtomicBool>,
    local: SocketAddr,
    closed: std_mpsc::Receiver<()>,
}

static TLS_SOCKETS: OnceLock<Mutex<HashMap<u64, tokio_mpsc::UnboundedSender<TlsSocketCmd>>>> =
    OnceLock::new();
static TLS_SERVERS: OnceLock<Mutex<HashMap<u64, TlsServerEntry>>> = OnceLock::new();

fn tls_sockets() -> &'static Mutex<HashMap<u64, tokio_mpsc::UnboundedSender<TlsSocketCmd>>> {
    TLS_SOCKETS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn tls_servers() -> &'static Mutex<HashMap<u64, TlsServerEntry>> {
    TLS_SERVERS.get_or_init(|| Mutex::new(HashMap::new()))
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

async fn pump_tls_io<IO>(
    id: u64,
    io: IO,
    mut cmd_rx: tokio_mpsc::UnboundedReceiver<TlsSocketCmd>,
    pump: Pump,
) where
    IO: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let (mut reader, mut writer) = tokio::io::split(io);
    let pump_r = pump.clone();
    let read_task = tokio::spawn(async move {
        let mut buf = [0u8; 16384];
        loop {
            match reader.read(&mut buf).await {
                Ok(0) => {
                    send(&pump_r, id, "end", Value::Null, None);
                    break;
                }
                Ok(n) => {
                    send(&pump_r, id, "data", Value::Null, Some(buf[..n].to_vec()));
                }
                Err(e) => {
                    send(
                        &pump_r,
                        id,
                        "error",
                        json!({ "code": "ECONNRESET", "message": format!("tls read: {e}") }),
                        None,
                    );
                    break;
                }
            }
        }
    });

    while let Some(cmd) = cmd_rx.recv().await {
        match cmd {
            TlsSocketCmd::Write(bytes) => {
                if !bytes.is_empty() && writer.write_all(&bytes).await.is_err() {
                    break;
                }
                let _ = writer.flush().await;
            }
            TlsSocketCmd::End => {
                let _ = writer.shutdown().await;
                break;
            }
            TlsSocketCmd::Destroy => {
                let _ = writer.shutdown().await;
                read_task.abort();
                break;
            }
        }
    }

    let _ = read_task.await;
    tls_sockets().lock().unwrap().remove(&id);
    send(&pump, id, "close", Value::Null, None);
}

fn parse_alpn(val: &Value) -> Vec<Vec<u8>> {
    let Some(arr) = val.as_array() else {
        return vec![b"http/1.1".to_vec()];
    };
    let list: Vec<Vec<u8>> = arr
        .iter()
        .filter_map(|v| v.as_str().map(|s| s.as_bytes().to_vec()))
        .collect();
    if list.is_empty() {
        vec![b"http/1.1".to_vec()]
    } else {
        list
    }
}

/// `__ggsTlsConnect(options)` -> `socketId`
pub(super) fn tls_connect(
    _: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let spec = crate::json_of(context, args.get_or_undefined(0)).unwrap_or(Value::Null);
    let host_raw = spec["host"].as_str().unwrap_or("localhost");
    let connect_host = if host_raw == "localhost" {
        "127.0.0.1".to_owned()
    } else {
        host_raw.to_owned()
    };
    let port = spec["port"].as_u64().unwrap_or(443) as u16;
    let servername = spec["servername"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or(host_raw)
        .to_owned();
    let reject_unauthorized = spec["rejectUnauthorized"].as_bool().unwrap_or(true);
    let alpn = parse_alpn(&spec["ALPNProtocols"]);

    let socket_id = next_h2_id();
    let (cmd_tx, cmd_rx) = tokio_mpsc::unbounded_channel::<TlsSocketCmd>();
    tls_sockets().lock().unwrap().insert(socket_id, cmd_tx);

    let pump = pump();
    runtime().spawn(async move {
        let addr = format!("{connect_host}:{port}");
        let tcp = match TcpStream::connect(&addr).await {
            Ok(s) => s,
            Err(e) => {
                tls_sockets().lock().unwrap().remove(&socket_id);
                send(
                    &pump,
                    socket_id,
                    "error",
                    json!({ "code": "ECONNREFUSED", "message": format!("tls connect {addr}: {e}") }),
                    None,
                );
                send(&pump, socket_id, "close", Value::Null, None);
                return;
            }
        };
        let _ = tcp.set_nodelay(true);
        let local = tcp.local_addr().ok();
        let peer = tcp.peer_addr().ok();

        let cfg = build_tls_client_config_with_alpn(reject_unauthorized, alpn);
        let connector = TlsConnector::from(cfg);
        let Ok(sni) = ServerName::try_from(servername.clone()) else {
            tls_sockets().lock().unwrap().remove(&socket_id);
            send(
                &pump,
                socket_id,
                "error",
                json!({ "code": "ERR_INVALID_ARG_VALUE", "message": format!("invalid TLS servername: {servername}") }),
                None,
            );
            send(&pump, socket_id, "close", Value::Null, None);
            return;
        };

        let tls_stream = match connector.connect(sni, tcp).await {
            Ok(s) => s,
            Err(e) => {
                tls_sockets().lock().unwrap().remove(&socket_id);
                send(
                    &pump,
                    socket_id,
                    "error",
                    json!({ "code": "ECONNRESET", "message": format!("tls handshake {addr}: {e}") }),
                    None,
                );
                send(&pump, socket_id, "close", Value::Null, None);
                return;
            }
        };

        let negotiated_alpn = tls_stream
            .get_ref()
            .1
            .alpn_protocol()
            .and_then(|b| std::str::from_utf8(b).ok())
            .map(str::to_owned);

        send(
            &pump,
            socket_id,
            "secureConnect",
            json!({
                "authorized": reject_unauthorized,
                "alpnProtocol": negotiated_alpn,
                "localAddress": local.map(|a| a.ip().to_string()),
                "localPort": local.map(|a| a.port()),
                "remoteAddress": peer.map(|a| a.ip().to_string()),
                "remotePort": peer.map(|a| a.port()),
            }),
            None,
        );

        pump_tls_io(socket_id, tls_stream, cmd_rx, pump).await;
    });

    Ok(JsValue::from(socket_id as f64))
}

pub(super) fn tls_write(
    _: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let id = args.get_or_undefined(0).to_number(context).unwrap_or(0.0) as u64;
    let bytes = bytes_arg(args.get_or_undefined(1), context).unwrap_or_default();
    let ok = tls_sockets()
        .lock()
        .unwrap()
        .get(&id)
        .is_some_and(|tx| tx.send(TlsSocketCmd::Write(bytes)).is_ok());
    Ok(JsValue::from(ok))
}

pub(super) fn tls_end(
    _: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let id = args.get_or_undefined(0).to_number(context).unwrap_or(0.0) as u64;
    if let Some(tx) = tls_sockets().lock().unwrap().get(&id) {
        let _ = tx.send(TlsSocketCmd::End);
    }
    Ok(JsValue::undefined())
}

pub(super) fn tls_destroy(
    _: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let id = args.get_or_undefined(0).to_number(context).unwrap_or(0.0) as u64;
    if let Some(tx) = tls_sockets().lock().unwrap().remove(&id) {
        let _ = tx.send(TlsSocketCmd::Destroy);
    }
    Ok(JsValue::undefined())
}

/// `__ggsTlsListen({ host, port, cert, key, ALPNProtocols })` -> `{ id, address, port, family }`
pub(super) fn tls_listen(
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
    let cert = spec["cert"].as_str().unwrap_or("");
    let key = spec["key"].as_str().unwrap_or("");
    if cert.is_empty() || key.is_empty() {
        return Err(error(
            "ERR_TLS_CERT_ALTNAME_INVALID|tls server requires PEM cert and key",
        ));
    }
    let alpn = parse_alpn(&spec["ALPNProtocols"]);
    let cfg = build_tls_server_config_with_alpn(cert, key, alpn)
        .map_err(|e| error(format!("ERR_TLS_CERT_ALTNAME_INVALID|{e}")))?;
    let acceptor = TlsAcceptor::from(cfg);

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
    tls_servers().lock().unwrap().insert(
        server_id,
        TlsServerEntry {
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
                    Ok((tcp, peer)) => {
                        if stop_flag.load(Ordering::SeqCst) {
                            break;
                        }
                        let _ = tcp.set_nodelay(true);
                        let local_addr = tcp.local_addr().ok();
                        let acc = acceptor.clone();
                        let pump_c = pump.clone();
                        tokio::spawn(async move {
                            let Ok(tls_stream) = acc.accept(tcp).await else {
                                return;
                            };
                            let socket_id = next_h2_id();
                            let (cmd_tx, cmd_rx) = tokio_mpsc::unbounded_channel::<TlsSocketCmd>();
                            tls_sockets().lock().unwrap().insert(socket_id, cmd_tx);

                            let negotiated_alpn = tls_stream
                                .get_ref()
                                .1
                                .alpn_protocol()
                                .and_then(|b| std::str::from_utf8(b).ok())
                                .map(str::to_owned);

                            send(
                                &pump_c,
                                server_id,
                                "secureConnection",
                                json!({
                                    "socketId": socket_id,
                                    "alpnProtocol": negotiated_alpn,
                                    "localAddress": local_addr.map(|a| a.ip().to_string()),
                                    "localPort": local_addr.map(|a| a.port()),
                                    "remoteAddress": peer.ip().to_string(),
                                    "remotePort": peer.port(),
                                }),
                                None,
                            );

                            pump_tls_io(socket_id, tls_stream, cmd_rx, pump_c).await;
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

pub(super) fn tls_close_server(
    _: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let server_id = args.get_or_undefined(0).to_number(context).unwrap_or(0.0) as u64;
    if let Some(entry) = tls_servers().lock().unwrap().remove(&server_id) {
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
