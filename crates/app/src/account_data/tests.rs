//! Lot 08-C coordinator qualification against the engine trading state and a
//! scripted venue. Offline and deterministic. Runtime, WAL and crash tests
//! are in `execution_runtime/account_tests.rs`.

use super::*;
use mm_domain::{
    CurrencyId, ExchangeOrderId, InstrumentId, OrderParams, Price, Quantity, ReportedStatus,
    SessionId, Side, SignedQuantity,
};
use mm_engine::{
    ExecutionEvent, ExecutionMode, HistoryProvenance, ProcessError, ReconcileError,
    ReconciliationReason, RestatementError, RestatementEvidence, RestatementHistory, TradingConfig,
};
use mm_hyperliquid::evidence::Incomplete;
use mm_hyperliquid::exchange::WalletAddress;
use mm_hyperliquid::scope::TradingAccount;
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub(crate) const SESSION: u64 = 7;
pub(crate) const START: u64 = 1_000_000;
pub(crate) const USER: &str = "0x1111111111111111111111111111111111111111";

pub(crate) fn scope() -> AccountScope {
    AccountScope::btc_testnet(
        TradingAccount::new(WalletAddress::parse(USER).unwrap()),
        None,
        InstrumentId::new(1).unwrap(),
        10,
        SessionId::new(SESSION).unwrap(),
        CurrencyId::new(1).unwrap(),
    )
    .unwrap()
}

pub(crate) fn cloid(counter: u64) -> String {
    format!(
        "0x{:032x}",
        (u128::from(SESSION) << 64) | u128::from(counter)
    )
}

pub(crate) fn client(counter: u64) -> ClientOrderId {
    ClientOrderId::new(SessionId::new(SESSION).unwrap(), counter)
}

fn atoms(value: u64) -> String {
    format!("{}.{:06}", value / 1_000_000, value % 1_000_000)
}

pub(crate) fn order_json(oid: u64, cloid: Option<&str>, sz: u64, orig: u64, coin: &str) -> Value {
    json!({"coin": coin, "side": "B", "limitPx": "100000", "sz": atoms(sz), "oid": oid,
           "timestamp": START + 1, "origSz": atoms(orig), "cloid": cloid})
}

pub(crate) fn fill_json(oid: u64, tid: u64, time: u64, sz: u64) -> Value {
    json!({"coin": "BTC", "px": "100000", "sz": atoms(sz), "side": "B", "time": time,
           "startPosition": "0", "dir": "Open Long", "closedPnl": "0",
           "hash": format!("0x{}", "cd".repeat(32)), "oid": oid, "crossed": false,
           "fee": "0.001", "tid": tid, "feeToken": "USDC"})
}

