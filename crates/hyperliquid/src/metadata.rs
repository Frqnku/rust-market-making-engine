//! Startup resolution of one native perpetual from the `meta` info request.
//!
//! The fetch is a blocking, one-shot operation performed before the feed
//! starts. The resolved mapping stays immutable for the whole run.

use serde::Deserialize;
use std::borrow::Cow;
use std::fmt;
use std::net::SocketAddr;
use std::time::Duration;

pub const TESTNET_INFO_URL: &str = "https://api.hyperliquid-testnet.xyz/info";
pub const MAX_METADATA_BYTES: u64 = 4 * 1_024 * 1_024;
pub const REQUEST_BODY: &str = r#"{"type":"meta"}"#;
const MAX_SIZE_DECIMALS: u32 = 6;

/// Selected facts about the configured instrument.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InstrumentMetadata {
    pub symbol: String,
    /// Position in the venue `universe`.
    pub asset_index: u32,
    pub size_decimals: u8,
    pub universe_len: u32,
    pub response_bytes: u64,
    /// FNV-1a 64 of the response body. It identifies the metadata version that
    /// a run used. It is not a cryptographic digest.
    pub response_fingerprint: u64,
}

impl InstrumentMetadata {
    /// Smallest quantity increment in internal atoms.
    pub fn size_step_atoms(&self) -> u64 {
        10u64.pow(MAX_SIZE_DECIMALS.saturating_sub(u32::from(self.size_decimals)))
    }
}

#[derive(Debug, Eq, PartialEq)]
pub enum MetadataError {
    Endpoint,
    Transport(String),
    Status(u16),
    TooLarge,
    Decode(String),
    SymbolNotFound,
    DuplicateSymbol,
    Delisted,
    SizeDecimals(u32),
}

impl fmt::Display for MetadataError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Endpoint => f.write_str("metadata endpoint is not an allowed destination"),
            Self::Transport(detail) => write!(f, "metadata request failed: {detail}"),
            Self::Status(code) => write!(f, "metadata request returned HTTP {code}"),
            Self::TooLarge => write!(f, "metadata exceeds {MAX_METADATA_BYTES} bytes"),
            Self::Decode(detail) => write!(f, "metadata is invalid: {detail}"),
            Self::SymbolNotFound => {
                f.write_str("symbol is absent from the Testnet perpetual universe")
            }
            Self::DuplicateSymbol => f.write_str("symbol appears more than once in the universe"),
            Self::Delisted => f.write_str("symbol is delisted"),
            Self::SizeDecimals(value) => write!(f, "szDecimals {value} is outside 0..=6"),
        }
    }
}

impl std::error::Error for MetadataError {}

/// Where the metadata request goes. Only Testnet and loopback exist, so no
/// configuration value can redirect the process to another venue.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MetadataEndpoint {
    url: String,
    https_only: bool,
}

impl MetadataEndpoint {
    pub fn testnet() -> Self {
        Self {
            url: TESTNET_INFO_URL.to_owned(),
            https_only: true,
        }
    }

    /// Plain HTTP endpoint on this host, for local fixtures.
    pub fn loopback(address: SocketAddr) -> Result<Self, MetadataError> {
        if !address.ip().is_loopback() {
            return Err(MetadataError::Endpoint);
        }
        Ok(Self {
            url: format!("http://{address}/info"),
            https_only: false,
        })
    }

    pub fn url(&self) -> &str {
        &self.url
    }
}

/// Blocking request with one overall deadline, a body cap, no redirects and no
/// environment proxy.
pub fn fetch_metadata(
    endpoint: &MetadataEndpoint,
    symbol: &str,
    timeout: Duration,
) -> Result<InstrumentMetadata, MetadataError> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        .max_redirects(0)
        .max_redirects_will_error(false)
        .https_only(endpoint.https_only)
        .http_status_as_error(false)
        .proxy(None)
        .build()
        .into();
    let mut response = agent
        .post(&endpoint.url)
        .header("Content-Type", "application/json")
        .send(REQUEST_BODY)
        .map_err(|error| MetadataError::Transport(error.to_string()))?;
    let status = response.status().as_u16();
    if status != 200 {
        return Err(MetadataError::Status(status));
    }
    let body = response
        .body_mut()
        .with_config()
        .limit(MAX_METADATA_BYTES)
        .read_to_vec()
        .map_err(|error| match error {
            ureq::Error::BodyExceedsLimit(_) => MetadataError::TooLarge,
            other => MetadataError::Transport(other.to_string()),
        })?;
    parse_metadata(&body, symbol)
}

#[derive(Deserialize)]
struct Meta<'a> {
    #[serde(borrow)]
    universe: Vec<Asset<'a>>,
}

#[derive(Deserialize)]
struct Asset<'a> {
    #[serde(borrow)]
    name: Cow<'a, str>,
    #[serde(rename = "szDecimals")]
    size_decimals: u32,
    #[serde(rename = "isDelisted", default)]
    is_delisted: bool,
}

