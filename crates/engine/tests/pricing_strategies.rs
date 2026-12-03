//! Lot 05: strategy reference cases, inventory symmetry and bounds, the
//! dynamic spread components and Avellaneda–Stoikov against an independent
//! computation.

mod pricing_support;

use mm_domain::{FairValue, FeeRate, MidPrice, PartsPerMillion, Quantity, SignedQuantity, Spread};
use mm_engine::MonotonicNanos;
use mm_engine::pricing::strategy::{
    AsHorizon, AvellanedaStoikov, AvellanedaStoikovConfig, DynamicSpread, DynamicSpreadConfig,
    FeeAssumptions, FixedSpread, FixedSpreadConfig, InventorySkewConfig, PricingModel,
    SpreadCapPolicy, SpreadDetail, SpreadDistance, StrategicQuote, Strategy, StrategyConfigError,
    StrategyError, StrategyInput, VolatilityFallback, arrival_term_atoms,
};
use mm_engine::pricing::volatility::{Unavailable, VolatilityEstimate, VolatilityState};
use pricing_support::*;
use std::time::Duration;

const BID: u64 = 97_000 * USD;
const ASK: u64 = 97_001 * USD;

fn mid_fair() -> FairValue {
    FairValue::from_mid(MidPrice::between(price(BID), price(ASK)))
}

fn input(position: i128, variance: Option<f64>) -> StrategyInput {
    StrategyInput {
        fair_value: mid_fair(),
        market_spread: Spread::between(price(BID), price(ASK)).expect("positive"),
        position: SignedQuantity::from_atoms(position),
        volatility: match variance {
            Some(variance_rate) => VolatilityState::Ready(VolatilityEstimate {
                variance_rate,
                samples: 10,
                last_observation: MonotonicNanos::new(0),
            }),
            None => VolatilityState::Unavailable(Unavailable::NoObservation),
        },
        now: MonotonicNanos::new(0),
    }
}

fn fixed_spread(half: SpreadDistance, skew: Option<InventorySkewConfig>) -> FixedSpread {
    FixedSpread::new(FixedSpreadConfig {
        half_spread: half,
        inventory: skew,
    })
    .expect("valid")
}

#[test]
fn fixed_spread_reference_cases() {
    // Absolute: 97,000.5 ± 5.
    let quote = fixed_spread(SpreadDistance::Atoms(5 * USD), None)
        .price(&input(0, None))
        .expect("quote");
    assert_eq!(quote.raw_prices(), Ok((96_995_500_000, 97_005_500_000)));
    assert_eq!(
        (quote.bid_half_spread, quote.ask_half_spread),
        (5 * USD, 5 * USD)
    );
    // Relative: 5 bp of 97,000.5 = 48.50025 exactly.
    let quote = fixed_spread(
        SpreadDistance::Relative(PartsPerMillion::from_bps(5).expect("fits")),
        None,
    )
    .price(&input(0, None))
    .expect("quote");
    assert_eq!(quote.bid_half_spread, 48_500_250);
    assert_eq!(quote.raw_prices(), Ok((96_951_999_750, 97_049_000_250)));
    // A half atom in the fair value widens each side by half an atom.
    let odd = StrategyInput {
        fair_value: FairValue::from_mid(MidPrice::between(price(10), price(13))),
        ..input(0, None)
    };
    let quote = fixed_spread(SpreadDistance::Atoms(2), None)
        .price(&odd)
        .expect("quote");
    assert_eq!(quote.raw_prices(), Ok((9, 14)));
}

#[test]
fn invalid_fixed_spreads_are_refused() {
    for half in [
        SpreadDistance::Atoms(0),
        SpreadDistance::Relative(PartsPerMillion::ZERO),
        SpreadDistance::Relative(PartsPerMillion::ONE),
    ] {
        assert_eq!(
            FixedSpread::new(FixedSpreadConfig {
                half_spread: half,
                inventory: None
            }),
            Err(StrategyConfigError::HalfSpread)
        );
    }
    assert_eq!(
        FixedSpread::new(FixedSpreadConfig {
            half_spread: SpreadDistance::Atoms(1),
            inventory: Some(InventorySkewConfig {
                sensitivity: 0,
                ..skew()
            }),
        }),
        Err(StrategyConfigError::InventorySkew)
    );
}

