//! The process extension host's app half (module 12): the `#[tauri::command]` adapters
//! and the composition glue. The engine — spawning, the `ggs-ext/1` handshake, the
//! reader threads, crash isolation, the remembered status — lives in
//! `ggs_ext::process` (`ExtHost`); this module owns the app's one instance, installs
//! the engine's `HostHooks` off the `AppHandle` (the event emitter, the packaged node
//! host resources, the Remote Access frontend policy), and answers the nine commands.
//!
//! The app-side singleton (`host()`) is the composition root's choice, not the crate's:
//! several call sites reach the backends with no `AppHandle` to fetch Tauri-managed
//! state through (the folder-open paths, the provider bridge's restarts, the tests),
//! and `manage()` holds a clone of the same instance so the two always agree on what
//! is running.

use serde_json::{json, Value};
use tauri::Manager;

use ggs_ext::process::{self, ExtHost, HostHooks, ProcessInfo, HOST_STATE_EVENT};
use ggs_ext::routing as ext_routing;

use crate::cmd_ext;

/// The app's one `ExtHost` — see the module doc. Created once per process (every GGS
/// window spawns its own backends; a second window is a second process).
pub fn host() -> &'static ExtHost {
    static STATE: std::sync::OnceLock<ExtHost> = std::sync::OnceLock::new();
    STATE.get_or_init(ExtHost::default)
}

/// The Remote Access policy for which frontend answers a host request, registered by
/// the composition root (`lib.rs`) before any backend can start. Read when the hooks
/// are installed (the first attach), so the policy may be set before or after the
/// instance exists — only before the first attach matters.
static HOST_REQUEST_FRONTEND: std::sync::OnceLock<fn(&tauri::AppHandle, Option<String>) -> String> =
    std::sync::OnceLock::new();

pub fn set_host_request_frontend(resolve: fn(&tauri::AppHandle, Option<String>) -> String) {
    let _ = HOST_REQUEST_FRONTEND.set(resolve);
}

/// The frontend a call came from: the calling webview, and — for the Relay — the session
/// its `x-ggs-frontend` header names (see `ggs_ext::routing::frontend_of`).
fn caller(webview: &tauri::Webview, request: &tauri::ipc::Request<'_>) -> String {
    let header = request
        .headers()
        .get("x-ggs-frontend")
        .and_then(|value| value.to_str().ok());
    ext_routing::frontend_of(webview.label(), header)
}

/// Install the engine's hooks off `app`, once (idempotent in the engine): the emitter
/// every settle and host request crosses on, the packaged node-host resources, and the
/// frontend policy the composition root registered.
pub fn attach_app(app: &tauri::AppHandle) {
    use tauri::Manager;
    let emitter = app.clone();
    let policy_app = app.clone();
    // The policy is read through the captured handle at every request: the composition
    // root registers it before any backend can start, and unset the claim-or-main
    // shape stands.
    let frontend_of = move |claimed: Option<String>| -> String {
        match HOST_REQUEST_FRONTEND.get() {
            Some(resolve) => resolve(&policy_app, claimed),
            None => claimed.unwrap_or_else(|| "main".into()),
        }
    };
    let node_host_resources = app.path().resource_dir().ok().map(|resource_dir| {
        (
            resource_dir.join("vscode-shim.cjs"),
            resource_dir.join("node-host.cjs"),
        )
    });
    host().attach_hooks(HostHooks {
        emit: Box::new(move |event, payload| {
            use tauri::Emitter;
            let ok = emitter.emit(event, payload).is_ok();
            if event == ggs_ext::process::BACKEND_STATE_EVENT {
                let app_for_sandbox = emitter.clone();
                tauri::async_runtime::spawn_blocking(move || {
                    crate::cmd_sandbox::emit_sandbox_status(&app_for_sandbox);
                });
            }
            ok
        }),
        node_host_resources,
        frontend_of: Some(Box::new(frontend_of)),
    });
    // Speculatively preload installed Node extensions in the background once per app
    // launch so V8 module parsing & evaluation overlap with workbench UI boot.
    static PREWARMED: std::sync::Once = std::sync::Once::new();
    let app_for_prewarm = app.clone();
    PREWARMED.call_once(|| {
        if let Ok(dir) = cmd_ext::extensions_dir(&app_for_prewarm) {
            host().prewarm_installed_nodes(&dir);
        }
        host().prewarm_standby(2);
    });
}

// ---------------------------------------------------------------------------
// The Tauri commands (thin: resolve the extensions directory, delegate to the engine)
// ---------------------------------------------------------------------------

