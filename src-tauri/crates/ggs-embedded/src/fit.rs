//! U-Boot FIT Image (`.itb` binary FDT & `.its` source) inspector.
//!
//! Directly reuses [`ggs_dts::parse`] to decode both binary flattened device tree FIT
//! blobs (`.itb`) and text image tree sources (`.its`), supporting standard embedded-data
//! FIT v1 and external-data (`data-offset`/`data-position`/`data-size`) FIT v2 images.

use ggs_dts::{DtsNode, DtsProperty, DtsValue};
use serde::Serialize;

/// Maximum FIT file size accepted (128 MiB — `.itb` can embed full kernels/initrds).
pub const MAX_FIT_FILE: u64 = 128 * 1024 * 1024;

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FitDocument {
    pub format: String,
    /// `"itb"` (binary FDT) or `"its"` (source)
    pub source_kind: String,
    pub file_bytes: u64,
    pub description: String,
    pub timestamp: Option<u64>,
    pub default_config: Option<String>,
    pub images: Vec<FitImage>,
    pub configurations: Vec<FitConfiguration>,
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FitImage {
    pub name: String,
    pub description: String,
    pub image_type: String,
    pub arch: String,
    pub os: String,
    pub compression: String,
    pub load_address: Option<u64>,
    pub entry_address: Option<u64>,
    pub data_size: Option<u64>,
    pub data_offset: Option<u64>,
    pub hashes: Vec<FitHash>,
    pub signatures: Vec<FitSignature>,
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FitHash {
    pub name: String,
    pub algo: String,
    pub value: String,
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FitSignature {
    pub name: String,
    pub algo: String,
    pub key_name_hint: String,
    pub sign_images: Vec<String>,
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FitConfiguration {
    pub name: String,
    pub description: String,
    pub kernel: Option<String>,
    pub fdt: Option<String>,
    pub ramdisk: Option<String>,
    pub firmware: Option<String>,
    pub loadables: Vec<String>,
    pub signatures: Vec<FitSignature>,
}

/// Parse a U-Boot FIT `.itb` blob or `.its` source into structured images & configurations.
pub fn parse_fit(bytes: &[u8]) -> Result<FitDocument, String> {
    let dts = ggs_dts::parse(bytes, bytes.len() as u64)?;
    let source_kind = if dts.format == "dtb" { "itb" } else { "its" };
    let root = &dts.root;

    let description = prop_str(root, "description").unwrap_or_default();
    let timestamp = prop_u64(root, "timestamp");

    let mut images = Vec::new();
    if let Some(images_node) = root.children.iter().find(|c| c.name == "images") {
        for img in &images_node.children {
            let mut hashes = Vec::new();
            let mut signatures = Vec::new();
            for sub in &img.children {
                if sub.name.starts_with("hash") {
                    hashes.push(FitHash {
                        name: sub.name.clone(),
                        algo: prop_str(sub, "algo").unwrap_or_default(),
                        value: prop_hex_or_str(sub, "value").unwrap_or_default(),
                    });
                } else if sub.name.starts_with("signature") {
                    signatures.push(parse_sig(sub));
                }
            }
            let data_size = prop_u64(img, "data-size").or_else(|| {
                img.properties
                    .iter()
                    .find(|p| p.name == "data")
                    .map(|p| p.values.iter().map(dts_val_byte_len).sum())
            });
            let data_offset = prop_u64(img, "data-position").or_else(|| prop_u64(img, "data-offset"));

            images.push(FitImage {
                name: img.name.clone(),
                description: prop_str(img, "description").unwrap_or_default(),
                image_type: prop_str(img, "type").unwrap_or_default(),
                arch: prop_str(img, "arch").unwrap_or_default(),
                os: prop_str(img, "os").unwrap_or_default(),
                compression: prop_str(img, "compression").unwrap_or_else(|| "none".to_owned()),
                load_address: prop_u64(img, "load"),
                entry_address: prop_u64(img, "entry"),
                data_size,
                data_offset,
                hashes,
                signatures,
            });
        }
    }

    let mut default_config = None;
    let mut configurations = Vec::new();
    if let Some(cfg_node) = root.children.iter().find(|c| c.name == "configurations") {
        default_config = prop_str(cfg_node, "default");
        for cfg in &cfg_node.children {
            let signatures = cfg
                .children
                .iter()
                .filter(|c| c.name.starts_with("signature"))
                .map(parse_sig)
                .collect();
            configurations.push(FitConfiguration {
                name: cfg.name.clone(),
                description: prop_str(cfg, "description").unwrap_or_default(),
                kernel: prop_str(cfg, "kernel"),
                fdt: prop_str(cfg, "fdt"),
                ramdisk: prop_str(cfg, "ramdisk"),
                firmware: prop_str(cfg, "firmware"),
                loadables: prop_str_list(cfg, "loadables"),
                signatures,
            });
        }
    }

    Ok(FitDocument {
        format: "fit".to_owned(),
        source_kind: source_kind.to_owned(),
        file_bytes: bytes.len() as u64,
        description,
        timestamp,
        default_config,
        images,
        configurations,
    })
}

fn parse_sig(node: &DtsNode) -> FitSignature {
    FitSignature {
        name: node.name.clone(),
        algo: prop_str(node, "algo").unwrap_or_default(),
        key_name_hint: prop_str(node, "key-name-hint").unwrap_or_default(),
        sign_images: prop_str_list(node, "sign-images"),
    }
}

fn find_prop<'a>(node: &'a DtsNode, name: &str) -> Option<&'a DtsProperty> {
    node.properties.iter().find(|p| p.name == name)
}

fn dts_val_text(v: &DtsValue) -> &str {
    match v {
        DtsValue::Str { text }
        | DtsValue::Cell { text }
        | DtsValue::Bytes { text }
        | DtsValue::Ref { text } => text.as_str(),
    }
}

fn dts_val_byte_len(v: &DtsValue) -> u64 {
    match v {
        DtsValue::Cell { .. } => 4,
        DtsValue::Bytes { text } => text.split_whitespace().count() as u64,
        DtsValue::Str { text } | DtsValue::Ref { text } => text.len() as u64,
    }
}

fn prop_str(node: &DtsNode, name: &str) -> Option<String> {
    let p = find_prop(node, name)?;
    p.values.first().map(|v| dts_val_text(v).to_owned())
}

fn prop_str_list(node: &DtsNode, name: &str) -> Vec<String> {
    let Some(p) = find_prop(node, name) else {
        return Vec::new();
    };
    p.values.iter().map(|v| dts_val_text(v).to_owned()).collect()
}

fn prop_hex_or_str(node: &DtsNode, name: &str) -> Option<String> {
    let p = find_prop(node, name)?;
    Some(
        p.values
            .iter()
            .map(dts_val_text)
            .collect::<Vec<_>>()
            .join(" "),
    )
}

fn prop_u64(node: &DtsNode, name: &str) -> Option<u64> {
    let p = find_prop(node, name)?;
    let cells: Vec<u64> = p
        .values
        .iter()
        .flat_map(|v| {
            dts_val_text(v)
                .trim()
                .trim_start_matches('<')
                .trim_end_matches('>')
                .split_whitespace()
                .filter_map(|tok| {
                    if let Some(hex) = tok.strip_prefix("0x").or_else(|| tok.strip_prefix("0X")) {
                        u64::from_str_radix(hex, 16).ok()
                    } else {
                        tok.parse::<u64>().ok()
                    }
                })
                .collect::<Vec<_>>()
        })
        .collect();
    match cells.as_slice() {
        [v] => Some(*v),
        [hi, lo] => Some((*hi << 32) | (*lo & 0xFFFF_FFFF)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_uboot_its_source() {
        let its = r#"
/dts-v1/;
/ {
    description = "Embedded Linux FIT image";
    #address-cells = <1>;
    images {
        kernel-1 {
            description = "Linux kernel";
            type = "kernel";
            arch = "arm64";
            os = "linux";
            compression = "gzip";
            load = <0x40200000>;
            entry = <0x40200000>;
            hash-1 {
                algo = "sha256";
            };
        };
        fdt-1 {
            description = "Board DTB";
            type = "flat_dt";
            arch = "arm64";
            compression = "none";
        };
    };
    configurations {
        default = "conf-1";
        conf-1 {
            description = "Default Boot";
            kernel = "kernel-1";
            fdt = "fdt-1";
            signature-1 {
                algo = "sha256,rsa2048";
                key-name-hint = "prod-key";
                sign-images = "kernel", "fdt";
            };
        };
    };
};
"#;
        let doc = parse_fit(its.as_bytes()).unwrap();
        assert_eq!(doc.source_kind, "its");
        assert_eq!(doc.default_config.as_deref(), Some("conf-1"));
        assert_eq!(doc.images.len(), 2);
        assert_eq!(doc.images[0].load_address, Some(0x4020_0000));
        assert_eq!(doc.images[0].hashes[0].algo, "sha256");
        assert_eq!(doc.configurations.len(), 1);
        assert_eq!(doc.configurations[0].signatures[0].key_name_hint, "prod-key");
    }
}
