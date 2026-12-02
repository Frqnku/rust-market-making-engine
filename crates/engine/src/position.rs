//! Position manager: weighted average cost accounting, fees, funding and
//! valuation of one instrument in one settlement currency.
//!
//! This is instrument-level trading accounting, not an account balance or
//! margin system. Every amount is in the configured settlement currency
//! ([`CurrencyId`]); an amount in another currency is refused, never
//! converted or combined.

use crate::MonotonicNanos;
use crate::execution::FundingEvent;
use crate::index::FixedIndex;
use crate::orders::{ConfigError, check_capacity};
use mm_domain::{
    AccountingError, CurrencyId, Fee, FillEffect, Funding, FundingId, Notional, Pnl,
    PositionAccounting, Price, Quantity, Side, SignedQuantity, ValuationPrice,
};
use std::fmt;
use std::time::Duration;

pub const DEFAULT_FUNDING_CAPACITY: usize = 1_024;

/// A prepared fill: the complete next accounting state. Committing it is an
/// assignment.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PositionUpdate {
    accounting: PositionAccounting,
    fees: Fee,
    effect: FillEffect,
}

impl PositionUpdate {
    pub const fn effect(&self) -> FillEffect {
        self.effect
    }

    pub const fn accounting(&self) -> PositionAccounting {
        self.accounting
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FundingError {
    CurrencyMismatch {
        expected: CurrencyId,
        found: CurrencyId,
    },
    /// The identifier was applied with a different amount.
    Conflict,
    /// The identifier is at or below the highest evicted identifier and not
    /// remembered: it cannot be proven new.
    Unverifiable,
    Overflow,
}

impl fmt::Display for FundingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CurrencyMismatch { expected, found } => write!(
                f,
                "funding in currency {} differs from the settlement currency {}",
                found.get(),
                expected.get()
            ),
            Self::Conflict => f.write_str("funding identifier repeated with another amount"),
            Self::Unverifiable => f.write_str("funding identifier below the deduplication horizon"),
            Self::Overflow => f.write_str("funding total overflows"),
        }
    }
}

impl std::error::Error for FundingError {}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FundingOutcome {
    Applied,
    Duplicate,
}

/// Remembered funding identifiers: a ring of the most recent `capacity`
/// applications and a watermark, the highest identifier ever evicted.
/// Funding identifiers increase with the settled interval, so an identifier
/// above the watermark is either remembered or new; one at or below it that
/// is not remembered cannot be proven new and is refused.
#[derive(Clone, Debug, Eq, PartialEq)]
struct FundingLedger {
    ring: Vec<Option<(FundingId, Funding)>>,
    next: usize,
    index: FixedIndex<FundingId>,
    watermark: Option<FundingId>,
}

impl FundingLedger {
    fn new(capacity: usize) -> Self {
        Self {
            ring: vec![None; capacity],
            next: 0,
            index: FixedIndex::with_capacity(capacity)
                .unwrap_or_else(|| unreachable!("capacity is bounded")),
            watermark: None,
        }
    }

    fn find(&self, id: FundingId) -> Option<Funding> {
        let position = self.index.get(&id)?;
        self.ring[position as usize].map(|(_, amount)| amount)
    }

    fn insert(&mut self, id: FundingId, amount: Funding) {
        let at = self.next;
        if let Some((old, _)) = self.ring[at].take() {
            self.index.remove(&old);
            if self.watermark.is_none_or(|mark| old > mark) {
                self.watermark = Some(old);
            }
        }
        self.index.insert(id, at as u32);
        self.ring[at] = Some((id, amount));
        self.next = (at + 1) % self.ring.len();
    }
}

/// Source of a valuation price.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ValuationSource {
    /// Exact order book midpoint (Lot 03 `MidPrice`).
    Mid,
    /// Venue mark price.
    Mark,
}

/// A valuation price with its source and the monotonic time it was observed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Valuation {
    pub source: ValuationSource,
    pub price: ValuationPrice,
    pub observed_at: MonotonicNanos,
}

