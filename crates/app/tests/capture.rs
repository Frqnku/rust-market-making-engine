//! Capture publication, worker failures, qualification and replay.

mod common;

use common::{
    Fault, TempDir, TestSink, capture_with, complete_capture, complete_stream, completed, ended,
    header, level, open_gate, record, started, stream, update, write_messages,
};
use mm_app::capture::{
    BookSide, CaptureError, CaptureFile, CaptureReader, DirectorySync, EncodeError, HeaderError,
    Record, VerifyError, verify_capture, verify_stream,
};
use mm_engine::{CaptureMessage, FeedEvent, FeedRecord, GenerationEndReason};
use std::num::NonZeroU64;
use std::path::Path;
use std::sync::Arc;

#[test]
fn a_complete_run_is_published_and_qualifies() {
    let directory = TempDir::new("publish");
    let path = directory.join("btc.mmcap");
    let file = CaptureFile::create(&path, "run-1").expect("create");
    assert_eq!(directory.files(), ["btc.mmcap.run-1.partial"]);
    assert!(matches!(
        verify_capture(file.partial_path()),
        Err(VerifyError::Partial)
    ));

    let gate = open_gate();
    let report = write_messages(file, header(), complete_stream(), &gate).expect("complete");
    assert_eq!((report.records, report.snapshots), (6, 2));
    assert_eq!(directory.files(), ["btc.mmcap"]);
    assert_eq!(
        report.bytes,
        std::fs::metadata(&path).expect("metadata").len()
    );
    assert!(!gate.state().is_latched());

    let summary = verify_capture(&path).expect("qualified");
    assert_eq!(summary.header, header());
    assert_eq!(
        (summary.records, summary.generations, summary.snapshots),
        (6, 2, 2)
    );
    assert_eq!(summary.one_sided_snapshots, 0);
    assert_eq!(summary.depth_range, Some((1, 2)));
    assert_eq!(
        summary.end_reasons.iter().collect::<Vec<_>>(),
        [("shutdown", 1), ("transport_closed", 1)]
    );
    assert_eq!(summary.observed_range_mono_ns, Some((10, 60)));
    assert_eq!(
        summary.source_time_range_unix_ms,
        Some((1_800_000_000_001, 1_800_000_000_002))
    );
    assert_eq!(summary.bytes, report.bytes);
}

#[test]
fn an_empty_session_still_completes() {
    let bytes = capture_with(
        header(),
        vec![CaptureMessage::Complete { last_record_seq: 0 }],
    );
    let summary = verify_stream(bytes.as_slice()).expect("qualified");
    assert_eq!((summary.records, summary.snapshots), (0, 0));
    assert_eq!(summary.depth_range, None);
}

#[test]
fn replay_reproduces_every_written_record_exactly_and_deterministically() {
    let records = stream(3_000, 20, 700);
    let bytes = capture_with(header(), completed(&records));
    let replay = |bytes: &[u8]| {
        let mut reader = CaptureReader::new(bytes).expect("header");
        let mut replayed = Vec::new();
        while let Some(record) = reader.next_record().expect("valid") {
            match record.to_feed_record() {
                Some(event) => replayed.push(event),
                None => assert!(matches!(
                    record,
                    Record::Footer {
                        last_record_seq: 3_010
                    }
                )),
            }
        }
        (replayed, reader.summary().clone())
    };
    let (first, summary) = replay(&bytes);
    assert_eq!(first, records);
    assert_eq!(
        (summary.records, summary.generations, summary.snapshots),
        (3_010, 5, 3_000)
    );
    assert_eq!(summary.depth_range, Some((20, 20)));
    assert_eq!(summary.bytes, bytes.len() as u64);
    // A second pass over the same bytes yields the same events.
    assert_eq!(replay(&bytes).0, first);
}

