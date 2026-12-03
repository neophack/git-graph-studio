//! Sandbox management commands: plugin install status, accessible folder allowlists
//! (current workspace, command/PATH directories, extra folders), granular network mode
//! (`all` / `external` / `internal` / `none`), Global Sandbox settings, live sandboxed
//! process listing, and automatic OS sandbox wrapping for all non-exempt extensions.
//!
//! All sandbox management commands are strictly local-only: remote sessions arriving via
//! the `remote-relay` webview or carrying a remote frontend header are always refused.

use std::path::{Path, PathBuf};

use serde::Serialize;
use tauri::{Emitter, Manager};

use ggs_ext::child::{child_kill, list_children, ChildProcessInfo};
use ggs_sandbox::{
    expand_path_dir_ro_roots, find_installed_sandbox_plugin_bin, installed_sandbox_plugin_id,
    is_sandbox_plugin_installed, read_sandbox_plugin_config, resolve_sandbox_command,
    sandbox_backend_name, sandbox_plugin_available, system_path_dirs, wrap_with_sandbox_plugin,
    write_sandbox_plugin_config, SandboxPluginConfig,
};
pub use ggs_sandbox::{
    current_workspace_roots, set_current_single_file, set_current_workspace_roots,
};

pub const SANDBOX_STATUS_EVENT: &str = "studio://sandbox-status";

/// Synthetic handle base for `ExtHost` processes (e.g. `Anthropic.claude-code` running on
/// `ggs-node`) so the Sandbox sidebar can list and stop them alongside frame child processes.
const EXT_HOST_HANDLE_BASE: u64 = 1_000_000_000;

/// Whether an IPC call originated from a remote session or the Relay webview.
pub(crate) fn is_remote_caller(
    webview: &tauri::Webview,
    request: &tauri::ipc::Request<'_>,
) -> bool {
    let header = request
        .headers()
        .get("x-ggs-frontend")
        .and_then(|value| value.to_str().ok());
    let frontend = ggs_ext::routing::frontend_of(webview.label(), header);
    webview.label() == crate::remote_host::RELAY_LABEL || ggs_ext::routing::is_session(&frontend)
}

/// Reject any sandbox management call originating from a remote session or the Relay webview.
fn ensure_local_caller(
    webview: &tauri::Webview,
    request: &tauri::ipc::Request<'_>,
) -> Result<(), String> {
    if is_remote_caller(webview, request) {
        return Err("SANDBOX_REMOTE_FORBIDDEN: 沙盒设置不允许远程访问".to_owned());
    }
    Ok(())
}

/// Ensure `current_workspace_roots()` stays synced with Tauri's `WorkspaceRoots` state
/// (covers CLI launches or webview reloads before `open_folder` runs).
fn sync_workspace_roots_from_app(app: &tauri::AppHandle) {
    if let Some(roots) = app.try_state::<ggs_base::workspace::WorkspaceRoots>() {
        let open = roots.list();
        if !open.is_empty() && current_workspace_roots().is_empty() {
            set_current_workspace_roots(&open);
        }
    }
}

