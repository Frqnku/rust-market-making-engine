//! Lot 05: market features, microprice and fair value from the Lot 03 book.

mod pricing_support;

use mm_domain::{FairValue, MidPrice};
use mm_engine::pricing::features::{FairValueSource, FeatureConfig, FeatureError, MarketFeatures};
use mm_engine::pricing::quote::SuppressionReason;
use mm_engine::{NonQuotableReason, TradingConfig, TradingState};
use pricing_support::*;
use std::num::NonZeroU8;
use std::time::Duration;

fn features_config(depth: u8) -> FeatureConfig {
    FeatureConfig {
        depth_levels: NonZeroU8::new(depth).expect("nonzero"),
        max_book_age: Duration::from_secs(10),
    }
}

fn extract(market: &Market, depth: u8, now: u64) -> Result<MarketFeatures, FeatureError> {
    let view = market
        .book
        .quotable_view(&market.gate, at(now))
        .expect("quotable");
    MarketFeatures::extract(&view, &features_config(depth), at(now))
}

fn trading() -> TradingState {
    TradingState::new(TradingConfig {
        mode: mm_engine::ExecutionMode::Simulation,
        ..TradingConfig::new(
            instrument(),
            mm_domain::SessionId::new(5).expect("nonzero"),
            mm_domain::CurrencyId::new(1).expect("nonzero"),
        )
    })
    .expect("valid")
}

#[test]
fn features_are_exact_and_reuse_the_book_indicators() {
    let mut market = Market::new();
    market.deep(97_000 * USD, 97_001 * USD, 20, at(1));
    let f = extract(&market, 5, 2).expect("features");
    assert_eq!((f.generation.get(), f.sequence.get()), (1, 1));
    assert_eq!(f.age, Duration::from_secs(1));
    assert_eq!(f.best_bid.price.atoms(), 97_000 * USD);
    assert_eq!(f.best_ask.price.atoms(), 97_001 * USD);
    assert_eq!(f.spread.atoms(), USD);
    assert_eq!(f.mid.twice_atoms(), u128::from(194_001 * USD));
    // 1 / 97,000.5 = 0.10309 bp = 10.309 ppm.
    assert_eq!(f.relative_spread.ppm_floor(), 10);
    assert_eq!(f.relative_spread.ppm_ceil(), 11);
    // Depth over five levels from the prefix sums: Σ 100,000 + 1,000·i.
    assert_eq!(f.bid_depth.quantity.atoms(), 510_000);
    assert_eq!(f.ask_depth.quantity.atoms(), 610_000);
    assert_eq!((f.bid_depth.levels, f.ask_depth.levels), (5, 5));
    assert_eq!(
        (
            f.depth_imbalance.numerator(),
            f.depth_imbalance.denominator()
        ),
        (-100_000, 1_120_000)
    );
    assert_eq!(
        (f.top_imbalance.numerator(), f.top_imbalance.denominator()),
        (-20_000, 220_000)
    );
    // Microprice: 97,000 + 1 × 100,000 / 220,000 USD.
    assert_eq!(f.microprice.floor_atoms(), 97_000 * USD + 454_545);
    assert_eq!(
        f.fair_value(FairValueSource::Midpoint),
        FairValue::from_mid(f.mid)
    );
    assert_eq!(f.fair_value(FairValueSource::Microprice), f.microprice);
}

#[test]
fn shallow_sides_report_the_levels_actually_summed() {
    let mut market = Market::new();
    market.push(
        &[level(97_000 * USD, 7)],
        &[level(97_001 * USD, 3), level(97_002 * USD, 4)],
        at(1),
    );
    let f = extract(&market, 20, 1).expect("features");
    assert_eq!((f.bid_depth.levels, f.ask_depth.levels), (1, 2));
    assert_eq!(f.bid_depth.quantity.atoms(), 7);
    assert_eq!(f.ask_depth.quantity.atoms(), 7);
    assert!(f.depth_imbalance.is_balanced());
}

#[test]
fn imbalance_and_microprice_are_symmetric() {
    let mut rng = Rng(5);
    for _ in 0..2_000 {
        let bid = 50_000 * USD + rng.below(100_000) * 1_000;
        let ask = bid + 1 + rng.below(10 * USD);
        let (bq, aq) = (1 + rng.below(1 << 40), 1 + rng.below(1 << 40));
        let mut a = Market::new();
        a.top(bid, bq, ask, aq, at(1));
        let mut b = Market::new();
        b.top(bid, aq, ask, bq, at(1));
        let (fa, fb) = (extract(&a, 1, 1).expect("a"), extract(&b, 1, 1).expect("b"));
        // Swapping the quantities negates the imbalance and mirrors the
        // microprice around the midpoint: micro_a + micro_b = bid + ask.
        assert_eq!(fa.top_imbalance.numerator(), -fb.top_imbalance.numerator());
        let (ma, mb) = (fa.microprice, fb.microprice);
        assert_eq!(ma.denominator(), mb.denominator());
        let carry = u64::from(ma.numerator() + mb.numerator() == ma.denominator());
        assert!(ma.numerator() + mb.numerator() == 0 || carry == 1);
        assert_eq!(ma.floor_atoms() + mb.floor_atoms() + carry, bid + ask);
        if bq > aq {
            assert_eq!(
                ma.cmp_value(FairValue::from_mid(fa.mid)),
                std::cmp::Ordering::Greater
            );
        }
    }
}

