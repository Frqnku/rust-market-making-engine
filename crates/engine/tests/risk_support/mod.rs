#![allow(dead_code)]

use mm_domain::{
    BookLevel, ClientOrderId, CumulativeQuantity, CurrencyId, ExchangeOrderId,
    InstrumentConstraints, InstrumentId, Notional, OrderParams, Pnl, Price, PriceRules, Quantity,
    QuantityRules, ReportedStatus, SessionId, Side, UnixMillis, ValidatedBookSnapshot,
};
use mm_engine::risk::{
    AccountObservation, CollateralLimits, EmergencyPolicy, EventOutcome, JournalLimits, LossLimits,
    Operation, PrivateObservation, Proposal, RateLimit, RecoveryPolicy, RequestLimits, RiskConfig,
    RiskEngine, RiskEvent, SimulatedHandoff,
};
use mm_engine::{
    AccountHistory, ExecutionEvent, ExecutionMode, GenerationGate, HistoryProvenance, Input,
    MarketDataUpdate, MonotonicNanos, Outcome, ReconciliationEvidence, ReportedOrder,
    TradingConfig,
};
use std::num::{NonZeroU32, NonZeroU64};
use std::sync::Arc;
use std::time::Duration;

pub fn id(value: u64) -> NonZeroU64 {
    NonZeroU64::new(value).unwrap()
}
pub fn time(value: u64) -> MonotonicNanos {
    MonotonicNanos::new(value)
}
pub fn instrument() -> InstrumentId {
    InstrumentId::new(1).unwrap()
}
pub fn currency() -> CurrencyId {
    CurrencyId::new(1).unwrap()
}
pub fn price(value: u64) -> Price {
    Price::from_atoms(value).unwrap()
}
pub fn qty(value: u64) -> Quantity {
    Quantity::from_atoms(value)
}
pub fn qty_wide(value: u128) -> CumulativeQuantity {
    CumulativeQuantity::from_atoms(value)
}
pub fn money(value: i128) -> Notional {
    Notional::from_atoms(value).unwrap()
}
pub fn rate(burst: u32, interval: u64) -> RateLimit {
    RateLimit {
        burst: NonZeroU32::new(burst).unwrap(),
        interval_nanos: id(interval),
    }
}

pub fn settings() -> (TradingConfig, RiskConfig, JournalLimits) {
    let mut trading = TradingConfig::new(instrument(), SessionId::new(7).unwrap(), currency());
    trading.mode = ExecutionMode::Simulation;
    trading.orders.order_capacity = 16;
    trading.orders.tombstone_capacity = 32;
    trading.orders.execution_capacity = 64;
    trading.request_capacity = 4;
    trading.funding_capacity = 16;
    trading.unresolved_capacity = 16;
    let budget = rate(64, 10);
    let risk = RiskConfig {
        constraints: InstrumentConstraints {
            instrument: instrument(),
            price: PriceRules::new(6, None, false).unwrap(),
            quantity: QuantityRules::new(1, qty(1)).unwrap(),
            min_notional: Some(money(100)),
        },
        max_long: qty_wide(100),
        max_short: qty_wide(100),
        max_order_quantity: qty(50),
        max_order_notional: money(50_100),
        max_position_notional: money(110_000),
        max_outstanding_buy: qty_wide(100),
        max_outstanding_sell: qty_wide(100),
        max_outstanding_notional: money(160_000),
        max_retained: 8,
        max_per_side: 6,
        max_deviation_ppm: NonZeroU32::new(25_000).unwrap(),
        max_market_age: Duration::from_nanos(1_000),
        max_private_age: Duration::from_nanos(1_000),
        max_valuation_age: Duration::from_nanos(1_000),
        max_spread: id(50),
        min_spread: Some(id(2)),
        loss: LossLimits {
            realized: money(10_000),
            marked: money(10_000),
            drawdown: money(10_000),
        },
        collateral: Some(CollateralLimits {
            leverage: NonZeroU32::new(2).unwrap(),
            minimum_available: money(10),
        }),
        requests: RequestLimits {
            exposure: budget,
            placement: budget,
            amendment: budget,
            cancellation: budget,
            emergency: budget,
        },
        max_execution_failures: NonZeroU32::new(3).unwrap(),
        permit_lifetime: Duration::from_nanos(10),
        emergency: EmergencyPolicy::AnyHaltOrRecovery,
        recovery: RecoveryPolicy::OperatorMayRestartLossAndFailureLimits,
    };
    (trading, risk, JournalLimits::new(256, 128, 64, 16))
}

pub fn market(generation: u64, sequence: u64, now: u64) -> Arc<MarketDataUpdate> {
    let level = |atoms| BookLevel {
        price: price(atoms),
        quantity: qty(100),
        order_count: 1,
    };
    Arc::new(MarketDataUpdate {
        generation: id(generation),
        sequence: id(sequence),
        received_at: time(now),
        snapshot: ValidatedBookSnapshot::from_slices(
            instrument(),
            UnixMillis::new(sequence),
            &[level(990)],
            &[level(1010)],
        )
        .unwrap(),
    })
}

pub fn account(session: u64, now: u64, mark: Option<Price>) -> AccountObservation {
    AccountObservation {
        session: id(session),
        observed_at: time(now),
        provenance: HistoryProvenance::SimulatedVenue,
        valid: true,
        equity: Pnl::from_atoms(1_000_000),
        available_collateral: money(500_000),
        margin_used: money(0),
        mark,
    }
}

