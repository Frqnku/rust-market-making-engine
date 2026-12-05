//! Lot 08-B4: recovery capacity, admission-time WAL isolation and halt
//! durability. Child of the runtime test module, sharing its harness.

use super::*;

fn maximal_encoding(entry: Entry) -> usize {
    encode(&Event {
        ns: u64::MAX,
        entry,
    })
    .unwrap()
    .len()
}

/// Every lifecycle bound covers the largest encoding of its record, with each
/// numeric field at its widest value and every optional field present.
#[test]
fn record_bounds_cover_maximal_encodings() {
    let origin = Some(Origin::from_origin(mm_engine::risk::QuoteOrigin {
        sequence: NonZeroU64::MAX,
        received_at: at(u64::MAX),
        created_at: at(u64::MAX),
        valid_until: at(u64::MAX),
    }));
    let operations = [
        ExactOperation::Place {
            generation: NonZeroU64::MAX,
            prior: Some(u128::MAX),
            direction: Direction::Bid,
            price: u64::MAX,
            quantity: u64::MAX,
        },
        ExactOperation::Amend {
            generation: NonZeroU64::MAX,
            client: u128::MAX,
            price: u64::MAX,
            quantity: u64::MAX,
        },
        ExactOperation::Cancel {
            client: u128::MAX,
            emergency: false,
        },
        ExactOperation::CancelForReplacement { client: u128::MAX },
    ];
    let legacy = [
        Command::Place {
            direction: Direction::Bid,
            quantity: u64::MAX,
        },
        Command::Amend {
            client: u128::MAX,
            quantity: u64::MAX,
        },
        Command::Cancel {
            client: u128::MAX,
            emergency: false,
        },
        Command::CancelForReplacement { client: u128::MAX },
        Command::Replace {
            prior: u128::MAX,
            direction: Direction::Bid,
            quantity: u64::MAX,
        },
    ];
    let intent = |command| Intent {
        command,
        client: u128::MAX,
        exchange: Some(u64::MAX),
        request: Some(u64::MAX),
        expires_ns: u64::MAX,
        generation: u64::MAX,
        private_session: u64::MAX,
        nonce: u64::MAX,
    };
    let intents = operations
        .into_iter()
        .map(|operation| Command::Exact { operation, origin })
        .chain(legacy)
        .map(|command| {
            maximal_encoding(Entry::Intent {
                intent: intent(command),
            })
        });
    let intent_max = intents.max().unwrap();
    let marker_max = maximal_encoding(Entry::SignedHandoff {
        intent_sequence: u64::MAX,
        signing: SigningEvidence {
            signer: [255; 20],
            digest: [255; 32],
            expires_after: u64::MAX,
        },
    })
    .max(maximal_encoding(Entry::Handoff {
        intent_sequence: u64::MAX,
    }));
    let client = u128::MAX;
    let request = u64::MAX;
    let responses = [
        Fact::Acknowledged {
            client,
            oid: u64::MAX,
        },
        Fact::PlaceRejected { client },
        Fact::PlaceUnknown { client },
        Fact::AmendAccepted { client, request },
        Fact::AmendUnknown { client, request },
        Fact::AmendRejected { client, request },
        Fact::Canceled {
            client,
            request: Some(request),
            cumulative: u64::MAX,
        },
        Fact::CancelUnknown { client, request },
        Fact::CancelRejected { client, request },
    ];
    let response_max = responses
        .into_iter()
        .map(|fact| {
            maximal_encoding(Entry::Response {
                intent_sequence: u64::MAX,
                fact,
            })
        })
        .max()
        .unwrap();
    let unsent_max = maximal_encoding(Entry::Unsent {
        intent_sequence: u64::MAX,
    });
    println!(
        "b4_bounds intent={intent_max}/{INTENT_BOUND} marker={marker_max}/{MARKER_BOUND} response={response_max}/{RESPONSE_BOUND} unsent={unsent_max}/{UNSENT_BOUND}"
    );
    assert!(intent_max <= INTENT_BOUND);
    assert!(marker_max <= MARKER_BOUND);
    assert!(response_max <= RESPONSE_BOUND);
    assert!(unsent_max <= UNSENT_BOUND);
}

use crate::execution_journal::{PausePhase, frame_bytes};
use mm_engine::risk::{RiskReason, RiskState};

type Rejection = mm_engine::risk::Rejection;

pub(super) fn create_with(scratch: &Scratch, configuration: RuntimeConfig) -> ExecutionRuntime {
    ExecutionRuntime::create(
        &scratch.wal(),
        configuration,
        fixture_actions().unwrap(),
        fixture_signer().unwrap(),
    )
    .unwrap()
}

pub(super) fn reopen_with(
    scratch: &Scratch,
    configuration: RuntimeConfig,
) -> Result<ExecutionRuntime, Error> {
    ExecutionRuntime::reopen(
        &scratch.wal(),
        configuration,
        fixture_actions().unwrap(),
        fixture_signer().unwrap(),
    )
}

/// Ordinal, kind and lane of every frame. The file must not be open.
pub(super) fn frames(scratch: &Scratch, configuration: RuntimeConfig) -> Vec<(u64, Kind, Lane)> {
    let mut frames = Vec::new();
    let file = Journal::reopen(
        &scratch.wal(),
        configuration.identity,
        configuration.storage,
        |frame| {
            frames.push((frame.sequence, frame.kind, frame.lane));
            Ok(())
        },
    )
    .unwrap();
    drop(file);
    frames
}

pub(super) fn assert_contiguous(frames: &[(u64, Kind, Lane)]) {
    for (index, (sequence, ..)) in frames.iter().enumerate() {
        assert_eq!(*sequence, index as u64 + 1);
    }
}

pub(super) fn wal_length(scratch: &Scratch) -> u64 {
    fs::metadata(scratch.wal()).unwrap().len()
}

/// Qualified runtime with one acknowledged resting buy.
fn resting(
    scratch: &Scratch,
    configuration: RuntimeConfig,
    h: &Harness,
) -> (ExecutionRuntime, Transport, ClientOrderId) {
    let mut runtime = create_with(scratch, configuration);
    h.qualify(&mut runtime, configuration, STEP, 1, MID);
    let mut transport = Transport {
        ready: [true; 2],
        auto_answer: true,
        ..Transport::default()
    };
    h.start(&mut runtime, place(configuration, 1, MID, Side::Buy), STEP);
    h.stage(&mut runtime, &mut transport, STEP, ExecutionStage::Idle);
    h.drain(&mut runtime);
    transport.auto_answer = false;
    let client_id = ClientOrderId::from_u128(transport.sent[0].1.client);
    assert_eq!(runtime.writer().state().orders().retained(), 1);
    (runtime, transport, client_id)
}

