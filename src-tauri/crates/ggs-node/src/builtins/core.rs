//! The `__ggs*` natives the JS prelude layers over: process facts, timers, the log and
//! dispatch registrations, and the addon's raw crossing.

use std::time::{SystemTime, UNIX_EPOCH};

use boa_engine::object::builtins::{JsArrayBuffer, JsDataView, JsSharedArrayBuffer, JsTypedArray};
use boa_engine::{Context, JsArgs, JsError, JsNativeError, JsObject, JsResult, JsValue};
use serde_json::{json, Value};

use super::support::*;
use crate::{key, text, with_state};

/// the codec lives here instead of in byte-shuffling JavaScript (multi-byte text survives).
pub(super) fn utf8_encode(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let text = string_arg(args, 0, context);
    JsArrayBuffer::from_byte_block(crate::byte_block(text.into_bytes()), context)
        .map(JsValue::from)
}

/// UTF-8 bytes → text with lossy replacement, the mirror of [`utf8_encode`].
pub(super) fn utf8_decode(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let value = args.get_or_undefined(0).clone();
    let bytes = bytes_arg(&value, context).ok_or_else(|| error("utf8 decode needs bytes"))?;
    Ok(text(String::from_utf8_lossy(&bytes).into_owned()))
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

/// Buffer's base64 / base64url rendering — `(bytes, url) → text`. The JS loop it replaces
/// built the string a character at a time, quadratic on the interpreter's flat strings: a
/// few hundred KB (a sealed RPC answer, an image) never finished.
pub(super) fn base64_encode(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
    use base64::Engine as _;
    let bytes =
        bytes_arg(args.get_or_undefined(0), context).ok_or_else(|| error("base64: needs bytes"))?;
    let url = args.get_or_undefined(1).to_boolean();
    Ok(text(if url {
        URL_SAFE_NO_PAD.encode(bytes)
    } else {
        STANDARD.encode(bytes)
    }))
}

/// `Buffer.from(text, 'base64' | 'base64url')` — `(text) → bytes`, Node's lenient decode:
/// both alphabets, padding optional, characters outside the alphabet skipped, the first
/// pad ends the data, dangling bits of a final partial group dropped.
pub(super) fn base64_decode(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
    use base64::Engine as _;
    const LENIENT: GeneralPurpose = GeneralPurpose::new(
        &base64::alphabet::STANDARD,
        GeneralPurposeConfig::new()
            .with_decode_allow_trailing_bits(true)
            .with_decode_padding_mode(DecodePaddingMode::RequireNone),
    );
    let input = string_arg(args, 0, context);
    let mut clean: Vec<u8> = Vec::with_capacity(input.len());
    for byte in input.bytes() {
        match byte {
            b'=' => break,
            b'-' => clean.push(b'+'),
            b'_' => clean.push(b'/'),
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'+' | b'/' => clean.push(byte),
            _ => {}
        }
    }
    if clean.len() % 4 == 1 {
        clean.pop(); // six bits make no byte
    }
    let bytes = LENIENT.decode(&clean).unwrap_or_default();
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
    let mut bytes = Vec::with_capacity(js_str.len());
    for unit in js_str.iter() {
        if unit > 0xFF {
            return Err(error(
                "btoa: the string contains characters outside of the Latin1 range",
            ));
        }
        bytes.push(unit as u8);
    }
    Ok(text(STANDARD.encode(bytes)))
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
    let units: Vec<u16> = bytes.into_iter().map(u16::from).collect();
    Ok(JsValue::from(boa_engine::JsString::from(&units[..])))
}

/// Native Latin-1 / binary decode: bytes → Latin-1 `JsString` (avoids O(N²) JS concat).
pub(super) fn latin1_decode(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let bytes = bytes_arg(args.get_or_undefined(0), context)
        .ok_or_else(|| error("latin1 decode needs bytes"))?;
    let units: Vec<u16> = bytes.into_iter().map(u16::from).collect();
    Ok(JsValue::from(boa_engine::JsString::from(&units[..])))
}

/// Native Latin-1 / ascii / binary encode: `JsString` → `ArrayBuffer` (low byte per unit).
pub(super) fn latin1_encode(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let js_str = args.get_or_undefined(0).to_string(context)?;
    let bytes: Vec<u8> = js_str.iter().map(|u| (u & 0xFF) as u8).collect();
    array_buffer(bytes, context)
}

/// Native hex encode: bytes → lowercase hex string.
pub(super) fn hex_encode(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let bytes = bytes_arg(args.get_or_undefined(0), context)
        .ok_or_else(|| error("hex encode needs bytes"))?;
    Ok(text(ggs_codec::hash::to_hex(&bytes)))
}

/// Native hex decode: hex string → `ArrayBuffer` (Node semantics: stops at first invalid pair).
pub(super) fn hex_decode(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let input = string_arg(args, 0, context);
    let raw = input.as_bytes();
    let mut out = Vec::with_capacity(raw.len() / 2);
    let hex_val = |b: u8| -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    };
    let mut i = 0;
    while i + 1 < raw.len() {
        let (Some(hi), Some(lo)) = (hex_val(raw[i]), hex_val(raw[i + 1])) else {
            break;
        };
        out.push((hi << 4) | lo);
        i += 2;
    }
    array_buffer(out, context)
}

