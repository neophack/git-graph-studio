//! Native Rust `URL` and `URLSearchParams` classes for `ggs-node`.
//!
//! Avoids per-instance JS property insertions, shape transitions, and closure allocations:
//! `new URL(input)` parses ASCII `http:`/`https:` URLs in a single linear pass into a
//! single `NativeUrl` object, lazily materializing `JsString` values on property access
//! and scanning query parameters directly over bytes in `URLSearchParams.prototype.get`.

use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;

use boa_engine::class::{Class, ClassBuilder};
use boa_engine::object::builtins::JsArray;
use boa_engine::property::Attribute;
use boa_engine::string::{JsStr, JsStrVariant};
use boa_engine::{
    Context, Finalize, JsArgs, JsData, JsNativeError, JsObject, JsResult, JsString, JsSymbol,
    JsValue, NativeFunction, Trace,
};

use crate::builtins::support::error;

#[inline]
fn js_str_from_str(s: &str) -> JsString {
    if s.is_ascii() {
        JsString::from(JsStr::latin1(s.as_bytes()))
    } else {
        JsString::from(s)
    }
}

#[inline]
fn js_val_from_str(s: &str) -> JsValue {
    JsValue::from(js_str_from_str(s))
}

#[derive(Debug, Clone)]
struct UrlState {
    /// Original or owned backing string for slice ranges (fast path).
    raw: String,
    protocol_r: Range<usize>,
    username_r: Range<usize>,
    password_r: Range<usize>,
    host_r: Range<usize>,
    hostname_r: Range<usize>,
    port_r: Range<usize>,
    pathname_r: Range<usize>,
    search_r: Range<usize>,
    hash_r: Range<usize>,
    has_authority: bool,
    /// Optional mutated field overrides (only allocated if a setter is called).
    overrides: Option<Box<UrlOverrides>>,
    /// Lazily materialized search params pairs when mutated/iterated.
    pairs: Option<Vec<(String, String)>>,
}

#[derive(Debug, Clone, Default)]
struct UrlOverrides {
    protocol: Option<String>,
    username: Option<String>,
    password: Option<String>,
    host: Option<String>,
    hostname: Option<String>,
    port: Option<String>,
    pathname: Option<String>,
    search: Option<String>,
    hash: Option<String>,
}

impl UrlState {
    #[inline]
    fn protocol(&self) -> &str {
        self.overrides
            .as_ref()
            .and_then(|o| o.protocol.as_deref())
            .unwrap_or(&self.raw[self.protocol_r.clone()])
    }
    #[inline]
    fn username(&self) -> &str {
        self.overrides
            .as_ref()
            .and_then(|o| o.username.as_deref())
            .unwrap_or(&self.raw[self.username_r.clone()])
    }
    #[inline]
    fn password(&self) -> &str {
        self.overrides
            .as_ref()
            .and_then(|o| o.password.as_deref())
            .unwrap_or(&self.raw[self.password_r.clone()])
    }
    #[inline]
    fn host(&self) -> &str {
        self.overrides
            .as_ref()
            .and_then(|o| o.host.as_deref())
            .unwrap_or(&self.raw[self.host_r.clone()])
    }
    #[inline]
    fn hostname(&self) -> &str {
        self.overrides
            .as_ref()
            .and_then(|o| o.hostname.as_deref())
            .unwrap_or(&self.raw[self.hostname_r.clone()])
    }
    #[inline]
    fn port(&self) -> &str {
        self.overrides
            .as_ref()
            .and_then(|o| o.port.as_deref())
            .unwrap_or(&self.raw[self.port_r.clone()])
    }
    #[inline]
    fn pathname(&self) -> &str {
        self.overrides
            .as_ref()
            .and_then(|o| o.pathname.as_deref())
            .unwrap_or(&self.raw[self.pathname_r.clone()])
    }
    #[inline]
    fn search(&self) -> &str {
        self.overrides
            .as_ref()
            .and_then(|o| o.search.as_deref())
            .unwrap_or(&self.raw[self.search_r.clone()])
    }
    #[inline]
    fn hash(&self) -> &str {
        self.overrides
            .as_ref()
            .and_then(|o| o.hash.as_deref())
            .unwrap_or(&self.raw[self.hash_r.clone()])
    }

    fn overrides_mut(&mut self) -> &mut UrlOverrides {
        self.overrides
            .get_or_insert_with(|| Box::new(UrlOverrides::default()))
    }

    fn to_href(&self) -> String {
        let proto = self.protocol();
        let host = self.host();
        let user = self.username();
        let pass = self.password();
        let path = self.pathname();
        let search = self.search();
        let hash = self.hash();
        let mut out = String::with_capacity(
            proto.len() + host.len() + user.len() + pass.len() + path.len() + search.len() + hash.len() + 6,
        );
        out.push_str(proto);
        if !host.is_empty() || self.has_authority {
            out.push_str("//");
            if !user.is_empty() || !pass.is_empty() {
                out.push_str(user);
                if !pass.is_empty() {
                    out.push(':');
                    out.push_str(pass);
                }
                out.push('@');
            }
            out.push_str(host);
        }
        out.push_str(path);
        out.push_str(search);
        out.push_str(hash);
        out
    }

    fn ensure_pairs(&mut self) -> &mut Vec<(String, String)> {
        if self.pairs.is_none() {
            let q = self.search().strip_prefix('?').unwrap_or(self.search());
            self.pairs = Some(parse_query_pairs(q));
        }
        self.pairs.as_mut().unwrap()
    }

    fn sync_search_from_pairs(&mut self) {
        if let Some(ref pairs) = self.pairs {
            let serialized = serialize_query_pairs(pairs);
            let s = if serialized.is_empty() {
                String::new()
            } else {
                format!("?{serialized}")
            };
            self.overrides_mut().search = Some(s);
        }
    }
}