/// Records timers until the risk fact segment refuses one. The exhausting
/// timer is journaled once with the fact fault; later ones never are.
fn exhaust_facts(h: &Harness, runtime: &mut ExecutionRuntime, ns: u64) -> u32 {
    let mut timers = 0;
    loop {
        match runtime.try_observe(RiskEvent::Timer, at(ns)) {
            Ok(_) => {
                timers += 1;
                h.drain(runtime);
            }
            Err(Error::Risk(Rejection::JournalFull)) => break,
            Err(error) => panic!("unexpected fact refusal {error:?}"),
        }
        assert!(timers < 10_000);
    }
    let sequence = runtime.core.sequence;
    for _ in 0..8 {
        assert!(matches!(
            runtime.try_observe(RiskEvent::Timer, at(ns)),
            Err(Error::Risk(Rejection::JournalFull))
        ));
    }
    assert_eq!(runtime.core.sequence, sequence);
    h.drain(runtime);
    assert!(
        runtime
            .writer()
            .snapshot(at(ns))
            .reasons
            .contains(RiskReason::FactJournalFault)
    );
    timers
}

/// Financial and budget state that recovery must carry unchanged. Identity
/// cursors only move forward: restart burns unused ranges.
pub(super) fn carried(runtime: &ExecutionRuntime, ns: u64) -> String {
    let snapshot = runtime.writer().snapshot(at(ns));
    let mut orders: Vec<_> = runtime
        .writer()
        .state()
        .orders()
        .orders()
        .map(|(_, order)| format!("{order:?}"))
        .collect();
    orders.sort();
    format!(
        "position={:?} reservations={:?} placement_block={:?} uncertain={} orders={orders:?} emergency_attempts={} emergency_ids={} emergency_cursor={:?}",
        snapshot.position,
        snapshot.reservations,
        snapshot.placement_block,
        runtime.writer().state().orders().uncertain_orders(),
        snapshot.journal_remaining[3],
        snapshot.emergency_request_ids_remaining,
        runtime.writer().execution_identity_cursors().0.emergency,
    )
}

/// D2: an unanswered placement survives fact exhaustion, local timeout,
/// writer reconstruction and repeated restarts. Each restart appends one
/// protected record; the unknown outcome is appended exactly once.
#[test]
fn fact_exhaustion_keeps_outcome_reconstruction_and_restart_capacity() {
    let scratch = Scratch::new();
    let configuration = config(false);
    let h = Harness::new();
    let mut runtime = create_with(&scratch, configuration);
    h.qualify(&mut runtime, configuration, STEP, 1, MID);
    let mut transport = Transport {
        ready: [true; 2],
        ..Transport::default()
    };
    let sequence = h.start(&mut runtime, place(configuration, 1, MID, Side::Buy), STEP);
    h.stage(&mut runtime, &mut transport, STEP, ExecutionStage::Idle);
    h.drain(&mut runtime);
    assert!(runtime.core.runtime.inflight[0].is_some());
    assert_eq!(runtime.writer().snapshot(at(STEP)).outcomes_outstanding, 1);
    let timers = exhaust_facts(&h, &mut runtime, STEP);
    let before = runtime.core.sequence;
    runtime.try_timeout(sequence, at(STEP)).unwrap();
    h.drain(&mut runtime);
    assert_eq!(runtime.core.sequence, before + 1);
    assert!(runtime.core.runtime.inflight[0].is_none());
    assert_eq!(runtime.writer().snapshot(at(STEP)).outcomes_outstanding, 0);
    assert_eq!(runtime.writer().state().orders().uncertain_orders(), 1);
    // A second outcome for the same handoff is refused before the WAL.
    assert!(runtime.try_timeout(sequence, at(STEP)).is_err());
    assert_eq!(runtime.core.sequence, before + 1);
    assert_eq!(
        runtime.try_halt(at(STEP)).unwrap(),
        HaltDurability::PersistencePending(before + 2)
    );
    h.drain(&mut runtime);
    assert_eq!(runtime.halt_status(), HaltDurability::Durable(before + 2));
    let state = carried(&runtime, STEP);
    runtime.try_reconstruct_writer(at(STEP)).unwrap();
    h.drain(&mut runtime);
    assert_eq!(carried(&runtime, STEP), state);
    assert_eq!(runtime.halt_status(), HaltDurability::Durable(before + 2));
    assert!(matches!(
        runtime.try_observe(RiskEvent::Activate, at(STEP)),
        Err(Error::State(_))
    ));
    // Only one reconstruction per session in this profile; refusal is not journaled.
    let sequence = runtime.core.sequence;
    assert!(runtime.try_reconstruct_writer(at(STEP)).is_err());
    assert_eq!(runtime.core.sequence, sequence);
    drop(runtime);
    let restarts = configuration.journal.restarts;
    let mut previous = frames(&scratch, configuration);
    assert_contiguous(&previous);
    for restart in 1..=3 {
        let runtime = reopen_with(&scratch, configuration).unwrap();
        assert_eq!(carried(&runtime, STEP), state);
        let snapshot = runtime.writer().snapshot(at(STEP));
        assert_eq!(snapshot.restarts_remaining, restarts - restart);
        assert!(snapshot.reasons.contains(RiskReason::ManualHalt));
        drop(runtime);
        let current = frames(&scratch, configuration);
        assert_contiguous(&current);
        let appended: Vec<_> = current[previous.len()..]
            .iter()
            .map(|(_, kind, lane)| (*kind, *lane))
            .collect();
        assert_eq!(appended, [(Kind::RecoveryComplete, Lane::Control)]);
        previous = current;
    }
    println!("b4_d2 case=placement timers={timers} restarts=3 appended_per_restart=1");
}

