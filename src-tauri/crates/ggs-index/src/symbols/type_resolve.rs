//! Type resolution and member disambiguation:
//! resolves receiver expressions (`ptr->foo`, `obj.bar`, `a->b.c`, `get_ctx()->fn`,
//! `Ns::Type::fn`, `auto m = new Motor(); m->run()`) to their owning struct/class/trait
//! container using declared local/parameter/field types, typedef/`using` alias chains,
//! function return types, cast/initializer inference, and the `SymbolStore` inheritance
//! graph (`bases_of`).
//!
//! Powers:
//! - Receiver-disambiguated Go-to-Definition (`resolve_member_symbol`)
//! - `.` / `->` / `::` member auto-completion (`member_completions`)
//! - Receiver-aware `refsFrom` disambiguation in the Relation Window

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;

use serde::Serialize;

use crate::scan::read_searchable;
use crate::symbols::store::SymbolStore;
use crate::symbols::WorkspaceSymbol;

/// One member completion candidate returned for `.` / `->` / `::` access.
#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct MemberCompletion {
    pub name: String,
    pub kind: String,
    pub container: String,
    pub path: String,
    pub line: usize,
    /// `true` when inherited from a base class/interface rather than declared directly.
    pub inherited: bool,
}

const NON_TYPE_KEYWORDS: &[&str] = &[
    "return", "if", "else", "for", "while", "switch", "case", "break", "continue", "goto",
    "sizeof", "typeof", "new", "delete", "throw", "try", "catch", "const", "static", "extern",
    "volatile", "register", "inline", "virtual", "override", "public", "private", "protected",
    "struct", "class", "enum", "union", "typedef", "using", "namespace", "template", "typename",
    "auto", "let", "mut", "var", "val", "fn", "func", "function", "def", "pub", "async", "await",
    "import", "from", "export", "default", "void", "bool", "int", "char", "short", "long",
    "float", "double", "signed", "unsigned", "size_t", "ssize_t", "uint8_t", "uint16_t",
    "uint32_t", "uint64_t", "int8_t", "int16_t", "int32_t", "int64_t", "usize", "isize", "i32",
    "u32", "i64", "u64", "f32", "f64", "str", "string", "number", "boolean", "any", "unknown",
    "constexpr", "explicit", "friend", "noexcept", "nullptr", "NULL", "true", "false",
];

fn is_ident_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn is_candidate_type(tok: &str) -> bool {
    !tok.is_empty()
        && tok.chars().next().is_some_and(|c| c.is_alphabetic() || c == '_')
        && tok.chars().all(is_ident_char)
        && !NON_TYPE_KEYWORDS.contains(&tok)
}

/// Strip leading/trailing C/C++/Rust/TS type qualifiers and generic arguments to recover
/// the core type identifier (e.g. `const struct Foo*` -> `Foo`, `Arc<Mutex<Bar>>` -> `Bar`,
/// `Vec<Item>` -> `Item`, `&mut Session` -> `Session`, `Result<Session, Error>` -> `Session`).
pub fn normalize_type_name(raw: &str) -> Option<String> {
    let mut s = raw.trim();
    loop {
        let before = s;
        for prefix in [
            "const ",
            "constexpr ",
            "volatile ",
            "static ",
            "extern ",
            "inline ",
            "virtual ",
            "struct ",
            "class ",
            "enum ",
            "union ",
            "typename ",
            "mut ",
            "ref ",
            "pub ",
        ] {
            if let Some(rest) = s.strip_prefix(prefix) {
                s = rest.trim_start();
            }
        }
        if s == before {
            break;
        }
    }
    s = s.trim_start_matches(['&', '*']).trim();
    s = s.strip_prefix("mut ").unwrap_or(s).trim();

    // Unwrap common smart-pointer, guard, optional, and container generics.
    for wrapper in [
        "Arc<",
        "Rc<",
        "Box<",
        "Option<",
        "Result<",
        "Mutex<",
        "MutexGuard<",
        "RwLock<",
        "RwLockReadGuard<",
        "RwLockWriteGuard<",
        "RefCell<",
        "Ref<",
        "RefMut<",
        "Vec<",
        "unique_ptr<",
        "shared_ptr<",
        "weak_ptr<",
        "optional<",
        "vector<",
        "reference_wrapper<",
        "std::unique_ptr<",
        "std::shared_ptr<",
        "std::weak_ptr<",
        "std::optional<",
        "std::vector<",
        "std::reference_wrapper<",
        "ComPtr<",
        "QSharedPointer<",
        "QPointer<",
    ] {
        if let Some(inner) = s.strip_prefix(wrapper) {
            if let Some(end) = inner.rfind('>') {
                let first_arg = split_first_generic_arg(&inner[..end]);
                return normalize_type_name(first_arg);
            }
        }
    }

    // Drop trailing generics, pointers, references, array brackets, nullable `?`.
    if let Some(angle) = s.find('<') {
        s = &s[..angle];
    }
    s = s.trim_end_matches(['*', '&', '?', '[', ']']).trim();
    // Take the final path segment (`std::string` -> `string`, `crate::Foo` -> `Foo`).
    let base = s.rsplit("::").next().unwrap_or(s).trim();
    let base = base.rsplit('.').next().unwrap_or(base).trim();
    is_candidate_type(base).then(|| base.to_owned())
}

fn split_first_generic_arg(s: &str) -> &str {
    let mut depth = 0usize;
    for (idx, c) in s.char_indices() {
        match c {
            '<' | '(' | '[' => depth += 1,
            '>' | ')' | ']' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => return &s[..idx],
            _ => {}
        }
    }
    s
}

