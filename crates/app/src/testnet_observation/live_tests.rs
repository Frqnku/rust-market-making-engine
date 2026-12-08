use super::*;
use mm_domain::{
    CurrencyId, Fee, Funding, InstrumentId, Notional, Pnl, Price, Quantity, SessionId,
    SignedQuantity,
};
use mm_hyperliquid::account_stream::{StreamError, UserSession};
use mm_hyperliquid::detail::parse_order_details;
use mm_hyperliquid::evidence::{FillLedger, FundingLedger, OrderIndex, VenueSnapshot, WindowState};
use mm_hyperliquid::exchange::WalletAddress;
use mm_hyperliquid::private::{
    FundingObservation, Owner, UnsupportedMode, parse_fills, parse_funding_history,
    parse_order_updates,
};
use mm_hyperliquid::scope::{AccountScope, TradingAccount};
use mm_hyperliquid::transport::{Connection, Connector, Frame, TransportError, Utf8Bytes};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::num::NonZeroU64;
use std::time::Duration;

const START: u64 = 1_796_572_800_000;
/// The full hour the hold covers.
const HOUR: u64 = START + 86_400_000;
/// T0 of the manual sequence, five minutes before the hour: the hold (T0+180
/// s to T0+480 s) covers it with three minutes after it.
const T0: u64 = HOUR - 300_000;
/// The account connection, one minute before T0.
const CONNECTED: u64 = T0 - 60_000;
/// 1 USDC in 10^-12 atoms.
const USDC: i128 = 1_000_000_000_000;
const MICRO: i128 = 1_000_000;

/// The trading session of the fixtures' client identifiers.
const SESSION: u64 = 7;

/// The campaign's scope: BTC, size step 0.00001 BTC (10 atoms).
fn scope() -> AccountScope {
    AccountScope::btc_testnet(
        TradingAccount::new(
            WalletAddress::parse("0x1111111111111111111111111111111111111111").unwrap(),
        ),
        None,
        InstrumentId::new(1).unwrap(),
        10,
        SessionId::new(SESSION).unwrap(),
        CurrencyId::new(1).unwrap(),
    )
    .unwrap()
}

/// A client order identifier of `session`, as the venue writes it.
fn cloid(session: u64, counter: u64) -> String {
    format!(
        "0x{:032x}",
        (u128::from(session) << 64) | u128::from(counter)
    )
}

/// `atoms` × 10^-`scale` as a venue decimal string ("0.0003", "-0.03",
/// "48000.0").
fn decimal(atoms: i128, scale: u32) -> String {
    let unit = 10i128.pow(scale);
    let sign = if atoms < 0 { "-" } else { "" };
    let (whole, fraction) = (atoms.abs() / unit, atoms.abs() % unit);
    let fraction = format!("{fraction:0width$}", width = scale as usize);
    let fraction = fraction.trim_end_matches('0');
    format!(
        "{sign}{whole}.{}",
        if fraction.is_empty() { "0" } else { fraction }
    )
}

const fn wire_side(side: Side) -> &'static str {
    match side {
        Side::Buy => "B",
        Side::Sell => "A",
    }
}

/// One fill as `userFills` and `userFillsByTime` send it: 48,000 USDC,
/// taker, fee 0.045%.
fn fill_json(
    oid: u64,
    tid: u64,
    time_ms: u64,
    side: Side,
    size: u64,
    start: i128,
    closed_pnl: i128,
) -> Value {
    json!({"coin": "BTC", "px": "48000.0", "sz": decimal(i128::from(size), 6),
        "side": wire_side(side), "time": time_ms, "startPosition": decimal(start, 6),
        "dir": if side == Side::Buy { "Open Long" } else { "Close Long" },
        "closedPnl": decimal(closed_pnl, 12),
        "hash": format!("0x{}", format!("{:02x}", tid as u8).repeat(32)),
        "oid": oid, "crossed": true,
        // 0.045% of 48,000 per 0.0001 BTC: 0.00216 USDC.
        "fee": decimal(i128::from(size) * 21_600_000, 12),
        "tid": tid, "feeToken": "USDC"})
}

fn parsed_fill(json: &Value) -> FillRow {
    match parse_fills(json!([json]).to_string().as_bytes(), &scope()).unwrap()[..] {
        [FillObservation::Instrument(row)] => row,
        ref other => panic!("not one instrument fill: {other:?}"),
    }
}

fn fill(oid: u64, tid: u64, time_ms: u64, side: Side, size: u64, start: i128) -> FillRow {
    parsed_fill(&fill_json(oid, tid, time_ms, side, size, start, 0))
}

fn fill_with_pnl(
    oid: u64,
    tid: u64,
    time_ms: u64,
    side: Side,
    size: u64,
    start: i128,
    closed_pnl: i128,
) -> FillRow {
    parsed_fill(&fill_json(oid, tid, time_ms, side, size, start, closed_pnl))
}

/// One settlement as `userFunding` sends it.
fn settlement_json(time_ms: u64, usdc: i128, position: i128) -> Value {
    json!({"time": time_ms, "hash": "0x00", "delta": {"type": "funding", "coin": "BTC",
        "usdc": decimal(usdc, 12), "szi": decimal(position, 6), "fundingRate": "0.0000125",
        "nSamples": null}})
}

fn settlement(time_ms: u64, usdc: i128, position: i128) -> FundingRow {
    let body = json!([settlement_json(time_ms, usdc, position)]).to_string();
    match parse_funding_history(body.as_bytes(), &scope()).unwrap()[..] {
        [FundingObservation::Instrument(row)] => row,
        ref other => panic!("not one instrument settlement: {other:?}"),
    }
}

/// One venue order row (Lot 08-C-R3 finding R3-F1): the qualification reads
/// order rows only through the real parsers, `orderUpdates` through
/// `parse_order_updates` and `historicalOrders` through
/// `parse_order_details`, never as hand-built rows. A foreign row's engine
/// fields are then the adapter's placeholders, as in a campaign.
#[derive(Clone, Debug)]
struct Wire {
    pub coin: &'static str,
    pub oid: u64,
    pub side: Side,
    pub limit: &'static str,
    pub original: String,
    pub remaining: String,
    pub placed_ms: u64,
    pub status: &'static str,
    pub status_ms: u64,
    pub cloid: Option<String>,
}

impl Wire {
    /// A BTC order without a client identifier (placed in the Testnet
    /// interface): a limit of 43,000, nothing remaining once filled.
    pub fn new(
        oid: u64,
        side: Side,
        original: u64,
        status: &'static str,
        placed_ms: u64,
        status_ms: u64,
    ) -> Self {
        let remaining = if status == "filled" { 0 } else { original };
        Self {
            coin: "BTC",
            oid,
            side,
            limit: "43000.0",
            original: decimal(i128::from(original), 6),
            remaining: decimal(i128::from(remaining), 6),
            placed_ms,
            status,
            status_ms,
            cloid: None,
        }
    }

    /// The same order at another status.
    pub fn at(&self, status: &'static str, status_ms: u64) -> Self {
        let mut next = self.clone();
        next.status = status;
        next.status_ms = status_ms;
        if status == "filled" {
            next.remaining = "0.0".to_owned();
        }
        next
    }

    /// `orderUpdates` rows carry the basic order; `historicalOrders` rows
    /// the frontend order with its type, trigger and reduce-only fields.
    pub fn json(&self, history: bool) -> Value {
        let mut order = json!({"coin": self.coin, "side": wire_side(self.side),
            "limitPx": self.limit, "sz": self.remaining, "oid": self.oid,
            "timestamp": self.placed_ms, "origSz": self.original, "cloid": self.cloid});
        if history {
            for (key, value) in [
                ("triggerCondition", json!("N/A")),
                ("isTrigger", json!(false)),
                ("triggerPx", json!("0.0")),
                ("children", json!([])),
                ("isPositionTpsl", json!(false)),
                ("reduceOnly", json!(false)),
                ("orderType", json!("Limit")),
                ("tif", json!("Gtc")),
            ] {
                order[key] = value;
            }
        }
        json!({"order": order, "status": self.status, "statusTimestamp": self.status_ms})
    }
}

/// `orderUpdates` data through the adapter.
fn updates(rows: &[&Wire]) -> Vec<OrderRow> {
    let data = Value::Array(rows.iter().map(|row| row.json(false)).collect()).to_string();
    parse_order_updates(&data, &scope()).unwrap()
}

/// A `historicalOrders` answer through the adapter.
fn details(rows: &[&Wire]) -> Vec<OrderDetail> {
    let body = Value::Array(rows.iter().map(|row| row.json(true)).collect()).to_string();
    parse_order_details(body.as_bytes(), &scope()).unwrap()
}

fn live_row(wire: &Wire) -> OrderRow {
    updates(&[wire])[0]
}

fn history(wire: &Wire) -> OrderDetail {
    details(&[wire])[0]
}

/// The manual orders of plan revision 5 (S1 a resting buy canceled at S2;
/// S3, S4 and S6 market orders, each acknowledged open then filled), and an
/// earlier round trip.
struct Orders {
    pub old: Wire,
    pub s1: Wire,
    pub s3: Wire,
    pub s4: Wire,
    pub s6: Wire,
}

