mod pricing_support;
#[path = "pricing_support/inventory.rs"]
mod settings;
mod support;

use mm_domain::{CumulativeQuantity, Notional, QuantityRules, Side};
use mm_engine::inventory::{
    AnalyticsError, Directions, InventoryEngine, InventoryError, InventoryInput, InventoryPolicy,
    Regime, Utilization, pressure_ppm,
};
use mm_engine::pricing::quote::{CrossingPolicy, SuppressionReason};
use mm_engine::pricing::repricing::{
    CancelReason, Recommendation, ReplaceMode, ReplaceReason, WaitReason,
};
use mm_engine::pricing::strategy::{
    SpreadDetail, SpreadDistance, StrategyConfig, VolatilityFallback, arrival_term_atoms,
};
use mm_engine::pricing::{InventoryPricingEngine, PricingEngine};
use mm_engine::{AccountingStatus, ExecutionEvent, Exposure, Input, MonotonicNanos};
use pricing_support::{Market, USD, at, fixed, pricing_config, skew};
use settings::{config, position, quantity};
use support::{Harness, buy, sell};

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

#[test]
fn full_signed_range_and_zero_width_are_exact() {
    let mut cfg = config(InventoryPolicy::Nonlinear);
    cfg.target = position(i128::MIN);
    cfg.minimum_position = cfg.target;
    cfg.maximum_position = position(i128::MAX);
    cfg.neutral.sell = quantity(0);
    let mut engine = InventoryEngine::new(cfg).unwrap();
    let extremes = engine
        .evaluate_sample(sample(i128::MIN, u128::MAX, 0, 0), at(0))
        .state
        .unwrap();
    assert_eq!(extremes.projected.buy.atoms(), i128::MAX);
    assert_eq!(extremes.remaining.buy, 0);
    assert_eq!(
        extremes.projected_utilization.buy,
        Utilization::Ratio {
            distance: u128::MAX,
            width: u128::MAX
        }
    );
    assert_eq!(
        extremes.projected_utilization.sell,
        Utilization::ZeroWidthUnused
    );
    assert_eq!(extremes.projected_regime.buy, Regime::Critical);
    assert_eq!(
        engine
            .evaluate_sample(sample(i128::MAX, 1, 0, 0), at(1))
            .policy,
        Err(InventoryError::ProjectionOverflow)
    );
    assert_eq!(
        engine
            .evaluate_sample(sample(i128::MIN, 0, 1, 0), at(2))
            .policy,
        Err(InventoryError::ProjectionOverflow)
    );
    assert_eq!(
        engine
            .evaluate_sample(sample(i128::MIN, 0, 0, 0), at(1))
            .state,
        Err(InventoryError::ClockRegression)
    );
    engine.reset();
    assert!(
        engine
            .evaluate_sample(sample(i128::MIN, 0, 0, 0), at(0))
            .state
            .is_ok()
    );
}

#[test]
fn symmetric_limits_project_independently_and_pressure_is_monotone() {
    let cfg = config(InventoryPolicy::Nonlinear);
    let mut left = InventoryEngine::new(cfg).unwrap();
    let mut right = InventoryEngine::new(cfg).unwrap();
    for q in (0..=12_000).step_by(13) {
        let a = left.evaluate_sample(sample(q, 900, 600, 0), at(0));
        let b = right.evaluate_sample(sample(-q, 600, 900, 0), at(0));
        let x = a.state.unwrap();
        let y = b.state.unwrap();
        assert_eq!(x.projected.buy.atoms(), -y.projected.sell.atoms());
        assert_eq!(x.projected.sell.atoms(), -y.projected.buy.atoms());
        assert_eq!(x.remaining.buy, y.remaining.sell);
        assert_eq!(x.projected_regime.buy, y.projected_regime.sell);
        assert_eq!(
            a.policy.unwrap().pressure.buy,
            b.policy.unwrap().pressure.sell
        );
    }
    for curvature in [0, 250_000, 1_000_000] {
        let values = (0..=10_001).map(|d| pressure_ppm(d, 10_000, 100, curvature));
        assert!(values.is_sorted());
    }
    let flat = left.evaluate_sample(sample(0, 9_000, 9_000, 0), at(1));
    let state = flat.state.unwrap();
    assert_eq!(
        state.actual_regime,
        Directions {
            buy: Regime::Neutral,
            sell: Regime::Neutral
        }
    );
    assert_eq!(
        state.projected_regime,
        Directions {
            buy: Regime::Critical,
            sell: Regime::Critical
        }
    );
    let policy = flat.policy.unwrap();
    assert!(policy.limits.buy.cancel && policy.limits.sell.cancel);
}

