//! Repricing policy: compares the desired quote of each side with the live
//! orders of that side and recommends at most one action per side.
//!
//! Recommendations only: nothing here registers an order, allocates a
//! request identifier or changes the trading state. The policy keeps a small
//! memory of its own (when it first saw each managed order's current
//! parameters), updated on each evaluation.
//!
//! Rules, per side, in order (see the specification for the rationale):
//!
//! 1. Live orders with a cancellation outstanding are being removed. The
//!    others are *candidates*; if there are several, the oldest is canceled
//!    (`ExcessOrder`), one per evaluation.
//! 2. One candidate:
//!    - no valid desired quote (stale or revoked market, invalid features,
//!      suppression) → **cancel now**, whatever its lifecycle (Lot 04 accepts
//!      a cancellation on any live order without one outstanding, including
//!      pending, unknown and amending orders); never throttled;
//!    - uncertain outcome (unknown placement, uncertain amendment) → wait;
//!    - amendment outstanding → wait; not yet acknowledged → wait;
//!    - marketable against the current book → cancel now;
//!    - parameters older than `max_order_age` → replace now;
//!    - more aggressive than desired beyond `risk_tolerance`, or more
//!      resting size than desired beyond `quantity_tolerance` → replace now
//!      (risk reduction ignores the minimum interval);
//!    - less aggressive beyond `opportunity_tolerance` (≥ the risk
//!      tolerance: an asymmetric hysteresis band), or less size beyond the
//!      quantity tolerance → replace, unless the parameters changed less
//!      than `min_interval` ago (throttled);
//!    - otherwise keep.
//! 3. No candidate: a cancellation outstanding → wait for its outcome
//!    (never stack a new order on an unresolved one); else place the desired
//!    quote, or nothing (`Suppress`).
//!
//! Exposure-increasing recommendations (place, amend, cancel-replace) are
//! withheld while [`TradingState::authorization`] denies them: pricing never
//! reopens a Lot 04 block. A risk-driven replacement that is withheld
//! becomes a cancellation. Amendments are not assumed to keep queue priority;
//! the default replacement is cancel-and-replace, which Lot 04 reserves
//! conservatively.

use super::quote::{QuoteIntent, QuoteSet, SideQuote, SuppressionReason};
use crate::MonotonicNanos;
use crate::inventory::Directions;
use crate::trading::{AuthorizationDenied, TradingState};
use mm_domain::{
    ClientOrderId, Order, OrderStatus, Price, Quantity, QuantityRules, RequestState, Side,
};
use std::time::Duration;

/// How a live order is replaced.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReplaceMode {
    /// Cancel and register a new order (default: venue amendment semantics
    /// are unconfirmed until Lot 08).
    CancelReplace,
    /// Amend in place when Lot 04 would accept the amendment, otherwise
    /// cancel-and-replace.
    Amend,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RepricingConfig {
    /// Price atoms an order may be more aggressive than desired.
    pub risk_tolerance: u64,
    /// Price atoms an order may be less aggressive than desired
    /// (at least `risk_tolerance`).
    pub opportunity_tolerance: u64,
    /// Resting size difference tolerated, quantity atoms.
    pub quantity_tolerance: Quantity,
    /// Minimum time between opportunity-driven replacements of one order.
    pub min_interval: Duration,
    /// Parameters older than this are refreshed.
    pub max_order_age: Duration,
    pub replace_mode: ReplaceMode,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RepricingConfigError {
    Tolerances,
    MaxOrderAge,
}

impl RepricingConfig {
    pub fn check(&self) -> Result<(), RepricingConfigError> {
        if self.opportunity_tolerance < self.risk_tolerance {
            return Err(RepricingConfigError::Tolerances);
        }
        if self.max_order_age.is_zero() || self.max_order_age <= self.min_interval {
            return Err(RepricingConfigError::MaxOrderAge);
        }
        Ok(())
    }
}

/// Why a cancellation is recommended.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CancelReason {
    /// No valid desired quote for the side.
    QuoteSuppressed(SuppressionReason),
    /// Another candidate order of the same side is retained.
    ExcessOrder,
    /// The order reaches or crosses the current opposite best price.
    Marketable,
    /// The order's current or pending price violates a strict bound.
    PriceConstraint,
    /// A risk-driven replacement is withheld by authorization.
    ReplacementWithheld,
    /// Cancel first. A later evaluation can consider a fresh placement.
    BeforeReplacement(ReplaceReason),
}

/// Why a replacement is recommended.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReplaceReason {
    TooAggressive,
    ExcessSize,
    InventoryCapacity,
    TooPassive,
    InsufficientSize,
    TooOld,
}