/// Extract `var_name -> TypeName` bindings visible at `cursor_line` (0-based) from `text`.
/// Covers C/C++, Rust, TypeScript, Go, Java, C#, and Python type annotations, plus
/// `auto`/`let`/`var` initializer expressions (`new T`, `static_cast<T>`, `(T*)x`, `T::new()`).
pub fn extract_var_types(text: &str, ext: &str, cursor_line: usize) -> HashMap<String, String> {
    let mut map: HashMap<String, String> = HashMap::new();
    let lines: Vec<&str> = text.lines().collect();
    if lines.is_empty() {
        return map;
    }
    let end = cursor_line.min(lines.len() - 1);
    let ext_lower = ext.to_ascii_lowercase();
    let colon_typed = matches!(ext_lower.as_str(), "rs" | "ts" | "tsx" | "py");

    // Scan lines up to cursor_line (capped to a generous 400-line window so huge files stay instant).
    let start = end.saturating_sub(400);
    for &line in &lines[start..=end] {
        let trimmed = line.trim();
        if trimmed.is_empty()
            || trimmed.starts_with("//")
            || trimmed.starts_with("/*")
            || trimmed.starts_with('*')
            || trimmed.starts_with('#')
        {
            continue;
        }
        // Track enclosing `impl TypeName` / `class TypeName` / `struct TypeName` for `self`/`this`.
        if let Some(rest) = trimmed.strip_prefix("impl ") {
            let clean = rest.split(['{', '<', ' ']).find(|p| is_candidate_type(p));
            if let Some(ty) = clean {
                map.insert("self".to_owned(), ty.to_owned());
                map.insert("Self".to_owned(), ty.to_owned());
            }
        } else if let Some(rest) = trimmed
            .strip_prefix("class ")
            .or_else(|| trimmed.strip_prefix("export class "))
            .or_else(|| trimmed.strip_prefix("public class "))
            .or_else(|| trimmed.strip_prefix("struct "))
        {
            if let Some(ty) = rest.split(['{', ':', '<', ' ']).find(|p| is_candidate_type(p)) {
                map.insert("this".to_owned(), ty.to_owned());
                map.insert("self".to_owned(), ty.to_owned());
            }
        } else if matches!(ext_lower.as_str(), "cpp" | "cc" | "cxx" | "hpp" | "hh" | "hxx" | "ipp")
            && trimmed.contains("::")
            && trimmed.contains('(')
            && !trimmed.ends_with(';')
        {
            if let Some(open) = trimmed.find('(') {
                let before = trimmed[..open].trim();
                if let Some((lhs, _)) = before.rsplit_once("::") {
                    let owner = lhs
                        .split(|c: char| !c.is_alphanumeric() && c != '_')
                        .rfind(|p| !p.is_empty());
                    if let Some(ty) = owner.filter(|t| is_candidate_type(t)) {
                        map.insert("this".to_owned(), ty.to_owned());
                    }
                }
            }
        }

        // Go receiver: `func (r *MyType) Method(...)`
        if ext_lower == "go" {
            if let Some(rest) = trimmed.strip_prefix("func (") {
                if let Some(close) = rest.find(')') {
                    let parts: Vec<&str> = rest[..close].split_whitespace().collect();
                    if parts.len() == 2 {
                        if let Some(ty) = normalize_type_name(parts[1]) {
                            map.insert(parts[0].to_owned(), ty);
                        }
                    }
                }
            }
            // Go short composite literal: `x := &MyStruct{` or `x := MyStruct{`
            if let Some((lhs, rhs)) = trimmed.split_once(":=") {
                let var = lhs.trim();
                let rhs = rhs.trim().trim_start_matches('&');
                if let Some(brace) = rhs.find('{') {
                    if let Some(ty) = normalize_type_name(&rhs[..brace]) {
                        if is_candidate_type(var) {
                            map.insert(var.to_owned(), ty);
                        }
                    }
                }
            }
        }

        // Colon-typed declarations (`let x: Foo`, `param: &mut Bar`, `x: Baz = ...`).
        if colon_typed {
            parse_colon_bindings(trimmed, &mut map);
        }

        // Type-first declarations (C/C++/Java/C#): `Foo *ptr = ...;` or `(const Bar& b, Baz c)`.
        parse_type_first_bindings(trimmed, &mut map);

        // Initializer-inferred bindings (`auto x = new Foo()`, `let x = Foo::new()`,
        // `auto p = static_cast<Bar*>(raw)`, `auto p = (Bar*)raw`).
        parse_initializer_bindings(trimmed, &mut map);

        // C++ range-based for loop: `for (const auto &item : items)` or `for (auto m : motors)`.
        parse_range_for_binding(trimmed, &mut map);
    }
    map
}

