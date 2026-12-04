//! Canonical wire actions and L1 signing for native BTC perpetuals on Testnet.
//! Signed payloads contain replay-sensitive signatures and carry no Debug
//! implementation. This module does not send requests.

use crate::InstrumentMetadata;
use alloy_primitives::{B256, U256, hex, keccak256};
use alloy_sol_types::{SolStruct, eip712_domain, sol};
use k256::ecdsa::{SigningKey, VerifyingKey};
use mm_domain::{
    ClientOrderId, ExchangeOrderId, InstrumentConstraints, InstrumentId, Notional, OrderParams,
    Price, QUOTE_AMOUNT_SCALE, Side,
};
use mm_engine::risk::{ActionClass, Operation, PreparedExecution};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::io::Read;
use zeroize::Zeroizing;

pub const TESTNET_EXCHANGE_URL: &str = "https://api.hyperliquid-testnet.xyz/exchange";
pub const PERP_MIN_ORDER_NOTIONAL: Notional = match Notional::from_atoms(10 * QUOTE_AMOUNT_SCALE) {
    Some(value) => value,
    None => unreachable!(),
};

sol! {
    struct Agent {
        string source;
        bytes32 connectionId;
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExchangeError {
    Environment,
    Address,
    Instrument,
    ClientId,
    OrderSize,
    PriceGrid,
    MinimumNotional,
    SecretRead,
    SecretFormat,
    SignerMismatch,
    Serialization,
    Signature,
    Nonce,
    Action,
}

impl fmt::Display for ExchangeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{self:?}")
    }
}

impl std::error::Error for ExchangeError {}

/// Validated public wallet identity. The zero address cannot be an operator.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WalletAddress([u8; 20]);

impl WalletAddress {
    pub const fn bytes(self) -> [u8; 20] {
        self.0
    }

    pub fn parse(text: &str) -> Result<Self, ExchangeError> {
        let digits = text.strip_prefix("0x").ok_or(ExchangeError::Address)?;
        let mut bytes = [0; 20];
        hex::decode_to_slice(digits, &mut bytes).map_err(|_| ExchangeError::Address)?;
        if bytes == [0; 20] {
            return Err(ExchangeError::Address);
        }
        Ok(Self(bytes))
    }

    fn from_key(key: &VerifyingKey) -> Self {
        let public = key.to_sec1_point(false);
        let hash = keccak256(&public.as_bytes()[1..]);
        let mut bytes = [0; 20];
        bytes.copy_from_slice(&hash[12..]);
        Self(bytes)
    }
}

impl fmt::Display for WalletAddress {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "0x{}", hex::encode(self.0))
    }
}

#[derive(Clone, Copy, Debug)]
pub struct TestnetSigning(());

impl TestnetSigning {
    pub fn validate(exchange_url: &str, agent_source: &str) -> Result<Self, ExchangeError> {
        if exchange_url == TESTNET_EXCHANGE_URL && agent_source == "b" {
            Ok(Self(()))
        } else {
            Err(ExchangeError::Environment)
        }
    }

    pub const fn testnet() -> Self {
        Self(())
    }
}

/// Builds only BTC-perp actions for the immutable metadata resolved at startup.
#[derive(Debug)]
pub struct BtcActions {
    instrument: InstrumentId,
    asset: u32,
    constraints: InstrumentConstraints,
    max_quantity_atoms: u64,
}

impl BtcActions {
    pub fn new(
        metadata: &InstrumentMetadata,
        instrument: InstrumentId,
        min_notional: Notional,
        max_quantity_atoms: u64,
    ) -> Result<Self, ExchangeError> {
        if metadata.symbol != "BTC" || metadata.asset_index >= metadata.universe_len {
            return Err(ExchangeError::Instrument);
        }
        let constraints = metadata
            .perpetual_constraints(instrument, Some(min_notional.max(PERP_MIN_ORDER_NOTIONAL)))
            .map_err(|_| ExchangeError::Instrument)?;
        if max_quantity_atoms < constraints.quantity.step() {
            return Err(ExchangeError::OrderSize);
        }
        Ok(Self {
            instrument,
            asset: metadata.asset_index,
            constraints,
            max_quantity_atoms,
        })
    }

