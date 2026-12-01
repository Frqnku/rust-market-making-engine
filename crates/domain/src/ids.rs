//! Order, execution, funding and currency identifiers.
//!
//! Each identifier is a distinct type with a documented uniqueness scope; none
//! converts implicitly into another.

use std::fmt;
use std::num::{NonZeroU32, NonZeroU64};

/// Identity of one engine session, the high 64 bits of every
/// [`ClientOrderId`] it issues.
///
/// Contract: a session identifier must be durably established (allocated and
/// persisted so that it is never issued again) before any order carrying it is
/// emitted to a venue. Nothing in this crate persists it: an in-memory value
/// alone does not make client order identifiers unique across restarts.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct SessionId(NonZeroU64);

impl SessionId {
    pub const fn new(id: u64) -> Option<Self> {
        match NonZeroU64::new(id) {
            Some(id) => Some(Self(id)),
            None => None,
        }
    }

    pub const fn get(self) -> u64 {
        self.0.get()
    }
}

/// Client order identifier: `session << 64 | counter`, 128 bits.
///
/// Hyperliquid accepts a client order identifier (`cloid`) of 128 bits,
/// written as 16 bytes in hexadecimal; [`Self::to_hex`] gives that
/// representation. Unique within a session by construction (the counter never
/// repeats); unique across sessions only under the [`SessionId`] contract.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct ClientOrderId(u128);

impl ClientOrderId {
    pub const fn new(session: SessionId, counter: u64) -> Self {
        Self(((session.get() as u128) << 64) | counter as u128)
    }

    /// An identifier received from outside (for example a venue event). It
    /// may belong to another session or to no session of this engine.
    pub const fn from_u128(value: u128) -> Self {
        Self(value)
    }

    pub const fn as_u128(self) -> u128 {
        self.0
    }

    /// The high 64 bits; zero for an identifier no session issued.
    pub const fn session_bits(self) -> u64 {
        (self.0 >> 64) as u64
    }

    pub const fn counter(self) -> u64 {
        self.0 as u64
    }

    /// `0x` followed by 32 lowercase hexadecimal digits.
    pub fn to_hex(self) -> String {
        format!("0x{:032x}", self.0)
    }
}

impl fmt::Display for ClientOrderId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "0x{:032x}", self.0)
    }
}

/// The counter space of a session is exhausted: no further identifier can be
/// issued without a new durably established session.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ClientOrderIdsExhausted;

/// Deterministic, allocation-free issuer of [`ClientOrderId`]s for one
/// session. The counter increases by one per issued identifier; the last
/// counter is `u64::MAX`, after which issuing fails instead of wrapping.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ClientOrderIdSequence {
    session: SessionId,
    /// The next counter to issue, `None` once `u64::MAX` has been issued.
    next: Option<u64>,
}

impl ClientOrderIdSequence {
    /// Starts at `first_counter`. A restarted session must resume above the
    /// highest counter durably recorded for it (Lot 08 journal contract).
    pub const fn new(session: SessionId, first_counter: u64) -> Self {
        Self {
            session,
            next: Some(first_counter),
        }
    }

    pub const fn session(&self) -> SessionId {
        self.session
    }

    /// The identifier the next [`Self::advance`] issues, without issuing it.
    pub const fn peek(&self) -> Result<ClientOrderId, ClientOrderIdsExhausted> {
        match self.next {
            Some(counter) => Ok(ClientOrderId::new(self.session, counter)),
            None => Err(ClientOrderIdsExhausted),
        }
    }

    /// Issues the next identifier.
    pub const fn advance(&mut self) -> Result<ClientOrderId, ClientOrderIdsExhausted> {
        match self.next {
            Some(counter) => {
                self.next = counter.checked_add(1);
                Ok(ClientOrderId::new(self.session, counter))
            }
            None => Err(ClientOrderIdsExhausted),
        }
    }

    /// Permanently retires identities through a durable high-water mark.
    pub fn skip_through(&mut self, through: u64) {
        if self.next.is_some_and(|next| next <= through) {
            self.next = through.checked_add(1);
        }
    }

    /// Whether `id` was issued by this sequence: same session and a counter
    /// below the next one.
    pub const fn has_issued(&self, id: ClientOrderId) -> bool {
        if id.session_bits() != self.session.get() {
            return false;
        }
        match self.next {
            Some(next) => id.counter() < next,
            None => true,
        }
    }
}

/// Identity of one asynchronous request about an existing order
/// (cancellation or amendment). Issued by the engine, monotonic, never zero,
/// unique within a session. A placement needs none: its client order
/// identifier is unique per attempt.
///
/// The venue adapter must map every request-specific answer (acceptance,
/// rejection, timeout) to the `RequestId` of the request it answers; an answer
/// it cannot map is not a request answer and must not be emitted as one.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct RequestId(NonZeroU64);

impl RequestId {
    pub const fn new(id: u64) -> Option<Self> {
        match NonZeroU64::new(id) {
            Some(id) => Some(Self(id)),
            None => None,
        }
    }

    pub const fn get(self) -> u64 {
        self.0.get()
    }
}

impl fmt::Display for RequestId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Kind of an order request.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum RequestKind {
    Cancel,
    Amend,
}

/// The request identifier space is exhausted.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RequestIdsExhausted;

/// Deterministic, allocation-free issuer of [`RequestId`]s: one by one from a
/// configured first value; after `u64::MAX` it refuses instead of wrapping.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RequestIdSequence {
    first: u64,
    next: Option<u64>,
}