fn parse_range_for_binding(line: &str, out: &mut HashMap<String, String>) {
    let Some(after_for) = line.strip_prefix("for") else {
        return;
    };
    let rest = after_for.trim_start();
    let Some(after_open) = rest.strip_prefix('(') else {
        return;
    };
    let Some(close) = after_open.rfind(')') else {
        return;
    };
    let inner = &after_open[..close];
    // Split on single `:` (not `::`).
    let bytes = inner.as_bytes();
    let mut colon_at = None;
    for i in 0..bytes.len() {
        if bytes[i] == b':'
            && bytes.get(i + 1) != Some(&b':')
            && (i == 0 || bytes[i - 1] != b':')
        {
            colon_at = Some(i);
            break;
        }
    }
    let Some(at) = colon_at else {
        return;
    };
    let lhs = inner[..at].trim();
    let rhs = inner[at + 1..].trim();
    let container_var = rhs
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .find(|p| !p.is_empty());
    let Some(container_var) = container_var else {
        return;
    };
    let lhs_tokens: Vec<&str> = lhs.split_whitespace().collect();
    if lhs_tokens.len() < 2 {
        return;
    }
    let var = lhs_tokens[lhs_tokens.len() - 1].trim_start_matches(['*', '&']);
    if !is_candidate_type(var) {
        return;
    }
    if lhs_tokens.iter().any(|&t| t == "auto" || t == "auto&" || t == "auto*") {
        if let Some(elem_ty) = out.get(container_var).cloned() {
            out.insert(var.to_owned(), elem_ty);
        }
    }
}

fn parse_initializer_bindings(line: &str, out: &mut HashMap<String, String>) {
    let Some((lhs, rhs)) = line.split_once('=') else {
        return;
    };
    // Skip `==`, `!=`, `<=`, `>=`, `=>`.
    if rhs.starts_with('=') || rhs.starts_with('>') {
        return;
    }
    if lhs.ends_with(['!', '<', '>', '+', '-', '*', '/', '%', '&', '|', '^', ':']) {
        return;
    }
    let lhs_tokens: Vec<&str> = lhs.split_whitespace().collect();
    if lhs_tokens.len() < 2 {
        return;
    }
    let is_inferred_decl = lhs_tokens.iter().any(|&t| {
        matches!(
            t,
            "auto" | "auto*" | "auto&" | "let" | "const" | "var" | "val"
        )
    });
    if !is_inferred_decl {
        return;
    }
    let var = lhs_tokens[lhs_tokens.len() - 1]
        .trim_start_matches(['*', '&'])
        .trim_end_matches([';', ',']);
    if !is_candidate_type(var) || out.contains_key(var) {
        return;
    }
    let rhs = rhs.trim().trim_end_matches(';').trim();
    if let Some(ty) = infer_type_from_rhs(rhs) {
        out.insert(var.to_owned(), ty);
    }
}

fn infer_type_from_rhs(rhs: &str) -> Option<String> {
    let rhs = rhs.trim();
    // `new Foo(...)` or `new ns::Foo{...}`
    if let Some(rest) = rhs.strip_prefix("new ") {
        let end = rest.find(['(', '{', '[', ';']).unwrap_or(rest.len());
        return normalize_type_name(&rest[..end]);
    }
    // C++ casts: `static_cast<Foo*>(...)`, `dynamic_cast<Foo*>(...)`, `reinterpret_cast<Foo*>(...)`
    for cast in [
        "static_cast<",
        "dynamic_cast<",
        "reinterpret_cast<",
        "const_cast<",
        "std::make_unique<",
        "std::make_shared<",
        "make_unique<",
        "make_shared<",
    ] {
        if let Some(rest) = rhs.strip_prefix(cast) {
            if let Some(close) = rest.find('>') {
                return normalize_type_name(&rest[..close]);
            }
        }
    }
    // C-style cast: `(struct Foo *)expr`
    if let Some(rest) = rhs.strip_prefix('(') {
        if let Some(close) = rest.find(')') {
            let inside = rest[..close].trim();
            if inside.contains('*') || inside.starts_with("struct ") || inside.starts_with("const ")
            {
                if let Some(ty) = normalize_type_name(inside) {
                    return Some(ty);
                }
            }
        }
    }
    // Rust / C++ associated constructor: `Foo::new(...)`, `Foo::default()`, `Foo::from(...)`
    if let Some((prefix, tail)) = rhs.split_once("::") {
        if tail.starts_with("new(")
            || tail.starts_with("default(")
            || tail.starts_with("from(")
            || tail.starts_with("with_")
            || tail.starts_with("open(")
            || tail.starts_with("create(")
        {
            return normalize_type_name(prefix);
        }
    }
    // Direct constructor / struct literal with uppercase initial: `Motor { ... }` or `Motor(...)`
    let head_end = rhs.find(['(', '{']).unwrap_or(0);
    if head_end > 0 {
        let head = rhs[..head_end].trim();
        let last = head.rsplit("::").next().unwrap_or(head);
        if last.chars().next().is_some_and(char::is_uppercase) {
            return normalize_type_name(head);
        }
    }
    None
}

fn parse_colon_bindings(line: &str, out: &mut HashMap<String, String>) {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b':' && bytes.get(i + 1) != Some(&b':') && i > 0 && bytes[i - 1] != b':' {
            // Identifier immediately before `:`
            let mut left = i;
            while left > 0 && bytes[left - 1].is_ascii_whitespace() {
                left -= 1;
            }
            let end_id = left;
            while left > 0 && (bytes[left - 1].is_ascii_alphanumeric() || bytes[left - 1] == b'_') {
                left -= 1;
            }
            let var = &line[left..end_id];
            if is_candidate_type(var) {
                let rhs = &line[i + 1..];
                let end_ty = rhs.find(['=', ',', ')', ';', '{']).unwrap_or(rhs.len());
                if let Some(ty) = normalize_type_name(&rhs[..end_ty]) {
                    out.insert(var.to_owned(), ty);
                }
            }
        }
        i += 1;
    }
}