impl ReplaceReason {
    pub const fn is_risk(self) -> bool {
        matches!(
            self,
            Self::TooAggressive | Self::ExcessSize | Self::InventoryCapacity | Self::TooOld
        )
    }
}

/// Why nothing may be done on a side now.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WaitReason {
    UncertainOutcome,
    AmendmentPending,
    NotAcknowledged,
    CancellationPending,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum KeepReason {
    WithinTolerance,
    /// An opportunity-driven replacement waits for the minimum interval.
    Throttled {
        until: MonotonicNanos,
    },
}

/// One recommendation for one side. Never executed by pricing.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Recommendation {
    Keep {
        client_id: ClientOrderId,
        reason: KeepReason,
    },
    Place {
        intent: QuoteIntent,
    },
    Amend {
        client_id: ClientOrderId,
        /// New limit price.
        price: Price,
        /// New total quantity (executions included), as Lot 04 expects.
        quantity: Quantity,
        reason: ReplaceReason,
        intent: QuoteIntent,
    },
    CancelReplace {
        client_id: ClientOrderId,
        reason: ReplaceReason,
        intent: QuoteIntent,
    },
    Cancel {
        client_id: ClientOrderId,
        reason: CancelReason,
    },
    Wait {
        client_id: ClientOrderId,
        reason: WaitReason,
    },
    /// No quote and nothing to cancel.
    Suppress {
        reason: SuppressionReason,
    },
    /// An exposure-increasing action is not authorized now.
    Withheld {
        denied: AuthorizationDenied,
    },
}

impl Recommendation {
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Keep { .. } => "keep",
            Self::Place { .. } => "place",
            Self::Amend { .. } => "amend",
            Self::CancelReplace { .. } => "cancel_replace",
            Self::Cancel { .. } => "cancel",
            Self::Wait { .. } => "wait",
            Self::Suppress { .. } => "suppress",
            Self::Withheld { .. } => "withheld",
        }
    }

    /// Whether following it could increase exposure.
    pub const fn increases_exposure(&self) -> bool {
        matches!(
            self,
            Self::Place { .. } | Self::Amend { .. } | Self::CancelReplace { .. }
        )
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RepricingPlan {
    pub bid: Recommendation,
    pub ask: Recommendation,
}

/// The policy's memory of one side's managed order.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Tracked {
    client_id: ClientOrderId,
    price: Price,
    quantity: Quantity,
    since: MonotonicNanos,
}

/// Repricing memory, one entry per side. No heap.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RepricingState {
    bid: Option<Tracked>,
    ask: Option<Tracked>,
}

/// Per-side scan result: at most what one decision needs. No allocation.
#[derive(Clone, Copy, Default)]
pub(super) struct SideOrders<'a> {
    /// Candidates (live, no cancellation outstanding): the newest and the
    /// oldest, and their count.
    newest: Option<&'a Order>,
    oldest: Option<&'a Order>,
    candidates: usize,
    /// A live order with a cancellation outstanding.
    canceling: Option<&'a Order>,
}

#[derive(Clone, Copy)]
pub(super) struct InventoryBounds {
    pub quantity_rules: QuantityRules,
    pub maximum_remaining: u64,
    /// Maximum bid or minimum ask at the current reservation price.
    pub price_boundary: Option<i128>,
}

fn scan(trading: &TradingState, side: Side) -> SideOrders<'_> {
    let mut orders = SideOrders::default();
    for (_, order) in trading.orders().orders() {
        if order.side() == side {
            orders.include(order);
        }
    }
    orders
}

impl<'a> SideOrders<'a> {
    fn include(&mut self, order: &'a Order) {
        if order.status().is_terminal() {
            return;
        }
        if order.pending_cancel().is_some() {
            if self
                .canceling
                .is_none_or(|o| order.client_id() < o.client_id())
            {
                self.canceling = Some(order);
            }
            return;
        }
        self.candidates += 1;
        if self
            .newest
            .is_none_or(|o| order.client_id() > o.client_id())
        {
            self.newest = Some(order);
        }
        if self
            .oldest
            .is_none_or(|o| order.client_id() < o.client_id())
        {
            self.oldest = Some(order);
        }
    }

    pub(super) fn for_inventory(trading: &'a TradingState) -> Directions<Self> {
        let mut sides = Directions::<Self>::default();
        for (_, order) in trading.orders().orders() {
            match order.side() {
                Side::Buy => sides.buy.include(order),
                Side::Sell => sides.sell.include(order),
            }
        }
        sides
    }

    pub(super) fn amendment_credit(self, mode: ReplaceMode) -> Option<(ClientOrderId, Quantity)> {
        if mode == ReplaceMode::Amend
            && self.candidates == 1
            && self.canceling.is_none()
            && let Some(order) = self.newest
            && can_amend(order)
            && order.filled() >= order.reported()
        {
            return Some((order.client_id(), order.reserved()));
        }
        None
    }

