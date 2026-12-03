//! The frame host's child processes: `vscode`-era extension code spawns tools (`git`,
//! `python`) through Node's `child_process`, and the sandboxed frame cannot — this is the
//! one real process surface the engine serves on a frame's behalf (`nodeShims.ts` maps
//! it onto the Node API shapes). The trust model is the installed package's own: a VSIX
//! that activates in the frame may run tools, exactly as it would in VS Code's extension
//! host; nothing here is workspace-confined (a spawned `git` reads the repository a user
//! opened on purpose).
//!
//! Shape: one spawn → one event sink callback (the app wraps its IPC channel) —
//! `stdout`/`stderr` chunks as base64 (bytes cross byte-exact; the frame's Buffer
//! decodes), then one `exit`. stdin writes and the kill go through follow-ups keyed by
//! handle. The registry is process-global (the one process-wide child table, listed in
//! the crate doc), every handle is killed at app exit, and a failed spawn answers its
//! error to the caller — the frame turns that into the Node-shaped `'error'` event.

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::Read;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};

/// How many bytes one streamed chunk carries at most — a `git log --patch` flood crosses
/// as many events, never one giant allocation.
const CHUNK: usize = 64 * 1024;

#[derive(Clone, Deserialize, Debug)]
pub struct ChildSpawnSpec {
    pub file: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    /// `None` inherits this app's environment, `{}` starts empty, a map replaces it —
    /// Node's own `env` / `env: {}` / absent semantics.
    #[serde(default)]
    pub env: Option<HashMap<String, String>>,
    #[serde(default)]
    pub shell: bool,
}

/// The running children, process-global: `handle → (child, stdin, owner)`. The `Arc<Mutex>`
/// on the child lets a `kill` from another IPC call reach the same process the watcher
/// thread is `wait`ing on.
/// Metadata for a running extension child process (displayed in the Sandbox sidebar).
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChildProcessInfo {
    pub handle: u64,
    pub pid: u32,
    pub ext_id: String,
    pub program: String,
    pub cwd: Option<String>,
    pub sandboxed: bool,
    pub started_at: u64,
}

struct ChildEntry {
    child: Arc<Mutex<Child>>,
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    ext_id: String,
    pid: u32,
    program: String,
    cwd: Option<String>,
    sandboxed: bool,
    started_at: u64,
}

fn registry() -> &'static Mutex<HashMap<u64, ChildEntry>> {
    static REGISTRY: OnceLock<Mutex<HashMap<u64, ChildEntry>>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

fn next_handle() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1
}

/// Where one child's streamed events go: `{handle, event, data}` chunks and the final
/// `{handle, event: "exit", code}`. The app's command wraps its IPC channel in this.
pub type ChildEventSink = Box<dyn Fn(Value) + Send + Sync>;

fn build_command(spec: &ChildSpawnSpec) -> Command {
    let (program, args) = if spec.shell {
        let combined = format!("{} {}", spec.file, spec.args.join(" "));
        if cfg!(target_os = "windows") {
            (
                String::from("cmd.exe"),
                vec![
                    String::from("/d"),
                    String::from("/s"),
                    String::from("/c"),
                    combined,
                ],
            )
        } else {
            (String::from("/bin/sh"), vec![String::from("-c"), combined])
        }
    } else {
        (spec.file.clone(), spec.args.clone())
    };
    let mut command = Command::new(&program);
    command.args(&args);
    if let Some(cwd) = &spec.cwd {
        command.current_dir(cwd);
    }
    if let Some(env) = &spec.env {
        command.env_clear();
        for (key, value) in env {
            command.env(key, value);
        }
    }
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        // Never flash a console window for an extension's tool (git.rs's precedent).
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

fn pump_stream<S: Read + Send + 'static>(
    mut stream: S,
    handle: u64,
    event: &'static str,
    on_event: &ChildEventSink,
) {
    let mut buffer = vec![0u8; CHUNK];
    loop {
        match stream.read(&mut buffer) {
            Ok(0) | Err(_) => break,
            Ok(read) => {
                let data = base64::engine::general_purpose::STANDARD.encode(&buffer[..read]);
                on_event(json!({ "handle": handle, "event": event, "data": data }));
            }
        }
    }
}

/// Spawn one child and start its event streams. Answers `{ handle, pid }`; the streams
/// and the exit arrive on the sink.
pub fn spawn_child(spec: &ChildSpawnSpec, ext_id: &str, on_event: ChildEventSink) -> Result<Value, String> {
    spawn_child_with_hooks(spec, ext_id, on_event, None, None)
}

