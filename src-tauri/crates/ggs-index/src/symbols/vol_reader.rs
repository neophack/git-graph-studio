//! Native 9-volume reader and query engine (Area 5): unlocks the on-disk
//! `project.ggs_*` volumes for runtime queries instead of leaving them write-only.
//!
//! Capabilities:
//! - **Bloom signature prefiltering** (`.ggs_xc`, `.ggs_xr`, `.ggs_xf`): O(files) bit-pair
//!   testing using [`projvol_sig::sig_pair`] to prune candidate files before touching
//!   source files on disk. `.ggs_xc` strips comments, strings, and `#if` directives so
//!   `Find References` / `refsTo` skips files that only mention a symbol in prose.
//!   `.ggs_xf` indexes camel/snake word parts (length >= 3) for fuzzy sub-word file
//!   prefiltering.
//! - **Paged B-tree prefix search** (`.ggs_xab`/`.ggs_xad` and `.ggs_xsb`/`.ggs_xsd`):
//!   binary-searches the 40-byte page directory and reads only the matching 4 KiB leaf
//!   pages from disk, returning matching `project.ggs_sym` slot indices without scanning
//!   every symbol.
//! - **Structured `SymSlot` metric extraction** (`project.ggs_sym` live prefix): decodes
//!   `raw108` (effective body lines, goto count, control-flow complexity) and `name_tag`
//!   (language id + parameter count) directly from the 180-byte symbol records.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::UNIX_EPOCH;

use serde::Serialize;

use crate::symbols::projvol::{
    self, IndexRecord, SymSlot, VolumeHeader, XdirVolume, HEADER_BLOCK_SIZE, INDEX_PAGE_SIZE,
    INDEX_RECS_PER_PAGE, INDEX_REC_SIZE, MAGIC_SYM, MAGIC_XVOL, SYM_NAME_MAX, SYM_REC_SIZE,
    XVOL_REC_SIZE,
};
use crate::symbols::projvol_indexgen::fold;
use crate::symbols::projvol_sig::{sig_pair, SIG_HALF_A_AT, SIG_HALF_B_AT};
use crate::symbols::store::{
    PROJECT_VOL_FILES, SYM_VOL_FILE, XAB_VOL_FILE, XAD_VOL_FILE, XC_VOL_FILE, XF_VOL_FILE,
    XM_VOL_FILE, XR_VOL_FILE, XSB_VOL_FILE, XSD_VOL_FILE,
};

/// Decoded complexity & signature metrics carried natively in a `project.ggs_sym`
/// 180-byte `SymSlot` (`raw108` + `name_tag`).
#[derive(Serialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SymSlotMetrics {
    /// Effective non-blank, non-preprocessor body lines (`raw108 >> 16`).
    pub effective_lines: u32,
    /// Weighted control-flow count (`if`/`for`/`while`/`do`/`case`/`default`, `raw108 & 0xFF`).
    pub control_flow: u32,
    /// Whole-word `goto` count (`((raw108 >> 8) & 0xFF) / 4`).
    pub goto_count: u32,
    /// Language id (`name_tag >> 8`).
    pub lang_id: u32,
    /// Parameter count (`name_tag & 0xFF`; 255 denotes C varargs `...`).
    pub param_count: u32,
}

impl SymSlotMetrics {
    pub fn from_slot(slot: &SymSlot) -> Self {
        Self {
            effective_lines: slot.raw108 >> 16,
            control_flow: slot.raw108 & 0xFF,
            goto_count: ((slot.raw108 >> 8) & 0xFF) / 4,
            lang_id: slot.name_tag >> 8,
            param_count: slot.name_tag & 0xFF,
        }
    }
}

/// Summary of the 9 `project.ggs_*` volume files on disk for a root.
#[derive(Serialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct VolumeStats {
    pub present: bool,
    pub total_bytes: u64,
    pub sym_records: u32,
    pub sig_files: u32,
    pub xab_pages: u32,
    pub xsb_pages: u32,
    pub xm_entries: u32,
}

/// Test whether a 2024-byte x-volume record has both bits of `pair` set.
#[inline]
fn sig_matches_pair(rec: &[u8], pair: u32) -> bool {
    if rec.len() < XVOL_REC_SIZE {
        return false;
    }
    let lo = (pair & 0xFFFF) as usize;
    let hi = (pair >> 16) as usize;
    let bit_a = (rec[SIG_HALF_A_AT + (lo >> 3)] & (1u8 << (lo & 7))) != 0;
    let bit_b = (rec[SIG_HALF_B_AT + (hi >> 3)] & (1u8 << (hi & 7))) != 0;
    bit_a && bit_b
}

/// Pre-indexed x-volume (`project.ggs_xc` / `.ggs_xr` / `.ggs_xf`) held in memory:
/// maps `file_id -> byte offset` in O(1) so candidate-fid filtering avoids scanning
/// the entire volume or allocating intermediate record vectors.
struct IndexedXvol {
    bytes: Vec<u8>,
    record_count: usize,
    live_count: usize,
    fid_to_offset: Vec<u32>,
}

