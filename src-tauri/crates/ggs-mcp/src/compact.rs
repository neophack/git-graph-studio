//! Token-efficient code comprehension tools (`file_skeleton`, `code_slice`, `read_symbols`)
//! and compact formatting helpers designed to deliver ~10x fewer tokens with higher semantic
//! signal per call.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use serde_json::Value;

use ggs_index::symbols::relations::{relation_children, RelationKind, RelationNode};

use crate::McpServer;

/// Conservative token estimator (~4 UTF-8 bytes per token for code/English, slightly higher
/// for CJK). Used strictly to enforce caller `tokenBudget` / `maxTokens` caps.
#[inline]
pub(crate) fn estimate_tokens(text: &str) -> usize {
    text.len().div_ceil(4)
}

/// Short kind tag to cut repetitive boilerplate in dense listings.
#[inline]
pub(crate) fn short_kind(kind: &str) -> &str {
    match kind {
        "function" => "fn",
        "method" => "fn",
        "interface" => "iface",
        "variable" => "var",
        "constant" => "const",
        "module" => "mod",
        other => other,
    }
}

/// Truncate a single line safely on a UTF-8 char boundary.
pub(crate) fn truncate_line(line: &str, max_chars: usize) -> String {
    let trimmed = line.trim_end_matches('\r');
    let mut chars = trimmed.chars();
    let mut out = String::new();
    for _ in 0..max_chars {
        match chars.next() {
            Some(c) => out.push(c),
            None => return out,
        }
    }
    if chars.next().is_some() {
        out.push('…');
    }
    out
}

/// Collapse a multi-line declaration signature (starting at 0-based `start_line`) into a
/// single crisp, whitespace-normalized line without the function/type body.
pub(crate) fn extract_signature(lines: &[&str], start_line: usize, end_line: usize, max_chars: usize) -> String {
    if start_line >= lines.len() {
        return String::new();
    }
    let last = end_line.min(lines.len().saturating_sub(1));
    // Scan at most 8 lines to capture multi-line parameter lists / return types / where clauses.
    let scan_end = last.min(start_line + 7);
    let mut parts: Vec<String> = Vec::new();
    for &raw in &lines[start_line..=scan_end] {
        let mut s = raw.trim().trim_end_matches('\r');
        if s.is_empty() {
            continue;
        }
        // Strip trailing inline line comment (`// ...`) outside quotes for compactness.
        if let Some(idx) = find_inline_comment(s) {
            s = s[..idx].trim_end();
        }
        // Stop at opening brace `{` (keep what's before it).
        if let Some(brace) = s.find('{') {
            let before = s[..brace].trim_end();
            if !before.is_empty() {
                parts.push(before.to_owned());
            }
            break;
        }
        // Stop at terminating `;` for prototypes / fields / type aliases.
        if let Some(semi) = s.find(';') {
            let before = s[..=semi].trim_end();
            if !before.is_empty() {
                parts.push(before.to_owned());
            }
            break;
        }
        parts.push(s.to_owned());
        // Python/YAML-style colon terminator for `def ...:` / `class ...:`.
        if s.ends_with(':') {
            break;
        }
    }
    let joined = collapse_spaces(&parts.join(" "));
    truncate_line(&joined, max_chars)
}

