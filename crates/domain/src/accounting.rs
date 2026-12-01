//! Weighted average cost (WAC) accounting of one net position.
//!
//! State: signed quantity `q` (quantity atoms), aggregate entry cost `C ≥ 0`
//! (10⁻¹² quote units) and cumulative realized PnL `R`. The rounded average
//! entry price is never stored: it is derived from `C / |q|` on demand.
//!
//! A fill of `x > 0` atoms at price `p` in direction `d` (+1 buy, −1 sell):
//!
//! - **Open or increase** (`q = 0` or `sign(q) = d`): `C' = C + p·x`,
//!   `q' = q + d·x`, `R' = R`. Exact.
//! - **Reduce** (`sign(q) = −d`, `x < |q|`): allocated cost
//!   `A = ⌊C·x / |q|⌋` (computed in 256 bits, truncated at the 10⁻¹² scale);
//!   `C' = C − A` keeps the residual; `q' = q + d·x`;
//!   `R' = R + (p·x − A)` for a long, `R + (A − p·x)` for a short.
//! - **Close** (`x = |q|`): `A = C` (the whole remaining cost, so `q' = 0` and
//!   `C' = 0` exactly), realized as for a reduction.
//! - **Flip** (`x > |q|`): close `|q|` as above, then open `x − |q|` at `p`:
//!   `C' = p·(x − |q|)`, `q' = d·(x − |q|)`.
//!
//! Conservation (exact, whatever the truncation): with the signed cash flow
//! `F = Σ sell p·x − Σ buy p·x`, `R − sign(q)·C = F` after every fill.
//!
//! Unrealized PnL at a valuation price `m` (exact rational `twice / 2`):
//! `U = m·|q| − C` for a long and `C − m·|q|` for a short, rounded toward
//! negative infinity when `m·|q|` has a half 10⁻¹² unit: never overstates a
//! gain.

use crate::amount::{Notional, Pnl, SignedQuantity};
use crate::wide::{mul_div, mul_div_floor, signed_difference};
use crate::{MidPrice, Price, Quantity, Side};
use std::fmt;

/// An accounting rule a fill or valuation cannot satisfy. The state that
/// produced it is unchanged.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AccountingError {
    ZeroQuantity,
    /// A result or a required intermediate leaves its type's range.
    Overflow,
}

impl fmt::Display for AccountingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ZeroQuantity => f.write_str("a fill must have a positive quantity"),
            Self::Overflow => f.write_str("accounting arithmetic overflows"),
        }
    }
}

impl std::error::Error for AccountingError {}

/// What one fill did to the position, for audit and tests.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FillEffect {
    /// Atoms that reduced or closed the existing position.
    pub closed: u64,
    /// Atoms that opened or increased a position (after a flip, the residual).
    pub opened: u64,
    /// Entry cost released by the closed atoms.
    pub allocated_cost: Notional,
    /// Realized PnL of the closed atoms.
    pub realized: Pnl,
}

/// Net position accounting under weighted average cost. Private fields: every
/// value is reached through [`Self::after_fill`], which keeps `C ≥ 0` and
/// `q = 0 ⇒ C = 0`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PositionAccounting {
    quantity: SignedQuantity,
    entry_cost: Notional,
    realized: Pnl,
}

impl PositionAccounting {
    pub const FLAT: Self = Self {
        quantity: SignedQuantity::ZERO,
        entry_cost: Notional::ZERO,
        realized: Pnl::ZERO,
    };

    pub const fn quantity(&self) -> SignedQuantity {
        self.quantity
    }

    /// Aggregate entry cost of the open position, nonnegative.
    pub const fn entry_cost(&self) -> Notional {
        self.entry_cost
    }

    /// Cumulative gross realized PnL (before fees and funding).
    pub const fn realized(&self) -> Pnl {
        self.realized
    }

