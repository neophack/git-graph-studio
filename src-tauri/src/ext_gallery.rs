//! The marketplace's command adapters (module 12): Open VSX featured ids, lookup,
//! search, asset fetch and download-and-install. The engine — the origin-confined
//! registry client, the Open VSX answer mapping, the `.vsix` download — lives in
//! `ggs_ext::gallery`; a marketplace package installs through `cmd_ext`'s ordinary
//! VSIX path.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use ggs_ext::ExtInfo;
use tauri::ipc::Channel;

use ggs_ext::gallery::{
    download_vsix, gallery_url, get, lookup, search, GalleryEntry, GalleryProgress, GallerySearch,
    ASSET_CAP, FEATURED,
};

/// The in-flight marketplace download's cancel flag: the install toast's Cancel sets it
/// through `ext_gallery_install_cancel`, the download loop reads it on every progress
/// report, and the next install resets it. The view refuses a second marketplace install
/// while one runs, so the flag can only ever name the download in flight.
#[derive(Clone, Default)]
pub struct GalleryInstallState {
    cancelled: Arc<AtomicBool>,
}

#[tauri::command]
pub fn ext_gallery_featured() -> Vec<String> {
    FEATURED.iter().map(|id| (*id).to_owned()).collect()
}

/// One exact id's entry for this machine's platform — a featured row's marketplace half,
/// and how a package's declared dependencies resolve (a search ranks, and can miss, the
/// exact id).
#[tauri::command]
pub async fn ext_gallery_lookup(
    gallery: Option<String>,
    id: String,
) -> Result<GalleryEntry, String> {
    let base = gallery_url(gallery)?;
    tauri::async_runtime::spawn_blocking(move || lookup(&base, &id))
        .await
        .map_err(|e| format!("the lookup was cancelled: {e}"))?
}

/// Search the marketplace for `query`.
#[tauri::command]
pub async fn ext_gallery_search(
    gallery: Option<String>,
    query: String,
) -> Result<GallerySearch, String> {
    let base = gallery_url(gallery)?;
    tauri::async_runtime::spawn_blocking(move || search(&base, &query))
        .await
        .map_err(|e| format!("the search was cancelled: {e}"))?
}

/// One marketplace asset (an extension's icon), base64-encoded — the same shape
/// `ext_read_file_base64` serves installed packages' icons in.
#[tauri::command]
pub async fn ext_gallery_asset(gallery: Option<String>, url: String) -> Result<String, String> {
    let base = gallery_url(gallery)?;
    tauri::async_runtime::spawn_blocking(move || {
        let bytes = get(&base, &url)?;
        if bytes.len() > ASSET_CAP {
            return Err("the marketplace asset is too large to inline".to_owned());
        }
        use base64::Engine;
        Ok(base64::engine::general_purpose::STANDARD.encode(&bytes))
    })
    .await
    .map_err(|e| format!("the fetch was cancelled: {e}"))?
}

/// Download and install a marketplace package: the `.vsix` the search offered, through
/// the ordinary install path (manifest validation, forward-only upgrade, the
/// unhostable-`.node` door) — and with the same backend stop-first an explicit VSIX
/// install performs, so an upgraded process package's old exe is never replaced while
/// it runs. The download streams [`GalleryProgress`] ticks over `on_progress`, and the
/// install toast's Cancel stops it mid-body through the shared flag.
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn ext_gallery_install(
    app: tauri::AppHandle,
    webview: tauri::Webview,
    request: tauri::ipc::Request<'_>,
    state: tauri::State<'_, ggs_ext::process::ExtHost>,
    cancel: tauri::State<'_, GalleryInstallState>,
    gallery: Option<String>,
    download_url: String,
    on_progress: Channel<GalleryProgress>,
) -> Result<ExtInfo, String> {
    if crate::cmd_sandbox::is_remote_caller(&webview, &request) {
        return Err("EXT_INSTALL_REMOTE_FORBIDDEN: 远程会话不允许安装新插件".to_owned());
    }
    let base = gallery_url(gallery)?;
    // A fresh install clears a stale cancel — a Cancel pressed on a finished download
    // must not kill the next one — then the flag rides into the blocking task.
    cancel.cancelled.store(false, Ordering::Relaxed);
    let cancelled = Arc::clone(&cancel.cancelled);
    // Download and read the manifest off the UI thread; the backend stop and the install
    // follow once the id is known (the two things that touch shared state).
    let downloaded =
        tauri::async_runtime::spawn_blocking(move || -> Result<(PathBuf, String), String> {
            let package = download_vsix(&base, &download_url, &mut |tick| {
                if cancelled.load(Ordering::Relaxed) {
                    return false;
                }
                on_progress.send(tick).is_ok()
            })?;
            package_with_id(package)
        })
        .await
        .map_err(|e| format!("the download was cancelled: {e}"))?;
    install_verified(app, state, downloaded).await
}

/// The downloaded temp copy as `(path, extension id)`: the manifest read off it names
/// the id; an unreadable package leaves no temp copy behind.
fn package_with_id(package: PathBuf) -> Result<(PathBuf, String), String> {
    let ext_id = ggs_ext::read_vsix_manifest(&package)
        .inspect_err(|_| {
            let _ = std::fs::remove_file(&package); // an unreadable package leaves no temp copy
        })?
        .extension_id();
    Ok((package, ext_id))
}

/// The old install's backend dies first — its exe lives inside the directory being
/// replaced — then the ordinary install path runs, and the temp copy never outlives it.
async fn install_verified(
    app: tauri::AppHandle,
    state: tauri::State<'_, ggs_ext::process::ExtHost>,
    downloaded: Result<(PathBuf, String), String>,
) -> Result<ExtInfo, String> {
    let (package, ext_id) = downloaded.map_err(|e| format!("the download was cancelled: {e}"))?;
    let _ = state.stop(&ext_id);
    let dir = crate::cmd_ext::extensions_dir(&app)?;
    tauri::async_runtime::spawn_blocking(move || {
        let result = ggs_ext::install_from_vsix_into(&dir, &package, false);
        let _ = std::fs::remove_file(&package); // the temp copy never outlives the install
        result
    })
    .await
    .map_err(|e| format!("the install was cancelled: {e}"))?
}

/// The install toast's Cancel: the in-flight download stops at its next progress report
/// and its half-written package is removed. Nothing else touches the flag.
#[tauri::command]
pub fn ext_gallery_install_cancel(cancel: tauri::State<'_, GalleryInstallState>) {
    cancel.cancelled.store(true, Ordering::Relaxed);
}
