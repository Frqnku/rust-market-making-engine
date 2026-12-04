//! Side-band validity of the current market data generation.

use std::num::NonZeroU64;
use std::sync::atomic::{AtomicU64, Ordering};

const INVALID: u64 = 0;
const LATCHED: u64 = u64::MAX;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GateError {
    /// A terminal failure was latched. The gate stays closed for the session.
    Latched,
    /// The generation value is reserved by the gate.
    ReservedGeneration,
    /// Connection generations are unique and opened in increasing order.
    OldGeneration,
}

/// Level-triggered validity of one market data generation, shared between the
/// producer, its consumers, and the capture owner.
///
/// Revocation bypasses queue backlog: it is visible while snapshots of the
/// revoked generation are still queued. A latched failure is terminal, so a
/// later connection attempt cannot overwrite a persistence fault.
///
/// A single atomic word holds the whole state, which makes "reopen" and
/// "latch" totally ordered without a lock.
#[derive(Debug)]
pub struct GenerationGate(AtomicU64, AtomicU64);

impl Default for GenerationGate {
    fn default() -> Self {
        Self::new()
    }
}

impl GenerationGate {
    pub const fn new() -> Self {
        Self(AtomicU64::new(INVALID), AtomicU64::new(INVALID))
    }

    /// Publishes `generation` as the candidate. Candidate status alone grants no
    /// freshness: a consumer also needs a usable snapshot of that generation.
    /// The single source owns publication. Other owners may revoke or latch.
    pub fn open(&self, generation: NonZeroU64) -> Result<(), GateError> {
        if generation.get() == LATCHED {
            return Err(GateError::ReservedGeneration);
        }
        if self.is_latched() {
            return Err(GateError::Latched);
        }
        if self.1.fetch_max(generation.get(), Ordering::AcqRel) >= generation.get() {
            return Err(GateError::OldGeneration);
        }
        self.transition(generation.get())
    }

    /// Invalidates the current generation. A latched failure is preserved.
    pub fn revoke(&self) {
        // The only possible error is `Latched`, which is already invalid.
        let _ = self.transition(INVALID);
    }

    /// Revokes exactly the faulted generation. A delayed report cannot revoke
    /// the generation that replaced it.
    pub fn revoke_generation(&self, generation: NonZeroU64) -> bool {
        generation.get() != LATCHED
            && self
                .0
                .compare_exchange(
                    generation.get(),
                    INVALID,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                )
                .is_ok()
    }

    pub(crate) fn observation(&self) -> u64 {
        self.0.load(Ordering::Acquire)
    }

    pub(crate) const fn recorded(observation: u64) -> Self {
        Self(AtomicU64::new(observation), AtomicU64::new(observation))
    }

    /// Closes the gate permanently.
    pub fn latch_failure(&self) {
        self.0.store(LATCHED, Ordering::Release);
    }

    /// The candidate generation, or `None` when revoked or latched.
    pub fn current(&self) -> Option<NonZeroU64> {
        match self.0.load(Ordering::Acquire) {
            LATCHED => None,
            generation => NonZeroU64::new(generation),
        }
    }

    pub fn is_latched(&self) -> bool {
        self.0.load(Ordering::Acquire) == LATCHED
    }

    fn transition(&self, next: u64) -> Result<(), GateError> {
        self.0
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |state| {
                (state != LATCHED).then_some(next)
            })
            .map(drop)
            .map_err(|_| GateError::Latched)
    }
}

#[cfg(test)]
mod tests {
    use super::{GateError, GenerationGate};
    use std::num::NonZeroU64;

    fn generation(value: u64) -> NonZeroU64 {
        NonZeroU64::new(value).expect("nonzero")
    }

    #[test]
    fn starts_invalid_and_tracks_the_candidate() {
        let gate = GenerationGate::new();
        assert_eq!(gate.current(), None);
        assert_eq!(gate.open(generation(1)), Ok(()));
        assert_eq!(gate.current(), Some(generation(1)));
        gate.revoke();
        assert_eq!(gate.current(), None);
        assert_eq!(gate.open(generation(2)), Ok(()));
        assert_eq!(gate.current(), Some(generation(2)));
    }

    #[test]
    fn latched_failure_survives_revocation_and_reopening() {
        let gate = GenerationGate::new();
        assert_eq!(gate.open(generation(1)), Ok(()));
        gate.latch_failure();
        assert_eq!(gate.current(), None);
        gate.revoke();
        assert!(gate.is_latched());
        assert_eq!(gate.open(generation(2)), Err(GateError::Latched));
        assert_eq!(gate.current(), None);
    }

    #[test]
    fn reserved_generation_cannot_forge_a_latch() {
        let gate = GenerationGate::new();
        assert_eq!(
            gate.open(generation(u64::MAX)),
            Err(GateError::ReservedGeneration)
        );
        assert!(!gate.is_latched());
    }

    #[test]
    fn concurrent_reopen_never_clears_a_latch() {
        let gate = GenerationGate::new();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                for value in 1..=10_000 {
                    let _ = gate.open(generation(value));
                    gate.revoke();
                }
            });
            scope.spawn(|| gate.latch_failure());
        });
        assert!(gate.is_latched());
        assert_eq!(gate.current(), None);
    }
}
