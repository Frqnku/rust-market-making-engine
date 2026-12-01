//! Hyperliquid Testnet market data, account observation and execution codec.
//!
//! One [`MarketDataSource`] owns the connection, generation, deduplication and
//! reconnect state. It publishes validated snapshots through bounded queues and
//! revokes eligibility through a side-band [`FeedGate`].

pub mod account;
pub mod account_stream;
pub mod backoff;
pub mod book;
pub mod clock;
pub mod config;
pub mod constraints;
pub mod decimal;
pub mod detail;
pub mod evidence;
pub mod exchange;
pub mod gate;
pub mod info;
pub mod metadata;
pub mod nonce;
pub mod private;
pub mod scope;
pub mod signed_transport;
pub mod source;
pub mod stats;
pub mod transport;
pub mod websocket;
pub mod wire;

pub use backoff::{Jitter, RandomJitter};
pub use clock::{SystemWallClock, WallClock};
pub use config::{BackoffPolicy, BookProfile, ConfigError, FeedConfig};
pub use constraints::perpetual_constraints;
pub use gate::FeedGate;
pub use metadata::{InstrumentMetadata, MetadataEndpoint, MetadataError, fetch_metadata};
pub use source::{
    MarketDataSource, SourceError, SourceOutputs, SourceState, SourceStatus, SourceSummary,
};
pub use stats::{FeedStats, LatencyHistogram, StatsSnapshot};
pub use transport::{Connection, Connector, Frame, TransportError};
pub use websocket::{WebSocketConnection, WebSocketConnector};
