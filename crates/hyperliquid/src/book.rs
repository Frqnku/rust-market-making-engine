//! Decoding and validation of one `l2Book` payload.
//!
//! Levels are converted to fixed point while they are decoded, straight into a
//! preallocated [`BookBuffer`]. Wire strings are borrowed from the receive
//! buffer, so a well-formed message is decoded without heap allocation.

use crate::decimal::{DecimalError, parse_atoms};
use mm_domain::{
    BookInvariantError, BookLevel, InstrumentId, MAX_BOOK_DEPTH, Price, Quantity, UnixMillis,
    ValidatedBookSnapshot, check_book_sides,
};
use serde::Deserialize;
use serde::de::value::MapAccessDeserializer;
use serde::de::{DeserializeSeed, Deserializer, Error as _, IgnoredAny, MapAccess, SeqAccess};
use std::borrow::Cow;
use std::fmt;

/// Reusable normalization storage with a fixed depth per side.
#[derive(Debug)]
pub struct BookBuffer {
    exchange_time: UnixMillis,
    bids: Vec<BookLevel>,
    asks: Vec<BookLevel>,
    max_depth: usize,
}

impl BookBuffer {
    /// Holds at most `max_depth` levels per side, and never more than
    /// [`MAX_BOOK_DEPTH`]: a deeper side is refused while decoding.
    pub fn with_depth(max_depth: usize) -> Self {
        let max_depth = max_depth.min(MAX_BOOK_DEPTH);
        Self {
            exchange_time: UnixMillis::new(0),
            bids: Vec::with_capacity(max_depth),
            asks: Vec::with_capacity(max_depth),
            max_depth,
        }
    }

    pub fn exchange_time(&self) -> UnixMillis {
        self.exchange_time
    }

    pub fn bids(&self) -> &[BookLevel] {
        &self.bids
    }

    pub fn asks(&self) -> &[BookLevel] {
        &self.asks
    }

    /// Structural identity: both ordered sides, including order counts.
    pub fn same_levels(&self, other: &Self) -> bool {
        self.bids == other.bids && self.asks == other.asks
    }

    /// Copies the levels into an owned, validated snapshot with exactly sized
    /// storage. This is the one level copy between the wire and the
    /// consumers. The domain constructor re-checks the structural invariant
    /// on the way; it fails only if [`validate_book`] was skipped.
    pub fn to_snapshot(
        &self,
        instrument: InstrumentId,
    ) -> Result<ValidatedBookSnapshot, BookInvariantError> {
        ValidatedBookSnapshot::from_slices(instrument, self.exchange_time, &self.bids, &self.asks)
    }

    fn clear(&mut self) {
        self.exchange_time = UnixMillis::new(0);
        self.bids.clear();
        self.asks.clear();
    }
}

/// Fields of a payload that the source checks against its subscription.
#[derive(Debug, Eq, PartialEq)]
pub struct BookHeader<'a> {
    pub coin: Cow<'a, str>,
    /// The venue marks `fast` stream payloads with `"fast": true`.
    pub fast: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum BookError {
    /// Invalid JSON, a wrong JSON type, or a missing or repeated field.
    Malformed(String),
    SideCount,
    DepthExceeded,
    Price(DecimalError),
    Size(DecimalError),
    ZeroPrice,
    ZeroSize,
    OrderCount,
    SizePrecision,
    Unsorted,
    DuplicateLevel,
    /// The best bid reaches or exceeds the best ask.
    CrossedOrLocked,
}

impl fmt::Display for BookError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Malformed(detail) => write!(f, "malformed book: {detail}"),
            Self::SideCount => f.write_str("book does not have exactly two sides"),
            Self::DepthExceeded => f.write_str("a side exceeds the depth limit"),
            Self::Price(error) => write!(f, "invalid price: {error}"),
            Self::Size(error) => write!(f, "invalid size: {error}"),
            Self::ZeroPrice => f.write_str("zero price"),
            Self::ZeroSize => f.write_str("zero size"),
            Self::OrderCount => f.write_str("order count is not a positive u32"),
            Self::SizePrecision => f.write_str("size exceeds the instrument size precision"),
            Self::Unsorted => f.write_str("a side is not strictly ordered"),
            Self::DuplicateLevel => f.write_str("a side repeats a price level"),
            Self::CrossedOrLocked => f.write_str("book is crossed or locked"),
        }
    }
}

