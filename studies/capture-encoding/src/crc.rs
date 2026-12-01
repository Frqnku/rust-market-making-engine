//! Record checksum candidates, all CRC-32 over a sequence of slices.

use std::sync::OnceLock;

pub trait Checksum: Default + Send {
    const NAME: &'static str;
    /// Written in the container preamble.
    const ID: u32;
    fn of(parts: &[&[u8]]) -> u32;
}

/// No integrity check. Measurement reference only.
#[derive(Default)]
pub struct NoChecksum;

impl Checksum for NoChecksum {
    const NAME: &'static str = "none";
    const ID: u32 = 0;
    fn of(_: &[&[u8]]) -> u32 {
        0
    }
}

/// CRC-32C through the `crc32c` crate, which uses SSE 4.2 when present.
#[derive(Default)]
pub struct Crc32c;

impl Checksum for Crc32c {
    const NAME: &'static str = "crc32c";
    const ID: u32 = 1;
    fn of(parts: &[&[u8]]) -> u32 {
        parts
            .iter()
            .fold(0, |crc, part| crc32c::crc32c_append(crc, part))
    }
}

/// CRC-32 (IEEE) through the `crc32fast` crate.
#[derive(Default)]
pub struct Crc32Fast;

impl Checksum for Crc32Fast {
    const NAME: &'static str = "crc32fast";
    const ID: u32 = 2;
    fn of(parts: &[&[u8]]) -> u32 {
        let mut hasher = crc32fast::Hasher::new();
        for part in parts {
            hasher.update(part);
        }
        hasher.finalize()
    }
}

/// CRC-32C in safe first-party code, eight bytes per step.
#[derive(Default)]
pub struct Crc32cTable;

fn tables() -> &'static [[u32; 256]; 8] {
    static TABLES: OnceLock<[[u32; 256]; 8]> = OnceLock::new();
    TABLES.get_or_init(|| {
        let mut t = [[0_u32; 256]; 8];
        for (byte, entry) in (0_u32..).zip(t[0].iter_mut()) {
            *entry = (0..8).fold(byte, |crc, _| {
                (crc >> 1) ^ (0x82f6_3b78 & (crc & 1).wrapping_neg())
            });
        }
        let first = t[0];
        for slice in 1..8 {
            let previous = t[slice - 1];
            for (entry, previous) in t[slice].iter_mut().zip(previous) {
                *entry = (previous >> 8) ^ first[(previous & 0xff) as usize];
            }
        }
        t
    })
}

impl Checksum for Crc32cTable {
    const NAME: &'static str = "crc32c-table";
    // Same polynomial and value as `Crc32c`.
    const ID: u32 = 1;
    fn of(parts: &[&[u8]]) -> u32 {
        let t = tables();
        let mut crc = !0_u32;
        for part in parts {
            let (chunks, rest) = part.as_chunks::<8>();
            for chunk in chunks {
                let word = u64::from_le_bytes(*chunk) ^ u64::from(crc);
                crc = (0..8).fold(0, |acc, i| {
                    acc ^ t[7 - i][((word >> (8 * i)) & 0xff) as usize]
                });
            }
            for byte in rest {
                crc = (crc >> 8) ^ t[0][usize::from((crc as u8) ^ byte)];
            }
        }
        !crc
    }
}

#[cfg(test)]
mod tests {
    use super::{Checksum, Crc32c, Crc32cTable};

    #[test]
    fn table_matches_the_reference_value_and_the_hardware_crate() {
        assert_eq!(Crc32cTable::of(&[b"123456789"]), 0xe306_9283);
        let data: Vec<u8> = (0..4096_u32).map(|i| (i * 31 % 251) as u8).collect();
        for split in [0, 1, 7, 8, 9, 100, 4096] {
            let (a, b) = data.split_at(split);
            assert_eq!(Crc32cTable::of(&[a, b]), Crc32c::of(&[&data]), "{split}");
        }
    }
}
