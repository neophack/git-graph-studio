//! `fs` over `std::fs`: the sync surface the prelude decorates into the public module.

use std::collections::HashMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use boa_engine::object::builtins::JsArrayBuffer;
use boa_engine::{Context, JsArgs, JsObject, JsResult, JsValue, NativeFunction};
use serde_json::{json, Value};

use super::support::*;
use crate::{key, native_callable, text, with_state, Job, Pump};

/// An fs failure in Node's message shape, `CODE: subject: OS message`. The code comes from
/// the error kind, never the message text — OS messages are localized — and the prelude
/// lifts it onto `error.code`, which is what Node callers branch on.
fn io_error(subject: &str, e: &std::io::Error) -> boa_engine::JsError {
    use std::io::ErrorKind;
    let code = match e.kind() {
        ErrorKind::NotFound => "ENOENT",
        ErrorKind::PermissionDenied => "EACCES",
        ErrorKind::AlreadyExists => "EEXIST",
        ErrorKind::DirectoryNotEmpty => "ENOTEMPTY",
        ErrorKind::IsADirectory => "EISDIR",
        ErrorKind::NotADirectory => "ENOTDIR",
        ErrorKind::InvalidInput => "EINVAL",
        _ => "EIO",
    };
    error(format!("{code}: {subject}: {e}"))
}

pub(super) fn fs_module(context: &mut Context) -> JsResult<JsObject> {
    let module = JsObject::with_object_proto(context.intrinsics());
    let natives: &[(&str, usize, NativeFunction)] = &[
        (
            "readFileSync",
            2,
            NativeFunction::from_fn_ptr(fs_read_file_sync),
        ),
        (
            "readFileSyncBytes",
            1,
            NativeFunction::from_fn_ptr(fs_read_file_bytes),
        ),
        (
            "readRangeBytes",
            3,
            NativeFunction::from_fn_ptr(fs_read_range_bytes),
        ),
        (
            "writeFileSync",
            3,
            NativeFunction::from_fn_ptr(fs_write_file_sync),
        ),
        (
            "writeRangeBytes",
            3,
            NativeFunction::from_fn_ptr(fs_write_range_bytes),
        ),
        (
            "writeFileSyncBytes",
            2,
            NativeFunction::from_fn_ptr(fs_write_file_bytes),
        ),
        (
            "appendFileSync",
            3,
            NativeFunction::from_fn_ptr(fs_append_file_sync),
        ),
        ("existsSync", 1, NativeFunction::from_fn_ptr(fs_exists_sync)),
        ("accessSync", 2, NativeFunction::from_fn_ptr(fs_access_sync)),
        ("mkdirSync", 2, NativeFunction::from_fn_ptr(fs_mkdir_sync)),
        ("readdir", 1, NativeFunction::from_fn_ptr(fs_readdir)),
        (
            "readdirDirents",
            1,
            NativeFunction::from_fn_ptr(fs_readdir_dirents),
        ),
        ("stat", 2, NativeFunction::from_fn_ptr(fs_stat)),
        ("utimesSync", 3, NativeFunction::from_fn_ptr(fs_utimes_sync)),
        ("rmSync", 3, NativeFunction::from_fn_ptr(fs_rm_sync)),
        ("unlinkSync", 1, NativeFunction::from_fn_ptr(fs_unlink_sync)),
        ("renameSync", 2, NativeFunction::from_fn_ptr(fs_rename_sync)),
        (
            "copyFileSync",
            2,
            NativeFunction::from_fn_ptr(fs_copy_file_sync),
        ),
        ("linkSync", 2, NativeFunction::from_fn_ptr(fs_link_sync)),
        (
            "readlinkSync",
            1,
            NativeFunction::from_fn_ptr(fs_readlink_sync),
        ),
        (
            "realpathSync",
            1,
            NativeFunction::from_fn_ptr(fs_realpath_sync),
        ),
        (
            "watchStart",
            2,
            NativeFunction::from_fn_ptr(fs_watch_start),
        ),
        (
            "watchStop",
            1,
            NativeFunction::from_fn_ptr(fs_watch_stop),
        ),
        (
            "truncateSync",
            2,
            NativeFunction::from_fn_ptr(fs_truncate_sync),
        ),
    ];
    for (name, _length, function) in natives {
        module.set(
            key(name),
            native_callable(context, name, function.clone()),
            false,
            context,
        )?;
    }
    let constants = JsObject::with_object_proto(context.intrinsics());
    constants.set(key("F_OK"), 0, false, context)?;
    constants.set(key("R_OK"), 4, false, context)?;
    constants.set(key("W_OK"), 2, false, context)?;
    constants.set(key("X_OK"), 1, false, context)?;
    constants.set(key("COPYFILE_EXCL"), 1, false, context)?;
    module.set(key("constants"), constants, false, context)?;
    Ok(module)
}

