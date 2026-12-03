//! Quote intentions: typed, bounded, `Copy` descriptions of desired passive
//! quotes. A quote intention is **not** an order, a request, a risk permit or
//! an exchange identifier: nothing in this module (or in pricing) can
//! register, sign or send anything. The Lot 07 risk engine decides whether
//! an intention becomes an order and must recheck its provenance.
//!
//! Construction, per side: raw strategic price → checked conversion to `u64`
//! atoms → directional venue normalization (bid down, ask up) → passive
//! check against the observed opposite best price → quantity and minimum
//! notional. Then the two sides are checked against each other (never
//! crossed or locked).

use super::features::MarketFeatures;
use super::strategy::{StrategyError, StrategyKind};
use crate::MonotonicNanos;
use mm_domain::{
    InstrumentConstraints, InstrumentId, Price, PriceNormalizationError, Quantity, Rounding, Side,
};
use std::num::NonZeroU64;
use std::time::Duration;

/// What to do with a quote that would reach or cross the observed opposite
/// best price after normalization.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CrossingPolicy {
    /// Default: no quote on that side. A strategic price beyond the touch
    /// means the model is outside the regime where passive quoting is
    /// meaningful (or its inputs are wrong); joining the touch would act on
    /// that result at the most aggressive passive price.
    Suppress,
    /// Reprice to the most aggressive valid passive price (one valid price
    /// step inside the opposite best), never through it.
    RepriceToPassive,
    /// Reject the whole strategy result (both sides) if either side would
    /// cross.
    RejectResult,
}

impl CrossingPolicy {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Suppress => "suppress",
            Self::RepriceToPassive => "reprice_to_passive",
            Self::RejectResult => "reject_result",
        }
    }
}

/// Configured quote sizes, before normalization.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct QuoteQuantityConfig {
    pub bid: Quantity,
    pub ask: Quantity,
}

/// Why a side has no quote intention.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SuppressionReason {
    /// No quotable book (stale, revoked, faulted, empty, one-sided, none):
    /// the Lot 03 reason, if a book is retained.
    BookNotQuotable(Option<crate::NonQuotableReason>),
    /// Older than the quoting freshness limit.
    BookTooOld,
    /// `now` precedes the book receipt time.
    ClockFault,
    /// The top of book has no microprice or imbalance.
    InvalidFeatures,
    /// The book, the trading state and the configuration name different
    /// instruments (a composition fault).
    InstrumentMismatch,
    /// Required volatility unavailable (warming, stale, reset) without
    /// fallback.
    VolatilityUnavailable,
    /// The required half-spread exceeds the maximum.
    SpreadAboveMaximum,
    /// A model value was not finite or not convertible.
    NumericalFailure,
    /// Integer arithmetic beyond its range.
    ArithmeticOverflow,
    /// The strategic price is not a positive `u64` atom count.
    PriceOutOfRange,
    /// No valid venue price in the passive direction.
    PriceNotRepresentable,
    /// The normalized price reaches or crosses the opposite best price.
    WouldCross,
    /// The other side would cross: the whole result is rejected.
    ResultRejected,
    /// Bid at or above ask after normalization.
    InternallyCrossed,
    /// The normalized size is below the instrument minimum.
    QuantityBelowMinimum,
    /// Price × size below the minimum notional.
    BelowMinimumNotional,
    /// Inventory data or Lot 04 placement eligibility is unavailable.
    InventoryUnavailable,
    /// Policy requires cancellation or suppresses the side.
    InventoryReduction,
    /// Directional room or the adjusted quantity is below the minimum.
    InventoryQuantity,
}

impl SuppressionReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::BookNotQuotable(_) => "book_not_quotable",
            Self::BookTooOld => "book_too_old",
            Self::ClockFault => "clock_fault",
            Self::InvalidFeatures => "invalid_features",
            Self::InstrumentMismatch => "instrument_mismatch",
            Self::VolatilityUnavailable => "volatility_unavailable",
            Self::SpreadAboveMaximum => "spread_above_maximum",
            Self::NumericalFailure => "numerical_failure",
            Self::ArithmeticOverflow => "arithmetic_overflow",
            Self::PriceOutOfRange => "price_out_of_range",
            Self::PriceNotRepresentable => "price_not_representable",
            Self::WouldCross => "would_cross",
            Self::ResultRejected => "result_rejected",
            Self::InternallyCrossed => "internally_crossed",
            Self::QuantityBelowMinimum => "quantity_below_minimum",
            Self::BelowMinimumNotional => "below_minimum_notional",
            Self::InventoryUnavailable => "inventory_unavailable",
            Self::InventoryReduction => "inventory_reduction",
            Self::InventoryQuantity => "inventory_quantity",
        }
    }
}

