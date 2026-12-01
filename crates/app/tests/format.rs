//! Byte layout of schema version 2: golden bytes written from the
//! specification, round trips, evolution and rejection of malformed input.

mod common;

use common::{
    Rng, assemble, complete_capture, completed, header, preamble_with, reference_crc32c, split,
    stream,
};
use mm_app::capture::layout::{self, decode_record, encode_feed_record, encode_footer};
use mm_app::capture::{
    BookSide, CaptureReader, DecodeError, Header, HeaderError, Record, VerifyError, verify_stream,
};
use mm_domain::{BookLevel, InstrumentId, Price, Quantity, UnixMillis, ValidatedBookSnapshot};
use mm_engine::{FeedEvent, FeedRecord, GenerationEndReason, MarketDataUpdate, MonotonicNanos};
use std::num::NonZeroU64;
use std::sync::Arc;

/// Little-endian byte builder used to spell out the specification.
#[derive(Default)]
struct Spec(Vec<u8>);

impl Spec {
    fn u8(mut self, value: u8) -> Self {
        self.0.push(value);
        self
    }
    fn u16(mut self, value: u16) -> Self {
        self.0.extend_from_slice(&value.to_le_bytes());
        self
    }
    fn u32(mut self, value: u32) -> Self {
        self.0.extend_from_slice(&value.to_le_bytes());
        self
    }
    fn u64(mut self, value: u64) -> Self {
        self.0.extend_from_slice(&value.to_le_bytes());
        self
    }
    fn level(self, price: u64, quantity: u64, order_count: u32) -> Self {
        self.u64(price).u64(quantity).u32(order_count)
    }
}

const GOLDEN_HEADER: &str = concat!(
    r#"{"kind":"header","schema_version":2,"run_id":"test-run","environment":"testnet","#,
    r#""started_at_unix_ms":"1800000000000","instrument":{"instrument_id":1,"#,
    r#""venue":"hyperliquid","symbol":"BTC","asset_index":3,"size_decimals":5,"#,
    r#""price_scale":"1000000","quantity_scale":"1000000"},"metadata":{"source":"fixture","#,
    r#""fetched_at_unix_ms":"1800000000000","universe_len":1,"response_bytes":"1","#,
    r#""response_fingerprint":"18446744073709551615"},"config":{"book_profile":"standard","#,
    r#""metadata_timeout_ms":"5000","connect_timeout_ms":"5000","subscribe_timeout_ms":"5000","#,
    r#""freshness_ms":"10000","max_source_age_ms":"10000","future_tolerance_ms":"2000","#,
    r#""heartbeat_interval_ms":"20000","pong_timeout_ms":"5000","shutdown_timeout_ms":"5000","#,
    r#""backoff_min_ms":"1000","backoff_max_ms":"30000","backoff_reset_ms":"30000","#,
    r#""max_depth":64,"max_message_bytes":262144,"market_queue":256,"capture_queue":1024}}"#
);

/// The complete test stream, written field by field from the specification
/// and framed with the independent reference CRC.
fn golden_from_specification() -> Vec<u8> {
    let preamble = Spec::default()
        .u8(b'M')
        .u8(b'M')
        .u8(b'C')
        .u8(b'A')
        .u8(b'P')
        .u8(0)
        .u8(b'\r')
        .u8(b'\n')
        .u16(1) // container version
        .u16(1) // codec: fixed layout
        .u16(1_001) // schema ID
        .u16(2) // schema version
        .u32(1) // checksum: CRC-32C
        .0;
    let preamble = Spec(preamble.clone()).u32(reference_crc32c(&[&preamble])).0;
    let snapshot = |record_seq, sequence, observed, source_time| {
        Spec::default()
            .u8(2)
            .u8(20)
            .u16(48)
            .u64(record_seq)
            .u64(1)
            .u64(observed)
            .u64(source_time)
            .u64(sequence)
            .u32(1)
            .u16(2)
            .u16(1)
            .level(100_000_000, u64::MAX, u32::MAX)
            .level(99_000_000, 1, u32::MAX)
            .level(101_000_000, 500_000, u32::MAX)
            .0
    };
    let started = |record_seq, generation, observed| {
        Spec::default()
            .u8(1)
            .u8(0)
            .u16(24)
            .u64(record_seq)
            .u64(generation)
            .u64(observed)
            .0
    };
    let ended = |record_seq, generation, observed, reason| {
        Spec::default()
            .u8(3)
            .u8(0)
            .u16(25)
            .u64(record_seq)
            .u64(generation)
            .u64(observed)
            .u8(reason)
            .0
    };
    let payloads = vec![
        GOLDEN_HEADER.as_bytes().to_vec(),
        started(1, 1, 10),
        snapshot(2, 1, 20, 1_800_000_000_001),
        snapshot(3, 2, 30, 1_800_000_000_002),
        ended(4, 1, 40, 3), // transport_closed
        started(5, 2, 50),
        ended(6, 2, 60, 8), // shutdown
        Spec::default().u8(4).u8(0).u16(8).u64(6).0,
    ];
    assemble(&preamble, &payloads)
}