    pub(super) fn retained_reservation(self) -> u64 {
        self.newest.map_or(0, |order| order.reserved().atoms())
    }
}

/// Quantity the venue may still execute at the order's price.
fn resting(order: &Order) -> u64 {
    let executed = order.filled().atoms().max(order.reported().atoms());
    order.quantity().atoms().saturating_sub(executed)
}

/// Whether Lot 04 would accept this amendment (`Order::on_amend_requested`).
fn can_amend(order: &Order) -> bool {
    order.is_acknowledged()
        && !order.status().is_terminal()
        && order.status() != OrderStatus::Unknown
        && order.pending_cancel().is_none()
        && order.pending_amend().is_none()
}

fn amendable(order: &Order, price: Price, quantity: Quantity) -> bool {
    can_amend(order)
        && quantity > order.filled()
        && quantity >= order.reported()
        && (price != order.price() || quantity != order.quantity())
}

impl RepricingState {
    pub const fn new() -> Self {
        Self {
            bid: None,
            ask: None,
        }
    }

    /// Evaluates both sides. `best` is the current best bid and ask (for the
    /// marketability check), `None` without a quotable book. O(orders).
    pub fn evaluate(
        &mut self,
        config: &RepricingConfig,
        desired: &QuoteSet,
        trading: &TradingState,
        best: Option<(Price, Price)>,
        now: MonotonicNanos,
    ) -> RepricingPlan {
        let authorization = trading.authorization().err();
        let mut side = |side: Side| {
            let tracked = match side {
                Side::Buy => &mut self.bid,
                Side::Sell => &mut self.ask,
            };
            decide(
                config,
                side,
                desired.side(side),
                scan(trading, side),
                tracked,
                authorization,
                best,
                now,
                None,
            )
        };
        RepricingPlan {
            bid: side(Side::Buy),
            ask: side(Side::Sell),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn evaluate_inventory(
        &mut self,
        config: &RepricingConfig,
        desired: &QuoteSet,
        trading: &TradingState,
        orders: Directions<SideOrders<'_>>,
        best: Option<(Price, Price)>,
        now: MonotonicNanos,
        bounds: Directions<InventoryBounds>,
    ) -> RepricingPlan {
        let authorization = trading.authorization().err();
        let side = |side: Side, tracked| {
            decide(
                config,
                side,
                desired.side(side),
                orders.get(side),
                tracked,
                authorization,
                best,
                now,
                Some(bounds.get(side)),
            )
        };
        RepricingPlan {
            bid: side(Side::Buy, &mut self.bid),
            ask: side(Side::Sell, &mut self.ask),
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn decide(
    config: &RepricingConfig,
    side: Side,
    desired: &SideQuote,
    orders: SideOrders<'_>,
    tracked: &mut Option<Tracked>,
    authorization: Option<AuthorizationDenied>,
    best: Option<(Price, Price)>,
    now: MonotonicNanos,
    inventory: Option<InventoryBounds>,
) -> Recommendation {
    let withhold = |recommendation: Recommendation| match authorization {
        Some(denied) if recommendation.increases_exposure() => Recommendation::Withheld { denied },
        _ => recommendation,
    };
    if orders.candidates > 1
        && let Some(oldest) = orders.oldest
    {
        return Recommendation::Cancel {
            client_id: oldest.client_id(),
            reason: if inventory.is_some() {
                desired
                    .suppression()
                    .map_or(CancelReason::ExcessOrder, CancelReason::QuoteSuppressed)
            } else {
                CancelReason::ExcessOrder
            },
        };
    }
    let Some(order) = orders.newest else {
        *tracked = None;
        if let Some(canceling) = orders.canceling {
            return Recommendation::Wait {
                client_id: canceling.client_id(),
                reason: WaitReason::CancellationPending,
            };
        }
        return match desired {
            SideQuote::Suppressed(reason) => Recommendation::Suppress { reason: *reason },
            SideQuote::Quote(intent) => withhold(Recommendation::Place { intent: *intent }),
        };
    };
    let client_id = order.client_id();
    // Memory: when the managed order's current parameters were first seen.
    let since = match *tracked {
        Some(t)
            if t.client_id == client_id
                && t.price == order.price()
                && t.quantity == order.quantity() =>
        {
            t.since
        }
        _ => now,
    };
    *tracked = Some(Tracked {
        client_id,
        price: order.price(),
        quantity: order.quantity(),
        since,
    });
    let intent = match desired {
        SideQuote::Suppressed(reason) => {
            return Recommendation::Cancel {
                client_id,
                reason: CancelReason::QuoteSuppressed(*reason),
            };
        }
        SideQuote::Quote(intent) => *intent,
    };
    let wait = |reason| Recommendation::Wait { client_id, reason };
    let cancel = |reason| Recommendation::Cancel { client_id, reason };
    let marketable = |price| {
        best.is_some_and(|(best_bid, best_ask)| match side {
            Side::Buy => price >= best_ask,
            Side::Sell => price <= best_bid,
        })
    };
    let pending = order.pending_amend();
    let exceeds_inventory =
        inventory.is_some_and(|bounds| order.reserved().atoms() > bounds.maximum_remaining);
    if let Some(bounds) = inventory {
        if marketable(order.price()) || pending.is_some_and(|amend| marketable(amend.price)) {
            return cancel(CancelReason::Marketable);
        }
        let violates_boundary = |price: Price| {
            bounds.price_boundary.is_some_and(|boundary| match side {
                Side::Buy => i128::from(price.atoms()) > boundary,
                Side::Sell => i128::from(price.atoms()) < boundary,
            })
        };
        if violates_boundary(order.price())
            || pending.is_some_and(|amend| violates_boundary(amend.price))
        {
            return cancel(CancelReason::PriceConstraint);
        }
        if exceeds_inventory && (!can_amend(order) || orders.canceling.is_some()) {
            return cancel(CancelReason::BeforeReplacement(
                ReplaceReason::InventoryCapacity,
            ));
        }
    }
    let amend_uncertain = order
        .pending_amend()
        .is_some_and(|a| a.state == RequestState::Uncertain);
    if order.status() == OrderStatus::Unknown || amend_uncertain {
        return wait(WaitReason::UncertainOutcome);
    }
    if order.pending_amend().is_some() {
        return wait(WaitReason::AmendmentPending);
    }
    if !order.is_acknowledged() {
        return wait(WaitReason::NotAcknowledged);
    }
    if inventory.is_none() && marketable(order.price()) {
        return cancel(CancelReason::Marketable);
    }
    if inventory.is_some()
        && let Some(canceling) = orders.canceling
    {
        return Recommendation::Wait {
            client_id: canceling.client_id(),
            reason: WaitReason::CancellationPending,
        };
    }
    let age = now.checked_duration_since(since).unwrap_or_default();
    // Positive: the order is more aggressive than desired.
    let aggression = match side {
        Side::Buy => i128::from(order.price().atoms()) - i128::from(intent.price.atoms()),
        Side::Sell => i128::from(intent.price.atoms()) - i128::from(order.price().atoms()),
    };
    let size = i128::from(resting(order)) - i128::from(intent.quantity.atoms());
    let tolerance = i128::from(config.quantity_tolerance.atoms());
    let reason = if exceeds_inventory {
        Some(ReplaceReason::InventoryCapacity)
    } else if age >= config.max_order_age {
        Some(ReplaceReason::TooOld)
    } else if aggression > i128::from(config.risk_tolerance) {
        Some(ReplaceReason::TooAggressive)
    } else if size > tolerance {
        Some(ReplaceReason::ExcessSize)
    } else if -aggression > i128::from(config.opportunity_tolerance) {
        Some(ReplaceReason::TooPassive)
    } else if -size > tolerance {
        Some(ReplaceReason::InsufficientSize)
    } else {
        None
    };
    let Some(reason) = reason else {
        return Recommendation::Keep {
            client_id,
            reason: KeepReason::WithinTolerance,
        };
    };
    if !reason.is_risk() && age < config.min_interval {
        return Recommendation::Keep {
            client_id,
            reason: KeepReason::Throttled {
                until: since.checked_add(config.min_interval).unwrap_or(since),
            },
        };
    }
    let executed = order.filled().max(order.reported());
    let total = executed.atoms().checked_add(intent.quantity.atoms());
    let replacement = match (config.replace_mode, total) {
        (ReplaceMode::Amend, Some(total))
            if amendable(order, intent.price, Quantity::from_atoms(total))
                && inventory.is_none_or(|bounds| {
                    bounds.quantity_rules.is_valid(Quantity::from_atoms(total))
                }) =>
        {
            Recommendation::Amend {
                client_id,
                price: intent.price,
                quantity: Quantity::from_atoms(total),
                reason,
                intent,
            }
        }
        _ if inventory.is_some() && (authorization.is_none() || reason.is_risk()) => {
            return Recommendation::Cancel {
                client_id,
                reason: CancelReason::BeforeReplacement(reason),
            };
        }
        _ => Recommendation::CancelReplace {
            client_id,
            reason,
            intent,
        },
    };
    match (authorization, reason.is_risk()) {
        (Some(_), true) => Recommendation::Cancel {
            client_id,
            reason: CancelReason::ReplacementWithheld,
        },
        _ => withhold(replacement),
    }
}
