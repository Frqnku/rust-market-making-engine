//! WebSocket protocol messages: outbound requests, the inbound envelope and
//! the subscription acknowledgement.

use crate::config::BookProfile;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use std::borrow::Cow;
use std::fmt;

/// Application heartbeat. WebSocket control pings are handled separately.
pub const PING_MESSAGE: &str = r#"{"method":"ping"}"#;
const BOOK_CHANNEL: &str = "l2Book";

#[derive(Serialize)]
struct Subscribe<'a> {
    method: &'static str,
    subscription: Subscription<'a>,
}

#[derive(Serialize)]
struct Subscription<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    coin: &'a str,
    /// Absent for the standard profile, which keeps its message identical to
    /// the documented form.
    #[serde(skip_serializing_if = "Option::is_none")]
    fast: Option<bool>,
}

pub fn subscribe_message(symbol: &str, profile: BookProfile) -> Result<String, serde_json::Error> {
    serde_json::to_string(&Subscribe {
        method: "subscribe",
        subscription: Subscription {
            kind: BOOK_CHANNEL,
            coin: symbol,
            fast: matches!(profile, BookProfile::Fast).then_some(true),
        },
    })
}

#[derive(Debug, Eq, PartialEq)]
pub enum WireError {
    /// Not a JSON object with a string `channel`.
    Envelope,
    /// A channel that requires `data` arrived without it.
    MissingData,
}

impl fmt::Display for WireError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Envelope => "message is not a channel envelope",
            Self::MissingData => "channel message has no data",
        })
    }
}

impl std::error::Error for WireError {}

/// A classified inbound message borrowing the receive buffer.
#[derive(Debug)]
pub enum Inbound<'a> {
    SubscriptionResponse(&'a str),
    L2Book(&'a str),
    Pong,
    /// Explicit venue error with its raw JSON detail.
    Error(&'a str),
    Unrelated(Cow<'a, str>),
}

#[derive(Deserialize)]
struct Envelope<'a> {
    #[serde(borrow)]
    channel: Cow<'a, str>,
    #[serde(borrow, default)]
    data: Option<&'a RawValue>,
}

fn is_object(json: &str) -> bool {
    json.trim_start().starts_with('{')
}

/// Splits a message into its channel and undecoded payload. The payload is
/// skipped here and decoded once by the channel handler.
pub fn decode_envelope(text: &str) -> Result<Inbound<'_>, WireError> {
    // A derived struct would also accept a positional array.
    if !is_object(text) {
        return Err(WireError::Envelope);
    }
    let envelope: Envelope<'_> = serde_json::from_str(text).map_err(|_| WireError::Envelope)?;
    let data = envelope.data.map(RawValue::get);
    match envelope.channel.as_ref() {
        BOOK_CHANNEL => data.map(Inbound::L2Book).ok_or(WireError::MissingData),
        "subscriptionResponse" => data
            .map(Inbound::SubscriptionResponse)
            .ok_or(WireError::MissingData),
        "pong" => Ok(Inbound::Pong),
        "error" => Ok(Inbound::Error(data.unwrap_or_default())),
        _ => Ok(Inbound::Unrelated(envelope.channel)),
    }
}

#[derive(Debug, Eq, PartialEq)]
pub enum AckError {
    Malformed,
    /// The named field differs from the request.
    Mismatch(&'static str),
}

impl fmt::Display for AckError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Malformed => f.write_str("acknowledgement is malformed"),
            Self::Mismatch(field) => write!(f, "acknowledged {field} differs from the request"),
        }
    }
}

impl std::error::Error for AckError {}

#[derive(Deserialize)]
struct Ack<'a> {
    #[serde(borrow)]
    method: Cow<'a, str>,
    #[serde(borrow)]
    subscription: AckSubscription<'a>,
}

#[derive(Deserialize)]
struct AckSubscription<'a> {
    #[serde(rename = "type", borrow)]
    kind: Cow<'a, str>,
    coin: Option<String>,
    #[serde(rename = "nSigFigs", borrow, default)]
    significant_figures: Option<&'a RawValue>,
    #[serde(borrow, default)]
    mantissa: Option<&'a RawValue>,
    #[serde(default)]
    fast: Option<bool>,
}

