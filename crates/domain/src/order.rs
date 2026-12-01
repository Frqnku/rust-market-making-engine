//! Order lifecycle: an enum-based state machine with private fields.
//!
//! An [`Order`] separates four kinds of facts:
//!
//! - the lifecycle [`OrderStatus`], from confirmed venue facts and applied
//!   executions;
//! - locally applied executions (`filled`), the sum of accepted fills;
//! - the highest cumulative executed quantity the venue reported
//!   (`reported`), which may run ahead of `filled` (missing executions);
//! - outstanding requests (cancellation, amendment), each `Sent` or
//!   `Uncertain` after a timeout, kept apart from the status.
//!
//! Every transition is a pure function `&self → Result<Transition, _>`: the
//! caller commits the returned value or keeps the old one, so a refused event
//! never leaves a partial change. See `docs/specs/04-order-position-management.md`
//! for the complete transition table.

use crate::ids::{ClientOrderId, ExchangeOrderId, RequestId};
use crate::{Price, Quantity, Side};
use std::fmt;

/// Lifecycle status. `Filled`, `Canceled` and `Rejected` are terminal.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OrderStatus {
    /// Registered locally; creation not yet confirmed by the venue.
    PendingNew,
    /// Confirmed resting, no execution applied.
    Open,
    /// At least one execution applied or reported, not complete.
    PartiallyFilled,
    Filled,
    Canceled,
    Rejected,
    /// Placement outcome unknown (timeout after handoff): the order may exist.
    Unknown,
}

impl OrderStatus {
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Filled | Self::Canceled | Self::Rejected)
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PendingNew => "pending_new",
            Self::Open => "open",
            Self::PartiallyFilled => "partially_filled",
            Self::Filled => "filled",
            Self::Canceled => "canceled",
            Self::Rejected => "rejected",
            Self::Unknown => "unknown",
        }
    }
}

/// State of an outstanding request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RequestState {
    /// Handed to the venue boundary; no answer yet.
    Sent,
    /// Timed out: the venue may or may not have applied it.
    Uncertain,
}

/// Status reported by the venue for an order, with its cumulative executed
/// quantity.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReportedStatus {
    Open,
    Filled,
    Canceled,
    Rejected,
}

/// Requested parameters of a new order.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct OrderParams {
    pub side: Side,
    pub price: Price,
    pub quantity: Quantity,
}

/// A cancellation awaiting the venue's answer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PendingCancel {
    pub request: RequestId,
    pub state: RequestState,
}

/// An amendment awaiting the venue's answer. `quantity` is the requested new
/// total order quantity (executions included).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PendingAmend {
    pub request: RequestId,
    pub price: Price,
    pub quantity: Quantity,
    pub state: RequestState,
}

/// Why an event or request is refused for an order. The order is unchanged.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OrderError {
    ZeroQuantity,
    /// The order is terminal: no request can be made.
    Terminal,
    /// The request needs a confirmed (acknowledged) order.
    NotAcknowledged,
    /// A cancellation or amendment is already outstanding.
    RequestPending,
    /// The amendment would not change the order, or reduces the quantity to
    /// or below what is already executed.
    InvalidAmendment,
    /// The venue identifier differs from the one already bound.
    ExchangeIdConflict {
        bound: ExchangeOrderId,
        found: ExchangeOrderId,
    },
    /// Executions would exceed the order quantity in force.
    Overfill,
    /// The fill side differs from the order side.
    SideMismatch,
    /// An event contradicts confirmed facts (for example a rejection after an
    /// execution, an execution after a rejection, or two different terminal
    /// statuses).
    Contradiction,
    /// A cumulative quantity is impossible: a terminal report below the
    /// applied executions, a final cumulative that changes, or a filled report
    /// that does not match the order quantity.
    UnexpectedCumulative,
    /// Arithmetic beyond the quantity range.
    Overflow,
}

