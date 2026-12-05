//! Lot 08-C: the account-data coordinator against the journaled runtime.
//! WAL integration, deterministic replay, observation-session fencing after
//! restart, ordinary quota exhaustion and process termination around the
//! durable reconciliation commit. Child of the runtime test module.

use super::recovery::{
    assert_contiguous, carried, create_with, exhaust_ordinary, frames, quota_configuration,
    reopen_with, wal_length,
};
use super::*;
use crate::account_data::tests::{USER, Venue, World};
use crate::account_data::{
    AcquisitionConfig, Coordinator, Decision, Diagnostics, FenceCause, HoldReason, HoldReasons,
    Stage, acquire,
};
use crate::execution_journal::PausePhase;
use mm_domain::{CurrencyId, Funding, FundingId};
use mm_engine::risk::{RiskReason, RiskState};
use mm_hyperliquid::account_stream::Evidence;
use mm_hyperliquid::exchange::WalletAddress;
use mm_hyperliquid::info::{RequestBudget, SourceError};
use mm_hyperliquid::private::{AccountState, Fault, parse_funding_history};
use mm_hyperliquid::scope::{AccountScope, ObservationSession, TradingAccount};
use serde_json::json;

/// Wall milliseconds at which the trading session started flat.
const START_MS: u64 = 1_000_000;

fn scope(configuration: RuntimeConfig) -> AccountScope {
    AccountScope::btc_testnet(
        TradingAccount::new(WalletAddress::parse(USER).unwrap()),
        None,
        configuration.trading.instrument,
        10,
        configuration.trading.orders.session,
        CurrencyId::new(1).unwrap(),
    )
    .unwrap()
}

/// A coordinator whose sessions continue after the replayed ones.
fn new_coordinator(runtime: &ExecutionRuntime, configuration: RuntimeConfig) -> Coordinator {
    Coordinator::new(
        scope(configuration),
        AcquisitionConfig::new(START_MS),
        3,
        runtime.writer().private_session(),
    )
}

/// Opens the next observation session through the journaled entry point.
fn connect(
    h: &Harness,
    runtime: &mut ExecutionRuntime,
    coordinator: &mut Coordinator,
    ns: u64,
) -> ObservationSession {
    let session = coordinator.next_session().unwrap();
    let event = coordinator.connected(session, at(ns)).unwrap();
    assert_eq!(h.observe(runtime, event, ns), Some(EventOutcome::Observed));
    coordinator.initial_evidence().unwrap();
    session
}

/// One acquisition attempt against a scripted venue, assessed against the
/// writer's current state. Returns the decision and the account state read.
fn attempt(
    coordinator: &mut Coordinator,
    runtime: &ExecutionRuntime,
    world: World,
) -> (Decision, Option<AccountState>) {
    let state = runtime.writer().state();
    coordinator.begin(state.venue_sequence()).unwrap();
    let uncertain = Coordinator::uncertain(state);
    let scope = *coordinator.scope();
    let config = *coordinator.config();
    let mut venue = Venue::new(world);
    let mut budget = RequestBudget::new(600, 60_000);
    let mut clock = || START_MS + 10_000;
    let acquired = acquire(
        &mut venue,
        &mut budget,
        &mut clock,
        &scope,
        &uncertain,
        &config,
    );
    let account = acquired.as_ref().ok().map(|acquired| acquired.account);
    (
        coordinator.complete(acquired, state.venue_sequence(), state),
        account,
    )
}

/// Submits a candidate and reports the writer's answer to the coordinator.
fn commit(
    h: &Harness,
    runtime: &mut ExecutionRuntime,
    coordinator: &mut Coordinator,
    decision: Decision,
    ns: u64,
) -> Stage {
    let Decision::Submit(candidate) = decision else {
        panic!("expected a candidate, got {decision:?}")
    };
    let answer = runtime.try_observe(candidate, at(ns));
    if answer.is_ok() {
        h.drain(runtime);
    }
    coordinator.verified(&answer)
}

fn funding_world(times: &[u64]) -> World {
    World {
        funding: times.iter().map(|time| funding_row(*time)).collect(),
        ..World::default()
    }
}

fn funding_row(time: u64) -> serde_json::Value {
    json!({"time": time, "hash": "0x00", "delta": {"type": "funding", "coin": "BTC",
           "usdc": "-0.000000000005", "szi": "0", "fundingRate": "0", "nSamples": null}})
}

/// Stream funding frames of the current session.
fn stream_funding(coordinator: &mut Coordinator, times: &[u64], ns: u64) -> Vec<RiskEvent> {
    let body = serde_json::to_vec(&json!(
        times
            .iter()
            .map(|time| funding_row(*time))
            .collect::<Vec<_>>()
    ))
    .unwrap();
    let rows = parse_funding_history(&body, coordinator.scope()).unwrap();
    let mut out = Vec::new();
    coordinator
        .stream(
            Evidence::Funding {
                snapshot: false,
                rows,
            },
            at(ns),
            &mut out,
        )
        .unwrap();
    out
}

fn kinds(scratch: &Scratch, configuration: RuntimeConfig, kind: Kind) -> usize {
    let frames = frames(scratch, configuration);
    assert_contiguous(&frames);
    frames.iter().filter(|frame| frame.1 == kind).count()
}

/// Venue-observed evidence never activates execution, by any path.
fn assert_execution_unavailable(h: &Harness, runtime: &mut ExecutionRuntime, ns: u64) {
    if runtime.try_observe(RiskEvent::Activate, at(ns)).is_ok() {
        h.drain(runtime);
    }
    assert_ne!(
        runtime.writer().snapshot(at(ns)).state,
        RiskState::Operational
    );
    assert!(!runtime.core.runtime.activation);
    let configuration = runtime.core.runtime.profile;
    let proposal = place(configuration, 1, MID, Side::Buy);
    let mut refills = 0;
    loop {
        match runtime.try_propose(proposal, at(ns), WALL, block_time(), WALL + 5_000) {
            Ok(Admission::IdentityRefillPending) if refills < 3 => {
                refills += 1;
                h.drain(runtime);
            }
            Ok(admission) => panic!("venue-observed evidence admitted {admission:?}"),
            Err(_) => break,
        }
    }
}

