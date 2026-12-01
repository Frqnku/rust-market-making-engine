//! Exact 128 × 128 → 256-bit multiplication and a floor multiply-divide.
//!
//! Accounting needs `a × b / d` where the product can exceed `u128` while the
//! quotient is representable (for example a proportional entry-cost
//! allocation `cost × closed / position`, whose result is at most `cost`).
//! Computing the product in 256 bits removes every intermediate overflow; only
//! a quotient that does not fit `u128` is refused.
//!
//! Algorithm:
//!
//! - [`widening_mul`]: schoolbook multiplication on 64-bit halves. With
//!   `a = a1·2⁶⁴ + a0` and `b = b1·2⁶⁴ + b0`, the four partial products each
//!   fit `u128`; the middle column `(a0·b0 >> 64) + lo(a0·b1) + lo(a1·b0)` is
//!   below 3·2⁶⁴, so no step overflows. Constant time.
//! - [`mul_div`]: if the product fits `u128`, one native division. Otherwise
//!   restoring binary long division of the 256-bit product by `d`: the high
//!   half must be below `d` (else the quotient needs more than 128 bits), and
//!   128 shift-and-subtract steps produce the quotient bits of the low half.
//!   At most 128 iterations: O(1) with a bound of 128 steps.
//!
//! The results are checked in the tests against an oracle that uses only
//! multiplication and comparison: `q·d + r = a·b` with `r < d`.

/// An unsigned 256-bit value as two 128-bit halves.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct U256 {
    /// Bits 128 to 255. Declared first so the derived ordering is numeric.
    pub high: u128,
    /// Bits 0 to 127.
    pub low: u128,
}

impl U256 {
    pub const ZERO: Self = Self::from_u128(0);

    pub const fn from_u128(low: u128) -> Self {
        Self { high: 0, low }
    }

    pub fn checked_add(self, other: Self) -> Option<Self> {
        let (low, carry) = self.low.overflowing_add(other.low);
        let high = self
            .high
            .checked_add(other.high)?
            .checked_add(u128::from(carry))?;
        Some(Self { high, low })
    }

    pub fn checked_sub_u128(self, value: u128) -> Option<Self> {
        let (low, borrow) = self.low.overflowing_sub(value);
        let high = self.high.checked_sub(u128::from(borrow))?;
        Some(Self { high, low })
    }
}

const LOW_64: u128 = u64::MAX as u128;

/// The exact product `a × b`. Cannot overflow: `(2¹²⁸ − 1)² < 2²⁵⁶`.
pub const fn widening_mul(a: u128, b: u128) -> U256 {
    let (a1, a0) = (a >> 64, a & LOW_64);
    let (b1, b0) = (b >> 64, b & LOW_64);
    let p00 = a0 * b0;
    let p01 = a0 * b1;
    let p10 = a1 * b0;
    let p11 = a1 * b1;
    // Each term is below 2^64, so the sum is below 3 × 2^64.
    let middle = (p00 >> 64) + (p01 & LOW_64) + (p10 & LOW_64);
    U256 {
        // The full product is below 2^256, so the high half cannot overflow.
        high: p11 + (p01 >> 64) + (p10 >> 64) + (middle >> 64),
        low: (p00 & LOW_64) | ((middle & LOW_64) << 64),
    }
}

/// Quotient and remainder of `a × b / divisor`, exact. `None` when `divisor`
/// is zero or the quotient does not fit `u128`. The remainder is below
/// `divisor`, so `quotient` is the floor and `quotient + (remainder > 0)` the
/// ceiling.
pub const fn mul_div(a: u128, b: u128, divisor: u128) -> Option<(u128, u128)> {
    if divisor == 0 {
        return None;
    }
    if let Some(product) = a.checked_mul(b) {
        return Some((product / divisor, product % divisor));
    }
    let product = widening_mul(a, b);
    if product.high >= divisor {
        return None;
    }
    // Invariant: remainder < divisor.
    let mut remainder = product.high;
    let mut quotient: u128 = 0;
    let mut bit = 128;
    while bit > 0 {
        bit -= 1;
        // The next dividend is 2 × remainder + b, below 2 × divisor. When the
        // top bit of `remainder` is set it is at least 2^128 and the shifted
        // value loses that bit; it is then certainly at least `divisor`.
        let carry = remainder >> 127 == 1;
        let shifted = (remainder << 1) | ((product.low >> bit) & 1);
        quotient <<= 1;
        if carry {
            // True value 2^128 + shifted, with shifted < divisor (because the
            // true value is below 2 × divisor ≤ 2^129). The difference
            // 2^128 + shifted − divisor is below divisor and is computed
            // without leaving the u128 range.
            remainder = shifted + (u128::MAX - divisor) + 1;
            quotient |= 1;
        } else if shifted >= divisor {
            remainder = shifted - divisor;
            quotient |= 1;
        } else {
            remainder = shifted;
        }
    }
    Some((quotient, remainder))
}

