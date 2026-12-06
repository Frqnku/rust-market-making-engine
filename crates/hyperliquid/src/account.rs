//! Read-only Testnet account evidence. Parsing validates shape and scope.
//! Samples carry no claim of history completeness or delivery ordering.

use crate::decimal::parse_atoms;
use crate::exchange::WalletAddress;
use crate::metadata::TESTNET_INFO_URL;
use mm_domain::{
    ClientOrderId, ExchangeOrderId, Fee, Funding, Notional, Pnl, Price, Quantity, Side,
};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::fmt;
use std::time::Duration;

const BODY_LIMIT: u64 = 2 * 1024 * 1024;
const FILL_PAGE_LIMIT: usize = 2_000;
const TIME_RANGE_PAGE_LIMIT: usize = 500;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AccountError {
    Transport,
    Http(u16),
    Schema,
    Address,
    Scope,
    Decimal,
    Unsupported,
    HistoryLimit,
    ConflictingFill,
}

impl fmt::Display for AccountError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{self:?}")
    }
}

impl std::error::Error for AccountError {}

pub struct InfoClient(ureq::Agent);

impl InfoClient {
    pub fn testnet(timeout: Duration) -> Self {
        Self(
            ureq::Agent::config_builder()
                .timeout_global(Some(timeout))
                .max_redirects(0)
                .max_redirects_will_error(false)
                .https_only(true)
                .http_status_as_error(false)
                .proxy(None)
                .build()
                .into(),
        )
    }

    fn read<T: DeserializeOwned>(&self, request: Value) -> Result<T, AccountError> {
        let body = serde_json::to_vec(&request).map_err(|_| AccountError::Schema)?;
        let mut response = self
            .0
            .post(TESTNET_INFO_URL)
            .header("Content-Type", "application/json")
            .send(&body)
            .map_err(|_| AccountError::Transport)?;
        if response.status().as_u16() != 200 {
            return Err(AccountError::Http(response.status().as_u16()));
        }
        let bytes = response
            .body_mut()
            .with_config()
            .limit(BODY_LIMIT)
            .read_to_vec()
            .map_err(|_| AccountError::Transport)?;
        serde_json::from_slice(&bytes).map_err(|_| AccountError::Schema)
    }

    pub fn verify_wallets(
        &self,
        account: WalletAddress,
        signing: WalletAddress,
    ) -> Result<(), AccountError> {
        if signing == account {
            return Err(AccountError::Scope);
        }
        let role = |address: WalletAddress| -> Result<Role, AccountError> {
            self.read(json!({"type": "userRole", "user": address.to_string()}))
        };
        match (role(account)?, role(signing)?) {
            (Role::User, Role::Agent { data }) if scoped_user(&data.user, account).is_ok() => {
                Ok(())
            }
            _ => Err(AccountError::Scope),
        }
    }

    pub fn account(&self, account: WalletAddress) -> Result<Account, AccountError> {
        let wire: WireAccount =
            self.read(json!({"type": "clearinghouseState", "user": account.to_string()}))?;
        wire.normalize()
    }

    pub fn collateral(&self, account: WalletAddress) -> Result<Collateral, AccountError> {
        let wire: ActiveAsset = self.read(json!({
            "type": "activeAssetData", "user": account.to_string(), "coin": "BTC"
        }))?;
        scoped_user(&wire.user, account)?;
        if wire.coin != "BTC" || wire.leverage.kind != "cross" || wire.leverage.value == 0 {
            return Err(AccountError::Unsupported);
        }
        Ok(Collateral {
            buy: unsigned_money(&wire.available_to_trade[0])?,
            sell: unsigned_money(&wire.available_to_trade[1])?,
            mark: price(&wire.mark_px)?,
            leverage: wire.leverage.value,
        })
    }

    pub fn open_orders(&self, account: WalletAddress) -> Result<Vec<Order>, AccountError> {
        let wire: Vec<WireOrder> =
            self.read(json!({"type": "frontendOpenOrders", "user": account.to_string()}))?;
        wire.into_iter().map(WireOrder::normalize).collect()
    }

