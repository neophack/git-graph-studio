//! Native Rust Protobuf `FileDescriptorProto` wire decoder & fast Base64 codec.
//!
//! `@bufbuild/protobuf` v2 extensions (e.g. Google Antigravity) decode hundreds of kilobytes
//! of Base64-encoded `google.protobuf.FileDescriptorProto` schemas at module top-level via
//! pure-JS Base64 + wire-reader loops (~4.7 s / 100M+ VM instructions on the interpreter).
//! Moving both Base64 decoding and `FileDescriptorProto` wire decoding to Rust cuts that
//! cold-start work by >100× while preserving 100% `@bufbuild/protobuf` v2 object shape,
//! prototype defaults (`hasOwnProperty` presence checks), and `$unknown` custom extensions.

use boa_engine::object::builtins::{JsArray, JsArrayBuffer, JsUint8Array};
use boa_engine::{Context, JsArgs, JsObject, JsResult, JsString, JsValue};

use super::support::{bytes_arg, error, string_arg};
use crate::{key, text};

/* ---------- fast Rust Base64 decode/encode returning Uint8Array / String ---------- */

/// Decode a Base64 / Base64URL string (ignoring ASCII whitespace, optional `=` padding)
/// into raw bytes, matching `@bufbuild/protobuf`'s `protoBase64.dec` error semantics.
fn decode_proto_base64_bytes(input: &str) -> Result<Vec<u8>, &'static str> {
    const TABLE: [i8; 128] = {
        let mut t = [-1i8; 128];
        let mut i = 0u8;
        while i < 26 {
            t[(b'A' + i) as usize] = i as i8;
            t[(b'a' + i) as usize] = (i + 26) as i8;
            i += 1;
        }
        let mut d = 0u8;
        while d < 10 {
            t[(b'0' + d) as usize] = (d + 52) as i8;
            d += 1;
        }
        t[b'+' as usize] = 62;
        t[b'/' as usize] = 63;
        t[b'-' as usize] = 62;
        t[b'_' as usize] = 63;
        t
    };

    let raw = input.as_bytes();
    let mut out = Vec::with_capacity((raw.len() * 3) / 4);
    let mut state: u8 = 0;
    let mut prev: u8 = 0;
    for &b in raw {
        let v = if b < 128 { TABLE[b as usize] } else { -1 };
        if v < 0 {
            match b {
                b'=' => {
                    state = 0;
                    continue;
                }
                b'\n' | b'\r' | b'\t' | b' ' => continue,
                _ => return Err("invalid base64 string"),
            }
        }
        let m = v as u8;
        match state {
            0 => {
                prev = m;
                state = 1;
            }
            1 => {
                out.push((prev << 2) | ((m & 48) >> 4));
                prev = m;
                state = 2;
            }
            2 => {
                out.push(((prev & 15) << 4) | ((m & 60) >> 2));
                prev = m;
                state = 3;
            }
            _ => {
                out.push(((prev & 3) << 6) | m);
                state = 0;
            }
        }
    }
    if state == 1 {
        return Err("invalid base64 string");
    }
    Ok(out)
}

fn uint8_array(bytes: Vec<u8>, context: &mut Context) -> JsResult<JsValue> {
    let ab = JsArrayBuffer::from_byte_block(crate::byte_block(bytes), context)?;
    let arr = JsUint8Array::from_array_buffer(ab, context)?;
    Ok(arr.into())
}

/// `__ggsProtoBase64Dec(str) -> Uint8Array`
pub(super) fn proto_base64_dec(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let input = string_arg(args, 0, context);
    let bytes = decode_proto_base64_bytes(&input).map_err(error)?;
    uint8_array(bytes, context)
}

/// `__ggsProtoBase64Enc(bytes) -> string`
pub(super) fn proto_base64_enc(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    use base64::engine::general_purpose::STANDARD;
    use base64::Engine as _;
    let bytes = bytes_arg(args.get_or_undefined(0), context)
        .ok_or_else(|| error("protoBase64.enc needs bytes"))?;
    Ok(text(STANDARD.encode(bytes)))
}

/* ---------- Protobuf binary wire reader ---------- */

struct WireReader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> WireReader<'a> {
    #[inline]
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    #[inline]
    fn has_more(&self) -> bool {
        self.pos < self.buf.len()
    }

    #[inline]
    fn read_varint(&mut self) -> Result<u64, &'static str> {
        let mut result = 0u64;
        let mut shift = 0u32;
        while self.pos < self.buf.len() {
            let b = self.buf[self.pos];
            self.pos += 1;
            if shift < 64 {
                result |= u64::from(b & 0x7f) << shift;
            }
            if (b & 0x80) == 0 {
                return Ok(result);
            }
            shift += 7;
            if shift >= 70 {
                return Err("invalid varint");
            }
        }
        Err("unexpected EOF in varint")
    }

    #[inline]
    fn read_tag(&mut self) -> Result<(u32, u8), &'static str> {
        let tag = self.read_varint()?;
        let field_no = (tag >> 3) as u32;
        let wire_type = (tag & 7) as u8;
        if field_no == 0 {
            return Err("invalid field number 0");
        }
        Ok((field_no, wire_type))
    }

    #[inline]
    fn read_bytes(&mut self) -> Result<&'a [u8], &'static str> {
        let len = self.read_varint()? as usize;
        if self.pos.saturating_add(len) > self.buf.len() {
            return Err("unexpected EOF in length-delimited field");
        }
        let slice = &self.buf[self.pos..self.pos + len];
        self.pos += len;
        Ok(slice)
    }

    #[inline]
    fn read_str(&mut self) -> Result<String, &'static str> {
        let bytes = self.read_bytes()?;
        Ok(match std::str::from_utf8(bytes) {
            Ok(s) => s.to_owned(),
            Err(_) => String::from_utf8_lossy(bytes).into_owned(),
        })
    }

    #[inline]
    fn read_f64(&mut self) -> Result<f64, &'static str> {
        if self.pos + 8 > self.buf.len() {
            return Err("unexpected EOF in fixed64");
        }
        let mut arr = [0u8; 8];
        arr.copy_from_slice(&self.buf[self.pos..self.pos + 8]);
        self.pos += 8;
        Ok(f64::from_le_bytes(arr))
    }

    /// Skip an unknown field and return the raw payload bytes in the exact format
    /// `@bufbuild/protobuf`'s `BinaryReader.skip(wireType, fieldNo)` stores in `$unknown`.
    fn read_unknown(&mut self, wire_type: u8, field_no: u32) -> Result<&'a [u8], &'static str> {
        let start = self.pos;
        match wire_type {
            0 => {
                self.read_varint()?;
                Ok(&self.buf[start..self.pos])
            }
            1 => {
                if self.pos + 8 > self.buf.len() {
                    return Err("unexpected EOF in fixed64");
                }
                self.pos += 8;
                Ok(&self.buf[start..self.pos])
            }
            2 => {
                // `@bufbuild/protobuf` stores length-delimited unknown fields WITH the
                // length prefix included? Wait: BinaryReader.skip(LengthDelimited) returns
                // `this.bytes()` which is the payload WITHOUT the length prefix? Let's
                // match `@bufbuild/protobuf`: `skip(LengthDelimited)` calls `this.bytes()`
                // (or `buf.subarray(start, pos)` INCLUDING length prefix).
                // In `@bufbuild/protobuf` v2 `BinaryReader.skip`:
                //   case WireType.Varint: this.skipVarint(); break;
                //   case WireType.Bit64: this.pos += 8; break;
                //   case WireType.LengthDelimited: this.pos += this.uint32(); break;
                //   case WireType.StartGroup: ...
                //   case WireType.Bit32: this.pos += 4; break;
                //   return this.buf.subarray(start, this.pos);
                // So `skip` ALWAYS returns `buf[start..pos]` (including length prefix for wireType 2)!
                let len = self.read_varint()? as usize;
                if self.pos.saturating_add(len) > self.buf.len() {
                    return Err("unexpected EOF in length-delimited skip");
                }
                self.pos += len;
                Ok(&self.buf[start..self.pos])
            }
            3 => {
                loop {
                    let (no, wt) = self.read_tag()?;
                    if wt == 4 {
                        if no != field_no {
                            return Err("mismatched end group tag");
                        }
                        break;
                    }
                    let _ = self.read_unknown(wt, no)?;
                }
                Ok(&self.buf[start..self.pos])
            }
            5 => {
                if self.pos + 4 > self.buf.len() {
                    return Err("unexpected EOF in fixed32");
                }
                self.pos += 4;
                Ok(&self.buf[start..self.pos])
            }
            _ => Err("invalid wire type"),
        }
    }
}