impl IndexedXvol {
    fn parse(bytes: Vec<u8>) -> Option<Self> {
        let header = VolumeHeader::parse_block(bytes.get(..HEADER_BLOCK_SIZE)?)?;
        if header.magic != MAGIC_XVOL || header.rec_size as usize != XVOL_REC_SIZE {
            return None;
        }
        let record_count = header.count as usize;
        let body = bytes.get(HEADER_BLOCK_SIZE..)?;
        if body.len() < record_count.checked_mul(XVOL_REC_SIZE)? {
            return None;
        }
        let mut live_count = 0usize;
        let mut max_fid = 0usize;
        for i in 0..record_count {
            let rec = &body[i * XVOL_REC_SIZE..(i + 1) * XVOL_REC_SIZE];
            if !projvol::slot_is_live(rec) {
                continue;
            }
            let fid = u32::from_le_bytes(rec[8..12].try_into().ok()?) as usize;
            live_count += 1;
            if fid > max_fid {
                max_fid = fid;
            }
        }
        let mut fid_to_offset = if live_count > 0 {
            vec![u32::MAX; max_fid.saturating_add(1)]
        } else {
            Vec::new()
        };
        for i in 0..record_count {
            let off = HEADER_BLOCK_SIZE + i * XVOL_REC_SIZE;
            let rec = &bytes[off..off + XVOL_REC_SIZE];
            if !projvol::slot_is_live(rec) {
                continue;
            }
            let fid = u32::from_le_bytes(rec[8..12].try_into().ok()?) as usize;
            if let Some(slot) = fid_to_offset.get_mut(fid) {
                *slot = off as u32;
            }
        }
        Some(Self {
            bytes,
            record_count,
            live_count,
            fid_to_offset,
        })
    }

    #[inline]
    fn record_for_fid(&self, fid: u32) -> Option<&[u8]> {
        let off = *self.fid_to_offset.get(fid as usize)?;
        if off == u32::MAX {
            return None;
        }
        let start = off as usize;
        self.bytes.get(start..start + XVOL_REC_SIZE)
    }

    #[inline]
    fn for_each_live(&self, mut f: impl FnMut(u32, &[u8])) {
        let body = &self.bytes[HEADER_BLOCK_SIZE..];
        for i in 0..self.record_count {
            let rec = &body[i * XVOL_REC_SIZE..(i + 1) * XVOL_REC_SIZE];
            if !projvol::slot_is_live(rec) {
                continue;
            }
            let fid = u32::from_le_bytes([rec[8], rec[9], rec[10], rec[11]]);
            f(fid, rec);
        }
    }
}

/// On-demand Bloom signature prefilter backed by `.ggs_xc` (code-only), `.ggs_xr` (full
/// text), and `.ggs_xf` (word parts >= 3).
pub struct VolumeSigReader {
    dir: PathBuf,
}

type FileStamp = (u64, u128);

struct CachedXvol {
    stamp: FileStamp,
    vol: Arc<IndexedXvol>,
}

const XVOL_CACHE_MAX_ENTRIES: usize = 16;

fn file_stamp(path: &Path) -> Option<FileStamp> {
    let meta = fs::metadata(path).ok()?;
    let modified = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    Some((meta.len(), modified))
}

fn read_xvol_indexed_cached(path: &Path) -> Option<Arc<IndexedXvol>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, CachedXvol>>> = OnceLock::new();
    let stamp = file_stamp(path)?;
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(guard) = cache.lock() {
        if let Some(entry) = guard.get(path) {
            if entry.stamp == stamp {
                return Some(Arc::clone(&entry.vol));
            }
        }
    }
    let bytes = fs::read(path).ok()?;
    let vol = Arc::new(IndexedXvol::parse(bytes)?);
    if let Ok(mut guard) = cache.lock() {
        if guard.len() >= XVOL_CACHE_MAX_ENTRIES && !guard.contains_key(path) {
            guard.clear();
        }
        guard.insert(
            path.to_path_buf(),
            CachedXvol {
                stamp,
                vol: Arc::clone(&vol),
            },
        );
    }
    Some(vol)
}

impl VolumeSigReader {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    /// Return the subset of `files` (indexed by `file_id`) whose `.ggs_xc` code-only
    /// Bloom signature matches `word`. Returns `None` if `.ggs_xc` is missing/corrupt or
    /// `word` cannot be hashed by `sig_pair` (e.g. 1-char name or non-ASCII), signaling
    /// callers to fall back to the unfiltered list.
    pub fn filter_files_xc(&self, word: &str, files: &[String]) -> Option<Vec<String>> {
        self.filter_volume(XC_VOL_FILE, word, files)
    }