#[test]
fn absolute_and_target_reduction_stops_reserve_all_existing_orders() {
    let mut cfg = config(InventoryPolicy::Unwind);
    cfg.target = position(-1_000);
    cfg.maximum_position = position(5_000);
    let mut engine = InventoryEngine::new(cfg).unwrap();
    let rules = QuantityRules::new(10, quantity(10)).unwrap();
    let report = engine.evaluate_sample(sample(2_000, 500, 1_900, 0), at(0));
    let policy = report.policy.unwrap();
    assert_eq!(policy.reducing_stop, Some(position(0)));
    assert!(policy.suggest_reduce_only.sell);
    assert_eq!(policy.size(Side::Sell, rules, 0), Some(quantity(100)));
    assert!(policy.size(Side::Buy, rules, 0).is_none());
    let overshoot = engine
        .evaluate_sample(sample(2_000, 500, 2_010, 0), at(1))
        .policy
        .unwrap();
    assert!(overshoot.limits.sell.cancel);
    assert_eq!(overshoot.size(Side::Sell, rules, 2_010), None);
    let flat = engine
        .evaluate_sample(sample(0, 4_000, 0, 0), at(2))
        .policy
        .unwrap();
    assert!(
        flat.size(Side::Sell, rules, 0).is_none(),
        "potential long cannot justify opening a short during unwind"
    );
}

#[test]
fn analytics_require_contiguous_fills_and_handle_flips() {
    let mut cfg = config(InventoryPolicy::Linear);
    cfg.analytics = true;
    let mut engine = InventoryEngine::new(cfg).unwrap();
    let samples = [
        (1, 0, 0),
        (3, 5_000, 1),
        (6, -2_000, 2),
        (10, -1_000, 3),
        (12, -1_000, 3),
    ];
    for (time, q, fills) in samples {
        engine.evaluate_sample(sample(q, 0, 0, fills), MonotonicNanos::new(time));
    }
    let metrics = engine.analytics().unwrap().metrics().unwrap();
    assert_eq!(metrics.absolute_atom_ns, 25_000);
    assert_eq!(metrics.peak_absolute_atoms, 5_000);
    assert_eq!(metrics.outside_neutral_ns, 9);
    assert_eq!(metrics.directional_age_ns, 6);
    assert_eq!(metrics.turnover_atoms, 13_000);
    assert_eq!(metrics.reduced_atoms, 6_000);
    assert_eq!(metrics.accumulated_atoms, 7_000);
    engine.evaluate_sample(sample(0, 0, 0, 5), MonotonicNanos::new(13));
    assert_eq!(
        engine.analytics().unwrap().metrics(),
        Err(AnalyticsError::MissingFillSamples)
    );
    engine.reset();
    engine.evaluate_sample(sample(0, 0, 0, 5), at(0));
    let mut restated = sample(10, 0, 0, 5);
    restated.restatements = 1;
    engine.evaluate_sample(restated, at(1));
    assert_eq!(
        engine.analytics().unwrap().metrics(),
        Err(AnalyticsError::Restatement)
    );
}