#[test]
fn inventory_skew_is_symmetric_signed_and_bounded() {
    let strategy = fixed_spread(SpreadDistance::Atoms(5 * USD), Some(skew()));
    let fair = mid_fair().floor_atoms() as i128;
    // Zero inventory: no adjustment.
    let flat = strategy.price(&input(0, None)).expect("quote");
    assert_eq!((flat.shift.floor, flat.shift.ceil), (0, 0));
    let mut rng = Rng(3);
    for _ in 0..5_000 {
        let q = rng.below(5_000_000) as i128 + 1; // up to 5 BTC
        let long = strategy.price(&input(q, None)).expect("long");
        let short = strategy.price(&input(-q, None)).expect("short");
        // Long shifts down, short up, by the same magnitude.
        assert!(long.shift.ceil >= 0 && short.shift.floor <= 0);
        assert_eq!(long.shift.ceil, -short.shift.floor);
        assert_eq!(long.shift.floor, -short.shift.ceil);
        let (long_bid, long_ask) = long.raw_prices().expect("prices");
        let (short_bid, short_ask) = short.raw_prices().expect("prices");
        assert_eq!(fair - long_bid, short_ask - fair);
        assert_eq!(long_ask - fair, fair - short_bid);
        // Exact value 20 USD per BTC, bounded at 50 USD.
        let exact = 20 * q; // atoms: 20e6 × q / 1e6
        let expected = exact.min(50 * USD as i128);
        assert_eq!(long.shift.ceil, expected);
        assert_eq!(long.shift.bounded, exact >= 50 * USD as i128);
    }
    // Sub-atom shifts bracket the exact value.
    let tiny = InventorySkewConfig {
        sensitivity: 3,
        ..skew()
    };
    let quote = fixed_spread(SpreadDistance::Atoms(1), Some(tiny))
        .price(&input(500_000, None))
        .expect("quote");
    assert_eq!((quote.shift.floor, quote.shift.ceil), (1, 2)); // 1.5 atoms
    let quote = fixed_spread(SpreadDistance::Atoms(1), Some(tiny))
        .price(&input(-500_000, None))
        .expect("quote");
    assert_eq!((quote.shift.floor, quote.shift.ceil), (-2, -1));
    // Extreme positions saturate at the bound, never overflow.
    for q in [i128::MAX, i128::MIN + 1] {
        let quote = strategy.price(&input(q, None)).expect("bounded");
        assert!(quote.shift.bounded);
        assert_eq!(quote.shift.ceil.abs(), 50 * USD as i128);
    }
}

#[test]
fn the_target_inventory_moves_the_neutral_point() {
    let target = InventorySkewConfig {
        target: SignedQuantity::from_atoms(250_000),
        ..skew()
    };
    let strategy = fixed_spread(SpreadDistance::Atoms(5 * USD), Some(target));
    let at_target = strategy.price(&input(250_000, None)).expect("quote");
    assert_eq!((at_target.shift.floor, at_target.shift.ceil), (0, 0));
    assert_eq!(at_target.shift.deviation.atoms(), 0);
    // Flat while the target is long: the reservation rises (buy toward it).
    let flat = strategy.price(&input(0, None)).expect("quote");
    assert_eq!(flat.shift.ceil, -5 * USD as i128);
    assert_eq!(flat.shift.deviation.atoms(), -250_000);
    // Underflowing deviation is an explicit error.
    let extreme = InventorySkewConfig {
        target: SignedQuantity::from_atoms(1),
        ..skew()
    };
    assert_eq!(
        fixed_spread(SpreadDistance::Atoms(1), Some(extreme)).price(&input(i128::MIN, None)),
        Err(StrategyError::ArithmeticOverflow)
    );
}

fn dynamic(config: DynamicSpreadConfig) -> DynamicSpread {
    DynamicSpread::new(config).expect("valid")
}

fn components(quote: &StrategicQuote) -> (u128, u128, u128, u128, u128, u128, bool) {
    match quote.detail {
        SpreadDetail::Dynamic {
            minimum,
            fee,
            adverse_selection,
            volatility,
            market,
            model,
            clamped,
            ..
        } => (
            minimum,
            fee,
            adverse_selection,
            volatility,
            market,
            model,
            clamped,
        ),
        other => panic!("{other:?}"),
    }
}

