//! C/C++ conditional compilation evaluator, compile_commands macro loader,
//! macro expansion engine, and read-only Base/SDK project registry.
//!
//! - **Conditional Parsing**: merges `compile_commands.json` `-D`/`-U` flags with
//!   per-project overrides in `<root>/.ggs/conditions.json`, evaluates full C/C++
//!   constant expressions (`#ifdef` / `#ifndef` / `#if` / `#elif` / `#else` / `#endif`,
//!   including arithmetic, bitwise, shift, relational, logical, ternary, char/hex/oct/bin
//!   literals, multi-line `\` continuations, and block comments), and reports 0-based
//!   inactive line ranges.
//! - **Macro Expansion**: extracts `#define` bodies (including `\` continuations),
//!   supports object-like and function-like macros, variadic `__VA_ARGS__`, `#`
//!   stringification, `##` token pasting, and cycle-guarded recursive expansion.
//! - **Base / SDK Projects**: per-project read-only external roots persisted in
//!   `<root>/.ggs/base-projects.json` for cross-library symbol fallback without
//!   polluting the primary workspace index.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::UNIX_EPOCH;

use serde::{Deserialize, Serialize};

use crate::scan::read_searchable;
use crate::symbols::store::{SymbolStore, PROJECT_ANALYSIS_DIR};

/// One 0-based inclusive range of lines inside an inactive preprocessor branch.
#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct InactiveRange {
    pub start_line: usize,
    pub end_line: usize,
}

/// Persisted per-project conditional compilation settings (`<root>/.ggs/conditions.json`).
/// Value `Some(n)` means `#define NAME n`; `None` means explicitly `#undef NAME`.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ConditionsConfig {
    pub macros: HashMap<String, Option<i64>>,
}

/// Macro expansion preview payload for a symbol or call site.
#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MacroExpansion {
    pub name: String,
    pub params: Vec<String>,
    pub definition: String,
    pub expanded: String,
    pub path: String,
    /// 0-based declaration line.
    pub line: usize,
}

fn conditions_path(root: &str) -> PathBuf {
    Path::new(root).join(PROJECT_ANALYSIS_DIR).join("conditions.json")
}

fn base_projects_path(root: &str) -> PathBuf {
    Path::new(root).join(PROJECT_ANALYSIS_DIR).join("base-projects.json")
}

pub fn load_conditions(root: &str) -> ConditionsConfig {
    fs::read_to_string(conditions_path(root))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub fn save_conditions(root: &str, config: &ConditionsConfig) -> Result<(), String> {
    let path = conditions_path(root);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let json = serde_json::to_string_pretty(config).map_err(|e| e.to_string())?;
    let res = ggs_base::fsx::atomic_write(&path, json.as_bytes());
    invalidate_compile_commands_cache(root);
    res
}

pub fn load_base_projects(root: &str) -> Vec<String> {
    fs::read_to_string(base_projects_path(root))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub fn save_base_projects(root: &str, roots: &[String]) -> Result<(), String> {
    let path = base_projects_path(root);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let json = serde_json::to_string_pretty(roots).map_err(|e| e.to_string())?;
    ggs_base::fsx::atomic_write(&path, json.as_bytes())
}

/* ---------- compile_commands.json macro auto-import ---------- */

#[derive(Deserialize)]
struct CompileCommandEntry {
    #[serde(default)]
    directory: Option<String>,
    #[serde(default)]
    file: Option<String>,
    #[serde(default)]
    command: Option<String>,
    #[serde(default)]
    arguments: Option<Vec<String>>,
}

/// Per-translation-unit compilation flags extracted from `compile_commands.json`
/// combined with user overrides from `<root>/.ggs/conditions.json`.
#[derive(Clone, Debug, Default)]
pub struct CompileCommandsDb {
    /// Project-wide merged macros (fallback for headers or files absent from compile_commands).
    pub default_macros: HashMap<String, Option<i64>>,
    /// Per-file (normalized repo-relative path -> macros) overrides from compile_commands.
    pub per_file_macros: HashMap<String, HashMap<String, Option<i64>>>,
    /// Project-wide `-I` / `-isystem` include search directories.
    pub include_dirs: Vec<PathBuf>,
    /// User overrides from `.ggs/conditions.json` (highest precedence).
    pub user_overrides: HashMap<String, Option<i64>>,
}

impl CompileCommandsDb {
    /// Effective macro map for a specific repo-relative file path:
    /// per-file `compile_commands.json` flags (or project default if unlisted)
    /// overlaid with explicit `.ggs/conditions.json` user overrides.
    pub fn macros_for_file(&self, rel_path: &str) -> HashMap<String, Option<i64>> {
        let norm = rel_path.replace('\\', "/");
        let mut out = self
            .per_file_macros
            .get(&norm)
            .cloned()
            .unwrap_or_else(|| self.default_macros.clone());
        for (k, v) in &self.user_overrides {
            out.insert(k.clone(), *v);
        }
        out
    }
}

type CcFileStamp = Option<(u64, u128)>;
type CcFingerprint = (CcFileStamp, CcFileStamp, CcFileStamp);

struct CachedCompileCommandsDb {
    fingerprint: CcFingerprint,
    db: Arc<CompileCommandsDb>,
}

const CC_CACHE_MAX_ENTRIES: usize = 8;

fn cc_cache() -> &'static Mutex<HashMap<String, CachedCompileCommandsDb>> {
    static CACHE: OnceLock<Mutex<HashMap<String, CachedCompileCommandsDb>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn invalidate_compile_commands_cache(root: &str) {
    if let Ok(mut guard) = cc_cache().lock() {
        guard.remove(root);
    }
}

fn file_stamp(path: &Path) -> CcFileStamp {
    let meta = fs::metadata(path).ok()?;
    let modified = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    Some((meta.len(), modified))
}

fn cc_fingerprint(root: &str) -> CcFingerprint {
    let root_path = Path::new(root);
    (
        file_stamp(&root_path.join("compile_commands.json")),
        file_stamp(&root_path.join("build").join("compile_commands.json")),
        file_stamp(&conditions_path(root)),
    )
}

/// Cached variant of [`load_compile_commands_db`]: avoids re-parsing multi-megabyte
/// `compile_commands.json` files when neither `compile_commands.json` nor
/// `.ggs/conditions.json` has changed on disk.
pub fn load_compile_commands_db_cached(root: &str) -> Arc<CompileCommandsDb> {
    let fingerprint = cc_fingerprint(root);
    if let Ok(guard) = cc_cache().lock() {
        if let Some(entry) = guard.get(root) {
            if entry.fingerprint == fingerprint {
                return Arc::clone(&entry.db);
            }
        }
    }
    let db = Arc::new(parse_compile_commands_db(root));
    if let Ok(mut guard) = cc_cache().lock() {
        if guard.len() >= CC_CACHE_MAX_ENTRIES && !guard.contains_key(root) {
            guard.clear();
        }
        guard.insert(
            root.to_owned(),
            CachedCompileCommandsDb {
                fingerprint,
                db: Arc::clone(&db),
            },
        );
    }
    db
}

/// Load per-file `-D`/`-U` macros and `-I` include directories from `compile_commands.json`
/// plus user overrides from `<root>/.ggs/conditions.json`.
pub fn load_compile_commands_db(root: &str) -> CompileCommandsDb {
    (*load_compile_commands_db_cached(root)).clone()
}

fn parse_compile_commands_db(root: &str) -> CompileCommandsDb {
    let mut db = CompileCommandsDb {
        user_overrides: load_conditions(root).macros,
        ..Default::default()
    };
    let candidates = [
        Path::new(root).join("compile_commands.json"),
        Path::new(root).join("build").join("compile_commands.json"),
    ];
    let Some(raw) = candidates.iter().find_map(|p| fs::read_to_string(p).ok()) else {
        db.default_macros = db.user_overrides.clone();
        return db;
    };
    let Ok(entries) = serde_json::from_str::<Vec<CompileCommandEntry>>(&raw) else {
        db.default_macros = db.user_overrides.clone();
        return db;
    };
    let root_norm = Path::new(root)
        .canonicalize()
        .unwrap_or_else(|_| PathBuf::from(root));
    let mut include_seen: HashSet<PathBuf> = HashSet::new();
    for entry in entries.into_iter().take(4096) {
        let tokens: Vec<String> = if let Some(args) = entry.arguments {
            args
        } else if let Some(cmd) = entry.command {
            split_shell_words(&cmd)
        } else {
            continue;
        };
        let entry_dir = entry
            .directory
            .as_deref()
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(root));
        let mut unit_macros: HashMap<String, Option<i64>> = HashMap::new();
        let mut i = 0;
        while i < tokens.len() {
            let tok = tokens[i].as_str();
            if tok == "-D" || tok == "/D" {
                if let Some(next) = tokens.get(i + 1) {
                    parse_define_flag(next, &mut unit_macros);
                }
                i += 2;
                continue;
            }
            if tok == "-U" || tok == "/U" {
                if let Some(next) = tokens.get(i + 1) {
                    let name = next.trim();
                    if is_valid_ident(name) {
                        unit_macros.insert(name.to_owned(), None);
                    }
                }
                i += 2;
                continue;
            }
            if tok == "-I" || tok == "/I" || tok == "-isystem" || tok == "-iquote" {
                if let Some(next) = tokens.get(i + 1) {
                    let p = resolve_include_dir(&entry_dir, next);
                    if include_seen.insert(p.clone()) {
                        db.include_dirs.push(p);
                    }
                }
                i += 2;
                continue;
            }
            if let Some(rest) = tok.strip_prefix("-D").or_else(|| tok.strip_prefix("/D")) {
                parse_define_flag(rest, &mut unit_macros);
            } else if let Some(rest) = tok.strip_prefix("-U").or_else(|| tok.strip_prefix("/U")) {
                let name = rest.trim();
                if is_valid_ident(name) {
                    unit_macros.insert(name.to_owned(), None);
                }
            } else if let Some(rest) = tok.strip_prefix("-I").or_else(|| tok.strip_prefix("/I")) {
                if !rest.is_empty() {
                    let p = resolve_include_dir(&entry_dir, rest);
                    if include_seen.insert(p.clone()) {
                        db.include_dirs.push(p);
                    }
                }
            }
            i += 1;
        }
        for (k, v) in &unit_macros {
            db.default_macros.insert(k.clone(), *v);
        }
        if let Some(file_str) = entry.file {
            let file_path = Path::new(&file_str);
            let abs = if file_path.is_absolute() {
                file_path.to_path_buf()
            } else {
                entry_dir.join(file_path)
            };
            let rel = abs
                .canonicalize()
                .ok()
                .and_then(|c| c.strip_prefix(&root_norm).ok().map(Path::to_path_buf))
                .or_else(|| abs.strip_prefix(Path::new(root)).ok().map(Path::to_path_buf))
                .unwrap_or_else(|| PathBuf::from(&file_str));
            let rel_key = rel.to_string_lossy().replace('\\', "/");
            db.per_file_macros.insert(rel_key, unit_macros);
        }
    }
    for (k, v) in &db.user_overrides {
        db.default_macros.insert(k.clone(), *v);
    }
    db
}

fn resolve_include_dir(base: &Path, raw: &str) -> PathBuf {
    let p = Path::new(raw.trim());
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        base.join(p)
    }
}