/// Fast ASCII parser for `http://` and `https://` URLs with no base.
/// Returns `None` if anything needs full WHATWG `url::Url` parsing (e.g., non-ASCII,
/// uppercase scheme/host, dot segments `/./` or `/../`, default ports, IPv6, control chars).
fn try_parse_fast_http(input: &str) -> Option<UrlState> {
    let b = input.as_bytes();
    let (scheme_end, default_port): (usize, &[u8]) = if b.starts_with(b"https://") {
        (6, b"443")
    } else if b.starts_with(b"http://") {
        (5, b"80")
    } else {
        return None;
    };
    // Verify pure printable ASCII with no spaces, backslashes, or non-ASCII.
    for &c in b {
        if c <= 0x20 || c >= 0x7F || c == b'\\' {
            return None;
        }
    }
    let auth_start = scheme_end + 2;
    let mut i = auth_start;
    let mut at_pos: Option<usize> = None;
    while i < b.len() {
        match b[i] {
            b'/' | b'?' | b'#' => break,
            b'@' => at_pos = Some(i),
            b'[' => return None, // IPv6 -> fallback
            _ => {}
        }
        i += 1;
    }
    let auth_end = i;
    if auth_end == auth_start {
        return None;
    }
    let (user_r, pass_r, host_start) = if let Some(at) = at_pos {
        let userinfo = &b[auth_start..at];
        if let Some(colon) = userinfo.iter().position(|&c| c == b':') {
            (auth_start..auth_start + colon, auth_start + colon + 1..at, at + 1)
        } else {
            (auth_start..at, 0..0, at + 1)
        }
    } else {
        (0..0, 0..0, auth_start)
    };
    if host_start >= auth_end {
        return None;
    }
    let host_bytes = &b[host_start..auth_end];
    // Reject uppercase host characters so normalization falls back to `url::Url`.
    for &c in host_bytes {
        if c.is_ascii_uppercase() {
            return None;
        }
    }
    let (hostname_r, port_r, host_r) =
        if let Some(colon) = host_bytes.iter().rposition(|&c| c == b':') {
            let port_bytes = &host_bytes[colon + 1..];
            if port_bytes.is_empty()
                || !port_bytes.iter().all(|c| c.is_ascii_digit())
                || port_bytes == default_port
                || port_bytes.starts_with(b"0")
            {
                return None;
            }
            (
                host_start..host_start + colon,
                host_start + colon + 1..auth_end,
                host_start..auth_end,
            )
        } else {
            (host_start..auth_end, 0..0, host_start..auth_end)
        };
    if hostname_r.is_empty() {
        return None;
    }

    // Parse path, query, hash
    let path_start = auth_end;
    let mut path_end = path_start;
    while path_end < b.len() && b[path_end] != b'?' && b[path_end] != b'#' {
        if b[path_end] == b'.' && path_end > path_start && b[path_end - 1] == b'/' {
            // Possible `/./` or `/../` -> fallback to WHATWG parser.
            return None;
        }
        path_end += 1;
    }
    // Empty pathname on http/https must become "/"; fallback or handle cleanly.
    if path_start == path_end {
        return None;
    }

    let (search_r, after_search) = if path_end < b.len() && b[path_end] == b'?' {
        let mut q_end = path_end + 1;
        while q_end < b.len() && b[q_end] != b'#' {
            q_end += 1;
        }
        if q_end == path_end + 1 {
            // Bare "?" normalizes to ""
            (0..0, q_end)
        } else {
            (path_end..q_end, q_end)
        }
    } else {
        (0..0, path_end)
    };

    let hash_r = if after_search < b.len() && b[after_search] == b'#' {
        if after_search + 1 == b.len() {
            0..0
        } else {
            after_search..b.len()
        }
    } else {
        0..0
    };

    Some(UrlState {
        raw: input.to_owned(),
        protocol_r: 0..scheme_end,
        username_r: user_r,
        password_r: pass_r,
        host_r,
        hostname_r,
        port_r,
        pathname_r: path_start..path_end,
        search_r,
        hash_r,
        has_authority: true,
        overrides: None,
        pairs: None,
    })
}

fn parse_url_full(input: &str, base: Option<&str>) -> JsResult<UrlState> {
    if base.is_none() {
        if let Some(fast) = try_parse_fast_http(input) {
            return Ok(fast);
        }
    }
    let parsed = match base {
        Some(b) => {
            let base_url = ::url::Url::parse(b).map_err(|_| {
                JsNativeError::typ().with_message(format!("Invalid base URL: {b}"))
            })?;
            base_url.join(input).map_err(|_| {
                JsNativeError::typ().with_message(format!("Invalid URL: {input}"))
            })?
        }
        None => ::url::Url::parse(input).map_err(|_| {
            JsNativeError::typ().with_message(format!("Invalid URL: {input}"))
        })?,
    };

    let protocol = format!("{}:", parsed.scheme());
    let username = parsed.username().to_owned();
    let password = parsed.password().unwrap_or("").to_owned();
    let hostname = parsed.host_str().unwrap_or("").to_owned();
    let port = parsed.port().map(|p| p.to_string()).unwrap_or_default();
    let host = if port.is_empty() {
        hostname.clone()
    } else {
        format!("{hostname}:{port}")
    };
    let pathname = parsed.path().to_owned();
    let search = match parsed.query() {
        Some(q) if !q.is_empty() => format!("?{q}"),
        _ => String::new(),
    };
    let hash = match parsed.fragment() {
        Some(f) if !f.is_empty() => format!("#{f}"),
        _ => String::new(),
    };
    let has_authority = parsed.has_authority();

    Ok(UrlState {
        raw: String::new(),
        protocol_r: 0..0,
        username_r: 0..0,
        password_r: 0..0,
        host_r: 0..0,
        hostname_r: 0..0,
        port_r: 0..0,
        pathname_r: 0..0,
        search_r: 0..0,
        hash_r: 0..0,
        has_authority,
        overrides: Some(Box::new(UrlOverrides {
            protocol: Some(protocol),
            username: Some(username),
            password: Some(password),
            host: Some(host),
            hostname: Some(hostname),
            port: Some(port),
            pathname: Some(pathname),
            search: Some(search),
            hash: Some(hash),
        })),
        pairs: None,
    })
}

