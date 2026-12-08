//! Read-only Testnet account-data campaign (Lot 08-C, specification
//! section 12; revised in Lot 08-C-R1). The plan is printed first; the
//! campaign runs only when the configuration carries the plan's digest as
//! the owner's approval. It uses the public trading-account address only,
//! signs nothing, and its report redacts the address. It has no writer and
//! no journal: it cannot apply, adopt or submit anything, and it cannot
//! activate a runtime or authorize execution.
//!
//! Lot 08-C-R1 changes: the observation window is a fixed duration that
//! starts once every subscription is acknowledged and the initial snapshots
//! arrived; every account-connection message is classified by channel and
//! phase; live rows are separated from historical ones by venue time; a
//! final acquisition at the window end checks stability; and a venue
//! consistency audit cross-checks orders, fills, fees, funding, realized PnL
//! and the final position.
//!
//! Lot 08-C-R2 (plan revision 3): the plan states the account-mode criterion
//! (only `disabled` is standard, ADR 0021), the order-history grouping by
//! venue order id across coins with identity coherence, and the mapping of
//! venue fills and settlements to attributed inputs (ADR 0020), which this
//! command still never applies.
//!
//! Lot 08-C-R3 (plan revision 4, final read-only qualification): the owner
//! performs a fixed manual sequence in the Testnet interface during a
//! 600-second window (a resting order placed and canceled, market fills, a
//! position held across a funding time, a full close). The command prints
//! the window times and the sequence on standard error, reads the order
//! history after the window so the window's orders are audited, reconciles
//! every row added during the window with the rows received live, and adds
//! a live qualification: account mode, perps collateral and its change, live
//! orders, live fills, streamed positions and coverage. The command itself
//! still never sends an order: every order in the window is the owner's and
//! is classified as foreign.
//!
//! Lot 08-C-R3 hardening (plan revision 5): T0 is announced only when every
//! owner precondition holds (standard mode, sufficient perps collateral,
//! flat on every coin, no open order, a healthy stream, enough window time,
//! a venue-valid S1 price and order values above the minimum). Live rows
//! are separated from historical replay and boundary rows by venue time,
//! and coverage counts only events after T0. Live orders and fills are
//! reconciled in both directions, streamed positions follow the window's
//! fill chain in arrival order, live funding is required when the schedule
//! expects a settlement and reported UNQUALIFIED otherwise, and the verdict
//! is QUALIFIED only when every required check passes.
//!
//! Lot 08-C-R3 correction R3-F1 (plan revision 6): live orders are compared
//! with `historicalOrders` field by field (status, side, owner, instrument,
//! placement and status times, limit price, original and remaining sizes)
//! on the values the venue sent. A foreign row's limit price and sizes are
//! the adapter's observed values, never its engine placeholders; a value
//! either side does not decode is unavailable, never zero and never an
//! agreement. Each field has its own diagnostic, and the owner-only detail
//! keeps every live order row so that the comparison can be re-derived.

mod audit;
mod live;

use crate::account_data::{
    Acquired, AcquisitionConfig, AcquisitionError, Coordinator, Decision, FenceCause, Stage,
    acquire,
};
use audit::{Inputs, MAX_STATUS_CHECKS, Stability, iso, quantity};
use live::{
    BOUNDARY_MS, Collateral, LiveInputs, LiveRows, MANUAL_END_S, MANUAL_MARGIN_S, MANUAL_SEQUENCE,
    Readiness, Schedule, reconcile,
};
use mm_domain::{CurrencyId, ExchangeOrderId, InstrumentId, Price, SessionId};
use mm_engine::risk::RiskEvent;
use mm_engine::{ExecutionEvent, ExecutionMode, Input, TradingConfig, TradingState};
use mm_hyperliquid::account::InfoClient;
use mm_hyperliquid::account_stream::{ControlCounts, Evidence, StreamError, UserSession};
use mm_hyperliquid::book::{BookBuffer, decode_book, validate_book};
use mm_hyperliquid::detail::{OrderDetail, parse_order_details, parse_status_detail};
use mm_hyperliquid::exchange::WalletAddress;
use mm_hyperliquid::info::{
    DEFAULT_WEIGHT_PER_MINUTE, HttpInfo, InfoRequest, InfoSource, RequestBudget,
};
use mm_hyperliquid::private::{
    AccountState, Fault, FillObservation, FillRow, FundingObservation, FundingRow, Owner,
};
use mm_hyperliquid::scope::{
    AccountScope, Network, ObservationSession, Redacted, SigningWallet, TradingAccount, plan_digest,
};
use mm_hyperliquid::wire::{Inbound, decode_envelope, subscribe_message, verify_ack};
use mm_hyperliquid::{
    BookProfile, Connection, Connector, Frame, InstrumentMetadata, MetadataEndpoint,
    WebSocketConnection, WebSocketConnector, fetch_metadata,
};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::future::Future;
use std::io::Read;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::time::{Instant, sleep_until, timeout, timeout_at};

const MAX_CONFIG_BYTES: u64 = 8 * 1024;
const MAX_MESSAGE_BYTES: usize = 256 * 1024;
const MAX_FRAMES: u64 = 20_000;
/// Connection, five acknowledgements, initial snapshots and the first book.
const STARTUP_LIMIT: Duration = Duration::from_secs(30);
/// The final acquisition, with the account stream still open.
const FINAL_LIMIT: Duration = Duration::from_secs(30);
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfigFile {
    account: String,
    #[serde(default)]
    signing_wallet: Option<String>,
    session_start_ms: u64,
    trading_session: u64,
    request_timeout_ms: u64,
    duration_ms: u64,
    #[serde(default)]
    approved_plan: Option<String>,
}

struct Config {
    account: TradingAccount,
    signer: Option<SigningWallet>,
    session_start_ms: u64,
    trading_session: SessionId,
    request_timeout: Duration,
    duration: Duration,
    approved_plan: Option<String>,
}

impl Config {
    fn read(path: &Path) -> Result<Self, String> {
        let mut bytes = Vec::new();
        File::open(path)
            .and_then(|file| file.take(MAX_CONFIG_BYTES + 1).read_to_end(&mut bytes))
            .map_err(|error| format!("configuration file: {}", error.kind()))?;
        if bytes.len() as u64 > MAX_CONFIG_BYTES {
            return Err("configuration file exceeds its byte limit".into());
        }
        let file: ConfigFile =
            serde_json::from_slice(&bytes).map_err(|_| "invalid observation configuration")?;
        let account = TradingAccount::new(
            WalletAddress::parse(&file.account).map_err(|_| "invalid public account address")?,
        );
        let signer = file
            .signing_wallet
            .as_deref()
            .map(|text| {
                WalletAddress::parse(text)
                    .map(SigningWallet::new)
                    .map_err(|_| "invalid public signing wallet address")
            })
            .transpose()?;
        if signer.is_some_and(|signer| signer.address() == account.address()) {
            return Err("the signing wallet must differ from the trading account".into());
        }
        if !(100..=10_000).contains(&file.request_timeout_ms)
            || !(1_000..=600_000).contains(&file.duration_ms)
            || file.session_start_ms == 0
        {
            return Err("observation duration, timeout or session start is out of range".into());
        }
        Ok(Self {
            account,
            signer,
            session_start_ms: file.session_start_ms,
            trading_session: SessionId::new(file.trading_session)
                .ok_or("trading session must be nonzero")?,
            request_timeout: Duration::from_millis(file.request_timeout_ms),
            duration: Duration::from_millis(file.duration_ms),
            approved_plan: file.approved_plan,
        })
    }
}