    /// Filter a known list of candidate `file_id`s against `.ggs_xc` in O(|candidate_fids|)
    /// without cloning the workspace's full file list or scanning unrelated records.
    pub fn filter_candidate_fids_xc<'a>(
        &self,
        word: &str,
        expected_files: usize,
        candidate_fids: &[u32],
        path_of: impl Fn(usize) -> Option<&'a str>,
    ) -> Option<Vec<u32>> {
        let pair = sig_pair(word.as_bytes())?;
        let vol = read_xvol_indexed_cached(&self.dir.join(XC_VOL_FILE))?;
        if vol.live_count != expected_files {
            return None;
        }
        let tables = super::projvol_sig::builtin_tables();
        let token_bytes = word.as_bytes();
        let mut hits = Vec::with_capacity(candidate_fids.len());
        for &fid in candidate_fids {
            let Some(path) = path_of(fid as usize) else {
                continue;
            };
            let excluded = tables.xc_for_path(path.as_bytes()).contains(token_bytes);
            if excluded
                || vol
                    .record_for_fid(fid)
                    .is_some_and(|rec| sig_matches_pair(rec, pair))
            {
                hits.push(fid);
            }
        }
        Some(hits)
    }

    /// Return the subset of `files` whose `.ggs_xr` full-text Bloom signature matches `word`.
    pub fn filter_files_xr(&self, word: &str, files: &[String]) -> Option<Vec<String>> {
        self.filter_volume(XR_VOL_FILE, word, files)
    }

    /// Return the subset of `files` whose `.ggs_xf` camel/snake word-part signature
    /// matches `part` (must be >= 3 ASCII word chars).
    pub fn filter_files_xf(&self, part: &str, files: &[String]) -> Option<Vec<String>> {
        if part.len() < 3 {
            return None;
        }
        self.filter_volume(XF_VOL_FILE, part, files)
    }

    fn filter_volume(&self, filename: &str, token: &str, files: &[String]) -> Option<Vec<String>> {
        let pair = sig_pair(token.as_bytes())?;
        let vol = read_xvol_indexed_cached(&self.dir.join(filename))?;
        // Reject stale signature volumes whose file count no longer matches the live store.
        if vol.live_count != files.len() {
            return None;
        }
        let tables = super::projvol_sig::builtin_tables();
        let is_xc = filename == XC_VOL_FILE;
        let token_bytes = token.as_bytes();
        let mut hits = Vec::new();
        vol.for_each_live(|fid, rec| {
            if let Some(path) = files.get(fid as usize) {
                // Stop-words omitted by `build_xc_record` / `build_xr_record` never set
                // bits in this file's bloom signature; conservatively keep the file so
                // Find References never drops valid hits for identifiers like `print`/`get`.
                let excluded = if is_xc {
                    tables.xc_for_path(path.as_bytes()).contains(token_bytes)
                } else {
                    tables.xr_xf_for_path(path.as_bytes()).contains(token_bytes)
                };
                if excluded || sig_matches_pair(rec, pair) {
                    hits.push(path.clone());
                }
            }
        });
        hits.sort();
        hits.dedup();
        Some(hits)
    }
}

/// Reusable in-memory `.ggs_xc` Bloom signature cache for multi-symbol queries: loads
/// `project.ggs_xc` once (sharing the process-wide `IndexedXvol` cache) and supports both
/// O(1)-per-`file_id` membership tests and full-volume filtering.
pub struct XcBloomCache {
    vol: Arc<IndexedXvol>,
    file_count: usize,
}

impl XcBloomCache {
    /// Load `project.ggs_xc` if present, valid, and matching `expected_files`.
    pub fn load(dir: &Path, expected_files: usize) -> Option<Self> {
        let vol = read_xvol_indexed_cached(&dir.join(XC_VOL_FILE))?;
        if vol.live_count != expected_files {
            return None;
        }
        Some(Self {
            vol,
            file_count: expected_files,
        })
    }

    /// O(1) Bloom test for a single `(fid, path)` using a precomputed `sig_pair` hash.
    /// Conservatively returns `true` when `token_bytes` is a stop-word for `path`'s
    /// extension.
    #[inline]
    pub fn matches_fid_prehashed(
        &self,
        fid: u32,
        pair: u32,
        token_bytes: &[u8],
        path: &str,
    ) -> bool {
        let tables = super::projvol_sig::builtin_tables();
        if tables.xc_for_path(path.as_bytes()).contains(token_bytes) {
            return true;
        }
        self.vol
            .record_for_fid(fid)
            .is_some_and(|rec| sig_matches_pair(rec, pair))
    }

    /// O(1) Bloom test for a single `(fid, path)` against `word`. Returns `None` when
    /// `word` cannot be hashed by `sig_pair`.
    #[inline]
    pub fn matches_fid(&self, fid: u32, word: &str, path: &str) -> Option<bool> {
        let pair = sig_pair(word.as_bytes())?;
        Some(self.matches_fid_prehashed(fid, pair, word.as_bytes(), path))
    }

    /// Filter a known slice of candidate `file_id`s in O(|candidate_fids|) without
    /// scanning the rest of the volume. Returns `None` if `word` cannot be hashed.
    pub fn filter_fids<'a>(
        &self,
        word: &str,
        candidate_fids: &[u32],
        path_of: impl Fn(usize) -> Option<&'a str>,
    ) -> Option<Vec<u32>> {
        let pair = sig_pair(word.as_bytes())?;
        let token_bytes = word.as_bytes();
        let mut hits = Vec::with_capacity(candidate_fids.len());
        for &fid in candidate_fids {
            if let Some(path) = path_of(fid as usize) {
                if self.matches_fid_prehashed(fid, pair, token_bytes, path) {
                    hits.push(fid);
                }
            }
        }
        Some(hits)
    }

    /// Filter `files` (indexed by `file_id`) to those whose `.ggs_xc` code-only Bloom
    /// signature matches `word` (conservatively keeping files where `word` is an `.ggs_xc`
    /// stop-word for that file's extension). Returns `None` if `word` cannot be hashed.
    pub fn filter_files(&self, word: &str, files: &[String]) -> Option<Vec<String>> {
        if files.len() != self.file_count {
            return None;
        }
        let pair = sig_pair(word.as_bytes())?;
        let tables = super::projvol_sig::builtin_tables();
        let token_bytes = word.as_bytes();
        let mut hits = Vec::new();
        self.vol.for_each_live(|fid, rec| {
            if let Some(path) = files.get(fid as usize) {
                let excluded = tables.xc_for_path(path.as_bytes()).contains(token_bytes);
                if excluded || sig_matches_pair(rec, pair) {
                    hits.push(path.clone());
                }
            }
        });
        hits.sort();
        hits.dedup();
        Some(hits)
    }
}

