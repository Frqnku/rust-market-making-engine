//! Venue-independent instrument constraints and directional normalization of
//! quote prices and quantities.
//!
//! A venue adapter maps its metadata to [`InstrumentConstraints`]; the domain
//! knows no venue. Every rule is explicit and checked:
//!
//! - **Decimals**: a price has at most `max_decimals` fractional digits of the
//!   quote unit (`max_decimals ≤ 6`, the atom scale), so it is a multiple of
//!   `10^(6 − max_decimals)` atoms.
//! - **Significant digits** (optional): at most `max_significant_digits`
//!   significant digits, so in the decimal band `[10^(L−1), 10^L)` atoms a
//!   price is a multiple of `10^(L − max_significant_digits)` atoms. The step
//!   therefore changes with magnitude: there is no single tick.
//! - **Integer exception** (optional): a whole quote-unit price is valid
//!   whatever its number of significant digits.
//! - **Quantity**: a multiple of `step`, at least `minimum`.
//! - **Minimum notional** (optional): `price × quantity ≥ min_notional`, only
//!   when configured or established from verified venue rules.
//!
//! The valid prices of one band are exactly the multiples of one step (the
//! larger of the decimal step and the significant-digit step, the latter
//! capped at one quote unit under the integer exception), so directional
//! rounding is one division. Normalization never increases a buy price,
//! never decreases a sell price, and never increases a quantity.

use crate::{InstrumentId, Notional, Price, Quantity, Side};
use std::fmt;
use std::num::{NonZeroU8, NonZeroU64};

/// Atom scale exponent: prices and quantities are in 10⁻⁶ units.
pub const ATOM_DECIMALS: u8 = 6;
const ONE_UNIT: u64 = 1_000_000;

/// Rounding direction of a normalization.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Rounding {
    /// Toward zero: bids and quantities.
    Down,
    /// Away from zero: asks.
    Up,
}

impl Rounding {
    /// The passive direction for a quote on `side`: a bid rounds down, an ask
    /// up, so rounding can only move a quote away from the opposite side.
    pub const fn passive(side: Side) -> Self {
        match side {
            Side::Buy => Self::Down,
            Side::Sell => Self::Up,
        }
    }
}

/// An invalid constraint definition, refused before activation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConstraintError {
    /// More fractional digits than the atom scale.
    Decimals(u8),
    /// More significant digits than a `u64` has.
    SignificantDigits(u8),
    /// The quantity step is not a power of ten of at most one base unit.
    QuantityStep(u64),
    /// The minimum quantity is zero or not a multiple of the step.
    QuantityMinimum(u64),
}

impl fmt::Display for ConstraintError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Decimals(value) => write!(f, "{value} price decimals exceed {ATOM_DECIMALS}"),
            Self::SignificantDigits(value) => write!(f, "{value} significant digits exceed 20"),
            Self::QuantityStep(value) => {
                write!(
                    f,
                    "quantity step {value} atoms is not a power of ten up to 10^6"
                )
            }
            Self::QuantityMinimum(value) => write!(
                f,
                "minimum quantity {value} atoms is zero or not a multiple of the step"
            ),
        }
    }
}

impl std::error::Error for ConstraintError {}

/// Why a price cannot be normalized.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PriceNormalizationError {
    /// Rounding down leaves no valid positive price.
    NoValidPriceBelow,
    /// Rounding up leaves the `u64` atom range.
    Overflow,
}

impl fmt::Display for PriceNormalizationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoValidPriceBelow => f.write_str("no valid positive price at or below"),
            Self::Overflow => f.write_str("no valid price at or above within range"),
        }
    }
}

impl std::error::Error for PriceNormalizationError {}

/// Price admissibility rules. See the module documentation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PriceRules {
    max_decimals: u8,
    max_significant_digits: Option<NonZeroU8>,
    integer_exempt: bool,
}

/// `10^exponent` for `exponent ≤ 19`.
const fn pow10(exponent: u32) -> u64 {
    10_u64.pow(exponent)
}

impl PriceRules {
    pub const fn new(
        max_decimals: u8,
        max_significant_digits: Option<NonZeroU8>,
        integer_exempt: bool,
    ) -> Result<Self, ConstraintError> {
        if max_decimals > ATOM_DECIMALS {
            return Err(ConstraintError::Decimals(max_decimals));
        }
        if let Some(digits) = max_significant_digits
            && digits.get() > 20
        {
            return Err(ConstraintError::SignificantDigits(digits.get()));
        }
        Ok(Self {
            max_decimals,
            max_significant_digits,
            integer_exempt,
        })
    }

    pub const fn max_decimals(&self) -> u8 {
        self.max_decimals
    }

    pub const fn max_significant_digits(&self) -> Option<NonZeroU8> {
        self.max_significant_digits
    }