const GOLDEN_FILE: &[u8] = include_bytes!("fixtures/golden-v2.mmcap");

#[test]
fn the_writer_produces_the_specified_golden_bytes() {
    let specified = golden_from_specification();
    // Length and preamble CRC computed separately with a bitwise CRC-32C.
    assert_eq!(specified.len(), 1_311);
    assert_eq!(
        &specified[..24],
        b"MMCAP\0\r\n\x01\x00\x01\x00\xe9\x03\x02\x00\x01\x00\x00\x00\x16\x63\xa7\x07"
    );
    assert_eq!(complete_capture(), specified);
    assert_eq!(GOLDEN_FILE, specified.as_slice());
}

#[test]
fn the_golden_file_decodes_to_the_specified_values() {
    let mut reader = CaptureReader::new(GOLDEN_FILE).expect("header");
    assert_eq!(*reader.header(), header());
    let mut kinds = Vec::new();
    while let Some(record) = reader.next_record().expect("valid") {
        if let Record::Snapshot(snapshot) = record {
            assert_eq!(snapshot.instrument_id, 1);
            assert_eq!(snapshot.bids[0].quantity.atoms(), u64::MAX);
            assert_eq!(snapshot.bids[1].price.atoms(), 99_000_000);
            assert_eq!(snapshot.asks[0].order_count, u32::MAX);
        }
        kinds.push(record.kind_name());
    }
    assert_eq!(
        kinds,
        [
            "generation_started",
            "snapshot",
            "snapshot",
            "generation_ended",
            "generation_started",
            "generation_ended",
            "footer"
        ]
    );
}

/// Regenerates the golden fixture after an approved format change:
/// `cargo test -p mm-app --test format -- --ignored`.
#[test]
#[ignore = "maintenance: rewrites tests/fixtures/golden-v2.mmcap"]
fn regenerate_golden_fixture() {
    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/golden-v2.mmcap");
    std::fs::write(path, golden_from_specification()).expect("write fixture");
}

fn nonzero(value: u64) -> NonZeroU64 {
    NonZeroU64::new(value).expect("nonzero")
}

fn levels(count: usize, first: u64, step: i64, quantity: u64, order_count: u32) -> Vec<BookLevel> {
    (0..count)
        .map(|index| BookLevel {
            price: Price::from_atoms(first.wrapping_add_signed(step * index as i64))
                .expect("positive"),
            quantity: Quantity::from_atoms(quantity),
            order_count,
        })
        .collect()
}

fn snapshot_record(record_seq: u64, bids: Vec<BookLevel>, asks: Vec<BookLevel>) -> FeedRecord {
    FeedRecord {
        record_seq: nonzero(record_seq),
        event: FeedEvent::Snapshot(Arc::new(MarketDataUpdate {
            generation: nonzero(u64::MAX),
            sequence: nonzero(u64::MAX - 1),
            received_at: MonotonicNanos::new(u64::MAX),
            snapshot: ValidatedBookSnapshot::new(
                InstrumentId::new(u32::MAX).expect("nonzero"),
                UnixMillis::new(u64::MAX),
                bids,
                asks,
            )
            .expect("valid book"),
        })),
    }
}

