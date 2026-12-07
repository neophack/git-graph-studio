//! The built-in terminal: a portable-pty (ConPTY on Windows) session per terminal tab, its
//! output streamed to the frontend as Tauri events, its input arriving as plain commands.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::Mutex;

use portable_pty::{native_pty_system, CommandBuilder, PtySize};
use tauri::{AppHandle as TauriAppHandle, Emitter, Manager};

struct PtySession {
    /// Distinguishes this session from an earlier one created under the same frontend id: the
    /// reader thread only removes the map entry while it still owns that generation.
    gen: u64,
    /// The shell's name ([`pty_list`]'s answer to another frontend adopting this session).
    name: String,
    /// The session's current size: only a resize that CHANGES it re-broadcasts
    /// `studio://pty-resized-{id}` — a same-size echo from a frontend following the event
    /// back must stay silent, or the two frontends would ping-pong resizes forever.
    cols: u16,
    rows: u16,
    /// The shell's stdin, behind its own lock: a `pty_write` blocks in `write_all` until the
    /// child reads (a `more` pause, XOFF flow control), and that block must hold this
    /// session's pipe alone — never the sessions' global lock every other pty command and
    /// the reader threads' reaping need ([`pty_write`] runs it off the command thread).
    writer: std::sync::Arc<Mutex<Box<dyn Write + Send>>>,
    child: Box<dyn portable_pty::Child + Send>,
    /// Kept alive here: dropping the master closes the ConPTY, and a resize needs it.
    master: Box<dyn portable_pty::MasterPty + Send>,
    /// The last [`TAIL_BYTES`] of output: what a second frontend attaching to this terminal
    /// (a remote session, docs/ggs-remote-plan.md §8.6 #5) replays before it follows live.
    tail: std::sync::Arc<Mutex<String>>,
}

impl PtySession {
    /// Adopt a new size; answers whether it actually changed (the resize broadcast's gate).
    fn set_size(&mut self, cols: u16, rows: u16) -> bool {
        size_changed(&mut self.cols, &mut self.rows, cols, rows)
    }
}

/// One live terminal as `pty_list` answers it — the vocabulary of the session sync every
/// frontend's terminal page runs (docs/ggs-remote-plan.md §8.6 #5): the remote's terminal
/// page adopts the PC's terminals instead of spawning its own beside them.
#[derive(Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PtySessionInfo {
    pub id: u32,
    pub name: String,
}

/// One extension-contributed terminal environment mutation (VS Code
/// `EnvironmentVariableCollection`: 1 = Replace, 2 = Append, 3 = Prepend,
/// 4 = Remove — the `createTerminal({ env: { K: null } })` deletion).
#[derive(Clone, Debug, serde::Deserialize)]
pub struct PtyEnvMutator {
    pub variable: String,
    pub value: String,
    #[serde(rename = "type")]
    pub kind: u8,
}

/// Resolve extension environment mutations against a base lookup (process env in
/// production). Answers the variables to SET with their values and the variables to
/// REMOVE from the inherited environment — the kind-4 deletion never lands as an
/// empty-string assignment.
fn resolve_env_mutators(
    mutators: &[PtyEnvMutator],
    base_lookup: impl Fn(&str) -> Option<String>,
) -> (Vec<(String, String)>, Vec<String>) {
    let mut resolved: HashMap<String, String> = HashMap::new();
    let mut removed: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut order: Vec<String> = Vec::new();
    for m in mutators {
        if m.variable.is_empty() {
            continue;
        }
        if m.kind == 4 {
            // The removal retires the variable outright; a later Append/Prepend reads
            // empty rather than resurrecting the inherited value through the base.
            resolved.remove(&m.variable);
            removed.insert(m.variable.clone());
            continue;
        }
        removed.remove(&m.variable);
        let current = resolved
            .get(&m.variable)
            .cloned()
            .or_else(|| {
                if removed.contains(&m.variable) {
                    None
                } else {
                    base_lookup(&m.variable)
                }
            })
            .unwrap_or_default();
        let next = match m.kind {
            1 => m.value.clone(),
            2 => format!("{current}{}", m.value),
            3 => format!("{}{current}", m.value),
            _ => continue,
        };
        if !resolved.contains_key(&m.variable) {
            order.push(m.variable.clone());
        }
        resolved.insert(m.variable.clone(), next);
    }
    let set = order
        .into_iter()
        .filter(|k| !removed.contains(k))
        .filter_map(|k| resolved.remove(&k).map(|v| (k, v)))
        .collect();
    (set, removed.into_iter().collect())
}

/// The spawn command for one terminal: an explicit `shell_path` (an extension's
/// `createTerminal({ shellPath })`) wins over the Terminal Shell setting's pick, named
/// for the session list by its file stem; the caller's `shell_args` replace the
/// per-shell default arguments with the caller's own.
fn build_shell_command(
    shell: Option<&str>,
    shell_path: Option<&str>,
    shell_args: Option<&[String]>,
) -> Result<(CommandBuilder, String), String> {
    let custom_args = shell_args.filter(|args| !args.is_empty());
    let (mut command, name) = match shell_path {
        Some(path) => {
            let resolved = if cfg!(windows) {
                resolve_windows_bare_shell(path)
            } else {
                path.to_owned()
            };
            let mut command = CommandBuilder::new(&resolved);
            command.env("TERM", "xterm-256color");
            let name = std::path::Path::new(&resolved)
                .file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
                .unwrap_or_else(|| resolved.clone());
            (command, name)
        }
        None => shell_command(shell, custom_args.is_none())?,
    };
    if let Some(args) = custom_args {
        for arg in args {
            command.arg(arg);
        }
    }
    Ok((command, name))
}

/// Wrap `command` inside GGS Sandbox (filesystem + network mode) when sandboxing is
/// active for this workspace, preserving `TERM` and injecting configured sandbox `PATH`
/// directories so allowed commands resolve inside the sandboxed shell.
fn maybe_wrap_terminal_command(command: CommandBuilder, cwd: &str) -> CommandBuilder {
    let argv = command.get_argv();
    let Some(prog_os) = argv.first() else {
        return command;
    };
    let prog = prog_os.to_string_lossy().into_owned();
    let args: Vec<String> = argv[1..]
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let Some((wrapped_prog, wrapped_args)) =
        crate::cmd_sandbox::wrap_terminal_command(&prog, &args, cwd)
    else {
        return command;
    };
    let mut wrapped = CommandBuilder::new(&wrapped_prog);
    for arg in &wrapped_args {
        wrapped.arg(arg);
    }
    if let Some(term) = command.get_env("TERM") {
        wrapped.env("TERM", term);
    }
    let inherited_path = command
        .get_env("PATH")
        .map(|p| p.to_os_string())
        .or_else(|| std::env::var_os("PATH"));
    if let Some(merged_path) = crate::cmd_sandbox::sandbox_merged_path(inherited_path.as_deref()) {
        wrapped.env("PATH", merged_path);
    }
    wrapped
}

/// The payload of `studio://pty-resized-{id}`: the session's new size, so every frontend
/// showing the terminal deforms with it (a shared terminal, one geometry).
#[derive(Clone, serde::Serialize)]
struct PtyResize {
    cols: u16,
    rows: u16,
}

/// The resize-broadcast gate: whether adopting `(new_cols, new_rows)` changes the tracked
/// size — only a real change re-broadcasts `studio://pty-resized-{id}`, so a frontend
/// echoing the event back as a same-size resize stays silent (no ping-pong).
fn size_changed(cols: &mut u16, rows: &mut u16, new_cols: u16, new_rows: u16) -> bool {
    if *cols == new_cols && *rows == new_rows {
        return false;
    }
    *cols = new_cols;
    *rows = new_rows;
    true
}

/// Announce the session set changed — a terminal appeared or died. Every frontend holding
/// a terminal page re-lists and adopts or retires sessions (the sync is pull-based: the
/// event carries no payload, [`pty_list`] after it is the truth).
fn emit_sessions_changed(app: &TauriAppHandle) {
    let _ = app.emit("studio://pty-sessions-changed", ());
}

/// How much recent output each terminal keeps for late joiners.
pub const TAIL_BYTES: usize = 64 * 1024;

/// How long the output coalescer gathers further reads into one event before emitting.
/// Under one frame — next to the Relay webview's own 16 ms per-session batching, invisible.
const OUTPUT_COALESCE: std::time::Duration = std::time::Duration::from_millis(8);
/// Gathered output past this emits at once instead of waiting out the coalesce window.
const OUTPUT_FLUSH_BYTES: usize = 32 * 1024;

