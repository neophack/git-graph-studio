//! The carve pass (module 21): the dumped memory regions are scanned for embedded
//! files by magic signature. The engine's shape is the classic one — a table of
//! (header magic, validator, extension) records over a linear scan — with the
//! performance rule that makes a 455 MiB dump scan finish in seconds: the dump is read
//! into memory once and every validator afterwards is a pure slice read. No per-hit
//! seeks, no per-block re-reads — those turn a scan into minutes of syscall waits
//! (every read of a dump file is also a real-time-scanner event on Windows), where the
//! same work in memory is a memchr pass at multiple gigabytes per second.
//!
//! The scan itself never walks bytes: for each format record, `memchr` jumps straight
//! to the positions of the magic's first byte at SIMD speed and the rest of the magic
//! is one slice compare. Every validator reads the length out of the file's own
//! structures or walks a bounded chain to its end marker — also in memory. A hit the
//! validator rejects is a false positive — process memory is full of constants that
//! only look like file headers — and is skipped, never reported.
//!
//! All validators and supported formats are aligned 1:1 with the MultiExtractor
//! reference engine (`extractor_code`), including:
//! - Graphics: PNG (chunk walker), JPG (APP0/APP1/APP13/COM/DQT), GIF, BMP (BI_RGB/RLE8/RLE4),
//!   ICO/CUR, WebP, TIF (IFD chain + StripByteCounts), TGA, PCX (RLE decoder + VGA palette),
//!   DDS (legacy + DX10/BC1-7/ATI1-2/cubemap/volume), EMF, WMF (standard + Placeable),
//!   IFF (`FORM` / `FOR4`), 3DS, EPS
//! - Fonts: TTF/OTF (`>= 8` known sfnt tags), TTC (v1/v2 DSIG), FON (NE `RT_FONTDIR`)
//! - Audio: WAV, MP3 (ID3v2 + raw MPEG-1/2/2.5 L1/L2/L3 frame sync + ID3v1), MID, OGG, XM, MOD, S3M
//! - Video: AVI, DAT (RIFF CDXA), ASF, MP4/MOV/3GP/M4A (ISO BMFF box tree), MKV/WebM (EBML),
//!   SWF (`FWS`/`CWS`/`ZWS`), MPG/VOB (MPEG-PS), FLC, BIK, SMK
//! - Archives / Docs / DB: ZIP, DOCX/XLSX/PPTX (OOXML), DOC/XLS/PPT/VSD (OLE2 CFBF),
//!   RAR, CAB, MPQ, PDF, DWG, SQLite

use std::path::Path;

use ggs_base::sink::BatchSink;

use crate::{CarvedEntry, Dump, DumpEvent, DumpScanOptions, DumpScanStart};

/// Bytes scanned between progress events.
const PROGRESS_EVERY: u64 = 8 * 1024 * 1024;
/// No minimum: a 67-byte PNG is a real file — the reference carver carves it too. The
/// cap bounds every end-marker search: a false-positive header pays one linear pass up to
/// this limit, and it must cover a 19 MB font collection carved out of a heap region.
pub const DEFAULT_MIN_SIZE: u64 = 0;
pub const DEFAULT_MAX_SIZE: u64 = 32 * 1024 * 1024;

/// What a scan produced, beyond the streamed events: the final counts for the log.
pub struct ScanOutcome {
    pub entries: u64,
    pub elapsed_ms: u64,
    pub cancelled: bool,
}

/// One validated carve result. Most validators inherit the spec's default `format` and
/// `tag`; multi-subtype container validators (OLE2, OOXML/ZIP, ISO BMFF, EBML) override
/// them per hit.
#[derive(Debug, Clone, PartialEq, Eq)]
struct CarveHit {
    offset: u64,
    size: u64,
    format: Option<&'static str>,
    tag: Option<&'static str>,
}

impl CarveHit {
    fn at(offset: u64, size: u64) -> Self {
        Self {
            offset,
            size,
            format: None,
            tag: None,
        }
    }

    fn typed(offset: u64, size: u64, format: &'static str, tag: &'static str) -> Self {
        Self {
            offset,
            size,
            format: Some(format),
            tag: Some(tag),
        }
    }
}

/// One format record: the header magic the scanner matches, the default family tag and
/// format name, any additional concrete format names it can emit (for filter matching),
/// and the validator that turns a hit into definite `CarveHit` records.
struct FormatSpec {
    format: &'static str,
    extra_formats: &'static [&'static str],
    tag: &'static str,
    magic: &'static [u8],
    detect: fn(&Detect) -> Vec<CarveHit>,
}

impl FormatSpec {
    fn emits(&self, format: &str) -> bool {
        self.format == format || self.extra_formats.contains(&format)
    }
}

/// The validator's view of one hit: the whole dump in memory (validators work in file
/// coordinates), the hit's offset, and the size cap every search respects. Every read
/// is a slice of the buffer — a validator can never cost a syscall.
struct Detect<'a> {
    data: &'a [u8],
    hit: u64,
    max_size: u64,
}

impl<'a> Detect<'a> {
    /// The hit's bytes, up to `len` (empty past the file's end).
    fn head(&self, len: usize) -> &'a [u8] {
        self.read_at(self.hit, len)
    }

    /// Up to `len` bytes at an absolute file offset — the available prefix when the
    /// range crosses the file's end (a file header sitting at a dump's tail must still
    /// parse its first bytes).
    fn read_at(&self, offset: u64, len: usize) -> &'a [u8] {
        if offset >= self.data.len() as u64 {
            return &[];
        }
        let start = offset as usize;
        let take = len.min(self.data.len() - start);
        &self.data[start..start + take]
    }

    /// One byte at an absolute file offset (a palette marker, a header word).
    fn byte_at(&self, offset: u64) -> u8 {
        self.read_at(offset, 1).first().copied().unwrap_or(0)
    }

    /// Little- and big-endian u16/u32/u64 at an absolute offset (zero past the end).
    fn u16_le_at(&self, offset: u64) -> u16 {
        let b = self.read_at(offset, 2);
        if b.len() == 2 {
            u16::from_le_bytes([b[0], b[1]])
        } else {
            0
        }
    }

    fn u16_be_at(&self, offset: u64) -> u16 {
        let b = self.read_at(offset, 2);
        if b.len() == 2 {
            u16::from_be_bytes([b[0], b[1]])
        } else {
            0
        }
    }

    fn u32_le_at(&self, offset: u64) -> u32 {
        let b = self.read_at(offset, 4);
        if b.len() == 4 {
            u32::from_le_bytes([b[0], b[1], b[2], b[3]])
        } else {
            0
        }
    }

    fn u32_be_at(&self, offset: u64) -> u32 {
        let b = self.read_at(offset, 4);
        if b.len() == 4 {
            u32::from_be_bytes([b[0], b[1], b[2], b[3]])
        } else {
            0
        }
    }

    fn u64_be_at(&self, offset: u64) -> u64 {
        let b = self.read_at(offset, 8);
        if b.len() == 8 {
            u64::from_be_bytes(b.try_into().expect("8 bytes"))
        } else {
            0
        }
    }

    /// Searches `needle` forward from `from` (an absolute file offset), bounded by the
    /// size cap and the file's end — one memchr pass over the buffer.
    fn find(&self, needle: &[u8], from: u64) -> Option<u64> {
        let limit = self
            .hit
            .saturating_add(self.max_size)
            .min(self.data.len() as u64);
        if from >= limit {
            return None;
        }
        find_in(&self.data[from as usize..limit as usize], needle).map(|at| from + at as u64)
    }

    /// Searches `needle` forward from `from` up to an explicit absolute `end` offset.
    fn find_bounded(&self, needle: &[u8], from: u64, end: u64) -> Option<u64> {
        let limit = end.min(self.data.len() as u64);
        if from >= limit {
            return None;
        }
        find_in(&self.data[from as usize..limit as usize], needle).map(|at| from + at as u64)
    }
}

/// The first occurrence of `needle` in `haystack`: memchr jumps to the first byte's
/// positions at SIMD speed, the slice compare confirms.
fn find_in(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    for at in memchr::memchr_iter(needle[0], haystack) {
        if at + needle.len() > haystack.len() {
            return None;
        }
        if &haystack[at..at + needle.len()] == needle {
            return Some(at);
        }
    }
    None
}

fn u16_at(buf: &[u8], at: usize) -> u16 {
    u16::from_le_bytes(
        buf.get(at..at + 2)
            .map_or([0; 2], |b| b.try_into().expect("slice")),
    )
}

fn u32_at(buf: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(
        buf.get(at..at + 4)
            .map_or([0; 4], |b| b.try_into().expect("slice")),
    )
}

fn u16_be(buf: &[u8], at: usize) -> u16 {
    u16::from_be_bytes(
        buf.get(at..at + 2)
            .map_or([0; 2], |b| b.try_into().expect("slice")),
    )
}

fn u32_be(buf: &[u8], at: usize) -> u32 {
    u32::from_be_bytes(
        buf.get(at..at + 4)
            .map_or([0; 4], |b| b.try_into().expect("slice")),
    )
}

fn is_ascii_fourcc(bytes: &[u8]) -> bool {
    bytes.len() == 4
        && bytes
            .iter()
            .all(|&b| b.is_ascii_alphanumeric() || b == b' ' || b == b'_')
}

/* ---------- Graphics validators ---------- */

/// PNG (`sub_44B302` + `sub_44B403`): validates signature + 13-byte IHDR, then walks
/// the chunk chain starting at offset 33 until `IEND` (`0x444E4549`).
fn png(d: &Detect) -> Vec<CarveHit> {
    let head = d.head(33);
    if head.len() < 33 || &head[12..16] != b"IHDR" || u32_be(head, 8) != 13 {
        return Vec::new();
    }
    let limit = d
        .hit
        .saturating_add(d.max_size)
        .min(d.data.len() as u64);
    let mut pos = d.hit + 33;
    for _ in 0..65_536 {
        if pos + 12 > limit {
            return Vec::new();
        }
        let chunk_hdr = d.read_at(pos, 8);
        let len = u64::from(u32_be(chunk_hdr, 0));
        let ctype = &chunk_hdr[4..8];
        if len > 0x200_0000 || !ctype.iter().all(|b| b.is_ascii_alphabetic()) {
            return Vec::new();
        }
        let Some(next) = pos.checked_add(12 + len) else {
            return Vec::new();
        };
        if next > limit {
            return Vec::new();
        }
        if ctype == b"IEND" {
            if len != 0 {
                return Vec::new();
            }
            return vec![CarveHit::at(d.hit, next - d.hit)];
        }
        pos = next;
    }
    Vec::new()
}

/// Valid JPEG markers between the opening segment and SOS: APP0..APP15, DQT, DHT,
/// SOF variants, DRI, and COM (`0xFE`).
const JPG_MARKS: &[u8] = &[
    0xC0, 0xC1, 0xC2, 0xC3, 0xC4, 0xC5, 0xC6, 0xC7, 0xC9, 0xCA, 0xCB, 0xCD, 0xCE, 0xCF, 0xDB, 0xDD,
    0xDE, 0xDF, 0xE0, 0xE1, 0xE2, 0xE3, 0xE4, 0xE5, 0xE6, 0xE7, 0xE8, 0xE9, 0xEA, 0xEB, 0xEC, 0xED,
    0xEE, 0xEF, 0xFE,
];

/// JPG (`sub_44B5E0`): accepts `FF D8 FF` followed by APP0 (`0xE0`), APP1/EXIF (`0xE1`),
/// APP13 (`0xED`), COM (`0xFE`), or DQT (`0xDB`), walks the marker chain to SOS (`0xDA`),
/// and scans to EOI (`FF D9`).
fn jpg(d: &Detect) -> Vec<CarveHit> {
    let head = d.head(6);
    if head.len() < 6 || !matches!(head[3], 0xE0 | 0xE1 | 0xED | 0xFE | 0xDB) {
        return Vec::new();
    }
    let first_len = u64::from(u16_be(head, 4));
    if first_len < 2 {
        return Vec::new();
    }
    let mut pos = d.hit + 2;
    let limit = d
        .hit
        .saturating_add(d.max_size)
        .min(d.data.len() as u64);
    for _ in 0..128 {
        if pos + 2 > limit {
            return Vec::new();
        }
        let m = d.read_at(pos, 2);
        if m.len() < 2 || m[0] != 0xFF {
            return Vec::new();
        }
        let mark = m[1];
        if mark == 0x00 || mark == 0xFF || mark == 0xD8 {
            return Vec::new();
        }
        if mark == 0xDA {
            let sos_len = u64::from(d.u16_be_at(pos + 2));
            if sos_len < 2 || pos + 2 + sos_len > limit {
                return Vec::new();
            }
            return d
                .find(&[0xFF, 0xD9], pos + 2 + sos_len)
                .map(|at| vec![CarveHit::at(d.hit, at + 2 - d.hit)])
                .unwrap_or_default();
        }
        if !JPG_MARKS.contains(&mark) {
            return Vec::new();
        }
        let seg = u64::from(d.u16_be_at(pos + 2));
        if seg < 2 {
            return Vec::new();
        }
        pos += 2 + seg;
    }
    Vec::new()
}

fn gif(d: &Detect) -> Vec<CarveHit> {
    let head = d.head(13);
    if head.len() < 13 || (&head[3..6] != b"87a" && &head[3..6] != b"89a") {
        return Vec::new();
    }
    let sw = u64::from(u16_at(head, 6));
    let sh = u64::from(u16_at(head, 8));
    let flags = head[10];
    if !(1..=16384).contains(&sw) || !(1..=16384).contains(&sh) {
        return Vec::new();
    }
    let mut pos = d.hit + 13;
    if flags & 0x80 != 0 {
        pos += 3 * (1u64 << (u64::from(flags & 7) + 1)); // the global colour table
    }
    let limit = d
        .hit
        .saturating_add(d.max_size)
        .min(d.data.len() as u64);
    for _ in 0..4096 {
        if pos >= limit {
            return Vec::new();
        }
        match d.byte_at(pos) {
            0x3B => return vec![CarveHit::at(d.hit, pos + 1 - d.hit)],
            0x21 => {
                pos += 2;
                loop {
                    if pos >= limit {
                        return Vec::new();
                    }
                    let len = u64::from(d.byte_at(pos));
                    pos += 1 + len;
                    if len == 0 {
                        break;
                    }
                }
            }
            0x2C => {
                let lflags = d.byte_at(pos + 9);
                pos += 10;
                if lflags & 0x80 != 0 {
                    pos += 3 * (1u64 << (u64::from(lflags & 7) + 1));
                }
                if pos >= limit || d.byte_at(pos) > 11 {
                    return Vec::new();
                }
                pos += 1;
                loop {
                    if pos >= limit {
                        return Vec::new();
                    }
                    let len = u64::from(d.byte_at(pos));
                    pos += 1 + len;
                    if len == 0 {
                        break;
                    }
                }
            }
            _ => return Vec::new(),
        }
    }
    Vec::new()
}

/// BMP (`sub_44B79A`): classic 40-byte BITMAPINFOHEADER, supporting `BI_RGB` (0),
/// `BI_RLE8` (1), and `BI_RLE4` (2), with 32bpp size tolerance `<= 4`.
fn bmp(d: &Detect) -> Vec<CarveHit> {
    let head = d.head(54);
    if head.len() < 54 {
        return Vec::new();
    }
    let bfsize = u64::from(u32_at(head, 2));
    let reserved = u32_at(head, 6);
    let offbits = u64::from(u32_at(head, 10));
    if reserved != 0 || bfsize < 54 || bfsize > d.max_size || !(54..=bfsize).contains(&offbits) {
        return Vec::new();
    }
    if u32_at(head, 14) != 40 {
        return Vec::new();
    }
    let w = u32_at(head, 18) as i32;
    let h = u32_at(head, 22) as i32;
    let planes = u16_at(head, 26);
    let bpp = u16_at(head, 28);
    let comp = u32_at(head, 30);
    let sizeimg = u64::from(u32_at(head, 34));
    let clr = u64::from(u32_at(head, 46));
    if !(1..=32768).contains(&w) || h == 0 || h.unsigned_abs() > 32768 {
        return Vec::new();
    }
    if planes != 1 || !matches!(bpp, 1 | 2 | 4 | 8 | 16 | 24 | 32) || comp > 2 {
        return Vec::new();
    }
    if comp == 0 {
        let stride = (w as u64 * u64::from(bpp)).div_ceil(32) * 4;
        let calc = stride * h.unsigned_abs() as u64;
        let ok_img = sizeimg == 0
            || sizeimg == calc
            || (bpp == 32 && sizeimg.abs_diff(calc) <= 4);
        if !ok_img {
            return Vec::new();
        }
        let palbytes = if clr > 0 {
            4 * clr
        } else if bpp <= 8 {
            4 * (1u64 << bpp)
        } else {
            0
        };
        if offbits + calc > bfsize || bfsize > offbits + calc + palbytes + 64 {
            return Vec::new();
        }
    } else {
        // BI_RLE8 (1) requires 8bpp; BI_RLE4 (2) requires 4bpp.
        if (comp == 1 && bpp != 8) || (comp == 2 && bpp != 4) {
            return Vec::new();
        }
        if sizeimg == 0 || offbits + sizeimg > bfsize || bfsize > offbits + sizeimg + 64 {
            return Vec::new();
        }
    }
    vec![CarveHit::at(d.hit, bfsize)]
}

/// One icon-directory entry: a BITMAPINFOHEADER bitmap (1/4/8/24/32bpp) whose XOR + AND
/// planes add up to the entry's declared `bytes_in_res`, or an embedded PNG whose IEND
/// lands at the declared length.
fn icon_entry(d: &Detect, img: u64, bres: u64) -> bool {
    if bres == 0 || img + bres > d.hit + d.max_size {
        return false;
    }
    let head = d.read_at(img, 40);
    if head.len() == 40 && u32_at(head, 0) == 40 {
        let w = u32_at(head, 4) as i32;
        let h = u32_at(head, 8) as i32;
        let planes = u16_at(head, 12);
        let bpp = u16_at(head, 14);
        let comp = u32_at(head, 16);
        if planes != 1 || !matches!(bpp, 1 | 4 | 8 | 24 | 32) || comp != 0 {
            return false;
        }
        if !(1..=256).contains(&w) || h != 2 * w {
            return false;
        }
        let pal = if bpp <= 8 { 4 * (1u64 << bpp) } else { 0 };
        let xor_row = (w as u64 * u64::from(bpp)).div_ceil(32) * 4;
        let and_row = (w as u64).div_ceil(32) * 4;
        return 40 + pal + xor_row * w as u64 + and_row * w as u64 == bres;
    }
    if d.read_at(img, 8) == b"\x89PNG\r\n\x1a\n" {
        return match d.find(b"IEND\xAE\x42\x60\x82", img + 8) {
            Some(at) => at + 8 - img == bres,
            None => false,
        };
    }
    false
}

/// The icon-directory walk shared by ICO and CUR: every entry carves at its own
/// image offset with its declared length.
fn icon_dir(d: &Detect, want_type: u8) -> Vec<CarveHit> {
    let head = d.head(6 + 64 * 16);
    if head.len() < 6 || head.get(2) != Some(&want_type) || head.get(3) != Some(&0) {
        return Vec::new();
    }
    let count = usize::from(u16_at(head, 4));
    if count == 0 || count > 64 || head.len() < 6 + count * 16 {
        return Vec::new();
    }
    let mut out = Vec::new();
    for i in 0..count {
        let at = 6 + i * 16;
        let bres = u64::from(u32_at(head, at + 8));
        let ioff = u64::from(u32_at(head, at + 12));
        if ioff < (6 + 16 * count) as u64 || !icon_entry(d, d.hit + ioff, bres) {
            return Vec::new();
        }
        out.push(CarveHit::at(d.hit + ioff, bres));
    }
    out
}

