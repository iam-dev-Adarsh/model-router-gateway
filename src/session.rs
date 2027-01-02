use std::collections::HashMap;
use std::sync::Mutex;

use axum::http::HeaderMap;

pub const ADMIN_COOKIE_NAME: &str = "router_admin";
/// Admin session lifetime in seconds (8 hours).
pub const ADMIN_SESSION_TTL_S: u64 = 8 * 3600;
/// Login tries allowed per IP in one minute window.
pub const LOGIN_MAX_TRIES: u32 = 5;
pub const LOGIN_WINDOW_MS: u64 = 60_000;

const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

const H0: [u32; 8] = [
    0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
];

/// SHA-256 of a byte slice.
pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut message = data.to_vec();
    let bit_len = (data.len() as u64).wrapping_mul(8);
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&bit_len.to_be_bytes());

    let mut h = H0;
    for block in message.as_chunks::<64>().0.iter() {
        let mut w = [0u32; 64];
        for (i, word) in block.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(*word);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let mut a = h[0];
        let mut b = h[1];
        let mut c = h[2];
        let mut d = h[3];
        let mut e = h[4];
        let mut f = h[5];
        let mut g = h[6];
        let mut hh = h[7];
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }
    let mut out = [0u8; 32];
    for (i, value) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&value.to_be_bytes());
    }
    out
}

/// HMAC-SHA256 with the given key and message.
pub fn hmac_sha256(key: &[u8], message: &[u8]) -> [u8; 32] {
    let mut block_key = [0u8; 64];
    if key.len() > 64 {
        block_key[..32].copy_from_slice(&sha256(key));
    } else {
        block_key[..key.len()].copy_from_slice(key);
    }
    let mut inner = Vec::with_capacity(64 + message.len());
    for byte in block_key {
        inner.push(byte ^ 0x36);
    }
    inner.extend_from_slice(message);
    let inner_hash = sha256(&inner);
    let mut outer = Vec::with_capacity(96);
    for byte in block_key {
        outer.push(byte ^ 0x5c);
    }
    outer.extend_from_slice(&inner_hash);
    sha256(&outer)
}

pub fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

fn hex_decode(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) || !text.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.as_chunks::<2>().0.iter() {
        let hi = (pair[0] as char).to_digit(16)?;
        let lo = (pair[1] as char).to_digit(16)?;
        out.push((hi * 16 + lo) as u8);
    }
    Some(out)
}

/// Same length and same bytes. Avoids returning early on the first difference.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Signs and checks the admin session cookie.
/// Cookie value format: `v1.<expiry unix seconds>.<hex HMAC-SHA256>`.
pub struct SessionSigner {
    key: [u8; 32],
    ttl_s: u64,
}

impl SessionSigner {
    /// Build a signer from secret material. The key is the SHA-256 of the joined parts.
    pub fn new(secret_parts: &[&str]) -> SessionSigner {
        let material = secret_parts.join(":");
        SessionSigner {
            key: sha256(material.as_bytes()),
            ttl_s: ADMIN_SESSION_TTL_S,
        }
    }

    /// Signer with a custom lifetime, for expiry tests.
    pub fn with_ttl(secret_parts: &[&str], ttl_s: u64) -> SessionSigner {
        let mut signer = SessionSigner::new(secret_parts);
        signer.ttl_s = ttl_s;
        signer
    }

    pub fn ttl_s(&self) -> u64 {
        self.ttl_s
    }

    fn signature(&self, payload: &str) -> [u8; 32] {
        hmac_sha256(&self.key, payload.as_bytes())
    }

    /// Create a cookie value that expires after `ttl_s` seconds from `now_s`.
    pub fn sign_at(&self, now_s: u64) -> String {
        let expiry = now_s.saturating_add(self.ttl_s);
        let payload = format!("v1.{expiry}");
        format!("{payload}.{}", hex_encode(&self.signature(&payload)))
    }

    /// True when the value has a good signature and has not expired at `now_s`.
    pub fn verify_at(&self, value: &str, now_s: u64) -> bool {
        let parts: Vec<&str> = value.split('.').collect();
        if parts.len() != 3 || parts[0] != "v1" {
            return false;
        }
        let Ok(expiry) = parts[1].parse::<u64>() else {
            return false;
        };
        if expiry <= now_s {
            return false;
        }
        let Some(given) = hex_decode(parts[2]) else {
            return false;
        };
        let payload = format!("v1.{}", parts[1]);
        constant_time_eq(&given, &self.signature(&payload))
    }
}

/// Value of one cookie from the `Cookie` header.
pub fn cookie_value<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    for header in headers.get_all("cookie") {
        let Ok(text) = header.to_str() else {
            continue;
        };
        for pair in text.split(';') {
            let pair = pair.trim();
            if let Some((key, value)) = pair.split_once('=') {
                if key.trim() == name {
                    return Some(value.trim());
                }
            }
        }
    }
    None
}

/// `Set-Cookie` header value for a signed in admin session.
pub fn session_cookie(value: &str, max_age_s: u64) -> String {
    format!("{ADMIN_COOKIE_NAME}={value}; HttpOnly; SameSite=Lax; Path=/admin; Max-Age={max_age_s}")
}

/// `Set-Cookie` header value that removes the session cookie.
pub fn clear_cookie() -> String {
    format!("{ADMIN_COOKIE_NAME}=; HttpOnly; SameSite=Lax; Path=/admin; Max-Age=0")
}

#[derive(Default)]
pub struct LoginLimiter {
    buckets: Mutex<HashMap<String, (u64, u32)>>,
}

impl LoginLimiter {
    pub fn new() -> LoginLimiter {
        LoginLimiter::default()
    }

    /// Count one login try for `ip` at `now_ms`.
    /// Returns `Ok(())` while the IP is under the limit in the current minute window,
    /// or `Err(retry_after_s)` after `LOGIN_MAX_TRIES` tries.
    pub fn try_acquire(&self, ip: &str, now_ms: u64) -> Result<(), u64> {
        let minute = now_ms / LOGIN_WINDOW_MS;
        let mut buckets = self
            .buckets
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let entry = buckets.entry(ip.to_string()).or_insert((minute, 0));
        if entry.0 != minute {
            *entry = (minute, 0);
        }
        if entry.1 >= LOGIN_MAX_TRIES {
            let reset_at = (minute + 1) * LOGIN_WINDOW_MS;
            let retry_after_s = reset_at.saturating_sub(now_ms).div_ceil(1000).max(1);
            return Err(retry_after_s);
        }
        entry.1 += 1;
        Ok(())
    }
}