impl std::error::Error for BookError {}

#[derive(Deserialize)]
#[serde(field_identifier, rename_all = "lowercase")]
enum Field {
    Coin,
    Time,
    Levels,
    Fast,
    #[serde(other)]
    Unknown,
}

#[derive(Deserialize)]
struct Text<'a>(#[serde(borrow)] Cow<'a, str>);

#[derive(Deserialize)]
struct WireLevel<'a> {
    #[serde(borrow)]
    px: Cow<'a, str>,
    #[serde(borrow)]
    sz: Cow<'a, str>,
    n: u64,
}

impl WireLevel<'_> {
    fn normalize(&self) -> Result<BookLevel, BookError> {
        let price = Price::from_atoms(parse_atoms(&self.px).map_err(BookError::Price)?)
            .ok_or(BookError::ZeroPrice)?;
        let quantity = Quantity::from_atoms(parse_atoms(&self.sz).map_err(BookError::Size)?);
        if quantity.is_zero() {
            return Err(BookError::ZeroSize);
        }
        let order_count = u32::try_from(self.n)
            .ok()
            .filter(|&count| count > 0)
            .ok_or(BookError::OrderCount)?;
        Ok(BookLevel {
            price,
            quantity,
            order_count,
        })
    }
}

/// A level that must be a JSON object. A derived struct alone would also accept
/// a positional array.
struct ObjectLevel<'a>(WireLevel<'a>);

impl<'de: 'a, 'a> Deserialize<'de> for ObjectLevel<'a> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = ObjectLevel<'de>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a level object")
            }

            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                WireLevel::deserialize(MapAccessDeserializer::new(map)).map(ObjectLevel)
            }
        }
        deserializer.deserialize_map(Visitor)
    }
}

/// Carries a typed fault out of serde, whose errors are format-specific.
fn reject<E: serde::de::Error>(fault: &mut Option<BookError>, error: BookError) -> E {
    *fault = Some(error);
    E::custom("rejected book")
}

struct SideSeed<'a> {
    levels: &'a mut Vec<BookLevel>,
    max_depth: usize,
    fault: &'a mut Option<BookError>,
}

impl<'de> DeserializeSeed<'de> for SideSeed<'_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_seq(self)
    }
}

impl<'de> serde::de::Visitor<'de> for SideSeed<'_> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an array of levels")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        while let Some(ObjectLevel(level)) = seq.next_element()? {
            // Checked before the push, so the buffer never grows.
            if self.levels.len() == self.max_depth {
                return Err(reject(self.fault, BookError::DepthExceeded));
            }
            match level.normalize() {
                Ok(level) => self.levels.push(level),
                Err(error) => return Err(reject(self.fault, error)),
            }
        }
        Ok(())
    }
}

struct SidesSeed<'a> {
    buffer: &'a mut BookBuffer,
    fault: &'a mut Option<BookError>,
}

impl<'de> DeserializeSeed<'de> for SidesSeed<'_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_seq(self)
    }
}

impl<'de> serde::de::Visitor<'de> for SidesSeed<'_> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the bid and ask sides")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        let Self { buffer, fault } = self;
        let max_depth = buffer.max_depth;
        for levels in [&mut buffer.bids, &mut buffer.asks] {
            let side = SideSeed {
                levels,
                max_depth,
                fault: &mut *fault,
            };
            if seq.next_element_seed(side)?.is_none() {
                return Err(reject(fault, BookError::SideCount));
            }
        }
        if seq.next_element::<IgnoredAny>()?.is_some() {
            return Err(reject(fault, BookError::SideCount));
        }
        Ok(())
    }
}

