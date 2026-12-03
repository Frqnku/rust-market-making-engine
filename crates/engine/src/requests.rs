//! Request identities and the bounded ledger used to correlate venue answers
//! with the request they answer.
//!
//! Every cancellation or amendment request receives a [`RequestId`] from one
//! deterministic sequence. The ledger remembers the last `capacity` requests
//! (client order, kind, outcome) in a ring with a fixed index. An answer is
//! applied only to the order's pending request with the same identity; an
//! answer to any other request is classified against the ledger:
//!
//! - same outcome already recorded: duplicate;
//! - timeout of a resolved request, or answer to a request made moot by a
//!   terminal order state: stale;
//! - opposite outcome, other order, other kind, never issued, or evicted:
//!   refused for reconciliation (`RequestMismatch`).
//!
//! A pending request's identity also lives in its order, so evicting its
//! ledger record never prevents matching the live answer.

use crate::execution::RequestAnswer;
use crate::index::{FixedIndex, IndexKey, mix64};
use mm_domain::{ClientOrderId, RequestId, RequestIdSequence, RequestIdsExhausted, RequestKind};

pub const DEFAULT_REQUEST_CAPACITY: usize = 8_192;

impl IndexKey for RequestId {
    const VACANT: Self = match RequestId::new(u64::MAX) {
        Some(id) => id,
        None => unreachable!(),
    };
    fn index_hash(&self) -> u64 {
        mix64(self.get())
    }
}

/// What is known about a request's result.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RequestOutcome {
    /// No answer yet (possibly timed out: the order holds the uncertainty).
    Pending,
    Accepted,
    Rejected,
    /// The order reached a terminal state (or a later fact superseded the
    /// request) before an answer arrived.
    Moot,
    /// No answer arrived, but executions beyond the confirmed quantity proved
    /// the amended quantity was in force before the order ended. The price
    /// and the venue's answer were not established: a later acceptance is
    /// consistent, a later rejection contradicts it.
    Evidenced,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RequestRecord {
    pub id: RequestId,
    pub client_id: ClientOrderId,
    pub kind: RequestKind,
    pub outcome: RequestOutcome,
}

/// How an answer that does not match the order's pending request relates to
/// its recorded request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Correlation {
    /// The answer repeats the recorded outcome.
    Duplicate,
    /// Older than recorded facts (timeout after an outcome, answer after
    /// the request became moot).
    Stale,
    /// The answer contradicts the recorded outcome.
    Contradicts,
}

/// Why an answer cannot be correlated.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RequestFault {
    /// Never issued by this session.
    Unknown,
    /// Issued, but its record was evicted: cannot be verified.
    Evicted,
    /// Issued for another order.
    WrongOrder,
    /// Issued as another kind of request.
    WrongKind,
    /// Contradicts the recorded outcome.
    ContradictsOutcome,
}

/// See the module documentation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RequestLedger {
    ids: RequestIdSequence,
    ring: Vec<Option<RequestRecord>>,
    next: usize,
    index: FixedIndex<RequestId>,
    evicted: u64,
}

impl RequestLedger {
    pub(crate) fn new(capacity: usize, first: u64) -> Self {
        Self {
            ids: RequestIdSequence::new(first),
            ring: vec![None; capacity],
            next: 0,
            index: FixedIndex::with_capacity(capacity)
                .unwrap_or_else(|| unreachable!("capacity is bounded")),
            evicted: 0,
        }
    }

    pub fn capacity(&self) -> usize {
        self.ring.len()
    }

    pub const fn evicted(&self) -> u64 {
        self.evicted
    }

    pub(crate) fn skip_identities_through(&mut self, through: u64) {
        self.ids.skip_through(through);
    }

    pub const fn sequence(&self) -> &RequestIdSequence {
        &self.ids
    }

    pub fn heap_bytes(&self) -> usize {
        self.ring.capacity() * size_of::<Option<RequestRecord>>() + self.index.heap_bytes()
    }

    pub fn get(&self, id: RequestId) -> Option<&RequestRecord> {
        let position = self.index.get(&id)?;
        self.ring[position as usize].as_ref()
    }

    /// The identity the next request will receive.
    pub(crate) fn peek(&self) -> Result<RequestId, RequestIdsExhausted> {
        self.ids.peek()
    }

    /// Records a new request. Infallible after [`Self::peek`] succeeded: the
    /// oldest record is evicted first, freeing one index entry.
    pub(crate) fn issue(&mut self, client_id: ClientOrderId, kind: RequestKind) -> RequestId {
        let id = match self.ids.advance() {
            Ok(id) => id,
            Err(_) => unreachable!("peeked before committing"),
        };
        let at = self.next;
        if let Some(old) = self.ring[at].take() {
            self.index.remove(&old.id);
            self.evicted += 1;
        }
        self.index.insert(id, at as u32);
        self.ring[at] = Some(RequestRecord {
            id,
            client_id,
            kind,
            outcome: RequestOutcome::Pending,
        });
        self.next = (at + 1) % self.ring.len();
        id
    }

    /// Records an outcome. A request whose record was evicted keeps no
    /// outcome (later answers to it are refused as unverifiable).
    pub(crate) fn resolve(&mut self, id: RequestId, outcome: RequestOutcome) {
        if let Some(position) = self.index.get(&id)
            && let Some(record) = self.ring[position as usize].as_mut()
        {
            record.outcome = outcome;
        }
    }

    /// Checks an answer's identity against the ledger, without mutation.
    pub(crate) fn check(
        &self,
        id: RequestId,
        client_id: ClientOrderId,
        kind: RequestKind,
    ) -> Result<RequestRecord, RequestFault> {
        let Some(record) = self.get(id) else {
            return Err(if self.ids.has_issued(id) {
                RequestFault::Evicted
            } else {
                RequestFault::Unknown
            });
        };
        if record.client_id != client_id {
            return Err(RequestFault::WrongOrder);
        }
        if record.kind != kind {
            return Err(RequestFault::WrongKind);
        }
        Ok(*record)
    }
}

/// Classifies an answer to a request that is not the order's pending one.
pub(crate) const fn correlate(record: &RequestRecord, answer: RequestAnswer) -> Correlation {
    match (record.outcome, answer) {
        (_, RequestAnswer::TimedOut) => Correlation::Stale,
        (RequestOutcome::Moot | RequestOutcome::Pending, _) => Correlation::Stale,
        (RequestOutcome::Accepted | RequestOutcome::Evidenced, RequestAnswer::Accepted)
        | (RequestOutcome::Rejected, RequestAnswer::Rejected) => Correlation::Duplicate,
        (RequestOutcome::Accepted | RequestOutcome::Evidenced, RequestAnswer::Rejected)
        | (RequestOutcome::Rejected, RequestAnswer::Accepted) => Correlation::Contradicts,
    }
}