impl fmt::Display for OrderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ZeroQuantity => f.write_str("quantity must be positive"),
            Self::Terminal => f.write_str("order is terminal"),
            Self::NotAcknowledged => f.write_str("order is not acknowledged"),
            Self::RequestPending => f.write_str("a request is already outstanding"),
            Self::InvalidAmendment => f.write_str("amendment is invalid"),
            Self::ExchangeIdConflict { bound, found } => {
                write!(f, "exchange id {found} conflicts with bound {bound}")
            }
            Self::Overfill => f.write_str("executions exceed the order quantity"),
            Self::SideMismatch => f.write_str("fill side differs from the order side"),
            Self::Contradiction => f.write_str("event contradicts confirmed order facts"),
            Self::UnexpectedCumulative => f.write_str("unexpected cumulative executed quantity"),
            Self::Overflow => f.write_str("quantity arithmetic overflows"),
        }
    }
}

impl std::error::Error for OrderError {}

/// Why an accepted event changed nothing.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NoChange {
    /// The event repeats facts already recorded.
    Duplicate,
    /// The event is older than facts already recorded (for example a timeout
    /// after the acknowledgement, or a response to a request no longer
    /// outstanding).
    Stale,
}

/// Result of an accepted event.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Transition {
    Changed(Order),
    Unchanged(NoChange),
}

/// One order. See the module documentation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Order {
    client_id: ClientOrderId,
    exchange_id: Option<ExchangeOrderId>,
    side: Side,
    /// Limit price in force (requested until acknowledged).
    price: Price,
    /// Total quantity in force (requested until acknowledged).
    quantity: Quantity,
    status: OrderStatus,
    acknowledged: bool,
    filled: Quantity,
    reported: Quantity,
    /// Highest limit that may have applied to an execution still in flight.
    /// An amendment acknowledgement does not establish a fill watermark.
    reservation_price: Price,
    amend: Option<PendingAmend>,
    cancel: Option<PendingCancel>,
}

fn add(a: Quantity, b: Quantity) -> Result<Quantity, OrderError> {
    a.atoms()
        .checked_add(b.atoms())
        .map(Quantity::from_atoms)
        .ok_or(OrderError::Overflow)
}

impl Order {
    /// A new order in `PendingNew`.
    pub const fn new(client_id: ClientOrderId, params: OrderParams) -> Result<Self, OrderError> {
        if params.quantity.is_zero() {
            return Err(OrderError::ZeroQuantity);
        }
        Ok(Self {
            client_id,
            exchange_id: None,
            side: params.side,
            price: params.price,
            quantity: params.quantity,
            status: OrderStatus::PendingNew,
            acknowledged: false,
            filled: Quantity::from_atoms(0),
            reported: Quantity::from_atoms(0),
            reservation_price: params.price,
            amend: None,
            cancel: None,
        })
    }

    pub const fn client_id(&self) -> ClientOrderId {
        self.client_id
    }

    pub const fn exchange_id(&self) -> Option<ExchangeOrderId> {
        self.exchange_id
    }

    pub const fn side(&self) -> Side {
        self.side
    }

    pub const fn price(&self) -> Price {
        self.price
    }

    pub const fn quantity(&self) -> Quantity {
        self.quantity
    }

    pub const fn status(&self) -> OrderStatus {
        self.status
    }

    pub const fn is_acknowledged(&self) -> bool {
        self.acknowledged
    }

    /// Locally applied executions.
    pub const fn filled(&self) -> Quantity {
        self.filled
    }

    /// Highest cumulative executed quantity reported by the venue (or proven
    /// by applied fills when they complete the order).
    pub const fn reported(&self) -> Quantity {
        self.reported
    }

    pub const fn pending_amend(&self) -> Option<PendingAmend> {
        self.amend
    }

    pub const fn pending_cancel(&self) -> Option<PendingCancel> {
        self.cancel
    }

