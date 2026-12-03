//! Lot 05 integration: the pricing pipeline over long deterministic market
//! sequences with the Lot 03 order book and the Lot 04 trading state.
//!
//! Every decision is checked against the invariants (valid, passive,
//! uncrossed intents; no trading-state mutation; authorization respected),
//! replay is checked to be identical, and a digest of every decision — the
//! bit patterns of every floating-point diagnostic included — is pinned:
//! the same value on Windows and Linux proves bit-identical results across
//! the two platforms (ADR 0011).

mod pricing_support;

use mm_domain::{BookLevel, OrderParams, Side, SignedQuantity};
use mm_engine::pricing::quote::SideQuote;
use mm_engine::pricing::repricing::Recommendation;
use mm_engine::pricing::strategy::{SpreadDetail, SpreadDistance, StrategyConfig};
use mm_engine::pricing::volatility::VolatilityState;
use mm_engine::pricing::{PricingEngine, PricingReport};
use mm_engine::{ExecutionEvent, ExecutionMode, Input, Outcome, TradingConfig, TradingState};
use pricing_support::*;

/// FNV-1a over 64-bit words.
struct Digest(u64);

impl Digest {
    fn word(&mut self, value: u64) {
        for byte in value.to_le_bytes() {
            self.0 = (self.0 ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3);
        }
    }

    fn wide(&mut self, value: i128) {
        self.word(value as u64);
        self.word((value >> 64) as u64);
    }

    fn float(&mut self, value: f64) {
        self.word(value.to_bits());
    }
}

fn digest_report(digest: &mut Digest, report: &PricingReport) {
    let d = &report.decision;
    if let Some(f) = d.features {
        digest.word(f.microprice.floor_atoms());
        digest.wide(f.microprice.numerator() as i128);
        digest.wide(f.depth_imbalance.numerator());
    }
    match d.volatility {
        VolatilityState::Ready(e) => {
            digest.word(1);
            digest.float(e.variance_rate);
        }
        other => digest.word(other.as_str().len() as u64),
    }
    if let Some(s) = d.strategic {
        digest.wide(s.shift.floor);
        digest.wide(s.shift.ceil);
        digest.word(s.bid_half_spread);
        digest.word(s.ask_half_spread);
        if let Some(v) = s.variance_rate {
            digest.float(v);
        }
        match s.detail {
            SpreadDetail::AvellanedaStoikov {
                price_variance_rate,
                shift_atoms,
                half_spread_atoms,
                ..
            } => {
                digest.float(price_variance_rate);
                digest.float(shift_atoms);
                digest.float(half_spread_atoms.0);
                digest.float(half_spread_atoms.1);
            }
            SpreadDetail::Dynamic { volatility, .. } => digest.wide(volatility as i128),
            SpreadDetail::Fixed => digest.word(0),
        }
    }
    for side in [d.quotes.bid, d.quotes.ask] {
        match side {
            SideQuote::Quote(i) => {
                digest.word(i.price.atoms());
                digest.word(i.quantity.atoms());
            }
            SideQuote::Suppressed(reason) => digest.word(reason.as_str().len() as u64 + 1_000),
        }
    }
    for r in [report.plan.bid, report.plan.ask] {
        digest.word(r.as_str().len() as u64);
    }
}

fn strategies() -> [StrategyConfig; 4] {
    [
        fixed(SpreadDistance::Atoms(5 * USD), None),
        fixed(
            SpreadDistance::Relative(mm_domain::PartsPerMillion::new(300)),
            Some(skew()),
        ),
        StrategyConfig::DynamicSpread(dynamic_config()),
        StrategyConfig::AvellanedaStoikov(as_config()),
    ]
}

fn side_levels(rng: &mut Rng, top: u64, depth: usize, up: bool) -> Vec<BookLevel> {
    let mut price = top;
    (0..depth)
        .map(|_| {
            let level = level(price, 1 + rng.below(3_000_000));
            let step = (1 + rng.below(3)) * USD;
            price = if up { price + step } else { price - step };
            level
        })
        .collect()
}

