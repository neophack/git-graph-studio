//! The CommonJS half of the pretend Node runtime: `require` resolved and evaluated the way
//! Node resolves it — relative and absolute specifiers against the requiring module, bare
//! names through `node_modules` walks, `package.json` `main` entries, `index` fallbacks,
//! the `.js` / `.json` extensions — with a module cache that answers cycles the
//! way Node does (a mid-execution require of the cycle sees the partial `exports`).
//!
//! Two deliberate confinements, both visible to the caller: bare-specifier walks stop at the
//! package root (a package's `node_modules` never escapes its install directory), and only
//! the builtins `builtins.rs` registers resolve as core modules — `require('vscode')`
//! answers with the frame-host stub, everything else unknown is Node's `MODULE_NOT_FOUND`
//! message.

use std::path::{Path, PathBuf};

use boa_engine::{
    Context, JsError, JsNativeError, JsObject, JsResult, JsValue, NativeFunction, Script, Source,
};

use crate::{key, text, with_state};
use boa_engine::JsArgs;

/// The deepest single-frame register file a module may compile to before its wrapper is
/// recompiled with every binding escaping (see `evaluate_module`): the VM stack limit is
/// 10 240 slots shared by every frame, and Boa 0.21.1 checks it only between calls — one
/// huge frame reads past it unchecked. Real module code's functions sit in the tens;
/// only a mega bundle wrapper ever approaches this.
const REGISTER_LOCALS_LIMIT: u32 = 4096;

/// The bytecode cache's wire-format version — part of every cache key, so a change to
/// the bytecode encoding OR to the opcode numbering (fixed-width u32 operands and the
/// `CallRegister` fusion, 2026-09-30) or scope-escape analysis (per-function register
/// cap, v5) never decodes an older blob as the new format: the old entries simply miss
/// and recompile once. Any change that re-lays an instruction or re-numbers an opcode
/// must bump this.
const BYTECODE_CACHE_FORMAT: &str = "v8-";

/// The extension→kind table `require` dispatches on, in Node's own order. A `.node` is a
/// native addon: it loads through its NAPI registration (`native.rs` + `napi_host.rs` —
/// this process is the N-API host), never by evaluation — the module that answers is the
/// exports object its registration builds.
#[derive(PartialEq, Eq, Clone, Copy, Debug)]
enum Kind {
    Js,
    Json,
    Node,
}

fn kind_of(path: &Path) -> Option<Kind> {
    match path.extension()?.to_str()? {
        "js" | "cjs" | "mjs" => Some(Kind::Js),
        "json" => Some(Kind::Json),
        "node" => Some(Kind::Node),
        _ => None,
    }
}

/// The entry `require(parent, specifier)` — the parent is the requiring module's directory,
/// bound into its own closure by the prelude's `__ggsMakeRequire`.
pub fn require(parent: &Path, specifier: &str, context: &mut Context) -> JsResult<JsValue> {
    if let Some(builtin) = super::builtins::builtin_module(specifier, context)? {
        return Ok(builtin);
    }
    let resolved = resolve(parent, specifier).map_err(not_found_error)?;
    if let Some(cached) = with_state(|state| state.module_cache.get(&resolved).cloned()) {
        return Ok(cached);
    }
    match kind_of(&resolved) {
        Some(Kind::Json) => {
            let text = std::fs::read_to_string(&resolved).map_err(fs_error(&resolved))?;
            let value: serde_json::Value =
                serde_json::from_str(&text).map_err(|e| parse_error(&resolved, e))?;
            JsValue::from_json(&value, context)
        }
        // An ES module answers its namespace (Node 22's `require(esm)`), evaluated to
        // settlement by the ESM half.
        Some(Kind::Js) if super::esm::is_esm(&resolved) => {
            let namespace = super::esm::require_esm(&resolved, context)?;
            with_state(|state| {
                state.module_cache.insert(resolved, namespace.clone());
            });
            Ok(namespace)
        }
        Some(Kind::Js) => {
            let source = std::fs::read_to_string(&resolved).map_err(fs_error(&resolved))?;
            if std::env::var("GGS_TRACE_BOOT").is_ok() {
                std::eprintln!(
                    "[boot] evaluate_module {} ({} bytes, head: {})",
                    resolved.display(),
                    source.len(),
                    source
                        .chars()
                        .take(60)
                        .collect::<String>()
                        .replace(char::is_whitespace, " ")
                );
            }
            evaluate_module(&resolved, &source, context)
        }
        Some(Kind::Node) => {
            let (_index, module) = super::native::load(&resolved, context).map_err(|message| {
                JsError::from_native(
                    JsNativeError::error()
                        .with_message(format!("{}: {message}", resolved.display())),
                )
            })?;
            with_state(|state| {
                state.module_cache.insert(resolved, module.clone().into());
            });
            Ok(module.into())
        }
        None => Err(not_found_error(not_found(specifier))),
    }
}

/// The conditions a `require` resolves `exports` under, in Node's own set.
pub(crate) const REQUIRE_CONDITIONS: &[&str] = &["node", "require", "default"];

/// The `require.resolve(specifier)` half: the resolution only, as a string.
pub fn resolve(parent: &Path, specifier: &str) -> Result<PathBuf, String> {
    resolve_with(parent, specifier, REQUIRE_CONDITIONS)
}

