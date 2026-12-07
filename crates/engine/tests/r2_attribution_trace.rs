//! Lot 08-C-R2 (F2) seeded attribution trace (ADR 0020).
//!
//! Each seed simulates a venue with ground truth: own fills, foreign fills
//! (reported or hidden), settlements whose `szi` is the true account
//! position (or, sometimes, a corrupted one), delayed deliveries of every
//! kind and lost own fills (a fence: the timeline resets). The engine side
//! drives the production [`Timeline`] in delivery order.
//!
//! Oracle (checked here and by the independent model
//! `docs/benchmarks/08-c-r2-funding-account-security/attribution_model.py`):
//! an attributed settlement's `szi` equals the sum, in true venue order, of
//! the engine-known own fills (every own fill that is not lost, whenever it
//! is delivered, including after the attribution) from the fill that
//! anchored the trace (the account and the engine flat before it) up to the
//! settlement. A late own fill, a reordering or an eviction that the
//! timeline missed would break it. The model also recomputes every result
//! exactly. Attributions that rest on hidden venue activity or a corrupted
//! `szi` (undetectable by construction) are counted separately.

use mm_domain::{
    ClientOrderId, CurrencyId, ExecutionId, Fee, Funding, FundingId, Price, Quantity, Side,
    SignedQuantity,
};
use mm_engine::attribution::{
    FundingSettlement, Recorded, TIMELINE_CAPACITY, TimedFill, Timeline, Unattributed,
};
use mm_engine::{Fill, FundingEvent, OrderRef};
use std::collections::BTreeMap;

struct Seeded(u64);

impl Seeded {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn below(&mut self, bound: u64) -> u64 {
        self.next() % bound
    }

    fn chance(&mut self, percent: u64) -> bool {
        self.below(100) < percent
    }
}

const SEEDS: u64 = 6_000;
/// Every `LONG`-th seed is a long in-order trace that evicts entries.
const LONG: u64 = 500;

#[derive(Clone, Copy)]
enum Kind {
    Own { size: i128, start: i128 },
    Foreign { size: i128 },
    Settle { szi: i128, corrupt: bool },
}

#[derive(Clone, Copy)]
struct Event {
    time: u64,
    kind: Kind,
}

fn venue(seed: u64, rng: &mut Seeded) -> Vec<Event> {
    let long = seed.is_multiple_of(LONG);
    let count = if long {
        TIMELINE_CAPACITY as u64 + 400
    } else {
        1 + rng.below(40)
    };
    let mut time = 100;
    let mut account: i128 = 0;
    let mut events = Vec::new();
    for _ in 0..count {
        time += [0, 0, 1, 1, 1, 2, 5][rng.below(7) as usize];
        // Long traces are clean (own fills and settlements only) so that the
        // ring fills and evicts without a break.
        let roll = rng.below(100);
        let (own_cut, foreign_cut) = if long { (90, 90) } else { (55, 70) };
        let kind = if roll < own_cut {
            let size = if account != 0 && rng.chance(20) {
                -account
            } else {
                let size = 1 + rng.below(4) as i128;
                if rng.chance(50) { size } else { -size }
            };
            let start = account;
            account += size;
            Kind::Own { size, start }
        } else if roll < foreign_cut {
            let size = 1 + rng.below(3) as i128;
            let size = if rng.chance(50) { size } else { -size };
            account += size;
            Kind::Foreign { size }
        } else {
            let corrupt = rng.chance(10);
            Kind::Settle {
                szi: account + i128::from(corrupt),
                corrupt,
            }
        };
        events.push(Event { time, kind });
    }
    events
}

