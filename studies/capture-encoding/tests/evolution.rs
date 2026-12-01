//! Schema evolution and interoperability, observed on the generated code.
//!
//! Assertions describe what each implementation actually does, including the
//! defects. A failure after a dependency upgrade means a finding changed.

use capture_encoding_study::codec::Codec;
use capture_encoding_study::codec::custom::Custom;
use capture_encoding_study::codec::jsonl::Jsonl;
use capture_encoding_study::codec::jsonl_tuned::JsonlTuned;
use capture_encoding_study::codec::sbe_ironsbe::IronSbe;
use capture_encoding_study::codec::sbe_sbegen::SbeGen;
use capture_encoding_study::codec::sbe_turbofan::Turbofan;
use capture_encoding_study::dataset;
use capture_encoding_study::generated::{
    ironsbe_v0, ironsbe_v1, sbe_gen_v0, sbe_gen_v1, turbofan_v0, turbofan_v1,
};
use capture_encoding_study::model::{Decoded, Input};
use ironsbe_core::decoder::SbeDecoder;
use mm_engine::{FeedEvent, FeedRecord};

fn record() -> FeedRecord {
    dataset::pool(3).into_iter().next().expect("pool")
}

fn encode<C: Codec>(record: &FeedRecord) -> Vec<u8> {
    let mut out = Vec::new();
    C::default()
        .encode(Input::Feed(record), &mut out)
        .expect("encode");
    out
}

fn decodes<C: Codec>(payload: &[u8], expected: &FeedRecord) -> bool {
    let mut decoded = Decoded::default();
    C::default().decode(payload, &mut decoded).is_ok() && decoded.matches(Input::Feed(expected))
}

/// A version 1 snapshot of `record`, with the optional fields set.
fn turbofan_v1_snapshot(record: &FeedRecord, venue_sequence: Option<u64>) -> Vec<u8> {
    let FeedEvent::Snapshot(u) = &record.event else {
        panic!("snapshot")
    };
    let bids: Vec<_> = u
        .snapshot
        .bids()
        .iter()
        .map(|l| turbofan_v1::SnapshotBids {
            price_atoms: l.price.atoms(),
            quantity_atoms: l.quantity.atoms(),
            order_count: l.order_count,
            bid_flags: Some(3),
        })
        .collect();
    let asks: Vec<_> = u
        .snapshot
        .asks()
        .iter()
        .map(|l| turbofan_v1::SnapshotAsks {
            price_atoms: l.price.atoms(),
            quantity_atoms: l.quantity.atoms(),
            order_count: l.order_count,
            ask_flags: Some(5),
        })
        .collect();
    let mut out = Vec::new();
    turbofan_v1::Snapshot {
        record_seq: record.record_seq.get(),
        generation: u.generation.get(),
        observed_mono_ns: u.received_at.get(),
        source_time_unix_ms: u.snapshot.exchange_time().get(),
        sequence: u.sequence.get(),
        instrument_id: u.snapshot.instrument().get(),
        venue_sequence,
        bids: &bids,
        asks: &asks,
    }
    .encode_into(&mut out)
    .expect("encode v1");
    out
}

// Turbofan writes the version 1 bytes used below. They are standard SBE: a
// longer root block, longer group entries and a higher header version.

#[test]
fn version_0_readers_skip_appended_block_and_entry_fields() {
    let record = record();
    let newer = turbofan_v1_snapshot(&record, Some(77));
    assert!(decodes::<Turbofan>(&newer, &record), "turbofan");
    assert!(decodes::<IronSbe>(&newer, &record), "ironsbe");
    // sbe_gen skips correctly too, but only after its schema ID is patched in:
    // it expects 0 (see `sbe_gen_drops_the_schema_id`).
    let mut patched = newer.clone();
    patched[4..6].copy_from_slice(&sbe_gen_v0::Snapshot::SCHEMA_ID.to_le_bytes());
    assert!(decodes::<SbeGen>(&patched, &record), "sbe_gen");
}