/// Append output to a tail buffer, dropping the oldest text past the cap (at a char boundary).
fn push_tail(tail: &Mutex<String>, text: &str) {
    let mut tail = tail.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    tail.push_str(text);
    if tail.len() > TAIL_BYTES {
        let mut cut = tail.len() - TAIL_BYTES;
        while !tail.is_char_boundary(cut) {
            cut += 1;
        }
        tail.drain(..cut);
    }
}

/// The live terminal sessions, keyed by the id the frontend assigned the tab.
#[derive(Default)]
pub struct PtyState {
    sessions: HashMap<u32, PtySession>,
}

/// The sessions lock, poison-tolerant: one panicking thread while it is held (a resize
/// into a portable-pty quirk, an allocation failure) must not wedge every later pty
/// command behind a poisoned mutex — the "every terminal fails until the app restarts"
/// signature. The map itself is always consistent enough for these short sections.
fn lock_sessions(state: &Mutex<PtyState>) -> std::sync::MutexGuard<'_, PtyState> {
    state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Whether the session's shell is still running — `try_wait` answering `None`. A wait
/// error reads as exited: the same reading [`close_session`] gives it, and the error
/// must never strand an id as permanently unusable.
fn session_is_alive(session: &mut PtySession) -> bool {
    matches!(session.child.try_wait(), Ok(None))
}

/// The id-collision gate's decision: a create under an id that already holds a LIVE
/// session is refused — that shell is another page's terminal, and an id collision
/// must cost an error, never a killed shell (each page draws its ids from its own
/// crypto base and skips `pty_list`'s live ids first, so this fires only on a genuine
/// bug or a lost race). A session whose child already EXITED is the replace path's
/// whole purpose: the half-dead map entry its reader still holds, whose generation
/// keeps that reader silent while the newer session speaks.
fn refuse_live_replacement(existing: Option<&mut PtySession>, id: u32) -> Result<(), String> {
    if existing.map(session_is_alive).unwrap_or(false) {
        return Err(format!(
            "Terminal {id} is already owned by a running session"
        ));
    }
    Ok(())
}

/// Spawn the shell in the open repository (the session's working directory), or in
/// `cwd` when it names an existing folder — the Explorer's "Open in Integrated
/// Terminal". `shell` is the Terminal Shell setting's value (`"gitBash"` the default,
/// `"ggsBash"` and `"powershell"` the alternatives); every new terminal re-reads it, so
/// a Settings change reaches the next terminal without a restart. `shell_path` names an
/// explicit executable (an extension's `createTerminal({ shellPath })`) and wins over
/// the setting; `shell_args` replaces the per-shell default arguments with the caller's.
/// Spawn a terminal's shell. Everything from the pty open to the reader threads runs on
/// the blocking pool (`spawn_blocking`), never the caller's thread: a synchronous Tauri
/// command executes ON the main thread, and the FIRST spawn of a session — ConPTY's cold
/// initialization, the shell executable's first-execution scan — is exactly the slow one.
/// Run there, it froze the whole window for as long as the spawn took, and the terminal's
/// first open looked like a panel that never loads (the owner's 2026-12-05 report).
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn pty_create(
    app: TauriAppHandle,
    webview: tauri::Webview,
    request: tauri::ipc::Request<'_>,
    id: u32,
    cols: u16,
    rows: u16,
    shell: Option<String>,
    cwd: Option<String>,
    env: Option<Vec<PtyEnvMutator>>,
    shell_path: Option<String>,
    shell_args: Option<Vec<String>>,
) -> Result<String, String> {
    if crate::cmd_sandbox::is_remote_caller(&webview, &request) && shell_path.is_some() {
        return Err(
            "PTY_REMOTE_CUSTOM_SHELL_FORBIDDEN: 远程会话不允许自定义终端可执行文件路径"
                .to_owned(),
        );
    }
    let workspace = app
        .state::<ggs_base::workspace::WorkspaceRoots>()
        .first()
        .or_else(|| {
            std::env::current_dir()
                .ok()
                .map(|p| p.display().to_string())
        })
        .unwrap_or_else(|| ".".to_string());
    let cwd = resolve_cwd(cwd.as_deref(), &workspace);
    // When Global Sandbox is enabled, block launching a terminal outside allowed dirs.
    ggs_sandbox::check_global_sandbox_path(
        &ggs_base::paths::ggs_home(),
        std::path::Path::new(&cwd),
        false,
    )?;
    tauri::async_runtime::spawn_blocking(move || {
        pty_create_spawn(app, id, cols, rows, shell, cwd, env, shell_path, shell_args)
    })
    .await
    .map_err(|e| format!("Could not start the shell: {e}"))?
}

/// The spawn half of [`pty_create`], off the main thread: the pty open, the shell
/// process, the session's insert and its reader threads.
#[allow(clippy::too_many_arguments)]
fn pty_create_spawn(
    app: TauriAppHandle,
    id: u32,
    cols: u16,
    rows: u16,
    shell: Option<String>,
    cwd: String,
    env: Option<Vec<PtyEnvMutator>>,
    shell_path: Option<String>,
    shell_args: Option<Vec<String>>,
) -> Result<String, String> {
    let state = app.state::<Mutex<PtyState>>();
    // The gate, before anything is spawned: a refused create must not leak a pty or a
    // shell. The check repeats under the insert lock below — the gap between here and
    // there is the one window another create could win, and a shell this command has
    // already spawned closes politely on the refusal rather than leaking.
    {
        let mut sessions = lock_sessions(&state);
        refuse_live_replacement(sessions.sessions.get_mut(&id), id)?;
    }

    let pty_system = native_pty_system();
    let pair = pty_system
        .openpty(PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        })
        .map_err(|e| format!("Could not open a terminal: {e}"))?;

    let (mut command, shell_name) =
        build_shell_command(shell.as_deref(), shell_path.as_deref(), shell_args.as_deref())?;
    command = maybe_wrap_terminal_command(command, &cwd);
    command.cwd(&cwd);
    if let Some(mutators) = env.as_deref() {
        let (set, removed) = resolve_env_mutators(mutators, |name| {
            command
                .get_env(name)
                .map(|v| v.to_string_lossy().into_owned())
                .or_else(|| std::env::var(name).ok())
        });
        for (k, v) in set {
            command.env(k, v);
        }
        for k in removed {
            command.env_remove(k);
        }
    }

    let child = pair
        .slave
        .spawn_command(command)
        .map_err(|e| format!("Could not start the shell: {e}"))?;
    let writer = std::sync::Arc::new(Mutex::new(
        pair.master.take_writer().map_err(|e| format!("{e}"))?,
    ));
    let mut reader = pair
        .master
        .try_clone_reader()
        .map_err(|e| format!("Could not read the terminal output: {e}"))?;
    // The slave is only needed for the spawn above; keeping it open can keep the master's
    // read side from reporting EOF once the shell exits.
    drop(pair.slave);

    // Insert (replacing any half-dead session left under this id) before spawning the reader
    // thread, so an instantly-exiting shell cannot remove the entry after this insert.
    static GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let gen = GEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tail = std::sync::Arc::new(Mutex::new(String::new()));
    let reader_tail = tail.clone();
    let session = PtySession {
        gen,
        name: shell_name.clone(),
        cols,
        rows,
        writer,
        child,
        master: pair.master,
        tail,
    };
    let replaced;
    {
        let mut sessions = lock_sessions(&state);
        // The gate again, atomically with the insert: the pre-spawn check narrowed the
        // race but cannot close it, and a live session that landed meanwhile is another
        // page's shell — this create's own closes politely (its history flushes) off
        // the command's back, and the live entry stays untouched.
        if let Err(error) = refuse_live_replacement(sessions.sessions.get_mut(&id), id) {
            drop(sessions);
            let mut doomed = session;
            std::thread::spawn(move || close_session(&mut doomed));
            return Err(error);
        }
        replaced = sessions.sessions.remove(&id);
        sessions.sessions.insert(id, session);
    }
    if let Some(mut old) = replaced {
        std::thread::spawn(move || close_session(&mut old));
    }
    // Another frontend's terminal page adopts this session on the announcement (§8.6 #5).
    emit_sessions_changed(&app);

    // Drain the session on its own thread, forwarding output as events; exit ends the
    // stream. The path batches before it emits: a read loop emitting per 8 KiB read turns
    // a chatty command (cargo build, npm install) into thousands of broadcast events a
    // second, and on macOS every broadcast emit is an evaluateJavaScript in EVERY webview
    // on the main thread — the whole UI, relay included, pays for the terminal's noise.
    // The reader stays as tight as ever; a coalescer behind a channel gathers what the
    // next few milliseconds bring (or [`OUTPUT_FLUSH_BYTES`], whichever comes first) into
    // one event. Order is preserved end to end: one channel, one coalescer, and the exit
    // follows the last gathered bytes because the reader's end drops the sender only
    // after its final read.
    let event_app = app.clone();
    let (out_tx, out_rx) = std::sync::mpsc::channel::<Vec<u8>>();
    std::thread::spawn(move || {
        let mut buf = [0u8; 8192];
        loop {
            match reader.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if out_tx.send(buf[..n].to_vec()).is_err() {
                        break;
                    }
                }
            }
        }
    });
    std::thread::spawn(move || {
        let event_name = format!("studio://pty-output-{id}");
        let state = event_app.try_state::<Mutex<PtyState>>();
        let mut pending: Vec<u8> = Vec::new();
        let mut carry: Vec<u8> = Vec::new();
        let mut quiet = true;
        while gather_batch(&out_rx, &mut pending, &mut quiet) {
            let payload = decode_pty_chunk(&mut carry, &pending);
            if !payload.is_empty() && may_speak_for(state.as_deref(), id, gen) {
                push_tail(&reader_tail, &payload);
                let _ = event_app.emit(event_name.as_str(), payload);
            }
            pending.clear();
        }
        if !carry.is_empty() && may_speak_for(state.as_deref(), id, gen) {
            // Stream end: whatever incomplete sequence remains is terminal damage —
            // flush it lossily (one U+FFFD) rather than dropping it.
            let tail = String::from_utf8_lossy(&carry).into_owned();
            let _ = event_app.emit(event_name.as_str(), tail);
        }
        if may_speak_for(state.as_deref(), id, gen) {
            let _ = event_app.emit(format!("studio://pty-exit-{id}").as_str(), ());
        }
        if let Some(state) = state {
            let mut sessions = lock_sessions(&state);
            // Only reap this generation: a newer session may already own the id.
            if sessions
                .sessions
                .get(&id)
                .map(|s| s.gen == gen)
                .unwrap_or(false)
            {
                sessions.sessions.remove(&id);
                drop(sessions);
                // The exit event above retires the frontends' own copies; the session-set
                // change retires a terminal page that never held this one (§8.6 #5).
                emit_sessions_changed(&event_app);
            }
        }
    });
    Ok(shell_name)
}