fn parse_type_first_bindings(line: &str, out: &mut HashMap<String, String>) {
    // Also inspect parameter lists inside `(...)`.
    let mut segments: Vec<&str> = Vec::new();
    if let (Some(open), Some(close)) = (line.find('('), line.rfind(')')) {
        if close > open {
            for param in line[open + 1..close].split(',') {
                segments.push(param.trim());
            }
        }
    }
    // Strip trailing `= ...` initializer for statement-level declarations.
    let head = line
        .split('=')
        .next()
        .unwrap_or(line)
        .trim_end_matches(';')
        .trim();
    if !head.contains('(') {
        segments.push(head);
    }

    for seg in segments {
        let seg = seg.trim();
        if seg.is_empty() {
            continue;
        }
        let tokens: Vec<&str> = seg.split_whitespace().collect();
        if tokens.len() < 2 {
            continue;
        }
        let raw_var = tokens[tokens.len() - 1]
            .trim_start_matches(['*', '&'])
            .trim_end_matches(['[', ']', ';', ',']);
        if raw_var.is_empty()
            || !raw_var.chars().all(is_ident_char)
            || NON_TYPE_KEYWORDS.contains(&raw_var)
        {
            continue;
        }
        let type_part = tokens[..tokens.len() - 1].join(" ");
        if let Some(ty) = normalize_type_name(&type_part) {
            if ty != raw_var {
                out.insert(raw_var.to_owned(), ty);
            }
        }
    }
}

/// Extract the return type of a function/method declaration line for `name`:
/// handles C/C++/Java/C# (`Motor *get_motor(...)`, `const Motor& Factory::create(...)`),
/// Rust (`fn get_motor(...) -> Motor`), Python (`def get_motor(...) -> Motor:`),
/// TypeScript (`getMotor(): Motor`), and Go (`func getMotor() *Motor`).
fn parse_return_type_from_line(line: &str, name: &str) -> Option<String> {
    let trimmed = line.trim();
    // Arrow return type (Rust / Python / C++ trailing return): `... ) -> ReturnType`
    if let Some((_, after_arrow)) = trimmed.split_once("->") {
        let end = after_arrow
            .find(['{', ';', ':', '='])
            .unwrap_or(after_arrow.len());
        if let Some(ty) = normalize_type_name(&after_arrow[..end]) {
            return Some(ty);
        }
    }
    // TypeScript return type: `name(...): ReturnType`
    if let Some(close_paren) = trimmed.rfind(')') {
        let after = trimmed[close_paren + 1..].trim();
        if let Some(rest) = after.strip_prefix(':') {
            let end = rest.find(['{', ';', '=']).unwrap_or(rest.len());
            if let Some(ty) = normalize_type_name(&rest[..end]) {
                return Some(ty);
            }
        }
        // Go return type: `func ... name(...) *ReturnType {`
        if trimmed.starts_with("func ") {
            let end = after.find('{').unwrap_or(after.len());
            if let Some(ty) = normalize_type_name(&after[..end]) {
                return Some(ty);
            }
        }
    }
    // C/C++/Java/C# prefix return type: `<ReturnType> [Class::]name(...)`
    let open_paren = trimmed.find('(')?;
    let before_paren = trimmed[..open_paren].trim();
    let name_pos = before_paren.rfind(name)?;
    let prefix = before_paren[..name_pos].trim();
    // Strip trailing `Class::` qualifier on out-of-line C++ methods.
    let prefix = if let Some(no_qual) = prefix.strip_suffix("::") {
        let q_start = no_qual
            .char_indices()
            .rev()
            .find(|&(_, c)| !c.is_alphanumeric() && c != '_' && c != ':')
            .map(|(i, c)| i + c.len_utf8())
            .unwrap_or(0);
        no_qual[..q_start].trim()
    } else {
        prefix
    };
    normalize_type_name(prefix)
}

/// Resolve C/C++/Rust/TS type aliases (`typedef Old New;`, `typedef struct Tag Alias;`,
/// `using Alias = Target;`, `type Alias = Target;`) transitively with cycle protection.
pub fn resolve_type_alias(store: &SymbolStore, name: &str) -> String {
    let mut current = name.to_owned();
    let mut visited = HashSet::new();
    visited.insert(current.clone());
    for _ in 0..8 {
        if !store.members_of(&current, 1, None).is_empty() {
            return current;
        }
        let Some(next) = single_step_type_alias(store, &current) else {
            return current;
        };
        if !visited.insert(next.clone()) {
            return current;
        }
        current = next;
    }
    current
}

fn single_step_type_alias(store: &SymbolStore, alias: &str) -> Option<String> {
    for def in store.lookup(alias) {
        if def.kind != "type" {
            continue;
        }
        let abs = Path::new(store.root()).join(&def.path);
        let Some((bytes, _)) = read_searchable(&abs) else {
            continue;
        };
        let text = String::from_utf8_lossy(&bytes);
        let lines: Vec<&str> = text.lines().collect();
        let Some(&line) = lines.get(def.line) else {
            continue;
        };
        let trimmed = line.trim();
        // `using Alias = Target;` or `type Alias = Target;`
        if let Some((_, rhs)) = trimmed.split_once('=') {
            let end = rhs.find(';').unwrap_or(rhs.len());
            if let Some(target) = normalize_type_name(&rhs[..end]) {
                if target != alias {
                    return Some(target);
                }
            }
        }
        // `typedef struct Tag { ... } Alias;` or `typedef OldType *Alias;`
        if let Some(after_td) = trimmed.strip_prefix("typedef ") {
            let before_brace = after_td.split('{').next().unwrap_or(after_td).trim();
            if let Some(tag_rest) = before_brace
                .strip_prefix("struct ")
                .or_else(|| before_brace.strip_prefix("union "))
                .or_else(|| before_brace.strip_prefix("class "))
            {
                let tag = tag_rest
                    .split(|c: char| !c.is_alphanumeric() && c != '_')
                    .next()
                    .unwrap_or("");
                if is_candidate_type(tag) && tag != alias {
                    return Some(tag.to_owned());
                }
            }
            // Single-line `typedef const OldType *Alias;`
            let stmt = after_td.trim_end_matches(';').trim();
            if let Some(pos) = stmt.rfind(alias) {
                let target_part = stmt[..pos].trim();
                if let Some(target) = normalize_type_name(target_part) {
                    if target != alias {
                        return Some(target);
                    }
                }
            }
        }
    }
    None
}