#[test]
fn one_sided_and_empty_books_are_captured() {
    let book = |bids, asks| {
        let mut snapshot = Arc::try_unwrap(update(1, 1, 20)).expect("unique");
        snapshot.snapshot = common::book_at(snapshot.snapshot.exchange_time().get(), bids, asks);
        snapshot
    };
    let mut records = Vec::new();
    let mut seq = 0;
    let mut push = |event| {
        seq += 1;
        records.push(FeedRecord {
            record_seq: NonZeroU64::new(seq).expect("nonzero"),
            event,
        });
    };
    push(started(1, 10));
    for (sequence, (bids, asks)) in [
        (vec![], vec![]),
        (vec![level(100, 1)], vec![]),
        (vec![], vec![level(101, 1)]),
    ]
    .into_iter()
    .enumerate()
    {
        let mut snapshot = book(bids, asks);
        snapshot.sequence = NonZeroU64::new(sequence as u64 + 1).expect("nonzero");
        push(FeedEvent::Snapshot(Arc::new(snapshot)));
    }
    push(ended(1, 30, GenerationEndReason::Shutdown));
    let bytes = capture_with(header(), completed(&records));
    let summary = verify_stream(bytes.as_slice()).expect("qualified");
    assert_eq!((summary.snapshots, summary.one_sided_snapshots), (3, 3));
    assert_eq!(summary.depth_range, Some((0, 1)));
    let mut reader = CaptureReader::new(bytes.as_slice()).expect("header");
    let mut replayed = Vec::new();
    while let Some(record) = reader.next_record().expect("valid") {
        replayed.extend(record.to_feed_record());
    }
    assert_eq!(replayed, records);
}

#[test]
fn unusable_destinations_are_refused_before_any_connection() {
    let directory = TempDir::new("destination");
    let existing = directory.join("existing.mmcap");
    std::fs::write(&existing, "keep").expect("write");
    for path in [
        existing.clone(),
        directory.path().to_owned(),
        directory.join("missing").join("a.mmcap"),
        directory.join("a.partial"),
        Path::new("..").to_owned(),
    ] {
        assert!(
            matches!(
                CaptureFile::create(&path, "run"),
                Err(CaptureError::Destination(_))
            ),
            "{path:?}"
        );
    }
    assert_eq!(std::fs::read_to_string(existing).expect("read"), "keep");
    assert_eq!(directory.files(), ["existing.mmcap"]);
}

#[test]
fn an_unused_capture_file_can_be_discarded() {
    let directory = TempDir::new("discard");
    let file = CaptureFile::create(&directory.join("a.mmcap"), "run").expect("create");
    file.discard().expect("discard");
    assert!(directory.files().is_empty());
}

#[test]
fn publication_never_overwrites_a_file_created_during_the_run() {
    let directory = TempDir::new("clobber");
    let path = directory.join("a.mmcap");
    let file = CaptureFile::create(&path, "run").expect("create");
    std::fs::write(&path, "someone else").expect("write");
    let gate = open_gate();
    assert!(matches!(
        write_messages(file, header(), complete_stream(), &gate),
        Err(CaptureError::Io(_))
    ));
    assert!(gate.state().is_latched());
    assert_eq!(
        std::fs::read_to_string(&path).expect("read"),
        "someone else"
    );
    assert_eq!(directory.files(), ["a.mmcap", "a.mmcap.run.partial"]);
    // The synced partial file is complete but stays unpublished.
    assert!(matches!(
        verify_capture(&directory.join("a.mmcap.run.partial")),
        Err(VerifyError::Partial)
    ));
}

#[test]
fn an_abandoned_stream_stays_partial_and_does_not_qualify() {
    let directory = TempDir::new("abandoned");
    let path = directory.join("a.mmcap");
    let file = CaptureFile::create(&path, "run").expect("create");
    let mut messages = complete_stream();
    messages.pop();
    let gate = open_gate();
    assert!(matches!(
        write_messages(file, header(), messages, &gate),
        Err(CaptureError::Abandoned)
    ));
    assert!(gate.state().is_latched());
    assert_eq!(directory.files(), ["a.mmcap.run.partial"]);
    // Renaming a partial file does not make it complete.
    std::fs::rename(directory.join("a.mmcap.run.partial"), &path).expect("rename");
    assert!(matches!(
        verify_capture(&path),
        Err(VerifyError::MissingFooter)
    ));
}