/// One resolver for both module systems, differing only in the `exports` / `imports`
/// conditions: relative and absolute specifiers against `parent`, `#` specifiers through
/// the enclosing package's `imports`, bare names through the `node_modules` walk — a
/// package with an `exports` map answers from the map alone (Node's encapsulation), one
/// without falls back to the `main` / `index` / extension guesses.
pub(crate) fn resolve_with(
    parent: &Path,
    specifier: &str,
    conditions: &[&str],
) -> Result<PathBuf, String> {
    let looks_relative = specifier.starts_with("./")
        || specifier.starts_with("../")
        || specifier == "."
        || specifier == ".."
        || specifier.starts_with('/')
        || specifier.starts_with('\\')
        || Path::new(specifier)
            .components()
            .next()
            .is_some_and(|first| {
                matches!(
                    first,
                    std::path::Component::Prefix(_) | std::path::Component::RootDir
                )
            });
    if looks_relative {
        let target = normalize(&parent.join(specifier));
        return resolve_path(&target).ok_or_else(|| not_found(specifier));
    }
    if specifier.starts_with('#') {
        return resolve_package_import(parent, specifier, conditions)
            .ok_or_else(|| not_found(specifier));
    }
    let (name, subpath) = split_package_specifier(specifier);
    let root = with_state(|state| state.package_root.clone());
    let mut dir = Some(parent.to_path_buf());
    while let Some(current) = dir {
        let modules = current.join("node_modules");
        if modules.is_dir() {
            let package = modules.join(name);
            if let Some(exports) = read_manifest(&package).and_then(|m| m.get("exports").cloned()) {
                // The map is the package's whole public surface: a subpath it does not
                // list is not found, however the files lie.
                return resolve_exports(&package, &exports, &subpath, conditions)
                    .ok_or_else(|| not_found(specifier));
            }
            if let Some(path) = resolve_path(&normalize(&modules.join(specifier))) {
                return Ok(path);
            }
        }
        if current == root {
            break;
        }
        dir = current.parent().map(Path::to_path_buf);
    }
    Err(not_found(specifier))
}

/// `@scope/name/sub/path` → (`@scope/name`, `./sub/path`); `name` → (`name`, `.`).
fn split_package_specifier(specifier: &str) -> (&str, String) {
    let needed = if specifier.starts_with('@') { 2 } else { 1 };
    let cut = specifier
        .match_indices('/')
        .nth(needed - 1)
        .map(|(at, _)| at)
        .unwrap_or(specifier.len());
    let (name, rest) = specifier.split_at(cut);
    let subpath = if rest.is_empty() {
        ".".to_owned()
    } else {
        format!(".{rest}")
    };
    (name, subpath)
}

fn read_manifest(package: &Path) -> Option<serde_json::Value> {
    let text = std::fs::read_to_string(package.join("package.json")).ok()?;
    serde_json::from_str(&text).ok()
}

/// A `package.json` `exports` map resolved for one subpath: the sugar forms (a string, an
/// array, a bare conditions object) mean the `.` entry; exact keys win, then the `*`
/// pattern with the longest prefix, then the legacy trailing-slash folders.
fn resolve_exports(
    package: &Path,
    exports: &serde_json::Value,
    subpath: &str,
    conditions: &[&str],
) -> Option<PathBuf> {
    let is_subpath_map = exports
        .as_object()
        .is_some_and(|map| map.keys().next().is_some_and(|k| k.starts_with('.')));
    if !is_subpath_map {
        return if subpath == "." {
            resolve_target(package, exports, None, conditions)
        } else {
            None
        };
    }
    let map = exports.as_object()?;
    if let Some(target) = map.get(subpath) {
        return resolve_target(package, target, None, conditions);
    }
    let mut best: Option<(usize, &serde_json::Value, String)> = None;
    for (pattern, target) in map {
        if let Some(star) = pattern.find('*') {
            let (prefix, suffix) = (&pattern[..star], &pattern[star + 1..]);
            if subpath.len() >= prefix.len() + suffix.len()
                && subpath.starts_with(prefix)
                && subpath.ends_with(suffix)
                && best.as_ref().is_none_or(|(len, _, _)| prefix.len() > *len)
            {
                let matched = subpath[prefix.len()..subpath.len() - suffix.len()].to_owned();
                best = Some((prefix.len(), target, matched));
            }
        } else if pattern.ends_with('/') && subpath.starts_with(pattern.as_str()) {
            if let serde_json::Value::String(folder) = target {
                let rest = &subpath[pattern.len()..];
                return resolve_path(&normalize(&package.join(folder).join(rest)));
            }
        }
    }
    let (_, target, matched) = best?;
    resolve_target(package, target, Some(&matched), conditions)
}

/// One `exports` / `imports` target: a path (with its `*` filled), the first resolvable
/// entry of an array, or the first matching condition of an object in its own key order.
fn resolve_target(
    package: &Path,
    target: &serde_json::Value,
    star: Option<&str>,
    conditions: &[&str],
) -> Option<PathBuf> {
    match target {
        serde_json::Value::String(path) => {
            let filled = match star {
                Some(star) => path.replace('*', star),
                None => path.clone(),
            };
            if !filled.starts_with("./") {
                // Package-relative targets only (a bare `imports` target is handled by
                // the caller; `exports` may never name another package).
                return None;
            }
            let full = normalize(&package.join(&filled));
            if full.is_file() {
                Some(full)
            } else {
                resolve_path(&full)
            }
        }
        serde_json::Value::Array(options) => options
            .iter()
            .find_map(|option| resolve_target(package, option, star, conditions)),
        serde_json::Value::Object(map) => map.iter().find_map(|(condition, nested)| {
            (condition == "default" || conditions.contains(&condition.as_str()))
                .then(|| resolve_target(package, nested, star, conditions))
                .flatten()
        }),
        _ => None,
    }
}