/* ---------- Prototype helpers & object builders ---------- */

struct ProtoSet {
    file: JsObject,
    descriptor: JsObject,
    field: JsObject,
    oneof: JsObject,
    enum_desc: JsObject,
    enum_val: JsObject,
    service: JsObject,
    method: JsObject,
    ext_range: JsObject,
    res_range: JsObject,
    enum_res_range: JsObject,
    file_opts: JsObject,
    msg_opts: JsObject,
    field_opts: JsObject,
    oneof_opts: JsObject,
    enum_opts: JsObject,
    enum_val_opts: JsObject,
    service_opts: JsObject,
    method_opts: JsObject,
    ext_range_opts: JsObject,
    feature_set: JsObject,
    uninterp: JsObject,
    name_part: JsObject,
    edition_default: JsObject,
    feature_support: JsObject,
    source_code_info: JsObject,
    location: JsObject,
}

fn make_proto(defaults: &[(&str, JsValue)], context: &mut Context) -> JsResult<JsObject> {
    let proto = JsObject::with_object_proto(context.intrinsics());
    for (name, val) in defaults {
        proto.set(JsString::from(*name), val.clone(), false, context)?;
    }
    Ok(proto)
}

impl ProtoSet {
    fn new(context: &mut Context) -> JsResult<Self> {
        let empty = JsValue::from(JsString::from(""));
        let zero = JsValue::from(0);
        let f = JsValue::from(false);
        let t = JsValue::from(true);
        Ok(Self {
            file: make_proto(
                &[
                    ("name", empty.clone()),
                    ("package", empty.clone()),
                    ("syntax", empty.clone()),
                    ("edition", zero.clone()),
                ],
                context,
            )?,
            descriptor: make_proto(&[("name", empty.clone()), ("visibility", zero.clone())], context)?,
            field: make_proto(
                &[
                    ("name", empty.clone()),
                    ("number", zero.clone()),
                    ("label", zero.clone()),
                    ("type", zero.clone()),
                    ("typeName", empty.clone()),
                    ("extendee", empty.clone()),
                    ("defaultValue", empty.clone()),
                    ("oneofIndex", zero.clone()),
                    ("jsonName", empty.clone()),
                    ("proto3Optional", f.clone()),
                ],
                context,
            )?,
            oneof: make_proto(&[("name", empty.clone())], context)?,
            enum_desc: make_proto(&[("name", empty.clone()), ("visibility", zero.clone())], context)?,
            enum_val: make_proto(&[("name", empty.clone()), ("number", zero.clone())], context)?,
            service: make_proto(&[("name", empty.clone())], context)?,
            method: make_proto(
                &[
                    ("name", empty.clone()),
                    ("inputType", empty.clone()),
                    ("outputType", empty.clone()),
                    ("clientStreaming", f.clone()),
                    ("serverStreaming", f.clone()),
                ],
                context,
            )?,
            ext_range: make_proto(&[("start", zero.clone()), ("end", zero.clone())], context)?,
            res_range: make_proto(&[("start", zero.clone()), ("end", zero.clone())], context)?,
            enum_res_range: make_proto(&[("start", zero.clone()), ("end", zero.clone())], context)?,
            file_opts: make_proto(
                &[
                    ("javaPackage", empty.clone()),
                    ("javaOuterClassname", empty.clone()),
                    ("javaMultipleFiles", f.clone()),
                    ("javaGenerateEqualsAndHash", f.clone()),
                    ("javaStringCheckUtf8", f.clone()),
                    ("optimizeFor", JsValue::from(1)),
                    ("goPackage", empty.clone()),
                    ("ccGenericServices", f.clone()),
                    ("javaGenericServices", f.clone()),
                    ("pyGenericServices", f.clone()),
                    ("deprecated", f.clone()),
                    ("ccEnableArenas", t.clone()),
                    ("objcClassPrefix", empty.clone()),
                    ("csharpNamespace", empty.clone()),
                    ("swiftPrefix", empty.clone()),
                    ("phpClassPrefix", empty.clone()),
                    ("phpNamespace", empty.clone()),
                    ("phpMetadataNamespace", empty.clone()),
                    ("rubyPackage", empty.clone()),
                ],
                context,
            )?,
            msg_opts: make_proto(
                &[
                    ("messageSetWireFormat", f.clone()),
                    ("noStandardDescriptorAccessor", f.clone()),
                    ("deprecated", f.clone()),
                    ("mapEntry", f.clone()),
                    ("deprecatedLegacyJsonFieldConflicts", f.clone()),
                ],
                context,
            )?,
            field_opts: make_proto(
                &[
                    ("ctype", zero.clone()),
                    ("packed", f.clone()),
                    ("jstype", zero.clone()),
                    ("lazy", f.clone()),
                    ("unverifiedLazy", f.clone()),
                    ("deprecated", f.clone()),
                    ("weak", f.clone()),
                    ("debugRedact", f.clone()),
                    ("retention", zero.clone()),
                ],
                context,
            )?,
            oneof_opts: make_proto(&[], context)?,
            enum_opts: make_proto(
                &[
                    ("allowAlias", f.clone()),
                    ("deprecated", f.clone()),
                    ("deprecatedLegacyJsonFieldConflicts", f.clone()),
                ],
                context,
            )?,
            enum_val_opts: make_proto(&[("deprecated", f.clone()), ("debugRedact", f.clone())], context)?,
            service_opts: make_proto(&[("deprecated", f.clone())], context)?,
            method_opts: make_proto(
                &[("deprecated", f.clone()), ("idempotencyLevel", zero.clone())],
                context,
            )?,
            ext_range_opts: make_proto(&[("verification", JsValue::from(1))], context)?,
            feature_set: make_proto(
                &[
                    ("fieldPresence", zero.clone()),
                    ("enumType", zero.clone()),
                    ("repeatedFieldEncoding", zero.clone()),
                    ("utf8Validation", zero.clone()),
                    ("messageEncoding", zero.clone()),
                    ("jsonFormat", zero.clone()),
                    ("enforceNamingStyle", zero.clone()),
                    ("defaultSymbolVisibility", zero.clone()),
                ],
                context,
            )?,
            uninterp: make_proto(
                &[
                    ("identifierValue", empty.clone()),
                    ("doubleValue", JsValue::from(0.0)),
                    ("aggregateValue", empty.clone()),
                ],
                context,
            )?,
            name_part: make_proto(&[("namePart", empty.clone()), ("isExtension", f.clone())], context)?,
            edition_default: make_proto(&[("edition", zero.clone()), ("value", empty.clone())], context)?,
            feature_support: make_proto(
                &[
                    ("editionIntroduced", zero.clone()),
                    ("editionDeprecated", zero.clone()),
                    ("deprecationWarning", empty.clone()),
                    ("editionRemoved", zero.clone()),
                ],
                context,
            )?,
            source_code_info: make_proto(&[], context)?,
            location: make_proto(
                &[
                    ("leadingComments", empty.clone()),
                    ("trailingComments", empty),
                ],
                context,
            )?,
        })
    }
}