/// Inspect `line_text` at 0-based character column `col` to see if the cursor sits on or
/// right after a member-access chain (`a->b.c`, `ptr->`, `Foo::bar`).
/// Returns `(receiver_chain, member_prefix)`.
pub fn member_access_at(line_text: &str, col_0based: usize) -> Option<(Vec<String>, String)> {
    let chars: Vec<char> = line_text.chars().collect();
    let mut pos = col_0based.min(chars.len());
    // Expand right if cursor is inside the member identifier.
    let mut member_end = pos;
    while member_end < chars.len() && is_ident_char(chars[member_end]) {
        member_end += 1;
    }
    let mut member_start = pos;
    while member_start > 0 && is_ident_char(chars[member_start - 1]) {
        member_start -= 1;
    }
    let member_prefix: String = chars[member_start..member_end].iter().collect();
    pos = member_start;

    // Walk backwards collecting `.` / `->` / `::` separated receiver identifiers.
    let mut chain_rev: Vec<String> = Vec::new();
    loop {
        while pos > 0 && chars[pos - 1].is_whitespace() {
            pos -= 1;
        }
        let has_op = if pos >= 2
            && ((chars[pos - 2] == '-' && chars[pos - 1] == '>')
                || (chars[pos - 2] == ':' && chars[pos - 1] == ':'))
        {
            pos -= 2;
            true
        } else if pos >= 1 && chars[pos - 1] == '.' {
            pos -= 1;
            true
        } else {
            false
        };
        if !has_op {
            break;
        }
        while pos > 0 && chars[pos - 1].is_whitespace() {
            pos -= 1;
        }
        // Handle parenthesized dereference `(*ptr).field` as well as call/subscript suffixes
        // `get_ctx()->field`, `arr[i].field`.
        let mut paren_ident: Option<String> = None;
        while pos > 0 && matches!(chars[pos - 1], ')' | ']') {
            let close = chars[pos - 1];
            let open = if close == ')' { '(' } else { '[' };
            let close_pos = pos - 1;
            let mut depth = 1usize;
            pos -= 1;
            while pos > 0 && depth > 0 {
                pos -= 1;
                if chars[pos] == close {
                    depth += 1;
                } else if chars[pos] == open {
                    depth -= 1;
                }
            }
            if depth > 0 {
                break;
            }
            if close == ')' && paren_ident.is_none() && pos < close_pos {
                let inside: String = chars[pos + 1..close_pos].iter().collect();
                let inner = inside.trim().trim_start_matches(['*', '&']).trim();
                if !inner.is_empty() && inner.chars().all(is_ident_char) {
                    paren_ident = Some(inner.to_owned());
                }
            }
            while pos > 0 && chars[pos - 1].is_whitespace() {
                pos -= 1;
            }
        }
        let end_id = pos;
        while pos > 0 && is_ident_char(chars[pos - 1]) {
            pos -= 1;
        }
        if pos == end_id {
            if let Some(inner) = paren_ident {
                chain_rev.push(inner);
                continue;
            }
            break;
        }
        let ident: String = chars[pos..end_id].iter().collect();
        chain_rev.push(ident);
    }
    if chain_rev.is_empty() {
        return None;
    }
    chain_rev.reverse();
    Some((chain_rev, member_prefix))
}

/// Collect `root_type` plus all transitive base types in BFS order (`(type_name, inherited)`).
fn type_hierarchy(store: &SymbolStore, root_type: &str) -> Vec<(String, bool)> {
    let resolved_root = resolve_type_alias(store, root_type);
    let mut out = Vec::new();
    let mut visited = HashSet::new();
    let mut queue = VecDeque::new();
    visited.insert(resolved_root.clone());
    queue.push_back((resolved_root, false));
    while let Some((ty, inherited)) = queue.pop_front() {
        let bases = store.bases_of(&ty);
        out.push((ty, inherited));
        for base in bases {
            let resolved_base = resolve_type_alias(store, &base);
            if visited.insert(resolved_base.clone()) {
                queue.push_back((resolved_base, true));
            }
        }
    }
    out
}

