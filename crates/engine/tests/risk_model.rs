mod risk_support;

use mm_domain::{
    ClientOrderId, ExecutionId, Fee, Funding, FundingId, OrderStatus, ReportedStatus, Side,
};
use mm_engine::risk::{
    EventOutcome, JournalLimits, PrivateObservation, Rejection, RiskEngine, RiskEvent, RiskReason,
};
use mm_engine::{
    AccountHistory, ExecutionEvent, Fill, FundingEvent, GenerationGate, HistoryExecution, Input,
    OrderRef, Outcome,
};
use risk_support::*;
use std::collections::BTreeMap;
use std::sync::Arc;

struct Random(u64);

impl Random {
    fn below(&mut self, bound: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % bound
    }
}

struct Held {
    side: Side,
    applied: u64,
    possible_prices: Vec<u64>,
    possible_totals: Vec<u64>,
    terminal: Option<u64>,
}

#[derive(Default)]
struct Model {
    position: i128,
    orders: BTreeMap<ClientOrderId, Held>,
    fills: Vec<HistoryExecution>,
}

impl Model {
    fn check(&self, engine: &RiskEngine) {
        let scan = |side| {
            let mut quantity = 0u128;
            let mut notional = 0u128;
            let mut retained = 0;
            for order in self.orders.values().filter(|order| order.side == side) {
                let ceiling = order
                    .terminal
                    .unwrap_or_else(|| *order.possible_totals.iter().max().unwrap());
                let remaining = u128::from(ceiling - order.applied);
                quantity += remaining;
                notional += remaining * u128::from(*order.possible_prices.iter().max().unwrap());
                retained += usize::from(order.terminal != Some(order.applied));
            }
            (quantity, notional, retained)
        };
        let (bids, bid_money, bid_count) = scan(Side::Buy);
        let (asks, ask_money, ask_count) = scan(Side::Sell);
        let exposure = engine.state().exposure();
        assert_eq!(exposure.position.atoms(), self.position);
        assert_eq!(
            exposure.maximum_position(),
            Some(self.position + bids as i128)
        );
        assert_eq!(
            exposure.minimum_position(),
            Some(self.position - asks as i128)
        );
        let orders = engine.reservations();
        assert_eq!(
            (
                orders.buy.quantity.atoms(),
                orders.buy.notional_atoms.low,
                orders.buy.retained
            ),
            (bids, bid_money, bid_count)
        );
        assert_eq!(
            (
                orders.sell.quantity.atoms(),
                orders.sell.notional_atoms.low,
                orders.sell.retained
            ),
            (asks, ask_money, ask_count)
        );
        assert_eq!(
            (
                orders.buy.notional_atoms.high,
                orders.sell.notional_atoms.high
            ),
            (0, 0)
        );
    }

    fn fill(&mut self, engine: &mut RiskEngine, client_id: ClientOrderId, quantity: u64, now: u64) {
        if quantity == 0 {
            return;
        }
        let order = self.orders.get_mut(&client_id).unwrap();
        let fill = Fill {
            execution_id: ExecutionId::new(self.fills.len() as u128 + 1),
            order: OrderRef::client(client_id),
            side: order.side,
            price: price(order.possible_prices[0]),
            quantity: qty(quantity),
            fee: Fee::ZERO,
            fee_currency: currency(),
        };
        let input = Input::Execution(ExecutionEvent::Fill(fill));
        assert!(matches!(
            fact(engine, input.clone(), now),
            Ok(Outcome::Filled { .. })
        ));
        self.fills.push(HistoryExecution {
            execution_id: fill.execution_id,
            client_id,
            side: fill.side,
            price: fill.price,
            quantity: fill.quantity,
            fee: fill.fee,
            fee_currency: fill.fee_currency,
        });
        self.position += if fill.side == Side::Buy {
            i128::from(quantity)
        } else {
            -i128::from(quantity)
        };
        order.applied += quantity;
        self.check(engine);
        assert_eq!(fact(engine, input, now), Ok(Outcome::DuplicateExecution));
        self.check(engine);
    }
}

