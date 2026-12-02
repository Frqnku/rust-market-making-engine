//! Ordered observations offered by a market data source to a persistence owner.
//!
//! These types carry no storage format. The persistence adapter chooses one.

use crate::{MarketDataUpdate, MonotonicNanos};
use std::num::NonZeroU64;
use std::sync::Arc;

/// Why a connection generation stopped being eligible.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GenerationEndReason {
    ConnectFailed,
    SubscribeFailed,
    TransportClosed,
    HeartbeatTimeout,
    Stale,
    InvalidInput,
    MarketOverflow,
    Shutdown,
}

impl GenerationEndReason {
    pub const ALL: [Self; 8] = [
        Self::ConnectFailed,
        Self::SubscribeFailed,
        Self::TransportClosed,
        Self::HeartbeatTimeout,
        Self::Stale,
        Self::InvalidInput,
        Self::MarketOverflow,
        Self::Shutdown,
    ];

    /// Stable name used by diagnostics and persisted records.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ConnectFailed => "connect_failed",
            Self::SubscribeFailed => "subscribe_failed",
            Self::TransportClosed => "transport_closed",
            Self::HeartbeatTimeout => "heartbeat_timeout",
            Self::Stale => "stale",
            Self::InvalidInput => "invalid_input",
            Self::MarketOverflow => "market_overflow",
            Self::Shutdown => "shutdown",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|reason| reason.as_str() == name)
    }
}

/// One observation of the source, in source order.
#[derive(Debug, Eq, PartialEq)]
pub enum FeedEvent {
    GenerationStarted {
        generation: NonZeroU64,
        observed_at: MonotonicNanos,
    },
    /// The same immutable update that is offered to the market consumer.
    /// Sharing it avoids a second copy of both book sides.
    Snapshot(Arc<MarketDataUpdate>),
    GenerationEnded {
        generation: NonZeroU64,
        observed_at: MonotonicNanos,
        reason: GenerationEndReason,
    },
}

/// A feed event with its position in the session record stream.
#[derive(Debug, Eq, PartialEq)]
pub struct FeedRecord {
    /// Contiguous from 1 within a session. It makes local record loss
    /// detectable and says nothing about events the venue did not deliver.
    pub record_seq: NonZeroU64,
    pub event: FeedEvent,
}

/// Input of a persistence owner.
#[derive(Debug, Eq, PartialEq)]
pub enum CaptureMessage {
    Record(FeedRecord),
    /// The source stopped cleanly after `last_record_seq` records. A stream
    /// that ends without this message is incomplete.
    Complete {
        last_record_seq: u64,
    },
}

#[cfg(test)]
mod tests {
    use super::GenerationEndReason;

    #[test]
    fn end_reason_names_are_unique_and_round_trip() {
        for reason in GenerationEndReason::ALL {
            assert_eq!(GenerationEndReason::parse(reason.as_str()), Some(reason));
        }
        assert_eq!(GenerationEndReason::parse("unknown"), None);
    }
}
