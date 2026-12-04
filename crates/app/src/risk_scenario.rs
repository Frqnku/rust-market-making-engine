//! Deterministic offline scenario using the pricing engine and simulated facts.

use crate::pricing_scenario::base_config;
use crate::scenario::ScenarioReport;
use mm_domain::{
    BookLevel, ClientOrderId, CumulativeQuantity, CurrencyId, ExchangeOrderId, Funding, FundingId,
    Notional, OrderParams, Pnl, Price, Quantity, SessionId, Side, UnixMillis,
    ValidatedBookSnapshot,
};
use mm_engine::pricing::PricingEngine;
use mm_engine::pricing::features::FairValueSource;
use mm_engine::pricing::strategy::{FixedSpreadConfig, SpreadDistance, StrategyConfig};
use mm_engine::risk::{
    AccountObservation, EmergencyPolicy, EventOutcome, JournalLimits, LossLimits, Operation,
    PrivateObservation, Proposal, RateLimit, RecoveryPolicy, Rejection, RequestLimits, RiskConfig,
    RiskEngine, RiskEvent, RiskReason, RiskState, SimulatedHandoff,
};
use mm_engine::{
    AccountHistory, ExecutionEvent, ExecutionMode, FundingEvent, GenerationGate, HistoryProvenance,
    Input, MarketDataUpdate, MonotonicNanos, Outcome, ReconciliationEvidence, ReportedOrder,
    RestatementEvidence, RestatementHistory,
};
use std::fmt::Write as _;
use std::num::{NonZeroU32, NonZeroU64};
use std::sync::Arc;
use std::time::Duration;

const USD: u64 = 1_000_000;
const MID: u64 = 100_000 * USD;
const SECOND: u64 = 1_000_000_000;

fn id(value: u64) -> NonZeroU64 {
    NonZeroU64::new(value).expect("positive fixture identity")
}
fn time(seconds: u64) -> MonotonicNanos {
    MonotonicNanos::new(seconds * SECOND)
}
fn price(atoms: u64) -> Price {
    Price::from_atoms(atoms).expect("positive fixture price")
}
fn qty(atoms: u64) -> Quantity {
    Quantity::from_atoms(atoms)
}
fn wide(atoms: u128) -> CumulativeQuantity {
    CumulativeQuantity::from_atoms(atoms)
}
fn money(atoms: i128) -> Notional {
    Notional::from_atoms(atoms).expect("nonnegative fixture money")
}

struct Run {
    risk: RiskEngine,
    gate: Arc<GenerationGate>,
    seconds: u64,
    session: u64,
    generation: u64,
    text: String,
}

impl Run {
    fn at(&self) -> MonotonicNanos {
        time(self.seconds)
    }

    fn event(&mut self, event: RiskEvent) -> EventOutcome {
        self.risk
            .observe(event, self.at())
            .expect("fixture observation")
    }

    fn fact(&mut self, input: Input) -> Outcome {
        let EventOutcome::Trading(Ok(outcome)) = self.event(RiskEvent::PrivateFact {
            session: id(self.session),
            input,
        }) else {
            panic!("fixture fact was refused");
        };
        outcome
    }

    fn book(&mut self, sequence: u64) {
        let level = |atoms| BookLevel {
            price: price(atoms),
            quantity: qty(50_000),
            order_count: 1,
        };
        let update = MarketDataUpdate {
            generation: id(self.generation),
            sequence: id(sequence),
            received_at: self.at(),
            snapshot: ValidatedBookSnapshot::from_slices(
                self.risk.state().instrument(),
                UnixMillis::new(self.seconds),
                &[level(MID - 5 * USD)],
                &[level(MID + 5 * USD)],
            )
            .expect("fixture book"),
        };
        self.event(RiskEvent::Market(Arc::new(update)));
    }

    fn private(&mut self, connected: bool) {
        self.event(RiskEvent::Private(PrivateObservation {
            session: id(self.session),
            observed_at: self.at(),
            connected,
        }));
        self.event(RiskEvent::Account(AccountObservation {
            session: id(self.session),
            observed_at: self.at(),
            provenance: HistoryProvenance::SimulatedVenue,
            valid: true,
            equity: Pnl::from_atoms(1_000_000_000_000_000),
            available_collateral: money(1_000_000_000_000_000),
            margin_used: money(0),
            mark: Some(price(MID)),
        }));
    }

