//! Normalization of Hyperliquid private evidence (Lot 08-C).
//!
//! Pure functions from wire rows to typed observations and engine inputs.
//! Nothing here performs I/O, and raw JSON never reaches the engine. A row
//! that cannot be normalized safely returns a [`Fault`]; the caller fences
//! the observation session (specification section 8). Contracts:
//! `docs/specs/08-c-private-data-reconciliation.md`, section 4.

use crate::account::{parse_cloid, price, quantity, side, signed_atoms, unsigned_money};
use crate::scope::{AccountScope, SETTLEMENT_TOKEN};
use mm_domain::{
    ClientOrderId, ExchangeOrderId, ExecutionId, Fee, Funding, FundingId, Notional, Pnl, Price,
    Quantity, ReportedStatus, Side, SignedQuantity,
};
use mm_engine::attribution::{FundingSettlement, TimedFill};
use mm_engine::risk::AccountObservation;
use mm_engine::{ExecutionEvent, Fill, FundingEvent, HistoryProvenance, MonotonicNanos, OrderRef};
use serde::Deserialize;
use serde_json::value::RawValue;
use std::fmt;
use std::num::NonZeroU64;

/// Why a row could not be normalized. Every fault fences the session.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Fault {
    /// Missing or mistyped field, impossible quantities.
    Schema,
    /// A decimal outside the strict grammar, precision or range.
    Decimal,
    /// Another user, or a size off the instrument lot.
    Scope,
    Unsupported(Unsupported),
    /// One identity with two different payloads.
    Conflict,
    /// A bounded buffer is full.
    Capacity,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Unsupported {
    Status,
    Trigger,
    FeeToken,
    Liquidation,
    Leverage,
    PositionKind,
    AccountMode,
}

impl fmt::Display for Fault {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{self:?}")
    }
}

impl std::error::Error for Fault {}

impl From<crate::account::AccountError> for Fault {
    fn from(error: crate::account::AccountError) -> Self {
        use crate::account::AccountError;
        match error {
            AccountError::Decimal => Self::Decimal,
            AccountError::Scope | AccountError::Address => Self::Scope,
            AccountError::Unsupported => Self::Unsupported(Unsupported::Status),
            AccountError::ConflictingFill => Self::Conflict,
            AccountError::HistoryLimit => Self::Capacity,
            AccountError::Transport | AccountError::Http(_) | AccountError::Schema => Self::Schema,
        }
    }
}

/// Venue-initiated or user cancellation causes, in documentation order.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CancelCause {
    User,
    Margin,
    VaultWithdrawal,
    OpenInterestCap,
    SelfTrade,
    ReduceOnly,
    SiblingFilled,
    Delisted,
    Liquidated,
    Scheduled,
}

/// Documented rejection statuses (`rejected` first).
pub const REJECTED_STATUSES: [&str; 16] = [
    "rejected",
    "tickRejected",
    "minTradeNtlRejected",
    "perpMarginRejected",
    "reduceOnlyRejected",
    "badAloPxRejected",
    "iocCancelRejected",
    "badTriggerPxRejected",
    "marketOrderNoLiquidityRejected",
    "positionIncreaseAtOpenInterestCapRejected",
    "positionFlipAtOpenInterestCapRejected",
    "tooAggressiveAtOpenInterestCapRejected",
    "openInterestIncreaseRejected",
    "insufficientSpotBalanceRejected",
    "oracleRejected",
    "perpMaxPositionRejected",
];

/// Documented cancellation statuses and their causes.
pub const CANCEL_STATUSES: [(&str, CancelCause); 10] = [
    ("canceled", CancelCause::User),
    ("marginCanceled", CancelCause::Margin),
    ("vaultWithdrawalCanceled", CancelCause::VaultWithdrawal),
    ("openInterestCapCanceled", CancelCause::OpenInterestCap),
    ("selfTradeCanceled", CancelCause::SelfTrade),
    ("reduceOnlyCanceled", CancelCause::ReduceOnly),
    ("siblingFilledCanceled", CancelCause::SiblingFilled),
    ("delistedCanceled", CancelCause::Delisted),
    ("liquidatedCanceled", CancelCause::Liquidated),
    ("scheduledCancel", CancelCause::Scheduled),
];

/// Lifecycle class of a documented status.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OrderClass {
    Live,
    Filled,
    Canceled(CancelCause),
    /// Index into [`REJECTED_STATUSES`].
    Rejected(u8),
}

impl OrderClass {
    pub const fn is_terminal(self) -> bool {
        !matches!(self, Self::Live)
    }

    pub const fn reported(self) -> ReportedStatus {
        match self {
            Self::Live => ReportedStatus::Open,
            Self::Filled => ReportedStatus::Filled,
            Self::Canceled(_) => ReportedStatus::Canceled,
            Self::Rejected(_) => ReportedStatus::Rejected,
        }
    }
}

/// Classifies a status string. `triggered` and any undocumented string are
/// unsupported: they never release exposure.
pub fn classify_status(status: &str) -> Result<OrderClass, Fault> {
    match status {
        "open" => return Ok(OrderClass::Live),
        "filled" => return Ok(OrderClass::Filled),
        "triggered" => return Err(Fault::Unsupported(Unsupported::Trigger)),
        _ => {}
    }
    if let Some((_, cause)) = CANCEL_STATUSES.iter().find(|(name, _)| *name == status) {
        return Ok(OrderClass::Canceled(*cause));
    }
    REJECTED_STATUSES
        .iter()
        .position(|name| *name == status)
        .map(|index| OrderClass::Rejected(index as u8))
        .ok_or(Fault::Unsupported(Unsupported::Status))
}

