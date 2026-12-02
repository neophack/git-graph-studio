use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

/// Maximum concurrent connections handled by the in-process filtering proxy to prevent
/// thread exhaustion / DoS from runaway sandboxed processes.
const MAX_CONCURRENT_CONNS: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NetworkMode {
    All,
    External,
    Internal,
    None,
}

impl NetworkMode {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "all" | "full" | "any" => Some(Self::All),
            "external" | "internet" | "public" => Some(Self::External),
            "internal" | "lan" | "intranet" | "local" => Some(Self::Internal),
            "none" | "off" | "disabled" => Some(Self::None),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::External => "external",
            Self::Internal => "internal",
            Self::None => "none",
        }
    }

    pub fn needs_proxy(self) -> bool {
        matches!(self, Self::External | Self::Internal)
    }

    pub fn os_network_enabled(self) -> bool {
        !matches!(self, Self::None)
    }
}

fn is_internal_v4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_broadcast()
        || ip.is_multicast()
        // RFC 6598 CGNAT (100.64.0.0/10)
        || (o[0] == 100 && (o[1] & 0xc0) == 64)
        // IETF protocol / documentation / benchmarking / reserved
        || (o[0] == 192 && o[1] == 0 && (o[2] == 0 || o[2] == 2))
        || (o[0] == 198 && (o[1] == 18 || o[1] == 19))
        || (o[0] == 198 && o[1] == 51 && o[2] == 100)
        || (o[0] == 203 && o[1] == 0 && o[2] == 113)
        || o[0] >= 240
}

fn is_internal_v6(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_internal_v4(v4);
    }
    let s0 = ip.segments()[0];
    ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        // RFC 4193 Unique Local Address (fc00::/7)
        || (s0 & 0xfe00) == 0xfc00
        // Link-local (fe80::/10)
        || (s0 & 0xffc0) == 0xfe80
        // Deprecated site-local (fec0::/10)
        || (s0 & 0xffc0) == 0xfec0
}

pub fn is_internal_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_internal_v4(v4),
        IpAddr::V6(v6) => is_internal_v6(v6),
    }
}

pub fn ip_allowed_for_mode(ip: IpAddr, mode: NetworkMode) -> bool {
    match mode {
        NetworkMode::All => true,
        NetworkMode::None => false,
        NetworkMode::External => !is_internal_ip(ip),
        NetworkMode::Internal => is_internal_ip(ip),
    }
}

pub fn resolve_and_filter(
    host: &str,
    port: u16,
    mode: NetworkMode,
) -> Result<Vec<SocketAddr>, String> {
    let trimmed = host.trim().trim_start_matches('[').trim_end_matches(']');
    if trimmed.is_empty() {
        return Err("empty target host".to_owned());
    }
    if let Ok(ip) = trimmed.parse::<IpAddr>() {
        if ip_allowed_for_mode(ip, mode) {
            return Ok(vec![SocketAddr::new(ip, port)]);
        }
        return Err(format!(
            "target {ip}:{port} blocked by sandbox network mode ({})",
            mode.as_str()
        ));
    }
    let addrs: Vec<SocketAddr> = (trimmed, port)
        .to_socket_addrs()
        .map_err(|e| format!("resolve {trimmed}:{port}: {e}"))?
        .collect();
    if addrs.is_empty() {
        return Err(format!("no addresses resolved for {trimmed}:{port}"));
    }
    for addr in &addrs {
        if !ip_allowed_for_mode(addr.ip(), mode) {
            return Err(format!(
                "target {trimmed} ({}) blocked by sandbox network mode ({})",
                addr.ip(),
                mode.as_str()
            ));
        }
    }
    Ok(addrs)
}

fn connect_first_reachable(addrs: &[SocketAddr], timeout: Duration) -> std::io::Result<TcpStream> {
    let mut last_err = None;
    for addr in addrs {
        match TcpStream::connect_timeout(addr, timeout) {
            Ok(stream) => return Ok(stream),
            Err(err) => last_err = Some(err),
        }
    }
    Err(last_err.unwrap_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::AddrNotAvailable, "no target addresses")
    }))
}

struct ConnGuard(Arc<AtomicUsize>);

impl Drop for ConnGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