#[test]
fn amendment_remaining_size_uses_only_its_own_reservation() {
    let strategy = fixed(SpreadDistance::Atoms(20 * USD), None);
    let mut cfg = config(InventoryPolicy::Static);
    cfg.maximum_position = position(1_000);
    let mut pricing = pricing_config(strategy);
    pricing.repricing.replace_mode = ReplaceMode::Amend;
    let mut engine = InventoryPricingEngine::new(pricing, cfg).unwrap();
    let mut market = Market::new();
    market.top(100 * USD, 1, 110 * USD, 1, at(1));
    let mut trading = Harness::new();
    let order = trading.open(buy(100 * USD, 900), 1);
    trading.fill(1, order, Side::Buy, 100 * USD, 500).unwrap();
    let report = engine.evaluate(&market.book, &market.gate, &trading.state, at(1));
    let intent = report.pricing.decision.quotes.bid.intent().unwrap();
    assert_eq!(report.inventory.state.unwrap().remaining.buy, 100);
    assert_eq!(intent.quantity.atoms(), 500);
    let credit = report.amendment_credit.buy.unwrap();
    assert_eq!(credit.client_id, order);
    assert_eq!(credit.reserved.atoms(), 400);
    assert!(
        matches!(report.pricing.plan.bid, Recommendation::Amend { client_id, quantity: q, .. }
        if client_id == order && q.atoms() == 1_000)
    );
    let request = trading.cancel(order);
    let report = engine.evaluate(&market.book, &market.gate, &trading.state, at(2));
    assert_eq!(report.amendment_credit.buy, None);
    assert_eq!(report.inventory.state.unwrap().remaining.buy, 100);
    assert_eq!(
        report.pricing.plan.bid,
        Recommendation::Wait {
            client_id: order,
            reason: WaitReason::CancellationPending
        }
    );
    trading
        .event(ExecutionEvent::CancelConfirmed {
            client_id: order,
            request_id: Some(request),
            cumulative_filled: quantity(500),
        })
        .unwrap();
    let report = engine.evaluate(&market.book, &market.gate, &trading.state, at(3));
    assert!(
        matches!(report.pricing.plan.bid, Recommendation::Place { intent } if intent.quantity.atoms() == 500)
    );
}

#[test]
fn positional_breach_is_suppressed_before_quantity_tolerance() {
    let mut pricing = pricing_config(fixed(SpreadDistance::Atoms(20 * USD), None));
    pricing.repricing.replace_mode = ReplaceMode::Amend;
    pricing.repricing.quantity_tolerance = quantity(100);
    let mut market = Market::new();
    market.top(100 * USD, 1, 110 * USD, 1, at(1));
    let mut trading = Harness::new();
    let id = trading.open(buy(85 * USD, 1_000), 1);
    for (upper, breaches) in [(950, true), (999, true), (1_000, false)] {
        let mut cfg = config(InventoryPolicy::Static);
        cfg.maximum_position = position(upper);
        let report = InventoryPricingEngine::new(pricing, cfg).unwrap().evaluate(
            &market.book,
            &market.gate,
            &trading.state,
            at(1),
        );
        let state = report.inventory.state.unwrap();
        assert_eq!(state.projected.buy, position(1_000));
        assert_eq!(state.remaining.buy, 0);
        if breaches {
            assert_eq!(
                report.pricing.plan.bid,
                Recommendation::Cancel {
                    client_id: id,
                    reason: CancelReason::QuoteSuppressed(SuppressionReason::InventoryReduction),
                }
            );
        } else {
            assert!(
                matches!(report.pricing.plan.bid, Recommendation::Keep { client_id, .. } if client_id == id)
            );
        }
        assert_eq!(trading.order(id).reserved(), quantity(1_000));
    }
}

#[test]
fn quantity_tolerance_applies_inside_the_configured_order_maximum() {
    let mut cfg = config(InventoryPolicy::Static);
    cfg.quantity.base.buy = quantity(950);
    cfg.quantity.base.sell = quantity(950);
    cfg.quantity.maximum = quantity(950);
    let mut pricing = pricing_config(fixed(SpreadDistance::Atoms(20 * USD), None));
    pricing.repricing.replace_mode = ReplaceMode::Amend;
    pricing.repricing.quantity_tolerance = quantity(100);
    pricing.repricing.min_interval = std::time::Duration::from_secs(5);
    let mut market = Market::new();
    market.top(100 * USD, 1, 110 * USD, 1, at(1));
    let mut trading = Harness::new();
    let id = trading.open(buy(85 * USD, 1_000), 1);
    let mut engine = InventoryPricingEngine::new(pricing, cfg).unwrap();
    let report = engine.evaluate(&market.book, &market.gate, &trading.state, at(1));
    assert_eq!(
        report
            .pricing
            .decision
            .quotes
            .bid
            .intent()
            .unwrap()
            .quantity,
        quantity(950)
    );
    assert!(
        matches!(report.pricing.plan.bid, Recommendation::Amend { client_id, quantity: q, .. }
        if client_id == id && q == quantity(950)),
        "{:?}",
        report.pricing.plan.bid
    );

    cfg.quantity.maximum = quantity(1_000);
    let report = InventoryPricingEngine::new(pricing, cfg).unwrap().evaluate(
        &market.book,
        &market.gate,
        &trading.state,
        at(1),
    );
    assert!(
        matches!(report.pricing.plan.bid, Recommendation::Keep { client_id, .. } if client_id == id)
    );
}

