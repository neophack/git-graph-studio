//! The `/ws` connection task (docs/ggs-remote-plan.md §7.7): cookie + Origin at the upgrade,
//! a HELLO with the session's CSRF value within 5 s, then one loop that reads browser frames,
//! writes the connection's downlink, pushes WINDOWS on registry changes, honours kicks
//! (password change, sign-out, pause) and re-validates the session every 60 s.

use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use futures_util::{SinkExt, StreamExt};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;

use super::conn::{is_relay_bound, Conn};
use super::frame::{ty, Frame, MAX_MESSAGE};
use super::msg::{
    code, Attach, Close, Credit, Hello, HelloAck, InstanceClose, InstanceDisplay, InstanceRestart,
    Notice, Pong, Spawn, Spawned, Windows, HEARTBEAT_MS, INITIAL_CREDIT, PROTO,
};
use crate::control_msg::ToInstance;
use crate::http::{base_path, client_ip, origin_ok, session_of};
use crate::session::Session;
use crate::state::Daemon;

const HELLO_TIMEOUT: Duration = Duration::from_secs(5);
const RECHECK_EVERY: Duration = Duration::from_secs(60);
/// Without any frame for this long the socket is considered dead (the browser pings every
/// `HEARTBEAT_MS`; a backgrounded tab every 60 s).
const IDLE_TIMEOUT: Duration = Duration::from_secs(150);