/// A `#name` specifier through the nearest enclosing package's `imports` map.
fn resolve_package_import(parent: &Path, specifier: &str, conditions: &[&str]) -> Option<PathBuf> {
    let mut dir = Some(parent);
    while let Some(current) = dir {
        if let Some(manifest) = read_manifest(current) {
            let imports = manifest.get("imports")?.as_object()?;
            let (target, matched) = match imports.get(specifier) {
                Some(target) => (target, None),
                None => imports.iter().find_map(|(pattern, target)| {
                    let star = pattern.find('*')?;
                    let (prefix, suffix) = (&pattern[..star], &pattern[star + 1..]);
                    (specifier.len() >= prefix.len() + suffix.len()
                        && specifier.starts_with(prefix)
                        && specifier.ends_with(suffix))
                    .then(|| {
                        let matched = &specifier[prefix.len()..specifier.len() - suffix.len()];
                        (target, Some(matched.to_owned()))
                    })
                })?,
            };
            // A bare target names a dependency: resolved from this package as an import.
            if let Some(bare) = target.as_str().filter(|t| !t.starts_with("./")) {
                let bare = match &matched {
                    Some(star) => bare.replace('*', star),
                    None => bare.to_owned(),
                };
                return resolve_with(current, &bare, conditions).ok();
            }
            return resolve_target(current, target, matched.as_deref(), conditions);
        }
        dir = current.parent();
    }
    None
}

fn not_found(specifier: &str) -> String {
    format!("Cannot find module '{specifier}'")
}

fn not_found_error(message: String) -> JsError {
    JsError::from_native(JsNativeError::error().with_message(message))
}

fn fs_error(path: &Path) -> impl Fn(std::io::Error) -> JsError + '_ {
    move |error| {
        JsError::from_native(
            JsNativeError::error().with_message(format!("{}: {error}", path.display())),
        )
    }
}

fn parse_error(path: &Path, error: serde_json::Error) -> JsError {
    JsError::from_native(
        JsNativeError::error().with_message(format!("{}: {error}", path.display())),
    )
}

/// One resolved path, exact or with an added extension, or as a directory (`package.json`
/// `main`, then `index`).
fn resolve_path(target: &Path) -> Option<PathBuf> {
    if target.is_file() {
        return if kind_of(target).is_some() {
            Some(target.to_path_buf())
        } else {
            None
        };
    }
    // The extension-append guesses never reach `.node`: a native addon's specifier
    // carries its extension (`require('./native/<platform>/git-graph.node')`).
    for extension in ["js", "json", "mjs", "cjs"] {
        // Appended, never substituted: `./chunk.min` gains `.js`, it does not become
        // `./chunk.js`.
        let mut with_extension = target.as_os_str().to_owned();
        with_extension.push(".");
        with_extension.push(extension);
        let with_extension = PathBuf::from(with_extension);
        if with_extension.is_file() {
            return Some(with_extension);
        }
    }
    if target.is_dir() {
        if let Ok(manifest) = std::fs::read_to_string(target.join("package.json")) {
            if let Ok(value) = serde_json::from_str::<serde_json::Value>(&manifest) {
                if let Some(main) = value.get("main").and_then(|m| m.as_str()) {
                    let entry = normalize(&target.join(main));
                    if entry.is_file() {
                        return Some(entry);
                    }
                    // `"main": "."` (legal Node, packages ship it) resolves back to this
                    // very directory — recursing verbatim would loop until the stack
                    // overflows and kills the whole ggs-node host. The frame-side
                    // resolver has skipped dot-mains for the same reason.
                    if entry != target {
                        if let Some(resolved) = resolve_path(&entry) {
                            return Some(resolved);
                        }
                    }
                }
            }
        }
        for name in ["index.js", "index.json"] {
            let index = target.join(name);
            if index.is_file() {
                return Some(index);
            }
        }
    }
    None
}

/// Collapse `.` and `..` segments lexically — resolution runs on paths the runtime was
/// handed, never on user text, so a plain lexical walk is the whole job.
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn string_arg(args: &[JsValue], at: usize, context: &mut Context) -> String {
    args.get_or_undefined(at)
        .to_string(context)
        .map(|s| s.to_std_string_escaped())
        .unwrap_or_default()
}

/// A cacheable top-level script (the prelude, the `vscode` shim): a declarations-free
/// source — IIFEs and `globalThis` assignments — whose parse and compile would otherwise
/// be paid on every backend start. The same blob scheme as `evaluate_module`'s wrapper:
/// the compiled tree cached by the source's SHA-256 (namespaced by `tag`), register
/// locals first under the same two guards, `Script::from_compiled` skipping the parse on
/// a hit. A source WITH top-level declarations must not take this path — global
/// declaration instantiation lives inside the compile this skips.
pub(crate) fn evaluate_cached_script(
    tag: &str,
    source: &str,
    context: &mut Context,
) -> JsResult<JsValue> {
    let cache_key = format!(
        "{BYTECODE_CACHE_FORMAT}{tag}{}",
        ggs_codec::hash::sha256(source.as_bytes())
    );
    let cached_block = read_bytecode_cache(&cache_key).and_then(|blob| {
        let blob: boa_engine::vm::bytecode_cache::CacheBlob = bincode::deserialize(&blob).ok()?;
        boa_engine::vm::bytecode_cache::from_mirror(blob, source, context.realm().scope())
    });
    if let Some(cached) = cached_block {
        let script = Script::from_compiled(
            boa_engine::gc::Gc::new(*cached),
            None,
            context.realm().clone(),
        );
        return script.evaluate(context);
    }
    Script::reset_uninitialized_local_trip();
    let mut script = Script::parse(Source::from_bytes(source.as_bytes()), None, context)?;
    if script.max_register_count(context) > REGISTER_LOCALS_LIMIT
        || Script::tripped_uninitialized_local()
    {
        script = Script::parse_all_bindings_escaping(
            Source::from_bytes(source.as_bytes()),
            None,
            context,
        )?;
    }
    if let Ok(compiled) = script.codeblock(context) {
        if let Some(cache_path) = bytecode_cache_path(&cache_key) {
            let blob = bincode::serialize(&boa_engine::vm::bytecode_cache::to_mirror(&compiled));
            if let Ok(blob) = blob {
                let tmp = cache_path.with_extension("tmp");
                if std::fs::write(&tmp, &blob).is_ok() {
                    let _ = std::fs::rename(&tmp, &cache_path);
                }
            }
        }
    }
    script.evaluate(context)
}

