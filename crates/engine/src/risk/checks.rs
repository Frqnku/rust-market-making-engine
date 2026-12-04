use super::{AccountObservation, ActionClass, CollateralLimits, RateLimit, Rejection, RiskConfig};
use crate::{MonotonicNanos, OrderReservations, QuotableView};
use mm_domain::wide::{U256, widening_mul};
use mm_domain::{MidPrice, Notional, Order, OrderParams, Price, Side, SignedQuantity};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ExposureMetrics {
    pub worst_long: i128,
    pub worst_short: i128,
    pub filled_notional: U256,
    pub long_notional: U256,
    pub short_notional: U256,
    pub outstanding_notional: U256,
}

impl ExposureMetrics {
    pub fn from_reservations(
        position: SignedQuantity,
        orders: OrderReservations,
        mark: mm_domain::Price,
    ) -> Result<Self, Rejection> {
        let q = position.atoms();
        let worst_long = q
            .checked_add_unsigned(orders.buy.quantity.atoms())
            .ok_or(Rejection::Arithmetic)?;
        let worst_short = q
            .checked_sub_unsigned(orders.sell.quantity.atoms())
            .ok_or(Rejection::Arithmetic)?;
        let mark = u128::from(mark.atoms());
        Ok(Self {
            worst_long,
            worst_short,
            filled_notional: widening_mul(position.magnitude(), mark),
            long_notional: widening_mul(worst_long.unsigned_abs(), mark),
            short_notional: widening_mul(worst_short.unsigned_abs(), mark),
            outstanding_notional: orders
                .buy
                .notional_atoms
                .checked_add(orders.sell.notional_atoms)
                .ok_or(Rejection::Arithmetic)?,
        })
    }

    pub(super) fn check(
        self,
        before: Self,
        after_orders: OrderReservations,
        before_orders: OrderReservations,
        config: &RiskConfig,
        corrective: bool,
    ) -> Result<(), Rejection> {
        let limit = |after, before, bound| after > bound && (!corrective || after > before);
        let long = |value: i128| value.max(0).unsigned_abs();
        let short = |value: i128| value.min(0).unsigned_abs();
        if limit(
            long(self.worst_long),
            long(before.worst_long),
            config.max_long.atoms(),
        ) || limit(
            short(self.worst_short),
            short(before.worst_short),
            config.max_short.atoms(),
        ) {
            return Err(Rejection::Position);
        }
        if limit(
            after_orders.buy.quantity.atoms(),
            before_orders.buy.quantity.atoms(),
            config.max_outstanding_buy.atoms(),
        ) || limit(
            after_orders.sell.quantity.atoms(),
            before_orders.sell.quantity.atoms(),
            config.max_outstanding_sell.atoms(),
        ) {
            return Err(Rejection::OutstandingQuantity);
        }
        let wide_limit = |after, before, bound: Notional| {
            after > U256::from_u128(bound.atoms().cast_unsigned())
                && (!corrective || after > before)
        };
        if wide_limit(
            self.outstanding_notional,
            before.outstanding_notional,
            config.max_outstanding_notional,
        ) {
            return Err(Rejection::OutstandingNotional);
        }
        if [
            (self.filled_notional, before.filled_notional),
            (self.long_notional, before.long_notional),
            (self.short_notional, before.short_notional),
        ]
        .into_iter()
        .any(|(after, before)| wide_limit(after, before, config.max_position_notional))
        {
            return Err(Rejection::PositionNotional);
        }
        let count = |after, before, bound| limit(after as u128, before as u128, bound as u128);
        if count(
            after_orders.buy.retained,
            before_orders.buy.retained,
            config.max_per_side,
        ) || count(
            after_orders.sell.retained,
            before_orders.sell.retained,
            config.max_per_side,
        ) || count(
            after_orders.buy.retained + after_orders.sell.retained,
            before_orders.buy.retained + before_orders.sell.retained,
            config.max_retained,
        ) {
            return Err(Rejection::OrderCount);
        }
        Ok(())
    }
}

pub(super) fn collateral(
    metrics: ExposureMetrics,
    account: AccountObservation,
    limits: CollateralLimits,
) -> Result<(), Rejection> {
    let available = account
        .available_collateral
        .checked_sub(limits.minimum_available)
        .ok_or(Rejection::Collateral)?;
    let exposure = metrics
        .outstanding_notional
        .checked_add(metrics.filled_notional)
        .ok_or(Rejection::Arithmetic)?;
    let permitted = widening_mul(
        available.atoms().cast_unsigned(),
        u128::from(limits.leverage.get()),
    );
    if exposure > permitted
        || account.equity.atoms() <= 0
        || account.margin_used.atoms() > account.equity.atoms()
    {
        return Err(Rejection::Collateral);
    }
    Ok(())
}

