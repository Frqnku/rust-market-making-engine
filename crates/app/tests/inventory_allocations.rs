//! Single test binary so no other test thread affects allocation counts.

#[path = "../../engine/tests/pricing_support/mod.rs"]
mod pricing_support;
#[path = "../../engine/tests/pricing_support/inventory.rs"]
mod settings;

use mm_domain::{
    BookLevel, CurrencyId, ExchangeOrderId, ExecutionId, Fee, OrderParams, SessionId, Side,
    UnixMillis, ValidatedBookSnapshot,
};
use mm_engine::inventory::{InventoryEngine, InventoryPolicy};
use mm_engine::pricing::InventoryPricingEngine;
use mm_engine::pricing::repricing::{Recommendation, ReplaceMode, ReplaceReason};
use mm_engine::pricing::strategy::{StrategyConfig, VolatilityFallback};
use mm_engine::pricing::volatility::ObservationOutcome;
use mm_engine::{
    ExecutionEvent, ExecutionMode, Fill, Input, MarketDataUpdate, MonotonicNanos, OrderRef,
    Outcome, TradingConfig, TradingState,
};
use pricing_support::{Market, USD, as_config, instrument, price, pricing_config, qty};
use settings::{config, position};
use std::hint::black_box;
use std::num::NonZeroU64;

#[global_allocator]
static ALLOCATOR: dhat::Alloc = dhat::Alloc;

#[test]
fn the_inventory_and_pricing_path_allocates_nothing_after_activation() {
    let _profiler = dhat::Profiler::builder().testing().build();
    let mut cfg = config(InventoryPolicy::Nonlinear);
    cfg.analytics = true;
    cfg.maximum_position = position(100_000);
    cfg.minimum_position = position(-90_000);
    let mut strategy = as_config();
    strategy.volatility_fallback = VolatilityFallback::VarianceRate(1e-10);
    let mut engine = InventoryPricingEngine::new(
        pricing_config(StrategyConfig::AvellanedaStoikov(strategy)),
        cfg,
    )
    .unwrap();
    let mut standalone = InventoryEngine::new(cfg).unwrap();
    let currency = CurrencyId::new(1).unwrap();
    let mut trading = TradingState::new(TradingConfig {
        mode: ExecutionMode::Simulation,
        ..TradingConfig::new(instrument(), SessionId::new(6).unwrap(), currency)
    })
    .unwrap();
    let mut market = Market::new();
    let mut correction_cfg = config(InventoryPolicy::Static);
    correction_cfg.quantity.base.buy = qty(950);
    correction_cfg.quantity.base.sell = qty(950);
    correction_cfg.quantity.maximum = qty(950);
    let mut correction_pricing = pricing_config(StrategyConfig::AvellanedaStoikov(strategy));
    correction_pricing.repricing.replace_mode = ReplaceMode::Amend;
    correction_pricing.repricing.quantity_tolerance = qty(100);
    let mut correction = InventoryPricingEngine::new(correction_pricing, correction_cfg).unwrap();
    let mut correction_trading = TradingState::new(TradingConfig {
        mode: ExecutionMode::Simulation,
        ..TradingConfig::new(instrument(), SessionId::new(7).unwrap(), currency)
    })
    .unwrap();
    let Outcome::Placed { client_id, .. } = correction_trading
        .process(&Input::Place(OrderParams {
            side: Side::Buy,
            price: price(100_000 * USD),
            quantity: qty(1_000),
        }))
        .unwrap()
    else {
        unreachable!()
    };
    correction_trading
        .process(&Input::Execution(ExecutionEvent::Acknowledged {
            client_id,
            exchange_id: ExchangeOrderId::new(1),
        }))
        .unwrap();
    let level = |atoms| BookLevel {
        price: price(atoms),
        quantity: qty(50_000),
        order_count: 1,
    };
    let mut update = MarketDataUpdate {
        generation: NonZeroU64::MIN,
        sequence: NonZeroU64::MIN,
        received_at: MonotonicNanos::new(0),
        snapshot: ValidatedBookSnapshot::new(
            instrument(),
            UnixMillis::new(1),
            vec![level(99_990 * USD)],
            vec![level(100_010 * USD)],
        )
        .unwrap(),
    };

    let before = dhat::HeapStats::get();
    let mut updated = 0;
    let mut duplicate = 0;
    for i in 1..=4_000_u64 {
        let side = if i % 200 < 100 { Side::Buy } else { Side::Sell };
        let params = OrderParams {
            side,
            price: price(100_000 * USD),
            quantity: qty(1_000),
        };
        let Outcome::Placed { client_id, .. } = trading.process(&Input::Place(params)).unwrap()
        else {
            unreachable!()
        };
        trading
            .process(&Input::Execution(ExecutionEvent::Acknowledged {
                client_id,
                exchange_id: ExchangeOrderId::new(i),
            }))
            .unwrap();
        let now = MonotonicNanos::new(i * 5_000_000);
        black_box(standalone.evaluate(&trading, now));
        black_box(engine.observe_inventory(&trading, now));

        trading
            .process(&Input::Execution(ExecutionEvent::Fill(Fill {
                execution_id: ExecutionId::new(u128::from(i)),
                order: OrderRef::client(client_id),
                side,
                price: params.price,
                quantity: qty(900),
                fee: Fee::ZERO,
                fee_currency: currency,
            })))
            .unwrap();
        update.sequence = NonZeroU64::new(i).unwrap();
        update.received_at = now;
        market.book.apply(&update, &market.gate).unwrap();
        let strict =
            black_box(correction.evaluate(&market.book, &market.gate, &correction_trading, now));
        assert!(matches!(
            strict.pricing.plan.bid,
            Recommendation::Amend {
                reason: ReplaceReason::InventoryCapacity,
                ..
            }
        ));
        let accepted = black_box(engine.evaluate(&market.book, &market.gate, &trading, now));
        updated += u64::from(matches!(
            accepted.pricing.observation,
            Some(ObservationOutcome::Updated { .. })
        ));

        trading.process(&Input::Cancel { client_id }).unwrap();
        let rejected = black_box(engine.evaluate(&market.book, &market.gate, &trading, now));
        duplicate += u64::from(rejected.pricing.observation == Some(ObservationOutcome::Duplicate));
        trading
            .process(&Input::Execution(ExecutionEvent::CancelConfirmed {
                client_id,
                request_id: None,
                cumulative_filled: qty(900),
            }))
            .unwrap();
        black_box(engine.observe_inventory(&trading, now));
        black_box(standalone.evaluate(&trading, now));
    }
    let stale = black_box(engine.evaluate(
        &market.book,
        &market.gate,
        &trading,
        MonotonicNanos::new(50_000_000_000),
    ));
    let after = dhat::HeapStats::get();
    let blocks = after.total_blocks - before.total_blocks;
    let bytes = after.total_bytes - before.total_bytes;
    println!(
        "inventory: {updated} accepted returns, {duplicate} duplicates, 4000 strict corrections, plus anchor and stale decisions: {blocks} blocks, {bytes} bytes"
    );
    println!(
        "inline state: InventoryEngine {} B, InventoryPricingEngine {} B, InventoryPricingReport {} B",
        std::mem::size_of_val(&standalone),
        std::mem::size_of_val(&engine),
        std::mem::size_of_val(&stale)
    );
    assert_eq!((blocks, bytes), (0, 0));
    assert_eq!((updated, duplicate), (3_999, 4_000));
    assert!(stale.pricing.decision.features.is_none());
    assert!(engine.inventory().analytics().unwrap().metrics().is_ok());
}
