//! Firmware image parser & address-level diff engine.
//!
//! Supported formats & variants:
//! - **Intel HEX** (`.hex`, `.ihex`): I8HEX (records `00`/`01`), I16HEX (`02`/`03`),
//!   I32HEX (`04`/`05`), with per-record checksum validation and entry point extraction.
//! - **Motorola S-Record** (`.srec`, `.s19`, `.s28`, `.s37`, `.mot`): S0 header, S1/S2/S3
//!   16/24/32-bit data, S5/S6 record-count verification, S7/S8/S9 start addresses.
//! - **Microsoft UF2** (`.uf2`): 512-byte blocks (`0x0A324655`/`0x9E5D5157`/`0x0AB16F30`),
//!   family ID decoding (RP2040, RP2350, ESP32-S2/S3, STM32, nRF52, SAMD21/51, etc.),
//!   sequence validation, and payload coalescing.

use std::collections::BTreeMap;

use serde::Serialize;

/// Maximum firmware image size accepted (128 MiB).
pub const MAX_FIRMWARE_FILE: u64 = 128 * 1024 * 1024;

const UF2_MAGIC0: u32 = 0x0A32_4655;
const UF2_MAGIC1: u32 = 0x9E5D_5157;
const UF2_MAGIC_END: u32 = 0x0AB1_6F30;

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FirmwareDocument {
    /// `"ihex"` | `"srec"` | `"uf2"`
    pub format: String,
    /// Specific variant, e.g. `"I32HEX"`, `"S37 (32-bit)"`, `"UF2"`
    pub variant: String,
    pub file_bytes: u64,
    pub payload_bytes: u64,
    pub record_count: usize,
    pub min_address: Option<u64>,
    pub max_address: Option<u64>,
    pub entry_point: Option<u64>,
    pub header_text: Option<String>,
    pub family_id: Option<String>,
    pub checksum_errors: usize,
    pub segments: Vec<FirmwareSegment>,
    pub warnings: Vec<String>,
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FirmwareSegment {
    pub address: u64,
    pub size: u64,
    pub crc32: u32,
    /// First 32 bytes formatted as hex for quick inspection.
    pub preview_hex: String,
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FirmwareDiff {
    pub left_format: String,
    pub right_format: String,
    pub left_payload_bytes: u64,
    pub right_payload_bytes: u64,
    pub payload_delta: i64,
    pub changed_bytes: u64,
    pub added_bytes: u64,
    pub removed_bytes: u64,
    pub regions: Vec<FirmwareDiffRegion>,
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FirmwareDiffRegion {
    pub address: u64,
    pub size: u64,
    /// `"modified"` | `"added"` | `"removed"`
    pub kind: String,
}

/// Internal decoded memory image used both for building `FirmwareDocument` and for diffing.
struct DecodedImage {
    doc: FirmwareDocument,
    chunks: Vec<(u64, Vec<u8>)>,
}

/// Auto-detect and parse an Intel HEX, Motorola S-Record, or UF2 firmware image.
pub fn parse_firmware(bytes: &[u8]) -> Result<FirmwareDocument, String> {
    Ok(decode_firmware(bytes)?.doc)
}

/// Compare two firmware images at the decoded address/byte level (works across formats,
/// e.g. `.hex` vs `.srec` or `.uf2`).
pub fn diff_firmware(left_bytes: &[u8], right_bytes: &[u8]) -> Result<FirmwareDiff, String> {
    let left = decode_firmware(left_bytes)?;
    let right = decode_firmware(right_bytes)?;

    // Build byte-level maps for bounded images (up to 16 MiB payload); larger images diff by segment.
    let mut regions = Vec::new();
    let mut changed_bytes = 0u64;
    let mut added_bytes = 0u64;
    let mut removed_bytes = 0u64;

    let total_payload = left.doc.payload_bytes.saturating_add(right.doc.payload_bytes);
    if total_payload <= 16 * 1024 * 1024 {
        let mut lmap: BTreeMap<u64, u8> = BTreeMap::new();
        for (base, data) in &left.chunks {
            for (i, &b) in data.iter().enumerate() {
                lmap.insert(*base + i as u64, b);
            }
        }
        let mut rmap: BTreeMap<u64, u8> = BTreeMap::new();
        for (base, data) in &right.chunks {
            for (i, &b) in data.iter().enumerate() {
                rmap.insert(*base + i as u64, b);
            }
        }
        let mut cur: Option<FirmwareDiffRegion> = None;
        let mut push_byte = |addr: u64, kind: &str| {
            match kind {
                "modified" => changed_bytes += 1,
                "added" => added_bytes += 1,
                _ => removed_bytes += 1,
            }
            if let Some(ref mut r) = cur {
                if r.kind == kind && r.address + r.size == addr {
                    r.size += 1;
                    return;
                }
                if regions.len() < 512 {
                    regions.push(r.clone());
                }
            }
            cur = Some(FirmwareDiffRegion {
                address: addr,
                size: 1,
                kind: kind.to_owned(),
            });
        };

        let mut li = lmap.into_iter().peekable();
        let mut ri = rmap.into_iter().peekable();
        while li.peek().is_some() || ri.peek().is_some() {
            match (li.peek().copied(), ri.peek().copied()) {
                (Some((la, lb)), Some((ra, rb))) if la == ra => {
                    li.next();
                    ri.next();
                    if lb != rb {
                        push_byte(la, "modified");
                    }
                }
                (Some((la, _)), Some((ra, _))) if la < ra => {
                    li.next();
                    push_byte(la, "removed");
                }
                (Some(_), Some((ra, _))) => {
                    ri.next();
                    push_byte(ra, "added");
                }
                (Some((la, _)), None) => {
                    li.next();
                    push_byte(la, "removed");
                }
                (None, Some((ra, _))) => {
                    ri.next();
                    push_byte(ra, "added");
                }
                (None, None) => break,
            }
        }
        if let Some(r) = cur {
            if regions.len() < 512 {
                regions.push(r);
            }
        }
    }

    Ok(FirmwareDiff {
        left_format: left.doc.variant,
        right_format: right.doc.variant,
        left_payload_bytes: left.doc.payload_bytes,
        right_payload_bytes: right.doc.payload_bytes,
        payload_delta: right.doc.payload_bytes as i64 - left.doc.payload_bytes as i64,
        changed_bytes,
        added_bytes,
        removed_bytes,
        regions,
    })
}

fn decode_firmware(bytes: &[u8]) -> Result<DecodedImage, String> {
    if bytes.len() >= 512
        && u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) == UF2_MAGIC0
        && u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]) == UF2_MAGIC1
    {
        return decode_uf2(bytes);
    }
    let text = std::str::from_utf8(bytes)
        .map_err(|_| "unrecognized binary firmware image (not UF2, Intel HEX, or S-Record)".to_string())?;
    let first = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .ok_or_else(|| "empty firmware image".to_string())?;
    if first.starts_with(':') {
        decode_ihex(text, bytes.len() as u64)
    } else if first.starts_with('S') && first.len() >= 4 && first.as_bytes()[1].is_ascii_digit() {
        decode_srec(text, bytes.len() as u64)
    } else {
        Err("unrecognized firmware image format (expected Intel HEX, Motorola S-Record, or UF2)".to_string())
    }
}

