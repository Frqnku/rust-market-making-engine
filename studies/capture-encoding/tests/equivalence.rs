//! Every format must carry the same data without loss, and the baseline must be
//! the product's own encoding.

use capture_encoding_study::capture::run_writer;
use capture_encoding_study::codec::Codec;
use capture_encoding_study::container::{Format, export_jsonl};
use capture_encoding_study::legacy::{CaptureWriter, Header, verify_stream};
use capture_encoding_study::model::{Decoded, Input};
use capture_encoding_study::{FORMATS, JsonlV1, dataset, for_each_codec, replay, with_format};
use mm_app::capture::{CaptureSink, CaptureStats};
use mm_engine::{
    CaptureMessage, FeedEvent, FeedRecord, GenerationEndReason, MarketDataUpdate, MonotonicNanos,
};
use std::io::{self, Write};
use std::num::NonZeroU64;
use std::sync::{Arc, Mutex};

#[derive(Clone, Default)]
struct Memory(Arc<Mutex<Vec<u8>>>);

impl Write for Memory {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().expect("sink").extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl CaptureSink for Memory {
    fn sync(&mut self) -> io::Result<()> {
        Ok(())
    }
    fn publish(&mut self) -> io::Result<mm_app::capture::Publication> {
        Ok(mm_app::capture::Publication {
            directory: mm_app::capture::DirectorySync::Synced,
            partial_left: false,
        })
    }
}

/// Records at the limits of every field type.
fn extremes() -> Vec<FeedRecord> {
    use mm_domain::{BookLevel, InstrumentId, Price, Quantity, UnixMillis, ValidatedBookSnapshot};
    let max = NonZeroU64::new(u64::MAX).expect("nonzero");
    let one = NonZeroU64::MIN;
    let level = |price: u64, quantity: u64, order_count: u32| BookLevel {
        price: Price::from_atoms(price).expect("positive"),
        quantity: Quantity::from_atoms(quantity),
        order_count,
    };
    let snapshot = |bids: Vec<BookLevel>, asks: Vec<BookLevel>| FeedRecord {
        record_seq: max,
        event: FeedEvent::Snapshot(Arc::new(MarketDataUpdate {
            generation: max,
            sequence: max,
            received_at: MonotonicNanos::new(u64::MAX),
            snapshot: ValidatedBookSnapshot::new(
                InstrumentId::new(u32::MAX).expect("nonzero"),
                UnixMillis::new(u64::MAX),
                bids,
                asks,
            )
            .expect("valid book"),
        })),
    };
    // Extremes within the domain book invariant (Lot 03): positive quantity
    // and order count, ordered sides, at most 64 levels, uncrossed.
    let top_bids: Vec<BookLevel> = (0..64)
        .map(|i| level(u64::MAX - i, u64::MAX, u32::MAX))
        .collect();
    let bottom_asks: Vec<BookLevel> = (1..=64).map(|i| level(i, u64::MAX, u32::MAX)).collect();
    let mut records = vec![
        snapshot(Vec::new(), Vec::new()),
        snapshot(vec![level(1, 1, 1)], Vec::new()),
        snapshot(Vec::new(), vec![level(u64::MAX, u64::MAX, u32::MAX)]),
        snapshot(top_bids, Vec::new()),
        snapshot(Vec::new(), bottom_asks),
        FeedRecord {
            record_seq: one,
            event: FeedEvent::GenerationStarted {
                generation: max,
                observed_at: MonotonicNanos::new(0),
            },
        },
    ];
    for reason in GenerationEndReason::ALL {
        records.push(FeedRecord {
            record_seq: one,
            event: FeedEvent::GenerationEnded {
                generation: one,
                observed_at: MonotonicNanos::new(u64::MAX),
                reason,
            },
        });
    }
    records
}

fn all_records() -> Vec<FeedRecord> {
    let mut records = extremes();
    for depth in [5, 20, 64] {
        records.extend(dataset::pool(depth).into_iter().take(300));
    }
    records.extend(dataset::stream(500, 20, 100));
    for name in dataset::REAL_FILES {
        records.extend(dataset::recorded(name).1);
    }
    records
}

fn round_trip<C: Codec>() {
    let (mut codec, mut payload, mut decoded) = (C::default(), Vec::new(), Decoded::default());
    let records = all_records();
    let mut inputs: Vec<Input<'_>> = records.iter().map(Input::Feed).collect();
    inputs.push(Input::Footer { last_record_seq: 0 });
    inputs.push(Input::Footer {
        last_record_seq: u64::MAX,
    });
    for input in inputs {
        payload.clear();
        codec.encode(input, &mut payload).expect("encode");
        codec
            .decode(&payload, &mut decoded)
            .unwrap_or_else(|e| panic!("{} {e}: {input:?}", C::NAME));
        assert!(decoded.matches(input), "{} lost data: {input:?}", C::NAME);
        if C::BORROWS
            && matches!(input, Input::Feed(r) if matches!(r.event, FeedEvent::Snapshot(_)))
        {
            let Input::Feed(record) = input else {
                unreachable!()
            };
            let FeedEvent::Snapshot(u) = &record.event else {
                unreachable!()
            };
            let mut expected = record
                .record_seq
                .get()
                .wrapping_add(u.generation.get())
                .wrapping_add(u.received_at.get())
                .wrapping_add(u.snapshot.exchange_time().get())
                .wrapping_add(u.sequence.get())
                .wrapping_add(u.snapshot.instrument().get().into());
            for l in u.snapshot.bids().iter().chain(u.snapshot.asks()) {
                expected = expected
                    .wrapping_add(l.price.atoms())
                    .wrapping_add(l.quantity.atoms())
                    .wrapping_add(l.order_count.into());
            }
            assert_eq!(codec.fold(&payload), Ok(expected), "{} fold", C::NAME);
        }
    }
}

#[test]
fn every_codec_round_trips_every_field() {
    for_each_codec!(C => { round_trip::<C>() });
}

fn production(header: &Header, records: &[FeedRecord]) -> Vec<u8> {
    let sink = Memory::default();
    let bytes = Arc::clone(&sink.0);
    let writer = CaptureWriter::new(sink, header.clone(), Arc::new(CaptureStats::default()))
        .expect("header");
    let (sender, receiver) = tokio::sync::mpsc::channel(records.len() + 1);
    for record in records {
        sender.try_send(clone_record(record)).expect("capacity");
    }
    sender
        .try_send(CaptureMessage::Complete {
            last_record_seq: records.len() as u64,
        })
        .expect("capacity");
    writer.run(receiver).expect("complete");
    bytes.lock().expect("sink").clone()
}

fn clone_record(record: &FeedRecord) -> CaptureMessage {
    let event = match &record.event {
        FeedEvent::GenerationStarted {
            generation,
            observed_at,
        } => FeedEvent::GenerationStarted {
            generation: *generation,
            observed_at: *observed_at,
        },
        FeedEvent::Snapshot(update) => FeedEvent::Snapshot(Arc::clone(update)),
        FeedEvent::GenerationEnded {
            generation,
            observed_at,
            reason,
        } => FeedEvent::GenerationEnded {
            generation: *generation,
            observed_at: *observed_at,
            reason: *reason,
        },
    };
    CaptureMessage::Record(FeedRecord {
        record_seq: record.record_seq,
        event,
    })
}

fn harness<F: Format>(header: &Header, records: &[FeedRecord]) -> Vec<u8> {
    let sink = Memory::default();
    let bytes = Arc::clone(&sink.0);
    let (sender, receiver) = tokio::sync::mpsc::channel(records.len() + 1);
    for record in records {
        sender.try_send(clone_record(record)).expect("capacity");
    }
    sender
        .try_send(CaptureMessage::Complete {
            last_record_seq: records.len() as u64,
        })
        .expect("capacity");
    run_writer::<F, _>(sink, header, receiver, Arc::default()).expect("complete");
    bytes.lock().expect("sink").clone()
}

#[test]
fn both_jsonl_codecs_write_the_product_bytes() {
    let header = dataset::header();
    let records = dataset::stream(2_000, 20, 300);
    let expected = production(&header, &records);
    assert_eq!(harness::<JsonlV1>(&header, &records), expected);
    assert_eq!(
        harness::<capture_encoding_study::JsonlTunedV1>(&header, &records),
        expected
    );
    verify_stream(expected.as_slice()).expect("qualified");
}

#[test]
fn recorded_captures_are_reproduced_byte_for_byte() {
    for name in dataset::REAL_FILES {
        let original = std::fs::read(dataset::data_dir().join(name)).expect("capture");
        let (header, records) = dataset::recorded(name);
        assert_eq!(production(&header, &records), original, "{name}");
        // Binary capture of the same records, exported back to JSON Lines.
        for format in FORMATS {
            with_format!(format, F => {
                let binary = harness::<F>(&header, &records);
                let mut exported = Vec::new();
                export_jsonl::<F>(binary.as_slice(), &mut exported)
                    .unwrap_or_else(|e| panic!("{format} {name}: {e}"));
                assert_eq!(exported, original, "{format} {name}");
            });
        }
    }
}

#[test]
fn every_format_replays_to_the_same_digest() {
    let header = dataset::header();
    let records = dataset::stream(3_000, 20, 500);
    let mut first = None;
    for format in FORMATS {
        with_format!(format, F => {
            let bytes = harness::<F>(&header, &records);
            let (read_header, summary) =
                replay::replay::<F>(bytes.as_slice(), true).expect(format);
            assert_eq!(read_header, header);
            assert_eq!(summary.bytes, bytes.len() as u64, "{format}");
            let key = (summary.records, summary.snapshots, summary.generations, summary.digest);
            assert_eq!(*first.get_or_insert(key), key, "{format}");
        });
    }
    let (records_seen, snapshots, generations, _) = first.expect("formats");
    assert_eq!(
        (records_seen, snapshots, generations),
        (records.len() as u64, 3_000, 6)
    );
}
