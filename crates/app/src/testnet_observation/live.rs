//! Live qualification of the read-only campaign (Lot 08-C-R3, plan
//! revision 6).
//!
//! Pure functions. The owner trades manually in the Testnet interface during
//! the observation window; this module checks the owner's preconditions
//! before the sequence is announced, then that what the account stream
//! delivered live agrees with what the venue reports afterwards: the account
//! mode, the perps collateral and its change, live order updates against
//! `historicalOrders` in both directions and field by field, live fills against the final REST
//! history in both directions, the streamed positions against the window's
//! fill chain, live funding when the schedule expects a settlement, and the
//! coverage of the manual sequence by events after T0. A final verdict
//! qualifies the campaign only when every required check passes. Every order
//! in the window is the owner's: nothing here builds an engine input.

use super::audit::{Check, Verdict, check, iso, pass_if, price, quantity, usdc};
use crate::account_data::Acquired;
use mm_domain::{Price, Quantity, Rounding, Side};
use mm_hyperliquid::account_stream::Evidence;
use mm_hyperliquid::detail::{OrderDetail, VenueStatus};
use mm_hyperliquid::perpetual_constraints;
use mm_hyperliquid::private::{
    AccountMode, AccountState, FillObservation, FillRow, FundingObservation, FundingRow,
    OrderClass, OrderRow, Owner,
};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

/// 0.000001 USDC in 10^-12 atoms: the venue's money precision.
pub const MONEY_TOLERANCE_ATOMS: i128 = 1_000_000;
/// Live rows kept per channel. More rows fail the coverage check.
pub const MAX_LIVE_ROWS: usize = 4_096;
/// Venue times within this distance of a reference time (the connection or
/// T0) are boundary events: neither live nor historical with certainty.
pub const BOUNDARY_MS: u64 = 2_000;
/// 1 USDC in 10^-12 atoms.
const USDC: i128 = 1_000_000_000_000;
/// Hyperliquid's minimum order value, 10 USDC (10^-12 USDC).
pub const MIN_ORDER_VALUE: i128 = 10 * USDC;
/// Every manual order must reach this share of the minimum order value
/// (percent) at the prices read before T0, so that a price move before the
/// step keeps it valid.
pub const ORDER_VALUE_MARGIN_PERCENT: i128 = 120;
/// The withdrawable collateral must cover this share of the largest
/// position's notional at the best ask (percent): the whole notional, as at
/// 1x leverage, plus 10% for fees and price moves.
pub const COLLATERAL_COVER_PERCENT: i128 = 110;
/// The S1 limit price is at most this share of the best bid (percent),
/// rounded down to a valid venue price.
pub const S1_PRICE_PERCENT: u64 = 90;
/// A settlement is expected when the hold covers a full hour with this much
/// time after it, and it must carry a venue time within this distance after
/// the hour.
pub const FUNDING_MARGIN_MS: u64 = 60_000;

/// The owner's manual sequence, in seconds after T0. The command prints the
/// absolute times on standard error; it never performs any of these actions
/// itself.
pub const MANUAL_SEQUENCE: [(u64, &str); 5] = [
    (
        30,
        "S1 place a resting limit BUY of 0.0003 BTC (GTC, not post-only) at the printed S1 price",
    ),
    (90, "S2 cancel the S1 order"),
    (120, "S3 market BUY 0.0006 BTC"),
    (
        180,
        "S4 market SELL 0.0003 BTC (0.0003 BTC long remains); S5 hold it, through the next full \
         hour if it comes before S6",
    ),
    (
        480,
        "S6 market close the whole BTC position (reduce-only), then check that no BTC order is \
         open",
    ),
];
/// Index of S4 (the hold starts) and S6 (the hold ends) in
/// [`MANUAL_SEQUENCE`].
const HOLD: (usize, usize) = (3, 4);
/// The orders of the sequence: step, side and size in quantity atoms
/// (10^-6 BTC). S1 is priced at the S1 price, buys at the best ask, sells
/// at the best bid.
pub const MANUAL_ORDERS: [(&str, Side, u64); 4] = [
    ("S1", Side::Buy, 300),
    ("S3", Side::Buy, 600),
    ("S4", Side::Sell, 300),
    ("S6", Side::Sell, 300),
];
/// The largest position the sequence holds (quantity atoms).
pub const MAX_POSITION_ATOMS: u64 = 600;
/// Every manual action ends this long after T0.
pub const MANUAL_END_S: u64 = 510;
/// The manual sequence must end this long before the window closes.
pub const MANUAL_MARGIN_S: u64 = 60;
// The initial acquisition may take up to 30 s of the longest (600 s) window.
const _: () = assert!(30 + MANUAL_END_S + MANUAL_MARGIN_S <= 600);

/// The first full hour strictly after `ms`.
pub const fn next_hour(ms: u64) -> u64 {
    (ms / 3_600_000 + 1) * 3_600_000
}

/// Position of a venue time against a reference time.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Timing {
    /// More than [`BOUNDARY_MS`] before the reference.
    Historical,
    Boundary,
    /// More than [`BOUNDARY_MS`] after the reference.
    Live,
}

pub const fn timing(time_ms: u64, reference_ms: u64) -> Timing {
    if time_ms.saturating_add(BOUNDARY_MS) < reference_ms {
        Timing::Historical
    } else if time_ms > reference_ms.saturating_add(BOUNDARY_MS) {
        Timing::Live
    } else {
        Timing::Boundary
    }
}

/// Venue time of an `orderUpdates` row: its status time, else its
/// placement time.
pub fn order_time(row: &OrderRow) -> u64 {
    row.status_ms.unwrap_or(row.placed_ms)
}

/// The fields `live_orders` compares between the last live `orderUpdates`
/// row of an order and its `historicalOrders` row, in report order (Lot
/// 08-C-R3 finding R3-F1). The order identifier is the join key.
pub const ORDER_FIELDS: [&str; 9] = [
    "status",
    "side",
    "owner",
    "instrument",
    "placement time",
    "status time",
    "limit price",
    "original size",
    "remaining size",
];