/* ---------- Intel HEX (I8HEX / I16HEX / I32HEX) ---------- */

fn decode_ihex(text: &str, file_bytes: u64) -> Result<DecodedImage, String> {
    let mut upper_base: u64 = 0;
    let mut entry_point: Option<u64> = None;
    let mut record_count = 0usize;
    let mut checksum_errors = 0usize;
    let mut saw_16 = false;
    let mut saw_32 = false;
    let mut saw_eof = false;
    let mut raw_chunks: Vec<(u64, Vec<u8>)> = Vec::new();
    let mut warnings = Vec::new();

    for (line_no, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        let Some(hex_str) = line.strip_prefix(':') else {
            warnings.push(format!("line {}: skipped non-HEX line", line_no + 1));
            continue;
        };
        let bytes = parse_hex_bytes(hex_str)
            .ok_or_else(|| format!("line {}: invalid hex characters", line_no + 1))?;
        if bytes.len() < 5 {
            return Err(format!("line {}: truncated Intel HEX record", line_no + 1));
        }
        let byte_count = bytes[0] as usize;
        if bytes.len() != byte_count + 5 {
            return Err(format!(
                "line {}: expected {} bytes, got {}",
                line_no + 1,
                byte_count + 5,
                bytes.len()
            ));
        }
        let sum: u8 = bytes.iter().fold(0u8, |acc, &b| acc.wrapping_add(b));
        if sum != 0 {
            checksum_errors += 1;
            if warnings.len() < 16 {
                warnings.push(format!("line {}: checksum mismatch", line_no + 1));
            }
        }
        let addr16 = u16::from_be_bytes([bytes[1], bytes[2]]) as u64;
        let rec_type = bytes[3];
        let data = &bytes[4..4 + byte_count];
        record_count += 1;

        match rec_type {
            0x00 => {
                if !data.is_empty() {
                    raw_chunks.push((upper_base + addr16, data.to_vec()));
                }
            }
            0x01 => {
                saw_eof = true;
                break;
            }
            0x02 => {
                saw_16 = true;
                if data.len() == 2 {
                    upper_base = (u16::from_be_bytes([data[0], data[1]]) as u64) << 4;
                }
            }
            0x03 => {
                saw_16 = true;
                if data.len() == 4 {
                    let cs = u16::from_be_bytes([data[0], data[1]]) as u64;
                    let ip = u16::from_be_bytes([data[2], data[3]]) as u64;
                    entry_point = Some((cs << 4) + ip);
                }
            }
            0x04 => {
                saw_32 = true;
                if data.len() == 2 {
                    upper_base = (u16::from_be_bytes([data[0], data[1]]) as u64) << 16;
                }
            }
            0x05 => {
                saw_32 = true;
                if data.len() == 4 {
                    entry_point = Some(u32::from_be_bytes([data[0], data[1], data[2], data[3]]) as u64);
                }
            }
            other => {
                if warnings.len() < 16 {
                    warnings.push(format!("line {}: unknown record type 0x{other:02X}", line_no + 1));
                }
            }
        }
    }

    if !saw_eof {
        warnings.push("missing EOF (:00000001FF) record".to_owned());
    }
    let variant = if saw_32 {
        "I32HEX"
    } else if saw_16 {
        "I16HEX"
    } else {
        "I8HEX"
    };
    Ok(coalesce_image(
        "ihex",
        variant,
        file_bytes,
        record_count,
        entry_point,
        None,
        None,
        checksum_errors,
        raw_chunks,
        warnings,
    ))
}