fn decode_form_bytes(bytes: &[u8]) -> String {
    if !bytes.iter().any(|&b| b == b'+' || b == b'%') {
        return String::from_utf8_lossy(bytes).into_owned();
    }
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                let hi = (bytes[i + 1] as char).to_digit(16);
                let lo = (bytes[i + 2] as char).to_digit(16);
                if let (Some(h), Some(l)) = (hi, lo) {
                    out.push(((h << 4) | l) as u8);
                    i += 3;
                } else {
                    out.push(b'%');
                    i += 1;
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn encode_form_component(s: &str, out: &mut String) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for &b in s.as_bytes() {
        match b {
            b' ' => out.push('+'),
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'*' | b'-' | b'.' | b'_' => {
                out.push(b as char)
            }
            _ => {
                out.push('%');
                out.push(HEX[(b >> 4) as usize] as char);
                out.push(HEX[(b & 0x0F) as usize] as char);
            }
        }
    }
}

fn parse_query_pairs(raw: &str) -> Vec<(String, String)> {
    let q = raw.strip_prefix('?').unwrap_or(raw);
    if q.is_empty() {
        return Vec::new();
    }
    let mut pairs = Vec::new();
    for part in q.as_bytes().split(|&b| b == b'&') {
        if part.is_empty() {
            continue;
        }
        let (k, v) = match part.iter().position(|&b| b == b'=') {
            Some(eq) => (&part[..eq], &part[eq + 1..]),
            None => (part, &[][..]),
        };
        pairs.push((decode_form_bytes(k), decode_form_bytes(v)));
    }
    pairs
}

fn serialize_query_pairs(pairs: &[(String, String)]) -> String {
    let mut out = String::new();
    for (i, (k, v)) in pairs.iter().enumerate() {
        if i > 0 {
            out.push('&');
        }
        encode_form_component(k, &mut out);
        out.push('=');
        encode_form_component(v, &mut out);
    }
    out
}

/// Zero-allocation lookup of the first matching query parameter in raw query bytes.
#[inline]
fn query_get_raw_bytes(raw: &[u8], key: &[u8]) -> Option<JsValue> {
    let q = raw.strip_prefix(b"?").unwrap_or(raw);
    if q.is_empty() {
        return None;
    }
    let key_needs_decode = key.iter().any(|&b| b == b' ' || b == b'+' || b == b'%');
    let mut start = 0;
    while start < q.len() {
        let end = q[start..]
            .iter()
            .position(|&b| b == b'&')
            .map_or(q.len(), |p| start + p);
        let pair = &q[start..end];
        if !pair.is_empty() {
            let (k, v) = match pair.iter().position(|&b| b == b'=') {
                Some(eq) => (&pair[..eq], &pair[eq + 1..]),
                None => (pair, &[][..]),
            };
            let matched = if !key_needs_decode && !k.iter().any(|&b| b == b'+' || b == b'%') {
                k == key
            } else {
                decode_form_bytes(k).as_bytes() == key
            };
            if matched {
                if !v.iter().any(|&b| b == b'+' || b == b'%') && v.is_ascii() {
                    return Some(JsValue::from(JsString::from(JsStr::latin1(v))));
                }
                let decoded = decode_form_bytes(v);
                return Some(js_val_from_str(&decoded));
            }
        }
        start = end + 1;
    }
    None
}

/* ---------- NativeUrlSearchParams ---------- */

enum ParamsBacking {
    Linked(Rc<RefCell<UrlState>>),
    Standalone(RefCell<StandaloneParams>),
}

struct StandaloneParams {
    raw: Option<String>,
    pairs: Option<Vec<(String, String)>>,
}

impl StandaloneParams {
    fn ensure_pairs(&mut self) -> &mut Vec<(String, String)> {
        if self.pairs.is_none() {
            let raw = self.raw.take().unwrap_or_default();
            self.pairs = Some(parse_query_pairs(&raw));
        }
        self.pairs.as_mut().unwrap()
    }
}

#[derive(Trace, Finalize, JsData)]
pub struct NativeUrlSearchParams {
    #[unsafe_ignore_trace]
    backing: ParamsBacking,
}

impl NativeUrlSearchParams {
    fn linked(state: Rc<RefCell<UrlState>>) -> Self {
        Self {
            backing: ParamsBacking::Linked(state),
        }
    }

    fn from_this<'a>(this: &'a JsValue) -> JsResult<boa_engine::object::JsObject> {
        this.as_object()
            .filter(|o| o.is::<Self>())
            .ok_or_else(|| JsNativeError::typ().with_message("Illegal invocation on URLSearchParams").into())
    }

    fn get(this: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
        let obj = Self::from_this(this)?;
        let key_val = args.get_or_undefined(0);
        let key_js = match key_val.as_string() {
            Some(s) => s,
            None => key_val.to_string(context)?,
        };
        let sp = obj.downcast_ref::<Self>().unwrap();
        match &sp.backing {
            ParamsBacking::Linked(state) => {
                let st = state.borrow();
                if let Some(ref pairs) = st.pairs {
                    let key_s = key_js.to_std_string_escaped();
                    for (k, v) in pairs {
                        if k == &key_s {
                            return Ok(js_val_from_str(v));
                        }
                    }
                    return Ok(JsValue::null());
                }
                let raw = st.search().as_bytes();
                if let JsStrVariant::Latin1(kb) = key_js.as_str().variant() {
                    if kb.is_ascii() {
                        return Ok(query_get_raw_bytes(raw, kb).unwrap_or(JsValue::null()));
                    }
                }
                let key_s = key_js.to_std_string_escaped();
                Ok(query_get_raw_bytes(raw, key_s.as_bytes()).unwrap_or(JsValue::null()))
            }
            ParamsBacking::Standalone(cell) => {
                let st = cell.borrow();
                if let Some(ref pairs) = st.pairs {
                    let key_s = key_js.to_std_string_escaped();
                    for (k, v) in pairs {
                        if k == &key_s {
                            return Ok(js_val_from_str(v));
                        }
                    }
                    return Ok(JsValue::null());
                }
                if let Some(ref raw) = st.raw {
                    if let JsStrVariant::Latin1(kb) = key_js.as_str().variant() {
                        if kb.is_ascii() {
                            return Ok(query_get_raw_bytes(raw.as_bytes(), kb).unwrap_or(JsValue::null()));
                        }
                    }
                    let key_s = key_js.to_std_string_escaped();
                    return Ok(query_get_raw_bytes(raw.as_bytes(), key_s.as_bytes()).unwrap_or(JsValue::null()));
                }
                Ok(JsValue::null())
            }
        }
    }

    fn has(this: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
        let obj = Self::from_this(this)?;
        let key_s = args.get_or_undefined(0).to_string(context)?.to_std_string_escaped();
        let val_arg = args.get_or_undefined(1);
        let val_filter = if val_arg.is_undefined() {
            None
        } else {
            Some(val_arg.to_string(context)?.to_std_string_escaped())
        };
        let sp = obj.downcast_ref::<Self>().unwrap();
        let found = match &sp.backing {
            ParamsBacking::Linked(state) => {
                let mut st = state.borrow_mut();
                if val_filter.is_none() && st.pairs.is_none() {
                    query_get_raw_bytes(st.search().as_bytes(), key_s.as_bytes()).is_some()
                } else {
                    let pairs = st.ensure_pairs();
                    match val_filter {
                        None => pairs.iter().any(|(k, _)| k == &key_s),
                        Some(ref vf) => pairs.iter().any(|(k, v)| k == &key_s && v == vf),
                    }
                }
            }
            ParamsBacking::Standalone(cell) => {
                let mut st = cell.borrow_mut();
                if val_filter.is_none() && st.pairs.is_none() {
                    st.raw
                        .as_deref()
                        .is_some_and(|r| query_get_raw_bytes(r.as_bytes(), key_s.as_bytes()).is_some())
                } else {
                    let pairs = st.ensure_pairs();
                    match val_filter {
                        None => pairs.iter().any(|(k, _)| k == &key_s),
                        Some(ref vf) => pairs.iter().any(|(k, v)| k == &key_s && v == vf),
                    }
                }
            }
        };
        Ok(JsValue::from(found))
    }

    fn get_all(this: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
        let obj = Self::from_this(this)?;
        let key_s = args.get_or_undefined(0).to_string(context)?.to_std_string_escaped();
        let sp = obj.downcast_ref::<Self>().unwrap();
        let vals: Vec<JsValue> = match &sp.backing {
            ParamsBacking::Linked(state) => {
                let mut st = state.borrow_mut();
                st.ensure_pairs()
                    .iter()
                    .filter(|(k, _)| k == &key_s)
                    .map(|(_, v)| js_val_from_str(v))
                    .collect()
            }
            ParamsBacking::Standalone(cell) => {
                let mut st = cell.borrow_mut();
                st.ensure_pairs()
                    .iter()
                    .filter(|(k, _)| k == &key_s)
                    .map(|(_, v)| js_val_from_str(v))
                    .collect()
            }
        };
        Ok(JsArray::from_iter(vals, context).into())
    }

    fn append(this: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
        let obj = Self::from_this(this)?;
        let k = args.get_or_undefined(0).to_string(context)?.to_std_string_escaped();
        let v = args.get_or_undefined(1).to_string(context)?.to_std_string_escaped();
        let sp = obj.downcast_ref::<Self>().unwrap();
        match &sp.backing {
            ParamsBacking::Linked(state) => {
                let mut st = state.borrow_mut();
                st.ensure_pairs().push((k, v));
                st.sync_search_from_pairs();
            }
            ParamsBacking::Standalone(cell) => {
                cell.borrow_mut().ensure_pairs().push((k, v));
            }
        }
        Ok(JsValue::undefined())
    }

    fn set(this: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
        let obj = Self::from_this(this)?;
        let k = args.get_or_undefined(0).to_string(context)?.to_std_string_escaped();
        let v = args.get_or_undefined(1).to_string(context)?.to_std_string_escaped();
        let apply = |pairs: &mut Vec<(String, String)>| {
            let mut replaced = false;
            pairs.retain_mut(|(pk, pv)| {
                if pk == &k {
                    if !replaced {
                        *pv = v.clone();
                        replaced = true;
                        true
                    } else {
                        false
                    }
                } else {
                    true
                }
            });
            if !replaced {
                pairs.push((k, v));
            }
        };
        let sp = obj.downcast_ref::<Self>().unwrap();
        match &sp.backing {
            ParamsBacking::Linked(state) => {
                let mut st = state.borrow_mut();
                apply(st.ensure_pairs());
                st.sync_search_from_pairs();
            }
            ParamsBacking::Standalone(cell) => {
                apply(cell.borrow_mut().ensure_pairs());
            }
        }
        Ok(JsValue::undefined())
    }

    fn delete(this: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
        let obj = Self::from_this(this)?;
        let k = args.get_or_undefined(0).to_string(context)?.to_std_string_escaped();
        let val_arg = args.get_or_undefined(1);
        let vf = if val_arg.is_undefined() {
            None
        } else {
            Some(val_arg.to_string(context)?.to_std_string_escaped())
        };
        let apply = |pairs: &mut Vec<(String, String)>| match &vf {
            None => pairs.retain(|(pk, _)| pk != &k),
            Some(v) => pairs.retain(|(pk, pv)| pk != &k || pv != v),
        };
        let sp = obj.downcast_ref::<Self>().unwrap();
        match &sp.backing {
            ParamsBacking::Linked(state) => {
                let mut st = state.borrow_mut();
                apply(st.ensure_pairs());
                st.sync_search_from_pairs();
            }
            ParamsBacking::Standalone(cell) => {
                apply(cell.borrow_mut().ensure_pairs());
            }
        }
        Ok(JsValue::undefined())
    }

    fn sort(this: &JsValue, _args: &[JsValue], _context: &mut Context) -> JsResult<JsValue> {
        let obj = Self::from_this(this)?;
        let sp = obj.downcast_ref::<Self>().unwrap();
        match &sp.backing {
            ParamsBacking::Linked(state) => {
                let mut st = state.borrow_mut();
                st.ensure_pairs().sort_by(|a, b| a.0.cmp(&b.0));
                st.sync_search_from_pairs();
            }
            ParamsBacking::Standalone(cell) => {
                cell.borrow_mut().ensure_pairs().sort_by(|a, b| a.0.cmp(&b.0));
            }
        }
        Ok(JsValue::undefined())
    }

    fn size(this: &JsValue, _args: &[JsValue], _context: &mut Context) -> JsResult<JsValue> {
        let obj = Self::from_this(this)?;
        let sp = obj.downcast_ref::<Self>().unwrap();
        let len = match &sp.backing {
            ParamsBacking::Linked(state) => state.borrow_mut().ensure_pairs().len(),
            ParamsBacking::Standalone(cell) => cell.borrow_mut().ensure_pairs().len(),
        };
        Ok(JsValue::from(len as i32))
    }

    fn to_string_js(this: &JsValue, _args: &[JsValue], _context: &mut Context) -> JsResult<JsValue> {
        let obj = Self::from_this(this)?;
        let sp = obj.downcast_ref::<Self>().unwrap();
        let s = match &sp.backing {
            ParamsBacking::Linked(state) => {
                let mut st = state.borrow_mut();
                serialize_query_pairs(st.ensure_pairs())
            }
            ParamsBacking::Standalone(cell) => {
                let mut st = cell.borrow_mut();
                serialize_query_pairs(st.ensure_pairs())
            }
        };
        Ok(js_val_from_str(&s))
    }

    fn snapshot_pairs(obj: &JsObject) -> Vec<(String, String)> {
        let sp = obj.downcast_ref::<Self>().unwrap();
        match &sp.backing {
            ParamsBacking::Linked(state) => state.borrow_mut().ensure_pairs().clone(),
            ParamsBacking::Standalone(cell) => cell.borrow_mut().ensure_pairs().clone(),
        }
    }

    fn entries(this: &JsValue, _args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
        let obj = Self::from_this(this)?;
        let pairs = Self::snapshot_pairs(&obj);
        let items: Vec<JsValue> = pairs
            .into_iter()
            .map(|(k, v)| {
                JsArray::from_iter([js_val_from_str(&k), js_val_from_str(&v)], context).into()
            })
            .collect();
        let arr = JsArray::from_iter(items, context);
        let iter_fn = arr.get(JsSymbol::iterator(), context)?;
        iter_fn
            .as_callable()
            .ok_or_else(|| error("Array iterator missing"))?
            .call(&arr.into(), &[], context)
    }

    fn keys(this: &JsValue, _args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
        let obj = Self::from_this(this)?;
        let pairs = Self::snapshot_pairs(&obj);
        let arr = JsArray::from_iter(pairs.into_iter().map(|(k, _)| js_val_from_str(&k)), context);
        let iter_fn = arr.get(JsSymbol::iterator(), context)?;
        iter_fn
            .as_callable()
            .ok_or_else(|| error("Array iterator missing"))?
            .call(&arr.into(), &[], context)
    }

    fn values(this: &JsValue, _args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
        let obj = Self::from_this(this)?;
        let pairs = Self::snapshot_pairs(&obj);
        let arr = JsArray::from_iter(pairs.into_iter().map(|(_, v)| js_val_from_str(&v)), context);
        let iter_fn = arr.get(JsSymbol::iterator(), context)?;
        iter_fn
            .as_callable()
            .ok_or_else(|| error("Array iterator missing"))?
            .call(&arr.into(), &[], context)
    }

    fn for_each(this: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
        let obj = Self::from_this(this)?;
        let Some(cb) = args.get_or_undefined(0).as_callable() else {
            return Err(JsNativeError::typ()
                .with_message("URLSearchParams.forEach callback must be a function")
                .into());
        };
        let this_arg = args.get_or_undefined(1).clone();
        let pairs = Self::snapshot_pairs(&obj);
        for (k, v) in pairs {
            cb.call(&this_arg, &[js_val_from_str(&v), js_val_from_str(&k), this.clone()], context)?;
        }
        Ok(JsValue::undefined())
    }
}