impl From<StrategyError> for SuppressionReason {
    fn from(error: StrategyError) -> Self {
        match error {
            StrategyError::VolatilityUnavailable => Self::VolatilityUnavailable,
            StrategyError::SpreadAboveMaximum => Self::SpreadAboveMaximum,
            StrategyError::NumericalFailure => Self::NumericalFailure,
            StrategyError::ArithmeticOverflow => Self::ArithmeticOverflow,
        }
    }
}

/// Where an intention comes from: enough for the risk engine and the
/// execution adapter to recheck it (current generation, freshness, expiry,
/// configuration).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct QuoteProvenance {
    pub instrument: InstrumentId,
    /// Market data generation and sequence of the book priced.
    pub generation: NonZeroU64,
    pub sequence: NonZeroU64,
    /// Monotonic receipt time of that book.
    pub book_received_at: MonotonicNanos,
    /// Decision time (monotonic).
    pub created_at: MonotonicNanos,
    /// Not valid at or after this time: the earlier of book freshness expiry
    /// and `created_at + quote_validity`.
    pub valid_until: MonotonicNanos,
    pub strategy: StrategyKind,
    /// Digest of the pricing configuration snapshot.
    pub config_digest: u64,
}

impl QuoteProvenance {
    /// Whether the intention may still be considered at `now` (time only;
    /// the generation must be rechecked against the gate).
    pub fn is_valid_at(&self, now: MonotonicNanos) -> bool {
        now >= self.created_at && now < self.valid_until
    }
}

/// One desired passive quote. Never an order.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct QuoteIntent {
    pub side: Side,
    /// Venue-valid limit price, passive against the observed book.
    pub price: Price,
    /// Venue-valid size, at most the configured size.
    pub quantity: Quantity,
    pub provenance: QuoteProvenance,
}

/// One side's result.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SideQuote {
    Quote(QuoteIntent),
    Suppressed(SuppressionReason),
}

impl SideQuote {
    pub const fn intent(&self) -> Option<&QuoteIntent> {
        match self {
            Self::Quote(intent) => Some(intent),
            Self::Suppressed(_) => None,
        }
    }

    pub const fn suppression(&self) -> Option<SuppressionReason> {
        match self {
            Self::Quote(_) => None,
            Self::Suppressed(reason) => Some(*reason),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum QuoteShape {
    TwoSided,
    BidOnly,
    AskOnly,
    None,
}

impl QuoteShape {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::TwoSided => "two_sided",
            Self::BidOnly => "bid_only",
            Self::AskOnly => "ask_only",
            Self::None => "none",
        }
    }
}

/// Both sides of one decision.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct QuoteSet {
    pub bid: SideQuote,
    pub ask: SideQuote,
}

impl QuoteSet {
    /// Both sides suppressed for the same reason.
    pub const fn none(reason: SuppressionReason) -> Self {
        Self {
            bid: SideQuote::Suppressed(reason),
            ask: SideQuote::Suppressed(reason),
        }
    }

    pub const fn shape(&self) -> QuoteShape {
        match (self.bid, self.ask) {
            (SideQuote::Quote(_), SideQuote::Quote(_)) => QuoteShape::TwoSided,
            (SideQuote::Quote(_), SideQuote::Suppressed(_)) => QuoteShape::BidOnly,
            (SideQuote::Suppressed(_), SideQuote::Quote(_)) => QuoteShape::AskOnly,
            (SideQuote::Suppressed(_), SideQuote::Suppressed(_)) => QuoteShape::None,
        }
    }

    pub const fn side(&self, side: Side) -> &SideQuote {
        match side {
            Side::Buy => &self.bid,
            Side::Sell => &self.ask,
        }
    }
}

/// Normalized price of one side, or why there is none (before sizing).
fn normalize_price(
    constraints: &InstrumentConstraints,
    side: Side,
    raw: i128,
    opposite: Price,
    policy: CrossingPolicy,
) -> Result<Price, SuppressionReason> {
    let rounding = Rounding::passive(side);
    let atoms = match u64::try_from(raw) {
        Ok(atoms) if atoms > 0 => atoms,
        // A bid at or below zero has no valid price below it; an ask beyond
        // u64 none above.
        _ => return Err(SuppressionReason::PriceOutOfRange),
    };
    let price = constraints
        .price
        .normalize(atoms, rounding)
        .map_err(|error| match error {
            PriceNormalizationError::NoValidPriceBelow | PriceNormalizationError::Overflow => {
                SuppressionReason::PriceNotRepresentable
            }
        })?;
    let crosses = match side {
        Side::Buy => price >= opposite,
        Side::Sell => price <= opposite,
    };
    if !crosses {
        return Ok(price);
    }
    match policy {
        CrossingPolicy::Suppress | CrossingPolicy::RejectResult => {
            Err(SuppressionReason::WouldCross)
        }
        CrossingPolicy::RepriceToPassive => {
            // One atom inside the opposite best, then normalized passively:
            // strictly inside by construction (rounding moves away from it).
            let inside = match side {
                Side::Buy => opposite.atoms().checked_sub(1),
                Side::Sell => opposite.atoms().checked_add(1),
            }
            .filter(|&atoms| atoms > 0)
            .ok_or(SuppressionReason::PriceNotRepresentable)?;
            constraints
                .price
                .normalize(inside, rounding)
                .map_err(|_| SuppressionReason::PriceNotRepresentable)
        }
    }
}