/// Delivery order: most events in venue order, some delayed. In long
/// traces only settlements are delayed, half of them to the very end.
fn delivery(events: &[Event], long: bool, rng: &mut Seeded) -> Vec<usize> {
    let end = 10 * events.len() as u64 + 5;
    let mut keyed: Vec<(u64, usize)> = (0..events.len())
        .map(|index| {
            let settle = matches!(events[index].kind, Kind::Settle { .. });
            let delay = if long {
                if settle && rng.chance(50) { end } else { 0 }
            } else if rng.chance(15) {
                10 * (1 + rng.below(5)) + 5
            } else {
                0
            };
            (index as u64 * 10 + delay, index)
        })
        .collect();
    keyed.sort_unstable();
    keyed.into_iter().map(|(_, index)| index).collect()
}

fn timed(time: u64, start: i128) -> TimedFill {
    TimedFill {
        fill: Fill {
            execution_id: ExecutionId::new(u128::from(time)),
            order: OrderRef::client(ClientOrderId::from_u128(1)),
            side: Side::Buy,
            price: Price::from_atoms(1).unwrap(),
            quantity: Quantity::from_atoms(1),
            fee: Fee::from_atoms(0),
            fee_currency: CurrencyId::new(1).unwrap(),
        },
        venue_time_ms: time,
        venue_start_position: SignedQuantity::from_atoms(start),
    }
}

fn settlement(time: u64, szi: i128) -> FundingSettlement {
    FundingSettlement {
        funding: FundingEvent {
            id: FundingId::new(time),
            amount: Funding::from_atoms(-1),
            currency: CurrencyId::new(1).unwrap(),
        },
        venue_position: SignedQuantity::from_atoms(szi),
    }
}

fn recorded(value: Recorded) -> &'static str {
    match value {
        Recorded::Traced => "traced",
        Recorded::Broke => "broke",
        Recorded::Contradicts => "contradicts",
    }
}

fn reason(value: Unattributed) -> &'static str {
    match value {
        Unattributed::NoAnchor => "no_anchor",
        Unattributed::Broken => "broken",
        Unattributed::Evicted => "evicted",
        Unattributed::EqualTimestamp => "equal_timestamp",
        Unattributed::PositionMismatch => "position_mismatch",
        Unattributed::ZeroPosition => "zero_position",
        Unattributed::InFlux => "in_flux",
    }
}

