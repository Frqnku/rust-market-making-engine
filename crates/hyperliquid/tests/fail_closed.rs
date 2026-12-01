//! Fail-closed ordering of the market data source: a failure invalidates the
//! generation (or latches the gate for a persistence failure) before it is
//! reported, queued snapshots cannot restore eligibility, terminal failures
//! survive reconnection, and recoverable failures still reconnect.
//!
//! A `tracing` subscriber reads the gate synchronously inside every warning
//! and error the source emits, so the ordering checks do not depend on
//! timing: each observation is taken at the instant of the report.

mod support;

use mm_domain::InstrumentId;
use mm_engine::{
    Applied, BookState, Clock, Discard, GenerationEndReason as EndReason, NonQuotableReason,
    OrderBook,
};
use mm_hyperliquid::{FeedGate, Frame, SourceError, TransportError};
use std::fmt;
use std::num::NonZeroU64;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use support::{Harness, Setup, book, book_for};
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::subscriber::Interest;
use tracing::{Event, Level, Metadata, Subscriber};

/// The gate as seen at the instant of one warning or error.
#[derive(Clone, Debug)]
struct Observation {
    message: String,
    current: Option<u64>,
    latched: bool,
}

#[derive(Clone, Default)]
struct GateProbe {
    gate: Arc<Mutex<Option<FeedGate>>>,
    seen: Arc<Mutex<Vec<Observation>>>,
}

struct MessageVisitor(String);

impl Visit for MessageVisitor {
    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        if field.name() == "message" {
            self.0 = format!("{value:?}");
        }
    }
}

impl Subscriber for GateProbe {
    fn register_callsite(&self, _: &'static Metadata<'static>) -> Interest {
        // Ask `enabled` at every event: other test threads have no subscriber.
        Interest::sometimes()
    }

    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        // ERROR and WARN only (more verbose levels compare greater).
        *metadata.level() <= Level::WARN
    }

    fn new_span(&self, _: &Attributes<'_>) -> Id {
        Id::from_u64(1)
    }

    fn record(&self, _: &Id, _: &Record<'_>) {}

    fn record_follows_from(&self, _: &Id, _: &Id) {}

    fn event(&self, event: &Event<'_>) {
        let mut message = MessageVisitor(String::new());
        event.record(&mut message);
        let gate = self.gate.lock().expect("probe").clone();
        let (current, latched) = gate.map_or((None, false), |gate| {
            (
                gate.state().current().map(NonZeroU64::get),
                gate.state().is_latched(),
            )
        });
        self.seen.lock().expect("probe").push(Observation {
            message: message.0,
            current,
            latched,
        });
    }

    fn enter(&self, _: &Id) {}

    fn exit(&self, _: &Id) {}
}

impl GateProbe {
    fn watch(&self, gate: &FeedGate) {
        *self.gate.lock().expect("probe") = Some(gate.clone());
    }

    fn observations(&self) -> Vec<Observation> {
        self.seen.lock().expect("probe").clone()
    }
}

fn order_book() -> OrderBook {
    OrderBook::new(
        InstrumentId::new(1).expect("nonzero"),
        Duration::from_secs(10),
    )
    .expect("positive")
}

/// Brings a new generation live with one published snapshot.
async fn live_generation(harness: &mut Harness) -> support::Peer {
    let mut peer = harness.subscribed().await;
    peer.text(book(harness.now_ms(), 1));
    let update = harness.update().await;
    assert_eq!(harness.generation(), Some(update.generation.get()));
    peer
}