/// The RIFF family: WebP, WAV (`sub_449CD3`), AVI (`sub_44A14A`), and CDXA DAT (`sub_449C64`).
fn riff_len(d: &Detect, form: &[u8], min_body: u64) -> Vec<CarveHit> {
    let head = d.head(16);
    if head.get(8..12) != Some(form) {
        return Vec::new();
    }
    let size = u64::from(u32_at(head, 4));
    if size < min_body || size + 8 > d.max_size {
        return Vec::new();
    }
    vec![CarveHit::at(d.hit, 8 + size)]
}

fn webp(d: &Detect) -> Vec<CarveHit> {
    riff_len(d, b"WEBP", 20)
}

/// WAV (`sub_449CD3`): `RIFF` + `WAVE` + `fmt `, `avgBytesPerSec` (+28) != 0 when fmt chunk
/// is immediately at +12, total size `>= 0x2C`.
fn wav(d: &Detect) -> Vec<CarveHit> {
    let head = d.head(36);
    if head.len() < 20 || &head[8..12] != b"WAVE" {
        return Vec::new();
    }
    let size = u64::from(u32_at(head, 4));
    if size < 36 || size + 8 > d.max_size {
        return Vec::new();
    }
    if &head[12..16] != b"fmt " && &head[12..16] != b"JUNK" && &head[12..16] != b"LIST" {
        return Vec::new();
    }
    vec![CarveHit::at(d.hit, 8 + size)]
}

/// AVI (`sub_44A14A`): `RIFF` + `AVI ` + `LIST`.
fn avi(d: &Detect) -> Vec<CarveHit> {
    let head = d.head(16);
    if head.get(8..12) != Some(b"AVI ") || head.get(12..16) != Some(b"LIST") {
        return Vec::new();
    }
    let size = u64::from(u32_at(head, 4));
    if size < 200 || size + 8 > d.max_size {
        return Vec::new();
    }
    vec![CarveHit::at(d.hit, 8 + size)]
}

/// VCD RIFF CDXA (`sub_449C64`): `RIFF` + `CDXA` + `fmt `.
fn cdxa_dat(d: &Detect) -> Vec<CarveHit> {
    let head = d.head(16);
    if head.get(8..12) != Some(b"CDXA") || head.get(12..16) != Some(b"fmt ") {
        return Vec::new();
    }
    let size = u64::from(u32_at(head, 4));
    if size < 36 || size + 8 > d.max_size {
        return Vec::new();
    }
    vec![CarveHit::at(d.hit, 8 + size)]
}

/// TIFF (`sub_44A3F1`): endian-aware IFD chain walker with `StripOffsets`/`StripByteCounts`
/// and `TileOffsets`/`TileByteCounts` accounting.
fn tiff(d: &Detect) -> Vec<CarveHit> {
    let head = d.head(8);
    if head.len() < 8 {
        return Vec::new();
    }
    let le = &head[0..4] == b"II\x2A\x00";
    if !le && &head[0..4] != b"MM\x00\x2A" {
        return Vec::new();
    }
    let read_u16 = |off: u64| -> u16 {
        if le {
            d.u16_le_at(off)
        } else {
            d.u16_be_at(off)
        }
    };
    let read_u32 = |off: u64| -> u32 {
        if le {
            d.u32_le_at(off)
        } else {
            d.u32_be_at(off)
        }
    };
    let mut ifd = u64::from(read_u32(d.hit + 4));
    if ifd < 8 || ifd > d.max_size {
        return Vec::new();
    }
    let mut end = 8u64;
    let mut seen_ifds = Vec::new();
    for _ in 0..64 {
        if ifd < 8 || ifd + 2 > d.max_size || seen_ifds.contains(&ifd) {
            return Vec::new();
        }
        seen_ifds.push(ifd);
        let count = usize::from(read_u16(d.hit + ifd));
        if count == 0 || count > 512 {
            return Vec::new();
        }
        let ifd_end = ifd + 2 + 12 * count as u64 + 4;
        if ifd_end > d.max_size {
            return Vec::new();
        }
        end = end.max(ifd_end);
        let mut strip_offsets: Vec<u64> = Vec::new();
        let mut strip_counts: Vec<u64> = Vec::new();
        let mut tile_offsets: Vec<u64> = Vec::new();
        let mut tile_counts: Vec<u64> = Vec::new();

        for i in 0..count {
            let entry = d.hit + ifd + 2 + (i * 12) as u64;
            let tag = read_u16(entry);
            let typ = read_u16(entry + 2);
            let n = u64::from(read_u32(entry + 4));
            if tag == 0x8649 || tag < 0x00FE || typ == 0 || typ > 12 {
                return Vec::new();
            }
            let elem_size: u64 = match typ {
                1 | 2 | 6 | 7 => 1,
                3 | 8 => 2,
                4 | 9 | 11 => 4,
                5 | 10 | 12 => 8,
                _ => return Vec::new(),
            };
            let Some(total_size) = n.checked_mul(elem_size) else {
                return Vec::new();
            };
            if total_size > 4 {
                let off = u64::from(read_u32(entry + 8));
                if off.checked_add(total_size).is_none_or(|e| e > d.max_size) {
                    return Vec::new();
                }
                end = end.max(off + total_size);
            }
            if matches!(tag, 0x0111 | 0x0117 | 0x0144 | 0x0145) && n <= 4096 {
                let vals = tiff_read_array(d, entry, typ, n, le);
                match tag {
                    0x0111 => strip_offsets = vals,
                    0x0117 => strip_counts = vals,
                    0x0144 => tile_offsets = vals,
                    0x0145 => tile_counts = vals,
                    _ => {}
                }
            }
        }
        for (o, c) in strip_offsets.iter().zip(strip_counts.iter()) {
            if let Some(e) = o.checked_add(*c) {
                if e <= d.max_size {
                    end = end.max(e);
                }
            }
        }
        for (o, c) in tile_offsets.iter().zip(tile_counts.iter()) {
            if let Some(e) = o.checked_add(*c) {
                if e <= d.max_size {
                    end = end.max(e);
                }
            }
        }
        let next_ifd = u64::from(read_u32(d.hit + ifd + 2 + 12 * count as u64));
        if next_ifd == 0 {
            break;
        }
        ifd = next_ifd;
    }
    vec![CarveHit::at(d.hit, end)]
}

fn tiff_read_array(d: &Detect, entry: u64, typ: u16, count: u64, le: bool) -> Vec<u64> {
    let elem_size: u64 = match typ {
        3 => 2,
        4 => 4,
        _ => return Vec::new(),
    };
    let total = count * elem_size;
    let base = if total <= 4 {
        entry + 8
    } else {
        let off = if le {
            u64::from(d.u32_le_at(entry + 8))
        } else {
            u64::from(d.u32_be_at(entry + 8))
        };
        d.hit + off
    };
    let mut out = Vec::with_capacity(count as usize);
    for i in 0..count {
        let at = base + i * elem_size;
        let v = match (elem_size, le) {
            (2, true) => u64::from(d.u16_le_at(at)),
            (2, false) => u64::from(d.u16_be_at(at)),
            (4, true) => u64::from(d.u32_le_at(at)),
            (4, false) => u64::from(d.u32_be_at(at)),
            _ => 0,
        };
        out.push(v);
    }
    out
}

/// EMF (`sub_44A5EE`): `iType == 1`, `nSize >= 88`, `dSignature == " EMF"`, `nBytes (+48)`
/// gives the file size.
fn emf(d: &Detect) -> Vec<CarveHit> {
    let head = d.head(80);
    if head.len() < 56
        || u32_at(head, 0) != 1
        || u32_at(head, 4) < 88
        || u32_at(head, 40) != 0x464D_4520
    {
        return Vec::new();
    }
    let bytes = u64::from(u32_at(head, 48));
    if bytes >= 88 && bytes <= d.max_size {
        vec![CarveHit::at(d.hit, bytes)]
    } else {
        Vec::new()
    }
}

/// Standard WMF (`sub_44ACE7`): validates header, `mtNoObjects <= 10000`, `mtMaxRecord`,
/// `mtNoParameters == 0`, and walks records to the EOF record (`size == 3, func == 0`).
fn wmf_at(d: &Detect, base: u64, prefix: u64) -> Vec<CarveHit> {
    let head = d.read_at(base, 18);
    if head.len() < 18 || u16_at(head, 0) > 2 || u16_at(head, 0) == 0 || u16_at(head, 2) != 9 {
        return Vec::new();
    }
    let ver = u16_at(head, 4);
    if !matches!(ver, 0x100 | 0x200 | 0x300 | 0x30C) {
        return Vec::new();
    }
    let words = u64::from(u32_at(head, 6));
    let no_objects = u16_at(head, 10);
    let max_record = u32_at(head, 12);
    let no_params = u16_at(head, 16);
    if no_objects > 10_000 || max_record == 0 || max_record == u32::MAX || no_params != 0 {
        return Vec::new();
    }
    let Some(body_bytes) = words.checked_mul(2) else {
        return Vec::new();
    };
    let Some(total) = prefix.checked_add(body_bytes) else {
        return Vec::new();
    };
    if body_bytes < 18 || total > d.max_size {
        return Vec::new();
    }
    let mut pos = base + 18;
    let body_end = base + body_bytes;
    while pos + 6 <= body_end {
        let record = u64::from(d.u32_le_at(pos));
        if record < 3 {
            return Vec::new();
        }
        let Some(next) = pos.checked_add(record * 2) else {
            return Vec::new();
        };
        if next > body_end {
            return Vec::new();
        }
        pos = next;
    }
    if pos != body_end {
        return Vec::new();
    }
    vec![CarveHit::at(d.hit, total)]
}

fn wmf(d: &Detect) -> Vec<CarveHit> {
    // Skip standard WMF header immediately preceded by an Aldus Placeable WMF header
    // (already carved in full by `wmf_placeable`).
    if d.hit >= 22 && d.u32_le_at(d.hit - 22) == 0x9AC6_CDD7 {
        return Vec::new();
    }
    wmf_at(d, d.hit, 0)
}

/// Placeable WMF (Aldus `0x9AC6CDD7` 22-byte header followed by standard WMF).
fn wmf_placeable(d: &Detect) -> Vec<CarveHit> {
    let head = d.head(22);
    if head.len() < 22 || u32_at(head, 0) != 0x9AC6_CDD7 {
        return Vec::new();
    }
    // Checksum at +20 is XOR of first 10 u16 words.
    let mut xor = 0u16;
    for i in 0..10 {
        xor ^= u16_at(head, i * 2);
    }
    if xor != u16_at(head, 20) {
        return Vec::new();
    }
    wmf_at(d, d.hit + 22, 22)
}

/// TGA (`sub_44A2BB`): uncompressed RGB (type 2), no colour map, zero origins,
/// 24/32bpp, `5..=5000` dims, aspect ratio `< 200`.
fn tga(d: &Detect) -> Vec<CarveHit> {
    let head = d.head(18);
    if head.len() < 18 {
        return Vec::new();
    }
    let id_len = u64::from(head[0]);
    if head[1] != 0 || head[2] != 2 {
        return Vec::new();
    }
    // Colour map spec (3..8) and x/y origin (8..12) must be zero.
    if head[3..12].iter().any(|&b| b != 0) {
        return Vec::new();
    }
    let width = u64::from(u16_at(head, 12));
    let height = u64::from(u16_at(head, 14));
    let depth = u64::from(head[16]);
    let bytes_pp = match depth {
        24 => 3,
        32 => 4,
        _ => return Vec::new(),
    };
    if !(5..=5000).contains(&width) || !(5..=5000).contains(&height) {
        return Vec::new();
    }
    if width.max(height) / width.min(height) >= 200 {
        return Vec::new();
    }
    let size = width * height * bytes_pp;
    let total = 18 + id_len + size;
    if total > d.max_size {
        return Vec::new();
    }
    vec![CarveHit::at(d.hit, total)]
}

/// PCX (`sub_44A1BB`): RLE-decodes `planes * bpl * height` scanline bytes, then checks
/// for the `0x0C` 256-color VGA palette (+769 bytes).
fn pcx(d: &Detect) -> Vec<CarveHit> {
    let head = d.head(128);
    if head.len() < 128 {
        return Vec::new();
    }
    if u32_at(head, 70) != 0 || u32_at(head, 124) != 0 {
        return Vec::new();
    }
    let xmin = u64::from(u16_at(head, 4));
    let ymin = u64::from(u16_at(head, 6));
    let xmax = u64::from(u16_at(head, 8));
    let ymax = u64::from(u16_at(head, 10));
    let planes = u64::from(head[65]);
    let bpl = u64::from(u16_at(head, 66));
    if planes == 0 || planes > 4 || bpl == 0 || bpl > 8192 || xmax < xmin || ymax < ymin {
        return Vec::new();
    }
    let width = xmax - xmin + 1;
    let height = ymax - ymin + 1;
    if width > 16_384 || height > 16_384 {
        return Vec::new();
    }
    let Some(mut remaining) = planes.checked_mul(bpl).and_then(|v| v.checked_mul(height)) else {
        return Vec::new();
    };
    if remaining == 0 || remaining > d.max_size {
        return Vec::new();
    }
    let limit = d
        .hit
        .saturating_add(d.max_size)
        .min(d.data.len() as u64);
    let mut pos = d.hit + 128;
    while remaining > 0 {
        if pos >= limit {
            return Vec::new();
        }
        let b = d.byte_at(pos);
        if (b & 0xC0) == 0xC0 {
            let run = u64::from(b & 0x3F);
            if run == 0 || run > remaining || pos + 2 > limit {
                return Vec::new();
            }
            pos += 2;
            remaining -= run;
        } else {
            pos += 1;
            remaining -= 1;
        }
    }
    if planes == 1 && pos < limit && d.byte_at(pos) == 0x0C {
        pos += 769;
    }
    if pos - d.hit <= d.max_size {
        vec![CarveHit::at(d.hit, pos - d.hit)]
    } else {
        Vec::new()
    }
}

/// DXGI_FORMAT lookup table (`sub_44F3F7`): returns `(bits_per_pixel, bytes_per_4x4_block)`.
fn dxgi_format_size(fmt: u32) -> Option<(u64, u64)> {
    match fmt {
        1..=4 => Some((128, 0)),
        5..=8 => Some((96, 0)),
        9..=22 => Some((64, 0)),
        23..=47 | 67 | 87..=93 => Some((32, 0)),
        48..=59 | 85 | 86 | 115 => Some((16, 0)),
        60..=65 => Some((8, 0)),
        66 => Some((1, 0)),
        70..=72 | 79..=81 => Some((0, 8)),                  // BC1, BC4
        73..=78 | 82..=84 | 94..=99 => Some((0, 16)),       // BC2, BC3, BC5, BC6H, BC7
        _ => None,
    }
}

/// DDS (`sub_44AA8E` + `sub_44F547` + `sub_44F750` + `sub_44F3F7`): supports legacy
/// DXT1–DXT5, ATI1/ATI2, BC4/BC5, DX10 extended headers (BC1–BC7/BC6H/uncompressed),
/// mipmap chains, cubemap faces (`dwCaps2 & 0x200`), volume depth (`dwCaps2 & 0x200000`),
/// and DX10 texture arrays.
fn dds(d: &Detect) -> Vec<CarveHit> {
    let head = d.head(148);
    if head.len() < 128 || u32_at(head, 4) != 124 || u32_at(head, 76) != 32 {
        return Vec::new();
    }
    let flags = u32_at(head, 8);
    let height = u64::from(u32_at(head, 12));
    let width = u64::from(u32_at(head, 16));
    let raw_depth = u64::from(u32_at(head, 24));
    let mips = if flags & 0x2_0000 != 0 {
        u64::from(u32_at(head, 28)).max(1)
    } else {
        1
    };
    let pf_flags = u32_at(head, 80);
    let fourcc = u32_at(head, 84);
    let rgb_bits = u64::from(u32_at(head, 88));
    let caps2 = u32_at(head, 112);

    if width == 0 || height == 0 || width > 16_384 || height > 16_384 {
        return Vec::new();
    }

    let mut header_bytes = 128u64;
    let mut depth = 1u64;
    let mut array_size = 1u64;
    let mut faces = 1u64;
    let (bpp, block_bytes): (u64, u64);

    if (pf_flags & 4) != 0 && fourcc == 0x3031_5844 {
        // DX10 extended header (+20 bytes)
        if head.len() < 148 {
            return Vec::new();
        }
        header_bytes = 148;
        let dxgi_fmt = u32_at(head, 128);
        let res_dim = u32_at(head, 132);
        let misc_flag = u32_at(head, 136);
        array_size = u64::from(u32_at(head, 140));
        let misc_flags2 = u32_at(head, 144);
        if array_size == 0 || array_size > 2048 || (misc_flags2 & 7) > 4 {
            return Vec::new();
        }
        if (misc_flag & !4) != 0 || (misc_flags2 & !7) != 0 {
            return Vec::new();
        }
        let Some((b, blk)) = dxgi_format_size(dxgi_fmt) else {
            return Vec::new();
        };
        bpp = b;
        block_bytes = blk;
        match res_dim {
            2 => {
                if height != 1 || (misc_flag & 4) != 0 || (caps2 & 0x20_0200) != 0 {
                    return Vec::new();
                }
            }
            3 => {
                if (caps2 & 0x20_0000) != 0 {
                    return Vec::new();
                }
                if (misc_flag & 4) != 0 {
                    if width != height {
                        return Vec::new();
                    }
                    faces = 6;
                } else if (caps2 & 0x200) != 0 {
                    return Vec::new();
                }
            }
            4 => {
                if array_size != 1
                    || (misc_flag & 4) != 0
                    || (caps2 & 0x200) != 0
                    || (flags & 0x80_0000) == 0
                    || raw_depth == 0
                    || raw_depth > 2048
                {
                    return Vec::new();
                }
                depth = raw_depth;
            }
            _ => return Vec::new(),
        }
    } else {
        // Legacy DDS pixel format (`sub_44F547`)
        if (pf_flags & 4) != 0 || fourcc != 0 {
            match &head[84..88] {
                b"DXT1" | b"ATI1" | b"BC4U" | b"BC4S" => {
                    bpp = 0;
                    block_bytes = 8;
                }
                b"DXT2" | b"DXT3" | b"DXT4" | b"DXT5" | b"ATI2" | b"BC5U" | b"BC5S" => {
                    bpp = 0;
                    block_bytes = 16;
                }
                _ => match fourcc {
                    36 => {
                        bpp = 64;
                        block_bytes = 0;
                    }
                    110..=112 => {
                        bpp = 64;
                        block_bytes = 0;
                    }
                    113 => {
                        bpp = 64;
                        block_bytes = 0;
                    }
                    114 | 115 => {
                        bpp = 32;
                        block_bytes = 0;
                    }
                    116 => {
                        bpp = 128;
                        block_bytes = 0;
                    }
                    _ => return Vec::new(),
                },
            }
        } else {
            if !matches!(rgb_bits, 8 | 16 | 24 | 32) {
                return Vec::new();
            }
            bpp = rgb_bits;
            block_bytes = 0;
        }
        if (caps2 & 0x20_0000) != 0 {
            if (caps2 & 0xFE00) != 0 || (flags & 0x80_0000) == 0 || raw_depth == 0 || raw_depth > 2048
            {
                return Vec::new();
            }
            depth = raw_depth;
        } else if (caps2 & 0x200) != 0 {
            if width != height {
                return Vec::new();
            }
            faces = ((caps2 & 0xFC00) >> 10).count_ones() as u64;
            if faces == 0 {
                return Vec::new();
            }
        } else if (caps2 & 0xFC00) != 0 {
            return Vec::new();
        }
    }

    let max_dim = width.max(height).max(depth);
    let max_mips = 64 - max_dim.leading_zeros() as u64;
    if mips > max_mips {
        return Vec::new();
    }

    let mut surface_bytes = 0u64;
    let (mut w, mut h, mut dep) = (width, height, depth);
    for _ in 0..mips {
        let level_bytes = if block_bytes > 0 {
            let bw = w.div_ceil(4).max(1);
            let bh = h.div_ceil(4).max(1);
            bw.checked_mul(bh)
                .and_then(|v| v.checked_mul(block_bytes))
                .and_then(|v| v.checked_mul(dep))
        } else {
            w.checked_mul(bpp)
                .and_then(|v| v.checked_add(7))
                .map(|v| v / 8)
                .and_then(|row| row.checked_mul(h))
                .and_then(|v| v.checked_mul(dep))
        };
        let Some(lb) = level_bytes else {
            return Vec::new();
        };
        let Some(next) = surface_bytes.checked_add(lb) else {
            return Vec::new();
        };
        surface_bytes = next;
        w = (w >> 1).max(1);
        h = (h >> 1).max(1);
        dep = (dep >> 1).max(1);
    }

    let Some(total) = surface_bytes
        .checked_mul(faces)
        .and_then(|v| v.checked_mul(array_size))
        .and_then(|v| v.checked_add(header_bytes))
    else {
        return Vec::new();
    };
    if total <= d.max_size {
        vec![CarveHit::at(d.hit, total)]
    } else {
        Vec::new()
    }
}

