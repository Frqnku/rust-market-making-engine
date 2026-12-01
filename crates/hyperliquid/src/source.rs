//! The market data source: single owner of the connection, state machine,
//! generation, deduplication and reconnect state.
//!
//! `Disconnected → Connecting → Subscribing → AwaitingSnapshot → Live`
//!
//! Every failure revokes the generation gate before anything else happens. A
//! new generation needs a matching acknowledgement and a first valid snapshot.

use crate::backoff::{Backoff, Jitter};
use crate::book::{BookBuffer, BookError, decode_book, validate_book};
use crate::clock::{StepDetector, WallClock};
use crate::config::{BookProfile, ConfigError, FeedConfig};
use crate::gate::FeedGate;
use crate::metadata::InstrumentMetadata;
use crate::stats::FeedStats;
use crate::transport::{Connection, Connector, Frame, TransportError, Utf8Bytes};
use crate::wire::{Inbound, PING_MESSAGE, decode_envelope, subscribe_message, verify_ack};
use mm_domain::UnixMillis;
use mm_engine::{
    CaptureMessage, Clock, FeedEvent, FeedRecord, GenerationEndReason as EndReason,
    MarketDataUpdate, MonotonicNanos,
};
use std::fmt;
use std::num::NonZeroU64;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, watch};
use tokio::time::{sleep, timeout};
use tracing::{debug, info, warn};

const CLOSE_TIMEOUT: Duration = Duration::from_millis(500);
/// Longest venue-provided text copied into a log line.
const LOG_DETAIL_BYTES: usize = 256;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SourceState {
    #[default]
    Disconnected,
    Connecting,
    Subscribing,
    AwaitingSnapshot,
    Live,
}

/// Supervision view of the source. Eligibility decisions use the gate.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SourceStatus {
    pub state: SourceState,
    pub generation: u64,
    pub last_end: Option<EndReason>,
}

/// Faults that end the run. A run ending with one is incomplete.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SourceError {
    CaptureOverflow,
    /// The capture owner stopped or reported a failure.
    CaptureClosed,
    ConsumerClosed,
    /// Venue sizes contradict the startup metadata. Restart to reload it.
    PrecisionMismatch,
    GenerationExhausted,
    SequenceExhausted,
    ShutdownTimeout,
    Encoding,
}

impl fmt::Display for SourceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::CaptureOverflow => "capture queue is full",
            Self::CaptureClosed => "capture owner failed or stopped",
            Self::ConsumerClosed => "market consumer stopped",
            Self::PrecisionMismatch => {
                "size precision contradicts instrument metadata; restart to reload it"
            }
            Self::GenerationExhausted => "generation counter exhausted",
            Self::SequenceExhausted => "sequence counter exhausted",
            Self::ShutdownTimeout => "capture did not accept shutdown records in time",
            Self::Encoding => "subscription request could not be encoded",
        })
    }
}

impl std::error::Error for SourceError {}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SourceSummary {
    pub generations: u64,
    pub last_record_seq: u64,
}

/// Bounded outputs and shared observability of one source.
pub struct SourceOutputs {
    pub market: mpsc::Sender<Arc<MarketDataUpdate>>,
    pub capture: mpsc::Sender<CaptureMessage>,
    pub gate: FeedGate,
    pub stats: Arc<FeedStats>,
    pub status: watch::Sender<SourceStatus>,
}

/// How a connected phase stopped.
#[derive(Debug)]
enum Exit {
    /// The generation ends and, unless shutting down, the source reconnects.
    End(EndReason),
    /// The run ends. A reason is recorded when the capture can still take it.
    Fatal(SourceError, Option<EndReason>),
}

impl Exit {
    /// A persistence failure: the capture can no longer complete, so the gate
    /// is latched for the session. Every other exit revokes the generation
    /// and lets the source reconnect or stop.
    const fn is_terminal_persistence(&self) -> bool {
        matches!(
            self,
            Self::Fatal(SourceError::CaptureOverflow | SourceError::CaptureClosed, _)
        )
    }
}

enum Interrupt {
    Shutdown,
    CaptureClosed,
    ConsumerClosed,
}