pub fn place(side: Side, price_atoms: u64, quantity: u64) -> Proposal {
    Proposal::new(
        instrument(),
        Operation::Place {
            generation: id(1),
            params: OrderParams {
                side,
                price: price(price_atoms),
                quantity: qty(quantity),
            },
        },
    )
}

pub fn amend(client_id: ClientOrderId, price_atoms: u64, quantity: u64) -> Proposal {
    Proposal::new(
        instrument(),
        Operation::Amend {
            generation: id(1),
            client_id,
            price: price(price_atoms),
            quantity: qty(quantity),
        },
    )
}

pub fn cancel(client_id: ClientOrderId) -> Proposal {
    Proposal::new(instrument(), Operation::Cancel { client_id })
}

pub fn observed(engine: &mut RiskEngine, event: RiskEvent, now: u64) -> EventOutcome {
    engine.observe(event, time(now)).unwrap()
}

pub fn fact(
    engine: &mut RiskEngine,
    input: Input,
    now: u64,
) -> Result<Outcome, mm_engine::ProcessError> {
    let EventOutcome::Trading(outcome) = observed(
        engine,
        RiskEvent::PrivateFact {
            session: id(1),
            input,
        },
        now,
    ) else {
        panic!("private fact was not processed");
    };
    outcome
}

pub fn reconcile(
    engine: &mut RiskEngine,
    history: AccountHistory,
    now: u64,
) -> ReconciliationEvidence {
    let mut open_orders: Vec<_> = engine
        .state()
        .orders()
        .orders()
        .map(|(_, order)| ReportedOrder {
            client_id: order.client_id(),
            exchange_id: order.exchange_id().expect("only acknowledged open orders"),
            side: order.side(),
            price: order.price(),
            quantity: order.quantity(),
            cumulative_filled: order.filled(),
            remaining: None,
            status: ReportedStatus::Open,
        })
        .collect();
    open_orders.sort_unstable_by_key(|order| order.client_id);
    let evidence = ReconciliationEvidence {
        venue_sequence: engine.state().venue_sequence(),
        provenance: HistoryProvenance::SimulatedVenue,
        position: engine.state().position().quantity(),
        open_orders,
        history: Some(history),
    };
    assert!(matches!(
        fact(engine, Input::Reconcile(evidence.clone()), now),
        Ok(Outcome::Reconciled {
            history_verified: true,
            ..
        })
    ));
    evidence
}

pub fn activate(engine: &mut RiskEngine, gate: &GenerationGate) {
    gate.open(id(1)).unwrap();
    observed(engine, RiskEvent::Market(market(1, 1, 1)), 1);
    observed(
        engine,
        RiskEvent::Private(PrivateObservation {
            session: id(1),
            observed_at: time(1),
            connected: true,
        }),
        1,
    );
    observed(
        engine,
        RiskEvent::Account(account(1, 1, Some(price(1000)))),
        1,
    );
    reconcile(engine, empty_history(), 1);
    assert_eq!(
        observed(engine, RiskEvent::Activate, 1),
        EventOutcome::Observed
    );
}

pub fn empty_history() -> AccountHistory {
    AccountHistory {
        executions: Vec::new(),
        fundings: Vec::new(),
    }
}

pub fn setup() -> (RiskEngine, Arc<GenerationGate>) {
    let (trading, risk, journal) = settings();
    let gate = Arc::new(GenerationGate::new());
    let mut engine = RiskEngine::new(trading, risk, journal, Arc::clone(&gate)).unwrap();
    activate(&mut engine, &gate);
    (engine, gate)
}

pub fn handoff(engine: &mut RiskEngine, proposal: Proposal, now: u64) -> SimulatedHandoff {
    let permit = engine.authorize(proposal, time(now)).unwrap();
    engine.consume(permit, time(now)).unwrap()
}

pub fn ack(engine: &mut RiskEngine, client_id: ClientOrderId, now: u64) {
    fact(
        engine,
        Input::Execution(ExecutionEvent::Acknowledged {
            client_id,
            exchange_id: ExchangeOrderId::new(client_id.counter()),
        }),
        now,
    )
    .unwrap();
}

pub fn empty_post_replacement_proof(engine: &mut RiskEngine, now: u64) -> RiskEvent {
    use mm_domain::SignedQuantity;
    use mm_engine::{RestatementEvidence, RestatementHistory};
    observed(
        engine,
        RiskEvent::Private(PrivateObservation {
            session: id(2),
            observed_at: time(now),
            connected: true,
        }),
        now,
    );
    observed(
        engine,
        RiskEvent::Account(account(2, now, Some(price(1000)))),
        now,
    );
    let EventOutcome::Trading(Ok(Outcome::RecoveryStarted { boundary })) =
        observed(engine, RiskEvent::Trading(Input::BeginRecovery), now)
    else {
        panic!("missing boundary")
    };
    RiskEvent::PrivateFact {
        session: id(2),
        input: Input::Restate(Box::new(RestatementEvidence {
            boundary,
            session: engine.state().orders().id_sequence().session(),
            instrument: instrument(),
            currency: currency(),
            provenance: HistoryProvenance::SimulatedVenue,
            position: SignedQuantity::ZERO,
            open_orders: Vec::new(),
            history: RestatementHistory {
                opening_position: SignedQuantity::ZERO,
                declared_executions: 0,
                declared_fundings: 0,
                executions: Vec::new(),
                fundings: Vec::new(),
            },
        })),
    }
}
