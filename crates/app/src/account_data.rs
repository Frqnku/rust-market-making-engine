//! Account-data subsystem (Lot 08-C): observation-session fencing,
//! off-writer evidence acquisition and the reconciliation coordinator.
//!
//! The adapter provides evidence; the engine decides. The coordinator turns
//! normalized stream frames into private facts of the current observation
//! session, runs acquisition on a worker outside the authoritative writer,
//! assesses completeness and stability, and submits a `VenueObserved`
//! reconciliation candidate through the journaled writer entry point.
//! Nothing here activates the runtime or authorizes execution.
//! Specification: `docs/specs/08-c-private-data-reconciliation.md`.

use crate::execution_runtime::{Error as RuntimeError, ExecutionRuntime};
use mm_domain::{ClientOrderId, ExchangeOrderId};
use mm_engine::risk::{EventOutcome, PrivateObservation, RiskEvent};
use mm_engine::{Input, MonotonicNanos, Outcome, ReasonSet, TradingState};
use mm_hyperliquid::account_stream::Evidence;
use mm_hyperliquid::evidence::{
    DEFAULT_LEDGER_ROWS, FILL_WINDOW, FUNDING_WINDOW, FillLedger, FundingLedger, HistoryGap,
    HistoryWindow, OrderIndex, VenueSnapshot, WindowPolicy, WindowState, account_history,
    candidate,
};
use mm_hyperliquid::info::{InfoRequest, InfoSource, RequestBudget, SourceError};
use mm_hyperliquid::private::{
    AccountMode, AccountState, Fault, FillObservation, FundingObservation, OrderClass, Owner,
    StatusAnswer, Unsupported, parse_account_mode, parse_clearinghouse, parse_fills,
    parse_funding_history, parse_historical_orders, parse_open_orders, parse_order_status,
};
use mm_hyperliquid::scope::{AccountScope, ObservationSession};
use std::fmt;
use std::num::NonZeroU64;
use std::sync::mpsc::{Receiver, SyncSender, TryRecvError, TrySendError, sync_channel};
use std::thread::JoinHandle;

/// Acquisition parameters.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AcquisitionConfig {
    /// Wall milliseconds at which the trading session started flat. Fills
    /// and funding before it are not this session's.
    pub session_start_ms: u64,
    pub ledger_rows: usize,
    pub fills: WindowPolicy,
    pub funding: WindowPolicy,
    /// Requests per attempt.
    pub max_requests: u32,
}

impl AcquisitionConfig {
    pub const fn new(session_start_ms: u64) -> Self {
        Self {
            session_start_ms,
            ledger_rows: DEFAULT_LEDGER_ROWS,
            fills: FILL_WINDOW,
            funding: FUNDING_WINDOW,
            max_requests: 256,
        }
    }
}

/// Error classes (specification section 10).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AcquisitionError {
    Transport,
    /// HTTP 429 or the local weight budget.
    RateLimited {
        retry_at_ms: Option<u64>,
    },
    /// Non-200 status, schema, scope or conflicting identities.
    Protocol(Option<Fault>),
    /// Request or ledger capacity.
    Resource,
    Unsupported(Unsupported),
}

impl AcquisitionError {
    pub const fn retryable(self) -> bool {
        matches!(self, Self::Transport | Self::RateLimited { .. })
    }
}

impl fmt::Display for AcquisitionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{self:?}")
    }
}

impl From<Fault> for AcquisitionError {
    fn from(fault: Fault) -> Self {
        match fault {
            Fault::Unsupported(kind) => Self::Unsupported(kind),
            Fault::Capacity => Self::Resource,
            other => Self::Protocol(Some(other)),
        }
    }
}

/// Everything one acquisition attempt read.
#[derive(Clone, Debug)]
pub struct Acquired {
    pub mode: AccountMode,
    pub account: AccountState,
    /// Pass A and pass B.
    pub first: VenueSnapshot,
    pub second: VenueSnapshot,
    pub fills: FillLedger,
    pub funding: FundingLedger,
    pub fill_window: WindowState,
    pub funding_window: WindowState,
    pub index: OrderIndex,
    pub statuses: Vec<(ClientOrderId, StatusAnswer)>,
    pub requests: u32,
    /// End of both history windows (wall milliseconds).
    pub end_ms: u64,
}

