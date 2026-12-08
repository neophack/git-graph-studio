//! The `__ggs*` natives the JS prelude layers over: process facts, timers, the log and
//! dispatch registrations, and the addon's raw crossing.

use std::time::{SystemTime, UNIX_EPOCH};

use boa_engine::object::builtins::{JsArrayBuffer, JsDataView, JsSharedArrayBuffer, JsTypedArray};
use boa_engine::string::{JsStr, JsStrVariant};
use boa_engine::{Context, JsArgs, JsError, JsNativeError, JsObject, JsResult, JsString, JsValue};
use serde_json::{json, Value};

use super::support::*;
use crate::{key, text, with_state};

#[inline]
fn encode_hex_latin1(bytes: &[u8]) -> JsString {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = vec![0u8; bytes.len() * 2];
    for (i, &b) in bytes.iter().enumerate() {
        out[i * 2] = HEX[(b >> 4) as usize];
        out[i * 2 + 1] = HEX[(b & 0x0f) as usize];
    }
    JsString::from(JsStr::latin1(&out))
}

/// the codec lives here instead of in byte-shuffling JavaScript (multi-byte text survives).
pub(super) fn utf8_encode(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let val = args.get_or_undefined(0);
    let js_str = match val.as_string() {
        Some(s) => s,
        None => val.to_string(context)?,
    };
    let bytes = match js_str.as_str().variant() {
        JsStrVariant::Latin1(slice) => {
            if slice.is_ascii() {
                slice.to_vec()
            } else {
                let mut out = Vec::with_capacity(slice.len() + slice.len() / 4);
                for &b in slice {
                    if b < 0x80 {
                        out.push(b);
                    } else {
                        out.push(0xC0 | (b >> 6));
                        out.push(0x80 | (b & 0x3F));
                    }
                }
                out
            }
        }
        JsStrVariant::Utf16(units) => {
            let mut out = Vec::with_capacity(units.len() * 2);
            for ch in std::char::decode_utf16(units.iter().copied()) {
                let c = ch.unwrap_or('\u{FFFD}');
                let mut buf = [0u8; 4];
                out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
            }
            out
        }
    };
    JsArrayBuffer::from_byte_block(crate::byte_block(bytes), context).map(JsValue::from)
}

/// UTF-8 bytes → text with lossy replacement, the mirror of [`utf8_encode`].
pub(super) fn utf8_decode(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let value = args.get_or_undefined(0).clone();
    let js_str = with_bytes_arg(&value, context, |bytes| {
        if bytes.is_ascii() {
            JsString::from(JsStr::latin1(bytes))
        } else {
            match std::str::from_utf8(bytes) {
                Ok(s) => JsString::from(s),
                Err(_) => JsString::from(String::from_utf8_lossy(bytes).as_ref()),
            }
        }
    })
    .ok_or_else(|| error("utf8 decode needs bytes"))?;
    Ok(JsValue::from(js_str))
}

/// The `crypto` builtin's random source: `(count) → bytes` from the OS generator — what
/// `randomBytes`, `randomUUID` and `getRandomValues` draw from (uuid-class libraries call
/// them at module load, so a throw here used to kill the whole activation).
pub(super) fn random_bytes(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let count = args.get_or_undefined(0).to_number(context)?;
    if !(0.0..=65536.0).contains(&count) || count.fract() != 0.0 {
        return Err(error(
            "random bytes: the count must be an integer in 0..=65536",
        ));
    }
    let mut bytes = vec![0u8; count as usize];
    getrandom::fill(&mut bytes).map_err(|e| error(format!("random bytes: {e}")))?;
    JsArrayBuffer::from_byte_block(crate::byte_block(bytes), context)
        .map(JsValue::from)
}

/// GGS-patch: PBKDF2 — `(password, salt, iterations, keylen, digest) → key bytes`, the
/// password and salt as bytes (Node accepts strings and Buffers; the prelude encodes a
/// string as UTF-8 before the crossing). The digests Node extensions name: sha1, sha256,
/// sha512; anything else throws Node's own "Invalid digest" error.
pub(super) fn pbkdf2(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let password = bytes_arg(args.get_or_undefined(0), context)
        .ok_or_else(|| error("pbkdf2: the password must be bytes"))?;
    let salt = bytes_arg(args.get_or_undefined(1), context)
        .ok_or_else(|| error("pbkdf2: the salt must be bytes"))?;
    let iterations = args.get_or_undefined(2).to_number(context)?;
    let keylen = args.get_or_undefined(3).to_number(context)?;
    if !(1.0..=u32::MAX as f64).contains(&iterations) || iterations.fract() != 0.0 {
        return Err(error("pbkdf2: iterations must be a positive integer"));
    }
    if !(0.0..=(1u64 << 30) as f64).contains(&keylen) || keylen.fract() != 0.0 {
        return Err(error("pbkdf2: keylen must be a non-negative integer"));
    }
    let digest = string_arg(args, 4, context).to_ascii_lowercase();
    let mut out = vec![0u8; keylen as usize];
    match digest.as_str() {
        "sha1" => ggs_codec::hmac::pbkdf2_hmac_sha1(&password, &salt, iterations as u32, &mut out),
        "sha256" => {
            ggs_codec::hmac::pbkdf2_hmac_sha256(&password, &salt, iterations as u32, &mut out)
        }
        "sha512" => {
            ggs_codec::hmac::pbkdf2_hmac_sha512(&password, &salt, iterations as u32, &mut out)
        }
        other => return Err(error(format!("Invalid digest: {other}"))),
    }
    array_buffer(out, context)
}

fn array_buffer(bytes: Vec<u8>, context: &mut Context) -> JsResult<JsValue> {
    JsArrayBuffer::from_byte_block(crate::byte_block(bytes), context)
        .map(JsValue::from)
}

/// The key and IV the GCM natives share, checked the way Node checks them. The IV is the
/// 96-bit form — the only one this runtime derives a counter for; a wrong length is a
/// thrown error, never the aes-gcm crate's slice-length panic.
fn gcm_key_iv(args: &[JsValue], context: &mut Context) -> JsResult<(Vec<u8>, [u8; 12])> {
    let key = bytes_arg(args.get_or_undefined(0), context)
        .ok_or_else(|| error("aes-gcm: the key must be bytes"))?;
    if !matches!(key.len(), 16 | 24 | 32) {
        return Err(error("Invalid key length"));
    }
    let iv = bytes_arg(args.get_or_undefined(1), context)
        .ok_or_else(|| error("aes-gcm: the iv must be bytes"))?;
    let iv: [u8; 12] = iv
        .try_into()
        .map_err(|_| error("aes-gcm: only 12-byte IVs are supported by this runtime"))?;
    Ok((key, iv))
}

/// One AES-GCM operation for whichever key size the bytes carry (128/192/256).
macro_rules! with_gcm {
    ($key:expr, |$cipher:ident| $body:expr) => {{
        use aes_gcm::aead::consts::U12;
        use aes_gcm::KeyInit as _;
        match $key.len() {
            16 => {
                let $cipher = aes_gcm::AesGcm::<aes_gcm::aes::Aes128, U12>::new_from_slice($key)
                    .map_err(|_| error("Invalid key length"))?;
                $body
            }
            24 => {
                let $cipher = aes_gcm::AesGcm::<aes_gcm::aes::Aes192, U12>::new_from_slice($key)
                    .map_err(|_| error("Invalid key length"))?;
                $body
            }
            _ => {
                let $cipher = aes_gcm::AesGcm::<aes_gcm::aes::Aes256, U12>::new_from_slice($key)
                    .map_err(|_| error("Invalid key length"))?;
                $body
            }
        }
    }};
}

/// GGS-patch: AES-GCM seal — `(key, iv, plaintext, aad)` → `ciphertext‖tag` bytes. The
/// prelude's `createCipheriv('aes-*-gcm')` seals once at `final` for the tag (its `update`
/// calls already answered the ciphertext through [`aes_gcm_ctr`]).
pub(super) fn aes_gcm_seal(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    use aes_gcm::aead::AeadInPlace as _;
    let (key, iv) = gcm_key_iv(args, context)?;
    let mut buffer = bytes_arg(args.get_or_undefined(2), context).unwrap_or_default();
    let aad = bytes_arg(args.get_or_undefined(3), context).unwrap_or_default();
    let tag = with_gcm!(&key, |cipher| cipher
        .encrypt_in_place_detached((&iv).into(), &aad, &mut buffer)
        .map_err(|_| error("aes-gcm: seal failed"))?);
    buffer.extend_from_slice(&tag);
    array_buffer(buffer, context)
}

/// GGS-patch: AES-GCM open — `(key, iv, ciphertext, tag, aad)` → plaintext bytes, or
/// Node's own authentication error (wrong key, tag or AAD; tampered data), never a panic.
pub(super) fn aes_gcm_open(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    use aes_gcm::aead::AeadInPlace as _;
    const AUTH_FAILED: &str = "Unsupported state or unable to authenticate data";
    let (key, iv) = gcm_key_iv(args, context)?;
    let mut buffer = bytes_arg(args.get_or_undefined(2), context).unwrap_or_default();
    let tag = bytes_arg(args.get_or_undefined(3), context).unwrap_or_default();
    let aad = bytes_arg(args.get_or_undefined(4), context).unwrap_or_default();
    let tag: [u8; 16] = tag.try_into().map_err(|_| error(AUTH_FAILED))?;
    with_gcm!(&key, |cipher| cipher
        .decrypt_in_place_detached((&iv).into(), &aad, &mut buffer, (&tag).into())
        .map_err(|_| error(AUTH_FAILED))?);
    array_buffer(buffer, context)
}