/// The campaign the owner approves. It names the full public address so
/// the owner can check it; the run report redacts it.
fn plan_text(config: &Config) -> String {
    let mut text = String::new();
    let network = Network::Testnet;
    let session = config.trading_session.get();
    let mut line = |value: String| {
        text.push_str(&value);
        text.push('\n');
    };
    line("READ-ONLY TESTNET ACCOUNT OBSERVATION PLAN (Lot 08-C-R3, revision 6)".into());
    line(format!("network: {}", network.as_str()));
    line(format!("info endpoint: {}", network.info_url()));
    line(format!("websocket endpoint: {}", network.websocket_url()));
    line(format!(
        "public trading account: {}",
        config.account.address()
    ));
    line(match config.signer {
        Some(signer) => format!(
            "public signing wallet (role check only): {}",
            signer.address()
        ),
        None => "public signing wallet: none".into(),
    });
    line(format!(
        "history start: {} ({}); orders, fills and funding from this time are audited",
        config.session_start_ms,
        iso(config.session_start_ms)
    ));
    line(format!(
        "trading session namespace for client order identifiers: {session}; the engine \
         submitted no order in it, so every venue order is expected to be foreign"
    ));
    line(
        "subscriptions: l2Book BTC (public, first book only); orderUpdates, userFills, \
         userFundings, allDexsClearinghouseState, userEvents (account)"
            .into(),
    );
    line(format!(
        "startup: account connection, five acknowledgements, the fills, funding and account \
         snapshots and the first public book within {} ms, else the command stops",
        STARTUP_LIMIT.as_millis()
    ));
    line(format!(
        "observation window: fixed {} ms from the moment every subscription is acknowledged and \
         the initial snapshots are received; the command does not end earlier unless the account \
         stream faults; heartbeat ping after 20000 ms without a message, pong required within \
         5000 ms",
        config.duration.as_millis()
    ));
    line(
        "initial acquisition (at window start): userAbstraction; clearinghouseState and \
         frontendOpenOrders (pass A); historicalOrders; userFillsByTime and userFunding from the \
         history start (paginated, at most 64 pages each); clearinghouseState and \
         frontendOpenOrders (pass B)"
            .into(),
    );
    line(format!(
        "final acquisition (at window end, account stream still open, at most {} ms): the same \
         requests as the initial acquisition, then the audit reads",
        FINAL_LIMIT.as_millis()
    ));
    line(format!(
        "audit reads (after the final acquisition, so the window's orders are included): \
         historicalOrders (report decoding); orderStatus by venue order id for at most \
         {MAX_STATUS_CHECKS} BTC orders placed, updated or filled since the history start"
    ));
    line(format!(
        "weight budget: {DEFAULT_WEIGHT_PER_MINUTE} per minute, one request in flight, at most 256 \
         requests per acquisition{}",
        if config.signer.is_some() {
            "; userRole x2 for the signing wallet"
        } else {
            "; no userRole request"
        }
    ));
    line(
        "never used by this command: exchange endpoint, signed action, order, cancellation, \
         transfer, leverage or margin change"
            .into(),
    );
    line(format!(
        "preconditions (checked by the command at the end of the initial acquisition; T0 is \
         announced only when all hold, otherwise standard error prints PRECONDITION FAILED and the \
         owner must not trade): account mode \"disabled\"; BTC position zero in pass A, pass B, \
         the account summary and the last account stream frame; no position on another coin or \
         DEX; no open order on any coin in pass A and pass B; pass A equal to pass B; no stream \
         fault, coordinator neither fenced nor disconnected, live rows within limits; the \
         sequence ends at least {MANUAL_MARGIN_S}s before the window closes; S1 price = {}% of \
         the first best bid rounded down to a valid venue price (5 significant figures, at most \
         6 - szDecimals decimals) and below the best bid; every manual size a multiple of the \
         size step; every manual order value (S1 at the S1 price, buys at the best ask, sells at \
         the best bid) at least {} USDC ({}% of the {} USDC minimum order value); withdrawable \
         at least {}% of the {} BTC maximum position at the best ask",
        live::S1_PRICE_PERCENT,
        audit::usdc(live::MIN_ORDER_VALUE * live::ORDER_VALUE_MARGIN_PERCENT / 100),
        live::ORDER_VALUE_MARGIN_PERCENT,
        audit::usdc(live::MIN_ORDER_VALUE),
        live::COLLATERAL_COVER_PERCENT,
        quantity(i128::from(live::MAX_POSITION_ATOMS))
    ));
    line(format!(
        "manual sequence (the owner, in the Testnet web interface, BTC perpetual only, starting at \
         T0 = the end of the initial acquisition once the preconditions hold, printed on standard \
         error with absolute UTC times): {}; every manual action ends by T0+{MANUAL_END_S}s and at \
         least {MANUAL_MARGIN_S}s before the window closes; no transfer, leverage, margin or mode \
         change and no other coin during the window",
        MANUAL_SEQUENCE
            .iter()
            .map(|(offset, step)| format!("T0+{offset}s {step}"))
            .collect::<Vec<_>>()
            .join("; ")
    ));
    line(
        "progress: standard error prints the window opening, the precondition result, T0, each \
         step's UTC time, the S1 price, whether a settlement is expected, the stop time and the \
         window closing; no address or identifier"
            .into(),
    );
    line(format!(
        "message classification: every account-connection message is counted once by channel and \
         phase (startup, window, final); snapshot rows are historical; update rows are live when \
         their venue time is more than {BOUNDARY_MS} ms after the connection, historical replay \
         when more than {BOUNDARY_MS} ms before it, boundary otherwise; historical and boundary \
         rows never count as live evidence, and coverage counts only events more than \
         {BOUNDARY_MS} ms after T0"
    ));
    line(
        "audit checks: history start, stream snapshot against REST, fill identities, orders \
         against fills, orderStatus against historicalOrders, position chain, final position, \
         realized PnL (independent average cost, 0.000001 USDC per fill), fee rates (1 ppm per \
         liquidity class), funding against position, foreign classification, window stability; \
         they run on the REST history read after the window; window stability requires the \
         initial history unchanged, every row added in the window received live with the same \
         payload, every live row in the final history, pass A equal to pass B and the initial \
         position on the initial fill chain"
            .into(),
    );
    line(format!(
        "live qualification checks: preconditions (as above, at T0); account mode (\"disabled\" \
         in both acquisitions); perps collateral (account value and withdrawable above zero in \
         both acquisitions, initial withdrawable at least the sequence's requirement); collateral \
         change (account value change equal to the window's closedPnl - fees + funding within \
         0.000001 USDC per row, flat at both acquisitions); live orders (both directions: the \
         last live orderUpdates row of every live order equals its historicalOrders row on \
         every field, status, side, owner, instrument, placement time, status time, limit \
         price, original size and remaining size, compared on the venue's values: the \
         observed values of a foreign row, never placeholders; a field either side does not \
         decode is unavailable and fails, never zero; one diagnostic per field; every BTC \
         order placed or changed live in historicalOrders has a live update, no status time \
         going back and nothing after a terminal status); live fills (both directions: every \
         update row identical in the final REST history and every live row linked to a known \
         order, every REST fill with a live venue time received live); live position (the \
         window's added fills ordered by venue time and, at equal times, by start-position \
         linkage from the initial position, each linked, ending at the final position; the \
         streamed positions in arrival order follow the chain points without going back, \
         repeats and skipped points allowed for delivery delays across channels; the last \
         streamed position is the chain end); live funding (required when the hold covers a \
         full hour with {}s after it: a live settlement within {}s after the hour, on a non-zero \
         position equal to the window chain at its time, confirmed by the final history; \
         otherwise reported UNQUALIFIED and not required, an inconsistent settlement still \
         fails); live coverage (after T0 only: T0 announced, an order seen open then canceled, a \
         fill, a non-zero streamed position, flat with no open order and a flat last streamed \
         position at the end, rows within limits)",
        live::FUNDING_MARGIN_MS / 1_000,
        live::FUNDING_MARGIN_MS / 1_000
    ));
    line(
        "verdict: QUALIFIED only when every required check is PASS; required are the 12 audit \
         checks and the live checks, funding_position and live_funding only when a settlement \
         is expected; a required check that is N/A or any FAIL gives NOT QUALIFIED; QUALIFIED \
         covers read-only observation only, execution stays NO-GO"
            .into(),
    );
    line(
        "account mode: supported only when userAbstraction answers exactly \"disabled\" \
         (standard); default, unifiedAccount, portfolioMargin, dexAbstraction and any other \
         answer hold the coordinator as unsupported; the report prints account_mode and \
         account_mode_class; the command never changes the mode"
            .into(),
    );
    line(
        "order history: historicalOrders rows are grouped by venue order id across coins; the \
         latest status row represents the order; repeated rows and equal timestamps are \
         tolerated; two terminal statuses or a different side, original size, placement time, \
         coin, owner or client-identifier presence within one order fail the order checks"
            .into(),
    );
    line(
        "funding attribution: stream fills and settlements are mapped to venue fills (venue time, \
         start position), foreign activity and venue settlements (szi) and counted, never applied; \
         history settlements enter a candidate only when attributed to the session's own fills"
            .into(),
    );
    line(format!(
        "foreign activity: an order is the engine's only when its client order id carries \
         trading session {session}; every other order, its fills and funding on a position built \
         by them are foreign; foreign activity is classified and reported, never applied or \
         adopted"
    ));
    line(
        "authority: no writer and no journal exist in this command; a reconciliation candidate, \
         if built, is never submitted; venue-observed evidence stays non-authoritative; \
         execution stays unavailable"
            .into(),
    );
    line(
        "output: redacted report on standard output: summary sections for the repository and an \
         owner-only detail section (times, sides, prices, sizes, fees, PnL, and every live \
         orderUpdates row with its field comparison; no address, order id, trade id or \
         transaction hash)"
            .into(),
    );
    line(
        "retention: nothing is written to disk by the command; the operator keeps the report \
         outside the repository and commits the summary sections only"
            .into(),
    );
    line("credentials: none; no private key is read and no action is signed".into());
    text
}