    /// The largest total quantity that may be in force: the current quantity
    /// or a pending amendment's, whichever is larger. Valid only if the venue
    /// applies an amendment atomically (either version in force, never both,
    /// executions counted against one cumulative quantity).
    pub const fn ceiling(&self) -> Quantity {
        match self.amend {
            Some(amend) if amend.quantity.atoms() > self.quantity.atoms() => amend.quantity,
            _ => self.quantity,
        }
    }

    /// Quantity the venue reported as executed that is not yet applied
    /// locally.
    pub const fn missing_executions(&self) -> Quantity {
        if self.reported.atoms() > self.filled.atoms() {
            Quantity::from_atoms(self.reported.atoms() - self.filled.atoms())
        } else {
            Quantity::from_atoms(0)
        }
    }

    /// Whether the venue outcome of the placement or of a request is unknown.
    pub const fn is_uncertain(&self) -> bool {
        matches!(self.status, OrderStatus::Unknown)
            || matches!(
                self.cancel,
                Some(PendingCancel {
                    state: RequestState::Uncertain,
                    ..
                })
            )
            || matches!(
                self.amend,
                Some(PendingAmend {
                    state: RequestState::Uncertain,
                    ..
                })
            )
    }

    /// Worst-case quantity on this order's side that may still change the
    /// position: everything that may still execute, plus executions reported
    /// but not applied.
    ///
    /// - live: `max(ceiling, reported) − filled`;
    /// - `Filled` or `Canceled`: `reported − filled` (the final cumulative is
    ///   known; only missing executions remain);
    /// - `Rejected`: zero.
    pub const fn reserved(&self) -> Quantity {
        let filled = self.filled.atoms();
        let upper = match self.status {
            OrderStatus::Rejected => filled,
            OrderStatus::Filled | OrderStatus::Canceled => self.reported.atoms(),
            _ => {
                let ceiling = self.ceiling().atoms();
                if self.reported.atoms() > ceiling {
                    self.reported.atoms()
                } else {
                    ceiling
                }
            }
        };
        if upper > filled {
            Quantity::from_atoms(upper - filled)
        } else {
            Quantity::from_atoms(0)
        }
    }

    /// Unsettled limit notional in money atoms. Use the independent upper
    /// bounds for price and quantity. Unapplied fills can combine versions
    /// across an amendment, even while only one version can work at a time.
    pub fn reserved_notional_atoms(&self) -> u128 {
        let price = self.amend.map_or(self.reservation_price, |amend| {
            self.reservation_price.max(amend.price)
        });
        u128::from(price.atoms()) * u128::from(self.reserved().atoms())
    }

    /// Terminal and every reported execution applied: the slot may be
    /// released. Terminal transitions clear outstanding requests.
    pub const fn is_settled(&self) -> bool {
        self.status.is_terminal() && self.reported.atoms() == self.filled.atoms()
    }

    fn bind(&self, next: &mut Self, exchange_id: ExchangeOrderId) -> Result<(), OrderError> {
        match self.exchange_id {
            Some(bound) if bound != exchange_id => Err(OrderError::ExchangeIdConflict {
                bound,
                found: exchange_id,
            }),
            _ => {
                next.exchange_id = Some(exchange_id);
                Ok(())
            }
        }
    }

    fn changed(&self, next: Self, if_equal: NoChange) -> Transition {
        if next == *self {
            Transition::Unchanged(if_equal)
        } else {
            Transition::Changed(next)
        }
    }

    /// Status of a live order from its executions.
    fn live_status(filled: Quantity, reported: Quantity) -> OrderStatus {
        if filled.is_zero() && reported.is_zero() {
            OrderStatus::Open
        } else {
            OrderStatus::PartiallyFilled
        }
    }

    /// Whether executions (applied or reported) exceed the confirmed
    /// quantity while an amendment is pending: under the atomic amendment
    /// assumption of [`Self::ceiling`] they prove that the amended *quantity*
    /// was in force at some point, but not the amended price, nor the
    /// venue's answer. The amendment stays pending (with its `Sent` or
    /// `Uncertain` state) until an answer or a terminal fact establishes it.
    pub const fn amendment_evidenced(&self) -> bool {
        match self.amend {
            Some(_) => {
                let executed = if self.reported.atoms() > self.filled.atoms() {
                    self.reported.atoms()
                } else {
                    self.filled.atoms()
                };
                executed > self.quantity.atoms()
            }
            None => false,
        }
    }

