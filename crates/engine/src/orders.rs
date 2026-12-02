//! Order manager: order storage, identities, tombstones, execution identities
//! and exposure reservations, owned by the engine writer.
//!
//! Storage is allocated once at construction and never grows:
//!
//! - a slot arena of `order_capacity` orders with a free list; each slot has
//!   a generation, so an [`OrderHandle`] names one occupancy of one slot;
//! - two [`FixedIndex`]es from client and venue identifiers to live slots;
//! - a ring of `tombstone_capacity` settled orders with their own indexes;
//! - `execution_capacity` applied execution identities with an index and a
//!   FIFO of evictable entries.
//!
//! Every mutation is planned first (all checks, all arithmetic) and committed
//! by infallible code. Callers in this crate pair an order plan with a
//! position plan so a fill commits both or neither.

use crate::index::{FixedIndex, IndexKey, mix64, mix128};
use mm_domain::wide::U256;
use mm_domain::{
    ClientOrderId, ClientOrderIdSequence, ClientOrderIdsExhausted, CumulativeQuantity, CurrencyId,
    ExchangeOrderId, ExecutionId, Fee, FundingId, Order, OrderError, OrderParams, OrderStatus,
    Price, Quantity, SessionId, Side, SignedQuantity,
};
use std::fmt;

impl IndexKey for ClientOrderId {
    const VACANT: Self = ClientOrderId::from_u128(0);
    fn index_hash(&self) -> u64 {
        mix128(self.as_u128())
    }
}

impl IndexKey for ExchangeOrderId {
    const VACANT: Self = ExchangeOrderId::new(0);
    fn index_hash(&self) -> u64 {
        mix64(self.get())
    }
}

impl IndexKey for ExecutionId {
    const VACANT: Self = ExecutionId::new(0);
    fn index_hash(&self) -> u64 {
        mix128(self.get())
    }
}

impl IndexKey for FundingId {
    const VACANT: Self = FundingId::new(0);
    fn index_hash(&self) -> u64 {
        mix64(self.get())
    }
}

pub const DEFAULT_ORDER_CAPACITY: usize = 4_096;
pub const DEFAULT_TOMBSTONE_CAPACITY: usize = 4_096;
pub const DEFAULT_EXECUTION_CAPACITY: usize = 16_384;

/// Largest accepted capacity for any store: 2²⁴ entries. Positions are `u32`
/// with `u32::MAX` reserved as a sentinel, index tables take two buckets per
/// entry, and the bound keeps a misconfiguration from reserving gigabytes. The
/// reservation sums (`u128`) cannot overflow below 2⁶⁴ orders.
pub const MAX_STORE_CAPACITY: usize = 1 << 24;

const NONE: u32 = u32::MAX;

/// Sizes of the preallocated stores.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct OrderManagerConfig {
    pub session: SessionId,
    /// First client order counter of the session (resume above the durable
    /// high-water mark after a restart).
    pub first_counter: u64,
    /// Orders retained simultaneously, live or awaiting settlement.
    pub order_capacity: usize,
    /// Settled orders remembered to recognize late events.
    pub tombstone_capacity: usize,
    /// Applied execution identities remembered for deduplication.
    pub execution_capacity: usize,
}