/// One full run: a random-walk market with stale periods, reconnections
/// and fills; returns the digest and the number of quotes.
fn run(seed: u64, depth: usize, strategy: StrategyConfig) -> (u64, Vec<PricingReport>) {
    let mut rng = Rng(seed);
    let mut market = Market::new();
    let mut pricing = PricingEngine::new(pricing_config(strategy)).expect("valid");
    let mut trading = TradingState::new(TradingConfig {
        mode: ExecutionMode::Simulation,
        ..TradingConfig::new(
            instrument(),
            mm_domain::SessionId::new(3).expect("nonzero"),
            mm_domain::CurrencyId::new(1).expect("nonzero"),
        )
    })
    .expect("valid");
    let mut digest = Digest(0xcbf2_9ce4_8422_2325);
    let mut reports = Vec::new();
    let mut mid = 97_000 * USD;
    let mut time = SECOND;
    let mut execution = 0_u128;
    let mut exchange = 0_u64;
    let constraints = btc_constraints();
    for step in 0..600_u64 {
        // Market: drift and volatility regimes, occasional gaps and
        // reconnections.
        let regime = if (step / 150) % 2 == 0 { 2 } else { 20 };
        mid = mid + rng.below(2 * regime * USD) - regime * USD;
        time += 200_000_000 + rng.below(1_800_000_000);
        if step % 97 == 96 {
            time += 40 * SECOND; // stale book and volatility gap
        }
        if step % 211 == 210 {
            market.reconnect();
        }
        let spread = (1 + rng.below(4)) * USD;
        let bids = side_levels(&mut rng, mid - spread / 2, depth, false);
        let asks = side_levels(&mut rng, mid - spread / 2 + spread, depth, true);
        if step % 13 != 5 {
            market.push(&bids, &asks, mm_engine::MonotonicNanos::new(time));
        }
        let now = mm_engine::MonotonicNanos::new(time + rng.below(500_000_000));
        // Pricing takes the trading state by shared reference (read only by
        // type); a full comparison every 25 steps confirms it (a clone copies
        // the 5 MB preallocated stores).
        let before = (step % 25 == 0).then(|| trading.clone());
        let report = pricing.evaluate(&market.book, &market.gate, &trading, now);
        if let Some(before) = before {
            assert_eq!(before, trading, "pricing is read only");
        }
        digest_report(&mut digest, &report);
        // Invariants of every decision.
        let quotes = report.decision.quotes;
        let best = report
            .decision
            .features
            .map(|f| (f.best_bid.price, f.best_ask.price));
        for side in [quotes.bid, quotes.ask] {
            if let SideQuote::Quote(intent) = side {
                let (bid, ask) = best.expect("a quote needs a quotable book");
                assert!(constraints.is_valid(intent.price, intent.quantity));
                match intent.side {
                    Side::Buy => assert!(intent.price < ask),
                    Side::Sell => assert!(intent.price > bid),
                }
                assert_eq!(intent.provenance.generation.get(), market.generation);
                assert!(intent.provenance.is_valid_at(now));
            }
        }
        if let (SideQuote::Quote(b), SideQuote::Quote(a)) = (quotes.bid, quotes.ask) {
            assert!(b.price < a.price);
        }
        // Simulated execution of the recommendations (Lot 04 decides; no
        // venue): placements are acknowledged, some fill.
        for recommendation in [report.plan.bid, report.plan.ask] {
            let input = match recommendation {
                Recommendation::Place { intent } => Input::Place(OrderParams {
                    side: intent.side,
                    price: intent.price,
                    quantity: intent.quantity,
                }),
                Recommendation::Cancel { client_id, .. }
                | Recommendation::CancelReplace { client_id, .. } => Input::Cancel { client_id },
                _ => continue,
            };
            match trading.process(&input) {
                Ok(Outcome::Placed { client_id, .. }) => {
                    exchange += 1;
                    trading
                        .process(&Input::Execution(ExecutionEvent::Acknowledged {
                            client_id,
                            exchange_id: mm_domain::ExchangeOrderId::new(exchange),
                        }))
                        .expect("ack");
                }
                Ok(Outcome::CancelRequested { .. }) => {
                    if let Input::Cancel { client_id } = input {
                        let order = *trading.orders().by_client(client_id).expect("live");
                        trading
                            .process(&Input::Execution(ExecutionEvent::CancelConfirmed {
                                client_id,
                                request_id: order.pending_cancel().map(|c| c.request),
                                cumulative_filled: order.filled(),
                            }))
                            .expect("confirmed");
                    }
                }
                other => panic!("{other:?} for {recommendation:?}"),
            }
        }
        // Occasionally the market trades through one resting order.
        let resting: Option<mm_domain::Order> = trading
            .orders()
            .orders()
            .map(|(_, o)| *o)
            .find(|o| o.is_acknowledged() && !o.status().is_terminal());
        if rng.below(5) == 0
            && let Some(order) = resting
        {
            execution += 1;
            trading
                .process(&Input::Execution(ExecutionEvent::Fill(mm_engine::Fill {
                    execution_id: mm_domain::ExecutionId::new(execution),
                    order: mm_engine::OrderRef::client(order.client_id()),
                    side: order.side(),
                    price: order.price(),
                    quantity: mm_domain::Quantity::from_atoms(
                        order.quantity().atoms() - order.filled().atoms(),
                    ),
                    fee: mm_domain::Fee::ZERO,
                    fee_currency: mm_domain::CurrencyId::new(1).expect("nonzero"),
                })))
                .expect("fill");
        }
        reports.push(report);
    }
    digest.wide(trading.position().quantity().atoms());
    (digest.0, reports)
}