/// Who an order belongs to.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Owner {
    /// Carries a client identifier of this trading session.
    Ours(ClientOrderId),
    /// No client identifier, or one of another session or tool.
    Foreign,
}

fn owner(cloid: Option<&str>, scope: &AccountScope) -> Result<Owner, Fault> {
    match cloid {
        None => Ok(Owner::Foreign),
        Some(text) => {
            let client = parse_cloid(text)?;
            Ok(if scope.owns(client) {
                Owner::Ours(client)
            } else {
                Owner::Foreign
            })
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WireOrder<'a> {
    coin: &'a str,
    side: &'a str,
    limit_px: &'a str,
    sz: &'a str,
    oid: u64,
    timestamp: u64,
    orig_sz: &'a str,
    #[serde(default)]
    cloid: Option<&'a str>,
    #[serde(default)]
    is_trigger: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WireOrderStatus<'a> {
    #[serde(borrow)]
    order: WireOrder<'a>,
    status: &'a str,
    status_timestamp: u64,
}

/// Limit price and sizes as the venue reported them.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VenueValues {
    pub price: Price,
    pub original: Quantity,
    pub remaining: Quantity,
}

/// One order row from `orderUpdates`, `orderStatus`, `historicalOrders` or
/// `frontendOpenOrders` (live by definition).
///
/// `price`, `original` and `remaining` are decoded and validated only for
/// our rows of the instrument. For every other row (foreign, or another
/// instrument) they are placeholders (price 1 atom, sizes 0) that carry no
/// venue value: use [`OrderRow::venue_values`], never these fields, to read
/// what the venue reported.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct OrderRow {
    pub oid: ExchangeOrderId,
    pub owner: Owner,
    /// Whether the row names the scope's instrument.
    pub instrument: bool,
    pub side: Side,
    pub price: Price,
    pub original: Quantity,
    pub remaining: Quantity,
    pub class: OrderClass,
    pub placed_ms: u64,
    pub status_ms: Option<u64>,
    /// Lot 08-C-R3 (finding R3-F1): the limit price and sizes of a foreign
    /// row of the instrument, decoded for observation only. `None` for our
    /// rows (the fields above hold the validated values), for other
    /// instruments, and when a value does not decode on the instrument's
    /// size step: unavailable, never zero. Decoding never faults, no engine
    /// mapping reads it, and a foreign row stays classified, not applied.
    pub observed: Option<VenueValues>,
}

impl OrderRow {
    /// The venue's limit price and sizes when this row carries them: the
    /// validated fields of our instrument rows, the observed values of
    /// foreign instrument rows, `None` otherwise (unavailable).
    pub const fn venue_values(&self) -> Option<VenueValues> {
        match (self.owner, self.instrument) {
            (Owner::Ours(_), true) => Some(VenueValues {
                price: self.price,
                original: self.original,
                remaining: self.remaining,
            }),
            _ => self.observed,
        }
    }

    pub const fn cumulative(&self) -> Quantity {
        // `normalize_order` checked remaining <= original.
        Quantity::from_atoms(self.original.atoms() - self.remaining.atoms())
    }

    pub const fn client(&self) -> Option<ClientOrderId> {
        match self.owner {
            Owner::Ours(client) => Some(client),
            Owner::Foreign => None,
        }
    }

    /// Engine inputs for an order of ours (section 4.1). Foreign rows and
    /// other instruments produce none.
    pub fn engine_events(&self) -> [Option<ExecutionEvent>; 2] {
        let Owner::Ours(client) = self.owner else {
            return [None, None];
        };
        if !self.instrument {
            return [None, None];
        }
        let report = |status| ExecutionEvent::OrderReport {
            client_id: Some(client),
            exchange_id: self.oid,
            status,
            cumulative_filled: self.cumulative(),
        };
        match self.class {
            OrderClass::Live => [
                Some(ExecutionEvent::Acknowledged {
                    client_id: client,
                    exchange_id: self.oid,
                }),
                (self.cumulative().atoms() > 0).then(|| report(ReportedStatus::Open)),
            ],
            class => [Some(report(class.reported())), None],
        }
    }
}

fn normalize_order(
    wire: &WireOrder<'_>,
    class: OrderClass,
    status_ms: Option<u64>,
    scope: &AccountScope,
) -> Result<OrderRow, Fault> {
    let owner = owner(wire.cloid, scope)?;
    let instrument = wire.coin == scope.coin;
    if !instrument || owner == Owner::Foreign {
        // Foreign rows are classified, not applied: their decimals may use
        // another instrument's precision, so only identity is checked and
        // nothing about their values can fault the stream. A foreign row of
        // the instrument keeps its values for observation when they decode
        // on the instrument's step (Lot 08-C-R3, finding R3-F1).
        return Ok(OrderRow {
            oid: ExchangeOrderId::new(wire.oid),
            owner,
            instrument,
            side: side(wire.side)?,
            price: Price::from_atoms(1).expect("nonzero"),
            original: Quantity::from_atoms(0),
            remaining: Quantity::from_atoms(0),
            class,
            placed_ms: wire.timestamp,
            status_ms,
            observed: if instrument {
                observe(wire, scope)
            } else {
                None
            },
        });
    }
    if wire.is_trigger {
        return Err(Fault::Unsupported(Unsupported::Trigger));
    }
    let original = quantity(wire.orig_sz)?;
    let remaining = quantity(wire.sz)?;
    if original.atoms() == 0 || remaining > original {
        return Err(Fault::Schema);
    }
    if original.atoms() % scope.size_step_atoms != 0
        || remaining.atoms() % scope.size_step_atoms != 0
    {
        return Err(Fault::Scope);
    }
    let row = OrderRow {
        oid: ExchangeOrderId::new(wire.oid),
        owner,
        instrument,
        side: side(wire.side)?,
        price: price(wire.limit_px)?,
        original,
        remaining,
        class,
        placed_ms: wire.timestamp,
        status_ms,
        observed: None,
    };
    match class {
        OrderClass::Filled if remaining.atoms() != 0 => Err(Fault::Schema),
        OrderClass::Rejected(_) if remaining != original => Err(Fault::Schema),
        _ => Ok(row),
    }
}