/// Cached live prefix of `project.ggs_sym` (slots `0..header.count`, skipping trailer)
/// with a compact CSR index `file_id -> &[live_slot_index]` for O(slots_in_file) lookups.
struct SymLiveCache {
    count: usize,
    body: Vec<u8>,
    file_offsets: Vec<u32>,
    slot_indices: Vec<u32>,
}

impl SymLiveCache {
    fn load(path: &Path) -> Option<Self> {
        let mut file = File::open(path).ok()?;
        let file_len = file.metadata().ok()?.len() as usize;
        let mut hdr = [0u8; HEADER_BLOCK_SIZE];
        file.read_exact(&mut hdr).ok()?;
        let header = VolumeHeader::parse_block(&hdr)?;
        if header.magic != MAGIC_SYM || header.rec_size as usize != SYM_REC_SIZE {
            return None;
        }
        let count = header.count as usize;
        let live_bytes = count.checked_mul(SYM_REC_SIZE)?;
        if file_len < HEADER_BLOCK_SIZE.checked_add(live_bytes)? {
            return None;
        }
        let mut body = vec![0u8; live_bytes];
        file.read_exact(&mut body).ok()?;

        // Pass 1: count live slots per file_id and find max file_id.
        let mut max_fid = 0usize;
        let mut live_total = 0usize;
        for i in 0..count {
            let slot = &body[i * SYM_REC_SIZE..(i + 1) * SYM_REC_SIZE];
            if !projvol::slot_is_live(slot) {
                continue;
            }
            let fid = slot_u32(slot, 132) as usize;
            if fid > max_fid {
                max_fid = fid;
            }
            live_total += 1;
        }
        if live_total == 0 {
            return Some(Self {
                count,
                body,
                file_offsets: Vec::new(),
                slot_indices: Vec::new(),
            });
        }
        let num_files = max_fid.saturating_add(1);
        let mut counts = vec![0u32; num_files];
        for i in 0..count {
            let slot = &body[i * SYM_REC_SIZE..(i + 1) * SYM_REC_SIZE];
            if !projvol::slot_is_live(slot) {
                continue;
            }
            counts[slot_u32(slot, 132) as usize] += 1;
        }
        let mut file_offsets = Vec::with_capacity(num_files + 1);
        let mut acc = 0u32;
        for &c in &counts {
            file_offsets.push(acc);
            acc = acc.saturating_add(c);
        }
        file_offsets.push(acc);
        let mut cursors = file_offsets[..num_files].to_vec();
        let mut slot_indices = vec![0u32; acc as usize];
        for i in 0..count {
            let slot = &body[i * SYM_REC_SIZE..(i + 1) * SYM_REC_SIZE];
            if !projvol::slot_is_live(slot) {
                continue;
            }
            let fid = slot_u32(slot, 132) as usize;
            let pos = cursors[fid] as usize;
            slot_indices[pos] = i as u32;
            cursors[fid] += 1;
        }
        Some(Self {
            count,
            body,
            file_offsets,
            slot_indices,
        })
    }

    #[inline]
    fn slots_for_file(&self, file_id: u32) -> &[u32] {
        let fid = file_id as usize;
        if fid + 1 >= self.file_offsets.len() {
            return &[];
        }
        let start = self.file_offsets[fid] as usize;
        let end = self.file_offsets[fid + 1] as usize;
        &self.slot_indices[start..end]
    }

    #[inline]
    fn slot_bytes(&self, slot_idx: usize) -> &[u8] {
        &self.body[slot_idx * SYM_REC_SIZE..(slot_idx + 1) * SYM_REC_SIZE]
    }
}

struct CachedSymLive {
    stamp: FileStamp,
    sym: Arc<SymLiveCache>,
}

const SYM_CACHE_MAX_ENTRIES: usize = 4;

fn read_sym_live_cached(dir: &Path) -> Option<Arc<SymLiveCache>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, CachedSymLive>>> = OnceLock::new();
    let path = dir.join(SYM_VOL_FILE);
    let stamp = file_stamp(&path)?;
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(guard) = cache.lock() {
        if let Some(entry) = guard.get(&path) {
            if entry.stamp == stamp {
                return Some(Arc::clone(&entry.sym));
            }
        }
    }
    let sym = Arc::new(SymLiveCache::load(&path)?);
    if let Ok(mut guard) = cache.lock() {
        if guard.len() >= SYM_CACHE_MAX_ENTRIES && !guard.contains_key(&path) {
            guard.clear();
        }
        guard.insert(
            path,
            CachedSymLive {
                stamp,
                sym: Arc::clone(&sym),
            },
        );
    }
    Some(sym)
}

/// Zero-allocation raw-offset readers for the 180-byte `SymSlot` binary layout:
/// +0..4 live sentinel, +4 name_len (<= 79), +5..5+len name, +84..88 line0,
/// +108..112 raw108, +132..136 file_id, +144..148 name_tag.
#[inline]
fn slot_u32(slot: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([slot[off], slot[off + 1], slot[off + 2], slot[off + 3]])
}