/// Prints the plan and the digest to copy into `approved_plan`.
pub fn plan(path: &Path) -> Result<String, String> {
    let config = Config::read(path)?;
    let text = plan_text(&config);
    let digest = plan_digest(&text);
    Ok(format!(
        "{text}plan digest: {digest}\nTo approve, set \"approved_plan\": \"{digest}\" in the configuration.\n"
    ))
}

fn wall_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|duration| u64::try_from(duration.as_millis()).ok())
        .unwrap_or(0)
}

pub fn run(path: &Path) -> Result<String, String> {
    let config = Config::read(path)?;
    let digest = plan_digest(&plan_text(&config));
    if config.approved_plan.as_deref() != Some(digest.as_str()) {
        return Err(
            "the campaign is not approved: run --testnet-observe-plan and record its digest in \
             \"approved_plan\" after the owner's approval"
                .into(),
        );
    }
    let metadata = fetch_metadata(&MetadataEndpoint::testnet(), "BTC", config.request_timeout)
        .map_err(|error| format!("Testnet BTC metadata: {error}"))?;
    let scope = AccountScope::btc_testnet(
        config.account,
        config.signer,
        InstrumentId::new(1).expect("nonzero"),
        metadata.size_step_atoms(),
        config.trading_session,
        CurrencyId::new(1).expect("nonzero"),
    )
    .map_err(|error| format!("account scope: {error:?}"))?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .map_err(|error| format!("observation runtime: {}", error.kind()))?;
    let result = runtime.block_on(observe(config, scope, metadata));
    runtime.shutdown_background();
    result
}

async fn public_book(
    metadata: &InstrumentMetadata,
    deadline: Instant,
) -> Result<(Price, Price), String> {
    let mut connector = WebSocketConnector::testnet(MAX_MESSAGE_BYTES).map_err(|_| "public TLS")?;
    let mut connection = timeout_at(deadline, connector.connect())
        .await
        .map_err(|_| "public connect deadline")?
        .map_err(|_| "public connection failed")?;
    let subscription = subscribe_message("BTC", BookProfile::Standard)
        .map_err(|_| "public subscription encoding")?;
    timeout_at(deadline, connection.send_text(subscription.into()))
        .await
        .map_err(|_| "public subscribe deadline")?
        .map_err(|_| "public subscription failed")?;
    let mut acknowledged = false;
    let mut buffer = BookBuffer::with_depth(64);
    let result = loop {
        let frame = timeout_at(deadline, connection.next_frame())
            .await
            .map_err(|_| "public sample deadline")?
            .map_err(|_| "public session stopped")?;
        let text = match frame {
            Frame::Text(text) => text,
            Frame::Ping | Frame::Pong => continue,
            _ => return Err("unexpected public frame".into()),
        };
        match decode_envelope(&text).map_err(|_| "malformed public frame")? {
            Inbound::SubscriptionResponse(data) => {
                verify_ack(data, "BTC", BookProfile::Standard)
                    .map_err(|_| "wrong public subscription acknowledgement")?;
                acknowledged = true;
            }
            Inbound::L2Book(data) if acknowledged => {
                let header = decode_book(data, &mut buffer).map_err(|_| "invalid public book")?;
                if header.coin != "BTC" || header.fast {
                    return Err("wrong public book scope".into());
                }
                validate_book(&buffer, metadata.size_step_atoms())
                    .map_err(|_| "invalid public constraints")?;
                if let (Some(bid), Some(ask)) = (buffer.bids().first(), buffer.asks().first()) {
                    break (bid.price, ask.price);
                }
            }
            Inbound::Error(_) => return Err("Testnet denied the public subscription".into()),
            _ => {}
        }
    };
    let _ = timeout(Duration::from_secs(1), connection.close()).await;
    Ok(result)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Phase {
    Startup,
    Window,
    Final,
}

const PHASES: [Phase; 3] = [Phase::Startup, Phase::Window, Phase::Final];

impl Phase {
    const fn index(self) -> usize {
        self as usize
    }

    const fn name(self) -> &'static str {
        match self {
            Self::Startup => "startup",
            Self::Window => "window",
            Self::Final => "final",
        }
    }
}

/// Frames and rows of one channel in one phase.
#[derive(Clone, Copy, Debug, Default)]
struct Rows {
    frames: u64,
    rows: u64,
    live: u64,
    replayed: u64,
    boundary: u64,
    engine: u64,
    foreign: u64,
    unattributed: u64,
}

impl Rows {
    fn time(&mut self, time_ms: u64, connected_ms: u64) {
        match live::timing(time_ms, connected_ms) {
            live::Timing::Historical => self.replayed += 1,
            live::Timing::Live => self.live += 1,
            live::Timing::Boundary => self.boundary += 1,
        }
    }

    fn add(&mut self, other: &Self) {
        self.frames += other.frames;
        self.rows += other.rows;
        self.live += other.live;
        self.replayed += other.replayed;
        self.boundary += other.boundary;
        self.engine += other.engine;
        self.foreign += other.foreign;
        self.unattributed += other.unattributed;
    }
}

/// Every evidence frame by channel and phase.
#[derive(Debug, Default)]
struct Tally {
    orders: [Rows; 3],
    fills_snapshot: [Rows; 3],
    fills_update: [Rows; 3],
    funding_snapshot: [Rows; 3],
    funding_update: [Rows; 3],
    /// Frames; rows count state changes.
    account: [Rows; 3],
    /// `userEvents` fills or funding (duplicates of the main streams).
    user_events: [Rows; 3],
    /// `userEvents` non-user cancellations; rows count cancellations.
    non_user_cancels: [Rows; 3],
    frames: u64,
}

impl Tally {
    fn total(rows: &[Rows; 3]) -> Rows {
        let mut total = Rows::default();
        for phase in rows {
            total.add(phase);
        }
        total
    }
}

/// Writer events the coordinator mapped. Nothing is submitted: this
/// command has no writer and no journal.
#[derive(Debug, Default)]
struct Mapped {
    sessions: u64,
    accounts: u64,
    fills: u64,
    lifecycle: u64,
    funding: u64,
    /// Lot 08-C-R2 venue facts: fills with venue time and start position,
    /// fills of known foreign orders, settlements with the venue position.
    venue_fills: u64,
    foreign_activity: u64,
    venue_funding: u64,
    queue_faults: u64,
    other: u64,
}