    /// At a terminal transition only: a final cumulative beyond the
    /// confirmed quantity proves the pending amendment's quantity was in
    /// force (the order cannot have executed more than its quantity). The
    /// quantity is adopted so the terminal record is consistent; the price
    /// is not, because executions do not establish it (Lot 04-R2 amendment
    /// inference audit).
    fn adopt_amended_quantity(&mut self, executed: Quantity) {
        if let Some(amend) = self.amend
            && executed > self.quantity
            && amend.quantity >= executed
        {
            self.quantity = amend.quantity;
        }
    }

    /// Ends the order with a known final cumulative quantity.
    fn terminate(&mut self, status: OrderStatus, cumulative: Quantity) {
        if let Some(amend) = self.amend {
            self.reservation_price = self.reservation_price.max(amend.price);
        }
        self.status = status;
        self.reported = cumulative;
        self.amend = None;
        self.cancel = None;
    }

    /// The venue confirmed creation and assigned `exchange_id`.
    pub fn on_acknowledged(&self, exchange_id: ExchangeOrderId) -> Result<Transition, OrderError> {
        let mut next = *self;
        self.bind(&mut next, exchange_id)?;
        next.acknowledged = true;
        match self.status {
            OrderStatus::Rejected => return Err(OrderError::Contradiction),
            OrderStatus::PendingNew | OrderStatus::Unknown | OrderStatus::Open => {
                next.status = Self::live_status(self.filled, self.reported);
            }
            // A delayed acknowledgement never regresses execution state.
            OrderStatus::PartiallyFilled | OrderStatus::Filled | OrderStatus::Canceled => {}
        }
        Ok(self.changed(next, NoChange::Duplicate))
    }

    /// Binds the venue identifier carried by an execution of this order. It
    /// proves the order exists at the venue but is not an acknowledgement.
    pub fn on_identified(&self, exchange_id: ExchangeOrderId) -> Result<Order, OrderError> {
        let mut next = *self;
        self.bind(&mut next, exchange_id)?;
        Ok(next)
    }

    /// The venue refused the placement: nothing was ever executed.
    pub fn on_placement_rejected(&self) -> Result<Transition, OrderError> {
        match self.status {
            OrderStatus::Rejected => Ok(Transition::Unchanged(NoChange::Duplicate)),
            OrderStatus::PendingNew | OrderStatus::Unknown
                if !self.acknowledged && self.filled.is_zero() && self.reported.is_zero() =>
            {
                let mut next = *self;
                next.terminate(OrderStatus::Rejected, Quantity::from_atoms(0));
                Ok(Transition::Changed(next))
            }
            _ => Err(OrderError::Contradiction),
        }
    }

    /// The placement timed out after handoff: a timeout is not a rejection.
    pub fn on_placement_timed_out(&self) -> Transition {
        match self.status {
            OrderStatus::PendingNew => {
                let mut next = *self;
                next.status = OrderStatus::Unknown;
                Transition::Changed(next)
            }
            OrderStatus::Unknown => Transition::Unchanged(NoChange::Duplicate),
            // Creation or an outcome is already known.
            _ => Transition::Unchanged(NoChange::Stale),
        }
    }