fn round_trip(record: &FeedRecord, max_depth: usize) -> Vec<u8> {
    let mut payload = Vec::new();
    encode_feed_record(record, max_depth, &mut payload).expect("encode");
    let (mut bids, mut asks) = (Vec::new(), Vec::new());
    let decoded = decode_record(&payload, max_depth, &mut bids, &mut asks).expect("decode");
    assert_eq!(decoded.to_feed_record().as_ref(), Some(record));
    payload
}

#[test]
fn every_record_type_and_boundary_value_round_trips() {
    for reason in GenerationEndReason::ALL {
        let payload = round_trip(
            &FeedRecord {
                record_seq: nonzero(u64::MAX),
                event: FeedEvent::GenerationEnded {
                    generation: nonzero(u64::MAX),
                    observed_at: MonotonicNanos::new(u64::MAX),
                    reason,
                },
            },
            64,
        );
        assert_eq!(payload.len(), 4 + 25);
        assert_eq!(payload[28], layout::end_reason_code(reason));
    }
    for observed in [0, 1, u64::MAX] {
        let payload = round_trip(
            &FeedRecord {
                record_seq: nonzero(1),
                event: FeedEvent::GenerationStarted {
                    generation: nonzero(u64::MAX),
                    observed_at: MonotonicNanos::new(observed),
                },
            },
            64,
        );
        assert_eq!(payload.len(), 4 + 24);
    }
    let mut footer = Vec::new();
    encode_footer(u64::MAX, &mut footer);
    let (mut bids, mut asks) = (Vec::new(), Vec::new());
    assert_eq!(
        decode_record(&footer, 64, &mut bids, &mut asks),
        Ok(Record::Footer {
            last_record_seq: u64::MAX
        })
    );
    // Largest and smallest representable level values, on one side each: a
    // book holding both would be crossed.
    for (bids, asks) in [
        (levels(2, u64::MAX, -1, u64::MAX, u32::MAX), vec![]),
        (vec![], levels(2, 1, 1, 1, 1)),
    ] {
        round_trip(&snapshot_record(1, bids, asks), 64);
    }
}

#[test]
fn depths_of_5_20_and_64_levels_and_empty_or_one_sided_books_round_trip() {
    for (bids, asks, bytes) in [
        (0, 0, 52),
        (1, 0, 72),
        (0, 1, 72),
        (5, 5, 252),
        (20, 20, 852),
        (64, 64, 2_612),
        (0, 64, 1_332),
        (64, 0, 1_332),
    ] {
        let record = snapshot_record(
            7,
            levels(bids, 80_000_000_000, -1_000_000, 12_345, 3),
            levels(asks, 80_001_000_000, 1_000_000, u64::MAX, u32::MAX),
        );
        let payload = round_trip(&record, 64);
        assert_eq!(payload.len(), bytes, "{bids}/{asks}");
    }
    // The shared depth of 64 levels per side is the largest snapshot (2,612
    // bytes), whatever limit the caller passes.
    let deepest = snapshot_record(
        1,
        levels(64, 5_000_000_000, -1, 1, 1),
        levels(64, 5_000_000_001, 1, 1, 1),
    );
    assert_eq!(round_trip(&deepest, 1_024).len(), 2_612);
}