/// Clean flat account: the candidate is journaled once, verifies local
/// state without resolving anything, and replays identically. After restart
/// the next observation session is strictly above the replayed one, stale
/// sessions are refused, an old-session duplicate is recognized and an
/// old-session new fact fails closed.
#[test]
fn venue_observed_reconciliation_is_journaled_replayed_and_fenced() {
    let h = Harness::new();
    let scratch = Scratch::new();
    let configuration = config(false);
    let mut runtime = create_with(&scratch, configuration);
    h.observe(&mut runtime, market(configuration, STEP, 1, 1, MID), STEP);
    let mut coordinator = new_coordinator(&runtime, configuration);
    assert_eq!(runtime.writer().private_session(), None);
    let first = connect(&h, &mut runtime, &mut coordinator, STEP);
    assert_eq!(first.get(), id(1));

    // A clean flat account: a matching evidence set. (A settlement on a flat
    // account is never attributable: see the retained-settlement test.)
    let (decision, account) = attempt(&mut coordinator, &runtime, World::default());
    assert_eq!(
        commit(&h, &mut runtime, &mut coordinator, decision, STEP),
        Stage::Verified
    );
    let mut out = Vec::new();
    coordinator
        .stream(Evidence::Account(account.unwrap()), at(STEP), &mut out)
        .unwrap();
    for event in out {
        h.observe(&mut runtime, event, STEP);
    }
    let diagnostics = Diagnostics::collect(&coordinator, &runtime, at(STEP));
    assert!(diagnostics.account_connected);
    assert_eq!(diagnostics.observation_session, Some(id(1)));
    assert!(diagnostics.obligations.is_empty());
    assert!(!diagnostics.execution_eligible);
    // A venue-observed account never values the position.
    assert!(
        runtime
            .writer()
            .snapshot(at(STEP))
            .account
            .is_some_and(|account| account.provenance == HistoryProvenance::VenueObserved)
    );
    assert_execution_unavailable(&h, &mut runtime, STEP);
    let before = carried(&runtime, runtime.time().get());
    drop(runtime);
    assert_eq!(kinds(&scratch, configuration, Kind::Reconciliation), 1);
    assert_eq!(kinds(&scratch, configuration, Kind::Funding), 0);
    assert_eq!(kinds(&scratch, configuration, Kind::Account), 1);

    let mut runtime = reopen_with(&scratch, configuration).unwrap();
    assert_eq!(carried(&runtime, runtime.time().get()), before);
    assert_eq!(runtime.writer().private_session(), Some(id(1)));
    let ns = runtime.time().get() + STEP;
    assert!(
        !runtime
            .writer()
            .snapshot(at(ns))
            .private
            .is_some_and(|private| private.connected)
    );
    assert!(!runtime.core.runtime.activation);
    let mut coordinator = new_coordinator(&runtime, configuration);
    assert_eq!(
        coordinator.connected(first, at(ns)),
        Err(crate::account_data::CoordinatorError::StaleSession)
    );
    let second = connect(&h, &mut runtime, &mut coordinator, ns);
    assert_eq!(second.get(), id(2));
    let (decision, _) = attempt(&mut coordinator, &runtime, World::default());
    assert_eq!(
        commit(&h, &mut runtime, &mut coordinator, decision, ns),
        Stage::Verified
    );
    // A new fact attributed to the old session fails closed.
    let stale = RiskEvent::PrivateFact {
        session: first.get(),
        input: Input::Funding(mm_engine::FundingEvent {
            id: FundingId::new(START_MS + 200),
            amount: Funding::from_atoms(-5),
            currency: CurrencyId::new(1).unwrap(),
        }),
    };
    assert_eq!(
        h.observe(&mut runtime, stale, ns),
        Some(EventOutcome::PrivateSessionMismatch)
    );
    assert!(!Diagnostics::collect(&coordinator, &runtime, at(ns)).execution_eligible);
    assert_execution_unavailable(&h, &mut runtime, ns);
    let before = carried(&runtime, runtime.time().get());
    drop(runtime);
    assert_eq!(kinds(&scratch, configuration, Kind::Reconciliation), 2);
    let runtime = reopen_with(&scratch, configuration).unwrap();
    assert_eq!(carried(&runtime, runtime.time().get()), before);
    assert_eq!(runtime.writer().private_session(), Some(id(2)));
}

/// Lot 08-C-R2 (F2): a settlement on a flat account has no attributable
/// position. The engine refuses to apply it, retains it as a financial
/// obligation, and the WAL replays the retention identically. Reconciliation
/// holds instead of verifying and appends nothing. A retained settlement is
/// not a known fact, so its old-session re-delivery fails closed.
#[test]
fn unattributed_settlement_is_retained_journaled_and_replayed() {
    use mm_engine::ReconciliationReason;
    let h = Harness::new();
    let scratch = Scratch::new();
    let configuration = config(false);
    let mut runtime = create_with(&scratch, configuration);
    h.observe(&mut runtime, market(configuration, STEP, 1, 1, MID), STEP);
    let mut coordinator = new_coordinator(&runtime, configuration);
    assert_eq!(
        connect(&h, &mut runtime, &mut coordinator, STEP).get(),
        id(1)
    );
    let facts = stream_funding(&mut coordinator, &[START_MS + 100], STEP);
    assert!(matches!(
        facts.as_slice(),
        [RiskEvent::PrivateFact {
            input: Input::VenueFunding(_),
            ..
        }]
    ));
    let replayed_fact = facts[0].clone();
    let outcome = h.observe(&mut runtime, facts[0].clone(), STEP);
    assert!(
        matches!(outcome, Some(EventOutcome::Trading(Err(_)))),
        "{outcome:?}"
    );
    let retained = |runtime: &ExecutionRuntime| {
        let state = runtime.writer().state();
        state
            .position()
            .funding_amount(FundingId::new(START_MS + 100))
            .is_none()
            && state
                .reconciliation()
                .required()
                .contains(ReconciliationReason::FundingUnattributed)
    };
    assert!(retained(&runtime));
    let length = wal_length(&scratch);
    let (decision, _) = attempt(&mut coordinator, &runtime, funding_world(&[START_MS + 100]));
    assert_eq!(
        decision,
        Decision::Held(HoldReasons::default().with(HoldReason::FinancialObligation))
    );
    assert_eq!(wal_length(&scratch), length);
    assert!(
        !Diagnostics::collect(&coordinator, &runtime, at(STEP))
            .obligations
            .is_empty()
    );
    assert_execution_unavailable(&h, &mut runtime, STEP);
    let before = carried(&runtime, runtime.time().get());
    drop(runtime);
    assert_eq!(kinds(&scratch, configuration, Kind::Funding), 1);
    assert_eq!(kinds(&scratch, configuration, Kind::Reconciliation), 0);

    let mut runtime = reopen_with(&scratch, configuration).unwrap();
    assert_eq!(carried(&runtime, runtime.time().get()), before);
    assert!(retained(&runtime));
    let ns = runtime.time().get() + STEP;
    let mut coordinator = new_coordinator(&runtime, configuration);
    assert_eq!(connect(&h, &mut runtime, &mut coordinator, ns).get(), id(2));
    assert_eq!(
        h.observe(&mut runtime, replayed_fact, ns),
        Some(EventOutcome::PrivateSessionMismatch)
    );
    assert!(retained(&runtime));
    let before = carried(&runtime, runtime.time().get());
    drop(runtime);
    let runtime = reopen_with(&scratch, configuration).unwrap();
    assert_eq!(carried(&runtime, runtime.time().get()), before);
}