#[test]
fn price_tolerance_cannot_keep_a_quote_inside_the_dynamic_minimum() {
    let mut strategy = pricing_support::dynamic_config();
    strategy.volatility_multiplier = 0.0;
    let mut pricing = pricing_config(StrategyConfig::DynamicSpread(strategy));
    pricing.repricing.risk_tolerance = USD;
    pricing.repricing.opportunity_tolerance = USD;
    let mut market = Market::new();
    market.top(100 * USD, 1, 110 * USD, 1, at(1));
    let mut trading = Harness::new();
    let id = trading.open(buy(100 * USD + 100_000, 2_000), 1);
    let report = InventoryPricingEngine::new(pricing, config(InventoryPolicy::Static))
        .unwrap()
        .evaluate(&market.book, &market.gate, &trading.state, at(1));
    assert!(
        matches!(report.pricing.plan.bid, Recommendation::Cancel { client_id, .. } if client_id == id),
        "{:?}",
        report.pricing.plan.bid
    );
}

#[test]
fn strict_capacity_precedes_cooldown_and_counts_pending_amendments() {
    let mut cfg = config(InventoryPolicy::Static);
    cfg.quantity.maximum = quantity(950);
    cfg.quantity.base = Directions {
        buy: quantity(950),
        sell: quantity(950),
    };
    let mut pricing = pricing_config(fixed(SpreadDistance::Atoms(20 * USD), None));
    pricing.repricing.min_interval = std::time::Duration::from_secs(5);
    pricing.repricing.quantity_tolerance = quantity(100);
    pricing.repricing.replace_mode = ReplaceMode::Amend;
    let mut market = Market::new();
    market.top(100 * USD, 1, 110 * USD, 1, at(1));
    let mut trading = Harness::new();
    let id = trading.open(buy(85 * USD, 950), 1);
    let mut engine = InventoryPricingEngine::new(pricing, cfg).unwrap();
    let report = engine.evaluate(&market.book, &market.gate, &trading.state, at(1));
    assert!(matches!(
        report.pricing.plan.bid,
        Recommendation::Keep { .. }
    ));
    let request_id = trading.amend(id, 85 * USD, 951);
    let report = engine.evaluate(&market.book, &market.gate, &trading.state, at(2));
    assert_eq!(report.amendment_credit.buy, None);
    assert_eq!(report.inventory.state.unwrap().outstanding.buy, 951);
    assert_eq!(
        report.pricing.plan.bid,
        Recommendation::Cancel {
            client_id: id,
            reason: CancelReason::BeforeReplacement(ReplaceReason::InventoryCapacity),
        }
    );
    trading
        .event(ExecutionEvent::AmendTimedOut {
            client_id: id,
            request_id,
        })
        .unwrap();
    let report = engine.evaluate(&market.book, &market.gate, &trading.state, at(3));
    assert_eq!(report.amendment_credit.buy, None);
    assert_eq!(report.inventory.state.unwrap().outstanding.buy, 951);
    assert!(
        matches!(report.pricing.plan.bid, Recommendation::Cancel { client_id, .. } if client_id == id)
    );
    assert!(!report.pricing.plan.ask.increases_exposure());
    trading.cancel(id);
    let report = engine.evaluate(&market.book, &market.gate, &trading.state, at(4));
    assert_eq!(report.inventory.state.unwrap().outstanding.buy, 951);
    assert!(matches!(
        report.pricing.plan.bid,
        Recommendation::Wait { .. }
    ));
}