/// The encodings `readFileSync` answers: textual (decoded here) or a Buffer (bytes for the
/// prelude's `Buffer.from`).
enum Encoding {
    Text(String),
    Buffer,
}

fn encoding_arg(args: &[JsValue], at: usize, context: &mut Context) -> JsResult<Encoding> {
    let value = args.get_or_undefined(at);
    if value.is_undefined() || value.is_null() {
        return Ok(Encoding::Text("utf8".to_owned()));
    }
    let name = match value.as_string() {
        Some(text) => text.to_std_string_escaped(),
        None => match value
            .as_object()
            .and_then(|object| object.get(key("encoding"), context).ok())
        {
            Some(encoding) if !encoding.is_undefined() && !encoding.is_null() => {
                encoding.to_string(context)?.to_std_string_escaped()
            }
            _ => return Ok(Encoding::Text("utf8".to_owned())),
        },
    };
    match name.as_str() {
        "buffer" => Ok(Encoding::Buffer),
        "utf8" | "utf-8" | "ascii" | "latin1" | "binary" | "hex" | "base64" => {
            Ok(Encoding::Text(name))
        }
        _ => Err(error(format!("Unknown encoding: {name}"))),
    }
}

fn decode(bytes: Vec<u8>, encoding: &str) -> String {
    match encoding {
        "base64" => base64_encode(&bytes),
        "hex" => ggs_codec::hash::to_hex(&bytes),
        "latin1" | "binary" => bytes.into_iter().map(|b| b as char).collect(),
        _ => String::from_utf8_lossy(&bytes).into_owned(),
    }
}