impl OrderManagerConfig {
    pub const fn new(session: SessionId) -> Self {
        Self {
            session,
            first_counter: 1,
            order_capacity: DEFAULT_ORDER_CAPACITY,
            tombstone_capacity: DEFAULT_TOMBSTONE_CAPACITY,
            execution_capacity: DEFAULT_EXECUTION_CAPACITY,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConfigError {
    /// A capacity is zero or above [`MAX_STORE_CAPACITY`].
    Capacity { name: &'static str, value: usize },
    /// A recovery budget limit is zero (recovery would be impossible).
    RecoveryBudget { name: &'static str },
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Capacity { name, value } => write!(
                f,
                "{name} is {value}; it must be within 1..={MAX_STORE_CAPACITY}"
            ),
            Self::RecoveryBudget { name } => write!(f, "{name} must be nonzero"),
        }
    }
}

impl std::error::Error for ConfigError {}

pub(crate) fn check_capacity(name: &'static str, value: usize) -> Result<(), ConfigError> {
    if value == 0 || value > MAX_STORE_CAPACITY {
        return Err(ConfigError::Capacity { name, value });
    }
    Ok(())
}

pub(crate) fn index_for(capacity: usize) -> FixedIndex<ClientOrderId> {
    FixedIndex::with_capacity(capacity).unwrap_or_else(|| unreachable!("capacity is bounded"))
}

/// Internal reference to one occupancy of one slot. A handle becomes stale
/// when its order is released; a stale handle never names a later order in
/// the same slot.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct OrderHandle {
    index: u32,
    generation: u32,
}

impl OrderHandle {
    pub const fn index(self) -> u32 {
        self.index
    }

    pub const fn generation(self) -> u32 {
        self.generation
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Slot {
    /// Incremented at each release. A slot whose generation reached
    /// `u32::MAX` is retired instead of reused, so a generation never wraps.
    generation: u32,
    order: Option<Order>,
    /// First applied execution of the order (most recent first), or `NONE`.
    executions: u32,
}

/// What remains of a settled order: enough to recognize and verify late or
/// duplicated events. A tombstone does not prove that every execution of the
/// order has been seen by this process: a late execution with an unknown
/// identity is never assumed to be a duplicate.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Tombstone {
    pub client_id: ClientOrderId,
    pub exchange_id: Option<ExchangeOrderId>,
    pub side: Side,
    pub price: Price,
    pub quantity: Quantity,
    /// `Filled`, `Canceled` or `Rejected`.
    pub status: OrderStatus,
    /// Final cumulative executed quantity, equal to the applied executions.
    pub cumulative_filled: Quantity,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct TombstoneRing {
    entries: Vec<Option<Tombstone>>,
    next: usize,
    by_client: FixedIndex<ClientOrderId>,
    by_exchange: FixedIndex<ExchangeOrderId>,
}

impl TombstoneRing {
    fn new(capacity: usize) -> Self {
        Self {
            entries: vec![None; capacity],
            next: 0,
            by_client: index_for(capacity),
            by_exchange: FixedIndex::with_capacity(capacity)
                .unwrap_or_else(|| unreachable!("capacity is bounded")),
        }
    }

    /// Infallible: the oldest entry is evicted first, which frees one entry
    /// in each index.
    fn insert(&mut self, tombstone: Tombstone) -> bool {
        let at = self.next;
        let evicted = self.entries[at].take();
        if let Some(old) = evicted {
            self.by_client.remove(&old.client_id);
            if let Some(exchange_id) = old.exchange_id {
                self.by_exchange.remove(&exchange_id);
            }
        }
        // Positions are below MAX_STORE_CAPACITY.
        let position = at as u32;
        self.by_client.insert(tombstone.client_id, position);
        if let Some(exchange_id) = tombstone.exchange_id {
            self.by_exchange.insert(exchange_id, position);
        }
        self.entries[at] = Some(tombstone);
        self.next = (at + 1) % self.entries.len();
        evicted.is_some()
    }

    fn get(&self, position: u32) -> Option<&Tombstone> {
        self.entries.get(position as usize).and_then(Option::as_ref)
    }
}

/// One applied execution, kept to recognize duplicates and conflicting
/// payloads.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ExecutionRecord {
    pub execution_id: ExecutionId,
    pub client_id: ClientOrderId,
    pub exchange_id: Option<ExchangeOrderId>,
    pub side: Side,
    pub price: Price,
    pub quantity: Quantity,
    pub fee: Fee,
    pub fee_currency: CurrencyId,
    /// Next execution of the same order, or `NONE`.
    next: u32,
}

/// Where a new execution record goes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RecordTarget {
    Free(u32),
    /// Evict the oldest record of a released order.
    Evict(u32),
}

/// Applied execution identities. A record stays pinned while its order is
/// retained in a slot; when the order is released its records become
/// evictable, oldest release first. Consequence: for every retained order,
/// every applied execution identity is present, so a lookup miss for such an
/// order means an execution new to this process. A miss for a released order
/// proves nothing and is never treated as new.
#[derive(Debug, Eq, PartialEq)]
struct ExecutionStore {
    records: Vec<Option<ExecutionRecord>>,
    free: Vec<u32>,
    index: FixedIndex<ExecutionId>,
    /// FIFO ring of evictable record positions.
    evictable: Vec<u32>,
    evictable_head: usize,
    evictable_len: usize,
}

impl ExecutionStore {
    fn new(capacity: usize) -> Self {
        Self {
            records: vec![None; capacity],
            free: (0..capacity as u32).rev().collect(),
            index: FixedIndex::with_capacity(capacity)
                .unwrap_or_else(|| unreachable!("capacity is bounded")),
            evictable: vec![NONE; capacity],
            evictable_head: 0,
            evictable_len: 0,
        }
    }

    fn find(&self, id: ExecutionId) -> Option<&ExecutionRecord> {
        let position = self.index.get(&id)?;
        self.records[position as usize].as_ref()
    }

    fn plan(&self) -> Option<RecordTarget> {
        match self.free.last() {
            Some(&position) => Some(RecordTarget::Free(position)),
            None if self.evictable_len > 0 => {
                Some(RecordTarget::Evict(self.evictable[self.evictable_head]))
            }
            None => None,
        }
    }

    /// Commits a planned insertion. Returns whether a record was evicted.
    fn insert(&mut self, target: RecordTarget, record: ExecutionRecord) -> bool {
        let (position, evicted) = match target {
            RecordTarget::Free(position) => {
                self.free.pop();
                (position, false)
            }
            RecordTarget::Evict(position) => {
                self.evictable_head = (self.evictable_head + 1) % self.evictable.len();
                self.evictable_len -= 1;
                if let Some(old) = self.records[position as usize].take() {
                    self.index.remove(&old.execution_id);
                }
                (position, true)
            }
        };
        self.index.insert(record.execution_id, position);
        self.records[position as usize] = Some(record);
        evicted
    }

    /// Forgets every record, keeping the preallocated buffers (cold path,
    /// restatement candidates only).
    fn reset(&mut self) {
        let capacity = self.records.len();
        self.records.fill(None);
        self.free.clear();
        // Within the reserved capacity: no reallocation.
        self.free.extend((0..capacity as u32).rev());
        self.index.clear();
        self.evictable.fill(NONE);
        self.evictable_head = 0;
        self.evictable_len = 0;
    }

    fn len(&self) -> usize {
        self.index.len()
    }

    /// Makes the records of a released order evictable.
    fn release_chain(&mut self, mut position: u32) {
        while position != NONE {
            let tail = (self.evictable_head + self.evictable_len) % self.evictable.len();
            self.evictable[tail] = position;
            self.evictable_len += 1;
            position = self.records[position as usize]
                .as_ref()
                .map_or(NONE, |record| record.next);
        }
    }
}

/// Monotonic counters of the order manager.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct OrderCounters {
    pub placed: u64,
    pub released: u64,
    pub retired_slots: u64,
    pub tombstones_evicted: u64,
    pub executions_evicted: u64,
}

/// Aggregate exposure of position and reservations, in quantity atoms.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Exposure {
    pub position: SignedQuantity,
    pub reserved_buy: CumulativeQuantity,
    pub reserved_sell: CumulativeQuantity,
}

