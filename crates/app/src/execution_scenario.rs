//! Deterministic offline execution and restart exercises.

use super::*;
use crate::scenario::ScenarioReport;
use mm_domain::QUOTE_AMOUNT_SCALE;
use mm_engine::risk::RiskReason;
use mm_engine::risk::{
    EmergencyPolicy, JournalLimits, LossLimits, RateLimit, RecoveryPolicy, RequestLimits,
    RiskConfig, RiskState,
};
use mm_hyperliquid::InstrumentMetadata;
use std::fmt::Write as _;
use std::time::{Duration, Instant};

const MID: u64 = 100_000 * Price::SCALE;
const SECOND: u64 = 1_000_000_000;
const WALL: u64 = 1_800_000_000_000;
const SIGNING_LIFETIME_MS: u64 = 5_000;
const FIXTURE_SIGNER: &str = "0x7e5f4552091a69125d5dfcb7b8c2659029395bdf";
const LIMITS: Limits = Limits {
    ordinary_bytes: 256 * 1024,
    emergency_bytes: 32 * 1024,
    control_bytes: 32 * 1024,
    protected_bytes: 8 * 1024,
};

fn nz(value: u64) -> NonZeroU64 {
    NonZeroU64::new(value).expect("positive fixture identity")
}

fn instrument() -> InstrumentId {
    InstrumentId::new(1).expect("fixture instrument")
}

fn currency() -> CurrencyId {
    CurrencyId::new(1).expect("fixture currency")
}

fn price(atoms: u64) -> Price {
    Price::from_atoms(atoms).expect("positive fixture price")
}

fn money(units: i128) -> Notional {
    Notional::from_atoms(units * QUOTE_AMOUNT_SCALE).expect("positive fixture amount")
}

fn identity() -> Identity {
    Identity {
        session: nz(8),
        // Fixed identifier of the offline scenario profile. An execution
        // session must bind a digest of its complete validated configuration.
        config_digest: [8; 32],
        signer: [0; 20],
    }
}

pub(super) fn profile() -> RuntimeConfig {
    let mut trading = TradingConfig::new(
        instrument(),
        SessionId::new(identity().session.get()).expect("fixture session"),
        currency(),
    );
    trading.mode = ExecutionMode::Simulation;
    trading.orders.order_capacity = 8;
    let rate = RateLimit {
        burst: NonZeroU32::new(8).unwrap(),
        interval_nanos: nz(SECOND),
    };
    let position_limit = CumulativeQuantity::from_atoms(2_000);
    let config = RiskConfig {
        constraints: mm_hyperliquid::perpetual_constraints(instrument(), 5, Some(money(10)))
            .unwrap(),
        max_long: position_limit,
        max_short: position_limit,
        max_order_quantity: Quantity::from_atoms(400),
        max_order_notional: money(50),
        max_position_notional: money(250),
        max_outstanding_buy: position_limit,
        max_outstanding_sell: position_limit,
        max_outstanding_notional: money(200),
        max_retained: 8,
        max_per_side: 4,
        max_deviation_ppm: NonZeroU32::new(500).unwrap(),
        max_market_age: Duration::from_secs(30),
        max_private_age: Duration::from_secs(30),
        max_valuation_age: Duration::from_secs(30),
        max_spread: nz(30 * Price::SCALE),
        min_spread: None,
        loss: LossLimits {
            realized: money(10),
            marked: money(10),
            drawdown: money(10),
        },
        collateral: None,
        requests: RequestLimits {
            exposure: rate,
            placement: rate,
            amendment: rate,
            cancellation: rate,
            emergency: rate,
        },
        max_execution_failures: NonZeroU32::new(8).unwrap(),
        permit_lifetime: Duration::from_secs(1),
        emergency: EmergencyPolicy::AnyHaltOrRecovery,
        recovery: RecoveryPolicy::RestartAfterCriticalHalt,
    };
    RuntimeConfig {
        identity: identity(),
        storage: LIMITS,
        queues: [4, 2, 2],
        trading,
        risk: config,
        journal: JournalLimits::new(96, 16, 8, 8),
        outcome_timeout: Duration::from_secs(2),
    }
}

pub(super) fn fixture_actions() -> Result<BtcActions, Error> {
    Ok(BtcActions::new(
        &InstrumentMetadata {
            symbol: "BTC".into(),
            asset_index: 3,
            size_decimals: 5,
            universe_len: 4,
            response_bytes: 0,
            response_fingerprint: 0,
        },
        instrument(),
        money(10),
        400,
    )?)
}

pub(super) fn fixture_signer() -> Result<TestnetSigner, Error> {
    let account = WalletAddress::parse("0x0101010101010101010101010101010101010101")?;
    let signer = WalletAddress::parse(FIXTURE_SIGNER)?;
    // Public, deterministic scalar used solely by the offline composition.
    Ok(TestnetSigner::read_from(
        format!("{:064x}", 1).as_bytes(),
        account,
        signer,
    )?)
}

fn legacy() -> LegacyRecords {
    LegacyRecords {
        bid: price(MID - 5 * Price::SCALE),
        ask: price(MID + 5 * Price::SCALE),
        amend: price(MID - 6 * Price::SCALE),
        book: |generation, received_at| {
            let level = |price| BookLevel {
                price,
                quantity: Quantity::from_atoms(500),
                order_count: 1,
            };
            let snapshot = ValidatedBookSnapshot::from_slices(
                instrument(),
                UnixMillis::new(WALL),
                &[level(price(MID - 5 * Price::SCALE))],
                &[level(price(MID + 5 * Price::SCALE))],
            )
            .map_err(|_| Error::State("fixture snapshot"))?;
            Ok(MarketDataUpdate {
                snapshot,
                generation,
                sequence: nz(1),
                received_at,
            })
        },
        account: |session, observed_at| AccountObservation {
            session,
            observed_at,
            provenance: HistoryProvenance::SimulatedVenue,
            valid: true,
            equity: Pnl::from_atoms(money(1_000).atoms()),
            available_collateral: money(1_000),
            margin_used: money(0),
            mark: Some(price(MID)),
        },
    }
}

