//! The market data consumer. In this lot it is the engine writer: it owns
//! the order book, applies every dequeued update and reports what it
//! observes. Formatting and logging happen here, after the engine call, never
//! inside the order book.

use crate::capture::CaptureStats;
use crate::clock::SessionClock;
use mm_domain::{BookSide, CumulativeQuantity, Imbalance, ImbalanceError, MidPrice, Price, Spread};
use mm_engine::{
    Applied, BookState, Clock, GenerationGate, MarketDataUpdate, MonotonicNanos, NonQuotableReason,
    OrderBook,
};
use mm_hyperliquid::{FeedGate, FeedStats, LatencyHistogram, SourceStatus};
use std::fmt;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, watch};
use tokio::time::{Instant, MissedTickBehavior, interval_at, sleep};
use tracing::{Level, debug, info, warn};

/// Shared read-only observability used by the periodic report.
#[derive(Clone)]
pub struct Diagnostics {
    pub feed: Arc<FeedStats>,
    pub capture: Arc<CaptureStats>,
    pub source: watch::Receiver<SourceStatus>,
    /// Receipt of a message to its dequeue by the consumer.
    pub ingress_latency: Arc<LatencyHistogram>,
    /// Latest state of the order book, for supervision.
    pub book: watch::Sender<BookState>,
}

/// Reporting settings of the consumer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ReportSettings {
    pub status_interval: Duration,
    /// Levels per side used by the reported imbalance.
    pub imbalance_levels: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ConsumerReport {
    pub accepted: u64,
    /// Updates of a generation the gate no longer names, or of a faulted one.
    pub discarded: u64,
    /// Updates refused by a contextual rule of the order book.
    pub rejected: u64,
    /// Transitions into a quotable book.
    pub became_quotable: u64,
    pub final_state: BookState,
    /// The last book at the end of the run, for the session report.
    pub final_book: Option<BookSummary>,
}

/// Owned copy of the book indicators at one instant, for logs and reports.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BookSummary {
    pub instrument_id: u32,
    pub generation: u64,
    pub sequence: u64,
    pub state: BookState,
    pub bid_depth: usize,
    pub ask_depth: usize,
    pub best_bid: Option<Price>,
    pub best_ask: Option<Price>,
    pub spread: Option<Spread>,
    pub mid: Option<MidPrice>,
    pub imbalance_levels: usize,
    pub bid_quantity: CumulativeQuantity,
    pub ask_quantity: CumulativeQuantity,
    pub imbalance: Result<Imbalance, ImbalanceError>,
    /// Monotonic age of the snapshot; `None` on a clock fault.
    pub age: Option<Duration>,
}

impl BookSummary {
    /// Reads the diagnostic view; `None` before the first accepted snapshot.
    pub fn of(
        book: &OrderBook,
        gate: &GenerationGate,
        now: MonotonicNanos,
        imbalance_levels: usize,
    ) -> Option<Self> {
        let view = book.diagnostic_view()?;
        Some(Self {
            instrument_id: view.instrument().get(),
            generation: view.generation().get(),
            sequence: view.sequence().get(),
            state: book.state(gate, now),
            bid_depth: view.bids().len(),
            ask_depth: view.asks().len(),
            best_bid: view.best_bid().map(|level| level.price),
            best_ask: view.best_ask().map(|level| level.price),
            spread: view.spread(),
            mid: view.mid(),
            imbalance_levels,
            bid_quantity: view.quantity(BookSide::Bids, imbalance_levels),
            ask_quantity: view.quantity(BookSide::Asks, imbalance_levels),
            imbalance: view.imbalance(imbalance_levels),
            age: view.age(now),
        })
    }
}

/// `state=quotable` or `state=non_quotable reason=stale`, and so on.
pub fn state_name(state: BookState) -> &'static str {
    match state {
        BookState::Unavailable => "unavailable",
        BookState::Quotable => "quotable",
        BookState::NonQuotable(_) => "non_quotable",
    }
}