#[test]
fn randomized_scanned_lifecycles_match_incremental_reservations_then_replay() {
    for seed in 1..=24 {
        let (trading, mut config, _) = settings();
        config.max_long = qty_wide(10_000);
        config.max_short = qty_wide(10_000);
        config.max_position_notional = money(12_000_000);
        config.collateral = None;
        config.loss.realized = money(1_000_000);
        config.loss.marked = money(1_000_000);
        config.loss.drawdown = money(1_000_000);
        let gate = Arc::new(GenerationGate::new());
        let journal = JournalLimits::new(1024, 256, 128, 16);
        let mut engine = RiskEngine::new(trading, config, journal, Arc::clone(&gate)).unwrap();
        activate(&mut engine, &gate);
        let mut random = Random(seed + 0x7f39);
        let mut model = Model::default();
        for index in 0..12 {
            let now = 2 + index * 30;
            let side = if random.below(2) == 0 {
                Side::Buy
            } else {
                Side::Sell
            };
            let first_price = if side == Side::Buy { 989 } else { 1009 };
            let first_size = 8 + random.below(30);
            let proposal = place(side, first_price, first_size);
            let permit = engine.authorize(proposal, time(now)).unwrap();
            let client_id = engine
                .state()
                .orders()
                .orders()
                .find(|(_, order)| order.status() == OrderStatus::PendingNew)
                .unwrap()
                .1
                .client_id();
            model.orders.insert(
                client_id,
                Held {
                    side,
                    applied: 0,
                    possible_prices: vec![first_price],
                    possible_totals: vec![first_size],
                    terminal: None,
                },
            );
            model.check(&engine);
            assert_eq!(
                engine.evaluate(proposal, time(now)),
                Err(Rejection::PermitPending)
            );
            if random.below(5) == 0 {
                assert_eq!(
                    engine.consume(permit, time(now + 10)).unwrap_err(),
                    Rejection::Expired
                );
                model.orders.remove(&client_id);
                model.check(&engine);
                continue;
            }
            assert_eq!(
                engine.consume(permit, time(now)).unwrap().client_id(),
                client_id
            );
            ack(&mut engine, client_id, now);
            let changed_price = if side == Side::Buy {
                980 + random.below(9)
            } else {
                1010 + random.below(10)
            };
            let changed_size = 8 + random.below(30);
            let changed_size = if changed_size == first_size {
                changed_size + 1
            } else {
                changed_size
            };
            let (next_price, next_size) = match random.below(3) {
                0 => (changed_price, first_size),
                1 => (first_price, changed_size),
                _ => (changed_price, changed_size),
            };
            let amendment = handoff(&mut engine, amend(client_id, next_price, next_size), now);
            let request_id = amendment.request_id().unwrap();
            let order = model.orders.get_mut(&client_id).unwrap();
            order.possible_prices.push(next_price);
            order.possible_totals.push(next_size);
            model.check(&engine);
            let unknown = random.below(2) == 0;
            if unknown {
                fact(
                    &mut engine,
                    Input::Execution(ExecutionEvent::AmendTimedOut {
                        client_id,
                        request_id,
                    }),
                    now,
                )
                .unwrap();
                assert!(engine.snapshot(time(now)).placement_block.is_some());
                model.check(&engine);
            }
            let partial = 1 + random.below(first_size.min(next_size) - 1);
            model.fill(&mut engine, client_id, partial, now);
            match random.below(3) {
                0 => {
                    fact(
                        &mut engine,
                        Input::Execution(ExecutionEvent::AmendAccepted {
                            client_id,
                            request_id,
                        }),
                        now,
                    )
                    .unwrap();
                    model.orders.get_mut(&client_id).unwrap().possible_totals = vec![next_size];
                    model.check(&engine);
                }
                1 => {
                    fact(
                        &mut engine,
                        Input::Execution(ExecutionEvent::AmendRejected {
                            client_id,
                            request_id,
                        }),
                        now,
                    )
                    .unwrap();
                    let order = model.orders.get_mut(&client_id).unwrap();
                    order.possible_prices.pop();
                    order.possible_totals.pop();
                    model.check(&engine);
                }
                _ => {}
            }
            let cancellation = handoff(&mut engine, cancel(client_id), now);
            model.check(&engine);
            let order = model.orders.get_mut(&client_id).unwrap();
            let maximum = *order.possible_totals.iter().max().unwrap();
            let cumulative = partial + random.below(maximum - partial + 1);
            order.terminal = Some(cumulative);
            fact(
                &mut engine,
                Input::Execution(ExecutionEvent::OrderReport {
                    client_id: Some(client_id),
                    exchange_id: cancellation.exchange_id().unwrap(),
                    status: ReportedStatus::Canceled,
                    cumulative_filled: qty(cumulative),
                }),
                now,
            )
            .unwrap();
            model.check(&engine);
            model.fill(&mut engine, client_id, cumulative - partial, now);
            reconcile(
                &mut engine,
                AccountHistory {
                    executions: model.fills.clone(),
                    fundings: vec![],
                },
                now,
            );
            model.check(&engine);
        }
        let permit = engine
            .authorize(place(Side::Buy, 990, 10), time(400))
            .unwrap();
        let (failure, consume_at) = match seed % 6 {
            0 => {
                std::thread::scope(|scope| scope.spawn(|| gate.revoke()).join().unwrap());
                gate.open(id(2)).unwrap();
                observed(&mut engine, RiskEvent::Market(market(2, 1, 401)), 401);
                (Rejection::Generation, 401)
            }
            1 => {
                observed(
                    &mut engine,
                    RiskEvent::Account(account(1, 401, Some(price(1003)))),
                    401,
                );
                (Rejection::StateChanged, 401)
            }
            2 => {
                let funding = FundingEvent {
                    id: FundingId::new(1),
                    amount: Funding::from_atoms(-100),
                    currency: currency(),
                };
                fact(&mut engine, Input::Funding(funding), 401).unwrap();
                (Rejection::StateChanged, 401)
            }
            3 => {
                observed(
                    &mut engine,
                    RiskEvent::Private(PrivateObservation {
                        session: id(1),
                        observed_at: time(401),
                        connected: false,
                    }),
                    401,
                );
                (Rejection::PrivateHealth, 401)
            }
            4 => (Rejection::Expired, 410),
            _ => {
                observed(&mut engine, RiskEvent::Halt, 401);
                assert!(
                    engine
                        .snapshot(time(401))
                        .reasons
                        .contains(RiskReason::ManualHalt)
                );
                (Rejection::Halted, 401)
            }
        };
        assert_eq!(
            engine.consume(permit, time(consume_at)).unwrap_err(),
            failure
        );
        model.check(&engine);
        qualify_randomized_replacement(&mut engine, &mut model, seed);
        engine.verify_replay().unwrap();
    }
}

