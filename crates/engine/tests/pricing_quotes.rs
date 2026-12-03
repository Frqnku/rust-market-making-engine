//! Lot 05: quote construction — directional normalization, sizes, minimum
//! notional, passive constraints, crossing policies and provenance.

mod pricing_support;

use mm_domain::{Notional, PartsPerMillion, Rounding, SignedQuantity};
use mm_engine::pricing::quote::{
    CrossingPolicy, QuoteProvenance, QuoteQuantityConfig, QuoteShape, SideQuote, SuppressionReason,
    build_quotes,
};
use mm_engine::pricing::strategy::{InventorySkewConfig, SpreadDistance, StrategyKind};
use mm_engine::pricing::{PricingConfig, PricingConfigError, PricingEngine};
use mm_engine::{ExecutionMode, Input, TradingConfig, TradingState};
use pricing_support::*;
use std::num::NonZeroU64;
use std::time::Duration;

fn trading() -> TradingState {
    TradingState::new(TradingConfig {
        mode: ExecutionMode::Simulation,
        ..TradingConfig::new(
            instrument(),
            mm_domain::SessionId::new(7).expect("nonzero"),
            mm_domain::CurrencyId::new(1).expect("nonzero"),
        )
    })
    .expect("valid")
}

/// A trading state holding `position` atoms (simulated fills).
fn holding(position: i128) -> TradingState {
    let mut state = trading();
    if position == 0 {
        return state;
    }
    let side = if position > 0 {
        mm_domain::Side::Buy
    } else {
        mm_domain::Side::Sell
    };
    let quantity = qty(position.unsigned_abs() as u64);
    let client_id = match state.process(&Input::Place(mm_domain::OrderParams {
        side,
        price: price(97_000 * USD),
        quantity,
    })) {
        Ok(mm_engine::Outcome::Placed { client_id, .. }) => client_id,
        other => panic!("{other:?}"),
    };
    state
        .process(&Input::Execution(mm_engine::ExecutionEvent::Acknowledged {
            client_id,
            exchange_id: mm_domain::ExchangeOrderId::new(1),
        }))
        .expect("ack");
    state
        .process(&Input::Execution(mm_engine::ExecutionEvent::Fill(
            mm_engine::Fill {
                execution_id: mm_domain::ExecutionId::new(1),
                order: mm_engine::OrderRef::client(client_id),
                side,
                price: price(97_000 * USD),
                quantity,
                fee: mm_domain::Fee::ZERO,
                fee_currency: mm_domain::CurrencyId::new(1).expect("nonzero"),
            },
        )))
        .expect("fill");
    assert_eq!(state.position().quantity().atoms(), position);
    state
}

fn configured(strategy: mm_engine::pricing::strategy::StrategyConfig) -> PricingConfig {
    pricing_config(strategy)
}