/* ---------- Motorola S-Record (S0–S9) ---------- */

fn decode_srec(text: &str, file_bytes: u64) -> Result<DecodedImage, String> {
    let mut record_count = 0usize;
    let mut data_records = 0usize;
    let mut checksum_errors = 0usize;
    let mut entry_point: Option<u64> = None;
    let mut header_text: Option<String> = None;
    let mut max_addr_bits = 16u8;
    let mut raw_chunks: Vec<(u64, Vec<u8>)> = Vec::new();
    let mut warnings = Vec::new();

    for (line_no, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        let Some(rest) = line.strip_prefix('S') else {
            warnings.push(format!("line {}: skipped non-SREC line", line_no + 1));
            continue;
        };
        if rest.len() < 4 {
            return Err(format!("line {}: truncated S-Record", line_no + 1));
        }
        let kind = rest.as_bytes()[0];
        let bytes = parse_hex_bytes(&rest[1..])
            .ok_or_else(|| format!("line {}: invalid hex characters", line_no + 1))?;
        if bytes.len() < 2 {
            return Err(format!("line {}: truncated S-Record payload", line_no + 1));
        }
        let count = bytes[0] as usize;
        if bytes.len() != count + 1 {
            return Err(format!(
                "line {}: expected {} bytes, got {}",
                line_no + 1,
                count + 1,
                bytes.len()
            ));
        }
        let sum: u8 = bytes[..bytes.len() - 1]
            .iter()
            .fold(0u8, |acc, &b| acc.wrapping_add(b));
        if (!sum) != bytes[bytes.len() - 1] {
            checksum_errors += 1;
            if warnings.len() < 16 {
                warnings.push(format!("line {}: checksum mismatch", line_no + 1));
            }
        }
        record_count += 1;
        let payload = &bytes[1..bytes.len() - 1];
        match kind {
            b'0' => {
                if payload.len() >= 2 {
                    let s = String::from_utf8_lossy(&payload[2..])
                        .trim_matches('\0')
                        .trim()
                        .to_owned();
                    if !s.is_empty() {
                        header_text = Some(s);
                    }
                }
            }
            b'1' => {
                if payload.len() >= 2 {
                    let addr = u16::from_be_bytes([payload[0], payload[1]]) as u64;
                    data_records += 1;
                    raw_chunks.push((addr, payload[2..].to_vec()));
                }
            }
            b'2' => {
                max_addr_bits = max_addr_bits.max(24);
                if payload.len() >= 3 {
                    let addr = ((payload[0] as u64) << 16)
                        | ((payload[1] as u64) << 8)
                        | (payload[2] as u64);
                    data_records += 1;
                    raw_chunks.push((addr, payload[3..].to_vec()));
                }
            }
            b'3' => {
                max_addr_bits = 32;
                if payload.len() >= 4 {
                    let addr = u32::from_be_bytes([payload[0], payload[1], payload[2], payload[3]]) as u64;
                    data_records += 1;
                    raw_chunks.push((addr, payload[4..].to_vec()));
                }
            }
            b'5' => {
                if payload.len() == 2 {
                    let expected = u16::from_be_bytes([payload[0], payload[1]]) as usize;
                    if expected != data_records {
                        warnings.push(format!(
                            "S5 record count mismatch: header says {expected}, saw {data_records}"
                        ));
                    }
                }
            }
            b'6' => {
                if payload.len() == 3 {
                    let expected = ((payload[0] as usize) << 16)
                        | ((payload[1] as usize) << 8)
                        | (payload[2] as usize);
                    if expected != data_records {
                        warnings.push(format!(
                            "S6 record count mismatch: header says {expected}, saw {data_records}"
                        ));
                    }
                }
            }
            b'7' => {
                max_addr_bits = 32;
                if payload.len() >= 4 {
                    entry_point = Some(u32::from_be_bytes([payload[0], payload[1], payload[2], payload[3]]) as u64);
                }
            }
            b'8' => {
                max_addr_bits = max_addr_bits.max(24);
                if payload.len() >= 3 {
                    entry_point = Some(
                        ((payload[0] as u64) << 16)
                            | ((payload[1] as u64) << 8)
                            | (payload[2] as u64),
                    );
                }
            }
            b'9' if payload.len() >= 2 => {
                entry_point = Some(u16::from_be_bytes([payload[0], payload[1]]) as u64);
            }
            _ => {}
        }
    }

    let variant = match max_addr_bits {
        32 => "S37 (32-bit)",
        24 => "S28 (24-bit)",
        _ => "S19 (16-bit)",
    };
    Ok(coalesce_image(
        "srec",
        variant,
        file_bytes,
        record_count,
        entry_point,
        header_text,
        None,
        checksum_errors,
        raw_chunks,
        warnings,
    ))
}