#[test]
fn dynamic_spread_components_follow_the_formula() {
    let variance = 1e-8;
    let quote = dynamic(dynamic_config())
        .price(&input(0, Some(variance)))
        .expect("quote");
    let (minimum, fee, adverse, volatility, market, model, clamped) = components(&quote);
    assert_eq!(minimum, 5 * u128::from(USD));
    // 97,000.5 × 150 ppm = 14.550075; × 50 ppm = 4.850025.
    assert_eq!(fee, 14_550_075);
    assert_eq!(adverse, 4_850_025);
    // Independent: ⌈1 × √30 × √1e-8 × 97,000.5 USD⌉ atoms.
    let expected = (30.0_f64.sqrt() * variance.sqrt() * 97_000_500_000.0).ceil() as u128;
    assert!(
        volatility.abs_diff(expected) <= 1,
        "{volatility} vs {expected}"
    );
    // Half the observed half-spread (1 USD): 0.25 USD.
    assert_eq!(market, 250_000);
    assert_eq!(model, fee + adverse + volatility);
    assert!(!clamped);
    assert_eq!(
        u128::from(quote.bid_half_spread),
        model.max(minimum).max(market)
    );
    assert_eq!(quote.variance_rate, Some(variance));
}

#[test]
fn dynamic_spread_responds_to_volatility_and_market_width() {
    let strategy = dynamic(dynamic_config());
    let mut previous = 0;
    for exponent in [-12, -10, -9, -8, -7] {
        let quote = strategy
            .price(&input(0, Some(10_f64.powi(exponent))))
            .expect("quote");
        assert!(quote.bid_half_spread >= previous);
        previous = quote.bid_half_spread;
    }
    // A wide market sets the floor; its spread is not added to the model.
    let wide = StrategyInput {
        market_spread: Spread::between(price(BID), price(BID + 400 * USD)).expect("positive"),
        ..input(0, Some(1e-12))
    };
    let quote = strategy.price(&wide).expect("quote");
    let (_, fee, adverse, volatility, market, model, _) = components(&quote);
    assert_eq!(market, 100 * u128::from(USD));
    assert_eq!(model, fee + adverse + volatility);
    assert_eq!(u128::from(quote.bid_half_spread), market);
}

#[test]
fn dynamic_spread_caps_fallbacks_and_fees() {
    // Above the maximum: suppressed by default, clamped on request.
    let small_max = DynamicSpreadConfig {
        max_half_spread: SpreadDistance::Atoms(20 * USD),
        ..dynamic_config()
    };
    assert_eq!(
        dynamic(small_max).price(&input(0, Some(1e-8))),
        Err(StrategyError::SpreadAboveMaximum)
    );
    let clamp = dynamic(DynamicSpreadConfig {
        cap: SpreadCapPolicy::Clamp,
        ..small_max
    })
    .price(&input(0, Some(1e-8)))
    .expect("clamped");
    assert_eq!(clamp.bid_half_spread, 20 * USD);
    assert!(components(&clamp).6);
    // Missing volatility: no quote, or the explicit fallback (never zero).
    let strategy = dynamic(dynamic_config());
    assert_eq!(
        strategy.price(&input(0, None)),
        Err(StrategyError::VolatilityUnavailable)
    );
    let fallback = dynamic(DynamicSpreadConfig {
        volatility_fallback: VolatilityFallback::VarianceRate(1e-8),
        ..dynamic_config()
    });
    assert_eq!(
        fallback.price(&input(0, None)).map(|q| q.bid_half_spread),
        strategy
            .price(&input(0, Some(1e-8)))
            .map(|q| q.bid_half_spread)
    );
    // Without a volatility component, no estimate is needed.
    let no_vol = dynamic(DynamicSpreadConfig {
        volatility_multiplier: 0.0,
        ..dynamic_config()
    });
    assert!(no_vol.price(&input(0, None)).is_ok());
    // A rebate never tightens the spread.
    let rebate = dynamic(DynamicSpreadConfig {
        fees: FeeAssumptions {
            maker: FeeRate::from_ppm(-20),
            taker: FeeRate::from_ppm(450),
        },
        ..dynamic_config()
    })
    .price(&input(0, Some(1e-8)))
    .expect("quote");
    assert_eq!(components(&rebate).1, 0);
    // Invalid configurations.
    let base = dynamic_config();
    for (config, error) in [
        (
            DynamicSpreadConfig {
                fees: FeeAssumptions {
                    maker: FeeRate::from_ppm(500),
                    taker: FeeRate::from_ppm(450),
                },
                ..base
            },
            StrategyConfigError::Fees,
        ),
        (
            DynamicSpreadConfig {
                max_half_spread: SpreadDistance::Atoms(USD),
                ..base
            },
            StrategyConfigError::SpreadBounds,
        ),
        (
            DynamicSpreadConfig {
                volatility_multiplier: f64::INFINITY,
                ..base
            },
            StrategyConfigError::VolatilityComponent,
        ),
        (
            DynamicSpreadConfig {
                volatility_horizon: Duration::ZERO,
                ..base
            },
            StrategyConfigError::VolatilityComponent,
        ),
        (
            DynamicSpreadConfig {
                volatility_fallback: VolatilityFallback::VarianceRate(0.0),
                ..base
            },
            StrategyConfigError::VolatilityFallback,
        ),
    ] {
        assert_eq!(DynamicSpread::new(config), Err(error));
    }
}