/// The outcome of one compared field.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Field {
    Agrees,
    Differs,
    /// Not decoded on one side or both. Never an agreement, never zero.
    Unavailable,
}

fn field<T: PartialEq>(live: Option<T>, history: Option<T>) -> Field {
    match (live, history) {
        (Some(live), Some(history)) if live == history => Field::Agrees,
        (Some(_), Some(_)) => Field::Differs,
        _ => Field::Unavailable,
    }
}

/// Compares every field both sources decode, in [`ORDER_FIELDS`] order.
/// The live limit price and sizes are the row's validated values for our
/// orders and its observed values otherwise: the adapter keeps placeholders
/// in a foreign row's engine fields, which are never compared. A status
/// the history does not classify (triggered, undocumented) is unavailable.
pub fn compare_order(row: &OrderRow, detail: &OrderDetail) -> [Field; 9] {
    let observed = row.venue_values();
    [
        field(Some(row.class), detail.status.class()),
        field(Some(row.side), Some(detail.side)),
        field(Some(row.owner), Some(detail.owner)),
        field(Some(row.instrument), Some(detail.instrument)),
        field(Some(row.placed_ms), Some(detail.placed_ms)),
        field(row.status_ms, Some(detail.status_ms)),
        field(observed.map(|values| values.price), detail.limit_price),
        field(observed.map(|values| values.original), detail.original),
        field(observed.map(|values| values.remaining), detail.remaining),
    ]
}

/// The stream rows the live qualification reads, each channel bounded by
/// [`MAX_LIVE_ROWS`]: instrument `orderUpdates` rows, instrument fill and
/// settlement update rows (snapshots are history, not live), and the
/// streamed BTC positions with their wall receipt time. A full channel sets
/// `overflow`, which fails the coverage check.
#[derive(Clone, Debug, Default)]
pub struct LiveRows {
    pub orders: Vec<OrderRow>,
    pub fills: Vec<FillRow>,
    pub funding: Vec<FundingRow>,
    pub positions: Vec<(u64, i128)>,
    pub overflow: bool,
}

/// Appends `value` unless `rows` is full; a full channel sets `overflow`.
fn keep<T>(rows: &mut Vec<T>, value: T, overflow: &mut bool) {
    if rows.len() < MAX_LIVE_ROWS {
        rows.push(value);
    } else {
        *overflow = true;
    }
}

impl LiveRows {
    /// Keeps the rows of one normalized frame received at `wall_ms`.
    pub fn collect(&mut self, evidence: &Evidence, wall_ms: u64) {
        match evidence {
            Evidence::Orders(rows) => {
                for row in rows.iter().filter(|row| row.instrument) {
                    keep(&mut self.orders, *row, &mut self.overflow);
                }
            }
            Evidence::Fills {
                snapshot: false,
                rows,
            } => {
                for row in rows {
                    if let FillObservation::Instrument(fill) = row {
                        keep(&mut self.fills, *fill, &mut self.overflow);
                    }
                }
            }
            Evidence::Funding {
                snapshot: false,
                rows,
            } => {
                for row in rows {
                    if let FundingObservation::Instrument(funding) = row {
                        keep(&mut self.funding, *funding, &mut self.overflow);
                    }
                }
            }
            Evidence::Account(state) => keep(
                &mut self.positions,
                (wall_ms, state.position.atoms()),
                &mut self.overflow,
            ),
            Evidence::Fills { .. }
            | Evidence::Funding { .. }
            | Evidence::UserEventDuplicate
            | Evidence::NonUserCancel(_) => {}
        }
    }
}

/// What the precondition gate reads before announcing T0.
pub struct Readiness<'a> {
    /// The initial acquisition, or its error.
    pub acquired: Result<&'a Acquired, String>,
    /// The last `allDexsClearinghouseState` frame.
    pub streamed: Option<AccountState>,
    /// No stream fault, coordinator neither fenced nor disconnected, live
    /// rows within limits; else the cause.
    pub stream: Result<(), String>,
    /// Wall milliseconds now (the candidate T0) and at the window end.
    pub now_ms: u64,
    pub window_end_ms: u64,
    /// Best bid and ask of the first public book.
    pub book: Option<(Price, Price)>,
    /// `szDecimals` of BTC.
    pub size_decimals: u8,
}

/// The announced manual schedule.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Schedule {
    pub t0_ms: u64,
    /// Every manual action ends by this time.
    pub stop_ms: u64,
    pub window_end_ms: u64,
    /// The S1 limit price, valid on the venue.
    pub s1_price: Price,
    /// Order values of S1, S3, S4 and S6 at the prices read before T0
    /// (10^-12 USDC).
    pub values: [i128; 4],
    /// The withdrawable collateral the sequence requires (10^-12 USDC).
    pub required_collateral: i128,
    /// The full hour the hold covers, when a settlement is expected.
    pub funding_hour: Option<u64>,
}

impl Schedule {
    pub const fn at(&self, offset_s: u64) -> u64 {
        self.t0_ms + offset_s * 1_000
    }
}

/// The value of `size` atoms at `price` (10^-12 USDC).
const fn value(price: Price, size: u64) -> i128 {
    price.atoms() as i128 * size as i128
}

/// The full hour a hold that starts at `t0_ms` covers, when the schedule
/// expects a settlement in it.
pub const fn expected_settlement(t0_ms: u64) -> Option<u64> {
    let hold_start = t0_ms + MANUAL_SEQUENCE[HOLD.0].0 * 1_000;
    let hold_end = t0_ms + MANUAL_SEQUENCE[HOLD.1].0 * 1_000;
    let hour = next_hour(hold_start);
    if hour + FUNDING_MARGIN_MS <= hold_end {
        Some(hour)
    } else {
        None
    }
}