pub fn reason_name(state: BookState) -> &'static str {
    match state {
        BookState::NonQuotable(reason) => reason.as_str(),
        _ => "-",
    }
}

fn fault_detail(state: BookState) -> Option<String> {
    match state {
        BookState::NonQuotable(NonQuotableReason::GenerationFaulted(error)) => {
            Some(error.to_string())
        }
        _ => None,
    }
}

impl fmt::Display for BookSummary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let price = |price: Option<Price>| price.map_or_else(|| "-".into(), format_price);
        write!(
            f,
            "instrument={} generation={} sequence={} state={} reason={} bids={} asks={} \
             best_bid={} best_ask={} spread={} mid={} imbalance_levels={} bid_qty={} \
             ask_qty={} imbalance={} imbalance_exact={} age_ms={}",
            self.instrument_id,
            self.generation,
            self.sequence,
            state_name(self.state),
            reason_name(self.state),
            self.bid_depth,
            self.ask_depth,
            price(self.best_bid),
            price(self.best_ask),
            self.spread.map_or_else(
                || "-".into(),
                |spread| format_atoms(spread.atoms().into(), 6)
            ),
            self.mid.map_or_else(|| "-".into(), format_mid),
            self.imbalance_levels,
            format_atoms(self.bid_quantity.atoms(), 6),
            format_atoms(self.ask_quantity.atoms(), 6),
            format_imbalance(self.imbalance),
            format_imbalance_exact(self.imbalance),
            self.age
                .map_or_else(|| "clock_fault".into(), |age| age.as_millis().to_string()),
        )
    }
}

/// Renders fixed-point atoms with `digits` fractional digits as a plain
/// decimal, trailing zeros removed. Integer arithmetic only.
pub fn format_atoms(atoms: u128, digits: u32) -> String {
    let scale = 10_u128.pow(digits);
    let whole = atoms / scale;
    let fraction = atoms % scale;
    if fraction == 0 {
        return whole.to_string();
    }
    let fraction = format!("{fraction:0width$}", width = digits as usize);
    format!("{whole}.{}", fraction.trim_end_matches('0'))
}

/// Renders fixed-point price atoms as a plain decimal.
pub fn format_price(price: Price) -> String {
    format_atoms(price.atoms().into(), 6)
}

/// The exact midpoint, with a seventh decimal digit when it holds a half atom.
pub fn format_mid(mid: MidPrice) -> String {
    // twice_atoms × 5 is the midpoint in units of 10^-7; below 2^68.
    format_atoms(mid.twice_atoms() * 5, 7)
}

/// The imbalance truncated toward zero to six decimals, for reading only.
pub fn format_imbalance(imbalance: Result<Imbalance, ImbalanceError>) -> String {
    let Ok(imbalance) = imbalance else {
        return "-".into();
    };
    let denominator = i128::try_from(imbalance.denominator()).ok();
    let millionths = imbalance
        .numerator()
        .checked_mul(1_000_000)
        .zip(denominator)
        .and_then(|(scaled, denominator)| scaled.checked_div(denominator));
    let Some(millionths) = millionths else {
        return "?".into();
    };
    let sign = if imbalance.numerator() < 0 { '-' } else { '+' };
    let magnitude = millionths.unsigned_abs();
    format!(
        "{sign}{}.{:06}",
        magnitude / 1_000_000,
        magnitude % 1_000_000
    )
}

/// The exact ratio `numerator/denominator`, or why it is undefined.
pub fn format_imbalance_exact(imbalance: Result<Imbalance, ImbalanceError>) -> String {
    match imbalance {
        Ok(imbalance) => format!("{}/{}", imbalance.numerator(), imbalance.denominator()),
        Err(ImbalanceError::NoLiquidity) => "no_liquidity".into(),
        Err(ImbalanceError::Overflow) => "overflow".into(),
    }
}

