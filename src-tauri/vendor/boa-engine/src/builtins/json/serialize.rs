//! GGS-patch: the fast `JSON.stringify` writer (no replacer, no property list, no gap).
//!
//! Builds a single Latin-1 `Vec<u8>` buffer (promoting to `Vec<u16>` only on non-Latin-1
//! code units), quotes strings inline without intermediate `JsString` allocations, formats
//! numbers directly (`i32` stack buffer / `ryu_js::Buffer`), and reads plain object
//! properties directly from `shape` + `storage`.

use crate::{
    Context, JsObject, JsString, JsValue,
    object::{IndexedProperties, shape::slot::SlotAttributes},
    property::{PropertyKey, PropertyNameKind},
    string::{JsStr, JsStrVariant},
    value::JsVariant,
};

enum JsonBuf {
    Latin1(Vec<u8>),
    Utf16(Vec<u16>),
}

impl JsonBuf {
    #[inline]
    fn new() -> Self {
        Self::Latin1(Vec::with_capacity(256))
    }

    #[inline]
    fn len(&self) -> usize {
        match self {
            Self::Latin1(v) => v.len(),
            Self::Utf16(v) => v.len(),
        }
    }

    #[inline]
    fn truncate(&mut self, len: usize) {
        match self {
            Self::Latin1(v) => v.truncate(len),
            Self::Utf16(v) => v.truncate(len),
        }
    }

    #[inline]
    fn push_ascii(&mut self, b: u8) {
        match self {
            Self::Latin1(v) => v.push(b),
            Self::Utf16(v) => v.push(u16::from(b)),
        }
    }

    #[inline]
    fn push_latin1(&mut self, bytes: &[u8]) {
        match self {
            Self::Latin1(v) => v.extend_from_slice(bytes),
            Self::Utf16(v) => v.extend(bytes.iter().map(|&b| u16::from(b))),
        }
    }

    #[inline]
    fn promote_to_utf16(&mut self) -> &mut Vec<u16> {
        if let Self::Latin1(v) = self {
            let mut u = Vec::with_capacity(v.len() + 32);
            u.extend(v.iter().map(|&b| u16::from(b)));
            *self = Self::Utf16(u);
        }
        match self {
            Self::Utf16(v) => v,
            Self::Latin1(_) => unreachable!(),
        }
    }

    #[inline]
    fn push_u16(&mut self, u: u16) {
        if u <= 0xFF {
            self.push_ascii(u as u8);
        } else {
            self.promote_to_utf16().push(u);
        }
    }

    #[inline]
    fn push_i32(&mut self, n: i32) {
        let mut tmp = [0u8; 12];
        let mut i = tmp.len();
        let neg = n < 0;
        let mut u: u32 = if neg { n.wrapping_neg() as u32 } else { n as u32 };
        loop {
            i -= 1;
            tmp[i] = b'0' + (u % 10) as u8;
            u /= 10;
            if u == 0 {
                break;
            }
        }
        if neg {
            i -= 1;
            tmp[i] = b'-';
        }
        self.push_latin1(&tmp[i..]);
    }

