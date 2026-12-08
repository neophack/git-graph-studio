//! GGS-patch: the direct JSON text parser (`JSON.parse`'s value builder).
//!
//! Walks the text once and builds the `JsValue` tree directly with ECMA-404 grammar and
//! JS semantics: shared-shape plain objects, dense arrays, fast Latin-1 strings, fast i32
//! integers, and full Unicode/surrogate escape support.

use crate::{
    Context, JsError, JsNativeError, JsObject, JsResult, JsString, JsValue,
    builtins::{array::Array, object::OrdinaryObject},
    property::PropertyDescriptor,
    string::JsStr,
};

/// Parse `text` (UTF-8, already `ToString`-converted by the caller) into a `JsValue`.
pub(super) fn parse_json_text(text: &str, context: &mut Context) -> JsResult<JsValue> {
    let object_proto = context.intrinsics().constructors().object().prototype();
    let mut parser = Parser {
        bytes: text.as_bytes(),
        pos: 0,
        depth: 0,
        object_proto,
    };
    parser.skip_whitespace();
    let value = parser.parse_value(context)?;
    parser.skip_whitespace();
    if parser.pos != parser.bytes.len() {
        return Err(parser.error("unexpected token after JSON value"));
    }
    Ok(value)
}

struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
    depth: u16,
    object_proto: JsObject,
}

/// The maximum container nesting `JSON.parse` accepts.
const MAX_NESTING_DEPTH: u16 = 512;

