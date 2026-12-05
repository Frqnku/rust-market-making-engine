// Lot 08-B3 audit probes as rerun on the Lot 08-B4 source. Appended to a
// scratch copy of crates/app/src/execution_runtime/tests.rs by
// ../../08-b4-recovery-emergency-capacity/probes/run_probes.py. They are not
// part of the product test suite. Each probe prints `b3_probe` lines.
//
// Identical to ../../08-b3-final-qualification/probes/b3_probes.rs except
// P3 and P4a. Both encoded Lot 08-B3 behaviour that Lot 08-B4 removes:
// - P3 needs a record that the worker refuses after enqueue. B4 refuses it at
//   admission with `Quota(Ordinary)` and assigns no ordinal. The B4 variant
//   records that refusal and checks that later records stay contiguous.
// - P4a activated a restarted runtime whose durable halt B3 did not restore
//   as a latch. B4 restores it, so activation is refused. The B4 variant
//   records halt durability states for the durable and lost images.

fn b3_soft_wake(runtime: &ExecutionRuntime, h: &Harness, limit: Duration) {
    let signal = runtime.notification();
    h.0.block_on(async {
        let _ = tokio::time::timeout(limit, signal.notified()).await;
    });
}

fn b3_tolerated<T: std::fmt::Debug>(result: &Result<T, Error>) -> bool {
    matches!(
        result,
        Ok(_) | Err(Error::Journal(JournalError::Backpressure(_))) | Err(Error::Risk(_))
    )
}

/// P1: with the WAL worker stalled inside each record kind, no writer
/// method waits for storage. A blocking call would last until the 8 s pause.
#[test]
fn b3_probe_writer_never_waits_for_a_stalled_append() {
    for kind in [
        Kind::IdentityRange,
        Kind::Intent,
        Kind::Handoff,
        Kind::Response,
        Kind::Input,
        Kind::Account,
        Kind::Halt,
    ] {
        let scratch = Scratch::new();
        let mut runtime = create(&scratch, false);
        let h = Harness::new();
        let configuration = config(false);
        h.qualify(&mut runtime, configuration, STEP, 1, MID);
        let mut transport = Transport {
            ready: [true; 2],
            auto_answer: true,
            ..Transport::default()
        };
        let mut longest = Duration::ZERO;
        let mut calls = 0u32;
        macro_rules! timed {
            ($call:expr) => {{
                let started = Instant::now();
                let result = $call;
                longest = longest.max(started.elapsed());
                calls += 1;
                result
            }};
        }
        let (entered, release) = runtime.core.journal.pause_next(kind);
        let proposal = place(configuration, 1, MID, Side::Buy);
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut started = false;
        loop {
            match kind {
                Kind::Input => {
                    let _ = timed!(runtime.try_observe(market(configuration, STEP, 1, 2, MID), at(STEP)));
                }
                Kind::Account => {
                    let _ = timed!(runtime.try_observe(
                        RiskEvent::Account(AccountObservation {
                            session: id(1),
                            observed_at: at(STEP),
                            provenance: HistoryProvenance::SimulatedVenue,
                            valid: true,
                            equity: Pnl::from_atoms(700),
                            available_collateral: Notional::from_atoms(123_456_789).unwrap(),
                            margin_used: Notional::ZERO,
                            mark: Some(price(MID)),
                        }),
                        at(STEP)
                    ));
                }
                Kind::Halt => {
                    let _ = timed!(runtime.try_observe(RiskEvent::Halt, at(STEP)));
                }
                _ if !started => {
                    if let Admission::Started(_) = timed!(runtime.try_propose(
                        proposal,
                        at(STEP),
                        WALL,
                        block_time(),
                        WALL + 5_000
                    ))
                    .unwrap()
                    {
                        started = true;
                    }
                }
                _ => timed!(runtime.advance(at(STEP), WALL, block_time(), &mut transport)).unwrap(),
            }
            if entered.try_recv().is_ok() {
                break;
            }
            assert!(Instant::now() < deadline, "{kind:?} never reached the worker");
            b3_soft_wake(&runtime, &h, Duration::from_millis(20));
        }
        // The worker is now inside the paused append. Exercise the writer.
        let results = [
            b3_tolerated(&timed!(runtime.try_observe(RiskEvent::Timer, at(STEP)))),
            b3_tolerated(&timed!(runtime.is_durable())),
            b3_tolerated(&timed!(runtime.advance(at(STEP), WALL, block_time(), &mut transport))),
            b3_tolerated(&timed!(runtime.try_observe(market(configuration, STEP, 1, 3, MID), at(STEP)))),
            b3_tolerated(&timed!(runtime.try_propose(
                Proposal::new(
                    configuration.trading.instrument,
                    Operation::EmergencyCancel {
                        client_id: ClientOrderId::from_u128(1),
                    },
                ),
                at(STEP),
                WALL,
                block_time(),
                WALL + 5_000,
            ))),
            b3_tolerated(&timed!(runtime.try_observe(RiskEvent::Halt, at(STEP)))),
        ];
        let stage = runtime.stage();
        let durable = runtime.is_durable().unwrap();
        release.send(()).unwrap();
        let settle = Instant::now() + Duration::from_secs(5);
        while !runtime.is_durable().unwrap() {
            assert!(Instant::now() < settle);
            b3_soft_wake(&runtime, &h, Duration::from_millis(50));
        }
        drop(runtime);
        let recovered = reopen(&scratch, false);
        assert!(recovered.writer().verify_replay().is_ok());
        assert!(!durable, "{kind:?}: acknowledgement unexpectedly complete during stall");
        assert!(results.iter().all(|ok| *ok), "{kind:?}: {results:?}");
        assert!(
            longest < Duration::from_millis(500),
            "{kind:?}: writer call lasted {longest:?}"
        );
        println!(
            "b3_probe=writer_stall kind={kind:?} calls={calls} longest_ns={} stage_during_stall={stage:?} reopened=1",
            longest.as_nanos()
        );
    }
}