    fn reconcile(&mut self, fundings: &[FundingEvent]) {
        let mut open_orders: Vec<_> = self
            .risk
            .state()
            .orders()
            .orders()
            .map(|(_, order)| ReportedOrder {
                client_id: order.client_id(),
                exchange_id: order.exchange_id().expect("fixture order acknowledged"),
                side: order.side(),
                price: order.price(),
                quantity: order.quantity(),
                cumulative_filled: order.filled(),
                remaining: None,
                status: mm_domain::ReportedStatus::Open,
            })
            .collect();
        open_orders.sort_unstable_by_key(|order| order.client_id);
        let evidence = ReconciliationEvidence {
            venue_sequence: self.risk.state().venue_sequence(),
            provenance: HistoryProvenance::SimulatedVenue,
            position: self.risk.state().position().quantity(),
            open_orders,
            history: Some(AccountHistory {
                executions: vec![],
                fundings: fundings.to_vec(),
            }),
        };
        assert!(matches!(
            self.fact(Input::Reconcile(evidence)),
            Outcome::Reconciled {
                history_verified: true,
                ..
            }
        ));
    }

    fn restate_settled_history(&mut self, fundings: &[FundingEvent]) {
        assert_eq!(self.risk.state().orders().retained(), 0);
        let EventOutcome::Trading(Ok(Outcome::RecoveryStarted { boundary })) =
            self.event(RiskEvent::Trading(Input::BeginRecovery))
        else {
            panic!("fixture recovery not started")
        };
        let trade = self.risk.state();
        let evidence = RestatementEvidence {
            boundary,
            session: trade.orders().id_sequence().session(),
            instrument: trade.instrument(),
            currency: trade.position().currency(),
            provenance: HistoryProvenance::SimulatedVenue,
            position: trade.position().quantity(),
            open_orders: Vec::new(),
            history: RestatementHistory {
                opening_position: mm_domain::SignedQuantity::ZERO,
                declared_executions: 0,
                declared_fundings: fundings.len() as u64,
                executions: Vec::new(),
                fundings: fundings.to_vec(),
            },
        };
        assert!(matches!(
            self.fact(Input::Restate(Box::new(evidence))),
            Outcome::Restated { .. }
        ));
    }

    fn proposal(&self, operation: Operation) -> Proposal {
        Proposal::new(self.risk.state().instrument(), operation)
    }

    fn order(&self, side: Side, quantity: u64) -> Proposal {
        let atoms = match side {
            Side::Buy => MID - 5 * USD,
            Side::Sell => MID + 5 * USD,
        };
        self.proposal(Operation::Place {
            generation: id(self.generation),
            params: OrderParams {
                side,
                price: price(atoms),
                quantity: qty(quantity),
            },
        })
    }

    fn handoff(&mut self, proposal: Proposal) -> SimulatedHandoff {
        let permit = self
            .risk
            .authorize(proposal, self.at())
            .expect("fixture permit");
        self.risk
            .consume(permit, self.at())
            .expect("fixture handoff")
    }

    fn acknowledge(&mut self, client_id: ClientOrderId) {
        self.fact(Input::Execution(ExecutionEvent::Acknowledged {
            client_id,
            exchange_id: ExchangeOrderId::new(client_id.counter()),
        }));
    }

    fn line(&mut self, label: &str, value: impl std::fmt::Debug) {
        writeln!(self.text, "{label} {value:?}").expect("write fixture transcript");
    }
}

