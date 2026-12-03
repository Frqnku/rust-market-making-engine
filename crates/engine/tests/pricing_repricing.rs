//! Lot 05: repricing recommendations against live Lot 04 orders.
//!
//! Book 97,000 / 97,001, fixed half-spread 5 USD: desired bid 96,995, ask
//! 97,006 (0.001 BTC each). Risk tolerance 0, opportunity tolerance 2 USD,
//! minimum interval 2 s, maximum age 60 s.

mod pricing_support;

use mm_domain::{ClientOrderId, ExchangeOrderId, OrderParams, Side};
use mm_engine::pricing::PricingEngine;
use mm_engine::pricing::quote::SuppressionReason;
use mm_engine::pricing::repricing::{
    CancelReason, KeepReason, Recommendation, ReplaceMode, ReplaceReason, RepricingPlan, WaitReason,
};
use mm_engine::pricing::strategy::SpreadDistance;
use mm_engine::{
    AuthorizationDenied, ExecutionEvent, ExecutionMode, Input, NonQuotableReason, Outcome,
    PlacementBlock, TradingConfig, TradingState,
};
use pricing_support::*;

struct Desk {
    market: Market,
    trading: TradingState,
    pricing: PricingEngine,
    exchange: u64,
}

impl Desk {
    fn with(mode: ExecutionMode, replace_mode: ReplaceMode) -> Self {
        let mut config = pricing_config(fixed(SpreadDistance::Atoms(5 * USD), None));
        config.repricing.replace_mode = replace_mode;
        let mut market = Market::new();
        market.top(97_000 * USD, 1, 97_001 * USD, 1, at(1));
        Self {
            market,
            trading: TradingState::new(TradingConfig {
                mode,
                ..TradingConfig::new(
                    instrument(),
                    mm_domain::SessionId::new(11).expect("nonzero"),
                    mm_domain::CurrencyId::new(1).expect("nonzero"),
                )
            })
            .expect("valid"),
            pricing: PricingEngine::new(config).expect("valid"),
            exchange: 0,
        }
    }

    fn new() -> Self {
        Self::with(ExecutionMode::Simulation, ReplaceMode::CancelReplace)
    }

    fn plan(&mut self, now: u64) -> RepricingPlan {
        let before = self.trading.clone();
        let report =
            self.pricing
                .evaluate(&self.market.book, &self.market.gate, &self.trading, at(now));
        assert_eq!(
            before, self.trading,
            "pricing never changes the trading state"
        );
        report.plan
    }

    fn place(&mut self, side: Side, dollars: u64, quantity: u64) -> ClientOrderId {
        match self.trading.process(&Input::Place(OrderParams {
            side,
            price: price(dollars * USD),
            quantity: qty(quantity),
        })) {
            Ok(Outcome::Placed { client_id, .. }) => client_id,
            other => panic!("{other:?}"),
        }
    }

    fn ack(&mut self, client_id: ClientOrderId) {
        self.exchange += 1;
        self.trading
            .process(&Input::Execution(ExecutionEvent::Acknowledged {
                client_id,
                exchange_id: ExchangeOrderId::new(self.exchange),
            }))
            .expect("acknowledged");
    }

    fn open(&mut self, side: Side, dollars: u64, quantity: u64) -> ClientOrderId {
        let id = self.place(side, dollars, quantity);
        self.ack(id);
        id
    }

    /// The desired quotes placed and acknowledged.
    fn quoted(&mut self) -> (ClientOrderId, ClientOrderId) {
        (
            self.open(Side::Buy, 96_995, 1_000),
            self.open(Side::Sell, 97_006, 1_000),
        )
    }
}

fn keep(client_id: ClientOrderId) -> Recommendation {
    Recommendation::Keep {
        client_id,
        reason: KeepReason::WithinTolerance,
    }
}

#[test]
fn place_when_empty_then_keep_without_material_change() {
    let mut desk = Desk::new();
    let plan = desk.plan(1);
    let Recommendation::Place { intent } = plan.bid else {
        panic!("{plan:?}");
    };
    assert_eq!(
        (intent.price.atoms(), intent.quantity.atoms()),
        (96_995 * USD, 1_000)
    );
    assert!(
        matches!(plan.ask, Recommendation::Place { intent } if intent.price.atoms() == 97_006 * USD)
    );
    let (bid, ask) = desk.quoted();
    let plan = desk.plan(2);
    assert_eq!((plan.bid, plan.ask), (keep(bid), keep(ask)));
}