/// Extract project-wide `-D` / `-U` macro definitions from `compile_commands.json`
/// (checked at `<root>/compile_commands.json` and `<root>/build/compile_commands.json`).
pub fn load_compile_commands_macros(root: &str) -> HashMap<String, Option<i64>> {
    let mut db = load_compile_commands_db(root);
    // Return only the compile_commands portion (without user_overrides).
    for k in db.user_overrides.keys() {
        if !db.per_file_macros.values().any(|m| m.contains_key(k)) {
            db.default_macros.remove(k);
        }
    }
    db.default_macros
}

/// Effective project macro table: `compile_commands.json` defaults overlaid with
/// explicit user overrides from `<root>/.ggs/conditions.json`.
pub fn load_effective_macros(root: &str) -> HashMap<String, Option<i64>> {
    load_compile_commands_db(root).default_macros
}

fn parse_define_flag(spec: &str, out: &mut HashMap<String, Option<i64>>) {
    let spec = spec.trim();
    if spec.is_empty() {
        return;
    }
    if let Some((name, val_str)) = spec.split_once('=') {
        let name = name.trim();
        if !is_valid_ident(name) {
            return;
        }
        let val = parse_int_literal(val_str.trim()).unwrap_or(1);
        out.insert(name.to_owned(), Some(val));
    } else if is_valid_ident(spec) {
        out.insert(spec.to_owned(), Some(1));
    }
}

fn split_shell_words(cmd: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut chars = cmd.chars().peekable();
    while let Some(c) = chars.next() {
        match quote {
            Some(q) if c == q => quote = None,
            Some('"') if c == '\\' => {
                if let Some(next) = chars.next() {
                    cur.push(next);
                }
            }
            Some(_) => cur.push(c),
            None if c == '"' || c == '\'' => quote = Some(c),
            None if c.is_whitespace() => {
                if !cur.is_empty() {
                    words.push(std::mem::take(&mut cur));
                }
            }
            None => cur.push(c),
        }
    }
    if !cur.is_empty() {
        words.push(cur);
    }
    words
}

fn is_valid_ident(s: &str) -> bool {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/* ---------- Full C/C++ preprocessor constant expression evaluator ---------- */

#[derive(Clone, Debug, PartialEq, Eq)]
enum ExprTok {
    Int(i64),
    Ident(String),
    Defined,
    LParen,
    RParen,
    Question,
    Colon,
    OrOr,
    AndAnd,
    BitOr,
    BitXor,
    BitAnd,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Shl,
    Shr,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Bang,
    Tilde,
}

fn parse_int_literal(tok: &str) -> Option<i64> {
    let s = tok.trim().trim_end_matches(['u', 'U', 'l', 'L']);
    if s.is_empty() {
        return None;
    }
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        return i64::from_str_radix(hex, 16).ok();
    }
    if let Some(bin) = s.strip_prefix("0b").or_else(|| s.strip_prefix("0B")) {
        return i64::from_str_radix(bin, 2).ok();
    }
    if s.len() > 1 && s.starts_with('0') && s.bytes().all(|b| (b'0'..=b'7').contains(&b)) {
        return i64::from_str_radix(&s[1..], 8).ok();
    }
    s.parse::<i64>().ok()
}