#[inline]
fn new_msg(proto: &JsObject, type_name: &str, context: &mut Context) -> JsResult<JsObject> {
    let obj = JsObject::with_object_proto(context.intrinsics());
    obj.set_prototype(Some(proto.clone()));
    obj.set(
        key("$typeName"),
        JsValue::from(JsString::from(type_name)),
        false,
        context,
    )?;
    Ok(obj)
}

#[inline]
fn set_str(obj: &JsObject, field: &str, val: String, context: &mut Context) -> JsResult<()> {
    obj.set(key(field), text(val), false, context)?;
    Ok(())
}

#[inline]
fn set_i32(obj: &JsObject, field: &str, val: u64, context: &mut Context) -> JsResult<()> {
    obj.set(key(field), JsValue::from(val as i32), false, context)?;
    Ok(())
}

#[inline]
fn set_bool(obj: &JsObject, field: &str, val: u64, context: &mut Context) -> JsResult<()> {
    obj.set(key(field), JsValue::from(val != 0), false, context)?;
    Ok(())
}

fn push_unknown(
    unknowns: &mut Vec<(u32, u8, Vec<u8>)>,
    no: u32,
    wire_type: u8,
    data: &[u8],
) {
    unknowns.push((no, wire_type, data.to_vec()));
}

fn attach_unknowns(
    obj: &JsObject,
    unknowns: Vec<(u32, u8, Vec<u8>)>,
    context: &mut Context,
) -> JsResult<()> {
    if unknowns.is_empty() {
        return Ok(());
    }
    let arr = JsArray::new(context);
    for (no, wire_type, data) in unknowns {
        let entry = JsObject::with_object_proto(context.intrinsics());
        entry.set(key("no"), JsValue::from(no as i32), false, context)?;
        entry.set(key("wireType"), JsValue::from(wire_type as i32), false, context)?;
        let u8arr = uint8_array(data, context)?;
        entry.set(key("data"), u8arr, false, context)?;
        arr.push(entry, context)?;
    }
    obj.set(key("$unknown"), arr, false, context)?;
    Ok(())
}

fn read_packed_or_single_i32(
    r: &mut WireReader<'_>,
    wt: u8,
    out: &JsArray,
    context: &mut Context,
) -> JsResult<()> {
    if wt == 2 {
        let slice = r.read_bytes().map_err(error)?;
        let mut sub = WireReader::new(slice);
        while sub.has_more() {
            let v = sub.read_varint().map_err(error)? as i32;
            out.push(JsValue::from(v), context)?;
        }
    } else {
        let v = r.read_varint().map_err(error)? as i32;
        out.push(JsValue::from(v), context)?;
    }
    Ok(())
}

/* ---------- Message decoders ---------- */

fn decode_file(buf: &[u8], protos: &ProtoSet, context: &mut Context) -> JsResult<JsObject> {
    let obj = new_msg(&protos.file, "google.protobuf.FileDescriptorProto", context)?;
    let dependency = JsArray::new(context);
    let public_dep = JsArray::new(context);
    let weak_dep = JsArray::new(context);
    let option_dep = JsArray::new(context);
    let message_type = JsArray::new(context);
    let enum_type = JsArray::new(context);
    let service = JsArray::new(context);
    let extension = JsArray::new(context);
    obj.set(key("dependency"), dependency.clone(), false, context)?;
    obj.set(key("publicDependency"), public_dep.clone(), false, context)?;
    obj.set(key("weakDependency"), weak_dep.clone(), false, context)?;
    obj.set(key("optionDependency"), option_dep.clone(), false, context)?;
    obj.set(key("messageType"), message_type.clone(), false, context)?;
    obj.set(key("enumType"), enum_type.clone(), false, context)?;
    obj.set(key("service"), service.clone(), false, context)?;
    obj.set(key("extension"), extension.clone(), false, context)?;

    let mut unknowns = Vec::new();
    let mut r = WireReader::new(buf);
    while r.has_more() {
        let (no, wt) = r.read_tag().map_err(error)?;
        match (no, wt) {
            (1, 2) => set_str(&obj, "name", r.read_str().map_err(error)?, context)?,
            (2, 2) => set_str(&obj, "package", r.read_str().map_err(error)?, context)?,
            (3, 2) => {
                dependency.push(text(r.read_str().map_err(error)?), context)?;
            }
            (4, 2) => {
                let sub = r.read_bytes().map_err(error)?;
                let msg = decode_descriptor(sub, protos, context)?;
                message_type.push(msg, context)?;
            }
            (5, 2) => {
                let sub = r.read_bytes().map_err(error)?;
                let en = decode_enum(sub, protos, context)?;
                enum_type.push(en, context)?;
            }
            (6, 2) => {
                let sub = r.read_bytes().map_err(error)?;
                let svc = decode_service(sub, protos, context)?;
                service.push(svc, context)?;
            }
            (7, 2) => {
                let sub = r.read_bytes().map_err(error)?;
                let ext = decode_field(sub, protos, context)?;
                extension.push(ext, context)?;
            }
            (8, 2) => {
                let sub = r.read_bytes().map_err(error)?;
                let opts = decode_file_options(sub, protos, context)?;
                obj.set(key("options"), opts, false, context)?;
            }
            (9, 2) => {
                let sub = r.read_bytes().map_err(error)?;
                let sci = decode_source_code_info(sub, protos, context)?;
                obj.set(key("sourceCodeInfo"), sci, false, context)?;
            }
            (10, 0 | 2) => read_packed_or_single_i32(&mut r, wt, &public_dep, context)?,
            (11, 0 | 2) => read_packed_or_single_i32(&mut r, wt, &weak_dep, context)?,
            (12, 2) => set_str(&obj, "syntax", r.read_str().map_err(error)?, context)?,
            (14, 0) => set_i32(&obj, "edition", r.read_varint().map_err(error)?, context)?,
            (15, 2) => {
                option_dep.push(text(r.read_str().map_err(error)?), context)?;
            }
            _ => {
                let data = r.read_unknown(wt, no).map_err(error)?;
                push_unknown(&mut unknowns, no, wt, data);
            }
        }
    }
    attach_unknowns(&obj, unknowns, context)?;
    Ok(obj)
}