impl Exposure {
    /// `position + reserved_buy`, or `None` beyond `i128`.
    pub fn maximum_position(&self) -> Option<i128> {
        self.position
            .atoms()
            .checked_add_unsigned(self.reserved_buy.atoms())
    }

    /// `position − reserved_sell`, or `None` beyond `i128`.
    pub fn minimum_position(&self) -> Option<i128> {
        self.position
            .atoms()
            .checked_sub_unsigned(self.reserved_sell.atoms())
    }
}

/// One side of the authoritative order reservation aggregate.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SideReservation {
    pub quantity: CumulativeQuantity,
    pub notional_atoms: U256,
    pub retained: usize,
}

impl SideReservation {
    const EMPTY: Self = Self {
        quantity: CumulativeQuantity::ZERO,
        notional_atoms: U256::ZERO,
        retained: 0,
    };

    fn replacing(self, old: Option<&Order>, new: &Order) -> Self {
        // The old contribution is already included. Even at MAX_STORE_CAPACITY
        // a side needs at most 88 quantity bits and 152 money bits.
        let old_quantity = old.map_or(0, |order| order.reserved().atoms());
        let old_notional = old.map_or(0, Order::reserved_notional_atoms);
        Self {
            quantity: CumulativeQuantity::from_atoms(
                self.quantity.atoms() - u128::from(old_quantity)
                    + u128::from(new.reserved().atoms()),
            ),
            notional_atoms: self
                .notional_atoms
                .checked_sub_u128(old_notional)
                .and_then(|remaining| {
                    remaining.checked_add(U256::from_u128(new.reserved_notional_atoms()))
                })
                .expect("retained order contributes to the bounded aggregate"),
            retained: self.retained - usize::from(old.is_some()) + usize::from(!new.is_settled()),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct OrderReservations {
    pub buy: SideReservation,
    pub sell: SideReservation,
}

impl OrderReservations {
    const EMPTY: Self = Self {
        buy: SideReservation::EMPTY,
        sell: SideReservation::EMPTY,
    };

    pub const fn side(self, side: Side) -> SideReservation {
        match side {
            Side::Buy => self.buy,
            Side::Sell => self.sell,
        }
    }

    fn replacing(mut self, old: Option<&Order>, new: &Order) -> Self {
        let side = match new.side() {
            Side::Buy => &mut self.buy,
            Side::Sell => &mut self.sell,
        };
        *side = side.replacing(old, new);
        self
    }
}

/// Where an event's identifiers lead.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Located {
    Live(u32),
    Retained(u32),
    /// A client identifier this session issued whose order is no longer
    /// retained (its tombstone was evicted).
    Forgotten,
    /// A client identifier this session never issued.
    Unknown,
    /// Only a venue identifier, bound to no retained order yet.
    Unattributed,
}

/// The event names no order, or names two different orders.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IdentityError {
    NoIdentifier,
    /// The identifiers lead to different orders, or the venue identifier is
    /// already bound to another order.
    Conflict,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PlaceError {
    /// Every slot holds an order that is live or awaiting settlement.
    CapacityExhausted,
    IdsExhausted,
    Order(OrderError),
}

impl From<ClientOrderIdsExhausted> for PlaceError {
    fn from(_: ClientOrderIdsExhausted) -> Self {
        Self::IdsExhausted
    }
}

/// A planned change of one live order.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct OrderPlan {
    slot: u32,
    next: Order,
    bind: Option<ExchangeOrderId>,
    reservations: OrderReservations,
    uncertain: usize,
    missing: usize,
    record: Option<(RecordTarget, ExecutionRecord)>,
}

impl OrderPlan {
    pub(crate) const fn next(&self) -> &Order {
        &self.next
    }