#[tauri::command]
pub async fn ext_process_start(
    app: tauri::AppHandle,
    state: tauri::State<'_, ExtHost>,
    ext_id: String,
) -> Result<ProcessInfo, String> {
    attach_app(&app);
    let dir = cmd_ext::extensions_dir(&app)?;
    let state = state.inner().clone();
    // The handshake waits for the backend's activation — that wait must stay off the main
    // thread, or every other command and event delivery queues behind it until the
    // handshake's own timeout fires.
    tauri::async_runtime::spawn_blocking(move || state.start(&dir, &ext_id))
        .await
        .map_err(|e| format!("start task: {e}"))?
}

#[tauri::command]
pub async fn ext_process_run(
    app: tauri::AppHandle,
    webview: tauri::Webview,
    request: tauri::ipc::Request<'_>,
    state: tauri::State<'_, ExtHost>,
    ext_id: String,
    command: String,
    args: Option<Value>,
) -> Result<Value, String> {
    let args = args.unwrap_or_else(|| json!([]));
    attach_app(&app);
    let dir = cmd_ext::extensions_dir(&app)?;
    let state = state.inner().clone();
    // The caller claims the requests its command makes (a quick pick it opens opens in it).
    let frontend = caller(&webview, &request);
    tauri::async_runtime::spawn_blocking(move || {
        let _call = ext_routing::call_begin(&ext_id, &frontend);
        state.run(&dir, &ext_id, &command, args)
    })
    .await
    .map_err(|e| format!("run task: {e}"))?
}

/// The workbench's answer to a real-Node host's `ggs.hostRequest` (`ext-host-request`
/// event): the result crosses back over the backend's stdin as the protocol response.
#[tauri::command]
pub fn ext_process_host_respond(
    state: tauri::State<'_, ExtHost>,
    ext_id: String,
    id: u64,
    ok: bool,
    result: Value,
) -> Result<(), String> {
    state.host_respond(&ext_id, id, ok, result)
}

/// The workbench's call into a real-Node host beyond `runCommand` (the frame vocabulary:
/// `docProvider.provide`, the tree plumbing, `deactivate`). The params carry the frame
/// call's `args` array; the host normalizes.
#[tauri::command]
pub async fn ext_process_invoke(
    app: tauri::AppHandle,
    webview: tauri::Webview,
    request: tauri::ipc::Request<'_>,
    state: tauri::State<'_, ExtHost>,
    ext_id: String,
    method: String,
    args: Option<Value>,
) -> Result<Value, String> {
    let args = args.unwrap_or_else(|| json!([]));
    attach_app(&app);
    let dir = cmd_ext::extensions_dir(&app)?;
    let state = state.inner().clone();
    // The caller claims the requests the call makes (webviews excepted: see routing).
    let frontend = caller(&webview, &request);
    tauri::async_runtime::spawn_blocking(move || {
        let _call = ext_routing::call_begin(&ext_id, &frontend);
        state.call(&dir, &ext_id, &method, json!({ "args": args }))
    })
    .await
    .map_err(|e| format!("invoke task: {e}"))?
}

/// The registrations `ext_id`'s running backend made (the routing journal, as
/// `{method, args}` in order): a frontend that attaches after the activation — a remote
/// page — replays them to show the commands, context keys and views the activation set.
#[tauri::command]
pub fn ext_process_registrations(ext_id: String) -> Vec<Value> {
    ext_routing::journal(&ext_id)
}

/// A remote frontend mounted (or unmounted) its own live page of a webview stream — its
/// own instance of a per-frontend webview (Git Graph, `ext_routing::per_frontend_webviews`):
/// the backend's webview traffic mirrors to exactly the frontends hosting one, addressed,
/// so each page is fed its own pushes while a copy's watchers carry nothing. The Relay's
/// session header names the frontend; the desktop never registers (it serves the request
/// itself), and a session that ends is swept by `remote_host_frontend_gone`.
///
/// A registration answers the panel's banked html (the latest `webview.setHtml` the backend
/// delivered while it lives): the registration is a full wire round trip that can only
/// start AFTER the create mirror opened the page, so the backend's own html may already
/// have been banked in the gap — addressed to a hosting table this registration had not
/// reached yet, mirrored nowhere. The answer lets the registering frontend paint the page
/// that mounted empty (2026-10-18: the phone's Git Graph occasionally opened blank).
#[tauri::command]
pub fn ext_webview_hosted(
    webview: tauri::Webview,
    request: tauri::ipc::Request<'_>,
    ext_id: String,
    stream: String,
    hosted: bool,
) -> Result<Option<String>, String> {
    let frontend = caller(&webview, &request);
    if !ext_routing::is_session(&frontend) {
        return Ok(None); // only a remote session hosts a page beside the desktop's own
    }
    Ok(ext_routing::webview_hosted(
        &ext_id, &frontend, &stream, hosted,
    ))
}

