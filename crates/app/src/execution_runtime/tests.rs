use super::*;
use execution_scenario::{block_time, fixture_actions, fixture_signer, profile};
use mm_engine::Clock;
use std::cell::Cell;
use std::fs;
use std::path::PathBuf;
use std::process::{Command as Process, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

const WALL: u64 = 1_800_000_000_000;
const MID: u64 = 100_000 * Price::SCALE;
const STEP: u64 = 1_000_000_000;

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "mm-runtime-b2-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn wal(&self) -> PathBuf {
        self.0.join("runtime.wal")
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn config(alternate: bool) -> RuntimeConfig {
    let signer = fixture_signer().unwrap();
    let mut config = profile();
    config.identity.signer = signer.address().bytes();
    if alternate {
        config.identity.session = NonZeroU64::new(91).unwrap();
        config.identity.config_digest = [91; 32];
        config.trading.orders.session = SessionId::new(91).unwrap();
        config.risk.max_order_quantity = Quantity::from_atoms(350);
        config.risk.permit_lifetime = Duration::from_secs(2);
        config.queues = [5, 2, 3];
    }
    config
}

fn create(scratch: &Scratch, alternate: bool) -> ExecutionRuntime {
    ExecutionRuntime::create(
        &scratch.wal(),
        config(alternate),
        fixture_actions().unwrap(),
        fixture_signer().unwrap(),
    )
    .unwrap()
}

fn reopen(scratch: &Scratch, alternate: bool) -> ExecutionRuntime {
    ExecutionRuntime::reopen(
        &scratch.wal(),
        config(alternate),
        fixture_actions().unwrap(),
        fixture_signer().unwrap(),
    )
    .unwrap()
}

fn at(nanos: u64) -> MonotonicNanos {
    MonotonicNanos::new(nanos)
}
fn id(value: u64) -> NonZeroU64 {
    NonZeroU64::new(value).unwrap()
}

fn price(value: u64) -> Price {
    Price::from_atoms(value).unwrap()
}

fn market(
    configuration: RuntimeConfig,
    ns: u64,
    generation: u64,
    sequence: u64,
    mid: u64,
) -> RiskEvent {
    let level = |price_atoms| BookLevel {
        price: price(price_atoms),
        quantity: Quantity::from_atoms(500),
        order_count: 7,
    };
    RiskEvent::Market(Arc::new(MarketDataUpdate {
        snapshot: ValidatedBookSnapshot::from_slices(
            configuration.trading.instrument,
            UnixMillis::new(WALL + sequence),
            &[level(mid - 5 * Price::SCALE)],
            &[level(mid + 5 * Price::SCALE)],
        )
        .unwrap(),
        generation: id(generation),
        sequence: id(sequence),
        received_at: at(ns),
    }))
}

struct Harness(tokio::runtime::Runtime);
impl Harness {
    fn new() -> Self {
        Self(
            tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()
                .unwrap(),
        )
    }
    fn wake(&self, runtime: &ExecutionRuntime) {
        let signal = runtime.notification();
        self.0.block_on(async {
            tokio::time::timeout(Duration::from_secs(5), signal.notified())
                .await
                .unwrap();
        });
    }

    fn drain(&self, runtime: &mut ExecutionRuntime) {
        while !runtime.is_durable().unwrap() {
            self.wake(runtime);
        }
    }

    fn observe(
        &self,
        runtime: &mut ExecutionRuntime,
        input: RiskEvent,
        ns: u64,
    ) -> Option<EventOutcome> {
        let outcome = runtime.try_observe(input, at(ns)).unwrap();
        self.drain(runtime);
        outcome
    }

    fn qualify(
        &self,
        runtime: &mut ExecutionRuntime,
        configuration: RuntimeConfig,
        ns: u64,
        session: u64,
        mid: u64,
    ) {
        self.observe(runtime, market(configuration, ns, session, 1, mid), ns);
        self.observe(
            runtime,
            RiskEvent::Private(PrivateObservation {
                session: id(session),
                connected: true,
                observed_at: at(ns),
            }),
            ns,
        );
        self.observe(
            runtime,
            RiskEvent::Account(AccountObservation {
                session: id(session),
                observed_at: at(ns),
                provenance: HistoryProvenance::SimulatedVenue,
                valid: true,
                equity: Pnl::from_atoms(987_654_321),
                available_collateral: Notional::from_atoms(123_456_789).unwrap(),
                margin_used: Notional::from_atoms(1_234).unwrap(),
                mark: Some(price(mid)),
            }),
            ns,
        );
        let venue_sequence = runtime.writer().state().venue_sequence();
        self.observe(
            runtime,
            RiskEvent::PrivateFact {
                session: id(session),
                input: Input::Reconcile(ReconciliationEvidence {
                    venue_sequence,
                    provenance: HistoryProvenance::SimulatedVenue,
                    position: SignedQuantity::from_atoms(0),
                    open_orders: Vec::new(),
                    history: Some(empty_history()),
                }),
            },
            ns,
        );
        assert_eq!(
            self.observe(runtime, RiskEvent::Activate, ns),
            Some(EventOutcome::Observed)
        );
    }

    fn start(&self, runtime: &mut ExecutionRuntime, proposal: Proposal, ns: u64) -> u64 {
        loop {
            match runtime
                .try_propose(proposal, at(ns), WALL, block_time(), WALL + 5_000)
                .unwrap()
            {
                Admission::Started(sequence) => return sequence,
                Admission::IdentityRefillPending => self.drain(runtime),
            }
        }
    }

    fn stage(
        &self,
        runtime: &mut ExecutionRuntime,
        transport: &mut impl SimulationTransport,
        ns: u64,
        expected: ExecutionStage,
    ) {
        loop {
            runtime
                .advance(at(ns), WALL, block_time(), transport)
                .unwrap();
            if runtime.stage() == expected {
                return;
            }
            self.wake(runtime);
        }
    }
}

fn empty_history() -> AccountHistory {
    AccountHistory {
        executions: Vec::new(),
        fundings: Vec::new(),
    }
}

fn place(configuration: RuntimeConfig, generation: u64, mid: u64, side: Side) -> Proposal {
    let limit = match side {
        Side::Buy => mid - 5 * Price::SCALE,
        Side::Sell => mid + 5 * Price::SCALE,
    };
    Proposal::new(
        configuration.trading.instrument,
        Operation::Place {
            generation: id(generation),
            params: OrderParams {
                side,
                price: price(limit),
                quantity: Quantity::from_atoms(230),
            },
        },
    )
}

#[derive(Default)]
struct Transport {
    ready: [bool; 2],
    answer: [Option<(u64, TransportOutcome)>; 2],
    sent: Vec<(Lane, Intent)>,
    auto_answer: bool,
}
impl SimulationTransport for Transport {
    fn ready(&mut self, lane: Lane) -> bool {
        self.ready[lane as usize]
    }

    fn try_submit(&mut self, lane: Lane, submission: Submission) -> Result<(), TransportStopped> {
        assert!(self.ready(lane));
        let intent = submission.intent;
        assert_eq!(submission.approval().client_id().as_u128(), intent.client);
        assert!(submission.signing_digest().is_some());
        self.sent.push((lane, intent));
        if self.auto_answer {
            let client_id = ClientOrderId::from_u128(intent.client);
            let event = if intent.command.is_cancel() {
                ExecutionEvent::CancelConfirmed {
                    client_id,
                    request_id: intent.request.and_then(RequestId::new),
                    cumulative_filled: Quantity::from_atoms(0),
                }
            } else {
                ExecutionEvent::Acknowledged {
                    client_id,
                    exchange_id: ExchangeOrderId::new(submission.sequence()),
                }
            };
            self.answer[lane as usize] =
                Some((submission.sequence(), TransportOutcome::Answer(event)));
        }
        Ok(())
    }

    fn poll_outcome(&mut self, lane: Lane) -> Option<(u64, TransportOutcome)> {
        self.answer[lane as usize].take()
    }
}

#[test]
fn runtime_reuses_configuration_and_replays_nonfixture_financial_inputs() {
    for alternate in [false, true] {
        let scratch = Scratch::new();
        let configuration = config(alternate);
        let ns = STEP;
        let mid = if alternate {
            MID + 500 * Price::SCALE
        } else {
            MID
        };
        let side = if alternate { Side::Sell } else { Side::Buy };
        let h = Harness::new();
        let mut runtime = create(&scratch, alternate);
        h.qualify(&mut runtime, configuration, ns, 1, mid);
        let sequence = h.start(&mut runtime, place(configuration, 1, mid, side), ns);
        let mut transport = Transport {
            ready: [true; 2],
            auto_answer: true,
            ..Transport::default()
        };
        h.stage(&mut runtime, &mut transport, ns, ExecutionStage::Idle);
        h.drain(&mut runtime);
        let intent = transport.sent[0].1;
        assert_eq!(runtime.writer().state().orders().retained(), 1);
        let client_id = ClientOrderId::from_u128(intent.client);
        let execution = Fill {
            execution_id: ExecutionId::new(700),
            order: OrderRef::exchange(ExchangeOrderId::new(sequence)),
            side,
            price: price(mid),
            quantity: Quantity::from_atoms(230),
            fee: Fee::from_atoms(190),
            fee_currency: configuration.trading.currency,
        };
        let funding = FundingEvent {
            id: FundingId::new(9),
            amount: Funding::from_atoms(-81),
            currency: configuration.trading.currency,
        };
        let facts = if alternate {
            [
                Input::Funding(funding),
                Input::Execution(ExecutionEvent::Fill(execution)),
            ]
        } else {
            [
                Input::Execution(ExecutionEvent::Fill(execution)),
                Input::Funding(funding),
            ]
        };
        for input in facts {
            h.observe(
                &mut runtime,
                RiskEvent::PrivateFact {
                    session: id(1),
                    input,
                },
                ns + 1,
            );
        }
        h.observe(
            &mut runtime,
            RiskEvent::Trading(Input::BeginRecovery),
            ns + 2,
        );
        let state = runtime.writer().state();
        let signed_qty = if alternate { -230 } else { 230 };
        let evidence = RestatementEvidence {
            session: configuration.trading.orders.session,
            instrument: configuration.trading.instrument,
            currency: configuration.trading.currency,
            provenance: HistoryProvenance::SimulatedVenue,
            boundary: state.recovery().unwrap(),
            position: SignedQuantity::from_atoms(signed_qty),
            open_orders: Vec::new(),
            history: RestatementHistory {
                opening_position: SignedQuantity::from_atoms(0),
                declared_executions: 1,
                declared_fundings: 1,
                executions: vec![OrderedExecution {
                    sequence: 63,
                    execution: HistoryExecution {
                        execution_id: execution.execution_id,
                        client_id,
                        side,
                        price: execution.price,
                        quantity: execution.quantity,
                        fee: execution.fee,
                        fee_currency: execution.fee_currency,
                    },
                }],
                fundings: vec![funding],
            },
        };
        let result = if alternate {
            let start = runtime
                .try_begin_restatement(
                    RestatementManifest {
                        private_session: id(1),
                        boundary: evidence.boundary,
                        session: evidence.session,
                        instrument: evidence.instrument,
                        currency: evidence.currency,
                        provenance: evidence.provenance,
                        position: evidence.position,
                        opening_position: evidence.history.opening_position,
                        executions: 1,
                        fundings: 1,
                        orders: 0,
                    },
                    at(ns + 3),
                )
                .unwrap();
            assert!(runtime.try_commit_restatement(start, at(ns + 3)).is_err());
            runtime
                .try_append_restatement(
                    start,
                    RestatementChunk::Execution(evidence.history.executions[0]),
                    at(ns + 3),
                )
                .unwrap();
            runtime
                .try_append_restatement(start, RestatementChunk::Funding(funding), at(ns + 3))
                .unwrap();
            h.drain(&mut runtime);
            let result = runtime.try_commit_restatement(start, at(ns + 3)).unwrap();
            h.drain(&mut runtime);
            result
        } else {
            h.observe(
                &mut runtime,
                RiskEvent::PrivateFact {
                    session: id(1),
                    input: Input::Restate(Box::new(evidence)),
                },
                ns + 3,
            )
        };
        assert!(matches!(
            result,
            Some(EventOutcome::Trading(Ok(Outcome::Restated { .. })))
        ));
        h.observe(&mut runtime, RiskEvent::Halt, ns + 4);
        let state = runtime.writer().state();
        let position = (
            state.position().quantity(),
            state.position().funding(),
            state.position().fees(),
        );
        let exposure = state.exposure();
        assert_eq!(position.0.atoms(), signed_qty);
        let mut wrong_profile = configuration;
        wrong_profile.risk.max_order_quantity = Quantity::from_atoms(310);
        drop(runtime);
        assert!(
            ExecutionRuntime::reopen(
                &scratch.wal(),
                wrong_profile,
                fixture_actions().unwrap(),
                fixture_signer().unwrap()
            )
            .is_err()
        );
        let runtime = reopen(&scratch, alternate);
        let state = runtime.writer().state();
        assert_eq!(
            (
                state.position().quantity(),
                state.position().funding(),
                state.position().fees()
            ),
            position
        );
        assert_eq!(state.exposure(), exposure);
        assert!(state.last_restatement().is_some());
        assert!(
            runtime
                .writer()
                .snapshot(runtime.time())
                .reasons
                .contains(mm_engine::risk::RiskReason::ManualHalt)
        );
        assert!(runtime.writer().snapshot(runtime.time()).account.is_none());
        assert!(runtime.writer().verify_replay().is_ok());
    }
}

#[test]
fn writer_invalidates_at_each_asynchronous_boundary() {
    for cut in [
        ExecutionStage::IntentPending,
        ExecutionStage::SigningPending,
        ExecutionStage::HandoffPending,
        ExecutionStage::TransportCapacity,
    ] {
        let scratch = Scratch::new();
        let mut runtime = create(&scratch, false);
        let h = Harness::new();
        h.qualify(&mut runtime, config(false), STEP, 1, MID);
        h.start(&mut runtime, place(config(false), 1, MID, Side::Buy), STEP);
        let mut transport = Transport::default();
        let delayed = if cut == ExecutionStage::SigningPending {
            h.drain(&mut runtime);
            let (send, receive) = std::sync::mpsc::sync_channel(1);
            runtime.stage = driver::Stage::Signing(receive);
            Some(send)
        } else {
            if cut != ExecutionStage::IntentPending {
                h.stage(&mut runtime, &mut transport, STEP, cut);
            }
            None
        };
        assert_eq!(runtime.stage(), cut);
        // Input is applied before the caller waits for the storage/signing worker.
        let result = runtime.try_observe(RiskEvent::Halt, at(STEP + 1)).unwrap();
        assert_eq!(result, Some(EventOutcome::Observed));
        assert!(
            runtime
                .writer()
                .snapshot(at(STEP + 1))
                .reasons
                .contains(mm_engine::risk::RiskReason::ManualHalt)
        );
        transport.ready = [true; 2];
        runtime
            .advance(at(STEP + 1), WALL, block_time(), &mut transport)
            .unwrap();
        assert_eq!(runtime.stage(), ExecutionStage::Idle);
        assert!(
            transport.sent.is_empty(),
            "{cut:?} transported an invalid permit"
        );
        drop(delayed);
        h.drain(&mut runtime);
        drop(runtime);
        let recovered = reopen(&scratch, false);
        let retained = recovered.writer().state().orders().retained();
        println!(
            "async_cut={cut:?} sent={} retained={retained} uncertain={}",
            transport.sent.len(),
            recovered.writer().state().orders().uncertain_orders()
        );
        match cut {
            ExecutionStage::IntentPending | ExecutionStage::SigningPending => {
                assert_eq!(retained, 0)
            }
            _ => {
                assert_eq!(retained, 1);
                assert_eq!(recovered.writer().state().orders().uncertain_orders(), 1);
            }
        }
    }
}

#[test]
fn emergency_uses_protected_lane_with_ordinary_outcome_and_signing_pending() {
    for sign_pending in [false, true] {
        let scratch = Scratch::new();
        let mut runtime = create(&scratch, false);
        let h = Harness::new();
        let configuration = config(false);
        h.qualify(&mut runtime, configuration, STEP, 1, MID);
        let proposal = place(configuration, 1, MID, Side::Buy);
        h.start(&mut runtime, proposal, STEP);
        let mut transport = Transport {
            ready: [true; 2],
            auto_answer: true,
            ..Transport::default()
        };
        h.stage(&mut runtime, &mut transport, STEP, ExecutionStage::Idle);
        h.drain(&mut runtime);
        let client_id = ClientOrderId::from_u128(transport.sent[0].1.client);
        transport.auto_answer = false;
        let ordinary_sequence = h.start(&mut runtime, proposal, STEP);
        let signing = if sign_pending {
            let (send, receive) = std::sync::mpsc::sync_channel(1);
            runtime.stage = driver::Stage::Signing(receive);
            Some(send)
        } else {
            h.stage(&mut runtime, &mut transport, STEP, ExecutionStage::Idle);
            None
        };
        transport.ready[0] = false;
        h.observe(&mut runtime, RiskEvent::Halt, STEP + 1);
        runtime.try_revoke_market(at(STEP + 1)).unwrap();
        h.drain(&mut runtime);
        if !sign_pending {
            runtime
                .try_timeout(ordinary_sequence, at(STEP + 1))
                .unwrap();
        }
        h.drain(&mut runtime);
        let emergency = Proposal::new(
            configuration.trading.instrument,
            Operation::EmergencyCancel { client_id },
        );
        transport.auto_answer = true;
        transport.ready[1] = false;
        h.start(&mut runtime, emergency, STEP + 1);
        h.stage(
            &mut runtime,
            &mut transport,
            STEP + 1,
            ExecutionStage::TransportCapacity,
        );
        runtime.try_revoke_market(at(STEP + 1)).unwrap();
        assert_eq!(runtime.stage(), ExecutionStage::TransportCapacity);
        transport.ready[1] = true;
        h.stage(&mut runtime, &mut transport, STEP + 1, ExecutionStage::Idle);
        h.drain(&mut runtime);
        let (lane, intent) = transport.sent.last().copied().unwrap();
        assert_eq!(lane, Lane::Emergency);
        assert!(intent.request.unwrap() > u64::MAX - 8);
        let emergency_cursor = runtime.writer().execution_identity_cursors().0.emergency;
        drop(signing);
        drop(runtime);
        let recovery = reopen(&scratch, false);
        assert_eq!(
            recovery.writer().execution_identity_cursors().0.emergency,
            emergency_cursor
        );
        assert_eq!(
            recovery.writer().state().orders().uncertain_orders(),
            usize::from(!sign_pending)
        );
    }
}

#[derive(Clone, Copy)]
struct Virtual<'a>(&'a Cell<u64>);
impl Clock for Virtual<'_> {
    fn now(&self) -> MonotonicNanos {
        at(self.0.get())
    }
}

