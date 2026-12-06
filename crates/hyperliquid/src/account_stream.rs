//! A bounded user-address subscription session (Lot 08-C). Frames are
//! normalized into typed observations; raw JSON never leaves this module.
//! An address-scoped subscription is not an ownership proof, and no stream
//! carries a sequence number: a session's evidence is qualified only by
//! reconciliation.

use crate::account::{AccountError, scoped_user};
use crate::exchange::WalletAddress;
use crate::private::{
    AccountState, Fault, FillObservation, FundingObservation, OrderRow, Unsupported,
    WireClearinghouse, WireFill, WireFunding, WireOrderStatus, clearinghouse, fill, funding,
    order_status,
};
use crate::scope::AccountScope;
use crate::transport::{Connection, Connector, Frame};
use crate::wire::PING_MESSAGE;
use serde::Deserialize;
use serde_json::{json, value::RawValue};
use std::fmt;
use std::num::NonZeroU64;
use std::time::Duration;
use tokio::time::{Instant, timeout, timeout_at};

const SUBSCRIPTIONS: [&str; 5] = [
    "orderUpdates",
    "userFills",
    "userFundings",
    "allDexsClearinghouseState",
    "userEvents",
];
const READY: u8 = (1 << SUBSCRIPTIONS.len()) - 1;
const HEARTBEAT: Duration = Duration::from_secs(20);
const PONG: Duration = Duration::from_secs(5);
const MAX_EVENTS_PER_FRAME: usize = 2_000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StreamError {
    Transport,
    /// The caller's deadline elapsed.
    Deadline,
    /// No `pong` answered a heartbeat ping in time.
    Heartbeat,
    Frame,
    Subscription,
    Snapshot,
    Capacity,
    Account(AccountError),
    /// A frame that could not be normalized safely.
    Normalization(Fault),
}

impl From<AccountError> for StreamError {
    fn from(error: AccountError) -> Self {
        Self::Account(error)
    }
}

impl From<Fault> for StreamError {
    fn from(error: Fault) -> Self {
        Self::Normalization(error)
    }
}

impl fmt::Display for StreamError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{self:?}")
    }
}

impl std::error::Error for StreamError {}

/// One normalized frame.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Evidence {
    Orders(Vec<OrderRow>),
    Fills {
        snapshot: bool,
        rows: Vec<FillObservation>,
    },
    Funding {
        snapshot: bool,
        rows: Vec<FundingObservation>,
    },
    Account(AccountState),
    /// `userEvents` fills or funding: the same facts as `userFills` and
    /// `userFundings`. Counted, never applied a second time.
    UserEventDuplicate,
    /// `userEvents` non-user cancellations; `orderUpdates` carries the
    /// status with the cumulative quantity.
    NonUserCancel(usize),
}

/// Every message the session read or sent that carries no evidence. With
/// the evidence frames returned by [`UserSession::next`], these account for
/// every message on the connection.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ControlCounts {
    /// `subscriptionResponse` messages.
    pub acknowledgements: u64,
    /// `pong` channel replies to our pings.
    pub pongs: u64,
    /// WebSocket-level ping or pong frames from the server.
    pub transport_controls: u64,
    /// `{"method":"ping"}` messages sent.
    pub pings_sent: u64,
}

pub struct UserSession<C> {
    connection: C,
    control: ControlCounts,
    user: WalletAddress,
    scope: AccountScope,
    id: NonZeroU64,
    acknowledged: u8,
    fills_snapshot: bool,
    funding_snapshot: bool,
    account_snapshot: bool,
    next_heartbeat: Instant,
    pong_deadline: Option<Instant>,
    failed: bool,
}

