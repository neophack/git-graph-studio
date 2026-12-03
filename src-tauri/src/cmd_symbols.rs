//! The symbol index command adapters (plan M4): the `#[tauri::command]` half over
//! ggs-index's per-root databases. Nothing loads on a folder open: the first symbol query
//! (`ensure_symbols`) resumes the saved index from `~/.ggs/index/` — or builds it when
//! none was saved — and the composition root's sweeper (`index_lease`) drops it from
//! memory once no query has touched it for a while; the disk copy stays current through
//! the watcher's per-file updates, so the next query only resumes it.
//! Progress reaches the frontend two ways: a `Channel` for the explicit rebuild command,
//! and the `studio://symbol-index` event for the on-demand builds (both through the
//! ggs-base push seams).

use std::collections::HashMap;
use std::sync::Arc;

use serde::Serialize;

use tauri::ipc::Channel;
use tauri::State;

use ggs_base::sink::BatchSink;
use ggs_index::scan::read_searchable;
use ggs_index::symbols::index::{
    classified_references_with_options, tree_from, ClassifiedRefFile, IndexStatus, SymbolIndex,
    SymbolIndexEvent, TreeFile,
};
use ggs_index::symbols::preprocessor::{
    eval_inactive_ranges, eval_inactive_ranges_in_project, expand_macro_at, load_base_projects,
    load_compile_commands_db_cached, load_conditions, save_base_projects, save_conditions,
    ConditionsConfig, InactiveRange, MacroExpansion,
};
use ggs_index::symbols::relations::{
    relation_children_with_vols, relation_graph_bounded, RelationAnswer, RelationGraphFilter,
    RelationGraphResult, RelationKind, RelationNode,
};
use ggs_index::symbols::rename::{rename_apply, rename_plan, RenameOutcome, RenamePlan};
use ggs_index::symbols::type_resolve::{
    member_completions, resolve_member_symbol, MemberCompletion,
};
use ggs_index::symbols::vol_reader::{SymSlotMetrics, VolumeStats};
use ggs_index::symbols::WorkspaceSymbol;

use ggs_base::workspace::WorkspaceRoots;

fn resolve_root(roots: &WorkspaceRoots, repo: Option<String>) -> Result<String, String> {
    repo.or_else(|| roots.first())
        .ok_or_else(|| "No folder is open".to_owned())
}

/// The store speaks repo-relative forward-slash paths; the editor and other callers may
/// hand absolute ones. A path sitting under `root` crosses relativized — the prefix
/// compares case-insensitively when the root is a Windows-style path (backslashes or a
/// drive letter, where case carries no meaning) — and anything else passes through
/// unchanged, so a multi-root outside path still binary-searches honestly.
fn store_relative(root: &str, path: &str) -> String {
    let forward = path.replace('\\', "/");
    let prefix = format!("{}/", root.replace('\\', "/").trim_end_matches('/'));
    let windowsish = root.contains('\\') || root.contains(':');
    let under = if windowsish {
        forward.len() > prefix.len()
            && forward.as_bytes()[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes())
    } else {
        forward.starts_with(&prefix)
    };
    if under {
        forward[prefix.len()..].to_owned()
    } else {
        forward
    }
}

/// Make the root's symbol index resident — resumed or built now when it is not — off the
/// async runtime (a first build of a large tree takes a while). Every symbol query runs
/// it first; `workspace_symbols` / `find_references` (cmd_search) and the metrics report
/// (cmd_analysis) share it.
pub(crate) async fn ensure_symbols(
    app: &tauri::AppHandle,
    symbol_index: &Arc<SymbolIndex>,
    root: String,
) -> Result<(), String> {
    let index = Arc::clone(symbol_index);
    let sink = crate::events::TauriEvents(app.clone());
    tauri::async_runtime::spawn_blocking(move || index.ensure_blocking(Some(&sink), &root))
        .await
        .map_err(|e| e.to_string())?
}

/// The index state of the open folder: what the status bar shows. Never loads anything.
#[tauri::command]
pub async fn symbols_status(
    roots: State<'_, WorkspaceRoots>,
    symbol_index: State<'_, Arc<SymbolIndex>>,
    repo: Option<String>,
) -> Result<IndexStatus, String> {
    let root = resolve_root(roots.inner(), repo)?;
    Ok(symbol_index.status(&root))
}