pub(super) fn block_time() -> BlockTimeBounds {
    BlockTimeBounds {
        earliest_ms: WALL - 100,
        latest_ms: WALL + 100,
    }
}

impl Coordinator {
    fn new(path: &Path) -> Result<Self, Error> {
        Self::create(
            path,
            profile(),
            fixture_actions()?,
            fixture_signer()?,
            Some(legacy()),
        )
    }

    fn recover(path: &Path) -> Result<Self, Error> {
        Self::open(
            path,
            profile(),
            fixture_actions()?,
            fixture_signer()?,
            Some(legacy()),
        )
    }

    #[cfg(test)]
    fn prepare(&mut self, command: Command, wall_ms: u64) -> Result<Commit, Error> {
        self.prepare_with_clock(command, wall_ms, block_time())
    }

    #[cfg(test)]
    fn begin_intent(&mut self, command: Command, wall_ms: u64) -> Result<PendingIntent, Error> {
        self.begin_intent_with_clock(command, wall_ms, block_time())
    }

    #[cfg(test)]
    fn handoff(&mut self, commit: Commit) -> Result<(u64, SimulatedSubmission), Error> {
        self.handoff_with_expiry(commit, WALL + SIGNING_LIFETIME_MS)
    }

    #[cfg(test)]
    fn begin_handoff(&mut self, commit: Commit) -> Result<PendingHandoff, Error> {
        self.begin_handoff_with_expiry(commit, WALL + SIGNING_LIFETIME_MS)
    }
}

trait FixtureHarness: Sized {
    fn state(&self) -> &Runtime;
    fn record(&mut self, entry: Entry, lane: Lane) -> Result<Option<EventOutcome>, Error>;
    fn submit(
        &mut self,
        command: Command,
        venue: &mut FakeVenue,
        response: Reply,
    ) -> Result<Intent, Error>;
    fn shutdown_inputs(&mut self) -> Result<(), Error>;
    fn finish(self) -> Result<(), Error>;

    fn shutdown(
        mut self,
        venue: &mut FakeVenue,
        deadline: Instant,
    ) -> Result<ShutdownDisposition, Error> {
        self.shutdown_inputs()?;
        let mut next_slot = 0;
        let mut transport_failed = false;
        while Instant::now() < deadline {
            let plan = self
                .state()
                .risk
                .plan_emergency(next_slot, 8, self.state().at);
            let Some(Operation::EmergencyCancel { client_id }) =
                plan.proposal.map(|proposal| proposal.operation)
            else {
                break;
            };
            next_slot = plan.next_slot;
            match self.submit(
                Command::Cancel {
                    client: client_id.as_u128(),
                    emergency: true,
                },
                venue,
                Reply::Answer,
            ) {
                Ok(_) => {}
                Err(error @ Error::Journal(_)) => return Err(error),
                Err(_) => {
                    transport_failed = true;
                    break;
                }
            }
        }
        let state = self.state().risk.state();
        let disposition = if transport_failed {
            ShutdownDisposition::TransportFailure
        } else if state.orders().retained() == 0 && state.placement_block().is_none() {
            ShutdownDisposition::Settled
        } else {
            ShutdownDisposition::Unresolved
        };
        self.record(Entry::ShutdownResult { disposition }, Lane::Control)?;
        self.finish()?;
        Ok(disposition)
    }

    fn private_fact(&mut self, fact: Fact) -> Result<Option<EventOutcome>, Error> {
        self.record(
            Entry::Fact {
                session: self.state().private,
                fact,
            },
            Lane::Ordinary,
        )
    }

    fn reconcile(&mut self, venue: &FakeVenue) -> Result<(), Error> {
        let result = self.record(
            Entry::Reconcile {
                session: self.state().private,
                position: venue.position,
                orders: venue.orders.clone(),
                trades: venue.trades.clone(),
                fundings: venue.fundings.clone(),
            },
            Lane::Ordinary,
        )?;
        ensure(
            matches!(result, Some(EventOutcome::Trading(Ok(Outcome::Reconciled {
            remaining, history_verified: true, ..
        }))) if remaining.is_empty()),
            "reconciliation incomplete",
        )
    }

    fn prepare_restatement(&mut self, venue: &FakeVenue) -> Result<u64, Error> {
        self.record(Entry::BeginRecovery, Lane::Control)?;
        let boundary = self
            .state()
            .risk
            .state()
            .recovery()
            .ok_or(Error::State("no recovery boundary"))?;
        self.record(
            Entry::RestatementStart {
                session: self.state().private,
                recovery: boundary.recovery.get(),
                venue_sequence: boundary.venue_sequence,
                position: venue.position,
                executions: venue
                    .trades
                    .len()
                    .try_into()
                    .map_err(|_| Error::State("history count"))?,
                fundings: venue
                    .fundings
                    .len()
                    .try_into()
                    .map_err(|_| Error::State("funding count"))?,
                orders: venue
                    .orders
                    .len()
                    .try_into()
                    .map_err(|_| Error::State("order count"))?,
            },
            Lane::Control,
        )?;
        let start = self
            .state()
            .restatement
            .as_ref()
            .ok_or(Error::State("restatement missing"))?
            .start;
        for (index, trade) in venue.trades.iter().copied().enumerate() {
            self.record(
                Entry::RestatementExecution {
                    start,
                    sequence: index as u64 + 1,
                    trade,
                },
                Lane::Ordinary,
            )?;
        }
        for &funding in &venue.fundings {
            self.record(Entry::RestatementFunding { start, funding }, Lane::Ordinary)?;
        }
        for &order in &venue.orders {
            self.record(Entry::RestatementOrder { start, order }, Lane::Ordinary)?;
        }
        let draft = self
            .state()
            .restatement
            .as_ref()
            .expect("start was applied");
        self.state()
            .risk
            .state()
            .qualify_restatement(&draft.evidence)
            .map_err(|_| Error::State("restatement evidence refused"))?;
        Ok(start)
    }

