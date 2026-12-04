//! Recovery memory budget (Lot 04-R3, decision 26; ADR 0009).
//!
//! History verification and restatement are cold paths whose memory grows
//! with the evidence. The budget bounds it with explicit, configured limits
//! (part of [`TradingConfig`](super::TradingConfig), so of the journal
//! header): a decision depends only on the configuration and on the sizes
//! the evidence states and holds, never on the memory available to the
//! process, so replay reproduces it.
//!
//! Admission reads list lengths, declared counts and capacities only (O(1)):
//! oversized evidence is refused before it is fingerprinted, sorted, cloned
//! or replayed. Every formula uses checked arithmetic; an overflow is a
//! refusal ([`BudgetError::Overflow`]), never a wrap.
//!
//! The figures are a *logical* model of what this code allocates (element
//! sizes times allocated slots, the candidate's preallocated stores), not
//! the process RSS: allocator headers, alignment padding inside the
//! allocator, fragmentation and the allocator's own retention are not
//! counted. The model is checked against measured allocations in the
//! allocation tests.

use super::restatement::OrderTotal;
use super::{
    HistoryExecution, OrderedExecution, ReconciliationEvidence, ReportedOrder, RestatementAudit,
    RestatementEvidence, TradingState,
};
use crate::execution::FundingEvent;
use crate::orders::ConfigError;
use mm_domain::{ClientOrderId, ExecutionId, FundingId, Order, Side};
use std::fmt;

const fn bytes<T>() -> u64 {
    size_of::<T>() as u64
}

/// Evidence held per restatement execution (`OrderedExecution`).
pub const EVIDENCE_EXECUTION_BYTES: u64 = bytes::<OrderedExecution>();
/// Evidence held per history execution of a reconciliation.
pub const EVIDENCE_HISTORY_EXECUTION_BYTES: u64 = bytes::<HistoryExecution>();
/// Evidence held per funding settlement.
pub const EVIDENCE_FUNDING_BYTES: u64 = bytes::<FundingEvent>();
/// Evidence held per open order.
pub const EVIDENCE_OPEN_ORDER_BYTES: u64 = bytes::<ReportedOrder>();
/// The boxed restatement evidence itself.
pub const EVIDENCE_HEADER_BYTES: u64 = bytes::<RestatementEvidence>();
/// Restatement qualification buffers per history execution: sorted
/// identities with positions, per-order rows and per-order totals.
pub const QUALIFICATION_EXECUTION_BYTES: u64 =
    bytes::<(ExecutionId, u32)>() + bytes::<(ClientOrderId, Side, u64)>() + bytes::<OrderTotal>();
/// Restatement qualification buffers per order slot: the restated order plan
/// and the pinned identifier list.
pub const QUALIFICATION_ORDER_BYTES: u64 = bytes::<(u32, Order)>() + bytes::<ClientOrderId>();
/// History verification buffers per execution: sorted identities with
/// positions, per-order rows and totals.
pub const VERIFICATION_EXECUTION_BYTES: u64 =
    bytes::<(ExecutionId, u32)>() + 2 * bytes::<(ClientOrderId, u128)>();
/// History verification buffers per funding settlement.
pub const VERIFICATION_FUNDING_BYTES: u64 = bytes::<(FundingId, u32)>();
/// The boxed candidate state (its stores are counted separately).
pub const CANDIDATE_INLINE_BYTES: u64 = bytes::<TradingState>();
/// The audit record the journal keeps for a restatement.
pub const AUDIT_BYTES: u64 = bytes::<RestatementAudit>();

/// Explicit limits on recovery work. Every limit must be nonzero.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RecoveryBudget {
    /// Executions a history may state or hold.
    pub max_history_executions: u64,
    /// Funding settlements a history may state or hold.
    pub max_history_fundings: u64,
    /// Open orders the evidence may list.
    pub max_open_orders: u64,
    /// Temporary buffers of qualification or verification.
    pub max_qualification_bytes: u64,
    /// The restatement candidate (a capacity-preserving clone of the state).
    pub max_candidate_bytes: u64,
    /// Everything a recovery adds on top of the live state: evidence,
    /// temporary buffers, candidate and audit record.
    pub max_working_bytes: u64,
}

const MIB: u64 = 1 << 20;

