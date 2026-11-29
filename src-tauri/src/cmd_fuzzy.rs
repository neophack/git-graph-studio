// Quick Open's fuzzy file matching and the editor's path completion, server-side: the file
// list the backend already caches is scored in ggs-index, so a keystroke ships ~60 rows over
// IPC instead of the walked tree. The tiers mirror the TS scorer in `fuzzy.ts` (a VS Code
// fuzzyScorer port); the frontend keeps the TS scorer as the fallback when no folder is
// open.

use std::time::Duration;

use ggs_fs::{cached_file_list, walk_files};

use ggs_index::fuzzy::{fuzzy_hits, fuzzy_hits_multi, path_entries, FuzzyFileHit, PathEntry};

use ggs_base::workspace::WorkspaceRoots;
use tauri::State;

/// Quick Open's query: scores all open workspace folders in Rust and returns only the best
/// `limit` rows. Single-root workspaces return repo-relative paths; multi-root workspaces
/// return root-joined absolute paths so Quick Open never needs to pull the entire multi-root
/// file tree into the webview JS heap.
#[tauri::command]
pub async fn fuzzy_files(
    roots: State<'_, WorkspaceRoots>,
    cache: State<'_, std::sync::Arc<ggs_fs::FileListCache>>,
    query: String,
    limit: Option<usize>,
) -> Result<Vec<FuzzyFileHit>, String> {
    const TTL: Duration = Duration::from_secs(5);
    let limit = limit.unwrap_or(60).clamp(1, 200);
    let open = roots.inner().list();
    if open.is_empty() {
        return Err("No folder is open".to_string());
    }
    let cache = std::sync::Arc::clone(cache.inner());
    tauri::async_runtime::spawn_blocking(move || {
        if open.len() == 1 {
            let files = cached_file_list(&cache, &open[0], TTL, walk_files);
            fuzzy_hits(&files, &query, limit)
        } else {
            let lists: Vec<(String, std::sync::Arc<Vec<String>>)> = open
                .into_iter()
                .map(|root| {
                    let files = cached_file_list(&cache, &root, TTL, walk_files);
                    (root, files)
                })
                .collect();
            fuzzy_hits_multi(&lists, &query, limit)
        }
    })
    .await
    .map_err(|e| e.to_string())
}

/// The editor's path completion, server-side over the cached file list: the entries of the
/// typed fragment's folder that share the last segment's prefix (mirrors `pathOptions` in
/// `autocomplete.ts`, which stays as the frontend's fallback).
#[tauri::command]
pub async fn path_completions(
    roots: State<'_, WorkspaceRoots>,
    cache: State<'_, std::sync::Arc<ggs_fs::FileListCache>>,
    prefix: String,
    limit: Option<usize>,
) -> Result<Vec<PathEntry>, String> {
    const TTL: Duration = Duration::from_secs(5);
    let limit = limit.unwrap_or(200).clamp(1, 500);
    let open = roots.inner().list();
    if open.is_empty() {
        return Err("No folder is open".to_string());
    }
    let cache = std::sync::Arc::clone(cache.inner());
    let typed = prefix.replace('\\', "/");
    tauri::async_runtime::spawn_blocking(move || {
        if open.len() == 1 {
            let files = cached_file_list(&cache, &open[0], TTL, walk_files);
            return path_entries(&files, &typed, limit);
        }
        let mut merged: Vec<PathEntry> = Vec::new();
        for root in &open {
            if merged.len() >= limit {
                break;
            }
            let files = cached_file_list(&cache, root, TTL, walk_files);
            for entry in path_entries(&files, &typed, limit - merged.len()) {
                if !merged.iter().any(|e| e.label == entry.label) {
                    merged.push(entry);
                }
            }
        }
        merged
    })
    .await
    .map_err(|e| e.to_string())
}