struct Reader<'a, S> {
    source: &'a mut S,
    budget: &'a mut RequestBudget,
    wall_ms: &'a mut dyn FnMut() -> u64,
    scope: &'a AccountScope,
    requests: u32,
    max_requests: u32,
}

impl<S: InfoSource> Reader<'_, S> {
    fn read(&mut self, request: InfoRequest) -> Result<Vec<u8>, AcquisitionError> {
        if self.requests >= self.max_requests {
            return Err(AcquisitionError::Resource);
        }
        let now = (self.wall_ms)();
        self.budget
            .charge(now, &request)
            .map_err(|refused| AcquisitionError::RateLimited {
                retry_at_ms: Some(refused.retry_at_ms),
            })?;
        self.requests += 1;
        self.source
            .post(&request.body(self.scope.account))
            .map_err(|error| match error {
                SourceError::Transport => AcquisitionError::Transport,
                SourceError::RateLimited => AcquisitionError::RateLimited { retry_at_ms: None },
                SourceError::Http(_) => AcquisitionError::Protocol(None),
            })
    }

    fn rows(&mut self, request: InfoRequest, rows: usize) {
        let now = (self.wall_ms)();
        self.budget.charge_rows(now, &request, rows);
    }

    fn snapshot(
        &mut self,
        index: &mut OrderIndex,
    ) -> Result<(AccountState, VenueSnapshot), AcquisitionError> {
        let account = parse_clearinghouse(&self.read(InfoRequest::Clearinghouse)?, self.scope)?;
        let open = parse_open_orders(&self.read(InfoRequest::OpenOrders)?, self.scope)?;
        for row in &open {
            index.record(row);
        }
        let snapshot = VenueSnapshot::new(account.position, &open, account.foreign_positions);
        Ok((account, snapshot))
    }
}

/// Reads one evidence set (stages 1 and 2) with at most one request in
/// flight. `uncertain` names our orders whose placement or cancellation
/// outcome is unknown, or which miss executions.
pub fn acquire<S: InfoSource>(
    source: &mut S,
    budget: &mut RequestBudget,
    wall_ms: &mut dyn FnMut() -> u64,
    scope: &AccountScope,
    uncertain: &[ClientOrderId],
    config: &AcquisitionConfig,
) -> Result<Acquired, AcquisitionError> {
    let mut reader = Reader {
        source,
        budget,
        wall_ms,
        scope,
        requests: 0,
        max_requests: config.max_requests,
    };
    let end_ms = (reader.wall_ms)();
    let mode = parse_account_mode(&reader.read(InfoRequest::Abstraction)?)?;
    let mut index = OrderIndex::default();
    let (_, first) = reader.snapshot(&mut index)?;
    let historical = parse_historical_orders(&reader.read(InfoRequest::HistoricalOrders)?, scope)?;
    reader.rows(InfoRequest::HistoricalOrders, historical.len());
    for row in &historical {
        index.record(row);
    }
    let mut fills = FillLedger::new(config.ledger_rows);
    let mut fill_window = HistoryWindow::new(config.session_start_ms, end_ms, config.fills);
    while let Some((start_ms, end)) = fill_window.request() {
        let request = InfoRequest::FillsByTime {
            start_ms,
            end_ms: end,
        };
        let rows = parse_fills(&reader.read(request)?, scope)?;
        reader.rows(request, rows.len());
        fill_window.accept_fills(&rows, &mut fills);
    }
    let mut funding = FundingLedger::new(config.ledger_rows);
    let mut funding_window = HistoryWindow::new(config.session_start_ms, end_ms, config.funding);
    while let Some((start_ms, end)) = funding_window.request() {
        let request = InfoRequest::Funding {
            start_ms,
            end_ms: end,
        };
        let rows = parse_funding_history(&reader.read(request)?, scope)?;
        reader.rows(request, rows.len());
        funding_window.accept_funding(&rows, &mut funding);
    }
    let mut statuses = Vec::with_capacity(uncertain.len());
    for client in uncertain {
        let answer = parse_order_status(&reader.read(InfoRequest::OrderStatus(*client))?, scope)?;
        if let StatusAnswer::Order(row) = &answer {
            if row.client() != Some(*client) {
                return Err(AcquisitionError::Protocol(Some(Fault::Scope)));
            }
            index.record(row);
        }
        statuses.push((*client, answer));
    }
    let (account, second) = reader.snapshot(&mut index)?;
    Ok(Acquired {
        mode,
        account,
        first,
        second,
        fills,
        funding,
        fill_window: fill_window.state(),
        funding_window: funding_window.state(),
        index,
        statuses,
        requests: reader.requests,
        end_ms,
    })
}