#[test]
fn every_intent_is_valid_passive_directional_and_uncrossed() {
    let mut rng = Rng(77);
    let mut quotes = 0;
    // A few inventories, built once (each trading state preallocates its stores).
    let states: Vec<TradingState> = [-2_000_000, -500_000, -1_234, 0, 1_234, 500_000, 2_000_000]
        .into_iter()
        .map(holding)
        .collect();
    for round in 0..3_000 {
        // Magnitudes across the 1,000 / 10,000 / 100,000 transitions.
        let base = [900 * USD, 9_990 * USD, 99_990 * USD, 97_000 * USD][round % 4];
        let bid = base + rng.below(20 * USD) / 100_000 * 100_000;
        let ask = bid + 100_000 * (1 + rng.below(50));
        let half = if rng.below(2) == 0 {
            SpreadDistance::Atoms(1 + rng.below(20 * USD))
        } else {
            SpreadDistance::Relative(PartsPerMillion::new(1 + rng.below(2_000) as u32))
        };
        let skew = InventorySkewConfig {
            target: SignedQuantity::ZERO,
            sensitivity: 1 + rng.below(100 * USD),
            max_shift: 1 + rng.below(60 * USD),
        };
        let policy = [
            CrossingPolicy::Suppress,
            CrossingPolicy::RepriceToPassive,
            CrossingPolicy::RejectResult,
        ][rng.below(3) as usize];
        let config = PricingConfig {
            crossing: policy,
            quantity: QuoteQuantityConfig {
                bid: qty(1 + rng.below(3_000_000)),
                ask: qty(1 + rng.below(3_000_000)),
            },
            ..configured(fixed(half, Some(skew)))
        };
        let Ok(pricing) = PricingEngine::new(config) else {
            continue; // a size below the minimum lot: refused at activation
        };
        let mut market = Market::new();
        market.top(
            bid,
            1 + rng.below(1 << 30),
            ask,
            1 + rng.below(1 << 30),
            at(1),
        );
        let state = &states[rng.below(states.len() as u64) as usize];
        let decision = pricing.quote(&market.book, &market.gate, state, at(2));
        let (raw_bid, raw_ask) = decision.raw.expect("raw prices");
        let constraints = btc_constraints();
        for side in [&decision.quotes.bid, &decision.quotes.ask] {
            let Some(intent) = side.intent() else {
                continue;
            };
            quotes += 1;
            assert!(constraints.is_valid(intent.price, intent.quantity));
            let configured_size = match intent.side {
                mm_domain::Side::Buy => config.quantity.bid,
                mm_domain::Side::Sell => config.quantity.ask,
            };
            assert!(intent.quantity <= configured_size, "never more size");
            match intent.side {
                mm_domain::Side::Buy => {
                    assert!(intent.price.atoms() < ask, "passive bid");
                    if policy != CrossingPolicy::RepriceToPassive || i128::from(ask) > raw_bid {
                        assert!(
                            i128::from(intent.price.atoms()) <= raw_bid,
                            "bid rounds down"
                        );
                    }
                }
                mm_domain::Side::Sell => {
                    assert!(intent.price.atoms() > bid, "passive ask");
                    if policy != CrossingPolicy::RepriceToPassive || i128::from(bid) < raw_ask {
                        assert!(i128::from(intent.price.atoms()) >= raw_ask, "ask rounds up");
                    }
                }
            }
        }
        if let (Some(b), Some(a)) = (decision.quotes.bid.intent(), decision.quotes.ask.intent()) {
            assert!(b.price < a.price, "never crossed or locked");
        }
    }
    assert!(quotes > 2_000, "{quotes}");
}

#[test]
fn significant_digit_transitions_change_the_step() {
    let pricing = engine(fixed(SpreadDistance::Atoms(30_000), None));
    let state = trading();
    // Mid 9,999.95: the bid stays below 10,000 (0.1 steps), the ask crosses
    // into whole dollars.
    let mut market = Market::new();
    market.top(9_999_900_000, 1, 10_000_000_000, 1, at(1));
    let quotes = pricing
        .quote(&market.book, &market.gate, &state, at(1))
        .quotes;
    // raw 9,999.92 → 9,999.9 ; raw 9,999.98 → 10,000 (strictly above the bid
    // 9,999.9, and equal to the best ask: passive, joins the touch).
    assert_eq!(
        quotes.bid.intent().map(|i| i.price.atoms()),
        Some(9_999_900_000)
    );
    assert_eq!(
        quotes.ask.intent().map(|i| i.price.atoms()),
        Some(10_000_000_000)
    );
    // At 100,000 the integer exception keeps one-dollar steps.
    let mut market = Market::new();
    market.top(99_999 * USD, 1, 100_001 * USD, 1, at(1));
    let quotes = pricing
        .quote(&market.book, &market.gate, &state, at(1))
        .quotes;
    assert_eq!(
        quotes.bid.intent().map(|i| i.price.atoms()),
        Some(99_999 * USD)
    );
    assert_eq!(
        quotes.ask.intent().map(|i| i.price.atoms()),
        Some(100_001 * USD)
    );
}