struct DataSeed<'a> {
    buffer: &'a mut BookBuffer,
    fault: &'a mut Option<BookError>,
}

impl<'de> DeserializeSeed<'de> for DataSeed<'_> {
    type Value = BookHeader<'de>;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_map(self)
    }
}

impl<'de> serde::de::Visitor<'de> for DataSeed<'_> {
    type Value = BookHeader<'de>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a book object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut coin = None;
        let mut time = None;
        let mut levels = false;
        let mut fast = None;
        while let Some(field) = map.next_key::<Field>()? {
            match field {
                Field::Coin if coin.is_none() => coin = Some(map.next_value::<Text<'de>>()?.0),
                Field::Time if time.is_none() => time = Some(map.next_value::<u64>()?),
                Field::Levels if !levels => {
                    map.next_value_seed(SidesSeed {
                        buffer: &mut *self.buffer,
                        fault: &mut *self.fault,
                    })?;
                    levels = true;
                }
                Field::Fast if fast.is_none() => fast = Some(map.next_value::<bool>()?),
                Field::Unknown => {
                    map.next_value::<IgnoredAny>()?;
                }
                Field::Coin => return Err(A::Error::duplicate_field("coin")),
                Field::Time => return Err(A::Error::duplicate_field("time")),
                Field::Levels => return Err(A::Error::duplicate_field("levels")),
                Field::Fast => return Err(A::Error::duplicate_field("fast")),
            }
        }
        if !levels {
            return Err(A::Error::missing_field("levels"));
        }
        let time = time.ok_or_else(|| A::Error::missing_field("time"))?;
        self.buffer.exchange_time = UnixMillis::new(time);
        Ok(BookHeader {
            coin: coin.ok_or_else(|| A::Error::missing_field("coin"))?,
            fast: fast.unwrap_or(false),
        })
    }
}

/// Decodes and converts the `data` object of an `l2Book` message.
///
/// The buffer is cleared first. On error its content is partial and must not be
/// used. Cross-level invariants are checked by [`validate_book`].
pub fn decode_book<'a>(
    data: &'a str,
    buffer: &mut BookBuffer,
) -> Result<BookHeader<'a>, BookError> {
    buffer.clear();
    let mut fault = None;
    let mut deserializer = serde_json::Deserializer::from_str(data);
    let seed = DataSeed {
        buffer,
        fault: &mut fault,
    };
    let result = seed
        .deserialize(&mut deserializer)
        .and_then(|header| deserializer.end().map(|()| header));
    result.map_err(|error| fault.unwrap_or_else(|| BookError::Malformed(error.to_string())))
}

impl From<BookInvariantError> for BookError {
    fn from(error: BookInvariantError) -> Self {
        match error {
            BookInvariantError::DepthExceeded { .. } => Self::DepthExceeded,
            BookInvariantError::ZeroQuantity { .. } => Self::ZeroSize,
            BookInvariantError::ZeroOrderCount { .. } => Self::OrderCount,
            BookInvariantError::Unordered { .. } => Self::Unsorted,
            BookInvariantError::DuplicatePrice { .. } => Self::DuplicateLevel,
            BookInvariantError::Crossed | BookInvariantError::Locked => Self::CrossedOrLocked,
        }
    }
}

/// Checks size precision (venue metadata), then the domain structural rules:
/// depth, positive fields, strict side ordering and an uncrossed, unlocked
/// top. An empty side is structurally valid and leaves the snapshot
/// non-quotable.
pub fn validate_book(book: &BookBuffer, size_step_atoms: u64) -> Result<(), BookError> {
    let precise = book.bids.iter().chain(&book.asks).all(|level| {
        level
            .quantity
            .atoms()
            .checked_rem(size_step_atoms)
            .is_some_and(|remainder| remainder == 0)
    });
    if !precise {
        return Err(BookError::SizePrecision);
    }
    check_book_sides(&book.bids, &book.asks).map_err(BookError::from)
}

