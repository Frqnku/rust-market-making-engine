//! CRC-32C (Castagnoli) in safe Rust, eight bytes per step (slicing-by-8).
//!
//! Parameters, in the Rocksoft model (catalogued as CRC-32/ISCSI):
//!
//! | Parameter | Value |
//! | --- | --- |
//! | Width | 32 bits |
//! | Polynomial | `0x1EDC6F41` (`0x82F63B78` reflected) |
//! | Initial value | `0xFFFFFFFF` |
//! | Input and output reflected | yes |
//! | Final XOR | `0xFFFFFFFF` |
//! | Check value of `"123456789"` | `0xE3069283` |
//!
//! `TABLES[0][b]` is the remainder of the byte `b`; `TABLES[k][b]` is the
//! remainder of `b` followed by `k` zero bytes. Eight tables of 256 `u32`
//! (8 KiB) are computed at compile time. The main loop folds the register
//! into the first four bytes of an 8-byte block and combines eight
//! independent lookups, which breaks the one-load-per-byte dependency chain of
//! the byte-at-a-time method; the remaining 0 to 7 bytes use `TABLES[0]`. No
//! heap allocation, no `unsafe`, no runtime algorithm selection.
//!
//! CRC-32C detects accidental corruption. It is not authentication: anyone
//! can recompute it after a deliberate change.
//!
//! The byte-at-a-time method (one 1 KiB table) is kept only as a reference:
//! for tests, and for the benchmark baseline built with the non-default
//! `crc32c-bytewise-baseline` feature. Production builds never enable it.

/// The Castagnoli polynomial in reflected (least significant bit first) form.
pub const REFLECTED_POLYNOMIAL: u32 = 0x82F6_3B78;

/// Register value before the first byte.
const INITIAL: u32 = 0xFFFF_FFFF;

/// Applied to the register after the last byte.
const FINAL_XOR: u32 = 0xFFFF_FFFF;

/// The implementation compiled into this build, for benchmark reports.
pub const IMPLEMENTATION: &str = if cfg!(feature = "crc32c-bytewise-baseline") {
    "bytewise-1KiB"
} else {
    "slicing-by-8"
};

/// Remainder tables, 8 × 256 entries.
pub static TABLES: [[u32; 256]; 8] = tables();

const fn tables() -> [[u32; 256]; 8] {
    let mut tables = [[0_u32; 256]; 8];
    let mut byte = 0;
    while byte < 256 {
        let mut remainder = byte as u32;
        let mut bit = 0;
        while bit < 8 {
            remainder = if remainder & 1 == 1 {
                (remainder >> 1) ^ REFLECTED_POLYNOMIAL
            } else {
                remainder >> 1
            };
            bit += 1;
        }
        tables[0][byte] = remainder;
        byte += 1;
    }
    let mut slice = 1;
    while slice < 8 {
        let mut byte = 0;
        while byte < 256 {
            let previous = tables[slice - 1][byte];
            tables[slice][byte] = (previous >> 8) ^ tables[0][(previous & 0xFF) as usize];
            byte += 1;
        }
        slice += 1;
    }
    tables
}

/// One byte per step through `TABLES[0]`.
#[inline]
fn bytewise(mut register: u32, bytes: &[u8]) -> u32 {
    for &byte in bytes {
        // The index is a `u8`, so it is always inside the table.
        let index = usize::from(register.to_le_bytes()[0] ^ byte);
        register = TABLES[0][index] ^ (register >> 8);
    }
    register
}