    fn push_quoted_str(&mut self, s: &JsString) {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        self.push_ascii(b'"');
        match s.as_str().variant() {
            JsStrVariant::Latin1(bytes) => {
                let mut start = 0usize;
                for (i, &b) in bytes.iter().enumerate() {
                    if b < 0x20 || b == b'"' || b == b'\\' {
                        if i > start {
                            self.push_latin1(&bytes[start..i]);
                        }
                        match b {
                            b'"' => self.push_latin1(b"\\\""),
                            b'\\' => self.push_latin1(b"\\\\"),
                            0x08 => self.push_latin1(b"\\b"),
                            0x0C => self.push_latin1(b"\\f"),
                            b'\n' => self.push_latin1(b"\\n"),
                            b'\r' => self.push_latin1(b"\\r"),
                            b'\t' => self.push_latin1(b"\\t"),
                            c => {
                                let esc = [
                                    b'\\',
                                    b'u',
                                    b'0',
                                    b'0',
                                    HEX[(c >> 4) as usize],
                                    HEX[(c & 0x0F) as usize],
                                ];
                                self.push_latin1(&esc);
                            }
                        }
                        start = i + 1;
                    }
                }
                if start < bytes.len() {
                    self.push_latin1(&bytes[start..]);
                }
            }
            JsStrVariant::Utf16(units) => {
                let mut i = 0;
                while i < units.len() {
                    let u = units[i];
                    match u {
                        0x0022 => self.push_latin1(b"\\\""),
                        0x005C => self.push_latin1(b"\\\\"),
                        0x0008 => self.push_latin1(b"\\b"),
                        0x000C => self.push_latin1(b"\\f"),
                        0x000A => self.push_latin1(b"\\n"),
                        0x000D => self.push_latin1(b"\\r"),
                        0x0009 => self.push_latin1(b"\\t"),
                        0x0000..=0x001F => {
                            let c = u as u8;
                            let esc = [
                                b'\\',
                                b'u',
                                b'0',
                                b'0',
                                HEX[(c >> 4) as usize],
                                HEX[(c & 0x0F) as usize],
                            ];
                            self.push_latin1(&esc);
                        }
                        0xD800..=0xDBFF => {
                            if i + 1 < units.len()
                                && (0xDC00..=0xDFFF).contains(&units[i + 1])
                            {
                                let out = self.promote_to_utf16();
                                out.push(u);
                                out.push(units[i + 1]);
                                i += 1;
                            } else {
                                let esc = [
                                    b'\\',
                                    b'u',
                                    HEX[((u >> 12) & 0xF) as usize],
                                    HEX[((u >> 8) & 0xF) as usize],
                                    HEX[((u >> 4) & 0xF) as usize],
                                    HEX[(u & 0xF) as usize],
                                ];
                                self.push_latin1(&esc);
                            }
                        }
                        0xDC00..=0xDFFF => {
                            let esc = [
                                b'\\',
                                b'u',
                                HEX[((u >> 12) & 0xF) as usize],
                                HEX[((u >> 8) & 0xF) as usize],
                                HEX[((u >> 4) & 0xF) as usize],
                                HEX[(u & 0xF) as usize],
                            ];
                            self.push_latin1(&esc);
                        }
                        _ => self.push_u16(u),
                    }
                    i += 1;
                }
            }
        }
        self.push_ascii(b'"');
    }

    #[inline]
    fn into_js_string(self) -> JsString {
        match self {
            Self::Latin1(v) => JsString::from(JsStr::latin1(&v)),
            Self::Utf16(v) => JsString::from(&v[..]),
        }
    }
}

/// Try to serialize `value` the fast way. `None` means "not fast-able, use the generic
/// path"; `Some(None)` means the root value is omitted (`undefined`, a function) and
/// `JSON.stringify` answers `undefined`.
pub(super) fn fast_stringify(value: &JsValue, context: &mut Context) -> Option<Option<JsString>> {
    let intrinsics = context.intrinsics();
    let object_proto = intrinsics.constructors().object().prototype();
    let array_proto = intrinsics.constructors().array().prototype();
    let number_proto = intrinsics.constructors().number().prototype();
    let string_proto = intrinsics.constructors().string().prototype();
    let boolean_proto = intrinsics.constructors().boolean().prototype();
    let to_json_key = PropertyKey::from(JsString::from("toJSON"));
    for prototype in [
        &object_proto,
        &array_proto,
        &number_proto,
        &string_proto,
        &boolean_proto,
    ] {
        if prototype.borrow().properties().get(&to_json_key).is_some() {
            return None;
        }
    }

    let mut writer = Writer {
        out: JsonBuf::new(),
        object_proto,
        array_proto,
        to_json_key,
        ancestors: Vec::with_capacity(16),
        ryu_buf: ryu_js::Buffer::new(),
    };
    match writer.value(value, false, context) {
        Outcome::Written => Some(Some(writer.out.into_js_string())),
        Outcome::Omitted => Some(None),
        Outcome::Fallback => None,
    }
}

enum Outcome {
    Written,
    Omitted,
    Fallback,
}

#[derive(Clone, Copy)]
enum Base {
    Array,
    Object,
}

struct Writer {
    out: JsonBuf,
    object_proto: JsObject,
    array_proto: JsObject,
    to_json_key: PropertyKey,
    ancestors: Vec<JsObject>,
    ryu_buf: ryu_js::Buffer,
}

impl Writer {
    fn value(&mut self, value: &JsValue, in_array: bool, context: &mut Context) -> Outcome {
        match value.variant() {
            JsVariant::Null => {
                self.out.push_latin1(b"null");
                Outcome::Written
            }
            JsVariant::Boolean(b) => {
                self.out.push_latin1(if b { b"true" } else { b"false" });
                Outcome::Written
            }
            JsVariant::String(text) => {
                self.out.push_quoted_str(&text);
                Outcome::Written
            }
            JsVariant::Integer32(n) => {
                self.out.push_i32(n);
                Outcome::Written
            }
            JsVariant::Float64(number) => {
                if number.is_finite() {
                    if number == 0.0 {
                        self.out.push_ascii(b'0');
                    } else {
                        let s = self.ryu_buf.format_finite(number);
                        self.out.push_latin1(s.as_bytes());
                    }
                } else {
                    self.out.push_latin1(b"null");
                }
                Outcome::Written
            }
            JsVariant::Undefined | JsVariant::Symbol(_) => {
                if in_array {
                    self.out.push_latin1(b"null");
                    Outcome::Written
                } else {
                    Outcome::Omitted
                }
            }
            JsVariant::BigInt(_) => Outcome::Fallback,
            JsVariant::Object(object) => self.object_value(&object, value, in_array, context),
        }
    }