#[test]
fn every_storage_failure_latches_the_gate_without_publication() {
    for fault in [Fault::Write, Fault::Flush, Fault::Sync, Fault::Publish] {
        let sink = TestSink::failing(fault);
        let state = Arc::clone(&sink.state);
        let gate = open_gate();
        let result = write_messages(sink, header(), complete_stream(), &gate);
        assert!(
            matches!(result, Err(CaptureError::Io(_))),
            "{fault:?}: {result:?}"
        );
        assert!(gate.state().is_latched(), "{fault:?}");
        assert!(gate.open(NonZeroU64::MIN).is_err(), "{fault:?}");
        assert!(!state.lock().expect("state").published, "{fault:?}");
    }
}

#[test]
fn a_record_gap_or_wrong_completion_count_fails() {
    for messages in [
        vec![record(2, started(1, 0))],
        vec![record(1, started(1, 0)), record(1, started(1, 0))],
        vec![
            record(1, started(1, 0)),
            record(2, ended(1, 0, GenerationEndReason::Shutdown)),
            CaptureMessage::Complete { last_record_seq: 3 },
        ],
    ] {
        let sink = TestSink::default();
        let state = Arc::clone(&sink.state);
        let gate = open_gate();
        assert!(matches!(
            write_messages(sink, header(), messages, &gate),
            Err(CaptureError::Sequence { .. })
        ));
        assert!(gate.state().is_latched());
        assert!(!state.lock().expect("state").published);
    }
}

#[test]
fn a_book_deeper_than_the_header_limit_fails_the_writer() {
    let mut shallow = header();
    shallow.config.max_depth = 1;
    let sink = TestSink::default();
    let state = Arc::clone(&sink.state);
    let gate = open_gate();
    let result = write_messages(sink, shallow, complete_stream(), &gate);
    assert!(
        matches!(
            result,
            Err(CaptureError::Encode(EncodeError::Depth {
                side: BookSide::Bids,
                count: 2,
                max_depth: 1
            }))
        ),
        "{result:?}"
    );
    assert!(gate.state().is_latched());
    assert!(!state.lock().expect("state").published);
}

#[test]
fn a_header_the_reader_would_refuse_is_never_written() {
    let mut mainnet = header();
    mainnet.environment = "mainnet".into();
    let mut deep = header();
    deep.config.max_depth = 65;
    let mut deeper = header();
    deeper.config.max_depth = 1_024;
    let mut scaled = header();
    scaled.instrument.price_scale = 100;
    for (header, expected) in [
        (mainnet, HeaderError::Environment),
        (deep, HeaderError::MaxDepth(65)),
        (deeper, HeaderError::MaxDepth(1_024)),
        (scaled, HeaderError::PriceScale(100)),
    ] {
        let sink = TestSink::default();
        let state = Arc::clone(&sink.state);
        let result = mm_app::capture::CaptureWriter::new(
            sink,
            header,
            Arc::new(mm_app::capture::CaptureStats::default()),
        );
        assert!(
            matches!(&result, Err(CaptureError::Header(error)) if *error == expected),
            "{:?}",
            result.err()
        );
        assert!(state.lock().expect("state").bytes.is_empty());
    }
}