    pub(crate) const fn binds(&self) -> Option<ExchangeOrderId> {
        self.bind
    }

    pub(crate) const fn reservations(&self) -> OrderReservations {
        self.reservations
    }
}

/// A planned placement.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct PlacePlan {
    slot: u32,
    order: Order,
    reservations: OrderReservations,
}

impl PlacePlan {
    pub(crate) const fn client_id(&self) -> ClientOrderId {
        self.order.client_id()
    }

    pub(crate) const fn reservations(&self) -> OrderReservations {
        self.reservations
    }
}

/// See the module documentation.
#[derive(Debug, Eq, PartialEq)]
pub struct OrderManager {
    ids: ClientOrderIdSequence,
    slots: Vec<Slot>,
    free: Vec<u32>,
    by_client: FixedIndex<ClientOrderId>,
    by_exchange: FixedIndex<ExchangeOrderId>,
    tombstones: TombstoneRing,
    executions: ExecutionStore,
    reservations: OrderReservations,
    live: usize,
    uncertain: usize,
    missing: usize,
    counters: OrderCounters,
    /// One past the highest slot ever occupied (Lot 05): slots at or above it
    /// have never held an order, so [`Self::orders`] stops there. Placement
    /// takes the lowest free slot, so the bound follows the peak number of
    /// retained orders, not the capacity. Monotonic.
    occupied: u32,
}

impl OrderManager {
    /// Allocates every store. The only allocating operation.
    pub fn new(config: OrderManagerConfig) -> Result<Self, ConfigError> {
        check_capacity("order capacity", config.order_capacity)?;
        check_capacity("tombstone capacity", config.tombstone_capacity)?;
        check_capacity("execution capacity", config.execution_capacity)?;
        let capacity = config.order_capacity;
        Ok(Self {
            ids: ClientOrderIdSequence::new(config.session, config.first_counter),
            slots: vec![
                Slot {
                    generation: 0,
                    order: None,
                    executions: NONE,
                };
                capacity
            ],
            // Lowest slot first.
            free: (0..capacity as u32).rev().collect(),
            by_client: index_for(capacity),
            by_exchange: FixedIndex::with_capacity(capacity)
                .unwrap_or_else(|| unreachable!("capacity is bounded")),
            tombstones: TombstoneRing::new(config.tombstone_capacity),
            executions: ExecutionStore::new(config.execution_capacity),
            reservations: OrderReservations::EMPTY,
            live: 0,
            uncertain: 0,
            missing: 0,
            counters: OrderCounters::default(),
            occupied: 0,
        })
    }

    pub const fn capacity(&self) -> usize {
        self.slots.len()
    }

    /// Orders retained in slots (live or awaiting settlement).
    pub const fn retained(&self) -> usize {
        self.live
    }

    /// Slots available for a placement now.
    pub fn available(&self) -> usize {
        self.free.len()
    }

