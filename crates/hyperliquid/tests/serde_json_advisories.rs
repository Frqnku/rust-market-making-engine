//! Regression coverage for RUSTSEC-2026-0649 and RUSTSEC-2026-0650 (serde_json
//! < 1.0.157). Both advisories abuse the private `$serde_json::private::RawValue`
//! map key. Venue input is decoded from JSON text into typed structs and into
//! `&RawValue` borrowed from that text; since 1.0.157 a borrowed `RawValue` is
//! validated again and a nested private key is refused. These tests pin that
//! behaviour at the venue decoders and reproduce both advisories against the
//! locked dependency on a small stack.

use mm_domain::{CurrencyId, InstrumentId, SessionId};
use mm_hyperliquid::exchange::WalletAddress;
use mm_hyperliquid::private::{Fault, parse_fills};
use mm_hyperliquid::scope::{AccountScope, TradingAccount};
use mm_hyperliquid::wire::{Inbound, WireError, decode_envelope};
use serde::Deserialize;
use serde_json::value::RawValue;
use serde_json::{Map, Value};

const TOKEN: &str = "$serde_json::private::RawValue";
/// The same key with `V` written as a JSON escape.
const ESCAPED_TOKEN: &str = r"$serde_json::private::RawValue";
/// Far below the default main-thread stack, far above serde_json's
/// recursion limit of 128.
const SMALL_STACK: usize = 256 * 1024;
const DEPTH: usize = 50_000;
/// Advisory layers; the advisory overflows an 8 MiB stack with 400.
const LAYERS: usize = 64;

fn on_small_stack<T: Send + 'static>(run: impl FnOnce() -> T + Send + 'static) -> T {
    std::thread::Builder::new()
        .stack_size(SMALL_STACK)
        .spawn(run)
        .expect("spawn")
        .join()
        .expect("no stack overflow")
}

fn nested_token(depth: usize) -> String {
    let mut text = String::with_capacity(depth * (TOKEN.len() + 4) + 8);
    for _ in 0..depth {
        text.push_str("{\"");
        text.push_str(TOKEN);
        text.push_str("\":");
    }
    text.push_str("\"1\"");
    text.push_str(&"}".repeat(depth));
    text
}

/// The RUSTSEC-2026-0650 reproducer: each layer is a private-key object whose
/// string holds 120 brackets around the next layer. Before 1.0.157 every
/// string was parsed again with a fresh recursion limit.
fn advisory_payload(layers: usize) -> String {
    let mut nested = "1".to_string();
    for _ in 0..layers {
        let text = format!("{}{nested}{}", "[".repeat(120), "]".repeat(120))
            .replace('\\', "\\u005c")
            .replace('"', "\\u0022");
        nested = format!(r#"{{"{TOKEN}":"{text}"}}"#);
    }
    nested
}

fn scope() -> AccountScope {
    AccountScope::btc_testnet(
        TradingAccount::new(
            WalletAddress::parse("0x1111111111111111111111111111111111111111").unwrap(),
        ),
        None,
        InstrumentId::new(1).unwrap(),
        10,
        SessionId::new(7).unwrap(),
        CurrencyId::new(1).unwrap(),
    )
    .unwrap()
}

fn fill_with_liquidation(liquidation: &str) -> String {
    format!(
        r#"[{{"coin":"BTC","px":"100000.5","sz":"0.001","side":"A","time":5,
        "startPosition":"-0.002","dir":"Open Short","closedPnl":"-0.25","hash":"0x{}",
        "oid":9,"crossed":false,"fee":"-0.000012","tid":77,"feeToken":"USDC",
        "liquidation":{liquidation}}}]"#,
        "ab".repeat(32)
    )
}

#[test]
fn market_data_envelope_refuses_the_private_raw_value_key() {
    for key in [TOKEN, ESCAPED_TOKEN] {
        for data in [
            format!(r#"{{"{key}":"1"}}"#),
            format!(r#"{{"coin":"BTC","levels":[[{{"{key}":"1, \"px\": \"0\""}}]]}}"#),
        ] {
            let frame = format!(r#"{{"channel":"l2Book","data":{data}}}"#);
            assert!(
                matches!(decode_envelope(&frame), Err(WireError::Envelope)),
                "{frame}"
            );
        }
    }
    // The token as a value, or as a key outside the borrowed payload, is data.
    let frame = format!(r#"{{"channel":"l2Book","data":{{"coin":"{TOKEN}"}}}}"#);
    assert!(matches!(decode_envelope(&frame), Ok(Inbound::L2Book(_))));
}

#[test]
fn deeply_nested_private_keys_in_venue_input_fail_without_exhausting_the_stack() {
    on_small_stack(|| {
        let nested = nested_token(DEPTH);
        let frame = format!(r#"{{"channel":"l2Book","data":{nested}}}"#);
        assert!(matches!(decode_envelope(&frame), Err(WireError::Envelope)));
        let fills = fill_with_liquidation(&nested);
        assert_eq!(parse_fills(fills.as_bytes(), &scope()), Err(Fault::Schema));
        let payload = advisory_payload(LAYERS);
        let frame = format!(r#"{{"channel":"l2Book","data":{payload}}}"#);
        assert!(matches!(decode_envelope(&frame), Err(WireError::Envelope)));
    });
}

#[test]
fn private_info_rows_refuse_the_private_raw_value_key() {
    let s = scope();
    for key in [TOKEN, ESCAPED_TOKEN] {
        let fills = fill_with_liquidation(&format!(r#"{{"{key}":"1"}}"#));
        assert_eq!(
            parse_fills(fills.as_bytes(), &s),
            Err(Fault::Schema),
            "{key}"
        );
    }
    // An ordinary liquidation stays an explicit unsupported payload.
    let fills = fill_with_liquidation(r#"{"markPx":"1","method":"market"}"#);
    assert!(matches!(
        parse_fills(fills.as_bytes(), &s),
        Err(Fault::Unsupported(_))
    ));
}

/// RUSTSEC-2026-0650: before 1.0.157 this input overflowed the stack instead
/// of hitting the recursion limit.
#[test]
fn locked_serde_json_bounds_nested_raw_value_parsing() {
    on_small_stack(|| {
        // One layer is a valid raw value; the chain is refused.
        assert!(serde_json::from_str::<Value>(&advisory_payload(1)).is_ok());
        let payload = advisory_payload(LAYERS);
        assert!(serde_json::from_str::<Value>(&payload).is_err());
        assert!(serde_json::from_str::<&RawValue>(&payload).is_err());
        let nested = nested_token(DEPTH);
        assert!(serde_json::from_str::<Value>(&nested).is_err());
    });
}

/// RUSTSEC-2026-0649: before 1.0.157 a `RawValue` taken from a map could hold
/// several JSON values, here smuggling a second field into its container.
#[test]
fn locked_serde_json_validates_raw_value_taken_from_a_map() {
    let mut map = Map::new();
    map.insert(
        TOKEN.to_owned(),
        Value::String(r#""user", "role": "admin""#.to_owned()),
    );
    assert!(Box::<RawValue>::deserialize(map).is_err());

    let mut map = Map::new();
    map.insert(TOKEN.to_owned(), Value::String(r#""user""#.to_owned()));
    let raw = Box::<RawValue>::deserialize(map).expect("one JSON value");
    assert_eq!(raw.get(), r#""user""#);
}