/// The venue values of a foreign instrument row, or `None` when any of them
/// does not decode or is not on the instrument's size step. Never a fault.
fn observe(wire: &WireOrder<'_>, scope: &AccountScope) -> Option<VenueValues> {
    let on_step = |quantity: Quantity| quantity.atoms().is_multiple_of(scope.size_step_atoms);
    let original = quantity(wire.orig_sz)
        .ok()
        .filter(|value| on_step(*value))?;
    let remaining = quantity(wire.sz).ok().filter(|value| on_step(*value))?;
    Some(VenueValues {
        price: price(wire.limit_px).ok()?,
        original,
        remaining,
    })
}

/// A live order from `frontendOpenOrders` or `openOrders`.
pub(crate) fn open_order(wire: &WireOrder<'_>, scope: &AccountScope) -> Result<OrderRow, Fault> {
    normalize_order(wire, OrderClass::Live, None, scope)
}

/// An order with its status (`orderUpdates`, `orderStatus`,
/// `historicalOrders`).
pub(crate) fn order_status(
    wire: &WireOrderStatus<'_>,
    scope: &AccountScope,
) -> Result<OrderRow, Fault> {
    let class = classify_status(wire.status)?;
    normalize_order(&wire.order, class, Some(wire.status_timestamp), scope)
}

pub fn parse_open_orders(body: &[u8], scope: &AccountScope) -> Result<Vec<OrderRow>, Fault> {
    let rows: Vec<WireOrder<'_>> = serde_json::from_slice(body).map_err(|_| Fault::Schema)?;
    rows.iter().map(|row| open_order(row, scope)).collect()
}

pub fn parse_historical_orders(body: &[u8], scope: &AccountScope) -> Result<Vec<OrderRow>, Fault> {
    let rows: Vec<WireOrderStatus<'_>> = serde_json::from_slice(body).map_err(|_| Fault::Schema)?;
    rows.iter().map(|row| order_status(row, scope)).collect()
}

pub fn parse_order_updates(data: &str, scope: &AccountScope) -> Result<Vec<OrderRow>, Fault> {
    let rows: Vec<WireOrderStatus<'_>> = serde_json::from_str(data).map_err(|_| Fault::Schema)?;
    rows.iter().map(|row| order_status(row, scope)).collect()
}

/// Answer of `orderStatus`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StatusAnswer {
    Order(OrderRow),
    /// Not proof that an intent never reached the venue.
    Unknown,
}

pub fn parse_order_status(body: &[u8], scope: &AccountScope) -> Result<StatusAnswer, Fault> {
    #[derive(Deserialize)]
    struct Reply<'a> {
        status: &'a str,
        #[serde(borrow, default)]
        order: Option<WireOrderStatus<'a>>,
    }
    let reply: Reply<'_> = serde_json::from_slice(body).map_err(|_| Fault::Schema)?;
    match (reply.status, reply.order) {
        ("order", Some(order)) => order_status(&order, scope).map(StatusAnswer::Order),
        ("unknownOid", None) => Ok(StatusAnswer::Unknown),
        _ => Err(Fault::Schema),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WireFill<'a> {
    coin: &'a str,
    px: &'a str,
    sz: &'a str,
    side: &'a str,
    time: u64,
    start_position: &'a str,
    closed_pnl: &'a str,
    hash: &'a str,
    oid: u64,
    crossed: bool,
    fee: &'a str,
    tid: u64,
    fee_token: &'a str,
    #[serde(borrow, default)]
    liquidation: Option<&'a RawValue>,
}

/// A fill of the scope's instrument. Every field is part of the payload
/// compared for duplicate identities.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FillRow {
    pub oid: ExchangeOrderId,
    pub tid: u64,
    pub time_ms: u64,
    pub hash: [u8; 32],
    pub side: Side,
    pub price: Price,
    pub quantity: Quantity,
    /// Positive expense, negative rebate; includes any builder fee.
    pub fee: Fee,
    /// Taker when true.
    pub crossed: bool,
    pub start_position: SignedQuantity,
    pub closed_pnl: Pnl,
}

impl FillRow {
    /// `(oid << 64) | tid`: injective, independent of `time` and `hash`.
    pub const fn execution_id(&self) -> ExecutionId {
        execution_id(self.oid, self.tid)
    }

    /// The engine fact. `client` binds the order when it is known.
    pub fn engine_fill(&self, client: Option<ClientOrderId>, scope: &AccountScope) -> Fill {
        Fill {
            execution_id: self.execution_id(),
            order: OrderRef {
                client_id: client,
                exchange_id: Some(self.oid),
            },
            side: self.side,
            price: self.price,
            quantity: self.quantity,
            fee: self.fee,
            fee_currency: scope.currency,
        }
    }

    /// The engine fact with its venue time and the venue position before
    /// the fill, for funding attribution (ADR 0020).
    pub fn timed_fill(&self, client: Option<ClientOrderId>, scope: &AccountScope) -> TimedFill {
        TimedFill {
            fill: self.engine_fill(client, scope),
            venue_time_ms: self.time_ms,
            venue_start_position: self.start_position,
        }
    }
}