    pub fn order_status(
        &self,
        account: WalletAddress,
        order: OrderQuery,
    ) -> Result<Option<OrderUpdate>, AccountError> {
        let oid = match order {
            OrderQuery::Exchange(id) => json!(id.get()),
            OrderQuery::Client(id) => json!(id.to_hex()),
        };
        let reply: StatusReply =
            self.read(json!({"type": "orderStatus", "user": account.to_string(), "oid": oid}))?;
        match reply {
            StatusReply::Order { order: update } => {
                let update = update.normalize()?;
                let matches = match order {
                    OrderQuery::Exchange(id) => update.order.id == id,
                    OrderQuery::Client(id) => update.order.client_id == Some(id),
                };
                if matches {
                    Ok(Some(update))
                } else {
                    Err(AccountError::Scope)
                }
            }
            // The lookup response cannot prove an intent never reached the venue.
            StatusReply::UnknownOid => Ok(None),
        }
    }

    pub fn fills(
        &self,
        account: WalletAddress,
        from_ms: u64,
        to_ms: u64,
    ) -> Result<Vec<FillEvidence>, AccountError> {
        if from_ms > to_ms {
            return Err(AccountError::Scope);
        }
        let fills: Vec<WireFill> = self.read(json!({
            "type": "userFillsByTime", "user": account.to_string(), "startTime": from_ms,
            "endTime": to_ms, "aggregateByTime": false
        }))?;
        if fills.len() >= FILL_PAGE_LIMIT {
            return Err(AccountError::HistoryLimit);
        }
        let mut seen = std::collections::BTreeMap::new();
        let mut out = Vec::with_capacity(fills.len());
        for wire in fills {
            let fill = wire.normalize()?;
            if !(from_ms..=to_ms).contains(&fill.time_ms) {
                return Err(AccountError::Scope);
            }
            let (coin, time, trade, order) = fill.key();
            let key = (coin.to_owned(), time, trade, order);
            if let Some(prior) = seen.get(&key) {
                if out[*prior] != fill {
                    return Err(AccountError::ConflictingFill);
                }
            } else {
                seen.insert(key, out.len());
                out.push(fill);
            }
        }
        Ok(out)
    }

    pub fn funding(
        &self,
        account: WalletAddress,
        from_ms: u64,
        to_ms: u64,
    ) -> Result<Vec<FundingEvidence>, AccountError> {
        if from_ms > to_ms {
            return Err(AccountError::Scope);
        }
        let wire: Vec<FundingHistory> = self.read(json!({
            "type": "userFunding", "user": account.to_string(),
            "startTime": from_ms, "endTime": to_ms
        }))?;
        if wire.len() >= TIME_RANGE_PAGE_LIMIT {
            return Err(AccountError::HistoryLimit);
        }
        wire.into_iter()
            .map(|wire| {
                if wire.delta.kind != "funding" || !(from_ms..=to_ms).contains(&wire.time) {
                    return Err(AccountError::Scope);
                }
                Ok(FundingEvidence {
                    coin: wire.delta.coin,
                    time_ms: wire.time,
                    amount: Funding::from_atoms(signed_atoms(&wire.delta.usdc, 12)?),
                })
            })
            .collect()
    }
}

#[derive(Deserialize)]
#[serde(tag = "role", rename_all = "camelCase")]
enum Role {
    User,
    Agent { data: AgentOwner },
    Missing,
    Vault,
    SubAccount,
}

#[derive(Deserialize)]
struct AgentOwner {
    user: String,
}

