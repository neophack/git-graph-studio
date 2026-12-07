//! High-frequency Rust accelerators for extension workloads:
//! - `__ggsDiffLines(oldText, newText)`: Myers O(ND) line diff returning `[{ value, added?, removed?, count }]`
//! - `__ggsGlobMatch(pattern, path)`: zero-backtracking glob matcher (`*`, `**`, `?`, `[...]`, `{a,b}`)
//! - `__ggsParseSse(chunk)`: zero-copy Server-Sent Events (SSE) frame parser returning `[events[], remainder]`

use boa_engine::object::builtins::JsArray;
use boa_engine::{Context, JsArgs, JsObject, JsResult, JsValue};

use super::support::string_arg;
use crate::{key, text};

/* ---------- 1. Myers O(ND) Line Diff (`__ggsDiffLines`) ---------- */

#[derive(Clone, Copy, PartialEq, Eq)]
enum DiffOp {
    Equal,
    Insert,
    Delete,
}

fn myers_diff_lines<'a>(a: &[&'a str], b: &[&'a str]) -> Vec<(DiffOp, &'a str)> {
    let n = a.len();
    let m = b.len();
    if n == 0 {
        return b.iter().map(|&s| (DiffOp::Insert, s)).collect();
    }
    if m == 0 {
        return a.iter().map(|&s| (DiffOp::Delete, s)).collect();
    }
    // Strip common prefix and suffix for O(1) fast path on mostly-identical files.
    let mut prefix = 0usize;
    while prefix < n && prefix < m && a[prefix] == b[prefix] {
        prefix += 1;
    }
    let mut suffix = 0usize;
    while suffix < (n - prefix)
        && suffix < (m - prefix)
        && a[n - 1 - suffix] == b[m - 1 - suffix]
    {
        suffix += 1;
    }
    let a_mid = &a[prefix..n - suffix];
    let b_mid = &b[prefix..m - suffix];

    let mut out = Vec::with_capacity(n + m);
    for &line in &a[..prefix] {
        out.push((DiffOp::Equal, line));
    }

    let n2 = a_mid.len();
    let m2 = b_mid.len();
    if n2 == 0 {
        for &line in b_mid {
            out.push((DiffOp::Insert, line));
        }
    } else if m2 == 0 {
        for &line in a_mid {
            out.push((DiffOp::Delete, line));
        }
    } else {
        let max_d = n2 + m2;
        let offset = max_d as isize;
        let mut v = vec![0isize; 2 * max_d + 1];
        let mut trace: Vec<Vec<isize>> = Vec::new();
        let mut found_d = max_d;
        'outer: for d in 0..=max_d {
            trace.push(v.clone());
            let d_i = d as isize;
            let mut k = -d_i;
            while k <= d_i {
                let idx = (k + offset) as usize;
                let mut x = if k == -d_i
                    || (k != d_i && v[(k - 1 + offset) as usize] < v[(k + 1 + offset) as usize])
                {
                    v[(k + 1 + offset) as usize]
                } else {
                    v[(k - 1 + offset) as usize] + 1
                };
                let mut y = x - k;
                while (x as usize) < n2
                    && (y as usize) < m2
                    && a_mid[x as usize] == b_mid[y as usize]
                {
                    x += 1;
                    y += 1;
                }
                v[idx] = x;
                if (x as usize) >= n2 && (y as usize) >= m2 {
                    found_d = d;
                    break 'outer;
                }
                k += 2;
            }
        }
        // Backtrack
        let mut mid_ops = Vec::with_capacity(n2 + m2);
        let mut x = n2 as isize;
        let mut y = m2 as isize;
        for d in (1..=found_d).rev() {
            let v_prev = &trace[d];
            let k = x - y;
            let d_i = d as isize;
            let prev_k = if k == -d_i
                || (k != d_i
                    && v_prev[(k - 1 + offset) as usize] < v_prev[(k + 1 + offset) as usize])
            {
                k + 1
            } else {
                k - 1
            };
            let prev_x = v_prev[(prev_k + offset) as usize];
            let prev_y = prev_x - prev_k;
            while x > prev_x && y > prev_y {
                x -= 1;
                y -= 1;
                mid_ops.push((DiffOp::Equal, a_mid[x as usize]));
            }
            if x == prev_x {
                y -= 1;
                mid_ops.push((DiffOp::Insert, b_mid[y as usize]));
            } else {
                x -= 1;
                mid_ops.push((DiffOp::Delete, a_mid[x as usize]));
            }
        }
        while x > 0 && y > 0 {
            x -= 1;
            y -= 1;
            mid_ops.push((DiffOp::Equal, a_mid[x as usize]));
        }
        mid_ops.reverse();
        out.extend(mid_ops);
    }

    for &line in &a[n - suffix..] {
        out.push((DiffOp::Equal, line));
    }
    out
}

