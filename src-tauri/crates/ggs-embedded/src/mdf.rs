//! ASAM MDF 3.x (`.mdf`, `.dat`) and MDF 4.x (`.mf4`) measurement file parser.
//!
//! Supports:
//! - **MDF 3.00–3.30**: `ID`, `HD`, `DG`, `CG`, `CN`, `CC` (linear), `TX`, and raw `DT`
//!   record decoding (both little-endian and big-endian files).
//! - **MDF 4.00–4.20**: `ID`, `##HD`, `##DG`, `##CG`, `##CN`, `##CC` (linear), `##TX`/`##MD`,
//!   `##DT`, `##DL`, and `##DZ` (zlib-compressed and transposed-deflated via `flate2`).
//! - Computes per-channel min/max/avg statistics and bounded preview samples.

use std::io::Read;

use flate2::read::ZlibDecoder;
use serde::Serialize;

/// Maximum MDF file size accepted (256 MiB).
pub const MAX_MDF_FILE: u64 = 256 * 1024 * 1024;
/// Maximum samples decoded per channel for stats/preview to keep large files instant.
const MAX_DECODE_SAMPLES: usize = 50_000;
/// Maximum preview points serialized per channel.
const MAX_PREVIEW_POINTS: usize = 64;

#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct MdfDocument {
    pub format: String,
    pub version: String,
    pub version_num: u16,
    pub program_id: String,
    pub file_bytes: u64,
    pub start_time: Option<String>,
    pub author: Option<String>,
    pub comment: Option<String>,
    pub group_count: usize,
    pub channel_count: usize,
    pub groups: Vec<MdfChannelGroup>,
    pub warnings: Vec<String>,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct MdfChannelGroup {
    pub index: usize,
    pub name: String,
    pub cycle_count: u64,
    pub record_bytes: u32,
    pub channels: Vec<MdfChannel>,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct MdfChannel {
    pub name: String,
    pub unit: String,
    pub channel_type: String,
    pub data_type: String,
    pub bit_offset: u32,
    pub bit_count: u32,
    pub sample_count: usize,
    pub min: Option<f64>,
    pub max: Option<f64>,
    pub avg: Option<f64>,
    pub preview: Vec<f64>,
}

/// Auto-detect MDF 3.x vs MDF 4.x from the 64-byte `ID` block and parse it.
pub fn parse_mdf(bytes: &[u8]) -> Result<MdfDocument, String> {
    if bytes.len() < 64 {
        return Err("file too small to be an ASAM MDF file (< 64 bytes)".to_string());
    }
    let magic = &bytes[0..8];
    if magic != b"MDF     " && magic != b"UnFinMF " {
        return Err("invalid MDF magic (expected 'MDF     ' or 'UnFinMF ')".to_string());
    }
    let version = cstr(&bytes[8..16]);
    let program_id = cstr(&bytes[16..24]);
    let version_num = u16::from_le_bytes([bytes[28], bytes[29]]);
    let mut warnings = Vec::new();
    if magic == b"UnFinMF " {
        warnings.push("unfinalized MDF file ('UnFinMF ') — cycle counts may be incomplete".to_owned());
    }

    if version_num >= 400 || version.starts_with('4') {
        parse_mdf4(bytes, version, version_num, program_id, warnings)
    } else {
        parse_mdf3(bytes, version, version_num, program_id, warnings)
    }
}

/* ---------- MDF 4.x (.mf4) ---------- */

fn parse_mdf4(
    bytes: &[u8],
    version: String,
    version_num: u16,
    program_id: String,
    mut warnings: Vec<String>,
) -> Result<MdfDocument, String> {
    if bytes.len() < 168 || &bytes[64..68] != b"##HD" {
        return Err("missing ##HD header block at offset 64 in MDF4 file".to_string());
    }
    let hd_links = read_u64_le(bytes, 80).unwrap_or(0) as usize;
    let first_dg = if hd_links >= 1 {
        read_u64_le(bytes, 88).unwrap_or(0)
    } else {
        0
    };
    let hd_comment_link = if hd_links >= 6 {
        read_u64_le(bytes, 88 + 5 * 8).unwrap_or(0)
    } else {
        0
    };
    let hd_data_off = 88 + hd_links * 8;
    let start_time_ns = read_u64_le(bytes, hd_data_off).unwrap_or(0);
    let start_time = (start_time_ns > 0).then(|| format!("{:.3} s (epoch ns={start_time_ns})", start_time_ns as f64 / 1e9));
    let comment = read_mdf4_text(bytes, hd_comment_link);

    let mut groups = Vec::new();
    let mut dg_off = first_dg;
    let mut guard = 0usize;

    while dg_off >= 64 && (dg_off as usize) + 24 <= bytes.len() && guard < 1024 {
        guard += 1;
        let off = dg_off as usize;
        if &bytes[off..off + 4] != b"##DG" {
            break;
        }
        let nlinks = read_u64_le(bytes, off + 16).unwrap_or(0) as usize;
        let next_dg = if nlinks >= 1 { read_u64_le(bytes, off + 24).unwrap_or(0) } else { 0 };
        let first_cg = if nlinks >= 2 { read_u64_le(bytes, off + 32).unwrap_or(0) } else { 0 };
        let data_link = if nlinks >= 3 { read_u64_le(bytes, off + 40).unwrap_or(0) } else { 0 };
        let dg_data_off = off + 24 + nlinks * 8;
        let rec_id_size = bytes.get(dg_data_off).copied().unwrap_or(0) as usize;

        let raw_data = extract_mdf4_data(bytes, data_link, &mut warnings);

        let mut cg_off = first_cg;
        let mut cg_guard = 0usize;
        while cg_off >= 64 && (cg_off as usize) + 24 <= bytes.len() && cg_guard < 256 {
            cg_guard += 1;
            let coff = cg_off as usize;
            if &bytes[coff..coff + 4] != b"##CG" {
                break;
            }
            let cg_links = read_u64_le(bytes, coff + 16).unwrap_or(0) as usize;
            let next_cg = if cg_links >= 1 { read_u64_le(bytes, coff + 24).unwrap_or(0) } else { 0 };
            let first_cn = if cg_links >= 2 { read_u64_le(bytes, coff + 32).unwrap_or(0) } else { 0 };
            let acq_name_link = if cg_links >= 3 { read_u64_le(bytes, coff + 40).unwrap_or(0) } else { 0 };
            let cg_data = coff + 24 + cg_links * 8;
            let cycle_count = read_u64_le(bytes, cg_data + 8).unwrap_or(0);
            let data_bytes = read_u32_le(bytes, cg_data + 24).unwrap_or(0);
            let inval_bytes = read_u32_le(bytes, cg_data + 28).unwrap_or(0);
            let stride = rec_id_size + data_bytes as usize + inval_bytes as usize;

            let group_name = read_mdf4_text(bytes, acq_name_link)
                .unwrap_or_else(|| format!("Group {}", groups.len() + 1));

            let mut channels = Vec::new();
            let mut cn_off = first_cn;
            let mut cn_guard = 0usize;
            while cn_off >= 64 && (cn_off as usize) + 24 <= bytes.len() && cn_guard < 4096 {
                cn_guard += 1;
                let noff = cn_off as usize;
                if &bytes[noff..noff + 4] != b"##CN" {
                    break;
                }
                let cn_links = read_u64_le(bytes, noff + 16).unwrap_or(0) as usize;
                let next_cn = if cn_links >= 1 { read_u64_le(bytes, noff + 24).unwrap_or(0) } else { 0 };
                let name_link = if cn_links >= 3 { read_u64_le(bytes, noff + 40).unwrap_or(0) } else { 0 };
                let cc_link = if cn_links >= 5 { read_u64_le(bytes, noff + 56).unwrap_or(0) } else { 0 };
                let unit_link = if cn_links >= 7 { read_u64_le(bytes, noff + 72).unwrap_or(0) } else { 0 };
                let cn_data = noff + 24 + cn_links * 8;

                let cn_type = bytes.get(cn_data).copied().unwrap_or(0);
                let data_type = bytes.get(cn_data + 2).copied().unwrap_or(0);
                let bit_offset = bytes.get(cn_data + 3).copied().unwrap_or(0) as u32;
                let byte_offset = read_u32_le(bytes, cn_data + 4).unwrap_or(0);
                let bit_count = read_u32_le(bytes, cn_data + 8).unwrap_or(0);
                let total_bit_offset = byte_offset.saturating_mul(8).saturating_add(bit_offset);

                let (scale, offset_val) = read_mdf4_linear_cc(bytes, cc_link);
                let ch_name = read_mdf4_text(bytes, name_link)
                    .unwrap_or_else(|| format!("ch_{}", channels.len()));
                let ch_unit = read_mdf4_text(bytes, unit_link).unwrap_or_default();

                let (sample_count, min, max, avg, preview) = if cn_type == 0 || cn_type == 2 {
                    if let Some(ref buf) = raw_data {
                        if stride > 0 && cycle_count > 0 && rec_id_size == 0 {
                            decode_mdf4_samples(
                                buf,
                                stride,
                                cycle_count as usize,
                                byte_offset as usize,
                                bit_offset,
                                bit_count,
                                data_type,
                                scale,
                                offset_val,
                            )
                        } else {
                            (0, None, None, None, Vec::new())
                        }
                    } else {
                        (0, None, None, None, Vec::new())
                    }
                } else {
                    (0, None, None, None, Vec::new())
                };

                channels.push(MdfChannel {
                    name: ch_name,
                    unit: ch_unit,
                    channel_type: mdf4_cn_type_name(cn_type).to_owned(),
                    data_type: mdf4_data_type_name(data_type).to_owned(),
                    bit_offset: total_bit_offset,
                    bit_count,
                    sample_count,
                    min,
                    max,
                    avg,
                    preview,
                });

                cn_off = next_cn;
            }

            groups.push(MdfChannelGroup {
                index: groups.len(),
                name: group_name,
                cycle_count,
                record_bytes: data_bytes,
                channels,
            });
            cg_off = next_cg;
        }

        dg_off = next_dg;
    }

    let channel_count: usize = groups.iter().map(|g| g.channels.len()).sum();
    Ok(MdfDocument {
        format: "mdf4".to_owned(),
        version,
        version_num,
        program_id,
        file_bytes: bytes.len() as u64,
        start_time,
        author: None,
        comment,
        group_count: groups.len(),
        channel_count,
        groups,
        warnings,
    })
}

fn read_mdf4_text(bytes: &[u8], link: u64) -> Option<String> {
    if link < 64 || (link as usize) + 24 > bytes.len() {
        return None;
    }
    let off = link as usize;
    let id = &bytes[off..off + 4];
    if id != b"##TX" && id != b"##MD" {
        return None;
    }
    let blen = read_u64_le(bytes, off + 8)? as usize;
    let end = off.saturating_add(blen).min(bytes.len());
    if end <= off + 24 {
        return None;
    }
    let s = cstr(&bytes[off + 24..end]);
    (!s.is_empty()).then_some(s)
}

fn read_mdf4_linear_cc(bytes: &[u8], link: u64) -> (f64, f64) {
    if link < 64 || (link as usize) + 24 > bytes.len() {
        return (1.0, 0.0);
    }
    let off = link as usize;
    if &bytes[off..off + 4] != b"##CC" {
        return (1.0, 0.0);
    }
    let nlinks = read_u64_le(bytes, off + 16).unwrap_or(0) as usize;
    let data_off = off + 24 + nlinks * 8;
    let cc_type = bytes.get(data_off).copied().unwrap_or(0);
    // cc_type == 1 is Linear: P1 (offset) + P2 * raw (scale), stored after 8-byte header + 16-byte range.
    if cc_type == 1 && data_off + 24 + 16 <= bytes.len() {
        let p1 = read_f64_le(bytes, data_off + 24).unwrap_or(0.0);
        let p2 = read_f64_le(bytes, data_off + 32).unwrap_or(1.0);
        return (p2, p1);
    }
    (1.0, 0.0)
}

fn extract_mdf4_data(bytes: &[u8], link: u64, warnings: &mut Vec<String>) -> Option<Vec<u8>> {
    if link < 64 || (link as usize) + 24 > bytes.len() {
        return None;
    }
    let off = link as usize;
    let id = &bytes[off..off + 4];
    let blen = read_u64_le(bytes, off + 8)? as usize;
    let end = off.saturating_add(blen).min(bytes.len());
    if id == b"##DT" {
        return Some(bytes[off + 24..end].to_vec());
    }
    if id == b"##DZ" && off + 48 <= end {
        let zip_type = bytes[off + 26];
        let zip_param = read_u32_le(bytes, off + 28).unwrap_or(0) as usize;
        let orig_len = read_u64_le(bytes, off + 32).unwrap_or(0) as usize;
        let data_len = read_u64_le(bytes, off + 40).unwrap_or(0) as usize;
        let comp_end = (off + 48 + data_len).min(end);
        let mut decoder = ZlibDecoder::new(&bytes[off + 48..comp_end]);
        let mut out = Vec::with_capacity(orig_len.min(16 * 1024 * 1024));
        if decoder.read_to_end(&mut out).is_err() {
            warnings.push("failed to decompress ##DZ block".to_owned());
            return None;
        }
        if zip_type == 1 && zip_param > 0 {
            // Transposed deflate: undo column-major transposition.
            let cols = zip_param;
            let rows = out.len() / cols;
            let mut untransposed = vec![0u8; out.len()];
            for c in 0..cols {
                for r in 0..rows {
                    untransposed[r * cols + c] = out[c * rows + r];
                }
            }
            let rem_start = rows * cols;
            if rem_start < out.len() {
                untransposed[rem_start..].copy_from_slice(&out[rem_start..]);
            }
            return Some(untransposed);
        }
        return Some(out);
    }
    if id == b"##DL" {
        let nlinks = read_u64_le(bytes, off + 16).unwrap_or(0) as usize;
        let mut combined = Vec::new();
        for i in 1..nlinks {
            let child = read_u64_le(bytes, off + 24 + i * 8).unwrap_or(0);
            if let Some(chunk) = extract_mdf4_data(bytes, child, warnings) {
                combined.extend_from_slice(&chunk);
                if combined.len() > 32 * 1024 * 1024 {
                    break;
                }
            }
        }
        return (!combined.is_empty()).then_some(combined);
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn decode_mdf4_samples(
    buf: &[u8],
    stride: usize,
    cycles: usize,
    byte_off: usize,
    bit_off: u32,
    bit_count: u32,
    data_type: u8,
    scale: f64,
    offset: f64,
) -> (usize, Option<f64>, Option<f64>, Option<f64>, Vec<f64>) {
    let available = buf.len() / stride;
    let n = cycles.min(available).min(MAX_DECODE_SAMPLES);
    if n == 0 || bit_count == 0 || bit_count > 64 {
        return (0, None, None, None, Vec::new());
    }
    let mut min = f64::INFINITY;
    let mut max = f64::NEG_INFINITY;
    let mut sum = 0.0f64;
    let mut count = 0usize;
    let mut preview = Vec::with_capacity(n.min(MAX_PREVIEW_POINTS));
    let preview_step = (n / MAX_PREVIEW_POINTS).max(1);

    for i in 0..n {
        let rec = &buf[i * stride..(i + 1) * stride];
        let Some(raw) = decode_numeric_field(rec, byte_off, bit_off, bit_count, data_type) else {
            continue;
        };
        let phys = raw * scale + offset;
        if !phys.is_finite() {
            continue;
        }
        if phys < min {
            min = phys;
        }
        if phys > max {
            max = phys;
        }
        sum += phys;
        count += 1;
        if i % preview_step == 0 && preview.len() < MAX_PREVIEW_POINTS {
            preview.push(phys);
        }
    }
    if count == 0 {
        (0, None, None, None, Vec::new())
    } else {
        (count, Some(min), Some(max), Some(sum / count as f64), preview)
    }
}

fn decode_numeric_field(
    rec: &[u8],
    byte_off: usize,
    bit_off: u32,
    bit_count: u32,
    data_type: u8,
) -> Option<f64> {
    let nbytes = ((bit_off + bit_count).div_ceil(8)) as usize;
    if byte_off + nbytes > rec.len() {
        return None;
    }
    let slice = &rec[byte_off..byte_off + nbytes];
    match data_type {
        // 0: unsigned LE, 1: unsigned BE
        0 => {
            let mut v = 0u64;
            for (i, &b) in slice.iter().enumerate().take(8) {
                v |= (b as u64) << (i * 8);
            }
            let mask = if bit_count >= 64 { u64::MAX } else { (1u64 << bit_count) - 1 };
            Some(((v >> bit_off) & mask) as f64)
        }
        1 => {
            let mut v = 0u64;
            for &b in slice.iter().take(8) {
                v = (v << 8) | (b as u64);
            }
            let mask = if bit_count >= 64 { u64::MAX } else { (1u64 << bit_count) - 1 };
            Some(((v >> bit_off) & mask) as f64)
        }
        // 2: signed LE, 3: signed BE
        2 | 3 => {
            let mut v = 0u64;
            if data_type == 2 {
                for (i, &b) in slice.iter().enumerate().take(8) {
                    v |= (b as u64) << (i * 8);
                }
            } else {
                for &b in slice.iter().take(8) {
                    v = (v << 8) | (b as u64);
                }
            }
            let shifted = v >> bit_off;
            let signed = if bit_count >= 64 {
                shifted as i64
            } else {
                let sign_bit = 1u64 << (bit_count - 1);
                let mask = (1u64 << bit_count) - 1;
                let u = shifted & mask;
                if (u & sign_bit) != 0 {
                    (u | !mask) as i64
                } else {
                    u as i64
                }
            };
            Some(signed as f64)
        }
        // 4: IEEE float LE, 5: IEEE float BE
        4 if bit_count == 32 && slice.len() >= 4 => {
            Some(f32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]) as f64)
        }
        4 if bit_count == 64 && slice.len() >= 8 => Some(f64::from_le_bytes([
            slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
        ])),
        5 if bit_count == 32 && slice.len() >= 4 => {
            Some(f32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]) as f64)
        }
        5 if bit_count == 64 && slice.len() >= 8 => Some(f64::from_be_bytes([
            slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
        ])),
        _ => None,
    }
}