    fn restate(&mut self, venue: &FakeVenue) -> Result<(), Error> {
        let start = self.prepare_restatement(venue)?;
        let result = self.record(Entry::RestatementCommit { start }, Lane::Control)?;
        ensure(
            matches!(
                result,
                Some(EventOutcome::Trading(Ok(Outcome::Restated { .. })))
            ),
            "restatement refused",
        )
    }

    fn qualify(&mut self, venue: &FakeVenue, session: NonZeroU64) -> Result<(), Error> {
        self.record(
            Entry::Private {
                session,
                connected: true,
            },
            Lane::Control,
        )?;
        self.record(Entry::Account { session }, Lane::Ordinary)?;
        self.reconcile(venue)?;
        self.record(Entry::Activate, Lane::Control)?;
        ensure(
            self.state().risk.snapshot(self.state().at).state == RiskState::Operational,
            "activation refused",
        )
    }
}

#[cfg(test)]
impl FixtureHarness for Coordinator {
    fn state(&self) -> &Runtime {
        &self.runtime
    }
    fn record(&mut self, entry: Entry, lane: Lane) -> Result<Option<EventOutcome>, Error> {
        Coordinator::record(self, entry, lane)
    }
    fn submit(
        &mut self,
        command: Command,
        venue: &mut FakeVenue,
        response: Reply,
    ) -> Result<Intent, Error> {
        let commit = self.prepare_with_clock(command, WALL, block_time())?;
        let (sequence, handoff) = self.handoff_with_expiry(commit, WALL + SIGNING_LIFETIME_MS)?;
        let (_, intent) = self.runtime.cut(sequence)?;
        match venue.apply(handoff, intent, response) {
            Ok(fact) => {
                self.record_response(sequence, fact)?;
                Ok(intent)
            }
            Err(error) => {
                self.record_response(sequence, intent.timeout()?)?;
                Err(error)
            }
        }
    }

    fn shutdown_inputs(&mut self) -> Result<(), Error> {
        self.record(Entry::Halt, Lane::Control)?;
        self.record(Entry::RevokeMarket, Lane::Control)?;
        if let Some((intent_sequence, _, _)) = self.runtime.prepared {
            self.record(Entry::Unsent { intent_sequence }, Lane::Control)?;
        }
        for (sequence, intent) in self.runtime.inflight.into_iter().flatten() {
            self.record_response(sequence, intent.timeout()?)?;
        }
        Ok(())
    }

    fn finish(self) -> Result<(), Error> {
        Ok(self.journal.shutdown()?)
    }
}

struct ScenarioDriver {
    engine: ExecutionRuntime,
    executor: tokio::runtime::Runtime,
}

struct ScenarioTransport<'a> {
    venue: &'a mut FakeVenue,
    reply: Option<Reply>,
    answer: Option<(Lane, u64, TransportOutcome)>,
    intent: Option<Intent>,
    error: Option<Error>,
}

impl SimulationTransport for ScenarioTransport<'_> {
    fn ready(&mut self, _: Lane) -> bool {
        self.reply.is_some()
    }

    fn try_submit(&mut self, lane: Lane, submission: Submission) -> Result<(), TransportStopped> {
        let reply = self.reply.take().ok_or(TransportStopped)?;
        let sequence = submission.sequence();
        self.intent = Some(submission.intent);
        match self
            .venue
            .apply(submission.delivery, submission.intent, reply)
        {
            Ok(fact) => {
                let Input::Execution(event) =
                    fact.input(currency()).map_err(|_| TransportStopped)?
                else {
                    return Err(TransportStopped);
                };
                self.answer = Some((lane, sequence, TransportOutcome::Answer(event)));
                Ok(())
            }
            Err(error) => {
                self.error = Some(error);
                Err(TransportStopped)
            }
        }
    }

    fn poll_outcome(&mut self, lane: Lane) -> Option<(u64, TransportOutcome)> {
        if self
            .answer
            .is_some_and(|(record_lane, _, _)| record_lane == lane)
        {
            self.answer
                .take()
                .map(|(_, sequence, outcome)| (sequence, outcome))
        } else {
            None
        }
    }
}

impl ScenarioDriver {
    fn new(path: &Path) -> Result<Self, Error> {
        Ok(Self {
            engine: ExecutionRuntime::start(Coordinator::new(path)?)?,
            executor: tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()
                .map_err(JournalError::from)?,
        })
    }

    fn wait_if_pending(&mut self) -> Result<(), Error> {
        let changed = self.engine.notification();
        self.executor.block_on(async {
            tokio::time::timeout(Duration::from_secs(5), changed.notified())
                .await
                .map_err(|_| Error::State("scenario worker deadline"))
        })
    }

    fn drain(&mut self) -> Result<(), Error> {
        while !self.engine.is_durable()? {
            self.wait_if_pending()?;
        }
        Ok(())
    }
}

impl FixtureHarness for ScenarioDriver {
    fn state(&self) -> &Runtime {
        &self.engine.core.runtime
    }

    fn record(&mut self, entry: Entry, _lane: Lane) -> Result<Option<EventOutcome>, Error> {
        let result = self.engine.try_record(entry, self.engine.time())?;
        self.drain()?;
        Ok(result)
    }

    fn submit(
        &mut self,
        command: Command,
        venue: &mut FakeVenue,
        reply: Reply,
    ) -> Result<Intent, Error> {
        let now = self.engine.time();
        let Admission::Started(_) =
            self.engine
                .propose(command, now, WALL, block_time(), WALL + SIGNING_LIFETIME_MS)?
        else {
            return Err(Error::Check("legacy scenario does not allocate ranges"));
        };
        let mut transport = ScenarioTransport {
            venue,
            reply: Some(reply),
            answer: None,
            intent: None,
            error: None,
        };
        loop {
            self.engine
                .advance(now, WALL, block_time(), &mut transport)?;
            if self.engine.stage() == ExecutionStage::Idle && self.engine.is_durable()? {
                if let Some(error) = transport.error {
                    return Err(error);
                }
                return transport
                    .intent
                    .ok_or(Error::Check("expected a simulated handoff"));
            }
            self.wait_if_pending()?;
        }
    }

