//! Signed position quantity and quote-currency amounts.
//!
//! | Type | Representation | Unit |
//! | --- | --- | --- |
//! | [`SignedQuantity`] | `i128` | 10⁻⁶ base units, positive long, negative short |
//! | [`Notional`] | nonnegative `i128` | 10⁻¹² quote units (price atom × quantity atom) |
//! | [`Pnl`] | `i128` | 10⁻¹² quote units (realized, unrealized or net) |
//! | [`Fee`] | `i128` | 10⁻¹² quote units, positive expense, negative rebate |
//! | [`Funding`] | `i128` | 10⁻¹² quote units, positive received, negative paid |
//!
//! Every operation is checked: overflow, including the negation of
//! `i128::MIN`, returns `None` and never wraps or saturates.

use crate::wide::WideSum;
use crate::{Price, Quantity, Side};
use std::fmt;

/// Atoms per quote unit for [`Notional`], [`Pnl`], [`Fee`] and [`Funding`]:
/// a price atom (10⁻⁶) times a quantity atom (10⁻⁶).
pub const QUOTE_AMOUNT_SCALE: i128 = 1_000_000_000_000;

/// Writes `atoms / 10^decimals` exactly, trimming trailing fractional zeros.
fn write_scaled(f: &mut fmt::Formatter<'_>, atoms: i128, decimals: u32) -> fmt::Result {
    let magnitude = atoms.unsigned_abs();
    let scale = 10_u128.pow(decimals);
    let (whole, mut fraction) = (magnitude / scale, magnitude % scale);
    if atoms < 0 {
        f.write_str("-")?;
    }
    write!(f, "{whole}")?;
    if fraction != 0 {
        let mut digits = decimals as usize;
        while fraction % 10 == 0 {
            fraction /= 10;
            digits -= 1;
        }
        write!(f, ".{fraction:0digits$}")?;
    }
    Ok(())
}

/// Signed position size in quantity atoms (10⁻⁶ base units): positive long,
/// negative short, zero flat.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct SignedQuantity(i128);

impl SignedQuantity {
    pub const ZERO: Self = Self(0);

    pub const fn from_atoms(atoms: i128) -> Self {
        Self(atoms)
    }

    pub const fn atoms(self) -> i128 {
        self.0
    }

    pub const fn is_zero(self) -> bool {
        self.0 == 0
    }

    /// Magnitude in atoms. Exact for `i128::MIN` (2¹²⁷).
    pub const fn magnitude(self) -> u128 {
        self.0.unsigned_abs()
    }

    /// The position after a fill of `quantity` on `side`.
    pub const fn checked_add_fill(self, side: Side, quantity: Quantity) -> Option<Self> {
        let quantity = quantity.atoms() as i128;
        let atoms = match side {
            Side::Buy => self.0.checked_add(quantity),
            Side::Sell => self.0.checked_sub(quantity),
        };
        match atoms {
            Some(atoms) => Some(Self(atoms)),
            None => None,
        }
    }
}

impl fmt::Display for SignedQuantity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write_scaled(f, self.0, 6)
    }
}

/// Nonnegative quote amount in 10⁻¹² quote units: a fill's price × quantity or
/// a position's aggregate entry cost.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct Notional(i128);

impl Notional {
    pub const ZERO: Self = Self(0);

    /// `None` for a negative value.
    pub const fn from_atoms(atoms: i128) -> Option<Self> {
        if atoms < 0 { None } else { Some(Self(atoms)) }
    }

    pub const fn atoms(self) -> i128 {
        self.0
    }

    pub const fn is_zero(self) -> bool {
        self.0 == 0
    }

    /// Exact `price × quantity`. The product of two `u64` values fits a
    /// `u128`; `None` when it exceeds `i128::MAX`.
    pub const fn of(price: Price, quantity: Quantity) -> Option<Self> {
        Self::of_atoms(price, quantity.atoms() as u128)
    }

