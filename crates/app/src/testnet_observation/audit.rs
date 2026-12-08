//! Venue-consistency audit of the read-only campaign (Lot 08-C-R1).
//!
//! Pure functions. The audit compares venue responses with each other:
//! stream snapshots with REST history, fills with order statuses, the
//! position chain with account state, funding with the position, and venue
//! realized PnL with an independent average-cost recomputation. It never
//! builds an engine input and never touches the engine's accounting:
//! manual activity is classified and reported, not adopted.

use mm_domain::{ExchangeOrderId, Side, SignedQuantity};
use mm_hyperliquid::detail::{OrderDetail, VenueStatus};
use mm_hyperliquid::private::{
    FillObservation, FillRow, FundingObservation, FundingRow, OrderClass, Owner,
};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

/// Realized PnL tolerance per fill: 0.000001 USDC in 10^-12 atoms.
pub const PNL_TOLERANCE_ATOMS: i128 = 1_000_000;
/// Fee-rate consistency within one liquidity class: 1 ppm, in thousandths.
pub const FEE_RATE_TOLERANCE: i128 = 1_000;
/// Orders checked with `orderStatus` by venue order identifier.
pub const MAX_STATUS_CHECKS: usize = 32;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Verdict {
    Pass,
    Fail,
    NotApplicable,
}

impl Verdict {
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::Pass => "PASS",
            Self::Fail => "FAIL",
            Self::NotApplicable => "N/A",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Check {
    pub name: &'static str,
    pub verdict: Verdict,
    pub note: String,
}

/// Comparison of the final acquisition with the initial one. Lot 08-C-R3:
/// the window may hold the owner's manual trading, so the final history may
/// grow, but only by rows received live with the same payload, and the
/// initial history must survive unchanged.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Stability {
    /// Initial fills and settlements absent from, or different in, the
    /// final acquisition.
    pub history_changed: usize,
    /// Fills and settlements added between the acquisitions.
    pub added: usize,
    /// Added rows not received live with the same payload.
    pub unexplained: usize,
    /// Live rows absent from, or different in, the final acquisition.
    pub live_unconfirmed: usize,
    /// Pass A equals pass B in each acquisition.
    pub passes_equal: bool,
    /// The initial positions equal the end of the initial fill chain.
    pub initial_position_consistent: bool,
    /// Positions and open orders equal across the acquisitions. Required
    /// only when nothing was traded.
    pub snapshots_equal: bool,
    /// Live financial rows received during the window.
    pub live_financial_rows: u64,
}

/// Everything the audit compares. Lot 08-C-R3: fills, funding and orders
/// are the REST history read after the window (final acquisition and audit
/// reads), so the window's manual activity is audited too.
pub struct Inputs<'a> {
    pub history_start_ms: u64,
    pub fills: &'a [FillRow],
    pub foreign_coin_fills: usize,
    pub funding: &'a [FundingRow],
    pub foreign_coin_funding: usize,
    pub snapshot_fills: &'a [FillObservation],
    pub snapshot_funding: &'a [FundingObservation],
    /// `historicalOrders`, report decoding.
    pub orders: &'a [OrderDetail],
    /// `orderStatus` answers by venue order identifier (`None`: unknownOid).
    pub statuses: &'a [(ExchangeOrderId, Option<OrderDetail>)],
    /// Orders eligible for an `orderStatus` check.
    pub status_candidates: usize,
    /// Named venue position sources.
    pub positions: &'a [(&'static str, SignedQuantity)],
    /// Open orders in the last snapshot (ours and foreign).
    pub open_orders: Option<usize>,
    /// Rows classified as the engine's on the live stream.
    pub stream_engine_rows: u64,
    pub stability: Option<Stability>,
    /// Account value of the last snapshot (10^-12 USDC).
    pub account_value: Option<i128>,
}