    fn shutdown_inputs(&mut self) -> Result<(), Error> {
        self.engine.try_start_shutdown(self.engine.time())?;
        self.drain()
    }

    fn finish(self) -> Result<(), Error> {
        Ok(self.engine.core.journal.shutdown()?)
    }
}

enum Reply {
    Answer,
    Lose,
    Reject,
}

#[derive(Default)]
struct FakeVenue {
    orders: Vec<Open>,
    trades: Vec<Trade>,
    position: i128,
    fundings: Vec<Cash>,
}

impl FakeVenue {
    fn apply(
        &mut self,
        submission: SimulatedSubmission,
        intent: Intent,
        response: Reply,
    ) -> Result<Fact, Error> {
        let SimulatedSubmission {
            approval: handoff,
            signed,
        } = submission;
        if let Some(signed) = signed {
            let request: serde_json::Value = serde_json::from_slice(signed.as_bytes())
                .map_err(|_| Error::State("invalid signed transport body"))?;
            ensure(
                request["nonce"].as_u64() == Some(intent.nonce),
                "wire nonce mismatch",
            )?;
            let expected = match intent.command {
                Command::Place { .. } | Command::Replace { .. } => "order",
                _ if intent.exchange.is_some() => "cancel",
                _ => "cancelByCloid",
            };
            ensure(
                request["action"]["type"] == expected,
                "wire action mismatch",
            )?;
        } else {
            ensure(
                matches!(intent.command, Command::Amend { .. }),
                "signed action required",
            )?;
        }
        let client = handoff.client_id().as_u128();
        let request = handoff.request_id().map(RequestId::get);
        ensure(
            client == intent.client && request == intent.request,
            "wrong handoff",
        )?;
        let fact = match intent.command {
            Command::Place { direction, .. } | Command::Replace { direction, .. } => {
                if matches!(response, Reply::Reject) {
                    return Ok(Fact::PlaceRejected { client });
                }
                ensure(self.orders.len() < 8, "fake venue capacity")?;
                let params = handoff
                    .params()
                    .ok_or(Error::State("missing order terms"))?;
                let oid = handoff.client_id().counter() + 1_000;
                self.orders.push(Open {
                    client,
                    oid,
                    direction,
                    price: params.price.atoms(),
                    quantity: params.quantity.atoms(),
                    filled: 0,
                });
                Fact::Acknowledged { client, oid }
            }
            Command::Amend { .. } => {
                let order = self
                    .orders
                    .iter_mut()
                    .find(|row| row.client == client)
                    .ok_or(Error::State("fake amend target"))?;
                let params = handoff
                    .params()
                    .ok_or(Error::State("missing amend terms"))?;
                order.price = params.price.atoms();
                order.quantity = params.quantity.atoms();
                Fact::AmendAccepted {
                    client,
                    request: request.ok_or(Error::State("amend request"))?,
                }
            }
            Command::Cancel { .. } | Command::CancelForReplacement { .. } => {
                let index = self
                    .orders
                    .iter()
                    .position(|row| row.client == client)
                    .ok_or(Error::State("fake cancel target"))?;
                let order = self.orders.remove(index);
                Fact::Canceled {
                    client,
                    request,
                    cumulative: order.filled,
                }
            }
            Command::Exact { .. } => return Err(Error::Check("fixture expects a legacy command")),
        };
        if matches!(response, Reply::Lose) {
            intent.timeout()
        } else {
            Ok(fact)
        }
    }

    fn fill(&mut self, client: u128, quantity: u64) -> Result<Trade, Error> {
        ensure(self.trades.len() < 8, "fake fill capacity")?;
        let order = self
            .orders
            .iter_mut()
            .find(|row| row.client == client)
            .ok_or(Error::State("fake fill target"))?;
        let filled = order
            .filled
            .checked_add(quantity)
            .ok_or(Error::State("fake fill overflow"))?;
        ensure(filled < order.quantity, "fake partial fill size")?;
        order.filled = filled;
        let trade = Trade {
            client,
            oid: order.oid,
            direction: order.direction,
            price: order.price,
            quantity,
            id: self.trades.len() as u128 + 1,
            fee_atoms: 1_000_000,
        };
        self.position += match order.direction {
            Direction::Bid => i128::from(quantity),
            Direction::Ask => -i128::from(quantity),
        };
        self.trades.push(trade);
        Ok(trade)
    }
}

fn ensure(condition: bool, detail: &'static str) -> Result<(), Error> {
    if condition {
        Ok(())
    } else {
        Err(Error::Check(detail))
    }
}

