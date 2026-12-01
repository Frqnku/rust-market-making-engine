//! Venue-independent identifiers, units, book structure, exact market
//! indicators, order lifecycle, position accounting rules, exact fair value
//! and instrument quote constraints for a single perpetual instrument.

use std::num::{NonZeroU32, NonZeroU64};

mod accounting;
mod amount;
mod book;
pub mod constraints;
mod fair_value;
mod ids;
mod indicators;
pub mod order;
pub mod wide;

pub use accounting::{AccountingError, FillEffect, PositionAccounting, ValuationPrice};
pub use amount::{Fee, Funding, Notional, Pnl, QUOTE_AMOUNT_SCALE, SignedQuantity};
pub use book::{
    BookInvariantError, BookLevel, BookSide, MAX_BOOK_DEPTH, ValidatedBookSnapshot,
    check_book_sides,
};
pub use constraints::{
    ConstraintError, InstrumentConstraints, PriceNormalizationError, PriceRules, QuantityRules,
    Rounding,
};
pub use fair_value::{
    FairValue, FeeRate, MAX_FAIR_VALUE_DENOMINATOR, PartsPerMillion, RelativeSpread,
};
pub use ids::{
    ClientOrderId, ClientOrderIdSequence, ClientOrderIdsExhausted, CurrencyId, ExchangeOrderId,
    ExecutionId, FundingId, RequestId, RequestIdSequence, RequestIdsExhausted, RequestKind,
    SessionId,
};
pub use indicators::{CumulativeQuantity, Imbalance, ImbalanceError, MidPrice, Spread};
pub use order::{
    NoChange, Order, OrderError, OrderParams, OrderStatus, PendingAmend, PendingCancel,
    ReportedStatus, RequestState, Transition,
};

/// Positive quote-currency price per base unit, in millionths.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct Price(NonZeroU64);

impl Price {
    pub const SCALE: u64 = 1_000_000;

    pub const fn from_atoms(atoms: u64) -> Option<Self> {
        match NonZeroU64::new(atoms) {
            Some(atoms) => Some(Self(atoms)),
            None => None,
        }
    }

    pub const fn atoms(self) -> u64 {
        self.0.get()
    }
}

/// Non-negative size in millionths of a base unit.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct Quantity(u64);

impl Quantity {
    pub const SCALE: u64 = 1_000_000;

    pub const fn from_atoms(atoms: u64) -> Self {
        Self(atoms)
    }

    pub const fn atoms(self) -> u64 {
        self.0
    }

    pub const fn is_zero(self) -> bool {
        self.0 == 0
    }
}

/// Stable positive identifier assigned by the engine's instrument catalog.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct InstrumentId(NonZeroU32);

impl InstrumentId {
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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Side {
    Buy,
    Sell,
}

/// Source wall time in milliseconds since the Unix epoch.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct UnixMillis(u64);

impl UnixMillis {
    pub const fn new(millis: u64) -> Self {
        Self(millis)
    }

    pub const fn get(self) -> u64 {
        self.0
    }
}

#[cfg(test)]
mod tests {
    use super::{InstrumentId, Price, Quantity};

    #[test]
    fn price_rejects_zero_and_preserves_exact_atoms() {
        assert_eq!(Price::from_atoms(0), None);
        assert_eq!(
            Price::from_atoms(Price::SCALE + 1).map(Price::atoms),
            Some(1_000_001)
        );
        assert_eq!(
            Price::from_atoms(u64::MAX).map(Price::atoms),
            Some(u64::MAX)
        );
    }

    #[test]
    fn quantity_supports_zero_and_preserves_exact_atoms() {
        assert!(Quantity::from_atoms(0).is_zero());
        let quantity = Quantity::from_atoms(Quantity::SCALE + 1);
        assert!(!quantity.is_zero());
        assert_eq!(quantity.atoms(), 1_000_001);
    }

    #[test]
    fn instrument_identifiers_reserve_zero() {
        assert_eq!(InstrumentId::new(0), None);
        assert_eq!(
            InstrumentId::new(u32::MAX).map(InstrumentId::get),
            Some(u32::MAX)
        );
    }
}