#[test]
fn every_decision_holds_the_invariants_and_replays_identically() {
    let mut summary = Vec::new();
    for (index, strategy) in strategies().into_iter().enumerate() {
        for depth in [5, 20, 64] {
            let (digest, reports) = run(0x5EED + index as u64, depth, strategy);
            let (again, replay) = run(0x5EED + index as u64, depth, strategy);
            assert_eq!(digest, again);
            assert_eq!(reports, replay, "deterministic replay");
            let quoted = reports
                .iter()
                .filter(|r| r.decision.quotes.bid.intent().is_some())
                .count();
            assert!(
                quoted > 100,
                "strategy {index} depth {depth}: {quoted} bids"
            );
            summary.push(digest);
        }
    }
    let combined = summary.iter().fold(0_u64, |acc, d| acc.rotate_left(7) ^ d);
    println!("pricing determinism digest: {combined:016x}");
    // Pinned on Windows (MSVC) and verified identical on Linux (glibc):
    // bit-identical decisions and floating-point diagnostics.
    assert_eq!(combined, PINNED_DIGEST, "cross-platform determinism digest");
}

const PINNED_DIGEST: u64 = 0x5ea7_b7a7_e176_4358;

#[test]
fn inventory_from_fills_drives_the_skew_and_nothing_else_does() {
    // Outstanding orders do not count as inventory; fills do.
    let mut market = Market::new();
    market.top(97_000 * USD, 1, 97_001 * USD, 1, at(1));
    let pricing = engine(fixed(SpreadDistance::Atoms(5 * USD), Some(skew())));
    let mut trading = TradingState::new(TradingConfig {
        mode: ExecutionMode::Simulation,
        ..TradingConfig::new(
            instrument(),
            mm_domain::SessionId::new(4).expect("nonzero"),
            mm_domain::CurrencyId::new(1).expect("nonzero"),
        )
    })
    .expect("valid");
    let flat = pricing.quote(&market.book, &market.gate, &trading, at(1));
    let client_id = match trading.process(&Input::Place(OrderParams {
        side: Side::Buy,
        price: price(96_000 * USD),
        quantity: qty(1_000_000),
    })) {
        Ok(Outcome::Placed { client_id, .. }) => client_id,
        other => panic!("{other:?}"),
    };
    let pending = pricing.quote(&market.book, &market.gate, &trading, at(1));
    assert_eq!(
        pending.strategic, flat.strategic,
        "reservations are not inventory"
    );
    assert_eq!(pending.inventory.exposure.reserved_buy.atoms(), 1_000_000);
    assert_eq!(
        pending.inventory.exposure.maximum_position(),
        Some(1_000_000)
    );
    trading
        .process(&Input::Execution(ExecutionEvent::Acknowledged {
            client_id,
            exchange_id: mm_domain::ExchangeOrderId::new(1),
        }))
        .expect("ack");
    trading
        .process(&Input::Execution(ExecutionEvent::Fill(mm_engine::Fill {
            execution_id: mm_domain::ExecutionId::new(1),
            order: mm_engine::OrderRef::client(client_id),
            side: Side::Buy,
            price: price(96_000 * USD),
            quantity: qty(1_000_000),
            fee: mm_domain::Fee::ZERO,
            fee_currency: mm_domain::CurrencyId::new(1).expect("nonzero"),
        })))
        .expect("fill");
    let long = pricing.quote(&market.book, &market.gate, &trading, at(1));
    assert_eq!(
        long.inventory.position,
        SignedQuantity::from_atoms(1_000_000)
    );
    let shift = long.strategic.expect("quote").shift;
    assert_eq!(
        (shift.floor, shift.ceil),
        (20 * USD as i128, 20 * USD as i128)
    );
    // Both quotes moved down by the shift.
    let (fb, fa) = flat.raw.expect("raw");
    let (lb, la) = long.raw.expect("raw");
    assert_eq!((fb - lb, fa - la), (20 * USD as i128, 20 * USD as i128));
}