/// Why the coordinator holds.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HoldReason {
    UnknownPlacement,
    /// A local order's placement or cancellation outcome is still unknown.
    UncertainOrder,
    HistoryIncomplete,
    OrderingAmbiguous,
    ForeignExposure,
    FinancialObligation,
    Unstable,
    Unsupported,
    Rejected,
    RateLimited,
    Transport,
    Protocol,
    Resource,
    Journal,
}

impl HoldReason {
    pub const ALL: [Self; 14] = [
        Self::UnknownPlacement,
        Self::UncertainOrder,
        Self::HistoryIncomplete,
        Self::OrderingAmbiguous,
        Self::ForeignExposure,
        Self::FinancialObligation,
        Self::Unstable,
        Self::Unsupported,
        Self::Rejected,
        Self::RateLimited,
        Self::Transport,
        Self::Protocol,
        Self::Resource,
        Self::Journal,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::UnknownPlacement => "unknown_placement",
            Self::UncertainOrder => "uncertain_order",
            Self::HistoryIncomplete => "history_incomplete",
            Self::OrderingAmbiguous => "ordering_ambiguous",
            Self::ForeignExposure => "foreign_exposure",
            Self::FinancialObligation => "financial_obligation",
            Self::Unstable => "unstable",
            Self::Unsupported => "unsupported",
            Self::Rejected => "rejected",
            Self::RateLimited => "rate_limited",
            Self::Transport => "transport",
            Self::Protocol => "protocol",
            Self::Resource => "resource",
            Self::Journal => "journal",
        }
    }
}

/// A set of hold reasons.
#[derive(Clone, Copy, Default, Eq, PartialEq)]
pub struct HoldReasons(u16);

impl HoldReasons {
    pub const fn with(self, reason: HoldReason) -> Self {
        Self(self.0 | 1 << reason as u16)
    }

    pub const fn contains(self, reason: HoldReason) -> bool {
        self.0 & (1 << reason as u16) != 0
    }

    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }
}

impl fmt::Debug for HoldReasons {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "HoldReasons({self})")
    }
}

impl fmt::Display for HoldReasons {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut first = true;
        for reason in HoldReason::ALL {
            if self.contains(reason) {
                if !first {
                    formatter.write_str(",")?;
                }
                formatter.write_str(reason.as_str())?;
                first = false;
            }
        }
        if first {
            formatter.write_str("-")?;
        }
        Ok(())
    }
}

/// Why an observation session was fenced.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FenceCause {
    Disconnect,
    /// The bounded account-event queue overflowed.
    Overflow,
    /// A frame could not be normalized safely.
    Malformed(Fault),
    /// Two payloads for one identity.
    Conflict,
}

impl FenceCause {
    /// Whether a fact may have been lost: delivery is uncertain.
    pub const fn loses_facts(self) -> bool {
        !matches!(self, Self::Disconnect)
    }
}

/// Coordinator stage (specification section 7).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Stage {
    Disconnected,
    /// Connected; waiting for acknowledgements and initial snapshots.
    Subscribing,
    /// Initial evidence received; acquisition may start.
    Ready,
    Acquiring {
        attempt: u32,
    },
    /// Candidate submitted to the writer.
    Verifying,
    /// The writer reconciled the session's candidate. Not an authorization.
    Verified,
    Held(HoldReasons),
    Fenced(FenceCause),
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Counters {
    pub sessions: u64,
    pub facts_forwarded: u64,
    pub snapshot_rows: u64,
    pub duplicate_user_events: u64,
    pub foreign_events: u64,
    pub fences: u64,
    pub attempts: u64,
    pub candidates: u64,
    pub verified: u64,
    pub holds: u64,
}

/// What to do after an acquisition attempt.
#[derive(Debug, Eq, PartialEq)]
pub enum Decision {
    /// Deliver these facts, then acquire again (state changed).
    Facts(Vec<RiskEvent>),
    /// Submit this reconciliation candidate.
    Submit(RiskEvent),
    /// Acquire again after a bounded backoff.
    Retry,
    Held(HoldReasons),
}