#[test]
fn depth_above_the_limit_is_refused_by_writer_and_reader() {
    // Above the header limit: refused by the encoder and the decoder.
    let record = snapshot_record(1, vec![], levels(21, 1, 1, 1, 1));
    let mut payload = Vec::new();
    assert_eq!(
        encode_feed_record(&record, 20, &mut payload),
        Err(layout::EncodeError::Depth {
            side: BookSide::Asks,
            count: 21,
            max_depth: 20
        })
    );
    assert!(payload.is_empty(), "nothing is appended on error");
    encode_feed_record(&record, 21, &mut payload).expect("encode");
    let (mut bids, mut asks) = (Vec::new(), Vec::new());
    assert_eq!(
        decode_record(&payload, 20, &mut bids, &mut asks),
        Err(DecodeError::Depth {
            side: BookSide::Asks,
            count: 21,
            max_depth: 20
        })
    );
    // Above the shared book depth: no typed snapshot can hold 65 levels, and
    // a payload declaring them is refused whatever limit the caller passes,
    // before any level is read.
    let deep: Vec<BookLevel> = levels(65, 1, 1, 1, 1);
    assert!(
        ValidatedBookSnapshot::new(
            InstrumentId::new(1).expect("nonzero"),
            UnixMillis::new(1),
            vec![],
            deep.clone()
        )
        .is_err()
    );
    for declared in [65, 1_024, usize::MAX] {
        for (bids_side, asks_side, side) in [
            (&deep[..], &[][..], BookSide::Bids),
            (&[][..], &deep[..], BookSide::Asks),
        ] {
            let payload = common::raw_snapshot_payload(1, 1, 1, 1, bids_side, asks_side);
            assert_eq!(
                decode_record(&payload, declared, &mut bids, &mut asks),
                Err(DecodeError::Depth {
                    side,
                    count: 65,
                    max_depth: 64
                }),
                "{declared}"
            );
        }
    }
    // 1,024 levels, the former configuration maximum, likewise.
    let former: Vec<BookLevel> = levels(1_024, 5_000_000_000, -1, 1, 1);
    let payload = common::raw_snapshot_payload(1, 1, 1, 1, &former, &[]);
    assert!(matches!(
        decode_record(&payload, 1_024, &mut bids, &mut asks),
        Err(DecodeError::Depth {
            count: 1_024,
            max_depth: 64,
            ..
        })
    ));
}

/// Rewrites a payload as a later writer that appended `extra_block` bytes to
/// the fixed block and `extra_level` bytes to every level would.
fn widen(payload: &[u8], extra_block: usize, extra_level: usize) -> Vec<u8> {
    let (kind, stride, block_len) = (
        payload[0],
        usize::from(payload[1]),
        usize::from(u16::from_le_bytes([payload[2], payload[3]])),
    );
    let new_stride = if stride == 0 { 0 } else { stride + extra_level };
    let mut out = vec![kind, new_stride as u8];
    out.extend_from_slice(&((block_len + extra_block) as u16).to_le_bytes());
    out.extend_from_slice(&payload[4..4 + block_len]);
    out.extend(std::iter::repeat_n(0xA5, extra_block));
    if stride != 0 {
        for level in payload[4 + block_len..].chunks_exact(stride) {
            out.extend_from_slice(level);
            out.extend(std::iter::repeat_n(0x5A, extra_level));
        }
    }
    out
}

#[test]
fn readers_skip_fields_appended_by_a_later_revision() {
    let records = stream(40, 20, 15);
    let capture = common::capture_with(header(), completed(&records));
    let (preamble, payloads) = split(&capture);
    let widened: Vec<Vec<u8>> = payloads
        .iter()
        .enumerate()
        .map(|(index, payload)| {
            if index == 0 {
                payload.clone()
            } else {
                widen(payload, 8, 4)
            }
        })
        .collect();
    let later = assemble(&preamble, &widened);
    assert!(later.len() > capture.len());
    let mut reader = CaptureReader::new(later.as_slice()).expect("header");
    let mut replayed = Vec::new();
    while let Some(record) = reader.next_record().expect("valid") {
        replayed.extend(record.to_feed_record());
    }
    assert_eq!(replayed, records);
}