/// Failed, unstable and held attempts append nothing to the WAL.
#[test]
fn failed_and_held_acquisition_do_not_grow_the_wal() {
    let h = Harness::new();
    let scratch = Scratch::new();
    let configuration = config(false);
    let mut runtime = create_with(&scratch, configuration);
    h.observe(&mut runtime, market(configuration, STEP, 1, 1, MID), STEP);
    let mut coordinator = new_coordinator(&runtime, configuration);
    connect(&h, &mut runtime, &mut coordinator, STEP);
    let length = wal_length(&scratch);
    let sequence = runtime.core.sequence;
    let failing = World {
        fail: Some(("clearinghouseState", SourceError::Transport)),
        ..World::default()
    };
    for expected in [Decision::Retry, Decision::Retry] {
        assert_eq!(
            attempt(&mut coordinator, &runtime, failing.clone()).0,
            expected
        );
    }
    assert_eq!(
        attempt(&mut coordinator, &runtime, failing).0,
        Decision::Held(HoldReasons::default().with(HoldReason::Transport))
    );
    assert_eq!(runtime.core.sequence, sequence);
    assert_eq!(wal_length(&scratch), length);

    // A new session against a venue with a foreign open order holds.
    connect(&h, &mut runtime, &mut coordinator, STEP);
    let length = wal_length(&scratch);
    let foreign = World {
        open: vec![crate::account_data::tests::order_json(
            77, None, 1_000, 1_000, "BTC",
        )],
        ..World::default()
    };
    assert_eq!(
        attempt(&mut coordinator, &runtime, foreign).0,
        Decision::Held(HoldReasons::default().with(HoldReason::ForeignExposure))
    );
    assert_eq!(wal_length(&scratch), length);
    assert_execution_unavailable(&h, &mut runtime, STEP);
}

/// Ordinary quota exhaustion refuses the candidate before any ordinal is
/// used; the coordinator holds with a journal reason; the halt remains
/// durable and the WAL reopens with contiguous ordinals.
#[test]
fn ordinary_quota_exhaustion_holds_reconciliation_and_keeps_halt() {
    let h = Harness::new();
    let scratch = Scratch::new();
    let configuration = quota_configuration();
    let mut runtime = create_with(&scratch, configuration);
    h.observe(&mut runtime, market(configuration, STEP, 1, 1, MID), STEP);
    let mut coordinator = new_coordinator(&runtime, configuration);
    connect(&h, &mut runtime, &mut coordinator, STEP);
    exhaust_ordinary(&h, &mut runtime, configuration);
    let sequence = runtime.core.sequence;
    let length = wal_length(&scratch);
    let (decision, _) = attempt(&mut coordinator, &runtime, World::default());
    assert_eq!(
        commit(&h, &mut runtime, &mut coordinator, decision, STEP),
        Stage::Held(HoldReasons::default().with(HoldReason::Journal))
    );
    assert_eq!(runtime.core.sequence, sequence);
    assert_eq!(wal_length(&scratch), length);
    assert!(!runtime.core.journal.is_faulted());
    runtime.try_halt(at(STEP)).unwrap();
    h.drain(&mut runtime);
    assert!(matches!(runtime.halt_status(), HaltDurability::Durable(_)));
    drop(runtime);
    assert_eq!(kinds(&scratch, configuration, Kind::Reconciliation), 0);
    let runtime = reopen_with(&scratch, configuration).unwrap();
    assert_eq!(runtime.writer().private_session(), Some(id(1)));
}

/// A plain disconnect fences the session without losing continuity. Queue
/// overflow, malformed frames and identity conflicts may have lost facts:
/// they record a queue fault and the writer requires reconstruction.
/// A disconnect during acquisition abandons the attempt; a candidate that
/// reaches the writer after its session ended is refused.
#[test]
fn fenced_sessions_fail_closed() {
    let h = Harness::new();
    for cause in [
        FenceCause::Disconnect,
        FenceCause::Overflow,
        FenceCause::Malformed(Fault::Schema),
        FenceCause::Conflict,
    ] {
        let scratch = Scratch::new();
        let configuration = config(false);
        let mut runtime = create_with(&scratch, configuration);
        h.observe(&mut runtime, market(configuration, STEP, 1, 1, MID), STEP);
        let mut coordinator = new_coordinator(&runtime, configuration);
        connect(&h, &mut runtime, &mut coordinator, STEP);
        // Disconnect during acquisition: the attempt is abandoned.
        let state = runtime.writer().state();
        coordinator.begin(state.venue_sequence()).unwrap();
        let mut out = Vec::new();
        coordinator.fence(cause, at(STEP), &mut out);
        assert_eq!(out.len(), if cause.loses_facts() { 2 } else { 1 });
        let length = wal_length(&scratch);
        let (late, _) = {
            let mut venue = Venue::new(World::default());
            let mut budget = RequestBudget::new(600, 60_000);
            let mut clock = || START_MS + 10_000;
            let scope = *coordinator.scope();
            let config = *coordinator.config();
            let acquired = acquire(&mut venue, &mut budget, &mut clock, &scope, &[], &config);
            (
                coordinator.complete(acquired, state.venue_sequence(), state),
                (),
            )
        };
        assert_eq!(late, Decision::Held(HoldReasons::default()));
        assert_eq!(wal_length(&scratch), length);
        for event in out {
            h.observe(&mut runtime, event, STEP);
        }
        let snapshot = runtime.writer().snapshot(at(STEP));
        assert!(!snapshot.private.unwrap().connected);
        assert_eq!(
            snapshot.reasons.contains(RiskReason::QueueFault),
            cause.loses_facts(),
            "{cause:?}"
        );
        assert_eq!(snapshot.reconstruction_required, cause.loses_facts());

        // A candidate built before the disconnect reaches the writer late.
        let mut stale = new_coordinator(&runtime, configuration);
        let replayed = runtime.writer().private_session().unwrap();
        assert_eq!(replayed, id(1));
        let session = connect(&h, &mut runtime, &mut stale, STEP);
        let (decision, _) = attempt(&mut stale, &runtime, World::default());
        let Decision::Submit(RiskEvent::PrivateFact { input, .. }) = decision else {
            panic!("{decision:?}")
        };
        let old = RiskEvent::PrivateFact {
            session: id(1),
            input,
        };
        assert_eq!(
            h.observe(&mut runtime, old, STEP),
            Some(EventOutcome::PrivateSessionMismatch)
        );
        assert_eq!(session.get(), id(2));
        assert_eq!(
            stale.verified(&Ok(Some(EventOutcome::PrivateSessionMismatch))),
            Stage::Held(HoldReasons::default().with(HoldReason::Rejected))
        );
        // A newer session verifies local state, but evidence that matches
        // never repairs lost continuity: the queue fault and the writer
        // reconstruction requirement remain until the 07-R1 procedure.
        let mut current = new_coordinator(&runtime, configuration);
        assert_eq!(connect(&h, &mut runtime, &mut current, STEP).get(), id(3));
        let (decision, _) = attempt(&mut current, &runtime, World::default());
        let stage = commit(&h, &mut runtime, &mut current, decision, STEP);
        assert_eq!(stage, Stage::Verified);
        let snapshot = runtime.writer().snapshot(at(STEP));
        assert_eq!(
            snapshot.reasons.contains(RiskReason::QueueFault),
            cause.loses_facts()
        );
        assert_eq!(snapshot.reconstruction_required, cause.loses_facts());
        assert!(!Diagnostics::collect(&current, &runtime, at(STEP)).execution_eligible);
        assert_execution_unavailable(&h, &mut runtime, STEP);
        drop(runtime);
        assert_contiguous(&frames(&scratch, configuration));
        let runtime = reopen_with(&scratch, configuration).unwrap();
        assert_eq!(runtime.writer().private_session(), Some(id(3)));
        println!("c08_fence cause={cause:?} stage={stage:?}");
    }
}