/// Extract the first meaningful sentence of a doc comment immediately above `start_line`
/// (0-based), if any. Returns `None` when there is no adjacent doc comment.
pub(crate) fn extract_doc_summary(lines: &[&str], start_line: usize, max_chars: usize) -> Option<String> {
    if start_line == 0 || start_line > lines.len() {
        return None;
    }
    let mut doc_lines: Vec<&str> = Vec::new();
    let mut idx = start_line;
    let mut scanned = 0usize;
    while idx > 0 && scanned < 12 {
        idx -= 1;
        scanned += 1;
        let t = lines[idx].trim();
        if t.is_empty() {
            if !doc_lines.is_empty() {
                break;
            }
            continue;
        }
        // Skip attributes/decorators (`#[...]`, `@...`) between doc comment and declaration.
        if t.starts_with("#[") || t.starts_with('@') {
            continue;
        }
        if let Some(rest) = t
            .strip_prefix("///")
            .or_else(|| t.strip_prefix("//!"))
            .or_else(|| t.strip_prefix("/**"))
            .or_else(|| t.strip_prefix("/*"))
            .or_else(|| t.strip_prefix('*'))
            .or_else(|| t.strip_prefix("//"))
            .or_else(|| t.strip_prefix('#'))
        {
            let clean = rest
                .trim_end_matches("*/")
                .trim_start_matches('!')
                .trim();
            if !clean.is_empty() && !clean.starts_with("---") && !clean.starts_with("===") {
                doc_lines.push(clean);
            }
        } else {
            break;
        }
    }
    if doc_lines.is_empty() {
        return None;
    }
    doc_lines.reverse();
    let first = doc_lines[0];
    Some(truncate_line(first, max_chars))
}

/// Strip standalone comment lines and collapse consecutive blank lines from a code slice,
/// preserving line numbers (`L{n}:`) so the AI can still pinpoint edits accurately.
pub(crate) fn format_code_window(
    lines: &[&str],
    start_line_0: usize,
    end_line_0: usize,
    max_lines: usize,
    strip_comments: bool,
) -> (String, usize) {
    let mut out = String::new();
    let mut shown = 0usize;
    let mut in_block_comment = false;
    let mut prev_blank = false;
    let end = end_line_0.min(lines.len().saturating_sub(1));

    for (offset, &raw) in lines[start_line_0..=end].iter().enumerate() {
        let line_no = start_line_0 + offset + 1;
        let line = raw.trim_end_matches('\r');
        let trimmed = line.trim();

        if strip_comments {
            if in_block_comment {
                if trimmed.contains("*/") {
                    in_block_comment = false;
                }
                continue;
            }
            if trimmed.starts_with("/*") {
                if !trimmed.contains("*/") {
                    in_block_comment = true;
                }
                continue;
            }
            if trimmed.starts_with("//") && !trimmed.starts_with("///") {
                continue;
            }
            if trimmed.is_empty() {
                if prev_blank {
                    continue;
                }
                prev_blank = true;
                continue;
            }
            prev_blank = false;
        }

        if shown >= max_lines {
            break;
        }
        out.push_str(&format!("\nL{line_no}: {line}"));
        shown += 1;
    }
    (out, shown)
}

/// Group relation nodes (callers / callees) by file path for ultra-dense output.
pub(crate) fn format_relations_grouped(nodes: &[RelationNode], cap: usize) -> String {
    let mut by_file: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    for node in nodes.iter().take(cap) {
        let container = node
            .container
            .as_deref()
            .map(|c| format!("{c}."))
            .unwrap_or_default();
        let count = if node.edge_count > 1 {
            format!("×{}", node.edge_count)
        } else {
            String::new()
        };
        by_file
            .entry(node.path.as_str())
            .or_default()
            .push(format!("{container}{}:L{}{count}", node.name, node.line + 1));
    }
    let mut out = String::new();
    for (file, items) in by_file {
        out.push_str(&format!("\n  {file}: {}", items.join(", ")));
    }
    out
}