/// Optional OS-level sandbox hooks invoked around child process creation (`pre_exec` on
/// Unix for Landlock LSM, `post_spawn` on Windows for Job Object assignment).
pub type PreExecHook = Box<dyn Fn() -> std::io::Result<()> + Send + Sync>;
pub type PostSpawnHook = Box<dyn Fn(u32) + Send + Sync>;

/// Spawn one child with optional pre-exec / post-spawn OS sandbox hooks.
pub fn spawn_child_with_hooks(
    spec: &ChildSpawnSpec,
    ext_id: &str,
    on_event: ChildEventSink,
    pre_exec_hook: Option<PreExecHook>,
    post_spawn_hook: Option<PostSpawnHook>,
) -> Result<Value, String> {
    spawn_child_tracked(
        spec,
        ext_id,
        &spec.file,
        false,
        on_event,
        pre_exec_hook,
        post_spawn_hook,
    )
}

/// Spawn one child with optional OS sandbox hooks and explicit metadata for process listing.
pub fn spawn_child_tracked(
    spec: &ChildSpawnSpec,
    ext_id: &str,
    display_program: &str,
    sandboxed: bool,
    on_event: ChildEventSink,
    pre_exec_hook: Option<PreExecHook>,
    post_spawn_hook: Option<PostSpawnHook>,
) -> Result<Value, String> {
    let mut cmd = build_command(spec);
    #[cfg(unix)]
    if let Some(hook) = pre_exec_hook {
        use std::os::unix::process::CommandExt;
        let hook = Arc::new(hook);
        unsafe {
            cmd.pre_exec(move || hook());
        }
    }
    #[cfg(not(unix))]
    let _ = pre_exec_hook;

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("spawn {}: {e}", spec.file))?;
    let pid = child.id();
    if let Some(hook) = post_spawn_hook {
        hook(pid);
    }
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let stdin = child.stdin.take();
    let handle = next_handle();
    let started_at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let child = Arc::new(Mutex::new(child));
    registry().lock().unwrap().insert(
        handle,
        ChildEntry {
            child: Arc::clone(&child),
            stdin: Arc::new(Mutex::new(stdin)),
            ext_id: ext_id.to_owned(),
            pid,
            program: display_program.to_owned(),
            cwd: spec.cwd.clone(),
            sandboxed,
            started_at,
        },
    );
    let on_event = Arc::new(on_event);
    let stdout_pump = stdout.map(|stdout| {
        let on_event = Arc::clone(&on_event);
        std::thread::spawn(move || pump_stream(stdout, handle, "stdout", &on_event))
    });
    let stderr_pump = stderr.map(|stderr| {
        let on_event = Arc::clone(&on_event);
        std::thread::spawn(move || pump_stream(stderr, handle, "stderr", &on_event))
    });
    {
        let on_event = Arc::clone(&on_event);
        std::thread::spawn(move || {
            // Only this thread may `wait` the child; a concurrent `kill` locks the same
            // `Arc<Mutex<Child>>` to signal it, and the wait here reaps the exit code.
            let code = loop {
                {
                    let mut guard = child.lock().unwrap();
                    match guard.try_wait() {
                        Ok(Some(status)) => break status.code(),
                        Ok(None) => {}
                        Err(_) => break None,
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(30));
            };
            let _ = registry().lock().unwrap().remove(&handle);
            // Wait for stdout/stderr pumps to finish draining buffered pipe bytes before
            // emitting `exit` so callers (e.g. `execFile`) never lose trailing output.
            if let Some(pump) = stdout_pump {
                let _ = pump.join();
            }
            if let Some(pump) = stderr_pump {
                let _ = pump.join();
            }
            on_event(json!({ "handle": handle, "event": "exit", "code": code }));
        });
    }
    Ok(json!({ "handle": handle, "pid": pid }))
}

/// Write raw bytes to a child's stdin (the frame sends them base64-encoded).
pub fn child_write(handle: u64, data: &str) -> Result<(), String> {
    use std::io::Write as _;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data)
        .map_err(|e| format!("decode stdin payload: {e}"))?;
    // Release the global registry lock before performing blocking pipe I/O so a child
    // with a full stdin buffer cannot stall spawn/kill/exit handling for other children.
    let stdin_arc = {
        let registry = registry().lock().unwrap();
        registry
            .get(&handle)
            .map(|entry| Arc::clone(&entry.stdin))
            .ok_or_else(|| "no such child process".to_owned())?
    };
    let mut stdin_guard = stdin_arc.lock().unwrap();
    let stdin = stdin_guard
        .as_mut()
        .ok_or_else(|| "the child's stdin is closed".to_owned())?;
    let written = stdin.write_all(&bytes);
    let flushed = written.and_then(|_| stdin.flush());
    flushed.map_err(|e| e.to_string())
}