/// Why unrealized and net PnL are unavailable. A last known price is never
/// substituted.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ValuationError {
    /// No valuation price was supplied.
    Missing,
    /// The price reached the freshness limit.
    Stale {
        age: Duration,
    },
    /// `now` precedes the observation time.
    ClockFault,
    Overflow,
}

impl fmt::Display for ValuationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing => f.write_str("no valuation price"),
            Self::Stale { age } => write!(f, "valuation price is stale ({age:?} old)"),
            Self::ClockFault => f.write_str("valuation time is in the future"),
            Self::Overflow => f.write_str("valuation arithmetic overflows"),
        }
    }
}

impl std::error::Error for ValuationError {}

/// PnL components. `unrealized` and `net` are errors, not numbers, when the
/// valuation is missing, stale or unrepresentable.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PnlReport {
    pub realized: Pnl,
    pub fees: Fee,
    pub funding: Funding,
    pub unrealized: Result<Pnl, ValuationError>,
    pub net: Result<Pnl, ValuationError>,
    pub valuation: Option<Valuation>,
}

/// See the module documentation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PositionManager {
    currency: CurrencyId,
    accounting: PositionAccounting,
    fees: Fee,
    funding: Funding,
    fills: u64,
    fundings: u64,
    ledger: FundingLedger,
}

impl PositionManager {
    pub fn new(currency: CurrencyId, funding_capacity: usize) -> Result<Self, ConfigError> {
        check_capacity("funding capacity", funding_capacity)?;
        Ok(Self {
            currency,
            accounting: PositionAccounting::FLAT,
            fees: Fee::ZERO,
            funding: Funding::ZERO,
            fills: 0,
            fundings: 0,
            ledger: FundingLedger::new(funding_capacity),
        })
    }

    pub const fn currency(&self) -> CurrencyId {
        self.currency
    }

    pub const fn accounting(&self) -> PositionAccounting {
        self.accounting
    }

    pub const fn quantity(&self) -> SignedQuantity {
        self.accounting.quantity()
    }

    pub const fn entry_cost(&self) -> Notional {
        self.accounting.entry_cost()
    }

    pub const fn realized(&self) -> Pnl {
        self.accounting.realized()
    }

    /// Cumulative fees: positive expense, negative rebate.
    pub const fn fees(&self) -> Fee {
        self.fees
    }

    /// Cumulative funding: positive received, negative paid.
    pub const fn funding(&self) -> Funding {
        self.funding
    }

    pub const fn fills_applied(&self) -> u64 {
        self.fills
    }

    pub const fn fundings_applied(&self) -> u64 {
        self.fundings
    }

    /// The amount applied for funding `id`, if it is still remembered.
    pub fn funding_amount(&self, id: FundingId) -> Option<Funding> {
        self.ledger.find(id)
    }

    pub fn heap_bytes(&self) -> usize {
        self.ledger.ring.capacity() * size_of::<Option<(FundingId, Funding)>>()
            + self.ledger.index.heap_bytes()
    }