    /// Exact `price × quantity_atoms` for a wide quantity.
    pub const fn of_atoms(price: Price, quantity_atoms: u128) -> Option<Self> {
        match (price.atoms() as u128).checked_mul(quantity_atoms) {
            Some(product) if product <= i128::MAX as u128 => Some(Self(product as i128)),
            _ => None,
        }
    }

    pub const fn checked_add(self, other: Self) -> Option<Self> {
        match self.0.checked_add(other.0) {
            Some(atoms) => Some(Self(atoms)),
            None => None,
        }
    }

    /// `None` when the result would be negative.
    pub const fn checked_sub(self, other: Self) -> Option<Self> {
        match self.0.checked_sub(other.0) {
            Some(atoms) if atoms >= 0 => Some(Self(atoms)),
            _ => None,
        }
    }
}

impl fmt::Display for Notional {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write_scaled(f, self.0, 12)
    }
}

macro_rules! signed_quote_amount {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
        pub struct $name(i128);

        impl $name {
            pub const ZERO: Self = Self(0);

            pub const fn from_atoms(atoms: i128) -> Self {
                Self(atoms)
            }

            pub const fn atoms(self) -> i128 {
                self.0
            }

            pub const fn checked_add(self, other: Self) -> Option<Self> {
                match self.0.checked_add(other.0) {
                    Some(atoms) => Some(Self(atoms)),
                    None => None,
                }
            }

            pub const fn checked_sub(self, other: Self) -> Option<Self> {
                match self.0.checked_sub(other.0) {
                    Some(atoms) => Some(Self(atoms)),
                    None => None,
                }
            }

            /// `None` for `i128::MIN`.
            pub const fn checked_neg(self) -> Option<Self> {
                match self.0.checked_neg() {
                    Some(atoms) => Some(Self(atoms)),
                    None => None,
                }
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write_scaled(f, self.0, 12)
            }
        }
    };
}

signed_quote_amount!(
    /// Profit (positive) or loss (negative) in 10⁻¹² quote units.
    Pnl
);
signed_quote_amount!(
    /// Trading fee in 10⁻¹² quote units: positive is an expense, negative a
    /// rebate.
    Fee
);
signed_quote_amount!(
    /// Funding cash flow in 10⁻¹² quote units: positive received, negative
    /// paid.
    Funding
);