#[test]
fn pending_marketability_is_canceled_before_waiting() {
    let mut pricing = pricing_config(fixed(SpreadDistance::Atoms(20 * USD), None));
    pricing.repricing.min_interval = std::time::Duration::from_secs(5);
    let mut engine = InventoryPricingEngine::new(pricing, config(InventoryPolicy::Static)).unwrap();
    let mut market = Market::new();
    market.top(100 * USD, 1, 115 * USD, 1, at(1));
    let mut trading = Harness::new();
    let id = trading.open(buy(85 * USD, 2_000), 1);
    assert!(matches!(
        engine
            .evaluate(&market.book, &market.gate, &trading.state, at(1))
            .pricing
            .plan
            .bid,
        Recommendation::Keep { .. }
    ));
    trading.amend(id, 110 * USD, 2_000);
    market.top(100 * USD, 1, 110 * USD, 1, at(2));
    let report = engine.evaluate(&market.book, &market.gate, &trading.state, at(2));
    assert_eq!(
        report.pricing.plan.bid,
        Recommendation::Cancel {
            client_id: id,
            reason: CancelReason::Marketable,
        }
    );
    market.reconnect();
    let report = engine.evaluate(&market.book, &market.gate, &trading.state, at(3));
    assert!(matches!(report.pricing.plan.bid, Recommendation::Cancel {
        client_id, reason: CancelReason::QuoteSuppressed(SuppressionReason::BookNotQuotable(_)),
    } if client_id == id));
}

#[test]
fn same_side_reservations_cannot_be_shared_across_recommendations() {
    let mut cfg = config(InventoryPolicy::Static);
    cfg.maximum_position = position(1_000);
    let mut pricing = pricing_config(fixed(SpreadDistance::Atoms(20 * USD), None));
    pricing.repricing.replace_mode = ReplaceMode::Amend;
    let mut engine = InventoryPricingEngine::new(pricing, cfg).unwrap();
    let mut market = Market::new();
    market.top(100 * USD, 1, 110 * USD, 1, at(1));
    let mut trading = Harness::new();
    let older = trading.open(buy(85 * USD, 750), 1);
    let newer = trading.open(buy(85 * USD, 250), 2);
    let report = engine.evaluate(&market.book, &market.gate, &trading.state, at(1));
    assert_eq!(report.amendment_credit.buy, None);
    assert_eq!(report.inventory.state.unwrap().remaining.buy, 0);
    assert!(
        matches!(report.pricing.plan.bid, Recommendation::Cancel { client_id, .. } if client_id == older)
    );
    trading.cancel(older);
    let report = engine.evaluate(&market.book, &market.gate, &trading.state, at(2));
    assert_eq!(report.amendment_credit.buy, None);
    assert!(matches!(
        report.pricing.plan.bid,
        Recommendation::Wait { .. } | Recommendation::Cancel { .. }
    ));
    trading.confirm_cancel(older, 0).unwrap();
    let report = engine.evaluate(&market.book, &market.gate, &trading.state, at(4));
    let credit = report.amendment_credit.buy.unwrap();
    assert_eq!(credit.client_id, newer);
    assert_eq!(credit.reserved, quantity(250));
    let Recommendation::Amend {
        client_id,
        price,
        quantity: total,
        intent,
        ..
    } = report.pricing.plan.bid
    else {
        panic!("{:?}", report.pricing.plan.bid);
    };
    assert_eq!(client_id, newer);
    assert_eq!(total, intent.quantity);
    trading.amend(client_id, price.atoms(), total.atoms());
    assert_eq!(
        support::assert_exposure_matches_scan(&trading.state).0,
        1_000
    );
    let report = engine.evaluate(&market.book, &market.gate, &trading.state, at(5));
    assert_eq!(report.amendment_credit.buy, None);
    assert!(!report.pricing.plan.bid.increases_exposure());
}

