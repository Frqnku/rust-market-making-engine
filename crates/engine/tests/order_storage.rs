//! Preallocated storage: capacity and its exhaustion, slot reuse, stale
//! handles, generation retirement, identifier exhaustion, index collisions
//! and saturation of tombstones, execution identities and unresolved events.

mod support;

use mm_domain::{ExchangeOrderId, OrderStatus, Side};
use mm_engine::index::{IndexKey, mix64};
use mm_engine::orders::{OrderManagerConfig, PlaceError};
use mm_engine::{
    EventFault, ExecutionEvent, Input, OrderRef, Outcome, PlacementBlock, ProcessError,
    ReconciliationReason, TradingConfig, TradingState,
};
use support::*;

#[test]
fn capacity_exhaustion_refuses_placements_but_existing_orders_keep_processing() {
    let mut h = Harness::with(small_config(4, 8, 32));
    let orders: Vec<_> = (0..4).map(|i| h.open(buy(100, 10), 100 + i)).collect();
    assert_eq!(h.state.orders().available(), 0);
    assert_eq!(
        h.run(Input::Place(buy(100, 1))),
        Err(ProcessError::Place(PlaceError::CapacityExhausted))
    );
    assert_eq!(h.state.capacity_rejections(), 1);
    assert_eq!(
        h.state.orders().id_sequence().peek().map(|id| id.counter()),
        Ok(5),
        "no identifier consumed"
    );
    // Fills, cancellations and reports on existing orders continue.
    h.fill(1, orders[0], Side::Buy, 100, 4).expect("fill");
    h.run(Input::Cancel {
        client_id: orders[1],
    })
    .expect("cancel");
    h.event(ExecutionEvent::CancelConfirmed {
        client_id: orders[1],
        request_id: None,
        cumulative_filled: qty(0),
    })
    .expect("confirmed");
    assert_eq!(h.position(), 4);
    // The released slot is reused.
    let again = h.place(buy(100, 1));
    assert_eq!(again.counter(), 5);
    assert_eq!(h.state.orders().available(), 0);
}

#[test]
fn a_reused_slot_gets_a_new_generation_and_old_handles_are_stale() {
    let mut h = Harness::with(small_config(1, 4, 8));
    let Ok(Outcome::Placed { handle, client_id }) = h.run(Input::Place(buy(100, 1))) else {
        panic!("placed");
    };
    assert!(h.state.orders().get(handle).is_some());
    h.event(ExecutionEvent::PlacementRejected { client_id })
        .expect("rejected");
    assert!(h.state.orders().get(handle).is_none(), "released slot");
    let Ok(Outcome::Placed { handle: reused, .. }) = h.run(Input::Place(buy(100, 2))) else {
        panic!("placed");
    };
    assert_eq!(reused.index(), handle.index());
    assert_eq!(reused.generation(), handle.generation() + 1);
    assert!(h.state.orders().get(handle).is_none(), "stale handle");
    assert_eq!(
        h.state.orders().get(reused).map(|o| o.quantity()),
        Some(qty(2))
    );
    // The client identifier of the released order no longer names the slot.
    assert!(h.state.orders().by_client(client_id).is_none());
    assert!(h.state.orders().tombstone(client_id).is_some());
}

#[test]
fn a_slot_at_the_last_generation_is_retired_instead_of_wrapping() {
    let config = small_config(2, 4, 8);
    let mut state = TradingState::new(config).expect("valid");
    // Drive slot 0 to the last generation without four billion reuses.
    assert!(state.set_free_slot_generation(0, u32::MAX));
    let Ok(Outcome::Placed { handle, client_id }) = state.process(&Input::Place(buy(100, 1)))
    else {
        panic!("placed");
    };
    assert_eq!((handle.index(), handle.generation()), (0, u32::MAX));
    state
        .process(&Input::Execution(ExecutionEvent::PlacementRejected {
            client_id,
        }))
        .expect("rejected");
    assert_eq!(state.orders().counters().retired_slots, 1);
    assert_eq!(state.orders().available(), 1, "slot 0 is never reused");
    assert!(state.orders().get(handle).is_none());
    let Ok(Outcome::Placed { handle: next, .. }) = state.process(&Input::Place(buy(100, 1))) else {
        panic!("placed");
    };
    assert_eq!(next.index(), 1);
}

