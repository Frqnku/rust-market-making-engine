//! Typed account-data info requests with documented weights and a local
//! weight budget (Lot 08-C, specification section 10). The source is a
//! trait so acquisition runs against simulated transport offline.

use crate::scope::{Network, TradingAccount};
use mm_domain::{ClientOrderId, ExchangeOrderId};
use serde_json::json;
use std::fmt;
use std::time::Duration;

/// Response body limit (documented pages hold at most 2,000 rows).
pub const BODY_LIMIT: u64 = 4 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InfoRequest {
    Abstraction,
    Clearinghouse,
    OpenOrders,
    HistoricalOrders,
    OrderStatus(ClientOrderId),
    /// `orderStatus` by venue order identifier (operator reports only).
    OrderStatusByOid(ExchangeOrderId),
    FillsByTime {
        start_ms: u64,
        end_ms: u64,
    },
    Funding {
        start_ms: u64,
        end_ms: u64,
    },
}

impl InfoRequest {
    pub fn body(&self, account: TradingAccount) -> Vec<u8> {
        let user = account.address().to_string();
        let value = match *self {
            Self::Abstraction => json!({"type": "userAbstraction", "user": user}),
            Self::Clearinghouse => json!({"type": "clearinghouseState", "user": user}),
            Self::OpenOrders => json!({"type": "frontendOpenOrders", "user": user}),
            Self::HistoricalOrders => json!({"type": "historicalOrders", "user": user}),
            Self::OrderStatus(client) => json!({
                "type": "orderStatus", "user": user, "oid": format!("0x{:032x}", client.as_u128())
            }),
            Self::OrderStatusByOid(oid) => json!({
                "type": "orderStatus", "user": user, "oid": oid.get()
            }),
            Self::FillsByTime { start_ms, end_ms } => json!({
                "type": "userFillsByTime", "user": user, "startTime": start_ms,
                "endTime": end_ms, "aggregateByTime": false
            }),
            Self::Funding { start_ms, end_ms } => json!({
                "type": "userFunding", "user": user, "startTime": start_ms, "endTime": end_ms
            }),
        };
        serde_json::to_vec(&value).expect("static request shape")
    }

    /// Documented base weight.
    pub const fn weight(&self) -> u32 {
        match self {
            Self::Clearinghouse | Self::OrderStatus(_) | Self::OrderStatusByOid(_) => 2,
            _ => 20,
        }
    }

    /// Whether the response adds one weight per 20 rows.
    pub const fn weighs_rows(&self) -> bool {
        matches!(
            self,
            Self::HistoricalOrders | Self::FillsByTime { .. } | Self::Funding { .. }
        )
    }

    pub const fn name(&self) -> &'static str {
        match self {
            Self::Abstraction => "userAbstraction",
            Self::Clearinghouse => "clearinghouseState",
            Self::OpenOrders => "frontendOpenOrders",
            Self::HistoricalOrders => "historicalOrders",
            Self::OrderStatus(_) | Self::OrderStatusByOid(_) => "orderStatus",
            Self::FillsByTime { .. } => "userFillsByTime",
            Self::Funding { .. } => "userFunding",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SourceError {
    /// Connect, TLS, timeout or body read.
    Transport,
    /// HTTP 429.
    RateLimited,
    /// Any other non-200 status.
    Http(u16),
}

impl fmt::Display for SourceError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{self:?}")
    }
}

impl std::error::Error for SourceError {}

/// One blocking request/response exchange with the info endpoint.
pub trait InfoSource {
    fn post(&mut self, body: &[u8]) -> Result<Vec<u8>, SourceError>;
}

/// HTTPS info client: no redirects, no proxy, bounded body, deadline.
pub struct HttpInfo {
    agent: ureq::Agent,
    url: &'static str,
}

impl HttpInfo {
    pub fn new(network: Network, timeout: Duration) -> Self {
        Self {
            agent: ureq::Agent::config_builder()
                .timeout_global(Some(timeout))
                .max_redirects(0)
                .max_redirects_will_error(false)
                .https_only(true)
                .http_status_as_error(false)
                .proxy(None)
                .build()
                .into(),
            url: network.info_url(),
        }
    }
}

impl InfoSource for HttpInfo {
    fn post(&mut self, body: &[u8]) -> Result<Vec<u8>, SourceError> {
        let mut response = self
            .agent
            .post(self.url)
            .header("Content-Type", "application/json")
            .send(body)
            .map_err(|_| SourceError::Transport)?;
        match response.status().as_u16() {
            200 => {}
            429 => return Err(SourceError::RateLimited),
            status => return Err(SourceError::Http(status)),
        }
        response
            .body_mut()
            .with_config()
            .limit(BODY_LIMIT)
            .read_to_vec()
            .map_err(|_| SourceError::Transport)
    }
}

