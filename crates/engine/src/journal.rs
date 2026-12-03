//! Write-ahead journal contract and its in-memory qualification adapter.
//!
//! Contract for the future durable journal (Lot 08):
//!
//! 1. **Header.** A journal starts with the [`TradingConfig`] of the run:
//!    session identifier, first client order counter, every capacity and the
//!    settlement currency. Replay requires it unchanged.
//! 2. **Records.** Every [`Input`] is appended with a contiguous engine
//!    sequence starting at 1, before the writer processes it (write-ahead).
//!    Refused inputs are journaled too: they raise reconciliation
//!    requirements and retain events, which replay must reproduce.
//! 3. **Determinism.** Processing depends only on the configuration and the
//!    ordered inputs: no clock, randomness or I/O. Client order identifiers
//!    are regenerated identically from the session and counter.
//! 4. **Durable acknowledgement boundary.** An input that leads to external
//!    order emission (a placement, an amendment, a cancel-replace) may be
//!    handed to an execution adapter only after its record is acknowledged
//!    durable (synced to the configured durability boundary). A crash before
//!    that point loses an order that was never sent; after it, recovery
//!    replays the record and treats the order as outcome-unknown until venue
//!    evidence resolves it.
//! 5. **Recovery.** Replaying a complete journal reconstructs orders, client
//!    and venue identifiers, the identifier counter, position accounting,
//!    fees, funding, reservations, applied execution and funding identities,
//!    tombstones and reconciliation state, exactly. A gap, a reordered
//!    sequence or a missing header makes the journal ineligible.
//!
//! The in-memory journal below implements records 2 and 3 for qualification.
//! It provides no durability, no crash recovery and no exactly-once guarantee
//! across process restarts.

//!
//! **Restatement (Lot 04-R2).** A `Restate` input is journaled write-ahead
//! like any input and is followed by a [`JournalEntry::RestatementAudit`]
//! record: the audit the engine produced (committed or refused). Room for
//! both records is checked before the input is processed, so a restatement
//! never commits without its audit. Replay reprocesses the input and
//! requires the regenerated audit to equal the recorded one. Original
//! records are never rewritten or removed.

//!
//! **Memory (Lot 04-R3).** A record owns its input's evidence (moved in,
//! never cloned). Besides its record count the journal bounds the heap bytes
//! its records own ([`InMemoryJournal::memory_limit`]); admission checks
//! both before anything is appended or processed, so an input refused for
//! journal memory is neither journaled nor processed (like a full journal).
//! The figures are the engine's byte model ([`Input::owned_bytes`]), not
//! the process RSS. Admission is a property of this adapter, not an engine
//! decision: replay never re-runs it. The recovery budget (an engine
//! decision, journaled and replayed) is checked when the input is
//! processed.
//!
//! **Saturation.** A full journal refuses every input, cancellations and
//! venue facts included: write-ahead is never bypassed. The durable journal
//! (Lot 08) must reserve capacity for cancellations and venue facts, and the
//! emergency cancellation path must not depend on it (Lots 07 and 08).

use crate::orders::ConfigError;
use crate::trading::recovery_budget::AUDIT_BYTES;
use crate::trading::{Input, Outcome, ProcessError, RestatementAudit, TradingConfig, TradingState};
use std::fmt;

/// What a journal record holds.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum JournalEntry {
    /// An input, appended before it is processed.
    Input(Input),
    /// The audit of the restatement input recorded just before it.
    RestatementAudit(Box<RestatementAudit>),
}

/// One journal record.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct JournalRecord {
    pub sequence: u64,
    pub entry: JournalEntry,
}

impl JournalRecord {
    /// The input of an input record.
    pub const fn input(&self) -> Option<&Input> {
        match &self.entry {
            JournalEntry::Input(input) => Some(input),
            JournalEntry::RestatementAudit(_) => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum JournalError {
    /// The bounded journal is full: the input must not be processed.
    Full,
    /// The records would own more heap bytes than the journal's memory
    /// limit: the input must not be processed.
    MemoryBudget { needed: u64, available: u64 },
}

impl fmt::Display for JournalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Full => f.write_str("journal is full"),
            Self::MemoryBudget { needed, available } => write!(
                f,
                "journal memory: {needed} bytes needed, {available} available"
            ),
        }
    }
}