fn b3_quota_prefix(
    scratch: &Scratch,
    configuration: RuntimeConfig,
    h: &Harness,
) -> (ExecutionRuntime, Transport, ClientOrderId) {
    let mut runtime = ExecutionRuntime::create(
        &scratch.wal(),
        configuration,
        fixture_actions().unwrap(),
        fixture_signer().unwrap(),
    )
    .unwrap();
    h.qualify(&mut runtime, configuration, STEP, 1, MID);
    let mut transport = Transport {
        ready: [true; 2],
        auto_answer: true,
        ..Transport::default()
    };
    h.start(&mut runtime, place(configuration, 1, MID, Side::Buy), STEP);
    h.stage(&mut runtime, &mut transport, STEP, ExecutionStage::Idle);
    h.drain(&mut runtime);
    let client_id = ClientOrderId::from_u128(transport.sent[0].1.client);
    assert_eq!(runtime.writer().state().orders().retained(), 1);
    (runtime, transport, client_id)
}

fn b3_quota_configuration() -> RuntimeConfig {
    let mut configuration = config(false);
    configuration.storage.ordinary_bytes = 24 * 1024;
    configuration
}

// The same WAL quota with a risk fact segment large enough that the WAL
// byte quota, not the in-memory risk journal, is the first limit reached.
fn b3_wal_quota_configuration() -> RuntimeConfig {
    let mut configuration = b3_quota_configuration();
    configuration.journal.facts = 4_096;
    configuration
}

// Windows denies reads of the locked WAL. Crash images are the file prefix
// taken from its length before the cut, copied after the owner releases it.
fn b3_crash_image(original: &Scratch, image: &Scratch, length: u64) {
    let bytes = fs::read(original.wal()).unwrap();
    fs::write(image.wal(), &bytes[..usize::try_from(length).unwrap()]).unwrap();
}

