//! Exact fair value, relative rates and the best-level microprice.
//!
//! A [`FairValue`] is an exact rational number of price atoms
//! `whole + numerator / denominator`. It is never rounded until a quote price
//! is formed, and then always in the direction that widens the quote
//! (bids from [`FairValue::floor_atoms`], asks from [`FairValue::ceil_atoms`]).
//! Integer arithmetic only.

use crate::{BookLevel, MidPrice, Price, Quantity, Spread};
use std::fmt;
use std::num::NonZeroU32;

/// A nonnegative relative rate in parts per million (10⁻⁶): 1 basis point is
/// 100 ppm, 1 % is 10,000 ppm.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct PartsPerMillion(u32);

impl PartsPerMillion {
    pub const ZERO: Self = Self(0);
    /// 100 %.
    pub const ONE: Self = Self(1_000_000);
    pub const SCALE: u32 = 1_000_000;

    pub const fn new(ppm: u32) -> Self {
        Self(ppm)
    }

    /// `bps` basis points; `None` beyond `u32` parts per million.
    pub const fn from_bps(bps: u32) -> Option<Self> {
        match bps.checked_mul(100) {
            Some(ppm) => Some(Self(ppm)),
            None => None,
        }
    }

    pub const fn get(self) -> u32 {
        self.0
    }

    pub const fn is_zero(self) -> bool {
        self.0 == 0
    }
}

impl fmt::Display for PartsPerMillion {
    /// In basis points, exact: `12.34bp`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (whole, hundredths) = (self.0 / 100, self.0 % 100);
        if hundredths == 0 {
            write!(f, "{whole}bp")
        } else if hundredths % 10 == 0 {
            write!(f, "{whole}.{}bp", hundredths / 10)
        } else {
            write!(f, "{whole}.{hundredths:02}bp")
        }
    }
}

/// A signed fee rate in parts per million of notional: positive is a cost,
/// negative a rebate. A configuration input, never a venue schedule.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct FeeRate(i32);

impl FeeRate {
    pub const ZERO: Self = Self(0);

    pub const fn from_ppm(ppm: i32) -> Self {
        Self(ppm)
    }

    pub const fn ppm(self) -> i32 {
        self.0
    }

    /// The cost part only: a rebate counts as zero.
    pub const fn cost(self) -> PartsPerMillion {
        if self.0 > 0 {
            PartsPerMillion(self.0 as u32)
        } else {
            PartsPerMillion(0)
        }
    }
}

/// Largest denominator of a [`FairValue`]: the sum of two `u64` quantities is
/// below 2⁶⁵. The bound keeps every scaled product within `u128`.
pub const MAX_FAIR_VALUE_DENOMINATOR: u128 = 1 << 65;

/// An exact price `whole + numerator / denominator` in price atoms, with
/// `0 ≤ numerator < denominator ≤ 2⁶⁵` and `whole ≥ 1`. Never rounded on
/// construction.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FairValue {
    whole: u64,
    numerator: u128,
    denominator: u128,
}

impl FairValue {
    /// An executable price.
    pub const fn from_price(price: Price) -> Self {
        Self {
            whole: price.atoms(),
            numerator: 0,
            denominator: 1,
        }
    }

    /// The exact midpoint `(bid + ask) / 2`.
    pub const fn from_mid(mid: MidPrice) -> Self {
        // `twice / 2 ≤ u64::MAX` because both prices are `u64`.
        Self {
            whole: mid.integer_atoms() as u64,
            numerator: mid.twice_atoms() % 2,
            denominator: 2,
        }
    }

    /// The best-level microprice
    /// `(ask × bid_quantity + bid × ask_quantity) / (bid_quantity + ask_quantity)`,
    /// computed as `bid + spread × bid_quantity / (bid_quantity + ask_quantity)`
    /// (algebraically identical; every product fits `u128`). `None` unless
    /// `bid < ask` and both quantities are positive: a one-sided, locked,
    /// crossed or empty top has no microprice. The result lies strictly
    /// between the bid and the ask; equal quantities give the midpoint.
    pub const fn microprice(bid: BookLevel, ask: BookLevel) -> Option<Self> {
        let Some(spread) = Spread::between(bid.price, ask.price) else {
            return None;
        };
        if bid.quantity.is_zero() || ask.quantity.is_zero() {
            return None;
        }
        Some(Self::microprice_unchecked(
            bid.price,
            spread,
            bid.quantity,
            ask.quantity,
        ))
    }