/// D2: an unanswered cancellation, and an unanswered placement concurrent
/// with an unanswered emergency cancellation, resolve to uncertainty at
/// restart after fact exhaustion. Budgets and identities are not renewed.
#[test]
fn restart_resolves_uncertain_lanes_after_fact_exhaustion() {
    for concurrent in [false, true] {
        let scratch = Scratch::new();
        let configuration = config(false);
        let h = Harness::new();
        let (mut runtime, mut transport, client_id) = resting(&scratch, configuration, &h);
        let ordinary = if concurrent {
            place(configuration, 1, MID, Side::Sell)
        } else {
            Proposal::new(
                configuration.trading.instrument,
                Operation::Cancel { client_id },
            )
        };
        h.start(&mut runtime, ordinary, STEP);
        h.stage(&mut runtime, &mut transport, STEP, ExecutionStage::Idle);
        h.drain(&mut runtime);
        assert!(runtime.core.runtime.inflight[0].is_some());
        let mut expected = vec![(Kind::Response, Lane::Ordinary)];
        if concurrent {
            h.observe(&mut runtime, RiskEvent::Halt, STEP + 1);
            h.start(
                &mut runtime,
                Proposal::new(
                    configuration.trading.instrument,
                    Operation::EmergencyCancel { client_id },
                ),
                STEP + 1,
            );
            h.stage(&mut runtime, &mut transport, STEP + 1, ExecutionStage::Idle);
            h.drain(&mut runtime);
            assert!(runtime.core.runtime.inflight[1].is_some());
            expected.push((Kind::Response, Lane::Emergency));
        }
        expected.push((Kind::RecoveryComplete, Lane::Control));
        let outstanding = runtime.writer().snapshot(at(STEP + 1)).outcomes_outstanding;
        assert_eq!(outstanding, 1 + usize::from(concurrent));
        let timers = exhaust_facts(&h, &mut runtime, STEP + 1);
        let retained = runtime.writer().state().orders().retained();
        let emergency = runtime.writer().snapshot(at(STEP + 1)).journal_remaining[3];
        let client = runtime.writer().execution_identity_cursors().0.client;
        drop(runtime);
        let before = frames(&scratch, configuration);
        let runtime = reopen_with(&scratch, configuration).unwrap();
        let snapshot = runtime.writer().snapshot(at(STEP + 1));
        assert_eq!(snapshot.outcomes_outstanding, 0);
        assert_eq!(snapshot.journal_remaining[3], emergency);
        assert!(runtime.core.runtime.inflight.iter().all(Option::is_none));
        assert_eq!(runtime.writer().state().orders().retained(), retained);
        assert!(runtime.writer().state().orders().uncertain_orders() >= 1);
        assert!(runtime.writer().execution_identity_cursors().0.client > client);
        let recovered = carried(&runtime, STEP + 1);
        drop(runtime);
        let after = frames(&scratch, configuration);
        assert_contiguous(&after);
        let appended: Vec<_> = after[before.len()..]
            .iter()
            .map(|(_, kind, lane)| (*kind, *lane))
            .collect();
        assert_eq!(appended, expected);
        // The second restart carries the same state and appends one record.
        let runtime = reopen_with(&scratch, configuration).unwrap();
        assert_eq!(carried(&runtime, STEP + 1), recovered);
        drop(runtime);
        assert_eq!(frames(&scratch, configuration).len(), after.len() + 1);
        println!(
            "b4_d2 case={} timers={timers} outstanding={outstanding} appended={}",
            if concurrent {
                "placement_and_emergency"
            } else {
                "cancellation"
            },
            expected.len()
        );
    }
}

/// D2: an exhausted restart reserve leaves the session held. Each refused
/// reopen writes nothing and returns the same error.
#[test]
fn exhausted_restart_reserve_holds_without_journal_growth() {
    let scratch = Scratch::new();
    let mut configuration = config(false);
    configuration.journal.restarts = 2;
    let h = Harness::new();
    let mut runtime = create_with(&scratch, configuration);
    h.qualify(&mut runtime, configuration, STEP, 1, MID);
    let mut transport = Transport {
        ready: [true; 2],
        ..Transport::default()
    };
    h.start(&mut runtime, place(configuration, 1, MID, Side::Buy), STEP);
    h.stage(&mut runtime, &mut transport, STEP, ExecutionStage::Idle);
    h.drain(&mut runtime);
    drop(runtime);
    for remaining in [1, 0] {
        let runtime = reopen_with(&scratch, configuration).unwrap();
        assert_eq!(
            runtime.writer().snapshot(at(STEP)).restarts_remaining,
            remaining
        );
        assert_eq!(runtime.writer().state().orders().uncertain_orders(), 1);
    }
    let length = wal_length(&scratch);
    for _ in 0..5 {
        let error = reopen_with(&scratch, configuration).err().unwrap();
        assert!(matches!(
            error,
            Error::RecoveryHeld(RecoveryHold::RestartReserve)
        ));
        assert_eq!(wal_length(&scratch), length);
    }
    assert_contiguous(&frames(&scratch, configuration));
    println!("b4_d2 case=restart_reserve held_reopens=5 wal_bytes={length}");
}

pub(super) fn quota_configuration() -> RuntimeConfig {
    let mut configuration = config(false);
    configuration.storage.ordinary_bytes = 24 * 1024;
    configuration.journal.facts = 4_096;
    configuration
}

/// Fills the ordinary WAL quota with public observations. Returns the
/// accepted count after checking that refusals use no ordinal.
pub(super) fn exhaust_ordinary(
    h: &Harness,
    runtime: &mut ExecutionRuntime,
    configuration: RuntimeConfig,
) -> u64 {
    let mut accepted = 0u64;
    loop {
        match runtime.try_observe(market(configuration, STEP, 1, 2 + accepted, MID), at(STEP)) {
            Ok(_) => {
                accepted += 1;
                h.drain(runtime);
            }
            Err(Error::Journal(JournalError::Quota(Budget::Ordinary))) => break,
            Err(error) => panic!("unexpected ordinary refusal {error:?}"),
        }
        assert!(accepted < 10_000);
    }
    let sequence = runtime.core.sequence;
    for retry in 0..100 {
        let error = runtime
            .try_observe(
                market(configuration, STEP, 1, 2 + accepted + retry, MID),
                at(STEP),
            )
            .err()
            .unwrap();
        assert!(error.is_admission_refusal());
    }
    assert_eq!(runtime.core.sequence, sequence);
    assert!(!runtime.core.journal.is_faulted());
    assert!(runtime.is_durable().unwrap());
    accepted
}

/// D3: ordinary quota exhaustion is an admission refusal. The worker stays
/// healthy; the halt is durably confirmed; the emergency cancellation is
/// admitted, sent and answered; restart succeeds with contiguous ordinals.
#[test]
fn ordinary_quota_exhaustion_keeps_halt_emergency_and_restart() {
    let scratch = Scratch::new();
    let configuration = quota_configuration();
    let h = Harness::new();
    let (mut runtime, mut transport, client_id) = resting(&scratch, configuration, &h);
    let accepted = exhaust_ordinary(&h, &mut runtime, configuration);
    let ledger = runtime.ledger();
    assert!(ledger.available(Budget::Ordinary) < 1_024);
    let halt = runtime.try_halt(at(STEP + 1)).unwrap();
    assert!(matches!(halt, HaltDurability::PersistencePending(_)));
    h.drain(&mut runtime);
    assert!(matches!(runtime.halt_status(), HaltDurability::Durable(_)));
    transport.auto_answer = true;
    let emergency = Proposal::new(
        configuration.trading.instrument,
        Operation::EmergencyCancel { client_id },
    );
    h.start(&mut runtime, emergency, STEP + 1);
    h.stage(&mut runtime, &mut transport, STEP + 1, ExecutionStage::Idle);
    h.drain(&mut runtime);
    loop {
        runtime
            .advance(at(STEP + 1), WALL, block_time(), &mut transport)
            .unwrap();
        if runtime.core.runtime.inflight[1].is_none() && runtime.is_durable().unwrap() {
            break;
        }
        h.wake(&runtime);
    }
    assert_eq!(transport.sent.last().unwrap().0, Lane::Emergency);
    assert_eq!(runtime.writer().state().orders().retained(), 0);
    // Ordinary authorization stays refused and still uses no ordinal.
    let sequence = runtime.core.sequence;
    assert!(
        runtime
            .try_propose(
                place(configuration, 1, MID, Side::Buy),
                at(STEP + 1),
                WALL,
                block_time(),
                WALL + 5_000,
            )
            .is_err()
    );
    assert_eq!(runtime.core.sequence, sequence);
    drop(runtime);
    let reopened = reopen_with(&scratch, configuration).unwrap();
    assert_eq!(reopened.writer().state().orders().retained(), 0);
    drop(reopened);
    let frames = frames(&scratch, configuration);
    assert_contiguous(&frames);
    println!(
        "b4_d3 case=ordinary_quota accepted_market_records={accepted} available_ordinary={} emergency_sent=1 frames={}",
        ledger.available(Budget::Ordinary),
        frames.len()
    );
}