pub async fn ws_handler(
    State(daemon): State<Arc<Daemon>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Response {
    let Some(session) = session_of(&daemon, &headers) else {
        return crate::http::error_page(StatusCode::UNAUTHORIZED, "session required");
    };
    if !origin_ok(&daemon, peer, &headers) {
        crate::warn!("websocket with a foreign Origin refused");
        return crate::http::error_page(StatusCode::FORBIDDEN, "refused");
    }
    let ip = client_ip(&daemon, peer, &headers);
    daemon.note_foreign(ip);
    let base = base_path(&headers);
    upgrade
        .max_message_size(MAX_MESSAGE)
        .on_upgrade(move |socket| run(daemon, socket, session, ip, base))
}

enum Exit {
    /// The socket dropped: keep the state for the resume window.
    Dropped,
    /// Ended for good (kick, protocol error).
    Ended,
}

async fn close_with(
    sink: &mut futures_util::stream::SplitSink<WebSocket, Message>,
    code: u16,
    reason: &str,
) {
    let frame = Frame::msgpack(
        ty::CLOSE,
        &Close {
            code,
            reason: reason.to_owned(),
        },
    );
    let _ = sink.send(Message::Binary(frame.encode().into())).await;
    let _ = sink
        .send(Message::Close(Some(CloseFrame {
            code,
            reason: reason.to_owned().into(),
        })))
        .await;
}

const MAX_COALESCE_BYTES: usize = 65_536;

fn is_coalesceable_downlink(frame_bytes: &[u8]) -> bool {
    matches!(
        frame_bytes.first().copied(),
        Some(ty::RESULT | ty::CHAN_DATA | ty::EVENT | ty::FETCH_DATA)
    )
}

async fn run(
    daemon: Arc<Daemon>,
    socket: WebSocket,
    session: Session,
    ip: std::net::IpAddr,
    base: String,
) {
    let (mut sink, mut stream) = socket.split();

    // HELLO first, with the session's CSRF value.
    let hello = match tokio::time::timeout(HELLO_TIMEOUT, stream.next()).await {
        Ok(Some(Ok(Message::Binary(bytes)))) => Frame::decode_all(&bytes)
            .ok()
            .and_then(|frames| frames.into_iter().next())
            .filter(|f| f.ty == ty::HELLO)
            .and_then(|mut f| {
                f.decompress()
                    .ok()
                    .and_then(|_| f.decode_msgpack::<Hello>())
            }),
        _ => None,
    };
    let Some(hello) = hello else {
        close_with(&mut sink, code::ORIGIN, "hello-required").await;
        return;
    };
    if hello.proto != PROTO {
        close_with(&mut sink, code::VERSION, "protocol-version").await;
        return;
    }
    if !crate::util::ct_eq(hello.csrf.as_bytes(), session.csrf.as_bytes()) {
        close_with(&mut sink, code::ORIGIN, "csrf").await;
        return;
    }

    let (tx, mut rx) = mpsc::unbounded_channel::<Vec<u8>>();
    let deflate = hello.caps.deflate;
    let resumable = hello.resume.as_ref().and_then(|r| {
        daemon
            .conn_by_sid(&r.sid, &session.token_hash)
            .map(|c| (c, r.last_seq))
    });
    let (conn, resumed, gen) = match resumable {
        Some((conn, last_seq)) => {
            let ack = hello_ack(&conn, true);
            let _ = tx.send(ack.clone());
            if let Some(gen) = conn.resume(tx.clone(), deflate, last_seq) {
                (conn, true, gen)
            } else {
                // The ring no longer covers the gap: a fresh connection (the browser soft-
                // reloads on `resumed: false`).
                crate::router::end_conn(&daemon, &conn);
                let fresh = daemon.new_conn(
                    crate::util::token(16),
                    session.token_hash.clone(),
                    base.clone(),
                    ip,
                );
                while rx.try_recv().is_ok() {}
                let _ = tx.send(hello_ack(&fresh, false));
                let gen = fresh.go_live(tx.clone(), deflate);
                (fresh, false, gen)
            }
        }
        None => {
            let fresh = daemon.new_conn(
                crate::util::token(16),
                session.token_hash.clone(),
                base.clone(),
                ip,
            );
            let _ = tx.send(hello_ack(&fresh, false));
            let gen = fresh.go_live(tx.clone(), deflate);
            (fresh, false, gen)
        }
    };
    if !resumed {
        conn.push(windows_frame(&daemon));
    }
    daemon.update_tray();
    crate::info!(
        "remote session {} connected from {ip} ({})",
        conn.id,
        session.device
    );

    let mut kicks = daemon.kicks.subscribe();
    let mut recheck = tokio::time::interval(RECHECK_EVERY);
    recheck.tick().await;
    let mut last_frame = tokio::time::Instant::now();

    let exit = loop {
        tokio::select! {
            message = stream.next() => {
                let Some(Ok(message)) = message else { break Exit::Dropped };
                last_frame = tokio::time::Instant::now();
                match message {
                    Message::Binary(bytes) => {
                        let Ok(frames) = Frame::decode_all(&bytes) else {
                            close_with(&mut sink, code::VERSION, "bad-frame").await;
                            break Exit::Ended;
                        };
                        for frame in frames {
                            handle(&daemon, &conn, frame);
                        }
                    }
                    Message::Close(_) => break Exit::Dropped,
                    _ => {}
                }
            }
            Some(mut bytes) = rx.recv() => {
                // Coalesce immediately-queued data frames into one WS binary message
                // to reduce per-frame WS/TLS/TCP overhead, while keeping control frames
                // (HELLO_ACK, WINDOWS, ATTACHED, NOTICE, CLOSE, ...) in their own messages.
                let mut deferred: Option<Vec<u8>> = None;
                if is_coalesceable_downlink(&bytes) {
                    while bytes.len() < MAX_COALESCE_BYTES {
                        match rx.try_recv() {
                            Ok(more) => {
                                if is_coalesceable_downlink(&more)
                                    && bytes.len() + more.len() <= MAX_COALESCE_BYTES
                                {
                                    bytes.extend_from_slice(&more);
                                } else {
                                    deferred = Some(more);
                                    break;
                                }
                            }
                            Err(_) => break,
                        }
                    }
                }
                if sink.send(Message::Binary(bytes.into())).await.is_err() {
                    break Exit::Dropped;
                }
                if let Some(next) = deferred {
                    if sink.send(Message::Binary(next.into())).await.is_err() {
                        break Exit::Dropped;
                    }
                }
            }
            kick = kicks.recv() => {
                match kick {
                    Ok(kick) if kick.token_hash.as_deref().is_none_or(|h| h == session.token_hash) => {
                        flush(&mut rx, &mut sink).await;
                        close_with(&mut sink, kick.code, &kick.reason).await;
                        break Exit::Ended;
                    }
                    _ => {}
                }
            }
            _ = recheck.tick() => {
                if !daemon.session_valid(&session.token_hash) {
                    flush(&mut rx, &mut sink).await;
                    close_with(&mut sink, code::CREDENTIALS, "expired").await;
                    break Exit::Ended;
                }
                if last_frame.elapsed() > IDLE_TIMEOUT {
                    break Exit::Dropped;
                }
            }
        }
    };
    match exit {
        // Only the socket that owns the live binding may take it down: a stale task
        // (the half-open socket a network switch stranded, exiting on its idle check)
        // leaves the resumed connection alone.
        Exit::Dropped => conn.go_offline(gen),
        Exit::Ended => {
            if conn.owns_live(gen) {
                crate::router::end_conn(&daemon, &conn);
            }
        }
    }
    daemon.update_tray();
    crate::info!("remote session {} disconnected", conn.id);
}

async fn flush(
    rx: &mut mpsc::UnboundedReceiver<Vec<u8>>,
    sink: &mut futures_util::stream::SplitSink<WebSocket, Message>,
) {
    while let Ok(bytes) = rx.try_recv() {
        if sink.send(Message::Binary(bytes.into())).await.is_err() {
            return;
        }
    }
}

fn hello_ack(conn: &Conn, resumed: bool) -> Vec<u8> {
    Frame::msgpack(
        ty::HELLO_ACK,
        &HelloAck {
            sid: conn.sid.clone(),
            server_time: crate::util::now_millis(),
            heartbeat_ms: HEARTBEAT_MS,
            max_frame: super::frame::MAX_PAYLOAD as u32,
            credit: INITIAL_CREDIT,
            resumed,
            base_path: conn.base_path.clone(),
        },
    )
    .encode()
}

pub fn windows_frame(daemon: &Daemon) -> Frame {
    let sb = crate::sandbox::SandboxConfig::load(&daemon.paths);
    let raw_recent = daemon.recent.lock().unwrap().list().to_vec();
    let has_explicit_sandbox_paths = !sb.allowed_paths.is_empty()
        || !sb.readable_paths.is_empty()
        || !sb.sandboxed_folders.is_empty();
    let recent_folders = if sb.remote_path_scope == "all" || !has_explicit_sandbox_paths {
        raw_recent
    } else {
        sb.filter_remote_folders(&raw_recent)
    };
    Frame::msgpack(
        ty::WINDOWS,
        &Windows {
            instances: daemon.registry.snapshot(),
            recent_folders,
        },
    )
}

fn notice(conn: &Conn, notice: Notice) {
    conn.push(Frame::msgpack(ty::NOTICE, &notice));
}

/// One browser frame — the LAN socket and a Hub-tunneled session both call this.
pub fn handle(daemon: &Arc<Daemon>, conn: &Arc<Conn>, mut frame: Frame) {
    if is_relay_bound(frame.ty) {
        crate::router::to_relay(daemon, conn, frame);
        return;
    }
    if frame.decompress().is_err() {
        return;
    }
    match frame.ty {
        ty::ATTACH => {
            let Some(attach) = frame.decode_msgpack::<Attach>() else {
                return;
            };
            let daemon = daemon.clone();
            let conn = conn.clone();
            tokio::spawn(async move {
                match crate::router::attach(&daemon, &conn, &attach.instance).await {
                    Ok(attached) => conn.push(Frame::msgpack(ty::ATTACHED, &attached)),
                    Err(crate::router::AttachError::NoInstance) => {
                        conn.close(code::INSTANCE_GONE, "instance-exited")
                    }
                    Err(crate::router::AttachError::RelayTimeout) => notice(
                        &conn,
                        Notice {
                            instance: Some(attach.instance.clone()),
                            message: Some("the window did not answer in time".into()),
                            ..Notice::kind("attach-failed")
                        },
                    ),
                }
            });
        }
        ty::DETACH => crate::router::detach(daemon, conn),
        ty::CREDIT => {
            if let Some(credit) = frame.decode_msgpack::<Credit>() {
                conn.grant(credit.bytes, credit.ack_seq);
            }
        }
        ty::PING => {
            if let Some(pong) = frame.decode_msgpack::<Pong>() {
                conn.ack(pong.ack_seq);
            }
            conn.push(
                Frame::msgpack(
                    ty::PONG,
                    &Pong {
                        ack_seq: conn.acked(),
                    },
                )
                .with_stream(frame.stream),
            );
        }
        ty::PONG => {
            if let Some(pong) = frame.decode_msgpack::<Pong>() {
                conn.ack(pong.ack_seq);
            }
        }
        ty::SPAWN => {
            // The picker page's own open (kept at the owner's 2026-10-16 direction — the
            // typed folder-path row above the window list). What K4 still bars is a
            // WORKBENCH session opening folders or new windows — the remote app never
            // sends this frame; only the picker does.
            let spawn = frame.decode_msgpack::<Spawn>().unwrap_or_default();
            let (daemon, conn) = (daemon.clone(), conn.clone());
            tokio::spawn(async move {
                // Enforce `folder_input: false` server-side as well: when arbitrary folder
                // entry is disabled, only paths already in the recent list may be spawned.
                if !daemon.config().folder_input {
                    let allowed_recent = spawn.folder.as_deref().is_some_and(|f| {
                        daemon.recent.lock().unwrap().list().iter().any(|r| r == f)
                    });
                    if !allowed_recent {
                        notice(
                            &conn,
                            Notice {
                                message: Some("已禁止远程输入任意路径打开文件夹".into()),
                                ..Notice::kind("spawn-failed")
                            },
                        );
                        return;
                    }
                }
                let sb = crate::sandbox::SandboxConfig::load(&daemon.paths);
                let restrict_to_sandbox = sb.remote_path_scope == "sandbox-only"
                    && (!sb.allowed_paths.is_empty()
                        || !sb.readable_paths.is_empty()
                        || !sb.sandboxed_folders.is_empty());
                if restrict_to_sandbox {
                    if let Some(folder) = spawn.folder.as_deref() {
                        if !sb.remote_path_allowed(folder) {
                            notice(
                                &conn,
                                Notice {
                                    message: Some(
                                        "该路径不在沙盒允许范围内（当前远程路径策略：仅允许查看沙盒路径）"
                                            .into(),
                                    ),
                                    ..Notice::kind("spawn-failed")
                                },
                            );
                            return;
                        }
                    }
                }
                let visible = if spawn.visible { Some(true) } else { None };
                match crate::lifecycle::spawn(&daemon, spawn.folder, visible).await {
                    Ok(instance) => conn.push(Frame::msgpack(ty::SPAWNED, &Spawned { instance })),
                    Err(message) => notice(
                        &conn,
                        Notice {
                            message: Some(message),
                            ..Notice::kind("spawn-failed")
                        },
                    ),
                }
            });
        }
        ty::INSTANCE_CLOSE => {
            let Some(close) = frame.decode_msgpack::<InstanceClose>() else {
                return;
            };
            let (daemon, conn) = (daemon.clone(), conn.clone());
            tokio::spawn(async move {
                match crate::lifecycle::close(&daemon, &close.instance, close.force).await {
                    crate::lifecycle::CloseOutcome::Blocked(dirty) => notice(
                        &conn,
                        Notice {
                            instance: Some(close.instance.clone()),
                            dirty,
                            ..Notice::kind("close-blocked")
                        },
                    ),
                    crate::lifecycle::CloseOutcome::Missing => notice(
                        &conn,
                        Notice {
                            instance: Some(close.instance.clone()),
                            ..Notice::kind("instance-exited")
                        },
                    ),
                    crate::lifecycle::CloseOutcome::Closed => {}
                }
            });
        }
        ty::INSTANCE_RESTART => {
            let Some(restart) = frame.decode_msgpack::<InstanceRestart>() else {
                return;
            };
            let (daemon, conn) = (daemon.clone(), conn.clone());
            tokio::spawn(async move {
                match crate::lifecycle::restart(&daemon, &restart.instance).await {
                    Ok(instance) => conn.push(Frame::msgpack(ty::SPAWNED, &Spawned { instance })),
                    Err(message) => notice(
                        &conn,
                        Notice {
                            instance: Some(restart.instance.clone()),
                            message: Some(message),
                            ..Notice::kind("restart-failed")
                        },
                    ),
                }
            });
        }
        // A session showing or hiding the PC's window (§17.4): the window goes away or
        // comes back, the instance itself never stops — and the session that asked stays
        // attached either way.
        ty::INSTANCE_DISPLAY => {
            let Some(display) = frame.decode_msgpack::<InstanceDisplay>() else {
                return;
            };
            let (daemon, conn) = (daemon.clone(), conn.clone());
            tokio::spawn(async move {
                let message = if display.visible {
                    ToInstance::Show
                } else {
                    ToInstance::Hide
                };
                if !daemon.registry.send(&display.instance, message) {
                    notice(
                        &conn,
                        Notice {
                            instance: Some(display.instance.clone()),
                            ..Notice::kind("instance-exited")
                        },
                    );
                }
            });
        }
        _ => {}
    }
}