/// The precondition gate. Every condition is checked; the schedule exists
/// only when all hold, and the command announces T0 only then.
#[allow(clippy::too_many_lines)]
pub fn readiness(input: &Readiness<'_>) -> (Check, Option<Schedule>) {
    let mut failed: Vec<String> = Vec::new();
    let mut fail = |condition: bool, text: String| {
        if !condition {
            failed.push(text);
        }
    };
    let mut notes: Vec<String> = Vec::new();

    // Account: standard mode, flat on every coin, no open order, stable.
    match &input.acquired {
        Err(error) => fail(false, format!("initial acquisition failed ({error})")),
        Ok(acquired) => {
            fail(
                acquired.mode == AccountMode::Standard,
                format!(
                    "account mode {} is not standard (\"disabled\")",
                    acquired.mode.wire()
                ),
            );
            let positions = [
                acquired.first.position.atoms(),
                acquired.second.position.atoms(),
                acquired.account.position.atoms(),
            ];
            fail(
                positions.iter().all(|value| *value == 0),
                "a BTC position is open in the initial acquisition".to_owned(),
            );
            fail(
                acquired.first.foreign_positions == 0
                    && acquired.second.foreign_positions == 0
                    && acquired.account.foreign_positions == 0,
                "a position on another coin or DEX is open in the initial acquisition".to_owned(),
            );
            fail(
                acquired.first.ours.is_empty()
                    && acquired.second.ours.is_empty()
                    && acquired.first.foreign_orders == 0
                    && acquired.second.foreign_orders == 0,
                "an order is open (any coin) in the initial acquisition".to_owned(),
            );
            fail(
                acquired.first == acquired.second,
                "pass A differs from pass B: the account changed during the acquisition".to_owned(),
            );
            notes.push(format!(
                "mode {}; account value {} USDC; withdrawable {} USDC",
                acquired.mode.wire(),
                usdc(acquired.account.account_value.atoms()),
                usdc(acquired.account.withdrawable.atoms())
            ));
        }
    }
    match input.streamed {
        None => fail(false, "no account stream state received".to_owned()),
        Some(state) => fail(
            state.position.atoms() == 0 && state.foreign_positions == 0,
            "the account stream shows an open position".to_owned(),
        ),
    }
    if let Err(cause) = &input.stream {
        fail(false, format!("account stream unhealthy ({cause})"));
    }

    // Time: the whole sequence and its margin before the window closes.
    let stop_ms = input.now_ms + MANUAL_END_S * 1_000;
    fail(
        stop_ms + MANUAL_MARGIN_S * 1_000 <= input.window_end_ms,
        format!(
            "the window closes at {}, too early for the sequence and its {MANUAL_MARGIN_S} s margin",
            iso(input.window_end_ms)
        ),
    );

    // Prices, sizes, order values and collateral.
    let mut planned = None;
    match input.book {
        None => fail(false, "no public book".to_owned()),
        Some((bid, ask)) if bid >= ask => fail(false, "crossed public book".to_owned()),
        Some((bid, ask)) => match perpetual_constraints(
            mm_domain::InstrumentId::new(1).expect("nonzero"),
            input.size_decimals,
            None,
        ) {
            Err(_) => fail(false, "invalid BTC size decimals".to_owned()),
            Ok(rules) => {
                let target = bid.atoms() / 100 * S1_PRICE_PERCENT;
                match rules.price.normalize(target, Rounding::Down) {
                    Err(_) => fail(false, "no valid S1 price".to_owned()),
                    Ok(s1) => {
                        fail(
                            s1 < bid && rules.price.is_valid(s1),
                            "the S1 price would not rest below the best bid".to_owned(),
                        );
                        let minimum = MIN_ORDER_VALUE * ORDER_VALUE_MARGIN_PERCENT / 100;
                        let mut values = [0; 4];
                        for (slot, (step, side, size)) in values.iter_mut().zip(MANUAL_ORDERS) {
                            let price = match (step, side) {
                                ("S1", _) => s1,
                                (_, Side::Buy) => ask,
                                (_, Side::Sell) => bid,
                            };
                            *slot = value(price, size);
                            fail(
                                rules.quantity.is_valid(Quantity::from_atoms(size)),
                                format!("{step} size is not a multiple of the size step"),
                            );
                            fail(
                                *slot >= minimum,
                                format!(
                                    "{step} order value {} USDC is below {} USDC (minimum order \
                                     value with margin)",
                                    usdc(*slot),
                                    usdc(minimum)
                                ),
                            );
                        }
                        let required =
                            value(ask, MAX_POSITION_ATOMS) * COLLATERAL_COVER_PERCENT / 100;
                        if let Ok(acquired) = &input.acquired {
                            let withdrawable = acquired.account.withdrawable.atoms();
                            fail(
                                withdrawable >= required
                                    && acquired.account.account_value.atoms() > 0,
                                format!(
                                    "withdrawable {} USDC is below the required {} USDC",
                                    usdc(withdrawable),
                                    usdc(required)
                                ),
                            );
                        }
                        notes.push(format!(
                            "S1 price {} (at most {S1_PRICE_PERCENT}% of the best bid {}); order \
                             values {} USDC; required withdrawable {} USDC",
                            quantity(i128::from(s1.atoms())),
                            quantity(i128::from(bid.atoms())),
                            values.map(usdc).join(" / "),
                            usdc(required)
                        ));
                        planned = Some((s1, values, required));
                    }
                }
            }
        },
    }

    let schedule = match planned {
        Some((s1_price, values, required_collateral)) if failed.is_empty() => Some(Schedule {
            t0_ms: input.now_ms,
            stop_ms,
            window_end_ms: input.window_end_ms,
            s1_price,
            values,
            required_collateral,
            funding_hour: expected_settlement(input.now_ms),
        }),
        _ => None,
    };
    let note = match &schedule {
        Some(schedule) => format!(
            "all hold at T0 {}: standard mode, flat on every coin, no open order, pass A equal to \
             pass B, healthy stream, sequence ends {MANUAL_MARGIN_S} s or more before the window \
             closes, venue-valid S1 price, sizes and order values, sufficient collateral; {}; \
             settlement {}",
            iso(schedule.t0_ms),
            notes.join("; "),
            schedule.funding_hour.map_or_else(
                || "not expected".to_owned(),
                |hour| format!("expected at {}", iso(hour))
            )
        ),
        None => format!(
            "T0 not announced: {}{}",
            if failed.is_empty() {
                "no schedule".to_owned()
            } else {
                failed.join("; ")
            },
            if notes.is_empty() {
                String::new()
            } else {
                format!(" ({})", notes.join("; "))
            }
        ),
    };
    (
        check("preconditions", pass_if(schedule.is_some()), note),
        schedule,
    )
}