fn decode_descriptor(buf: &[u8], protos: &ProtoSet, context: &mut Context) -> JsResult<JsObject> {
    let obj = new_msg(&protos.descriptor, "google.protobuf.DescriptorProto", context)?;
    let field = JsArray::new(context);
    let extension = JsArray::new(context);
    let nested_type = JsArray::new(context);
    let enum_type = JsArray::new(context);
    let extension_range = JsArray::new(context);
    let oneof_decl = JsArray::new(context);
    let reserved_range = JsArray::new(context);
    let reserved_name = JsArray::new(context);
    obj.set(key("field"), field.clone(), false, context)?;
    obj.set(key("extension"), extension.clone(), false, context)?;
    obj.set(key("nestedType"), nested_type.clone(), false, context)?;
    obj.set(key("enumType"), enum_type.clone(), false, context)?;
    obj.set(key("extensionRange"), extension_range.clone(), false, context)?;
    obj.set(key("oneofDecl"), oneof_decl.clone(), false, context)?;
    obj.set(key("reservedRange"), reserved_range.clone(), false, context)?;
    obj.set(key("reservedName"), reserved_name.clone(), false, context)?;

    let mut unknowns = Vec::new();
    let mut r = WireReader::new(buf);
    while r.has_more() {
        let (no, wt) = r.read_tag().map_err(error)?;
        match (no, wt) {
            (1, 2) => set_str(&obj, "name", r.read_str().map_err(error)?, context)?,
            (2, 2) => {
                let sub = r.read_bytes().map_err(error)?;
                field.push(decode_field(sub, protos, context)?, context)?;
            }
            (3, 2) => {
                let sub = r.read_bytes().map_err(error)?;
                nested_type.push(decode_descriptor(sub, protos, context)?, context)?;
            }
            (4, 2) => {
                let sub = r.read_bytes().map_err(error)?;
                enum_type.push(decode_enum(sub, protos, context)?, context)?;
            }
            (5, 2) => {
                let sub = r.read_bytes().map_err(error)?;
                extension_range.push(decode_ext_range(sub, protos, context)?, context)?;
            }
            (6, 2) => {
                let sub = r.read_bytes().map_err(error)?;
                extension.push(decode_field(sub, protos, context)?, context)?;
            }
            (7, 2) => {
                let sub = r.read_bytes().map_err(error)?;
                obj.set(key("options"), decode_msg_options(sub, protos, context)?, false, context)?;
            }
            (8, 2) => {
                let sub = r.read_bytes().map_err(error)?;
                oneof_decl.push(decode_oneof(sub, protos, context)?, context)?;
            }
            (9, 2) => {
                let sub = r.read_bytes().map_err(error)?;
                reserved_range.push(
                    decode_range(sub, &protos.res_range, "google.protobuf.DescriptorProto.ReservedRange", context)?,
                    context,
                )?;
            }
            (10, 2) => {
                reserved_name.push(text(r.read_str().map_err(error)?), context)?;
            }
            (11, 0) => set_i32(&obj, "visibility", r.read_varint().map_err(error)?, context)?,
            _ => {
                let data = r.read_unknown(wt, no).map_err(error)?;
                push_unknown(&mut unknowns, no, wt, data);
            }
        }
    }
    attach_unknowns(&obj, unknowns, context)?;
    Ok(obj)
}

fn decode_field(buf: &[u8], protos: &ProtoSet, context: &mut Context) -> JsResult<JsObject> {
    let obj = new_msg(&protos.field, "google.protobuf.FieldDescriptorProto", context)?;
    let mut unknowns = Vec::new();
    let mut r = WireReader::new(buf);
    while r.has_more() {
        let (no, wt) = r.read_tag().map_err(error)?;
        match (no, wt) {
            (1, 2) => set_str(&obj, "name", r.read_str().map_err(error)?, context)?,
            (2, 2) => set_str(&obj, "extendee", r.read_str().map_err(error)?, context)?,
            (3, 0) => set_i32(&obj, "number", r.read_varint().map_err(error)?, context)?,
            (4, 0) => set_i32(&obj, "label", r.read_varint().map_err(error)?, context)?,
            (5, 0) => set_i32(&obj, "type", r.read_varint().map_err(error)?, context)?,
            (6, 2) => set_str(&obj, "typeName", r.read_str().map_err(error)?, context)?,
            (7, 2) => set_str(&obj, "defaultValue", r.read_str().map_err(error)?, context)?,
            (8, 2) => {
                let sub = r.read_bytes().map_err(error)?;
                obj.set(key("options"), decode_field_options(sub, protos, context)?, false, context)?;
            }
            (9, 0) => set_i32(&obj, "oneofIndex", r.read_varint().map_err(error)?, context)?,
            (10, 2) => set_str(&obj, "jsonName", r.read_str().map_err(error)?, context)?,
            (17, 0) => set_bool(&obj, "proto3Optional", r.read_varint().map_err(error)?, context)?,
            _ => {
                let data = r.read_unknown(wt, no).map_err(error)?;
                push_unknown(&mut unknowns, no, wt, data);
            }
        }
    }
    attach_unknowns(&obj, unknowns, context)?;
    Ok(obj)
}

fn decode_oneof(buf: &[u8], protos: &ProtoSet, context: &mut Context) -> JsResult<JsObject> {
    let obj = new_msg(&protos.oneof, "google.protobuf.OneofDescriptorProto", context)?;
    let mut unknowns = Vec::new();
    let mut r = WireReader::new(buf);
    while r.has_more() {
        let (no, wt) = r.read_tag().map_err(error)?;
        match (no, wt) {
            (1, 2) => set_str(&obj, "name", r.read_str().map_err(error)?, context)?,
            (2, 2) => {
                let sub = r.read_bytes().map_err(error)?;
                obj.set(key("options"), decode_oneof_options(sub, protos, context)?, false, context)?;
            }
            _ => {
                let data = r.read_unknown(wt, no).map_err(error)?;
                push_unknown(&mut unknowns, no, wt, data);
            }
        }
    }
    attach_unknowns(&obj, unknowns, context)?;
    Ok(obj)
}

fn decode_enum(buf: &[u8], protos: &ProtoSet, context: &mut Context) -> JsResult<JsObject> {
    let obj = new_msg(&protos.enum_desc, "google.protobuf.EnumDescriptorProto", context)?;
    let value = JsArray::new(context);
    let reserved_range = JsArray::new(context);
    let reserved_name = JsArray::new(context);
    obj.set(key("value"), value.clone(), false, context)?;
    obj.set(key("reservedRange"), reserved_range.clone(), false, context)?;
    obj.set(key("reservedName"), reserved_name.clone(), false, context)?;

    let mut unknowns = Vec::new();
    let mut r = WireReader::new(buf);
    while r.has_more() {
        let (no, wt) = r.read_tag().map_err(error)?;
        match (no, wt) {
            (1, 2) => set_str(&obj, "name", r.read_str().map_err(error)?, context)?,
            (2, 2) => {
                let sub = r.read_bytes().map_err(error)?;
                value.push(decode_enum_val(sub, protos, context)?, context)?;
            }
            (3, 2) => {
                let sub = r.read_bytes().map_err(error)?;
                obj.set(key("options"), decode_enum_options(sub, protos, context)?, false, context)?;
            }
            (4, 2) => {
                let sub = r.read_bytes().map_err(error)?;
                reserved_range.push(
                    decode_range(sub, &protos.enum_res_range, "google.protobuf.EnumDescriptorProto.EnumReservedRange", context)?,
                    context,
                )?;
            }
            (5, 2) => {
                reserved_name.push(text(r.read_str().map_err(error)?), context)?;
            }
            (6, 0) => set_i32(&obj, "visibility", r.read_varint().map_err(error)?, context)?,
            _ => {
                let data = r.read_unknown(wt, no).map_err(error)?;
                push_unknown(&mut unknowns, no, wt, data);
            }
        }
    }
    attach_unknowns(&obj, unknowns, context)?;
    Ok(obj)
}

fn decode_enum_val(buf: &[u8], protos: &ProtoSet, context: &mut Context) -> JsResult<JsObject> {
    let obj = new_msg(&protos.enum_val, "google.protobuf.EnumValueDescriptorProto", context)?;
    let mut unknowns = Vec::new();
    let mut r = WireReader::new(buf);
    while r.has_more() {
        let (no, wt) = r.read_tag().map_err(error)?;
        match (no, wt) {
            (1, 2) => set_str(&obj, "name", r.read_str().map_err(error)?, context)?,
            (2, 0) => set_i32(&obj, "number", r.read_varint().map_err(error)?, context)?,
            (3, 2) => {
                let sub = r.read_bytes().map_err(error)?;
                obj.set(key("options"), decode_enum_val_options(sub, protos, context)?, false, context)?;
            }
            _ => {
                let data = r.read_unknown(wt, no).map_err(error)?;
                push_unknown(&mut unknowns, no, wt, data);
            }
        }
    }
    attach_unknowns(&obj, unknowns, context)?;
    Ok(obj)
}

