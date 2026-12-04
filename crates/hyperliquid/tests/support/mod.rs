//! Controlled transport, clocks and source harness. Nothing here uses a network.
//! Shared by the adapter and application tests.

#![allow(dead_code, reason = "each test binary uses a subset")]

use mm_domain::{InstrumentId, UnixMillis};
use mm_engine::{
    CaptureMessage, Clock, FeedEvent, FeedRecord, GenerationEndReason, MarketDataUpdate,
    MonotonicNanos,
};
use mm_hyperliquid::{
    BookProfile, Connection, Connector, FeedConfig, FeedGate, FeedStats, Frame, InstrumentMetadata,
    Jitter, MarketDataSource, SourceError, SourceOutputs, SourceState, SourceStatus, SourceSummary,
    TransportError, WallClock,
};
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::time::Duration;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tokio::time::{Instant, timeout};

pub const WALL_EPOCH_MS: u64 = 1_800_000_000_000;
/// Virtual-time bound for anything a test waits on.
const PATIENCE: Duration = Duration::from_secs(600);

#[derive(Clone, Copy)]
pub struct TestClock(pub Instant);

impl Clock for TestClock {
    fn now(&self) -> MonotonicNanos {
        MonotonicNanos::new(u64::try_from(self.0.elapsed().as_nanos()).unwrap())
    }
}

#[derive(Default)]
pub struct WallState {
    pub offset_ms: AtomicI64,
    pub unavailable: AtomicBool,
}

/// UTC that advances with runtime time and can be stepped or removed.
#[derive(Clone)]
pub struct TestWall {
    pub epoch: Instant,
    pub state: Arc<WallState>,
}

impl TestWall {
    pub fn new(epoch: Instant) -> Self {
        Self {
            epoch,
            state: Arc::default(),
        }
    }

    pub fn true_now_ms(&self) -> u64 {
        WALL_EPOCH_MS + u64::try_from(self.epoch.elapsed().as_millis()).unwrap()
    }
}

impl WallClock for TestWall {
    fn unix_millis(&self) -> Option<UnixMillis> {
        if self.state.unavailable.load(Ordering::SeqCst) {
            return None;
        }
        let offset = self.state.offset_ms.load(Ordering::SeqCst);
        Some(UnixMillis::new(
            self.true_now_ms().saturating_add_signed(offset),
        ))
    }
}

/// Deterministic jitter pinned to the low or high end of the range.
pub struct FixedJitter {
    pub high: bool,
}