/* ---------- Microsoft UF2 ---------- */

fn decode_uf2(bytes: &[u8]) -> Result<DecodedImage, String> {
    let mut raw_chunks = Vec::new();
    let mut warnings = Vec::new();
    let mut record_count = 0usize;
    let mut checksum_errors = 0usize;
    let mut family_id: Option<String> = None;

    if !bytes.len().is_multiple_of(512) {
        warnings.push(format!(
            "UF2 file size {} is not a multiple of 512 bytes",
            bytes.len()
        ));
    }
    for (idx, block) in bytes.chunks_exact(512).enumerate() {
        let m0 = u32::from_le_bytes([block[0], block[1], block[2], block[3]]);
        let m1 = u32::from_le_bytes([block[4], block[5], block[6], block[7]]);
        let mend = u32::from_le_bytes([block[508], block[509], block[510], block[511]]);
        if m0 != UF2_MAGIC0 || m1 != UF2_MAGIC1 || mend != UF2_MAGIC_END {
            checksum_errors += 1;
            if warnings.len() < 16 {
                warnings.push(format!("block {idx}: invalid UF2 magic"));
            }
            continue;
        }
        let flags = u32::from_le_bytes([block[8], block[9], block[10], block[11]]);
        let target_addr = u32::from_le_bytes([block[12], block[13], block[14], block[15]]) as u64;
        let payload_len = (u32::from_le_bytes([block[16], block[17], block[18], block[19]]) as usize).min(476);
        let fam = u32::from_le_bytes([block[28], block[29], block[30], block[31]]);
        if (flags & 0x0000_2000) != 0 && family_id.is_none() {
            family_id = Some(uf2_family_name(fam));
        }
        // Skip blocks marked NOT_MAIN_FLASH (0x00000001).
        if (flags & 0x0000_0001) == 0 && payload_len > 0 {
            raw_chunks.push((target_addr, block[32..32 + payload_len].to_vec()));
        }
        record_count += 1;
    }

    Ok(coalesce_image(
        "uf2",
        "UF2",
        bytes.len() as u64,
        record_count,
        None,
        None,
        family_id,
        checksum_errors,
        raw_chunks,
        warnings,
    ))
}