const CRASH_CUTS: [&str; 4] = [
    "reconcile_admitted",
    "reconcile_written",
    "reconcile_synced",
    "reconcile_durable",
];

/// Runs one 08-C checkpoint and parks. The parent terminates the process.
/// `ready` holds the synchronized file length before the candidate.
#[test]
#[ignore = "spawned and terminated by the 08-C checkpoint test"]
fn c08_crash_worker() {
    let dir = Scratch(PathBuf::from(
        std::env::var_os("MM_C08_CRASH_ROOT").unwrap(),
    ));
    let cut = std::env::var("MM_C08_CRASH_CUT").unwrap();
    let configuration = config(false);
    let h = Harness::new();
    let mut runtime = create_with(&dir, configuration);
    h.observe(&mut runtime, market(configuration, STEP, 1, 1, MID), STEP);
    let mut coordinator = new_coordinator(&runtime, configuration);
    connect(&h, &mut runtime, &mut coordinator, STEP);
    let (decision, _) = attempt(&mut coordinator, &runtime, World::default());
    let Decision::Submit(candidate) = decision else {
        panic!("{decision:?}")
    };
    let synced = wal_length(&dir);
    let phase = match cut.as_str() {
        "reconcile_admitted" => Some(PausePhase::BeforeWrite),
        "reconcile_written" => Some(PausePhase::BeforeSync),
        "reconcile_synced" => Some(PausePhase::BeforeReply),
        _ => None,
    };
    let mut held = Vec::new();
    match phase {
        Some(phase) => {
            let (entered, release) = runtime.core.journal.pause_at(Kind::Reconciliation, phase);
            runtime.try_observe(candidate, at(STEP)).unwrap();
            entered.recv_timeout(Duration::from_secs(5)).unwrap();
            held.push(release);
        }
        None => {
            h.observe(&mut runtime, candidate, STEP);
        }
    }
    fs::write(dir.0.join("ready"), format!("{synced}")).unwrap();
    loop {
        std::thread::park();
    }
}

fn terminate_at(scratch: &Scratch, cut: &str) -> u64 {
    terminate_worker(scratch, "c08_crash_worker", cut)
}