    const fn microprice_unchecked(
        bid: Price,
        spread: Spread,
        bid_quantity: Quantity,
        ask_quantity: Quantity,
    ) -> Self {
        // (2^64 − 1)^2 < 2^128 and two u64 sum below 2^65: no overflow.
        let weighted = spread.atoms() as u128 * bid_quantity.atoms() as u128;
        let denominator = bid_quantity.atoms() as u128 + ask_quantity.atoms() as u128;
        // weighted / denominator < spread because bid_quantity < denominator,
        // so whole < ask ≤ u64::MAX.
        let offset = weighted / denominator;
        Self {
            whole: bid.atoms() + offset as u64,
            numerator: weighted % denominator,
            denominator,
        }
    }

    /// Whole atoms (the floor).
    pub const fn floor_atoms(self) -> u64 {
        self.whole
    }

    /// The ceiling in atoms; `None` only above `u64::MAX`.
    pub const fn ceil_atoms(self) -> Option<u64> {
        if self.numerator == 0 {
            Some(self.whole)
        } else {
            self.whole.checked_add(1)
        }
    }

    pub const fn numerator(self) -> u128 {
        self.numerator
    }

    pub const fn denominator(self) -> u128 {
        self.denominator
    }

    pub const fn is_integer(self) -> bool {
        self.numerator == 0
    }

    /// `⌊self × scale / divisor⌋` and the remainder flag, exact.
    ///
    /// With `self = W + n/d`: `self × s / q = ⌊W·s / q⌋ + (r₁·d + n·s) / (d·q)`
    /// where `r₁ = W·s mod q`. Bounds: `W < 2⁶⁴` and `s < 2³²` give
    /// `W·s < 2⁹⁶`; `r₁·d < 2³²·2⁶⁵`, `n·s < 2⁶⁵·2³²` and `d·q < 2⁹⁷`: every
    /// term fits `u128`.
    const fn scaled(self, scale: u32, divisor: NonZeroU32) -> (u128, bool) {
        let (s, q) = (scale as u128, divisor.get() as u128);
        let product = self.whole as u128 * s;
        let (q1, r1) = (product / q, product % q);
        let fraction_numerator = r1 * self.denominator + self.numerator * s;
        let fraction_denominator = self.denominator * q;
        (
            q1 + fraction_numerator / fraction_denominator,
            !fraction_numerator.is_multiple_of(fraction_denominator),
        )
    }

    /// `⌊self × scale / divisor⌋`, exact.
    pub const fn scaled_floor(self, scale: u32, divisor: NonZeroU32) -> u128 {
        self.scaled(scale, divisor).0
    }

    /// `⌈self × scale / divisor⌉`, exact.
    pub const fn scaled_ceil(self, scale: u32, divisor: NonZeroU32) -> u128 {
        let (floor, inexact) = self.scaled(scale, divisor);
        floor + inexact as u128
    }

    /// `⌈self × rate⌉` in price atoms, exact: a relative distance from this
    /// fair value, rounded away from it.
    pub const fn relative_ceil(self, rate: PartsPerMillion) -> u128 {
        const MILLION: NonZeroU32 = match NonZeroU32::new(PartsPerMillion::SCALE) {
            Some(value) => value,
            None => panic!("nonzero"),
        };
        self.scaled_ceil(rate.get(), MILLION)
    }

    /// Exact comparison of the values (not the representations: `1/2` and
    /// `2/4` are equal here), cross-multiplying the fractions in 256 bits.
    pub fn cmp_value(self, other: Self) -> std::cmp::Ordering {
        self.whole.cmp(&other.whole).then_with(|| {
            crate::wide::widening_mul(self.numerator, other.denominator).cmp(
                &crate::wide::widening_mul(other.numerator, self.denominator),
            )
        })
    }
}

