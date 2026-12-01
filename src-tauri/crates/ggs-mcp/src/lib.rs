//! ggs-mcp (L1, module 16): the Model Context Protocol server behind `ggs --mcp
//! <folder>` (plan M4's AI bridge): the persistent symbol index — the nine
//! `project.ggs_*` volumes — and the Code Analysis engine served to AI assistants
//! over stdio. One process, one repository,
//! newline-delimited JSON-RPC 2.0 — the transport every MCP client (Claude Desktop,
//! Cline, Cursor, …) launches servers with. The protocol surface is deliberately the
//! small complete set: the `initialize` handshake, `ping`, `tools/list`, `tools/call`.
//!
//! Allowed dependencies: ggs-base, ggs-fs, ggs-git, ggs-index, ggs-analysis (§4.3 of
//! docs/architecture-restructure-plan.md). No tauri — headless by design; the entry
//! point stays in the app (`--mcp` dispatches to `ggs_mcp::run`), and the two page
//! commands (`mcp_log` / `mcp_tools`) are the app adapter's over this crate's
//! public halves. stderr is logs; stdout is protocol only.
//!
//! The tool surface is a progressive-disclosure ladder built for token economy: the
//! model must understand a project it cannot load without ever being handed a flood.
//! `project_overview` draws the whole picture in one bounded answer (totals, the
//! language and kind mixes, the top directories, the hub files and names, the heaviest
//! module edges, the dead-code count); `directory_tree` walks the folder hierarchy with
//! per-directory counts, ranked and capped per level; `file_outline` opens one file's
//! declarations (with the containers the flat listings never showed); `read_file`
//! serves explicit line windows. The point tools stay: `symbol_lookup`,
//! `symbol_references` (occurrence-narrowed like the app's own Find References),
//! `search_symbols`, `search_text`, `index_status`. The comprehension tools read the
//! volumes directly, no engine build behind them: `symbol_context` (one symbol
//! understood in one call — declaration, container, callers, callees, bases, derived,
//! members, body) and `file_dependencies` (one file's import edges resolved), plus the
//! module-17 reports that read the volumes the same way: `analysis_dead_code`,
//! `analysis_security`, `analysis_import_graph` and `analysis_import_cycles`. The
//! measured graphs stay engine-backed: `analysis_call_graph`, `analysis_call_path`,
//! `analysis_module_graph` and `analysis_metrics`. Every list-shaped tool speaks
//! the same paging contract: `limit` + `offset`, the exact total in the header, and a
//! trailer naming the continuation. stderr carries the one startup line; stdout is
//! protocol only.

#![recursion_limit = "256"]

mod binary;
mod p0;
pub mod protocol;

use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use std::collections::BinaryHeap;



use ggs_analysis::metrics::{filter_metric_rows, rows_for_file, MetricRow, MetricsFilter};
use ggs_analysis::modules::{
    module_overview_from_store, prepare_edge_detail_from_store, prepare_import_scan_plan,
    scan_edge_detail, scan_import_edges, ModuleEdge, ModuleEdgeTypes,
};
use ggs_analysis::security::{scan_file, Finding, Severity};
use ggs_analysis::{AnalysisData, Direction};
use ggs_analysis::index::AnalysisIndex;
use ggs_fs::walk_files;
use ggs_index::scan::build_text_matcher;
use ggs_index::search::{search_files_with_options, SearchOptions};
use ggs_index::symbols::index::{scan_references_bounded, SymbolIndex};
use ggs_index::symbols::relations::{
    relation_children, relation_graph_bounded, RelationGraphFilter, RelationKind, RelationNode,
};

/// The protocol revision we speak; a client asking for another is echoed its own (the
/// tool surface here is stable across the revisions clients ship today).
const PROTOCOL_VERSION: &str = "2025-06-18";
/// The hard ceiling every list tool's `limit` clamps to — an answer carries at most
/// the first 100 rows (the caller's pick, or the default), and paging (`offset`)
/// reaches deeper windows from the same bounded fold. One answer must never flood
/// the model's context, and the fold behind it must never hold a large workspace's
/// whole result set to show a page.
const LIST_LIMIT_MAX: u64 = 100;
/// Rows a list tool shows when the caller passes no `limit` (some tools override with
/// a default of their own where rows are heavy).
const LIST_LIMIT_DEFAULT: usize = 50;
/// `symbol_references`' default page: hit positions are cheap, but a common name has
/// thousands — the header still states the exact total.
const REFERENCES_LIMIT_DEFAULT: usize = 100;
/// `analysis_module_graph`'s default page: each edge also prints its top file pairs,
/// so an edge row costs several lines.
const MODULE_EDGES_LIMIT_DEFAULT: usize = 25;
/// Lines one `read_file` answer may carry, and the default window when the caller
/// gives no range — a first look's worth, not the whole file (token economy: the answer
/// says how to continue, and an explicit `startLine`/`endLine` window serves up to the
/// budget).
const READ_LINE_BUDGET: usize = 4000;
const READ_DEFAULT_LINES: usize = 400;
/// The largest file `read_file` serves whole — bigger ones belong to the app's viewers.
const MAX_READ_BYTES: usize = 2_000_000;
/// `project_overview`'s Top-N caps: the answer stays bounded by these on any workspace
/// size — top directories, hub files, hub names, heaviest module edges.
const OVERVIEW_DIRS: usize = 12;
const OVERVIEW_TOP: usize = 10;
const OVERVIEW_EDGES: usize = 8;
/// `directory_tree`: levels below `path`, and rows per level (subdirectories and files
/// each cap separately, the remainder named).
const DIR_DEFAULT_DEPTH: u64 = 1;
const DIR_MAX_DEPTH: u64 = 4;
const DIR_DEFAULT_TOP: usize = 15;
const DIR_MAX_TOP: u64 = 50;
/// `file_outline`'s default page — one file's declarations, a generated monster's
/// among them.
const OUTLINE_LIMIT_DEFAULT: usize = 200;
/// `symbol_context`'s ring cap per relation and per member list — the one-call
/// picture stays one answer, never a flood; `more` names the rest.
const CONTEXT_RING: usize = 12;
/// `file_dependencies`' resolved-edge cap — the sample names the rest.
const FILES_DEPS_LIMIT: usize = 40;

/// Past this size the call log is trimmed to its newest [`LOG_KEEP_BYTES`], so a
/// long-lived bridge cannot grow it without bound.
const LOG_ROTATE_BYTES: usize = 1_000_000;
const LOG_KEEP_BYTES: usize = 256_000;

pub struct McpServer {
    pub(crate) root: String,
    pub(crate) index: Arc<SymbolIndex>,
    pub(crate) analysis: Arc<AnalysisIndex>,
    /// Where this server appends its call log (JSON lines; the MCP page reads it).
    log_path: std::path::PathBuf,
}