impl Class for NativeUrlSearchParams {
    const NAME: &'static str = "URLSearchParams";
    const LENGTH: usize = 0;

    fn data_constructor(
        _new_target: &JsValue,
        args: &[JsValue],
        context: &mut Context,
    ) -> JsResult<Self> {
        let init = args.get_or_undefined(0);
        if init.is_undefined() || init.is_null() {
            return Ok(Self {
                backing: ParamsBacking::Standalone(RefCell::new(StandaloneParams {
                    raw: None,
                    pairs: Some(Vec::new()),
                })),
            });
        }
        if let Some(s) = init.as_string() {
            let text = s.to_std_string_escaped();
            if text.is_empty() {
                return Ok(Self {
                    backing: ParamsBacking::Standalone(RefCell::new(StandaloneParams {
                        raw: None,
                        pairs: Some(Vec::new()),
                    })),
                });
            }
            let stripped = text.strip_prefix('?').unwrap_or(&text).to_owned();
            return Ok(Self {
                backing: ParamsBacking::Standalone(RefCell::new(StandaloneParams {
                    raw: Some(stripped),
                    pairs: None,
                })),
            });
        }
        if let Some(obj) = init.as_object() {
            if obj.is::<Self>() {
                let pairs = Self::snapshot_pairs(&obj);
                return Ok(Self {
                    backing: ParamsBacking::Standalone(RefCell::new(StandaloneParams {
                        raw: None,
                        pairs: Some(pairs),
                    })),
                });
            }
            // Check iterable vs record object
            let iter_sym = JsSymbol::iterator();
            let iter_method = obj.get(iter_sym.clone(), context)?;
            if let Some(iter_fn) = iter_method.as_callable() {
                let iter_obj = iter_fn.call(init, &[], context)?;
                let Some(iter_o) = iter_obj.as_object() else {
                    return Err(JsNativeError::typ().with_message("Iterator is not an object").into());
                };
                let next_fn = iter_o
                    .get(JsString::from("next"), context)?
                    .as_callable()
                    .ok_or_else(|| JsNativeError::typ().with_message("Iterator missing next()"))?;
                let mut pairs = Vec::new();
                loop {
                    let step = next_fn.call(&iter_obj, &[], context)?;
                    let Some(step_o) = step.as_object() else { break };
                    if step_o.get(JsString::from("done"), context)?.to_boolean() {
                        break;
                    }
                    let entry = step_o.get(JsString::from("value"), context)?;
                    let Some(entry_o) = entry.as_object() else {
                        return Err(JsNativeError::typ()
                            .with_message("URLSearchParams: each sequence entry must have 2 elements")
                            .into());
                    };
                    let e_iter_fn = entry_o
                        .get(iter_sym.clone(), context)?
                        .as_callable()
                        .ok_or_else(|| {
                            JsNativeError::typ()
                                .with_message("URLSearchParams: each sequence entry must be iterable")
                        })?;
                    let e_iter = e_iter_fn.call(&entry, &[], context)?;
                    let Some(e_iter_o) = e_iter.as_object() else {
                        return Err(JsNativeError::typ()
                            .with_message("URLSearchParams: each sequence entry must have 2 elements")
                            .into());
                    };
                    let e_next = e_iter_o
                        .get(JsString::from("next"), context)?
                        .as_callable()
                        .ok_or_else(|| JsNativeError::typ().with_message("Iterator missing next()"))?;
                    let mut elems = Vec::with_capacity(2);
                    loop {
                        let s = e_next.call(&e_iter, &[], context)?;
                        let Some(so) = s.as_object() else { break };
                        if so.get(JsString::from("done"), context)?.to_boolean() {
                            break;
                        }
                        elems.push(so.get(JsString::from("value"), context)?);
                        if elems.len() > 2 {
                            break;
                        }
                    }
                    if elems.len() != 2 {
                        return Err(JsNativeError::typ()
                            .with_message("URLSearchParams: each sequence entry must have 2 elements")
                            .into());
                    }
                    pairs.push((
                        elems[0].to_string(context)?.to_std_string_escaped(),
                        elems[1].to_string(context)?.to_std_string_escaped(),
                    ));
                }
                return Ok(Self {
                    backing: ParamsBacking::Standalone(RefCell::new(StandaloneParams {
                        raw: None,
                        pairs: Some(pairs),
                    })),
                });
            }
            let keys = obj.own_property_keys(context)?;
            let mut pairs = Vec::with_capacity(keys.len());
            for k in keys {
                let is_enum = obj
                    .borrow()
                    .properties()
                    .get(&k)
                    .and_then(|d| d.enumerable())
                    .unwrap_or(false);
                if is_enum {
                    let k_str = k.to_string();
                    let v_val = obj.get(k, context)?;
                    pairs.push((k_str, v_val.to_string(context)?.to_std_string_escaped()));
                }
            }
            return Ok(Self {
                backing: ParamsBacking::Standalone(RefCell::new(StandaloneParams {
                    raw: None,
                    pairs: Some(pairs),
                })),
            });
        }
        let text = init.to_string(context)?.to_std_string_escaped();
        let stripped = text.strip_prefix('?').unwrap_or(&text).to_owned();
        Ok(Self {
            backing: ParamsBacking::Standalone(RefCell::new(StandaloneParams {
                raw: Some(stripped),
                pairs: None,
            })),
        })
    }

