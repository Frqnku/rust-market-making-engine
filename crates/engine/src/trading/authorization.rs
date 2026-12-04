//! Execution authorization and evidence authority (Lot 04-R3, decisions 23
//! and 31; [ADR 0009](../../../../docs/adr/0009-execution-authorization-and-evidence-authority.md)).
//!
//! Accounting status and permission to emit orders are separate questions.
//! [`AccountingStatus`](super::AccountingStatus) says how the current figures
//! were established; [`ExecutionMode`] and
//! [`TradingState::authorization`](super::TradingState::authorization) say
//! whether an exposure-increasing action may proceed. No accounting status
//! grants permission on its own.
//!
//! The mode is part of the configuration (the journal header): no input can
//! change it, and replay reproduces every authorization decision.

use super::HistoryProvenance;
use crate::reconciliation::PlacementBlock;
use std::fmt;

/// Where exposure-increasing orders go. Fixed for the life of a
/// [`TradingState`](super::TradingState).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExecutionMode {
    /// Offline simulation and paper trading: orders reach only a simulated
    /// venue inside the process, never an exchange.
    Simulation,
    /// Venue-connected execution, Testnet or Mainnet. The default. Order
    /// emission needs authenticated history, an authoritative execution
    /// ordering with continuity, a durable journal and a qualified consistency
    /// boundary (Lot 08); this build provides none of them, so every
    /// exposure-increasing action is refused (fail closed).
    Venue,
}

impl ExecutionMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Simulation => "simulation",
            Self::Venue => "venue",
        }
    }

    /// What evidence of `provenance` may establish in this mode.
    ///
    /// | Provenance | Simulation | Venue |
    /// | --- | --- | --- |
    /// | `InternallyValidated` | unauthoritative | unauthoritative |
    /// | `VenueObserved` | unauthoritative | unauthoritative |
    /// | `SimulatedVenue` | authoritative | inadmissible |
    /// | `ExternallyAuthenticated` | authoritative | authoritative |
    pub const fn authority(self, provenance: HistoryProvenance) -> EvidenceAuthority {
        match (provenance, self) {
            (HistoryProvenance::InternallyValidated | HistoryProvenance::VenueObserved, _) => {
                EvidenceAuthority::Unauthoritative
            }
            (HistoryProvenance::SimulatedVenue, Self::Simulation)
            | (HistoryProvenance::ExternallyAuthenticated(_), _) => {
                EvidenceAuthority::Authoritative
            }
            (HistoryProvenance::SimulatedVenue, Self::Venue) => EvidenceAuthority::Inadmissible,
        }
    }
}

/// What evidence may establish, given its provenance and the mode.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EvidenceAuthority {
    /// Checked for internal consistency only. It can verify local state (and
    /// fail closed when it disagrees) but never resolves an obligation,
    /// never proves that an event is absent and never replaces state.
    Unauthoritative,
    /// The venue (or, in simulation, the simulated venue) vouches for it:
    /// complete evidence at the current boundary resolves the obligations it
    /// covers, and may restate accounting.
    Authoritative,
    /// Not admissible in this mode: simulated-venue evidence offered to a
    /// venue-connected session (a configuration fault).
    Inadmissible,
}

/// Why an exposure-increasing action (placement, amendment, cancel-replace)
/// is not authorized now. Cancellations need no authorization.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AuthorizationDenied {
    /// A business block: obligations, recovery, attribution, uncertainty or
    /// missing executions (precedence of [`PlacementBlock`]).
    Blocked(PlacementBlock),
    /// Venue-connected execution is unavailable in this build whatever the
    /// accounting status: authenticated history (`VenueAttestation`), the
    /// authoritative ordering key with continuity proof and the durable
    /// journal belong to Lot 08.
    VenueExecutionUnavailable,
}

impl fmt::Display for AuthorizationDenied {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Blocked(block) => write!(f, "{block}"),
            Self::VenueExecutionUnavailable => {
                f.write_str("venue-connected execution is unavailable (fail closed until Lot 08)")
            }
        }
    }
}