pub fn start_filtering_proxy(mode: NetworkMode) -> Result<u16, String> {
    let listener = TcpListener::bind("127.0.0.1:0")
        .map_err(|e| format!("bind sandbox network proxy: {e}"))?;
    let port = listener
        .local_addr()
        .map_err(|e| format!("proxy local_addr: {e}"))?
        .port();
    let active = Arc::new(AtomicUsize::new(0));
    thread::spawn(move || {
        for incoming in listener.incoming() {
            let Ok(stream) = incoming else {
                continue;
            };
            let prev = active.fetch_add(1, Ordering::AcqRel);
            if prev >= MAX_CONCURRENT_CONNS {
                active.fetch_sub(1, Ordering::AcqRel);
                drop(stream);
                continue;
            }
            let guard = ConnGuard(Arc::clone(&active));
            thread::spawn(move || {
                let _guard = guard;
                let _ = handle_proxy_client(stream, mode);
            });
        }
    });
    Ok(port)
}

fn handle_proxy_client(mut client: TcpStream, mode: NetworkMode) -> std::io::Result<()> {
    let _ = client.set_nodelay(true);
    let _ = client.set_read_timeout(Some(Duration::from_secs(30)));
    let mut first = [0u8; 1];
    client.read_exact(&mut first)?;
    if first[0] == 0x05 {
        handle_socks5(client, mode)
    } else {
        handle_http_proxy(client, first[0], mode)
    }
}

fn handle_socks5(mut client: TcpStream, mode: NetworkMode) -> std::io::Result<()> {
    let mut nmethods = [0u8; 1];
    client.read_exact(&mut nmethods)?;
    let mut methods = vec![0u8; nmethods[0] as usize];
    client.read_exact(&mut methods)?;
    if !methods.contains(&0x00) {
        client.write_all(&[0x05, 0xff])?;
        return Ok(());
    }
    client.write_all(&[0x05, 0x00])?;

    let mut req_hdr = [0u8; 4];
    client.read_exact(&mut req_hdr)?;
    if req_hdr[0] != 0x05 || req_hdr[1] != 0x01 {
        client.write_all(&[0x05, 0x07, 0x00, 0x01, 0, 0, 0, 0, 0, 0])?;
        return Ok(());
    }
    let host = match req_hdr[3] {
        0x01 => {
            let mut b = [0u8; 4];
            client.read_exact(&mut b)?;
            Ipv4Addr::from(b).to_string()
        }
        0x03 => {
            let mut len = [0u8; 1];
            client.read_exact(&mut len)?;
            let mut buf = vec![0u8; len[0] as usize];
            client.read_exact(&mut buf)?;
            String::from_utf8_lossy(&buf).into_owned()
        }
        0x04 => {
            let mut b = [0u8; 16];
            client.read_exact(&mut b)?;
            Ipv6Addr::from(b).to_string()
        }
        _ => {
            client.write_all(&[0x05, 0x08, 0x00, 0x01, 0, 0, 0, 0, 0, 0])?;
            return Ok(());
        }
    };
    let mut port_bytes = [0u8; 2];
    client.read_exact(&mut port_bytes)?;
    let port = u16::from_be_bytes(port_bytes);

    let targets = match resolve_and_filter(&host, port, mode) {
        Ok(addrs) => addrs,
        Err(_) => {
            client.write_all(&[0x05, 0x02, 0x00, 0x01, 0, 0, 0, 0, 0, 0])?;
            return Ok(());
        }
    };
    let upstream = match connect_first_reachable(&targets, Duration::from_secs(15)) {
        Ok(s) => s,
        Err(_) => {
            client.write_all(&[0x05, 0x05, 0x00, 0x01, 0, 0, 0, 0, 0, 0])?;
            return Ok(());
        }
    };
    let _ = upstream.set_nodelay(true);
    let _ = client.set_read_timeout(None);
    client.write_all(&[0x05, 0x00, 0x00, 0x01, 0, 0, 0, 0, 0, 0])?;
    tunnel_bidirectional(client, upstream)
}