/// 3DS (`sub_44A720`): `0x4D4D` main chunk + total length at `+2`, `0x3D3D` EDIT3DS
/// chunk at `+16`.
fn model_3ds(d: &Detect) -> Vec<CarveHit> {
    let head = d.head(18);
    if head.len() < 18 || u16_at(head, 0) != 0x4D4D || u16_at(head, 16) != 0x3D3D {
        return Vec::new();
    }
    let len = u64::from(u32_at(head, 2));
    if len >= 24 && len <= d.max_size {
        vec![CarveHit::at(d.hit, len)]
    } else {
        Vec::new()
    }
}

fn form(d: &Detect) -> Vec<CarveHit> {
    iff(d, false)
}

fn for4(d: &Detect) -> Vec<CarveHit> {
    iff(d, true)
}

/// IFF containers (`FORM` / `FOR4`, `sub_44B567` + `sub_44AA32`): big-endian size at +4
/// plus 8-byte header, requiring a valid ASCII 4CC form type at +8..+12.
fn iff(d: &Detect, aligned: bool) -> Vec<CarveHit> {
    let head = d.head(12);
    if head.len() < 12 || !is_ascii_fourcc(&head[8..12]) {
        return Vec::new();
    }
    let mut size = u64::from(u32_be(head, 4));
    if aligned {
        size = (size + 3) & !3;
    }
    let Some(file) = size.checked_add(8) else {
        return Vec::new();
    };
    if size < 4 || file > d.max_size {
        return Vec::new();
    }
    vec![CarveHit::at(d.hit, file)]
}

/// EPS / PostScript (`sub_44A039`, slot 18): `%!PS-Adobe-` bounded by `%%EOF`.
fn eps(d: &Detect) -> Vec<CarveHit> {
    let head = d.head(16);
    if head.len() < 14 || !head[11].is_ascii_digit() {
        return Vec::new();
    }
    let Some(at) = d.find(b"%%EOF", d.hit + 11) else {
        return Vec::new();
    };
    let mut end = at + 5;
    if d.byte_at(end) == b'\r' {
        end += 1;
    }
    if d.byte_at(end) == b'\n' {
        end += 1;
    }
    vec![CarveHit::at(d.hit, end - d.hit)]
}

/* ---------- Font validators ---------- */

/// Known sfnt table tags (`FUN_0044a8d8` + standard OpenType tags), sorted for binary search.
static SFNT_TAGS: &[&[u8; 4]] = &[
    b"BASE", b"CBDT", b"CBLC", b"CFF ", b"CFF2", b"DSIG", b"EBDT", b"EBLC", b"EBSC", b"Feat",
    b"GDEF", b"GPOS", b"GSUB", b"Glat", b"Gloc", b"HVAR", b"JSTF", b"LTSH", b"MATH", b"MERG",
    b"MVAR", b"OS/2", b"PCLT", b"STAT", b"Silf", b"Sill", b"VDMX", b"VORG", b"avar", b"bdat",
    b"bhed", b"bloc", b"bsln", b"cmap", b"cvar", b"cvt ", b"fdsc", b"feat", b"fpgm", b"gasp",
    b"glyf", b"gvar", b"hdmx", b"head", b"hhea", b"hmtx", b"kern", b"loca", b"ltag", b"maxp",
    b"meta", b"name", b"pclt", b"post", b"prep", b"sbix", b"vhea", b"vmtx",
];

fn sfnt_end(d: &Detect, at: u64) -> Option<(u64, Vec<[u8; 4]>)> {
    let head = d.read_at(at, 12 + 256 * 16);
    if head.len() < 12 {
        return None;
    }
    let num_tables = usize::from(u16_be(head, 4));
    if num_tables == 0 || num_tables > 256 || head.len() < 12 + num_tables * 16 {
        return None;
    }
    let mut end = 12usize + num_tables * 16;
    let mut tags = Vec::with_capacity(num_tables);
    for i in 0..num_tables {
        let e = 12 + i * 16;
        let tag: [u8; 4] = head[e..e + 4].try_into().expect("4 bytes");
        let off = u32_be(head, e + 8) as usize;
        let len = u32_be(head, e + 12) as usize;
        let Some(table_end) = off.checked_add(len) else {
            return None;
        };
        end = end.max(table_end);
        tags.push(tag);
    }
    if end as u64 > d.max_size {
        return None;
    }
    Some((at + end as u64, tags))
}

/// TrueType / OpenType font (`sub_44A83C`): requires `>= 8` known sfnt table tags
/// (matching `extractor_code`, which tolerates extra proprietary tags alongside the core set).
fn ttf(d: &Detect) -> Vec<CarveHit> {
    let head = d.head(4);
    if head != b"\x00\x01\x00\x00" && head != b"OTTO" {
        return Vec::new();
    }
    let Some((end, tags)) = sfnt_end(d, d.hit) else {
        return Vec::new();
    };
    if !(8..=256).contains(&tags.len()) {
        return Vec::new();
    }
    let known = tags
        .iter()
        .filter(|t| SFNT_TAGS.binary_search(t).is_ok())
        .count();
    if known < 8 {
        return Vec::new();
    }
    let fmt = if head == b"OTTO" { "otf" } else { "ttf" };
    vec![CarveHit::typed(d.hit, end - d.hit, fmt, "font")]
}

/// TrueType collection (`sub_44A7C4`): up to 256 fonts + optional v2 `DSIG` trailer.
fn ttc(d: &Detect) -> Vec<CarveHit> {
    let head = d.head(12 + 256 * 4 + 12);
    if head.len() < 12 || head.get(0..4) != Some(b"ttcf") {
        return Vec::new();
    }
    let version = u32_be(head, 4) >> 16;
    if !matches!(version, 1 | 2) {
        return Vec::new();
    }
    let num_fonts = u32_be(head, 8) as usize;
    if num_fonts == 0 || num_fonts > 256 || head.len() < 12 + num_fonts * 4 {
        return Vec::new();
    }
    let mut end = 0u64;
    for i in 0..num_fonts {
        let at = u32_be(head, 12 + i * 4);
        if u64::from(at) < 12 || u64::from(at) > d.max_size {
            return Vec::new();
        }
        let Some((font_end, _)) = sfnt_end(d, d.hit + u64::from(at)) else {
            return Vec::new();
        };
        end = end.max(font_end);
    }
    if version == 2 {
        let dsig_at = d.hit + (12 + num_fonts * 4) as u64;
        if d.read_at(dsig_at, 4) == b"DSIG" {
            let dsig_len = u64::from(d.u32_be_at(dsig_at + 4));
            let dsig_offset = u64::from(d.u32_be_at(dsig_at + 8));
            if let Some(dsig_end) = dsig_offset.checked_add(dsig_len) {
                end = end.max(d.hit + dsig_end);
            }
        }
    }
    if end == 0 || end > d.hit + d.max_size {
        return Vec::new();
    }
    vec![CarveHit::at(d.hit, end - d.hit)]
}

/// NE Bitmap Font (`sub_44A672`, `.fon`): `MZ` + `lfanew` in `0x40..=0x600` + `NE` +
/// resource table containing `0x8007` (`RT_FONTDIR`), sized from resource extents.
fn fon(d: &Detect) -> Vec<CarveHit> {
    let head = d.head(64);
    if head.len() < 64 || &head[0..2] != b"MZ" {
        return Vec::new();
    }
    let lfanew = u64::from(u32_at(head, 60));
    if !(0x40..=0x600).contains(&lfanew) {
        return Vec::new();
    }
    let ne = d.read_at(d.hit + lfanew, 0x40);
    if ne.len() < 0x40 || &ne[0..2] != b"NE" {
        return Vec::new();
    }
    let rsrc_off = u64::from(u16_at(ne, 0x24));
    let rsrc_base = d.hit + lfanew + rsrc_off;
    let align_shift = u32::from(d.u16_le_at(rsrc_base));
    if align_shift > 16 {
        return Vec::new();
    }
    let mut pos = rsrc_base + 2;
    let mut saw_fontdir = false;
    let mut max_end = lfanew + rsrc_off + 2;
    let limit = d.hit + d.max_size;
    for _ in 0..64 {
        if pos + 2 > limit {
            return Vec::new();
        }
        let type_id = d.u16_le_at(pos);
        if type_id == 0 {
            break;
        }
        let count = usize::from(d.u16_le_at(pos + 2));
        if count > 512 {
            return Vec::new();
        }
        if type_id == 0x8007 {
            saw_fontdir = true;
        }
        pos += 8;
        for _ in 0..count {
            if pos + 12 > limit {
                return Vec::new();
            }
            let rn_off = u64::from(d.u16_le_at(pos)) << align_shift;
            let rn_len = u64::from(d.u16_le_at(pos + 2)) << align_shift;
            if let Some(e) = rn_off.checked_add(rn_len) {
                max_end = max_end.max(e);
            }
            pos += 12;
        }
    }
    if saw_fontdir && max_end <= d.max_size {
        vec![CarveHit::at(d.hit, max_end)]
    } else {
        Vec::new()
    }
}

/* ---------- Audio validators ---------- */

/// Parses one MPEG audio frame header (MPEG-1/2/2.5, Layer I/II/III) and returns its
/// byte length. Matches `sub_44AE00`.
fn mpeg_frame_len(hdr: &[u8]) -> Option<u64> {
    if hdr.len() < 4 || hdr[0] != 0xFF || (hdr[1] & 0xE0) != 0xE0 {
        return None;
    }
    let version = (hdr[1] >> 3) & 0x03; // 0=2.5, 1=reserved, 2=2, 3=1
    let layer = (hdr[1] >> 1) & 0x03; // 1=L3, 2=L2, 3=L1
    let bitrate_idx = usize::from((hdr[2] >> 4) & 0x0F);
    let sampling_idx = usize::from((hdr[2] >> 2) & 0x03);
    let padding = u64::from((hdr[2] >> 1) & 0x01);
    if version == 1 || layer == 0 || bitrate_idx == 0 || bitrate_idx == 15 || sampling_idx == 3 {
        return None;
    }
    const V1_L1: [u32; 15] = [
        0, 32, 64, 96, 128, 160, 192, 224, 256, 288, 320, 352, 384, 416, 448,
    ];
    const V1_L2: [u32; 15] = [
        0, 32, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384,
    ];
    const V1_L3: [u32; 15] = [
        0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320,
    ];
    const V2_L1: [u32; 15] = [
        0, 32, 48, 56, 64, 80, 96, 112, 128, 144, 160, 176, 192, 224, 256,
    ];
    const V2_L23: [u32; 15] = [
        0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160,
    ];
    const SAMPLINGS: [u64; 3] = [44_100, 48_000, 32_000];

    let rate = SAMPLINGS[sampling_idx]
        / match version {
            0 => 4,
            2 => 2,
            _ => 1,
        };
    let kbps = u64::from(match (version == 3, layer) {
        (true, 3) => V1_L1[bitrate_idx],
        (true, 2) => V1_L2[bitrate_idx],
        (true, 1) => V1_L3[bitrate_idx],
        (false, 3) => V2_L1[bitrate_idx],
        (false, _) => V2_L23[bitrate_idx],
        _ => return None,
    });
    let frame_len = match (version == 3, layer) {
        (_, 3) => (12 * kbps * 1000 / rate + padding) * 4,
        (false, 1) => 72 * kbps * 1000 / rate + padding,
        _ => 144 * kbps * 1000 / rate + padding,
    };
    (frame_len >= 24).then_some(frame_len)
}

/// MP3 with ID3v2 header (`ID3\x02`/`\x03`/`\x04`) + consecutive MPEG frames + optional
/// trailing 128-byte ID3v1 `TAG`.
fn mp3_id3(d: &Detect) -> Vec<CarveHit> {
    let head = d.head(10);
    if head.len() < 10 || &head[0..3] != b"ID3" || !matches!(head[3], 0x02 | 0x03 | 0x04) {
        return Vec::new();
    }
    if head[6..10].iter().any(|&b| b & 0x80 != 0) {
        return Vec::new();
    }
    let tag_size = (u64::from(head[6] & 0x7F) << 21)
        | (u64::from(head[7] & 0x7F) << 14)
        | (u64::from(head[8] & 0x7F) << 7)
        | u64::from(head[9] & 0x7F);
    let mut pos = d.hit + 10 + tag_size;
    let limit = d
        .hit
        .saturating_add(d.max_size)
        .min(d.data.len() as u64);
    let mut frames = 0u32;
    let mut end = 0u64;
    while pos + 4 <= limit {
        let Some(frame_len) = mpeg_frame_len(d.read_at(pos, 4)) else {
            break;
        };
        if pos + frame_len > limit {
            break;
        }
        frames += 1;
        end = pos + frame_len;
        pos = end;
    }
    if frames >= 4 && end > d.hit {
        if end + 128 <= limit && d.read_at(end, 3) == b"TAG" {
            end += 128;
        }
        vec![CarveHit::at(d.hit, end - d.hit)]
    } else {
        Vec::new()
    }
}

/// Raw MP3 (`sub_44AE00`): MPEG frame sync without an ID3v2 header, requiring `>= 64`
/// consecutive frames of matching version/layer/sampling rate, skipping hits that sit
/// right behind an ID3v2 tag (already handled by `mp3_id3`), and appending trailing ID3v1.
fn mp3_raw(d: &Detect) -> Vec<CarveHit> {
    let first = d.head(4);
    let Some(first_len) = mpeg_frame_len(first) else {
        return Vec::new();
    };
    let sig_mask_b1 = first[1] & 0xFE; // version + layer must stay consistent
    let sig_sr = first[2] & 0x0C; // sampling rate index must stay consistent
    // If we are inside an existing MPEG stream (previous frame points right to us), skip.
    // Check for preceding ID3v2 within 4 KiB to avoid duplicating `mp3_id3` hits.
    let lookback_start = d.hit.saturating_sub(0x1000);
    if d.find_bounded(b"ID3", lookback_start, d.hit).is_some() {
        return Vec::new();
    }
    let limit = d
        .hit
        .saturating_add(d.max_size)
        .min(d.data.len() as u64);
    let mut pos = d.hit + first_len;
    let mut frames = 1u32;
    let mut end = pos;
    while pos + 4 <= limit {
        let h = d.read_at(pos, 4);
        if (h[1] & 0xFE) != sig_mask_b1 || (h[2] & 0x0C) != sig_sr {
            break;
        }
        let Some(frame_len) = mpeg_frame_len(h) else {
            break;
        };
        if pos + frame_len > limit {
            break;
        }
        frames += 1;
        end = pos + frame_len;
        pos = end;
    }
    if frames >= 64 && end > d.hit {
        if end + 128 <= limit && d.read_at(end, 3) == b"TAG" {
            end += 128;
        }
        vec![CarveHit::at(d.hit, end - d.hit)]
    } else {
        Vec::new()
    }
}

fn midi(d: &Detect) -> Vec<CarveHit> {
    let head = d.head(14);
    if head.len() < 14 || &head[0..4] != b"MThd" || u32_be(head, 4) != 6 {
        return Vec::new();
    }
    let tracks = usize::from(u16_be(head, 10));
    if tracks == 0 || tracks > 512 {
        return Vec::new();
    }
    let mut pos = d.hit + 14;
    for _ in 0..tracks {
        let chunk = d.read_at(pos, 8);
        if chunk.len() < 8 || &chunk[0..4] != b"MTrk" {
            return Vec::new();
        }
        pos += 8 + u64::from(u32_be(chunk, 4));
        if pos > d.hit + d.max_size {
            return Vec::new();
        }
    }
    if pos - d.hit > 0x20 {
        vec![CarveHit::at(d.hit, pos - d.hit)]
    } else {
        Vec::new()
    }
}

fn ogg(d: &Detect) -> Vec<CarveHit> {
    let mut pos = d.hit;
    let mut pages = 0u32;
    let mut end = 0u64;
    let limit = d
        .hit
        .saturating_add(d.max_size)
        .min(d.data.len() as u64);
    while pos + 27 <= limit {
        let header = d.read_at(pos, 27 + 255);
        if header.len() < 27 || &header[0..4] != b"OggS" || header[4] != 0 || header[5] & 0xF8 != 0
        {
            break;
        }
        let segments = usize::from(header[26]);
        if header.len() < 27 + segments {
            break;
        }
        let body: u64 = header[27..27 + segments]
            .iter()
            .map(|s| u64::from(*s))
            .sum();
        pages += 1;
        end = pos + 27 + segments as u64 + body;
        pos = end;
        if header[5] & 0x04 != 0 {
            break;
        }
    }
    if pages >= 2 {
        vec![CarveHit::at(d.hit, end - d.hit)]
    } else {
        Vec::new()
    }
}

