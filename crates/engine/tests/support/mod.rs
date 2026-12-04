//! Shared builders for the order and position tests, and an independent
//! exposure reference computed from public order fields only.

#![allow(dead_code)]

use mm_domain::{
    ClientOrderId, CurrencyId, ExchangeOrderId, ExecutionId, Fee, Order, OrderParams, OrderStatus,
    Price, Quantity, ReportedStatus, SessionId, Side,
};
use mm_engine::orders::OrderManagerConfig;
use mm_engine::{
    ExecutionEvent, Fill, Input, OrderRef, Outcome, ProcessError, TradingConfig, TradingState,
};

pub const SESSION: u64 = 0x5E55_1011;

pub fn session() -> SessionId {
    SessionId::new(SESSION).expect("nonzero")
}

pub fn instrument() -> mm_domain::InstrumentId {
    mm_domain::InstrumentId::new(1).expect("nonzero")
}

pub fn usd() -> CurrencyId {
    CurrencyId::new(1).expect("nonzero")
}

pub fn other_currency() -> CurrencyId {
    CurrencyId::new(2).expect("nonzero")
}

pub fn price(atoms: u64) -> Price {
    Price::from_atoms(atoms).expect("positive")
}

pub fn qty(atoms: u64) -> Quantity {
    Quantity::from_atoms(atoms)
}

pub fn buy(p: u64, q: u64) -> OrderParams {
    OrderParams {
        side: Side::Buy,
        price: price(p),
        quantity: qty(q),
    }
}

pub fn sell(p: u64, q: u64) -> OrderParams {
    OrderParams {
        side: Side::Sell,
        price: price(p),
        quantity: qty(q),
    }
}

/// A simulation (offline) configuration: the tests exercise the business
/// rules with the simulated venue as the authority. `TradingConfig::new`
/// alone is venue-connected and refuses every placement (fail closed).
pub fn config() -> TradingConfig {
    TradingConfig {
        mode: mm_engine::ExecutionMode::Simulation,
        ..TradingConfig::new(instrument(), session(), usd())
    }
}

pub fn small_config(orders: usize, tombstones: usize, executions: usize) -> TradingConfig {
    TradingConfig {
        orders: OrderManagerConfig {
            order_capacity: orders,
            tombstone_capacity: tombstones,
            execution_capacity: executions,
            ..OrderManagerConfig::new(session())
        },
        ..config()
    }
}

pub fn xid(id: u64) -> ExchangeOrderId {
    ExchangeOrderId::new(id)
}

pub fn exec_id(id: u128) -> ExecutionId {
    ExecutionId::new(id)
}

pub fn fill_event(
    execution: u128,
    order: OrderRef,
    side: Side,
    p: u64,
    q: u64,
    fee: i128,
) -> ExecutionEvent {
    ExecutionEvent::Fill(Fill {
        execution_id: exec_id(execution),
        order,
        side,
        price: price(p),
        quantity: qty(q),
        fee: Fee::from_atoms(fee),
        fee_currency: usd(),
    })
}

pub fn report(
    client_id: Option<ClientOrderId>,
    exchange_id: u64,
    status: ReportedStatus,
    cumulative: u64,
) -> ExecutionEvent {
    ExecutionEvent::OrderReport {
        client_id,
        exchange_id: xid(exchange_id),
        status,
        cumulative_filled: qty(cumulative),
    }
}

/// A trading state with terse helpers that assert the expected success.
pub struct Harness {
    pub state: TradingState,
}

impl Harness {
    pub fn new() -> Self {
        Self::with(config())
    }

    pub fn with(config: TradingConfig) -> Self {
        Self {
            state: TradingState::new(config).expect("valid configuration"),
        }
    }

    pub fn run(&mut self, input: Input) -> Result<Outcome, ProcessError> {
        let result = self.state.process(&input);
        assert_exposure_matches_scan(&self.state);
        result
    }

    pub fn event(&mut self, event: ExecutionEvent) -> Result<Outcome, ProcessError> {
        self.run(Input::Execution(event))
    }

    pub fn place(&mut self, params: OrderParams) -> ClientOrderId {
        match self.run(Input::Place(params)) {
            Ok(Outcome::Placed { client_id, .. }) => client_id,
            other => panic!("placement failed: {other:?}"),
        }
    }

    /// Places and acknowledges with venue identifier `exchange_id`.
    pub fn open(&mut self, params: OrderParams, exchange_id: u64) -> ClientOrderId {
        let client_id = self.place(params);
        self.event(ExecutionEvent::Acknowledged {
            client_id,
            exchange_id: xid(exchange_id),
        })
        .expect("acknowledged");
        client_id
    }

    pub fn fill(
        &mut self,
        execution: u128,
        client_id: ClientOrderId,
        side: Side,
        p: u64,
        q: u64,
    ) -> Result<Outcome, ProcessError> {
        self.event(fill_event(
            execution,
            OrderRef::client(client_id),
            side,
            p,
            q,
            0,
        ))
    }

    pub fn order(&self, client_id: ClientOrderId) -> Order {
        *self.state.orders().by_client(client_id).expect("retained")
    }