impl<C: Connection> UserSession<C> {
    pub async fn connect(
        connector: &mut impl Connector<Connection = C>,
        scope: AccountScope,
        id: NonZeroU64,
        deadline: Instant,
    ) -> Result<Self, StreamError> {
        let mut connection = timeout_at(deadline, connector.connect())
            .await
            .map_err(|_| StreamError::Deadline)?
            .map_err(|_| StreamError::Transport)?;
        let user = scope.account.address();
        let user_text = user.to_string();
        for kind in SUBSCRIPTIONS {
            let text = json!({
                "method": "subscribe",
                "subscription": {"type": kind, "user": user_text}
            })
            .to_string();
            timeout_at(deadline, connection.send_text(text.into()))
                .await
                .map_err(|_| StreamError::Deadline)?
                .map_err(|_| StreamError::Transport)?;
        }
        Ok(Self {
            connection,
            control: ControlCounts::default(),
            user,
            scope,
            id,
            acknowledged: 0,
            fills_snapshot: false,
            funding_snapshot: false,
            account_snapshot: false,
            next_heartbeat: Instant::now() + HEARTBEAT,
            pong_deadline: None,
            failed: false,
        })
    }

    pub const fn id(&self) -> NonZeroU64 {
        self.id
    }

    pub const fn control(&self) -> ControlCounts {
        self.control
    }

    pub const fn has_initial_evidence(&self) -> bool {
        !self.failed
            && self.acknowledged == READY
            && self.fills_snapshot
            && self.funding_snapshot
            && self.account_snapshot
    }

    pub async fn next(&mut self, deadline: Instant) -> Result<Option<Evidence>, StreamError> {
        if self.failed {
            return Err(StreamError::Transport);
        }
        let result = self.read_next(deadline).await;
        if result.is_err() {
            self.failed = true;
        }
        result
    }

    async fn read_next(&mut self, deadline: Instant) -> Result<Option<Evidence>, StreamError> {
        let now = Instant::now();
        if now >= deadline {
            return Err(StreamError::Deadline);
        }
        if self.pong_deadline.is_some_and(|pong| now >= pong) {
            return Err(StreamError::Heartbeat);
        }
        if self.pong_deadline.is_none() && now >= self.next_heartbeat {
            return self.ping(deadline).await;
        }
        let wake = self
            .pong_deadline
            .unwrap_or(self.next_heartbeat)
            .min(deadline);
        match timeout_at(wake, self.connection.next_frame()).await {
            Ok(Ok(Frame::Text(text))) => self.decode(&text),
            Ok(Ok(Frame::Ping | Frame::Pong)) => {
                self.control.transport_controls += 1;
                Ok(None)
            }
            Ok(Ok(Frame::Binary)) => Err(StreamError::Frame),
            Ok(Ok(Frame::Close) | Err(_)) => Err(StreamError::Transport),
            Err(_) if wake == deadline => Err(StreamError::Deadline),
            Err(_) if self.pong_deadline.is_some() => Err(StreamError::Heartbeat),
            Err(_) => self.ping(deadline).await,
        }
    }

    async fn ping(&mut self, deadline: Instant) -> Result<Option<Evidence>, StreamError> {
        let pong = (Instant::now() + PONG).min(deadline);
        self.pong_deadline = Some(pong);
        timeout_at(pong, self.connection.send_text(PING_MESSAGE.into()))
            .await
            .map_err(|_| StreamError::Deadline)?
            .map_err(|_| StreamError::Transport)?;
        self.control.pings_sent += 1;
        Ok(None)
    }

    pub async fn close(mut self) {
        let _ = timeout(Duration::from_secs(1), self.connection.close()).await;
    }