    pub const fn counters(&self) -> OrderCounters {
        self.counters
    }

    pub(crate) fn skip_identities_through(&mut self, through: u64) {
        self.ids.skip_through(through);
    }

    pub const fn id_sequence(&self) -> &ClientOrderIdSequence {
        &self.ids
    }

    /// Retained orders whose outcome (placement, cancellation or amendment)
    /// is uncertain.
    pub const fn uncertain_orders(&self) -> usize {
        self.uncertain
    }

    /// Retained orders whose reported executions exceed the applied ones.
    pub const fn orders_missing_executions(&self) -> usize {
        self.missing
    }

    pub const fn reserved_buy(&self) -> CumulativeQuantity {
        self.reservations.buy.quantity
    }

    pub const fn reserved_sell(&self) -> CumulativeQuantity {
        self.reservations.sell.quantity
    }

    pub const fn reservations(&self) -> OrderReservations {
        self.reservations
    }

    /// The order a handle names, or `None` for a stale or foreign handle.
    pub fn get(&self, handle: OrderHandle) -> Option<&Order> {
        let slot = self.slots.get(handle.index as usize)?;
        if slot.generation != handle.generation {
            return None;
        }
        slot.order.as_ref()
    }

    pub fn handle_of(&self, client_id: ClientOrderId) -> Option<OrderHandle> {
        let index = self.by_client.get(&client_id)?;
        Some(OrderHandle {
            index,
            generation: self.slots[index as usize].generation,
        })
    }

    pub fn by_client(&self, client_id: ClientOrderId) -> Option<&Order> {
        let index = self.by_client.get(&client_id)?;
        self.slots[index as usize].order.as_ref()
    }

    pub fn by_exchange(&self, exchange_id: ExchangeOrderId) -> Option<&Order> {
        let index = self.by_exchange.get(&exchange_id)?;
        self.slots[index as usize].order.as_ref()
    }

    pub fn tombstone(&self, client_id: ClientOrderId) -> Option<&Tombstone> {
        let position = self.tombstones.by_client.get(&client_id)?;
        self.tombstones.get(position)
    }

    pub fn tombstone_by_exchange(&self, exchange_id: ExchangeOrderId) -> Option<&Tombstone> {
        let position = self.tombstones.by_exchange.get(&exchange_id)?;
        self.tombstones.get(position)
    }

    /// Buckets probed to find `exchange_id` in the live venue-identifier
    /// index (1 for an immediate hit or vacancy). Diagnostic for collision
    /// measurements.
    pub fn exchange_index_probes(&self, exchange_id: ExchangeOrderId) -> usize {
        self.by_exchange.probe_length(&exchange_id)
    }

    pub fn execution(&self, id: ExecutionId) -> Option<&ExecutionRecord> {
        self.executions.find(id)
    }

    /// Every retained order with its handle, in slot order. O(peak retained
    /// orders): slots never occupied are not visited.
    pub fn orders(&self) -> impl Iterator<Item = (OrderHandle, &Order)> {
        self.slots[..self.occupied as usize]
            .iter()
            .enumerate()
            .filter_map(|(index, slot)| {
                slot.order.as_ref().map(|order| {
                    (
                        OrderHandle {
                            index: index as u32,
                            generation: slot.generation,
                        },
                        order,
                    )
                })
            })
    }

    pub(crate) const fn occupied_slots(&self) -> u32 {
        self.occupied
    }

    pub(crate) fn at_occupied_slot(&self, index: u32) -> Option<&Order> {
        self.slots.get(index as usize)?.order.as_ref()
    }

    /// Heap bytes reserved by every store, all allocated at construction.
    pub fn heap_bytes(&self) -> usize {
        self.slots.capacity() * size_of::<Slot>()
            + self.free.capacity() * size_of::<u32>()
            + self.by_client.heap_bytes()
            + self.by_exchange.heap_bytes()
            + self.tombstones.entries.capacity() * size_of::<Option<Tombstone>>()
            + self.tombstones.by_client.heap_bytes()
            + self.tombstones.by_exchange.heap_bytes()
            + self.executions.records.capacity() * size_of::<Option<ExecutionRecord>>()
            + self.executions.free.capacity() * size_of::<u32>()
            + self.executions.index.heap_bytes()
            + self.executions.evictable.capacity() * size_of::<u32>()
    }