impl Orders {
    pub fn new() -> Self {
        let market = |oid, side, size, limit, time| Wire {
            limit,
            ..Wire::new(oid, side, size, "open", time, time)
        };
        Self {
            old: Wire::new(1, Side::Buy, 820, "filled", START + 5, START + 10),
            s1: Wire::new(10, Side::Buy, 300, "open", T0 + 30_000, T0 + 30_000),
            s3: market(11, Side::Buy, 600, "50400.0", T0 + 120_000),
            s4: market(12, Side::Sell, 300, "45600.0", T0 + 180_000),
            s6: market(13, Side::Sell, 300, "45600.0", T0 + 480_000),
        }
    }

    /// The `orderUpdates` rows in arrival order.
    pub fn stream(&self) -> Vec<Wire> {
        vec![
            self.s1.clone(),
            self.s1.at("canceled", T0 + 90_000),
            self.s3.clone(),
            self.s3.at("filled", T0 + 120_000),
            self.s4.clone(),
            self.s4.at("filled", T0 + 180_000),
            self.s6.clone(),
            self.s6.at("filled", T0 + 480_000),
        ]
    }

    /// `historicalOrders` after the window: one terminal row per order.
    pub fn history(&self) -> Vec<Wire> {
        vec![
            self.old.clone(),
            self.s1.at("canceled", T0 + 90_000),
            self.s3.at("filled", T0 + 120_000),
            self.s4.at("filled", T0 + 180_000),
            self.s6.at("filled", T0 + 480_000),
        ]
    }
}

fn price(dollars_tenths: u64) -> Price {
    Price::from_atoms(dollars_tenths * 100_000).unwrap()
}

fn passed(name: &'static str) -> Check {
    check(name, Verdict::Pass, String::new())
}

fn schedule(funding_hour: Option<u64>) -> Schedule {
    Schedule {
        t0_ms: T0,
        stop_ms: T0 + MANUAL_END_S * 1_000,
        window_end_ms: T0 + 570_000,
        s1_price: price(430_000),
        values: [0; 4],
        required_collateral: 53 * USDC,
        funding_hour,
    }
}

/// The manual sequence of plan revision 5: S1 placed and S2 canceled, S3 a
/// market buy of 0.0006, S4 a market sell of 0.0003, a settlement on the
/// held 0.0003 at the hour, S6 a close. Quantity atoms are 10^-6 BTC.
struct Scenario {
    initial_fills: Vec<FillRow>,
    final_fills: Vec<FillRow>,
    final_funding: Vec<FundingRow>,
    live_orders: Vec<OrderRow>,
    live_fills: Vec<FillRow>,
    live_funding: Vec<FundingRow>,
    orders: Vec<OrderDetail>,
    stream_positions: Vec<(u64, i128)>,
    modes: [Option<AccountMode>; 2],
    collateral: [Option<Collateral>; 2],
    open_orders: Option<usize>,
    overflow: bool,
    preconditions: Check,
    schedule: Option<Schedule>,
}

impl Scenario {
    fn new() -> Self {
        // Earlier manual history: a round trip closed flat, with its order.
        let initial_fills = vec![
            fill(1, 1, START + 10, Side::Buy, 820, 0),
            fill(2, 2, START + 20, Side::Sell, 820, 820),
        ];
        let sell = fill_with_pnl(12, 12, T0 + 180_000, Side::Sell, 300, 600, -3 * USDC / 100);
        let close = fill_with_pnl(13, 13, T0 + 480_000, Side::Sell, 300, 300, -2 * USDC / 100);
        let window = vec![fill(11, 11, T0 + 120_000, Side::Buy, 600, 0), sell, close];
        let settlement = settlement(HOUR, -4_000_000_000, 300);
        let manual = Orders::new();
        let live_orders = updates(&manual.stream().iter().collect::<Vec<_>>());
        let orders = details(&manual.history().iter().collect::<Vec<_>>());
        let result: i128 = window
            .iter()
            .map(|row| row.closed_pnl.atoms() - row.fee.atoms())
            .sum::<i128>()
            + settlement.amount.atoms();
        let mut final_fills = initial_fills.clone();
        final_fills.extend(window.iter().copied());
        Self {
            initial_fills,
            final_fills,
            final_funding: vec![settlement],
            live_orders,
            live_fills: window,
            live_funding: vec![settlement],
            orders,
            // Startup state, a frame before T0, then the walk with repeats;
            // the 300 frame after the hour shows the held position.
            stream_positions: vec![
                (CONNECTED + 100, 0),
                (T0 + 10_000, 0),
                (T0 + 125_000, 600),
                (T0 + 185_000, 300),
                (HOUR + 5_000, 300),
                (T0 + 485_000, 0),
                (T0 + 540_000, 0),
            ],
            modes: [Some(AccountMode::Standard); 2],
            collateral: [
                Some(Collateral {
                    account_value: 100 * USDC,
                    withdrawable: 100 * USDC,
                    position: 0,
                }),
                Some(Collateral {
                    account_value: 100 * USDC + result,
                    withdrawable: 100 * USDC + result,
                    position: 0,
                }),
            ],
            open_orders: Some(0),
            overflow: false,
            preconditions: passed("preconditions"),
            schedule: Some(schedule(Some(HOUR))),
        }
    }

    fn reconciliation(&self) -> Reconciliation {
        reconcile(
            START,
            (&self.initial_fills, &[]),
            (&self.final_fills, &self.final_funding),
            (&self.live_fills, &self.live_funding),
        )
    }

    fn run(&self) -> Vec<Check> {
        let reconciliation = self.reconciliation();
        qualify(&LiveInputs {
            history_start_ms: START,
            connected_ms: CONNECTED,
            preconditions: &self.preconditions,
            schedule: self.schedule.as_ref(),
            modes: self.modes,
            collateral: self.collateral,
            reconciliation: &reconciliation,
            live_orders: &self.live_orders,
            live_fills: &self.live_fills,
            live_funding: &self.live_funding,
            orders: &self.orders,
            final_fills: &self.final_fills,
            stream_positions: &self.stream_positions,
            open_orders: self.open_orders,
            overflow: self.overflow,
        })
    }

    fn verdict(&self, name: &str) -> Verdict {
        verdict_of(&self.run(), name)
    }
}

fn verdict_of(checks: &[Check], name: &str) -> Verdict {
    checks
        .iter()
        .find(|check| check.name == name)
        .unwrap()
        .verdict
}

fn note_of(checks: &[Check], name: &str) -> String {
    checks
        .iter()
        .find(|check| check.name == name)
        .unwrap()
        .note
        .clone()
}

/// The twelve audit checks, all passing.
fn audit_checks() -> Vec<Check> {
    [
        "history_start",
        "snapshot_matches_rest",
        "fill_identity",
        "order_fill_linkage",
        "order_status_by_oid",
        "position_chain",
        "final_position",
        "realized_pnl",
        "fee_rates",
        "funding_position",
        "foreign_classification",
        "window_stability",
    ]
    .into_iter()
    .map(passed)
    .collect()
}

#[test]
fn the_planned_manual_sequence_passes_every_live_check() {
    let scenario = Scenario::new();
    let reconciliation = scenario.reconciliation();
    assert_eq!(reconciliation.history_changed, 0);
    assert_eq!(reconciliation.added_fills.len(), 3);
    assert_eq!(reconciliation.added_funding.len(), 1);
    assert_eq!(reconciliation.unexplained, 0);
    assert_eq!(reconciliation.live_unconfirmed, 0);
    let checks = scenario.run();
    let text = summary(&checks);
    assert_eq!(checks.len(), 9, "{text}");
    assert!(
        checks.iter().all(|check| check.verdict == Verdict::Pass),
        "{text}"
    );
    assert!(
        text.contains("live qualification: 9 checks, 0 failed"),
        "{text}"
    );
    assert!(
        text.contains("initial disabled (Standard); final disabled (Standard)"),
        "{text}"
    );
    assert!(text.contains("canceled 1, filled 3, open 4"), "{text}");
    assert!(
        text.contains("settlement expected at 2026-12-07T16:00:00.000Z: 1 live settlement"),
        "{text}"
    );
    // No identifier in the summary.
    assert!(!text.contains("oid"), "{text}");
    let (qualified, verdict_text) = verdict(&audit_checks(), &checks, true);
    assert!(qualified, "{verdict_text}");
    assert!(
        verdict_text.contains("required checks: 21 (audit 12, live 9); PASS 21, FAIL 0, N/A 0"),
        "{verdict_text}"
    );
    assert!(
        verdict_text.contains("verdict: QUALIFIED"),
        "{verdict_text}"
    );
}