#[test]
fn risk_moves_reprice_now_and_opportunity_moves_wait_for_the_interval() {
    let mut desk = Desk::new();
    let (bid, ask) = desk.quoted();
    assert_eq!(desk.plan(1).bid, keep(bid));
    // The market rises 3 USD: desired 96,998 / 97,009.
    desk.market.top(97_003 * USD, 1, 97_004 * USD, 1, at(2));
    let plan = desk.plan(2);
    // The ask is now 3 USD more aggressive than desired: immediate.
    assert!(matches!(
        plan.ask,
        Recommendation::CancelReplace { client_id, reason: ReplaceReason::TooAggressive, intent }
            if client_id == ask && intent.price.atoms() == 97_009 * USD
    ));
    // The bid is 3 USD too passive: throttled until 2 s after first seen (1 s).
    assert_eq!(
        plan.bid,
        Recommendation::Keep {
            client_id: bid,
            reason: KeepReason::Throttled { until: at(3) }
        }
    );
    desk.market.top(97_003 * USD, 1, 97_004 * USD, 1, at(3));
    assert!(matches!(
        desk.plan(3).bid,
        Recommendation::CancelReplace { client_id, reason: ReplaceReason::TooPassive, .. } if client_id == bid
    ));
}

#[test]
fn the_hysteresis_band_is_asymmetric() {
    let mut desk = Desk::new();
    let (bid, ask) = desk.quoted();
    desk.plan(1);
    // Up 1 USD at 10 s: the bid is 1 USD too passive (inside the 2 USD
    // band), the ask 1 USD too aggressive (beyond the 0 risk tolerance).
    desk.market.top(97_001 * USD, 1, 97_002 * USD, 1, at(10));
    let plan = desk.plan(10);
    assert_eq!(plan.bid, keep(bid));
    assert!(matches!(
        plan.ask,
        Recommendation::CancelReplace {
            reason: ReplaceReason::TooAggressive,
            ..
        }
    ));
    // Down 1 USD from the original: now the bid is too aggressive.
    desk.market.top(96_999 * USD, 1, 97_000 * USD, 1, at(11));
    let plan = desk.plan(11);
    assert!(matches!(
        plan.bid,
        Recommendation::CancelReplace {
            reason: ReplaceReason::TooAggressive,
            ..
        }
    ));
    assert_eq!(plan.ask, keep(ask));
}

#[test]
fn size_differences_follow_the_same_risk_and_opportunity_split() {
    let mut desk = Desk::new();
    let bid = desk.open(Side::Buy, 96_995, 2_000);
    let ask = desk.open(Side::Sell, 97_006, 1_000);
    desk.trading
        .process(&Input::Execution(ExecutionEvent::Fill(mm_engine::Fill {
            execution_id: mm_domain::ExecutionId::new(1),
            order: mm_engine::OrderRef::client(ask),
            side: Side::Sell,
            price: price(97_006 * USD),
            quantity: qty(600),
            fee: mm_domain::Fee::ZERO,
            fee_currency: mm_domain::CurrencyId::new(1).expect("nonzero"),
        })))
        .expect("fill");
    let plan = desk.plan(1);
    assert!(
        matches!(plan.bid, Recommendation::CancelReplace { client_id, reason: ReplaceReason::ExcessSize, .. } if client_id == bid)
    );
    // 400 resting for 1,000 desired: opportunity, throttled.
    assert!(matches!(
        plan.ask,
        Recommendation::Keep {
            reason: KeepReason::Throttled { .. },
            ..
        }
    ));
    assert!(matches!(
        desk.plan(3).ask,
        Recommendation::CancelReplace {
            reason: ReplaceReason::InsufficientSize,
            ..
        }
    ));
}

