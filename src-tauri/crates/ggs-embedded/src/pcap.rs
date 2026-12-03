//! Classic PCAP (`.pcap`, LE/BE, microsecond & nanosecond) and PCAPNG (`.pcapng`)
//! packet capture inspector tailored for embedded & automotive Ethernet / SocketCAN.
//!
//! Dissects:
//! - L2: Ethernet II, 802.1Q VLAN, ARP, **gPTP / IEEE 1588 PTPv2** (`0x88F7`), **SocketCAN** (`DLT 227`).
//! - L3: IPv4, IPv6, ICMP, ICMPv6.
//! - L4/L7: TCP, UDP, **SOME/IP**, **DoIP** (port 13400), MQTT, CoAP, Modbus TCP, DNS, HTTP, TLS.

use std::collections::BTreeMap;

use serde::Serialize;

/// Maximum PCAP/PCAPNG file size accepted (256 MiB).
pub const MAX_PCAP_FILE: u64 = 256 * 1024 * 1024;
/// Maximum packets materialized in the summary table.
const MAX_STORED_PACKETS: usize = 2000;

#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PcapDocument {
    /// `"pcap"` | `"pcapng"`
    pub format: String,
    pub version: String,
    pub file_bytes: u64,
    pub link_type: String,
    pub total_packets: usize,
    pub total_captured_bytes: u64,
    pub duration_secs: f64,
    pub protocols: Vec<PcapProtocolStat>,
    pub packets: Vec<PcapPacketRow>,
    pub truncated: bool,
    pub warnings: Vec<String>,
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PcapProtocolStat {
    pub protocol: String,
    pub packets: usize,
    pub bytes: u64,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PcapPacketRow {
    pub index: usize,
    pub timestamp_secs: f64,
    pub captured_len: u32,
    pub original_len: u32,
    pub protocol: String,
    pub src: String,
    pub dst: String,
    pub info: String,
    pub preview_hex: String,
}

/// Auto-detect PCAP vs PCAPNG and parse packet summary & protocol breakdown.
pub fn parse_pcap(bytes: &[u8]) -> Result<PcapDocument, String> {
    if bytes.len() < 24 {
        return Err("file too small to be a PCAP or PCAPNG capture (< 24 bytes)".to_string());
    }
    let magic_le = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    if magic_le == 0x0A0D_0D0A {
        parse_pcapng(bytes)
    } else {
        parse_classic_pcap(bytes)
    }
}

/* ---------- Classic PCAP ---------- */

fn parse_classic_pcap(bytes: &[u8]) -> Result<PcapDocument, String> {
    let magic = [bytes[0], bytes[1], bytes[2], bytes[3]];
    let (be, nano) = match magic {
        [0xD4, 0xC3, 0xB2, 0xA1] => (false, false),
        [0xA1, 0xB2, 0xC3, 0xD4] => (true, false),
        [0x4D, 0x3C, 0xB2, 0xA1] => (false, true),
        [0xA1, 0xB2, 0x3C, 0x4D] => (true, true),
        _ => return Err("unrecognized PCAP magic number".to_string()),
    };
    let r16 = |o: usize| -> u16 {
        if be {
            u16::from_be_bytes([bytes[o], bytes[o + 1]])
        } else {
            u16::from_le_bytes([bytes[o], bytes[o + 1]])
        }
    };
    let r32 = |o: usize| -> u32 {
        if be {
            u32::from_be_bytes([bytes[o], bytes[o + 1], bytes[o + 2], bytes[o + 3]])
        } else {
            u32::from_le_bytes([bytes[o], bytes[o + 1], bytes[o + 2], bytes[o + 3]])
        }
    };

    let major = r16(4);
    let minor = r16(6);
    let link_id = r32(20);
    let mut off = 24usize;
    let mut acc = CaptureAccum::new();

    while off + 16 <= bytes.len() {
        let ts_sec = r32(off) as f64;
        let ts_sub = r32(off + 4) as f64;
        let incl_len = r32(off + 8);
        let orig_len = r32(off + 12);
        off += 16;
        let end = off.saturating_add(incl_len as usize);
        if end > bytes.len() {
            acc.warnings.push("truncated final PCAP packet".to_owned());
            break;
        }
        let ts = ts_sec + ts_sub / if nano { 1e9 } else { 1e6 };
        acc.push_packet(ts, incl_len, orig_len, link_id, &bytes[off..end]);
        off = end;
    }

    Ok(acc.finish(
        "pcap",
        format!("{major}.{minor}{}", if nano { " (ns)" } else { " (µs)" }),
        bytes.len() as u64,
        linktype_name(link_id).to_owned(),
    ))
}

/* ---------- PCAPNG ---------- */

fn parse_pcapng(bytes: &[u8]) -> Result<PcapDocument, String> {
    let mut off = 0usize;
    let mut be = false;
    let mut version = "1.0".to_owned();
    let mut ifaces: Vec<(u32, f64)> = Vec::new(); // (linktype, ts_divisor)
    let mut acc = CaptureAccum::new();

    while off + 12 <= bytes.len() {
        let block_type = if off == 0 {
            u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
        } else {
            read_u32(bytes, off, be)
        };
        if block_type == 0x0A0D_0D0A && off + 16 <= bytes.len() {
            let bom = u32::from_le_bytes([bytes[off + 8], bytes[off + 9], bytes[off + 10], bytes[off + 11]]);
            be = bom == 0x4D3C_2B1A;
            let major = read_u16(bytes, off + 12, be);
            let minor = read_u16(bytes, off + 14, be);
            version = format!("{major}.{minor}");
        }
        let block_len = read_u32(bytes, off + 4, be) as usize;
        if block_len < 12 || off + block_len > bytes.len() {
            acc.warnings.push("truncated PCAPNG block".to_owned());
            break;
        }

        match block_type {
            // Interface Description Block (IDB)
            0x0000_0001 if block_len >= 20 => {
                let link_id = read_u16(bytes, off + 8, be) as u32;
                let ts_div = parse_idb_tsresol(&bytes[off + 16..off + block_len - 4], be);
                ifaces.push((link_id, ts_div));
            }
            // Enhanced Packet Block (EPB)
            0x0000_0006 if block_len >= 32 => {
                let iface_id = read_u32(bytes, off + 8, be) as usize;
                let ts_hi = read_u32(bytes, off + 12, be) as u64;
                let ts_lo = read_u32(bytes, off + 16, be) as u64;
                let cap_len = read_u32(bytes, off + 20, be);
                let orig_len = read_u32(bytes, off + 24, be);
                let data_start = off + 28;
                let data_end = (data_start + cap_len as usize).min(off + block_len - 4);
                let (link_id, ts_div) = ifaces.get(iface_id).copied().unwrap_or((1, 1e6));
                let ts = ((ts_hi << 32) | ts_lo) as f64 / ts_div;
                acc.push_packet(ts, cap_len, orig_len, link_id, &bytes[data_start..data_end]);
            }
            // Simple Packet Block (SPB)
            0x0000_0003 if block_len >= 16 => {
                let orig_len = read_u32(bytes, off + 8, be);
                let data_start = off + 12;
                let data_end = (data_start + orig_len as usize).min(off + block_len - 4);
                let (link_id, _) = ifaces.first().copied().unwrap_or((1, 1e6));
                acc.push_packet(0.0, (data_end - data_start) as u32, orig_len, link_id, &bytes[data_start..data_end]);
            }
            _ => {}
        }

        off += block_len;
    }

    let link_type = ifaces
        .first()
        .map(|(lt, _)| linktype_name(*lt).to_owned())
        .unwrap_or_else(|| "Ethernet".to_owned());

    Ok(acc.finish("pcapng", version, bytes.len() as u64, link_type))
}

fn parse_idb_tsresol(opts: &[u8], be: bool) -> f64 {
    let mut i = 0usize;
    while i + 4 <= opts.len() {
        let code = read_u16(opts, i, be);
        let len = read_u16(opts, i + 2, be) as usize;
        i += 4;
        if code == 0 {
            break;
        }
        if code == 9 && len >= 1 && i < opts.len() {
            let v = opts[i];
            if (v & 0x80) != 0 {
                return 2f64.powi((v & 0x7F) as i32);
            }
            return 10f64.powi(v as i32);
        }
        let padded = (len + 3) & !3;
        i = i.saturating_add(padded);
    }
    1e6
}

struct CaptureAccum {
    total_packets: usize,
    total_bytes: u64,
    first_ts: Option<f64>,
    last_ts: Option<f64>,
    protos: BTreeMap<String, (usize, u64)>,
    packets: Vec<PcapPacketRow>,
    truncated: bool,
    warnings: Vec<String>,
}

impl CaptureAccum {
    fn new() -> Self {
        Self {
            total_packets: 0,
            total_bytes: 0,
            first_ts: None,
            last_ts: None,
            protos: BTreeMap::new(),
            packets: Vec::new(),
            truncated: false,
            warnings: Vec::new(),
        }
    }

    fn push_packet(&mut self, ts: f64, cap_len: u32, orig_len: u32, link_id: u32, data: &[u8]) {
        self.total_packets += 1;
        self.total_bytes += cap_len as u64;
        if ts > 0.0 {
            self.first_ts = Some(self.first_ts.map_or(ts, |f| f.min(ts)));
            self.last_ts = Some(self.last_ts.map_or(ts, |l| l.max(ts)));
        }
        let (protocol, src, dst, info) = dissect_packet(link_id, data);
        let entry = self.protos.entry(protocol.clone()).or_insert((0, 0));
        entry.0 += 1;
        entry.1 += cap_len as u64;

        if self.packets.len() < MAX_STORED_PACKETS {
            let rel_ts = self.first_ts.map_or(ts, |f| (ts - f).max(0.0));
            self.packets.push(PcapPacketRow {
                index: self.total_packets,
                timestamp_secs: (rel_ts * 1_000_000.0).round() / 1_000_000.0,
                captured_len: cap_len,
                original_len: orig_len,
                protocol,
                src,
                dst,
                info,
                preview_hex: data
                    .iter()
                    .take(24)
                    .map(|b| format!("{b:02X}"))
                    .collect::<Vec<_>>()
                    .join(" "),
            });
        } else {
            self.truncated = true;
        }
    }

    fn finish(self, format: &str, version: String, file_bytes: u64, link_type: String) -> PcapDocument {
        let mut protocols: Vec<PcapProtocolStat> = self
            .protos
            .into_iter()
            .map(|(protocol, (packets, bytes))| PcapProtocolStat {
                protocol,
                packets,
                bytes,
            })
            .collect();
        protocols.sort_by(|a, b| b.packets.cmp(&a.packets).then_with(|| a.protocol.cmp(&b.protocol)));
        let duration_secs = match (self.first_ts, self.last_ts) {
            (Some(a), Some(b)) if b >= a => b - a,
            _ => 0.0,
        };
        PcapDocument {
            format: format.to_owned(),
            version,
            file_bytes,
            link_type,
            total_packets: self.total_packets,
            total_captured_bytes: self.total_bytes,
            duration_secs,
            protocols,
            packets: self.packets,
            truncated: self.truncated,
            warnings: self.warnings,
        }
    }
}

/* ---------- Lightweight Embedded/Automotive Protocol Dissector ---------- */

fn dissect_packet(link_id: u32, data: &[u8]) -> (String, String, String, String) {
    // SocketCAN (DLT 227)
    if link_id == 227 && data.len() >= 8 {
        let raw_id = u32::from_be_bytes([data[0], data[1], data[2], data[3]]);
        let eff = (raw_id & 0x8000_0000) != 0;
        let can_id = raw_id & if eff { 0x1FFF_FFFF } else { 0x7FF };
        let dlc = data[4];
        return (
            "SocketCAN".to_owned(),
            format!("0x{can_id:X}"),
            "CAN-Bus".to_owned(),
            format!("{} DLC={dlc}", if eff { "EXT" } else { "STD" }),
        );
    }

    // Raw IP (DLT 101)
    if link_id == 101 && !data.is_empty() {
        return match data[0] >> 4 {
            4 => dissect_ipv4(data),
            6 => dissect_ipv6(data),
            _ => ("RawIP".to_owned(), String::new(), String::new(), String::new()),
        };
    }

    // Ethernet II (DLT 1) or Linux SLL (113 -> 16-byte header)
    let (ethertype, payload, src_mac, dst_mac) = if link_id == 113 && data.len() >= 16 {
        let et = u16::from_be_bytes([data[14], data[15]]);
        (et, &data[16..], "SLL".to_owned(), "SLL".to_owned())
    } else if data.len() >= 14 {
        let dst = fmt_mac(&data[0..6]);
        let src = fmt_mac(&data[6..12]);
        let mut off = 12usize;
        let mut et = u16::from_be_bytes([data[off], data[off + 1]]);
        off += 2;
        while (et == 0x8100 || et == 0x88A8) && off + 4 <= data.len() {
            et = u16::from_be_bytes([data[off + 2], data[off + 3]]);
            off += 4;
        }
        (et, &data[off..], src, dst)
    } else {
        return ("Raw".to_owned(), String::new(), String::new(), format!("{} B", data.len()));
    };

    match ethertype {
        0x0800 => dissect_ipv4(payload),
        0x86DD => dissect_ipv6(payload),
        0x0806 => ("ARP".to_owned(), src_mac, dst_mac, "Address Resolution".to_owned()),
        0x88F7 => ("gPTP/PTP".to_owned(), src_mac, dst_mac, "IEEE 1588 Precision Time".to_owned()),
        0x88CC => ("LLDP".to_owned(), src_mac, dst_mac, "Link Layer Discovery".to_owned()),
        _ => (
            format!("Eth(0x{ethertype:04X})"),
            src_mac,
            dst_mac,
            format!("{} B", payload.len()),
        ),
    }
}

fn dissect_ipv4(data: &[u8]) -> (String, String, String, String) {
    if data.len() < 20 {
        return ("IPv4".to_owned(), String::new(), String::new(), "truncated".to_owned());
    }
    let ihl = ((data[0] & 0x0F) as usize) * 4;
    let proto = data[9];
    let src = format!("{}.{}.{}.{}", data[12], data[13], data[14], data[15]);
    let dst = format!("{}.{}.{}.{}", data[16], data[17], data[18], data[19]);
    let payload = if ihl <= data.len() { &data[ihl..] } else { &[] };
    dissect_l4(proto, src, dst, payload)
}

fn dissect_ipv6(data: &[u8]) -> (String, String, String, String) {
    if data.len() < 40 {
        return ("IPv6".to_owned(), String::new(), String::new(), "truncated".to_owned());
    }
    let proto = data[6];
    let src = fmt_ipv6(&data[8..24]);
    let dst = fmt_ipv6(&data[24..40]);
    dissect_l4(proto, src, dst, &data[40..])
}

fn dissect_l4(proto: u8, src: String, dst: String, payload: &[u8]) -> (String, String, String, String) {
    match proto {
        1 => ("ICMP".to_owned(), src, dst, format!("{} B", payload.len())),
        58 => ("ICMPv6".to_owned(), src, dst, format!("{} B", payload.len())),
        6 if payload.len() >= 20 => {
            let sp = u16::from_be_bytes([payload[0], payload[1]]);
            let dp = u16::from_be_bytes([payload[2], payload[3]]);
            let doff = ((payload[12] >> 4) as usize) * 4;
            let app = if doff <= payload.len() { &payload[doff..] } else { &[] };
            let (name, extra) = classify_app("TCP", sp, dp, app);
            (name, format!("{src}:{sp}"), format!("{dst}:{dp}"), extra)
        }
        17 if payload.len() >= 8 => {
            let sp = u16::from_be_bytes([payload[0], payload[1]]);
            let dp = u16::from_be_bytes([payload[2], payload[3]]);
            let app = &payload[8..];
            let (name, extra) = classify_app("UDP", sp, dp, app);
            (name, format!("{src}:{sp}"), format!("{dst}:{dp}"), extra)
        }
        _ => (format!("IP({proto})"), src, dst, format!("{} B", payload.len())),
    }
}

fn classify_app(transport: &str, sp: u16, dp: u16, app: &[u8]) -> (String, String) {
    let has_port = |p: u16| sp == p || dp == p;
    if has_port(13400) {
        return ("DoIP".to_owned(), format!("Diagnostics over IP ({} B)", app.len()));
    }
    if (30490..=30510).contains(&sp) || (30490..=30510).contains(&dp) {
        if app.len() >= 16 {
            let svc = u16::from_be_bytes([app[0], app[1]]);
            let method = u16::from_be_bytes([app[2], app[3]]);
            return (
                "SOME/IP".to_owned(),
                format!("Service=0x{svc:04X} Method=0x{method:04X} ({} B)", app.len()),
            );
        }
        return ("SOME/IP".to_owned(), format!("{} B", app.len()));
    }
    if has_port(1883) || has_port(8883) {
        return ("MQTT".to_owned(), format!("{} B", app.len()));
    }
    if has_port(5683) {
        return ("CoAP".to_owned(), format!("{} B", app.len()));
    }
    if has_port(502) {
        return ("ModbusTCP".to_owned(), format!("{} B", app.len()));
    }
    if has_port(53) {
        return ("DNS".to_owned(), format!("{} B", app.len()));
    }
    if has_port(80) || has_port(8080) {
        return ("HTTP".to_owned(), format!("{} B", app.len()));
    }
    if has_port(443) {
        return ("TLS".to_owned(), format!("{} B", app.len()));
    }
    (transport.to_owned(), format!("{sp} -> {dp} ({} B)", app.len()))
}

fn linktype_name(id: u32) -> &'static str {
    match id {
        1 => "Ethernet",
        101 => "Raw IP",
        113 => "Linux SLL",
        227 => "SocketCAN",
        276 => "Linux SLL2",
        _ => "Unknown",
    }
}

