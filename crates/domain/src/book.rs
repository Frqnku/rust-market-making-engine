//! L2 book levels and the structural invariant of a complete book snapshot.

use crate::{InstrumentId, Price, Quantity, UnixMillis};
use std::cmp::Ordering;
use std::fmt;

/// Maximum number of levels per side, shared by the feed configuration, the
/// venue adapter, the capture format and the order book. Deeper data is
/// refused, never truncated.
pub const MAX_BOOK_DEPTH: usize = 64;

/// One aggregated price level.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BookLevel {
    pub price: Price,
    pub quantity: Quantity,
    pub order_count: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BookSide {
    Bids,
    Asks,
}

impl BookSide {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Bids => "bids",
            Self::Asks => "asks",
        }
    }
}

/// A structural rule a book snapshot breaks. `index` is the level position
/// within its side, starting at 0.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BookInvariantError {
    DepthExceeded {
        side: BookSide,
        count: usize,
    },
    ZeroQuantity {
        side: BookSide,
        index: usize,
    },
    ZeroOrderCount {
        side: BookSide,
        index: usize,
    },
    /// Bids must strictly descend and asks strictly ascend.
    Unordered {
        side: BookSide,
        index: usize,
    },
    /// The level repeats the price of the level before it.
    DuplicatePrice {
        side: BookSide,
        index: usize,
    },
    /// The best bid is above the best ask.
    Crossed,
    /// The best bid equals the best ask.
    Locked,
}

impl fmt::Display for BookInvariantError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::DepthExceeded { side, count } => write!(
                f,
                "{} hold {count} levels, above the maximum of {MAX_BOOK_DEPTH}",
                side.as_str()
            ),
            Self::ZeroQuantity { side, index } => {
                write!(f, "{} level {index} has a zero quantity", side.as_str())
            }
            Self::ZeroOrderCount { side, index } => {
                write!(f, "{} level {index} has a zero order count", side.as_str())
            }
            Self::Unordered { side, index } => {
                write!(f, "{} level {index} is out of order", side.as_str())
            }
            Self::DuplicatePrice { side, index } => {
                write!(f, "{} level {index} repeats a price", side.as_str())
            }
            Self::Crossed => f.write_str("book is crossed"),
            Self::Locked => f.write_str("book is locked"),
        }
    }
}

impl std::error::Error for BookInvariantError {}

/// Checks one side. `next` is the ordering each price must have relative to
/// the price before it.
fn check_side(
    side: BookSide,
    levels: &[BookLevel],
    next: Ordering,
) -> Result<(), BookInvariantError> {
    if levels.len() > MAX_BOOK_DEPTH {
        return Err(BookInvariantError::DepthExceeded {
            side,
            count: levels.len(),
        });
    }
    let mut previous: Option<Price> = None;
    for (index, level) in levels.iter().enumerate() {
        if level.quantity.is_zero() {
            return Err(BookInvariantError::ZeroQuantity { side, index });
        }
        if level.order_count == 0 {
            return Err(BookInvariantError::ZeroOrderCount { side, index });
        }
        if let Some(previous) = previous {
            match level.price.cmp(&previous) {
                ordering if ordering == next => {}
                Ordering::Equal => return Err(BookInvariantError::DuplicatePrice { side, index }),
                _ => return Err(BookInvariantError::Unordered { side, index }),
            }
        }
        previous = Some(level.price);
    }
    Ok(())
}

/// The structural rules of a complete L2 snapshot, defined once:
///
/// - each side holds at most [`MAX_BOOK_DEPTH`] levels (checked before any
///   level is read);
/// - every level has a positive quantity and order count (the price is
///   positive by type);
/// - bids strictly descend and asks strictly ascend, so prices are unique;
/// - the best bid is strictly below the best ask.
///
/// Empty and one-sided books are structurally valid. Allocates nothing.
pub fn check_book_sides(bids: &[BookLevel], asks: &[BookLevel]) -> Result<(), BookInvariantError> {
    check_side(BookSide::Bids, bids, Ordering::Less)?;
    check_side(BookSide::Asks, asks, Ordering::Greater)?;
    match (bids.first(), asks.first()) {
        (Some(bid), Some(ask)) => match bid.price.cmp(&ask.price) {
            Ordering::Less => Ok(()),
            Ordering::Equal => Err(BookInvariantError::Locked),
            Ordering::Greater => Err(BookInvariantError::Crossed),
        },
        _ => Ok(()),
    }
}