struct Consumer {
    book: OrderBook,
    gate: FeedGate,
    clock: SessionClock,
    diagnostics: Diagnostics,
    settings: ReportSettings,
    report: ConsumerReport,
}

impl Consumer {
    fn summary(&self) -> Option<BookSummary> {
        BookSummary::of(
            &self.book,
            self.gate.state(),
            self.clock.now(),
            self.settings.imbalance_levels,
        )
    }

    /// Re-evaluates eligibility and logs a transition.
    fn evaluate(&mut self) {
        let state = self.book.state(self.gate.state(), self.clock.now());
        let previous = self.report.final_state;
        if state == previous {
            return;
        }
        self.report.final_state = state;
        self.diagnostics.book.send_replace(state);
        if state.is_quotable() {
            self.report.became_quotable += 1;
            if let Some(summary) = self.summary() {
                info!(%summary, "order book quotable");
            }
        } else if previous.is_quotable() {
            warn!(
                reason = reason_name(state),
                fault = fault_detail(state),
                "order book not quotable"
            );
        } else {
            debug!(
                state = state_name(state),
                reason = reason_name(state),
                "order book state changed"
            );
        }
    }

    fn apply(&mut self, update: Arc<MarketDataUpdate>) {
        let now = self.clock.now();
        if let Some(latency) = now.checked_duration_since(update.received_at) {
            self.diagnostics.ingress_latency.record(latency);
        }
        match self.book.apply(&update, self.gate.state()) {
            Ok(Applied::Accepted) => {
                self.report.accepted += 1;
                // Formatting is skipped unless the level is enabled.
                if tracing::enabled!(Level::DEBUG)
                    && let Some(summary) = self.summary()
                {
                    debug!(%summary, "book applied");
                }
            }
            Ok(Applied::Discarded(reason)) => {
                self.report.discarded += 1;
                debug!(
                    generation = update.generation.get(),
                    sequence = update.sequence.get(),
                    ?reason,
                    "update discarded"
                );
            }
            Err(error) => {
                self.report.rejected += 1;
                if self
                    .book
                    .fault()
                    .is_some_and(|(generation, _)| generation == update.generation)
                {
                    self.gate.revoke_generation(update.generation);
                }
                warn!(
                    generation = update.generation.get(),
                    sequence = update.sequence.get(),
                    %error,
                    "update rejected by the order book; its generation is faulted"
                );
            }
        }
    }

    fn until(&self, deadline: MonotonicNanos) -> Duration {
        deadline
            .checked_duration_since(self.clock.now())
            .unwrap_or(Duration::ZERO)
    }

    fn log_status(&self) {
        let feed = self.diagnostics.feed.snapshot();
        let source = *self.diagnostics.source.borrow();
        let publish = self.diagnostics.feed.publish_latency.summary();
        let ingress = self.diagnostics.ingress_latency.summary();
        let source_age = self.diagnostics.feed.source_age.get();
        let book = self.summary().map_or_else(
            || "state=unavailable".to_owned(),
            |summary| summary.to_string(),
        );
        info!(
            source = ?source.state,
            generation = source.generation,
            books = feed.books_received,
            accepted = feed.accepted,
            duplicates = feed.duplicates,
            reordered = feed.reordered,
            malformed = feed.malformed,
            reconnects = feed.reconnects,
            stale = feed.source_stale + feed.freshness_expired,
            market_overflows = feed.market_overflows,
            capture_overflows = feed.capture_overflows,
            pongs = feed.pongs_received,
            source_age_ms = ?source_age,
            publish_p50_us = publish.p50.as_micros() as u64,
            publish_p99_us = publish.p99.as_micros() as u64,
            ingress_p99_us = ingress.p99.as_micros() as u64,
            capture_records = self.diagnostics.capture.records.get(),
            capture_backlog_peak = self.diagnostics.capture.backlog_peak(),
            "status"
        );
        info!(%book, "book");
    }
}

