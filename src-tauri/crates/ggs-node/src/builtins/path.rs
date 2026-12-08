//! `path`: one honest platform implementation; the `posix`/`win32` aliases point at the
//! same code rather than lying about a second platform's rules.

use boa_engine::string::{JsStr, JsStrVariant};
use boa_engine::{Context, JsArgs, JsObject, JsResult, JsString, JsValue, NativeFunction};
use std::borrow::Cow;

use crate::{key, native_callable};

#[inline]
fn fast_text(s: &str) -> JsValue {
    if s.is_ascii() {
        JsValue::from(JsString::from(JsStr::latin1(s.as_bytes())))
    } else {
        JsValue::from(JsString::from(s))
    }
}

pub(super) fn path_module(context: &mut Context) -> JsResult<JsObject> {
    let module = JsObject::with_object_proto(context.intrinsics());
    let natives: &[(&str, usize, NativeFunction)] = &[
        ("join", 1, NativeFunction::from_fn_ptr(path_join)),
        ("resolve", 1, NativeFunction::from_fn_ptr(path_resolve)),
        ("normalize", 1, NativeFunction::from_fn_ptr(path_normalize)),
        ("dirname", 1, NativeFunction::from_fn_ptr(path_dirname)),
        ("basename", 1, NativeFunction::from_fn_ptr(path_basename)),
        ("extname", 1, NativeFunction::from_fn_ptr(path_extname)),
        ("relative", 2, NativeFunction::from_fn_ptr(path_relative)),
        (
            "isAbsolute",
            1,
            NativeFunction::from_fn_ptr(path_is_absolute),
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
    let sep = if cfg!(target_os = "windows") {
        "\\"
    } else {
        "/"
    };
    module.set(key("sep"), fast_text(sep), false, context)?;
    module.set(
        key("delimiter"),
        fast_text(if cfg!(target_os = "windows") {
            ";"
        } else {
            ":"
        }),
        false,
        context,
    )?;
    // One platform is the honest answer here; the posix/win32 aliases point at the same
    // implementation rather than lying about a second platform's rules.
    module.set(key("posix"), module.clone(), false, context)?;
    module.set(key("win32"), module.clone(), false, context)?;
    Ok(module)
}

#[inline]
fn js_str_to_cow(js: &JsString) -> Cow<'_, str> {
    if let JsStrVariant::Latin1(bytes) = js.as_str().variant() {
        if bytes.is_ascii() {
            // SAFETY: checked `is_ascii()`, which is valid UTF-8.
            return Cow::Borrowed(unsafe { std::str::from_utf8_unchecked(bytes) });
        }
    }
    Cow::Owned(js.to_std_string_escaped())
}

#[inline]
fn with_str_arg<R>(
    args: &[JsValue],
    at: usize,
    context: &mut Context,
    f: impl FnOnce(&str) -> R,
) -> R {
    let val = args.get_or_undefined(at);
    if let Some(js) = val.as_string() {
        let cow = js_str_to_cow(&js);
        return f(&cow);
    }
    match val.to_string(context) {
        Ok(js) => {
            let cow = js_str_to_cow(&js);
            f(&cow)
        }
        Err(_) => f(""),
    }
}

#[inline]
fn is_sep(b: u8) -> bool {
    if cfg!(target_os = "windows") {
        b == b'/' || b == b'\\'
    } else {
        b == b'/'
    }
}

#[inline]
fn is_sep_char(c: char) -> bool {
    if cfg!(target_os = "windows") {
        c == '/' || c == '\\'
    } else {
        c == '/'
    }
}

#[inline]
fn is_absolute_path(path: &str) -> bool {
    let bytes = path.as_bytes();
    if cfg!(target_os = "windows") {
        bytes.first().is_some_and(|&b| b == b'/' || b == b'\\')
            || (bytes.len() >= 2 && bytes[1] == b':')
    } else {
        bytes.first() == Some(&b'/')
    }
}

#[inline]
fn has_win_drive(path: &str) -> bool {
    cfg!(target_os = "windows") && path.as_bytes().get(1) == Some(&b':')
}

/// Returns true if `bytes` is already lexically normalized (no `//`, no `\` on Windows if
/// non-sep, no `.` or `..` segments, no trailing sep unless root).
#[inline]
fn is_clean_segment_ascii(bytes: &[u8]) -> bool {
    if bytes.is_empty() {
        return false;
    }
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b >= 0x80 {
            return false;
        }
        if cfg!(target_os = "windows") && b == b'/' {
            return false;
        }
        if is_sep(b) {
            if i + 1 < bytes.len() && is_sep(bytes[i + 1]) {
                return false;
            }
        } else if b == b'.' && (i == 0 || is_sep(bytes[i - 1])) {
            let next = bytes.get(i + 1).copied();
            if next.is_none() || next.is_some_and(is_sep) {
                return false;
            }
            if next == Some(b'.') {
                let next2 = bytes.get(i + 2).copied();
                if next2.is_none() || next2.is_some_and(is_sep) {
                    return false;
                }
            }
        }
        i += 1;
    }
    true
}