fn scenario(path: &Path, text: &mut String) -> Result<(), Error> {
    let mut venue = FakeVenue::default();
    let mut coordinator = ScenarioDriver::new(path)?;
    coordinator.engine.core.runtime.at = MonotonicNanos::new(SECOND);
    coordinator.record(Entry::Book { generation: nz(1) }, Lane::Ordinary)?;
    coordinator.qualify(&venue, nz(1))?;
    writeln!(text, "startup reconciled and explicitly activated").unwrap();

    let place = Command::Place {
        direction: Direction::Bid,
        quantity: 300,
    };
    let placed = coordinator.submit(place, &mut venue, Reply::Answer)?;
    let fill = Fact::Fill {
        trade: venue.fill(placed.client, 100)?,
    };
    coordinator.private_fact(fill)?;
    coordinator.private_fact(fill)?;
    ensure(
        coordinator
            .state()
            .risk
            .state()
            .position()
            .quantity()
            .atoms()
            == 100,
        "fill applied twice",
    )?;
    coordinator.reconcile(&venue)?;
    let amend = Command::Amend {
        client: placed.client,
        quantity: 400,
    };
    coordinator.submit(amend, &mut venue, Reply::Answer)?;
    let cancel = Command::Cancel {
        client: placed.client,
        emergency: false,
    };
    coordinator.submit(cancel, &mut venue, Reply::Lose)?;
    ensure(
        coordinator.state().risk.state().orders().retained() == 1,
        "unknown cancel released order",
    )?;
    coordinator.private_fact(Fact::Canceled {
        client: placed.client,
        request: None,
        cumulative: 100,
    })?;
    coordinator.reconcile(&venue)?;
    writeln!(
        text,
        "partial fill applied once; fake amendment; unknown cancel settled by terminal fact"
    )
    .unwrap();

    coordinator.submit(
        Command::Place {
            direction: Direction::Ask,
            quantity: 200,
        },
        &mut venue,
        Reply::Reject,
    )?;
    let unknown = coordinator.submit(place, &mut venue, Reply::Lose)?;
    ensure(
        coordinator.state().risk.state().orders().retained() == 1,
        "unknown placement released",
    )?;
    coordinator.record(
        Entry::Private {
            session: nz(1),
            connected: false,
        },
        Lane::Control,
    )?;
    coordinator.record(
        Entry::Private {
            session: nz(2),
            connected: true,
        },
        Lane::Control,
    )?;
    coordinator.private_fact(Fact::Acknowledged {
        client: unknown.client,
        oid: venue.orders[0].oid,
    })?;
    coordinator.qualify(&venue, nz(2))?;
    writeln!(
        text,
        "explicit rejection and lost placement response; newer session reconciled"
    )
    .unwrap();

    coordinator.submit(
        Command::CancelForReplacement {
            client: unknown.client,
        },
        &mut venue,
        Reply::Answer,
    )?;
    let replacement = coordinator.submit(
        Command::Replace {
            prior: unknown.client,
            direction: Direction::Bid,
            quantity: 200,
        },
        &mut venue,
        Reply::Answer,
    )?;
    let funding = Cash { id: 1, amount: -17 };
    venue.fundings.push(funding);
    coordinator.private_fact(Fact::Funding { funding })?;
    coordinator.restate(&venue)?;
    coordinator.record(Entry::Halt, Lane::Control)?;
    coordinator.submit(
        Command::Cancel {
            client: replacement.client,
            emergency: true,
        },
        &mut venue,
        Reply::Answer,
    )?;
    let last_nonce = coordinator.state().nonce;
    ensure(
        coordinator.shutdown(&mut venue, Instant::now() + Duration::from_secs(5))?
            == ShutdownDisposition::Settled,
        "shutdown retained unresolved exposure",
    )?;

    let recovered = Coordinator::recover(path)?;
    let snapshot = recovered.runtime.risk.snapshot(recovered.runtime.at);
    ensure(
        snapshot.reasons.contains(RiskReason::ManualHalt),
        "halt lost across restart",
    )?;
    ensure(
        recovered.runtime.nonce == last_nonce,
        "nonce high-water lost",
    )?;
    ensure(
        recovered
            .runtime
            .risk
            .state()
            .orders()
            .id_sequence()
            .has_issued(ClientOrderId::from_u128(replacement.client)),
        "client identity lost",
    )?;
    ensure(
        recovered.runtime.risk.state().position().quantity().atoms() == 100,
        "replay position mismatch",
    )?;
    ensure(
        recovered.runtime.risk.state().position().funding().atoms() == -17
            && recovered.runtime.risk.state().last_restatement().is_some(),
        "durable funding or restatement missing",
    )?;
    ensure(
        recovered.runtime.risk.state().orders().retained() == 0,
        "emergency cancel not terminal",
    )?;
    recovered
        .runtime
        .risk
        .verify_replay()
        .map_err(|_| Error::Check("risk replay mismatch"))?;
    ensure(
        matches!(
            TestnetSigning::validate("https://api.hyperliquid.xyz/exchange", "a"),
            Err(ExchangeError::Environment)
        ),
        "Mainnet accepted",
    )?;
    writeln!(
        text,
        "sequential replacement; emergency cancellation; sticky halt recovered"
    )
    .unwrap();
    writeln!(text, "nonce and client identity retained; Mainnet refused").unwrap();
    Ok(())
}