fn mdf4_cn_type_name(t: u8) -> &'static str {
    match t {
        0 => "value",
        1 => "vlsd",
        2 => "master",
        3 => "virtual-master",
        4 => "sync",
        5 => "mlsd",
        6 => "virtual-data",
        _ => "other",
    }
}

fn mdf4_data_type_name(t: u8) -> &'static str {
    match t {
        0 => "uint-le",
        1 => "uint-be",
        2 => "int-le",
        3 => "int-be",
        4 => "float-le",
        5 => "float-be",
        6..=9 => "string",
        10 => "bytes",
        _ => "other",
    }
}

/* ---------- MDF 3.x (.mdf / .dat) ---------- */

fn parse_mdf3(
    bytes: &[u8],
    version: String,
    version_num: u16,
    program_id: String,
    warnings: Vec<String>,
) -> Result<MdfDocument, String> {
    let be = u16::from_le_bytes([bytes[24], bytes[25]]) != 0;
    let r16 = |o: usize| -> Option<u16> {
        let s = bytes.get(o..o + 2)?;
        Some(if be { u16::from_be_bytes([s[0], s[1]]) } else { u16::from_le_bytes([s[0], s[1]]) })
    };
    let r32 = |o: usize| -> Option<u32> {
        let s = bytes.get(o..o + 4)?;
        Some(if be {
            u32::from_be_bytes([s[0], s[1], s[2], s[3]])
        } else {
            u32::from_le_bytes([s[0], s[1], s[2], s[3]])
        })
    };

    if bytes.len() < 228 || &bytes[64..66] != b"HD" {
        return Err("missing HD header block at offset 64 in MDF3 file".to_string());
    }
    let first_dg = r32(68).unwrap_or(0) as usize;
    let date = cstr(&bytes[82..92]);
    let time = cstr(&bytes[92..100]);
    let author = cstr(&bytes[100..132]);
    let start_time = (!date.is_empty() || !time.is_empty()).then(|| format!("{date} {time}").trim().to_owned());

    let mut groups = Vec::new();
    let mut dg_off = first_dg;
    let mut guard = 0usize;

    while dg_off >= 64 && dg_off + 28 <= bytes.len() && guard < 1024 {
        guard += 1;
        if &bytes[dg_off..dg_off + 2] != b"DG" {
            break;
        }
        let next_dg = r32(dg_off + 4).unwrap_or(0) as usize;
        let first_cg = r32(dg_off + 8).unwrap_or(0) as usize;
        let data_off = r32(dg_off + 16).unwrap_or(0) as usize;

        let mut cg_off = first_cg;
        let mut cg_guard = 0usize;
        while cg_off >= 64 && cg_off + 26 <= bytes.len() && cg_guard < 256 {
            cg_guard += 1;
            if &bytes[cg_off..cg_off + 2] != b"CG" {
                break;
            }
            let next_cg = r32(cg_off + 4).unwrap_or(0) as usize;
            let first_cn = r32(cg_off + 8).unwrap_or(0) as usize;
            let record_bytes = r16(cg_off + 20).unwrap_or(0) as u32;
            let cycle_count = r32(cg_off + 22).unwrap_or(0) as u64;

            let mut channels = Vec::new();
            let mut cn_off = first_cn;
            let mut cn_guard = 0usize;
            while cn_off >= 64 && cn_off + 228 <= bytes.len() && cn_guard < 4096 {
                cn_guard += 1;
                if &bytes[cn_off..cn_off + 2] != b"CN" {
                    break;
                }
                let next_cn = r32(cn_off + 4).unwrap_or(0) as usize;
                let cc_off = r32(cn_off + 8).unwrap_or(0) as usize;
                let cn_type = r16(cn_off + 24).unwrap_or(0);
                let name = cstr(&bytes[cn_off + 26..cn_off + 58]);
                let bit_offset = r16(cn_off + 186).unwrap_or(0) as u32;
                let bit_count = r16(cn_off + 188).unwrap_or(0) as u32;
                let signal_type = r16(cn_off + 190).unwrap_or(0);

                let (unit, scale, offset_val) = read_mdf3_cc(bytes, cc_off, be);
                let dt_code = mdf3_to_mdf4_dtype(signal_type, be);
                let (sample_count, min, max, avg, preview) =
                    if data_off > 0 && data_off < bytes.len() && record_bytes > 0 && cycle_count > 0 {
                        decode_mdf4_samples(
                            &bytes[data_off..],
                            record_bytes as usize,
                            cycle_count as usize,
                            (bit_offset / 8) as usize,
                            bit_offset % 8,
                            bit_count,
                            dt_code,
                            scale,
                            offset_val,
                        )
                    } else {
                        (0, None, None, None, Vec::new())
                    };

                channels.push(MdfChannel {
                    name,
                    unit,
                    channel_type: if cn_type == 1 { "master".to_owned() } else { "value".to_owned() },
                    data_type: mdf4_data_type_name(dt_code).to_owned(),
                    bit_offset,
                    bit_count,
                    sample_count,
                    min,
                    max,
                    avg,
                    preview,
                });
                cn_off = next_cn;
            }

            groups.push(MdfChannelGroup {
                index: groups.len(),
                name: format!("Group {}", groups.len() + 1),
                cycle_count,
                record_bytes,
                channels,
            });
            cg_off = next_cg;
        }
        dg_off = next_dg;
    }

    let channel_count: usize = groups.iter().map(|g| g.channels.len()).sum();
    Ok(MdfDocument {
        format: "mdf3".to_owned(),
        version,
        version_num,
        program_id,
        file_bytes: bytes.len() as u64,
        start_time,
        author: (!author.is_empty()).then_some(author),
        comment: None,
        group_count: groups.len(),
        channel_count,
        groups,
        warnings,
    })
}