    pub fn place(
        &self,
        instrument: InstrumentId,
        client_id: ClientOrderId,
        params: OrderParams,
        reduce_only: bool,
    ) -> Result<Action, ExchangeError> {
        self.instrument(instrument)?;
        let order = self.order(client_id, params, reduce_only)?;
        Ok(Action(WireAction::Order {
            orders: [order],
            grouping: "na",
        }))
    }

    pub fn cancel(
        &self,
        instrument: InstrumentId,
        exchange_id: ExchangeOrderId,
    ) -> Result<Action, ExchangeError> {
        self.instrument(instrument)?;
        Ok(Action(WireAction::Cancel {
            cancels: [Cancel {
                a: self.asset,
                o: exchange_id.get(),
            }],
        }))
    }

    pub fn cancel_by_client(
        &self,
        instrument: InstrumentId,
        client_id: ClientOrderId,
    ) -> Result<Action, ExchangeError> {
        self.instrument(instrument)?;
        Ok(Action(WireAction::CancelByCloid {
            cancels: [CancelByCloid {
                asset: self.asset,
                cloid: owned_cloid(client_id)?,
            }],
        }))
    }

    /// Encode the risk writer's exact reservation. The resulting action has
    /// no transport authority. Venue amendments have no encoding here.
    pub fn from_prepared(&self, prepared: PreparedExecution) -> Result<Action, ExchangeError> {
        let instrument = prepared.proposal.instrument;
        match prepared.proposal.operation {
            Operation::Place { params, .. } | Operation::PlaceAfterCancellation { params, .. }
                if prepared.params == Some(params)
                    && prepared.exchange_id.is_none()
                    && prepared.request_id.is_none()
                    && matches!(
                        prepared.class,
                        ActionClass::Placement | ActionClass::PassiveReduction
                    ) =>
            {
                self.place(
                    instrument,
                    prepared.client_id,
                    params,
                    prepared.class == ActionClass::PassiveReduction,
                )
            }
            Operation::Cancel { client_id }
            | Operation::EmergencyCancel { client_id }
            | Operation::CancelForReplacement { client_id }
                if client_id == prepared.client_id && prepared.request_id.is_some() =>
            {
                match prepared.exchange_id {
                    Some(exchange_id) => self.cancel(instrument, exchange_id),
                    None => self.cancel_by_client(instrument, client_id),
                }
            }
            _ => Err(ExchangeError::Action),
        }
    }

    fn instrument(&self, instrument: InstrumentId) -> Result<(), ExchangeError> {
        if self.instrument == instrument {
            Ok(())
        } else {
            Err(ExchangeError::Instrument)
        }
    }

    fn order(
        &self,
        client_id: ClientOrderId,
        params: OrderParams,
        reduce_only: bool,
    ) -> Result<Order, ExchangeError> {
        if !self.constraints.price.is_valid(params.price) {
            return Err(ExchangeError::PriceGrid);
        }
        if !self.constraints.quantity.is_valid(params.quantity)
            || params.quantity.atoms() > self.max_quantity_atoms
        {
            return Err(ExchangeError::OrderSize);
        }
        if !self
            .constraints
            .meets_min_notional(params.price, params.quantity)
        {
            return Err(ExchangeError::MinimumNotional);
        }
        Ok(Order {
            a: self.asset,
            b: params.side == Side::Buy,
            p: decimal(params.price.atoms()),
            s: decimal(params.quantity.atoms()),
            r: reduce_only,
            t: OrderType {
                limit: Limit { tif: "Alo" },
            },
            c: owned_cloid(client_id)?,
        })
    }
}

fn owned_cloid(client_id: ClientOrderId) -> Result<String, ExchangeError> {
    if client_id.session_bits() == 0 {
        return Err(ExchangeError::ClientId);
    }
    Ok(client_id.to_hex())
}

fn decimal(atoms: u64) -> String {
    let whole = atoms / Price::SCALE;
    let fraction = atoms % Price::SCALE;
    if fraction == 0 {
        whole.to_string()
    } else {
        let fraction = format!("{fraction:06}");
        format!("{whole}.{}", fraction.trim_end_matches('0'))
    }
}