#[tokio::test(start_paused = true)]
async fn every_recoverable_failure_revokes_before_it_is_reported() {
    let probe = GateProbe::default();
    let _guard = tracing::subscriber::set_default(probe.clone());
    let mut harness = Harness::start(Setup::default());
    probe.watch(&harness.gate);

    // 1. The peer closes the connection.
    let mut peer = live_generation(&mut harness).await;
    peer.frame(Ok(Frame::Close));
    assert_eq!(harness.ended().await, (1, EndReason::TransportClosed));
    // 2. Invalid input: a crossed book.
    let mut peer = live_generation(&mut harness).await;
    let now = harness.now_ms();
    peer.text(book_for(
        "BTC",
        now,
        &[("102", "1", 1)],
        &[("101", "1", 1)],
        false,
    ));
    assert_eq!(harness.ended().await, (2, EndReason::InvalidInput));
    // 3. A venue error.
    let mut peer = live_generation(&mut harness).await;
    peer.text(r#"{"channel":"error","data":"x"}"#);
    assert_eq!(harness.ended().await, (3, EndReason::InvalidInput));
    // 4. Stale source time.
    let mut peer = live_generation(&mut harness).await;
    peer.text(book(harness.now_ms() - 20_000, 2));
    assert_eq!(harness.ended().await, (4, EndReason::Stale));
    // 5. The freshness deadline elapses without a snapshot.
    let _peer = live_generation(&mut harness).await;
    tokio::time::sleep(Duration::from_secs(11)).await;
    assert_eq!(harness.ended().await, (5, EndReason::Stale));
    // 6. The transport fails.
    let mut peer = live_generation(&mut harness).await;
    peer.frame(Err(TransportError::Closed));
    assert_eq!(harness.ended().await, (6, EndReason::TransportClosed));
    harness.shutdown().await.expect("clean");

    let seen = probe.observations();
    for expected in [
        "peer closed the connection",
        "invalid input",
        "venue error",
        "source time is stale",
        "freshness deadline elapsed",
        "transport ended",
        "generation ended",
    ] {
        assert!(
            seen.iter().any(|o| o.message.contains(expected)),
            "{expected} was reported: {seen:?}"
        );
    }
    for observation in &seen {
        assert_eq!(observation.current, None, "{observation:?}");
        assert!(!observation.latched, "recoverable: {observation:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn queued_snapshots_cannot_restore_eligibility_after_revocation() {
    let mut harness = Harness::start(Setup::default());
    let mut book_engine = order_book();
    let mut peer = harness.subscribed().await;
    peer.text(book(harness.now_ms(), 1));
    let first = harness.update().await;
    assert_eq!(
        book_engine.apply(&first, harness.gate.state()),
        Ok(Applied::Accepted)
    );
    assert!(
        book_engine
            .quotable_view(harness.gate.state(), harness.clock.now())
            .is_some()
    );
    for variant in 2..=4 {
        peer.text(book(harness.now_ms(), variant));
    }
    harness.settle().await;
    peer.frame(Ok(Frame::Close));
    assert_eq!(harness.ended().await, (1, EndReason::TransportClosed));
    // Three snapshots of generation 1 are still queued after revocation.
    assert_eq!(harness.market.len(), 3);
    for _ in 0..3 {
        let queued = harness.update().await;
        assert_eq!(queued.generation.get(), 1);
        assert_eq!(
            book_engine.apply(&queued, harness.gate.state()),
            Ok(Applied::Discarded(Discard::GenerationNotCurrent))
        );
        assert!(
            book_engine
                .quotable_view(harness.gate.state(), harness.clock.now())
                .is_none()
        );
    }
    // The retained book is diagnostic only.
    assert_eq!(
        book_engine.state(harness.gate.state(), harness.clock.now()),
        BookState::NonQuotable(NonQuotableReason::GateRevoked)
    );
    assert_eq!(
        book_engine
            .diagnostic_view()
            .map(|view| view.sequence().get()),
        Some(1)
    );

    // Recovery is unchanged: the source reconnects, and only a snapshot of the
    // new generation makes the book quotable.
    let mut peer = harness.subscribed().await;
    assert_eq!(harness.generation(), Some(2));
    peer.text(book(harness.now_ms(), 5));
    let fresh = harness.update().await;
    assert_eq!((fresh.generation.get(), fresh.sequence.get()), (2, 1));
    assert_eq!(
        book_engine.apply(&fresh, harness.gate.state()),
        Ok(Applied::Accepted)
    );
    assert_eq!(
        book_engine.state(harness.gate.state(), harness.clock.now()),
        BookState::Quotable
    );
    assert!(!harness.gate.state().is_latched());
    assert_eq!(harness.stats.reconnects.get(), 1);
    harness.shutdown().await.expect("clean");
}

#[tokio::test(start_paused = true)]
async fn a_persistence_failure_latches_before_it_is_reported_and_survives_reconnection() {
    let probe = GateProbe::default();
    let _guard = tracing::subscriber::set_default(probe.clone());
    let mut harness = Harness::start(Setup {
        capture_capacity: 3,
        ..Setup::default()
    });
    probe.watch(&harness.gate);
    let mut book_engine = order_book();
    let mut peer = harness.subscribed().await;
    peer.text(book(harness.now_ms(), 1));
    let first = harness.update().await;
    assert_eq!(
        book_engine.apply(&first, harness.gate.state()),
        Ok(Applied::Accepted)
    );
    for variant in 2..=3 {
        peer.text(book(harness.now_ms(), variant));
    }
    assert_eq!(harness.finished().await, Err(SourceError::CaptureOverflow));

    let seen = probe.observations();
    let overflow = seen
        .iter()
        .find(|o| o.message.contains("capture queue is full"))
        .expect("reported");
    assert!(
        overflow.latched && overflow.current.is_none(),
        "{overflow:?}"
    );

    // Terminal: no reconnection, and no later generation can reopen the gate.
    assert_eq!(harness.stats.connection_attempts.get(), 1);
    assert!(harness.venue.attempts.try_recv().is_ok(), "the one attempt");
    assert!(
        harness.venue.attempts.try_recv().is_err(),
        "no reconnection"
    );
    for generation in [2, 3, u64::MAX - 1] {
        assert!(
            harness
                .gate
                .open(NonZeroU64::new(generation).expect("nonzero"))
                .is_err()
        );
    }
    harness.gate.revoke();
    assert!(harness.gate.state().is_latched());
    // A snapshot still queued from before the failure cannot be traded on.
    let queued = harness.update().await;
    assert_eq!(
        book_engine.apply(&queued, harness.gate.state()),
        Ok(Applied::Discarded(Discard::GenerationNotCurrent))
    );
    assert_eq!(
        book_engine.state(harness.gate.state(), harness.clock.now()),
        BookState::NonQuotable(NonQuotableReason::GateLatched)
    );
}

#[tokio::test(start_paused = true)]
async fn a_closed_capture_owner_latches_the_gate_for_the_session() {
    let mut harness = Harness::start(Setup::default());
    let _peer = live_generation(&mut harness).await;
    let (_, placeholder) = tokio::sync::mpsc::channel(1);
    drop(std::mem::replace(&mut harness.capture, placeholder));
    assert_eq!(harness.finished().await, Err(SourceError::CaptureClosed));
    assert!(harness.gate.state().is_latched());
    assert!(
        harness
            .gate
            .open(NonZeroU64::new(2).expect("nonzero"))
            .is_err()
    );
    assert_eq!(harness.stats.connection_attempts.get(), 1);
}
