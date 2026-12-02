//! RFC 6238 TOTP (Google Authenticator compatible, SHA-1, 6 digits, 30 s period) plus
//! RFC 4648 Base32 encoding and terminal Unicode QR rendering.

use qrcode::render::unicode;
use qrcode::QrCode;

const BASE32_ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
pub const TOTP_PERIOD_SECS: u64 = 30;
pub const TOTP_DIGITS: u32 = 6;

/// Generate a fresh 160-bit Base32 TOTP secret (32 Base32 characters).
pub fn generate_secret() -> String {
    let raw = crate::util::random_bytes::<20>();
    base32_encode(&raw)
}

/// Standard `otpauth://` URI recognized by Google Authenticator and compatible apps.
pub fn otpauth_uri(secret: &str, account: &str) -> String {
    let clean_account = percent_encode_component(if account.trim().is_empty() {
        "GGS"
    } else {
        account.trim()
    });
    format!(
        "otpauth://totp/GGS%20Remote:{clean_account}?secret={secret}&issuer=GGS%20Remote&algorithm=SHA1&digits={TOTP_DIGITS}&period={TOTP_PERIOD_SECS}"
    )
}

/// Render a compact scannable QR code using Unicode half-block characters for terminals.
pub fn render_qr_terminal(text: &str) -> Option<String> {
    if text.is_empty() {
        return None;
    }
    let code = QrCode::new(text.as_bytes()).ok()?;
    Some(
        code.render::<unicode::Dense1x2>()
            .quiet_zone(true)
            .build(),
    )
}

/// Compute the 6-digit TOTP code for a given Unix timestamp.
pub fn totp_at(secret: &str, unix_secs: u64) -> Option<String> {
    let key = base32_decode(secret)?;
    if key.is_empty() {
        return None;
    }
    let counter = unix_secs / TOTP_PERIOD_SECS;
    let mac = hmac_sha1(&key, &counter.to_be_bytes());
    let offset = (mac[19] & 0x0f) as usize;
    let binary = ((u32::from(mac[offset]) & 0x7f) << 24)
        | (u32::from(mac[offset + 1]) << 16)
        | (u32::from(mac[offset + 2]) << 8)
        | u32::from(mac[offset + 3]);
    let otp = binary % 10u32.pow(TOTP_DIGITS);
    Some(format!("{otp:06}"))
}

/// Verify a user-entered 6-digit TOTP code allowing ±1 time step (30 s) clock skew,
/// returning the matched time step for replay protection.
pub fn verify_code_step(secret: &str, code: &str, now_secs: u64) -> Option<u64> {
    let cleaned: String = code
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .collect();
    if cleaned.len() != TOTP_DIGITS as usize || !cleaned.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let step = now_secs / TOTP_PERIOD_SECS;
    for delta in [-1i64, 0, 1] {
        let Some(candidate_step) = step.checked_add_signed(delta) else {
            continue;
        };
        if let Some(expected) = totp_at(secret, candidate_step * TOTP_PERIOD_SECS) {
            if crate::util::ct_eq(cleaned.as_bytes(), expected.as_bytes()) {
                return Some(candidate_step);
            }
        }
    }
    None
}

/// Verify a user-entered 6-digit TOTP code allowing ±1 time step (30 s) clock skew.
pub fn verify_code(secret: &str, code: &str, now_secs: u64) -> bool {
    verify_code_step(secret, code, now_secs).is_some()
}

pub fn base32_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity((data.len() * 8).div_ceil(5));
    let mut buffer: u32 = 0;
    let mut bits: u32 = 0;
    for &byte in data {
        buffer = (buffer << 8) | u32::from(byte);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            let idx = ((buffer >> bits) & 0x1f) as usize;
            out.push(BASE32_ALPHABET[idx] as char);
        }
    }
    if bits > 0 {
        let idx = ((buffer << (5 - bits)) & 0x1f) as usize;
        out.push(BASE32_ALPHABET[idx] as char);
    }
    out
}