#[test]
fn amend_mode_amends_when_lot_04_would_accept_it() {
    let mut desk = Desk::with(ExecutionMode::Simulation, ReplaceMode::Amend);
    let (bid, _) = desk.quoted();
    desk.market.top(96_998 * USD, 1, 96_999 * USD, 1, at(2));
    // Desired bid 96,993: the order (96,995) is too aggressive.
    let plan = desk.plan(2);
    let Recommendation::Amend {
        client_id,
        price: p,
        quantity,
        reason,
        ..
    } = plan.bid
    else {
        panic!("{plan:?}");
    };
    assert_eq!(
        (client_id, p.atoms(), quantity.atoms(), reason),
        (bid, 96_993 * USD, 1_000, ReplaceReason::TooAggressive)
    );
    // The recommended amendment is accepted by Lot 04 as is.
    assert!(matches!(
        desk.trading.process(&Input::Amend {
            client_id,
            price: p,
            quantity
        }),
        Ok(Outcome::AmendRequested { .. })
    ));
}

#[test]
fn pending_and_uncertain_outcomes_wait() {
    let mut desk = Desk::new();
    // Placement not acknowledged.
    let bid = desk.place(Side::Buy, 96_990, 1_000);
    assert_eq!(
        desk.plan(1).bid,
        Recommendation::Wait {
            client_id: bid,
            reason: WaitReason::NotAcknowledged
        }
    );
    // Placement outcome unknown.
    desk.trading
        .process(&Input::Execution(ExecutionEvent::PlacementTimedOut {
            client_id: bid,
        }))
        .expect("timeout");
    assert_eq!(
        desk.plan(2).bid,
        Recommendation::Wait {
            client_id: bid,
            reason: WaitReason::UncertainOutcome
        }
    );
    // Amendment outstanding, then uncertain.
    let mut desk = Desk::new();
    let (_, ask) = desk.quoted();
    let request_id = match desk.trading.process(&Input::Amend {
        client_id: ask,
        price: price(97_010 * USD),
        quantity: qty(1_000),
    }) {
        Ok(Outcome::AmendRequested { request_id }) => request_id,
        other => panic!("{other:?}"),
    };
    assert_eq!(
        desk.plan(1).ask,
        Recommendation::Wait {
            client_id: ask,
            reason: WaitReason::AmendmentPending
        }
    );
    desk.trading
        .process(&Input::Execution(ExecutionEvent::AmendTimedOut {
            client_id: ask,
            request_id,
        }))
        .expect("timeout");
    assert_eq!(
        desk.plan(2).ask,
        Recommendation::Wait {
            client_id: ask,
            reason: WaitReason::UncertainOutcome
        }
    );
    // An outstanding cancellation: never stack a new order on it.
    let mut desk = Desk::new();
    let (bid, _) = desk.quoted();
    desk.trading
        .process(&Input::Cancel { client_id: bid })
        .expect("cancel");
    assert_eq!(
        desk.plan(1).bid,
        Recommendation::Wait {
            client_id: bid,
            reason: WaitReason::CancellationPending
        }
    );
}

#[test]
fn invalid_or_stale_quotes_are_canceled_immediately_whatever_the_throttle() {
    let mut desk = Desk::new();
    let (bid, ask) = desk.quoted();
    desk.plan(1);
    // Stale book at 11 s (10 s freshness): cancel both, at once.
    let stale = SuppressionReason::BookNotQuotable(Some(NonQuotableReason::Stale));
    let plan = desk.plan(11);
    assert_eq!(
        plan.bid,
        Recommendation::Cancel {
            client_id: bid,
            reason: CancelReason::QuoteSuppressed(stale)
        }
    );
    assert_eq!(
        plan.ask,
        Recommendation::Cancel {
            client_id: ask,
            reason: CancelReason::QuoteSuppressed(stale)
        }
    );
    // Generation revoked: cancel, even orders whose outcome is uncertain.
    let mut desk = Desk::new();
    let bid = desk.place(Side::Buy, 96_995, 1_000);
    desk.trading
        .process(&Input::Execution(ExecutionEvent::PlacementTimedOut {
            client_id: bid,
        }))
        .expect("timeout");
    desk.market.gate.revoke();
    let plan = desk.plan(1);
    assert_eq!(
        plan.bid,
        Recommendation::Cancel {
            client_id: bid,
            reason: CancelReason::QuoteSuppressed(SuppressionReason::BookNotQuotable(Some(
                NonQuotableReason::GateRevoked
            )))
        }
    );
    assert_eq!(
        plan.ask,
        Recommendation::Suppress {
            reason: SuppressionReason::BookNotQuotable(Some(NonQuotableReason::GateRevoked))
        }
    );
    // The recommended cancellation is accepted by Lot 04.
    assert!(matches!(
        desk.trading.process(&Input::Cancel { client_id: bid }),
        Ok(Outcome::CancelRequested { .. })
    ));
    // Volatility missing for a volatility strategy: cancel, never zero.
    let mut config = pricing_config(
        mm_engine::pricing::strategy::StrategyConfig::AvellanedaStoikov(as_config()),
    );
    config.repricing = repricing_config();
    let mut desk = Desk::new();
    desk.pricing = PricingEngine::new(config).expect("valid");
    let (bid, _) = desk.quoted();
    assert_eq!(
        desk.plan(1).bid,
        Recommendation::Cancel {
            client_id: bid,
            reason: CancelReason::QuoteSuppressed(SuppressionReason::VolatilityUnavailable)
        }
    );
}