/// Pre-compile or deserialize a module's bytecode cache into memory ahead of `initialize`
/// (`ggs-node --preload`). For CJS bundles this evaluates only the outer wrapper function
/// expression `(function(exports, require, ...) { ... })` without invoking the module body;
/// for ESM bundles it loads the cached `Module` record into `state.esm_cache`.
pub(crate) fn preload_module(path: &Path, context: &mut Context) {
    if kind_of(path) != Some(Kind::Js) {
        return;
    }
    if super::esm::is_esm(path) {
        super::esm::preload_esm(path, context);
        return;
    }
    let Ok(raw_source) = std::fs::read_to_string(path) else {
        return;
    };
    let source = accelerate_known_polyfills(&raw_source);
    let wrapper =
        format!("(function (exports, require, module, __filename, __dirname) {{\n{source}\n}})");
    let cache_key = format!(
        "{BYTECODE_CACHE_FORMAT}{}",
        ggs_codec::hash::sha256(source.as_bytes())
    );
    let cached_block = read_bytecode_cache(&cache_key).and_then(|blob| {
        let blob: boa_engine::vm::bytecode_cache::CacheBlob = bincode::deserialize(&blob).ok()?;
        boa_engine::vm::bytecode_cache::from_mirror(blob, &wrapper, context.realm().scope())
    });
    let function = if let Some(cached) = cached_block {
        let script = Script::from_compiled(
            boa_engine::gc::Gc::new(*cached),
            Some(path.to_path_buf()),
            context.realm().clone(),
        );
        script.evaluate(context).ok().and_then(|v| v.as_object())
    } else {
        Script::reset_uninitialized_local_trip();
        let compiled = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let src = Source::from_bytes(wrapper.as_bytes()).with_path(path);
            let mut script = Script::parse(src, None, context)?;
            if script.max_register_count(context) > REGISTER_LOCALS_LIMIT
                || Script::tripped_uninitialized_local()
            {
                script = Script::parse_all_bindings_escaping(
                    Source::from_bytes(wrapper.as_bytes()).with_path(path),
                    None,
                    context,
                )?;
            }
            if let Ok(codeblock) = script.codeblock(context) {
                if let Some(cache_path) = bytecode_cache_path(&cache_key) {
                    if let Ok(blob) =
                        bincode::serialize(&boa_engine::vm::bytecode_cache::to_mirror(&codeblock))
                    {
                        static TMP_SEQ: std::sync::atomic::AtomicU64 =
                            std::sync::atomic::AtomicU64::new(0);
                        let seq = TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let tmp = cache_path
                            .with_extension(format!("{}.{seq}.tmp", std::process::id()));
                        if std::fs::write(&tmp, &blob).is_ok() {
                            let _ = std::fs::rename(&tmp, &cache_path);
                        }
                    }
                }
            }
            script.evaluate(context)
        }));
        match compiled {
            Ok(Ok(val)) => val.as_object(),
            _ => None,
        }
    };
    if let Some(func) = function {
        with_state(|state| {
            state.precompiled_cjs.insert(path.to_path_buf(), func);
        });
    }
}