    /// The state after a fill, and what the fill did. Pure: `self` is not
    /// modified, so a failure leaves nothing to undo.
    pub fn after_fill(
        &self,
        side: Side,
        price: Price,
        quantity: Quantity,
    ) -> Result<(Self, FillEffect), AccountingError> {
        if quantity.is_zero() {
            return Err(AccountingError::ZeroQuantity);
        }
        let x = quantity.atoms();
        let q = self.quantity.atoms();
        let increases = q == 0 || (q > 0) == matches!(side, Side::Buy);
        if increases {
            let added = Notional::of(price, quantity).ok_or(AccountingError::Overflow)?;
            let next = Self {
                quantity: self
                    .quantity
                    .checked_add_fill(side, quantity)
                    .ok_or(AccountingError::Overflow)?,
                entry_cost: self
                    .entry_cost
                    .checked_add(added)
                    .ok_or(AccountingError::Overflow)?,
                realized: self.realized,
            };
            let effect = FillEffect {
                closed: 0,
                opened: x,
                allocated_cost: Notional::ZERO,
                realized: Pnl::ZERO,
            };
            return Ok((next, effect));
        }

        let magnitude = self.quantity.magnitude();
        // `closed ≤ x`, so it fits a u64.
        let closed = u128::from(x).min(magnitude);
        let allocated = if closed == magnitude {
            self.entry_cost
        } else {
            // A < C because closed < |q|: the quotient is representable.
            let atoms = mul_div_floor(self.entry_cost.atoms().unsigned_abs(), closed, magnitude)
                .ok_or(AccountingError::Overflow)?;
            Notional::from_atoms(i128::try_from(atoms).map_err(|_| AccountingError::Overflow)?)
                .ok_or(AccountingError::Overflow)?
        };
        // Proceeds of the closed atoms: a u64 price times at most a u64
        // quantity always fits a u128; they may exceed i128 while their
        // difference with the allocated cost does not.
        let proceeds = u128::from(price.atoms()) * closed;
        let allocated_atoms = allocated.atoms().unsigned_abs();
        let pnl = if q > 0 {
            signed_difference(proceeds, allocated_atoms)
        } else {
            signed_difference(allocated_atoms, proceeds)
        }
        .map(Pnl::from_atoms)
        .ok_or(AccountingError::Overflow)?;
        let realized = self
            .realized
            .checked_add(pnl)
            .ok_or(AccountingError::Overflow)?;
        let remaining_cost = self
            .entry_cost
            .checked_sub(allocated)
            .ok_or(AccountingError::Overflow)?;
        let closed = u64::try_from(closed).map_err(|_| AccountingError::Overflow)?;
        let opened = x - closed;
        let (quantity, entry_cost) = if opened == 0 {
            let quantity = self
                .quantity
                .checked_add_fill(side, Quantity::from_atoms(x))
                .ok_or(AccountingError::Overflow)?;
            (quantity, remaining_cost)
        } else {
            // Flip: the old position is fully closed (remaining cost is zero).
            let opened_quantity = Quantity::from_atoms(opened);
            let cost = Notional::of(price, opened_quantity).ok_or(AccountingError::Overflow)?;
            let quantity = SignedQuantity::ZERO
                .checked_add_fill(side, opened_quantity)
                .ok_or(AccountingError::Overflow)?;
            (quantity, cost)
        };
        let next = Self {
            quantity,
            entry_cost,
            realized,
        };
        let effect = FillEffect {
            closed,
            opened,
            allocated_cost: allocated,
            realized: pnl,
        };
        Ok((next, effect))
    }

    /// Unrealized PnL of the open position at `price`, rounded toward negative
    /// infinity. Zero when flat.
    pub fn unrealized(&self, price: ValuationPrice) -> Result<Pnl, AccountingError> {
        let magnitude = self.quantity.magnitude();
        if magnitude == 0 {
            return Ok(Pnl::ZERO);
        }
        // value = twice × |q| / 2, exact as quotient and remainder.
        let (floor, remainder) =
            mul_div(price.twice_atoms(), magnitude, 2).ok_or(AccountingError::Overflow)?;
        // The value may exceed i128 while its difference with the cost does
        // not: subtract in u128 and check only the result.
        let cost = self.entry_cost.atoms().unsigned_abs();
        let atoms = if self.quantity.atoms() > 0 {
            // ⌊value − C⌋ = ⌊value⌋ − C.
            signed_difference(floor, cost)
        } else {
            // ⌊C − value⌋ = C − ⌈value⌉.
            floor
                .checked_add(u128::from(remainder != 0))
                .and_then(|value| signed_difference(cost, value))
        };
        atoms.map(Pnl::from_atoms).ok_or(AccountingError::Overflow)
    }