#[test]
fn incompatible_layouts_and_unknown_codes_are_rejected() {
    let started = Spec::default().u8(1).u8(0).u16(24).u64(1).u64(1).u64(1).0;
    let ended = Spec::default()
        .u8(3)
        .u8(0)
        .u16(25)
        .u64(1)
        .u64(1)
        .u64(1)
        .u8(8)
        .0;
    let snapshot = Spec::default()
        .u8(2)
        .u8(20)
        .u16(48)
        .u64(1)
        .u64(1)
        .u64(1)
        .u64(1)
        .u64(1)
        .u32(1)
        .u16(1)
        .u16(0)
        .level(1, 1, 1)
        .0;
    let check = |payload: &[u8], expected: DecodeError| {
        let (mut bids, mut asks) = (Vec::new(), Vec::new());
        assert_eq!(
            decode_record(payload, 64, &mut bids, &mut asks),
            Err(expected),
            "{payload:02x?}"
        );
    };
    let patched = |payload: &[u8], at: usize, bytes: &[u8]| {
        let mut payload = payload.to_vec();
        payload[at..at + bytes.len()].copy_from_slice(bytes);
        payload
    };
    for kind in [0, 5, 0x80, 0xff] {
        check(
            &patched(&started, 0, &[kind]),
            DecodeError::UnknownKind(kind),
        );
    }
    // Blocks shorter than this version defines.
    check(
        &patched(&started, 2, &23_u16.to_le_bytes()),
        DecodeError::BlockLen {
            kind: 1,
            block_len: 23,
        },
    );
    check(
        &patched(&snapshot, 2, &47_u16.to_le_bytes()),
        DecodeError::BlockLen {
            kind: 2,
            block_len: 47,
        },
    );
    // Levels shorter than 20 bytes, and a stride where no levels exist.
    check(
        &patched(&snapshot, 1, &[19]),
        DecodeError::LevelStride {
            kind: 2,
            level_stride: 19,
        },
    );
    check(
        &patched(&started, 1, &[20]),
        DecodeError::LevelStride {
            kind: 1,
            level_stride: 20,
        },
    );
    for code in [0, 9, 0xff] {
        check(
            &patched(&ended, 28, &[code]),
            DecodeError::UnknownEndReason(code),
        );
    }
    // Lengths that disagree with the prefix and counts.
    check(&started[..3], DecodeError::Truncated(3));
    check(
        &started[..27],
        DecodeError::Length {
            expected: 28,
            found: 27,
        },
    );
    check(
        &[started.as_slice(), &[0]].concat(),
        DecodeError::Length {
            expected: 28,
            found: 29,
        },
    );
    check(
        &patched(&snapshot, 48, &2_u16.to_le_bytes()),
        DecodeError::Length {
            expected: 92,
            found: 72,
        },
    );
    check(
        &snapshot[..71],
        DecodeError::Length {
            expected: 72,
            found: 71,
        },
    );
    // Financial values the domain cannot hold.
    for (at, field) in [(52, "price"), (60, "quantity"), (68, "order count")] {
        let width = if field == "order count" { 4 } else { 8 };
        check(
            &patched(&snapshot, at, &vec![0; width]),
            DecodeError::Level {
                side: BookSide::Bids,
                index: 0,
                field,
            },
        );
    }
}

fn header_payload(edit: impl FnOnce(&mut serde_json::Value)) -> Vec<u8> {
    let mut value: serde_json::Value = serde_json::from_str(GOLDEN_HEADER).expect("json");
    edit(&mut value);
    serde_json::to_vec(&value).expect("json")
}

fn with_header(payload: Vec<u8>) -> Vec<u8> {
    let (preamble, mut payloads) = split(&complete_capture());
    payloads[0] = payload;
    assemble(&preamble, &payloads)
}