    pub const fn integer_exempt(&self) -> bool {
        self.integer_exempt
    }

    /// The step of the decimal restriction, in atoms.
    pub const fn decimal_step(&self) -> u64 {
        pow10((ATOM_DECIMALS - self.max_decimals) as u32)
    }

    /// The step of valid prices in the decimal band of `atoms` (positive).
    pub const fn step_at(&self, atoms: u64) -> u64 {
        let decimal = (ATOM_DECIMALS - self.max_decimals) as u32;
        let exponent = match self.max_significant_digits {
            Some(digits) => {
                // Digits of `atoms`: L = ⌊log10⌋ + 1 ≤ 20.
                let length = atoms.ilog10() + 1;
                let significant = length.saturating_sub(digits.get() as u32);
                let significant = if self.integer_exempt && significant > ATOM_DECIMALS as u32 {
                    ATOM_DECIMALS as u32
                } else {
                    significant
                };
                if significant > decimal {
                    significant
                } else {
                    decimal
                }
            }
            None => decimal,
        };
        pow10(exponent)
    }

    /// Whether `price` satisfies every rule (checked directly from the rules,
    /// independently of [`Self::step_at`]).
    pub const fn is_valid(&self, price: Price) -> bool {
        let atoms = price.atoms();
        if !atoms.is_multiple_of(self.decimal_step()) {
            return false;
        }
        let Some(digits) = self.max_significant_digits else {
            return true;
        };
        if self.integer_exempt && atoms.is_multiple_of(ONE_UNIT) {
            return true;
        }
        // Significant digits: total digits minus trailing zeros.
        let length = atoms.ilog10() + 1;
        let mut trailing = 0;
        let mut rest = atoms;
        while rest.is_multiple_of(10) {
            rest /= 10;
            trailing += 1;
        }
        length - trailing <= digits.get() as u32
    }

    /// The largest valid price at or below `atoms` ([`Rounding::Down`]) or
    /// the smallest at or above ([`Rounding::Up`]). The result is checked
    /// against [`Self::is_valid`].
    pub const fn normalize(
        &self,
        atoms: u64,
        rounding: Rounding,
    ) -> Result<Price, PriceNormalizationError> {
        if atoms == 0 {
            return match rounding {
                Rounding::Down => Err(PriceNormalizationError::NoValidPriceBelow),
                Rounding::Up => self.normalize(1, Rounding::Up),
            };
        }
        let step = self.step_at(atoms);
        let remainder = atoms % step;
        let candidate = match rounding {
            Rounding::Down => atoms - remainder,
            Rounding::Up if remainder == 0 => atoms,
            Rounding::Up => match atoms.checked_add(step - remainder) {
                Some(value) => value,
                None => return Err(PriceNormalizationError::Overflow),
            },
        };
        // Defensive: the band argument of the module documentation makes the
        // candidate valid (checked exhaustively and by the independent
        // oracle). Should a rule set ever contradict it, the search continues
        // strictly away from the input and terminates, or fails closed.
        match Price::from_atoms(candidate) {
            Some(price) if self.is_valid(price) => Ok(price),
            Some(_) => match rounding {
                Rounding::Down => self.normalize(candidate - 1, Rounding::Down),
                Rounding::Up => match candidate.checked_add(1) {
                    Some(next) => self.normalize(next, Rounding::Up),
                    None => Err(PriceNormalizationError::Overflow),
                },
            },
            None => Err(PriceNormalizationError::NoValidPriceBelow),
        }
    }
}

/// Quantity admissibility rules.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct QuantityRules {
    step: NonZeroU64,
    minimum: Quantity,
}

impl QuantityRules {
    /// `step` must be a power of ten up to one base unit; `minimum` a
    /// positive multiple of it.
    pub const fn new(step: u64, minimum: Quantity) -> Result<Self, ConstraintError> {
        let Some(nonzero) = NonZeroU64::new(step) else {
            return Err(ConstraintError::QuantityStep(step));
        };
        if step > ONE_UNIT || !ONE_UNIT.is_multiple_of(step) {
            return Err(ConstraintError::QuantityStep(step));
        }
        if minimum.is_zero() || !minimum.atoms().is_multiple_of(step) {
            return Err(ConstraintError::QuantityMinimum(minimum.atoms()));
        }
        Ok(Self {
            step: nonzero,
            minimum,
        })
    }

    /// `decimals` fractional digits of the base unit (Hyperliquid
    /// `szDecimals`), minimum one step.
    pub const fn from_decimals(decimals: u8) -> Result<Self, ConstraintError> {
        if decimals > ATOM_DECIMALS {
            return Err(ConstraintError::Decimals(decimals));
        }
        let step = pow10((ATOM_DECIMALS - decimals) as u32);
        Self::new(step, Quantity::from_atoms(step))
    }