pub const fn execution_id(oid: ExchangeOrderId, tid: u64) -> ExecutionId {
    ExecutionId::new(((oid.get() as u128) << 64) | tid as u128)
}

/// A normalized fill row.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FillObservation {
    Instrument(FillRow),
    /// Activity on another coin: disqualifies the account, never applied.
    Foreign {
        oid: ExchangeOrderId,
        tid: u64,
        time_ms: u64,
    },
}

impl FillObservation {
    pub const fn time_ms(&self) -> u64 {
        match self {
            Self::Instrument(row) => row.time_ms,
            Self::Foreign { time_ms, .. } => *time_ms,
        }
    }
}

pub(crate) fn fill(wire: &WireFill<'_>, scope: &AccountScope) -> Result<FillObservation, Fault> {
    if wire.coin != scope.coin {
        return Ok(FillObservation::Foreign {
            oid: ExchangeOrderId::new(wire.oid),
            tid: wire.tid,
            time_ms: wire.time,
        });
    }
    if wire.liquidation.is_some() {
        return Err(Fault::Unsupported(Unsupported::Liquidation));
    }
    if wire.fee_token != SETTLEMENT_TOKEN {
        return Err(Fault::Unsupported(Unsupported::FeeToken));
    }
    let quantity = quantity(wire.sz)?;
    if quantity.atoms() == 0 || quantity.atoms() % scope.size_step_atoms != 0 {
        return Err(Fault::Scope);
    }
    let mut hash = [0; 32];
    alloy_primitives::hex::decode_to_slice(
        wire.hash.strip_prefix("0x").ok_or(Fault::Schema)?,
        &mut hash,
    )
    .map_err(|_| Fault::Schema)?;
    Ok(FillObservation::Instrument(FillRow {
        oid: ExchangeOrderId::new(wire.oid),
        tid: wire.tid,
        time_ms: wire.time,
        hash,
        side: side(wire.side)?,
        price: price(wire.px)?,
        quantity,
        fee: Fee::from_atoms(signed_atoms(wire.fee, 12)?),
        crossed: wire.crossed,
        start_position: SignedQuantity::from_atoms(signed_atoms(wire.start_position, 6)?),
        closed_pnl: Pnl::from_atoms(signed_atoms(wire.closed_pnl, 12)?),
    }))
}

pub fn parse_fills(body: &[u8], scope: &AccountScope) -> Result<Vec<FillObservation>, Fault> {
    let rows: Vec<WireFill<'_>> = serde_json::from_slice(body).map_err(|_| Fault::Schema)?;
    rows.iter().map(|row| fill(row, scope)).collect()
}

/// One funding settlement of the scope's instrument.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FundingRow {
    pub time_ms: u64,
    /// Positive received, negative paid.
    pub amount: Funding,
    pub position: SignedQuantity,
}

impl FundingRow {
    pub const fn id(&self) -> FundingId {
        FundingId::new(self.time_ms)
    }

    pub const fn engine_funding(&self, scope: &AccountScope) -> FundingEvent {
        FundingEvent {
            id: self.id(),
            amount: self.amount,
            currency: scope.currency,
        }
    }

    /// The venue settlement with the signed position it was paid on: the
    /// engine applies it only when attributed (ADR 0020).
    pub const fn settlement(&self, scope: &AccountScope) -> FundingSettlement {
        FundingSettlement {
            funding: self.engine_funding(scope),
            venue_position: self.position,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FundingObservation {
    Instrument(FundingRow),
    Foreign { time_ms: u64 },
}

impl FundingObservation {
    pub const fn time_ms(&self) -> u64 {
        match self {
            Self::Instrument(row) => row.time_ms,
            Self::Foreign { time_ms } => *time_ms,
        }
    }
}

#[derive(Deserialize)]
pub(crate) struct WireFunding<'a> {
    time: u64,
    coin: &'a str,
    usdc: &'a str,
    szi: &'a str,
}

pub(crate) fn funding(
    wire: &WireFunding<'_>,
    scope: &AccountScope,
) -> Result<FundingObservation, Fault> {
    if wire.coin != scope.coin {
        return Ok(FundingObservation::Foreign { time_ms: wire.time });
    }
    Ok(FundingObservation::Instrument(FundingRow {
        time_ms: wire.time,
        amount: Funding::from_atoms(signed_atoms(wire.usdc, 12)?),
        position: SignedQuantity::from_atoms(signed_atoms(wire.szi, 6)?),
    }))
}

/// `userFunding` history rows.
pub fn parse_funding_history(
    body: &[u8],
    scope: &AccountScope,
) -> Result<Vec<FundingObservation>, Fault> {
    #[derive(Deserialize)]
    struct Row<'a> {
        time: u64,
        #[serde(borrow)]
        delta: Delta<'a>,
    }
    #[derive(Deserialize)]
    struct Delta<'a> {
        #[serde(rename = "type")]
        kind: &'a str,
        coin: &'a str,
        usdc: &'a str,
        szi: &'a str,
    }
    let rows: Vec<Row<'_>> = serde_json::from_slice(body).map_err(|_| Fault::Schema)?;
    rows.iter()
        .map(|row| {
            if row.delta.kind != "funding" {
                return Err(Fault::Schema);
            }
            funding(
                &WireFunding {
                    time: row.time,
                    coin: row.delta.coin,
                    usdc: row.delta.usdc,
                    szi: row.delta.szi,
                },
                scope,
            )
        })
        .collect()
}