/// GGS-patch: GCM's keystream — `(key, iv, offset, data)` → `data` XOR the AES-CTR stream
/// GCM encrypts with (96-bit IV: counter block `iv‖2` for the first byte), started at
/// `offset` bytes into the message. This is what lets the prelude's `update()` answer its
/// ciphertext (or plaintext) as it goes, as Node's does, instead of all at `final()` —
/// code that keeps only `update`'s output (Node's GCM `final` answers nothing) works.
pub(super) fn aes_gcm_ctr(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    use aes_gcm::aes::cipher::{BlockEncrypt, KeyInit};
    let (key, iv) = gcm_key_iv(args, context)?;
    let offset = args.get_or_undefined(2).to_number(context)?;
    if !(0.0..=(1u64 << 36) as f64).contains(&offset) || offset.fract() != 0.0 {
        return Err(error("aes-gcm: bad stream offset"));
    }
    let offset = offset as u64;
    let mut data = bytes_arg(args.get_or_undefined(3), context).unwrap_or_default();
    // GCM's inc32: the low 32 bits count, wrapping; the first data block is J0 + 1 = 2.
    let mut counter = 2u32.wrapping_add((offset / 16) as u32);
    let mut skip = (offset % 16) as usize;
    let mut at = 0usize;
    macro_rules! stream {
        ($aes:ty) => {{
            let aes = <$aes>::new_from_slice(&key).map_err(|_| error("Invalid key length"))?;
            while at < data.len() {
                let mut block = aes_gcm::aes::Block::default();
                block[..12].copy_from_slice(&iv);
                block[12..].copy_from_slice(&counter.to_be_bytes());
                aes.encrypt_block(&mut block);
                for byte in &block[skip..] {
                    if at == data.len() {
                        break;
                    }
                    data[at] ^= byte;
                    at += 1;
                }
                skip = 0;
                counter = counter.wrapping_add(1);
            }
        }};
    }
    match key.len() {
        16 => stream!(aes_gcm::aes::Aes128),
        24 => stream!(aes_gcm::aes::Aes192),
        _ => stream!(aes_gcm::aes::Aes256),
    }
    array_buffer(data, context)
}

/// AES-128/192/256-CBC encrypt/decrypt — `(key, iv, data, decrypt, autoPadding) -> bytes`.
/// Supports standard PKCS#7 padding (or raw block-aligned mode when `autoPadding` is false).
pub(super) fn aes_cbc_crypt(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    use aes_gcm::aes::cipher::{BlockDecrypt, BlockEncrypt, KeyInit};
    let key = bytes_arg(args.get_or_undefined(0), context)
        .ok_or_else(|| error("aes-cbc: the key must be bytes"))?;
    if !matches!(key.len(), 16 | 24 | 32) {
        return Err(error("Invalid key length"));
    }
    let iv = bytes_arg(args.get_or_undefined(1), context)
        .ok_or_else(|| error("aes-cbc: the iv must be bytes"))?;
    let iv: [u8; 16] = iv
        .try_into()
        .map_err(|_| error("Invalid initialization vector"))?;
    let mut data = bytes_arg(args.get_or_undefined(2), context).unwrap_or_default();
    let decrypt = args.get_or_undefined(3).to_boolean();
    let auto_padding = if args.get_or_undefined(4).is_undefined() {
        true
    } else {
        args.get_or_undefined(4).to_boolean()
    };
    if !decrypt {
        if auto_padding {
            let pad = 16 - (data.len() % 16);
            data.resize(data.len() + pad, pad as u8);
        } else if !data.len().is_multiple_of(16) {
            return Err(error("wrong final block length"));
        }
        let mut prev = iv;
        macro_rules! enc_cbc {
            ($aes:ty) => {{
                let aes = <$aes>::new_from_slice(&key).map_err(|_| error("Invalid key length"))?;
                for chunk in data.chunks_exact_mut(16) {
                    for i in 0..16 {
                        chunk[i] ^= prev[i];
                    }
                    let block = aes_gcm::aes::Block::from_mut_slice(chunk);
                    aes.encrypt_block(block);
                    prev.copy_from_slice(chunk);
                }
            }};
        }
        match key.len() {
            16 => enc_cbc!(aes_gcm::aes::Aes128),
            24 => enc_cbc!(aes_gcm::aes::Aes192),
            _ => enc_cbc!(aes_gcm::aes::Aes256),
        }
        array_buffer(data, context)
    } else {
        if !data.len().is_multiple_of(16) || (auto_padding && data.is_empty()) {
            return Err(error("wrong final block length"));
        }
        let mut prev = iv;
        macro_rules! dec_cbc {
            ($aes:ty) => {{
                let aes = <$aes>::new_from_slice(&key).map_err(|_| error("Invalid key length"))?;
                for chunk in data.chunks_exact_mut(16) {
                    let mut ct = [0u8; 16];
                    ct.copy_from_slice(chunk);
                    let block = aes_gcm::aes::Block::from_mut_slice(chunk);
                    aes.decrypt_block(block);
                    for i in 0..16 {
                        chunk[i] ^= prev[i];
                    }
                    prev = ct;
                }
            }};
        }
        match key.len() {
            16 => dec_cbc!(aes_gcm::aes::Aes128),
            24 => dec_cbc!(aes_gcm::aes::Aes192),
            _ => dec_cbc!(aes_gcm::aes::Aes256),
        }
        if auto_padding {
            let pad = *data.last().unwrap_or(&0) as usize;
            if pad == 0 || pad > 16 || pad > data.len() {
                return Err(error("bad decrypt"));
            }
            if !data[data.len() - pad..].iter().all(|&b| b as usize == pad) {
                return Err(error("bad decrypt"));
            }
            data.truncate(data.len() - pad);
        }
        array_buffer(data, context)
    }
}

/// AES-128/192/256-CTR stream cipher — `(key, iv, offset, data) -> bytes`.
/// Uses standard 128-bit big-endian counter increment starting from `iv + floor(offset / 16)`.
pub(super) fn aes_ctr_crypt(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    use aes_gcm::aes::cipher::{BlockEncrypt, KeyInit};
    let key = bytes_arg(args.get_or_undefined(0), context)
        .ok_or_else(|| error("aes-ctr: the key must be bytes"))?;
    if !matches!(key.len(), 16 | 24 | 32) {
        return Err(error("Invalid key length"));
    }
    let iv = bytes_arg(args.get_or_undefined(1), context)
        .ok_or_else(|| error("aes-ctr: the iv must be bytes"))?;
    let iv: [u8; 16] = iv
        .try_into()
        .map_err(|_| error("Invalid initialization vector"))?;
    let offset = args.get_or_undefined(2).to_number(context)?;
    if !(0.0..=(1u64 << 50) as f64).contains(&offset) || offset.fract() != 0.0 {
        return Err(error("aes-ctr: bad stream offset"));
    }
    let offset = offset as u64;
    let mut data = bytes_arg(args.get_or_undefined(3), context).unwrap_or_default();
    let base_counter = u128::from_be_bytes(iv);
    let mut counter = base_counter.wrapping_add((offset / 16) as u128);
    let mut skip = (offset % 16) as usize;
    let mut at = 0usize;
    macro_rules! stream_ctr {
        ($aes:ty) => {{
            let aes = <$aes>::new_from_slice(&key).map_err(|_| error("Invalid key length"))?;
            while at < data.len() {
                let mut block = aes_gcm::aes::Block::default();
                block.copy_from_slice(&counter.to_be_bytes());
                aes.encrypt_block(&mut block);
                for byte in &block[skip..] {
                    if at == data.len() {
                        break;
                    }
                    data[at] ^= byte;
                    at += 1;
                }
                skip = 0;
                counter = counter.wrapping_add(1);
            }
        }};
    }
    match key.len() {
        16 => stream_ctr!(aes_gcm::aes::Aes128),
        24 => stream_ctr!(aes_gcm::aes::Aes192),
        _ => stream_ctr!(aes_gcm::aes::Aes256),
    }
    array_buffer(data, context)
}

/// Buffer's base64 / base64url rendering — `(bytes, url) → text`. Zero-copy slice read
/// and direct Latin-1 JsString output.
pub(super) fn base64_encode(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
    use base64::Engine as _;
    let url = args.get_or_undefined(1).to_boolean();
    let js_str = with_bytes_arg(args.get_or_undefined(0), context, |bytes| {
        let cap = bytes.len().div_ceil(3) * 4 + 4;
        let mut out = vec![0u8; cap];
        let written = if url {
            URL_SAFE_NO_PAD.encode_slice(bytes, &mut out).unwrap_or(0)
        } else {
            STANDARD.encode_slice(bytes, &mut out).unwrap_or(0)
        };
        JsString::from(JsStr::latin1(&out[..written]))
    })
    .ok_or_else(|| error("base64: needs bytes"))?;
    Ok(JsValue::from(js_str))
}

