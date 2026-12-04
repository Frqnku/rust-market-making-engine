mod risk_support;

use mm_domain::Side;
use mm_engine::GenerationGate;
use mm_engine::risk::{JournalLimits, Rejection, RiskEngine};
use risk_support::{activate, money, place, qty, qty_wide, rate, settings, time};
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

#[test]
fn exact_oracle_exercises_the_real_journal_and_permit_boundary() {
    let vectors = include_str!("fixtures/risk-vectors.txt");
    let mut count = 0;
    for line in vectors.lines() {
        let Some(kind) = line.chars().next().filter(|kind| matches!(kind, 'A' | 'T')) else {
            continue;
        };
        count += 1;
        let fields: Vec<_> = line.split_ascii_whitespace().collect();
        let number = |column: usize| u64::from_str(fields[column]).unwrap();
        let (trading, mut risk, mut journal) = settings();
        if kind == 'A' {
            risk.max_long = qty_wide(u128::from(number(1)));
            risk.max_short = qty_wide(u128::from(number(2)));
            risk.max_order_quantity = qty(number(3));
            risk.max_order_notional = money(i128::from(number(4)));
            risk.max_outstanding_notional = money(i128::from(number(5)));
            risk.max_retained = usize::try_from(number(6)).unwrap();
            risk.max_per_side = 1;
            risk.requests.exposure = rate(u32::try_from(number(7)).unwrap(), 10);
            journal = JournalLimits::new(
                journal.facts,
                usize::try_from(number(8)).unwrap(),
                journal.cancellation_attempts,
                journal.emergency_attempts,
            );
        } else {
            risk.permit_lifetime = Duration::from_nanos(number(2));
            risk.max_market_age = Duration::from_nanos(u64::MAX);
            risk.max_valuation_age = Duration::from_nanos(u64::MAX);
            risk.max_private_age = Duration::from_nanos(u64::MAX);
        }
        let gate = Arc::new(GenerationGate::new());
        let mut engine = RiskEngine::new(trading, risk, journal, Arc::clone(&gate)).unwrap();
        activate(&mut engine, &gate);
        if kind == 'A' {
            for (side, price, size, expected) in [
                (Side::Buy, 990, number(9), fields[11]),
                (Side::Sell, 1010, number(10), fields[12]),
            ] {
                match engine.authorize(place(side, price, size), time(2)) {
                    Ok(permit) => {
                        assert_eq!(expected, "accepted", "{line}");
                        let _ = engine.consume(permit, time(2)).unwrap();
                    }
                    Err(reason) => assert_eq!(format!("{reason:?}"), expected, "{line}"),
                }
            }
        } else {
            let permit = engine.authorize(place(Side::Buy, 990, 1), time(number(1)));
            match fields[4] {
                "overflow" => assert_eq!(permit.unwrap_err(), Rejection::Arithmetic, "{line}"),
                "expired" => assert_eq!(
                    engine
                        .consume(permit.unwrap(), time(number(3)))
                        .unwrap_err(),
                    Rejection::Expired,
                    "{line}"
                ),
                "valid" => assert!(
                    engine.consume(permit.unwrap(), time(number(3))).is_ok(),
                    "{line}"
                ),
                _ => unreachable!(),
            }
        }
        engine.verify_replay().unwrap();
    }
    assert_eq!(count, 139);
}