    /// Resolves an event's identifiers without mutation.
    pub(crate) fn locate(
        &self,
        client_id: Option<ClientOrderId>,
        exchange_id: Option<ExchangeOrderId>,
    ) -> Result<Located, IdentityError> {
        let by_exchange = exchange_id.map(|id| {
            (
                self.by_exchange.get(&id),
                self.tombstones.by_exchange.get(&id),
            )
        });
        let Some(client_id) = client_id else {
            return match by_exchange {
                None => Err(IdentityError::NoIdentifier),
                Some((Some(slot), _)) => Ok(Located::Live(slot)),
                Some((None, Some(position))) => Ok(Located::Retained(position)),
                Some((None, None)) => Ok(Located::Unattributed),
            };
        };
        if let Some(slot) = self.by_client.get(&client_id) {
            let order = self.slots[slot as usize].order.as_ref();
            let bound = order.and_then(Order::exchange_id);
            return match (exchange_id, by_exchange) {
                (Some(id), Some((live, retained))) => {
                    let elsewhere = retained.is_some() || live.is_some_and(|other| other != slot);
                    if elsewhere || bound.is_some_and(|bound| bound != id) {
                        Err(IdentityError::Conflict)
                    } else {
                        Ok(Located::Live(slot))
                    }
                }
                _ => Ok(Located::Live(slot)),
            };
        }
        if let Some(position) = self.tombstones.by_client.get(&client_id) {
            let bound = self.tombstones.get(position).and_then(|t| t.exchange_id);
            return match (exchange_id, by_exchange) {
                (Some(id), Some((live, retained))) => {
                    let elsewhere =
                        live.is_some() || retained.is_some_and(|other| other != position);
                    if elsewhere || bound.is_some_and(|bound| bound != id) {
                        Err(IdentityError::Conflict)
                    } else {
                        Ok(Located::Retained(position))
                    }
                }
                _ => Ok(Located::Retained(position)),
            };
        }
        if matches!(by_exchange, Some((Some(_), _) | (_, Some(_)))) {
            // The venue identifier belongs to a different order.
            return Err(IdentityError::Conflict);
        }
        Ok(if self.ids.has_issued(client_id) {
            Located::Forgotten
        } else {
            Located::Unknown
        })
    }

    pub(crate) fn order_at(&self, slot: u32) -> Order {
        self.slots[slot as usize]
            .order
            .unwrap_or_else(|| unreachable!("located slots are occupied"))
    }

    pub(crate) fn tombstone_at(&self, position: u32) -> Tombstone {
        *self
            .tombstones
            .get(position)
            .unwrap_or_else(|| unreachable!("located tombstones exist"))
    }

    /// Plans a placement: a free slot, the next client identifier, the
    /// reservation. Pure.
    pub(crate) fn plan_place(&self, params: OrderParams) -> Result<PlacePlan, PlaceError> {
        let Some(&slot) = self.free.last() else {
            return Err(PlaceError::CapacityExhausted);
        };
        let client_id = self.ids.peek()?;
        let order = Order::new(client_id, params).map_err(PlaceError::Order)?;
        Ok(PlacePlan {
            slot,
            order,
            reservations: self.reservations.replacing(None, &order),
        })
    }

    /// Commits a placement. Infallible: the slot is free, the identifier is
    /// new and the client index has room for every slot.
    pub(crate) fn commit_place(&mut self, plan: PlacePlan) -> OrderHandle {
        let issued = self.ids.advance();
        debug_assert_eq!(issued, Ok(plan.order.client_id()));
        self.free.pop();
        self.occupied = self.occupied.max(plan.slot + 1);
        let slot = &mut self.slots[plan.slot as usize];
        slot.order = Some(plan.order);
        slot.executions = NONE;
        let handle = OrderHandle {
            index: plan.slot,
            generation: slot.generation,
        };
        self.by_client.insert(plan.order.client_id(), plan.slot);
        self.reservations = plan.reservations;
        self.live += 1;
        self.counters.placed += 1;
        handle
    }

    /// Plans recording a fill's execution identity with the change of its
    /// order. Fails when every record is pinned by a retained order.
    pub(crate) fn plan_fill(
        &self,
        slot: u32,
        next: Order,
        record: ExecutionRecord,
    ) -> Result<OrderPlan, ExecutionStoreSaturated> {
        let target = self.executions.plan().ok_or(ExecutionStoreSaturated)?;
        let mut plan = self.plan_update(slot, next);
        plan.record = Some((target, record));
        Ok(plan)
    }