/// `⌊a × b / divisor⌋`, or `None` (zero divisor, quotient beyond `u128`).
pub const fn mul_div_floor(a: u128, b: u128, divisor: u128) -> Option<u128> {
    match mul_div(a, b, divisor) {
        Some((quotient, _)) => Some(quotient),
        None => None,
    }
}

/// `minuend − subtrahend` as an `i128`, exact. Both operands may exceed
/// `i128::MAX`; only a difference outside `[i128::MIN, i128::MAX]` is
/// refused. Used where a valuation or proceeds amount exceeds `i128` while
/// its difference with a cost is representable.
pub const fn signed_difference(minuend: u128, subtrahend: u128) -> Option<i128> {
    if minuend >= subtrahend {
        let difference = minuend - subtrahend;
        if difference <= i128::MAX as u128 {
            Some(difference as i128)
        } else {
            None
        }
    } else {
        let magnitude = subtrahend - minuend;
        if magnitude <= i128::MAX as u128 {
            Some(-(magnitude as i128))
        } else if magnitude == i128::MIN.unsigned_abs() {
            Some(i128::MIN)
        } else {
            None
        }
    }
}

/// A signed 256-bit accumulator (two's complement over two 128-bit limbs)
/// for exact sums of a few `i128` terms: intermediate sums never overflow, and
/// only the final value is checked against the `i128` range.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WideSum {
    high: i128,
    low: u128,
}

impl WideSum {
    pub const ZERO: Self = Self { high: 0, low: 0 };

    /// Sign-extends `value`.
    pub const fn of(value: i128) -> Self {
        Self {
            high: if value < 0 { -1 } else { 0 },
            low: value.cast_unsigned(),
        }
    }

    /// Multi-limb addition with an explicit carry. `None` only beyond ±2²⁵⁵,
    /// which sums of fewer than 2¹²⁷ terms of `i128` never reach.
    pub const fn checked_add(self, other: Self) -> Option<Self> {
        let (low, carry) = self.low.overflowing_add(other.low);
        let Some(high) = self.high.checked_add(other.high) else {
            return None;
        };
        match high.checked_add(carry as i128) {
            Some(high) => Some(Self { high, low }),
            None => None,
        }
    }

    /// Two's complement negation: invert both limbs and add one.
    pub const fn checked_neg(self) -> Option<Self> {
        let (low, carry) = (!self.low).overflowing_add(1);
        match (!self.high).checked_add(carry as i128) {
            Some(high) => Some(Self { high, low }),
            None => None,
        }
    }