impl McpServer {
    /// Build (or resume from `~/.ggs/index/`) the folder's symbol index and analysis,
    /// then serve.
    pub fn start(folder: &str) -> Result<McpServer, String> {
        let root = std::fs::canonicalize(folder)
            .map_err(|e| format!("{folder}: {e}"))?
            .display()
            .to_string()
            .trim_start_matches(r"\\?\")
            .to_owned();
        let index = Arc::new(SymbolIndex::new());
        // A server start is what the client is waiting on: every core, like an explicit
        // rebuild, not the background half-budget.
        index.build_blocking(None, &root, None)?;
        let analysis = Arc::new(AnalysisIndex::new());
        analysis.build_blocking(None, &root, None)?;
        Ok(McpServer {
            root,
            index,
            analysis,
            log_path: mcp_log_path(),
        })
    }

    /// A test seam: an index and analysis over homes the caller controls (never the
    /// developer's), and a call log the caller points at.
    #[cfg(test)]
    fn with_parts(
        root: &str,
        index: Arc<SymbolIndex>,
        analysis: Arc<AnalysisIndex>,
        log_path: std::path::PathBuf,
    ) -> McpServer {
        McpServer {
            root: root.to_owned(),
            index,
            analysis,
            log_path,
        }
    }

    /// One JSON line into the call log: the tool, the outcome, the duration, a brief of
    /// the arguments. Best-effort — a bridge whose log cannot be written still serves.
    fn log_call(&self, tool: &str, args: &Value, ok: bool, elapsed: std::time::Duration) {
        let mut brief = args.to_string();
        if brief.len() > 120 {
            // A byte cut can land inside a multi-byte character (a CJK path, an emoji in
            // any argument) — `truncate` panics on a non-boundary and the panic unwinds
            // out of `run`, killing the whole MCP server mid-session. Cut on a boundary.
            let mut cut = 120.min(brief.len());
            while !brief.is_char_boundary(cut) {
                cut -= 1;
            }
            brief.truncate(cut);
            brief.push('…');
        }
        append_log(
            &self.log_path,
            json!({
                "time": now_millis(),
                "tool": tool,
                "ok": ok,
                "ms": elapsed.as_millis() as u64,
                "args": brief,
            })
            .to_string(),
        );
    }

    /// Resolve a repo-relative path safely inside `self.root` (rejecting escapes).
    pub(crate) fn resolve_repo_path(&self, rel: &str) -> Result<std::path::PathBuf, String> {
        let root = std::path::Path::new(&self.root)
            .canonicalize()
            .map_err(|_| format!("The served folder '{}' is not readable.", self.root))?;
        let canonical = root
            .join(rel)
            .canonicalize()
            .map_err(|_| format!("No readable file at '{rel}'."))?;
        if !canonical.starts_with(&root) {
            return Err("The path escapes the served repository.".to_owned());
        }
        Ok(canonical)
    }

    /// The analysis behind the analysis tools, when it has landed.
    pub(crate) fn analysis_data(&self) -> Result<Arc<Mutex<AnalysisData>>, (i64, String)> {
        self.analysis
            .analysis(&self.root)
            .ok_or((-32603, "the analysis index is still building".to_owned()))
    }

    /// The symbol store behind the project volumes, for the store-backed tools: the
    /// same resumed index every symbol query serves from.
    pub(crate) fn with_store<R>(
        &self,
        query: impl FnOnce(&ggs_index::symbols::store::SymbolStore) -> R,
    ) -> Result<R, (i64, String)> {
        self.index
            .with_store(&self.root, query)
            .ok_or((-32603, "the symbol index is still building".to_owned()))
    }

    /// The volumes' file table as one snapshot — the store-backed reports' input.
    fn store_files(&self) -> Result<Vec<String>, (i64, String)> {
        self.with_store(|store| {
            store
                .files_with_counts()
                .into_iter()
                .map(|(path, _)| path)
                .collect::<Vec<_>>()
        })
    }

    /// One received line becomes at most one response line. Notifications (no `id`) and
    /// blank lines answer nothing; a broken line answers the JSON-RPC parse error.
    pub fn handle_line(&self, line: &str) -> Option<String> {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return None;
        }
        let message: Value = match serde_json::from_str(trimmed) {
            Ok(value) => value,
            Err(error) => {
                return Some(error_response(
                    Value::Null,
                    -32700,
                    &format!("parse error: {error}"),
                ))
            }
        };
        let id = message.get("id").cloned()?;
        let method = message
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let outcome = match method.as_str() {
            "initialize" => Ok(json!({
                "protocolVersion": message
                    .pointer("/params/protocolVersion")
                    .and_then(Value::as_str)
                    .unwrap_or(PROTOCOL_VERSION),
                "capabilities": {
                    "tools": { "listChanged": false },
                    "prompts": { "listChanged": false },
                    "resources": { "subscribe": false, "listChanged": false }
                },
                "serverInfo": { "name": "git-graph-studio", "version": env!("CARGO_PKG_VERSION") },
                "instructions": MCP_INSTRUCTIONS
            })),
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({ "tools": tool_catalogue() })),
            "tools/call" => self.call(message.get("params")),
            "prompts/list" => Ok(json!({ "prompts": protocol::prompts_catalogue() })),
            "prompts/get" => protocol::prompt_get(message.get("params")),
            "resources/list" => Ok(json!({ "resources": protocol::resources_catalogue() })),
            "resources/read" => self.resource_read(message.get("params")),
            other => Err((-32601, format!("method not found: {other}"))),
        };
        Some(match outcome {
            Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }).to_string(),
            Err((code, text)) => error_response(id, code, &text),
        })
    }

    fn call(&self, params: Option<&Value>) -> Result<Value, (i64, String)> {
        let name = params
            .and_then(|params| params.get("name"))
            .and_then(Value::as_str)
            .ok_or((-32602, "missing tool name".to_owned()))?;
        let args = params
            .and_then(|params| params.get("arguments"))
            .cloned()
            .unwrap_or_else(|| json!({}));
        let started = std::time::Instant::now();
        let outcome = match name {
            "project_overview" => self.tool_overview(),
            "directory_tree" => self.tool_directory_tree(&args),
            "file_outline" => self.tool_file_outline(&args),
            "symbol_lookup" => self.tool_lookup(&args),
            "symbol_references" => self.tool_references(&args),
            "search_symbols" => self.tool_search(&args),
            "read_file" => self.tool_read_file(&args),
            "search_text" => self.tool_search_text(&args),
            "index_status" => Ok(self.tool_status()),
            "index_refresh" => self.tool_index_refresh(&args),
            "symbol_rename" => self.tool_symbol_rename(&args),
            "compile_context" => self.tool_compile_context(&args),
            "symbol_context" => self.tool_symbol_context(&args),
            "symbol_relations" => self.tool_symbol_relations(&args),
            "file_dependencies" => self.tool_file_dependencies(&args),
            "analysis_call_graph" => self.tool_call_graph(&args),
            "analysis_call_path" => self.tool_call_path(&args),
            "analysis_module_graph" => self.tool_module_graph(&args),
            "analysis_module_edge_detail" => self.tool_module_edge_detail(&args),
            "analysis_metrics" => self.tool_metrics(&args),
            "analysis_dead_code" => self.tool_dead_code(&args),
            "analysis_security" => self.tool_security(&args),
            "analysis_import_graph" => self.tool_import_graph(&args),
            "analysis_import_cycles" => self.tool_import_cycles(&args),
            "git_status" => self.tool_git_status(),
            "git_log" => self.tool_git_log(&args),
            "git_diff_impact" => self.tool_git_diff_impact(&args),
            "git_blame_symbol" => self.tool_git_blame_symbol(&args),
            "git_commit_detail" => self.tool_git_commit_detail(&args),
            "can_log_summary" => self.tool_can_log_summary(&args),
            "can_signal_query" => self.tool_can_signal_query(&args),
            "dbc_lookup" => self.tool_dbc_lookup(&args),
            "elf_inspect" => self.tool_elf_inspect(&args),
            "elf_diff" => self.tool_elf_diff(&args),
            "dts_inspect" => self.tool_dts_inspect(&args),
            "dmp_summary" => self.tool_dmp_summary(&args),
            "csv_profile" => self.tool_csv_profile(&args),
            "ui_open_location" => self.tool_ui_open_location(&args),
            "ui_show_relation_graph" => self.tool_ui_show_relation_graph(&args),
            "ui_open_diff" => self.tool_ui_open_diff(&args),
            other => Err((-32602, format!("unknown tool: {other}"))),
        };
        self.log_call(name, &args, outcome.is_ok(), started.elapsed());
        // Tool failures are in-band (isError), protocol errors above are not — the MCP
        // convention a model can read and recover from.
        let text = outcome?;
        Ok(json!({ "content": [ { "type": "text", "text": text } ], "isError": false }))
    }

    pub(crate) fn arg_str(args: &Value, key: &str) -> Result<String, (i64, String)> {
        args.get(key)
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or((-32602, format!("missing string argument: {key}")))
    }

    /// The paging pair every list tool reads: `limit` clamped to the tool's default and
    /// the shared ceiling, `offset` from zero. Pages stay stable because every tool's
    /// row order is deterministic (path, then line — the index's own order).
    fn page_args(args: &Value, default_limit: usize) -> (usize, usize) {
        let limit = args
            .get("limit")
            .and_then(Value::as_u64)
            .unwrap_or(default_limit as u64)
            .clamp(1, LIST_LIMIT_MAX) as usize;
        let offset = args.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;
        (limit, offset)
    }

    /// The shared trailer when a page stops short of the total: the exact remainder and
    /// the one argument that reaches it.
    fn more_trailer(total: usize, offset: usize, shown: usize) -> String {
        format!(
            "{n}… +{remaining} more — repeat with offset = {next}",
            n = '\n',
            remaining = total - offset - shown,
            next = offset + shown
        )
    }

    fn tool_lookup(&self, args: &Value) -> Result<String, (i64, String)> {
        let name = Self::arg_str(args, "name")?;
        let defs = self.index.lookup(&self.root, &name).unwrap_or_default();
        Ok(match defs.as_slice() {
            [] => format!("No symbol named '{name}' is declared in the index."),
            defs => {
                let mut out = format!("{n} declaration(s) of '{name}':", n = defs.len());
                for def in defs {
                    // The container halves the guesswork a same-named fan-out leaves:
                    // "beta in Thing" is a different animal from plain "beta".
                    let container = def
                        .container
                        .as_deref()
                        .map(|c| format!(" in {c}"))
                        .unwrap_or_default();
                    out.push_str(&format!(
                        "{n}{kind} {name}{container} — {path}:{line}",
                        n = '\n',
                        kind = def.kind,
                        path = def.path,
                        line = def.line + 1
                    ));
                }
                out
            }
        })
    }

    fn tool_references(&self, args: &Value) -> Result<String, (i64, String)> {
        let name = Self::arg_str(args, "name")?;
        let prefix = args
            .get("pathPrefix")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .replace('\\', "/");
        let (limit, offset) = Self::page_args(args, REFERENCES_LIMIT_DEFAULT);
        let narrow = self.index.files_containing(&self.root, &name);
        // The scan stores only the first `offset + limit` hits (one page by the
        // ceiling) and counts the rest as they stream past: a common name on a huge
        // tree costs the page, never the whole match set. The prefix narrows inside
        // the scan, so a prefixed total stays exact and single-pass.
        let (files, total) =
            scan_references_bounded(&self.root, &name, narrow, offset + limit, &prefix)
                .map_err(|error| (-32603, format!("reference scan failed: {error}")))?;
        if total == 0 {
            return Ok(format!(
                "No whole-word occurrences of '{name}'{} in the workspace's code files.",
                if prefix.is_empty() {
                    String::new()
                } else {
                    format!(" under '{prefix}'")
                }
            ));
        }
        let scope = if prefix.is_empty() {
            String::new()
        } else {
            format!(" under '{prefix}'")
        };
        let mut out = format!("{total} occurrence(s) of '{name}'{scope}:");
        let mut shown = 0usize;
        let mut skipped = 0usize;
        'hits: for file in &files {
            for hit in &file.matches {
                if skipped < offset {
                    skipped += 1;
                    continue;
                }
                out.push_str(&format!(
                    "{n}{path}:{line}:{column}",
                    n = '\n',
                    path = file.path,
                    line = hit.line,
                    column = hit.column
                ));
                shown += 1;
                if shown >= limit {
                    break 'hits;
                }
            }
        }
        if offset + shown < total {
            out.push_str(&Self::more_trailer(total, offset, shown));
            if prefix.is_empty() {
                out.push_str(" — or narrow with pathPrefix");
            }
        }
        Ok(out)
    }

    /// `project_overview`: the whole project in one bounded answer — the ladder's entry
    /// rung. Whatever the workspace's size, the answer stays within the Top-N caps:
    /// totals, the language and kind mixes, the directories that carry the code, the
    /// hub files and names, the heaviest module edges — each line naming the tool that
    /// drills in next. An AI's cheapest path to the lay of the land.
    pub(crate) fn tool_overview(&self) -> Result<String, (i64, String)> {
        let status = self.index.status(&self.root);
        let files = self.index.files_with_counts(&self.root).unwrap_or_default();
        let mut out = format!(
            "{root}{n}index {state} — {files} indexed file(s), {symbols} symbol(s)",
            n = '\n',
            root = self.root,
            state = serde_json::to_string(&status.state).unwrap_or_default(),
            files = status.files,
            symbols = status.symbols
        );
        if files.is_empty() {
            out.push_str(
                "\nNo indexed source files — the directory and symbol tools answer \
                 empty until the index lands.",
            );
            return Ok(out);
        }
        // The language mix by file suffix, the kind mix from the store's kind bytes —
        // two of the cheapest aggregates the index serves.
        let mut by_suffix: HashMap<&str, usize> = HashMap::new();
        for (path, count) in &files {
            let suffix = path.rsplit_once('.').map(|(_, s)| s).unwrap_or("none");
            *by_suffix.entry(suffix).or_default() += count;
        }
        let mut langs: Vec<(&str, usize)> = by_suffix.into_iter().collect();
        langs.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
        let mix = |rows: Vec<(&str, usize)>| {
            rows.iter()
                .take(5)
                .map(|(name, count)| format!("{name} {count}"))
                .collect::<Vec<_>>()
                .join(" · ")
        };
        out.push_str(&format!(
            "{n}languages (symbols): {langs}",
            n = '\n',
            langs = mix(langs)
        ));
        let kinds = self.index.kind_counts(&self.root).unwrap_or_default();
        out.push_str(&format!(
            "{n}kinds: {kinds}",
            n = '\n',
            kinds = kinds
                .iter()
                .map(|(kind, count)| format!("{kind} {count}"))
                .collect::<Vec<_>>()
                .join(" · ")
        ));
        // Top directories by the symbols inside (first path segment; "(root)" for the
        // files directly under the workspace root).
        let mut dirs: HashMap<&str, (usize, usize)> = HashMap::new();
        for (path, count) in &files {
            let dir = path.split_once('/').map(|(d, _)| d).unwrap_or("(root)");
            let entry = dirs.entry(dir).or_default();
            entry.0 += 1;
            entry.1 += count;
        }
        let mut dir_rows: Vec<(&str, (usize, usize))> = dirs.into_iter().collect();
        dir_rows.sort_by(|a, b| b.1 .1.cmp(&a.1 .1).then_with(|| a.0.cmp(b.0)));
        out.push_str("\ntop directories by symbols (directory_tree drills in):");
        for (dir, (file_count, symbols)) in dir_rows.iter().take(OVERVIEW_DIRS) {
            out.push_str(&format!(
                "{n}  {dir} — {files} file(s), {symbols} symbol(s)",
                n = '\n',
                files = file_count
            ));
        }
        // The hub files: where the declarations concentrate.
        let mut hub_files: Vec<&(String, usize)> = files.iter().collect();
        hub_files.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        out.push_str("\nhub files by declarations (file_outline opens one):");
        for (path, count) in hub_files.iter().take(OVERVIEW_TOP) {
            out.push_str(&format!("{n}  {path} — {count} symbol(s)", n = '\n'));
        }
        // The hub names: what the codebase keeps spelling — the overview's proxy for
        // "important", straight from the occurrence lists.
        let hub_names = self
            .index
            .top_names_by_refs(&self.root, OVERVIEW_TOP)
            .unwrap_or_default();
        if !hub_names.is_empty() {
            out.push_str(
                "\nhub names by files containing them (symbol_references lists every site):",
            );
            for (name, count) in &hub_names {
                out.push_str(&format!("{n}  {name} — {count} file(s)", n = '\n'));
            }
        }
        // The module graph half: read directly from the nine-volume symbol store —
        // zero AnalysisData build and zero full-store cloning behind it.
        match self.with_store(|store| {
            module_overview_from_store(store, None, 0, &[], ModuleEdgeTypes::default(), None)
        }) {
            Err(_) => {
                out.push_str("\nmodule graph: symbol index is still building")
            }
            Ok(overview) => {
                if overview.edges.is_empty() {
                    out.push_str("\nmodule graph: no cross-module dependencies");
                } else {
                    out.push_str(&format!(
                        "{n}module graph: {modules} module(s), {edges} edge(s), {cycles} cycle(s) — heaviest edges (analysis_module_graph lists all):",
                        n = '\n',
                        modules = overview.nodes.len(),
                        edges = overview.edges.len(),
                        cycles = overview.cycles.len()
                    ));
                    for edge in overview.edges.iter().take(OVERVIEW_EDGES) {
                        let cyc = if edge.is_cycle { " [cycle]" } else { "" };
                        out.push_str(&format!(
                            "{n}  {from} → {to}  weight {weight} ({pairs} file pair(s)){cyc}",
                            n = '\n',
                            from = edge.from,
                            to = edge.to,
                            weight = edge.weight,
                            pairs = edge.file_pairs
                        ));
                    }
                }
            }
        }
        // The dead-code candidates read the project volumes' store — no analysis build
        // behind the count.
        match self.with_store(|store| {
            let catalogue = ggs_analysis::deadcode::dead_catalogue(store);
            ggs_analysis::deadcode::dead_count(&self.root, &catalogue, false)
        }) {
            Ok(dead) => out.push_str(&format!(
                "{n}dead code: {dead} candidate(s) (analysis_dead_code lists them)",
                n = '\n'
            )),
            Err(_) => out.push_str("\ndead code: the symbol index is still building"),
        }
        out.push_str(
            "\ndrill down: directory_tree(path, depth) → file_outline(path) → read_file(path, startLine)",
        );
        Ok(out)
    }

    /// `directory_tree`: the folder hierarchy with per-directory counts — the ladder's
    /// second rung. Subdirectories rank by the symbols in their subtree, files by their
    /// declarations; each level caps at `top` rows and names the remainder, so the
    /// answer's size is the caller's choice, never the workspace's.
    fn tool_directory_tree(&self, args: &Value) -> Result<String, (i64, String)> {
        let asked = args
            .get("path")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .replace('\\', "/");
        let depth = args
            .get("depth")
            .and_then(Value::as_u64)
            .unwrap_or(DIR_DEFAULT_DEPTH)
            .clamp(1, DIR_MAX_DEPTH) as usize;
        let top = args
            .get("top")
            .and_then(Value::as_u64)
            .unwrap_or(DIR_DEFAULT_TOP as u64)
            .clamp(1, DIR_MAX_TOP) as usize;
        // A directory prefix ends in '/' (the root's is "") — a bare "src" must not
        // half-match "src-extra.rs".
        let prefix = if asked.is_empty() {
            String::new()
        } else {
            format!("{}/", asked.trim_end_matches('/'))
        };
        let files = self.index.files_with_counts(&self.root).unwrap_or_default();
        let scoped: Vec<&(String, usize)> = files
            .iter()
            .filter(|(path, _)| path.starts_with(&prefix))
            .collect();
        if scoped.is_empty() {
            return Ok(format!("The index has no files under '{prefix}'."));
        }
        let symbols: usize = scoped.iter().map(|(_, count)| count).sum();
        let label = if prefix.is_empty() {
            "(root)".to_owned()
        } else {
            prefix.trim_end_matches('/').to_owned()
        };
        let mut out = format!("{label} — {} file(s), {symbols} symbol(s):", scoped.len());
        render_dir_level(&mut out, &scoped, &prefix, depth, top, "");
        Ok(out)
    }

    /// `file_outline`: one file's declarations — kind, name, 1-based line, how many
    /// files reference the name, and the container (a method's class) the index has
    /// always carried but the flat listings never showed. Bounded by its own page.
    fn tool_file_outline(&self, args: &Value) -> Result<String, (i64, String)> {
        let path = Self::arg_str(args, "path")?.replace('\\', "/");
        let (limit, offset) = Self::page_args(args, OUTLINE_LIMIT_DEFAULT);
        let Some(rows) = self.index.file_symbols(&self.root, &path) else {
            return Ok(format!(
                "The index has no file at '{path}' — directory_tree lists what is there."
            ));
        };
        if rows.is_empty() {
            return Ok(format!("{path} declares no symbols the parsers recognize."));
        }
        let mut out = format!("{path} — {} symbol(s):", rows.len());
        let mut shown = 0usize;
        for row in rows.iter().skip(offset) {
            if shown >= limit {
                break;
            }
            let container = row
                .container
                .as_deref()
                .map(|c| format!("  in {c}"))
                .unwrap_or_default();
            out.push_str(&format!(
                "{n}  {kind} {name}  line {line}{container}  refs {refs}",
                n = '\n',
                kind = row.kind,
                name = row.name,
                line = row.line + 1,
                refs = row.refs
            ));
            shown += 1;
        }
        if offset + shown < rows.len() {
            out.push_str(&Self::more_trailer(rows.len(), offset, shown));
        }
        Ok(out)
    }

    fn tool_search(&self, args: &Value) -> Result<String, (i64, String)> {
        let raw_query = Self::arg_str(args, "query")?;
        let query = raw_query.to_lowercase();
        let kind = args
            .get("kind")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .filter(|kind| !kind.is_empty());
        let (limit, offset) = Self::page_args(args, LIST_LIMIT_DEFAULT);
        // Preserve exact index-order top-100 paging for plain substring queries, while
        // routing camelCase/multi-token/abbreviation queries (or empty substring matches)
        // through fragment-based symbol matching.
        let has_mixed_case = raw_query.chars().any(|c| c.is_ascii_uppercase())
            && raw_query.chars().any(|c| c.is_ascii_lowercase());
        let has_separators = raw_query.contains(' ') || raw_query.contains('_');
        let fetched = if has_mixed_case || has_separators {
            self.index
                .matching_fragments(&self.root, &raw_query, LIST_LIMIT_MAX as usize)
                .unwrap_or_default()
        } else {
            let plain = self
                .index
                .matching(&self.root, &query, LIST_LIMIT_MAX as usize)
                .unwrap_or_default();
            if plain.is_empty() {
                self.index
                    .matching_fragments(&self.root, &raw_query, LIST_LIMIT_MAX as usize)
                    .unwrap_or_default()
            } else {
                plain
            }
        };
        let filtered: Vec<_> = fetched
            .iter()
            .filter(|symbol| kind.as_deref().is_none_or(|want| symbol.kind == want))
            .collect();
        let hits: Vec<_> = filtered.iter().skip(offset).take(limit).collect();
        if hits.is_empty() {
            let kind_note = kind
                .as_deref()
                .map(|kind| format!(" of kind '{kind}'"))
                .unwrap_or_default();
            if offset >= filtered.len() && fetched.len() == LIST_LIMIT_MAX as usize {
                return Ok(format!(
                    "The top-{max} window holds no page at offset {offset} for '{query}'{kind_note} — narrow the query.",
                    max = LIST_LIMIT_MAX
                ));
            }
            return Ok(format!("No symbol name contains '{query}'{kind_note}."));
        }
        let count = if fetched.len() == LIST_LIMIT_MAX as usize {
            format!("{}+", filtered.len())
        } else {
            filtered.len().to_string()
        };
        let mut out = format!("{count} symbol(s) matching '{query}':");
        for hit in &hits {
            out.push_str(&format!(
                "{n}{kind} {hit_name} — {path}:{line}",
                n = '\n',
                kind = hit.kind,
                hit_name = hit.name,
                path = hit.path,
                line = hit.line + 1
            ));
        }
        if offset + hits.len() < filtered.len() {
            out.push_str(&Self::more_trailer(filtered.len(), offset, hits.len()));
        }
        Ok(out)
    }

    pub(crate) fn tool_status(&self) -> String {
        let status = self.index.status(&self.root);
        let dir = ggs_index::symbols::store::SymbolStore::index_dir(
            &self.root,
            &ggs_base::paths::ggs_home(),
        );
        format!(
            "root {root}{n}state {state}{n}indexed files {files}{n}symbols {symbols}{n}index: {dir}",
            root = self.root,
            n = '\n',
            state = serde_json::to_string(&status.state).unwrap_or_default(),
            files = status.files,
            symbols = status.symbols,
            dir = dir.display()
        )
    }

    /// `read_file`: one repository file's text, optionally a line window (1-based,
    /// inclusive). Failures stay in-band — a model can read the answer and recover. The
    /// path may never leave the served repository.
    fn tool_read_file(&self, args: &Value) -> Result<String, (i64, String)> {
        let path = Self::arg_str(args, "path")?.replace('\\', "/");
        let start = args
            .get("startLine")
            .and_then(Value::as_u64)
            .unwrap_or(1)
            .max(1) as usize;
        let end = args
            .get("endLine")
            .and_then(Value::as_u64)
            .map(|v| v.max(1) as usize);
        // Token economy: a read without any line range takes a look, not the whole
        // file — the default window is the first look's worth, and the answer says how
        // to continue. An explicit startLine (open-ended) or window still serves up to
        // READ_LINE_BUDGET.
        let no_range = end.is_none() && args.get("startLine").is_none();
        let window_cap = if no_range {
            READ_DEFAULT_LINES
        } else {
            READ_LINE_BUDGET
        };
        let Ok(root) = std::path::Path::new(&self.root).canonicalize() else {
            return Ok(format!(
                "The served folder '{}' is not readable.",
                self.root
            ));
        };
        let Ok(canonical) = root.join(&path).canonicalize() else {
            return Ok(format!("No readable file at '{path}'."));
        };
        if !canonical.starts_with(&root) {
            return Ok("The path escapes the served repository.".to_owned());
        }
        let Ok(bytes) = std::fs::read(&canonical) else {
            return Ok(format!("No readable file at '{path}'."));
        };
        if bytes.len() > MAX_READ_BYTES {
            return Ok(format!(
                "{path} is {} bytes; read_file serves files up to {MAX_READ_BYTES} — use search_text to locate passages, or the app's viewers",
                bytes.len()
            ));
        }
        // A binary blob is not a text read: git's own heuristic (a NUL within the leading
        // window) decides. Lossy-decoding it would feed the model megabytes of U+FFFD —
        // a structured refusal instead.
        let window = &bytes[..bytes.len().min(8000)];
        if window.contains(&0) {
            return Ok(format!(
                "{path} is a binary file ({n} bytes); read_file serves text only — use search_text to locate passages, or the app's hex viewer",
                n = bytes.len()
            ));
        }
        let text = String::from_utf8_lossy(&bytes);
        let lines: Vec<&str> = text.split('\n').collect();
        if lines.is_empty() {
            return Ok(format!("{path} — empty file."));
        }
        let total = lines.len();
        let begin = start.clamp(1, total);
        let stop = end.unwrap_or(total).clamp(begin, total);
        let window: Vec<&str> = lines[begin - 1..stop]
            .iter()
            .copied()
            .take(window_cap)
            .collect();
        let last = begin + window.len() - 1;
        let mut out = format!("{path} — lines {begin}–{last} of {total}:");
        for line in &window {
            out.push('\n');
            out.push_str(line.trim_end_matches('\r'));
        }
        // The window was cut short by the cap (not by the caller's own endLine): say
        // so, and where to continue.
        if last < stop {
            out.push_str(&format!(
                "{n}… truncated — {last} of {total} lines shown; continue with startLine = {}",
                last + 1,
                n = '\n'
            ));
        }
        Ok(out)
    }

    /// `search_text`: workspace text search supporting literal or PCRE regex patterns,
    /// case/word matching, comment/string filtering, one-per-line, invert-match, and
    /// context lines — paged like every list tool.
    fn tool_search_text(&self, args: &Value) -> Result<String, (i64, String)> {
        let query = Self::arg_str(args, "query")?;
        let prefix = args
            .get("path")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .replace('\\', "/");
        let is_regex = args.get("isRegex").and_then(Value::as_bool).unwrap_or(false);
        let case_sensitive = args
            .get("caseSensitive")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let word_only = args.get("wordOnly").and_then(Value::as_bool).unwrap_or(false);
        let skip_comments = args
            .get("skipComments")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let only_comments = args
            .get("onlyComments")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let one_per_line = args
            .get("onePerLine")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let invert_match = args
            .get("invertMatch")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let context_lines = args
            .get("contextLines")
            .and_then(Value::as_u64)
            .unwrap_or(0)
            .min(5) as usize;
        let (limit, offset) = Self::page_args(args, LIST_LIMIT_DEFAULT);
        let files: Vec<String> = walk_files(&self.root)
            .into_iter()
            .filter(|file| prefix.is_empty() || file.starts_with(&prefix))
            .collect();
        let matcher = build_text_matcher(&query, is_regex, case_sensitive, word_only)
            .map_err(|error| (-32603, format!("search failed: {error}")))?;
        let opts = SearchOptions {
            is_regex,
            case_sensitive,
            word_only,
            skip_comments,
            only_comments,
            one_per_line,
            invert_match,
            context_lines,
        };
        let mut window: Vec<(String, usize, String)> = Vec::new(); // (path, line, text)
        let mut skipped = 0usize;
        let mut total = 0usize;
        let outcome = search_files_with_options(
            &files,
            &self.root,
            &matcher,
            &opts,
            |batch| {
                for file in batch {
                    for hit in file.matches {
                        total += 1;
                        if skipped < offset {
                            skipped += 1;
                            continue;
                        }
                        if window.len() < limit {
                            window.push((file.path.clone(), hit.line, hit.text));
                        }
                    }
                }
            },
            || false,
        );
        let (scanned, truncated, _) = outcome;
        if total == 0 {
            return Ok(format!(
                "No occurrences of '{query}' in {scanned} scanned file(s)."
            ));
        }
        let mut out = format!("{total} occurrence(s) of '{query}' in {scanned} scanned file(s):");
        for (path, line, text) in &window {
            out.push_str(&format!(
                "{n}{path}:{line}: {text}",
                n = '\n',
                path = path,
                line = line,
                text = text.trim_end_matches('\r')
            ));
        }
        if offset + window.len() < total {
            out.push_str(&Self::more_trailer(total, offset, window.len()));
        }
        let _ = truncated;
        Ok(out)
    }

    /* ---------- The module-17 analysis tools ---------- */

    fn tool_module_graph(&self, args: &Value) -> Result<String, (i64, String)> {
        let module = args
            .get("module")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let scope = args
            .get("scope")
            .and_then(Value::as_str)
            .map(|s| s.replace('\\', "/"));
        let depth = args
            .get("depth")
            .and_then(Value::as_u64)
            .unwrap_or(0)
            .min(3) as u8;
        let edge_types = args
            .get("edgeTypes")
            .and_then(|v| serde_json::from_value::<ModuleEdgeTypes>(v.clone()).ok())
            .unwrap_or_default();
        let (limit, offset) = Self::page_args(args, MODULE_EDGES_LIMIT_DEFAULT);
        let import_edges = if edge_types.imports {
            let plan = self.with_store(|store| {
                prepare_import_scan_plan(store, scope.as_deref(), &[])
            })?;
            Some(scan_import_edges(&self.root, &plan))
        } else {
            None
        };
        let overview = self.with_store(|store| {
            module_overview_from_store(
                store,
                scope.as_deref(),
                depth,
                &[],
                edge_types,
                import_edges.as_deref(),
            )
        })?;
        if overview.edges.is_empty() {
            return Ok("No cross-module dependencies in the symbol index.".to_owned());
        }
        let edges: Vec<&ModuleEdge> = overview
            .edges
            .iter()
            .filter(|edge| {
                module
                    .as_deref()
                    .is_none_or(|want| edge.from == want || edge.to == want)
            })
            .collect();
        let mut out = format!(
            "{modules} module(s), {cycles} cycle(s); {shown} of {total} module edge(s):",
            modules = overview.nodes.len(),
            cycles = overview.cycles.len(),
            shown = edges.len().min(offset + limit).saturating_sub(offset),
            total = edges.len()
        );
        let mut shown = 0usize;
        for edge in edges.iter().skip(offset) {
            if shown >= limit {
                break;
            }
            let cyc = if edge.is_cycle { " [cycle]" } else { "" };
            let syms = if edge.top_symbols.is_empty() {
                String::new()
            } else {
                format!("  [{}]", edge.top_symbols.join(", "))
            };
            out.push_str(&format!(
                "{n}{from} → {to}  weight {weight} ({files} file pair(s)){cyc}{syms}",
                n = '\n',
                from = edge.from,
                to = edge.to,
                weight = edge.weight,
                files = edge.file_pairs
            ));
            shown += 1;
        }
        if offset + shown < edges.len() {
            out.push_str(&Self::more_trailer(edges.len(), offset, shown));
        }
        Ok(out)
    }

    /// `analysis_module_edge_detail`: exact imports and call sites behind one module
    /// edge `from → to`, backed by the nine-volume store without cloning it.
    fn tool_module_edge_detail(&self, args: &Value) -> Result<String, (i64, String)> {
        let from = Self::arg_str(args, "from")?;
        let to = Self::arg_str(args, "to")?;
        let scope = args
            .get("scope")
            .and_then(Value::as_str)
            .map(|s| s.replace('\\', "/"));
        let depth = args
            .get("depth")
            .and_then(Value::as_u64)
            .unwrap_or(0)
            .min(3) as u8;
        let plan = self.with_store(|store| {
            prepare_edge_detail_from_store(store, &from, &to, scope.as_deref(), depth, &[])
        })?;
        let detail = scan_edge_detail(&self.root, &plan);
        let mut out = format!(
            "{from} → {to} ({scanned} file(s) scanned, {imps} import(s), {pairs} file pair(s)):",
            scanned = detail.scanned_files,
            imps = detail.imports.len(),
            pairs = detail.file_pairs.len()
        );
        if !detail.imports.is_empty() {
            out.push_str("\nimports:");
            for imp in detail.imports.iter().take(30) {
                out.push_str(&format!(
                    "\n  {} → {}  (\"{}\")",
                    imp.from_file, imp.to_file, imp.specifier
                ));
            }
        }
        if !detail.file_pairs.is_empty() {
            out.push_str("\ncall sites:");
            for pair in detail.file_pairs.iter().take(20) {
                out.push_str(&format!(
                    "\n  {} → {}  [{}]",
                    pair.from_file,
                    pair.to_file,
                    pair.symbols.join(", ")
                ));
                for site in pair.sites.iter().take(8) {
                    let label = match &site.receiver {
                        Some(r) => format!("{r}.{}", site.symbol),
                        None => site.symbol.clone(),
                    };
                    out.push_str(&format!(
                        "\n    {label}  at {}:{}",
                        pair.from_file,
                        site.line + 1
                    ));
                }
            }
        }
        if detail.imports.is_empty() && detail.file_pairs.is_empty() {
            out.push_str("\nNo concrete import or call sites found on this edge.");
        }
        Ok(out)
    }

    /// `symbol_relations`: query any of the 13 Relation Graph directions over the
    /// nine-volume store, optionally expanding multi-level BFS graphs (`maxDepth > 1`)
    /// with cycle detection and symbol/macro/path exclusion filters.
    fn tool_symbol_relations(&self, args: &Value) -> Result<String, (i64, String)> {
        let name = Self::arg_str(args, "name")?;
        let direction_str = args
            .get("direction")
            .and_then(Value::as_str)
            .unwrap_or("callers");
        let kind = RelationKind::parse(direction_str).map_err(|err| (-32602, err))?;
        let asked_path = args
            .get("path")
            .and_then(Value::as_str)
            .map(|p| p.replace('\\', "/"));
        let asked_line = args
            .get("line")
            .and_then(Value::as_u64)
            .map(|l| l.saturating_sub(1) as usize);
        let max_depth = args
            .get("maxDepth")
            .and_then(Value::as_u64)
            .unwrap_or(1)
            .clamp(1, 4) as usize;
        let exclude_macros = args
            .get("excludeMacros")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let exclude_symbols: Vec<String> = args
            .get("excludeSymbols")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().filter_map(Value::as_str).map(str::to_owned).collect())
            .unwrap_or_default();
        let exclude_paths: Vec<String> = args
            .get("excludePaths")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().filter_map(Value::as_str).map(|p| p.replace('\\', "/")).collect())
            .unwrap_or_default();
        let has_filter = exclude_macros || !exclude_symbols.is_empty() || !exclude_paths.is_empty();
        let (limit, offset) = Self::page_args(args, LIST_LIMIT_DEFAULT);
        self.with_store(|store| {
            let mut defs = store.lookup(&name);
            if let Some(wanted) = &asked_path {
                defs.retain(|d| d.path == *wanted);
            }
            let (subj_path, subj_line) = if let Some(def) = defs.first() {
                (def.path.clone(), asked_line.unwrap_or(def.line))
            } else {
                (asked_path.unwrap_or_default(), asked_line.unwrap_or(0))
            };
            if max_depth > 1 || has_filter {
                let filter = RelationGraphFilter {
                    exclude_symbols,
                    exclude_macros,
                    exclude_paths,
                };
                let graph = match relation_graph_bounded(
                    &self.root,
                    store,
                    None,
                    &name,
                    &subj_path,
                    subj_line,
                    kind,
                    max_depth,
                    &filter,
                ) {
                    Ok(g) => g,
                    Err(e) => return format!("Relation query failed: {e}"),
                };
                if graph.entries.is_empty() {
                    return format!("No {direction_str} relations found for '{name}'.");
                }
                let total = graph.entries.len();
                let cycles_note = if graph.cycles_detected > 0 {
                    format!(", {} cycle(s) detected", graph.cycles_detected)
                } else {
                    String::new()
                };
                let mut out = format!(
                    "{total}{trunc} {direction_str} relation(s) for '{name}' (depth ≤ {max_depth}{cycles_note}):",
                    trunc = if graph.truncated { "+" } else { "" }
                );
                let mut shown = 0usize;
                for entry in graph.entries.iter().skip(offset).take(limit) {
                    let node = &entry.node;
                    let container = node
                        .container
                        .as_deref()
                        .map(|c| format!("{c}.")) 
                        .unwrap_or_default();
                    let count = if node.edge_count > 1 {
                        format!(", {} site(s)", node.edge_count)
                    } else {
                        String::new()
                    };
                    out.push_str(&format!(
                        "\n  [d={depth}] {kind} {container}{name} — {path}:{line}  ({edge_kind} at {epath}:{eline}{count})",
                        depth = entry.depth,
                        kind = node.kind,
                        name = node.name,
                        path = node.path,
                        line = node.line + 1,
                        edge_kind = node.edge_kind,
                        epath = node.edge_path,
                        eline = node.edge_line + 1
                    ));
                    shown += 1;
                }
                if offset + shown < total {
                    out.push_str(&Self::more_trailer(total, offset, shown));
                }
                return out;
            }
            let answer = match relation_children(&self.root, store, &name, &subj_path, subj_line, kind) {
                Ok(a) => a,
                Err(e) => return format!("Relation query failed: {e}"),
            };
            if answer.nodes.is_empty() {
                return format!("No {direction_str} relations found for '{name}'.");
            }
            let total = answer.nodes.len();
            let mut out = format!(
                "{total}{trunc} {direction_str} relation(s) for '{name}':",
                trunc = if answer.truncated { "+" } else { "" }
            );
            let mut shown = 0usize;
            for node in answer.nodes.iter().skip(offset).take(limit) {
                let container = node
                    .container
                    .as_deref()
                    .map(|c| format!("{c}.")) 
                    .unwrap_or_default();
                let count = if node.edge_count > 1 {
                    format!(", {} site(s)", node.edge_count)
                } else {
                    String::new()
                };
                out.push_str(&format!(
                    "\n  {kind} {container}{name} — {path}:{line}  ({edge_kind} at {epath}:{eline}{count})",
                    kind = node.kind,
                    name = node.name,
                    path = node.path,
                    line = node.line + 1,
                    edge_kind = node.edge_kind,
                    epath = node.edge_path,
                    eline = node.edge_line + 1
                ));
                shown += 1;
            }
            if offset + shown < total {
                out.push_str(&Self::more_trailer(total, offset, shown));
            }
            out
        })
    }

    /// `git_status`: concise branch and working-tree status (read-only, bounded).
    pub(crate) fn tool_git_status(&self) -> Result<String, (i64, String)> {
        let output = ggs_git::locate::git_command()
            .args(["-C", &self.root, "status", "--short", "-b"])
            .output()
            .map_err(|e| (-32603, format!("git status failed: {e}")))?;
        if !output.status.success() {
            let err = String::from_utf8_lossy(&output.stderr);
            return Ok(format!("Not a git repository or git status failed: {}", err.trim()));
        }
        let text = String::from_utf8_lossy(&output.stdout);
        let lines: Vec<&str> = text.lines().collect();
        let cap = 200usize;
        let mut out = lines.iter().take(cap).copied().collect::<Vec<_>>().join("\n");
        if lines.len() > cap {
            out.push_str(&format!("\n… +{} more path(s)", lines.len() - cap));
        }
        Ok(out)
    }

    /// `git_log`: recent commits (read-only, bounded, optional path filter).
    fn tool_git_log(&self, args: &Value) -> Result<String, (i64, String)> {
        let limit = args
            .get("limit")
            .and_then(Value::as_u64)
            .unwrap_or(15)
            .clamp(1, 50);
        let path = args
            .get("path")
            .and_then(Value::as_str)
            .map(|p| p.replace('\\', "/")) 
            .filter(|p| !p.is_empty());
        let mut cmd = ggs_git::locate::git_command();
        cmd.args([
            "-C",
            &self.root,
            "log",
            &format!("-n{limit}"),
            "--date=short",
            "--pretty=format:%h %ad %an — %s",
        ]);
        if let Some(p) = &path {
            cmd.arg("--").arg(p);
        }
        let output = cmd
            .output()
            .map_err(|e| (-32603, format!("git log failed: {e}")))?;
        if !output.status.success() {
            let err = String::from_utf8_lossy(&output.stderr);
            return Ok(format!("git log failed: {}", err.trim()));
        }
        let text = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        if text.is_empty() {
            Ok("No commits found.".to_owned())
        } else {
            Ok(text)
        }
    }

    fn tool_call_graph(&self, args: &Value) -> Result<String, (i64, String)> {
        let name = Self::arg_str(args, "name")?;
        let direction = match args.get("direction").and_then(Value::as_str) {
            Some("callers") => Direction::Callers,
            _ => Direction::Callees,
        };
        let depth = args
            .get("maxDepth")
            .and_then(Value::as_u64)
            .unwrap_or(2)
            .clamp(1, 6) as u32;
        let data = self.analysis_data()?;
        let data = data.lock().unwrap();
        let graph = data.call_graph(&name, None, direction, depth);
        if graph.nodes.is_empty() {
            return Ok(format!("No symbol named '{name}' is in the analysis."));
        }
        // A walk is not a flat list — there is no offset to page. `limit` bounds the
        // node and edge lists (the header keeps the true counts), and maxDepth remains
        // the real lever when a hub function's neighbourhood outruns the cap.
        let limit = args
            .get("limit")
            .and_then(Value::as_u64)
            .unwrap_or(LIST_LIMIT_MAX)
            .clamp(1, LIST_LIMIT_MAX) as usize;
        let cut_note = |out: &mut String, what: &str, total: usize, shown: usize| {
            if shown < total {
                out.push_str(&format!(
                        "{n}… +{more} more {what} — narrow with maxDepth, or raise limit (cap {LIST_LIMIT_MAX})",
                        n = '\n',
                        more = total - shown
                    ));
            }
        };
        let mut out = format!(
            "{n} node(s) around '{name}' ({direction}, depth ≤ {depth}), {edges} edge(s):",
            n = graph.nodes.len(),
            direction = match direction {
                Direction::Callers => "callers",
                Direction::Callees => "callees",
            },
            edges = graph.edges.len(),
            depth = depth
        );
        let mut shown = 0usize;
        for node in graph.nodes.iter().take(limit) {
            let container = node
                .container
                .as_deref()
                .map(|c| format!("{c}."))
                .unwrap_or_default();
            out.push_str(&format!(
                "{n}depth {depth}  {kind} {container}{name} — {path}:{line}  (complexity {complexity})",
                n = '\n',
                depth = node.depth,
                kind = node.kind,
                name = node.name,
                path = node.path,
                line = node.line + 1,
                complexity = node.complexity
            ));
            shown += 1;
        }
        cut_note(&mut out, "node(s)", graph.nodes.len(), shown);
        let mut shown = 0usize;
        for edge in graph.edges.iter().take(limit) {
            out.push_str(&format!(
                "{n}{from_name} → {to_name}  at {path}:{line}",
                n = '\n',
                from_name = edge.from.name,
                to_name = edge.to.name,
                path = edge.call_path,
                line = edge.call_line + 1
            ));
            shown += 1;
        }
        cut_note(&mut out, "edge(s)", graph.edges.len(), shown);
        Ok(out)
    }

    fn tool_call_path(&self, args: &Value) -> Result<String, (i64, String)> {
        let from = Self::arg_str(args, "from")?;
        let to = Self::arg_str(args, "to")?;
        let data = self.analysis_data()?;
        let data = data.lock().unwrap();
        match data.call_path(&from, &to) {
            None => Ok(format!("No call chain leads from '{from}' to '{to}'.")),
            Some(chain) => {
                let mut out = format!(
                    "A shortest chain from '{from}' to '{to}' ({n} step(s)):",
                    n = chain.len().saturating_sub(1)
                );
                for node in &chain {
                    out.push_str(&format!(
                        "{n}{kind} {name} — {path}:{line}",
                        n = '\n',
                        kind = node.kind,
                        name = node.name,
                        path = node.path,
                        line = node.line + 1
                    ));
                }
                Ok(out)
            }
        }
    }

    fn tool_metrics(&self, args: &Value) -> Result<String, (i64, String)> {
        let limit = args
            .get("limit")
            .and_then(Value::as_u64)
            .unwrap_or(20)
            .clamp(1, LIST_LIMIT_MAX) as usize;
        let prefix = args
            .get("path")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .replace('\\', "/");
        let filter = MetricsFilter {
            min_complexity: args.get("minComplexity").and_then(Value::as_u64).map(|v| v as u32),
            max_complexity: args.get("maxComplexity").and_then(Value::as_u64).map(|v| v as u32),
            min_cognitive: args.get("minCognitive").and_then(Value::as_u64).map(|v| v as u32),
            max_cognitive: args.get("maxCognitive").and_then(Value::as_u64).map(|v| v as u32),
            min_nesting: args.get("minNesting").and_then(Value::as_u64).map(|v| v as u32),
            min_lines: args.get("minLines").and_then(Value::as_u64).map(|v| v as usize),
            min_params: args.get("minParams").and_then(Value::as_u64).map(|v| v as usize),
            min_refs: args.get("minRefs").and_then(Value::as_u64).map(|v| v as usize),
            min_mi: args.get("minMi").and_then(Value::as_u64).map(|v| v as u32),
            max_mi: args.get("maxMi").and_then(Value::as_u64).map(|v| v as u32),
            kind: args.get("kind").and_then(Value::as_str).map(str::to_owned),
            path_prefix: (!prefix.is_empty()).then(|| prefix.clone()),
            ..Default::default()
        };
        let _ = self.index.ensure_blocking(None, &self.root);
        let refs_of = |name: &str| self.index.ref_count(&self.root, name).unwrap_or(0);
        let data = self.analysis_data()?;
        // The answer is the ranked top `limit` — selected while the files stream, one
        // file's rows in memory at a time (enriched by the big-code-analysis engine as
        // each file passes). The whole workspace's rows are never materialized to
        // rank them: a min-heap of the worst survivors does the selection.
        let rows = {
            let data = data.lock().unwrap();
            let mut best = TopRows::new(limit);
            for file in data.files() {
                if !prefix.is_empty() && !file.path.starts_with(&prefix) {
                    continue;
                }
                let mut rows = rows_for_file(&data, file, &refs_of);
                let ext = file.path.rsplit_once('.').map(|(_, e)| e).unwrap_or("");
                if let Ok(text) =
                    std::fs::read_to_string(std::path::Path::new(data.root()).join(&file.path))
                {
                    ggs_analysis::bca::enrich_file(ext, &text, &mut rows);
                }
                for row in filter_metric_rows(rows, &filter) {
                    best.offer(row);
                }
            }
            best.into_sorted()
        };
        if rows.is_empty() {
            let scope = if prefix.is_empty() {
                String::new()
            } else {
                format!(" under '{prefix}'")
            };
            return Ok(format!("The analysis has no functions to measure{scope}."));
        }
        let scope = if prefix.is_empty() {
            String::new()
        } else {
            format!(" under '{prefix}'")
        };
        let mut out = format!(
            "Top {shown} function(s){scope} by hotspot (complexity × references):",
            shown = rows.len()
        );
        for row in &rows {
            let container = row
                .container
                .as_deref()
                .map(|c| format!("{c}."))
                .unwrap_or_default();
            // The big-code-analysis columns, when they were measured — cognitive
            // complexity and the maintainability index lead the AI's eye to the
            // functions a refactor pays off on.
            let rich = match (row.cognitive, row.mi) {
                (Some(cognitive), Some(mi)) => format!("  cognitive {cognitive}  MI {mi}"),
                _ => String::new(),
            };
            out.push_str(&format!(
                "{n}complexity {complexity}{rich}  {lines} lines  {params} params  nesting {nesting}  {kind} {container}{name} — {path}:{line}",
                n = '\n',
                complexity = row.complexity,
                lines = row.lines,
                params = row.params,
                nesting = row.nesting,
                kind = row.kind,
                name = row.name,
                path = row.path,
                line = row.line + 1
            ));
        }
        Ok(out)
    }

    fn tool_dead_code(&self, args: &Value) -> Result<String, (i64, String)> {
        let include_exported = args
            .get("includeExported")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let prefix = args
            .get("path")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .replace('\\', "/");
        let (limit, offset) = Self::page_args(args, LIST_LIMIT_DEFAULT);
        // The rule reads the project volumes' store — the catalogue and the occurrence
        // lists snapshot under the store's lock, the masked call confirmation walks the
        // files lock-free. Only the page's window (at most `limit` rows) is built while
        // every candidate is counted.
        let (rows, total) = {
            let catalogue = self.with_store(ggs_analysis::deadcode::dead_catalogue)?;
            let mut total = 0usize;
            let mut rows: Vec<ggs_analysis::deadcode::DeadRow> = Vec::new();
            ggs_analysis::deadcode::dead_rows_streaming(
                &self.root,
                &catalogue,
                include_exported,
                &|| true,
                |row| {
                    if !prefix.is_empty() && !row.path.starts_with(&prefix) {
                        return;
                    }
                    let index = total;
                    total += 1;
                    if index >= offset && rows.len() < limit {
                        rows.push(row);
                    }
                },
            );
            (rows, total)
        };
        if total == 0 {
            let scope = if prefix.is_empty() {
                String::new()
            } else {
                format!(" under '{prefix}'")
            };
            return Ok(format!(
                "No uncalled declarations found{scope} (exported declarations are excluded \
                 unless includeExported is true)."
            ));
        }
        let scope = if prefix.is_empty() {
            String::new()
        } else {
            format!(" under '{prefix}'")
        };
        let mut out = format!(
            "{total} declaration(s) no call site in this repository spells{scope}:",
        );
        for row in &rows {
            out.push_str(&format!(
                "{n}{kind} {name} — {path}:{line}  ({lines} lines{exported})",
                n = '\n',
                kind = row.kind,
                name = row.name,
                path = row.path,
                line = row.line + 1,
                lines = row.lines,
                exported = if row.exported { ", exported" } else { "" }
            ));
        }
        if offset + rows.len() < total {
            out.push_str(&Self::more_trailer(total, offset, rows.len()));
        }
        Ok(out)
    }

    fn tool_security(&self, args: &Value) -> Result<String, (i64, String)> {
        // The severity filter speaks the report's own words ("error", "warning", "info").
        let severity = args
            .get("severity")
            .and_then(Value::as_str)
            .and_then(|asked| match asked.to_lowercase().as_str() {
                "error" => Some(Severity::Error),
                "warning" => Some(Severity::Warning),
                "info" => Some(Severity::Info),
                _ => None,
            });
        let severity_name = |severity: Severity| {
            serde_json::to_string(&severity)
                .unwrap_or_default()
                .trim_matches('"')
                .to_owned()
        };
        let scope = severity
            .map(|want| format!(" of severity '{}'", severity_name(want)))
            .unwrap_or_default();
        let (limit, offset) = Self::page_args(args, LIST_LIMIT_DEFAULT);
        // The scan's file list: the volumes' table widened by the tree walk — the scan
        // reads raw text lossily, so a file the store's decoder refused still reports.
        let files = ggs_analysis::AnalysisData::report_files(&self.root, self.store_files()?);
        // Two bounded passes over the volumes' file table (the scan is cheap regex and
        // masked-token work, one read per file): the first counts each severity's
        // findings, the second keeps only the ranked page's window — errors first, then
        // warnings, then info, file order within, the old stable sort's exact order — so
        // the whole workspace's findings never sit in memory to show one page.
        let class_of = |severity: Severity| match severity {
            Severity::Error => 0usize,
            Severity::Warning => 1,
            Severity::Info => 2,
        };
        let mut counts = [0usize; 3];
        let mut findings: Vec<Finding> = Vec::new();
        for pass_collects in [false, true] {
            let mut seen = [0usize; 3];
            for path in &files {
                // Secrets are usually ASCII: a non-UTF-8 file decodes lossily and
                // stays scannable, instead of silently dropping out of the answer.
                let Ok(bytes) = std::fs::read(std::path::Path::new(&self.root).join(path)) else {
                    continue;
                };
                let text = String::from_utf8_lossy(&bytes);
                let ext = path.rsplit_once('.').map(|(_, e)| e).unwrap_or("");
                for finding in scan_file(path, ext, &text) {
                    if severity.is_none_or(|want| finding.severity == want) {
                        let class = class_of(finding.severity);
                        if !pass_collects {
                            counts[class] += 1;
                            continue;
                        }
                        let before: usize = counts[..class].iter().sum();
                        let position = before + seen[class];
                        seen[class] += 1;
                        if position >= offset && position < offset + limit {
                            findings.push(finding);
                        }
                    }
                }
            }
        }
        findings.sort_by_key(|finding| class_of(finding.severity));
        let total = counts.iter().sum();
        if total == 0 {
            return Ok(format!("No security rule findings{scope}."));
        }
        let mut out = format!("{total} finding(s){scope}:");
        for finding in &findings {
            out.push_str(&format!(
                "{n}[{severity}] {message} ({rule}, {cwe}) — {path}:{line}",
                n = '\n',
                severity = serde_json::to_string(&finding.severity)
                    .unwrap_or_default()
                    .trim_matches('"'),
                message = finding.message,
                rule = finding.rule_id,
                cwe = finding.cwe,
                path = finding.path,
                line = finding.line + 1
            ));
        }
        if offset + findings.len() < total {
            out.push_str(&Self::more_trailer(total, offset, findings.len()));
        }
        Ok(out)
    }

    /// `analysis_import_graph`: the full file dependency graph — every import resolved
    /// to a workspace file, not only the cycles.
    fn tool_import_graph(&self, args: &Value) -> Result<String, (i64, String)> {
        let prefix = args
            .get("path")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .replace('\\', "/");
        let (limit, offset) = Self::page_args(args, LIST_LIMIT_DEFAULT);
        // The graph's file list: the volumes' table widened by the tree walk — the scan
        // reads raw text lossily, so a file the store's decoder refused still resolves.
        let files = ggs_analysis::AnalysisData::report_files(&self.root, self.store_files()?);
        let graph = ggs_analysis::imports::import_graph(&self.root, &files);
        let edges: Vec<&(String, String)> = graph
            .edges
            .iter()
            .filter(|(from, to)| {
                prefix.is_empty() || from.starts_with(&prefix) || to.starts_with(&prefix)
            })
            .collect();
        if edges.is_empty() {
            let scope = if prefix.is_empty() {
                String::new()
            } else {
                format!(" under '{prefix}'")
            };
            return Ok(format!("No import dependencies{scope}."));
        }
        let mut out = format!(
            "{count} file dependency edge(s) (from → to; {cycles} cycle(s)):",
            count = edges.len(),
            cycles = graph.cycles.len()
        );
        let mut shown = 0usize;
        for (from, to) in edges.iter().skip(offset) {
            if shown >= limit {
                break;
            }
            out.push_str(&format!("{n}{from} → {to}", n = '\n'));
            shown += 1;
        }
        if offset + shown < edges.len() {
            out.push_str(&Self::more_trailer(edges.len(), offset, shown));
        }
        Ok(out)
    }

    fn tool_import_cycles(&self, args: &Value) -> Result<String, (i64, String)> {
        let (limit, offset) = Self::page_args(args, MODULE_EDGES_LIMIT_DEFAULT);
        let files = self.store_files()?;
        let graph = ggs_analysis::imports::import_graph(&self.root, &files);
        if graph.cycles.is_empty() {
            return Ok(format!(
                "No import cycles among the {edges} dependency edge(s).",
                edges = graph.edges.len()
            ));
        }
        let mut out = format!(
            "{count} import cycle(s) among {edges} dependency edge(s):",
            count = graph.cycles.len(),
            edges = graph.edges.len()
        );
        let mut shown = 0usize;
        for cycle in graph.cycles.iter().skip(offset) {
            if shown >= limit {
                break;
            }
            out.push_str(&format!("\n{}", cycle.join(" → ")));
            shown += 1;
        }
        if offset + shown < graph.cycles.len() {
            out.push_str(&Self::more_trailer(graph.cycles.len(), offset, shown));
        }
        Ok(out)
    }

    /// `symbol_context`: one call that makes a symbol understood — where it is declared
    /// and what its declaration spells, what contains it, its bases and its derivations,
    /// its members, who calls it and what it calls, and (when the body is small) the
    /// body itself. Every fact rides the project volumes' store and its relation
    /// engine — the same reads the app's relation graph serves — so an indexed folder
    /// answers in place, no Code Analysis engine behind it.
    fn tool_symbol_context(&self, args: &Value) -> Result<String, (i64, String)> {
        let name = args
            .get("name")
            .and_then(Value::as_str)
            .ok_or((-32602, "missing argument: name".to_owned()))?
            .to_owned();
        let asked_path = args
            .get("path")
            .and_then(Value::as_str)
            .map(|p| p.replace('\\', "/"));
        let body_lines: usize = args
            .get("bodyLines")
            .and_then(Value::as_u64)
            .unwrap_or(30)
            .clamp(0, 200) as usize;
        self.with_store(|store| {
            // The subject: every declaration of the name, narrowed by the asked path,
            // the first one the subject when the caller gave no path (the answer names
            // the rest — the caller re-asks with `path` for another).
            let mut defs = store.lookup(&name);
            if let Some(wanted) = &asked_path {
                defs.retain(|def| def.path == *wanted);
            }
            if defs.is_empty() {
                return format!("No symbol named '{name}' is declared in the index.");
            }
            let subject = defs.swap_remove(0);
            let mut out = format!(
                "{kind} {name} — {path}:{line}, lines {start}-{end}",
                kind = subject.kind,
                name = subject.name,
                path = subject.path,
                line = subject.line + 1,
                start = subject.line + 1,
                end = subject.end_line + 1
            );
            if let Some(container) = &subject.container {
                out.push_str(&format!("{n}container: {container}", n = '\n'));
            }
            if !defs.is_empty() {
                out.push_str(&format!(
                    "{n}also declared in {count} other file(s):{rest}",
                    n = '\n',
                    count = defs.len(),
                    rest = defs
                        .iter()
                        .take(5)
                        .map(|def| format!(
                            "{n}  {p}:{l}",
                            n = '\n',
                            p = def.path,
                            l = def.line + 1
                        ))
                        .collect::<String>()
                ));
            }
            // The relations, each its own ring over the store's engine, capped and
            // honest about truncation.
            let ring = |kind: RelationKind| -> (Vec<RelationNode>, bool) {
                match relation_children(&self.root, store, &name, &subject.path, subject.line, kind)
                {
                    Ok(answer) => (answer.nodes, answer.truncated),
                    Err(_) => (Vec::new(), false),
                }
            };
            let print_ring =
                |out: &mut String, title: &str, nodes: &[RelationNode], cut: bool| {
                    if nodes.is_empty() && !cut {
                        return;
                    }
                    out.push_str(&format!(
                        "{n}{title} ({count}{more}):",
                        n = '\n',
                        title = title,
                        count = nodes.len(),
                        more = if cut { "+ more" } else { "" }
                    ));
                    for node in nodes.iter().take(CONTEXT_RING) {
                        let site = if node.edge_path == node.path {
                            format!("line {}", node.edge_line + 1)
                        } else {
                            format!("{p}:{l}", p = node.edge_path, l = node.edge_line + 1)
                        };
                        out.push_str(&format!(
                            "{n}  {kind} {container}{name} — {path}:{line}  (from {site}{count})",
                            n = '\n',
                            kind = node.kind,
                            container = node
                                .container
                                .as_deref()
                                .map(|c| format!("{c}."))
                                .unwrap_or_default(),
                            name = node.name,
                            path = node.path,
                            line = node.line + 1,
                            site = site,
                            count = if node.edge_count > 1 {
                                format!(", {} site(s)", node.edge_count)
                            } else {
                                String::new()
                            }
                        ));
                    }
                };
            let (callers, callers_cut) = ring(RelationKind::Callers);
            print_ring(&mut out, "callers", &callers, callers_cut);
            let (callees, callees_cut) = ring(RelationKind::Calls);
            print_ring(&mut out, "callees", &callees, callees_cut);
            // The type facts, when the kind carries them.
            if matches!(
                subject.kind.as_str(),
                "class" | "struct" | "interface" | "enum" | "type"
            ) {
                let bases = store.bases_of(&name);
                if !bases.is_empty() {
                    out.push_str(&format!("{n}bases: {}", bases.join(", "), n = '\n'));
                }
                let derived = store.derived_of(&name, CONTEXT_RING);
                if !derived.is_empty() {
                    out.push_str(&format!(
                        "{n}derived:{list}",
                        n = '\n',
                        list = derived
                            .iter()
                            .map(|(path, row)| format!(
                                "{n}  {kind} {name} — {path}:{line}",
                                n = '\n',
                                kind = row.kind,
                                name = row.name,
                                path = path,
                                line = row.line + 1
                            ))
                            .collect::<String>()
                    ));
                }
                let members = store.members_of(&name, CONTEXT_RING, None);
                if !members.is_empty() {
                    out.push_str(&format!(
                        "{n}members:{list}",
                        n = '\n',
                        list = members
                            .iter()
                            .map(|(_, row)| format!(
                                "{n}  {kind} {name} — line {line}",
                                n = '\n',
                                kind = row.kind,
                                name = row.name,
                                line = row.line + 1
                            ))
                            .collect::<String>()
                    ));
                }
            }
            // The body: the declaration's own lines, capped (the caller asks for more
            // with read_file; the answer names the window's bounds either way).
            let span = subject.end_line.saturating_sub(subject.line) + 1;
            if body_lines > 0 {
                match std::fs::read_to_string(std::path::Path::new(&self.root).join(&subject.path))
                {
                    Ok(text) => {
                        let lines: Vec<&str> = text.lines().collect();
                        let shown = span.min(body_lines);
                        out.push_str(&format!(
                            "{n}body ({span} line(s), showing {shown}):",
                            n = '\n'
                        ));
                        for line in lines
                            .iter()
                            .take(subject.end_line + 1)
                            .skip(subject.line)
                            .take(shown)
                        {
                            out.push_str(&format!("{n}    {line}", n = '\n'));
                        }
                        if shown < span {
                            out.push_str(&format!(
                                "{n}    … read_file(\"{path}\", {start}, {end}) for the rest",
                                n = '\n',
                                path = subject.path,
                                start = subject.line + shown + 1,
                                end = subject.end_line + 1
                            ));
                        }
                    }
                    Err(_) => out.push_str(&format!(
                        "{n}body: the file no longer reads ({span} line(s) in the index)",
                        n = '\n'
                    )),
                }
            } else {
                out.push_str(&format!(
                    "{n}body: {span} line(s) — read_file(\"{path}\", {start}, {end})",
                    n = '\n',
                    span = span,
                    path = subject.path,
                    start = subject.line + 1,
                    end = subject.end_line + 1
                ));
            }
            out
        })
    }

    /// `file_dependencies`: one file's import edges, resolved to the workspace files
    /// they name — the import graph's read narrowed to the file the caller is looking
    /// at. The spellings come from the masked line scanner over the volumes' file
    /// table; an import that names nothing in the workspace is counted, not listed
    /// beyond a sample (packages from outside).
    fn tool_file_dependencies(&self, args: &Value) -> Result<String, (i64, String)> {
        let path = args
            .get("path")
            .and_then(Value::as_str)
            .ok_or((-32602, "missing argument: path".to_owned()))?
            .replace('\\', "/");
        let Ok(root) = std::path::Path::new(&self.root).canonicalize() else {
            return Ok(format!(
                "The served folder '{}' is not readable.",
                self.root
            ));
        };
        let Ok(canonical) = root.join(&path).canonicalize() else {
            return Ok(format!("No readable file at '{path}'."));
        };
        if !canonical.starts_with(&root) {
            return Ok("The path escapes the served repository.".to_owned());
        }
        let Ok(bytes) = std::fs::read(&canonical) else {
            return Ok(format!("No readable file at '{path}'."));
        };
        if bytes.len() > MAX_READ_BYTES {
            return Ok(format!(
                "{path} is {} bytes; file_dependencies reads files up to {MAX_READ_BYTES}",
                bytes.len()
            ));
        }
        let text = String::from_utf8_lossy(&bytes);
        let ext = path.rsplit_once('.').map(|(_, e)| e).unwrap_or("");
        let files = self.store_files()?;
        let table: std::collections::HashSet<&str> = files.iter().map(String::as_str).collect();
        let mut resolved: Vec<(String, String)> = Vec::new();
        let mut unresolved: Vec<String> = Vec::new();
        for import in ggs_index::symbols::sites::import_spellings(ext, &text) {
            match ggs_analysis::imports::resolve_import(&path, ext, &import, &table) {
                Some(target) if target != path => resolved.push((import, target)),
                _ => unresolved.push(import),
            }
        }
        resolved.dedup();
        let mut out = if resolved.is_empty() {
            format!("{path} imports nothing this workspace names.")
        } else {
            format!("{path} imports {count} workspace file(s):", count = resolved.len())
        };
        for (import, target) in resolved.iter().take(FILES_DEPS_LIMIT) {
            out.push_str(&format!("{n}  {target}  (from \"{import}\")", n = '\n'));
        }
        if resolved.len() > FILES_DEPS_LIMIT {
            out.push_str(&format!(
                "{n}  … {} more",
                resolved.len() - FILES_DEPS_LIMIT,
                n = '\n'
            ));
        }
        if !unresolved.is_empty() {
            out.push_str(&format!(
                "{n}not workspace files ({count}): {sample}",
                n = '\n',
                count = unresolved.len(),
                sample = unresolved
                    .iter()
                    .take(6)
                    .map(String::as_str)
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        out.push_str(&format!(
            "{n}reverse edges (which files import this one): analysis_import_graph lists every edge.",
            n = '\n'
        ));
        Ok(out)
    }
}

/* ---------- The call log the MCP page reads ---------- */

/// One level of `directory_tree`'s walk: the subdirectories (each with its subtree's
/// file and symbol counts, most symbols first) and the files directly inside, each list
/// capped at `top` rows with the remainder named. `depth` levels recurse, the deeper
/// ones indented under their directory row.
fn render_dir_level(
    out: &mut String,
    scoped: &[&(String, usize)],
    prefix: &str,
    depth: usize,
    top: usize,
    indent: &str,
) {
    let mut dirs: std::collections::BTreeMap<String, (usize, usize)> =
        std::collections::BTreeMap::new();
    let mut direct: Vec<(&String, usize)> = Vec::new();
    for (path, count) in scoped {
        match path[prefix.len()..].split_once('/') {
            Some((segment, _)) => {
                let stats = dirs.entry(format!("{prefix}{segment}")).or_default();
                stats.0 += 1;
                stats.1 += *count;
            }
            None => direct.push((path, *count)),
        }
    }
    let mut dir_rows: Vec<(&String, &(usize, usize))> = dirs.iter().collect();
    dir_rows.sort_by(|a, b| (b.1).1.cmp(&(a.1).1).then_with(|| a.0.cmp(b.0)));
    for (index, (dir, (files, symbols))) in dir_rows.iter().enumerate() {
        if index >= top {
            let more = dir_rows.len() - index;
            out.push_str(&format!(
                "{n}{indent}… +{more} more — raise top or drill with path",
                n = '\n'
            ));
            break;
        }
        out.push_str(&format!(
            "{n}{indent}{name}/ — {files} file(s), {symbols} symbol(s)",
            n = '\n',
            name = &dir[prefix.len()..]
        ));
        if depth > 1 {
            let child_prefix = format!("{dir}/");
            let child: Vec<&(String, usize)> = scoped
                .iter()
                .filter(|(path, _)| path.starts_with(&child_prefix))
                .copied()
                .collect();
            render_dir_level(
                out,
                &child,
                &child_prefix,
                depth - 1,
                top,
                &format!("{indent}  "),
            );
        }
    }
    direct.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
    for (index, (path, count)) in direct.iter().enumerate() {
        if index >= top {
            out.push_str(&format!(
                "{n}{indent}… +{more} more file(s) — raise top or narrow with path",
                n = '\n',
                more = direct.len() - index
            ));
            break;
        }
        out.push_str(&format!(
            "{n}{indent}{file} — {count} symbol(s)",
            n = '\n',
            file = &path[prefix.len()..]
        ));
    }
}

/// One logged MCP call (a line of `~/.ggs/logs/mcp.log`).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct McpLogEntry {
    /// Unix epoch milliseconds — the page formats them for the user.
    pub time: u64,
    pub tool: String,
    pub ok: bool,
    pub ms: u64,
    /// A brief of the arguments (capped), for the row's tooltip.
    pub args: String,
}

/// One tool of the catalogue, for the page's setup section.
#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct McpToolInfo {
    pub name: String,
    pub description: String,
}