/// P2: exhaust the ordinary WAL byte quota with public observations, then
/// try the control-lane halt and the protected emergency cancellation.
#[test]
fn b3_probe_ordinary_quota_exhaustion_and_protected_lanes() {
    let scratch = Scratch::new();
    let configuration = b3_quota_configuration();
    let h = Harness::new();
    let (mut runtime, mut transport, client_id) = b3_quota_prefix(&scratch, configuration, &h);
    let mut accepted = 0u64;
    let refusal = 'fill: loop {
        match runtime.try_observe(market(configuration, STEP, 1, 2 + accepted, MID), at(STEP)) {
            Ok(_) => accepted += 1,
            Err(error) => break 'fill format!("offer:{error:?}"),
        }
        loop {
            match runtime.is_durable() {
                Ok(true) => break,
                Ok(false) => b3_soft_wake(&runtime, &h, Duration::from_millis(50)),
                Err(error) => break 'fill format!("receipt:{error:?}"),
            }
        }
        assert!(accepted < 10_000);
    };
    let halt = runtime.try_observe(RiskEvent::Halt, at(STEP + 1));
    let halted = runtime
        .writer()
        .snapshot(at(STEP + 1))
        .reasons
        .contains(mm_engine::risk::RiskReason::ManualHalt);
    let emergency = runtime.try_propose(
        Proposal::new(
            configuration.trading.instrument,
            Operation::EmergencyCancel { client_id },
        ),
        at(STEP + 1),
        WALL,
        block_time(),
        WALL + 5_000,
    );
    let mut emergency_sent = 0;
    if let Ok(admission) = &emergency {
        let mut admission = *admission;
        for _ in 0..50 {
            if let Admission::Started(_) = admission {
                break;
            }
            b3_soft_wake(&runtime, &h, Duration::from_millis(50));
            admission = runtime
                .try_propose(
                    Proposal::new(
                        configuration.trading.instrument,
                        Operation::EmergencyCancel { client_id },
                    ),
                    at(STEP + 1),
                    WALL,
                    block_time(),
                    WALL + 5_000,
                )
                .unwrap();
        }
        for _ in 0..50 {
            if runtime
                .advance(at(STEP + 1), WALL, block_time(), &mut transport)
                .is_err()
                || runtime.stage() == ExecutionStage::Idle
            {
                break;
            }
            b3_soft_wake(&runtime, &h, Duration::from_millis(50));
        }
        emergency_sent = transport
            .sent
            .iter()
            .filter(|(lane, _)| *lane == Lane::Emergency)
            .count();
    }
    drop(runtime);
    let reopened = ExecutionRuntime::reopen(
        &scratch.wal(),
        configuration,
        fixture_actions().unwrap(),
        fixture_signer().unwrap(),
    );
    println!(
        "b3_probe=ordinary_quota accepted_market_records={accepted} refusal={refusal} control_halt={:?} manual_halt_latched={halted} emergency_admission={:?} emergency_sent={emergency_sent} reopen={:?}",
        halt.map(|_| ()).map_err(|error| format!("{error:?}")),
        emergency.map_err(|error| format!("{error:?}")),
        reopened.map(|_| ()).map_err(|error| format!("{error:?}")),
    );
}