    /// The value if it lies in the `i128` range.
    pub const fn to_i128(self) -> Option<i128> {
        let fits = (self.high == 0 && self.low <= i128::MAX as u128)
            || (self.high == -1 && self.low >= i128::MIN.unsigned_abs());
        if fits {
            Some(self.low.cast_signed())
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{U256, WideSum, mul_div, mul_div_floor, signed_difference, widening_mul};

    /// Independent check: adds two 256-bit values with explicit carry.
    fn add(x: U256, y: U256) -> Option<U256> {
        let (low, carry) = x.low.overflowing_add(y.low);
        let high = x.high.checked_add(y.high)?.checked_add(u128::from(carry))?;
        Some(U256 { high, low })
    }

    /// Verifies `q × d + r = a × b` and `r < d` using multiplication only.
    fn verify(a: u128, b: u128, d: u128) {
        match mul_div(a, b, d) {
            Some((q, r)) => {
                assert!(r < d, "remainder {r} not below {d}");
                let rebuilt = add(widening_mul(q, d), U256 { high: 0, low: r }).expect("fits");
                assert_eq!(rebuilt, widening_mul(a, b), "a={a} b={b} d={d}");
            }
            None => {
                // Refused only for a zero divisor or a quotient of 129+ bits:
                // a × b ≥ 2^128 × d.
                assert!(d == 0 || widening_mul(a, b).high >= d, "a={a} b={b} d={d}");
            }
        }
    }

    #[test]
    fn widening_product_matches_known_values() {
        assert_eq!(widening_mul(0, u128::MAX), U256 { high: 0, low: 0 });
        assert_eq!(widening_mul(1 << 64, 1 << 64), U256 { high: 1, low: 0 });
        // (2^128 − 1)^2 = 2^256 − 2^129 + 1.
        assert_eq!(
            widening_mul(u128::MAX, u128::MAX),
            U256 {
                high: u128::MAX - 1,
                low: 1
            }
        );
        assert_eq!(
            widening_mul(u128::MAX, 2),
            U256 {
                high: 1,
                low: u128::MAX - 1
            }
        );
        // Small products agree with native multiplication.
        for (a, b) in [
            (3, 7),
            (u64::MAX as u128, u64::MAX as u128),
            (1 << 100, 1 << 27),
        ] {
            assert_eq!(
                widening_mul(a, b),
                U256 {
                    high: 0,
                    low: a * b
                }
            );
        }
    }

    #[test]
    fn quotient_is_exact_where_the_product_overflows() {
        // cost × closed / position with a cost near i128::MAX.
        let cost = i128::MAX as u128;
        assert_eq!(
            mul_div_floor(cost, 3, 4),
            Some(cost / 4 * 3 + (cost % 4) * 3 / 4)
        );
        assert_eq!(
            mul_div_floor(u128::MAX, u128::MAX, u128::MAX),
            Some(u128::MAX)
        );
        assert_eq!(mul_div(u128::MAX, 2, 2), Some((u128::MAX, 0)));
        assert_eq!(mul_div(u128::MAX, 3, 2), None);
        assert_eq!(mul_div(5, 5, 0), None);
        // A divisor above 2^127 exercises the carry branch.
        let divisor = (1 << 127) + 12_345;
        verify(u128::MAX, u128::MAX - 3, divisor);
        verify(u128::MAX, divisor - 1, divisor);
        assert_eq!(
            mul_div(u128::MAX, divisor - 1, divisor).map(|r| r.0 < u128::MAX),
            Some(true)
        );
    }

    #[test]
    fn generated_cases_satisfy_the_division_identity() {
        let mut state: u64 = 0x5eed;
        let mut next = || {
            state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = state;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        };
        for _ in 0..20_000 {
            let mut wide = || {
                let value = (u128::from(next()) << 64) | u128::from(next());
                // Vary magnitudes so every branch is exercised.
                value >> (next() % 128)
            };
            let (a, b, d) = (wide(), wide(), wide());
            verify(a, b, d);
            verify(a, b, d.max(1));
        }
    }

    #[test]
    fn signed_difference_is_exact_at_the_i128_boundaries() {
        let max = i128::MAX as u128;
        assert_eq!(signed_difference(u128::MAX, u128::MAX - 5), Some(5));
        assert_eq!(signed_difference(max + 10, 10), Some(i128::MAX));
        assert_eq!(signed_difference(max + 11, 10), None);
        assert_eq!(signed_difference(10, max + 10), Some(-i128::MAX));
        assert_eq!(signed_difference(10, max + 11), Some(i128::MIN));
        assert_eq!(signed_difference(10, max + 12), None);
        assert_eq!(signed_difference(0, 0), Some(0));
    }

    #[test]
    fn wide_sums_only_check_the_final_value() {
        let sum = |terms: &[i128]| {
            terms
                .iter()
                .try_fold(WideSum::ZERO, |acc, &t| acc.checked_add(WideSum::of(t)))
                .and_then(WideSum::to_i128)
        };
        assert_eq!(sum(&[i128::MAX, 1, -1]), Some(i128::MAX));
        assert_eq!(sum(&[i128::MIN, -1, 1]), Some(i128::MIN));
        assert_eq!(sum(&[i128::MAX, i128::MAX, i128::MIN, i128::MIN]), Some(-2));
        assert_eq!(sum(&[i128::MAX, 1]), None);
        assert_eq!(sum(&[i128::MIN, -1]), None);
        assert_eq!(
            WideSum::of(i128::MIN)
                .checked_neg()
                .and_then(WideSum::to_i128),
            None,
            "2^127 is not an i128"
        );
        assert_eq!(
            WideSum::of(i128::MIN)
                .checked_neg()
                .and_then(|v| v.checked_add(WideSum::of(-1)))
                .and_then(WideSum::to_i128),
            Some(i128::MAX)
        );
        assert_eq!(
            WideSum::of(-7).checked_neg().and_then(WideSum::to_i128),
            Some(7)
        );
    }
}