/// The MCP call log's path under the GGS user home (plan Appendix B: logs live there).
pub fn mcp_log_path() -> std::path::PathBuf {
    ggs_base::paths::ggs_home().join("logs").join("mcp.log")
}

fn now_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Append one line to the log, trimming it to the newest tail first when it has
/// outgrown [`LOG_ROTATE_BYTES`] — best-effort, never a reason to fail a call.
fn append_log(path: &std::path::Path, mut line: String) {
    line.push('\n');
    let _ = std::fs::create_dir_all(path.parent().unwrap_or(path));
    if let Ok(bytes) = std::fs::read(path) {
        if bytes.len() > LOG_ROTATE_BYTES {
            let _ = std::fs::write(path, trim_log(&bytes));
        }
    }
    let _ = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .and_then(|mut file| std::io::Write::write_all(&mut file, line.as_bytes()));
}

/// The newest [`LOG_KEEP_BYTES`] of the log, cut at a line boundary so entries stay
/// whole (a log already within the budget passes through unchanged).
fn trim_log(bytes: &[u8]) -> &[u8] {
    if bytes.len() <= LOG_KEEP_BYTES {
        return bytes;
    }
    let keep_from = bytes.len().saturating_sub(LOG_KEEP_BYTES);
    let start = bytes[keep_from..]
        .iter()
        .position(|&b| b == b'\n')
        .map(|at| keep_from + at + 1)
        .unwrap_or(keep_from);
    &bytes[start..]
}