fn read_mdf3_cc(bytes: &[u8], off: usize, be: bool) -> (String, f64, f64) {
    if off < 64 || off + 46 > bytes.len() || &bytes[off..off + 2] != b"CC" {
        return (String::new(), 1.0, 0.0);
    }
    let unit = cstr(&bytes[off + 22..off + 42]);
    let formula = if be {
        u16::from_be_bytes([bytes[off + 42], bytes[off + 43]])
    } else {
        u16::from_le_bytes([bytes[off + 42], bytes[off + 43]])
    };
    if formula == 0 && off + 62 <= bytes.len() {
        let p1 = if be {
            f64::from_be_bytes(bytes[off + 46..off + 54].try_into().unwrap_or([0; 8]))
        } else {
            f64::from_le_bytes(bytes[off + 46..off + 54].try_into().unwrap_or([0; 8]))
        };
        let p2 = if be {
            f64::from_be_bytes(bytes[off + 54..off + 62].try_into().unwrap_or([0; 8]))
        } else {
            f64::from_le_bytes(bytes[off + 54..off + 62].try_into().unwrap_or([0; 8]))
        };
        return (unit, p2, p1);
    }
    (unit, 1.0, 0.0)
}

fn mdf3_to_mdf4_dtype(sig: u16, be: bool) -> u8 {
    match sig {
        0 => if be { 1 } else { 0 },
        1 => if be { 3 } else { 2 },
        2 | 3 => if be { 5 } else { 4 },
        13 => 0,
        14 => 2,
        15 | 16 => 4,
        9 => 1,
        10 => 3,
        11 | 12 => 5,
        _ => 10,
    }
}