fn tokenize_expr(input: &str) -> Vec<ExprTok> {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    let mut out = Vec::new();
    while i < len {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        // Line comment
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
            break;
        }
        // Block comment
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(len);
            continue;
        }
        // Character literal `'a'`, `'\n'`, `'\0'`, `'\x41'`
        if b == b'\'' {
            i += 1;
            let mut val: i64 = 0;
            if i < len && bytes[i] == b'\\' && i + 1 < len {
                i += 1;
                val = match bytes[i] {
                    b'n' => b'\n' as i64,
                    b'r' => b'\r' as i64,
                    b't' => b'\t' as i64,
                    b'0' => 0,
                    b'\\' => b'\\' as i64,
                    b'\'' => b'\'' as i64,
                    b'"' => b'"' as i64,
                    b'x' => {
                        let start = i + 1;
                        let mut end = start;
                        while end < len && bytes[end].is_ascii_hexdigit() && end - start < 2 {
                            end += 1;
                        }
                        let v = i64::from_str_radix(&input[start..end], 16).unwrap_or(0);
                        i = end.saturating_sub(1);
                        v
                    }
                    other => other as i64,
                };
                i += 1;
            } else if i < len {
                val = bytes[i] as i64;
                i += 1;
            }
            while i < len && bytes[i] != b'\'' {
                i += 1;
            }
            if i < len {
                i += 1;
            }
            out.push(ExprTok::Int(val));
            continue;
        }
        // Number literal
        if b.is_ascii_digit() {
            let start = i;
            while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            if let Some(v) = parse_int_literal(&input[start..i]) {
                out.push(ExprTok::Int(v));
            }
            continue;
        }
        // Identifier or `defined` / `true` / `false`
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let ident = &input[start..i];
            match ident {
                "defined" => out.push(ExprTok::Defined),
                "true" => out.push(ExprTok::Int(1)),
                "false" => out.push(ExprTok::Int(0)),
                _ => out.push(ExprTok::Ident(ident.to_owned())),
            }
            continue;
        }
        // Two-character operators
        if i + 1 < len {
            let two = &bytes[i..i + 2];
            let tok = match two {
                b"||" => Some(ExprTok::OrOr),
                b"&&" => Some(ExprTok::AndAnd),
                b"==" => Some(ExprTok::Eq),
                b"!=" => Some(ExprTok::Ne),
                b"<=" => Some(ExprTok::Le),
                b">=" => Some(ExprTok::Ge),
                b"<<" => Some(ExprTok::Shl),
                b">>" => Some(ExprTok::Shr),
                _ => None,
            };
            if let Some(t) = tok {
                out.push(t);
                i += 2;
                continue;
            }
        }
        // Single-character operators
        let single = match b {
            b'(' => Some(ExprTok::LParen),
            b')' => Some(ExprTok::RParen),
            b'?' => Some(ExprTok::Question),
            b':' => Some(ExprTok::Colon),
            b'|' => Some(ExprTok::BitOr),
            b'^' => Some(ExprTok::BitXor),
            b'&' => Some(ExprTok::BitAnd),
            b'<' => Some(ExprTok::Lt),
            b'>' => Some(ExprTok::Gt),
            b'+' => Some(ExprTok::Plus),
            b'-' => Some(ExprTok::Minus),
            b'*' => Some(ExprTok::Star),
            b'/' => Some(ExprTok::Slash),
            b'%' => Some(ExprTok::Percent),
            b'!' => Some(ExprTok::Bang),
            b'~' => Some(ExprTok::Tilde),
            _ => None,
        };
        if let Some(t) = single {
            out.push(t);
        }
        i += 1;
    }
    out
}

struct ExprParser<'a> {
    toks: Vec<ExprTok>,
    pos: usize,
    macros: &'a HashMap<String, Option<i64>>,
}

impl<'a> ExprParser<'a> {
    fn new(input: &str, macros: &'a HashMap<String, Option<i64>>) -> Self {
        Self {
            toks: tokenize_expr(input),
            pos: 0,
            macros,
        }
    }

    fn peek(&self) -> Option<&ExprTok> {
        self.toks.get(self.pos)
    }

    fn bump(&mut self) -> Option<ExprTok> {
        if self.pos < self.toks.len() {
            let t = self.toks[self.pos].clone();
            self.pos += 1;
            Some(t)
        } else {
            None
        }
    }

    fn parse_ternary(&mut self) -> Option<i64> {
        let cond = self.parse_or();
        if self.peek() == Some(&ExprTok::Question) {
            self.bump();
            let then_val = self.parse_ternary();
            if self.peek() == Some(&ExprTok::Colon) {
                self.bump();
            }
            let else_val = self.parse_ternary();
            return match cond {
                Some(c) if c != 0 => then_val,
                Some(_) => else_val,
                None => None,
            };
        }
        cond
    }

    fn parse_or(&mut self) -> Option<i64> {
        let mut lhs = self.parse_and();
        while self.peek() == Some(&ExprTok::OrOr) {
            self.bump();
            let rhs = self.parse_and();
            lhs = match (lhs, rhs) {
                (Some(a), _) if a != 0 => Some(1),
                (_, Some(b)) if b != 0 => Some(1),
                (Some(0), Some(0)) => Some(0),
                _ => None,
            };
        }
        lhs
    }

    fn parse_and(&mut self) -> Option<i64> {
        let mut lhs = self.parse_bitor();
        while self.peek() == Some(&ExprTok::AndAnd) {
            self.bump();
            let rhs = self.parse_bitor();
            lhs = match (lhs, rhs) {
                (Some(0), _) | (_, Some(0)) => Some(0),
                (Some(a), Some(b)) if a != 0 && b != 0 => Some(1),
                _ => None,
            };
        }
        lhs
    }

    fn parse_bitor(&mut self) -> Option<i64> {
        let mut lhs = self.parse_bitxor();
        while self.peek() == Some(&ExprTok::BitOr) {
            self.bump();
            let rhs = self.parse_bitxor();
            lhs = match (lhs, rhs) {
                (Some(a), Some(b)) => Some(a | b),
                _ => None,
            };
        }
        lhs
    }

    fn parse_bitxor(&mut self) -> Option<i64> {
        let mut lhs = self.parse_bitand();
        while self.peek() == Some(&ExprTok::BitXor) {
            self.bump();
            let rhs = self.parse_bitand();
            lhs = match (lhs, rhs) {
                (Some(a), Some(b)) => Some(a ^ b),
                _ => None,
            };
        }
        lhs
    }

    fn parse_bitand(&mut self) -> Option<i64> {
        let mut lhs = self.parse_eq();
        while self.peek() == Some(&ExprTok::BitAnd) {
            self.bump();
            let rhs = self.parse_eq();
            lhs = match (lhs, rhs) {
                (Some(a), Some(b)) => Some(a & b),
                _ => None,
            };
        }
        lhs
    }

    fn parse_eq(&mut self) -> Option<i64> {
        let mut lhs = self.parse_rel();
        while matches!(self.peek(), Some(ExprTok::Eq | ExprTok::Ne)) {
            let op = self.bump().unwrap();
            let rhs = self.parse_rel();
            lhs = match (lhs, rhs) {
                (Some(a), Some(b)) => {
                    let ok = if op == ExprTok::Eq { a == b } else { a != b };
                    Some(if ok { 1 } else { 0 })
                }
                _ => None,
            };
        }
        lhs
    }

    fn parse_rel(&mut self) -> Option<i64> {
        let mut lhs = self.parse_shift();
        while matches!(
            self.peek(),
            Some(ExprTok::Lt | ExprTok::Le | ExprTok::Gt | ExprTok::Ge)
        ) {
            let op = self.bump().unwrap();
            let rhs = self.parse_shift();
            lhs = match (lhs, rhs) {
                (Some(a), Some(b)) => {
                    let ok = match op {
                        ExprTok::Lt => a < b,
                        ExprTok::Le => a <= b,
                        ExprTok::Gt => a > b,
                        ExprTok::Ge => a >= b,
                        _ => false,
                    };
                    Some(if ok { 1 } else { 0 })
                }
                _ => None,
            };
        }
        lhs
    }

    fn parse_shift(&mut self) -> Option<i64> {
        let mut lhs = self.parse_add();
        while matches!(self.peek(), Some(ExprTok::Shl | ExprTok::Shr)) {
            let op = self.bump().unwrap();
            let rhs = self.parse_add();
            lhs = match (lhs, rhs) {
                (Some(a), Some(b)) => {
                    let shift = (b as u32) & 63;
                    if op == ExprTok::Shl {
                        Some(a.wrapping_shl(shift))
                    } else {
                        Some(a.wrapping_shr(shift))
                    }
                }
                _ => None,
            };
        }
        lhs
    }