impl RequestIdSequence {
    /// `first` is raised to 1 (zero is never an identifier).
    pub const fn new(first: u64) -> Self {
        let first = if first == 0 { 1 } else { first };
        Self {
            first,
            next: Some(first),
        }
    }

    pub const fn peek(&self) -> Result<RequestId, RequestIdsExhausted> {
        match self.next {
            Some(next) => match RequestId::new(next) {
                Some(id) => Ok(id),
                None => Err(RequestIdsExhausted),
            },
            None => Err(RequestIdsExhausted),
        }
    }

    pub const fn advance(&mut self) -> Result<RequestId, RequestIdsExhausted> {
        match self.peek() {
            Ok(id) => {
                self.next = id.get().checked_add(1);
                Ok(id)
            }
            Err(error) => Err(error),
        }
    }

    /// Permanently retires identities through a durable high-water mark.
    pub fn skip_through(&mut self, through: u64) {
        if self.next.is_some_and(|next| next <= through) {
            self.next = through.checked_add(1);
        }
    }

    /// Identifiers this sequence can still issue (`u64::MAX − next + 1`, zero
    /// once exhausted).
    pub const fn remaining(&self) -> u64 {
        match self.next {
            Some(next) => u64::MAX - next + 1,
            None => 0,
        }
    }

    /// Whether `id` was issued by this sequence (from the first value to
    /// below the next one).
    pub const fn has_issued(&self, id: RequestId) -> bool {
        id.get() >= self.first
            && match self.next {
                Some(next) => id.get() < next,
                None => true,
            }
    }
}

/// Venue order identifier (Hyperliquid `oid`, 64 bits). Unique per venue
/// environment as assigned by the venue; never generated locally.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct ExchangeOrderId(u64);

impl ExchangeOrderId {
    pub const fn new(id: u64) -> Self {
        Self(id)
    }

    pub const fn get(self) -> u64 {
        self.0
    }
}

impl fmt::Display for ExchangeOrderId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Identity of one execution (fill).
///
/// Uniqueness scope: one venue account on one venue environment, which is the
/// scope of one order manager. The venue adapter must map the venue's fill
/// fields to a value unique in that scope; this type asserts nothing about
/// which venue field guarantees it (to be established with Lot 08 fixtures).
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct ExecutionId(u128);

impl ExecutionId {
    pub const fn new(id: u128) -> Self {
        Self(id)
    }

    pub const fn get(self) -> u128 {
        self.0
    }
}

impl fmt::Display for ExecutionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Identity of one funding settlement for the instrument.
///
/// Scope and order: unique per instrument and account, and increasing with
/// the funding interval it settles (for example the interval time in
/// milliseconds). Deduplication relies on that order to bound its memory.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct FundingId(u64);

impl FundingId {
    pub const fn new(id: u64) -> Self {
        Self(id)
    }

    pub const fn get(self) -> u64 {
        self.0
    }
}

/// Catalog code of the currency an amount is denominated in. Amounts of
/// different currencies are never combined.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct CurrencyId(NonZeroU32);

impl CurrencyId {
    pub const fn new(id: u32) -> Option<Self> {
        match NonZeroU32::new(id) {
            Some(id) => Some(Self(id)),
            None => None,
        }
    }

    pub const fn get(self) -> u32 {
        self.0.get()
    }
}

#[cfg(test)]
mod tests {
    use super::{ClientOrderId, ClientOrderIdSequence, ClientOrderIdsExhausted, SessionId};

    fn session(id: u64) -> SessionId {
        SessionId::new(id).expect("nonzero")
    }

    #[test]
    fn client_identifiers_pack_session_and_counter() {
        let id = ClientOrderId::new(session(0x0102_0304_0506_0708), 0x1122_3344_5566_7788);
        assert_eq!(id.as_u128(), 0x0102_0304_0506_0708_1122_3344_5566_7788);
        assert_eq!(id.session_bits(), 0x0102_0304_0506_0708);
        assert_eq!(id.counter(), 0x1122_3344_5566_7788);
        assert_eq!(id.to_hex(), "0x01020304050607081122334455667788");
        assert_eq!(id.to_hex().len(), 2 + 32);
        assert_eq!(SessionId::new(0), None);
    }

    #[test]
    fn sequence_is_deterministic_and_never_wraps() {
        let mut ids = ClientOrderIdSequence::new(session(7), 1);
        assert_eq!(ids.peek(), ids.peek());
        let first = ids.advance().expect("available");
        let second = ids.advance().expect("available");
        assert_eq!((first.counter(), second.counter()), (1, 2));
        assert!(ids.has_issued(first) && ids.has_issued(second));
        assert!(!ids.has_issued(ClientOrderId::new(session(7), 3)));
        assert!(!ids.has_issued(ClientOrderId::new(session(8), 1)));

        let mut last = ClientOrderIdSequence::new(session(7), u64::MAX - 1);
        assert_eq!(last.advance().map(ClientOrderId::counter), Ok(u64::MAX - 1));
        assert_eq!(last.advance().map(ClientOrderId::counter), Ok(u64::MAX));
        assert_eq!(last.peek(), Err(ClientOrderIdsExhausted));
        assert_eq!(last.advance(), Err(ClientOrderIdsExhausted));
        assert!(last.has_issued(ClientOrderId::new(session(7), u64::MAX)));
    }
}