/// P3 (B4): the record that exceeds the ordinary quota is refused at
/// admission. No ordinal is assigned, so later records cannot shift.
#[test]
fn b3_probe_refused_append_shifts_later_ordinals() {
    let configuration = b3_wal_quota_configuration();
    let h = Harness::new();
    let scratch = Scratch::new();
    let (mut runtime, mut transport, _) = b3_quota_prefix(&scratch, configuration, &h);
    let mut fits = 0u64;
    let overflow = loop {
        match runtime.try_observe(market(configuration, STEP, 1, 2 + fits, MID), at(STEP)) {
            Ok(_) => {
                fits += 1;
                h.drain(&mut runtime);
            }
            Err(error) => break format!("{error:?}"),
        }
        assert!(fits < 10_000);
    };
    let next_ordinal = runtime.core.sequence + 1;
    let admission = runtime
        .try_propose(
            place(configuration, 1, MID, Side::Sell),
            at(STEP),
            WALL + 1,
            block_time(),
            WALL + 5_000,
        )
        .map_err(|error| format!("{error:?}"));
    runtime.try_observe(RiskEvent::Halt, at(STEP)).unwrap();
    runtime
        .advance(at(STEP), WALL + 1, block_time(), &mut transport)
        .unwrap();
    let last_assigned = runtime.core.sequence;
    let mut receipt = Ok(true);
    for _ in 0..100 {
        receipt = runtime.is_durable();
        if !matches!(receipt, Ok(false)) {
            break;
        }
        b3_soft_wake(&runtime, &h, Duration::from_millis(50));
    }
    drop(runtime);
    let frames = b3_frames(&scratch.wal(), configuration);
    let written = frames.last().map_or(0, |(sequence, ..)| *sequence);
    let tail: Vec<_> = frames
        .iter()
        .filter(|(sequence, ..)| *sequence >= next_ordinal)
        .map(|(sequence, kind, _)| (*sequence, *kind))
        .collect();
    let reopened = ExecutionRuntime::reopen(
        &scratch.wal(),
        configuration,
        fixture_actions().unwrap(),
        fixture_signer().unwrap(),
    );
    println!(
        "b3_probe=ordinal_shift fitting_records={fits} overflow_admission={overflow} next_ordinal={next_ordinal} admission={admission:?} writer_last_ordinal={last_assigned} disk_last_ordinal={written} disk_tail={tail:?} first_receipt={receipt:?} runtime_reopen={:?}",
        reopened.map(|_| ()).map_err(|error| format!("{error:?}")),
    );
}

/// P4a (B4): halt durability states. The halt is applied before its record
/// is synchronized and reported durable only after its receipt. A durable
/// halt survives restart as a latch; an unsynchronized one is lost and the
/// restarted runtime is held until fresh qualification and activation.
#[test]
fn b3_probe_lost_halt_suffix() {
    use mm_engine::risk::RiskReason;

    let original = Scratch::new();
    let crash_image = Scratch::new();
    let configuration = config(false);
    let h = Harness::new();
    let mut runtime = create(&original, false);
    h.qualify(&mut runtime, configuration, STEP, 1, MID);
    let prefix = fs::metadata(original.wal()).unwrap().len();
    let (entered, release) = runtime.core.journal.pause_next(Kind::Halt);
    let requested = runtime.try_halt(at(2 * STEP)).unwrap();
    entered.recv_timeout(Duration::from_secs(5)).unwrap();
    let before_sync = runtime.halt_status();
    let live_latch = runtime
        .writer()
        .snapshot(at(2 * STEP))
        .reasons
        .contains(RiskReason::ManualHalt);
    let activation_while_pending = runtime
        .try_observe(RiskEvent::Activate, at(2 * STEP))
        .map_err(|error| format!("{error:?}"));
    assert_eq!(fs::metadata(original.wal()).unwrap().len(), prefix);
    release.send(()).unwrap();
    h.drain(&mut runtime);
    let confirmed = runtime.halt_status();
    drop(runtime);
    b3_crash_image(&original, &crash_image, prefix);
    let mut durable = reopen(&original, false);
    let durable_status = durable.halt_status();
    let durable_latch = durable
        .writer()
        .snapshot(at(2 * STEP))
        .reasons
        .contains(RiskReason::ManualHalt);
    h.qualify_without_activation(&mut durable, configuration, 3 * STEP, 2, MID);
    let durable_activate = durable
        .try_observe(RiskEvent::Activate, at(3 * STEP))
        .map_err(|error| format!("{error:?}"));
    let mut lost = reopen(&crash_image, false);
    let lost_status = lost.halt_status();
    let lost_latch = lost
        .writer()
        .snapshot(at(STEP))
        .reasons
        .contains(RiskReason::ManualHalt);
    let early = h.observe(&mut lost, RiskEvent::Activate, STEP);
    h.qualify_without_activation(&mut lost, configuration, 2 * STEP, 2, MID);
    let late = h.observe(&mut lost, RiskEvent::Activate, 2 * STEP);
    println!(
        "b3_probe=lost_halt requested={requested:?} status_before_sync={before_sync:?} live_latch={live_latch} activation_while_pending={activation_while_pending:?} confirmed={confirmed:?} durable_status={durable_status:?} durable_latch={durable_latch} durable_activate_after_qualification={durable_activate:?} lost_status={lost_status:?} lost_latch={lost_latch} activation_before_qualification={early:?} activation_after_qualification={late:?}"
    );
}