    pub const fn step(&self) -> u64 {
        self.step.get()
    }

    pub const fn minimum(&self) -> Quantity {
        self.minimum
    }

    pub const fn is_valid(&self, quantity: Quantity) -> bool {
        quantity.atoms().is_multiple_of(self.step.get()) && quantity.atoms() >= self.minimum.atoms()
    }

    /// Rounds down to the step; `None` below the minimum. Never increases
    /// the quantity.
    pub const fn normalize_down(&self, quantity: Quantity) -> Option<Quantity> {
        let atoms = quantity.atoms() - quantity.atoms() % self.step.get();
        if atoms < self.minimum.atoms() {
            None
        } else {
            Some(Quantity::from_atoms(atoms))
        }
    }
}

/// Every admissibility rule of one instrument's quotes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InstrumentConstraints {
    pub instrument: InstrumentId,
    pub price: PriceRules,
    pub quantity: QuantityRules,
    /// Minimum `price × quantity`, in 10⁻¹² quote units, when configured or
    /// established from verified venue rules; `None` checks nothing.
    pub min_notional: Option<Notional>,
}

impl InstrumentConstraints {
    /// Whether the order value reaches the minimum notional (always true
    /// without one). Exact: `price × quantity` in `u128`.
    pub const fn meets_min_notional(&self, price: Price, quantity: Quantity) -> bool {
        match self.min_notional {
            None => true,
            Some(minimum) => {
                (price.atoms() as u128) * (quantity.atoms() as u128) >= minimum.atoms() as u128
            }
        }
    }

    /// Whether a quote satisfies every rule.
    pub const fn is_valid(&self, price: Price, quantity: Quantity) -> bool {
        self.price.is_valid(price)
            && self.quantity.is_valid(quantity)
            && self.meets_min_notional(price, quantity)
    }
}

#[cfg(test)]
mod tests {
    use super::{ConstraintError, PriceNormalizationError, PriceRules, QuantityRules, Rounding};
    use crate::{Price, Quantity, Side};
    use std::num::NonZeroU8;

    fn price(atoms: u64) -> Price {
        Price::from_atoms(atoms).expect("positive")
    }

    /// Hyperliquid perpetual rules for `size_decimals`.
    fn perp(size_decimals: u8) -> PriceRules {
        PriceRules::new(6 - size_decimals, NonZeroU8::new(5), true).expect("valid")
    }

    /// Reference: scans the multiples of the decimal step (every valid price
    /// is one, by the decimal rule) for the nearest price `is_valid` accepts.
    fn scan(rules: &PriceRules, atoms: u64, rounding: Rounding) -> Option<u64> {
        let unit = rules.decimal_step();
        match rounding {
            Rounding::Down => {
                let mut p = atoms - atoms % unit;
                while p > 0 {
                    if rules.is_valid(price(p)) {
                        return Some(p);
                    }
                    p -= unit;
                }
                None
            }
            Rounding::Up => {
                let mut p = atoms.max(1).div_ceil(unit) * unit;
                loop {
                    if rules.is_valid(price(p)) {
                        return Some(p);
                    }
                    p += unit;
                }
            }
        }
    }

    #[test]
    fn venue_examples_are_classified_correctly() {
        // "1234.5 is valid but 1234.56 is not" (perp, szDecimals ≤ 4).
        let rules = perp(0);
        assert!(rules.is_valid(price(1_234_500_000)));
        assert!(!rules.is_valid(price(1_234_560_000)));
        // "0.001234 is valid" (perp, szDecimals = 0); 0.0012345 is below the atom scale.
        assert!(rules.is_valid(price(1_234)));
        // "If szDecimals = 1, 0.01234 is valid but 0.012345 is not".
        let rules = perp(1);
        assert!(rules.is_valid(price(12_340)));
        assert!(!rules.is_valid(price(12_345)));
        // "123456 is a valid price even though 12345.6 is not".
        let rules = perp(5);
        assert!(rules.is_valid(price(123_456_000_000)));
        assert!(!rules.is_valid(price(12_345_600_000)));
    }

    #[test]
    fn the_step_changes_at_magnitude_boundaries() {
        // BTC: szDecimals 5, one fractional digit at most.
        let rules = perp(5);
        assert_eq!(rules.step_at(9_999_900_000), 100_000); // 9,999.9: 0.1
        assert_eq!(rules.step_at(10_000_000_000), 1_000_000); // 10,000: 1
        assert_eq!(rules.step_at(99_999_000_000), 1_000_000); // 99,999: 1
        assert_eq!(rules.step_at(100_000_000_000), 1_000_000); // integer exception
        assert_eq!(rules.step_at(999_999_000_000), 1_000_000);
        assert_eq!(rules.step_at(500_000), 100_000); // 0.5: decimal step
        // Without the integer exception the step keeps growing.
        let strict = PriceRules::new(1, NonZeroU8::new(5), false).expect("valid");
        assert_eq!(strict.step_at(123_456_000_000), 10_000_000);
        // No significant-digit rule: the decimal step only.
        let plain = PriceRules::new(2, None, false).expect("valid");
        assert_eq!(plain.step_at(u64::MAX), 10_000);
    }