#[test]
fn client_identifier_exhaustion_refuses_placements_without_wrapping() {
    let config = TradingConfig {
        orders: OrderManagerConfig {
            first_counter: u64::MAX,
            ..OrderManagerConfig::new(session())
        },
        ..config()
    };
    let mut h = Harness::with(config);
    let last = h.place(buy(100, 1));
    assert_eq!(last.counter(), u64::MAX);
    assert_eq!(
        h.run(Input::Place(buy(100, 1))),
        Err(ProcessError::Place(PlaceError::IdsExhausted))
    );
    // The last order still processes.
    h.fill(1, last, Side::Buy, 100, 1).expect("fill");
}

/// Venue identifiers that share one home bucket of a 16-bucket index.
fn colliding_exchange_ids(count: usize) -> Vec<u64> {
    (1_u64..)
        .filter(|id| mix64(*id) & 15 == 3)
        .take(count)
        .collect()
}

#[test]
fn colliding_identifiers_stay_correct_through_deletion_and_reinsertion() {
    let ids = colliding_exchange_ids(8);
    assert!(
        ids.iter()
            .all(|id| ExchangeOrderId::new(*id).index_hash() & 15 == 3)
    );
    // Capacity 8 gives 16 buckets per index: all eight share one home.
    let mut h = Harness::with(small_config(8, 8, 64));
    let orders: Vec<_> = ids.iter().map(|id| h.open(buy(100, 2), *id)).collect();
    for (order, id) in orders.iter().zip(&ids) {
        let by_venue = h.state.orders().by_exchange(xid(*id)).expect("indexed");
        assert_eq!(by_venue.client_id(), *order);
    }
    // Release every other order (deletion inside the cluster).
    for (n, order) in orders.iter().enumerate().filter(|(n, _)| n % 2 == 0) {
        h.fill(n as u128, *order, Side::Buy, 100, 2)
            .expect("filled");
    }
    for (n, (order, id)) in orders.iter().zip(&ids).enumerate() {
        let live = h
            .state
            .orders()
            .by_exchange(xid(*id))
            .map(|o| o.client_id());
        if n % 2 == 0 {
            assert_eq!(live, None);
            assert_eq!(
                h.state
                    .orders()
                    .tombstone_by_exchange(xid(*id))
                    .map(|t| t.client_id),
                Some(*order)
            );
        } else {
            assert_eq!(live, Some(*order));
        }
    }
    // Reinsert new orders with fresh colliding identifiers.
    let more = colliding_exchange_ids(12);
    for id in &more[8..11] {
        let order = h.open(sell(100, 1), *id);
        assert_eq!(
            h.state
                .orders()
                .by_exchange(xid(*id))
                .map(|o| o.client_id()),
            Some(order)
        );
    }
    // A venue identifier still held by a tombstone cannot be bound again.
    let order = h.place(buy(100, 1));
    let conflict = h.event(ExecutionEvent::Acknowledged {
        client_id: order,
        exchange_id: xid(ids[0]),
    });
    assert!(matches!(
        conflict,
        Err(ProcessError::Event {
            reason: ReconciliationReason::ConflictingIdentifiers,
            ..
        })
    ));
}

#[test]
fn tombstone_saturation_evicts_oldest_and_late_events_require_reconciliation() {
    let mut h = Harness::with(small_config(4, 2, 16));
    let settled: Vec<_> = (0..5)
        .map(|i| {
            let order = h.open(buy(100, 1), 10 + i);
            h.fill(i as u128, order, Side::Buy, 100, 1).expect("filled");
            order
        })
        .collect();
    assert_eq!(h.state.orders().counters().tombstones_evicted, 3);
    assert!(h.state.orders().tombstone(settled[4]).is_some());
    assert!(h.state.orders().tombstone(settled[0]).is_none());
    // Retained tombstone: stale. Evicted: forgotten, retained for review.
    assert_eq!(
        h.event(ExecutionEvent::PlacementTimedOut {
            client_id: settled[4]
        }),
        Ok(Outcome::Unchanged(mm_domain::NoChange::Stale))
    );
    let late = h.event(report(
        Some(settled[0]),
        10,
        mm_domain::ReportedStatus::Filled,
        1,
    ));
    assert!(matches!(
        late,
        Err(ProcessError::Event {
            reason: ReconciliationReason::ForgottenOrder,
            retained: true,
            ..
        })
    ));
    // Its venue identifier alone no longer leads anywhere: the fill waits for
    // an attribution that cannot come, and placement stays blocked.
    let orphan = h.event(fill_event(
        99,
        OrderRef::exchange(xid(10)),
        Side::Buy,
        100,
        1,
        0,
    ));
    assert_eq!(orphan, Ok(Outcome::AwaitingAttribution));
    assert_eq!(h.position(), 5);
}