#[test]
fn sizes_round_down_and_the_minimum_notional_is_enforced() {
    let config = PricingConfig {
        quantity: QuoteQuantityConfig {
            bid: qty(1_239),
            ask: qty(10),
        },
        ..configured(fixed(SpreadDistance::Atoms(5 * USD), None))
    };
    let pricing = PricingEngine::new(config).expect("valid");
    assert_eq!(pricing.sizes(), (qty(1_230), qty(10)));
    assert_eq!(
        PricingEngine::new(PricingConfig {
            quantity: QuoteQuantityConfig {
                bid: qty(9),
                ask: qty(10)
            },
            ..config
        }),
        Err(PricingConfigError::Quantity(mm_domain::Side::Buy))
    );
    // Minimum notional 10 USD (configuration): 0.0001 BTC ≈ 9.7 USD fails,
    // 0.000123 BTC ≈ 11.9 USD passes.
    let mut constraints = btc_constraints();
    constraints.min_notional = Notional::from_atoms(10 * 1_000_000_000_000);
    let pricing = PricingEngine::new(PricingConfig {
        constraints,
        quantity: QuoteQuantityConfig {
            bid: qty(123),
            ask: qty(100),
        },
        ..config
    })
    .expect("valid");
    let mut market = Market::new();
    market.top(97_000 * USD, 1, 97_001 * USD, 1, at(1));
    let quotes = pricing
        .quote(&market.book, &market.gate, &trading(), at(1))
        .quotes;
    assert!(quotes.bid.intent().is_some());
    assert_eq!(
        quotes.ask.suppression(),
        Some(SuppressionReason::BelowMinimumNotional)
    );
    assert_eq!(quotes.shape(), QuoteShape::BidOnly);
}

fn skewed(policy: CrossingPolicy) -> PricingEngine {
    // Short 2 BTC with 40 USD/BTC: the reservation rises by 80 USD, above a
    // 10 USD-wide book.
    PricingEngine::new(PricingConfig {
        crossing: policy,
        ..configured(fixed(
            SpreadDistance::Atoms(USD),
            Some(InventorySkewConfig {
                target: SignedQuantity::ZERO,
                sensitivity: 40 * USD,
                max_shift: 100 * USD,
            }),
        ))
    })
    .expect("valid")
}

#[test]
fn crossing_policies_suppress_reprice_or_reject() {
    let mut market = Market::new();
    market.top(97_000 * USD, 1, 97_010 * USD, 1, at(1));
    let state = holding(-2_000_000);
    let run = |policy| {
        skewed(policy)
            .quote(&market.book, &market.gate, &state, at(1))
            .quotes
    };
    // Raw bid 97,005 + 80 − 1 = 97,084 ≥ best ask.
    let suppress = run(CrossingPolicy::Suppress);
    assert_eq!(
        suppress.bid.suppression(),
        Some(SuppressionReason::WouldCross)
    );
    assert_eq!(
        suppress.ask.intent().map(|i| i.price.atoms()),
        Some(97_086 * USD)
    );
    assert_eq!(suppress.shape(), QuoteShape::AskOnly);
    let reprice = run(CrossingPolicy::RepriceToPassive);
    assert_eq!(
        reprice.bid.intent().map(|i| i.price.atoms()),
        Some(97_009 * USD)
    );
    assert_eq!(reprice.shape(), QuoteShape::TwoSided);
    let reject = run(CrossingPolicy::RejectResult);
    assert_eq!(
        reject.bid.suppression(),
        Some(SuppressionReason::WouldCross)
    );
    assert_eq!(
        reject.ask.suppression(),
        Some(SuppressionReason::ResultRejected)
    );
    // Symmetric for a long position.
    let long = holding(2_000_000);
    let quotes = skewed(CrossingPolicy::Suppress)
        .quote(&market.book, &market.gate, &long, at(1))
        .quotes;
    assert_eq!(
        quotes.ask.suppression(),
        Some(SuppressionReason::WouldCross)
    );
    assert_eq!(quotes.shape(), QuoteShape::BidOnly);
}