/// Warm the PTY stack once per run, off the window's thread: the first `openpty` in a
/// process initializes the ConPTY infrastructure (conhost's image and its first
/// process), and paid at the user's first terminal click it is the difference between a
/// terminal that is up in a blink and one that sits blank for seconds. The throwaway
/// pair is dropped at once — its conhost exits with it — the warm-up stays. Called from
/// the composition root's setup, beside the other off-thread boot work.
pub fn prewarm_pty_system() {
    std::thread::spawn(|| {
        let pair = native_pty_system().openpty(PtySize {
            rows: 2,
            cols: 16,
            pixel_width: 0,
            pixel_height: 0,
        });
        drop(pair); // an Err is the platform's answer — the first create reports it in the view
    });
}

/// Whether generation `gen` may still speak for `id` — its output events and its death.
/// A replaced session keeps its reader (the OS's tty layer wants the master drained for
/// the shell's own exit to land, see [`close_session`]) but must never reach the
/// frontend now watching the newer session under the same id. An entry still naming
/// this generation speaks; a newer one silences it; no entry at all — the id was
/// killed — keeps speaking, because the reader's `pty-exit` announcement is the
/// frontend's cue to retire a session it created (the session-set event retires only
/// the adopted ones).
fn may_speak_for(state: Option<&Mutex<PtyState>>, id: u32, gen: u64) -> bool {
    let Some(state) = state else { return true };
    let sessions = state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    generation_may_speak(sessions.sessions.get(&id).map(|session| session.gen), gen)
}

/// The gate's pure half: the id's map entry generation, if any, decides.
fn generation_may_speak(current: Option<u64>, gen: u64) -> bool {
    match current {
        Some(owned) => owned == gen,
        None => true,
    }
}

/// Write the shell's input. The pipe write runs off the command thread: a child that
/// never reads its stdin (`more` paused, XOFF flow control) parks `write_all` until its
/// buffer drains, and under the sessions' global lock that one write used to stop every
/// other pty command and the reader threads' exit reaping. Only the session's own
/// writer lock is held for the write; the global one, just long enough to clone the
/// handle.
#[tauri::command]
pub async fn pty_write(app: TauriAppHandle, id: u32, data: String) -> Result<(), String> {
    let writer = with_session(&app, id, |session| {
        Ok(std::sync::Arc::clone(&session.writer))
    })?;
    tauri::async_runtime::spawn_blocking(move || {
        let mut writer = writer
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        writer
            .write_all(data.as_bytes())
            .and_then(|_| writer.flush())
            .map_err(|e| format!("Could not write to the terminal: {e}"))
    })
    .await
    .map_err(|e| format!("Could not write to the terminal: {e}"))?
}

#[tauri::command]
pub fn pty_resize(app: TauriAppHandle, id: u32, cols: u16, rows: u16) -> Result<(), String> {
    // A same-size call (a frontend echoing the event back) resizes nothing and broadcasts
    // nothing; a real change rides the master AND every other frontend showing the
    // terminal (§8.6 #5: the attacher's viewport governs, the creator deforms along).
    let changed = with_session(&app, id, |session| {
        if !session.set_size(cols, rows) {
            return Ok(false);
        }
        session
            .master
            .resize(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|e| format!("Could not resize the terminal: {e}"))?;
        Ok(true)
    })?;
    if changed {
        let _ = app.emit(
            format!("studio://pty-resized-{id}").as_str(),
            PtyResize { cols, rows },
        );
    }
    Ok(())
}

/// The live terminals (a frontend attaching to an instance lists the terminals it can
/// join — §8.6 #5): the session-sync vocabulary, in list order.
#[tauri::command]
pub fn pty_list(app: TauriAppHandle) -> Vec<PtySessionInfo> {
    let state = app.state::<Mutex<PtyState>>();
    let mut sessions: Vec<PtySessionInfo> = lock_sessions(&state)
        .sessions
        .iter()
        .map(|(id, session)| PtySessionInfo {
            id: *id,
            name: session.name.clone(),
        })
        .collect();
    sessions.sort_by_key(|info| info.id);
    sessions
}

/// The recent output of a terminal, at most `bytes` (default and cap: [`TAIL_BYTES`]) — the
/// replay a joining frontend writes before it follows `studio://pty-output-{id}` live.
#[tauri::command]
pub fn pty_tail(app: TauriAppHandle, id: u32, bytes: Option<usize>) -> Result<String, String> {
    let state = app.state::<Mutex<PtyState>>();
    let sessions = lock_sessions(&state);
    let session = sessions.sessions.get(&id).ok_or("no such terminal")?;
    let tail = session
        .tail
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let want = bytes.unwrap_or(TAIL_BYTES).min(TAIL_BYTES);
    let mut start = tail.len().saturating_sub(want);
    while !tail.is_char_boundary(start) {
        start += 1;
    }
    Ok(tail[start..].to_owned())
}

/// How many terminals run in this instance (the Remote Access summary, R21).
pub fn session_count(app: &TauriAppHandle) -> u32 {
    app.try_state::<Mutex<PtyState>>()
        .map(|state| lock_sessions(&state).sessions.len() as u32)
        .unwrap_or(0)
}