/// Writer-side coordinator state. One per account scope.
#[derive(Debug)]
pub struct Coordinator {
    scope: AccountScope,
    config: AcquisitionConfig,
    max_attempts: u32,
    session: Option<ObservationSession>,
    stage: Stage,
    attempt: u32,
    /// Financial or lifecycle facts received in this session.
    stream_facts: u64,
    /// Foreign activity seen in this session.
    foreign: u64,
    /// `(stream_facts, venue_sequence)` when the attempt started.
    mark: Option<(u64, u64)>,
    index: OrderIndex,
    mode: Option<AccountMode>,
    account: Option<(AccountState, MonotonicNanos)>,
    counters: Counters,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CoordinatorError {
    /// The session is not newer than every earlier one.
    StaleSession,
    /// The operation does not apply in the current stage.
    Stage(Stage),
}

impl fmt::Display for CoordinatorError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{self:?}")
    }
}

impl std::error::Error for CoordinatorError {}

impl Coordinator {
    /// `last` is the highest observation session the journal replayed.
    pub fn new(
        scope: AccountScope,
        config: AcquisitionConfig,
        max_attempts: u32,
        last: Option<NonZeroU64>,
    ) -> Self {
        Self {
            scope,
            config,
            max_attempts: max_attempts.max(1),
            session: last.map(ObservationSession::new),
            stage: Stage::Disconnected,
            attempt: 0,
            stream_facts: 0,
            foreign: 0,
            mark: None,
            index: OrderIndex::default(),
            mode: None,
            account: None,
            counters: Counters::default(),
        }
    }

    pub const fn stage(&self) -> Stage {
        self.stage
    }

    pub const fn session(&self) -> Option<ObservationSession> {
        self.session
    }

    pub const fn counters(&self) -> Counters {
        self.counters
    }

    pub const fn scope(&self) -> &AccountScope {
        &self.scope
    }

    pub const fn config(&self) -> &AcquisitionConfig {
        &self.config
    }

    pub fn account(&self) -> Option<(AccountState, MonotonicNanos)> {
        self.account
    }

    /// The next session identity: strictly above every earlier one.
    pub fn next_session(&self) -> Option<ObservationSession> {
        match self.session {
            None => Some(ObservationSession::new(NonZeroU64::MIN)),
            Some(session) => session.next(),
        }
    }

    /// A new connection. Journals `Private {connected: true}`; the risk
    /// writer then fences every earlier session's evidence.
    pub fn connected(
        &mut self,
        session: ObservationSession,
        now: MonotonicNanos,
    ) -> Result<RiskEvent, CoordinatorError> {
        if self.session.is_some_and(|old| session <= old) {
            return Err(CoordinatorError::StaleSession);
        }
        self.session = Some(session);
        self.stage = Stage::Subscribing;
        self.attempt = 0;
        self.stream_facts = 0;
        self.foreign = 0;
        self.mark = None;
        self.index = OrderIndex::default();
        self.account = None;
        self.counters.sessions += 1;
        Ok(RiskEvent::Private(PrivateObservation {
            session: session.get(),
            observed_at: now,
            connected: true,
        }))
    }

    /// The session acknowledged every subscription and received the
    /// initial snapshots.
    pub fn initial_evidence(&mut self) -> Result<(), CoordinatorError> {
        if self.stage != Stage::Subscribing {
            return Err(CoordinatorError::Stage(self.stage));
        }
        self.stage = Stage::Ready;
        Ok(())
    }

    fn live(&self) -> bool {
        !matches!(self.stage, Stage::Disconnected | Stage::Fenced(_))
    }

    /// Fences the current session. A cause that may lose facts also
    /// records a queue fault, so the writer requires reconstruction.
    pub fn fence(&mut self, cause: FenceCause, now: MonotonicNanos, out: &mut Vec<RiskEvent>) {
        let Some(session) = self.session else { return };
        if !self.live() {
            return;
        }
        self.stage = Stage::Fenced(cause);
        self.mark = None;
        self.counters.fences += 1;
        if cause.loses_facts() {
            out.push(RiskEvent::QueueFault);
        }
        out.push(RiskEvent::Private(PrivateObservation {
            session: session.get(),
            observed_at: now,
            connected: false,
        }));
    }

    fn fact(&mut self, session: NonZeroU64, input: Input, out: &mut Vec<RiskEvent>) {
        self.stream_facts += 1;
        self.counters.facts_forwarded += 1;
        out.push(RiskEvent::PrivateFact { session, input });
    }