/// `Buffer.from(text, 'base64' | 'base64url')` — `(text) → bytes`, Node's lenient decode:
/// fast-path directly decodes clean standard base64 from the Latin-1 JsString buffer with
/// zero intermediate Vec allocation; falls back to lenient filtering only on non-standard input.
pub(super) fn base64_decode(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
    use base64::Engine as _;
    const FAST_STD: GeneralPurpose = GeneralPurpose::new(
        &base64::alphabet::STANDARD,
        GeneralPurposeConfig::new()
            .with_decode_allow_trailing_bits(true)
            .with_decode_padding_mode(DecodePaddingMode::Indifferent),
    );
    const LENIENT: GeneralPurpose = GeneralPurpose::new(
        &base64::alphabet::STANDARD,
        GeneralPurposeConfig::new()
            .with_decode_allow_trailing_bits(true)
            .with_decode_padding_mode(DecodePaddingMode::RequireNone),
    );
    let val = args.get_or_undefined(0);
    let js_str = match val.as_string() {
        Some(s) => s,
        None => val.to_string(context)?,
    };
    let decode_raw = |raw: &[u8]| -> Vec<u8> {
        if let Ok(decoded) = FAST_STD.decode(raw) {
            return decoded;
        }
        let mut clean: Vec<u8> = Vec::with_capacity(raw.len());
        for &byte in raw {
            match byte {
                b'=' => break,
                b'-' => clean.push(b'+'),
                b'_' => clean.push(b'/'),
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'+' | b'/' => clean.push(byte),
                _ => {}
            }
        }
        if clean.len() % 4 == 1 {
            clean.pop();
        }
        LENIENT.decode(&clean).unwrap_or_default()
    };
    let bytes = match js_str.as_str().variant() {
        JsStrVariant::Latin1(raw) => decode_raw(raw),
        JsStrVariant::Utf16(_) => {
            let s = js_str.to_std_string_escaped();
            decode_raw(s.as_bytes())
        }
    };
    array_buffer(bytes, context)
}

/// Native `btoa(text)` — validates Latin-1 (<= 0xFF) and base64-encodes directly in Rust.
pub(super) fn btoa_native(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    use base64::engine::general_purpose::STANDARD;
    use base64::Engine as _;
    let js_str = args.get_or_undefined(0).to_string(context)?;
    let encoded = match js_str.as_str().variant() {
        JsStrVariant::Latin1(bytes) => STANDARD.encode(bytes),
        JsStrVariant::Utf16(units) => {
            let mut bytes = Vec::with_capacity(units.len());
            for &unit in units {
                if unit > 0xFF {
                    return Err(error(
                        "btoa: the string contains characters outside of the Latin1 range",
                    ));
                }
                bytes.push(unit as u8);
            }
            STANDARD.encode(bytes)
        }
    };
    Ok(JsValue::from(JsString::from(JsStr::latin1(
        encoded.as_bytes(),
    ))))
}

/// Native `atob(text)` — strips ASCII whitespace, validates standard base64, decodes in
/// Rust, and returns a Latin-1 `JsString` directly without regex or JS char loops.
pub(super) fn atob_native(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
    use base64::Engine as _;
    const STRICT_NO_PAD: GeneralPurpose = GeneralPurpose::new(
        &base64::alphabet::STANDARD,
        GeneralPurposeConfig::new()
            .with_decode_allow_trailing_bits(true)
            .with_decode_padding_mode(DecodePaddingMode::Indifferent),
    );
    let input = string_arg(args, 0, context);
    let mut cleaned = Vec::with_capacity(input.len());
    let mut pad_count = 0usize;
    for byte in input.bytes() {
        match byte {
            b'\t' | b'\n' | 0x0C | b'\r' | b' ' => {}
            b'=' => {
                pad_count += 1;
                if pad_count > 2 {
                    return Err(error("atob: the string is not correctly encoded"));
                }
                cleaned.push(byte);
            }
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'+' | b'/' if pad_count == 0 => {
                cleaned.push(byte);
            }
            _ => return Err(error("atob: the string is not correctly encoded")),
        }
    }
    let unpadded_len = cleaned.len() - pad_count;
    if unpadded_len % 4 == 1 || (pad_count > 0 && cleaned.len() % 4 != 0) {
        return Err(error("atob: the string is not correctly encoded"));
    }
    let bytes = STRICT_NO_PAD
        .decode(&cleaned)
        .map_err(|_| error("atob: the string is not correctly encoded"))?;
    Ok(JsValue::from(JsString::from(JsStr::latin1(&bytes))))
}

/// Native Latin-1 / binary decode: bytes → Latin-1 `JsString` (single memcpy).
pub(super) fn latin1_decode(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let js_str = with_bytes_arg(args.get_or_undefined(0), context, |bytes| {
        JsString::from(JsStr::latin1(bytes))
    })
    .ok_or_else(|| error("latin1 decode needs bytes"))?;
    Ok(JsValue::from(js_str))
}

/// Native Latin-1 / ascii / binary encode: `JsString` → `ArrayBuffer` (low byte per unit).
pub(super) fn latin1_encode(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let val = args.get_or_undefined(0);
    let js_str = match val.as_string() {
        Some(s) => s,
        None => val.to_string(context)?,
    };
    let bytes: Vec<u8> = match js_str.as_str().variant() {
        JsStrVariant::Latin1(slice) => slice.to_vec(),
        JsStrVariant::Utf16(units) => units.iter().map(|&u| (u & 0xFF) as u8).collect(),
    };
    array_buffer(bytes, context)
}

/// Native hex encode: bytes → lowercase Latin-1 hex string (zero-copy input).
pub(super) fn hex_encode(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let js_str = with_bytes_arg(args.get_or_undefined(0), context, encode_hex_latin1)
        .ok_or_else(|| error("hex encode needs bytes"))?;
    Ok(JsValue::from(js_str))
}

/// Native hex decode: hex string → `ArrayBuffer` (256-entry LUT directly on Latin-1 slice).
pub(super) fn hex_decode(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    const HEX_LUT: [u8; 256] = {
        let mut t = [0xFFu8; 256];
        let mut i = 0;
        while i < 10 {
            t[(b'0' as usize) + i] = i as u8;
            i += 1;
        }
        let mut j = 0;
        while j < 6 {
            t[(b'a' as usize) + j] = (10 + j) as u8;
            t[(b'A' as usize) + j] = (10 + j) as u8;
            j += 1;
        }
        t
    };
    let decode_slice = |raw: &[u8]| -> Vec<u8> {
        let mut out = Vec::with_capacity(raw.len() / 2);
        let mut i = 0;
        let end = raw.len() & !1;
        while i < end {
            let hi = HEX_LUT[raw[i] as usize];
            let lo = HEX_LUT[raw[i + 1] as usize];
            if (hi | lo) & 0xF0 != 0 {
                break;
            }
            out.push((hi << 4) | lo);
            i += 2;
        }
        out
    };
    let val = args.get_or_undefined(0);
    let js_str = match val.as_string() {
        Some(s) => s,
        None => val.to_string(context)?,
    };
    let out = match js_str.as_str().variant() {
        JsStrVariant::Latin1(raw) => decode_slice(raw),
        JsStrVariant::Utf16(_) => {
            let s = js_str.to_std_string_escaped();
            decode_slice(s.as_bytes())
        }
    };
    array_buffer(out, context)
}

fn encode_digest_output(
    digest: &[u8],
    encoding: Option<&str>,
    context: &mut Context,
) -> JsResult<JsValue> {
    use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
    use base64::Engine as _;
    match encoding {
        Some("hex") => Ok(JsValue::from(encode_hex_latin1(digest))),
        Some("base64") => {
            let s = STANDARD.encode(digest);
            Ok(JsValue::from(JsString::from(JsStr::latin1(s.as_bytes()))))
        }
        Some("base64url") => {
            let s = URL_SAFE_NO_PAD.encode(digest);
            Ok(JsValue::from(JsString::from(JsStr::latin1(s.as_bytes()))))
        }
        Some("latin1") | Some("binary") => {
            Ok(JsValue::from(JsString::from(JsStr::latin1(digest))))
        }
        _ => array_buffer(digest.to_vec(), context),
    }
}

/// GGS-patch: HMAC — `(algorithm, key, data[, encoding]) → raw bytes or encoded string`.
/// Uses `ring::hmac` (hardware SHA-NI / ARMv8 Crypto) with zero-copy slice reads.
pub(super) fn hmac_bytes(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let algorithm = string_arg(args, 0, context)
        .to_ascii_lowercase()
        .replace('-', "");
    let ring_algo = match algorithm.as_str() {
        "sha1" => ring::hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY,
        "sha256" => ring::hmac::HMAC_SHA256,
        "sha384" => ring::hmac::HMAC_SHA384,
        "sha512" => ring::hmac::HMAC_SHA512,
        other => {
            return Err(JsError::from_native(
                JsNativeError::error().with_message(format!("Unknown HMAC digest {other}")),
            ))
        }
    };
    let ring_key = with_bytes_arg(args.get_or_undefined(1), context, |k| {
        ring::hmac::Key::new(ring_algo, k)
    })
    .ok_or_else(|| error("hmac: the key must be bytes"))?;
    let tag = with_bytes_arg(args.get_or_undefined(2), context, |data| {
        ring::hmac::sign(&ring_key, data)
    })
    .ok_or_else(|| error("hmac: the data must be bytes"))?;
    let enc_val = args.get_or_undefined(3);
    if enc_val.is_undefined() || enc_val.is_null() {
        return array_buffer(tag.as_ref().to_vec(), context);
    }
    let enc = enc_val
        .to_string(context)
        .map(|s| s.to_std_string_escaped())
        .unwrap_or_default();
    encode_digest_output(tag.as_ref(), Some(enc.as_str()), context)
}