#[test]
fn excess_marketable_and_old_orders() {
    let mut desk = Desk::new();
    let first = desk.open(Side::Buy, 96_995, 1_000);
    let second = desk.open(Side::Buy, 96_995, 1_000);
    assert_eq!(
        desk.plan(1).bid,
        Recommendation::Cancel {
            client_id: first,
            reason: CancelReason::ExcessOrder
        }
    );
    desk.trading
        .process(&Input::Cancel { client_id: first })
        .expect("cancel");
    assert_eq!(desk.plan(1).bid, keep(second));
    // A resting bid the market moved through.
    let mut desk = Desk::new();
    let bid = desk.open(Side::Buy, 97_000, 1_000);
    desk.market.top(96_990 * USD, 1, 96_998 * USD, 1, at(2));
    assert_eq!(
        desk.plan(2).bid,
        Recommendation::Cancel {
            client_id: bid,
            reason: CancelReason::Marketable
        }
    );
    // Parameters older than 60 s are refreshed (the book stays fresh).
    let mut desk = Desk::new();
    let (bid, _) = desk.quoted();
    for t in (1..=61).step_by(5) {
        desk.market.top(97_000 * USD, 1, 97_001 * USD, 1, at(t));
        let plan = desk.plan(t);
        if t < 61 {
            assert_eq!(plan.bid, keep(bid), "{t}");
        } else {
            assert!(matches!(
                plan.bid,
                Recommendation::CancelReplace {
                    reason: ReplaceReason::TooOld,
                    ..
                }
            ));
        }
    }
}

#[test]
fn authorization_is_never_bypassed() {
    // Venue-connected: nothing exposure-increasing is recommended.
    let mut desk = Desk::with(ExecutionMode::Venue, ReplaceMode::CancelReplace);
    let plan = desk.plan(1);
    let withheld = Recommendation::Withheld {
        denied: AuthorizationDenied::VenueExecutionUnavailable,
    };
    assert_eq!((plan.bid, plan.ask), (withheld, withheld));
    assert!(desk.trading.authorization().is_err());
    // An open recovery blocks placement: withheld, and a risk-driven
    // replacement becomes a cancellation (cancellations stay available).
    let mut desk = Desk::new();
    let (_, ask) = desk.quoted();
    desk.plan(1);
    let recovery = match desk.trading.process(&Input::BeginRecovery) {
        Ok(Outcome::RecoveryStarted { boundary }) => boundary.recovery.get(),
        other => panic!("{other:?}"),
    };
    desk.market.top(97_003 * USD, 1, 97_004 * USD, 1, at(5));
    let plan = desk.plan(5);
    assert_eq!(
        plan.ask,
        Recommendation::Cancel {
            client_id: ask,
            reason: CancelReason::ReplacementWithheld
        }
    );
    assert_eq!(
        plan.bid,
        Recommendation::Withheld {
            denied: AuthorizationDenied::Blocked(PlacementBlock::RecoveryInProgress(recovery))
        }
    );
    // Pricing left the recovery open and the block in place.
    assert!(desk.trading.recovery().is_some());
    assert!(desk.trading.placement_block().is_some());
}