/// Field order forms part of the L1 signing protocol. Keep these structs in
/// SDK order. Serializing an intermediate JSON map would reorder fields.
#[derive(Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
enum WireAction {
    Order {
        orders: [Order; 1],
        grouping: &'static str,
    },
    Cancel {
        cancels: [Cancel; 1],
    },
    CancelByCloid {
        cancels: [CancelByCloid; 1],
    },
    // Fixture only. The order lifecycle model does not authorize venue modify.
    #[cfg(test)]
    Modify {
        oid: u64,
        order: Order,
    },
}

#[derive(Serialize)]
struct Order {
    a: u32,
    b: bool,
    p: String,
    s: String,
    r: bool,
    t: OrderType,
    c: String,
}

#[derive(Serialize)]
struct OrderType {
    limit: Limit,
}

#[derive(Serialize)]
struct Limit {
    tif: &'static str,
}

#[derive(Serialize)]
struct Cancel {
    a: u32,
    o: u64,
}

#[derive(Serialize)]
struct CancelByCloid {
    asset: u32,
    cloid: String,
}

pub struct Action(WireAction);

impl Action {
    pub fn canonical_bytes(&self) -> Result<Vec<u8>, ExchangeError> {
        rmp_serde::to_vec_named(&self.0).map_err(|_| ExchangeError::Serialization)
    }

    pub fn action_hash(
        &self,
        nonce: u64,
        expires_after: Option<u64>,
    ) -> Result<B256, ExchangeError> {
        let mut bytes = self.canonical_bytes()?;
        bytes.extend(nonce.to_be_bytes());
        bytes.push(0); // No vault or subaccount.
        if let Some(expires_after) = expires_after {
            bytes.push(0);
            bytes.extend(expires_after.to_be_bytes());
        }
        Ok(keccak256(bytes))
    }

    pub fn signing_digest(
        &self,
        _environment: TestnetSigning,
        nonce: u64,
        expires_after: Option<u64>,
    ) -> Result<B256, ExchangeError> {
        let agent = Agent {
            source: "b".into(),
            connectionId: self.action_hash(nonce, expires_after)?,
        };
        Ok(agent.eip712_signing_hash(&eip712_domain! {
            name: "Exchange",
            version: "1",
            chain_id: 1337,
            verifying_contract: alloy_primitives::Address::ZERO,
        }))
    }
}

/// Retain the key only in the signing owner. The supplied reader must be a
/// local secret provider or an inherited pipe. Read errors omit their source.
pub struct TestnetSigner {
    key: SigningKey,
    address: WalletAddress,
}

impl TestnetSigner {
    pub const fn address(&self) -> WalletAddress {
        self.address
    }

    pub fn read_from(
        mut source: impl Read,
        account: WalletAddress,
        expected_signer: WalletAddress,
    ) -> Result<Self, ExchangeError> {
        if account == expected_signer {
            return Err(ExchangeError::SignerMismatch);
        }
        // 0x + 64 hex digits + optional CRLF + one byte to detect excess.
        let mut input = Zeroizing::new([0u8; 69]);
        let mut length = 0;
        while length < input.len() {
            let count = source
                .read(&mut input[length..])
                .map_err(|_| ExchangeError::SecretRead)?;
            if count == 0 {
                break;
            }
            length += count;
        }
        let input = &input[..length];
        let input = input
            .strip_suffix(b"\r\n")
            .or_else(|| input.strip_suffix(b"\n"))
            .unwrap_or(input);
        let input = input.strip_prefix(b"0x").unwrap_or(input);
        let mut key = Zeroizing::new([0u8; 32]);
        hex::decode_to_slice(input, key.as_mut()).map_err(|_| ExchangeError::SecretFormat)?;
        let key = SigningKey::from_slice(key.as_ref()).map_err(|_| ExchangeError::SecretFormat)?;
        if WalletAddress::from_key(key.verifying_key()) != expected_signer {
            return Err(ExchangeError::SignerMismatch);
        }
        Ok(Self {
            key,
            address: expected_signer,
        })
    }