#[test]
fn invalid_and_unrepresentable_prices_are_suppressed() {
    let state = trading();
    // A half-spread larger than the price: the bid is not positive.
    let pricing = engine(fixed(SpreadDistance::Atoms(10 * USD), None));
    let mut market = Market::new();
    market.top(4 * USD, 1, 5 * USD, 1, at(1));
    let quotes = pricing
        .quote(&market.book, &market.gate, &state, at(1))
        .quotes;
    assert_eq!(
        quotes.bid.suppression(),
        Some(SuppressionReason::PriceOutOfRange)
    );
    assert_eq!(
        quotes.ask.intent().map(|i| i.price.atoms()),
        Some(14_500_000)
    );
    // Below the 0.1 decimal step: no valid bid at or below.
    let pricing = engine(fixed(SpreadDistance::Atoms(1), None));
    let mut market = Market::new();
    market.top(50_000, 1, 60_000, 1, at(1));
    let quotes = pricing
        .quote(&market.book, &market.gate, &state, at(1))
        .quotes;
    assert_eq!(
        quotes.bid.suppression(),
        Some(SuppressionReason::PriceNotRepresentable)
    );
    assert_eq!(quotes.ask.intent().map(|i| i.price.atoms()), Some(100_000));
}

fn provenance() -> QuoteProvenance {
    QuoteProvenance {
        instrument: instrument(),
        generation: NonZeroU64::MIN,
        sequence: NonZeroU64::MIN,
        book_received_at: at(1),
        created_at: at(1),
        valid_until: at(2),
        strategy: StrategyKind::FixedSpread,
        config_digest: 0,
    }
}

#[test]
fn internally_crossed_results_are_suppressed_on_both_sides() {
    let mut market = Market::new();
    market.top(97_000 * USD, 1, 97_010 * USD, 1, at(1));
    let view = market
        .book
        .quotable_view(&market.gate, at(1))
        .expect("quotable");
    let features = mm_engine::pricing::features::MarketFeatures::extract(
        &view,
        &pricing_config(fixed(SpreadDistance::Atoms(1), None)).features,
        at(1),
    )
    .expect("features");
    let quotes = build_quotes(
        &btc_constraints(),
        &features,
        (97_006 * USD as i128, 97_004 * USD as i128),
        (Some(qty(10)), Some(qty(10))),
        CrossingPolicy::Suppress,
        provenance(),
    );
    assert_eq!(
        quotes,
        mm_engine::pricing::quote::QuoteSet::none(SuppressionReason::InternallyCrossed)
    );
    // Locked (bid equal to ask) is refused like crossed.
    let quotes = build_quotes(
        &btc_constraints(),
        &features,
        (97_005 * USD as i128, 97_005 * USD as i128),
        (Some(qty(10)), Some(qty(10))),
        CrossingPolicy::Suppress,
        provenance(),
    );
    assert_eq!(
        quotes,
        mm_engine::pricing::quote::QuoteSet::none(SuppressionReason::InternallyCrossed)
    );
    // Exactly at the opposite best price is not passive (it would lock the
    // book or take liquidity): both sides, every policy.
    for policy in [
        CrossingPolicy::Suppress,
        CrossingPolicy::RepriceToPassive,
        CrossingPolicy::RejectResult,
    ] {
        let quotes = build_quotes(
            &btc_constraints(),
            &features,
            (97_010 * USD as i128, 97_000 * USD as i128),
            (Some(qty(10)), Some(qty(10))),
            policy,
            provenance(),
        );
        match policy {
            CrossingPolicy::RepriceToPassive => {
                // Each side alone reprices inside the touch (97,009 and
                // 97,001), but together they would cross: both refused.
                assert_eq!(
                    quotes,
                    mm_engine::pricing::quote::QuoteSet::none(SuppressionReason::InternallyCrossed)
                );
            }
            _ => {
                assert_eq!(
                    quotes.bid.suppression(),
                    Some(SuppressionReason::WouldCross)
                );
                assert_eq!(
                    quotes.ask.suppression(),
                    Some(SuppressionReason::WouldCross)
                );
            }
        }
    }
    // One atom inside the touch rounds passively to a valid price (each side
    // with the other far away).
    let inside = |raw| {
        build_quotes(
            &btc_constraints(),
            &features,
            raw,
            (Some(qty(10)), Some(qty(10))),
            CrossingPolicy::Suppress,
            provenance(),
        )
    };
    let bid_inside = inside((97_010 * USD as i128 - 1, 97_030 * USD as i128));
    assert_eq!(
        bid_inside.bid.intent().map(|i| i.price.atoms()),
        Some(97_009 * USD)
    );
    let ask_inside = inside((96_980 * USD as i128, 97_000 * USD as i128 + 1));
    assert_eq!(
        ask_inside.ask.intent().map(|i| i.price.atoms()),
        Some(97_001 * USD)
    );
    // Directional rounding of a valid pair.
    let quotes = build_quotes(
        &btc_constraints(),
        &features,
        (97_004_900_000, 97_005_100_000),
        (Some(qty(10)), None),
        CrossingPolicy::Suppress,
        provenance(),
    );
    assert_eq!(
        quotes.bid.intent().map(|i| i.price.atoms()),
        Some(97_004 * USD)
    );
    assert_eq!(
        quotes.ask,
        SideQuote::Suppressed(SuppressionReason::QuantityBelowMinimum)
    );
    let rules = btc_constraints().price;
    assert_eq!(
        rules
            .normalize(97_005_100_000, Rounding::Up)
            .map(|p| p.atoms()),
        Ok(97_006 * USD)
    );
}