/// D3: the response of an unanswered ordinary handoff was reserved at
/// admission. Ordinary exhaustion cannot refuse it at runtime or restart.
#[test]
fn reserved_outcome_survives_ordinary_exhaustion_and_restart() {
    for restart in [false, true] {
        let scratch = Scratch::new();
        let configuration = quota_configuration();
        let h = Harness::new();
        let mut runtime = create_with(&scratch, configuration);
        h.qualify(&mut runtime, configuration, STEP, 1, MID);
        let mut transport = Transport {
            ready: [true; 2],
            ..Transport::default()
        };
        let sequence = h.start(&mut runtime, place(configuration, 1, MID, Side::Buy), STEP);
        h.stage(&mut runtime, &mut transport, STEP, ExecutionStage::Idle);
        h.drain(&mut runtime);
        let reserved = runtime.ledger().reserved[Lane::Ordinary as usize];
        assert!(reserved >= RESPONSE_BOUND as u64);
        exhaust_ordinary(&h, &mut runtime, configuration);
        if restart {
            drop(runtime);
            let runtime = reopen_with(&scratch, configuration).unwrap();
            assert!(runtime.core.runtime.inflight[0].is_none());
            assert_eq!(runtime.writer().state().orders().uncertain_orders(), 1);
            assert_eq!(runtime.ledger().reserved, [0; 3]);
        } else {
            runtime.try_timeout(sequence, at(STEP)).unwrap();
            h.drain(&mut runtime);
            assert!(runtime.core.runtime.inflight[0].is_none());
            assert_eq!(runtime.writer().state().orders().uncertain_orders(), 1);
            assert_eq!(runtime.ledger().reserved, [0; 3]);
            drop(runtime);
        }
        assert_contiguous(&frames(&scratch, configuration));
    }
}

/// D3: a prepared intent recovered at restart restores its reservation and
/// retires it in the protected lane while the ordinary quota is exhausted.
#[test]
fn prepared_intent_retires_after_ordinary_exhaustion() {
    let scratch = Scratch::new();
    let configuration = quota_configuration();
    let h = Harness::new();
    let mut runtime = create_with(&scratch, configuration);
    h.qualify(&mut runtime, configuration, STEP, 1, MID);
    h.start(&mut runtime, place(configuration, 1, MID, Side::Buy), STEP);
    h.drain(&mut runtime);
    assert!(runtime.core.runtime.prepared.is_some());
    let reserved = runtime.ledger().reserved;
    assert_eq!(
        reserved[Lane::Ordinary as usize],
        frame_bytes(MARKER_BOUND) + frame_bytes(RESPONSE_BOUND)
    );
    assert_eq!(reserved[Lane::Control as usize], frame_bytes(UNSENT_BOUND));
    exhaust_ordinary(&h, &mut runtime, configuration);
    let cursor = runtime.writer().execution_identity_cursors();
    drop(runtime);
    let before = frames(&scratch, configuration);
    let runtime = reopen_with(&scratch, configuration).unwrap();
    assert!(runtime.core.runtime.prepared.is_none());
    assert_eq!(runtime.ledger().reserved, [0; 3]);
    // Restart burns the unused identity range; nothing is reused.
    let recovered = runtime.writer().execution_identity_cursors();
    assert!(recovered.0.client.unwrap() > cursor.0.client.unwrap());
    assert_eq!(recovered.0.emergency, cursor.0.emergency);
    drop(runtime);
    let after = frames(&scratch, configuration);
    let appended: Vec<_> = after[before.len()..]
        .iter()
        .map(|(_, kind, lane)| (*kind, *lane))
        .collect();
    assert_eq!(
        appended,
        [
            (Kind::RetiredUnsent, Lane::Control),
            (Kind::RecoveryComplete, Lane::Control),
        ]
    );
}

/// D4: the halt is applied in memory before its record is synchronized, and
/// reported durable only after the receipt of that exact record.
#[test]
fn manual_halt_is_durable_only_after_its_receipt() {
    let scratch = Scratch::new();
    let configuration = config(false);
    let h = Harness::new();
    let mut runtime = create_with(&scratch, configuration);
    h.qualify(&mut runtime, configuration, STEP, 1, MID);
    let proposal = place(configuration, 1, MID, Side::Buy);
    assert_eq!(
        runtime
            .try_propose(proposal, at(STEP), WALL, block_time(), WALL + 5_000)
            .unwrap(),
        Admission::IdentityRefillPending
    );
    h.drain(&mut runtime);
    assert_eq!(runtime.halt_status(), HaltDurability::Inactive);
    let (entered, release) = runtime
        .core
        .journal
        .pause_at(Kind::Halt, PausePhase::BeforeSync);
    let halt = runtime.try_halt(at(STEP)).unwrap();
    let HaltDurability::PersistencePending(ordinal) = halt else {
        panic!("unexpected halt state {halt:?}");
    };
    entered.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(
        runtime.halt_status(),
        HaltDurability::PersistencePending(ordinal)
    );
    // Ordinary authorization and activation are refused immediately.
    let sequence = runtime.core.sequence;
    assert!(
        runtime
            .try_propose(proposal, at(STEP), WALL, block_time(), WALL + 5_000)
            .is_err()
    );
    assert!(matches!(
        runtime.try_observe(RiskEvent::Activate, at(STEP)),
        Err(Error::State(_))
    ));
    assert_eq!(runtime.core.sequence, sequence);
    release.send(()).unwrap();
    h.drain(&mut runtime);
    assert_eq!(runtime.halt_status(), HaltDurability::Durable(ordinal));
    drop(runtime);
    let frame = frames(&scratch, configuration)
        .into_iter()
        .find(|(sequence, ..)| *sequence == ordinal)
        .unwrap();
    assert_eq!((frame.1, frame.2), (Kind::Halt, Lane::Control));
}

