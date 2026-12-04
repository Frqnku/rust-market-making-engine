//! Deterministic simulation of inventory policy, using synthetic fills.

use crate::pricing_scenario::base_config;
use crate::scenario::ScenarioReport;
use mm_domain::{
    BookLevel, ClientOrderId, CurrencyId, ExchangeOrderId, ExecutionId, Fee, OrderParams, Price,
    Quantity, SessionId, Side, SignedQuantity, UnixMillis, ValidatedBookSnapshot,
};
use mm_engine::inventory::{
    Directions, InventoryConfig, InventoryPolicy, QuantityPolicy, Regime, RegimeThresholds,
    UnwindingMode,
};
use mm_engine::pricing::features::FairValueSource;
use mm_engine::pricing::repricing::{Recommendation, ReplaceMode};
use mm_engine::pricing::strategy::{
    AsHorizon, AvellanedaStoikovConfig, SpreadCapPolicy, StrategyConfig, VolatilityFallback,
};
use mm_engine::pricing::{InventoryPricingEngine, InventoryPricingReport};
use mm_engine::{
    AuthorizationDenied, ExecutionEvent, ExecutionMode, Fill, GenerationGate, Input,
    MarketDataUpdate, MonotonicNanos, OrderBook, OrderRef, Outcome, ProcessError, TradingConfig,
    TradingState,
};
use std::fmt::Write as _;
use std::num::NonZeroU64;
use std::time::Duration;

fn qty(atoms: u64) -> Quantity {
    Quantity::from_atoms(atoms)
}

fn price(atoms: u64) -> Price {
    Price::from_atoms(atoms).expect("positive fixture price")
}

const SECOND: u64 = 1_000_000_000;
const MID: u64 = 100_000_000_000;

struct Scenario {
    engine: InventoryPricingEngine,
    trading: TradingState,
    gate: GenerationGate,
    book: OrderBook,
    currency: CurrencyId,
    step: u64,
    sequence: u64,
    time: u64,
    executions: u128,
    text: String,
}

impl Scenario {
    fn place(&mut self, side: Side, size: u64, acknowledged: bool) -> ClientOrderId {
        let params = OrderParams {
            side,
            price: price(MID),
            quantity: qty(size),
        };
        let Outcome::Placed { client_id, .. } = self
            .trading
            .process(&Input::Place(params))
            .expect("fixture placement")
        else {
            unreachable!("placement outcome");
        };
        if acknowledged {
            self.event(ExecutionEvent::Acknowledged {
                client_id,
                exchange_id: ExchangeOrderId::new(client_id.counter()),
            });
        }
        client_id
    }

    fn event(&mut self, event: ExecutionEvent) {
        self.trading
            .process(&Input::Execution(event))
            .expect("fixture venue fact");
    }

    fn fill(&mut self, client_id: ClientOrderId, side: Side, size: u64) {
        self.executions += 1;
        self.event(ExecutionEvent::Fill(Fill {
            execution_id: ExecutionId::new(self.executions),
            order: OrderRef::client(client_id),
            side,
            price: price(MID),
            quantity: qty(size),
            fee: Fee::ZERO,
            fee_currency: self.currency,
        }));
    }

    fn trade(&mut self, side: Side, size: u64) {
        let id = self.place(side, size, true);
        self.fill(id, side, size);
    }