    /// One execution of `quantity` on `side`. Accepted on a live order up to
    /// the ceiling, and on a filled or canceled order up to its final
    /// cumulative quantity (catching up missing executions).
    pub fn on_fill(&self, side: Side, quantity: Quantity) -> Result<Order, OrderError> {
        if quantity.is_zero() {
            return Err(OrderError::ZeroQuantity);
        }
        if side != self.side {
            return Err(OrderError::SideMismatch);
        }
        let filled = add(self.filled, quantity)?;
        let mut next = *self;
        next.filled = filled;
        match self.status {
            OrderStatus::Rejected => return Err(OrderError::Contradiction),
            OrderStatus::Filled | OrderStatus::Canceled => {
                if filled > self.reported {
                    return Err(OrderError::Overfill);
                }
            }
            OrderStatus::PendingNew
            | OrderStatus::Unknown
            | OrderStatus::Open
            | OrderStatus::PartiallyFilled => {
                if filled > self.ceiling() {
                    return Err(OrderError::Overfill);
                }
                // Executions beyond the confirmed quantity leave a pending
                // amendment pending: they prove its quantity, not its price
                // or its answer.
                if filled == next.ceiling() {
                    let reported = if self.reported > filled {
                        self.reported
                    } else {
                        filled
                    };
                    next.adopt_amended_quantity(filled);
                    next.terminate(OrderStatus::Filled, reported);
                } else {
                    next.status = OrderStatus::PartiallyFilled;
                }
            }
        }
        Ok(next)
    }

    /// A venue status report with the cumulative executed quantity.
    pub fn on_report(
        &self,
        status: ReportedStatus,
        exchange_id: ExchangeOrderId,
        cumulative: Quantity,
    ) -> Result<Transition, OrderError> {
        let mut next = *self;
        self.bind(&mut next, exchange_id)?;
        match status {
            ReportedStatus::Rejected => {
                if !cumulative.is_zero() {
                    return Err(OrderError::UnexpectedCumulative);
                }
                if self.status == OrderStatus::Rejected {
                    return Ok(self.changed(next, NoChange::Duplicate));
                }
                if self.acknowledged {
                    return Err(OrderError::Contradiction);
                }
                return match self.on_placement_rejected()? {
                    Transition::Changed(mut rejected) => {
                        rejected.exchange_id = next.exchange_id;
                        Ok(Transition::Changed(rejected))
                    }
                    unchanged => Ok(unchanged),
                };
            }
            _ if self.status == OrderStatus::Rejected => return Err(OrderError::Contradiction),
            ReportedStatus::Open => {
                next.acknowledged = true;
                if self.status.is_terminal() {
                    // A delayed report: the final cumulative cannot grow.
                    if cumulative > self.reported {
                        return Err(OrderError::UnexpectedCumulative);
                    }
                    return Ok(self.changed(next, NoChange::Stale));
                }
                if cumulative > self.ceiling() {
                    return Err(OrderError::Overfill);
                }
                if cumulative > self.reported {
                    next.reported = cumulative;
                }
                next.status = Self::live_status(next.filled, next.reported);
            }
            ReportedStatus::Filled | ReportedStatus::Canceled => {
                next.acknowledged = true;
                let terminal = if status == ReportedStatus::Filled {
                    OrderStatus::Filled
                } else {
                    OrderStatus::Canceled
                };
                if self.status.is_terminal() {
                    if self.status != terminal {
                        return Err(OrderError::Contradiction);
                    }
                    if cumulative != self.reported {
                        return Err(OrderError::UnexpectedCumulative);
                    }
                    return Ok(self.changed(next, NoChange::Duplicate));
                }
                if cumulative < self.filled || cumulative < self.reported {
                    return Err(OrderError::UnexpectedCumulative);
                }
                if terminal == OrderStatus::Filled {
                    match self.amend {
                        _ if cumulative == self.quantity => {}
                        // Filled at the amended quantity: that quantity was
                        // in force; the amended price is not established.
                        Some(amend) if cumulative == amend.quantity => {
                            next.quantity = amend.quantity;
                        }
                        _ => return Err(OrderError::UnexpectedCumulative),
                    }
                } else if cumulative > self.ceiling() {
                    return Err(OrderError::Overfill);
                } else {
                    next.adopt_amended_quantity(cumulative);
                }
                next.terminate(terminal, cumulative);
            }
        }
        Ok(self.changed(next, NoChange::Duplicate))
    }