#[test]
fn seeded_attribution_trace() {
    let mut counts: BTreeMap<&'static str, u64> = BTreeMap::new();
    let mut corrupt_attributed = 0u64;
    let mut unseen_attributed = 0u64;
    for seed in 1..=SEEDS {
        let mut rng = Seeded(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let events = venue(seed, &mut rng);
        let long = seed.is_multiple_of(LONG);
        let order = delivery(&events, long, &mut rng);
        // Fates are fixed before delivery: lost own fills (a fence) and
        // hidden foreign fills never reach the timeline.
        let lost: Vec<bool> = events
            .iter()
            .map(|event| match event.kind {
                Kind::Own { .. } => !long && rng.chance(4),
                Kind::Foreign { .. } => rng.chance(25),
                Kind::Settle { .. } => false,
            })
            .collect();
        let mut timeline = Timeline::new();
        let mut engine: i128 = 0;
        let mut processed = vec![false; events.len()];
        // Venue index of the fill that set the current anchor.
        let mut anchor_index: Option<usize> = None;
        let mut steps = Vec::with_capacity(order.len());
        let mut results = Vec::with_capacity(order.len());
        for &index in &order {
            let event = events[index];
            match event.kind {
                Kind::Own { size, start } => {
                    if lost[index] {
                        timeline.reset();
                        anchor_index = None;
                        steps.push(format!("{index}:L"));
                        results.push("reset".to_owned());
                    } else {
                        let before = engine;
                        engine += size;
                        let prior = timeline.view();
                        let outcome = timeline.fill(
                            &timed(event.time, start),
                            SignedQuantity::from_atoms(before),
                            SignedQuantity::from_atoms(engine),
                        );
                        let view = timeline.view();
                        // A new segment starts at this fill.
                        let intact = Some(u64::MAX);
                        if view.anchor_ms == Some(event.time)
                            && view.valid_through_ms == intact
                            && (prior.anchor_ms != Some(event.time)
                                || prior.valid_through_ms != intact)
                        {
                            assert!(before == 0 && start == 0, "seed {seed}: anchor not flat");
                            anchor_index = Some(index);
                        }
                        steps.push(format!("{index}:D"));
                        results.push(recorded(outcome).to_owned());
                    }
                }
                Kind::Foreign { .. } => {
                    if lost[index] {
                        steps.push(format!("{index}:H"));
                        results.push("hidden".to_owned());
                    } else {
                        let outcome = timeline.foreign(event.time);
                        steps.push(format!("{index}:X"));
                        results.push(recorded(outcome).to_owned());
                    }
                }
                Kind::Settle { szi, corrupt } => {
                    let pending = events[..index]
                        .iter()
                        .zip(&processed)
                        .any(|(prior, done)| matches!(prior.kind, Kind::Own { .. }) && !done);
                    let flux = pending || rng.chance(5);
                    let result = timeline.attribute(&settlement(event.time, szi), flux);
                    steps.push(format!("{index}:S:{}", u8::from(flux)));
                    match result {
                        Ok(()) => {
                            timeline.attributed(event.time);
                            let start = anchor_index.expect("an attribution has an anchor fill");
                            let own: i128 = events[start..index]
                                .iter()
                                .zip(&lost[start..index])
                                .map(|(prior, gone)| match prior.kind {
                                    Kind::Own { size, .. } if !gone => size,
                                    _ => 0,
                                })
                                .sum();
                            let unseen: i128 = events[start..index]
                                .iter()
                                .zip(&lost[start..index])
                                .map(|(prior, gone)| match prior.kind {
                                    Kind::Own { size, .. } | Kind::Foreign { size } if *gone => {
                                        size
                                    }
                                    _ => 0,
                                })
                                .sum();
                            let Kind::Own { start: flat, .. } = events[start].kind else {
                                panic!("seed {seed}: the anchor is an own fill")
                            };
                            assert_eq!(flat, 0, "seed {seed}: the account was flat at the anchor");
                            assert_eq!(
                                own, szi,
                                "seed {seed}: settlement {index} attributed beyond the own fills"
                            );
                            // Undetectable by construction: hidden or lost
                            // activity netted by other activity or by a
                            // corrupted `szi`. Counted, never silent.
                            unseen_attributed += u64::from(unseen != 0);
                            corrupt_attributed += u64::from(corrupt);
                            results.push("ok".to_owned());
                            *counts.entry("ok").or_default() += 1;
                        }
                        Err(why) => {
                            results.push(reason(why).to_owned());
                            *counts.entry(reason(why)).or_default() += 1;
                        }
                    }
                }
            }
            processed[index] = true;
        }
        let venue_text: Vec<String> = events
            .iter()
            .map(|event| match event.kind {
                Kind::Own { size, start } => format!("O:{}:{size}:{start}", event.time),
                Kind::Foreign { size } => format!("F:{}:{size}", event.time),
                Kind::Settle { szi, corrupt } => {
                    format!("S:{}:{szi}:{}", event.time, u8::from(corrupt))
                }
            })
            .collect();
        println!(
            "r2_timeline seed={seed} venue={} delivery={} | {}",
            venue_text.join(","),
            steps.join(","),
            results.join(",")
        );
    }
    for (key, count) in &counts {
        println!("r2_timeline_count {key}={count}");
    }
    println!("r2_timeline_corrupt_attributed={corrupt_attributed}");
    println!("r2_timeline_unseen_attributed={unseen_attributed}");
    for required in [
        "ok",
        "no_anchor",
        "broken",
        "evicted",
        "equal_timestamp",
        "position_mismatch",
        "zero_position",
        "in_flux",
    ] {
        assert!(counts.contains_key(required), "{required} not exercised");
    }
}