/// P4b: a fill accepted by the writer but not yet synchronized is absent
/// after a crash. Fresh venue evidence that contains the fill must prevent
/// activation until the accounting is restated.
#[test]
fn b3_probe_lost_fill_suffix() {
    let original = Scratch::new();
    let crash_image = Scratch::new();
    let configuration = config(false);
    let h = Harness::new();
    let mut runtime = create(&original, false);
    h.qualify(&mut runtime, configuration, STEP, 1, MID);
    let mut transport = Transport {
        ready: [true; 2],
        auto_answer: true,
        ..Transport::default()
    };
    h.start(&mut runtime, place(configuration, 1, MID, Side::Buy), STEP);
    h.stage(&mut runtime, &mut transport, STEP, ExecutionStage::Idle);
    h.drain(&mut runtime);
    let order = runtime.writer().state().orders().orders().next().unwrap().1;
    let client_id = order.client_id();
    let exchange_id = order.exchange_id().unwrap();
    let limit = price(MID - 5 * Price::SCALE);
    let fill = Fill {
        execution_id: ExecutionId::new(77),
        order: OrderRef::both(client_id, exchange_id),
        side: Side::Buy,
        price: limit,
        quantity: Quantity::from_atoms(230),
        fee: Fee::from_atoms(0),
        fee_currency: configuration.trading.currency,
    };
    let prefix = fs::metadata(original.wal()).unwrap().len();
    let (entered, release) = runtime.core.journal.pause_next(Kind::Fill);
    runtime
        .try_observe(
            RiskEvent::PrivateFact {
                session: id(1),
                input: Input::Execution(ExecutionEvent::Fill(fill)),
            },
            at(STEP + 1),
        )
        .unwrap();
    entered.recv_timeout(Duration::from_secs(5)).unwrap();
    let live_position = runtime.writer().state().position().quantity().atoms();
    release.send(()).unwrap();
    h.drain(&mut runtime);
    drop(runtime);
    b3_crash_image(&original, &crash_image, prefix);
    let durable_position = reopen(&original, false)
        .writer()
        .state()
        .position()
        .quantity()
        .atoms();
    let mut lost = reopen(&crash_image, false);
    let lost_position = lost.writer().state().position().quantity().atoms();
    let ns = 2 * STEP;
    h.observe(&mut lost, market(configuration, ns, 2, 1, MID), ns);
    h.observe(
        &mut lost,
        RiskEvent::Private(PrivateObservation {
            session: id(2),
            connected: true,
            observed_at: at(ns),
        }),
        ns,
    );
    let venue_sequence = lost.writer().state().venue_sequence();
    let reconcile = h.observe(
        &mut lost,
        RiskEvent::PrivateFact {
            session: id(2),
            input: Input::Reconcile(ReconciliationEvidence {
                venue_sequence,
                provenance: HistoryProvenance::SimulatedVenue,
                position: SignedQuantity::from_atoms(230),
                open_orders: Vec::new(),
                history: Some(AccountHistory {
                    executions: vec![HistoryExecution {
                        execution_id: fill.execution_id,
                        client_id,
                        side: Side::Buy,
                        price: limit,
                        quantity: fill.quantity,
                        fee: fill.fee,
                        fee_currency: fill.fee_currency,
                    }],
                    fundings: Vec::new(),
                }),
            }),
        },
        ns,
    );
    let activate = h.observe(&mut lost, RiskEvent::Activate, ns);
    let placement = lost.try_propose(
        place(configuration, 2, MID, Side::Buy),
        at(ns),
        WALL + 10,
        block_time(),
        WALL + 5_000,
    );
    println!(
        "b3_probe=lost_fill live_position={live_position} durable_position={durable_position} lost_position={lost_position} venue_reconcile={reconcile:?} activation={activate:?} placement={:?} placement_block={:?}",
        placement.map_err(|error| format!("{error:?}")),
        lost.writer().state().placement_block(),
    );
}