/// Account mode from `userAbstraction` (Lot 08-C-R2, ADR 0021).
///
/// The info endpoint lists `unifiedAccount`, `portfolioMargin`, `disabled`,
/// `default` and `dexAbstraction` without defining them. The exchange
/// action `userSetAbstraction` selects manual/standard mode with exactly
/// `disabled` (its agent form `agentSetAbstraction` uses `i` for
/// `disabled`). Only that value is the supported MVP mode; every other
/// value, including the undefined `default`, fails closed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AccountMode {
    /// `disabled`: manual / standard mode. Per-DEX margin fields are
    /// meaningful.
    Standard,
    /// Any other answer. Per-DEX margin fields are not known to be
    /// meaningful.
    Unsupported(UnsupportedMode),
    /// Not read in this process yet. Never standard.
    Unread,
}

/// An unsupported `userAbstraction` answer. Fixed size: an undocumented
/// value is classified, not retained.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UnsupportedMode {
    /// `default`: listed but not defined by the documentation and not a
    /// value of `userSetAbstraction`.
    Default,
    UnifiedAccount,
    PortfolioMargin,
    /// The discontinued DEX abstraction.
    DexAbstraction,
    /// A string the documentation does not list.
    Undocumented,
}

impl AccountMode {
    /// The documented wire value, or `undocumented` / `unread`.
    pub const fn wire(self) -> &'static str {
        match self {
            Self::Standard => "disabled",
            Self::Unsupported(UnsupportedMode::Default) => "default",
            Self::Unsupported(UnsupportedMode::UnifiedAccount) => "unifiedAccount",
            Self::Unsupported(UnsupportedMode::PortfolioMargin) => "portfolioMargin",
            Self::Unsupported(UnsupportedMode::DexAbstraction) => "dexAbstraction",
            Self::Unsupported(UnsupportedMode::Undocumented) => "undocumented",
            Self::Unread => "unread",
        }
    }

    pub const fn is_standard(self) -> bool {
        matches!(self, Self::Standard)
    }
}

pub fn parse_account_mode(body: &[u8]) -> Result<AccountMode, Fault> {
    let mode: &str = serde_json::from_slice(body).map_err(|_| Fault::Schema)?;
    Ok(match mode {
        "disabled" => AccountMode::Standard,
        "default" => AccountMode::Unsupported(UnsupportedMode::Default),
        "unifiedAccount" => AccountMode::Unsupported(UnsupportedMode::UnifiedAccount),
        "portfolioMargin" => AccountMode::Unsupported(UnsupportedMode::PortfolioMargin),
        "dexAbstraction" => AccountMode::Unsupported(UnsupportedMode::DexAbstraction),
        _ => AccountMode::Unsupported(UnsupportedMode::Undocumented),
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WireClearinghouse<'a> {
    #[serde(borrow)]
    margin_summary: WireMargin<'a>,
    cross_maintenance_margin_used: &'a str,
    withdrawable: &'a str,
    #[serde(borrow)]
    asset_positions: Vec<WireAssetPosition<'a>>,
    #[serde(default)]
    time: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireMargin<'a> {
    account_value: &'a str,
    total_margin_used: &'a str,
}

#[derive(Deserialize)]
struct WireAssetPosition<'a> {
    #[serde(rename = "type")]
    kind: &'a str,
    #[serde(borrow)]
    position: WirePosition<'a>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WirePosition<'a> {
    coin: &'a str,
    szi: &'a str,
    #[serde(default)]
    entry_px: Option<&'a str>,
    #[serde(default)]
    liquidation_px: Option<&'a str>,
    margin_used: &'a str,
    unrealized_pnl: &'a str,
    leverage: WireLeverage<'a>,
}

#[derive(Deserialize)]
struct WireLeverage<'a> {
    #[serde(rename = "type")]
    kind: &'a str,
    value: u32,
}

/// Venue-reported account state. Diagnostic beside local accounting: it
/// never replaces local cost basis or realized PnL.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AccountState {
    pub account_value: Pnl,
    pub margin_used: Notional,
    pub maintenance_margin: Notional,
    pub withdrawable: Notional,
    pub position: SignedQuantity,
    pub entry: Option<Price>,
    pub unrealized: Pnl,
    pub liquidation: Option<Price>,
    pub position_margin: Notional,
    /// Cross leverage of the instrument position, when one exists.
    pub leverage: Option<u32>,
    /// Positions on other coins or other DEXs.
    pub foreign_positions: u32,
    pub time_ms: Option<u64>,
}

impl AccountState {
    /// The risk writer's observation. `VenueObserved` is not authoritative,
    /// so the writer never values exposure from it (specification 4.4).
    pub fn observation(
        &self,
        session: NonZeroU64,
        observed_at: MonotonicNanos,
        mode: AccountMode,
    ) -> AccountObservation {
        AccountObservation {
            session,
            observed_at,
            provenance: HistoryProvenance::VenueObserved,
            valid: mode.is_standard() && self.foreign_positions == 0,
            equity: self.account_value,
            available_collateral: self.withdrawable,
            margin_used: self.margin_used,
            mark: None,
        }
    }
}

fn optional_price(text: Option<&str>) -> Result<Option<Price>, Fault> {
    text.map(price).transpose().map_err(Fault::from)
}