/// Rebuild the symbol index from scratch (the status item's click).
/// Streams `progress` batches over the channel, then one `done`.
#[tauri::command]
pub async fn symbols_rebuild(
    roots: State<'_, WorkspaceRoots>,
    symbol_index: State<'_, Arc<SymbolIndex>>,
    repo: Option<String>,
    on_event: Channel<SymbolIndexEvent>,
) -> Result<IndexStatus, String> {
    let root = resolve_root(roots.inner(), repo)?;
    let index = Arc::clone(symbol_index.inner());
    tauri::async_runtime::spawn_blocking(move || {
        let mut channel = crate::events::ChannelSink(on_event);
        let channel: Option<&mut dyn BatchSink<SymbolIndexEvent>> = Some(&mut channel);
        // A rebuild is the delete-and-regenerate surface: the analysis folder's store
        // goes away first, and the fresh build writes the same files whole.
        index.wipe_disk(&root);
        index.build_blocking(None, &root, channel)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Every declaration of exactly `name` — Go-to-Definition's index answer, falling back
/// to any configured read-only Base / SDK projects when not found in the primary root.
#[tauri::command]
pub async fn symbol_lookup(
    app: tauri::AppHandle,
    roots: State<'_, WorkspaceRoots>,
    symbol_index: State<'_, Arc<SymbolIndex>>,
    name: String,
    repo: Option<String>,
) -> Result<Vec<WorkspaceSymbol>, String> {
    let root = resolve_root(roots.inner(), repo)?;
    ensure_symbols(&app, symbol_index.inner(), root.clone()).await?;
    let index = Arc::clone(symbol_index.inner());
    tauri::async_runtime::spawn_blocking(move || index.lookup_with_base_projects(&root, &name))
        .await
        .map_err(|e| e.to_string())
}

/// Cap on symbols returned by `symbol_tree` so mega-repos (like the Linux kernel with
/// ~1.5M+ symbols) never serialize hundreds of megabytes of JSON across IPC.
const MAX_SYMBOL_TREE_SYMBOLS: usize = 50_000;

/// The whole index as a per-file outline — the Symbol Database page renders it as a
/// collapsible tree (the MCP server drills per file through `file_symbols` instead).
#[tauri::command]
pub async fn symbol_tree(
    app: tauri::AppHandle,
    roots: State<'_, WorkspaceRoots>,
    symbol_index: State<'_, Arc<SymbolIndex>>,
    repo: Option<String>,
) -> Result<Vec<TreeFile>, String> {
    let root = resolve_root(roots.inner(), repo)?;
    ensure_symbols(&app, symbol_index.inner(), root.clone()).await?;
    let index = Arc::clone(symbol_index.inner());
    tauri::async_runtime::spawn_blocking(move || {
        let symbols = index
            .matching(&root, "", MAX_SYMBOL_TREE_SYMBOLS)
            .unwrap_or_default();
        tree_from(symbols, |name| index.ref_count(&root, name).unwrap_or(0))
    })
    .await
    .map_err(|e| e.to_string())
}

/// Every whole-word occurrence of `name` in the workspace's code files — Find References'
/// raw material, prefiltered via `.ggs_xc` Bloom signatures and enriched with
/// Read/Write/Call/Decl access semantics.
#[tauri::command]
pub async fn symbol_references(
    app: tauri::AppHandle,
    roots: State<'_, WorkspaceRoots>,
    symbol_index: State<'_, Arc<SymbolIndex>>,
    name: String,
    include_comments: Option<bool>,
    repo: Option<String>,
) -> Result<Vec<ClassifiedRefFile>, String> {
    let root = resolve_root(roots.inner(), repo)?;
    ensure_symbols(&app, symbol_index.inner(), root.clone()).await?;
    let index = Arc::clone(symbol_index.inner());
    let include_comments = include_comments.unwrap_or(false);
    tauri::async_runtime::spawn_blocking(move || {
        classified_references_with_options(&index, &root, &name, include_comments)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Receiver-disambiguated Go-to-Definition for member access (`ptr->foo`, `obj.bar`,
/// `Ns::Type::fn`). Falls back to empty when not a member expression.
#[allow(clippy::too_many_arguments)]
#[tauri::command]
pub async fn symbol_member_lookup(
    app: tauri::AppHandle,
    roots: State<'_, WorkspaceRoots>,
    symbol_index: State<'_, Arc<SymbolIndex>>,
    name: String,
    line: usize,
    column: usize,
    text: String,
    ext: String,
    repo: Option<String>,
) -> Result<Vec<WorkspaceSymbol>, String> {
    let root = resolve_root(roots.inner(), repo)?;
    ensure_symbols(&app, symbol_index.inner(), root.clone()).await?;
    let index = Arc::clone(symbol_index.inner());
    tauri::async_runtime::spawn_blocking(move || {
        index
            .with_store(&root, |store| {
                resolve_member_symbol(store, &text, &ext, line, column, &name)
            })
            .unwrap_or_default()
    })
    .await
    .map_err(|e| e.to_string())
}

/// Member auto-completion candidates after `.` / `->` / `::` (including inherited bases).
#[allow(clippy::too_many_arguments)]
#[tauri::command]
pub async fn symbol_member_completions(
    app: tauri::AppHandle,
    roots: State<'_, WorkspaceRoots>,
    symbol_index: State<'_, Arc<SymbolIndex>>,
    line: usize,
    column: usize,
    text: String,
    ext: String,
    limit: Option<usize>,
    repo: Option<String>,
) -> Result<Vec<MemberCompletion>, String> {
    let root = resolve_root(roots.inner(), repo)?;
    ensure_symbols(&app, symbol_index.inner(), root.clone()).await?;
    let cap = limit.unwrap_or(64).min(200);
    let index = Arc::clone(symbol_index.inner());
    tauri::async_runtime::spawn_blocking(move || {
        index
            .with_store(&root, |store| {
                member_completions(store, &text, &ext, line, column, cap)
            })
            .unwrap_or_default()
    })
    .await
    .map_err(|e| e.to_string())
}

/// Zero-disk-I/O semantic kind lookup for visible editor identifiers (Area 3).
#[tauri::command]
pub async fn symbol_semantic_kinds(
    roots: State<'_, WorkspaceRoots>,
    symbol_index: State<'_, Arc<SymbolIndex>>,
    names: Vec<String>,
    repo: Option<String>,
) -> Result<HashMap<String, String>, String> {
    let root = match resolve_root(roots.inner(), repo) {
        Ok(r) => r,
        Err(_) => return Ok(HashMap::new()),
    };
    let index = Arc::clone(symbol_index.inner());
    tauri::async_runtime::spawn_blocking(move || {
        index
            .with_store(&root, |store| {
                store
                    .semantic_kinds_for(&names)
                    .into_iter()
                    .map(|(k, v)| (k, v.to_owned()))
                    .collect::<HashMap<String, String>>()
            })
            .unwrap_or_default()
    })
    .await
    .map_err(|e| e.to_string())
}

/// Evaluate inactive C/C++ preprocessor branches (`#if/#ifdef/#elif/#else/#endif`)
/// under the project's saved conditions (`<root>/.ggs/conditions.json`).
#[tauri::command]
pub async fn symbol_inactive_ranges(
    roots: State<'_, WorkspaceRoots>,
    text: String,
    path: Option<String>,
    repo: Option<String>,
) -> Result<Vec<InactiveRange>, String> {
    let root = match resolve_root(roots.inner(), repo) {
        Ok(r) => r,
        Err(_) => return Ok(Vec::new()),
    };
    tauri::async_runtime::spawn_blocking(move || {
        let db = load_compile_commands_db_cached(&root);
        if let Some(p) = path {
            let rel = store_relative(&root, &p);
            return eval_inactive_ranges_in_project(&root, &rel, &text, &db);
        }
        eval_inactive_ranges(&text, &db.default_macros)
    })
    .await
    .map_err(|e| e.to_string())
}

/// Expand a `#define` macro (with optional call-site argument substitution).
#[tauri::command]
pub async fn symbol_macro_expand(
    app: tauri::AppHandle,
    roots: State<'_, WorkspaceRoots>,
    symbol_index: State<'_, Arc<SymbolIndex>>,
    name: String,
    call_line: Option<String>,
    repo: Option<String>,
) -> Result<Option<MacroExpansion>, String> {
    let root = resolve_root(roots.inner(), repo)?;
    ensure_symbols(&app, symbol_index.inner(), root.clone()).await?;
    let index = Arc::clone(symbol_index.inner());
    tauri::async_runtime::spawn_blocking(move || {
        index
            .with_store(&root, |store| {
                expand_macro_at(store, &name, call_line.as_deref())
            })
            .flatten()
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn symbols_conditions_get(
    roots: State<'_, WorkspaceRoots>,
    repo: Option<String>,
) -> Result<ConditionsConfig, String> {
    let root = resolve_root(roots.inner(), repo)?;
    Ok(load_conditions(&root))
}

#[tauri::command]
pub async fn symbols_conditions_set(
    roots: State<'_, WorkspaceRoots>,
    config: ConditionsConfig,
    repo: Option<String>,
) -> Result<(), String> {
    let root = resolve_root(roots.inner(), repo)?;
    save_conditions(&root, &config)
}

#[tauri::command]
pub async fn symbols_base_projects_get(
    roots: State<'_, WorkspaceRoots>,
    repo: Option<String>,
) -> Result<Vec<String>, String> {
    let root = resolve_root(roots.inner(), repo)?;
    Ok(load_base_projects(&root))
}

#[tauri::command]
pub async fn symbols_base_projects_set(
    roots: State<'_, WorkspaceRoots>,
    paths: Vec<String>,
    repo: Option<String>,
) -> Result<(), String> {
    let root = resolve_root(roots.inner(), repo)?;
    save_base_projects(&root, &paths)
}

#[tauri::command]
pub async fn symbols_volume_stats(
    roots: State<'_, WorkspaceRoots>,
    symbol_index: State<'_, Arc<SymbolIndex>>,
    repo: Option<String>,
) -> Result<VolumeStats, String> {
    let root = resolve_root(roots.inner(), repo)?;
    let index = Arc::clone(symbol_index.inner());
    tauri::async_runtime::spawn_blocking(move || index.volume_stats(&root))
        .await
        .map_err(|e| e.to_string())
}

/// One row of `symbol_file_outline`'s answer: the file's own definition with its body's
/// extent.
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct FileOutlineSymbol {
    pub kind: String,
    pub name: String,
    pub container: Option<String>,
    /// 0-based declaration line.
    pub line: usize,
    /// 0-based last line of the definition body; equals `line` when the end is unknown.
    pub end_line: usize,
}

/// One row of `symbol_file_outline`'s imports: the imported name and the 0-based line
/// its name first appears on (0 when the text never shows it).
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct FileOutlineImport {
    pub name: String,
    pub line: usize,
}

/// What `symbol_file_outline` answers: the index's per-file outline and the file's
/// import/include names with their lines, in source order.
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct FileOutline {
    pub symbols: Vec<FileOutlineSymbol>,
    pub imports: Vec<FileOutlineImport>,
}

/// The imports come from a live parse of the file as it sits on disk (the index carries
/// no imports), bounded like every searchable read: beyond 1 MiB, or for a file that
/// vanished or is binary, the answer is empty and the symbols above stay the index's own.
/// The parse layer carries no import positions, so each name's line is its first
/// occurrence in the same text the parse read.
const IMPORT_PARSE_CAP: usize = 1024 * 1024;

fn imports_of(root: &str, path: &str) -> Vec<FileOutlineImport> {
    let Some(ext) = path.rsplit_once('.').map(|(_, ext)| ext.to_owned()) else {
        return Vec::new();
    };
    let Some((bytes, _)) = read_searchable(&std::path::Path::new(root).join(path)) else {
        return Vec::new();
    };
    if bytes.len() > IMPORT_PARSE_CAP {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&bytes);
    ggs_index::symbols::parse::parse_file(&text, &ext)
        .imports
        .into_iter()
        .map(|name| FileOutlineImport {
            line: import_line(&text, &name),
            name,
        })
        .collect()
}

/// The first line `name` occurs on (0-based), 0 when it never does — the tolerant answer
/// for a module path the source spells differently from its parsed import name.
fn import_line(text: &str, name: &str) -> usize {
    text.lines()
        .position(|line| line.contains(name))
        .unwrap_or(0)
}

/// Parse a single file's outline and imports directly from disk without requiring the full
/// workspace symbol index to be built first.
fn direct_file_outline(root: &str, rel_path: &str) -> FileOutline {
    let Some(ext) = rel_path.rsplit_once('.').map(|(_, ext)| ext.to_owned()) else {
        return FileOutline {
            symbols: Vec::new(),
            imports: Vec::new(),
        };
    };
    let Some((bytes, _)) = read_searchable(&std::path::Path::new(root).join(rel_path)) else {
        return FileOutline {
            symbols: Vec::new(),
            imports: Vec::new(),
        };
    };
    if bytes.len() > IMPORT_PARSE_CAP {
        return FileOutline {
            symbols: Vec::new(),
            imports: Vec::new(),
        };
    }
    let text = String::from_utf8_lossy(&bytes);
    let parsed = ggs_index::symbols::parse::parse_file(&text, &ext);
    let symbols = parsed
        .symbols
        .into_iter()
        .map(|row| FileOutlineSymbol {
            kind: row.kind.to_owned(),
            name: row.name,
            container: row.container,
            line: row.line,
            end_line: row.end_line,
        })
        .collect();
    let imports = parsed
        .imports
        .into_iter()
        .map(|name| FileOutlineImport {
            line: import_line(&text, &name),
            name,
        })
        .collect();
    FileOutline { symbols, imports }
}

/// The open file's outline — the Symbol Window reads this whenever a file is opened or
/// refreshed. If the workspace symbol index is already resident, uses it; otherwise parses
/// the single file directly so opening a file in a huge workspace never triggers a full
/// workspace index build just to render one file's outline.
#[tauri::command]
pub async fn symbol_file_outline(
    roots: State<'_, WorkspaceRoots>,
    symbol_index: State<'_, Arc<SymbolIndex>>,
    path: String,
    repo: Option<String>,
) -> Result<Option<FileOutline>, String> {
    let root = match resolve_root(roots.inner(), repo) {
        Ok(root) => root,
        Err(_) => return Ok(None),
    };
    // The editor hands absolute paths; the store's binary search wants the repo-relative
    // form it filed the file under.
    let path = store_relative(&root, &path);
    let resident = symbol_index.file_symbols(&root, &path);
    tauri::async_runtime::spawn_blocking(move || {
        if let Some(rows) = resident {
            let symbols = rows
                .into_iter()
                .map(|row| FileOutlineSymbol {
                    kind: row.kind.to_owned(),
                    name: row.name,
                    container: row.container,
                    line: row.line,
                    end_line: row.end_line,
                })
                .collect();
            let imports = imports_of(&root, &path);
            Ok(Some(FileOutline { symbols, imports }))
        } else {
            Ok(Some(direct_file_outline(&root, &path)))
        }
    })
    .await
    .map_err(|e| e.to_string())?
}

/// One ring of the relation window: the definitions referencing
/// the subject (`refsTo`) or referenced by its body (`refsFrom`), every node carried
/// with the earliest reference site that produced the edge and how many sites it
/// aggregates. The query runs inside `with_store`'s short lock so its per-file reads
/// stay consistent; `truncated` says the ring was cut short (the time budget or the
/// node cap ran out with unshown nodes left).
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct RelationAnswerDto {
    pub nodes: Vec<RelationNode>,
    pub truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub root_metrics: Option<SymSlotMetrics>,
}

#[allow(clippy::too_many_arguments)]
#[tauri::command]
pub async fn symbol_relation_children(
    app: tauri::AppHandle,
    roots: State<'_, WorkspaceRoots>,
    symbol_index: State<'_, Arc<SymbolIndex>>,
    name: String,
    path: String,
    line: usize,
    direction: String,
    repo: Option<String>,
) -> Result<RelationAnswerDto, String> {
    let root = resolve_root(roots.inner(), repo)?;
    let path = store_relative(&root, &path);
    ensure_symbols(&app, symbol_index.inner(), root.clone()).await?;
    let kind = RelationKind::parse(&direction)?;
    let index = Arc::clone(symbol_index.inner());
    tauri::async_runtime::spawn_blocking(move || {
        let vol_dir = index.volume_dir_if_fresh(&root);
        let answer = index
            .with_store(&root, |store| {
                relation_children_with_vols(
                    &root,
                    store,
                    vol_dir.as_deref(),
                    &name,
                    &path,
                    line,
                    kind,
                )
            })
            .unwrap_or_else(|| {
                Ok(RelationAnswer {
                    nodes: Vec::new(),
                    truncated: false,
                    root_metrics: None,
                })
            })?;
        Ok(RelationAnswerDto {
            nodes: answer.nodes,
            truncated: answer.truncated,
            root_metrics: answer.root_metrics,
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Multi-level depth-bounded relation graph expansion with visited-set cycle detection
/// and optional symbol/macro/path exclusion filtering.
#[allow(clippy::too_many_arguments)]
#[tauri::command]
pub async fn symbol_relation_graph(
    app: tauri::AppHandle,
    roots: State<'_, WorkspaceRoots>,
    symbol_index: State<'_, Arc<SymbolIndex>>,
    name: String,
    path: String,
    line: usize,
    direction: String,
    max_depth: Option<usize>,
    filter: Option<RelationGraphFilter>,
    repo: Option<String>,
) -> Result<RelationGraphResult, String> {
    let root = resolve_root(roots.inner(), repo)?;
    let path = store_relative(&root, &path);
    ensure_symbols(&app, symbol_index.inner(), root.clone()).await?;
    let kind = RelationKind::parse(&direction)?;
    let depth = max_depth.unwrap_or(2).min(8);
    let filter = filter.unwrap_or_default();
    let index = Arc::clone(symbol_index.inner());
    tauri::async_runtime::spawn_blocking(move || {
        let vol_dir = index.volume_dir_if_fresh(&root);
        index
            .with_store(&root, |store| {
                relation_graph_bounded(
                    &root,
                    store,
                    vol_dir.as_deref(),
                    &name,
                    &path,
                    line,
                    kind,
                    depth,
                    &filter,
                )
            })
            .unwrap_or_else(|| {
                Ok(RelationGraphResult {
                    entries: Vec::new(),
                    truncated: false,
                    cycles_detected: 0,
                })
            })
    })
    .await
    .map_err(|e| e.to_string())?
}

/// What `symbol_ref_stats` answers: how many files contain the name in code (`.ggs_xc` /
/// occurrence list), how many extra files mention it only in comments/strings/docs
/// (`.ggs_xr` \ `.ggs_xc`), and optional native 9-volume `SymSlotMetrics` from `.ggs_sym`.
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct RefStatsDto {
    pub files: u32,
    pub comment_files: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metrics: Option<SymSlotMetrics>,
}

/// The hover card & Definition panel's reference-files count and 9-volume metrics:
/// how many files of the workspace contain `name`, how many extra files mention it only
/// in comments/strings (`.ggs_xr` minus `.ggs_xc`), and (when `path` + `line` are supplied)
/// the symbol's native `SymSlotMetrics` from `project.ggs_sym`.
#[tauri::command]
pub async fn symbol_ref_stats(
    app: tauri::AppHandle,
    roots: State<'_, WorkspaceRoots>,
    symbol_index: State<'_, Arc<SymbolIndex>>,
    name: String,
    path: Option<String>,
    line: Option<usize>,
    repo: Option<String>,
) -> Result<RefStatsDto, String> {
    let root = resolve_root(roots.inner(), repo)?;
    ensure_symbols(&app, symbol_index.inner(), root.clone()).await?;
    let rel_path = path.map(|p| store_relative(&root, &p));
    let index = Arc::clone(symbol_index.inner());
    tauri::async_runtime::spawn_blocking(move || {
        ref_stats_of(&index, &root, &name, rel_path.as_deref(), line)
    })
    .await
    .map_err(|e| e.to_string())
}

/// The count inside `with_store`'s short lock, enriched with `.ggs_xr` \ `.ggs_xc`
/// comment-only file count and native `.ggs_sym` metrics when the 9-volume index is fresh.
fn ref_stats_of(
    index: &SymbolIndex,
    root: &str,
    name: &str,
    path: Option<&str>,
    line: Option<usize>,
) -> RefStatsDto {
    let files = index
        .with_store(root, |store| store.ref_count(name))
        .flatten()
        .unwrap_or(0) as u32;
    let comment_files = index
        .comment_only_files_for(root, name)
        .map(|v| v.len() as u32)
        .unwrap_or(0);
    let metrics = match (path, line) {
        (Some(p), Some(l)) => index.single_sym_slot_metrics(root, p, l, name),
        _ => None,
    };
    RefStatsDto {
        files,
        comment_files,
        metrics,
    }
}

/// What `symbol_rename_preview` answers: every site the rename would rewrite and the
/// reasons it must not run — an empty `conflicts` list means the apply is safe. The
/// types are the rename engine's own (serde camelCase), the frontend's contract
/// verbatim.
#[tauri::command]
pub async fn symbol_rename_preview(
    app: tauri::AppHandle,
    roots: State<'_, WorkspaceRoots>,
    symbol_index: State<'_, Arc<SymbolIndex>>,
    old_name: String,
    new_name: String,
    repo: Option<String>,
) -> Result<RenamePlan, String> {
    let root = resolve_root(roots.inner(), repo)?;
    ensure_symbols(&app, symbol_index.inner(), root.clone()).await?;
    let index = Arc::clone(symbol_index.inner());
    tauri::async_runtime::spawn_blocking(move || {
        match index.with_store(&root, |store| {
            rename_plan(&root, store, &old_name, &new_name)
        }) {
            Some(plan) => plan,
            None => Err("No index is resident for the open folder".to_owned()),
        }
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Apply a rename the preview planned: a fresh plan runs first (a stale preview never
/// drives a rewrite), any conflict refuses the whole operation, and the per-file
/// failures — a vanished file, an encoding that does not round-trip, a site whose line
/// no longer holds the old name — come back in the outcome while the other files still
/// apply.
#[tauri::command]
pub async fn symbol_rename_apply(
    app: tauri::AppHandle,
    roots: State<'_, WorkspaceRoots>,
    symbol_index: State<'_, Arc<SymbolIndex>>,
    old_name: String,
    new_name: String,
    repo: Option<String>,
) -> Result<RenameOutcome, String> {
    let root = resolve_root(roots.inner(), repo)?;
    ensure_symbols(&app, symbol_index.inner(), root.clone()).await?;
    let index = Arc::clone(symbol_index.inner());
    tauri::async_runtime::spawn_blocking(move || {
        match index.with_store(&root, |store| {
            rename_apply(&root, store, &old_name, &new_name)
        }) {
            Some(outcome) => outcome,
            None => Err("No index is resident for the open folder".to_owned()),
        }
    })
    .await
    .map_err(|e| e.to_string())?
}

/// One scope-local definition: a parameter or local variable declared inside the
/// enclosing function of the use site, in the file whose text the caller passes —
/// the editor's live buffer, so an unsaved edit answers as written.
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct ScopeDefinition {
    /// `variable` for a local, `parameter` for a function parameter.
    pub kind: String,
    pub name: String,
    /// 0-based line and byte column of the declaration's name.
    pub line: usize,
    pub column: usize,
    /// The 0-based line the local's reach ends on (the enclosing function's end).
    pub scope_end: usize,
}

/// The scope-local definitions of `name` covering `line` of `text` (the per-file half of
/// the hover and Go-to-Definition, 2026-11-18): a name declared inside the enclosing
/// function is that local or parameter, never a same-named global from the index. The
/// parse runs over the passed text with the passed extension — no folder, no index, no
/// disk read — and an empty answer means the site is outside every local's scope: the
/// caller falls back to `symbol_lookup`'s global declarations. Innermost scope first.
#[tauri::command]
pub async fn symbol_scope_lookup(
    name: String,
    line: usize,
    text: String,
    ext: String,
) -> Vec<ScopeDefinition> {
    tauri::async_runtime::spawn_blocking(move || {
        ggs_index::symbols::parse::scope_definitions(&text, &ext, line, &name)
            .into_iter()
            .map(|s| ScopeDefinition {
                kind: s.kind.to_owned(),
                name: s.name,
                line: s.line,
                column: s.column,
                scope_end: s.scope.map(|(_, to)| to).unwrap_or(s.end_line),
            })
            .collect()
    })
    .await
    .unwrap_or_default()
}

/// The cap a locals answer cuts at — a pathological giant function must not flood the
/// page with thousands of rows.
const SYMBOL_LOCALS_CAP: usize = 200;

/// Every scope-local definition covering `line` of `text` — all parameters and locals
/// of every function-like scope whose range holds the line, declaration order first.
/// The same stateless parse `symbol_scope_lookup` rides (that one answers the
/// definitions of one name; this answers the whole scope), so an unsaved edit answers
/// as written: no folder, no index, no disk read.
#[tauri::command]
pub async fn symbol_locals(text: String, ext: String, line: usize) -> Vec<ScopeDefinition> {
    tauri::async_runtime::spawn_blocking(move || scope_locals(&text, &ext, line))
        .await
        .unwrap_or_default()
}

fn scope_locals(text: &str, ext: &str, line: usize) -> Vec<ScopeDefinition> {
    let mut locals: Vec<ScopeDefinition> = ggs_index::symbols::parse::parse_file(text, ext)
        .locals
        .into_iter()
        .filter(|s| s.scope.is_some_and(|(from, to)| from <= line && line <= to))
        .map(|s| ScopeDefinition {
            kind: s.kind.to_owned(),
            name: s.name,
            line: s.line,
            column: s.column,
            scope_end: s.scope.map(|(_, to)| to).unwrap_or(s.end_line),
        })
        .collect();
    // Declaration order, line then column; the cap cuts after the sort, so a giant
    // function answers its earliest declarations rather than an arbitrary subset.
    locals.sort_by(|a, b| a.line.cmp(&b.line).then_with(|| a.column.cmp(&b.column)));
    locals.truncate(SYMBOL_LOCALS_CAP);
    locals
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The store-relative conversion: an absolute editor path under the root relativizes
    /// (either separator, Windows case folded), a path outside it passes through, and a
    /// repo-relative path survives untouched.
    #[test]
    fn store_relative_relativizes_under_the_root_and_passes_the_rest() {
        assert_eq!(store_relative("C:\\repo", "C:\\repo\\src\\main.c"), "src/main.c");
        assert_eq!(store_relative("c:/repo", "C:/REPO/src/main.c"), "src/main.c");
        assert_eq!(store_relative("/repo", "/repo/src/main.c"), "src/main.c");
        assert_eq!(store_relative("C:\\repo", "D:\\elsewhere\\main.c"), "D:/elsewhere/main.c");
        assert_eq!(store_relative("/repo", "/repository/main.c"), "/repository/main.c");
        assert_eq!(store_relative("/repo", "src/main.c"), "src/main.c");
    }

    /// The outline's imports carry their first line: each name lands on the line the
    /// source spells it on — an include on line 0 included — and source order holds.
    #[test]
    fn imports_carry_their_first_line() {
        let dir = tempfile::tempdir().unwrap();
        let text = "#include \"sys.h\"\n#define WIDE 1\n#include \"util.h\"\nint main(void)\n{\n    return 0;\n}\n";
        std::fs::write(dir.path().join("main.c"), text).unwrap();
        let root = dir.path().display().to_string();
        let imports = imports_of(&root, "main.c");
        assert_eq!(
            imports
                .iter()
                .map(|import| (import.name.as_str(), import.line))
                .collect::<Vec<_>>(),
            vec![("sys.h", 0), ("util.h", 2)]
        );
    }

    /// A name the text never shows answers line 0 rather than nothing; a JS import on
    /// line 0 keeps its own 0-based line.
    #[test]
    fn import_lines_degrade_to_zero_and_keep_line_zero() {
        assert_eq!(import_line("int a;\n", "nowhere.h"), 0);
        assert_eq!(import_line("import x from './x';\n", "./x"), 0);
        assert_eq!(import_line("#pragma once\n#include \"a.h\"\n", "a.h"), 1);
    }

    /// `symbol_locals`: a C function's two parameters and two locals all answer in
    /// declaration order, each reaching the function's end.
    #[test]
    fn locals_answer_a_c_function_whole_and_in_declaration_order() {
        let text = "int total(int a, int b) {\n    int sum = a + b;\n    int twice = sum * 2;\n    return twice;\n}\n";
        let rows = scope_locals(text, "c", 2);
        assert_eq!(
            rows.iter()
                .map(|r| (r.kind.as_str(), r.name.as_str(), r.line, r.column))
                .collect::<Vec<_>>(),
            vec![
                ("parameter", "a", 0, 14),
                ("parameter", "b", 0, 21),
                ("variable", "sum", 1, 8),
                ("variable", "twice", 2, 8)
            ]
        );
        assert!(
            rows.iter().all(|r| r.scope_end == 4),
            "{rows:?} — every local reaches the function's end"
        );
    }

    /// A line inside a nested scope answers the inner names beside the outer function's
    /// — scope coverage decides, declaration order holds across the scopes, and the ts
    /// arrow function rides the same parse path as C.
    #[test]
    fn locals_answer_every_scope_covering_a_nested_line() {
        let text = "function outer(a) {\n  const base = a * 2;\n  const inner = (b: number) => {\n    const scaled = b + base;\n    return scaled;\n  };\n  return inner;\n}\n";
        let rows = scope_locals(text, "ts", 3);
        let names: Vec<&str> = rows.iter().map(|r| r.name.as_str()).collect();
        for want in ["a", "base", "b", "scaled"] {
            assert!(names.contains(&want), "{names:?}");
        }
        let lines: Vec<usize> = rows.iter().map(|r| r.line).collect();
        let mut sorted = lines.clone();
        sorted.sort_unstable();
        assert_eq!(lines, sorted, "{rows:?} — declaration order");
        // The inner scope's reach ends inside the outer function's.
        let scaled = rows.iter().find(|r| r.name == "scaled").unwrap();
        assert!(scaled.scope_end < 7, "{rows:?}");
    }

    /// A use site between the functions sits outside every local's scope: the empty
    /// answer is real, and the reach includes the function's own last row.
    #[test]
    fn locals_answer_empty_outside_every_scope() {
        let text = "int total(int a, int b) { return a + b; }\nint use = total(1, 2);\nvoid step(void) {\n    int local = 0;\n}\n";
        assert!(scope_locals(text, "c", 1).is_empty());
        let rows = scope_locals(text, "c", 4);
        assert_eq!(
            rows.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(),
            vec!["local"],
            "the brace row is step's last row — its scope still answers"
        );
    }

    /// `symbol_ref_stats`'s counting half: a name the store knows answers its file
    /// count — the declaration's own file included, one entry per file however many
    /// sites it carries — and a name it never heard of answers 0 files. The store is
    /// the same seeded build the ggs-index tests use (a and b reference each other).
    #[test]
    fn ref_stats_counts_files_and_answers_zero_for_an_unknown_name() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.rs"), "fn alpha() { beta(); }\n").unwrap();
        std::fs::write(dir.path().join("b.rs"), "fn beta() {}\n").unwrap();
        let home = tempfile::tempdir().unwrap();
        let index = Arc::new(SymbolIndex::with_home(home.path().to_owned()));
        let root = dir.path().display().to_string();
        index.build_blocking(None, &root, None).unwrap();
        assert_eq!(ref_stats_of(&index, &root, "alpha", None, None).files, 1);
        assert_eq!(ref_stats_of(&index, &root, "beta", None, None).files, 2);
        assert_eq!(ref_stats_of(&index, &root, "nowhere", None, None).files, 0);
    }

    /// A pathological giant function is cut at the cap after the sort, so the earliest
    /// declarations survive.
    #[test]
    fn locals_cut_at_the_cap_after_the_sort() {
        let mut text = String::from("void big(void) {\n");
        for i in 0..250 {
            text.push_str(&format!("    int v{i} = {i};\n"));
        }
        text.push_str("}\n");
        let rows = scope_locals(&text, "c", 1);
        assert_eq!(rows.len(), 200);
        assert_eq!(rows.first().unwrap().name, "v0");
        assert_eq!(rows.last().unwrap().name, "v199");
    }
}