fn qualify_randomized_replacement(engine: &mut RiskEngine, model: &mut Model, seed: u64) {
    use mm_domain::SignedQuantity;
    use mm_engine::{HistoryProvenance, OrderedExecution, RestatementEvidence, RestatementHistory};
    const NOW: u64 = 430;
    if seed.is_multiple_of(2) {
        while engine.snapshot(time(NOW)).journal_remaining[0] != 0 {
            observed(engine, RiskEvent::Timer, NOW);
            model.check(engine);
        }
        assert_eq!(
            engine.observe(RiskEvent::Timer, time(NOW)),
            Err(Rejection::JournalFull)
        );
    }
    observed(engine, RiskEvent::QueueFault, NOW);
    let before = engine.snapshot(time(NOW));
    model.check(engine);
    engine.reconstruct(time(NOW)).unwrap();
    model.check(engine);
    let reconstructed = engine.snapshot(time(NOW));
    assert_eq!(
        &reconstructed.journal_remaining[1..],
        &before.journal_remaining[1..]
    );
    assert!(reconstructed.reasons.contains(RiskReason::QueueFault));
    observed(
        engine,
        RiskEvent::Private(PrivateObservation {
            session: id(2),
            observed_at: time(NOW),
            connected: true,
        }),
        NOW,
    );
    observed(
        engine,
        RiskEvent::Account(account(2, NOW, Some(price(1000)))),
        NOW,
    );
    let EventOutcome::Trading(Ok(Outcome::RecoveryStarted { boundary })) =
        observed(engine, RiskEvent::Trading(Input::BeginRecovery), NOW)
    else {
        panic!("missing boundary")
    };
    let fundings = if seed % 6 == 2 {
        vec![FundingEvent {
            id: FundingId::new(1),
            amount: Funding::from_atoms(-100),
            currency: currency(),
        }]
    } else {
        vec![]
    };
    let evidence = RestatementEvidence {
        boundary,
        session: engine.state().orders().id_sequence().session(),
        instrument: instrument(),
        currency: currency(),
        provenance: HistoryProvenance::SimulatedVenue,
        position: SignedQuantity::from_atoms(model.position),
        open_orders: vec![],
        history: RestatementHistory {
            opening_position: SignedQuantity::ZERO,
            declared_executions: model.fills.len() as u64,
            declared_fundings: fundings.len() as u64,
            executions: model
                .fills
                .iter()
                .enumerate()
                .map(|(index, execution)| OrderedExecution {
                    sequence: index as u64 + 1,
                    execution: *execution,
                })
                .collect(),
            fundings,
        },
    };
    let fact = |session, evidence| RiskEvent::PrivateFact {
        session: id(session),
        input: Input::Restate(Box::new(evidence)),
    };
    assert_eq!(
        observed(engine, fact(1, evidence.clone()), NOW),
        EventOutcome::PrivateSessionMismatch
    );
    model.check(engine);
    assert!(matches!(
        observed(engine, fact(2, evidence), NOW),
        EventOutcome::Trading(Ok(Outcome::Restated { .. }))
    ));
    model.check(engine);
    assert_eq!(
        engine
            .snapshot(time(NOW))
            .reasons
            .contains(RiskReason::ManualHalt),
        before.reasons.contains(RiskReason::ManualHalt)
    );
    observed(engine, RiskEvent::ResetManualHalt, NOW);
    assert_eq!(
        observed(engine, RiskEvent::Activate, NOW),
        EventOutcome::Observed
    );
    let mut proposal = place(Side::Buy, 990, 10);
    let mm_engine::risk::Operation::Place { generation, .. } = &mut proposal.operation else {
        unreachable!()
    };
    *generation = engine.gate().current().unwrap();
    let permit = engine.authorize(proposal, time(NOW)).unwrap();
    engine.abandon(permit, time(NOW)).unwrap();
    model.check(engine);
}