pub fn base32_decode(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity((input.len() * 5) / 8);
    let mut buffer: u32 = 0;
    let mut bits: u32 = 0;
    for ch in input.chars() {
        if ch == '=' || ch.is_whitespace() || ch == '-' {
            continue;
        }
        let val = match ch.to_ascii_uppercase() {
            'A'..='Z' => (ch.to_ascii_uppercase() as u32) - ('A' as u32),
            '2'..='7' => (ch as u32) - ('2' as u32) + 26,
            _ => return None,
        };
        buffer = (buffer << 5) | val;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push(((buffer >> bits) & 0xff) as u8);
        }
    }
    Some(out)
}

fn percent_encode_component(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// Pure-Rust SHA-1 (FIPS 180-4) used strictly for RFC 6238 TOTP HMAC-SHA1.
fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h0: u32 = 0x6745_2301;
    let mut h1: u32 = 0xefcd_ab89;
    let mut h2: u32 = 0x98ba_dcfe;
    let mut h3: u32 = 0x1032_5476;
    let mut h4: u32 = 0xc3d2_e1f0;

    let bit_len = (data.len() as u64) * 8;
    let mut msg = Vec::with_capacity(data.len() + 72);
    msg.extend_from_slice(data);
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    let mut w = [0u32; 80];
    for chunk in msg.chunks_exact(64) {
        for (i, word) in chunk.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h0, h1, h2, h3, h4);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5a82_7999),
                20..=39 => (b ^ c ^ d, 0x6ed9_eba1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8f1b_bcdc),
                _ => (b ^ c ^ d, 0xca62_c1d6),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h0 = h0.wrapping_add(a);
        h1 = h1.wrapping_add(b);
        h2 = h2.wrapping_add(c);
        h3 = h3.wrapping_add(d);
        h4 = h4.wrapping_add(e);
    }

    let mut digest = [0u8; 20];
    digest[0..4].copy_from_slice(&h0.to_be_bytes());
    digest[4..8].copy_from_slice(&h1.to_be_bytes());
    digest[8..12].copy_from_slice(&h2.to_be_bytes());
    digest[12..16].copy_from_slice(&h3.to_be_bytes());
    digest[16..20].copy_from_slice(&h4.to_be_bytes());
    digest
}

fn hmac_sha1(key: &[u8], message: &[u8]) -> [u8; 20] {
    let mut block_key = [0u8; 64];
    if key.len() > 64 {
        let hashed = sha1(key);
        block_key[..20].copy_from_slice(&hashed);
    } else {
        block_key[..key.len()].copy_from_slice(key);
    }
    let mut ipad = Vec::with_capacity(64 + message.len());
    let mut opad = Vec::with_capacity(64 + 20);
    for b in block_key {
        ipad.push(b ^ 0x36);
        opad.push(b ^ 0x5c);
    }
    ipad.extend_from_slice(message);
    let inner = sha1(&ipad);
    opad.extend_from_slice(&inner);
    sha1(&opad)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc6238_sha1_test_vector() {
        // RFC 6238 Appendix B test secret: ASCII "12345678901234567890"
        let secret = base32_encode(b"12345678901234567890");
        assert_eq!(secret, "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ");
        // At T = 59 (counter = 1), 8-digit vector is 94287082 -> 6-digit is 287082.
        assert_eq!(totp_at(&secret, 59).as_deref(), Some("287082"));
        assert!(verify_code(&secret, "287082", 59));
        assert!(verify_code(&secret, "287 082", 89)); // +1 step skew
        assert!(!verify_code(&secret, "000000", 59));
    }

    #[test]
    fn generates_secret_uri_and_terminal_qr() {
        let secret = generate_secret();
        assert_eq!(secret.len(), 32);
        let uri = otpauth_uri(&secret, "my-mac");
        assert!(uri.starts_with("otpauth://totp/GGS%20Remote:my-mac?secret="));
        let qr = render_qr_terminal(&uri).expect("terminal QR renders");
        assert!(qr.lines().count() >= 10);
    }
}