    fn parse_add(&mut self) -> Option<i64> {
        let mut lhs = self.parse_mul();
        while matches!(self.peek(), Some(ExprTok::Plus | ExprTok::Minus)) {
            let op = self.bump().unwrap();
            let rhs = self.parse_mul();
            lhs = match (lhs, rhs) {
                (Some(a), Some(b)) => {
                    if op == ExprTok::Plus {
                        Some(a.wrapping_add(b))
                    } else {
                        Some(a.wrapping_sub(b))
                    }
                }
                _ => None,
            };
        }
        lhs
    }

    fn parse_mul(&mut self) -> Option<i64> {
        let mut lhs = self.parse_unary();
        while matches!(
            self.peek(),
            Some(ExprTok::Star | ExprTok::Slash | ExprTok::Percent)
        ) {
            let op = self.bump().unwrap();
            let rhs = self.parse_unary();
            lhs = match (lhs, rhs) {
                (Some(a), Some(b)) => match op {
                    ExprTok::Star => Some(a.wrapping_mul(b)),
                    ExprTok::Slash => (b != 0).then(|| a.wrapping_div(b)),
                    ExprTok::Percent => (b != 0).then(|| a.wrapping_rem(b)),
                    _ => None,
                },
                _ => None,
            };
        }
        lhs
    }

    fn parse_unary(&mut self) -> Option<i64> {
        match self.peek() {
            Some(ExprTok::Bang) => {
                self.bump();
                self.parse_unary().map(|v| if v == 0 { 1 } else { 0 })
            }
            Some(ExprTok::Tilde) => {
                self.bump();
                self.parse_unary().map(|v| !v)
            }
            Some(ExprTok::Plus) => {
                self.bump();
                self.parse_unary()
            }
            Some(ExprTok::Minus) => {
                self.bump();
                self.parse_unary().map(|v| v.wrapping_neg())
            }
            Some(ExprTok::Defined) => {
                self.bump();
                let has_paren = self.peek() == Some(&ExprTok::LParen);
                if has_paren {
                    self.bump();
                }
                let name = match self.bump() {
                    Some(ExprTok::Ident(s)) => s,
                    _ => return None,
                };
                if has_paren && self.peek() == Some(&ExprTok::RParen) {
                    self.bump();
                }
                self.macros
                    .get(&name)
                    .map(|entry| if entry.is_some() { 1 } else { 0 })
            }
            _ => self.parse_primary(),
        }
    }

    fn parse_primary(&mut self) -> Option<i64> {
        match self.bump() {
            Some(ExprTok::Int(v)) => Some(v),
            Some(ExprTok::Ident(name)) => {
                // If followed by `(...)` (e.g. `__has_include(...)`), skip balanced parens
                // and treat as indeterminate.
                if self.peek() == Some(&ExprTok::LParen) {
                    let mut depth = 0usize;
                    while let Some(t) = self.bump() {
                        match t {
                            ExprTok::LParen => depth += 1,
                            ExprTok::RParen => {
                                depth -= 1;
                                if depth == 0 {
                                    break;
                                }
                            }
                            _ => {}
                        }
                    }
                    return None;
                }
                match self.macros.get(&name)? {
                    Some(v) => Some(*v),
                    None => Some(0),
                }
            }
            Some(ExprTok::LParen) => {
                let v = self.parse_ternary();
                if self.peek() == Some(&ExprTok::RParen) {
                    self.bump();
                }
                v
            }
            _ => None,
        }
    }
}

/// Evaluate a C/C++ `#if` / `#elif` constant expression against `macros`.
/// Returns `Some(true)` / `Some(false)` when determinate, and `None` when an unknown
/// macro leaves the branch indeterminate (indeterminate branches stay active so we never
/// wrongly dim live code).
fn eval_expr(expr: &str, macros: &HashMap<String, Option<i64>>) -> Option<bool> {
    eval_expr_int(expr, macros).map(|v| v != 0)
}

fn eval_expr_int(expr: &str, macros: &HashMap<String, Option<i64>>) -> Option<i64> {
    let mut parser = ExprParser::new(expr, macros);
    if parser.toks.is_empty() {
        return None;
    }
    parser.parse_ternary()
}

fn strip_line_comment(s: &str) -> &str {
    let s = s.split("//").next().unwrap_or(s);
    s.split("/*").next().unwrap_or(s)
}

#[derive(Clone, Copy)]
struct BranchFrame {
    parent_active: bool,
    any_taken: bool,
    currently_active: bool,
}

/// Advance block-comment state across a single line, returning whether the line starts
/// inside a block comment and updating `in_block_comment` for the next line.
fn advance_block_comment(line: &str, in_block_comment: &mut bool) -> bool {
    let starts_in_comment = *in_block_comment;
    let bytes = line.as_bytes();
    let mut i = 0;
    let mut in_str: Option<u8> = None;
    while i < bytes.len() {
        if *in_block_comment {
            if bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/') {
                *in_block_comment = false;
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if let Some(q) = in_str {
            if bytes[i] == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if bytes[i] == q {
                in_str = None;
            }
            i += 1;
            continue;
        }
        if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'/') {
            break;
        }
        if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
            *in_block_comment = true;
            i += 2;
            continue;
        }
        if bytes[i] == b'"' || bytes[i] == b'\'' {
            in_str = Some(bytes[i]);
        }
        i += 1;
    }
    starts_in_comment
}

