//! Exhaustive damage of representative captures: every truncation point and
//! every single-bit flip must be rejected, and none may panic.

mod common;

use common::{capture_with, complete_capture, completed, header, stream};
use mm_app::capture::{VerifyError, verify_stream};

/// The test stream, and generated streams at 5, 20 and 64 levels per side
/// with two generations each.
fn representative() -> Vec<(&'static str, Vec<u8>)> {
    vec![
        ("lifecycle", complete_capture()),
        (
            "depth-5",
            capture_with(header(), completed(&stream(6, 5, 3))),
        ),
        (
            "depth-20",
            capture_with(header(), completed(&stream(4, 20, 2))),
        ),
        (
            "depth-64",
            capture_with(header(), completed(&stream(2, 64, 1))),
        ),
    ]
}

#[test]
fn truncation_at_every_byte_boundary_is_rejected() {
    let sizes: Vec<usize> = representative()
        .iter()
        .map(|(_, bytes)| bytes.len())
        .collect();
    // Truncation points per capture, one per byte.
    assert_eq!(sizes, [1_311, 2_631, 4_511, 6_311]);
    for (name, bytes) in representative() {
        assert!(verify_stream(bytes.as_slice()).is_ok(), "{name}");
        let mut missing_footer = 0;
        for length in 0..bytes.len() {
            match verify_stream(&bytes[..length]) {
                Ok(_) => panic!("{name}: truncation to {length} bytes accepted"),
                Err(VerifyError::MissingFooter) => missing_footer += 1,
                Err(_) => {}
            }
        }
        // Cuts on a frame boundary after the header end with a missing footer.
        assert!(missing_footer > 0, "{name}");
    }
}

#[test]
fn every_single_bit_flip_is_rejected() {
    let mut cases = 0;
    for (name, bytes) in representative() {
        let mut damaged = bytes.clone();
        for index in 0..bytes.len() {
            for bit in 0..8 {
                damaged[index] ^= 1 << bit;
                let result = verify_stream(damaged.as_slice());
                assert!(
                    result.is_err(),
                    "{name}: flip of bit {bit} at byte {index} accepted"
                );
                damaged[index] ^= 1 << bit;
                cases += 1;
            }
        }
        assert_eq!(damaged, bytes);
    }
    assert_eq!(cases, 8 * (1_311 + 2_631 + 4_511 + 6_311), "flips");
}

#[test]
fn every_two_byte_burst_in_frame_heads_is_rejected() {
    // Damage concentrated on lengths and checksums, where a frame boundary
    // could move.
    let bytes = complete_capture();
    let (_, payloads) = common::split(&bytes);
    let mut offset = 24;
    for payload in &payloads {
        for at in offset..offset + 8 {
            for pattern in [0x0001_u16, 0x00ff, 0xff00, 0xffff, 0x8080] {
                let mut damaged = bytes.clone();
                damaged[at] ^= pattern.to_le_bytes()[0];
                damaged[at + 1] ^= pattern.to_le_bytes()[1];
                assert!(
                    verify_stream(damaged.as_slice()).is_err(),
                    "{at} {pattern:x}"
                );
            }
        }
        offset += 8 + payload.len();
    }
}
