//! Lot 08-C-R2 (F2): a loss of private continuity discards the funding
//! attribution trace (ADR 0020). After the risk writer fences the private
//! evidence (here: a new private session), the engine's own fills no longer
//! prove the venue position, so a settlement the old trace would have
//! attributed is retained instead of applied.

mod risk_support;

use mm_domain::{ExecutionId, Fee, Funding, FundingId, Side, SignedQuantity};
use mm_engine::attribution::{FundingSettlement, TimedFill, Unattributed};
use mm_engine::position::FundingOutcome;
use mm_engine::risk::{EventOutcome, PrivateObservation, RiskEngine, RiskEvent};
use mm_engine::{
    EventFault, Fill, FundingEvent, Input, OrderRef, Outcome, ProcessError, ReconciliationReason,
};
use risk_support::*;

const FILL_MS: u64 = 1_000;
const SETTLEMENT_MS: u64 = 2_000;

/// An own order, acknowledged and completely filled at `FILL_MS` from a flat
/// account: the trace is anchored and the engine is quiescent.
fn traced(engine: &mut RiskEngine) -> SignedQuantity {
    let client = handoff(engine, place(Side::Buy, 990, 3), 2).client_id();
    ack(engine, client, 2);
    let outcome = fact(
        engine,
        Input::VenueFill(TimedFill {
            fill: Fill {
                execution_id: ExecutionId::new(1),
                order: OrderRef::client(client),
                side: Side::Buy,
                price: price(990),
                quantity: qty(3),
                fee: Fee::ZERO,
                fee_currency: currency(),
            },
            venue_time_ms: FILL_MS,
            venue_start_position: SignedQuantity::ZERO,
        }),
        2,
    );
    assert!(matches!(outcome, Ok(Outcome::Filled { .. })), "{outcome:?}");
    assert_eq!(engine.reservations().buy.quantity.atoms(), 0, "quiescent");
    let position = engine.state().position().quantity();
    assert!(!position.is_zero());
    position
}

fn settle(
    engine: &mut RiskEngine,
    session: u64,
    position: SignedQuantity,
    now: u64,
) -> EventOutcome {
    observed(
        engine,
        RiskEvent::PrivateFact {
            session: id(session),
            input: Input::VenueFunding(FundingSettlement {
                funding: FundingEvent {
                    id: FundingId::new(SETTLEMENT_MS),
                    amount: Funding::from_atoms(-5),
                    currency: currency(),
                },
                venue_position: position,
            }),
        },
        now,
    )
}

#[test]
fn the_same_session_attributes_the_traced_settlement() {
    let (mut engine, _) = setup();
    let position = traced(&mut engine);
    assert_eq!(
        settle(&mut engine, 1, position, 3),
        EventOutcome::Trading(Ok(Outcome::Funding(FundingOutcome::Applied)))
    );
}

#[test]
fn a_new_private_session_discards_the_trace() {
    let (mut engine, _) = setup();
    let position = traced(&mut engine);
    observed(
        &mut engine,
        RiskEvent::Private(PrivateObservation {
            session: id(2),
            observed_at: time(3),
            connected: true,
        }),
        3,
    );
    assert_eq!(
        settle(&mut engine, 2, position, 3),
        EventOutcome::Trading(Err(ProcessError::Event {
            reason: ReconciliationReason::FundingUnattributed,
            fault: EventFault::FundingUnattributed(Unattributed::NoAnchor),
            retained: true,
        }))
    );
    assert_eq!(engine.state().position().funding(), Funding::ZERO);
}
