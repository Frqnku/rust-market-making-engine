use super::*;
use crate::execution_journal::slot_ceiling;
use mm_engine::Clock;
use mm_engine::risk::Preflight;
use mm_hyperliquid::signed_transport::{ProtectedWorkers, WorkerResponse};
use std::collections::VecDeque;
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError, TrySendError};
use std::thread;
use tokio::sync::Notify;

/// Maps one local monotonic clock origin into the recorded timeline. Reopen
/// anchors at the last durable tick. Time spent outside this process is ignored.
pub struct ClockDomain<C> {
    clock: C,
    origin: MonotonicNanos,
    base: MonotonicNanos,
}

impl<C: Clock> ClockDomain<C> {
    pub fn bind(clock: C, recovered_at: MonotonicNanos) -> Self {
        Self {
            origin: clock.now(),
            clock,
            base: recovered_at,
        }
    }
}

impl<C: Clock> Clock for ClockDomain<C> {
    fn now(&self) -> MonotonicNanos {
        let local = self.clock.now().get().saturating_sub(self.origin.get());
        MonotonicNanos::new(self.base.get().saturating_add(local))
    }
}

/// Submission capability issued exclusively by the simulation risk writer.
pub struct Submission {
    sequence: u64,
    pub(in crate::execution_runtime) intent: Intent,
    pub(in crate::execution_runtime) delivery: SimulatedSubmission,
}