pub(crate) fn scoped_user(user: &str, expected: WalletAddress) -> Result<(), AccountError> {
    if WalletAddress::parse(user).map_err(|_| AccountError::Address)? == expected {
        Ok(())
    } else {
        Err(AccountError::Scope)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Account {
    pub equity: Pnl,
    pub margin_used: Notional,
    pub withdrawable: Notional,
    pub position_atoms: i128,
    pub foreign_positions: usize,
    pub time_ms: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WireAccount {
    margin_summary: MarginSummary,
    withdrawable: String,
    asset_positions: Vec<AssetPosition>,
    time: Option<u64>,
}

impl WireAccount {
    pub(crate) fn normalize(self) -> Result<Account, AccountError> {
        let mut position = None;
        let mut foreign_positions = 0;
        for item in self.asset_positions {
            let value = item.position;
            if value.coin != "BTC" {
                foreign_positions += 1;
            } else if position.is_some() || item.kind != "oneWay" || value.leverage.kind != "cross"
            {
                return Err(AccountError::Unsupported);
            } else {
                position = Some(signed_atoms(&value.szi, 6)?);
            }
        }
        Ok(Account {
            equity: Pnl::from_atoms(signed_atoms(&self.margin_summary.account_value, 12)?),
            margin_used: unsigned_money(&self.margin_summary.total_margin_used)?,
            withdrawable: unsigned_money(&self.withdrawable)?,
            position_atoms: position.unwrap_or(0),
            foreign_positions,
            time_ms: self.time,
        })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MarginSummary {
    account_value: String,
    total_margin_used: String,
}

#[derive(Deserialize)]
struct AssetPosition {
    #[serde(rename = "type")]
    kind: String,
    position: Position,
}

#[derive(Deserialize)]
struct Position {
    coin: String,
    szi: String,
    leverage: Leverage,
}

#[derive(Deserialize)]
struct Leverage {
    #[serde(rename = "type")]
    kind: String,
    value: u32,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ActiveAsset {
    user: String,
    coin: String,
    leverage: Leverage,
    available_to_trade: [String; 2],
    mark_px: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Collateral {
    pub buy: Notional,
    pub sell: Notional,
    pub mark: Price,
    pub leverage: u32,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Order {
    pub coin: String,
    pub side: Side,
    pub price: Price,
    pub remaining: Quantity,
    pub original: Quantity,
    pub id: ExchangeOrderId,
    pub client_id: Option<ClientOrderId>,
    pub time_ms: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireOrder {
    coin: String,
    side: String,
    limit_px: String,
    sz: String,
    orig_sz: String,
    oid: u64,
    cloid: Option<String>,
    timestamp: u64,
}

impl WireOrder {
    fn normalize(self) -> Result<Order, AccountError> {
        let remaining = quantity(&self.sz)?;
        let original = quantity(&self.orig_sz)?;
        if original.atoms() == 0 || remaining > original {
            return Err(AccountError::Schema);
        }
        Ok(Order {
            coin: self.coin,
            side: side(&self.side)?,
            price: price(&self.limit_px)?,
            remaining,
            original,
            id: ExchangeOrderId::new(self.oid),
            client_id: self.cloid.as_deref().map(parse_cloid).transpose()?,
            time_ms: self.timestamp,
        })
    }
}

#[derive(Clone, Copy, Debug)]
pub enum OrderQuery {
    Exchange(ExchangeOrderId),
    Client(ClientOrderId),
}

#[derive(Deserialize)]
#[serde(tag = "status", rename_all = "camelCase")]
enum StatusReply {
    Order {
        order: WireOrderUpdate,
    },
    #[serde(rename = "unknownOid")]
    UnknownOid,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase")]
pub enum Status {
    Open,
    Filled,
    Canceled,
    Rejected,
    Triggered,
    MarginCanceled,
    VaultWithdrawalCanceled,
    OpenInterestCapCanceled,
    SelfTradeCanceled,
    ReduceOnlyCanceled,
    SiblingFilledCanceled,
    DelistedCanceled,
    LiquidatedCanceled,
    ScheduledCancel,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OrderUpdate {
    pub order: Order,
    pub status: Status,
    pub status_time_ms: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WireOrderUpdate {
    order: WireOrder,
    status: Status,
    status_timestamp: u64,
}

impl WireOrderUpdate {
    pub(crate) fn normalize(self) -> Result<OrderUpdate, AccountError> {
        Ok(OrderUpdate {
            order: self.order.normalize()?,
            status: self.status,
            status_time_ms: self.status_timestamp,
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FillEvidence {
    pub coin: String,
    pub time_ms: u64,
    pub trade_id: u64,
    pub order: ExchangeOrderId,
    pub transaction_hash: [u8; 32],
    pub side: Side,
    pub price: Price,
    pub quantity: Quantity,
    pub fee: Fee,
    pub fee_token: String,
    pub start_position_atoms: i128,
    pub closed_pnl: Pnl,
}

impl FillEvidence {
    pub fn key(&self) -> (&str, u64, u64, u64) {
        (&self.coin, self.time_ms, self.trade_id, self.order.get())
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WireFill {
    coin: String,
    px: String,
    sz: String,
    side: String,
    time: u64,
    oid: u64,
    tid: u64,
    hash: String,
    fee: String,
    fee_token: String,
    start_position: String,
    closed_pnl: String,
}

impl WireFill {
    pub(crate) fn normalize(self) -> Result<FillEvidence, AccountError> {
        let quantity = quantity(&self.sz)?;
        if quantity.atoms() == 0 {
            return Err(AccountError::Schema);
        }
        let mut hash = [0; 32];
        alloy_primitives::hex::decode_to_slice(
            self.hash.strip_prefix("0x").ok_or(AccountError::Schema)?,
            &mut hash,
        )
        .map_err(|_| AccountError::Schema)?;
        Ok(FillEvidence {
            coin: self.coin,
            time_ms: self.time,
            trade_id: self.tid,
            order: ExchangeOrderId::new(self.oid),
            transaction_hash: hash,
            side: side(&self.side)?,
            price: price(&self.px)?,
            quantity,
            fee: Fee::from_atoms(signed_atoms(&self.fee, 12)?),
            fee_token: self.fee_token,
            start_position_atoms: signed_atoms(&self.start_position, 6)?,
            closed_pnl: Pnl::from_atoms(signed_atoms(&self.closed_pnl, 12)?),
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FundingEvidence {
    pub coin: String,
    pub time_ms: u64,
    pub amount: Funding,
}

#[derive(Deserialize)]
struct FundingHistory {
    time: u64,
    delta: FundingDelta,
}

#[derive(Deserialize)]
struct FundingDelta {
    #[serde(rename = "type")]
    kind: String,
    coin: String,
    usdc: String,
}

pub(crate) fn side(text: &str) -> Result<Side, AccountError> {
    match text {
        "B" => Ok(Side::Buy),
        "A" => Ok(Side::Sell),
        _ => Err(AccountError::Schema),
    }
}

pub(crate) fn price(text: &str) -> Result<Price, AccountError> {
    Price::from_atoms(parse_atoms(text).map_err(|_| AccountError::Decimal)?)
        .ok_or(AccountError::Decimal)
}

pub(crate) fn quantity(text: &str) -> Result<Quantity, AccountError> {
    Ok(Quantity::from_atoms(
        parse_atoms(text).map_err(|_| AccountError::Decimal)?,
    ))
}

pub(crate) fn parse_cloid(text: &str) -> Result<ClientOrderId, AccountError> {
    let digits = text.strip_prefix("0x").ok_or(AccountError::Schema)?;
    let mut bytes = [0; 16];
    alloy_primitives::hex::decode_to_slice(digits, &mut bytes).map_err(|_| AccountError::Schema)?;
    Ok(ClientOrderId::from_u128(u128::from_be_bytes(bytes)))
}

pub(crate) fn unsigned_money(text: &str) -> Result<Notional, AccountError> {
    Notional::from_atoms(signed_atoms(text, 12)?).ok_or(AccountError::Decimal)
}

pub(crate) fn signed_atoms(text: &str, decimals: usize) -> Result<i128, AccountError> {
    let (negative, text) = text
        .strip_prefix('-')
        .map_or((false, text), |value| (true, value));
    let (whole, fraction) = match text.split_once('.') {
        Some((_, "")) => return Err(AccountError::Decimal),
        Some(parts) => parts,
        None => (text, ""),
    };
    if whole.is_empty()
        || !whole.bytes().all(|byte| byte.is_ascii_digit())
        || !fraction.bytes().all(|byte| byte.is_ascii_digit())
    {
        return Err(AccountError::Decimal);
    }
    let fraction = fraction.trim_end_matches('0');
    let padding = decimals
        .checked_sub(fraction.len())
        .ok_or(AccountError::Decimal)?;
    let mut value = 0i128;
    for digit in whole
        .bytes()
        .chain(fraction.bytes())
        .map(|byte| i128::from(byte - b'0'))
    {
        value = value
            .checked_mul(10)
            .and_then(|current| {
                if negative {
                    current.checked_sub(digit)
                } else {
                    current.checked_add(digit)
                }
            })
            .ok_or(AccountError::Decimal)?;
    }
    value
        .checked_mul(10i128.pow(padding as u32))
        .ok_or(AccountError::Decimal)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cash_precision_and_signed_bounds_are_exact() {
        assert_eq!(signed_atoms("-0.0000000000010", 12), Ok(-1));
        assert_eq!(signed_atoms("10", 12), Ok(10_000_000_000_000));
        assert_eq!(signed_atoms(&i128::MIN.to_string(), 0), Ok(i128::MIN));
        for invalid in [
            "",
            "+1",
            "1e2",
            ".1",
            "1.",
            "1.2.3",
            " 1",
            "0.0000000000001",
        ] {
            assert_eq!(signed_atoms(invalid, 12), Err(AccountError::Decimal));
        }
    }

    #[test]
    fn unsupported_status_and_invalid_client_identity_fail_closed() {
        assert!(serde_json::from_str::<Status>("\"unrecognized\"").is_err());
        let id = parse_cloid("0x01020304050607081122334455667788").unwrap();
        assert_eq!(id.as_u128(), 0x01020304050607081122334455667788);
        assert_eq!(parse_cloid("0x01"), Err(AccountError::Schema));
    }
}