/// Evaluate one CommonJS module: the Node `(function(exports, require, module, __filename,
/// __dirname) { … })` wrapper, a per-module `require` whose parent directory is this
/// module's, and the cache-before-evaluate insert that makes a require cycle answer with
/// the partial `exports`.
/// Transparently accelerate well-known pure-JS polyfill bottlenecks (such as
/// `@bufbuild/protobuf`'s pure-JS `protoBase64.dec` and `FileDescriptorProto` binary
/// schema decoder) by routing them to `ggs-node`'s Rust natives with automatic JS
/// fallback. Runs before bytecode compilation so accelerated code is cached.
pub(crate) fn accelerate_known_polyfills(source: &str) -> std::borrow::Cow<'_, str> {
    let has_proto_desc = source.contains("FileDescriptorProtoSchema");
    let has_proto_b64 = source.contains("invalid base64 string")
        && source.contains("ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/");
    let has_noble_sha256 = (source.contains("1116352408") || source.contains("0x428a2f98"))
        && source.contains(".getUint32(")
        && source.contains("this.set(");
    if !has_proto_desc && !has_proto_b64 && !has_noble_sha256 {
        return std::borrow::Cow::Borrowed(source);
    }
    let mut out = source.to_owned();
    let mut changed = false;

    // 1. Accelerate `@bufbuild/protobuf` `fileDesc(a, b)`:
    //    `function <fn>(<a>,<b>){<a>=<fromBin>(<ns>.FileDescriptorProtoSchema,<b64>(<a>));`
    if has_proto_desc {
        let needle = ".FileDescriptorProtoSchema,";
        let mut search_from = 0;
        while let Some(rel) = out[search_from..].find(needle) {
            let idx = search_from + rel;
            let before = &out[..idx];
            if let Some(open_paren) = before.rfind('(') {
                let ns_part = &before[open_paren + 1..];
                if !ns_part.is_empty()
                    && ns_part
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'$')
                {
                    let call_before = &before[..open_paren];
                    let fn_start = call_before
                        .rfind(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '$'))
                        .map_or(0, |i| i + 1);
                    let from_bin_fn = &call_before[fn_start..];
                    let after = &out[idx + needle.len()..];
                    if let Some(b64_open) = after.find('(') {
                        let b64_fn = &after[..b64_open];
                        if !from_bin_fn.is_empty()
                            && !b64_fn.is_empty()
                            && b64_fn
                                .bytes()
                                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'$')
                        {
                            let arg_rest = &after[b64_open + 1..];
                            if let Some(arg_end) = arg_rest.find("))") {
                                let arg_expr = &arg_rest[..arg_end];
                                if !arg_expr.is_empty()
                                    && arg_expr.len() <= 32
                                    && !arg_expr.contains('(')
                                    && !arg_expr.contains(')')
                                    && !arg_expr.contains(';')
                                {
                                    let full_start = fn_start;
                                    let full_end = idx + needle.len() + b64_open + 1 + arg_end + 2;
                                    let orig_call = out[full_start..full_end].to_owned();
                                    let replacement = format!(
                                        "(__ggsDecodeFileDescriptorProto({arg_expr})||{orig_call})"
                                    );
                                    out.replace_range(full_start..full_end, &replacement);
                                    search_from = full_start + replacement.len();
                                    changed = true;
                                    continue;
                                }
                            }
                        }
                    }
                }
            }
            search_from = idx + needle.len();
        }
    }

    // 2. Accelerate `@bufbuild/protobuf` `protoBase64.dec` pure-JS loop:
    //    `function <fn>(<a>){...throw Error("invalid base64 string")...return <c>.subarray(0,<d>)}`
    if has_proto_b64 {
        if let Some(err_pos) = out.find("throw Error(\"invalid base64 string\")") {
            let window_start = err_pos.saturating_sub(900);
            if let Some(fn_rel) = out[window_start..err_pos].rfind("function ") {
                let fn_pos = window_start + fn_rel;
                let sig_slice = &out[fn_pos..err_pos];
                if let Some(brace_rel) = sig_slice.find('{') {
                    let sig = &sig_slice[..brace_rel];
                    if let (Some(p1), Some(p2)) = (sig.find('('), sig.find(')')) {
                        let arg = sig[p1 + 1..p2].trim();
                        if !arg.is_empty()
                            && arg
                                .bytes()
                                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'$')
                        {
                            let body_start = fn_pos + brace_rel;
                            let mut depth = 0usize;
                            let mut body_end = None;
                            for (off, ch) in out[body_start..].char_indices().take(1500) {
                                match ch {
                                    '{' => depth += 1,
                                    '}' => {
                                        depth -= 1;
                                        if depth == 0 {
                                            body_end = Some(body_start + off);
                                            break;
                                        }
                                    }
                                    _ => {}
                                }
                            }
                            if let Some(end) = body_end {
                                if out[body_start..=end].contains(".subarray(0,") {
                                    let replacement = format!("{{return __ggsProtoBase64Dec({arg})}}");
                                    out.replace_range(body_start..=end, &replacement);
                                    changed = true;
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // 3. Accelerate `@noble/hashes` `SHA2_32B` (`SHA-256` / `SHA-224`):
    //    Replaces the 64-round JS compression method `process(view, offset) { ... }`
    //    with `__ggsSha256Compress` and adds a fast `update(d)` override on `extends`
    //    subclasses so multi-kilobyte inputs cross into Rust in a single native call.
    if has_noble_sha256 {
        let is_ident_byte =
            |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'$';
        let mut search_from = 0usize;
        while let Some(rel) = out[search_from..].find("process(") {
            let pos = search_from + rel;
            let prev_ok = pos == 0 || {
                let prev = out.as_bytes()[pos - 1];
                !is_ident_byte(prev) && prev != b'.'
            };
            if !prev_ok {
                search_from = pos + "process(".len();
                continue;
            }
            let after_open = pos + "process(".len();
            let Some(close_rel) = out[after_open..].find(')') else {
                break;
            };
            if close_rel > 64 {
                search_from = after_open;
                continue;
            }
            let params_str = &out[after_open..after_open + close_rel];
            let mut params = params_str.split(',').map(str::trim);
            let (Some(p_view), Some(p_off), None) = (params.next(), params.next(), params.next())
            else {
                search_from = after_open;
                continue;
            };
            let valid_param = |p: &str| !p.is_empty() && p.bytes().all(is_ident_byte);
            if !valid_param(p_view) || !valid_param(p_off) {
                search_from = after_open;
                continue;
            }
            let after_paren = after_open + close_rel + 1;
            let ws_len = out[after_paren..]
                .bytes()
                .take_while(u8::is_ascii_whitespace)
                .count();
            let body_start = after_paren + ws_len;
            if out.as_bytes().get(body_start) != Some(&b'{') {
                search_from = after_paren;
                continue;
            }
            let mut depth = 0usize;
            let mut body_end = None;
            for (off, ch) in out[body_start..].char_indices().take(4096) {
                match ch {
                    '{' => depth += 1,
                    '}' => {
                        depth -= 1;
                        if depth == 0 {
                            body_end = Some(body_start + off);
                            break;
                        }
                    }
                    _ => {}
                }
            }
            let Some(end) = body_end else {
                search_from = body_start + 1;
                continue;
            };
            let body = &out[body_start..=end];
            let is_sha256_process = body.contains(".getUint32(")
                && (body.contains(">>> 3") || body.contains(">>>3"))
                && (body.contains(">>> 10") || body.contains(">>>10"))
                && body.contains("this.A")
                && body.contains("this.H")
                && body.contains("this.set(");
            if !is_sha256_process {
                search_from = end + 1;
                continue;
            }
            let lookback_start = pos.saturating_sub(2500);
            let lookback = &out[lookback_start..pos];
            let has_extends = lookback.rfind("class ").is_some_and(|class_rel| {
                let header = &lookback[class_rel..];
                header
                    .find('{')
                    .is_some_and(|brace_rel| header[..brace_rel].contains("extends "))
            });
            let mut replacement = format!(
                "process({p_view},{p_off}){{__ggsSha256Compress(this,{p_view},{p_off},64)}}"
            );
            if has_extends {
                replacement.push_str(
                    " update(d){if(this.destroyed||this.finished||!(d instanceof Uint8Array)||d.length<128)return super.update(d);const l=d.length;let p=0;if(this.pos>0){const t=64-this.pos;this.buffer.set(d.subarray(0,t),this.pos);__ggsSha256Compress(this,this.buffer,0,64);this.pos=0;p=t;}const b=(l-p)-((l-p)&63);if(b>0){__ggsSha256Compress(this,d,p,b);p+=b;}if(p<l){this.buffer.set(d.subarray(p),0);this.pos=l-p;}this.length+=l;return this;}",
                );
            }
            out.replace_range(pos..=end, &replacement);
            search_from = pos + replacement.len();
            changed = true;
        }
    }

    if changed {
        std::borrow::Cow::Owned(out)
    } else {
        std::borrow::Cow::Borrowed(source)
    }
}

fn evaluate_module(path: &Path, raw_source: &str, context: &mut Context) -> JsResult<JsValue> {
    let source = accelerate_known_polyfills(raw_source);
    let source: &str = &source;
    let dir = path.parent().map(Path::to_path_buf).unwrap_or_default();
    let phase_trace = std::env::var("GGS_TRACE_BOOT").is_ok();
    if let Some(function) = with_state(|state| state.precompiled_cjs.remove(path)) {
        if phase_trace {
            eprintln!("[perf] {} preloaded CJS wrapper hit", path.display());
        }
        let exports = JsObject::with_object_proto(context.intrinsics());
        let module = JsObject::with_object_proto(context.intrinsics());
        module.set(key("exports"), exports.clone(), false, context)?;
        let require_function = make_require_function(&dir, context)?;
        with_state(|state| {
            state
                .module_cache
                .insert(path.to_path_buf(), exports.clone().into());
        });
        let exec_started = std::time::Instant::now();
        let result = function.call(
            &JsValue::undefined(),
            &[
                exports.clone().into(),
                require_function.into(),
                module.clone().into(),
                text(path.display().to_string()),
                text(dir.display().to_string()),
            ],
            context,
        );
        if result.is_err() {
            with_state(|state| {
                state.module_cache.remove(&path.to_path_buf());
            });
            result?;
        }
        if phase_trace {
            eprintln!(
                "[perf] {} executed in {} ms",
                path.display(),
                exec_started.elapsed().as_millis()
            );
        }
        let final_exports = module.get(key("exports"), context)?;
        with_state(|state| {
            state
                .module_cache
                .insert(path.to_path_buf(), final_exports.clone());
        });
        return Ok(final_exports);
    }
    // The wrapper compiles as a script — Node's own shape, a standalone function over its
    // five parameters in the global scope — parsed straight from the UTF-8 source and
    // tagged with the module's path (its stack frames name the file). The vendored Boa's
    // `Script::evaluate` runs on the realm's global environment whatever frame is live
    // (GGS-patch; upstream used the caller's chain, which is why the loader once went
    // through the prelude's indirect eval): a nested `require` from inside a running
    // module compiles exactly as a top-level one, pinned in `tests/vscode_shim_boa.rs`.
    // The indirect-eval route it replaces paid for a multi-megabyte JS string, a
    // concatenation and a UTF-16 re-read of every bundle before its parse began.
    let compile_started = std::time::Instant::now();
    let wrapper =
        format!("(function (exports, require, module, __filename, __dirname) {{\n{source}\n}})");
    // The module bytecode cache (see `boa_engine::vm::bytecode_cache`): a bundle's source
    // never changes under its installed path, so its compiled tree — parse and bytecode
    // generation are a third of a cold activation — is read back instead of rebuilt. The
    // key is the source's SHA-256 under a wire-format version; any decode failure falls
    // back to the normal compile below, and a hit answers through the exact same
    // `Script::evaluate` path. The version prefix moves with the bytecode encoding: the
    // operands went fixed-width u32 (2026-09-30), which re-lays every instruction.
    let cache_key = format!(
        "{BYTECODE_CACHE_FORMAT}{}",
        ggs_codec::hash::sha256(source.as_bytes())
    );
    let cached_block = read_bytecode_cache(&cache_key).and_then(|blob| {
        let blob: boa_engine::vm::bytecode_cache::CacheBlob = bincode::deserialize(&blob).ok()?;
        boa_engine::vm::bytecode_cache::from_mirror(blob, &wrapper, context.realm().scope())
    });
    if let Some(cached) = cached_block {
        let script = Script::from_compiled(
            boa_engine::gc::Gc::new(*cached),
            Some(path.to_path_buf()),
            context.realm().clone(),
        );
        let function = script
            .evaluate(context)?
            .as_object()
            .ok_or_else(|| internal("the module wrapper evaluated to no function"))?;
        if phase_trace {
            eprintln!(
                "[perf] {} bytecode cache hit ({} ms total, {} bytes source)",
                path.display(),
                compile_started.elapsed().as_millis(),
                source.len()
            );
        }
        let exports = JsObject::with_object_proto(context.intrinsics());
        let module = JsObject::with_object_proto(context.intrinsics());
        module.set(key("exports"), exports.clone(), false, context)?;
        let require_function = make_require_function(&dir, context)?;
        with_state(|state| {
            state
                .module_cache
                .insert(path.to_path_buf(), exports.clone().into());
        });
        let exec_started = std::time::Instant::now();
        let result = function.call(
            &JsValue::undefined(),
            &[
                exports.clone().into(),
                require_function.into(),
                module.clone().into(),
                text(path.display().to_string()),
                text(dir.display().to_string()),
            ],
            context,
        );
        if result.is_err() {
            // Node's loader removes a module that threw mid-evaluation — the
            // cached-compile branch owes the same removal the plain branch does.
            with_state(|state| {
                state.module_cache.remove(&path.to_path_buf());
            });
            result?;
        }
        if phase_trace {
            eprintln!(
                "[perf] {} executed in {} ms",
                path.display(),
                exec_started.elapsed().as_millis()
            );
        }
        let final_exports = module.get(key("exports"), context)?;
        with_state(|state| {
            state
                .module_cache
                .insert(path.to_path_buf(), final_exports.clone());
        });
        return Ok(final_exports);
    }
    // Register locals first, all-escaping as the guarded fallback: the real escape
    // analysis turns every uncaptured local into a register `Move` (an environment store
    // and, in every `for (let …)` loop, a per-iteration environment otherwise — a visible
    // slice of claude-code's activation execution is exactly that). Boa 0.21.1's register
    // path has two known walls, both checked right here at compile time: a binding used
    // before its declaration point would bake a static TDZ throw into the site (wrong for
    // every use that runs after initialization — real bundles carry those), and a register
    // file the VM stack cannot hold reads past the limit's checking point. Either trip
    // recompiles the module with every binding escaping — the mode ggs-node always used.
    // The discarded compile is cold-load-only; the bytecode cache stores what survived.
    Script::reset_uninitialized_local_trip();
    // GGS-patch: a compiler PANIC (Boa's scope analysis has edges — a var collected from
    // a nested scope its binding table never saw) must degrade to the all-escaping
    // recompile like the guarded walls below, not unwind through the job and kill the
    // ggs-node runtime. Kimi Code's dist chunk tripped exactly this ("binding must
    // exist" in the bytecompiler) and took the whole backend down with it.
    let compile_and_run = |escaping: bool, context: &mut Context| -> JsResult<JsValue> {
        let source = Source::from_bytes(wrapper.as_bytes()).with_path(path);
        let mut script = if escaping {
            Script::parse_all_bindings_escaping(source, None, context)?
        } else {
            Script::parse(source, None, context)?
        };
        // The register-locals walls (see the comment above): a tripped static TDZ throw
        // or an over-limit register file recompiles all-escaping. (This check lived in
        // the pre-evaluate flow before the panic fallback existed — dropping it made a
        // fresh sandbox compile of git-graph-rs run with broken static throws.)
        if !escaping
            && (script.max_register_count(context) > REGISTER_LOCALS_LIMIT
                || Script::tripped_uninitialized_local())
        {
            script = Script::parse_all_bindings_escaping(
                Source::from_bytes(wrapper.as_bytes()).with_path(path),
                None,
                context,
            )?;
        }
        // The bytecode cache write — restored 2026-10-28: the 444494b restructure folded
        // the compile into this closure for the panic fallback and dropped the write the
        // straight-line flow used to make, while the read path above stayed — every
        // bundle has re-parsed and re-compiled on every backend start since. The stored
        // tree is the one the walls above settled on (a wall-tripped source caches its
        // all-escaping tree — what the read path must load), the write best-effort:
        // tmp + rename, a full disk or a read-only home degrades to compiling again next
        // start. A panic before this point writes nothing, and the fallback recompile
        // below stores its own tree — never the poisoned one.
        if let Ok(compiled) = script.codeblock(context) {
            if let Some(cache_path) = bytecode_cache_path(&cache_key) {
                let mirror_started = std::time::Instant::now();
                let blob = bincode::serialize(&boa_engine::vm::bytecode_cache::to_mirror(&compiled));
                if phase_trace {
                    eprintln!(
                        "[perf] {} cache write: mirror+serialize {} ms",
                        path.display(),
                        mirror_started.elapsed().as_millis()
                    );
                }
                if let Ok(blob) = blob {
                    static TMP_SEQ: std::sync::atomic::AtomicU64 =
                        std::sync::atomic::AtomicU64::new(0);
                    let seq = TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let tmp =
                        cache_path.with_extension(format!("{}.{seq}.tmp", std::process::id()));
                    if std::fs::write(&tmp, &blob).is_ok() {
                        let _ = std::fs::rename(&tmp, &cache_path);
                    }
                }
            }
        }
        script.evaluate(context)
    };
    let result = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        compile_and_run(false, context)
    })) {
        Ok(result) => result,
        Err(_) => {
            with_state(|state| {
                state.log(
                    "warn",
                    &format!(
                        "{}: the register-local compile panicked; recompiling all-escaping",
                        path.display()
                    ),
                );
            });
            Script::reset_uninitialized_local_trip();
            compile_and_run(true, context)
        }
    };
    let function = result?
        .as_object()
        .ok_or_else(|| internal("the module wrapper evaluated to no function"))?;
    // Compile now (evaluate would anyway) and store the tree: the write is best-effort —
    // a full disk or a read-only home degrades to compiling again next start.
    // The bytecode cache write folded into the closure above is lost on a panic retry —
    // acceptable: the retry is rare, and the next clean start re-caches.
    let exports = JsObject::with_object_proto(context.intrinsics());
    let module = JsObject::with_object_proto(context.intrinsics());
    module.set(key("exports"), exports.clone(), false, context)?;
    let require_function = make_require_function(&dir, context)?;
    with_state(|state| {
        state
            .module_cache
            .insert(path.to_path_buf(), exports.clone().into());
    });
    let exec_started = std::time::Instant::now();
    let result = function.call(
        &JsValue::undefined(),
        &[
            exports.clone().into(),
            require_function.into(),
            module.clone().into(),
            text(path.display().to_string()),
            text(dir.display().to_string()),
        ],
        context,
    );
    if result.is_err() {
        // Node's loader removes a module that threw mid-evaluation from the require
        // cache; leaving the pre-evaluation `exports` in would answer every later
        // require with the partial object instead of re-evaluating (the standard
        // `try { require('dep') } catch {}` availability probe would freeze a failure
        // in place forever).
        with_state(|state| {
            state.module_cache.remove(&path.to_path_buf());
        });
        result?;
    }
    if phase_trace {
        eprintln!(
            "[perf] {} executed in {} ms",
            path.display(),
            exec_started.elapsed().as_millis()
        );
    }
    // The module may have replaced `module.exports` wholesale — that is what the cache and
    // the caller take.
    let final_exports = module.get(key("exports"), context)?;
    with_state(|state| {
        state
            .module_cache
            .insert(path.to_path_buf(), final_exports.clone());
    });
    Ok(final_exports)
}

/// The bytecode cache file for a module source hash — `None` when caching is off
/// (`GGS_BYTECODE_CACHE=off`) or the home directory cannot be located.
fn bytecode_cache_path(cache_key: &str) -> Option<std::path::PathBuf> {
    if std::env::var("GGS_BYTECODE_CACHE").as_deref() == Ok("off") {
        return None;
    }
    let root = std::env::var_os("GGS_BYTECODE_CACHE")
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::var_os("USERPROFILE")
                .or_else(|| std::env::var_os("HOME"))
                .map(|home| {
                    std::path::PathBuf::from(home)
                        .join(".ggs")
                        .join("cache")
                        .join("bytecode")
                })
        })?;
    let _ = std::fs::create_dir_all(&root);
    Some(root.join(format!("{cache_key}.gcbc")))
}

/// The cached compiled tree for a module source, if any.
fn read_bytecode_cache(cache_key: &str) -> Option<Vec<u8>> {
    let path = bytecode_cache_path(cache_key)?;
    std::fs::read(path).ok()
}

/// One module's own `require`, bound to this module's directory through the prelude's
/// closure (so a function the module exports and calls later still requires from home),
/// with `resolve` and `cache` attached the way Node's carries them.
fn make_require_function(parent: &Path, context: &mut Context) -> JsResult<JsObject> {
    let maker = context
        .global_object()
        .get(key("__ggsMakeRequire"), context)?;
    let maker = maker
        .as_callable()
        .ok_or_else(|| internal("the prelude's require maker is missing"))?;
    let parent_value = text(parent.display().to_string());
    let function = maker.call(&JsValue::undefined(), &[parent_value], context)?;
    function
        .as_object()
        .ok_or_else(|| internal("the prelude's require maker did not answer a function"))
}

fn internal(message: &str) -> JsError {
    JsError::from_native(JsNativeError::error().with_message(message.to_owned()))
}

/// The two natives the prelude's `__ggsMakeRequire` binds its closures over: the module
/// half of `require`/`require.resolve`, with the parent directory as their first argument.
pub(crate) fn register_natives(context: &mut Context) -> JsResult<()> {
    context.register_global_callable(
        "__ggsRequire".into(),
        2,
        NativeFunction::from_fn_ptr(require_native),
    )?;
    context.register_global_callable(
        "__ggsResolve".into(),
        2,
        NativeFunction::from_fn_ptr(resolve_native),
    )?;
    Ok(())
}

fn require_native(_this: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    let parent = PathBuf::from(string_arg(args, 0, context));
    let specifier = string_arg(args, 1, context);
    require(&parent, &specifier, context)
}

fn resolve_native(_this: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    let parent = PathBuf::from(string_arg(args, 0, context));
    let specifier = string_arg(args, 1, context);
    let resolved = resolve(&parent, &specifier).map_err(not_found_error)?;
    Ok(text(resolved.display().to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `evaluate_cached_script` (2026-09-28): a declarations-free script must evaluate
    /// identically from the bytecode cache — the second load runs in a fresh `Context`
    /// from the stored blob, exactly as a second process start does — and the blob lands
    /// under the cache root the test points at.
    #[test]
    fn resolve_path_survives_a_dot_main() {
        // `"main": "."` is legal Node (the package resolves to its own directory) — the
        // old resolver recursed verbatim until the stack overflow killed the ggs-node
        // host. It resolves to the directory's index file instead.
        let dir = tempfile::tempdir().unwrap();
        let package = dir.path().join("dep");
        std::fs::create_dir_all(&package).unwrap();
        std::fs::write(
            package.join("package.json"),
            r#"{ "name": "dep", "main": "." }"#,
        )
        .unwrap();
        std::fs::write(package.join("index.js"), "module.exports = 42;").unwrap();

        let resolved = resolve_path(&package).expect("the dot-main resolves to the index");
        assert_eq!(resolved, package.join("index.js"));
        // And a directory with neither main nor index answers None, not a hang.
        let empty = dir.path().join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        assert_eq!(resolve_path(&empty), None);
    }

    #[test]
    fn cached_scripts_evaluate_identically_on_the_second_load() {
        use boa_engine::js_string;
        let root = std::env::temp_dir().join(format!("ggs-cache-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("the cache root");
        std::env::set_var("GGS_BYTECODE_CACHE", &root);

        // A loop and a closure: the register-local path's shapes, not just a literal.
        let source = "(function(){ let n = 0; for (let i = 0; i < 4; i++) n += i * 3; globalThis.__probe = n; })()";
        let probe = |context: &mut Context| {
            context
                .global_object()
                .get(js_string!("__probe"), context)
                .expect("the probe global")
                .to_number(context)
                .expect("a number") as i64
        };

        let mut first = Context::default();
        evaluate_cached_script("probe", source, &mut first).expect("the first load compiles");
        assert_eq!(
            probe(&mut first),
            18,
            "the first (compiled) load sets the probe"
        );

        let mut blobs = std::fs::read_dir(&root)
            .expect("the cache root lists")
            .filter_map(Result::ok)
            .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "gcbc"));
        assert!(blobs.next().is_some(), "the compiled blob was written");

        let mut second = Context::default();
        evaluate_cached_script("probe", source, &mut second)
            .expect("the second load reads the cache");
        assert_eq!(
            probe(&mut second),
            18,
            "the cached load sets the same probe"
        );

        std::env::remove_var("GGS_BYTECODE_CACHE");
        let _ = std::fs::remove_dir_all(&root);
    }
}
