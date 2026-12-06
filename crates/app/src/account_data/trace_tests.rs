//! Lot 08-C seeded coordinator trace. Each line prints one generated venue
//! scenario and the coordinator's outcome for a first attempt against a
//! flat local state. `docs/benchmarks/08-c-r2-funding-account-security/model.py`
//! recomputes every outcome from the scenario with an independent
//! implementation of the specification rules (sections 6, 7 and 10; Lot
//! 08-C-R2 account mode and history funding attribution). The Lot 08-C
//! model is kept unchanged as evidence of the earlier rules.

use super::*;

/// Deterministic xorshift generator.
struct Seeded(u64);

impl Seeded {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn below(&mut self, bound: u64) -> u64 {
        self.next() % bound
    }

    fn chance(&mut self, percent: u64) -> bool {
        self.below(100) < percent
    }

    fn pick<T: Copy>(&mut self, items: &[T]) -> T {
        items[self.below(items.len() as u64) as usize]
    }
}

pub(crate) const TRACE_SEEDS: u64 = 4_000;

/// Our orders carry client counter `oid - 100`; foreign ones have no cloid.
const OURS: [u64; 3] = [101, 102, 103];

#[derive(Clone, Copy)]
struct Order {
    oid: u64,
    ours: bool,
    coin: &'static str,
}

#[derive(Clone, Copy)]
struct Fill {
    oid: u64,
    tid: u64,
    time: u64,
    coin: &'static str,
    size: u64,
}

#[derive(Clone, Copy)]
struct Payment {
    time: u64,
    coin: &'static str,
    /// Funding in 10^-12 USDC.
    amount: i64,
    /// Signed venue position (`szi`) at the settlement, in atoms (Lot
    /// 08-C-R2: the history attribution input).
    position: i64,
}