/// Gather one output batch from the reader's channel into `pending`: the first chunk
/// blocks (the stream is quiet), the rest ride the coalesce window until it goes quiet
/// again or the batch is big enough to flush. Answers false once the stream ended and
/// nothing more will come.
/// One output batch. `quiet` carries the gap state across batches: the FIRST chunk
/// after a quiet gap leaves at once (the interactive case — a key's echo never waits
/// the window; whatever already queues behind it rides along), and while the stream
/// stays chatty the window keeps gathering as before — a `cargo build` still crosses
/// as far fewer broadcast events. A window that expires with nothing behind it puts
/// the stream back to quiet, so the next burst's head leads again.
fn gather_batch(
    rx: &std::sync::mpsc::Receiver<Vec<u8>>,
    pending: &mut Vec<u8>,
    quiet: &mut bool,
) -> bool {
    match rx.recv() {
        Ok(chunk) => pending.extend_from_slice(&chunk),
        Err(_) => return false,
    }
    let mut gathered = false;
    while pending.len() < OUTPUT_FLUSH_BYTES {
        let chunk = if *quiet && !gathered {
            // Leading edge: nothing is waiting behind the head yet — probe, don't wait.
            rx.try_recv().ok()
        } else {
            rx.recv_timeout(OUTPUT_COALESCE).ok()
        };
        match chunk {
            Some(chunk) => {
                pending.extend_from_slice(&chunk);
                gathered = true;
            }
            None => break,
        }
    }
    // Chunks behind the head mean the stream is busy — the next batch gathers behind
    // the window again; a lone head stays interactive.
    *quiet = !gathered;
    true
}

/// The session's working directory: the requested folder when it exists (the Explorer's
/// "Open in Integrated Terminal"), else the open workspace — and when even the workspace
/// is gone from the disk (renamed, deleted, a drive not mounted yet), the user's home
/// directory. ConPTY refuses to spawn into a working directory that does not exist, so
/// a stale workspace used to fail EVERY new terminal until a valid folder was opened.
fn resolve_cwd(requested: Option<&str>, workspace: &str) -> String {
    let normalize = |path: &str| {
        if cfg!(windows) {
            path.replace('/', "\\")
        } else {
            path.to_string()
        }
    };
    let is_dir = |path: &str| std::fs::metadata(path).map(|m| m.is_dir()).unwrap_or(false);
    if let Some(folder) = requested {
        if is_dir(folder) {
            return normalize(folder);
        }
    }
    if is_dir(workspace) {
        return normalize(workspace);
    }
    home_dir()
        .map(|h| normalize(&h))
        .unwrap_or_else(|| ".".to_string())
}

/// The user's home directory — the last resort a terminal's working directory has.
fn home_dir() -> Option<String> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(|p| p.to_string_lossy().into_owned())
}

/// How long a close waits for the polite exit to land before the hard kill.
const CLOSE_GRACE: std::time::Duration = std::time::Duration::from_millis(1500);

/// Close a session politely: an `exit` on the shell's stdin lets an interactive shell run
/// its own exit path — Git Bash flushes `~/.bash_history`, PowerShell's PSReadLine flushes
/// its history, GGS Bash flushes its own — where a bare kill loses all of it (the command
/// history of every closed terminal, gone since the first build). A busy command leaves
/// the `exit` queued behind it; [`CLOSE_GRACE`] bounds the wait, the kill ends it, and a
/// bounded poll past the kill reaps the child — the signal crosses asynchronously, so a
/// `try_wait` the instant after the kill returned can still answer "running", and the
/// contract "returns with the child reaped" holds once the poll has seen the exit. The
/// poll is bounded, never a blocking wait: the session's reader thread must keep
/// draining the master for the shell to exit at all on macOS (its tty layer holds a
/// slave's close until the output queue is empty — a shell nobody reads wedges inside
/// its own exit, past SIGKILL, and a blocking wait parked the test thread for 47 minutes
/// on CI), and a drain that died must not park this thread forever behind it. The reader
/// thread announces the exit to the frontends exactly as before.
fn close_session(session: &mut PtySession) {
    // The polite `exit` takes the writer only when it is free: a pty_write parked on a
    // shell that never reads its stdin holds the lock, and the pipe such a write blocked
    // on is full — the `exit` could not be delivered anyway. The close falls straight to
    // the bounded wait and the kill, never queues behind a parked writer.
    if let Ok(mut writer) = session.writer.try_lock() {
        let _ = writer.write_all(b"exit\r");
        let _ = writer.flush();
    }
    let deadline = std::time::Instant::now() + CLOSE_GRACE;
    loop {
        match session.child.try_wait() {
            Ok(Some(_)) | Err(_) => return,
            Ok(None) if std::time::Instant::now() >= deadline => break,
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(20)),
        }
    }
    let _ = session.child.kill();
    // A SIGKILLed child answers its wait in milliseconds; the poll is the reaping, and
    // its bound is the backstop, not the expectation.
    let reaping = std::time::Instant::now() + CLOSE_GRACE;
    loop {
        match session.child.try_wait() {
            Ok(Some(_)) | Err(_) => return,
            Ok(None) if std::time::Instant::now() >= reaping => return,
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(20)),
        }
    }
}

/// Kill the shell (the "trash" action): politely first — an interactive shell writes its
/// command history on its own exit — then hard past the grace. The reader thread notices
/// the exit and emits it.
#[tauri::command]
pub fn pty_kill(app: TauriAppHandle, id: u32) -> Result<(), String> {
    let session = {
        let state = app.state::<Mutex<PtyState>>();
        let mut guard = lock_sessions(&state);
        guard.sessions.remove(&id)
    };
    if let Some(mut session) = session {
        emit_sessions_changed(&app);
        // Off the command: the close waits out the shell's own exit, and the caller —
        // often a page already unloading — answers at once.
        std::thread::spawn(move || close_session(&mut session));
    }
    Ok(())
}

/// The shell a new terminal opens. Windows: Git Bash — the setting's default — is
/// Git for Windows' own bash, located by `find_git_bash` (the registry, the standard
/// install roots, then the PATH), and where none is installed the bundled GGS Bash
/// stands in (the owner's 2026-10-13 direction; its dialect is Git Bash's, so the
/// stand-in is the same shell to sit in); GGS Bash by name is the sidecar beside the
/// app binary, the same host lookup every extension backend resolves through;
/// PowerShell is the fallback. Everywhere else neither bash of the setting exists
/// (2026-10-13, the owner's direction): the terminal opens the system's own shell —
/// `$SHELL`, `sh` when unset — whatever the stored setting says.
fn shell_command(shell: Option<&str>, default_args: bool) -> Result<(CommandBuilder, String), String> {
    if !cfg!(windows) {
        let shell = std::env::var("SHELL").unwrap_or_else(|_| "sh".to_owned());
        let name = shell.rsplit('/').next().unwrap_or("sh").to_owned();
        let mut command = CommandBuilder::new(&shell);
        command.env("TERM", "xterm-256color");
        return Ok((command, name));
    }
    if shell == Some("ggsBash") {
        let path = ggs_base::sidecar::resolve_host("ggs-bash")
            .map_err(|error| format!("GGS Bash is not available: {error}"))?;
        let mut command = CommandBuilder::new(&path);
        if default_args {
            command.arg("-i");
        }
        command.env("TERM", "xterm-256color");
        return Ok((command, "ggs-bash".to_owned()));
    }
    if shell == Some("gitBash") {
        if let Some(path) = ggs_git::locate::find_git_bash() {
            let mut command = CommandBuilder::new(&path);
            // Git Bash's own shortcut shape: a login shell, so its profile sets up
            // the prompt and the PATH the way a standalone Git Bash terminal shows
            // them.
            if default_args {
                command.arg("--login");
                command.arg("-i");
            }
            command.env("TERM", "xterm-256color");
            return Ok((command, "git-bash".to_owned()));
        }
        // No Git Bash on the machine: GGS Bash stands in rather than failing the
        // terminal outright.
        let path = ggs_base::sidecar::resolve_host("ggs-bash").map_err(|error| {
            format!("Git Bash was not found on this machine and GGS Bash is not available: {error}")
        })?;
        let mut command = CommandBuilder::new(&path);
        if default_args {
            command.arg("-i");
        }
        command.env("TERM", "xterm-256color");
        return Ok((command, "ggs-bash".to_owned()));
    }
    let spec = resolve_windows_powershell();
    let mut command = CommandBuilder::new(&spec.program);
    if default_args {
        for arg in spec.default_args {
            command.arg(arg);
        }
    }
    Ok((command, spec.name.to_owned()))
}

/// Resolved Windows fallback shell specification (PowerShell 5.1 -> PowerShell 7 -> cmd.exe).
#[derive(Clone, Debug, PartialEq, Eq)]
struct WindowsShellSpec {
    program: String,
    default_args: Vec<&'static str>,
    name: &'static str,
}

