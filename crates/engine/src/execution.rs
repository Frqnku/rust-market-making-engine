//! Normalized private execution facts offered by a venue adapter to the
//! engine writer. No exchange integration produces them yet (Lot 08); tests,
//! the qualification scenario and replay construct them directly.
//!
//! Contracts on the producer:
//!
//! - Every terminal confirmation carries the final cumulative executed
//!   quantity of the order. A cancellation confirmed without it cannot release
//!   exposure, so the adapter must obtain it (order status) before emitting
//!   [`ExecutionEvent::CancelConfirmed`].
//! - A fill carries a venue-scoped [`ExecutionId`] and at least one order
//!   identifier. A fill never carries a guessed identifier.
//! - Amounts are in the instrument's settlement currency, stated explicitly.

use mm_domain::{
    ClientOrderId, CurrencyId, ExchangeOrderId, ExecutionId, Fee, Funding, FundingId, Price,
    Quantity, ReportedStatus, RequestId, RequestKind, Side,
};

/// Identifiers an event uses to name its order. At least one is required.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct OrderRef {
    pub client_id: Option<ClientOrderId>,
    pub exchange_id: Option<ExchangeOrderId>,
}

impl OrderRef {
    pub const fn client(client_id: ClientOrderId) -> Self {
        Self {
            client_id: Some(client_id),
            exchange_id: None,
        }
    }

    pub const fn exchange(exchange_id: ExchangeOrderId) -> Self {
        Self {
            client_id: None,
            exchange_id: Some(exchange_id),
        }
    }

    pub const fn both(client_id: ClientOrderId, exchange_id: ExchangeOrderId) -> Self {
        Self {
            client_id: Some(client_id),
            exchange_id: Some(exchange_id),
        }
    }
}

/// One execution of one order.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Fill {
    pub execution_id: ExecutionId,
    pub order: OrderRef,
    pub side: Side,
    pub price: Price,
    pub quantity: Quantity,
    /// Positive expense, negative rebate.
    pub fee: Fee,
    pub fee_currency: CurrencyId,
}

/// A private venue fact about an order.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExecutionEvent {
    /// Creation confirmed; the venue assigned `exchange_id`.
    Acknowledged {
        client_id: ClientOrderId,
        exchange_id: ExchangeOrderId,
    },
    /// Placement refused: nothing executed.
    PlacementRejected {
        client_id: ClientOrderId,
    },
    /// No answer to the placement within its deadline: outcome unknown.
    PlacementTimedOut {
        client_id: ClientOrderId,
    },
    Fill(Fill),
    /// Authoritative order status with its cumulative executed quantity.
    OrderReport {
        client_id: Option<ClientOrderId>,
        exchange_id: ExchangeOrderId,
        status: ReportedStatus,
        cumulative_filled: Quantity,
    },
    /// The order is canceled (authoritative order fact). `request_id` names
    /// the cancellation request it answers when the adapter can correlate it;
    /// `None` for a cancellation reported without one.
    CancelConfirmed {
        client_id: ClientOrderId,
        request_id: Option<RequestId>,
        cumulative_filled: Quantity,
    },
    /// Answers and timeouts of one request, correlated by `request_id`.
    CancelRejected {
        client_id: ClientOrderId,
        request_id: RequestId,
    },
    CancelTimedOut {
        client_id: ClientOrderId,
        request_id: RequestId,
    },
    AmendAccepted {
        client_id: ClientOrderId,
        request_id: RequestId,
    },
    AmendRejected {
        client_id: ClientOrderId,
        request_id: RequestId,
    },
    AmendTimedOut {
        client_id: ClientOrderId,
        request_id: RequestId,
    },
}

impl ExecutionEvent {
    /// The identifiers the event names its order by.
    pub const fn order_ref(&self) -> OrderRef {
        match *self {
            Self::Fill(fill) => fill.order,
            Self::OrderReport {
                client_id,
                exchange_id,
                ..
            } => OrderRef {
                client_id,
                exchange_id: Some(exchange_id),
            },
            Self::Acknowledged {
                client_id,
                exchange_id,
            } => OrderRef::both(client_id, exchange_id),
            Self::PlacementRejected { client_id }
            | Self::PlacementTimedOut { client_id }
            | Self::CancelConfirmed { client_id, .. }
            | Self::CancelRejected { client_id, .. }
            | Self::CancelTimedOut { client_id, .. }
            | Self::AmendAccepted { client_id, .. }
            | Self::AmendRejected { client_id, .. }
            | Self::AmendTimedOut { client_id, .. } => OrderRef::client(client_id),
        }
    }

    /// The request a request-specific answer or timeout refers to, with its
    /// kind and the answer.
    pub const fn request(&self) -> Option<(RequestId, RequestKind, RequestAnswer)> {
        match *self {
            Self::CancelRejected { request_id, .. } => {
                Some((request_id, RequestKind::Cancel, RequestAnswer::Rejected))
            }
            Self::CancelTimedOut { request_id, .. } => {
                Some((request_id, RequestKind::Cancel, RequestAnswer::TimedOut))
            }
            Self::AmendAccepted { request_id, .. } => {
                Some((request_id, RequestKind::Amend, RequestAnswer::Accepted))
            }
            Self::AmendRejected { request_id, .. } => {
                Some((request_id, RequestKind::Amend, RequestAnswer::Rejected))
            }
            Self::AmendTimedOut { request_id, .. } => {
                Some((request_id, RequestKind::Amend, RequestAnswer::TimedOut))
            }
            Self::CancelConfirmed {
                request_id: Some(request_id),
                ..
            } => Some((request_id, RequestKind::Cancel, RequestAnswer::Accepted)),
            _ => None,
        }
    }

    /// Whether the event can carry or change executed quantity.
    pub const fn is_financial(&self) -> bool {
        matches!(
            self,
            Self::Fill(_) | Self::OrderReport { .. } | Self::CancelConfirmed { .. }
        )
    }
}

/// What a request-specific event says about its request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RequestAnswer {
    Accepted,
    Rejected,
    TimedOut,
}

/// One funding settlement for the instrument.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FundingEvent {
    pub id: FundingId,
    /// Positive received, negative paid.
    pub amount: Funding,
    pub currency: CurrencyId,
}