impl Submission {
    pub fn sequence(&self) -> u64 {
        self.sequence
    }
    pub fn approval(&self) -> &SimulatedHandoff {
        &self.delivery.approval
    }
    pub fn signing_digest(&self) -> Option<[u8; 32]> {
        self.delivery.signed.as_ref().map(SignedAction::digest)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TransportStopped;

/// The offline transport is owned by the driver. Implementations must do
/// bounded work, return immediately and wake the scheduler on capacity or
/// outcome changes. A successful offer transfers the submission exactly once.
pub trait SimulationTransport {
    fn ready(&mut self, lane: Lane) -> bool;
    fn try_submit(&mut self, lane: Lane, submission: Submission) -> Result<(), TransportStopped>;
    fn poll_outcome(&mut self, lane: Lane) -> Option<(u64, TransportOutcome)>;
}

/// Runs the simulated transport on the same pair of bounded worker queues as
/// the signed adapter. Each lane retains one result slot until polled.
pub struct SimulatedWorkers {
    workers: ProtectedWorkers<Submission, TransportOutcome>,
    pending: [Option<(u64, WorkerResponse<TransportOutcome>)>; 2],
}

impl SimulatedWorkers {
    pub fn start(
        changed: Arc<Notify>,
        ordinary: impl FnMut(Submission) -> TransportOutcome + Send + 'static,
        emergency: impl FnMut(Submission) -> TransportOutcome + Send + 'static,
    ) -> io::Result<Self> {
        let workers = ProtectedWorkers::start(ordinary, emergency, move || changed.notify_one())?;
        Ok(Self {
            workers,
            pending: [None, None],
        })
    }
}

impl SimulationTransport for SimulatedWorkers {
    fn ready(&mut self, lane: Lane) -> bool {
        lane != Lane::Control && self.pending[lane as usize].is_none()
    }

    fn try_submit(&mut self, lane: Lane, submission: Submission) -> Result<(), TransportStopped> {
        if !self.ready(lane) {
            return Err(TransportStopped);
        }
        let sequence = submission.sequence();
        let response = self
            .workers
            .try_submit(lane == Lane::Emergency, submission)
            .map_err(|_| TransportStopped)?;
        self.pending[lane as usize] = Some((sequence, response));
        Ok(())
    }

    fn poll_outcome(&mut self, lane: Lane) -> Option<(u64, TransportOutcome)> {
        let (sequence, response) = self.pending.get_mut(lane as usize)?.as_ref()?;
        let outcome = match response.poll() {
            Ok(None) => return None,
            Ok(Some(outcome)) => outcome,
            Err(_) => TransportOutcome::Unknown,
        };
        let sequence = *sequence;
        self.pending[lane as usize] = None;
        Some((sequence, outcome))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TransportOutcome {
    Answer(ExecutionEvent),
    Unknown,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Admission {
    Started(u64),
    IdentityRefillPending,
}

/// Operator-facing durability of the manual halt. A request is applied in
/// memory before this call returns: the runtime latch refuses ordinary
/// authorization and activation in every state except `Inactive`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HaltDurability {
    /// No manual halt is applied, or a durable reset cleared it.
    Inactive,
    /// Applied in memory. Control queue backpressure deferred its WAL record;
    /// the writer retries it. A process loss now loses the latch.
    AppliedUnqueued,
    /// Applied in memory and queued under this ordinal without a receipt.
    /// A process loss can still lose the latch.
    PersistencePending(u64),
    /// The receipt for this ordinal was verified. Replay restores the latch.
    Durable(u64),
    /// The record could not be admitted or its prefix failed. The latch
    /// holds this process; a restart starts held but without the latch.
    PersistenceFailed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExecutionStage {
    Idle,
    IntentPending,
    SigningPending,
    HandoffPending,
    TransportCapacity,
}

type Signed = (Action, SignedAction, SigningEvidence);

struct SigningJob {
    action: Action,
    nonce: u64,
    expiry: u64,
    reply: SyncSender<Result<Signed, ExchangeError>>,
}

struct Signer {
    lanes: [SyncSender<SigningJob>; 2],
}

impl Signer {
    fn start(signer: &Arc<TestnetSigner>, changed: &Arc<Notify>) -> Result<Self, Error> {
        let start = |name| {
            let (send, receive) = mpsc::sync_channel::<SigningJob>(1);
            let signer = Arc::clone(signer);
            let changed = Arc::clone(changed);
            thread::Builder::new()
                .name(name)
                .spawn(move || {
                    while let Ok(job) = receive.recv() {
                        let result = signer
                            .sign(
                                TestnetSigning::testnet(),
                                &job.action,
                                job.nonce,
                                job.expiry,
                            )
                            .map(|signed| {
                                let evidence = SigningEvidence {
                                    signer: signer.address().bytes(),
                                    digest: signed.digest(),
                                    expires_after: job.expiry,
                                };
                                (job.action, signed, evidence)
                            });
                        let _ = job.reply.send(result);
                        changed.notify_one();
                    }
                })
                .map_err(JournalError::from)?;
            Ok::<_, Error>(send)
        };
        Ok(Self {
            lanes: [
                start("execution-signing".into())?,
                start("emergency-signing".into())?,
            ],
        })
    }

    fn offer(
        &self,
        lane: Lane,
        action: Action,
        intent: Intent,
        expiry: u64,
    ) -> Result<Option<Receiver<Result<Signed, ExchangeError>>>, Error> {
        let (reply, result) = mpsc::sync_channel(1);
        match self.lanes[lane as usize].try_send(SigningJob {
            action,
            nonce: intent.nonce,
            expiry,
            reply,
        }) {
            Ok(()) => Ok(Some(result)),
            Err(TrySendError::Full(_)) => Ok(None),
            Err(TrySendError::Disconnected(_)) => Err(Error::State("signing worker stopped")),
        }
    }
}

struct Receipt {
    sequence: u64,
    lane: Lane,
    kind: Kind,
    bytes: Arc<[u8]>,
    pending: PendingCommit,
}

pub(super) enum Stage {
    Idle,
    Intent {
        sequence: u64,
        expiry: u64,
    },
    Signing(Receiver<Result<Signed, ExchangeError>>),
    Signed(Option<Signed>),
    Marker {
        sequence: u64,
        bytes: Arc<[u8]>,
        signed: Option<Signed>,
    },
}

/// How a queued record is charged to the admission ledger.
#[derive(Clone, Copy)]
enum Charge {
    Plain,
    /// An intent and the reservation of its follow-up records.
    Intent,
    /// A follow-up within the reservation of the intent on this lane.
    Reserved(Lane, Part),
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Shutdown {
    Running,
    Halt,
    Revoke,
    Settle,
    Recorded,
}

/// The running offline writer. Bootstrap and destruction may wait for storage.
/// Every writer method uses bounded, non-blocking work.
pub struct ExecutionRuntime {
    pub(in crate::execution_runtime) core: Coordinator,
    signer: Signer,
    receipts: VecDeque<Receipt>,
    occupied: [usize; 3],
    durable: u64,
    refill: [Option<u64>; 3],
    pub(super) stage: Stage,
    shutdown: Shutdown,
    unanswered: [Option<Fact>; 2],
    deadlines: [Option<MonotonicNanos>; 2],
    /// Follow-up reservation of the intent prepared or in flight per lane.
    lifecycle: [Option<Reservation>; 2],
    halt: HaltDurability,
}

impl ExecutionRuntime {
    pub fn create(
        path: &Path,
        config: RuntimeConfig,
        actions: BtcActions,
        signer: TestnetSigner,
    ) -> Result<Self, Error> {
        Self::start(Coordinator::create(path, config, actions, signer, None)?)
    }

    pub fn reopen(
        path: &Path,
        config: RuntimeConfig,
        actions: BtcActions,
        signer: TestnetSigner,
    ) -> Result<Self, Error> {
        Self::start(Coordinator::open(path, config, actions, signer, None)?)
    }

    pub(super) fn start(core: Coordinator) -> Result<Self, Error> {
        let signer = Signer::start(&core.signer, &core.journal.notification())?;
        let capacity = core.runtime.profile.queues.into_iter().sum();
        let halt = match core.runtime.last_halt {
            Some(ordinal) => HaltDurability::Durable(ordinal),
            None => HaltDurability::Inactive,
        };
        Ok(Self {
            lifecycle: [None, None],
            halt,
            durable: core.sequence,
            core,
            signer,
            receipts: VecDeque::with_capacity(capacity),
            occupied: [0; 3],
            refill: [None; 3],
            stage: Stage::Idle,
            shutdown: Shutdown::Running,
            unanswered: [None; 2],
            deadlines: [None; 2],
        })
    }

    pub fn writer(&self) -> &RiskEngine {
        &self.core.runtime.risk
    }

    pub fn time(&self) -> MonotonicNanos {
        self.core.runtime.at
    }

    /// Retain the notification across each drain. Producers may coalesce wakes.
    pub fn notification(&self) -> Arc<Notify> {
        self.core.journal.notification()
    }

    pub fn stage(&self) -> ExecutionStage {
        match self.stage {
            Stage::Idle => ExecutionStage::Idle,
            Stage::Intent { .. } => ExecutionStage::IntentPending,
            Stage::Signing(_) => ExecutionStage::SigningPending,
            Stage::Signed(_) => ExecutionStage::SigningPending,
            Stage::Marker { sequence, .. } if sequence <= self.durable => {
                ExecutionStage::TransportCapacity
            }
            Stage::Marker { .. } => ExecutionStage::HandoffPending,
        }
    }

    pub fn next_deadline(&self) -> Option<MonotonicNanos> {
        self.deadlines
            .into_iter()
            .flatten()
            .chain(
                self.core
                    .runtime
                    .prepared
                    .as_ref()
                    .map(|(_, intent, _)| MonotonicNanos::new(intent.expires_ns)),
            )
            .min()
    }

    pub fn is_durable(&mut self) -> Result<bool, Error> {
        self.poll_receipts()?;
        self.flush_halt(self.core.runtime.at)?;
        Ok(self.receipts.is_empty())
    }

    /// Durability of the manual halt. `Durable` is reported only after the
    /// receipt for that exact record has been verified.
    pub fn halt_status(&mut self) -> HaltDurability {
        let _ = self.poll_receipts();
        self.halt
    }

    /// Current WAL admission accounting.
    pub fn ledger(&self) -> crate::execution_journal::LedgerState {
        self.core.journal.ledger()
    }

    /// Applies the manual halt in memory, then queues its record. Queue
    /// backpressure defers the record; any other refusal leaves the process
    /// held with `PersistenceFailed`.
    pub fn try_halt(&mut self, now: MonotonicNanos) -> Result<HaltDurability, Error> {
        self.request_halt(now)?;
        Ok(self.halt)
    }

    fn request_halt(&mut self, now: MonotonicNanos) -> Result<Option<EventOutcome>, Error> {
        self.check_time(now)?;
        self.core.runtime.activation = false;
        self.core.runtime.manual_hold = true;
        match self.try_record(Entry::Halt, now) {
            Ok(outcome) => {
                self.halt = HaltDurability::PersistencePending(self.core.sequence);
                let _ = self.poll_receipts();
                Ok(outcome)
            }
            Err(Error::Journal(JournalError::Backpressure(_))) => {
                self.halt = HaltDurability::AppliedUnqueued;
                Ok(None)
            }
            Err(error) => {
                self.halt = HaltDurability::PersistenceFailed;
                Err(error)
            }
        }
    }

    fn flush_halt(&mut self, now: MonotonicNanos) -> Result<(), Error> {
        if self.halt == HaltDurability::AppliedUnqueued {
            self.request_halt(now.max(self.core.runtime.at))?;
        }
        Ok(())
    }

    pub fn try_start_shutdown(&mut self, now: MonotonicNanos) -> Result<(), Error> {
        self.check_time(now)?;
        if self.shutdown == Shutdown::Running {
            self.shutdown = Shutdown::Halt;
            self.core.runtime.activation = false;
        }
        if self.shutdown == Shutdown::Halt {
            self.retire(now)?;
            self.request_halt(now)?;
            if self.halt == HaltDurability::AppliedUnqueued {
                return Err(JournalError::Backpressure(Lane::Control).into());
            }
            self.shutdown = Shutdown::Revoke;
        }
        if self.shutdown == Shutdown::Revoke {
            self.try_revoke_market(now)?;
            self.shutdown = Shutdown::Settle;
        }
        if self.shutdown == Shutdown::Settle {
            for (sequence, _) in self.core.runtime.inflight.into_iter().flatten() {
                self.try_timeout(sequence, now)?;
            }
        }
        Ok(())
    }

    pub fn try_record_shutdown(
        &mut self,
        now: MonotonicNanos,
        transport_failed: bool,
    ) -> Result<ShutdownDisposition, Error> {
        if self.shutdown != Shutdown::Settle {
            return Err(Error::State(
                "shutdown disposition requires a revoked runtime",
            ));
        }
        let state = self.writer().state();
        let disposition = if transport_failed {
            ShutdownDisposition::TransportFailure
        } else if self.stage() == ExecutionStage::Idle
            && self.core.runtime.inflight.iter().all(Option::is_none)
            && state.orders().retained() == 0
            && state.placement_block().is_none()
        {
            ShutdownDisposition::Settled
        } else {
            ShutdownDisposition::Unresolved
        };
        self.try_record(Entry::ShutdownResult { disposition }, now)?;
        self.shutdown = Shutdown::Recorded;
        Ok(disposition)
    }

    pub fn try_begin_restatement(
        &mut self,
        manifest: RestatementManifest,
        now: MonotonicNanos,
    ) -> Result<u64, Error> {
        self.core.runtime.check_manifest(manifest)?;
        let manifest = ManifestRecord::encode(manifest)?;
        self.try_record(Entry::RestatementManifest { manifest }, now)?;
        Ok(self.core.sequence)
    }

    pub fn try_append_restatement(
        &mut self,
        start: u64,
        chunk: RestatementChunk,
        now: MonotonicNanos,
    ) -> Result<(), Error> {
        self.core.runtime.check_draft_chunk(start, chunk)?;
        self.try_record(
            Entry::RestatementChunk {
                start,
                chunk: ChunkRecord::encode(chunk),
            },
            now,
        )?;
        Ok(())
    }

    pub fn try_commit_restatement(
        &mut self,
        start: u64,
        now: MonotonicNanos,
    ) -> Result<Option<EventOutcome>, Error> {
        self.core.runtime.check_draft_complete(start)?;
        self.check_time(now)?;
        // Preflight the commit with the evidence the writer would apply.
        let draft = self
            .core
            .runtime
            .restatement
            .take()
            .ok_or(Error::State("restatement record has no matching start"))?;
        let RestatementDraft {
            start: draft_start,
            session,
            executions,
            fundings,
            orders,
            evidence,
        } = draft;
        let event = RiskEvent::PrivateFact {
            session,
            input: Input::Restate(Box::new(evidence)),
        };
        let verdict = self.core.runtime.risk.preflight(&event, now);
        let RiskEvent::PrivateFact {
            input: Input::Restate(evidence),
            ..
        } = event
        else {
            unreachable!("constructed above")
        };
        self.core.runtime.restatement = Some(RestatementDraft {
            start: draft_start,
            session,
            executions,
            fundings,
            orders,
            evidence: *evidence,
        });
        if let Preflight::Refuse(rejection) = verdict {
            return Err(Error::Risk(rejection));
        }
        self.try_record(Entry::RestatementCommit { start }, now)
    }

    pub fn try_reconstruct_writer(&mut self, now: MonotonicNanos) -> Result<(), Error> {
        self.check_time(now)?;
        if self.core.runtime.inflight.iter().any(Option::is_some) {
            return Err(Error::State(
                "settle pending handoff before writer reconstruction",
            ));
        }
        // A refused reconstruction is never journaled.
        self.core.runtime.risk.reconstruction_preflight(now)?;
        self.core
            .journal
            .check_bytes(&[(Budget::Protected, UNSENT_BOUND)])?;
        self.retire(now)?;
        self.try_record(Entry::ReconstructWriter, now).map(|_| ())
    }

    pub fn try_observe(
        &mut self,
        input: RiskEvent,
        now: MonotonicNanos,
    ) -> Result<Option<EventOutcome>, Error> {
        if matches!(input, RiskEvent::Activate) && self.shutdown != Shutdown::Running {
            return Err(Error::State("shutdown holds activation"));
        }
        if matches!(input, RiskEvent::Activate) && self.core.runtime.manual_hold {
            return Err(Error::State("manual halt holds activation"));
        }
        if matches!(input, RiskEvent::Halt) {
            return self.request_halt(now);
        }
        if matches!(input, RiskEvent::ResetManualHalt)
            && matches!(
                self.halt,
                HaltDurability::AppliedUnqueued | HaltDurability::PersistenceFailed
            )
        {
            return Err(Error::State("manual halt record is not queued"));
        }
        if matches!(input, RiskEvent::QueueFault) {
            self.core.runtime.activation = false;
        }
        self.check_time(now)?;
        self.flush_halt(now)?;
        // Never journal an input the writer would refuse without effect.
        if let Preflight::Refuse(rejection) = self.core.runtime.risk.preflight(&input, now) {
            return Err(Error::Risk(rejection));
        }
        let reset = matches!(input, RiskEvent::ResetManualHalt);
        let entry = Entry::from_event(input)?;
        let outcome = self.try_record(entry, now)?;
        if reset && outcome == Some(EventOutcome::Observed) {
            self.core.runtime.manual_hold = false;
            self.halt = HaltDurability::Inactive;
        }
        Ok(outcome)
    }

    pub fn try_revoke_market(&mut self, now: MonotonicNanos) -> Result<(), Error> {
        self.core.runtime.risk.gate().revoke();
        self.try_record(Entry::RevokeMarket, now).map(|_| ())
    }

    pub(super) fn try_record(
        &mut self,
        entry: Entry,
        now: MonotonicNanos,
    ) -> Result<Option<EventOutcome>, Error> {
        self.check_time(now)?;
        self.poll_receipts()?;
        // Once the marker entered the ordered WAL, replay will consider the
        // handoff possible before this input. Match that ordering locally.
        let benign_for_cancel = self
            .core
            .runtime
            .prepared
            .as_ref()
            .is_some_and(|(_, intent, _)| intent.command.is_cancel())
            && matches!(
                entry,
                Entry::Halt | Entry::RevokeMarket | Entry::Market { .. } | Entry::Valuation { .. }
            );
        if matches!(self.stage, Stage::Marker { .. })
            && !matches!(entry, Entry::Timer)
            && !benign_for_cancel
        {
            self.retire(now)?;
        }
        let budget = entry.budget(entry.input_lane());
        let event = Event {
            ns: now.get(),
            entry,
        };
        let (sequence, _) = self.queue(&event, budget, Charge::Plain)?;
        self.apply(sequence, event)
    }

    pub fn try_propose(
        &mut self,
        proposal: Proposal,
        now: MonotonicNanos,
        wall_ms: u64,
        bounds: BlockTimeBounds,
        expires_after: u64,
    ) -> Result<Admission, Error> {
        let command = Command::exact(proposal, self.core.runtime.profile.trading.instrument)?;
        self.propose(command, now, wall_ms, bounds, expires_after)
    }

    pub(super) fn propose(
        &mut self,
        command: Command,
        now: MonotonicNanos,
        wall_ms: u64,
        bounds: BlockTimeBounds,
        expires_after: u64,
    ) -> Result<Admission, Error> {
        self.check_time(now)?;
        self.poll_receipts()?;
        self.flush_halt(now)?;
        // The in-memory latch refuses ordinary work before any record.
        if self.core.runtime.manual_hold && !command.is_cancel() {
            return Err(Error::State("manual halt holds ordinary execution"));
        }
        let lane = command.lane();
        if self.shutdown == Shutdown::Recorded
            || (self.shutdown != Shutdown::Running && lane != Lane::Emergency)
        {
            return Err(Error::State("shutdown holds ordinary execution"));
        }
        if self.core.runtime.inflight[lane as usize].is_some() {
            return Err(JournalError::Backpressure(lane).into());
        }
        if !matches!(self.stage, Stage::Idle) {
            let ordinary = self
                .core
                .runtime
                .prepared
                .as_ref()
                .is_some_and(|(_, intent, _)| intent.command.lane() == Lane::Ordinary);
            if lane != Lane::Emergency || !ordinary {
                return Err(JournalError::Backpressure(lane).into());
            }
            self.retire(now)?;
        }
        if self.core.runtime.legacy.is_none() {
            let space = IdentitySpace::for_command(command);
            if !self.ensure_range(space, now)? {
                return Ok(Admission::IdentityRefillPending);
            }
        }
        let nonce = nonce::candidate(self.core.runtime.nonce, wall_ms, bounds)
            .map_err(|_| Error::State("nonce refused"))?;
        if expires_after <= nonce {
            return Err(Error::State("signing expiry precedes nonce"));
        }
        let budget = lane_budget(lane);
        self.check_space(budget)?;
        // Establish the intent and every follow-up record before the writer
        // authorizes anything. A refusal here changes no state.
        let bounds = lifecycle(lane);
        self.core.journal.check_bytes(&[
            (budget, INTENT_BOUND),
            (budget, bounds.marker),
            (budget, bounds.response),
            (bounds.unsent_budget, bounds.unsent),
        ])?;
        self.core.runtime.at = now;
        let (intent, permit) = self.core.runtime.derive_intent(command, nonce)?;
        let event = Event {
            ns: now.get(),
            entry: Entry::Intent { intent },
        };
        match self.queue(&event, budget, Charge::Intent) {
            Ok((sequence, _)) => {
                self.core.runtime.nonce = Some(nonce);
                self.core.runtime.prepared = Some((sequence, intent, permit));
                self.stage = Stage::Intent {
                    sequence,
                    expiry: expires_after,
                };
                Ok(Admission::Started(sequence))
            }
            Err(error) => {
                // The admission check above makes a refusal here an invariant
                // violation or a worker failure.
                self.core.runtime.risk.abandon(permit, now)?;
                self.fail_closed();
                Err(error)
            }
        }
    }

    /// Drains ready work and returns at the next external dependency. Drivers
    /// should call this on input, worker wake, capacity change and timer expiry.
    pub fn advance(
        &mut self,
        now: MonotonicNanos,
        wall_ms: u64,
        bounds: BlockTimeBounds,
        transport: &mut impl SimulationTransport,
    ) -> Result<(), Error> {
        self.check_time(now)?;
        self.poll_receipts()?;
        self.flush_halt(now)?;
        self.poll_outcomes(now, transport)?;
        loop {
            let Some((intent_sequence, intent, permit)) = self.core.runtime.prepared.as_ref()
            else {
                return Ok(());
            };
            let (intent_sequence, intent) = (*intent_sequence, *intent);
            let lane = intent.command.lane();
            if (!self.core.runtime.activation && !intent.command.is_cancel())
                || self.core.runtime.risk.permit_status(permit, now).is_err()
            {
                return self.retire(now);
            }
            match &mut self.stage {
                Stage::Idle => return Err(Error::State("prepared intent has no execution stage")),
                Stage::Intent { sequence, .. } if *sequence > self.durable => return Ok(()),
                Stage::Intent { .. } if intent.command.is_amend() => {
                    self.stage = Stage::Signed(None)
                }
                Stage::Intent { expiry, .. } => {
                    let action = self
                        .core
                        .runtime
                        .actions
                        .from_prepared(self.core.runtime.risk.prepared_execution(permit)?)?;
                    let Some(result) = self.signer.offer(lane, action, intent, *expiry)? else {
                        return Ok(());
                    };
                    self.stage = Stage::Signing(result);
                }
                Stage::Signing(result) => match result.try_recv() {
                    Ok(Ok(signed)) => self.stage = Stage::Signed(Some(signed)),
                    Ok(Err(error)) => {
                        self.retire(now)?;
                        return Err(error.into());
                    }
                    Err(TryRecvError::Empty) => return Ok(()),
                    Err(TryRecvError::Disconnected) => {
                        self.retire(now)?;
                        return Err(Error::State("signing worker stopped"));
                    }
                },
                Stage::Signed(_) => {
                    if self.check_space(lane_budget(lane)).is_err() {
                        return Ok(());
                    }
                    let Stage::Signed(signed) = std::mem::replace(&mut self.stage, Stage::Idle)
                    else {
                        unreachable!()
                    };
                    let entry = signed.as_ref().map_or(
                        Entry::Handoff { intent_sequence },
                        |(_, _, signing)| Entry::SignedHandoff {
                            intent_sequence,
                            signing: *signing,
                        },
                    );
                    let event = Event {
                        ns: now.get(),
                        entry,
                    };
                    match self.queue(
                        &event,
                        lane_budget(lane),
                        Charge::Reserved(lane, Part::Marker),
                    ) {
                        Ok((sequence, bytes)) => {
                            // A possible handoff can no longer retire unsent.
                            self.release(lane, Part::Unsent)?;
                            self.core.runtime.at = now;
                            self.stage = Stage::Marker {
                                sequence,
                                bytes,
                                signed,
                            };
                        }
                        Err(error) => {
                            self.stage = Stage::Signed(signed);
                            return Err(error);
                        }
                    }
                }
                Stage::Marker { sequence, .. } if *sequence > self.durable => return Ok(()),
                Stage::Marker { signed, .. } => {
                    if (!intent.command.is_cancel() && !self.receipts.is_empty())
                        || !transport.ready(lane)
                    {
                        return Ok(());
                    }
                    if signed
                        .as_ref()
                        .is_some_and(|(_, _, signing)| wall_ms >= signing.expires_after)
                        || nonce::candidate(None, intent.nonce, bounds).is_err()
                    {
                        return self.retire(now);
                    }
                    let Stage::Marker { bytes, signed, .. } =
                        std::mem::replace(&mut self.stage, Stage::Idle)
                    else {
                        unreachable!()
                    };
                    self.core.runtime.at = now;
                    let result = self
                        .core
                        .validate_and_consume(intent_sequence, &bytes, signed);
                    match result {
                        Ok((sequence, delivery)) => {
                            if transport
                                .try_submit(
                                    lane,
                                    Submission {
                                        sequence,
                                        intent,
                                        delivery,
                                    },
                                )
                                .is_err()
                            {
                                self.unanswered[lane as usize] = Some(intent.timeout()?);
                            } else {
                                let duration = self.core.runtime.profile.outcome_timeout;
                                let nanos = u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX);
                                self.deadlines[lane as usize] =
                                    Some(MonotonicNanos::new(now.get().saturating_add(nanos)));
                            }
                        }
                        Err(_) if self.core.runtime.inflight[lane as usize].is_some() => {
                            self.unanswered[lane as usize] = Some(intent.timeout()?);
                        }
                        Err(error) => {
                            self.fail_closed();
                            return Err(error);
                        }
                    }
                    return self.poll_outcomes(now, transport);
                }
            }
        }
    }

    pub fn try_timeout(&mut self, sequence: u64, now: MonotonicNanos) -> Result<(), Error> {
        self.check_time(now)?;
        let (_, intent) = self.core.runtime.cut(sequence)?;
        let lane = intent.command.lane();
        self.unanswered[lane as usize].get_or_insert(intent.timeout()?);
        self.flush_outcome(lane, now)
    }

    fn ensure_range(&mut self, space: IdentitySpace, now: MonotonicNanos) -> Result<bool, Error> {
        let slot = space as usize;
        if let Some(sequence) = self.refill[slot] {
            if sequence > self.durable {
                return Ok(false);
            }
            self.refill[slot] = None;
        }
        let runtime = &self.core.runtime;
        let (cursor, ceiling) = runtime.identity_cursor(space);
        let cursor = cursor
            .filter(|cursor| *cursor <= ceiling)
            .ok_or(Error::State("identity space exhausted"))?;
        if runtime.identity_available(space, Some(cursor)) {
            return Ok(true);
        }
        let through = match space {
            IdentitySpace::Emergency => cursor,
            _ => cursor.saturating_add(63).min(ceiling),
        };
        let lane = space.lane();
        let event = Event {
            ns: now.get(),
            entry: Entry::IdentityRange { space, through },
        };
        let (sequence, _) = self.queue(&event, lane_budget(lane), Charge::Plain)?;
        self.apply(sequence, event)?;
        self.refill[slot] = Some(sequence);
        Ok(false)
    }

    fn retire(&mut self, now: MonotonicNanos) -> Result<(), Error> {
        let mut uncertain = None;
        if let Some((sequence, intent, _)) = self.core.runtime.prepared.as_ref() {
            let (sequence, intent) = (*sequence, *intent);
            match self.stage {
                Stage::Marker { .. } => {
                    let (_, permit) = self.core.runtime.mark_possible(sequence)?;
                    self.core
                        .runtime
                        .risk
                        .restore_possible_handoff(permit, now)?;
                    let lane = intent.command.lane();
                    self.core.runtime.inflight[lane as usize] = Some((sequence, intent));
                    self.unanswered[lane as usize] = Some(intent.timeout()?);
                    self.core.runtime.at = now;
                    uncertain = Some(lane);
                }
                _ => {
                    let event = Event {
                        ns: now.get(),
                        entry: Entry::Unsent {
                            intent_sequence: sequence,
                        },
                    };
                    let lane = intent.command.lane();
                    let charge = if self.core.runtime.legacy.is_some() {
                        Charge::Plain
                    } else {
                        Charge::Reserved(lane, Part::Unsent)
                    };
                    let (ordinal, _) = self.queue(&event, Budget::Protected, charge)?;
                    if self.core.runtime.legacy.is_none() {
                        self.release(lane, Part::Marker)?;
                        self.release(lane, Part::Response)?;
                        self.settle(lane)?;
                    }
                    self.apply(ordinal, event)?;
                }
            }
        }
        self.stage = Stage::Idle;
        if let Some(lane) = uncertain {
            self.flush_outcome(lane, now)?;
        }
        Ok(())
    }

    fn poll_outcomes(
        &mut self,
        now: MonotonicNanos,
        transport: &mut impl SimulationTransport,
    ) -> Result<(), Error> {
        for lane in [Lane::Emergency, Lane::Ordinary] {
            let index = lane as usize;
            if self.unanswered[index].is_none()
                && let Some((sequence, outcome)) = transport.poll_outcome(lane)
            {
                let Ok((_, intent)) = self.core.runtime.cut(sequence) else {
                    // A late worker completion after local timeout cannot
                    // override subsequent private facts or reuse a slot.
                    continue;
                };
                if intent.command.lane() != lane {
                    self.fail_closed();
                    return Err(Error::State(
                        "transport returned an outcome on the wrong lane",
                    ));
                }
                self.unanswered[index] = Some(match outcome {
                    TransportOutcome::Unknown => intent.timeout()?,
                    TransportOutcome::Answer(fact) => Fact::from_execution(fact),
                });
            }
            if self.deadlines[index].is_some_and(|deadline| deadline <= now)
                && self.unanswered[index].is_none()
                && let Some((_, intent)) = self.core.runtime.inflight[index]
            {
                self.unanswered[index] = Some(intent.timeout()?);
            }
            self.flush_outcome(lane, now)?;
        }
        Ok(())
    }

    fn flush_outcome(&mut self, lane: Lane, now: MonotonicNanos) -> Result<(), Error> {
        let index = lane as usize;
        let Some(fact) = self.unanswered[index] else {
            return Ok(());
        };
        let (intent_sequence, intent) = self.core.runtime.inflight[index]
            .ok_or(Error::State("outcome has no pending handoff"))?;
        if !correlates(intent, fact) {
            self.unanswered[index] = Some(intent.timeout()?);
            self.fail_closed();
            return Err(Error::State("outcome mismatches the handoff"));
        }
        if matches!(self.stage, Stage::Marker { .. }) {
            self.retire(now)?;
        }
        // The outcome record reserved by the handoff must accept the response.
        let session = NonZeroU64::new(intent.private_session)
            .ok_or(Error::State("invalid private session"))?;
        let response = response_event(fact, session, self.core.runtime.profile.trading.currency)?;
        if let Preflight::Refuse(rejection) = self.core.runtime.risk.preflight(&response, now) {
            self.fail_closed();
            return Err(Error::Risk(rejection));
        }
        let event = Event {
            ns: now.get(),
            entry: Entry::Response {
                intent_sequence,
                fact,
            },
        };
        let charge = if self.lifecycle[index].is_some() || self.core.runtime.legacy.is_none() {
            Charge::Reserved(lane, Part::Response)
        } else {
            Charge::Plain
        };
        match self.queue(&event, lane_budget(lane), charge) {
            Ok((ordinal, _)) => {
                if matches!(charge, Charge::Reserved(..)) {
                    self.settle(lane)?;
                }
                self.apply(ordinal, event)?;
                self.unanswered[index] = None;
                self.deadlines[index] = None;
            }
            Err(Error::Journal(JournalError::Backpressure(_))) => {}
            Err(error) => return Err(error),
        }
        Ok(())
    }

    fn release(&mut self, lane: Lane, part: Part) -> Result<(), Error> {
        let reservation = self.lifecycle[lane as usize]
            .as_mut()
            .ok_or(JournalError::Invariant("missing lifecycle reservation"))?;
        if reservation.holds(part) {
            self.core.journal.release(reservation, part)?;
        }
        Ok(())
    }

    /// Drops a lifecycle reservation once every part was used or released.
    fn settle(&mut self, lane: Lane) -> Result<(), Error> {
        if self.lifecycle[lane as usize]
            .as_ref()
            .is_some_and(|reservation| !reservation.is_settled())
        {
            self.fail_closed();
            return Err(JournalError::Invariant("lifecycle reservation leaked").into());
        }
        self.lifecycle[lane as usize] = None;
        Ok(())
    }

    fn check_time(&self, now: MonotonicNanos) -> Result<(), Error> {
        if now < self.core.runtime.at {
            return Err(Error::State("execution time went backwards"));
        }
        Ok(())
    }

    fn check_space(&self, budget: Budget) -> Result<(), Error> {
        if self.core.admission_failed || self.core.journal.is_faulted() {
            return Err(JournalError::Faulted.into());
        }
        let lane = budget.lane();
        if self.occupied[lane as usize] >= slot_ceiling(self.core.runtime.profile.queues, budget) {
            return Err(JournalError::Backpressure(lane).into());
        }
        Ok(())
    }

    /// Queues one record. An ordinal is assigned only after admission
    /// succeeded; an expected refusal leaves the writer and worker healthy.
    fn queue(
        &mut self,
        event: &Event,
        budget: Budget,
        charge: Charge,
    ) -> Result<(u64, Arc<[u8]>), Error> {
        self.check_space(budget)?;
        let sequence = self
            .core
            .sequence
            .checked_add(1)
            .ok_or(Error::State("journal ordinal exhausted"))?;
        let kind = event.entry.kind();
        let bytes = encode(event)?;
        let journal = &mut self.core.journal;
        let lane = budget.lane();
        let result = match charge {
            Charge::Plain => journal.try_append(kind, budget, Arc::clone(&bytes)),
            Charge::Intent => {
                let bounds = lifecycle(lane);
                if bytes.len() > INTENT_BOUND {
                    Err(JournalError::Invariant("intent exceeds its bound"))
                } else {
                    journal
                        .try_append_lifecycle(kind, budget, Arc::clone(&bytes), bounds)
                        .map(|(pending, reservation)| {
                            self.lifecycle[lane as usize] = Some(reservation);
                            pending
                        })
                }
            }
            Charge::Reserved(owner, part) => match self.lifecycle[owner as usize].as_mut() {
                Some(reservation) => {
                    journal.try_append_reserved(kind, Arc::clone(&bytes), reservation, part)
                }
                None => Err(JournalError::Invariant("missing lifecycle reservation")),
            },
        };
        let pending = result.map_err(|error| {
            if !error.is_admission_refusal() {
                self.fail_closed();
            }
            Error::Journal(error)
        })?;
        self.core.sequence = sequence;
        self.occupied[lane as usize] += 1;
        self.receipts.push_back(Receipt {
            sequence,
            lane,
            kind,
            bytes: Arc::clone(&bytes),
            pending,
        });
        Ok((sequence, bytes))
    }

    fn apply(&mut self, sequence: u64, event: Event) -> Result<Option<EventOutcome>, Error> {
        let result = self.core.runtime.apply(sequence, event);
        if result.is_err()
            && !matches!(
                result,
                Err(Error::Risk(mm_engine::risk::Rejection::JournalFull))
            )
        {
            self.fail_closed();
        }
        result
    }

    fn poll_receipts(&mut self) -> Result<(), Error> {
        if self.core.admission_failed || self.core.journal.is_faulted() {
            self.fail_closed();
            return Err(JournalError::Faulted.into());
        }
        while let Some(receipt) = self.receipts.front() {
            let commit = match receipt.pending.poll() {
                Ok(Some(commit)) => commit,
                Ok(None) => return Ok(()),
                Err(error) => {
                    self.fail_closed();
                    return Err(error.into());
                }
            };
            if !self.core.journal.recognizes(&commit, receipt.kind)
                || !commit.matches_record(
                    receipt.sequence,
                    receipt.kind,
                    receipt.lane,
                    &receipt.bytes,
                )
            {
                self.fail_closed();
                return Err(Error::Receipt);
            }
            self.durable = receipt.sequence;
            self.occupied[receipt.lane as usize] -= 1;
            self.receipts.pop_front();
            if let HaltDurability::PersistencePending(ordinal) = self.halt
                && ordinal <= self.durable
            {
                self.halt = HaltDurability::Durable(ordinal);
            }
        }
        Ok(())
    }

    fn fail_closed(&mut self) {
        self.core.admission_failed = true;
        self.core.runtime.activation = false;
        self.core.runtime.risk.gate().revoke();
        if matches!(
            self.halt,
            HaltDurability::AppliedUnqueued | HaltDurability::PersistencePending(_)
        ) {
            self.halt = HaltDurability::PersistenceFailed;
        }
    }
}