fn parse_host_port(authority: &str, default_port: u16) -> Option<(String, u16)> {
    let trimmed = authority.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix('[') {
        let (host, after) = rest.split_once(']')?;
        let port = if let Some(p) = after.strip_prefix(':') {
            p.parse::<u16>().ok()?
        } else {
            default_port
        };
        return Some((host.to_owned(), port));
    }
    if let Some((host, p)) = trimmed.rsplit_once(':') {
        if let Ok(port) = p.parse::<u16>() {
            return Some((host.to_owned(), port));
        }
    }
    Some((trimmed.to_owned(), default_port))
}

fn send_http_error(client: &mut TcpStream, status: &str, body: &str) -> std::io::Result<()> {
    let resp = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    client.write_all(resp.as_bytes())
}

/// Rewrite a plain-HTTP proxy request to origin-form and force `Connection: close` so
/// keep-alive pipelining cannot smuggle a second request to a blocked host without re-checking.
fn rewrite_plain_http_request(
    head_str: &str,
    method: &str,
    origin_path: &str,
    version: &str,
) -> String {
    let mut rebuilt = format!("{method} {origin_path} {version}\r\n");
    for line in head_str.split("\r\n").skip(1) {
        if line.is_empty() {
            continue;
        }
        if line.split_once(':').is_some_and(|(k, _)| {
            let key = k.trim();
            key.eq_ignore_ascii_case("proxy-connection") || key.eq_ignore_ascii_case("connection")
        }) {
            continue;
        }
        rebuilt.push_str(line);
        rebuilt.push_str("\r\n");
    }
    rebuilt.push_str("Connection: close\r\n\r\n");
    rebuilt
}

fn handle_http_proxy(
    mut client: TcpStream,
    first_byte: u8,
    mode: NetworkMode,
) -> std::io::Result<()> {
    const MAX_HEADER: usize = 64 * 1024;
    let mut buf = Vec::with_capacity(1024);
    buf.push(first_byte);
    let mut tmp = [0u8; 2048];
    let header_end = loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
        if buf.len() >= MAX_HEADER {
            return send_http_error(
                &mut client,
                "431 Request Header Fields Too Large",
                "headers too large",
            );
        }
        let n = client.read(&mut tmp)?;
        if n == 0 {
            return Ok(());
        }
        buf.extend_from_slice(&tmp[..n]);
    };

    let head_str = String::from_utf8_lossy(&buf[..header_end]);
    let mut lines = head_str.split("\r\n");
    let Some(req_line) = lines.next() else {
        return Ok(());
    };
    let mut parts = req_line.split_whitespace();
    let (Some(method), Some(target_uri), Some(version)) = (parts.next(), parts.next(), parts.next())
    else {
        return send_http_error(&mut client, "400 Bad Request", "malformed request line");
    };

    if method.eq_ignore_ascii_case("CONNECT") {
        let Some((host, port)) = parse_host_port(target_uri, 443) else {
            return send_http_error(&mut client, "400 Bad Request", "invalid CONNECT target");
        };
        let targets = match resolve_and_filter(&host, port, mode) {
            Ok(addrs) => addrs,
            Err(reason) => return send_http_error(&mut client, "403 Forbidden", &reason),
        };
        let upstream = match connect_first_reachable(&targets, Duration::from_secs(15)) {
            Ok(s) => s,
            Err(err) => {
                return send_http_error(
                    &mut client,
                    "502 Bad Gateway",
                    &format!("connect failed: {err}"),
                );
            }
        };
        let _ = upstream.set_nodelay(true);
        let _ = client.set_read_timeout(None);
        client.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")?;
        if buf.len() > header_end {
            let mut up = upstream.try_clone()?;
            up.write_all(&buf[header_end..])?;
        }
        return tunnel_bidirectional(client, upstream);
    }

    let (host_port_str, origin_path) = if let Some(rest) = target_uri
        .strip_prefix("http://")
        .or_else(|| target_uri.strip_prefix("HTTP://"))
    {
        match rest.find('/') {
            Some(idx) => (&rest[..idx], &rest[idx..]),
            None => (rest, "/"),
        }
    } else {
        let host_hdr = head_str
            .split("\r\n")
            .skip(1)
            .find_map(|l| {
                let (k, v) = l.split_once(':')?;
                k.trim().eq_ignore_ascii_case("host").then(|| v.trim())
            })
            .unwrap_or("");
        (host_hdr, target_uri)
    };
    let Some((host, port)) = parse_host_port(host_port_str, 80) else {
        return send_http_error(&mut client, "400 Bad Request", "missing target host");
    };
    let targets = match resolve_and_filter(&host, port, mode) {
        Ok(addrs) => addrs,
        Err(reason) => return send_http_error(&mut client, "403 Forbidden", &reason),
    };
    let mut upstream = match connect_first_reachable(&targets, Duration::from_secs(15)) {
        Ok(s) => s,
        Err(err) => {
            return send_http_error(
                &mut client,
                "502 Bad Gateway",
                &format!("connect failed: {err}"),
            );
        }
    };
    let _ = upstream.set_nodelay(true);
    let _ = client.set_read_timeout(None);

    let rebuilt = rewrite_plain_http_request(&head_str, method, origin_path, version);
    upstream.write_all(rebuilt.as_bytes())?;
    if buf.len() > header_end {
        upstream.write_all(&buf[header_end..])?;
    }
    tunnel_bidirectional(client, upstream)
}

