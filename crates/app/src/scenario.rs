//! Offline end-to-end order and position scenario (`mm-app --order-scenario`).
//!
//! Deterministic, no network, no clock: the same inputs give the same output
//! byte for byte. It drives the engine through a journaling writer and
//! verifies replay at the end. Amounts are in quote units (10⁻¹² atoms
//! printed as exact decimals), quantities in base units.

use mm_domain::{
    ClientOrderId, CurrencyId, ExchangeOrderId, ExecutionId, Fee, Funding, FundingId, MidPrice,
    OrderParams, Price, Quantity, ReportedStatus, RequestId, SessionId, Side, SignedQuantity,
    ValuationPrice,
};
use mm_engine::{
    AccountHistory, AccountingStatus, AuthorizationDenied, ExecutionEvent, ExecutionMode, Fill,
    FundingEvent, HistoryExecution, HistoryProvenance, Input, JournaledState, MonotonicNanos,
    OrderRef, OrderedExecution, Outcome, ProcessError, ReconciliationEvidence, ReportedOrder,
    RestatementError, RestatementEvidence, RestatementHistory, TradingConfig, TradingState,
    Valuation, ValuationSource, replay,
};
use std::fmt::Write as _;
use std::time::Duration;

/// Session of the scenario. A real session identifier must be durably
/// allocated before any order is emitted; this one never leaves the process.
pub const SCENARIO_SESSION: u64 = 0x0000_0000_5CE0_0004;

const USD: u64 = 1_000_000;

fn usd() -> CurrencyId {
    CurrencyId::new(1).unwrap_or_else(|| unreachable!("nonzero"))
}

/// BTC-PERP, the first catalog instrument.
fn instrument() -> mm_domain::InstrumentId {
    mm_domain::InstrumentId::new(1).unwrap_or_else(|| unreachable!("nonzero"))
}

fn price(dollars: u64, micros: u64) -> Price {
    Price::from_atoms(dollars * USD + micros).unwrap_or_else(|| unreachable!("positive"))
}

/// Quantity in millionths of BTC.
fn btc(micros: u64) -> Quantity {
    Quantity::from_atoms(micros)
}

/// Result of the scenario: the printed report and whether every check held.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ScenarioReport {
    pub text: String,
    pub passed: bool,
}

struct Run {
    writer: JournaledState,
    results: Vec<Result<Outcome, ProcessError>>,
    text: String,
    passed: bool,
    step: usize,
}

impl Run {
    fn input(&mut self, input: Input) -> Result<Outcome, ProcessError> {
        let result = match self.writer.submit(input) {
            Ok(result) => result,
            Err(error) => {
                self.check(false, &format!("journal refused an input: {error}"));
                return Err(ProcessError::Reconcile(
                    mm_engine::ReconcileError::UncertainOutcomes(0),
                ));
            }
        };
        self.results.push(result);
        result
    }

    fn line(&mut self, text: &str) {
        let _ = writeln!(self.text, "{text}");
    }

    fn heading(&mut self, title: &str) {
        self.step += 1;
        let step = self.step;
        self.line(&format!("[{step:02}] {title}"));
    }

    fn check(&mut self, ok: bool, what: &str) {
        self.line(&format!("     {} {what}", if ok { "ok  " } else { "FAIL" }));
        self.passed &= ok;
    }

    fn state_line(&mut self) {
        let state = &self.writer.state;
        let exposure = state.exposure();
        let position = state.position();
        let block = state
            .placement_block()
            .map_or_else(|| "none".to_owned(), |block| block.to_string());
        let line = format!(
            "     position={} entry_cost={} realized={} fees={} funding={} \
             reserved_buy={} reserved_sell={} max_position={} min_position={} block={block}",
            position.quantity(),
            position.entry_cost(),
            position.realized(),
            position.fees(),
            position.funding(),
            SignedQuantity::from_atoms(exposure.reserved_buy.atoms() as i128),
            SignedQuantity::from_atoms(exposure.reserved_sell.atoms() as i128),
            exposure.maximum_position().map_or_else(
                || "overflow".to_owned(),
                |v| SignedQuantity::from_atoms(v).to_string()
            ),
            exposure.minimum_position().map_or_else(
                || "overflow".to_owned(),
                |v| SignedQuantity::from_atoms(v).to_string()
            ),
        );
        self.line(&line);
    }