/// Perps collateral and BTC position of one acquisition (10^-12 USDC and
/// quantity atoms).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Collateral {
    pub account_value: i128,
    pub withdrawable: i128,
    pub position: i128,
}

/// Rows of the final REST history that the initial one did not hold, and
/// their reconciliation with the rows received live.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Reconciliation {
    /// Initial rows absent from the final history or with another payload.
    pub history_changed: usize,
    pub added_fills: Vec<FillRow>,
    pub added_funding: Vec<FundingRow>,
    /// Added rows not received live with the same payload.
    pub unexplained: usize,
    /// Live rows from the history start absent from the final history or
    /// with another payload.
    pub live_unconfirmed: usize,
}

/// Compares the initial and final REST histories with the live rows. Fills
/// are identified by execution identifier, settlements by time.
pub fn reconcile(
    history_start_ms: u64,
    initial: (&[FillRow], &[FundingRow]),
    last: (&[FillRow], &[FundingRow]),
    live: (&[FillRow], &[FundingRow]),
) -> Reconciliation {
    let fills = |rows: &[FillRow]| -> BTreeMap<_, FillRow> {
        rows.iter().map(|row| (row.execution_id(), *row)).collect()
    };
    let funding = |rows: &[FundingRow]| -> BTreeMap<u64, FundingRow> {
        rows.iter().map(|row| (row.time_ms, *row)).collect()
    };
    let (first_fills, last_fills, live_fills) = (fills(initial.0), fills(last.0), fills(live.0));
    let (first_funding, last_funding, live_funding) =
        (funding(initial.1), funding(last.1), funding(live.1));
    let mut result = Reconciliation {
        history_changed: first_fills
            .iter()
            .filter(|(id, row)| last_fills.get(id) != Some(row))
            .count()
            + first_funding
                .iter()
                .filter(|(time, row)| last_funding.get(time) != Some(row))
                .count(),
        ..Reconciliation::default()
    };
    for (id, row) in &last_fills {
        if !first_fills.contains_key(id) {
            result.added_fills.push(*row);
            if live_fills.get(id) != Some(row) {
                result.unexplained += 1;
            }
        }
    }
    for (time, row) in &last_funding {
        if !first_funding.contains_key(time) {
            result.added_funding.push(*row);
            if live_funding.get(time) != Some(row) {
                result.unexplained += 1;
            }
        }
    }
    result.live_unconfirmed = live_fills
        .iter()
        .filter(|(_, row)| row.time_ms >= history_start_ms)
        .filter(|(id, row)| last_fills.get(id) != Some(row))
        .count()
        + live_funding
            .iter()
            .filter(|(time, _)| **time >= history_start_ms)
            .filter(|(time, row)| last_funding.get(time) != Some(row))
            .count();
    result
}

/// The window's fill chain: the added fills ordered by venue time and, at
/// equal times, by start-position linkage from the initial position.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Chain {
    /// The initial position, then the position after each fill, with the
    /// fill's venue time (the initial point carries 0).
    pub points: Vec<(u64, i128)>,
    /// Fills whose start position is not the running position.
    pub broken: usize,
}

impl Chain {
    pub fn build(initial: i128, rows: &[FillRow]) -> Self {
        let mut rows = rows.to_vec();
        rows.sort_by_key(|row| (row.time_ms, row.tid));
        let mut chain = Self {
            points: vec![(0, initial)],
            broken: 0,
        };
        let mut current = initial;
        let mut start = 0;
        while start < rows.len() {
            let time = rows[start].time_ms;
            let end = start
                + rows[start..]
                    .iter()
                    .take_while(|row| row.time_ms == time)
                    .count();
            let mut group: Vec<FillRow> = rows[start..end].to_vec();
            while !group.is_empty() {
                let index = group
                    .iter()
                    .position(|row| row.start_position.atoms() == current)
                    .unwrap_or_else(|| {
                        chain.broken += 1;
                        0
                    });
                let row = group.remove(index);
                current = row.start_position.atoms() + signed(&row);
                chain.points.push((row.time_ms, current));
            }
            start = end;
        }
        chain
    }

    pub fn end(&self) -> i128 {
        self.points.last().map_or(0, |(_, position)| *position)
    }

    /// The position after every fill strictly before `time_ms`.
    pub fn at(&self, time_ms: u64) -> i128 {
        self.points
            .iter()
            .enumerate()
            .rfind(|(index, (time, _))| *index == 0 || *time < time_ms)
            .map_or(0, |(_, (_, position))| *position)
    }

    /// Streamed positions that do not follow the chain: each must equal a
    /// chain point at or after the previous match (repeats and skipped
    /// points allowed, never backwards).
    pub fn off_walk(&self, streamed: &[(u64, i128)]) -> usize {
        let mut cursor = 0;
        let mut off = 0;
        for (_, position) in streamed {
            match self.points[cursor..]
                .iter()
                .position(|(_, point)| point == position)
            {
                Some(step) => cursor += step,
                None => off += 1,
            }
        }
        off
    }
}