/// The fs module answers byte payloads for the prelude's `'buffer'` path; for the textual
/// encodings this runtime decodes in place (base64/hex in `decode`).
fn base64_encode(bytes: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

fn fs_read_file_sync(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let path = string_arg(args, 0, context);
    let encoding = encoding_arg(args, 1, context)?;
    let bytes = std::fs::read(&path).map_err(|e| io_error(&path, &e))?;
    match encoding {
        Encoding::Buffer => buffer_value(bytes, context),
        Encoding::Text(encoding) => Ok(text(decode(bytes, &encoding))),
    }
}

fn fs_read_file_bytes(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    use boa_engine::builtins::array_buffer::AlignedVec;
    use std::io::Read;

    let path = string_arg(args, 0, context);
    let mut file = std::fs::File::open(&path).map_err(|e| io_error(&path, &e))?;
    let meta_len = file.metadata().map(|m| m.len() as usize).unwrap_or(0);
    if meta_len > 0 {
        let mut aligned = AlignedVec::with_capacity(64, meta_len);
        // SAFETY: we immediately fill `0..meta_len` via `read`, or truncate on short read.
        unsafe { aligned.set_len(meta_len) };
        let mut total = 0usize;
        while total < meta_len {
            match file.read(&mut aligned[total..]) {
                Ok(0) => break,
                Ok(n) => total += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(io_error(&path, &e)),
            }
        }
        if total < meta_len {
            aligned.truncate(total);
        }
        return JsArrayBuffer::from_byte_block(aligned, context).map(JsValue::from);
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).map_err(|e| io_error(&path, &e))?;
    JsArrayBuffer::from_byte_block(crate::byte_block(bytes), context).map(JsValue::from)
}

/// `readRangeBytes(path, position, length)`: at most `length` bytes from `position` — the
/// fd-style `read` and `createReadStream` of the prelude page through a file with it, so a
/// multi-gigabyte file is never loaded whole. Short at the end of the file, empty past it.
fn fs_read_range_bytes(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    use std::io::{Read as _, Seek as _, SeekFrom};
    let path = string_arg(args, 0, context);
    let position = args.get_or_undefined(1).to_number(context)?.max(0.0) as u64;
    let length = args.get_or_undefined(2).to_number(context)?.max(0.0) as u64;
    let mut file = std::fs::File::open(&path).map_err(|e| io_error(&path, &e))?;
    file.seek(SeekFrom::Start(position))
        .map_err(|e| io_error(&path, &e))?;
    let mut bytes = Vec::new();
    file.take(length)
        .read_to_end(&mut bytes)
        .map_err(|e| io_error(&path, &e))?;
    JsArrayBuffer::from_byte_block(crate::byte_block(bytes), context).map(JsValue::from)
}

/// The write half of the prelude's descriptors: `bytes` at `position`, or at the end when
/// the position is null / undefined (an append-mode handle). The file must exist - the
/// prelude's open created or truncated it per the flags. Answers the bytes written.
fn fs_write_range_bytes(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    use std::io::{Seek as _, SeekFrom};
    let path = string_arg(args, 0, context);
    let bytes = bytes_arg(args.get_or_undefined(1), context)
        .ok_or_else(|| error("writeRangeBytes needs a Buffer or Uint8Array"))?;
    let position = args.get_or_undefined(2);
    let mut file = if position.is_null_or_undefined() {
        std::fs::OpenOptions::new().append(true).open(&path)
    } else {
        std::fs::OpenOptions::new().write(true).open(&path)
    }
    .map_err(|e| io_error(&path, &e))?;
    if !position.is_null_or_undefined() {
        let at = position.to_number(context)?.max(0.0) as u64;
        file.seek(SeekFrom::Start(at))
            .map_err(|e| io_error(&path, &e))?;
    }
    file.write_all(&bytes).map_err(|e| io_error(&path, &e))?;
    Ok(JsValue::from(bytes.len() as f64))
}

fn write_bytes_creating_parents(path: &str, bytes: &[u8]) -> std::io::Result<()> {
    match std::fs::write(path, bytes) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if let Some(parent) = std::path::Path::new(path).parent() {
                if !parent.as_os_str().is_empty() {
                    let _ = std::fs::create_dir_all(parent);
                }
            }
            std::fs::write(path, bytes)
        }
        Err(e) => Err(e),
    }
}

fn fs_write_file_sync(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let path = string_arg(args, 0, context);
    let data = args.get_or_undefined(1).clone();
    if let Some(res) = with_bytes_arg(&data, context, |bytes| {
        write_bytes_creating_parents(&path, bytes)
    }) {
        res.map_err(|e| io_error(&path, &e))?;
        return Ok(JsValue::undefined());
    }
    let text_bytes = string_arg(args, 1, context);
    write_bytes_creating_parents(&path, text_bytes.as_bytes()).map_err(|e| io_error(&path, &e))?;
    Ok(JsValue::undefined())
}

fn fs_write_file_bytes(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let path = string_arg(args, 0, context);
    let res = with_bytes_arg(args.get_or_undefined(1), context, |bytes| {
        write_bytes_creating_parents(&path, bytes)
    })
    .ok_or_else(|| error("writeFileSyncBytes needs a Buffer or Uint8Array"))?;
    res.map_err(|e| io_error(&path, &e))?;
    Ok(JsValue::undefined())
}

fn fs_append_file_sync(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let path = string_arg(args, 0, context);
    let data = args.get_or_undefined(1).clone();
    let payload = match bytes_arg(&data, context) {
        Some(bytes) => bytes,
        None => string_arg(args, 1, context).into_bytes(),
    };
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|e| io_error(&path, &e))?;
    file.write_all(&payload)
        .map_err(|e| io_error(&path, &e))?;
    Ok(JsValue::undefined())
}

fn fs_exists_sync(_this: &JsValue, args: &[JsValue], _context: &mut Context) -> JsResult<JsValue> {
    let path = string_arg(args, 0, _context);
    Ok(JsValue::from(std::path::Path::new(&path).exists()))
}

fn fs_access_sync(_this: &JsValue, args: &[JsValue], _context: &mut Context) -> JsResult<JsValue> {
    let path = string_arg(args, 0, _context);
    let _mode = args.get_or_undefined(1).as_number().unwrap_or(0.0);
    if !std::path::Path::new(&path).exists() {
        return Err(error(format!(
            "ENOENT: no such file or directory, access '{path}'"
        )));
    }
    Ok(JsValue::undefined())
}