impl Parser<'_> {
    fn error(&self, message: &str) -> JsError {
        JsNativeError::syntax()
            .with_message(format!(
                "{message} at position {}",
                self.pos.min(self.bytes.len())
            ))
            .into()
    }

    #[inline]
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    #[inline]
    fn skip_whitespace(&mut self) {
        while let Some(b' ' | b'\t' | b'\r' | b'\n') = self.peek() {
            self.pos += 1;
        }
    }

    #[inline]
    fn expect(&mut self, byte: u8) -> JsResult<()> {
        if self.peek() == Some(byte) {
            self.pos += 1;
            Ok(())
        } else {
            Err(self.error(&format!("expected '{}'", byte as char)))
        }
    }

    fn parse_value(&mut self, context: &mut Context) -> JsResult<JsValue> {
        match self.peek() {
            Some(b'{') => self.parse_object(context),
            Some(b'[') => self.parse_array(context),
            Some(b'"') => Ok(self.parse_string()?.into()),
            Some(b't') => self.parse_literal("true", JsValue::new(true)),
            Some(b'f') => self.parse_literal("false", JsValue::new(false)),
            Some(b'n') => self.parse_literal("null", JsValue::null()),
            Some(b'-' | b'0'..=b'9') => self.parse_number(),
            _ => Err(self.error("unexpected token")),
        }
    }

    #[inline]
    fn parse_literal(&mut self, text: &str, value: JsValue) -> JsResult<JsValue> {
        if self.bytes[self.pos..].starts_with(text.as_bytes()) {
            self.pos += text.len();
            Ok(value)
        } else {
            Err(self.error("unexpected token"))
        }
    }

    fn parse_object(&mut self, context: &mut Context) -> JsResult<JsValue> {
        self.depth += 1;
        if self.depth > MAX_NESTING_DEPTH {
            return Err(self.error("maximum JSON nesting depth exceeded"));
        }
        let result = self.parse_object_inner(context);
        self.depth -= 1;
        result
    }

    fn parse_object_inner(&mut self, context: &mut Context) -> JsResult<JsValue> {
        self.expect(b'{')?;
        let object = JsObject::from_proto_and_data_with_shared_shape(
            context.root_shape(),
            self.object_proto.clone(),
            OrdinaryObject,
        );
        self.skip_whitespace();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(object.into());
        }
        loop {
            self.skip_whitespace();
            if self.peek() != Some(b'"') {
                return Err(self.error("expected a property name"));
            }
            let key = self.parse_string()?;
            self.skip_whitespace();
            self.expect(b':')?;
            self.skip_whitespace();
            let value = self.parse_value(context)?;
            let property = PropertyDescriptor::builder()
                .value(value)
                .writable(true)
                .enumerable(true)
                .configurable(true)
                .build();
            object.borrow_mut().insert(key, property);
            self.skip_whitespace();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(object.into());
                }
                _ => return Err(self.error("expected ',' or '}'")),
            }
        }
    }

    fn parse_array(&mut self, context: &mut Context) -> JsResult<JsValue> {
        self.depth += 1;
        if self.depth > MAX_NESTING_DEPTH {
            return Err(self.error("maximum JSON nesting depth exceeded"));
        }
        let result = self.parse_array_inner(context);
        self.depth -= 1;
        result
    }

    fn parse_array_inner(&mut self, context: &mut Context) -> JsResult<JsValue> {
        self.expect(b'[')?;
        self.skip_whitespace();
        let mut elements: thin_vec::ThinVec<JsValue> = thin_vec::ThinVec::new();
        if self.peek() == Some(b']') {
            self.pos += 1;
        } else {
            loop {
                self.skip_whitespace();
                let value = self.parse_value(context)?;
                elements.push(value);
                self.skip_whitespace();
                match self.peek() {
                    Some(b',') => self.pos += 1,
                    Some(b']') => {
                        self.pos += 1;
                        break;
                    }
                    _ => return Err(self.error("expected ',' or ']'")),
                }
            }
        }
        let length = elements.len() as u64;
        let array = Array::array_create(length, None, context)
            .map_err(|e| JsNativeError::typ().with_message(e.to_string()))?;
        array
            .borrow_mut()
            .properties_mut()
            .override_indexed_properties(elements);
        Ok(array.into())
    }

    /// Parse a JSON string (the cursor sits on the opening quote).
    /// Fast path constructs a Latin-1 `JsString` directly without UTF-8 or ASCII re-validation.
    #[inline]
    fn parse_string(&mut self) -> JsResult<JsString> {
        self.expect(b'"')?;
        let start = self.pos;
        let bytes = self.bytes;
        let mut i = start;
        while i < bytes.len() {
            let byte = bytes[i];
            if byte == b'"' {
                self.pos = i + 1;
                return Ok(JsString::from(JsStr::latin1(&bytes[start..i])));
            }
            if byte == b'\\' || byte >= 0x80 {
                self.pos = i;
                return self.parse_string_escaped(start);
            }
            if byte <= 0x1F {
                self.pos = i;
                return Err(self.error("control character in JSON string"));
            }
            i += 1;
        }
        self.pos = i;
        Err(self.error("unterminated JSON string"))
    }

    /// The slow path: an escape sequence or multi-byte UTF-8 inside the string.
    fn parse_string_escaped(&mut self, start: usize) -> JsResult<JsString> {
        self.pos = start;
        let mut units: Vec<u16> = Vec::new();
        loop {
            match self.peek() {
                Some(b'"') => {
                    self.pos += 1;
                    return Ok(JsString::from(&units[..]));
                }
                Some(b'\\') => {
                    self.pos += 1;
                    let Some(escape) = self.peek() else {
                        return Err(self.error("unterminated JSON string"));
                    };
                    self.pos += 1;
                    match escape {
                        b'"' => units.push(b'"' as u16),
                        b'\\' => units.push(b'\\' as u16),
                        b'/' => units.push(b'/' as u16),
                        b'b' => units.push(0x0008),
                        b'f' => units.push(0x000C),
                        b'n' => units.push(b'\n' as u16),
                        b'r' => units.push(b'\r' as u16),
                        b't' => units.push(b'\t' as u16),
                        b'u' => {
                            let high = self.parse_hex4()?;
                            if (0xD800..=0xDBFF).contains(&high)
                                && self.bytes[self.pos..].starts_with(b"\\u")
                            {
                                let saved = self.pos;
                                self.pos += 2;
                                let low = self.parse_hex4()?;
                                if (0xDC00..=0xDFFF).contains(&low) {
                                    units.push(high);
                                    units.push(low);
                                } else {
                                    self.pos = saved;
                                    units.push(high);
                                }
                            } else {
                                units.push(high);
                            }
                        }
                        _ => return Err(self.error("invalid escape in JSON string")),
                    }
                }
                Some(byte) if byte <= 0x1F => {
                    return Err(self.error("control character in JSON string"));
                }
                Some(byte) if byte < 0x80 => {
                    units.push(u16::from(byte));
                    self.pos += 1;
                }
                Some(_) => {
                    let rest = &self.bytes[self.pos..];
                    let text = match std::str::from_utf8(&rest[..rest.len().min(4)]) {
                        Ok(text) => text,
                        Err(e) if e.valid_up_to() > 0 => {
                            std::str::from_utf8(&rest[..e.valid_up_to()])
                                .expect("valid prefix")
                        }
                        Err(_) => return Err(self.error("invalid UTF-8 in JSON string")),
                    };
                    let scalar = text.chars().next().expect("at least one char");
                    self.pos += scalar.len_utf8();
                    let mut buffer = [0u16; 2];
                    units.extend_from_slice(scalar.encode_utf16(&mut buffer));
                }
                None => return Err(self.error("unterminated JSON string")),
            }
        }
    }

    fn parse_hex4(&mut self) -> JsResult<u16> {
        if self.pos + 4 > self.bytes.len() {
            return Err(self.error("truncated \\u escape"));
        }
        let mut value = 0u16;
        for _ in 0..4 {
            let digit = self.bytes[self.pos];
            self.pos += 1;
            value = value * 16
                + u16::from(match digit {
                    b'0'..=b'9' => digit - b'0',
                    b'a'..=b'f' => digit - b'a' + 10,
                    b'A'..=b'F' => digit - b'A' + 10,
                    _ => return Err(self.error("invalid hex digit in \\u escape")),
                });
        }
        Ok(value)
    }

    #[inline]
    fn parse_number(&mut self) -> JsResult<JsValue> {
        let start = self.pos;
        let negative = if self.peek() == Some(b'-') {
            self.pos += 1;
            true
        } else {
            false
        };
        let mut acc: i64 = 0;
        let mut int_digits = 0usize;
        match self.peek() {
            Some(b'0') => {
                self.pos += 1;
                int_digits = 1;
            }
            Some(b'1'..=b'9') => {
                while let Some(b @ b'0'..=b'9') = self.peek() {
                    if int_digits < 10 {
                        acc = acc * 10 + i64::from(b - b'0');
                    }
                    int_digits += 1;
                    self.pos += 1;
                }
            }
            _ => return Err(self.error("invalid JSON number")),
        }
        let mut is_float = false;
        if self.peek() == Some(b'.') {
            is_float = true;
            self.pos += 1;
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(self.error("invalid JSON number"));
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            is_float = true;
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(self.error("invalid JSON number"));
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        if !is_float && int_digits <= 9 && !(negative && acc == 0) {
            let val = if negative { -acc } else { acc } as i32;
            return Ok(JsValue::new(val));
        }
        let text = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| self.error("invalid JSON number"))?;
        let number: f64 = text.parse().map_err(|_| self.error("invalid JSON number"))?;
        Ok(JsValue::new(number))
    }
}