    fn outcome_line(&mut self, label: &str, result: &Result<Outcome, ProcessError>) {
        let text = match result {
            Ok(outcome) => format!("{outcome:?}"),
            Err(error) => format!("refused: {error}"),
        };
        self.line(&format!("     {label}: {text}"));
    }

    fn placed(&mut self, label: &str, params: OrderParams) -> ClientOrderId {
        let result = self.input(Input::Place(params));
        let client_id = match result {
            Ok(Outcome::Placed { client_id, .. }) => client_id,
            _ => ClientOrderId::from_u128(0),
        };
        self.line(&format!(
            "     {label}: {:?} {} @ {} → client order id {}",
            params.side,
            SignedQuantity::from_atoms(i128::from(params.quantity.atoms())),
            SignedQuantity::from_atoms(i128::from(params.price.atoms())),
            client_id
        ));
        self.check(result.is_ok(), &format!("{label} registered"));
        client_id
    }
}

fn fill(
    execution: u128,
    order: OrderRef,
    side: Side,
    price: Price,
    quantity: Quantity,
    fee_atoms: i128,
) -> Input {
    Input::Execution(ExecutionEvent::Fill(Fill {
        execution_id: ExecutionId::new(execution),
        order,
        side,
        price,
        quantity,
        fee: Fee::from_atoms(fee_atoms),
        fee_currency: usd(),
    }))
}

