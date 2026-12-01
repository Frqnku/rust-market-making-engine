//! Exact conversion of venue decimal strings to millionths.

use std::fmt;

/// Fractional digits of the internal price and quantity scale.
pub const SCALE_DIGITS: u32 = 6;
const SCALE: u64 = 10u64.pow(SCALE_DIGITS);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DecimalError {
    /// Anything other than `digit+ ('.' digit+)?`.
    Syntax,
    /// A significant digit beyond the sixth fractional position.
    ExcessPrecision,
    Overflow,
}

impl fmt::Display for DecimalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Syntax => "not an unsigned plain decimal",
            Self::ExcessPrecision => "more than six significant fractional digits",
            Self::Overflow => "value exceeds the fixed-point range",
        })
    }
}

impl std::error::Error for DecimalError {}

/// Parses an unsigned plain decimal into millionths without allocation or
/// rounding. Trailing fractional zeroes are insignificant at any length.
pub fn parse_atoms(text: &str) -> Result<u64, DecimalError> {
    let bytes = text.as_bytes();
    let integer_len = bytes
        .iter()
        .take_while(|byte| byte.is_ascii_digit())
        .count();
    if integer_len == 0 {
        return Err(DecimalError::Syntax);
    }
    let (integer, rest) = bytes.split_at(integer_len);
    let fraction = match rest {
        [] => &[][..],
        [b'.', fraction @ ..]
            if !fraction.is_empty() && fraction.iter().all(u8::is_ascii_digit) =>
        {
            fraction
        }
        _ => return Err(DecimalError::Syntax),
    };

    // The syntax is validated before range, so a malformed string is never
    // reported as an overflow.
    let mut whole: u64 = 0;
    for &byte in integer {
        whole = whole
            .checked_mul(10)
            .and_then(|value| value.checked_add(u64::from(byte - b'0')))
            .ok_or(DecimalError::Overflow)?;
    }

    let mut atoms: u64 = 0;
    let mut place = SCALE;
    for &byte in fraction {
        let digit = u64::from(byte - b'0');
        if place > 1 {
            place /= 10;
            atoms += digit * place;
        } else if digit != 0 {
            return Err(DecimalError::ExcessPrecision);
        }
    }

    whole
        .checked_mul(SCALE)
        .and_then(|value| value.checked_add(atoms))
        .ok_or(DecimalError::Overflow)
}

#[cfg(test)]
mod tests {
    use super::{DecimalError, parse_atoms};

    #[test]
    fn converts_exactly() {
        for (text, atoms) in [
            ("0", 0),
            ("1", 1_000_000),
            ("60475.0", 60_475_000_000),
            ("0.00059", 590),
            ("0.000001", 1),
            ("123.456789", 123_456_789),
            ("007.5", 7_500_000),
            ("1.500000000000000000000000000000", 1_500_000),
            ("0.0000010000", 1),
            ("18446744073709.551615", u64::MAX),
        ] {
            assert_eq!(parse_atoms(text), Ok(atoms), "{text}");
        }
    }

    #[test]
    fn rejects_every_other_syntax() {
        for text in [
            "",
            ".",
            ".5",
            "5.",
            "-1",
            "+1",
            "1e5",
            "1E-5",
            " 1",
            "1 ",
            "1,5",
            "1.2.3",
            "0x1",
            "NaN",
            "inf",
            "1_000",
            "١",
            "1.-5",
            "99999999999999999999x",
        ] {
            assert_eq!(parse_atoms(text), Err(DecimalError::Syntax), "{text:?}");
        }
    }

    #[test]
    fn rejects_significant_digits_beyond_the_scale() {
        for text in ["0.0000001", "1.1234567", "1.00000000001"] {
            assert_eq!(
                parse_atoms(text),
                Err(DecimalError::ExcessPrecision),
                "{text}"
            );
        }
    }

    #[test]
    fn rejects_overflow_at_both_accumulation_stages() {
        for text in [
            "18446744073709.551616",
            "18446744073710",
            "18446744073709551616",
            "999999999999999999999999",
        ] {
            assert_eq!(parse_atoms(text), Err(DecimalError::Overflow), "{text}");
        }
    }
}