fn normalize_lexical(path: &str) -> String {
    const SEP: u8 = if cfg!(target_os = "windows") {
        b'\\'
    } else {
        b'/'
    };
    let has_drive = has_win_drive(path);
    let rooted = path.as_bytes().first().is_some_and(|&b| is_sep(b));
    let mut stack: Vec<&str> = Vec::with_capacity(12);
    for segment in path.split(is_sep_char) {
        if segment.is_empty() || segment == "." {
            continue;
        }
        if segment == ".." {
            let at_drive_root = has_drive && stack.len() == 1;
            if stack.last().is_some_and(|&top| top != "..") && !at_drive_root {
                stack.pop();
            } else if !rooted && !has_drive {
                stack.push("..");
            }
        } else {
            stack.push(segment);
        }
    }
    if stack.is_empty() {
        return if rooted && !has_drive {
            (SEP as char).to_string()
        } else {
            ".".to_owned()
        };
    }
    let mut total = stack.len().saturating_sub(1) + usize::from(rooted && !has_drive);
    for s in &stack {
        total += s.len();
    }
    let mut out = String::with_capacity(total);
    if rooted && !has_drive {
        out.push(SEP as char);
    }
    for (i, seg) in stack.iter().enumerate() {
        if i > 0 {
            out.push(SEP as char);
        }
        out.push_str(seg);
    }
    out
}

fn path_join(_this: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    const SEP_BYTE: u8 = if cfg!(target_os = "windows") {
        b'\\'
    } else {
        b'/'
    };
    const SEP: char = SEP_BYTE as char;

    // Zero-allocation stack fast path for ASCII segments that are already clean.
    let mut stack_buf = [0u8; 256];
    let mut stack_len = 0usize;
    let mut fast_ok = true;
    for value in args {
        let Some(js) = value.as_string() else {
            fast_ok = false;
            break;
        };
        let JsStrVariant::Latin1(raw) = js.as_str().variant() else {
            fast_ok = false;
            break;
        };
        let trimmed = raw.trim_ascii();
        if trimmed.is_empty() {
            continue;
        }
        if !is_clean_segment_ascii(trimmed) {
            fast_ok = false;
            break;
        }
        let need_sep = stack_len > 0 && !is_sep(stack_buf[stack_len - 1]) && !is_sep(trimmed[0]);
        let trimmed = if stack_len > 0 && is_sep(stack_buf[stack_len - 1]) && is_sep(trimmed[0]) {
            &trimmed[1..]
        } else {
            trimmed
        };
        let add = trimmed.len() + usize::from(need_sep);
        if stack_len + add > stack_buf.len() {
            fast_ok = false;
            break;
        }
        if need_sep {
            stack_buf[stack_len] = SEP_BYTE;
            stack_len += 1;
        }
        stack_buf[stack_len..stack_len + trimmed.len()].copy_from_slice(trimmed);
        stack_len += trimmed.len();
    }
    if fast_ok {
        while stack_len > 1 && is_sep(stack_buf[stack_len - 1]) {
            stack_len -= 1;
        }
        if stack_len == 0 {
            return Ok(JsValue::from(JsString::from(JsStr::latin1(b"."))));
        }
        return Ok(JsValue::from(JsString::from(JsStr::latin1(
            &stack_buf[..stack_len],
        ))));
    }

    let mut joined = String::with_capacity(64);
    for value in args {
        if let Some(js) = value.as_string() {
            let cow = js_str_to_cow(&js);
            let part = cow.trim();
            if part.is_empty() {
                continue;
            }
            if !joined.is_empty() && !joined.ends_with(is_sep_char) {
                joined.push(SEP);
            }
            joined.push_str(part);
        } else if let Ok(js) = value.to_string(context) {
            let cow = js_str_to_cow(&js);
            let part = cow.trim();
            if part.is_empty() {
                continue;
            }
            if !joined.is_empty() && !joined.ends_with(is_sep_char) {
                joined.push(SEP);
            }
            joined.push_str(part);
        }
    }
    Ok(fast_text(&normalize_lexical(&joined)))
}

