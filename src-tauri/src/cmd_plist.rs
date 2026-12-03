//! Apple Property List (`.plist`) editor backend (module 26): parses and writes
//! both XML and Binary (`bplist00`) property lists with full type fidelity (Dictionary,
//! Array, String, Boolean, Integer i64/u64, Real, Date, Data, and NSKeyedArchiver UID),
//! plus bidirectional XML source conversion for live preview and editing.

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use std::io::Cursor;
use std::time::SystemTime;

/// Cap at 32 MiB so a malformed huge file cannot exhaust memory.
const MAX_PLIST_FILE: u64 = 32 * 1024 * 1024;

/// One key-value entry in a plist Dictionary, preserving order for stable round-trips.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlistEntry {
    pub key: String,
    pub value: PlistNode,
}

/// Typed AST for any Apple Property List value.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum PlistNode {
    Dict { entries: Vec<PlistEntry> },
    Array { items: Vec<PlistNode> },
    String { value: String },
    Boolean { value: bool },
    /// Stored as decimal string so 64-bit signed/unsigned integers never lose precision in JS.
    Integer { value: String, unsigned: bool },
    Real { value: f64 },
    /// RFC 3339 UTC timestamp string (e.g. `2026-12-03T10:00:00Z`).
    Date { value: String },
    /// Standard base64 payload for binary `<data>` blobs.
    Data { base64: String },
    /// Binary plist `CF$UID` reference (used by `NSKeyedArchiver`).
    Uid { value: u64 },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlistOpenResult {
    /// `"xml"` or `"binary"`
    pub format: String,
    pub size: u64,
    pub node_count: usize,
    pub root: PlistNode,
    /// Pretty-formatted XML representation (even when the file on disk is binary).
    pub xml: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlistSaveResult {
    pub format: String,
    pub size: u64,
    pub xml: String,
}

fn detect_format(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(b"bplist") {
        "binary"
    } else {
        "xml"
    }
}

fn value_to_node(value: &plist::Value) -> PlistNode {
    match value {
        plist::Value::Dictionary(dict) => PlistNode::Dict {
            entries: dict
                .iter()
                .map(|(k, v)| PlistEntry {
                    key: k.clone(),
                    value: value_to_node(v),
                })
                .collect(),
        },
        plist::Value::Array(arr) => PlistNode::Array {
            items: arr.iter().map(value_to_node).collect(),
        },
        plist::Value::String(s) => PlistNode::String { value: s.clone() },
        plist::Value::Boolean(b) => PlistNode::Boolean { value: *b },
        plist::Value::Integer(int) => {
            if let Some(i) = int.as_signed() {
                PlistNode::Integer {
                    value: i.to_string(),
                    unsigned: false,
                }
            } else if let Some(u) = int.as_unsigned() {
                PlistNode::Integer {
                    value: u.to_string(),
                    unsigned: true,
                }
            } else {
                PlistNode::Integer {
                    value: "0".to_owned(),
                    unsigned: false,
                }
            }
        }
        plist::Value::Real(r) => PlistNode::Real { value: *r },
        plist::Value::Date(d) => PlistNode::Date {
            value: d.to_xml_format(),
        },
        plist::Value::Data(bytes) => PlistNode::Data {
            base64: base64::engine::general_purpose::STANDARD.encode(bytes),
        },
        plist::Value::Uid(uid) => PlistNode::Uid { value: uid.get() },
        _ => PlistNode::String {
            value: String::new(),
        },
    }
}

fn node_to_value(node: &PlistNode) -> Result<plist::Value, String> {
    match node {
        PlistNode::Dict { entries } => {
            let mut dict = plist::Dictionary::new();
            for entry in entries {
                dict.insert(entry.key.clone(), node_to_value(&entry.value)?);
            }
            Ok(plist::Value::Dictionary(dict))
        }
        PlistNode::Array { items } => {
            let mut arr = Vec::with_capacity(items.len());
            for item in items {
                arr.push(node_to_value(item)?);
            }
            Ok(plist::Value::Array(arr))
        }
        PlistNode::String { value } => Ok(plist::Value::String(value.clone())),
        PlistNode::Boolean { value } => Ok(plist::Value::Boolean(*value)),
        PlistNode::Integer { value, unsigned } => {
            let trimmed = value.trim();
            if *unsigned {
                let u = trimmed
                    .parse::<u64>()
                    .map_err(|e| format!("Invalid unsigned integer '{trimmed}': {e}"))?;
                Ok(plist::Value::Integer(plist::Integer::from(u)))
            } else if let Ok(i) = trimmed.parse::<i64>() {
                Ok(plist::Value::Integer(plist::Integer::from(i)))
            } else if let Ok(u) = trimmed.parse::<u64>() {
                Ok(plist::Value::Integer(plist::Integer::from(u)))
            } else {
                Err(format!("Invalid integer '{trimmed}'"))
            }
        }
        PlistNode::Real { value } => {
            if !value.is_finite() {
                return Err(format!("Real value must be finite (got {value})"));
            }
            Ok(plist::Value::Real(*value))
        }
        PlistNode::Date { value } => {
            let trimmed = value.trim();
            if trimmed.is_empty() {
                return Ok(plist::Value::Date(plist::Date::from(SystemTime::now())));
            }
            let parsed = plist::Date::from_xml_format(trimmed)
                .map_err(|e| format!("Invalid ISO-8601 date '{trimmed}': {e}"))?;
            Ok(plist::Value::Date(parsed))
        }
        PlistNode::Data { base64 } => {
            let cleaned: String = base64.chars().filter(|c| !c.is_whitespace()).collect();
            let decoded = base64::engine::general_purpose::STANDARD
                .decode(&cleaned)
                .map_err(|e| format!("Invalid Base64 data: {e}"))?;
            Ok(plist::Value::Data(decoded))
        }
        PlistNode::Uid { value } => Ok(plist::Value::Uid(plist::Uid::new(*value))),
    }
}

fn count_nodes(node: &PlistNode) -> usize {
    match node {
        PlistNode::Dict { entries } => {
            1 + entries.iter().map(|e| count_nodes(&e.value)).sum::<usize>()
        }
        PlistNode::Array { items } => 1 + items.iter().map(count_nodes).sum::<usize>(),
        _ => 1,
    }
}

/// XML plists cannot directly encode binary `CF$UID` values; match Apple `plutil -convert xml1`
/// by representing a UID as `<dict><key>CF$UID</key><integer>N</integer></dict>` for XML output.
fn convert_uids_for_xml(value: &plist::Value) -> plist::Value {
    match value {
        plist::Value::Uid(uid) => {
            let mut d = plist::Dictionary::new();
            d.insert(
                "CF$UID".to_owned(),
                plist::Value::Integer(plist::Integer::from(uid.get())),
            );
            plist::Value::Dictionary(d)
        }
        plist::Value::Dictionary(dict) => {
            let mut out = plist::Dictionary::new();
            for (k, v) in dict {
                out.insert(k.clone(), convert_uids_for_xml(v));
            }
            plist::Value::Dictionary(out)
        }
        plist::Value::Array(arr) => {
            plist::Value::Array(arr.iter().map(convert_uids_for_xml).collect())
        }
        other => other.clone(),
    }
}

fn serialize_xml_string(value: &plist::Value) -> Result<String, String> {
    let mut buf = Vec::new();
    let xml_safe = convert_uids_for_xml(value);
    xml_safe
        .to_writer_xml(&mut buf)
        .map_err(|e| format!("XML plist serialize failed: {e}"))?;
    String::from_utf8(buf).map_err(|e| format!("XML plist UTF-8 error: {e}"))
}

fn parse_bytes(bytes: &[u8]) -> Result<PlistOpenResult, String> {
    let size = bytes.len() as u64;
    if bytes.iter().all(|b| b.is_ascii_whitespace()) {
        let root = PlistNode::Dict { entries: vec![] };
        let xml = serialize_xml_string(&plist::Value::Dictionary(plist::Dictionary::new()))?;
        return Ok(PlistOpenResult {
            format: "xml".to_owned(),
            size,
            node_count: 1,
            root,
            xml,
        });
    }
    let format = detect_format(bytes).to_owned();
    let value = plist::Value::from_reader(Cursor::new(bytes))
        .map_err(|e| format!("Failed to parse plist: {e}"))?;
    let root = value_to_node(&value);
    let node_count = count_nodes(&root);
    let xml = if format == "xml" {
        String::from_utf8(bytes.to_vec()).unwrap_or_else(|_| serialize_xml_string(&value).unwrap_or_default())
    } else {
        serialize_xml_string(&value)?
    };
    Ok(PlistOpenResult {
        format,
        size,
        node_count,
        root,
        xml,
    })
}

/// Reads and parses a `.plist` file (XML or Binary `bplist00`) into the typed editor tree.
#[tauri::command]
pub async fn plist_open(path: String) -> Result<PlistOpenResult, String> {
    let meta = std::fs::metadata(&path).map_err(|e| format!("{path}: {e}"))?;
    if meta.len() > MAX_PLIST_FILE {
        return Err(format!("{path}: exceeds the 32 MiB plist editor limit"));
    }
    let bytes = std::fs::read(&path).map_err(|e| format!("{path}: {e}"))?;
    tauri::async_runtime::spawn_blocking(move || parse_bytes(&bytes))
        .await
        .map_err(|e| e.to_string())?
}

/// Serializes the edited plist tree to XML or Binary (`bplist00`) and writes atomically.
#[tauri::command]
pub async fn plist_save(
    path: String,
    root: PlistNode,
    format: String,
) -> Result<PlistSaveResult, String> {
    let fmt = format.trim().to_ascii_lowercase();
    if fmt != "xml" && fmt != "binary" {
        return Err(format!("Unsupported plist format '{format}' (expected 'xml' or 'binary')"));
    }
    tauri::async_runtime::spawn_blocking(move || {
        let value = node_to_value(&root)?;
        let xml = serialize_xml_string(&value)?;
        let out_bytes = if fmt == "binary" {
            let mut buf = Vec::new();
            value
                .to_writer_binary(&mut buf)
                .map_err(|e| format!("Binary plist serialize failed: {e}"))?;
            buf
        } else {
            xml.as_bytes().to_vec()
        };
        ggs_base::fsx::atomic_write(std::path::Path::new(&path), &out_bytes)?;
        Ok(PlistSaveResult {
            format: fmt,
            size: out_bytes.len() as u64,
            xml,
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Parses an XML plist string into the typed editor tree (for Source -> Tree sync).
#[tauri::command]
pub async fn plist_parse_xml(xml: String) -> Result<PlistNode, String> {
    tauri::async_runtime::spawn_blocking(move || {
        if xml.trim().is_empty() {
            return Ok(PlistNode::Dict { entries: vec![] });
        }
        let value = plist::Value::from_reader_xml(Cursor::new(xml.as_bytes()))
            .map_err(|e| format!("Invalid XML plist: {e}"))?;
        Ok(value_to_node(&value))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Serializes the typed editor tree into a formatted XML plist string (for Tree -> Source sync).
#[tauri::command]
pub async fn plist_to_xml(root: PlistNode) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let value = node_to_value(&root)?;
        serialize_xml_string(&value)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_tree() -> PlistNode {
        PlistNode::Dict {
            entries: vec![
                PlistEntry {
                    key: "CFBundleName".into(),
                    value: PlistNode::String {
                        value: "Git Graph Studio".into(),
                    },
                },
                PlistEntry {
                    key: "Enabled".into(),
                    value: PlistNode::Boolean { value: true },
                },
                PlistEntry {
                    key: "Count".into(),
                    value: PlistNode::Integer {
                        value: "-42".into(),
                        unsigned: false,
                    },
                },
                PlistEntry {
                    key: "BigUnsigned".into(),
                    value: PlistNode::Integer {
                        value: "18446744073709551615".into(),
                        unsigned: true,
                    },
                },
                PlistEntry {
                    key: "Scale".into(),
                    value: PlistNode::Real { value: 2.5 },
                },
                PlistEntry {
                    key: "UpdatedAt".into(),
                    value: PlistNode::Date {
                        value: "2026-12-03T10:30:00Z".into(),
                    },
                },
                PlistEntry {
                    key: "Payload".into(),
                    value: PlistNode::Data {
                        base64: base64::engine::general_purpose::STANDARD.encode(b"\xde\xad\xbe\xef"),
                    },
                },
                PlistEntry {
                    key: "Items".into(),
                    value: PlistNode::Array {
                        items: vec![
                            PlistNode::String { value: "a".into() },
                            PlistNode::Integer {
                                value: "7".into(),
                                unsigned: false,
                            },
                        ],
                    },
                },
            ],
        }
    }

    #[test]
    fn xml_round_trip_preserves_all_types() {
        let tree = sample_tree();
        let val = node_to_value(&tree).unwrap();
        let xml = serialize_xml_string(&val).unwrap();
        let parsed = parse_bytes(xml.as_bytes()).unwrap();
        assert_eq!(parsed.format, "xml");
        assert_eq!(parsed.root, tree);
    }

    #[test]
    fn binary_round_trip_preserves_all_types_including_uid() {
        let mut tree = sample_tree();
        if let PlistNode::Dict { ref mut entries } = tree {
            entries.push(PlistEntry {
                key: "CF$UID".into(),
                value: PlistNode::Uid { value: 19 },
            });
        }
        let val = node_to_value(&tree).unwrap();
        let mut bin = Vec::new();
        val.to_writer_binary(&mut bin).unwrap();
        assert!(bin.starts_with(b"bplist"));

        let parsed = parse_bytes(&bin).unwrap();
        assert_eq!(parsed.format, "binary");
        assert_eq!(parsed.root, tree);
        assert!(parsed.xml.contains("<plist"));
    }

    #[test]
    fn empty_file_opens_as_empty_xml_dict() {
        let parsed = parse_bytes(b"   \n\t").unwrap();
        assert_eq!(parsed.format, "xml");
        assert_eq!(parsed.root, PlistNode::Dict { entries: vec![] });
        assert_eq!(parsed.node_count, 1);
    }

    #[test]
    fn invalid_integer_and_base64_return_errors() {
        let bad_int = PlistNode::Integer {
            value: "not-a-number".into(),
            unsigned: false,
        };
        assert!(node_to_value(&bad_int).is_err());

        let bad_b64 = PlistNode::Data {
            base64: "!!!not-base64!!!".into(),
        };
        assert!(node_to_value(&bad_b64).is_err());
    }
}