/// D4: a failed halt append leaves the process held. The record is absent
/// at restart, and the restarted runtime still requires activation.
#[test]
fn failed_halt_persistence_keeps_the_process_held() {
    let scratch = Scratch::new();
    let configuration = config(false);
    let h = Harness::new();
    let mut runtime = create_with(&scratch, configuration);
    h.qualify(&mut runtime, configuration, STEP, 1, MID);
    let (_, release) = runtime
        .core
        .journal
        .pause_at(Kind::Halt, PausePhase::FailWrite);
    drop(release);
    // The failure may already be observed when the call returns.
    assert!(matches!(
        runtime.try_halt(at(STEP)).unwrap(),
        HaltDurability::PersistencePending(_) | HaltDurability::PersistenceFailed
    ));
    while runtime.is_durable().is_ok() {
        h.wake(&runtime);
    }
    assert_eq!(runtime.halt_status(), HaltDurability::PersistenceFailed);
    assert!(
        runtime
            .try_propose(
                place(configuration, 1, MID, Side::Buy),
                at(STEP),
                WALL,
                block_time(),
                WALL + 5_000,
            )
            .is_err()
    );
    assert!(runtime.try_observe(RiskEvent::Activate, at(STEP)).is_err());
    assert!(
        runtime
            .try_observe(RiskEvent::ResetManualHalt, at(STEP))
            .is_err()
    );
    drop(runtime);
    assert!(
        frames(&scratch, configuration)
            .iter()
            .all(|(_, kind, _)| *kind != Kind::Halt)
    );
    let mut runtime = reopen_with(&scratch, configuration).unwrap();
    assert_eq!(runtime.halt_status(), HaltDurability::Inactive);
    assert_ne!(
        runtime.writer().snapshot(at(STEP)).state,
        RiskState::Operational
    );
    // Restart never activates: authorization is refused after any refill.
    let proposal = place(configuration, 1, MID, Side::Buy);
    loop {
        match runtime.try_propose(proposal, at(STEP), WALL, block_time(), WALL + 5_000) {
            Ok(Admission::IdentityRefillPending) => h.drain(&mut runtime),
            Ok(Admission::Started(_)) => panic!("restart activated execution"),
            Err(_) => break,
        }
    }
}

/// D4: control queue backpressure defers the halt record. The latch is
/// applied at once and the record is queued once a slot is free.
#[test]
fn backpressured_halt_is_applied_and_later_persisted() {
    let scratch = Scratch::new();
    let configuration = config(false);
    let h = Harness::new();
    let mut runtime = create_with(&scratch, configuration);
    h.qualify(&mut runtime, configuration, STEP, 1, MID);
    let (entered, release) = runtime.core.journal.pause_next(Kind::Input);
    runtime
        .try_observe(market(configuration, STEP, 1, 2, MID), at(STEP))
        .unwrap();
    entered.recv_timeout(Duration::from_secs(5)).unwrap();
    // Occupy both control slots behind the stalled ordinary record.
    runtime.try_revoke_market(at(STEP)).unwrap();
    runtime.try_revoke_market(at(STEP)).unwrap();
    assert_eq!(
        runtime.try_halt(at(STEP)).unwrap(),
        HaltDurability::AppliedUnqueued
    );
    assert!(
        runtime
            .writer()
            .snapshot(at(STEP))
            .reasons
            .contains(RiskReason::ManualHalt)
            || runtime.core.runtime.manual_hold
    );
    assert!(
        runtime
            .try_propose(
                place(configuration, 1, MID, Side::Buy),
                at(STEP),
                WALL,
                block_time(),
                WALL + 5_000,
            )
            .is_err()
    );
    assert!(
        runtime
            .try_observe(RiskEvent::ResetManualHalt, at(STEP))
            .is_err()
    );
    release.send(()).unwrap();
    h.drain(&mut runtime);
    let HaltDurability::Durable(ordinal) = runtime.halt_status() else {
        panic!("halt was not persisted");
    };
    drop(runtime);
    let frames = frames(&scratch, configuration);
    assert_contiguous(&frames);
    assert_eq!(frames[ordinal as usize - 1].1, Kind::Halt);
}

/// D4: a durable halt survives restart and fresh reconciliation. Only an
/// explicit reset clears it; activation then requires a separate command.
#[test]
fn durable_halt_survives_restart_until_explicit_reset() {
    let scratch = Scratch::new();
    let configuration = config(false);
    let h = Harness::new();
    let mut runtime = create_with(&scratch, configuration);
    h.qualify(&mut runtime, configuration, STEP, 1, MID);
    runtime.try_halt(at(STEP)).unwrap();
    h.drain(&mut runtime);
    let HaltDurability::Durable(ordinal) = runtime.halt_status() else {
        panic!("halt not durable");
    };
    drop(runtime);
    for _ in 0..2 {
        let mut runtime = reopen_with(&scratch, configuration).unwrap();
        assert_eq!(runtime.halt_status(), HaltDurability::Durable(ordinal));
        let venue_sequence = runtime.writer().state().venue_sequence();
        h.observe(
            &mut runtime,
            RiskEvent::PrivateFact {
                session: id(1),
                input: Input::Reconcile(ReconciliationEvidence {
                    venue_sequence,
                    provenance: HistoryProvenance::SimulatedVenue,
                    position: SignedQuantity::from_atoms(0),
                    open_orders: Vec::new(),
                    history: Some(empty_history()),
                }),
            },
            STEP,
        );
        assert_ne!(
            runtime.writer().snapshot(at(STEP)).state,
            RiskState::Operational
        );
        assert!(matches!(
            runtime.try_observe(RiskEvent::Activate, at(STEP)),
            Err(Error::State(_))
        ));
    }
    let mut runtime = reopen_with(&scratch, configuration).unwrap();
    h.qualify_held(&mut runtime, configuration, STEP + 1, 2);
    assert_eq!(
        h.observe(&mut runtime, RiskEvent::ResetManualHalt, STEP + 1),
        Some(EventOutcome::Observed)
    );
    assert_eq!(runtime.halt_status(), HaltDurability::Inactive);
    assert_eq!(
        h.observe(&mut runtime, RiskEvent::Activate, STEP + 1),
        Some(EventOutcome::Observed)
    );
    drop(runtime);
    let runtime = reopen_with(&scratch, configuration).unwrap();
    let mut runtime = runtime;
    assert_eq!(runtime.halt_status(), HaltDurability::Inactive);
    assert_ne!(
        runtime.writer().snapshot(at(STEP + 1)).state,
        RiskState::Operational
    );
}