impl Pnl {
    /// `realized + unrealized − fees + funding`, exact: only the final value
    /// must fit `i128`.
    pub const fn net(
        realized: Self,
        unrealized: Self,
        fees: Fee,
        funding: Funding,
    ) -> Option<Self> {
        // Exact in 256 bits: an intermediate sum may leave the i128 range
        // while the total does not.
        let Some(negated_fees) = WideSum::of(fees.0).checked_neg() else {
            return None;
        };
        let Some(sum) = WideSum::of(realized.0).checked_add(WideSum::of(unrealized.0)) else {
            return None;
        };
        let Some(sum) = sum.checked_add(negated_fees) else {
            return None;
        };
        let Some(sum) = sum.checked_add(WideSum::of(funding.0)) else {
            return None;
        };
        match sum.to_i128() {
            Some(atoms) => Some(Self(atoms)),
            None => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Fee, Funding, Notional, Pnl, QUOTE_AMOUNT_SCALE, SignedQuantity};
    use crate::{Price, Quantity, Side};

    fn price(atoms: u64) -> Price {
        Price::from_atoms(atoms).expect("positive")
    }

    #[test]
    fn notional_is_the_exact_product_and_refuses_beyond_i128() {
        let notional = Notional::of(price(60_000_500_000), Quantity::from_atoms(1_500_000));
        assert_eq!(
            notional.map(Notional::atoms),
            Some(60_000_500_000 * 1_500_000)
        );
        // 90,000.75 quote units.
        assert_eq!(
            notional.map(|n| n.atoms() / QUOTE_AMOUNT_SCALE),
            Some(90_000)
        );
        // (2^64 − 1)^2 exceeds i128::MAX.
        assert_eq!(
            Notional::of(price(u64::MAX), Quantity::from_atoms(u64::MAX)),
            None
        );
        assert_eq!(Notional::from_atoms(-1), None);
        assert_eq!(
            Notional::ZERO.checked_sub(Notional::from_atoms(1).expect("nonnegative")),
            None
        );
        let max = Notional::from_atoms(i128::MAX).expect("nonnegative");
        assert_eq!(
            max.checked_add(Notional::from_atoms(1).expect("nonnegative")),
            None
        );
    }

    #[test]
    fn signed_amounts_refuse_overflow_and_minimum_negation() {
        assert_eq!(Pnl::from_atoms(i128::MIN).checked_neg(), None);
        assert_eq!(
            Fee::from_atoms(i128::MAX).checked_add(Fee::from_atoms(1)),
            None
        );
        assert_eq!(
            Funding::from_atoms(i128::MIN).checked_sub(Funding::from_atoms(1)),
            None
        );
        assert_eq!(Pnl::from_atoms(-5).checked_neg().map(Pnl::atoms), Some(5));
    }

    #[test]
    fn net_pnl_applies_the_sign_conventions() {
        // 10 realized + 2 unrealized − 3 fee + 1 funding received = 10.
        let net = Pnl::net(
            Pnl::from_atoms(10),
            Pnl::from_atoms(2),
            Fee::from_atoms(3),
            Funding::from_atoms(1),
        );
        assert_eq!(net.map(Pnl::atoms), Some(10));
        // A rebate (negative fee) and a funding payment (negative funding).
        let net = Pnl::net(
            Pnl::ZERO,
            Pnl::ZERO,
            Fee::from_atoms(-4),
            Funding::from_atoms(-1),
        );
        assert_eq!(net.map(Pnl::atoms), Some(3));
        assert_eq!(
            Pnl::net(
                Pnl::from_atoms(i128::MAX),
                Pnl::from_atoms(1),
                Fee::ZERO,
                Funding::ZERO
            ),
            None
        );
        // Lot 04-R1: an intermediate overflow no longer refuses a
        // representable total (Lot 04 asserted the opposite, which was the
        // defect).
        assert_eq!(
            Pnl::net(
                Pnl::from_atoms(i128::MAX),
                Pnl::from_atoms(1),
                Fee::from_atoms(1),
                Funding::ZERO
            ),
            Some(Pnl::from_atoms(i128::MAX))
        );
        // A fee of i128::MIN (a rebate of 2^127) is negated exactly.
        assert_eq!(
            Pnl::net(
                Pnl::from_atoms(-1),
                Pnl::ZERO,
                Fee::from_atoms(i128::MIN),
                Funding::ZERO
            ),
            Some(Pnl::from_atoms(i128::MAX))
        );
        assert_eq!(
            Pnl::net(
                Pnl::ZERO,
                Pnl::ZERO,
                Fee::from_atoms(i128::MIN),
                Funding::ZERO
            ),
            None,
            "2^127 is genuinely unrepresentable"
        );
    }

    #[test]
    fn signed_quantity_follows_the_side() {
        let flat = SignedQuantity::ZERO;
        let long = flat
            .checked_add_fill(Side::Buy, Quantity::from_atoms(3))
            .expect("fits");
        assert_eq!(long.atoms(), 3);
        let short = long
            .checked_add_fill(Side::Sell, Quantity::from_atoms(5))
            .expect("fits");
        assert_eq!(short.atoms(), -2);
        assert_eq!(SignedQuantity::from_atoms(i128::MIN).magnitude(), 1 << 127);
        assert_eq!(
            SignedQuantity::from_atoms(i128::MIN)
                .checked_add_fill(Side::Sell, Quantity::from_atoms(1)),
            None
        );
    }

    #[test]
    fn amounts_display_exact_decimals() {
        assert_eq!(SignedQuantity::from_atoms(-1_500_000).to_string(), "-1.5");
        assert_eq!(Pnl::from_atoms(1).to_string(), "0.000000000001");
        assert_eq!(Fee::from_atoms(-2_500_000_000_000).to_string(), "-2.5");
        assert_eq!(
            Funding::from_atoms(i128::MIN).to_string(),
            "-170141183460469231731687303.715884105728"
        );
        assert_eq!(Notional::ZERO.to_string(), "0");
    }
}