impl Mapped {
    fn count(events: &[RiskEvent]) -> Self {
        let mut mapped = Self::default();
        for event in events {
            match event {
                RiskEvent::Private(_) => mapped.sessions += 1,
                RiskEvent::Account(_) => mapped.accounts += 1,
                RiskEvent::QueueFault => mapped.queue_faults += 1,
                RiskEvent::PrivateFact { input, .. } => match input {
                    Input::Execution(ExecutionEvent::Fill(_)) => mapped.fills += 1,
                    Input::Execution(_) => mapped.lifecycle += 1,
                    Input::Funding(_) => mapped.funding += 1,
                    Input::VenueFill(_) => mapped.venue_fills += 1,
                    Input::ForeignActivity { .. } => mapped.foreign_activity += 1,
                    Input::VenueFunding(_) => mapped.venue_funding += 1,
                    _ => mapped.other += 1,
                },
                _ => mapped.other += 1,
            }
        }
        mapped
    }
}

/// Stream-side state of the campaign.
struct Stream {
    session: UserSession<WebSocketConnection>,
    coordinator: Coordinator,
    tally: Tally,
    events: Vec<RiskEvent>,
    /// Owners of orders seen on the stream.
    owners: BTreeMap<u64, Owner>,
    snapshot_fills: Vec<FillObservation>,
    snapshot_funding: Vec<FundingObservation>,
    last_account: Option<AccountState>,
    /// Lot 08-C-R3 stream rows (see [`LiveRows`]). The live qualification
    /// separates live rows from historical replay and boundary rows by
    /// venue time.
    live: LiveRows,
    started: Instant,
    connected_ms: u64,
    window_end: Option<Instant>,
    fault: Option<(StreamError, Instant)>,
}

fn comparable(state: &AccountState) -> AccountState {
    AccountState {
        time_ms: None,
        ..*state
    }
}

impl Stream {
    fn phase(&self, now: Instant) -> Phase {
        match self.window_end {
            None => Phase::Startup,
            Some(end) if now < end => Phase::Window,
            Some(_) => Phase::Final,
        }
    }

    fn monotonic(&self, at: Instant) -> mm_engine::MonotonicNanos {
        mm_engine::MonotonicNanos::new(
            u64::try_from(at.duration_since(self.started).as_nanos()).unwrap_or(u64::MAX),
        )
    }

    fn frame(&mut self, evidence: Evidence) -> Result<(), String> {
        let now = Instant::now();
        let phase = self.phase(now).index();
        let connected = self.connected_ms;
        self.tally.frames += 1;
        if self.tally.frames > MAX_FRAMES {
            return Err("account frame limit reached".into());
        }
        self.live.collect(&evidence, wall_ms());
        match &evidence {
            Evidence::Orders(rows) => {
                let tally = &mut self.tally.orders[phase];
                tally.frames += 1;
                for row in rows {
                    tally.rows += 1;
                    tally.time(row.status_ms.unwrap_or(row.placed_ms), connected);
                    match row.owner {
                        Owner::Ours(_) if row.instrument => tally.engine += 1,
                        _ => tally.foreign += 1,
                    }
                    self.owners.insert(row.oid.get(), row.owner);
                }
            }
            Evidence::Fills { snapshot, rows } => {
                let tally = if *snapshot {
                    self.snapshot_fills.extend(rows.iter().copied());
                    &mut self.tally.fills_snapshot[phase]
                } else {
                    &mut self.tally.fills_update[phase]
                };
                tally.frames += 1;
                for row in rows {
                    tally.rows += 1;
                    tally.time(row.time_ms(), connected);
                    match row {
                        FillObservation::Foreign { .. } => tally.foreign += 1,
                        FillObservation::Instrument(fill) => match self.owners.get(&fill.oid.get())
                        {
                            Some(Owner::Ours(_)) => tally.engine += 1,
                            Some(Owner::Foreign) => tally.foreign += 1,
                            None => tally.unattributed += 1,
                        },
                    }
                }
            }
            Evidence::Funding { snapshot, rows } => {
                let tally = if *snapshot {
                    self.snapshot_funding.extend(rows.iter().copied());
                    &mut self.tally.funding_snapshot[phase]
                } else {
                    &mut self.tally.funding_update[phase]
                };
                tally.frames += 1;
                for row in rows {
                    tally.rows += 1;
                    tally.time(row.time_ms(), connected);
                    match row {
                        FundingObservation::Foreign { .. } => tally.foreign += 1,
                        // Funding names no order: its owner is the owner of
                        // the position, which the audit attributes.
                        FundingObservation::Instrument(_) => tally.unattributed += 1,
                    }
                }
            }
            Evidence::Account(state) => {
                let tally = &mut self.tally.account[phase];
                tally.frames += 1;
                if self
                    .last_account
                    .is_some_and(|last| comparable(&last) != comparable(state))
                {
                    tally.rows += 1;
                }
                self.last_account = Some(*state);
            }
            Evidence::UserEventDuplicate => {
                let tally = &mut self.tally.user_events[phase];
                tally.frames += 1;
                tally.rows += 1;
            }
            Evidence::NonUserCancel(count) => {
                let tally = &mut self.tally.non_user_cancels[phase];
                tally.frames += 1;
                tally.rows += *count as u64;
            }
        }
        let at = self.monotonic(now);
        self.coordinator
            .stream(evidence, at, &mut self.events)
            .map_err(|error| format!("coordinator: {error}"))
    }

    fn fail(&mut self, error: StreamError) {
        let now = Instant::now();
        let cause = match error {
            StreamError::Normalization(Fault::Conflict) => FenceCause::Conflict,
            StreamError::Normalization(fault) => FenceCause::Malformed(fault),
            StreamError::Capacity => FenceCause::Overflow,
            _ => FenceCause::Disconnect,
        };
        let at = self.monotonic(now);
        self.coordinator.fence(cause, at, &mut self.events);
        self.fault = Some((error, now));
    }

    /// Runs `work` while reading the account stream; stops reading after a
    /// fault. `deadline` bounds each stream read.
    async fn drive<T>(
        &mut self,
        work: impl Future<Output = T>,
        deadline: Instant,
    ) -> Result<T, String> {
        tokio::pin!(work);
        loop {
            tokio::select! {
                output = &mut work => return Ok(output),
                frame = self.session.next(deadline), if self.fault.is_none() => match frame {
                    Ok(Some(evidence)) => self.frame(evidence)?,
                    Ok(None) => {}
                    Err(error) => self.fail(error),
                },
            }
        }
    }

    fn live_financial_rows(&self) -> u64 {
        [Phase::Window, Phase::Final]
            .iter()
            .map(|phase| {
                let fills = self.tally.fills_update[phase.index()];
                let funding = self.tally.funding_update[phase.index()];
                fills.live + fills.boundary + funding.live + funding.boundary
            })
            .sum()
    }

    fn engine_rows(&self) -> u64 {
        Tally::total(&self.tally.orders).engine + Tally::total(&self.tally.fills_update).engine
    }
}

/// Report-only reads after the initial acquisition.
#[derive(Default)]
struct AuditReads {
    orders: Vec<OrderDetail>,
    statuses: Vec<(ExchangeOrderId, Option<OrderDetail>)>,
    candidates: usize,
    requests: u32,
    error: Option<String>,
}

struct AuditReader<'a> {
    source: &'a mut HttpInfo,
    budget: &'a mut RequestBudget,
    scope: &'a AccountScope,
    requests: u32,
}

impl AuditReader<'_> {
    fn read(&mut self, request: InfoRequest) -> Result<Vec<u8>, String> {
        self.budget
            .charge(wall_ms(), &request)
            .map_err(|_| "local weight budget exhausted".to_owned())?;
        self.requests += 1;
        self.source
            .post(&request.body(self.scope.account))
            .map_err(|error| format!("{} {error}", request.name()))
    }
}