#[test]
fn reconciliation_finds_changed_unexplained_and_unconfirmed_rows() {
    let mut scenario = Scenario::new();
    // An added fill that never arrived live.
    scenario.live_fills.remove(1);
    let result = scenario.reconciliation();
    assert_eq!((result.unexplained, result.live_unconfirmed), (1, 0));

    // A live fill with another payload than the final history.
    let mut scenario = Scenario::new();
    scenario.live_fills[0].fee = Fee::from_atoms(1);
    let result = scenario.reconciliation();
    assert_eq!((result.unexplained, result.live_unconfirmed), (1, 1));

    // An initial row changed in the final history.
    let mut scenario = Scenario::new();
    scenario.final_fills[0].closed_pnl = Pnl::from_atoms(1);
    assert_eq!(scenario.reconciliation().history_changed, 1);

    // A live settlement missing from the final history; a live row before
    // the history start is out of scope.
    let mut scenario = Scenario::new();
    scenario.final_funding.clear();
    let result = scenario.reconciliation();
    assert_eq!((result.unexplained, result.live_unconfirmed), (0, 1));
    let mut scenario = Scenario::new();
    scenario
        .live_fills
        .push(fill(99, 99, START - 1, Side::Buy, 10, 0));
    assert_eq!(scenario.reconciliation().live_unconfirmed, 0);
}

fn account(position: i128, withdrawable: i128) -> AccountState {
    AccountState {
        account_value: Pnl::from_atoms(withdrawable),
        margin_used: Notional::ZERO,
        maintenance_margin: Notional::ZERO,
        withdrawable: Notional::from_atoms(withdrawable).unwrap(),
        position: SignedQuantity::from_atoms(position),
        entry: None,
        unrealized: Pnl::from_atoms(0),
        liquidation: None,
        position_margin: Notional::ZERO,
        leverage: None,
        foreign_positions: 0,
        time_ms: None,
    }
}

fn acquired() -> Acquired {
    let snapshot = VenueSnapshot::new(SignedQuantity::from_atoms(0), &[], 0);
    Acquired {
        mode: AccountMode::Standard,
        account: account(0, 100 * USDC),
        first: snapshot.clone(),
        second: snapshot,
        fills: FillLedger::new(16),
        funding: FundingLedger::new(16),
        fill_window: WindowState::Complete,
        funding_window: WindowState::Complete,
        index: OrderIndex::default(),
        statuses: Vec::new(),
        requests: 9,
        end_ms: T0,
    }
}

/// A precondition input that holds: bid 95,432.5, ask 95,433.
struct Gate {
    acquired: Result<Acquired, String>,
    streamed: Option<AccountState>,
    stream: Result<(), String>,
    now_ms: u64,
    window_end_ms: u64,
    book: Option<(Price, Price)>,
}

impl Gate {
    fn new() -> Self {
        Self {
            acquired: Ok(acquired()),
            streamed: Some(account(0, 100 * USDC)),
            stream: Ok(()),
            now_ms: T0,
            window_end_ms: T0 + 570_000,
            book: Some((price(954_325), price(954_330))),
        }
    }

    fn run(&self) -> (Check, Option<Schedule>) {
        readiness(&Readiness {
            acquired: self.acquired.as_ref().map_err(Clone::clone),
            streamed: self.streamed,
            stream: self.stream.clone(),
            now_ms: self.now_ms,
            window_end_ms: self.window_end_ms,
            book: self.book,
            size_decimals: 5,
        })
    }

    fn fails(&self, reason: &str) {
        let (gate, schedule) = self.run();
        assert_eq!(gate.verdict, Verdict::Fail, "{}", gate.note);
        assert!(schedule.is_none());
        assert!(gate.note.starts_with("T0 not announced: "), "{}", gate.note);
        assert!(gate.note.contains(reason), "{reason}: {}", gate.note);
    }
}

#[test]
fn the_precondition_gate_requires_every_owner_condition_before_t0() {
    let gate = Gate::new();
    let (check, schedule) = gate.run();
    assert_eq!(check.verdict, Verdict::Pass, "{}", check.note);
    let schedule = schedule.unwrap();
    // 90% of 95,432.5 rounded down to five significant figures.
    assert_eq!(schedule.s1_price, price(858_890));
    assert_eq!(
        schedule.values,
        [
            i128::from(price(858_890).atoms()) * 300,
            i128::from(price(954_330).atoms()) * 600,
            i128::from(price(954_325).atoms()) * 300,
            i128::from(price(954_325).atoms()) * 300,
        ]
    );
    // 0.0006 BTC at 95,433 plus 10%: 62.98578 USDC.
    assert_eq!(schedule.required_collateral, 62_985_780_000_000);
    assert_eq!(schedule.funding_hour, Some(HOUR));
    assert_eq!(schedule.stop_ms, T0 + 510_000);
    assert!(check.note.contains("S1 price 85889 "), "{}", check.note);

    let mut gate = Gate::new();
    gate.acquired = Err("budget".to_owned());
    gate.fails("initial acquisition failed (budget)");
    let mut gate = Gate::new();
    if let Ok(acquired) = &mut gate.acquired {
        acquired.mode = AccountMode::Unsupported(UnsupportedMode::UnifiedAccount);
    }
    gate.fails("is not standard");
    for pass in 0..3 {
        let mut gate = Gate::new();
        if let Ok(acquired) = &mut gate.acquired {
            let open = SignedQuantity::from_atoms(300);
            match pass {
                0 => acquired.first.position = open,
                1 => acquired.second.position = open,
                _ => acquired.account.position = open,
            }
        }
        gate.fails("a BTC position is open");
    }
    for pass in 0..3 {
        let mut gate = Gate::new();
        if let Ok(acquired) = &mut gate.acquired {
            match pass {
                0 => acquired.first.foreign_positions = 1,
                1 => acquired.second.foreign_positions = 1,
                _ => acquired.account.foreign_positions = 1,
            }
        }
        gate.fails("another coin or DEX");
    }
    for pass in 0..2 {
        let mut gate = Gate::new();
        if let Ok(acquired) = &mut gate.acquired {
            if pass == 0 {
                acquired.first.foreign_orders = 1;
            } else {
                acquired.second.foreign_orders = 1;
            }
        }
        gate.fails("an order is open");
    }
    let mut gate = Gate::new();
    if let Ok(acquired) = &mut gate.acquired {
        let ours = live_row(&Wire {
            cloid: Some(cloid(SESSION, 1)),
            ..Wire::new(5, Side::Buy, 300, "open", START, START)
        });
        assert!(matches!(ours.owner, Owner::Ours(_)));
        acquired.second.ours = vec![ours];
    }
    gate.fails("pass A differs from pass B");
    gate.fails("an order is open");
    let mut gate = Gate::new();
    gate.streamed = None;
    gate.fails("no account stream state");
    let mut gate = Gate::new();
    gate.streamed = Some(account(300, 100 * USDC));
    gate.fails("the account stream shows an open position");
    let mut gate = Gate::new();
    gate.stream = Err("fault Disconnected".to_owned());
    gate.fails("account stream unhealthy (fault Disconnected)");
    // The sequence and its margin must end before the window closes.
    let mut gate = Gate::new();
    gate.window_end_ms = T0 + 569_999;
    gate.fails("too early for the sequence");
    let mut gate = Gate::new();
    gate.window_end_ms = T0 + 570_000;
    assert_eq!(gate.run().0.verdict, Verdict::Pass);
    let mut gate = Gate::new();
    gate.book = None;
    gate.fails("no public book");
    let mut gate = Gate::new();
    gate.book = Some((price(954_330), price(954_330)));
    gate.fails("crossed public book");
    // Collateral: 62.98578 USDC required.
    let mut gate = Gate::new();
    if let Ok(acquired) = &mut gate.acquired {
        acquired.account.withdrawable = Notional::from_atoms(62_985_779_999_999).unwrap();
    }
    gate.fails("is below the required 62.98578 USDC");
    let mut gate = Gate::new();
    if let Ok(acquired) = &mut gate.acquired {
        acquired.account.withdrawable = Notional::from_atoms(62_985_780_000_000).unwrap();
    }
    assert_eq!(gate.run().0.verdict, Verdict::Pass);
}

#[test]
fn the_rounded_s1_price_and_every_order_value_must_reach_the_minimum() {
    // 12 USDC for 0.0003 BTC needs 40,000. A bid of 44,445 gives 40,000.5,
    // rounded down to 40,000: exactly the minimum with margin.
    let mut gate = Gate::new();
    gate.book = Some((price(444_450), price(444_460)));
    let (check, schedule) = gate.run();
    assert_eq!(check.verdict, Verdict::Pass, "{}", check.note);
    assert_eq!(schedule.unwrap().s1_price, price(400_000));
    // A bid of 44,444.4: 90% is 39,999.96, rounded down to 39,999; S1 is
    // worth 11.9997 USDC.
    let mut gate = Gate::new();
    gate.book = Some((price(444_444), price(444_450)));
    gate.fails("S1 order value 11.9997 USDC is below 12 USDC");
    // At a low price, the sell orders fall below the minimum as well.
    let mut gate = Gate::new();
    gate.book = Some((price(300_000), price(300_010)));
    gate.fails("S4 order value 9 USDC is below 12 USDC");
    gate.fails("S6 order value 9 USDC is below 12 USDC");
    // Below 10,000 the S1 price keeps five significant figures: one decimal.
    let mut gate = Gate::new();
    gate.book = Some((price(99_999), price(100_000)));
    let (check, _) = gate.run();
    assert!(check.note.contains("S1 price 8999.9 "), "{}", check.note);
}