impl Harness {
    /// Qualifies a new private session without activating it.
    fn qualify_held(
        &self,
        runtime: &mut ExecutionRuntime,
        configuration: RuntimeConfig,
        ns: u64,
        session: u64,
    ) {
        self.observe(runtime, market(configuration, ns, session, 1, MID), ns);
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
                mark: Some(price(MID)),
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

/// End offset of every frame, derived from the file length and the frame sizes.
fn frame_ends(scratch: &Scratch, configuration: RuntimeConfig) -> Vec<u64> {
    let mut sizes = Vec::new();
    let file = Journal::reopen(
        &scratch.wal(),
        configuration.identity,
        configuration.storage,
        |frame| {
            sizes.push(frame_bytes(frame.body.len()));
            Ok(())
        },
    )
    .unwrap();
    drop(file);
    let mut end = wal_length(scratch) - sizes.iter().sum::<u64>();
    sizes
        .into_iter()
        .map(|size| {
            end += size;
            end
        })
        .collect()
}

const CRASH_CUTS: [&str; 14] = [
    "admission_reserved",
    "intent_written",
    "marker_durable",
    "outcome_durable",
    "protected_admission",
    "unknown_after_exhaustion",
    "recovery_written",
    "halt_unqueued",
    "halt_enqueued",
    "halt_written",
    "halt_synced",
    "halt_confirmed",
    "reset_confirmed",
    "restart_fenced",
];

fn crash_configuration(cut: &str) -> RuntimeConfig {
    if cut == "protected_admission" {
        quota_configuration()
    } else {
        config(false)
    }
}

/// Runs one B4 checkpoint and parks. The parent terminates the process.
/// `ready` holds the exposed client identity, the synchronized file length
/// before the cut and the remaining emergency attempts.
#[test]
#[ignore = "spawned and terminated by the B4 checkpoint test"]
fn b4_crash_worker() {
    let dir = Scratch(PathBuf::from(std::env::var_os("MM_B4_CRASH_ROOT").unwrap()));
    let cut = std::env::var("MM_B4_CRASH_CUT").unwrap();
    let configuration = crash_configuration(&cut);
    let h = Harness::new();
    let mut runtime = create_with(&dir, configuration);
    h.qualify(&mut runtime, configuration, STEP, 1, MID);
    let proposal = place(configuration, 1, MID, Side::Buy);
    let mut transport = Transport {
        ready: [true; 2],
        ..Transport::default()
    };
    let mut held = Vec::new();
    let mut exposed = 0u128;
    let refill = |runtime: &mut ExecutionRuntime| {
        assert_eq!(
            runtime
                .try_propose(proposal, at(STEP), WALL, block_time(), WALL + 5_000)
                .unwrap(),
            Admission::IdentityRefillPending
        );
        h.drain(runtime);
    };
    let synced = match cut.as_str() {
        "admission_reserved" | "intent_written" => {
            refill(&mut runtime);
            let synced = wal_length(&dir);
            let phase = if cut == "admission_reserved" {
                PausePhase::BeforeWrite
            } else {
                PausePhase::BeforeSync
            };
            let (entered, release) = runtime.core.journal.pause_at(Kind::Intent, phase);
            let Admission::Started(_) = runtime
                .try_propose(proposal, at(STEP), WALL, block_time(), WALL + 5_000)
                .unwrap()
            else {
                panic!("identity range not durable");
            };
            entered.recv_timeout(Duration::from_secs(5)).unwrap();
            exposed = runtime.core.runtime.prepared.as_ref().unwrap().1.client;
            held.push(release);
            synced
        }
        "marker_durable" | "outcome_durable" | "unknown_after_exhaustion" => {
            let sequence = h.start(&mut runtime, proposal, STEP);
            exposed = runtime.core.runtime.prepared.as_ref().unwrap().1.client;
            if cut == "marker_durable" {
                transport.ready = [false; 2];
                h.stage(
                    &mut runtime,
                    &mut transport,
                    STEP,
                    ExecutionStage::TransportCapacity,
                );
            } else {
                h.stage(&mut runtime, &mut transport, STEP, ExecutionStage::Idle);
                h.drain(&mut runtime);
                if cut == "unknown_after_exhaustion" {
                    exhaust_facts(&h, &mut runtime, STEP);
                }
                runtime.try_timeout(sequence, at(STEP)).unwrap();
            }
            h.drain(&mut runtime);
            wal_length(&dir)
        }
        "protected_admission" => {
            transport.auto_answer = true;
            h.start(&mut runtime, proposal, STEP);
            h.stage(&mut runtime, &mut transport, STEP, ExecutionStage::Idle);
            h.drain(&mut runtime);
            let client_id = ClientOrderId::from_u128(transport.sent[0].1.client);
            exhaust_ordinary(&h, &mut runtime, configuration);
            runtime.try_halt(at(STEP + 1)).unwrap();
            h.drain(&mut runtime);
            h.start(
                &mut runtime,
                Proposal::new(
                    configuration.trading.instrument,
                    Operation::EmergencyCancel { client_id },
                ),
                STEP + 1,
            );
            h.drain(&mut runtime);
            wal_length(&dir)
        }
        "recovery_written" | "restart_fenced" => {
            h.start(&mut runtime, proposal, STEP);
            exposed = runtime.core.runtime.prepared.as_ref().unwrap().1.client;
            h.stage(&mut runtime, &mut transport, STEP, ExecutionStage::Idle);
            h.drain(&mut runtime);
            drop(runtime);
            runtime = reopen_with(&dir, configuration).unwrap();
            if cut == "restart_fenced" {
                h.qualify_held(&mut runtime, configuration, STEP, 2);
                h.observe(&mut runtime, RiskEvent::Activate, STEP);
                refill(&mut runtime);
                let fenced = runtime.writer().execution_identity_cursors().0.client;
                exposed = u128::from(fenced.unwrap());
            }
            wal_length(&dir)
        }
        "halt_unqueued" => {
            let synced = wal_length(&dir);
            let (entered, release) = runtime.core.journal.pause_next(Kind::Input);
            runtime
                .try_observe(market(configuration, STEP, 1, 2, MID), at(STEP))
                .unwrap();
            entered.recv_timeout(Duration::from_secs(5)).unwrap();
            runtime.try_revoke_market(at(STEP)).unwrap();
            runtime.try_revoke_market(at(STEP)).unwrap();
            assert_eq!(
                runtime.try_halt(at(STEP)).unwrap(),
                HaltDurability::AppliedUnqueued
            );
            held.push(release);
            synced
        }
        "halt_enqueued" | "halt_written" | "halt_synced" => {
            let synced = wal_length(&dir);
            let phase = match cut.as_str() {
                "halt_enqueued" => PausePhase::BeforeWrite,
                "halt_written" => PausePhase::BeforeSync,
                _ => PausePhase::BeforeReply,
            };
            let (entered, release) = runtime.core.journal.pause_at(Kind::Halt, phase);
            assert!(matches!(
                runtime.try_halt(at(STEP)).unwrap(),
                HaltDurability::PersistencePending(_)
            ));
            entered.recv_timeout(Duration::from_secs(5)).unwrap();
            assert!(matches!(
                runtime.halt_status(),
                HaltDurability::PersistencePending(_)
            ));
            held.push(release);
            synced
        }
        "halt_confirmed" | "reset_confirmed" => {
            runtime.try_halt(at(STEP)).unwrap();
            h.drain(&mut runtime);
            assert!(matches!(runtime.halt_status(), HaltDurability::Durable(_)));
            if cut == "reset_confirmed" {
                h.observe(&mut runtime, RiskEvent::ResetManualHalt, STEP);
                assert_eq!(runtime.halt_status(), HaltDurability::Inactive);
            }
            wal_length(&dir)
        }
        _ => panic!("unknown crash cut"),
    };
    let emergency = runtime.writer().snapshot(runtime.time()).journal_remaining[3];
    fs::write(
        dir.0.join("ready"),
        format!("{exposed} {synced} {emergency}"),
    )
    .unwrap();
    loop {
        std::thread::park();
    }
}

struct Checkpoint {
    exposed: u128,
    synced: u64,
    emergency: usize,
}

fn terminate_at(scratch: &Scratch, cut: &str) -> Checkpoint {
    let mut worker = Process::new(std::env::current_exe().unwrap())
        .args([
            "execution_runtime::runtime_tests::recovery::b4_crash_worker",
            "--exact",
            "--ignored",
            "--nocapture",
        ])
        .env("MM_B4_CRASH_ROOT", &scratch.0)
        .env("MM_B4_CRASH_CUT", cut)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let ready = scratch.0.join("ready");
    let deadline = Instant::now() + Duration::from_secs(30);
    let checkpoint = loop {
        if let Ok(value) = fs::read_to_string(&ready) {
            let fields: Vec<_> = value.split(' ').collect();
            if fields.len() == 3 {
                break Checkpoint {
                    exposed: fields[0].parse().unwrap(),
                    synced: fields[1].parse().unwrap(),
                    emergency: fields[2].parse().unwrap(),
                };
            }
        }
        if worker.try_wait().unwrap().is_some() || Instant::now() >= deadline {
            let _ = worker.kill();
            let _ = worker.wait();
            panic!("B4 worker exited or deadline expired at {cut}");
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    worker.kill().unwrap();
    assert!(!worker.wait().unwrap().success());
    checkpoint
}

/// Reopens one crash image twice and checks the B4 recovery invariants.
/// Returns the halt state and the uncertain order count after restart.
fn verify_image(
    scratch: &Scratch,
    configuration: RuntimeConfig,
    checkpoint: &Checkpoint,
) -> (HaltDurability, usize) {
    let before = frames(scratch, configuration);
    assert_contiguous(&before);
    let mut runtime = reopen_with(scratch, configuration).unwrap();
    let halt = runtime.halt_status();
    let first = carried(&runtime, runtime.time().get());
    let snapshot = runtime.writer().snapshot(runtime.time());
    // Restart never activates execution or replenishes the emergency budget.
    assert!(!runtime.core.runtime.activation);
    assert_ne!(snapshot.state, RiskState::Operational);
    assert!(snapshot.journal_remaining[3] <= checkpoint.emergency);
    assert_eq!(snapshot.outcomes_outstanding, 0);
    assert!(runtime.core.runtime.inflight.iter().all(Option::is_none));
    let next = runtime
        .writer()
        .execution_identity_cursors()
        .0
        .client
        .unwrap();
    if checkpoint.exposed != 0 {
        assert!(next > ClientOrderId::from_u128(checkpoint.exposed).counter());
    }
    let uncertain = runtime.writer().state().orders().uncertain_orders();
    drop(runtime);
    let middle = frames(scratch, configuration);
    assert_contiguous(&middle);
    let runtime = reopen_with(scratch, configuration).unwrap();
    assert_eq!(carried(&runtime, runtime.time().get()), first);
    drop(runtime);
    let after = frames(scratch, configuration);
    assert_contiguous(&after);
    // Exactly one restart record per completed restart once settled.
    assert_eq!(after.len(), middle.len() + 1);
    assert_eq!(after.last().unwrap().1, Kind::RecoveryComplete);
    (halt, uncertain)
}

/// B4 process-termination checkpoints. The process image keeps every
/// written byte; the power-loss image keeps only the synchronized prefix.
#[test]
fn forced_process_termination_preserves_b4_invariants() {
    for cut in CRASH_CUTS {
        let configuration = crash_configuration(cut);
        let scratch = Scratch::new();
        let checkpoint = terminate_at(&scratch, cut);
        let image = Scratch::new();
        fs::copy(scratch.wal(), image.wal()).unwrap();
        if cut == "recovery_written" {
            // Also cut between the recovered response and its restart record.
            let ends = frame_ends(&scratch, configuration);
            let partial = Scratch::new();
            let bytes = fs::read(scratch.wal()).unwrap();
            let end = usize::try_from(ends[ends.len() - 2]).unwrap();
            fs::write(partial.wal(), &bytes[..end]).unwrap();
            let (_, uncertain) = verify_image(&partial, configuration, &checkpoint);
            assert_eq!(uncertain, 1);
            println!("b4_cut={cut} image=between_recovery_records uncertain={uncertain}");
        }
        let (halt, uncertain) = verify_image(&image, configuration, &checkpoint);
        let expected_halt = matches!(
            cut,
            "halt_written" | "halt_synced" | "halt_confirmed" | "protected_admission"
        );
        assert_eq!(
            matches!(halt, HaltDurability::Durable(_)),
            expected_halt,
            "{cut}"
        );
        let expected_uncertain = usize::from(matches!(
            cut,
            "marker_durable"
                | "outcome_durable"
                | "unknown_after_exhaustion"
                | "recovery_written"
                | "restart_fenced"
        ));
        assert!(
            uncertain == expected_uncertain || (cut == "protected_admission" && uncertain == 0),
            "{cut} uncertain={uncertain}"
        );
        println!(
            "b4_cut={cut} image=process exposed={} halt={halt:?} uncertain={uncertain}",
            checkpoint.exposed
        );
        // Only these cuts leave written but unsynchronized bytes.
        if matches!(cut, "intent_written" | "halt_written") {
            assert!(wal_length(&scratch) > checkpoint.synced);
            let power = Scratch::new();
            let bytes = fs::read(scratch.wal()).unwrap();
            fs::write(
                power.wal(),
                &bytes[..usize::try_from(checkpoint.synced).unwrap()],
            )
            .unwrap();
            let (halt, uncertain) = verify_image(&power, configuration, &checkpoint);
            assert_eq!(halt, HaltDurability::Inactive);
            println!(
                "b4_cut={cut} image=power_loss_synchronized_prefix halt={halt:?} uncertain={uncertain}"
            );
        }
    }
}

/// D2: writer reconstruction and restart renew the fact segment only. Used
/// emergency attempts, emergency identities and restart records stay used.
#[test]
fn reconstruction_and_restart_renew_no_session_reserve() {
    let scratch = Scratch::new();
    let configuration = config(false);
    let h = Harness::new();
    let (runtime, _, _) = resting(&scratch, configuration, &h);
    drop(runtime);
    let mut runtime = reopen_with(&scratch, configuration).unwrap();
    h.qualify_held(&mut runtime, configuration, STEP, 2);
    let client_id = runtime
        .writer()
        .state()
        .orders()
        .orders()
        .next()
        .unwrap()
        .1
        .client_id();
    runtime.try_halt(at(STEP)).unwrap();
    h.drain(&mut runtime);
    let mut transport = Transport {
        ready: [true; 2],
        auto_answer: true,
        ..Transport::default()
    };
    h.start(
        &mut runtime,
        Proposal::new(
            configuration.trading.instrument,
            Operation::EmergencyCancel { client_id },
        ),
        STEP,
    );
    h.stage(&mut runtime, &mut transport, STEP, ExecutionStage::Idle);
    loop {
        runtime
            .advance(at(STEP), WALL, block_time(), &mut transport)
            .unwrap();
        if runtime.core.runtime.inflight[1].is_none() && runtime.is_durable().unwrap() {
            break;
        }
        h.wake(&runtime);
    }
    let reserves = |runtime: &ExecutionRuntime| {
        let snapshot = runtime.writer().snapshot(runtime.time());
        (
            snapshot.journal_remaining[3],
            snapshot.emergency_request_ids_remaining,
            snapshot.restarts_remaining,
            runtime.writer().execution_identity_cursors().0.emergency,
        )
    };
    let used = reserves(&runtime);
    assert_eq!(used.0, configuration.journal.emergency_attempts - 1);
    assert_eq!(used.2, configuration.journal.restarts - 1);
    exhaust_facts(&h, &mut runtime, STEP);
    runtime.try_reconstruct_writer(at(STEP)).unwrap();
    h.drain(&mut runtime);
    assert_eq!(reserves(&runtime), used);
    drop(runtime);
    let runtime = reopen_with(&scratch, configuration).unwrap();
    let (attempts, identities, restarts, cursor) = reserves(&runtime);
    assert_eq!((attempts, identities, cursor), (used.0, used.1, used.3));
    assert_eq!(restarts, used.2 - 1);
    println!(
        "b4_d2 case=session_reserves emergency_attempts={attempts} emergency_ids={identities} restarts={restarts}"
    );
}

/// Release evidence for B4 admission, halt and recovery paths. Run in
/// independent processes; each sample uses a new WAL.
#[test]
#[ignore = "release evidence workload, run in independent processes"]
fn b4_capacity_probe() {
    let h = Harness::new();
    let elapsed = |started: Instant| started.elapsed().as_nanos();
    println!(
        "b4_capacity_columns,sample,lifecycle_admit_ns,transition_ns,ordinary_admit_ns,halt_request_ns,writer_event_halt_pending_ns,quota_refusal_ns,protected_admit_ns,emergency_schedule_ns,emergency_ack_ns,replay_ns,recovery_after_exhaustion_ns,refused_recovery_ns,writer_heap_bytes,runtime_inline_bytes"
    );
    for sample in 0..20 {
        let scratch = Scratch::new();
        let configuration = quota_configuration();
        let mut runtime = create_with(&scratch, configuration);
        h.qualify(&mut runtime, configuration, STEP, 1, MID);
        let proposal = place(configuration, 1, MID, Side::Buy);
        assert_eq!(
            runtime
                .try_propose(proposal, at(STEP), WALL, block_time(), WALL + 5_000)
                .unwrap(),
            Admission::IdentityRefillPending
        );
        h.drain(&mut runtime);
        let started = Instant::now();
        let Admission::Started(_) = runtime
            .try_propose(proposal, at(STEP), WALL, block_time(), WALL + 5_000)
            .unwrap()
        else {
            panic!("identity range not durable")
        };
        let lifecycle_admit = elapsed(started);
        let mut transport = Transport {
            ready: [true; 2],
            auto_answer: true,
            ..Transport::default()
        };
        let started = Instant::now();
        h.stage(&mut runtime, &mut transport, STEP, ExecutionStage::Idle);
        h.drain(&mut runtime);
        let transition = elapsed(started);
        let client_id = ClientOrderId::from_u128(transport.sent[0].1.client);
        let started = Instant::now();
        runtime
            .try_observe(market(configuration, STEP, 1, 2, MID), at(STEP))
            .unwrap();
        let ordinary_admit = elapsed(started);
        h.drain(&mut runtime);
        let (entered, release) = runtime
            .core
            .journal
            .pause_at(Kind::Halt, PausePhase::BeforeSync);
        let started = Instant::now();
        runtime.try_halt(at(STEP)).unwrap();
        let halt_request = elapsed(started);
        entered.recv_timeout(Duration::from_secs(5)).unwrap();
        let started = Instant::now();
        runtime
            .try_observe(market(configuration, STEP, 1, 3, MID), at(STEP))
            .unwrap();
        let writer_pending = elapsed(started);
        assert!(matches!(
            runtime.halt_status(),
            HaltDurability::PersistencePending(_)
        ));
        release.send(()).unwrap();
        h.drain(&mut runtime);
        let mut accepted = 0;
        while runtime
            .try_observe(market(configuration, STEP, 1, 4 + accepted, MID), at(STEP))
            .is_ok()
        {
            accepted += 1;
            h.drain(&mut runtime);
        }
        let started = Instant::now();
        let refusal =
            runtime.try_observe(market(configuration, STEP, 1, 4 + accepted, MID), at(STEP));
        let quota_refusal = elapsed(started);
        assert!(refusal.unwrap_err().is_admission_refusal());
        let started = Instant::now();
        runtime.try_revoke_market(at(STEP)).unwrap();
        let protected_admit = elapsed(started);
        h.drain(&mut runtime);
        let started = Instant::now();
        h.start(
            &mut runtime,
            Proposal::new(
                configuration.trading.instrument,
                Operation::EmergencyCancel { client_id },
            ),
            STEP,
        );
        let emergency_schedule = elapsed(started);
        loop {
            runtime
                .advance(at(STEP), WALL, block_time(), &mut transport)
                .unwrap();
            if runtime.core.runtime.inflight[1].is_none() && runtime.is_durable().unwrap() {
                break;
            }
            h.wake(&runtime);
        }
        let emergency_ack = elapsed(started);
        let writer_heap = runtime.writer().heap_bytes();
        let runtime_inline = std::mem::size_of::<ExecutionRuntime>();
        drop(runtime);
        let started = Instant::now();
        let reopened = reopen_with(&scratch, configuration).unwrap();
        let replay = elapsed(started);
        assert!(reopened.writer().verify_replay().is_ok());
        drop(reopened);

        let recovery = Scratch::new();
        let mut configuration = config(false);
        configuration.journal.restarts = 2;
        let mut runtime = create_with(&recovery, configuration);
        h.qualify(&mut runtime, configuration, STEP, 1, MID);
        let mut transport = Transport {
            ready: [true; 2],
            ..Transport::default()
        };
        h.start(&mut runtime, place(configuration, 1, MID, Side::Buy), STEP);
        h.stage(&mut runtime, &mut transport, STEP, ExecutionStage::Idle);
        h.drain(&mut runtime);
        exhaust_facts(&h, &mut runtime, STEP);
        drop(runtime);
        let started = Instant::now();
        let reopened = reopen_with(&recovery, configuration).unwrap();
        let recovered = elapsed(started);
        assert_eq!(reopened.writer().state().orders().uncertain_orders(), 1);
        drop(reopened);
        drop(reopen_with(&recovery, configuration).unwrap());
        let length = wal_length(&recovery);
        let started = Instant::now();
        let held = reopen_with(&recovery, configuration);
        let refused = elapsed(started);
        assert!(matches!(
            held.err(),
            Some(Error::RecoveryHeld(RecoveryHold::RestartReserve))
        ));
        assert_eq!(wal_length(&recovery), length);
        println!(
            "b4_capacity,{sample},{lifecycle_admit},{transition},{ordinary_admit},{halt_request},{writer_pending},{quota_refusal},{protected_admit},{emergency_schedule},{emergency_ack},{replay},{recovered},{refused},{writer_heap},{runtime_inline}"
        );
    }
}
