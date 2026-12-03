//! Deterministic elementary functions for the quantitative boundary
//! ([ADR 0011](../../../../docs/adr/0011-pricing-numerical-policy.md)).
//!
//! The standard library documents `f64::exp`, `f64::ln_1p` and the other
//! transcendental functions as non-deterministic: their precision "varies by
//! platform, Rust version, and can even differ within the same execution"
//! (they call the platform math library, and the compiler may constant-fold
//! them with another implementation). Pricing decisions depend on two of
//! them (the volatility decay and the log return, the Avellaneda–Stoikov
//! spread term), so they are computed here from IEEE 754 basic operations
//! only (`+ − × ÷`, exact `round`, bit manipulation). Rust guarantees those
//! are correctly rounded and never contracted into fused operations, so the
//! results are bit-identical on every IEEE 754 platform and in every build.
//! `sqrt` is correctly rounded by IEEE 754 and is used from the standard
//! library.
//!
//! Accuracy (checked against a 50-digit decimal oracle in
//! `tools/pricing_oracle.py` and against the standard library in the tests):
//! a few units in the last place over the documented domains. The functions
//! are deterministic, not correctly rounded.

/// `ln 2` split for Cody–Waite reduction: `LN2_HI` has 32 trailing zero bits,
/// so `k × LN2_HI` is exact for `|k| < 2²⁰` (fdlibm constants).
const LN2_HI: f64 = f64::from_bits(0x3FE6_2E42_FEE0_0000);
const LN2_LO: f64 = f64::from_bits(0x3DEA_39EF_3579_3C76);
const INV_LN2: f64 = f64::from_bits(0x3FF7_1547_652B_82FE);

/// Below this argument `exp` underflows to zero (the smallest subnormal is
/// about `e^−744.4`).
const EXP_UNDERFLOW: f64 = -745.2;
/// Above this argument `exp` overflows.
const EXP_OVERFLOW: f64 = 709.78;

/// `2^k` for `−1022 ≤ k ≤ 1023`, exact.
fn pow2(k: i32) -> f64 {
    debug_assert!((-1022..=1023).contains(&k));
    f64::from_bits(((k + 1023) as u64) << 52)
}

/// `e^x`, deterministic. `x` must be finite; the result is `0` below about
/// −745 and `+∞` above about 709.78. Relative error a few ulp.
///
/// Reduction `x = k·ln 2 + r` with `|r| ≤ ln 2 / 2 ≈ 0.347`, then a degree-13
/// Taylor polynomial of `e^r` (truncation below `0.347¹⁴ / 14! ≈ 4·10⁻¹⁸`,
/// under 2⁻⁵⁶) in Horner form, then an exact scaling by `2^k`.
pub fn exp(x: f64) -> f64 {
    if x.is_nan() {
        return x;
    }
    if x < EXP_UNDERFLOW {
        return 0.0;
    }
    if x > EXP_OVERFLOW {
        return f64::INFINITY;
    }
    let k = (x * INV_LN2).round();
    // Exact: k·LN2_HI has at most 21 + 21 significant bits.
    let r = (x - k * LN2_HI) - k * LN2_LO;
    // Horner: 1 + r(1 + r/2(1 + r/3(…(1 + r/13)))).
    let mut p = 1.0;
    let mut n = 13.0;
    while n >= 1.0 {
        p = 1.0 + r * p / n;
        n -= 1.0;
    }
    let k = k as i32;
    if k < -1021 {
        // Subnormal result: scale in two exact steps, the last one rounds.
        p * pow2(k + 600) * pow2(-600)
    } else if k > 1023 {
        p * pow2(k - 1) * 2.0
    } else {
        p * pow2(k)
    }
}

/// `2·atanh(s) = 2(s + s³/3 + s⁵/5 + …)` to `terms` odd powers.
fn two_atanh(s: f64, terms: u32) -> f64 {
    let s2 = s * s;
    // Horner over the odd coefficients, highest first.
    let mut sum = 0.0;
    let mut n = terms;
    while n > 0 {
        n -= 1;
        sum = 1.0 / f64::from(2 * n + 1) + s2 * sum;
    }
    2.0 * s * sum
}

