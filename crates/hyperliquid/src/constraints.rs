//! Hyperliquid perpetual quote constraints, mapped to the venue-independent
//! [`InstrumentConstraints`] of the domain.
//!
//! Source: Hyperliquid documentation, "Tick and lot size"
//! (<https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/tick-and-lot-size>,
//! read 2026-12-03): prices have up to 5 significant figures and at most
//! `MAX_DECIMALS − szDecimals` decimal places, with `MAX_DECIMALS = 6` for
//! perpetuals; integer prices are always allowed regardless of significant
//! figures; sizes use `szDecimals` decimal places (`szDecimals` from the
//! `meta` info response).
//!
//! The documentation pages read for this lot (tick and lot size, order types,
//! fees) state no general minimum order value, so none is assumed: the
//! minimum notional is an explicit configuration input (`None` checks
//! nothing). The documented rules can change; the capture header records the
//! metadata version a run used.

use crate::InstrumentMetadata;
use mm_domain::{
    ConstraintError, InstrumentConstraints, InstrumentId, Notional, PriceRules, QuantityRules,
};
use std::num::NonZeroU8;

/// `MAX_DECIMALS` for perpetuals.
pub const PERP_MAX_DECIMALS: u8 = 6;
/// Maximum significant figures of a non-integer price.
pub const MAX_SIGNIFICANT_FIGURES: NonZeroU8 = match NonZeroU8::new(5) {
    Some(value) => value,
    None => panic!("nonzero"),
};

/// The documented perpetual rules for an asset with `size_decimals`
/// (`szDecimals`, 0 to 6), with an optional configured minimum notional.
pub fn perpetual_constraints(
    instrument: InstrumentId,
    size_decimals: u8,
    min_notional: Option<Notional>,
) -> Result<InstrumentConstraints, ConstraintError> {
    let max_decimals = PERP_MAX_DECIMALS
        .checked_sub(size_decimals)
        .ok_or(ConstraintError::Decimals(size_decimals))?;
    Ok(InstrumentConstraints {
        instrument,
        price: PriceRules::new(max_decimals, Some(MAX_SIGNIFICANT_FIGURES), true)?,
        quantity: QuantityRules::from_decimals(size_decimals)?,
        min_notional,
    })
}

impl InstrumentMetadata {
    /// The quote constraints of this resolved instrument.
    pub fn perpetual_constraints(
        &self,
        instrument: InstrumentId,
        min_notional: Option<Notional>,
    ) -> Result<InstrumentConstraints, ConstraintError> {
        perpetual_constraints(instrument, self.size_decimals, min_notional)
    }
}

#[cfg(test)]
mod tests {
    use super::perpetual_constraints;
    use mm_domain::{ConstraintError, InstrumentId, Price, Quantity, Rounding};

    fn id() -> InstrumentId {
        InstrumentId::new(1).expect("nonzero")
    }

    fn price(atoms: u64) -> Price {
        Price::from_atoms(atoms).expect("positive")
    }

    #[test]
    fn documented_examples_hold() {
        // "1234.5 is valid but 1234.56 is not (too many significant figures)".
        let c = perpetual_constraints(id(), 0, None).expect("valid");
        assert!(c.price.is_valid(price(1_234_500_000)));
        assert!(!c.price.is_valid(price(1_234_560_000)));
        // "0.001234 is valid" (szDecimals 0).
        assert!(c.price.is_valid(price(1_234)));
        // "If szDecimals = 1, 0.01234 is valid but 0.012345 is not".
        let c = perpetual_constraints(id(), 1, None).expect("valid");
        assert!(c.price.is_valid(price(12_340)));
        assert!(!c.price.is_valid(price(12_345)));
        // "123456 is a valid price even though 12345.6 is not".
        let c = perpetual_constraints(id(), 5, None).expect("valid");
        assert!(c.price.is_valid(price(123_456_000_000)));
        assert!(!c.price.is_valid(price(12_345_600_000)));
        // "if szDecimals = 3 then 1.001 is a valid size but 1.0001 is not".
        let c = perpetual_constraints(id(), 3, None).expect("valid");
        assert!(c.quantity.is_valid(Quantity::from_atoms(1_001_000)));
        assert!(!c.quantity.is_valid(Quantity::from_atoms(1_000_100)));
    }

    #[test]
    fn btc_quotes_round_to_whole_dollars_above_ten_thousand() {
        // BTC has szDecimals 5 on Testnet (Lot 02 metadata).
        let c = perpetual_constraints(id(), 5, None).expect("valid");
        assert_eq!(
            c.price.normalize(97_123_456_789, Rounding::Down),
            Ok(price(97_123_000_000))
        );
        assert_eq!(
            c.price.normalize(97_123_456_789, Rounding::Up),
            Ok(price(97_124_000_000))
        );
        assert_eq!(
            c.price.normalize(9_876_543_210, Rounding::Down),
            Ok(price(9_876_500_000))
        );
        assert_eq!(c.quantity.step(), 10);
        assert_eq!(c.min_notional, None);
        assert_eq!(
            perpetual_constraints(id(), 7, None),
            Err(ConstraintError::Decimals(7))
        );
    }
}
