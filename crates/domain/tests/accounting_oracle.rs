//! Production WAC accounting against vectors computed by an independent
//! arbitrary-precision oracle (`tools/accounting_oracle.py`, Python integers
//! and fractions). Regenerate with
//! `python3 tools/accounting_oracle.py generate crates/domain/tests/fixtures/accounting-vectors.txt`.

use mm_domain::{PositionAccounting, Price, Quantity, Side, ValuationPrice};

const VECTORS: &str = include_str!("fixtures/accounting-vectors.txt");

/// A `ValuationPrice` with an arbitrary `twice_atoms`: the mid of two prices
/// summing to `twice` (both at most `u64::MAX`).
fn valuation(twice: u128) -> ValuationPrice {
    let low = (twice / 2) as u64;
    let high = u64::try_from(twice - u128::from(low)).expect("fits");
    ValuationPrice::from_mid(mm_domain::MidPrice::between(
        Price::from_atoms(low).expect("positive"),
        Price::from_atoms(high).expect("positive"),
    ))
}

fn evaluate(fills: &[(Side, u64, u64)], twice: u128) -> Vec<String> {
    let mut state = PositionAccounting::FLAT;
    for &(side, price, qty) in fills {
        match state.after_fill(
            side,
            Price::from_atoms(price).expect("positive"),
            Quantity::from_atoms(qty),
        ) {
            Ok((next, _)) => state = next,
            Err(_) => return vec!["OVERFLOW".to_owned(); 4],
        }
    }
    let unrealized = state
        .unrealized(valuation(twice))
        .map_or("OVERFLOW".to_owned(), |p| p.atoms().to_string());
    vec![
        state.quantity().atoms().to_string(),
        state.entry_cost().atoms().to_string(),
        state.realized().atoms().to_string(),
        unrealized,
    ]
}

#[test]
fn production_accounting_matches_the_arbitrary_precision_oracle() {
    let mut count = 0;
    for line in VECTORS.lines().filter(|line| !line.trim().is_empty()) {
        let fields: Vec<&str> = line.trim().split(';').collect();
        let (name, encoded, twice) = (fields[0], fields[1], fields[2]);
        let fills: Vec<(Side, u64, u64)> = encoded
            .split(',')
            .map(|item| {
                let parts: Vec<&str> = item.split(':').collect();
                let side = if parts[0] == "B" {
                    Side::Buy
                } else {
                    Side::Sell
                };
                (
                    side,
                    parts[1].parse().expect("u64"),
                    parts[2].parse().expect("u64"),
                )
            })
            .collect();
        let expected: Vec<String> = fields[3..].iter().map(|s| (*s).to_owned()).collect();
        let actual = evaluate(&fills, twice.parse().expect("u128"));
        assert_eq!(actual, expected, "vector {name}");
        count += 1;
    }
    assert_eq!(count, 72);
}
