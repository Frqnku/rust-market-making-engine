//! Candidate nonce selection. The owner must commit the selected nonce to
//! its signer-scoped journal before signing or exposing an action.

const DAY_MS: u64 = 86_400_000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NonceError {
    Exhausted,
    InvalidWindow,
    OutsideWindow,
}

/// Bound the block timestamp across the entire possible submission interval.
/// A recent local wall-clock reading alone does not establish these bounds.
#[derive(Clone, Copy, Debug)]
pub struct BlockTimeBounds {
    pub earliest_ms: u64,
    pub latest_ms: u64,
}

pub fn candidate(
    durable_high_water: Option<u64>,
    wall_ms: u64,
    block_time: BlockTimeBounds,
) -> Result<u64, NonceError> {
    if block_time.earliest_ms > block_time.latest_ms {
        return Err(NonceError::InvalidWindow);
    }
    let next = match durable_high_water {
        Some(prior) => wall_ms.max(prior.checked_add(1).ok_or(NonceError::Exhausted)?),
        None => wall_ms,
    };
    // Use a wider signed domain so near-epoch cases maintain the exclusive
    // window without saturating the lower bound to the timestamp zero.
    let lower = i128::from(block_time.latest_ms) - i128::from(2 * DAY_MS);
    let upper = i128::from(block_time.earliest_ms) + i128::from(DAY_MS);
    if i128::from(next) <= lower || i128::from(next) >= upper {
        return Err(NonceError::OutsideWindow);
    }
    Ok(next)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn regression_and_exhaustion_preserve_the_durable_floor() {
        let block = BlockTimeBounds {
            earliest_ms: 100,
            latest_ms: 200,
        };
        assert_eq!(candidate(None, 150, block), Ok(150));
        assert_eq!(candidate(Some(150), 140, block), Ok(151));
        assert_eq!(
            candidate(Some(u64::MAX), 140, block),
            Err(NonceError::Exhausted)
        );
    }

    #[test]
    fn bounds_must_hold_at_both_ends_of_the_block_interval() {
        let block = BlockTimeBounds {
            earliest_ms: 2 * DAY_MS,
            latest_ms: 2 * DAY_MS + 10_000,
        };
        assert_eq!(
            candidate(None, 10_000, block),
            Err(NonceError::OutsideWindow)
        );
        assert_eq!(candidate(None, 10_001, block), Ok(10_001));
        assert_eq!(candidate(None, 3 * DAY_MS - 1, block), Ok(3 * DAY_MS - 1));
        assert_eq!(
            candidate(None, 3 * DAY_MS, block),
            Err(NonceError::OutsideWindow)
        );
    }
}