    /// Funding identities still remembered, with their amounts.
    pub fn remembered_fundings(&self) -> impl Iterator<Item = (FundingId, Funding)> + '_ {
        self.ledger.ring.iter().filter_map(|entry| *entry)
    }

    /// Highest funding identifier ever evicted from the ledger.
    pub const fn funding_watermark(&self) -> Option<FundingId> {
        self.ledger.watermark
    }

    /// Restatement candidates only (cold path): replaces the accounting with
    /// values reconstructed from a complete history and rebuilds the funding
    /// ledger from that history's settlements, in order. The watermark never
    /// decreases: it becomes the larger of the previous one and the highest
    /// identifier the rebuild evicts. Reuses the preallocated buffers.
    pub(crate) fn restate(
        &mut self,
        accounting: PositionAccounting,
        fees: Fee,
        funding: Funding,
        fills: u64,
        settlements: &[FundingEvent],
    ) {
        let previous = self.ledger.watermark;
        self.ledger.ring.fill(None);
        self.ledger.index.clear();
        self.ledger.next = 0;
        self.ledger.watermark = None;
        for event in settlements {
            self.ledger.insert(event.id, event.amount);
        }
        self.ledger.watermark = match (previous, self.ledger.watermark) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        self.accounting = accounting;
        self.fees = fees;
        self.funding = funding;
        self.fills = fills;
        self.fundings = settlements.len() as u64;
    }

    /// Prepares a fill and its fee. Pure; the fee currency is checked by the
    /// caller against [`Self::currency`].
    pub fn prepare_fill(
        &self,
        side: Side,
        price: Price,
        quantity: Quantity,
        fee: Fee,
    ) -> Result<PositionUpdate, AccountingError> {
        let (accounting, effect) = self.accounting.after_fill(side, price, quantity)?;
        let fees = self
            .fees
            .checked_add(fee)
            .ok_or(AccountingError::Overflow)?;
        Ok(PositionUpdate {
            accounting,
            fees,
            effect,
        })
    }

    /// Commits a prepared fill. Infallible.
    pub fn commit_fill(&mut self, update: PositionUpdate) {
        self.accounting = update.accounting;
        self.fees = update.fees;
        self.fills += 1;
    }

    /// What [`Self::apply_funding`] would conclude before applying: an error,
    /// `Some(Duplicate)` for a known identical settlement, or `None` for a
    /// new one. Pure.
    pub fn check_funding(
        &self,
        event: &FundingEvent,
    ) -> Result<Option<FundingOutcome>, FundingError> {
        if event.currency != self.currency {
            return Err(FundingError::CurrencyMismatch {
                expected: self.currency,
                found: event.currency,
            });
        }
        if let Some(amount) = self.ledger.find(event.id) {
            return if amount == event.amount {
                Ok(Some(FundingOutcome::Duplicate))
            } else {
                Err(FundingError::Conflict)
            };
        }
        if self.ledger.watermark.is_some_and(|mark| event.id <= mark) {
            return Err(FundingError::Unverifiable);
        }
        Ok(None)
    }

    /// Applies a funding settlement exactly once. A refused event changes
    /// nothing.
    pub fn apply_funding(&mut self, event: &FundingEvent) -> Result<FundingOutcome, FundingError> {
        if event.currency != self.currency {
            return Err(FundingError::CurrencyMismatch {
                expected: self.currency,
                found: event.currency,
            });
        }
        if let Some(amount) = self.ledger.find(event.id) {
            return if amount == event.amount {
                Ok(FundingOutcome::Duplicate)
            } else {
                Err(FundingError::Conflict)
            };
        }
        if self.ledger.watermark.is_some_and(|mark| event.id <= mark) {
            return Err(FundingError::Unverifiable);
        }
        let funding = self
            .funding
            .checked_add(event.amount)
            .ok_or(FundingError::Overflow)?;
        self.funding = funding;
        self.ledger.insert(event.id, event.amount);
        self.fundings += 1;
        Ok(FundingOutcome::Applied)
    }

    /// Unrealized PnL at a fresh valuation: `now − observed_at < max_age`.
    pub fn unrealized(
        &self,
        valuation: Option<&Valuation>,
        now: MonotonicNanos,
        max_age: Duration,
    ) -> Result<Pnl, ValuationError> {
        let valuation = valuation.ok_or(ValuationError::Missing)?;
        let age = now
            .checked_duration_since(valuation.observed_at)
            .ok_or(ValuationError::ClockFault)?;
        if age >= max_age {
            return Err(ValuationError::Stale { age });
        }
        self.accounting
            .unrealized(valuation.price)
            .map_err(|_| ValuationError::Overflow)
    }

    /// Every PnL component; net is `realized + unrealized − fees + funding`.
    pub fn pnl(
        &self,
        valuation: Option<&Valuation>,
        now: MonotonicNanos,
        max_age: Duration,
    ) -> PnlReport {
        let unrealized = self.unrealized(valuation, now, max_age);
        let net = unrealized.and_then(|unrealized| {
            Pnl::net(self.realized(), unrealized, self.fees, self.funding)
                .ok_or(ValuationError::Overflow)
        });
        PnlReport {
            realized: self.realized(),
            fees: self.fees,
            funding: self.funding,
            unrealized,
            net,
            valuation: valuation.copied(),
        }
    }
}