#[test]
fn unsupported_preambles_and_headers_are_rejected() {
    let (_, payloads) = split(&complete_capture());
    let mut reference = preamble_with(1, 1, 1_001, 2, 1);
    assert!(verify_stream(assemble(&reference, &payloads).as_slice()).is_ok());
    for (preamble, field, found) in [
        (preamble_with(2, 1, 1_001, 2, 1), "container version", 2),
        (preamble_with(0, 1, 1_001, 2, 1), "container version", 0),
        (preamble_with(1, 2, 1_001, 2, 1), "codec", 2),
        (preamble_with(1, 1, 1_000, 2, 1), "schema ID", 1_000),
        (preamble_with(1, 1, 1_001, 1, 1), "schema version", 1),
        (preamble_with(1, 1, 1_001, 3, 1), "schema version", 3),
        (preamble_with(1, 1, 1_001, 2, 0), "checksum algorithm", 0),
        (preamble_with(1, 1, 1_001, 2, 2), "checksum algorithm", 2),
    ] {
        let error = verify_stream(assemble(&preamble, &payloads).as_slice()).expect_err(field);
        assert!(
            matches!(
                error,
                VerifyError::Preamble(mm_app::capture::container::PreambleError::Unsupported {
                    field: f,
                    found: n
                }) if f == field && n == found
            ),
            "{error:?}"
        );
    }
    reference[20] ^= 1;
    assert!(matches!(
        verify_stream(assemble(&reference, &payloads).as_slice()),
        Err(VerifyError::Preamble(
            mm_app::capture::container::PreambleError::Checksum
        ))
    ));
    let mut text = complete_capture();
    text[..8].copy_from_slice(b"{\"kind\":");
    assert!(matches!(
        verify_stream(text.as_slice()),
        Err(VerifyError::Preamble(
            mm_app::capture::container::PreambleError::Magic
        ))
    ));

    type Expected = fn(&HeaderError) -> bool;
    let header_cases: [(Vec<u8>, Expected); 9] = [
        (header_payload(|v| v["schema_version"] = 1.into()), |e| {
            *e == HeaderError::SchemaVersion(1)
        }),
        (header_payload(|v| v["schema_version"] = 3.into()), |e| {
            *e == HeaderError::SchemaVersion(3)
        }),
        (
            header_payload(|v| v["environment"] = "mainnet".into()),
            |e| *e == HeaderError::Environment,
        ),
        (
            header_payload(|v| v["instrument"]["instrument_id"] = 0.into()),
            |e| *e == HeaderError::InstrumentId,
        ),
        (
            header_payload(|v| v["instrument"]["quantity_scale"] = "1000".into()),
            |e| *e == HeaderError::QuantityScale(1_000),
        ),
        (
            header_payload(|v| v["config"]["max_depth"] = 0.into()),
            |e| *e == HeaderError::MaxDepth(0),
        ),
        (header_payload(|v| v["added_field"] = 1.into()), |e| {
            matches!(e, HeaderError::Json(_))
        }),
        (header_payload(|v| v["kind"] = "snapshot".into()), |e| {
            matches!(e, HeaderError::Json(_))
        }),
        (
            // A u64 written as a JSON number instead of a decimal string.
            header_payload(|v| v["started_at_unix_ms"] = 1_800_000_000_000_u64.into()),
            |e| matches!(e, HeaderError::Json(_)),
        ),
    ];
    for (payload, expected) in header_cases {
        let error = verify_stream(with_header(payload).as_slice()).expect_err("header");
        assert!(
            matches!(&error, VerifyError::Header(e) if expected(e)),
            "{error:?}"
        );
    }
    assert!(Header::decode(GOLDEN_HEADER.as_bytes()).is_ok());
}

/// The complete capture with one field of payload `index` replaced.
fn patched(index: usize, at: usize, bytes: &[u8]) -> Vec<u8> {
    let (preamble, mut payloads) = split(&complete_capture());
    payloads[index][at..at + bytes.len()].copy_from_slice(bytes);
    assemble(&preamble, &payloads)
}

