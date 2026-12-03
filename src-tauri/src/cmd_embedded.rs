//! Embedded file format commands' thin adapters (module 25): `.map`, `.hex`/`.srec`/`.uf2`,
//! `.svd`, `.config`/`defconfig`/`Kconfig`, `.itb`/`.its`, `.mf4`/`.mdf`, `.a2l`, and
//! `.pcap`/`.pcapng`. Parsing and diff logic live in the `ggs-embedded` crate.

use std::path::Path;

use ggs_embedded::firmware::FirmwareDiff;
use ggs_embedded::kconfig::KconfigDiff;
use ggs_embedded::map::MapDiff;
use ggs_embedded::EmbeddedDocument;

/// Parses an embedded engineering file at `path` (auto-detected by filename/extension)
/// and returns its structured document envelope.
#[tauri::command]
pub async fn embedded_open(path: String) -> Result<EmbeddedDocument, String> {
    tauri::async_runtime::spawn_blocking(move || ggs_embedded::open_embedded(Path::new(&path)))
        .await
        .map_err(|e| e.to_string())?
}

/// Compares two linker `.map` files and returns ROM/RAM, section, object, and symbol deltas.
#[tauri::command]
pub async fn embedded_map_diff(left_path: String, right_path: String) -> Result<MapDiff, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let lb = std::fs::read(&left_path).map_err(|e| format!("{left_path}: {e}"))?;
        let rb = std::fs::read(&right_path).map_err(|e| format!("{right_path}: {e}"))?;
        let left = ggs_embedded::map::parse_map(&String::from_utf8_lossy(&lb), lb.len() as u64)?;
        let right = ggs_embedded::map::parse_map(&String::from_utf8_lossy(&rb), rb.len() as u64)?;
        Ok(ggs_embedded::map::diff_maps(&left, &right))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Compares two firmware images (`.hex`/`.srec`/`.mot`/`.uf2`) at the decoded address level.
#[tauri::command]
pub async fn embedded_firmware_diff(
    left_path: String,
    right_path: String,
) -> Result<FirmwareDiff, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let lb = std::fs::read(&left_path).map_err(|e| format!("{left_path}: {e}"))?;
        let rb = std::fs::read(&right_path).map_err(|e| format!("{right_path}: {e}"))?;
        ggs_embedded::firmware::diff_firmware(&lb, &rb)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Computes a semantic diff between two Kconfig `.config` / `defconfig` files.
#[tauri::command]
pub async fn embedded_kconfig_diff(
    left_path: String,
    right_path: String,
) -> Result<KconfigDiff, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let lb = std::fs::read(&left_path).map_err(|e| format!("{left_path}: {e}"))?;
        let rb = std::fs::read(&right_path).map_err(|e| format!("{right_path}: {e}"))?;
        let left = ggs_embedded::kconfig::parse_kconfig(
            &String::from_utf8_lossy(&lb),
            lb.len() as u64,
        )?;
        let right = ggs_embedded::kconfig::parse_kconfig(
            &String::from_utf8_lossy(&rb),
            rb.len() as u64,
        )?;
        Ok(ggs_embedded::kconfig::diff_kconfig(&left, &right))
    })
    .await
    .map_err(|e| e.to_string())?
}