#[test]
fn strict_unwind_budget_uses_same_side_reservations_and_floors_lots() {
    let rules = QuantityRules::new(10, quantity(10)).unwrap();
    for policy in [
        InventoryPolicy::Linear,
        InventoryPolicy::Nonlinear,
        InventoryPolicy::Unwind,
    ] {
        for sign in [-1, 1] {
            for target in [-500, 0, 500] {
                let mut cfg = config(policy);
                cfg.target = position(sign * target);
                cfg.minimum_position = position(-2_000);
                cfg.maximum_position = position(2_000);
                let mut engine = InventoryEngine::new(cfg).unwrap();
                let (reducing, worsening) = if sign > 0 {
                    (Side::Sell, Side::Buy)
                } else {
                    (Side::Buy, Side::Sell)
                };
                let held = 1_600 - target.max(0) - 17;
                let limits = |q, reducing_atoms: i128| {
                    if sign > 0 {
                        sample(q, 900, reducing_atoms as u128, 0)
                    } else {
                        sample(q, reducing_atoms as u128, 900, 0)
                    }
                };
                let sizing = engine
                    .evaluate_sample(limits(sign * 1_600, held), at(1))
                    .policy
                    .unwrap();
                assert!(sizing.suggest_reduce_only.get(reducing));
                assert!(sizing.limits.get(worsening).cancel);
                assert_eq!(sizing.reducing_stop, Some(position(sign * target.max(0))));
                assert_eq!(sizing.size(reducing, rules, 0), Some(quantity(10)));
                let filled = engine
                    .evaluate_sample(limits(sign * 1_583, held), at(2))
                    .policy
                    .unwrap();
                assert_eq!(filled.size(reducing, rules, 0), None);
                let excess = engine
                    .evaluate_sample(limits(sign * 1_582, held), at(3))
                    .policy
                    .unwrap();
                assert!(excess.limits.get(reducing).cancel);
            }
        }
    }
}

#[test]
fn safety_cancels_are_single_per_side_and_remain_available_without_market() {
    let strategy = fixed(SpreadDistance::Atoms(20 * USD), None);
    let mut engine =
        InventoryPricingEngine::new(pricing_config(strategy), config(InventoryPolicy::Unwind))
            .unwrap();
    let mut trading = Harness::new();
    let a = trading.open(buy(100 * USD, 4_000), 1);
    let b = trading.open(buy(100 * USD, 4_000), 2);
    let c = trading.place(buy(100 * USD, 4_000));
    let market = Market::new();
    for id in [a, b, c] {
        let report = engine.evaluate(&market.book, &market.gate, &trading.state, at(1));
        assert_eq!(report.inventory.state.unwrap().outstanding.buy, 12_000);
        assert!(
            matches!(report.pricing.plan.bid, Recommendation::Cancel { client_id, reason: CancelReason::QuoteSuppressed(_) } if client_id == id)
        );
        trading.cancel(id);
    }
    let report = engine.evaluate(&market.book, &market.gate, &trading.state, at(1));
    assert_eq!(
        report.pricing.plan.bid,
        Recommendation::Wait {
            client_id: a,
            reason: WaitReason::CancellationPending
        }
    );
    assert_eq!(report.inventory.state.unwrap().outstanding.buy, 12_000);
}

#[test]
fn sequential_replacement_waits_for_confirmed_cancellation() {
    let mut engine = InventoryPricingEngine::new(
        pricing_config(fixed(SpreadDistance::Atoms(20 * USD), None)),
        config(InventoryPolicy::Static),
    )
    .unwrap();
    let mut market = Market::new();
    market.top(100 * USD, 1, 110 * USD, 1, at(1));
    let mut trading = Harness::new();
    let id = trading.open(buy(99 * USD, 2_000), 1);
    let report = engine.evaluate(&market.book, &market.gate, &trading.state, at(1));
    assert!(matches!(
        report.pricing.plan.bid,
        Recommendation::Cancel {
            reason: CancelReason::BeforeReplacement(_),
            ..
        }
    ));
    trading.cancel(id);
    let report = engine.evaluate(&market.book, &market.gate, &trading.state, at(2));
    assert!(matches!(
        report.pricing.plan.bid,
        Recommendation::Wait { .. }
    ));
    trading.confirm_cancel(id, 0).unwrap();
    let report = engine.evaluate(&market.book, &market.gate, &trading.state, at(3));
    assert!(matches!(
        report.pricing.plan.bid,
        Recommendation::Place { .. }
    ));
}