#[test]
fn records_that_break_qualification_rules_are_rejected() {
    // Payloads: 0 header, 1 start g1, 2 and 3 snapshots, 4 end g1, 5 start
    // g2, 6 end g2, 7 footer. A field sits at 4 + its block offset.
    let invalid = |bytes: Vec<u8>, frame: u64, detail: &str| {
        let error = verify_stream(bytes.as_slice()).expect_err(detail);
        assert!(
            matches!(&error, VerifyError::Invalid { frame: f, detail: d } if *f == frame && *d == detail),
            "{detail}: {error:?}"
        );
    };
    invalid(
        patched(2, 36, &2_u64.to_le_bytes()),
        3,
        "snapshot sequence is not contiguous",
    );
    invalid(
        patched(2, 12, &2_u64.to_le_bytes()),
        3,
        "snapshot is outside its generation",
    );
    invalid(
        patched(2, 44, &2_u32.to_le_bytes()),
        3,
        "instrument differs from the header",
    );
    invalid(
        patched(2, 20, &9_u64.to_le_bytes()),
        3,
        "local observation time goes backwards",
    );
    invalid(
        patched(3, 28, &1_799_999_999_999_u64.to_le_bytes()),
        4,
        "source time goes backwards in a generation",
    );
    invalid(
        patched(4, 12, &2_u64.to_le_bytes()),
        5,
        "end record has no matching generation",
    );
    invalid(
        patched(5, 12, &3_u64.to_le_bytes()),
        6,
        "generation is not the next one",
    );
    // Bid prices at levels 0 and 1 swapped, and a bid at the ask price.
    invalid(
        patched(2, 52, &99_000_000_u64.to_le_bytes()),
        3,
        "side is not strictly ordered",
    );
    invalid(
        patched(2, 52, &101_000_000_u64.to_le_bytes()),
        3,
        "book is crossed or locked",
    );

    for (bytes, frame, expected, found) in [
        (patched(2, 4, &3_u64.to_le_bytes()), 3, 2, 3),
        (patched(1, 4, &2_u64.to_le_bytes()), 2, 1, 2),
        (patched(7, 4, &5_u64.to_le_bytes()), 8, 6, 5),
    ] {
        let error = verify_stream(bytes.as_slice()).expect_err("sequence");
        assert!(
            matches!(error, VerifyError::RecordSequence { frame: f, expected: e, found: n }
                if f == frame && e == expected && n == found),
            "{error:?}"
        );
    }

    let decode = |bytes: Vec<u8>, expected: DecodeError| {
        let error = verify_stream(bytes.as_slice()).expect_err("decode");
        assert!(
            matches!(error, VerifyError::Decode { error: e, .. } if e == expected),
            "{error:?}"
        );
    };
    decode(patched(2, 0, &[9]), DecodeError::UnknownKind(9));
    decode(patched(4, 28, &[0]), DecodeError::UnknownEndReason(0));
    decode(
        patched(2, 72, &0_u64.to_le_bytes()),
        DecodeError::Level {
            side: BookSide::Bids,
            index: 1,
            field: "price",
        },
    );
    // The header limits depth to one level per side; the snapshot has two bids.
    decode(
        with_header(header_payload(|v| v["config"]["max_depth"] = 1.into())),
        DecodeError::Depth {
            side: BookSide::Bids,
            count: 2,
            max_depth: 1,
        },
    );
}

#[test]
fn removed_duplicated_and_reordered_frames_are_rejected() {
    let (preamble, payloads) = split(&complete_capture());
    for index in 0..payloads.len() {
        let mut removed = payloads.clone();
        removed.remove(index);
        assert!(
            verify_stream(assemble(&preamble, &removed).as_slice()).is_err(),
            "removed {index}"
        );
        let mut duplicated = payloads.clone();
        duplicated.insert(index, payloads[index].clone());
        assert!(
            verify_stream(assemble(&preamble, &duplicated).as_slice()).is_err(),
            "duplicated {index}"
        );
        if index + 1 < payloads.len() {
            let mut swapped = payloads.clone();
            swapped.swap(index, index + 1);
            assert!(
                verify_stream(assemble(&preamble, &swapped).as_slice()).is_err(),
                "swapped {index}"
            );
        }
    }
    let mut without_footer = payloads.clone();
    without_footer.pop();
    assert!(matches!(
        verify_stream(assemble(&preamble, &without_footer).as_slice()),
        Err(VerifyError::MissingFooter)
    ));
    let valid = complete_capture();
    for tail in [vec![0], vec![0; 8], common::frame(&payloads[7])] {
        let error = verify_stream([valid.as_slice(), &tail].concat().as_slice()).expect_err("tail");
        assert!(
            matches!(error, VerifyError::TrailingData { offset } if offset == valid.len() as u64),
            "{error:?}"
        );
    }
    assert!(matches!(
        verify_stream(&valid[..24]),
        Err(VerifyError::MissingHeader)
    ));
    assert!(matches!(
        verify_stream(&[][..]),
        Err(VerifyError::Truncated { offset: 0 })
    ));
}

#[test]
fn corrupted_length_prefixes_are_rejected_before_any_large_read() {
    let valid = complete_capture();
    let (_, payloads) = split(&valid);
    let mut offset = 24;
    for (index, payload) in payloads.iter().enumerate() {
        let length = payload.len() as u32;
        for corrupt in [
            0,
            1,
            3,
            4,
            length - 1,
            length + 1,
            length + 8,
            1 << 20,
            (1 << 20) + 1,
            u32::MAX / 2,
            u32::MAX,
        ] {
            let mut bytes = valid.clone();
            bytes[offset..offset + 4].copy_from_slice(&corrupt.to_le_bytes());
            let error = verify_stream(bytes.as_slice()).expect_err("length");
            if corrupt > 1 << 20 {
                assert!(
                    matches!(error, VerifyError::FrameLength { frame, length, .. }
                        if frame == index as u64 + 1 && length == corrupt),
                    "{error:?}"
                );
            } else {
                assert!(
                    matches!(
                        error,
                        VerifyError::FrameChecksum { .. } | VerifyError::Truncated { .. }
                    ),
                    "frame {index} length {corrupt}: {error:?}"
                );
            }
        }
        offset += 8 + payload.len();
    }
}