#[test]
fn historical_and_boundary_rows_never_count_as_live() {
    assert_eq!(
        timing(CONNECTED - BOUNDARY_MS - 1, CONNECTED),
        Timing::Historical
    );
    assert_eq!(timing(CONNECTED - BOUNDARY_MS, CONNECTED), Timing::Boundary);
    assert_eq!(timing(CONNECTED + BOUNDARY_MS, CONNECTED), Timing::Boundary);
    assert_eq!(timing(CONNECTED + BOUNDARY_MS + 1, CONNECTED), Timing::Live);

    // A replayed order update and a replayed fill are not counted live.
    let mut scenario = Scenario::new();
    let replay = live_row(&Orders::new().old);
    scenario.live_orders.insert(0, replay);
    scenario.live_fills.insert(0, scenario.initial_fills[0]);
    let checks = scenario.run();
    assert!(checks.iter().all(|check| check.verdict == Verdict::Pass));
    assert!(
        note_of(&checks, "live_orders").contains("for 4 orders, 1 historical or boundary rows"),
        "{}",
        note_of(&checks, "live_orders")
    );
    assert!(
        note_of(&checks, "live_fills").contains("3 live userFills rows, 1 historical"),
        "{}",
        note_of(&checks, "live_fills")
    );

    // A cancellation at T0 + 2 s is a boundary event: it does not cover the
    // sequence, although it is live against the connection.
    let mut scenario = Scenario::new();
    let early = Wire::new(10, Side::Buy, 300, "open", T0 - 10_000, T0 - 10_000);
    scenario.live_orders[0] = live_row(&early);
    scenario.live_orders[1] = live_row(&early.at("canceled", T0 + BOUNDARY_MS));
    scenario.orders[1] = history(&early.at("canceled", T0 + BOUNDARY_MS));
    let checks = scenario.run();
    assert_eq!(verdict_of(&checks, "live_orders"), Verdict::Pass);
    assert_eq!(verdict_of(&checks, "live_coverage"), Verdict::Fail);
    // Fills only before T0 do not cover the sequence either.
    let mut scenario = Scenario::new();
    for row in &mut scenario.live_fills {
        row.time_ms = T0;
    }
    assert_eq!(scenario.verdict("live_coverage"), Verdict::Fail);
    // A non-zero position streamed before T0 does not cover it.
    let mut scenario = Scenario::new();
    scenario.stream_positions = vec![(T0 - 1_000, 300), (T0 + 485_000, 0)];
    let checks = scenario.run();
    assert!(note_of(&checks, "live_coverage").contains("non-zero streamed position NO"));
    // Without an announced T0 nothing covers the sequence.
    let mut scenario = Scenario::new();
    scenario.schedule = None;
    scenario.preconditions = check("preconditions", Verdict::Fail, "T0 not announced".into());
    let checks = scenario.run();
    assert_eq!(verdict_of(&checks, "preconditions"), Verdict::Fail);
    assert_eq!(verdict_of(&checks, "live_coverage"), Verdict::Fail);
    assert_eq!(verdict_of(&checks, "perps_collateral"), Verdict::Fail);
    assert!(!verdict(&audit_checks(), &checks, false).0);
}

#[test]
fn live_orders_and_fills_are_reconciled_in_both_directions() {
    // historicalOrders shows an order changed live without a live update.
    let mut scenario = Scenario::new();
    scenario.live_orders.retain(|row| row.oid.get() != 12);
    let checks = scenario.run();
    assert_eq!(verdict_of(&checks, "live_orders"), Verdict::Fail);
    assert!(note_of(&checks, "live_orders").contains("1 of 4 orders placed or changed live"));
    // An order placed before the connection and canceled live as well.
    let mut scenario = Scenario::new();
    scenario.orders.push(history(&Wire::new(
        20,
        Side::Buy,
        300,
        "canceled",
        START + 30,
        T0 + 300_000,
    )));
    assert_eq!(scenario.verdict("live_orders"), Verdict::Fail);
    // Orders of other coins are outside the instrument.
    let mut scenario = Scenario::new();
    let other = history(&Wire {
        coin: "ETH",
        ..Wire::new(21, Side::Buy, 300, "canceled", T0 + 290_000, T0 + 300_000)
    });
    assert!(!other.instrument && other.original.is_none());
    scenario.orders.push(other);
    assert_eq!(scenario.verdict("live_orders"), Verdict::Pass);

    // A status after a terminal one, and a status time going back.
    let mut scenario = Scenario::new();
    let reopened = Orders::new().s3.at("open", T0 + 130_000);
    scenario.live_orders.push(live_row(&reopened));
    scenario.orders[2] = history(&reopened);
    assert_eq!(scenario.verdict("live_orders"), Verdict::Fail);
    let mut scenario = Scenario::new();
    scenario.live_orders.swap(0, 1);
    assert_eq!(scenario.verdict("live_orders"), Verdict::Fail);
    // Repeating a terminal status is tolerated.
    let mut scenario = Scenario::new();
    let repeat = scenario.live_orders[1];
    scenario.live_orders.push(repeat);
    assert_eq!(scenario.verdict("live_orders"), Verdict::Pass);

    // An order missing from historicalOrders (each compared field has its
    // own test below).
    let mut scenario = Scenario::new();
    scenario.orders.retain(|detail| detail.oid.get() != 12);
    let checks = scenario.run();
    assert_eq!(verdict_of(&checks, "live_orders"), Verdict::Fail);
    assert!(note_of(&checks, "live_orders").contains("1 missing from historicalOrders"));

    // A REST fill with a live venue time that never arrived live.
    let mut scenario = Scenario::new();
    scenario.live_fills.remove(1);
    let checks = scenario.run();
    assert_eq!(verdict_of(&checks, "live_fills"), Verdict::Fail);
    assert!(note_of(&checks, "live_fills").contains("1 of 3 REST fills"));
    // A live fill with another payload, or of an unknown order.
    let mut scenario = Scenario::new();
    scenario.live_fills[1].price = Price::from_atoms(1).unwrap();
    assert_eq!(scenario.verdict("live_fills"), Verdict::Fail);
    let mut scenario = Scenario::new();
    scenario.orders.retain(|detail| detail.oid.get() != 13);
    scenario.live_orders.retain(|row| row.oid.get() != 13);
    assert_eq!(scenario.verdict("live_fills"), Verdict::Fail);
}

/// A change to one order row.
type Replace = fn(&Wire) -> Wire;

/// The note of `live_orders` with one order's history row replaced.
fn with_history(replace: impl Fn(&Wire) -> Wire) -> (Verdict, String) {
    let mut scenario = Scenario::new();
    let manual = Orders::new();
    let row = replace(&manual.s4.at("filled", T0 + 180_000));
    scenario.orders[3] = history(&row);
    let checks = scenario.run();
    (
        verdict_of(&checks, "live_orders"),
        note_of(&checks, "live_orders"),
    )
}

/// Lot 08-C-R3 finding R3-F1 (campaign 2): foreign rows arrive with the
/// adapter's placeholder sizes. The comparison reads the observed values,
/// never the placeholders, and every field agrees.
#[test]
fn foreign_rows_are_compared_on_their_observed_values_not_placeholders() {
    let scenario = Scenario::new();
    for row in &scenario.live_orders {
        assert_eq!(row.owner, Owner::Foreign);
        assert_eq!((row.original.atoms(), row.price.atoms()), (0, 1));
        assert!(row.venue_values().is_some());
    }
    let checks = scenario.run();
    assert_eq!(verdict_of(&checks, "live_orders"), Verdict::Pass);
    let note = note_of(&checks, "live_orders");
    assert!(
        note.contains(
            "8 live orderUpdates rows (canceled 1, filled 3, open 4) for 4 orders, 0 historical or \
             boundary rows not counted; last live row agrees with historicalOrders on every field \
             for 4; 0 missing from historicalOrders; fields that differ (orders): none; fields \
             unavailable (orders): none; 0 of 4"
        ),
        "{note}"
    );
    // The comparison before the correction: placeholders against the
    // venue's sizes, so every order differed (campaign 2: 4 of 4).
    let differed = scenario
        .live_orders
        .iter()
        .filter(|row| {
            scenario
                .orders
                .iter()
                .any(|detail| detail.oid == row.oid && detail.original != Some(row.original))
        })
        .count();
    assert_eq!(differed, scenario.live_orders.len());
}