/// The log's newest `limit` entries, oldest first; unreadable lines are skipped, a
/// missing log is simply empty.
pub fn read_mcp_log(path: &std::path::Path, limit: usize) -> Vec<McpLogEntry> {
    let Ok(bytes) = std::fs::read(path) else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&bytes);
    let mut entries: Vec<McpLogEntry> = text
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    if entries.len() > limit {
        entries.drain(..entries.len() - limit);
    }
    entries
}

/// The catalogue as the page lists it (the same objects `tools/list` serves).
pub fn catalogue_infos() -> Vec<McpToolInfo> {
    tool_catalogue()
        .as_array()
        .map(|tools| {
            tools
                .iter()
                .map(|tool| McpToolInfo {
                    name: tool["name"].as_str().unwrap_or_default().to_owned(),
                    description: tool["description"].as_str().unwrap_or_default().to_owned(),
                })
                .collect()
        })
        .unwrap_or_default()
}

fn tool_catalogue() -> Value {
    json!([
        {
            "name": "project_overview",
            "description": "The whole project in one bounded answer: totals, the language and kind mixes, the top directories with file/symbol counts, the hub files and hub names, the heaviest module edges and the dead-code count. START HERE — whatever the repository's size, this answer stays small, and every line names the tool that drills in.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "directory_tree",
            "description": "The folder hierarchy with per-directory file and symbol counts: subdirectories ranked by the symbols in their subtree, files by their declarations, each level capped at `top` rows with the remainder named. The drill-down from project_overview.",
            "inputSchema": { "type": "object", "properties": {
                "path": { "type": "string", "description": "Directory to walk (repo-relative; default the root)" },
                "depth": { "type": "number", "description": "Directory levels below path (1-4, default 1)" },
                "top": { "type": "number", "description": "Rows per level (1-50, default 15)" }
            } }
        },
        {
            "name": "file_outline",
            "description": "One file's declarations: kind, name, 1-based line, how many files reference the name, and the enclosing type (a method's class) when the index carries one.",
            "inputSchema": { "type": "object", "properties": {
                "path": { "type": "string", "description": "Repo-relative file path" },
                "limit": { "type": "number", "description": "Rows per page (1-400, default 200)" },
                "offset": { "type": "number", "description": "Skip this many rows (paging)" }
            }, "required": ["path"] }
        },
        {
            "name": "symbol_lookup",
            "description": "Every declaration of exactly this symbol name in the repository: kind, container, file and 1-based line. Start here to find where something is defined.",
            "inputSchema": { "type": "object", "properties": { "name": { "type": "string", "description": "The exact symbol name" } }, "required": ["name"] }
        },
        {
            "name": "symbol_references",
            "description": "Every whole-word occurrence of this symbol name across the repository's code files, as file:line:column — the Find References of the app. The header states the exact total; `limit`/`offset` page through it, `pathPrefix` narrows it.",
            "inputSchema": { "type": "object", "properties": {
                "name": { "type": "string", "description": "The exact symbol name" },
                "pathPrefix": { "type": "string", "description": "Repo-relative path prefix to narrow to, e.g. \"src/\"" },
                "limit": { "type": "number", "description": "Hits per page (1-400, default 100)" },
                "offset": { "type": "number", "description": "Skip this many hits (paging)" }
            }, "required": ["name"] }
        },
        {
            "name": "search_symbols",
            "description": "Symbol names matching the query (case-insensitive substring or camelCase/snake_case/abbreviation fragment matching), with kind, file and line; optional `kind` filters (function, method, class, struct, interface, enum, module, type, macro). The header states the total; `limit`/`offset` page.",
            "inputSchema": { "type": "object", "properties": {
                "query": { "type": "string" },
                "kind": { "type": "string", "description": "Only this symbol kind" },
                "limit": { "type": "number", "description": "Hits per page (1-100, default 50)" },
                "offset": { "type": "number", "description": "Skip this many hits (paging)" }
            }, "required": ["query"] }
        },
        {
            "name": "read_file",
            "description": "One repository file's text (UTF-8, up to 2 MB). Without a line range the first 400 lines answer (enough for a first look); pass startLine/endLine (1-based, inclusive) for more — windows cap at 4000 lines.",
            "inputSchema": { "type": "object", "properties": { "path": { "type": "string", "description": "Repo-relative file path" }, "startLine": { "type": "number", "description": "First line to show (1-based)" }, "endLine": { "type": "number", "description": "Last line to show (inclusive)" } }, "required": ["path"] }
        },
        {
            "name": "search_text",
            "description": "Text or PCRE regex search across the repository's files — every hit as path:line: text. Supports case/word matching, comment/string filtering (`skipComments`/`onlyComments`), `onePerLine`, `invertMatch`, and `contextLines`. The header states the exact total; `limit`/`offset` page, `path` narrows the scan.",
            "inputSchema": { "type": "object", "properties": {
                "query": { "type": "string" },
                "path": { "type": "string", "description": "Repo-relative path prefix to narrow to" },
                "isRegex": { "type": "boolean", "description": "Interpret query as a PCRE regular expression (default false)" },
                "caseSensitive": { "type": "boolean", "description": "Match case (default false)" },
                "wordOnly": { "type": "boolean", "description": "Match whole words only (default false)" },
                "skipComments": { "type": "boolean", "description": "Skip matches inside comments and string literals (default false)" },
                "onlyComments": { "type": "boolean", "description": "Keep only matches inside comments and string literals (default false)" },
                "onePerLine": { "type": "boolean", "description": "Return at most one hit per line (default false)" },
                "invertMatch": { "type": "boolean", "description": "Return non-matching lines (default false)" },
                "contextLines": { "type": "number", "description": "Surrounding context lines per hit (0-5, default 0)" },
                "limit": { "type": "number", "description": "Hits per page (1-100, default 50)" },
                "offset": { "type": "number", "description": "Skip this many hits (paging)" }
            }, "required": ["query"] }
        },
        {
            "name": "index_status",
            "description": "Which repository is indexed, its state, and the file / symbol counts.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "analysis_call_graph",
            "description": "The call graph around every declaration of a name: callers or callees up to maxDepth (default 2), with each edge's call site. Resolution is name-based with receiver hints — same-named declarations fan out. `limit` caps the node and edge lists.",
            "inputSchema": { "type": "object", "properties": { "name": { "type": "string" }, "direction": { "type": "string", "enum": ["callers", "callees"], "description": "Which way to walk (default callees)" }, "maxDepth": { "type": "number", "description": "Levels to walk (1-6, default 2)" }, "limit": { "type": "number", "description": "Node and edge cap (1-400, default 400)" } }, "required": ["name"] }
        },
        {
            "name": "analysis_call_path",
            "description": "A shortest chain of calls between two declarations, by name: how control reaches `to` from `from`, as function — file:line steps.",
            "inputSchema": { "type": "object", "properties": { "from": { "type": "string", "description": "The starting function's name" }, "to": { "type": "string", "description": "The target function's name" } }, "required": ["from", "to"] }
        },
        {
            "name": "analysis_module_graph",
            "description": "The workspace's cross-file dependencies as a layered module graph (ranked by weight with cycle detection). Supports `scope` drill-down, `depth` (0=auto, 1-3), `module` filter, and `edgeTypes` ({calls, typeRefs, baseRefs, imports}; defaults to calls only).",
            "inputSchema": { "type": "object", "properties": {
                "module": { "type": "string", "description": "A module (directory) name to narrow to, e.g. \"src\"; the workspace root is \"\"" },
                "scope": { "type": "string", "description": "Repo-relative directory prefix to drill into" },
                "depth": { "type": "number", "description": "Directory grouping depth (0 = auto, 1-3)" },
                "edgeTypes": { "type": "object", "description": "Edge categories to include: { calls, typeRefs, baseRefs, imports }", "properties": {
                    "calls": { "type": "boolean" },
                    "typeRefs": { "type": "boolean" },
                    "baseRefs": { "type": "boolean" },
                    "imports": { "type": "boolean" }
                } },
                "limit": { "type": "number", "description": "Edges per page (1-100, default 25)" },
                "offset": { "type": "number", "description": "Skip this many edges (paging)" }
            } }
        },
        {
            "name": "analysis_module_edge_detail",
            "description": "Exact file-level imports and call sites behind a single module dependency edge `from → to`, backed by the nine-volume symbol index.",
            "inputSchema": { "type": "object", "properties": {
                "from": { "type": "string", "description": "Source module or file id" },
                "to": { "type": "string", "description": "Target module or file id" },
                "scope": { "type": "string", "description": "Active drill-down scope (optional)" },
                "depth": { "type": "number", "description": "Grouping depth (0 = auto, 1-3)" }
            }, "required": ["from", "to"] }
        },
        {
            "name": "analysis_metrics",
            "description": "Functions ranked by hotspot (cyclomatic complexity × references): complexity, cognitive complexity, maintainability index, lines, parameters and nesting per function. Supports path scoping and threshold filters (`minComplexity`, `maxComplexity`, `minCognitive`, `minNesting`, `minLines`, `minParams`, `minRefs`, `minMi`, `maxMi`, `kind`).",
            "inputSchema": { "type": "object", "properties": {
                "limit": { "type": "number", "description": "How many top functions to list (1-100, default 20)" },
                "path": { "type": "string", "description": "Repo-relative path prefix to scope to" },
                "minComplexity": { "type": "number", "description": "Minimum cyclomatic complexity" },
                "maxComplexity": { "type": "number", "description": "Maximum cyclomatic complexity" },
                "minCognitive": { "type": "number", "description": "Minimum cognitive complexity" },
                "maxCognitive": { "type": "number", "description": "Maximum cognitive complexity" },
                "minNesting": { "type": "number", "description": "Minimum nesting depth" },
                "minLines": { "type": "number", "description": "Minimum function line count" },
                "minParams": { "type": "number", "description": "Minimum parameter count" },
                "minRefs": { "type": "number", "description": "Minimum referencing files" },
                "minMi": { "type": "number", "description": "Minimum maintainability index" },
                "maxMi": { "type": "number", "description": "Maximum maintainability index" },
                "kind": { "type": "string", "description": "Filter by symbol kind (e.g. function, method)" }
            } }
        },
        {
            "name": "analysis_dead_code",
            "description": "Functions and methods no call site in the repository spells — conservative candidates, not verdicts; exported declarations are excluded unless includeExported is true. Optional `path` scopes; `limit`/`offset` page.",
            "inputSchema": { "type": "object", "properties": {
                "includeExported": { "type": "boolean", "description": "Also list exported declarations (default false)" },
                "path": { "type": "string", "description": "Repo-relative path prefix to scope to" },
                "limit": { "type": "number", "description": "Rows per page (1-100, default 50)" },
                "offset": { "type": "number", "description": "Skip this many rows (paging)" }
            } }
        },
        {
            "name": "analysis_security",
            "description": "The rule-based security scan: hardcoded secrets, dangerous and weak-crypto APIs, each finding with severity and CWE — errors first. Optional `severity` filters (error, warning, info); `limit`/`offset` page.",
            "inputSchema": { "type": "object", "properties": {
                "severity": { "type": "string", "enum": ["error", "warning", "info"], "description": "Only this severity" },
                "limit": { "type": "number", "description": "Rows per page (1-100, default 50)" },
                "offset": { "type": "number", "description": "Skip this many rows (paging)" }
            } }
        },
        {
            "name": "analysis_import_graph",
            "description": "The full file dependency graph — every import resolved to a workspace file, as from → to edges (import statements, not calls; analysis_module_graph maps the calls). Optional `path` prefix narrows; `limit`/`offset` page.",
            "inputSchema": { "type": "object", "properties": {
                "path": { "type": "string", "description": "Repo-relative path prefix to narrow to" },
                "limit": { "type": "number", "description": "Edges per page (1-100, default 50)" },
                "offset": { "type": "number", "description": "Skip this many edges (paging)" }
            } }
        },
        {
            "name": "analysis_import_cycles",
            "description": "The file dependency graph's strongly-connected components — every import cycle, as chains of file names. `limit`/`offset` page.",
            "inputSchema": { "type": "object", "properties": {
                "limit": { "type": "number", "description": "Cycles per page (1-100, default 25)" },
                "offset": { "type": "number", "description": "Skip this many cycles (paging)" }
            } }
        },
        {
            "name": "symbol_context",
            "description": "One symbol, understood in one call: the declaration's location and spelling, its container, its callers and callees (the relation engine's own rings), and — for class-like kinds — bases, derived classes and members, plus the body's first lines. The one tool to run before reading a symbol's file.",
            "inputSchema": { "type": "object", "properties": {
                "name": { "type": "string", "description": "The exact symbol name" },
                "path": { "type": "string", "description": "Repo-relative file path, when several declarations share the name" },
                "bodyLines": { "type": "number", "description": "Body lines to show (0-200, default 30)" }
            }, "required": ["name"] }
        },
        {
            "name": "symbol_relations",
            "description": "Query any of the 13 Relation Graph directions for a symbol over the nine-volume store: calls, callers, callsAndCallers, referencedByFunctions, referencedByFiles, referencedByModules, contains, container, baseClasses, derivedClasses, memberTypes, memberClasses, typesUsed. Supports multi-level BFS expansion (`maxDepth` 1-4) with cycle detection and symbol/macro/path exclusion filters.",
            "inputSchema": { "type": "object", "properties": {
                "name": { "type": "string", "description": "The exact symbol name" },
                "direction": { "type": "string", "description": "Relation direction (default callers)" },
                "path": { "type": "string", "description": "Repo-relative file path to disambiguate same-named symbols" },
                "line": { "type": "number", "description": "1-based line number of the symbol declaration" },
                "maxDepth": { "type": "number", "description": "Multi-level BFS expansion depth (1-4, default 1)" },
                "excludeMacros": { "type": "boolean", "description": "Exclude macro nodes from multi-level expansion" },
                "excludeSymbols": { "type": "array", "items": { "type": "string" }, "description": "Symbol names to exclude from expansion" },
                "excludePaths": { "type": "array", "items": { "type": "string" }, "description": "Repo-relative path prefixes to exclude from expansion" },
                "limit": { "type": "number", "description": "Rows per page (1-100, default 50)" },
                "offset": { "type": "number", "description": "Skip this many rows (paging)" }
            }, "required": ["name"] }
        },
        {
            "name": "file_dependencies",
            "description": "One file's import edges, resolved to the workspace files they name — what this file depends on, with the unresolved (package) imports counted beside. The narrow read before analysis_import_graph's whole graph.",
            "inputSchema": { "type": "object", "properties": {
                "path": { "type": "string", "description": "Repo-relative file path" }
            }, "required": ["path"] }
        },
        {
            "name": "git_status",
            "description": "Concise read-only git branch and working-tree status (`git status --short -b`, bounded to 200 paths).",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "git_log",
            "description": "Recent git commits in this repository (read-only, bounded), optionally filtered to a repo-relative file or directory path.",
            "inputSchema": { "type": "object", "properties": {
                "path": { "type": "string", "description": "Optional repo-relative file or directory path" },
                "limit": { "type": "number", "description": "Max commits to return (1-50, default 15)" }
            } }
        },
        {
            "name": "index_refresh",
            "description": "Synchronously refresh the persistent symbol index and analysis engine after file edits so subsequent queries see fresh symbols immediately. Pass `paths` for targeted refresh, or omit to scan dirty/drifted files.",
            "inputSchema": { "type": "object", "properties": {
                "paths": { "type": "array", "items": { "type": "string" }, "description": "Optional list of repo-relative modified file paths" }
            } }
        },
        {
            "name": "symbol_rename",
            "description": "Conflict-checked, encoding/BOM/line-ending preserving workspace symbol rename. Defaults to `dryRun: true` (preview); set `dryRun: false` to apply atomically and refresh the index.",
            "inputSchema": { "type": "object", "properties": {
                "oldName": { "type": "string", "description": "Current symbol name" },
                "newName": { "type": "string", "description": "New symbol name" },
                "dryRun": { "type": "boolean", "description": "Preview only when true (default true)" },
                "limit": { "type": "number", "description": "Max preview sites to display (1-200, default 80)" }
            }, "required": ["oldName", "newName"] }
        },
        {
            "name": "compile_context",
            "description": "Inspect active C/C++ preprocessor macros (`.ggs/conditions.json` + `compile_commands.json`), evaluate inactive `#ifdef`/`#if` line ranges in a file, and/or expand a `#define` macro at a call site.",
            "inputSchema": { "type": "object", "properties": {
                "path": { "type": "string", "description": "Optional repo-relative C/C++ file path" },
                "macroName": { "type": "string", "description": "Optional `#define` macro name to expand" },
                "callLine": { "type": "string", "description": "Optional invocation line for function-like macro argument substitution" }
            } }
        },
        {
            "name": "git_diff_impact",
            "description": "Semantic blast-radius analysis of a git diff: maps changed hunks to touched symbols, upstream callers (call graph), and security findings on changed files.",
            "inputSchema": { "type": "object", "properties": {
                "target": { "type": "string", "description": "'working' (default), 'staged', a commit rev, or a rev range like 'main..HEAD'" },
                "maxDepth": { "type": "number", "description": "Caller blast-radius depth (1-4, default 2)" }
            } }
        },
        {
            "name": "git_blame_symbol",
            "description": "Summarize git authorship and recent commits over a symbol's exact declaration-to-end line span.",
            "inputSchema": { "type": "object", "properties": {
                "name": { "type": "string", "description": "Exact symbol name" },
                "path": { "type": "string", "description": "Optional repo-relative file path to disambiguate" }
            }, "required": ["name"] }
        },
        {
            "name": "git_commit_detail",
            "description": "Bounded git commit metadata, file stats, and optional unified diff patch.",
            "inputSchema": { "type": "object", "properties": {
                "rev": { "type": "string", "description": "Commit hash, tag, or ref (default HEAD)" },
                "includePatch": { "type": "boolean", "description": "Include unified diff patch (default false)" },
                "maxLines": { "type": "number", "description": "Max output lines (20-400, default 120)" }
            } }
        },
        {
            "name": "can_log_summary",
            "description": "Summarize a `.blf` or `.asc` CAN/CAN-FD trace: duration, total/error frames, per-channel bus load estimate, busiest IDs, and highest-jitter periodic IDs.",
            "inputSchema": { "type": "object", "properties": {
                "path": { "type": "string", "description": "Repo-relative path to .blf or .asc log" },
                "arbBitrate": { "type": "number", "description": "Arbitration bitrate in bps (default 500000)" },
                "dataBitrate": { "type": "number", "description": "CAN FD data bitrate in bps (default 2000000)" },
                "sortBy": { "type": "string", "enum": ["count", "jitter", "maxCycle"], "description": "Ranking metric (default count)" },
                "limit": { "type": "number", "description": "Top IDs to show (1-100, default 20)" }
            }, "required": ["path"] }
        },
        {
            "name": "can_signal_query",
            "description": "Decode CAN/CAN-FD frames from a `.blf`/`.asc` trace using a `.dbc` database for a target CAN ID or signal name, returning physical min/max/avg statistics and value transitions.",
            "inputSchema": { "type": "object", "properties": {
                "logPath": { "type": "string", "description": "Repo-relative path to .blf or .asc trace" },
                "dbcPath": { "type": "string", "description": "Repo-relative path to .dbc database" },
                "id": { "type": "string", "description": "Target CAN ID (hex like '0x123' or decimal)" },
                "signal": { "type": "string", "description": "Optional signal name substring filter (also resolves ID if `id` is omitted)" },
                "maxFrames": { "type": "number", "description": "Max frames to decode (10-50000, default 5000)" },
                "samples": { "type": "number", "description": "Max transitions per signal (1-50, default 15)" }
            }, "required": ["logPath", "dbcPath"] }
        },
        {
            "name": "dbc_lookup",
            "description": "Inspect a `.dbc` CAN database: list nodes and messages, or query by hex/decimal ID, message name, or signal name for bit layout, scale/offset/unit, and VAL_ enum tables.",
            "inputSchema": { "type": "object", "properties": {
                "path": { "type": "string", "description": "Repo-relative path to .dbc file" },
                "query": { "type": "string", "description": "Optional CAN ID, message name, or signal name" },
                "limit": { "type": "number", "description": "Max messages to list (1-100, default 25)" }
            }, "required": ["path"] }
        },
        {
            "name": "elf_inspect",
            "description": "Inspect an ELF firmware/object binary: architecture, ROM/RAM footprint, largest sections, needed libraries, and largest symbols (with optional name filter).",
            "inputSchema": { "type": "object", "properties": {
                "path": { "type": "string", "description": "Repo-relative path to ELF binary" },
                "filter": { "type": "string", "description": "Optional symbol name substring filter" },
                "limit": { "type": "number", "description": "Top symbols to list (1-100, default 25)" }
            }, "required": ["path"] }
        },
        {
            "name": "elf_diff",
            "description": "Compare two ELF binaries to pinpoint ROM/RAM size regressions, section deltas, and top growing/shrinking/new/deleted symbols.",
            "inputSchema": { "type": "object", "properties": {
                "beforePath": { "type": "string", "description": "Repo-relative path to baseline ELF binary" },
                "afterPath": { "type": "string", "description": "Repo-relative path to new ELF binary" },
                "limit": { "type": "number", "description": "Top symbol deltas to list (1-100, default 20)" }
            }, "required": ["beforePath", "afterPath"] }
        },
        {
            "name": "dts_inspect",
            "description": "Parse a Device Tree (`.dts`/`.dtsi`/`.dtb`) and list nodes or search by node name, label, `compatible` string, or property.",
            "inputSchema": { "type": "object", "properties": {
                "path": { "type": "string", "description": "Repo-relative path to .dts, .dtsi, or .dtb file" },
                "query": { "type": "string", "description": "Optional filter matching node path, label, property name, or value (e.g. compatible string)" },
                "limit": { "type": "number", "description": "Max nodes to show (1-100, default 25)" }
            }, "required": ["path"] }
        },
        {
            "name": "dmp_summary",
            "description": "Inspect a Windows minidump (`.dmp`/`.mdmp`): OS/arch/PID/threads/exception flag, memory regions, loaded modules, and optional virtual-address-to-module resolution.",
            "inputSchema": { "type": "object", "properties": {
                "path": { "type": "string", "description": "Repo-relative path to .dmp or .mdmp file" },
                "address": { "type": "string", "description": "Optional hex virtual address (e.g. '0x7ff612345678') to resolve to a loaded module + offset" },
                "moduleFilter": { "type": "string", "description": "Optional module filename substring filter" },
                "limit": { "type": "number", "description": "Max modules to list (1-100, default 30)" }
            }, "required": ["path"] }
        },
        {
            "name": "csv_profile",
            "description": "Profile a large CSV/TSV telemetry or data file: delimiter, header, row/column counts, numeric column min/max/avg stats, and bounded sample rows.",
            "inputSchema": { "type": "object", "properties": {
                "path": { "type": "string", "description": "Repo-relative path to CSV/TSV file" },
                "sampleRows": { "type": "number", "description": "Sample rows to show (0-30, default 5)" }
            }, "required": ["path"] }
        },
        {
            "name": "ui_open_location",
            "description": "Ask the running Git Graph Studio desktop app to open a file at a specific 1-based line and column for human visual inspection.",
            "inputSchema": { "type": "object", "properties": {
                "path": { "type": "string", "description": "Repo-relative file path" },
                "line": { "type": "number", "description": "1-based line number (default 1)" },
                "column": { "type": "number", "description": "1-based column number (default 1)" }
            }, "required": ["path"] }
        },
        {
            "name": "ui_show_relation_graph",
            "description": "Ask the running Git Graph Studio desktop app to visualize a symbol in its interactive Relation Graph canvas.",
            "inputSchema": { "type": "object", "properties": {
                "symbol": { "type": "string", "description": "Symbol name to root the Relation Graph on" },
                "direction": { "type": "string", "description": "Relation direction (default callsAndCallers)" }
            }, "required": ["symbol"] }
        },
        {
            "name": "ui_open_diff",
            "description": "Ask the running Git Graph Studio desktop app to open a git diff or side-by-side comparison view.",
            "inputSchema": { "type": "object", "properties": {
                "leftPath": { "type": "string", "description": "Repo-relative file path (or left file in a two-file compare)" },
                "rightPath": { "type": "string", "description": "Optional right file path for side-by-side comparison" }
            }, "required": ["leftPath"] }
        }
    ])
}