    /// Plans the change of the order in `slot` to `next`, binding a newly
    /// learned venue identifier (the caller has checked it is bound nowhere
    /// else). Pure.
    pub(crate) fn plan_update(&self, slot: u32, next: Order) -> OrderPlan {
        let old = self.order_at(slot);
        let bind = match (old.exchange_id(), next.exchange_id()) {
            (None, Some(id)) => Some(id),
            _ => None,
        };
        let delta = |before: bool, after: bool, count: usize| match (before, after) {
            (false, true) => count + 1,
            (true, false) => count - 1,
            _ => count,
        };
        let settles = next.is_settled();
        let uncertain = delta(
            old.is_uncertain(),
            next.is_uncertain() && !settles,
            self.uncertain,
        );
        let missing = delta(
            !old.missing_executions().is_zero(),
            !next.missing_executions().is_zero() && !settles,
            self.missing,
        );
        OrderPlan {
            slot,
            next,
            bind,
            reservations: self.reservations.replacing(Some(&old), &next),
            uncertain,
            missing,
            record: None,
        }
    }

    /// Commits a planned change. Infallible. A settled order is moved to the
    /// tombstones and its slot released. Returns whether it was released.
    pub(crate) fn commit_update(&mut self, plan: OrderPlan) -> bool {
        let index = plan.slot as usize;
        if let Some(id) = plan.bind {
            self.by_exchange.insert(id, plan.slot);
        }
        if let Some((target, mut record)) = plan.record {
            record.next = self.slots[index].executions;
            let position = match target {
                RecordTarget::Free(position) | RecordTarget::Evict(position) => position,
            };
            if self.executions.insert(target, record) {
                self.counters.executions_evicted += 1;
            }
            self.slots[index].executions = position;
        }
        self.slots[index].order = Some(plan.next);
        self.reservations = plan.reservations;
        self.uncertain = plan.uncertain;
        self.missing = plan.missing;
        if plan.next.is_settled() {
            self.release(plan.slot, plan.next);
            true
        } else {
            false
        }
    }

    /// Moves a settled order to the tombstones and frees its slot. Its
    /// reservation is already zero (settled means nothing more can execute
    /// and every reported execution is applied).
    fn release(&mut self, slot: u32, order: Order) {
        debug_assert!(order.reserved().is_zero());
        let evicted = self.tombstones.insert(Tombstone {
            client_id: order.client_id(),
            exchange_id: order.exchange_id(),
            side: order.side(),
            price: order.price(),
            quantity: order.quantity(),
            status: order.status(),
            cumulative_filled: order.filled(),
        });
        if evicted {
            self.counters.tombstones_evicted += 1;
        }
        self.by_client.remove(&order.client_id());
        if let Some(id) = order.exchange_id() {
            self.by_exchange.remove(&id);
        }
        let entry = &mut self.slots[slot as usize];
        let chain = entry.executions;
        entry.order = None;
        entry.executions = NONE;
        if entry.generation == u32::MAX {
            // Never reuse: a wrapped generation could revive stale handles.
            self.counters.retired_slots += 1;
        } else {
            entry.generation += 1;
            self.free.push(slot);
        }
        self.executions.release_chain(chain);
        self.live -= 1;
        self.counters.released += 1;
    }

    /// Execution identities this process still remembers (pinned and
    /// evictable), in storage order.
    pub fn remembered_executions(&self) -> impl Iterator<Item = &ExecutionRecord> {
        self.executions.records.iter().filter_map(Option::as_ref)
    }

    /// Execution identities the store can hold.
    pub fn execution_capacity(&self) -> usize {
        self.executions.records.len()
    }

    /// Execution identities currently remembered.
    pub fn remembered_execution_count(&self) -> usize {
        self.executions.len()
    }

    /// Every remembered tombstone, in ring order.
    pub fn tombstones(&self) -> impl Iterator<Item = &Tombstone> {
        self.tombstones.entries.iter().filter_map(Option::as_ref)
    }