/// Everything the live qualification compares.
pub struct LiveInputs<'a> {
    pub history_start_ms: u64,
    /// Wall time of the account connection: rows with a venue time more
    /// than [`BOUNDARY_MS`] after it are live, others are historical replay
    /// or boundary rows and never count as live.
    pub connected_ms: u64,
    /// The precondition gate and the announced schedule (`None`: T0 was
    /// not announced).
    pub preconditions: &'a Check,
    pub schedule: Option<&'a Schedule>,
    /// Account mode of the initial and final acquisitions.
    pub modes: [Option<AccountMode>; 2],
    pub collateral: [Option<Collateral>; 2],
    pub reconciliation: &'a Reconciliation,
    /// Instrument `orderUpdates` rows, in arrival order.
    pub live_orders: &'a [OrderRow],
    /// Instrument `userFills` and `userFundings` update rows, in arrival
    /// order.
    pub live_fills: &'a [FillRow],
    pub live_funding: &'a [FundingRow],
    /// `historicalOrders` after the window.
    pub orders: &'a [OrderDetail],
    /// REST fills of the final acquisition.
    pub final_fills: &'a [FillRow],
    /// BTC positions streamed by `allDexsClearinghouseState`, with the wall
    /// time of receipt, in arrival order.
    pub stream_positions: &'a [(u64, i128)],
    /// Open orders in the final acquisition (ours and foreign).
    pub open_orders: Option<usize>,
    /// A live channel exceeded [`MAX_LIVE_ROWS`].
    pub overflow: bool,
}

const fn signed(row: &FillRow) -> i128 {
    let quantity = row.quantity.atoms() as i128;
    match row.side {
        Side::Buy => quantity,
        Side::Sell => -quantity,
    }
}

const fn class_name(class: OrderClass) -> &'static str {
    match class {
        OrderClass::Live => "open",
        OrderClass::Filled => "filled",
        OrderClass::Canceled(_) => "canceled",
        OrderClass::Rejected(_) => "rejected",
    }
}

/// The representative `historicalOrders` row of one order: terminal before
/// open, then the latest status time (as in the venue audit).
fn representative(orders: &[OrderDetail], oid: u64) -> Option<&OrderDetail> {
    orders
        .iter()
        .filter(|detail| detail.oid.get() == oid)
        .max_by_key(|detail| {
            let rank = match detail.status {
                VenueStatus::Triggered | VenueStatus::Undocumented => 2u8,
                VenueStatus::Documented { class, .. } => u8::from(class.is_terminal()),
            };
            (rank, detail.status_ms)
        })
}

/// Owner-only rows of every instrument `orderUpdates` row, in arrival
/// order, so that the live order comparison can be re-derived from the
/// report. `ordinal` maps a venue order identifier to the audit's `O`
/// ordinal; other orders get `L` ordinals. No venue identifier is written.
/// The last row of each live order carries its per-field comparison.
pub fn order_rows_detail(
    rows: &[OrderRow],
    orders: &[OrderDetail],
    connected_ms: u64,
    ordinal: impl Fn(u64) -> Option<usize>,
) -> String {
    let mut text = String::new();
    let _ = writeln!(
        text,
        "live order updates (BTC, arrival order; fields {}):",
        ORDER_FIELDS.join(", ")
    );
    let mut extra: BTreeMap<u64, usize> = BTreeMap::new();
    let mut last: BTreeMap<u64, usize> = BTreeMap::new();
    for (index, row) in rows.iter().enumerate() {
        if timing(order_time(row), connected_ms) == Timing::Live {
            last.insert(row.oid.get(), index);
        }
    }
    let amount = |value: Option<Quantity>| {
        value.map_or_else(
            || "unavailable".to_owned(),
            |value| quantity(i128::from(value.atoms())),
        )
    };
    for (index, row) in rows.iter().enumerate() {
        let oid = row.oid.get();
        let name = ordinal(oid).map_or_else(
            || {
                let next = extra.len() + 1;
                format!("L{}", *extra.entry(oid).or_insert(next))
            },
            |ordinal| format!("O{}", ordinal + 1),
        );
        let observed = row.venue_values();
        let comparison = if last.get(&oid) == Some(&index) {
            representative(orders, oid).map_or_else(
                || "; history: missing".to_owned(),
                |detail| {
                    let fields = compare_order(row, detail);
                    let named = ORDER_FIELDS
                        .iter()
                        .zip(fields)
                        .filter(|(_, outcome)| *outcome != Field::Agrees)
                        .map(|(name, outcome)| format!("{name} {outcome:?}"))
                        .collect::<Vec<_>>();
                    if named.is_empty() {
                        "; history: every field agrees".to_owned()
                    } else {
                        format!("; history: {}", named.join(", "))
                    }
                },
            )
        } else {
            String::new()
        };
        let _ = writeln!(
            text,
            "  {name} {:?} {} {} {} placed {} status {} at {} limit {} orig {} remaining {}{comparison}",
            timing(order_time(row), connected_ms),
            match row.owner {
                Owner::Ours(_) => "ours",
                Owner::Foreign => "foreign",
            },
            if row.instrument { "BTC" } else { "other" },
            match row.side {
                Side::Buy => "buy",
                Side::Sell => "sell",
            },
            iso(row.placed_ms),
            class_name(row.class),
            row.status_ms.map_or_else(|| "unavailable".to_owned(), iso),
            observed.map_or_else(
                || "unavailable".to_owned(),
                |values| price(values.price.atoms())
            ),
            amount(observed.map(|values| values.original)),
            amount(observed.map(|values| values.remaining)),
        );
    }
    text
}

fn mode_text(mode: Option<AccountMode>) -> String {
    mode.map_or_else(
        || "unavailable".to_owned(),
        |mode| format!("{} ({mode:?})", mode.wire()),
    )
}

