//! Write-ahead journal qualification adapter: ordering, bounded capacity,
//! replay of duplicate and contradictory events, and refusal of gaps.

mod support;

use mm_domain::{ReportedStatus, Side};
use mm_engine::journal::{JournalError, ReplayError};
use mm_engine::{
    ExecutionEvent, Input, JournalEntry, JournalRecord, JournaledState, OrderRef, replay,
};
use support::*;

fn scenario() -> Vec<Input> {
    let client = mm_domain::ClientOrderId::new(session(), 1);
    vec![
        Input::Place(buy(100, 10)),
        Input::Execution(ExecutionEvent::Acknowledged {
            client_id: client,
            exchange_id: xid(5),
        }),
        Input::Execution(fill_event(
            1,
            OrderRef::client(client),
            Side::Buy,
            100,
            4,
            3,
        )),
        // Duplicate.
        Input::Execution(fill_event(
            1,
            OrderRef::client(client),
            Side::Buy,
            100,
            4,
            3,
        )),
        // Contradictory payload for the same execution.
        Input::Execution(fill_event(
            1,
            OrderRef::client(client),
            Side::Buy,
            101,
            4,
            3,
        )),
        // Contradictory terminal report.
        Input::Execution(report(Some(client), 5, ReportedStatus::Filled, 9)),
        Input::Place(sell(100, 1)),
    ]
}

#[test]
fn replay_reproduces_state_and_results_including_refusals() {
    let mut writer = JournaledState::new(config(), 16).expect("valid");
    let mut live = Vec::new();
    for input in scenario() {
        live.push(writer.submit(input).expect("room"));
    }
    assert!(
        live[4].is_err() && live[5].is_err(),
        "contradictions refused"
    );
    assert!(live[6].is_err(), "placement blocked after them");
    let records = writer.journal.records();
    assert_eq!(
        records.iter().map(|r| r.sequence).collect::<Vec<_>>(),
        (1..=7).collect::<Vec<_>>()
    );
    let (state, results) = replay(config(), records).expect("replays");
    assert!(state == writer.state);
    assert_eq!(results, live);
    // Twice, for determinism of the replay itself.
    let (again, _) = replay(config(), records).expect("replays");
    assert!(again == state);
}

#[test]
fn a_full_journal_refuses_the_input_unprocessed() {
    let mut writer = JournaledState::new(config(), 1).expect("valid");
    assert!(writer.submit(Input::Place(buy(100, 1))).is_ok());
    assert_eq!(
        writer.submit(Input::Place(buy(100, 1))),
        Err(JournalError::Full)
    );
    assert_eq!(writer.state.orders().retained(), 1);
}

#[test]
fn gaps_and_reordering_make_a_journal_ineligible() {
    let records: Vec<JournalRecord> = scenario()
        .into_iter()
        .zip(1_u64..)
        .map(|(input, sequence)| JournalRecord {
            sequence,
            entry: JournalEntry::Input(input),
        })
        .collect();
    let mut gap = records.clone();
    gap.remove(2);
    assert_eq!(
        replay(config(), &gap).err(),
        Some(ReplayError::SequenceGap {
            expected: 3,
            found: 4
        })
    );
    let mut swapped = records;
    swapped.swap(0, 1);
    assert!(replay(config(), &swapped).is_err());
}