#[test]
fn turbofan_version_1_reads_version_0_with_fields_absent() {
    let old = encode::<Turbofan>(&record());
    let (turbofan_v1::Decoded::Snapshot(m), len) = turbofan_v1::decode(&old).expect("v0") else {
        panic!("snapshot")
    };
    assert_eq!(len, old.len());
    assert_eq!(m.venue_sequence(), None);
    assert!(
        m.bids()
            .all(|l| l.bid_flags().is_none() && l.price_atoms() > 0)
    );
    // A null optional written by version 1 also reads as absent.
    let null = turbofan_v1_snapshot(&record(), None);
    let (turbofan_v1::Decoded::Snapshot(m), _) = turbofan_v1::decode(&null).expect("v1") else {
        panic!("snapshot")
    };
    assert_eq!(m.venue_sequence(), None);
}

#[test]
fn ironsbe_version_1_reads_version_0_but_does_not_map_null_to_absent() {
    let old = encode::<IronSbe>(&record());
    let m = ironsbe_v1::SnapshotDecoder::decode(&old).expect("v0");
    assert_eq!(m.venue_sequence(), None);
    for entry in m.bids().expect("bids") {
        assert_eq!(entry.expect("entry").bid_flags(), None);
    }
    // The null value of a present optional field is returned as data.
    let null = turbofan_v1_snapshot(&record(), None);
    let m = ironsbe_v1::SnapshotDecoder::decode(&null).expect("v1");
    assert_eq!(m.venue_sequence(), Some(u64::MAX));
    // An encoder that does not set it leaves whatever the caller's buffer held
    // (zero here), which also reads as data.
    let mut buffer = [0_u8; 256];
    let length = {
        let e = ironsbe_v1::SnapshotEncoder::wrap(&mut buffer, 0).expect("wrap");
        e.finish().expect("finish")
    };
    let m = ironsbe_v1::SnapshotDecoder::decode(&buffer[..length]).expect("unset");
    assert_eq!(m.venue_sequence(), Some(0));
}

#[test]
fn sbe_gen_version_1_reads_version_0_with_fields_absent() {
    let old = encode::<SbeGen>(&record());
    let (head, body) = sbe_gen_v1::MessageHeader::parse_prefix(&old).expect("header");
    let (view, rest) = sbe_gen_v1::snapshot::parse_with_header(body, head).expect("body");
    assert_eq!(view.venue_sequence_value(), None);
    assert_eq!(view.record_seq_value(), Some(record().record_seq.get()));
    let bids = sbe_gen_v1::snapshot::parse_bids(rest).expect("bids");
    for entry in bids.iter() {
        assert!(entry.bid_flags().is_none() && entry.price_atoms().is_some());
    }
}

#[test]
fn a_new_enum_value_reaches_each_old_reader_differently() {
    let mut newer = Vec::new();
    turbofan_v1::GenerationEnded {
        record_seq: 1,
        generation: 1,
        observed_mono_ns: 1,
        reason: turbofan_v1::EndReason::ClockFault,
    }
    .encode_into(&mut newer)
    .expect("encode");

    let (turbofan_v0::Decoded::GenerationEnded(m), _) =
        turbofan_v0::decode(&newer).expect("turbofan")
    else {
        panic!("ended")
    };
    assert_eq!(m.reason().raw(), 9, "preserved as unknown");
    assert!(matches!(m.reason(), turbofan_v0::EndReason::Unknown(9)));

    let m = ironsbe_v0::GenerationEndedDecoder::decode(&newer).expect("ironsbe");
    assert!(
        matches!(m.reason(), ironsbe_v0::EndReason::ConnectFailed),
        "IronSBE silently reports an unknown value as the first variant"
    );

    let mut patched = newer.clone();
    patched[4..6].copy_from_slice(&0_u16.to_le_bytes());
    let (head, body) = sbe_gen_v0::MessageHeader::parse_prefix(&patched).expect("header");
    let (view, _) = sbe_gen_v0::generation_ended::parse_with_header(body, head).expect("body");
    assert_eq!(view.reason_value().map(|r| r.0), Some(9));
    assert_eq!(view.reason_enum(), None);

    // Every study adapter rejects it, as the product reader does.
    let mut decoded = Decoded::default();
    assert!(Turbofan::default().decode(&newer, &mut decoded).is_err());
    assert!(IronSbe.decode(&newer, &mut decoded).is_err());
    assert!(SbeGen.decode(&patched, &mut decoded).is_err());
}