/// Stage a composed webview on the desktop's loopback origin. A nested agent page's
/// frame-ancestors check needs this outer URL; a remote browser cannot reach the PC's
/// loopback and keeps the frontend's srcdoc path instead.
#[tauri::command]
pub fn ext_webview_document(
    webview: tauri::Webview,
    request: tauri::ipc::Request<'_>,
    owner: String,
    html: String,
) -> Result<String, String> {
    let frontend = caller(&webview, &request);
    if ext_routing::is_session(&frontend) {
        return Err("a remote session cannot stage a loopback webview document".to_owned());
    }
    let app = webview.app_handle();
    let mut roots = app
        .state::<ggs_base::workspace::WorkspaceRoots>()
        .list();
    if let Some(single) = app.state::<crate::state::LaunchState>().single_file() {
        if let Some(parent) = std::path::Path::new(&single).parent() {
            roots.push(parent.to_string_lossy().into_owned());
        }
    }
    ggs_ext::webview_document_with_workspace_assets(
        &owner,
        html,
        cmd_ext::extensions_dir(app)?,
        roots,
    )
}

/// Push one host event into a backend (`ggs.hostEvent`): the same event objects a frame
/// gets as `__studioExtEvent` pushes — theme changes, configuration, webview messages,
/// watcher batches.
#[tauri::command]
pub fn ext_process_push_event(
    app: tauri::AppHandle,
    webview: tauri::Webview,
    request: tauri::ipc::Request<'_>,
    state: tauri::State<'_, ExtHost>,
    ext_id: String,
    event: Value,
) -> Result<(), String> {
    let frontend = caller(&webview, &request);
    // The desktop window's user closed a panel's tab: the pages showing its copy drop it.
    if let Some(panel_id) = ext_routing::panel_closed(&ext_id, &event) {
        use tauri::Emitter;
        let _ = app.emit(
            HOST_STATE_EVENT,
            json!({
                "extId": ext_id,
                "method": "webview.dispose",
                "args": [panel_id],
                "caller": Value::Null,
                "served": frontend,
            }),
        );
    }
    // A page message is the one trace of whose click the engine works on: the push is
    // fire-and-forget (no call stays in flight), and the engine's follow-up — a file
    // click's `vscode.diff`, the input box a Create-Branch tap opens — is a separate host
    // request that would otherwise answer the default policy and open on the PC while the
    // phone's page waits (2026-10-18: the phone's Git Graph file click opened nothing on
    // the phone). The stamp decays in seconds (ext_routing), so background work stays
    // unattributed.
    if event
        .get("event")
        .and_then(Value::as_str)
        .is_some_and(|kind| kind == "webviewMessage" || kind == "webviewViewMessage")
    {
        ext_routing::note_webview_message(&ext_id, &frontend);
    }
    state.push_event(&ext_id, event)
}

/// The real Node runtime this app would serve `node` backends with, when one exists AND
/// `GGS_REAL_NODE` opts the real-Node host in (`None` otherwise: the bundled pretend
/// runtime serves them all, the default since 2026-09-25). The workbench decides from
/// this whether main-only packages run as real-Node hosts or as sandboxed frames; a
/// manifest-declared `node` backend hosts on ggs-node either way.
#[tauri::command]
pub fn ext_node_runtime() -> Result<Option<String>, String> {
    if !ggs_ext::real_node_allowed() {
        return Ok(None);
    }
    Ok(process::find_node_runtime().and_then(|path| path.into_os_string().into_string().ok()))
}

#[tauri::command]
pub async fn ext_process_stop(
    app: tauri::AppHandle,
    state: tauri::State<'_, ExtHost>,
    ext_id: String,
) -> Result<(), String> {
    let host = state.inner().clone();
    let res = tauri::async_runtime::spawn_blocking(move || host.stop(&ext_id))
        .await
        .map_err(|e| format!("ext_process_stop task failed: {e}"))?;
    crate::cmd_sandbox::emit_sandbox_status(&app);
    res
}

#[tauri::command]
pub fn ext_process_status(state: tauri::State<'_, ExtHost>) -> Result<Vec<ProcessInfo>, String> {
    Ok(state.status())
}