fn audit_reads(
    source: &mut HttpInfo,
    budget: &mut RequestBudget,
    scope: &AccountScope,
    start_ms: u64,
    fills: &[FillRow],
) -> AuditReads {
    let mut reader = AuditReader {
        source,
        budget,
        scope,
        requests: 0,
    };
    let mut reads = AuditReads::default();
    let orders = reader.read(InfoRequest::HistoricalOrders).and_then(|body| {
        parse_order_details(&body, scope).map_err(|fault| format!("historicalOrders {fault}"))
    });
    match orders {
        Ok(orders) => {
            reader
                .budget
                .charge_rows(wall_ms(), &InfoRequest::HistoricalOrders, orders.len());
            reads.orders = orders;
        }
        Err(error) => {
            reads.error = Some(error);
            reads.requests = reader.requests;
            return reads;
        }
    }
    let mut eligible: Vec<(u64, u64)> = reads
        .orders
        .iter()
        .filter(|detail| {
            detail.instrument && (detail.placed_ms >= start_ms || detail.status_ms >= start_ms)
        })
        .map(|detail| (detail.placed_ms, detail.oid.get()))
        .collect();
    let listed: BTreeSet<u64> = eligible.iter().map(|(_, oid)| *oid).collect();
    eligible.extend(
        fills
            .iter()
            .filter(|fill| !listed.contains(&fill.oid.get()))
            .map(|fill| (fill.time_ms, fill.oid.get())),
    );
    eligible.sort_unstable();
    eligible.dedup_by_key(|(_, oid)| *oid);
    reads.candidates = eligible.len();
    for (_, oid) in eligible.into_iter().take(MAX_STATUS_CHECKS) {
        let oid = ExchangeOrderId::new(oid);
        let answer = reader
            .read(InfoRequest::OrderStatusByOid(oid))
            .and_then(|body| {
                parse_status_detail(&body, scope, oid)
                    .map_err(|fault| format!("orderStatus {fault}"))
            });
        match answer {
            Ok(answer) => reads.statuses.push((oid, answer)),
            Err(error) => {
                reads.error = Some(error);
                break;
            }
        }
    }
    reads.requests = reader.requests;
    reads
}

/// One acquisition with its monotonic bounds.
struct Timed<T> {
    value: T,
    started: Instant,
    finished: Instant,
}

fn timed<T>(work: impl FnOnce() -> T) -> Timed<T> {
    let started = Instant::now();
    let value = work();
    Timed {
        value,
        started,
        finished: Instant::now(),
    }
}

struct InitialReads {
    acquired: Timed<Result<Acquired, AcquisitionError>>,
    source: HttpInfo,
    budget: RequestBudget,
}

/// One progress line on standard error, for the owner's manual sequence.
/// No address, identifier or amount.
fn progress(text: &str) {
    eprintln!("[campaign] {text}");
}

/// Prints T0 and the manual schedule once every precondition holds;
/// otherwise prints why the owner must not trade.
fn announce(preconditions: &audit::Check, schedule: Option<&Schedule>) {
    let Some(schedule) = schedule else {
        progress(&format!(
            "PRECONDITION FAILED: do not trade; the report records it: {}",
            preconditions.note
        ));
        return;
    };
    progress(&format!("preconditions hold: {}", preconditions.note));
    progress(&format!(
        "T0 = {}: the manual sequence may start",
        iso(schedule.t0_ms)
    ));
    for (offset, step) in MANUAL_SEQUENCE {
        progress(&format!(
            "  {} (T0+{offset}s) {step}",
            iso(schedule.at(offset))
        ));
    }
    progress(&format!(
        "  S1 limit price: {} (venue-valid, at most {}% of the first best bid)",
        quantity(i128::from(schedule.s1_price.atoms())),
        live::S1_PRICE_PERCENT
    ));
    progress(&match schedule.funding_hour {
        Some(hour) => format!(
            "  funding: the position is held across {}; a live settlement is expected and required",
            iso(hour)
        ),
        None => "  funding: no full hour inside the hold; funding will be reported UNQUALIFIED"
            .to_owned(),
    });
    progress(&format!(
        "every manual action must be finished by {}; the window closes at {}",
        iso(schedule.stop_ms),
        iso(schedule.window_end_ms)
    ));
}

fn acquisition_summary(acquired: &Result<Acquired, AcquisitionError>) -> String {
    match acquired {
        Ok(acquired) => format!(
            "account_mode={} account_mode_class={:?} requests={} pass_a_equals_pass_b={} fills_window={:?} \
             funding_window={:?} fills={} other_coin_fills={} fundings={} other_coin_fundings={} \
             our_open_orders={} foreign_open_orders={} foreign_positions={} \
             venue_position={} indexed_orders={}",
            acquired.mode.wire(),
            acquired.mode,
            acquired.requests,
            acquired.first == acquired.second,
            acquired.fill_window,
            acquired.funding_window,
            acquired.fills.len() - acquired.fills.foreign(),
            acquired.fills.foreign(),
            acquired.funding.len() - acquired.funding.foreign(),
            acquired.funding.foreign(),
            acquired.second.ours.len(),
            acquired.second.foreign_orders,
            acquired.second.foreign_positions,
            quantity(acquired.second.position.atoms()),
            acquired.index.len(),
        ),
        Err(error) => format!("acquisition_error={error}"),
    }
}

fn since(started: Instant, at: Instant) -> u128 {
    at.duration_since(started).as_millis()
}

fn control_delta(later: ControlCounts, earlier: ControlCounts) -> ControlCounts {
    ControlCounts {
        acknowledgements: later.acknowledgements - earlier.acknowledgements,
        pongs: later.pongs - earlier.pongs,
        transport_controls: later.transport_controls - earlier.transport_controls,
        pings_sent: later.pings_sent - earlier.pings_sent,
    }
}

fn rows_text(name: &str, rows: &Rows) -> String {
    format!(
        "{name}: {} frames, {} rows (live {}, historical replay {}, boundary {}; engine {}, \
         foreign {}, unattributed {})",
        rows.frames,
        rows.rows,
        rows.live,
        rows.replayed,
        rows.boundary,
        rows.engine,
        rows.foreign,
        rows.unattributed
    )
}

