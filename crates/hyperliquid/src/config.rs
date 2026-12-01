//! Effective feed configuration and its validation.

use mm_domain::{InstrumentId, MAX_BOOK_DEPTH};
use std::fmt;
use std::time::Duration;

/// Upper bound for every configurable duration.
const MAX_DURATION: Duration = Duration::from_secs(3_600);
/// The venue closes a connection it has not written to for this long.
pub const SERVER_IDLE_TIMEOUT: Duration = Duration::from_secs(60);
pub const MAX_SYMBOL_BYTES: usize = 64;
/// Accepted levels per side: at least one, at most the shared book depth.
pub const DEPTH_RANGE: std::ops::RangeInclusive<usize> = 1..=MAX_BOOK_DEPTH;
pub const MESSAGE_BYTES_RANGE: std::ops::RangeInclusive<usize> = 1_024..=16 * 1_024 * 1_024;

/// Which `l2Book` stream a session subscribes to. A session never changes it.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum BookProfile {
    /// The documented subscription with default aggregation: up to 20 levels
    /// per side, observed on Testnet about every 5 seconds.
    #[default]
    Standard,
    /// Experimental `fast: true` subscription: 5 levels per side, observed on
    /// Testnet about every 0.5 seconds. The parameter is absent from the
    /// official subscriptions page.
    Fast,
}

impl BookProfile {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::Fast => "fast",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "standard" => Some(Self::Standard),
            "fast" => Some(Self::Fast),
            _ => None,
        }
    }

    pub const fn default_freshness(self) -> Duration {
        match self {
            Self::Standard => Duration::from_secs(10),
            Self::Fast => Duration::from_secs(3),
        }
    }

    pub const fn is_experimental(self) -> bool {
        matches!(self, Self::Fast)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BackoffPolicy {
    pub min: Duration,
    pub max: Duration,
    /// A generation live for at least this long resets the backoff.
    pub healthy_reset: Duration,
}

impl Default for BackoffPolicy {
    fn default() -> Self {
        Self {
            min: Duration::from_secs(1),
            max: Duration::from_secs(30),
            healthy_reset: Duration::from_secs(30),
        }
    }
}

/// Everything the source needs besides the resolved instrument metadata.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FeedConfig {
    /// Exact, case-sensitive venue symbol.
    pub symbol: String,
    pub instrument: InstrumentId,
    pub profile: BookProfile,
    pub connect_timeout: Duration,
    pub subscribe_timeout: Duration,
    /// Maximum age, since local receipt, of the last accepted snapshot. It is
    /// also the deadline for the first snapshot after the acknowledgement.
    pub freshness: Duration,
    pub max_source_age: Duration,
    pub future_tolerance: Duration,
    pub heartbeat_interval: Duration,
    pub pong_timeout: Duration,
    /// Bound for the final record and completion marker at shutdown.
    pub shutdown_timeout: Duration,
    pub backoff: BackoffPolicy,
    pub max_depth: usize,
    pub max_message_bytes: usize,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ConfigError {
    Symbol,
    Duration(&'static str),
    HeartbeatExceedsServerIdle,
    Backoff,
    Depth,
    MessageBytes,
    MetadataMismatch,
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Symbol => write!(
                f,
                "symbol must be 1..={MAX_SYMBOL_BYTES} printable ASCII characters"
            ),
            Self::Duration(name) => write!(
                f,
                "{name} must be positive and at most {} s",
                MAX_DURATION.as_secs()
            ),
            Self::HeartbeatExceedsServerIdle => write!(
                f,
                "heartbeat interval must be below the {} s server idle timeout",
                SERVER_IDLE_TIMEOUT.as_secs()
            ),
            Self::Backoff => write!(f, "backoff minimum must not exceed its maximum"),
            Self::Depth => write!(f, "depth limit must be within {DEPTH_RANGE:?}"),
            Self::MessageBytes => {
                write!(f, "message limit must be within {MESSAGE_BYTES_RANGE:?}")
            }
            Self::MetadataMismatch => {
                write!(f, "metadata symbol differs from the configured symbol")
            }
        }
    }
}

impl std::error::Error for ConfigError {}

