//! Per-tick state checksums (desync detection).
//!
//! FNV-1a 64-bit over the state's canonical bytes. FNV-1a is used
//! because it is trivially portable, needs no dependency, and is
//! deterministic on every platform — a checksum must never depend on
//! a hasher's random seed (Rust's default `SipHash` is seeded per
//! process, so it would report a desync between two identical
//! instances; never use it here).

/// FNV-1a 64-bit offset basis.
pub const FNV_OFFSET: u64 = 0xcbf29ce484222325;
/// FNV-1a 64-bit prime.
pub const FNV_PRIME: u64 = 0x100000001b3;

/// FNV-1a 64-bit hash of `bytes`. Empty input hashes to the offset basis.
pub fn checksum_bytes(bytes: &[u8]) -> u64 {
    let mut hash = FNV_OFFSET;
    for &b in bytes {
        hash ^= b as u64;
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

/// Combine one more byte slice into a running checksum (same result as
/// hashing the concatenation).
pub fn checksum_update(mut hash: u64, bytes: &[u8]) -> u64 {
    for &b in bytes {
        hash ^= b as u64;
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fnv_is_stable_and_sensitive() {
        assert_eq!(checksum_bytes(b""), FNV_OFFSET);
        // Known FNV-1a 64 vector: "hello" hashes to 0xa430d84680aabd0b.
        assert_eq!(checksum_bytes(b"hello"), 0xa430d84680aabd0b);
        assert_ne!(checksum_bytes(b"hello"), checksum_bytes(b"hellp"));
        // One flipped bit changes the hash.
        let a = checksum_bytes(&[1u8, 2, 3, 4]);
        let b = checksum_bytes(&[1u8, 2, 3, 5]);
        assert_ne!(a, b);
        // Streaming equals one-shot.
        assert_eq!(
            checksum_update(checksum_bytes(b"hel"), b"lo"),
            checksum_bytes(b"hello")
        );
    }
}