pub(crate) fn clearinghouse(
    wire: &WireClearinghouse<'_>,
    scope: &AccountScope,
) -> Result<AccountState, Fault> {
    let mut state = AccountState {
        account_value: Pnl::from_atoms(signed_atoms(wire.margin_summary.account_value, 12)?),
        margin_used: unsigned_money(wire.margin_summary.total_margin_used)?,
        maintenance_margin: unsigned_money(wire.cross_maintenance_margin_used)?,
        withdrawable: unsigned_money(wire.withdrawable)?,
        position: SignedQuantity::from_atoms(0),
        entry: None,
        unrealized: Pnl::from_atoms(0),
        liquidation: None,
        position_margin: Notional::ZERO,
        leverage: None,
        foreign_positions: 0,
        time_ms: wire.time,
    };
    let mut seen = false;
    for item in &wire.asset_positions {
        let value = &item.position;
        if value.coin != scope.coin {
            state.foreign_positions = state
                .foreign_positions
                .checked_add(1)
                .ok_or(Fault::Capacity)?;
            continue;
        }
        if seen {
            return Err(Fault::Schema);
        }
        seen = true;
        if item.kind != "oneWay" {
            return Err(Fault::Unsupported(Unsupported::PositionKind));
        }
        if value.leverage.kind != "cross" || value.leverage.value == 0 {
            return Err(Fault::Unsupported(Unsupported::Leverage));
        }
        state.position = SignedQuantity::from_atoms(signed_atoms(value.szi, 6)?);
        state.entry = optional_price(value.entry_px)?;
        state.liquidation = optional_price(value.liquidation_px)?;
        state.unrealized = Pnl::from_atoms(signed_atoms(value.unrealized_pnl, 12)?);
        state.position_margin = unsigned_money(value.margin_used)?;
        state.leverage = Some(value.leverage.value);
    }
    Ok(state)
}