struct Scenario {
    mode: &'static str,
    attempts: u32,
    page: usize,
    world_page: usize,
    max_pages: u32,
    retention: Option<usize>,
    ledger: usize,
    budget: u32,
    max_requests: u32,
    fail: Option<(&'static str, SourceError)>,
    position: i64,
    foreign_positions: bool,
    historical: Vec<Order>,
    open: Vec<Order>,
    open_second: Vec<Order>,
    fills: Vec<Fill>,
    funding: Vec<Payment>,
}

fn generate(seed: u64) -> Scenario {
    let mut rng = Seeded(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    // Lot 08-C-R2: only `disabled` is standard mode.
    let mode = rng.pick(&[
        "disabled",
        "disabled",
        "disabled",
        "disabled",
        "default",
        "unifiedAccount",
        "portfolioMargin",
        "dexAbstraction",
    ]);
    let attempts = 1 + rng.below(2) as u32;
    let page = rng.pick(&[2usize, 3, 4, 500]);
    let world_page = if rng.chance(90) { page } else { 2_000 };
    let max_pages = rng.pick(&[1u32, 2, 3, 64]);
    let retention = rng.chance(30).then(|| 3 + rng.below(6) as usize);
    let ledger = if rng.chance(10) {
        3 + rng.below(5) as usize
    } else {
        DEFAULT_LEDGER_ROWS
    };
    let budget = rng.pick(&[600u32, 600, 600, 100, 70]);
    let max_requests = if rng.chance(10) {
        4 + rng.below(8) as u32
    } else {
        256
    };
    let fail = rng.chance(25).then(|| {
        (
            rng.pick(&[
                "userAbstraction",
                "clearinghouseState",
                "frontendOpenOrders",
                "historicalOrders",
                "userFillsByTime",
                "userFunding",
            ]),
            rng.pick(&[
                SourceError::Transport,
                SourceError::RateLimited,
                SourceError::Http(500),
            ]),
        )
    });
    let position = rng.pick(&[0i64, 1_000, -500]);
    let foreign_positions = rng.chance(10);
    let mut historical = Vec::new();
    for oid in OURS {
        if rng.chance(70) {
            historical.push(Order {
                oid,
                ours: true,
                coin: "BTC",
            });
        }
    }
    if rng.chance(50) {
        historical.push(Order {
            oid: 201,
            ours: false,
            coin: "BTC",
        });
    }
    let mut open = Vec::new();
    if rng.chance(30) {
        open.push(Order {
            oid: 101,
            ours: true,
            coin: "BTC",
        });
    }
    if rng.chance(15) {
        open.push(Order {
            oid: 202,
            ours: false,
            coin: "BTC",
        });
    }
    if rng.chance(10) {
        open.push(Order {
            oid: 203,
            ours: false,
            coin: "ETH",
        });
    }
    let mut open_second = open.clone();
    // Pass B differs: one order fewer, or one foreign order more.
    if rng.chance(10) && open_second.pop().is_none() {
        open_second.push(Order {
            oid: 204,
            ours: false,
            coin: "BTC",
        });
    }
    let mut fills: Vec<Fill> = Vec::new();
    for index in 0..rng.below(7) {
        let roll = rng.below(100);
        if roll < 5
            && let Some(prior) = fills.last().copied()
        {
            // Same identity: conflicting size.
            fills.push(Fill {
                size: prior.size + 10,
                ..prior
            });
            continue;
        }
        if roll < 10
            && let Some(prior) = fills.last().copied()
        {
            // Exact duplicate row.
            fills.push(prior);
            continue;
        }
        fills.push(Fill {
            oid: rng.pick(&[101, 101, 102, 103, 201, 301]),
            tid: index + 1,
            time: START + 1 + rng.below(6),
            coin: if rng.chance(8) { "ETH" } else { "BTC" },
            size: 10 * (1 + rng.below(5)),
        });
    }
    let funding = (0..rng.below(5))
        .map(|_| {
            let time = START + 1 + rng.below(5);
            // The generator proposes the naive position of the generated BTC
            // rows most of the time, a flat or shifted one otherwise. The
            // model recomputes the attributable position independently.
            let naive: i64 = fills
                .iter()
                .filter(|fill| fill.coin == "BTC" && fill.time < time)
                .map(|fill| fill.size as i64)
                .sum();
            let position = match rng.below(5) {
                0 => 0,
                1 => naive + 10,
                _ => naive,
            };
            Payment {
                time,
                coin: if rng.chance(8) { "ETH" } else { "BTC" },
                amount: rng.pick(&[-5, 3, -7]),
                position,
            }
        })
        .collect();
    Scenario {
        mode,
        attempts,
        page,
        world_page,
        max_pages,
        retention,
        ledger,
        budget,
        max_requests,
        fail,
        position,
        foreign_positions,
        historical,
        open,
        open_second,
        fills,
        funding,
    }
}

fn order_value(order: &Order) -> Value {
    let cloid = order.ours.then(|| cloid(order.oid - 100));
    order_json(order.oid, cloid.as_deref(), 1_000, 1_000, order.coin)
}

fn world(scenario: &Scenario) -> World {
    World {
        mode: scenario.mode,
        position: scenario.position,
        open: scenario.open.iter().map(order_value).collect(),
        open_second: Some(scenario.open_second.iter().map(order_value).collect()),
        historical: scenario
            .historical
            .iter()
            .map(|order| status(order_value(order), "canceled"))
            .collect(),
        fills: scenario
            .fills
            .iter()
            .map(|fill| {
                let mut row = fill_json(fill.oid, fill.tid, fill.time, fill.size);
                row["coin"] = json!(fill.coin);
                row
            })
            .collect(),
        funding: scenario
            .funding
            .iter()
            .map(|payment| {
                let sign = if payment.amount < 0 { "-" } else { "" };
                json!({"time": payment.time, "hash": "0x00", "delta": {"type": "funding",
                    "coin": payment.coin,
                    "usdc": format!("{sign}0.{:012}", payment.amount.unsigned_abs()),
                    "szi": format!("{}.{:06}", payment.position / 1_000_000,
                        payment.position % 1_000_000),
                    "fundingRate": "0", "nSamples": null}})
            })
            .collect(),
        statuses: BTreeMap::new(),
        page: scenario.world_page,
        fail: scenario.fail,
        foreign_positions: if scenario.foreign_positions {
            vec![json!({"type": "oneWay", "position": {"coin": "ETH",
                "szi": "1", "entryPx": "1", "liquidationPx": null, "marginUsed": "1",
                "unrealizedPnl": "0", "leverage": {"type": "cross", "value": 5}}})]
        } else {
            Vec::new()
        },
    }
}

fn list<T>(items: &[T], format: impl Fn(&T) -> String) -> String {
    if items.is_empty() {
        "-".into()
    } else {
        items.iter().map(format).collect::<Vec<_>>().join(",")
    }
}

fn orders(items: &[Order]) -> String {
    list(items, |order| {
        format!(
            "{}:{}:{}",
            order.oid,
            if order.ours { "ours" } else { "foreign" },
            order.coin
        )
    })
}

fn describe(seed: u64, scenario: &Scenario) -> String {
    let fail = match scenario.fail {
        None => "none".into(),
        Some((kind, error)) => format!(
            "{kind}:{}",
            match error {
                SourceError::Transport => "transport".to_owned(),
                SourceError::RateLimited => "429".to_owned(),
                SourceError::Http(code) => code.to_string(),
            }
        ),
    };
    format!(
        "seed={seed} mode={} attempts={} page={} world_page={} max_pages={} retention={} \
         ledger={} budget={} max_requests={} fail={fail} position={} foreign_positions={} \
         historical={} open={} open2={} fills={} funding={}",
        scenario.mode,
        scenario.attempts,
        scenario.page,
        scenario.world_page,
        scenario.max_pages,
        scenario
            .retention
            .map_or_else(|| "none".to_owned(), |limit| limit.to_string()),
        scenario.ledger,
        scenario.budget,
        scenario.max_requests,
        scenario.position,
        u8::from(scenario.foreign_positions),
        orders(&scenario.historical),
        orders(&scenario.open),
        orders(&scenario.open_second),
        list(&scenario.fills, |fill| format!(
            "{}:{}:{}:{}:{}",
            fill.oid, fill.tid, fill.time, fill.coin, fill.size
        )),
        list(&scenario.funding, |payment| format!(
            "{}:{}:{}:{}",
            payment.time, payment.coin, payment.amount, payment.position
        )),
    )
}

fn window(state: WindowState) -> String {
    match state {
        WindowState::Open => "open".into(),
        WindowState::Complete => "complete".into(),
        WindowState::Incomplete(reason) => format!("{reason:?}").to_lowercase(),
    }
}

fn error(error: &AcquisitionError) -> &'static str {
    match error {
        AcquisitionError::Transport => "transport",
        AcquisitionError::RateLimited {
            retry_at_ms: Some(_),
        } => "local_budget",
        AcquisitionError::RateLimited { retry_at_ms: None } => "venue_429",
        AcquisitionError::Protocol(_) => "protocol",
        AcquisitionError::Resource => "resource",
        AcquisitionError::Unsupported(_) => "unsupported",
    }
}

fn outcome(decision: &Decision) -> String {
    match decision {
        Decision::Retry => "decision=retry".into(),
        Decision::Facts(facts) => format!("decision=facts count={}", facts.len()),
        Decision::Held(reasons) => format!("decision=held reasons={reasons}"),
        Decision::Submit(RiskEvent::PrivateFact {
            input: Input::Reconcile(evidence),
            ..
        }) => {
            assert_eq!(evidence.provenance, HistoryProvenance::VenueObserved);
            let history = evidence.history.as_ref().map_or_else(
                || "none".to_owned(),
                |history| {
                    format!(
                        "{};{}",
                        list(&history.executions, |execution| {
                            let id = execution.execution_id.get();
                            format!("{}:{}", id >> 64, id as u64)
                        }),
                        list(&history.fundings, |funding| funding.id.get().to_string()),
                    )
                },
            );
            format!(
                "decision=submit position={} orders={} history={history}",
                evidence.position.atoms(),
                list(&evidence.open_orders, |order| order
                    .exchange_id
                    .get()
                    .to_string()),
            )
        }
        Decision::Submit(other) => panic!("{other:?}"),
    }
}

/// One first attempt per seed against a flat local state.
#[test]
fn seeded_coordinator_trace() {
    let state = trading(ExecutionMode::Venue);
    let mut counts: BTreeMap<String, u64> = BTreeMap::new();
    for seed in 1..=TRACE_SEEDS {
        let scenario = generate(seed);
        let mut config = AcquisitionConfig::new(START);
        config.ledger_rows = scenario.ledger;
        config.max_requests = scenario.max_requests;
        config.fills = WindowPolicy {
            page_limit: scenario.page,
            max_pages: scenario.max_pages,
            retention_limit: scenario.retention,
        };
        config.funding = WindowPolicy {
            page_limit: scenario.page,
            max_pages: scenario.max_pages,
            retention_limit: None,
        };
        let mut coordinator = Coordinator::new(scope(), config, scenario.attempts, None);
        let session = coordinator.next_session().unwrap();
        coordinator
            .connected(session, MonotonicNanos::new(1))
            .unwrap();
        coordinator.initial_evidence().unwrap();
        coordinator.begin(state.venue_sequence()).unwrap();
        let mut venue = Venue::new(world(&scenario));
        let mut budget = RequestBudget::new(scenario.budget, 60_000);
        let mut clock = || START + 10_000;
        let acquired = acquire(
            &mut venue,
            &mut budget,
            &mut clock,
            &scope(),
            &[],
            coordinator.config(),
        );
        let read = match &acquired {
            Ok(acquired) => format!(
                "fill_window={} funding_window={} requests={}",
                window(acquired.fill_window),
                window(acquired.funding_window),
                acquired.requests
            ),
            Err(failure) => format!("error={} requests={}", error(failure), venue.calls.len()),
        };
        let decision = coordinator.complete(acquired, state.venue_sequence(), &state);
        let outcome = outcome(&decision);
        let key = match &decision {
            Decision::Held(reasons) => format!("held:{reasons}"),
            Decision::Submit(_) if outcome.ends_with("history=none") => "submit:no_history".into(),
            Decision::Submit(_) => "submit:history".into(),
            Decision::Retry => "retry".into(),
            Decision::Facts(_) => "facts".into(),
        };
        *counts.entry(key).or_default() += 1;
        println!("c08_trace {} | {read} {outcome}", describe(seed, &scenario));
    }
    for (key, count) in &counts {
        println!("c08_trace_count {key}={count}");
    }
    // Every decision class the model checks is exercised.
    for required in [
        "submit:history",
        "submit:no_history",
        "retry",
        "held:unsupported",
        "held:history_incomplete",
        "held:foreign_exposure",
        "held:financial_obligation",
        "held:transport",
        "held:protocol",
    ] {
        assert!(counts.contains_key(required), "{required} not exercised");
    }
    assert!(!counts.contains_key("facts"));
}

/// The 29 documented `orderStatus` strings in documentation order, then
/// strings that are not documented.
const STATUS_NAMES: [&str; 32] = [
    "open",
    "filled",
    "canceled",
    "triggered",
    "rejected",
    "marginCanceled",
    "vaultWithdrawalCanceled",
    "openInterestCapCanceled",
    "selfTradeCanceled",
    "reduceOnlyCanceled",
    "siblingFilledCanceled",
    "delistedCanceled",
    "liquidatedCanceled",
    "scheduledCancel",
    "tickRejected",
    "minTradeNtlRejected",
    "perpMarginRejected",
    "reduceOnlyRejected",
    "badAloPxRejected",
    "iocCancelRejected",
    "badTriggerPxRejected",
    "marketOrderNoLiquidityRejected",
    "positionIncreaseAtOpenInterestCapRejected",
    "positionFlipAtOpenInterestCapRejected",
    "tooAggressiveAtOpenInterestCapRejected",
    "openInterestIncreaseRejected",
    "insufficientSpotBalanceRejected",
    "oracleRejected",
    "perpMaxPositionRejected",
    "unknownOid",
    "partiallyFilled",
    "Open",
];

/// Status mapping lines for the model: lifecycle class and the engine
/// status an order of ours would report.
#[test]
fn status_mapping_trace() {
    use mm_hyperliquid::private::{OrderClass, classify_status};
    for name in STATUS_NAMES {
        let class = match classify_status(name) {
            Ok(OrderClass::Live) => "live open".to_owned(),
            Ok(OrderClass::Filled) => "terminal filled".to_owned(),
            Ok(OrderClass::Canceled(_)) => "terminal canceled".to_owned(),
            Ok(OrderClass::Rejected(_)) => "terminal rejected".to_owned(),
            Err(fault) => format!("fault {fault:?}").to_lowercase(),
        };
        println!("c08_status name={name} class={}", class.replace(' ', ":"));
    }
}