#[test]
fn restart_burns_ranges_and_rebases_monotonic_time() {
    let scratch = Scratch::new();
    let h = Harness::new();
    let mut runtime = create(&scratch, false);
    h.qualify(&mut runtime, config(false), STEP, 1, MID);
    h.start(&mut runtime, place(config(false), 1, MID, Side::Sell), STEP);
    let burned_through = runtime.core.runtime.identities.client.unwrap();
    let original_nonce = runtime.core.runtime.nonce;
    h.drain(&mut runtime);
    drop(runtime);
    for _ in 0..2 {
        let runtime = reopen(&scratch, false);
        assert_eq!(
            runtime.writer().execution_identity_cursors().0.client,
            Some(burned_through + 1)
        );
        assert_eq!(runtime.writer().state().orders().retained(), 0);
        assert_eq!(runtime.core.runtime.nonce, original_nonce);
        assert_eq!(runtime.time(), at(STEP));
        assert!(runtime.writer().snapshot(runtime.time()).account.is_none());
        assert!(!runtime.core.runtime.activation);
        let time = Cell::new(45 * STEP);
        let clock = ClockDomain::bind(Virtual(&time), runtime.time());
        assert_eq!(clock.now(), at(STEP));
        time.set(45 * STEP + 15);
        assert_eq!(clock.now(), at(STEP + 15));
    }
}