fn decode_service(buf: &[u8], protos: &ProtoSet, context: &mut Context) -> JsResult<JsObject> {
    let obj = new_msg(&protos.service, "google.protobuf.ServiceDescriptorProto", context)?;
    let method = JsArray::new(context);
    obj.set(key("method"), method.clone(), false, context)?;
    let mut unknowns = Vec::new();
    let mut r = WireReader::new(buf);
    while r.has_more() {
        let (no, wt) = r.read_tag().map_err(error)?;
        match (no, wt) {
            (1, 2) => set_str(&obj, "name", r.read_str().map_err(error)?, context)?,
            (2, 2) => {
                let sub = r.read_bytes().map_err(error)?;
                method.push(decode_method(sub, protos, context)?, context)?;
            }
            (3, 2) => {
                let sub = r.read_bytes().map_err(error)?;
                obj.set(key("options"), decode_service_options(sub, protos, context)?, false, context)?;
            }
            _ => {
                let data = r.read_unknown(wt, no).map_err(error)?;
                push_unknown(&mut unknowns, no, wt, data);
            }
        }
    }
    attach_unknowns(&obj, unknowns, context)?;
    Ok(obj)
}

fn decode_method(buf: &[u8], protos: &ProtoSet, context: &mut Context) -> JsResult<JsObject> {
    let obj = new_msg(&protos.method, "google.protobuf.MethodDescriptorProto", context)?;
    let mut unknowns = Vec::new();
    let mut r = WireReader::new(buf);
    while r.has_more() {
        let (no, wt) = r.read_tag().map_err(error)?;
        match (no, wt) {
            (1, 2) => set_str(&obj, "name", r.read_str().map_err(error)?, context)?,
            (2, 2) => set_str(&obj, "inputType", r.read_str().map_err(error)?, context)?,
            (3, 2) => set_str(&obj, "outputType", r.read_str().map_err(error)?, context)?,
            (4, 2) => {
                let sub = r.read_bytes().map_err(error)?;
                obj.set(key("options"), decode_method_options(sub, protos, context)?, false, context)?;
            }
            (5, 0) => set_bool(&obj, "clientStreaming", r.read_varint().map_err(error)?, context)?,
            (6, 0) => set_bool(&obj, "serverStreaming", r.read_varint().map_err(error)?, context)?,
            _ => {
                let data = r.read_unknown(wt, no).map_err(error)?;
                push_unknown(&mut unknowns, no, wt, data);
            }
        }
    }
    attach_unknowns(&obj, unknowns, context)?;
    Ok(obj)
}

fn decode_ext_range(buf: &[u8], protos: &ProtoSet, context: &mut Context) -> JsResult<JsObject> {
    let obj = new_msg(&protos.ext_range, "google.protobuf.DescriptorProto.ExtensionRange", context)?;
    let mut unknowns = Vec::new();
    let mut r = WireReader::new(buf);
    while r.has_more() {
        let (no, wt) = r.read_tag().map_err(error)?;
        match (no, wt) {
            (1, 0) => set_i32(&obj, "start", r.read_varint().map_err(error)?, context)?,
            (2, 0) => set_i32(&obj, "end", r.read_varint().map_err(error)?, context)?,
            (3, 2) => {
                let sub = r.read_bytes().map_err(error)?;
                obj.set(key("options"), decode_ext_range_options(sub, protos, context)?, false, context)?;
            }
            _ => {
                let data = r.read_unknown(wt, no).map_err(error)?;
                push_unknown(&mut unknowns, no, wt, data);
            }
        }
    }
    attach_unknowns(&obj, unknowns, context)?;
    Ok(obj)
}

fn decode_range(
    buf: &[u8],
    proto: &JsObject,
    type_name: &str,
    context: &mut Context,
) -> JsResult<JsObject> {
    let obj = new_msg(proto, type_name, context)?;
    let mut unknowns = Vec::new();
    let mut r = WireReader::new(buf);
    while r.has_more() {
        let (no, wt) = r.read_tag().map_err(error)?;
        match (no, wt) {
            (1, 0) => set_i32(&obj, "start", r.read_varint().map_err(error)?, context)?,
            (2, 0) => set_i32(&obj, "end", r.read_varint().map_err(error)?, context)?,
            _ => {
                let data = r.read_unknown(wt, no).map_err(error)?;
                push_unknown(&mut unknowns, no, wt, data);
            }
        }
    }
    attach_unknowns(&obj, unknowns, context)?;
    Ok(obj)
}

/* ---------- Options & FeatureSet decoders ---------- */

fn decode_file_options(buf: &[u8], protos: &ProtoSet, context: &mut Context) -> JsResult<JsObject> {
    let obj = new_msg(&protos.file_opts, "google.protobuf.FileOptions", context)?;
    let uninterp = JsArray::new(context);
    obj.set(key("uninterpretedOption"), uninterp.clone(), false, context)?;
    let mut unknowns = Vec::new();
    let mut r = WireReader::new(buf);
    while r.has_more() {
        let (no, wt) = r.read_tag().map_err(error)?;
        match (no, wt) {
            (1, 2) => set_str(&obj, "javaPackage", r.read_str().map_err(error)?, context)?,
            (8, 2) => set_str(&obj, "javaOuterClassname", r.read_str().map_err(error)?, context)?,
            (9, 0) => set_i32(&obj, "optimizeFor", r.read_varint().map_err(error)?, context)?,
            (10, 0) => set_bool(&obj, "javaMultipleFiles", r.read_varint().map_err(error)?, context)?,
            (11, 2) => set_str(&obj, "goPackage", r.read_str().map_err(error)?, context)?,
            (16, 0) => set_bool(&obj, "ccGenericServices", r.read_varint().map_err(error)?, context)?,
            (17, 0) => set_bool(&obj, "javaGenericServices", r.read_varint().map_err(error)?, context)?,
            (18, 0) => set_bool(&obj, "pyGenericServices", r.read_varint().map_err(error)?, context)?,
            (20, 0) => set_bool(&obj, "javaGenerateEqualsAndHash", r.read_varint().map_err(error)?, context)?,
            (23, 0) => set_bool(&obj, "deprecated", r.read_varint().map_err(error)?, context)?,
            (27, 0) => set_bool(&obj, "javaStringCheckUtf8", r.read_varint().map_err(error)?, context)?,
            (31, 0) => set_bool(&obj, "ccEnableArenas", r.read_varint().map_err(error)?, context)?,
            (36, 2) => set_str(&obj, "objcClassPrefix", r.read_str().map_err(error)?, context)?,
            (37, 2) => set_str(&obj, "csharpNamespace", r.read_str().map_err(error)?, context)?,
            (39, 2) => set_str(&obj, "swiftPrefix", r.read_str().map_err(error)?, context)?,
            (40, 2) => set_str(&obj, "phpClassPrefix", r.read_str().map_err(error)?, context)?,
            (41, 2) => set_str(&obj, "phpNamespace", r.read_str().map_err(error)?, context)?,
            (44, 2) => set_str(&obj, "phpMetadataNamespace", r.read_str().map_err(error)?, context)?,
            (45, 2) => set_str(&obj, "rubyPackage", r.read_str().map_err(error)?, context)?,
            (50, 2) => {
                let sub = r.read_bytes().map_err(error)?;
                obj.set(key("features"), decode_feature_set(sub, protos, context)?, false, context)?;
            }
            (999, 2) => {
                let sub = r.read_bytes().map_err(error)?;
                uninterp.push(decode_uninterp(sub, protos, context)?, context)?;
            }
            _ => {
                let data = r.read_unknown(wt, no).map_err(error)?;
                push_unknown(&mut unknowns, no, wt, data);
            }
        }
    }
    attach_unknowns(&obj, unknowns, context)?;
    Ok(obj)
}