/// Requires the venue to confirm exactly the requested stream: symbol, default
/// aggregation and profile. A venue that ignores or drops `fast` fails here
/// instead of silently serving the other profile.
pub fn verify_ack(data: &str, symbol: &str, profile: BookProfile) -> Result<(), AckError> {
    if !is_object(data) {
        return Err(AckError::Malformed);
    }
    let ack: Ack<'_> = serde_json::from_str(data).map_err(|_| AckError::Malformed)?;
    let subscription = &ack.subscription;
    let fast_matches = match profile {
        BookProfile::Standard => subscription.fast != Some(true),
        BookProfile::Fast => subscription.fast == Some(true),
    };
    for (field, matches) in [
        ("method", ack.method == "subscribe"),
        ("type", subscription.kind == BOOK_CHANNEL),
        ("coin", subscription.coin.as_deref() == Some(symbol)),
        ("nSigFigs", subscription.significant_figures.is_none()),
        ("mantissa", subscription.mantissa.is_none()),
        ("fast", fast_matches),
    ] {
        if !matches {
            return Err(AckError::Mismatch(field));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        AckError, Inbound, PING_MESSAGE, WireError, decode_envelope, subscribe_message, verify_ack,
    };
    use crate::config::BookProfile;

    #[test]
    fn requests_match_the_documented_wire_form() {
        assert_eq!(
            subscribe_message("BTC", BookProfile::Standard).expect("encode"),
            r#"{"method":"subscribe","subscription":{"type":"l2Book","coin":"BTC"}}"#
        );
        assert_eq!(
            subscribe_message("BTC", BookProfile::Fast).expect("encode"),
            r#"{"method":"subscribe","subscription":{"type":"l2Book","coin":"BTC","fast":true}}"#
        );
        assert_eq!(PING_MESSAGE, r#"{"method":"ping"}"#);
    }

    #[test]
    fn symbol_is_json_escaped() {
        let message = subscribe_message("A\"B", BookProfile::Standard).expect("encode");
        assert!(message.contains(r#""coin":"A\"B""#));
    }

    #[test]
    fn classifies_channels() {
        assert!(matches!(
            decode_envelope(r#"{"channel":"pong"}"#),
            Ok(Inbound::Pong)
        ));
        assert!(matches!(
            decode_envelope(r#"{"channel":"l2Book","data":{"a":1}}"#),
            Ok(Inbound::L2Book(r#"{"a":1}"#))
        ));
        assert!(matches!(
            decode_envelope(r#"{"data":{},"channel":"subscriptionResponse","extra":1}"#),
            Ok(Inbound::SubscriptionResponse("{}"))
        ));
        assert!(matches!(
            decode_envelope(r#"{"channel":"error","data":"Already subscribed"}"#),
            Ok(Inbound::Error(r#""Already subscribed""#))
        ));
        assert!(matches!(
            decode_envelope(r#"{"channel":"trades","data":[]}"#),
            Ok(Inbound::Unrelated(channel)) if channel == "trades"
        ));
    }

    #[test]
    fn rejects_malformed_envelopes() {
        for text in [
            "",
            "pong",
            "[]",
            r#"["pong"]"#,
            "{}",
            r#"{"channel":1}"#,
            r#"{"channel":"pong""#,
            r#"{"channel":"pong"} x"#,
            r#"{"channel":"pong","channel":"l2Book"}"#,
        ] {
            assert!(
                matches!(decode_envelope(text), Err(WireError::Envelope)),
                "{text}"
            );
        }
        for text in [
            r#"{"channel":"l2Book"}"#,
            r#"{"channel":"l2Book","data":null}"#,
            r#"{"channel":"subscriptionResponse"}"#,
        ] {
            assert!(
                matches!(decode_envelope(text), Err(WireError::MissingData)),
                "{text}"
            );
        }
    }

    fn ack(subscription: &str) -> String {
        format!(r#"{{"method":"subscribe","subscription":{subscription}}}"#)
    }

    #[test]
    fn accepts_the_documented_and_observed_acknowledgements() {
        let documented = ack(r#"{"type":"l2Book","coin":"BTC"}"#);
        let observed =
            ack(r#"{"type":"l2Book","coin":"BTC","nSigFigs":null,"mantissa":null,"fast":false}"#);
        let fast = ack(
            r#"{"type":"l2Book","coin":"BTC","nSigFigs":null,"mantissa":null,"fast":true,"new":1}"#,
        );
        assert_eq!(
            verify_ack(&documented, "BTC", BookProfile::Standard),
            Ok(())
        );
        assert_eq!(verify_ack(&observed, "BTC", BookProfile::Standard), Ok(()));
        assert_eq!(verify_ack(&fast, "BTC", BookProfile::Fast), Ok(()));
    }

    #[test]
    fn rejects_any_difference_from_the_request() {
        let cases = [
            (r#"{"type":"trades","coin":"BTC"}"#, "type"),
            (r#"{"type":"l2Book","coin":"ETH"}"#, "coin"),
            (r#"{"type":"l2Book","coin":"btc"}"#, "coin"),
            (r#"{"type":"l2Book"}"#, "coin"),
            (r#"{"type":"l2Book","coin":"BTC","nSigFigs":5}"#, "nSigFigs"),
            (r#"{"type":"l2Book","coin":"BTC","mantissa":2}"#, "mantissa"),
            (r#"{"type":"l2Book","coin":"BTC","fast":true}"#, "fast"),
        ];
        for (subscription, field) in cases {
            assert_eq!(
                verify_ack(&ack(subscription), "BTC", BookProfile::Standard),
                Err(AckError::Mismatch(field)),
                "{subscription}"
            );
        }
        for subscription in [
            r#"{"type":"l2Book","coin":"BTC"}"#,
            r#"{"type":"l2Book","coin":"BTC","fast":false}"#,
            r#"{"type":"l2Book","coin":"BTC","fast":null}"#,
        ] {
            assert_eq!(
                verify_ack(&ack(subscription), "BTC", BookProfile::Fast),
                Err(AckError::Mismatch("fast")),
                "{subscription}"
            );
        }
        assert_eq!(
            verify_ack(
                r#"{"method":"unsubscribe","subscription":{"type":"l2Book","coin":"BTC"}}"#,
                "BTC",
                BookProfile::Standard
            ),
            Err(AckError::Mismatch("method"))
        );
        for data in [
            "null",
            "[]",
            "{}",
            r#"{"method":"subscribe"}"#,
            r#""subscribe""#,
        ] {
            assert_eq!(
                verify_ack(data, "BTC", BookProfile::Standard),
                Err(AckError::Malformed),
                "{data}"
            );
        }
    }
}