    fn init(class: &mut ClassBuilder<'_>) -> JsResult<()> {
        let size_get = NativeFunction::from_fn_ptr(Self::size).to_js_function(class.context().realm());
        class
            .method(JsString::from("get"), 1, NativeFunction::from_fn_ptr(Self::get))
            .method(JsString::from("getAll"), 1, NativeFunction::from_fn_ptr(Self::get_all))
            .method(JsString::from("has"), 1, NativeFunction::from_fn_ptr(Self::has))
            .method(JsString::from("append"), 2, NativeFunction::from_fn_ptr(Self::append))
            .method(JsString::from("set"), 2, NativeFunction::from_fn_ptr(Self::set))
            .method(JsString::from("delete"), 1, NativeFunction::from_fn_ptr(Self::delete))
            .method(JsString::from("sort"), 0, NativeFunction::from_fn_ptr(Self::sort))
            .method(JsString::from("entries"), 0, NativeFunction::from_fn_ptr(Self::entries))
            .method(JsString::from("keys"), 0, NativeFunction::from_fn_ptr(Self::keys))
            .method(JsString::from("values"), 0, NativeFunction::from_fn_ptr(Self::values))
            .method(JsString::from("forEach"), 1, NativeFunction::from_fn_ptr(Self::for_each))
            .method(JsString::from("toString"), 0, NativeFunction::from_fn_ptr(Self::to_string_js))
            .method(JsSymbol::iterator(), 0, NativeFunction::from_fn_ptr(Self::entries))
            .accessor(
                JsString::from("size"),
                Some(size_get),
                None,
                Attribute::CONFIGURABLE | Attribute::ENUMERABLE,
            );
        Ok(())
    }
}