/// Zero-copy Rust `Buffer.concat(list[, totalLength])` -> `ArrayBuffer`.
pub(super) fn buffer_concat(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let list_val = args.get_or_undefined(0);
    let Some(list_obj) = list_val.as_object() else {
        return Err(error("Buffer.concat: list must be an array"));
    };
    let len = list_obj.get(key("length"), context)?.to_length(context)? as usize;
    let mut items: Vec<JsValue> = Vec::with_capacity(len);
    let mut total = 0usize;
    for i in 0..len {
        let item = list_obj.get(i as u32, context)?;
        let item_len = with_bytes_arg(&item, context, |b| b.len())
            .ok_or_else(|| error("Buffer.concat: each element must be a Uint8Array/Buffer"))?;
        total = total.saturating_add(item_len);
        items.push(item);
    }
    let target_len = match args.get(1) {
        Some(v) if !v.is_undefined() => {
            let n = v.to_number(context)?;
            if n < 0.0 || !n.is_finite() {
                0
            } else {
                n as usize
            }
        }
        _ => total,
    };
    let mut out = Vec::with_capacity(target_len);
    let mut remaining = target_len;
    for item in &items {
        if remaining == 0 {
            break;
        }
        let _ = with_bytes_arg(item, context, |chunk| {
            let take = chunk.len().min(remaining);
            out.extend_from_slice(&chunk[..take]);
            remaining -= take;
        });
    }
    if out.len() < target_len {
        out.resize(target_len, 0);
    }
    array_buffer(out, context)
}

/// Native Rust `Buffer.prototype.indexOf` / `lastIndexOf` over raw byte slices.
pub(super) fn buffer_index_of(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let needle = bytes_arg(args.get_or_undefined(1), context)
        .ok_or_else(|| error("buffer indexOf: needle must be bytes"))?;
    let from_raw = args.get_or_undefined(2).to_number(context).unwrap_or(0.0);
    let last = args.get_or_undefined(3).to_boolean();
    let result = with_bytes_arg(args.get_or_undefined(0), context, |haystack| {
        let hlen = haystack.len();
        let nlen = needle.len();
        if nlen == 0 {
            let pos = if from_raw.is_nan() {
                if last { hlen } else { 0 }
            } else if from_raw < 0.0 {
                (hlen as f64 + from_raw).max(0.0) as usize
            } else {
                (from_raw as usize).min(hlen)
            };
            return pos as f64;
        }
        if nlen > hlen {
            return -1.0;
        }
        if !last {
            let start = if from_raw.is_nan() {
                0
            } else if from_raw < 0.0 {
                (hlen as f64 + from_raw).max(0.0) as usize
            } else {
                from_raw as usize
            };
            if start > hlen - nlen {
                return -1.0;
            }
            let found = if nlen == 1 {
                let b = needle[0];
                haystack[start..].iter().position(|&x| x == b).map(|i| start + i)
            } else {
                haystack[start..]
                    .windows(nlen)
                    .position(|w| w == needle.as_slice())
                    .map(|i| start + i)
            };
            found.map_or(-1.0, |i| i as f64)
        } else {
            let max_start = hlen - nlen;
            let from = if from_raw.is_nan() {
                max_start
            } else if from_raw < 0.0 {
                let v = hlen as f64 + from_raw;
                if v < 0.0 {
                    return -1.0;
                }
                (v as usize).min(max_start)
            } else {
                (from_raw as usize).min(max_start)
            };
            let found = if nlen == 1 {
                let b = needle[0];
                haystack[..=from].iter().rposition(|&x| x == b)
            } else {
                haystack[..=(from + nlen - 1)]
                    .windows(nlen)
                    .rposition(|w| w == needle.as_slice())
            };
            found.map_or(-1.0, |i| i as f64)
        }
    })
    .ok_or_else(|| error("buffer indexOf: haystack must be bytes"))?;
    Ok(JsValue::from(result))
}

/// Native Rust `Buffer.compare` (memcmp-speed lexicographical comparison, zero-copy).
pub(super) fn buffer_compare(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let arg0 = args.get_or_undefined(0).clone();
    let arg1 = args.get_or_undefined(1).clone();
    let b_copy = bytes_arg(&arg1, context)
        .ok_or_else(|| error("buffer compare: arg 1 must be bytes"))?;
    let ord = with_bytes_arg(&arg0, context, |a| match a.cmp(&b_copy) {
        std::cmp::Ordering::Less => -1,
        std::cmp::Ordering::Equal => 0,
        std::cmp::Ordering::Greater => 1,
    })
    .ok_or_else(|| error("buffer compare: arg 0 must be bytes"))?;
    Ok(JsValue::from(ord))
}

/// Native Rust `Buffer.prototype.equals` (memcmp-speed equality, zero-copy).
pub(super) fn buffer_equals(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let arg0 = args.get_or_undefined(0).clone();
    let arg1 = args.get_or_undefined(1).clone();
    let b_copy = bytes_arg(&arg1, context)
        .ok_or_else(|| error("buffer equals: arg 1 must be bytes"))?;
    let eq = with_bytes_arg(&arg0, context, |a| a == b_copy.as_slice())
        .ok_or_else(|| error("buffer equals: arg 0 must be bytes"))?;
    Ok(JsValue::from(eq))
}

/// GGS-patch: HMAC-SHA256 — `(key, data) → hex digest`.
pub(super) fn hmac_sha256_hex(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let ring_key = with_bytes_arg(args.get_or_undefined(0), context, |k| {
        ring::hmac::Key::new(ring::hmac::HMAC_SHA256, k)
    })
    .ok_or_else(|| error("hmac: the key must be bytes"))?;
    let tag = with_bytes_arg(args.get_or_undefined(1), context, |data| {
        ring::hmac::sign(&ring_key, data)
    })
    .ok_or_else(|| error("hmac: the data must be bytes"))?;
    Ok(JsValue::from(encode_hex_latin1(tag.as_ref())))
}

/// GGS-patch: HKDF-SHA256 (RFC 5869) — `(ikm, salt, info, length) → key bytes`, the
/// extract-and-expand the prelude's `hkdfSync` serves. An empty salt is the RFC's
/// zero-filled block, and `length` is bounded the way Node bounds it (255 × 32).
pub(super) fn hkdf_sha256(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let type_error = || error("hkdf: the inputs must be bytes");
    let ikm = bytes_arg(args.get_or_undefined(0), context).ok_or_else(type_error)?;
    let salt = bytes_arg(args.get_or_undefined(1), context).ok_or_else(type_error)?;
    let info = bytes_arg(args.get_or_undefined(2), context).ok_or_else(type_error)?;
    let length = args.get_or_undefined(3).to_number(context)?;
    if !(0.0..=8160.0).contains(&length) || length.fract() != 0.0 {
        return Err(error("hkdf: the length must be an integer in 0..=8160"));
    }
    let length = length as usize;
    // Extract: PRK = HMAC-SHA256(salt, IKM); the empty salt is 32 zero bytes.
    let prk = ggs_codec::hmac::hmac_sha256(&salt, &ikm);
    // Expand: T(1) = HMAC(PRK, info || 0x01); T(n) = HMAC(PRK, T(n-1) || info || n).
    let mut okm = Vec::with_capacity(length);
    let mut previous: Vec<u8> = Vec::new();
    for counter in 1u8..=255 {
        if okm.len() >= length {
            break;
        }
        let mut mac_input = Vec::with_capacity(previous.len() + info.len() + 1);
        mac_input.extend_from_slice(&previous);
        mac_input.extend_from_slice(&info);
        mac_input.push(counter);
        previous = ggs_codec::hmac::hmac_sha256(&prk, &mac_input);
        okm.extend_from_slice(&previous);
    }
    okm.truncate(length);
    array_buffer(okm, context)
}

/// The `crypto` builtin's hash native: `(algorithm, bytes[, encoding]) → digest`.
/// Uses `ring::digest` (hardware SHA-NI / ARMv8 Crypto) for sha1/sha256/sha384/sha512,
/// and unrolled zero-copy `ggs_codec::hash` for md5/sha224.
pub(super) fn digest_hex(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let algorithm = string_arg(args, 0, context)
        .to_ascii_lowercase()
        .replace('-', "");
    let enc_val = args.get_or_undefined(2);
    let encoding = if enc_val.is_undefined() || enc_val.is_null() {
        "hex".to_owned()
    } else {
        enc_val
            .to_string(context)
            .map(|s| s.to_std_string_escaped())
            .unwrap_or_else(|_| "hex".to_owned())
    };
    let ring_algo = match algorithm.as_str() {
        "sha1" => Some(&ring::digest::SHA1_FOR_LEGACY_USE_ONLY),
        "sha256" => Some(&ring::digest::SHA256),
        "sha384" => Some(&ring::digest::SHA384),
        "sha512" => Some(&ring::digest::SHA512),
        _ => None,
    };
    if let Some(algo) = ring_algo {
        let digest = with_bytes_arg(args.get_or_undefined(1), context, |data| {
            ring::digest::digest(algo, data)
        })
        .ok_or_else(|| error("digest needs bytes"))?;
        return encode_digest_output(
            digest.as_ref(),
            if encoding == "buffer" {
                None
            } else {
                Some(encoding.as_str())
            },
            context,
        );
    }
    #[cfg(target_os = "macos")]
    if algorithm == "md5" {
        unsafe extern "C" {
            fn CC_MD5(data: *const std::ffi::c_void, len: u32, md: *mut u8) -> *mut u8;
        }
        let digest = with_bytes_arg(args.get_or_undefined(1), context, |data| {
            if data.len() <= u32::MAX as usize {
                let mut out = [0u8; 16];
                unsafe {
                    CC_MD5(data.as_ptr().cast(), data.len() as u32, out.as_mut_ptr());
                }
                Some(out)
            } else {
                None
            }
        })
        .ok_or_else(|| error("digest needs bytes"))?;
        if let Some(out) = digest {
            return encode_digest_output(
                &out,
                if encoding == "buffer" {
                    None
                } else {
                    Some(encoding.as_str())
                },
                context,
            );
        }
    }
    let hex = with_bytes_arg(args.get_or_undefined(1), context, |data| {
        match algorithm.as_str() {
            "md5" => Ok(ggs_codec::hash::md5(data)),
            "sha224" => Ok(ggs_codec::hash::sha224(data)),
            other => Err(JsError::from_native(
                JsNativeError::error().with_message(format!("unsupported digest: {other}")),
            )),
        }
    })
    .ok_or_else(|| error("digest needs bytes"))??;
    Ok(JsValue::from(JsString::from(JsStr::latin1(hex.as_bytes()))))
}