fn cstr(slice: &[u8]) -> String {
    let end = slice.iter().position(|&b| b == 0).unwrap_or(slice.len());
    String::from_utf8_lossy(&slice[..end]).trim().to_owned()
}

fn read_u32_le(b: &[u8], o: usize) -> Option<u32> {
    let s = b.get(o..o + 4)?;
    Some(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

fn read_u64_le(b: &[u8], o: usize) -> Option<u64> {
    let s = b.get(o..o + 8)?;
    Some(u64::from_le_bytes([
        s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7],
    ]))
}

fn read_f64_le(b: &[u8], o: usize) -> Option<f64> {
    let s = b.get(o..o + 8)?;
    Some(f64::from_le_bytes([
        s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7],
    ]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_synthetic_mdf4_with_dt_samples() {
        // Minimal valid MDF 4.10 file: ID (0..64), HD (64..168), DG (168..232),
        // CG (232..336), CN (336..496), TX (496..536), DT (536..584)
        let mut buf = vec![0u8; 600];
        buf[0..8].copy_from_slice(b"MDF     ");
        buf[8..16].copy_from_slice(b"4.10    ");
        buf[16..24].copy_from_slice(b"GGS-TEST");
        buf[28..30].copy_from_slice(&410u16.to_le_bytes());

        // ##HD at 64 (len 104, 6 links)
        buf[64..68].copy_from_slice(b"##HD");
        buf[72..80].copy_from_slice(&104u64.to_le_bytes());
        buf[80..88].copy_from_slice(&6u64.to_le_bytes());
        buf[88..96].copy_from_slice(&168u64.to_le_bytes()); // first DG

        // ##DG at 168 (len 64, 4 links)
        buf[168..172].copy_from_slice(b"##DG");
        buf[176..184].copy_from_slice(&64u64.to_le_bytes());
        buf[184..192].copy_from_slice(&4u64.to_le_bytes());
        buf[200..208].copy_from_slice(&232u64.to_le_bytes()); // first CG
        buf[208..216].copy_from_slice(&536u64.to_le_bytes()); // DT data

        // ##CG at 232 (len 104, 6 links)
        buf[232..236].copy_from_slice(b"##CG");
        buf[240..248].copy_from_slice(&104u64.to_le_bytes());
        buf[248..256].copy_from_slice(&6u64.to_le_bytes());
        buf[264..272].copy_from_slice(&336u64.to_le_bytes()); // first CN
        // cg_data at 232 + 24 + 48 = 304
        buf[312..320].copy_from_slice(&3u64.to_le_bytes()); // cycle_count = 3
        buf[328..332].copy_from_slice(&4u32.to_le_bytes()); // data_bytes = 4

        // ##CN at 336 (len 160, 8 links)
        buf[336..340].copy_from_slice(b"##CN");
        buf[344..352].copy_from_slice(&160u64.to_le_bytes());
        buf[352..360].copy_from_slice(&8u64.to_le_bytes());
        buf[376..384].copy_from_slice(&496u64.to_le_bytes()); // name TX
        // cn_data at 336 + 24 + 64 = 424
        buf[424] = 0; // value channel
        buf[426] = 4; // IEEE float LE
        buf[432..436].copy_from_slice(&32u32.to_le_bytes()); // 32-bit float

        // ##TX at 496 (len 40)
        buf[496..500].copy_from_slice(b"##TX");
        buf[504..512].copy_from_slice(&40u64.to_le_bytes());
        buf[520..532].copy_from_slice(b"EngineSpeed\0");

        // ##DT at 536 (len 24 + 12 = 36)
        buf[536..540].copy_from_slice(b"##DT");
        buf[544..552].copy_from_slice(&36u64.to_le_bytes());
        buf[560..564].copy_from_slice(&1000.0f32.to_le_bytes());
        buf[564..568].copy_from_slice(&2000.0f32.to_le_bytes());
        buf[568..572].copy_from_slice(&3000.0f32.to_le_bytes());

        let doc = parse_mdf(&buf).unwrap();
        assert_eq!(doc.format, "mdf4");
        assert_eq!(doc.version, "4.10");
        assert_eq!(doc.channel_count, 1);
        let ch = &doc.groups[0].channels[0];
        assert_eq!(ch.name, "EngineSpeed");
        assert_eq!(ch.sample_count, 3);
        assert_eq!(ch.min, Some(1000.0));
        assert_eq!(ch.max, Some(3000.0));
        assert_eq!(ch.avg, Some(2000.0));
    }
}