/// Expand literal `%SystemRoot%` / `%WINDIR%` tokens that remain unexpanded when a Windows
/// registry `PATH` entry is stored as `REG_SZ` instead of `REG_EXPAND_SZ`.
fn expand_windows_system_root(entry: &str, system_root: &str) -> String {
    let mut out = String::with_capacity(entry.len());
    let mut rest = entry;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let Some(end) = after.find('%') else {
            out.push_str(&rest[start..]);
            return out;
        };
        let token = &after[..end];
        if token.eq_ignore_ascii_case("SystemRoot") || token.eq_ignore_ascii_case("WINDIR") {
            out.push_str(system_root);
        } else {
            out.push('%');
            out.push_str(token);
            out.push('%');
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    out
}

/// Pure resolver for the Windows PowerShell / fallback shell.
/// `portable-pty` passes `argv[0]` as `CreateProcessW`'s non-null `lpApplicationName`, so a
/// bare `"powershell.exe"` fails with `ERROR_FILE_NOT_FOUND` (os error 2) whenever
/// `WindowsPowerShell\v1.0` is absent from or unexpanded in `PATH`. Resolving an explicit
/// absolute path avoids relying on `PATH` lookup inside `portable-pty`.
fn resolve_windows_powershell_with<F>(
    system_root: &str,
    comspec: Option<&str>,
    program_files: &[String],
    local_app_data: Option<&str>,
    path_dirs: &[String],
    is_file: F,
) -> WindowsShellSpec
where
    F: Fn(&std::path::Path) -> bool,
{
    let root = std::path::Path::new(system_root);
    // 1. Standard Windows PowerShell 5.1 locations (independent of PATH).
    for subdir in ["System32", "Sysnative"] {
        let candidate = root
            .join(subdir)
            .join("WindowsPowerShell")
            .join("v1.0")
            .join("powershell.exe");
        if is_file(&candidate) {
            return WindowsShellSpec {
                program: candidate.to_string_lossy().into_owned(),
                default_args: vec!["-NoLogo"],
                name: "powershell",
            };
        }
    }

    // 2. Search PATH (with %SystemRoot% / %WINDIR% expanded) for powershell.exe.
    for raw_dir in path_dirs {
        let expanded = expand_windows_system_root(raw_dir, system_root);
        let candidate = std::path::Path::new(&expanded).join("powershell.exe");
        if is_file(&candidate) {
            return WindowsShellSpec {
                program: candidate.to_string_lossy().into_owned(),
                default_args: vec!["-NoLogo"],
                name: "powershell",
            };
        }
    }

    // 3. Fall back to PowerShell 7+ (pwsh.exe) in PATH or standard install locations.
    for raw_dir in path_dirs {
        let expanded = expand_windows_system_root(raw_dir, system_root);
        let candidate = std::path::Path::new(&expanded).join("pwsh.exe");
        if is_file(&candidate) {
            return WindowsShellSpec {
                program: candidate.to_string_lossy().into_owned(),
                default_args: vec!["-NoLogo"],
                name: "powershell",
            };
        }
    }
    for pf in program_files {
        let candidate = std::path::Path::new(pf)
            .join("PowerShell")
            .join("7")
            .join("pwsh.exe");
        if is_file(&candidate) {
            return WindowsShellSpec {
                program: candidate.to_string_lossy().into_owned(),
                default_args: vec!["-NoLogo"],
                name: "powershell",
            };
        }
    }
    if let Some(lad) = local_app_data {
        let candidate = std::path::Path::new(lad)
            .join("Microsoft")
            .join("WindowsApps")
            .join("pwsh.exe");
        if is_file(&candidate) {
            return WindowsShellSpec {
                program: candidate.to_string_lossy().into_owned(),
                default_args: vec!["-NoLogo"],
                name: "powershell",
            };
        }
    }

    // 4. Final fallback: cmd.exe (%ComSpec% or %SystemRoot%\System32\cmd.exe).
    if let Some(cs) = comspec {
        if !cs.is_empty() && is_file(std::path::Path::new(cs)) {
            return WindowsShellSpec {
                program: cs.to_owned(),
                default_args: vec![],
                name: "cmd",
            };
        }
    }
    let cmd_exe = root.join("System32").join("cmd.exe");
    if is_file(&cmd_exe) {
        return WindowsShellSpec {
            program: cmd_exe.to_string_lossy().into_owned(),
            default_args: vec![],
            name: "cmd",
        };
    }

    WindowsShellSpec {
        program: "powershell.exe".to_owned(),
        default_args: vec!["-NoLogo"],
        name: "powershell",
    }
}

fn windows_system_root() -> String {
    std::env::var("SystemRoot")
        .or_else(|_| std::env::var("WINDIR"))
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| r"C:\Windows".to_owned())
}