/// One fill in chain order, with the recomputation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FillAudit {
    pub row: FillRow,
    /// Ordinal of the order in [`Audit::orders`], when linked.
    pub order: Option<usize>,
    pub foreign: bool,
    pub end_position: i128,
    /// Recomputed gross realized PnL, rational `(numerator, denominator)`
    /// in 10^-12 USDC; `None` after an arithmetic overflow.
    pub realized: Option<(i128, i128)>,
    pub pnl: PnlMatch,
    /// Fee rate in thousandths of a part per million of notional.
    pub fee_rate: Option<i128>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PnlMatch {
    /// Equal to the recomputed gross PnL within the tolerance.
    Gross,
    /// Equal to the recomputed PnL net of the fill's fee.
    NetOfFee,
    Differs,
    Unavailable,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OrderAudit {
    /// The representative row of the order's status history.
    pub detail: OrderDetail,
    /// `historicalOrders` rows of this order.
    pub status_rows: usize,
    pub fills: usize,
    pub filled_atoms: u64,
    /// `orderStatus` agreement: `None` when not checked.
    pub status_check: Option<bool>,
    pub consistent: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FundingAudit {
    pub row: FundingRow,
    /// Position from the fills before the settlement; `None` if a fill
    /// shares the settlement millisecond.
    pub chain_position: Option<i128>,
    pub foreign_position: bool,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Audit {
    pub checks: Vec<Check>,
    pub orders: Vec<OrderAudit>,
    pub fills: Vec<FillAudit>,
    pub funding: Vec<FundingAudit>,
    pub fees: i128,
    pub venue_pnl: i128,
    /// Rounded recomputed gross PnL, `None` after an overflow.
    pub recomputed_pnl: Option<i128>,
    pub funding_total: i128,
    pub account_value: Option<i128>,
}

const fn signed(row: &FillRow) -> i128 {
    let quantity = row.quantity.atoms() as i128;
    match row.side {
        Side::Buy => quantity,
        Side::Sell => -quantity,
    }
}

const fn gcd(mut a: i128, mut b: i128) -> i128 {
    a = a.abs();
    b = b.abs();
    while b != 0 {
        let next = a % b;
        a = b;
        b = next;
    }
    if a == 0 { 1 } else { a }
}

/// Average-cost position: average price is `numerator / denominator` in
/// price atoms. Every operation is checked; `None` is an overflow.
#[derive(Clone, Copy, Debug)]
struct Cost {
    position: i128,
    numerator: i128,
    denominator: i128,
}

impl Cost {
    const FLAT: Self = Self {
        position: 0,
        numerator: 0,
        denominator: 1,
    };

    /// Applies one fill; returns the gross realized PnL as a rational in
    /// 10^-12 USDC (price atoms times quantity atoms).
    fn apply(&mut self, quantity: i128, price: i128) -> Option<(i128, i128)> {
        let held = self.position.abs();
        if self.position == 0 || (self.position > 0) == (quantity > 0) {
            let added = quantity.abs();
            let numerator = self
                .numerator
                .checked_mul(held)?
                .checked_add(price.checked_mul(added)?.checked_mul(self.denominator)?)?;
            let denominator = self.denominator.checked_mul(held.checked_add(added)?)?;
            let divisor = gcd(numerator, denominator);
            self.numerator = numerator / divisor;
            self.denominator = denominator / divisor;
            self.position = self.position.checked_add(quantity)?;
            return Some((0, 1));
        }
        let closed = quantity.abs().min(held);
        let direction = self.position.signum();
        // direction * closed * (price - numerator / denominator)
        let realized = direction.checked_mul(
            closed
                .checked_mul(price)?
                .checked_mul(self.denominator)?
                .checked_sub(closed.checked_mul(self.numerator)?)?,
        )?;
        let denominator = self.denominator;
        self.position = self.position.checked_add(quantity)?;
        if self.position == 0 {
            *self = Self::FLAT;
        } else if quantity.abs() > held {
            self.numerator = price;
            self.denominator = 1;
        }
        let divisor = gcd(realized, denominator);
        Some((realized / divisor, denominator / divisor))
    }
}

/// `numerator / denominator` rounded half away from zero; `denominator`
/// is positive. `None` on overflow.
fn rounded((numerator, denominator): (i128, i128)) -> Option<i128> {
    let twice = numerator.checked_mul(2)?;
    let adjusted = if numerator >= 0 {
        twice.checked_add(denominator)?
    } else {
        twice.checked_sub(denominator)?
    };
    adjusted.checked_div(denominator.checked_mul(2)?)
}

fn within(venue: i128, (numerator, denominator): (i128, i128), tolerance: i128) -> Option<bool> {
    let difference = venue.checked_mul(denominator)?.checked_sub(numerator)?;
    Some(difference.abs() <= tolerance.checked_mul(denominator)?)
}

/// Orders the fills by time, and within one millisecond by the venue's
/// start positions. Returns the ordered rows and the number of breaks.
fn chain(fills: &[FillRow]) -> (Vec<FillRow>, usize) {
    let mut rows = fills.to_vec();
    rows.sort_by_key(|row| (row.time_ms, row.oid.get(), row.tid));
    let mut ordered = Vec::with_capacity(rows.len());
    let mut breaks = 0;
    let mut position = 0i128;
    let mut index = 0;
    while index < rows.len() {
        let end = rows[index..]
            .iter()
            .position(|row| row.time_ms != rows[index].time_ms)
            .map_or(rows.len(), |offset| index + offset);
        let mut group: Vec<FillRow> = rows[index..end].to_vec();
        while !group.is_empty() {
            let next = group
                .iter()
                .position(|row| row.start_position.atoms() == position)
                .unwrap_or_else(|| {
                    breaks += 1;
                    0
                });
            let row = group.remove(next);
            position = row.start_position.atoms().saturating_add(signed(&row));
            ordered.push(row);
        }
        index = end;
    }
    (ordered, breaks)
}

pub(super) fn check(name: &'static str, verdict: Verdict, note: String) -> Check {
    Check {
        name,
        verdict,
        note,
    }
}

pub(super) fn pass_if(condition: bool) -> Verdict {
    if condition {
        Verdict::Pass
    } else {
        Verdict::Fail
    }
}

#[allow(clippy::too_many_lines)]
pub fn audit(input: &Inputs<'_>) -> Audit {
    let mut audit = Audit {
        account_value: input.account_value,
        ..Audit::default()
    };
    let start = input.history_start_ms;

    // Orders in scope: the instrument's orders placed, updated or filled
    // since the history start, in placement order. `historicalOrders` lists
    // an order's status history (observed on Testnet, 2026-12-07: an `open`
    // row at placement and a terminal row, possibly with the same status
    // timestamp), so rows are grouped by order. The representative row has
    // the highest rank (trigger or undocumented, then terminal, then open),
    // then the latest status time. Rows of one order must agree on side,
    // original size and placement and carry at most one terminal status.
    // Lot 08-C-R2: rows are grouped by oid across every coin, and the rows
    // of one oid must also agree on its identity (coin, owner and whether a
    // client identifier is present). A row of another coin under an oid of
    // the instrument is never dropped: it makes the order incoherent.
    let filled_oids: BTreeSet<u64> = input.fills.iter().map(|row| row.oid.get()).collect();
    let rank = |detail: &OrderDetail| match detail.status {
        VenueStatus::Triggered | VenueStatus::Undocumented => 2u8,
        VenueStatus::Documented { class, .. } => u8::from(class.is_terminal()),
    };
    let mut groups: BTreeMap<u64, Vec<&OrderDetail>> = BTreeMap::new();
    for detail in input.orders {
        groups.entry(detail.oid.get()).or_default().push(detail);
    }
    let mut orders: Vec<(&OrderDetail, usize, bool)> = groups
        .values()
        .filter(|rows| rows.iter().any(|detail| detail.instrument))
        .filter_map(|rows| {
            let representative = *rows
                .iter()
                .max_by_key(|detail| (rank(detail), detail.status_ms))?;
            let terminal: BTreeSet<&str> = rows
                .iter()
                .filter(|detail| rank(detail) > 0)
                .map(|detail| detail.status.name())
                .collect();
            let coherent = terminal.len() <= 1
                && rows.iter().all(|detail| {
                    detail.instrument == representative.instrument
                        && detail.owner == representative.owner
                        && detail.has_cloid == representative.has_cloid
                        && detail.side == representative.side
                        && detail.original == representative.original
                        && detail.placed_ms == representative.placed_ms
                });
            let in_scope = filled_oids.contains(&representative.oid.get())
                || rows
                    .iter()
                    .any(|detail| detail.placed_ms >= start || detail.status_ms >= start);
            in_scope.then_some((representative, rows.len(), coherent))
        })
        .collect();
    orders.sort_by_key(|(detail, ..)| (detail.placed_ms, detail.oid.get()));
    let status_rows: usize = orders.iter().map(|(_, rows, _)| rows).sum();
    let ordinal: BTreeMap<u64, usize> = orders
        .iter()
        .enumerate()
        .map(|(index, (detail, ..))| (detail.oid.get(), index))
        .collect();
    let owner_of = |oid: ExchangeOrderId| {
        input
            .orders
            .iter()
            .find(|detail| detail.oid == oid)
            .map(|detail| detail.owner)
    };

    // 1. History start.
    let early_fills = input
        .snapshot_fills
        .iter()
        .filter(|row| row.time_ms() < start)
        .count();
    let early_funding = input
        .snapshot_funding
        .iter()
        .filter(|row| row.time_ms() < start)
        .count();
    let early_orders = input
        .orders
        .iter()
        .filter(|detail| detail.instrument && detail.status_ms < start)
        .count();
    let earliest = input.fills.iter().map(|row| row.time_ms).min();
    audit.checks.push(check(
        "history_start",
        pass_if(early_fills == 0 && early_funding == 0),
        format!(
            "stream snapshot rows before the history start: {early_fills} fills, {early_funding} \
             funding; BTC orders last updated before it: {early_orders}; earliest REST fill: {}",
            earliest.map_or_else(|| "none".to_owned(), iso)
        ),
    ));

    // 2. Stream snapshots against REST history.
    let rest: BTreeMap<_, &FillRow> = input
        .fills
        .iter()
        .map(|row| (row.execution_id(), row))
        .collect();
    let (mut matched, mut missing, mut differ) = (0, 0, 0);
    for row in input.snapshot_fills {
        if let FillObservation::Instrument(row) = row
            && row.time_ms >= start
        {
            match rest.get(&row.execution_id()) {
                Some(found) if **found == *row => matched += 1,
                Some(_) => differ += 1,
                None => missing += 1,
            }
        }
    }
    let funding_rest: BTreeMap<u64, &FundingRow> =
        input.funding.iter().map(|row| (row.time_ms, row)).collect();
    let (mut funding_matched, mut funding_other) = (0, 0);
    for row in input.snapshot_funding {
        if let FundingObservation::Instrument(row) = row
            && row.time_ms >= start
        {
            if funding_rest.get(&row.time_ms) == Some(&row) {
                funding_matched += 1;
            } else {
                funding_other += 1;
            }
        }
    }
    let compared = matched + missing + differ + funding_matched + funding_other;
    audit.checks.push(check(
        "snapshot_matches_rest",
        if compared == 0 {
            Verdict::NotApplicable
        } else {
            pass_if(missing + differ + funding_other == 0)
        },
        format!(
            "fills: {matched} identical, {missing} missing from REST, {differ} with another \
             payload; funding: {funding_matched} identical, {funding_other} missing or different"
        ),
    ));

    // 3. Fill identities.
    let tids: BTreeSet<u64> = input.fills.iter().map(|row| row.tid).collect();
    let hashes: BTreeSet<[u8; 32]> = input.fills.iter().map(|row| row.hash).collect();
    audit.checks.push(check(
        "fill_identity",
        if input.fills.is_empty() {
            Verdict::NotApplicable
        } else {
            pass_if(rest.len() == input.fills.len())
        },
        format!(
            "{} BTC fills, {} identities (oid << 64 | tid), {} distinct tid, {} distinct \
             transaction hashes, {} other-coin fills",
            input.fills.len(),
            rest.len(),
            tids.len(),
            hashes.len(),
            input.foreign_coin_fills
        ),
    ));

    // 4. Orders against fills.
    let mut per_order: BTreeMap<u64, (usize, u64)> = BTreeMap::new();
    for row in input.fills {
        let entry = per_order.entry(row.oid.get()).or_default();
        entry.0 += 1;
        entry.1 = entry.1.saturating_add(row.quantity.atoms());
    }
    let unlinked = per_order
        .keys()
        .filter(|oid| !ordinal.contains_key(oid))
        .count();
    let statuses: BTreeMap<u64, &Option<OrderDetail>> = input
        .statuses
        .iter()
        .map(|(oid, answer)| (oid.get(), answer))
        .collect();
    for (detail, rows, coherent) in &orders {
        let (fills, filled_atoms) = per_order.get(&detail.oid.get()).copied().unwrap_or((0, 0));
        let cumulative = detail.cumulative().map(|quantity| quantity.atoms());
        let consistent = *coherent
            && match detail.status {
                VenueStatus::Documented { class, .. } => {
                    cumulative == Some(filled_atoms)
                        && match class {
                            OrderClass::Filled => detail.remaining.map(|q| q.atoms()) == Some(0),
                            OrderClass::Rejected(_) => filled_atoms == 0,
                            OrderClass::Live | OrderClass::Canceled(_) => true,
                        }
                }
                VenueStatus::Triggered | VenueStatus::Undocumented => false,
            };
        let status_check = statuses.get(&detail.oid.get()).map(|answer| {
            answer.as_ref().is_some_and(|other| {
                other.status == detail.status
                    && other.original == detail.original
                    && other.remaining == detail.remaining
            })
        });
        audit.orders.push(OrderAudit {
            detail: **detail,
            status_rows: *rows,
            fills,
            filled_atoms,
            status_check,
            consistent,
        });
    }
    let inconsistent = audit
        .orders
        .iter()
        .filter(|order| !order.consistent)
        .count();
    let mut by_status: BTreeMap<&'static str, usize> = BTreeMap::new();
    for order in &audit.orders {
        *by_status.entry(order.detail.status.name()).or_default() += 1;
    }
    let by_status = by_status
        .iter()
        .map(|(name, count)| format!("{name} {count}"))
        .collect::<Vec<_>>()
        .join(", ");
    audit.checks.push(check(
        "order_fill_linkage",
        if orders.is_empty() && input.fills.is_empty() {
            Verdict::NotApplicable
        } else {
            pass_if(inconsistent == 0 && unlinked == 0)
        },
        format!(
            "{} BTC orders in scope from {status_rows} historicalOrders status rows ({}); \
             {inconsistent} with filled size, status history or status inconsistent with their \
             fills; {unlinked} fill orders missing from historicalOrders",
            orders.len(),
            if by_status.is_empty() {
                "-"
            } else {
                &by_status
            }
        ),
    ));

    // 5. orderStatus against historicalOrders.
    let checked = audit
        .orders
        .iter()
        .filter(|order| order.status_check.is_some())
        .count();
    let agreed = audit
        .orders
        .iter()
        .filter(|order| order.status_check == Some(true))
        .count();
    audit.checks.push(check(
        "order_status_by_oid",
        if checked == 0 {
            Verdict::NotApplicable
        } else {
            pass_if(agreed == checked)
        },
        format!(
            "{agreed} of {checked} checked orders agree (status, original and remaining size); \
             {} eligible, at most {MAX_STATUS_CHECKS} checked",
            input.status_candidates
        ),
    ));

    // 6. Position chain and realized PnL.
    let (ordered, breaks) = chain(input.fills);
    let flat_start = ordered
        .first()
        .is_none_or(|row| row.start_position.atoms() == 0);
    let mut cost = Some(Cost::FLAT);
    let mut position = 0i128;
    let mut recomputed: Option<i128> = Some(0);
    for row in &ordered {
        let foreign = owner_of(row.oid).is_none_or(|owner| owner == Owner::Foreign);
        position = position.saturating_add(signed(row));
        let realized = cost
            .as_mut()
            .and_then(|cost| cost.apply(signed(row), i128::from(row.price.atoms())));
        if realized.is_none() {
            cost = None;
        }
        recomputed = recomputed
            .zip(realized)
            .and_then(|(total, value)| total.checked_add(rounded(value)?));
        let venue = row.closed_pnl.atoms();
        let fee = row.fee.atoms();
        let pnl = match realized {
            None => PnlMatch::Unavailable,
            Some(value) if within(venue, value, PNL_TOLERANCE_ATOMS) == Some(true) => {
                PnlMatch::Gross
            }
            Some((numerator, denominator)) => {
                let net = fee
                    .checked_mul(denominator)
                    .and_then(|fee| numerator.checked_sub(fee));
                match net.map(|net| within(venue, (net, denominator), PNL_TOLERANCE_ATOMS)) {
                    Some(Some(true)) => PnlMatch::NetOfFee,
                    _ => PnlMatch::Differs,
                }
            }
        };
        let notional = i128::from(row.price.atoms()).checked_mul(i128::from(row.quantity.atoms()));
        audit.fees = audit.fees.saturating_add(fee);
        audit.venue_pnl = audit.venue_pnl.saturating_add(venue);
        audit.fills.push(FillAudit {
            row: *row,
            order: ordinal.get(&row.oid.get()).copied(),
            foreign,
            end_position: position,
            realized,
            pnl,
            fee_rate: fee
                .checked_mul(1_000_000_000)
                .zip(notional)
                .and_then(|(scaled, notional)| scaled.checked_div(notional)),
        });
    }
    audit.recomputed_pnl = recomputed;
    audit.checks.push(check(
        "position_chain",
        if ordered.is_empty() {
            Verdict::NotApplicable
        } else {
            pass_if(breaks == 0 && flat_start)
        },
        format!(
            "first fill starts {}; {breaks} continuity breaks between a fill's start position and \
             the previous fill's end; chain end {}",
            if flat_start {
                "flat"
            } else {
                "from a non-zero position"
            },
            quantity(position)
        ),
    ));
    let sources = input
        .positions
        .iter()
        .map(|(name, value)| format!("{name} {}", quantity(value.atoms())))
        .collect::<Vec<_>>()
        .join("; ");
    audit.checks.push(check(
        "final_position",
        pass_if(
            input
                .positions
                .iter()
                .all(|(_, value)| value.atoms() == position),
        ),
        format!(
            "chain end {}; {sources}; open orders {}",
            quantity(position),
            input
                .open_orders
                .map_or_else(|| "unknown".to_owned(), |count| count.to_string())
        ),
    ));

    let counted = |kind: PnlMatch| audit.fills.iter().filter(|fill| fill.pnl == kind).count();
    let (gross, net, differs, unavailable) = (
        counted(PnlMatch::Gross),
        counted(PnlMatch::NetOfFee),
        counted(PnlMatch::Differs),
        counted(PnlMatch::Unavailable),
    );
    audit.checks.push(check(
        "realized_pnl",
        if audit.fills.is_empty() {
            Verdict::NotApplicable
        } else {
            pass_if(differs == 0 && unavailable == 0)
        },
        format!(
            "venue closedPnl total {}; independent average-cost recomputation {}; per fill: \
             {gross} gross match, {net} match net of fee, {differs} differ, {unavailable} \
             overflow; tolerance {} per fill",
            usdc(audit.venue_pnl),
            audit
                .recomputed_pnl
                .map_or_else(|| "overflow".to_owned(), usdc),
            usdc(PNL_TOLERANCE_ATOMS)
        ),
    ));

    // 7. Fees.
    let range = |taker: bool| {
        let rates: Vec<i128> = audit
            .fills
            .iter()
            .filter(|fill| fill.row.crossed == taker)
            .filter_map(|fill| fill.fee_rate)
            .collect();
        rates.iter().min().copied().zip(rates.iter().max().copied())
    };
    let (taker, maker) = (range(true), range(false));
    let consistent = |range: Option<(i128, i128)>| {
        range.is_none_or(|(low, high)| high - low <= FEE_RATE_TOLERANCE)
    };
    let describe = |range: Option<(i128, i128)>| {
        range.map_or_else(
            || "none".to_owned(),
            |(low, high)| format!("{} to {} ppm", milli(low), milli(high)),
        )
    };
    audit.checks.push(check(
        "fee_rates",
        if audit.fills.is_empty() {
            Verdict::NotApplicable
        } else {
            pass_if(consistent(taker) && consistent(maker))
        },
        format!(
            "total fees {} USDC (fee token USDC on every fill); taker {}; maker {}; consistency \
             within {} ppm per class; the fee schedule itself is not validated",
            usdc(audit.fees),
            describe(taker),
            describe(maker),
            milli(FEE_RATE_TOLERANCE)
        ),
    ));

    // 8. Funding against the position.
    for row in input.funding {
        let tied = input.fills.iter().any(|fill| fill.time_ms == row.time_ms);
        let before = input.fills.iter().filter(|fill| fill.time_ms < row.time_ms);
        let chain_position = (!tied).then(|| before.clone().map(signed).sum::<i128>());
        let foreign_position = row.position.atoms() != 0
            && before
                .clone()
                .all(|fill| owner_of(fill.oid).is_none_or(|owner| owner == Owner::Foreign));
        audit.funding_total = audit.funding_total.saturating_add(row.amount.atoms());
        audit.funding.push(FundingAudit {
            row: *row,
            chain_position,
            foreign_position,
        });
    }
    let funding_mismatch = audit
        .funding
        .iter()
        .filter(|entry| entry.chain_position != Some(entry.row.position.atoms()))
        .count();
    audit.checks.push(check(
        "funding_position",
        if audit.funding.is_empty() {
            Verdict::NotApplicable
        } else {
            pass_if(funding_mismatch == 0)
        },
        format!(
            "{} BTC settlements totalling {} USDC (positive received); {funding_mismatch} with a \
             venue position different from the fill chain; {} other-coin settlements",
            audit.funding.len(),
            usdc(audit.funding_total),
            input.foreign_coin_funding
        ),
    ));

    // 9. Foreign classification.
    let engine_orders = groups
        .values()
        .filter(|rows| {
            rows.iter()
                .any(|detail| matches!(detail.owner, Owner::Ours(_)))
        })
        .count();
    let with_cloid = orders
        .iter()
        .filter(|(detail, ..)| detail.has_cloid)
        .count();
    let foreign_fills = audit.fills.iter().filter(|fill| fill.foreign).count();
    let engine_fills = audit.fills.len() - foreign_fills;
    let foreign_funding = audit
        .funding
        .iter()
        .filter(|entry| entry.foreign_position)
        .count();
    audit.checks.push(check(
        "foreign_classification",
        pass_if(engine_orders == 0 && engine_fills == 0 && input.stream_engine_rows == 0),
        format!(
            "engine rows: {engine_orders} orders, {engine_fills} fills, {} live stream rows \
             (expected 0: the engine submitted no order); foreign: {} orders ({with_cloid} with \
             another client identifier), {foreign_fills} fills, {foreign_funding} of {} funding \
             settlements on a position built by foreign fills; none applied",
            input.stream_engine_rows,
            orders.len(),
            audit.funding.len()
        ),
    ));

    // 10. Window stability.
    audit.checks.push(match input.stability {
        None => check(
            "window_stability",
            Verdict::NotApplicable,
            "final acquisition unavailable".to_owned(),
        ),
        Some(stability) => {
            let traded = stability.added > 0 || stability.live_financial_rows > 0;
            check(
                "window_stability",
                pass_if(
                    stability.history_changed == 0
                        && stability.unexplained == 0
                        && stability.live_unconfirmed == 0
                        && stability.passes_equal
                        && stability.initial_position_consistent
                        && (traded || stability.snapshots_equal),
                ),
                format!(
                    "initial history rows changed or missing in the final one: {}; rows added in \
                     the window: {} ({} not received live with the same payload); live rows \
                     missing from the final history: {}; pass A equals pass B: {}; initial \
                     position on the initial chain: {}; positions and open orders {} (required \
                     equal only without trading); live financial rows: {}",
                    stability.history_changed,
                    stability.added,
                    stability.unexplained,
                    stability.live_unconfirmed,
                    stability.passes_equal,
                    stability.initial_position_consistent,
                    if stability.snapshots_equal {
                        "equal"
                    } else {
                        "different"
                    },
                    stability.live_financial_rows
                ),
            )
        }
    });
    audit
}

impl Audit {
    pub fn failures(&self) -> usize {
        self.checks
            .iter()
            .filter(|check| check.verdict == Verdict::Fail)
            .count()
    }

    /// Checks and totals: no identifier, address or per-fill value.
    pub fn summary(&self) -> String {
        let mut text = String::new();
        for check in &self.checks {
            let _ = writeln!(
                text,
                "  {:<23} {:<4} {}",
                check.name,
                check.verdict.as_str(),
                check.note
            );
        }
        let net = self
            .venue_pnl
            .saturating_sub(self.fees)
            .saturating_add(self.funding_total);
        let _ = writeln!(
            text,
            "  totals: venue closedPnl {} - fees {} + funding {} = net trading result {} USDC",
            usdc(self.venue_pnl),
            usdc(self.fees),
            usdc(self.funding_total),
            usdc(net)
        );
        if let Some(value) = self.account_value {
            let _ = writeln!(
                text,
                "  account value {} USDC; account value minus net trading result {} USDC (the \
                 owner compares it with the funded amount)",
                usdc(value),
                usdc(value.saturating_sub(net))
            );
        }
        let _ = writeln!(
            text,
            "  audit: {} checks, {} failed",
            self.checks.len(),
            self.failures()
        );
        text
    }

    /// Per-order, per-fill and per-settlement rows for the owner. Ordinals
    /// replace venue identifiers; no address, order id, trade id or hash.
    pub fn detail(&self) -> String {
        let mut text = String::new();
        let _ = writeln!(text, "orders (BTC, placement order):");
        for (index, order) in self.orders.iter().enumerate() {
            let detail = &order.detail;
            let _ = writeln!(
                text,
                "  O{} placed {} {} {} limit {} orig {} remaining {}{}{} status {} at {}; fills {} \
                 ({}); status rows {}; consistent {}; orderStatus {}",
                index + 1,
                iso(detail.placed_ms),
                side(detail.side),
                if detail.has_cloid {
                    "cloid"
                } else {
                    "no-cloid"
                },
                detail
                    .limit_price
                    .map_or_else(|| "?".to_owned(), |p| price(p.atoms())),
                detail
                    .original
                    .map_or_else(|| "?".to_owned(), |q| quantity(i128::from(q.atoms()))),
                detail
                    .remaining
                    .map_or_else(|| "?".to_owned(), |q| quantity(i128::from(q.atoms()))),
                if detail.reduce_only {
                    " reduce-only"
                } else {
                    ""
                },
                if detail.trigger { " trigger" } else { "" },
                detail.status.name(),
                iso(detail.status_ms),
                order.fills,
                quantity(i128::from(order.filled_atoms)),
                order.status_rows,
                if order.consistent { "yes" } else { "NO" },
                match order.status_check {
                    None => "not checked",
                    Some(true) => "agrees",
                    Some(false) => "DISAGREES",
                }
            );
        }
        let _ = writeln!(text, "fills (chain order):");
        for (index, fill) in self.fills.iter().enumerate() {
            let row = &fill.row;
            let _ = writeln!(
                text,
                "  F{} {} {} {} {} @ {} {} fee {} ({} ppm) start {} end {} closedPnl {} \
                 recomputed {} {}",
                index + 1,
                iso(row.time_ms),
                fill.order
                    .map_or_else(|| "O?".to_owned(), |order| format!("O{}", order + 1)),
                side(row.side),
                quantity(i128::from(row.quantity.atoms())),
                price(row.price.atoms()),
                if row.crossed { "taker" } else { "maker" },
                usdc(row.fee.atoms()),
                fill.fee_rate.map_or_else(|| "?".to_owned(), milli),
                quantity(row.start_position.atoms()),
                quantity(fill.end_position),
                usdc(row.closed_pnl.atoms()),
                fill.realized
                    .and_then(rounded)
                    .map_or_else(|| "overflow".to_owned(), usdc),
                match fill.pnl {
                    PnlMatch::Gross => "match",
                    PnlMatch::NetOfFee => "match net of fee",
                    PnlMatch::Differs => "DIFFERS",
                    PnlMatch::Unavailable => "unavailable",
                }
            );
        }
        let _ = writeln!(text, "funding (BTC):");
        for (index, entry) in self.funding.iter().enumerate() {
            let _ = writeln!(
                text,
                "  U{} {} position {} (fill chain {}) amount {} USDC{}",
                index + 1,
                iso(entry.row.time_ms),
                quantity(entry.row.position.atoms()),
                entry
                    .chain_position
                    .map_or_else(|| "tied".to_owned(), quantity),
                usdc(entry.row.amount.atoms()),
                if entry.foreign_position {
                    "; foreign position"
                } else {
                    ""
                }
            );
        }
        text
    }
}

const fn side(side: Side) -> &'static str {
    match side {
        Side::Buy => "buy",
        Side::Sell => "sell",
    }
}

/// Fixed-point text, trailing zeros trimmed.
pub fn scaled(atoms: i128, decimals: u32) -> String {
    let unit = 10i128.pow(decimals);
    let sign = if atoms < 0 { "-" } else { "" };
    let magnitude = atoms.unsigned_abs();
    let unit = unit.unsigned_abs();
    let fraction = format!("{:0width$}", magnitude % unit, width = decimals as usize);
    let fraction = fraction.trim_end_matches('0');
    if fraction.is_empty() {
        format!("{sign}{}", magnitude / unit)
    } else {
        format!("{sign}{}.{fraction}", magnitude / unit)
    }
}

pub fn usdc(atoms: i128) -> String {
    scaled(atoms, 12)
}

pub fn quantity(atoms: i128) -> String {
    scaled(atoms, 6)
}

pub(super) fn price(atoms: u64) -> String {
    scaled(i128::from(atoms), 6)
}

fn milli(value: i128) -> String {
    scaled(value, 3)
}

/// UTC ISO-8601 with milliseconds (civil-from-days, proleptic Gregorian).
pub fn iso(ms: u64) -> String {
    let days = (ms / 86_400_000) as i64;
    let rest = ms % 86_400_000;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        rest / 3_600_000,
        rest / 60_000 % 60,
        rest / 1_000 % 60,
        rest % 1_000
    )
}

#[cfg(test)]
#[path = "audit_tests.rs"]
mod tests;
