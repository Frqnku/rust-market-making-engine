//! Allocation behavior of the capture encoder, decoder, reader and writer.
//!
//! This binary holds a single test so that no other thread allocates while
//! counting. Run with `--nocapture` to print the measured figures.

mod common;

use common::{TempDir, capture_with, completed, header, stream};
use mm_app::capture::container::{self, append_frame, read_frame};
use mm_app::capture::crc32c;
use mm_app::capture::layout::{decode_record, encode_feed_record};
use mm_app::capture::{
    CaptureReader, CaptureSink, CaptureStats, CaptureWriter, DirectorySync, Publication, Record,
    VerifyError,
};
use mm_domain::BookLevel;
use mm_engine::{FeedEvent, GenerationEndReason};
use mm_hyperliquid::FeedGate;
use std::hint::black_box;
use std::io::{self, Write};
use std::sync::Arc;

#[global_allocator]
static ALLOCATOR: dhat::Alloc = dhat::Alloc;

/// Heap blocks and bytes allocated by `work`.
fn count(work: impl FnOnce()) -> (u64, u64) {
    let before = dhat::HeapStats::get();
    work();
    let after = dhat::HeapStats::get();
    (
        after.total_blocks - before.total_blocks,
        after.total_bytes - before.total_bytes,
    )
}

fn peak_bytes() -> usize {
    dhat::HeapStats::get().max_bytes
}

/// Discards bytes without allocating.
struct NullSink;