/// FastTracker 2 Extended Module (`.xm`, slot 19): walks pattern headers and instrument
/// sample bodies to determine the exact module length.
fn xm(d: &Detect) -> Vec<CarveHit> {
    let head = d.head(80);
    if head.len() < 80 || head[37] != 0x1A {
        return Vec::new();
    }
    let hdr_size = u64::from(u32_at(head, 60));
    let channels = u16_at(head, 68);
    let patterns = u16_at(head, 70);
    let instruments = u16_at(head, 72);
    if hdr_size < 20 || hdr_size > 1024 || channels == 0 || channels > 64 || patterns > 256 || instruments > 128 {
        return Vec::new();
    }
    let limit = d
        .hit
        .saturating_add(d.max_size)
        .min(d.data.len() as u64);
    let mut pos = d.hit + 60 + hdr_size;
    for _ in 0..patterns {
        if pos + 9 > limit {
            return Vec::new();
        }
        let phdr = u64::from(d.u32_le_at(pos));
        let pdata = u64::from(d.u16_le_at(pos + 7));
        if phdr < 9 || phdr > 64 {
            return Vec::new();
        }
        pos += phdr + pdata;
        if pos > limit {
            return Vec::new();
        }
    }
    for _ in 0..instruments {
        if pos + 29 > limit {
            return Vec::new();
        }
        let ihdr = u64::from(d.u32_le_at(pos));
        let num_samples = u16::from(d.u16_le_at(pos + 27));
        if ihdr < 29 || ihdr > 1024 || num_samples > 64 {
            return Vec::new();
        }
        let shdr_size = if num_samples > 0 && ihdr >= 33 {
            u64::from(d.u32_le_at(pos + 29))
        } else {
            40
        };
        if num_samples > 0 && !(40..=256).contains(&shdr_size) {
            return Vec::new();
        }
        pos += ihdr;
        let mut sample_data = 0u64;
        for _ in 0..num_samples {
            if pos + shdr_size > limit {
                return Vec::new();
            }
            sample_data += u64::from(d.u32_le_at(pos));
            pos += shdr_size;
        }
        pos += sample_data;
        if pos > limit {
            return Vec::new();
        }
    }
    vec![CarveHit::at(d.hit, pos - d.hit)]
}

/// ScreamTracker 3 Module (`.s3m`, slot 23): magic `"SCRM"` sits at offset +44; rewinds
/// 44 bytes and computes total length from instrument and pattern parapointer extents.
fn s3m(d: &Detect) -> Vec<CarveHit> {
    if d.hit < 44 {
        return Vec::new();
    }
    let start = d.hit - 44;
    let head = d.read_at(start, 96);
    if head.len() < 96 || head[28] != 0x1A || head[29] != 16 {
        return Vec::new();
    }
    let ord_num = usize::from(u16_at(head, 32));
    let ins_num = usize::from(u16_at(head, 34));
    let pat_num = usize::from(u16_at(head, 36));
    if ord_num == 0 || ord_num > 256 || ins_num > 128 || pat_num > 256 {
        return Vec::new();
    }
    let mut end = 96u64 + ord_num as u64 + (ins_num as u64 + pat_num as u64) * 2;
    let ins_table = start + 96 + ord_num as u64;
    for i in 0..ins_num {
        let para = u64::from(d.u16_le_at(ins_table + (i * 2) as u64)) * 16;
        if para >= 96 && para + 80 <= d.max_size {
            end = end.max(para + 80);
            let ins = d.read_at(start + para, 80);
            if ins.len() == 80 && ins[0] == 1 {
                let memseg = ((u64::from(ins[13]) << 16)
                    | u64::from(u16_at(ins, 14)))
                    * 16;
                let smp_len = u64::from(u32_at(ins, 16));
                let flags = ins[31];
                let mult = if flags & 4 != 0 { 2 } else { 1 } * if flags & 2 != 0 { 2 } else { 1 };
                if let Some(se) = memseg.checked_add(smp_len * mult) {
                    if se <= d.max_size {
                        end = end.max(se);
                    }
                }
            }
        }
    }
    let pat_table = ins_table + (ins_num * 2) as u64;
    for i in 0..pat_num {
        let para = u64::from(d.u16_le_at(pat_table + (i * 2) as u64)) * 16;
        if para >= 96 && para + 2 <= d.max_size {
            let plen = u64::from(d.u16_le_at(start + para));
            if let Some(pe) = para.checked_add(2 + plen) {
                if pe <= d.max_size {
                    end = end.max(pe);
                }
            }
        }
    }
    if end > 96 && end <= d.max_size {
        vec![CarveHit::at(start, end)]
    } else {
        Vec::new()
    }
}

/// Protracker module (`.mod`, slot 20): magic `"M.K."` sits 1080 bytes into the file.
fn protracker(d: &Detect) -> Vec<CarveHit> {
    if d.hit < 1080 {
        return Vec::new();
    }
    let start = d.hit - 1080;
    let song_length = usize::from(d.byte_at(start + 950));
    if !(1..=128).contains(&song_length) {
        return Vec::new();
    }
    let mut num_patterns = 0usize;
    for i in 0..song_length {
        num_patterns = num_patterns.max(usize::from(d.byte_at(start + 952 + i as u64)) + 1);
    }
    if num_patterns == 0 {
        return Vec::new();
    }
    let mut sample_bytes = 0u64;
    for i in 0..31 {
        let word = d.read_at(start + 42 + i * 30, 2);
        if word.len() < 2 {
            return Vec::new();
        }
        let len = u64::from(u16::from_be_bytes([word[0], word[1]])) * 2;
        if len > d.max_size {
            return Vec::new();
        }
        sample_bytes += len;
    }
    let end = start + 1084 + num_patterns as u64 * 1024 + sample_bytes;
    if end > d.hit && end - d.hit <= d.max_size {
        vec![CarveHit::at(d.hit, end - d.hit)]
    } else {
        Vec::new()
    }
}

/* ---------- Video / Entertainment validators ---------- */

/// SWF (`sub_44987B`): supports `FWS` (v2–32), `CWS` (v8–32, zlib), and `ZWS` (v13–32, LZMA).
fn swf(d: &Detect) -> Vec<CarveHit> {
    let head = d.head(16);
    if head.len() < 12 {
        return Vec::new();
    }
    let ver = head[3];
    let declared = u64::from(u32_at(head, 4));
    match head[0] {
        b'F' => {
            if !(2..=32).contains(&ver) || declared < 9 || declared > d.max_size {
                return Vec::new();
            }
            vec![CarveHit::at(d.hit, declared)]
        }
        b'C' => {
            if !(8..=32).contains(&ver) || declared < 16 || declared > d.max_size {
                return Vec::new();
            }
            // Validate zlib 2-byte header right after the 8-byte SWF header.
            let cmf = head[8];
            let flg = head[9];
            if (cmf & 0x0F) != 8 || (u16::from(cmf) * 256 + u16::from(flg)) % 31 != 0 {
                return Vec::new();
            }
            let avail = (d.data.len() as u64).saturating_sub(d.hit);
            vec![CarveHit::at(d.hit, declared.min(avail))]
        }
        b'Z' => {
            if !(13..=32).contains(&ver) || declared < 16 || declared > d.max_size {
                return Vec::new();
            }
            let comp_len = u64::from(u32_at(head, 8));
            let total = 17 + comp_len; // 8B SWF hdr + 4B comp_len + 5B LZMA props + data
            if comp_len == 0 || total > d.max_size {
                return Vec::new();
            }
            vec![CarveHit::at(d.hit, total)]
        }
        _ => Vec::new(),
    }
}

/// ASF / WMV / WMA: header object GUID + 64-bit size.
fn asf(d: &Detect) -> Vec<CarveHit> {
    let head = d.head(32);
    if head.len() < 32
        || &head[0..16] != b"\x30\x26\xB2\x75\x8E\x66\xCF\x11\xA6\xD9\x00\xAA\x00\x62\xCE\x6C"
    {
        return Vec::new();
    }
    let size = u64::from_le_bytes(head[16..24].try_into().expect("slice"));
    if size >= 30 && size <= d.max_size {
        vec![CarveHit::at(d.hit, size)]
    } else {
        Vec::new()
    }
}

/// Parses one ISO BMFF box header at `pos` within `limit`. Returns `(total_size, header_len, type_4cc)`.
fn bmff_box(d: &Detect, pos: u64, limit: u64) -> Option<(u64, u64, [u8; 4])> {
    if pos + 8 > limit {
        return None;
    }
    let hdr = d.read_at(pos, 8);
    let size32 = u64::from(u32_be(hdr, 0));
    let fourcc: [u8; 4] = hdr[4..8].try_into().ok()?;
    let (size, mut hlen) = if size32 == 1 {
        if pos + 16 > limit {
            return None;
        }
        (d.u64_be_at(pos + 8), 16u64)
    } else if size32 == 0 {
        return None;
    } else {
        (size32, 8u64)
    };
    if &fourcc == b"uuid" {
        hlen += 16;
    }
    if size < hlen || pos.checked_add(size).is_none_or(|e| e > limit) {
        return None;
    }
    Some((size, hlen, fourcc))
}

/// Validates ISO BMFF container children (`sub_44CA79`): checks `moov` has `mvhd`+`trak`,
/// `trak` has `tkhd`+`mdia`, `mdia` has `mdhd`+`hdlr`+`minf`, `minf` has `stbl`.
fn bmff_validate_container(d: &Detect, pos: u64, end: u64, kind: &[u8; 4], depth: u8) -> bool {
    if depth > 16 {
        return false;
    }
    let mut cur = pos;
    let mut flags = 0u8;
    while cur < end {
        let Some((sz, hlen, child)) = bmff_box(d, cur, end) else {
            return false;
        };
        let body = cur + hlen;
        let body_len = sz - hlen;
        let bit = match kind {
            b"moov" => match &child {
                b"mvhd" => 1,
                b"trak" => 2,
                b"cmov" => return false,
                _ => 0,
            },
            b"trak" => match &child {
                b"tkhd" => 1,
                b"mdia" => 2,
                _ => 0,
            },
            b"mdia" => match &child {
                b"mdhd" => 1,
                b"hdlr" if body_len >= 24 => 2,
                b"minf" => 4,
                _ => 0,
            },
            b"minf" => match &child {
                b"stbl" => 1,
                _ => 0,
            },
            b"moof" => match &child {
                b"mfhd" if body_len >= 8 => 1,
                b"traf" => 2,
                _ => 0,
            },
            b"traf" => match &child {
                b"tfhd" if body_len >= 8 => 1,
                b"trun" if body_len >= 8 => 2,
                _ => 0,
            },
            _ => 0,
        };
        flags |= bit;
        if matches!(&child, b"moov" | b"trak" | b"mdia" | b"minf" | b"moof" | b"traf")
            && !bmff_validate_container(d, body, cur + sz, &child, depth + 1)
        {
            return false;
        }
        cur += sz;
    }
    match kind {
        b"moov" | b"trak" | b"moof" | b"traf" => (flags & 3) == 3,
        b"mdia" => (flags & 7) == 7,
        b"minf" => (flags & 1) == 1,
        _ => true,
    }
}

/// ISO BMFF (`sub_44D015` + `sub_44C42F` + `sub_44CA79`): MP4, MOV, 3GP, M4A starting at
/// `ftyp` (size word 4 bytes before `"ftyp"`).
fn iso_bmff(d: &Detect) -> Vec<CarveHit> {
    if d.hit < 4 {
        return Vec::new();
    }
    let start = d.hit - 4;
    let limit = start
        .saturating_add(d.max_size)
        .min(d.data.len() as u64);
    let Some((ftyp_sz, ftyp_hlen, ftyp_cc)) = bmff_box(d, start, limit) else {
        return Vec::new();
    };
    if &ftyp_cc != b"ftyp" || ftyp_sz < 16 || ftyp_sz > 512 {
        return Vec::new();
    }
    let brand = d.read_at(start + ftyp_hlen, 4);
    if !is_ascii_fourcc(brand) {
        return Vec::new();
    }
    let format = match brand {
        b"qt  " => "mov",
        b"M4A " | b"M4B " => "m4a",
        b if b.starts_with(b"3gp") || b.starts_with(b"3g2") => "3gp",
        _ => "mp4",
    };

    let mut pos = start + ftyp_sz;
    let mut saw_moov = false;
    let mut saw_mdat = false;
    for _ in 0..1024 {
        let Some((sz, hlen, cc)) = bmff_box(d, pos, limit) else {
            break;
        };
        let is_top = matches!(
            &cc,
            b"moov"
                | b"mdat"
                | b"free"
                | b"skip"
                | b"wide"
                | b"pnot"
                | b"uuid"
                | b"meta"
                | b"moof"
                | b"mfra"
                | b"styp"
                | b"sidx"
                | b"pdin"
                | b"ftyp"
        );
        if !is_top || &cc == b"ftyp" {
            break;
        }
        if &cc == b"moov" {
            if !bmff_validate_container(d, pos + hlen, pos + sz, b"moov", 0) {
                return Vec::new();
            }
            saw_moov = true;
        } else if &cc == b"mdat" {
            saw_mdat = true;
        }
        pos += sz;
    }
    if (saw_moov || saw_mdat) && pos > start + ftyp_sz {
        vec![CarveHit::typed(start, pos - start, format, "media")]
    } else {
        Vec::new()
    }
}

/// Standalone QuickTime `moov` atom (when not preceded by an `ftyp` container).
fn mov_atom(d: &Detect) -> Vec<CarveHit> {
    if d.hit < 4 {
        return Vec::new();
    }
    let size = u64::from(d.u32_be_at(d.hit - 4));
    if size >= 8 && size - 4 <= d.max_size {
        vec![CarveHit::at(d.hit, size - 4)]
    } else {
        Vec::new()
    }
}

/// Reads an EBML VINT ID (keeping leading marker bit) at `pos`. Returns `(id, bytes_read)`.
fn ebml_read_id(d: &Detect, pos: u64, limit: u64) -> Option<(u32, u64)> {
    if pos >= limit {
        return None;
    }
    let first = d.byte_at(pos);
    if first == 0 {
        return None;
    }
    let len = u64::from(first.leading_zeros() + 1);
    if len > 4 || pos + len > limit {
        return None;
    }
    let mut val = 0u32;
    for i in 0..len {
        val = (val << 8) | u32::from(d.byte_at(pos + i));
    }
    Some((val, len))
}

/// Reads an EBML VINT data size (stripping leading marker bit) at `pos`.
/// Returns `(size, bytes_read, is_unknown)`.
fn ebml_read_size(d: &Detect, pos: u64, limit: u64) -> Option<(u64, u64, bool)> {
    if pos >= limit {
        return None;
    }
    let first = d.byte_at(pos);
    if first == 0 {
        return None;
    }
    let len = u64::from(first.leading_zeros() + 1);
    if len > 8 || pos + len > limit {
        return None;
    }
    let mask = (1u8 << (8 - len)) - 1;
    let mut val = u64::from(first & mask);
    let mut all_ones = (first & mask) == mask;
    for i in 1..len {
        let b = d.byte_at(pos + i);
        val = (val << 8) | u64::from(b);
        if b != 0xFF {
            all_ones = false;
        }
    }
    Some((val, len, all_ones))
}

/// MKV / WebM (`sub_449B1B` + `sub_44E96B` + `sub_44E089` + `sub_44E4BA`):
/// parses EBML header (`0x1A45DFA3`), validates `DocType` (`0x4282`) is `"matroska"` or
/// `"webm"`, then parses the following `Segment` (`0x18538067`).
fn ebml_mkv(d: &Detect) -> Vec<CarveHit> {
    let limit = d
        .hit
        .saturating_add(d.max_size)
        .min(d.data.len() as u64);
    let Some((id, id_len)) = ebml_read_id(d, d.hit, limit) else {
        return Vec::new();
    };
    if id != 0x1A45_DFA3 {
        return Vec::new();
    }
    let Some((hdr_size, sz_len, unknown)) = ebml_read_size(d, d.hit + id_len, limit) else {
        return Vec::new();
    };
    if unknown || hdr_size == 0 || hdr_size > 0x1000 {
        return Vec::new();
    }
    let hdr_body = d.hit + id_len + sz_len;
    let hdr_end = hdr_body + hdr_size;
    if hdr_end > limit {
        return Vec::new();
    }
    let mut pos = hdr_body;
    let mut format: Option<&'static str> = None;
    while pos < hdr_end {
        let Some((cid, clen)) = ebml_read_id(d, pos, hdr_end) else {
            return Vec::new();
        };
        let Some((csz, csz_len, cunk)) = ebml_read_size(d, pos + clen, hdr_end) else {
            return Vec::new();
        };
        if cunk || pos + clen + csz_len + csz > hdr_end {
            return Vec::new();
        }
        let cbody = pos + clen + csz_len;
        if cid == 0x4282 && (4..=64).contains(&csz) {
            let dt = d.read_at(cbody, csz as usize);
            let trimmed = dt.split(|&b| b == 0).next().unwrap_or(dt);
            if trimmed == b"matroska" {
                format = Some("mkv");
            } else if trimmed == b"webm" {
                format = Some("webm");
            } else {
                return Vec::new();
            }
        }
        pos = cbody + csz;
    }
    let Some(fmt) = format else {
        return Vec::new();
    };
    // Segment element (`0x18538067`) immediately follows the EBML header.
    let Some((seg_id, seg_id_len)) = ebml_read_id(d, hdr_end, limit) else {
        return Vec::new();
    };
    if seg_id != 0x1853_8067 {
        return Vec::new();
    }
    let Some((seg_size, seg_sz_len, seg_unk)) = ebml_read_size(d, hdr_end + seg_id_len, limit)
    else {
        return Vec::new();
    };
    if seg_unk || seg_size == 0 {
        return Vec::new();
    }
    let seg_end = hdr_end + seg_id_len + seg_sz_len + seg_size;
    if seg_end > limit {
        return Vec::new();
    }
    vec![CarveHit::typed(d.hit, seg_end - d.hit, fmt, "media")]
}

/// MPEG-PS (`.mpg` / `.vob`, `sub_449763`): pack start code `0x000001BA` stepping by
/// 2048-byte or 2324-byte (`+276`) sectors until non-pack or `0x000001B9` end code.
fn mpg(d: &Detect) -> Vec<CarveHit> {
    let head = d.head(5);
    if head.len() < 5 {
        return Vec::new();
    }
    // MPEG-1 (`0010xxxx`) or MPEG-2 (`01xxxxxx`) pack header SCR marker bits.
    let b4 = head[4];
    if (b4 & 0xC0) != 0x40 && (b4 & 0xF0) != 0x20 {
        return Vec::new();
    }
    let limit = d
        .hit
        .saturating_add(d.max_size)
        .min(d.data.len() as u64);
    let mut pos = d.hit + 2048;
    let mut packs = 1u32;
    let mut end = d.hit;
    while pos + 4 <= limit {
        let code = d.read_at(pos, 4);
        if code == b"\x00\x00\x01\xBA" {
            packs += 1;
            end = pos + 2048;
            pos += 2048;
        } else if code == b"\x00\x00\x01\xB9" {
            end = pos + 4;
            break;
        } else if pos + 276 + 4 <= limit {
            let code2 = d.read_at(pos + 276, 4);
            if code2 == b"\x00\x00\x01\xBA" {
                packs += 1;
                pos += 276 + 2048;
                end = pos;
            } else if code2 == b"\x00\x00\x01\xB9" {
                end = pos + 276 + 4;
                break;
            } else {
                break;
            }
        } else {
            break;
        }
    }
    if packs >= 2 && end > d.hit && end <= limit {
        vec![CarveHit::at(d.hit, end - d.hit)]
    } else {
        Vec::new()
    }
}

