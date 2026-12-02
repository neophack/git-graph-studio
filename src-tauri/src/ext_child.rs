//! The frame host's child processes — the command adapters (module 12). The engine
//! (the registry, the spawn, the stream pumps) lives in `ggs_ext::child`; this half
//! wraps the app's IPC channel into the engine's event sink and keeps the six
//! `#[tauri::command]`s the frame's `nodeShims.ts` speaks to.

use std::path::Path;

use serde_json::Value;
use tauri::ipc::Channel;

use ggs_ext::child::{self, ChildSpawnSpec};

fn prepare_sandboxed_binary_for_local(spec: &ChildSpawnSpec, ggs_home: &Path) -> ChildSpawnSpec {
    let cfg = ggs_sandbox::read_sandbox_plugin_config(ggs_home);
    let mut roots = crate::cmd_sandbox::current_workspace_roots();
    if let Some(cwd) = spec.cwd.as_deref().filter(|c| !c.trim().is_empty()) {
        if !roots.iter().any(|r| r == cwd) {
            roots.push(cwd.to_owned());
        }
    }
    if !cfg.is_sandbox_active_for_roots(&roots) {
        return spec.clone();
    }
    let Some(plugin_bin) = ggs_sandbox::find_installed_sandbox_plugin_bin(ggs_home) else {
        return spec.clone();
    };
    if !ggs_sandbox::sandbox_plugin_available(&plugin_bin) {
        return spec.clone();
    }
    let extra_rw: Vec<std::path::PathBuf> = spec
        .cwd
        .as_deref()
        .filter(|c| !c.is_empty())
        .map(|c| vec![std::path::PathBuf::from(c)])
        .unwrap_or_default();
    let (ro_paths, rw_paths) =
        crate::cmd_sandbox::collect_sandbox_roots(ggs_home, &cfg, &[], &extra_rw);
    let (wrapped_file, wrapped_args) = ggs_sandbox::wrap_with_sandbox_plugin(
        &plugin_bin,
        &cfg.local_mode,
        &ro_paths,
        &rw_paths,
        cfg.effective_network_mode(),
        &spec.file,
        &spec.args,
    );
    let mut env = spec.env.clone();
    let extra_path_dirs = ggs_sandbox::collect_sandbox_path_dirs(&cfg);
    if !extra_path_dirs.is_empty() {
        let base_path = env
            .as_ref()
            .and_then(|map| map.get("PATH").or_else(|| map.get("Path")))
            .map(std::ffi::OsString::from)
            .or_else(|| std::env::var_os("PATH"));
        if let Some(merged) = ggs_sandbox::merge_path_env(base_path.as_deref(), &extra_path_dirs) {
            let map = env.get_or_insert_with(Default::default);
            map.insert("PATH".to_owned(), merged.to_string_lossy().into_owned());
        }
    }
    ChildSpawnSpec {
        file: wrapped_file,
        args: wrapped_args,
        cwd: spec.cwd.clone(),
        env,
        shell: false,
    }
}

/// Spawn one child and start its event streams. Answers `{ handle, pid }`; the streams
/// and the exit arrive on the channel.
///
/// When `ggs.sandbox` is installed and enabled, non-exempt extension child processes are
/// confined according to the configured sandbox mode, path allowlists, and network mode.
#[tauri::command]
pub fn ext_child_spawn(
    webview: tauri::Webview,
    request: tauri::ipc::Request<'_>,
    ext_id: String,
    spec: ChildSpawnSpec,
    on_event: Channel<Value>,
) -> Result<Value, String> {
    let ggs_home = ggs_base::paths::ggs_home();
    let display_program = spec.file.clone();
    // Never allow a remote caller to bypass OS sandboxing by spoofing an exempt ext_id.
    let exempt = !crate::cmd_sandbox::is_remote_caller(&webview, &request)
        && crate::cmd_sandbox::is_sandbox_exempt_ext(&ext_id);
    let (effective_spec, sandboxed) = if exempt {
        (spec, false)
    } else {
        let wrapped = prepare_sandboxed_binary_for_local(&spec, &ggs_home);
        let is_wrapped = wrapped.file != spec.file;
        (wrapped, is_wrapped)
    };
    child::spawn_child_tracked(
        &effective_spec,
        &ext_id,
        &display_program,
        sandboxed,
        Box::new(move |event| {
            let _ = on_event.send(event);
        }),
        None,
        None,
    )
}

/// Write raw bytes to a child's stdin (the frame sends them base64-encoded).
#[tauri::command]
pub fn ext_child_write(handle: u64, data: String) -> Result<(), String> {
    child::child_write(handle, &data)
}

/// Close a child's stdin (Node's `stdin.end()`).
#[tauri::command]
pub fn ext_child_end_stdin(handle: u64) -> Result<(), String> {
    child::child_end_stdin(handle)
}

/// Kill a child (`child.kill()`); the exit event arrives through the stream as usual.
#[tauri::command]
pub fn ext_child_kill(handle: u64) -> Result<(), String> {
    child::child_kill(handle)
}

/// The Node runtime a frame's `child_process.fork` may run a package's own server with
/// (`node <server> --stdio`): the ungated lookup — forking an extension's language server
/// is the package's own runtime story, not the app's backend-host gate, and `None` is the
/// honest answer the frame turns into Node's fork `'error'` event.
#[tauri::command]
pub fn ext_node_runtime_path() -> Result<Option<String>, String> {
    Ok(ggs_ext::process::find_node_runtime().map(|path| path.to_string_lossy().into_owned()))
}

/// Kill every child an extension owns — what an extension reload/uninstall calls so a
/// frame's tools do not outlive it.
#[tauri::command]
pub fn ext_child_stop_for(ext_id: String) -> Result<(), String> {
    child::stop_for(&ext_id)
}