    /// The average entry price as the exact ratio `entry_cost / |q|` (10⁻¹²
    /// quote units over quantity atoms, which is price atoms). `None` when
    /// flat. Display code may round it; accounting never uses it.
    pub fn average_entry_price(&self) -> Option<(Notional, u128)> {
        let magnitude = self.quantity.magnitude();
        (magnitude != 0).then_some((self.entry_cost, magnitude))
    }
}

/// Price used to value a position, exact to half a price atom: a mark price
/// or the Lot 03 midpoint, kept as `twice_atoms / 2`.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct ValuationPrice {
    twice_atoms: u128,
}

impl ValuationPrice {
    /// The exact midpoint, half atom included.
    pub const fn from_mid(mid: MidPrice) -> Self {
        Self {
            twice_atoms: mid.twice_atoms(),
        }
    }

    /// A whole price (for example a venue mark price).
    pub const fn from_price(price: Price) -> Self {
        Self {
            twice_atoms: price.atoms() as u128 * 2,
        }
    }

    pub const fn twice_atoms(self) -> u128 {
        self.twice_atoms
    }
}

#[cfg(test)]
mod tests {
    use super::{AccountingError, PositionAccounting, ValuationPrice};
    use crate::{MidPrice, Notional, Pnl, Price, Quantity, Side, SignedQuantity};

    fn price(atoms: u64) -> Price {
        Price::from_atoms(atoms).expect("positive")
    }

    fn fill(state: PositionAccounting, side: Side, p: u64, x: u64) -> PositionAccounting {
        state
            .after_fill(side, price(p), Quantity::from_atoms(x))
            .expect("representable")
            .0
    }

    #[test]
    fn opening_and_increasing_add_exact_cost() {
        let long = fill(PositionAccounting::FLAT, Side::Buy, 100, 3);
        let long = fill(long, Side::Buy, 110, 2);
        assert_eq!(long.quantity().atoms(), 5);
        assert_eq!(long.entry_cost().atoms(), 300 + 220);
        assert_eq!(long.realized(), Pnl::ZERO);
        let short = fill(PositionAccounting::FLAT, Side::Sell, 100, 4);
        assert_eq!(short.quantity().atoms(), -4);
        assert_eq!(short.entry_cost().atoms(), 400);
    }

    #[test]
    fn partial_close_truncates_the_allocation_and_keeps_the_residual() {
        // Cost 10 over 3 atoms; closing 1 allocates ⌊10/3⌋ = 3, keeps 7.
        let long = fill(PositionAccounting::FLAT, Side::Buy, 3, 2);
        let long = fill(long, Side::Buy, 4, 1);
        assert_eq!(long.entry_cost().atoms(), 10);
        let (after, effect) = long
            .after_fill(Side::Sell, price(5), Quantity::from_atoms(1))
            .expect("fits");
        assert_eq!(effect.allocated_cost.atoms(), 3);
        assert_eq!(effect.realized.atoms(), 5 - 3);
        assert_eq!(after.entry_cost().atoms(), 7);
        assert_eq!(after.quantity().atoms(), 2);
        // The final close takes the whole residual: exactly zero remains.
        let flat = fill(after, Side::Sell, 5, 2);
        assert_eq!(flat.quantity(), SignedQuantity::ZERO);
        assert_eq!(flat.entry_cost(), Notional::ZERO);
        assert_eq!(flat.realized().atoms(), 2 + (10 - 7));
    }