    fn object_value(
        &mut self,
        object: &JsObject,
        value: &JsValue,
        in_array: bool,
        context: &mut Context,
    ) -> Outcome {
        if object.is_callable() {
            return if in_array {
                self.out.push_latin1(b"null");
                Outcome::Written
            } else {
                Outcome::Omitted
            };
        }

        if object.is::<f64>() || object.is::<JsString>() || object.is::<bool>() {
            let unboxed = value.to_primitive(context, crate::value::PreferredType::Default);
            return match unboxed {
                Ok(primitive) => self.value(&primitive, in_array, context),
                Err(_) => Outcome::Fallback,
            };
        }

        if self.ancestors.len() >= 512 || self.ancestors.contains(object) {
            return Outcome::Fallback;
        }

        let own_to_json = object
            .borrow()
            .properties()
            .get(&self.to_json_key)
            .map(|descriptor| descriptor.value().map_or(true, |v| v.is_callable()))
            .unwrap_or(false);
        if own_to_json {
            return Outcome::Fallback;
        }

        let prototype = object.prototype();
        if prototype.as_ref() == Some(&self.array_proto) {
            return self.array(object, context);
        }
        if prototype.as_ref() == Some(&self.object_proto) {
            return self.object(object, context);
        }
        match Self::clean_chain_base(object, self) {
            Some(Base::Array) => self.array(object, context),
            Some(Base::Object) => self.object(object, context),
            None => Outcome::Fallback,
        }
    }

    fn clean_chain_base(object: &JsObject, writer: &Writer) -> Option<Base> {
        let mut current = object.prototype();
        loop {
            match current {
                None => return Some(Base::Object),
                Some(proto) => {
                    if proto == writer.array_proto {
                        return Some(Base::Array);
                    }
                    if proto == writer.object_proto {
                        return Some(Base::Object);
                    }
                    if proto.is_callable() {
                        return None;
                    }
                    {
                        let borrowed = proto.borrow();
                        let properties = borrowed.properties();
                        let shape = &properties.shape;
                        if shape.lookup(&writer.to_json_key).is_some() {
                            return None;
                        }
                        for key in shape.keys() {
                            if let Some(slot) = shape.lookup(&key)
                                && slot.attributes.is_accessor_descriptor()
                            {
                                return None;
                            }
                        }
                        if matches!(properties.indexed_properties, IndexedProperties::Sparse(_)) {
                            return None;
                        }
                    }
                    current = proto.prototype();
                }
            }
        }
    }

    fn array(&mut self, object: &JsObject, context: &mut Context) -> Outcome {
        let length = {
            let borrowed = object.borrow();
            let props = borrowed.properties();
            let dense_len = match &props.indexed_properties {
                IndexedProperties::DenseI32(v) => v.len(),
                IndexedProperties::DenseF64(v) => v.len(),
                IndexedProperties::DenseElement(v) => v.len(),
                IndexedProperties::Sparse(_) => return Outcome::Fallback,
            };
            let len_val = props
                .get(&PropertyKey::from(JsString::from("length")))
                .and_then(|d| d.value().cloned())
                .and_then(|v| v.as_number())
                .unwrap_or(-1.0);
            if !len_val.is_finite() || len_val < 0.0 || len_val as usize != dense_len {
                return Outcome::Fallback;
            }
            match &props.indexed_properties {
                IndexedProperties::DenseI32(v) => {
                    self.out.push_ascii(b'[');
                    for (i, &n) in v.iter().enumerate() {
                        if i > 0 {
                            self.out.push_ascii(b',');
                        }
                        self.out.push_i32(n);
                    }
                    self.out.push_ascii(b']');
                    return Outcome::Written;
                }
                IndexedProperties::DenseF64(v) => {
                    self.out.push_ascii(b'[');
                    for (i, &n) in v.iter().enumerate() {
                        if i > 0 {
                            self.out.push_ascii(b',');
                        }
                        if n.is_finite() {
                            if n == 0.0 {
                                self.out.push_ascii(b'0');
                            } else {
                                let s = self.ryu_buf.format_finite(n);
                                self.out.push_latin1(s.as_bytes());
                            }
                        } else {
                            self.out.push_latin1(b"null");
                        }
                    }
                    self.out.push_ascii(b']');
                    return Outcome::Written;
                }
                _ => dense_len,
            }
        };

        self.out.push_ascii(b'[');
        self.ancestors.push(object.clone());
        let outcome = (|| {
            for index in 0..length {
                if index > 0 {
                    self.out.push_ascii(b',');
                }
                let element = object
                    .borrow()
                    .properties()
                    .get_dense_property(index as u32)
                    .unwrap_or_default();
                match self.value(&element, true, context) {
                    Outcome::Written | Outcome::Omitted => {}
                    fallback => return fallback,
                }
            }
            Outcome::Written
        })();
        self.ancestors.pop();
        if matches!(outcome, Outcome::Written) {
            self.out.push_ascii(b']');
        }
        outcome
    }