/// FLIC (`.flc`, `sub_449B77`): magic `0xAF12` (`\x12\xAF`) sits at offset +4 in the
/// 128-byte header; rewinds 4 bytes to the true start and walks `0xF1FA` frame chunks.
fn flc(d: &Detect) -> Vec<CarveHit> {
    if d.hit < 4 {
        return Vec::new();
    }
    let start = d.hit - 4;
    let head = d.read_at(start, 128);
    if head.len() < 128 {
        return Vec::new();
    }
    let frames = u16_at(head, 6);
    if frames == 0 {
        return Vec::new();
    }
    let limit = start
        .saturating_add(d.max_size)
        .min(d.data.len() as u64);
    let mut pos = start + 128;
    let mut walked = 0u16;
    let mut end = 0u64;
    while walked < frames && pos + 6 <= limit {
        let size = u64::from(d.u32_le_at(pos));
        let kind = d.u16_le_at(pos + 4);
        if size < 6 || kind != 0xF1FA || pos + size > limit {
            break;
        }
        end = pos + size;
        pos = end;
        walked += 1;
    }
    if walked >= 1 && end > start {
        vec![CarveHit::at(start, end - start)]
    } else {
        Vec::new()
    }
}

/// Bink video (`sub_449635`): `BIK` + version (`'b'`, `'d'`, `'f'`, `'g'`, `'h'`, `'i'`, `'j'`, `'k'`, `'l'`),
/// `file_size` at `+4` is total size minus 8, so total = `u32_at(4) + 8`.
fn bik(d: &Detect) -> Vec<CarveHit> {
    let head = d.head(28);
    if head.len() < 28 || !matches!(head[3], b'b' | b'd' | b'f' | b'g' | b'h'..=b'l') {
        return Vec::new();
    }
    let w = u32_at(head, 20);
    let h = u32_at(head, 24);
    if !(5..=0x10_0000).contains(&w) || !(5..=0x10_0000).contains(&h) {
        return Vec::new();
    }
    let size = u64::from(u32_at(head, 4)).saturating_add(8);
    if size >= 44 && size <= d.max_size {
        vec![CarveHit::at(d.hit, size)]
    } else {
        Vec::new()
    }
}

/// Smacker video (`.smk`, `sub_4496AE`): `SMK` + `'2'..='6'`, sums frame sizes + trees + header.
fn smk(d: &Detect) -> Vec<CarveHit> {
    let head = d.head(104);
    if head.len() < 104 || !(b'2'..=b'6').contains(&head[3]) {
        return Vec::new();
    }
    let w = u32_at(head, 4);
    let h = u32_at(head, 8);
    let frames = u64::from(u32_at(head, 12));
    let trees_size = u64::from(u32_at(head, 52));
    if !(5..=0x10_0000).contains(&w)
        || !(5..=0x10_0000).contains(&h)
        || frames == 0
        || frames > 100_000
    {
        return Vec::new();
    }
    let table_end = d.hit + 104 + frames * 4;
    if table_end > d.data.len() as u64 {
        return Vec::new();
    }
    let mut frame_bytes = 0u64;
    for i in 0..frames {
        let fsz = u64::from(d.u32_le_at(d.hit + 104 + i * 4) & !1);
        let Some(next) = frame_bytes.checked_add(fsz) else {
            return Vec::new();
        };
        frame_bytes = next;
    }
    let Some(total) = 104u64
        .checked_add(frames * 5)
        .and_then(|v| v.checked_add(trees_size))
        .and_then(|v| v.checked_add(frame_bytes))
    else {
        return Vec::new();
    };
    if total <= d.max_size {
        vec![CarveHit::at(d.hit, total)]
    } else {
        Vec::new()
    }
}

/* ---------- Archive / Document / DB validators ---------- */

/// ZIP & OOXML (`DOCX`, `XLSX`, `PPTX` — slots 41, 42, 46): validates local header + EOCD
/// + central directory, then classifies OOXML documents by central-directory entry names.
fn zip_or_ooxml(d: &Detect) -> Vec<CarveHit> {
    let head = d.head(32);
    if head.len() < 30 {
        return Vec::new();
    }
    let name_len = usize::from(u16_at(head, 26));
    let extra_len = usize::from(u16_at(head, 28));
    if !(1..=1024).contains(&name_len) || extra_len > 4096 {
        return Vec::new();
    }
    let Some(eocd) = d.find(b"PK\x05\x06", d.hit + 4) else {
        return Vec::new();
    };
    let count = d.u16_le_at(eocd + 8);
    let cd_size = u64::from(d.u32_le_at(eocd + 12));
    let cd_offset = u64::from(d.u32_le_at(eocd + 16));
    if count == 0 || cd_size < 46 || d.read_at(d.hit + cd_offset, 4) != b"PK\x01\x02" {
        return Vec::new();
    }
    let comment = u64::from(d.u16_le_at(eocd + 20));
    let total = eocd + 22 + comment - d.hit;

    // Classify OOXML subtypes by scanning the central directory bytes.
    let cd_slice = d.read_at(d.hit + cd_offset, (cd_size as usize).min(256 * 1024));
    let (format, tag) = if find_in(cd_slice, b"word/document.xml").is_some() {
        ("docx", "doc")
    } else if find_in(cd_slice, b"xl/workbook.xml").is_some() {
        ("xlsx", "doc")
    } else if find_in(cd_slice, b"ppt/presentation.xml").is_some() {
        ("pptx", "doc")
    } else {
        ("zip", "archive")
    };
    vec![CarveHit::typed(d.hit, total, format, tag)]
}

/// OLE2 Compound File Binary Format (`sub_449D4D`, slots 39/40/45/47): `DOC`, `XLS`,
/// `PPT`, `VSD`. Computes size from sector allocation and classifies by UTF-16LE directory
/// stream names.
fn ole2(d: &Detect) -> Vec<CarveHit> {
    let head = d.head(512);
    if head.len() < 512 || u16_at(head, 28) != 0xFFFE {
        return Vec::new();
    }
    let sector_shift = u16_at(head, 30);
    if !matches!(sector_shift, 9 | 12) {
        return Vec::new();
    }
    let sector_size = 1u64 << sector_shift;
    let fat_sectors = u64::from(u32_at(head, 44));
    let first_dir_sec = u64::from(u32_at(head, 48));
    if fat_sectors == 0 || fat_sectors > 1024 || first_dir_sec > 0x0010_0000 {
        return Vec::new();
    }
    let limit = d
        .hit
        .saturating_add(d.max_size)
        .min(d.data.len() as u64);

    // Find max allocated sector across the FAT sectors referenced in the DIFAT array (header +76..+512).
    let mut max_sector = first_dir_sec;
    let difat_count = fat_sectors.min(109) as usize;
    let mut fat_index = 0u64;
    for i in 0..difat_count {
        let fsec = u32_at(head, 76 + i * 4);
        if fsec >= 0xFFFF_FFFC {
            continue;
        }
        max_sector = max_sector.max(u64::from(fsec));
        let foff = d.hit + (u64::from(fsec) + 1) * sector_size;
        if foff + sector_size > limit {
            break;
        }
        let entries = sector_size / 4;
        for e in 0..entries {
            let val = d.u32_le_at(foff + e * 4);
            if val != 0xFFFF_FFFF {
                max_sector = max_sector.max(fat_index + e);
            }
        }
        fat_index += entries;
    }
    let total = (max_sector + 2) * sector_size;
    if total < 1024 || total > d.max_size {
        return Vec::new();
    }

    // Inspect the first directory sector (UTF-16LE entry names) to classify DOC/XLS/PPT/VSD.
    let dir_off = d.hit + (first_dir_sec + 1) * sector_size;
    let dir_bytes = d.read_at(dir_off, sector_size as usize);
    let mut format = "ole";
    for entry in dir_bytes.chunks_exact(128) {
        let name_len = usize::from(u16_at(entry, 64)).min(64);
        if name_len < 4 {
            continue;
        }
        let name: String = entry[..name_len]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .take_while(|&c| c != 0)
            .filter_map(|c| char::from_u32(u32::from(c)))
            .collect();
        match name.as_str() {
            "WordDocument" => {
                format = "doc";
                break;
            }
            "Workbook" | "Book" => {
                format = "xls";
                break;
            }
            "PowerPoint Document" => {
                format = "ppt";
                break;
            }
            "VisioDocument" => {
                format = "vsd";
                break;
            }
            _ => {}
        }
    }
    vec![CarveHit::typed(d.hit, total, format, "doc")]
}

/// AutoCAD DWG (`sub_44A093`, slot 48): `AC10xx` with zeroed reserved bytes at `+6..+11`.
fn dwg(d: &Detect) -> Vec<CarveHit> {
    let head = d.head(180);
    if head.len() < 180
        || !head[4].is_ascii_digit()
        || !head[5].is_ascii_digit()
        || u32_at(head, 6) != 0
        || head[10] != 0
    {
        return Vec::new();
    }
    let ver = &head[4..6];
    let size = if ver == b"18" || ver == b"24" {
        let raw = u32_at(head, 172) ^ 0x1F25_3809;
        if raw <= 236 {
            return Vec::new();
        }
        u64::from(raw - 236)
    } else if ver == b"14" || ver == b"15" || ver == b"21" || ver == b"27" || ver == b"32" {
        // Fallback: section locator / preview pointer sanity check
        let preview_off = u64::from(u32_at(head, 13));
        if preview_off < 180 || preview_off > d.max_size {
            return Vec::new();
        }
        preview_off
    } else {
        return Vec::new();
    };
    if size >= 180 && size <= d.max_size {
        vec![CarveHit::at(d.hit, size)]
    } else {
        Vec::new()
    }
}

/// RAR 4 archives walk block by block: main header (0x73), >= 1 file block, END (0x7B).
fn rar(d: &Detect) -> Vec<CarveHit> {
    let head = d.head(13);
    if head.len() < 13 || head[9] != 0x73 {
        return Vec::new();
    }
    let mut pos = d.hit + 7;
    let mut end = 0u64;
    let mut saw_file = false;
    while pos + 7 <= d.hit + d.max_size {
        let header = d.read_at(pos, 11);
        if header.len() < 11 {
            break;
        }
        let block_type = header[2];
        let flags = u16::from_le_bytes([header[3], header[4]]);
        let size = u64::from(u16::from_le_bytes([header[5], header[6]]));
        let mut total = size;
        if flags & 0x8000 != 0 {
            total += u64::from(u32::from_le_bytes([
                header[7], header[8], header[9], header[10],
            ]));
        }
        if size < 7 || total > d.max_size {
            break;
        }
        end = pos + total;
        pos = end;
        if matches!(block_type, 0x71 | 0x72 | 0x74 | 0x75) {
            saw_file = true;
        }
        if block_type == 0x7B {
            break;
        }
    }
    if saw_file && end > d.hit + 7 {
        vec![CarveHit::at(d.hit, end - d.hit)]
    } else {
        Vec::new()
    }
}

fn cab(d: &Detect) -> Vec<CarveHit> {
    let head = d.head(32);
    if head.len() < 32 || u32_at(head, 4) != 0 || head[24] != 3 || head[25] != 1 {
        return Vec::new();
    }
    let size = u64::from(u32_at(head, 8));
    if size >= 32 && size <= d.max_size {
        vec![CarveHit::at(d.hit, size)]
    } else {
        Vec::new()
    }
}

fn mpq(d: &Detect) -> Vec<CarveHit> {
    let head = d.head(16);
    if head.len() < 16 {
        return Vec::new();
    }
    let header_size = u32_at(head, 8);
    let size = u64::from(u32_at(head, 12));
    let version = head[4];
    if matches!(header_size, 0x20 | 0x2C)
        && matches!(version, 0 | 1)
        && size >= 32
        && size <= d.max_size
    {
        vec![CarveHit::at(d.hit, size)]
    } else {
        Vec::new()
    }
}

fn pdf(d: &Detect) -> Vec<CarveHit> {
    let head = d.head(8);
    if head.len() < 8 || head[4] != b'-' || !head[5].is_ascii_digit() || !head[7].is_ascii_digit() {
        return Vec::new();
    }
    let Some(at) = d.find(b"%%EOF", d.hit + 5) else {
        return Vec::new();
    };
    let mut end = at + 5;
    if d.byte_at(end) == b'\r' {
        end += 1;
    }
    if d.byte_at(end) == b'\n' {
        end += 1;
    }
    vec![CarveHit::at(d.hit, end - d.hit)]
}

fn sqlite(d: &Detect) -> Vec<CarveHit> {
    let head = d.head(100);
    if head.len() < 32 {
        return Vec::new();
    }
    let mut page_size = u64::from(u16_be(head, 16));
    if page_size == 1 {
        page_size = 65_536;
    }
    if !(512..=65_536).contains(&page_size) || !page_size.is_power_of_two() {
        return Vec::new();
    }
    let pages = u64::from(u32_be(head, 28));
    if pages == 0 {
        return Vec::new();
    }
    let Some(size) = pages.checked_mul(page_size) else {
        return Vec::new();
    };
    if size <= d.max_size {
        vec![CarveHit::at(d.hit, size)]
    } else {
        Vec::new()
    }
}

/* ---------- Format specification table ---------- */

static SPECS: &[FormatSpec] = &[
    // Graphics
    FormatSpec {
        format: "png",
        extra_formats: &[],
        tag: "image",
        magic: b"\x89PNG\r\n\x1a\n",
        detect: png,
    },
    FormatSpec {
        format: "jpg",
        extra_formats: &[],
        tag: "image",
        magic: b"\xFF\xD8\xFF",
        detect: jpg,
    },
    FormatSpec {
        format: "gif",
        extra_formats: &[],
        tag: "image",
        magic: b"GIF87a",
        detect: gif,
    },
    FormatSpec {
        format: "gif",
        extra_formats: &[],
        tag: "image",
        magic: b"GIF89a",
        detect: gif,
    },
    FormatSpec {
        format: "bmp",
        extra_formats: &[],
        tag: "image",
        magic: b"BM",
        detect: bmp,
    },
    FormatSpec {
        format: "ico",
        extra_formats: &[],
        tag: "image",
        magic: b"\x00\x00\x01\x00",
        detect: |d| icon_dir(d, 1),
    },
    FormatSpec {
        format: "cur",
        extra_formats: &[],
        tag: "image",
        magic: b"\x00\x00\x02\x00",
        detect: |d| icon_dir(d, 2),
    },
    FormatSpec {
        format: "webp",
        extra_formats: &[],
        tag: "image",
        magic: b"RIFF",
        detect: webp,
    },
    FormatSpec {
        format: "tif",
        extra_formats: &[],
        tag: "image",
        magic: b"II\x2A\x00",
        detect: tiff,
    },
    FormatSpec {
        format: "tif",
        extra_formats: &[],
        tag: "image",
        magic: b"MM\x00\x2A",
        detect: tiff,
    },
    FormatSpec {
        format: "tga",
        extra_formats: &[],
        tag: "image",
        magic: b"\x00\x00\x02\x00",
        detect: tga,
    },
    FormatSpec {
        format: "pcx",
        extra_formats: &[],
        tag: "image",
        magic: b"\x0A\x05\x01\x08",
        detect: pcx,
    },
    FormatSpec {
        format: "dds",
        extra_formats: &[],
        tag: "image",
        magic: b"DDS \x7C",
        detect: dds,
    },
    FormatSpec {
        format: "emf",
        extra_formats: &[],
        tag: "image",
        magic: b"\x01\x00\x00\x00",
        detect: emf,
    },
    FormatSpec {
        format: "wmf",
        extra_formats: &[],
        tag: "image",
        magic: b"\x01\x00\x09\x00",
        detect: wmf,
    },
    FormatSpec {
        format: "wmf",
        extra_formats: &[],
        tag: "image",
        magic: b"\xD7\xCD\xC6\x9A",
        detect: wmf_placeable,
    },
    FormatSpec {
        format: "iff",
        extra_formats: &[],
        tag: "image",
        magic: b"FORM",
        detect: form,
    },
    FormatSpec {
        format: "iff",
        extra_formats: &[],
        tag: "image",
        magic: b"FOR4",
        detect: for4,
    },
    FormatSpec {
        format: "3ds",
        extra_formats: &[],
        tag: "image",
        magic: b"MM",
        detect: model_3ds,
    },
    FormatSpec {
        format: "eps",
        extra_formats: &[],
        tag: "image",
        magic: b"%!PS-Adobe-",
        detect: eps,
    },
    // Fonts
    FormatSpec {
        format: "ttf",
        extra_formats: &[],
        tag: "font",
        magic: b"\x00\x01\x00\x00",
        detect: ttf,
    },
    FormatSpec {
        format: "otf",
        extra_formats: &[],
        tag: "font",
        magic: b"OTTO",
        detect: ttf,
    },
    FormatSpec {
        format: "ttc",
        extra_formats: &[],
        tag: "font",
        magic: b"ttcf",
        detect: ttc,
    },
    FormatSpec {
        format: "fon",
        extra_formats: &[],
        tag: "font",
        magic: b"MZ",
        detect: fon,
    },
    // Audio / Music
    FormatSpec {
        format: "wav",
        extra_formats: &[],
        tag: "media",
        magic: b"RIFF",
        detect: wav,
    },
    FormatSpec {
        format: "mp3",
        extra_formats: &[],
        tag: "media",
        magic: b"ID3\x02",
        detect: mp3_id3,
    },
    FormatSpec {
        format: "mp3",
        extra_formats: &[],
        tag: "media",
        magic: b"ID3\x03",
        detect: mp3_id3,
    },
    FormatSpec {
        format: "mp3",
        extra_formats: &[],
        tag: "media",
        magic: b"ID3\x04",
        detect: mp3_id3,
    },
    FormatSpec {
        format: "mp3",
        extra_formats: &[],
        tag: "media",
        magic: b"\xFF\xFB",
        detect: mp3_raw,
    },
    FormatSpec {
        format: "mp3",
        extra_formats: &[],
        tag: "media",
        magic: b"\xFF\xF3",
        detect: mp3_raw,
    },
    FormatSpec {
        format: "mid",
        extra_formats: &[],
        tag: "media",
        magic: b"MThd",
        detect: midi,
    },
    FormatSpec {
        format: "ogg",
        extra_formats: &[],
        tag: "media",
        magic: b"OggS\x00",
        detect: ogg,
    },
    FormatSpec {
        format: "xm",
        extra_formats: &[],
        tag: "media",
        magic: b"Extended Module: ",
        detect: xm,
    },
    FormatSpec {
        format: "mod",
        extra_formats: &[],
        tag: "media",
        magic: b"M.K.",
        detect: protracker,
    },
    FormatSpec {
        format: "s3m",
        extra_formats: &[],
        tag: "media",
        magic: b"SCRM",
        detect: s3m,
    },
    // Video / Entertainment
    FormatSpec {
        format: "avi",
        extra_formats: &[],
        tag: "media",
        magic: b"RIFF",
        detect: avi,
    },
    FormatSpec {
        format: "dat",
        extra_formats: &[],
        tag: "media",
        magic: b"RIFF",
        detect: cdxa_dat,
    },
    FormatSpec {
        format: "asf",
        extra_formats: &[],
        tag: "media",
        magic: b"\x30\x26\xB2\x75\x8E\x66\xCF\x11\xA6\xD9\x00\xAA\x00\x62\xCE\x6C",
        detect: asf,
    },
    FormatSpec {
        format: "mp4",
        extra_formats: &["mov", "3gp", "m4a"],
        tag: "media",
        magic: b"ftyp",
        detect: iso_bmff,
    },
    FormatSpec {
        format: "mov",
        extra_formats: &[],
        tag: "media",
        magic: b"moov",
        detect: mov_atom,
    },
    FormatSpec {
        format: "mkv",
        extra_formats: &["webm"],
        tag: "media",
        magic: b"\x1A\x45\xDF\xA3",
        detect: ebml_mkv,
    },
    FormatSpec {
        format: "swf",
        extra_formats: &[],
        tag: "media",
        magic: b"FWS",
        detect: swf,
    },
    FormatSpec {
        format: "swf",
        extra_formats: &[],
        tag: "media",
        magic: b"CWS",
        detect: swf,
    },
    FormatSpec {
        format: "swf",
        extra_formats: &[],
        tag: "media",
        magic: b"ZWS",
        detect: swf,
    },
    FormatSpec {
        format: "mpg",
        extra_formats: &[],
        tag: "media",
        magic: b"\x00\x00\x01\xBA",
        detect: mpg,
    },
    FormatSpec {
        format: "flc",
        extra_formats: &[],
        tag: "media",
        magic: b"\x12\xAF",
        detect: flc,
    },
    FormatSpec {
        format: "bik",
        extra_formats: &[],
        tag: "media",
        magic: b"BIK",
        detect: bik,
    },
    FormatSpec {
        format: "smk",
        extra_formats: &[],
        tag: "media",
        magic: b"SMK",
        detect: smk,
    },
    // Archives / Documents / DB
    FormatSpec {
        format: "zip",
        extra_formats: &["docx", "xlsx", "pptx"],
        tag: "archive",
        magic: b"PK\x03\x04",
        detect: zip_or_ooxml,
    },
    FormatSpec {
        format: "doc",
        extra_formats: &["xls", "ppt", "vsd", "ole"],
        tag: "doc",
        magic: b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1",
        detect: ole2,
    },
    FormatSpec {
        format: "rar",
        extra_formats: &[],
        tag: "archive",
        magic: b"Rar!\x1A\x07\x00",
        detect: rar,
    },
    FormatSpec {
        format: "cab",
        extra_formats: &[],
        tag: "archive",
        magic: b"MSCF",
        detect: cab,
    },
    FormatSpec {
        format: "mpq",
        extra_formats: &[],
        tag: "archive",
        magic: b"MPQ\x1A",
        detect: mpq,
    },
    FormatSpec {
        format: "pdf",
        extra_formats: &[],
        tag: "doc",
        magic: b"%PDF-",
        detect: pdf,
    },
    FormatSpec {
        format: "dwg",
        extra_formats: &[],
        tag: "doc",
        magic: b"AC10",
        detect: dwg,
    },
    FormatSpec {
        format: "sqlite",
        extra_formats: &[],
        tag: "db",
        magic: b"SQLite format 3\x00",
        detect: sqlite,
    },
];