#[test]
fn dynamic_clamping_cannot_narrow_the_exact_configured_minimum() {
    let strategy = dynamic(DynamicSpreadConfig {
        min_half_spread: SpreadDistance::Atoms(20 * USD),
        max_half_spread: SpreadDistance::Relative(PartsPerMillion::new(1)),
        cap: SpreadCapPolicy::Clamp,
        volatility_multiplier: 0.0,
        ..dynamic_config()
    });
    assert_eq!(
        strategy.price(&input(0, None)),
        Err(StrategyError::SpreadAboveMaximum)
    );
}

fn avellaneda(config: AvellanedaStoikovConfig) -> AvellanedaStoikov {
    AvellanedaStoikov::new(
        config,
        Quantity::from_atoms(1_000),
        Quantity::from_atoms(2_000),
    )
    .expect("valid")
}

/// Independent reference with the standard library, in quote units.
fn reference(gamma: f64, kappa: f64, variance: f64, tau: f64, q: f64, size: f64) -> (f64, f64) {
    let s = 97_000.5_f64;
    let sigma2 = variance * s * s;
    let shift = q * gamma * sigma2 * tau;
    let half = gamma * sigma2 * tau * size / 2.0 + (gamma * size / kappa).ln_1p() / (gamma * size);
    (shift, half)
}

#[test]
fn avellaneda_stoikov_matches_an_independent_computation() {
    let mut rng = Rng(17);
    for _ in 0..2_000 {
        let gamma = 10_f64.powf(-4.0 + 4.0 * rng.below(1_000) as f64 / 1_000.0);
        let kappa = 10_f64.powf(-2.0 + 3.0 * rng.below(1_000) as f64 / 1_000.0);
        let variance = 10_f64.powf(-11.0 + 3.0 * rng.below(1_000) as f64 / 1_000.0);
        let q = rng.below(400_000) as i128 - 200_000;
        let config = AvellanedaStoikovConfig {
            risk_aversion: gamma,
            arrival_decay: kappa,
            max_shift: 1 << 50,
            max_half_spread: 1 << 50,
            ..as_config()
        };
        let strategy = avellaneda(config);
        let quote = strategy.price(&input(q, Some(variance))).expect("quote");
        let SpreadDetail::AvellanedaStoikov {
            shift_atoms,
            half_spread_atoms,
            horizon_seconds,
            ..
        } = quote.detail
        else {
            panic!("detail");
        };
        assert_eq!(horizon_seconds, 60.0);
        let (shift, bid_half) = reference(gamma, kappa, variance, 60.0, q as f64 / 1e6, 0.001);
        let (_, ask_half) = reference(gamma, kappa, variance, 60.0, 0.0, 0.002);
        let close = |a: f64, b: f64| (a - b).abs() <= 1e-9 * b.abs().max(1e-3);
        assert!(
            close(shift_atoms, shift * 1e6),
            "{shift_atoms} {}",
            shift * 1e6
        );
        assert!(close(half_spread_atoms.0, bid_half * 1e6));
        assert!(close(half_spread_atoms.1, ask_half * 1e6));
        // Rounding brackets and widens.
        assert_eq!(quote.shift.floor, shift_atoms.floor() as i128);
        assert_eq!(quote.shift.ceil, shift_atoms.ceil() as i128);
        assert_eq!(quote.bid_half_spread, half_spread_atoms.0.ceil() as u64);
        assert_eq!(quote.ask_half_spread, half_spread_atoms.1.ceil() as u64);
    }
}