/// Runs `messages` through the writer and, assembled without the writer,
/// through the reader. Both must refuse it with the same rule. Returns the
/// number of record frames the writer had written before refusing.
fn refused_by_writer_and_reader(messages: Vec<CaptureMessage>, detail: &str) -> usize {
    let last_record_seq = match messages.last() {
        Some(CaptureMessage::Complete { last_record_seq }) => *last_record_seq,
        _ => panic!("streams end with a completion"),
    };
    let raw = common::assemble_records(&header(), &common::records_of(&messages), last_record_seq);
    let reader_error = verify_stream(raw.as_slice()).expect_err(detail);
    assert!(
        matches!(&reader_error, VerifyError::Invalid { detail: found, .. } if *found == detail),
        "reader: {reader_error:?}"
    );

    let sink = TestSink::default();
    let state = Arc::clone(&sink.state);
    let gate = open_gate();
    let error = write_messages(sink, header(), messages, &gate).expect_err(detail);
    assert!(
        matches!(&error, CaptureError::Rejected(VerifyError::Invalid { detail: found, .. })
            if *found == detail),
        "writer: {error:?}"
    );
    assert!(gate.state().is_latched());
    let state = state.lock().expect("state");
    assert!(!state.published && !state.synced);
    // Only whole frames that passed were written; the refused one was not.
    let (_, frames) = common::split(&state.bytes);
    frames.len() - 1
}

#[test]
fn invalid_generation_transitions_are_never_persisted_or_accepted() {
    use GenerationEndReason::{Shutdown, TransportClosed};
    let cases = [
        // A new generation starts before the previous one ended.
        (
            vec![
                record(1, started(1, 0)),
                record(2, started(2, 0)),
                record(3, ended(2, 0, Shutdown)),
                CaptureMessage::Complete { last_record_seq: 3 },
            ],
            "the previous generation has not ended",
            1,
        ),
        // A generation that does not follow the previous one.
        (
            vec![
                record(1, started(2, 0)),
                record(2, ended(2, 0, Shutdown)),
                CaptureMessage::Complete { last_record_seq: 2 },
            ],
            "generation is not the next one",
            0,
        ),
        (
            vec![
                record(1, started(1, 0)),
                record(2, ended(1, 0, TransportClosed)),
                record(3, started(3, 0)),
                record(4, ended(3, 0, Shutdown)),
                CaptureMessage::Complete { last_record_seq: 4 },
            ],
            "generation is not the next one",
            2,
        ),
        // An end without its generation, or of another generation.
        (
            vec![
                record(1, ended(1, 0, Shutdown)),
                CaptureMessage::Complete { last_record_seq: 1 },
            ],
            "end record has no matching generation",
            0,
        ),
        (
            vec![
                record(1, started(1, 0)),
                record(2, ended(2, 0, Shutdown)),
                CaptureMessage::Complete { last_record_seq: 2 },
            ],
            "end record has no matching generation",
            1,
        ),
        // A snapshot outside any generation, of another generation, or out
        // of sequence.
        (
            vec![
                record(1, FeedEvent::Snapshot(update(1, 1, 0))),
                CaptureMessage::Complete { last_record_seq: 1 },
            ],
            "snapshot is outside its generation",
            0,
        ),
        (
            vec![
                record(1, started(1, 0)),
                record(2, FeedEvent::Snapshot(update(2, 1, 0))),
                CaptureMessage::Complete { last_record_seq: 2 },
            ],
            "snapshot is outside its generation",
            1,
        ),
        (
            vec![
                record(1, started(1, 0)),
                record(2, FeedEvent::Snapshot(update(1, 2, 0))),
                CaptureMessage::Complete { last_record_seq: 2 },
            ],
            "snapshot sequence is not contiguous",
            1,
        ),
        // Local time going backwards.
        (
            vec![
                record(1, started(1, 50)),
                record(2, FeedEvent::Snapshot(update(1, 1, 40))),
                CaptureMessage::Complete { last_record_seq: 2 },
            ],
            "local observation time goes backwards",
            1,
        ),
    ];
    for (messages, detail, written) in cases {
        assert_eq!(
            refused_by_writer_and_reader(messages, detail),
            written,
            "{detail}"
        );
    }
}