impl From<Interrupt> for Exit {
    fn from(interrupt: Interrupt) -> Self {
        match interrupt {
            Interrupt::Shutdown => Exit::End(EndReason::Shutdown),
            Interrupt::CaptureClosed => Exit::Fatal(SourceError::CaptureClosed, None),
            Interrupt::ConsumerClosed => {
                Exit::Fatal(SourceError::ConsumerClosed, Some(EndReason::Shutdown))
            }
        }
    }
}

/// Resolves on a shutdown request or when a downstream owner disappears.
async fn interrupted(
    shutdown: &mut watch::Receiver<bool>,
    capture: &mpsc::Sender<CaptureMessage>,
    market: &mpsc::Sender<Arc<MarketDataUpdate>>,
) -> Interrupt {
    tokio::select! {
        biased;
        () = capture.closed() => Interrupt::CaptureClosed,
        () = market.closed() => Interrupt::ConsumerClosed,
        // A dropped shutdown sender is also a shutdown request.
        () = async { let _ = shutdown.wait_for(|stop| *stop).await; } => Interrupt::Shutdown,
    }
}

/// State that exists only for one connection attempt.
struct Generation {
    id: NonZeroU64,
    last_sequence: u64,
    last_time: Option<UnixMillis>,
    live_since: Option<MonotonicNanos>,
    freshness_deadline: MonotonicNanos,
    next_ping: MonotonicNanos,
    /// Set while the single allowed heartbeat request is outstanding.
    pong_deadline: Option<MonotonicNanos>,
}

impl Generation {
    fn new(id: NonZeroU64) -> Self {
        let never = MonotonicNanos::new(u64::MAX);
        Self {
            id,
            last_sequence: 0,
            last_time: None,
            live_since: None,
            freshness_deadline: never,
            next_ping: never,
            pong_deadline: None,
        }
    }
}

struct TextMessage {
    text: Utf8Bytes,
    received_at: MonotonicNanos,
    wall: UnixMillis,
}

/// A deadline beyond the timeline never fires.
fn after(now: MonotonicNanos, duration: Duration) -> MonotonicNanos {
    now.checked_add(duration)
        .unwrap_or(MonotonicNanos::new(u64::MAX))
}