fn error_response(id: Value, code: i64, message: &str) -> String {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } }).to_string()
}

/// The bounded top-N selection behind `analysis_metrics`: rows are offered one at a
/// time (a workspace streams them file by file) and only the best `limit` survive.
/// Ordering matches the old full sort — hotspot first, complexity breaking ties, and
/// the earlier row winning a full tie — without ever holding the whole set.
struct TopRows {
    limit: usize,
    /// A min-heap of the survivors under the ranking: the root is always the worst
    /// row kept, the one a full heap drops.
    heap: BinaryHeap<RankedRow>,
    seq: usize,
}

struct RankedRow {
    row: MetricRow,
    seq: usize,
}

impl PartialEq for RankedRow {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == std::cmp::Ordering::Equal
    }
}
impl Eq for RankedRow {}
impl Ord for RankedRow {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        // "Greater" is the WORSE row, so the heap's root stays the worst survivor.
        // The full-tie break prefers the earlier row (the stable sort's answer): a
        // later arrival is the worse one — dropped first, sorted last.
        other
            .row
            .hotspot
            .cmp(&self.row.hotspot)
            .then_with(|| other.row.complexity.cmp(&self.row.complexity))
            .then_with(|| self.seq.cmp(&other.seq))
    }
}
impl PartialOrd for RankedRow {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl TopRows {
    fn new(limit: usize) -> TopRows {
        TopRows {
            limit,
            heap: BinaryHeap::new(),
            seq: 0,
        }
    }