    pub fn status(&self, client_id: ClientOrderId) -> OrderStatus {
        self.order(client_id).status()
    }

    pub fn position(&self) -> i128 {
        self.state.position().quantity().atoms()
    }
}

/// Reservation of one order computed independently of `Order::reserved`:
/// a live order may still execute up to the larger of its quantity and a
/// pending amendment's (or a reported cumulative beyond both); a filled or
/// canceled order only its reported-but-unapplied executions; a rejected one
/// nothing.
pub fn reference_reservation(order: &Order) -> u128 {
    let filled = u128::from(order.filled().atoms());
    let reported = u128::from(order.reported().atoms());
    let upper = match order.status() {
        OrderStatus::Rejected => filled,
        OrderStatus::Filled | OrderStatus::Canceled => reported,
        _ => {
            let amended = order
                .pending_amend()
                .map_or(0, |amend| u128::from(amend.quantity.atoms()));
            u128::from(order.quantity().atoms())
                .max(amended)
                .max(reported)
        }
    };
    upper.saturating_sub(filled)
}

/// Full scan of every retained order against the incremental aggregates.
pub fn assert_exposure_matches_scan(state: &TradingState) -> (u128, u128) {
    let (mut buy, mut sell) = (0_u128, 0_u128);
    for (_, order) in state.orders().orders() {
        match order.side() {
            Side::Buy => buy += reference_reservation(order),
            Side::Sell => sell += reference_reservation(order),
        }
    }
    let exposure = state.exposure();
    assert_eq!(exposure.reserved_buy.atoms(), buy, "buy reservation");
    assert_eq!(exposure.reserved_sell.atoms(), sell, "sell reservation");
    let position = state.position().quantity().atoms();
    assert_eq!(exposure.maximum_position(), Some(position + buy as i128));
    assert_eq!(exposure.minimum_position(), Some(position - sell as i128));
    (buy, sell)
}

pub fn rid(id: u64) -> mm_domain::RequestId {
    mm_domain::RequestId::new(id).expect("nonzero")
}

impl Harness {
    /// Requests cancellation; returns the request identity.
    pub fn cancel(&mut self, client_id: ClientOrderId) -> mm_domain::RequestId {
        match self.run(Input::Cancel { client_id }) {
            Ok(Outcome::CancelRequested { request_id }) => request_id,
            other => panic!("cancel refused: {other:?}"),
        }
    }

    /// Requests an amendment; returns the request identity.
    pub fn amend(&mut self, client_id: ClientOrderId, p: u64, q: u64) -> mm_domain::RequestId {
        match self.run(Input::Amend {
            client_id,
            price: price(p),
            quantity: qty(q),
        }) {
            Ok(Outcome::AmendRequested { request_id }) => request_id,
            other => panic!("amend refused: {other:?}"),
        }
    }

    pub fn confirm_cancel(
        &mut self,
        client_id: ClientOrderId,
        cumulative: u64,
    ) -> Result<Outcome, ProcessError> {
        self.event(ExecutionEvent::CancelConfirmed {
            client_id,
            request_id: None,
            cumulative_filled: qty(cumulative),
        })
    }

    /// Complete evidence entry for a retained order, from its local fields.
    pub fn reported(&self, client_id: ClientOrderId) -> mm_engine::ReportedOrder {
        let order = self.order(client_id);
        mm_engine::ReportedOrder {
            client_id,
            exchange_id: order.exchange_id().expect("acknowledged"),
            side: order.side(),
            price: order.price(),
            quantity: order.quantity(),
            cumulative_filled: order.filled(),
            remaining: Some(qty(order.quantity().atoms() - order.filled().atoms())),
            status: ReportedStatus::Open,
        }
    }
}

/// `input` with its reconciliation evidence stamped at `venue_sequence`
/// (collected at that boundary). Other inputs are returned unchanged.
pub fn stamp(input: Input, venue_sequence: u64) -> Input {
    match input {
        Input::Reconcile(mut evidence) => {
            evidence.venue_sequence = venue_sequence;
            Input::Reconcile(evidence)
        }
        other => other,
    }
}

/// Reconciliation evidence from the simulated venue (authoritative in a
/// simulation), collected at the harness's current boundary.
pub fn venue_snapshot(
    h: &Harness,
    position: i128,
    open_orders: Vec<mm_engine::ReportedOrder>,
    history: Option<mm_engine::AccountHistory>,
) -> mm_engine::ReconciliationEvidence {
    mm_engine::ReconciliationEvidence {
        venue_sequence: h.state.venue_sequence(),
        provenance: mm_engine::HistoryProvenance::SimulatedVenue,
        position: mm_domain::SignedQuantity::from_atoms(position),
        open_orders,
        history,
    }
}

impl Harness {
    /// Runs a reconciliation whose evidence is collected now (stamped with
    /// the current venue sequence).
    pub fn reconcile(&mut self, input: Input) -> Result<Outcome, ProcessError> {
        let input = stamp(input, self.state.venue_sequence());
        self.run(input)
    }
}
