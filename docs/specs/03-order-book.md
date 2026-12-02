# Lot 03 — Order Book Engine

Written for: the engineer implementing or extending the order book and the reviewer of its contract.

Status: approved decisions of 2026-12-01 recorded here before implementation; implemented in Lot 03 ([delivery](../deliveries/03-order-book.md), [ADR 0006](../adr/0006-order-book-engine.md)). The input contract is the Lot 02 `MarketDataUpdate`; the capture format (Lot 02B, [ADR 0005](../adr/0005-market-capture-and-dependencies.md)) is unchanged.

## 1. Scope

- A deterministic, single-writer L2 order book that replaces its contents with each accepted Hyperliquid snapshot.
- Indicators: best bid, best ask, spread, exact midpoint, cumulative bid and ask quantity, quantity imbalance.
- An explicit state model that separates a tradable (quotable) book from a book kept for diagnostics.
- One shared maximum depth of 64 levels per side across the market data pipeline.

Out of scope: order management, strategies, inventory, risk, private streams, `trades`, execution, backtesting, dashboards. Pricing-specific freshness is revisited in Lot 05.

## 2. Shared maximum depth

`mm_domain::MAX_BOOK_DEPTH = 64` is the only depth limit. Every other limit derives from it.

| Boundary | Rule |
| --- | --- |
| Feed configuration | `max_depth` in `1..=MAX_BOOK_DEPTH` (`mm_hyperliquid::config::DEPTH_RANGE` is defined from it). Default 64. |
| Hyperliquid adapter | The decode buffer never holds more than `max_depth` levels; a longer side fails with `DepthExceeded` while decoding, before the buffer grows. |
| Domain snapshot | `ValidatedBookSnapshot` refuses a side longer than `MAX_BOOK_DEPTH`. |
| Capture header | `config.max_depth` in `1..=MAX_BOOK_DEPTH`; 65 and above fail header validation (writer and reader). |
| Capture codec | Encoder and decoder refuse a side above `min(header max_depth, MAX_BOOK_DEPTH)`. Counts are checked before any level is read. |
| Order book | Fixed arrays of `MAX_BOOK_DEPTH` levels per side. |

Oversized data is refused explicitly; no boundary truncates a side. The binary layout, schema identifiers and golden fixture are unchanged. A capture whose header declares a depth above 64 is no longer supported and fails qualification with `max depth N is outside 1..=64`; existing files are neither migrated nor deleted. The largest legitimate snapshot payload is now 2,612 bytes (64 levels per side).

## 3. Domain types (`mm-domain`)

| Type | Contract |
| --- | --- |
| `BookLevel { price: Price, quantity: Quantity, order_count: u32 }` | Moved from `mm-engine`. Plain data; the snapshot enforces level rules. |
| `BookSide { Bids, Asks }` | Side named in errors. Also used by the capture codec errors. |
| `check_book_sides(bids, asks)` | The structural rules, once: each side at most `MAX_BOOK_DEPTH` (checked first), positive quantity and order count (price is positive by type), bids strictly descending, asks strictly ascending (uniqueness follows), best bid strictly below best ask. Empty and one-sided books are valid. No allocation. |
| `BookInvariantError` | `DepthExceeded`, `ZeroQuantity`, `ZeroOrderCount`, `Unordered`, `DuplicatePrice` (with side and index), `Crossed`, `Locked`. |
| `ValidatedBookSnapshot` | Private `instrument`, `exchange_time`, `bids`, `asks`. Built only by `new` (owned vectors) or `from_slices` (validates, then copies into exactly sized vectors). Read through accessors. |
| `Spread` | `ask − bid` in price atoms, positive: `Spread::between(bid, ask)` returns `None` unless `bid < ask`. |
| `MidPrice { twice_atoms: u128 }` | `bid_atoms + ask_atoms` with an implicit denominator of 2. Exact, never rounded to a `Price`; `integer_atoms()` and `has_half_atom()` decompose it exactly. Infallible: two `u64` fit in `u128`. |
| `CumulativeQuantity(u128)` | Sum of level quantities in quantity atoms. |
| `Imbalance { numerator: i128, denominator: u128 }` | `(bid − ask) / (bid + ask)`, unreduced. `from_quantities` returns `ImbalanceError::NoLiquidity` when both are zero and `Overflow` when a checked step fails. `−1`, `0` and `+1` are exact (`numerator == −denominator`, `0`, `denominator`). No floating point. |