/// Each compared field: equal passes (the planned scenario), a single
/// different value fails with a diagnostic naming only that field.
#[test]
fn each_compared_field_has_its_own_diagnostic() {
    assert_eq!(ORDER_FIELDS.len(), 9);
    let cases: [(&str, Replace); 8] = [
        ("status", |row| Wire {
            status: "canceled",
            ..row.clone()
        }),
        ("side", |row| Wire {
            side: Side::Buy,
            ..row.clone()
        }),
        ("owner", |row| Wire {
            cloid: Some(cloid(SESSION, 3)),
            ..row.clone()
        }),
        ("placement time", |row| Wire {
            placed_ms: row.placed_ms - 1,
            ..row.clone()
        }),
        ("status time", |row| Wire {
            status_ms: row.status_ms + 1,
            ..row.clone()
        }),
        ("limit price", |row| Wire {
            limit: "45601.0",
            ..row.clone()
        }),
        ("original size", |row| Wire {
            original: "0.00031".to_owned(),
            ..row.clone()
        }),
        ("remaining size", |row| Wire {
            remaining: "0.00001".to_owned(),
            ..row.clone()
        }),
    ];
    for (name, replace) in cases {
        let (verdict, note) = with_history(replace);
        assert_eq!(verdict, Verdict::Fail, "{name}: {note}");
        assert!(
            note.contains(&format!(
                "for 3; 0 missing from historicalOrders; fields that differ (orders): {name} 1; \
                 fields unavailable (orders): none;"
            )),
            "{name}: {note}"
        );
    }
    // Another coin: the instrument differs, and the history decodes no
    // price or size for it: unavailable, not zero.
    let (verdict, note) = with_history(|row| Wire {
        coin: "ETH",
        ..row.clone()
    });
    assert_eq!(verdict, Verdict::Fail);
    assert!(
        note.contains(
            "fields that differ (orders): instrument 1; fields unavailable (orders): limit price \
             1, original size 1, remaining size 1;"
        ),
        "{note}"
    );
    // Equal values on every field pass, including a zero remaining size.
    let (verdict, note) = with_history(Wire::clone);
    assert_eq!(verdict, Verdict::Pass, "{note}");
}

/// Unavailable is never zero and never an agreement: a value one side does
/// not decode fails the check with its own diagnostic, whichever side.
#[test]
fn an_unavailable_field_is_never_an_agreement() {
    // The history does not decode a size or classify the status.
    let (verdict, note) = with_history(|row| Wire {
        remaining: "x".to_owned(),
        ..row.clone()
    });
    assert_eq!(verdict, Verdict::Fail);
    assert!(
        note.contains(
            "fields that differ (orders): none; fields unavailable (orders): remaining size 1;"
        ),
        "{note}"
    );
    let (verdict, note) = with_history(|row| Wire {
        status: "triggered",
        ..row.clone()
    });
    assert_eq!(verdict, Verdict::Fail);
    assert!(
        note.contains("fields unavailable (orders): status 1;"),
        "{note}"
    );
    // The live row's price or sizes are undecodable or off the size step:
    // the adapter keeps no observed values (no fault for a foreign row).
    for (limit, original) in [("-1", "0.0003"), ("45600.0", "0.000305")] {
        let mut scenario = Scenario::new();
        let manual = Orders::new();
        let row = Wire {
            limit,
            original: original.to_owned(),
            ..manual.s4.at("filled", T0 + 180_000)
        };
        let parsed = live_row(&row);
        assert_eq!(parsed.venue_values(), None);
        scenario.live_orders[5] = parsed;
        let checks = scenario.run();
        assert_eq!(verdict_of(&checks, "live_orders"), Verdict::Fail);
        assert!(
            note_of(&checks, "live_orders").contains(
                "fields that differ (orders): none; fields unavailable (orders): limit price 1, \
                 original size 1, remaining size 1;"
            ),
            "{}",
            note_of(&checks, "live_orders")
        );
    }
    // A zero remaining size on both sides agrees; zero against unavailable
    // does not.
    let detail = history(&Orders::new().s4.at("filled", T0 + 180_000));
    assert_eq!(detail.remaining, Some(Quantity::from_atoms(0)));
    let row = live_row(&Orders::new().s4.at("filled", T0 + 180_000));
    assert_eq!(compare_order(&row, &detail)[8], Field::Agrees);
    let missing = OrderDetail {
        remaining: None,
        ..detail
    };
    assert_eq!(compare_order(&row, &missing)[8], Field::Unavailable);
}

/// Orders of ours keep their validated values: a size difference fails as
/// strictly as before, with the size named.
#[test]
fn engine_owned_rows_stay_strict() {
    let ours = |wire: Wire| Wire {
        cloid: Some(cloid(SESSION, wire.oid)),
        ..wire
    };
    let manual = Orders::new();
    let stream: Vec<Wire> = manual.stream().into_iter().map(ours).collect();
    let past: Vec<Wire> = manual.history().into_iter().map(ours).collect();
    let mut scenario = Scenario::new();
    scenario.live_orders = updates(&stream.iter().collect::<Vec<_>>());
    scenario.orders = details(&past.iter().collect::<Vec<_>>());
    assert!(
        scenario
            .live_orders
            .iter()
            .all(|row| matches!(row.owner, Owner::Ours(_)) && row.observed.is_none())
    );
    assert_eq!(scenario.verdict("live_orders"), Verdict::Pass);
    let mut changed = past[3].clone();
    changed.original = "0.00031".to_owned();
    scenario.orders[3] = history(&changed);
    let checks = scenario.run();
    assert_eq!(verdict_of(&checks, "live_orders"), Verdict::Fail);
    assert!(
        note_of(&checks, "live_orders").contains("fields that differ (orders): original size 1;")
    );
    // Ours on the stream, foreign in the history: the owner differs.
    let mut scenario = Scenario::new();
    scenario.live_orders[5] = live_row(&ours(manual.s4.at("filled", T0 + 180_000)));
    let checks = scenario.run();
    assert_eq!(verdict_of(&checks, "live_orders"), Verdict::Fail);
    assert!(
        note_of(&checks, "live_orders").contains("fields that differ (orders): owner 1;"),
        "{}",
        note_of(&checks, "live_orders")
    );
    // An invalid size on a row of ours is still an adapter fault.
    let invalid = Wire {
        original: "0.000305".to_owned(),
        ..ours(manual.s4.clone())
    };
    let data = Value::Array(vec![invalid.json(false)]).to_string();
    assert!(parse_order_updates(&data, &scope()).is_err());
}

/// The owner-only rows of the report carry every compared field, so a
/// later reading can re-derive the live order comparison.
#[test]
fn the_report_keeps_the_live_order_rows_for_the_owner() {
    let scenario = Scenario::new();
    let text = order_rows_detail(&scenario.live_orders, &scenario.orders, CONNECTED, |oid| {
        (oid == 12).then_some(3)
    });
    assert!(
        text.starts_with("live order updates (BTC, arrival order; fields status, side, owner,")
    );
    assert_eq!(text.lines().count(), 9);
    assert!(
        text.contains(
            "  O4 Live foreign BTC sell placed 2026-12-07T15:58:00.000Z status filled at \
             2026-12-07T15:58:00.000Z limit 45600 orig 0.0003 remaining 0; history: every field \
             agrees"
        ),
        "{text}"
    );
    assert!(text.contains("  L1 Live foreign BTC buy placed"), "{text}");
    assert!(!text.contains("0x"), "{text}");
}

#[test]
fn streamed_positions_follow_the_window_fill_chain() {
    // Delivery delays across channels: skipped and repeated chain points.
    let mut scenario = Scenario::new();
    scenario.stream_positions = vec![(T0, 0), (T0 + 200_000, 300), (T0 + 485_000, 0)];
    assert_eq!(scenario.verdict("live_position"), Verdict::Pass);
    // Going back along the chain: 600 after 300.
    let mut scenario = Scenario::new();
    scenario.stream_positions = vec![
        (T0, 0),
        (T0 + 125_000, 600),
        (T0 + 185_000, 300),
        (T0 + 190_000, 600),
        (T0 + 485_000, 0),
    ];
    assert_eq!(scenario.verdict("live_position"), Verdict::Fail);
    // A position the chain never reached.
    let mut scenario = Scenario::new();
    scenario.stream_positions.insert(3, (T0 + 150_000, 450));
    assert_eq!(scenario.verdict("live_position"), Verdict::Fail);
    // The last streamed position is not the chain end.
    let mut scenario = Scenario::new();
    scenario.stream_positions.truncate(5);
    assert_eq!(scenario.verdict("live_position"), Verdict::Fail);
    // Fills of the initial history are not part of the window chain: a
    // position from them fails.
    let mut scenario = Scenario::new();
    scenario.stream_positions.insert(1, (T0 + 1_000, 820));
    assert_eq!(scenario.verdict("live_position"), Verdict::Fail);
    // A fill whose start position is not the running position.
    let mut scenario = Scenario::new();
    scenario.final_fills[4].start_position = SignedQuantity::from_atoms(250);
    scenario.live_fills[2].start_position = SignedQuantity::from_atoms(250);
    let checks = scenario.run();
    assert_eq!(verdict_of(&checks, "live_position"), Verdict::Fail);
    assert!(note_of(&checks, "live_position").contains("1 not linked"));
    // Unlinked fills fail even when the chain ends at the final position and
    // the stream follows it.
    let mut scenario = Scenario::new();
    scenario.final_fills[3].start_position = SignedQuantity::from_atoms(500);
    scenario.live_fills[1].start_position = SignedQuantity::from_atoms(500);
    scenario.stream_positions = vec![
        (T0, 0),
        (T0 + 125_000, 600),
        (T0 + 185_000, 200),
        (T0 + 485_000, 0),
    ];
    let checks = scenario.run();
    assert_eq!(verdict_of(&checks, "live_position"), Verdict::Fail);
    let note = note_of(&checks, "live_position");
    assert!(note.contains("2 not linked"), "{note}");
    assert!(note.contains("0 not following the chain"), "{note}");
    // The chain does not end at the final position.
    let mut scenario = Scenario::new();
    scenario.collateral[1] = scenario.collateral[1].map(|state| Collateral {
        position: 300,
        ..state
    });
    assert_eq!(scenario.verdict("live_position"), Verdict::Fail);
    // Fills at one venue time are ordered by linkage, not by trade id.
    let rows = [
        fill(31, 8, T0 + 120_000, Side::Buy, 400, 200),
        fill(31, 9, T0 + 120_000, Side::Buy, 200, 0),
    ];
    let chain = Chain::build(0, &rows);
    assert_eq!(chain.broken, 0);
    assert_eq!(chain.end(), 600);
    assert_eq!(chain.off_walk(&[(0, 0), (1, 200), (2, 600)]), 0);
    assert_eq!(chain.off_walk(&[(0, 600), (1, 200)]), 1);
    // The position at a time counts the fills strictly before it.
    let scenario = Scenario::new();
    let chain = Chain::build(0, &scenario.reconciliation().added_fills);
    assert_eq!(chain.at(T0 + 180_000), 600);
    assert_eq!(chain.at(T0 + 180_001), 300);
    assert_eq!(chain.at(START), 0);
    // No stream frame: not applicable, which the verdict does not accept.
    let mut scenario = Scenario::new();
    scenario.stream_positions.clear();
    let checks = scenario.run();
    assert_eq!(verdict_of(&checks, "live_position"), Verdict::NotApplicable);
    assert!(!verdict(&audit_checks(), &checks, true).0);
}