fn path_resolve(_this: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    const SEP: char = if cfg!(target_os = "windows") {
        '\\'
    } else {
        '/'
    };
    let mut parts: Vec<String> = Vec::with_capacity(args.len());
    for value in args {
        if let Some(js) = value.as_string() {
            parts.push(js_str_to_cow(&js).into_owned());
        } else if let Ok(js) = value.to_string(context) {
            parts.push(js_str_to_cow(&js).into_owned());
        }
    }
    let start_idx = parts.iter().rposition(|part| is_absolute_path(part.trim()));
    let mut joined = String::with_capacity(96);
    if start_idx.is_none() {
        if let Ok(cwd) = std::env::current_dir() {
            joined.push_str(&cwd.to_string_lossy());
        }
    }
    let slice = match start_idx {
        Some(at) => &parts[at..],
        None => &parts[..],
    };
    for part in slice {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        if !joined.is_empty() && !joined.ends_with(is_sep_char) {
            joined.push(SEP);
        }
        joined.push_str(part);
    }
    let mut resolved = normalize_lexical(&joined);
    if cfg!(target_os = "windows") {
        let bytes = resolved.as_bytes();
        if bytes.first() == Some(&b'\\')
            && bytes.get(1) != Some(&b'\\')
            && bytes.get(1) != Some(&b':')
        {
            if let Ok(cwd) = std::env::current_dir() {
                let cwd = cwd.display().to_string();
                let cwd_bytes = cwd.as_bytes();
                if cwd_bytes.len() >= 2
                    && cwd_bytes[1] == b':'
                    && (cwd_bytes[0] as char).is_ascii_alphabetic()
                {
                    resolved = format!("{}{}", &cwd[..2], resolved);
                }
            }
        }
    }
    Ok(fast_text(&resolved))
}

fn path_normalize(_this: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    let out = with_str_arg(args, 0, context, normalize_lexical);
    Ok(fast_text(&out))
}

fn path_dirname(_this: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    let out = with_str_arg(args, 0, context, |path| {
        let trimmed = path.trim_end_matches(is_sep_char);
        if trimmed.is_empty() {
            return if path.starts_with('/') {
                fast_text("/")
            } else if cfg!(target_os = "windows") && path.starts_with('\\') {
                fast_text("\\")
            } else {
                fast_text(".")
            };
        }
        match trimmed.rfind(is_sep_char) {
            Some(0) => fast_text(&trimmed[..1]),
            Some(at) => fast_text(&trimmed[..at]),
            None => {
                if is_absolute_path(trimmed) {
                    if path.len() > trimmed.len() {
                        fast_text(&path[..trimmed.len() + 1])
                    } else {
                        fast_text(trimmed)
                    }
                } else {
                    fast_text(".")
                }
            }
        }
    });
    Ok(out)
}

fn path_basename(_this: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    let suffix_val = args.get_or_undefined(1);
    let has_suffix = !suffix_val.is_undefined() && !suffix_val.is_null();
    if !has_suffix {
        let out = with_str_arg(args, 0, context, |path| {
            let trimmed = path.trim_end_matches(is_sep_char);
            let base = trimmed.rsplit(is_sep_char).next().unwrap_or("");
            fast_text(base)
        });
        return Ok(out);
    }
    let suffix = suffix_val
        .to_string(context)
        .map(|s| s.to_std_string_escaped())
        .unwrap_or_default();
    let out = with_str_arg(args, 0, context, |path| {
        let trimmed = path.trim_end_matches(is_sep_char);
        let mut base = trimmed.rsplit(is_sep_char).next().unwrap_or("");
        if base.ends_with(&suffix) {
            base = &base[..base.len() - suffix.len()];
        }
        fast_text(base)
    });
    Ok(out)
}

fn path_extname(_this: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    let out = with_str_arg(args, 0, context, |path| {
        let base = path.rsplit(is_sep_char).next().unwrap_or("");
        match base.rfind('.') {
            Some(dot) if dot > 0 => fast_text(&base[dot..]),
            _ => fast_text(""),
        }
    });
    Ok(out)
}