#[test]
fn execution_identity_saturation_refuses_fills_instead_of_forgetting_live_identities() {
    let mut h = Harness::with(small_config(4, 4, 2));
    let order = h.open(buy(100, 10), 1);
    h.fill(1, order, Side::Buy, 100, 1).expect("fill");
    h.fill(2, order, Side::Buy, 100, 1).expect("fill");
    let before = h.state.clone();
    let third = h.fill(3, order, Side::Buy, 100, 1);
    assert_eq!(
        third,
        Err(ProcessError::Event {
            reason: ReconciliationReason::DeduplicationUncertain,
            fault: EventFault::ExecutionStoreSaturated,
            retained: true
        })
    );
    assert!(h.state.position() == before.position());
    assert!(h.state.orders() == before.orders());
    // Duplicates of pinned identities are still recognized.
    assert_eq!(
        h.fill(1, order, Side::Buy, 100, 1),
        Ok(Outcome::DuplicateExecution)
    );
}

#[test]
fn execution_identities_of_released_orders_are_evicted_oldest_first() {
    let mut h = Harness::with(small_config(4, 8, 2));
    let first = h.open(buy(100, 1), 1);
    h.fill(1, first, Side::Buy, 100, 1)
        .expect("fill and release");
    let second = h.open(buy(100, 1), 2);
    h.fill(2, second, Side::Buy, 100, 1)
        .expect("fill and release");
    let third = h.open(buy(100, 1), 3);
    h.fill(3, third, Side::Buy, 100, 1)
        .expect("evicts execution 1");
    assert_eq!(h.state.orders().counters().executions_evicted, 1);
    assert!(h.state.orders().execution(exec_id(1)).is_none());
    assert!(h.state.orders().execution(exec_id(2)).is_some());
    // The evicted identity is not proof of novelty: a replay of it is
    // refused for reconciliation, never applied a second time.
    let replayed = h.fill(1, first, Side::Buy, 100, 1);
    assert!(matches!(
        replayed,
        Err(ProcessError::Event {
            reason: ReconciliationReason::UnverifiableExecution,
            ..
        })
    ));
    assert_eq!(h.position(), 3);
}

#[test]
fn unresolved_event_saturation_is_surfaced_and_never_grows_the_store() {
    let config = TradingConfig {
        unresolved_capacity: 2,
        ..config()
    };
    let mut h = Harness::with(config);
    for n in 0..2 {
        let result = h.event(fill_event(
            n,
            OrderRef::exchange(xid(500 + n as u64)),
            Side::Buy,
            100,
            1,
            0,
        ));
        assert_eq!(result, Ok(Outcome::AwaitingAttribution));
    }
    let third = h.event(fill_event(
        9,
        OrderRef::exchange(xid(600)),
        Side::Buy,
        100,
        1,
        0,
    ));
    // Lot 04-R1: a lost event is an explicit failure (Lot 04 reported it as
    // parked, which was the defect).
    assert_eq!(
        third,
        Err(ProcessError::Event {
            reason: ReconciliationReason::StorageSaturation,
            fault: EventFault::EventLost,
            retained: false
        })
    );
    assert_eq!(h.state.reconciliation().unresolved().len(), 2);
    assert_eq!(h.state.reconciliation().counters().lost, 1);
    assert!(
        h.state
            .reconciliation()
            .required()
            .contains(ReconciliationReason::StorageSaturation)
    );
    let unknown = h.event(fill_event(
        10,
        OrderRef::client(mm_domain::ClientOrderId::from_u128(3)),
        Side::Buy,
        100,
        1,
        0,
    ));
    assert!(matches!(
        unknown,
        Err(ProcessError::Event {
            reason: ReconciliationReason::UnknownOrder,
            retained: false,
            ..
        })
    ));
    assert!(matches!(
        h.state.placement_block(),
        Some(PlacementBlock::ReconciliationRequired(_))
    ));
}

#[test]
fn every_store_has_its_configured_size_and_the_defaults_are_documented() {
    let state = TradingState::new(config()).expect("valid");
    assert_eq!(state.orders().capacity(), 4_096);
    assert_eq!(state.orders().available(), 4_096);
    assert_eq!(state.reconciliation().capacity(), 256);
    // Order of magnitude checked here; exact bytes are reported by the
    // allocation qualification.
    assert!(state.heap_bytes() > 1 << 20);
    assert!(state.heap_bytes() < 8 << 20);
    assert_eq!(
        TradingState::new(small_config(0, 1, 1)).err(),
        Some(mm_engine::orders::ConfigError::Capacity {
            name: "order capacity",
            value: 0
        })
    );
    assert!(TradingState::new(small_config(1 << 25, 1, 1)).is_err());
    let _ = OrderStatus::Open;
}