/// The format names the scan accepts in `options.formats` (the filter's choices).
pub fn supported_formats() -> Vec<&'static str> {
    let mut names: Vec<&'static str> = Vec::new();
    for spec in SPECS {
        if !names.contains(&spec.format) {
            names.push(spec.format);
        }
        for &extra in spec.extra_formats {
            if !names.contains(&extra) {
                names.push(extra);
            }
        }
    }
    names
}

/// The specs one scan runs: every one, or the named subset.
fn enabled_specs(formats: &[String]) -> Vec<&'static FormatSpec> {
    if formats.is_empty() {
        return SPECS.iter().collect();
    }
    SPECS
        .iter()
        .filter(|s| formats.iter().any(|f| s.emits(f)))
        .collect()
}

/// One scan over the dump's memory regions, streaming entries through `sink` and
/// stopping the moment `cancel` answers true.
pub fn scan(
    path: &Path,
    options: &DumpScanOptions,
    cancel: &dyn Fn() -> bool,
    sink: &mut dyn BatchSink<DumpEvent>,
) -> Result<(DumpScanStart, ScanOutcome), String> {
    let started = std::time::Instant::now();
    let data = std::fs::read(path).map_err(|e| format!("{}: {}", path.display(), e))?;
    let mut dump = Dump::open(path)?;
    let modules = dump.modules()?;
    let regions = dump.regions()?;
    let scan_bytes: u64 = regions
        .iter()
        .map(|r| {
            r.size.min(
                u64::try_from(data.len())
                    .unwrap_or(u64::MAX)
                    .saturating_sub(r.file_offset),
            )
        })
        .sum();
    let start = DumpScanStart {
        modules: modules.clone(),
        scan_bytes,
    };

    let min_size = if options.min_size > 0 {
        options.min_size
    } else {
        DEFAULT_MIN_SIZE
    };
    let max_size = if options.max_size > 0 {
        options.max_size
    } else {
        DEFAULT_MAX_SIZE
    };
    let specs = enabled_specs(&options.formats);

    let mut id = 0u64;
    let mut entries = 0u64;
    let mut scanned = 0u64;
    let mut next_progress = PROGRESS_EVERY;
    let mut cancelled = false;

    'regions: for region in &regions {
        if cancel() {
            cancelled = true;
            break 'regions;
        }
        let base = region.file_offset.min(data.len() as u64) as usize;
        let end = region
            .file_offset
            .saturating_add(region.size)
            .min(data.len() as u64) as usize;
        if base >= end {
            continue;
        }
        let region_data = &data[base..end];
        let mut batch: Vec<CarvedEntry> = Vec::new();
        for spec in &specs {
            let mut skip_until = 0usize;
            for at in memchr::memchr_iter(spec.magic[0], region_data) {
                if at < skip_until {
                    continue;
                }
                if region_data.len() - at < spec.magic.len() {
                    break;
                }
                if &region_data[at..at + spec.magic.len()] != spec.magic {
                    continue;
                }
                let hit = region.file_offset + at as u64;
                let d = Detect {
                    data: &data,
                    hit,
                    max_size,
                };
                for carved in (spec.detect)(&d) {
                    let offset = carved.offset;
                    let size = carved.size;
                    let fmt = carved.format.unwrap_or(spec.format);
                    let tag = carved.tag.unwrap_or(spec.tag);
                    if !options.formats.is_empty() && !options.formats.iter().any(|f| f == fmt) {
                        continue;
                    }
                    if size < min_size || size > max_size {
                        continue;
                    }
                    // For raw MP3 streams, skip past the carved stream so every inner
                    // frame sync inside the same MP3 isn't re-reported.
                    if spec.magic == b"\xFF\xFB" || spec.magic == b"\xFF\xF3" {
                        skip_until = skip_until.max(at.saturating_add(size as usize));
                    }
                    let va = offset
                        .checked_sub(region.file_offset)
                        .map(|rel| region.va + rel);
                    let in_module = va.and_then(|va| {
                        modules
                            .iter()
                            .find(|m| va >= m.base && va - m.base < u64::from(m.size))
                            .map(|m| m.file_name.clone())
                    });
                    let verified = if offset + size <= data.len() as u64 {
                        crate::verify::check(
                            fmt,
                            offset,
                            &data,
                            &data[offset as usize..(offset + size) as usize],
                        )
                        .is_ok()
                    } else {
                        false
                    };
                    batch.push(CarvedEntry {
                        id,
                        format: fmt.to_string(),
                        tag: tag.to_string(),
                        offset,
                        size,
                        va,
                        in_module,
                        verified,
                    });
                    id += 1;
                }
            }
        }
        entries += batch.len() as u64;
        if !batch.is_empty() && !sink.send(DumpEvent::Batch { entries: batch }) {
            cancelled = true;
            break 'regions;
        }
        scanned += (end - base) as u64;
        if scanned >= next_progress {
            next_progress = scanned + PROGRESS_EVERY;
            if !sink.send(DumpEvent::Progress {
                scanned: scanned.min(scan_bytes),
                total: scan_bytes,
                entries,
            }) {
                cancelled = true;
                break 'regions;
            }
        }
    }
    let done = DumpEvent::Done {
        entries,
        elapsed_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        cancelled,
    };
    sink.send(done);
    Ok((
        start,
        ScanOutcome {
            entries,
            elapsed_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            cancelled,
        },
    ))
}

