use super::*;
use mm_domain::{ClientOrderId, Fee, Funding, Pnl, Price, Quantity, SessionId};

const START: u64 = 1_796_572_800_000;
const T: u64 = START + 3_600_000;
/// 0.000001 USDC.
const MICRO: i128 = 1_000_000;

fn fill(
    oid: u64,
    tid: u64,
    time_ms: u64,
    side: Side,
    size: u64,
    price: u64,
    start: i128,
) -> FillRow {
    let fee = [
        (300, 12_150_000_000),
        (200, 8_100_900_000),
        (500, 20_272_500_000),
        (1_000, 40_590_000_000),
    ]
    .iter()
    .find(|(atoms, _)| *atoms == size)
    .map_or(0, |(_, fee)| *fee);
    FillRow {
        oid: ExchangeOrderId::new(oid),
        tid,
        time_ms,
        hash: [tid as u8; 32],
        side,
        price: Price::from_atoms(price * 1_000_000).unwrap(),
        quantity: Quantity::from_atoms(size),
        fee: Fee::from_atoms(fee),
        crossed: true,
        start_position: SignedQuantity::from_atoms(start),
        closed_pnl: Pnl::from_atoms(0),
    }
}

fn order(oid: u64, placed: u64, status: &str, original: u64, remaining: u64) -> OrderDetail {
    OrderDetail {
        oid: ExchangeOrderId::new(oid),
        owner: Owner::Foreign,
        has_cloid: false,
        instrument: true,
        side: if oid == 4 { Side::Sell } else { Side::Buy },
        limit_price: Price::from_atoms(90_000_000_000),
        original: Some(Quantity::from_atoms(original)),
        remaining: Some(Quantity::from_atoms(remaining)),
        trigger: false,
        reduce_only: oid == 4,
        status: VenueStatus::classify(status),
        placed_ms: placed,
        status_ms: placed + 1,
    }
}

/// Manual activity as funded on Testnet: one market order filled against
/// two resting orders in one millisecond, a second market buy, a limit
/// order placed and canceled, one funding payment, and a full close.
struct Scenario {
    fills: Vec<FillRow>,
    funding: Vec<FundingRow>,
    orders: Vec<OrderDetail>,
    statuses: Vec<(ExchangeOrderId, Option<OrderDetail>)>,
    snapshot: Vec<FillObservation>,
    positions: Vec<(&'static str, SignedQuantity)>,
    stability: Stability,
}

impl Scenario {
    fn new() -> Self {
        let mut close = fill(4, 40, T + 10, Side::Sell, 1_000, 90_200, 1_000);
        close.closed_pnl = Pnl::from_atoms(148_000_000_000);
        // The fill that executed second has the lower tid, so it sorts
        // first: only the start positions order the millisecond.
        let fills = vec![
            fill(1, 11, START + 10, Side::Buy, 200, 90_010, 300),
            fill(1, 12, START + 10, Side::Buy, 300, 90_000, 0),
            fill(2, 20, START + 20, Side::Buy, 500, 90_100, 500),
            close,
        ];
        let orders = vec![
            order(1, START + 9, "filled", 500, 0),
            order(2, START + 19, "filled", 500, 0),
            order(3, START + 30, "canceled", 400, 400),
            order(4, T + 9, "filled", 1_000, 0),
        ];
        let statuses = orders
            .iter()
            .map(|detail| (detail.oid, Some(*detail)))
            .collect();
        let snapshot = fills
            .iter()
            .copied()
            .map(FillObservation::Instrument)
            .collect();
        Self {
            fills,
            funding: vec![FundingRow {
                time_ms: T,
                amount: Funding::from_atoms(-9_000_000_000),
                position: SignedQuantity::from_atoms(1_000),
            }],
            orders,
            statuses,
            snapshot,
            positions: vec![
                ("clearinghouseState", SignedQuantity::from_atoms(0)),
                ("account stream", SignedQuantity::from_atoms(0)),
            ],
            stability: Stability {
                history_changed: 0,
                added: 0,
                unexplained: 0,
                live_unconfirmed: 0,
                passes_equal: true,
                initial_position_consistent: true,
                snapshots_equal: true,
                live_financial_rows: 0,
            },
        }
    }