impl fmt::Display for FairValue {
    /// Quote units with six exact decimals, then the remaining fraction of an
    /// atom as `+n/d` when nonzero.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (units, micros) = (self.whole / 1_000_000, self.whole % 1_000_000);
        write!(f, "{units}.{micros:06}")?;
        if self.numerator != 0 {
            write!(f, "+{}/{}atom", self.numerator, self.denominator)?;
        }
        Ok(())
    }
}

/// Relative spread `spread / mid`, exact: `2 × spread / (bid + ask)`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RelativeSpread {
    spread: Spread,
    mid: MidPrice,
}

impl RelativeSpread {
    pub const fn new(spread: Spread, mid: MidPrice) -> Self {
        Self { spread, mid }
    }

    /// `⌊2 × spread × 10⁶ / (bid + ask)⌋` parts per million (100 per basis
    /// point). Exact; the quotient is at most 2 × 10⁶.
    pub const fn ppm_floor(self) -> u64 {
        // 2 × spread × 10^6 < 2^86; twice_mid ≥ 2.
        ((2 * self.spread.atoms() as u128 * 1_000_000) / self.mid.twice_atoms()) as u64
    }

    /// The same, rounded up.
    pub const fn ppm_ceil(self) -> u64 {
        let numerator = 2 * self.spread.atoms() as u128 * 1_000_000;
        let twice = self.mid.twice_atoms();
        (numerator / twice + !numerator.is_multiple_of(twice) as u128) as u64
    }

    pub const fn spread(self) -> Spread {
        self.spread
    }
}

#[cfg(test)]
mod tests {
    use super::{FairValue, FeeRate, PartsPerMillion, RelativeSpread};
    use crate::{BookLevel, MidPrice, Price, Quantity, Spread};
    use std::num::NonZeroU32;

    fn price_of(atoms: u64) -> Price {
        Price::from_atoms(atoms).expect("positive")
    }

    fn level(price: u64, quantity: u64) -> BookLevel {
        BookLevel {
            price: Price::from_atoms(price).expect("positive"),
            quantity: Quantity::from_atoms(quantity),
            order_count: 1,
        }
    }

    /// Exact equality of two values whatever their representation: equal
    /// wholes and equal fractions, compared in 256 bits.
    fn same_value(a: FairValue, b: FairValue) -> bool {
        a.floor_atoms() == b.floor_atoms()
            && crate::wide::widening_mul(a.numerator(), b.denominator())
                == crate::wide::widening_mul(b.numerator(), a.denominator())
    }

    #[test]
    fn balanced_quantities_give_the_midpoint() {
        for (bid, ask, q) in [(10, 13, 5), (10, 11, 1), (1, u64::MAX, u64::MAX)] {
            let micro = FairValue::microprice(level(bid, q), level(ask, q)).expect("defined");
            let mid = FairValue::from_mid(MidPrice::between(
                Price::from_atoms(bid).expect("positive"),
                Price::from_atoms(ask).expect("positive"),
            ));
            assert!(same_value(micro, mid), "{micro:?} {mid:?}");
        }
    }

    #[test]
    fn quantities_move_the_microprice_toward_the_thinner_side() {
        let balanced = FairValue::microprice(level(100, 10), level(110, 10)).expect("defined");
        let heavy_bid = FairValue::microprice(level(100, 30), level(110, 10)).expect("defined");
        let heavy_ask = FairValue::microprice(level(100, 10), level(110, 30)).expect("defined");
        assert_eq!(heavy_bid.cmp_value(balanced), std::cmp::Ordering::Greater);
        assert_eq!(heavy_ask.cmp_value(balanced), std::cmp::Ordering::Less);
        let mid = FairValue::from_mid(MidPrice::between(price_of(100), price_of(110)));
        assert_eq!(balanced.cmp_value(mid), std::cmp::Ordering::Equal);
        assert_ne!(balanced, mid, "different representations of one value");
        // 100 + 10 × 30 / 40 = 107.5 and 100 + 10 × 10 / 40 = 102.5.
        assert_eq!((heavy_bid.floor_atoms(), heavy_bid.numerator()), (107, 20));
        assert_eq!(heavy_bid.denominator(), 40);
        assert_eq!((heavy_ask.floor_atoms(), heavy_ask.numerator()), (102, 20));
    }