/// A scripted venue answering documented info requests.
#[derive(Clone)]
pub(crate) struct World {
    pub mode: &'static str,
    pub position: i64,
    pub open: Vec<Value>,
    /// Open orders returned by the second pass, when they differ.
    pub open_second: Option<Vec<Value>>,
    pub historical: Vec<Value>,
    pub fills: Vec<Value>,
    pub funding: Vec<Value>,
    pub statuses: BTreeMap<String, Value>,
    pub page: usize,
    pub fail: Option<(&'static str, SourceError)>,
    pub foreign_positions: Vec<Value>,
}

impl Default for World {
    fn default() -> Self {
        Self {
            mode: "disabled",
            position: 0,
            open: Vec::new(),
            open_second: None,
            historical: Vec::new(),
            fills: Vec::new(),
            funding: Vec::new(),
            statuses: BTreeMap::new(),
            page: 2_000,
            fail: None,
            foreign_positions: Vec::new(),
        }
    }
}

pub(crate) struct Venue {
    pub world: World,
    pub calls: Vec<String>,
    open_reads: u32,
}

impl Venue {
    pub fn new(world: World) -> Self {
        Self {
            world,
            calls: Vec::new(),
            open_reads: 0,
        }
    }
}

impl InfoSource for Venue {
    fn post(&mut self, body: &[u8]) -> Result<Vec<u8>, SourceError> {
        let body: Value = serde_json::from_slice(body).unwrap();
        assert_eq!(body["user"], USER, "account data uses the trading account");
        let kind = body["type"].as_str().unwrap().to_owned();
        self.calls.push(kind.clone());
        if let Some((failing, error)) = self.world.fail
            && failing == kind
        {
            return Err(error);
        }
        let w = &self.world;
        let window = |rows: &[Value]| -> Value {
            let start = body["startTime"].as_u64().unwrap();
            let end = body["endTime"].as_u64().unwrap();
            let mut rows: Vec<Value> = rows
                .iter()
                .filter(|row| {
                    let time = row["time"].as_u64().unwrap();
                    (start..=end).contains(&time)
                })
                .cloned()
                .collect();
            rows.sort_by_key(|row| row["time"].as_u64().unwrap());
            rows.truncate(w.page);
            Value::Array(rows)
        };
        let reply = match kind.as_str() {
            "userAbstraction" => json!(w.mode),
            "clearinghouseState" => {
                let mut positions = vec![json!({"type": "oneWay", "position": {
                    "coin": "BTC", "szi": format!("{}", w.position as f64 / 1e6),
                    "entryPx": null, "liquidationPx": null, "marginUsed": "0",
                    "unrealizedPnl": "0", "leverage": {"type": "cross", "value": 20}}})];
                positions.extend(w.foreign_positions.iter().cloned());
                json!({"marginSummary": {"accountValue": "100", "totalMarginUsed": "0"},
                       "crossMaintenanceMarginUsed": "0", "withdrawable": "100",
                       "assetPositions": positions, "time": 5})
            }
            "frontendOpenOrders" => {
                self.open_reads += 1;
                match (&w.open_second, self.open_reads) {
                    (Some(second), 2) => Value::Array(second.clone()),
                    _ => Value::Array(w.open.clone()),
                }
            }
            "historicalOrders" => Value::Array(w.historical.clone()),
            "userFillsByTime" => window(&w.fills),
            "userFunding" => window(&w.funding),
            "orderStatus" => {
                let oid = body["oid"].as_str().unwrap();
                w.statuses.get(oid).cloned().map_or_else(
                    || json!({"status": "unknownOid"}),
                    |order| json!({"status": "order", "order": order}),
                )
            }
            other => panic!("unexpected request {other}"),
        };
        Ok(serde_json::to_vec(&reply).unwrap())
    }
}

pub(crate) fn status(order: Value, status: &str) -> Value {
    json!({"order": order, "status": status, "statusTimestamp": START + 2})
}

pub(crate) fn trading(mode: ExecutionMode) -> TradingState {
    let mut config = TradingConfig::new(
        InstrumentId::new(1).unwrap(),
        SessionId::new(SESSION).unwrap(),
        CurrencyId::new(1).unwrap(),
    );
    config.mode = mode;
    TradingState::new(config).unwrap()
}

pub(crate) fn place(state: &mut TradingState, quantity: u64) -> ClientOrderId {
    match state
        .process(&Input::Place(OrderParams {
            side: Side::Buy,
            price: Price::from_atoms(100_000 * Price::SCALE).unwrap(),
            quantity: Quantity::from_atoms(quantity),
        }))
        .unwrap()
    {
        Outcome::Placed { client_id, .. } => client_id,
        other => panic!("{other:?}"),
    }
}

pub(crate) fn config() -> AcquisitionConfig {
    AcquisitionConfig::new(START)
}

pub(crate) fn read(
    world: World,
    uncertain: &[ClientOrderId],
    config: &AcquisitionConfig,
) -> Result<Acquired, AcquisitionError> {
    let mut venue = Venue::new(world);
    let mut budget = RequestBudget::new(600, 60_000);
    let mut clock = || START + 10_000;
    acquire(
        &mut venue,
        &mut budget,
        &mut clock,
        &scope(),
        uncertain,
        config,
    )
}

fn at(ns: u64) -> MonotonicNanos {
    MonotonicNanos::new(ns)
}

/// A connected coordinator with initial evidence.
pub(crate) fn ready(max_attempts: u32) -> Coordinator {
    let mut coordinator = Coordinator::new(scope(), config(), max_attempts, None);
    let session = coordinator.next_session().unwrap();
    coordinator.connected(session, at(1)).unwrap();
    coordinator.initial_evidence().unwrap();
    coordinator
}

fn apply(state: &mut TradingState, events: &[RiskEvent]) {
    for event in events {
        let RiskEvent::PrivateFact { input, .. } = event else {
            panic!("{event:?}")
        };
        state.process(input).unwrap();
    }
}

fn submit_input(decision: Decision) -> Input {
    match decision {
        Decision::Submit(RiskEvent::PrivateFact { input, .. }) => input,
        other => panic!("{other:?}"),
    }
}

fn cycle(coordinator: &mut Coordinator, state: &TradingState, world: World) -> Decision {
    coordinator.begin(state.venue_sequence()).unwrap();
    let uncertain = Coordinator::uncertain(state);
    let acquired = read(world, &uncertain, coordinator.config());
    coordinator.complete(acquired, state.venue_sequence(), state)
}

#[test]
fn stream_frames_become_session_facts_and_foreign_activity_is_isolated() {
    let mut coordinator = Coordinator::new(scope(), config(), 3, None);
    let mut out = Vec::new();
    assert!(
        coordinator
            .stream(Evidence::UserEventDuplicate, at(1), &mut out)
            .is_err()
    );
    let session = coordinator.next_session().unwrap();
    let opened = coordinator.connected(session, at(1)).unwrap();
    assert_eq!(
        opened,
        RiskEvent::Private(PrivateObservation {
            session: session.get(),
            observed_at: at(1),
            connected: true
        })
    );
    let s = scope();
    let orders = mm_hyperliquid::private::parse_order_updates(
        &json!([
            status(order_json(42, Some(&cloid(1)), 1_000, 1_000, "BTC"), "open"),
            status(order_json(43, None, 1_000, 1_000, "BTC"), "open"),
        ])
        .to_string(),
        &s,
    )
    .unwrap();
    coordinator
        .stream(Evidence::Orders(orders), at(2), &mut out)
        .unwrap();
    let fills = mm_hyperliquid::private::parse_fills(
        json!([
            fill_json(42, 1, START + 5, 500),
            fill_json(43, 2, START + 5, 500),
            fill_json(99, 3, START + 6, 500),
            fill_json(98, 4, START - 1, 500),
        ])
        .to_string()
        .as_bytes(),
        &s,
    )
    .unwrap();
    coordinator
        .stream(
            Evidence::Fills {
                snapshot: true,
                rows: fills.clone(),
            },
            at(3),
            &mut out,
        )
        .unwrap();
    assert_eq!(out.len(), 1, "snapshot rows are not forwarded");
    coordinator
        .stream(
            Evidence::Fills {
                snapshot: false,
                rows: fills,
            },
            at(4),
            &mut out,
        )
        .unwrap();
    let facts: Vec<_> = out
        .iter()
        .filter_map(|event| match event {
            RiskEvent::PrivateFact { input, .. } => Some(input.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(facts.len(), 4);
    assert_eq!(
        facts[0],
        Input::Execution(ExecutionEvent::Acknowledged {
            client_id: client(1),
            exchange_id: ExchangeOrderId::new(42)
        })
    );
    // Ours, bound to its client identifier, with its venue time and the
    // venue's signed start position (the attribution timeline input).
    assert!(matches!(&facts[1], Input::VenueFill(timed)
        if timed.fill.order.client_id == Some(client(1))
            && timed.fill.execution_id.get() == (42 << 64) | 1
            && timed.venue_time_ms == START + 5
            && timed.venue_start_position == SignedQuantity::from_atoms(0)));
    // Foreign order 43: never applied as a fill, but it breaks the funding
    // attribution timeline at its venue time.
    assert_eq!(
        facts[2],
        Input::ForeignActivity {
            venue_time_ms: START + 5
        }
    );
    // Unknown order: delivered by exchange identifier only, the engine parks it.
    assert!(matches!(&facts[3], Input::VenueFill(timed)
        if timed.fill.order.client_id.is_none()
            && timed.fill.order.exchange_id == Some(ExchangeOrderId::new(99))));
    // Foreign order 43 and the pre-session fill are counted, not applied.
    assert_eq!(coordinator.counters().foreign_events, 3);
    assert_eq!(coordinator.counters().snapshot_rows, 4);
    // Funding: a payment before the session start is not a fact of this
    // session; one at the start is.
    let funding = mm_hyperliquid::private::parse_funding_history(
        json!(
            [START - 1, START].map(|time| json!({"time": time, "hash": "0x00",
            "delta": {"type": "funding", "coin": "BTC", "usdc": "-0.000000000005",
                      "szi": "0", "fundingRate": "0", "nSamples": null}}))
        )
        .to_string()
        .as_bytes(),
        &s,
    )
    .unwrap();
    out.clear();
    coordinator
        .stream(
            Evidence::Funding {
                snapshot: false,
                rows: funding,
            },
            at(5),
            &mut out,
        )
        .unwrap();
    // A stream settlement carries the venue's signed position; the engine
    // decides attribution, the adapter never does.
    assert!(matches!(out.as_slice(), [RiskEvent::PrivateFact {
        input: Input::VenueFunding(settlement), ..
    }] if settlement.funding.id == mm_domain::FundingId::new(START)
        && settlement.venue_position == SignedQuantity::from_atoms(0)));
    assert_eq!(coordinator.counters().foreign_events, 4);
}

#[test]
fn fencing_revokes_the_session_and_refuses_older_or_equal_identities() {
    let mut coordinator = ready(3);
    let session = coordinator.session().unwrap();
    let mut out = Vec::new();
    coordinator.fence(FenceCause::Overflow, at(5), &mut out);
    assert_eq!(out[0], RiskEvent::QueueFault);
    assert_eq!(
        out[1],
        RiskEvent::Private(PrivateObservation {
            session: session.get(),
            observed_at: at(5),
            connected: false
        })
    );
    assert_eq!(coordinator.stage(), Stage::Fenced(FenceCause::Overflow));
    coordinator.fence(FenceCause::Disconnect, at(6), &mut out);
    assert_eq!(out.len(), 2, "a fenced session is fenced once");
    assert!(
        coordinator
            .stream(Evidence::UserEventDuplicate, at(6), &mut out)
            .is_err()
    );
    assert_eq!(
        coordinator.begin(0),
        Err(CoordinatorError::Stage(Stage::Fenced(FenceCause::Overflow)))
    );
    assert_eq!(
        coordinator.connected(session, at(7)),
        Err(CoordinatorError::StaleSession)
    );
    let next = coordinator.next_session().unwrap();
    assert!(next > session);
    coordinator.connected(next, at(7)).unwrap();
    out.clear();
    coordinator.initial_evidence().unwrap();
    coordinator.fence(FenceCause::Disconnect, at(8), &mut out);
    assert_eq!(out.len(), 1, "a disconnect alone loses no fact");
    // A restarted coordinator continues above the replayed session.
    let resumed = Coordinator::new(scope(), config(), 3, Some(next.get()));
    assert!(resumed.next_session().unwrap() > next);
}

#[test]
fn clean_flat_account_verifies_as_venue_observed_and_authorizes_nothing() {
    let mut state = trading(ExecutionMode::Venue);
    let mut coordinator = ready(3);
    let input = submit_input(cycle(&mut coordinator, &state, World::default()));
    let Input::Reconcile(evidence) = &input else {
        panic!()
    };
    assert_eq!(evidence.provenance, HistoryProvenance::VenueObserved);
    assert!(evidence.history.is_some());
    let outcome = state.process(&input);
    assert!(matches!(
        outcome,
        Ok(Outcome::Reconciled {
            history_verified: true,
            resolved: 0,
            ..
        })
    ));
    assert_eq!(
        coordinator.verified(&Ok(Some(EventOutcome::Trading(outcome)))),
        Stage::Verified
    );
    assert_eq!(
        state.accounting_provenance(),
        Some(HistoryProvenance::VenueObserved)
    );
    assert_eq!(
        ExecutionMode::Venue.authority(HistoryProvenance::VenueObserved),
        mm_engine::EvidenceAuthority::Unauthoritative
    );
    assert!(state.authorization().is_err());
}

/// A state and venue holding one filled order of ours (oid 42, 1 000 atoms at
/// `START + 5`), so that a later settlement has an attributable position.
fn filled_world() -> (TradingState, World) {
    let mut state = trading(ExecutionMode::Simulation);
    let id = place(&mut state, 1_000);
    let s = scope();
    state
        .process(&Input::Execution(ExecutionEvent::Acknowledged {
            client_id: id,
            exchange_id: ExchangeOrderId::new(42),
        }))
        .unwrap();
    let row = fill_json(42, 1, START + 5, 1_000);
    let parsed =
        mm_hyperliquid::private::parse_fills(json!([row]).to_string().as_bytes(), &s).unwrap();
    let FillObservation::Instrument(fill) = parsed[0] else {
        panic!()
    };
    state
        .process(&Input::Execution(ExecutionEvent::Fill(
            fill.engine_fill(Some(id), &s),
        )))
        .unwrap();
    state
        .process(&Input::Execution(ExecutionEvent::OrderReport {
            client_id: Some(id),
            exchange_id: ExchangeOrderId::new(42),
            status: ReportedStatus::Filled,
            cumulative_filled: Quantity::from_atoms(1_000),
        }))
        .unwrap();
    let world = World {
        position: 1_000,
        fills: vec![row],
        historical: vec![status(
            order_json(42, Some(&cloid(1)), 0, 1_000, "BTC"),
            "filled",
        )],
        ..World::default()
    };
    (state, world)
}

fn settlement_json(time: u64, usdc: &str, szi: &str) -> Value {
    json!({"time": time, "hash": "0x00", "delta": {"type": "funding", "coin": "BTC",
           "usdc": usdc, "szi": szi, "fundingRate": "0", "nSamples": null}})
}

#[test]
fn venue_observed_evidence_never_resolves_obligations_or_restates() {
    let (mut state, world) = filled_world();
    // A conflicting funding payload is quarantined: a financial obligation.
    let funding = mm_engine::FundingEvent {
        id: mm_domain::FundingId::new(START + 100),
        amount: mm_domain::Funding::from_atoms(-5),
        currency: CurrencyId::new(1).unwrap(),
    };
    state.process(&Input::Funding(funding)).unwrap();
    let _ = state.process(&Input::Funding(mm_engine::FundingEvent {
        amount: mm_domain::Funding::from_atoms(-6),
        ..funding
    }));
    assert!(!state.reconciliation().required().is_empty());
    let mut coordinator = ready(3);
    let world = World {
        funding: vec![settlement_json(START + 100, "-0.000000000005", "0.001")],
        ..world
    };
    let input = submit_input(cycle(&mut coordinator, &state, world));
    let outcome = state.process(&input);
    assert!(
        matches!(outcome, Ok(Outcome::Reconciled { resolved: 0, ref remaining, .. }) if !remaining.is_empty()),
        "{outcome:?}"
    );
    assert_eq!(
        coordinator.verified(&Ok(Some(EventOutcome::Trading(outcome)))),
        Stage::Held(HoldReasons::default().with(HoldReason::FinancialObligation))
    );
    // Restatement with venue-observed evidence is refused without effect.
    let recovery = state.process(&Input::BeginRecovery).unwrap();
    let Outcome::RecoveryStarted { boundary } = recovery else {
        panic!("{recovery:?}")
    };
    let refused = state.process(&Input::Restate(Box::new(RestatementEvidence {
        boundary,
        session: SessionId::new(SESSION).unwrap(),
        instrument: InstrumentId::new(1).unwrap(),
        currency: CurrencyId::new(1).unwrap(),
        provenance: HistoryProvenance::VenueObserved,
        position: SignedQuantity::from_atoms(1_000),
        open_orders: Vec::new(),
        history: RestatementHistory {
            opening_position: SignedQuantity::from_atoms(0),
            declared_executions: 0,
            declared_fundings: 1,
            executions: Vec::new(),
            fundings: vec![funding],
        },
    })));
    assert_eq!(
        refused,
        Err(ProcessError::Restatement(
            RestatementError::ProvenanceInsufficient
        ))
    );
    assert!(!state.reconciliation().required().is_empty());
}

#[test]
fn local_fills_verify_against_attributed_history_and_ties_omit_it() {
    let mut state = trading(ExecutionMode::Simulation);
    let id = place(&mut state, 1_000);
    let s = scope();
    state
        .process(&Input::Execution(ExecutionEvent::Acknowledged {
            client_id: id,
            exchange_id: ExchangeOrderId::new(42),
        }))
        .unwrap();
    let rows = [
        fill_json(42, 1, START + 5, 400),
        fill_json(42, 2, START + 6, 600),
    ];
    for row in &rows {
        let parsed =
            mm_hyperliquid::private::parse_fills(json!([row]).to_string().as_bytes(), &s).unwrap();
        let FillObservation::Instrument(fill) = parsed[0] else {
            panic!()
        };
        state
            .process(&Input::Execution(ExecutionEvent::Fill(
                fill.engine_fill(Some(id), &s),
            )))
            .unwrap();
    }
    let mut world = World {
        position: 1_000,
        fills: rows.to_vec(),
        historical: vec![status(
            order_json(42, Some(&cloid(1)), 0, 1_000, "BTC"),
            "filled",
        )],
        ..World::default()
    };
    state
        .process(&Input::Execution(ExecutionEvent::OrderReport {
            client_id: Some(id),
            exchange_id: ExchangeOrderId::new(42),
            status: ReportedStatus::Filled,
            cumulative_filled: Quantity::from_atoms(1_000),
        }))
        .unwrap();
    let mut coordinator = ready(3);
    let input = submit_input(cycle(&mut coordinator, &state, world.clone()));
    let Input::Reconcile(evidence) = &input else {
        panic!()
    };
    assert_eq!(evidence.history.as_ref().unwrap().executions.len(), 2);
    assert!(matches!(
        state.process(&input),
        Ok(Outcome::Reconciled {
            history_verified: true,
            ..
        })
    ));
    // Equal timestamps: no documented order, so no history in the candidate.
    world.fills[1]["time"] = json!(START + 5);
    let mut coordinator = ready(3);
    let input = submit_input(cycle(&mut coordinator, &state, world.clone()));
    let Input::Reconcile(evidence) = &input else {
        panic!()
    };
    assert!(evidence.history.is_none());
    // An unattributed fill (no known order) leaves the history incomplete.
    world.historical.clear();
    let mut coordinator = ready(3);
    world.fills[1]["time"] = json!(START + 6);
    assert_eq!(
        cycle(&mut coordinator, &state, world),
        Decision::Held(HoldReasons::default().with(HoldReason::HistoryIncomplete))
    );
}

#[test]
fn incomplete_history_is_held_and_never_submitted() {
    let state = trading(ExecutionMode::Venue);
    let cases = [
        // Full pages of one millisecond cannot progress.
        (
            WindowPolicy {
                page_limit: 2,
                max_pages: 8,
                retention_limit: None,
            },
            vec![
                fill_json(42, 1, START + 5, 10),
                fill_json(42, 2, START + 5, 10),
            ],
            Incomplete::NonProgressing,
        ),
        (
            WindowPolicy {
                page_limit: 2,
                max_pages: 2,
                retention_limit: None,
            },
            (0..4)
                .map(|i| fill_json(42, i, START + 5 + i, 10))
                .collect(),
            Incomplete::PageBudget,
        ),
        (
            WindowPolicy {
                page_limit: 500,
                max_pages: 8,
                retention_limit: Some(3),
            },
            (0..4)
                .map(|i| fill_json(42, i, START + 5 + i, 10))
                .collect(),
            Incomplete::Retention,
        ),
    ];
    for (policy, fills, expected) in cases {
        let mut config = config();
        config.fills = policy;
        let world = World {
            fills,
            page: policy.page_limit,
            ..World::default()
        };
        let acquired = read(world.clone(), &[], &config).unwrap();
        assert_eq!(acquired.fill_window, WindowState::Incomplete(expected));
        let mut coordinator = Coordinator::new(scope(), config, 3, None);
        let session = coordinator.next_session().unwrap();
        coordinator.connected(session, at(1)).unwrap();
        coordinator.initial_evidence().unwrap();
        coordinator.begin(0).unwrap();
        assert_eq!(
            coordinator.complete(Ok(acquired), 0, &state),
            Decision::Held(HoldReasons::default().with(HoldReason::HistoryIncomplete))
        );
    }
    // A boundary millisecond shared across pages is read again, deduplicated.
    let mut config = config();
    config.fills.page_limit = 3;
    let world = World {
        fills: vec![
            fill_json(42, 1, START + 5, 10),
            fill_json(42, 2, START + 6, 10),
            fill_json(42, 3, START + 6, 10),
            fill_json(42, 4, START + 7, 10),
        ],
        page: 3,
        ..World::default()
    };
    let acquired = read(world, &[], &config).unwrap();
    assert_eq!(acquired.fill_window, WindowState::Complete);
    assert_eq!(acquired.fills.len(), 4);
}

#[test]
fn unstable_evidence_is_retried_with_a_bound_then_held() {
    let state = trading(ExecutionMode::Venue);
    let unstable = World {
        open_second: Some(vec![order_json(42, Some(&cloid(1)), 10, 10, "BTC")]),
        ..World::default()
    };
    let mut coordinator = ready(2);
    assert_eq!(
        cycle(&mut coordinator, &state, unstable.clone()),
        Decision::Retry
    );
    assert_eq!(
        cycle(&mut coordinator, &state, unstable),
        Decision::Held(HoldReasons::default().with(HoldReason::Unstable))
    );
    // A stream fact during acquisition invalidates the attempt.
    let mut coordinator = ready(2);
    coordinator.begin(state.venue_sequence()).unwrap();
    let acquired = read(World::default(), &[], coordinator.config());
    let mut out = Vec::new();
    let funding = mm_hyperliquid::private::FundingRow {
        time_ms: START + 3_600_000,
        amount: mm_domain::Funding::from_atoms(1),
        position: SignedQuantity::from_atoms(0),
    };
    coordinator
        .stream(
            Evidence::Funding {
                snapshot: false,
                rows: vec![FundingObservation::Instrument(funding)],
            },
            at(3),
            &mut out,
        )
        .unwrap();
    assert_eq!(
        coordinator.complete(acquired, state.venue_sequence(), &state),
        Decision::Retry
    );
    // A writer venue fact during acquisition makes the boundary stale.
    let mut coordinator = ready(2);
    coordinator.begin(0).unwrap();
    let acquired = read(World::default(), &[], coordinator.config());
    assert_eq!(coordinator.complete(acquired, 1, &state), Decision::Retry);
}

#[test]
fn foreign_exposure_unsupported_modes_and_transport_failures_hold() {
    let state = trading(ExecutionMode::Venue);
    let foreign = HoldReasons::default().with(HoldReason::ForeignExposure);
    for world in [
        World {
            open: vec![order_json(50, None, 10, 10, "BTC")],
            ..World::default()
        },
        World {
            open: vec![order_json(
                51,
                Some(&format!("0x{:032x}", 9u128 << 64)),
                10,
                10,
                "BTC",
            )],
            ..World::default()
        },
        World {
            fills: vec![{
                let mut row = fill_json(52, 1, START + 5, 10);
                row["coin"] = json!("ETH");
                row
            }],
            ..World::default()
        },
        // Manual activity: one foreign order filled against two resting
        // orders in the same millisecond. The tie must not hide it.
        World {
            fills: vec![
                fill_json(53, 1, START + 5, 10),
                fill_json(53, 2, START + 5, 10),
            ],
            historical: vec![status(order_json(53, None, 0, 20, "BTC"), "filled")],
            ..World::default()
        },
        World {
            foreign_positions: vec![json!({"type": "oneWay", "position": {"coin": "ETH",
                "szi": "1", "entryPx": "1", "liquidationPx": null, "marginUsed": "1",
                "unrealizedPnl": "0", "leverage": {"type": "cross", "value": 5}}})],
            ..World::default()
        },
    ] {
        let mut coordinator = ready(3);
        assert_eq!(
            cycle(&mut coordinator, &state, world),
            Decision::Held(foreign)
        );
    }
    let unsupported = HoldReasons::default().with(HoldReason::Unsupported);
    let mut coordinator = ready(3);
    let world = World {
        mode: "unifiedAccount",
        ..World::default()
    };
    assert_eq!(
        cycle(&mut coordinator, &state, world),
        Decision::Held(unsupported)
    );
    let mut coordinator = ready(3);
    let world = World {
        historical: vec![status(
            order_json(42, Some(&cloid(1)), 10, 10, "BTC"),
            "triggered",
        )],
        ..World::default()
    };
    assert_eq!(
        cycle(&mut coordinator, &state, world),
        Decision::Held(unsupported)
    );
    for (error, reason) in [
        (SourceError::RateLimited, HoldReason::RateLimited),
        (SourceError::Transport, HoldReason::Transport),
    ] {
        let mut coordinator = ready(2);
        let world = World {
            fail: Some(("userFillsByTime", error)),
            ..World::default()
        };
        assert_eq!(
            cycle(&mut coordinator, &state, world.clone()),
            Decision::Retry
        );
        assert_eq!(
            cycle(&mut coordinator, &state, world),
            Decision::Held(HoldReasons::default().with(reason))
        );
    }
    let mut coordinator = ready(3);
    let world = World {
        fail: Some(("clearinghouseState", SourceError::Http(500))),
        ..World::default()
    };
    assert_eq!(
        cycle(&mut coordinator, &state, world),
        Decision::Held(HoldReasons::default().with(HoldReason::Protocol))
    );
    // The local weight budget refuses before sending.
    let mut venue = Venue::new(World::default());
    let mut budget = RequestBudget::new(30, 60_000);
    let mut clock = || START;
    assert_eq!(
        acquire(
            &mut venue,
            &mut budget,
            &mut clock,
            &scope(),
            &[],
            &config()
        )
        .unwrap_err(),
        AcquisitionError::RateLimited {
            retry_at_ms: Some(START + 60_000)
        }
    );
    // Weight 20 + 2 fits in 30; the next request (20) is refused unsent.
    assert_eq!(venue.calls, ["userAbstraction", "clearinghouseState"]);
}

#[test]
fn uncertain_placement_is_resolved_only_by_terminal_venue_evidence_exactly_once() {
    let mut state = trading(ExecutionMode::Simulation);
    let id = place(&mut state, 1_000);
    state
        .process(&Input::Execution(ExecutionEvent::PlacementTimedOut {
            client_id: id,
        }))
        .unwrap();
    assert_eq!(state.orders().uncertain_orders(), 1);
    let reserved = state.orders().reservations();
    // Unknown to the venue: no fact, exposure kept, held.
    let mut coordinator = ready(3);
    assert_eq!(
        cycle(&mut coordinator, &state, World::default()),
        Decision::Held(
            HoldReasons::default()
                .with(HoldReason::UnknownPlacement)
                .with(HoldReason::UncertainOrder)
        )
    );
    assert_eq!(state.orders().reservations(), reserved);
    // Filled at the venue: the terminal report and both fills, then verified.
    let world = World {
        position: 1_000,
        fills: vec![
            fill_json(42, 1, START + 5, 400),
            fill_json(42, 2, START + 6, 600),
        ],
        statuses: BTreeMap::from([(
            cloid(1),
            status(order_json(42, Some(&cloid(1)), 0, 1_000, "BTC"), "filled"),
        )]),
        historical: vec![status(
            order_json(42, Some(&cloid(1)), 0, 1_000, "BTC"),
            "filled",
        )],
        ..World::default()
    };
    let mut coordinator = ready(3);
    let Decision::Facts(facts) = cycle(&mut coordinator, &state, world.clone()) else {
        panic!()
    };
    assert_eq!(facts.len(), 3);
    apply(&mut state, &facts);
    // Delivering the same facts again changes nothing.
    let position = state.position().quantity();
    for event in &facts {
        let RiskEvent::PrivateFact { input, .. } = event else {
            panic!()
        };
        let _ = state.process(input);
    }
    assert_eq!(state.position().quantity(), position);
    assert_eq!(position.atoms(), 1_000);
    assert_eq!(state.orders().uncertain_orders(), 0);
    let input = submit_input(cycle(&mut coordinator, &state, world));
    assert!(matches!(
        state.process(&input),
        Ok(Outcome::Reconciled {
            history_verified: true,
            ..
        })
    ));
}

#[test]
fn uncertain_cancellation_is_not_inferred_from_a_timeout_or_a_missing_order() {
    let mut state = trading(ExecutionMode::Simulation);
    let id = place(&mut state, 1_000);
    state
        .process(&Input::Execution(ExecutionEvent::Acknowledged {
            client_id: id,
            exchange_id: ExchangeOrderId::new(42),
        }))
        .unwrap();
    let Outcome::CancelRequested { request_id } =
        state.process(&Input::Cancel { client_id: id }).unwrap()
    else {
        panic!()
    };
    state
        .process(&Input::Execution(ExecutionEvent::CancelTimedOut {
            client_id: id,
            request_id,
        }))
        .unwrap();
    assert_eq!(state.orders().uncertain_orders(), 1);
    let reserved = state.orders().reservations();
    let live = order_json(42, Some(&cloid(1)), 1_000, 1_000, "BTC");
    // Still open at the venue: no fact; held.
    let world = World {
        open: vec![live.clone()],
        statuses: BTreeMap::from([(cloid(1), status(live.clone(), "open"))]),
        ..World::default()
    };
    let mut coordinator = ready(3);
    assert_eq!(
        cycle(&mut coordinator, &state, world),
        Decision::Held(HoldReasons::default().with(HoldReason::UncertainOrder))
    );
    // Absent from open orders and unknown to orderStatus: still no inference.
    let mut coordinator = ready(3);
    assert!(matches!(
        cycle(&mut coordinator, &state, World::default()),
        Decision::Held(reasons) if reasons.contains(HoldReason::UncertainOrder)
    ));
    assert_eq!(state.orders().reservations(), reserved);
    // Canceled after a partial fill during the cancellation.
    let world = World {
        position: 300,
        fills: vec![fill_json(42, 9, START + 7, 300)],
        statuses: BTreeMap::from([(
            cloid(1),
            status(
                order_json(42, Some(&cloid(1)), 700, 1_000, "BTC"),
                "canceled",
            ),
        )]),
        historical: vec![status(
            order_json(42, Some(&cloid(1)), 700, 1_000, "BTC"),
            "canceled",
        )],
        ..World::default()
    };
    let mut coordinator = ready(3);
    let Decision::Facts(facts) = cycle(&mut coordinator, &state, world.clone()) else {
        panic!()
    };
    assert!(matches!(
        facts[0],
        RiskEvent::PrivateFact {
            input: Input::Execution(ExecutionEvent::OrderReport {
                status: ReportedStatus::Canceled,
                ..
            }),
            ..
        }
    ));
    // Applying only the terminal report leaves the executions missing:
    // exposure is not released before the fill.
    let mut partial = state.clone();
    apply(&mut partial, &facts[..1]);
    assert_eq!(partial.orders().orders_missing_executions(), 1);
    apply(&mut state, &facts);
    assert_eq!(state.position().quantity().atoms(), 300);
    assert_eq!(state.orders().uncertain_orders(), 0);
    assert!(state.orders().reservations().buy.quantity.atoms() == 0);
    let input = submit_input(cycle(&mut coordinator, &state, world));
    assert!(matches!(
        state.process(&input),
        Ok(Outcome::Reconciled { .. })
    ));
}

#[test]
fn a_live_local_order_missing_at_the_venue_or_a_position_mismatch_fails_closed() {
    let mut state = trading(ExecutionMode::Simulation);
    let id = place(&mut state, 1_000);
    state
        .process(&Input::Execution(ExecutionEvent::Acknowledged {
            client_id: id,
            exchange_id: ExchangeOrderId::new(42),
        }))
        .unwrap();
    let mut coordinator = ready(3);
    let input = submit_input(cycle(&mut coordinator, &state, World::default()));
    let outcome = state.process(&input);
    assert!(
        matches!(outcome, Err(ProcessError::Reconcile(_))),
        "{outcome:?}"
    );
    assert_eq!(
        coordinator.verified(&Ok(Some(EventOutcome::Trading(outcome)))),
        Stage::Held(HoldReasons::default().with(HoldReason::Rejected))
    );
    // The order is still live locally: absence never implies cancellation.
    assert!(!state.orders().by_client(id).unwrap().status().is_terminal());
    let world = World {
        position: 10,
        open: vec![order_json(42, Some(&cloid(1)), 1_000, 1_000, "BTC")],
        ..World::default()
    };
    let mut coordinator = ready(3);
    let input = submit_input(cycle(&mut coordinator, &state, world));
    assert!(matches!(
        state.process(&input),
        Err(ProcessError::Reconcile(
            ReconcileError::PositionMismatch { .. }
        ))
    ));
    assert_eq!(
        state
            .reconciliation()
            .obligations(ReconciliationReason::PositionDivergence),
        (0, 1)
    );
    // A later matching venue-observed snapshot does not clear the divergence.
    let world = World {
        open: vec![order_json(42, Some(&cloid(1)), 1_000, 1_000, "BTC")],
        ..World::default()
    };
    let mut coordinator = ready(3);
    let input = submit_input(cycle(&mut coordinator, &state, world));
    assert!(matches!(
        state.process(&input),
        Ok(Outcome::Reconciled { resolved: 0, ref remaining, .. })
            if remaining.contains(ReconciliationReason::PositionDivergence)
    ));
}

#[test]
fn funding_mismatch_fails_verification() {
    let (mut state, world) = filled_world();
    state
        .process(&Input::Funding(mm_engine::FundingEvent {
            id: mm_domain::FundingId::new(START + 100),
            amount: mm_domain::Funding::from_atoms(-5),
            currency: CurrencyId::new(1).unwrap(),
        }))
        .unwrap();
    let mut coordinator = ready(3);
    let world = World {
        funding: vec![settlement_json(START + 100, "-0.000000000006", "0.001")],
        ..world
    };
    let input = submit_input(cycle(&mut coordinator, &state, world.clone()));
    assert!(matches!(
        state.process(&input),
        Err(ProcessError::Reconcile(ReconcileError::History(_)))
    ));
    // A settlement whose venue position disagrees with the history's own
    // running position, or reports a flat position, is never attributed: the
    // cycle holds the financial obligation and submits nothing.
    for szi in ["0.002", "-0.001", "0"] {
        let mut coordinator = ready(3);
        let unattributed = World {
            funding: vec![settlement_json(START + 100, "-0.000000000005", szi)],
            ..world.clone()
        };
        assert_eq!(
            cycle(&mut coordinator, &state, unattributed),
            Decision::Held(HoldReasons::default().with(HoldReason::FinancialObligation)),
            "{szi}"
        );
    }
    // A settlement at the time of a fill has no defined position: the history
    // is omitted from the candidate rather than guessed.
    let mut coordinator = ready(3);
    let tied = World {
        funding: vec![settlement_json(START + 5, "-0.000000000005", "0.001")],
        ..world
    };
    let Input::Reconcile(evidence) = submit_input(cycle(&mut coordinator, &state, tied)) else {
        panic!()
    };
    assert!(evidence.history.is_none());
    assert_eq!(
        state
            .reconciliation()
            .obligations(ReconciliationReason::AccountingDivergence),
        (0, 1)
    );
}

#[test]
fn conflicting_fill_identity_in_history_holds() {
    let state = trading(ExecutionMode::Venue);
    let mut second = fill_json(42, 1, START + 6, 10);
    second["px"] = json!("100001");
    let world = World {
        fills: vec![fill_json(42, 1, START + 5, 10), second],
        ..World::default()
    };
    let acquired = read(world.clone(), &[], &config()).unwrap();
    assert_eq!(
        acquired.fill_window,
        WindowState::Incomplete(Incomplete::Conflict)
    );
    let mut coordinator = ready(3);
    assert_eq!(
        cycle(&mut coordinator, &state, world),
        Decision::Held(HoldReasons::default().with(HoldReason::HistoryIncomplete))
    );
}

#[test]
fn bounded_queue_reports_overflow_after_draining_and_worker_never_blocks_the_writer() {
    let (queue, inbox) = event_queue(1);
    assert!(queue.offer(Evidence::UserEventDuplicate));
    assert!(!queue.offer(Evidence::NonUserCancel(1)));
    assert!(
        !queue.offer(Evidence::UserEventDuplicate),
        "no delivery after overflow"
    );
    assert_eq!(
        inbox.poll(),
        Inbound::Evidence(Evidence::UserEventDuplicate)
    );
    assert_eq!(inbox.poll(), Inbound::Overflow);
    let mut worker = AcquisitionWorker::start(
        Venue::new(World::default()),
        scope(),
        config(),
        RequestBudget::new(600, 60_000),
        || START + 10_000,
    )
    .unwrap();
    assert!(worker.try_start(Plan {
        uncertain: Vec::new()
    }));
    assert!(!worker.try_start(Plan {
        uncertain: Vec::new()
    }));
    let started = std::time::Instant::now();
    let result = loop {
        if let Some(result) = worker.poll() {
            break result;
        }
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
        std::thread::yield_now();
    };
    assert_eq!(result.unwrap().requests, 8);
}

#[path = "trace_tests.rs"]
mod trace;