    fn object(&mut self, object: &JsObject, context: &mut Context) -> Outcome {
        let direct_entries: Option<Vec<(JsString, JsValue)>> = {
            let borrowed = object.borrow();
            let props = borrowed.properties();
            let no_indexed = match &props.indexed_properties {
                IndexedProperties::DenseI32(v) => v.is_empty(),
                IndexedProperties::DenseF64(v) => v.is_empty(),
                IndexedProperties::DenseElement(v) => v.is_empty(),
                IndexedProperties::Sparse(m) => m.is_empty(),
            };
            if no_indexed {
                let keys = props.shape.keys();
                let mut entries = Vec::with_capacity(keys.len());
                let mut ok = true;
                let fast_direct = keys.len() == props.storage.len();
                for (idx, k) in keys.into_iter().enumerate() {
                    let PropertyKey::String(name) = k else {
                        if matches!(k, PropertyKey::Symbol(_)) {
                            continue;
                        }
                        ok = false;
                        break;
                    };
                    let Some(slot) = props.shape.lookup(&PropertyKey::String(name.clone())) else {
                        ok = false;
                        break;
                    };
                    if !slot.attributes.contains(SlotAttributes::ENUMERABLE) {
                        continue;
                    }
                    if slot.attributes.is_accessor_descriptor() {
                        return Outcome::Fallback;
                    }
                    let storage_idx = if fast_direct && (slot.index as usize) == idx {
                        idx
                    } else {
                        slot.index as usize
                    };
                    entries.push((name, props.storage[storage_idx].clone()));
                }
                if ok { Some(entries) } else { None }
            } else {
                None
            }
        };

        self.out.push_ascii(b'{');
        self.ancestors.push(object.clone());
        let mut written_any = false;

        let outcome = if let Some(entries) = direct_entries {
            (|| {
                for (name, property) in &entries {
                    let member_start = self.out.len();
                    if written_any {
                        self.out.push_ascii(b',');
                    }
                    self.out.push_quoted_str(name);
                    self.out.push_ascii(b':');
                    match self.value(property, false, context) {
                        Outcome::Written => written_any = true,
                        Outcome::Omitted => self.out.truncate(member_start),
                        fallback => return fallback,
                    }
                }
                Outcome::Written
            })()
        } else {
            let keys = match object.enumerable_own_property_names(PropertyNameKind::Key, context) {
                Ok(keys) => keys,
                Err(_) => {
                    self.ancestors.pop();
                    return Outcome::Fallback;
                }
            };
            (|| {
                for key in &keys {
                    let Ok(name) = key.to_string(context) else {
                        return Outcome::Fallback;
                    };
                    let property = {
                        let borrowed = object.borrow();
                        let descriptor = borrowed.properties().get(&PropertyKey::from(name.clone()));
                        match descriptor {
                            Some(descriptor) => match descriptor.value() {
                                Some(value) => value.clone(),
                                None => return Outcome::Fallback,
                            },
                            None => return Outcome::Fallback,
                        }
                    };
                    let member_start = self.out.len();
                    if written_any {
                        self.out.push_ascii(b',');
                    }
                    self.out.push_quoted_str(&name);
                    self.out.push_ascii(b':');
                    match self.value(&property, false, context) {
                        Outcome::Written => written_any = true,
                        Outcome::Omitted => self.out.truncate(member_start),
                        fallback => return fallback,
                    }
                }
                Outcome::Written
            })()
        };

        self.ancestors.pop();
        if matches!(outcome, Outcome::Written) {
            self.out.push_ascii(b'}');
        }
        outcome
    }
}