/// P2b: the WAL ordinary byte quota is reached before the risk fact segment.
/// Then try the control-lane halt and the protected emergency cancellation.
#[test]
fn b3_probe_wal_quota_exhaustion_and_protected_lanes() {
    let scratch = Scratch::new();
    let configuration = b3_wal_quota_configuration();
    let h = Harness::new();
    let (mut runtime, _, client_id) = b3_quota_prefix(&scratch, configuration, &h);
    let mut accepted = 0u64;
    let refusal = 'fill: loop {
        match runtime.try_observe(market(configuration, STEP, 1, 2 + accepted, MID), at(STEP)) {
            Ok(_) => accepted += 1,
            Err(error) => break 'fill format!("offer:{error:?}"),
        }
        loop {
            match runtime.is_durable() {
                Ok(true) => break,
                Ok(false) => b3_soft_wake(&runtime, &h, Duration::from_millis(50)),
                Err(error) => break 'fill format!("receipt:{error:?}"),
            }
        }
        assert!(accepted < 10_000);
    };
    let halt = runtime
        .try_observe(RiskEvent::Halt, at(STEP + 1))
        .map_err(|error| format!("{error:?}"));
    let emergency = runtime
        .try_propose(
            Proposal::new(
                configuration.trading.instrument,
                Operation::EmergencyCancel { client_id },
            ),
            at(STEP + 1),
            WALL,
            block_time(),
            WALL + 5_000,
        )
        .map_err(|error| format!("{error:?}"));
    drop(runtime);
    let reopened = ExecutionRuntime::reopen(
        &scratch.wal(),
        configuration,
        fixture_actions().unwrap(),
        fixture_signer().unwrap(),
    )
    .map(|runtime| runtime.writer().state().orders().retained())
    .map_err(|error| format!("{error:?}"));
    println!(
        "b3_probe=wal_quota accepted_market_records={accepted} refusal={refusal} control_halt={:?} emergency_admission={emergency:?} reopen_retained_orders={reopened:?}",
        halt.map(|_| ()),
    );
}