/// Complete venue-published depth for one instrument at a point in time,
/// proven to satisfy [`check_book_sides`].
///
/// The fields are private: the only constructors check the invariant, and no
/// method can change a side afterwards.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ValidatedBookSnapshot {
    instrument: InstrumentId,
    exchange_time: UnixMillis,
    bids: Vec<BookLevel>,
    asks: Vec<BookLevel>,
}

impl ValidatedBookSnapshot {
    /// Heap retained by this snapshot, including spare vector capacity.
    pub fn heap_bytes(&self) -> u64 {
        (self.bids.capacity() as u64)
            .saturating_add(self.asks.capacity() as u64)
            .saturating_mul(size_of::<BookLevel>() as u64)
    }

    /// Takes ownership of both sides after checking them.
    pub fn new(
        instrument: InstrumentId,
        exchange_time: UnixMillis,
        bids: Vec<BookLevel>,
        asks: Vec<BookLevel>,
    ) -> Result<Self, BookInvariantError> {
        check_book_sides(&bids, &asks)?;
        Ok(Self {
            instrument,
            exchange_time,
            bids,
            asks,
        })
    }

    /// Checks borrowed sides, then copies them into exactly sized vectors.
    /// Nothing is allocated when the check fails, and an empty side
    /// allocates nothing.
    pub fn from_slices(
        instrument: InstrumentId,
        exchange_time: UnixMillis,
        bids: &[BookLevel],
        asks: &[BookLevel],
    ) -> Result<Self, BookInvariantError> {
        check_book_sides(bids, asks)?;
        Ok(Self {
            instrument,
            exchange_time,
            bids: bids.to_vec(),
            asks: asks.to_vec(),
        })
    }

    pub const fn instrument(&self) -> InstrumentId {
        self.instrument
    }

    /// Venue time of the snapshot. Metadata only: freshness uses local
    /// monotonic receipt time.
    pub const fn exchange_time(&self) -> UnixMillis {
        self.exchange_time
    }

    /// Bids, best first.
    pub fn bids(&self) -> &[BookLevel] {
        &self.bids
    }

    /// Asks, best first.
    pub fn asks(&self) -> &[BookLevel] {
        &self.asks
    }