#[cfg(test)]
mod tests {
    use super::{BookBuffer, BookError, decode_book, validate_book};
    use crate::decimal::DecimalError;
    use mm_domain::{BookInvariantError, InstrumentId, MAX_BOOK_DEPTH};
    use std::borrow::Cow;

    const STEP: u64 = 10;

    fn level(px: &str, sz: &str, n: &str) -> String {
        format!(r#"{{"px":"{px}","sz":"{sz}","n":{n}}}"#)
    }

    fn book(bids: &[(&str, &str)], asks: &[(&str, &str)]) -> String {
        let side = |levels: &[(&str, &str)]| {
            levels
                .iter()
                .map(|(px, sz)| level(px, sz, "1"))
                .collect::<Vec<_>>()
                .join(",")
        };
        format!(
            r#"{{"coin":"BTC","time":1700000000000,"levels":[[{}],[{}]]}}"#,
            side(bids),
            side(asks)
        )
    }

    fn decode_and_validate(data: &str) -> Result<BookBuffer, BookError> {
        let mut buffer = BookBuffer::with_depth(4);
        decode_book(data, &mut buffer)?;
        validate_book(&buffer, STEP)?;
        Ok(buffer)
    }

    fn rejection(data: &str) -> BookError {
        decode_and_validate(data).expect_err(data)
    }

    #[test]
    fn normalizes_a_full_book_exactly() {
        let data = book(
            &[("60475.0", "0.0136"), ("60471.0", "0.00059")],
            &[("60480.5", "1.5")],
        );
        let mut buffer = BookBuffer::with_depth(4);
        let header = decode_book(&data, &mut buffer).expect("valid");
        assert!(matches!(header.coin, Cow::Borrowed("BTC")));
        assert!(!header.fast);
        assert_eq!(validate_book(&buffer, STEP), Ok(()));
        let snapshot = buffer
            .to_snapshot(InstrumentId::new(1).expect("nonzero"))
            .expect("validated");
        assert_eq!(snapshot.exchange_time().get(), 1_700_000_000_000);
        assert_eq!(snapshot.bids().len(), 2);
        assert_eq!(snapshot.bids()[0].price.atoms(), 60_475_000_000);
        assert_eq!(snapshot.bids()[0].quantity.atoms(), 13_600);
        assert_eq!(snapshot.bids()[1].quantity.atoms(), 590);
        assert_eq!(snapshot.asks()[0].price.atoms(), 60_480_500_000);
        assert_eq!(snapshot.asks()[0].order_count, 1);
    }

    #[test]
    fn the_buffer_never_exceeds_the_shared_book_depth() {
        let prices: Vec<String> = (0..65).map(|i| (10_000 - i).to_string()).collect();
        let side: Vec<(&str, &str)> = prices.iter().map(|price| (price.as_str(), "1")).collect();
        // A configuration above the shared depth is clamped, never widened.
        let mut buffer = BookBuffer::with_depth(1_024);
        assert_eq!(buffer.max_depth, MAX_BOOK_DEPTH);
        decode_book(&book(&side[..64], &[]), &mut buffer).expect("64 levels");
        assert_eq!(validate_book(&buffer, 1), Ok(()));
        assert_eq!(buffer.bids().len(), 64);
        assert_eq!(
            decode_book(&book(&side, &[]), &mut buffer).map(drop),
            Err(BookError::DepthExceeded)
        );
        assert_eq!(buffer.bids.capacity(), MAX_BOOK_DEPTH);
    }

    #[test]
    fn domain_rule_violations_keep_their_adapter_errors() {
        use mm_domain::BookSide;
        for (domain, adapter) in [
            (
                BookInvariantError::DepthExceeded {
                    side: BookSide::Bids,
                    count: 65,
                },
                BookError::DepthExceeded,
            ),
            (
                BookInvariantError::ZeroQuantity {
                    side: BookSide::Asks,
                    index: 0,
                },
                BookError::ZeroSize,
            ),
            (
                BookInvariantError::ZeroOrderCount {
                    side: BookSide::Asks,
                    index: 0,
                },
                BookError::OrderCount,
            ),
            (BookInvariantError::Crossed, BookError::CrossedOrLocked),
            (BookInvariantError::Locked, BookError::CrossedOrLocked),
        ] {
            assert_eq!(BookError::from(domain), adapter);
        }
    }

    #[test]
    fn accepts_empty_sides() {
        for (bids, asks) in [
            (&[][..], &[("2", "1")][..]),
            (&[("1", "1")][..], &[][..]),
            (&[][..], &[][..]),
        ] {
            let buffer = decode_and_validate(&book(bids, asks)).expect("structurally valid");
            assert_eq!(
                (buffer.bids().len(), buffer.asks().len()),
                (bids.len(), asks.len())
            );
        }
    }

    #[test]
    fn ignores_extra_fields_and_reads_the_fast_marker() {
        let data = r#"{"extra":{"a":[1]},"levels":[[{"px":"1","sz":"1","n":2,"z":null}],[]],
            "time":5,"fast":true,"coin":"BTC"}"#;
        let mut buffer = BookBuffer::with_depth(4);
        let header = decode_book(data, &mut buffer).expect("valid");
        assert!(header.fast);
        assert_eq!(buffer.bids()[0].order_count, 2);
    }