/// Runs the scenario and returns its report.
pub fn run_order_scenario() -> ScenarioReport {
    let session = SessionId::new(SCENARIO_SESSION).unwrap_or_else(|| unreachable!("nonzero"));
    // Offline simulation: the scenario is its own simulated venue, so its
    // evidence is authoritative here and never in a venue-connected session.
    let config = TradingConfig {
        mode: ExecutionMode::Simulation,
        ..TradingConfig::new(instrument(), session, usd())
    };
    let writer = match JournaledState::new(config, 256) {
        Ok(writer) => writer,
        Err(error) => {
            return ScenarioReport {
                text: format!("invalid configuration: {error}\n"),
                passed: false,
            };
        }
    };
    let mut run = Run {
        writer,
        results: Vec::new(),
        text: String::new(),
        passed: true,
        step: 0,
    };
    run.line("order and position scenario (offline, deterministic, BTC-PERP, quote USD)");

    run.heading("order creation");
    let a = run.placed(
        "A",
        OrderParams {
            side: Side::Buy,
            price: price(60_000, 0),
            quantity: btc(10_000),
        },
    );
    let b = run.placed(
        "B",
        OrderParams {
            side: Side::Sell,
            price: price(60_100, 0),
            quantity: btc(10_000),
        },
    );
    for (client_id, exchange) in [(a, 9_001), (b, 9_002)] {
        let result = run.input(Input::Execution(ExecutionEvent::Acknowledged {
            client_id,
            exchange_id: ExchangeOrderId::new(exchange),
        }));
        run.outcome_line(&format!("ack {exchange}"), &result);
    }

    run.heading("exposure reservation");
    run.state_line();
    let exposure = run.writer.state.exposure();
    run.check(
        exposure.reserved_buy.atoms() == 10_000 && exposure.reserved_sell.atoms() == 10_000,
        "both orders fully reserved",
    );

    run.heading("partial execution");
    let partial = fill(
        1,
        OrderRef::client(a),
        Side::Buy,
        price(60_000, 0),
        btc(4_000),
        96_000_000,
    );
    let result = run.input(partial.clone());
    run.outcome_line("fill 1 (0.004 @ 60000, fee 0.000096)", &result);
    run.state_line();
    run.check(
        run.writer.state.position().quantity().atoms() == 4_000
            && run.writer.state.exposure().reserved_buy.atoms() == 6_000,
        "0.004 moved from reservation to position",
    );

    run.heading("duplicate execution");
    let before = run.writer.state.position().clone();
    let result = run.input(partial);
    run.outcome_line("fill 1 again", &result);
    run.check(
        result == Ok(Outcome::DuplicateExecution) && *run.writer.state.position() == before,
        "duplicate changes nothing",
    );

    run.heading("amendment");
    let result = run.input(Input::Amend {
        client_id: a,
        price: price(60_010, 0),
        quantity: btc(12_000),
    });
    run.outcome_line("amend A to 0.012 @ 60010", &result);
    run.state_line();
    run.check(
        run.writer.state.exposure().reserved_buy.atoms() == 8_000,
        "pending amendment reserves max(0.010, 0.012) - 0.004",
    );
    let amend_request = match result {
        Ok(Outcome::AmendRequested { request_id }) => request_id,
        _ => RequestId::new(u64::MAX).unwrap_or_else(|| unreachable!()),
    };
    let result = run.input(Input::Execution(ExecutionEvent::AmendAccepted {
        client_id: a,
        request_id: amend_request,
    }));
    run.outcome_line("amendment accepted", &result);
    let order = run.writer.state.orders().by_client(a).copied();
    run.check(
        order.is_some_and(|o| o.quantity() == btc(12_000) && o.price() == price(60_010, 0)),
        "A now 0.012 @ 60010",
    );

    run.heading("cancellation");
    let result = run.input(Input::Cancel { client_id: b });
    run.outcome_line("cancel B requested", &result);
    let cancel_request = match result {
        Ok(Outcome::CancelRequested { request_id }) => Some(request_id),
        _ => None,
    };
    run.check(
        run.writer.state.exposure().reserved_sell.atoms() == 10_000,
        "a cancellation request keeps the reservation",
    );
    let result = run.input(Input::Execution(ExecutionEvent::CancelConfirmed {
        client_id: b,
        request_id: cancel_request,
        cumulative_filled: btc(0),
    }));
    run.outcome_line("cancel B confirmed (cumulative 0)", &result);
    run.state_line();
    run.check(
        run.writer.state.exposure().reserved_sell.atoms() == 0
            && run.writer.state.orders().tombstone(b).is_some(),
        "B released to a tombstone",
    );

    run.heading("delayed events");
    let result = run.input(Input::Execution(ExecutionEvent::Acknowledged {
        client_id: b,
        exchange_id: ExchangeOrderId::new(9_002),
    }));
    run.outcome_line("late ack of B", &result);
    run.check(
        result == Ok(Outcome::Unchanged(mm_domain::NoChange::Stale)),
        "late acknowledgement is stale",
    );
    let result = run.input(Input::Execution(ExecutionEvent::OrderReport {
        client_id: Some(a),
        exchange_id: ExchangeOrderId::new(9_001),
        status: ReportedStatus::Open,
        cumulative_filled: btc(2_000),
    }));
    run.outcome_line("delayed report of A (open, cumulative 0.002)", &result);
    run.check(
        run.writer
            .state
            .orders()
            .by_client(a)
            .is_some_and(|o| o.filled() == btc(4_000)),
        "executions do not regress",
    );
    let result = run.input(Input::Execution(ExecutionEvent::AmendAccepted {
        client_id: a,
        request_id: amend_request,
    }));
    run.outcome_line("duplicated acceptance of the amendment request", &result);
    run.check(
        result == Ok(Outcome::Unchanged(mm_domain::NoChange::Duplicate)),
        "a repeated answer is correlated with its own request",
    );

    run.heading("position reduction and flip");
    let c = run.placed(
        "C",
        OrderParams {
            side: Side::Sell,
            price: price(60_200, 0),
            quantity: btc(10_000),
        },
    );
    let result = run.input(fill(
        2,
        OrderRef::both(c, ExchangeOrderId::new(9_003)),
        Side::Sell,
        price(60_200, 0),
        btc(10_000),
        -60_200_000,
    ));
    run.outcome_line("fill 2 (sell 0.010 @ 60200, rebate 0.0000602)", &result);
    run.state_line();
    let position = run.writer.state.position();
    run.check(
        position.quantity().atoms() == -6_000
            && position.realized().atoms() == 800_000_000_000
            && position.entry_cost().atoms() == 361_200_000_000_000,
        "closed 0.004 (+0.8 realized) and opened 0.006 short at 60200",
    );

    run.heading("funding");
    let funding = Input::Funding(FundingEvent {
        id: FundingId::new(1_767_225_600_000),
        amount: Funding::from_atoms(-12_345_678),
        currency: usd(),
    });
    let result = run.input(funding.clone());
    run.outcome_line("funding paid 0.000012345678", &result);
    let result = run.input(funding);
    run.outcome_line("same funding again", &result);
    run.check(
        run.writer.state.position().funding().atoms() == -12_345_678,
        "funding booked once",
    );
    let mid = Valuation {
        source: ValuationSource::Mid,
        price: ValuationPrice::from_mid(MidPrice::between(price(60_150, 0), price(60_150, 1))),
        observed_at: MonotonicNanos::new(1_000),
    };
    let max_age = Duration::from_secs(10);
    let fresh = run
        .writer
        .state
        .pnl(Some(&mid), MonotonicNanos::new(2_000), max_age);
    let stale = run.writer.state.pnl(
        Some(&mid),
        MonotonicNanos::new(1_000 + max_age.as_nanos() as u64),
        max_age,
    );
    let show = |value: Result<mm_domain::Pnl, mm_engine::ValuationError>| match value {
        Ok(pnl) => pnl.to_string(),
        Err(error) => format!("unavailable ({error})"),
    };
    let line = format!(
        "     mid 60150.0000005: unrealized={} net={}; 10 s later: unrealized={}",
        show(fresh.unrealized),
        show(fresh.net),
        show(stale.unrealized)
    );
    run.line(&line);
    run.check(
        fresh.unrealized.map(|p| p.atoms()) == Ok(299_999_997_000)
            && fresh.net.map(|p| p.atoms()) == Ok(1_099_951_851_322)
            && stale.net.is_err(),
        "exact half-atom valuation; a stale valuation gives no PnL",
    );

    run.heading("reconciliation detection");
    let result = run.input(Input::PositionObservation(SignedQuantity::from_atoms(
        -5_000,
    )));
    run.outcome_line("venue reports position -0.005", &result);
    let blocked = run.input(Input::Place(OrderParams {
        side: Side::Buy,
        price: price(60_000, 0),
        quantity: btc(1_000),
    }));
    run.outcome_line("new placement", &blocked);
    run.check(
        result.is_err() && blocked.is_err(),
        "divergence blocks placement",
    );
    // The venue's view of its open orders (independent of local state).
    let open_orders = vec![ReportedOrder {
        client_id: a,
        exchange_id: ExchangeOrderId::new(9_001),
        side: Side::Buy,
        price: price(60_010, 0),
        quantity: btc(12_000),
        cumulative_filled: btc(4_000),
        remaining: Some(btc(8_000)),
        status: ReportedStatus::Open,
    }];
    let result = run.input(Input::Reconcile(ReconciliationEvidence {
        venue_sequence: run.writer.state.venue_sequence(),
        provenance: HistoryProvenance::SimulatedVenue,
        position: SignedQuantity::from_atoms(-6_000),
        open_orders: open_orders.clone(),
        history: None,
    }));
    run.outcome_line(
        "reconcile with position -0.006 and open order A (0.012 @ 60010, 0.004 filled)",
        &result,
    );
    run.check(
        matches!(result, Ok(Outcome::Reconciled { history_verified: false, remaining, .. })
            if remaining.contains(mm_engine::ReconciliationReason::PositionDivergence))
            && run.writer.state.placement_block().is_some(),
        "position and orders alone cannot clear a divergence",
    );
    let history = AccountHistory {
        executions: vec![
            HistoryExecution {
                execution_id: ExecutionId::new(1),
                client_id: a,
                side: Side::Buy,
                price: price(60_000, 0),
                quantity: btc(4_000),
                fee: Fee::from_atoms(96_000_000),
                fee_currency: usd(),
            },
            HistoryExecution {
                execution_id: ExecutionId::new(2),
                client_id: c,
                side: Side::Sell,
                price: price(60_200, 0),
                quantity: btc(10_000),
                fee: Fee::from_atoms(-60_200_000),
                fee_currency: usd(),
            },
        ],
        fundings: vec![FundingEvent {
            id: FundingId::new(1_767_225_600_000),
            amount: Funding::from_atoms(-12_345_678),
            currency: usd(),
        }],
    };
    let open_orders_now = open_orders.clone();
    let history_before = history.executions.clone();
    let result = run.input(Input::Reconcile(ReconciliationEvidence {
        venue_sequence: run.writer.state.venue_sequence(),
        provenance: HistoryProvenance::SimulatedVenue,
        position: SignedQuantity::from_atoms(-6_000),
        open_orders,
        history: Some(history),
    }));
    run.outcome_line(
        "reconcile with the venue's complete history (2 executions, 1 funding)",
        &result,
    );
    run.check(
        matches!(result, Ok(Outcome::Reconciled { history_verified: true, remaining, .. }) if remaining.is_empty())
            && run.writer.state.placement_block().is_none()
            && run.writer.state.accounting_status() == AccountingStatus::Reconciled,
        "a verified history clears the requirement; accounting reconciled",
    );
    run.state_line();

    run.heading("accounting restatement (Lot 04-R2)");
    let d = run.placed(
        "D",
        OrderParams {
            side: Side::Buy,
            price: price(60_100, 0),
            quantity: btc(4_000),
        },
    );
    let f = run.placed(
        "F",
        OrderParams {
            side: Side::Sell,
            price: price(60_500, 0),
            quantity: btc(2_000),
        },
    );
    for (client_id, exchange) in [(d, 9_004), (f, 9_005)] {
        let _ = run.input(Input::Execution(ExecutionEvent::Acknowledged {
            client_id,
            exchange_id: ExchangeOrderId::new(exchange),
        }));
    }
    // The venue executed F (3) before D (4); the engine receives D first.
    let fill_d = HistoryExecution {
        execution_id: ExecutionId::new(4),
        client_id: d,
        side: Side::Buy,
        price: price(60_100, 0),
        quantity: btc(4_000),
        fee: Fee::from_atoms(48_080_000),
        fee_currency: usd(),
    };
    let fill_f = HistoryExecution {
        execution_id: ExecutionId::new(3),
        client_id: f,
        side: Side::Sell,
        price: price(60_500, 0),
        quantity: btc(2_000),
        fee: Fee::from_atoms(24_200_000),
        fee_currency: usd(),
    };
    for (label, e) in [
        ("fill 4 (D buy 0.004 @ 60100)", fill_d),
        ("fill 3 (F sell 0.002 @ 60500)", fill_f),
    ] {
        let result = run.input(fill(
            e.execution_id.get(),
            OrderRef::client(e.client_id),
            e.side,
            e.price,
            e.quantity,
            e.fee.atoms(),
        ));
        run.outcome_line(&format!("{label}, delivered in engine order"), &result);
    }
    run.state_line();
    let mut venue_order = history_before.clone();
    venue_order.push(fill_f);
    venue_order.push(fill_d);
    let fundings = vec![FundingEvent {
        id: FundingId::new(1_767_225_600_000),
        amount: Funding::from_atoms(-12_345_678),
        currency: usd(),
    }];
    let result = run.input(Input::Reconcile(ReconciliationEvidence {
        venue_sequence: run.writer.state.venue_sequence(),
        provenance: HistoryProvenance::SimulatedVenue,
        position: SignedQuantity::from_atoms(-4_000),
        open_orders: open_orders_now.clone(),
        history: Some(AccountHistory {
            executions: venue_order.clone(),
            fundings: fundings.clone(),
        }),
    }));
    run.outcome_line("reconcile with the venue-order history", &result);
    run.check(
        result.is_err() && run.writer.state.placement_block().is_some(),
        "an ordering divergence fails closed; reconciliation never restates",
    );
    let result = run.input(Input::BeginRecovery);
    run.outcome_line("begin recovery", &result);
    let boundary = match result {
        Ok(Outcome::RecoveryStarted { boundary }) => Some(boundary),
        _ => None,
    };
    let blocked = run.input(Input::Place(OrderParams {
        side: Side::Buy,
        price: price(60_000, 0),
        quantity: btc(1_000),
    }));
    run.outcome_line("new placement during recovery", &blocked);
    let before = run.writer.state.position().clone();
    let evidence = boundary.map(|boundary| RestatementEvidence {
        boundary,
        session,
        instrument: instrument(),
        currency: usd(),
        provenance: HistoryProvenance::SimulatedVenue,
        position: SignedQuantity::from_atoms(-4_000),
        open_orders: open_orders_now.clone(),
        history: RestatementHistory {
            opening_position: SignedQuantity::ZERO,
            declared_executions: venue_order.len() as u64,
            declared_fundings: fundings.len() as u64,
            executions: (1_u64..)
                .zip(venue_order.iter())
                .map(|(sequence, execution)| OrderedExecution {
                    sequence,
                    execution: *execution,
                })
                .collect(),
            fundings,
        },
    });
    // Lot 04-R3: the same history, internally validated only, restates
    // nothing.
    if let Some(evidence) = &evidence {
        let internal = RestatementEvidence {
            provenance: HistoryProvenance::InternallyValidated,
            ..evidence.clone()
        };
        let result = run.input(Input::Restate(Box::new(internal)));
        run.outcome_line("restate from an internally validated copy", &result);
        run.check(
            result
                == Err(ProcessError::Restatement(
                    RestatementError::ProvenanceInsufficient,
                ))
                && run.writer.state.position().realized() == before.realized(),
            "evidence without authority never replaces accounting",
        );
    }
    let result = match evidence {
        Some(evidence) => run.input(Input::Restate(Box::new(evidence))),
        None => Err(ProcessError::Reconcile(
            mm_engine::ReconcileError::UncertainOutcomes(0),
        )),
    };
    run.outcome_line(
        "restate from the qualified history (4 executions in venue order, 1 funding)",
        &result,
    );
    let after = run.writer.state.position().clone();
    run.line(&format!(
        "     realized {} -> {}; entry_cost {} -> {}; status {:?}",
        before.realized(),
        after.realized(),
        before.entry_cost(),
        after.entry_cost(),
        run.writer.state.accounting_status()
    ));
    run.state_line();
    // Independent check: short 0.006 at 361.2 cost; F adds 0.002 at
    // 60500 (cost 482.2); D buys back 0.004, allocating half: 241.1,
    // realizing 241.1 − 240.4 = 0.7 on top of the earlier 0.8.
    run.check(
        result.is_ok()
            && after.realized().atoms() == 1_500_000_000_000
            && after.entry_cost().atoms() == 241_100_000_000_000
            && after.quantity().atoms() == -4_000
            && run.writer.state.placement_block().is_none()
            && run.writer.state.accounting_status() == AccountingStatus::Restated,
        "venue-order accounting restated atomically; placement reopened",
    );
    let fills_journaled = run
        .writer
        .journal
        .records()
        .iter()
        .filter(|r| matches!(r.input(), Some(Input::Execution(ExecutionEvent::Fill(_)))))
        .count();
    run.check(
        fills_journaled == 5,
        "original execution records intact (5 fill inputs journaled)",
    );

    run.heading("execution authorization and recovery budget (Lot 04-R3)");
    let authorization = run.writer.state.authorization();
    run.line(&format!("     simulation session: {authorization:?}"));
    run.check(
        authorization == Ok(ExecutionMode::Simulation),
        "simulated-venue evidence restored simulated placement only",
    );
    let venue = TradingState::new(TradingConfig::new(instrument(), session, usd()));
    let denied = venue.as_ref().map(TradingState::authorization);
    run.line(&format!("     venue-connected session: {denied:?}"));
    run.check(
        matches!(
            denied,
            Ok(Err(AuthorizationDenied::VenueExecutionUnavailable))
        ),
        "venue-connected execution is unavailable whatever the accounting status",
    );
    let _ = run.input(Input::BeginRecovery);
    let oversized = run
        .writer
        .state
        .recovery()
        .map(|boundary| RestatementEvidence {
            boundary,
            session,
            instrument: instrument(),
            currency: usd(),
            provenance: HistoryProvenance::SimulatedVenue,
            position: SignedQuantity::from_atoms(-4_000),
            open_orders: open_orders_now.clone(),
            history: RestatementHistory {
                opening_position: SignedQuantity::ZERO,
                declared_executions: 1_000_000,
                declared_fundings: 0,
                executions: Vec::new(),
                fundings: Vec::new(),
            },
        });
    let result = match oversized {
        Some(evidence) => run.input(Input::Restate(Box::new(evidence))),
        None => Err(ProcessError::Restatement(RestatementError::NoRecovery)),
    };
    run.outcome_line("restate declaring 1,000,000 executions", &result);
    let audit = run.writer.state.last_restatement().copied();
    run.check(
        matches!(
            result,
            Err(ProcessError::Restatement(RestatementError::Budget(_)))
        ) && audit.is_some_and(|a| a.evidence_digest.is_none())
            && run.writer.state.position().realized() == after.realized(),
        "oversized evidence refused at admission, before any processing",
    );
    let result = run.input(Input::AbandonRecovery);
    run.outcome_line("abandon recovery", &result);
    run.check(
        run.writer.state.placement_block().is_none(),
        "nothing else was blocking: placement available again",
    );

    run.heading("deterministic replay");
    let journal = &run.writer.journal;
    let replayed = replay(*journal.config(), journal.records());
    let identical = match &replayed {
        Ok((state, results)) => *state == run.writer.state && *results == run.results,
        Err(_) => false,
    };
    let records = journal.records().len();
    run.line(&format!(
        "     journal records: {records}; replay: {}",
        if identical { "IDENTICAL" } else { "DIFFERENT" }
    ));
    run.check(identical, "replayed state and results are identical");

    let verdict = if run.passed { "PASSED" } else { "FAILED" };
    run.line(&format!("result: {verdict}"));
    ScenarioReport {
        text: run.text,
        passed: run.passed,
    }
}
