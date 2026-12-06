//! Evidence assembly for reconciliation (Lot 08-C, specification sections
//! 6 and 7). Cold path: identity ledgers, history pagination with an
//! explicit completeness assessment, snapshot comparison and candidate
//! construction. A complete window is not a continuity proof, and the
//! candidate is always `VenueObserved`.

use crate::private::{
    FillObservation, FillRow, FundingObservation, FundingRow, OrderClass, OrderRow, Owner,
};
use crate::scope::AccountScope;
use mm_domain::{
    ClientOrderId, ExchangeOrderId, ExecutionId, FundingId, ReportedStatus, Side, SignedQuantity,
};
use mm_engine::{
    AccountHistory, HistoryExecution, HistoryProvenance, ReconciliationEvidence, ReportedOrder,
};
use std::collections::{BTreeMap, BTreeSet};

/// Default ledger capacity in rows. Reaching it makes the history
/// incomplete; rows are never dropped to fit.
pub const DEFAULT_LEDGER_ROWS: usize = 16_384;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Inserted {
    New,
    /// Same identity, identical payload.
    Duplicate,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LedgerError {
    /// Same identity, different payload.
    Conflict,
    Capacity,
}

/// Fills of one account scope keyed by `(oid, tid)`, with foreign-coin
/// identities kept apart. Bounded.
#[derive(Clone, Debug)]
pub struct FillLedger {
    rows: BTreeMap<ExecutionId, FillRow>,
    foreign: BTreeSet<(u64, u64)>,
    capacity: usize,
}

impl FillLedger {
    pub fn new(capacity: usize) -> Self {
        Self {
            rows: BTreeMap::new(),
            foreign: BTreeSet::new(),
            capacity,
        }
    }

    pub fn len(&self) -> usize {
        self.rows.len() + self.foreign.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn foreign(&self) -> usize {
        self.foreign.len()
    }

    pub fn rows(&self) -> impl Iterator<Item = &FillRow> {
        self.rows.values()
    }

    pub fn get(&self, id: ExecutionId) -> Option<&FillRow> {
        self.rows.get(&id)
    }

    pub fn insert(&mut self, row: FillObservation) -> Result<Inserted, LedgerError> {
        match row {
            FillObservation::Instrument(row) => match self.rows.get(&row.execution_id()) {
                Some(prior) if *prior == row => Ok(Inserted::Duplicate),
                Some(_) => Err(LedgerError::Conflict),
                None if self.len() >= self.capacity => Err(LedgerError::Capacity),
                None => {
                    self.rows.insert(row.execution_id(), row);
                    Ok(Inserted::New)
                }
            },
            FillObservation::Foreign { oid, tid, .. } => {
                if self.foreign.contains(&(oid.get(), tid)) {
                    Ok(Inserted::Duplicate)
                } else if self.len() >= self.capacity {
                    Err(LedgerError::Capacity)
                } else {
                    self.foreign.insert((oid.get(), tid));
                    Ok(Inserted::New)
                }
            }
        }
    }
}

/// Funding settlements keyed by time, foreign coins kept apart. Bounded.
#[derive(Clone, Debug)]
pub struct FundingLedger {
    rows: BTreeMap<u64, FundingRow>,
    foreign: BTreeSet<u64>,
    capacity: usize,
}

impl FundingLedger {
    pub fn new(capacity: usize) -> Self {
        Self {
            rows: BTreeMap::new(),
            foreign: BTreeSet::new(),
            capacity,
        }
    }

    pub fn len(&self) -> usize {
        self.rows.len() + self.foreign.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn foreign(&self) -> usize {
        self.foreign.len()
    }

    pub fn rows(&self) -> impl Iterator<Item = &FundingRow> {
        self.rows.values()
    }

    pub fn insert(&mut self, row: FundingObservation) -> Result<Inserted, LedgerError> {
        match row {
            FundingObservation::Instrument(row) => match self.rows.get(&row.time_ms) {
                Some(prior) if *prior == row => Ok(Inserted::Duplicate),
                Some(_) => Err(LedgerError::Conflict),
                None if self.len() >= self.capacity => Err(LedgerError::Capacity),
                None => {
                    self.rows.insert(row.time_ms, row);
                    Ok(Inserted::New)
                }
            },
            FundingObservation::Foreign { time_ms } => {
                if self.foreign.contains(&time_ms) {
                    Ok(Inserted::Duplicate)
                } else if self.len() >= self.capacity {
                    Err(LedgerError::Capacity)
                } else {
                    self.foreign.insert(time_ms);
                    Ok(Inserted::New)
                }
            }
        }
    }
}

/// How one paginated window is read and when it is complete.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WindowPolicy {
    /// A page with at least this many rows may be truncated.
    pub page_limit: usize,
    pub max_pages: u32,
    /// Distinct rows at or above which retention may hide the oldest rows.
    pub retention_limit: Option<usize>,
}

/// Fills: the generic 500-row rule decides possible truncation, and 9,000
/// distinct rows leave a 1,000-row margin under the 10,000 retained fills.
pub const FILL_WINDOW: WindowPolicy = WindowPolicy {
    page_limit: 500,
    max_pages: 64,
    retention_limit: Some(9_000),
};

/// Funding: the generic 500-row rule. Retention is not documented.
pub const FUNDING_WINDOW: WindowPolicy = WindowPolicy {
    page_limit: 500,
    max_pages: 64,
    retention_limit: None,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Incomplete {
    /// A full page held a single millisecond: the cursor cannot advance.
    NonProgressing,
    PageBudget,
    Retention,
    Capacity,
    Conflict,
    /// A row outside the requested range.
    Scope,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WindowState {
    /// The next request is `[cursor, end]`.
    Open,
    /// Every row the venue returned for `[start, end]` is in the ledger.
    Complete,
    Incomplete(Incomplete),
}

/// One time range `[start, end]`, both inclusive, read page by page.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HistoryWindow {
    pub start: u64,
    pub end: u64,
    cursor: u64,
    pages: u32,
    state: WindowState,
    policy: WindowPolicy,
}

impl HistoryWindow {
    pub fn new(start: u64, end: u64, policy: WindowPolicy) -> Self {
        Self {
            start,
            end,
            cursor: start,
            pages: 0,
            state: if start > end {
                WindowState::Incomplete(Incomplete::Scope)
            } else {
                WindowState::Open
            },
            policy,
        }
    }

    pub const fn state(&self) -> WindowState {
        self.state
    }

    pub const fn pages(&self) -> u32 {
        self.pages
    }

    /// The next request, while the window is open.
    pub fn request(&self) -> Option<(u64, u64)> {
        (self.state == WindowState::Open).then_some((self.cursor, self.end))
    }

    fn fail(&mut self, reason: Incomplete) -> WindowState {
        self.state = WindowState::Incomplete(reason);
        self.state
    }

    /// Accepts one page of `times`, after its rows were inserted with
    /// `inserted` (the ledger's distinct row count is `distinct`).
    fn advance(
        &mut self,
        times: &[u64],
        insert_error: Option<LedgerError>,
        distinct: usize,
    ) -> WindowState {
        if self.state != WindowState::Open {
            return self.state;
        }
        self.pages += 1;
        if times
            .iter()
            .any(|time| *time < self.cursor || *time > self.end)
        {
            return self.fail(Incomplete::Scope);
        }
        match insert_error {
            Some(LedgerError::Conflict) => return self.fail(Incomplete::Conflict),
            Some(LedgerError::Capacity) => return self.fail(Incomplete::Capacity),
            None => {}
        }
        if self
            .policy
            .retention_limit
            .is_some_and(|limit| distinct >= limit)
        {
            return self.fail(Incomplete::Retention);
        }
        if times.len() < self.policy.page_limit {
            self.state = WindowState::Complete;
            return self.state;
        }
        // Inclusive bounds: the boundary millisecond is read again.
        let last = times.iter().copied().max().unwrap_or(self.cursor);
        if last == self.cursor {
            return self.fail(Incomplete::NonProgressing);
        }
        if self.pages >= self.policy.max_pages {
            return self.fail(Incomplete::PageBudget);
        }
        self.cursor = last;
        self.state
    }

    pub fn accept_fills(
        &mut self,
        rows: &[FillObservation],
        ledger: &mut FillLedger,
    ) -> WindowState {
        let times: Vec<u64> = rows.iter().map(FillObservation::time_ms).collect();
        let mut error = None;
        if !times
            .iter()
            .any(|time| *time < self.cursor || *time > self.end)
        {
            for row in rows {
                if let Err(failure) = ledger.insert(*row) {
                    error = Some(failure);
                    break;
                }
            }
        }
        self.advance(&times, error, ledger.len())
    }

    pub fn accept_funding(
        &mut self,
        rows: &[FundingObservation],
        ledger: &mut FundingLedger,
    ) -> WindowState {
        let times: Vec<u64> = rows.iter().map(FundingObservation::time_ms).collect();
        let mut error = None;
        if !times
            .iter()
            .any(|time| *time < self.cursor || *time > self.end)
        {
            for row in rows {
                if let Err(failure) = ledger.insert(*row) {
                    error = Some(failure);
                    break;
                }
            }
        }
        self.advance(&times, error, ledger.len())
    }
}

/// Open orders and position read in one pass.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VenueSnapshot {
    pub position: SignedQuantity,
    /// Our live orders of the instrument, sorted by client identifier.
    pub ours: Vec<OrderRow>,
    /// Live orders without our client identifier, any coin.
    pub foreign_orders: u32,
    pub foreign_positions: u32,
}

impl VenueSnapshot {
    pub fn new(position: SignedQuantity, open: &[OrderRow], foreign_positions: u32) -> Self {
        let mut ours: Vec<OrderRow> = open
            .iter()
            .filter(|row| row.instrument && matches!(row.owner, Owner::Ours(_)))
            .copied()
            .collect();
        ours.sort_by_key(|row| row.client().map(ClientOrderId::as_u128));
        let foreign_orders = open.len().saturating_sub(ours.len()) as u32;
        Self {
            position,
            ours,
            foreign_orders,
            foreign_positions,
        }
    }

    pub const fn foreign_exposure(&self) -> bool {
        self.foreign_orders > 0 || self.foreign_positions > 0
    }

    /// Engine open-order evidence: every field, sorted by client identifier.
    pub fn reported_orders(&self) -> Vec<ReportedOrder> {
        self.ours
            .iter()
            .filter_map(|row| {
                Some(ReportedOrder {
                    client_id: row.client()?,
                    exchange_id: row.oid,
                    side: row.side,
                    price: row.price,
                    quantity: row.original,
                    cumulative_filled: row.cumulative(),
                    remaining: Some(row.remaining),
                    status: ReportedStatus::Open,
                })
            })
            .collect()
    }
}

/// Why the history was left out of a candidate.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HistoryGap {
    /// Two fills share a millisecond: no documented ordering exists.
    OrderingAmbiguous,
    /// A fill's order has no known client identifier of ours.
    Unattributed(ExchangeOrderId),
    /// A fill of a known foreign order.
    ForeignOrder(ExchangeOrderId),
    /// Foreign-coin fills or funding in the window.
    ForeignInstrument,
    /// A funding settlement shares a millisecond with a fill: the position
    /// it was paid on is ambiguous (ADR 0020).
    FundingAmbiguous,
    /// A settlement's venue position differs from the history's own
    /// position at its time, or is zero: it cannot belong to the session's
    /// history (ADR 0020).
    FundingUnattributed(FundingId),
}

/// Order identity index built from every order row seen (open orders,
/// historical orders, order status, order updates).
#[derive(Clone, Debug, Default)]
pub struct OrderIndex {
    orders: BTreeMap<u64, Owner>,
}

impl OrderIndex {
    pub fn record(&mut self, row: &OrderRow) {
        if row.instrument || row.owner == Owner::Foreign {
            self.orders.insert(row.oid.get(), row.owner);
        }
    }

    pub fn owner(&self, oid: ExchangeOrderId) -> Option<Owner> {
        self.orders.get(&oid.get()).copied()
    }

    pub fn len(&self) -> usize {
        self.orders.len()
    }

    pub fn is_empty(&self) -> bool {
        self.orders.is_empty()
    }
}

/// The history for verification, only when every fill is attributed to one
/// of our orders and its order is unambiguous (specification 6).
/// Attribution is checked first: equal timestamps must never hide a foreign
/// or unattributed fill.
pub fn account_history(
    fills: &FillLedger,
    funding: &FundingLedger,
    index: &OrderIndex,
    scope: &AccountScope,
) -> Result<AccountHistory, HistoryGap> {
    if fills.foreign() > 0 || funding.foreign() > 0 {
        return Err(HistoryGap::ForeignInstrument);
    }
    let mut rows: Vec<&FillRow> = fills.rows().collect();
    rows.sort_by_key(|row| (row.time_ms, row.oid.get(), row.tid));
    let executions = rows
        .iter()
        .map(|row| match index.owner(row.oid) {
            Some(Owner::Ours(client)) => Ok(HistoryExecution {
                execution_id: row.execution_id(),
                client_id: client,
                side: row.side,
                price: row.price,
                quantity: row.quantity,
                fee: row.fee,
                fee_currency: scope.currency,
            }),
            Some(Owner::Foreign) => Err(HistoryGap::ForeignOrder(row.oid)),
            None => Err(HistoryGap::Unattributed(row.oid)),
        })
        .collect::<Result<Vec<_>, _>>()?;
    // The position strictly before a settlement does not depend on the
    // order of tied fills, so an unattributed settlement is detected even
    // when the fill order is ambiguous, and it dominates every ambiguity:
    // an omitted history must never hide a financial obligation.
    let funding_gap = attribute_history_funding(&rows, funding);
    if let Err(gap @ HistoryGap::FundingUnattributed(_)) = funding_gap {
        return Err(gap);
    }
    if rows
        .windows(2)
        .any(|pair| pair[0].time_ms == pair[1].time_ms)
    {
        return Err(HistoryGap::OrderingAmbiguous);
    }
    funding_gap?;
    Ok(AccountHistory {
        executions,
        fundings: funding
            .rows()
            .map(|row| row.engine_funding(scope))
            .collect(),
    })
}

/// Every settlement of the window against the history's own position at
/// its time: the history starts flat at the session start and holds only
/// fills of ours (checked by the caller), so the position before a
/// settlement is the sum of the fills strictly before it.
///
/// Without a fill in the settlement millisecond, the venue position must
/// equal that sum. With tied fills the venue order is unknown, so the
/// position at settlement is the sum plus some subset of the tied fills: it
/// lies between the sum plus every tied sell and the sum plus every tied buy
/// (a bounded, sound enclosure of the subset sums). A zero venue position,
/// a different untied one, or one outside the enclosure means the
/// settlement cannot be the session's (`FundingUnattributed`, reported for
/// the earliest such settlement, before any ambiguity). A tied settlement
/// inside the enclosure has no defined position (`FundingAmbiguous`).
fn attribute_history_funding(rows: &[&FillRow], funding: &FundingLedger) -> Result<(), HistoryGap> {
    let mut ambiguous = false;
    for settlement in funding.rows() {
        let time_ms = settlement.time_ms;
        let unattributed = HistoryGap::FundingUnattributed(settlement.id());
        let mut before = SignedQuantity::from_atoms(0);
        for row in rows.iter().take_while(|row| row.time_ms < time_ms) {
            before = before
                .checked_add_fill(row.side, row.quantity)
                .ok_or(unattributed)?;
        }
        let (mut low, mut high, mut tied) = (before, before, false);
        for row in rows.iter().filter(|row| row.time_ms == time_ms) {
            tied = true;
            let bound = match row.side {
                Side::Buy => &mut high,
                Side::Sell => &mut low,
            };
            *bound = bound
                .checked_add_fill(row.side, row.quantity)
                .ok_or(unattributed)?;
        }
        let venue = settlement.position;
        let consistent = if tied {
            low.atoms() <= venue.atoms() && venue.atoms() <= high.atoms()
        } else {
            venue == before
        };
        if venue.is_zero() || !consistent {
            return Err(unattributed);
        }
        ambiguous |= tied;
    }
    if ambiguous {
        return Err(HistoryGap::FundingAmbiguous);
    }
    Ok(())
}

/// The reconciliation candidate (stage 4). Always `VenueObserved`.
pub fn candidate(
    venue_sequence: u64,
    snapshot: &VenueSnapshot,
    history: Option<AccountHistory>,
) -> ReconciliationEvidence {
    ReconciliationEvidence {
        venue_sequence,
        provenance: HistoryProvenance::VenueObserved,
        position: snapshot.position,
        open_orders: snapshot.reported_orders(),
        history,
    }
}

/// Whether a row is a terminal order of ours (used for uncertain orders).
pub const fn terminal_ours(row: &OrderRow) -> bool {
    row.instrument && matches!(row.owner, Owner::Ours(_)) && !matches!(row.class, OrderClass::Live)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exchange::WalletAddress;
    use crate::private::{FundingRow, OrderClass};
    use crate::scope::TradingAccount;
    use mm_domain::{
        CurrencyId, Fee, Funding, InstrumentId, Pnl, Price, Quantity, SessionId, Side,
    };

    fn scope() -> AccountScope {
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

    fn fill(oid: u64, tid: u64, time: u64) -> FillObservation {
        FillObservation::Instrument(FillRow {
            oid: ExchangeOrderId::new(oid),
            tid,
            time_ms: time,
            hash: [1; 32],
            side: Side::Buy,
            price: Price::from_atoms(100).unwrap(),
            quantity: Quantity::from_atoms(10),
            fee: Fee::from_atoms(1),
            crossed: false,
            start_position: SignedQuantity::from_atoms(0),
            closed_pnl: Pnl::from_atoms(0),
        })
    }

    const SMALL: WindowPolicy = WindowPolicy {
        page_limit: 3,
        max_pages: 4,
        retention_limit: Some(10),
    };

    #[test]
    fn ledger_deduplicates_by_identity_and_refuses_conflicts_and_overflow() {
        let mut ledger = FillLedger::new(2);
        assert_eq!(ledger.insert(fill(1, 1, 5)), Ok(Inserted::New));
        assert_eq!(ledger.insert(fill(1, 1, 5)), Ok(Inserted::Duplicate));
        assert_eq!(ledger.insert(fill(1, 1, 6)), Err(LedgerError::Conflict));
        // Same trade identifier on another order is another execution.
        assert_eq!(ledger.insert(fill(2, 1, 5)), Ok(Inserted::New));
        assert_eq!(ledger.insert(fill(3, 1, 5)), Err(LedgerError::Capacity));
        assert_eq!(ledger.len(), 2);
    }

    #[test]
    fn window_rereads_the_inclusive_boundary_and_completes_on_a_short_page() {
        let mut ledger = FillLedger::new(100);
        let mut window = HistoryWindow::new(10, 100, SMALL);
        assert_eq!(window.request(), Some((10, 100)));
        let page = [fill(1, 1, 10), fill(1, 2, 20), fill(1, 3, 30)];
        assert_eq!(window.accept_fills(&page, &mut ledger), WindowState::Open);
        assert_eq!(window.request(), Some((30, 100)));
        // The overlap at 30 is a duplicate; two more rows share 30.
        let page = [fill(1, 3, 30), fill(2, 4, 30), fill(2, 5, 40)];
        assert_eq!(window.accept_fills(&page, &mut ledger), WindowState::Open);
        assert_eq!(window.accept_fills(&[], &mut ledger), WindowState::Complete);
        assert_eq!(ledger.len(), 5);
        assert_eq!(window.request(), None);
    }

    #[test]
    fn window_fails_closed_on_gaps_ties_budget_retention_and_scope() {
        let mut ledger = FillLedger::new(100);
        let mut window = HistoryWindow::new(10, 100, SMALL);
        let tied = [fill(1, 1, 10), fill(1, 2, 10), fill(1, 3, 10)];
        assert_eq!(
            window.accept_fills(&tied, &mut ledger),
            WindowState::Incomplete(Incomplete::NonProgressing)
        );
        let mut window = HistoryWindow::new(10, 100, SMALL);
        assert_eq!(
            window.accept_fills(&[fill(9, 9, 101)], &mut FillLedger::new(10)),
            WindowState::Incomplete(Incomplete::Scope)
        );
        let mut window = HistoryWindow::new(0, 1_000, SMALL);
        let mut ledger = FillLedger::new(100);
        for page in 0..4u64 {
            let rows: Vec<_> = (0..3).map(|i| fill(page, i, page * 10 + i + 1)).collect();
            let state = window.accept_fills(&rows, &mut ledger);
            if page < 3 {
                assert_eq!(state, WindowState::Open);
            } else {
                assert_eq!(state, WindowState::Incomplete(Incomplete::Retention));
            }
        }
        let mut window = HistoryWindow::new(
            0,
            1_000,
            WindowPolicy {
                retention_limit: None,
                ..SMALL
            },
        );
        let mut ledger = FillLedger::new(100);
        let mut last = WindowState::Open;
        for page in 0..4u64 {
            let rows: Vec<_> = (0..3).map(|i| fill(page, i, page * 10 + i + 1)).collect();
            last = window.accept_fills(&rows, &mut ledger);
        }
        assert_eq!(last, WindowState::Incomplete(Incomplete::PageBudget));
        let mut window = HistoryWindow::new(0, 100, SMALL);
        let mut ledger = FillLedger::new(100);
        ledger.insert(fill(1, 1, 5)).unwrap();
        assert_eq!(
            window.accept_fills(&[fill(1, 1, 6)], &mut ledger),
            WindowState::Incomplete(Incomplete::Conflict)
        );
        assert_eq!(
            HistoryWindow::new(5, 4, SMALL).state(),
            WindowState::Incomplete(Incomplete::Scope)
        );
    }

    #[test]
    fn history_requires_distinct_times_and_attribution() {
        let s = scope();
        let client = ClientOrderId::new(SessionId::new(7).unwrap(), 1);
        let ours = |oid| OrderRow {
            oid: ExchangeOrderId::new(oid),
            owner: Owner::Ours(client),
            instrument: true,
            side: Side::Buy,
            price: Price::from_atoms(100).unwrap(),
            original: Quantity::from_atoms(20),
            remaining: Quantity::from_atoms(0),
            class: OrderClass::Filled,
            placed_ms: 1,
            status_ms: Some(2),
            observed: None,
        };
        let mut index = OrderIndex::default();
        index.record(&ours(1));
        let mut fills = FillLedger::new(10);
        let mut funding = FundingLedger::new(10);
        fills.insert(fill(1, 2, 20)).unwrap();
        fills.insert(fill(1, 1, 10)).unwrap();
        funding
            .insert(FundingObservation::Instrument(FundingRow {
                time_ms: 3_600_000,
                amount: Funding::from_atoms(-5),
                position: SignedQuantity::from_atoms(20),
            }))
            .unwrap();
        let history = account_history(&fills, &funding, &index, &s).unwrap();
        assert_eq!(history.executions.len(), 2);
        assert_eq!(history.executions[0].execution_id.get(), (1 << 64) | 1);
        assert_eq!(history.fundings[0].amount, Funding::from_atoms(-5));
        // A settlement is attributed only when the history's own running
        // position at its time equals the signed venue position it reports.
        let settled = |time_ms, atoms| {
            let mut ledger = FundingLedger::new(10);
            ledger
                .insert(FundingObservation::Instrument(FundingRow {
                    time_ms,
                    amount: Funding::from_atoms(-5),
                    position: SignedQuantity::from_atoms(atoms),
                }))
                .unwrap();
            ledger
        };
        for (time_ms, atoms) in [(3_600_000, 10), (3_600_000, -20), (3_600_000, 0), (15, 20)] {
            assert_eq!(
                account_history(&fills, &settled(time_ms, atoms), &index, &s),
                Err(HistoryGap::FundingUnattributed(FundingId::new(time_ms))),
                "{time_ms} {atoms}"
            );
        }
        assert_eq!(
            account_history(&fills, &settled(10, 10), &index, &s),
            Err(HistoryGap::FundingAmbiguous),
            "a settlement tied with a fill has no defined position"
        );
        assert!(account_history(&fills, &settled(15, 10), &index, &s).is_ok());
        // Tied: the venue position must lie between the positions before
        // and after the tied fill (here 0 and 10); flat is never ours.
        for atoms in [30, -10, 0] {
            assert_eq!(
                account_history(&fills, &settled(10, atoms), &index, &s),
                Err(HistoryGap::FundingUnattributed(FundingId::new(10))),
                "tied {atoms}"
            );
        }
        assert_eq!(
            account_history(&fills, &settled(20, 15), &index, &s),
            Err(HistoryGap::FundingAmbiguous),
            "inside the enclosure (10 before, 20 after)"
        );
        // An ambiguity never hides an unattributed settlement: neither a tied
        // settlement nor tied fills.
        let mut both = settled(10, 10);
        both.insert(FundingObservation::Instrument(FundingRow {
            time_ms: 30,
            amount: Funding::from_atoms(-5),
            position: SignedQuantity::from_atoms(10),
        }))
        .unwrap();
        assert_eq!(
            account_history(&fills, &both, &index, &s),
            Err(HistoryGap::FundingUnattributed(FundingId::new(30)))
        );
        let mut tied_fills = FillLedger::new(10);
        tied_fills.insert(fill(1, 1, 10)).unwrap();
        tied_fills.insert(fill(1, 2, 10)).unwrap();
        assert_eq!(
            account_history(&tied_fills, &settled(30, 10), &index, &s),
            Err(HistoryGap::FundingUnattributed(FundingId::new(30)))
        );
        assert_eq!(
            account_history(&tied_fills, &settled(30, 20), &index, &s),
            Err(HistoryGap::OrderingAmbiguous)
        );
        fills.insert(fill(1, 3, 20)).unwrap();
        assert_eq!(
            account_history(&fills, &settled(3_600_000, 30), &index, &s),
            Err(HistoryGap::OrderingAmbiguous)
        );
        // The earlier settlement (20) no longer matches the three fills.
        assert_eq!(
            account_history(&fills, &funding, &index, &s),
            Err(HistoryGap::FundingUnattributed(FundingId::new(3_600_000)))
        );
        let mut fills = FillLedger::new(10);
        fills.insert(fill(2, 1, 10)).unwrap();
        assert_eq!(
            account_history(&fills, &funding, &index, &s),
            Err(HistoryGap::Unattributed(ExchangeOrderId::new(2)))
        );
        // A tie never hides a foreign or unattributed fill.
        let mut foreign_index = index.clone();
        foreign_index.record(&OrderRow {
            owner: Owner::Foreign,
            ..ours(3)
        });
        let mut tied = FillLedger::new(10);
        tied.insert(fill(1, 1, 10)).unwrap();
        tied.insert(fill(3, 1, 10)).unwrap();
        assert_eq!(
            account_history(&tied, &funding, &foreign_index, &s),
            Err(HistoryGap::ForeignOrder(ExchangeOrderId::new(3)))
        );
        tied.insert(fill(2, 1, 10)).unwrap();
        assert_eq!(
            account_history(&tied, &funding, &index, &s),
            Err(HistoryGap::Unattributed(ExchangeOrderId::new(2)))
        );
        let snapshot = VenueSnapshot::new(SignedQuantity::from_atoms(0), &[], 1);
        assert!(snapshot.foreign_exposure());
        let evidence = candidate(4, &snapshot, None);
        assert_eq!(evidence.provenance, HistoryProvenance::VenueObserved);
        assert_eq!(evidence.venue_sequence, 4);
    }
}