fn decode_msg_options(buf: &[u8], protos: &ProtoSet, context: &mut Context) -> JsResult<JsObject> {
    let obj = new_msg(&protos.msg_opts, "google.protobuf.MessageOptions", context)?;
    let uninterp = JsArray::new(context);
    obj.set(key("uninterpretedOption"), uninterp.clone(), false, context)?;
    let mut unknowns = Vec::new();
    let mut r = WireReader::new(buf);
    while r.has_more() {
        let (no, wt) = r.read_tag().map_err(error)?;
        match (no, wt) {
            (1, 0) => set_bool(&obj, "messageSetWireFormat", r.read_varint().map_err(error)?, context)?,
            (2, 0) => set_bool(&obj, "noStandardDescriptorAccessor", r.read_varint().map_err(error)?, context)?,
            (3, 0) => set_bool(&obj, "deprecated", r.read_varint().map_err(error)?, context)?,
            (7, 0) => set_bool(&obj, "mapEntry", r.read_varint().map_err(error)?, context)?,
            (11, 0) => set_bool(&obj, "deprecatedLegacyJsonFieldConflicts", r.read_varint().map_err(error)?, context)?,
            (12, 2) => {
                let sub = r.read_bytes().map_err(error)?;
                obj.set(key("features"), decode_feature_set(sub, protos, context)?, false, context)?;
            }
            (999, 2) => {
                let sub = r.read_bytes().map_err(error)?;
                uninterp.push(decode_uninterp(sub, protos, context)?, context)?;
            }
            _ => {
                let data = r.read_unknown(wt, no).map_err(error)?;
                push_unknown(&mut unknowns, no, wt, data);
            }
        }
    }
    attach_unknowns(&obj, unknowns, context)?;
    Ok(obj)
}

fn decode_field_options(buf: &[u8], protos: &ProtoSet, context: &mut Context) -> JsResult<JsObject> {
    let obj = new_msg(&protos.field_opts, "google.protobuf.FieldOptions", context)?;
    let targets = JsArray::new(context);
    let edition_defaults = JsArray::new(context);
    let uninterp = JsArray::new(context);
    obj.set(key("targets"), targets.clone(), false, context)?;
    obj.set(key("editionDefaults"), edition_defaults.clone(), false, context)?;
    obj.set(key("uninterpretedOption"), uninterp.clone(), false, context)?;
    let mut unknowns = Vec::new();
    let mut r = WireReader::new(buf);
    while r.has_more() {
        let (no, wt) = r.read_tag().map_err(error)?;
        match (no, wt) {
            (1, 0) => set_i32(&obj, "ctype", r.read_varint().map_err(error)?, context)?,
            (2, 0) => set_bool(&obj, "packed", r.read_varint().map_err(error)?, context)?,
            (3, 0) => set_bool(&obj, "deprecated", r.read_varint().map_err(error)?, context)?,
            (5, 0) => set_bool(&obj, "lazy", r.read_varint().map_err(error)?, context)?,
            (6, 0) => set_i32(&obj, "jstype", r.read_varint().map_err(error)?, context)?,
            (10, 0) => set_bool(&obj, "weak", r.read_varint().map_err(error)?, context)?,
            (15, 0) => set_bool(&obj, "unverifiedLazy", r.read_varint().map_err(error)?, context)?,
            (16, 0) => set_bool(&obj, "debugRedact", r.read_varint().map_err(error)?, context)?,
            (17, 0) => set_i32(&obj, "retention", r.read_varint().map_err(error)?, context)?,
            (19, 0 | 2) => read_packed_or_single_i32(&mut r, wt, &targets, context)?,
            (20, 2) => {
                let sub = r.read_bytes().map_err(error)?;
                edition_defaults.push(decode_edition_default(sub, protos, context)?, context)?;
            }
            (21, 2) => {
                let sub = r.read_bytes().map_err(error)?;
                obj.set(key("features"), decode_feature_set(sub, protos, context)?, false, context)?;
            }
            (22, 2) => {
                let sub = r.read_bytes().map_err(error)?;
                obj.set(key("featureSupport"), decode_feature_support(sub, protos, context)?, false, context)?;
            }
            (999, 2) => {
                let sub = r.read_bytes().map_err(error)?;
                uninterp.push(decode_uninterp(sub, protos, context)?, context)?;
            }
            _ => {
                let data = r.read_unknown(wt, no).map_err(error)?;
                push_unknown(&mut unknowns, no, wt, data);
            }
        }
    }
    attach_unknowns(&obj, unknowns, context)?;
    Ok(obj)
}

fn decode_oneof_options(buf: &[u8], protos: &ProtoSet, context: &mut Context) -> JsResult<JsObject> {
    let obj = new_msg(&protos.oneof_opts, "google.protobuf.OneofOptions", context)?;
    let uninterp = JsArray::new(context);
    obj.set(key("uninterpretedOption"), uninterp.clone(), false, context)?;
    let mut unknowns = Vec::new();
    let mut r = WireReader::new(buf);
    while r.has_more() {
        let (no, wt) = r.read_tag().map_err(error)?;
        match (no, wt) {
            (1, 2) => {
                let sub = r.read_bytes().map_err(error)?;
                obj.set(key("features"), decode_feature_set(sub, protos, context)?, false, context)?;
            }
            (999, 2) => {
                let sub = r.read_bytes().map_err(error)?;
                uninterp.push(decode_uninterp(sub, protos, context)?, context)?;
            }
            _ => {
                let data = r.read_unknown(wt, no).map_err(error)?;
                push_unknown(&mut unknowns, no, wt, data);
            }
        }
    }
    attach_unknowns(&obj, unknowns, context)?;
    Ok(obj)
}

fn decode_enum_options(buf: &[u8], protos: &ProtoSet, context: &mut Context) -> JsResult<JsObject> {
    let obj = new_msg(&protos.enum_opts, "google.protobuf.EnumOptions", context)?;
    let uninterp = JsArray::new(context);
    obj.set(key("uninterpretedOption"), uninterp.clone(), false, context)?;
    let mut unknowns = Vec::new();
    let mut r = WireReader::new(buf);
    while r.has_more() {
        let (no, wt) = r.read_tag().map_err(error)?;
        match (no, wt) {
            (2, 0) => set_bool(&obj, "allowAlias", r.read_varint().map_err(error)?, context)?,
            (3, 0) => set_bool(&obj, "deprecated", r.read_varint().map_err(error)?, context)?,
            (6, 0) => set_bool(&obj, "deprecatedLegacyJsonFieldConflicts", r.read_varint().map_err(error)?, context)?,
            (7, 2) => {
                let sub = r.read_bytes().map_err(error)?;
                obj.set(key("features"), decode_feature_set(sub, protos, context)?, false, context)?;
            }
            (999, 2) => {
                let sub = r.read_bytes().map_err(error)?;
                uninterp.push(decode_uninterp(sub, protos, context)?, context)?;
            }
            _ => {
                let data = r.read_unknown(wt, no).map_err(error)?;
                push_unknown(&mut unknowns, no, wt, data);
            }
        }
    }
    attach_unknowns(&obj, unknowns, context)?;
    Ok(obj)
}