#[test]
fn centralized_shift_replaces_native_inventory_and_uses_final_normalized_q() {
    let mut strategy = pricing_support::as_config();
    strategy.risk_aversion = 0.8;
    strategy.arrival_decay = 0.1;
    strategy.volatility_fallback = VolatilityFallback::VarianceRate(1e-10);
    let pricing = pricing_config(StrategyConfig::AvellanedaStoikov(strategy));
    let mut engine = InventoryPricingEngine::new(pricing, config(InventoryPolicy::Linear)).unwrap();
    let mut market = Market::new();
    market.top(99_990 * USD, 1, 100_010 * USD, 1, at(1));
    let mut trading = Harness::new();
    let id = trading.open(buy(100_000 * USD, 5_000), 1);
    trading
        .fill(1, id, Side::Buy, 100_000 * USD, 5_000)
        .unwrap();
    let report = engine.evaluate(&market.book, &market.gate, &trading.state, at(1));
    let model = report.pricing.decision.strategic.unwrap();
    let policy = report.inventory.policy.unwrap();
    assert_eq!(model.shift.ceil, policy.price.ceil_atoms);
    assert_eq!(model.shift.floor, policy.price.floor_atoms);
    let SpreadDetail::AvellanedaStoikov {
        half_spread_atoms,
        shift_atoms,
        price_variance_rate,
        horizon_seconds,
        ..
    } = model.detail
    else {
        panic!("wrong model")
    };
    assert_eq!(shift_atoms, 0.0);
    for (side, actual) in [
        (Side::Buy, half_spread_atoms.0),
        (Side::Sell, half_spread_atoms.1),
    ] {
        let quote = report.pricing.decision.quotes.side(side).intent().unwrap();
        assert!(pricing.constraints.is_valid(quote.price, quote.quantity));
        assert_ne!(quote.quantity, quantity(2_000));
        let size = quote.quantity.atoms();
        let expected =
            strategy.risk_aversion * price_variance_rate * horizon_seconds * (size as f64 / 1e6)
                / 2.0
                * 1e6
                + arrival_term_atoms(strategy.risk_aversion, strategy.arrival_decay, size);
        assert_eq!(actual.to_bits(), expected.to_bits());
        assert_eq!(
            quote.provenance.config_digest,
            report.combined_config_digest
        );
    }
}

#[test]
fn static_quotes_match_legacy_and_active_minimum_notional_is_rechecked() {
    let mut cfg = config(InventoryPolicy::Static);
    cfg.quantity.base = Directions {
        buy: quantity(1_000),
        sell: quantity(1_000),
    };
    let mut pricing = pricing_config(fixed(SpreadDistance::Atoms(5 * USD), Some(skew())));
    pricing.crossing = CrossingPolicy::Suppress;
    let legacy = PricingEngine::new(pricing).unwrap();
    let mut market = Market::new();
    market.top(100 * USD, 1, 110 * USD, 1, at(1));
    let trading = Harness::new();
    let mut engine = InventoryPricingEngine::new(pricing, cfg).unwrap();
    let old = legacy.quote(&market.book, &market.gate, &trading.state, at(1));
    let new = engine.evaluate(&market.book, &market.gate, &trading.state, at(1));
    assert_eq!(old.raw, new.pricing.decision.raw);
    for side in [Side::Buy, Side::Sell] {
        let old = old.quotes.side(side).intent().unwrap();
        let new = new.pricing.decision.quotes.side(side).intent().unwrap();
        assert_eq!((old.price, old.quantity), (new.price, new.quantity));
    }
    pricing.constraints.min_notional = Notional::from_atoms(50 * i128::from(USD) * 1_000);
    let mut limited = Harness::new();
    let id = limited.open(sell(100 * USD, 9_990), 1);
    limited.fill(1, id, Side::Sell, 100 * USD, 9_990).unwrap();
    let mut engine = InventoryPricingEngine::new(pricing, cfg).unwrap();
    let report = engine.evaluate(&market.book, &market.gate, &limited.state, at(1));
    assert_eq!(
        report.pricing.decision.quotes.ask.suppression(),
        Some(SuppressionReason::BelowMinimumNotional)
    );
    limited.run(Input::BeginRecovery).unwrap();
    let report = engine.evaluate(&market.book, &market.gate, &limited.state, at(2));
    assert!(matches!(
        report.inventory.policy,
        Err(InventoryError::TradingBlocked(_))
    ));
    assert!(report.pricing.decision.quotes.bid.intent().is_none());
}