/// Local refusal: the request would exceed the weight budget.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BudgetExhausted {
    /// Wall milliseconds at which the window resets.
    pub retry_at_ms: u64,
}

/// Fixed-window weight ledger. Charged before a request is sent; row
/// weight is charged after the response and saturates the window.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RequestBudget {
    per_window: u32,
    window_ms: u64,
    window_start_ms: u64,
    used: u32,
}

/// Half of the documented 1,200 weight per minute per IP.
pub const DEFAULT_WEIGHT_PER_MINUTE: u32 = 600;

impl RequestBudget {
    pub const fn new(per_window: u32, window_ms: u64) -> Self {
        Self {
            per_window,
            window_ms,
            window_start_ms: 0,
            used: 0,
        }
    }

    fn roll(&mut self, now_ms: u64) {
        // A clock that moves backwards never resets the window early.
        if now_ms >= self.window_start_ms.saturating_add(self.window_ms) {
            self.window_start_ms = now_ms;
            self.used = 0;
        }
    }

    pub fn charge(&mut self, now_ms: u64, request: &InfoRequest) -> Result<(), BudgetExhausted> {
        self.roll(now_ms);
        let next = self.used.saturating_add(request.weight());
        if next > self.per_window {
            return Err(BudgetExhausted {
                retry_at_ms: self.window_start_ms.saturating_add(self.window_ms),
            });
        }
        self.used = next;
        Ok(())
    }

    pub fn charge_rows(&mut self, now_ms: u64, request: &InfoRequest, rows: usize) {
        if request.weighs_rows() {
            self.roll(now_ms);
            let extra = u32::try_from(rows.div_ceil(20)).unwrap_or(u32::MAX);
            self.used = self.used.saturating_add(extra).min(self.per_window);
        }
    }

    pub const fn used(&self) -> u32 {
        self.used
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exchange::WalletAddress;
    use mm_domain::SessionId;

    #[test]
    fn requests_match_documented_bodies_and_weights() {
        let account = TradingAccount::new(
            WalletAddress::parse("0x1111111111111111111111111111111111111111").unwrap(),
        );
        let client = ClientOrderId::new(SessionId::new(1).unwrap(), 2);
        let body: serde_json::Value =
            serde_json::from_slice(&InfoRequest::OrderStatus(client).body(account)).unwrap();
        assert_eq!(body["oid"], "0x00000000000000010000000000000002");
        assert_eq!(body["user"], "0x1111111111111111111111111111111111111111");
        let body: serde_json::Value = serde_json::from_slice(
            &InfoRequest::FillsByTime {
                start_ms: 5,
                end_ms: 9,
            }
            .body(account),
        )
        .unwrap();
        assert_eq!(body["type"], "userFillsByTime");
        assert_eq!(body["aggregateByTime"], false);
        assert_eq!(InfoRequest::Clearinghouse.weight(), 2);
        assert_eq!(InfoRequest::OpenOrders.weight(), 20);
        assert!(InfoRequest::HistoricalOrders.weighs_rows());
        assert!(!InfoRequest::OrderStatus(client).weighs_rows());
        let by_oid = InfoRequest::OrderStatusByOid(ExchangeOrderId::new(77));
        let body: serde_json::Value = serde_json::from_slice(&by_oid.body(account)).unwrap();
        assert_eq!(body["type"], "orderStatus");
        assert_eq!(body["oid"], 77);
        assert_eq!(by_oid.weight(), 2);
        assert!(!by_oid.weighs_rows());
    }

    #[test]
    fn budget_refuses_before_sending_and_resets_per_window() {
        let mut budget = RequestBudget::new(42, 60_000);
        assert_eq!(budget.charge(0, &InfoRequest::OpenOrders), Ok(()));
        assert_eq!(budget.charge(1, &InfoRequest::OpenOrders), Ok(()));
        assert_eq!(budget.charge(2, &InfoRequest::Clearinghouse), Ok(()));
        assert_eq!(
            budget.charge(3, &InfoRequest::Clearinghouse),
            Err(BudgetExhausted {
                retry_at_ms: 60_000
            })
        );
        budget.charge_rows(4, &InfoRequest::HistoricalOrders, 2_000);
        assert_eq!(budget.used(), 42);
        assert_eq!(budget.charge(60_000, &InfoRequest::OpenOrders), Ok(()));
        assert_eq!(budget.used(), 20);
    }
}