    #[test]
    fn escaped_text_is_decoded() {
        let data = r#"{"coin":"BTC","time":5,"levels":[[{"px":"1","sz":"1","n":1}],[]]}"#;
        let mut buffer = BookBuffer::with_depth(4);
        let header = decode_book(data, &mut buffer).expect("valid");
        assert_eq!(header.coin, "BTC");
        assert_eq!(buffer.bids()[0].price.atoms(), 1_000_000);
    }

    #[test]
    fn rejects_crossed_locked_unordered_and_duplicate_books() {
        assert_eq!(
            rejection(&book(&[("2", "1")], &[("1", "1")])),
            BookError::CrossedOrLocked
        );
        assert_eq!(
            rejection(&book(&[("2", "1")], &[("2", "1")])),
            BookError::CrossedOrLocked
        );
        assert_eq!(
            rejection(&book(&[("1", "1"), ("2", "1")], &[])),
            BookError::Unsorted
        );
        assert_eq!(
            rejection(&book(&[], &[("2", "1"), ("1", "1")])),
            BookError::Unsorted
        );
        assert_eq!(
            rejection(&book(&[("2", "1"), ("2.0", "3")], &[])),
            BookError::DuplicateLevel
        );
        assert_eq!(
            rejection(&book(&[], &[("2", "1"), ("2", "1")])),
            BookError::DuplicateLevel
        );
    }

    #[test]
    fn enforces_depth_while_decoding_without_growing_the_buffer() {
        let five: Vec<_> = ["9", "8", "7", "6", "5"].map(|px| (px, "1")).to_vec();
        let mut buffer = BookBuffer::with_depth(4);
        assert_eq!(
            decode_book(&book(&five[..4], &[]), &mut buffer).map(drop),
            Ok(())
        );
        assert_eq!(
            decode_book(&book(&five, &[]), &mut buffer).map(drop),
            Err(BookError::DepthExceeded)
        );
        assert_eq!(buffer.bids.capacity(), 4);
        assert_eq!(buffer.asks.capacity(), 4);
    }

    #[test]
    fn rejects_invalid_values() {
        let cases = [
            (("0", "1"), BookError::ZeroPrice),
            (("0.000", "1"), BookError::ZeroPrice),
            (("1", "0"), BookError::ZeroSize),
            (("1", "0.0"), BookError::ZeroSize),
            (("-1", "1"), BookError::Price(DecimalError::Syntax)),
            (("1e3", "1"), BookError::Price(DecimalError::Syntax)),
            ((" 1", "1"), BookError::Price(DecimalError::Syntax)),
            (("1", "+1"), BookError::Size(DecimalError::Syntax)),
            (
                ("1.0000001", "1"),
                BookError::Price(DecimalError::ExcessPrecision),
            ),
            (
                ("99999999999999", "1"),
                BookError::Price(DecimalError::Overflow),
            ),
            (
                ("1", "99999999999999"),
                BookError::Size(DecimalError::Overflow),
            ),
            // One more decimal than the BTC `szDecimals` of 5.
            (("1", "0.000001"), BookError::SizePrecision),
        ];
        for ((px, sz), expected) in cases {
            assert_eq!(
                rejection(&book(&[(px, sz)], &[])),
                expected,
                "{px:?} {sz:?}"
            );
        }
    }