    fn offer(&mut self, row: MetricRow) {
        let seq = self.seq;
        self.seq += 1;
        self.heap.push(RankedRow { row, seq });
        if self.heap.len() > self.limit {
            self.heap.pop();
        }
    }

    fn into_sorted(mut self) -> Vec<MetricRow> {
        let mut rows: Vec<RankedRow> = self.heap.drain().collect();
        // Ascending in the ranking order (where "greater" is the worse row) — the
        // answer reads best first, full ties back in stream order.
        rows.sort();
        rows.into_iter().map(|ranked| ranked.row).collect()
    }
}

/// The workflow guidance the initialize handshake hands the model: what this server
/// indexes and which tool serves which step of a code task. This is the lever that
/// turns the tool catalogue from available to actually used well — written for token
/// economy: start small, drill down, page deliberately, never ask for a flood.
const MCP_INSTRUCTIONS: &str = "\
Git Graph Studio's semantic code index, analysis engine, and binary engineering parsers \
over this repository. The index is persistent and warm — prefer these tools over \
reading files blind or grepping.\n\n\
HOW TO SEE THE PROJECT (cheapest first): `project_overview` draws the whole picture in \
one small answer. Drill down via `directory_tree` → `file_outline` → `symbol_context` \
→ `read_file` (line window). Never page a whole workspace when a bounded level answers.\n\n\
Suggested workflow:\n\
- BEFORE editing: `symbol_context` / `symbol_references` / `analysis_call_graph` for \
blast radius; `compile_context` on C/C++ files to check active `#ifdef` branches and \
macro expansions; `git_blame_symbol` for historical intent.\n\
- REFACTORING: use `symbol_rename(dryRun=true)` to preview conflicts and sites, then \
`symbol_rename(dryRun=false)` for atomic, encoding-preserving renames.\n\
- AFTER editing: call `index_refresh` on modified paths, then `git_diff_impact`, \
`analysis_dead_code`, and `analysis_security` to self-check regressions.\n\
- BINARY & SYSTEMS FILES: use `can_log_summary` / `dbc_lookup` / `can_signal_query` for \
CAN traces (`.blf`/`.asc`/`.dbc`), `elf_inspect` / `elf_diff` for firmware size, \
`dts_inspect` for Device Trees, `dmp_summary` for Windows minidumps, and `csv_profile` \
for large CSV/TSV logs.\n\
- DESKTOP HANDOFF: call `ui_open_location`, `ui_show_relation_graph`, or `ui_open_diff` \
to open findings directly in Git Graph Studio for fast human visual review.";

/// The `--mcp` entry: read lines from stdin, answer on stdout, log to stderr. Returns the
/// process exit code (0 once stdin ends).
pub fn run(folder: &str) -> Result<i32, String> {
    let server = McpServer::start(folder)?;
    eprintln!(
        "[mcp] git-graph-studio {} serving {}",
        env!("CARGO_PKG_VERSION"),
        server.root
    );
    // The session's first log row — the page shows when (and from where) the bridge ran.
    server.log_call(
        "(start)",
        &json!({ "root": server.root, "version": env!("CARGO_PKG_VERSION") }),
        true,
        std::time::Duration::ZERO,
    );
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    for line in stdin.lock().lines() {
        let line = line.map_err(|e| format!("stdin: {e}"))?;
        if let Some(reply) = server.handle_line(&line) {
            writeln!(stdout, "{reply}").map_err(|e| format!("stdout: {e}"))?;
            stdout.flush().map_err(|e| format!("stdout: {e}"))?;
        }
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn metric_row(name: &str, hotspot: u32, complexity: u32) -> ggs_analysis::metrics::MetricRow {
        ggs_analysis::metrics::MetricRow {
            path: "src/lib.rs".to_owned(),
            name: name.to_owned(),
            kind: "function".to_owned(),
            container: None,
            line: 1,
            lines: 3,
            params: 0,
            complexity,
            nesting: 0,
            refs: 0,
            hotspot,
            cognitive: None,
            halstead: None,
            lloc: None,
            mi: None,
        }
    }

    #[test]
    fn the_top_rows_heap_keeps_the_best_and_reads_ties_in_stream_order() {
        // Five rows for a limit of three: the two weakest (lowest hotspot) drop, and a
        // full tie is won by the earlier row — kept over a later twin, sorted first.
        let mut top = TopRows::new(3);
        top.offer(metric_row("cold", 1, 1));
        top.offer(metric_row("hot", 100, 10));
        top.offer(metric_row("tie-early", 50, 5));
        top.offer(metric_row("warm", 60, 6));
        top.offer(metric_row("tie-late", 50, 5));
        let rows = top.into_sorted();
        let names: Vec<&str> = rows.iter().map(|row| row.name.as_str()).collect();
        assert_eq!(names, vec!["hot", "warm", "tie-early"]);
    }

    fn scratch_server() -> (tempfile::TempDir, McpServer) {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("src").join("lib.rs");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(
            &file,
            "pub fn alpha() { beta(); }\nfn beta() {}\nfn orphan() {}\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("other.rs"),
            "fn alpha() { alpha(); }\nlet password = \"hunter2-super-secret-value\";\n",
        )
        .unwrap();
        // The one cross-file call: the module graph's material.
        std::fs::write(
            dir.path().join("src").join("caller.rs"),
            "pub fn entry() { beta(); }\n",
        )
        .unwrap();
        let home = tempfile::tempdir().unwrap();
        let index = Arc::new(SymbolIndex::with_home(home.path().to_owned()));
        let root = dir.path().display().to_string();
        index.build_blocking(None, &root, None).unwrap();
        let analysis = Arc::new(AnalysisIndex::new());
        analysis.build_blocking(None, &root, None).unwrap();
        let log = tempfile::tempdir().unwrap();
        let server = McpServer::with_parts(&root, index, analysis, log.path().join("mcp.log"));
        (dir, server)
    }

    #[test]
    fn the_call_log_survives_a_multibyte_brief() {
        // The brief used to truncate at a raw byte: a long CJK argument put the cut
        // inside a multi-byte character, String::truncate PANICKED, and the panic
        // unwound out of `run` — the whole MCP server died mid-session.
        let (dir, server) = scratch_server();
        let query = "仓颉".repeat(40); // 240 bytes — the 120-byte cut lands inside a char
        let line = format!(
            r#"{{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{{"name":"search_text","arguments":{{"query":"{query}"}}}}}}"#
        );
        let answer = reply(&server, &line);
        // Whatever the tool answered, the server lived — and the log records the call.
        assert!(
            answer["result"].is_object() || answer["error"].is_object(),
            "{answer}"
        );
        let log = std::fs::read_to_string(&server.log_path).expect("the call log");
        assert!(log.contains("search_text"), "{log}");
        let _ = &dir;
    }

    fn reply(server: &McpServer, line: &str) -> Value {
        serde_json::from_str(&server.handle_line(line).expect("a request answers")).unwrap()
    }

    fn call(server: &McpServer, tool: &str, args: Value) -> String {
        let response = reply(
			server,
			&json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": tool, "arguments": args } }).to_string(),
		);
        assert!(
            response.get("error").is_none(),
            "tool call failed: {response}"
        );
        response["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    #[test]
    fn the_initialize_handshake_answers_capabilities_and_info() {
        let (_dir, server) = scratch_server();
        let response = reply(
            &server,
            r#"{"jsonrpc":"2.0","id":7,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}"#,
        );
        assert_eq!(response["id"], json!(7));
        assert_eq!(response["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(response["result"]["serverInfo"]["name"], "git-graph-studio");
        assert!(response["result"]["capabilities"]["tools"].is_object());
        // The workflow guidance rides the handshake — the lever that turns the tool
        // catalogue from available to used well.
        let instructions = response["result"]["instructions"]
            .as_str()
            .unwrap_or_default();
        assert!(instructions.contains("BEFORE editing"), "{instructions}");
        assert!(
            instructions.contains("analysis_dead_code"),
            "{instructions}"
        );
    }

    #[test]
    fn notifications_and_blank_lines_answer_nothing() {
        let (_dir, server) = scratch_server();
        assert!(server.handle_line("").is_none());
        assert!(server
            .handle_line(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)
            .is_none());
    }

    #[test]
    fn broken_lines_and_unknown_methods_answer_protocol_errors() {
        let (_dir, server) = scratch_server();
        let parsed: Value =
            serde_json::from_str(&server.handle_line("{ not json").unwrap()).unwrap();
        assert_eq!(parsed["error"]["code"], -32700);
        let parsed: Value = serde_json::from_str(
            &server
                .handle_line(r#"{"jsonrpc":"2.0","id":2,"method":"unknown/method"}"#)
                .unwrap(),
        )
        .unwrap();
        assert_eq!(parsed["error"]["code"], -32601);
        let parsed: Value = serde_json::from_str(
            &server
                .handle_line(
                    r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"nope"}}"#,
                )
                .unwrap(),
        )
        .unwrap();
        assert_eq!(parsed["error"]["code"], -32602);
    }

    #[test]
    fn tools_list_names_the_catalogue() {
        let (_dir, server) = scratch_server();
        let response = reply(&server, r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#);
        let names: Vec<&str> = response["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            names,
            [
                "project_overview",
                "directory_tree",
                "file_outline",
                "symbol_lookup",
                "symbol_references",
                "search_symbols",
                "read_file",
                "search_text",
                "index_status",
                "analysis_call_graph",
                "analysis_call_path",
                "analysis_module_graph",
                "analysis_module_edge_detail",
                "analysis_metrics",
                "analysis_dead_code",
                "analysis_security",
                "analysis_import_graph",
                "analysis_import_cycles",
                "symbol_context",
                "symbol_relations",
                "file_dependencies",
                "git_status",
                "git_log",
                "index_refresh",
                "symbol_rename",
                "compile_context",
                "git_diff_impact",
                "git_blame_symbol",
                "git_commit_detail",
                "can_log_summary",
                "can_signal_query",
                "dbc_lookup",
                "elf_inspect",
                "elf_diff",
                "dts_inspect",
                "dmp_summary",
                "csv_profile",
                "ui_open_location",
                "ui_show_relation_graph",
                "ui_open_diff"
            ]
        );
    }

    #[test]
    fn p0_p1_and_protocol_tools_work_end_to_end() {
        let (dir, server) = scratch_server();

        // Prompts & Resources
        let prompts = reply(&server, r#"{"jsonrpc":"2.0","id":10,"method":"prompts/list"}"#);
        assert!(prompts["result"]["prompts"].as_array().unwrap().len() >= 6);
        let got_prompt = reply(
            &server,
            r#"{"jsonrpc":"2.0","id":11,"method":"prompts/get","params":{"name":"blast-radius","arguments":{"target":"alpha"}}}"#,
        );
        assert!(got_prompt["result"]["messages"][0]["content"]["text"]
            .as_str()
            .unwrap()
            .contains("alpha"));
        let resources = reply(&server, r#"{"jsonrpc":"2.0","id":12,"method":"resources/list"}"#);
        assert!(resources["result"]["resources"].as_array().unwrap().len() >= 3);
        let ov_res = reply(
            &server,
            r#"{"jsonrpc":"2.0","id":13,"method":"resources/read","params":{"uri":"ggs://workspace/overview"}}"#,
        );
        assert!(ov_res["result"]["contents"][0]["text"]
            .as_str()
            .unwrap()
            .contains("indexed file(s)"));

        // symbol_rename dryRun & apply + index_refresh
        let preview = call(
            &server,
            "symbol_rename",
            json!({ "oldName": "orphan", "newName": "renamed_orphan", "dryRun": true }),
        );
        assert!(preview.contains("conflicts: none"), "{preview}");
        let applied = call(
            &server,
            "symbol_rename",
            json!({ "oldName": "orphan", "newName": "renamed_orphan", "dryRun": false }),
        );
        assert!(applied.contains("1 occurrence(s) rewritten"), "{applied}");
        let lookup_new = call(&server, "symbol_lookup", json!({ "name": "renamed_orphan" }));
        assert!(lookup_new.contains("renamed_orphan"), "{lookup_new}");

        // index_refresh on newly created file
        std::fs::write(dir.path().join("src/fresh.rs"), "pub fn brand_new_fn() {}\n").unwrap();
        let refreshed = call(&server, "index_refresh", json!({ "paths": ["src/fresh.rs"] }));
        assert!(refreshed.contains("Index refreshed"), "{refreshed}");
        let lookup_fresh = call(&server, "symbol_lookup", json!({ "name": "brand_new_fn" }));
        assert!(lookup_fresh.contains("brand_new_fn"), "{lookup_fresh}");

        // compile_context with .ggs/conditions.json & macro expansion
        std::fs::create_dir_all(dir.path().join(".ggs")).unwrap();
        std::fs::write(
            dir.path().join(".ggs/conditions.json"),
            r#"{"macros":{"FEATURE_OFF":null,"FEATURE_ON":1}}"#,
        )
        .unwrap();
        std::fs::write(
            dir.path().join("src/cfg.c"),
            "#define SCALE(x) ((x) * 2)\n#ifdef FEATURE_OFF\nint dead = 1;\n#endif\n",
        )
        .unwrap();
        let _ = call(&server, "index_refresh", json!({ "paths": ["src/cfg.c"] }));
        let cc = call(
            &server,
            "compile_context",
            json!({ "path": "src/cfg.c", "macroName": "SCALE", "callLine": "int y = SCALE(val);" }),
        );
        assert!(cc.contains("lines 3-3"), "{cc}");
        assert!(cc.contains("((val) * 2)"), "{cc}");

        // P1 Binary & Engineering Senses: DBC, DTS, CSV
        std::fs::write(
            dir.path().join("bus.dbc"),
            "VERSION \"1.0\"\nBU_: ECU1\nBO_ 256 EngineData: 8 ECU1\n SG_ EngineSpeed : 0|16@1+ (0.25,0) [0|8000] \"rpm\" Vector__XXX\n",
        )
        .unwrap();
        let dbc = call(&server, "dbc_lookup", json!({ "path": "bus.dbc", "query": "0x100" }));
        assert!(dbc.contains("EngineSpeed"), "{dbc}");
        assert!(dbc.contains("rpm"), "{dbc}");

        std::fs::write(
            dir.path().join("board.dts"),
            "/dts-v1/;\n/ {\n    model = \"TestBoard\";\n    uart0: serial@1000 {\n        compatible = \"ns16550a\";\n    };\n};\n",
        )
        .unwrap();
        let dts = call(&server, "dts_inspect", json!({ "path": "board.dts", "query": "ns16550a" }));
        assert!(dts.contains("serial@1000"), "{dts}");

        std::fs::write(
            dir.path().join("telemetry.csv"),
            "t_s,speed,temp\n0.0,10.0,40.5\n0.1,20.0,41.5\n0.2,30.0,42.5\n",
        )
        .unwrap();
        let csv = call(&server, "csv_profile", json!({ "path": "telemetry.csv" }));
        assert!(csv.contains("speed (numeric)"), "{csv}");
        assert!(csv.contains("max=30.0000"), "{csv}");
    }

    #[test]
    fn lookup_references_outline_search_and_status_answer_over_the_index() {
        let (_dir, server) = scratch_server();
        let lookup = call(&server, "symbol_lookup", json!({ "name": "beta" }));
        assert!(lookup.contains("function beta — src/lib.rs:2"), "{lookup}");

        let references = call(&server, "symbol_references", json!({ "name": "alpha" }));
        assert!(references.contains("src/lib.rs:1:8"), "{references}");
        assert!(
            references.contains("other.rs:1:4") && references.contains("other.rs:1:14"),
            "{references}"
        );

        // file_outline: one file's declarations, containers and ref counts included.
        let outline = call(&server, "file_outline", json!({ "path": "src/lib.rs" }));
        assert!(outline.contains("src/lib.rs — 3 symbol(s):"), "{outline}");
        assert!(
            outline.contains("function alpha  line 1  refs 2"),
            "{outline}"
        );
        assert!(
            outline.contains("function beta  line 2  refs 2"),
            "{outline}"
        );
        let missing = call(&server, "file_outline", json!({ "path": "missing.rs" }));
        assert!(missing.contains("The index has no file at"), "{missing}");

        let search = call(&server, "search_symbols", json!({ "query": "ALP" }));
        assert!(
            search.contains("alpha") && search.contains("src/lib.rs"),
            "{search}"
        );

        let status = call(&server, "index_status", json!({}));
        assert!(status.contains("state \"ready\""), "{status}");
        assert!(status.contains("symbols 6"), "{status}");
    }

    /// Token economy's entry rung: whatever the workspace's size, `project_overview`
    /// answers the whole picture within the Top-N caps — totals, mixes, directories,
    /// hubs, module edges, dead count — each line naming its drill-down.
    #[test]
    fn project_overview_answers_the_whole_picture_in_one_bounded_answer() {
        let (_dir, server) = scratch_server();
        let overview = call(&server, "project_overview", json!({}));
        assert!(
            overview.contains("index \"ready\" — 3 indexed file(s), 6 symbol(s)"),
            "{overview}"
        );
        assert!(overview.contains("languages (symbols): rs 6"), "{overview}");
        assert!(overview.contains("kinds: function 5"), "{overview}");
        assert!(
            overview.contains("top directories by symbols"),
            "{overview}"
        );
        assert!(
            overview.contains("src — 2 file(s), 4 symbol(s)"),
            "{overview}"
        );
        assert!(
            overview.contains("(root) — 1 file(s), 2 symbol(s)"),
            "{overview}"
        );
        assert!(overview.contains("hub files by declarations"), "{overview}");
        assert!(overview.contains("src/lib.rs — 3 symbol(s)"), "{overview}");
        assert!(
            overview.contains("hub names by files containing them"),
            "{overview}"
        );
        assert!(overview.contains("alpha — 2 file(s)"), "{overview}");
        assert!(overview.contains("module graph:"), "{overview}");
        assert!(overview.contains("other.rs → src") || overview.contains("src → other.rs"), "{overview}");
        assert!(overview.contains("dead code: 1 candidate(s)"), "{overview}");
        assert!(
            overview.contains("drill down: directory_tree"),
            "{overview}"
        );
        assert!(
            overview.lines().count() <= 80,
            "the answer stays bounded: {} lines",
            overview.lines().count()
        );
    }

    /// The ladder's second rung: per-directory counts, children ranked by symbols,
    /// depth expanding below the asked path — and a miss answers helpful text.
    #[test]
    fn directory_tree_walks_levels_ranked_and_scoped() {
        let (_dir, server) = scratch_server();
        let root = call(&server, "directory_tree", json!({}));
        assert!(root.contains("(root) — 3 file(s), 6 symbol(s):"), "{root}");
        assert!(root.contains("src/ — 2 file(s), 4 symbol(s)"), "{root}");
        assert!(root.contains("other.rs — 2 symbol(s)"), "{root}");

        let deep = call(
            &server,
            "directory_tree",
            json!({ "path": "src", "depth": 2 }),
        );
        assert!(deep.contains("src — 2 file(s), 4 symbol(s):"), "{deep}");
        // Files rank by declarations: lib.rs (3) before caller.rs (1).
        let lib = deep.find("lib.rs").unwrap();
        let caller = deep.find("caller.rs").unwrap();
        assert!(lib < caller, "{deep}");
        assert!(!deep.contains("other.rs"), "stays under src/: {deep}");

        let missing = call(&server, "directory_tree", json!({ "path": "nope" }));
        assert!(
            missing.contains("The index has no files under"),
            "{missing}"
        );
    }

    /// Each level caps at `top` rows and names the remainder — the caller chooses the
    /// answer's size, never the workspace.
    #[test]
    fn directory_tree_caps_each_level_and_names_the_remainder() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["a", "b", "c"] {
            let folder = dir.path().join(name);
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(folder.join("mod.rs"), "fn x() {}\n").unwrap();
        }
        let home = tempfile::tempdir().unwrap();
        let index = Arc::new(SymbolIndex::with_home(home.path().to_owned()));
        let root = dir.path().display().to_string();
        index.build_blocking(None, &root, None).unwrap();
        let analysis = Arc::new(AnalysisIndex::new());
        let log = tempfile::tempdir().unwrap();
        let server = McpServer::with_parts(&root, index, analysis, log.path().join("mcp.log"));

        let capped = call(&server, "directory_tree", json!({ "top": 2 }));
        assert!(
            capped.contains("… +1 more — raise top or drill with path"),
            "{capped}"
        );
        let full = call(&server, "directory_tree", json!({ "top": 3 }));
        assert!(full.contains("c/ —"), "{full}");
        assert!(!full.contains("+1 more"), "{full}");
    }

    #[test]
    fn empty_answers_stay_helpful_text_not_errors() {
        let (_dir, server) = scratch_server();
        assert!(call(&server, "symbol_lookup", json!({ "name": "missing" }))
            .contains("No symbol named"));
        assert!(
            call(&server, "symbol_references", json!({ "name": "missing" }))
                .contains("No whole-word occurrences")
        );
        assert!(call(&server, "search_symbols", json!({ "query": "zzz" }))
            .contains("No symbol name contains"));
    }

    #[test]
    fn read_file_refuses_a_binary_file_and_serves_text() {
        let (dir, server) = scratch_server();
        // A PNG header: a NUL within the first window is git's own binary heuristic, and
        // a lossy decode would hand the model a blob of U+FFFD.
        std::fs::write(
            dir.path().join("logo.png"),
            b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR",
        )
        .unwrap();
        let refused = call(&server, "read_file", json!({ "path": "logo.png" }));
        assert!(refused.contains("binary file"), "{refused}");
        assert!(refused.contains("16 bytes"), "{refused}");
        assert!(!refused.contains('\u{FFFD}'), "{refused}");
        // A text file passes through whole.
        let text = call(&server, "read_file", json!({ "path": "src/lib.rs" }));
        assert!(text.contains("pub fn alpha()"), "{text}");
    }

    #[test]
    fn read_and_search_tools_serve_files_and_text() {
        let (_dir, server) = scratch_server();
        let read = call(&server, "read_file", json!({ "path": "src/lib.rs" }));
        assert!(read.contains("src/lib.rs — lines 1–4 of 4"), "{read}");
        assert!(read.contains("pub fn alpha()"), "{read}");
        // A line window shows just those lines, 1-based and inclusive.
        let window = call(
            &server,
            "read_file",
            json!({ "path": "src/lib.rs", "startLine": 2, "endLine": 2 }),
        );
        assert!(window.contains("lines 2–2 of"), "{window}");
        assert!(!window.contains("pub fn alpha"), "{window}");
        // Failures stay in-band text, and the path may never leave the repository — the
        // escape probe points at a file that really exists outside the root.
        assert!(call(&server, "read_file", json!({ "path": "missing.rs" }))
            .contains("No readable file"));
        let outside = std::env::temp_dir().join("ggs-mcp-escape-test.txt");
        std::fs::write(&outside, "secret").unwrap();
        let escaped = call(
            &server,
            "read_file",
            json!({ "path": "../ggs-mcp-escape-test.txt" }),
        );
        let _ = std::fs::remove_file(&outside);
        assert!(
            escaped.contains("escapes the served repository"),
            "{escaped}"
        );

        let search = call(&server, "search_text", json!({ "query": "ALPHA" }));
        assert!(search.contains("src/lib.rs:1"), "{search}");
        assert!(search.contains("other.rs:1"), "{search}");
        let narrowed = call(
            &server,
            "search_text",
            json!({ "query": "alpha", "path": "other.rs" }),
        );
        assert!(narrowed.contains("other.rs:1"), "{narrowed}");
        assert!(!narrowed.contains("src/lib.rs"), "{narrowed}");
        assert!(
            call(&server, "search_text", json!({ "query": "zzz-nothing" }))
                .contains("No occurrences")
        );

        let imports = call(&server, "analysis_import_graph", json!({}));
        assert!(imports.contains("No import dependencies"), "{imports}");
    }

    #[test]
    fn tool_calls_land_in_the_log() {
        let (_dir, server) = scratch_server();
        call(&server, "symbol_lookup", json!({ "name": "beta" }));
        let failing = reply(
            &server,
            r#"{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"nope"}}"#,
        );
        assert_eq!(failing["error"]["code"], -32602);
        let entries = read_mcp_log(&server.log_path, 100);
        assert_eq!(entries.len(), 2, "{entries:?}");
        assert_eq!(entries[0].tool, "symbol_lookup");
        assert!(entries[0].ok, "the call answered");
        assert!(entries[0].args.contains("beta"), "{:?}", entries[0].args);
        assert_eq!(entries[1].tool, "nope");
        assert!(!entries[1].ok, "the unknown tool is a logged failure");
        // The page's command shape: newest first.
        let mut newest_first = entries.clone();
        newest_first.reverse();
        assert_eq!(newest_first[0].tool, "nope");
    }

    #[test]
    fn the_log_tail_is_capped_and_line_aligned() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mcp.log");
        for i in 0..12 {
            append_log(
                &path,
                json!({ "time": i, "tool": format!("t{i}"), "ok": true, "ms": 0, "args": "" })
                    .to_string(),
            );
        }
        let entries = read_mcp_log(&path, 5);
        assert_eq!(
            entries.iter().map(|e| e.tool.as_str()).collect::<Vec<_>>(),
            ["t7", "t8", "t9", "t10", "t11"],
            "the limit keeps the newest entries, oldest first"
        );

        // The trim keeps within the budget, cut at a line boundary.
        let line = format!("{}\n", "x".repeat(99));
        let big = line.repeat(4000); // 400_000 bytes of 100-byte lines
        let trimmed = trim_log(big.as_bytes());
        assert!(trimmed.len() <= LOG_KEEP_BYTES);
        assert!(
            trimmed.len() >= LOG_KEEP_BYTES - 100,
            "at most one line lost"
        );
        assert_eq!(trimmed.first(), Some(&b'x'), "cut at a line start");
        assert_eq!(trimmed.last(), Some(&b'\n'), "kept whole lines only");
        assert_eq!(trimmed.len() % 100, 0);
        // A log within the budget passes through unchanged.
        assert_eq!(trim_log(line.as_bytes()), line.as_bytes());
    }

    #[test]
    fn the_analysis_tools_answer_over_the_engine() {
        let (_dir, server) = scratch_server();
        let graph = call(&server, "analysis_call_graph", json!({ "name": "alpha" }));
        assert!(graph.contains("function alpha — src/lib.rs:1"), "{graph}");
        assert!(graph.contains("alpha → beta"), "{graph}");

        let modules = call(&server, "analysis_module_graph", json!({}));
        assert!(modules.contains("module(s)"), "{modules}");
        assert!(modules.contains("other.rs → src") || modules.contains("src → other.rs"), "{modules}");
        let narrowed = call(
            &server,
            "analysis_module_graph",
            json!({ "module": "nope" }),
        );
        assert!(narrowed.contains("0 of 0 module edge(s)"), "{narrowed}");

        let metrics = call(&server, "analysis_metrics", json!({ "limit": 10 }));
        // The answer is the ranked top-`limit` itself — the header names the page, the
        // selection never held the workspace's whole row set to rank it.
        assert!(metrics.contains("Top 5 function(s) by hotspot"), "{metrics}");
        assert!(metrics.contains("function alpha"), "{metrics}");
        // The path filter scopes the ranking to one area.
        let scoped = call(&server, "analysis_metrics", json!({ "path": "other.rs" }));
        assert!(
            scoped.contains("Top 1 function(s) under 'other.rs'"),
            "{scoped}"
        );

        let dead = call(&server, "analysis_dead_code", json!({}));
        assert!(dead.contains("function orphan — src/lib.rs:3"), "{dead}");
        assert!(!dead.contains("function alpha"), "{dead}");
        assert!(!dead.contains("function beta"), "{dead}");
        let dead_elsewhere = call(&server, "analysis_dead_code", json!({ "path": "other.rs" }));
        assert!(
            dead_elsewhere.contains("No uncalled declarations found under 'other.rs'"),
            "{dead_elsewhere}"
        );

        let security = call(&server, "analysis_security", json!({}));
        assert!(
            security.contains("[error] secret-looking literal"),
            "{security}"
        );
        assert!(security.contains("SEC-003"), "{security}");
        assert!(security.contains("other.rs:2"), "{security}");
        let warnings_only = call(
            &server,
            "analysis_security",
            json!({ "severity": "warning" }),
        );
        assert!(
            warnings_only.contains("No security rule findings of severity 'warning'"),
            "{warnings_only}"
        );

        let cycles = call(&server, "analysis_import_cycles", json!({}));
        assert!(cycles.contains("No import cycles"), "{cycles}");
    }

    #[test]
    fn symbol_context_makes_one_symbol_understood_over_the_store() {
        // The one-call picture needs a corpus whose call sites do NOT stand on their
        // caller's own declaration line — the store's relation engine (like the app's
        // relation window) reads a declaration line's hit as the declaration, not a
        // use — so the fixture is multi-line on purpose, its own server, its own
        // index (the tool never needs the analysis engine).
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(
            dir.path().join("src").join("lib.rs"),
            "fn worker() -> u32 {\n    helper(1)\n}\n\nfn helper(n: u32) -> u32 {\n    n + 1\n}\n",
        )
        .unwrap();
        let home = tempfile::tempdir().unwrap();
        let index = Arc::new(SymbolIndex::with_home(home.path().to_owned()));
        let root = dir.path().display().to_string();
        index.build_blocking(None, &root, None).unwrap();
        let analysis = Arc::new(AnalysisIndex::new());
        let log = tempfile::tempdir().unwrap();
        let server = McpServer::with_parts(&root, index, analysis, log.path().join("mcp.log"));

        let context = call(&server, "symbol_context", json!({ "name": "worker" }));
        // The declaration: kind, location, span, and the body's own lines.
        assert!(
            context.contains("function worker — src/lib.rs:1, lines 1-3"),
            "{context}"
        );
        assert!(context.contains("fn worker() -> u32 {"), "{context}");
        assert!(context.contains("helper(1)"), "{context}");
        // The relation rings over the store's engine: worker calls helper, and helper's
        // callers name worker back; the absent ring prints nothing.
        assert!(context.contains("callees (1):"), "{context}");
        assert!(context.contains("function helper — src/lib.rs:5"), "{context}");
        let helper = call(&server, "symbol_context", json!({ "name": "helper" }));
        assert!(helper.contains("callers (1):"), "{helper}");
        assert!(helper.contains("function worker — src/lib.rs:1"), "{helper}");
        assert!(!helper.contains("callees ("), "{helper}");
    }

    #[test]
    fn file_dependencies_resolves_one_files_imports_without_the_engine() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("pkg")).unwrap();
        std::fs::write(
            dir.path().join("pkg").join("a.py"),
            "import os\nfrom .helpers import tool\n",
        )
        .unwrap();
        std::fs::write(dir.path().join("pkg").join("helpers.py"), "def tool(): pass\n").unwrap();
        std::fs::write(dir.path().join("pkg").join("__init__.py"), "").unwrap();
        // The index only: the tool's answer never needs the analysis engine.
        let home = tempfile::tempdir().unwrap();
        let index = Arc::new(SymbolIndex::with_home(home.path().to_owned()));
        let root = dir.path().display().to_string();
        index.build_blocking(None, &root, None).unwrap();
        let analysis = Arc::new(AnalysisIndex::new());
        let log = tempfile::tempdir().unwrap();
        let server = McpServer::with_parts(&root, index, analysis, log.path().join("mcp.log"));

        let deps = call(&server, "file_dependencies", json!({ "path": "pkg/a.py" }));
        assert!(deps.contains("pkg/helpers.py"), "{deps}");
        assert!(deps.contains("from \".helpers\""), "{deps}");
        assert!(deps.contains("not workspace files (1): os"), "{deps}");
        let none = call(
            &server,
            "file_dependencies",
            json!({ "path": "pkg/helpers.py" }),
        );
        assert!(none.contains("imports nothing this workspace names."), "{none}");
    }

    /// Token economy: a read without a line range takes a look (400 lines), not the
    /// whole file, and the answer says how to continue; an explicit startLine serves
    /// the rest (its own window capped at the read budget).
    #[test]
    fn read_file_defaults_to_a_look_not_the_whole_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("big.rs");
        let body: String = (1..=1000)
            .map(|line| format!("// line {line}"))
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(&file, &body).unwrap();
        let home = tempfile::tempdir().unwrap();
        let index = Arc::new(SymbolIndex::with_home(home.path().to_owned()));
        let root = dir.path().display().to_string();
        index.build_blocking(None, &root, None).unwrap();
        let analysis = Arc::new(AnalysisIndex::new());
        let log = tempfile::tempdir().unwrap();
        let server = McpServer::with_parts(&root, index, analysis, log.path().join("mcp.log"));

        let look = call(&server, "read_file", json!({ "path": "big.rs" }));
        assert!(look.contains("lines 1–400 of 1000"), "{}", &look[..200]);
        assert!(look.contains("continue with startLine = 401"), "{look}");
        assert!(
            !look.contains("line 401\n"),
            "the default window stops at 400"
        );

        let rest = call(
            &server,
            "read_file",
            json!({ "path": "big.rs", "startLine": 401 }),
        );
        assert!(rest.contains("lines 401–1000 of 1000"), "{rest}");
        assert!(rest.contains("line 1000"), "{rest}");
    }

    /// `symbol_references` pages a common name's flood: the header states the exact
    /// total, the trailer names the offset that reaches the rest, and the named offset
    /// picks up exactly where the page stopped. `pathPrefix` narrows both the total
    /// and the hits.
    #[test]
    fn symbol_references_pages_the_flood_with_offset_continuation() {
        let dir = tempfile::tempdir().unwrap();
        let mut hot = String::new();
        for line in 1..=420 {
            hot.push_str(&format!("pub fn caller{line}() {{ alpha(); }}\n"));
        }
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src").join("hot.rs"), &hot).unwrap();
        std::fs::write(dir.path().join("quiet.rs"), "fn quiet() { alpha(); }\n").unwrap();
        let home = tempfile::tempdir().unwrap();
        let index = Arc::new(SymbolIndex::with_home(home.path().to_owned()));
        let root = dir.path().display().to_string();
        index.build_blocking(None, &root, None).unwrap();
        let analysis = Arc::new(AnalysisIndex::new());
        let log = tempfile::tempdir().unwrap();
        let server = McpServer::with_parts(&root, index, analysis, log.path().join("mcp.log"));

        // Files arrive path-sorted (quiet.rs before src/hot.rs), hits in line order —
        // the default page is quiet.rs's one hit plus hot.rs lines 1..99.
        let flooded = call(&server, "symbol_references", json!({ "name": "alpha" }));
        assert!(
            flooded.starts_with("421 occurrence(s)"),
            "{}",
            &flooded[..120]
        );
        assert!(
            flooded.contains("+321 more — repeat with offset = 100"),
            "{flooded}"
        );

        // The named offset continues exactly: hot.rs:100 on, hot.rs:99 and quiet.rs off.
        let next = call(
            &server,
            "symbol_references",
            json!({ "name": "alpha", "offset": 100, "limit": 50 }),
        );
        assert!(next.contains("src/hot.rs:100:"), "{next}");
        assert!(!next.contains("src/hot.rs:99:"), "{next}");
        assert!(!next.contains("quiet.rs"), "{next}");
        assert!(
            next.contains("+271 more — repeat with offset = 150"),
            "{next}"
        );

        let narrowed = call(
            &server,
            "symbol_references",
            json!({ "name": "alpha", "pathPrefix": "src/" }),
        );
        assert!(
            narrowed.starts_with("420 occurrence(s)"),
            "{}",
            &narrowed[..120]
        );
        assert!(narrowed.contains("src/hot.rs:"), "{narrowed}");
        assert!(!narrowed.contains("quiet.rs"), "{narrowed}");

        // The top-100 window contract for search_symbols: the store fetches at most
        // the first hundred matches, `limit` shows a page of them, `offset` pages
        // inside the window — deeper than it, narrow the query.
        let symbols = call(
            &server,
            "search_symbols",
            json!({ "query": "caller", "limit": 50 }),
        );
        assert!(
            symbols.starts_with("100+ symbol(s) matching 'caller':"),
            "{symbols}"
        );
        assert!(symbols.contains("+50 more — repeat with offset = 50"), "{symbols}");
        let second = call(
            &server,
            "search_symbols",
            json!({ "query": "caller", "limit": 50, "offset": 50 }),
        );
        assert!(second.contains("caller51"), "{second}");
        assert!(second.contains("caller100"), "{second}");
        assert!(!second.contains("caller101"), "{second}");
        let last = call(
            &server,
            "search_symbols",
            json!({ "query": "caller", "offset": 419 }),
        );
        assert!(last.contains("holds no page at offset 419"), "{last}");
    }

    #[test]
    fn mcp_fragment_search_pcre_relations_depth_and_metrics_filter_work() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::create_dir_all(dir.path().join("vendor")).unwrap();
        std::fs::write(
            dir.path().join("src").join("motor.c"),
            "\
// target_word in comment
int CalculateMotorSpeed(int rpm)
{
    int target_word = rpm;
    if (rpm > 10) {
        if (rpm > 100) {
            return target_word * 2;
        }
    }
    return target_word;
}
int mid_step(int x)
{
    return CalculateMotorSpeed(x);
}
int top_step(int x)
{
    return mid_step(x);
}
",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("vendor").join("noise.c"),
            "int vendor_caller(int x)\n{\n    return CalculateMotorSpeed(x);\n}\n",
        )
        .unwrap();

        let home = tempfile::tempdir().unwrap();
        let index = Arc::new(SymbolIndex::with_home(home.path().to_owned()));
        let root = dir.path().display().to_string();
        index.build_blocking(None, &root, None).unwrap();
        let analysis = Arc::new(AnalysisIndex::new());
        analysis.build_blocking(None, &root, None).unwrap();
        let log = tempfile::tempdir().unwrap();
        let server = McpServer::with_parts(&root, index, analysis, log.path().join("mcp.log"));

        // 1. Fragment search in search_symbols
        let frag = call(&server, "search_symbols", json!({ "query": "CalcMotSpd" }));
        assert!(frag.contains("CalculateMotorSpeed"), "{frag}");

        // 2. PCRE + skipComments in search_text
        let code_only = call(
            &server,
            "search_text",
            json!({ "query": "target_word(?=\\s*=)", "isRegex": true, "skipComments": true }),
        );
        assert!(code_only.contains("1 occurrence(s)"), "{code_only}");
        assert!(code_only.contains("src/motor.c:4:"), "{code_only}");

        // 3. Multi-depth symbol_relations with excludePaths
        let rel = call(
            &server,
            "symbol_relations",
            json!({
                "name": "CalculateMotorSpeed",
                "direction": "callers",
                "maxDepth": 2,
                "excludePaths": ["vendor/"]
            }),
        );
        assert!(rel.contains("[d=1]") && rel.contains("mid_step"), "{rel}");
        assert!(rel.contains("[d=2]") && rel.contains("top_step"), "{rel}");
        assert!(!rel.contains("vendor_caller"), "{rel}");

        // 4. Metrics threshold filter in analysis_metrics
        let high = call(&server, "analysis_metrics", json!({ "minComplexity": 3 }));
        assert!(high.contains("CalculateMotorSpeed"), "{high}");
        assert!(!high.contains("mid_step"), "{high}");
    }
}