    #[test]
    fn the_microprice_stays_strictly_inside_the_top_of_book() {
        let extremes = [1, 2, 1_000, u64::MAX / 2, u64::MAX - 1, u64::MAX];
        for bq in extremes {
            for aq in extremes {
                for (bid, ask) in [(1, 2), (1, u64::MAX), (u64::MAX - 1, u64::MAX)] {
                    let micro =
                        FairValue::microprice(level(bid, bq), level(ask, aq)).expect("defined");
                    // bid < micro < ask, exactly.
                    assert!(micro.floor_atoms() > bid || micro.numerator() > 0);
                    assert!(micro.floor_atoms() >= bid && micro.floor_atoms() < ask);
                    assert!(micro.ceil_atoms().expect("fits") <= ask);
                    assert!(micro.denominator() <= super::MAX_FAIR_VALUE_DENOMINATOR);
                }
            }
        }
    }

    #[test]
    fn invalid_tops_have_no_microprice() {
        assert_eq!(FairValue::microprice(level(10, 1), level(10, 1)), None);
        assert_eq!(FairValue::microprice(level(11, 1), level(10, 1)), None);
        assert_eq!(FairValue::microprice(level(10, 0), level(11, 1)), None);
        assert_eq!(FairValue::microprice(level(10, 1), level(11, 0)), None);
    }

    #[test]
    fn scaled_rounding_is_exact() {
        let million = NonZeroU32::new(1_000_000).expect("nonzero");
        // 102.5 × 30 / 10^6.
        let fair = FairValue::microprice(level(100, 10), level(110, 30)).expect("defined");
        assert_eq!(fair.scaled_floor(30, million), 0);
        assert_eq!(fair.scaled_ceil(30, million), 1);
        // 60,000.5 USD at 5 bp: 30.000025 USD → ceil 30,000,025 atoms.
        let mid = FairValue::from_mid(MidPrice::between(
            Price::from_atoms(60_000_000_000).expect("positive"),
            Price::from_atoms(60_001_000_000).expect("positive"),
        ));
        assert_eq!(
            mid.relative_ceil(PartsPerMillion::from_bps(5).expect("fits")),
            30_000_250
        );
        // Exact multiple: no rounding.
        let integer = FairValue::from_price(Price::from_atoms(2_000_000).expect("positive"));
        assert_eq!(
            integer.relative_ceil(PartsPerMillion::new(500_000)),
            1_000_000
        );
        // Extremes stay in range.
        let top = FairValue::microprice(level(u64::MAX - 1, u64::MAX), level(u64::MAX, 1))
            .expect("defined");
        assert_eq!(
            top.scaled_ceil(u32::MAX, NonZeroU32::new(1).expect("nonzero")),
            (u64::MAX as u128) * (u32::MAX as u128)
        );
    }

    #[test]
    fn rates_and_relative_spread_are_exact() {
        assert_eq!(
            PartsPerMillion::from_bps(5),
            Some(PartsPerMillion::new(500))
        );
        assert_eq!(PartsPerMillion::from_bps(u32::MAX), None);
        assert_eq!(PartsPerMillion::new(1_234).to_string(), "12.34bp");
        assert_eq!(PartsPerMillion::new(1_230).to_string(), "12.3bp");
        assert_eq!(PartsPerMillion::new(500).to_string(), "5bp");
        assert_eq!(FeeRate::from_ppm(-20).cost(), PartsPerMillion::ZERO);
        assert_eq!(FeeRate::from_ppm(150).cost(), PartsPerMillion::new(150));
        let bid = Price::from_atoms(99_999_000_000).expect("positive");
        let ask = Price::from_atoms(100_001_000_000).expect("positive");
        let relative = RelativeSpread::new(
            Spread::between(bid, ask).expect("positive"),
            MidPrice::between(bid, ask),
        );
        // 2 / 100,000 = 0.2 bp = 20 ppm.
        assert_eq!((relative.ppm_floor(), relative.ppm_ceil()), (20, 20));
    }
}
