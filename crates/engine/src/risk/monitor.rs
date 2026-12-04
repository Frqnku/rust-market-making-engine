use super::checks::{Bucket, collateral, loss_values};
use super::{
    AccountObservation, EventOutcome, ExposureMetrics, PrivateObservation, RecoveryPolicy,
    Rejection, RiskConfig, RiskCounters, RiskEvent, RiskReason, RiskReasons, RiskState,
};
use crate::{
    Applied, BookState, EvidenceAuthority, ExecutionEvent, GenerationGate, MonotonicNanos,
    OrderBook, OrderReservations, Outcome, PlacementBlock, PnlReport, QuotableView, TradingState,
    Valuation, ValuationSource,
};
use mm_domain::{Pnl, Price, SignedQuantity, ValuationPrice};
use std::num::NonZeroU64;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LossReport {
    pub accounting: PnlReport,
    pub net_realized_session: i128,
    pub marked_session: i128,
    pub peak_marked_session: i128,
    pub drawdown: u128,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RiskSnapshot {
    pub state: RiskState,
    pub reasons: RiskReasons,
    pub book: BookState,
    pub private: Option<PrivateObservation>,
    pub account: Option<AccountObservation>,
    pub placement_block: Option<PlacementBlock>,
    pub position: SignedQuantity,
    pub reservations: OrderReservations,
    pub metrics: Option<ExposureMetrics>,
    pub long_headroom_atoms: Option<u128>,
    pub short_headroom_atoms: Option<u128>,
    pub loss: Option<LossReport>,
    /// Exposure, placement, amendment, cancellation and emergency tokens.
    pub available_tokens: [u128; 5],
    /// Fact records, exposure attempts, cancellation attempts and emergency attempts.
    pub journal_remaining: [usize; 4],
    pub consecutive_failures: u32,
    pub outstanding_permits: usize,
    pub counters: RiskCounters,
    pub writer_epoch: usize,
    pub recovery_segments_remaining: usize,
    pub reconstruction_required: bool,
    pub emergency_request_ids_remaining: u64,
    /// Remaining session restart reserve.
    pub restarts_remaining: usize,
    /// Possible handoffs whose correlated outcome record is still reserved.
    pub outcomes_outstanding: usize,
}

#[derive(Debug, Eq, PartialEq)]
pub(super) struct Runtime {
    pub(super) trade: TradingState,
    pub(super) book: OrderBook,
    pub(super) config: RiskConfig,
    pub(super) rates: [Bucket; 5],
    pub(super) at: MonotonicNanos,
    pub(super) revision: u64,
    pub(super) private: Option<PrivateObservation>,
    pub(super) account: Option<AccountObservation>,
    pub(super) private_epoch: u64,
    qualified_private: Option<NonZeroU64>,
    private_history_gap: bool,
    pub(super) reconstruction_required: bool,
    last_reconciliation: u64,
    last_execution_failure: u64,
    last_loss_breach: u64,
    pub(super) active: bool,
    pub(super) sticky: RiskReasons,
    pub(super) consecutive_failures: u32,
    loss_baseline: (i128, i128),
    peak: i128,
}

impl Runtime {
    pub(super) fn new(trade: TradingState, config: RiskConfig) -> Self {
        let limits = config.requests;
        Self {
            book: OrderBook::new(trade.instrument(), config.max_market_age).expect("validated age"),
            trade,
            config,
            rates: [
                limits.exposure,
                limits.placement,
                limits.amendment,
                limits.cancellation,
                limits.emergency,
            ]
            .map(Bucket::new),
            at: MonotonicNanos::new(0),
            revision: 0,
            private: None,
            account: None,
            private_epoch: 0,
            qualified_private: None,
            private_history_gap: false,
            reconstruction_required: false,
            last_reconciliation: 0,
            last_execution_failure: 0,
            last_loss_breach: 0,
            active: false,
            sticky: RiskReasons::default(),
            consecutive_failures: 0,
            loss_baseline: (0, 0),
            peak: 0,
        }
    }

    pub(super) fn check_time(&self, now: MonotonicNanos) -> Result<(), Rejection> {
        if now < self.at {
            Err(Rejection::Clock)
        } else {
            Ok(())
        }
    }

    pub(super) fn market<'a>(
        &'a self,
        gate: &GenerationGate,
        now: MonotonicNanos,
    ) -> Result<QuotableView<'a>, Rejection> {
        let view = self.book.quotable_view(gate, now).ok_or_else(|| {
            let state = self.book.state(gate, now);
            if state == BookState::NonQuotable(crate::NonQuotableReason::Stale) {
                Rejection::MarketAge
            } else {
                Rejection::Market(state)
            }
        })?;
        let spread = view.spread().atoms();
        if spread > self.config.max_spread.get()
            || self
                .config
                .min_spread
                .is_some_and(|minimum| spread < minimum.get())
        {
            return Err(Rejection::Spread);
        }
        Ok(view)
    }

    pub(super) fn private_health(&self, now: MonotonicNanos) -> Result<(), Rejection> {
        let private = self
            .private
            .filter(|observation| {
                observation.connected
                    && now
                        .checked_duration_since(observation.observed_at)
                        .is_some_and(|age| age < self.config.max_private_age)
            })
            .ok_or(Rejection::PrivateHealth)?;
        if self.qualified_private != Some(private.session) || self.continuity_blocked() {
            return Err(Rejection::PrivateReconciliation);
        }
        Ok(())
    }

    pub(super) fn qualified_accounting(&self) -> bool {
        !self.continuity_blocked()
            && self
                .trade
                .accounting_provenance()
                .is_some_and(|provenance| {
                    self.trade.mode().authority(provenance) == EvidenceAuthority::Authoritative
                })
            && self.trade.placement_block().is_none()
    }

    fn continuity_blocked(&self) -> bool {
        self.private_history_gap
            || self.sticky.contains(RiskReason::QueueFault)
            || self.sticky.contains(RiskReason::FactJournalFault)
    }

    pub(super) fn accepts_private(&self, session: NonZeroU64) -> bool {
        self.private
            .is_some_and(|private| private.connected && private.session == session)
    }

    pub(super) fn require_reconstruction(&mut self, reason: RiskReason) {
        self.sticky.set(reason, true);
        self.reconstruction_required = true;
        self.invalidate_private_evidence();
    }

    pub(super) fn replace_writer_authority(&mut self, now: MonotonicNanos) {
        self.at = now;
        self.revision += 1;
        self.private_epoch += 1;
        if let Some(private) = &mut self.private {
            private.connected = false;
            private.observed_at = now;
        }
        self.account = None;
        self.active = false;
        self.reconstruction_required = false;
        self.invalidate_private_evidence();
    }

    /// Continuity of private facts is no longer established: earlier
    /// evidence is fenced and funding attribution needs a new anchor
    /// (ADR 0020).
    fn invalidate_private_evidence(&mut self) {
        self.qualified_private = None;
        self.trade.fence_private_evidence();
        self.trade.reset_attribution();
    }

    pub(super) fn account(
        &self,
        now: MonotonicNanos,
    ) -> Result<(AccountObservation, Price), Rejection> {
        let account = self
            .account
            .filter(|account| {
                account.valid
                    && self
                        .private
                        .is_some_and(|private| private.session == account.session)
                    && self.trade.mode().authority(account.provenance)
                        == EvidenceAuthority::Authoritative
                    && now
                        .checked_duration_since(account.observed_at)
                        .is_some_and(|age| age < self.config.max_valuation_age)
            })
            .ok_or(Rejection::Valuation)?;
        let mark = account.mark.ok_or(Rejection::Valuation)?;
        Ok((account, mark))
    }

    fn pnl(&self, now: MonotonicNanos) -> Result<(PnlReport, i128, i128), Rejection> {
        if !self.qualified_accounting() {
            return Err(Rejection::Accounting);
        }
        let (account, mark) = self.account(now)?;
        let valuation = Valuation {
            source: ValuationSource::Mark,
            price: ValuationPrice::from_price(mark),
            observed_at: account.observed_at,
        };
        let report = self
            .trade
            .pnl(Some(&valuation), now, self.config.max_valuation_age);
        let realized = Pnl::net(
            report.realized,
            Pnl::from_atoms(0),
            report.fees,
            report.funding,
        )
        .ok_or(Rejection::Arithmetic)?
        .atoms();
        let marked = report.net.map_err(|_| Rejection::Arithmetic)?.atoms();
        Ok((report, realized, marked))
    }

    pub(super) fn loss(&self, now: MonotonicNanos) -> Result<LossReport, Rejection> {
        let (accounting, realized, marked) = self.pnl(now)?;
        let (net_realized_session, marked_session, peak_marked_session, drawdown) =
            loss_values(realized, marked, self.loss_baseline, self.peak)?;
        Ok(LossReport {
            accounting,
            net_realized_session,
            marked_session,
            peak_marked_session,
            drawdown,
        })
    }

    fn monitor_loss(&mut self, now: MonotonicNanos) {
        let Ok(loss) = self.loss(now) else { return };
        self.peak = loss.peak_marked_session;
        let limits = self.config.loss;
        let past_limit = |pnl: i128, cap: mm_domain::Notional| pnl < -cap.atoms();
        let breaches = [
            (
                RiskReason::RealizedLoss,
                past_limit(loss.net_realized_session, limits.realized),
            ),
            (
                RiskReason::MarkedLoss,
                past_limit(loss.marked_session, limits.marked),
            ),
            (
                RiskReason::Drawdown,
                loss.drawdown > limits.drawdown.atoms().cast_unsigned(),
            ),
        ];
        for (reason, breached) in breaches {
            if breached && !self.sticky.contains(reason) {
                self.sticky.set(reason, true);
                self.last_loss_breach = self.revision;
            }
        }
    }

    pub(super) fn metrics(&self, now: MonotonicNanos) -> Result<ExposureMetrics, Rejection> {
        let (_, mark) = self.account(now)?;
        ExposureMetrics::from_reservations(
            self.trade.position().quantity(),
            self.trade.orders().reservations(),
            mark,
        )
    }

    pub(super) fn current_exposure(&self, now: MonotonicNanos) -> Result<(), Rejection> {
        let (account, _) = self.account(now)?;
        let orders = self.trade.orders().reservations();
        let metrics = self.metrics(now)?;
        metrics.check(metrics, orders, orders, &self.config, false)?;
        if let Some(limits) = self.config.collateral {
            collateral(metrics, account, limits)?;
        }
        Ok(())
    }

    pub(super) fn status(
        &self,
        gate: &GenerationGate,
        now: MonotonicNanos,
    ) -> (RiskState, RiskReasons) {
        let mut reasons = self.sticky;
        let clock = self.check_time(now).is_err();
        reasons.set(RiskReason::Startup, !self.active);
        reasons.set(RiskReason::Market, self.market(gate, now).is_err());
        let private = self.private_health(now);
        reasons.set(
            RiskReason::PrivateHealth,
            private == Err(Rejection::PrivateHealth),
        );
        reasons.set(
            RiskReason::PrivateReconciliation,
            private == Err(Rejection::PrivateReconciliation),
        );
        let blocked = self.trade.authorization().is_err() || self.trade.sequence_exhausted();
        let accounting = !self.qualified_accounting();
        reasons.set(RiskReason::TradingBlocked, blocked);
        reasons.set(RiskReason::Accounting, accounting);
        let valuation = self.account(now).is_err();
        reasons.set(RiskReason::Valuation, valuation);
        reasons.set(RiskReason::PrivateHistoryGap, self.private_history_gap);
        let exposure = self.current_exposure(now);
        let collateral = exposure == Err(Rejection::Collateral);
        let arithmetic = clock
            || exposure == Err(Rejection::Arithmetic)
            || self.loss(now) == Err(Rejection::Arithmetic);
        let over_limit = exposure.is_err() && !valuation && !arithmetic && !collateral;
        reasons.set(RiskReason::Exposure, over_limit);
        reasons.set(RiskReason::Collateral, collateral);
        reasons.set(RiskReason::Arithmetic, arithmetic);
        let state = if !self.sticky.is_empty() {
            RiskState::Halted
        } else if !self.active {
            RiskState::Initializing
        } else if blocked || accounting || private == Err(Rejection::PrivateReconciliation) {
            RiskState::RecoveryRequired
        } else if valuation
            || arithmetic
            || private.is_err()
            || reasons.contains(RiskReason::Market)
        {
            RiskState::Degraded
        } else if over_limit || collateral {
            RiskState::ReduceOnly
        } else {
            RiskState::Operational
        };
        (state, reasons)
    }

    fn verify_private(&mut self) {
        if self.qualified_accounting()
            && let Some(private) = self.private.filter(|private| private.connected)
        {
            self.qualified_private = Some(private.session);
            self.last_reconciliation = self.revision;
        }
    }

    fn observe_private(&mut self, value: PrivateObservation) {
        if self.private.is_some_and(|old| {
            value.session < old.session
                || value.observed_at < old.observed_at
                || (value.connected && !old.connected && value.session == old.session)
        }) || value.observed_at > self.at
        {
            return;
        }
        if self
            .private
            .is_none_or(|old| old.session != value.session || old.connected != value.connected)
        {
            self.private_epoch += 1;
            self.invalidate_private_evidence();
        }
        self.private = Some(value);
    }

    fn unverified_private_fact(&mut self, input: &crate::Input) -> EventOutcome {
        use crate::Input;
        // A known identical execution or funding changes neither accounting
        // nor continuity. Everything else that may carry a new fact must
        // be covered by current-session authority. The risk journal retains
        // the hint outside the trading engine's retry/attribution machinery.
        let duplicate = match input {
            Input::Execution(ExecutionEvent::Fill(fill)) => self
                .trade
                .orders()
                .execution(fill.execution_id)
                .is_some_and(|record| {
                    record.matches(fill)
                        && fill
                            .order
                            .exchange_id
                            .is_none_or(|id| record.exchange_id == Some(id))
                }),
            Input::VenueFill(timed) => {
                let fill = timed.fill;
                self.trade
                    .orders()
                    .execution(fill.execution_id)
                    .is_some_and(|record| {
                        record.matches(&fill)
                            && fill
                                .order
                                .exchange_id
                                .is_none_or(|id| record.exchange_id == Some(id))
                    })
            }
            Input::Funding(funding)
            | Input::VenueFunding(crate::attribution::FundingSettlement { funding, .. }) => {
                funding.currency == self.trade.position().currency()
                    && self.trade.position().funding_amount(funding.id) == Some(funding.amount)
            }
            Input::Reconcile(_) | Input::Restate(_) => return EventOutcome::PrivateSessionMismatch,
            _ => false,
        };
        if duplicate {
            return EventOutcome::PrivateDuplicate;
        }
        self.revision += 1;
        self.private_history_gap = true;
        self.invalidate_private_evidence();
        EventOutcome::PrivateSessionMismatch
    }

    fn observe_trade(&mut self, input: &crate::Input) -> EventOutcome {
        if matches!(input, crate::Input::Restate(_)) && self.reconstruction_required {
            return EventOutcome::RecoveryRefused;
        }
        let outcome = self.trade.process(input);
        if matches!(outcome, Ok(Outcome::Restated { .. })) {
            self.private_history_gap = false;
            self.sticky.set(RiskReason::QueueFault, false);
            self.sticky.set(RiskReason::FactJournalFault, false);
        }
        if matches!(
            outcome,
            Ok(Outcome::Reconciled {
                history_verified: true,
                ..
            } | Outcome::Restated { .. })
        ) {
            self.verify_private();
        }
        if let crate::Input::Execution(event) = input
            && matches!(outcome, Ok(Outcome::OrderUpdated { .. }))
        {
            match event {
                ExecutionEvent::PlacementRejected { .. }
                | ExecutionEvent::PlacementTimedOut { .. }
                | ExecutionEvent::CancelRejected { .. }
                | ExecutionEvent::CancelTimedOut { .. }
                | ExecutionEvent::AmendRejected { .. }
                | ExecutionEvent::AmendTimedOut { .. } => {
                    self.last_execution_failure = self.revision;
                    self.consecutive_failures = self.consecutive_failures.saturating_add(1);
                    if self.consecutive_failures >= self.config.max_execution_failures.get() {
                        self.sticky.set(RiskReason::ExecutionFailures, true);
                    }
                }
                ExecutionEvent::Acknowledged { .. }
                | ExecutionEvent::CancelConfirmed { .. }
                | ExecutionEvent::AmendAccepted { .. } => self.consecutive_failures = 0,
                _ => {}
            }
        }
        EventOutcome::Trading(outcome)
    }

    fn recover(
        &mut self,
        event: &RiskEvent,
        gate: &GenerationGate,
        now: MonotonicNanos,
    ) -> EventOutcome {
        let healthy = self.market(gate, now).is_ok()
            && self.private_health(now).is_ok()
            && self.trade.authorization().is_ok()
            && self.loss(now).is_ok();
        match event {
            RiskEvent::Activate if healthy && self.sticky.is_empty() => self.active = true,
            RiskEvent::ResetManualHalt => self.sticky.set(RiskReason::ManualHalt, false),
            RiskEvent::RestartLossSession
                if healthy
                    && self.config.recovery
                        == RecoveryPolicy::OperatorMayRestartLossAndFailureLimits
                    && self.last_reconciliation > self.last_loss_breach =>
            {
                let Ok((_, realized, marked)) = self.pnl(now) else {
                    return EventOutcome::RecoveryRefused;
                };
                self.loss_baseline = (realized, marked);
                self.peak = 0;
                for reason in [
                    RiskReason::RealizedLoss,
                    RiskReason::MarkedLoss,
                    RiskReason::Drawdown,
                ] {
                    self.sticky.set(reason, false);
                }
            }
            RiskEvent::ResetExecutionFailures
                if healthy
                    && self.config.recovery
                        == RecoveryPolicy::OperatorMayRestartLossAndFailureLimits
                    && self.last_reconciliation > self.last_execution_failure =>
            {
                self.consecutive_failures = 0;
                self.sticky.set(RiskReason::ExecutionFailures, false);
            }
            _ => return EventOutcome::RecoveryRefused,
        }
        EventOutcome::Observed
    }

    pub(super) fn apply(
        &mut self,
        event: &RiskEvent,
        gate: &GenerationGate,
        now: MonotonicNanos,
    ) -> EventOutcome {
        self.at = now;
        if let RiskEvent::PrivateFact { session, input } = event
            && !self.accepts_private(*session)
        {
            return self.unverified_private_fact(input);
        }
        let result = match event {
            RiskEvent::Timer => EventOutcome::Observed,
            RiskEvent::Market(update) => {
                let result = self.book.apply(update, gate);
                if matches!(result, Ok(Applied::Accepted) | Err(_)) {
                    self.revision += 1;
                }
                EventOutcome::Market(result)
            }
            _ => {
                self.revision += 1;
                match event {
                    RiskEvent::ExecutionRestart(fence) => {
                        self.trade.skip_identities_through(
                            fence.client,
                            fence.request,
                            fence.emergency,
                        );
                        self.private_epoch += 1;
                        if let Some(private) = &mut self.private {
                            private.connected = false;
                            private.observed_at = now;
                        }
                        self.account = None;
                        self.active = false;
                        self.invalidate_private_evidence();
                    }
                    RiskEvent::TransportUnknown(event) => {
                        let outcome = self.observe_trade(&crate::Input::Execution(*event));
                        self.monitor_loss(now);
                        return outcome;
                    }
                    RiskEvent::Private(value) => self.observe_private(*value),
                    RiskEvent::Account(account) => {
                        if account.observed_at <= now
                            && self.account.is_none_or(|old| {
                                account.session >= old.session
                                    && account.observed_at >= old.observed_at
                            })
                            && self
                                .private
                                .is_some_and(|private| private.session == account.session)
                        {
                            self.account = Some(*account);
                        }
                    }
                    RiskEvent::Halt => self.sticky.set(RiskReason::ManualHalt, true),
                    RiskEvent::QueueFault => self.require_reconstruction(RiskReason::QueueFault),
                    RiskEvent::Trading(input) => {
                        let outcome = self.observe_trade(input);
                        self.monitor_loss(now);
                        return outcome;
                    }
                    RiskEvent::PrivateFact { input, .. } => {
                        let outcome = self.observe_trade(input);
                        self.monitor_loss(now);
                        return outcome;
                    }
                    _ => return self.recover(event, gate, now),
                }
                EventOutcome::Observed
            }
        };
        self.monitor_loss(now);
        result
    }
}