fn find_inline_comment(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut in_str = false;
    let mut quote = 0u8;
    let mut i = 0usize;
    while i + 1 < bytes.len() {
        let b = bytes[i];
        if in_str {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == quote {
                in_str = false;
            }
        } else if b == b'"' || b == b'\'' {
            in_str = true;
            quote = b;
        } else if b == b'/' && bytes[i + 1] == b'/' {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn collapse_spaces(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_space = false;
    for ch in s.chars() {
        if ch.is_whitespace() {
            if !prev_space && !out.is_empty() {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    out
}

impl McpServer {
    /// `file_skeleton`: semantic skeleton of one or more files — imports, type/struct/enum
    /// definitions, function/method signatures (1-line collapsed), optional 1-line doc
    /// summaries, exact `Lstart-Lend` ranges, and ref counts. Compresses files ~8x-15x vs
    /// `read_file` while keeping 100% of API/structural understanding.
    pub(crate) fn tool_file_skeleton(&self, args: &Value) -> Result<String, (i64, String)> {
        let mut paths: Vec<String> = Vec::new();
        if let Some(p) = args.get("path").and_then(Value::as_str) {
            if !p.trim().is_empty() {
                paths.push(p.replace('\\', "/"));
            }
        }
        if let Some(arr) = args.get("paths").and_then(Value::as_array) {
            for v in arr.iter().take(10) {
                if let Some(p) = v.as_str() {
                    let norm = p.replace('\\', "/");
                    if !norm.is_empty() && !paths.contains(&norm) {
                        paths.push(norm);
                    }
                }
            }
        }
        if paths.is_empty() {
            return Err((-32602, "missing argument: path or paths".to_owned()));
        }

        let include_imports = args
            .get("includeImports")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let include_docs = args
            .get("includeDocs")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let max_tokens = args
            .get("maxTokens")
            .and_then(Value::as_u64)
            .unwrap_or(1500)
            .clamp(150, 8000) as usize;
        let max_chars = max_tokens * 4;

        let mut out = String::new();
        let mut total_raw_chars = 0usize;

        for (idx, path) in paths.iter().enumerate() {
            if out.len() >= max_chars {
                out.push_str(&format!(
                    "\n… budget reached ({} file(s) remaining)",
                    paths.len() - idx
                ));
                break;
            }
            let abs = match self.resolve_repo_path(path) {
                Ok(p) => p,
                Err(msg) => {
                    out.push_str(&format!("=== {path} ===\n{msg}\n"));
                    continue;
                }
            };
            let Ok(text) = std::fs::read_to_string(&abs) else {
                out.push_str(&format!("=== {path} ===\nUnreadable file.\n"));
                continue;
            };
            total_raw_chars += text.len();
            let lines: Vec<&str> = text.lines().collect();
            let total_lines = lines.len();
            let ext = path.rsplit_once('.').map(|(_, e)| e).unwrap_or("");

            if !out.is_empty() {
                out.push('\n');
            }
            let rows = self.index.file_symbols(&self.root, path).unwrap_or_default();
            out.push_str(&format!(
                "=== {path} ({total_lines}L, {} sym) ===",
                rows.len()
            ));

            if include_imports {
                let mut imps: Vec<String> = ggs_index::symbols::sites::import_spellings(ext, &text);
                imps.sort();
                imps.dedup();
                if !imps.is_empty() {
                    let sample: Vec<&str> = imps.iter().take(12).map(String::as_str).collect();
                    let extra = if imps.len() > 12 {
                        format!(" +{}", imps.len() - 12)
                    } else {
                        String::new()
                    };
                    out.push_str(&format!("\nimports: {}{extra}", sample.join(", ")));
                }
            }

            if rows.is_empty() {
                out.push_str("\n(no indexed declarations)");
                continue;
            }

            // Group symbols: top-level declarations in line order, with members grouped
            // under their container when a container exists.
            let mut by_container: BTreeMap<Option<&str>, Vec<&ggs_index::symbols::store::FileOutlineRow>> =
                BTreeMap::new();
            for row in &rows {
                by_container
                    .entry(row.container.as_deref())
                    .or_default()
                    .push(row);
            }

            let mut truncated = false;
            // Print top-level symbols first, and immediately under any type/class/struct/enum/iface
            // print its grouped members (avoiding repeating container names).
            let mut emitted_containers: HashSet<&str> = HashSet::new();
            if let Some(top_rows) = by_container.get(&None) {
                for row in top_rows {
                    if out.len() >= max_chars {
                        truncated = true;
                        break;
                    }
                    let sig = extract_signature(&lines, row.line, row.end_line, 130);
                    let span = if row.end_line > row.line {
                        format!("L{}-{}", row.line + 1, row.end_line + 1)
                    } else {
                        format!("L{}", row.line + 1)
                    };
                    let refs = if row.refs > 1 {
                        format!(" ({}r)", row.refs)
                    } else {
                        String::new()
                    };
                    let doc = if include_docs {
                        extract_doc_summary(&lines, row.line, 80)
                            .map(|d| format!("  // {d}"))
                            .unwrap_or_default()
                    } else {
                        String::new()
                    };
                    let label = if sig.is_empty() {
                        format!("{} {}", short_kind(row.kind), row.name)
                    } else {
                        sig
                    };
                    out.push_str(&format!("\n{span}{refs} {label}{doc}"));

                    // Emit members belonging to this container right underneath.
                    if let Some(members) = by_container.get(&Some(row.name.as_str())) {
                        emitted_containers.insert(row.name.as_str());
                        for m in members {
                            if out.len() >= max_chars {
                                truncated = true;
                                break;
                            }
                            let msig = extract_signature(&lines, m.line, m.end_line, 120);
                            let mspan = if m.end_line > m.line {
                                format!("L{}-{}", m.line + 1, m.end_line + 1)
                            } else {
                                format!("L{}", m.line + 1)
                            };
                            let mrefs = if m.refs > 1 {
                                format!(" ({}r)", m.refs)
                            } else {
                                String::new()
                            };
                            let mlabel = if msig.is_empty() {
                                format!("{} {}", short_kind(m.kind), m.name)
                            } else {
                                msig
                            };
                            out.push_str(&format!("\n  {mspan}{mrefs} {mlabel}"));
                        }
                    }
                }
            }

            // Emit any remaining impl-block / detached container groups (e.g. `impl Foo` in
            // another file where `struct Foo` is defined elsewhere).
            for (container, members) in &by_container {
                let Some(cname) = container else { continue };
                if emitted_containers.contains(cname) {
                    continue;
                }
                if out.len() >= max_chars {
                    truncated = true;
                    break;
                }
                out.push_str(&format!("\nimpl/container {cname}:"));
                for m in members {
                    if out.len() >= max_chars {
                        truncated = true;
                        break;
                    }
                    let msig = extract_signature(&lines, m.line, m.end_line, 120);
                    let mspan = if m.end_line > m.line {
                        format!("L{}-{}", m.line + 1, m.end_line + 1)
                    } else {
                        format!("L{}", m.line + 1)
                    };
                    let mrefs = if m.refs > 1 {
                        format!(" ({}r)", m.refs)
                    } else {
                        String::new()
                    };
                    let mlabel = if msig.is_empty() {
                        format!("{} {}", short_kind(m.kind), m.name)
                    } else {
                        msig
                    };
                    out.push_str(&format!("\n  {mspan}{mrefs} {mlabel}"));
                }
            }

            if truncated {
                out.push_str("\n… skeleton truncated by maxTokens; pass higher maxTokens or use read_symbols");
            }
        }

        let skel_tok = estimate_tokens(&out);
        let raw_tok = total_raw_chars.div_ceil(4).max(1);
        let pct = 100usize.saturating_sub(skel_tok.saturating_mul(100) / raw_tok);
        out.push_str(&format!(
            "\n[skeleton: ~{skel_tok} tok vs ~{raw_tok} raw ({pct}% saved); use read_symbols/code_slice for bodies]"
        ));
        Ok(out)
    }

    /// `read_symbols`: batch-read exact `line..=end_line` bodies (or signatures only) of
    /// multiple symbols in a single MCP call, strictly bounded by `maxTokens`. Eliminates
    /// multi-turn `read_file` ping-pong and never dumps irrelevant surrounding lines.
    pub(crate) fn tool_read_symbols(&self, args: &Value) -> Result<String, (i64, String)> {
        let arr = args
            .get("symbols")
            .and_then(Value::as_array)
            .ok_or((-32602, "missing array argument: symbols".to_owned()))?;
        if arr.is_empty() {
            return Ok("No symbols requested.".to_owned());
        }
        let signatures_only = args
            .get("signaturesOnly")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let strip_comments = args
            .get("stripComments")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let max_tokens = args
            .get("maxTokens")
            .and_then(Value::as_u64)
            .unwrap_or(2000)
            .clamp(200, 8000) as usize;
        let max_chars = max_tokens * 4;
        let scope_path = args
            .get("path")
            .and_then(Value::as_str)
            .map(|p| p.replace('\\', "/"));

        // Cache file reads so multiple symbols in the same file read disk once.
        let mut file_cache: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut out = String::new();
        let mut found = 0usize;

        for item in arr.iter().take(25) {
            if out.len() >= max_chars {
                out.push_str("\n… maxTokens budget reached; request remaining symbols in next call");
                break;
            }
            let (sym_name, item_path) = if let Some(s) = item.as_str() {
                (s.to_owned(), scope_path.clone())
            } else if let Some(obj) = item.as_object() {
                let Some(n) = obj.get("name").and_then(Value::as_str) else {
                    continue;
                };
                let p = obj
                    .get("path")
                    .and_then(Value::as_str)
                    .map(|p| p.replace('\\', "/"))
                    .or_else(|| scope_path.clone());
                (n.to_owned(), p)
            } else {
                continue;
            };

            let mut defs = self.index.lookup(&self.root, &sym_name).unwrap_or_default();
            if let Some(ref wanted) = item_path {
                defs.retain(|d| d.path == *wanted || d.path.starts_with(wanted));
            }
            let Some(def) = defs.first() else {
                if !out.is_empty() {
                    out.push('\n');
                }
                out.push_str(&format!("=== {sym_name}: not found ==="));
                continue;
            };
            found += 1;

            if !file_cache.contains_key(&def.path) {
                let text = std::fs::read_to_string(Path::new(&self.root).join(&def.path))
                    .unwrap_or_default();
                file_cache.insert(
                    def.path.clone(),
                    text.lines().map(str::to_owned).collect(),
                );
            }
            let lines_owned = &file_cache[&def.path];
            let lines: Vec<&str> = lines_owned.iter().map(String::as_str).collect();
            let container = def
                .container
                .as_deref()
                .map(|c| format!("{c}::"))
                .unwrap_or_default();

            if !out.is_empty() {
                out.push('\n');
            }
            let span_len = def.end_line.saturating_sub(def.line) + 1;
            out.push_str(&format!(
                "=== {} {container}{} @{}:L{}-{} ===",
                short_kind(&def.kind),
                def.name,
                def.path,
                def.line + 1,
                def.end_line + 1
            ));
            if defs.len() > 1 {
                out.push_str(&format!(" (+{} other decls)", defs.len() - 1));
            }

            if signatures_only {
                let sig = extract_signature(&lines, def.line, def.end_line, 160);
                out.push_str(&format!("\n  {sig}"));
                continue;
            }

            let remaining_chars = max_chars.saturating_sub(out.len());
            let max_lines_here = (remaining_chars / 45).clamp(5, 250);
            let (body, shown) =
                format_code_window(&lines, def.line, def.end_line, max_lines_here, strip_comments);
            out.push_str(&body);
            if shown < span_len && !strip_comments {
                out.push_str(&format!(
                    "\n… truncated ({shown}/{span_len}L); read_file(\"{}\", {}, {})",
                    def.path,
                    def.line + shown + 1,
                    def.end_line + 1
                ));
            }
        }

        out.push_str(&format!(
            "\n[read_symbols: {found}/{} resolved, ~{}/{} tok]",
            arr.len().min(25),
            estimate_tokens(&out),
            max_tokens
        ));
        Ok(out)
    }

    /// `code_slice`: one-shot, token-budgeted semantic context pack. Given a symbol/query
    /// (or list of symbols), packs in ONE call:
    ///   1. Primary target definition(s) (compacted body with line numbers)
    ///   2. 1-hop callee signatures & referenced type signatures (so AI understands helpers
    ///      and data structures without extra calls)
    ///   3. Compact file-grouped callers (blast radius)
    ///
    /// Strictly respects `tokenBudget` (default 1500 tokens).
    pub(crate) fn tool_code_slice(&self, args: &Value) -> Result<String, (i64, String)> {
        let query = args.get("query").and_then(Value::as_str).map(str::trim);
        let explicit_symbols: Vec<String> = args
            .get("symbols")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let scope_path = args
            .get("path")
            .and_then(Value::as_str)
            .map(|p| p.replace('\\', "/"));
        let token_budget = args
            .get("tokenBudget")
            .and_then(Value::as_u64)
            .unwrap_or(1500)
            .clamp(250, 8000) as usize;
        let strip_comments = args
            .get("stripComments")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let include_deps = args
            .get("includeDeps")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let include_callers = args
            .get("includeCallers")
            .and_then(Value::as_bool)
            .unwrap_or(true);

        // Resolve primary target symbols.
        let mut target_names: Vec<String> = explicit_symbols;
        if let Some(q) = query {
            if !q.is_empty() && !target_names.iter().any(|s| s == q) {
                target_names.insert(0, q.to_owned());
            }
        }
        if target_names.is_empty() {
            return Err((
                -32602,
                "missing argument: query or symbols".to_owned(),
            ));
        }

        self.with_store(|store| {
            let mut primary_defs = Vec::new();
            let mut seen_defs: HashSet<(String, usize)> = HashSet::new();

            for name in &target_names {
                let mut defs = store.lookup(name);
                if let Some(ref wanted) = scope_path {
                    defs.retain(|d| d.path == *wanted || d.path.starts_with(wanted));
                }
                if defs.is_empty() {
                    // Fallback to fragment search so partial/fuzzy queries still land in 1 call.
                    let mut frags = store.matching_fragments(name, 5);
                    if let Some(ref wanted) = scope_path {
                        frags.retain(|d| d.path == *wanted || d.path.starts_with(wanted));
                    }
                    defs = frags.into_iter().take(2).collect();
                }
                for def in defs.into_iter().take(2) {
                    if seen_defs.insert((def.path.clone(), def.line)) {
                        primary_defs.push(def);
                    }
                }
                if primary_defs.len() >= 4 {
                    break;
                }
            }

            if primary_defs.is_empty() {
                return format!(
                    "No symbols matched {:?}{}.",
                    target_names,
                    scope_path
                        .as_deref()
                        .map(|p| format!(" under '{p}'"))
                        .unwrap_or_default()
                );
            }

            let total_char_budget = token_budget * 4;
            let body_char_budget = (total_char_budget * 60) / 100;
            let deps_char_budget = (total_char_budget * 25) / 100;

            let mut file_cache: BTreeMap<String, Vec<String>> = BTreeMap::new();

            let mut out = String::new();
            let mut dep_nodes: Vec<RelationNode> = Vec::new();
            let mut caller_nodes: Vec<RelationNode> = Vec::new();
            let mut seen_dep: HashSet<(String, String)> = HashSet::new();
            let mut seen_caller: HashSet<(String, String, usize)> = HashSet::new();
            let mut touched_files: HashSet<String> = HashSet::new();

            // 1. Primary symbol bodies (60% budget).
            let per_def_chars = (body_char_budget / primary_defs.len().max(1)).max(320);
            for def in &primary_defs {
                touched_files.insert(def.path.clone());
                let container = def
                    .container
                    .as_deref()
                    .map(|c| format!("{c}::"))
                    .unwrap_or_default();
                if !out.is_empty() {
                    out.push('\n');
                }
                out.push_str(&format!(
                    "=== {} {container}{} @{}:L{}-{} ===",
                    short_kind(&def.kind),
                    def.name,
                    def.path,
                    def.line + 1,
                    def.end_line + 1
                ));
                let bases = store.bases_of(&def.name);
                if !bases.is_empty() {
                    out.push_str(&format!(" : {}", bases.join(", ")));
                }

                let lines_owned = cached_file_lines(&self.root, &mut file_cache, &def.path);
                let lines: Vec<&str> = lines_owned.iter().map(String::as_str).collect();
                let max_lines = (per_def_chars / 42).clamp(8, 120);
                let (body, shown) =
                    format_code_window(&lines, def.line, def.end_line, max_lines, strip_comments);
                out.push_str(&body);
                let span = def.end_line.saturating_sub(def.line) + 1;
                if shown < span && !strip_comments {
                    out.push_str(&format!("\n… ({shown}/{span}L)"));
                }

                // Collect 1-hop callees & used types for the dependencies section.
                if include_deps {
                    for rkind in [RelationKind::Calls, RelationKind::TypesUsed] {
                        if let Ok(ans) = relation_children(
                            &self.root,
                            store,
                            &def.name,
                            &def.path,
                            def.line,
                            rkind,
                        ) {
                            for n in ans.nodes {
                                if seen_dep.insert((n.path.clone(), n.name.clone())) {
                                    dep_nodes.push(n);
                                }
                            }
                        }
                    }
                }
                if include_callers {
                    if let Ok(ans) = relation_children(
                        &self.root,
                        store,
                        &def.name,
                        &def.path,
                        def.line,
                        RelationKind::Callers,
                    ) {
                        for n in ans.nodes {
                            if seen_caller.insert((n.path.clone(), n.name.clone(), n.line)) {
                                caller_nodes.push(n);
                            }
                        }
                    }
                }
            }

            // 2. 1-hop callee & referenced type signatures (25% budget).
            if include_deps && !dep_nodes.is_empty() && out.len() < total_char_budget {
                let deps_start = out.len();
                let mut dep_section = String::new();
                let mut dep_shown = 0usize;
                for n in dep_nodes.iter().take(18) {
                    if dep_section.len() >= deps_char_budget
                        || deps_start + dep_section.len() >= total_char_budget.saturating_sub(240)
                    {
                        break;
                    }
                    touched_files.insert(n.path.clone());
                    let lines_owned = cached_file_lines(&self.root, &mut file_cache, &n.path);
                    let lines: Vec<&str> = lines_owned.iter().map(String::as_str).collect();
                    let sig = extract_signature(&lines, n.line, n.line + 5, 130);
                    let label = if sig.is_empty() {
                        format!("{} {}", short_kind(&n.kind), n.name)
                    } else {
                        sig
                    };
                    dep_section.push_str(&format!(
                        "\n  @{}:L{} {label}",
                        n.path,
                        n.line + 1
                    ));
                    dep_shown += 1;
                }
                if dep_shown > 0 {
                    out.push_str(&format!(
                        "\n--- deps ({dep_shown}/{}) ---{dep_section}",
                        dep_nodes.len()
                    ));
                }
            }

            // 3. Compact file-grouped callers (remaining budget).
            if include_callers && !caller_nodes.is_empty() && out.len() < total_char_budget {
                let grouped = format_relations_grouped(&caller_nodes, 20);
                if out.len() + grouped.len() + 32 <= total_char_budget {
                    out.push_str(&format!(
                        "\n--- callers ({}) ---{grouped}",
                        caller_nodes.len()
                    ));
                } else {
                    let compact_list = format_relations_grouped(&caller_nodes, 8);
                    out.push_str(&format!(
                        "\n--- callers (top 8/{}) ---{compact_list}",
                        caller_nodes.len()
                    ));
                }
            }

            out.push_str(&format!(
                "\n[slice: ~{}/{} tok, {} file(s)]",
                estimate_tokens(&out),
                token_budget,
                touched_files.len()
            ));
            out
        })
    }
}

fn cached_file_lines<'a>(
    root: &str,
    cache: &'a mut BTreeMap<String, Vec<String>>,
    rel: &str,
) -> &'a [String] {
    if !cache.contains_key(rel) {
        let text = std::fs::read_to_string(Path::new(root).join(rel)).unwrap_or_default();
        cache.insert(rel.to_owned(), text.lines().map(str::to_owned).collect());
    }
    &cache[rel]
}