#[inline]
fn slot_name_bytes(slot: &[u8]) -> Option<&[u8]> {
    let len = slot[4] as usize;
    if len > SYM_NAME_MAX {
        return None;
    }
    Some(&slot[5..5 + len])
}

#[inline]
fn metrics_from_raw(raw108: u32, name_tag: u32) -> SymSlotMetrics {
    SymSlotMetrics {
        effective_lines: raw108 >> 16,
        control_flow: raw108 & 0xFF,
        goto_count: ((raw108 >> 8) & 0xFF) / 4,
        lang_id: name_tag >> 8,
        param_count: name_tag & 0xFF,
    }
}

/// Look up a single symbol's native `SymSlotMetrics` directly from the cached
/// `project.ggs_sym` CSR index in O(slots_in_file) without allocating a map.
pub fn read_single_sym_slot_metrics(
    dir: &Path,
    file_id: u32,
    line0: u32,
    name: &str,
) -> Option<SymSlotMetrics> {
    let sym = read_sym_live_cached(dir)?;
    let name_bytes = name.as_bytes();
    let mut fallback: Option<SymSlotMetrics> = None;
    for &idx in sym.slots_for_file(file_id) {
        let slot = sym.slot_bytes(idx as usize);
        let Some(sname) = slot_name_bytes(slot) else {
            continue;
        };
        if sname != name_bytes {
            continue;
        }
        let raw108 = slot_u32(slot, 108);
        let name_tag = slot_u32(slot, 144);
        if raw108 == 0 && name_tag == 0 {
            continue;
        }
        let metrics = metrics_from_raw(raw108, name_tag);
        if slot_u32(slot, 84) == line0 {
            return Some(metrics);
        }
        if fallback.is_none() {
            fallback = Some(metrics);
        }
    }
    fallback
}

/// Compare a 4-byte folded key lexicographically against a folded prefix (length <= 4).
fn cmp_key_to_prefix(key: &[u8; 4], prefix_folded: &[u8]) -> std::cmp::Ordering {
    let n = prefix_folded.len().min(4);
    for i in 0..n {
        let kb = key[i] | 0x20;
        let pb = prefix_folded[i];
        if kb != pb {
            return kb.cmp(&pb);
        }
    }
    std::cmp::Ordering::Equal
}

struct CachedXdir {
    stamp: FileStamp,
    xdir: Arc<XdirVolume>,
}

const XDIR_CACHE_MAX_ENTRIES: usize = 16;

fn read_xdir_cached(path: &Path) -> Option<Arc<XdirVolume>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, CachedXdir>>> = OnceLock::new();
    let stamp = file_stamp(path)?;
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(guard) = cache.lock() {
        if let Some(entry) = guard.get(path) {
            if entry.stamp == stamp {
                return Some(Arc::clone(&entry.xdir));
            }
        }
    }
    let dir_bytes = fs::read(path).ok()?;
    let xdir = Arc::new(XdirVolume::parse(&dir_bytes)?);
    if let Ok(mut guard) = cache.lock() {
        if guard.len() >= XDIR_CACHE_MAX_ENTRIES && !guard.contains_key(path) {
            guard.clear();
        }
        guard.insert(
            path.to_path_buf(),
            CachedXdir {
                stamp,
                xdir: Arc::clone(&xdir),
            },
        );
    }
    Some(xdir)
}

/// Paged B-tree reader over `.ggs_xab`/`.ggs_xad` (camel word-part index) and
/// `.ggs_xsb`/`.ggs_xsd` (symbol-name index). Reads only the 4 KiB leaf pages whose
/// key range overlaps the requested prefix.
pub struct PagedIndexReader {
    dir: PathBuf,
}

impl PagedIndexReader {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    /// Look up symbol slot indices in `.ggs_xab` matching a camel/snake word prefix.
    pub fn search_xab_prefix(&self, prefix: &str, limit: usize) -> Option<Vec<u16>> {
        self.search_paged(XAB_VOL_FILE, XAD_VOL_FILE, prefix, limit)
    }

    /// Look up symbol slot indices in `.ggs_xsb` matching a symbol/container prefix.
    pub fn search_xsb_prefix(&self, prefix: &str, limit: usize) -> Option<Vec<u16>> {
        self.search_paged(XSB_VOL_FILE, XSD_VOL_FILE, prefix, limit)
    }