/// The live checks, preceded by the precondition gate.
#[allow(clippy::too_many_lines)]
pub fn qualify(input: &LiveInputs<'_>) -> Vec<Check> {
    let mut checks = vec![input.preconditions.clone()];
    let [initial_mode, final_mode] = input.modes;
    let [initial, last] = input.collateral;
    let is_live = |time_ms: u64| timing(time_ms, input.connected_ms) == Timing::Live;
    // Coverage counts only events more than BOUNDARY_MS after T0.
    let after_t0 = |time_ms: u64| {
        is_live(time_ms)
            && input
                .schedule
                .is_some_and(|schedule| timing(time_ms, schedule.t0_ms) == Timing::Live)
    };

    // Account mode: standard in both acquisitions.
    checks.push(check(
        "account_mode",
        pass_if(
            initial_mode == Some(AccountMode::Standard)
                && final_mode == Some(AccountMode::Standard),
        ),
        format!(
            "initial {}; final {}; only \"disabled\" is standard",
            mode_text(initial_mode),
            mode_text(final_mode)
        ),
    ));

    // Perps collateral available in both acquisitions, and at T0 enough for
    // the sequence.
    let describe = |state: Option<Collateral>| {
        state.map_or_else(
            || "unavailable".to_owned(),
            |state| {
                format!(
                    "account value {} withdrawable {} position {}",
                    usdc(state.account_value),
                    usdc(state.withdrawable),
                    quantity(state.position)
                )
            },
        )
    };
    let funded = |state: Option<Collateral>| {
        state.is_some_and(|state| state.account_value > 0 && state.withdrawable > 0)
    };
    let sufficient = initial
        .zip(input.schedule)
        .is_some_and(|(state, schedule)| state.withdrawable >= schedule.required_collateral);
    checks.push(check(
        "perps_collateral",
        pass_if(funded(initial) && funded(last) && sufficient),
        format!(
            "initial: {}; final: {} (USDC, clearinghouseState pass B); initial withdrawable covers \
             the sequence's requirement {}",
            describe(initial),
            describe(last),
            input.schedule.map_or_else(
                || "unknown (no schedule)".to_owned(),
                |schedule| format!(
                    "{} USDC: {}",
                    usdc(schedule.required_collateral),
                    yes(sufficient)
                )
            )
        ),
    ));

    // Collateral change against the window's trading result.
    let reconciliation = input.reconciliation;
    let rows = reconciliation.added_fills.len() + reconciliation.added_funding.len();
    let result: i128 = reconciliation
        .added_fills
        .iter()
        .map(|row| row.closed_pnl.atoms() - row.fee.atoms())
        .chain(
            reconciliation
                .added_funding
                .iter()
                .map(|row| row.amount.atoms()),
        )
        .sum();
    checks.push(match initial.zip(last) {
        Some((first, end)) if first.position == 0 && end.position == 0 => {
            let change = end.account_value - first.account_value;
            let tolerance = MONEY_TOLERANCE_ATOMS * (rows as i128 + 1);
            check(
                "collateral_change",
                pass_if((change - result).abs() <= tolerance),
                format!(
                    "account value change {} USDC; window closedPnl - fees + funding {} USDC over \
                     {rows} rows; difference {}; tolerance {} (no transfer expected in the window)",
                    usdc(change),
                    usdc(result),
                    usdc(change - result),
                    usdc(tolerance)
                ),
            )
        }
        Some(_) => check(
            "collateral_change",
            Verdict::NotApplicable,
            "a BTC position was open at an acquisition: unrealized PnL is in the account value"
                .to_owned(),
        ),
        None => check(
            "collateral_change",
            Verdict::NotApplicable,
            "an acquisition is unavailable".to_owned(),
        ),
    });

    // Live order updates against historicalOrders, in both directions.
    let mut latest: BTreeMap<u64, &OrderRow> = BTreeMap::new();
    let mut by_class: BTreeMap<&'static str, usize> = BTreeMap::new();
    let mut not_live = 0;
    let mut regressions: BTreeSet<u64> = BTreeSet::new();
    for row in input.live_orders {
        if !is_live(order_time(row)) {
            not_live += 1;
            continue;
        }
        let oid = row.oid.get();
        if let Some(previous) = latest.get(&oid) {
            // Per order, the venue's status times never go back and nothing
            // follows a terminal status but its repetition.
            if order_time(row) < order_time(previous)
                || (previous.class.is_terminal() && previous.class != row.class)
            {
                regressions.insert(oid);
            }
        }
        latest.insert(oid, row);
        *by_class.entry(class_name(row.class)).or_default() += 1;
    }
    // Every field both sources decode, per order: one count of orders that
    // differ and one of orders where it is unavailable, per field.
    let (mut agree, mut missing) = (0, 0);
    let mut differs = [0usize; ORDER_FIELDS.len()];
    let mut unavailable = [0usize; ORDER_FIELDS.len()];
    for (oid, row) in &latest {
        let Some(detail) = representative(input.orders, *oid) else {
            missing += 1;
            continue;
        };
        let fields = compare_order(row, detail);
        for (index, outcome) in fields.iter().enumerate() {
            match outcome {
                Field::Agrees => {}
                Field::Differs => differs[index] += 1,
                Field::Unavailable => unavailable[index] += 1,
            }
        }
        if fields.iter().all(|outcome| *outcome == Field::Agrees) {
            agree += 1;
        }
    }
    let per_field = |counts: &[usize; ORDER_FIELDS.len()]| {
        let named = ORDER_FIELDS
            .iter()
            .zip(counts)
            .filter(|(_, count)| **count > 0)
            .map(|(name, count)| format!("{name} {count}"))
            .collect::<Vec<_>>();
        if named.is_empty() {
            "none".to_owned()
        } else {
            named.join(", ")
        }
    };
    let fields_clean = differs.iter().chain(&unavailable).all(|count| *count == 0);
    // Every BTC order the history shows placed or changed live.
    let changed: BTreeSet<u64> = input
        .orders
        .iter()
        .filter(|detail| {
            detail.instrument && (is_live(detail.placed_ms) || is_live(detail.status_ms))
        })
        .map(|detail| detail.oid.get())
        .collect();
    let unseen = changed
        .iter()
        .filter(|oid| !latest.contains_key(oid))
        .count();
    let classes = by_class
        .iter()
        .map(|(name, count)| format!("{name} {count}"))
        .collect::<Vec<_>>()
        .join(", ");
    checks.push(check(
        "live_orders",
        if latest.is_empty() && changed.is_empty() {
            Verdict::NotApplicable
        } else {
            pass_if(missing == 0 && fields_clean && unseen == 0 && regressions.is_empty())
        },
        format!(
            "{} live orderUpdates rows ({}) for {} orders, {not_live} historical or boundary rows \
             not counted; last live row agrees with historicalOrders on every field for {agree}; \
             {missing} missing from historicalOrders; fields that differ (orders): {}; fields \
             unavailable (orders): {}; {} of {} orders placed or changed live in \
             historicalOrders without a live update; {} orders with a status going back",
            input.live_orders.len() - not_live,
            if classes.is_empty() { "-" } else { &classes },
            latest.len(),
            per_field(&differs),
            per_field(&unavailable),
            unseen,
            changed.len(),
            regressions.len()
        ),
    ));

    // Live fills against the final REST history, in both directions.
    let rest: BTreeMap<_, &FillRow> = input
        .final_fills
        .iter()
        .map(|row| (row.execution_id(), row))
        .collect();
    let known: BTreeSet<u64> = input
        .orders
        .iter()
        .map(|detail| detail.oid.get())
        .chain(latest.keys().copied())
        .collect();
    let in_scope: Vec<&FillRow> = input
        .live_fills
        .iter()
        .filter(|row| row.time_ms >= input.history_start_ms)
        .collect();
    let live_fills: Vec<&FillRow> = in_scope
        .iter()
        .copied()
        .filter(|row| is_live(row.time_ms))
        .collect();
    let confirmed = in_scope
        .iter()
        .filter(|row| rest.get(&row.execution_id()) == Some(*row))
        .count();
    let unlinked = live_fills
        .iter()
        .filter(|row| !known.contains(&row.oid.get()))
        .count();
    let received: BTreeMap<_, &FillRow> = live_fills
        .iter()
        .map(|row| (row.execution_id(), *row))
        .collect();
    let expected: Vec<&FillRow> = input
        .final_fills
        .iter()
        .filter(|row| is_live(row.time_ms))
        .collect();
    let unseen_fills = expected
        .iter()
        .filter(|row| received.get(&row.execution_id()) != Some(*row))
        .count();
    checks.push(check(
        "live_fills",
        if live_fills.is_empty() && expected.is_empty() {
            Verdict::NotApplicable
        } else {
            pass_if(confirmed == in_scope.len() && unlinked == 0 && unseen_fills == 0)
        },
        format!(
            "{} live userFills rows, {} historical or boundary update rows not counted; {confirmed} \
             of {} update rows identical in the final REST history; {unlinked} live rows without a \
             known order; {unseen_fills} of {} REST fills with a live venue time not received live",
            live_fills.len(),
            in_scope.len() - live_fills.len(),
            in_scope.len(),
            expected.len()
        ),
    ));

    // Streamed positions follow the window's fill chain.
    let chain = initial.map(|state| Chain::build(state.position, &reconciliation.added_fills));
    checks.push(match (&chain, last) {
        (Some(chain), Some(end)) if !input.stream_positions.is_empty() => {
            let off = chain.off_walk(input.stream_positions);
            let streamed_end = input.stream_positions.last().map(|(_, position)| *position);
            check(
                "live_position",
                pass_if(
                    chain.broken == 0
                        && chain.end() == end.position
                        && off == 0
                        && streamed_end == Some(chain.end()),
                ),
                format!(
                    "window chain: {} fills from {} to {}, {} not linked to the running position; \
                     final position {}; {} account stream frames, {off} not following the chain \
                     in arrival order; last streamed {}",
                    chain.points.len() - 1,
                    quantity(chain.points[0].1),
                    quantity(chain.end()),
                    chain.broken,
                    quantity(end.position),
                    input.stream_positions.len(),
                    streamed_end.map_or_else(|| "none".to_owned(), quantity)
                ),
            )
        }
        (Some(_), Some(_)) => check(
            "live_position",
            Verdict::NotApplicable,
            "no account stream frame received".to_owned(),
        ),
        _ => check(
            "live_position",
            Verdict::NotApplicable,
            "an acquisition is unavailable".to_owned(),
        ),
    });

    // Live funding: required when the schedule expects a settlement.
    let added: BTreeMap<u64, &FundingRow> = reconciliation
        .added_funding
        .iter()
        .map(|row| (row.time_ms, row))
        .collect();
    let settlements: Vec<&FundingRow> = input
        .live_funding
        .iter()
        .filter(|row| row.time_ms >= input.history_start_ms && is_live(row.time_ms))
        .collect();
    let consistent = |row: &FundingRow| {
        added.get(&row.time_ms) == Some(&row)
            && chain
                .as_ref()
                .is_some_and(|chain| chain.at(row.time_ms) == row.position.atoms())
    };
    let inconsistent = settlements.iter().filter(|row| !consistent(row)).count();
    let hour = input.schedule.and_then(|schedule| schedule.funding_hour);
    let listed = settlements
        .iter()
        .map(|row| iso(row.time_ms))
        .collect::<Vec<_>>()
        .join(", ");
    checks.push(match hour {
        Some(hour) => {
            let at_hour = settlements
                .iter()
                .filter(|row| (hour..hour + FUNDING_MARGIN_MS).contains(&row.time_ms))
                .filter(|row| row.position.atoms() != 0 && consistent(row))
                .count();
            check(
                "live_funding",
                pass_if(at_hour > 0 && inconsistent == 0),
                format!(
                    "settlement expected at {}: {at_hour} live settlement(s) within {} ms of it \
                     on a non-zero position equal to the window chain and confirmed by the final \
                     history; {inconsistent} inconsistent; live settlements: {}",
                    iso(hour),
                    FUNDING_MARGIN_MS,
                    if listed.is_empty() { "none" } else { &listed }
                ),
            )
        }
        None => check(
            "live_funding",
            if inconsistent > 0 {
                Verdict::Fail
            } else {
                Verdict::NotApplicable
            },
            format!(
                "UNQUALIFIED: the schedule expected no settlement; {} live settlement(s) \
                 ({}), {inconsistent} inconsistent",
                settlements.len(),
                if listed.is_empty() { "none" } else { &listed }
            ),
        ),
    });

    // Coverage of the manual sequence by events after T0.
    let mut opened: BTreeSet<u64> = BTreeSet::new();
    let mut canceled: BTreeSet<u64> = BTreeSet::new();
    for row in input
        .live_orders
        .iter()
        .filter(|row| after_t0(order_time(row)))
    {
        match row.class {
            OrderClass::Live => {
                opened.insert(row.oid.get());
            }
            OrderClass::Canceled(_) if opened.contains(&row.oid.get()) => {
                canceled.insert(row.oid.get());
            }
            _ => {}
        }
    }
    let filled = live_fills
        .iter()
        .filter(|row| after_t0(row.time_ms))
        .count();
    let nonzero = input.schedule.is_some_and(|schedule| {
        input
            .stream_positions
            .iter()
            .any(|(received, position)| *received > schedule.t0_ms && *position != 0)
    });
    let flat = last.is_some_and(|state| state.position == 0)
        && input.open_orders == Some(0)
        && input
            .stream_positions
            .last()
            .is_some_and(|(_, position)| *position == 0);
    checks.push(check(
        "live_coverage",
        pass_if(
            input.schedule.is_some()
                && !canceled.is_empty()
                && filled > 0
                && nonzero
                && flat
                && !input.overflow,
        ),
        format!(
            "events after T0 + {BOUNDARY_MS} ms only (historical and boundary events never count): \
             T0 announced {}; an order seen open then canceled live {}; a live fill {}; a non-zero \
             streamed position {}; flat with no open order at the end {}; rows within limits {}",
            yes(input.schedule.is_some()),
            yes(!canceled.is_empty()),
            yes(filled > 0),
            yes(nonzero),
            yes(flat),
            yes(!input.overflow)
        ),
    ));
    checks
}

