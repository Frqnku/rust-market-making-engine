//! Production composition: Testnet routing, startup order and OS signals.

use crate::capture::{
    CaptureError, CaptureFile, CaptureStats, CaptureWriter, ConfigRecord, ENVIRONMENT, Header,
    InstrumentRecord, MetadataRecord, SCHEMA_VERSION,
};
use crate::cli::AppConfig;
use crate::session::{SessionError, SessionReport, run_session};
use mm_domain::{Price, Quantity};
use mm_hyperliquid::metadata::TESTNET_INFO_URL;
use mm_hyperliquid::{
    InstrumentMetadata, MetadataEndpoint, MetadataError, RandomJitter, SystemWallClock,
    TransportError, WallClock, WebSocketConnector, fetch_metadata,
};
use std::fmt;
use std::sync::Arc;
use std::time::Duration;
use tracing::info;

#[derive(Debug)]
pub enum RunError {
    Session(SessionError),
    Capture(CaptureError),
    Metadata(MetadataError),
    Transport(TransportError),
    Signals(std::io::Error),
    Clock,
    /// A stop signal arrived before the feed started.
    Interrupted,
}

impl fmt::Display for RunError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Session(error) => error.fmt(f),
            Self::Capture(error) => error.fmt(f),
            Self::Metadata(error) => error.fmt(f),
            Self::Transport(error) => write!(f, "WebSocket setup failed: {error}"),
            Self::Signals(error) => write!(f, "signal handlers unavailable: {error}"),
            Self::Clock => f.write_str("wall clock is unavailable"),
            Self::Interrupted => f.write_str("interrupted during startup"),
        }
    }
}

impl std::error::Error for RunError {}

/// Interrupt and termination requests of the host.
struct Signals {
    #[cfg(unix)]
    interrupt: tokio::signal::unix::Signal,
    #[cfg(unix)]
    terminate: tokio::signal::unix::Signal,
    #[cfg(windows)]
    interrupt: tokio::signal::windows::CtrlC,
    #[cfg(windows)]
    terminate: tokio::signal::windows::CtrlBreak,
}

impl Signals {
    #[cfg(unix)]
    fn install() -> std::io::Result<Self> {
        use tokio::signal::unix::{SignalKind, signal};
        Ok(Self {
            interrupt: signal(SignalKind::interrupt())?,
            terminate: signal(SignalKind::terminate())?,
        })
    }

    #[cfg(windows)]
    fn install() -> std::io::Result<Self> {
        Ok(Self {
            interrupt: tokio::signal::windows::ctrl_c()?,
            terminate: tokio::signal::windows::ctrl_break()?,
        })
    }