    fn decode(&mut self, text: &str) -> Result<Option<Evidence>, StreamError> {
        let envelope: Envelope<'_> = serde_json::from_str(text).map_err(|_| StreamError::Frame)?;
        if envelope.channel == "pong" {
            if self.pong_deadline.take().is_none() {
                return Err(StreamError::Frame);
            }
            self.next_heartbeat = Instant::now() + HEARTBEAT;
            self.control.pongs += 1;
            return Ok(None);
        }
        let data = envelope.data.ok_or(StreamError::Frame)?;
        match envelope.channel {
            "subscriptionResponse" => {
                let ack: Ack<'_> = decode(data)?;
                if ack.method != "subscribe" {
                    return Err(StreamError::Subscription);
                }
                scoped_user(ack.subscription.user, self.user)?;
                let index = SUBSCRIPTIONS
                    .iter()
                    .position(|kind| *kind == ack.subscription.kind)
                    .ok_or(StreamError::Subscription)?;
                if self.acknowledged & (1 << index) != 0 {
                    return Err(StreamError::Subscription);
                }
                self.acknowledged |= 1 << index;
                self.control.acknowledgements += 1;
                Ok(None)
            }
            "orderUpdates" => {
                let rows: Vec<WireOrderStatus<'_>> = decode(data)?;
                check_count(&rows)?;
                Ok(Some(Evidence::Orders(
                    rows.iter()
                        .map(|row| order_status(row, &self.scope))
                        .collect::<Result<_, _>>()?,
                )))
            }
            "userFills" => {
                let message: Fills<'_> = decode(data)?;
                scoped_user(message.user, self.user)?;
                let snapshot = observe_snapshot(&mut self.fills_snapshot, message.is_snapshot)?;
                check_count(&message.fills)?;
                Ok(Some(Evidence::Fills {
                    snapshot,
                    rows: message
                        .fills
                        .iter()
                        .map(|row| fill(row, &self.scope))
                        .collect::<Result<_, _>>()?,
                }))
            }
            "userFundings" => {
                let message: Fundings<'_> = decode(data)?;
                scoped_user(message.user, self.user)?;
                let snapshot = observe_snapshot(&mut self.funding_snapshot, message.is_snapshot)?;
                check_count(&message.fundings)?;
                Ok(Some(Evidence::Funding {
                    snapshot,
                    rows: message
                        .fundings
                        .iter()
                        .map(|row| funding(row, &self.scope))
                        .collect::<Result<_, _>>()?,
                }))
            }
            "allDexsClearinghouseState" => {
                let message: Accounts<'_> = decode(data)?;
                scoped_user(message.user, self.user)?;
                check_count(&message.clearinghouse_states)?;
                let mut native = None;
                let mut foreign = 0u32;
                for (dex, wire) in &message.clearinghouse_states {
                    let state = clearinghouse(wire, &self.scope)?;
                    if dex.is_empty() {
                        if native.replace(state).is_some() {
                            return Err(StreamError::Frame);
                        }
                    } else {
                        foreign = foreign
                            .checked_add(state.foreign_positions)
                            .and_then(|count| {
                                count.checked_add(u32::from(state.position.atoms() != 0))
                            })
                            .ok_or(StreamError::Capacity)?;
                    }
                }
                let mut state = native.ok_or(StreamError::Frame)?;
                state.foreign_positions = state
                    .foreign_positions
                    .checked_add(foreign)
                    .ok_or(StreamError::Capacity)?;
                self.account_snapshot = true;
                Ok(Some(Evidence::Account(state)))
            }
            "user" => {
                let event: UserEvent<'_> = decode(data)?;
                let varieties = [
                    event.fills.is_some(),
                    event.funding.is_some(),
                    event.liquidation.is_some(),
                    event.non_user_cancel.is_some(),
                ];
                if varieties.into_iter().filter(|present| *present).count() != 1 {
                    return Err(StreamError::Frame);
                }
                if event.liquidation.is_some() {
                    return Err(Fault::Unsupported(Unsupported::Liquidation).into());
                }
                if let Some(cancels) = event.non_user_cancel {
                    let rows: Vec<&RawValue> = decode(cancels)?;
                    check_count(&rows)?;
                    return Ok(Some(Evidence::NonUserCancel(rows.len())));
                }
                Ok(Some(Evidence::UserEventDuplicate))
            }
            _ => Err(StreamError::Frame),
        }
    }
}

fn check_count<T>(rows: &[T]) -> Result<(), StreamError> {
    if rows.len() > MAX_EVENTS_PER_FRAME {
        Err(StreamError::Capacity)
    } else {
        Ok(())
    }
}

fn observe_snapshot(seen: &mut bool, incoming: Option<bool>) -> Result<bool, StreamError> {
    let snapshot = incoming.unwrap_or(false);
    if snapshot == *seen {
        return Err(StreamError::Snapshot);
    }
    *seen = true;
    Ok(snapshot)
}

fn decode<'a, T: Deserialize<'a>>(data: &'a RawValue) -> Result<T, StreamError> {
    serde_json::from_str(data.get()).map_err(|_| StreamError::Frame)
}

