//! Exact top-of-book and depth indicators. Integer arithmetic only: no value
//! here is rounded or passes through floating point.

use crate::{MAX_BOOK_DEPTH, Price, Quantity};
use std::fmt;
use std::num::NonZeroU64;

/// Best ask minus best bid, in price atoms. Always positive: a spread exists
/// only for an uncrossed, unlocked top of book.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct Spread(NonZeroU64);

impl Spread {
    /// `None` unless `bid < ask`.
    pub const fn between(bid: Price, ask: Price) -> Option<Self> {
        match ask.atoms().checked_sub(bid.atoms()) {
            Some(atoms) => match NonZeroU64::new(atoms) {
                Some(atoms) => Some(Self(atoms)),
                None => None,
            },
            None => None,
        }
    }

    pub const fn atoms(self) -> u64 {
        self.0.get()
    }
}

/// Exact midpoint `(bid + ask) / 2`, stored as the numerator over an implicit
/// denominator of 2 so a half atom is never lost. It is deliberately not a
/// [`Price`]: rounding to an executable price belongs to pricing.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct MidPrice {
    twice_atoms: u128,
}

impl MidPrice {
    /// Infallible: two `u64` values always fit in a `u128`.
    pub const fn between(bid: Price, ask: Price) -> Self {
        Self {
            twice_atoms: bid.atoms() as u128 + ask.atoms() as u128,
        }
    }

    /// `bid_atoms + ask_atoms`, the numerator over 2.
    pub const fn twice_atoms(self) -> u128 {
        self.twice_atoms
    }

    /// Whole price atoms of the midpoint. Together with [`Self::has_half_atom`]
    /// it is an exact decomposition: `mid = integer_atoms + 0.5 × has_half_atom`.
    pub const fn integer_atoms(self) -> u128 {
        self.twice_atoms / 2
    }

    /// Whether the midpoint lies exactly half an atom above
    /// [`Self::integer_atoms`].
    pub const fn has_half_atom(self) -> bool {
        self.twice_atoms % 2 == 1
    }
}

/// Sum of level quantities, in quantity atoms (10^-6 base units).
///
/// A `u128` holds the sum of up to 2^64 `u64` quantities, so accumulating the
/// at most [`MAX_BOOK_DEPTH`] levels of a side cannot overflow.
#[derive(Clone, Copy, Debug, Default, Eq, Ord, PartialEq, PartialOrd)]
pub struct CumulativeQuantity(u128);

// The bound that makes side accumulation overflow-free.
const _: () = assert!((MAX_BOOK_DEPTH as u128) <= u128::MAX / (u64::MAX as u128));

impl CumulativeQuantity {
    pub const ZERO: Self = Self(0);

    pub const fn from_atoms(atoms: u128) -> Self {
        Self(atoms)
    }

    pub const fn atoms(self) -> u128 {
        self.0
    }

    /// Adds one level. `None` on overflow, which a sum of at most
    /// [`MAX_BOOK_DEPTH`] levels never reaches.
    pub const fn checked_add(self, quantity: Quantity) -> Option<Self> {
        match self.0.checked_add(quantity.atoms() as u128) {
            Some(atoms) => Some(Self(atoms)),
            None => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ImbalanceError {
    /// Both quantities are zero: the ratio is undefined.
    NoLiquidity,
    /// A checked step overflowed. Quantities of a 64-level book never do.
    Overflow,
}

impl fmt::Display for ImbalanceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoLiquidity => f.write_str("imbalance is undefined without liquidity"),
            Self::Overflow => f.write_str("imbalance arithmetic overflows"),
        }
    }
}

impl std::error::Error for ImbalanceError {}

/// Quantity imbalance `(bid − ask) / (bid + ask)` as an exact, unreduced
/// ratio in `[−1, +1]`. Equality compares the stored numerator and
/// denominator, so `1/2` and `2/4` are different values; both come from
/// different quantities.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Imbalance {
    numerator: i128,
    denominator: u128,
}

impl Imbalance {
    pub fn from_quantities(
        bid: CumulativeQuantity,
        ask: CumulativeQuantity,
    ) -> Result<Self, ImbalanceError> {
        let denominator = bid
            .atoms()
            .checked_add(ask.atoms())
            .ok_or(ImbalanceError::Overflow)?;
        if denominator == 0 {
            return Err(ImbalanceError::NoLiquidity);
        }
        let bid = i128::try_from(bid.atoms()).map_err(|_| ImbalanceError::Overflow)?;
        let ask = i128::try_from(ask.atoms()).map_err(|_| ImbalanceError::Overflow)?;
        let numerator = bid.checked_sub(ask).ok_or(ImbalanceError::Overflow)?;
        Ok(Self {
            numerator,
            denominator,
        })
    }

    /// `bid − ask`.
    pub const fn numerator(self) -> i128 {
        self.numerator
    }

    /// `bid + ask`, positive.
    pub const fn denominator(self) -> u128 {
        self.denominator
    }

    /// Exactly 0.
    pub const fn is_balanced(self) -> bool {
        self.numerator == 0
    }

    /// Exactly +1: no ask quantity.
    pub const fn is_bid_only(self) -> bool {
        self.numerator > 0 && self.numerator.unsigned_abs() == self.denominator
    }