/// Default limit on the heap bytes journal records own: 256 MiB (four times
/// the default recovery working budget).
pub const DEFAULT_JOURNAL_MEMORY_BYTES: u64 = 256 << 20;

impl std::error::Error for JournalError {}

/// Bounded in-memory journal. Records own the inputs (moved in).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InMemoryJournal {
    config: TradingConfig,
    records: Vec<JournalRecord>,
    limit: usize,
    /// Heap bytes owned by the records (evidence, audit boxes).
    owned: u64,
    memory_limit: u64,
}

impl InMemoryJournal {
    /// Reserves `capacity` records up front; the default memory limit.
    pub fn new(config: TradingConfig, capacity: usize) -> Self {
        Self::with_memory_limit(config, capacity, DEFAULT_JOURNAL_MEMORY_BYTES)
    }

    /// Reserves `capacity` records up front; records may own at most
    /// `memory_limit` heap bytes.
    pub fn with_memory_limit(config: TradingConfig, capacity: usize, memory_limit: u64) -> Self {
        Self {
            config,
            records: Vec::with_capacity(capacity),
            limit: capacity,
            owned: 0,
            memory_limit,
        }
    }

    /// Heap bytes the records own now.
    pub const fn owned_bytes(&self) -> u64 {
        self.owned
    }

    pub const fn memory_limit(&self) -> u64 {
        self.memory_limit
    }

    /// Bytes of the preallocated record array (fixed at construction).
    pub fn record_bytes(&self) -> u64 {
        (self.records.capacity() as u64).saturating_mul(size_of::<JournalRecord>() as u64)
    }

    /// Checks that `records` more records owning `bytes` more heap bytes
    /// fit. Pure.
    pub fn check_room(&self, records: usize, bytes: u64) -> Result<(), JournalError> {
        if self.room() < records {
            return Err(JournalError::Full);
        }
        let available = self.memory_limit.saturating_sub(self.owned);
        if bytes > available {
            return Err(JournalError::MemoryBudget {
                needed: bytes,
                available,
            });
        }
        Ok(())
    }

    pub const fn config(&self) -> &TradingConfig {
        &self.config
    }

    pub fn records(&self) -> &[JournalRecord] {
        &self.records
    }

    /// Records that can still be appended.
    pub fn room(&self) -> usize {
        self.limit - self.records.len()
    }

    fn push(&mut self, entry: JournalEntry) -> Result<u64, JournalError> {
        let bytes = match &entry {
            JournalEntry::Input(input) => input.owned_bytes(),
            JournalEntry::RestatementAudit(_) => AUDIT_BYTES,
        };
        self.check_room(1, bytes)?;
        self.owned += bytes;
        let sequence = self.records.len() as u64 + 1;
        self.records.push(JournalRecord { sequence, entry });
        Ok(sequence)
    }

    /// Appends `input` with the next sequence. Write-ahead: call before
    /// processing it.
    pub fn append(&mut self, input: Input) -> Result<u64, JournalError> {
        self.push(JournalEntry::Input(input))
    }