    /// Maps one normalized frame of the current session to writer events.
    pub fn stream(
        &mut self,
        evidence: Evidence,
        now: MonotonicNanos,
        out: &mut Vec<RiskEvent>,
    ) -> Result<(), CoordinatorError> {
        let Some(session) = self.session.filter(|_| self.live()) else {
            return Err(CoordinatorError::Stage(self.stage));
        };
        let id = session.get();
        match evidence {
            Evidence::Orders(rows) => {
                for row in rows {
                    self.index.record(&row);
                    if row.owner == Owner::Foreign || !row.instrument {
                        self.foreign += 1;
                        self.counters.foreign_events += 1;
                        continue;
                    }
                    for event in row.engine_events().into_iter().flatten() {
                        self.fact(id, Input::Execution(event), out);
                    }
                }
            }
            Evidence::Fills {
                snapshot: true,
                rows,
            } => {
                self.counters.snapshot_rows += rows.len() as u64;
            }
            Evidence::Fills {
                snapshot: false,
                rows,
            } => {
                for row in rows {
                    let FillObservation::Instrument(fill) = row else {
                        self.foreign += 1;
                        self.counters.foreign_events += 1;
                        continue;
                    };
                    match self.index.owner(fill.oid) {
                        _ if fill.time_ms < self.config.session_start_ms => {
                            self.foreign += 1;
                            self.counters.foreign_events += 1;
                        }
                        Some(Owner::Foreign) => {
                            // Not adopted, but the venue position changed
                            // without an engine fill (ADR 0020).
                            self.foreign += 1;
                            self.counters.foreign_events += 1;
                            let venue_time_ms = fill.time_ms;
                            self.fact(id, Input::ForeignActivity { venue_time_ms }, out);
                        }
                        owner => {
                            let client = match owner {
                                Some(Owner::Ours(client)) => Some(client),
                                _ => None,
                            };
                            let timed = fill.timed_fill(client, &self.scope);
                            self.fact(id, Input::VenueFill(timed), out);
                        }
                    }
                }
            }
            Evidence::Funding {
                snapshot: true,
                rows,
            } => {
                self.counters.snapshot_rows += rows.len() as u64;
            }
            Evidence::Funding {
                snapshot: false,
                rows,
            } => {
                for row in rows {
                    match row {
                        FundingObservation::Instrument(funding)
                            if funding.time_ms >= self.config.session_start_ms =>
                        {
                            let settlement = funding.settlement(&self.scope);
                            self.fact(id, Input::VenueFunding(settlement), out);
                        }
                        _ => {
                            self.foreign += 1;
                            self.counters.foreign_events += 1;
                        }
                    }
                }
            }
            Evidence::Account(state) => {
                if state.foreign_positions > 0 {
                    self.foreign += 1;
                }
                self.account = Some((state, now));
                let mode = self.mode.unwrap_or(AccountMode::Unread);
                out.push(RiskEvent::Account(state.observation(id, now, mode)));
            }
            Evidence::UserEventDuplicate | Evidence::NonUserCancel(_) => {
                self.counters.duplicate_user_events += 1;
            }
        }
        Ok(())
    }

    /// Orders of ours that need venue evidence: uncertain outcome or
    /// missing executions.
    pub fn uncertain(state: &TradingState) -> Vec<ClientOrderId> {
        state
            .orders()
            .orders()
            .filter(|(_, order)| order.is_uncertain() || order.missing_executions().atoms() > 0)
            .map(|(_, order)| order.client_id())
            .collect()
    }

    /// Starts an attempt at the writer's current venue sequence.
    pub fn begin(&mut self, venue_sequence: u64) -> Result<u32, CoordinatorError> {
        match self.stage {
            Stage::Ready | Stage::Acquiring { .. } => {}
            stage => return Err(CoordinatorError::Stage(stage)),
        }
        self.attempt += 1;
        self.counters.attempts += 1;
        self.mark = Some((self.stream_facts, venue_sequence));
        self.stage = Stage::Acquiring {
            attempt: self.attempt,
        };
        Ok(self.attempt)
    }

    fn hold(&mut self, reasons: HoldReasons) -> Decision {
        self.stage = Stage::Held(reasons);
        self.mark = None;
        self.counters.holds += 1;
        Decision::Held(reasons)
    }