/// P6: an external action is never handed off while an earlier authoritative
/// input is applied but not synchronized. Placement and cancellation.
#[test]
fn b3_probe_handoff_waits_for_the_applied_prefix() {
    for (case, kind) in [
        ("place_after_account", Kind::Account),
        ("place_after_market", Kind::Input),
        ("cancel_after_market", Kind::Input),
        ("cancel_after_fill", Kind::Fill),
    ] {
        let scratch = Scratch::new();
        let configuration = config(false);
        let h = Harness::new();
        let mut runtime = create(&scratch, false);
        h.qualify(&mut runtime, configuration, STEP, 1, MID);
        let mut transport = Transport {
            ready: [true; 2],
            auto_answer: true,
            ..Transport::default()
        };
        let cancel = case.starts_with("cancel");
        let mut target = None;
        if cancel {
            h.start(&mut runtime, place(configuration, 1, MID, Side::Buy), STEP);
            h.stage(&mut runtime, &mut transport, STEP, ExecutionStage::Idle);
            h.drain(&mut runtime);
            let order = runtime.writer().state().orders().orders().next().unwrap().1;
            target = Some((order.client_id(), order.exchange_id().unwrap()));
        }
        // Reserve identities first so that the paused record precedes the intent.
        let proposal = match target {
            Some((client_id, _)) => Proposal::new(
                configuration.trading.instrument,
                Operation::Cancel { client_id },
            ),
            None => place(configuration, 1, MID, Side::Buy),
        };
        if let Admission::Started(_) = runtime
            .try_propose(proposal, at(STEP), WALL + 1, block_time(), WALL + 5_000)
            .unwrap()
        {
            panic!("identity range unexpectedly available");
        }
        h.drain(&mut runtime);
        let sent_before = transport.sent.len();
        let (entered, release) = runtime.core.journal.pause_next(kind);
        let observation = match kind {
            Kind::Account => RiskEvent::Account(AccountObservation {
                session: id(1),
                observed_at: at(STEP),
                provenance: HistoryProvenance::SimulatedVenue,
                valid: true,
                equity: Pnl::from_atoms(987_654_000),
                available_collateral: Notional::from_atoms(123_456_000).unwrap(),
                margin_used: Notional::from_atoms(1_234).unwrap(),
                mark: Some(price(MID)),
            }),
            Kind::Fill => {
                let (client_id, exchange_id) = target.unwrap();
                RiskEvent::PrivateFact {
                    session: id(1),
                    input: Input::Execution(ExecutionEvent::Fill(Fill {
                        execution_id: ExecutionId::new(91),
                        order: OrderRef::both(client_id, exchange_id),
                        side: Side::Buy,
                        price: price(MID - 5 * Price::SCALE),
                        quantity: Quantity::from_atoms(100),
                        fee: Fee::from_atoms(0),
                        fee_currency: configuration.trading.currency,
                    })),
                }
            }
            _ => market(configuration, STEP, 1, 2, MID),
        };
        runtime.try_observe(observation, at(STEP)).unwrap();
        entered.recv_timeout(Duration::from_secs(5)).unwrap();
        let unsynchronized = runtime.core.sequence;
        let admission = runtime
            .try_propose(proposal, at(STEP), WALL + 1, block_time(), WALL + 5_000)
            .unwrap();
        let mut advances = 0;
        for _ in 0..20 {
            runtime
                .advance(at(STEP), WALL + 1, block_time(), &mut transport)
                .unwrap();
            advances += 1;
            b3_soft_wake(&runtime, &h, Duration::from_millis(5));
        }
        let sent_while_unsynchronized = transport.sent.len() - sent_before;
        let stage_while_unsynchronized = runtime.stage();
        release.send(()).unwrap();
        for _ in 0..200 {
            runtime
                .advance(at(STEP), WALL + 1, block_time(), &mut transport)
                .unwrap();
            if runtime.stage() == ExecutionStage::Idle && runtime.is_durable().unwrap() {
                break;
            }
            b3_soft_wake(&runtime, &h, Duration::from_millis(20));
        }
        let sent_after_release = transport.sent.len() - sent_before;
        drop(runtime);
        // FIFO order on disk: the marker that enabled the handoff follows the
        // previously unsynchronized input, so its receipt proves that input.
        let frames = b3_frames(&scratch.wal(), configuration);
        let input_frame = frames.iter().find(|(sequence, ..)| *sequence == unsynchronized).copied();
        let marker = frames
            .iter()
            .filter(|(_, kind, _)| *kind == Kind::Handoff)
            .map(|(sequence, ..)| *sequence)
            .max();
        assert_eq!(sent_while_unsynchronized, 0, "{case}");
        assert_eq!(sent_after_release, 1, "{case}");
        assert_eq!(input_frame.map(|(_, kind, _)| kind), Some(kind), "{case}");
        assert!(marker.is_some_and(|marker| marker > unsynchronized), "{case}");
        println!(
            "b3_probe=durable_prefix case={case} admission={admission:?} advances_while_unsynchronized={advances} sent_while_unsynchronized={sent_while_unsynchronized} stage_while_unsynchronized={stage_while_unsynchronized:?} unsynchronized_ordinal={unsynchronized} enabling_marker_ordinal={} sent_after_release={sent_after_release}",
            marker.unwrap()
        );
    }
}