fn read_u32_field(obj: &JsObject, name: &str, context: &mut Context) -> JsResult<u32> {
    let val = obj.get(key(name), context)?;
    if let Some(i) = val.as_i32() {
        return Ok(i as u32);
    }
    val.to_u32(context)
}

fn read_u32_or_usize_arg(args: &[JsValue], at: usize, context: &mut Context) -> JsResult<usize> {
    let val = args.get_or_undefined(at);
    if let Some(i) = val.as_i32() {
        if i >= 0 {
            return Ok(i as usize);
        }
    }
    Ok(val.to_u32(context)? as usize)
}

/// Native accelerator for `@noble/hashes` `SHA2_32B` (`SHA-256` / `SHA-224`) compression:
/// `__ggsSha256Compress(stateObj, viewOrBytes, offset, byteLen)`.
/// Reads `A..H` from `stateObj`, runs `ggs_codec::hash::sha256_compress` across every
/// full 64-byte block in `[offset .. offset + byteLen)` of `viewOrBytes` without copying,
/// and writes `A..H` back as signed `i32` values (matching `@noble/hashes`' `| 0` words).
pub(super) fn sha256_compress(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let state_obj = args
        .get_or_undefined(0)
        .as_object()
        .ok_or_else(|| error("sha256Compress needs state object"))?;
    let view_obj = args
        .get_or_undefined(1)
        .as_object()
        .ok_or_else(|| error("sha256Compress needs TypedArray or DataView"))?;
    let offset = read_u32_or_usize_arg(args, 2, context)?;
    let byte_len = read_u32_or_usize_arg(args, 3, context)?;

    const FIELDS: [&str; 8] = ["A", "B", "C", "D", "E", "F", "G", "H"];
    let mut state = [0u32; 8];
    for (slot, name) in state.iter_mut().zip(FIELDS) {
        *slot = read_u32_field(&state_obj, name, context)?;
    }

    let (buf_val, view_offset, view_len) = if let Ok(typed) = JsTypedArray::from_object(view_obj.clone())
    {
        let buf = typed.buffer(context)?;
        let off = typed.byte_offset(context)?;
        let len = typed.byte_length(context)?;
        (buf, off, len)
    } else if let Ok(dv) = JsDataView::from_object(view_obj.clone()) {
        let buf = dv.buffer(context)?;
        let off = dv.byte_offset(context)? as usize;
        let len = dv.byte_length(context)? as usize;
        (buf, off, len)
    } else {
        return Err(error("sha256Compress needs TypedArray or DataView"));
    };

    let end = offset
        .checked_add(byte_len)
        .filter(|&e| e <= view_len)
        .ok_or_else(|| error("sha256Compress offset/length out of bounds"))?;
    let abs_start = view_offset
        .checked_add(offset)
        .ok_or_else(|| error("sha256Compress offset overflow"))?;
    let abs_end = view_offset
        .checked_add(end)
        .ok_or_else(|| error("sha256Compress end overflow"))?;

    let buf_obj = buf_val
        .as_object()
        .ok_or_else(|| error("sha256Compress missing backing buffer"))?;
    if let Ok(ab) = JsArrayBuffer::from_object(buf_obj.clone()) {
        let data = ab
            .data()
            .ok_or_else(|| error("sha256Compress: ArrayBuffer is detached"))?;
        let slice = data
            .get(abs_start..abs_end)
            .ok_or_else(|| error("sha256Compress buffer slice out of bounds"))?;
        for chunk in slice.chunks_exact(64) {
            ggs_codec::hash::sha256_compress(&mut state, chunk);
        }
    } else if let Ok(sab) = JsSharedArrayBuffer::from_object(buf_obj) {
        let inner = sab.inner();
        let atomic_slice = inner
            .bytes(std::sync::atomic::Ordering::Relaxed)
            .get(abs_start..abs_end)
            .ok_or_else(|| error("sha256Compress shared buffer slice out of bounds"))?;
        let mut block = [0u8; 64];
        for chunk in atomic_slice.chunks_exact(64) {
            for (dst, src) in block.iter_mut().zip(chunk) {
                *dst = src.load(std::sync::atomic::Ordering::Relaxed);
            }
            ggs_codec::hash::sha256_compress(&mut state, &block);
        }
    } else {
        return Err(error("sha256Compress unsupported buffer"));
    }

    for (val, name) in state.iter().zip(FIELDS) {
        state_obj.set(key(name), JsValue::from(*val as i32), false, context)?;
    }
    Ok(JsValue::undefined())
}

pub(super) fn emit_log(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let level = string_arg(args, 0, context);
    let message = string_arg(args, 1, context);
    with_state(|state| state.log(&level, &message));
    Ok(JsValue::undefined())
}

pub(super) fn process_meta(
    _this: &JsValue,
    _args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let platform = if cfg!(target_os = "windows") {
        "win32"
    } else if cfg!(target_os = "macos") {
        "darwin"
    } else {
        "linux"
    };
    let arch = if cfg!(target_arch = "x86_64") {
        "x64"
    } else if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        std::env::consts::ARCH
    };
    let argv: Vec<String> = std::env::args().collect();
    let env: serde_json::Map<String, Value> = std::env::vars()
        .map(|(key, value)| (key, Value::from(value)))
        .collect();
    let meta = json!({
        "argv": argv,
        "env": Value::Object(env),
        "pid": std::process::id(),
        "platform": platform,
        "arch": arch,
        "version": "v22.0.0",
        "execPath": std::env::current_exe()
            .map(|p| p.display().to_string())
            .unwrap_or_default(),
    });
    JsValue::from_json(&meta, context)
}

pub(super) fn process_cwd(
    _this: &JsValue,
    _args: &[JsValue],
    _context: &mut Context,
) -> JsResult<JsValue> {
    let cwd = std::env::current_dir()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    Ok(text(cwd))
}

pub(super) fn process_chdir(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let dir = string_arg(args, 0, context);
    std::env::set_current_dir(&dir).map_err(|e| {
        let code = match e.kind() {
            std::io::ErrorKind::NotFound => "ENOENT",
            std::io::ErrorKind::PermissionDenied => "EACCES",
            std::io::ErrorKind::NotADirectory => "ENOTDIR",
            _ => "EIO",
        };
        error(format!("{code}: chdir '{dir}': {e}"))
    })?;
    Ok(JsValue::undefined())
}

/// `process.kill(pid, signal)` — Node's semantics, which every lock file this runtime
/// hosts checks: signal `0` probes liveness (true when the process exists, an `ESRCH`
/// error when it does not), a real signal terminates the process. Kimi Code's minidb
/// shard locks (`db.lock`) re-verify their holder this way on every open — without the
/// call answering, an unknown liveness reads as "alive", every write batch failed with
/// "partial writes possible", and the session index never persisted again (the chat
/// dead-ending on the poisoned store, 2026-12-05). Answers `[ok, code]` — the prelude
/// shapes the Node error.
pub(super) fn process_kill(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let pid = args
        .first()
        .and_then(|v| v.as_number())
        .map(|n| n as i64)
        .unwrap_or(0);
    let signal = match args.get(1) {
        Some(v) if !v.is_undefined() && !v.is_null() => match v.as_string() {
            Some(s) => s.to_std_string_escaped(),
            None => v.to_string(context).map(|s| s.to_std_string_escaped())?,
        },
        _ => String::from("SIGTERM"),
    };

    #[cfg(target_os = "windows")]
    {
        use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_INVALID_PARAMETER};
        use windows_sys::Win32::System::Threading::{OpenProcess, TerminateProcess};
        const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
        const PROCESS_TERMINATE: u32 = 0x0001;
        let probe_only = signal == "0";
        if !probe_only && signal != "SIGTERM" && signal != "SIGKILL" && signal != "SIGINT" {
            return answer(false, "EINVAL", context);
        }
        let wants_terminate = !probe_only;
        let access = if wants_terminate {
            PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION
        } else {
            PROCESS_QUERY_LIMITED_INFORMATION
        };
        let handle = unsafe { OpenProcess(access, 0, pid.unsigned_abs() as u32) };
        if handle.is_null() {
            let code = if unsafe { GetLastError() } == ERROR_INVALID_PARAMETER {
                "ESRCH"
            } else {
                "EPERM"
            };
            return answer(false, code, context);
        }
        if wants_terminate {
            // Fire-and-forget, the way a signal is: the request crossed, not a wait.
            unsafe { TerminateProcess(handle, 1) };
        }
        unsafe { CloseHandle(handle) };
        answer(true, "", context)
    }

    #[cfg(not(target_os = "windows"))]
    {
        let unix_signal = match signal.as_str() {
            "0" => 0,
            "SIGINT" => libc::SIGINT,
            "SIGTERM" => libc::SIGTERM,
            "SIGKILL" => libc::SIGKILL,
            _ => return answer(false, "EINVAL", context),
        };
        let target = if pid < 0 { -pid } else { pid };
        // SAFETY: `kill` is signal-safe by contract; its only failure modes are the
        // errnos this maps onto Node's error codes.
        let result = unsafe { libc::kill(target as libc::pid_t, unix_signal) };
        if result == 0 {
            answer(true, "", context)
        } else {
            let code = match std::io::Error::last_os_error().raw_os_error() {
                Some(libc::ESRCH) => "ESRCH",
                Some(libc::EPERM) => "EPERM",
                Some(libc::EINVAL) => "EINVAL",
                _ => "EIO",
            };
            answer(false, code, context)
        }
    }
}