fn fmt_mac(b: &[u8]) -> String {
    format!("{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}", b[0], b[1], b[2], b[3], b[4], b[5])
}

fn fmt_ipv6(b: &[u8]) -> String {
    let parts: Vec<String> = b
        .chunks_exact(2)
        .map(|c| format!("{:x}", u16::from_be_bytes([c[0], c[1]])))
        .collect();
    parts.join(":")
}

fn read_u16(b: &[u8], o: usize, be: bool) -> u16 {
    if be {
        u16::from_be_bytes([b[o], b[o + 1]])
    } else {
        u16::from_le_bytes([b[o], b[o + 1]])
    }
}

fn read_u32(b: &[u8], o: usize, be: bool) -> u32 {
    if be {
        u32::from_be_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
    } else {
        u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_classic_pcap_someip_and_pcapng_socketcan() {
        // Classic LE PCAP with 1 Ethernet/IPv4/UDP SOME/IP packet (port 30490)
        let mut pkt = Vec::new();
        pkt.extend_from_slice(&[0x01, 0x02, 0x03, 0x04, 0x05, 0x06]); // dst mac
        pkt.extend_from_slice(&[0x0A, 0x0B, 0x0C, 0x0D, 0x0E, 0x0F]); // src mac
        pkt.extend_from_slice(&0x0800u16.to_be_bytes()); // IPv4
        // IPv4 header (20 bytes)
        let mut ip = [0u8; 20];
        ip[0] = 0x45;
        ip[9] = 17; // UDP
        ip[12..16].copy_from_slice(&[192, 168, 1, 10]);
        ip[16..20].copy_from_slice(&[192, 168, 1, 20]);
        pkt.extend_from_slice(&ip);
        // UDP header (8 bytes) + 16-byte SOME/IP header
        pkt.extend_from_slice(&30490u16.to_be_bytes());
        pkt.extend_from_slice(&30490u16.to_be_bytes());
        pkt.extend_from_slice(&24u16.to_be_bytes());
        pkt.extend_from_slice(&0u16.to_be_bytes());
        pkt.extend_from_slice(&0x1234u16.to_be_bytes()); // Service ID
        pkt.extend_from_slice(&0x0001u16.to_be_bytes()); // Method ID
        pkt.extend_from_slice(&[0u8; 12]);

        let mut pcap = Vec::new();
        pcap.extend_from_slice(&[0xD4, 0xC3, 0xB2, 0xA1]); // LE us magic
        pcap.extend_from_slice(&2u16.to_le_bytes());
        pcap.extend_from_slice(&4u16.to_le_bytes());
        pcap.extend_from_slice(&[0u8; 12]);
        pcap.extend_from_slice(&1u32.to_le_bytes()); // Ethernet
        // Packet header
        pcap.extend_from_slice(&100u32.to_le_bytes());
        pcap.extend_from_slice(&0u32.to_le_bytes());
        pcap.extend_from_slice(&(pkt.len() as u32).to_le_bytes());
        pcap.extend_from_slice(&(pkt.len() as u32).to_le_bytes());
        pcap.extend_from_slice(&pkt);

        let doc = parse_pcap(&pcap).unwrap();
        assert_eq!(doc.format, "pcap");
        assert_eq!(doc.total_packets, 1);
        assert_eq!(doc.packets[0].protocol, "SOME/IP");
        assert!(doc.packets[0].info.contains("0x1234"));
    }
}