/// Extract `var -> vec![TypeArg1, ...]` template argument bindings visible at `cursor_line`
/// (e.g. `MyBox<Motor> b;` -> `b -> ["Motor"]`).
fn extract_var_template_args(text: &str, cursor_line: usize) -> HashMap<String, Vec<String>> {
    let mut map: HashMap<String, Vec<String>> = HashMap::new();
    let lines: Vec<&str> = text.lines().collect();
    if lines.is_empty() {
        return map;
    }
    let end = cursor_line.min(lines.len() - 1);
    let start = end.saturating_sub(400);
    for &line in &lines[start..=end] {
        let trimmed = line.trim();
        if !trimmed.contains('<') || !trimmed.contains('>') {
            continue;
        }
        let head = trimmed
            .split('=')
            .next()
            .unwrap_or(trimmed)
            .trim_end_matches(';')
            .trim();
        let Some(lt) = head.find('<') else { continue };
        let Some(gt) = head.rfind('>') else { continue };
        if gt <= lt + 1 {
            continue;
        }
        let args: Vec<String> = head[lt + 1..gt]
            .split(',')
            .filter_map(normalize_type_name)
            .collect();
        if args.is_empty() {
            continue;
        }
        let after = head[gt + 1..].trim();
        let var = after
            .split_whitespace()
            .last()
            .unwrap_or("")
            .trim_start_matches(['*', '&'])
            .trim_end_matches(['[', ']', ';', ',', ')']);
        if is_candidate_type(var) {
            map.insert(var.to_owned(), args);
        }
    }
    map
}

/// Extract `using namespace Foo;` names visible in `text` up to `cursor_line`.
fn extract_using_namespaces(text: &str, cursor_line: usize) -> Vec<String> {
    let mut out = Vec::new();
    for line in text.lines().take(cursor_line + 1) {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("using namespace ") {
            let ns = rest.trim_end_matches(';').trim();
            let last = ns.rsplit("::").next().unwrap_or(ns).trim();
            if is_candidate_type(last) && !out.iter().any(|x| x == last) {
                out.push(last.to_owned());
            }
        }
    }
    out
}

/// Extract template parameter names (`template <typename T, class U>`) from the line
/// declaring or immediately preceding `container` in `store`.
fn container_template_params(store: &SymbolStore, container: &str) -> Vec<String> {
    for def in store.lookup(container) {
        if !matches!(def.kind.as_str(), "class" | "struct" | "interface") {
            continue;
        }
        let abs = Path::new(store.root()).join(&def.path);
        let Some((bytes, _)) = read_searchable(&abs) else {
            continue;
        };
        let text = String::from_utf8_lossy(&bytes);
        let lines: Vec<&str> = text.lines().collect();
        if lines.is_empty() {
            continue;
        }
        let to = def.line.min(lines.len() - 1);
        let from = def.line.saturating_sub(2).min(to);
        let snippet = lines[from..=to].join(" ");
        if let Some(tpl_at) = snippet.find("template") {
            let after = &snippet[tpl_at + 8..];
            if let (Some(lt), Some(gt)) = (after.find('<'), after.find('>')) {
                if gt > lt {
                    let params: Vec<String> = after[lt + 1..gt]
                        .split(',')
                        .filter_map(|p| {
                            let p = p.split('=').next().unwrap_or(p).trim();
                            let name = p.split_whitespace().last()?;
                            is_candidate_type(name).then(|| name.to_owned())
                        })
                        .collect();
                    if !params.is_empty() {
                        return params;
                    }
                }
            }
        }
    }
    Vec::new()
}

/// Infer the declared type (or return type for methods) of a field/method `member` inside
/// `container` by reading its declaration line from disk, substituting any active
/// template type arguments (`T -> Motor`).
fn member_declared_type_with_args(
    store: &SymbolStore,
    container: &str,
    member: &str,
    template_args: &[String],
) -> Option<String> {
    let tpl_params = if template_args.is_empty() {
        Vec::new()
    } else {
        container_template_params(store, container)
    };
    let substitute = |ty: String| -> String {
        if let Some(idx) = tpl_params.iter().position(|p| p == &ty) {
            if let Some(bound) = template_args.get(idx) {
                return bound.clone();
            }
        }
        ty
    };
    for (ty, _) in type_hierarchy(store, container) {
        for (path, row) in store.members_of(&ty, 128, None) {
            if row.name != member {
                continue;
            }
            let abs = Path::new(store.root()).join(&path);
            let Some((bytes, _)) = read_searchable(&abs) else {
                continue;
            };
            let text = String::from_utf8_lossy(&bytes);
            let Some(line) = text.lines().nth(row.line) else {
                continue;
            };
            if matches!(row.kind, "function" | "method") {
                if let Some(ret) = parse_return_type_from_line(line, member) {
                    let mapped = substitute(ret);
                    return Some(resolve_type_alias(store, &mapped));
                }
            }
            let mut bindings = HashMap::new();
            parse_colon_bindings(line, &mut bindings);
            parse_type_first_bindings(line, &mut bindings);
            if let Some(found) = bindings.get(member) {
                let mapped = substitute(found.clone());
                return Some(resolve_type_alias(store, &mapped));
            }
        }
    }
    None
}