    /// Exactly −1: no bid quantity.
    pub const fn is_ask_only(self) -> bool {
        self.numerator < 0 && self.numerator.unsigned_abs() == self.denominator
    }
}

#[cfg(test)]
mod tests {
    use super::{CumulativeQuantity, Imbalance, ImbalanceError, MidPrice, Spread};
    use crate::{MAX_BOOK_DEPTH, Price, Quantity};

    fn price(atoms: u64) -> Price {
        Price::from_atoms(atoms).expect("positive")
    }

    fn quantity(atoms: u128) -> CumulativeQuantity {
        CumulativeQuantity::from_atoms(atoms)
    }

    #[test]
    fn spread_is_positive_and_exact() {
        assert_eq!(
            Spread::between(price(10), price(13)).map(Spread::atoms),
            Some(3)
        );
        assert_eq!(
            Spread::between(price(1), price(u64::MAX)).map(Spread::atoms),
            Some(u64::MAX - 1)
        );
        assert_eq!(Spread::between(price(10), price(10)), None);
        assert_eq!(Spread::between(price(11), price(10)), None);
    }

    #[test]
    fn midpoint_keeps_the_half_atom() {
        let odd = MidPrice::between(price(60_475_000_000), price(60_475_000_001));
        assert_eq!(odd.twice_atoms(), 120_950_000_001);
        assert_eq!(odd.integer_atoms(), 60_475_000_000);
        assert!(odd.has_half_atom());
        let even = MidPrice::between(price(10), price(14));
        assert_eq!(even.twice_atoms(), 24);
        assert_eq!(even.integer_atoms(), 12);
        assert!(!even.has_half_atom());
    }

    #[test]
    fn midpoint_at_the_largest_prices_does_not_overflow() {
        let top = MidPrice::between(price(u64::MAX - 1), price(u64::MAX));
        assert_eq!(top.twice_atoms(), 2 * u128::from(u64::MAX) - 1);
        assert_eq!(top.integer_atoms(), u128::from(u64::MAX - 1));
        assert!(top.has_half_atom());
        let equal = MidPrice::between(price(u64::MAX), price(u64::MAX));
        assert_eq!(equal.twice_atoms(), 2 * u128::from(u64::MAX));
        assert!(!equal.has_half_atom());
        assert!(odd_ordering());
    }

    fn odd_ordering() -> bool {
        MidPrice::between(price(1), price(2)) < MidPrice::between(price(1), price(3))
    }

    #[test]
    fn cumulative_quantity_holds_a_full_side_of_maximal_levels() {
        let mut total = CumulativeQuantity::ZERO;
        for _ in 0..MAX_BOOK_DEPTH {
            total = total
                .checked_add(Quantity::from_atoms(u64::MAX))
                .expect("no overflow");
        }
        assert_eq!(total.atoms(), MAX_BOOK_DEPTH as u128 * u128::from(u64::MAX));
        assert_eq!(
            quantity(u128::MAX).checked_add(Quantity::from_atoms(1)),
            None
        );
    }

    #[test]
    fn imbalance_is_exact_at_its_bounds() {
        let balanced = Imbalance::from_quantities(quantity(7), quantity(7)).expect("defined");
        assert!(balanced.is_balanced());
        assert_eq!((balanced.numerator(), balanced.denominator()), (0, 14));
        let bid_only = Imbalance::from_quantities(quantity(5), quantity(0)).expect("defined");
        assert!(bid_only.is_bid_only() && !bid_only.is_ask_only());
        assert_eq!((bid_only.numerator(), bid_only.denominator()), (5, 5));
        let ask_only = Imbalance::from_quantities(quantity(0), quantity(3)).expect("defined");
        assert!(ask_only.is_ask_only() && !ask_only.is_bid_only());
        assert_eq!((ask_only.numerator(), ask_only.denominator()), (-3, 3));
        let skewed = Imbalance::from_quantities(quantity(3), quantity(1)).expect("defined");
        assert_eq!((skewed.numerator(), skewed.denominator()), (2, 4));
        assert!(!skewed.is_balanced() && !skewed.is_bid_only());
    }

    #[test]
    fn imbalance_without_liquidity_or_beyond_range_is_an_error() {
        assert_eq!(
            Imbalance::from_quantities(quantity(0), quantity(0)),
            Err(ImbalanceError::NoLiquidity)
        );
        assert_eq!(
            Imbalance::from_quantities(quantity(u128::MAX), quantity(1)),
            Err(ImbalanceError::Overflow)
        );
        // The sum fits but a quantity does not fit `i128`.
        assert_eq!(
            Imbalance::from_quantities(quantity(1 << 127), quantity(0)),
            Err(ImbalanceError::Overflow)
        );
        let largest = i128::MAX as u128;
        let extreme = Imbalance::from_quantities(quantity(largest), quantity(0)).expect("fits");
        assert!(extreme.is_bid_only());
    }

    #[test]
    fn imbalance_of_maximal_books_is_exact() {
        let side = MAX_BOOK_DEPTH as u128 * u128::from(u64::MAX);
        let full = Imbalance::from_quantities(quantity(side), quantity(side - 1)).expect("fits");
        assert_eq!(full.numerator(), 1);
        assert_eq!(full.denominator(), 2 * side - 1);
    }
}
