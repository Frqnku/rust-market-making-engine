mod pricing_support;
#[path = "pricing_support/inventory.rs"]
mod settings;

use mm_domain::{CumulativeQuantity, FairValue, Price, PriceRules, QuantityRules, Side, Spread};
use mm_engine::inventory::{
    Directions, InventoryEngine, InventoryError, InventoryInput, InventoryPolicy, Regime,
    UnwindingMode, Utilization,
};
use mm_engine::pricing::features::MarketFeatures;
use mm_engine::pricing::quote::{CrossingPolicy, QuoteProvenance, build_quotes};
use mm_engine::pricing::strategy::{
    AsHorizon, AvellanedaStoikov, AvellanedaStoikovConfig, PricingModel, SpreadCapPolicy,
    SpreadDetail, StrategicQuote, StrategyInput, StrategyKind, VolatilityFallback,
};
use mm_engine::pricing::volatility::{VolatilityEstimate, VolatilityState};
use mm_engine::{AccountingStatus, Exposure, MonotonicNanos};
use std::fmt::Debug;
use std::str::{FromStr, SplitWhitespace};

use settings::{config, position, quantity};

fn next<T: FromStr>(tokens: &mut SplitWhitespace<'_>) -> T
where
    T::Err: Debug,
{
    tokens
        .next()
        .expect("vector token")
        .parse()
        .expect("vector value")
}

fn sample(q: i128, buy: u128, sell: u128, fills: u64) -> InventoryInput {
    InventoryInput {
        exposure: Exposure {
            position: position(q),
            reserved_buy: CumulativeQuantity::from_atoms(buy),
            reserved_sell: CumulativeQuantity::from_atoms(sell),
        },
        accounting: AccountingStatus::Provisional,
        block: None,
        fills,
        restatements: 0,
    }
}

fn regime(value: usize) -> Regime {
    [
        Regime::Neutral,
        Regime::Elevated,
        Regime::Critical,
        Regime::Breached,
    ][value]
}

fn verify_inventory(tokens: &mut SplitWhitespace<'_>, line: &str) {
    let (q, buy, sell) = (next(tokens), next(tokens), next(tokens));
    let (target, low, high) = (next(tokens), next(tokens), next(tokens));
    let (band_buy, band_sell, curvature, shift) =
        (next(tokens), next(tokens), next(tokens), next(tokens));
    let mut cfg = config(if curvature == 0 {
        InventoryPolicy::Linear
    } else {
        InventoryPolicy::Nonlinear
    });
    cfg.target = position(target);
    cfg.minimum_position = position(low);
    cfg.maximum_position = position(high);
    cfg.neutral = Directions {
        buy: quantity(band_buy),
        sell: quantity(band_sell),
    };
    cfg.curvature = curvature;
    cfg.max_price_shift_atoms = shift;
    cfg.unwind = UnwindingMode::Disabled;
    let mut engine = InventoryEngine::new(cfg).unwrap();
    let report = engine.evaluate_sample(sample(q, buy, sell, 0), MonotonicNanos::new(0));
    if tokens.clone().next() == Some("overflow") {
        assert_eq!(
            report.policy,
            Err(InventoryError::ProjectionOverflow),
            "{line}"
        );
        tokens.next();
        return;
    }
    let state = report.state.unwrap();
    let policy = report.policy.unwrap();
    let expected_positions: (i128, i128) = (next(tokens), next(tokens));
    assert_eq!(
        (state.projected.buy.atoms(), state.projected.sell.atoms()),
        expected_positions,
        "{line}"
    );
    assert_eq!(
        state.remaining,
        Directions {
            buy: next(tokens),
            sell: next(tokens)
        },
        "{line}"
    );
    for side in [Side::Buy, Side::Sell] {
        assert_eq!(
            state.projected_utilization.get(side),
            Utilization::new(next(tokens), next(tokens)),
            "{line}"
        );
    }
    assert_eq!(
        state.projected_regime,
        Directions {
            buy: regime(next(tokens)),
            sell: regime(next(tokens))
        },
        "{line}"
    );
    assert_eq!(
        policy.pressure,
        Directions {
            buy: next(tokens),
            sell: next(tokens)
        },
        "{line}"
    );
    let expected_skew: (i128, i128) = (next(tokens), next(tokens));
    assert_eq!(
        (policy.price.floor_atoms, policy.price.ceil_atoms),
        expected_skew,
        "{line}"
    );
    let rules = QuantityRules::new(10, quantity(10)).unwrap();
    for side in [Side::Buy, Side::Sell] {
        let expected = next(tokens);
        assert_eq!(
            policy.size(side, rules, 0).map_or(0, |q| q.atoms()),
            expected,
            "{line}"
        );
    }
}

fn verify_model(tokens: &mut SplitWhitespace<'_>, grid: bool) -> (f64, u64, u64) {
    let (gamma, kappa, size, variance, fair, tau): (f64, f64, u64, f64, u64, u64) = (
        next(tokens),
        next(tokens),
        next(tokens),
        next(tokens),
        next(tokens),
        next(tokens),
    );
    let (arrival, half, exact_ceil): (f64, f64, u64) = (next(tokens), next(tokens), next(tokens));
    let now = MonotonicNanos::new(0);
    let cfg = AvellanedaStoikovConfig {
        risk_aversion: gamma,
        arrival_decay: kappa,
        horizon: AsHorizon::SessionEnd(MonotonicNanos::new(tau * 1_000_000_000)),
        target: position(0),
        max_shift: 1 << 62,
        max_half_spread: 1 << 62,
        volatility_fallback: VolatilityFallback::NoQuote,
        cap: SpreadCapPolicy::Suppress,
    };
    let model = AvellanedaStoikov::new(cfg, quantity(size), quantity(size)).unwrap();
    let input = StrategyInput {
        fair_value: FairValue::from_price(Price::from_atoms(fair).unwrap()),
        market_spread: Spread::between(
            Price::from_atoms(1).unwrap(),
            Price::from_atoms(2).unwrap(),
        )
        .unwrap(),
        position: position(0),
        now,
        volatility: VolatilityState::Ready(VolatilityEstimate {
            variance_rate: variance,
            samples: 1,
            last_observation: now,
        }),
    };
    let quote = model.price(&input).unwrap();
    let SpreadDetail::AvellanedaStoikov {
        half_spread_atoms: (actual, _),
        ..
    } = quote.detail
    else {
        unreachable!("model detail");
    };
    let relative =
        ((actual - half).abs() / half).max((model.arrival_term().0 - arrival).abs() / arrival);
    assert!(
        relative <= 1e-12,
        "{relative:e} for gamma={gamma}, kappa={kappa}, Q={size}"
    );
    let discrepancy = quote.bid_half_spread.abs_diff(exact_ceil);
    if discrepancy != 0 {
        assert_eq!(discrepancy, 1);
        assert_eq!(quote.bid_half_spread + 1, exact_ceil);
        assert!((half - half.round()).abs() <= 1e-9);
        println!(
            "gamma={gamma}, kappa={kappa}, Q={size}: f64={actual:.17}, ceiling={} Decimal ceiling={exact_ceil}",
            quote.bid_half_spread
        );
    }
    if grid {
        verify_grid(tokens, quote, exact_ceil, fair, size);
    }
    (relative, discrepancy, actual.to_bits())
}

fn verify_grid(
    tokens: &mut SplitWhitespace<'_>,
    quote: StrategicQuote,
    exact_ceil: u64,
    fair: u64,
    size: u64,
) {
    let decimals = next(tokens);
    let float_ceil = next(tokens);
    let expected_exact = (next(tokens), next(tokens));
    let expected_model = (next(tokens), next(tokens));
    assert_eq!(quote.bid_half_spread, float_ceil);
    let mut market = pricing_support::Market::new();
    let now = pricing_support::at(1);
    let distance = 2 * pricing_support::USD;
    market.top(fair - distance, 1, fair + distance, 1, now);
    let view = market.book.quotable_view(&market.gate, now).unwrap();
    let config = pricing_support::pricing_config(pricing_support::fixed(
        mm_engine::pricing::strategy::SpreadDistance::Atoms(1),
        None,
    ));
    let features = MarketFeatures::extract(&view, &config.features, now).unwrap();
    let mut constraints = config.constraints;
    if decimals != 0 {
        constraints.price = PriceRules::new(decimals, None, false).unwrap();
    }
    let normalized = |strategic: StrategicQuote| {
        let quotes = build_quotes(
            &constraints,
            &features,
            strategic.raw_prices().unwrap(),
            (Some(quantity(size)), Some(quantity(size))),
            CrossingPolicy::Suppress,
            QuoteProvenance {
                instrument: features.instrument,
                generation: features.generation,
                sequence: features.sequence,
                book_received_at: now,
                created_at: now,
                valid_until: pricing_support::at(2),
                strategy: StrategyKind::AvellanedaStoikov,
                config_digest: 0,
            },
        );
        let (bid, ask) = (quotes.bid.intent().unwrap(), quotes.ask.intent().unwrap());
        assert!(bid.price < features.best_ask.price && ask.price > features.best_bid.price);
        assert_eq!(
            (bid.quantity, ask.quantity),
            (quantity(size), quantity(size))
        );
        (bid.price.atoms(), ask.price.atoms())
    };
    assert_eq!(normalized(quote), expected_model);
    assert_eq!(
        normalized(StrategicQuote {
            bid_half_spread: exact_ceil,
            ask_half_spread: exact_ceil,
            ..quote
        }),
        expected_exact
    );
}

#[test]
fn rust_matches_the_independent_decimal_and_rational_vectors() {
    let vectors = include_str!("fixtures/inventory-vectors.txt");
    let mut cfg = config(InventoryPolicy::Nonlinear);
    cfg.analytics = true;
    let mut analytics = InventoryEngine::new(cfg).unwrap();
    let mut count = 0;
    let mut discrepancies = 0;
    let mut max_error: f64 = 0.0;
    let mut fingerprint = 0xcbf2_9ce4_8422_2325_u64;
    for line in vectors.lines().filter(|line| !line.starts_with('#')) {
        let mut tokens = line.split_whitespace();
        match tokens.next() {
            Some("I") => verify_inventory(&mut tokens, line),
            Some("R") => {
                let previous = regime(next(&mut tokens));
                let (distance, width, band) =
                    (next(&mut tokens), next(&mut tokens), next(&mut tokens));
                let result = previous.transition(
                    Utilization::new(distance, width),
                    distance <= band,
                    cfg.thresholds,
                );
                assert_eq!(result, regime(next(&mut tokens)), "{line}");
            }
            Some(kind @ ("S" | "G")) => {
                let (error, rounded, bits) = verify_model(&mut tokens, kind == "G");
                max_error = max_error.max(error);
                discrepancies += rounded;
                for byte in bits.to_le_bytes() {
                    fingerprint =
                        (fingerprint ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3);
                }
            }
            Some("A") => {
                let (now, q, fills) = (next(&mut tokens), next(&mut tokens), next(&mut tokens));
                analytics.evaluate_sample(sample(q, 0, 0, fills), MonotonicNanos::new(now));
                let m = analytics.analytics().unwrap().metrics().unwrap();
                for actual in [
                    m.peak_absolute_atoms,
                    m.absolute_atom_ns,
                    m.outside_neutral_ns.into(),
                    m.critical_ns.into(),
                    m.turnover_atoms,
                    m.accumulated_atoms,
                    m.reduced_atoms,
                    m.directional_age_ns.into(),
                ] {
                    assert_eq!(actual, next(&mut tokens), "{line}");
                }
            }
            _ => panic!("unknown vector {line}"),
        }
        assert!(tokens.next().is_none(), "{line}");
        count += 1;
    }
    println!(
        "{count} vectors, maximum relative error {max_error:.3e}, {discrepancies} rounding discrepancies, model fingerprint {fingerprint:016x}"
    );
}