impl RecoveryBudget {
    /// Defaults sized for one session of the default capacities:
    ///
    /// - 262,144 executions (2¹⁸; about 25 MiB of evidence and 28.6 MiB of
    ///   qualification buffers at 96 and 112 bytes per execution);
    /// - 65,536 funding settlements (hourly settlements for more than seven
    ///   years);
    /// - 4,096 open orders (the default order capacity: an open order the
    ///   engine does not retain is refused anyway);
    /// - 32 MiB of qualification buffers, 16 MiB of candidate (the default
    ///   stores take 4.8 MiB), 64 MiB of working memory in total.
    ///
    /// A longer session must rotate (Lot 08 durable checkpoints) or be
    /// configured with a larger budget explicitly.
    pub const DEFAULT: Self = Self {
        max_history_executions: 1 << 18,
        max_history_fundings: 1 << 16,
        max_open_orders: 4_096,
        max_qualification_bytes: 32 * MIB,
        max_candidate_bytes: 16 * MIB,
        max_working_bytes: 64 * MIB,
    };

    pub(crate) fn check(&self) -> Result<(), ConfigError> {
        let limits = [
            ("max history executions", self.max_history_executions),
            ("max history fundings", self.max_history_fundings),
            ("max open orders", self.max_open_orders),
            ("max qualification bytes", self.max_qualification_bytes),
            ("max candidate bytes", self.max_candidate_bytes),
            ("max working bytes", self.max_working_bytes),
        ];
        match limits.into_iter().find(|(_, value)| *value == 0) {
            Some((name, _)) => Err(ConfigError::RecoveryBudget { name }),
            None => Ok(()),
        }
    }

    /// Admits `demand` or refuses it. Pure, O(1), no allocation.
    pub fn admit(&self, demand: &RecoveryDemand) -> Result<RecoveryFootprint, BudgetError> {
        let limit = |demand: u64, limit: u64, error: fn(u64, u64) -> BudgetError| {
            if demand > limit {
                Err(error(demand, limit))
            } else {
                Ok(())
            }
        };
        limit(
            demand.executions,
            self.max_history_executions,
            |demand, limit| BudgetError::Executions { demand, limit },
        )?;
        limit(
            demand.fundings,
            self.max_history_fundings,
            |demand, limit| BudgetError::Fundings { demand, limit },
        )?;
        limit(demand.open_orders, self.max_open_orders, |demand, limit| {
            BudgetError::OpenOrders { demand, limit }
        })?;
        let footprint = demand.footprint().ok_or(BudgetError::Overflow)?;
        limit(
            footprint.qualification_bytes,
            self.max_qualification_bytes,
            |demand, limit| BudgetError::QualificationMemory { demand, limit },
        )?;
        limit(
            footprint.candidate_bytes,
            self.max_candidate_bytes,
            |demand, limit| BudgetError::CandidateMemory { demand, limit },
        )?;
        limit(
            footprint.working_bytes,
            self.max_working_bytes,
            |demand, limit| BudgetError::WorkingMemory { demand, limit },
        )?;
        Ok(footprint)
    }
}

impl Default for RecoveryBudget {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Which cold-path operation the demand is for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecoveryWork {
    /// `Input::Restate`: qualification, candidate, audit.
    Restatement,
    /// `Input::Reconcile` with a history: verification buffers only.
    HistoryVerification,
    /// `Input::Reconcile` without a history: open-order evidence only.
    Snapshot,
}

/// Sizes an evidence states and holds, read in O(1).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RecoveryDemand {
    pub work: RecoveryWork,
    /// Executions: the larger of the list length and the declared count.
    pub executions: u64,
    pub fundings: u64,
    pub open_orders: u64,
    /// Allocated entries (capacity) of each list: the memory the evidence
    /// holds, which may exceed its length.
    pub execution_slots: u64,
    pub funding_slots: u64,
    pub open_order_slots: u64,
    /// Order slots of the live state (bounds the per-order buffers).
    pub order_capacity: u64,
    /// Preallocated heap of the live state (the candidate clones it).
    pub state_heap_bytes: u64,
}

fn len(value: usize) -> u64 {
    // usize is at most 64 bits on every supported target.
    value as u64
}

impl RecoveryDemand {
    /// Demand of a restatement against a state with `order_capacity` slots
    /// and `state_heap_bytes` of preallocated stores.
    pub fn restatement(
        evidence: &RestatementEvidence,
        order_capacity: usize,
        state_heap_bytes: usize,
    ) -> Self {
        let history = &evidence.history;
        Self {
            work: RecoveryWork::Restatement,
            executions: len(history.executions.len()).max(history.declared_executions),
            fundings: len(history.fundings.len()).max(history.declared_fundings),
            open_orders: len(evidence.open_orders.len()),
            execution_slots: len(history.executions.capacity()),
            funding_slots: len(history.fundings.capacity()),
            open_order_slots: len(evidence.open_orders.capacity()),
            order_capacity: len(order_capacity),
            state_heap_bytes: len(state_heap_bytes),
        }
    }

