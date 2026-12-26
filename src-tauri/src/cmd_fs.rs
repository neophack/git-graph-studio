//! Filesystem commands for the Explorer and the editor: the folder tree, file contents (of the
//! working tree, of the index, or of any revision, for the diff editors), and the Explorer's
//! own new/rename/delete operations.

use ggs_fs::*;
use ggs_fs::{cached_file_list, walk_files};
use ggs_git::revision::{
    parse_status_branch, repo_folder_name, revision_entry, revision_file_bytes,
    working_submodule_text, write_temp_blob, HeadInfo, RevisionContent,
};

use serde::Serialize;
use std::fs;
use std::path::{Path, PathBuf};

use ggs_base::workspace::WorkspaceRoots;
use ggs_git::runner::Git;
use tauri::State;

/// One directory level of the Explorer tree, folders first, then files, both alphabetically
/// (case-insensitive, matching how the VS Code explorer orders entries).
fn guard_global_sandbox(path: &str, write: bool) -> Result<(), String> {
    ggs_sandbox::check_global_sandbox_path(&ggs_base::paths::ggs_home(), Path::new(path), write)
}

#[tauri::command]
pub async fn list_dir(path: String) -> Result<Vec<DirEntryInfo>, String> {
    guard_global_sandbox(&path, false)?;
    tauri::async_runtime::spawn_blocking(move || read_dir_sorted(&path))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn list_dir_page(
    path: String,
    offset: u32,
    limit: u32,
    include_children: Option<bool>,
) -> Result<DirPage, String> {
    guard_global_sandbox(&path, false)?;
    let with_children = include_children.unwrap_or(false);
    tauri::async_runtime::spawn_blocking(move || {
        read_dir_sorted_page(&path, offset, limit, with_children)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Read a file as text, detecting its encoding - or decoding it as `encoding` when the user
/// asked to reopen it with a specific one.
#[tauri::command]
pub async fn read_file(path: String, encoding: Option<String>) -> Result<FileContents, String> {
    guard_global_sandbox(&path, false)?;
    tauri::async_runtime::spawn_blocking(move || {
        let bytes = fs::read(&path).map_err(|e| format!("{path}: {e}"))?;
        Ok(decode(bytes, encoding.as_deref()))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// The same text as `read_file`, but as raw IPC bytes instead of a JSON string: a large file
/// skipped the multi-pass JSON escaping (and its full-buffer copies) that stalled the webview
/// for seconds on open. The payload is an 8-byte little-endian header length, the JSON
/// `RawFileMeta`, then the decoded UTF-8 text itself.
#[tauri::command]
pub async fn read_file_raw(
    path: String,
    encoding: Option<String>,
) -> Result<tauri::ipc::Response, String> {
    guard_global_sandbox(&path, false)?;
    tauri::async_runtime::spawn_blocking(move || {
        let bytes = fs::read(&path).map_err(|e| format!("{path}: {e}"))?;
        Ok(tauri::ipc::Response::new(raw_payload(
            &bytes,
            encoding.as_deref(),
        )))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn file_probe(path: String) -> Result<ggs_text::probe::FileProbe, String> {
    guard_global_sandbox(&path, false)?;
    tauri::async_runtime::spawn_blocking(move || ggs_text::probe::probe(&path))
        .await
        .map_err(|e| e.to_string())?
}

/// A file's bytes as base64 (the image preview, a Markdown preview's relative images). Capped:
/// a data URL of tens of megabytes would stall the webview.
#[tauri::command]
pub async fn read_file_base64(path: String) -> Result<String, String> {
    guard_global_sandbox(&path, false)?;
    tauri::async_runtime::spawn_blocking(move || {
        const MAX: u64 = 32 * 1024 * 1024;
        let size = fs::metadata(&path)
            .map_err(|e| format!("{path}: {e}"))?
            .len();
        if size > MAX {
            return Err(format!(
                "{path} is {} MB; the preview shows images up to {} MB",
                size / (1024 * 1024),
                MAX / (1024 * 1024)
            ));
        }
        let bytes = fs::read(&path).map_err(|e| format!("{path}: {e}"))?;
        use base64::Engine;
        Ok(base64::engine::general_purpose::STANDARD.encode(bytes))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Read `len` bytes of a file starting at `offset` (clamped to the file's end).
#[tauri::command]
pub async fn read_file_chunk(path: String, offset: u64, len: u32) -> Result<FileChunk, String> {
    guard_global_sandbox(&path, false)?;
    tauri::async_runtime::spawn_blocking(move || read_chunk(&path, offset, len))
        .await
        .map_err(|e| e.to_string())?
}

/// Raw-IPC chunk read for HexView and HexCompareView: returns `[u64 LE size][raw bytes]`
/// directly via `tauri::ipc::Response`, eliminating Base64 1.33x inflation, JSON escaping,
/// and JS `atob()` per-character decode loops.
#[tauri::command]
pub async fn read_file_chunk_raw(
    path: String,
    offset: u64,
    len: u32,
) -> Result<tauri::ipc::Response, String> {
    guard_global_sandbox(&path, false)?;
    tauri::async_runtime::spawn_blocking(move || {
        read_chunk_raw(&path, offset, len).map(tauri::ipc::Response::new)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// The same read as `read_file_chunk`, but the bytes cross as a raw IPC payload instead
/// of a base64 string inside JSON: the image viewer's whole-file read and the media
/// viewer's no-protocol fallback skip the 1.33× text inflation and the webview's
/// per-character decode loop (the hex slabs stay on `read_file_chunk` — they need its
/// file-size field). `offset`/`len` absent reads the whole file, capped like
/// `read_file_base64` — a data-URL-scale file is all the viewers show.
#[tauri::command]
pub async fn read_file_bytes_raw(
    path: String,
    offset: Option<u64>,
    len: Option<u32>,
) -> Result<tauri::ipc::Response, String> {
    guard_global_sandbox(&path, false)?;
    /// The whole-file read's cap — the image viewer's old base64 contract. An explicit
    /// `len` serves its caller's own policy (the hex slabs, the media fallback's cap).
    const MAX_WHOLE: u64 = 32 * 1024 * 1024;
    tauri::async_runtime::spawn_blocking(move || {
        read_bytes(&path, offset.unwrap_or(0), len, MAX_WHOLE).map(tauri::ipc::Response::new)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// The hex viewer's byte search (module 7): the file is scanned backend-side with
/// memchr's substring search, the hit offsets streaming over `on_event` — the searched
/// bytes never cross the bridge (they used to ride up in 1 MiB base64 chunks for a
/// naive byte-compare in the webview, principle 4's violation). A newer search (or
/// `hex_search_cancel`) retires the running one, which still ends with
/// `done { cancelled: true }` so the view never waits on a search that will not finish.
#[tauri::command]
pub async fn hex_search(
    state: State<'_, std::sync::Arc<ggs_fs::search::ByteSearchState>>,
    path: String,
    needle: Vec<u8>,
    on_event: tauri::ipc::Channel<ggs_fs::search::ByteSearchEvent>,
) -> Result<(), String> {
    guard_global_sandbox(&path, false)?;
    let generation = state.next();
    let state = std::sync::Arc::clone(state.inner());
    tauri::async_runtime::spawn_blocking(move || {
        let mut sink = crate::events::ChannelSink(on_event);
        ggs_fs::search::search_bytes(
            Path::new(&path),
            &needle,
            &|| !state.is_current(generation),
            &mut sink,
        )
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Stop the running byte search (the hex view closing or clearing its box calls this).
#[tauri::command]
pub fn hex_search_cancel(state: State<'_, std::sync::Arc<ggs_fs::search::ByteSearchState>>) {
    state.cancel();
}

/// Streamed address-aligned binary comparison for HexCompareView: both files are scanned
/// backend-side in 4 MiB windows with 64-bit word-aligned fast-skip, streaming only
/// coalesced differing ranges (`HexCompareRegion`) and progress over `on_event`.
#[tauri::command]
pub async fn hex_compare_scan(
    state: State<'_, std::sync::Arc<ggs_fs::compare::HexCompareState>>,
    left_path: String,
    right_path: String,
    coalesce: Option<u64>,
    on_event: tauri::ipc::Channel<ggs_fs::compare::HexCompareEvent>,
) -> Result<(), String> {
    guard_global_sandbox(&left_path, false)?;
    guard_global_sandbox(&right_path, false)?;
    let generation = state.next();
    let state = std::sync::Arc::clone(state.inner());
    let coalesce = coalesce.unwrap_or(16);
    tauri::async_runtime::spawn_blocking(move || {
        let mut sink = crate::events::ChannelSink(on_event);
        ggs_fs::compare::compare_files(
            Path::new(&left_path),
            Path::new(&right_path),
            coalesce,
            &|| !state.is_current(generation),
            &mut sink,
        )
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Stop an in-flight binary comparison scan.
#[tauri::command]
pub fn hex_compare_cancel(state: State<'_, std::sync::Arc<ggs_fs::compare::HexCompareState>>) {
    state.cancel();
}

/// Write the bytes a hex-editor session changed back in place; everything else of the
/// file is left untouched on disk, exactly as it was read.
#[tauri::command]
pub fn patch_file(path: String, edits: Vec<BytePatch>) -> Result<(), String> {
    guard_global_sandbox(&path, true)?;
    patch_bytes(&path, &edits)
}

/// The encodings the status bar's picker offers, as `[id, label]` pairs.
#[tauri::command]
pub fn encodings() -> Vec<[&'static str; 2]> {
    ggs_text::encoding::ENCODINGS
        .iter()
        .map(|(id, label)| [*id, *label])
        .collect()
}

/// Cheap change detection for periodic refreshes: size plus modification time, so unchanged
/// files skip the reload entirely instead of visibly rebuilding their viewer.
#[tauri::command]
pub async fn file_fingerprint(path: String) -> Result<Option<String>, String> {
    guard_global_sandbox(&path, false)?;
    tauri::async_runtime::spawn_blocking(move || {
        let meta = match fs::metadata(&path) {
            Ok(meta) => meta,
            Err(_) => return Ok(None),
        };
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        Ok(Some(format!("{}:{mtime}", meta.len())))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Write a file's text, encoded as `encoding` (UTF-8 when absent) with `eol` line endings
/// (the editor's own `\n` when absent). Only invalidates `FileListCache` when creating a
/// new file so saving an existing file in a huge workspace never discards the walked list.
#[tauri::command]
pub async fn write_file(
    cache: State<'_, std::sync::Arc<ggs_fs::FileListCache>>,
    path: String,
    contents: String,
    encoding: Option<String>,
    eol: Option<String>,
) -> Result<(), String> {
    guard_global_sandbox(&path, true)?;
    let cache = std::sync::Arc::clone(cache.inner());
    tauri::async_runtime::spawn_blocking(move || {
        let target = Path::new(&path);
        let existed = target.exists();
        // Saving a file whose parent vanished (an external delete) would create a stray file.
        if let Some(parent) = target.parent() {
            if !parent.exists() {
                return Err(format!("{path}: the containing folder no longer exists"));
            }
        }
        let bytes = ggs_text::encoding::encode(
            &contents,
            encoding.as_deref().unwrap_or("utf8"),
            eol.as_deref().unwrap_or("lf"),
        );
        fs::write(target, bytes).map_err(|e| format!("{path}: {e}"))?;
        if !existed {
            cache.invalidate();
        }
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())?
}

/// The revision side's bytes as `FileContents`, decoded exactly like the working-tree
/// read (`decode`: binary sniff, then detection — GB18030, Shift_JIS, EUC-KR, Big5,
/// finally Windows-1252), so a mixed-encoding diff does not show replacement characters
/// on one side. A path absent at the revision keeps the "does not exist" error the
/// editors' missing-side handling keys off.
fn validate_repo_rel_path(path: &str) -> Result<&Path, String> {
    let rel = Path::new(path);
    if rel.is_absolute()
        || rel
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(format!("{path}: invalid repository-relative path"));
    }
    Ok(rel)
}

fn revision_file_contents(git: &Git, revision: &str, path: &str) -> Result<FileContents, String> {
    match revision_entry(git, revision, path)? {
        RevisionContent::Missing => Err(format!("The file \"{path}\" does not exist in {revision}")),
        RevisionContent::Blob(bytes) => Ok(decode(bytes, None)),
        RevisionContent::Submodule(text) => Ok(FileContents {
            size: text.len() as u64,
            contents: Some(text),
            binary: false,
            encoding: "utf8".to_owned(),
            eol: "lf".to_owned(),
        }),
    }
}

/// A file as it is in a revision of the open repository, for the diff editors. `HEAD`, a hash,
/// `<hash>^`… are all accepted; `*` (the view's uncommitted sentinel) reads the working tree,
/// and `:index` reads the staged copy.
#[tauri::command]
pub async fn read_file_at(
    roots: State<'_, WorkspaceRoots>,
    revision: String,
    path: String,
    repo: Option<String>,
) -> Result<FileContents, String> {
    // The repository the revision belongs to rides with the request (a diff opened from a
    // submodule's commit reads that submodule); the shell's own reads name none and get the
    // open repository. Empty string is normalized to None so main-repo callers never fail.
    let repo_path = repo
        .filter(|r| !r.is_empty())
        .or_else(|| roots.inner().first())
        .ok_or_else(|| "No repository is open".to_string())?;
    if revision == "*" {
        let rel = validate_repo_rel_path(&path)?;
        let full = Path::new(&repo_path).join(rel);
        if full.is_dir() {
            let rp = repo_path.clone();
            let p = path.clone();
            return tauri::async_runtime::spawn_blocking(move || match working_submodule_text(&rp, &p)? {
                Some(text) => Ok(FileContents {
                    size: text.len() as u64,
                    contents: Some(text),
                    binary: false,
                    encoding: "utf8".to_owned(),
                    eol: "lf".to_owned(),
                }),
                None => Err(format!("{p}: is a directory")),
            })
            .await
            .map_err(|e| e.to_string())?;
        }
        return read_file(full.display().to_string(), None).await;
    }
    let (rev, file_path) = (revision.clone(), path.clone());
    tauri::async_runtime::spawn_blocking(move || {
        let git = Git::new(&repo_path);
        revision_file_contents(&git, &rev, &file_path)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// A file's bytes at a revision, written to a private temp file so the byte-level comparison
/// views (Hex Compare, Hex View) can open it exactly like a file on disk — they stream from a
/// path, and a revision's content only exists in memory once the engine reads its blob. The
/// working tree sentinel `*` needs no copy and hands its own path straight back; a path absent
/// at the revision (the missing side of an added/deleted binary file) materializes as an empty
/// file, so the other side still has something to compare against.
#[tauri::command]
pub async fn materialize_revision_file(
    roots: State<'_, WorkspaceRoots>,
    revision: String,
    path: String,
    repo: Option<String>,
) -> Result<String, String> {
    if revision.is_empty() {
        return write_temp_blob(&path, &[]);
    }
    let repo_path = repo
        .filter(|r| !r.is_empty())
        .or_else(|| roots.inner().first())
        .ok_or_else(|| "No repository is open".to_string())?;
    if revision == "*" {
        let rel = validate_repo_rel_path(&path)?;
        let full = Path::new(&repo_path).join(rel);
        if full.is_file() {
            return Ok(full.display().to_string());
        }
        return write_temp_blob(&path, &[]);
    }
    let (rev, file_path) = (revision.clone(), path.clone());
    let bytes = tauri::async_runtime::spawn_blocking(move || {
        let git = Git::new(&repo_path);
        revision_file_bytes(&git, &rev, &file_path)
    })
    .await
    .map_err(|e| e.to_string())??;
    write_temp_blob(&path, &bytes.unwrap_or_default())
}

/// Delete a temp file `materialize_revision_file` wrote, once the comparison view that asked
/// for it is gone. Only a file directly inside one of the studio temp blob directories under
/// the system temp dir is accepted — the command can never be aimed at a real file.
#[tauri::command]
pub fn discard_temp_blob(path: String) -> Result<(), String> {
    let target = Path::new(&path);
    let not_a_blob = || format!("{path}: not a Studio temp blob");
    let parent = target.parent().ok_or_else(not_a_blob)?;
    let studio_dir = parent
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    if !parent.starts_with(std::env::temp_dir())
        || !studio_dir.starts_with("git-graph-studio-hex-")
        || target.file_name().is_none()
    {
        return Err(not_a_blob());
    }
    // The directory is unique to the one materialized blob, so removing it clears the file and
    // the directory together; one that is already gone means a previous discard won.
    match fs::remove_dir_all(parent) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("{path}: {e}")),
    }
}

/// Remote Access uploads (docs/ggs-remote-plan.md §11.3): one chunk as the raw request body,
/// the target in `x-ggs-path` (percent-encoded), its position in `x-ggs-offset` and the
/// file's size in `x-ggs-total`. Answers the bytes the PC now has. The target is confined to
/// the open folders — a browser session writes nowhere else (§7.8).
#[tauri::command]
pub fn fs_write_chunk(
    roots: State<'_, WorkspaceRoots>,
    request: tauri::ipc::Request<'_>,
) -> Result<u64, String> {
    let tauri::ipc::InvokeBody::Raw(bytes) = request.body() else {
        return Err("fs_write_chunk expects a binary body".into());
    };
    let header = |name: &str| {
        request
            .headers()
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned)
            .ok_or_else(|| format!("missing {name}"))
    };
    let path = ggs_base::fsx::percent_decode(&header("x-ggs-path")?);
    guard_global_sandbox(&path, true)?;
    let offset: u64 = header("x-ggs-offset")?
        .parse()
        .map_err(|_| "bad x-ggs-offset")?;
    let total: u64 = header("x-ggs-total")?
        .parse()
        .map_err(|_| "bad x-ggs-total")?;
    let open: Vec<PathBuf> = roots.inner().list().iter().map(PathBuf::from).collect();
    if !upload_allowed(Path::new(&path), &open) {
        return Err(format!("{path}: uploads land inside the open folders only"));
    }
    write_upload_chunk(Path::new(&path), offset, total, bytes)
}

fn all_filesystem_roots() -> Vec<String> {
    #[cfg(windows)]
    {
        (b'A'..=b'Z')
            .map(|d| format!("{}:\\", d as char))
            .filter(|root| Path::new(root).exists())
            .collect()
    }
    #[cfg(not(windows))]
    {
        vec!["/".to_owned()]
    }
}

/// Pure policy resolution for `remote_paths_policy`, extracted for unit testing.
fn resolve_remote_paths_policy(
    cfg: &ggs_sandbox::SandboxPluginConfig,
    mut open: Vec<String>,
    single_file: Option<String>,
) -> Vec<String> {
    if cfg.remote_path_scope == ggs_sandbox::RemotePathScope::All {
        return all_filesystem_roots();
    }
    if let Some(file) = single_file {
        if !open.contains(&file) {
            open.push(file);
        }
    }
    let sandbox_paths = cfg.all_sandbox_paths();
    if cfg.global_sandbox {
        // Under Global Sandbox, every currently open workspace folder and standalone file is
        // automatically sandboxed (kept separate from user-added `allowed_paths`), so keep
        // `open` intact and union any extra sandbox paths.
        for dir in sandbox_paths {
            if !open.contains(&dir) {
                open.push(dir);
            }
        }
        return open;
    }
    if !sandbox_paths.is_empty() {
        open.retain(|p| {
            let candidate = Path::new(p);
            let candidate_canon = std::fs::canonicalize(candidate).ok();
            sandbox_paths.iter().any(|dir| {
                let root = Path::new(dir);
                if candidate == root || candidate.starts_with(root) {
                    return true;
                }
                if let (Some(c), Ok(r)) = (candidate_canon.as_ref(), std::fs::canonicalize(root)) {
                    c == &r || c.starts_with(&r)
                } else {
                    false
                }
            })
        });
        for dir in sandbox_paths {
            if !open.contains(&dir) {
                open.push(dir);
            }
        }
    }
    open
}

/// The roots a remote session's path-carrying invokes are confined to (§23.4, the
/// 2026-10-13 audit's F1): honors `remote_path_scope` in `~/.ggs/sandbox/config.json`:
/// - `all`: allows viewing all paths on this machine (filesystem roots).
/// - `sandbox-only`: restricts remote sessions to sandbox-allowed paths (including currently
///   open workspace roots when `global_sandbox` is on, or when no explicit sandbox path list
///   has been configured yet).
#[tauri::command]
pub fn remote_paths_policy(
    roots: State<'_, WorkspaceRoots>,
    launch: State<'_, crate::state::LaunchState>,
) -> Vec<String> {
    let ggs_home = ggs_base::paths::ggs_home();
    let cfg = ggs_sandbox::read_sandbox_plugin_config(&ggs_home);
    resolve_remote_paths_policy(&cfg, roots.inner().list(), launch.inner().single_file())
}

/// One open root's file-watcher state, the status bar's dot: green while the watch
/// answers — external changes reach the views by themselves — red once refused or
/// degraded, the point where only the Refresh actions keep the views current, and dim
/// while the install is still deferred or in flight (never an error to act on).
#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct WatcherReport {
    pub root: String,
    pub running: bool,
    pub error: Option<String>,
    pub starting: bool,
}

/// The watcher-status push (`studio://fs-changed`'s sibling): the full report list after
/// an install, a refusal or a degrade, so the dot flips without a query.
pub(crate) const WATCHER_STATUS_EVENT: &str = "studio://watcher-status";

/// Fold the watchers' live statuses over the open roots: a root with an answering watch
/// runs; one with a refusal or a degraded watch carries its cause; anything else — the
/// install still recorded for the first painted frame, or its thread in flight — is
/// starting. Pure, so the fold is unit-tested without a Tauri app.
pub(crate) fn watcher_reports(switch: &crate::state::FolderSwitch<'_>) -> Vec<WatcherReport> {
    let live = switch.watchers.status();
    switch
        .roots
        .list()
        .into_iter()
        .map(
            |root| match live.iter().find(|status| status.root == root) {
                Some(status) if status.running => WatcherReport {
                    root,
                    running: true,
                    error: None,
                    starting: false,
                },
                Some(status) => WatcherReport {
                    root,
                    running: false,
                    error: Some(
                        status
                            .error
                            .clone()
                            .unwrap_or_else(|| "the file watcher stopped".to_owned()),
                    ),
                    starting: false,
                },
                None => WatcherReport {
                    root,
                    running: false,
                    error: None,
                    starting: true,
                },
            },
        )
        .collect()
}

/// The status bar's watcher dot: one entry per open root. The frontend refreshes it at
/// every folder open and on the `studio://watcher-status` pushes between them. A root
/// answering starting while nothing is pending for it — an install that never landed
/// (a first-paint invoke lost on a busy page, a drain racing a folder switch) — is
/// re-armed right here: the install is fire-once, so without this the dot would sit gray
/// for the rest of the session, the state where the automatic refreshes are gone and
/// nothing says so. A root still waiting in `deferred` is left alone: its own
/// `post_first_paint` drain owns it and must not be preempted ahead of the first paint.
#[tauri::command]
pub fn fs_watcher_status(app: tauri::AppHandle) -> Vec<WatcherReport> {
    let switch = crate::state::FolderSwitch::from_app(&app);
    let reports = watcher_reports(&switch);
    for root in roots_needing_rearm(&switch) {
        crate::boot::start_root_services(&app, &root);
    }
    reports
}

/// The open roots whose install never landed: reported starting, with nothing pending in
/// `deferred` for them (a pending root's own drain owns the install). Pure, so the
/// decision is unit-tested without a Tauri app; the command turns each into a
/// `start_root_services` call, whose install claim folds racing starters into one.
pub(crate) fn roots_needing_rearm(switch: &crate::state::FolderSwitch<'_>) -> Vec<String> {
    let pending = switch.deferred.pending();
    watcher_reports(switch)
        .into_iter()
        .filter(|report| report.starting && !pending.contains(&report.root))
        .map(|report| report.root)
        .collect()
}

/// The extension-platform roots a remote session's `ext_fs` may ALSO reach, beyond the open
/// folders (§23.4): the installed packages' own files, the extensions' storage area and
/// their own log directory — exactly the surfaces the desktop's `ext_fs` contract already
/// allows (the extension host passes them as the call's roots). An extension reading its
/// own bundled files — Python copying `pythonrc.py` out of its install — or its stored
/// state is ordinary activation traffic, not a boundary crossing; without these roots every
/// such activation fails from a browser session. The rest of `~/.ggs` (settings, provider
/// keys, Claude state, the remote password) stays outside: only these three subtrees cross.
#[tauri::command]
pub fn remote_ext_roots() -> Vec<String> {
    let mut roots: Vec<String> = Vec::new();
    if let Ok(store) = ggs_base::paths::extensions_home() {
        if let Some(home) = store.parent() {
            for rel in ["extensions", "extension-data", "logs/extensions"] {
                roots.push(home.join(rel).to_string_lossy().into_owned());
            }
        }
    }
    roots
}

/// The confined half of `remote_canonical_paths`: a path outside every confined root
/// answers `None` (no existence oracle over the rest of the disk), a confined one answers
/// its canonical form — resolved leniently, so a missing tail still resolves through its
/// nearest existing ancestor and a symlinked ancestor of a not-yet-created file is
/// caught exactly like an existing one.
fn canonical_answers(confined: &[PathBuf], paths: &[String]) -> Vec<Option<String>> {
    paths
        .iter()
        .map(|p| {
            let path = Path::new(p);
            if !confined.iter().any(|root| path.starts_with(root)) {
                return None;
            }
            canonical_display(path)
        })
        .collect()
}

/// The canonical (symlink-resolved) forms of paths, for the Relay's re-check of the remote
/// path gate (§23.4): the gate's own comparisons are lexical, so a repository entry that is
/// really a symlink or junction to `~/.ggs` (the provider key store, the settings) passes
/// them while its reads and writes land outside. `fs::canonicalize` resolves every link —
/// the same resolution the reads and writes themselves follow — so the Relay sends the
/// invoke's path arguments plus the policy roots and compares canonical against canonical.
/// Answers are confined to the boundary's own areas (the open folders, a single-file launch,
/// the extension platform's roots): a path the gate would not let a session name anyway
/// answers `null` — the command is never an existence oracle over the rest of the disk. A
/// confined path answers its lenient-canonical form (the nearest existing ancestor
/// canonicalized, the missing tail re-appended), so a symlinked ancestor of a
/// not-yet-created file resolves to its true destination too.
#[tauri::command]
pub async fn remote_canonical_paths(
    roots: State<'_, WorkspaceRoots>,
    launch: State<'_, crate::state::LaunchState>,
    paths: Vec<String>,
) -> Result<Vec<Option<String>>, String> {
    let ggs_home = ggs_base::paths::ggs_home();
    let cfg = ggs_sandbox::read_sandbox_plugin_config(&ggs_home);
    let mut confined: Vec<PathBuf> = if cfg.remote_path_scope == ggs_sandbox::RemotePathScope::All {
        all_filesystem_roots().into_iter().map(PathBuf::from).collect()
    } else {
        let mut list: Vec<PathBuf> = roots.inner().list().iter().map(PathBuf::from).collect();
        for dir in cfg.all_sandbox_paths() {
            let p = PathBuf::from(dir);
            if !list.contains(&p) {
                list.push(p);
            }
        }
        list
    };
    if let Some(file) = launch.inner().single_file() {
        confined.push(PathBuf::from(file));
    }
    for ext in remote_ext_roots() {
        confined.push(PathBuf::from(ext));
    }
    tauri::async_runtime::spawn_blocking(move || canonical_answers(&confined, &paths))
        .await
        .map_err(|e| format!("the canonical path check failed: {e}"))
}

/// The resume point of an interrupted upload, confined like the write itself (a refused
/// path errors, and the write refuses too).
#[tauri::command]
pub fn fs_upload_offset(
    roots: State<'_, WorkspaceRoots>,
    path: String,
    size: u64,
) -> Result<u64, String> {
    guard_global_sandbox(&path, false)?;
    let open: Vec<PathBuf> = roots.inner().list().iter().map(PathBuf::from).collect();
    if !upload_allowed(Path::new(&path), &open) {
        return Err(format!("{path}: uploads land inside the open folders only"));
    }
    Ok(upload_offset(Path::new(&path), size))
}

#[cfg(test)]
mod paging_tests {
    use super::read_dir_sorted_page;

    #[test]
    fn pages_the_same_order_list_dir_spells() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..7 {
            std::fs::write(dir.path().join(format!("f{i}.txt")), b"x").unwrap();
        }
        std::fs::create_dir(dir.path().join("zed")).unwrap();
        let path = dir.path().display().to_string();
        let page = read_dir_sorted_page(&path, 0, 3, false).unwrap();
        assert_eq!(page.total, 8);
        assert_eq!(page.entries.len(), 3);
        // The folder leads: zed, then f0….
        assert_eq!(page.entries[0].name, "zed");
        assert_eq!(page.entries[1].name, "f0.txt");
        let next = read_dir_sorted_page(&path, 3, 3, false).unwrap();
        assert_eq!(next.entries[0].name, "f2.txt"); // page 1 was zed, f0, f1
        let tail = read_dir_sorted_page(&path, 6, 3, false).unwrap();
        assert_eq!(tail.entries.len(), 2);
        // Past the end: empty, not an error.
        let past = read_dir_sorted_page(&path, 99, 3, false).unwrap();
        assert!(past.entries.is_empty());
    }
}

#[cfg(test)]
mod upload_tests {
    use super::{upload_allowed, upload_offset, write_upload_chunk};

    #[test]
    fn chunks_resume_and_land_whole() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("sub").join("photo.bin");
        let data: Vec<u8> = (0..1000u32).map(|i| (i % 251) as u8).collect();
        assert_eq!(
            write_upload_chunk(&target, 0, 1000, &data[..400]).unwrap(),
            400
        );
        assert!(!target.exists());
        // A restarted upload asks where to resume.
        assert_eq!(upload_offset(&target, 1000), 400);
        assert!(write_upload_chunk(&target, 300, 1000, &data[300..400]).is_err());
        assert_eq!(
            write_upload_chunk(&target, 400, 1000, &data[400..]).unwrap(),
            1000
        );
        assert_eq!(std::fs::read(&target).unwrap(), data);
        assert_eq!(upload_offset(&target, 1000), 0);
        assert!(write_upload_chunk(&target, 0, 10, &[0; 11]).is_err());
    }

    #[test]
    fn uploads_are_confined_to_the_workspace_roots() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("repo");
        std::fs::create_dir_all(&root).unwrap();
        let roots = vec![root.clone()];
        // Existing file, missing file and missing-deep-tail all pass inside the root.
        assert!(upload_allowed(&root.join("a.txt"), &roots));
        assert!(upload_allowed(
            &root.join("sub").join("deep").join("a.txt"),
            &roots
        ));
        // A sibling, the parent, an escape and an unrelated drive path are refused.
        assert!(!upload_allowed(&dir.path().join("other.txt"), &roots));
        assert!(!upload_allowed(dir.path(), &roots));
        assert!(!upload_allowed(&root.join("..").join("escape.txt"), &roots));
        assert!(!upload_allowed(
            std::path::Path::new(if cfg!(windows) {
                "C:\\Windows\\x.dll"
            } else {
                "/etc/x"
            }),
            &roots
        ));
        // No folder open: nowhere to upload.
        assert!(!upload_allowed(&root.join("a.txt"), &[]));
    }
}

#[cfg(test)]
mod paste_tests {
    use super::paste_confined;

    /// The Explorer's clipboard only ever holds tree entries, so the paste commands confine
    /// every source and the destination to the open folders — the boundary the remote path
    /// gate holds `copy_into` to. A path outside them is refused before any entry moves.
    #[test]
    fn pastes_copy_and_move_inside_the_open_folders_and_refuse_outside() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("repo");
        let nested = root.join("nested");
        let dest = root.join("dest");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::write(root.join("a.txt"), b"one").unwrap();
        std::fs::write(nested.join("b.txt"), b"two").unwrap();
        let open = vec![root.clone()];

        // A multi-entry copy into a sibling folder lands whole; nothing is removed.
        let landed = paste_confined(
            &open,
            &[
                root.join("a.txt").display().to_string(),
                nested.display().to_string(),
            ],
            &dest.display().to_string(),
            false,
        )
        .unwrap();
        assert_eq!(landed.len(), 2, "{landed:?}");
        assert!(dest.join("a.txt").exists());
        assert!(dest.join("nested").is_dir());
        assert!(dest.join("nested").join("b.txt").exists());
        assert!(root.join("a.txt").exists(), "a copy keeps its source");

        // The cut paste moves: the sources are gone, the entries are in the destination.
        let landed = paste_confined(
            &open,
            &[dest.join("a.txt").display().to_string()],
            &nested.display().to_string(),
            true,
        )
        .unwrap();
        assert_eq!(landed.len(), 1, "{landed:?}");
        assert!(nested.join("a.txt").exists());
        assert!(!dest.join("a.txt").exists(), "a move removes its source");

        // A source outside the open folders is refused, whichever half runs.
        let outside = dir.path().join("elsewhere.txt");
        std::fs::write(&outside, b"secret").unwrap();
        let err = paste_confined(
            &open,
            &[outside.display().to_string()],
            &root.display().to_string(),
            false,
        )
        .unwrap_err();
        assert!(
            err.contains("pastes land inside the open folders only"),
            "{err}"
        );
        let err = paste_confined(
            &open,
            &[outside.display().to_string()],
            &root.display().to_string(),
            true,
        )
        .unwrap_err();
        assert!(
            err.contains("pastes land inside the open folders only"),
            "{err}"
        );
        assert!(outside.exists(), "the refused source was never touched");

        // So is a destination outside them — the paste never lands at all.
        let dest = dir.path().join("elsewhere");
        std::fs::create_dir_all(&dest).unwrap();
        let err = paste_confined(
            &open,
            &[root.join("a.txt").display().to_string()],
            &dest.display().to_string(),
            true,
        )
        .unwrap_err();
        assert!(
            err.contains("pastes land inside the open folders only"),
            "{err}"
        );
        assert!(!dest.join("a.txt").exists());

        // An escape past the root with `..` is caught by the canonical check, not the spelling.
        let escape = root
            .join("..")
            .join(dir.path().file_name().unwrap())
            .join("escape.txt");
        let err = paste_confined(
            &open,
            &[root.join("a.txt").display().to_string()],
            &escape.display().to_string(),
            false,
        )
        .unwrap_err();
        assert!(
            err.contains("pastes land inside the open folders only"),
            "{err}"
        );
    }
}

#[cfg(test)]
mod temp_blob_tests {
    use super::{discard_temp_blob, write_temp_blob};

    #[test]
    fn writes_the_bytes_under_the_original_basename() {
        let path = write_temp_blob("some/repo/relative/archive.bin", b"one\0two").unwrap();
        assert!(path.ends_with("archive.bin"));
        assert_eq!(std::fs::read(&path).unwrap(), b"one\0two");
    }

    #[test]
    fn an_empty_slice_still_produces_a_readable_zero_byte_file() {
        let path = write_temp_blob("added.bin", &[]).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), Vec::<u8>::new());
    }

    #[test]
    fn repeat_calls_for_the_same_name_never_collide() {
        let first = write_temp_blob("archive.bin", b"left").unwrap();
        let second = write_temp_blob("archive.bin", b"right").unwrap();
        assert_ne!(first, second);
        assert_eq!(std::fs::read(&first).unwrap(), b"left");
        assert_eq!(std::fs::read(&second).unwrap(), b"right");
    }

    #[test]
    fn discard_removes_the_blobs_own_directory_and_tolerates_a_repeat() {
        let path = write_temp_blob("pair/logo.png", b"\x89PNG").unwrap();
        let dir = std::path::Path::new(&path).parent().unwrap().to_path_buf();
        discard_temp_blob(path.clone()).unwrap();
        assert!(!dir.exists());
        discard_temp_blob(path).unwrap(); // already gone: not an error
    }

    #[test]
    fn discard_refuses_anything_outside_the_studio_temp_prefix() {
        let err = discard_temp_blob("C:\\real\\file.bin".to_string()).unwrap_err();
        assert!(err.contains("not a Studio temp blob"));
        // The studio temp directory itself (not a file inside one) is refused too.
        let dir_only = std::env::temp_dir()
            .join("git-graph-studio-hex-made-up-1")
            .display()
            .to_string();
        assert!(discard_temp_blob(dir_only).is_err());
    }
}

#[tauri::command]
pub async fn repo_head(
    roots: State<'_, WorkspaceRoots>,
    repo: Option<String>,
) -> Result<HeadInfo, String> {
    // `repo` names a submodule's section of the Source Control view; the open repository otherwise.
    let repo_path = roots.inner().resolve_repo(repo)?;
    tauri::async_runtime::spawn_blocking(move || {
        let git = Git::new(&repo_path);
        // `--untracked-files=no` avoids scanning massive untracked trees a second time
        // when we only read the `# branch.*` header lines.
        let out = git.output(&[
            "status",
            "--porcelain=v2",
            "--branch",
            "--untracked-files=no",
        ])?;
        let mut info = parse_status_branch(&out);
        info.repo = repo_folder_name(&repo_path);
        Ok(info)
    })
    .await
    .map_err(|e| e.to_string())?
}

/* ---------- Explorer operations ---------- */

/// Where the Git Graph view's session log is written when the user opens it (graphHost.ts
/// `openLogFile`): one file per app session, in the OS temp directory. The name carries
/// the process id — the app is multi-instance, and each instance's session logs to its
/// own file instead of overwriting another window's export.
#[tauri::command]
pub fn session_log_file() -> String {
    std::env::temp_dir()
        .join(format!(
            "git-graph-studio-session-{}.log",
            std::process::id()
        ))
        .to_string_lossy()
        .into_owned()
}

#[cfg(test)]
mod session_log_tests {
    use super::session_log_file;

    #[test]
    fn the_log_file_is_named_per_process() {
        let path = session_log_file();
        assert!(path.contains("git-graph-studio-session-"));
        assert!(path.contains(&std::process::id().to_string()));
    }
}

#[tauri::command]
pub fn create_file(
    cache: State<'_, std::sync::Arc<ggs_fs::FileListCache>>,
    path: String,
) -> Result<(), String> {
    guard_global_sandbox(&path, true)?;
    cache.invalidate();
    let target = checked(&path)?;
    if target.exists() {
        return Err(format!("{path} already exists"));
    }
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("{path}: {e}"))?;
    }
    fs::write(&target, b"").map_err(|e| format!("{path}: {e}"))
}

#[tauri::command]
pub fn create_folder(
    cache: State<'_, std::sync::Arc<ggs_fs::FileListCache>>,
    path: String,
) -> Result<(), String> {
    guard_global_sandbox(&path, true)?;
    cache.invalidate();
    let target = checked(&path)?;
    if target.exists() {
        return Err(format!("{path} already exists"));
    }
    fs::create_dir_all(&target).map_err(|e| format!("{path}: {e}"))
}

#[tauri::command]
pub fn rename_path(
    cache: State<'_, std::sync::Arc<ggs_fs::FileListCache>>,
    from: String,
    to: String,
) -> Result<(), String> {
    guard_global_sandbox(&from, true)?;
    guard_global_sandbox(&to, true)?;
    cache.invalidate();
    rename(&from, &to)
}

/// Delete a file or folder. Like VS Code (`files.enableTrash`), the entry goes to the
/// system's Recycle Bin / Trash so it can be restored; `permanent` (Shift+Delete, or the
/// fallback the Explorer offers when the trash refuses) removes it outright.
#[tauri::command]
pub fn delete_path(
    cache: State<'_, std::sync::Arc<ggs_fs::FileListCache>>,
    path: String,
    permanent: Option<bool>,
) -> Result<(), String> {
    guard_global_sandbox(&path, true)?;
    cache.invalidate();
    let target = checked(&path)?;
    let meta = fs::symlink_metadata(&target).map_err(|e| format!("{path}: {e}"))?;
    if !permanent.unwrap_or(false) {
        return trash::delete(&target)
            .map_err(|e| format!("{path}: could not move to the Recycle Bin: {e}"));
    }
    if meta.is_dir() {
        fs::remove_dir_all(&target).map_err(|e| format!("{path}: {e}"))
    } else {
        fs::remove_file(&target).map_err(|e| format!("{path}: {e}"))
    }
}

/// Copy files or folders into an open folder's directory — the Explorer's external drop
/// (files dragged from the PC's own file manager onto the tree). `sources` are absolute
/// paths from anywhere on the machine; `dest_dir` is the folder the drop landed on. An
/// entry that already exists is never clobbered: the copy lands beside it as
/// "name (copy).ext", then "(copy 2)", the way Explorer's own duplicate paste names
/// them. Dropping an entry onto the folder that already holds it is a no-op, and a
/// folder cannot be copied into itself. Returns the paths that landed.
#[tauri::command]
pub fn copy_into(
    cache: State<'_, std::sync::Arc<ggs_fs::FileListCache>>,
    sources: Vec<String>,
    dest_dir: String,
) -> Result<Vec<String>, String> {
    guard_global_sandbox(&dest_dir, true)?;
    cache.invalidate();
    copy_into_paths(&sources, &dest_dir)
}

/* ---------- Explorer clipboard: paste ---------- */

/// The Explorer's Copy / Cut paste — an in-workspace operation, so both ends (every source
/// and the destination) are confined to the open folders, the same boundary the remote
/// path gate holds `copy_into` to (docs/ggs-remote-plan.md §7.8): the clipboard only ever
/// holds tree entries, a path outside them is not a paste the UI can produce, and a
/// caller naming one is refused rather than handed the machine. `copy_into_paths` /
/// `move_into_paths` provide the no-clobber " (copy)" naming and the self-subtree refusal.
fn paste_confined(
    open: &[PathBuf],
    sources: &[String],
    dest_dir: &str,
    move_entries: bool,
) -> Result<Vec<String>, String> {
    let confined = |path: &str| upload_allowed(Path::new(path), open);
    for source in sources {
        if !confined(source) {
            return Err(format!(
                "{source}: pastes land inside the open folders only"
            ));
        }
    }
    if !confined(dest_dir) {
        return Err(format!(
            "{dest_dir}: pastes land inside the open folders only"
        ));
    }
    if move_entries {
        move_into_paths(sources, dest_dir)
    } else {
        copy_into_paths(sources, dest_dir)
    }
}

/// The Explorer's Copy paste: every clipped entry copies into `dest_dir`, beside whatever
/// exists there (" (copy)" naming), inside the open folders.
#[tauri::command]
pub fn fs_paste_copy(
    roots: State<'_, WorkspaceRoots>,
    cache: State<'_, std::sync::Arc<ggs_fs::FileListCache>>,
    sources: Vec<String>,
    dest_dir: String,
) -> Result<Vec<String>, String> {
    cache.invalidate();
    let open: Vec<PathBuf> = roots.inner().list().iter().map(PathBuf::from).collect();
    paste_confined(&open, &sources, &dest_dir, false)
}

/// The Explorer's Cut paste: every clipped entry moves into `dest_dir` (its source is gone
/// afterwards), the same safety and naming as the copy paste.
#[tauri::command]
pub fn fs_paste_move(
    roots: State<'_, WorkspaceRoots>,
    cache: State<'_, std::sync::Arc<ggs_fs::FileListCache>>,
    sources: Vec<String>,
    dest_dir: String,
) -> Result<Vec<String>, String> {
    cache.invalidate();
    let open: Vec<PathBuf> = roots.inner().list().iter().map(PathBuf::from).collect();
    paste_confined(&open, &sources, &dest_dir, true)
}

/// Every file under the open folder (repo-relative, forward slashes), for "Go to File", the
/// Search view and the symbol index.
///
/// The walk is `ignore`'s parallel walker (ripgrep's): it honours `.gitignore` / `.ignore`
/// and the excluded-folder list, spreads directory reads across all cores, and is uncapped —
/// a 100,000-file tree lists in full. The result is cached for a short while: opening the
/// picker twice in a row must not re-walk the tree, and every mutating Explorer command
/// (`create_file`, `rename_path`, …) and the file watcher drop the cache so a change shows up
/// on the next request.
#[tauri::command]
pub async fn list_files(
    roots: State<'_, WorkspaceRoots>,
    cache: State<'_, std::sync::Arc<ggs_fs::FileListCache>>,
    repo: Option<String>,
) -> Result<Vec<String>, String> {
    let root = repo
        .or_else(|| roots.inner().first())
        .ok_or_else(|| "No folder is open".to_string())?;
    let cache = std::sync::Arc::clone(cache.inner());
    tauri::async_runtime::spawn_blocking(move || {
        cached_file_list(&cache, &root, DEFAULT_FILE_LIST_TTL, walk_files)
            .as_ref()
            .clone()
    })
    .await
    .map_err(|e| e.to_string())
}

/* ---------- Hot exit: backups of unsaved buffers ---------- */

/// Where unsaved buffers are kept between a crash and the next launch: one JSON file per
/// document under `~/.ggs/backups/`, named by the hash of its path.

#[derive(Serialize, serde::Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Backup {
    pub path: String,
    /// Seconds since the Unix epoch.
    pub saved_at: u64,
    pub contents: String,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct BackupInfo {
    pub path: String,
    pub saved_at: u64,
}

/// Keep an unsaved buffer's contents (called a moment after every edit).
#[tauri::command]
pub async fn backup_write(path: String, contents: String) -> Result<(), String> {
    ggs_text::backup::write_into(&ggs_text::backup::backups_dir()?, &path, contents)
}

/// The buffer was saved or its changes discarded: nothing to recover any more.
#[tauri::command]
pub async fn backup_clear(path: String) -> Result<(), String> {
    ggs_text::backup::clear_in(&ggs_text::backup::backups_dir()?, &path);
    Ok(())
}

/// Every backup on disk (the ones of a previous session that did not end cleanly).
#[tauri::command]
pub async fn backup_list() -> Result<Vec<ggs_text::backup::BackupInfo>, String> {
    Ok(ggs_text::backup::list_in(&ggs_text::backup::backups_dir()?))
}

#[tauri::command]
pub async fn backup_read(path: String) -> Result<String, String> {
    ggs_text::backup::read_in(&ggs_text::backup::backups_dir()?, &path)
}

/// The roots of the repository's initialised submodules (absolute paths), as the repository
/// dropdowns list them alongside the repository itself: `.gitmodules`'s entries whose working
/// tree copy is checked out (a `.git` exists below it). Never errors — anything unreadable
/// just lists nothing.
#[tauri::command]
pub async fn repo_submodules(repo: String) -> Vec<String> {
    tauri::async_runtime::spawn_blocking(move || {
        if !Path::new(&repo).join(".gitmodules").is_file() {
            return Vec::new();
        }
        let git = Git::new(&repo);
        let Ok(listing) = git.output(&[
            "config",
            "--file",
            ".gitmodules",
            "--get-regexp",
            r"^submodule\..*\.path$",
        ]) else {
            return Vec::new();
        };
        listing
            .lines()
            .filter_map(|line| line.split_once(' ').map(|(_, rel)| rel.trim().to_owned()))
            .filter(|rel| !rel.is_empty())
            .filter(|rel| Path::new(&repo).join(rel).join(".git").exists())
            .map(|rel| Path::new(&repo).join(rel).display().to_string())
            .collect()
    })
    .await
    .unwrap_or_default()
}

#[cfg(test)]
mod backup_tests {
    use super::*;

    #[test]
    fn backups_round_trip_list_and_clear() {
        let dir = tempfile::tempdir().unwrap();
        ggs_text::backup::write_into(dir.path(), "C:\\repo\\a.txt", "draft one".into()).unwrap();
        ggs_text::backup::write_into(dir.path(), "C:\\repo\\b.txt", "draft two".into()).unwrap();
        ggs_text::backup::write_into(dir.path(), "C:\\repo\\a.txt", "draft one, newer".into())
            .unwrap();
        let listed = ggs_text::backup::list_in(dir.path());
        assert_eq!(
            listed.iter().map(|b| b.path.as_str()).collect::<Vec<_>>(),
            ["C:\\repo\\a.txt", "C:\\repo\\b.txt"]
        );
        assert!(listed[0].saved_at > 0);
        assert_eq!(
            ggs_text::backup::read_in(dir.path(), "C:\\repo\\a.txt").unwrap(),
            "draft one, newer"
        );
        ggs_text::backup::clear_in(dir.path(), "C:\\repo\\a.txt");
        assert!(ggs_text::backup::read_in(dir.path(), "C:\\repo\\a.txt").is_err());
        assert_eq!(ggs_text::backup::list_in(dir.path()).len(), 1);
        // No stray temp files remain from the atomic writes.
        assert!(fs::read_dir(dir.path()).unwrap().flatten().all(|e| e
            .path()
            .extension()
            .and_then(|x| x.to_str())
            == Some("json")));
    }
}

#[cfg(test)]
mod head_info_tests {
    use super::*;

    #[test]
    fn the_repo_item_names_the_repositorys_folder() {
        // A backslash path is only a Windows path; on Unix it is one long component.
        #[cfg(windows)]
        assert_eq!(
            repo_folder_name("C:\\dev\\git-graph-studio"),
            "git-graph-studio"
        );
        assert_eq!(
            repo_folder_name("/home/neophack/vscode-git-graph-rs"),
            "vscode-git-graph-rs"
        );
        // A path with no final component names no repo; the frontend hides the item.
        assert_eq!(repo_folder_name("/"), "");
        assert_eq!(repo_folder_name(""), "");
    }
}

#[cfg(test)]
mod remote_gate_tests {
    use super::*;

    /// Under Global Sandbox, currently open workspace folders are automatically sandboxed
    /// even when `allowed_paths` / `readable_paths` / `sandboxed_folders` are empty, so
    /// `resolve_remote_paths_policy` must keep them (otherwise remote Explorer fails with
    /// `list_dir_page: ... is outside the folders this window has open`).
    #[test]
    fn remote_paths_policy_keeps_open_workspace_under_global_sandbox() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("workspace").display().to_string();
        let extra = dir.path().join("extra").display().to_string();
        let single = dir.path().join("single.rs").display().to_string();

        let mut cfg = ggs_sandbox::SandboxPluginConfig {
            global_sandbox: true,
            remote_path_scope: ggs_sandbox::RemotePathScope::SandboxOnly,
            ..Default::default()
        };
        assert_eq!(
            resolve_remote_paths_policy(&cfg, vec![workspace.clone()], None),
            vec![workspace.clone()],
            "global sandbox with empty extra paths must retain the open workspace"
        );

        cfg.allowed_paths = vec![extra.clone()];
        let unioned =
            resolve_remote_paths_policy(&cfg, vec![workspace.clone()], Some(single.clone()));
        assert!(unioned.contains(&workspace));
        assert!(unioned.contains(&extra));
        assert!(unioned.contains(&single));

        // Non-global sandbox with explicit allowed_paths keeps only matching open roots + sandbox paths.
        cfg.global_sandbox = false;
        cfg.allowed_paths = vec![extra.clone()];
        let scoped = resolve_remote_paths_policy(&cfg, vec![workspace.clone()], None);
        assert_eq!(scoped, vec![extra.clone()]);

        // `all` scope returns filesystem roots.
        cfg.remote_path_scope = ggs_sandbox::RemotePathScope::All;
        assert_eq!(
            resolve_remote_paths_policy(&cfg, vec![workspace], None),
            all_filesystem_roots()
        );
    }

    /// `remote_ext_roots` names exactly the extension platform's own areas under the one
    /// home — the packages' files, their storage and their logs. Nothing else under `~/.ggs`
    /// (settings, keys, Claude state) may appear: a remote session's `ext_fs` crossing is
    /// confined to these three.
    #[test]
    fn ext_roots_are_the_extension_platforms_own_areas() {
        let _isolated = crate::test_isolated_store::isolated_extension_store();
        let roots: Vec<String> = remote_ext_roots()
            .iter()
            .map(|root| root.replace('\\', "/"))
            .collect();
        assert_eq!(
            roots.len(),
            3,
            "exactly three areas: packages, storage, extension logs"
        );
        for root in &roots {
            let suffix = root.trim_end_matches('/');
            assert!(
                suffix.ends_with("/extensions")
                    || suffix.ends_with("/extension-data")
                    || suffix.ends_with("/logs/extensions"),
                "{root} is not one of the extension platform's areas"
            );
        }
        // All three share the one home — the store's parent.
        let homes: std::collections::HashSet<String> = roots
            .iter()
            .map(|root| {
                root.trim_end_matches('/')
                    .trim_end_matches("/extensions")
                    .trim_end_matches("/extension-data")
                    .trim_end_matches("/logs")
                    .to_owned()
            })
            .collect();
        assert_eq!(
            homes.len(),
            1,
            "the areas all sit under one home: {roots:?}"
        );
    }

    /// The canonical answers resolve symlinks to their targets and keep missing tails —
    /// the gate's re-check material — and stay silent (None) outside the boundary's own
    /// areas: the command is not an existence oracle over the rest of the disk.
    #[test]
    fn canonical_paths_resolve_links_inside_the_boundary_and_nothing_outside() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::write(repo.join("a.txt"), b"x").unwrap();
        let repo_form = canonical_display(&repo).unwrap();
        let join = |name: &str| {
            Path::new(&repo_form)
                .join(name)
                .to_string_lossy()
                .into_owned()
        };
        let outside = dir.path().join("elsewhere");
        std::fs::create_dir_all(&outside).unwrap();
        let confined = vec![repo.clone()];

        let answered = canonical_answers(
            &confined,
            &[
                repo.join("a.txt").display().to_string(),
                repo.join("new.txt").display().to_string(), // missing tail under a confined root
                outside.display().to_string(),              // outside every confined root
            ],
        );
        assert_eq!(answered[0].as_deref(), Some(join("a.txt").as_str()));
        assert_eq!(answered[1].as_deref(), Some(join("new.txt").as_str()));
        assert_eq!(
            answered[2], None,
            "no existence oracle outside the boundary"
        );

        // A symlink inside the open folder resolves to wherever it really points — the
        // answer that lets the gate refuse a link aimed at ~/.ggs. Windows symlinks need
        // privileges, so the link half is Unix-only; junctions ride the same canonicalize.
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, repo.join("sneak")).unwrap();
            let linked = canonical_answers(
                &confined,
                &[repo.join("sneak").join("f.txt").display().to_string()],
            );
            let mut target_form = canonical_display(&outside).unwrap();
            target_form.push_str("/f.txt");
            assert_eq!(linked[0].as_deref(), Some(target_form.as_str()));
        }
    }
}

#[cfg(test)]
mod revision_read_tests {
    use super::revision_file_contents;
    use crate::test_git_helpers::*;
    use ggs_testkit::Scratch;

    #[test]
    fn a_gbk_blob_at_a_revision_decodes_like_the_working_tree() {
        let scratch = Scratch::new("read-file-at-gbk");
        let git = scratch.repo("repo");
        // GBK bytes for the text "Chinese comment" — a lossy UTF-8 decode turns them into replacement
        // characters, so one side of a mixed-encoding diff used to show them while the
        // working-tree side (the detecting `read_file`) rendered the text fine. The
        // revision read runs the same detection now.
        let mut bytes = vec![0xD6, 0xD0, 0xCE, 0xC4, 0xD7, 0xA2, 0xCA, 0xCD, b'\r', b'\n'];
        bytes.extend_from_slice(b"value = 42\n");
        std::fs::write(git.repo.join("gbk.txt"), &bytes).unwrap();
        git.run(&["add", "--", "gbk.txt"]).unwrap();
        git.run(&["commit", "-q", "-m", "gbk"]).unwrap();

        let contents = revision_file_contents(&git, "HEAD", "gbk.txt").unwrap();
        assert!(!contents.binary);
        assert_eq!(contents.encoding, "gb18030");
        assert_eq!(contents.eol, "crlf");
        assert!(contents.contents.as_deref().unwrap().contains("中文注释"));
        assert_eq!(contents.size, bytes.len() as u64);
    }

    #[test]
    fn a_missing_path_keeps_the_absence_error() {
        let scratch = Scratch::new("read-file-at-missing");
        let git = scratch.repo("repo");
        let error = match revision_file_contents(&git, "HEAD", "gone.txt") {
            Err(error) => error,
            Ok(_) => panic!("a missing path must not answer contents"),
        };
        assert!(error.contains("does not exist in HEAD"), "{error}");
    }

    #[test]
    fn a_submodule_at_a_revision_returns_subproject_commit_text() {
        let scratch = Scratch::new("read-file-at-submodule");
        let sub_src = scratch.repo("subsrc");
        let oid = commit(&sub_src, "a.txt", "v1\n", "sub v1");
        let git = scratch.repo("repo");
        git.run(&[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            &sub_src.repo.display().to_string(),
            "deps/sub",
        ])
        .unwrap();
        git.run(&["commit", "-q", "-m", "add sub"]).unwrap();

        let contents = revision_file_contents(&git, "HEAD", "deps/sub").unwrap();
        assert!(!contents.binary);
        assert_eq!(
            contents.contents.as_deref(),
            Some(format!("Subproject commit {oid}\n").as_str())
        );
    }
}

#[cfg(test)]
mod watcher_status_tests {
    use super::{roots_needing_rearm, watcher_reports};
    use crate::state::StateSet;
    use crate::watcher::{FolderWatcher, WatcherStatus};

    #[test]
    fn the_dot_reports_starting_running_and_refused_per_root() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().display().to_string();
        let other = tempfile::tempdir().unwrap();
        let other_root = other.path().display().to_string();
        let state = StateSet::default();
        // No open root, no report: the dot stays hidden.
        assert!(watcher_reports(&state.switch()).is_empty());
        // Both installs wait for the first painted frame: starting, never an error.
        state.roots.set(vec![root.clone(), other_root.clone()]);
        state
            .deferred
            .record(vec![root.clone(), other_root.clone()]);
        let reports = watcher_reports(&state.switch());
        assert_eq!(reports.len(), 2);
        assert!(
            reports
                .iter()
                .all(|report| report.starting && !report.running && report.error.is_none()),
            "{reports:?}"
        );
        // One watch installed, one refused: the refused root carries the cause, the
        // installed one runs, neither is starting any more.
        let watcher = FolderWatcher::new(&root, |_| {}, |_| {}).unwrap();
        assert!(watcher.status().running);
        state.watchers.push(watcher);
        state.deferred.take();
        state.watchers.record_refusal(WatcherStatus {
            root: other_root.clone(),
            running: false,
            error: Some("too many watches".to_owned()),
        });
        let reports = watcher_reports(&state.switch());
        assert_eq!(reports.len(), 2);
        let installed = reports.iter().find(|report| report.root == root).unwrap();
        assert!(
            installed.running && !installed.starting && installed.error.is_none(),
            "{reports:?}"
        );
        let refused = reports
            .iter()
            .find(|report| report.root == other_root)
            .unwrap();
        assert!(!refused.running && !refused.starting);
        assert_eq!(refused.error.as_deref(), Some("too many watches"));
    }

    #[test]
    fn a_watch_that_degrades_mid_life_reports_its_cause() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().display().to_string();
        let state = StateSet::default();
        state.roots.set(vec![root.clone()]);
        let watcher = FolderWatcher::new(&root, |_| {}, |_| {}).unwrap();
        let cell = watcher.cell.clone();
        state.watchers.push(watcher);
        assert!(watcher_reports(&state.switch())[0].running);
        // The notify callback's failure path (a buffer overflow, the tree removed): the
        // same watcher now answers not running with the cause, and the fold says so.
        assert!(cell.mark_degraded("the watched tree was removed".into()));
        let report = &watcher_reports(&state.switch())[0];
        assert!(!report.running && !report.starting);
        assert_eq!(
            report.error.as_deref(),
            Some("the watched tree was removed")
        );
    }

    #[test]
    fn the_rearm_takes_a_starting_root_with_nothing_pending_and_leaves_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().display().to_string();
        let other = tempfile::tempdir().unwrap();
        let other_root = other.path().display().to_string();
        let state = StateSet::default();
        state.roots.set(vec![root.clone(), other_root.clone()]);
        // Both installs still wait for their first-paint drain: that drain owns them, so
        // neither is re-armed (the install must not be preempted ahead of the paint).
        state
            .deferred
            .record(vec![root.clone(), other_root.clone()]);
        assert!(roots_needing_rearm(&state.switch()).is_empty());
        // The lost-install shape: one root's record was drained and no watch ever landed
        // (the first-paint invoke the busy page swallowed), while the other still waits
        // legitimately — only the lost one is re-armed.
        state.deferred.record(vec![other_root.clone()]);
        assert_eq!(roots_needing_rearm(&state.switch()), vec![root.clone()]);
        // A live watch and a refusal are answers, not gaps: neither is re-armed.
        let watcher = FolderWatcher::new(&root, |_| {}, |_| {}).unwrap();
        state.watchers.push(watcher);
        state.deferred.take();
        state.watchers.record_refusal(WatcherStatus {
            root: other_root.clone(),
            running: false,
            error: Some("too many watches".to_owned()),
        });
        assert!(roots_needing_rearm(&state.switch()).is_empty());
    }
}