    #[test]
    fn short_reduction_reverses_the_sign() {
        let short = fill(PositionAccounting::FLAT, Side::Sell, 100, 4);
        let (after, effect) = short
            .after_fill(Side::Buy, price(90), Quantity::from_atoms(1))
            .expect("fits");
        assert_eq!(effect.allocated_cost.atoms(), 100);
        assert_eq!(effect.realized.atoms(), 10);
        assert_eq!(after.quantity().atoms(), -3);
        assert_eq!(after.entry_cost().atoms(), 300);
    }

    #[test]
    fn flips_close_then_open_at_the_fill_price() {
        let long = fill(PositionAccounting::FLAT, Side::Buy, 100, 2);
        let (short, effect) = long
            .after_fill(Side::Sell, price(120), Quantity::from_atoms(5))
            .expect("fits");
        assert_eq!((effect.closed, effect.opened), (2, 3));
        assert_eq!(effect.realized.atoms(), 240 - 200);
        assert_eq!(short.quantity().atoms(), -3);
        assert_eq!(short.entry_cost().atoms(), 360);
        let (long, effect) = short
            .after_fill(Side::Buy, price(110), Quantity::from_atoms(4))
            .expect("fits");
        assert_eq!((effect.closed, effect.opened), (3, 1));
        assert_eq!(effect.realized.atoms(), 360 - 330);
        assert_eq!(long.quantity().atoms(), 1);
        assert_eq!(long.entry_cost().atoms(), 110);
        assert_eq!(long.realized().atoms(), 40 + 30);
    }

    #[test]
    fn zero_quantity_and_overflow_are_refused_without_a_new_state() {
        let state = fill(PositionAccounting::FLAT, Side::Buy, 100, 2);
        assert_eq!(
            state.after_fill(Side::Buy, price(1), Quantity::from_atoms(0)),
            Err(AccountingError::ZeroQuantity)
        );
        // (2^64 − 1)^2 exceeds i128::MAX: the notional itself overflows.
        assert_eq!(
            PositionAccounting::FLAT.after_fill(
                Side::Buy,
                price(u64::MAX),
                Quantity::from_atoms(u64::MAX)
            ),
            Err(AccountingError::Overflow)
        );
        // Repeated large fills reach the entry cost limit.
        let mut state = PositionAccounting::FLAT;
        let big = Quantity::from_atoms(u64::MAX / 2);
        let mut overflowed = false;
        for _ in 0..8 {
            match state.after_fill(Side::Buy, price(u64::MAX / 2), big) {
                Ok((next, _)) => state = next,
                Err(error) => {
                    assert_eq!(error, AccountingError::Overflow);
                    overflowed = true;
                    break;
                }
            }
        }
        assert!(overflowed);
    }

    #[test]
    fn large_partial_close_needs_the_wide_intermediate() {
        // C·x exceeds u128 while A = ⌊C·x/|q|⌋ fits.
        let big = u64::MAX / 4;
        let mut state = PositionAccounting::FLAT;
        for _ in 0..3 {
            state = fill(state, Side::Buy, big, big);
        }
        let cost = state.entry_cost().atoms() as u128;
        let x = big as u128 * 2;
        assert!(cost.checked_mul(x).is_none());
        let (after, effect) = state
            .after_fill(Side::Sell, price(big), Quantity::from_atoms(big * 2))
            .expect("representable");
        // Equal prices: allocation is exactly two thirds, nothing realized.
        assert_eq!(effect.allocated_cost.atoms() as u128, cost / 3 * 2);
        assert_eq!(effect.realized, Pnl::ZERO);
        assert_eq!(after.entry_cost().atoms() as u128, cost / 3);
    }