/// GGS-patch: HMAC — `(algorithm, key, data) → raw digest bytes (ArrayBuffer)`.
/// Supports sha1, sha256, sha512 directly in Rust without JS hex-regex conversion.
pub(super) fn hmac_bytes(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let algorithm = string_arg(args, 0, context)
        .to_ascii_lowercase()
        .replace('-', "");
    let key = bytes_arg(args.get_or_undefined(1), context)
        .ok_or_else(|| error("hmac: the key must be bytes"))?;
    let data = bytes_arg(args.get_or_undefined(2), context)
        .ok_or_else(|| error("hmac: the data must be bytes"))?;
    let out = match algorithm.as_str() {
        "sha1" => ggs_codec::hmac::hmac_sha1(&key, &data),
        "sha256" => ggs_codec::hmac::hmac_sha256(&key, &data),
        "sha512" => ggs_codec::hmac::hmac_sha512(&key, &data),
        other => {
            return Err(JsError::from_native(
                JsNativeError::error().with_message(format!("Unknown HMAC digest {other}")),
            ))
        }
    };
    array_buffer(out, context)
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
    let mut chunks: Vec<Vec<u8>> = Vec::with_capacity(len);
    let mut total = 0usize;
    for i in 0..len {
        let item = list_obj.get(i as u32, context)?;
        let bytes = bytes_arg(&item, context)
            .ok_or_else(|| error("Buffer.concat: each element must be a Uint8Array/Buffer"))?;
        total = total.saturating_add(bytes.len());
        chunks.push(bytes);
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
    for chunk in chunks {
        if remaining == 0 {
            break;
        }
        let take = chunk.len().min(remaining);
        out.extend_from_slice(&chunk[..take]);
        remaining -= take;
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
    let haystack = bytes_arg(args.get_or_undefined(0), context)
        .ok_or_else(|| error("buffer indexOf: haystack must be bytes"))?;
    let needle = bytes_arg(args.get_or_undefined(1), context)
        .ok_or_else(|| error("buffer indexOf: needle must be bytes"))?;
    let from_raw = args.get_or_undefined(2).to_number(context).unwrap_or(0.0);
    let last = args.get_or_undefined(3).to_boolean();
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
        return Ok(JsValue::from(pos as f64));
    }
    if nlen > hlen {
        return Ok(JsValue::from(-1));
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
            return Ok(JsValue::from(-1));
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
        Ok(JsValue::from(found.map_or(-1.0, |i| i as f64)))
    } else {
        let max_start = hlen - nlen;
        let from = if from_raw.is_nan() {
            max_start
        } else if from_raw < 0.0 {
            let v = hlen as f64 + from_raw;
            if v < 0.0 {
                return Ok(JsValue::from(-1));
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
        Ok(JsValue::from(found.map_or(-1.0, |i| i as f64)))
    }
}

/// Native Rust `Buffer.compare` (memcmp-speed lexicographical comparison).
pub(super) fn buffer_compare(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let a = bytes_arg(args.get_or_undefined(0), context)
        .ok_or_else(|| error("buffer compare: arg 0 must be bytes"))?;
    let b = bytes_arg(args.get_or_undefined(1), context)
        .ok_or_else(|| error("buffer compare: arg 1 must be bytes"))?;
    let ord = match a.cmp(&b) {
        std::cmp::Ordering::Less => -1,
        std::cmp::Ordering::Equal => 0,
        std::cmp::Ordering::Greater => 1,
    };
    Ok(JsValue::from(ord))
}

/// Native Rust `Buffer.prototype.equals` (memcmp-speed equality).
pub(super) fn buffer_equals(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let a = bytes_arg(args.get_or_undefined(0), context)
        .ok_or_else(|| error("buffer equals: arg 0 must be bytes"))?;
    let b = bytes_arg(args.get_or_undefined(1), context)
        .ok_or_else(|| error("buffer equals: arg 1 must be bytes"))?;
    Ok(JsValue::from(a == b))
}

/// GGS-patch: HMAC-SHA256 — `(key, data) → hex digest`, what the prelude's
/// `createHmac('sha256', …)` accumulates to (the pairing proofs Claude Remote's relay
/// checks). Keys of any length follow RFC 2104 (longer than the block size hash first).
pub(super) fn hmac_sha256_hex(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let key = bytes_arg(args.get_or_undefined(0), context)
        .ok_or_else(|| error("hmac: the key must be bytes"))?;
    let data = bytes_arg(args.get_or_undefined(1), context)
        .ok_or_else(|| error("hmac: the data must be bytes"))?;
    Ok(text(ggs_codec::hash::to_hex(&ggs_codec::hmac::hmac_sha256(
        &key, &data,
    ))))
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

/// The `crypto` builtin's hash native: `(algorithm, bytes) → hex digest`. The JS side's
/// `createHash` accumulates the bytes (the `update` calls) and hands them over here —
/// md5 / sha1 / sha224 / sha256 / sha384 / sha512.
pub(super) fn digest_hex(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let algorithm = string_arg(args, 0, context)
        .to_ascii_lowercase()
        .replace('-', "");
    let data =
        bytes_arg(args.get_or_undefined(1), context).ok_or_else(|| error("digest needs bytes"))?;
    let hex = match algorithm.as_str() {
        "md5" => ggs_codec::hash::md5(&data),
        "sha1" => ggs_codec::hash::sha1(&data),
        "sha224" => ggs_codec::hash::sha224(&data),
        "sha256" => ggs_codec::hash::sha256(&data),
        "sha384" => ggs_codec::hash::sha384(&data),
        "sha512" => ggs_codec::hash::sha512(&data),
        other => {
            return Err(JsError::from_native(
                JsNativeError::error().with_message(format!("unsupported digest: {other}")),
            ))
        }
    };
    Ok(text(hex))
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
        let result = unsafe { libc::kill(target, unix_signal) };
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
    let function = args
        .get_or_undefined(0)
        .as_callable()
        .ok_or_else(|| error("setTimeout needs a function"))?;
    let millis = args.get_or_undefined(1).as_number().unwrap_or(0.0).max(0.0);
    let repeat = args.get_or_undefined(2).as_boolean().unwrap_or(false);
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

/// Native UTF-16LE / UCS-2 encode: `JsString` -> `ArrayBuffer` (single Rust pass).
pub(super) fn utf16le_encode(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let js_str = args.get_or_undefined(0).to_string(context)?;
    let mut out = Vec::with_capacity(js_str.len() * 2);
    for unit in js_str.iter() {
        out.push((unit & 0xff) as u8);
        out.push((unit >> 8) as u8);
    }
    array_buffer(out, context)
}

/// Native UTF-16LE / UCS-2 decode: bytes -> `JsString` (eliminates O(N²) JS string concat).
pub(super) fn utf16le_decode(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let bytes = bytes_arg(args.get_or_undefined(0), context)
        .ok_or_else(|| error("utf16le decode needs bytes"))?;
    let pairs = bytes.len() / 2;
    let mut units = Vec::with_capacity(pairs);
    for chunk in bytes.chunks_exact(2) {
        units.push(u16::from_le_bytes([chunk[0], chunk[1]]));
    }
    Ok(JsValue::from(boa_engine::JsString::from(&units[..])))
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

/// Native HTTP CRLF / CRLFCRLF scanner: `(bytes, from, double) -> index | -1`.
pub(super) fn find_crlf(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let bytes = bytes_arg(args.get_or_undefined(0), context)
        .ok_or_else(|| error("findCrlf needs bytes"))?;
    let from = args.get_or_undefined(1).to_number(context).unwrap_or(0.0).max(0.0) as usize;
    let double = args.get_or_undefined(2).to_boolean();
    if from >= bytes.len() {
        return Ok(JsValue::from(-1));
    }
    let needle: &[u8] = if double { b"\r\n\r\n" } else { b"\r\n" };
    let found = bytes[from..]
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|i| (from + i) as f64)
        .unwrap_or(-1.0);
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

/// Native Rust recursive `structuredClone` for plain objects, arrays, primitives,
/// `ArrayBuffer`, and plain `Uint8Array` with cycle tracking.
/// Returns `[true, cloned]` on fast-path hit or `[false, undefined]` for exotic objects
/// (`Date`, `RegExp`, `Map`, `Set`, `Buffer`, `Error`) so JS fallback handles them cleanly.
pub(super) fn structured_clone_fast(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let val = args.get_or_undefined(0);
    let mut seen: std::collections::HashMap<usize, JsValue> = std::collections::HashMap::new();
    match clone_value_rust(val, &mut seen, context, 0)? {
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
    seen: &mut std::collections::HashMap<usize, JsValue>,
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
        let len = obj.get(key("length"), context)?.to_length(context)? as usize;
        let out = boa_engine::object::builtins::JsArray::new(context);
        let out_val: JsValue = out.clone().into();
        seen.insert(ptr, out_val.clone());
        for i in 0..len {
            let elem = obj.get(i as u32, context)?;
            let Some(cloned) = clone_value_rust(&elem, seen, context, depth + 1)? else {
                return Ok(None);
            };
            out.push(cloned, context)?;
        }
        return Ok(Some(out_val));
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
        let u8_proto = context.intrinsics().constructors().typed_uint8_array().prototype();
        if proto.as_ref().is_some_and(|p| p == &u8_proto) {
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
    let obj_proto = context.intrinsics().constructors().object().prototype();
    let is_plain = match proto {
        None => true,
        Some(ref p) => p == &obj_proto,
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
        let Some(cloned) = clone_value_rust(&v, seen, context, depth + 1)? else {
            return Ok(None);
        };
        out.set(k, cloned, false, context)?;
    }
    Ok(Some(out_val))
}