/// Compute 0-based inclusive inactive line ranges for `text` under `macros` (plus
/// in-file `#define` / `#undef` overrides encountered along active branches).
/// Supports multi-line `\` directive continuations and multi-line block comments.
pub fn eval_inactive_ranges(
    text: &str,
    project_macros: &HashMap<String, Option<i64>>,
) -> Vec<InactiveRange> {
    let mut macros = project_macros.clone();
    let mut stack: Vec<BranchFrame> = Vec::new();
    let mut ranges: Vec<InactiveRange> = Vec::new();
    let mut cur_inactive_start: Option<usize> = None;
    let mut in_block_comment = false;

    let raw_lines: Vec<&str> = text.lines().collect();
    let mut line_no = 0usize;
    while line_no < raw_lines.len() {
        let line = raw_lines[line_no].trim_end_matches('\r');
        let starts_in_comment = advance_block_comment(line, &mut in_block_comment);
        let active_now = stack.last().is_none_or(|f| f.currently_active);
        let trimmed = line.trim_start();

        if !starts_in_comment && trimmed.starts_with('#') {
            // Join any `\` line continuations so multi-line `#if`/`#elif`/`#define`
            // directives evaluate cleanly while preserving exact 0-based line indices.
            let mut joined = String::from(trimmed);
            let mut end_line = line_no;
            while joined.trim_end().ends_with('\\') && end_line + 1 < raw_lines.len() {
                let trim_len = joined.trim_end().len();
                joined.truncate(trim_len - 1);
                joined.push(' ');
                end_line += 1;
                let cont = raw_lines[end_line].trim_end_matches('\r');
                advance_block_comment(cont, &mut in_block_comment);
                joined.push_str(cont);
            }

            let after_hash = joined.strip_prefix('#').unwrap_or("");
            let rest = after_hash.trim_start();
            let (kw, arg) = match rest.find(|c: char| c.is_whitespace() || c == '(') {
                Some(at) => (&rest[..at], rest[at..].trim()),
                None => (rest, ""),
            };
            match kw {
                "ifdef" => {
                    let name = strip_line_comment(arg).split_whitespace().next().unwrap_or("");
                    let cond = macros.get(name).map(|v| v.is_some());
                    let take = active_now && cond.unwrap_or(true);
                    stack.push(BranchFrame {
                        parent_active: active_now,
                        any_taken: active_now && cond == Some(true),
                        currently_active: take,
                    });
                }
                "ifndef" => {
                    let name = strip_line_comment(arg).split_whitespace().next().unwrap_or("");
                    let cond = macros.get(name).map(|v| v.is_none());
                    let take = active_now && cond.unwrap_or(true);
                    stack.push(BranchFrame {
                        parent_active: active_now,
                        any_taken: active_now && cond == Some(true),
                        currently_active: take,
                    });
                }
                "if" => {
                    let cond = eval_expr(arg, &macros);
                    let take = active_now && cond.unwrap_or(true);
                    stack.push(BranchFrame {
                        parent_active: active_now,
                        any_taken: active_now && cond == Some(true),
                        currently_active: take,
                    });
                }
                "elif" => {
                    if let Some(frame) = stack.last_mut() {
                        if !frame.parent_active || frame.any_taken {
                            frame.currently_active = false;
                        } else {
                            let cond = eval_expr(arg, &macros);
                            frame.currently_active = cond.unwrap_or(true);
                            if cond == Some(true) {
                                frame.any_taken = true;
                            }
                        }
                    }
                }
                "else" => {
                    if let Some(frame) = stack.last_mut() {
                        frame.currently_active = frame.parent_active && !frame.any_taken;
                        frame.any_taken = true;
                    }
                }
                "endif" => {
                    stack.pop();
                }
                "define" if active_now => {
                    let clean = strip_line_comment(arg).trim();
                    let name_end = clean
                        .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                        .unwrap_or(clean.len());
                    let name = &clean[..name_end];
                    let tail = &clean[name_end..];
                    // Only track object-like macros (not `NAME(...)` function-like macros).
                    if !name.is_empty() && !tail.starts_with('(') {
                        let rhs = tail.trim();
                        let val = if rhs.is_empty() {
                            1
                        } else {
                            eval_expr_int(rhs, &macros).unwrap_or(1)
                        };
                        macros.insert(name.to_owned(), Some(val));
                    }
                }
                "undef" if active_now => {
                    if let Some(name) = strip_line_comment(arg).split_whitespace().next() {
                        macros.insert(name.to_owned(), None);
                    }
                }
                _ => {}
            }
            // Directive lines themselves are not dimmed; close any open inactive run.
            if let Some(start) = cur_inactive_start.take() {
                ranges.push(InactiveRange {
                    start_line: start,
                    end_line: line_no.saturating_sub(1),
                });
            }
            line_no = end_line + 1;
            continue;
        }

        if !active_now {
            cur_inactive_start.get_or_insert(line_no);
        } else if let Some(start) = cur_inactive_start.take() {
            ranges.push(InactiveRange {
                start_line: start,
                end_line: line_no.saturating_sub(1),
            });
        }
        line_no += 1;
    }

    if let Some(start) = cur_inactive_start {
        if !raw_lines.is_empty() {
            ranges.push(InactiveRange {
                start_line: start,
                end_line: raw_lines.len() - 1,
            });
        }
    }
    ranges
}

/// Fast binary-search membership check on sorted [`InactiveRange`] slices (0-based line).
pub fn is_line_inactive(ranges: &[InactiveRange], line_0based: usize) -> bool {
    ranges
        .binary_search_by(|r| {
            if line_0based < r.start_line {
                std::cmp::Ordering::Greater
            } else if line_0based > r.end_line {
                std::cmp::Ordering::Less
            } else {
                std::cmp::Ordering::Equal
            }
        })
        .is_ok()
}

/// Blank out inactive preprocessor branch lines in C/C++ source text while preserving
/// exact newline positions (0-based line numbers remain unchanged for parsers & xref).
pub fn strip_inactive_lines(
    text: &str,
    project_macros: &HashMap<String, Option<i64>>,
) -> Option<String> {
    let ranges = eval_inactive_ranges(text, project_macros);
    strip_ranges_from_text(text, &ranges)
}

fn strip_ranges_from_text(text: &str, ranges: &[InactiveRange]) -> Option<String> {
    if ranges.is_empty() {
        return None;
    }
    let mut out = String::with_capacity(text.len());
    for (line_no, segment) in text.split_inclusive('\n').enumerate() {
        if is_line_inactive(ranges, line_no) {
            if segment.ends_with("\r\n") {
                out.push_str("\r\n");
            } else if segment.ends_with('\n') {
                out.push('\n');
            }
        } else {
            out.push_str(segment);
        }
    }
    Some(out)
}

/// Resolve a local `#include "header.h"` target relative to the including file's folder,
/// configured `-I` include directories, and the project root.
fn resolve_local_include(
    root: &Path,
    from_file: &Path,
    include_spec: &str,
    include_dirs: &[PathBuf],
) -> Option<PathBuf> {
    if let Some(parent) = from_file.parent() {
        let cand = parent.join(include_spec);
        if cand.is_file() {
            return Some(cand);
        }
    }
    for dir in include_dirs {
        let cand = dir.join(include_spec);
        if cand.is_file() {
            return Some(cand);
        }
    }
    let cand = root.join(include_spec);
    cand.is_file().then_some(cand)
}

/// Recursively collect object-like `#define` / `#undef` macros from local `#include "..."`
/// headers referenced by `text` (bounded depth 8, cycle-guarded by canonical path).
fn collect_included_macros(
    root: &Path,
    from_file: &Path,
    text: &str,
    include_dirs: &[PathBuf],
    macros: &mut HashMap<String, Option<i64>>,
    visited: &mut HashSet<PathBuf>,
    depth: usize,
) {
    if depth >= 8 {
        return;
    }
    let mut stack: Vec<BranchFrame> = Vec::new();
    let mut in_block_comment = false;
    for raw in text.lines() {
        let line = raw.trim_end_matches('\r');
        let starts_in_comment = advance_block_comment(line, &mut in_block_comment);
        let active_now = stack.last().is_none_or(|f| f.currently_active);
        let trimmed = line.trim_start();
        if starts_in_comment || !trimmed.starts_with('#') {
            continue;
        }
        let rest = trimmed.strip_prefix('#').unwrap_or("").trim_start();
        let (kw, arg) = match rest.find(|c: char| c.is_whitespace() || c == '(' || c == '"') {
            Some(at) => (&rest[..at], rest[at..].trim()),
            None => (rest, ""),
        };
        match kw {
            "include" if active_now => {
                if let Some(after_q) = arg.strip_prefix('"') {
                    if let Some(end_q) = after_q.find('"') {
                        let spec = &after_q[..end_q];
                        if let Some(inc_path) =
                            resolve_local_include(root, from_file, spec, include_dirs)
                        {
                            let canon = inc_path.canonicalize().unwrap_or_else(|_| inc_path.clone());
                            if visited.insert(canon) {
                                if let Ok(hdr_text) = fs::read_to_string(&inc_path) {
                                    collect_included_macros(
                                        root,
                                        &inc_path,
                                        &hdr_text,
                                        include_dirs,
                                        macros,
                                        visited,
                                        depth + 1,
                                    );
                                }
                            }
                        }
                    }
                }
            }
            "ifdef" => {
                let name = strip_line_comment(arg).split_whitespace().next().unwrap_or("");
                let cond = macros.get(name).map(|v| v.is_some());
                let take = active_now && cond.unwrap_or(true);
                stack.push(BranchFrame {
                    parent_active: active_now,
                    any_taken: active_now && cond == Some(true),
                    currently_active: take,
                });
            }
            "ifndef" => {
                let name = strip_line_comment(arg).split_whitespace().next().unwrap_or("");
                let cond = macros.get(name).map(|v| v.is_none());
                let take = active_now && cond.unwrap_or(true);
                stack.push(BranchFrame {
                    parent_active: active_now,
                    any_taken: active_now && cond == Some(true),
                    currently_active: take,
                });
            }
            "if" => {
                let cond = eval_expr(arg, macros);
                let take = active_now && cond.unwrap_or(true);
                stack.push(BranchFrame {
                    parent_active: active_now,
                    any_taken: active_now && cond == Some(true),
                    currently_active: take,
                });
            }
            "elif" => {
                if let Some(frame) = stack.last_mut() {
                    if !frame.parent_active || frame.any_taken {
                        frame.currently_active = false;
                    } else {
                        let cond = eval_expr(arg, macros);
                        frame.currently_active = cond.unwrap_or(true);
                        if cond == Some(true) {
                            frame.any_taken = true;
                        }
                    }
                }
            }
            "else" => {
                if let Some(frame) = stack.last_mut() {
                    frame.currently_active = frame.parent_active && !frame.any_taken;
                    frame.any_taken = true;
                }
            }
            "endif" => {
                stack.pop();
            }
            "define" if active_now && depth > 0 => {
                let clean = strip_line_comment(arg).trim();
                let name_end = clean
                    .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                    .unwrap_or(clean.len());
                let name = &clean[..name_end];
                let tail = &clean[name_end..];
                if !name.is_empty() && !tail.starts_with('(') {
                    let rhs = tail.trim();
                    let val = if rhs.is_empty() {
                        1
                    } else {
                        eval_expr_int(rhs, macros).unwrap_or(1)
                    };
                    macros.insert(name.to_owned(), Some(val));
                }
            }
            "undef" if active_now && depth > 0 => {
                if let Some(name) = strip_line_comment(arg).split_whitespace().next() {
                    macros.insert(name.to_owned(), None);
                }
            }
            _ => {}
        }
    }
}

