//! Deterministic synthetic data and the recorded Testnet captures.

use crate::legacy::{ConfigRecord, Header, InstrumentRecord, LevelRecord, Line, MetadataRecord};
use mm_domain::{BookLevel, InstrumentId, Price, Quantity, UnixMillis, ValidatedBookSnapshot};
use mm_engine::{FeedEvent, FeedRecord, GenerationEndReason, MarketDataUpdate, MonotonicNanos};
use std::num::NonZeroU64;
use std::path::PathBuf;
use std::sync::Arc;

/// Distinct snapshots a codec benchmark cycles through, so that no single input
/// can be learned by the branch predictor.
pub const POOL: usize = 4_096;

pub const REAL_FILES: [&str; 4] = [
    "fast-60s.jsonl",
    "std-60s.jsonl",
    "std-run2.jsonl",
    "first.jsonl",
];

pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed)
    }

    /// SplitMix64.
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

pub fn header() -> Header {
    Header {
        schema_version: 1,
        run_id: "1800000000000-1".to_owned(),
        environment: "testnet".to_owned(),
        started_at_unix_ms: 1_800_000_000_000,
        instrument: InstrumentRecord {
            instrument_id: 1,
            venue: "hyperliquid".to_owned(),
            symbol: "BTC".to_owned(),
            asset_index: 3,
            size_decimals: 5,
            price_scale: 1_000_000,
            quantity_scale: 1_000_000,
        },
        metadata: MetadataRecord {
            source: "synthetic".to_owned(),
            fetched_at_unix_ms: 1_800_000_000_000,
            universe_len: 213,
            response_bytes: 16_829,
            response_fingerprint: 3_276_651_707_034_000_581,
        },
        config: ConfigRecord {
            book_profile: "standard".to_owned(),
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

/// One side walking away from `top`. Prices are whole dollars in millionths and
/// sizes respect `szDecimals = 5`, with magnitudes spread over several decades
/// like the recorded Testnet books.
fn side(rng: &mut Rng, top: u64, depth: usize, up: bool) -> Vec<BookLevel> {
    let mut price = top;
    (0..depth)
        .map(|_| {
            let level = BookLevel {
                price: Price::from_atoms(price).expect("positive"),
                quantity: {
                    let magnitude = 10_u64.pow(1 + rng.below(7) as u32);
                    Quantity::from_atoms(10 * (1 + rng.below(magnitude)))
                },
                order_count: 1 + rng.below(30) as u32,
            };
            let step = (1 + rng.below(5)) * 1_000_000;
            price = if up { price + step } else { price - step };
            level
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn snapshot(
    rng: &mut Rng,
    record_seq: u64,
    generation: u64,
    sequence: u64,
    observed: u64,
    source_time: u64,
    mid: u64,
    depth: usize,
) -> FeedRecord {
    FeedRecord {
        record_seq: nonzero(record_seq),
        event: FeedEvent::Snapshot(Arc::new(MarketDataUpdate {
            generation: nonzero(generation),
            sequence: nonzero(sequence),
            received_at: MonotonicNanos::new(observed),
            snapshot: ValidatedBookSnapshot::new(
                InstrumentId::new(1).expect("nonzero"),
                UnixMillis::new(source_time),
                side(rng, mid - 1_000_000, depth, false),
                side(rng, mid + 1_000_000, depth, true),
            )
            .expect("valid book"),
        })),
    }
}

/// Distinct snapshots of one depth, for codec benchmarks.
pub fn pool(depth: usize) -> Vec<FeedRecord> {
    let mut rng = Rng::new(0x5eed_0000 + depth as u64);
    (0..POOL as u64)
        .map(|i| {
            let mid = 60_000_000_000 + rng.below(40_000) * 1_000_000;
            snapshot(
                &mut rng,
                i + 2,
                1,
                i + 1,
                1_000_000_000 + i * 500_123_457,
                1_800_000_000_000 + i * 500,
                mid,
                depth,
            )
        })
        .collect()
}

/// A complete high-frequency stream: a random-walking book at one update per
/// 100 µs, with a new connection generation every `per_generation` snapshots.
pub fn stream(snapshots: u64, depth: usize, per_generation: u64) -> Vec<FeedRecord> {
    let mut rng = Rng::new(0x57_2ea4);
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
        push(
            &mut records,
            FeedEvent::GenerationStarted {
                generation: nonzero(generation),
                observed_at: MonotonicNanos::new(mono),
            },
        );
        let count = per_generation.min(snapshots - produced);
        for sequence in 1..=count {
            mono += 100_000 + rng.below(1_000);
            mid = (mid + rng.below(11) * 1_000_000).saturating_sub(5_000_000);
            let record = snapshot(
                &mut rng,
                1,
                generation,
                sequence,
                mono,
                1_800_000_000_000 + (mono / 1_000_000),
                mid,
                depth,
            );
            push(&mut records, record.event);
        }
        produced += count;
        let reason = if produced < snapshots {
            GenerationEndReason::TransportClosed
        } else {
            GenerationEndReason::Shutdown
        };
        mono += 1_000;
        push(
            &mut records,
            FeedEvent::GenerationEnded {
                generation: nonzero(generation),
                observed_at: MonotonicNanos::new(mono),
                reason,
            },
        );
    }
    records
}

pub fn data_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("data")
}

fn levels(side: Vec<LevelRecord>) -> Vec<BookLevel> {
    side.into_iter()
        .map(|l| BookLevel {
            price: Price::from_atoms(l.price_atoms).expect("positive"),
            quantity: Quantity::from_atoms(l.quantity_atoms),
            order_count: l.order_count,
        })
        .collect()
}

/// Parses a recorded capture with the product types.
pub fn recorded(name: &str) -> (Header, Vec<FeedRecord>) {
    let text = std::fs::read_to_string(data_dir().join(name)).expect("recorded capture");
    let mut header = None;
    let mut records = Vec::new();
    for line in text.lines() {
        let line: Line<Vec<LevelRecord>> = serde_json::from_str(line).expect("capture line");
        let (record_seq, event) = match line {
            Line::Header(h) => {
                header = Some(*h);
                continue;
            }
            Line::Footer { .. } => continue,
            Line::GenerationStarted {
                record_seq,
                generation,
                observed_mono_ns,
            } => (
                record_seq,
                FeedEvent::GenerationStarted {
                    generation: nonzero(generation),
                    observed_at: MonotonicNanos::new(observed_mono_ns),
                },
            ),
            Line::Snapshot {
                record_seq,
                generation,
                observed_mono_ns,
                instrument_id,
                source_time_unix_ms,
                sequence,
                bids,
                asks,
            } => (
                record_seq,
                FeedEvent::Snapshot(Arc::new(MarketDataUpdate {
                    generation: nonzero(generation),
                    sequence: nonzero(sequence),
                    received_at: MonotonicNanos::new(observed_mono_ns),
                    snapshot: ValidatedBookSnapshot::new(
                        InstrumentId::new(instrument_id).expect("instrument"),
                        UnixMillis::new(source_time_unix_ms),
                        levels(bids),
                        levels(asks),
                    )
                    .expect("valid book"),
                })),
            ),
            Line::GenerationEnded {
                record_seq,
                generation,
                observed_mono_ns,
                reason,
            } => (
                record_seq,
                FeedEvent::GenerationEnded {
                    generation: nonzero(generation),
                    observed_at: MonotonicNanos::new(observed_mono_ns),
                    reason: GenerationEndReason::parse(&reason).expect("reason"),
                },
            ),
        };
        records.push(FeedRecord {
            record_seq: nonzero(record_seq),
            event,
        });
    }
    (header.expect("header"), records)
}

/// Every recorded Testnet snapshot, in file order.
pub fn recorded_snapshots() -> Vec<FeedRecord> {
    REAL_FILES
        .iter()
        .flat_map(|name| recorded(name).1)
        .filter(|r| matches!(r.event, FeedEvent::Snapshot(_)))
        .collect()
}

/// The codec benchmark datasets.
pub fn codec_datasets() -> Vec<(&'static str, Vec<FeedRecord>)> {
    vec![
        ("synthetic-5", pool(5)),
        ("synthetic-20", pool(20)),
        ("synthetic-64", pool(64)),
        ("testnet-recorded", recorded_snapshots()),
    ]
}