fn tunnel_bidirectional(mut client: TcpStream, mut upstream: TcpStream) -> std::io::Result<()> {
    let mut c_read = client.try_clone()?;
    let mut u_write = upstream.try_clone()?;
    let t = thread::spawn(move || {
        let _ = std::io::copy(&mut c_read, &mut u_write);
        let _ = u_write.shutdown(std::net::Shutdown::Write);
    });
    let _ = std::io::copy(&mut upstream, &mut client);
    let _ = client.shutdown(std::net::Shutdown::Write);
    let _ = t.join();
    Ok(())
}

/// On macOS, tighten the Seatbelt profile generated by `hanafubuki-agent-sandbox` so
/// processes under `external` or `internal` network mode cannot bypass the local filtering
/// proxy with direct outbound sockets. Fails closed (`Err`) if a Seatbelt profile is present
/// but its network allow rules could not be replaced.
pub fn patch_macos_seatbelt_network(
    wrapped: &mut [String],
    mode: NetworkMode,
    proxy_port: u16,
) -> Result<(), String> {
    if !mode.needs_proxy() {
        return Ok(());
    }
    if wrapped.first().map(String::as_str) != Some("/usr/bin/sandbox-exec") {
        return Ok(());
    }
    let Some(p_idx) = wrapped.iter().position(|a| a == "-p") else {
        return Err("seatbelt invocation missing -p policy argument".to_owned());
    };
    let Some(policy) = wrapped.get_mut(p_idx + 1) else {
        return Err("seatbelt invocation missing policy body".to_owned());
    };
    let replacement = match mode {
        NetworkMode::External => format!(
            "(allow network-outbound (remote ip \"localhost:{proxy_port}\"))\n\
             (allow network-outbound (remote unix-socket))"
        ),
        NetworkMode::Internal => {
            "(allow network-outbound (remote ip \"localhost:*\"))\n\
             (allow network-outbound (remote unix-socket))\n\
             (allow network-inbound (local ip \"localhost:*\"))"
                .to_owned()
        }
        NetworkMode::All | NetworkMode::None => return Ok(()),
    };
    let needle = "(allow network-outbound)\n(allow network-inbound)";
    if policy.contains(needle) {
        *policy = policy.replace(needle, &replacement);
        return Ok(());
    }
    if policy.contains("(allow network-outbound)") {
        let mut updated = policy.replace("(allow network-outbound)", &replacement);
        updated = updated.replace("(allow network-inbound)\n", "");
        updated = updated.replace("(allow network-inbound)", "");
        *policy = updated;
        return Ok(());
    }
    Err(format!(
        "failed to tighten macOS Seatbelt network rules for mode {}",
        mode.as_str()
    ))
}