/// Resolve a receiver chain (`["ptr", "inner"]` or `["get_motor"]`) at `cursor_line` to
/// the final container type name in `store`, resolving typedef/`using` aliases, template
/// type arguments, `using namespace` imports, and function/method return types.
pub fn resolve_chain_type(
    store: &SymbolStore,
    text: &str,
    ext: &str,
    cursor_line: usize,
    chain: &[String],
) -> Option<String> {
    let first = chain.first()?;
    let bindings = extract_var_types(text, ext, cursor_line);
    let tpl_args_map = extract_var_template_args(text, cursor_line);
    let using_ns = extract_using_namespaces(text, cursor_line);
    let mut active_tpl_args: Vec<String> = tpl_args_map.get(first).cloned().unwrap_or_default();

    // Direct type/namespace name (`MyClass::method`) or bound variable (`ptr->method`).
    let mut current = if let Some(ty) = bindings.get(first) {
        resolve_type_alias(store, ty)
    } else if !store.members_of(first, 1, None).is_empty() {
        first.clone()
    } else {
        // Fallback: check if `first` is a global variable, typedef, or function in the
        // store whose declaration line carries a type or return type (including imported
        // namespaces).
        let defs = store.lookup(first);
        let mut inferred = None;
        for def in defs {
            if let Some(ref c) = def.container {
                if !using_ns.is_empty() && !using_ns.iter().any(|ns| ns == c) {
                    continue;
                }
            }
            let abs = Path::new(store.root()).join(&def.path);
            if let Some((bytes, _)) = read_searchable(&abs) {
                let file_text = String::from_utf8_lossy(&bytes);
                if let Some(line) = file_text.lines().nth(def.line) {
                    if matches!(def.kind.as_str(), "function" | "method") {
                        if let Some(ret) = parse_return_type_from_line(line, first) {
                            inferred = Some(resolve_type_alias(store, &ret));
                            break;
                        }
                    }
                    let mut b = HashMap::new();
                    parse_colon_bindings(line, &mut b);
                    parse_type_first_bindings(line, &mut b);
                    if let Some(ty) = b.get(first) {
                        inferred = Some(resolve_type_alias(store, ty));
                        break;
                    }
                }
            }
        }
        if inferred.is_none() {
            let resolved = resolve_type_alias(store, first);
            if resolved != *first && !store.members_of(&resolved, 1, None).is_empty() {
                inferred = Some(resolved);
            }
        }
        inferred?
    };

    for segment in &chain[1..] {
        current = member_declared_type_with_args(store, &current, segment, &active_tpl_args)?;
        active_tpl_args.clear();
    }
    Some(resolve_type_alias(store, &current))
}

/// Receiver-disambiguated Go-to-Definition for `name` at `(cursor_line, col_0based)`.
/// Returns empty when `name` is not a member access or its receiver type cannot be
/// resolved, allowing callers to fall back to `store.lookup(name)`.
pub fn resolve_member_symbol(
    store: &SymbolStore,
    text: &str,
    ext: &str,
    cursor_line: usize,
    col_0based: usize,
    name: &str,
) -> Vec<WorkspaceSymbol> {
    let Some(line_text) = text.lines().nth(cursor_line) else {
        return Vec::new();
    };
    let Some((chain, _)) = member_access_at(line_text, col_0based) else {
        return Vec::new();
    };
    let Some(container) = resolve_chain_type(store, text, ext, cursor_line, &chain) else {
        return Vec::new();
    };
    let mut hits = Vec::new();
    for (ty, _) in type_hierarchy(store, &container) {
        for (path, row) in store.members_of(&ty, 256, None) {
            if row.name == name {
                hits.push(WorkspaceSymbol {
                    kind: row.kind.to_owned(),
                    name: row.name,
                    path,
                    line: row.line,
                    column: 0,
                    end_line: row.end_line,
                    container: row.container,
                });
            }
        }
        if !hits.is_empty() {
            break;
        }
    }
    hits
}