    pub fn sign(
        &self,
        environment: TestnetSigning,
        action: &Action,
        nonce: u64,
        expires_after: u64,
    ) -> Result<SignedAction, ExchangeError> {
        if expires_after <= nonce {
            return Err(ExchangeError::Nonce);
        }
        let digest = action.signing_digest(environment, nonce, Some(expires_after))?;
        let (signature, recovery) = self.key.sign_prehash_recoverable(digest.as_slice());
        let recovery = recovery.to_byte();
        if recovery > 1 {
            return Err(ExchangeError::Signature);
        }
        let bytes = signature.to_bytes();
        let signature = Signature {
            r: format!("{:#x}", U256::from_be_slice(&bytes[..32])),
            s: format!("{:#x}", U256::from_be_slice(&bytes[32..])),
            v: 27 + recovery,
        };
        let json = serde_json::to_vec(&Envelope {
            action: &action.0,
            nonce,
            signature,
            vault_address: None,
            expires_after,
        })
        .map_err(|_| ExchangeError::Serialization)?;
        Ok(SignedAction {
            bytes: Zeroizing::new(json),
            digest: digest.0,
            signer: self.address,
            nonce,
            expires_after,
        })
    }
}

#[derive(Serialize)]
struct Signature {
    r: String,
    s: String,
    v: u8,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Envelope<'a> {
    action: &'a WireAction,
    nonce: u64,
    signature: Signature,
    vault_address: Option<&'static str>,
    expires_after: u64,
}

/// An encoded request body, intentionally excluded from telemetry/journals.
pub struct SignedAction {
    bytes: Zeroizing<Vec<u8>>,
    digest: [u8; 32],
    signer: WalletAddress,
    nonce: u64,
    expires_after: u64,
}

impl SignedAction {
    pub fn as_bytes(&self) -> &[u8] {
        self.bytes.as_slice()
    }

    pub const fn digest(&self) -> [u8; 32] {
        self.digest
    }

    pub const fn signer(&self) -> WalletAddress {
        self.signer
    }

    pub fn matches(&self, action: &Action, nonce: u64, expires_after: u64) -> bool {
        self.nonce == nonce
            && self.expires_after == expires_after
            && action
                .signing_digest(TestnetSigning::testnet(), nonce, Some(expires_after))
                .is_ok_and(|digest| digest.0 == self.digest)
    }
}

pub(crate) const MAX_REPLY_BYTES: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ResponseEvidence {
    Resting(ExchangeOrderId),
    FilledHint(ExchangeOrderId),
    /// Correlated command success still needs final cumulative execution.
    CancelAcknowledged,
    /// Known per-order pre-admission rejection in a single-order response.
    PlacementRejected,
    Unknown,
}

#[derive(Deserialize)]
struct ReplyEnvelope<'a> {
    status: &'a str,
    #[serde(borrow)]
    response: Reply<'a>,
}

#[derive(Deserialize)]
struct Reply<'a> {
    #[serde(rename = "type")]
    kind: &'a str,
    #[serde(borrow)]
    data: ReplyData<'a>,
}