/// Close a child's stdin (Node's `stdin.end()`).
pub fn child_end_stdin(handle: u64) -> Result<(), String> {
    let stdin_arc = {
        let registry = registry().lock().unwrap();
        registry.get(&handle).map(|entry| Arc::clone(&entry.stdin))
    };
    if let Some(stdin_arc) = stdin_arc {
        *stdin_arc.lock().unwrap() = None;
    }
    Ok(())
}

/// Kill a child (`child.kill()`); the exit event arrives through the stream as usual.
pub fn child_kill(handle: u64) -> Result<(), String> {
    let child = {
        let registry = registry().lock().unwrap();
        registry
            .get(&handle)
            .map(|entry| Arc::clone(&entry.child))
            .ok_or_else(|| "no such child process".to_owned())?
    };
    let killed = child.lock().unwrap().kill();
    killed.map_err(|e| format!("kill child {handle}: {e}"))
}

/// Kill every child an extension owns — what an extension reload/uninstall calls so a
/// frame's tools do not outlive it.
pub fn stop_for(ext_id: &str) -> Result<(), String> {
    let handles: Vec<u64> = registry()
        .lock()
        .unwrap()
        .iter()
        .filter(|(_, entry)| entry.ext_id == ext_id)
        .map(|(handle, _)| *handle)
        .collect();
    let registry = registry();
    for handle in handles {
        if let Some(entry) = registry.lock().unwrap().remove(&handle) {
            let _ = entry.child.lock().unwrap().kill();
        }
    }
    Ok(())
}

/// Snapshot all currently running child processes (for the Sandbox sidebar process list).
pub fn list_children() -> Vec<ChildProcessInfo> {
    let guard = registry().lock().unwrap();
    let mut out: Vec<ChildProcessInfo> = guard
        .iter()
        .map(|(&handle, entry)| ChildProcessInfo {
            handle,
            pid: entry.pid,
            ext_id: entry.ext_id.clone(),
            program: entry.program.clone(),
            cwd: entry.cwd.clone(),
            sandboxed: entry.sandboxed,
            started_at: entry.started_at,
        })
        .collect();
    out.sort_by_key(|p| p.handle);
    out
}

/// Kill every child this app instance spawned — what app exit calls.
pub fn stop_all() {
    let handles: Vec<u64> = registry().lock().unwrap().keys().copied().collect();
    let registry = registry();
    for handle in handles {
        if let Some(entry) = registry.lock().unwrap().remove(&handle) {
            let _ = entry.child.lock().unwrap().kill();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Regression test: `exit` must never arrive before `stdout`/`stderr` pump threads
    /// have drained and emitted all buffered bytes from a short-lived child process.
    #[test]
    fn exit_event_always_arrives_after_stdout_is_drained() {
        let spec = if cfg!(windows) {
            ChildSpawnSpec {
                file: "cmd.exe".to_owned(),
                args: vec!["/c".to_owned(), "echo hello-race-check".to_owned()],
                cwd: None,
                env: None,
                shell: false,
            }
        } else {
            ChildSpawnSpec {
                file: "/bin/sh".to_owned(),
                args: vec!["-c".to_owned(), "printf 'hello-race-check\\n'".to_owned()],
                cwd: None,
                env: None,
                shell: false,
            }
        };

        for _ in 0..8 {
            let events: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
            let stdout_buf: Arc<Mutex<Vec<u8>>> = Arc::new(Mutex::new(Vec::new()));
            let (done_tx, done_rx) = std::sync::mpsc::channel();
            let ev = Arc::clone(&events);
            let out = Arc::clone(&stdout_buf);
            spawn_child(
                &spec,
                "test.ext",
                Box::new(move |msg| {
                    let kind = msg
                        .get("event")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned();
                    ev.lock().unwrap().push(kind.clone());
                    if kind == "stdout" {
                        if let Some(b64) = msg.get("data").and_then(Value::as_str) {
                            if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(b64)
                            {
                                out.lock().unwrap().extend_from_slice(&bytes);
                            }
                        }
                    } else if kind == "exit" {
                        let _ = done_tx.send(());
                    }
                }),
            )
            .unwrap();
            done_rx
                .recv_timeout(std::time::Duration::from_secs(5))
                .expect("child should emit exit");
            let order = events.lock().unwrap();
            assert_eq!(order.last().map(String::as_str), Some("exit"));
            let text = String::from_utf8_lossy(&stdout_buf.lock().unwrap()).into_owned();
            assert!(
                text.contains("hello-race-check"),
                "stdout missing before exit: {text:?}, events={order:?}"
            );
        }
    }
}
