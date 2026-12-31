//! Store checksum (IEEE CRC-32). The module keeps the historical `crc32c`
//! name for the store's internal callers; persisted checksums are a new format.

/// IEEE CRC-32 of `bytes`.
#[inline]
pub fn crc32c(bytes: &[u8]) -> u32 {
    crc32fast::hash(bytes)
}

/// IEEE CRC-32 of the preceding bytes followed by `bytes`.
#[inline]
pub fn extend(crc: u32, bytes: &[u8]) -> u32 {
    let mut hasher = crc32fast::Hasher::new_with_initial(crc);
    hasher.update(bytes);
    hasher.finalize()
}

#[cfg(test)]
mod tests {
    use super::{crc32c, extend};

    #[test]
    #[ignore = "manual checksum throughput benchmark"]
    fn throughput_benchmark() {
        for len in [64, 4096, 65536] {
            let bytes = vec![42u8; len];
            let started = std::time::Instant::now();
            let mut sum = 0;
            for _ in 0..(32_000_000 / len) {
                sum ^= crc32c(std::hint::black_box(&bytes));
            }
            eprintln!("crc32 {len}: {:?} ({sum})", started.elapsed());
        }
    }

    #[test]
    fn ieee_crc32_vectors_and_continuation() {
        assert_eq!(crc32c(b"123456789"), 0xcbf4_3926);
        assert_eq!(crc32c(b""), 0);
        assert_eq!(crc32c(b"a"), 0xe8b7_be43);
        assert_eq!(crc32c(&[0; 32]), 0x190a_55ad);
        assert_eq!(crc32c(&[0xff; 32]), 0xff6c_ab0b);
        for at in 0..=9 {
            let (first, rest) = b"123456789".split_at(at);
            assert_eq!(extend(crc32c(first), rest), 0xcbf4_3926);
        }
    }
}