pub(super) fn prices(
    config: &RiskConfig,
    params: OrderParams,
    view: &QuotableView<'_>,
) -> Result<(), Rejection> {
    if !config.constraints.price.is_valid(params.price) {
        return Err(Rejection::PriceGrid);
    }
    if !config.constraints.quantity.is_valid(params.quantity) {
        return Err(Rejection::QuantityGrid);
    }
    if !config
        .constraints
        .meets_min_notional(params.price, params.quantity)
    {
        return Err(Rejection::MinimumNotional);
    }
    let twice_price = u128::from(params.price.atoms()) * 2;
    let midpoint = view.mid().twice_atoms();
    let distance = twice_price.abs_diff(midpoint);
    if !within_deviation(params.price, view.mid(), config.max_deviation_ppm.get()) {
        return Err(Rejection::PriceDeviation);
    }
    let passive = match params.side {
        Side::Buy => params.price < view.best_ask().price && twice_price < midpoint,
        Side::Sell => params.price > view.best_bid().price && twice_price > midpoint,
    };
    if !passive {
        return Err(Rejection::Passivity);
    }
    if distance > u128::from(config.max_spread.get())
        || config
            .min_spread
            .is_some_and(|minimum| distance < u128::from(minimum.get()))
    {
        return Err(Rejection::Spread);
    }
    if params.quantity > config.max_order_quantity {
        return Err(Rejection::OrderQuantity);
    }
    if Notional::of(params.price, params.quantity).ok_or(Rejection::Arithmetic)?
        > config.max_order_notional
    {
        return Err(Rejection::OrderNotional);
    }
    Ok(())
}

fn within_deviation(price: Price, midpoint: MidPrice, ppm: u32) -> bool {
    let midpoint = midpoint.twice_atoms();
    let distance = (u128::from(price.atoms()) * 2).abs_diff(midpoint);
    // Both sides fit in u128 even at maximal prices and ppm.
    distance * 1_000_000 <= midpoint * u128::from(ppm)
}

pub(super) fn loss_values(
    realized: i128,
    marked: i128,
    baseline: (i128, i128),
    peak: i128,
) -> Result<(i128, i128, i128, u128), Rejection> {
    let realized = realized
        .checked_sub(baseline.0)
        .ok_or(Rejection::Arithmetic)?;
    let marked = marked
        .checked_sub(baseline.1)
        .ok_or(Rejection::Arithmetic)?;
    let peak = peak.max(marked);
    Ok((realized, marked, peak, peak.abs_diff(marked)))
}