#[test]
#[ignore = "spawned and terminated by the identity crash test"]
fn identity_crash_worker() {
    let dir = Scratch(PathBuf::from(std::env::var_os("MM_B2_CRASH_ROOT").unwrap()));
    let cut = std::env::var("MM_B2_CRASH_CUT").unwrap();
    let h = Harness::new();
    let mut runtime = create(&dir, false);
    h.qualify(&mut runtime, config(false), STEP, 1, MID);
    let proposal = place(config(false), 1, MID, Side::Buy);
    let mut exposed = 0;
    if cut != "before_range" {
        assert_eq!(
            runtime
                .try_propose(proposal, at(STEP), WALL, block_time(), WALL + 5_000)
                .unwrap(),
            Admission::IdentityRefillPending,
        );
        h.drain(&mut runtime);
        match cut.as_str() {
            "torn_range" => {
                drop(runtime);
                let file = fs::OpenOptions::new().write(true).open(dir.wal()).unwrap();
                file.set_len(file.metadata().unwrap().len() - 1).unwrap();
                file.sync_all().unwrap();
            }
            "range_durable" => {}
            "allocated_before_intent" => {
                let command = Command::exact(proposal, config(false).trading.instrument).unwrap();
                exposed = runtime
                    .core
                    .runtime
                    .derive_intent(command, WALL)
                    .unwrap()
                    .0
                    .client;
            }
            "intent_durable" | "handoff_durable" => {
                h.start(&mut runtime, proposal, STEP);
                exposed = runtime.core.runtime.prepared.as_ref().unwrap().1.client;
                if cut == "handoff_durable" {
                    h.stage(
                        &mut runtime,
                        &mut Transport::default(),
                        STEP,
                        ExecutionStage::TransportCapacity,
                    );
                }
                h.drain(&mut runtime);
            }
            _ => panic!("unknown crash cut"),
        }
    }
    fs::write(dir.0.join("ready"), exposed.to_string()).unwrap();
    loop {
        std::thread::park();
    }
}