/* ---------- NativeUrl ---------- */

#[derive(Trace, Finalize, JsData)]
pub struct NativeUrl {
    #[unsafe_ignore_trace]
    state: Rc<RefCell<UrlState>>,
    params_obj: Option<JsObject>,
}

impl NativeUrl {
    #[inline]
    fn from_this(this: &JsValue) -> JsResult<JsObject> {
        this.as_object()
            .filter(|o| o.is::<Self>())
            .ok_or_else(|| JsNativeError::typ().with_message("Illegal invocation on URL").into())
    }

    fn get_protocol(this: &JsValue, _args: &[JsValue], _ctx: &mut Context) -> JsResult<JsValue> {
        let obj = Self::from_this(this)?;
        let val = {
            let u = obj.downcast_ref::<Self>().unwrap();
            let st = u.state.borrow();
            js_val_from_str(st.protocol())
        };
        Ok(val)
    }
    fn set_protocol(this: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
        let obj = Self::from_this(this)?;
        let mut s = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
        if !s.is_empty() && !s.ends_with(':') {
            s.push(':');
        }
        obj.downcast_ref::<Self>().unwrap().state.borrow_mut().overrides_mut().protocol = Some(s);
        Ok(JsValue::undefined())
    }

    fn get_username(this: &JsValue, _args: &[JsValue], _ctx: &mut Context) -> JsResult<JsValue> {
        let obj = Self::from_this(this)?;
        let val = {
            let u = obj.downcast_ref::<Self>().unwrap();
            let st = u.state.borrow();
            js_val_from_str(st.username())
        };
        Ok(val)
    }
    fn set_username(this: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
        let obj = Self::from_this(this)?;
        let s = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
        obj.downcast_ref::<Self>().unwrap().state.borrow_mut().overrides_mut().username = Some(s);
        Ok(JsValue::undefined())
    }