fn bounded(text: &str) -> &str {
    let mut end = text.len().min(LOG_DETAIL_BYTES);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

pub struct MarketDataSource<C, K, W, J> {
    config: FeedConfig,
    metadata: InstrumentMetadata,
    connector: C,
    clock: K,
    wall: W,
    jitter: J,
    outputs: SourceOutputs,
    /// Decode target for the message being processed.
    scratch: BookBuffer,
    /// Levels of the last published snapshot, for structural identity.
    accepted: BookBuffer,
    steps: StepDetector,
    backoff: Backoff,
    generations: u64,
    last_record_seq: u64,
    last_end: Option<EndReason>,
}

impl<C, K, W, J> MarketDataSource<C, K, W, J>
where
    C: Connector,
    K: Clock + Send,
    W: WallClock,
    J: Jitter,
{
    pub fn new(
        config: FeedConfig,
        metadata: InstrumentMetadata,
        connector: C,
        clock: K,
        wall: W,
        jitter: J,
        outputs: SourceOutputs,
    ) -> Result<Self, ConfigError> {
        config.validate()?;
        if metadata.symbol != config.symbol {
            return Err(ConfigError::MetadataMismatch);
        }
        Ok(Self {
            scratch: BookBuffer::with_depth(config.max_depth),
            accepted: BookBuffer::with_depth(config.max_depth),
            steps: StepDetector::new(config.future_tolerance),
            backoff: Backoff::new(config.backoff),
            config,
            metadata,
            connector,
            clock,
            wall,
            jitter,
            outputs,
            generations: 0,
            last_record_seq: 0,
            last_end: None,
        })
    }

    /// Runs until `shutdown` becomes true (or its sender is dropped), or until a
    /// terminal fault. Only a successful return marks the record stream complete.
    pub async fn run(
        mut self,
        mut shutdown: watch::Receiver<bool>,
    ) -> Result<SourceSummary, SourceError> {
        let mut result = self.supervise(&mut shutdown).await;
        self.outputs.gate.revoke();
        if result.is_ok() {
            result = self.complete().await;
        }
        if matches!(
            result,
            Err(SourceError::CaptureOverflow | SourceError::CaptureClosed)
        ) {
            self.outputs.gate.latch_failure();
        }
        self.publish_status(SourceState::Disconnected);
        result.map(|()| SourceSummary {
            generations: self.generations,
            last_record_seq: self.last_record_seq,
        })
    }

    async fn supervise(&mut self, shutdown: &mut watch::Receiver<bool>) -> Result<(), SourceError> {
        loop {
            if shutdown.has_changed().is_err() || *shutdown.borrow() {
                return Ok(());
            }
            if self.outputs.gate.state().is_latched() {
                return Err(SourceError::CaptureClosed);
            }
            let id = self
                .generations
                .checked_add(1)
                .and_then(NonZeroU64::new)
                .filter(|id| id.get() != u64::MAX)
                .ok_or(SourceError::GenerationExhausted)?;
            self.generations = id.get();
            let mut generation = Generation::new(id);
            let observed_at = self.clock.now();
            self.record(FeedEvent::GenerationStarted {
                generation: id,
                observed_at,
            })?;

            let (exit, connection) = self.run_generation(&mut generation, shutdown).await;
            // Every exit path has already revoked or latched the gate at its
            // detection site; this idempotent revocation also covers the
            // connect and subscribe phases, where the gate names no generation.
            self.outputs.gate.revoke();
            let (reason, fault) = match exit {
                Exit::End(reason) => (Some(reason), None),
                Exit::Fatal(fault, reason) => (reason, Some(fault)),
            };
            let recorded = match reason {
                Some(reason) => self.finish_generation(id, reason).await,
                None => Ok(()),
            };
            if let Some(mut connection) = connection {
                // The generation is already invalid; a stuck close is dropped.
                let _ = timeout(CLOSE_TIMEOUT, connection.close()).await;
            }
            if let Some(fault) = fault {
                return Err(fault);
            }
            recorded?;
            if reason == Some(EndReason::Shutdown) {
                return Ok(());
            }

            let now = self.clock.now();
            let healthy = generation.live_since.is_some_and(|since| {
                now.checked_duration_since(since)
                    .is_some_and(|live| live >= self.config.backoff.healthy_reset)
            });
            if healthy {
                self.backoff.reset();
            }
            let delay = self.backoff.next_delay(&mut self.jitter);
            self.outputs.stats.reconnects.increment();
            info!(delay_ms = delay.as_millis() as u64, "reconnect scheduled");
            tokio::select! {
                biased;
                interrupt = interrupted(shutdown, &self.outputs.capture, &self.outputs.market) => {
                    match self.invalidate(Exit::from(interrupt)) {
                        Exit::Fatal(fault, _) => return Err(fault),
                        Exit::End(_) => return Ok(()),
                    }
                }
                () = sleep(delay) => {}
            }
        }
    }

    async fn finish_generation(
        &mut self,
        generation: NonZeroU64,
        reason: EndReason,
    ) -> Result<(), SourceError> {
        let stats = &self.outputs.stats;
        match reason {
            EndReason::ConnectFailed => stats.connect_failures.increment(),
            EndReason::SubscribeFailed => stats.subscribe_failures.increment(),
            EndReason::TransportClosed => stats.transport_closes.increment(),
            EndReason::HeartbeatTimeout => stats.heartbeat_timeouts.increment(),
            EndReason::Stale => stats.stale_generations.increment(),
            EndReason::InvalidInput => stats.invalid_generations.increment(),
            // Counted when the reservation fails.
            EndReason::MarketOverflow | EndReason::Shutdown => {}
        }
        self.last_end = Some(reason);
        if reason == EndReason::Shutdown {
            info!(
                generation = generation.get(),
                reason = reason.as_str(),
                "generation ended"
            );
        } else {
            warn!(
                generation = generation.get(),
                reason = reason.as_str(),
                "generation ended"
            );
        }
        self.publish_status(SourceState::Disconnected);
        let event = FeedEvent::GenerationEnded {
            generation,
            observed_at: self.clock.now(),
            reason,
        };
        if reason != EndReason::Shutdown {
            return self.record(event);
        }
        // Ingress has stopped, so waiting for capture space is safe here.
        let record_seq = self.next_record_seq()?;
        let permit = timeout(self.config.shutdown_timeout, self.outputs.capture.reserve())
            .await
            .map_err(|_| SourceError::ShutdownTimeout)?
            .map_err(|_| {
                self.outputs.gate.latch_failure();
                SourceError::CaptureClosed
            })?;
        permit.send(CaptureMessage::Record(FeedRecord { record_seq, event }));
        self.last_record_seq = record_seq.get();
        Ok(())
    }

    async fn complete(&mut self) -> Result<(), SourceError> {
        let permit = timeout(self.config.shutdown_timeout, self.outputs.capture.reserve())
            .await
            .map_err(|_| SourceError::ShutdownTimeout)?
            .map_err(|_| {
                self.outputs.gate.latch_failure();
                SourceError::CaptureClosed
            })?;
        permit.send(CaptureMessage::Complete {
            last_record_seq: self.last_record_seq,
        });
        Ok(())
    }

    fn next_record_seq(&self) -> Result<NonZeroU64, SourceError> {
        self.last_record_seq
            .checked_add(1)
            .and_then(NonZeroU64::new)
            .ok_or(SourceError::SequenceExhausted)
    }

    /// Nonblocking record publication. A full queue ends the run.
    fn record(&mut self, event: FeedEvent) -> Result<(), SourceError> {
        let record_seq = self.next_record_seq()?;
        let permit = self
            .outputs
            .capture
            .try_reserve()
            .map_err(|error| match error {
                mpsc::error::TrySendError::Full(()) => {
                    self.outputs.gate.latch_failure();
                    self.outputs.stats.capture_overflows.increment();
                    SourceError::CaptureOverflow
                }
                mpsc::error::TrySendError::Closed(()) => {
                    self.outputs.gate.latch_failure();
                    SourceError::CaptureClosed
                }
            })?;
        permit.send(CaptureMessage::Record(FeedRecord { record_seq, event }));
        self.last_record_seq = record_seq.get();
        Ok(())
    }

    fn publish_status(&self, state: SourceState) {
        let status = SourceStatus {
            state,
            generation: self.generations,
            last_end: self.last_end,
        };
        self.outputs.status.send_if_modified(|current| {
            let changed = *current != status;
            *current = status;
            changed
        });
    }

    async fn run_generation(
        &mut self,
        generation: &mut Generation,
        shutdown: &mut watch::Receiver<bool>,
    ) -> (Exit, Option<C::Connection>) {
        let id = generation.id.get();
        self.publish_status(SourceState::Connecting);
        self.outputs.stats.connection_attempts.increment();
        info!(generation = id, "connecting");
        let connected = tokio::select! {
            biased;
            interrupt = interrupted(shutdown, &self.outputs.capture, &self.outputs.market) => {
                return (self.invalidate(interrupt.into()), None);
            }
            result = timeout(self.config.connect_timeout, self.connector.connect()) => result,
        };
        let mut connection = match connected {
            Ok(Ok(connection)) => connection,
            Ok(Err(error)) => {
                warn!(generation = id, %error, "connect failed");
                return (Exit::End(EndReason::ConnectFailed), None);
            }
            Err(_) => {
                warn!(generation = id, "connect deadline elapsed");
                return (Exit::End(EndReason::ConnectFailed), None);
            }
        };
        let exit = match self.subscribe(generation, &mut connection, shutdown).await {
            Ok(()) => self.stream(generation, &mut connection, shutdown).await,
            Err(exit) => exit,
        };
        (exit, Some(connection))
    }

    /// Sends the subscription and waits for its matching acknowledgement, then
    /// publishes the candidate generation.
    async fn subscribe(
        &mut self,
        generation: &mut Generation,
        connection: &mut C::Connection,
        shutdown: &mut watch::Receiver<bool>,
    ) -> Result<(), Exit> {
        let id = generation.id.get();
        self.publish_status(SourceState::Subscribing);
        let request = subscribe_message(&self.config.symbol, self.config.profile)
            .map_err(|_| Exit::Fatal(SourceError::Encoding, Some(EndReason::SubscribeFailed)))?;
        let deadline = sleep(self.config.subscribe_timeout);
        tokio::pin!(deadline);
        tokio::select! {
            biased;
            interrupt = interrupted(shutdown, &self.outputs.capture, &self.outputs.market) => {
                return Err(self.invalidate(interrupt.into()));
            }
            () = &mut deadline => {
                warn!(generation = id, "subscription send deadline elapsed");
                return Err(Exit::End(EndReason::SubscribeFailed));
            }
            sent = connection.send_text(request.into()) => {
                if let Err(error) = sent {
                    warn!(generation = id, %error, "subscription send failed");
                    return Err(Exit::End(EndReason::TransportClosed));
                }
            }
        }
        loop {
            let frame = tokio::select! {
                biased;
                interrupt = interrupted(shutdown, &self.outputs.capture, &self.outputs.market) => {
                    return Err(self.invalidate(interrupt.into()));
                }
                () = &mut deadline => {
                    warn!(generation = id, "acknowledgement deadline elapsed");
                    return Err(Exit::End(EndReason::SubscribeFailed));
                }
                frame = connection.next_frame() => frame,
            };
            let Some(message) = self.admit(id, frame)? else {
                continue;
            };
            let stats = &self.outputs.stats;
            match decode_envelope(&message.text) {
                Err(error) => return Err(self.invalid(id, &error)),
                Ok(Inbound::SubscriptionResponse(data)) => {
                    if let Err(error) = verify_ack(data, &self.config.symbol, self.config.profile) {
                        stats.ack_mismatches.increment();
                        warn!(generation = id, %error, ack = ?bounded(data), "mismatched acknowledgement");
                        return Err(Exit::End(EndReason::SubscribeFailed));
                    }
                    break;
                }
                // A book before the acknowledgement is never accepted.
                Ok(Inbound::L2Book(_)) => stats.pre_ack_books.increment(),
                Ok(Inbound::Pong) => stats.unsolicited_pongs.increment(),
                Ok(Inbound::Error(detail)) => {
                    stats.venue_errors.increment();
                    warn!(generation = id, detail = ?bounded(detail), "venue error");
                    return Err(Exit::End(EndReason::SubscribeFailed));
                }
                Ok(Inbound::Unrelated(channel)) => {
                    stats.unrelated_messages.increment();
                    debug!(generation = id, channel = ?bounded(&channel), "ignored channel");
                }
            }
        }
        if self.outputs.gate.open(generation.id).is_err() {
            return Err(Exit::Fatal(SourceError::CaptureClosed, None));
        }
        info!(
            generation = id,
            profile = self.config.profile.as_str(),
            "subscription acknowledged"
        );
        Ok(())
    }

    /// Reads acknowledged traffic and enforces heartbeat and freshness.
    async fn stream(
        &mut self,
        generation: &mut Generation,
        connection: &mut C::Connection,
        shutdown: &mut watch::Receiver<bool>,
    ) -> Exit {
        let id = generation.id.get();
        self.publish_status(SourceState::AwaitingSnapshot);
        let start = self.clock.now();
        generation.freshness_deadline = after(start, self.config.freshness);
        generation.next_ping = after(start, self.config.heartbeat_interval);
        let mut gate_changes = self.outputs.gate.subscribe();
        loop {
            // Deadlines are evaluated before reading, so a busy peer cannot
            // postpone them.
            let now = self.clock.now();
            if self.outputs.gate.state().current() != Some(generation.id) {
                if self.outputs.gate.state().is_latched() {
                    return Exit::Fatal(SourceError::CaptureClosed, None);
                }
                if self.outputs.gate.is_book_faulted(generation.id) {
                    return Exit::End(EndReason::InvalidInput);
                }
                // Plain revocation closes eligibility. Wait for its cause,
                // which may arrive after revocation on the shutdown channel.
                tokio::select! {
                    biased;
                    interrupt = interrupted(shutdown, &self.outputs.capture, &self.outputs.market) => {
                        return self.invalidate(interrupt.into());
                    }
                    _ = gate_changes.changed() => continue,
                }
            }
            if generation
                .pong_deadline
                .is_some_and(|deadline| now >= deadline)
            {
                let exit = self.invalidate(Exit::End(EndReason::HeartbeatTimeout));
                warn!(generation = id, "pong deadline elapsed");
                return exit;
            }
            if now >= generation.freshness_deadline {
                let exit = self.invalidate(Exit::End(EndReason::Stale));
                self.outputs.stats.freshness_expired.increment();
                warn!(
                    generation = id,
                    first_snapshot = generation.last_time.is_none(),
                    "freshness deadline elapsed"
                );
                return exit;
            }
            if now >= generation.next_ping {
                generation.next_ping = after(now, self.config.heartbeat_interval);
                if generation.pong_deadline.is_none() {
                    generation.pong_deadline = Some(after(now, self.config.pong_timeout));
                    self.outputs.stats.pings_sent.increment();
                    let ping = Utf8Bytes::from_static(PING_MESSAGE);
                    let sent = tokio::select! {
                        biased;
                        interrupt = interrupted(shutdown, &self.outputs.capture, &self.outputs.market) => {
                            return self.invalidate(interrupt.into());
                        }
                        // Bounded by the pong and freshness deadlines.
                        sent = timeout(self.config.pong_timeout, connection.send_text(ping)) => sent,
                    };
                    match sent {
                        Ok(Ok(())) => {}
                        Ok(Err(error)) => {
                            let exit = self.invalidate(Exit::End(EndReason::TransportClosed));
                            warn!(generation = id, %error, "heartbeat send failed");
                            return exit;
                        }
                        Err(_) => return self.invalidate(Exit::End(EndReason::HeartbeatTimeout)),
                    }
                }
                continue;
            }
            let wake = generation
                .freshness_deadline
                .min(generation.next_ping)
                .min(generation.pong_deadline.unwrap_or(generation.next_ping));
            let wait = wake.checked_duration_since(now).unwrap_or(Duration::ZERO);
            let frame = tokio::select! {
                biased;
                interrupt = interrupted(shutdown, &self.outputs.capture, &self.outputs.market) => {
                    return self.invalidate(interrupt.into());
                }
                _ = gate_changes.changed() => continue,
                () = sleep(wait) => continue,
                frame = connection.next_frame() => frame,
            };
            let handled = match self.admit(id, frame) {
                Ok(Some(message)) => self.on_message(generation, &message),
                Ok(None) => Ok(()),
                Err(exit) => Err(exit),
            };
            if let Err(exit) = handled {
                return exit;
            }
        }
    }

    /// Handles transport conditions common to every connected state and stamps
    /// a text message with its arrival time before any decoding.
    fn admit(
        &mut self,
        generation: u64,
        frame: Result<Frame, TransportError>,
    ) -> Result<Option<TextMessage>, Exit> {
        let stats = &self.outputs.stats;
        match frame {
            Ok(Frame::Text(text)) => {
                let received_at = self.clock.now();
                stats.frames_received.increment();
                let Some(wall) = self.wall.unix_millis() else {
                    let exit = self.invalid(generation, &"wall clock is unavailable");
                    stats.clock_faults.increment();
                    return Err(exit);
                };
                if !self.steps.observe(wall, received_at) {
                    let exit = self.invalid(generation, &"wall clock stepped beyond tolerance");
                    stats.clock_faults.increment();
                    return Err(exit);
                }
                Ok(Some(TextMessage {
                    text,
                    received_at,
                    wall,
                }))
            }
            Ok(Frame::Ping) => {
                stats.control_pings.increment();
                Ok(None)
            }
            Ok(Frame::Pong) => {
                stats.control_pongs.increment();
                Ok(None)
            }
            Ok(Frame::Binary) => Err(self.invalid(generation, &"unexpected binary message")),
            Ok(Frame::Close) => {
                let exit = self.invalidate(Exit::End(EndReason::TransportClosed));
                warn!(generation, "peer closed the connection");
                Err(exit)
            }
            Err(error @ (TransportError::TooLarge | TransportError::Protocol(_))) => {
                Err(self.invalid(generation, &error))
            }
            Err(error @ (TransportError::Closed | TransportError::Io(_))) => {
                let exit = self.invalidate(Exit::End(EndReason::TransportClosed));
                warn!(generation, %error, "transport ended");
                Err(exit)
            }
        }
    }

    /// The first step after a failure is detected, before any log, await or
    /// cleanup: latches the gate for a terminal persistence failure, revokes
    /// the generation otherwise. Idempotent, so the later revocation in
    /// [`Self::supervise`] and [`Self::run`] changes nothing.
    fn invalidate(&self, exit: Exit) -> Exit {
        if exit.is_terminal_persistence() {
            self.outputs.gate.latch_failure();
        } else {
            self.outputs.gate.revoke();
        }
        exit
    }

    fn invalid(&self, generation: u64, detail: &dyn fmt::Display) -> Exit {
        let exit = self.invalidate(Exit::End(EndReason::InvalidInput));
        self.outputs.stats.malformed.increment();
        warn!(generation, %detail, "invalid input");
        exit
    }

    fn on_message(
        &mut self,
        generation: &mut Generation,
        message: &TextMessage,
    ) -> Result<(), Exit> {
        let id = generation.id.get();
        let stats = &self.outputs.stats;
        match decode_envelope(&message.text) {
            Err(error) => return Err(self.invalid(id, &error)),
            Ok(Inbound::L2Book(data)) => return self.on_book(generation, data, message),
            Ok(Inbound::Pong) => {
                if generation.pong_deadline.take().is_some() {
                    stats.pongs_received.increment();
                } else {
                    stats.unsolicited_pongs.increment();
                }
            }
            Ok(Inbound::SubscriptionResponse(data)) => {
                if let Err(error) = verify_ack(data, &self.config.symbol, self.config.profile) {
                    let exit = self.invalid(id, &error);
                    stats.ack_mismatches.increment();
                    return Err(exit);
                }
                stats.unrelated_messages.increment();
            }
            Ok(Inbound::Error(detail)) => {
                let exit = self.invalidate(Exit::End(EndReason::InvalidInput));
                self.outputs.stats.venue_errors.increment();
                warn!(generation = id, detail = ?bounded(detail), "venue error");
                return Err(exit);
            }
            Ok(Inbound::Unrelated(channel)) => {
                stats.unrelated_messages.increment();
                debug!(generation = id, channel = ?bounded(&channel), "ignored channel");
            }
        }
        Ok(())
    }

    fn on_book(
        &mut self,
        generation: &mut Generation,
        data: &str,
        message: &TextMessage,
    ) -> Result<(), Exit> {
        let id = generation.id.get();
        let header = match decode_book(data, &mut self.scratch) {
            Ok(header) => header,
            Err(error) => return Err(self.invalid(id, &error)),
        };
        let stats = &self.outputs.stats;
        stats.books_received.increment();
        if header.coin != self.config.symbol {
            stats.other_symbol.increment();
            return Ok(());
        }
        if header.fast != (self.config.profile == BookProfile::Fast) {
            let exit = self.invalid(id, &"book belongs to the other stream profile");
            stats.profile_mismatches.increment();
            return Err(exit);
        }

        let time = self.scratch.exchange_time();
        let signed = |millis: u64| i64::try_from(millis).unwrap_or(i64::MAX);
        stats
            .source_age
            .record(signed(message.wall.get()).saturating_sub(signed(time.get())));
        let age = Duration::from_millis(message.wall.get().saturating_sub(time.get()));
        let lead = Duration::from_millis(time.get().saturating_sub(message.wall.get()));
        if age > self.config.max_source_age {
            let exit = self.invalidate(Exit::End(EndReason::Stale));
            self.outputs.stats.source_stale.increment();
            warn!(
                generation = id,
                age_ms = age.as_millis() as u64,
                "source time is stale"
            );
            return Err(exit);
        }
        if lead > self.config.future_tolerance {
            let exit = self.invalid(id, &"source time is ahead of the local clock");
            stats.source_future.increment();
            return Err(exit);
        }
        if let Err(error) = validate_book(&self.scratch, self.metadata.size_step_atoms()) {
            let exit = self.invalid(id, &error);
            if error == BookError::SizePrecision {
                // Reconnecting with the same metadata cannot recover.
                return Err(Exit::Fatal(
                    SourceError::PrecisionMismatch,
                    Some(EndReason::InvalidInput),
                ));
            }
            return Err(exit);
        }

        if let Some(last) = generation.last_time {
            if time < last {
                stats.reordered.increment();
                return Ok(());
            }
            if time == last && self.scratch.same_levels(&self.accepted) {
                // Freshness keeps the time of the first observation.
                stats.duplicates.increment();
                return Ok(());
            }
        }
        self.publish(generation, message.received_at)
    }

    /// Reserves both queue slots before building the update, so a snapshot is
    /// either offered to both consumers or to neither.
    fn publish(
        &mut self,
        generation: &mut Generation,
        received_at: MonotonicNanos,
    ) -> Result<(), Exit> {
        let exhausted = || {
            self.invalidate(Exit::Fatal(
                SourceError::SequenceExhausted,
                Some(EndReason::InvalidInput),
            ))
        };
        let sequence = generation
            .last_sequence
            .checked_add(1)
            .and_then(NonZeroU64::new)
            .ok_or_else(exhausted)?;
        let record_seq = self.next_record_seq().map_err(|_| exhausted())?;

        let capture = match self.outputs.capture.try_reserve() {
            Ok(permit) => permit,
            Err(mpsc::error::TrySendError::Full(())) => {
                let exit = self.invalidate(Exit::Fatal(SourceError::CaptureOverflow, None));
                self.outputs.stats.capture_overflows.increment();
                warn!(generation = generation.id.get(), "capture queue is full");
                return Err(exit);
            }
            Err(mpsc::error::TrySendError::Closed(())) => {
                return Err(self.invalidate(Exit::Fatal(SourceError::CaptureClosed, None)));
            }
        };
        let market = match self.outputs.market.try_reserve() {
            Ok(permit) => permit,
            Err(mpsc::error::TrySendError::Full(())) => {
                // The gate closes before diagnostics. Dropping the capture
                // permit releases its slot for the end marker.
                let exit = self.invalidate(Exit::End(EndReason::MarketOverflow));
                self.outputs.stats.market_overflows.increment();
                warn!(generation = generation.id.get(), "market queue is full");
                return Err(exit);
            }
            Err(mpsc::error::TrySendError::Closed(())) => {
                return Err(self.invalidate(Exit::Fatal(
                    SourceError::ConsumerClosed,
                    Some(EndReason::Shutdown),
                )));
            }
        };

        // `on_book` validated the buffer; the domain constructor checks the
        // copy again. A refusal releases both reservations unused.
        let snapshot = match self.scratch.to_snapshot(self.config.instrument) {
            Ok(snapshot) => snapshot,
            Err(error) => return Err(self.invalid(generation.id.get(), &error)),
        };
        let exchange_time = snapshot.exchange_time();
        let one_sided = !snapshot.is_two_sided();
        let update = Arc::new(MarketDataUpdate {
            generation: generation.id,
            sequence,
            received_at,
            snapshot,
        });
        capture.send(CaptureMessage::Record(FeedRecord {
            record_seq,
            event: FeedEvent::Snapshot(Arc::clone(&update)),
        }));
        market.send(update);

        std::mem::swap(&mut self.scratch, &mut self.accepted);
        self.last_record_seq = record_seq.get();
        generation.last_sequence = sequence.get();
        generation.last_time = Some(exchange_time);
        generation.freshness_deadline = after(received_at, self.config.freshness);
        let stats = &self.outputs.stats;
        stats.accepted.increment();
        if one_sided {
            stats.accepted_one_sided.increment();
        }
        if let Some(elapsed) = self.clock.now().checked_duration_since(received_at) {
            stats.publish_latency.record(elapsed);
        }
        if generation.live_since.is_none() {
            generation.live_since = Some(received_at);
            info!(generation = generation.id.get(), "first snapshot accepted");
            self.publish_status(SourceState::Live);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{LOG_DETAIL_BYTES, after, bounded};
    use mm_engine::MonotonicNanos;
    use std::time::Duration;

    #[test]
    fn venue_text_is_truncated_on_a_character_boundary() {
        let long = "é".repeat(LOG_DETAIL_BYTES);
        assert!(bounded(&long).len() <= LOG_DETAIL_BYTES);
        assert_eq!(bounded("short"), "short");
        let odd = format!("a{long}");
        assert_eq!(bounded(&odd).len(), LOG_DETAIL_BYTES - 1);
    }

    #[test]
    fn deadlines_saturate() {
        assert_eq!(
            after(MonotonicNanos::new(u64::MAX - 1), Duration::from_secs(1)),
            MonotonicNanos::new(u64::MAX)
        );
    }
}
