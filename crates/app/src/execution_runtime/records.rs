use super::*;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Origin {
    sequence: NonZeroU64,
    received: u64,
    created: u64,
    until: u64,
}

impl Origin {
    pub(super) fn from_origin(origin: QuoteOrigin) -> Self {
        Self {
            sequence: origin.sequence,
            received: origin.received_at.get(),
            created: origin.created_at.get(),
            until: origin.valid_until.get(),
        }
    }

    pub(super) fn into_origin(self) -> QuoteOrigin {
        QuoteOrigin {
            sequence: self.sequence,
            received_at: MonotonicNanos::new(self.received),
            created_at: MonotonicNanos::new(self.created),
            valid_until: MonotonicNanos::new(self.until),
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum ExactOperation {
    Place {
        generation: NonZeroU64,
        prior: Option<u128>,
        direction: Direction,
        price: u64,
        quantity: u64,
    },
    Amend {
        generation: NonZeroU64,
        client: u128,
        price: u64,
        quantity: u64,
    },
    Cancel {
        client: u128,
        emergency: bool,
    },
    CancelForReplacement {
        client: u128,
    },
}

impl ExactOperation {
    pub(super) fn from_operation(operation: Operation) -> Self {
        let place = |generation, prior: Option<ClientOrderId>, params: OrderParams| Self::Place {
            generation,
            prior: prior.map(ClientOrderId::as_u128),
            direction: direction(params.side),
            price: params.price.atoms(),
            quantity: params.quantity.atoms(),
        };
        match operation {
            Operation::Place { generation, params } => place(generation, None, params),
            Operation::PlaceAfterCancellation {
                generation,
                prior,
                params,
            } => place(generation, Some(prior), params),
            Operation::Amend {
                generation,
                client_id,
                price,
                quantity,
            } => Self::Amend {
                generation,
                client: client_id.as_u128(),
                price: price.atoms(),
                quantity: quantity.atoms(),
            },
            Operation::Cancel { client_id } => Self::Cancel {
                client: client_id.as_u128(),
                emergency: false,
            },
            Operation::EmergencyCancel { client_id } => Self::Cancel {
                client: client_id.as_u128(),
                emergency: true,
            },
            Operation::CancelForReplacement { client_id } => Self::CancelForReplacement {
                client: client_id.as_u128(),
            },
        }
    }

    pub(super) fn into_operation(self) -> Result<Operation, Error> {
        let client_id = ClientOrderId::from_u128;
        Ok(match self {
            Self::Place {
                generation,
                prior,
                direction,
                price,
                quantity,
            } => {
                let params = OrderParams {
                    side: direction.side(),
                    price: read_price(price)?,
                    quantity: Quantity::from_atoms(quantity),
                };
                match prior {
                    Some(prior) => Operation::PlaceAfterCancellation {
                        generation,
                        prior: client_id(prior),
                        params,
                    },
                    None => Operation::Place { generation, params },
                }
            }
            Self::Amend {
                generation,
                client,
                price,
                quantity,
            } => Operation::Amend {
                generation,
                client_id: client_id(client),
                price: read_price(price)?,
                quantity: Quantity::from_atoms(quantity),
            },
            Self::Cancel {
                client,
                emergency: false,
            } => Operation::Cancel {
                client_id: client_id(client),
            },
            Self::Cancel {
                client,
                emergency: true,
            } => Operation::EmergencyCancel {
                client_id: client_id(client),
            },
            Self::CancelForReplacement { client } => Operation::CancelForReplacement {
                client_id: client_id(client),
            },
        })
    }
}

pub(super) fn direction(side: Side) -> Direction {
    match side {
        Side::Buy => Direction::Bid,
        Side::Sell => Direction::Ask,
    }
}

pub(super) fn read_price(atoms: u64) -> Result<Price, Error> {
    Price::from_atoms(atoms).ok_or(Error::State("invalid durable price"))
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct MarketRecord {
    instrument: u32,
    exchange_ms: u64,
    generation: NonZeroU64,
    sequence: NonZeroU64,
    received_ns: u64,
    bids: Vec<(u64, u64, u32)>,
    asks: Vec<(u64, u64, u32)>,
}

impl MarketRecord {
    pub(super) fn from_observation(value: &MarketDataUpdate) -> Self {
        let levels = |levels: &[BookLevel]| {
            levels
                .iter()
                .map(|level| {
                    (
                        level.price.atoms(),
                        level.quantity.atoms(),
                        level.order_count,
                    )
                })
                .collect()
        };
        Self {
            instrument: value.snapshot.instrument().get(),
            exchange_ms: value.snapshot.exchange_time().get(),
            generation: value.generation,
            sequence: value.sequence,
            received_ns: value.received_at.get(),
            bids: levels(value.snapshot.bids()),
            asks: levels(value.snapshot.asks()),
        }
    }

    pub(super) fn observation(self) -> Result<MarketDataUpdate, Error> {
        let levels = |stored: Vec<(u64, u64, u32)>| -> Result<Vec<_>, Error> {
            stored
                .into_iter()
                .map(|(price, quantity, order_count)| {
                    Ok(BookLevel {
                        price: read_price(price)?,
                        quantity: Quantity::from_atoms(quantity),
                        order_count,
                    })
                })
                .collect()
        };
        let snapshot = ValidatedBookSnapshot::from_slices(
            InstrumentId::new(self.instrument).ok_or(Error::State("invalid durable instrument"))?,
            UnixMillis::new(self.exchange_ms),
            &levels(self.bids)?,
            &levels(self.asks)?,
        )
        .map_err(|_| Error::State("invalid durable book"))?;
        Ok(MarketDataUpdate {
            snapshot,
            generation: self.generation,
            sequence: self.sequence,
            received_at: MonotonicNanos::new(self.received_ns),
        })
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Provenance {
    InternallyValidated,
    SimulatedVenue,
    VenueObserved,
}

impl Provenance {
    pub(super) fn encode(value: HistoryProvenance) -> Result<Self, Error> {
        match value {
            HistoryProvenance::InternallyValidated => Ok(Self::InternallyValidated),
            HistoryProvenance::SimulatedVenue => Ok(Self::SimulatedVenue),
            HistoryProvenance::VenueObserved => Ok(Self::VenueObserved),
            HistoryProvenance::ExternallyAuthenticated(_) => Err(Error::State(
                "external evidence requires venue qualification",
            )),
        }
    }

    pub(super) fn decode(self) -> HistoryProvenance {
        match self {
            Self::InternallyValidated => HistoryProvenance::InternallyValidated,
            Self::SimulatedVenue => HistoryProvenance::SimulatedVenue,
            Self::VenueObserved => HistoryProvenance::VenueObserved,
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct AccountRecord {
    session: NonZeroU64,
    observed_ns: u64,
    provenance: Provenance,
    valid: bool,
    equity: i128,
    available_collateral: i128,
    margin_used: i128,
    mark: Option<u64>,
}

impl AccountRecord {
    pub(super) fn from_observation(value: AccountObservation) -> Result<Self, Error> {
        Ok(Self {
            session: value.session,
            observed_ns: value.observed_at.get(),
            provenance: Provenance::encode(value.provenance)?,
            valid: value.valid,
            equity: value.equity.atoms(),
            available_collateral: value.available_collateral.atoms(),
            margin_used: value.margin_used.atoms(),
            mark: value.mark.map(Price::atoms),
        })
    }

    pub(super) fn observation(self) -> Result<AccountObservation, Error> {
        let amount =
            |value| Notional::from_atoms(value).ok_or(Error::State("invalid durable notional"));
        Ok(AccountObservation {
            session: self.session,
            observed_at: MonotonicNanos::new(self.observed_ns),
            provenance: self.provenance.decode(),
            valid: self.valid,
            equity: Pnl::from_atoms(self.equity),
            available_collateral: amount(self.available_collateral)?,
            margin_used: amount(self.margin_used)?,
            mark: self.mark.map(read_price).transpose()?,
        })
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Status {
    Open,
    Filled,
    Canceled,
    Rejected,
}

impl Status {
    pub(super) fn encode(value: ReportedStatus) -> Self {
        match value {
            ReportedStatus::Open => Self::Open,
            ReportedStatus::Filled => Self::Filled,
            ReportedStatus::Canceled => Self::Canceled,
            ReportedStatus::Rejected => Self::Rejected,
        }
    }

    pub(super) fn decode(self) -> ReportedStatus {
        match self {
            Self::Open => ReportedStatus::Open,
            Self::Filled => ReportedStatus::Filled,
            Self::Canceled => ReportedStatus::Canceled,
            Self::Rejected => ReportedStatus::Rejected,
        }
    }
}

fn currency(value: u32) -> Result<CurrencyId, Error> {
    CurrencyId::new(value).ok_or(Error::State("invalid durable currency"))
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct FillRecord {
    execution: u128,
    client: Option<u128>,
    oid: Option<u64>,
    side: Direction,
    price: u64,
    quantity: u64,
    fee: i128,
    currency: u32,
}

impl FillRecord {
    pub(super) fn from_fill(value: Fill) -> Self {
        Self {
            execution: value.execution_id.get(),
            client: value.order.client_id.map(ClientOrderId::as_u128),
            oid: value.order.exchange_id.map(ExchangeOrderId::get),
            side: direction(value.side),
            price: value.price.atoms(),
            quantity: value.quantity.atoms(),
            fee: value.fee.atoms(),
            currency: value.fee_currency.get(),
        }
    }

    pub(super) fn fill(self) -> Result<Fill, Error> {
        Ok(Fill {
            execution_id: ExecutionId::new(self.execution),
            order: OrderRef {
                client_id: self.client.map(ClientOrderId::from_u128),
                exchange_id: self.oid.map(ExchangeOrderId::new),
            },
            side: self.side.side(),
            price: read_price(self.price)?,
            quantity: Quantity::from_atoms(self.quantity),
            fee: Fee::from_atoms(self.fee),
            fee_currency: currency(self.currency)?,
        })
    }

    fn from_history(value: HistoryExecution) -> Self {
        Self::from_fill(Fill {
            execution_id: value.execution_id,
            order: OrderRef::client(value.client_id),
            side: value.side,
            price: value.price,
            quantity: value.quantity,
            fee: value.fee,
            fee_currency: value.fee_currency,
        })
    }

    fn history(self) -> Result<HistoryExecution, Error> {
        let fill = self.fill()?;
        Ok(HistoryExecution {
            execution_id: fill.execution_id,
            client_id: fill
                .order
                .client_id
                .ok_or(Error::State("missing history client ID"))?,
            side: fill.side,
            price: fill.price,
            quantity: fill.quantity,
            fee: fill.fee,
            fee_currency: fill.fee_currency,
        })
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct FundingRecord {
    id: u64,
    amount: i128,
    currency: u32,
}

impl FundingRecord {
    pub(super) fn encode(value: FundingEvent) -> Self {
        Self {
            id: value.id.get(),
            amount: value.amount.atoms(),
            currency: value.currency.get(),
        }
    }

    pub(super) fn event(self) -> Result<FundingEvent, Error> {
        Ok(FundingEvent {
            id: FundingId::new(self.id),
            amount: Funding::from_atoms(self.amount),
            currency: currency(self.currency)?,
        })
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct OrderRecord {
    client: u128,
    oid: u64,
    side: Direction,
    price: u64,
    quantity: u64,
    filled: u64,
    remaining: Option<u64>,
    status: Status,
}

impl OrderRecord {
    fn encode(value: ReportedOrder) -> Self {
        Self {
            client: value.client_id.as_u128(),
            oid: value.exchange_id.get(),
            side: direction(value.side),
            price: value.price.atoms(),
            quantity: value.quantity.atoms(),
            filled: value.cumulative_filled.atoms(),
            remaining: value.remaining.map(Quantity::atoms),
            status: Status::encode(value.status),
        }
    }

    fn decode(self) -> Result<ReportedOrder, Error> {
        Ok(ReportedOrder {
            client_id: ClientOrderId::from_u128(self.client),
            exchange_id: ExchangeOrderId::new(self.oid),
            side: self.side.side(),
            price: read_price(self.price)?,
            quantity: Quantity::from_atoms(self.quantity),
            cumulative_filled: Quantity::from_atoms(self.filled),
            remaining: self.remaining.map(Quantity::from_atoms),
            status: self.status.decode(),
        })
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct HistoryRecord {
    executions: Vec<FillRecord>,
    funding: Vec<FundingRecord>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ReconcileRecord {
    venue_sequence: u64,
    provenance: Provenance,
    position: i128,
    orders: Vec<OrderRecord>,
    history: Option<HistoryRecord>,
}

impl ReconcileRecord {
    pub(super) fn encode(value: ReconciliationEvidence) -> Result<Self, Error> {
        Ok(Self {
            venue_sequence: value.venue_sequence,
            provenance: Provenance::encode(value.provenance)?,
            position: value.position.atoms(),
            orders: value
                .open_orders
                .into_iter()
                .map(OrderRecord::encode)
                .collect(),
            history: value.history.map(|history| HistoryRecord {
                executions: history
                    .executions
                    .into_iter()
                    .map(FillRecord::from_history)
                    .collect(),
                funding: history
                    .fundings
                    .into_iter()
                    .map(FundingRecord::encode)
                    .collect(),
            }),
        })
    }

    pub(super) fn decode(self) -> Result<ReconciliationEvidence, Error> {
        Ok(ReconciliationEvidence {
            venue_sequence: self.venue_sequence,
            provenance: self.provenance.decode(),
            position: SignedQuantity::from_atoms(self.position),
            open_orders: self
                .orders
                .into_iter()
                .map(OrderRecord::decode)
                .collect::<Result<_, _>>()?,
            history: self
                .history
                .map(|history| {
                    Ok::<_, Error>(AccountHistory {
                        executions: history
                            .executions
                            .into_iter()
                            .map(FillRecord::history)
                            .collect::<Result<_, _>>()?,
                        fundings: history
                            .funding
                            .into_iter()
                            .map(FundingRecord::event)
                            .collect::<Result<_, _>>()?,
                    })
                })
                .transpose()?,
        })
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RestateRecord {
    recovery_id: u64,
    venue_sequence: u64,
    session: u64,
    instrument: u32,
    currency: u32,
    provenance: Provenance,
    position: i128,
    orders: Vec<OrderRecord>,
    opening_position: i128,
    declared_executions: u64,
    declared_fundings: u64,
    executions: Vec<(u64, FillRecord)>,
    funding: Vec<FundingRecord>,
}

impl RestateRecord {
    pub(super) fn encode(value: RestatementEvidence) -> Result<Self, Error> {
        Ok(Self {
            recovery_id: value.boundary.recovery.get(),
            venue_sequence: value.boundary.venue_sequence,
            session: value.session.get(),
            instrument: value.instrument.get(),
            currency: value.currency.get(),
            provenance: Provenance::encode(value.provenance)?,
            position: value.position.atoms(),
            orders: value
                .open_orders
                .into_iter()
                .map(OrderRecord::encode)
                .collect(),
            opening_position: value.history.opening_position.atoms(),
            declared_executions: value.history.declared_executions,
            declared_fundings: value.history.declared_fundings,
            executions: value
                .history
                .executions
                .into_iter()
                .map(|event| (event.sequence, FillRecord::from_history(event.execution)))
                .collect(),
            funding: value
                .history
                .fundings
                .into_iter()
                .map(FundingRecord::encode)
                .collect(),
        })
    }

    pub(super) fn decode(self) -> Result<RestatementEvidence, Error> {
        Ok(RestatementEvidence {
            boundary: EvidenceBoundary {
                recovery: RecoveryId::new(self.recovery_id),
                venue_sequence: self.venue_sequence,
            },
            session: SessionId::new(self.session)
                .ok_or(Error::State("invalid durable trading session"))?,
            instrument: InstrumentId::new(self.instrument)
                .ok_or(Error::State("invalid durable instrument"))?,
            currency: currency(self.currency)?,
            provenance: self.provenance.decode(),
            position: SignedQuantity::from_atoms(self.position),
            open_orders: self
                .orders
                .into_iter()
                .map(OrderRecord::decode)
                .collect::<Result<_, _>>()?,
            history: RestatementHistory {
                opening_position: SignedQuantity::from_atoms(self.opening_position),
                declared_executions: self.declared_executions,
                declared_fundings: self.declared_fundings,
                executions: self
                    .executions
                    .into_iter()
                    .map(|(sequence, execution)| {
                        Ok::<_, Error>(OrderedExecution {
                            sequence,
                            execution: execution.history()?,
                        })
                    })
                    .collect::<Result<_, _>>()?,
                fundings: self
                    .funding
                    .into_iter()
                    .map(FundingRecord::event)
                    .collect::<Result<_, _>>()?,
            },
        })
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ManifestRecord {
    private: NonZeroU64,
    recovery: u64,
    sequence: u64,
    session: u64,
    instrument: u32,
    currency: u32,
    provenance: Provenance,
    position: i128,
    opening_position: i128,
    executions: u32,
    fundings: u32,
    orders: u32,
}

impl ManifestRecord {
    pub(super) fn encode(value: RestatementManifest) -> Result<Self, Error> {
        Ok(Self {
            private: value.private_session,
            recovery: value.boundary.recovery.get(),
            sequence: value.boundary.venue_sequence,
            session: value.session.get(),
            instrument: value.instrument.get(),
            currency: value.currency.get(),
            provenance: Provenance::encode(value.provenance)?,
            position: value.position.atoms(),
            opening_position: value.opening_position.atoms(),
            executions: value.executions,
            fundings: value.fundings,
            orders: value.orders,
        })
    }

    pub(super) fn decode(self) -> Result<RestatementManifest, Error> {
        Ok(RestatementManifest {
            private_session: self.private,
            boundary: EvidenceBoundary {
                recovery: RecoveryId::new(self.recovery),
                venue_sequence: self.sequence,
            },
            session: SessionId::new(self.session)
                .ok_or(Error::State("invalid durable trading session"))?,
            instrument: InstrumentId::new(self.instrument)
                .ok_or(Error::State("invalid durable instrument"))?,
            currency: currency(self.currency)?,
            provenance: self.provenance.decode(),
            position: SignedQuantity::from_atoms(self.position),
            opening_position: SignedQuantity::from_atoms(self.opening_position),
            executions: self.executions,
            fundings: self.fundings,
            orders: self.orders,
        })
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum ChunkRecord {
    Execution {
        sequence: u64,
        execution: FillRecord,
    },
    Funding(FundingRecord),
    OpenOrder(OrderRecord),
}

impl ChunkRecord {
    pub(super) fn encode(value: RestatementChunk) -> Self {
        match value {
            RestatementChunk::Execution(value) => Self::Execution {
                sequence: value.sequence,
                execution: FillRecord::from_history(value.execution),
            },
            RestatementChunk::Funding(value) => Self::Funding(FundingRecord::encode(value)),
            RestatementChunk::OpenOrder(value) => Self::OpenOrder(OrderRecord::encode(value)),
        }
    }

    pub(super) fn decode(self) -> Result<RestatementChunk, Error> {
        Ok(match self {
            Self::Execution {
                sequence,
                execution,
            } => RestatementChunk::Execution(OrderedExecution {
                sequence,
                execution: execution.history()?,
            }),
            Self::Funding(value) => RestatementChunk::Funding(value.event()?),
            Self::OpenOrder(value) => RestatementChunk::OpenOrder(value.decode()?),
        })
    }
}