    fn search_paged(
        &self,
        vol_name: &str,
        dir_name: &str,
        prefix: &str,
        limit: usize,
    ) -> Option<Vec<u16>> {
        if prefix.is_empty() || limit == 0 {
            return Some(Vec::new());
        }
        let xdir = read_xdir_cached(&self.dir.join(dir_name))?;
        if xdir.entries.is_empty() {
            return Some(Vec::new());
        }
        let pref = fold(&prefix.as_bytes()[..prefix.len().min(4)]);
        // Binary search for the first page whose anchor key >= prefix (minus 1 because
        // matching keys may start inside the preceding page).
        let first_ge = xdir
            .entries
            .partition_point(|e| cmp_key_to_prefix(&e.record.key, &pref) == std::cmp::Ordering::Less);
        let start_page = first_ge.saturating_sub(1);

        let mut file = File::open(self.dir.join(vol_name)).ok()?;
        let mut page_buf = [0u8; INDEX_PAGE_SIZE];
        let mut slots = Vec::new();
        let mut seen = std::collections::HashSet::new();

        for entry in &xdir.entries[start_page..] {
            // Stop as soon as a page's anchor is strictly greater than our prefix.
            if cmp_key_to_prefix(&entry.record.key, &pref) == std::cmp::Ordering::Greater {
                break;
            }
            file.seek(SeekFrom::Start(entry.file_offset as u64)).ok()?;
            file.read_exact(&mut page_buf).ok()?;
            let valid = (entry.bucket as usize).min(INDEX_RECS_PER_PAGE);
            for j in 0..valid {
                let rec = IndexRecord::decode(&page_buf[j * INDEX_REC_SIZE..(j + 1) * INDEX_REC_SIZE])?;
                let ord = cmp_key_to_prefix(&rec.key, &pref);
                if ord == std::cmp::Ordering::Greater {
                    return Some(slots);
                }
                if ord == std::cmp::Ordering::Equal && seen.insert(rec.slot) {
                    slots.push(rec.slot);
                    if slots.len() >= limit {
                        return Some(slots);
                    }
                }
            }
        }
        Some(slots)
    }
}

/// Read the live prefix of `project.ggs_sym` (slots `0..header.count`, stopping before
/// the trailer area) and build a lookup map `(file_id, line0, name) -> SymSlotMetrics`.
pub fn read_sym_slot_metrics(dir: &Path) -> Option<HashMap<(u32, u32, String), SymSlotMetrics>> {
    let sym = read_sym_live_cached(dir)?;
    let mut map = HashMap::new();
    for i in 0..sym.count {
        let slot = sym.slot_bytes(i);
        if !projvol::slot_is_live(slot) {
            continue;
        }
        let raw108 = slot_u32(slot, 108);
        let name_tag = slot_u32(slot, 144);
        if raw108 == 0 && name_tag == 0 {
            continue;
        }
        let Some(sname) = slot_name_bytes(slot) else {
            continue;
        };
        let name = String::from_utf8_lossy(sname).into_owned();
        map.insert(
            (slot_u32(slot, 132), slot_u32(slot, 84), name),
            metrics_from_raw(raw108, name_tag),
        );
    }
    Some(map)
}

/// Decode the metrics of just the slots a relation answer asked for — scans only the
/// requested files via the cached `project.ggs_sym` CSR index, never a whole-volume pass.
/// Exact triples only: a same-name slot at another line is a different symbol and must
/// not donate its numbers.
pub fn read_wanted_sym_slot_metrics(
    dir: &Path,
    wanted: &HashMap<(u32, u32), Vec<String>>,
) -> Option<HashMap<(u32, u32, String), SymSlotMetrics>> {
    if wanted.is_empty() {
        return Some(HashMap::new());
    }
    let sym = read_sym_live_cached(dir)?;
    let mut wanted_fids: Vec<u32> = wanted.keys().map(|&(fid, _)| fid).collect();
    wanted_fids.sort_unstable();
    wanted_fids.dedup();
    let mut map: HashMap<(u32, u32, String), SymSlotMetrics> =
        HashMap::with_capacity(wanted.len());
    for fid in wanted_fids {
        for &idx in sym.slots_for_file(fid) {
            let slot = sym.slot_bytes(idx as usize);
            let raw108 = slot_u32(slot, 108);
            let name_tag = slot_u32(slot, 144);
            if raw108 == 0 && name_tag == 0 {
                continue;
            }
            let line0 = slot_u32(slot, 84);
            let Some(names) = wanted.get(&(fid, line0)) else {
                continue;
            };
            let Some(sname) = slot_name_bytes(slot) else {
                continue;
            };
            if !names.iter().any(|n| n.as_bytes() == sname) {
                continue;
            }
            let key = (fid, line0, String::from_utf8_lossy(sname).into_owned());
            map.insert(key, metrics_from_raw(raw108, name_tag));
        }
    }
    Some(map)
}

/// Per-file aggregated metrics decoded directly from `project.ggs_sym` (`raw108`) in one
/// pass without parsing any source files on disk.
#[derive(Serialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FileVolumeMetrics {
    pub effective_lines: u32,
    pub control_flow: u32,
    pub goto_count: u32,
    pub function_count: u32,
}

/// Aggregate per-file complexity, effective body lines, goto count, and function count
/// directly from `project.ggs_sym` live slots into a dense `Vec` indexed by `file_id`
/// (zero heap allocations per slot, skips trailer read).
pub fn read_file_volume_metrics_vec(dir: &Path, file_count: usize) -> Option<Vec<FileVolumeMetrics>> {
    let sym = read_sym_live_cached(dir)?;
    let mut out = vec![FileVolumeMetrics::default(); file_count];
    for i in 0..sym.count {
        let slot = sym.slot_bytes(i);
        if !projvol::slot_is_live(slot) {
            continue;
        }
        let raw108 = slot_u32(slot, 108);
        if raw108 == 0 {
            continue;
        }
        let Some(entry) = out.get_mut(slot_u32(slot, 132) as usize) else {
            continue;
        };
        entry.effective_lines = entry.effective_lines.saturating_add(raw108 >> 16);
        entry.control_flow = entry.control_flow.saturating_add(raw108 & 0xFF);
        entry.goto_count = entry.goto_count.saturating_add(((raw108 >> 8) & 0xFF) / 4);
        entry.function_count = entry.function_count.saturating_add(1);
    }
    Some(out)
}