#[test]
fn live_funding_is_required_when_the_schedule_expects_a_settlement() {
    // Expected and missing: the settlement never arrived live.
    let mut scenario = Scenario::new();
    scenario.live_funding.clear();
    scenario.final_funding.clear();
    let checks = scenario.run();
    assert_eq!(verdict_of(&checks, "live_funding"), Verdict::Fail);
    assert!(!verdict(&audit_checks(), &checks, true).0);
    // Expected, on another position than the window chain at the hour.
    let mut scenario = Scenario::new();
    let other = SignedQuantity::from_atoms(600);
    scenario.live_funding[0].position = other;
    scenario.final_funding[0].position = other;
    assert_eq!(scenario.verdict("live_funding"), Verdict::Fail);
    // Expected, but more than a minute after the hour.
    let mut scenario = Scenario::new();
    scenario.live_funding[0].time_ms = HOUR + FUNDING_MARGIN_MS;
    scenario.final_funding[0].time_ms = HOUR + FUNDING_MARGIN_MS;
    assert_eq!(scenario.verdict("live_funding"), Verdict::Fail);
    // Expected, but not confirmed by the final history.
    let mut scenario = Scenario::new();
    scenario.final_funding[0].amount = Funding::from_atoms(-1);
    assert_eq!(scenario.verdict("live_funding"), Verdict::Fail);
    // A replayed settlement does not count.
    let mut scenario = Scenario::new();
    scenario.live_funding[0].time_ms = CONNECTED - BOUNDARY_MS - 1;
    assert_eq!(scenario.verdict("live_funding"), Verdict::Fail);

    // Not expected: reported UNQUALIFIED, not required.
    let mut scenario = Scenario::new();
    scenario.schedule = Some(schedule(None));
    scenario.live_funding.clear();
    scenario.final_funding.clear();
    scenario.collateral[1] = scenario.collateral[1].map(|state| Collateral {
        account_value: state.account_value + 4_000_000_000,
        ..state
    });
    let checks = scenario.run();
    assert_eq!(verdict_of(&checks, "live_funding"), Verdict::NotApplicable);
    assert!(note_of(&checks, "live_funding").starts_with("UNQUALIFIED"));
    let mut audit = audit_checks();
    audit[9].verdict = Verdict::NotApplicable;
    let (qualified, text) = verdict(&audit, &checks, false);
    assert!(qualified, "{text}");
    assert!(text.contains("funding: UNQUALIFIED"), "{text}");
    assert!(
        text.contains("required checks: 19 (audit 11, live 8)"),
        "{text}"
    );
    // The same N/A checks when a settlement was expected: not qualified.
    let (qualified, text) = verdict(&audit, &checks, true);
    assert!(!qualified);
    assert!(
        text.contains("required but not applicable: funding_position, live_funding"),
        "{text}"
    );
    // Not expected but inconsistent: a failure.
    let mut scenario = Scenario::new();
    scenario.schedule = Some(schedule(None));
    scenario.live_funding[0].position = SignedQuantity::from_atoms(600);
    scenario.final_funding[0].position = SignedQuantity::from_atoms(600);
    let checks = scenario.run();
    assert_eq!(verdict_of(&checks, "live_funding"), Verdict::Fail);
    assert!(!verdict(&audit_checks(), &checks, false).0);
    // A replayed settlement is historical: it is neither required nor
    // checked against the window chain.
    let mut scenario = Scenario::new();
    scenario.schedule = Some(schedule(None));
    let replay = settlement(CONNECTED - BOUNDARY_MS - 1, -1_000_000, 600);
    scenario.live_funding = vec![replay];
    scenario.final_funding = vec![replay];
    let checks = scenario.run();
    assert_eq!(verdict_of(&checks, "live_funding"), Verdict::NotApplicable);
    assert!(note_of(&checks, "live_funding").contains("0 live settlement(s)"));
}

#[test]
fn a_settlement_is_expected_only_with_a_full_hour_and_a_minute_in_the_hold() {
    // The hold runs from T0+180 s to T0+480 s; the hour needs 60 s after it.
    assert_eq!(expected_settlement(3_180_000), Some(3_600_000));
    assert_eq!(expected_settlement(3_179_999), None);
    assert_eq!(expected_settlement(3_419_999), Some(3_600_000));
    // From T0+180 s on or after the hour, the next hour is outside the hold.
    assert_eq!(expected_settlement(3_420_000), None);
    assert_eq!(expected_settlement(600_000), None);
}

#[test]
fn a_required_check_that_is_not_applicable_prevents_qualification() {
    let live = Scenario::new().run();
    for index in 0..12 {
        let mut audit = audit_checks();
        audit[index].verdict = Verdict::NotApplicable;
        let expected = index == 9;
        // funding_position is optional only when no settlement is expected.
        assert_eq!(verdict(&audit, &live, false).0, expected, "{index}");
        assert!(!verdict(&audit, &live, true).0, "{index}");
        audit[index].verdict = Verdict::Fail;
        assert!(!verdict(&audit, &live, false).0, "{index}");
    }
    for index in 0..live.len() {
        let mut checks = live.clone();
        checks[index].verdict = Verdict::NotApplicable;
        let optional = checks[index].name == "live_funding";
        assert_eq!(
            verdict(&audit_checks(), &checks, false).0,
            optional,
            "{index}"
        );
        assert!(!verdict(&audit_checks(), &checks, true).0, "{index}");
    }
    let (qualified, text) = verdict(&[], &[], true);
    assert!(!qualified);
    assert!(text.contains("no check"), "{text}");
}

#[test]
fn each_live_inconsistency_fails_its_check() {
    let mut scenario = Scenario::new();
    scenario.modes[1] = Some(AccountMode::Unsupported(UnsupportedMode::Default));
    assert_eq!(scenario.verdict("account_mode"), Verdict::Fail);
    scenario.modes = [None, Some(AccountMode::Standard)];
    assert_eq!(scenario.verdict("account_mode"), Verdict::Fail);

    let mut scenario = Scenario::new();
    scenario.collateral[0] = scenario.collateral[0].map(|state| Collateral {
        withdrawable: 0,
        ..state
    });
    assert_eq!(scenario.verdict("perps_collateral"), Verdict::Fail);
    // Initial withdrawable below the schedule's requirement.
    let mut scenario = Scenario::new();
    scenario.collateral[0] = scenario.collateral[0].map(|state| Collateral {
        withdrawable: 53 * USDC - 1,
        ..state
    });
    assert_eq!(scenario.verdict("perps_collateral"), Verdict::Fail);

    // The account value moved by more than the tolerance (five rows: 5 ÂµUSDC).
    let mut scenario = Scenario::new();
    scenario.collateral[1] = scenario.collateral[1].map(|state| Collateral {
        account_value: state.account_value + 6 * MICRO,
        ..state
    });
    assert_eq!(scenario.verdict("collateral_change"), Verdict::Fail);
    let mut scenario = Scenario::new();
    scenario.collateral[1] = scenario.collateral[1].map(|state| Collateral {
        account_value: state.account_value + 4 * MICRO,
        ..state
    });
    assert_eq!(scenario.verdict("collateral_change"), Verdict::Pass);

    // A position left open: no exact collateral comparison (not applicable,
    // which the verdict refuses), and the coverage requires a flat end.
    let mut scenario = Scenario::new();
    scenario.collateral[1] = scenario.collateral[1].map(|state| Collateral {
        position: 300,
        ..state
    });
    let checks = scenario.run();
    assert_eq!(
        verdict_of(&checks, "collateral_change"),
        Verdict::NotApplicable
    );
    assert_eq!(verdict_of(&checks, "live_coverage"), Verdict::Fail);

    // Coverage: no cancellation, no open before the cancellation, no fill,
    // no position, an open order, a non-flat last frame, an overflow.
    let mut scenario = Scenario::new();
    scenario.live_orders.retain(|row| row.oid.get() != 10);
    assert_eq!(scenario.verdict("live_coverage"), Verdict::Fail);
    let mut scenario = Scenario::new();
    scenario.live_orders.remove(0);
    assert_eq!(scenario.verdict("live_coverage"), Verdict::Fail);
    let mut scenario = Scenario::new();
    scenario.live_fills.clear();
    assert_eq!(scenario.verdict("live_coverage"), Verdict::Fail);
    let mut scenario = Scenario::new();
    scenario.stream_positions = vec![(T0 + 1_000, 0), (T0 + 2_000, 0)];
    assert_eq!(scenario.verdict("live_coverage"), Verdict::Fail);
    let mut scenario = Scenario::new();
    scenario.open_orders = Some(1);
    assert_eq!(scenario.verdict("live_coverage"), Verdict::Fail);
    let mut scenario = Scenario::new();
    scenario.stream_positions.push((T0 + 550_000, 300));
    assert_eq!(scenario.verdict("live_coverage"), Verdict::Fail);
    let mut scenario = Scenario::new();
    scenario.overflow = true;
    assert_eq!(scenario.verdict("live_coverage"), Verdict::Fail);
}