fn terminate_worker(scratch: &Scratch, worker: &str, cut: &str) -> u64 {
    let name = format!("execution_runtime::runtime_tests::account::{worker}");
    let mut worker = Process::new(std::env::current_exe().unwrap())
        .args([name.as_str(), "--exact", "--ignored", "--nocapture"])
        .env("MM_C08_CRASH_ROOT", &scratch.0)
        .env("MM_C08_CRASH_CUT", cut)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let ready = scratch.0.join("ready");
    let deadline = Instant::now() + Duration::from_secs(30);
    let synced = loop {
        if let Ok(value) = fs::read_to_string(&ready)
            && let Ok(synced) = value.parse()
        {
            break synced;
        }
        if worker.try_wait().unwrap().is_some() || Instant::now() >= deadline {
            let _ = worker.kill();
            let _ = worker.wait();
            panic!("08-C worker exited or deadline expired at {cut}");
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    worker.kill().unwrap();
    assert!(!worker.wait().unwrap().success());
    synced
}

/// Reopens one crash image twice, then reconciles again in a new session.
/// Returns the number of journaled reconciliation candidates.
fn verify_image(scratch: &Scratch, configuration: RuntimeConfig) -> usize {
    let committed = kinds(scratch, configuration, Kind::Reconciliation);
    let h = Harness::new();
    let runtime = reopen_with(scratch, configuration).unwrap();
    let first = carried(&runtime, runtime.time().get());
    assert!(!runtime.core.runtime.activation);
    assert_ne!(
        runtime.writer().snapshot(runtime.time()).state,
        RiskState::Operational
    );
    assert_eq!(runtime.writer().private_session(), Some(id(1)));
    drop(runtime);
    let mut runtime = reopen_with(scratch, configuration).unwrap();
    assert_eq!(carried(&runtime, runtime.time().get()), first);
    let ns = runtime.time().get() + STEP;
    let mut coordinator = new_coordinator(&runtime, configuration);
    assert_eq!(connect(&h, &mut runtime, &mut coordinator, ns).get(), id(2));
    let (decision, _) = attempt(&mut coordinator, &runtime, World::default());
    assert_eq!(
        commit(&h, &mut runtime, &mut coordinator, decision, ns),
        Stage::Verified
    );
    assert_execution_unavailable(&h, &mut runtime, ns);
    drop(runtime);
    assert_eq!(
        kinds(scratch, configuration, Kind::Reconciliation),
        committed + 1
    );
    committed
}

/// Process termination before, during and after the durable commit of a
/// venue-observed candidate. The process image keeps every written byte;
/// the power-loss image keeps only the synchronized prefix. Every image
/// reopens deterministically, stays non-operational and reconciles again
/// in a strictly newer observation session.
#[test]
fn forced_process_termination_around_the_reconciliation_commit() {
    let configuration = config(false);
    for cut in CRASH_CUTS {
        let scratch = Scratch::new();
        let synced = terminate_at(&scratch, cut);
        let image = Scratch::new();
        fs::copy(scratch.wal(), image.wal()).unwrap();
        let committed = verify_image(&image, configuration);
        let expected = usize::from(cut != "reconcile_admitted");
        assert_eq!(committed, expected, "{cut}");
        println!("c08_cut={cut} image=process committed={committed}");
        if cut == "reconcile_written" {
            assert!(wal_length(&scratch) > synced);
            let power = Scratch::new();
            let bytes = fs::read(scratch.wal()).unwrap();
            fs::write(power.wal(), &bytes[..usize::try_from(synced).unwrap()]).unwrap();
            let committed = verify_image(&power, configuration);
            assert_eq!(committed, 0);
            println!("c08_cut={cut} image=power_loss_synchronized_prefix committed={committed}");
        }
    }
}

fn ours(configuration: RuntimeConfig, counter: u64) -> String {
    format!(
        "0x{:032x}",
        (u128::from(configuration.trading.orders.session.get()) << 64) | u128::from(counter)
    )
}

/// Writer application time of one event. Backpressure from a bounded
/// queue waits for durability outside the timed section, then retries.
fn timed_observe(h: &Harness, runtime: &mut ExecutionRuntime, event: RiskEvent) -> u128 {
    loop {
        let started = Instant::now();
        match runtime.try_observe(event.clone(), at(STEP)) {
            Ok(_) => return started.elapsed().as_nanos(),
            Err(Error::Journal(JournalError::Backpressure(_))) => h.drain(runtime),
            Err(error) => panic!("{error:?}"),
        }
    }
}

/// Release evidence workload, run in independent processes. Each sample
/// prints one CSV row of nanosecond timings (see the columns line).
#[test]
#[ignore = "release evidence workload, run in independent processes"]
fn c08_account_probe() {
    use crate::account_data::tests::{fill_json, order_json, status};
    use crate::account_data::{Inbound, event_queue};
    use mm_hyperliquid::private::{parse_fills, parse_order_updates};
    use std::hint::black_box;
    let h = Harness::new();
    let elapsed = |started: Instant| started.elapsed().as_nanos();
    println!(
        "c08_account_columns,sample,decode_order_frame_ns,decode_fill_page_ns,\
         decode_funding_page_ns,ledger_insert_ns,ledger_duplicate_ns,history_ns,\
         acquisition_simulated_ns,decision_ns,stream_fact_ns,fence_ns,candidate_commit_ns,\
         replay_ns,queue_frame_ns,writer_heap_bytes"
    );
    let configuration = config(false);
    let scope = scope(configuration);
    // 64 order updates of ours, 500 fills, 500 funding rows.
    let updates = json!(
        (1..=64)
            .map(|counter| status(
                order_json(
                    1_000 + counter,
                    Some(&ours(configuration, counter)),
                    1_000,
                    1_000,
                    "BTC"
                ),
                "open"
            ))
            .collect::<Vec<_>>()
    )
    .to_string();
    let fill_rows: Vec<serde_json::Value> = (0..2_000u64)
        .map(|index| fill_json(101 + index % 4, index + 1, START_MS + 1 + index, 10))
        .collect();
    let fill_page = serde_json::to_vec(&fill_rows[..500]).unwrap();
    let funding_page = serde_json::to_vec(
        &(0..500u64)
            .map(|index| funding_row(START_MS + 1 + index))
            .collect::<Vec<_>>(),
    )
    .unwrap();
    let historical: Vec<serde_json::Value> = (1..=4)
        .map(|counter| {
            status(
                order_json(
                    100 + counter,
                    Some(&ours(configuration, counter)),
                    0,
                    1_000,
                    "BTC",
                ),
                "filled",
            )
        })
        .collect();
    for sample in 0..20 {
        let started = Instant::now();
        black_box(parse_order_updates(black_box(&updates), &scope).unwrap());
        let decode_orders = elapsed(started);
        let started = Instant::now();
        let parsed = black_box(parse_fills(black_box(&fill_page), &scope).unwrap());
        let decode_fills = elapsed(started);
        let started = Instant::now();
        black_box(parse_funding_history(black_box(&funding_page), &scope).unwrap());
        let decode_funding = elapsed(started);
        let mut ledger = mm_hyperliquid::evidence::FillLedger::new(16_384);
        let started = Instant::now();
        for row in &parsed {
            ledger.insert(*row).unwrap();
        }
        let ledger_insert = elapsed(started);
        let started = Instant::now();
        for row in &parsed {
            ledger.insert(*row).unwrap();
        }
        let ledger_duplicate = elapsed(started);
        let mut index = mm_hyperliquid::evidence::OrderIndex::default();
        for row in mm_hyperliquid::private::parse_historical_orders(
            &serde_json::to_vec(&historical).unwrap(),
            &scope,
        )
        .unwrap()
        {
            index.record(&row);
        }
        let started = Instant::now();
        black_box(
            mm_hyperliquid::evidence::account_history(
                &ledger,
                &mm_hyperliquid::evidence::FundingLedger::new(16),
                &index,
                &scope,
            )
            .unwrap(),
        );
        let history = elapsed(started);

        let scratch = Scratch::new();
        let mut runtime = create_with(&scratch, configuration);
        h.observe(&mut runtime, market(configuration, STEP, 1, 1, MID), STEP);
        // Acquisition of 2,000 fills in four full pages, then the decision.
        let mut probe = new_coordinator(&runtime, configuration);
        connect(&h, &mut runtime, &mut probe, STEP);
        let state = runtime.writer().state();
        probe.begin(state.venue_sequence()).unwrap();
        let mut venue = Venue::new(World {
            historical: historical.clone(),
            fills: fill_rows.clone(),
            page: 500,
            ..World::default()
        });
        let mut budget = RequestBudget::new(600, 60_000);
        let mut clock = || START_MS + 10_000;
        let config = *probe.config();
        let started = Instant::now();
        let acquired = acquire(&mut venue, &mut budget, &mut clock, &scope, &[], &config);
        let acquisition = elapsed(started);
        assert_eq!(acquired.as_ref().unwrap().fills.len(), 2_000);
        let started = Instant::now();
        let decision = probe.complete(acquired, state.venue_sequence(), state);
        let decision_time = elapsed(started);
        assert!(matches!(decision, Decision::Submit(_)));

        // A matching candidate committed durably in a newer session, then
        // 64 venue settlements through the journaled writer. Lot 08-C-R2: on
        // a flat account a settlement is never attributable, so each one is
        // retained as a financial obligation (the R2 writer path), and the
        // candidate is committed first (a retained obligation holds it).
        let mut coordinator = new_coordinator(&runtime, configuration);
        connect(&h, &mut runtime, &mut coordinator, STEP);
        let (decision, _) = attempt(&mut coordinator, &runtime, World::default());
        let Decision::Submit(candidate) = decision else {
            panic!("{decision:?}")
        };
        let started = Instant::now();
        let answer = runtime.try_observe(candidate, at(STEP));
        h.drain(&mut runtime);
        let commit = elapsed(started);
        assert_eq!(coordinator.verified(&answer), Stage::Verified);
        let times: Vec<u64> = (0..64).map(|index| START_MS + 1 + index).collect();
        let facts = stream_funding(&mut coordinator, &times, STEP);
        // Writer application only: backpressure from the bounded queue
        // waits for durability outside the timed section.
        let stream_fact = facts
            .into_iter()
            .map(|event| timed_observe(&h, &mut runtime, event))
            .sum::<u128>()
            / 64;
        h.drain(&mut runtime);
        assert_eq!(
            runtime.writer().state().reconciliation().unresolved().len(),
            64
        );
        let mut out = Vec::new();
        let started = Instant::now();
        coordinator.fence(FenceCause::Overflow, at(STEP), &mut out);
        let mut fence = elapsed(started);
        for event in out {
            fence += timed_observe(&h, &mut runtime, event);
        }
        h.drain(&mut runtime);
        let writer_heap = runtime.writer().heap_bytes();
        drop(runtime);
        let started = Instant::now();
        let reopened = reopen_with(&scratch, configuration).unwrap();
        let replay = elapsed(started);
        assert_eq!(reopened.writer().private_session(), Some(id(2)));
        drop(reopened);

        let (queue, inbox) = event_queue(1_024);
        let started = Instant::now();
        for _ in 0..1_024 {
            assert!(queue.offer(Evidence::UserEventDuplicate));
        }
        assert!(!queue.offer(Evidence::UserEventDuplicate));
        while let Inbound::Evidence(_) = inbox.poll() {}
        assert_eq!(inbox.poll(), Inbound::Overflow);
        let queue_frame = elapsed(started) / 1_025;
        println!(
            "c08_account,{sample},{decode_orders},{decode_fills},{decode_funding},{ledger_insert},\
             {ledger_duplicate},{history},{acquisition},{decision_time},{stream_fact},{fence},\
             {commit},{replay},{queue_frame},{writer_heap}"
        );
    }
}

/// Lot 08-C-R2 journal schema evolution (ADR 0020, specification
/// 08-execution-journal section on payload revisions). A version-1 runtime
/// journal written by the Lot 08-C-R1 source, before the payload revision,
/// is kept unchanged in `tests/fixtures/runtime-wal-v1-funding.hex`. It
/// holds a session funding fact recorded as `exact_funding`, which keeps its
/// original meaning: funding applied as written, without attribution. The
/// revised reader replays it to the same accounting, and the original bytes
/// stay a prefix of the file.
#[test]
fn a_pre_revision_journal_replays_with_its_original_semantics() {
    let hex: String = include_str!("../../tests/fixtures/runtime-wal-v1-funding.hex")
        .split_whitespace()
        .collect();
    let original: Vec<u8> = (0..hex.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap())
        .collect();
    let scratch = Scratch::new();
    fs::write(scratch.wal(), &original).unwrap();
    let configuration = config(false);
    let kinds: Vec<Kind> = frames(&scratch, configuration)
        .into_iter()
        .map(|frame| frame.1)
        .collect();
    assert_eq!(
        kinds.iter().filter(|kind| **kind == Kind::Funding).count(),
        1
    );
    let runtime = reopen_with(&scratch, configuration).unwrap();
    let state = runtime.writer().state();
    assert_eq!(state.position().funding().atoms(), -5);
    assert_eq!(
        state
            .position()
            .funding_amount(FundingId::new(START_MS + 100)),
        Some(Funding::from_atoms(-5))
    );
    assert!(state.reconciliation().unresolved().is_empty());
    assert!(state.reconciliation().required().is_empty());
    // Replay rebuilds the timeline from journaled inputs only; the legacy
    // record never feeds it, and restart is a lost-fact boundary.
    assert_eq!(state.attribution().anchor_ms, None);
    assert_eq!(runtime.writer().private_session(), Some(id(1)));
    drop(runtime);
    let after = fs::read(scratch.wal()).unwrap();
    assert!(
        after.starts_with(&original),
        "existing records are never rewritten"
    );
}

/// The payload as the Lot 08-C-R1 reader declared it. A copy of the
/// pre-revision variant list with the same representation.
#[derive(Debug, serde::Deserialize, PartialEq, serde::Serialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum PreRevisionFact {
    ExactFill {
        fill: FillRecord,
    },
    ExactFunding {
        funding: FundingRecord,
    },
    OrderReport {
        client: Option<u128>,
        oid: u64,
        status: Status,
        cumulative: u64,
    },
    CancelRejected {
        client: u128,
        request: u64,
    },
    AmendRejected {
        client: u128,
        request: u64,
    },
    Acknowledged {
        client: u128,
        oid: u64,
    },
    PlaceRejected {
        client: u128,
    },
    PlaceUnknown {
        client: u128,
    },
    AmendAccepted {
        client: u128,
        request: u64,
    },
    AmendUnknown {
        client: u128,
        request: u64,
    },
    CancelUnknown {
        client: u128,
        request: u64,
    },
    Canceled {
        client: u128,
        request: Option<u64>,
        cumulative: u64,
    },
    Fill {
        trade: Trade,
    },
    Funding {
        funding: Cash,
    },
}

/// Revised variants round-trip; an older reader refuses them instead of
/// reinterpreting them; every pre-revision variant reads identically.
#[test]
fn revised_payload_variants_round_trip_and_older_readers_refuse_them() {
    let currency = CurrencyId::new(1).unwrap();
    let fill = mm_engine::Fill {
        execution_id: mm_domain::ExecutionId::new(7),
        order: mm_engine::OrderRef::exchange(mm_domain::ExchangeOrderId::new(99)),
        side: mm_domain::Side::Sell,
        price: Price::from_atoms(100).unwrap(),
        quantity: Quantity::from_atoms(3),
        fee: mm_domain::Fee::from_atoms(1),
        fee_currency: currency,
    };
    let funding = mm_engine::FundingEvent {
        id: FundingId::new(START_MS + 100),
        amount: Funding::from_atoms(-5),
        currency,
    };
    let inputs = [
        Input::VenueFill(mm_engine::attribution::TimedFill {
            fill,
            venue_time_ms: START_MS + 50,
            venue_start_position: mm_domain::SignedQuantity::from_atoms(-12),
        }),
        Input::VenueFunding(mm_engine::attribution::FundingSettlement {
            funding,
            venue_position: mm_domain::SignedQuantity::from_atoms(-15),
        }),
        Input::ForeignActivity {
            venue_time_ms: START_MS + 60,
        },
    ];
    for (input, tag) in inputs
        .into_iter()
        .zip(["venue_fill", "venue_funding", "foreign_activity"])
    {
        let Entry::Fact { fact, .. } = Entry::from_event(RiskEvent::PrivateFact {
            session: id(1),
            input: input.clone(),
        })
        .unwrap() else {
            panic!("a private fact")
        };
        let text = serde_json::to_string(&fact).unwrap();
        assert!(text.starts_with(&format!("{{\"{tag}\":")), "{text}");
        let read: Fact = serde_json::from_str(&text).unwrap();
        assert_eq!(read, fact);
        assert_eq!(read.input(currency).unwrap(), input);
        let refused = serde_json::from_str::<PreRevisionFact>(&text).unwrap_err();
        assert!(refused.to_string().contains("unknown variant"), "{refused}");
    }
    // Every pre-revision representation reads into the revised enum with the
    // same meaning: `exact_funding` stays authoritative funding.
    let legacy = PreRevisionFact::ExactFunding {
        funding: FundingRecord::encode(funding),
    };
    let text = serde_json::to_string(&legacy).unwrap();
    let read: Fact = serde_json::from_str(&text).unwrap();
    assert_eq!(read.input(currency).unwrap(), Input::Funding(funding));
    let legacy = PreRevisionFact::ExactFill {
        fill: FillRecord::from_fill(fill),
    };
    let text = serde_json::to_string(&legacy).unwrap();
    let read: Fact = serde_json::from_str(&text).unwrap();
    assert_eq!(
        read.input(currency).unwrap(),
        Input::Execution(mm_engine::ExecutionEvent::Fill(fill))
    );
    // Fields are not optional: a revised record with a missing field is
    // refused rather than defaulted.
    assert!(
        serde_json::from_str::<Fact>(
            r#"{"venue_funding":{"funding":{"id":1,"amount":-5,"currency":1}}}"#
        )
        .is_err()
    );
}

/// The revised facts are journaled once each, replay identically and keep
/// the retained settlement after restart.
#[test]
fn revised_venue_facts_are_journaled_and_replayed() {
    let h = Harness::new();
    let scratch = Scratch::new();
    let configuration = config(false);
    let mut runtime = create_with(&scratch, configuration);
    h.observe(&mut runtime, market(configuration, STEP, 1, 1, MID), STEP);
    let mut coordinator = new_coordinator(&runtime, configuration);
    let session = connect(&h, &mut runtime, &mut coordinator, STEP).get();
    let currency = CurrencyId::new(1).unwrap();
    let fact = |input| RiskEvent::PrivateFact { session, input };
    let unknown = mm_engine::Fill {
        execution_id: mm_domain::ExecutionId::new(7),
        order: mm_engine::OrderRef::exchange(mm_domain::ExchangeOrderId::new(99)),
        side: mm_domain::Side::Buy,
        price: Price::from_atoms(MID).unwrap(),
        quantity: Quantity::from_atoms(3),
        fee: mm_domain::Fee::from_atoms(1),
        fee_currency: currency,
    };
    let outcomes = [
        h.observe(
            &mut runtime,
            fact(Input::VenueFill(mm_engine::attribution::TimedFill {
                fill: unknown,
                venue_time_ms: START_MS + 50,
                venue_start_position: mm_domain::SignedQuantity::from_atoms(0),
            })),
            STEP,
        ),
        h.observe(
            &mut runtime,
            fact(Input::ForeignActivity {
                venue_time_ms: START_MS + 60,
            }),
            STEP,
        ),
        h.observe(
            &mut runtime,
            fact(Input::VenueFunding(
                mm_engine::attribution::FundingSettlement {
                    funding: mm_engine::FundingEvent {
                        id: FundingId::new(START_MS + 100),
                        amount: Funding::from_atoms(-5),
                        currency,
                    },
                    venue_position: mm_domain::SignedQuantity::from_atoms(3),
                },
            )),
            STEP,
        ),
    ];
    assert!(
        matches!(
            outcomes,
            [
                Some(EventOutcome::Trading(Ok(Outcome::AwaitingAttribution))),
                Some(EventOutcome::Trading(Ok(Outcome::ForeignActivityRecorded))),
                Some(EventOutcome::Trading(Err(_))),
            ]
        ),
        "{outcomes:?}"
    );
    let state = runtime.writer().state();
    assert_eq!(state.reconciliation().unresolved().len(), 2);
    assert_eq!(state.position().funding().atoms(), 0);
    let before = carried(&runtime, runtime.time().get());
    drop(runtime);
    assert_eq!(kinds(&scratch, configuration, Kind::Fill), 1);
    assert_eq!(kinds(&scratch, configuration, Kind::Account), 1);
    assert_eq!(kinds(&scratch, configuration, Kind::Funding), 1);
    let bytes = fs::read(scratch.wal()).unwrap();
    let text = String::from_utf8_lossy(&bytes);
    for tag in [
        "\"venue_fill\":",
        "\"foreign_activity\":",
        "\"venue_funding\":",
    ] {
        assert_eq!(text.matches(tag).count(), 1, "{tag}");
    }
    let runtime = reopen_with(&scratch, configuration).unwrap();
    assert_eq!(carried(&runtime, runtime.time().get()), before);
    let replayed = runtime.writer().state();
    assert_eq!(replayed.reconciliation().unresolved().len(), 2);
    assert!(
        replayed
            .reconciliation()
            .required()
            .contains(mm_engine::ReconciliationReason::FundingUnattributed)
    );
}

const R2_FUNDING_CUTS: [&str; 4] = [
    "funding_admitted",
    "funding_written",
    "funding_synced",
    "funding_durable",
];

/// The settlement every R2 crash image delivers: a flat account, so it is
/// never attributable and is retained as a financial obligation.
fn unattributable(session: NonZeroU64) -> RiskEvent {
    RiskEvent::PrivateFact {
        session,
        input: Input::VenueFunding(mm_engine::attribution::FundingSettlement {
            funding: mm_engine::FundingEvent {
                id: FundingId::new(START_MS + 100),
                amount: Funding::from_atoms(-5),
                currency: CurrencyId::new(1).unwrap(),
            },
            venue_position: mm_domain::SignedQuantity::from_atoms(7),
        }),
    }
}

/// Lot 08-C-R2: runs one checkpoint around the durable commit of an
/// unattributed settlement and parks. The parent terminates the process.
#[test]
#[ignore = "spawned and terminated by the 08-C-R2 checkpoint test"]
fn r2_funding_crash_worker() {
    // The parent test owns the directory: a panic here must not remove it,
    // or the parent's own cleanup would fail while it reports the failure.
    let dir = std::mem::ManuallyDrop::new(Scratch(PathBuf::from(
        std::env::var_os("MM_C08_CRASH_ROOT").unwrap(),
    )));
    let cut = std::env::var("MM_C08_CRASH_CUT").unwrap();
    let configuration = config(false);
    let h = Harness::new();
    let mut runtime = create_with(&dir, configuration);
    h.observe(&mut runtime, market(configuration, STEP, 1, 1, MID), STEP);
    let mut coordinator = new_coordinator(&runtime, configuration);
    let session = connect(&h, &mut runtime, &mut coordinator, STEP);
    let synced = wal_length(&dir);
    let phase = match cut.as_str() {
        "funding_admitted" => Some(PausePhase::BeforeWrite),
        "funding_written" => Some(PausePhase::BeforeSync),
        "funding_synced" => Some(PausePhase::BeforeReply),
        _ => None,
    };
    let mut held = Vec::new();
    match phase {
        Some(phase) => {
            let (entered, release) = runtime.core.journal.pause_at(Kind::Funding, phase);
            runtime
                .try_observe(unattributable(session.get()), at(STEP))
                .unwrap();
            entered.recv_timeout(Duration::from_secs(5)).unwrap();
            held.push(release);
        }
        None => {
            h.observe(&mut runtime, unattributable(session.get()), STEP);
        }
    }
    fs::write(dir.0.join("ready"), format!("{synced}")).unwrap();
    loop {
        std::thread::park();
    }
}

/// Reopens one R2 crash image twice, then delivers the same settlement in
/// a strictly newer session. Returns whether the image held the retention.
fn verify_funding_image(scratch: &Scratch, configuration: RuntimeConfig) -> bool {
    use mm_engine::ReconciliationReason;
    let committed = kinds(scratch, configuration, Kind::Funding);
    assert!(committed <= 1);
    let retained = |runtime: &ExecutionRuntime| {
        let state = runtime.writer().state();
        assert_eq!(
            state
                .position()
                .funding_amount(FundingId::new(START_MS + 100)),
            None,
            "an unattributable settlement is never applied"
        );
        assert_eq!(state.position().funding().atoms(), 0);
        let count = state
            .reconciliation()
            .unresolved()
            .iter()
            .filter(|entry| {
                matches!(
                    entry.event,
                    mm_engine::reconciliation::UnresolvedEvent::VenueFunding(_)
                )
            })
            .count();
        assert_eq!(
            state
                .reconciliation()
                .required()
                .contains(ReconciliationReason::FundingUnattributed),
            count == 1
        );
        count
    };
    let h = Harness::new();
    let runtime = reopen_with(scratch, configuration).unwrap();
    let first = carried(&runtime, runtime.time().get());
    assert_eq!(retained(&runtime), committed);
    assert!(!runtime.core.runtime.activation);
    drop(runtime);
    let mut runtime = reopen_with(scratch, configuration).unwrap();
    assert_eq!(carried(&runtime, runtime.time().get()), first);
    let ns = runtime.time().get() + STEP;
    let mut coordinator = new_coordinator(&runtime, configuration);
    let session = connect(&h, &mut runtime, &mut coordinator, ns);
    assert_eq!(session.get(), id(2));
    // Redelivery in the new session: a duplicate of the retained evidence,
    // or retained now. Exactly one retention either way, never applied.
    h.observe(&mut runtime, unattributable(session.get()), ns);
    assert_eq!(retained(&runtime), 1);
    assert_execution_unavailable(&h, &mut runtime, ns);
    let after = carried(&runtime, runtime.time().get());
    drop(runtime);
    let runtime = reopen_with(scratch, configuration).unwrap();
    assert_eq!(carried(&runtime, runtime.time().get()), after);
    assert_eq!(retained(&runtime), 1);
    committed == 1
}

/// Lot 08-C-R2: process termination before, during and after the durable
/// commit of an unattributed venue settlement. Every image reopens
/// deterministically; the settlement is retained at most once, never
/// applied, and survives a newer-session redelivery exactly once.
#[test]
fn forced_process_termination_around_an_unattributed_settlement() {
    let configuration = config(false);
    for cut in R2_FUNDING_CUTS {
        let scratch = Scratch::new();
        let synced = terminate_worker(&scratch, "r2_funding_crash_worker", cut);
        let image = Scratch::new();
        fs::copy(scratch.wal(), image.wal()).unwrap();
        let committed = verify_funding_image(&image, configuration);
        assert_eq!(committed, cut != "funding_admitted", "{cut}");
        println!("r2_cut={cut} image=process retained_before_restart={committed}");
        if cut == "funding_written" {
            assert!(wal_length(&scratch) > synced);
            let power = Scratch::new();
            let bytes = fs::read(scratch.wal()).unwrap();
            fs::write(power.wal(), &bytes[..usize::try_from(synced).unwrap()]).unwrap();
            let committed = verify_funding_image(&power, configuration);
            assert!(!committed);
            println!(
                "r2_cut={cut} image=power_loss_synchronized_prefix retained_before_restart={committed}"
            );
        }
    }
}