#[test]
fn intents_carry_their_provenance_and_expire() {
    let pricing = engine(fixed(SpreadDistance::Atoms(5 * USD), None));
    let mut market = Market::new();
    market.top(97_000 * USD, 1, 97_001 * USD, 1, at(10));
    let quotes = pricing
        .quote(&market.book, &market.gate, &trading(), at(12))
        .quotes;
    let intent = quotes.bid.intent().expect("bid");
    let p = intent.provenance;
    assert_eq!((p.generation.get(), p.sequence.get()), (1, 1));
    assert_eq!((p.book_received_at, p.created_at), (at(10), at(12)));
    // min(book 10 s + 10 s, now 12 s + 5 s) = 17 s.
    assert_eq!(p.valid_until, at(17));
    assert_eq!(p.strategy, StrategyKind::FixedSpread);
    assert_eq!(p.config_digest, pricing.digest());
    assert_eq!(p.instrument, instrument());
    assert!(p.is_valid_at(at(16)) && !p.is_valid_at(at(17)) && !p.is_valid_at(at(11)));
    // A tighter book freshness bounds the validity.
    let pricing = PricingEngine::new(PricingConfig {
        quote_validity: Duration::from_secs(60),
        ..pricing_config(fixed(SpreadDistance::Atoms(5 * USD), None))
    })
    .expect("valid");
    let quotes = pricing
        .quote(&market.book, &market.gate, &trading(), at(12))
        .quotes;
    assert_eq!(
        quotes.ask.intent().map(|i| i.provenance.valid_until),
        Some(at(20))
    );
    // A different configuration has a different digest.
    assert_ne!(
        pricing.digest(),
        engine(fixed(SpreadDistance::Atoms(5 * USD), None)).digest()
    );
}

#[test]
fn configuration_is_validated_before_activation() {
    let base = pricing_config(fixed(SpreadDistance::Atoms(5 * USD), None));
    let mut constraints = base.constraints;
    constraints.instrument = mm_domain::InstrumentId::new(9).expect("nonzero");
    assert_eq!(
        PricingEngine::new(PricingConfig {
            constraints,
            ..base
        }),
        Err(PricingConfigError::InstrumentMismatch)
    );
    assert_eq!(
        PricingEngine::new(PricingConfig {
            quote_validity: Duration::ZERO,
            ..base
        }),
        Err(PricingConfigError::QuoteValidity)
    );
    assert!(matches!(
        PricingEngine::new(PricingConfig {
            strategy: fixed(SpreadDistance::Atoms(0), None),
            ..base
        }),
        Err(PricingConfigError::Strategy(_))
    ));
    let mut repricing = base.repricing;
    repricing.opportunity_tolerance = 0;
    repricing.risk_tolerance = 1;
    assert!(matches!(
        PricingEngine::new(PricingConfig { repricing, ..base }),
        Err(PricingConfigError::Repricing(_))
    ));
}