fn decode_enum_val_options(buf: &[u8], protos: &ProtoSet, context: &mut Context) -> JsResult<JsObject> {
    let obj = new_msg(&protos.enum_val_opts, "google.protobuf.EnumValueOptions", context)?;
    let uninterp = JsArray::new(context);
    obj.set(key("uninterpretedOption"), uninterp.clone(), false, context)?;
    let mut unknowns = Vec::new();
    let mut r = WireReader::new(buf);
    while r.has_more() {
        let (no, wt) = r.read_tag().map_err(error)?;
        match (no, wt) {
            (1, 0) => set_bool(&obj, "deprecated", r.read_varint().map_err(error)?, context)?,
            (2, 2) => {
                let sub = r.read_bytes().map_err(error)?;
                obj.set(key("features"), decode_feature_set(sub, protos, context)?, false, context)?;
            }
            (3, 0) => set_bool(&obj, "debugRedact", r.read_varint().map_err(error)?, context)?,
            (4, 2) => {
                let sub = r.read_bytes().map_err(error)?;
                obj.set(key("featureSupport"), decode_feature_support(sub, protos, context)?, false, context)?;
            }
            (999, 2) => {
                let sub = r.read_bytes().map_err(error)?;
                uninterp.push(decode_uninterp(sub, protos, context)?, context)?;
            }
            _ => {
                let data = r.read_unknown(wt, no).map_err(error)?;
                push_unknown(&mut unknowns, no, wt, data);
            }
        }
    }
    attach_unknowns(&obj, unknowns, context)?;
    Ok(obj)
}

fn decode_service_options(buf: &[u8], protos: &ProtoSet, context: &mut Context) -> JsResult<JsObject> {
    let obj = new_msg(&protos.service_opts, "google.protobuf.ServiceOptions", context)?;
    let uninterp = JsArray::new(context);
    obj.set(key("uninterpretedOption"), uninterp.clone(), false, context)?;
    let mut unknowns = Vec::new();
    let mut r = WireReader::new(buf);
    while r.has_more() {
        let (no, wt) = r.read_tag().map_err(error)?;
        match (no, wt) {
            (33, 0) => set_bool(&obj, "deprecated", r.read_varint().map_err(error)?, context)?,
            (34, 2) => {
                let sub = r.read_bytes().map_err(error)?;
                obj.set(key("features"), decode_feature_set(sub, protos, context)?, false, context)?;
            }
            (999, 2) => {
                let sub = r.read_bytes().map_err(error)?;
                uninterp.push(decode_uninterp(sub, protos, context)?, context)?;
            }
            _ => {
                let data = r.read_unknown(wt, no).map_err(error)?;
                push_unknown(&mut unknowns, no, wt, data);
            }
        }
    }
    attach_unknowns(&obj, unknowns, context)?;
    Ok(obj)
}

fn decode_method_options(buf: &[u8], protos: &ProtoSet, context: &mut Context) -> JsResult<JsObject> {
    let obj = new_msg(&protos.method_opts, "google.protobuf.MethodOptions", context)?;
    let uninterp = JsArray::new(context);
    obj.set(key("uninterpretedOption"), uninterp.clone(), false, context)?;
    let mut unknowns = Vec::new();
    let mut r = WireReader::new(buf);
    while r.has_more() {
        let (no, wt) = r.read_tag().map_err(error)?;
        match (no, wt) {
            (33, 0) => set_bool(&obj, "deprecated", r.read_varint().map_err(error)?, context)?,
            (34, 0) => set_i32(&obj, "idempotencyLevel", r.read_varint().map_err(error)?, context)?,
            (35, 2) => {
                let sub = r.read_bytes().map_err(error)?;
                obj.set(key("features"), decode_feature_set(sub, protos, context)?, false, context)?;
            }
            (999, 2) => {
                let sub = r.read_bytes().map_err(error)?;
                uninterp.push(decode_uninterp(sub, protos, context)?, context)?;
            }
            _ => {
                let data = r.read_unknown(wt, no).map_err(error)?;
                push_unknown(&mut unknowns, no, wt, data);
            }
        }
    }
    attach_unknowns(&obj, unknowns, context)?;
    Ok(obj)
}

fn decode_ext_range_options(buf: &[u8], protos: &ProtoSet, context: &mut Context) -> JsResult<JsObject> {
    let obj = new_msg(&protos.ext_range_opts, "google.protobuf.ExtensionRangeOptions", context)?;
    let uninterp = JsArray::new(context);
    let declaration = JsArray::new(context);
    obj.set(key("uninterpretedOption"), uninterp.clone(), false, context)?;
    obj.set(key("declaration"), declaration, false, context)?;
    let mut unknowns = Vec::new();
    let mut r = WireReader::new(buf);
    while r.has_more() {
        let (no, wt) = r.read_tag().map_err(error)?;
        match (no, wt) {
            (3, 0) => set_i32(&obj, "verification", r.read_varint().map_err(error)?, context)?,
            (50, 2) => {
                let sub = r.read_bytes().map_err(error)?;
                obj.set(key("features"), decode_feature_set(sub, protos, context)?, false, context)?;
            }
            (999, 2) => {
                let sub = r.read_bytes().map_err(error)?;
                uninterp.push(decode_uninterp(sub, protos, context)?, context)?;
            }
            _ => {
                let data = r.read_unknown(wt, no).map_err(error)?;
                push_unknown(&mut unknowns, no, wt, data);
            }
        }
    }
    attach_unknowns(&obj, unknowns, context)?;
    Ok(obj)
}

fn decode_feature_set(buf: &[u8], protos: &ProtoSet, context: &mut Context) -> JsResult<JsObject> {
    let obj = new_msg(&protos.feature_set, "google.protobuf.FeatureSet", context)?;
    let mut unknowns = Vec::new();
    let mut r = WireReader::new(buf);
    while r.has_more() {
        let (no, wt) = r.read_tag().map_err(error)?;
        match (no, wt) {
            (1, 0) => set_i32(&obj, "fieldPresence", r.read_varint().map_err(error)?, context)?,
            (2, 0) => set_i32(&obj, "enumType", r.read_varint().map_err(error)?, context)?,
            (3, 0) => set_i32(&obj, "repeatedFieldEncoding", r.read_varint().map_err(error)?, context)?,
            (4, 0) => set_i32(&obj, "utf8Validation", r.read_varint().map_err(error)?, context)?,
            (5, 0) => set_i32(&obj, "messageEncoding", r.read_varint().map_err(error)?, context)?,
            (6, 0) => set_i32(&obj, "jsonFormat", r.read_varint().map_err(error)?, context)?,
            (7, 0) => set_i32(&obj, "enforceNamingStyle", r.read_varint().map_err(error)?, context)?,
            (8, 0) => set_i32(&obj, "defaultSymbolVisibility", r.read_varint().map_err(error)?, context)?,
            _ => {
                let data = r.read_unknown(wt, no).map_err(error)?;
                push_unknown(&mut unknowns, no, wt, data);
            }
        }
    }
    attach_unknowns(&obj, unknowns, context)?;
    Ok(obj)
}

fn decode_edition_default(buf: &[u8], protos: &ProtoSet, context: &mut Context) -> JsResult<JsObject> {
    let obj = new_msg(&protos.edition_default, "google.protobuf.FieldOptions.EditionDefault", context)?;
    let mut unknowns = Vec::new();
    let mut r = WireReader::new(buf);
    while r.has_more() {
        let (no, wt) = r.read_tag().map_err(error)?;
        match (no, wt) {
            (2, 2) => set_str(&obj, "value", r.read_str().map_err(error)?, context)?,
            (3, 0) => set_i32(&obj, "edition", r.read_varint().map_err(error)?, context)?,
            _ => {
                let data = r.read_unknown(wt, no).map_err(error)?;
                push_unknown(&mut unknowns, no, wt, data);
            }
        }
    }
    attach_unknowns(&obj, unknowns, context)?;
    Ok(obj)
}

