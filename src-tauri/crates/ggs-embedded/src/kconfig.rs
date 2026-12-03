//! Kconfig `.config` / `defconfig` / `Kconfig` parser and semantic diff engine.
//!
//! Works across Linux Kernel, U-Boot, Zephyr, RT-Thread, NuttX, and Buildroot configs:
//! - Parses `.config` / `defconfig` assignments (`=y`, `=m`, `=n`, numeric, hex, string)
//!   and `# CONFIG_FOO is not set` lines while tracking menu section headings.
//! - Parses `Kconfig` symbol definitions (`config`, `menuconfig`, types, `depends on`,
//!   `select`, `default`, `source`).
//! - Computes semantic diffs (`added`, `removed`, `enabled`, `disabled`, `changed`)
//!   ignoring comments, blank lines, and reordering.

use std::collections::BTreeMap;

use serde::Serialize;

/// Maximum Kconfig / `.config` file size accepted (32 MiB).
pub const MAX_KCONFIG_FILE: u64 = 32 * 1024 * 1024;

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct KconfigDocument {
    /// `"dotconfig"` | `"kconfig-source"`
    pub format: String,
    pub banner: Option<String>,
    pub file_bytes: u64,
    pub total_entries: usize,
    pub enabled_y: usize,
    pub enabled_m: usize,
    pub disabled_n: usize,
    pub value_entries: usize,
    pub entries: Vec<KconfigEntry>,
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct KconfigEntry {
    pub symbol: String,
    /// `"y"` | `"m"` | `"n"` | `"value"` | `"bool"` | `"tristate"` | `"int"` | `"hex"` | `"string"`
    pub state: String,
    pub value: String,
    pub section: String,
    pub line: usize,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub depends_on: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub selects: Vec<String>,
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct KconfigDiff {
    pub added: usize,
    pub removed: usize,
    pub enabled: usize,
    pub disabled: usize,
    pub changed: usize,
    pub items: Vec<KconfigDiffItem>,
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct KconfigDiffItem {
    pub symbol: String,
    /// `"added"` | `"removed"` | `"enabled"` | `"disabled"` | `"changed"`
    pub kind: String,
    pub left_value: Option<String>,
    pub right_value: Option<String>,
    pub section: String,
}

/// Auto-detect `.config`/`defconfig` vs `Kconfig` source and parse it.
pub fn parse_kconfig(text: &str, file_bytes: u64) -> Result<KconfigDocument, String> {
    let is_source = text.lines().take(120).any(|l| {
        let t = l.trim();
        t.starts_with("config ") || t.starts_with("menuconfig ") || t.starts_with("mainmenu ")
    });
    if is_source {
        Ok(parse_kconfig_source(text, file_bytes))
    } else {
        Ok(parse_dotconfig(text, file_bytes))
    }
}

/// Semantic diff between two `.config` / `defconfig` documents, ignoring comments & ordering.
pub fn diff_kconfig(left: &KconfigDocument, right: &KconfigDocument) -> KconfigDiff {
    let lmap: BTreeMap<&str, &KconfigEntry> =
        left.entries.iter().map(|e| (e.symbol.as_str(), e)).collect();
    let rmap: BTreeMap<&str, &KconfigEntry> =
        right.entries.iter().map(|e| (e.symbol.as_str(), e)).collect();

    let mut all_keys: Vec<&str> = lmap.keys().chain(rmap.keys()).copied().collect();
    all_keys.sort_unstable();
    all_keys.dedup();

    let mut items = Vec::new();
    let (mut added, mut removed, mut enabled, mut disabled, mut changed) = (0, 0, 0, 0, 0);

    for sym in all_keys {
        match (lmap.get(sym), rmap.get(sym)) {
            (None, Some(r)) => {
                added += 1;
                items.push(KconfigDiffItem {
                    symbol: sym.to_owned(),
                    kind: "added".to_owned(),
                    left_value: None,
                    right_value: Some(r.value.clone()),
                    section: r.section.clone(),
                });
            }
            (Some(l), None) => {
                removed += 1;
                items.push(KconfigDiffItem {
                    symbol: sym.to_owned(),
                    kind: "removed".to_owned(),
                    left_value: Some(l.value.clone()),
                    right_value: None,
                    section: l.section.clone(),
                });
            }
            (Some(l), Some(r)) if l.value != r.value => {
                let kind = if l.state == "n" && (r.state == "y" || r.state == "m") {
                    enabled += 1;
                    "enabled"
                } else if (l.state == "y" || l.state == "m") && r.state == "n" {
                    disabled += 1;
                    "disabled"
                } else {
                    changed += 1;
                    "changed"
                };
                items.push(KconfigDiffItem {
                    symbol: sym.to_owned(),
                    kind: kind.to_owned(),
                    left_value: Some(l.value.clone()),
                    right_value: Some(r.value.clone()),
                    section: if !r.section.is_empty() {
                        r.section.clone()
                    } else {
                        l.section.clone()
                    },
                });
            }
            _ => {}
        }
    }

    KconfigDiff {
        added,
        removed,
        enabled,
        disabled,
        changed,
        items,
    }
}

fn parse_dotconfig(text: &str, file_bytes: u64) -> KconfigDocument {
    let mut entries = Vec::new();
    let mut section = String::new();
    let mut banner: Option<String> = None;
    let (mut enabled_y, mut enabled_m, mut disabled_n, mut value_entries) = (0, 0, 0, 0);

    for (idx, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix('#') {
            let comment = rest.trim();
            if let Some(sym) = comment.strip_suffix(" is not set") {
                let sym = sym.trim();
                if is_config_ident(sym) {
                    disabled_n += 1;
                    entries.push(KconfigEntry {
                        symbol: sym.to_owned(),
                        state: "n".to_owned(),
                        value: "n".to_owned(),
                        section: section.clone(),
                        line: idx + 1,
                        depends_on: Vec::new(),
                        selects: Vec::new(),
                    });
                    continue;
                }
            }
            if banner.is_none()
                && (comment.contains("Linux/")
                    || comment.contains("U-Boot")
                    || comment.contains("Zephyr")
                    || comment.contains("NuttX")
                    || comment.contains("Configuration"))
                && !comment.starts_with("Automatically generated")
            {
                banner = Some(comment.to_owned());
            } else if !comment.is_empty()
                && !comment.starts_with("Automatically generated")
                && !comment.starts_with("end of ")
                && !comment.chars().all(|c| c == '-' || c == '=' || c == '#')
            {
                section = comment.to_owned();
            }
            continue;
        }

        if let Some((lhs, rhs)) = line.split_once('=') {
            let sym = lhs.trim();
            let val = rhs.trim();
            if is_config_ident(sym) {
                let state = match val {
                    "y" => {
                        enabled_y += 1;
                        "y"
                    }
                    "m" => {
                        enabled_m += 1;
                        "m"
                    }
                    "n" => {
                        disabled_n += 1;
                        "n"
                    }
                    _ => {
                        value_entries += 1;
                        "value"
                    }
                };
                entries.push(KconfigEntry {
                    symbol: sym.to_owned(),
                    state: state.to_owned(),
                    value: val.to_owned(),
                    section: section.clone(),
                    line: idx + 1,
                    depends_on: Vec::new(),
                    selects: Vec::new(),
                });
            }
        }
    }

    KconfigDocument {
        format: "dotconfig".to_owned(),
        banner,
        file_bytes,
        total_entries: entries.len(),
        enabled_y,
        enabled_m,
        disabled_n,
        value_entries,
        entries,
    }
}

fn parse_kconfig_source(text: &str, file_bytes: u64) -> KconfigDocument {
    let mut entries: Vec<KconfigEntry> = Vec::new();
    let mut section = String::new();
    let mut cur: Option<KconfigEntry> = None;

    for (idx, raw) in text.lines().enumerate() {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some(m) = trimmed.strip_prefix("menu ") {
            section = m.trim().trim_matches('"').to_owned();
            continue;
        }
        if let Some(sym) = trimmed
            .strip_prefix("config ")
            .or_else(|| trimmed.strip_prefix("menuconfig "))
        {
            if let Some(prev) = cur.take() {
                entries.push(prev);
            }
            let sym = sym.split_whitespace().next().unwrap_or("").to_owned();
            cur = Some(KconfigEntry {
                symbol: sym,
                state: "bool".to_owned(),
                value: String::new(),
                section: section.clone(),
                line: idx + 1,
                depends_on: Vec::new(),
                selects: Vec::new(),
            });
            continue;
        }
        if let Some(ref mut entry) = cur {
            for ty in ["bool", "tristate", "int", "hex", "string"] {
                if trimmed == ty || trimmed.starts_with(&format!("{ty} ")) || trimmed.starts_with(&format!("{ty}\t")) {
                    entry.state = ty.to_owned();
                    break;
                }
            }
            if let Some(def) = trimmed.strip_prefix("default ") {
                if entry.value.is_empty() {
                    entry.value = def.trim().to_owned();
                }
            } else if let Some(dep) = trimmed.strip_prefix("depends on ") {
                entry.depends_on.push(dep.trim().to_owned());
            } else if let Some(sel) = trimmed.strip_prefix("select ") {
                entry.selects.push(sel.trim().to_owned());
            }
        }
    }
    if let Some(last) = cur {
        entries.push(last);
    }

    KconfigDocument {
        format: "kconfig-source".to_owned(),
        banner: None,
        file_bytes,
        total_entries: entries.len(),
        enabled_y: 0,
        enabled_m: 0,
        disabled_n: 0,
        value_entries: entries.len(),
        entries,
    }
}

fn is_config_ident(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_dotconfig_and_computes_semantic_diff() {
        let cfg_a = r#"
# Linux/arm64 6.12.0 Kernel Configuration
# General setup
CONFIG_SMP=y
CONFIG_MODULES=m
# CONFIG_DEBUG_INFO is not set
CONFIG_HZ=250
CONFIG_OLD_OPT=y
"#;
        let cfg_b = r#"
# General setup
CONFIG_HZ=1000
CONFIG_DEBUG_INFO=y
# CONFIG_SMP is not set
CONFIG_MODULES=m
CONFIG_NEW_DRIVER=y
"#;
        let a = parse_kconfig(cfg_a, cfg_a.len() as u64).unwrap();
        let b = parse_kconfig(cfg_b, cfg_b.len() as u64).unwrap();
        assert_eq!(a.enabled_y, 2);
        assert_eq!(a.enabled_m, 1);
        assert_eq!(a.disabled_n, 1);
        let d = diff_kconfig(&a, &b);
        assert_eq!(d.enabled, 1); // DEBUG_INFO
        assert_eq!(d.disabled, 1); // SMP
        assert_eq!(d.changed, 1); // HZ
        assert_eq!(d.added, 1); // NEW_DRIVER
        assert_eq!(d.removed, 1); // OLD_OPT
    }
}