/// Evaluate inactive preprocessor line ranges for `rel_path` using per-file
/// `compile_commands.json` macros, `.ggs/conditions.json` overrides, and transitive
/// macros propagated from local `#include "..."` headers.
pub fn eval_inactive_ranges_in_project(
    root: &str,
    rel_path: &str,
    text: &str,
    db: &CompileCommandsDb,
) -> Vec<InactiveRange> {
    let mut macros = db.macros_for_file(rel_path);
    let root_path = Path::new(root);
    let abs_file = root_path.join(rel_path);
    if text.contains("#include") || text.contains("# include") {
        let mut visited = HashSet::new();
        if let Ok(canon) = abs_file.canonicalize() {
            visited.insert(canon);
        }
        collect_included_macros(
            root_path,
            &abs_file,
            text,
            &db.include_dirs,
            &mut macros,
            &mut visited,
            0,
        );
        // Re-apply explicit user overrides from `.ggs/conditions.json` with highest priority.
        for (k, v) in &db.user_overrides {
            macros.insert(k.clone(), *v);
        }
    }
    eval_inactive_ranges(text, &macros)
}

/// Project-aware inactive-line stripper combining per-file `compile_commands.json` flags,
/// local `#include` macro propagation, and `.ggs/conditions.json` user overrides.
pub fn strip_inactive_lines_in_project(
    root: &str,
    rel_path: &str,
    text: &str,
    db: &CompileCommandsDb,
) -> Option<String> {
    let ranges = eval_inactive_ranges_in_project(root, rel_path, text, db);
    strip_ranges_from_text(text, &ranges)
}

/* ---------- Macro expansion engine ---------- */

struct RawMacroDef {
    params: Vec<String>,
    variadic: bool,
    body: String,
    definition: String,
    path: String,
    line: usize,
}

fn read_macro_def(store: &SymbolStore, name: &str) -> Option<RawMacroDef> {
    let def = store
        .lookup(name)
        .into_iter()
        .find(|s| s.kind == "macro")?;
    let abs = Path::new(store.root()).join(&def.path);
    let (bytes, _) = read_searchable(&abs)?;
    let text = String::from_utf8_lossy(&bytes);
    let lines: Vec<&str> = text.lines().collect();
    let mut joined = String::new();
    let mut idx = def.line;
    while idx < lines.len() {
        let raw = lines[idx].trim_end_matches('\r');
        if let Some(stripped) = raw.strip_suffix('\\') {
            joined.push_str(stripped);
            joined.push(' ');
            idx += 1;
        } else {
            joined.push_str(raw);
            break;
        }
    }
    let after_define = joined
        .trim_start()
        .strip_prefix('#')?
        .trim_start()
        .strip_prefix("define")?
        .trim_start();
    let rest = after_define.strip_prefix(name)?;

    let (params, variadic, body) = if let Some(after_paren) = rest.strip_prefix('(') {
        let close = after_paren.find(')')?;
        let mut variadic = false;
        let mut params = Vec::new();
        for p in after_paren[..close].split(',') {
            let p = p.trim();
            if p.is_empty() {
                continue;
            }
            if p == "..." {
                variadic = true;
            } else if let Some(named) = p.strip_suffix("...") {
                variadic = true;
                let trimmed = named.trim();
                if !trimmed.is_empty() {
                    params.push(trimmed.to_owned());
                }
            } else {
                params.push(p.to_owned());
            }
        }
        let body = strip_macro_body_comments(after_paren[close + 1..].trim());
        (params, variadic, body)
    } else {
        (Vec::new(), false, strip_macro_body_comments(rest.trim()))
    };

    Some(RawMacroDef {
        params,
        variadic,
        body,
        definition: joined.trim().to_owned(),
        path: def.path,
        line: def.line,
    })
}

/// Strip `// ...` and `/* ... */` comments from a `#define` replacement body while
/// preserving string and char literals verbatim so nested macro expansion never
/// comments out following tokens.
fn strip_macro_body_comments(body: &str) -> String {
    let chars: Vec<char> = body.chars().collect();
    let mut out = String::with_capacity(body.len());
    let mut i = 0;
    let mut in_str: Option<char> = None;
    while i < chars.len() {
        let c = chars[i];
        if let Some(q) = in_str {
            out.push(c);
            if c == '\\' && i + 1 < chars.len() {
                i += 1;
                out.push(chars[i]);
            } else if c == q {
                in_str = None;
            }
            i += 1;
            continue;
        }
        if c == '"' || c == '\'' {
            in_str = Some(c);
            out.push(c);
            i += 1;
            continue;
        }
        if c == '/' && i + 1 < chars.len() && chars[i + 1] == '/' {
            break;
        }
        if c == '/' && i + 1 < chars.len() && chars[i + 1] == '*' {
            i += 2;
            while i + 1 < chars.len() && !(chars[i] == '*' && chars[i + 1] == '/') {
                i += 1;
            }
            i = (i + 2).min(chars.len());
            if !out.ends_with(' ') && !chars.get(i).is_some_and(|ch| ch.is_whitespace()) {
                out.push(' ');
            }
            continue;
        }
        out.push(c);
        i += 1;
    }
    out.trim().to_owned()
}