#[test]
fn inventory_symmetry_holds_for_avellaneda_stoikov() {
    let strategy = avellaneda(as_config());
    for q in [1, 10, 1_000, 100_000, 3_000_000] {
        let long = strategy.price(&input(q, Some(1e-8))).expect("long");
        let short = strategy.price(&input(-q, Some(1e-8))).expect("short");
        assert!(long.shift.floor >= 0 && short.shift.ceil <= 0);
        assert_eq!(long.shift.floor, -short.shift.ceil);
        assert_eq!(long.shift.ceil, -short.shift.floor);
        assert_eq!(long.bid_half_spread, short.bid_half_spread);
    }
    let flat = strategy.price(&input(0, Some(1e-8))).expect("flat");
    assert_eq!((flat.shift.floor, flat.shift.ceil), (0, 0));
}

#[test]
fn the_spread_term_converges_as_risk_aversion_vanishes() {
    let kappa = 0.5;
    let limit = 1e6 / kappa;
    let mut previous = 0.0;
    for exponent in 1..=16 {
        let term = arrival_term_atoms(10_f64.powi(-exponent), kappa, 1_000_000);
        assert!(term >= previous && term <= limit, "{term}");
        // Deficit about γ (here x/2 = γ), down to the rounding of the result.
        assert!((limit - term) / limit <= 10_f64.powi(-exponent) + 4.0 * f64::EPSILON);
        previous = term;
    }
    // And the strategy stays finite for tiny gamma.
    let strategy = avellaneda(AvellanedaStoikovConfig {
        risk_aversion: 1e-300,
        ..as_config()
    });
    let quote = strategy
        .price(&input(1_000_000, Some(1e-8)))
        .expect("quote");
    assert_eq!(quote.bid_half_spread, 2 * USD);
    assert_eq!((quote.shift.floor, quote.shift.ceil), (0, 1));
}

#[test]
fn invalid_avellaneda_stoikov_parameters_are_refused() {
    let base = as_config();
    let cases = [
        (
            AvellanedaStoikovConfig {
                risk_aversion: 0.0,
                ..base
            },
            StrategyConfigError::RiskAversion,
        ),
        (
            AvellanedaStoikovConfig {
                risk_aversion: -1.0,
                ..base
            },
            StrategyConfigError::RiskAversion,
        ),
        (
            AvellanedaStoikovConfig {
                risk_aversion: f64::NAN,
                ..base
            },
            StrategyConfigError::RiskAversion,
        ),
        (
            AvellanedaStoikovConfig {
                risk_aversion: f64::INFINITY,
                ..base
            },
            StrategyConfigError::RiskAversion,
        ),
        (
            AvellanedaStoikovConfig {
                arrival_decay: 0.0,
                ..base
            },
            StrategyConfigError::ArrivalDecay,
        ),
        (
            AvellanedaStoikovConfig {
                arrival_decay: -0.5,
                ..base
            },
            StrategyConfigError::ArrivalDecay,
        ),
        (
            AvellanedaStoikovConfig {
                arrival_decay: f64::NAN,
                ..base
            },
            StrategyConfigError::ArrivalDecay,
        ),
        (
            AvellanedaStoikovConfig {
                horizon: AsHorizon::Rolling(Duration::ZERO),
                ..base
            },
            StrategyConfigError::Horizon,
        ),
        (
            AvellanedaStoikovConfig {
                horizon: AsHorizon::Rolling(Duration::from_secs(86_401)),
                ..base
            },
            StrategyConfigError::Horizon,
        ),
        (
            AvellanedaStoikovConfig {
                max_shift: 0,
                ..base
            },
            StrategyConfigError::ShiftBound,
        ),
        (
            AvellanedaStoikovConfig {
                max_half_spread: 0,
                ..base
            },
            StrategyConfigError::SpreadBounds,
        ),
        // 1/κ = 1,000 USD above a 500 USD maximum.
        (
            AvellanedaStoikovConfig {
                arrival_decay: 0.001,
                ..base
            },
            StrategyConfigError::SpreadTermExceedsMaximum,
        ),
        (
            AvellanedaStoikovConfig {
                volatility_fallback: VolatilityFallback::VarianceRate(f64::NAN),
                ..base
            },
            StrategyConfigError::VolatilityFallback,
        ),
    ];
    for (config, error) in cases {
        assert_eq!(
            AvellanedaStoikov::new(
                config,
                Quantity::from_atoms(1_000),
                Quantity::from_atoms(1_000)
            ),
            Err(error),
            "{config:?}"
        );
    }
    assert_eq!(
        AvellanedaStoikov::new(base, Quantity::from_atoms(0), Quantity::from_atoms(1)),
        Err(StrategyConfigError::QuoteSize)
    );
}