/// Aggregate per-file complexity, effective body lines, goto count, and function count
/// directly from `project.ggs_sym` live slots (zero heap allocations per slot).
pub fn read_file_volume_metrics(dir: &Path) -> Option<HashMap<u32, FileVolumeMetrics>> {
    let sym = read_sym_live_cached(dir)?;
    let mut map: HashMap<u32, FileVolumeMetrics> = HashMap::new();
    for i in 0..sym.count {
        let slot = sym.slot_bytes(i);
        if !projvol::slot_is_live(slot) {
            continue;
        }
        let raw108 = slot_u32(slot, 108);
        if raw108 == 0 {
            continue;
        }
        let entry = map.entry(slot_u32(slot, 132)).or_default();
        entry.effective_lines = entry.effective_lines.saturating_add(raw108 >> 16);
        entry.control_flow = entry.control_flow.saturating_add(raw108 & 0xFF);
        entry.goto_count = entry.goto_count.saturating_add(((raw108 >> 8) & 0xFF) / 4);
        entry.function_count = entry.function_count.saturating_add(1);
    }
    Some(map)
}

/// Read per-file lexical event counts from `project.ggs_xr` into a dense `Vec<u32>`
/// indexed by `file_id` (zero hash overhead).
pub fn read_xr_event_counts_vec(dir: &Path, file_count: usize) -> Option<Vec<u32>> {
    let vol = read_xvol_indexed_cached(&dir.join(XR_VOL_FILE))?;
    let mut out = vec![0u32; file_count];
    vol.for_each_live(|fid, rec| {
        if let Some(slot) = out.get_mut(fid as usize) {
            *slot = u32::from_le_bytes([rec[4], rec[5], rec[6], rec[7]]);
        }
    });
    Some(out)
}

/// Read per-file lexical event counts from `project.ggs_xr` (`XVolSlot::event_count`),
/// capturing full-text token activity density per file without reading source files.
pub fn read_xr_event_counts(dir: &Path) -> Option<HashMap<u32, u32>> {
    let vol = read_xvol_indexed_cached(&dir.join(XR_VOL_FILE))?;
    let mut map = HashMap::with_capacity(vol.live_count);
    vol.for_each_live(|fid, rec| {
        let ev = u32::from_le_bytes([rec[4], rec[5], rec[6], rec[7]]);
        map.insert(fid, ev);
    });
    Some(map)
}

/// Read the parse-order file-id map from `project.ggs_xm`.
pub fn read_xm_order(dir: &Path) -> Option<Vec<u32>> {
    let bytes = fs::read(dir.join(XM_VOL_FILE)).ok()?;
    projvol::parse_xm(&bytes)
}

/// Resolve specific `project.ggs_sym` slot indices (returned by `PagedIndexReader` over
/// `.ggs_xab`/`.ggs_xad` or `.ggs_xsb`/`.ggs_xsd`) directly from the cached live prefix
/// without random disk seeks.
pub fn read_sym_slots_by_indices(
    dir: &Path,
    slot_ids: &[u16],
) -> Option<Vec<(u32, u32, String)>> {
    if slot_ids.is_empty() {
        return Some(Vec::new());
    }
    let sym = read_sym_live_cached(dir)?;
    let mut out = Vec::with_capacity(slot_ids.len());
    for &slot_id in slot_ids {
        let idx = slot_id as usize;
        if idx >= sym.count {
            continue;
        }
        let slot_buf = sym.slot_bytes(idx);
        if projvol::slot_is_live(slot_buf) {
            if let Some(sname) = slot_name_bytes(slot_buf) {
                let name = String::from_utf8_lossy(sname).into_owned();
                out.push((slot_u32(slot_buf, 132), slot_u32(slot_buf, 84), name));
            }
        }
    }
    Some(out)
}