/// Extract a `#define` definition (joining `\` continuations) from `store` and, when
/// `call_line` contains a function-like invocation `NAME(arg1, arg2)`, substitute
/// arguments (including `#` stringification, `##` token pasting, variadic `__VA_ARGS__`,
/// and bounded recursive expansion of nested macros).
pub fn expand_macro_at(
    store: &SymbolStore,
    name: &str,
    call_line: Option<&str>,
) -> Option<MacroExpansion> {
    let raw = read_macro_def(store, name)?;
    let step1 = if !raw.params.is_empty() || raw.variadic {
        if let Some(args) = call_line.and_then(|l| extract_call_args(l, name)) {
            substitute_macro_params(&raw.body, &raw.params, raw.variadic, &args)
        } else {
            raw.body.clone()
        }
    } else {
        raw.body.clone()
    };

    let mut active = HashSet::new();
    active.insert(name.to_owned());
    let expanded = expand_nested(store, &step1, &mut active, 0);

    Some(MacroExpansion {
        name: name.to_owned(),
        params: raw.params,
        definition: raw.definition,
        expanded,
        path: raw.path,
        line: raw.line,
    })
}

const MAX_MACRO_DEPTH: usize = 8;

fn expand_nested(
    store: &SymbolStore,
    text: &str,
    active: &mut HashSet<String>,
    depth: usize,
) -> String {
    if depth >= MAX_MACRO_DEPTH {
        return text.to_owned();
    }
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    let mut in_str: Option<char> = None;
    while i < chars.len() {
        let c = chars[i];
        if let Some(q) = in_str {
            out.push(c);
            if c == '\\' && i + 1 < chars.len() {
                i += 1;
                out.push(chars[i]);
            } else if c == q {
                in_str = None;
            }
            i += 1;
            continue;
        }
        if c == '"' || c == '\'' {
            in_str = Some(c);
            out.push(c);
            i += 1;
            continue;
        }
        if c.is_ascii_alphabetic() || c == '_' {
            let start = i;
            while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            let ident: String = chars[start..i].iter().collect();
            if !active.contains(&ident) {
                if let Some(sub) = read_macro_def(store, &ident) {
                    if sub.params.is_empty() && !sub.variadic {
                        active.insert(ident.clone());
                        let rep = expand_nested(store, &sub.body, active, depth + 1);
                        active.remove(&ident);
                        out.push_str(&rep);
                        continue;
                    }
                    // Function-like nested invocation: check for `(`
                    let mut j = i;
                    while j < chars.len() && chars[j].is_whitespace() {
                        j += 1;
                    }
                    if j < chars.len() && chars[j] == '(' {
                        let tail: String = chars[start..].iter().collect();
                        if let Some((args, consumed)) = extract_call_args_with_len(&tail, &ident) {
                            let subst =
                                substitute_macro_params(&sub.body, &sub.params, sub.variadic, &args);
                            active.insert(ident.clone());
                            let rep = expand_nested(store, &subst, active, depth + 1);
                            active.remove(&ident);
                            out.push_str(&rep);
                            i = start + consumed;
                            continue;
                        }
                    }
                }
            }
            out.push_str(&ident);
            continue;
        }
        out.push(c);
        i += 1;
    }
    out
}

fn extract_call_args(line: &str, name: &str) -> Option<Vec<String>> {
    extract_call_args_with_len(line, name).map(|(args, _)| args)
}

fn extract_call_args_with_len(line: &str, name: &str) -> Option<(Vec<String>, usize)> {
    let bytes = line.as_bytes();
    let is_ident = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let mut offset = 0usize;
    let open_byte = loop {
        let rel = line[offset..].find(name)?;
        let at = offset + rel;
        let end = at + name.len();
        let left_ok = at == 0 || !is_ident(bytes[at - 1]);
        let right_ok = end == bytes.len() || !is_ident(bytes[end]);
        if left_ok && right_ok {
            let trimmed_len = line[end..].len() - line[end..].trim_start().len();
            let p = end + trimmed_len;
            if bytes.get(p) == Some(&b'(') {
                break p;
            }
        }
        offset = end;
    };
    let mut args = Vec::new();
    let mut cur = String::new();
    let mut depth = 1usize;
    let mut in_str: Option<char> = None;
    let mut chars = line[open_byte + 1..].char_indices().peekable();
    while let Some((rel_idx, c)) = chars.next() {
        if let Some(q) = in_str {
            cur.push(c);
            if c == '\\' {
                if let Some((_, esc)) = chars.next() {
                    cur.push(esc);
                }
            } else if c == q {
                in_str = None;
            }
            continue;
        }
        match c {
            '"' | '\'' => {
                in_str = Some(c);
                cur.push(c);
            }
            '(' => {
                depth += 1;
                cur.push(c);
            }
            ')' => {
                depth -= 1;
                if depth == 0 {
                    if !cur.trim().is_empty() || !args.is_empty() {
                        args.push(cur.trim().to_owned());
                    }
                    let end_byte = open_byte + 1 + rel_idx + 1;
                    let consumed_chars = line[..end_byte].chars().count();
                    return Some((args, consumed_chars));
                }
                cur.push(c);
            }
            ',' if depth == 1 => {
                args.push(cur.trim().to_owned());
                cur.clear();
            }
            _ => cur.push(c),
        }
    }
    None
}

fn stringify_arg(arg: &str) -> String {
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    for c in arg.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}