/// Resolves the exact, case-sensitive symbol. Unknown fields are ignored.
pub fn parse_metadata(body: &[u8], symbol: &str) -> Result<InstrumentMetadata, MetadataError> {
    if body.len() as u64 > MAX_METADATA_BYTES {
        return Err(MetadataError::TooLarge);
    }
    let meta: Meta<'_> =
        serde_json::from_slice(body).map_err(|error| MetadataError::Decode(error.to_string()))?;
    let mut matches = meta
        .universe
        .iter()
        .enumerate()
        .filter(|(_, asset)| asset.name == symbol);
    let (index, asset) = matches.next().ok_or(MetadataError::SymbolNotFound)?;
    if matches.next().is_some() {
        return Err(MetadataError::DuplicateSymbol);
    }
    if asset.is_delisted {
        return Err(MetadataError::Delisted);
    }
    let size_decimals = u8::try_from(asset.size_decimals)
        .ok()
        .filter(|&value| u32::from(value) <= MAX_SIZE_DECIMALS)
        .ok_or(MetadataError::SizeDecimals(asset.size_decimals))?;
    // Both counts are bounded by the body cap, far below `u32::MAX`.
    let bounded = |value: usize| {
        u32::try_from(value).map_err(|_| MetadataError::Decode("universe too large".into()))
    };
    Ok(InstrumentMetadata {
        symbol: symbol.to_owned(),
        asset_index: bounded(index)?,
        size_decimals,
        universe_len: bounded(meta.universe.len())?,
        response_bytes: body.len() as u64,
        response_fingerprint: fnv1a64(body),
    })
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, &byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

#[cfg(test)]
mod tests {
    use super::{MetadataEndpoint, MetadataError, fnv1a64, parse_metadata};

    const BODY: &str = r#"{"universe":[
        {"szDecimals":2,"name":"SOL","maxLeverage":10,"marginTableId":10},
        {"szDecimals":5,"name":"BTC","maxLeverage":40,"marginTableId":54},
        {"szDecimals":1,"name":"MATIC","maxLeverage":50,"isDelisted":true},
        {"szDecimals":7,"name":"WIDE"},
        {"szDecimals":0,"name":"DUP"},
        {"szDecimals":0,"name":"DUP"}
    ],"marginTables":[[50,{}]],"collateralToken":0}"#;

    fn parse(symbol: &str) -> Result<super::InstrumentMetadata, MetadataError> {
        parse_metadata(BODY.as_bytes(), symbol)
    }

    #[test]
    fn resolves_the_exact_symbol_and_ignores_unknown_fields() {
        let btc = parse("BTC").expect("BTC");
        assert_eq!(btc.symbol, "BTC");
        assert_eq!(btc.asset_index, 1);
        assert_eq!(btc.size_decimals, 5);
        assert_eq!(btc.size_step_atoms(), 10);
        assert_eq!(btc.universe_len, 6);
        assert_eq!(btc.response_bytes, BODY.len() as u64);
        assert_eq!(btc.response_fingerprint, fnv1a64(BODY.as_bytes()));
    }

    #[test]
    fn rejects_unusable_symbols() {
        assert_eq!(parse("btc"), Err(MetadataError::SymbolNotFound));
        assert_eq!(parse("ETH"), Err(MetadataError::SymbolNotFound));
        assert_eq!(parse("DUP"), Err(MetadataError::DuplicateSymbol));
        assert_eq!(parse("MATIC"), Err(MetadataError::Delisted));
        assert_eq!(parse("WIDE"), Err(MetadataError::SizeDecimals(7)));
    }

    #[test]
    fn rejects_invalid_documents() {
        for body in [
            "",
            "null",
            "[]",
            "{}",
            r#"{"universe":{}}"#,
            r#"{"universe":[{"name":"BTC"}]}"#,
            r#"{"universe":[{"szDecimals":5}]}"#,
            r#"{"universe":[{"name":"BTC","szDecimals":-1}]}"#,
            r#"{"universe":[{"name":"BTC","szDecimals":"5"}]}"#,
            r#"{"universe":[{"name":"BTC","szDecimals":5,"isDelisted":"yes"}]}"#,
            r#"{"universe":[{"name":"BTC","szDecimals":5}]} trailing"#,
        ] {
            assert!(
                matches!(
                    parse_metadata(body.as_bytes(), "BTC"),
                    Err(MetadataError::Decode(_))
                ),
                "{body}"
            );
        }
    }

    #[test]
    fn caps_the_body_before_decoding() {
        let body = vec![b' '; usize::try_from(super::MAX_METADATA_BYTES).expect("fits") + 1];
        assert_eq!(parse_metadata(&body, "BTC"), Err(MetadataError::TooLarge));
    }

    #[test]
    fn fingerprint_matches_published_fnv1a_vectors() {
        assert_eq!(fnv1a64(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a64(b"a"), 0xaf63_dc4c_8601_ec8c);
    }

    #[test]
    fn endpoints_are_testnet_or_loopback_only() {
        assert_eq!(
            MetadataEndpoint::testnet().url(),
            "https://api.hyperliquid-testnet.xyz/info"
        );
        assert!(MetadataEndpoint::loopback("127.0.0.1:1".parse().expect("address")).is_ok());
        assert_eq!(
            MetadataEndpoint::loopback("10.0.0.1:1".parse().expect("address")),
            Err(MetadataError::Endpoint)
        );
    }
}
