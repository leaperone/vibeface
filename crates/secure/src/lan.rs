//! The tag a Node advertises over mDNS. Anyone knowing the network and device IDs can identify
//! its hourly tag, including former members. A tag only hints where to dial; QUIC TLS proves
//! the device, and membership is checked separately.

use hmac::{Hmac, Mac};
use sha2::Sha256;
use std::cell::RefCell;

/// mDNS service type every Node advertises.
pub const SERVICE: &str = "_vibeface._udp";
pub const TXT_KEY: &str = "t";
const HOUR_MS: u64 = 3_600_000;
const TAG_CACHE_LIMIT: usize = 64;

struct CachedLanTags {
    hour: u64,
    network_id: String,
    device_id: String,
    tags: [[u8; 16]; 3],
}

thread_local! {
    static LAN_TAG_CACHE: RefCell<Vec<CachedLanTags>> = const { RefCell::new(Vec::new()) };
}

fn lan_tag_bytes(network_id: &str, device_id: &str, hour: u64) -> [u8; 16] {
    let mut mac = Hmac::<Sha256>::new_from_slice(network_id.as_bytes()).expect("any key length");
    mac.update(b"vibeface:lan:v1\0");
    mac.update(device_id.as_bytes());
    mac.update(&hour.to_be_bytes());
    let digest = mac.finalize().into_bytes();
    let mut out = [0u8; 16];
    out.copy_from_slice(&digest[..16]);
    out
}

fn lan_tag_window(network_id: &str, device_id: &str, hour: u64) -> [[u8; 16]; 3] {
    let mut base = Hmac::<Sha256>::new_from_slice(network_id.as_bytes()).expect("any key length");
    base.update(b"vibeface:lan:v1\0");
    base.update(device_id.as_bytes());
    let finish = |mut mac: Hmac<Sha256>, h: u64| {
        mac.update(&h.to_be_bytes());
        let digest = mac.finalize().into_bytes();
        let mut out = [0u8; 16];
        out.copy_from_slice(&digest[..16]);
        out
    };
    [
        finish(base.clone(), hour.saturating_sub(1)),
        finish(base.clone(), hour),
        finish(base, hour + 1),
    ]
}

fn decode_lower_hex(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        _ => None,
    }
}

fn decode_tag(tag: &str) -> Option<[u8; 16]> {
    let bytes = tag.as_bytes();
    if bytes.len() != 32 {
        return None;
    }
    let mut out = [0u8; 16];
    let (pairs, _) = bytes.as_chunks::<2>();
    for (slot, pair) in out.iter_mut().zip(pairs) {
        *slot = (decode_lower_hex(pair[0])? << 4) | decode_lower_hex(pair[1])?;
    }
    Some(out)
}

/// 32 hex characters naming `device_id` in `network_id` during `hour` (Unix ms / 3600000).
pub fn lan_tag(network_id: &str, device_id: &str, hour: u64) -> String {
    hex::encode(lan_tag_bytes(network_id, device_id, hour))
}

pub fn hour(now_ms: u64) -> u64 {
    now_ms / HOUR_MS
}

/// Whether `tag` names `device_id` within an hour of `now_ms`, so clocks a little apart agree.
pub fn lan_tag_matches(tag: &str, network_id: &str, device_id: &str, now_ms: u64) -> bool {
    let Some(decoded) = decode_tag(tag) else {
        return false;
    };
    let hour = hour(now_ms);
    LAN_TAG_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if let Some(pos) = cache.iter().position(|entry| {
            entry.hour == hour && entry.network_id == network_id && entry.device_id == device_id
        }) {
            let tags = cache[pos].tags;
            return decoded == tags[0] || decoded == tags[1] || decoded == tags[2];
        }
        let tags = lan_tag_window(network_id, device_id, hour);
        if cache.len() >= TAG_CACHE_LIMIT {
            cache.remove(0);
        }
        cache.push(CachedLanTags {
            hour,
            network_id: network_id.to_owned(),
            device_id: device_id.to_owned(),
            tags,
        });
        decoded == tags[0] || decoded == tags[1] || decoded == tags[2]
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tag_is_bound_to_network_device_and_hour() {
        let tag = lan_tag("net-a", "dev-1", 10);
        assert_eq!(tag.len(), 32);
        assert_ne!(tag, lan_tag("net-b", "dev-1", 10));
        assert_ne!(tag, lan_tag("net-a", "dev-2", 10));
        assert_ne!(tag, lan_tag("net-a", "dev-1", 11));
        let now = 10 * HOUR_MS + 5;
        assert!(lan_tag_matches(&tag, "net-a", "dev-1", now));
        assert!(lan_tag_matches(&tag, "net-a", "dev-1", now + HOUR_MS));
        assert!(!lan_tag_matches(&tag, "net-a", "dev-1", now + 2 * HOUR_MS));
        assert!(!lan_tag_matches(&tag, "net-b", "dev-1", now));
    }
}
