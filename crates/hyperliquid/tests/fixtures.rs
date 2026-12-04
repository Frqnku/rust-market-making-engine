//! Messages captured from public Hyperliquid Testnet on 2026-12-01. They pin
//! the observed wire form, including fields the documentation omits.

use mm_hyperliquid::BookProfile;
use mm_hyperliquid::book::{BookBuffer, decode_book, validate_book};
use mm_hyperliquid::metadata::parse_metadata;
use mm_hyperliquid::wire::{Inbound, decode_envelope, verify_ack};

const META: &str = include_str!("fixtures/meta_testnet.json");
const ACK_STANDARD: &str = include_str!("fixtures/ack_standard_btc.json");
const ACK_FAST: &str = include_str!("fixtures/ack_fast_btc.json");
const BOOK_STANDARD: &str = include_str!("fixtures/book_standard_btc.json");
const BOOK_FAST: &str = include_str!("fixtures/book_fast_btc.json");
const BOOK_ETH: &str = include_str!("fixtures/book_standard_eth.json");
const PONG: &str = include_str!("fixtures/pong.json");
const ERROR: &str = include_str!("fixtures/error_already_subscribed.json");

#[test]
fn testnet_metadata_resolves_the_documented_instruments() {
    let btc = parse_metadata(META.as_bytes(), "BTC").expect("BTC");
    assert_eq!((btc.asset_index, btc.size_decimals), (3, 5));
    assert_eq!(btc.universe_len, 213);
    assert_eq!(btc.response_bytes, 16_829);
    let eth = parse_metadata(META.as_bytes(), "ETH").expect("ETH");
    assert_eq!(eth.size_decimals, 4);
    assert!(
        parse_metadata(META.as_bytes(), "MATIC").is_err(),
        "delisted"
    );
}

#[test]
fn observed_acknowledgements_match_only_their_profile() {
    for (message, profile, other) in [
        (ACK_STANDARD, BookProfile::Standard, BookProfile::Fast),
        (ACK_FAST, BookProfile::Fast, BookProfile::Standard),
    ] {
        let Ok(Inbound::SubscriptionResponse(data)) = decode_envelope(message) else {
            panic!("not an acknowledgement: {message}");
        };
        assert_eq!(verify_ack(data, "BTC", profile), Ok(()));
        assert!(verify_ack(data, "BTC", other).is_err());
    }
}

#[test]
fn observed_books_normalize_with_the_testnet_precision() {
    for (message, symbol, depth, fast) in [
        (BOOK_STANDARD, "BTC", 20, false),
        (BOOK_FAST, "BTC", 5, true),
        (BOOK_ETH, "ETH", 20, false),
    ] {
        let metadata = parse_metadata(META.as_bytes(), symbol).expect("metadata");
        let Ok(Inbound::L2Book(data)) = decode_envelope(message) else {
            panic!("not a book: {message}");
        };
        let mut buffer = BookBuffer::with_depth(64);
        let header = decode_book(data, &mut buffer).expect("decode");
        assert_eq!(header.coin, symbol);
        assert_eq!(header.fast, fast);
        assert_eq!(validate_book(&buffer, metadata.size_step_atoms()), Ok(()));
        assert_eq!((buffer.bids().len(), buffer.asks().len()), (depth, depth));
    }
}

#[test]
fn observed_control_messages_are_classified() {
    assert!(matches!(decode_envelope(PONG), Ok(Inbound::Pong)));
    assert!(matches!(
        decode_envelope(ERROR),
        Ok(Inbound::Error(detail)) if detail.contains("Already subscribed")
    ));
}