#[test]
fn extreme_quantities_remain_exact() {
    let mut market = Market::new();
    market.top(97_000 * USD, u64::MAX, 97_001 * USD, u64::MAX - 1, at(1));
    let f = extract(&market, 1, 1).expect("features");
    // weighted = 10^6 × (2^64 − 1), denominator 2^65 − 3: just above the mid.
    assert_eq!(f.microprice.denominator(), 2 * u128::from(u64::MAX) - 1);
    assert_eq!(f.microprice.floor_atoms(), 97_000 * USD + 500_000);
    assert!(f.microprice.numerator() > 0);
    let mid = FairValue::from_mid(MidPrice::between(price(97_000 * USD), price(97_001 * USD)));
    assert_eq!(f.microprice.cmp_value(mid), std::cmp::Ordering::Greater);
}

#[test]
fn freshness_is_enforced_with_the_pricing_limit() {
    let mut market = Market::new();
    market.top(97_000 * USD, 1, 97_001 * USD, 1, at(1));
    let view = market
        .book
        .quotable_view(&market.gate, at(4))
        .expect("quotable");
    let tight = FeatureConfig {
        max_book_age: Duration::from_secs(3),
        ..features_config(1)
    };
    assert_eq!(
        MarketFeatures::extract(&view, &tight, at(4)),
        Err(FeatureError::BookTooOld {
            age: Duration::from_secs(3)
        })
    );
    assert!(MarketFeatures::extract(&view, &tight, at(3)).is_ok());
    assert_eq!(
        MarketFeatures::extract(&view, &tight, at(0)),
        Err(FeatureError::ClockFault)
    );
}

#[test]
fn missing_and_invalid_books_never_produce_features_or_quotes() {
    let state = trading();
    let pricing = engine(fixed(
        mm_engine::pricing::strategy::SpreadDistance::Atoms(5 * USD),
        None,
    ));
    let reason = |market: &Market, now: u64| {
        let decision = pricing.quote(&market.book, &market.gate, &state, at(now));
        assert!(decision.features.is_none());
        assert_eq!(decision.quotes.shape().as_str(), "none");
        decision.quotes.bid.suppression()
    };
    // No snapshot.
    let mut market = Market::new();
    assert_eq!(
        reason(&market, 1),
        Some(SuppressionReason::BookNotQuotable(None))
    );
    // One-sided and empty books.
    market.push(&[level(97_000 * USD, 1)], &[], at(1));
    assert_eq!(
        reason(&market, 1),
        Some(SuppressionReason::BookNotQuotable(Some(
            NonQuotableReason::MissingAsks
        )))
    );
    market.push(&[], &[], at(2));
    assert_eq!(
        reason(&market, 2),
        Some(SuppressionReason::BookNotQuotable(Some(
            NonQuotableReason::EmptyBook
        )))
    );
    // Stale (book limit 10 s).
    market.top(97_000 * USD, 1, 97_001 * USD, 1, at(3));
    assert!(
        pricing
            .quote(&market.book, &market.gate, &state, at(4))
            .features
            .is_some()
    );
    assert_eq!(
        reason(&market, 13),
        Some(SuppressionReason::BookNotQuotable(Some(
            NonQuotableReason::Stale
        )))
    );
    // Revoked generation, then a new generation without a snapshot.
    market.gate.revoke();
    assert_eq!(
        reason(&market, 4),
        Some(SuppressionReason::BookNotQuotable(Some(
            NonQuotableReason::GateRevoked
        )))
    );
    market.reconnect();
    assert_eq!(
        reason(&market, 4),
        Some(SuppressionReason::BookNotQuotable(Some(
            NonQuotableReason::GenerationNotCurrent
        )))
    );
    // A latched gate.
    market.gate.latch_failure();
    assert_eq!(
        reason(&market, 4),
        Some(SuppressionReason::BookNotQuotable(Some(
            NonQuotableReason::GateLatched
        )))
    );
}

#[test]
fn feature_extraction_rejects_an_invalid_depth_configuration() {
    let config = FeatureConfig {
        depth_levels: NonZeroU8::new(65).expect("nonzero"),
        max_book_age: Duration::from_secs(1),
    };
    assert!(config.check().is_err());
    let config = FeatureConfig {
        depth_levels: NonZeroU8::new(64).expect("nonzero"),
        max_book_age: Duration::ZERO,
    };
    assert!(config.check().is_err());
}

#[test]
fn an_instrument_mismatch_never_quotes() {
    let mut market = Market::new();
    market.top(97_000 * USD, 1, 97_001 * USD, 1, at(1));
    let pricing = engine(fixed(
        mm_engine::pricing::strategy::SpreadDistance::Atoms(5 * USD),
        None,
    ));
    let other = TradingState::new(TradingConfig {
        mode: mm_engine::ExecutionMode::Simulation,
        ..TradingConfig::new(
            mm_domain::InstrumentId::new(2).expect("nonzero"),
            mm_domain::SessionId::new(5).expect("nonzero"),
            mm_domain::CurrencyId::new(1).expect("nonzero"),
        )
    })
    .expect("valid");
    let decision = pricing.quote(&market.book, &market.gate, &other, at(1));
    assert_eq!(
        decision.quotes,
        mm_engine::pricing::quote::QuoteSet::none(SuppressionReason::InstrumentMismatch)
    );
    assert!(
        pricing
            .quote(&market.book, &market.gate, &trading(), at(1))
            .quotes
            .bid
            .intent()
            .is_some()
    );
}
