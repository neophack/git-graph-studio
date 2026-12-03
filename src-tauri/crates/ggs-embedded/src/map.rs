//! Multi-toolchain linker map (`.map`) parser and diff engine.
//!
//! Supported formats & versions:
//! - **GNU ld** (`binutils` 2.x–2.4x: `Memory Configuration`, `Linker script and memory map`,
//!   `Discarded input sections`, `Cross Reference Table`).
//! - **LLVM LLD** (`ld.lld --Map`: columnar `VMA LMA Size Align Out In Symbol` table, both
//!   v1 hex-without-prefix and v2 `0x`-prefixed variants).
//! - **ARM Linker (`armlink`)** (ARMCC v5 & armclang v6: `Memory Map of the image`,
//!   `Load Region` / `Execution Region`, `Image component sizes`, `Removing Unused input sections`).
//! - **IAR ILINK** (`ilinkarm` / `ilinkriscv` v7–v9: `PLACEMENT SUMMARY`, `MODULE SUMMARY`,
//!   `ENTRY LIST`).

use std::collections::BTreeMap;

use serde::Serialize;

/// Maximum `.map` file size accepted (128 MiB).
pub const MAX_MAP_FILE: u64 = 128 * 1024 * 1024;

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MapDocument {
    pub format: String,
    pub toolchain: String,
    pub file_bytes: u64,
    pub total_rom: u64,
    pub total_ram: u64,
    pub total_other: u64,
    pub regions: Vec<MapRegion>,
    pub sections: Vec<MapSection>,
    pub objects: Vec<MapObjectUsage>,
    pub symbols: Vec<MapSymbol>,
    pub discarded_count: usize,
    pub discarded_bytes: u64,
    pub discarded: Vec<MapDiscarded>,
    pub warnings: Vec<String>,
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MapRegion {
    pub name: String,
    pub origin: u64,
    pub length: u64,
    pub used: u64,
    pub attributes: String,
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MapSection {
    pub name: String,
    pub vma: u64,
    pub lma: u64,
    pub size: u64,
    pub region: Option<String>,
    /// `"code"` | `"rodata"` | `"data"` | `"bss"` | `"other"`
    pub kind: String,
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MapObjectUsage {
    pub object: String,
    pub archive: Option<String>,
    pub code: u64,
    pub rodata: u64,
    pub data: u64,
    pub bss: u64,
    pub other: u64,
    pub total: u64,
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MapSymbol {
    pub name: String,
    pub address: u64,
    pub size: u64,
    pub section: String,
    pub object: String,
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MapDiscarded {
    pub section: String,
    pub size: u64,
    pub object: String,
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MapDiff {
    pub left_toolchain: String,
    pub right_toolchain: String,
    pub rom_delta: i64,
    pub ram_delta: i64,
    pub left_rom: u64,
    pub right_rom: u64,
    pub left_ram: u64,
    pub right_ram: u64,
    pub section_deltas: Vec<MapNamedDelta>,
    pub object_deltas: Vec<MapNamedDelta>,
    pub symbol_deltas: Vec<MapNamedDelta>,
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MapNamedDelta {
    pub name: String,
    pub left: u64,
    pub right: u64,
    pub delta: i64,
}

/// Detect toolchain flavor and parse a linker map file.
pub fn parse_map(text: &str, file_bytes: u64) -> Result<MapDocument, String> {
    if text.trim().is_empty() {
        return Err("empty linker map file".to_string());
    }
    let flavor = detect_toolchain(text);
    let mut doc = match flavor {
        Toolchain::Lld => parse_lld_map(text, file_bytes),
        Toolchain::Armlink => parse_armlink_map(text, file_bytes),
        Toolchain::Iar => parse_iar_map(text, file_bytes),
        Toolchain::GnuLd => parse_gnu_ld_map(text, file_bytes),
    };
    finalize_doc(&mut doc);
    Ok(doc)
}

/// Compare two parsed linker maps to highlight ROM/RAM, section, object, and symbol deltas.
pub fn diff_maps(left: &MapDocument, right: &MapDocument) -> MapDiff {
    let section_deltas = compute_named_deltas(
        left.sections.iter().map(|s| (s.name.as_str(), s.size)),
        right.sections.iter().map(|s| (s.name.as_str(), s.size)),
        64,
    );
    let object_deltas = compute_named_deltas(
        left.objects.iter().map(|o| (o.object.as_str(), o.total)),
        right.objects.iter().map(|o| (o.object.as_str(), o.total)),
        64,
    );
    let symbol_deltas = compute_named_deltas(
        left.symbols.iter().map(|s| (s.name.as_str(), s.size)),
        right.symbols.iter().map(|s| (s.name.as_str(), s.size)),
        64,
    );
    MapDiff {
        left_toolchain: left.toolchain.clone(),
        right_toolchain: right.toolchain.clone(),
        rom_delta: right.total_rom as i64 - left.total_rom as i64,
        ram_delta: right.total_ram as i64 - left.total_ram as i64,
        left_rom: left.total_rom,
        right_rom: right.total_rom,
        left_ram: left.total_ram,
        right_ram: right.total_ram,
        section_deltas,
        object_deltas,
        symbol_deltas,
    }
}

fn compute_named_deltas<'a>(
    left_iter: impl Iterator<Item = (&'a str, u64)>,
    right_iter: impl Iterator<Item = (&'a str, u64)>,
    limit: usize,
) -> Vec<MapNamedDelta> {
    let mut map: BTreeMap<String, (u64, u64)> = BTreeMap::new();
    for (name, sz) in left_iter {
        map.entry(name.to_owned()).or_insert((0, 0)).0 += sz;
    }
    for (name, sz) in right_iter {
        map.entry(name.to_owned()).or_insert((0, 0)).1 += sz;
    }
    let mut deltas: Vec<MapNamedDelta> = map
        .into_iter()
        .filter_map(|(name, (l, r))| {
            let d = r as i64 - l as i64;
            (d != 0).then_some(MapNamedDelta {
                name,
                left: l,
                right: r,
                delta: d,
            })
        })
        .collect();
    deltas.sort_by(|a, b| b.delta.abs().cmp(&a.delta.abs()).then_with(|| a.name.cmp(&b.name)));
    deltas.truncate(limit);
    deltas
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Toolchain {
    GnuLd,
    Lld,
    Armlink,
    Iar,
}

fn detect_toolchain(text: &str) -> Toolchain {
    for line in text.lines().take(200) {
        let t = line.trim();
        if t.contains("VMA") && t.contains("LMA") && t.contains("Size") && t.contains("Align") {
            return Toolchain::Lld;
        }
        if t.contains("ARM Linker")
            || t.starts_with("Image Symbol Table")
            || t.starts_with("Memory Map of the image")
            || t.starts_with("Image component sizes")
        {
            return Toolchain::Armlink;
        }
        if t.contains("IAR ELF Linker")
            || t.starts_with("PLACEMENT SUMMARY")
            || t.starts_with("MODULE SUMMARY")
        {
            return Toolchain::Iar;
        }
        if t.starts_with("Memory Configuration")
            || t.starts_with("Linker script and memory map")
            || t.starts_with("Archive member included")
        {
            return Toolchain::GnuLd;
        }
    }
    // Secondary scan across the whole file for late headers.
    if text.contains("Memory Map of the image") || text.contains("Image component sizes") {
        Toolchain::Armlink
    } else if text.contains("MODULE SUMMARY") && text.contains("PLACEMENT SUMMARY") {
        Toolchain::Iar
    } else {
        Toolchain::GnuLd
    }
}

fn classify_section(name: &str) -> &'static str {
    let lower = name.to_ascii_lowercase();
    if lower.starts_with(".debug")
        || lower.starts_with(".comment")
        || lower.starts_with(".arm.attributes")
        || lower.starts_with(".riscv.attributes")
        || lower.starts_with(".note")
        || lower.starts_with(".stab")
        || lower.starts_with(".shstrtab")
        || lower.starts_with(".strtab")
        || lower.starts_with(".symtab")
    {
        return "other";
    }
    if lower.contains("text")
        || lower.contains("code")
        || lower.contains("isr_vector")
        || lower.contains("vectors")
        || lower.contains("init")
        || lower.contains("fini")
        || lower.contains("plt")
        || lower.contains("itcm")
    {
        "code"
    } else if lower.contains("rodata")
        || lower.contains("ro data")
        || lower.contains("const")
        || lower.contains("eh_frame")
        || lower.contains("extab")
        || lower.contains("exidx")
    {
        "rodata"
    } else if lower.contains("bss")
        || lower.contains("zi")
        || lower.contains("noinit")
        || lower.contains("heap")
        || lower.contains("stack")
        || lower.contains("common")
    {
        "bss"
    } else if lower.contains("data") || lower.contains("ram") || lower.contains("dtcm") || lower.contains("rw") {
        "data"
    } else {
        "other"
    }
}

fn parse_hex_u64(tok: &str) -> Option<u64> {
    let s = tok.trim().trim_end_matches([',', ';']);
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u64::from_str_radix(hex, 16).ok()
    } else {
        None
    }
}

fn parse_hex_or_dec(tok: &str) -> Option<u64> {
    let s = tok.trim().trim_end_matches([',', ';']).replace('\'', "");
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u64::from_str_radix(hex, 16).ok()
    } else if s.chars().all(|c| c.is_ascii_digit()) && !s.is_empty() {
        s.parse::<u64>().ok()
    } else if s.chars().all(|c| c.is_ascii_hexdigit()) && !s.is_empty() {
        u64::from_str_radix(&s, 16).ok()
    } else {
        None
    }
}

fn split_archive_object(raw: &str) -> (Option<String>, String) {
    let cleaned = raw.trim();
    if let Some(open) = cleaned.find('(') {
        if let Some(close) = cleaned.rfind(')') {
            if close > open + 1 {
                let archive = short_path(&cleaned[..open]);
                let obj = cleaned[open + 1..close].trim().to_owned();
                return (Some(archive), obj);
            }
        }
    }
    (None, short_path(cleaned))
}

fn short_path(p: &str) -> String {
    p.rsplit(['/', '\\']).next().unwrap_or(p).to_owned()
}

fn add_obj_usage(
    objs: &mut BTreeMap<(Option<String>, String), MapObjectUsage>,
    archive: Option<String>,
    object: String,
    kind: &str,
    size: u64,
) {
    if size == 0 || object.is_empty() {
        return;
    }
    let key = (archive.clone(), object.clone());
    let entry = objs.entry(key).or_insert_with(|| MapObjectUsage {
        object,
        archive,
        code: 0,
        rodata: 0,
        data: 0,
        bss: 0,
        other: 0,
        total: 0,
    });
    match kind {
        "code" => entry.code += size,
        "rodata" => entry.rodata += size,
        "data" => entry.data += size,
        "bss" => entry.bss += size,
        _ => entry.other += size,
    }
    entry.total += size;
}

/* ---------- GNU ld ---------- */

fn parse_gnu_ld_map(text: &str, file_bytes: u64) -> MapDocument {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Mode {
        Init,
        Discarded,
        MemoryConfig,
        MemoryMap,
        CrossRef,
    }

    let mut mode = Mode::Init;
    let mut regions = Vec::new();
    let mut sections: Vec<MapSection> = Vec::new();
    let mut objs: BTreeMap<(Option<String>, String), MapObjectUsage> = BTreeMap::new();
    let mut symbols: Vec<MapSymbol> = Vec::new();
    let mut discarded: Vec<MapDiscarded> = Vec::new();
    let mut current_output_sec = String::new();
    let mut current_output_kind = "other";
    let mut pending_sec_name: Option<String> = None;
    let mut pending_input_sec: Option<String> = None;

    for raw_line in text.lines() {
        let trimmed = raw_line.trim();
        if trimmed == "Discarded input sections" {
            mode = Mode::Discarded;
            pending_input_sec = None;
            continue;
        }
        if trimmed == "Memory Configuration" {
            mode = Mode::MemoryConfig;
            continue;
        }
        if trimmed == "Linker script and memory map" {
            mode = Mode::MemoryMap;
            pending_sec_name = None;
            pending_input_sec = None;
            continue;
        }
        if trimmed == "Cross Reference Table" {
            mode = Mode::CrossRef;
            continue;
        }
        if trimmed.is_empty() {
            continue;
        }

        match mode {
            Mode::MemoryConfig => {
                if trimmed.starts_with("Name") {
                    continue;
                }
                let parts: Vec<&str> = trimmed.split_whitespace().collect();
                if parts.len() >= 3 {
                    if let (Some(origin), Some(length)) =
                        (parse_hex_u64(parts[1]), parse_hex_u64(parts[2]))
                    {
                        if parts[0] != "*default*" {
                            regions.push(MapRegion {
                                name: parts[0].to_owned(),
                                origin,
                                length,
                                used: 0,
                                attributes: parts.get(3).copied().unwrap_or("").to_owned(),
                            });
                        }
                    }
                }
            }
            Mode::Discarded => {
                let parts: Vec<&str> = trimmed.split_whitespace().collect();
                if parts.len() == 1 && parts[0].starts_with('.') {
                    pending_input_sec = Some(parts[0].to_owned());
                } else if parts.len() >= 3 && parse_hex_u64(parts[0]).is_some() {
                    if let (Some(sec), Some(sz)) = (pending_input_sec.take(), parse_hex_u64(parts[1])) {
                        let (_, obj) = split_archive_object(parts[2]);
                        discarded.push(MapDiscarded {
                            section: sec,
                            size: sz,
                            object: obj,
                        });
                    }
                } else if parts.len() >= 4 && parts[0].starts_with('.') {
                    if let Some(sz) = parse_hex_u64(parts[2]) {
                        let (_, obj) = split_archive_object(parts[3]);
                        discarded.push(MapDiscarded {
                            section: parts[0].to_owned(),
                            size: sz,
                            object: obj,
                        });
                    }
                }
            }
            Mode::MemoryMap => {
                let leading_ws = raw_line.len() - raw_line.trim_start().len();
                let parts: Vec<&str> = trimmed.split_whitespace().collect();

                // Output section line starts at column 0 with `.name`
                if leading_ws == 0 && parts[0].starts_with('.') {
                    if parts.len() == 1 {
                        pending_sec_name = Some(parts[0].to_owned());
                        pending_input_sec = None;
                        continue;
                    }
                    if let (Some(vma), Some(size)) = (
                        parts.get(1).and_then(|s| parse_hex_u64(s)),
                        parts.get(2).and_then(|s| parse_hex_u64(s)),
                    ) {
                        let lma = extract_load_address(trimmed).unwrap_or(vma);
                        let kind = classify_section(parts[0]);
                        current_output_sec = parts[0].to_owned();
                        current_output_kind = kind;
                        sections.push(MapSection {
                            name: current_output_sec.clone(),
                            vma,
                            lma,
                            size,
                            region: None,
                            kind: kind.to_owned(),
                        });
                        pending_sec_name = None;
                        pending_input_sec = None;
                        continue;
                    }
                }

                // Continuation of wrapped output section name
                if let Some(sec_name) = pending_sec_name.take() {
                    if let (Some(vma), Some(size)) = (
                        parts.first().and_then(|s| parse_hex_u64(s)),
                        parts.get(1).and_then(|s| parse_hex_u64(s)),
                    ) {
                        let lma = extract_load_address(trimmed).unwrap_or(vma);
                        let kind = classify_section(&sec_name);
                        current_output_sec = sec_name.clone();
                        current_output_kind = kind;
                        sections.push(MapSection {
                            name: sec_name,
                            vma,
                            lma,
                            size,
                            region: None,
                            kind: kind.to_owned(),
                        });
                        continue;
                    }
                }

                // Indented input section contribution: ` .text.foo 0x08000100 0x44 build/main.o`
                // or wrapped onto two lines.
                if leading_ws > 0 {
                    if parts.len() == 1 && (parts[0].starts_with('.') || parts[0] == "COMMON") {
                        pending_input_sec = Some(parts[0].to_owned());
                        continue;
                    }
                    if let Some(in_sec) = pending_input_sec.take() {
                        if parts.len() >= 3 {
                            if let (Some(addr), Some(size)) =
                                (parse_hex_u64(parts[0]), parse_hex_u64(parts[1]))
                            {
                                let (arch, obj) = split_archive_object(parts[2]);
                                add_obj_usage(&mut objs, arch, obj.clone(), current_output_kind, size);
                                if let Some(sym) = extract_symbol_from_input_sec(&in_sec) {
                                    symbols.push(MapSymbol {
                                        name: sym,
                                        address: addr,
                                        size,
                                        section: current_output_sec.clone(),
                                        object: obj,
                                    });
                                }
                                continue;
                            }
                        }
                    }
                    if parts.len() >= 4 && (parts[0].starts_with('.') || parts[0] == "COMMON") {
                        if let (Some(addr), Some(size)) =
                            (parse_hex_u64(parts[1]), parse_hex_u64(parts[2]))
                        {
                            let (arch, obj) = split_archive_object(parts[3]);
                            add_obj_usage(&mut objs, arch, obj.clone(), current_output_kind, size);
                            if let Some(sym) = extract_symbol_from_input_sec(parts[0]) {
                                symbols.push(MapSymbol {
                                    name: sym,
                                    address: addr,
                                    size,
                                    section: current_output_sec.clone(),
                                    object: obj,
                                });
                            }
                            continue;
                        }
                    }
                }
            }
            Mode::Init | Mode::CrossRef => {}
        }
    }

    let discarded_bytes = discarded.iter().map(|d| d.size).sum();
    let discarded_count = discarded.len();
    MapDocument {
        format: "map".to_owned(),
        toolchain: "GNU ld".to_owned(),
        file_bytes,
        total_rom: 0,
        total_ram: 0,
        total_other: 0,
        regions,
        sections,
        objects: objs.into_values().collect(),
        symbols,
        discarded_count,
        discarded_bytes,
        discarded,
        warnings: Vec::new(),
    }
}

fn extract_load_address(line: &str) -> Option<u64> {
    let idx = line.find("load address ")?;
    let rest = &line[idx + "load address ".len()..];
    rest.split_whitespace().next().and_then(parse_hex_u64)
}

fn extract_symbol_from_input_sec(sec: &str) -> Option<String> {
    for prefix in [
        ".text.", ".rodata.", ".data.", ".bss.", ".literal.", ".sdata.", ".sbss.",
    ] {
        if let Some(rest) = sec.strip_prefix(prefix) {
            if !rest.is_empty() && !rest.starts_with('.') {
                return Some(rest.to_owned());
            }
        }
    }
    None
}

/* ---------- LLVM LLD ---------- */

fn parse_lld_map(text: &str, file_bytes: u64) -> MapDocument {
    let mut sections: Vec<MapSection> = Vec::new();
    let mut objs: BTreeMap<(Option<String>, String), MapObjectUsage> = BTreeMap::new();
    let mut symbols: Vec<MapSymbol> = Vec::new();
    let mut in_table = false;
    let mut cur_sec = String::new();
    let mut cur_kind = "other";
    let mut cur_obj = String::new();

    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !in_table {
            if trimmed.contains("VMA") && trimmed.contains("LMA") && trimmed.contains("Size") {
                in_table = true;
            }
            continue;
        }
        let parts: Vec<&str> = trimmed.split_whitespace().collect();
        if parts.len() < 5 {
            continue;
        }
        let (Some(vma), Some(lma), Some(size)) = (
            parse_lld_hex(parts[0]),
            parse_lld_hex(parts[1]),
            parse_lld_hex(parts[2]),
        ) else {
            continue;
        };
        // Find where the 5th column starts in the original line to distinguish Out / In / Symbol indentation.
        // LLD aligns: Out (col 0 after Align), In (2 spaces), Symbol (16 spaces).
        let after_align = find_fifth_col_slice(line);
        let indent = after_align.len() - after_align.trim_start().len();
        let rest = after_align.trim();
        if rest.is_empty() {
            continue;
        }
        if indent <= 1 && rest.starts_with('.') {
            cur_sec = rest.to_owned();
            cur_kind = classify_section(&cur_sec);
            sections.push(MapSection {
                name: cur_sec.clone(),
                vma,
                lma,
                size,
                region: None,
                kind: cur_kind.to_owned(),
            });
        } else if indent <= 4 && (rest.contains(":(") || rest.ends_with(".o") || rest.contains(".a(")) {
            let obj_part = rest.split(":(").next().unwrap_or(rest);
            let (arch, obj) = split_archive_object(obj_part);
            cur_obj = obj.clone();
            add_obj_usage(&mut objs, arch, obj, cur_kind, size);
        } else if !cur_sec.is_empty() && size > 0 {
            symbols.push(MapSymbol {
                name: rest.to_owned(),
                address: vma,
                size,
                section: cur_sec.clone(),
                object: cur_obj.clone(),
            });
        }
    }

    MapDocument {
        format: "map".to_owned(),
        toolchain: "LLVM lld".to_owned(),
        file_bytes,
        total_rom: 0,
        total_ram: 0,
        total_other: 0,
        regions: Vec::new(),
        sections,
        objects: objs.into_values().collect(),
        symbols,
        discarded_count: 0,
        discarded_bytes: 0,
        discarded: Vec::new(),
        warnings: Vec::new(),
    }
}

fn parse_lld_hex(tok: &str) -> Option<u64> {
    let s = tok.trim();
    let hex = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")).unwrap_or(s);
    if hex.is_empty() || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    u64::from_str_radix(hex, 16).ok()
}

fn find_fifth_col_slice(line: &str) -> &str {
    let mut in_tok = false;
    let mut tok_count = 0usize;
    for (idx, b) in line.bytes().enumerate() {
        let ws = b.is_ascii_whitespace();
        if !ws && !in_tok {
            in_tok = true;
            tok_count += 1;
        } else if ws && in_tok {
            in_tok = false;
            if tok_count == 4 {
                return &line[idx..];
            }
        }
    }
    ""
}

/* ---------- ARM Linker (armlink v5 / v6) ---------- */

fn parse_armlink_map(text: &str, file_bytes: u64) -> MapDocument {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Mode {
        Init,
        Unused,
        MemoryMap,
        ComponentSizes,
    }

    let mut mode = Mode::Init;
    let mut regions = Vec::new();
    let mut sections = Vec::new();
    let mut objs: BTreeMap<(Option<String>, String), MapObjectUsage> = BTreeMap::new();
    let mut discarded = Vec::new();
    let mut cur_region: Option<String> = None;

    for raw_line in text.lines() {
        let trimmed = raw_line.trim();
        if trimmed.starts_with("Removing Unused input sections") {
            mode = Mode::Unused;
            continue;
        }
        if trimmed.starts_with("Memory Map of the image") {
            mode = Mode::MemoryMap;
            continue;
        }
        if trimmed.starts_with("Image component sizes") {
            mode = Mode::ComponentSizes;
            continue;
        }
        if trimmed.is_empty() || trimmed.starts_with("====") || trimmed.starts_with("----") {
            continue;
        }

        match mode {
            Mode::Unused => {
                // `Removing main.o(.text.unused), (24 bytes).`
                if let Some(rest) = trimmed.strip_prefix("Removing ") {
                    let obj_sec = rest.split(',').next().unwrap_or("").trim();
                    let bytes = rest
                        .split('(')
                        .next_back()
                        .and_then(|s| s.split_whitespace().next())
                        .and_then(|n| n.parse::<u64>().ok())
                        .unwrap_or(0);
                    let (obj, sec) = if let Some(p) = obj_sec.find('(') {
                        (
                            short_path(&obj_sec[..p]),
                            obj_sec[p + 1..].trim_end_matches(')').to_owned(),
                        )
                    } else {
                        (short_path(obj_sec), String::new())
                    };
                    discarded.push(MapDiscarded {
                        section: sec,
                        size: bytes,
                        object: obj,
                    });
                }
            }
            Mode::MemoryMap => {
                // `Execution Region ER_IROM1 (Exec base: 0x08000000, Load base: 0x08000000, Size: 0x00001234, Max: 0x00080000, ABSOLUTE)`
                if let Some(rest) = trimmed
                    .strip_prefix("Execution Region ")
                    .or_else(|| trimmed.strip_prefix("Load Region "))
                {
                    let is_exec = trimmed.starts_with("Execution Region ");
                    let name = rest.split_whitespace().next().unwrap_or("REGION").to_owned();
                    let base = extract_armlink_field(rest, "Exec base:")
                        .or_else(|| extract_armlink_field(rest, "Base:"))
                        .unwrap_or(0);
                    let load = extract_armlink_field(rest, "Load base:").unwrap_or(base);
                    let size = extract_armlink_field(rest, "Size:").unwrap_or(0);
                    let max = extract_armlink_field(rest, "Max:").unwrap_or(size);
                    if is_exec {
                        cur_region = Some(name.clone());
                        regions.push(MapRegion {
                            name: name.clone(),
                            origin: base,
                            length: max,
                            used: size,
                            attributes: String::new(),
                        });
                        sections.push(MapSection {
                            name: name.clone(),
                            vma: base,
                            lma: load,
                            size,
                            region: Some(name),
                            kind: classify_section(rest.split_whitespace().next().unwrap_or("")).to_owned(),
                        });
                    }
                }
            }
            Mode::ComponentSizes => {
                // `Code (inc. data)   RO Data    RW Data    ZI Data      Debug   Object Name`
                // `  1200         64       128         16        256       4096   main.o`
                let parts: Vec<&str> = trimmed.split_whitespace().collect();
                if parts.len() >= 7 {
                    if let (Ok(code), Ok(_inc), Ok(ro), Ok(rw), Ok(zi)) = (
                        parts[0].parse::<u64>(),
                        parts[1].parse::<u64>(),
                        parts[2].parse::<u64>(),
                        parts[3].parse::<u64>(),
                        parts[4].parse::<u64>(),
                    ) {
                        let name = parts[6..].join(" ");
                        if name.starts_with("Object Totals")
                            || name.starts_with("Grand Totals")
                            || name.starts_with("Library Totals")
                        {
                            continue;
                        }
                        let (arch, obj) = split_archive_object(&name);
                        add_obj_usage(&mut objs, arch.clone(), obj.clone(), "code", code);
                        add_obj_usage(&mut objs, arch.clone(), obj.clone(), "rodata", ro);
                        add_obj_usage(&mut objs, arch.clone(), obj.clone(), "data", rw);
                        add_obj_usage(&mut objs, arch, obj, "bss", zi);
                    }
                }
            }
            Mode::Init => {}
        }
        let _ = &cur_region;
    }

    let discarded_bytes = discarded.iter().map(|d| d.size).sum();
    let discarded_count = discarded.len();
    MapDocument {
        format: "map".to_owned(),
        toolchain: "ARM Linker (armlink)".to_owned(),
        file_bytes,
        total_rom: 0,
        total_ram: 0,
        total_other: 0,
        regions,
        sections,
        objects: objs.into_values().collect(),
        symbols: Vec::new(),
        discarded_count,
        discarded_bytes,
        discarded,
        warnings: Vec::new(),
    }
}

fn extract_armlink_field(line: &str, key: &str) -> Option<u64> {
    let idx = line.find(key)?;
    let rest = line[idx + key.len()..].trim_start();
    rest.split([',', ')', ' ']).next().and_then(parse_hex_u64)
}

/* ---------- IAR ILINK ---------- */

fn parse_iar_map(text: &str, file_bytes: u64) -> MapDocument {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Mode {
        Init,
        Placement,
        ModuleSummary,
        EntryList,
    }

    let mut mode = Mode::Init;
    let mut sections = Vec::new();
    let mut objs: BTreeMap<(Option<String>, String), MapObjectUsage> = BTreeMap::new();
    let mut symbols = Vec::new();

    for raw_line in text.lines() {
        let trimmed = raw_line.trim();
        if trimmed.starts_with("PLACEMENT SUMMARY") {
            mode = Mode::Placement;
            continue;
        }
        if trimmed.starts_with("MODULE SUMMARY") {
            mode = Mode::ModuleSummary;
            continue;
        }
        if trimmed.starts_with("ENTRY LIST") {
            mode = Mode::EntryList;
            continue;
        }
        if trimmed.is_empty() || trimmed.starts_with("---") || trimmed.starts_with("***") {
            continue;
        }

        match mode {
            Mode::Placement => {
                // `.text   ro code  0x0800'0100   0x420  main.o [1]`
                let parts: Vec<&str> = trimmed.split_whitespace().collect();
                if parts.len() >= 4 && parts[0].starts_with('.') {
                    let hexes: Vec<u64> = parts[1..]
                        .iter()
                        .filter(|p| p.starts_with("0x") || p.starts_with("0X"))
                        .filter_map(|p| parse_hex_or_dec(p))
                        .collect();
                    if hexes.len() >= 2 {
                        let (addr, size) = (hexes[0], hexes[1]);
                        let kind = if trimmed.contains("ro code") {
                            "code"
                        } else if trimmed.contains("ro data") {
                            "rodata"
                        } else if trimmed.contains("zero") {
                            "bss"
                        } else if trimmed.contains("rw data") {
                            "data"
                        } else {
                            classify_section(parts[0])
                        };
                        sections.push(MapSection {
                            name: parts[0].to_owned(),
                            vma: addr,
                            lma: addr,
                            size,
                            region: None,
                            kind: kind.to_owned(),
                        });
                    }
                }
            }
            Mode::ModuleSummary => {
                // `main.o   1 024   128   64`
                let parts: Vec<&str> = trimmed.split_whitespace().collect();
                if parts.len() >= 4 && (parts[0].ends_with(".o") || parts[0].ends_with(".a")) {
                    let nums: Vec<u64> = parts[1..]
                        .iter()
                        .filter_map(|p| p.replace('\'', "").parse::<u64>().ok())
                        .collect();
                    if !nums.is_empty() {
                        let obj = short_path(parts[0]);
                        add_obj_usage(&mut objs, None, obj.clone(), "code", nums[0]);
                        if let Some(&ro) = nums.get(1) {
                            add_obj_usage(&mut objs, None, obj.clone(), "rodata", ro);
                        }
                        if let Some(&rw) = nums.get(2) {
                            add_obj_usage(&mut objs, None, obj, "data", rw);
                        }
                    }
                }
            }
            Mode::EntryList => {
                // `main   0x0800'0101   0x40  Code  Gb  main.o [1]`
                let parts: Vec<&str> = trimmed.split_whitespace().collect();
                if parts.len() >= 6 {
                    if let (Some(addr), Some(size)) =
                        (parse_hex_or_dec(parts[1]), parse_hex_or_dec(parts[2]))
                    {
                        symbols.push(MapSymbol {
                            name: parts[0].to_owned(),
                            address: addr,
                            size,
                            section: parts[3].to_owned(),
                            object: short_path(parts[5]),
                        });
                    }
                }
            }
            Mode::Init => {}
        }
    }

    MapDocument {
        format: "map".to_owned(),
        toolchain: "IAR ILINK".to_owned(),
        file_bytes,
        total_rom: 0,
        total_ram: 0,
        total_other: 0,
        regions: Vec::new(),
        sections,
        objects: objs.into_values().collect(),
        symbols,
        discarded_count: 0,
        discarded_bytes: 0,
        discarded: Vec::new(),
        warnings: Vec::new(),
    }
}

fn finalize_doc(doc: &mut MapDocument) {
    // Map sections to memory regions and compute region usage if not already populated.
    let regions_had_used = doc.regions.iter().any(|r| r.used > 0);
    for sec in &mut doc.sections {
        if sec.region.is_none() && sec.size > 0 {
            if let Some(reg) = doc
                .regions
                .iter_mut()
                .find(|r| sec.vma >= r.origin && sec.vma < r.origin.saturating_add(r.length))
            {
                sec.region = Some(reg.name.clone());
                if !regions_had_used {
                    reg.used = reg.used.saturating_add(sec.size);
                }
            }
        }
        match sec.kind.as_str() {
            "code" | "rodata" => doc.total_rom += sec.size,
            "data" => {
                doc.total_rom += sec.size;
                doc.total_ram += sec.size;
            }
            "bss" => doc.total_ram += sec.size,
            _ => doc.total_other += sec.size,
        }
    }
    // If sections were empty (e.g. armlink component-only excerpt), derive totals from objects.
    if doc.total_rom == 0 && doc.total_ram == 0 && !doc.objects.is_empty() {
        for o in &doc.objects {
            doc.total_rom += o.code + o.rodata + o.data;
            doc.total_ram += o.data + o.bss;
            doc.total_other += o.other;
        }
    }
    doc.sections.sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.name.cmp(&b.name)));
    doc.objects.sort_by(|a, b| b.total.cmp(&a.total).then_with(|| a.object.cmp(&b.object)));
    doc.symbols.sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.name.cmp(&b.name)));
    doc.symbols.truncate(2000);
    doc.discarded.truncate(500);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_gnu_ld_map_and_diffs() {
        let sample_a = r#"
Discarded input sections
 .text.unused_fn 0x00000000 0x20 build/unused.o

Memory Configuration
Name             Origin             Length             Attributes
FLASH            0x08000000         0x00080000         xr
RAM              0x20000000         0x00020000         xrw

Linker script and memory map
.text           0x08000000      0x400
 .text.main     0x08000000      0x100 build/main.o
 .text.driver   0x08000100      0x300 libdrv.a(uart.o)
.data           0x20000000       0x40 load address 0x08000400
 .data.cfg      0x20000000       0x40 build/main.o
.bss            0x20000040      0x100
 .bss.buf       0x20000040      0x100 libdrv.a(uart.o)
"#;
        let sample_b = sample_a.replace("0x400", "0x500").replace("0x100 build/main.o", "0x200 build/main.o");

        let doc_a = parse_map(sample_a, sample_a.len() as u64).unwrap();
        assert_eq!(doc_a.toolchain, "GNU ld");
        assert_eq!(doc_a.regions.len(), 2);
        assert_eq!(doc_a.total_rom, 0x440);
        assert_eq!(doc_a.total_ram, 0x140);
        assert_eq!(doc_a.discarded_count, 1);
        assert_eq!(doc_a.discarded_bytes, 0x20);
        assert_eq!(doc_a.objects.len(), 2);

        let doc_b = parse_map(&sample_b, sample_b.len() as u64).unwrap();
        let d = diff_maps(&doc_a, &doc_b);
        assert_eq!(d.rom_delta, 0x100);
        assert!(d.object_deltas.iter().any(|x| x.object_name_eq("main.o") && x.delta == 0x100));
    }

    trait NameEq {
        fn object_name_eq(&self, s: &str) -> bool;
    }
    impl NameEq for MapNamedDelta {
        fn object_name_eq(&self, s: &str) -> bool {
            self.name == s
        }
    }

    #[test]
    fn parses_lld_armlink_and_iar_maps() {
        let lld = r#"
             VMA              LMA     Size Align Out     In      Symbol
        08000000         08000000      200     4 .text
        08000000         08000000      200     4         main.o:(.text.main)
        08000000         08000000      200     1                 main
"#;
        let doc = parse_map(lld, lld.len() as u64).unwrap();
        assert_eq!(doc.toolchain, "LLVM lld");
        assert_eq!(doc.total_rom, 0x200);

        let armlink = r#"
ARM Linker, RVCT6.18
Removing Unused input sections from the image.
  Removing dead.o(.text.dead), (48 bytes).
Memory Map of the image
  Execution Region ER_IROM1 (Exec base: 0x08000000, Load base: 0x08000000, Size: 0x00000300, Max: 0x00080000, ABSOLUTE)
Image component sizes
      Code (inc. data)   RO Data    RW Data    ZI Data      Debug   Object Name
       512         32        64         16        128       1024   main.o
"#;
        let doc_arm = parse_map(armlink, armlink.len() as u64).unwrap();
        assert_eq!(doc_arm.toolchain, "ARM Linker (armlink)");
        assert_eq!(doc_arm.discarded_count, 1);
        assert_eq!(doc_arm.objects.len(), 1);
        assert_eq!(doc_arm.objects[0].code, 512);

        let iar = r#"
IAR ELF Linker V9.40
PLACEMENT SUMMARY
.text   ro code  0x0800'0000   0x200  main.o [1]
MODULE SUMMARY
main.o   512   64   16
ENTRY LIST
main   0x0800'0001   0x40  Code  Gb  main.o [1]
"#;
        let doc_iar = parse_map(iar, iar.len() as u64).unwrap();
        assert_eq!(doc_iar.toolchain, "IAR ILINK");
        assert_eq!(doc_iar.total_rom, 0x200);
        assert_eq!(doc_iar.symbols.len(), 1);
    }
}