/// `ln(1 + x)`, deterministic, for finite `x > −1`; `NaN` otherwise
/// (`−∞` at `x = −1`). Accurate for tiny `x` (no cancellation).
///
/// - `|x| < 0.25`: `ln(1+x) = 2·atanh(s)`, `s = x / (2 + x)`, `|s| < 0.143`,
///   ten odd terms (truncation below `0.143²⁰ / 21 < 2⁻⁶²` relative).
/// - otherwise `u = 1 + x = m·2^k` with `m ∈ [√½, √2)`:
///   `ln u = k·ln 2 + 2·atanh((m − 1)/(m + 1))`, `|s| ≤ 0.1716`, twelve odd
///   terms, plus the rounding correction `(x − (u − 1)) / u` of `1 + x`.
pub fn ln_1p(x: f64) -> f64 {
    if x.is_nan() || x < -1.0 {
        return f64::NAN;
    }
    if x == -1.0 {
        return f64::NEG_INFINITY;
    }
    if x.is_infinite() {
        return x;
    }
    if x == 0.0 {
        return x;
    }
    if x.abs() < 0.25 {
        return two_atanh(x / (2.0 + x), 10);
    }
    let u = 1.0 + x;
    // Rounding error of 1 + x, divided by u: first-order correction.
    let correction = (x - (u - 1.0)) / u;
    let bits = u.to_bits();
    let mut k = ((bits >> 52) & 0x7FF) as i32 - 1023;
    // Mantissa in [1, 2).
    let mut m = f64::from_bits((bits & 0x000F_FFFF_FFFF_FFFF) | 0x3FF0_0000_0000_0000);
    if m > std::f64::consts::SQRT_2 {
        m *= 0.5;
        k += 1;
    }
    let s = (m - 1.0) / (m + 1.0);
    let k = f64::from(k);
    k * LN2_HI + (two_atanh(s, 12) + correction + k * LN2_LO)
}

/// `ln(1 + x) / x`, deterministic, continuous at 0 (value 1), for finite
/// `x > −1`. The Avellaneda–Stoikov spread term as risk aversion tends to
/// zero.
pub fn ln_1p_over_x(x: f64) -> f64 {
    if x == 0.0 { 1.0 } else { ln_1p(x) / x }
}

#[cfg(test)]
mod tests {
    use super::{exp, ln_1p, ln_1p_over_x};

    /// Distance in units in the last place.
    fn ulps(a: f64, b: f64) -> u64 {
        if a == b {
            return 0;
        }
        let key = |v: f64| {
            let bits = v.to_bits() as i64;
            if bits < 0 { i64::MIN - bits } else { bits }
        };
        key(a).abs_diff(key(b))
    }

    struct Rng(u64);
    impl Rng {
        fn unit(&mut self) -> f64 {
            self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            ((z ^ (z >> 31)) >> 11) as f64 / (1_u64 << 53) as f64
        }
    }

    #[test]
    fn exp_is_close_to_the_platform_function() {
        let mut rng = Rng(7);
        let mut worst = 0;
        for _ in 0..200_000 {
            let x = -740.0 * rng.unit() * rng.unit() + 0.5 * (rng.unit() - 0.5);
            let (ours, std) = (exp(x), x.exp());
            if std > f64::MIN_POSITIVE {
                worst = worst.max(ulps(ours, std));
            }
        }
        assert!(worst <= 4, "worst {worst} ulp");
        assert_eq!(exp(0.0), 1.0);
        assert_eq!(exp(-800.0), 0.0);
        assert_eq!(exp(800.0), f64::INFINITY);
        assert!(exp(f64::NAN).is_nan());
        assert!(exp(-744.0) > 0.0, "subnormal range");
    }

    #[test]
    fn ln_1p_is_close_to_the_platform_function() {
        let mut rng = Rng(11);
        let mut worst = 0;
        for _ in 0..200_000 {
            let scale = 10_f64.powi(-(rng.unit() * 18.0) as i32);
            let x = (rng.unit() - 0.4) * scale * 4.0;
            if x > -1.0 {
                worst = worst.max(ulps(ln_1p(x), x.ln_1p()));
            }
        }
        for x in [1e3, 1e9, 1e300, 0.3, -0.3, -0.999_999, 3.0] {
            worst = worst.max(ulps(ln_1p(x), x.ln_1p()));
        }
        assert!(worst <= 4, "worst {worst} ulp");
        assert_eq!(ln_1p(0.0), 0.0);
        assert_eq!(ln_1p(-1.0), f64::NEG_INFINITY);
        assert!(ln_1p(-2.0).is_nan());
        assert!(ln_1p(f64::NAN).is_nan());
        assert_eq!(ln_1p(f64::INFINITY), f64::INFINITY);
        // Tiny arguments keep full relative precision.
        assert_eq!(ln_1p(1e-300), 1e-300);
    }

    #[test]
    fn the_spread_term_is_continuous_at_zero() {
        assert_eq!(ln_1p_over_x(0.0), 1.0);
        let mut previous = ln_1p_over_x(1e-3);
        for exponent in 4..=20 {
            let x = 10_f64.powi(-exponent);
            let value = ln_1p_over_x(x);
            // ln(1+x)/x = 1 − x/2 + O(x²): increasing toward 1.
            assert!(value >= previous && value <= 1.0);
            // The f64 difference 1 − value carries an absolute error of 2⁻⁵³.
            assert!((1.0 - value - x / 2.0).abs() <= x * x + f64::EPSILON);
            previous = value;
        }
    }
}