    #[test]
    fn unrealized_pnl_keeps_the_half_atom_and_rounds_down() {
        // Long 3 atoms at cost 300; mid (100 + 101) / 2 = 100.5.
        let long = fill(PositionAccounting::FLAT, Side::Buy, 100, 3);
        let mid = ValuationPrice::from_mid(MidPrice::between(price(100), price(101)));
        // 100.5 × 3 = 301.5 → 301 − 300 = 1 (half unit dropped, never gained).
        assert_eq!(long.unrealized(mid).map(Pnl::atoms), Ok(1));
        let short = fill(PositionAccounting::FLAT, Side::Sell, 100, 3);
        // 300 − 301.5 = −1.5 → −2.
        assert_eq!(short.unrealized(mid).map(Pnl::atoms), Ok(-2));
        // Even products are exact.
        let even = fill(PositionAccounting::FLAT, Side::Buy, 100, 2);
        assert_eq!(even.unrealized(mid).map(Pnl::atoms), Ok(1));
        let mark = ValuationPrice::from_price(price(90));
        assert_eq!(short.unrealized(mark).map(Pnl::atoms), Ok(30));
        assert_eq!(PositionAccounting::FLAT.unrealized(mark), Ok(Pnl::ZERO));
    }

    #[test]
    fn unrealized_pnl_refuses_unrepresentable_values() {
        let state = fill(PositionAccounting::FLAT, Side::Buy, 1, u64::MAX);
        let state = fill(state, Side::Buy, 1, u64::MAX);
        let top = ValuationPrice::from_price(price(u64::MAX));
        // (2^64 − 1) × 2 × (2^64 − 1) exceeds i128::MAX.
        assert_eq!(state.unrealized(top), Err(AccountingError::Overflow));
    }

    #[test]
    fn realized_pnl_is_exact_when_proceeds_exceed_i128() {
        // Long 2^64 − 1 atoms at 2^63 − 1: cost (2^63 − 1)(2^64 − 1) < i128::MAX.
        let open = (1_u64 << 63) - 1;
        let long = fill(PositionAccounting::FLAT, Side::Buy, open, u64::MAX);
        // Close at 2^64 − 1: proceeds (2^64 − 1)^2 > i128::MAX, but the
        // realized PnL (2^64 − 1) × 2^63 = 2^127 − 2^63 fits.
        let proceeds = u128::from(u64::MAX) * u128::from(u64::MAX);
        assert!(proceeds > i128::MAX as u128);
        let (flat, effect) = long
            .after_fill(Side::Sell, price(u64::MAX), Quantity::from_atoms(u64::MAX))
            .expect("representable (Lot 04 refused it)");
        let expected = i128::try_from(u128::from(u64::MAX) << 63).expect("2^127 - 2^63 fits");
        assert_eq!(effect.realized.atoms(), expected);
        assert_eq!(
            flat.realized().atoms(),
            (u128::from(u64::MAX) << 63) as i128
        );
        assert!(flat.quantity().is_zero() && flat.entry_cost().is_zero());
    }

    #[test]
    fn unrealized_pnl_is_exact_when_the_valuation_exceeds_i128() {
        // Long 2^64 − 1 atoms at 2^63 − 1, marked at 2^63 + 1: the valuation
        // 2^127 + 2^64 − 2^63 − 1 exceeds i128::MAX; the difference
        // 2 × (2^64 − 1) does not. Lot 04 refused it.
        let p = (1_u64 << 63) - 1;
        let long = fill(PositionAccounting::FLAT, Side::Buy, p, u64::MAX);
        let mark = ValuationPrice::from_price(price((1 << 63) + 1));
        assert!(u128::from((1_u64 << 63) + 1) * u128::from(u64::MAX) > i128::MAX as u128);
        assert_eq!(
            long.unrealized(mark).map(Pnl::atoms),
            Ok(2 * i128::from(u64::MAX))
        );
        // Short side with a half atom: value 1.5 × (2^64 − 1) is rounded up
        // in C − ⌈value⌉, so the result is rounded toward −∞.
        let short = fill(PositionAccounting::FLAT, Side::Sell, 1, u64::MAX);
        let half = ValuationPrice::from_mid(MidPrice::between(price(1), price(2)));
        let expected = -(i128::from(u64::MAX) / 2) - 1;
        assert_eq!(short.unrealized(half).map(Pnl::atoms), Ok(expected));
    }
}
