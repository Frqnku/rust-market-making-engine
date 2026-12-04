use super::{
    Directions, InventoryConfig, InventoryPolicy, InventoryState, QuantityPolicy, Regime, SCALE,
    Utilization, capacity, pressure_ppm,
};
use mm_domain::{Quantity, QuantityRules, Side, SignedQuantity};

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum UnwindingMode {
    Disabled,
    Critical,
    Elevated,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Unwinding {
    Normal,
    Reduction,
    CriticalReduction,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SideLimits {
    pub incremental: u128,
    pub cancel: bool,
}

impl SideLimits {
    /// Credit is the reservation of the specific order amended atomically.
    pub fn admissible(self, amendment_credit: u64) -> u128 {
        if self.cancel {
            0
        } else {
            // Capacity only needs to cover a single u64 order.
            self.incremental.min(u128::from(u64::MAX)) + u128::from(amendment_credit)
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PriceAdjustment {
    /// Reservation = fair value minus shift. Bid subtracts ceil, ask floor.
    pub floor_atoms: i128,
    pub ceil_atoms: i128,
    pub at_bound: bool,
}

pub fn price_adjustment(pressure: Directions<u32>, max_shift_atoms: u64) -> PriceAdjustment {
    let net = i128::from(pressure.buy) - i128::from(pressure.sell);
    let numerator = net * i128::from(max_shift_atoms);
    let scale = i128::from(SCALE);
    PriceAdjustment {
        floor_atoms: numerator.div_euclid(scale),
        ceil_atoms: -(-numerator).div_euclid(scale),
        at_bound: pressure.buy == SCALE || pressure.sell == SCALE,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InventorySizing {
    pub policy: InventoryPolicy,
    pub pressure: Directions<u32>,
    pub price: PriceAdjustment,
    pub limits: Directions<SideLimits>,
    pub unwinding: Unwinding,
    /// Advisory position objective during this decision.
    pub desired_position: SignedQuantity,
    pub reducing_stop: Option<SignedQuantity>,
    /// Future execution would need reduce-only semantics on these sides.
    pub suggest_reduce_only: Directions<bool>,
    quantity: QuantityPolicy,
    reduction_side: Option<Side>,
}

impl InventorySizing {
    pub(super) fn new(cfg: InventoryConfig, state: InventoryState) -> Self {
        let adaptive = cfg.policy != InventoryPolicy::Static;
        let width = cfg.widths();
        let curvature = match cfg.policy {
            InventoryPolicy::Static | InventoryPolicy::Linear => 0,
            InventoryPolicy::Nonlinear | InventoryPolicy::Unwind => cfg.curvature,
        };
        let direction_pressure = |side: Side| {
            let distance = match state.projected_utilization.get(side) {
                Utilization::Ratio { distance, .. } | Utilization::BeyondZeroWidth { distance } => {
                    distance
                }
                Utilization::ZeroWidthUnused => 0,
            };
            pressure_ppm(
                distance,
                width.get(side),
                u128::from(cfg.neutral.get(side).atoms()),
                curvature,
            )
        };
        let pressure = Directions {
            buy: direction_pressure(Side::Buy),
            sell: direction_pressure(Side::Sell),
        };
        let modes = unwinding(cfg, state.projected_regime);
        let unwinding = modes.buy.max(modes.sell);
        let position = state.actual.atoms();
        let target = state.target.atoms();
        let stop = match state.deviation.side {
            Some(Side::Buy) => Some((
                Side::Sell,
                if position > 0 { target.max(0) } else { target },
            )),
            Some(Side::Sell) => {
                Some((Side::Buy, if position < 0 { target.min(0) } else { target }))
            }
            None => None,
        };
        let limit = |side, opposite| {
            let mut limit = SideLimits {
                incremental: state.remaining.get(side),
                cancel: state.projected_regime.get(side) == Regime::Breached,
            };
            if modes.get(side) != Unwinding::Normal {
                limit.cancel = true;
                limit.incremental = 0;
            } else if let Some((reducing, stop)) = stop
                && reducing == side
                && adaptive
                && (unwinding != Unwinding::Normal || pressure.get(opposite) > 0)
                && (unwinding == Unwinding::Normal || reduces_absolute(position, side))
            {
                let projected = state.projected.get(side).atoms();
                limit.incremental = limit.incremental.min(capacity(projected, stop, side));
                limit.cancel |= match side {
                    Side::Buy => projected > stop,
                    Side::Sell => projected < stop,
                };
            } else if unwinding != Unwinding::Normal {
                limit.cancel = true;
                limit.incremental = 0;
            }
            limit
        };
        let suggest_reduce_only = |side| {
            unwinding != Unwinding::Normal
                && modes.get(side) == Unwinding::Normal
                && reduces_absolute(position, side)
                && stop.is_some_and(|(reducing, _)| reducing == side)
        };
        let limits = Directions {
            buy: limit(Side::Buy, Side::Sell),
            sell: limit(Side::Sell, Side::Buy),
        };
        let desired_position = if unwinding == Unwinding::Normal {
            state.target
        } else {
            stop.filter(|(side, _)| suggest_reduce_only(*side))
                .map_or(state.actual, |(_, stop)| SignedQuantity::from_atoms(stop))
        };
        Self {
            policy: cfg.policy,
            pressure,
            price: price_adjustment(
                pressure,
                if adaptive {
                    cfg.max_price_shift_atoms
                } else {
                    0
                },
            ),
            limits,
            unwinding,
            desired_position,
            reducing_stop: stop.map(|(_, stop)| SignedQuantity::from_atoms(stop)),
            suggest_reduce_only: Directions {
                buy: suggest_reduce_only(Side::Buy),
                sell: suggest_reduce_only(Side::Sell),
            },
            quantity: cfg.quantity,
            reduction_side: stop.map(|(side, _)| side),
        }
    }

    /// Final model quantity after policy, capacity and lot-size rounding.
    pub fn size(self, side: Side, rules: QuantityRules, amendment_credit: u64) -> Option<Quantity> {
        let q = self.quantity;
        let scale = u128::from(SCALE);
        let multiplier = if self.policy == InventoryPolicy::Static {
            scale
        } else {
            let (own, opposite) = match side {
                Side::Buy => (self.pressure.buy, self.pressure.sell),
                Side::Sell => (self.pressure.sell, self.pressure.buy),
            };
            let cut = u128::from(own) * u128::from(q.cut.get(side));
            let boost = if self.reduction_side == Some(side) {
                u128::from(opposite) * u128::from(q.boost.get(side))
            } else {
                0
            };
            ((scale * scale - cut + boost) / scale).min(u128::from(q.max_multiplier))
        };
        let scaled = u128::from(q.base.get(side).atoms()) * multiplier / scale;
        let capped = scaled.min(u128::from(self.maximum_remaining(side, amendment_credit)));
        let rounded = rules.normalize_down(Quantity::from_atoms(capped as u64))?;
        (rounded >= q.minimum).then_some(rounded)
    }

    /// Strict cap for one order before lot normalization. Use zero reservation
    /// for new exposure, or the exact order's reservation for retention and
    /// eligible atomic amendments.
    pub(crate) fn maximum_remaining(self, side: Side, reserved: u64) -> u64 {
        self.limits
            .get(side)
            .admissible(reserved)
            .min(u128::from(self.quantity.maximum.atoms())) as u64
    }
}

fn reduces_absolute(position: i128, side: Side) -> bool {
    match side {
        Side::Buy => position < 0,
        Side::Sell => position > 0,
    }
}

pub fn unwinding(cfg: InventoryConfig, regimes: Directions<Regime>) -> Directions<Unwinding> {
    regimes.map(|regime| {
        if cfg.policy == InventoryPolicy::Static || regime == Regime::Neutral {
            Unwinding::Normal
        } else if regime == Regime::Breached
            || (regime == Regime::Critical
                && (cfg.policy == InventoryPolicy::Unwind || cfg.unwind != UnwindingMode::Disabled))
        {
            Unwinding::CriticalReduction
        } else if cfg.policy == InventoryPolicy::Unwind || cfg.unwind == UnwindingMode::Elevated {
            Unwinding::Reduction
        } else {
            Unwinding::Normal
        }
    })
}