    /// Appends the audit of the restatement input appended last.
    pub fn append_audit(&mut self, audit: RestatementAudit) -> Result<u64, JournalError> {
        self.push(JournalEntry::RestatementAudit(Box::new(audit)))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReplayError {
    Config(ConfigError),
    /// Sequences must be contiguous from 1.
    SequenceGap {
        expected: u64,
        found: u64,
    },
    /// An audit record that does not directly follow a restatement input.
    UnexpectedAudit {
        sequence: u64,
    },
    /// The replayed restatement produced another audit than the recorded
    /// one: the journal does not reproduce the recorded decision.
    AuditMismatch {
        sequence: u64,
    },
    /// A restatement input followed by something other than its audit (only
    /// the last record may lack it, a crash before the audit append).
    MissingAudit {
        sequence: u64,
    },
}

impl fmt::Display for ReplayError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Config(error) => write!(f, "invalid journal header: {error}"),
            Self::SequenceGap { expected, found } => {
                write!(f, "journal sequence {found} where {expected} was expected")
            }
            Self::UnexpectedAudit { sequence } => {
                write!(f, "audit record {sequence} follows no restatement input")
            }
            Self::AuditMismatch { sequence } => {
                write!(
                    f,
                    "replayed restatement differs from audit record {sequence}"
                )
            }
            Self::MissingAudit { sequence } => {
                write!(f, "restatement input {sequence} has no audit record")
            }
        }
    }
}

impl std::error::Error for ReplayError {}

/// A journaling writer: appends each input before processing it.
#[derive(Clone, Debug)]
pub struct JournaledState {
    pub state: TradingState,
    pub journal: InMemoryJournal,
}

impl JournaledState {
    pub fn new(config: TradingConfig, journal_capacity: usize) -> Result<Self, ConfigError> {
        Self::with_memory_limit(config, journal_capacity, DEFAULT_JOURNAL_MEMORY_BYTES)
    }

    pub fn with_memory_limit(
        config: TradingConfig,
        journal_capacity: usize,
        memory_limit: u64,
    ) -> Result<Self, ConfigError> {
        Ok(Self {
            state: TradingState::new(config)?,
            journal: InMemoryJournal::with_memory_limit(config, journal_capacity, memory_limit),
        })
    }

    /// Journals then processes. A full journal, or one whose records would
    /// exceed its memory limit, refuses the input unprocessed. A restatement
    /// needs room for its input and its audit record; both (records and
    /// bytes) are checked before anything is appended or processed. The
    /// input is moved into the journal, never cloned.
    pub fn submit(&mut self, input: Input) -> Result<Result<Outcome, ProcessError>, JournalError> {
        let restates = matches!(input, Input::Restate(_));
        let (records, audit) = if restates { (2, AUDIT_BYTES) } else { (1, 0) };
        let bytes = input.owned_bytes().saturating_add(audit);
        self.journal.check_room(records, bytes)?;
        self.journal.append(input)?;
        let records = self.journal.records();
        let Some(input) = records[records.len() - 1].input() else {
            unreachable!("an input was just appended")
        };
        let result = self.state.process(input);
        if restates {
            let Some(audit) = self.state.last_restatement().copied() else {
                unreachable!("every restatement attempt records an audit")
            };
            self.journal.append_audit(audit)?;
        }
        Ok(result)
    }
}

/// Rebuilds the state from a configuration and records, returning it with
/// each input record's result. Audit records are verified, not processed.
pub fn replay(
    config: TradingConfig,
    records: &[JournalRecord],
) -> Result<(TradingState, Vec<Result<Outcome, ProcessError>>), ReplayError> {
    let mut state = TradingState::new(config).map_err(ReplayError::Config)?;
    let mut results = Vec::with_capacity(records.len());
    let mut awaiting_audit: Option<u64> = None;
    for (expected, record) in (1_u64..).zip(records) {
        if record.sequence != expected {
            return Err(ReplayError::SequenceGap {
                expected,
                found: record.sequence,
            });
        }
        match &record.entry {
            JournalEntry::Input(input) => {
                if let Some(sequence) = awaiting_audit {
                    return Err(ReplayError::MissingAudit { sequence });
                }
                results.push(state.process(input));
                if matches!(input, Input::Restate(_)) {
                    awaiting_audit = Some(record.sequence);
                }
            }
            JournalEntry::RestatementAudit(audit) => {
                if awaiting_audit.take().is_none() {
                    return Err(ReplayError::UnexpectedAudit {
                        sequence: record.sequence,
                    });
                }
                if state.last_restatement() != Some(&**audit) {
                    return Err(ReplayError::AuditMismatch {
                        sequence: record.sequence,
                    });
                }
            }
        }
    }
    Ok((state, results))
}