fn split_keep_newlines(s: &str) -> Vec<&str> {
    if s.is_empty() {
        return Vec::new();
    }
    let mut lines = Vec::new();
    let mut start = 0usize;
    for (idx, b) in s.bytes().enumerate() {
        if b == b'\n' {
            lines.push(&s[start..=idx]);
            start = idx + 1;
        }
    }
    if start < s.len() {
        lines.push(&s[start..]);
    }
    lines
}

/// `__ggsDiffLines(oldText, newText) -> Array<{ value, count, added?, removed? }>`
pub(super) fn diff_lines(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let old_s = string_arg(args, 0, context);
    let new_s = string_arg(args, 1, context);
    let old_lines = split_keep_newlines(&old_s);
    let new_lines = split_keep_newlines(&new_s);
    let ops = myers_diff_lines(&old_lines, &new_lines);
    let arr = JsArray::new(context);
    let mut i = 0;
    while i < ops.len() {
        let kind = ops[i].0;
        let mut combined = String::new();
        let mut count = 0u32;
        while i < ops.len() && ops[i].0 == kind {
            combined.push_str(ops[i].1);
            count += 1;
            i += 1;
        }
        let item = JsObject::with_object_proto(context.intrinsics());
        item.set(key("count"), JsValue::from(count), false, context)?;
        item.set(key("value"), text(combined), false, context)?;
        if kind == DiffOp::Insert {
            item.set(key("added"), JsValue::from(true), false, context)?;
        } else if kind == DiffOp::Delete {
            item.set(key("removed"), JsValue::from(true), false, context)?;
        }
        arr.push(item, context)?;
    }
    Ok(arr.into())
}

/* ---------- 2. Fast Glob Matcher (`__ggsGlobMatch`) ---------- */