#[test]
fn nothing_live_is_not_applicable_and_not_qualified() {
    let mut scenario = Scenario::new();
    scenario.final_fills = scenario.initial_fills.clone();
    scenario.final_funding.clear();
    scenario.live_orders.clear();
    scenario.live_fills.clear();
    scenario.live_funding.clear();
    scenario.stream_positions.clear();
    scenario.orders.truncate(1);
    scenario.collateral[1] = scenario.collateral[0];
    let checks = scenario.run();
    for name in ["live_orders", "live_fills", "live_position"] {
        assert_eq!(verdict_of(&checks, name), Verdict::NotApplicable, "{name}");
    }
    assert_eq!(verdict_of(&checks, "collateral_change"), Verdict::Pass);
    assert_eq!(verdict_of(&checks, "live_coverage"), Verdict::Fail);
    let (qualified, text) = verdict(&audit_checks(), &checks, true);
    assert!(!qualified);
    assert!(
        text.contains("required but not applicable: live_orders, live_fills, live_position"),
        "{text}"
    );
}

/// The campaign's account address in the fixtures.
const USER: &str = "0x1111111111111111111111111111111111111111";

/// A scripted account WebSocket: one campaign's frames in arrival order.
struct Script(Option<Scripted>);

struct Scripted(VecDeque<Frame>);

impl Connector for Script {
    type Connection = Scripted;

    async fn connect(&mut self) -> Result<Scripted, TransportError> {
        self.0.take().ok_or(TransportError::Closed)
    }
}

impl Connection for Scripted {
    async fn send_text(&mut self, _: Utf8Bytes) -> Result<(), TransportError> {
        Ok(())
    }

    async fn next_frame(&mut self) -> Result<Frame, TransportError> {
        self.0.pop_front().ok_or(TransportError::Closed)
    }

    async fn close(&mut self) {}
}

fn text(channel: &str, data: &Value) -> Frame {
    Frame::Text(json!({"channel": channel, "data": data}).to_string().into())
}

fn clearinghouse(position: i128, wall_ms: u64) -> Value {
    let positions = if position == 0 {
        // The venue omits a flat position.
        json!([])
    } else {
        json!([{"type": "oneWay", "position": {"coin": "BTC", "szi": decimal(position, 6),
            "entryPx": "48000.0", "positionValue": "28.8", "unrealizedPnl": "0.0",
            "returnOnEquity": "0.0", "liquidationPx": null, "marginUsed": "1.44",
            "maxLeverage": 40, "leverage": {"type": "cross", "value": 20},
            "cumFunding": {"allTime": "0.0", "sinceOpen": "0.0", "sinceChange": "0.0"}}}])
    };
    json!({"user": USER, "clearinghouseStates": [["", {
        "marginSummary": {"accountValue": "100.0", "totalNtlPos": "0.0", "totalRawUsd": "100.0",
            "totalMarginUsed": "0.0"},
        "crossMarginSummary": {"accountValue": "100.0", "totalNtlPos": "0.0",
            "totalRawUsd": "100.0", "totalMarginUsed": "0.0"},
        "crossMaintenanceMarginUsed": "0.0", "withdrawable": "100.0",
        "assetPositions": positions, "time": wall_ms}]]})
}

/// The raw account stream of the planned sequence, with the wall receipt
/// time of each frame. As observed in campaign 2, a market order's
/// `userFills` row arrives before its `orderUpdates` rows when
/// `fills_first`, and `userEvents` repeats fills and settlements.
fn campaign_frames(fills_first: bool) -> Vec<(u64, Frame)> {
    let manual = Orders::new();
    let order_frame = |rows: &[Wire]| {
        text(
            "orderUpdates",
            &Value::Array(rows.iter().map(|row| row.json(false)).collect()),
        )
    };
    let live_fill = |json: Value| {
        [
            text("userFills", &json!({"user": USER, "fills": [json]})),
            text("user", &json!({"fills": [json]})),
        ]
    };
    let mut frames: Vec<(u64, Frame)> = Vec::new();
    let mut at = |wall: u64, frame: Frame| frames.push((wall, frame));
    for kind in [
        "orderUpdates",
        "userFills",
        "userFundings",
        "allDexsClearinghouseState",
        "userEvents",
    ] {
        at(
            CONNECTED,
            text(
                "subscriptionResponse",
                &json!({"method": "subscribe", "subscription": {"type": kind, "user": USER}}),
            ),
        );
    }
    at(
        CONNECTED + 10,
        text(
            "userFills",
            &json!({"user": USER, "isSnapshot": true, "fills": [
                fill_json(1, 1, START + 10, Side::Buy, 820, 0, 0),
                fill_json(2, 2, START + 20, Side::Sell, 820, 820, 0)]}),
        ),
    );
    at(
        CONNECTED + 20,
        text(
            "userFundings",
            &json!({"user": USER, "isSnapshot": true, "fundings": []}),
        ),
    );
    at(
        CONNECTED + 100,
        text(
            "allDexsClearinghouseState",
            &clearinghouse(0, CONNECTED + 100),
        ),
    );
    // A replayed update of the earlier order: historical, never live.
    at(
        CONNECTED + 200,
        order_frame(std::slice::from_ref(&manual.old)),
    );
    at(
        T0 + 10_000,
        text("allDexsClearinghouseState", &clearinghouse(0, T0 + 10_000)),
    );
    // S1 placed, S2 canceled.
    at(T0 + 30_100, order_frame(std::slice::from_ref(&manual.s1)));
    // An order on another coin: not a live row of the instrument.
    at(
        T0 + 60_100,
        order_frame(&[Wire {
            coin: "ETH",
            limit: "3000.0",
            ..Wire::new(30, Side::Buy, 100_000, "open", T0 + 60_000, T0 + 60_000)
        }]),
    );
    at(
        T0 + 90_100,
        order_frame(&[manual.s1.at("canceled", T0 + 90_000)]),
    );
    // S3, S4 and S6: market orders.
    let market = [
        (
            &manual.s3,
            fill_json(11, 11, T0 + 120_000, Side::Buy, 600, 0, 0),
            600,
        ),
        (
            &manual.s4,
            fill_json(12, 12, T0 + 180_000, Side::Sell, 300, 600, -3 * USDC / 100),
            300,
        ),
        (
            &manual.s6,
            fill_json(13, 13, T0 + 480_000, Side::Sell, 300, 300, -2 * USDC / 100),
            0,
        ),
    ];
    for (order, fill, position) in market {
        let wall = order.placed_ms + 100;
        let orders = order_frame(&[order.clone(), order.at("filled", order.placed_ms)]);
        let [fills, duplicate] = live_fill(fill);
        if fills_first {
            at(wall, fills);
            at(wall + 1, duplicate);
            at(wall + 2, orders);
        } else {
            at(wall, orders);
            at(wall + 1, fills);
            at(wall + 2, duplicate);
        }
        at(
            wall + 5_000,
            text(
                "allDexsClearinghouseState",
                &clearinghouse(position, wall + 5_000),
            ),
        );
        if order.oid == manual.s4.oid {
            // The settlement at the hour on the held 0.0003, repeated by
            // userEvents, then the held position.
            let funding = json!({"time": HOUR, "coin": "BTC", "usdc": "-0.004", "szi": "0.0003",
                "fundingRate": "0.0000125", "nSamples": null});
            at(
                HOUR + 100,
                text(
                    "userFundings",
                    &json!({"user": USER, "fundings": [funding]}),
                ),
            );
            at(HOUR + 101, text("user", &json!({"funding": funding})));
            at(
                HOUR + 5_000,
                text(
                    "allDexsClearinghouseState",
                    &clearinghouse(300, HOUR + 5_000),
                ),
            );
        }
    }
    at(
        T0 + 540_000,
        text("allDexsClearinghouseState", &clearinghouse(0, T0 + 540_000)),
    );
    frames
}