#[derive(Deserialize)]
struct Envelope<'a> {
    channel: &'a str,
    #[serde(borrow)]
    data: Option<&'a RawValue>,
}

#[derive(Deserialize)]
struct Ack<'a> {
    method: &'a str,
    #[serde(borrow)]
    subscription: Subscription<'a>,
}

#[derive(Deserialize)]
struct Subscription<'a> {
    #[serde(rename = "type")]
    kind: &'a str,
    user: &'a str,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Fills<'a> {
    user: &'a str,
    is_snapshot: Option<bool>,
    #[serde(borrow)]
    fills: Vec<WireFill<'a>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Fundings<'a> {
    user: &'a str,
    is_snapshot: Option<bool>,
    #[serde(borrow)]
    fundings: Vec<WireFunding<'a>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Accounts<'a> {
    user: &'a str,
    #[serde(borrow)]
    clearinghouse_states: Vec<(&'a str, WireClearinghouse<'a>)>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UserEvent<'a> {
    #[serde(borrow)]
    fills: Option<&'a RawValue>,
    #[serde(borrow)]
    funding: Option<&'a RawValue>,
    #[serde(borrow)]
    liquidation: Option<&'a RawValue>,
    #[serde(borrow)]
    non_user_cancel: Option<&'a RawValue>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::{TransportError, Utf8Bytes};
    use std::collections::VecDeque;

    struct Mock(Option<MockConnection>);

    struct MockConnection {
        sent: Vec<Value>,
        frames: VecDeque<Frame>,
    }

    use serde_json::Value;

    impl Connector for Mock {
        type Connection = MockConnection;

        async fn connect(&mut self) -> Result<Self::Connection, TransportError> {
            self.0.take().ok_or(TransportError::Closed)
        }
    }

    impl Connection for MockConnection {
        async fn send_text(&mut self, text: Utf8Bytes) -> Result<(), TransportError> {
            self.sent.push(serde_json::from_str(&text).unwrap());
            Ok(())
        }

        async fn next_frame(&mut self) -> Result<Frame, TransportError> {
            self.frames.pop_front().ok_or(TransportError::Closed)
        }

        async fn close(&mut self) {}
    }

    /// A server that never sends anything.
    struct Silent;

    impl Connection for Silent {
        async fn send_text(&mut self, _: Utf8Bytes) -> Result<(), TransportError> {
            Ok(())
        }

        async fn next_frame(&mut self) -> Result<Frame, TransportError> {
            std::future::pending().await
        }

        async fn close(&mut self) {}
    }

    struct SilentConnector;

    impl Connector for SilentConnector {
        type Connection = Silent;

        async fn connect(&mut self) -> Result<Self::Connection, TransportError> {
            Ok(Silent)
        }
    }

    #[tokio::test(start_paused = true)]
    async fn missing_pong_is_a_heartbeat_fault_distinct_from_the_deadline() {
        let far = Instant::now() + Duration::from_secs(600);
        let mut session = UserSession::connect(&mut SilentConnector, scope(), NonZeroU64::MIN, far)
            .await
            .unwrap();
        // The heartbeat sends a ping after 20 s of silence.
        assert_eq!(session.next(far).await, Ok(None));
        assert_eq!(session.control().pings_sent, 1);
        assert_eq!(session.next(far).await, Err(StreamError::Heartbeat));
        let near = Instant::now() + Duration::from_secs(3);
        let mut session =
            UserSession::connect(&mut SilentConnector, scope(), NonZeroU64::MIN, near)
                .await
                .unwrap();
        assert_eq!(session.next(near).await, Err(StreamError::Deadline));
        assert_eq!(session.control().pings_sent, 0);
    }

    const USER: &str = "0x1111111111111111111111111111111111111111";

    fn scope() -> AccountScope {
        AccountScope::btc_testnet(
            crate::scope::TradingAccount::new(WalletAddress::parse(USER).unwrap()),
            None,
            mm_domain::InstrumentId::new(1).unwrap(),
            10,
            mm_domain::SessionId::new(7).unwrap(),
            mm_domain::CurrencyId::new(1).unwrap(),
        )
        .unwrap()
    }

    fn frame(channel: &str, data: Value) -> Frame {
        Frame::Text(json!({"channel": channel, "data": data}).to_string().into())
    }

    #[tokio::test]
    async fn session_requires_scoped_acks_and_explicit_initial_snapshots() {
        let mut frames = VecDeque::new();
        frames.push_back(frame(
            "userFills",
            json!({"user": USER, "isSnapshot": true, "fills": []}),
        ));
        for kind in SUBSCRIPTIONS {
            frames.push_back(frame(
                "subscriptionResponse",
                json!({
                    "method": "subscribe", "subscription": {"type": kind, "user": USER}
                }),
            ));
        }
        frames.push_back(frame(
            "userFundings",
            json!({
                "user": USER, "isSnapshot": true, "fundings": []
            }),
        ));
        frames.push_back(frame(
            "allDexsClearinghouseState",
            json!({
                "user": USER, "clearinghouseStates": [["", {
                    "marginSummary": {"accountValue": "10", "totalMarginUsed": "0"},
                    "crossMaintenanceMarginUsed": "0",
                    "withdrawable": "10", "assetPositions": []
                }]]
            }),
        ));
        let mut mock = Mock(Some(MockConnection {
            sent: vec![],
            frames,
        }));
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut session = UserSession::connect(&mut mock, scope(), NonZeroU64::MIN, deadline)
            .await
            .unwrap();
        assert_eq!(session.connection.sent.len(), 5);
        assert!(matches!(
            session.next(deadline).await.unwrap(),
            Some(Evidence::Fills { snapshot: true, .. })
        ));
        for _ in 0..6 {
            assert!(!session.has_initial_evidence());
            session.next(deadline).await.unwrap();
        }
        assert!(!session.has_initial_evidence());
        assert!(matches!(
            session.next(deadline).await.unwrap(),
            Some(Evidence::Account(_))
        ));
        assert!(session.has_initial_evidence());
        assert_eq!(
            session.control(),
            ControlCounts {
                acknowledgements: 5,
                ..ControlCounts::default()
            }
        );
        assert_eq!(
            session.next(deadline).await.err(),
            Some(StreamError::Transport)
        );
        assert!(!session.has_initial_evidence());
    }

    #[tokio::test]
    async fn wrong_account_or_missing_initial_snapshot_invalidates_continuity() {
        for (user, error) in [
            (
                "0x2222222222222222222222222222222222222222",
                StreamError::Account(AccountError::Scope),
            ),
            (USER, StreamError::Snapshot),
        ] {
            let frames = VecDeque::from([frame(
                "userFills",
                json!({
                    "user": user, "isSnapshot": false, "fills": []
                }),
            )]);
            let mut mock = Mock(Some(MockConnection {
                sent: vec![],
                frames,
            }));
            let deadline = Instant::now() + Duration::from_secs(2);
            let mut session = UserSession::connect(&mut mock, scope(), NonZeroU64::MIN, deadline)
                .await
                .unwrap();
            assert_eq!(session.next(deadline).await.err(), Some(error));
            assert_eq!(
                session.next(deadline).await.err(),
                Some(StreamError::Transport)
            );
            assert!(!session.has_initial_evidence());
        }
    }

    /// RUSTSEC-2026-0649/0650: a borrowed payload holding the private
    /// serde_json key is refused before any channel is interpreted, so the
    /// session reports a frame fault.
    #[test]
    fn frames_holding_the_private_raw_value_key_are_refused() {
        let token = "$serde_json::private::RawValue";
        for data in [
            json!({ token: "1" }),
            json!({"user": USER, "fills": [{ token: "1, \"oid\": 1" }]}),
        ] {
            let frame = json!({"channel": "userFills", "data": data}).to_string();
            assert!(
                serde_json::from_str::<Envelope<'_>>(&frame).is_err(),
                "{frame}"
            );
        }
        let frame = json!({"channel": "userFills", "data": {"user": token}}).to_string();
        assert!(serde_json::from_str::<Envelope<'_>>(&frame).is_ok());
    }
}