fn substitute_macro_params(
    body: &str,
    params: &[String],
    variadic: bool,
    args: &[String],
) -> String {
    let mut map: HashMap<&str, String> = HashMap::new();
    for (idx, p) in params.iter().enumerate() {
        let val = args.get(idx).cloned().unwrap_or_default();
        map.insert(p.as_str(), val);
    }
    let va_args = if variadic && args.len() > params.len() {
        args[params.len()..].join(", ")
    } else {
        String::new()
    };
    if variadic {
        map.insert("__VA_ARGS__", va_args.clone());
    }

    // Handle GNU `, ## __VA_ARGS__`: elide comma when variadic args are empty, or keep `, ` when non-empty.
    let working = if variadic {
        if va_args.is_empty() {
            body.replace(", ##__VA_ARGS__", "")
                .replace(", ## __VA_ARGS__", "")
        } else {
            body.replace(", ##__VA_ARGS__", ", __VA_ARGS__")
                .replace(", ## __VA_ARGS__", ", __VA_ARGS__")
        }
    } else {
        body.to_owned()
    };

    let mut out = String::with_capacity(working.len());
    let chars: Vec<char> = working.chars().collect();
    let mut i = 0;
    let mut in_str: Option<char> = None;
    while i < chars.len() {
        let c = chars[i];
        if let Some(q) = in_str {
            out.push(c);
            if c == '\\' && i + 1 < chars.len() {
                i += 1;
                out.push(chars[i]);
            } else if c == q {
                in_str = None;
            }
            i += 1;
            continue;
        }
        if c == '"' || c == '\'' {
            in_str = Some(c);
            out.push(c);
            i += 1;
            continue;
        }
        // Token pasting `##`: remove surrounding spaces and concatenate tokens.
        if c == '#' && i + 1 < chars.len() && chars[i + 1] == '#' {
            while out.ends_with(' ') || out.ends_with('\t') {
                out.pop();
            }
            i += 2;
            while i < chars.len() && (chars[i] == ' ' || chars[i] == '\t') {
                i += 1;
            }
            continue;
        }
        // Stringification `#param`
        if c == '#' {
            let mut j = i + 1;
            while j < chars.len() && (chars[j] == ' ' || chars[j] == '\t') {
                j += 1;
            }
            let id_start = j;
            while j < chars.len() && (chars[j].is_alphanumeric() || chars[j] == '_') {
                j += 1;
            }
            if j > id_start {
                let tok: String = chars[id_start..j].iter().collect();
                if let Some(rep) = map.get(tok.as_str()) {
                    out.push_str(&stringify_arg(rep));
                    i = j;
                    continue;
                }
            }
            out.push(c);
            i += 1;
            continue;
        }
        if c.is_alphabetic() || c == '_' {
            let start = i;
            while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            let tok: String = chars[start..i].iter().collect();
            if let Some(rep) = map.get(tok.as_str()) {
                out.push_str(rep);
            } else {
                out.push_str(&tok);
            }
        } else {
            out.push(c);
            i += 1;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evaluates_inactive_preprocessor_branches() {
        let src = "\
#ifdef FEATURE_A
int a = 1;
#elif FEATURE_B == 2
int b = 2;
#else
int c = 3;
#endif
#if 0
int dead = 4;
#endif
";
        let mut macros = HashMap::new();
        macros.insert("FEATURE_A".to_owned(), None);
        macros.insert("FEATURE_B".to_owned(), Some(2));
        let ranges = eval_inactive_ranges(src, &macros);
        assert_eq!(
            ranges,
            vec![
                InactiveRange { start_line: 1, end_line: 1 },
                InactiveRange { start_line: 5, end_line: 5 },
                InactiveRange { start_line: 8, end_line: 8 },
            ]
        );
    }

    #[test]
    fn evaluates_full_c_constant_expressions_and_multiline_directives() {
        let src = "\
#if (VER_MAJOR * 100 + VER_MINOR) >= 402 && \\
    ((FLAGS & 0x0F) == (1 << 2))
int active_code = 1;
#else
int dead_branch = 2;
#endif
#if (1 ? (0b1010 ^ 0b0010) : 0) == 8 && 'A' == 65
int ok = 3;
#else
int dead2 = 4;
#endif
";
        let mut macros = HashMap::new();
        macros.insert("VER_MAJOR".to_owned(), Some(4));
        macros.insert("VER_MINOR".to_owned(), Some(5));
        macros.insert("FLAGS".to_owned(), Some(0x14));
        let ranges = eval_inactive_ranges(src, &macros);
        assert_eq!(
            ranges,
            vec![
                InactiveRange { start_line: 4, end_line: 4 },
                InactiveRange { start_line: 9, end_line: 9 },
            ]
        );
    }

    #[test]
    fn expands_function_like_macro_with_arguments() {
        let dir = tempfile::tempdir().unwrap();
        let src = "#define CLAMP(v, lo, hi) \\\n    ((v) < (lo) ? (lo) : ((v) > (hi) ? (hi) : (v)))\n";
        fs::write(dir.path().join("math.h"), src).unwrap();
        let root = dir.path().display().to_string();
        let store = SymbolStore::build(&root, 2, &|_, _| {}, &|| false).unwrap();
        let exp = expand_macro_at(&store, "CLAMP", Some("int x = CLAMP(speed, 0, 100);")).unwrap();
        assert_eq!(exp.params, vec!["v", "lo", "hi"]);
        assert_eq!(exp.expanded, "((speed) < (0) ? (0) : ((speed) > (100) ? (100) : (speed)))");
    }

    #[test]
    fn expands_stringify_token_paste_variadic_and_nested_macros() {
        let dir = tempfile::tempdir().unwrap();
        let src = "\
#define BASE_VAL 42
#define MAKE_FN(prefix, name) prefix##_##name(BASE_VAL, #name)
#define LOG(fmt, ...) printf(fmt, ##__VA_ARGS__)
";
        fs::write(dir.path().join("mac.h"), src).unwrap();
        let root = dir.path().display().to_string();
        let store = SymbolStore::build(&root, 2, &|_, _| {}, &|| false).unwrap();

        let exp = expand_macro_at(&store, "MAKE_FN", Some("MAKE_FN(drv, init);")).unwrap();
        assert_eq!(exp.expanded, "drv_init(42, \"init\")");

        let log_empty = expand_macro_at(&store, "LOG", Some("LOG(\"hi\");")).unwrap();
        assert_eq!(log_empty.expanded, "printf(\"hi\")");

        let log_args = expand_macro_at(&store, "LOG", Some("LOG(\"%d,%d\", 1, 2);")).unwrap();
        assert_eq!(log_args.expanded, "printf(\"%d,%d\", 1, 2)");
    }

    #[test]
    fn loads_compile_commands_and_strips_inactive_lines_preserving_line_numbers() {
        let dir = tempfile::tempdir().unwrap();
        let cc = r#"[{"directory":".","command":"clang -DUSE_FAST=1 -UDEBUG -c a.c","file":"a.c"}]"#;
        fs::write(dir.path().join("compile_commands.json"), cc).unwrap();
        let macros = load_effective_macros(&dir.path().display().to_string());
        assert_eq!(macros.get("USE_FAST"), Some(&Some(1)));
        assert_eq!(macros.get("DEBUG"), Some(&None));

        let src = "#ifdef DEBUG\nvoid dead_fn(void) {}\n#endif\nvoid live_fn(void) {}\n";
        let stripped = strip_inactive_lines(src, &macros).unwrap();
        assert_eq!(stripped.lines().count(), src.lines().count());
        assert!(!stripped.contains("dead_fn"));
        assert!(stripped.contains("live_fn"));
    }

    #[test]
    fn indeterminate_ifdef_never_dims_else_and_defined_requires_boundary() {
        let src = "\
#ifdef UNKNOWN_FLAG
int a = 1;
#else
int b = 2;
#endif
#if defined_flag
int c = 3;
#endif
";
        let mut macros = HashMap::new();
        macros.insert("defined_flag".to_owned(), Some(0));
        let ranges = eval_inactive_ranges(src, &macros);
        assert_eq!(ranges, vec![InactiveRange { start_line: 6, end_line: 6 }]);
    }

    #[test]
    fn per_file_compile_commands_and_include_macro_propagation_work() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().display().to_string();
        fs::write(dir.path().join("config.h"), "#define ENABLE_HW 1\n#undef LEGACY\n").unwrap();
        let src_a = "#include \"config.h\"\n#if ENABLE_HW && UNIT_A\nint a_live = 1;\n#else\nint a_dead = 2;\n#endif\n#ifdef LEGACY\nint leg_dead = 3;\n#endif\n";
        let src_b = "#ifdef UNIT_A\nint b_dead = 1;\n#else\nint b_live = 2;\n#endif\n";
        fs::write(dir.path().join("a.c"), src_a).unwrap();
        fs::write(dir.path().join("b.c"), src_b).unwrap();
        let cc = r#"[
            {"directory": ".", "command": "clang -DUNIT_A=1 -c a.c", "file": "a.c"},
            {"directory": ".", "command": "clang -UUNIT_A -c b.c", "file": "b.c"}
        ]"#;
        fs::write(dir.path().join("compile_commands.json"), cc).unwrap();

        let db = load_compile_commands_db(&root);
        let ra = eval_inactive_ranges_in_project(&root, "a.c", src_a, &db);
        assert_eq!(
            ra,
            vec![
                InactiveRange { start_line: 4, end_line: 4 },
                InactiveRange { start_line: 7, end_line: 7 },
            ]
        );
        let rb = eval_inactive_ranges_in_project(&root, "b.c", src_b, &db);
        assert_eq!(rb, vec![InactiveRange { start_line: 1, end_line: 1 }]);
    }

    #[test]
    fn strips_comments_inside_macro_bodies_during_nested_expansion() {
        let dir = tempfile::tempdir().unwrap();
        let src = "\
#define BASE_LIMIT 100 // trailing line comment
#define SCALE_VAL(x) (/* factor */ (x) * BASE_LIMIT)
";
        fs::write(dir.path().join("limits.h"), src).unwrap();
        let root = dir.path().display().to_string();
        let store = SymbolStore::build(&root, 2, &|_, _| {}, &|| false).unwrap();

        let exp = expand_macro_at(&store, "SCALE_VAL", Some("int r = SCALE_VAL(3);")).unwrap();
        assert_eq!(exp.expanded, "( (3) * 100)");
    }
}
