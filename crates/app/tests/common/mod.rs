//! Capture fixtures shared by the application tests.

#![allow(dead_code, reason = "each test binary uses a subset")]

use mm_app::capture::{
    CaptureError, CaptureReport, CaptureSink, CaptureStats, CaptureWriter, ConfigRecord,
    DirectorySync, ENVIRONMENT, Header, InstrumentRecord, MetadataRecord, Publication,
    SCHEMA_VERSION,
};
use mm_domain::{BookLevel, InstrumentId, Price, Quantity, UnixMillis, ValidatedBookSnapshot};
use mm_engine::{
    CaptureMessage, FeedEvent, FeedRecord, GenerationEndReason, MarketDataUpdate, MonotonicNanos,
};
use mm_hyperliquid::FeedGate;
use std::io::{self, Write};
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};

/// A unique empty directory, removed on drop.
pub struct TempDir(PathBuf);

impl TempDir {
    pub fn new(name: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "mm-app-{name}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir(&path).expect("temporary directory");
        Self(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    pub fn join(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    pub fn files(&self) -> Vec<String> {
        let mut names: Vec<_> = std::fs::read_dir(&self.0)
            .expect("read directory")
            .map(|entry| {
                entry
                    .expect("entry")
                    .file_name()
                    .into_string()
                    .expect("name")
            })
            .collect();
        names.sort();
        names
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub fn header() -> Header {
    Header {
        schema_version: SCHEMA_VERSION,
        run_id: "test-run".into(),
        environment: ENVIRONMENT.into(),
        started_at_unix_ms: 1_800_000_000_000,
        instrument: InstrumentRecord {
            instrument_id: 1,
            venue: "hyperliquid".into(),
            symbol: "BTC".into(),
            asset_index: 3,
            size_decimals: 5,
            price_scale: Price::SCALE,
            quantity_scale: Quantity::SCALE,
        },
        metadata: MetadataRecord {
            source: "fixture".into(),
            fetched_at_unix_ms: 1_800_000_000_000,
            universe_len: 1,
            response_bytes: 1,
            response_fingerprint: u64::MAX,
        },
        config: ConfigRecord {
            book_profile: "standard".into(),
            metadata_timeout_ms: 5_000,
            connect_timeout_ms: 5_000,
            subscribe_timeout_ms: 5_000,
            freshness_ms: 10_000,
            max_source_age_ms: 10_000,
            future_tolerance_ms: 2_000,
            heartbeat_interval_ms: 20_000,
            pong_timeout_ms: 5_000,
            shutdown_timeout_ms: 5_000,
            backoff_min_ms: 1_000,
            backoff_max_ms: 30_000,
            backoff_reset_ms: 30_000,
            max_depth: 64,
            max_message_bytes: 262_144,
            market_queue: 256,
            capture_queue: 1_024,
        },
    }
}

fn nonzero(value: u64) -> NonZeroU64 {
    NonZeroU64::new(value).expect("nonzero")
}

pub fn level(price: u64, quantity: u64) -> BookLevel {
    BookLevel {
        price: Price::from_atoms(price).expect("positive"),
        quantity: Quantity::from_atoms(quantity),
        order_count: u32::MAX,
    }
}

pub fn update(generation: u64, sequence: u64, observed: u64) -> Arc<MarketDataUpdate> {
    Arc::new(MarketDataUpdate {
        generation: nonzero(generation),
        sequence: nonzero(sequence),
        received_at: MonotonicNanos::new(observed),
        snapshot: book_at(
            1_800_000_000_000 + sequence,
            vec![level(100_000_000, u64::MAX), level(99_000_000, 1)],
            vec![level(101_000_000, 500_000)],
        ),
    })
}

/// A validated book of instrument 1 at `exchange_time` (Unix milliseconds).
pub fn book_at(
    exchange_time: u64,
    bids: Vec<BookLevel>,
    asks: Vec<BookLevel>,
) -> ValidatedBookSnapshot {
    ValidatedBookSnapshot::new(
        InstrumentId::new(1).expect("nonzero"),
        UnixMillis::new(exchange_time),
        bids,
        asks,
    )
    .expect("valid book")
}

/// A snapshot update with the given sides.
pub fn update_with(
    generation: u64,
    sequence: u64,
    observed: u64,
    bids: Vec<BookLevel>,
    asks: Vec<BookLevel>,
) -> Arc<MarketDataUpdate> {
    Arc::new(MarketDataUpdate {
        generation: nonzero(generation),
        sequence: nonzero(sequence),
        received_at: MonotonicNanos::new(observed),
        snapshot: book_at(1_800_000_000_000 + sequence, bids, asks),
    })
}

pub fn record(record_seq: u64, event: FeedEvent) -> CaptureMessage {
    CaptureMessage::Record(FeedRecord {
        record_seq: nonzero(record_seq),
        event,
    })
}

pub fn started(generation: u64, observed: u64) -> FeedEvent {
    FeedEvent::GenerationStarted {
        generation: nonzero(generation),
        observed_at: MonotonicNanos::new(observed),
    }
}

pub fn ended(generation: u64, observed: u64, reason: GenerationEndReason) -> FeedEvent {
    FeedEvent::GenerationEnded {
        generation: nonzero(generation),
        observed_at: MonotonicNanos::new(observed),
        reason,
    }
}

/// Two generations, the first with two snapshots and the second with none.
pub fn complete_stream() -> Vec<CaptureMessage> {
    vec![
        record(1, started(1, 10)),
        record(2, FeedEvent::Snapshot(update(1, 1, 20))),
        record(3, FeedEvent::Snapshot(update(1, 2, 30))),
        record(4, ended(1, 40, GenerationEndReason::TransportClosed)),
        record(5, started(2, 50)),
        record(6, ended(2, 60, GenerationEndReason::Shutdown)),
        CaptureMessage::Complete { last_record_seq: 6 },
    ]
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Fault {
    #[default]
    None,
    /// Writes fail once the header is through.
    Write,
    /// The first flush after the header fails.
    Flush,
    Sync,
    /// The hard link fails: the capture stays unpublished.
    Publish,
    /// Published, but the directory sync fails.
    DirectorySync,
}

#[derive(Debug, Default)]
pub struct SinkState {
    pub bytes: Vec<u8>,
    pub synced: bool,
    pub published: bool,
}

/// In-memory capture destination with injectable faults and stalls.
#[derive(Default)]
pub struct TestSink {
    pub state: Arc<Mutex<SinkState>>,
    pub fault: Fault,
    /// When set, every write after the header waits for the sender to be
    /// dropped.
    pub stall: Option<mpsc::Receiver<()>>,
    /// Records written successfully before a write fault applies.
    pub healthy_records: u64,
    writes: u64,
    flushes: u64,
}

impl TestSink {
    pub fn failing(fault: Fault) -> Self {
        Self {
            fault,
            ..Self::default()
        }
    }

    /// Returns the sink and the handle that releases its stall.
    pub fn stalled() -> (Self, mpsc::Sender<()>) {
        let (release, stall) = mpsc::channel();
        let sink = Self {
            stall: Some(stall),
            ..Self::default()
        };
        (sink, release)
    }
}

impl Write for TestSink {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.writes += 1;
        if self.writes > 1 {
            if let Some(stall) = &self.stall {
                let _ = stall.recv();
            }
            if self.fault == Fault::Write && self.writes > 1 + self.healthy_records {
                return Err(io::Error::other("injected write failure"));
            }
        }
        self.state
            .lock()
            .expect("state")
            .bytes
            .extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.flushes += 1;
        if self.flushes > 1 && self.fault == Fault::Flush {
            return Err(io::Error::other("injected flush failure"));
        }
        Ok(())
    }
}

impl CaptureSink for TestSink {
    fn sync(&mut self) -> io::Result<()> {
        if self.fault == Fault::Sync {
            return Err(io::Error::other("injected sync failure"));
        }
        self.state.lock().expect("state").synced = true;
        Ok(())
    }

    fn publish(&mut self) -> io::Result<Publication> {
        if self.fault == Fault::Publish {
            return Err(io::Error::other("injected publish failure"));
        }
        let mut state = self.state.lock().expect("state");
        assert!(state.synced, "publication must follow sync");
        state.published = true;
        let directory = if self.fault == Fault::DirectorySync {
            DirectorySync::Failed("injected directory sync failure".into())
        } else {
            DirectorySync::Synced
        };
        Ok(Publication {
            directory,
            partial_left: false,
        })
    }
}

/// Runs a writer over a finished message list on the current thread.
pub fn write_messages<S: CaptureSink>(
    sink: S,
    header: Header,
    messages: Vec<CaptureMessage>,
    gate: &FeedGate,
) -> Result<CaptureReport, CaptureError> {
    let writer = CaptureWriter::new(sink, header, Arc::new(CaptureStats::default()))?;
    let (sender, receiver) = tokio::sync::mpsc::channel(messages.len().max(1));
    for message in messages {
        sender.try_send(message).expect("capacity");
    }
    drop(sender);
    writer.run(receiver, gate)
}

pub fn open_gate() -> FeedGate {
    let gate = FeedGate::new();
    gate.open(NonZeroU64::MIN).expect("open");
    gate
}

/// The bytes a writer produces for `messages` with `header`.
pub fn capture_with(header: Header, messages: Vec<CaptureMessage>) -> Vec<u8> {
    let sink = TestSink::default();
    let state = Arc::clone(&sink.state);
    write_messages(sink, header, messages, &open_gate()).expect("complete");
    state.lock().expect("state").bytes.clone()
}

/// The capture of [`complete_stream`].
pub fn complete_capture() -> Vec<u8> {
    capture_with(header(), complete_stream())
}

/// A shallow copy: snapshots share their update.
pub fn copy_record(record: &FeedRecord) -> FeedRecord {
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
    FeedRecord {
        record_seq: record.record_seq,
        event,
    }
}

/// Records followed by the completion message.
pub fn completed(records: &[FeedRecord]) -> Vec<CaptureMessage> {
    let mut messages: Vec<_> = records
        .iter()
        .map(|record| CaptureMessage::Record(copy_record(record)))
        .collect();
    messages.push(CaptureMessage::Complete {
        last_record_seq: records.len() as u64,
    });
    messages
}

/// Deterministic generator (SplitMix64).
pub struct Rng(pub u64);

impl Rng {
    pub fn draw(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    pub fn below(&mut self, bound: u64) -> u64 {
        self.draw() % bound
    }
}

/// One side walking away from `top`, with whole-dollar price steps and sizes
/// spread over seven decades.
pub fn walk_side(rng: &mut Rng, top: u64, depth: usize, up: bool) -> Vec<BookLevel> {
    let mut price = top;
    (0..depth)
        .map(|_| {
            let magnitude = 10_u64.pow(1 + rng.below(7) as u32);
            let level = BookLevel {
                price: Price::from_atoms(price).expect("positive"),
                quantity: Quantity::from_atoms(10 * (1 + rng.below(magnitude))),
                order_count: 1 + rng.below(30) as u32,
            };
            let step = (1 + rng.below(5)) * 1_000_000;
            price = if up { price + step } else { price - step };
            level
        })
        .collect()
}

/// A complete stream: a random-walking book of `depth` levels per side at one
/// update per 100 µs, with a new generation every `per_generation` snapshots.
/// The same generator as the capture encoding study.
pub fn stream(snapshots: u64, depth: usize, per_generation: u64) -> Vec<FeedRecord> {
    let mut rng = Rng(0x57_2ea4);
    let mut records = Vec::new();
    let mut seq = 0;
    let mut mid = 80_000_000_000_u64;
    let (mut produced, mut generation, mut mono) = (0, 0, 1_000_000_000_u64);
    while produced < snapshots {
        generation += 1;
        let mut push = |records: &mut Vec<FeedRecord>, event| {
            seq += 1;
            records.push(FeedRecord {
                record_seq: nonzero(seq),
                event,
            });
        };
        push(&mut records, started(generation, mono));
        let count = per_generation.min(snapshots - produced);
        for sequence in 1..=count {
            mono += 100_000 + rng.below(1_000);
            mid = (mid + rng.below(11) * 1_000_000).saturating_sub(5_000_000);
            let update = MarketDataUpdate {
                generation: nonzero(generation),
                sequence: nonzero(sequence),
                received_at: MonotonicNanos::new(mono),
                snapshot: book_at(
                    1_800_000_000_000 + (mono / 1_000_000),
                    walk_side(&mut rng, mid - 1_000_000, depth, false),
                    walk_side(&mut rng, mid + 1_000_000, depth, true),
                ),
            };
            push(&mut records, FeedEvent::Snapshot(Arc::new(update)));
        }
        produced += count;
        let reason = if produced < snapshots {
            GenerationEndReason::TransportClosed
        } else {
            GenerationEndReason::Shutdown
        };
        mono += 1_000;
        push(&mut records, ended(generation, mono, reason));
    }
    records
}

/// Bit-at-a-time CRC-32C written from the catalogue parameters, independent
/// of the production table.
pub fn reference_crc32c(parts: &[&[u8]]) -> u32 {
    let mut register = !0_u32;
    for byte in parts.iter().flat_map(|part| part.iter()) {
        register ^= u32::from(*byte);
        for _ in 0..8 {
            let carry = register & 1;
            register >>= 1;
            if carry == 1 {
                register ^= 0x82F6_3B78;
            }
        }
    }
    !register
}

/// Splits a capture into its 24-byte preamble and frame payloads, checking
/// each frame with the reference CRC. Panics on malformed input: test only.
pub fn split(bytes: &[u8]) -> (Vec<u8>, Vec<Vec<u8>>) {
    let (preamble, mut rest) = bytes.split_at(24);
    let mut payloads = Vec::new();
    while !rest.is_empty() {
        let length = u32::from_le_bytes(rest[0..4].try_into().expect("length")) as usize;
        let crc = u32::from_le_bytes(rest[4..8].try_into().expect("crc"));
        let payload = &rest[8..8 + length];
        assert_eq!(reference_crc32c(&[&rest[0..4], payload]), crc, "frame crc");
        payloads.push(payload.to_vec());
        rest = &rest[8 + length..];
    }
    (preamble.to_vec(), payloads)
}

/// One frame with a valid reference CRC.
pub fn frame(payload: &[u8]) -> Vec<u8> {
    let length = (payload.len() as u32).to_le_bytes();
    let mut bytes = length.to_vec();
    bytes.extend_from_slice(&reference_crc32c(&[&length, payload]).to_le_bytes());
    bytes.extend_from_slice(payload);
    bytes
}

/// A capture made of `preamble` and valid frames around `payloads`.
pub fn assemble(preamble: &[u8], payloads: &[Vec<u8>]) -> Vec<u8> {
    let mut bytes = preamble.to_vec();
    for payload in payloads {
        bytes.extend_from_slice(&frame(payload));
    }
    bytes
}

/// A preamble with each identifier given and a valid reference CRC.
pub fn preamble_with(
    container: u16,
    codec: u16,
    schema: u16,
    version: u16,
    checksum: u32,
) -> Vec<u8> {
    let mut bytes = b"MMCAP\0\r\n".to_vec();
    for word in [container, codec, schema, version] {
        bytes.extend_from_slice(&word.to_le_bytes());
    }
    bytes.extend_from_slice(&checksum.to_le_bytes());
    let crc = reference_crc32c(&[&bytes]);
    bytes.extend_from_slice(&crc.to_le_bytes());
    bytes
}

/// A capture built without the writer, which refuses invalid streams: the
/// preamble, the header and one frame per record, then a footer with
/// `last_record_seq`. For reader tests of streams no writer may produce.
pub fn assemble_records(header: &Header, records: &[FeedRecord], last_record_seq: u64) -> Vec<u8> {
    let mut payloads = Vec::new();
    let mut header_json = Vec::new();
    header.encode(&mut header_json).expect("header");
    payloads.push(header_json);
    for record in records {
        let mut payload = Vec::new();
        mm_app::capture::layout::encode_feed_record(
            record,
            mm_domain::MAX_BOOK_DEPTH,
            &mut payload,
        )
        .expect("encode");
        payloads.push(payload);
    }
    let mut footer = Vec::new();
    mm_app::capture::layout::encode_footer(last_record_seq, &mut footer);
    payloads.push(footer);
    assemble(&mm_app::capture::container::preamble(), &payloads)
}

/// Feed records of a message list, without the completion message.
pub fn records_of(messages: &[CaptureMessage]) -> Vec<FeedRecord> {
    messages
        .iter()
        .filter_map(|message| match message {
            CaptureMessage::Record(record) => Some(copy_record(record)),
            CaptureMessage::Complete { .. } => None,
        })
        .collect()
}

/// A snapshot payload written byte by byte from the specification, with
/// arbitrary sides: books that `ValidatedBookSnapshot` refuses, or deeper
/// than any supported header. Kind 2, stride 20, block 48.
pub fn raw_snapshot_payload(
    record_seq: u64,
    generation: u64,
    observed: u64,
    sequence: u64,
    bids: &[BookLevel],
    asks: &[BookLevel],
) -> Vec<u8> {
    let mut out = vec![2, 20, 48, 0];
    for value in [
        record_seq,
        generation,
        observed,
        1_800_000_000_000 + sequence,
        sequence,
    ] {
        out.extend_from_slice(&value.to_le_bytes());
    }
    out.extend_from_slice(&1_u32.to_le_bytes());
    out.extend_from_slice(&(bids.len() as u16).to_le_bytes());
    out.extend_from_slice(&(asks.len() as u16).to_le_bytes());
    for level in bids.iter().chain(asks) {
        out.extend_from_slice(&level.price.atoms().to_le_bytes());
        out.extend_from_slice(&level.quantity.atoms().to_le_bytes());
        out.extend_from_slice(&level.order_count.to_le_bytes());
    }
    out
}

/// A complete capture of one generation whose only snapshot (frame 3) has
/// the given raw sides. Every frame CRC is valid.
pub fn capture_with_raw_book(bids: &[BookLevel], asks: &[BookLevel]) -> Vec<u8> {
    let valid = capture_with(
        header(),
        vec![
            record(1, started(1, 10)),
            record(2, FeedEvent::Snapshot(update(1, 1, 20))),
            record(3, ended(1, 30, GenerationEndReason::Shutdown)),
            CaptureMessage::Complete { last_record_seq: 3 },
        ],
    );
    let (preamble, mut payloads) = split(&valid);
    payloads[2] = raw_snapshot_payload(2, 1, 20, 1, bids, asks);
    assemble(&preamble, &payloads)
}