pub fn parse_clearinghouse(body: &[u8], scope: &AccountScope) -> Result<AccountState, Fault> {
    let wire: WireClearinghouse<'_> = serde_json::from_slice(body).map_err(|_| Fault::Schema)?;
    clearinghouse(&wire, scope)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exchange::WalletAddress;
    use crate::scope::TradingAccount;
    use mm_domain::{CurrencyId, InstrumentId, SessionId};

    pub(crate) fn scope() -> AccountScope {
        AccountScope::btc_testnet(
            TradingAccount::new(
                WalletAddress::parse("0x1111111111111111111111111111111111111111").unwrap(),
            ),
            None,
            InstrumentId::new(1).unwrap(),
            10,
            SessionId::new(7).unwrap(),
            CurrencyId::new(1).unwrap(),
        )
        .unwrap()
    }

    fn ours(counter: u64) -> String {
        format!("0x{:032x}", (7u128 << 64) | u128::from(counter))
    }

    fn update(status: &str, sz: &str, orig: &str, cloid: Option<&str>) -> String {
        let cloid = cloid.map_or("null".to_owned(), |text| format!("\"{text}\""));
        format!(
            r#"[{{"order":{{"coin":"BTC","side":"B","limitPx":"100000","sz":"{sz}","oid":42,
            "timestamp":1,"origSz":"{orig}","cloid":{cloid}}},"status":"{status}","statusTimestamp":2}}]"#
        )
    }

    #[test]
    fn every_documented_status_is_classified_and_others_fail_closed() {
        let mut terminal = 0;
        for status in REJECTED_STATUSES
            .iter()
            .copied()
            .chain(CANCEL_STATUSES.iter().map(|(name, _)| *name))
            .chain(["open", "filled"])
        {
            if classify_status(status).unwrap().is_terminal() {
                terminal += 1;
            }
        }
        assert_eq!(terminal, 16 + 10 + 1);
        for status in ["triggered", "Canceled", "", "partiallyFilled", "unknownOid"] {
            assert!(classify_status(status).is_err(), "{status}");
        }
        assert_eq!(
            classify_status("triggered"),
            Err(Fault::Unsupported(Unsupported::Trigger))
        );
    }

    /// Lot 08-C-R3 finding R3-F1: a foreign row of the instrument keeps the
    /// venue's limit price and sizes for observation; anything undecodable
    /// is unavailable (`None`), never zero, and never a fault. Our rows and
    /// the engine inputs are unchanged.
    #[test]
    fn foreign_rows_keep_observed_values_without_faulting() {
        let s = scope();
        let raw = |coin: &str, px: &str, sz: &str, orig: &str, cloid: &str| {
            format!(
                r#"[{{"order":{{"coin":"{coin}","side":"A","limitPx":"{px}","sz":"{sz}","oid":9,
                "timestamp":5,"origSz":"{orig}","cloid":{cloid}}},"status":"canceled","statusTimestamp":6}}]"#
            )
        };
        let row =
            parse_order_updates(&raw("BTC", "43554", "0.0003", "0.0003", "null"), &s).unwrap()[0];
        let observed = VenueValues {
            price: Price::from_atoms(43_554_000_000).unwrap(),
            original: Quantity::from_atoms(300),
            remaining: Quantity::from_atoms(300),
        };
        assert_eq!(row.owner, Owner::Foreign);
        assert_eq!(row.observed, Some(observed));
        assert_eq!(row.venue_values(), Some(observed));
        // The placeholders are unchanged and still produce no engine input.
        assert_eq!(row.original.atoms(), 0);
        assert_eq!(row.price.atoms(), 1);
        assert_eq!(row.engine_events(), [None, None]);
        // A client identifier of another session is foreign as well.
        let other = format!("\"0x{:032x}\"", (8u128 << 64) | 1);
        let row =
            parse_order_updates(&raw("BTC", "43554", "0.0003", "0.0003", &other), &s).unwrap()[0];
        assert_eq!(row.observed, Some(observed));
        // Unavailable, never zero, never a fault: another coin, an
        // undecodable price, a size off the step, a malformed size.
        for (coin, px, sz, orig) in [
            ("ETH", "3000", "0.1", "0.1"),
            ("BTC", "-1", "0.0003", "0.0003"),
            ("BTC", "43554", "0.000305", "0.0003"),
            ("BTC", "43554", "0.0003", "x"),
        ] {
            let row = parse_order_updates(&raw(coin, px, sz, orig, "null"), &s).unwrap()[0];
            assert_eq!(row.observed, None, "{coin} {px} {sz} {orig}");
            assert_eq!(row.venue_values(), None);
            assert_eq!(row.engine_events(), [None, None]);
        }
        // Our rows keep their validated fields; `observed` stays empty.
        let row =
            parse_order_updates(&update("open", "0.002", "0.003", Some(&ours(1))), &s).unwrap()[0];
        assert_eq!(row.observed, None);
        assert_eq!(
            row.venue_values(),
            Some(VenueValues {
                price: row.price,
                original: Quantity::from_atoms(3_000),
                remaining: Quantity::from_atoms(2_000),
            })
        );
        // Our rows still fault on invalid values (fail closed).
        assert!(
            parse_order_updates(&update("open", "0.000305", "0.003", Some(&ours(1))), &s).is_err()
        );
    }

    #[test]
    fn order_rows_map_to_conservative_engine_inputs() {
        let s = scope();
        let cloid = ours(3);
        let client = ClientOrderId::from_u128((7u128 << 64) | 3);
        let live =
            parse_order_updates(&update("open", "0.002", "0.003", Some(&cloid)), &s).unwrap()[0];
        let [first, second] = live.engine_events();
        assert_eq!(
            first,
            Some(ExecutionEvent::Acknowledged {
                client_id: client,
                exchange_id: ExchangeOrderId::new(42)
            })
        );
        assert!(matches!(
            second,
            Some(ExecutionEvent::OrderReport {
                status: ReportedStatus::Open,
                cumulative_filled,
                ..
            }) if cumulative_filled.atoms() == 1_000
        ));
        let canceled = parse_order_updates(
            &update("marginCanceled", "0.001", "0.003", Some(&cloid)),
            &s,
        )
        .unwrap()[0];
        assert_eq!(canceled.class, OrderClass::Canceled(CancelCause::Margin));
        assert!(matches!(
            canceled.engine_events(),
            [Some(ExecutionEvent::OrderReport { status: ReportedStatus::Canceled, cumulative_filled, .. }), None]
                if cumulative_filled.atoms() == 2_000
        ));
        // Contradictory terminal rows are malformed, never applied.
        assert_eq!(
            parse_order_updates(&update("filled", "0.001", "0.003", Some(&cloid)), &s),
            Err(Fault::Schema)
        );
        assert_eq!(
            parse_order_updates(
                &update("badAloPxRejected", "0.001", "0.003", Some(&cloid)),
                &s
            ),
            Err(Fault::Schema)
        );
        assert_eq!(
            parse_order_updates(&update("open", "0.004", "0.003", Some(&cloid)), &s),
            Err(Fault::Schema)
        );
        assert_eq!(
            parse_order_updates(&update("open", "0.000005", "0.003", Some(&cloid)), &s),
            Err(Fault::Scope)
        );
        // Foreign rows: no client identifier or another session.
        for cloid in [None, Some(format!("0x{:032x}", 8u128 << 64))] {
            let row = parse_order_updates(&update("canceled", "0", "1", cloid.as_deref()), &s)
                .unwrap()[0];
            assert_eq!(row.owner, Owner::Foreign);
            assert_eq!(row.engine_events(), [None, None]);
        }
    }

    #[test]
    fn fills_keep_identity_units_and_refuse_unsupported_payloads() {
        let s = scope();
        let row = |extra: &str, token: &str, coin: &str| {
            format!(
                r#"[{{"coin":"{coin}","px":"100000.5","sz":"0.001","side":"A","time":5,
                "startPosition":"-0.002","dir":"Open Short","closedPnl":"-0.25","hash":"0x{}",
                "oid":9,"crossed":false,"fee":"-0.000012","tid":77,"feeToken":"{token}"{extra}}}]"#,
                "ab".repeat(32)
            )
        };
        let fills = parse_fills(row("", "USDC", "BTC").as_bytes(), &s).unwrap();
        let FillObservation::Instrument(fill) = fills[0] else {
            panic!("instrument fill")
        };
        assert_eq!(fill.execution_id().get(), (9u128 << 64) | 77);
        assert_eq!(fill.price.atoms(), 100_000_500_000);
        assert_eq!(fill.quantity.atoms(), 1_000);
        assert_eq!(fill.fee.atoms(), -12_000_000);
        assert_eq!(fill.start_position.atoms(), -2_000);
        assert_eq!(fill.closed_pnl.atoms(), -250_000_000_000);
        assert_eq!(fill.side, Side::Sell);
        assert!(!fill.crossed);
        // Funding attribution (ADR 0020) needs the venue time and the venue
        // position before the fill.
        let timed = fill.timed_fill(None, &s);
        assert_eq!(timed.venue_time_ms, 5);
        assert_eq!(timed.venue_start_position.atoms(), -2_000);
        assert_eq!(timed.fill, fill.engine_fill(None, &s));
        assert_eq!(
            parse_fills(row("", " USDC", "BTC").as_bytes(), &s),
            Err(Fault::Unsupported(Unsupported::FeeToken))
        );
        assert_eq!(
            parse_fills(
                row(
                    r#","liquidation":{"markPx":"1","method":"market"}"#,
                    "USDC",
                    "BTC"
                )
                .as_bytes(),
                &s
            ),
            Err(Fault::Unsupported(Unsupported::Liquidation))
        );
        assert_eq!(
            parse_fills(row("", "USDC", "ETH").as_bytes(), &s).unwrap()[0],
            FillObservation::Foreign {
                oid: ExchangeOrderId::new(9),
                tid: 77,
                time_ms: 5
            }
        );
        // Identities do not collide across orders sharing one trade.
        assert_ne!(
            execution_id(ExchangeOrderId::new(1), 2),
            execution_id(ExchangeOrderId::new(2), 1)
        );
    }

    #[test]
    fn funding_account_and_mode_are_exact_and_conservative() {
        let s = scope();
        let history = br#"[{"time":3600000,"hash":"0x00","delta":{"type":"funding","coin":"BTC",
            "usdc":"-1.5","szi":"0.01","fundingRate":"0.0001","nSamples":null}},
            {"time":3600000,"hash":"0x00","delta":{"type":"funding","coin":"ETH","usdc":"2",
            "szi":"1","fundingRate":"0.0001","nSamples":null}}]"#;
        let rows = parse_funding_history(history, &s).unwrap();
        assert_eq!(
            rows[0],
            FundingObservation::Instrument(FundingRow {
                time_ms: 3_600_000,
                amount: Funding::from_atoms(-1_500_000_000_000),
                position: SignedQuantity::from_atoms(10_000),
            })
        );
        assert_eq!(rows[1], FundingObservation::Foreign { time_ms: 3_600_000 });
        let state = br#"{"marginSummary":{"accountValue":"100.5","totalMarginUsed":"1","totalNtlPos":"0","totalRawUsd":"0"},
            "crossMarginSummary":{"accountValue":"100.5","totalMarginUsed":"1","totalNtlPos":"0","totalRawUsd":"0"},
            "crossMaintenanceMarginUsed":"0.5","withdrawable":"99","time":10,
            "assetPositions":[{"type":"oneWay","position":{"coin":"BTC","szi":"-0.001","entryPx":"100000",
            "liquidationPx":null,"marginUsed":"1","unrealizedPnl":"0.1","positionValue":"100",
            "leverage":{"type":"cross","value":20},"maxLeverage":40,"returnOnEquity":"0",
            "cumFunding":{"allTime":"0","sinceChange":"0","sinceOpen":"0"}}}]}"#;
        let account = parse_clearinghouse(state, &s).unwrap();
        assert_eq!(account.position.atoms(), -1_000);
        assert_eq!(account.leverage, Some(20));
        assert_eq!(account.liquidation, None);
        let observation = account.observation(
            NonZeroU64::MIN,
            MonotonicNanos::new(1),
            parse_account_mode(br#""disabled""#).unwrap(),
        );
        assert!(observation.valid);
        assert_eq!(observation.provenance, HistoryProvenance::VenueObserved);
        // A position on another coin makes the margin figures cover more
        // than the instrument: never a valid observation.
        let foreign = String::from_utf8_lossy(state).replace(
            "\"assetPositions\":[",
            "\"assetPositions\":[{\"type\":\"oneWay\",\"position\":{\"coin\":\"ETH\",\"szi\":\"1\",\
             \"entryPx\":\"1\",\"liquidationPx\":null,\"marginUsed\":\"1\",\"unrealizedPnl\":\"0\",\
             \"leverage\":{\"type\":\"cross\",\"value\":5}}},",
        );
        let foreign = parse_clearinghouse(foreign.as_bytes(), &s).unwrap();
        assert_eq!(foreign.foreign_positions, 1);
        assert_eq!(foreign.position.atoms(), -1_000);
        assert!(
            !foreign
                .observation(
                    NonZeroU64::MIN,
                    MonotonicNanos::new(1),
                    AccountMode::Standard
                )
                .valid
        );
        // Only `disabled` (the `userSetAbstraction` value of standard mode)
        // is supported; the undefined `default` fails closed.
        for (mode, expected) in [
            (&br#""default""#[..], UnsupportedMode::Default),
            (br#""unifiedAccount""#, UnsupportedMode::UnifiedAccount),
            (br#""portfolioMargin""#, UnsupportedMode::PortfolioMargin),
            (br#""dexAbstraction""#, UnsupportedMode::DexAbstraction),
            (br#""Disabled""#, UnsupportedMode::Undocumented),
            (br#""disabled ""#, UnsupportedMode::Undocumented),
            (br#""x""#, UnsupportedMode::Undocumented),
        ] {
            let parsed = parse_account_mode(mode).unwrap();
            assert_eq!(parsed, AccountMode::Unsupported(expected));
            assert!(!parsed.is_standard());
            assert!(
                !account
                    .observation(NonZeroU64::MIN, MonotonicNanos::new(1), parsed)
                    .valid
            );
        }
        assert_eq!(
            parse_account_mode(br#""disabled""#).unwrap().wire(),
            "disabled"
        );
        assert!(!AccountMode::Unread.is_standard());
        for malformed in [&b"disabled"[..], b"null", b"1", br#"["disabled"]"#] {
            assert_eq!(parse_account_mode(malformed), Err(Fault::Schema));
        }
        let isolated = String::from_utf8_lossy(state).replace("\"cross\"", "\"isolated\"");
        assert_eq!(
            parse_clearinghouse(isolated.as_bytes(), &s),
            Err(Fault::Unsupported(Unsupported::Leverage))
        );
        assert_eq!(
            parse_order_status(br#"{"status":"unknownOid"}"#, &s),
            Ok(StatusAnswer::Unknown)
        );
        assert_eq!(
            parse_order_status(br#"{"status":"order"}"#, &s),
            Err(Fault::Schema)
        );
    }
}