    /// Demand of a reconciliation.
    pub fn reconciliation(evidence: &ReconciliationEvidence) -> Self {
        let (work, executions, fundings, execution_slots, funding_slots) = match &evidence.history {
            Some(history) => (
                RecoveryWork::HistoryVerification,
                len(history.executions.len()),
                len(history.fundings.len()),
                len(history.executions.capacity()),
                len(history.fundings.capacity()),
            ),
            None => (RecoveryWork::Snapshot, 0, 0, 0, 0),
        };
        Self {
            work,
            executions,
            fundings,
            open_orders: len(evidence.open_orders.len()),
            execution_slots,
            funding_slots,
            open_order_slots: len(evidence.open_orders.capacity()),
            order_capacity: 0,
            state_heap_bytes: 0,
        }
    }

    /// The modeled footprint, or `None` when a figure overflows `u64`.
    pub fn footprint(&self) -> Option<RecoveryFootprint> {
        let open = self
            .open_order_slots
            .checked_mul(EVIDENCE_OPEN_ORDER_BYTES)?;
        let fundings = self.funding_slots.checked_mul(EVIDENCE_FUNDING_BYTES)?;
        let footprint = match self.work {
            RecoveryWork::Restatement => {
                let evidence = self
                    .execution_slots
                    .checked_mul(EVIDENCE_EXECUTION_BYTES)?
                    .checked_add(fundings)?
                    .checked_add(open)?
                    .checked_add(EVIDENCE_HEADER_BYTES)?;
                let qualification = self
                    .executions
                    .checked_mul(QUALIFICATION_EXECUTION_BYTES)?
                    .checked_add(self.order_capacity.checked_mul(QUALIFICATION_ORDER_BYTES)?)?;
                let candidate = self.state_heap_bytes.checked_add(CANDIDATE_INLINE_BYTES)?;
                RecoveryFootprint {
                    evidence_bytes: evidence,
                    qualification_bytes: qualification,
                    candidate_bytes: candidate,
                    working_bytes: evidence
                        .checked_add(qualification)?
                        .checked_add(candidate)?
                        .checked_add(AUDIT_BYTES)?,
                }
            }
            RecoveryWork::HistoryVerification | RecoveryWork::Snapshot => {
                let evidence = self
                    .execution_slots
                    .checked_mul(EVIDENCE_HISTORY_EXECUTION_BYTES)?
                    .checked_add(fundings)?
                    .checked_add(open)?;
                let qualification = self
                    .executions
                    .checked_mul(VERIFICATION_EXECUTION_BYTES)?
                    .checked_add(self.fundings.checked_mul(VERIFICATION_FUNDING_BYTES)?)?;
                RecoveryFootprint {
                    evidence_bytes: evidence,
                    qualification_bytes: qualification,
                    candidate_bytes: 0,
                    working_bytes: evidence.checked_add(qualification)?,
                }
            }
        };
        Some(footprint)
    }
}

/// Modeled memory of one recovery operation, in bytes.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RecoveryFootprint {
    /// The evidence (owned by the caller, or by the journal once appended).
    pub evidence_bytes: u64,
    /// Temporary qualification or verification buffers.
    pub qualification_bytes: u64,
    /// The candidate state (restatement only).
    pub candidate_bytes: u64,
    /// Sum of the above plus the audit record.
    pub working_bytes: u64,
}

/// Why a recovery input exceeds the budget. Deterministic: derived from the
/// configuration and the evidence sizes only.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BudgetError {
    Executions {
        demand: u64,
        limit: u64,
    },
    Fundings {
        demand: u64,
        limit: u64,
    },
    OpenOrders {
        demand: u64,
        limit: u64,
    },
    QualificationMemory {
        demand: u64,
        limit: u64,
    },
    CandidateMemory {
        demand: u64,
        limit: u64,
    },
    WorkingMemory {
        demand: u64,
        limit: u64,
    },
    /// A requirement does not fit `u64`: refused, never wrapped.
    Overflow,
}

impl fmt::Display for BudgetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (what, demand, limit) = match *self {
            Self::Executions { demand, limit } => ("history executions", demand, limit),
            Self::Fundings { demand, limit } => ("history fundings", demand, limit),
            Self::OpenOrders { demand, limit } => ("open orders", demand, limit),
            Self::QualificationMemory { demand, limit } => ("qualification bytes", demand, limit),
            Self::CandidateMemory { demand, limit } => ("candidate bytes", demand, limit),
            Self::WorkingMemory { demand, limit } => ("working bytes", demand, limit),
            Self::Overflow => return f.write_str("recovery requirement overflows"),
        };
        write!(f, "{what}: {demand} exceeds the limit {limit}")
    }
}