fn windows_path_dirs() -> Vec<String> {
    std::env::var_os("PATH")
        .map(|p| {
            std::env::split_paths(&p)
                .map(|d| d.to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default()
}

fn resolve_windows_powershell() -> WindowsShellSpec {
    let system_root = windows_system_root();
    let comspec = std::env::var("ComSpec").ok();
    let mut program_files = Vec::new();
    for key in ["ProgramFiles", "ProgramW6432"] {
        if let Ok(val) = std::env::var(key) {
            if !val.trim().is_empty() && !program_files.contains(&val) {
                program_files.push(val);
            }
        }
    }
    if program_files.is_empty() {
        program_files.push(r"C:\Program Files".to_owned());
    }
    let local_app_data = std::env::var("LOCALAPPDATA").ok();
    let path_dirs = windows_path_dirs();
    resolve_windows_powershell_with(
        &system_root,
        comspec.as_deref(),
        &program_files,
        local_app_data.as_deref(),
        &path_dirs,
        |p| p.is_file(),
    )
}

/// Resolve a bare executable name passed via `shell_path` on Windows (such as
/// `"powershell.exe"` or `"cmd.exe"`) into an absolute path so `CreateProcessW` does not
/// fail with `os error 2` when the executable's directory is missing from `PATH`.
fn resolve_windows_bare_shell(path: &str) -> String {
    if path.contains('\\') || path.contains('/') {
        return path.to_owned();
    }
    let lower = path.to_ascii_lowercase();
    if lower == "powershell" || lower == "powershell.exe" {
        return resolve_windows_powershell().program;
    }
    let system_root = windows_system_root();
    if lower == "cmd" || lower == "cmd.exe" {
        if let Ok(cs) = std::env::var("ComSpec") {
            if !cs.is_empty() && std::path::Path::new(&cs).is_file() {
                return cs;
            }
        }
        let cmd = std::path::Path::new(&system_root)
            .join("System32")
            .join("cmd.exe");
        if cmd.is_file() {
            return cmd.to_string_lossy().into_owned();
        }
    }
    let with_exe = if lower.ends_with(".exe") {
        None
    } else {
        Some(format!("{path}.exe"))
    };
    for raw_dir in windows_path_dirs() {
        let expanded = expand_windows_system_root(&raw_dir, &system_root);
        let dir = std::path::Path::new(&expanded);
        let direct = dir.join(path);
        if direct.is_file() {
            return direct.to_string_lossy().into_owned();
        }
        if let Some(ref exe_name) = with_exe {
            let cand = dir.join(exe_name);
            if cand.is_file() {
                return cand.to_string_lossy().into_owned();
            }
        }
    }
    path.to_owned()
}

fn with_session<T>(
    app: &TauriAppHandle,
    id: u32,
    work: impl FnOnce(&mut PtySession) -> Result<T, String>,
) -> Result<T, String> {
    let state = app.state::<Mutex<PtyState>>();
    let mut guard = lock_sessions(&state);
    match guard.sessions.get_mut(&id) {
        Some(session) => work(session),
        None => Err("The terminal has exited".to_string()),
    }
}

/// GGS-patch: one terminal-output chunk, carrying the tail of a multi-byte UTF-8
/// sequence that this read split (the kernel splits at arbitrary boundaries; a per-read
/// lossy decode rendered the split sequence as U+FFFD garbage — a CJK filename in `ls`,
/// a localized git message). `carry` keeps the tail bytes across calls; a final call
/// with an empty chunk flushes the tail lossily. A hard-invalid byte (binary output
/// through the terminal) is never held: it leaves as one U+FFFD, because holding it
/// would wedge the decoder with every later byte piling up behind.
fn decode_pty_chunk(carry: &mut Vec<u8>, chunk: &[u8]) -> String {
    carry.extend_from_slice(chunk);
    let mut payload = String::new();
    loop {
        let (complete, invalid) = match std::str::from_utf8(carry) {
            Ok(_) => (carry.len(), 0),
            Err(error) => match error.error_len() {
                None => (error.valid_up_to(), 0),
                Some(len) => (error.valid_up_to(), len),
            },
        };
        payload.push_str(&String::from_utf8_lossy(&carry[..complete]));
        carry.drain(..complete + invalid);
        if invalid == 0 {
            return payload;
        }
        payload.push('\u{FFFD}');
    }
}

#[cfg(test)]
mod tests {
    use super::{
        close_session, decode_pty_chunk, gather_batch, push_tail, resolve_cwd, shell_command,
        size_changed, PtySession, TAIL_BYTES,
    };

    #[test]
    fn a_same_size_resize_is_no_change_and_a_real_one_is() {
        // The broadcast gate (§8.6 #5): a frontend echoing `pty-resized` back as a resize
        // of the size it just adopted must not answer "changed" — the two frontends would
        // ping-pong the event forever. Only a genuinely different size does.
        let mut cols = 80u16;
        let mut rows = 24u16;
        assert!(size_changed(&mut cols, &mut rows, 100, 30));
        assert_eq!((cols, rows), (100, 30));
        assert!(!size_changed(&mut cols, &mut rows, 100, 30));
        // One dimension differing is still a real resize.
        assert!(size_changed(&mut cols, &mut rows, 100, 24));
        assert_eq!((cols, rows), (100, 24));
        assert!(size_changed(&mut cols, &mut rows, 80, 24));
        assert_eq!((cols, rows), (80, 24));
    }

    #[test]
    fn a_burst_of_small_reads_crosses_as_far_fewer_batches() {
        // The coalescer's whole point (see the reader thread): a shell that answers one
        // read per token must not become one broadcast event per read. A burst that
        // lands within the coalesce window gathers into fewer batches — and the stream
        // end still delivers whatever remains. Asserting "far fewer", not an exact
        // count, keeps the test honest under a loaded machine.
        let (tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
        const CHUNKS: usize = 200;
        for i in 0..CHUNKS {
            tx.send(format!("line {i}\n").into_bytes()).unwrap();
        }
        drop(tx);
        let mut batches = 0;
        let mut bytes = Vec::new();
        let mut pending = Vec::new();
        let mut quiet = true;
        while gather_batch(&rx, &mut pending, &mut quiet) {
            batches += 1;
            bytes.append(&mut pending);
            pending.clear();
        }
        assert!(batches < CHUNKS / 4, "{batches} batches for {CHUNKS} reads");
        let text = String::from_utf8(bytes).unwrap();
        assert_eq!(text.lines().count(), CHUNKS);
        assert!(text.ends_with("line 199\n"));
    }

    #[test]
    fn a_quiet_stream_still_delivers_each_chunk() {
        // No burst, just two reads spaced past the coalesce window: each is its own
        // batch, nothing coalesced away and nothing held back.
        let (tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
        tx.send(b"first".to_vec()).unwrap();
        let mut pending = Vec::new();
        let mut quiet = true;
        assert!(gather_batch(&rx, &mut pending, &mut quiet));
        assert_eq!(pending, b"first");
        pending.clear();
        std::thread::sleep(super::OUTPUT_COALESCE * 2);
        tx.send(b"second".to_vec()).unwrap();
        assert!(gather_batch(&rx, &mut pending, &mut quiet));
        assert_eq!(pending, b"second");
        drop(tx);
        assert!(!gather_batch(&rx, &mut pending, &mut quiet));
    }

    #[test]
    fn a_quiet_streams_first_chunk_leaves_without_waiting_the_window() {
        // The leading edge (the 2026-10-16 response-latency pass): after a quiet gap the
        // head emits at once instead of gathering behind the 8 ms window. Prove it by
        // racing: the gather thread reports it started (the head was queued before it),
        // the follower is sent 2 ms later — inside the old 8 ms window (which would have
        // swallowed it into the head's batch), far behind the new leading edge (which
        // has already left with the head alone). The start signal keeps the race
        // scheduling-free: no sleep has to guess when the thread begins.
        let (tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
        let (started_tx, started_rx) = std::sync::mpsc::channel::<()>();
        let (batch_tx, batch_rx) = std::sync::mpsc::channel::<Vec<u8>>();
        tx.send(b"echo".to_vec()).unwrap();
        let gather = std::thread::spawn(move || {
            started_tx.send(()).unwrap();
            let mut pending = Vec::new();
            let mut quiet = true;
            while gather_batch(&rx, &mut pending, &mut quiet) {
                batch_tx.send(pending.clone()).unwrap();
                pending.clear();
            }
        });
        started_rx.recv().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(2));
        tx.send(b"later".to_vec()).unwrap();
        drop(tx);
        gather.join().unwrap();
        let mut batches: Vec<Vec<u8>> = Vec::new();
        while let Ok(batch) = batch_rx.recv() {
            batches.push(batch);
        }
        assert_eq!(batches, vec![b"echo".to_vec(), b"later".to_vec()]);
    }

    #[test]
    fn the_tail_keeps_the_newest_output_at_char_boundaries() {
        let tail = std::sync::Mutex::new(String::new());
        push_tail(&tail, "héllo ");
        push_tail(&tail, &"界".repeat(TAIL_BYTES));
        let kept = tail.lock().unwrap();
        assert!(kept.len() <= TAIL_BYTES);
        assert!(kept.ends_with("界"));
        assert!(kept.chars().all(|c| c == '界'));
    }

    #[test]
    fn the_default_shell_is_the_platform_one_and_the_bashes_are_windows_only() {
        if cfg!(windows) {
            let (.., name) = shell_command(None, true).unwrap();
            assert_eq!(name, "powershell");
            // GGS Bash resolves exactly where the extension backends find their
            // hosts: `GGS_ENGINE_HOST` is the test override.
            let host = tempfile::TempDir::new().unwrap();
            let binary = host.path().join("ggs-bash.exe");
            std::fs::write(&binary, b"").unwrap();
            std::env::set_var("GGS_ENGINE_HOST", host.path());
            let (_command, name) = shell_command(Some("ggsBash"), true).unwrap();
            assert_eq!(name, "ggs-bash");
            std::env::remove_var("GGS_ENGINE_HOST");
            // Without the override the sidecar still resolves in a build tree (cargo
            // test builds the bin beside the harness), and names itself.
            let (_command, name) = shell_command(Some("ggsBash"), true).unwrap();
            assert_eq!(name, "ggs-bash");
            // Git Bash opens when one is found on the machine, and where none is the
            // bundled GGS Bash stands in; only a machine with neither reports the
            // miss.
            match shell_command(Some("gitBash"), true) {
                Ok((.., name)) => assert!(name == "git-bash" || name == "ggs-bash", "{name}"),
                Err(error) => {
                    assert!(ggs_git::locate::find_git_bash().is_none());
                    assert!(error.contains("Git Bash was not found"), "{error}");
                }
            }
        } else {
            // Off Windows neither bash of the setting exists (2026-10-13, the
            // owner's direction): every choice opens the system's own shell.
            let (.., system) = shell_command(None, true).unwrap();
            for choice in ["ggsBash", "gitBash", "powershell"] {
                let (.., name) = shell_command(Some(choice), true).unwrap();
                assert_eq!(name, system, "{choice} must open the system shell");
            }
        }
    }

    #[test]
    fn the_prewarm_warms_without_costing_the_pty_system_itself() {
        // The boot prewarm's contract: the throwaway pair is created and dropped off
        // thread (the ConPTY cold start is paid there, not at the user's first click),
        // and the pty system still answers a real openpty afterwards. Calling it twice
        // is harmless — a second warm-up is just another warm-up.
        super::prewarm_pty_system();
        super::prewarm_pty_system();
        let pair = portable_pty::native_pty_system()
            .openpty(portable_pty::PtySize {
                rows: 2,
                cols: 16,
                pixel_width: 0,
                pixel_height: 0,
            })
            .expect("the pty system answers after the prewarm");
        drop(pair);
    }

    #[test]
    fn a_split_multibyte_sequence_decides_whole() {
        // The sample character (U+4F60) is three bytes; a split after its first byte lands
        // it in the next chunk — the output must carry the whole character, no U+FFFD.
        let mut carry = Vec::new();
        let bytes = "你".as_bytes();
        let first = decode_pty_chunk(&mut carry, &bytes[..1]);
        assert_eq!(first, "", "the incomplete sequence holds");
        let second = decode_pty_chunk(&mut carry, &bytes[1..]);
        assert_eq!(second, "你");
        assert!(carry.is_empty());
    }

    #[test]
    fn a_trailing_incomplete_byte_stays_carried_for_the_stream_end_flush() {
        // The stream-end path (the reader loop's tail) flushes the carry lossily; the
        // decoder's job is to keep the incomplete byte out of the per-chunk output.
        let mut carry = Vec::new();
        let _ = decode_pty_chunk(&mut carry, "ok".as_bytes());
        let _ = decode_pty_chunk(&mut carry, &[0xF0]);
        assert_eq!(carry, vec![0xF0]);
        assert_eq!(String::from_utf8_lossy(&carry), "\u{FFFD}");
    }

    #[test]
    fn a_stray_invalid_byte_never_wedges_the_decoder() {
        // Binary output through the terminal (a `cat` of a binary, a stray continuation
        // byte) is a hard-invalid sequence, not an incomplete tail: before the
        // error_len() branch it stuck at the carry's head forever — every later chunk
        // joined it and nothing was emitted again.
        let mut carry = Vec::new();
        let first = decode_pty_chunk(&mut carry, &[b'a', 0x80, b'b']);
        assert_eq!(first, "a\u{FFFD}b");
        let second = decode_pty_chunk(&mut carry, "still alive 你".as_bytes());
        assert_eq!(second, "still alive 你");
        assert!(carry.is_empty());
    }

    use portable_pty::{native_pty_system, CommandBuilder, PtySize};
    use std::io::Read;

    #[test]
    fn the_shell_stays_alive_and_prints_a_prompt() {
        let pair = native_pty_system()
            .openpty(PtySize {
                rows: 24,
                cols: 80,
                pixel_width: 0,
                pixel_height: 0,
            })
            .unwrap();
        let mut command = if cfg!(windows) {
            let spec = super::resolve_windows_powershell();
            let mut c = CommandBuilder::new(&spec.program);
            for arg in spec.default_args {
                c.arg(arg);
            }
            c
        } else {
            CommandBuilder::new("sh")
        };
        command.cwd(std::env::temp_dir());
        let mut child = pair.slave.spawn_command(command).unwrap();
        drop(pair.slave);
        let mut reader = pair.master.try_clone_reader().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let _ = tx.send(String::from_utf8_lossy(&buf[..n]).into_owned());
                    }
                }
            }
        });
        let mut output = String::new();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
        while std::time::Instant::now() < deadline {
            if let Ok(chunk) = rx.recv_timeout(std::time::Duration::from_millis(200)) {
                output.push_str(&chunk);
            }
            if output.contains('>') || output.contains('$') {
                break;
            }
        }
        let status = child.try_wait().unwrap();
        assert!(
            status.is_none(),
            "the shell exited: {status:?}; output: {output:?}"
        );
        assert!(!output.is_empty(), "no prompt arrived");
        let _ = child.kill();
    }

    #[test]
    fn the_spawn_cwd_is_the_requested_folder_when_it_exists_and_the_workspace_otherwise() {
        // "Open in Integrated Terminal" names the folder; a path the disk lost (a deleted
        // directory, another machine's drive) falls back to the open workspace unchanged —
        // the plain new-terminal behavior. A workspace the disk lost too (renamed, deleted
        // after it was opened) falls back to the home directory: ConPTY refuses a working
        // directory that does not exist, and a stale workspace used to fail EVERY new
        // terminal until a valid folder was opened.
        let workspace = tempfile::TempDir::new().unwrap();
        let folder = tempfile::TempDir::new().unwrap();
        let ws = workspace.path().to_str().unwrap().to_owned();
        let folder = folder.path().to_str().unwrap().to_owned();
        let file = folder.clone() + "/plain.txt";
        std::fs::write(&file, b"").unwrap();
        assert_eq!(resolve_cwd(Some(&folder), &ws), folder);
        assert_eq!(resolve_cwd(None, &ws), ws);
        assert_eq!(resolve_cwd(Some("Z:\\no-such-folder-ggs"), &ws), ws);
        // A file is not a folder: the workspace stands in.
        assert_eq!(resolve_cwd(Some(&file), &ws), ws);
        // Even the workspace is gone: the home directory keeps the terminal usable.
        let home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(|p| p.to_string_lossy().into_owned())
            .expect("a home directory exists on every CI host");
        assert_eq!(resolve_cwd(None, "Z:\\no-such-workspace-ggs"), home);
        assert_eq!(
            resolve_cwd(Some("Z:\\no-such-folder-ggs"), "Z:\\no-such-workspace-ggs"),
            home
        );
    }

    #[test]
    fn the_polite_close_lands_the_shell_dead_within_its_grace() {
        // Every shell closes through close_session now: the `exit` lets an interactive
        // shell run its own exit path (the command history's flush), the kill is the
        // backstop. Either way the session's child is reaped and the function returns.
        let pair = native_pty_system()
            .openpty(PtySize {
                rows: 24,
                cols: 80,
                pixel_width: 0,
                pixel_height: 0,
            })
            .unwrap();
        let mut command = if cfg!(windows) {
            let spec = super::resolve_windows_powershell();
            let mut c = CommandBuilder::new(&spec.program);
            for arg in spec.default_args {
                c.arg(arg);
            }
            c
        } else {
            CommandBuilder::new("sh")
        };
        command.cwd(std::env::temp_dir());
        let child = pair.slave.spawn_command(command).unwrap();
        drop(pair.slave);
        let writer = pair.master.take_writer().unwrap();
        // The master is drained for the shell's whole life, as the session's reader
        // thread drains it in production: macOS's tty layer holds a slave's close until
        // its output queue is empty, so a shell whose prompt and echoed `exit` nobody
        // reads wedges inside its own exit — past the polite `exit`, past SIGHUP, past
        // SIGKILL (already exiting, it has nothing left to deliver to) — and no wait
        // ever reaps it. Linux discards the queue on close and never showed it.
        let mut reader = pair.master.try_clone_reader().unwrap();
        std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            while !matches!(reader.read(&mut buf), Ok(0) | Err(_)) {}
        });
        let mut session = PtySession {
            gen: 0,
            name: "test".to_owned(),
            cols: 80,
            rows: 24,
            writer: std::sync::Arc::new(std::sync::Mutex::new(writer)),
            child,
            master: pair.master,
            tail: std::sync::Arc::new(std::sync::Mutex::new(String::new())),
        };
        close_session(&mut session);
        let status = session.child.try_wait().unwrap();
        assert!(status.is_some(), "the shell outlived the close grace");
    }

    #[test]
    fn a_replaced_generation_stays_silent_and_a_killed_one_still_announces() {
        // The replacement gate (E1): when pty_create replaces a half-dead session, the OLD
        // reader keeps draining its master (the OS's tty layer wants it for the shell's own
        // exit to land) but must not speak on the id the newer session now owns — its
        // residual output and its `pty-exit` would retire the NEW session's frontend copy.
        // The gate decides from the map entry's generation: this generation speaks, a newer
        // one silences, and NO entry keeps speaking — a killed session's reader announcement
        // is the frontend's cue to retire a session it created (the three close/reap
        // commits' semantics, kept).
        assert!(
            super::generation_may_speak(None, 3),
            "no entry: the id is free to speak"
        );
        assert!(
            super::generation_may_speak(Some(3), 3),
            "this generation owns the id"
        );
        assert!(
            !super::generation_may_speak(Some(4), 3),
            "a newer generation owns the id: silence"
        );
    }

    #[test]
    fn a_live_session_refuses_a_second_create_and_a_dead_one_is_replaced() {
        // The id-collision gate (E-2): the collision must cost an error, never a killed
        // shell. A LIVE child under the id refuses the second create; after the polite
        // close reaps the child, the DEAD entry is exactly what the replace path exists
        // for — the half-dead map entry its reader still holds — and a create of that id
        // may proceed.
        let pair = native_pty_system()
            .openpty(PtySize {
                rows: 24,
                cols: 80,
                pixel_width: 0,
                pixel_height: 0,
            })
            .unwrap();
        let mut command = if cfg!(windows) {
            let spec = super::resolve_windows_powershell();
            let mut c = CommandBuilder::new(&spec.program);
            for arg in spec.default_args {
                c.arg(arg);
            }
            c
        } else {
            CommandBuilder::new("sh")
        };
        command.cwd(std::env::temp_dir());
        let child = pair.slave.spawn_command(command).unwrap();
        drop(pair.slave);
        // The master is drained for the shell's whole life, as the session's reader
        // thread drains it in production — the close below must be able to land.
        let mut reader = pair.master.try_clone_reader().unwrap();
        std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            while !matches!(reader.read(&mut buf), Ok(0) | Err(_)) {}
        });
        let mut session = PtySession {
            gen: 0,
            name: "test".to_owned(),
            cols: 80,
            rows: 24,
            writer: std::sync::Arc::new(std::sync::Mutex::new(pair.master.take_writer().unwrap())),
            child,
            master: pair.master,
            tail: std::sync::Arc::new(std::sync::Mutex::new(String::new())),
        };
        // Alive: the second create of this id errors, and names the id.
        let refusal = super::refuse_live_replacement(Some(&mut session), 9);
        assert!(refusal.is_err(), "a live session is never replaced");
        assert!(refusal.unwrap_err().contains('9'), "the error names the id");
        // No entry at all: the id is free.
        assert!(super::refuse_live_replacement(None, 9).is_ok());
        // Dead (the polite close reaps): the replace path's whole purpose.
        close_session(&mut session);
        assert!(
            session.child.try_wait().unwrap().is_some(),
            "the shell outlived the close grace"
        );
        assert!(super::refuse_live_replacement(Some(&mut session), 9).is_ok());
    }

    #[test]
    fn env_mutators_apply_replace_append_and_prepend_in_order() {
        let mutators = vec![
            super::PtyEnvMutator {
                variable: "CLAUDE_CODE_SSE_PORT".to_owned(),
                value: "54321".to_owned(),
                kind: 1,
            },
            super::PtyEnvMutator {
                variable: "PATH".to_owned(),
                value: ":/extra/bin".to_owned(),
                kind: 2,
            },
            super::PtyEnvMutator {
                variable: "PATH".to_owned(),
                value: "/front/bin:".to_owned(),
                kind: 3,
            },
        ];
        let (resolved, removed) = super::resolve_env_mutators(&mutators, |name| {
            if name == "PATH" {
                Some("/usr/bin".to_owned())
            } else {
                None
            }
        });
        assert_eq!(
            resolved,
            vec![
                ("CLAUDE_CODE_SSE_PORT".to_owned(), "54321".to_owned()),
                ("PATH".to_owned(), "/front/bin:/usr/bin:/extra/bin".to_owned()),
            ]
        );
        assert!(removed.is_empty());
    }

    #[test]
    fn env_mutator_remove_retires_the_variable_and_a_later_set_restores_it() {
        let mutators = vec![
            super::PtyEnvMutator {
                variable: "TOKEN".to_owned(),
                value: String::new(),
                kind: 4,
            },
            super::PtyEnvMutator {
                variable: "PATH".to_owned(),
                value: ":/late".to_owned(),
                kind: 2,
            },
        ];
        let (resolved, removed) = super::resolve_env_mutators(&mutators, |name| {
            if name == "PATH" {
                Some("/usr/bin".to_owned())
            } else {
                None
            }
        });
        // The removed variable answers nothing (its inherited value never reaches the
        // shell), and an append after the removal appends onto empty, not onto the
        // inherited value.
        assert_eq!(resolved, vec![("PATH".to_owned(), "/usr/bin:/late".to_owned())]);
        assert_eq!(removed, vec!["TOKEN".to_owned()]);
        // A Replace after the removal sets the variable again; it is no longer removed.
        let restore = vec![
            super::PtyEnvMutator {
                variable: "TOKEN".to_owned(),
                value: String::new(),
                kind: 4,
            },
            super::PtyEnvMutator {
                variable: "TOKEN".to_owned(),
                value: "fresh".to_owned(),
                kind: 1,
            },
        ];
        let (resolved, removed) = super::resolve_env_mutators(&restore, |_| Some("stale".to_owned()));
        assert_eq!(resolved, vec![("TOKEN".to_owned(), "fresh".to_owned())]);
        assert!(removed.is_empty());
    }

    #[test]
    fn shell_path_wins_over_the_setting_and_shell_args_replace_the_defaults() {
        // An explicit shellPath spawns THAT executable, labeled by its file stem, bare
        // unless the caller names arguments.
        let (command, name) =
            super::build_shell_command(Some("gitBash"), Some("/usr/bin/fish"), None).unwrap();
        assert_eq!(name, "fish");
        assert_eq!(command.get_argv(), &[std::ffi::OsString::from("/usr/bin/fish")]);
        assert_eq!(command.get_env("TERM"), Some(std::ffi::OsStr::new("xterm-256color")));
        let (command, name) = super::build_shell_command(
            Some("gitBash"),
            Some("/usr/bin/fish"),
            Some(&["--login".to_owned(), "-i".to_owned()]),
        )
        .unwrap();
        assert_eq!(name, "fish");
        assert_eq!(
            command.get_argv(),
            &[
                std::ffi::OsString::from("/usr/bin/fish"),
                std::ffi::OsString::from("--login"),
                std::ffi::OsString::from("-i"),
            ]
        );
        // With the setting's shell, the caller's arguments replace the per-shell
        // defaults rather than appending to them. argv[0] is the program itself —
        // the machine's located bash — and no --login / -i stands behind it.
        if cfg!(windows) {
            let (command, name) =
                super::build_shell_command(Some("gitBash"), None, Some(&["-x".to_owned()])).unwrap();
            let argv = command.get_argv();
            assert_eq!(argv.len(), 2, "defaults replaced: {argv:?}");
            assert_eq!(argv[1], std::ffi::OsString::from("-x"), "defaults replaced: {argv:?}");
            assert!(name == "git-bash" || name == "ggs-bash", "the setting's bash spawns: {name}");
        }
    }

    #[test]
    fn windows_powershell_resolves_system32_even_with_empty_path() {
        let root = std::path::Path::new("/fake-win");
        let expected = root
            .join("System32")
            .join("WindowsPowerShell")
            .join("v1.0")
            .join("powershell.exe");
        let spec = super::resolve_windows_powershell_with(
            "/fake-win",
            None,
            &[],
            None,
            &[],
            |p| p == expected,
        );
        assert_eq!(spec.program, expected.to_string_lossy());
        assert_eq!(spec.default_args, vec!["-NoLogo"]);
        assert_eq!(spec.name, "powershell");
    }

    #[test]
    fn windows_powershell_expands_unexpanded_systemroot_in_path() {
        let expected = std::path::Path::new("/fake-win/custom/ps").join("powershell.exe");
        let path_dirs = vec!["%SystemRoot%/custom/ps".to_owned()];
        let spec = super::resolve_windows_powershell_with(
            "/fake-win",
            None,
            &[],
            None,
            &path_dirs,
            |p| p == expected,
        );
        assert_eq!(spec.program, expected.to_string_lossy());
        assert_eq!(spec.default_args, vec!["-NoLogo"]);
        assert_eq!(spec.name, "powershell");
    }

    #[test]
    fn windows_powershell_falls_back_to_pwsh_then_cmd() {
        let pwsh = std::path::Path::new("/pf")
            .join("PowerShell")
            .join("7")
            .join("pwsh.exe");
        let cmd = std::path::Path::new("/fake-win")
            .join("System32")
            .join("cmd.exe");
        let cmd_str = cmd.to_string_lossy().into_owned();
        let spec = super::resolve_windows_powershell_with(
            "/fake-win",
            Some(&cmd_str),
            &["/pf".to_owned()],
            None,
            &[],
            |p| p == pwsh,
        );
        assert_eq!(spec.program, pwsh.to_string_lossy());
        assert_eq!(spec.default_args, vec!["-NoLogo"]);
        assert_eq!(spec.name, "powershell");

        // Neither powershell.exe nor pwsh.exe exists -> falls back to cmd.exe with no -NoLogo.
        let spec = super::resolve_windows_powershell_with(
            "/fake-win",
            Some(&cmd_str),
            &["/pf".to_owned()],
            None,
            &[],
            |p| p == cmd,
        );
        assert_eq!(spec.program, cmd_str);
        assert!(spec.default_args.is_empty());
        assert_eq!(spec.name, "cmd");
    }
}
