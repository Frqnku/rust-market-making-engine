//! Wires one source, one consumer and one capture owner, and bounds their
//! shutdown.

use crate::capture::{CaptureError, CaptureReport, CaptureSink, CaptureWriter};
use crate::clock::SessionClock;
use crate::consumer::{ConsumerReport, Diagnostics, ReportSettings, consume};
use mm_domain::MAX_BOOK_DEPTH;
use mm_engine::{BookState, OrderBook};
use mm_hyperliquid::stats::LatencySummary;
use mm_hyperliquid::{
    ConfigError, Connector, FeedConfig, FeedGate, FeedStats, InstrumentMetadata, Jitter,
    LatencyHistogram, MarketDataSource, SourceError, SourceOutputs, SourceStatus, SourceSummary,
    StatsSnapshot, WallClock,
};
use std::fmt;
use std::future::Future;
use std::ops::RangeInclusive;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::{Instant, timeout_at};
use tracing::{error, info};

pub const QUEUE_RANGE: RangeInclusive<usize> = 1..=65_536;
/// Levels per side of the reported imbalance.
pub const IMBALANCE_LEVELS_RANGE: RangeInclusive<usize> = 1..=MAX_BOOK_DEPTH;
pub const DEFAULT_IMBALANCE_LEVELS: usize = 5;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SessionConfig {
    pub feed: FeedConfig,
    pub market_queue: usize,
    pub capture_queue: usize,
    pub status_interval: Duration,
    /// Depth of the imbalance shown by the diagnostics.
    pub imbalance_levels: usize,
}

#[derive(Debug)]
pub enum SessionError {
    Config(ConfigError),
    QueueCapacity,
    StatusInterval,
    ImbalanceLevels,
    CaptureThread(std::io::Error),
}

impl fmt::Display for SessionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Config(error) => write!(f, "invalid configuration: {error}"),
            Self::QueueCapacity => write!(f, "queue capacity must be within {QUEUE_RANGE:?}"),
            Self::StatusInterval => f.write_str("status interval must be positive"),
            Self::ImbalanceLevels => write!(
                f,
                "imbalance depth must be within {IMBALANCE_LEVELS_RANGE:?}"
            ),
            Self::CaptureThread(error) => write!(f, "capture thread did not start: {error}"),
        }
    }
}

impl std::error::Error for SessionError {}

impl SessionConfig {
    pub fn validate(&self) -> Result<(), SessionError> {
        self.feed.validate().map_err(SessionError::Config)?;
        if !QUEUE_RANGE.contains(&self.market_queue) || !QUEUE_RANGE.contains(&self.capture_queue) {
            return Err(SessionError::QueueCapacity);
        }
        if self.status_interval.is_zero() {
            return Err(SessionError::StatusInterval);
        }
        if !IMBALANCE_LEVELS_RANGE.contains(&self.imbalance_levels) {
            return Err(SessionError::ImbalanceLevels);
        }
        Ok(())
    }
}

/// How a task or the capture thread finished.
#[derive(Debug)]
pub enum Outcome<T, E> {
    Finished(Result<T, E>),
    /// It was still running when the drain deadline elapsed.
    DeadlineExceeded,
    Panicked,
}

impl<T, E> Outcome<T, E> {
    pub fn success(&self) -> Option<&T> {
        match self {
            Self::Finished(Ok(value)) => Some(value),
            _ => None,
        }
    }
}

#[derive(Debug)]
pub struct SessionReport {
    pub source: Outcome<SourceSummary, SourceError>,
    pub capture: Outcome<CaptureReport, CaptureError>,
    pub consumer: Option<ConsumerReport>,
    pub feed: StatsSnapshot,
    pub publish_latency: LatencySummary,
    pub ingress_latency: LatencySummary,
    pub write_latency: LatencySummary,
    /// Smallest and largest local UTC minus venue time, in milliseconds.
    pub source_age_ms: Option<(i64, i64)>,
    pub capture_backlog_peak: u64,
    /// Time from the shutdown request, or source fault, to the end of drain.
    pub drain: Duration,
}

impl SessionReport {
    /// Success requires a clean source and a published capture.
    pub fn is_complete(&self) -> bool {
        self.source.success().is_some() && self.capture.success().is_some()
    }

    /// Complete, and the published name was confirmed durable.
    pub fn is_durable(&self) -> bool {
        self.is_complete()
            && self
                .capture
                .success()
                .is_some_and(|capture| capture.publication.is_durable())
    }
}