    async fn received(&mut self) {
        tokio::select! {
            _ = self.interrupt.recv() => {}
            _ = self.terminate.recv() => {}
        }
    }
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

/// Configuration ranges are validated far below `u32::MAX`.
fn count(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

/// The capture header describing this run.
pub fn capture_header(
    config: &AppConfig,
    metadata: &InstrumentMetadata,
    run_id: &str,
    started_at_unix_ms: u64,
    fetched_at_unix_ms: u64,
) -> Header {
    let feed = &config.session.feed;
    Header {
        schema_version: SCHEMA_VERSION,
        run_id: run_id.to_owned(),
        environment: ENVIRONMENT.to_owned(),
        started_at_unix_ms,
        instrument: InstrumentRecord {
            instrument_id: feed.instrument.get(),
            venue: "hyperliquid".to_owned(),
            symbol: metadata.symbol.clone(),
            asset_index: metadata.asset_index,
            size_decimals: u32::from(metadata.size_decimals),
            price_scale: Price::SCALE,
            quantity_scale: Quantity::SCALE,
        },
        metadata: MetadataRecord {
            source: TESTNET_INFO_URL.to_owned(),
            fetched_at_unix_ms,
            universe_len: metadata.universe_len,
            response_bytes: metadata.response_bytes,
            response_fingerprint: metadata.response_fingerprint,
        },
        config: ConfigRecord {
            book_profile: feed.profile.as_str().to_owned(),
            metadata_timeout_ms: millis(config.metadata_timeout),
            connect_timeout_ms: millis(feed.connect_timeout),
            subscribe_timeout_ms: millis(feed.subscribe_timeout),
            freshness_ms: millis(feed.freshness),
            max_source_age_ms: millis(feed.max_source_age),
            future_tolerance_ms: millis(feed.future_tolerance),
            heartbeat_interval_ms: millis(feed.heartbeat_interval),
            pong_timeout_ms: millis(feed.pong_timeout),
            shutdown_timeout_ms: millis(feed.shutdown_timeout),
            backoff_min_ms: millis(feed.backoff.min),
            backoff_max_ms: millis(feed.backoff.max),
            backoff_reset_ms: millis(feed.backoff.healthy_reset),
            max_depth: count(feed.max_depth),
            max_message_bytes: count(feed.max_message_bytes),
            market_queue: count(config.session.market_queue),
            capture_queue: count(config.session.capture_queue),
        },
    }
}

fn unix_millis() -> Result<u64, RunError> {
    SystemWallClock
        .unix_millis()
        .map(|time| time.get())
        .ok_or(RunError::Clock)
}

/// Starts the feed against public Testnet and runs until a stop request, the
/// optional run limit or a terminal fault.
///
/// Order: validate, install signals, reserve the output file, resolve
/// metadata, write the header, then connect.
pub async fn run(config: AppConfig) -> Result<SessionReport, RunError> {
    config.session.validate().map_err(RunError::Session)?;
    let mut signals = Signals::install().map_err(RunError::Signals)?;
    let started_at = unix_millis()?;
    let run_id = format!("{started_at}-{}", std::process::id());
    let file = CaptureFile::create(&config.capture, &run_id).map_err(RunError::Capture)?;
    info!(partial = %file.partial_path().display(), "capture file reserved");

    let symbol = config.session.feed.symbol.clone();
    let timeout = config.metadata_timeout;
    // The request carries its own deadline, which bounds the blocking task.
    let fetch = tokio::task::spawn_blocking(move || {
        fetch_metadata(&MetadataEndpoint::testnet(), &symbol, timeout)
    });
    let metadata = tokio::select! {
        biased;
        () = signals.received() => Err(RunError::Interrupted),
        result = fetch => match result {
            Ok(result) => result.map_err(RunError::Metadata),
            Err(error) => Err(RunError::Metadata(MetadataError::Transport(error.to_string()))),
        },
    };
    let prepared = metadata.and_then(|metadata| {
        let connector = WebSocketConnector::testnet(config.session.feed.max_message_bytes)
            .map_err(RunError::Transport)?;
        Ok((metadata, connector, unix_millis()?))
    });
    let (metadata, connector, fetched_at) = match prepared {
        Ok(prepared) => prepared,
        Err(error) => {
            // The file holds nothing from this run.
            if let Err(cleanup) = file.discard() {
                tracing::warn!(error = %cleanup, "unused capture file remains");
            }
            return Err(error);
        }
    };
    info!(
        symbol = %metadata.symbol,
        instrument_id = config.session.feed.instrument.get(),
        asset_index = metadata.asset_index,
        size_decimals = metadata.size_decimals,
        universe = metadata.universe_len,
        profile = config.session.feed.profile.as_str(),
        "instrument resolved"
    );

    let header = capture_header(&config, &metadata, &run_id, started_at, fetched_at);
    let capture = CaptureWriter::new(file, header, Arc::new(CaptureStats::default()))
        .map_err(RunError::Capture)?;
    let run_for = config.run_for;
    let shutdown = async move {
        let limit = async {
            match run_for {
                Some(duration) => tokio::time::sleep(duration).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            () = signals.received() => info!("stop signal received"),
            () = limit => info!("run limit reached"),
        }
    };
    run_session(
        config.session,
        metadata,
        connector,
        SystemWallClock,
        RandomJitter::from_host(),
        capture,
        shutdown,
    )
    .await
    .map_err(RunError::Session)
}