#[test]
fn random_payloads_never_panic_and_never_yield_invalid_levels() {
    let mut rng = Rng(0x0dd_ba11);
    let (mut bids, mut asks) = (Vec::new(), Vec::new());
    let mut accepted = 0;
    for _ in 0..200_000 {
        let length = rng.below(300) as usize;
        let mut payload: Vec<u8> = (0..length).map(|_| rng.draw() as u8).collect();
        // Bias towards plausible prefixes so the deeper checks are reached.
        if length >= 4 && rng.below(2) == 0 {
            payload[0] = 1 + rng.below(4) as u8;
            payload[1] = [0, 20, 24][rng.below(3) as usize];
            let block = [8_u16, 24, 25, 48][rng.below(4) as usize];
            payload[2..4].copy_from_slice(&block.to_le_bytes());
        }
        if let Ok(record) = decode_record(&payload, 64, &mut bids, &mut asks) {
            accepted += 1;
            if let Record::Snapshot(snapshot) = record {
                for level in snapshot.bids.iter().chain(snapshot.asks) {
                    assert!(level.quantity.atoms() > 0 && level.order_count > 0);
                }
                assert!(snapshot.bids.len() <= 64 && snapshot.asks.len() <= 64);
            }
        }
    }
    assert!(accepted > 0, "the bias reaches valid layouts");

    // Random files behind a valid preamble and header.
    let valid = complete_capture();
    let prefix = &valid[..24 + 8 + GOLDEN_HEADER.len()];
    for _ in 0..20_000 {
        let length = rng.below(400) as usize;
        let mut bytes = prefix.to_vec();
        bytes.extend((0..length).map(|_| rng.draw() as u8));
        assert!(verify_stream(bytes.as_slice()).is_err());
    }
}

#[test]
fn integer_values_survive_without_precision_loss() {
    // Values a double cannot hold exactly.
    for value in [u64::MAX, u64::MAX - 1, (1 << 53) + 1, 9_007_199_254_740_993] {
        let record = snapshot_record(
            value,
            levels(1, value - 1, 0, value, u32::MAX),
            levels(1, value, 0, value - 1, u32::MAX - 1),
        );
        let mut payload = Vec::new();
        encode_feed_record(&record, 64, &mut payload).expect("encode");
        let (mut bids, mut asks) = (Vec::new(), Vec::new());
        let Ok(Record::Snapshot(snapshot)) = decode_record(&payload, 64, &mut bids, &mut asks)
        else {
            panic!("snapshot");
        };
        assert_eq!(snapshot.record_seq, value);
        assert_eq!(snapshot.bids[0].price.atoms(), value - 1);
        assert_eq!(snapshot.asks[0].price.atoms(), value);
        assert_eq!(snapshot.asks[0].quantity.atoms(), value - 1);
        assert_eq!(snapshot.asks[0].order_count, u32::MAX - 1);
    }
}

#[test]
fn a_reader_cannot_continue_past_a_rejected_record() {
    // The first snapshot has an unknown kind; every later frame is valid.
    let bytes = patched(2, 0, &[9]);
    let mut reader = CaptureReader::new(bytes.as_slice()).expect("header");
    assert!(matches!(
        reader.next_record(),
        Ok(Some(Record::GenerationStarted { .. }))
    ));
    assert!(matches!(
        reader.next_record(),
        Err(VerifyError::Decode {
            frame: 3,
            error: DecodeError::UnknownKind(9),
            ..
        })
    ));
    for _ in 0..3 {
        assert!(matches!(reader.next_record(), Err(VerifyError::Stopped)));
    }
    assert_eq!(reader.summary().records, 1);
}