    fn get_password(this: &JsValue, _args: &[JsValue], _ctx: &mut Context) -> JsResult<JsValue> {
        let obj = Self::from_this(this)?;
        let val = {
            let u = obj.downcast_ref::<Self>().unwrap();
            let st = u.state.borrow();
            js_val_from_str(st.password())
        };
        Ok(val)
    }
    fn set_password(this: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
        let obj = Self::from_this(this)?;
        let s = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
        obj.downcast_ref::<Self>().unwrap().state.borrow_mut().overrides_mut().password = Some(s);
        Ok(JsValue::undefined())
    }

    fn get_host(this: &JsValue, _args: &[JsValue], _ctx: &mut Context) -> JsResult<JsValue> {
        let obj = Self::from_this(this)?;
        let val = {
            let u = obj.downcast_ref::<Self>().unwrap();
            let st = u.state.borrow();
            js_val_from_str(st.host())
        };
        Ok(val)
    }
    fn set_host(this: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
        let obj = Self::from_this(this)?;
        let s = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
        let u = obj.downcast_ref::<Self>().unwrap();
        let mut st = u.state.borrow_mut();
        let (hn, pt) = match s.rfind(':') {
            Some(c) => (s[..c].to_owned(), s[c + 1..].to_owned()),
            None => (s.clone(), String::new()),
        };
        let ov = st.overrides_mut();
        ov.host = Some(s);
        ov.hostname = Some(hn);
        ov.port = Some(pt);
        Ok(JsValue::undefined())
    }

    fn get_hostname(this: &JsValue, _args: &[JsValue], _ctx: &mut Context) -> JsResult<JsValue> {
        let obj = Self::from_this(this)?;
        let val = {
            let u = obj.downcast_ref::<Self>().unwrap();
            let st = u.state.borrow();
            js_val_from_str(st.hostname())
        };
        Ok(val)
    }
    fn set_hostname(this: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
        let obj = Self::from_this(this)?;
        let s = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
        let u = obj.downcast_ref::<Self>().unwrap();
        let mut st = u.state.borrow_mut();
        let port = st.port().to_owned();
        let host = if port.is_empty() { s.clone() } else { format!("{s}:{port}") };
        let ov = st.overrides_mut();
        ov.hostname = Some(s);
        ov.host = Some(host);
        Ok(JsValue::undefined())
    }

    fn get_port(this: &JsValue, _args: &[JsValue], _ctx: &mut Context) -> JsResult<JsValue> {
        let obj = Self::from_this(this)?;
        let val = {
            let u = obj.downcast_ref::<Self>().unwrap();
            let st = u.state.borrow();
            js_val_from_str(st.port())
        };
        Ok(val)
    }
    fn set_port(this: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
        let obj = Self::from_this(this)?;
        let s = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
        let u = obj.downcast_ref::<Self>().unwrap();
        let mut st = u.state.borrow_mut();
        let hn = st.hostname().to_owned();
        let host = if s.is_empty() { hn } else { format!("{hn}:{s}") };
        let ov = st.overrides_mut();
        ov.port = Some(s);
        ov.host = Some(host);
        Ok(JsValue::undefined())
    }

    fn get_pathname(this: &JsValue, _args: &[JsValue], _ctx: &mut Context) -> JsResult<JsValue> {
        let obj = Self::from_this(this)?;
        let val = {
            let u = obj.downcast_ref::<Self>().unwrap();
            let st = u.state.borrow();
            js_val_from_str(st.pathname())
        };
        Ok(val)
    }
    fn set_pathname(this: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
        let obj = Self::from_this(this)?;
        let s = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
        obj.downcast_ref::<Self>().unwrap().state.borrow_mut().overrides_mut().pathname = Some(s);
        Ok(JsValue::undefined())
    }

    fn get_search(this: &JsValue, _args: &[JsValue], _ctx: &mut Context) -> JsResult<JsValue> {
        let obj = Self::from_this(this)?;
        let val = {
            let u = obj.downcast_ref::<Self>().unwrap();
            let st = u.state.borrow();
            js_val_from_str(st.search())
        };
        Ok(val)
    }
    fn set_search(this: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
        let obj = Self::from_this(this)?;
        let val = args.get_or_undefined(0);
        let text = if val.is_undefined() || val.is_null() {
            String::new()
        } else {
            val.to_string(ctx)?.to_std_string_escaped()
        };
        let stripped = text.strip_prefix('?').unwrap_or(&text);
        let normalized = if stripped.is_empty() {
            String::new()
        } else {
            format!("?{stripped}")
        };
        let u = obj.downcast_ref::<Self>().unwrap();
        let mut st = u.state.borrow_mut();
        st.overrides_mut().search = Some(normalized);
        st.pairs = None;
        Ok(JsValue::undefined())
    }