/// Member auto-completion candidates after `.` / `->` / `::` at `(cursor_line, col_0based)`.
pub fn member_completions(
    store: &SymbolStore,
    text: &str,
    ext: &str,
    cursor_line: usize,
    col_0based: usize,
    limit: usize,
) -> Vec<MemberCompletion> {
    if limit == 0 {
        return Vec::new();
    }
    let Some(line_text) = text.lines().nth(cursor_line) else {
        return Vec::new();
    };
    let Some((chain, prefix)) = member_access_at(line_text, col_0based) else {
        return Vec::new();
    };
    let Some(container) = resolve_chain_type(store, text, ext, cursor_line, &chain) else {
        return Vec::new();
    };
    let prefix_lower = prefix.to_ascii_lowercase();
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for (ty, inherited) in type_hierarchy(store, &container) {
        for (path, row) in store.members_of(&ty, limit.saturating_mul(2).max(64), None) {
            if !prefix_lower.is_empty() && !row.name.to_ascii_lowercase().starts_with(&prefix_lower)
            {
                continue;
            }
            if !seen.insert(row.name.clone()) {
                continue;
            }
            out.push(MemberCompletion {
                name: row.name,
                kind: row.kind.to_owned(),
                container: row.container.unwrap_or_else(|| ty.clone()),
                path,
                line: row.line,
                inherited,
            });
            if out.len() >= limit {
                return out;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn resolves_pointer_member_and_inherited_completions() {
        let dir = tempfile::tempdir().unwrap();
        let cpp = r#"class Base {
public:
    void reset() {}
};
class Motor : public Base {
public:
    int speed;
    void init() {}
};
class Sensor {
public:
    void init() {}
};
void drive(Motor *m, Sensor *s) {
    m->init();
    m->res
}
"#;
        fs::write(dir.path().join("motor.cpp"), cpp).unwrap();
        let root = dir.path().display().to_string();
        let store = SymbolStore::build(&root, 2, &|_, _| {}, &|| false).unwrap();

        let hits = resolve_member_symbol(&store, cpp, "cpp", 14, 7, "init");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].container.as_deref(), Some("Motor"));

        let comps = member_completions(&store, cpp, "cpp", 15, 10, 20);
        assert!(comps.iter().any(|c| c.name == "reset" && c.inherited));
    }

    #[test]
    fn resolves_typedef_chains_return_types_and_auto_initializers() {
        let dir = tempfile::tempdir().unwrap();
        let cpp = r#"struct Motor {
    int rpm;
    void spin() {}
};
typedef Motor MotorAlias;
using MotorHandle = MotorAlias;
MotorHandle *get_motor(void) { return 0; }
void test_fn(MotorHandle *h) {
    h->spin();
    get_motor()->spin();
    auto *m = new Motor();
    m->rpm;
}
"#;
        fs::write(dir.path().join("chain.cpp"), cpp).unwrap();
        let root = dir.path().display().to_string();
        let store = SymbolStore::build(&root, 2, &|_, _| {}, &|| false).unwrap();

        let h_spin = resolve_member_symbol(&store, cpp, "cpp", 8, 7, "spin");
        assert_eq!(h_spin.len(), 1);
        assert_eq!(h_spin[0].container.as_deref(), Some("Motor"));

        let ret_spin = resolve_member_symbol(&store, cpp, "cpp", 9, 17, "spin");
        assert_eq!(ret_spin.len(), 1);
        assert_eq!(ret_spin[0].container.as_deref(), Some("Motor"));

        let auto_rpm = resolve_member_symbol(&store, cpp, "cpp", 11, 7, "rpm");
        assert_eq!(auto_rpm.len(), 1);
        assert_eq!(auto_rpm[0].container.as_deref(), Some("Motor"));
    }

    #[test]
    fn empty_text_and_stacked_qualifiers_never_fail() {
        assert!(extract_var_types("", "cpp", 0).is_empty());
        assert_eq!(normalize_type_name("static const struct Foo *"), Some("Foo".to_owned()));
        assert_eq!(normalize_type_name("extern volatile const Bar&"), Some("Bar".to_owned()));
        assert_eq!(normalize_type_name("Result<Session, Error>"), Some("Session".to_owned()));
        assert_eq!(normalize_type_name("std::optional<Motor>"), Some("Motor".to_owned()));
    }

    #[test]
    fn resolves_template_argument_binding_and_using_namespace() {
        let dir = tempfile::tempdir().unwrap();
        let cpp = r#"namespace hw {
class Motor {
public:
    void spin() {}
};
}
template <typename T>
class MyBox {
public:
    T *get() { return 0; }
};
using namespace hw;
void run() {
    MyBox<Motor> b;
    b.get()->spin();
}
"#;
        fs::write(dir.path().join("tpl.cpp"), cpp).unwrap();
        let root = dir.path().display().to_string();
        let store = SymbolStore::build(&root, 2, &|_, _| {}, &|| false).unwrap();

        let hits = resolve_member_symbol(&store, cpp, "cpp", 14, 14, "spin");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].container.as_deref(), Some("Motor"));
    }

    #[test]
    fn resolves_parenthesized_deref_and_out_of_line_this() {
        let dir = tempfile::tempdir().unwrap();
        let cpp = r#"class Motor {
public:
    int rpm;
    void spin() {}
    void run();
};
void Motor::run() {
    this->spin();
}
void drive(Motor *p) {
    (*p).rpm;
}
"#;
        fs::write(dir.path().join("deref.cpp"), cpp).unwrap();
        let root = dir.path().display().to_string();
        let store = SymbolStore::build(&root, 2, &|_, _| {}, &|| false).unwrap();

        let this_spin = resolve_member_symbol(&store, cpp, "cpp", 7, 10, "spin");
        assert_eq!(this_spin.len(), 1);
        assert_eq!(this_spin[0].container.as_deref(), Some("Motor"));

        let deref_rpm = resolve_member_symbol(&store, cpp, "cpp", 10, 9, "rpm");
        assert_eq!(deref_rpm.len(), 1);
        assert_eq!(deref_rpm[0].container.as_deref(), Some("Motor"));
    }

    #[test]
    fn resolves_cpp_range_based_for_loop_element_type() {
        let dir = tempfile::tempdir().unwrap();
        let cpp = r#"class Motor {
public:
    void spin() {}
};
void drive_all(std::vector<Motor> motors) {
    for (const auto &m : motors) {
        m.spin();
    }
}
"#;
        fs::write(dir.path().join("range_for.cpp"), cpp).unwrap();
        let root = dir.path().display().to_string();
        let store = SymbolStore::build(&root, 2, &|_, _| {}, &|| false).unwrap();

        let bindings = extract_var_types(cpp, "cpp", 6);
        let hits = resolve_member_symbol(&store, cpp, "cpp", 6, 11, "spin");
        assert_eq!(hits.len(), 1, "bindings={bindings:?}");
        assert_eq!(hits[0].container.as_deref(), Some("Motor"));
    }

    #[test] 
    fn unmatched_closing_paren_and_utf8_never_panic() {
        // Regression for SIGABRT in member_access_at when a line begins with `).member`.
        assert_eq!(member_access_at(").foo()", 2), None);
        assert_eq!(member_access_at(")->foo()", 3), None);
        assert_eq!(member_access_at(")::foo()", 3), None);
        assert_eq!(member_access_at("    ).foo()", 6), None);
        assert_eq!(member_access_at(").await", 2), None);
        assert_eq!(member_access_at("]).bar", 3), None);
        assert_eq!(member_access_at("a(b)).c", 6), None);
        // Matched parenthesized deref still works.
        assert_eq!(
            member_access_at("(*p).rpm", 5),
            Some((vec!["p".to_owned()], "rpm".to_owned()))
        );
        // Non-ASCII character before `Class::method(` must not slice mid-codepoint.
        let _ = parse_return_type_from_line("/* — */ Motor::run()", "run");
    }
}