    fn retry_or_hold(&mut self, reason: HoldReason) -> Decision {
        if self.attempt < self.max_attempts {
            Decision::Retry
        } else {
            self.hold(HoldReasons::default().with(reason))
        }
    }

    /// Stages 3 and 4: completeness, stability and candidate construction.
    /// `venue_sequence` is the writer's value now; `state` its trading state.
    pub fn complete(
        &mut self,
        result: Result<Acquired, AcquisitionError>,
        venue_sequence: u64,
        state: &TradingState,
    ) -> Decision {
        let (Stage::Acquiring { .. }, Some((facts_mark, sequence_mark)), Some(session)) =
            (self.stage, self.mark, self.session)
        else {
            return Decision::Held(HoldReasons::default());
        };
        let acquired = match result {
            Ok(acquired) => acquired,
            Err(AcquisitionError::Transport) => return self.retry_or_hold(HoldReason::Transport),
            Err(AcquisitionError::RateLimited { .. }) => {
                return self.retry_or_hold(HoldReason::RateLimited);
            }
            Err(AcquisitionError::Protocol(_)) => {
                return self.hold(HoldReasons::default().with(HoldReason::Protocol));
            }
            Err(AcquisitionError::Resource) => {
                return self.hold(HoldReasons::default().with(HoldReason::Resource));
            }
            Err(AcquisitionError::Unsupported(_)) => {
                return self.hold(HoldReasons::default().with(HoldReason::Unsupported));
            }
        };
        self.mode = Some(acquired.mode);
        if !acquired.mode.is_standard() {
            return self.hold(HoldReasons::default().with(HoldReason::Unsupported));
        }
        // Uncertain orders: deliver terminal venue facts and the fills of
        // their orders, then acquire again (stage 4 prerequisites).
        let mut facts = Vec::new();
        let mut unknown = false;
        for (client, answer) in &acquired.statuses {
            let local = state.orders().by_client(*client);
            match answer {
                StatusAnswer::Unknown => unknown = true,
                StatusAnswer::Order(row) => {
                    let placement_unknown =
                        local.is_some_and(|order| order.exchange_id().is_none());
                    let deliver = match row.class {
                        OrderClass::Live => placement_unknown,
                        _ => true,
                    };
                    if deliver {
                        let [first, second] = row.engine_events();
                        let event = match row.class {
                            OrderClass::Live => first,
                            _ => first.or(second),
                        };
                        if let Some(event) = event {
                            facts.push(RiskEvent::PrivateFact {
                                session: session.get(),
                                input: Input::Execution(event),
                            });
                        }
                    }
                    let missing = local.is_some_and(|order| order.missing_executions().atoms() > 0);
                    if row.class.is_terminal() || missing {
                        for fill in acquired.fills.rows().filter(|fill| fill.oid == row.oid) {
                            if state.orders().execution(fill.execution_id()).is_none() {
                                facts.push(RiskEvent::PrivateFact {
                                    session: session.get(),
                                    input: Input::VenueFill(
                                        fill.timed_fill(Some(*client), &self.scope),
                                    ),
                                });
                            }
                        }
                    }
                }
            }
        }
        if !facts.is_empty() {
            self.counters.facts_forwarded += facts.len() as u64;
            return if self.attempt < self.max_attempts {
                Decision::Facts(facts)
            } else {
                self.hold(HoldReasons::default().with(HoldReason::Unstable))
            };
        }
        let mut reasons = HoldReasons::default();
        if unknown {
            reasons = reasons.with(HoldReason::UnknownPlacement);
        }
        if state.orders().uncertain_orders() > 0 || state.orders().orders_missing_executions() > 0 {
            reasons = reasons.with(HoldReason::UncertainOrder);
        }
        let stable = acquired.first == acquired.second
            && self.stream_facts == facts_mark
            && venue_sequence == sequence_mark;
        if !stable {
            return self.retry_or_hold(HoldReason::Unstable);
        }
        if acquired.second.foreign_exposure()
            || self.foreign > 0
            || acquired.fills.foreign() > 0
            || acquired.funding.foreign() > 0
        {
            reasons = reasons.with(HoldReason::ForeignExposure);
        }
        if acquired.fill_window != WindowState::Complete
            || acquired.funding_window != WindowState::Complete
        {
            reasons = reasons.with(HoldReason::HistoryIncomplete);
        }
        if !reasons.is_empty() {
            return self.hold(reasons);
        }
        let history = match account_history(
            &acquired.fills,
            &acquired.funding,
            &acquired.index,
            &self.scope,
        ) {
            Ok(history) => Some(history),
            // No documented order: the history is omitted and the engine's
            // own trace decides each settlement (ADR 0020).
            Err(HistoryGap::OrderingAmbiguous | HistoryGap::FundingAmbiguous) => None,
            Err(HistoryGap::FundingUnattributed(_)) => {
                return self.hold(HoldReasons::default().with(HoldReason::FinancialObligation));
            }
            Err(HistoryGap::ForeignOrder(_) | HistoryGap::ForeignInstrument) => {
                return self.hold(HoldReasons::default().with(HoldReason::ForeignExposure));
            }
            Err(HistoryGap::Unattributed(_)) => {
                return self.hold(HoldReasons::default().with(HoldReason::HistoryIncomplete));
            }
        };
        let evidence = candidate(sequence_mark, &acquired.second, history);
        self.stage = Stage::Verifying;
        self.counters.candidates += 1;
        Decision::Submit(RiskEvent::PrivateFact {
            session: session.get(),
            input: Input::Reconcile(evidence),
        })
    }