impl Write for NullSink {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        Ok(black_box(bytes).len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl CaptureSink for NullSink {
    fn sync(&mut self) -> io::Result<()> {
        Ok(())
    }
    fn publish(&mut self) -> io::Result<Publication> {
        Ok(Publication {
            directory: DirectorySync::Synced,
            partial_left: false,
        })
    }
}

#[test]
fn steady_state_capture_paths_do_not_allocate() {
    // Everything is prepared before the profiler starts.
    // Eight generations, each ended with a different reason.
    let mut records = stream(2_000, 20, 250);
    let mut ended = 0;
    for record in &mut records {
        if let FeedEvent::GenerationEnded { reason, .. } = &mut record.event {
            *reason = GenerationEndReason::ALL[ended];
            ended += 1;
        }
    }
    assert_eq!(ended, GenerationEndReason::ALL.len());
    let every_reason = capture_with(header(), completed(&records));
    let snapshots: Vec<_> = records
        .iter()
        .filter(|record| matches!(record.event, FeedEvent::Snapshot(_)))
        .collect();
    let small = capture_with(header(), completed(&stream(1_000, 20, 500)));
    let large = capture_with(header(), completed(&stream(10_000, 20, 500)));
    let directory = TempDir::new("allocations");
    let small_path = directory.join("small.mmcap");
    let large_path = directory.join("large.mmcap");
    std::fs::write(&small_path, &small).expect("write");
    std::fs::write(&large_path, &large).expect("write");
    // A valid header followed by frames that claim 1 MiB and 4 GiB.
    let header_end = 24 + 8 + u32::from_le_bytes(small[24..28].try_into().expect("len")) as usize;
    let mut claims_mib = small[..header_end].to_vec();
    claims_mib.extend_from_slice(&(1_u32 << 20).to_le_bytes());
    claims_mib.extend_from_slice(&[0; 4]);
    let mut claims_gib = small[..header_end].to_vec();
    claims_gib.extend_from_slice(&u32::MAX.to_le_bytes());
    claims_gib.extend_from_slice(&[0; 4]);
    drop(small);
    let mut frame = Vec::with_capacity(64 * 1_024);
    let mut payload = Vec::with_capacity(4 * 1_024);
    let (mut bids, mut asks): (Vec<BookLevel>, Vec<BookLevel>) =
        (Vec::with_capacity(64), Vec::with_capacity(64));
    let (sender, receiver) = tokio::sync::mpsc::channel(records.len() + 1);
    for record in completed(&records) {
        sender.try_send(record).expect("capacity");
    }
    drop(sender);
    let writer =
        CaptureWriter::new(NullSink, header(), Arc::new(CaptureStats::default())).expect("header");
    let gate = FeedGate::new();

    let _profiler = dhat::Profiler::builder().testing().build();

    // Replay memory does not depend on the capture length.
    let replay = |path: &std::path::Path| {
        let summary = CaptureReader::open(path)
            .expect("open")
            .finish()
            .expect("qualified");
        black_box(summary.records)
    };
    assert_eq!(replay(&small_path), 1_000 + 2 * 2);
    let small_peak = peak_bytes();
    assert_eq!(replay(&large_path), 10_000 + 2 * 20);
    let large_peak = peak_bytes();
    assert_eq!(
        small_peak, large_peak,
        "the peak does not grow with the file"
    );
    assert!(large_peak < 128 * 1_024, "{large_peak} bytes");
    println!("replay peak heap: {large_peak} bytes for 1,004 and 10,040 records");

    // A length above the bound is refused before any buffer grows.
    assert!(matches!(
        CaptureReader::new(claims_gib.as_slice()).and_then(CaptureReader::finish),
        Err(VerifyError::FrameLength { .. })
    ));
    assert_eq!(peak_bytes(), large_peak);
    // A length at the bound costs at most one 1 MiB buffer.
    assert!(matches!(
        CaptureReader::new(claims_mib.as_slice()).and_then(CaptureReader::finish),
        Err(VerifyError::Truncated { .. })
    ));
    let bounded_peak = peak_bytes();
    assert!(bounded_peak <= (1 << 20) + 64 * 1_024, "{bounded_peak}");
    println!("peak heap with a frame claiming 1 MiB: {bounded_peak} bytes");

    let iterations = snapshots.len() as u64;
    let encoding = count(|| {
        for record in &snapshots {
            frame.clear();
            append_frame(&mut frame, |out| encode_feed_record(record, 64, out)).expect("encode");
            black_box(&frame);
        }
    });
    assert_eq!(
        encoding,
        (0, 0),
        "framed encoding of {iterations} snapshots"
    );

    let checksum = count(|| {
        for _ in 0..iterations {
            black_box(crc32c::checksum(black_box(&frame)));
        }
    });
    assert_eq!(checksum, (0, 0), "CRC-32C");

    let framed = frame.clone();
    let decoding = count(|| {
        for _ in 0..iterations {
            let mut input = framed.as_slice();
            let length = read_frame(&mut input, &mut payload)
                .expect("frame")
                .expect("present");
            let record =
                decode_record(&payload[..length], 64, &mut bids, &mut asks).expect("decode");
            black_box(record);
        }
    });
    assert_eq!(decoding, (0, 0), "checked frame read and decode");

    // The reader allocates only when it is created (header strings and
    // buffers), never per record, whichever end reasons appear.
    let mut summary = None;
    let construction = count(|| {
        summary = Some(CaptureReader::new(every_reason.as_slice()).expect("header"));
    });
    let mut reader = summary.take().expect("reader");
    let reading = count(|| {
        while let Some(record) = reader.next_record().expect("valid") {
            black_box(record);
        }
    });
    assert_eq!(reading, (0, 0), "reader over every end reason");
    for reason in GenerationEndReason::ALL {
        assert_eq!(reader.summary().end_reasons.get(reason), 1, "{reason:?}");
    }
    println!(
        "reader construction: {} blocks, {} bytes; per record: 0",
        construction.0, construction.1
    );

    let writing = count(|| {
        let report = writer.run(receiver, &gate).expect("complete");
        assert_eq!(report.snapshots, iterations);
        assert_eq!(report.records, iterations + 16);
    });
    assert_eq!(writing, (0, 0), "writer over a non-allocating sink");

    // Owned engine events: one shared update and one exactly sized vector per
    // side, measured separately from decoding.
    let mut reader = CaptureReader::new(large.as_slice()).expect("header");
    let mut owned_snapshots = 0;
    let owned = count(|| {
        while let Some(record) = reader.next_record().expect("valid") {
            if let Record::Snapshot(_) = record {
                black_box(record.to_feed_record());
                owned_snapshots += 1;
            }
        }
    });
    let arc_counters = 2 * size_of::<usize>() as u64;
    let per_snapshot = arc_counters
        + size_of::<mm_engine::MarketDataUpdate>() as u64
        + 2 * 20 * size_of::<BookLevel>() as u64;
    assert_eq!(owned, (3 * owned_snapshots, per_snapshot * owned_snapshots));
    println!(
        "owned event at 20 levels per side: 3 blocks and {per_snapshot} bytes per snapshot; \
         framed snapshot {} bytes",
        framed.len()
    );
    assert_eq!(framed.len(), container::FRAME_HEAD_LEN + 852);
}