/// Consumes until the source drops the queue.
///
/// Gate changes are observed independently of the queue, and a timer expires
/// the book even when no message arrives.
pub async fn consume(
    mut updates: mpsc::Receiver<Arc<MarketDataUpdate>>,
    gate: FeedGate,
    book: OrderBook,
    clock: SessionClock,
    diagnostics: Diagnostics,
    settings: ReportSettings,
) -> ConsumerReport {
    let mut changes = gate.subscribe();
    let mut ticker = interval_at(
        Instant::now() + settings.status_interval,
        settings.status_interval,
    );
    ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut consumer = Consumer {
        book,
        gate,
        clock,
        diagnostics,
        settings,
        report: ConsumerReport {
            accepted: 0,
            discarded: 0,
            rejected: 0,
            became_quotable: 0,
            final_state: BookState::Unavailable,
            final_book: None,
        },
    };
    loop {
        let expiry = match consumer.report.final_state {
            BookState::Quotable => consumer.book.expires_at(),
            _ => None,
        };
        let wait = expiry.map(|deadline| consumer.until(deadline));
        tokio::select! {
            biased;
            // The consumer holds a gate handle, so the notifier stays alive.
            Ok(()) = changes.changed() => {}
            _ = ticker.tick() => consumer.log_status(),
            () = sleep(wait.unwrap_or_default()), if wait.is_some() => {}
            update = updates.recv() => match update {
                Some(update) => consumer.apply(update),
                None => break,
            },
        }
        consumer.evaluate();
    }
    consumer.evaluate();
    consumer.report.final_book = consumer.summary();
    consumer.report
}

#[cfg(test)]
mod tests {
    use super::{format_atoms, format_imbalance, format_imbalance_exact, format_mid, format_price};
    use mm_domain::{CumulativeQuantity, Imbalance, ImbalanceError, MidPrice, Price};

    fn price(atoms: u64) -> Price {
        Price::from_atoms(atoms).expect("positive")
    }

    #[test]
    fn formats_prices_without_floating_point() {
        for (atoms, text) in [
            (60_475_000_000, "60475"),
            (60_475_500_000, "60475.5"),
            (1, "0.000001"),
            (u64::MAX, "18446744073709.551615"),
        ] {
            assert_eq!(format_price(price(atoms)), text);
        }
        assert_eq!(format_atoms(13_600, 6), "0.0136");
        assert_eq!(format_atoms(0, 6), "0");
    }

    #[test]
    fn formats_the_exact_midpoint() {
        assert_eq!(
            format_mid(MidPrice::between(
                price(60_475_000_000),
                price(60_476_000_000)
            )),
            "60475.5"
        );
        assert_eq!(
            format_mid(MidPrice::between(
                price(60_475_000_000),
                price(60_475_000_001)
            )),
            "60475.0000005"
        );
        assert_eq!(
            format_mid(MidPrice::between(price(u64::MAX - 1), price(u64::MAX))),
            "18446744073709.5516145"
        );
    }

    #[test]
    fn formats_the_imbalance_exactly_and_truncated() {
        let ratio = |bid: u128, ask: u128| {
            Imbalance::from_quantities(
                CumulativeQuantity::from_atoms(bid),
                CumulativeQuantity::from_atoms(ask),
            )
        };
        assert_eq!(format_imbalance(ratio(3, 1)), "+0.500000");
        assert_eq!(format_imbalance(ratio(1, 2)), "-0.333333");
        assert_eq!(format_imbalance(ratio(0, 5)), "-1.000000");
        assert_eq!(format_imbalance(ratio(5, 5)), "+0.000000");
        assert_eq!(format_imbalance_exact(ratio(1, 2)), "-1/3");
        assert_eq!(format_imbalance(Err(ImbalanceError::NoLiquidity)), "-");
        assert_eq!(
            format_imbalance_exact(Err(ImbalanceError::NoLiquidity)),
            "no_liquidity"
        );
    }
}