    /// Records cancellation request `request`. Allowed on any live order,
    /// including one with an amendment pending.
    pub fn on_cancel_requested(&self, request: RequestId) -> Result<Order, OrderError> {
        if self.status.is_terminal() {
            return Err(OrderError::Terminal);
        }
        if self.cancel.is_some() {
            return Err(OrderError::RequestPending);
        }
        let mut next = *self;
        next.cancel = Some(PendingCancel {
            request,
            state: RequestState::Sent,
        });
        Ok(next)
    }

    /// The venue confirmed that the order is canceled, with the final
    /// cumulative executed quantity. An authoritative order fact: it ends the
    /// order whichever request (if any) caused it.
    pub fn on_cancel_confirmed(&self, cumulative: Quantity) -> Result<Transition, OrderError> {
        if self.status == OrderStatus::Rejected {
            return Err(OrderError::Contradiction);
        }
        if self.status.is_terminal() {
            if self.status != OrderStatus::Canceled {
                return Err(OrderError::Contradiction);
            }
            if cumulative != self.reported {
                return Err(OrderError::UnexpectedCumulative);
            }
            return Ok(Transition::Unchanged(NoChange::Duplicate));
        }
        if cumulative < self.filled || cumulative < self.reported {
            return Err(OrderError::UnexpectedCumulative);
        }
        if cumulative > self.ceiling() {
            return Err(OrderError::Overfill);
        }
        let mut next = *self;
        next.adopt_amended_quantity(cumulative);
        next.terminate(OrderStatus::Canceled, cumulative);
        Ok(Transition::Changed(next))
    }

    /// The order after a restatement established its executions from a
    /// complete authoritative history: `executed` is the history's total for
    /// this order. Pure. Only execution facts change; the lifecycle is never
    /// inferred:
    ///
    /// - `Rejected`: `executed` must be zero;
    /// - `Filled` or `Canceled`: `executed` must equal the venue's final
    ///   cumulative quantity (the order then settles);
    /// - live: the order must be acknowledged, with no pending amendment and
    ///   no uncertain outcome (otherwise the parameters in force are not
    ///   established), `executed` must not be below the applied or reported
    ///   executions and must stay below the quantity (a live order is not
    ///   complete); applied and reported become `executed`.
    pub fn restated(&self, executed: Quantity) -> Result<Order, OrderError> {
        let mut next = *self;
        match self.status {
            OrderStatus::Rejected => {
                if executed.is_zero() {
                    Ok(next)
                } else {
                    Err(OrderError::Contradiction)
                }
            }
            OrderStatus::Filled | OrderStatus::Canceled => {
                if executed != self.reported || executed < self.filled {
                    return Err(OrderError::UnexpectedCumulative);
                }
                next.filled = executed;
                Ok(next)
            }
            OrderStatus::PendingNew
            | OrderStatus::Unknown
            | OrderStatus::Open
            | OrderStatus::PartiallyFilled => {
                if !self.acknowledged || self.amend.is_some() || self.is_uncertain() {
                    return Err(OrderError::Contradiction);
                }
                if executed < self.filled || executed < self.reported {
                    return Err(OrderError::UnexpectedCumulative);
                }
                if executed >= self.quantity {
                    return Err(OrderError::Overfill);
                }
                next.filled = executed;
                next.reported = executed;
                next.status = Self::live_status(executed, executed);
                Ok(next)
            }
        }
    }

    /// Whether `request` is the pending cancellation.
    const fn cancel_is(&self, request: RequestId) -> bool {
        matches!(self.cancel, Some(pending) if pending.request.get() == request.get())
    }

    /// Whether `request` is the pending amendment.
    const fn amend_is(&self, request: RequestId) -> bool {
        matches!(self.amend, Some(pending) if pending.request.get() == request.get())
    }

