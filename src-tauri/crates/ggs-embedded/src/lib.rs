//! Embedded development file format parsers and diff engines.
//!
//! Modular, pure-Rust parsers with multi-version compatibility across four tiers:
//! - Tier 1: [`map`] (GNU ld, LLVM LLD, ARM Linker `armlink`, IAR ILINK `.map` + diff)
//!   and [`firmware`] (Intel HEX I8/I16/I32, Motorola S-Record S0–S9, Microsoft UF2 + diff).
//! - Tier 2: [`svd`] (ARM CMSIS-SVD 1.0–1.3 peripherals, registers, bitfields & value decoder).
//! - Tier 3: [`kconfig`] (`.config` / `defconfig` / `Kconfig` + semantic diff) and
//!   [`fit`] (U-Boot FIT `.itb`/`.its` via `ggs-dts`).
//! - Tier 4: [`mdf`] (ASAM MDF 3.x & 4.x `.mdf`/`.mf4`), [`a2l`] (ASAM ASAP2 1.5–1.7 `.a2l`),
//!   and [`pcap`] (classic PCAP & PCAPNG with SOME/IP, DoIP, gPTP, SocketCAN dissection).

pub mod a2l;
pub mod firmware;
pub mod fit;
pub mod kconfig;
pub mod map;
pub mod mdf;
pub mod pcap;
pub mod svd;

use std::path::Path;

use serde::Serialize;

/// Unified envelope returned by the `embedded_open` IPC command so one frontend viewer
/// can dispatch cleanly across every supported embedded format.
#[derive(Serialize, Clone, Debug)]
#[serde(tag = "kind", content = "doc", rename_all = "camelCase")]
pub enum EmbeddedDocument {
    Map(map::MapDocument),
    Firmware(firmware::FirmwareDocument),
    Svd(svd::SvdDocument),
    Kconfig(kconfig::KconfigDocument),
    Fit(fit::FitDocument),
    Mdf(mdf::MdfDocument),
    A2l(a2l::A2lDocument),
    Pcap(pcap::PcapDocument),
}

/// Detect embedded format by file extension / filename and parse the file at `path`.
pub fn open_embedded(path: &Path) -> Result<EmbeddedDocument, String> {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let meta = std::fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let len = meta.len();

    if name.ends_with(".map") {
        check_limit(path, len, map::MAX_MAP_FILE)?;
        let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let text = String::from_utf8_lossy(&bytes);
        return Ok(EmbeddedDocument::Map(map::parse_map(&text, len)?));
    }
    if name.ends_with(".hex")
        || name.ends_with(".ihex")
        || name.ends_with(".srec")
        || name.ends_with(".s19")
        || name.ends_with(".s28")
        || name.ends_with(".s37")
        || name.ends_with(".mot")
        || name.ends_with(".uf2")
    {
        check_limit(path, len, firmware::MAX_FIRMWARE_FILE)?;
        let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        return Ok(EmbeddedDocument::Firmware(firmware::parse_firmware(&bytes)?));
    }
    if name.ends_with(".svd") {
        check_limit(path, len, svd::MAX_SVD_FILE)?;
        let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let text = String::from_utf8_lossy(&bytes);
        return Ok(EmbeddedDocument::Svd(svd::parse_svd(&text, len)?));
    }
    if name == ".config"
        || name == "kconfig"
        || name.starts_with("kconfig.")
        || name.ends_with(".kconfig")
        || name.ends_with("_defconfig")
        || name.ends_with(".defconfig")
        || name == "defconfig"
        || name.ends_with(".config")
    {
        check_limit(path, len, kconfig::MAX_KCONFIG_FILE)?;
        let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let text = String::from_utf8_lossy(&bytes);
        return Ok(EmbeddedDocument::Kconfig(kconfig::parse_kconfig(&text, len)?));
    }
    if name.ends_with(".itb") || name.ends_with(".its") {
        check_limit(path, len, fit::MAX_FIT_FILE)?;
        let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        return Ok(EmbeddedDocument::Fit(fit::parse_fit(&bytes)?));
    }
    if name.ends_with(".mf4") || name.ends_with(".mdf") {
        check_limit(path, len, mdf::MAX_MDF_FILE)?;
        let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        return Ok(EmbeddedDocument::Mdf(mdf::parse_mdf(&bytes)?));
    }
    if name.ends_with(".a2l") {
        check_limit(path, len, a2l::MAX_A2L_FILE)?;
        let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let text = String::from_utf8_lossy(&bytes);
        return Ok(EmbeddedDocument::A2l(a2l::parse_a2l(&text, len)?));
    }
    if name.ends_with(".pcap") || name.ends_with(".pcapng") || name.ends_with(".cap") {
        check_limit(path, len, pcap::MAX_PCAP_FILE)?;
        let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        return Ok(EmbeddedDocument::Pcap(pcap::parse_pcap(&bytes)?));
    }

    Err(format!("{}: unsupported embedded file format", path.display()))
}

fn check_limit(path: &Path, len: u64, limit: u64) -> Result<(), String> {
    if len > limit {
        Err(format!(
            "{}: size {} exceeds viewer limit ({} MiB)",
            path.display(),
            len,
            limit / (1024 * 1024)
        ))
    } else {
        Ok(())
    }
}