/// The `[ok, code]` pair the prelude's `process.kill` turns into Node's own result or
/// error shape.
fn answer(ok: bool, code: &str, context: &mut Context) -> JsResult<JsValue> {
    let pair = boa_engine::object::builtins::JsArray::new(context);
    pair.push(JsValue::from(ok), context)?;
    pair.push(text(code), context)?;
    Ok(pair.into())
}

pub(super) fn process_now(
    _this: &JsValue,
    _args: &[JsValue],
    _context: &mut Context,
) -> JsResult<JsValue> {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64() * 1000.0)
        .unwrap_or(0.0);
    Ok(JsValue::from(millis))
}

pub(super) fn set_timeout(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    const MAX_TIMER_MS: f64 = 2_147_483_647.0;
    let function = args
        .get_or_undefined(0)
        .as_callable()
        .ok_or_else(|| error("setTimeout needs a function"))?;
    let raw = args.get_or_undefined(1).as_number().unwrap_or(0.0);
    let repeat = args.get_or_undefined(2).as_boolean().unwrap_or(false);
    let min_ms = if repeat { 1.0 } else { 0.0 };
    let millis = if !raw.is_finite() || raw < min_ms || raw > MAX_TIMER_MS {
        min_ms
    } else {
        raw
    };
    let call_args = value_array_arg(args, 3, context);
    let id = with_state(|state| {
        state.add_timer(function.into(), millis, repeat.then_some(millis), call_args)
    });
    with_state(|state| state.pump().wake());
    Ok(JsValue::from(id as f64))
}

pub(super) fn clear_timeout(
    _this: &JsValue,
    args: &[JsValue],
    _context: &mut Context,
) -> JsResult<JsValue> {
    let id = args.get_or_undefined(0).as_number().unwrap_or(0.0) as u64;
    with_state(|state| state.cancel_timer(id));
    Ok(JsValue::undefined())
}

/// The blocking host-request crossing the vscode shim's bridge drives: `(method,
/// argsJson) -> resultJson`. Blocks the JS thread by design — the answer arrives on the
/// reader thread, so the wait never blocks the loop it depends on.
pub(super) fn ggs_host_request(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let method = string_arg(args, 0, context);
    let args_json = string_arg(args, 1, context);
    let emitter = with_state(|state| state.emitter.clone());
    let Some(emitter) = emitter else {
        return Err(JsError::from_native(
            JsNativeError::error().with_message("no host is attached to this backend yet"),
        ));
    };
    let parsed: Value = serde_json::from_str(&args_json).unwrap_or(Value::Null);
    match crate::host_request(&emitter, &method, parsed) {
        // The answer crosses as a JSON STRING — the shim's bridge parses it, exactly like
        // the wire it mirrors (an object here would String()-ify into "[object Object]").
        Ok(value) => Ok(text(
            serde_json::to_string(&value).unwrap_or_else(|_| "null".to_owned()),
        )),
        Err(message) => Err(JsError::from_native(
            JsNativeError::error().with_message(message),
        )),
    }
}

/// The interactive host request — `(method, argsJson) -> Promise<resultJson>` — for the
/// message-box class (`showInformationMessage`, quick picks): the JS thread must keep
/// serving while the user decides, so the answer settles a promise (the run loop's
/// `Job::HostAnswer` arm) instead of blocking. The result/rejection crosses as the same
/// JSON-string shape [`ggs_host_request`] answers with.
pub(super) fn ggs_host_request_async(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let method = string_arg(args, 0, context);
    let args_json = string_arg(args, 1, context);
    let emitter = with_state(|state| state.emitter.clone());
    let Some(emitter) = emitter else {
        return Err(JsError::from_native(
            JsNativeError::error().with_message("no host is attached to this backend yet"),
        ));
    };
    let parsed: Value = serde_json::from_str(&args_json).unwrap_or(Value::Null);
    let promise = crate::host_request_async(&emitter, &method, parsed, context);
    Ok(promise.into())
}

/// One-way host notification — `(method, argsJson) -> undefined` — for high-frequency
/// fire-and-forget calls (`webview.postMessage`, `output.append`, `diagnostics.set`, etc.)
/// that need no RPC reply from the workbench.
pub(super) fn ggs_host_notify(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let method = string_arg(args, 0, context);
    let args_json = string_arg(args, 1, context);
    let emitter = with_state(|state| state.emitter.clone());
    let Some(emitter) = emitter else {
        return Ok(JsValue::undefined());
    };
    let parsed: Value = serde_json::from_str(&args_json).unwrap_or(Value::Null);
    crate::host_notify(&emitter, &method, parsed);
    Ok(JsValue::undefined())
}

pub(super) fn on_request(
    _this: &JsValue,
    args: &[JsValue],
    _context: &mut Context,
) -> JsResult<JsValue> {
    let function = args
        .get_or_undefined(0)
        .as_callable()
        .ok_or_else(|| error("ggs.onRequest needs a function"))?;
    with_state(|state| state.on_request = Some(function.into()));
    Ok(JsValue::undefined())
}

pub(super) fn on_workspace_changed(
    _this: &JsValue,
    args: &[JsValue],
    _context: &mut Context,
) -> JsResult<JsValue> {
    let function = args
        .get_or_undefined(0)
        .as_callable()
        .ok_or_else(|| error("ggs.onWorkspaceChanged needs a function"))?;
    with_state(|state| state.on_workspace = Some(function.into()));
    Ok(JsValue::undefined())
}

/// The initialize handshake's facts, merged into the `ggs.env` the prelude built.
pub(super) fn set_env(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let env = args.get_or_undefined(0).clone();
    let ggs = context.global_object().get(key("ggs"), context)?;
    let ggs = ggs
        .as_object()
        .ok_or_else(|| error("the prelude's ggs is missing"))?;
    let existing = ggs.get(key("env"), context)?;
    let target = existing
        .as_object()
        .ok_or_else(|| error("ggs.env is not an object"))?;
    if let Some(entries) = crate::json_of(context, &env)
        .ok()
        .as_ref()
        .and_then(Value::as_object)
        .cloned()
    {
        for (key, value) in entries {
            let js_value = JsValue::from_json(&value, context)?;
            target.set(
                boa_engine::JsString::from(key.as_str()),
                js_value,
                false,
                context,
            )?;
        }
    }
    Ok(JsValue::undefined())
}

/// Native WHATWG URL parser backed by the Rust `url` crate: `(input, base?) -> parts | null`.
/// Replaces multi-regex JS parsing and `.` / `..` path normalization loops in `prelude.js`.
pub(super) fn url_parse(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let input = string_arg(args, 0, context);
    let base_arg = args.get_or_undefined(1);
    let parsed = if !base_arg.is_undefined() && !base_arg.is_null() {
        let base_str = base_arg
            .to_string(context)
            .map(|s| s.to_std_string_escaped())
            .unwrap_or_default();
        match url::Url::parse(&base_str).and_then(|b| b.join(&input)) {
            Ok(u) => u,
            Err(_) => return Ok(JsValue::null()),
        }
    } else {
        match url::Url::parse(&input) {
            Ok(u) => u,
            Err(_) => return Ok(JsValue::null()),
        }
    };
    let obj = boa_engine::JsObject::with_object_proto(context.intrinsics());
    let protocol = format!("{}:", parsed.scheme());
    let hostname = parsed.host_str().unwrap_or("");
    let port = parsed.port().map(|p| p.to_string()).unwrap_or_default();
    let host = if port.is_empty() {
        hostname.to_owned()
    } else {
        format!("{hostname}:{port}")
    };
    let search = parsed
        .query()
        .filter(|q| !q.is_empty())
        .map(|q| format!("?{q}"))
        .unwrap_or_default();
    let hash = parsed
        .fragment()
        .filter(|f| !f.is_empty())
        .map(|f| format!("#{f}"))
        .unwrap_or_default();
    let has_authority = parsed.has_authority() || parsed.scheme() == "file";
    obj.set(key("protocol"), text(protocol), false, context)?;
    obj.set(key("host"), text(host), false, context)?;
    obj.set(key("hostname"), text(hostname), false, context)?;
    obj.set(key("port"), text(port), false, context)?;
    obj.set(key("username"), text(parsed.username()), false, context)?;
    obj.set(
        key("password"),
        text(parsed.password().unwrap_or("")),
        false,
        context,
    )?;
    obj.set(key("pathname"), text(parsed.path()), false, context)?;
    obj.set(key("search"), text(search), false, context)?;
    obj.set(key("hash"), text(hash), false, context)?;
    obj.set(
        key("hasAuthority"),
        JsValue::from(has_authority),
        false,
        context,
    )?;
    Ok(obj.into())
}