#[test]
fn extreme_volatility_is_suppressed_clamped_or_refused_never_propagated() {
    let strategy = avellaneda(as_config());
    assert_eq!(
        strategy.price(&input(0, Some(1e-3))),
        Err(StrategyError::SpreadAboveMaximum)
    );
    let clamp = avellaneda(AvellanedaStoikovConfig {
        cap: SpreadCapPolicy::Clamp,
        ..as_config()
    })
    .price(&input(1_000_000, Some(1e-3)))
    .expect("clamped");
    assert_eq!(clamp.bid_half_spread, 500 * USD);
    assert!(clamp.shift.bounded);
    assert_eq!(clamp.shift.ceil, 500 * USD as i128);
    // Non-finite model values are refused, never quoted.
    for variance in [f64::MAX, f64::INFINITY] {
        assert_eq!(
            strategy.price(&input(1, Some(variance))),
            Err(StrategyError::NumericalFailure)
        );
    }
    assert_eq!(
        strategy.price(&input(1, Some(f64::NAN))),
        Err(StrategyError::NumericalFailure)
    );
    assert_eq!(
        strategy.price(&input(0, None)),
        Err(StrategyError::VolatilityUnavailable)
    );
}

#[test]
fn the_finite_horizon_shrinks_to_the_arrival_term() {
    let end = MonotonicNanos::new(100 * SECOND);
    let strategy = avellaneda(AvellanedaStoikovConfig {
        horizon: AsHorizon::SessionEnd(end),
        ..as_config()
    });
    let at_time = |seconds: u64| StrategyInput {
        now: MonotonicNanos::new(seconds * SECOND),
        ..input(100_000, Some(1e-8))
    };
    let early = strategy.price(&at_time(40)).expect("early");
    let late = strategy.price(&at_time(90)).expect("late");
    let done = strategy.price(&at_time(100)).expect("end");
    let after = strategy.price(&at_time(200)).expect("after");
    assert!(early.shift.ceil > late.shift.ceil && late.shift.ceil > 0);
    assert_eq!((done.shift.floor, done.shift.ceil), (0, 0));
    assert_eq!(done, after);
    assert_eq!(
        done.bid_half_spread,
        strategy.arrival_term().0.ceil() as u64
    );
    // The rolling adaptation keeps a constant horizon.
    let rolling = avellaneda(as_config());
    assert_eq!(
        rolling.price(&at_time(40)).map(|q| q.shift),
        rolling.price(&at_time(4_000)).map(|q| q.shift)
    );
}

#[test]
fn enum_dispatch_equals_direct_calls() {
    let sizes = (Quantity::from_atoms(1_000), Quantity::from_atoms(2_000));
    for config in [
        fixed(SpreadDistance::Atoms(5 * USD), Some(skew())),
        mm_engine::pricing::strategy::StrategyConfig::DynamicSpread(dynamic_config()),
        mm_engine::pricing::strategy::StrategyConfig::AvellanedaStoikov(as_config()),
    ] {
        let strategy = Strategy::new(config, sizes.0, sizes.1).expect("valid");
        let direct: Box<dyn PricingModel> = match strategy {
            Strategy::FixedSpread(s) => Box::new(s),
            Strategy::DynamicSpread(s) => Box::new(s),
            Strategy::AvellanedaStoikov(s) => Box::new(s),
        };
        for q in [-300_000, 0, 7, 300_000] {
            let input = input(q, Some(2e-9));
            assert_eq!(strategy.price(&input), direct.price(&input));
            assert_eq!(strategy.kind(), direct.kind());
        }
    }
}