    /// Stage 7: the writer's answer to the candidate.
    pub fn verified(&mut self, answer: &Result<Option<EventOutcome>, RuntimeError>) -> Stage {
        if self.stage != Stage::Verifying {
            return self.stage;
        }
        match answer {
            Ok(Some(EventOutcome::Trading(Ok(Outcome::Reconciled { remaining, .. })))) => {
                if remaining.is_empty() {
                    self.counters.verified += 1;
                    self.stage = Stage::Verified;
                } else {
                    self.hold(HoldReasons::default().with(HoldReason::FinancialObligation));
                }
            }
            Err(error) if error.is_admission_refusal() => {
                self.hold(HoldReasons::default().with(HoldReason::Journal));
            }
            _ => {
                self.hold(HoldReasons::default().with(HoldReason::Rejected));
            }
        }
        self.stage
    }
}

/// Structured diagnostics (specification section 11). Contains no address.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Diagnostics {
    pub market_healthy: bool,
    pub account_connected: bool,
    pub observation_session: Option<NonZeroU64>,
    pub account_age: Option<std::time::Duration>,
    pub stage: Stage,
    pub obligations: ReasonSet,
    pub uncertain_orders: usize,
    pub missing_executions: usize,
    pub execution_eligible: bool,
    /// Last `userAbstraction` answer of this process (Lot 08-C-R2).
    pub account_mode: AccountMode,
    pub counters: Counters,
}

impl Diagnostics {
    pub fn collect(
        coordinator: &Coordinator,
        runtime: &ExecutionRuntime,
        now: MonotonicNanos,
    ) -> Self {
        let writer = runtime.writer();
        let snapshot = writer.snapshot(now);
        let state = writer.state();
        Self {
            market_healthy: !snapshot
                .reasons
                .contains(mm_engine::risk::RiskReason::Market),
            account_connected: snapshot.private.is_some_and(|private| private.connected),
            observation_session: snapshot.private.map(|private| private.session),
            account_age: coordinator
                .account
                .and_then(|(_, at)| now.checked_duration_since(at)),
            stage: coordinator.stage,
            obligations: state.reconciliation().required(),
            uncertain_orders: state.orders().uncertain_orders(),
            missing_executions: state.orders().orders_missing_executions(),
            execution_eligible: snapshot.state == mm_engine::risk::RiskState::Operational
                && state.authorization().is_ok(),
            account_mode: coordinator.mode.unwrap_or(AccountMode::Unread),
            counters: coordinator.counters,
        }
    }
}

/// Submits writer events in order through the journaled entry point. Stops
/// at the first error. Returns the outcomes of the submitted events.
pub fn submit(
    runtime: &mut ExecutionRuntime,
    events: Vec<RiskEvent>,
    now: MonotonicNanos,
) -> Result<Vec<Option<EventOutcome>>, RuntimeError> {
    let mut outcomes = Vec::with_capacity(events.len());
    for event in events {
        outcomes.push(runtime.try_observe(event, now)?);
    }
    Ok(outcomes)
}

/// A plan handed to the acquisition worker.
pub struct Plan {
    pub uncertain: Vec<ClientOrderId>,
}

