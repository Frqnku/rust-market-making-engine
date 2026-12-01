//! The engine generation gate with level-triggered change notification.

use mm_engine::{GateError, GenerationGate};
use std::num::NonZeroU64;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::sync::watch;

/// Shared handle for the source, the consumer and the capture owner.
///
/// A receiver is woken after a change and then reads the gate itself, so it
/// observes the latest state even when its data queue is full or backlogged.
#[derive(Clone, Debug)]
pub struct FeedGate {
    gate: Arc<FeedEligibility>,
    changes: Arc<watch::Sender<()>>,
}

#[derive(Debug)]
struct FeedEligibility {
    generation: GenerationGate,
    faulted_generation: AtomicU64,
}

impl Default for FeedGate {
    fn default() -> Self {
        Self::new()
    }
}

impl FeedGate {
    pub fn new() -> Self {
        Self {
            gate: Arc::new(FeedEligibility {
                generation: GenerationGate::new(),
                faulted_generation: AtomicU64::new(0),
            }),
            changes: Arc::new(watch::Sender::new(())),
        }
    }

    pub fn open(&self, generation: NonZeroU64) -> Result<(), GateError> {
        let result = self.state().open(generation);
        self.notify();
        result
    }

    pub fn revoke(&self) {
        self.state().revoke();
        self.notify();
    }

    /// Signals the source to reconnect when its current book faulted.
    pub fn revoke_generation(&self, generation: NonZeroU64) -> bool {
        let revoked = self.state().revoke_generation(generation);
        if revoked {
            self.gate
                .faulted_generation
                .fetch_max(generation.get(), Ordering::Release);
            self.notify();
        }
        revoked
    }

    pub(crate) fn is_book_faulted(&self, generation: NonZeroU64) -> bool {
        self.gate.faulted_generation.load(Ordering::Acquire) == generation.get()
    }

    pub fn latch_failure(&self) {
        self.state().latch_failure();
        self.notify();
    }

    /// The gate for eligibility checks. Reading it takes no lock.
    pub fn state(&self) -> &GenerationGate {
        &self.gate.generation
    }

    pub fn subscribe(&self) -> watch::Receiver<()> {
        self.changes.subscribe()
    }

    fn notify(&self) {
        self.changes.send_modify(|()| {});
    }
}

#[cfg(test)]
mod tests {
    use super::FeedGate;
    use std::num::NonZeroU64;

    #[test]
    fn every_change_notifies_and_the_latest_state_is_readable() {
        let gate = FeedGate::new();
        let mut changes = gate.subscribe();
        assert!(!changes.has_changed().expect("sender alive"));
        gate.open(NonZeroU64::MIN).expect("open");
        gate.revoke();
        assert!(changes.has_changed().expect("sender alive"));
        changes.borrow_and_update();
        assert_eq!(gate.state().current(), None);
        gate.latch_failure();
        assert!(changes.has_changed().expect("sender alive"));
        assert!(gate.open(NonZeroU64::MIN).is_err());
        assert!(gate.state().is_latched());
    }
}