    #[test]
    fn requires_a_positive_u32_order_count() {
        let data = |n: &str| {
            format!(
                r#"{{"coin":"BTC","time":1,"levels":[[{}],[]]}}"#,
                level("1", "1", n)
            )
        };
        assert!(decode_and_validate(&data("4294967295")).is_ok());
        assert_eq!(rejection(&data("0")), BookError::OrderCount);
        assert_eq!(rejection(&data("4294967296")), BookError::OrderCount);
        for n in ["-1", "1.0", "\"1\"", "null", "18446744073709551616"] {
            assert!(
                matches!(rejection(&data(n)), BookError::Malformed(_)),
                "{n}"
            );
        }
    }

    #[test]
    fn requires_exactly_two_sides() {
        for levels in ["[]", "[[]]", "[[],[],[]]"] {
            let data = format!(r#"{{"coin":"BTC","time":1,"levels":{levels}}}"#);
            assert_eq!(rejection(&data), BookError::SideCount, "{levels}");
        }
    }

    #[test]
    fn rejects_malformed_structures() {
        for data in [
            "null",
            "[]",
            "{}",
            r#"{"coin":"BTC","time":1}"#,
            r#"{"coin":"BTC","levels":[[],[]]}"#,
            r#"{"time":1,"levels":[[],[]]}"#,
            r#"{"coin":1,"time":1,"levels":[[],[]]}"#,
            r#"{"coin":"BTC","time":"1","levels":[[],[]]}"#,
            r#"{"coin":"BTC","time":-1,"levels":[[],[]]}"#,
            r#"{"coin":"BTC","coin":"BTC","time":1,"levels":[[],[]]}"#,
            r#"{"coin":"BTC","time":1,"time":2,"levels":[[],[]]}"#,
            r#"{"coin":"BTC","time":1,"levels":[[],[]],"levels":[[],[]]}"#,
            r#"{"coin":"BTC","time":1,"fast":1,"levels":[[],[]]}"#,
            r#"{"coin":"BTC","time":1,"levels":{}}"#,
            r#"{"coin":"BTC","time":1,"levels":[{},[]]}"#,
            r#"{"coin":"BTC","time":1,"levels":[[["1","1",1]],[]]}"#,
            r#"{"coin":"BTC","time":1,"levels":[[{"px":"1","sz":"1"}],[]]}"#,
            r#"{"coin":"BTC","time":1,"levels":[[{"px":1,"sz":"1","n":1}],[]]}"#,
            r#"{"coin":"BTC","time":1,"levels":[[{"px":"1","px":"1","sz":"1","n":1}],[]]}"#,
            r#"{"coin":"BTC","time":1,"levels":[[],[]]} trailing"#,
            r#"{"coin":"BTC","time":1,"levels":[[],[]"#,
        ] {
            assert!(matches!(rejection(data), BookError::Malformed(_)), "{data}");
        }
    }

    #[test]
    fn structural_identity_covers_levels_and_order_counts() {
        let decode = |n: &str| {
            let mut buffer = BookBuffer::with_depth(2);
            let data = format!(
                r#"{{"coin":"BTC","time":1,"levels":[[{}],[]]}}"#,
                level("1", "1", n)
            );
            decode_book(&data, &mut buffer).expect("valid");
            buffer
        };
        assert!(decode("1").same_levels(&decode("1")));
        assert!(!decode("1").same_levels(&decode("2")));
    }
}