/// Eight bytes per step, then the tail byte by byte.
#[cfg_attr(feature = "crc32c-bytewise-baseline", allow(dead_code))]
#[inline]
fn slicing_by_8(mut register: u32, bytes: &[u8]) -> u32 {
    let (blocks, tail) = bytes.as_chunks::<8>();
    for block in blocks {
        let [b0, b1, b2, b3, b4, b5, b6, b7] = *block;
        let [l0, l1, l2, l3] = (u32::from_le_bytes([b0, b1, b2, b3]) ^ register).to_le_bytes();
        register = TABLES[7][usize::from(l0)]
            ^ TABLES[6][usize::from(l1)]
            ^ TABLES[5][usize::from(l2)]
            ^ TABLES[4][usize::from(l3)]
            ^ TABLES[3][usize::from(b4)]
            ^ TABLES[2][usize::from(b5)]
            ^ TABLES[1][usize::from(b6)]
            ^ TABLES[0][usize::from(b7)];
    }
    bytewise(register, tail)
}

/// Incremental CRC-32C. Feeding a message in any number of parts gives the
/// same value as feeding it at once.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Crc32c {
    register: u32,
}

impl Default for Crc32c {
    fn default() -> Self {
        Self::new()
    }
}

impl Crc32c {
    pub const fn new() -> Self {
        Self { register: INITIAL }
    }

    pub fn update(&mut self, bytes: &[u8]) {
        #[cfg(not(feature = "crc32c-bytewise-baseline"))]
        {
            self.register = slicing_by_8(self.register, bytes);
        }
        #[cfg(feature = "crc32c-bytewise-baseline")]
        {
            self.register = bytewise(self.register, bytes);
        }
    }

    /// The checksum of every byte passed to [`Crc32c::update`].
    pub const fn finish(self) -> u32 {
        self.register ^ FINAL_XOR
    }
}

/// CRC-32C of one contiguous message.
pub fn checksum(bytes: &[u8]) -> u32 {
    let mut crc = Crc32c::new();
    crc.update(bytes);
    crc.finish()
}

#[cfg(test)]
mod tests {
    use super::{
        Crc32c, FINAL_XOR, INITIAL, REFLECTED_POLYNOMIAL, TABLES, bytewise, checksum, slicing_by_8,
    };

    /// Bit-at-a-time reference with no table, written from the parameters.
    fn bitwise(bytes: &[u8]) -> u32 {
        let mut register = !0_u32;
        for &byte in bytes {
            register ^= u32::from(byte);
            for _ in 0..8 {
                let carry = register & 1;
                register >>= 1;
                if carry == 1 {
                    register ^= REFLECTED_POLYNOMIAL;
                }
            }
        }
        !register
    }

    fn bytewise_checksum(bytes: &[u8]) -> u32 {
        bytewise(INITIAL, bytes) ^ FINAL_XOR
    }

    fn slicing_checksum(bytes: &[u8]) -> u32 {
        slicing_by_8(INITIAL, bytes) ^ FINAL_XOR
    }