/// Acquisition on a dedicated thread: one request in flight, one plan and
/// one result queued at most. The writer polls without blocking.
pub struct AcquisitionWorker {
    plans: Option<SyncSender<Plan>>,
    results: Receiver<Result<Acquired, AcquisitionError>>,
    thread: Option<JoinHandle<()>>,
    busy: bool,
}

impl AcquisitionWorker {
    pub fn start<S: InfoSource + Send + 'static>(
        mut source: S,
        scope: AccountScope,
        config: AcquisitionConfig,
        mut budget: RequestBudget,
        mut wall_ms: impl FnMut() -> u64 + Send + 'static,
    ) -> std::io::Result<Self> {
        let (plans, inbox) = sync_channel::<Plan>(1);
        let (outbox, results) = sync_channel(1);
        let thread = std::thread::Builder::new()
            .name("account-acquisition".into())
            .spawn(move || {
                while let Ok(plan) = inbox.recv() {
                    let result = acquire(
                        &mut source,
                        &mut budget,
                        &mut wall_ms,
                        &scope,
                        &plan.uncertain,
                        &config,
                    );
                    if outbox.send(result).is_err() {
                        break;
                    }
                }
            })?;
        Ok(Self {
            plans: Some(plans),
            results,
            thread: Some(thread),
            busy: false,
        })
    }

    /// Hands a plan over without blocking. Refused while one is running.
    pub fn try_start(&mut self, plan: Plan) -> bool {
        if self.busy {
            return false;
        }
        match self.plans.as_ref().map(|plans| plans.try_send(plan)) {
            Some(Ok(())) => {
                self.busy = true;
                true
            }
            Some(Err(TrySendError::Full(_) | TrySendError::Disconnected(_))) | None => false,
        }
    }

    /// The finished attempt, if any. Never blocks.
    pub fn poll(&mut self) -> Option<Result<Acquired, AcquisitionError>> {
        match self.results.try_recv() {
            Ok(result) => {
                self.busy = false;
                Some(result)
            }
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                self.busy = false;
                Some(Err(AcquisitionError::Transport))
            }
        }
    }
}

impl Drop for AcquisitionWorker {
    fn drop(&mut self) {
        self.plans = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Bounded queue from the stream task to the writer. On overflow the
/// producer stops and the writer fences the session.
pub struct EventQueue {
    sender: SyncSender<Evidence>,
    overflowed: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

pub struct EventInbox {
    receiver: Receiver<Evidence>,
    overflowed: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

pub fn event_queue(capacity: usize) -> (EventQueue, EventInbox) {
    let (sender, receiver) = sync_channel(capacity);
    let overflowed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    (
        EventQueue {
            sender,
            overflowed: overflowed.clone(),
        },
        EventInbox {
            receiver,
            overflowed,
        },
    )
}

impl EventQueue {
    /// Offers a frame without blocking. `false` means overflow: the frame
    /// and the session's continuity are lost.
    pub fn offer(&self, evidence: Evidence) -> bool {
        use std::sync::atomic::Ordering;
        if self.overflowed.load(Ordering::Acquire) {
            return false;
        }
        match self.sender.try_send(evidence) {
            Ok(()) => true,
            Err(_) => {
                self.overflowed.store(true, Ordering::Release);
                false
            }
        }
    }
}

/// What the writer reads from the inbox.
#[derive(Debug, Eq, PartialEq)]
pub enum Inbound {
    Evidence(Evidence),
    Overflow,
    Empty,
}

impl EventInbox {
    /// Frames queued before an overflow are still delivered; the overflow
    /// is reported once they are drained.
    pub fn poll(&self) -> Inbound {
        use std::sync::atomic::Ordering;
        match self.receiver.try_recv() {
            Ok(evidence) => Inbound::Evidence(evidence),
            Err(_) if self.overflowed.load(Ordering::Acquire) => Inbound::Overflow,
            Err(_) => Inbound::Empty,
        }
    }
}

/// Oid of a fill row (diagnostics).
pub const fn fill_order(row: &FillObservation) -> ExchangeOrderId {
    match row {
        FillObservation::Instrument(fill) => fill.oid,
        FillObservation::Foreign { oid, .. } => *oid,
    }
}

#[cfg(test)]
#[path = "account_data/tests.rs"]
pub(crate) mod tests;
