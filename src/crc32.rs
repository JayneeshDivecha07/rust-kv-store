//! CRC-32 (the IEEE polynomial used by zip, PNG and Ethernet), written out
//! rather than pulled in as a dependency.
//!
//! Every record on disk stores the CRC of its contents. On reading, a
//! mismatch means the record was only partly written (a crash mid-write) or
//! the disk corrupted it, so it must not be trusted.

/// 256-entry lookup table, built at compile time. Entry `n` is the CRC of
/// the single byte `n`, which lets the main loop process a byte per step
/// instead of a bit per step.
const TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut n = 0;
    while n < 256 {
        let mut c = n as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 {
                0xEDB8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
            k += 1;
        }
        table[n] = c;
        n += 1;
    }
    table
};

/// A running CRC, so a record's parts can be fed in without copying them
/// into one buffer.
#[derive(Clone, Copy)]
pub struct Hasher(u32);

impl Hasher {
    pub fn new() -> Self {
        Hasher(0xFFFF_FFFF)
    }

    pub fn update(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = TABLE[((self.0 ^ b as u32) & 0xFF) as usize] ^ (self.0 >> 8);
        }
    }

    pub fn finish(self) -> u32 {
        self.0 ^ 0xFFFF_FFFF
    }
}

impl Default for Hasher {
    fn default() -> Self {
        Self::new()
    }
}

pub fn checksum(bytes: &[u8]) -> u32 {
    let mut h = Hasher::new();
    h.update(bytes);
    h.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_standard_check_value() {
        // The standard check value for CRC-32/IEEE.
        assert_eq!(checksum(b"123456789"), 0xCBF4_3926);
        assert_eq!(checksum(b""), 0);
    }

    #[test]
    fn incremental_equals_one_shot() {
        let mut h = Hasher::new();
        h.update(b"hello ");
        h.update(b"world");
        assert_eq!(h.finish(), checksum(b"hello world"));
    }
}