const fn yes(value: bool) -> &'static str {
    if value { "yes" } else { "NO" }
}

/// The live checks for the repository summary: no identifier, address or
/// per-row value.
pub fn summary(checks: &[Check]) -> String {
    let mut text = String::new();
    for check in checks {
        text.push_str(&format!(
            "  {:<23} {:<4} {}\n",
            check.name,
            check.verdict.as_str(),
            check.note
        ));
    }
    let failed = checks
        .iter()
        .filter(|check| check.verdict == Verdict::Fail)
        .count();
    text.push_str(&format!(
        "  live qualification: {} checks, {failed} failed\n",
        checks.len()
    ));
    text
}

/// Checks required only when the schedule expects a settlement.
const FUNDING_CHECKS: [&str; 2] = ["funding_position", "live_funding"];

/// The campaign verdict: QUALIFIED only when every required check passes.
/// Every audit and live check is required, the funding checks only when
/// the schedule expects a settlement (funding is otherwise reported
/// UNQUALIFIED). A required check that is not applicable, and any failed
/// check, prevent the qualification.
pub fn verdict(audit: &[Check], live: &[Check], funding_expected: bool) -> (bool, String) {
    let required = |check: &&Check| funding_expected || !FUNDING_CHECKS.contains(&check.name);
    let all: Vec<&Check> = audit.iter().chain(live).collect();
    let count = |verdict: Verdict| {
        all.iter()
            .filter(|check| required(check))
            .filter(|check| check.verdict == verdict)
            .count()
    };
    let names = |filter: &dyn Fn(&&Check) -> bool| {
        all.iter()
            .copied()
            .filter(|check| filter(check))
            .map(|check| check.name)
            .collect::<Vec<_>>()
    };
    let failed = names(&|check| check.verdict == Verdict::Fail);
    let unproven = names(&|check| required(check) && check.verdict == Verdict::NotApplicable);
    let optional = names(&|check| !required(check));
    let qualified = !all.is_empty() && failed.is_empty() && unproven.is_empty();
    let mut text = String::new();
    text.push_str(&format!(
        "  required checks: {} (audit {}, live {}); PASS {}, FAIL {}, N/A {}\n",
        all.iter().filter(|check| required(check)).count(),
        audit.iter().filter(|check| required(check)).count(),
        live.iter().filter(|check| required(check)).count(),
        count(Verdict::Pass),
        count(Verdict::Fail),
        count(Verdict::NotApplicable)
    ));
    text.push_str(&format!(
        "  funding: {}\n",
        if funding_expected {
            "required (the schedule expected a settlement)".to_owned()
        } else {
            format!(
                "UNQUALIFIED (the schedule expected no settlement; {} reported, not required)",
                optional.join(", ")
            )
        }
    ));
    text.push_str(&format!(
        "  verdict: {}\n",
        if qualified {
            "QUALIFIED (read-only observation only; execution stays NO-GO)".to_owned()
        } else {
            let mut reasons = Vec::new();
            if !failed.is_empty() {
                reasons.push(format!("failed: {}", failed.join(", ")));
            }
            if !unproven.is_empty() {
                reasons.push(format!(
                    "required but not applicable: {}",
                    unproven.join(", ")
                ));
            }
            if all.is_empty() {
                reasons.push("no check".to_owned());
            }
            format!("NOT QUALIFIED ({})", reasons.join("; "))
        }
    ));
    (qualified, text)
}

#[cfg(test)]
#[path = "live_tests.rs"]
mod tests;