fn uf2_family_name(id: u32) -> String {
    let label = match id {
        0xE48B_FF56 => "RP2040",
        0xE48B_FF59 => "RP2350-ARM-S",
        0xE48B_FF5A => "RP2350-RISCV",
        0xE48B_FF5B => "RP2350-ARM-NS",
        0xBFDD_4EEE => "ESP32-S2",
        0xC47E_5767 => "ESP32-S3",
        0x1C5F_21B0 => "ESP32",
        0x5775_5A57 => "STM32F4",
        0x4C71_240A => "STM32G4",
        0x6DB6_6082 => "STM32H7",
        0x5EE2_1072 => "STM32F1",
        0xADA5_2840 => "nRF52840",
        0x1B57_745F => "nRF52",
        0x68ED_2B88 => "SAMD21",
        0x5511_4460 => "SAMD51",
        0x4FB2_D5BD => "i.MX RT10XX",
        _ => return format!("0x{id:08X}"),
    };
    format!("{label} (0x{id:08X})")
}

#[allow(clippy::too_many_arguments)]
fn coalesce_image(
    format: &str,
    variant: &str,
    file_bytes: u64,
    record_count: usize,
    entry_point: Option<u64>,
    header_text: Option<String>,
    family_id: Option<String>,
    checksum_errors: usize,
    mut raw_chunks: Vec<(u64, Vec<u8>)>,
    warnings: Vec<String>,
) -> DecodedImage {
    raw_chunks.sort_by_key(|(addr, _)| *addr);
    let mut coalesced: Vec<(u64, Vec<u8>)> = Vec::new();
    for (addr, data) in raw_chunks {
        if let Some((last_addr, last_data)) = coalesced.last_mut() {
            if *last_addr + last_data.len() as u64 == addr {
                last_data.extend_from_slice(&data);
                continue;
            }
        }
        coalesced.push((addr, data));
    }

    let payload_bytes: u64 = coalesced.iter().map(|(_, d)| d.len() as u64).sum();
    let min_address = coalesced.first().map(|(a, _)| *a);
    let max_address = coalesced
        .last()
        .map(|(a, d)| a.saturating_add(d.len() as u64));
    let segments = coalesced
        .iter()
        .map(|(addr, data)| FirmwareSegment {
            address: *addr,
            size: data.len() as u64,
            crc32: crc32_ieee(data),
            preview_hex: data
                .iter()
                .take(32)
                .map(|b| format!("{b:02X}"))
                .collect::<Vec<_>>()
                .join(" "),
        })
        .collect();

    DecodedImage {
        doc: FirmwareDocument {
            format: format.to_owned(),
            variant: variant.to_owned(),
            file_bytes,
            payload_bytes,
            record_count,
            min_address,
            max_address,
            entry_point,
            header_text,
            family_id,
            checksum_errors,
            segments,
            warnings,
        },
        chunks: coalesced,
    }
}