fn path_relative(_this: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    let compute = |from: &str, to: &str| -> JsValue {
        let mut from_parts: [&str; 32] = [""; 32];
        let mut from_len = 0usize;
        let mut from_overflow: Vec<&str> = Vec::new();
        for s in from.split(is_sep_char) {
            if !s.is_empty() && s != "." {
                if from_len < 32 {
                    from_parts[from_len] = s;
                    from_len += 1;
                } else {
                    if from_overflow.is_empty() {
                        from_overflow.extend_from_slice(&from_parts);
                    }
                    from_overflow.push(s);
                }
            }
        }
        let mut to_parts: [&str; 32] = [""; 32];
        let mut to_len = 0usize;
        let mut to_overflow: Vec<&str> = Vec::new();
        for s in to.split(is_sep_char) {
            if !s.is_empty() && s != "." {
                if to_len < 32 {
                    to_parts[to_len] = s;
                    to_len += 1;
                } else {
                    if to_overflow.is_empty() {
                        to_overflow.extend_from_slice(&to_parts);
                    }
                    to_overflow.push(s);
                }
            }
        }
        let from_slice: &[&str] = if from_overflow.is_empty() {
            &from_parts[..from_len]
        } else {
            &from_overflow
        };
        let to_slice: &[&str] = if to_overflow.is_empty() {
            &to_parts[..to_len]
        } else {
            &to_overflow
        };
        let mut common = 0;
        let seg_eq = |a: &str, b: &str| {
            if cfg!(target_os = "windows") {
                a.eq_ignore_ascii_case(b)
            } else {
                a == b
            }
        };
        while common < from_slice.len()
            && common < to_slice.len()
            && seg_eq(from_slice[common], to_slice[common])
        {
            common += 1;
        }
        const SEP_BYTE: u8 = if cfg!(target_os = "windows") {
            b'\\'
        } else {
            b'/'
        };
        const SEP: char = SEP_BYTE as char;
        let up_count = from_slice.len() - common;
        let down = &to_slice[common..];
        if up_count == 0 && down.is_empty() {
            return fast_text("");
        }
        let mut stack_buf = [0u8; 256];
        let mut len = 0usize;
        let mut fits = from.is_ascii() && to.is_ascii();
        if fits {
            for i in 0..up_count {
                let need = if i > 0 { 3 } else { 2 };
                if len + need > stack_buf.len() {
                    fits = false;
                    break;
                }
                if i > 0 {
                    stack_buf[len] = SEP_BYTE;
                    len += 1;
                }
                stack_buf[len] = b'.';
                stack_buf[len + 1] = b'.';
                len += 2;
            }
        }
        if fits {
            for (i, part) in down.iter().enumerate() {
                let need_sep = up_count > 0 || i > 0;
                let need = part.len() + usize::from(need_sep);
                if len + need > stack_buf.len() {
                    fits = false;
                    break;
                }
                if need_sep {
                    stack_buf[len] = SEP_BYTE;
                    len += 1;
                }
                stack_buf[len..len + part.len()].copy_from_slice(part.as_bytes());
                len += part.len();
            }
        }
        if fits {
            return JsValue::from(JsString::from(JsStr::latin1(&stack_buf[..len])));
        }
        let mut out = String::with_capacity(up_count * 3 + down.len() * 12);
        for i in 0..up_count {
            if i > 0 {
                out.push(SEP);
            }
            out.push_str("..");
        }
        for (i, part) in down.iter().enumerate() {
            if up_count > 0 || i > 0 {
                out.push(SEP);
            }
            out.push_str(part);
        }
        fast_text(&out)
    };

    // Fast path: if both args are already clean ASCII paths, skip `normalize_lexical`.
    if let (Some(f_js), Some(t_js)) = (
        args.get_or_undefined(0).as_string(),
        args.get_or_undefined(1).as_string(),
    ) {
        if let (JsStrVariant::Latin1(fb), JsStrVariant::Latin1(tb)) =
            (f_js.as_str().variant(), t_js.as_str().variant())
        {
            if is_clean_segment_ascii(fb) && is_clean_segment_ascii(tb) {
                let f_str = unsafe { std::str::from_utf8_unchecked(fb) };
                let t_str = unsafe { std::str::from_utf8_unchecked(tb) };
                return Ok(compute(f_str, t_str));
            }
        }
    }

    let from = with_str_arg(args, 0, context, normalize_lexical);
    let to = with_str_arg(args, 1, context, normalize_lexical);
    Ok(compute(&from, &to))
}

fn path_is_absolute(_this: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    let res = with_str_arg(args, 0, context, is_absolute_path);
    Ok(JsValue::from(res))
}