fn fs_mkdir_sync(_this: &JsValue, args: &[JsValue], _context: &mut Context) -> JsResult<JsValue> {
    let path = string_arg(args, 0, _context);
    let recursive = args.get_or_undefined(1).to_boolean();
    let result = if recursive {
        std::fs::create_dir_all(&path)
    } else {
        std::fs::create_dir(&path)
    };
    result.map_err(|e| io_error(&path, &e))?;
    Ok(JsValue::undefined())
}

fn fs_readdir(_this: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    let path = string_arg(args, 0, context);
    let entries = std::fs::read_dir(&path).map_err(|e| io_error(&path, &e))?;
    let names: Vec<Value> = entries
        .filter_map(|entry| entry.ok())
        .map(|entry| Value::String(entry.file_name().to_string_lossy().into_owned()))
        .collect();
    JsValue::from_json(&Value::Array(names), context)
}

fn fs_readdir_dirents(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let path = string_arg(args, 0, context);
    let entries = std::fs::read_dir(&path).map_err(|e| io_error(&path, &e))?;
    let dirents: Vec<Value> = entries
        .filter_map(|entry| entry.ok())
        .map(|entry| {
            let kind = entry.file_type().ok();
            let kind = if kind.as_ref().is_some_and(|t| t.is_dir()) {
                "dir"
            } else if kind.as_ref().is_some_and(|t| t.is_symlink()) {
                "symlink"
            } else {
                "file"
            };
            json!({ "name": entry.file_name().to_string_lossy(), "kind": kind })
        })
        .collect();
    JsValue::from_json(&Value::Array(dirents), context)
}

fn fs_stat(_this: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    let path = string_arg(args, 0, context);
    // The second argument asks for lstat: the link itself, never its target - a caller
    // guarding against a planted symlink (claude-code's transcript probe) must see one.
    let metadata = if args.get_or_undefined(1).to_boolean() {
        std::fs::symlink_metadata(&path)
    } else {
        std::fs::metadata(&path)
    }
    .map_err(|e| io_error(&path, &e))?;
    let kind = if metadata.is_symlink() {
        "symlink"
    } else if metadata.is_dir() {
        "dir"
    } else {
        "file"
    };
    let millis = |time: std::option::Option<SystemTime>| {
        time.and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs_f64() * 1000.0)
            .unwrap_or(0.0)
    };
    // `dev` / `ino`: the file's real identity. Node answers NTFS file indexes and volume
    // serials there (the old constant 0 made every file compare equal to every other —
    // kimi-code's minidb recovery anchors, lock fingerprints and WAL marks decide by
    // `dev:ino`, so two different files read as "the same file" and its query store wedged
    // a chat mid-send). Unix metadata carries both natively; Windows asks the handle the
    // path opens (`windows_by_handle`'s MetadataExt accessors are unstable, so the pair
    // comes off a metadata-only CreateFileW). Same-path lstat/stat still compares equal,
    // as before — the constant-0 pair's one property, which a real identity keeps.
    #[cfg(target_os = "windows")]
    let (dev, ino) = {
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::Storage::FileSystem::{
            CreateFileW, GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
            FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
            OPEN_EXISTING,
        };
        let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
        let identity = |handle: std::os::windows::io::RawHandle| {
            let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
            if unsafe { GetFileInformationByHandle(handle, &mut info) } == 0 {
                (0u64, 0u64)
            } else {
                (
                    info.dwVolumeSerialNumber as u64,
                    ((info.nFileIndexHigh as u64) << 32) | info.nFileIndexLow as u64,
                )
            }
        };
        let handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS,
                std::ptr::null_mut(),
            )
        };
        let opened = !handle.is_null() && handle != INVALID_HANDLE_VALUE;
        let pair = if opened {
            identity(handle)
        } else {
            // A path the handle cannot serve (a race with a delete, mostly): stat's own
            // size and times still answer; only the identity falls back.
            (0u64, 0u64)
        };
        if opened {
            unsafe { CloseHandle(handle) };
        }
        pair
    };
    #[cfg(not(target_os = "windows"))]
    let (dev, ino) = {
        use std::os::unix::fs::MetadataExt;
        (metadata.dev(), metadata.ino())
    };
    let stat = json!({
        "kind": kind,
        "dev": dev,
        "ino": ino,
        "size": metadata.len(),
        "mtimeMs": millis(metadata.modified().ok()),
        "ctimeMs": millis(metadata.created().ok()),
        "birthtimeMs": millis(metadata.created().ok()),
    });
    JsValue::from_json(&stat, context)
}