    #[test]
    fn directional_rounding_matches_an_exhaustive_scan() {
        // Low magnitudes for every configuration; high magnitudes (one
        // quote-unit steps) where the decimal step keeps the scan short.
        for size_decimals in [0, 1, 3, 5, 6] {
            let rules = perp(size_decimals);
            let low = (1..2_000_u64).chain((0..4_000).map(|i| 9_990_000 + i * 5));
            let high = (0..2_000)
                .map(|i| 99_990_000_000 + i * 9_973)
                .chain((0..2_000).map(|i| 99_999_000_000 + i * 997))
                .chain((0..500).map(|i| 9_999_950_000 + i * 211))
                .chain((0..500).map(|i| 999_999_000_000 + i * 4_999))
                .filter(|_| size_decimals >= 3);
            for atoms in low.chain(high) {
                for rounding in [Rounding::Down, Rounding::Up] {
                    let expected = scan(&rules, atoms, rounding);
                    let found = rules.normalize(atoms, rounding).ok().map(Price::atoms);
                    assert_eq!(found, expected, "{atoms} {rounding:?} sz {size_decimals}");
                }
            }
        }
    }

    #[test]
    fn rounding_is_directional_and_idempotent() {
        let rules = perp(5);
        for atoms in [
            1_u64,
            99_999,
            100_000,
            9_999_950_001,
            99_999_500_000,
            99_999_999_999,
            100_000_000_001,
            123_456_789_012,
        ] {
            let down = rules.normalize(atoms, Rounding::Down);
            let up = rules.normalize(atoms, Rounding::Up).expect("in range");
            assert!(up.atoms() >= atoms && rules.is_valid(up));
            if let Ok(down) = down {
                assert!(down.atoms() <= atoms && rules.is_valid(down));
                assert_eq!(rules.normalize(down.atoms(), Rounding::Up), Ok(down));
            }
            assert_eq!(rules.normalize(up.atoms(), Rounding::Down), Ok(up));
        }
        // Transition: just below 10,000 rounds up to exactly 10,000.
        assert_eq!(
            rules.normalize(9_999_950_001, Rounding::Up),
            Ok(price(10_000_000_000))
        );
        assert_eq!(Rounding::passive(Side::Buy), Rounding::Down);
        assert_eq!(Rounding::passive(Side::Sell), Rounding::Up);
    }

    #[test]
    fn unrepresentable_prices_are_refused() {
        let rules = perp(5);
        // Below the decimal step (0.1): no positive valid price below.
        assert_eq!(
            rules.normalize(99_999, Rounding::Down),
            Err(PriceNormalizationError::NoValidPriceBelow)
        );
        assert_eq!(
            rules.normalize(0, Rounding::Down),
            Err(PriceNormalizationError::NoValidPriceBelow)
        );
        assert_eq!(rules.normalize(0, Rounding::Up), Ok(price(100_000)));
        assert_eq!(
            rules.normalize(u64::MAX, Rounding::Up),
            Err(PriceNormalizationError::Overflow)
        );
        assert!(rules.normalize(u64::MAX, Rounding::Down).is_ok());
        assert_eq!(
            PriceRules::new(7, None, false),
            Err(ConstraintError::Decimals(7))
        );
    }

    #[test]
    fn quantities_round_down_and_respect_the_minimum() {
        let rules = QuantityRules::from_decimals(5).expect("valid");
        assert_eq!(rules.step(), 10);
        assert_eq!(
            rules.normalize_down(Quantity::from_atoms(12_349)),
            Some(Quantity::from_atoms(12_340))
        );
        assert_eq!(rules.normalize_down(Quantity::from_atoms(9)), None);
        assert_eq!(
            rules.normalize_down(Quantity::from_atoms(10)),
            Some(Quantity::from_atoms(10))
        );
        for atoms in [0_u64, 1, 10, 11, 999_999, u64::MAX] {
            if let Some(q) = rules.normalize_down(Quantity::from_atoms(atoms)) {
                assert!(q.atoms() <= atoms && rules.is_valid(q));
            }
        }
        assert_eq!(
            QuantityRules::new(3, Quantity::from_atoms(3)),
            Err(ConstraintError::QuantityStep(3))
        );
        assert_eq!(
            QuantityRules::new(10, Quantity::from_atoms(15)),
            Err(ConstraintError::QuantityMinimum(15))
        );
        assert_eq!(
            QuantityRules::from_decimals(7),
            Err(ConstraintError::Decimals(7))
        );
    }
}