#[derive(Deserialize)]
struct ReplyData<'a> {
    #[serde(borrow)]
    statuses: [ReplyStatus<'a>; 1],
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
enum ReplyStatus<'a> {
    Resting(ReplyOrder),
    Filled(ReplyOrder),
    Error(&'a str),
    Success,
}

#[derive(Deserialize)]
struct ReplyOrder {
    oid: u64,
}

impl Action {
    pub fn classify_response(&self, http_status: u16, bytes: &[u8]) -> ResponseEvidence {
        if http_status != 200 || bytes.len() > MAX_REPLY_BYTES {
            return ResponseEvidence::Unknown;
        }
        self.decode_response(bytes)
            .unwrap_or(ResponseEvidence::Unknown)
    }

    pub(crate) fn decode_response(&self, bytes: &[u8]) -> Option<ResponseEvidence> {
        let reply = serde_json::from_slice::<ReplyEnvelope<'_>>(bytes).ok()?;
        if reply.status != "ok" {
            return Some(ResponseEvidence::Unknown);
        }
        let [status] = reply.response.data.statuses;
        Some(match (&self.0, reply.response.kind, status) {
            (WireAction::Order { .. }, "order", ReplyStatus::Resting(order)) => {
                ResponseEvidence::Resting(ExchangeOrderId::new(order.oid))
            }
            (WireAction::Order { .. }, "order", ReplyStatus::Filled(order)) => {
                ResponseEvidence::FilledHint(ExchangeOrderId::new(order.oid))
            }
            (WireAction::Order { .. }, "order", ReplyStatus::Error(detail))
                if explicit_placement_rejection(detail) =>
            {
                ResponseEvidence::PlacementRejected
            }
            (
                WireAction::Cancel { .. } | WireAction::CancelByCloid { .. },
                "cancel",
                ReplyStatus::Success,
            ) => ResponseEvidence::CancelAcknowledged,
            (WireAction::Order { .. }, "order", _)
            | (WireAction::Cancel { .. } | WireAction::CancelByCloid { .. }, "cancel", _) => {
                ResponseEvidence::Unknown
            }
            _ => return None,
        })
    }
}

fn explicit_placement_rejection(detail: &str) -> bool {
    [
        "Price must be divisible by tick size.",
        "Order must have minimum value of $10.",
        "Insufficient margin to place order.",
        "Reduce only order would increase position.",
        "Post only order would have immediately matched, bbo was ",
    ]
    .into_iter()
    .any(|reason| detail.starts_with(reason))
}

#[cfg(test)]
mod tests {
    use super::*;
    use k256::ecdsa::{RecoveryId, Signature};
    use mm_domain::Quantity;
    use serde::Deserialize;
    use serde_json::Value;

    fn setup() -> (InstrumentId, BtcActions, ClientOrderId) {
        let instrument = InstrumentId::new(1).unwrap();
        let asset = InstrumentMetadata {
            symbol: "BTC".into(),
            asset_index: 3,
            size_decimals: 5,
            universe_len: 4,
            response_bytes: 0,
            response_fingerprint: 0,
        };
        let actions = BtcActions::new(&asset, instrument, Notional::ZERO, 1_000).unwrap();
        let id = ClientOrderId::from_u128(0x0102_0304_0506_0708_1122_3344_5566_7788);
        (instrument, actions, id)
    }

    fn params(side: Side, price: u64, quantity: u64) -> OrderParams {
        OrderParams {
            side,
            price: Price::from_atoms(price).unwrap(),
            quantity: Quantity::from_atoms(quantity),
        }
    }

    #[derive(Deserialize)]
    struct Vector {
        name: String,
        nonce: u64,
        expires: Option<u64>,
        msgpack: String,
        action_hash: String,
        digest: String,
        signer: String,
    }

    #[test]
    fn official_sdk_signing_vectors() {
        let vectors: Vec<Vector> =
            serde_json::from_str(include_str!("../tests/fixtures/exchange-signing.json")).unwrap();
        let (instrument, actions, id) = setup();
        let environment = TestnetSigning::testnet();
        let buy = params(Side::Buy, 99_995 * Price::SCALE, 200);
        let sell = params(Side::Sell, 100_005 * Price::SCALE, 300);
        let account = WalletAddress::parse("0x1111111111111111111111111111111111111111").unwrap();
        // Public scalar 1 belongs exclusively to this offline test.
        let key = Zeroizing::new(format!("{:064x}\n", 1));
        for vector in &vectors {
            let action = match vector.name.as_str() {
                "buy" => actions.place(instrument, id, buy, false).unwrap(),
                "sell" => actions.place(instrument, id, sell, true).unwrap(),
                "modify-fixture" => Action(WireAction::Modify {
                    oid: 123_456,
                    order: actions.order(id, sell, true).unwrap(),
                }),
                "cancel" => actions
                    .cancel(instrument, ExchangeOrderId::new(123_456))
                    .unwrap(),
                "cancel-cloid" => actions.cancel_by_client(instrument, id).unwrap(),
                _ => panic!("unexpected fixture case"),
            };
            assert_eq!(
                hex::encode(action.canonical_bytes().unwrap()),
                vector.msgpack
            );
            assert_eq!(
                hex::encode(action.action_hash(vector.nonce, vector.expires).unwrap()),
                vector.action_hash,
                "{}",
                vector.name
            );
            let digest = action
                .signing_digest(environment, vector.nonce, vector.expires)
                .unwrap();
            assert_eq!(hex::encode(digest), vector.digest);
            let address = WalletAddress::parse(&vector.signer).unwrap();
            let signer = TestnetSigner::read_from(key.as_bytes(), account, address).unwrap();
            let (signature, recovery) = if let Some(expires) = vector.expires {
                let signed = signer
                    .sign(environment, &action, vector.nonce, expires)
                    .unwrap();
                let value: Value = serde_json::from_slice(signed.as_bytes()).unwrap();
                assert_eq!(value["nonce"].as_u64(), Some(vector.nonce));
                assert_eq!(value["expiresAfter"].as_u64(), Some(expires));
                assert_eq!(value.get("vaultAddress"), Some(&Value::Null));
                let scalar = |name| -> [u8; 32] {
                    let mut scalar = [0; 32];
                    let text = value["signature"][name].as_str().unwrap();
                    let digits = text.strip_prefix("0x").unwrap();
                    assert!(!digits.starts_with('0'));
                    hex::decode_to_slice(format!("{digits:0>64}"), &mut scalar).unwrap();
                    scalar
                };
                let signature = Signature::from_scalars(scalar("r"), scalar("s")).unwrap();
                let v = value["signature"]["v"].as_u64().unwrap() as u8;
                (signature, RecoveryId::from_byte(v - 27).unwrap())
            } else {
                signer.key.sign_prehash_recoverable(digest.as_slice())
            };
            let recovered =
                VerifyingKey::recover_from_prehash(digest.as_slice(), &signature, recovery)
                    .unwrap();
            assert_eq!(WalletAddress::from_key(&recovered), address);
        }
        assert_eq!(vectors.len(), 5);
    }

    #[test]
    fn refuses_environment_and_invalid_order_terms() {
        for (url, source) in [
            ("https://api.hyperliquid.xyz/exchange", "b"),
            (TESTNET_EXCHANGE_URL, "a"),
            ("https://api.hyperliquid-testnet.xyz/exchange/", "b"),
            ("http://api.hyperliquid-testnet.xyz/exchange", "b"),
        ] {
            assert!(matches!(
                TestnetSigning::validate(url, source),
                Err(ExchangeError::Environment)
            ));
        }
        assert!(TestnetSigning::validate(TESTNET_EXCHANGE_URL, "b").is_ok());
        let (instrument, actions, id) = setup();
        for (price, quantity, error) in [
            (99_995_100_000, 200, ExchangeError::PriceGrid),
            (99_995_000_000, 201, ExchangeError::OrderSize),
            (99_995_000_000, 1_010, ExchangeError::OrderSize),
            (99_995_000_000, 100, ExchangeError::MinimumNotional),
        ] {
            assert!(matches!(
                actions.place(instrument, id, params(Side::Buy, price, quantity), false),
                Err(actual) if actual == error
            ));
        }
    }

    #[test]
    fn response_indicates_unknown_or_correlated_evidence() {
        let (instrument, actions, id) = setup();
        let place = actions
            .place(
                instrument,
                id,
                params(Side::Buy, 99_995 * Price::SCALE, 200),
                false,
            )
            .unwrap();
        let cancel = actions.cancel_by_client(instrument, id).unwrap();
        let resting = br#"{"status":"ok","response":{"type":"order","data":{"statuses":[{"resting":{"oid":18}}]}}}"#;
        let filled = br#"{"status":"ok","response":{"type":"order","data":{"statuses":[{"filled":{"oid":18,"totalSz":"0.0002"}}]}}}"#;
        let reject = br#"{"status":"ok","response":{"type":"order","data":{"statuses":[{"error":"Post only order would have immediately matched, bbo was 99999"}]}}}"#;
        let canceled =
            br#"{"status":"ok","response":{"type":"cancel","data":{"statuses":["success"]}}}"#;
        let unknown = br#"{"status":"ok","response":{"type":"cancel","data":{"statuses":[{"error":"Order was never placed, already canceled, or filled."}]}}}"#;
        assert_eq!(
            place.classify_response(200, resting),
            ResponseEvidence::Resting(ExchangeOrderId::new(18))
        );
        assert_eq!(
            place.classify_response(200, filled),
            ResponseEvidence::FilledHint(ExchangeOrderId::new(18))
        );
        assert_eq!(
            place.classify_response(200, reject),
            ResponseEvidence::PlacementRejected
        );
        assert_eq!(
            cancel.classify_response(200, canceled),
            ResponseEvidence::CancelAcknowledged
        );
        assert_eq!(
            cancel.classify_response(200, unknown),
            ResponseEvidence::Unknown
        );
        assert_eq!(
            place.classify_response(200, canceled),
            ResponseEvidence::Unknown
        );
        assert_eq!(
            place.classify_response(429, resting),
            ResponseEvidence::Unknown
        );
        assert_eq!(
            place.classify_response(200, &resting[..20]),
            ResponseEvidence::Unknown
        );
    }
}