/// Builds both sides from raw strategic prices. Pure, O(1),
/// allocation-free. `sizes` are the normalized configured sizes.
pub fn build_quotes(
    constraints: &InstrumentConstraints,
    features: &MarketFeatures,
    raw: (i128, i128),
    sizes: (Option<Quantity>, Option<Quantity>),
    policy: CrossingPolicy,
    provenance: QuoteProvenance,
) -> QuoteSet {
    build(
        constraints,
        features,
        raw,
        sizes,
        policy,
        provenance,
        (None, None),
    )
}

pub(super) fn build_inventory_quotes(
    constraints: &InstrumentConstraints,
    features: &MarketFeatures,
    raw: (i128, i128),
    sizes: (
        Result<Quantity, SuppressionReason>,
        Result<Quantity, SuppressionReason>,
    ),
    policy: CrossingPolicy,
    provenance: QuoteProvenance,
) -> QuoteSet {
    let suppressed = (sizes.0.err(), sizes.1.err());
    build(
        constraints,
        features,
        raw,
        (sizes.0.ok(), sizes.1.ok()),
        policy,
        provenance,
        suppressed,
    )
}

fn build(
    constraints: &InstrumentConstraints,
    features: &MarketFeatures,
    raw: (i128, i128),
    sizes: (Option<Quantity>, Option<Quantity>),
    policy: CrossingPolicy,
    provenance: QuoteProvenance,
    suppressed: (Option<SuppressionReason>, Option<SuppressionReason>),
) -> QuoteSet {
    let (best_bid, best_ask) = (features.best_bid.price, features.best_ask.price);
    let bid = suppressed.0.map_or_else(
        || normalize_price(constraints, Side::Buy, raw.0, best_ask, policy),
        Err,
    );
    let ask = suppressed.1.map_or_else(
        || normalize_price(constraints, Side::Sell, raw.1, best_bid, policy),
        Err,
    );
    let (bid, ask) = if policy == CrossingPolicy::RejectResult
        && (bid == Err(SuppressionReason::WouldCross) || ask == Err(SuppressionReason::WouldCross))
    {
        let other = |side: Result<Price, SuppressionReason>| match side {
            Err(reason) => Err(reason),
            Ok(_) => Err(SuppressionReason::ResultRejected),
        };
        (other(bid), other(ask))
    } else {
        (bid, ask)
    };
    // Never crossed or locked against each other (unreachable with a
    // positive half-spread: rounding only widens; checked regardless).
    let (bid, ask) = match (bid, ask) {
        (Ok(b), Ok(a)) if b >= a => (
            Err(SuppressionReason::InternallyCrossed),
            Err(SuppressionReason::InternallyCrossed),
        ),
        pair => pair,
    };
    let side = |side: Side, price: Result<Price, SuppressionReason>, size: Option<Quantity>| {
        let price = match price {
            Ok(price) => price,
            Err(reason) => return SideQuote::Suppressed(reason),
        };
        let Some(quantity) = size else {
            return SideQuote::Suppressed(SuppressionReason::QuantityBelowMinimum);
        };
        if !constraints.meets_min_notional(price, quantity) {
            return SideQuote::Suppressed(SuppressionReason::BelowMinimumNotional);
        }
        debug_assert!(constraints.is_valid(price, quantity));
        SideQuote::Quote(QuoteIntent {
            side,
            price,
            quantity,
            provenance,
        })
    };
    QuoteSet {
        bid: side(Side::Buy, bid, sizes.0),
        ask: side(Side::Sell, ask, sizes.1),
    }
}

/// `valid_until` of a decision: the earlier of the book's quoting expiry and
/// the configured validity after `now`. `None` if either leaves the
/// timeline.
pub fn valid_until(
    book_received_at: MonotonicNanos,
    max_book_age: Duration,
    now: MonotonicNanos,
    validity: Duration,
) -> Option<MonotonicNanos> {
    let book = book_received_at.checked_add(max_book_age)?;
    let quote = now.checked_add(validity)?;
    Some(book.min(quote))
}