#[allow(clippy::too_many_lines)]
async fn observe(
    config: Config,
    scope: AccountScope,
    metadata: InstrumentMetadata,
) -> Result<String, String> {
    let started = Instant::now();
    let startup_deadline = started + STARTUP_LIMIT;
    let coordinator = Coordinator::new(
        scope,
        AcquisitionConfig::new(config.session_start_ms),
        1,
        None,
    );
    let session = coordinator
        .next_session()
        .ok_or("session identities exhausted")?;
    let mut connector =
        WebSocketConnector::testnet(MAX_MESSAGE_BYTES).map_err(|_| "account TLS")?;
    let private = UserSession::connect(&mut connector, scope, session.get(), startup_deadline)
        .await
        .map_err(|error| format!("Testnet account subscription: {error}"))?;
    let connected_at = Instant::now();
    let mut stream = Stream {
        session: private,
        coordinator,
        tally: Tally::default(),
        events: Vec::new(),
        owners: BTreeMap::new(),
        snapshot_fills: Vec::new(),
        snapshot_funding: Vec::new(),
        last_account: None,
        live: LiveRows::default(),
        started,
        connected_ms: wall_ms(),
        window_end: None,
        fault: None,
    };
    let event = stream
        .coordinator
        .connected(
            ObservationSession::new(session.get()),
            stream.monotonic(connected_at),
        )
        .map_err(|error| error.to_string())?;
    stream.events.push(event);

    // Startup: acknowledgements, initial snapshots and the first book.
    let public = public_book(&metadata, startup_deadline);
    tokio::pin!(public);
    let mut book = None;
    let mut book_at = connected_at;
    let mut initial = false;
    loop {
        if !initial && stream.session.has_initial_evidence() {
            initial = true;
            stream
                .coordinator
                .initial_evidence()
                .map_err(|error| error.to_string())?;
        }
        if initial && book.is_some() {
            break;
        }
        tokio::select! {
            result = &mut public, if book.is_none() => {
                book = Some(result?);
                book_at = Instant::now();
            }
            frame = stream.session.next(startup_deadline) => match frame {
                Ok(Some(evidence)) => stream.frame(evidence)?,
                Ok(None) => {}
                Err(error) => return Err(format!("account stream failed during startup: {error}")),
            },
        }
    }
    let ready_at = Instant::now();
    let window_end = ready_at + config.duration;
    stream.window_end = Some(window_end);
    let control_ready = stream.session.control();

    // Window: the initial acquisition on one worker (one request in
    // flight), then the remaining window, reading the stream throughout.
    // The owner's manual sequence starts once the initial acquisition ends
    // (T0), so both passes see a quiet account.
    progress(&format!(
        "window open at {}; initial acquisition running: do not trade yet",
        iso(wall_ms())
    ));
    let signer = config.signer;
    let account = config.account;
    let timeout_value = config.request_timeout;
    let acquisition = *stream.coordinator.config();
    let start_ms = config.session_start_ms;
    let role = tokio::task::spawn_blocking(move || {
        signer
            .map(|signer| {
                InfoClient::testnet(timeout_value)
                    .verify_wallets(account.address(), signer.address())
                    .map_err(|error| format!("{error}"))
            })
            .transpose()
    });
    stream
        .coordinator
        .begin(0)
        .map_err(|error| error.to_string())?;
    let worker = tokio::task::spawn_blocking(move || {
        let mut source = HttpInfo::new(Network::Testnet, timeout_value);
        let mut budget = RequestBudget::new(DEFAULT_WEIGHT_PER_MINUTE, 60_000);
        let acquired = timed(|| {
            let mut clock = wall_ms;
            acquire(
                &mut source,
                &mut budget,
                &mut clock,
                &scope,
                &[],
                &acquisition,
            )
        });
        InitialReads {
            acquired,
            source,
            budget,
        }
    });
    let reads = stream
        .drive(worker, window_end + FINAL_LIMIT)
        .await?
        .map_err(|_| "acquisition worker failed")?;
    let mut trading = TradingConfig::new(scope.instrument, scope.session, scope.currency);
    trading.mode = ExecutionMode::Venue;
    let state = TradingState::new(trading).map_err(|error| format!("{error:?}"))?;
    let decision = if let Some((error, _)) = stream.fault {
        format!("fenced: account stream fault ({error}) before the acquisition completed")
    } else {
        match stream
            .coordinator
            .complete(reads.acquired.value.clone(), 0, &state)
        {
            Decision::Submit(RiskEvent::PrivateFact {
                input: Input::Reconcile(evidence),
                ..
            }) => format!(
                "candidate (not submitted): venue_observed position={} open_orders={} history={}",
                quantity(evidence.position.atoms()),
                evidence.open_orders.len(),
                evidence.history.as_ref().map_or_else(
                    || "omitted (ordering ambiguous)".to_owned(),
                    |history| format!(
                        "{} executions, {} fundings",
                        history.executions.len(),
                        history.fundings.len()
                    )
                ),
            ),
            Decision::Held(reasons) => format!("held: {reasons}"),
            Decision::Retry => "held: retry needed (single attempt)".to_owned(),
            Decision::Facts(facts) => format!("held: {} venue facts pending", facts.len()),
            Decision::Submit(_) => "held: unexpected decision".to_owned(),
        }
    };
    let stage = stream.coordinator.stage();

    // Lot 08-C-R3 revision 5: every owner precondition is checked before T0
    // is announced; T0 is not announced when one fails.
    let now_ms = wall_ms();
    let window_end_ms = now_ms.saturating_add(
        u64::try_from(
            window_end
                .saturating_duration_since(Instant::now())
                .as_millis(),
        )
        .unwrap_or(u64::MAX),
    );
    let stream_health = match (stream.fault, stage) {
        (Some((error, _)), _) => Err(format!("fault {error}")),
        (None, Stage::Fenced(cause)) => Err(format!("coordinator fenced ({cause:?})")),
        (None, Stage::Disconnected) => Err("coordinator disconnected".to_owned()),
        _ if stream.live.overflow => Err("a live channel exceeded its row limit".to_owned()),
        _ => Ok(()),
    };
    let (preconditions, schedule) = live::readiness(&Readiness {
        acquired: reads
            .acquired
            .value
            .as_ref()
            .map_err(|error| error.to_string()),
        streamed: stream.last_account,
        stream: stream_health,
        now_ms,
        window_end_ms,
        book,
        size_decimals: metadata.size_decimals,
    });
    announce(&preconditions, schedule.as_ref());
    if stream.fault.is_none() {
        stream
            .drive(sleep_until(window_end), window_end + FINAL_LIMIT)
            .await?;
    }
    let window_closed = Instant::now();
    let control_window = stream.session.control();
    progress(&format!(
        "window closed at {}; final acquisition and audit reads running: do not trade",
        iso(wall_ms())
    ));

    // Final acquisition at the window end, account stream still open.
    let InitialReads {
        acquired: initial_acquired,
        mut source,
        mut budget,
    } = reads;
    let final_worker = tokio::task::spawn_blocking(move || {
        let acquired = timed(|| {
            let mut clock = wall_ms;
            acquire(
                &mut source,
                &mut budget,
                &mut clock,
                &scope,
                &[],
                &acquisition,
            )
        });
        let fills: Vec<FillRow> = acquired
            .value
            .as_ref()
            .map(|acquired| acquired.fills.rows().copied().collect())
            .unwrap_or_default();
        let audit = timed(|| audit_reads(&mut source, &mut budget, &scope, start_ms, &fills));
        (acquired, audit, budget)
    });
    let final_deadline = Instant::now() + FINAL_LIMIT;
    let (final_acquired, audit_reads_done, budget) = stream
        .drive(final_worker, final_deadline)
        .await?
        .map_err(|_| "final acquisition worker failed")?;
    let control_end = stream.session.control();
    let closed_at = Instant::now();
    let role = role.await.map_err(|_| "role worker failed")?;

    // Audit.
    // Lot 08-C-R3: the audit runs on the history read after the window, so
    // the window's manual activity is audited; the initial history is
    // compared with it and with the live rows.
    let initial_ok = initial_acquired.value.as_ref().ok();
    let final_ok = final_acquired.value.as_ref().ok();
    let latest = final_ok.or(initial_ok);
    let rows_of = |acquired: Option<&Acquired>| -> (Vec<FillRow>, Vec<FundingRow>) {
        acquired.map_or_else(Default::default, |acquired| {
            (
                acquired.fills.rows().copied().collect(),
                acquired.funding.rows().copied().collect(),
            )
        })
    };
    let (initial_fills, initial_funding) = rows_of(initial_ok);
    let (fills, funding) = rows_of(latest);
    let mut positions = Vec::new();
    if let Some(acquired) = final_ok {
        positions.push(("final pass A", acquired.first.position));
        positions.push(("final pass B", acquired.second.position));
    }
    if let Some(state) = stream.last_account {
        positions.push(("last account stream frame", state.position));
    }
    let reconciliation = reconcile(
        config.session_start_ms,
        (&initial_fills, &initial_funding),
        (&fills, &funding),
        (&stream.live.fills, &stream.live.funding),
    );
    let initial_chain: i128 = initial_fills
        .iter()
        .map(|row| match row.side {
            mm_domain::Side::Buy => i128::from(row.quantity.atoms()),
            mm_domain::Side::Sell => -i128::from(row.quantity.atoms()),
        })
        .sum();
    let stability = initial_ok.zip(final_ok).map(|(first, last)| Stability {
        history_changed: reconciliation.history_changed
            + usize::from(first.fills.foreign() > last.fills.foreign())
            + usize::from(first.funding.foreign() > last.funding.foreign()),
        added: reconciliation.added_fills.len() + reconciliation.added_funding.len(),
        unexplained: reconciliation.unexplained,
        live_unconfirmed: reconciliation.live_unconfirmed,
        passes_equal: first.first == first.second && last.first == last.second,
        initial_position_consistent: first.first.position.atoms() == initial_chain
            && first.second.position.atoms() == initial_chain,
        snapshots_equal: first.first == last.first && first.second == last.second,
        live_financial_rows: stream.live_financial_rows(),
    });
    let audit = audit::audit(&Inputs {
        history_start_ms: config.session_start_ms,
        fills: &fills,
        foreign_coin_fills: latest.map_or(0, |acquired| acquired.fills.foreign()),
        funding: &funding,
        foreign_coin_funding: latest.map_or(0, |acquired| acquired.funding.foreign()),
        snapshot_fills: &stream.snapshot_fills,
        snapshot_funding: &stream.snapshot_funding,
        orders: &audit_reads_done.value.orders,
        statuses: &audit_reads_done.value.statuses,
        status_candidates: audit_reads_done.value.candidates,
        positions: &positions,
        open_orders: latest
            .map(|acquired| acquired.second.ours.len() + acquired.second.foreign_orders as usize),
        stream_engine_rows: stream.engine_rows(),
        stability,
        account_value: latest.map(|acquired| acquired.account.account_value.atoms()),
    });
    let collateral = |acquired: Option<&Acquired>| {
        acquired.map(|acquired| Collateral {
            account_value: acquired.account.account_value.atoms(),
            withdrawable: acquired.account.withdrawable.atoms(),
            position: acquired.second.position.atoms(),
        })
    };
    let live_checks = live::qualify(&LiveInputs {
        history_start_ms: config.session_start_ms,
        connected_ms: stream.connected_ms,
        preconditions: &preconditions,
        schedule: schedule.as_ref(),
        modes: [
            initial_ok.map(|acquired| acquired.mode),
            final_ok.map(|acquired| acquired.mode),
        ],
        collateral: [collateral(initial_ok), collateral(final_ok)],
        reconciliation: &reconciliation,
        live_orders: &stream.live.orders,
        live_fills: &stream.live.fills,
        live_funding: &stream.live.funding,
        orders: &audit_reads_done.value.orders,
        final_fills: &fills,
        stream_positions: &stream.live.positions,
        open_orders: final_ok
            .map(|acquired| acquired.second.ours.len() + acquired.second.foreign_orders as usize),
        overflow: stream.live.overflow,
    });
    let live_order_rows = live::order_rows_detail(
        &stream.live.orders,
        &audit_reads_done.value.orders,
        stream.connected_ms,
        |oid| {
            audit
                .orders
                .iter()
                .position(|order| order.detail.oid.get() == oid)
        },
    );
    let mapped = Mapped::count(&stream.events);
    let tally = &stream.tally;
    let session_control = stream.session.control();
    stream.session.close().await;

    // Report.
    let mut text = String::new();
    let mut line = |value: String| {
        text.push_str(&value);
        text.push('\n');
    };
    let (bid, ask) = book.map_or((0, 0), |(bid, ask): (Price, Price)| {
        (bid.atoms(), ask.atoms())
    });
    line(
        "TESTNET OBSERVATION ONLY (Lot 08-C-R3 final read-only qualification, plan revision 6)"
            .into(),
    );
    line(format!(
        "account={} network=testnet coin=BTC asset={} size_step_atoms={}",
        Redacted(account.address()),
        metadata.asset_index,
        metadata.size_step_atoms()
    ));
    line(format!(
        "history_start={} trading_session={}",
        iso(config.session_start_ms),
        config.trading_session.get()
    ));
    line(format!(
        "public_book bid={} ask={} (first book)",
        quantity(i128::from(bid)),
        quantity(i128::from(ask))
    ));
    line(format!(
        "signing_wallet_role={}",
        match role {
            Ok(None) => "not checked (no signing wallet configured)".to_owned(),
            Ok(Some(())) => "agent of the trading account".to_owned(),
            Err(error) => format!("not verified ({error})"),
        }
    ));
    line(String::new());
    line("TIMING (monotonic milliseconds from command start; wall clock only for the connection time)".into());
    line(format!(
        "  account connected +{}; subscriptions acknowledged and initial snapshots received +{} \
         (startup {} ms); first public book +{}",
        since(started, connected_at),
        since(started, ready_at),
        ready_at.duration_since(connected_at).as_millis(),
        since(started, book_at)
    ));
    let observed_end = stream
        .fault
        .map_or(window_closed, |(_, at)| at.min(window_closed));
    line(format!(
        "  observation window: configured {} ms; observed {} ms (+{} to +{}); ended by: {}",
        config.duration.as_millis(),
        observed_end.duration_since(ready_at).as_millis(),
        since(started, ready_at),
        since(started, observed_end),
        match stream.fault {
            None => "window elapsed".to_owned(),
            Some((error, at)) => format!("account stream fault {error} at +{}", since(started, at)),
        }
    ));
    line(format!(
        "  initial acquisition +{} to +{}; final acquisition +{} to +{}; audit reads +{} to +{}",
        since(started, initial_acquired.started),
        since(started, initial_acquired.finished),
        since(started, final_acquired.started),
        since(started, final_acquired.finished),
        since(started, audit_reads_done.started),
        since(started, audit_reads_done.finished)
    ));
    line(format!(
        "  account stream open {} ms; heartbeat: {} pings sent, {} pongs received; weight used in \
         the current budget window {}",
        closed_at.duration_since(connected_at).as_millis(),
        session_control.pings_sent,
        session_control.pongs,
        budget.used()
    ));
    line(String::new());
    line("ACCOUNT STREAM MESSAGES (every message on the account connection, counted once)".into());
    let controls = [
        control_ready,
        control_delta(control_window, control_ready),
        control_delta(control_end, control_window),
    ];
    for phase in PHASES {
        let index = phase.index();
        let control = controls[index];
        line(format!(
            "  {:<7} subscriptionResponse={} pong={} transport_control={} orderUpdates={} \
             userFills(snapshot)={} userFills(update)={} userFundings(snapshot)={} \
             userFundings(update)={} allDexsClearinghouseState={} userEvents(fills/funding)={} \
             userEvents(nonUserCancel)={} | pings_sent={}",
            phase.name(),
            control.acknowledgements,
            control.pongs,
            control.transport_controls,
            tally.orders[index].frames,
            tally.fills_snapshot[index].frames,
            tally.fills_update[index].frames,
            tally.funding_snapshot[index].frames,
            tally.funding_update[index].frames,
            tally.account[index].frames,
            tally.user_events[index].frames,
            tally.non_user_cancels[index].frames,
            control.pings_sent
        ));
    }
    let received = tally.frames
        + session_control.acknowledgements
        + session_control.pongs
        + session_control.transport_controls;
    let classified: u64 = PHASES
        .iter()
        .map(|phase| {
            let index = phase.index();
            tally.orders[index].frames
                + tally.fills_snapshot[index].frames
                + tally.fills_update[index].frames
                + tally.funding_snapshot[index].frames
                + tally.funding_update[index].frames
                + tally.account[index].frames
                + tally.user_events[index].frames
                + tally.non_user_cancels[index].frames
        })
        .sum();
    line(format!(
        "  received {received} = {} evidence frames + {} acknowledgements + {} pongs + {} \
         transport control frames; evidence frames classified {classified} of {}; sent 5 \
         subscriptions + {} pings",
        tally.frames,
        session_control.acknowledgements,
        session_control.pongs,
        session_control.transport_controls,
        tally.frames,
        session_control.pings_sent
    ));
    line(String::new());
    line(
        "HISTORICAL EVIDENCE (REST, initial stream snapshots and the audit reads after the window)"
            .into(),
    );
    line(format!(
        "  initial acquisition: {}",
        acquisition_summary(&initial_acquired.value)
    ));
    line(format!(
        "  audit reads: {} historicalOrders rows, orderStatus {} of {} eligible orders, {} \
         requests{}",
        audit_reads_done.value.orders.len(),
        audit_reads_done.value.statuses.len(),
        audit_reads_done.value.candidates,
        audit_reads_done.value.requests,
        audit_reads_done
            .value
            .error
            .as_ref()
            .map_or_else(String::new, |error| format!("; error {error}"))
    ));
    line(format!(
        "  {}",
        rows_text("userFills snapshot", &Tally::total(&tally.fills_snapshot))
    ));
    line(format!(
        "  {}",
        rows_text(
            "userFundings snapshot",
            &Tally::total(&tally.funding_snapshot)
        )
    ));
    line(String::new());
    line(format!(
        "LIVE EVIDENCE (stream updates after the subscription; live means venue time more than \
         {BOUNDARY_MS} ms after the connection)"
    ));
    for (name, rows) in [
        ("orderUpdates", &tally.orders),
        ("userFills updates", &tally.fills_update),
        ("userFundings updates", &tally.funding_update),
        ("userEvents fills/funding", &tally.user_events),
        ("userEvents nonUserCancel", &tally.non_user_cancels),
    ] {
        line(format!("  {}", rows_text(name, &Tally::total(rows))));
    }
    let account_rows = Tally::total(&tally.account);
    line(format!(
        "  allDexsClearinghouseState: {} state frames, {} changes (timestamps ignored)",
        account_rows.frames, account_rows.rows
    ));
    line(String::new());
    line("COORDINATOR (no writer and no journal in this command: nothing is submitted, applied or adopted)".into());
    line(format!("  counters={:?}", stream.coordinator.counters()));
    line(format!(
        "  writer events mapped but not submitted: sessions {} (connect and disconnect), account \
         observations {} (VenueObserved), fills {}, order lifecycle {}, funding {}, venue fills \
         {}, foreign activity {}, venue settlements {}, queue faults {}, other {}",
        mapped.sessions,
        mapped.accounts,
        mapped.fills,
        mapped.lifecycle,
        mapped.funding,
        mapped.venue_fills,
        mapped.foreign_activity,
        mapped.venue_funding,
        mapped.queue_faults,
        mapped.other
    ));
    line(format!("  decision: {decision}"));
    line(format!(
        "  stage after the decision: {}",
        match stage {
            Stage::Verifying =>
                "candidate built (not submitted: no writer in this command)".to_owned(),
            stage => format!("{stage:?}"),
        }
    ));
    line(String::new());
    line("VENUE CONSISTENCY AUDIT (venue responses against each other, on the history read after the window; report only)".into());
    text.push_str(&audit.summary());
    let mut line = |value: String| {
        text.push_str(&value);
        text.push('\n');
    };
    line(String::new());
    line("LIVE QUALIFICATION (the owner's manual activity during the window against the venue's history; report only)".into());
    text.push_str(&live::summary(&live_checks));
    let mut line = |value: String| {
        text.push_str(&value);
        text.push('\n');
    };
    line(String::new());
    line("QUALIFICATION VERDICT (every required check must pass; N/A on a required check is not a pass)".into());
    let funding_expected = schedule.is_some_and(|schedule| schedule.funding_hour.is_some());
    text.push_str(&live::verdict(&audit.checks, &live_checks, funding_expected).1);
    let mut line = |value: String| {
        text.push_str(&value);
        text.push('\n');
    };
    line(String::new());
    line(format!(
        "FINAL ACQUISITION: {}",
        acquisition_summary(&final_acquired.value)
    ));
    line(String::new());
    line("HELD: venue-observed evidence is not authoritative; this campaign does not qualify execution".into());
    line(String::new());
    line(
        "OWNER-ONLY DETAIL (keep outside the repository; ordinals replace venue identifiers)"
            .into(),
    );
    text.push_str(&audit.detail());
    text.push_str(&live_order_rows);
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, approved: Option<&str>) {
        let approved = approved.map_or("null".to_owned(), |text| format!("\"{text}\""));
        std::fs::write(
            path,
            format!(
                r#"{{"account":"0x1111111111111111111111111111111111111111","session_start_ms":1,
                "trading_session":7,"request_timeout_ms":1000,"duration_ms":5000,
                "approved_plan":{approved}}}"#
            ),
        )
        .unwrap();
    }

    #[test]
    fn campaign_requires_the_exact_plan_digest_and_no_credentials() {
        let dir = std::env::temp_dir().join(format!("mm-08c-plan-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("observe.json");
        write(&path, None);
        let report = plan(&path).unwrap();
        assert!(
            report.contains("public trading account: 0x1111111111111111111111111111111111111111")
        );
        assert!(report.contains("credentials: none"));
        assert!(report.contains("observation window: fixed 5000 ms"));
        assert!(report.contains("history start: 1 (1970-01-01T00:00:00.001Z)"));
        assert!(report.contains("no userRole request"));
        assert!(report.contains("(Lot 08-C-R3, revision 6)"));
        assert!(report.contains(
            "a field either side does not decode is unavailable and fails, never zero; one \
             diagnostic per field"
        ));
        assert!(report.contains(
            "preconditions (checked by the command at the end of the initial acquisition; T0 is \
             announced only when all hold"
        ));
        assert!(report.contains("at least 12 USDC (120% of the 10 USDC minimum order value)"));
        assert!(report.contains("withdrawable at least 110% of the 0.0006 BTC maximum position"));
        assert!(report.contains("verdict: QUALIFIED only when every required check is PASS"));
        let digest = report
            .lines()
            .find_map(|line| line.strip_prefix("plan digest: "))
            .unwrap()
            .to_owned();
        assert!(run(&path).unwrap_err().contains("not approved"));
        write(&path, Some("00"));
        assert!(run(&path).unwrap_err().contains("not approved"));
        write(&path, Some(&digest));
        let config = Config::read(&path).unwrap();
        assert_eq!(plan_digest(&plan_text(&config)), digest);
        std::fs::remove_dir_all(&dir).unwrap();
        // The request lists in the plan name every request the campaign sends.
        for request in [
            InfoRequest::Abstraction,
            InfoRequest::Clearinghouse,
            InfoRequest::OpenOrders,
            InfoRequest::HistoricalOrders,
            InfoRequest::OrderStatusByOid(ExchangeOrderId::new(1)),
        ] {
            assert!(report.contains(request.name()), "{}", request.name());
        }
    }

    /// Lot 08-C-R3: the manual sequence is ordered, ends by its stop time and
    /// fits the longest window with its margin and the startup budget.
    #[test]
    fn the_manual_sequence_fits_the_window() {
        let offsets: Vec<u64> = MANUAL_SEQUENCE.iter().map(|(offset, _)| *offset).collect();
        assert!(offsets.windows(2).all(|pair| pair[0] < pair[1]));
        assert!(offsets[offsets.len() - 1] < MANUAL_END_S);
        assert_eq!(live::next_hour(3_600_000), 7_200_000);
        assert_eq!(live::next_hour(3_599_999), 3_600_000);
        // A start at HH:53:30 or HH:56:00 holds the position across HH+1:00.
        for start_s in [53 * 60 + 30, 56 * 60] {
            let t0 = start_s * 1_000 + 3_000;
            assert_eq!(live::expected_settlement(t0), Some(3_600_000));
        }
        // A start at HH:10:00 expects no settlement.
        assert_eq!(live::expected_settlement(600_000), None);
        // The texts name the sizes the precondition gate validates.
        for (step, _, size) in live::MANUAL_ORDERS {
            let text = MANUAL_SEQUENCE
                .iter()
                .find(|(_, text)| text.contains(step))
                .unwrap()
                .1;
            assert!(
                text.contains(&quantity(i128::from(size))) || step == "S6",
                "{step} {text}"
            );
        }
    }

    #[test]
    fn rows_are_live_replayed_or_boundary_by_venue_time() {
        let mut rows = Rows::default();
        let connected = 1_000_000;
        rows.time(connected - BOUNDARY_MS - 1, connected);
        rows.time(connected - BOUNDARY_MS, connected);
        rows.time(connected + BOUNDARY_MS, connected);
        rows.time(connected + BOUNDARY_MS + 1, connected);
        assert_eq!((rows.replayed, rows.boundary, rows.live), (1, 2, 1));
        let earlier = ControlCounts {
            acknowledgements: 5,
            pongs: 1,
            transport_controls: 0,
            pings_sent: 1,
        };
        let later = ControlCounts {
            pongs: 3,
            pings_sent: 3,
            ..earlier
        };
        assert_eq!(
            control_delta(later, earlier),
            ControlCounts {
                acknowledgements: 0,
                pongs: 2,
                transport_controls: 0,
                pings_sent: 2,
            }
        );
    }
}