    fn get_hash(this: &JsValue, _args: &[JsValue], _ctx: &mut Context) -> JsResult<JsValue> {
        let obj = Self::from_this(this)?;
        let val = {
            let u = obj.downcast_ref::<Self>().unwrap();
            let st = u.state.borrow();
            js_val_from_str(st.hash())
        };
        Ok(val)
    }
    fn set_hash(this: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
        let obj = Self::from_this(this)?;
        let text = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
        let normalized = if text.is_empty() || text == "#" {
            String::new()
        } else if text.starts_with('#') {
            text
        } else {
            format!("#{text}")
        };
        obj.downcast_ref::<Self>().unwrap().state.borrow_mut().overrides_mut().hash =
            Some(normalized);
        Ok(JsValue::undefined())
    }

    fn get_origin(this: &JsValue, _args: &[JsValue], _ctx: &mut Context) -> JsResult<JsValue> {
        let obj = Self::from_this(this)?;
        let origin = {
            let u = obj.downcast_ref::<Self>().unwrap();
            let st = u.state.borrow();
            format!("{}//{}", st.protocol(), st.host())
        };
        Ok(js_val_from_str(&origin))
    }

    fn get_href(this: &JsValue, _args: &[JsValue], _ctx: &mut Context) -> JsResult<JsValue> {
        let obj = Self::from_this(this)?;
        let href = obj.downcast_ref::<Self>().unwrap().state.borrow().to_href();
        Ok(js_val_from_str(&href))
    }
    fn set_href(this: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
        let obj = Self::from_this(this)?;
        let input = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
        let next = parse_url_full(&input, None)?;
        *obj.downcast_ref::<Self>().unwrap().state.borrow_mut() = next;
        Ok(JsValue::undefined())
    }

    fn get_search_params(this: &JsValue, _args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
        let obj = Self::from_this(this)?;
        {
            let u = obj.downcast_ref::<Self>().unwrap();
            if let Some(ref cached) = u.params_obj {
                return Ok(cached.clone().into());
            }
        }
        let state = Rc::clone(&obj.downcast_ref::<Self>().unwrap().state);
        let proto = ctx
            .get_global_class::<NativeUrlSearchParams>()
            .ok_or_else(|| error("URLSearchParams class not registered"))?
            .prototype();
        let sp_obj = JsObject::from_proto_and_data_with_shared_shape(
            ctx.root_shape(),
            proto,
            NativeUrlSearchParams::linked(state),
        );
        obj.downcast_mut::<Self>().unwrap().params_obj = Some(sp_obj.clone());
        Ok(sp_obj.into())
    }

    fn to_string_js(this: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
        Self::get_href(this, args, ctx)
    }
}

impl Class for NativeUrl {
    const NAME: &'static str = "URL";
    const LENGTH: usize = 1;

    fn data_constructor(
        _new_target: &JsValue,
        args: &[JsValue],
        context: &mut Context,
    ) -> JsResult<Self> {
        let input_val = args.get_or_undefined(0);
        let input_js = match input_val.as_string() {
            Some(s) => s,
            None => input_val.to_string(context)?,
        };
        let base_val = args.get_or_undefined(1);
        let has_base = !base_val.is_undefined() && !base_val.is_null();

        if !has_base {
            if let JsStrVariant::Latin1(bytes) = input_js.as_str().variant() {
                if bytes.is_ascii() {
                    // SAFETY: checked `is_ascii()`.
                    let s = unsafe { std::str::from_utf8_unchecked(bytes) };
                    if let Some(fast) = try_parse_fast_http(s) {
                        return Ok(Self {
                            state: Rc::new(RefCell::new(fast)),
                            params_obj: None,
                        });
                    }
                }
            }
        }
        let input_str = input_js.to_std_string_escaped();
        let base_str = if has_base {
            Some(base_val.to_string(context)?.to_std_string_escaped())
        } else {
            None
        };
        let state = parse_url_full(&input_str, base_str.as_deref())?;
        Ok(Self {
            state: Rc::new(RefCell::new(state)),
            params_obj: None,
        })
    }

    fn init(class: &mut ClassBuilder<'_>) -> JsResult<()> {
        let attr = Attribute::CONFIGURABLE | Attribute::ENUMERABLE;
        let mk = |f: fn(&JsValue, &[JsValue], &mut Context) -> JsResult<JsValue>,
                  class: &mut ClassBuilder<'_>| {
            NativeFunction::from_fn_ptr(f).to_js_function(class.context().realm())
        };
        let props: &[(&str, fn(&JsValue, &[JsValue], &mut Context) -> JsResult<JsValue>, Option<fn(&JsValue, &[JsValue], &mut Context) -> JsResult<JsValue>>)] = &[
            ("protocol", Self::get_protocol, Some(Self::set_protocol)),
            ("username", Self::get_username, Some(Self::set_username)),
            ("password", Self::get_password, Some(Self::set_password)),
            ("host", Self::get_host, Some(Self::set_host)),
            ("hostname", Self::get_hostname, Some(Self::set_hostname)),
            ("port", Self::get_port, Some(Self::set_port)),
            ("pathname", Self::get_pathname, Some(Self::set_pathname)),
            ("search", Self::get_search, Some(Self::set_search)),
            ("hash", Self::get_hash, Some(Self::set_hash)),
            ("origin", Self::get_origin, None),
            ("href", Self::get_href, Some(Self::set_href)),
            ("searchParams", Self::get_search_params, None),
        ];
        for &(name, getter, setter) in props {
            let g = mk(getter, class);
            let s = setter.map(|f| mk(f, class));
            class.accessor(JsString::from(name), Some(g), s, attr);
        }
        class
            .method(JsString::from("toString"), 0, NativeFunction::from_fn_ptr(Self::to_string_js))
            .method(JsString::from("toJSON"), 0, NativeFunction::from_fn_ptr(Self::to_string_js));
        Ok(())
    }
}

pub(super) fn register_url_classes(context: &mut Context) -> JsResult<()> {
    context.register_global_class::<NativeUrlSearchParams>()?;
    context.register_global_class::<NativeUrl>()?;
    Ok(())
}