fn fs_utimes_sync(_this: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    fn timestamp(value: &JsValue, context: &mut Context) -> JsResult<SystemTime> {
        let millis = value.to_number(context)?;
        if !millis.is_finite() {
            return Err(error("EINVAL: invalid file timestamp"));
        }
        let elapsed = std::time::Duration::from_millis(millis.abs() as u64);
        if millis >= 0.0 {
            UNIX_EPOCH.checked_add(elapsed)
        } else {
            UNIX_EPOCH.checked_sub(elapsed)
        }
        .ok_or_else(|| error("EINVAL: file timestamp is out of range"))
    }

    let path = string_arg(args, 0, context);
    let accessed = timestamp(args.get_or_undefined(1), context)?;
    let modified = timestamp(args.get_or_undefined(2), context)?;
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        // A lock directory needs a handle too; backup semantics let Windows open one.
        // SetFileTime demands FILE_WRITE_ATTRIBUTES on the handle — GENERIC_READ
        // alone answers ACCESS_DENIED for every target (libuv's utime discipline).
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_WRITE_ATTRIBUTES: u32 = 0x0100;
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        options.access_mode(FILE_WRITE_ATTRIBUTES);
        options.custom_flags(FILE_FLAG_BACKUP_SEMANTICS);
    }
    let file = options.open(&path).map_err(|e| io_error(&path, &e))?;
    file.set_times(
        std::fs::FileTimes::new()
            .set_accessed(accessed)
            .set_modified(modified),
    )
    .map_err(|e| io_error(&path, &e))?;
    Ok(JsValue::undefined())
}

fn fs_rm_sync(_this: &JsValue, args: &[JsValue], _context: &mut Context) -> JsResult<JsValue> {
    let path = string_arg(args, 0, _context);
    let recursive = args.get_or_undefined(1).to_boolean();
    let force = args.get_or_undefined(2).to_boolean();
    let target = std::path::Path::new(&path);
    let meta = match std::fs::symlink_metadata(target) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if force {
                return Ok(JsValue::undefined());
            }
            return Err(error(format!(
                "ENOENT: no such file or directory, rm '{path}'"
            )));
        }
        Err(e) => return Err(io_error(&path, &e)),
    };
    let result = if meta.file_type().is_dir() && recursive {
        std::fs::remove_dir_all(target)
    } else if meta.file_type().is_dir() {
        std::fs::remove_dir(target)
    } else {
        std::fs::remove_file(target)
    };
    result.map_err(|e| io_error(&path, &e))?;
    Ok(JsValue::undefined())
}

fn fs_unlink_sync(_this: &JsValue, args: &[JsValue], _context: &mut Context) -> JsResult<JsValue> {
    let path = string_arg(args, 0, _context);
    std::fs::remove_file(&path).map_err(|e| io_error(&path, &e))?;
    Ok(JsValue::undefined())
}

fn fs_rename_sync(_this: &JsValue, args: &[JsValue], _context: &mut Context) -> JsResult<JsValue> {
    let from = string_arg(args, 0, _context);
    let to = string_arg(args, 1, _context);
    std::fs::rename(&from, &to).map_err(|e| io_error(&format!("{from} -> {to}"), &e))?;
    Ok(JsValue::undefined())
}

fn fs_copy_file_sync(
    _this: &JsValue,
    args: &[JsValue],
    _context: &mut Context,
) -> JsResult<JsValue> {
    let from = string_arg(args, 0, _context);
    let to = string_arg(args, 1, _context);
    std::fs::copy(&from, &to).map_err(|e| io_error(&format!("{from} -> {to}"), &e))?;
    Ok(JsValue::undefined())
}

fn fs_link_sync(_this: &JsValue, args: &[JsValue], _context: &mut Context) -> JsResult<JsValue> {
    let existing = string_arg(args, 0, _context);
    let new_path = string_arg(args, 1, _context);
    std::fs::hard_link(&existing, &new_path)
        .map_err(|e| io_error(&format!("{existing} -> {new_path}"), &e))?;
    Ok(JsValue::undefined())
}