    fn run(&self) -> Audit {
        audit(&Inputs {
            history_start_ms: START,
            fills: &self.fills,
            foreign_coin_fills: 0,
            funding: &self.funding,
            foreign_coin_funding: 0,
            snapshot_fills: &self.snapshot,
            snapshot_funding: &[FundingObservation::Instrument(self.funding[0])],
            orders: &self.orders,
            statuses: &self.statuses,
            status_candidates: self.statuses.len(),
            positions: &self.positions,
            open_orders: Some(0),
            stream_engine_rows: 0,
            stability: Some(self.stability),
            account_value: Some(1_000 * 1_000_000_000_000),
        })
    }
}

fn verdict(audit: &Audit, name: &str) -> Verdict {
    audit
        .checks
        .iter()
        .find(|check| check.name == name)
        .unwrap()
        .verdict
}

#[test]
fn consistent_manual_activity_passes_every_check_and_stays_foreign() {
    let audit = Scenario::new().run();
    assert_eq!(audit.failures(), 0, "{}", audit.summary());
    assert!(
        audit
            .checks
            .iter()
            .all(|check| check.verdict == Verdict::Pass),
        "{}",
        audit.summary()
    );
    // The tie is ordered by the venue start positions.
    let starts: Vec<i128> = audit
        .fills
        .iter()
        .map(|fill| fill.row.start_position.atoms())
        .collect();
    assert_eq!(starts, [0, 300, 500, 1_000]);
    assert_eq!(audit.recomputed_pnl, Some(148_000_000_000));
    assert_eq!(audit.venue_pnl, 148_000_000_000);
    assert_eq!(audit.fees, 81_113_400_000);
    assert_eq!(audit.funding_total, -9_000_000_000);
    assert!(audit.fills.iter().all(|fill| fill.foreign));
    assert!(audit.funding[0].foreign_position);
    assert!(
        audit
            .fills
            .iter()
            .all(|fill| fill.fee_rate == Some(450_000))
    );
    assert_eq!(audit.orders[2].detail.status.name(), "canceled");
    assert!(
        audit
            .orders
            .iter()
            .all(|order| order.status_check == Some(true))
    );
    let summary = audit.summary();
    assert!(
        summary.contains("net trading result 0.0578866 USDC"),
        "{summary}"
    );
    // The repository summary carries no per-fill value; the detail does.
    assert!(!summary.contains("90200"));
    assert!(
        audit
            .detail()
            .contains("F4 2026-12-06T17:00:00.010Z O4 sell 0.001 @ 90200")
    );
}

#[test]
fn each_inconsistency_fails_its_check() {
    let mut scenario = Scenario::new();
    scenario.fills[3].closed_pnl = Pnl::from_atoms(148_000_000_000 + 2 * MICRO);
    let audit = scenario.run();
    assert_eq!(verdict(&audit, "realized_pnl"), Verdict::Fail);
    // The stream snapshot still carries the original payload.
    assert_eq!(verdict(&audit, "snapshot_matches_rest"), Verdict::Fail);

    let mut scenario = Scenario::new();
    scenario.fills[3].closed_pnl = Pnl::from_atoms(148_000_000_000 - 40_590_000_000);
    scenario.snapshot[3] = FillObservation::Instrument(scenario.fills[3]);
    let audit = scenario.run();
    assert_eq!(verdict(&audit, "realized_pnl"), Verdict::Pass);
    assert_eq!(audit.fills[3].pnl, PnlMatch::NetOfFee);

    let mut scenario = Scenario::new();
    scenario.funding[0].position = SignedQuantity::from_atoms(500);
    assert_eq!(verdict(&scenario.run(), "funding_position"), Verdict::Fail);

    let mut scenario = Scenario::new();
    scenario.orders[1].remaining = Some(Quantity::from_atoms(100));
    assert_eq!(
        verdict(&scenario.run(), "order_fill_linkage"),
        Verdict::Fail
    );
    assert_eq!(
        verdict(&scenario.run(), "order_status_by_oid"),
        Verdict::Fail
    );

    let mut scenario = Scenario::new();
    scenario.orders.remove(1);
    assert_eq!(
        verdict(&scenario.run(), "order_fill_linkage"),
        Verdict::Fail
    );

    let mut scenario = Scenario::new();
    scenario.statuses[0].1 = None;
    assert_eq!(
        verdict(&scenario.run(), "order_status_by_oid"),
        Verdict::Fail
    );

    let mut scenario = Scenario::new();
    scenario.orders[0].owner = Owner::Ours(ClientOrderId::new(SessionId::new(1).unwrap(), 1));
    let audit = scenario.run();
    assert_eq!(verdict(&audit, "foreign_classification"), Verdict::Fail);

    let mut scenario = Scenario::new();
    scenario.snapshot[0] = FillObservation::Instrument(fill(9, 9, START - 1, Side::Buy, 300, 1, 0));
    assert_eq!(verdict(&scenario.run(), "history_start"), Verdict::Fail);

    let mut scenario = Scenario::new();
    scenario.positions[1].1 = SignedQuantity::from_atoms(10);
    assert_eq!(verdict(&scenario.run(), "final_position"), Verdict::Fail);

    let mut scenario = Scenario::new();
    scenario.fills[2].start_position = SignedQuantity::from_atoms(400);
    scenario.snapshot[2] = FillObservation::Instrument(scenario.fills[2]);
    assert_eq!(verdict(&scenario.run(), "position_chain"), Verdict::Fail);

    let mut scenario = Scenario::new();
    scenario.fills[2].fee = Fee::from_atoms(20_272_500_000 + 100 * MICRO);
    scenario.snapshot[2] = FillObservation::Instrument(scenario.fills[2]);
    assert_eq!(verdict(&scenario.run(), "fee_rates"), Verdict::Fail);

    // Lot 08-C-R3: trading in the window is reconciled, not tolerated.
    // Without trading, positions and open orders must stay equal.
    let mut scenario = Scenario::new();
    scenario.stability.snapshots_equal = false;
    assert_eq!(verdict(&scenario.run(), "window_stability"), Verdict::Fail);
    scenario.stability.added = 3;
    scenario.stability.live_financial_rows = 3;
    assert_eq!(verdict(&scenario.run(), "window_stability"), Verdict::Pass);
    // Live rows never excuse a changed history, an added row not received
    // live, a live row missing from the final history, different passes or
    // an initial position off the initial chain.
    for defect in 0..5 {
        let mut scenario = Scenario::new();
        scenario.stability.added = 3;
        scenario.stability.live_financial_rows = 3;
        match defect {
            0 => scenario.stability.history_changed = 1,
            1 => scenario.stability.unexplained = 1,
            2 => scenario.stability.live_unconfirmed = 1,
            3 => scenario.stability.passes_equal = false,
            _ => scenario.stability.initial_position_consistent = false,
        }
        assert_eq!(
            verdict(&scenario.run(), "window_stability"),
            Verdict::Fail,
            "defect {defect}"
        );
    }

    let mut scenario = Scenario::new();
    scenario.orders[3].status = VenueStatus::classify("triggered");
    assert_eq!(
        verdict(&scenario.run(), "order_fill_linkage"),
        Verdict::Fail
    );
}

#[test]
fn an_empty_account_is_not_applicable_rather_than_validated() {
    let audit = audit(&Inputs {
        history_start_ms: START,
        fills: &[],
        foreign_coin_fills: 0,
        funding: &[],
        foreign_coin_funding: 0,
        snapshot_fills: &[],
        snapshot_funding: &[],
        orders: &[],
        statuses: &[],
        status_candidates: 0,
        positions: &[("clearinghouseState", SignedQuantity::from_atoms(0))],
        open_orders: Some(0),
        stream_engine_rows: 0,
        stability: None,
        account_value: None,
    });
    for name in [
        "snapshot_matches_rest",
        "fill_identity",
        "order_fill_linkage",
        "order_status_by_oid",
        "position_chain",
        "realized_pnl",
        "fee_rates",
        "funding_position",
        "window_stability",
    ] {
        assert_eq!(verdict(&audit, name), Verdict::NotApplicable, "{name}");
    }
}

#[test]
fn average_cost_handles_flips_and_short_positions_exactly() {
    let mut cost = Cost::FLAT;
    assert_eq!(cost.apply(300, 100), Some((0, 1)));
    assert_eq!(cost.apply(200, 103), Some((0, 1)));
    // Average 101.2; sell 800 at 110: close 500 (+4,400), open short 300.
    assert_eq!(cost.apply(-800, 110).map(rounded), Some(Some(4_400)));
    assert_eq!(cost.position, -300);
    // Buy 100 back at 104 on the short: +600.
    assert_eq!(cost.apply(100, 104).map(rounded), Some(Some(600)));
    // Average 5/3; selling one at 2 realizes exactly 1/3.
    let mut cost = Cost::FLAT;
    cost.apply(1, 1);
    cost.apply(2, 2);
    assert_eq!(cost.apply(-1, 2), Some((1, 3)));
    assert_eq!(rounded((-5, 2)), Some(-3));
    assert_eq!(rounded((5, 2)), Some(3));
    let mut cost = Cost::FLAT;
    assert!(cost.apply(i128::MAX, i128::MAX).is_none());
}

#[test]
fn formats_are_exact() {
    assert_eq!(iso(0), "1970-01-01T00:00:00.000Z");
    assert_eq!(iso(951_782_400_000), "2000-02-29T00:00:00.000Z");
    assert_eq!(iso(START + 1_234), "2026-12-06T16:00:01.234Z");
    assert_eq!(usdc(-9_000_000_000), "-0.009");
    assert_eq!(usdc(1_000_000_000_000), "1");
    assert_eq!(quantity(1_000), "0.001");
    assert_eq!(scaled(450_000, 3), "450");
    assert_eq!(scaled(-1, 3), "-0.001");
}

/// `historicalOrders` as observed on Testnet (2026-12-07): every order has
/// an `open` row at placement and a terminal row, and a market order's two
/// rows share one status timestamp.
#[test]
fn status_history_rows_are_grouped_by_order() {
    let mut scenario = Scenario::new();
    let history: Vec<OrderDetail> = scenario
        .orders
        .iter()
        .map(|terminal| OrderDetail {
            remaining: terminal.original,
            status: VenueStatus::classify("open"),
            status_ms: if terminal.oid.get() == 3 {
                terminal.placed_ms
            } else {
                terminal.status_ms
            },
            ..*terminal
        })
        .collect();
    // The open rows come after the terminal rows in the response.
    scenario.orders.extend(history.iter().copied());
    let audit = scenario.run();
    assert_eq!(audit.failures(), 0, "{}", audit.summary());
    assert_eq!(audit.orders.len(), 4);
    assert!(audit.orders.iter().all(|order| order.status_rows == 2));
    assert_eq!(audit.orders[2].detail.status.name(), "canceled");
    assert!(
        audit
            .summary()
            .contains("4 BTC orders in scope from 8 historicalOrders status rows")
    );

    // Two terminal statuses for one order are inconsistent.
    let mut conflicting = Scenario::new();
    conflicting.orders.push(OrderDetail {
        status: VenueStatus::classify("canceled"),
        ..conflicting.orders[0]
    });
    assert_eq!(
        verdict(&conflicting.run(), "order_fill_linkage"),
        Verdict::Fail
    );

    // Rows of one order must agree on the original size.
    let mut incoherent = Scenario::new();
    incoherent.orders.push(OrderDetail {
        original: Some(Quantity::from_atoms(600)),
        ..history[0]
    });
    assert_eq!(
        verdict(&incoherent.run(), "order_fill_linkage"),
        Verdict::Fail
    );

    // An open row never outranks the terminal row, even when it is later.
    let mut late_open = Scenario::new();
    late_open.orders.push(OrderDetail {
        status_ms: START + 100_000_000,
        ..history[1]
    });
    let audit = late_open.run();
    assert_eq!(verdict(&audit, "order_fill_linkage"), Verdict::Pass);
    assert_eq!(audit.orders[1].detail.status.name(), "filled");
}

/// Lot 08-C-R2 (F4): status-history grouping under repeated rows, equal
/// timestamps, conflicting terminal statuses and inconsistent identities.
#[test]
fn status_history_grouping_is_robust_to_repetition_ties_and_identity_conflicts() {
    let open_row = |terminal: &OrderDetail, status_ms| OrderDetail {
        remaining: terminal.original,
        status: VenueStatus::classify("open"),
        status_ms,
        ..*terminal
    };
    // Repeated identical rows (open three times, terminal twice), all in one
    // millisecond and in any order: one order, terminal representative.
    for terminal_first in [true, false] {
        let mut scenario = Scenario::new();
        let terminal = scenario.orders[1];
        let mut rows = vec![open_row(&terminal, terminal.status_ms); 3];
        rows.push(terminal);
        if terminal_first {
            rows.reverse();
        }
        scenario.orders.extend(rows);
        let audit = scenario.run();
        assert_eq!(audit.failures(), 0, "{}", audit.summary());
        assert_eq!(audit.orders.len(), 4);
        assert_eq!(audit.orders[1].status_rows, 5);
        assert_eq!(audit.orders[1].detail.status.name(), "filled");
    }

    // Two different terminal statuses for one order, in the same
    // millisecond or not, in either order: incoherent.
    for (status, same_ms) in [("canceled", true), ("canceled", false), ("rejected", true)] {
        for terminal_first in [true, false] {
            let mut scenario = Scenario::new();
            let terminal = scenario.orders[0];
            let other = OrderDetail {
                status: VenueStatus::classify(status),
                status_ms: if same_ms {
                    terminal.status_ms
                } else {
                    terminal.status_ms + 1
                },
                ..terminal
            };
            if terminal_first {
                scenario.orders.push(other);
            } else {
                scenario.orders.insert(0, other);
            }
            assert_eq!(
                verdict(&scenario.run(), "order_fill_linkage"),
                Verdict::Fail,
                "{status} same_ms={same_ms} terminal_first={terminal_first}"
            );
        }
    }
    // A trigger or undocumented status with a terminal one: incoherent.
    for status in ["triggered", "someNewStatus"] {
        let mut scenario = Scenario::new();
        let terminal = scenario.orders[0];
        scenario.orders.push(OrderDetail {
            status: VenueStatus::classify(status),
            ..terminal
        });
        assert_eq!(
            verdict(&scenario.run(), "order_fill_linkage"),
            Verdict::Fail,
            "{status}"
        );
    }

    // Inconsistent identities under one oid: owner, client identifier
    // presence, coin, side, placement time.
    let base = Scenario::new().orders[0];
    let other_owner = match base.owner {
        mm_hyperliquid::private::Owner::Foreign => {
            mm_hyperliquid::private::Owner::Ours(ClientOrderId::new(SessionId::new(1).unwrap(), 1))
        }
        mm_hyperliquid::private::Owner::Ours(_) => mm_hyperliquid::private::Owner::Foreign,
    };
    let variants = [
        (
            "owner",
            OrderDetail {
                owner: other_owner,
                ..open_row(&base, base.placed_ms)
            },
        ),
        (
            "cloid",
            OrderDetail {
                has_cloid: !base.has_cloid,
                ..open_row(&base, base.placed_ms)
            },
        ),
        (
            "coin",
            OrderDetail {
                instrument: false,
                ..open_row(&base, base.placed_ms)
            },
        ),
        (
            "side",
            OrderDetail {
                side: Side::Sell,
                ..open_row(&base, base.placed_ms)
            },
        ),
        (
            "placed",
            OrderDetail {
                placed_ms: base.placed_ms + 1,
                ..open_row(&base, base.placed_ms)
            },
        ),
    ];
    for (name, row) in variants {
        let mut scenario = Scenario::new();
        scenario.orders.push(row);
        assert_eq!(
            verdict(&scenario.run(), "order_fill_linkage"),
            Verdict::Fail,
            "{name}"
        );
    }
    // A coherent open row of the same identity is accepted.
    let mut scenario = Scenario::new();
    scenario.orders.push(open_row(&base, base.placed_ms));
    assert_eq!(scenario.run().failures(), 0);
    // An order known only from another coin stays out of scope.
    let mut scenario = Scenario::new();
    scenario.orders.push(OrderDetail {
        oid: mm_domain::ExchangeOrderId::new(77),
        instrument: false,
        ..base
    });
    let audit = scenario.run();
    assert_eq!(audit.failures(), 0, "{}", audit.summary());
    assert_eq!(audit.orders.len(), 4);
}