fn b3_frames(path: &Path, configuration: RuntimeConfig) -> Vec<(u64, Kind, Lane)> {
    let mut frames = Vec::new();
    let file = Journal::reopen(path, configuration.identity, configuration.storage, |frame| {
        frames.push((frame.sequence, frame.kind, frame.lane));
        Ok(())
    })
    .unwrap();
    drop(file);
    frames
}

/// P5: exhaust the risk writer's fact segment while a placement handoff is
/// unanswered, then resolve it locally and restart.
#[test]
fn b3_probe_fact_exhaustion_with_unanswered_handoff() {
    let scratch = Scratch::new();
    let configuration = config(false);
    let h = Harness::new();
    let mut runtime = create(&scratch, false);
    h.qualify(&mut runtime, configuration, STEP, 1, MID);
    let mut transport = Transport {
        ready: [true; 2],
        ..Transport::default()
    };
    let sequence = h.start(&mut runtime, place(configuration, 1, MID, Side::Buy), STEP);
    h.stage(&mut runtime, &mut transport, STEP, ExecutionStage::Idle);
    h.drain(&mut runtime);
    assert_eq!(transport.sent.len(), 1);
    assert!(runtime.core.runtime.inflight[0].is_some());
    let mut timers = 0u32;
    let refusal = loop {
        match runtime.try_observe(RiskEvent::Timer, at(STEP)) {
            Ok(_) => {
                timers += 1;
                h.drain(&mut runtime);
            }
            Err(error) => break format!("{error:?}"),
        }
        assert!(timers < 10_000);
    };
    h.drain(&mut runtime);
    let before = runtime.core.sequence;
    let mut attempts = Vec::new();
    for _ in 0..3 {
        attempts.push(
            runtime
                .try_timeout(sequence, at(STEP))
                .map_err(|error| format!("{error:?}")),
        );
        h.drain(&mut runtime);
    }
    let after = runtime.core.sequence;
    let inflight = runtime.core.runtime.inflight[0].is_some();
    let uncertain = runtime.writer().state().orders().uncertain_orders();
    let reconstruct = runtime
        .try_reconstruct_writer(at(STEP))
        .map_err(|error| format!("{error:?}"));
    let halt = runtime
        .try_observe(RiskEvent::Halt, at(STEP))
        .map_err(|error| format!("{error:?}"));
    h.drain(&mut runtime);
    drop(runtime);
    let frames_before_reopen = b3_frames(&scratch.wal(), configuration).len();
    let reopen_attempt = |_| {
        ExecutionRuntime::reopen(
            &scratch.wal(),
            configuration,
            fixture_actions().unwrap(),
            fixture_signer().unwrap(),
        )
        .map(|_| ())
        .map_err(|error| format!("{error:?}"))
    };
    let reopens: Vec<_> = (0..2).map(reopen_attempt).collect();
    let frames_after_reopen = b3_frames(&scratch.wal(), configuration);
    let appended: Vec<_> = frames_after_reopen[frames_before_reopen..]
        .iter()
        .map(|(_, kind, lane)| (*kind, *lane))
        .collect();
    println!(
        "b3_probe=fact_exhaustion timers_accepted={timers} refusal={refusal} timeout_attempts={attempts:?} writer_ordinals_used={} still_inflight={inflight} uncertain_orders={uncertain} reconstruct={reconstruct:?} halt={halt:?} reopen_attempts={reopens:?} frames_appended_by_reopen={appended:?}",
        after - before
    );
}

impl Harness {
    fn qualify_without_activation(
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
    }
}