#[test]
fn premature_completion_with_an_open_generation_is_never_published() {
    // The source declares completion while generation 1 is still open.
    let written = refused_by_writer_and_reader(
        vec![
            record(1, started(1, 0)),
            record(2, FeedEvent::Snapshot(update(1, 1, 10))),
            CaptureMessage::Complete { last_record_seq: 2 },
        ],
        "a generation has no end record",
    );
    assert_eq!(written, 2, "the records before the footer were written");
    // The same with a real file: only the partial file remains.
    let directory = TempDir::new("premature");
    let path = directory.join("a.mmcap");
    let file = CaptureFile::create(&path, "run").expect("create");
    let result = write_messages(
        file,
        header(),
        vec![
            record(1, started(1, 0)),
            CaptureMessage::Complete { last_record_seq: 1 },
        ],
        &open_gate(),
    );
    assert!(matches!(result, Err(CaptureError::Rejected(_))));
    assert_eq!(directory.files(), ["a.mmcap.run.partial"]);
}

#[test]
fn inconsistent_sequence_numbers_and_counts_fail_the_writer() {
    for (messages, expected, found) in [
        // A completion count below or above the records written.
        (
            vec![
                record(1, started(1, 0)),
                record(2, ended(1, 0, GenerationEndReason::Shutdown)),
                CaptureMessage::Complete { last_record_seq: 1 },
            ],
            2,
            1,
        ),
        (
            vec![
                record(1, started(1, 0)),
                record(2, ended(1, 0, GenerationEndReason::Shutdown)),
                CaptureMessage::Complete { last_record_seq: 3 },
            ],
            2,
            3,
        ),
        // A record that skips back.
        (
            vec![
                record(1, started(1, 0)),
                record(2, ended(1, 0, GenerationEndReason::Shutdown)),
                record(2, started(2, 0)),
                CaptureMessage::Complete { last_record_seq: 3 },
            ],
            3,
            2,
        ),
    ] {
        let sink = TestSink::default();
        let state = Arc::clone(&sink.state);
        let gate = open_gate();
        let error = write_messages(sink, header(), messages, &gate).expect_err("sequence");
        assert!(
            matches!(error, CaptureError::Sequence { expected: e, found: f } if e == expected && f == found),
            "{error:?}"
        );
        assert!(gate.state().is_latched());
        assert!(!state.lock().expect("state").published);
    }
}

#[test]
fn disordered_books_cannot_reach_the_writer_and_are_refused_by_the_reader() {
    use mm_domain::{InstrumentId, UnixMillis, ValidatedBookSnapshot};
    for (bids, asks, detail) in [
        (
            vec![level(100, 1), level(100, 1)],
            vec![],
            "side is not strictly ordered",
        ),
        (
            vec![level(99, 1), level(100, 1)],
            vec![],
            "side is not strictly ordered",
        ),
        (
            vec![],
            vec![level(101, 1), level(100, 1)],
            "side is not strictly ordered",
        ),
        (
            vec![level(100, 1)],
            vec![level(100, 1)],
            "book is crossed or locked",
        ),
        (
            vec![level(101, 1)],
            vec![level(100, 1)],
            "book is crossed or locked",
        ),
    ] {
        // The writer takes `FeedRecord`s, whose snapshots are validated by
        // type: no producer can hand it this book.
        assert!(
            ValidatedBookSnapshot::new(
                InstrumentId::new(1).expect("nonzero"),
                UnixMillis::new(1),
                bids.clone(),
                asks.clone()
            )
            .is_err(),
            "{detail}"
        );
        // A file holding it, written without the writer, never qualifies.
        let bytes = common::capture_with_raw_book(&bids, &asks);
        let error = verify_stream(bytes.as_slice()).expect_err(detail);
        assert!(
            matches!(&error, VerifyError::Invalid { frame: 3, detail: found } if *found == detail),
            "{error:?}"
        );
    }
}