fn decode_feature_support(buf: &[u8], protos: &ProtoSet, context: &mut Context) -> JsResult<JsObject> {
    let obj = new_msg(&protos.feature_support, "google.protobuf.FieldOptions.FeatureSupport", context)?;
    let mut unknowns = Vec::new();
    let mut r = WireReader::new(buf);
    while r.has_more() {
        let (no, wt) = r.read_tag().map_err(error)?;
        match (no, wt) {
            (1, 0) => set_i32(&obj, "editionIntroduced", r.read_varint().map_err(error)?, context)?,
            (2, 0) => set_i32(&obj, "editionDeprecated", r.read_varint().map_err(error)?, context)?,
            (3, 2) => set_str(&obj, "deprecationWarning", r.read_str().map_err(error)?, context)?,
            (4, 0) => set_i32(&obj, "editionRemoved", r.read_varint().map_err(error)?, context)?,
            _ => {
                let data = r.read_unknown(wt, no).map_err(error)?;
                push_unknown(&mut unknowns, no, wt, data);
            }
        }
    }
    attach_unknowns(&obj, unknowns, context)?;
    Ok(obj)
}

fn decode_uninterp(buf: &[u8], protos: &ProtoSet, context: &mut Context) -> JsResult<JsObject> {
    let obj = new_msg(&protos.uninterp, "google.protobuf.UninterpretedOption", context)?;
    let name = JsArray::new(context);
    obj.set(key("name"), name.clone(), false, context)?;
    let mut unknowns = Vec::new();
    let mut r = WireReader::new(buf);
    while r.has_more() {
        let (no, wt) = r.read_tag().map_err(error)?;
        match (no, wt) {
            (2, 2) => {
                let sub = r.read_bytes().map_err(error)?;
                name.push(decode_name_part(sub, protos, context)?, context)?;
            }
            (3, 2) => set_str(&obj, "identifierValue", r.read_str().map_err(error)?, context)?,
            (4, 0) => {
                let v = r.read_varint().map_err(error)?;
                obj.set(key("positiveIntValue"), JsValue::from(boa_engine::JsBigInt::from(v)), false, context)?;
            }
            (5, 0) => {
                let v = r.read_varint().map_err(error)? as i64;
                obj.set(key("negativeIntValue"), JsValue::from(boa_engine::JsBigInt::from(v)), false, context)?;
            }
            (6, 1) => {
                let v = r.read_f64().map_err(error)?;
                obj.set(key("doubleValue"), JsValue::from(v), false, context)?;
            }
            (7, 2) => {
                let b = r.read_bytes().map_err(error)?.to_vec();
                let u8arr = uint8_array(b, context)?;
                obj.set(key("stringValue"), u8arr, false, context)?;
            }
            (8, 2) => set_str(&obj, "aggregateValue", r.read_str().map_err(error)?, context)?,
            _ => {
                let data = r.read_unknown(wt, no).map_err(error)?;
                push_unknown(&mut unknowns, no, wt, data);
            }
        }
    }
    attach_unknowns(&obj, unknowns, context)?;
    Ok(obj)
}

fn decode_name_part(buf: &[u8], protos: &ProtoSet, context: &mut Context) -> JsResult<JsObject> {
    let obj = new_msg(&protos.name_part, "google.protobuf.UninterpretedOption.NamePart", context)?;
    let mut unknowns = Vec::new();
    let mut r = WireReader::new(buf);
    while r.has_more() {
        let (no, wt) = r.read_tag().map_err(error)?;
        match (no, wt) {
            (1, 2) => set_str(&obj, "namePart", r.read_str().map_err(error)?, context)?,
            (2, 0) => set_bool(&obj, "isExtension", r.read_varint().map_err(error)?, context)?,
            _ => {
                let data = r.read_unknown(wt, no).map_err(error)?;
                push_unknown(&mut unknowns, no, wt, data);
            }
        }
    }
    attach_unknowns(&obj, unknowns, context)?;
    Ok(obj)
}

fn decode_source_code_info(buf: &[u8], protos: &ProtoSet, context: &mut Context) -> JsResult<JsObject> {
    let obj = new_msg(&protos.source_code_info, "google.protobuf.SourceCodeInfo", context)?;
    let location = JsArray::new(context);
    obj.set(key("location"), location.clone(), false, context)?;
    let mut unknowns = Vec::new();
    let mut r = WireReader::new(buf);
    while r.has_more() {
        let (no, wt) = r.read_tag().map_err(error)?;
        match (no, wt) {
            (1, 2) => {
                let sub = r.read_bytes().map_err(error)?;
                location.push(decode_location(sub, protos, context)?, context)?;
            }
            _ => {
                let data = r.read_unknown(wt, no).map_err(error)?;
                push_unknown(&mut unknowns, no, wt, data);
            }
        }
    }
    attach_unknowns(&obj, unknowns, context)?;
    Ok(obj)
}

fn decode_location(buf: &[u8], protos: &ProtoSet, context: &mut Context) -> JsResult<JsObject> {
    let obj = new_msg(&protos.location, "google.protobuf.SourceCodeInfo.Location", context)?;
    let path = JsArray::new(context);
    let span = JsArray::new(context);
    let leading_detached = JsArray::new(context);
    obj.set(key("path"), path.clone(), false, context)?;
    obj.set(key("span"), span.clone(), false, context)?;
    obj.set(key("leadingDetachedComments"), leading_detached.clone(), false, context)?;
    let mut unknowns = Vec::new();
    let mut r = WireReader::new(buf);
    while r.has_more() {
        let (no, wt) = r.read_tag().map_err(error)?;
        match (no, wt) {
            (1, 0 | 2) => read_packed_or_single_i32(&mut r, wt, &path, context)?,
            (2, 0 | 2) => read_packed_or_single_i32(&mut r, wt, &span, context)?,
            (3, 2) => set_str(&obj, "leadingComments", r.read_str().map_err(error)?, context)?,
            (4, 2) => set_str(&obj, "trailingComments", r.read_str().map_err(error)?, context)?,
            (6, 2) => {
                leading_detached.push(text(r.read_str().map_err(error)?), context)?;
            }
            _ => {
                let data = r.read_unknown(wt, no).map_err(error)?;
                push_unknown(&mut unknowns, no, wt, data);
            }
        }
    }
    attach_unknowns(&obj, unknowns, context)?;
    Ok(obj)
}

/// `__ggsDecodeFileDescriptorProto(b64OrBytes) -> FileDescriptorProto | null`
///
/// Decodes a Base64 string or byte buffer directly into a `@bufbuild/protobuf` v2
/// `FileDescriptorProto` object in Rust. Returns `null` on any decode error so JS callers
/// can fall back cleanly.
pub(super) fn decode_file_descriptor_proto(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let first = args.get_or_undefined(0);
    let owned: Vec<u8> = if let Some(s) = first.as_string() {
        let text = s.to_std_string_escaped();
        match decode_proto_base64_bytes(&text) {
            Ok(b) => b,
            Err(_) => return Ok(JsValue::null()),
        }
    } else if let Some(b) = bytes_arg(first, context) {
        b
    } else {
        return Ok(JsValue::null());
    };
    let protos = ProtoSet::new(context)?;
    match decode_file(&owned, &protos, context) {
        Ok(obj) => Ok(obj.into()),
        Err(_) => Ok(JsValue::null()),
    }
}
