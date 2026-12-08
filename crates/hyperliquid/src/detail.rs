//! Report-only decoding of venue order rows for operator audits (Lot
//! 08-C-R1). The engine path (`private`) classifies foreign rows by identity
//! only; an audit of manual activity also needs their sizes and the exact
//! venue status. Nothing in this module becomes an engine input: it returns
//! report values, never `ExecutionEvent`, `FundingEvent` or evidence.
//!
//! Decoding is tolerant where the engine path is strict: `triggered` and
//! undocumented statuses, trigger orders and undecodable sizes are reported
//! as such instead of failing the whole response. JSON shape errors still
//! fail.

use crate::account::{parse_cloid, price, quantity, side};
use crate::private::{
    CANCEL_STATUSES, Fault, OrderClass, Owner, REJECTED_STATUSES, classify_status,
};
use crate::scope::AccountScope;
use mm_domain::{ExchangeOrderId, Price, Quantity, Side};
use serde::Deserialize;

/// Venue status of an order row as reported.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VenueStatus {
    /// One of the documented strings, with its lifecycle class.
    Documented {
        name: &'static str,
        class: OrderClass,
    },
    /// Documented but unsupported by the engine (trigger orders).
    Triggered,
    /// Not in the documented list.
    Undocumented,
}

impl VenueStatus {
    pub fn classify(status: &str) -> Self {
        if status == "triggered" {
            return Self::Triggered;
        }
        let name = ["open", "filled"]
            .into_iter()
            .chain(CANCEL_STATUSES.iter().map(|(name, _)| *name))
            .chain(REJECTED_STATUSES)
            .find(|name| *name == status);
        match (name, classify_status(status)) {
            (Some(name), Ok(class)) => Self::Documented { name, class },
            _ => Self::Undocumented,
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Documented { name, .. } => name,
            Self::Triggered => "triggered",
            Self::Undocumented => "undocumented",
        }
    }

    pub const fn class(self) -> Option<OrderClass> {
        match self {
            Self::Documented { class, .. } => Some(class),
            _ => None,
        }
    }
}

/// One order row with every field an operator audit compares.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct OrderDetail {
    pub oid: ExchangeOrderId,
    /// Engine ownership under the scope's client-order namespace.
    pub owner: Owner,
    /// Whether the row carries a client order identifier at all.
    pub has_cloid: bool,
    /// Whether the row names the scope's instrument.
    pub instrument: bool,
    pub side: Side,
    /// Decoded only for the scope's instrument; `None` when undecodable.
    pub limit_price: Option<Price>,
    pub original: Option<Quantity>,
    pub remaining: Option<Quantity>,
    pub trigger: bool,
    pub reduce_only: bool,
    pub status: VenueStatus,
    pub placed_ms: u64,
    pub status_ms: u64,
}