    /// The venue refused cancellation `request`; the order stays as it is.
    /// An answer to any other request changes nothing (`Stale`): the caller
    /// classifies it.
    pub fn on_cancel_rejected(&self, request: RequestId) -> Transition {
        if !self.cancel_is(request) {
            return Transition::Unchanged(NoChange::Stale);
        }
        let mut next = *self;
        next.cancel = None;
        Transition::Changed(next)
    }

    /// Cancellation `request` timed out: its outcome is unknown.
    pub fn on_cancel_timed_out(&self, request: RequestId) -> Transition {
        match self.cancel {
            Some(pending) if pending.request == request => match pending.state {
                RequestState::Sent => {
                    let mut next = *self;
                    next.cancel = Some(PendingCancel {
                        state: RequestState::Uncertain,
                        ..pending
                    });
                    Transition::Changed(next)
                }
                RequestState::Uncertain => Transition::Unchanged(NoChange::Duplicate),
            },
            _ => Transition::Unchanged(NoChange::Stale),
        }
    }

    /// Records amendment `request` to `price` and total `quantity`. Requires
    /// an acknowledged live order and no outstanding request.
    pub fn on_amend_requested(
        &self,
        request: RequestId,
        price: Price,
        quantity: Quantity,
    ) -> Result<Order, OrderError> {
        if self.status.is_terminal() {
            return Err(OrderError::Terminal);
        }
        if !self.acknowledged {
            return Err(OrderError::NotAcknowledged);
        }
        if self.cancel.is_some() || self.amend.is_some() {
            return Err(OrderError::RequestPending);
        }
        if quantity <= self.filled
            || quantity < self.reported
            || (price == self.price && quantity == self.quantity)
        {
            return Err(OrderError::InvalidAmendment);
        }
        let mut next = *self;
        next.amend = Some(PendingAmend {
            request,
            price,
            quantity,
            state: RequestState::Sent,
        });
        Ok(next)
    }

    /// The venue applied amendment `request`. An answer to any other request
    /// changes nothing (`Stale`).
    pub fn on_amend_accepted(&self, request: RequestId) -> Result<Transition, OrderError> {
        let Some(amend) = self.amend.filter(|_| self.amend_is(request)) else {
            return Ok(Transition::Unchanged(NoChange::Stale));
        };
        if self.filled > amend.quantity || self.reported > amend.quantity {
            return Err(OrderError::Contradiction);
        }
        let mut next = *self;
        next.price = amend.price;
        next.reservation_price = self.reservation_price.max(amend.price);
        next.quantity = amend.quantity;
        next.amend = None;
        if next.filled == next.quantity {
            let filled = next.filled;
            next.terminate(OrderStatus::Filled, filled);
        }
        Ok(Transition::Changed(next))
    }

    /// The venue refused amendment `request`; the confirmed parameters stay.
    /// Executions beyond the confirmed quantity contradict it (they prove the
    /// amended quantity was in force): the rejection is refused for
    /// reconciliation. An answer to any other request changes nothing.
    pub fn on_amend_rejected(&self, request: RequestId) -> Result<Transition, OrderError> {
        if !self.amend_is(request) {
            return Ok(Transition::Unchanged(NoChange::Stale));
        }
        if self.filled > self.quantity || self.reported > self.quantity {
            return Err(OrderError::Contradiction);
        }
        let mut next = *self;
        next.amend = None;
        if next.filled == next.quantity {
            let filled = next.filled;
            next.terminate(OrderStatus::Filled, filled);
        }
        Ok(Transition::Changed(next))
    }

    /// Amendment `request` timed out: its outcome is unknown.
    pub fn on_amend_timed_out(&self, request: RequestId) -> Transition {
        match self.amend {
            Some(amend) if amend.request == request => match amend.state {
                RequestState::Sent => {
                    let mut next = *self;
                    next.amend = Some(PendingAmend {
                        state: RequestState::Uncertain,
                        ..amend
                    });
                    Transition::Changed(next)
                }
                RequestState::Uncertain => Transition::Unchanged(NoChange::Duplicate),
            },
            _ => Transition::Unchanged(NoChange::Stale),
        }
    }
}
