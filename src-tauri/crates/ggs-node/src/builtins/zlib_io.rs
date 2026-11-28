//! Native `node:zlib` compression codecs over `flate2`, `brotli`, and `crc32fast`.
//!
//! Backs `gzip`/`gunzip`, `deflate`/`inflate`, `deflateRaw`/`inflateRaw`, `unzip`,
//! `brotliCompress`/`brotliDecompress`, and `crc32` (both sync, callback, and Transform
//! streaming APIs in `prelude.js`).

use std::io::{Read, Write};

use boa_engine::{Context, JsArgs, JsResult, JsValue};
use flate2::read::{DeflateDecoder, GzDecoder, ZlibDecoder};
use flate2::write::{DeflateEncoder, GzEncoder, ZlibEncoder};
use flate2::Compression;

use super::support::*;

fn compression_level(level: i64) -> Compression {
    if level < 0 {
        Compression::default()
    } else {
        Compression::new((level as u32).min(9))
    }
}

fn brotli_quality(level: i64) -> u32 {
    if level < 0 {
        4
    } else {
        (level as u32).min(11)
    }
}

/// `__ggsZlibTransform(op, inputBytes, level)` -> `Uint8Array`
///
/// Supported `op` values:
/// - `"gzip"`, `"gunzip"`
/// - `"deflate"`, `"inflate"`
/// - `"deflateRaw"`, `"inflateRaw"`
/// - `"unzip"` (auto-detects gzip `1f 8b` vs zlib/deflate)
/// - `"brotliCompress"`, `"brotliDecompress"`
pub(super) fn zlib_transform(
    _: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let op = opt_string_arg(args, 0, context).unwrap_or_default();
    let input = bytes_arg(args.get_or_undefined(1), context).unwrap_or_default();
    let level = args
        .get_or_undefined(2)
        .to_number(context)
        .ok()
        .filter(|n| n.is_finite())
        .map(|n| n as i64)
        .unwrap_or(-1);

    let out: Result<Vec<u8>, String> = match op.as_str() {
        "gzip" => {
            let mut enc = GzEncoder::new(Vec::new(), compression_level(level));
            enc.write_all(&input)
                .and_then(|()| enc.finish())
                .map_err(|e| format!("Z_DATA_ERROR|gzip failed: {e}"))
        }
        "gunzip" => {
            let mut dec = GzDecoder::new(&input[..]);
            let mut buf = Vec::new();
            dec.read_to_end(&mut buf)
                .map(|_| buf)
                .map_err(|e| format!("Z_DATA_ERROR|gunzip failed: {e}"))
        }
        "deflate" => {
            let mut enc = ZlibEncoder::new(Vec::new(), compression_level(level));
            enc.write_all(&input)
                .and_then(|()| enc.finish())
                .map_err(|e| format!("Z_DATA_ERROR|deflate failed: {e}"))
        }
        "inflate" => {
            let mut dec = ZlibDecoder::new(&input[..]);
            let mut buf = Vec::new();
            dec.read_to_end(&mut buf)
                .map(|_| buf)
                .map_err(|e| format!("Z_DATA_ERROR|inflate failed: {e}"))
        }
        "deflateRaw" => {
            let mut enc = DeflateEncoder::new(Vec::new(), compression_level(level));
            enc.write_all(&input)
                .and_then(|()| enc.finish())
                .map_err(|e| format!("Z_DATA_ERROR|deflateRaw failed: {e}"))
        }
        "inflateRaw" => {
            let mut dec = DeflateDecoder::new(&input[..]);
            let mut buf = Vec::new();
            dec.read_to_end(&mut buf)
                .map(|_| buf)
                .map_err(|e| format!("Z_DATA_ERROR|inflateRaw failed: {e}"))
        }
        "unzip" => {
            if input.len() >= 2 && input[0] == 0x1f && input[1] == 0x8b {
                let mut dec = GzDecoder::new(&input[..]);
                let mut buf = Vec::new();
                dec.read_to_end(&mut buf)
                    .map(|_| buf)
                    .map_err(|e| format!("Z_DATA_ERROR|unzip (gzip) failed: {e}"))
            } else {
                let mut dec = ZlibDecoder::new(&input[..]);
                let mut buf = Vec::new();
                dec.read_to_end(&mut buf)
                    .map(|_| buf)
                    .map_err(|e| format!("Z_DATA_ERROR|unzip (zlib) failed: {e}"))
            }
        }
        "brotliCompress" => {
            let mut buf = Vec::new();
            let res = {
                let mut writer =
                    brotli::CompressorWriter::new(&mut buf, 4096, brotli_quality(level), 22);
                writer
                    .write_all(&input)
                    .and_then(|()| writer.flush())
            };
            res.map(|()| buf)
                .map_err(|e| format!("ERR_BROTLI_COMPRESSION_FAILED|brotliCompress failed: {e}"))
        }
        "brotliDecompress" => {
            let mut dec = brotli::Decompressor::new(&input[..], 4096);
            let mut buf = Vec::new();
            dec.read_to_end(&mut buf)
                .map(|_| buf)
                .map_err(|e| format!("ERR_BROTLI_COMPRESSION_FAILED|brotliDecompress failed: {e}"))
        }
        other => Err(format!("ERR_INVALID_ARG_VALUE|unknown zlib operation: {other}")),
    };

    let bytes = out.map_err(error)?;
    buffer_value(bytes, context)
}

/// `__ggsZlibCrc32(bytes, initial)` -> unsigned 32-bit CRC32 integer
pub(super) fn zlib_crc32(
    _: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let input = bytes_arg(args.get_or_undefined(0), context).unwrap_or_default();
    let initial = args
        .get_or_undefined(1)
        .to_number(context)
        .ok()
        .filter(|n| n.is_finite())
        .map(|n| n as u32)
        .unwrap_or(0);
    let mut hasher = crc32fast::Hasher::new_with_initial(initial);
    hasher.update(&input);
    Ok(JsValue::from(hasher.finalize() as f64))
}