/// Extensions exempt from OS sandboxing: the GGS sandbox helper extension, the GGS
/// remote-access extension, and Git Graph RS (which runs local Git operations directly).
/// Every other extension automatically runs inside GGS Sandbox when the sandbox plugin is
/// installed and enabled.
pub fn is_sandbox_exempt_ext(ext_id: &str) -> bool {
    fn strip_ver(s: &str) -> &str {
        s.rsplit_once('-')
            .filter(|(_, tail)| tail.chars().next().is_some_and(|c| c.is_ascii_digit()))
            .map_or(s, |(head, _)| head)
    }
    let lower = ext_id.to_ascii_lowercase();
    let canonical = strip_ver(&lower);
    if canonical == "neophack.git-graph-rs"
        || canonical == "git-graph-rs"
        || canonical.ends_with(".git-graph-rs")
    {
        return true;
    }
    let Some(rest) = lower.strip_prefix("ggs.") else {
        return false;
    };
    let base = strip_ver(rest);
    base == "sandbox" || base.ends_with("-sandbox") || base.ends_with("-remote")
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedSandboxCommand {
    pub entry: String,
    pub executable: Option<String>,
    pub granted_dirs: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SandboxStatusSnapshot {
    pub installed: bool,
    pub plugin_id: Option<String>,
    pub binary_path: Option<String>,
    pub backend: String,
    pub workspace_paths: Vec<String>,
    pub system_path_dirs: Vec<String>,
    pub resolved_commands: Vec<ResolvedSandboxCommand>,
    pub config: SandboxPluginConfig,
    pub processes: Vec<ChildProcessInfo>,
}

fn push_unique_path(list: &mut Vec<PathBuf>, path: PathBuf) {
    if !path.as_os_str().is_empty() && !list.iter().any(|existing| existing == &path) {
        list.push(path);
    }
}

fn push_unique_existing(list: &mut Vec<PathBuf>, path: PathBuf) {
    if path.exists() {
        push_unique_path(list, path.clone());
        if let Ok(canon) = std::fs::canonicalize(&path) {
            push_unique_path(list, canon);
        }
    }
}

/// Build the complete `(ro_paths, rw_paths)` allowlists for running a non-exempt
/// extension or child process inside GGS Sandbox, combining:
/// 1. Current workspace directories (RW)
/// 2. Configured command directories & PATH directories (RO)
/// 3. User-added extra RW / RO directories
pub fn collect_sandbox_roots(
    ggs_home: &Path,
    cfg: &SandboxPluginConfig,
    extra_ro: &[PathBuf],
    extra_rw: &[PathBuf],
) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let mut ro_paths: Vec<PathBuf> = Vec::new();
    let mut rw_paths: Vec<PathBuf> = Vec::new();

    // Read-only: installed extensions, app binaries/resources, Git config.
    push_unique_existing(&mut ro_paths, ggs_home.join("extensions"));
    if let Ok(exe) = std::env::current_exe() {
        if let Some(exe_dir) = exe.parent() {
            push_unique_existing(&mut ro_paths, exe_dir.to_path_buf());
            if let Some(contents) = exe_dir.parent() {
                push_unique_existing(&mut ro_paths, contents.join("Resources"));
            }
        }
    }
    if let Some(home) = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
    {
        push_unique_existing(&mut ro_paths, home.join(".gitconfig"));
        push_unique_existing(&mut ro_paths, home.join(".config").join("git"));
        // Extension-owned state/auth directories (Kimi Code, Google Antigravity): always
        // include them in the sandbox allowlist (even before first-run creation) so
        // sandboxed extensions never fail with EACCES on initial bootstrap.
        for state_dir in [home.join(".kimi-code"), home.join(".kimi"), home.join(".gemini")] {
            push_unique_path(&mut rw_paths, state_dir.clone());
            if let Ok(canon) = std::fs::canonicalize(&state_dir) {
                push_unique_path(&mut rw_paths, canon);
            }
        }
    }
    for p in extra_ro {
        push_unique_existing(&mut ro_paths, p.clone());
    }
    // User-added extra read-only folders.
    for p in &cfg.readable_paths {
        push_unique_existing(&mut ro_paths, PathBuf::from(p));
    }
    // User-added PATH directories (read-only + companion toolchain dirs such as Homebrew Cellar).
    for p in &cfg.path_dirs {
        for dir in expand_path_dir_ro_roots(Path::new(p)) {
            push_unique_existing(&mut ro_paths, dir);
        }
    }
    // User-added system commands (non-path names like `git`, `python3`, `cargo` or exe paths).
    for cmd in &cfg.allowed_commands {
        let (_, dirs) = resolve_sandbox_command(cmd);
        for dir in dirs {
            push_unique_existing(&mut ro_paths, dir);
        }
    }

    // Read-write: GGS extension state dirs, temp dirs, current workspace, and user-added RW folders.
    for sub in [
        "claude",
        "claude-accounts",
        "shell",
        "logs",
        "cache",
        "extension-data",
    ] {
        let dir = ggs_home.join(sub);
        let _ = std::fs::create_dir_all(&dir);
        push_unique_path(&mut rw_paths, dir);
    }
    push_unique_existing(&mut rw_paths, std::env::temp_dir());
    #[cfg(unix)]
    {
        push_unique_existing(&mut rw_paths, PathBuf::from("/tmp"));
    }
    for p in current_workspace_roots() {
        if cfg.is_folder_sandboxed(&p) {
            push_unique_existing(&mut rw_paths, PathBuf::from(p));
        }
    }
    for p in &cfg.sandboxed_folders {
        push_unique_existing(&mut rw_paths, PathBuf::from(p));
    }
    for p in &cfg.allowed_paths {
        push_unique_existing(&mut rw_paths, PathBuf::from(p));
    }
    for p in extra_rw {
        push_unique_existing(&mut rw_paths, p.clone());
    }

    (ro_paths, rw_paths)
}

fn collect_all_processes() -> Vec<ChildProcessInfo> {
    let mut processes: Vec<ChildProcessInfo> = list_children()
        .into_iter()
        .filter(|p| !is_sandbox_exempt_ext(&p.ext_id))
        .collect();
    let active_cwd = current_workspace_roots().into_iter().next();
    for info in crate::ext_process::host().status() {
        if info.pid == 0 || is_sandbox_exempt_ext(&info.extension_id) {
            continue;
        }
        let program = if info.program.is_empty() {
            info.extension_id.clone()
        } else {
            info.program.clone()
        };
        processes.push(ChildProcessInfo {
            handle: EXT_HOST_HANDLE_BASE + u64::from(info.pid),
            pid: info.pid,
            ext_id: info.extension_id,
            program,
            cwd: active_cwd.clone(),
            sandboxed: info.sandboxed,
            started_at: 0,
        });
    }
    processes
}

fn resolve_configured_commands(commands: &[String]) -> Vec<ResolvedSandboxCommand> {
    commands
        .iter()
        .map(|entry| {
            let (exe, dirs) = resolve_sandbox_command(entry);
            ResolvedSandboxCommand {
                entry: entry.clone(),
                executable: exe.map(|p| p.to_string_lossy().into_owned()),
                granted_dirs: dirs
                    .into_iter()
                    .map(|p| p.to_string_lossy().into_owned())
                    .collect(),
            }
        })
        .collect()
}

fn build_snapshot() -> SandboxStatusSnapshot {
    let ggs_home = ggs_base::paths::ggs_home();
    let plugin_id = installed_sandbox_plugin_id(&ggs_home);
    let installed = plugin_id.is_some();
    let binary_path = find_installed_sandbox_plugin_bin(&ggs_home)
        .map(|p| p.to_string_lossy().into_owned());
    let config = read_sandbox_plugin_config(&ggs_home);
    let workspace_paths = current_workspace_roots();
    let resolved_commands = resolve_configured_commands(&config.allowed_commands);
    SandboxStatusSnapshot {
        installed,
        plugin_id,
        binary_path,
        backend: sandbox_backend_name().to_owned(),
        workspace_paths,
        system_path_dirs: system_path_dirs(),
        resolved_commands,
        config,
        processes: collect_all_processes(),
    }
}

/// Emit `studio://sandbox-status` strictly to the local `main` desktop window so sandbox
/// state never leaks to `remote-relay`.
pub fn emit_sandbox_status(app: &tauri::AppHandle) {
    sync_workspace_roots_from_app(app);
    let snap = build_snapshot();
    let _ = app.emit_to("main", SANDBOX_STATUS_EVENT, &snap);
}

/// Monotonic generation counter so rapid consecutive sandbox config edits cancel stale
/// background restart threads instead of racing `stop()`/`start()` on the same backend.
static RESTART_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Extensions currently mid-restart (stopped by an earlier `restart_sandboxed_backends`
/// whose background `start()` has not yet settled). Including this set ensures a rapid
/// second config edit that cancels the first generation still restarts extensions that
/// were already stopped (`pid == 0`) instead of leaving them permanently dead.
static PENDING_RESTART_EXTS: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashSet<String>>,
> = std::sync::OnceLock::new();

fn pending_restart_exts() -> &'static std::sync::Mutex<std::collections::HashSet<String>> {
    PENDING_RESTART_EXTS.get_or_init(|| std::sync::Mutex::new(std::collections::HashSet::new()))
}

/// Restart all currently running non-exempt extension backends so they immediately pick
/// up updated OS sandbox allowlists (new workspace folder, command/PATH dirs, or
/// network/mode config changes).
pub fn restart_sandboxed_backends(app: &tauri::AppHandle) {
    let gen = RESTART_GEN.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
    let host = crate::ext_process::host();
    crate::ext_process::attach_app(app);
    let mut to_restart: std::collections::HashSet<String> = host
        .status()
        .into_iter()
        .filter(|info| info.pid != 0 && !is_sandbox_exempt_ext(&info.extension_id))
        .map(|info| info.extension_id)
        .collect();
    {
        let mut pending = pending_restart_exts()
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        to_restart.extend(pending.iter().cloned());
        pending.extend(to_restart.iter().cloned());
    }
    for ext_id in to_restart {
        let _ = crate::ext_child::ext_child_stop_for(ext_id.clone());
        let _ = host.stop(&ext_id);
        let Ok(dir) = crate::cmd_ext::extensions_dir(app) else {
            pending_restart_exts()
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .remove(&ext_id);
            continue;
        };
        let app_clone = app.clone();
        std::thread::spawn(move || {
            if RESTART_GEN.load(std::sync::atomic::Ordering::SeqCst) != gen {
                return;
            }
            if let Err(error) = host.start(&dir, &ext_id) {
                ggs_ext::log_extensions(&format!(
                    "sandbox restart: {ext_id} backend did not come back: {error}"
                ));
            }
            if RESTART_GEN.load(std::sync::atomic::Ordering::SeqCst) != gen {
                return;
            }
            pending_restart_exts()
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .remove(&ext_id);
            let _ = tauri::Emitter::emit(
                &app_clone,
                crate::cmd_providers::BACKEND_RESTARTED_EVENT,
                ext_id,
            );
            emit_sandbox_status(&app_clone);
        });
    }
}

/// Build the augmented `PATH` environment variable including all configured sandbox
/// `path_dirs` and `allowed_commands` directories.
pub fn sandbox_merged_path(base: Option<&std::ffi::OsStr>) -> Option<std::ffi::OsString> {
    let ggs_home = ggs_base::paths::ggs_home();
    let cfg = read_sandbox_plugin_config(&ggs_home);
    let extra_dirs = ggs_sandbox::collect_sandbox_path_dirs(&cfg);
    ggs_sandbox::merge_path_env(base, &extra_dirs)
}

/// Spawn wrapper registered on `ggs_ext::process::set_spawn_wrapper` in `lib.rs` so ALL
/// extension backends except exempt ones (`sandbox`, `remote`, `git-graph-rs`)
/// automatically execute inside GGS Sandbox (`hanafubuki-agent-sandbox`) when sandbox is
/// active for the current workspace (either Global Sandbox is ON, or the folder was
/// manually enabled in `sandboxed_folders`).
pub fn wrap_ext_backend(
    ext_id: &str,
    program: &Path,
    args: &[String],
) -> Option<(PathBuf, Vec<String>)> {
    if is_sandbox_exempt_ext(ext_id) {
        return None;
    }
    let ggs_home = ggs_base::paths::ggs_home();
    let cfg = read_sandbox_plugin_config(&ggs_home);
    let roots = current_workspace_roots();
    if !cfg.is_sandbox_active_for_roots(&roots) {
        return None;
    }
    let plugin_bin = find_installed_sandbox_plugin_bin(&ggs_home)?;
    if !sandbox_plugin_available(&plugin_bin) {
        return None;
    }

    let extra_ro: Vec<PathBuf> = program
        .parent()
        .filter(|p| p.is_dir())
        .map(|p| vec![p.to_path_buf()])
        .unwrap_or_default();
    let (ro_paths, rw_paths) = collect_sandbox_roots(&ggs_home, &cfg, &extra_ro, &[]);

    let (wrapped_prog, wrapped_args) = wrap_with_sandbox_plugin(
        &plugin_bin,
        cfg.local_mode.as_str(),
        &ro_paths,
        &rw_paths,
        cfg.effective_network_mode(),
        &program.to_string_lossy(),
        args,
    );
    Some((PathBuf::from(wrapped_prog), wrapped_args))
}

/// Wrap an integrated terminal shell command inside GGS Sandbox so the terminal can only
/// access sandboxed paths and follows the configured sandbox network mode
/// (`all` / `external` / `internal` / `none`).
pub fn wrap_terminal_command(
    program: &str,
    args: &[String],
    cwd: &str,
) -> Option<(String, Vec<String>)> {
    let ggs_home = ggs_base::paths::ggs_home();
    let cfg = read_sandbox_plugin_config(&ggs_home);
    let mut roots = current_workspace_roots();
    if !cwd.trim().is_empty() && !roots.iter().any(|r| r == cwd) {
        roots.push(cwd.to_owned());
    }
    if !cfg.is_sandbox_active_for_roots(&roots) {
        return None;
    }
    let plugin_bin = find_installed_sandbox_plugin_bin(&ggs_home)?;
    if !sandbox_plugin_available(&plugin_bin) {
        return None;
    }

    let (_, mut extra_ro) = resolve_sandbox_command(program);
    if let Some(parent) = Path::new(program).parent() {
        if parent.is_dir() && !extra_ro.iter().any(|d| d == parent) {
            extra_ro.push(parent.to_path_buf());
        }
    }
    let (ro_paths, rw_paths) = collect_sandbox_roots(&ggs_home, &cfg, &extra_ro, &[]);
    let (wrapped_prog, wrapped_args) = wrap_with_sandbox_plugin(
        &plugin_bin,
        cfg.local_mode.as_str(),
        &ro_paths,
        &rw_paths,
        cfg.effective_network_mode(),
        program,
        args,
    );
    Some((wrapped_prog, wrapped_args))
}

#[tauri::command]
pub fn sandbox_status(
    app: tauri::AppHandle,
    webview: tauri::Webview,
    request: tauri::ipc::Request<'_>,
) -> Result<SandboxStatusSnapshot, String> {
    ensure_local_caller(&webview, &request)?;
    sync_workspace_roots_from_app(&app);
    Ok(build_snapshot())
}

#[tauri::command]
pub fn sandbox_update_config(
    app: tauri::AppHandle,
    webview: tauri::Webview,
    request: tauri::ipc::Request<'_>,
    mut config: SandboxPluginConfig,
) -> Result<SandboxStatusSnapshot, String> {
    ensure_local_caller(&webview, &request)?;
    let ggs_home = ggs_base::paths::ggs_home();
    if (config.enabled || config.global_sandbox) && !is_sandbox_plugin_installed(&ggs_home) {
        return Err(
            "SANDBOX_PLUGIN_REQUIRED: 请先在扩展列表中安装 sandbox 插件后再开启沙盒功能"
                .to_owned(),
        );
    }
    let prev = read_sandbox_plugin_config(&ggs_home);
    config.allowed_paths = clean_paths(config.allowed_paths);
    config.readable_paths = clean_paths(config.readable_paths);
    config.sandboxed_folders = clean_paths(config.sandboxed_folders);
    config.allowed_commands = clean_paths(config.allowed_commands);
    config.path_dirs = clean_paths(config.path_dirs);
    config.normalize();
    let policy_changed = prev.enabled != config.enabled
        || prev.global_sandbox != config.global_sandbox
        || prev.local_mode != config.local_mode
        || prev.effective_network_mode() != config.effective_network_mode()
        || prev.allowed_paths != config.allowed_paths
        || prev.readable_paths != config.readable_paths
        || prev.sandboxed_folders != config.sandboxed_folders
        || prev.allowed_commands != config.allowed_commands
        || prev.path_dirs != config.path_dirs;
    write_sandbox_plugin_config(&ggs_home, &config)?;
    if policy_changed {
        restart_sandboxed_backends(&app);
    }
    let snap = build_snapshot();
    let _ = app.emit_to("main", SANDBOX_STATUS_EVENT, &snap);
    Ok(snap)
}

#[tauri::command]
pub fn sandbox_kill_process(
    app: tauri::AppHandle,
    webview: tauri::Webview,
    request: tauri::ipc::Request<'_>,
    handle: u64,
) -> Result<SandboxStatusSnapshot, String> {
    ensure_local_caller(&webview, &request)?;
    if handle >= EXT_HOST_HANDLE_BASE {
        let target_pid = (handle - EXT_HOST_HANDLE_BASE) as u32;
        if let Some(ext_id) = crate::ext_process::host()
            .status()
            .into_iter()
            .find(|p| p.pid == target_pid)
            .map(|p| p.extension_id)
        {
            crate::ext_process::host().stop(&ext_id)?;
        }
    } else {
        child_kill(handle)?;
    }
    let snap = build_snapshot();
    let _ = app.emit_to("main", SANDBOX_STATUS_EVENT, &snap);
    Ok(snap)
}

fn clean_paths(paths: Vec<String>) -> Vec<String> {
    let mut out = Vec::new();
    for raw in paths {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !out.iter().any(|existing: &String| existing == trimmed) {
            out.push(trimmed.to_owned());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sandbox_remote_and_git_graph_extensions_are_exempt() {
        assert!(is_sandbox_exempt_ext("ggs.sandbox"));
        assert!(is_sandbox_exempt_ext("ggs.sandbox-0.1.0"));
        assert!(is_sandbox_exempt_ext("ggs.legacy-sandbox"));
        assert!(is_sandbox_exempt_ext("ggs.access-remote"));
        assert!(is_sandbox_exempt_ext("ggs.access-remote-0.1.3"));
        assert!(is_sandbox_exempt_ext("neophack.git-graph-rs"));
        assert!(is_sandbox_exempt_ext("neophack.git-graph-rs-1.0.32"));
        assert!(is_sandbox_exempt_ext("git-graph-rs"));

        assert!(!is_sandbox_exempt_ext("Anthropic.claude-code"));
        assert!(!is_sandbox_exempt_ext("moonshot-ai.kimi-code"));
        assert!(!is_sandbox_exempt_ext("google.google-antigravity"));
    }

    #[test]
    fn collect_sandbox_roots_separates_workspace_commands_and_extra_dirs() {
        let tmp = tempfile::tempdir().unwrap();
        let ggs_home = tmp.path().join("ggs_home");
        let ws_dir = tmp.path().join("workspace");
        let extra_rw = tmp.path().join("extra_rw");
        let extra_ro = tmp.path().join("extra_ro");
        let path_dir = tmp.path().join("custom_bin");
        std::fs::create_dir_all(&ggs_home).unwrap();
        std::fs::create_dir_all(&ws_dir).unwrap();
        std::fs::create_dir_all(&extra_rw).unwrap();
        std::fs::create_dir_all(&extra_ro).unwrap();
        std::fs::create_dir_all(&path_dir).unwrap();

        set_current_workspace_roots(&[ws_dir.to_string_lossy().into_owned()]);
        let cfg = SandboxPluginConfig {
            allowed_paths: vec![extra_rw.to_string_lossy().into_owned()],
            readable_paths: vec![extra_ro.to_string_lossy().into_owned()],
            sandboxed_folders: vec![ws_dir.to_string_lossy().into_owned()],
            allowed_commands: vec![if cfg!(windows) { "cmd" } else { "sh" }.to_owned()],
            path_dirs: vec![path_dir.to_string_lossy().into_owned()],
            ..SandboxPluginConfig::default()
        };

        let (ro, rw) = collect_sandbox_roots(&ggs_home, &cfg, &[], &[]);
        assert!(rw.iter().any(|p| p == &ws_dir));
        assert!(rw.iter().any(|p| p == &extra_rw));
        assert!(ro.iter().any(|p| p == &extra_ro));
        assert!(ro.iter().any(|p| p == &path_dir));
        set_current_workspace_roots(&[]);
    }
}
