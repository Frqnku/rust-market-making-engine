use super::quote::{QuoteQuantityConfig, SuppressionReason};
use super::repricing::{InventoryBounds, SideOrders};
use super::strategy::{
    FeeAssumptions, InventoryShift, SpreadDetail, StrategyConfig, StrategyError,
};
use super::{PricingConfig, PricingConfigError, PricingEngine, PricingReport};
use crate::inventory::{
    Digest, Directions, InventoryConfig, InventoryConfigError, InventoryDecision, InventoryEngine,
    InventoryError, InventoryInput, InventoryPolicy,
};
use crate::{
    Exposure, GenerationGate, MonotonicNanos, OrderBook, PnlReport, TradingState, Valuation,
    ValuationError, ValuationSource,
};
use mm_domain::wide::mul_div_floor;
use mm_domain::{ClientOrderId, Notional, Quantity, Side, SignedQuantity, ValuationPrice};
use std::hash::Hasher;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InventoryPricingConfigError {
    Inventory(InventoryConfigError),
    Pricing(PricingConfigError),
    NativeTarget,
    MinimumQuantity,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InventoryValuation {
    /// Absolute midpoint notional, rounded down to a money atom.
    pub gross_notional: Result<Notional, ValuationError>,
    pub pnl: PnlReport,
    pub fees: Option<FeeAssumptions>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct InventoryPricingReport {
    pub inventory: InventoryDecision,
    pub pricing: PricingReport,
    pub valuation: InventoryValuation,
    pub pricing_config_digest: u64,
    pub combined_config_digest: u64,
    /// Intention sized using this reservation is bound to the named order.
    pub amendment_credit: Directions<Option<AmendmentCredit>>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AmendmentCredit {
    pub client_id: ClientOrderId,
    pub reserved: Quantity,
}

pub(super) struct InventoryQuoteInputs {
    pub exposure: Exposure,
    pub sizes: (
        Result<Quantity, SuppressionReason>,
        Result<Quantity, SuppressionReason>,
    ),
    pub shift: Result<Option<InventoryShift>, StrategyError>,
    pub digest: u64,
}

/// Composes independent inventory policy and pricing under one engine writer.
pub struct InventoryPricingEngine {
    inventory: InventoryEngine,
    pricing: PricingEngine,
    digest: u64,
}

impl InventoryPricingEngine {
    pub fn new(
        mut pricing: PricingConfig,
        config: InventoryConfig,
    ) -> Result<Self, InventoryPricingConfigError> {
        use InventoryPricingConfigError as E;
        let inventory = InventoryEngine::new(config).map_err(E::Inventory)?;
        if config.policy == InventoryPolicy::Static {
            let native_target = match pricing.strategy {
                StrategyConfig::FixedSpread(c) => c.inventory.map(|i| i.target),
                StrategyConfig::DynamicSpread(c) => c.inventory.map(|i| i.target),
                StrategyConfig::AvellanedaStoikov(c) => Some(c.target),
            };
            if native_target.is_some_and(|target| target != config.target) {
                return Err(E::NativeTarget);
            }
        }
        let rules = pricing.constraints.quantity;
        if [config.quantity.base.buy, config.quantity.base.sell]
            .iter()
            .any(|base| {
                rules
                    .normalize_down(*base)
                    .is_none_or(|size| size < config.quantity.minimum)
            })
        {
            return Err(E::MinimumQuantity);
        }
        pricing.quantity = QuoteQuantityConfig {
            bid: config.quantity.base.buy,
            ask: config.quantity.base.sell,
        };
        let pricing = PricingEngine::new(pricing).map_err(E::Pricing)?;
        let mut digest = Digest::new();
        digest.write(b"inventory-pricing-v1");
        digest.write(&pricing.digest().to_le_bytes());
        digest.write(&inventory.digest().to_le_bytes());
        Ok(Self {
            inventory,
            pricing,
            digest: digest.finish(),
        })
    }

    pub const fn inventory(&self) -> &InventoryEngine {
        &self.inventory
    }

    pub const fn pricing(&self) -> &PricingEngine {
        &self.pricing
    }

    /// Observe each trading transition at its engine timestamp for exact time
    /// integrals and fill turnover. Re-observing the same state is harmless.
    pub fn observe_inventory(
        &mut self,
        trading: &TradingState,
        now: MonotonicNanos,
    ) -> InventoryDecision {
        if trading.instrument() != self.pricing.config.instrument {
            return InventoryDecision {
                input: InventoryInput::of(trading),
                state: Err(InventoryError::InstrumentMismatch),
                policy: Err(InventoryError::InstrumentMismatch),
                config_digest: self.inventory.digest(),
            };
        }
        self.inventory.evaluate(trading, now)
    }

    pub fn evaluate(
        &mut self,
        book: &OrderBook,
        gate: &GenerationGate,
        trading: &TradingState,
        now: MonotonicNanos,
    ) -> InventoryPricingReport {
        let observation = (book.instrument() == self.pricing.config.instrument)
            .then(|| self.pricing.observe(book, gate, now))
            .flatten();
        let inventory = self.observe_inventory(trading, now);
        let config = self.pricing.config;
        let orders = if trading.instrument() == config.instrument {
            SideOrders::for_inventory(trading)
        } else {
            Directions::default()
        };
        let sizing = inventory.policy;
        let amendment_credit = orders.map(|orders| {
            orders
                .amendment_credit(config.repricing.replace_mode)
                .map(|(client_id, reserved)| AmendmentCredit {
                    client_id,
                    reserved,
                })
        });
        let sizes = |side: Side| {
            let sizing = sizing.map_err(|_| SuppressionReason::InventoryUnavailable)?;
            if sizing.limits.get(side).cancel {
                return Err(SuppressionReason::InventoryReduction);
            }
            let credit = amendment_credit
                .get(side)
                .map_or(0, |credit| credit.reserved.atoms());
            sizing
                .size(side, config.constraints.quantity, credit)
                .ok_or(SuppressionReason::InventoryQuantity)
        };
        let shift = match (sizing, inventory.state) {
            (Ok(sizing), Ok(state)) if sizing.policy != InventoryPolicy::Static => state
                .actual
                .atoms()
                .checked_sub(state.target.atoms())
                .ok_or(StrategyError::ArithmeticOverflow)
                .map(|deviation| {
                    Some(InventoryShift {
                        deviation: SignedQuantity::from_atoms(deviation),
                        floor: sizing.price.floor_atoms,
                        ceil: sizing.price.ceil_atoms,
                        bounded: sizing.price.at_bound,
                    })
                }),
            _ => Ok(None),
        };
        let inputs = InventoryQuoteInputs {
            exposure: inventory.input.exposure,
            sizes: (sizes(Side::Buy), sizes(Side::Sell)),
            shift,
            digest: self.digest,
        };
        let decision = self
            .pricing
            .quote_with_inventory(book, gate, trading, now, Some(&inputs));
        let best = decision
            .features
            .map(|f| (f.best_bid.price, f.best_ask.price));
        let price_bounds = decision.strategic.and_then(|mut quote| {
            let SpreadDetail::Dynamic { minimum, .. } = quote.detail else {
                return None;
            };
            // A successful dynamic result already represents its minimum.
            let minimum = u64::try_from(minimum).ok()?;
            quote.bid_half_spread = minimum;
            quote.ask_half_spread = minimum;
            quote.raw_prices().ok()
        });
        let bounds = |side| InventoryBounds {
            quantity_rules: config.constraints.quantity,
            maximum_remaining: sizing.map_or(0, |policy| {
                policy.maximum_remaining(side, orders.get(side).retained_reservation())
            }),
            price_boundary: price_bounds.map(|(bid, ask)| match side {
                Side::Buy => bid,
                Side::Sell => ask,
            }),
        };
        let plan = self.pricing.repricing.evaluate_inventory(
            &config.repricing,
            &decision.quotes,
            trading,
            orders,
            best,
            now,
            Directions {
                buy: bounds(Side::Buy),
                sell: bounds(Side::Sell),
            },
        );
        self.pricing.count_decision(&decision);

        let valuation = decision
            .features
            .filter(|f| f.instrument == trading.instrument() && f.instrument == config.instrument)
            .map(|features| Valuation {
                source: ValuationSource::Mid,
                price: ValuationPrice::from_mid(features.mid),
                observed_at: features.received_at,
            });
        let pnl = trading.pnl(valuation.as_ref(), now, config.features.max_book_age);
        let gross_notional = valuation
            .ok_or(ValuationError::Missing)
            .and_then(|valuation| {
                mul_div_floor(
                    inventory.input.exposure.position.magnitude(),
                    valuation.price.twice_atoms(),
                    2,
                )
                .and_then(|atoms| i128::try_from(atoms).ok())
                .and_then(Notional::from_atoms)
                .ok_or(ValuationError::Overflow)
            });
        let fees = match config.strategy {
            StrategyConfig::DynamicSpread(config) => Some(config.fees),
            _ => None,
        };
        InventoryPricingReport {
            inventory,
            pricing: PricingReport {
                observation,
                decision,
                plan,
            },
            valuation: InventoryValuation {
                gross_notional,
                pnl,
                fees,
            },
            pricing_config_digest: self.pricing.digest,
            combined_config_digest: self.digest,
            amendment_credit,
        }
    }
}