fn fs_realpath_sync(
    _this: &JsValue,
    args: &[JsValue],
    _context: &mut Context,
) -> JsResult<JsValue> {
    let path = string_arg(args, 0, _context);
    let canonical = std::fs::canonicalize(&path).map_err(|e| io_error(&path, &e))?;
    // Windows canonical paths carry the `\\?\` prefix Node never shows.
    let canonical_text = canonical.display().to_string();
    let stripped = canonical_text
        .strip_prefix(r"\\?\")
        .map(str::to_owned)
        .unwrap_or(canonical_text);
    Ok(text(stripped))
}

/// `readlink`: the link's own target, as written. A path that is not a link fails - Node's
/// EINVAL, which callers (claude-code's settings writer) take as "write the path itself".
fn fs_readlink_sync(_this: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    let path = string_arg(args, 0, context);
    let metadata = std::fs::symlink_metadata(&path).map_err(|e| io_error(&path, &e))?;
    if !metadata.is_symlink() {
        return Err(error(format!(
            "EINVAL: invalid argument, readlink '{path}'"
        )));
    }
    let target = std::fs::read_link(&path).map_err(|e| io_error(&path, &e))?;
    Ok(text(target.display().to_string()))
}

/// `truncateSync(path, len)`: resizes an existing file to `len` bytes (truncating or
/// zero-extending via `File::set_len`).
fn fs_truncate_sync(_this: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    let path = string_arg(args, 0, context);
    let len_val = args.get_or_undefined(1);
    let len = if len_val.is_undefined() || len_val.is_null() {
        0u64
    } else {
        let n = len_val.to_number(context)?;
        if !n.is_finite() || n < 0.0 {
            return Err(error("EINVAL: truncate length must be a non-negative integer"));
        }
        n as u64
    };
    let file = std::fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .map_err(|e| io_error(&path, &e))?;
    file.set_len(len).map_err(|e| io_error(&path, &e))?;
    Ok(JsValue::undefined())
}

/* ---------- off-thread fs.watch (keeps Boa's single JS thread completely idle) ---------- */

static NEXT_FS_WATCH_ID: AtomicU64 = AtomicU64::new(500_000);

#[derive(Clone, PartialEq, Eq)]
enum WatchSnapshot {
    File(u128, u64),
    Dir(HashMap<String, (u128, u64)>),
}

struct WatchEntry {
    target: PathBuf,
    base_name: String,
    interval: Duration,
    next_poll: Instant,
    prev: Option<WatchSnapshot>,
    pump: Pump,
}

struct WatchHub {
    entries: Mutex<HashMap<u64, WatchEntry>>,
    wake: Condvar,
}

fn watch_hub() -> &'static WatchHub {
    static HUB: OnceLock<WatchHub> = OnceLock::new();
    HUB.get_or_init(|| {
        std::thread::Builder::new()
            .name("ggs-fs-watch".to_owned())
            .spawn(watch_loop)
            .expect("spawn ggs-fs-watch thread");
        WatchHub {
            entries: Mutex::new(HashMap::new()),
            wake: Condvar::new(),
        }
    })
}

fn meta_sig(meta: &std::fs::Metadata) -> (u128, u64) {
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    (mtime, meta.len())
}

fn take_watch_snapshot(target: &Path) -> Option<WatchSnapshot> {
    let meta = std::fs::metadata(target).ok()?;
    if meta.is_dir() {
        let mut map = HashMap::new();
        if let Ok(rd) = std::fs::read_dir(target) {
            for entry in rd.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if let Ok(m) = entry.metadata() {
                    map.insert(name, meta_sig(&m));
                }
            }
        }
        Some(WatchSnapshot::Dir(map))
    } else {
        Some(WatchSnapshot::File(meta_sig(&meta).0, meta_sig(&meta).1))
    }
}