/// Decodes the frames with the real account session and keeps the live
/// rows as the campaign does.
fn stream(frames: Vec<(u64, Frame)>) -> LiveRows {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        let (walls, frames): (Vec<u64>, VecDeque<Frame>) = frames.into_iter().unzip();
        let mut connector = Script(Some(Scripted(frames)));
        let mut session = UserSession::connect(&mut connector, scope(), NonZeroU64::MIN, deadline)
            .await
            .unwrap();
        let mut rows = LiveRows::default();
        for wall in walls {
            if let Some(evidence) = session.next(deadline).await.unwrap() {
                rows.collect(&evidence, wall);
            }
        }
        assert!(session.has_initial_evidence());
        assert_eq!(session.next(deadline).await, Err(StreamError::Transport));
        rows
    })
}

/// REST answers after the window, through the real parsers.
struct Rest {
    initial_fills: Vec<FillRow>,
    final_fills: Vec<FillRow>,
    final_funding: Vec<FundingRow>,
    orders: Vec<OrderDetail>,
}

impl Rest {
    fn new(history: &[Wire]) -> Self {
        let instrument = |rows: Vec<FillObservation>| {
            rows.into_iter()
                .filter_map(|row| match row {
                    FillObservation::Instrument(fill) => Some(fill),
                    FillObservation::Foreign { .. } => None,
                })
                .collect::<Vec<_>>()
        };
        let initial = json!([
            fill_json(1, 1, START + 10, Side::Buy, 820, 0, 0),
            fill_json(2, 2, START + 20, Side::Sell, 820, 820, 0)
        ]);
        let mut all = initial.as_array().unwrap().clone();
        all.extend([
            fill_json(11, 11, T0 + 120_000, Side::Buy, 600, 0, 0),
            fill_json(12, 12, T0 + 180_000, Side::Sell, 300, 600, -3 * USDC / 100),
            fill_json(13, 13, T0 + 480_000, Side::Sell, 300, 300, -2 * USDC / 100),
            // Another coin: outside the instrument.
            json!({"coin": "ETH", "px": "3000.0", "sz": "0.01", "side": "B", "time": START + 30,
                "startPosition": "0.0", "dir": "Open Long", "closedPnl": "0.0",
                "hash": format!("0x{}", "ab".repeat(32)), "oid": 99, "crossed": true,
                "fee": "0.0135", "tid": 99, "feeToken": "USDC"}),
        ]);
        let funding = json!([settlement_json(HOUR, -4_000_000_000, 300)]).to_string();
        let orders = Value::Array(history.iter().map(|row| row.json(true)).collect()).to_string();
        Self {
            initial_fills: instrument(
                parse_fills(initial.to_string().as_bytes(), &scope()).unwrap(),
            ),
            final_fills: instrument(
                parse_fills(Value::Array(all).to_string().as_bytes(), &scope()).unwrap(),
            ),
            final_funding: parse_funding_history(funding.as_bytes(), &scope())
                .unwrap()
                .into_iter()
                .filter_map(|row| match row {
                    FundingObservation::Instrument(row) => Some(row),
                    FundingObservation::Foreign { .. } => None,
                })
                .collect(),
            orders: parse_order_details(orders.as_bytes(), &scope()).unwrap(),
        }
    }

    /// Reconciliation, live qualification and verdict over the stream rows.
    fn qualify(&self, rows: &LiveRows) -> (Vec<Check>, bool) {
        let reconciliation = reconcile(
            START,
            (&self.initial_fills, &[]),
            (&self.final_fills, &self.final_funding),
            (&rows.fills, &rows.funding),
        );
        let window = rows
            .fills
            .iter()
            .map(|row| row.closed_pnl.atoms() - row.fee.atoms())
            .chain(rows.funding.iter().map(|row| row.amount.atoms()))
            .sum::<i128>();
        let flat = |value| Collateral {
            account_value: value,
            withdrawable: value,
            position: 0,
        };
        let checks = qualify(&LiveInputs {
            history_start_ms: START,
            connected_ms: CONNECTED,
            preconditions: &passed("preconditions"),
            schedule: Some(&schedule(Some(HOUR))),
            modes: [Some(AccountMode::Standard); 2],
            collateral: [Some(flat(100 * USDC)), Some(flat(100 * USDC + window))],
            reconciliation: &reconciliation,
            live_orders: &rows.orders,
            live_fills: &rows.fills,
            live_funding: &rows.funding,
            orders: &self.orders,
            final_fills: &self.final_fills,
            stream_positions: &rows.positions,
            open_orders: Some(0),
            overflow: rows.overflow,
        });
        let qualified = verdict(&audit_checks(), &checks, true).0;
        (checks, qualified)
    }
}

/// Lot 08-C-R3 finding R3-F1: the whole chain from raw messages. Account
/// WebSocket frames go through the real session (decoding, normalization,
/// owner and instrument classification), REST answers through the real
/// parsers; then the live rows, the reconciliation, the live checks and the
/// verdict. Arrival order does not change the result.
#[test]
fn raw_venue_messages_qualify_through_the_whole_chain() {
    let history = Orders::new().history();
    let rest = Rest::new(&history);
    let mut results = Vec::new();
    for fills_first in [true, false] {
        let rows = stream(campaign_frames(fills_first));
        // One replayed and eight live order rows, all foreign with observed
        // values; snapshots and duplicates are not live rows.
        assert_eq!(rows.orders.len(), 9);
        assert!(rows.orders.iter().all(|row| row.owner == Owner::Foreign
            && row.instrument
            && row.venue_values().is_some()));
        assert_eq!((rows.fills.len(), rows.funding.len()), (3, 1));
        assert_eq!(rows.positions.len(), 7);
        assert!(!rows.overflow);
        let (checks, qualified) = rest.qualify(&rows);
        for check in &checks {
            assert_eq!(
                check.verdict,
                Verdict::Pass,
                "{} {}",
                check.name,
                check.note
            );
        }
        assert!(qualified);
        assert!(note_of(&checks, "live_orders").contains(
            "8 live orderUpdates rows (canceled 1, filled 3, open 4) for 4 orders, 1 historical or \
             boundary rows not counted; last live row agrees with historicalOrders on every field \
             for 4"
        ));
        results.push(checks);
    }
    assert_eq!(results[0], results[1]);
}

/// The same chain with one divergence at a time in the venue's answers:
/// each fails its check with its own diagnostic and prevents the verdict.
#[test]
fn raw_venue_divergences_fail_through_the_whole_chain() {
    let manual = Orders::new();
    let rows = stream(campaign_frames(true));
    // historicalOrders reports another size, then another status time.
    for (changed, diagnostic) in [
        (
            Wire {
                original: "0.00031".to_owned(),
                ..manual.s4.at("filled", T0 + 180_000)
            },
            "fields that differ (orders): original size 1;",
        ),
        (
            manual.s4.at("filled", T0 + 180_001),
            "fields that differ (orders): status time 1;",
        ),
    ] {
        let mut history = manual.history();
        history[3] = changed;
        let (checks, qualified) = Rest::new(&history).qualify(&rows);
        assert_eq!(verdict_of(&checks, "live_orders"), Verdict::Fail);
        assert!(
            note_of(&checks, "live_orders").contains(diagnostic),
            "{}",
            note_of(&checks, "live_orders")
        );
        assert!(!qualified);
    }
    // The S6 order updates never arrive: historicalOrders shows an order
    // changed live without a live update.
    let frames: Vec<(u64, Frame)> = campaign_frames(true)
        .into_iter()
        .filter(|(_, frame)| {
            !matches!(frame, Frame::Text(text)
                if text.contains("orderUpdates") && text.contains("\"oid\":13"))
        })
        .collect();
    let (checks, qualified) = Rest::new(&manual.history()).qualify(&stream(frames));
    assert_eq!(verdict_of(&checks, "live_orders"), Verdict::Fail);
    assert!(note_of(&checks, "live_orders").contains("1 of 4 orders placed or changed live"));
    assert!(!qualified);
    // A live fill whose payload the final history does not confirm.
    let frames: Vec<(u64, Frame)> = campaign_frames(true)
        .into_iter()
        .map(|(wall, frame)| match frame {
            Frame::Text(text) if text.contains("userFills") && text.contains("\"tid\":12") => (
                wall,
                Frame::Text(text.replace("\"48000.0\"", "\"48001.0\"").into()),
            ),
            frame => (wall, frame),
        })
        .collect();
    let (checks, qualified) = Rest::new(&manual.history()).qualify(&stream(frames));
    assert_eq!(verdict_of(&checks, "live_fills"), Verdict::Fail);
    assert!(!qualified);
}