    fn show(&mut self, label: &str, fresh: bool) -> InventoryPricingReport {
        self.step += 1;
        self.time += if fresh { SECOND } else { 12 * SECOND };
        let now = MonotonicNanos::new(self.time);
        if fresh {
            self.sequence += 1;
            let level = |atoms| BookLevel {
                price: price(atoms),
                quantity: qty(50_000),
                order_count: 1,
            };
            let update = MarketDataUpdate {
                generation: NonZeroU64::MIN,
                sequence: NonZeroU64::new(self.sequence).expect("positive sequence"),
                received_at: now,
                snapshot: ValidatedBookSnapshot::new(
                    self.trading.instrument(),
                    UnixMillis::new(self.step),
                    vec![level(MID - 20_000_000)],
                    vec![level(MID + 20_000_000)],
                )
                .expect("fixture book"),
            };
            self.book
                .apply(&update, &self.gate)
                .expect("fresh fixture book");
        }
        let report = self
            .engine
            .evaluate(&self.book, &self.gate, &self.trading, now);
        let state = report.inventory.state.expect("representable fixture");
        let _ = writeln!(
            self.text,
            "[{:02}] {label} q={} target={} reserved={}/{} worst={}/{} capacity={}/{} actual={:?}/{:?} projected={:?}/{:?} accounting={:?}",
            self.step,
            state.actual.atoms(),
            state.target.atoms(),
            state.outstanding.buy,
            state.outstanding.sell,
            state.projected.buy.atoms(),
            state.projected.sell.atoms(),
            state.remaining.buy,
            state.remaining.sell,
            state.actual_regime.buy,
            state.actual_regime.sell,
            state.projected_regime.buy,
            state.projected_regime.sell,
            report.inventory.input.accounting,
        );
        match report.inventory.policy {
            Ok(policy) => {
                let _ = writeln!(
                    self.text,
                    "     pressure={}/{} ppm shift={}..{} atoms desired={} unwind={:?}",
                    policy.pressure.buy,
                    policy.pressure.sell,
                    policy.price.floor_atoms,
                    policy.price.ceil_atoms,
                    policy.desired_position.atoms(),
                    policy.unwinding
                );
            }
            Err(error) => {
                let _ = writeln!(self.text, "     policy={error:?}");
            }
        }
        let side = |side| {
            let quote = report.pricing.decision.quotes.side(side);
            quote.intent().map_or_else(
                || quote.suppression().expect("suppressed").as_str().to_owned(),
                |i| format!("{}x{}", i.price.atoms(), i.quantity.atoms()),
            )
        };
        let _ = writeln!(
            self.text,
            "     quote={}/{} plan={}/{} {}",
            side(Side::Buy),
            side(Side::Sell),
            report.pricing.plan.bid.as_str(),
            report.pricing.plan.ask.as_str(),
            if report.valuation.gross_notional.is_ok() {
                "valued"
            } else {
                "valuation unavailable"
            }
        );
        report
    }
}

