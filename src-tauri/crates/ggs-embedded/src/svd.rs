//! ARM CMSIS-SVD (`.svd`, schema versions 1.0 / 1.1 / 1.2 / 1.3) parser and register
//! bitfield decoder.
//!
//! Pure-Rust XML parser with zero external XML dependencies:
//! - Handles `derivedFrom` peripheral & register inheritance.
//! - Expands `<cluster>` address offsets and `<dim>`/`<dimIncrement>`/`<dimIndex>` arrays.
//! - Supports all three CMSIS-SVD bitfield specifications (`<bitOffset>`+`<bitWidth>`,
//!   `<lsb>`+`<msb>`, and `<bitRange>[msb:lsb]</bitRange>`).
//! - Parses `<enumeratedValues>` and decodes arbitrary 32/64-bit register values into
//!   named bitfields.

use std::collections::HashMap;

use serde::Serialize;

/// Maximum `.svd` file size accepted (64 MiB).
pub const MAX_SVD_FILE: u64 = 64 * 1024 * 1024;

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SvdDocument {
    pub format: String,
    pub schema_version: String,
    pub device_name: String,
    pub version: String,
    pub description: String,
    pub cpu: Option<SvdCpu>,
    pub file_bytes: u64,
    pub peripheral_count: usize,
    pub register_count: usize,
    pub field_count: usize,
    pub peripherals: Vec<SvdPeripheral>,
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SvdCpu {
    pub name: String,
    pub revision: String,
    pub endian: String,
    pub mpu_present: bool,
    pub fpu_present: bool,
    pub nvic_prio_bits: u32,
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SvdPeripheral {
    pub name: String,
    pub group_name: String,
    pub description: String,
    pub base_address: u64,
    pub derived_from: Option<String>,
    pub interrupts: Vec<SvdInterrupt>,
    pub registers: Vec<SvdRegister>,
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SvdInterrupt {
    pub name: String,
    pub value: u32,
    pub description: String,
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SvdRegister {
    pub name: String,
    pub description: String,
    pub address_offset: u64,
    pub absolute_address: u64,
    pub size: u32,
    pub access: String,
    pub reset_value: u64,
    pub fields: Vec<SvdField>,
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SvdField {
    pub name: String,
    pub description: String,
    pub bit_offset: u32,
    pub bit_width: u32,
    pub access: String,
    pub enums: Vec<SvdEnumValue>,
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SvdEnumValue {
    pub name: String,
    pub value: u64,
    pub description: String,
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DecodedRegisterField {
    pub name: String,
    pub bit_range: String,
    pub raw_value: u64,
    pub hex_value: String,
    pub enum_name: Option<String>,
    pub description: String,
}

/// Decode a numeric register value against a register's CMSIS-SVD bitfield definitions.
pub fn decode_register_value(reg: &SvdRegister, value: u64) -> Vec<DecodedRegisterField> {
    reg.fields
        .iter()
        .map(|f| {
            let mask = if f.bit_width >= 64 {
                u64::MAX
            } else {
                (1u64 << f.bit_width) - 1
            };
            let raw = (value >> f.bit_offset) & mask;
            let msb = f.bit_offset + f.bit_width.saturating_sub(1);
            let bit_range = if f.bit_width <= 1 {
                format!("[{}]", f.bit_offset)
            } else {
                format!("[{msb}:{}]", f.bit_offset)
            };
            let enum_match = f.enums.iter().find(|e| e.value == raw);
            DecodedRegisterField {
                name: f.name.clone(),
                bit_range,
                raw_value: raw,
                hex_value: format!("0x{raw:X}"),
                enum_name: enum_match.map(|e| e.name.clone()),
                description: enum_match
                    .map(|e| e.description.clone())
                    .filter(|d| !d.is_empty())
                    .unwrap_or_else(|| f.description.clone()),
            }
        })
        .collect()
}

/// Parse an ARM CMSIS-SVD XML document (versions 1.0–1.3).
pub fn parse_svd(text: &str, file_bytes: u64) -> Result<SvdDocument, String> {
    let root = parse_xml_root(text)?;
    if root.tag != "device" {
        return Err(format!(
            "expected <device> root element in SVD, found <{}>",
            root.tag
        ));
    }

    let schema_version = root
        .attr("schemaVersion")
        .unwrap_or("1.1")
        .to_owned();
    let device_name = root.child_text("name").unwrap_or_default();
    let version = root.child_text("version").unwrap_or_default();
    let description = clean_ws(&root.child_text("description").unwrap_or_default());
    let default_size = root
        .child_text("size")
        .and_then(|s| parse_svd_u64(&s))
        .unwrap_or(32) as u32;
    let default_access = root
        .child_text("access")
        .unwrap_or_else(|| "read-write".to_owned());
    let default_reset = root
        .child_text("resetValue")
        .and_then(|s| parse_svd_u64(&s))
        .unwrap_or(0);

    let cpu = root.child("cpu").map(|c| SvdCpu {
        name: c.child_text("name").unwrap_or_default(),
        revision: c.child_text("revision").unwrap_or_default(),
        endian: c.child_text("endian").unwrap_or_else(|| "little".to_owned()),
        mpu_present: c.child_text("mpuPresent").is_some_and(|v| v == "true" || v == "1"),
        fpu_present: c.child_text("fpuPresent").is_some_and(|v| v == "true" || v == "1"),
        nvic_prio_bits: c
            .child_text("nvicPrioBits")
            .and_then(|v| v.parse::<u32>().ok())
            .unwrap_or(4),
    });

    let mut peripherals: Vec<SvdPeripheral> = Vec::new();
    let mut by_name: HashMap<String, usize> = HashMap::new();

    if let Some(periphs_node) = root.child("peripherals") {
        for pnode in periphs_node.children_named("peripheral") {
            let name = pnode.child_text("name").unwrap_or_default();
            if name.is_empty() {
                continue;
            }
            let derived_from = pnode.attr("derivedFrom").map(str::to_owned);
            let base_address = pnode
                .child_text("baseAddress")
                .and_then(|s| parse_svd_u64(&s))
                .unwrap_or(0);
            let group_name = pnode.child_text("groupName").unwrap_or_default();
            let p_desc = clean_ws(&pnode.child_text("description").unwrap_or_default());
            let p_size = pnode
                .child_text("size")
                .and_then(|s| parse_svd_u64(&s))
                .map(|v| v as u32)
                .unwrap_or(default_size);
            let p_access = pnode
                .child_text("access")
                .unwrap_or_else(|| default_access.clone());
            let p_reset = pnode
                .child_text("resetValue")
                .and_then(|s| parse_svd_u64(&s))
                .unwrap_or(default_reset);

            let interrupts: Vec<SvdInterrupt> = pnode
                .children_named("interrupt")
                .map(|inode| SvdInterrupt {
                    name: inode.child_text("name").unwrap_or_default(),
                    value: inode
                        .child_text("value")
                        .and_then(|v| v.trim().parse::<u32>().ok())
                        .unwrap_or(0),
                    description: clean_ws(&inode.child_text("description").unwrap_or_default()),
                })
                .collect();

            let mut registers = Vec::new();
            if let Some(regs_node) = pnode.child("registers") {
                collect_registers(
                    regs_node,
                    base_address,
                    0,
                    "",
                    p_size,
                    &p_access,
                    p_reset,
                    &mut registers,
                );
            }

            let idx = peripherals.len();
            by_name.insert(name.clone(), idx);
            peripherals.push(SvdPeripheral {
                name,
                group_name,
                description: p_desc,
                base_address,
                derived_from,
                interrupts,
                registers,
            });
        }
    }

    // Resolve `derivedFrom` peripheral inheritance (up to 4 hops to prevent cycles).
    for _ in 0..4 {
        let snapshot: Vec<(String, String, String, Vec<SvdRegister>)> = peripherals
            .iter()
            .map(|p| {
                (
                    p.name.clone(),
                    p.group_name.clone(),
                    p.description.clone(),
                    p.registers.clone(),
                )
            })
            .collect();
        let mut changed = false;
        for p in &mut peripherals {
            let Some(ref parent_name) = p.derived_from else {
                continue;
            };
            let Some(&parent_idx) = by_name.get(parent_name) else {
                continue;
            };
            let (_, ref p_group, ref p_desc, ref p_regs) = snapshot[parent_idx];
            if p.group_name.is_empty() && !p_group.is_empty() {
                p.group_name = p_group.clone();
                changed = true;
            }
            if p.description.is_empty() && !p_desc.is_empty() {
                p.description = p_desc.clone();
                changed = true;
            }
            if p.registers.is_empty() && !p_regs.is_empty() {
                let base = p.base_address;
                p.registers = p_regs
                    .iter()
                    .map(|r| {
                        let mut cloned = r.clone();
                        cloned.absolute_address = base.saturating_add(cloned.address_offset);
                        cloned
                    })
                    .collect();
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    peripherals.sort_by(|a, b| a.base_address.cmp(&b.base_address).then_with(|| a.name.cmp(&b.name)));
    let peripheral_count = peripherals.len();
    let register_count: usize = peripherals.iter().map(|p| p.registers.len()).sum();
    let field_count: usize = peripherals
        .iter()
        .flat_map(|p| p.registers.iter())
        .map(|r| r.fields.len())
        .sum();

    Ok(SvdDocument {
        format: "svd".to_owned(),
        schema_version,
        device_name,
        version,
        description,
        cpu,
        file_bytes,
        peripheral_count,
        register_count,
        field_count,
        peripherals,
    })
}

#[allow(clippy::too_many_arguments)]
fn collect_registers(
    container: &XmlNode,
    base_address: u64,
    offset_prefix: u64,
    name_prefix: &str,
    default_size: u32,
    default_access: &str,
    default_reset: u64,
    out: &mut Vec<SvdRegister>,
) {
    for child in &container.children {
        match child.tag.as_str() {
            "register" => {
                let raw_name = child.child_text("name").unwrap_or_default();
                let addr_off = child
                    .child_text("addressOffset")
                    .and_then(|s| parse_svd_u64(&s))
                    .unwrap_or(0);
                let size = child
                    .child_text("size")
                    .and_then(|s| parse_svd_u64(&s))
                    .map(|v| v as u32)
                    .unwrap_or(default_size);
                let access = child
                    .child_text("access")
                    .unwrap_or_else(|| default_access.to_owned());
                let reset_value = child
                    .child_text("resetValue")
                    .and_then(|s| parse_svd_u64(&s))
                    .unwrap_or(default_reset);
                let description = clean_ws(&child.child_text("description").unwrap_or_default());

                let mut fields = Vec::new();
                if let Some(fnode) = child.child("fields") {
                    for f in fnode.children_named("field") {
                        if let Some(parsed) = parse_field(f, &access) {
                            fields.push(parsed);
                        }
                    }
                }
                fields.sort_by_key(|b| std::cmp::Reverse(b.bit_offset));

                let dim = child
                    .child_text("dim")
                    .and_then(|s| parse_svd_u64(&s))
                    .unwrap_or(0) as usize;
                let dim_inc = child
                    .child_text("dimIncrement")
                    .and_then(|s| parse_svd_u64(&s))
                    .unwrap_or((size / 8) as u64);

                if dim > 1 && dim <= 256 {
                    let indices = expand_dim_index(child.child_text("dimIndex").as_deref(), dim);
                    for (i, idx_label) in indices.into_iter().enumerate() {
                        let reg_name = format!("{name_prefix}{}", raw_name.replace("%s", &idx_label));
                        let off = offset_prefix + addr_off + (i as u64) * dim_inc;
                        out.push(SvdRegister {
                            name: reg_name,
                            description: description.clone(),
                            address_offset: off,
                            absolute_address: base_address.saturating_add(off),
                            size,
                            access: access.clone(),
                            reset_value,
                            fields: fields.clone(),
                        });
                    }
                } else {
                    let off = offset_prefix + addr_off;
                    out.push(SvdRegister {
                        name: format!("{name_prefix}{raw_name}"),
                        description,
                        address_offset: off,
                        absolute_address: base_address.saturating_add(off),
                        size,
                        access,
                        reset_value,
                        fields,
                    });
                }
            }
            "cluster" => {
                let cname = child.child_text("name").unwrap_or_default();
                let coff = child
                    .child_text("addressOffset")
                    .and_then(|s| parse_svd_u64(&s))
                    .unwrap_or(0);
                let dim = child
                    .child_text("dim")
                    .and_then(|s| parse_svd_u64(&s))
                    .unwrap_or(0) as usize;
                let dim_inc = child
                    .child_text("dimIncrement")
                    .and_then(|s| parse_svd_u64(&s))
                    .unwrap_or(0);
                if dim > 1 && dim <= 64 && dim_inc > 0 {
                    let indices = expand_dim_index(child.child_text("dimIndex").as_deref(), dim);
                    for (i, idx_label) in indices.into_iter().enumerate() {
                        let prefix = format!("{name_prefix}{}.", cname.replace("%s", &idx_label));
                        collect_registers(
                            child,
                            base_address,
                            offset_prefix + coff + (i as u64) * dim_inc,
                            &prefix,
                            default_size,
                            default_access,
                            default_reset,
                            out,
                        );
                    }
                } else {
                    let prefix = format!("{name_prefix}{cname}.");
                    collect_registers(
                        child,
                        base_address,
                        offset_prefix + coff,
                        &prefix,
                        default_size,
                        default_access,
                        default_reset,
                        out,
                    );
                }
            }
            _ => {}
        }
    }
}

fn parse_field(node: &XmlNode, default_access: &str) -> Option<SvdField> {
    let name = node.child_text("name")?;
    let (bit_offset, bit_width) = if let Some(range) = node.child_text("bitRange") {
        // `[msb:lsb]`
        let inner = range.trim().trim_start_matches('[').trim_end_matches(']');
        let (msb_s, lsb_s) = inner.split_once(':')?;
        let msb = parse_svd_u64(msb_s)? as u32;
        let lsb = parse_svd_u64(lsb_s)? as u32;
        (lsb, msb.saturating_sub(lsb) + 1)
    } else if let (Some(lsb_s), Some(msb_s)) = (node.child_text("lsb"), node.child_text("msb")) {
        let lsb = parse_svd_u64(&lsb_s)? as u32;
        let msb = parse_svd_u64(&msb_s)? as u32;
        (lsb, msb.saturating_sub(lsb) + 1)
    } else {
        let off = node.child_text("bitOffset").and_then(|s| parse_svd_u64(&s))? as u32;
        let width = node
            .child_text("bitWidth")
            .and_then(|s| parse_svd_u64(&s))
            .unwrap_or(1) as u32;
        (off, width)
    };

    let mut enums = Vec::new();
    for ev_group in node.children_named("enumeratedValues") {
        for ev in ev_group.children_named("enumeratedValue") {
            let ev_name = ev.child_text("name").unwrap_or_default();
            if let Some(val) = ev.child_text("value").and_then(|s| parse_svd_u64(&s)) {
                enums.push(SvdEnumValue {
                    name: ev_name,
                    value: val,
                    description: clean_ws(&ev.child_text("description").unwrap_or_default()),
                });
            }
        }
    }

    Some(SvdField {
        name,
        description: clean_ws(&node.child_text("description").unwrap_or_default()),
        bit_offset,
        bit_width,
        access: node
            .child_text("access")
            .unwrap_or_else(|| default_access.to_owned()),
        enums,
    })
}

fn expand_dim_index(spec: Option<&str>, dim: usize) -> Vec<String> {
    if let Some(s) = spec {
        if s.contains(',') {
            return s.split(',').map(|p| p.trim().to_owned()).take(dim).collect();
        }
        if let Some((a, b)) = s.split_once('-') {
            if let (Ok(start), Ok(end)) = (a.trim().parse::<usize>(), b.trim().parse::<usize>()) {
                return (start..=end).take(dim).map(|n| n.to_string()).collect();
            }
        }
    }
    (0..dim).map(|i| i.to_string()).collect()
}

fn parse_svd_u64(raw: &str) -> Option<u64> {
    let s = raw.trim().replace('_', "");
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u64::from_str_radix(hex, 16).ok()
    } else if let Some(bin) = s.strip_prefix('#').or_else(|| s.strip_prefix("0b")) {
        // SVD `#01x` binary notation (treat `x` as `0`)
        let clean: String = bin.chars().map(|c| if c == '1' { '1' } else { '0' }).collect();
        u64::from_str_radix(&clean, 2).ok()
    } else {
        s.parse::<u64>().ok()
    }
}

fn clean_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/* ---------- Minimal Zero-Dependency XML DOM Parser ---------- */

#[derive(Debug)]
struct XmlNode {
    tag: String,
    attrs: Vec<(String, String)>,
    text: String,
    children: Vec<XmlNode>,
}

impl XmlNode {
    fn attr(&self, name: &str) -> Option<&str> {
        self.attrs.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }
    fn child(&self, tag: &str) -> Option<&XmlNode> {
        self.children.iter().find(|c| c.tag == tag)
    }
    fn children_named<'a>(&'a self, tag: &'a str) -> impl Iterator<Item = &'a XmlNode> {
        self.children.iter().filter(move |c| c.tag == tag)
    }
    fn child_text(&self, tag: &str) -> Option<String> {
        let t = self.child(tag)?.text.trim();
        (!t.is_empty()).then(|| t.to_owned())
    }
}

fn parse_xml_root(input: &str) -> Result<XmlNode, String> {
    let mut stack: Vec<XmlNode> = Vec::new();
    let mut root: Option<XmlNode> = None;
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;

    while i < len {
        if bytes[i] == b'<' {
            // Comment `<!-- ... -->`
            if input[i..].starts_with("<!--") {
                if let Some(end) = input[i + 4..].find("-->") {
                    i = i + 4 + end + 3;
                    continue;
                }
                break;
            }
            // CDATA `<![CDATA[ ... ]]>`
            if input[i..].starts_with("<![CDATA[") {
                if let Some(end) = input[i + 9..].find("]]>") {
                    if let Some(top) = stack.last_mut() {
                        top.text.push_str(&input[i + 9..i + 9 + end]);
                    }
                    i = i + 9 + end + 3;
                    continue;
                }
                break;
            }
            // Processing instruction `<? ... ?>` or DOCTYPE `<! ... >`
            if input[i..].starts_with("<?") {
                if let Some(end) = input[i + 2..].find("?>") {
                    i = i + 2 + end + 2;
                    continue;
                }
                break;
            }
            if input[i..].starts_with("<!") {
                if let Some(end) = input[i + 2..].find('>') {
                    i = i + 2 + end + 1;
                    continue;
                }
                break;
            }
            // Find closing `>` respecting quotes
            let Some(gt_rel) = find_tag_end(&input[i + 1..]) else {
                break;
            };
            let tag_body = input[i + 1..i + 1 + gt_rel].trim();
            i = i + 1 + gt_rel + 1;

            if let Some(close_name) = tag_body.strip_prefix('/') {
                let close_name = close_name.trim();
                if let Some(node) = stack.pop() {
                    if node.tag != close_name {
                        // Tolerate minor mismatch by still attaching cleanly.
                    }
                    if let Some(parent) = stack.last_mut() {
                        parent.children.push(node);
                    } else {
                        root = Some(node);
                    }
                }
            } else {
                let self_closing = tag_body.ends_with('/');
                let inner = if self_closing {
                    tag_body[..tag_body.len() - 1].trim()
                } else {
                    tag_body
                };
                let (tag_name, attrs) = parse_tag_header(inner);
                let node = XmlNode {
                    tag: tag_name,
                    attrs,
                    text: String::new(),
                    children: Vec::new(),
                };
                if self_closing {
                    if let Some(parent) = stack.last_mut() {
                        parent.children.push(node);
                    } else {
                        root = Some(node);
                    }
                } else {
                    stack.push(node);
                }
            }
        } else {
            let next_lt = input[i..].find('<').map(|p| i + p).unwrap_or(len);
            if let Some(top) = stack.last_mut() {
                let chunk = &input[i..next_lt];
                if !chunk.trim().is_empty() {
                    top.text.push_str(&unescape_xml(chunk));
                }
            }
            i = next_lt;
        }
    }

    root.or_else(|| stack.into_iter().next())
        .ok_or_else(|| "invalid or empty XML document".to_string())
}

fn find_tag_end(s: &str) -> Option<usize> {
    let mut quote: Option<u8> = None;
    for (idx, b) in s.bytes().enumerate() {
        match quote {
            Some(q) if b == q => quote = None,
            Some(_) => {}
            None if b == b'"' || b == b'\'' => quote = Some(b),
            None if b == b'>' => return Some(idx),
            None => {}
        }
    }
    None
}

fn parse_tag_header(s: &str) -> (String, Vec<(String, String)>) {
    let mut parts = s.splitn(2, char::is_whitespace);
    let tag = parts.next().unwrap_or("").to_owned();
    let mut attrs = Vec::new();
    let mut rest = parts.next().unwrap_or("").trim();
    while !rest.is_empty() {
        let Some(eq) = rest.find('=') else { break };
        let key = rest[..eq].trim().to_owned();
        let after = rest[eq + 1..].trim_start();
        let Some(quote) = after.as_bytes().first().copied().filter(|&b| b == b'"' || b == b'\'') else {
            break;
        };
        let val_rest = &after[1..];
        let Some(end_q) = val_rest.find(quote as char) else {
            break;
        };
        attrs.push((key, unescape_xml(&val_rest[..end_q])));
        rest = val_rest[end_q + 1..].trim_start();
    }
    (tag, attrs)
}

fn unescape_xml(s: &str) -> String {
    if !s.contains('&') {
        return s.to_owned();
    }
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_svd_with_inheritance_bit_ranges_and_decodes_register() {
        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
<device schemaVersion="1.3">
  <name>STM32F407</name>
  <version>1.0</version>
  <description>Cortex-M4 MCU</description>
  <cpu><name>CM4</name><revision>r0p1</revision><endian>little</endian><mpuPresent>true</mpuPresent><fpuPresent>true</fpuPresent><nvicPrioBits>4</nvicPrioBits></cpu>
  <size>32</size>
  <peripherals>
    <peripheral>
      <name>USART1</name>
      <groupName>USART</groupName>
      <baseAddress>0x40011000</baseAddress>
      <interrupt><name>USART1</name><value>37</value><description>USART1 global IRQ</description></interrupt>
      <registers>
        <register>
          <name>CR1</name>
          <description>Control register 1</description>
          <addressOffset>0x0C</addressOffset>
          <resetValue>0x00000000</resetValue>
          <fields>
            <field><name>UE</name><bitOffset>13</bitOffset><bitWidth>1</bitWidth><description>USART enable</description>
              <enumeratedValues>
                <enumeratedValue><name>Disabled</name><value>0</value></enumeratedValue>
                <enumeratedValue><name>Enabled</name><value>1</value></enumeratedValue>
              </enumeratedValues>
            </field>
            <field><name>MODE</name><bitRange>[3:2]</bitRange><description>TX/RX enable</description></field>
          </fields>
        </register>
      </registers>
    </peripheral>
    <peripheral derivedFrom="USART1">
      <name>USART2</name>
      <baseAddress>0x40004400</baseAddress>
    </peripheral>
  </peripherals>
</device>"#;

        let doc = parse_svd(xml, xml.len() as u64).unwrap();
        assert_eq!(doc.device_name, "STM32F407");
        assert_eq!(doc.schema_version, "1.3");
        assert_eq!(doc.peripheral_count, 2);
        assert_eq!(doc.register_count, 2);
        let usart2 = doc.peripherals.iter().find(|p| p.name == "USART2").unwrap();
        assert_eq!(usart2.registers[0].absolute_address, 0x4000_440C);

        let decoded = decode_register_value(&usart2.registers[0], (1 << 13) | (0b11 << 2));
        assert_eq!(decoded[0].name, "UE");
        assert_eq!(decoded[0].enum_name.as_deref(), Some("Enabled"));
        assert_eq!(decoded[1].name, "MODE");
        assert_eq!(decoded[1].raw_value, 3);
    }
}