    pub fn is_two_sided(&self) -> bool {
        !self.bids.is_empty() && !self.asks.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::{
        BookInvariantError, BookLevel, BookSide, MAX_BOOK_DEPTH, ValidatedBookSnapshot,
        check_book_sides,
    };
    use crate::{InstrumentId, Price, Quantity, UnixMillis};

    fn level(price: u64) -> BookLevel {
        BookLevel {
            price: Price::from_atoms(price).expect("positive"),
            quantity: Quantity::from_atoms(1),
            order_count: 1,
        }
    }

    fn side(prices: impl IntoIterator<Item = u64>) -> Vec<BookLevel> {
        prices.into_iter().map(level).collect()
    }

    fn bids(depth: usize) -> Vec<BookLevel> {
        side((0..depth as u64).map(|i| 10_000 - i))
    }

    fn asks(depth: usize) -> Vec<BookLevel> {
        side((0..depth as u64).map(|i| 10_001 + i))
    }

    fn snapshot(
        bids: Vec<BookLevel>,
        asks: Vec<BookLevel>,
    ) -> Result<ValidatedBookSnapshot, BookInvariantError> {
        ValidatedBookSnapshot::new(
            InstrumentId::new(1).expect("nonzero"),
            UnixMillis::new(5),
            bids,
            asks,
        )
    }

    #[test]
    fn ordered_books_of_every_supported_depth_are_valid() {
        for depth in [0, 1, 5, 20, MAX_BOOK_DEPTH] {
            let book = snapshot(bids(depth), asks(depth)).expect("valid");
            assert_eq!(book.bids().len(), depth);
            assert_eq!(book.asks().len(), depth);
            assert_eq!(book.is_two_sided(), depth > 0);
            assert_eq!(book.exchange_time(), UnixMillis::new(5));
            assert_eq!(book.instrument().get(), 1);
        }
    }

    #[test]
    fn empty_and_one_sided_books_are_structurally_valid() {
        for (bid_depth, ask_depth) in [(0, 0), (3, 0), (0, 3)] {
            let book = snapshot(bids(bid_depth), asks(ask_depth)).expect("valid");
            assert!(!book.is_two_sided());
        }
    }

    #[test]
    fn deeper_sides_are_refused_before_any_level_is_read() {
        for depth in [MAX_BOOK_DEPTH + 1, 1_024] {
            assert_eq!(
                check_book_sides(&bids(depth), &[]),
                Err(BookInvariantError::DepthExceeded {
                    side: BookSide::Bids,
                    count: depth
                })
            );
            // An unordered deep side still reports depth first.
            let mut deep = asks(depth);
            deep.reverse();
            assert_eq!(
                check_book_sides(&[], &deep),
                Err(BookInvariantError::DepthExceeded {
                    side: BookSide::Asks,
                    count: depth
                })
            );
        }
    }

    #[test]
    fn unordered_and_duplicate_prices_are_refused_with_their_position() {
        let cases = [
            (
                side([10, 11]),
                vec![],
                BookInvariantError::Unordered {
                    side: BookSide::Bids,
                    index: 1,
                },
            ),
            (
                side([12, 10, 11]),
                vec![],
                BookInvariantError::Unordered {
                    side: BookSide::Bids,
                    index: 2,
                },
            ),
            (
                vec![],
                side([21, 20]),
                BookInvariantError::Unordered {
                    side: BookSide::Asks,
                    index: 1,
                },
            ),
            (
                side([10, 10]),
                vec![],
                BookInvariantError::DuplicatePrice {
                    side: BookSide::Bids,
                    index: 1,
                },
            ),
            (
                vec![],
                side([20, 21, 21]),
                BookInvariantError::DuplicatePrice {
                    side: BookSide::Asks,
                    index: 2,
                },
            ),
        ];
        for (bids, asks, expected) in cases {
            assert_eq!(check_book_sides(&bids, &asks), Err(expected));
            assert_eq!(snapshot(bids, asks), Err(expected));
        }
    }

    #[test]
    fn crossed_and_locked_books_are_refused() {
        assert_eq!(
            check_book_sides(&side([11]), &side([10])),
            Err(BookInvariantError::Crossed)
        );
        assert_eq!(
            check_book_sides(&side([10]), &side([10])),
            Err(BookInvariantError::Locked)
        );
        // Deeper levels may interleave only if the top is uncrossed; the
        // top-of-book rule is what defines crossing for an ordered book.
        assert_eq!(check_book_sides(&side([10, 9]), &side([11, 12])), Ok(()));
    }

    #[test]
    fn zero_quantity_and_order_count_are_refused() {
        let mut zero_quantity = side([10, 9]);
        zero_quantity[1].quantity = Quantity::from_atoms(0);
        assert_eq!(
            check_book_sides(&zero_quantity, &[]),
            Err(BookInvariantError::ZeroQuantity {
                side: BookSide::Bids,
                index: 1
            })
        );
        let mut zero_count = side([11]);
        zero_count[0].order_count = 0;
        assert_eq!(
            check_book_sides(&[], &zero_count),
            Err(BookInvariantError::ZeroOrderCount {
                side: BookSide::Asks,
                index: 0
            })
        );
        // A zero price cannot be represented at all.
        assert_eq!(Price::from_atoms(0), None);
    }

    #[test]
    fn from_slices_copies_into_exactly_sized_vectors() {
        let book = ValidatedBookSnapshot::from_slices(
            InstrumentId::new(2).expect("nonzero"),
            UnixMillis::new(9),
            &bids(3),
            &[],
        )
        .expect("valid");
        assert_eq!(book.bids(), bids(3).as_slice());
        assert!(book.asks().is_empty());
        assert_eq!(
            ValidatedBookSnapshot::from_slices(
                InstrumentId::new(2).expect("nonzero"),
                UnixMillis::new(9),
                &side([5]),
                &side([5]),
            ),
            Err(BookInvariantError::Locked)
        );
    }

    #[test]
    fn errors_name_the_rule() {
        assert_eq!(
            BookInvariantError::DepthExceeded {
                side: BookSide::Asks,
                count: 65
            }
            .to_string(),
            "asks hold 65 levels, above the maximum of 64"
        );
        assert_eq!(BookInvariantError::Locked.to_string(), "book is locked");
    }
}
