//! Market feature extraction from a quotable book view. Exact, O(1),
//! allocation-free: every value comes from the Lot 03 indicators (best
//! levels, spread, midpoint, prefix sums, imbalance) or the exact
//! microprice. Nothing here is derived from order-level queue information:
//! an L2 snapshot has none.

use crate::{MonotonicNanos, QuotableView};
use mm_domain::{
    BookLevel, BookSide, CumulativeQuantity, FairValue, Imbalance, InstrumentId, MAX_BOOK_DEPTH,
    MidPrice, RelativeSpread, Spread, UnixMillis,
};
use std::num::{NonZeroU8, NonZeroU64};
use std::time::Duration;

/// Feature extraction configuration.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FeatureConfig {
    /// Levels per side of the depth quantities and depth imbalance
    /// (1 to 64).
    pub depth_levels: NonZeroU8,
    /// Quoting freshness: a book this old or older yields no features. At
    /// most the order book's own freshness limit, which the quotable view
    /// already enforces; a tighter limit applies here.
    pub max_book_age: Duration,
}

impl FeatureConfig {
    pub fn check(&self) -> Result<(), FeatureConfigError> {
        if usize::from(self.depth_levels.get()) > MAX_BOOK_DEPTH {
            return Err(FeatureConfigError::DepthLevels);
        }
        if self.max_book_age.is_zero() {
            return Err(FeatureConfigError::MaxBookAge);
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FeatureConfigError {
    DepthLevels,
    MaxBookAge,
}

/// Why no features exist for a quotable view.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FeatureError {
    /// `now` precedes the receipt time.
    ClockFault,
    /// Older than the quoting freshness limit.
    BookTooOld { age: Duration },
    /// The top of book has no microprice or imbalance (unreachable for a
    /// quotable view: kept as an explicit refusal, never a zero).
    InvalidTop,
}

/// Quantities of the first `levels` levels of a side.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DepthQuantity {
    pub quantity: CumulativeQuantity,
    /// Levels actually summed: fewer than configured when the side is
    /// shallower. Never padded with zeros.
    pub levels: u8,
}

/// Every feature of one quotable book at one time.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MarketFeatures {
    pub instrument: InstrumentId,
    pub generation: NonZeroU64,
    pub sequence: NonZeroU64,
    /// Local monotonic receipt time of the snapshot.
    pub received_at: MonotonicNanos,
    /// Venue time, metadata only.
    pub exchange_time: UnixMillis,
    /// `now − received_at`.
    pub age: Duration,
    pub best_bid: BookLevel,
    pub best_ask: BookLevel,
    pub mid: MidPrice,
    pub spread: Spread,
    pub relative_spread: RelativeSpread,
    /// Configured depth (levels per side).
    pub depth_levels: u8,
    pub bid_depth: DepthQuantity,
    pub ask_depth: DepthQuantity,
    /// Best-level imbalance `(bid − ask) / (bid + ask)`.
    pub top_imbalance: Imbalance,
    /// Imbalance over the configured depth.
    pub depth_imbalance: Imbalance,
    /// Best-level microprice.
    pub microprice: FairValue,
}

impl MarketFeatures {
    /// Extracts every feature. Requires a [`QuotableView`]: invalid, stale,
    /// revoked, empty and one-sided books never reach this function.
    pub fn extract(
        view: &QuotableView<'_>,
        config: &FeatureConfig,
        now: MonotonicNanos,
    ) -> Result<Self, FeatureError> {
        let book = view.book();
        let age = book.age(now).ok_or(FeatureError::ClockFault)?;
        if age >= config.max_book_age {
            return Err(FeatureError::BookTooOld { age });
        }
        let (best_bid, best_ask) = (view.best_bid(), view.best_ask());
        let levels = usize::from(config.depth_levels.get());
        let depth = |side: BookSide| DepthQuantity {
            quantity: view.quantity(side, levels),
            levels: book.levels(side).len().min(levels) as u8,
        };
        let top_imbalance = view.imbalance(1).map_err(|_| FeatureError::InvalidTop)?;
        let depth_imbalance = view
            .imbalance(levels)
            .map_err(|_| FeatureError::InvalidTop)?;
        let microprice =
            FairValue::microprice(best_bid, best_ask).ok_or(FeatureError::InvalidTop)?;
        let (mid, spread) = (view.mid(), view.spread());
        Ok(Self {
            instrument: book.instrument(),
            generation: book.generation(),
            sequence: book.sequence(),
            received_at: book.received_at(),
            exchange_time: book.exchange_time(),
            age,
            best_bid,
            best_ask,
            mid,
            spread,
            relative_spread: RelativeSpread::new(spread, mid),
            depth_levels: config.depth_levels.get(),
            bid_depth: depth(BookSide::Bids),
            ask_depth: depth(BookSide::Asks),
            top_imbalance,
            depth_imbalance,
            microprice,
        })
    }

    /// The fair value selected by `source`.
    pub const fn fair_value(&self, source: FairValueSource) -> FairValue {
        match source {
            FairValueSource::Midpoint => FairValue::from_mid(self.mid),
            FairValueSource::Microprice => self.microprice,
        }
    }
}

/// Which exact fair value the strategy prices around. Neither is claimed to
/// predict future prices; the microprice's value as a predictor needs
/// empirical qualification (Lot 09).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FairValueSource {
    Midpoint,
    Microprice,
}

impl FairValueSource {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Midpoint => "midpoint",
            Self::Microprice => "microprice",
        }
    }
}