fn watch_loop() {
    let hub = watch_hub();
    loop {
        let due: Vec<(u64, PathBuf, String, Option<WatchSnapshot>, Pump)> = {
            let mut guard = hub.entries.lock().unwrap_or_else(|p| p.into_inner());
            while guard.is_empty() {
                guard = hub.wake.wait(guard).unwrap_or_else(|p| p.into_inner());
            }
            let now = Instant::now();
            let next_due = guard.values().map(|e| e.next_poll).min();
            if let Some(at) = next_due {
                if at > now {
                    let wait = at.saturating_duration_since(now);
                    let _ = hub.wake.wait_timeout(guard, wait);
                    continue;
                }
            }
            let mut batch = Vec::new();
            for (&id, entry) in guard.iter_mut() {
                if entry.next_poll <= now {
                    entry.next_poll = now + entry.interval;
                    batch.push((
                        id,
                        entry.target.clone(),
                        entry.base_name.clone(),
                        entry.prev.clone(),
                        entry.pump.clone(),
                    ));
                }
            }
            batch
        };
        if due.is_empty() {
            continue;
        }
        let mut updated: Vec<(u64, Option<WatchSnapshot>)> = Vec::with_capacity(due.len());
        for (id, target, base_name, prev, pump) in due {
            let next = take_watch_snapshot(&target);
            if prev != next {
                match (&prev, &next) {
                    (None, Some(_)) | (Some(_), None) => {
                        pump.send_job(Job::Native {
                            id,
                            event: "fs_change",
                            data: json!({ "eventType": "rename", "filename": base_name }),
                            bytes: None,
                        });
                    }
                    (Some(WatchSnapshot::File(m1, s1)), Some(WatchSnapshot::File(m2, s2))) => {
                        if m1 != m2 || s1 != s2 {
                            pump.send_job(Job::Native {
                                id,
                                event: "fs_change",
                                data: json!({ "eventType": "change", "filename": base_name }),
                                bytes: None,
                            });
                        }
                    }
                    (Some(WatchSnapshot::Dir(old_map)), Some(WatchSnapshot::Dir(new_map))) => {
                        for (name, sig) in new_map {
                            match old_map.get(name) {
                                None => pump.send_job(Job::Native {
                                    id,
                                    event: "fs_change",
                                    data: json!({ "eventType": "rename", "filename": name }),
                                    bytes: None,
                                }),
                                Some(old_sig) if old_sig != sig => pump.send_job(Job::Native {
                                    id,
                                    event: "fs_change",
                                    data: json!({ "eventType": "change", "filename": name }),
                                    bytes: None,
                                }),
                                _ => {}
                            }
                        }
                        for name in old_map.keys() {
                            if !new_map.contains_key(name) {
                                pump.send_job(Job::Native {
                                    id,
                                    event: "fs_change",
                                    data: json!({ "eventType": "rename", "filename": name }),
                                    bytes: None,
                                });
                            }
                        }
                    }
                    _ => {
                        pump.send_job(Job::Native {
                            id,
                            event: "fs_change",
                            data: json!({ "eventType": "rename", "filename": base_name }),
                            bytes: None,
                        });
                    }
                }
            }
            updated.push((id, next));
        }
        let mut guard = hub.entries.lock().unwrap_or_else(|p| p.into_inner());
        for (id, snap) in updated {
            if let Some(entry) = guard.get_mut(&id) {
                entry.prev = snap;
            }
        }
    }
}

fn fs_watch_start(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let target_str = string_arg(args, 0, context);
    let interval_ms = args
        .get_or_undefined(1)
        .to_number(context)
        .ok()
        .filter(|v| v.is_finite())
        .map(|v| (v as u64).clamp(100, 60_000))
        .unwrap_or(1000);
    let target = PathBuf::from(&target_str);
    let base_name = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or(target_str);
    let id = NEXT_FS_WATCH_ID.fetch_add(1, Ordering::Relaxed);
    let interval = Duration::from_millis(interval_ms);
    let prev = take_watch_snapshot(&target);
    let pump = with_state(|state| state.pump());
    let hub = watch_hub();
    {
        let mut guard = hub.entries.lock().unwrap_or_else(|p| p.into_inner());
        guard.insert(
            id,
            WatchEntry {
                target,
                base_name,
                interval,
                next_poll: Instant::now() + interval,
                prev,
                pump,
            },
        );
    }
    hub.wake.notify_all();
    Ok(JsValue::from(id as f64))
}

fn fs_watch_stop(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let id = args.get_or_undefined(0).to_number(context).unwrap_or(0.0) as u64;
    let hub = watch_hub();
    hub.entries
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .remove(&id);
    Ok(JsValue::undefined())
}