/// Runs until `shutdown` resolves or the source fails, then drains within the
/// configured shutdown deadline.
pub async fn run_session<C, W, J, S>(
    config: SessionConfig,
    metadata: InstrumentMetadata,
    connector: C,
    wall: W,
    jitter: J,
    capture: CaptureWriter<S>,
    shutdown: impl Future<Output = ()>,
) -> Result<SessionReport, SessionError>
where
    C: Connector + 'static,
    C::Connection: 'static,
    W: WallClock + 'static,
    J: Jitter + 'static,
    S: CaptureSink + 'static,
{
    config.validate()?;
    // The book is the engine-owned state: allocated once, here.
    let book = OrderBook::new(config.feed.instrument, config.feed.freshness)
        .ok_or(SessionError::Config(ConfigError::Duration("freshness")))?;
    let settings = ReportSettings {
        status_interval: config.status_interval,
        imbalance_levels: config.imbalance_levels,
    };
    let drain_limit = config.feed.shutdown_timeout;
    let clock = SessionClock::start();
    let gate = FeedGate::new();
    let feed = Arc::new(FeedStats::default());
    let ingress_latency = Arc::new(LatencyHistogram::default());
    let (market_sender, market_receiver) = mpsc::channel(config.market_queue);
    let (capture_sender, capture_receiver) = mpsc::channel(config.capture_queue);
    let (status_sender, status_receiver) = watch::channel(SourceStatus::default());
    let (stop_sender, stop_receiver) = watch::channel(false);

    let source = MarketDataSource::new(
        config.feed,
        metadata,
        connector,
        clock,
        wall,
        jitter,
        SourceOutputs {
            market: market_sender,
            capture: capture_sender,
            gate: gate.clone(),
            stats: Arc::clone(&feed),
            status: status_sender,
        },
    )
    .map_err(SessionError::Config)?;

    let capture_stats = capture.stats();
    // File I/O stays off the async executor.
    let (capture_done_sender, capture_done) = oneshot::channel();
    let capture_gate = gate.clone();
    std::thread::Builder::new()
        .name("mm-capture".into())
        .spawn(move || {
            let result = capture.run(capture_receiver, &capture_gate);
            // The session may have stopped waiting after its drain deadline.
            let _ = capture_done_sender.send(result);
        })
        .map_err(SessionError::CaptureThread)?;

    let consumer = tokio::spawn(consume(
        market_receiver,
        gate.clone(),
        book,
        clock,
        Diagnostics {
            feed: Arc::clone(&feed),
            capture: Arc::clone(&capture_stats),
            source: status_receiver,
            ingress_latency: Arc::clone(&ingress_latency),
            book: watch::Sender::new(BookState::Unavailable),
        },
        settings,
    ));
    let mut source = tokio::spawn(source.run(stop_receiver));

    tokio::pin!(shutdown);
    let early = tokio::select! {
        biased;
        () = &mut shutdown => None,
        result = &mut source => Some(result),
    };
    let drain_started = Instant::now();
    let deadline = drain_started + drain_limit;
    if early.is_none() {
        // Eligibility ends before anything is reported.
        gate.revoke();
        info!("shutdown requested");
        // The source holds the receiver until it returns.
        let _ = stop_sender.send(true);
    }

    let source = match early {
        Some(result) => joined(result),
        None => match timeout_at(deadline, &mut source).await {
            Ok(result) => joined(result),
            Err(_) => {
                source.abort();
                Outcome::DeadlineExceeded
            }
        },
    };
    gate.revoke();
    let capture = match timeout_at(deadline, capture_done).await {
        Ok(Ok(result)) => Outcome::Finished(result),
        Ok(Err(_)) => Outcome::Panicked,
        Err(_) => Outcome::DeadlineExceeded,
    };
    let consumer = timeout_at(deadline, consumer)
        .await
        .ok()
        .and_then(Result::ok);
    let report = SessionReport {
        source,
        capture,
        consumer,
        feed: feed.snapshot(),
        publish_latency: feed.publish_latency.summary(),
        ingress_latency: ingress_latency.summary(),
        write_latency: capture_stats.write_latency.summary(),
        source_age_ms: feed.source_age.get(),
        capture_backlog_peak: capture_stats.backlog_peak(),
        drain: drain_started.elapsed(),
    };
    if !report.is_complete() {
        gate.latch_failure();
        error!("run ended incomplete");
    }
    Ok(report)
}

fn joined(
    result: Result<Result<SourceSummary, SourceError>, tokio::task::JoinError>,
) -> Outcome<SourceSummary, SourceError> {
    match result {
        Ok(result) => Outcome::Finished(result),
        Err(_) => Outcome::Panicked,
    }
}