/// Environment variables directing sandboxed child processes through the local loopback
/// filtering proxy on `127.0.0.1:<port>`.
pub fn proxy_env_pairs(port: u16) -> Vec<(String, String)> {
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
    let endpoint = format!("http://{addr}");
    let entries = [
        ("http_proxy", endpoint.as_str()),
        ("https_proxy", endpoint.as_str()),
        ("all_proxy", endpoint.as_str()),
        ("no_proxy", ""),
    ];
    let mut pairs = Vec::with_capacity(entries.len() * 2);
    for (name, val) in entries {
        pairs.push((name.to_ascii_uppercase(), val.to_owned()));
        pairs.push((name.to_owned(), val.to_owned()));
    }
    pairs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_internal_and_external_ips() {
        assert!(is_internal_ip("127.0.0.1".parse().unwrap()));
        assert!(is_internal_ip("10.0.0.5".parse().unwrap()));
        assert!(is_internal_ip("172.16.1.2".parse().unwrap()));
        assert!(is_internal_ip("192.168.1.100".parse().unwrap()));
        assert!(is_internal_ip("100.64.0.1".parse().unwrap()));
        assert!(is_internal_ip("169.254.169.254".parse().unwrap()));
        assert!(is_internal_ip("::1".parse().unwrap()));
        assert!(is_internal_ip("fd12:3456:789a::1".parse().unwrap()));
        assert!(is_internal_ip("fe80::1".parse().unwrap()));
        assert!(is_internal_ip("::ffff:192.168.0.1".parse().unwrap()));

        assert!(!is_internal_ip("1.1.1.1".parse().unwrap()));
        assert!(!is_internal_ip("8.8.8.8".parse().unwrap()));
        assert!(!is_internal_ip("140.82.121.4".parse().unwrap()));
        assert!(!is_internal_ip("2606:4700:4700::1111".parse().unwrap()));
        assert!(!is_internal_ip("::ffff:8.8.8.8".parse().unwrap()));
    }

    #[test]
    fn filters_targets_by_network_mode() {
        assert!(resolve_and_filter("192.168.1.1", 80, NetworkMode::Internal).is_ok());
        assert!(resolve_and_filter("192.168.1.1", 80, NetworkMode::External).is_err());
        assert!(resolve_and_filter("127.0.0.1", 8080, NetworkMode::External).is_err());
        assert!(resolve_and_filter("1.1.1.1", 443, NetworkMode::External).is_ok());
        assert!(resolve_and_filter("1.1.1.1", 443, NetworkMode::Internal).is_err());
        assert!(resolve_and_filter("1.1.1.1", 443, NetworkMode::None).is_err());
    }

    #[test]
    fn patches_seatbelt_policy_for_external_and_internal_modes() {
        let base = vec![
            "/usr/bin/sandbox-exec".to_owned(),
            "-p".to_owned(),
            "(version 1)\n(allow network-outbound)\n(allow network-inbound)\n(allow file-read*)"
                .to_owned(),
            "--".to_owned(),
            "true".to_owned(),
        ];

        let mut ext = base.clone();
        patch_macos_seatbelt_network(&mut ext, NetworkMode::External, 45678).unwrap();
        assert!(ext[2].contains("(allow network-outbound (remote ip \"localhost:45678\"))"));
        assert!(!ext[2].contains("(allow network-outbound)\n"));
        assert!(!ext[2].contains("(allow network-inbound)"));

        let mut int = base;
        patch_macos_seatbelt_network(&mut int, NetworkMode::Internal, 45678).unwrap();
        assert!(int[2].contains("(allow network-outbound (remote ip \"localhost:*\"))"));
        assert!(int[2].contains("(allow network-inbound (local ip \"localhost:*\"))"));
        assert!(!int[2].contains("(allow network-outbound)\n"));

        let mut unpatchable = vec![
            "/usr/bin/sandbox-exec".to_owned(),
            "-p".to_owned(),
            "(version 1)\n(allow file-read*)".to_owned(),
            "--".to_owned(),
            "true".to_owned(),
        ];
        assert!(patch_macos_seatbelt_network(&mut unpatchable, NetworkMode::External, 45678).is_err());
    }

    #[test]
    fn rewrites_plain_http_proxy_headers_with_connection_close() {
        let raw = "GET http://example.com/a HTTP/1.1\r\nHost: example.com\r\nProxy-Connection: keep-alive\r\nConnection: keep-alive\r\nUser-Agent: test\r\n\r\n";
        let rebuilt = rewrite_plain_http_request(raw, "GET", "/a", "HTTP/1.1");
        assert!(rebuilt.starts_with("GET /a HTTP/1.1\r\n"));
        assert!(!rebuilt.to_ascii_lowercase().contains("proxy-connection"));
        assert!(!rebuilt.to_ascii_lowercase().contains("keep-alive"));
        assert!(rebuilt.ends_with("Connection: close\r\n\r\n"));
    }
}