    /// Deterministic pseudo-random bytes.
    fn noise(length: usize, seed: u64) -> Vec<u8> {
        let mut state = seed;
        (0..length)
            .map(|_| {
                state = state
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407);
                state.to_le_bytes()[7]
            })
            .collect()
    }

    #[test]
    fn known_answer_vectors() {
        // The check value of the CRC catalogue and RFC 3720 appendix B.4.
        let ascending: Vec<u8> = (0..32).collect();
        let descending: Vec<u8> = (0..32).rev().collect();
        #[rustfmt::skip]
        let iscsi_read_pdu: [u8; 48] = [
            0x01, 0xc0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x14, 0x00, 0x00, 0x00, 0x00, 0x00, 0x04, 0x00,
            0x00, 0x00, 0x00, 0x14, 0x00, 0x00, 0x00, 0x18,
            0x28, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        ];
        let cases: [(&[u8], u32); 7] = [
            (b"123456789", 0xE306_9283),
            (b"", 0x0000_0000),
            (&[0x00; 32], 0x8A91_36AA),
            (&[0xFF; 32], 0x62A8_AB43),
            (&ascending, 0x46DD_794E),
            (&descending, 0x113F_DB5C),
            (&iscsi_read_pdu, 0xD996_3A56),
        ];
        for (message, expected) in cases {
            assert_eq!(checksum(message), expected, "{message:02x?}");
            assert_eq!(
                slicing_checksum(message),
                expected,
                "slicing {message:02x?}"
            );
            assert_eq!(
                bytewise_checksum(message),
                expected,
                "bytewise {message:02x?}"
            );
            assert_eq!(bitwise(message), expected, "bitwise {message:02x?}");
        }
    }

    #[test]
    fn the_tables_are_the_reflected_castagnoli_tables() {
        assert_eq!(size_of_val(&TABLES), 8 * 1_024);
        assert_eq!(TABLES[0][0], 0);
        assert_eq!(TABLES[0][1], 0xF26B_8303);
        assert_eq!(TABLES[0][128], REFLECTED_POLYNOMIAL);
        assert_eq!(TABLES[0][255], 0xAD7D_5351);
        // Each further table is the previous one followed by a zero byte.
        for (zeros, table) in TABLES.iter().enumerate().skip(1) {
            for byte in 0..=255_u8 {
                let mut message = vec![byte];
                message.extend(std::iter::repeat_n(0, zeros));
                let register = bytewise(0, &message);
                assert_eq!(table[usize::from(byte)], register, "{zeros} {byte}");
            }
        }
    }

    #[test]
    fn every_length_from_0_to_4096_matches_the_references() {
        let data = noise(4_096 + 8, 0x1234_5678_9abc_def0);
        for length in 0..=4_096 {
            let message = &data[..length];
            let expected = bitwise(message);
            assert_eq!(slicing_checksum(message), expected, "length {length}");
            assert_eq!(bytewise_checksum(message), expected, "length {length}");
            assert_eq!(checksum(message), expected, "length {length}");
        }
    }

    #[test]
    fn alignment_does_not_change_the_value() {
        let data = noise(1_100, 7);
        for offset in 0..16 {
            for length in [0, 1, 7, 8, 9, 15, 16, 17, 63, 64, 65, 852, 1_000] {
                let message = &data[offset..offset + length];
                assert_eq!(checksum(message), bitwise(message), "{offset} {length}");
            }
        }
    }

    #[test]
    fn every_split_point_and_multiple_updates_agree() {
        for message in [
            noise(852, 11),
            noise(2_612, 12),
            b"123456789".to_vec(),
            vec![],
        ] {
            let whole = bitwise(&message);
            for split in 0..=message.len() {
                let (left, right) = message.split_at(split);
                let mut crc = Crc32c::new();
                crc.update(left);
                crc.update(right);
                assert_eq!(crc.finish(), whole, "split at {split}");
            }
            // Three uneven parts, including empty updates.
            for first in (0..=message.len()).step_by(37) {
                for second in (first..=message.len()).step_by(53) {
                    let mut crc = Crc32c::default();
                    crc.update(&[]);
                    crc.update(&message[..first]);
                    crc.update(&[]);
                    crc.update(&message[first..second]);
                    crc.update(&message[second..]);
                    crc.update(&[]);
                    assert_eq!(crc.finish(), whole, "{first} {second}");
                }
            }
            let mut bytewise_updates = Crc32c::new();
            for byte in &message {
                bytewise_updates.update(std::slice::from_ref(byte));
            }
            assert_eq!(bytewise_updates.finish(), whole);
        }
    }

    #[test]
    fn random_messages_match_the_bitwise_reference() {
        let mut state = 0x0ddb_a11c_0ffe_e000_u64;
        for round in 0..2_000_u64 {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(round);
            let length =
                usize::from(state.to_le_bytes()[5]) * 9 + usize::from(state.to_le_bytes()[6] % 9);
            let message = noise(length, state);
            let split = length / 3;
            let mut crc = Crc32c::new();
            crc.update(&message[..split]);
            crc.update(&message[split..]);
            assert_eq!(crc.finish(), bitwise(&message), "round {round}");
        }
    }
}