impl OrderDetail {
    /// `original − remaining` when both decoded and consistent.
    pub fn cumulative(&self) -> Option<Quantity> {
        let (original, remaining) = (self.original?, self.remaining?);
        original
            .atoms()
            .checked_sub(remaining.atoms())
            .map(Quantity::from_atoms)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireOrder<'a> {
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
    #[serde(default)]
    reduce_only: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireOrderStatus<'a> {
    #[serde(borrow)]
    order: WireOrder<'a>,
    status: &'a str,
    status_timestamp: u64,
}

fn detail(wire: &WireOrderStatus<'_>, scope: &AccountScope) -> Result<OrderDetail, Fault> {
    let order = &wire.order;
    let owner = match order.cloid.map(parse_cloid) {
        Some(Ok(client)) if scope.owns(client) => Owner::Ours(client),
        _ => Owner::Foreign,
    };
    let instrument = order.coin == scope.coin;
    let decoded = |text| instrument.then(|| quantity(text).ok()).flatten();
    Ok(OrderDetail {
        oid: ExchangeOrderId::new(order.oid),
        owner,
        has_cloid: order.cloid.is_some(),
        instrument,
        side: side(order.side)?,
        limit_price: instrument.then(|| price(order.limit_px).ok()).flatten(),
        original: decoded(order.orig_sz),
        remaining: decoded(order.sz),
        trigger: order.is_trigger,
        reduce_only: order.reduce_only,
        status: VenueStatus::classify(wire.status),
        placed_ms: order.timestamp,
        status_ms: wire.status_timestamp,
    })
}

/// `historicalOrders` rows.
pub fn parse_order_details(body: &[u8], scope: &AccountScope) -> Result<Vec<OrderDetail>, Fault> {
    let rows: Vec<WireOrderStatus<'_>> = serde_json::from_slice(body).map_err(|_| Fault::Schema)?;
    rows.iter().map(|row| detail(row, scope)).collect()
}

/// `orderStatus` by venue order identifier. `None` is `unknownOid`. A row
/// for another order is a scope fault.
pub fn parse_status_detail(
    body: &[u8],
    scope: &AccountScope,
    oid: ExchangeOrderId,
) -> Result<Option<OrderDetail>, Fault> {
    #[derive(Deserialize)]
    struct Reply<'a> {
        status: &'a str,
        #[serde(borrow, default)]
        order: Option<WireOrderStatus<'a>>,
    }
    let reply: Reply<'_> = serde_json::from_slice(body).map_err(|_| Fault::Schema)?;
    match (reply.status, reply.order) {
        ("order", Some(order)) => {
            let row = detail(&order, scope)?;
            if row.oid != oid {
                return Err(Fault::Scope);
            }
            Ok(Some(row))
        }
        ("unknownOid", None) => Ok(None),
        _ => Err(Fault::Schema),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exchange::WalletAddress;
    use crate::private::CancelCause;
    use crate::scope::TradingAccount;
    use mm_domain::{CurrencyId, InstrumentId, SessionId};
    use serde_json::json;

    fn scope() -> AccountScope {
        AccountScope::btc_testnet(
            TradingAccount::new(
                WalletAddress::parse("0x1111111111111111111111111111111111111111").unwrap(),
            ),
            None,
            InstrumentId::new(1).unwrap(),
            10,
            SessionId::new(1).unwrap(),
            CurrencyId::new(1).unwrap(),
        )
        .unwrap()
    }

    fn row(oid: u64, coin: &str, status: &str, cloid: Option<&str>) -> serde_json::Value {
        let mut order = json!({"coin": coin, "side": "B", "limitPx": "90000.5", "sz": "0.0002",
            "oid": oid, "timestamp": 10, "origSz": "0.0005", "isTrigger": false,
            "reduceOnly": true, "orderType": "Limit", "tif": "Gtc"});
        if let Some(cloid) = cloid {
            order["cloid"] = json!(cloid);
        }
        json!({"order": order, "status": status, "statusTimestamp": 20})
    }

    #[test]
    fn foreign_rows_keep_sizes_and_statuses_without_engine_strictness() {
        let s = scope();
        let body = json!([
            row(1, "BTC", "canceled", None),
            row(2, "BTC", "triggered", None),
            row(3, "BTC", "somethingNew", None),
            row(4, "ETH", "filled", None),
            row(5, "BTC", "open", Some("0x00000000000000010000000000000009")),
            row(
                6,
                "BTC",
                "filled",
                Some("0x00000000000000020000000000000009")
            ),
        ])
        .to_string();
        let rows = parse_order_details(body.as_bytes(), &s).unwrap();
        assert_eq!(rows[0].owner, Owner::Foreign);
        assert!(!rows[0].has_cloid && rows[0].instrument && rows[0].reduce_only);
        assert_eq!(rows[0].original, Some(Quantity::from_atoms(500)));
        assert_eq!(rows[0].cumulative(), Some(Quantity::from_atoms(300)));
        assert_eq!(rows[0].limit_price, Price::from_atoms(90_000_500_000));
        assert_eq!(
            rows[0].status,
            VenueStatus::Documented {
                name: "canceled",
                class: OrderClass::Canceled(CancelCause::User)
            }
        );
        assert_eq!(rows[1].status, VenueStatus::Triggered);
        assert_eq!(rows[2].status, VenueStatus::Undocumented);
        assert!(!rows[3].instrument && rows[3].original.is_none());
        assert!(matches!(rows[4].owner, Owner::Ours(_)));
        assert_eq!(rows[5].owner, Owner::Foreign);
        assert!(rows[5].has_cloid);
        // Every documented string maps to a class; `triggered` does not.
        for name in [
            "open",
            "filled",
            "scheduledCancel",
            "perpMaxPositionRejected",
        ] {
            assert_eq!(VenueStatus::classify(name).name(), name);
            assert!(VenueStatus::classify(name).class().is_some());
        }
        assert!(parse_order_details(b"{}", &s).is_err());
    }

    #[test]
    fn status_by_oid_checks_the_identity() {
        let s = scope();
        let body = json!({"status": "order", "order": row(7, "BTC", "filled", None)}).to_string();
        let found = parse_status_detail(body.as_bytes(), &s, ExchangeOrderId::new(7)).unwrap();
        assert_eq!(found.unwrap().status.name(), "filled");
        assert_eq!(
            parse_status_detail(body.as_bytes(), &s, ExchangeOrderId::new(8)),
            Err(Fault::Scope)
        );
        let unknown = json!({"status": "unknownOid"}).to_string();
        assert_eq!(
            parse_status_detail(unknown.as_bytes(), &s, ExchangeOrderId::new(7)),
            Ok(None)
        );
    }
}