pub(super) fn classification(
    params: OrderParams,
    old: Option<Order>,
    position: SignedQuantity,
    orders: OrderReservations,
) -> Result<ActionClass, Rejection> {
    if let Some(old) = old {
        let filled = old.filled().atoms();
        let new_leaves = params
            .quantity
            .atoms()
            .checked_sub(filled)
            .ok_or(Rejection::Amendment)?;
        let old_leaves = old.reserved().atoms();
        let notional = u128::from(params.price.atoms()) * u128::from(new_leaves);
        let old_notional = u128::from(old.price().atoms()) * u128::from(old_leaves);
        let more_marketable = match old.side() {
            Side::Buy => params.price > old.price(),
            Side::Sell => params.price < old.price(),
        };
        return Ok(
            if new_leaves > old_leaves || notional > old_notional || more_marketable {
                ActionClass::AmendIncreasing
            } else if new_leaves < old_leaves || notional < old_notional {
                ActionClass::AmendReducing
            } else {
                ActionClass::AmendNeutral
            },
        );
    }
    let reducing = match params.side {
        Side::Buy => position.atoms() < 0,
        Side::Sell => position.atoms() > 0,
    };
    Ok(
        if reducing && orders.side(params.side).quantity.atoms() <= position.magnitude() {
            ActionClass::PassiveReduction
        } else {
            ActionClass::Placement
        },
    )
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Bucket {
    limit: RateLimit,
    credit: u128,
    at: MonotonicNanos,
}

impl Bucket {
    pub(super) fn new(limit: RateLimit) -> Self {
        Self {
            limit,
            credit: u128::from(limit.burst.get()) * u128::from(limit.interval_nanos.get()),
            at: MonotonicNanos::new(0),
        }
    }

    fn available(self, now: MonotonicNanos) -> Result<u128, Rejection> {
        let elapsed = now
            .get()
            .checked_sub(self.at.get())
            .ok_or(Rejection::Clock)?;
        let ceiling =
            u128::from(self.limit.burst.get()) * u128::from(self.limit.interval_nanos.get());
        // Credit is below 2^96 and elapsed below 2^64.
        Ok((self.credit + u128::from(elapsed)).min(ceiling))
    }

    pub(super) fn spend(self, now: MonotonicNanos) -> Result<Self, Rejection> {
        let credit = self
            .available(now)?
            .checked_sub(u128::from(self.limit.interval_nanos.get()))
            .ok_or(Rejection::RateLimited)?;
        Ok(Self {
            credit,
            at: now,
            ..self
        })
    }

    pub(super) fn tokens(self, now: MonotonicNanos) -> u128 {
        self.available(now).map_or(0, |value| {
            value / u128::from(self.limit.interval_nanos.get())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SideReservation;
    use mm_domain::{
        ClientOrderId, CumulativeQuantity, ExchangeOrderId, Quantity, RequestId, Transition,
    };
    use std::{
        fmt::Debug,
        num::{NonZeroU32, NonZeroU64},
        str::FromStr,
    };

    fn number<T: FromStr>(text: &str) -> T
    where
        T::Err: Debug,
    {
        text.parse().expect("oracle number")
    }

    fn price(text: &str) -> Price {
        Price::from_atoms(number(text)).unwrap()
    }

    fn wide(text: &str) -> U256 {
        let (high, low) = text.split_once(',').unwrap();
        U256 {
            high: number(high),
            low: number(low),
        }
    }

    fn exposure(fields: &[&str]) {
        let side = |q, n| SideReservation {
            quantity: CumulativeQuantity::from_atoms(number(q)),
            notional_atoms: wide(n),
            retained: 0,
        };
        let observed = ExposureMetrics::from_reservations(
            SignedQuantity::from_atoms(number(fields[1])),
            OrderReservations {
                buy: side(fields[2], fields[5]),
                sell: side(fields[3], fields[6]),
            },
            price(fields[4]),
        );
        let expected = if fields[7] == "overflow" {
            Err(Rejection::Arithmetic)
        } else {
            Ok(ExposureMetrics {
                worst_long: number(fields[7]),
                worst_short: number(fields[8]),
                filled_notional: wide(fields[9]),
                long_notional: wide(fields[10]),
                short_notional: wide(fields[11]),
                outstanding_notional: wide(fields[12]),
            })
        };
        assert_eq!(observed, expected, "{fields:?}");
    }

    fn rate(fields: &[&str]) {
        let mut bucket = Bucket::new(RateLimit {
            burst: NonZeroU32::new(number(fields[1])).unwrap(),
            interval_nanos: NonZeroU64::new(number(fields[2])).unwrap(),
        });
        for step in &fields[3..] {
            let (now, expected) = step.split_once(':').unwrap();
            let now = MonotonicNanos::new(number(now));
            let result = bucket.spend(now);
            match expected {
                "old" => assert_eq!(result, Err(Rejection::Clock), "{fields:?}"),
                "limited" => assert_eq!(result, Err(Rejection::RateLimited), "{fields:?}"),
                _ => {
                    bucket = result.unwrap();
                    assert_eq!(bucket.tokens(now), number(expected), "{fields:?}");
                }
            }
        }
    }

    #[test]
    fn exact_risk_oracle() {
        let vectors = include_str!("../../tests/fixtures/risk-vectors.txt");
        let mut count = 0;
        for line in vectors.lines().filter(|line| !line.starts_with('#')) {
            count += 1;
            let fields: Vec<_> = line.split_ascii_whitespace().collect();
            match fields[0] {
                "X" => exposure(&fields),
                "R" => rate(&fields),
                "D" => assert_eq!(
                    within_deviation(
                        price(fields[3]),
                        MidPrice::between(price(fields[1]), price(fields[2])),
                        number(fields[4])
                    ),
                    fields[5] == "1",
                    "{fields:?}",
                ),
                "L" => {
                    let actual = loss_values(
                        number(fields[1]),
                        number(fields[2]),
                        (number(fields[3]), number(fields[4])),
                        number(fields[5]),
                    );
                    let expected = if fields[6] == "overflow" {
                        Err(Rejection::Arithmetic)
                    } else {
                        Ok((
                            number(fields[6]),
                            number(fields[7]),
                            number(fields[8]),
                            number(fields[9]),
                        ))
                    };
                    assert_eq!(actual, expected, "{fields:?}");
                }
                "M" => {
                    let quantity = |index: usize| Quantity::from_atoms(number(fields[index]));
                    let order = Order::new(
                        ClientOrderId::from_u128(1),
                        OrderParams {
                            side: Side::Buy,
                            price: price(fields[1]),
                            quantity: quantity(2),
                        },
                    )
                    .unwrap();
                    let Transition::Changed(mut order) =
                        order.on_acknowledged(ExchangeOrderId::new(1)).unwrap()
                    else {
                        unreachable!()
                    };
                    if !quantity(5).is_zero() {
                        order = order.on_fill(Side::Buy, quantity(5)).unwrap();
                    }
                    let order = order
                        .on_amend_requested(
                            RequestId::new(1).unwrap(),
                            price(fields[3]),
                            quantity(4),
                        )
                        .unwrap();
                    assert_eq!(order.reserved(), quantity(6), "{fields:?}");
                    assert_eq!(
                        order.reserved_notional_atoms(),
                        number(fields[7]),
                        "{fields:?}"
                    );
                }
                "A" | "T" => (), // Exercised through the writer in the integration oracle.
                _ => panic!("unknown oracle row {line}"),
            }
        }
        assert_eq!(count, 795);
        let fingerprint = vectors
            .lines()
            .flat_map(|line| line.bytes().chain([b'\n']))
            .fold(0xcbf2_9ce4_8422_2325u64, |hash, byte| {
                (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3)
            });
        println!("risk_numeric_vectors={count} fingerprint={fingerprint:016x}");
    }
}