#[test]
fn venue_mode_recommends_nothing_exposure_increasing() {
    let mut market = Market::new();
    market.top(97_000 * USD, 1, 97_001 * USD, 1, at(1));
    let mut pricing = engine(fixed(SpreadDistance::Atoms(5 * USD), None));
    let trading = TradingState::new(TradingConfig::new(
        instrument(),
        mm_domain::SessionId::new(4).expect("nonzero"),
        mm_domain::CurrencyId::new(1).expect("nonzero"),
    ))
    .expect("valid");
    let report = pricing.evaluate(&market.book, &market.gate, &trading, at(1));
    // Intents exist (they authorize nothing) …
    assert_eq!(report.decision.quotes.shape().as_str(), "two_sided");
    // … but no exposure-increasing recommendation is made.
    assert!(!report.plan.bid.increases_exposure());
    assert!(!report.plan.ask.increases_exposure());
    assert_eq!(pricing.counters().two_sided, 1);
}

#[test]
fn bounded_order_iteration_visits_every_retained_order() {
    // Lot 05 bounds `OrderManager::orders` by the highest slot ever occupied;
    // under churn (placements, cancellations, releases, slot reuse) it must
    // still visit exactly the retained orders.
    let mut trading = TradingState::new(TradingConfig {
        mode: ExecutionMode::Simulation,
        ..TradingConfig::new(
            instrument(),
            mm_domain::SessionId::new(8).expect("nonzero"),
            mm_domain::CurrencyId::new(1).expect("nonzero"),
        )
    })
    .expect("valid");
    let mut rng = Rng(21);
    let mut live: Vec<mm_domain::ClientOrderId> = Vec::new();
    let mut exchange = 0;
    for _ in 0..5_000 {
        if live.is_empty() || (rng.below(3) != 0 && live.len() < 300) {
            let side = if rng.below(2) == 0 {
                Side::Buy
            } else {
                Side::Sell
            };
            let Ok(Outcome::Placed { client_id, .. }) =
                trading.process(&Input::Place(OrderParams {
                    side,
                    price: price(90_000 * USD + rng.below(1_000) * USD),
                    quantity: qty(10 + rng.below(1_000)),
                }))
            else {
                panic!("placed");
            };
            exchange += 1;
            trading
                .process(&Input::Execution(ExecutionEvent::Acknowledged {
                    client_id,
                    exchange_id: mm_domain::ExchangeOrderId::new(exchange),
                }))
                .expect("ack");
            live.push(client_id);
        } else {
            let client_id = live.swap_remove(rng.below(live.len() as u64) as usize);
            trading
                .process(&Input::Cancel { client_id })
                .expect("cancel");
            let order = *trading.orders().by_client(client_id).expect("live");
            trading
                .process(&Input::Execution(ExecutionEvent::CancelConfirmed {
                    client_id,
                    request_id: order.pending_cancel().map(|c| c.request),
                    cumulative_filled: order.filled(),
                }))
                .expect("confirmed");
        }
        let visited: Vec<_> = trading
            .orders()
            .orders()
            .map(|(_, o)| o.client_id())
            .collect();
        assert_eq!(visited.len(), trading.orders().retained());
        assert_eq!(visited.len(), live.len());
        assert!(live.iter().all(|id| visited.contains(id)));
    }
}