    /// Restatement candidates only (cold path, never on live state):
    /// replaces every execution identity with the executions of a complete
    /// authoritative history, in that history's order. Executions of orders
    /// for which `pinned` is true are linked to their slot and pinned; every
    /// other execution is evictable immediately, oldest first, as after a
    /// release. Fails, leaving the candidate unusable, when pinned records
    /// would exceed the capacity.
    pub(crate) fn rebuild_executions<'a>(
        &mut self,
        executions: impl Iterator<Item = &'a crate::trading::HistoryExecution>,
        pinned: impl Fn(ClientOrderId) -> bool,
    ) -> Result<(), ExecutionStoreSaturated> {
        self.executions.reset();
        for slot in &mut self.slots {
            slot.executions = NONE;
        }
        for execution in executions {
            let client_id = execution.client_id;
            let live = self.by_client.get(&client_id);
            let exchange_id = match live {
                Some(slot) => self.slots[slot as usize]
                    .order
                    .and_then(|order| order.exchange_id()),
                None => self.tombstone(client_id).and_then(|t| t.exchange_id),
            };
            let target = self.executions.plan().ok_or(ExecutionStoreSaturated)?;
            let position = match target {
                RecordTarget::Free(position) | RecordTarget::Evict(position) => position,
            };
            let keep = live.filter(|_| pinned(client_id));
            let next = keep.map_or(NONE, |slot| self.slots[slot as usize].executions);
            self.executions.insert(
                target,
                ExecutionRecord {
                    execution_id: execution.execution_id,
                    client_id,
                    exchange_id,
                    side: execution.side,
                    price: execution.price,
                    quantity: execution.quantity,
                    fee: execution.fee,
                    fee_currency: execution.fee_currency,
                    next,
                },
            );
            match keep {
                Some(slot) => self.slots[slot as usize].executions = position,
                None => self.executions.release_chain(position),
            }
        }
        Ok(())
    }

    /// Restatement candidates only: replaces the order in `slot` with its
    /// restated value through the ordinary plan and commit, so reservations,
    /// derived counts, settlement and tombstones follow the usual rules.
    /// Returns whether the order settled and was released.
    pub(crate) fn restate_order(&mut self, slot: u32, next: Order) -> bool {
        let plan = self.plan_update(slot, next);
        self.commit_update(plan)
    }

    /// Test and benchmark support: sets a free slot's generation to exercise
    /// retirement without four billion reuses.
    #[doc(hidden)]
    pub fn set_free_slot_generation(&mut self, index: u32, generation: u32) -> bool {
        match self.slots.get_mut(index as usize) {
            Some(slot) if slot.order.is_none() && self.free.contains(&index) => {
                slot.generation = generation;
                true
            }
            _ => false,
        }
    }
}

/// Every execution record is pinned by a retained order: recording one more
/// would require forgetting an identity still needed for deduplication.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ExecutionStoreSaturated;

pub(crate) fn execution_record(
    fill: &crate::execution::Fill,
    client_id: ClientOrderId,
    exchange_id: Option<ExchangeOrderId>,
) -> ExecutionRecord {
    ExecutionRecord {
        execution_id: fill.execution_id,
        client_id,
        exchange_id,
        side: fill.side,
        price: fill.price,
        quantity: fill.quantity,
        fee: fill.fee,
        fee_currency: fill.fee_currency,
        next: NONE,
    }
}

impl ExecutionRecord {
    /// Whether `fill` repeats this execution: same payload and compatible
    /// identifiers.
    pub fn matches(&self, fill: &crate::execution::Fill) -> bool {
        let client = fill.order.client_id.is_none_or(|id| id == self.client_id);
        let exchange = match (fill.order.exchange_id, self.exchange_id) {
            (Some(found), Some(known)) => found == known,
            _ => true,
        };
        client
            && exchange
            && fill.side == self.side
            && fill.price == self.price
            && fill.quantity == self.quantity
            && fill.fee == self.fee
            && fill.fee_currency == self.fee_currency
    }
}

/// A copy of `vector` with the same capacity. `Vec::clone` keeps only the
/// length; the stores reserve their capacity once and must never grow, so a
/// clone (a restatement candidate, a test snapshot) keeps it too.
pub(crate) fn clone_reserved<T: Clone>(vector: &Vec<T>) -> Vec<T> {
    let mut copy = Vec::with_capacity(vector.capacity());
    copy.extend_from_slice(vector);
    copy
}

impl Clone for ExecutionStore {
    fn clone(&self) -> Self {
        Self {
            records: clone_reserved(&self.records),
            free: clone_reserved(&self.free),
            index: self.index.clone(),
            evictable: clone_reserved(&self.evictable),
            evictable_head: self.evictable_head,
            evictable_len: self.evictable_len,
        }
    }
}

impl Clone for OrderManager {
    fn clone(&self) -> Self {
        Self {
            ids: self.ids,
            slots: clone_reserved(&self.slots),
            free: clone_reserved(&self.free),
            by_client: self.by_client.clone(),
            by_exchange: self.by_exchange.clone(),
            tombstones: self.tombstones.clone(),
            executions: self.executions.clone(),
            reservations: self.reservations,
            live: self.live,
            uncertain: self.uncertain,
            missing: self.missing,
            counters: self.counters,
            occupied: self.occupied,
        }
    }
}
