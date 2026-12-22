use std::sync::atomic::{AtomicU64, Ordering};

use sha2::{Digest as _, Sha256};

use crate::text::hex_encode;

#[cfg(test)]
mod session_id_tests;

const SEGMENT_SEPARATOR: char = '-';

#[must_use]
pub fn generate_session_id(suffix: Option<&str>) -> String {
    let head = random_hex::<10>();
    let tail = match suffix.filter(|suffix| !suffix.is_empty()) {
        Some(suffix) => suffix.to_owned(),
        None => random_hex::<6>(),
    };
    format!(
        "{}-{}-{}-{}-{tail}",
        &head[..8],
        &head[8..12],
        &head[12..16],
        &head[16..20]
    )
}

#[must_use]
pub fn extract_suffix(session_id: &str) -> &str {
    session_id
        .rsplit_once(SEGMENT_SEPARATOR)
        .map_or(session_id, |(_, suffix)| suffix)
}

#[must_use]
pub fn rotate_session_id(previous: &str) -> String {
    generate_session_id(Some(extract_suffix(previous)))
}

#[must_use]
pub fn uuid_v4() -> String {
    let mut bytes = random_bytes::<16>();
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex = hex_encode(&bytes);
    format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    )
}

#[must_use]
pub fn random_bytes<const N: usize>() -> [u8; N] {
    static FALLBACK_SEQUENCE: AtomicU64 = AtomicU64::new(0);

    let mut bytes = [0_u8; N];
    if getrandom::fill(&mut bytes).is_err() {
        let seed = [
            crate::clock::now_nanos().to_le_bytes().as_slice(),
            std::process::id().to_le_bytes().as_slice(),
            FALLBACK_SEQUENCE
                .fetch_add(1, Ordering::Relaxed)
                .to_le_bytes()
                .as_slice(),
        ]
        .concat();
        for (block, chunk) in (0_u64..).zip(bytes.chunks_mut(32)) {
            let digest = Sha256::new()
                .chain_update(&seed)
                .chain_update(block.to_le_bytes())
                .finalize();
            chunk.copy_from_slice(&digest[..chunk.len()]);
        }
    }
    bytes
}

#[must_use]
pub fn random_unit() -> Option<f64> {
    let mut bytes = [0_u8; 8];
    getrandom::fill(&mut bytes).ok()?;
    #[allow(clippy::cast_precision_loss)]
    let unit = (u64::from_le_bytes(bytes) >> 11) as f64 / (1_u64 << 53) as f64;
    Some(unit)
}

#[must_use]
pub fn random_hex<const N: usize>() -> String {
    hex_encode(&random_bytes::<N>())
}