#[test]
fn zero_quantities_cannot_reach_the_writer_and_are_refused_by_the_reader() {
    use mm_domain::{BookInvariantError, InstrumentId, UnixMillis, ValidatedBookSnapshot};
    assert_eq!(
        ValidatedBookSnapshot::new(
            InstrumentId::new(1).expect("nonzero"),
            UnixMillis::new(1),
            vec![],
            vec![level(101_000_000, 0)],
        ),
        Err(BookInvariantError::ZeroQuantity {
            side: BookSide::Asks,
            index: 0
        })
    );
    let bytes = common::capture_with_raw_book(&[], &[level(101_000_000, 0)]);
    let error = verify_stream(bytes.as_slice()).expect_err("zero quantity");
    assert!(
        matches!(
            error,
            VerifyError::Decode {
                frame: 3,
                error: mm_app::capture::DecodeError::Level {
                    side: BookSide::Asks,
                    index: 0,
                    field: "quantity"
                },
                ..
            }
        ),
        "{error:?}"
    );
}

#[test]
fn a_header_of_the_shared_depth_is_accepted_and_deeper_records_are_refused() {
    let mut full = header();
    full.config.max_depth = 64;
    let sink = TestSink::default();
    let state = Arc::clone(&sink.state);
    let (bids, asks) = (
        (0..64).map(|i| level(100_000_000 - i, 1)).collect(),
        (0..64).map(|i| level(101_000_000 + i, 1)).collect(),
    );
    let messages = vec![
        record(1, started(1, 10)),
        record(
            2,
            FeedEvent::Snapshot(common::update_with(1, 1, 20, bids, asks)),
        ),
        record(3, ended(1, 30, GenerationEndReason::Shutdown)),
        CaptureMessage::Complete { last_record_seq: 3 },
    ];
    write_messages(sink, full, messages, &open_gate()).expect("64 levels per side");
    let bytes = state.lock().expect("state").bytes.clone();
    let summary = verify_stream(bytes.as_slice()).expect("qualified");
    assert_eq!(summary.depth_range, Some((64, 64)));

    // A record of 65 levels, written without the writer, is refused by
    // depth before any level is read.
    let deep: Vec<_> = (0..65).map(|i| level(100_000_000 - i, 1)).collect();
    let error =
        verify_stream(common::capture_with_raw_book(&deep, &[]).as_slice()).expect_err("65 levels");
    assert!(
        matches!(
            error,
            VerifyError::Decode {
                frame: 3,
                error: mm_app::capture::DecodeError::Depth {
                    side: BookSide::Bids,
                    count: 65,
                    max_depth: 64
                },
                ..
            }
        ),
        "{error:?}"
    );
}

#[test]
fn a_failed_directory_sync_is_reported_as_published_but_not_durable() {
    let sink = TestSink::failing(Fault::DirectorySync);
    let state = Arc::clone(&sink.state);
    let gate = open_gate();
    let report = write_messages(sink, header(), complete_stream(), &gate).expect("published");
    assert!(state.lock().expect("state").published);
    assert!(!report.publication.is_durable());
    assert!(matches!(
        report.publication.directory,
        DirectorySync::Failed(_)
    ));
    // The capture itself is complete and qualifies.
    assert!(!gate.state().is_latched());
    let bytes = state.lock().expect("state").bytes.clone();
    assert!(verify_stream(bytes.as_slice()).is_ok());
}

#[test]
fn a_real_publication_reports_the_platform_durability() {
    let directory = TempDir::new("durability");
    let path = directory.join("a.mmcap");
    let file = CaptureFile::create(&path, "run").expect("create");
    let report =
        write_messages(file, header(), complete_stream(), &open_gate()).expect("published");
    assert!(!report.publication.partial_left);
    let expected = if cfg!(unix) {
        DirectorySync::Synced
    } else {
        DirectorySync::Unsupported
    };
    assert_eq!(report.publication.directory, expected);
    assert_eq!(directory.files(), ["a.mmcap"]);
}

#[test]
fn complete_capture_frames_are_stable() {
    assert_eq!(complete_capture(), complete_capture());
}