/// Inspect the 9 `project.ggs_*` volume files on disk for diagnostics and status reporting.
pub fn inspect_volume_stats(dir: &Path) -> VolumeStats {
    if !PROJECT_VOL_FILES.iter().all(|name| dir.join(name).is_file()) {
        return VolumeStats::default();
    }
    let mut total_bytes = 0u64;
    for name in PROJECT_VOL_FILES {
        if let Ok(meta) = fs::metadata(dir.join(name)) {
            total_bytes += meta.len();
        }
    }
    let read_header_count = |file: &str| -> u32 {
        let mut f = match File::open(dir.join(file)) {
            Ok(f) => f,
            Err(_) => return 0,
        };
        let mut hdr = [0u8; HEADER_BLOCK_SIZE];
        if f.read_exact(&mut hdr).is_err() {
            return 0;
        }
        VolumeHeader::parse_block(&hdr).map(|h| h.count).unwrap_or(0)
    };
    let sym_records = read_header_count(SYM_VOL_FILE);
    let sig_files = read_header_count(XC_VOL_FILE);
    let xab_pages = fs::read(dir.join(XAD_VOL_FILE))
        .ok()
        .and_then(|b| XdirVolume::parse(&b))
        .map(|d| d.pages_used)
        .unwrap_or(0);
    let xsb_pages = fs::read(dir.join(XSD_VOL_FILE))
        .ok()
        .and_then(|b| XdirVolume::parse(&b))
        .map(|d| d.pages_used)
        .unwrap_or(0);
    let xm_entries = fs::metadata(dir.join(XM_VOL_FILE))
        .ok()
        .filter(|m| m.len() % 4 == 0)
        .map(|m| (m.len() / 4) as u32)
        .unwrap_or(0);
    VolumeStats {
        present: true,
        total_bytes,
        sym_records,
        sig_files,
        xab_pages,
        xsb_pages,
        xm_entries,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::symbols::store::SymbolStore;

    fn write(root: &Path, path: &str, text: &str) {
        let file = root.join(path);
        fs::create_dir_all(file.parent().unwrap_or(root)).unwrap();
        fs::write(file, text).unwrap();
    }

    #[test]
    fn xc_prefilter_excludes_comment_only_files_and_xf_matches_word_parts() {
        let dir = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "src/real.c",
            "int handleHttpServer(int x) {\n    if (x > 0) return x + 1;\n    return 0;\n}\n",
        );
        write(
            dir.path(),
            "src/comment_only.c",
            "// handleHttpServer is documented here only\nint other(void) { return 1; }\n",
        );
        let root = dir.path().display().to_string();
        let store = SymbolStore::build(&root, 2, &|_, _| {}, &|| false).unwrap();
        store.save(home.path()).unwrap();

        let vol_dir = SymbolStore::index_dir(&root, home.path());
        let files: Vec<String> = store.files_with_counts().into_iter().map(|(p, _)| p).collect();
        let reader = VolumeSigReader::new(vol_dir.clone());

        // .ggs_xc strips comments, so comment_only.c is pruned out!
        let xc_hits = reader
            .filter_files_xc("handleHttpServer", &files)
            .expect("xc volume filters");
        assert_eq!(xc_hits, vec!["src/real.c".to_owned()]);

        // .ggs_xr includes comments, so both files match!
        let xr_hits = reader
            .filter_files_xr("handleHttpServer", &files)
            .expect("xr volume filters");
        assert_eq!(
            xr_hits,
            vec!["src/comment_only.c".to_owned(), "src/real.c".to_owned()]
        );

        // .ggs_xf indexes camel word parts ("Server" >= 3 chars).
        let xf_hits = reader
            .filter_files_xf("Server", &files)
            .expect("xf volume filters");
        assert!(xf_hits.contains(&"src/real.c".to_owned()));

        // Paged B-tree reader finds slots via .ggs_xab / .ggs_xsb.
        let paged = PagedIndexReader::new(vol_dir.clone());
        let xab_hits = paged.search_xab_prefix("Serv", 10).expect("xab search");
        assert!(!xab_hits.is_empty());
        let xsb_hits = paged.search_xsb_prefix("hand", 10).expect("xsb search");
        assert!(!xsb_hits.is_empty());

        // SymSlot metrics decode effective_lines & control_flow from raw108. Find the
        // branching function by its count — a same-file slot without an `if` carries
        // effective lines but zero control flow, and the map's order is hash order.
        let metrics = read_sym_slot_metrics(&vol_dir).expect("sym metrics");
        let m = metrics
            .values()
            .find(|m| m.control_flow >= 1)
            .expect("handleHttpServer carries raw108 counts");
        assert!(m.effective_lines >= 1);
        assert_eq!(m.param_count, 1);

        let stats = inspect_volume_stats(&vol_dir);
        assert!(stats.present);
        assert_eq!(stats.sig_files, 2);
        assert!(stats.sym_records >= 2);

        // O(1) fid-based Bloom filtering agrees with full-volume filter_files_xc.
        let all_fids: Vec<u32> = (0..files.len() as u32).collect();
        let fid_hits = reader
            .filter_candidate_fids_xc("handleHttpServer", files.len(), &all_fids, |fid| {
                files.get(fid).map(String::as_str)
            })
            .expect("fid xc filter");
        let fid_paths: Vec<String> = fid_hits
            .iter()
            .map(|&fid| files[fid as usize].clone())
            .collect();
        assert_eq!(fid_paths, xc_hits);

        let bloom = XcBloomCache::load(&vol_dir, files.len()).expect("xc bloom cache");
        assert_eq!(
            bloom
                .filter_fids("handleHttpServer", &all_fids, |fid| files
                    .get(fid)
                    .map(String::as_str))
                .expect("bloom filter_fids"),
            fid_hits
        );

        // Cached SymLiveCache CSR lookup returns the same single & wanted slot metrics
        // and resolves slot indices without disk seeks.
        let real_fid = store.file_id_of("src/real.c").expect("real.c fid");
        let single = read_single_sym_slot_metrics(&vol_dir, real_fid, 0, "handleHttpServer")
            .expect("single sym slot metrics via CSR");
        assert!(single.control_flow >= 1);
        assert_eq!(single.param_count, 1);

        let mut wanted = HashMap::new();
        wanted.insert((real_fid, 0u32), vec!["handleHttpServer".to_owned()]);
        let wanted_map = read_wanted_sym_slot_metrics(&vol_dir, &wanted).expect("wanted metrics");
        assert_eq!(
            wanted_map.get(&(real_fid, 0u32, "handleHttpServer".to_owned())),
            Some(&single)
        );

        let resolved = read_sym_slots_by_indices(&vol_dir, &xsb_hits).expect("resolve slots");
        assert!(resolved.iter().any(|(_, _, n)| n == "handleHttpServer"));
    }
}