/// Fast ASCII URL parser for common `http:` / `https:` URLs without `..`, `.`, `%` in host,
/// IPv6, userinfo, or non-ASCII bytes. Returns `None` to fall back to `url::Url::parse`.
#[inline]
fn fast_parse_http_url(input: &str) -> Option<(&str, &str, &str, &str, &str, &str, &str)> {
    let bytes = input.as_bytes();
    if bytes.is_empty() || !bytes.is_ascii() {
        return None;
    }
    if bytes[0] <= 0x20 || bytes[bytes.len() - 1] <= 0x20 {
        return None;
    }
    let (protocol, default_port, rest_start) = if bytes.starts_with(b"https://") {
        ("https:", "443", 8usize)
    } else if bytes.starts_with(b"http://") {
        ("http:", "80", 7usize)
    } else {
        return None;
    };
    let rest = &bytes[rest_start..];
    if rest.is_empty() {
        return None;
    }
    let mut auth_end = rest.len();
    let mut colon_pos: Option<usize> = None;
    for (i, &b) in rest.iter().enumerate() {
        match b {
            b'/' | b'?' | b'#' => {
                auth_end = i;
                break;
            }
            b'@' | b'[' | b']' | b'\\' | b'%' | b' ' | b'\t' | b'\r' | b'\n' => return None,
            b'A'..=b'Z' => return None,
            b':' => {
                if colon_pos.is_some() {
                    return None;
                }
                colon_pos = Some(i);
            }
            _ => {}
        }
    }
    if auth_end == 0 {
        return None;
    }
    let auth_str = &input[rest_start..rest_start + auth_end];
    let (hostname, port, host) = match colon_pos {
        None => (auth_str, "", auth_str),
        Some(c) => {
            if c == 0 {
                return None;
            }
            let h = &auth_str[..c];
            let p = &auth_str[c + 1..];
            if !p.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            if p.is_empty() || p == default_port {
                (h, "", h)
            } else {
                (h, p, auth_str)
            }
        }
    };
    let after_auth = &rest[auth_end..];
    let mut path_end = after_auth.len();
    let mut query_start: Option<usize> = None;
    let mut hash_start: Option<usize> = None;
    for (i, &b) in after_auth.iter().enumerate() {
        if b < 0x21
            || b == b'\\'
            || b == b'<'
            || b == b'>'
            || b == b'"'
            || b == b'`'
            || b == b'{'
            || b == b'}'
        {
            return None;
        }
        if b == b'?' && query_start.is_none() && hash_start.is_none() {
            path_end = i;
            query_start = Some(i);
        } else if b == b'#' && hash_start.is_none() {
            if query_start.is_none() {
                path_end = i;
            }
            hash_start = Some(i);
            break;
        }
    }
    let abs_after = rest_start + auth_end;
    let pathname = if path_end == 0 {
        "/"
    } else {
        let p = &input[abs_after..abs_after + path_end];
        if p.contains("/.") {
            return None;
        }
        p
    };
    let search = match (query_start, hash_start) {
        (Some(qs), Some(hs)) => {
            let s = &input[abs_after + qs..abs_after + hs];
            if s.len() <= 1 { "" } else { s }
        }
        (Some(qs), None) => {
            let s = &input[abs_after + qs..];
            if s.len() <= 1 { "" } else { s }
        }
        _ => "",
    };
    let hash = match hash_start {
        Some(hs) => {
            let h = &input[abs_after + hs..];
            if h.len() <= 1 { "" } else { h }
        }
        None => "",
    };
    Some((protocol, host, hostname, port, pathname, search, hash))
}

/// Fast native URL initializer: `__ggsUrlInit(target, input, base?) -> boolean`.
/// Populates `target` directly in Rust (zero intermediate JS object, fast ASCII path).
pub(super) fn url_init(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let Some(target) = args.get_or_undefined(0).as_object() else {
        return Ok(JsValue::from(false));
    };
    let input_val = args.get_or_undefined(1);
    let input_js = match input_val.as_string() {
        Some(s) => s,
        None => input_val.to_string(context)?,
    };
    let base_arg = args.get_or_undefined(2);
    let has_base = !base_arg.is_undefined() && !base_arg.is_null();

    let set_fields = |target: &JsObject,
                      protocol: &str,
                      host: &str,
                      hostname: &str,
                      port: &str,
                      username: &str,
                      password: &str,
                      pathname: &str,
                      search: &str,
                      hash: &str,
                      has_authority: bool| {
        use boa_engine::property::PropertyDescriptor;
        let mut obj = target.borrow_mut();
        let mut put = |k: &str, v: JsValue| {
            let desc = PropertyDescriptor::builder()
                .value(v)
                .writable(true)
                .enumerable(true)
                .configurable(true)
                .build();
            obj.insert(JsString::from(JsStr::latin1(k.as_bytes())), desc);
        };
        let to_js = |s: &str| -> JsValue {
            if s.is_ascii() {
                JsValue::from(JsString::from(JsStr::latin1(s.as_bytes())))
            } else {
                JsValue::from(JsString::from(s))
            }
        };
        put("protocol", to_js(protocol));
        put("host", to_js(host));
        put("hostname", to_js(hostname));
        put("port", to_js(port));
        put("username", to_js(username));
        put("password", to_js(password));
        put("pathname", to_js(pathname));
        put("_search", to_js(search));
        put("_hash", to_js(hash));
        put("_params", JsValue::null());
        let auth_desc = PropertyDescriptor::builder()
            .value(JsValue::from(has_authority))
            .writable(true)
            .enumerable(false)
            .configurable(true)
            .build();
        obj.insert(JsString::from(JsStr::latin1(b"__authority")), auth_desc);
    };

    if !has_base {
        if let JsStrVariant::Latin1(raw) = input_js.as_str().variant() {
            if let Ok(s) = std::str::from_utf8(raw) {
                if let Some((protocol, host, hostname, port, pathname, search, hash)) =
                    fast_parse_http_url(s)
                {
                    set_fields(
                        &target, protocol, host, hostname, port, "", "", pathname, search, hash,
                        true,
                    );
                    return Ok(JsValue::from(true));
                }
            }
        }
    }

    let input = input_js.to_std_string_escaped();
    let parsed = if has_base {
        let base_str = base_arg
            .to_string(context)
            .map(|s| s.to_std_string_escaped())
            .unwrap_or_default();
        match url::Url::parse(&base_str).and_then(|b| b.join(&input)) {
            Ok(u) => u,
            Err(_) => return Ok(JsValue::from(false)),
        }
    } else {
        match url::Url::parse(&input) {
            Ok(u) => u,
            Err(_) => return Ok(JsValue::from(false)),
        }
    };

    let protocol = format!("{}:", parsed.scheme());
    let hostname = parsed.host_str().unwrap_or("");
    let port = parsed.port().map(|p| p.to_string()).unwrap_or_default();
    let host = if port.is_empty() {
        hostname.to_owned()
    } else {
        format!("{hostname}:{port}")
    };
    let search = parsed
        .query()
        .filter(|q| !q.is_empty())
        .map(|q| format!("?{q}"))
        .unwrap_or_default();
    let hash = parsed
        .fragment()
        .filter(|f| !f.is_empty())
        .map(|f| format!("#{f}"))
        .unwrap_or_default();
    let has_authority = parsed.has_authority() || parsed.scheme() == "file";
    set_fields(
        &target,
        &protocol,
        &host,
        hostname,
        &port,
        parsed.username(),
        parsed.password().unwrap_or(""),
        parsed.path(),
        &search,
        &hash,
        has_authority,
    );
    Ok(JsValue::from(true))
}

/// Fast native query parameter lookup: `__ggsUrlQueryGet(rawQuery, key) -> string | null`.
pub(super) fn url_query_get(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let raw_val = args.get_or_undefined(0);
    let key_val = args.get_or_undefined(1);
    let raw_js = match raw_val.as_string() {
        Some(s) => s,
        None => raw_val.to_string(context)?,
    };
    let key_js = match key_val.as_string() {
        Some(s) => s,
        None => key_val.to_string(context)?,
    };

    fn decode_form_component(bytes: &[u8]) -> Option<String> {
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
        Some(String::from_utf8_lossy(&out).into_owned())
    }

    if let (JsStrVariant::Latin1(raw_b), JsStrVariant::Latin1(key_b)) =
        (raw_js.as_str().variant(), key_js.as_str().variant())
    {
        let q = raw_b.strip_prefix(b"?").unwrap_or(raw_b);
        if q.is_empty() {
            return Ok(JsValue::null());
        }
        for pair in q.split(|&b| b == b'&') {
            if pair.is_empty() {
                continue;
            }
            let (k_raw, v_raw) = match pair.iter().position(|&b| b == b'=') {
                Some(eq) => (&pair[..eq], &pair[eq + 1..]),
                None => (pair, &[][..]),
            };
            let key_matches = if !k_raw.contains(&b'%') && !k_raw.contains(&b'+') {
                k_raw == key_b
            } else if let Some(decoded) = decode_form_component(k_raw) {
                decoded.as_bytes() == key_b
            } else {
                false
            };
            if key_matches {
                if !v_raw.contains(&b'%') && !v_raw.contains(&b'+') {
                    return Ok(JsValue::from(JsString::from(JsStr::latin1(v_raw))));
                }
                if let Some(decoded) = decode_form_component(v_raw) {
                    return Ok(text(decoded));
                }
            }
        }
        return Ok(JsValue::null());
    }

    let raw_s = raw_js.to_std_string_escaped();
    let key_s = key_js.to_std_string_escaped();
    let q = raw_s.strip_prefix('?').unwrap_or(&raw_s);
    for pair in q.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k_raw, v_raw) = match pair.find('=') {
            Some(eq) => (&pair[..eq], &pair[eq + 1..]),
            None => (pair, ""),
        };
        if let Some(dk) = decode_form_component(k_raw.as_bytes()) {
            if dk == key_s {
                if let Some(dv) = decode_form_component(v_raw.as_bytes()) {
                    return Ok(text(dv));
                }
            }
        }
    }
    Ok(JsValue::null())
}