pub fn run_inventory_scenario() -> ScenarioReport {
    let pricing = base_config(
        StrategyConfig::AvellanedaStoikov(AvellanedaStoikovConfig {
            risk_aversion: 0.02,
            arrival_decay: 0.25,
            horizon: AsHorizon::Rolling(Duration::from_secs(30)),
            target: SignedQuantity::ZERO,
            max_shift: 5_000_000,
            max_half_spread: 50_000_000,
            volatility_fallback: VolatilityFallback::VarianceRate(1e-10),
            cap: SpreadCapPolicy::Suppress,
        }),
        FairValueSource::Midpoint,
    );
    let mut pricing = pricing;
    pricing.repricing.replace_mode = ReplaceMode::Amend;
    let config = InventoryConfig {
        policy: InventoryPolicy::Nonlinear,
        target: SignedQuantity::ZERO,
        minimum_position: SignedQuantity::from_atoms(-80_000),
        maximum_position: SignedQuantity::from_atoms(100_000),
        neutral: Directions {
            buy: qty(5_000),
            sell: qty(5_000),
        },
        thresholds: RegimeThresholds {
            enter: 300_000,
            exit: 200_000,
            critical_enter: 800_000,
            critical_exit: 650_000,
        },
        curvature: 750_000,
        max_price_shift_atoms: 2_000_000,
        quantity: QuantityPolicy {
            base: Directions {
                buy: qty(20_000),
                sell: qty(20_000),
            },
            minimum: qty(10),
            maximum: qty(30_000),
            max_multiplier: 1_500_000,
            cut: Directions {
                buy: 800_000,
                sell: 650_000,
            },
            boost: Directions {
                buy: 250_000,
                sell: 500_000,
            },
        },
        unwind: UnwindingMode::Critical,
        analytics: true,
    };
    let currency = CurrencyId::new(1).expect("positive currency");
    let trading_config = TradingConfig::new(
        pricing.instrument,
        SessionId::new(6).expect("nonzero"),
        currency,
    );
    let engine = InventoryPricingEngine::new(pricing, config).expect("inventory activation");
    let mut s = Scenario {
        engine,
        currency,
        step: 0,
        sequence: 0,
        time: 0,
        executions: 0,
        trading: TradingState::new(TradingConfig {
            mode: ExecutionMode::Simulation,
            ..trading_config
        })
        .expect("simulation state"),
        gate: GenerationGate::new(),
        book: OrderBook::new(pricing.instrument, Duration::from_secs(10)).expect("book"),
        text: String::from("Lot 06 offline inventory scenario. Quantities and prices in atoms.\n"),
    };
    s.gate.open(NonZeroU64::MIN).expect("open fixture");
    let mut passed = s
        .show("neutral", true)
        .inventory
        .state
        .expect("state")
        .actual
        .is_zero();
    for (quantity, label) in [
        (20_000, "long accumulation"),
        (25_000, "nonlinear long skew"),
    ] {
        s.trade(Side::Buy, quantity);
        s.show(label, true);
    }
    let pending = s.place(Side::Buy, 20_000, false);
    passed &= s
        .show("unacknowledged buy exposure", true)
        .inventory
        .state
        .expect("state")
        .outstanding
        .buy
        == 20_000;
    s.fill(pending, Side::Buy, 10_000);
    s.show("partial fill", true);
    let Outcome::CancelRequested { request_id } = s
        .trading
        .process(&Input::Cancel { client_id: pending })
        .expect("cancel")
    else {
        unreachable!("cancel outcome");
    };
    passed &= s
        .show("pending cancel retains exposure", true)
        .inventory
        .state
        .expect("state")
        .outstanding
        .buy
        == 10_000;
    s.event(ExecutionEvent::CancelConfirmed {
        client_id: pending,
        request_id: Some(request_id),
        cumulative_filled: qty(10_000),
    });
    s.show("cancel confirmed", true);
    let amend = s.place(Side::Buy, 10_000, true);
    let Outcome::AmendRequested { request_id } = s
        .trading
        .process(&Input::Amend {
            client_id: amend,
            price: price(MID - 1_000_000),
            quantity: qty(40_000),
        })
        .expect("amend")
    else {
        unreachable!("amend outcome");
    };
    s.show("pending amendment reserves larger size", true);
    s.event(ExecutionEvent::AmendTimedOut {
        client_id: amend,
        request_id,
    });
    let uncertain = s.show("uncertain amendment blocks quoting", true);
    passed &= uncertain.inventory.policy.is_err()
        && uncertain
            .inventory
            .state
            .expect("local state")
            .outstanding
            .buy
            == 40_000
        && matches!(uncertain.pricing.plan.bid, Recommendation::Cancel { .. });
    s.event(ExecutionEvent::CancelConfirmed {
        client_id: amend,
        request_id: None,
        cumulative_filled: qty(0),
    });
    s.trade(Side::Buy, 35_000);
    let critical = s.show("critical long with passive unwinding", true);
    passed &= critical.inventory.state.expect("state").actual_regime.buy == Regime::Critical
        && critical.pricing.decision.quotes.ask.intent().is_some();
    s.trade(Side::Buy, 20_000);
    passed &= s
        .show("long boundary breach", true)
        .inventory
        .state
        .expect("state")
        .actual_regime
        .buy
        == Regime::Breached;
    s.trade(Side::Sell, 30_000);
    s.show("inventory reduction", true);
    s.trade(Side::Sell, 80_000);
    s.show("return to neutral", true);
    for (quantity, label) in [
        (20_000, "short accumulation"),
        (20_000, "nonlinear short skew"),
        (25_000, "critical short"),
    ] {
        s.trade(Side::Sell, quantity);
        s.show(label, true);
    }
    s.trade(Side::Buy, 65_000);
    let flat = s.show("short unwind to neutral", true);
    passed &= flat.inventory.state.expect("state").actual.is_zero();
    s.place(Side::Sell, 20_000, true);
    let stale = s.show("stale book with live sell", false);
    passed &= stale.pricing.decision.features.is_none()
        && matches!(stale.pricing.plan.ask, Recommendation::Cancel { .. });
    passed &= s
        .trading
        .process(&Input::PositionObservation(SignedQuantity::from_atoms(1)))
        .is_err();
    passed &= s
        .show("reconciliation block", true)
        .inventory
        .policy
        .is_err();
    let mut venue = TradingState::new(trading_config).expect("venue state");
    let authorization = venue.authorization();
    let refused = venue.process(&Input::Place(OrderParams {
        side: Side::Buy,
        price: price(MID),
        quantity: qty(10),
    }));
    passed &= authorization == Err(AuthorizationDenied::VenueExecutionUnavailable)
        && refused == Err(ProcessError::VenueExecutionUnavailable);
    let _ = writeln!(
        s.text,
        "venue authorization={authorization:?} simulated registration={refused:?}"
    );
    let metrics = s
        .engine
        .inventory()
        .analytics()
        .expect("analytics enabled")
        .metrics();
    passed &= metrics.is_ok();
    let _ = writeln!(s.text, "analytics={metrics:?}");
    let _ = writeln!(
        s.text,
        "inventory config={:016x} combined={:016x}",
        flat.inventory.config_digest, flat.combined_config_digest
    );
    let fingerprint = s.text.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
    });
    let _ = writeln!(
        s.text,
        "decision fingerprint={fingerprint:016x} result={}",
        if passed { "PASS" } else { "FAIL" }
    );
    ScenarioReport {
        text: s.text,
        passed,
    }
}