impl FeedConfig {
    /// Defaults for one instrument on public Testnet.
    pub fn testnet(
        symbol: impl Into<String>,
        instrument: InstrumentId,
        profile: BookProfile,
    ) -> Self {
        Self {
            symbol: symbol.into(),
            instrument,
            profile,
            connect_timeout: Duration::from_secs(5),
            subscribe_timeout: Duration::from_secs(5),
            freshness: profile.default_freshness(),
            max_source_age: Duration::from_secs(10),
            future_tolerance: Duration::from_secs(2),
            heartbeat_interval: Duration::from_secs(20),
            pong_timeout: Duration::from_secs(5),
            shutdown_timeout: Duration::from_secs(5),
            backoff: BackoffPolicy::default(),
            max_depth: MAX_BOOK_DEPTH,
            max_message_bytes: 256 * 1_024,
        }
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.symbol.is_empty()
            || self.symbol.len() > MAX_SYMBOL_BYTES
            || !self.symbol.bytes().all(|byte| byte.is_ascii_graphic())
        {
            return Err(ConfigError::Symbol);
        }
        for (name, value) in [
            ("connect timeout", self.connect_timeout),
            ("subscribe timeout", self.subscribe_timeout),
            ("freshness", self.freshness),
            ("maximum source age", self.max_source_age),
            ("future tolerance", self.future_tolerance),
            ("heartbeat interval", self.heartbeat_interval),
            ("pong timeout", self.pong_timeout),
            ("shutdown timeout", self.shutdown_timeout),
            ("backoff minimum", self.backoff.min),
            ("backoff maximum", self.backoff.max),
            ("backoff reset interval", self.backoff.healthy_reset),
        ] {
            if value.is_zero() || value > MAX_DURATION {
                return Err(ConfigError::Duration(name));
            }
        }
        if self.heartbeat_interval >= SERVER_IDLE_TIMEOUT {
            return Err(ConfigError::HeartbeatExceedsServerIdle);
        }
        if self.backoff.min > self.backoff.max {
            return Err(ConfigError::Backoff);
        }
        if !DEPTH_RANGE.contains(&self.max_depth) {
            return Err(ConfigError::Depth);
        }
        if !MESSAGE_BYTES_RANGE.contains(&self.max_message_bytes) {
            return Err(ConfigError::MessageBytes);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{BookProfile, ConfigError, FeedConfig};
    use mm_domain::InstrumentId;
    use std::time::Duration;

    fn config(profile: BookProfile) -> FeedConfig {
        FeedConfig::testnet("BTC", InstrumentId::new(1).expect("nonzero"), profile)
    }

    #[test]
    fn defaults_follow_the_selected_profile() {
        let standard = config(BookProfile::default());
        assert_eq!(standard.profile, BookProfile::Standard);
        assert_eq!(standard.freshness, Duration::from_secs(10));
        assert!(!standard.profile.is_experimental());
        let fast = config(BookProfile::Fast);
        assert_eq!(fast.freshness, Duration::from_secs(3));
        assert!(fast.profile.is_experimental());
        assert_eq!(standard.validate(), Ok(()));
        assert_eq!(fast.validate(), Ok(()));
        assert_eq!(standard.max_depth, 64);
        assert_eq!(standard.max_message_bytes, 262_144);
    }

    #[test]
    fn profile_names_round_trip() {
        for profile in [BookProfile::Standard, BookProfile::Fast] {
            assert_eq!(BookProfile::parse(profile.as_str()), Some(profile));
        }
        assert_eq!(BookProfile::parse("auto"), None);
    }

    #[test]
    fn invalid_values_are_rejected() {
        let base = config(BookProfile::Standard);
        let check = |mutate: &dyn Fn(&mut FeedConfig), expected: ConfigError| {
            let mut config = base.clone();
            mutate(&mut config);
            assert_eq!(config.validate(), Err(expected));
        };
        check(&|c| c.symbol.clear(), ConfigError::Symbol);
        check(&|c| c.symbol = "BT C".into(), ConfigError::Symbol);
        check(&|c| c.symbol = "B".repeat(65), ConfigError::Symbol);
        check(
            &|c| c.freshness = Duration::ZERO,
            ConfigError::Duration("freshness"),
        );
        check(
            &|c| c.connect_timeout = Duration::from_secs(3_601),
            ConfigError::Duration("connect timeout"),
        );
        check(
            &|c| c.heartbeat_interval = Duration::from_secs(60),
            ConfigError::HeartbeatExceedsServerIdle,
        );
        check(
            &|c| c.backoff.min = Duration::from_secs(31),
            ConfigError::Backoff,
        );
        check(&|c| c.max_depth = 0, ConfigError::Depth);
        check(&|c| c.max_depth = 65, ConfigError::Depth);
        check(&|c| c.max_depth = 1_024, ConfigError::Depth);
        check(&|c| c.max_message_bytes = 1_023, ConfigError::MessageBytes);
    }

    #[test]
    fn every_depth_up_to_the_shared_book_depth_is_accepted() {
        let mut config = config(BookProfile::Standard);
        for depth in [1, 5, 20, 64] {
            config.max_depth = depth;
            assert_eq!(config.validate(), Ok(()), "{depth}");
        }
        assert_eq!(super::DEPTH_RANGE, 1..=mm_domain::MAX_BOOK_DEPTH);
    }
}