/* ---------- Tests ---------- */

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture;

    fn scan_payload(payload: &[u8], formats: &[String]) -> (Vec<CarvedEntry>, DumpScanStart, u64) {
        let dir = tempfile::tempdir().expect("tempdir");
        let f = fixture::write(
            &dir,
            &[(0x10_0000, 0x2000, r"C:\some\module.dll")],
            &[(0x10_0000, payload.len() as u64)],
            &|buf| buf.extend_from_slice(payload),
        );
        let mut sink = ggs_base::sink::VecSink(Vec::new());
        let (start, outcome) = scan(
            &f.path,
            &DumpScanOptions {
                formats: formats.to_vec(),
                min_size: 16,
                max_size: 1024 * 1024,
            },
            &|| false,
            &mut sink,
        )
        .expect("scan");
        assert!(!outcome.cancelled);
        let entries = sink
            .0
            .into_iter()
            .flat_map(|e| match e {
                DumpEvent::Batch { entries } => entries,
                _ => Vec::new(),
            })
            .collect();
        (entries, start, f.base_rva)
    }

    fn minimal_png() -> Vec<u8> {
        let mut v = Vec::new();
        v.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        v.extend_from_slice(&13u32.to_be_bytes());
        v.extend_from_slice(b"IHDR");
        v.extend_from_slice(&[0, 0, 0, 1, 0, 0, 0, 1, 8, 2, 0, 0, 0]);
        let crc = crate::verify::crc32(&v[12..]);
        v.extend_from_slice(&crc.to_be_bytes());
        v.extend_from_slice(&0u32.to_be_bytes());
        v.extend_from_slice(b"IEND");
        let crc = crate::verify::crc32(b"IEND");
        v.extend_from_slice(&crc.to_be_bytes());
        v
    }

    #[test]
    fn a_structured_png_is_carved_with_its_va_and_module() {
        let mut payload = vec![0u8; 100];
        payload.extend_from_slice(&minimal_png());
        let (entries, _start, base_rva) = scan_payload(&payload, &[]);
        let png: Vec<&CarvedEntry> = entries.iter().filter(|e| e.format == "png").collect();
        assert_eq!(png.len(), 1, "{entries:?}");
        assert_eq!(png[0].offset, base_rva + 100);
        assert_eq!(png[0].size, minimal_png().len() as u64);
        assert_eq!(png[0].va, Some(0x10_0000 + 100));
        assert_eq!(png[0].in_module.as_deref(), Some("module.dll"));
        assert_eq!(png[0].tag, "image");
    }

    #[test]
    fn the_format_filter_narrows_the_table() {
        let mut payload = minimal_png();
        payload.extend(std::iter::repeat_n(0u8, 100));
        payload.extend_from_slice(b"%PDF-1.4 ");
        payload.extend(std::iter::repeat_n(b'x', 60));
        payload.extend_from_slice(b"\n%%EOF");
        let (all, _, _) = scan_payload(&payload, &[]);
        assert!(all.iter().any(|e| e.format == "png"));
        assert!(all.iter().any(|e| e.format == "pdf"));
        let (pngs_only, _, _) = scan_payload(&payload, &["png".to_string()]);
        assert!(pngs_only.iter().all(|e| e.format == "png"));
        assert_eq!(pngs_only.len(), 1);
    }

    #[test]
    fn a_magic_without_structure_is_rejected() {
        let mut payload = vec![0u8; 64];
        payload.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        payload.extend_from_slice(&[0xEEu8; 200]);
        let (entries, _, _) = scan_payload(&payload, &[]);
        assert!(entries.iter().all(|e| e.format != "png"), "{entries:?}");
    }

    #[test]
    fn cancellation_stops_the_scan_before_it_finishes() {
        let dir = tempfile::tempdir().expect("tempdir");
        let big = vec![0x41u8; 1024 * 1024];
        let f = fixture::write(&dir, &[], &[(0x10_0000, big.len() as u64)], &|buf| {
            buf.extend_from_slice(&big)
        });
        let mut sink = ggs_base::sink::VecSink(Vec::new());
        let (_, outcome) = scan(
            &f.path,
            &DumpScanOptions::default(),
            &|| true,
            &mut sink,
        )
        .expect("scan");
        assert!(outcome.cancelled);
        let done = sink.0.iter().any(|e| {
            matches!(
                e,
                DumpEvent::Done {
                    cancelled: true,
                    ..
                }
            )
        });
        assert!(done, "{:?}", sink.0);
    }

    #[test]
    fn the_scan_reports_its_module_list_up_front() {
        let dir = tempfile::tempdir().expect("tempdir");
        let f = fixture::write(
            &dir,
            &[(0x5000, 0x100, r"C:\Windows\System32\a.dll")],
            &[(0x5000, 32)],
            &|buf| buf.extend_from_slice(&[0u8; 32]),
        );
        let mut sink = ggs_base::sink::VecSink(Vec::new());
        let (start, _) =
            scan(&f.path, &DumpScanOptions::default(), &|| false, &mut sink).expect("scan");
        assert_eq!(start.modules.len(), 1);
        assert_eq!(start.modules[0].file_name, "a.dll");
        assert_eq!(start.scan_bytes, 32);
    }

    #[test]
    fn every_supported_format_has_a_distinct_validator_shape() {
        let names = supported_formats();
        assert!(names.contains(&"png") && names.contains(&"sqlite") && names.contains(&"mkv"));
        for name in names {
            assert!(SPECS.iter().any(|s| s.emits(name)));
        }
        for spec in SPECS {
            assert!(matches!(
                spec.tag,
                "image" | "media" | "archive" | "doc" | "db" | "font"
            ));
        }
    }

    #[test]
    fn a_declared_length_carves_without_a_trailer() {
        let mut payload = vec![0u8; 40];
        let start = payload.len() as u64;
        payload.extend_from_slice(&1u32.to_le_bytes()); // iType = EMR_HEADER
        payload.extend_from_slice(&120u32.to_le_bytes()); // nSize
        payload.extend_from_slice(&[0u8; 32]);
        payload.extend_from_slice(&0x464D_4520u32.to_le_bytes()); // dSignature
        payload.extend_from_slice(&0u32.to_le_bytes());
        payload.extend_from_slice(&200u32.to_le_bytes()); // nBytes
        payload.extend_from_slice(&[0u8; 40]);
        let (entries, _, base_rva) = scan_payload(&payload, &["emf".to_string()]);
        let emf: Vec<&CarvedEntry> = entries.iter().filter(|e| e.format == "emf").collect();
        assert_eq!(emf.len(), 1, "{entries:?}");
        assert_eq!(emf[0].offset, base_rva + start);
        assert_eq!(emf[0].size, 200);
    }

    #[test]
    fn a_png_with_a_corrupt_crc_is_reported_unverified() {
        let mut png = minimal_png();
        png[20] ^= 0xFF;
        let mut payload = vec![0u8; 24];
        payload.extend_from_slice(&png);
        let (entries, _, _) = scan_payload(&payload, &["png".to_string()]);
        let hits: Vec<&CarvedEntry> = entries.iter().filter(|e| e.format == "png").collect();
        assert_eq!(hits.len(), 1, "{entries:?}");
        assert!(!hits[0].verified, "the corrupt CRC must flag unverified");
    }

    #[test]
    fn jpg_accepts_exif_app1_and_dqt_headers() {
        for marker in [0xE0u8, 0xE1, 0xED, 0xFE, 0xDB] {
            let mut v = vec![0xFF, 0xD8, 0xFF, marker, 0x00, 0x0A];
            v.extend(std::iter::repeat_n(0x11u8, 8));
            v.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x06, 1, 2, 3, 4]);
            v.extend(std::iter::repeat_n(0x33u8, 12));
            v.extend_from_slice(&[0xFF, 0xD9]);
            let (entries, _, _) = scan_payload(&v, &["jpg".to_string()]);
            assert_eq!(entries.len(), 1, "marker 0x{marker:02X}: {entries:?}");
            assert_eq!(entries[0].size, v.len() as u64);
            assert!(entries[0].verified);
        }
    }

    #[test]
    fn a_ttf_with_a_real_table_directory_carves() {
        let mut font = Vec::new();
        font.extend_from_slice(&[0x00, 0x01, 0x00, 0x00]);
        font.extend_from_slice(&8u16.to_be_bytes());
        font.extend_from_slice(&[0u8; 6]);
        let tags: [&[u8; 4]; 8] = [
            b"cmap", b"glyf", b"head", b"hhea", b"hmtx", b"maxp", b"name", b"post",
        ];
        let mut offset = 12 + 8 * 16;
        for (i, tag) in tags.iter().enumerate() {
            font.extend_from_slice(*tag);
            font.extend_from_slice(&[0u8; 4]);
            font.extend_from_slice(&(offset as u32).to_be_bytes());
            let len = u32::from(i as u8 + 1) * 16;
            font.extend_from_slice(&len.to_be_bytes());
            offset += len as usize;
        }
        font.extend(std::iter::repeat_n(0x77u8, offset - font.len()));
        let mut payload = vec![0u8; 24];
        let start = payload.len() as u64;
        payload.extend_from_slice(&font);
        let (entries, _, base_rva) = scan_payload(&payload, &["ttf".to_string()]);
        let ttf: Vec<&CarvedEntry> = entries.iter().filter(|e| e.format == "ttf").collect();
        assert_eq!(ttf.len(), 1, "{entries:?}");
        assert_eq!(ttf[0].size, font.len() as u64);
        assert_eq!(ttf[0].offset, base_rva + start);
        assert_eq!(ttf[0].tag, "font");
    }

    #[test]
    fn a_two_table_directory_and_unknown_tags_are_rejected() {
        let mut payload = vec![0u8; 24];
        let mut font = Vec::new();
        font.extend_from_slice(&[0x00, 0x01, 0x00, 0x00]);
        font.extend_from_slice(&2u16.to_be_bytes());
        font.extend_from_slice(&[0u8; 6]);
        for tag in [&b"cmap"[..], &b"glyf"[..]] {
            font.extend_from_slice(tag);
            font.extend_from_slice(&[0u8; 12]);
        }
        payload.extend_from_slice(&font);
        payload.extend(std::iter::repeat_n(0u8, 64));
        let mut junk = Vec::new();
        junk.extend_from_slice(&[0x00, 0x01, 0x00, 0x00]);
        junk.extend_from_slice(&8u16.to_be_bytes());
        junk.extend_from_slice(&[0u8; 6]);
        for i in 0..8u8 {
            junk.extend_from_slice(&[0xAA + i, 0xAA + i, 0xAA + i, 0xAA + i]);
            junk.extend_from_slice(&[0u8; 12]);
        }
        payload.extend_from_slice(&junk);
        let (entries, _, _) = scan_payload(&payload, &["ttf".to_string()]);
        assert!(entries.iter().all(|e| e.format != "ttf"), "{entries:?}");
    }

    #[test]
    fn new_extractor_formats_carve_and_verify() {
        // MKV (EBML + Segment)
        let mut mkv = Vec::new();
        mkv.extend_from_slice(&[0x1A, 0x45, 0xDF, 0xA3]); // EBML ID
        mkv.push(0x8B); // VINT size = 11
        mkv.extend_from_slice(&[0x42, 0x82, 0x88]); // DocType ID + size 8
        mkv.extend_from_slice(b"matroska");
        mkv.extend_from_slice(&[0x18, 0x53, 0x80, 0x67]); // Segment ID
        mkv.push(0x90); // VINT size = 16
        mkv.extend(std::iter::repeat_n(0x42u8, 16));
        let (entries, _, _) = scan_payload(&mkv, &["mkv".to_string()]);
        assert_eq!(entries.len(), 1, "mkv: {entries:?}");
        assert_eq!(entries[0].size, mkv.len() as u64);
        assert!(entries[0].verified);

        // MP4 (ftyp + mdat)
        let mut mp4 = Vec::new();
        mp4.extend_from_slice(&20u32.to_be_bytes());
        mp4.extend_from_slice(b"ftypisom");
        mp4.extend_from_slice(&0u32.to_be_bytes());
        mp4.extend_from_slice(b"isom");
        mp4.extend_from_slice(&24u32.to_be_bytes());
        mp4.extend_from_slice(b"mdat");
        mp4.extend(std::iter::repeat_n(0x77u8, 16));
        let (entries, _, _) = scan_payload(&mp4, &["mp4".to_string()]);
        assert_eq!(entries.len(), 1, "mp4: {entries:?}");
        assert_eq!(entries[0].size, mp4.len() as u64);
        assert!(entries[0].verified);

        // SWF CWS (zlib) & ZWS (LZMA)
        let mut cws = Vec::new();
        cws.extend_from_slice(b"CWS");
        cws.push(10); // version 10
        cws.extend_from_slice(&64u32.to_le_bytes());
        cws.extend_from_slice(&[0x78, 0x9C]); // valid zlib header
        cws.extend(std::iter::repeat_n(0x11u8, 54));
        let (entries, _, _) = scan_payload(&cws, &["swf".to_string()]);
        assert_eq!(entries.len(), 1, "cws: {entries:?}");
        assert_eq!(entries[0].size, 64);

        // SMK (Smacker video)
        let mut smk_buf = Vec::new();
        smk_buf.extend_from_slice(b"SMK2");
        smk_buf.extend_from_slice(&320u32.to_le_bytes()); // w
        smk_buf.extend_from_slice(&240u32.to_le_bytes()); // h
        smk_buf.extend_from_slice(&2u32.to_le_bytes()); // 2 frames
        smk_buf.extend_from_slice(&[0u8; 36]); // through +52
        smk_buf.extend_from_slice(&16u32.to_le_bytes()); // trees_size at +52
        smk_buf.extend_from_slice(&[0u8; 48]); // pad to 104
        smk_buf.extend_from_slice(&20u32.to_le_bytes()); // frame 0 size
        smk_buf.extend_from_slice(&30u32.to_le_bytes()); // frame 1 size
        smk_buf.extend_from_slice(&[0u8; 2]); // 2 frame type bytes
        smk_buf.extend_from_slice(&[0x55u8; 16 + 20 + 30]); // trees + frames
        let (entries, _, _) = scan_payload(&smk_buf, &["smk".to_string()]);
        assert_eq!(entries.len(), 1, "smk: {entries:?}");
        assert_eq!(entries[0].size, smk_buf.len() as u64);

        // Raw MP3 (64 consecutive MPEG-1 L3 128kbps 44.1kHz frames + ID3v1 TAG)
        let mut raw_mp3 = Vec::new();
        for _ in 0..64 {
            raw_mp3.extend_from_slice(&[0xFF, 0xFB, 0x90, 0x00]);
            raw_mp3.extend(std::iter::repeat_n(0x44u8, 417 - 4));
        }
        raw_mp3.extend_from_slice(b"TAG");
        raw_mp3.extend(std::iter::repeat_n(0x20u8, 125));
        let (entries, _, _) = scan_payload(&raw_mp3, &["mp3".to_string()]);
        assert_eq!(entries.len(), 1, "raw mp3: {entries:?}");
        assert_eq!(entries[0].size, raw_mp3.len() as u64);
    }

    /* ---------- Every format, carved and extracted ---------- */

    fn format_samples() -> Vec<(&'static str, Vec<u8>, u64, u64)> {
        let mut samples: Vec<(&'static str, Vec<u8>, u64, u64)> = Vec::new();
        let mut push =
            |format: &'static str, hit_at: u64, size: u64, build: &dyn Fn(&mut Vec<u8>)| {
                let mut v = Vec::new();
                build(&mut v);
                samples.push((format, v, hit_at, size));
            };

        push("png", 0, 0, &|v| {
            v.extend(minimal_png());
        });
        push("jpg", 0, 0, &|v| {
            v.extend_from_slice(&[0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10]);
            v.extend(std::iter::repeat_n(0x11u8, 14));
            v.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x08]);
            v.extend(std::iter::repeat_n(0x22u8, 6));
            v.extend(std::iter::repeat_n(0x33u8, 10));
            v.extend_from_slice(&[0xFF, 0xD9]);
        });
        push("gif", 0, 0, &|v| {
            v.extend_from_slice(b"GIF89a");
            v.extend_from_slice(&4u16.to_le_bytes());
            v.extend_from_slice(&4u16.to_le_bytes());
            v.extend_from_slice(&[0x00, 0, 0]);
            v.push(0x2C);
            v.extend_from_slice(&[0u8; 8]);
            v.push(0x00);
            v.push(0x02);
            v.extend_from_slice(&[0x02, 0x44, 0x01]);
            v.push(0x00);
            v.push(0x3B);
        });
        push("bmp", 0, 0, &|v| {
            v.extend_from_slice(b"BM");
            v.extend_from_slice(&102u32.to_le_bytes());
            v.extend_from_slice(&[0u8; 4]);
            v.extend_from_slice(&54u32.to_le_bytes());
            v.extend_from_slice(&40u32.to_le_bytes());
            v.extend_from_slice(&4u32.to_le_bytes());
            v.extend_from_slice(&4i32.to_le_bytes());
            v.extend_from_slice(&1u16.to_le_bytes());
            v.extend_from_slice(&24u16.to_le_bytes());
            v.extend_from_slice(&0u32.to_le_bytes());
            v.extend_from_slice(&48u32.to_le_bytes());
            v.extend_from_slice(&[0u8; 16]);
            v.extend(std::iter::repeat_n(0x33u8, 48));
        });
        let icon_bitmap = |w: u32| {
            let xor = 4 * w * w;
            let and_row = w.div_ceil(32) * 4;
            let and = and_row * w;
            let mut v = Vec::new();
            v.extend_from_slice(&40u32.to_le_bytes());
            v.extend_from_slice(&w.to_le_bytes());
            v.extend_from_slice(&((w * 2) as i32).to_le_bytes());
            v.extend_from_slice(&1u16.to_le_bytes());
            v.extend_from_slice(&32u16.to_le_bytes());
            v.extend_from_slice(&0u32.to_le_bytes());
            v.extend_from_slice(&[0u8; 16]);
            v.extend(std::iter::repeat_n(0u8, (xor + and) as usize));
            v
        };
        push("ico", 0, 1128, &|v| {
            v.extend_from_slice(&[0, 0, 1, 0, 1, 0]);
            v.extend_from_slice(&[16, 16, 0, 0]);
            v.extend_from_slice(&1u16.to_le_bytes());
            v.extend_from_slice(&32u16.to_le_bytes());
            v.extend_from_slice(&1128u32.to_le_bytes());
            v.extend_from_slice(&22u32.to_le_bytes());
            let bmp = icon_bitmap(16);
            v.extend_from_slice(&bmp[..40]);
            v.extend(std::iter::repeat_n(0u8, (1128 - 40) as usize));
        });
        push("cur", 0, 4264, &|v| {
            v.extend_from_slice(&[0, 0, 2, 0, 1, 0]);
            v.extend_from_slice(&[32, 32, 0, 0]);
            v.extend_from_slice(&1u16.to_le_bytes());
            v.extend_from_slice(&32u16.to_le_bytes());
            v.extend_from_slice(&4264u32.to_le_bytes());
            v.extend_from_slice(&22u32.to_le_bytes());
            let bmp = icon_bitmap(32);
            v.extend_from_slice(&bmp[..40]);
            v.extend(std::iter::repeat_n(0u8, (4264 - 40) as usize));
        });
        push("webp", 0, 0, &|v| {
            v.extend_from_slice(b"RIFF");
            v.extend_from_slice(&32u32.to_le_bytes());
            v.extend_from_slice(b"WEBP");
            v.extend_from_slice(b"VP8 ");
            v.extend_from_slice(&20u32.to_le_bytes());
            v.extend(std::iter::repeat_n(0x66u8, 20));
        });
        push("wav", 0, 0, &|v| {
            v.extend_from_slice(b"RIFF");
            v.extend_from_slice(&44u32.to_le_bytes());
            v.extend_from_slice(b"WAVE");
            v.extend_from_slice(b"fmt ");
            v.extend_from_slice(&16u32.to_le_bytes());
            v.extend(std::iter::repeat_n(0x77u8, 32));
        });
        push("avi", 0, 0, &|v| {
            v.extend_from_slice(b"RIFF");
            v.extend_from_slice(&232u32.to_le_bytes());
            v.extend_from_slice(b"AVI ");
            v.extend_from_slice(b"LIST");
            v.extend_from_slice(&4u32.to_le_bytes());
            v.extend_from_slice(b"hdrl");
            v.extend(std::iter::repeat_n(0x11u8, 216));
        });
        push("tif", 0, 0, &|v| {
            v.extend_from_slice(b"II\x2A\x00");
            v.extend_from_slice(&8u32.to_le_bytes());
            v.extend_from_slice(&1u16.to_le_bytes());
            v.extend_from_slice(&[0x00, 0x01, 3, 0]);
            v.extend_from_slice(&1u32.to_le_bytes());
            v.extend_from_slice(&[8, 0, 0, 0]);
            v.extend_from_slice(&0u32.to_le_bytes());
        });
        push("tga", 0, 0, &|v| {
            v.extend_from_slice(&[0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
            v.extend_from_slice(&16u16.to_le_bytes());
            v.extend_from_slice(&16u16.to_le_bytes());
            v.push(24);
            v.push(0);
            v.extend(std::iter::repeat_n(0x88u8, 16 * 16 * 3));
        });
        push("pcx", 0, 0, &|v| {
            // Full 128-byte PCX header + RLE-encoded 8x4 8bpp scanlines (4 runs of 8 = 8 bytes).
            v.extend_from_slice(&[0x0A, 0x05, 0x01, 0x08]);
            v.extend_from_slice(&0u16.to_le_bytes());
            v.extend_from_slice(&0u16.to_le_bytes());
            v.extend_from_slice(&7u16.to_le_bytes());
            v.extend_from_slice(&3u16.to_le_bytes());
            v.extend(std::iter::repeat_n(0u8, 53));
            v.push(1); // planes
            v.extend_from_slice(&8u16.to_le_bytes()); // bpl
            v.extend(std::iter::repeat_n(0u8, 60)); // pad header to 128 bytes
            for _ in 0..4 {
                v.push(0xC8); // RLE run of 8
                v.push(0x22);
            }
        });
        push("dds", 0, 0, &|v| {
            v.extend_from_slice(b"DDS ");
            v.extend_from_slice(&124u32.to_le_bytes());
            v.extend_from_slice(&0x1007u32.to_le_bytes());
            v.extend_from_slice(&4u32.to_le_bytes());
            v.extend_from_slice(&4u32.to_le_bytes());
            v.extend_from_slice(&8u32.to_le_bytes());
            v.extend_from_slice(&[0u8; 8]);
            v.extend_from_slice(&[0u8; 44]);
            v.extend_from_slice(&32u32.to_le_bytes());
            v.extend_from_slice(&4u32.to_le_bytes()); // DDPF_FOURCC
            v.extend_from_slice(b"DXT1");
            v.extend(std::iter::repeat_n(0u8, 16));
            v.extend(std::iter::repeat_n(0u8, 24));
            v.extend(std::iter::repeat_n(0xAAu8, 8));
        });
        push("emf", 0, 0, &|v| {
            v.extend_from_slice(&1u32.to_le_bytes());
            v.extend_from_slice(&120u32.to_le_bytes());
            v.extend_from_slice(&[0u8; 32]);
            v.extend_from_slice(&0x464D_4520u32.to_le_bytes());
            v.extend_from_slice(&0u32.to_le_bytes());
            v.extend_from_slice(&200u32.to_le_bytes());
            v.extend(std::iter::repeat_n(0xEEu8, 200 - 52));
        });
        push("wmf", 0, 24, &|v| {
            v.extend_from_slice(&[1, 0]);
            v.extend_from_slice(&9u16.to_le_bytes());
            v.extend_from_slice(&0x100u16.to_le_bytes());
            v.extend_from_slice(&12u32.to_le_bytes());
            v.extend_from_slice(&0u16.to_le_bytes());
            v.extend_from_slice(&6u32.to_le_bytes());
            v.extend_from_slice(&0u16.to_le_bytes());
            v.extend_from_slice(&3u32.to_le_bytes());
            v.extend_from_slice(&0u16.to_le_bytes());
        });
        push("ttf", 0, 0, &|v| {
            let tags: [&[u8; 4]; 8] = [
                b"cmap", b"glyf", b"head", b"hhea", b"hmtx", b"maxp", b"name", b"post",
            ];
            v.extend_from_slice(&[0x00, 0x01, 0x00, 0x00]);
            v.extend_from_slice(&8u16.to_be_bytes());
            v.extend_from_slice(&[0u8; 6]);
            let mut offset = 12 + 8 * 16;
            for (i, tag) in tags.iter().enumerate() {
                v.extend_from_slice(*tag);
                v.extend_from_slice(&[0u8; 4]);
                v.extend_from_slice(&(offset as u32).to_be_bytes());
                let len = u32::from(i as u8 + 1) * 16;
                v.extend_from_slice(&len.to_be_bytes());
                offset += len as usize;
            }
            v.extend(std::iter::repeat_n(0x77u8, offset - v.len()));
        });
        push("ttc", 0, 104, &|v| {
            v.extend_from_slice(b"ttcf");
            v.extend_from_slice(&0x0001_0000u32.to_be_bytes());
            v.extend_from_slice(&1u32.to_be_bytes());
            v.extend_from_slice(&16u32.to_be_bytes());
            v.extend_from_slice(&[0x00, 0x01, 0x00, 0x00]);
            v.extend_from_slice(&1u16.to_be_bytes());
            v.extend_from_slice(&[0u8; 6]);
            v.extend_from_slice(b"glyf");
            v.extend_from_slice(&[0u8; 4]);
            v.extend_from_slice(&28u32.to_be_bytes());
            v.extend_from_slice(&60u32.to_be_bytes());
            v.extend(std::iter::repeat_n(0x77u8, 60));
        });
        push("mp3", 0, 1678, &|v| {
            v.extend_from_slice(b"ID3\x04\x00\x00\x00\x00\x00\x00");
            for _ in 0..4 {
                v.extend_from_slice(&[0xFF, 0xFB, 0x90, 0x00]);
                v.extend(std::iter::repeat_n(0x55u8, 417 - 4));
            }
        });
        push("mid", 0, 0, &|v| {
            v.extend_from_slice(b"MThd");
            v.extend_from_slice(&6u32.to_be_bytes());
            v.extend_from_slice(&1u16.to_be_bytes());
            v.extend_from_slice(&1u16.to_be_bytes());
            v.extend_from_slice(&48u16.to_be_bytes());
            v.extend_from_slice(b"MTrk");
            v.extend_from_slice(&32u32.to_be_bytes());
            v.extend(std::iter::repeat_n(0x44u8, 32));
        });
        push("ogg", 0, 0, &|v| {
            for (i, header_type) in [0x02u8, 0x04].into_iter().enumerate() {
                v.extend_from_slice(b"OggS");
                v.push(0);
                v.push(header_type);
                v.extend_from_slice(&[0u8; 20]);
                v.push(1);
                v.push(if i == 0 { 20 } else { 10 });
                v.extend(std::iter::repeat_n(0x66u8, if i == 0 { 20 } else { 10 }));
            }
        });
        push("swf", 0, 80, &|v| {
            v.extend_from_slice(b"FWS");
            v.push(6);
            v.extend_from_slice(&80u32.to_le_bytes());
            v.extend(std::iter::repeat_n(0x22u8, 72));
        });
        push("mod", 1080, 1028, &|v| {
            v.extend(std::iter::repeat_n(0u8, 20));
            v.extend(std::iter::repeat_n(0u8, 31 * 30));
            v.push(1);
            v.push(0);
            v.extend(std::iter::repeat_n(0u8, 128));
            v.extend_from_slice(b"M.K.");
            v.extend(std::iter::repeat_n(0x11u8, 1024));
        });
        push("mov", 4, 60, &|v| {
            v.extend_from_slice(&64u32.to_be_bytes());
            v.extend_from_slice(b"moov");
            v.extend(std::iter::repeat_n(0x33u8, 56));
        });
        push("flc", 0, 148, &|v| {
            v.extend_from_slice(&148u32.to_le_bytes()); // file size at +0
            v.extend_from_slice(&[0x12, 0xAF]); // magic 0xAF12 at +4
            v.extend_from_slice(&1u16.to_le_bytes()); // frames at +6
            v.extend_from_slice(&[0u8; 120]); // rest of 128-byte header
            v.extend_from_slice(&20u32.to_le_bytes()); // frame chunk size
            v.extend_from_slice(&0xF1FAu16.to_le_bytes());
            v.extend(std::iter::repeat_n(0x44u8, 14));
        });
        push("bik", 0, 200, &|v| {
            v.extend_from_slice(b"BIKi");
            v.extend_from_slice(&192u32.to_le_bytes()); // file_size = total - 8
            v.extend_from_slice(&1u32.to_le_bytes()); // frames
            v.extend_from_slice(&100u32.to_le_bytes()); // max_frame
            v.extend_from_slice(&1u32.to_le_bytes()); // frames again
            v.extend_from_slice(&320u32.to_le_bytes()); // width
            v.extend_from_slice(&240u32.to_le_bytes()); // height
            v.extend(std::iter::repeat_n(0x55u8, 200 - 28));
        });
        push("asf", 0, 128, &|v| {
            v.extend_from_slice(
                b"\x30\x26\xB2\x75\x8E\x66\xCF\x11\xA6\xD9\x00\xAA\x00\x62\xCE\x6C",
            );
            v.extend_from_slice(&128u64.to_le_bytes());
            v.extend(std::iter::repeat_n(0x77u8, 128 - 24));
        });
        push("zip", 0, 0, &|v| {
            v.extend_from_slice(b"PK\x03\x04");
            v.extend_from_slice(&20u16.to_le_bytes());
            v.extend_from_slice(&[0u8; 20]);
            v.extend_from_slice(&10u32.to_le_bytes());
            v.extend_from_slice(&10u32.to_le_bytes());
            v.extend_from_slice(&4u16.to_le_bytes());
            v.extend_from_slice(&0u16.to_le_bytes());
            v.extend_from_slice(b"file");
            v.extend(std::iter::repeat_n(0x77u8, 10));
            let local_len = v.len() as u32;
            v.extend_from_slice(b"PK\x01\x02");
            v.extend_from_slice(&[20, 0, 20, 0]);
            v.extend_from_slice(&[0u8; 12]);
            v.extend_from_slice(&10u32.to_le_bytes());
            v.extend_from_slice(&10u32.to_le_bytes());
            v.extend_from_slice(&4u16.to_le_bytes());
            v.extend_from_slice(&[0u8; 12]);
            v.extend_from_slice(&0u16.to_le_bytes());
            v.extend_from_slice(&local_len.to_le_bytes());
            v.extend_from_slice(b"file");
            let cd_size = (v.len() - 44) as u32;
            v.extend_from_slice(b"PK\x05\x06");
            v.extend_from_slice(&[0u8; 4]);
            v.extend_from_slice(&1u16.to_le_bytes());
            v.extend_from_slice(&1u16.to_le_bytes());
            v.extend_from_slice(&cd_size.to_le_bytes());
            v.extend_from_slice(&local_len.to_le_bytes());
            v.extend_from_slice(&0u16.to_le_bytes());
        });
        push("rar", 0, 46, &|v| {
            v.extend_from_slice(b"Rar!\x1A\x07\x00");
            v.extend_from_slice(&[0u8, 0, 0x73, 0x00, 0x00, 13, 0]);
            v.extend(std::iter::repeat_n(0u8, 6));
            v.extend_from_slice(&[0u8, 0, 0x74, 0x00, 0x00, 13, 0]);
            v.extend(std::iter::repeat_n(0u8, 6));
            v.extend_from_slice(&[0u8, 0, 0x7B, 0x00, 0x00, 13, 0]);
            v.extend(std::iter::repeat_n(0u8, 6));
        });
        push("cab", 0, 80, &|v| {
            v.extend_from_slice(b"MSCF");
            v.extend_from_slice(&0u32.to_le_bytes());
            v.extend_from_slice(&80u32.to_le_bytes());
            v.extend_from_slice(&0u32.to_le_bytes());
            v.extend_from_slice(&0u32.to_le_bytes());
            v.extend_from_slice(&0u32.to_le_bytes());
            v.push(3);
            v.push(1);
            v.extend(std::iter::repeat_n(0x11u8, 80 - 32));
        });
        push("mpq", 0, 256, &|v| {
            v.extend_from_slice(b"MPQ\x1A");
            v.push(0);
            v.extend_from_slice(&[0u8; 3]);
            v.extend_from_slice(&0x20u32.to_le_bytes());
            v.extend_from_slice(&256u32.to_le_bytes());
            v.extend(std::iter::repeat_n(0x99u8, 256 - 16));
        });
        push("pdf", 0, 0, &|v| {
            v.extend_from_slice(b"%PDF-1.4\n");
            v.extend(std::iter::repeat_n(b'x', 40));
            v.extend_from_slice(b"\n%%EOF\n");
        });
        push("sqlite", 0, 2048, &|v| {
            v.extend_from_slice(b"SQLite format 3\x00");
            v.extend_from_slice(&1024u16.to_be_bytes());
            v.extend_from_slice(&[0u8; 10]);
            v.extend_from_slice(&2u32.to_be_bytes());
            v.extend(std::iter::repeat_n(0x44u8, 2048 - 100));
        });
        push("iff", 0, 0, &|v| {
            v.extend_from_slice(b"FORM");
            v.extend_from_slice(&60u32.to_be_bytes());
            v.extend_from_slice(b"ILBM");
            v.extend(std::iter::repeat_n(0x11u8, 56));
        });
        push("3ds", 0, 100, &|v| {
            v.extend_from_slice(b"MM"); // 0x4D4D MAIN3DS
            v.extend_from_slice(&100u32.to_le_bytes()); // total file length at +2
            v.extend_from_slice(&2u16.to_le_bytes()); // M3D_VERSION
            v.extend_from_slice(&10u32.to_le_bytes());
            v.extend_from_slice(&3u32.to_le_bytes());
            v.extend_from_slice(&0x3D3Du16.to_le_bytes()); // EDIT3DS at +16
            v.extend(std::iter::repeat_n(0x22u8, 100 - 18));
        });
        samples
    }

    #[test]
    fn every_format_is_carved_and_extracts_byte_identical() {
        let mut payload: Vec<u8> = Vec::new();
        let mut expected: Vec<(String, u64, u64, u64)> = Vec::new();
        for (format, sample, hit_at, size) in format_samples() {
            while !payload.len().is_multiple_of(64) {
                payload.push(0xEE);
            }
            let start = payload.len() as u64;
            let size = if size == 0 { sample.len() as u64 } else { size };
            let carve_at = match format {
                "ico" | "cur" => start + hit_at + 22,
                _ => start + hit_at,
            };
            expected.push((format.to_string(), start + hit_at, size, carve_at));
            payload.extend_from_slice(&sample);
        }

        let dir = tempfile::tempdir().expect("tempdir");
        let f = crate::fixture::write(
            &dir,
            &[(0x10_0000, payload.len() as u32, r"C:\some\module.dll")],
            &[(0x10_0000, payload.len() as u64)],
            &|buf| buf.extend_from_slice(&payload),
        );
        let mut sink = ggs_base::sink::VecSink(Vec::new());
        let (start, outcome) = scan(
            &f.path,
            &DumpScanOptions {
                formats: Vec::new(),
                min_size: 16,
                max_size: 1024 * 1024,
            },
            &|| false,
            &mut sink,
        )
        .expect("scan");
        assert!(!outcome.cancelled);
        assert_eq!(start.scan_bytes, payload.len() as u64);
        let entries: Vec<CarvedEntry> = sink
            .0
            .into_iter()
            .flat_map(|e| match e {
                DumpEvent::Batch { entries } => entries,
                _ => Vec::new(),
            })
            .collect();

        for (format, hit_at, size, carve_at) in &expected {
            let hits: Vec<&CarvedEntry> = entries
                .iter()
                .filter(|e| e.format == *format && e.offset == f.base_rva + carve_at)
                .collect();
            assert_eq!(
                hits.len(),
                1,
                "format {format} at {hit_at}: expected exactly one hit, got {hits:?} ({} entries total)",
                entries.len()
            );
            assert_eq!(hits[0].size, *size, "format {format}: size mismatch");
            assert_eq!(
                hits[0].offset,
                f.base_rva + carve_at,
                "format {format}: carve start"
            );
        }
        let supported = supported_formats();
        for entry in &entries {
            assert!(
                supported.iter().any(|s| *s == entry.format),
                "unknown format {} reported",
                entry.format
            );
            assert!(
                entry.verified,
                "{} failed the structural check (offset {}, size {})",
                entry.format, entry.offset, entry.size
            );
        }

        let out_dir = dir.path().join("out");
        let requests: Vec<crate::ExtractRequest> = expected
            .iter()
            .map(|(format, _hit_at, size, carve_at)| crate::ExtractRequest {
                kind: "file".to_string(),
                format: format.clone(),
                name: format!("carved.{format}"),
                offset: f.base_rva + carve_at,
                size: *size,
                base: 0,
                module_size: 0,
            })
            .collect();
        let mut progress = ggs_base::sink::VecSink(Vec::new());
        let result = crate::extract_all(&f.path, &requests, &out_dir, &|| false, &mut progress)
            .expect("extract");
        assert!(
            result.items.iter().all(|i| i.error.is_none()),
            "{:?}",
            result.items
        );
        assert_eq!(result.items.len(), expected.len());
        for (item, (format, _hit_at, size, carve_at)) in result.items.iter().zip(&expected) {
            assert!(
                item.error.is_none(),
                "{format}: {}",
                item.error.as_deref().unwrap_or("")
            );
            assert_eq!(item.bytes, *size, "{format}");
            let bytes = std::fs::read(&item.path).expect("read extracted");
            assert_eq!(bytes.len() as u64, *size, "{format}");
            assert_eq!(
                bytes.as_slice(),
                &payload[*carve_at as usize..(*carve_at + *size) as usize],
                "{format}: extracted bytes differ"
            );
        }
    }

    #[test]
    fn a_dds_carves_its_mip_chain_at_the_real_block_sizes() {
        let dds_bytes = |flags: u32,
                         width: u32,
                         height: u32,
                         mips: u32,
                         pf_flags: u32,
                         fourcc: &[u8; 4],
                         rgb_bits: u32| {
            let mut v = Vec::new();
            v.extend_from_slice(b"DDS ");
            v.extend_from_slice(&124u32.to_le_bytes());
            v.extend_from_slice(&flags.to_le_bytes());
            v.extend_from_slice(&height.to_le_bytes());
            v.extend_from_slice(&width.to_le_bytes());
            v.extend_from_slice(&0u32.to_le_bytes());
            v.extend_from_slice(&0u32.to_le_bytes());
            v.extend_from_slice(&mips.to_le_bytes());
            v.extend(std::iter::repeat_n(0u8, 44));
            v.extend_from_slice(&32u32.to_le_bytes());
            v.extend_from_slice(&pf_flags.to_le_bytes());
            v.extend_from_slice(fourcc);
            v.extend_from_slice(&rgb_bits.to_le_bytes());
            v.extend(std::iter::repeat_n(0u8, 36));
            v
        };
        let carve = |bytes: &[u8]| {
            let d = Detect {
                data: bytes,
                hit: 0,
                max_size: 1024 * 1024,
            };
            dds(&d)
        };
        const CAPS: u32 = 0x1007;
        const MIPS: u32 = 0x2_0000;
        const FOURCC: u32 = 4;
        // 8x4 DXT5, 3 levels: (2x1)+(1x1)+(1x1) blocks of 16 bytes = 64 past the header.
        let compressed = dds_bytes(CAPS | MIPS, 8, 4, 3, FOURCC, b"DXT5", 0);
        assert_eq!(carve(&compressed), vec![CarveHit::at(0, 128 + 64)]);
        // DXT1: 8 bytes a block — 16x8 two levels: (4x2)+(2x1) blocks = 10 * 8 = 80.
        let dxt1 = dds_bytes(CAPS | MIPS, 16, 8, 2, FOURCC, b"DXT1", 0);
        assert_eq!(carve(&dxt1), vec![CarveHit::at(0, 128 + 80)]);
        // No mip flag: single level.
        let no_flag = dds_bytes(CAPS, 16, 8, 5, FOURCC, b"DXT1", 0);
        assert_eq!(carve(&no_flag), vec![CarveHit::at(0, 128 + 8 * 8)]);
        // Uncompressed 32-bit RGB: 4 bytes a pixel.
        let raw = dds_bytes(CAPS, 4, 4, 0, 0x40, &[0; 4], 32);
        assert_eq!(carve(&raw), vec![CarveHit::at(0, 128 + 4 * 4 * 4)]);
        // DX10 BC7 (DXGI_FORMAT 98), 8x8, 1 mip = 4 blocks * 16 = 64 + 148 header.
        let mut dx10 = dds_bytes(CAPS, 8, 8, 1, FOURCC, b"DX10", 0);
        dx10.extend_from_slice(&98u32.to_le_bytes()); // DXGI_FORMAT_BC7_UNORM
        dx10.extend_from_slice(&3u32.to_le_bytes()); // D3D10_RESOURCE_DIMENSION_TEXTURE2D
        dx10.extend_from_slice(&0u32.to_le_bytes()); // miscFlag
        dx10.extend_from_slice(&1u32.to_le_bytes()); // arraySize
        dx10.extend_from_slice(&0u32.to_le_bytes()); // miscFlags2
        assert_eq!(carve(&dx10), vec![CarveHit::at(0, 148 + 64)]);
    }

    #[test]
    fn extractor_code_parity_formats_carve_and_verify() {
        // 1. Placeable WMF (Aldus 0x9AC6CDD7 + XOR checksum + standard WMF)
        let mut pwmf = Vec::new();
        pwmf.extend_from_slice(&0x9AC6_CDD7u32.to_le_bytes());
        pwmf.extend_from_slice(&[0u8; 16]);
        let mut xor = 0u16;
        for i in 0..10 {
            xor ^= u16::from_le_bytes([pwmf[i * 2], pwmf[i * 2 + 1]]);
        }
        pwmf.extend_from_slice(&xor.to_le_bytes());
        pwmf.extend_from_slice(&[1, 0]); // type
        pwmf.extend_from_slice(&9u16.to_le_bytes()); // header size words
        pwmf.extend_from_slice(&0x300u16.to_le_bytes()); // version 3.00
        pwmf.extend_from_slice(&12u32.to_le_bytes()); // mtSize = 12 words (24 bytes)
        pwmf.extend_from_slice(&0u16.to_le_bytes()); // mtNoObjects
        pwmf.extend_from_slice(&3u32.to_le_bytes()); // mtMaxRecord
        pwmf.extend_from_slice(&0u16.to_le_bytes()); // mtNoParameters
        pwmf.extend_from_slice(&3u32.to_le_bytes()); // EOF record (3 words)
        pwmf.extend_from_slice(&0u16.to_le_bytes());
        let (entries, _, _) = scan_payload(&pwmf, &["wmf".to_string()]);
        assert_eq!(entries.len(), 1, "pwmf: {entries:?}");
        assert_eq!(entries[0].size, 46);
        assert!(entries[0].verified);

        // 2. BMP RLE8 (compression == 1)
        let mut rle_bmp = Vec::new();
        rle_bmp.extend_from_slice(b"BM");
        rle_bmp.extend_from_slice(&94u32.to_le_bytes()); // bfSize = 54 + 40
        rle_bmp.extend_from_slice(&0u32.to_le_bytes()); // reserved
        rle_bmp.extend_from_slice(&54u32.to_le_bytes()); // offbits
        rle_bmp.extend_from_slice(&40u32.to_le_bytes()); // biSize
        rle_bmp.extend_from_slice(&8u32.to_le_bytes()); // width
        rle_bmp.extend_from_slice(&8i32.to_le_bytes()); // height
        rle_bmp.extend_from_slice(&1u16.to_le_bytes()); // planes
        rle_bmp.extend_from_slice(&8u16.to_le_bytes()); // 8bpp
        rle_bmp.extend_from_slice(&1u32.to_le_bytes()); // BI_RLE8
        rle_bmp.extend_from_slice(&40u32.to_le_bytes()); // sizeImage
        rle_bmp.extend_from_slice(&[0u8; 16]);
        rle_bmp.extend_from_slice(&[0x11u8; 40]);
        let (entries, _, _) = scan_payload(&rle_bmp, &["bmp".to_string()]);
        assert_eq!(entries.len(), 1, "rle bmp: {entries:?}");
        assert_eq!(entries[0].size, 94);
        assert!(entries[0].verified);

        // 3. OOXML DOCX (ZIP with word/document.xml in central directory)
        let mut docx = Vec::new();
        let name = b"word/document.xml";
        docx.extend_from_slice(b"PK\x03\x04");
        docx.extend_from_slice(&20u16.to_le_bytes());
        docx.extend_from_slice(&[0u8; 20]);
        docx.extend_from_slice(&4u32.to_le_bytes());
        docx.extend_from_slice(&4u32.to_le_bytes());
        docx.extend_from_slice(&(name.len() as u16).to_le_bytes());
        docx.extend_from_slice(&0u16.to_le_bytes());
        docx.extend_from_slice(name);
        docx.extend_from_slice(b"data");
        let cd_off = docx.len() as u32;
        docx.extend_from_slice(b"PK\x01\x02");
        docx.extend_from_slice(&[20, 0, 20, 0]);
        docx.extend_from_slice(&[0u8; 12]);
        docx.extend_from_slice(&4u32.to_le_bytes());
        docx.extend_from_slice(&4u32.to_le_bytes());
        docx.extend_from_slice(&(name.len() as u16).to_le_bytes());
        docx.extend_from_slice(&[0u8; 14]);
        docx.extend_from_slice(&0u32.to_le_bytes());
        docx.extend_from_slice(name);
        let cd_size = docx.len() as u32 - cd_off;
        docx.extend_from_slice(b"PK\x05\x06");
        docx.extend_from_slice(&[0u8; 4]);
        docx.extend_from_slice(&1u16.to_le_bytes());
        docx.extend_from_slice(&1u16.to_le_bytes());
        docx.extend_from_slice(&cd_size.to_le_bytes());
        docx.extend_from_slice(&cd_off.to_le_bytes());
        docx.extend_from_slice(&0u16.to_le_bytes());
        let (entries, _, _) = scan_payload(&docx, &["docx".to_string()]);
        assert_eq!(entries.len(), 1, "docx: {entries:?}");
        assert_eq!(entries[0].format, "docx");
        assert_eq!(entries[0].tag, "doc");
        assert_eq!(entries[0].size, docx.len() as u64);
        assert!(entries[0].verified);

        // 4. OLE2 DOC (CFBF header + FAT sector + directory with "WordDocument")
        let mut doc = vec![0u8; 512 * 3]; // header + FAT (sec 0) + DIR (sec 1)
        doc[0..8].copy_from_slice(b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1");
        doc[28..30].copy_from_slice(&0xFFFEu16.to_le_bytes());
        doc[30..32].copy_from_slice(&9u16.to_le_bytes()); // 512B sectors
        doc[44..48].copy_from_slice(&1u32.to_le_bytes()); // 1 FAT sector
        doc[48..52].copy_from_slice(&1u32.to_le_bytes()); // first dir sector = 1
        doc[76..80].copy_from_slice(&0u32.to_le_bytes()); // DIFAT[0] = sector 0
        for i in 1..109 {
            doc[76 + i * 4..80 + i * 4].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        }
        // FAT sector (offset 512): sector 0 = FATSECT, sector 1 = ENDOFCHAIN, rest = FREESECT
        doc[512..516].copy_from_slice(&0xFFFF_FFFDu32.to_le_bytes());
        doc[516..520].copy_from_slice(&0xFFFF_FFFEu32.to_le_bytes());
        for i in 2..128 {
            doc[512 + i * 4..516 + i * 4].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        }
        // Directory sector (offset 1024): entry 0 = "WordDocument" in UTF-16LE
        let wd: Vec<u8> = "WordDocument\0"
            .encode_utf16()
            .flat_map(|c| c.to_le_bytes())
            .collect();
        doc[1024..1024 + wd.len()].copy_from_slice(&wd);
        doc[1024 + 64..1024 + 66].copy_from_slice(&(wd.len() as u16).to_le_bytes());
        let (entries, _, _) = scan_payload(&doc, &["doc".to_string()]);
        assert_eq!(entries.len(), 1, "ole2 doc: {entries:?}");
        assert_eq!(entries[0].format, "doc");
        assert_eq!(entries[0].size, 1536);

        // 5. EPS, DWG (AC1018), CDXA DAT, MPG (2 packs + end code)
        let eps = b"%!PS-Adobe-3.0 EPSF-3.0\n%%BoundingBox: 0 0 10 10\n%%EOF\n";
        let (entries, _, _) = scan_payload(eps, &["eps".to_string()]);
        assert_eq!(entries.len(), 1, "eps: {entries:?}");
        assert_eq!(entries[0].size, eps.len() as u64);
        assert!(entries[0].verified);

        let mut dwg_buf = vec![0u8; 256];
        dwg_buf[0..6].copy_from_slice(b"AC1018");
        let encoded_len = (256u32 + 236) ^ 0x1F25_3809;
        dwg_buf[172..176].copy_from_slice(&encoded_len.to_le_bytes());
        let (entries, _, _) = scan_payload(&dwg_buf, &["dwg".to_string()]);
        assert_eq!(entries.len(), 1, "dwg: {entries:?}");
        assert_eq!(entries[0].size, 256);

        let mut dat = Vec::new();
        dat.extend_from_slice(b"RIFF");
        dat.extend_from_slice(&44u32.to_le_bytes());
        dat.extend_from_slice(b"CDXAfmt ");
        dat.extend_from_slice(&[0u8; 36]);
        let (entries, _, _) = scan_payload(&dat, &["dat".to_string()]);
        assert_eq!(entries.len(), 1, "dat: {entries:?}");
        assert_eq!(entries[0].size, 52);

        let mut mpg_buf = vec![0u8; 4096 + 4];
        mpg_buf[0..5].copy_from_slice(&[0x00, 0x00, 0x01, 0xBA, 0x44]);
        mpg_buf[2048..2053].copy_from_slice(&[0x00, 0x00, 0x01, 0xBA, 0x44]);
        mpg_buf[4096..4100].copy_from_slice(&[0x00, 0x00, 0x01, 0xB9]);
        let (entries, _, _) = scan_payload(&mpg_buf, &["mpg".to_string()]);
        assert_eq!(entries.len(), 1, "mpg: {entries:?}");
        assert_eq!(entries[0].size, 4100);
    }
}