`MarketDataUpdate.snapshot` is a `ValidatedBookSnapshot`. The event's fields, meaning and sharing (`Arc`) are unchanged; only invariant-carrying construction is new. The engine's old `BookSnapshot` with public fields is removed.

## 4. Where each rule is checked

| Rule | Adapter | Domain snapshot | Capture writer and reader | Order book |
| --- | --- | --- | --- | --- |
| Decimal syntax, scale, overflow; size precision (`szDecimals`) | Yes | — | — (no decimal text in the format) | — |
| Depth, positive fields, order, uniqueness, not crossed or locked | Yes, through `check_book_sides` on the decode buffer | Yes, at construction | Yes: layout (depth, nonzero) and qualification through `check_book_sides` | No: trusted through the type |
| Instrument, generation, sequence, monotonic receipt time, freshness, gate | Source rules (Lot 02) | — | Sequence and time rules of the capture | Yes (contextual) |

The adapter checks the decode buffer before deduplication, then builds the owned snapshot with `from_slices`, which re-runs the same linear check on the copy (defence in depth on the producer path; measured in the delivery). The persistence boundary keeps every Lot 02B qualification rule; its ordering and crossing rules now call the domain function.

## 5. Order book (`mm-engine::book`)

### 5.1 Storage and memory

```text
OrderBook                                                     5,264 bytes, align 16
├─ instrument, max_age
├─ depth: BookDepth                                            5,152 bytes
│   ├─ bids: Side { levels: [BookLevel; 64],                   64 × 24 = 1,536
│   │               cumulative: [CumulativeQuantity; 64],      64 × 16 = 1,024
│   │               len }
│   └─ asks: Side { … }
├─ snapshot: Option<SnapshotMeta { generation, sequence, received_at, exchange_time }>
├─ fault: Option<Fault { generation, error }>
└─ counters { accepted, discarded, rejected }
```

`BookDepth` is the public storage type (data only, no eligibility): `replace(&ValidatedBookSnapshot)`, `bids()`, `asks()`, `quantity(side, levels)`. `OrderBook` composes it with the context and the state model.

- Array of Structures: each level keeps its typed price, quantity and order count together. No Structure of Arrays, SIMD or manual alignment without profiling evidence and approval.
- Standard Rust only: no `ArrayVec`, `SmallVec`, `MaybeUninit`, `unsafe` or heap-backed book storage. Unused slots hold a constant filler level (`price` 1 atom, `quantity` 0, `order_count` 0) and are never exposed: every accessor slices `levels[..len]`.
- Memory is measured with `size_of` and `align_of` and reported in the delivery. The in-memory `BookLevel` (24 bytes, alignment 8) differs from the 20-byte serialized level of the capture format.

### 5.2 Application

`apply(&mut self, update: &MarketDataUpdate, gate: &GenerationGate) -> Result<Applied, ApplyError>`:

1. **Gate.** `gate.current() != Some(update.generation)`: `Discarded`. Old-generation updates still queued are dropped here.
2. **Faulted generation.** The update's generation has faulted: `Discarded`.
3. **Contextual checks**, any failure returns `ApplyError` and faults the update's generation:
   - instrument equals the configured instrument (`InstrumentMismatch`);
   - generation is not older than the book's (`GenerationRegression`);
   - sequence is the next one: `last + 1` in the same generation, `1` in a newer one (`SequenceGap`);
   - receipt time is not earlier than the last accepted receipt time (`ObservationTimeRegression`). Equal times are valid.
4. **Commit**, infallible: copy each side into its array, rebuild its prefix sums, set its length, store the snapshot metadata, clear a fault of an older generation. A shorter snapshot replaces the previous logical depth completely.

The commit cannot fail halfway: every contextual check precedes it; its only fallible step, borrowing destination slices of the snapshot's lengths (`CapacityExceeded`, unreachable for a validated snapshot of at most 64 levels), precedes its first write; and prefix sums accumulate `u64` quantities in a `u128`, which cannot overflow for any slice that fits in memory ((2^64 − 1)² < 2^128; a compile-time assertion pins `usize` to at most 64 bits). A 64-level side sums below 2^70. No allocation, double buffering, sorting, lock or pointer swap. A rejected or discarded update changes only the fault marker and counters, never levels, lengths, prefix sums or metadata.

A faulted generation stays non-quotable until a snapshot of a newer generation is accepted. Since Lot 07 the consumer conditionally revokes exactly the faulted generation, waking the source to reconnect. Lot 07-R1 publishes that cause separately from plain eligibility revocation. A plain shutdown revocation closes admission while the source waits for the shutdown notification. The single source opens strictly increasing generations. A delayed fault cannot revoke a replacement generation.