/// Native UTF-16LE / UCS-2 encode: `JsString` -> `ArrayBuffer` (single Rust pass).
pub(super) fn utf16le_encode(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let val = args.get_or_undefined(0);
    let js_str = match val.as_string() {
        Some(s) => s,
        None => val.to_string(context)?,
    };
    let out = match js_str.as_str().variant() {
        JsStrVariant::Latin1(slice) => {
            let mut out = vec![0u8; slice.len() * 2];
            for (i, &b) in slice.iter().enumerate() {
                out[i * 2] = b;
            }
            out
        }
        JsStrVariant::Utf16(units) => {
            let mut out = Vec::with_capacity(units.len() * 2);
            for &unit in units {
                out.extend_from_slice(&unit.to_le_bytes());
            }
            out
        }
    };
    array_buffer(out, context)
}

/// Native UTF-16LE / UCS-2 decode: zero-copy bytes -> `JsString`.
pub(super) fn utf16le_decode(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let js_str = with_bytes_arg(args.get_or_undefined(0), context, |bytes| {
        let pairs = bytes.len() / 2;
        let all_latin1 = bytes.chunks_exact(2).all(|c| c[1] == 0);
        if all_latin1 {
            let mut out = Vec::with_capacity(pairs);
            for chunk in bytes.chunks_exact(2) {
                out.push(chunk[0]);
            }
            JsString::from(JsStr::latin1(&out))
        } else {
            let mut units = Vec::with_capacity(pairs);
            for chunk in bytes.chunks_exact(2) {
                units.push(u16::from_le_bytes([chunk[0], chunk[1]]));
            }
            JsString::from(&units[..])
        }
    })
    .ok_or_else(|| error("utf16le decode needs bytes"))?;
    Ok(JsValue::from(js_str))
}

/// Native byte-order swap (`swap16` / `swap32` / `swap64`): `(bytes, width) -> ArrayBuffer`.
pub(super) fn buffer_swap(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let mut bytes = bytes_arg(args.get_or_undefined(0), context)
        .ok_or_else(|| error("buffer swap needs bytes"))?;
    let width = args.get_or_undefined(1).to_number(context).unwrap_or(2.0) as usize;
    if matches!(width, 2 | 4 | 8) {
        for chunk in bytes.chunks_exact_mut(width) {
            chunk.reverse();
        }
    }
    array_buffer(bytes, context)
}

/// Native HTTP CRLF / CRLFCRLF scanner: `(bytes, from, double) -> index | -1` (zero-copy).
pub(super) fn find_crlf(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let from = args.get_or_undefined(1).to_number(context).unwrap_or(0.0).max(0.0) as usize;
    let double = args.get_or_undefined(2).to_boolean();
    let found = with_bytes_arg(args.get_or_undefined(0), context, |bytes| {
        if from >= bytes.len() {
            return -1.0;
        }
        let needle: &[u8] = if double { b"\r\n\r\n" } else { b"\r\n" };
        bytes[from..]
            .windows(needle.len())
            .position(|w| w == needle)
            .map(|i| (from + i) as f64)
            .unwrap_or(-1.0)
    })
    .ok_or_else(|| error("findCrlf needs bytes"))?;
    Ok(JsValue::from(found))
}

/// Native line splitter for `readline`: `(text) -> [completeLines[], remainder]`.
pub(super) fn split_lines(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let input = string_arg(args, 0, context);
    let lines = boa_engine::object::builtins::JsArray::new(context);
    let mut start = 0usize;
    for (idx, b) in input.bytes().enumerate() {
        if b == b'\n' {
            let end = if idx > start && input.as_bytes()[idx - 1] == b'\r' {
                idx - 1
            } else {
                idx
            };
            lines.push(text(&input[start..end]), context)?;
            start = idx + 1;
        }
    }
    let remainder = &input[start..];
    let out = boa_engine::object::builtins::JsArray::new(context);
    out.push(lines, context)?;
    out.push(text(remainder), context)?;
    Ok(out.into())
}

#[derive(Default)]
struct PtrHasher(u64);
impl std::hash::Hasher for PtrHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let mut h = self.0;
        for &b in bytes {
            h = (h ^ u64::from(b)).wrapping_mul(0x517cc1b727220a95);
        }
        self.0 = h;
    }
    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.0 = (i as u64).wrapping_mul(0x517cc1b727220a95);
    }
}
type PtrMap = std::collections::HashMap<usize, JsValue, std::hash::BuildHasherDefault<PtrHasher>>;

/// Native Rust recursive `structuredClone` for plain objects, dense arrays, primitives,
/// `ArrayBuffer`, and plain `Uint8Array` with cycle tracking.
pub(super) fn structured_clone_fast(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let val = args.get_or_undefined(0);
    let obj_proto = context.intrinsics().constructors().object().prototype();
    let u8_proto = context
        .intrinsics()
        .constructors()
        .typed_uint8_array()
        .prototype();
    let mut seen: PtrMap = PtrMap::default();
    match clone_value_rust(val, &mut seen, &obj_proto, &u8_proto, context, 0)? {
        Some(cloned) => {
            let out = boa_engine::object::builtins::JsArray::new(context);
            out.push(JsValue::from(true), context)?;
            out.push(cloned, context)?;
            Ok(out.into())
        }
        None => {
            let out = boa_engine::object::builtins::JsArray::new(context);
            out.push(JsValue::from(false), context)?;
            out.push(JsValue::undefined(), context)?;
            Ok(out.into())
        }
    }
}

fn clone_value_rust(
    val: &JsValue,
    seen: &mut PtrMap,
    obj_proto: &JsObject,
    u8_proto: &JsObject,
    context: &mut Context,
    depth: usize,
) -> JsResult<Option<JsValue>> {
    if depth > 64 {
        return Ok(None);
    }
    if !val.is_object() {
        if val.is_symbol() {
            return Err(error("Symbol could not be cloned"));
        }
        return Ok(Some(val.clone()));
    }
    let obj = val.as_object().expect("checked is_object");
    if obj.is_callable() {
        return Err(error("Function could not be cloned"));
    }
    let ptr = obj.as_ref() as *const _ as usize;
    if let Some(prev) = seen.get(&ptr) {
        return Ok(Some(prev.clone()));
    }
    if obj.is_array() {
        if let Some(cloned_arr) = obj.try_fast_clone_dense_array(
            seen,
            |seen, out| {
                seen.insert(ptr, out.clone().into());
            },
            |seen, elem| clone_value_rust(elem, seen, obj_proto, u8_proto, context, depth + 1),
        )? {
            return Ok(Some(cloned_arr.into()));
        }
        let len = obj.get(key("length"), context)?.to_length(context)? as usize;
        let out = boa_engine::object::builtins::JsArray::new(context);
        let out_val: JsValue = out.clone().into();
        seen.insert(ptr, out_val.clone());
        for i in 0..len {
            let elem = obj.get(i as u32, context)?;
            let Some(cloned) = clone_value_rust(&elem, seen, obj_proto, u8_proto, context, depth + 1)?
            else {
                return Ok(None);
            };
            out.push(cloned, context)?;
        }
        return Ok(Some(out_val));
    }
    if let Some(cloned_obj) = obj.try_fast_clone_plain_object(
        obj_proto,
        seen,
        |seen, out| {
            seen.insert(ptr, out.clone().into());
        },
        |seen, v| clone_value_rust(v, seen, obj_proto, u8_proto, context, depth + 1),
    )? {
        return Ok(Some(cloned_obj.into()));
    }
    if let Ok(ab) = JsArrayBuffer::from_object(obj.clone()) {
        if let Some(data) = ab.data() {
            let copy = JsArrayBuffer::from_byte_block(crate::byte_block(data.to_vec()), context)?;
            let out_val: JsValue = copy.into();
            seen.insert(ptr, out_val.clone());
            return Ok(Some(out_val));
        }
        return Ok(None);
    }
    if let Ok(u8a) = boa_engine::object::builtins::JsUint8Array::from_object(obj.clone()) {
        let proto = obj.prototype();
        if proto.as_ref().is_some_and(|p| p == u8_proto) {
            if let Some(bytes) = bytes_arg(val, context) {
                let ab = JsArrayBuffer::from_byte_block(crate::byte_block(bytes), context)?;
                let copy = boa_engine::object::builtins::JsUint8Array::from_array_buffer(ab, context)?;
                let out_val: JsValue = copy.into();
                seen.insert(ptr, out_val.clone());
                return Ok(Some(out_val));
            }
        }
        let _ = u8a;
        return Ok(None);
    }
    let proto = obj.prototype();
    let is_plain = match proto {
        None => true,
        Some(ref p) => p == obj_proto,
    };
    if !is_plain {
        return Ok(None);
    }
    let out = if proto.is_none() {
        boa_engine::JsObject::with_null_proto()
    } else {
        boa_engine::JsObject::with_object_proto(context.intrinsics())
    };
    let out_val: JsValue = out.clone().into();
    seen.insert(ptr, out_val.clone());
    let keys = obj.own_property_keys(context)?;
    for k in keys {
        if matches!(k, boa_engine::property::PropertyKey::Symbol(_)) {
            continue;
        }
        let is_enum = obj
            .borrow()
            .properties()
            .get(&k)
            .and_then(|d| d.enumerable())
            == Some(true);
        if !is_enum {
            continue;
        }
        let v = obj.get(k.clone(), context)?;
        let Some(cloned) = clone_value_rust(&v, seen, obj_proto, u8_proto, context, depth + 1)? else {
            return Ok(None);
        };
        let desc = boa_engine::property::PropertyDescriptor::builder()
            .value(cloned)
            .writable(true)
            .enumerable(true)
            .configurable(true)
            .build();
        out.borrow_mut().insert(k, desc);
    }
    Ok(Some(out_val))
}