#[test]
fn a_new_template_is_rejected_by_old_readers() {
    let mut newer = Vec::new();
    turbofan_v1::Trade {
        record_seq: 1,
        price_atoms: 2,
    }
    .encode_into(&mut newer)
    .expect("encode");
    let mut decoded = Decoded::default();
    assert!(Turbofan::default().decode(&newer, &mut decoded).is_err());
    assert!(IronSbe.decode(&newer, &mut decoded).is_err());
    assert!(SbeGen.decode(&newer, &mut decoded).is_err());
}

#[test]
fn turbofan_and_ironsbe_write_identical_bytes_for_version_0() {
    for record in dataset::stream(50, 20, 10) {
        assert_eq!(encode::<Turbofan>(&record), encode::<IronSbe>(&record));
    }
}

#[test]
fn sbe_gen_drops_the_schema_id() {
    let record = record();
    let standard = encode::<Turbofan>(&record);
    let other = encode::<SbeGen>(&record);
    assert_eq!(sbe_gen_v0::Snapshot::SCHEMA_ID, 0);
    assert_eq!(u16::from_le_bytes([standard[4], standard[5]]), 1001);
    assert_eq!(u16::from_le_bytes([other[4], other[5]]), 0);
    assert_eq!(standard[..4], other[..4]);
    assert_eq!(standard[6..], other[6..]);
    assert!(!decodes::<Turbofan>(&other, &record));
    assert!(!decodes::<IronSbe>(&other, &record));
    assert!(!decodes::<SbeGen>(&standard, &record));
}

#[test]
fn custom_readers_skip_appended_block_and_level_fields() {
    let record = record();
    let old = encode::<Custom>(&record);
    // Rewrite as a newer writer would: eight more block bytes and four more
    // bytes per level, announced by `block_len` and `level_stride`.
    let (prefix, body) = old.split_at(4);
    let (block, levels) = body.split_at(48);
    let mut newer = vec![prefix[0], 24, 56, 0];
    newer.extend_from_slice(block);
    newer.extend_from_slice(&[0xab; 8]);
    for level in levels.chunks(20) {
        newer.extend_from_slice(level);
        newer.extend_from_slice(&[0xcd; 4]);
    }
    assert!(decodes::<Custom>(&newer, &record));
    // Shorter than this version is refused. Reading older data from a newer
    // custom reader needs hand-written presence checks.
    let mut shorter = old.clone();
    shorter[2] = 40;
    assert!(!decodes::<Custom>(&shorter, &record));
    let mut unknown_kind = old;
    unknown_kind[0] = 9;
    assert!(!decodes::<Custom>(&unknown_kind, &record));
}

#[test]
fn json_readers_ignore_added_fields_and_reject_new_values() {
    let record = record();
    let line = String::from_utf8(encode::<Jsonl>(&record)).expect("utf-8");
    let added = line
        .replacen("\"sequence\"", "\"venue_sequence\":\"7\",\"sequence\"", 1)
        .replacen("\"order_count\"", "\"flags\":3,\"order_count\"", 1);
    assert!(decodes::<Jsonl>(added.as_bytes(), &record));
    assert!(decodes::<JsonlTuned>(added.as_bytes(), &record));
    let mut decoded = Decoded::default();
    for newer in [
        r#"{"kind":"generation_ended","record_seq":"1","generation":"1","observed_mono_ns":"1","reason":"clock_fault"}"#,
        r#"{"kind":"trade","record_seq":"1"}"#,
    ] {
        assert!(Jsonl.decode(newer.as_bytes(), &mut decoded).is_err());
        assert!(JsonlTuned.decode(newer.as_bytes(), &mut decoded).is_err());
    }
}
