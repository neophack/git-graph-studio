//! The runtime's Node builtins, implemented natively: `fs` over `std::fs` (the runtime is a
//! real process, so file access is real — no bridge, and no confinement beyond what any
//! process the app spawns has), `path`, `os`, the `process` facts, `child_process` over
//! `std::process`, and the timer/log/dispatch natives the JS prelude layers its surfaces
//! over. Everything the prelude shapes better in JS (Buffer, EventEmitter, util, the
//! `vscode` stub) lives in `prelude.js` instead.
//!
//! One rule binds the whole module: **stdout is the `ggs-ext/1` protocol.** A builtin that
//! writes (`console.*`, `process.stdout`) goes to the log emitter, never to fd 1.
//! The per-domain implementations sit beside this file: [`child`], [`fs`], [`path`],
//! [`os`], [`core`] (the prelude's natives), [`support`] (shared helpers).

mod accel;
mod child;
mod cookie_jar;
mod core;
mod events;
mod fs;
mod h2_net;
mod net;
mod os;
mod path;
mod protobuf;
mod support;
mod tls_net;
mod url;
mod worker_threads;
mod zlib_io;

use std::path::{Path, PathBuf};

use boa_engine::{Context, JsObject, JsResult, JsValue, NativeFunction};

use crate::{key, with_state};
use support::error;

/* ---------- the registry: what `require` answers for a core name ---------- */

/// One core module by name. Built once and cached under a pseudo path, so every `require`
/// of a builtin returns the same object a second time.
pub fn builtin_module(name: &str, context: &mut Context) -> JsResult<Option<JsValue>> {
    const NAMES: &[&str] = &[
        "fs",
        "fs/promises",
        "path",
        "os",
        "events",
        "util",
        "buffer",
        "process",
        "child_process",
        "timers",
        "crypto",
        "url",
        "http",
        "https",
        "vscode",
        "console",
    ];
    let normalized = name.strip_prefix("node:").unwrap_or(name);
    if !NAMES.contains(&normalized) {
        // The smaller core modules are assembled in the prelude (`module`, `assert`,
        // `stream`, …) and registered by name in its `__ggsBuiltins` table.
        return prelude_builtin(normalized, context);
    }
    let cache_key = format!("ggs-builtin:{normalized}");
    if let Some(cached) = with_state(|state| state.module_cache.get(Path::new(&cache_key)).cloned())
    {
        return Ok(Some(cached));
    }
    let value = match normalized {
        // The prelude's shaped module (sync, callback and promise forms, Stats objects,
        // error codes) — never the raw natives table it is built over.
        "fs" => global_object(context, "fs")?,
        "fs/promises" => global_object(context, "fs")?
            .as_object()
            .ok_or_else(|| error("the fs module is not an object"))?
            .get(key("promises"), context)?,
        "path" => path::path_module(context)?.into(),
        "os" => os::os_module(context)?.into(),
        "events" => global_object(context, "EventEmitter")?,
        "util" => global_object(context, "util")?,
        "buffer" => buffer_module(context)?,
        "process" => global_object(context, "process")?,
        "child_process" => global_object(context, "child_process")?,
        "timers" => timers_module(context)?,
        "crypto" => global_object(context, "crypto")?,
        "url" => global_object(context, "url")?,
        "http" => global_object(context, "http")?,
        "https" => global_object(context, "https")?,
        "vscode" => global_object(context, "vscode")?,
        "console" => global_object(context, "console")?,
        _ => return Ok(None),
    };
    with_state(|state| {
        state
            .module_cache
            .insert(PathBuf::from(cache_key), value.clone());
    });
    Ok(Some(value))
}

/// A core module the prelude registered in `__ggsBuiltins` — relative paths and package
/// names never match (the table holds core names only), so this answers `None` for them.
fn prelude_builtin(name: &str, context: &mut Context) -> JsResult<Option<JsValue>> {
    if name.starts_with('.') || name.starts_with('/') || name.contains(':') {
        return Ok(None);
    }
    let table = global_object(context, "__ggsBuiltins")?;
    let Some(table) = table.as_object() else {
        return Ok(None);
    };
    if !table.has_own_property(key(name), context)? {
        return Ok(None);
    }
    Ok(Some(table.get(key(name), context)?))
}