pub fn run_execution_scenario(path: &Path) -> ScenarioReport {
    let mut text = String::from("Lot 08 durable offline execution scenario\n");
    let passed = match scenario(path, &mut text) {
        Ok(()) => true,
        Err(error) => {
            writeln!(text, "FAILED {error}").unwrap();
            false
        }
    };
    ScenarioReport { text, passed }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::{self, File};
    use std::io::Write;
    use std::path::PathBuf;
    use std::process::{Command as Process, Stdio};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Instant;

    static PATH_ID: AtomicU64 = AtomicU64::new(0);

    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "mm-exec-test-{}-{}",
                std::process::id(),
                PATH_ID.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            for name in ["executions.wal", "external.json", "ready"] {
                let _ = fs::remove_file(self.0.join(name));
            }
            let _ = fs::remove_dir(&self.0);
        }
    }

    fn boot(journal: &Path) -> (Coordinator, FakeVenue) {
        let venue = FakeVenue::default();
        let mut coordinator = Coordinator::new(journal).unwrap();
        coordinator.runtime.at = MonotonicNanos::new(SECOND);
        coordinator
            .record(Entry::Book { generation: nz(1) }, Lane::Ordinary)
            .unwrap();
        coordinator.qualify(&venue, nz(1)).unwrap();
        (coordinator, venue)
    }

    const PLACE: Command = Command::Place {
        direction: Direction::Bid,
        quantity: 300,
    };

    fn persist_external(path: &Path, venue: &FakeVenue) {
        let mut file = File::create(path).unwrap();
        file.write_all(&serde_json::to_vec(&venue.orders).unwrap())
            .unwrap();
        file.sync_all().unwrap();
    }

    #[test]
    #[ignore = "spawned and terminated by the process crash test"]
    fn checkpoint_worker() {
        let root = PathBuf::from(std::env::var_os("MM_LOT08_TEST_PATH").unwrap());
        let checkpoint = std::env::var("MM_LOT08_TEST_CUT").unwrap();
        let (mut coordinator, mut venue) = boot(&root.join("executions.wal"));
        let stage: u8 = checkpoint.parse().unwrap();
        if stage >= 8 {
            match stage {
                8 => {
                    let pending = coordinator.begin_intent(PLACE, WALL).unwrap();
                    let _undelivered = pending.pending.wait().unwrap();
                }
                9 => {
                    let intent = coordinator.prepare(PLACE, WALL).unwrap();
                    let marker = coordinator.begin_handoff(intent).unwrap();
                    let _undelivered = marker.pending.wait().unwrap();
                }
                10 | 11 => {
                    let placed = coordinator
                        .submit(PLACE, &mut venue, Reply::Answer)
                        .unwrap();
                    venue.fill(placed.client, 70).unwrap();
                    persist_external(&root.join("external.json"), &venue);
                    let start = coordinator.prepare_restatement(&venue).unwrap();
                    if stage == 11 {
                        let event = Event {
                            ns: coordinator.runtime.at.get(),
                            entry: Entry::RestatementCommit { start },
                        };
                        let _ = coordinator.append(&event, Lane::Control).unwrap();
                    }
                }
                _ => panic!("unknown process crash cut"),
            }
        } else if stage >= 1 {
            let commit = coordinator.prepare(PLACE, WALL).unwrap();
            if stage >= 2 {
                let (sequence, handoff) = coordinator.handoff(commit).unwrap();
                if stage >= 3 {
                    let (_, intent) = coordinator.runtime.cut(sequence).unwrap();
                    let fact = venue.apply(handoff, intent, Reply::Answer).unwrap();
                    persist_external(&root.join("external.json"), &venue);
                    if stage >= 4 {
                        coordinator.record_response(sequence, fact).unwrap();
                    }
                    if stage >= 5 {
                        let trade = venue.fill(intent.client, 70).unwrap();
                        coordinator.private_fact(Fact::Fill { trade }).unwrap();
                        persist_external(&root.join("external.json"), &venue);
                    }
                    if stage >= 6 {
                        coordinator.record(Entry::Halt, Lane::Control).unwrap();
                    }
                    if stage >= 7 {
                        coordinator.record(Entry::Shutdown, Lane::Control).unwrap();
                    }
                }
            }
        }
        File::create(root.join("ready")).unwrap();
        loop {
            std::thread::park();
        }
    }

    #[test]
    fn forced_process_termination_preserves_the_handoff_cut() {
        for stage in 0..=7 {
            let scratch = Scratch::new();
            let mut child = Process::new(std::env::current_exe().unwrap())
                .args([
                    "--ignored",
                    "--exact",
                    "execution_runtime::execution_scenario::tests::checkpoint_worker",
                ])
                .env("MM_LOT08_TEST_PATH", &scratch.0)
                .env("MM_LOT08_TEST_CUT", stage.to_string())
                .stdin(Stdio::null())
                .spawn()
                .unwrap();
            let start = Instant::now();
            while !scratch.0.join("ready").exists() {
                if let Some(status) = child.try_wait().unwrap() {
                    panic!("worker {stage} exited before checkpoint: {status}");
                }
                if start.elapsed() >= Duration::from_secs(10) {
                    let _ = child.kill();
                    let _ = child.wait();
                    panic!("worker {stage} never reached checkpoint");
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            let journal_path = scratch.0.join("executions.wal");
            let error = Journal::reopen(&journal_path, identity(), LIMITS, |_| Ok(())).err();
            assert!(
                matches!(error, Some(JournalError::Lock(_))),
                "stage {stage}: {error:?}"
            );
            child.kill().unwrap();
            assert!(!child.wait().unwrap().success());
            let mut recovered = Coordinator::recover(&journal_path).unwrap();
            let external = fs::read(scratch.0.join("external.json")).unwrap_or_default();
            let expected: Vec<Open> = if external.is_empty() {
                Vec::new()
            } else {
                serde_json::from_slice(&external).unwrap()
            };
            assert_eq!(expected.len(), usize::from(stage >= 3), "stage {stage}");
            let snapshot = recovered.runtime.risk.snapshot(recovered.runtime.at);
            let trade = recovered.runtime.risk.state();
            assert_eq!(
                trade.orders().uncertain_orders(),
                usize::from((2..=3).contains(&stage))
            );
            assert_eq!(trade.orders().retained(), usize::from(stage >= 2));
            assert_eq!(
                trade.position().quantity().atoms(),
                if stage >= 5 { 70 } else { 0 }
            );
            assert_eq!(
                snapshot.reasons.contains(RiskReason::ManualHalt),
                stage >= 6
            );
            assert_eq!(recovered.runtime.nonce, (stage >= 1).then_some(WALL));
            let next_client = trade.orders().id_sequence().peek().unwrap();
            if let Some(known) = expected.first() {
                assert!(next_client.as_u128() > known.client);
            }
            assert!(!recovered.runtime.activation);
            assert!(recovered.prepare(PLACE, WALL).is_err());
            recovered.runtime.risk.verify_replay().unwrap();
            drop(recovered);
            let second_recovery = Coordinator::recover(&journal_path).unwrap();
            assert_eq!(
                second_recovery
                    .runtime
                    .risk
                    .state()
                    .position()
                    .quantity()
                    .atoms(),
                if stage >= 5 { 70 } else { 0 }
            );
            assert_eq!(
                fs::read(scratch.0.join("external.json")).unwrap_or_default(),
                external
            );
            println!(
                "checkpoint={stage} retained={} uncertain={} external={} sticky_halt={}",
                usize::from(stage >= 2),
                usize::from((2..=3).contains(&stage)),
                expected.len(),
                stage >= 6
            );
        }
    }

    #[test]
    fn forced_process_termination_at_new_durable_boundaries() {
        for stage in 8..=11 {
            let scratch = Scratch::new();
            let mut child = Process::new(std::env::current_exe().unwrap())
                .args([
                    "--ignored",
                    "--exact",
                    "execution_runtime::execution_scenario::tests::checkpoint_worker",
                ])
                .env("MM_LOT08_TEST_PATH", &scratch.0)
                .env("MM_LOT08_TEST_CUT", stage.to_string())
                .stdin(Stdio::null())
                .spawn()
                .unwrap();
            let start = Instant::now();
            while !scratch.0.join("ready").exists() {
                assert!(
                    child.try_wait().unwrap().is_none(),
                    "worker exited before new cut {stage}"
                );
                if start.elapsed() >= Duration::from_secs(10) {
                    let _ = child.kill();
                    let _ = child.wait();
                    panic!("worker never reached new cut {stage}");
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            child.kill().unwrap();
            assert!(!child.wait().unwrap().success());
            let journal = scratch.0.join("executions.wal");
            let recovered = Coordinator::recover(&journal).unwrap();
            let trade = recovered.runtime.risk.state();
            let external: Vec<Open> = fs::read(scratch.0.join("external.json"))
                .ok()
                .map_or_else(Vec::new, |data| serde_json::from_slice(&data).unwrap());
            let quantity = match stage {
                8 => 0,
                11 => 230,
                _ => 300,
            };
            assert_eq!(trade.orders().uncertain_orders(), usize::from(stage == 9));
            assert_eq!(trade.orders().retained(), usize::from(stage >= 9));
            assert_eq!(
                trade.position().quantity().atoms(),
                if stage == 11 { 70 } else { 0 }
            );
            assert_eq!(
                trade.restatement_counters().committed,
                u64::from(stage == 11)
            );
            assert_eq!(recovered.runtime.nonce, Some(WALL));
            assert!(!recovered.runtime.activation);
            assert_eq!(external.len(), usize::from(stage >= 10));
            let reserved = recovered.runtime.risk.reservations().buy;
            assert_eq!(reserved.quantity.atoms(), quantity);
            println!(
                "durable_cut={stage} quantity={} notional={} position={} external={} uncertain={}",
                quantity,
                reserved.notional_atoms.low,
                trade.position().quantity().atoms(),
                external.len(),
                trade.orders().uncertain_orders()
            );
        }
    }

    #[test]
    fn expired_prepared_intent_cannot_reach_the_fake_venue() {
        let scratch = Scratch::new();
        let (mut coordinator, _) = boot(&scratch.0.join("executions.wal"));
        let commit = coordinator.prepare(PLACE, WALL).unwrap();
        coordinator.runtime.at = MonotonicNanos::new(SECOND * 2);
        assert!(matches!(
            coordinator.handoff(commit),
            Err(Error::Risk(mm_engine::risk::Rejection::Expired))
        ));
        let client = coordinator.runtime.prepared.as_ref().unwrap().1.client;
        drop(coordinator);
        let recovered = Coordinator::recover(&scratch.0.join("executions.wal")).unwrap();
        assert_eq!(recovered.runtime.risk.state().orders().retained(), 0);
        let next = recovered
            .runtime
            .risk
            .state()
            .orders()
            .id_sequence()
            .peek()
            .unwrap();
        assert!(next.as_u128() > client);
    }

    #[test]
    fn a_receipt_from_another_journal_cannot_authorize_handoff() {
        let first = Scratch::new();
        let second = Scratch::new();
        let (mut owner, _) = boot(&first.0.join("executions.wal"));
        let (mut foreign, _) = boot(&second.0.join("executions.wal"));
        let valid = owner.prepare(PLACE, WALL).unwrap();
        let wrong = foreign.prepare(PLACE, WALL).unwrap();
        assert_eq!(valid.sequence(), wrong.sequence());
        assert!(matches!(owner.handoff(wrong), Err(Error::State(_))));
        assert!(owner.runtime.inflight.iter().all(Option::is_none));
        let (_, handoff) = owner.handoff(valid).unwrap();
        assert_eq!(
            handoff.approval.client_id().session_bits(),
            identity().session.get()
        );
    }

    #[test]
    fn durable_marker_does_not_authorize_after_market_revocation() {
        let scratch = Scratch::new();
        let journal = scratch.0.join("executions.wal");
        let (mut owner, venue) = boot(&journal);
        let commit = owner.prepare(PLACE, WALL).unwrap();
        let PendingHandoff {
            intent_sequence,
            lane,
            record,
            pending,
            signed,
        } = owner.begin_handoff(commit).unwrap();
        let receipt = pending.wait().unwrap();
        owner.record(Entry::RevokeMarket, Lane::Control).unwrap();
        assert!(matches!(
            owner.finish_handoff(intent_sequence, lane, &record, receipt, signed),
            Err(Error::Risk(mm_engine::risk::Rejection::Generation))
        ));
        assert!(venue.orders.is_empty());
        assert_eq!(owner.runtime.risk.state().orders().retained(), 1);
        drop(owner);
        let recovered = Coordinator::recover(&journal).unwrap();
        assert_eq!(
            recovered.runtime.risk.state().orders().uncertain_orders(),
            1
        );
        assert!(!recovered.runtime.activation);
    }

    #[test]
    fn substituted_signed_action_cannot_use_the_marker() {
        let scratch = Scratch::new();
        let journal = scratch.0.join("executions.wal");
        let (mut owner, venue) = boot(&journal);
        let commit = owner.prepare(PLACE, WALL).unwrap();
        let PendingHandoff {
            intent_sequence,
            lane,
            record,
            pending,
            signed,
        } = owner.begin_handoff(commit).unwrap();
        let (action, _, evidence) = signed.unwrap();
        let other_action = owner
            .runtime
            .actions
            .place(
                instrument(),
                ClientOrderId::from_u128((8u128 << 64) | 2),
                OrderParams {
                    side: Side::Sell,
                    price: price(MID + 5 * Price::SCALE),
                    quantity: Quantity::from_atoms(300),
                },
                true,
            )
            .unwrap();
        let other = owner
            .signer
            .sign(
                TestnetSigning::testnet(),
                &other_action,
                WALL,
                evidence.expires_after,
            )
            .unwrap();
        assert!(matches!(
            owner.finish_handoff(
                intent_sequence,
                lane,
                &record,
                pending.wait().unwrap(),
                Some((action, other, evidence))
            ),
            Err(Error::State("signed action differs from durable marker"))
        ));
        assert!(venue.orders.is_empty());
        assert!(owner.runtime.inflight.iter().all(Option::is_none));
    }

    #[test]
    fn another_signer_cannot_use_the_same_action_digest() {
        let scratch = Scratch::new();
        let (mut owner, _) = boot(&scratch.0.join("executions.wal"));
        let commit = owner.prepare(PLACE, WALL).unwrap();
        let PendingHandoff {
            intent_sequence,
            lane,
            record,
            pending,
            signed,
        } = owner.begin_handoff(commit).unwrap();
        let (action, _, evidence) = signed.unwrap();
        let account = WalletAddress::parse("0x0101010101010101010101010101010101010101").unwrap();
        let second = WalletAddress::parse("0x2b5ad5c4795c026514f8317c7a215e218dccd6cf").unwrap();
        let signer =
            TestnetSigner::read_from(format!("{:064x}", 2).as_bytes(), account, second).unwrap();
        let substitute = signer
            .sign(
                TestnetSigning::testnet(),
                &action,
                WALL,
                evidence.expires_after,
            )
            .unwrap();
        assert_eq!(substitute.digest(), evidence.digest);
        assert!(matches!(
            owner.finish_handoff(
                intent_sequence,
                lane,
                &record,
                pending.wait().unwrap(),
                Some((action, substitute, evidence))
            ),
            Err(Error::State("signed action differs from durable marker"))
        ));
    }

    #[test]
    fn matching_marker_cannot_authorize_different_order_terms() {
        let scratch = Scratch::new();
        let (mut owner, _) = boot(&scratch.0.join("executions.wal"));
        let commit = owner.prepare(PLACE, WALL).unwrap();
        let intent_sequence = commit.sequence();
        let (_, intent, _) = owner.runtime.prepared.as_ref().unwrap();
        let different = owner
            .runtime
            .actions
            .place(
                instrument(),
                ClientOrderId::from_u128(intent.client),
                OrderParams {
                    side: Side::Sell,
                    price: price(MID + 5 * Price::SCALE),
                    quantity: Quantity::from_atoms(300),
                },
                false,
            )
            .unwrap();
        let expires_after = WALL + SIGNING_LIFETIME_MS;
        let signed = owner
            .signer
            .sign(TestnetSigning::testnet(), &different, WALL, expires_after)
            .unwrap();
        let signing = SigningEvidence {
            signer: owner.signer.address().bytes(),
            digest: signed.digest(),
            expires_after,
        };
        let event = Event {
            ns: owner.runtime.at.get(),
            entry: Entry::SignedHandoff {
                intent_sequence,
                signing,
            },
        };
        let record = encode(&event).unwrap();
        let receipt = owner.append(&event, Lane::Ordinary).unwrap();
        assert!(matches!(
            owner.finish_handoff(
                intent_sequence,
                Lane::Ordinary,
                &record,
                receipt,
                Some((different, signed, signing))
            ),
            Err(Error::State("signed action differs from durable marker"))
        ));
        assert!(owner.runtime.inflight.iter().all(Option::is_none));
    }

    #[test]
    fn restatement_is_replayed_only_after_its_commit_record() {
        for committed in [false, true] {
            let scratch = Scratch::new();
            let journal = scratch.0.join("executions.wal");
            let (mut owner, mut venue) = boot(&journal);
            let placed = owner.submit(PLACE, &mut venue, Reply::Answer).unwrap();
            let missing = venue.fill(placed.client, 70).unwrap();
            // The external venue retains the fact. The first owner never applies it.
            let start = owner.prepare_restatement(&venue).unwrap();
            if committed {
                let event = Event {
                    ns: owner.runtime.at.get(),
                    entry: Entry::RestatementCommit { start },
                };
                let _ = owner.append(&event, Lane::Control).unwrap();
            }
            assert_eq!(owner.runtime.risk.state().position().quantity().atoms(), 0);
            drop(owner);
            for attempt in 0..2 {
                let recovered = Coordinator::recover(&journal).unwrap();
                let trade = recovered.runtime.risk.state();
                assert_eq!(
                    trade.position().quantity().atoms(),
                    if committed { 70 } else { 0 }
                );
                assert_eq!(trade.restatement_counters().committed, u64::from(committed));
                assert_eq!(trade.last_restatement().is_some(), committed);
                assert!(recovered.runtime.restatement.is_none());
                assert!(!recovered.runtime.activation);
                assert_eq!(venue.trades[0], missing);
                println!(
                    "restatement committed={committed} reopen={attempt} position={}",
                    trade.position().quantity().atoms()
                );
            }
        }
    }

    #[test]
    fn shutdown_cancels_when_time_remains_and_reports_unresolved_at_deadline() {
        for cancel in [false, true] {
            let scratch = Scratch::new();
            let journal = scratch.0.join("executions.wal");
            let (mut owner, mut venue) = boot(&journal);
            owner.submit(PLACE, &mut venue, Reply::Answer).unwrap();
            let deadline = Instant::now()
                + if cancel {
                    Duration::from_secs(5)
                } else {
                    Duration::ZERO
                };
            let disposition = owner.shutdown(&mut venue, deadline).unwrap();
            assert_eq!(
                disposition,
                if cancel {
                    ShutdownDisposition::Settled
                } else {
                    ShutdownDisposition::Unresolved
                }
            );
            let recovered = Coordinator::recover(&journal).unwrap();
            assert_eq!(venue.orders.len(), usize::from(!cancel));
            assert_eq!(
                recovered.runtime.risk.state().orders().retained(),
                venue.orders.len()
            );
            assert!(!recovered.runtime.activation);
        }
    }

    #[test]
    fn execution_scenario_matches_transcript() {
        let scratch = Scratch::new();
        let result = run_execution_scenario(&scratch.0.join("executions.wal"));
        assert!(result.passed, "{}", result.text);
        assert_eq!(
            result.text,
            include_str!("../tests/fixtures/execution-scenario.txt")
        );
    }
}