#[test]
fn forced_process_termination_preserves_identity_ranges() {
    for cut in [
        "before_range",
        "torn_range",
        "range_durable",
        "allocated_before_intent",
        "intent_durable",
        "handoff_durable",
    ] {
        let scratch = Scratch::new();
        let mut worker = Process::new(std::env::current_exe().unwrap())
            .args([
                "execution_runtime::runtime_tests::identity_crash_worker",
                "--exact",
                "--ignored",
                "--nocapture",
            ])
            .env("MM_B2_CRASH_ROOT", &scratch.0)
            .env("MM_B2_CRASH_CUT", cut)
            .stdin(Stdio::null())
            .spawn()
            .unwrap();
        let ready = scratch.0.join("ready");
        let deadline = Instant::now() + Duration::from_secs(8);
        let exposed = loop {
            if let Ok(value) = fs::read_to_string(&ready)
                && let Ok(exposed) = value.parse::<u128>()
            {
                break exposed;
            }
            if worker.try_wait().unwrap().is_some() || Instant::now() >= deadline {
                let _ = worker.kill();
                let _ = worker.wait();
                panic!("identity worker exited or deadline expired at {cut}");
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        worker.kill().unwrap();
        assert!(!worker.wait().unwrap().success());
        if cut == "torn_range" {
            let error = ExecutionRuntime::reopen(
                &scratch.wal(),
                config(false),
                fixture_actions().unwrap(),
                fixture_signer().unwrap(),
            )
            .err()
            .unwrap();
            assert!(matches!(error, Error::Journal(JournalError::Incomplete(_))));
            println!("identity_cut={cut} refused=1");
            continue;
        }
        for restart in 0..2 {
            let runtime = reopen(&scratch, false);
            let next = runtime
                .writer()
                .execution_identity_cursors()
                .0
                .client
                .unwrap();
            let uncertain = runtime.writer().state().orders().uncertain_orders();
            assert_eq!(next, if cut == "before_range" { 1 } else { 65 });
            assert_eq!(uncertain, usize::from(cut == "handoff_durable"));
            if exposed != 0 {
                assert!(next > ClientOrderId::from_u128(exposed).counter());
            }
            println!(
                "identity_cut={cut} restart={restart} exposed={exposed} next={next} uncertain={uncertain}"
            );
        }
    }
}

#[test]
#[ignore = "release evidence workload, run in independent processes"]
fn runtime_latency_probe() {
    protected_transport_acknowledges_emergency_with_ordinary_worker_blocked();
    writer_observes_and_queues_emergency_while_storage_is_stalled();
    let h = Harness::new();
    for sample in 0..20 {
        let scratch = Scratch::new();
        let mut runtime = create(&scratch, false);
        let configuration = config(false);
        h.qualify(&mut runtime, configuration, STEP, 1, MID);
        let proposal = place(configuration, 1, MID, Side::Buy);
        let started = Instant::now();
        assert_eq!(
            runtime
                .try_propose(proposal, at(STEP), WALL, block_time(), WALL + 5_000)
                .unwrap(),
            Admission::IdentityRefillPending
        );
        h.drain(&mut runtime);
        let refill = started.elapsed().as_nanos();
        let started = Instant::now();
        let Admission::Started(_) = runtime
            .try_propose(proposal, at(STEP), WALL, block_time(), WALL + 5_000)
            .unwrap()
        else {
            panic!()
        };
        let allocate = started.elapsed().as_nanos();
        assert_eq!(runtime.stage(), ExecutionStage::IntentPending);
        let started = Instant::now();
        runtime.try_observe(RiskEvent::Timer, at(STEP)).unwrap();
        let writer = started.elapsed().as_nanos();
        let mut transport = Transport {
            ready: [true; 2],
            auto_answer: true,
            ..Transport::default()
        };
        let started = Instant::now();
        h.stage(&mut runtime, &mut transport, STEP, ExecutionStage::Idle);
        let transition = started.elapsed().as_nanos();
        let started = Instant::now();
        h.drain(&mut runtime);
        let ack = started.elapsed().as_nanos();
        let client_id = ClientOrderId::from_u128(transport.sent[0].1.client);
        transport.ready[0] = false;
        h.observe(&mut runtime, RiskEvent::Halt, STEP + 1);
        let started = Instant::now();
        h.start(
            &mut runtime,
            Proposal::new(
                configuration.trading.instrument,
                Operation::EmergencyCancel { client_id },
            ),
            STEP + 1,
        );
        let emergency_schedule = started.elapsed().as_nanos();
        h.stage(&mut runtime, &mut transport, STEP + 1, ExecutionStage::Idle);
        h.drain(&mut runtime);
        let emergency_ack = started.elapsed().as_nanos();
        let writer_heap = runtime.writer().heap_bytes();
        let runtime_inline = std::mem::size_of::<ExecutionRuntime>();
        drop(runtime);
        let started = Instant::now();
        let reopened = reopen(&scratch, false);
        let replay = started.elapsed().as_nanos();
        assert!(reopened.writer().verify_replay().is_ok());
        println!(
            "runtime_latency,{sample},{refill},{allocate},{writer},{transition},{ack},{emergency_schedule},{emergency_ack},{replay},{writer_heap},{runtime_inline}"
        );
    }
}

#[test]
fn protected_transport_acknowledges_emergency_with_ordinary_worker_blocked() {
    let scratch = Scratch::new();
    let mut runtime = create(&scratch, false);
    let h = Harness::new();
    let configuration = config(false);
    h.qualify(&mut runtime, configuration, STEP, 1, MID);
    let proposal = place(configuration, 1, MID, Side::Buy);
    let (release, stalled) = std::sync::mpsc::sync_channel::<()>(0);
    let mut first = true;
    let mut transport = SimulatedWorkers::start(
        runtime.notification(),
        move |submission| {
            if std::mem::replace(&mut first, false) {
                TransportOutcome::Answer(ExecutionEvent::Acknowledged {
                    client_id: submission.approval().client_id(),
                    exchange_id: ExchangeOrderId::new(submission.sequence()),
                })
            } else {
                // Timeout bounds cleanup if the test panics before releasing.
                let _ = stalled.recv_timeout(Duration::from_secs(8));
                TransportOutcome::Unknown
            }
        },
        |submission| {
            TransportOutcome::Answer(ExecutionEvent::CancelConfirmed {
                client_id: submission.approval().client_id(),
                request_id: submission.approval().request_id(),
                cumulative_filled: Quantity::from_atoms(0),
            })
        },
    )
    .unwrap();
    let sequence = h.start(&mut runtime, proposal, STEP);
    h.stage(&mut runtime, &mut transport, STEP, ExecutionStage::Idle);
    loop {
        runtime
            .advance(at(STEP), WALL, block_time(), &mut transport)
            .unwrap();
        if runtime.core.runtime.cut(sequence).is_err() {
            break;
        }
        h.wake(&runtime);
    }
    let client_id = runtime
        .writer()
        .state()
        .orders()
        .orders()
        .next()
        .unwrap()
        .1
        .client_id();
    h.start(&mut runtime, proposal, STEP);
    h.stage(&mut runtime, &mut transport, STEP, ExecutionStage::Idle);
    h.observe(&mut runtime, RiskEvent::Halt, STEP + 1);
    let proposal = Proposal::new(
        configuration.trading.instrument,
        Operation::EmergencyCancel { client_id },
    );
    let sequence = h.start(&mut runtime, proposal, STEP + 1);
    let started = Instant::now();
    loop {
        runtime
            .advance(at(STEP + 1), WALL, block_time(), &mut transport)
            .unwrap();
        if runtime.stage() == ExecutionStage::Idle && runtime.core.runtime.cut(sequence).is_err() {
            break;
        }
        h.wake(&runtime);
    }
    assert!(runtime.core.runtime.inflight[0].is_some());
    assert!(runtime.core.runtime.inflight[1].is_none());
    assert!(!transport.ready(Lane::Ordinary));
    assert!(transport.ready(Lane::Emergency));
    assert_eq!(runtime.writer().state().orders().retained(), 1);
    println!(
        "protected_ack_ns={} ordinary_blocked=1",
        started.elapsed().as_nanos()
    );
    release.send(()).unwrap();
}

#[test]
fn writer_observes_and_queues_emergency_while_storage_is_stalled() {
    let scratch = Scratch::new();
    let mut runtime = create(&scratch, false);
    let h = Harness::new();
    let configuration = config(false);
    h.qualify(&mut runtime, configuration, STEP, 1, MID);
    let proposal = place(configuration, 1, MID, Side::Buy);
    let mut transport = Transport {
        ready: [true; 2],
        auto_answer: true,
        ..Transport::default()
    };
    h.start(&mut runtime, proposal, STEP);
    h.stage(&mut runtime, &mut transport, STEP, ExecutionStage::Idle);
    h.drain(&mut runtime);
    let client_id = ClientOrderId::from_u128(transport.sent[0].1.client);
    let (entered, release) = runtime.core.journal.pause_next(Kind::Intent);
    h.start(&mut runtime, proposal, STEP);
    entered.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(!runtime.is_durable().unwrap());

    let mark = price(MID + Price::SCALE);
    let started = Instant::now();
    assert_eq!(
        runtime
            .try_observe(
                RiskEvent::Account(AccountObservation {
                    session: id(1),
                    observed_at: at(STEP + 1),
                    provenance: HistoryProvenance::SimulatedVenue,
                    valid: true,
                    equity: Pnl::from_atoms(700),
                    available_collateral: Notional::ZERO,
                    margin_used: Notional::ZERO,
                    mark: Some(mark),
                }),
                at(STEP + 1)
            )
            .unwrap(),
        Some(EventOutcome::Observed)
    );
    assert_eq!(
        runtime
            .writer()
            .snapshot(at(STEP + 1))
            .account
            .unwrap()
            .mark,
        Some(mark)
    );
    let event_ns = started.elapsed().as_nanos();
    runtime.try_observe(RiskEvent::Halt, at(STEP + 1)).unwrap();
    let emergency = Proposal::new(
        configuration.trading.instrument,
        Operation::EmergencyCancel { client_id },
    );
    assert_eq!(
        runtime
            .try_propose(emergency, at(STEP + 1), WALL, block_time(), WALL + 5_000)
            .unwrap(),
        Admission::IdentityRefillPending
    );
    assert_eq!(runtime.stage(), ExecutionStage::Idle);
    assert!(!runtime.is_durable().unwrap());
    assert_eq!(transport.sent.len(), 1);
    release.send(()).unwrap();
    let started = Instant::now();
    h.start(&mut runtime, emergency, STEP + 1);
    h.stage(&mut runtime, &mut transport, STEP + 1, ExecutionStage::Idle);
    h.drain(&mut runtime);
    assert_eq!(transport.sent.len(), 2);
    assert_eq!(transport.sent[1].0, Lane::Emergency);
    assert_eq!(runtime.writer().state().orders().retained(), 0);
    println!(
        "writer_with_storage_stalled_ns={event_ns} emergency_after_storage_release_ns={}",
        started.elapsed().as_nanos()
    );
}

#[path = "account_tests.rs"]
mod account;
#[path = "recovery_tests.rs"]
mod recovery;