fn global_object(context: &mut Context, name: &str) -> JsResult<JsValue> {
    context.global_object().get(key(name), context)
}

/* ---------- the native registration, one call at bootstrap ---------- */

/// Register every `__ggs*` native the prelude and the loader bind over.
pub fn register_natives(context: &mut Context) -> JsResult<()> {
    let natives: &[(&str, usize, NativeFunction)] = &[
        (
            "__ggsEmitLog",
            2,
            NativeFunction::from_fn_ptr(core::emit_log),
        ),
        (
            "__ggsUtf8Encode",
            1,
            NativeFunction::from_fn_ptr(core::utf8_encode),
        ),
        (
            "__ggsUtf8Decode",
            1,
            NativeFunction::from_fn_ptr(core::utf8_decode),
        ),
        (
            "__ggsDigestHex",
            2,
            NativeFunction::from_fn_ptr(core::digest_hex),
        ),
        (
            "__ggsRandomBytes",
            1,
            NativeFunction::from_fn_ptr(core::random_bytes),
        ),
        (
            "__ggsProcessMeta",
            0,
            NativeFunction::from_fn_ptr(core::process_meta),
        ),
        (
            "__ggsProcessCwd",
            0,
            NativeFunction::from_fn_ptr(core::process_cwd),
        ),
        (
            "__ggsProcessChdir",
            1,
            NativeFunction::from_fn_ptr(core::process_chdir),
        ),
        (
            "__ggsProcessNow",
            0,
            NativeFunction::from_fn_ptr(core::process_now),
        ),
        (
            "__ggsProcessKill",
            2,
            NativeFunction::from_fn_ptr(core::process_kill),
        ),
        (
            "__ggsSetTimeout",
            4,
            NativeFunction::from_fn_ptr(core::set_timeout),
        ),
        (
            "__ggsClearTimeout",
            1,
            NativeFunction::from_fn_ptr(core::clear_timeout),
        ),
        (
            "__ggsOnRequest",
            1,
            NativeFunction::from_fn_ptr(core::on_request),
        ),
        (
            "__ggsOnWorkspaceChanged",
            1,
            NativeFunction::from_fn_ptr(core::on_workspace_changed),
        ),
        ("__ggsSetEnv", 1, NativeFunction::from_fn_ptr(core::set_env)),
        (
            "__ggsHostRequest",
            2,
            NativeFunction::from_fn_ptr(core::ggs_host_request),
        ),
        (
            "__ggsHostRequestAsync",
            2,
            NativeFunction::from_fn_ptr(core::ggs_host_request_async),
        ),
        (
            "__ggsHostNotify",
            2,
            NativeFunction::from_fn_ptr(core::ggs_host_notify),
        ),
        (
            "__ggsChildProcessSpawn",
            3,
            NativeFunction::from_fn_ptr(child::proc_spawn),
        ),
        (
            "__ggsChildProcessSpawnSync",
            3,
            NativeFunction::from_fn_ptr(child::proc_spawn_sync),
        ),
        (
            "__ggsNetListen",
            2,
            NativeFunction::from_fn_ptr(net::listen),
        ),
        (
            "__ggsNetCloseServer",
            1,
            NativeFunction::from_fn_ptr(net::close_server),
        ),
        (
            "__ggsNetConnect",
            2,
            NativeFunction::from_fn_ptr(net::connect),
        ),
        ("__ggsNetWrite", 2, NativeFunction::from_fn_ptr(net::write)),
        (
            "__ggsDnsLookup",
            1,
            NativeFunction::from_fn_ptr(net::dns_lookup),
        ),
        ("__ggsPbkdf2", 5, NativeFunction::from_fn_ptr(core::pbkdf2)),
        (
            "__ggsSha256Compress",
            4,
            NativeFunction::from_fn_ptr(core::sha256_compress),
        ),
        (
            "__ggsHmacSha256Hex",
            2,
            NativeFunction::from_fn_ptr(core::hmac_sha256_hex),
        ),
        (
            "__ggsHmacBytes",
            3,
            NativeFunction::from_fn_ptr(core::hmac_bytes),
        ),
        (
            "__ggsBufferConcat",
            2,
            NativeFunction::from_fn_ptr(core::buffer_concat),
        ),
        (
            "__ggsBufferIndexOf",
            4,
            NativeFunction::from_fn_ptr(core::buffer_index_of),
        ),
        (
            "__ggsBufferCompare",
            2,
            NativeFunction::from_fn_ptr(core::buffer_compare),
        ),
        (
            "__ggsBufferEquals",
            2,
            NativeFunction::from_fn_ptr(core::buffer_equals),
        ),
        (
            "__ggsHkdfSha256",
            4,
            NativeFunction::from_fn_ptr(core::hkdf_sha256),
        ),
        (
            "__ggsAesGcmSeal",
            4,
            NativeFunction::from_fn_ptr(core::aes_gcm_seal),
        ),
        (
            "__ggsAesGcmOpen",
            5,
            NativeFunction::from_fn_ptr(core::aes_gcm_open),
        ),
        (
            "__ggsAesGcmCtr",
            4,
            NativeFunction::from_fn_ptr(core::aes_gcm_ctr),
        ),
        (
            "__ggsAesCbc",
            5,
            NativeFunction::from_fn_ptr(core::aes_cbc_crypt),
        ),
        (
            "__ggsAesCtr",
            4,
            NativeFunction::from_fn_ptr(core::aes_ctr_crypt),
        ),
        (
            "__ggsBase64Encode",
            2,
            NativeFunction::from_fn_ptr(core::base64_encode),
        ),
        (
            "__ggsBase64Decode",
            1,
            NativeFunction::from_fn_ptr(core::base64_decode),
        ),
        (
            "__ggsProtoBase64Dec",
            1,
            NativeFunction::from_fn_ptr(protobuf::proto_base64_dec),
        ),
        (
            "__ggsProtoBase64Enc",
            1,
            NativeFunction::from_fn_ptr(protobuf::proto_base64_enc),
        ),
        (
            "__ggsDecodeFileDescriptorProto",
            1,
            NativeFunction::from_fn_ptr(protobuf::decode_file_descriptor_proto),
        ),
        (
            "__ggsBtoa",
            1,
            NativeFunction::from_fn_ptr(core::btoa_native),
        ),
        (
            "__ggsAtob",
            1,
            NativeFunction::from_fn_ptr(core::atob_native),
        ),
        (
            "__ggsLatin1Decode",
            1,
            NativeFunction::from_fn_ptr(core::latin1_decode),
        ),
        (
            "__ggsLatin1Encode",
            1,
            NativeFunction::from_fn_ptr(core::latin1_encode),
        ),
        (
            "__ggsHexEncode",
            1,
            NativeFunction::from_fn_ptr(core::hex_encode),
        ),
        (
            "__ggsHexDecode",
            1,
            NativeFunction::from_fn_ptr(core::hex_decode),
        ),
        (
            "__ggsUrlParse",
            2,
            NativeFunction::from_fn_ptr(core::url_parse),
        ),
        (
            "__ggsUrlInit",
            3,
            NativeFunction::from_fn_ptr(core::url_init),
        ),
        (
            "__ggsUrlQueryGet",
            2,
            NativeFunction::from_fn_ptr(core::url_query_get),
        ),
        (
            "__ggsUtf16LeEncode",
            1,
            NativeFunction::from_fn_ptr(core::utf16le_encode),
        ),
        (
            "__ggsUtf16LeDecode",
            1,
            NativeFunction::from_fn_ptr(core::utf16le_decode),
        ),
        (
            "__ggsBufferSwap",
            2,
            NativeFunction::from_fn_ptr(core::buffer_swap),
        ),
        (
            "__ggsFindCrlf",
            3,
            NativeFunction::from_fn_ptr(core::find_crlf),
        ),
        (
            "__ggsSplitLines",
            1,
            NativeFunction::from_fn_ptr(core::split_lines),
        ),
        (
            "__ggsStructuredClone",
            1,
            NativeFunction::from_fn_ptr(core::structured_clone_fast),
        ),
        (
            "__ggsDiffLines",
            2,
            NativeFunction::from_fn_ptr(accel::diff_lines),
        ),
        (
            "__ggsGlobMatch",
            2,
            NativeFunction::from_fn_ptr(accel::glob_match),
        ),
        (
            "__ggsParseSse",
            1,
            NativeFunction::from_fn_ptr(accel::parse_sse),
        ),
        ("__ggsNetEnd", 1, NativeFunction::from_fn_ptr(net::end)),
        (
            "__ggsNetDestroy",
            1,
            NativeFunction::from_fn_ptr(net::destroy),
        ),
        (
            "__ggsNetSetNoDelay",
            2,
            NativeFunction::from_fn_ptr(net::set_no_delay),
        ),
        (
            "__ggsHttpRequest",
            2,
            NativeFunction::from_fn_ptr(net::http_request),
        ),
        (
            "__ggsHttpAbort",
            1,
            NativeFunction::from_fn_ptr(net::http_abort),
        ),
        (
            "__ggsH2Connect",
            2,
            NativeFunction::from_fn_ptr(h2_net::h2_connect),
        ),
        (
            "__ggsH2Request",
            2,
            NativeFunction::from_fn_ptr(h2_net::h2_request),
        ),
        (
            "__ggsH2StreamWrite",
            2,
            NativeFunction::from_fn_ptr(h2_net::h2_stream_write),
        ),
        (
            "__ggsH2StreamEnd",
            1,
            NativeFunction::from_fn_ptr(h2_net::h2_stream_end),
        ),
        (
            "__ggsH2StreamClose",
            2,
            NativeFunction::from_fn_ptr(h2_net::h2_stream_close),
        ),
        (
            "__ggsH2SessionPing",
            3,
            NativeFunction::from_fn_ptr(h2_net::h2_session_ping),
        ),
        (
            "__ggsH2SessionClose",
            2,
            NativeFunction::from_fn_ptr(h2_net::h2_session_close),
        ),
        (
            "__ggsH2Listen",
            1,
            NativeFunction::from_fn_ptr(h2_net::h2_listen),
        ),
        (
            "__ggsH2ServerRespond",
            4,
            NativeFunction::from_fn_ptr(h2_net::h2_server_respond),
        ),
        (
            "__ggsH2ServerWrite",
            2,
            NativeFunction::from_fn_ptr(h2_net::h2_server_write),
        ),
        (
            "__ggsH2ServerTrailers",
            2,
            NativeFunction::from_fn_ptr(h2_net::h2_server_trailers),
        ),
        (
            "__ggsH2ServerEnd",
            1,
            NativeFunction::from_fn_ptr(h2_net::h2_server_end),
        ),
        (
            "__ggsH2ServerCloseStream",
            2,
            NativeFunction::from_fn_ptr(h2_net::h2_server_close_stream),
        ),
        (
            "__ggsH2CloseServer",
            1,
            NativeFunction::from_fn_ptr(h2_net::h2_close_server),
        ),
        (
            "__ggsTlsConnect",
            1,
            NativeFunction::from_fn_ptr(tls_net::tls_connect),
        ),
        (
            "__ggsTlsWrite",
            2,
            NativeFunction::from_fn_ptr(tls_net::tls_write),
        ),
        (
            "__ggsTlsEnd",
            1,
            NativeFunction::from_fn_ptr(tls_net::tls_end),
        ),
        (
            "__ggsTlsDestroy",
            1,
            NativeFunction::from_fn_ptr(tls_net::tls_destroy),
        ),
        (
            "__ggsTlsListen",
            1,
            NativeFunction::from_fn_ptr(tls_net::tls_listen),
        ),
        (
            "__ggsTlsCloseServer",
            1,
            NativeFunction::from_fn_ptr(tls_net::tls_close_server),
        ),
        (
            "__ggsZlibTransform",
            3,
            NativeFunction::from_fn_ptr(zlib_io::zlib_transform),
        ),
        (
            "__ggsZlibCrc32",
            2,
            NativeFunction::from_fn_ptr(zlib_io::zlib_crc32),
        ),
        (
            "__ggsWorkerSpawn",
            1,
            NativeFunction::from_fn_ptr(worker_threads::worker_spawn),
        ),
        (
            "__ggsWorkerPostMessage",
            2,
            NativeFunction::from_fn_ptr(worker_threads::worker_post_message),
        ),
        (
            "__ggsWorkerTerminate",
            1,
            NativeFunction::from_fn_ptr(worker_threads::worker_terminate),
        ),
        (
            "__ggsParentPortPostMessage",
            2,
            NativeFunction::from_fn_ptr(worker_threads::parent_port_post_message),
        ),
        (
            "__ggsParentPortClose",
            1,
            NativeFunction::from_fn_ptr(worker_threads::parent_port_close),
        ),
    ];
    for (name, length, function) in natives {
        context.register_global_callable((*name).into(), *length, function.clone())?;
    }
    url::register_url_classes(context)?;
    events::install_events_natives(context)?;
    // The prelude reads the raw fs module under __ggsFs and shapes it into the public one.
    context
        .global_object()
        .set(key("__ggsFs"), fs::fs_module(context)?, false, context)?;
    crate::require::register_natives(context)?;
    Ok(())
}