fn expand_braces(pattern: &str) -> Vec<String> {
    let Some(open) = pattern.find('{') else {
        return vec![pattern.to_owned()];
    };
    let mut depth = 0usize;
    let mut close = None;
    for (i, ch) in pattern[open..].char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    close = Some(open + i);
                    break;
                }
            }
            _ => {}
        }
    }
    let Some(close) = close else {
        return vec![pattern.to_owned()];
    };
    let prefix = &pattern[..open];
    let inner = &pattern[open + 1..close];
    let suffix = &pattern[close + 1..];
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut d = 0usize;
    for (i, ch) in inner.char_indices() {
        match ch {
            '{' => d += 1,
            '}' => d = d.saturating_sub(1),
            ',' if d == 0 => {
                parts.push(&inner[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(&inner[start..]);
    let mut out = Vec::new();
    for part in parts {
        let candidate = format!("{prefix}{part}{suffix}");
        out.extend(expand_braces(&candidate));
    }
    out
}

fn glob_match_single(pat: &[u8], txt: &[u8]) -> bool {
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_pi: Option<usize> = None;
    let mut star_ti = 0usize;
    let mut star_cross_slash = false;

    while ti < txt.len() {
        if pi < pat.len() && pat[pi] == b'*' {
            let is_globstar = pi + 1 < pat.len() && pat[pi + 1] == b'*';
            if is_globstar {
                pi += 2;
                if pi < pat.len() && pat[pi] == b'/' {
                    // `**/` can match zero directories
                    if glob_match_single(&pat[pi + 1..], &txt[ti..]) {
                        return true;
                    }
                    pi -= 2;
                    star_pi = Some(pi + 2);
                    star_ti = ti;
                    star_cross_slash = true;
                    pi += 2;
                } else {
                    star_pi = Some(pi);
                    star_ti = ti;
                    star_cross_slash = true;
                }
            } else {
                pi += 1;
                star_pi = Some(pi);
                star_ti = ti;
                star_cross_slash = false;
            }
        } else if pi < pat.len() && pat[pi] == b'?' && txt[ti] != b'/' {
            pi += 1;
            ti += 1;
        } else if pi < pat.len() && pat[pi] == b'[' {
            if let Some(close_rel) = pat[pi + 1..].iter().position(|&b| b == b']') {
                let class = &pat[pi + 1..pi + 1 + close_rel];
                let negate = class.first() == Some(&b'!') || class.first() == Some(&b'^');
                let body = if negate { &class[1..] } else { class };
                let ch = txt[ti];
                let mut matched = false;
                let mut ci = 0;
                while ci < body.len() {
                    if ci + 2 < body.len() && body[ci + 1] == b'-' {
                        if ch >= body[ci] && ch <= body[ci + 2] {
                            matched = true;
                        }
                        ci += 3;
                    } else {
                        if ch == body[ci] {
                            matched = true;
                        }
                        ci += 1;
                    }
                }
                if ch != b'/' && (matched ^ negate) {
                    pi += close_rel + 2;
                    ti += 1;
                    continue;
                }
            }
            if let Some(sp) = star_pi {
                if !star_cross_slash && txt[star_ti] == b'/' {
                    return false;
                }
                star_ti += 1;
                ti = star_ti;
                pi = sp;
            } else {
                return false;
            }
        } else if pi < pat.len() && pat[pi] == txt[ti] {
            pi += 1;
            ti += 1;
        } else if let Some(sp) = star_pi {
            if !star_cross_slash && txt[star_ti] == b'/' {
                return false;
            }
            star_ti += 1;
            ti = star_ti;
            pi = sp;
        } else {
            return false;
        }
    }
    while pi < pat.len() && pat[pi] == b'*' {
        pi += 1;
    }
    pi == pat.len()
}

/// `__ggsGlobMatch(pattern, path) -> boolean`
pub(super) fn glob_match(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let raw_pat = string_arg(args, 0, context);
    let path = string_arg(args, 1, context).replace('\\', "/");
    let (negated, pat) = if let Some(rest) = raw_pat.strip_prefix('!') {
        (true, rest)
    } else {
        (false, raw_pat.as_str())
    };
    let expanded = expand_braces(&pat.replace('\\', "/"));
    let matched = expanded
        .iter()
        .any(|p| glob_match_single(p.as_bytes(), path.as_bytes()));
    Ok(JsValue::from(matched ^ negated))
}

/* ---------- 3. Zero-Copy SSE Frame Parser (`__ggsParseSse`) ---------- */

/// `__ggsParseSse(buffer) -> [events[], remainder]`
/// Parses Server-Sent Events frames (`event:`, `data:`, `id:`, `retry:`) in a single Rust
/// pass over `\n\n` / `\r\n\r\n` boundaries.
pub(super) fn parse_sse(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    // GGS-patch (2026-12-07): scan the string's own code units. The old path converted
    // every chunk to a UTF-8 `String` first (`to_std_string_escaped`), and a multi-mega-
    // byte Latin-1 SSE stream paid the whole transcoding before a byte of parsing ran.
    let input = args.get_or_undefined(0).to_string(context)?;
    let owned_utf8: Option<Vec<u8>> = match input.as_str().variant() {
        boa_engine::string::JsStrVariant::Latin1(_) => None,
        _ => Some(input.to_std_string_escaped().into_bytes()),
    };
    let bytes: &[u8] = match (&owned_utf8, input.as_str().variant()) {
        (None, boa_engine::string::JsStrVariant::Latin1(raw)) => raw,
        (Some(converted), _) => converted.as_slice(),
        (None, _) => unreachable!("stored the conversion above"),
    };

    // A field's value as a `JsString` from the stream's own bytes (Latin-1 passes
    // through 1:1; ASCII is identical in both encodings).
    let unit_string = |slice: &[u8]| -> boa_engine::JsString {
        match std::str::from_utf8(slice) {
            Ok(s) => boa_engine::JsString::from(s),
            Err(_) => boa_engine::JsString::from(boa_engine::string::JsStr::latin1(slice)),
        }
    };

    let events = JsArray::new(context);
    let mut frame_start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        let sep_len = if i + 1 < bytes.len() && bytes[i] == b'\n' && bytes[i + 1] == b'\n' {
            2
        } else if i + 3 < bytes.len()
            && bytes[i] == b'\r'
            && bytes[i + 1] == b'\n'
            && bytes[i + 2] == b'\r'
            && bytes[i + 3] == b'\n'
        {
            4
        } else {
            0
        };
        if sep_len > 0 {
            let block = &bytes[frame_start..i];
            let mut event_name: Option<boa_engine::JsString> = None;
            let mut id: Option<boa_engine::JsString> = None;
            let mut retry: Option<i64> = None;
            let mut data_lines: Vec<&[u8]> = Vec::new();
            for raw_line in block.split(|&b| b == b'\n') {
                let line = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);
                if line.is_empty() || line.first() == Some(&b':') {
                    continue;
                }
                let (field, val) = match line.iter().position(|&b| b == b':') {
                    Some(colon) => {
                        let v = &line[colon + 1..];
                        (&line[..colon], v.strip_prefix(b" ").unwrap_or(v))
                    }
                    None => (line, &[] as &[u8]),
                };
                match field {
                    b"data" => data_lines.push(val),
                    b"event" => event_name = Some(unit_string(val)),
                    b"id" => id = Some(unit_string(val)),
                    b"retry" => {
                        if let Ok(text) = std::str::from_utf8(val) {
                            if let Ok(ms) = text.parse::<i64>() {
                                retry = Some(ms);
                            }
                        }
                    }
                    _ => {}
                }
            }
            if !data_lines.is_empty() || event_name.is_some() || id.is_some() {
                let ev = JsObject::with_object_proto(context.intrinsics());
                ev.set(
                    key("event"),
                    JsValue::from(
                        event_name.unwrap_or_else(|| boa_engine::JsString::from("message")),
                    ),
                    false,
                    context,
                )?;
                let mut joined = Vec::with_capacity(bytes.len());
                for (n, line) in data_lines.iter().enumerate() {
                    if n > 0 {
                        joined.push(b'\n');
                    }
                    joined.extend_from_slice(line);
                }
                ev.set(key("data"), JsValue::from(unit_string(&joined)), false, context)?;
                if let Some(id_val) = id {
                    ev.set(key("id"), JsValue::from(id_val), false, context)?;
                }
                if let Some(r_val) = retry {
                    ev.set(key("retry"), JsValue::from(r_val as f64), false, context)?;
                }
                events.push(ev, context)?;
            }
            i += sep_len;
            frame_start = i;
            continue;
        }
        i += 1;
    }
    let out = JsArray::new(context);
    out.push(events, context)?;
    out.push(JsValue::from(unit_string(&bytes[frame_start..])), context)?;
    Ok(out.into())
}
