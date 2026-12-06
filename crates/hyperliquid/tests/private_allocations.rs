//! Lot 08-C allocation evidence for private-data normalization and
//! evidence assembly. Cold path: decoding allocates. This measures how much,
//! and guards that allocations grow with the logarithm of the page size,
//! not with the row count. One test per binary so no other thread allocates
//! while counting.

use mm_domain::{CurrencyId, InstrumentId, SessionId};
use mm_hyperliquid::evidence::{DEFAULT_LEDGER_ROWS, FillLedger, OrderIndex, account_history};
use mm_hyperliquid::exchange::WalletAddress;
use mm_hyperliquid::private::{
    parse_clearinghouse, parse_fills, parse_funding_history, parse_order_updates,
};
use mm_hyperliquid::scope::{AccountScope, TradingAccount};
use std::hint::black_box;

#[global_allocator]
static ALLOCATOR: dhat::Alloc = dhat::Alloc;

const ROWS: u64 = 500;

fn scope() -> AccountScope {
    AccountScope::btc_testnet(
        TradingAccount::new(
            WalletAddress::parse("0x1111111111111111111111111111111111111111").unwrap(),
        ),
        None,
        InstrumentId::new(1).unwrap(),
        10,
        SessionId::new(7).unwrap(),
        CurrencyId::new(1).unwrap(),
    )
    .unwrap()
}

fn count(work: impl FnOnce()) -> (u64, u64) {
    let before = dhat::HeapStats::get();
    work();
    let after = dhat::HeapStats::get();
    (
        after.total_blocks - before.total_blocks,
        after.total_bytes - before.total_bytes,
    )
}

fn cloid(counter: u64) -> String {
    format!("0x{:032x}", (7u128 << 64) | u128::from(counter))
}

fn order_updates(rows: u64) -> String {
    let items: Vec<String> = (0..rows)
        .map(|index| {
            format!(
                r#"{{"order":{{"coin":"BTC","side":"B","limitPx":"100000","sz":"0.001","oid":{},"timestamp":1000,"origSz":"0.001","cloid":"{}"}},"status":"open","statusTimestamp":1001}}"#,
                1_000 + index,
                cloid(index + 1)
            )
        })
        .collect();
    format!("[{}]", items.join(","))
}

fn fills(rows: u64) -> String {
    let items: Vec<String> = (0..rows)
        .map(|index| {
            format!(
                r#"{{"coin":"BTC","px":"100000","sz":"0.00001","side":"B","time":{},"startPosition":"0","dir":"Open Long","closedPnl":"0","hash":"0x{}","oid":{},"crossed":false,"fee":"0.001","tid":{},"feeToken":"USDC"}}"#,
                2_000 + index,
                "cd".repeat(32),
                1_000 + index,
                index + 1
            )
        })
        .collect();
    format!("[{}]", items.join(","))
}

fn funding(rows: u64) -> String {
    let items: Vec<String> = (0..rows)
        .map(|index| {
            format!(
                r#"{{"time":{},"hash":"0x00","delta":{{"type":"funding","coin":"BTC","usdc":"-0.000001","szi":"0.001","fundingRate":"0.0000125","nSamples":null}}}}"#,
                3_000 + index * 3_600_000
            )
        })
        .collect();
    format!("[{}]", items.join(","))
}

const CLEARINGHOUSE: &str = r#"{"marginSummary":{"accountValue":"1000.5","totalMarginUsed":"5"},"crossMaintenanceMarginUsed":"1","withdrawable":"990","assetPositions":[{"type":"oneWay","position":{"coin":"BTC","szi":"0.001","entryPx":"100000","liquidationPx":null,"marginUsed":"5","unrealizedPnl":"0.1","leverage":{"type":"cross","value":20}}}],"time":5}"#;

#[test]
fn private_normalization_allocations_are_measured_and_logarithmic() {
    let scope = scope();
    let _profiler = dhat::Profiler::builder().testing().build();
    let mut report = Vec::new();
    for rows in [1, 64, ROWS] {
        let updates = order_updates(rows);
        let fills = fills(rows);
        let funding = funding(rows);
        let (orders_blocks, orders_bytes) = count(|| {
            black_box(parse_order_updates(black_box(&updates), &scope).unwrap());
        });
        let (fill_blocks, fill_bytes) = count(|| {
            black_box(parse_fills(black_box(fills.as_bytes()), &scope).unwrap());
        });
        let (funding_blocks, funding_bytes) = count(|| {
            black_box(parse_funding_history(black_box(funding.as_bytes()), &scope).unwrap());
        });
        let parsed_orders = parse_order_updates(&updates, &scope).unwrap();
        let parsed_fills = parse_fills(fills.as_bytes(), &scope).unwrap();
        let mut ledger = FillLedger::new(DEFAULT_LEDGER_ROWS);
        let (ledger_blocks, _) = count(|| {
            for row in &parsed_fills {
                ledger.insert(*row).unwrap();
            }
        });
        let (duplicate_blocks, _) = count(|| {
            for row in &parsed_fills {
                ledger.insert(*row).unwrap();
            }
        });
        let mut index = OrderIndex::default();
        for row in &parsed_orders {
            index.record(row);
        }
        let funding_ledger = mm_hyperliquid::evidence::FundingLedger::new(DEFAULT_LEDGER_ROWS);
        let (history_blocks, _) = count(|| {
            black_box(account_history(&ledger, &funding_ledger, &index, &scope).unwrap());
        });
        report.push(format!(
            "c08_alloc rows={rows} order_updates={orders_blocks}/{orders_bytes} \
             fills={fill_blocks}/{fill_bytes} funding={funding_blocks}/{funding_bytes} \
             ledger_insert={ledger_blocks} ledger_duplicate={duplicate_blocks} history={history_blocks}"
        ));
        // Logarithmic growth: vector doubling, never one block per row.
        let bound = 4 + 2 * (64 - rows.leading_zeros() as u64);
        assert!(
            orders_blocks <= bound,
            "order updates {orders_blocks} > {bound}"
        );
        assert!(fill_blocks <= bound, "fills {fill_blocks} > {bound}");
        assert!(
            funding_blocks <= bound,
            "funding {funding_blocks} > {bound}"
        );
        // A recognized duplicate allocates nothing.
        assert_eq!(duplicate_blocks, 0);
    }
    let (account_blocks, account_bytes) = count(|| {
        black_box(parse_clearinghouse(black_box(CLEARINGHOUSE.as_bytes()), &scope).unwrap());
    });
    report.push(format!(
        "c08_alloc clearinghouse={account_blocks}/{account_bytes}"
    ));
    for line in report {
        println!("{line}");
    }
}