### 5.3 State model

`state(&self, gate, now) -> BookState`:

| State | Meaning |
| --- | --- |
| `Unavailable` | No snapshot has been accepted. |
| `Quotable` | Every rule below holds. |
| `NonQuotable(reason)` | A book is retained for diagnostics; it must not be used to trade. |

Reasons, in order of precedence: `GateLatched`, `GateRevoked`, `GenerationFaulted(ApplyError)` (the generation the gate names faulted, including a new generation whose first snapshot was rejected), `GenerationNotCurrent` (the gate names another generation, typically a newer one with no snapshot yet), `ClockFault` (`now` precedes receipt), `Stale` (age `≥ max_age`), `EmptyBook`, `MissingBids`, `MissingAsks`. A rejected update before any accepted snapshot leaves the state `Unavailable`; `fault()` reports it.

### 5.4 Views

- `quotable_view(&self, gate: &GenerationGate, now: MonotonicNanos) -> Option<QuotableView<'_>>`: the trading-facing API, `Some` only in `Quotable`. It re-reads the gate on every call. `QuotableView` returns non-optional best bid, best ask, spread and midpoint.
- `diagnostic_view(&self) -> Option<BookView<'_>>`: the last accepted book whatever its state; optional best prices. The name and type keep diagnostics separate from the trading path.
- Both borrow the engine immutably; consumers cannot mutate the book.
- A `QuotableView` guarantees eligibility at acquisition time, not permanent validity: the gate can be revoked and the book can age right after it is taken. Acquire it immediately before each use; the Lot 07 risk and execution authorization boundary must recheck generation validity and freshness before authorizing an order.

Freshness uses only `MonotonicNanos` (`now − received_at`), never wall time. The default limits are the feed profile freshness: 10 s for `standard` (the Lot 02 qualification threshold), 3 s for the experimental `fast` profile. They are not validated quoting parameters.

### 5.5 Indicators

| Indicator | Computation | Cost |
| --- | --- | --- |
| Best bid / ask | `levels[0]` of each side | O(1) |
| Spread | `ask − bid` on demand | O(1) |
| Midpoint | `MidPrice::between(bid, ask)` on demand | O(1) |
| Cumulative quantity at `n` levels | `cumulative[min(n, len) − 1]`, precomputed at apply | O(1) |
| Imbalance at `n` levels | from the two cumulative quantities, checked `i128`/`u128` | O(1) |

Depth queries: `n = 0` gives zero quantity; an empty side gives zero; `n` beyond the stored depth uses every stored level. Imbalance with zero total quantity returns `ImbalanceError::NoLiquidity`. No floating point in the domain or the engine.

## 6. Application integration (`mm-app`)

The market consumer owns one `OrderBook` and applies every dequeued update; it replaces the Lot 02 `MarketView` stand-in, which is removed. Bounded queues, capture-first publication, the gate, the capture thread, reconnect and overflow policies are unchanged. The consumer re-evaluates the state on gate changes, on updates and at the freshness deadline.

Diagnostics stay outside the engine: the periodic status line and the per-snapshot debug line show instrument, generation and sequence, state, bid and ask depth, best bid and ask, spread, exact midpoint, imbalance at `--imbalance-depth` levels (default 5, `1..=64`), snapshot age and the non-quotability reason. The session report prints the final book state.

## 7. Tests and gate

- Domain: valid, unordered, duplicate, crossed, locked, zero quantity and count, empty and one-sided, depths 1, 5, 20, 64 accepted, 65 and 1,024 refused; indicator arithmetic at boundaries including `u64::MAX` prices and quantities.
- Engine: replacement (shorter, longer, empty, one-sided), no exposure of unused slots, atomicity of rejected updates, generation, sequence, instrument, time and freshness rules under a virtual clock, delayed old-generation events, recovery after stale data; deterministic property-style tests with a seeded generator against a reference model.
- Capture: golden fixture byte-identical, CRC and integrity tests unchanged, header depth 64 accepted and 65 refused, oversized records refused, export unchanged.
- Allocation: zero blocks during steady-state application and queries (`dhat`), separately from owned-event construction, engine initialization and diagnostic formatting.
- Benchmarks at 5, 20 and 64 levels in release on Linux (WSL), several processes, raw results in `docs/benchmarks/03-order-book/`.