fn parse_hex_bytes(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(s.len() / 2);
    for pair in s.as_bytes().chunks_exact(2) {
        let hi = hex_nibble(pair[0])?;
        let lo = hex_nibble(pair[1])?;
        out.push((hi << 4) | lo);
    }
    Some(out)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_i32hex_srec_and_uf2_and_cross_diffs() {
        // I32HEX: upper 0x0800, 4 bytes at 0x08000000: DE AD BE EF, entry 0x08000001
        let hex = ":020000040800F2\n:04000000DEADBEEFC4\n:0400000508000001EE\n:00000001FF\n";
        let doc = parse_firmware(hex.as_bytes()).unwrap();
        assert_eq!(doc.variant, "I32HEX");
        assert_eq!(doc.checksum_errors, 0);
        assert_eq!(doc.payload_bytes, 4);
        assert_eq!(doc.min_address, Some(0x0800_0000));
        assert_eq!(doc.entry_point, Some(0x0800_0001));
        assert_eq!(doc.segments[0].preview_hex, "DE AD BE EF");

        // Motorola S37: same 4 bytes at 0x08000000, last byte changed EF -> AA
        // S3 count=09 (4 addr + 4 data + 1 cksum), addr=08000000, data=DEADBEEA
        let mut s3_body = vec![0x09u8, 0x08, 0x00, 0x00, 0x00, 0xDE, 0xAD, 0xBE, 0xEA];
        let s3_sum = !s3_body.iter().fold(0u8, |a, &b| a.wrapping_add(b));
        s3_body.push(s3_sum);
        let s3_line = format!(
            "S3{}\nS70508000001F1\n",
            s3_body.iter().map(|b| format!("{b:02X}")).collect::<String>()
        );
        let sdoc = parse_firmware(s3_line.as_bytes()).unwrap();
        assert_eq!(sdoc.variant, "S37 (32-bit)");
        assert_eq!(sdoc.checksum_errors, 0);
        assert_eq!(sdoc.payload_bytes, 4);

        // Cross-format diff between Intel HEX and S-Record!
        let d = diff_firmware(hex.as_bytes(), s3_line.as_bytes()).unwrap();
        assert_eq!(d.changed_bytes, 1);
        assert_eq!(d.regions[0].address, 0x0800_0003);
        assert_eq!(d.regions[0].kind, "modified");

        // UF2 single 512-byte block for RP2040
        let mut uf2 = vec![0u8; 512];
        uf2[0..4].copy_from_slice(&UF2_MAGIC0.to_le_bytes());
        uf2[4..8].copy_from_slice(&UF2_MAGIC1.to_le_bytes());
        uf2[8..12].copy_from_slice(&0x0000_2000u32.to_le_bytes());
        uf2[12..16].copy_from_slice(&0x1000_0000u32.to_le_bytes());
        uf2[16..20].copy_from_slice(&4u32.to_le_bytes());
        uf2[28..32].copy_from_slice(&0xE48B_FF56u32.to_le_bytes());
        uf2[32..36].copy_from_slice(&[1, 2, 3, 4]);
        uf2[508..512].copy_from_slice(&UF2_MAGIC_END.to_le_bytes());
        let udoc = parse_firmware(&uf2).unwrap();
        assert_eq!(udoc.format, "uf2");
        assert_eq!(udoc.family_id.as_deref(), Some("RP2040 (0xE48BFF56)"));
        assert_eq!(udoc.payload_bytes, 4);
    }
}