/* ---------- buffer / timers: thin module builders over the prelude's globals ---------- */

/// The largest `Buffer` this runtime reports (bytes) — `buffer.kMaxLength` and
/// `buffer.constants.MAX_LENGTH` are one number in Node, and one here.
const K_MAX_LENGTH: f64 = 2_147_483_647.0;

/// `buffer.constants.MAX_STRING_LENGTH`: Node's 64-bit figure (2^29 − 24 code units).
/// Bundles are written against it as a string ceiling; this engine's own limit is only
/// memory, so Node's figure is the lower bound every consumer can trust.
const K_MAX_STRING_LENGTH: f64 = 536_870_888.0;

fn buffer_module(context: &mut Context) -> JsResult<JsValue> {
    let module = JsObject::with_object_proto(context.intrinsics());
    let buffer = global_object(context, "Buffer")?;
    module.set(key("Buffer"), buffer, false, context)?;
    // GGS-patch: Blob / File ride on the Buffer global the prelude assembled (Node 18+
    // exports them from `node:buffer`; a missing named export was a module load failure
    // for packages that import them — Kimi Code's chunks do).
    for name in ["Blob", "File"] {
        if let Some(value) = global_object(context, "Buffer")?
            .as_object()
            .map(|object| object.get(key(name), context))
            .transpose()?
            .filter(|value| !value.is_undefined())
        {
            module.set(key(name), value, false, context)?;
        }
    }
    module.set(
        key("kMaxLength"),
        JsValue::from(K_MAX_LENGTH),
        false,
        context,
    )?;
    // GGS-patch: `constants` (Node 8.2+) — Kimi Code 0.11.4's entry opens with
    // `import { constants } from "node:buffer"` and reads `MAX_STRING_LENGTH` as the
    // ceiling of an MCP server's stdio message. A named ESM import is an export check
    // over the builtin's own keys, so without this one the whole graph failed to link
    // — "could not find export `constants`" — and the activation died before a command
    // registered (the plugin would not open, 2026-12-28). The members must be real
    // numbers: the bundle hands `MAX_STRING_LENGTH` to a schema's `.max()`.
    let constants = JsObject::with_object_proto(context.intrinsics());
    constants.set(
        key("MAX_LENGTH"),
        JsValue::from(K_MAX_LENGTH),
        false,
        context,
    )?;
    constants.set(
        key("MAX_STRING_LENGTH"),
        JsValue::from(K_MAX_STRING_LENGTH),
        false,
        context,
    )?;
    module.set(key("constants"), constants, false, context)?;
    Ok(module.into())
}

fn timers_module(context: &mut Context) -> JsResult<JsValue> {
    let module = JsObject::with_object_proto(context.intrinsics());
    for name in [
        "setTimeout",
        "setInterval",
        "clearTimeout",
        "clearInterval",
        "setImmediate",
        "clearImmediate",
    ] {
        let function = global_object(context, name)?;
        module.set(key(name), function, false, context)?;
    }
    Ok(module.into())
}