pub fn run_risk_scenario() -> ScenarioReport {
    let pricing = base_config(
        StrategyConfig::FixedSpread(FixedSpreadConfig {
            half_spread: SpreadDistance::Atoms(5 * USD),
            inventory: None,
        }),
        FairValueSource::Midpoint,
    );
    let currency = CurrencyId::new(1).expect("fixture currency");
    let mut trading = mm_engine::TradingConfig::new(
        pricing.instrument,
        SessionId::new(7).expect("fixture session"),
        currency,
    );
    trading.mode = ExecutionMode::Simulation;
    trading.orders.order_capacity = 8;
    let budget = RateLimit {
        burst: NonZeroU32::new(2).unwrap(),
        interval_nanos: id(SECOND),
    };
    let config = RiskConfig {
        constraints: pricing.constraints,
        max_long: wide(1000),
        max_short: wide(2000),
        max_order_quantity: qty(2000),
        max_order_notional: money(150_000_000_000_000),
        max_position_notional: money(220_000_000_000_000),
        max_outstanding_buy: wide(1000),
        max_outstanding_sell: wide(2000),
        max_outstanding_notional: money(200_000_000_000_000),
        max_retained: 8,
        max_per_side: 4,
        max_deviation_ppm: NonZeroU32::new(500).unwrap(),
        max_market_age: Duration::from_secs(10),
        max_private_age: Duration::from_secs(30),
        max_valuation_age: Duration::from_secs(30),
        max_spread: id(40 * USD),
        min_spread: Some(id(2 * USD)),
        loss: LossLimits {
            realized: money(1000),
            marked: money(1000),
            drawdown: money(1000),
        },
        collateral: None,
        requests: RequestLimits {
            exposure: budget,
            placement: budget,
            amendment: budget,
            cancellation: budget,
            emergency: budget,
        },
        max_execution_failures: NonZeroU32::new(3).unwrap(),
        permit_lifetime: Duration::from_secs(1),
        emergency: EmergencyPolicy::AnyHaltOrRecovery,
        recovery: RecoveryPolicy::OperatorMayRestartLossAndFailureLimits,
    };
    let journal = JournalLimits::new(64, 5, 4, 8);
    let gate = Arc::new(GenerationGate::new());
    let mut s = Run {
        risk: RiskEngine::new(trading, config, journal, Arc::clone(&gate)).expect("fixture limits"),
        gate,
        seconds: 1,
        session: 1,
        generation: 1,
        text: String::from("Lot 07 offline risk scenario\n"),
    };
    let initial = s
        .risk
        .authorize(s.order(Side::Buy, 1000), s.at())
        .unwrap_err();
    assert_eq!(initial, Rejection::Initializing);
    s.line("startup", initial);
    s.gate.open(id(1)).unwrap();
    s.book(1);
    s.private(true);
    s.reconcile(&[]);
    assert_eq!(s.event(RiskEvent::Activate), EventOutcome::Observed);
    s.line("qualified", s.risk.snapshot(s.at()).state);
    let mut pricing_engine = PricingEngine::new(pricing).unwrap();
    let report = pricing_engine.evaluate(s.risk.book(), s.risk.gate(), s.risk.state(), s.at());
    let [Some(bid), Some(ask)] = s.risk.repricing_proposals(report.plan) else {
        panic!("fixture priced neither side");
    };
    s.line(
        "recommendations",
        (report.plan.bid.as_str(), report.plan.ask.as_str()),
    );
    let expiring = s.risk.authorize(bid, s.at()).unwrap();
    s.line(
        "reserved before handoff",
        s.risk.reservations().buy.quantity.atoms(),
    );
    let error = s.risk.authorize(ask, s.at()).unwrap_err();
    assert_eq!(error, Rejection::PermitPending);
    s.line("second pending intent", error);
    s.seconds = 2;
    let expired = s.risk.reap(s.at()).unwrap();
    assert_eq!(expired, Some(Rejection::Expired));
    s.line("expiry at deadline", expired);
    let obsolete = s.risk.consume(expiring, s.at()).unwrap_err();
    assert_eq!(obsolete, Rejection::WrongPermit);
    s.line("retired permit", obsolete);
    for (label, proposal, expected) in [
        (
            "oversized",
            s.order(Side::Buy, 2010),
            Rejection::OrderQuantity,
        ),
        (
            "order notional",
            s.order(Side::Sell, 1600),
            Rejection::OrderNotional,
        ),
    ] {
        let error = s.risk.evaluate(proposal, s.at()).unwrap_err();
        assert_eq!(error, expected);
        s.line(label, error);
    }
    let bid = s.handoff(bid).client_id();
    s.acknowledge(bid);
    s.line("consumed bid", bid.counter());
    let position_limit = s.risk.evaluate(s.order(Side::Buy, 10), s.at()).unwrap_err();
    assert_eq!(position_limit, Rejection::Position);
    s.line("position limit", position_limit);
    let shared = s
        .risk
        .evaluate(s.order(Side::Sell, 1010), s.at())
        .unwrap_err();
    assert_eq!(shared, Rejection::OutstandingNotional);
    s.line("shared notional", shared);
    let ask = s.handoff(ask).client_id();
    s.acknowledge(ask);
    s.line("consumed ask", ask.counter());
    let amend = s.proposal(Operation::Amend {
        generation: id(1),
        client_id: bid,
        price: price(MID - 6 * USD),
        quantity: qty(900),
    });
    let rate = s.risk.evaluate(amend, s.at()).unwrap_err();
    assert_eq!(rate, Rejection::RateLimited);
    s.line("rate budget", rate);
    let cancel = s.handoff(s.proposal(Operation::Cancel { client_id: ask }));
    s.line(
        "pending cancel retains sell",
        s.risk.reservations().sell.quantity.atoms(),
    );
    s.fact(Input::Execution(ExecutionEvent::CancelConfirmed {
        client_id: ask,
        request_id: cancel.request_id(),
        cumulative_filled: qty(0),
    }));
    s.seconds = 3;
    let amend_request = s.handoff(amend).request_id().unwrap();
    s.fact(Input::Execution(ExecutionEvent::AmendTimedOut {
        client_id: bid,
        request_id: amend_request,
    }));
    s.line("uncertain amendment", s.risk.snapshot(s.at()).state);
    s.fact(Input::Execution(ExecutionEvent::AmendRejected {
        client_id: bid,
        request_id: amend_request,
    }));
    s.seconds = 11;
    let stale = s
        .risk
        .evaluate(s.order(Side::Sell, 10), s.at())
        .unwrap_err();
    assert_eq!(stale, Rejection::MarketAge);
    s.line("stale book", stale);
    s.book(2);
    let revocable = s.risk.authorize(s.order(Side::Sell, 10), s.at()).unwrap();
    s.gate.revoke();
    let revoked = s.risk.consume(revocable, s.at()).unwrap_err();
    assert_eq!(revoked, Rejection::Generation);
    s.line("revoked after approval", revoked);
    s.generation = 2;
    s.gate.open(id(2)).unwrap();
    s.book(1);
    s.private(false);
    let error = s
        .risk
        .evaluate(s.order(Side::Sell, 10), s.at())
        .unwrap_err();
    assert_eq!(error, Rejection::PrivateHealth);
    s.line("private disconnect", error);
    s.session = 2;
    s.private(true);
    assert_eq!(s.event(RiskEvent::Activate), EventOutcome::RecoveryRefused);
    s.line("incomplete recovery", s.risk.snapshot(s.at()).state);
    let loss = FundingEvent {
        id: FundingId::new(1),
        amount: Funding::from_atoms(-1001),
        currency,
    };
    s.fact(Input::Funding(loss));
    s.reconcile(&[loss]);
    assert!(
        s.risk
            .snapshot(s.at())
            .reasons
            .contains(RiskReason::RealizedLoss)
    );
    s.line("loss halt", s.risk.snapshot(s.at()).state);
    s.event(RiskEvent::Halt);
    s.gate.revoke();
    s.line(
        "operator halt",
        s.risk
            .snapshot(s.at())
            .reasons
            .contains(RiskReason::ManualHalt),
    );
    let emergency = s.risk.plan_emergency(0, 8, s.at());
    let emergency = s.handoff(emergency.proposal.expect("outstanding bid"));
    s.line(
        "emergency cancel with book unavailable",
        emergency.client_id().counter(),
    );
    s.fact(Input::Execution(ExecutionEvent::CancelConfirmed {
        client_id: bid,
        request_id: emergency.request_id(),
        cumulative_filled: qty(0),
    }));
    s.generation = 3;
    s.gate.open(id(3)).unwrap();
    s.book(1);
    let exhausted = s
        .risk
        .evaluate(s.order(Side::Sell, 10), s.at())
        .unwrap_err();
    assert_eq!(exhausted, Rejection::Halted);
    s.event(RiskEvent::ResetManualHalt);
    s.reconcile(&[loss]);
    assert_eq!(
        s.event(RiskEvent::RestartLossSession),
        EventOutcome::Observed
    );
    assert_eq!(s.risk.snapshot(s.at()).state, RiskState::Operational);
    s.line(
        "qualified simulated recovery",
        s.risk.snapshot(s.at()).state,
    );
    let exhausted = s
        .risk
        .evaluate(s.order(Side::Sell, 10), s.at())
        .unwrap_err();
    assert_eq!(exhausted, Rejection::JournalFull);
    s.line("bounded intent journal", exhausted);
    s.event(RiskEvent::QueueFault);
    while s.risk.snapshot(s.at()).journal_remaining[0] > 0 {
        s.event(RiskEvent::Timer);
    }
    assert_eq!(
        s.risk.observe(RiskEvent::Timer, s.at()),
        Err(Rejection::JournalFull)
    );
    let held = s.risk.snapshot(s.at());
    assert!(held.reasons.contains(RiskReason::QueueFault));
    assert!(held.reasons.contains(RiskReason::FactJournalFault));
    s.line(
        "continuity faults require replacement",
        held.reconstruction_required,
    );
    s.risk.reconstruct(s.at()).unwrap();
    s.session += 1;
    s.private(true);
    s.reconcile(&[loss]);
    let held = s.risk.snapshot(s.at());
    assert_eq!(held.state, RiskState::Halted);
    s.line("ordinary reconciliation after replacement", held.state);
    s.restate_settled_history(&[loss]);
    assert_eq!(s.event(RiskEvent::Activate), EventOutcome::Observed);
    let resumed = s.risk.snapshot(s.at());
    assert_eq!(resumed.state, RiskState::Operational);
    assert_eq!(resumed.journal_remaining[1], 0);
    s.line(
        "qualified replacement",
        (resumed.writer_epoch, resumed.state),
    );
    s.line("remaining intent attempts", resumed.journal_remaining[1]);
    s.risk.verify_replay().expect("deterministic risk replay");
    s.line("replay", "matched");
    trading.mode = ExecutionMode::Venue;
    let venue = RiskEngine::new(trading, config, journal, Arc::new(GenerationGate::new())).unwrap();
    let denied = venue.evaluate(s.order(Side::Sell, 10), s.at()).unwrap_err();
    assert_eq!(denied, Rejection::VenueUnavailable);
    s.line("venue execution", denied);
    ScenarioReport {
        text: s.text,
        passed: true,
    }
}