impl Jitter for FixedJitter {
    fn sample(&mut self, bound: u64) -> u64 {
        if self.high { bound } else { 0 }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Behavior {
    Accept,
    Refuse,
    Hang,
}

pub struct FakeConnector {
    behaviors: VecDeque<Behavior>,
    peers: mpsc::UnboundedSender<Peer>,
    attempts: mpsc::UnboundedSender<Instant>,
}

/// The venue side of a fake connector.
pub struct Venue {
    pub peers: mpsc::UnboundedReceiver<Peer>,
    /// Time of every connection attempt.
    pub attempts: mpsc::UnboundedReceiver<Instant>,
}

impl FakeConnector {
    /// Attempts beyond the scripted behaviors are accepted.
    pub fn new(behaviors: impl IntoIterator<Item = Behavior>) -> (Self, Venue) {
        let (peers, peer_receiver) = mpsc::unbounded_channel();
        let (attempts, attempt_receiver) = mpsc::unbounded_channel();
        (
            Self {
                behaviors: behaviors.into_iter().collect(),
                peers,
                attempts,
            },
            Venue {
                peers: peer_receiver,
                attempts: attempt_receiver,
            },
        )
    }
}

impl Connector for FakeConnector {
    type Connection = FakeConnection;

    async fn connect(&mut self) -> Result<FakeConnection, TransportError> {
        let _ = self.attempts.send(Instant::now());
        match self.behaviors.pop_front().unwrap_or(Behavior::Accept) {
            Behavior::Refuse => Err(TransportError::Io("refused".into())),
            Behavior::Hang => std::future::pending().await,
            Behavior::Accept => {
                let (inbound, inbound_receiver) = mpsc::unbounded_channel();
                let (sent, sent_receiver) = mpsc::unbounded_channel();
                let closed = Arc::new(AtomicBool::new(false));
                let polls = Arc::new(AtomicUsize::new(0));
                let peer = Peer {
                    inbound,
                    sent: sent_receiver,
                    closed: Arc::clone(&closed),
                    polls: Arc::clone(&polls),
                    delivered: 0,
                };
                self.peers.send(peer).map_err(|_| TransportError::Closed)?;
                Ok(FakeConnection {
                    inbound: inbound_receiver,
                    sent,
                    closed,
                    polls,
                })
            }
        }
    }
}

pub struct FakeConnection {
    inbound: mpsc::UnboundedReceiver<Result<Frame, TransportError>>,
    sent: mpsc::UnboundedSender<(Instant, String)>,
    closed: Arc<AtomicBool>,
    polls: Arc<AtomicUsize>,
}

impl Connection for FakeConnection {
    async fn send_text(
        &mut self,
        text: mm_hyperliquid::transport::Utf8Bytes,
    ) -> Result<(), TransportError> {
        self.sent
            .send((Instant::now(), text.as_str().to_owned()))
            .map_err(|_| TransportError::Closed)
    }

    async fn next_frame(&mut self) -> Result<Frame, TransportError> {
        self.polls.fetch_add(1, Ordering::SeqCst);
        self.inbound
            .recv()
            .await
            .unwrap_or(Err(TransportError::Closed))
    }

    async fn close(&mut self) {
        self.closed.store(true, Ordering::SeqCst);
    }
}

/// One accepted connection as the venue sees it. Dropping it closes the stream.
pub struct Peer {
    inbound: mpsc::UnboundedSender<Result<Frame, TransportError>>,
    pub sent: mpsc::UnboundedReceiver<(Instant, String)>,
    pub closed: Arc<AtomicBool>,
    pub polls: Arc<AtomicUsize>,
    pub delivered: usize,
}

impl Peer {
    pub fn frame(&mut self, frame: Result<Frame, TransportError>) {
        // A closed connection drops late traffic, like a real socket.
        if self.inbound.send(frame).is_ok() {
            self.delivered += 1;
        }
    }

    pub fn text(&mut self, text: impl Into<String>) {
        self.frame(Ok(Frame::Text(text.into().into())));
    }

    pub async fn expect_sent(&mut self) -> (Instant, String) {
        timeout(PATIENCE, self.sent.recv())
            .await
            .expect("a request in time")
            .expect("connection alive")
    }
}

pub fn ack(symbol: &str, fast: bool) -> String {
    format!(
        r#"{{"channel":"subscriptionResponse","data":{{"method":"subscribe","subscription":{{"type":"l2Book","coin":"{symbol}","nSigFigs":null,"mantissa":null,"fast":{fast}}}}}}}"#
    )
}

pub const PONG: &str = r#"{"channel":"pong"}"#;

fn side(levels: &[(&str, &str, u32)]) -> String {
    levels
        .iter()
        .map(|(px, sz, n)| format!(r#"{{"px":"{px}","sz":"{sz}","n":{n}}}"#))
        .collect::<Vec<_>>()
        .join(",")
}

pub fn book_for(
    coin: &str,
    time: u64,
    bids: &[(&str, &str, u32)],
    asks: &[(&str, &str, u32)],
    fast: bool,
) -> String {
    let marker = if fast { r#","fast":true"# } else { "" };
    format!(
        r#"{{"channel":"l2Book","data":{{"coin":"{coin}","time":{time},"levels":[[{}],[{}]]{marker}}}}}"#,
        side(bids),
        side(asks)
    )
}

/// A valid two-sided BTC book whose best bid quantity encodes `variant`.
pub fn book(time: u64, variant: u32) -> String {
    book_for(
        "BTC",
        time,
        &[("100.0", "1.5", variant), ("99.0", "2", 1)],
        &[("101.0", "0.5", 1)],
        false,
    )
}

pub fn btc_metadata() -> InstrumentMetadata {
    InstrumentMetadata {
        symbol: "BTC".into(),
        asset_index: 3,
        size_decimals: 5,
        universe_len: 4,
        response_bytes: 1,
        response_fingerprint: 1,
    }
}

pub fn btc_config() -> FeedConfig {
    FeedConfig::testnet("BTC", InstrumentId::new(1).unwrap(), BookProfile::Standard)
}

pub struct Setup {
    pub config: FeedConfig,
    pub behaviors: Vec<Behavior>,
    pub market_capacity: usize,
    pub capture_capacity: usize,
    pub high_jitter: bool,
}

impl Default for Setup {
    fn default() -> Self {
        Self {
            config: btc_config(),
            behaviors: Vec::new(),
            market_capacity: 256,
            capture_capacity: 1_024,
            high_jitter: false,
        }
    }
}

pub struct Harness {
    pub venue: Venue,
    pub market: mpsc::Receiver<Arc<MarketDataUpdate>>,
    pub capture: mpsc::Receiver<CaptureMessage>,
    pub gate: FeedGate,
    pub stats: Arc<FeedStats>,
    pub status: watch::Receiver<SourceStatus>,
    pub stop: watch::Sender<bool>,
    pub wall: TestWall,
    pub clock: TestClock,
    pub source: JoinHandle<Result<SourceSummary, SourceError>>,
}

impl Harness {
    pub fn start(setup: Setup) -> Self {
        let epoch = Instant::now();
        let (connector, venue) = FakeConnector::new(setup.behaviors);
        let (market_sender, market) = mpsc::channel(setup.market_capacity);
        let (capture_sender, capture) = mpsc::channel(setup.capture_capacity);
        let (status_sender, status) = watch::channel(SourceStatus::default());
        let (stop, stop_receiver) = watch::channel(false);
        let gate = FeedGate::new();
        let stats = Arc::new(FeedStats::default());
        let wall = TestWall::new(epoch);
        let clock = TestClock(epoch);
        let source = MarketDataSource::new(
            setup.config,
            btc_metadata(),
            connector,
            clock,
            wall.clone(),
            FixedJitter {
                high: setup.high_jitter,
            },
            SourceOutputs {
                market: market_sender,
                capture: capture_sender,
                gate: gate.clone(),
                stats: Arc::clone(&stats),
                status: status_sender,
            },
        )
        .expect("valid configuration");
        Self {
            venue,
            market,
            capture,
            gate,
            stats,
            status,
            stop,
            wall,
            clock,
            source: tokio::spawn(source.run(stop_receiver)),
        }
    }

    pub fn now_ms(&self) -> u64 {
        self.wall.true_now_ms()
    }

    pub fn generation(&self) -> Option<u64> {
        self.gate.state().current().map(|g| g.get())
    }

    /// Lets the source consume everything already delivered. Paused time only
    /// advances once every task is idle.
    pub async fn settle(&self) {
        tokio::time::sleep(Duration::from_millis(1)).await;
    }

    pub async fn peer(&mut self) -> Peer {
        timeout(PATIENCE, self.venue.peers.recv())
            .await
            .expect("a connection in time")
            .expect("connector alive")
    }

    pub async fn attempt(&mut self) -> Instant {
        timeout(PATIENCE, self.venue.attempts.recv())
            .await
            .expect("an attempt in time")
            .expect("connector alive")
    }

    /// Accepts the next connection and acknowledges its subscription.
    pub async fn subscribed(&mut self) -> Peer {
        let mut peer = self.peer().await;
        let (_, request) = peer.expect_sent().await;
        assert!(request.contains(r#""method":"subscribe""#), "{request}");
        peer.text(ack("BTC", false));
        self.settle().await;
        peer
    }

    pub async fn update(&mut self) -> Arc<MarketDataUpdate> {
        timeout(PATIENCE, self.market.recv())
            .await
            .expect("an update in time")
            .expect("source alive")
    }

    pub async fn record(&mut self) -> FeedRecord {
        match timeout(PATIENCE, self.capture.recv())
            .await
            .expect("a record in time")
            .expect("source alive")
        {
            CaptureMessage::Record(record) => record,
            other => panic!("expected a record, got {other:?}"),
        }
    }

    /// Reads capture records until the next generation end.
    pub async fn ended(&mut self) -> (u64, GenerationEndReason) {
        loop {
            if let FeedEvent::GenerationEnded {
                generation, reason, ..
            } = self.record().await.event
            {
                return (generation.get(), reason);
            }
        }
    }

    pub async fn wait_state(&mut self, state: SourceState) {
        timeout(PATIENCE, self.status.wait_for(|s| s.state == state))
            .await
            .expect("state in time")
            .expect("source alive");
    }

    /// Requests shutdown and returns the source result.
    pub async fn shutdown(&mut self) -> Result<SourceSummary, SourceError> {
        self.stop.send_replace(true);
        self.finished().await
    }

    pub async fn finished(&mut self) -> Result<SourceSummary, SourceError> {
        timeout(PATIENCE, &mut self.source)
            .await
            .expect("source stops in time")
            .expect("source did not panic")
    }

    /// Every message currently queued for capture.
    pub fn drain_capture(&mut self) -> Vec<CaptureMessage> {
        std::iter::from_fn(|| self.capture.try_recv().ok()).collect()
    }
}
