# ADR 0006 — Order Book Engine

**Status** Accepted. Decisions approved by the project owner for Lot 03 on 2026-12-01; implemented in [Lot 03](../deliveries/03-order-book.md). Specification: [03-order-book](../specs/03-order-book.md).

## Context

Hyperliquid `l2Book` messages are complete snapshots, not deltas. On Testnet the documented stream was observed to carry 20 levels per side and the experimental `fast` stream 5 ([ADR 0004](0004-book-stream-profile.md)); this is observed feed behavior, not a depth the protocol documentation guarantees, so the code never assumes it: every boundary enforces its own limit. Lot 02 delivered validated snapshots as `Arc<MarketDataUpdate>` with a consumer-side `MarketView` stand-in, and Lot 02B left a contract open: the feed and capture accepted up to 1,024 levels per side while the approved book capacity was 64. Later lots (pricing, inventory, risk) need a book that is deterministic, cheap to update and query, and impossible to mistake for a tradable book when it is stale or from an invalidated connection.

## Decision

1. **One depth limit.** `mm_domain::MAX_BOOK_DEPTH = 64` is the only limit. Feed configuration (`1..=64`), the adapter decode buffer, the domain snapshot, the capture header and the capture codec all derive from it. Deeper data is refused, never truncated. The binary layout, schema identifiers and golden fixture are unchanged; captures whose header declares more than 64 levels are no longer supported, and none are migrated or deleted (amends [ADR 0005](0005-market-capture-and-dependencies.md)).
2. **Validated snapshot type.** `mm_domain::ValidatedBookSnapshot` has private fields and checked constructors: at most 64 levels per side, positive price (by type), quantity and order count, strictly ordered and therefore unique sides, no crossed or locked top. Empty and one-sided books are valid. `MarketDataUpdate.snapshot` has this type, so every consumer receives the invariant; the engine does not re-check it. `check_book_sides` is the single implementation, used by the adapter, the domain constructors and capture qualification.
3. **Fixed storage, Array of Structures.** The engine-owned `OrderBook` stores `[BookLevel; 64]` per side, a `[CumulativeQuantity; 64]` prefix-sum array per side and logical lengths, in standard safe Rust (no `ArrayVec`, `SmallVec`, `MaybeUninit` or heap storage). Unused slots hold a constant filler and are never exposed. No Structure of Arrays, SIMD or manual alignment without profiling evidence and approval.
4. **Complete replacement.** Each accepted snapshot replaces both sides. All fallible contextual checks run before the commit; the commit (copy, prefix sums, lengths, metadata) cannot fail halfway. No double buffering, sorting, locks or pointer swaps.
5. **Single writer, borrowed views.** One owner mutates the book. Consumers borrow immutable views; no mutex, `RwLock`, atomic book state, worker thread or async dependency in the engine.
6. **Contextual rules in the engine.** Instrument, generation (via the gate), contiguous sequence starting at 1, monotonic receipt time and freshness. A contextual rejection faults the generation: it stays non-quotable until a newer generation delivers an accepted snapshot.
7. **Hybrid indicators, exact arithmetic.** Best prices O(1); spread and midpoint O(1) on demand; cumulative quantities from prefix sums built at application; imbalance O(1) from them. `MidPrice { twice_atoms: u128 }` keeps the half atom; `Imbalance { numerator: i128, denominator: u128 }` is exact and unreduced, with an explicit zero-denominator error. No floating point in the domain or engine.
8. **Diagnostic versus quotable.** `BookState::{Unavailable, Quotable, NonQuotable(reason)}` with explicit reasons. `quotable_view(&self, gate, now)` re-reads the gate and freshness on every call and returns a view whose best prices, spread and midpoint are not optional; `diagnostic_view()` returns the retained book whatever its state. Freshness uses only monotonic time; the 10 s standard threshold remains a qualification value, not a quoting parameter.
9. **`MarketView` retired.** The Lot 02 consumer stand-in is replaced by the order book in the market consumer: one eligibility model instead of two.
10. **Fail-closed ordering (final correction of the Lot 03 review, 2026-12-02).** On every failure that ends a generation, the source revokes the gate (recoverable failures) or latches it (terminal persistence failures: capture overflow or closed capture owner) at the detection site, before any log, counter, await or cleanup. The session revokes before reporting a shutdown. Paths that keep the generation (ignored channels, other symbols, duplicates, reordered or pre-acknowledgement books, unsolicited pongs) do not revoke. A `QuotableView` proves eligibility at acquisition only; the Lot 07 risk and execution boundary must recheck generation and freshness before authorizing an order, and faulted generations need an explicit recovery mechanism by Lot 07.

## Alternatives

| Alternative | Outcome |
| --- | --- |
| Raise the capacity to 1,024 | Rejected: the observed feed depth is 20 levels per side (not a protocol guarantee); 1,024 would multiply the fixed storage by 16 without an observed need. A deeper feed would be refused explicitly, never truncated, and would require amending this ADR. |
| Truncate deeper snapshots to 64 | Rejected: silent data loss changes depth, imbalance and every later decision. |
| `Vec` storage reused in place | Rejected for the book: capacity is a runtime property, and the approved design requires fixed storage. The owned event keeps `Vec` (one copy from the wire, shared by `Arc`). |
| Structure of Arrays (prices, quantities, counts in separate arrays) | Deferred: helps vectorized scans over one field; the book is 5.3 KB, queries are O(1) and replacement copies whole levels. Needs profiling evidence. |
| Double buffering or pointer swap | Rejected: the commit is already infallible, and a second 5 KB buffer adds memory and a second source of truth. |
| Re-validating structure in the engine | Rejected: the type proves it; the engine validates only context. The adapter re-checks its owned copy once (defence in depth on the producer path, a linear pass measured in the delivery). |
| Indicators computed fully on demand | Rejected for cumulative quantities: O(depth) per query; prefix sums make every query O(1) for O(depth) at application, which happens far less often than queries in later lots. |
| Floating-point imbalance and midpoint | Rejected: rounding and non-associativity are not replay-safe; exact integers cost little. |

## Consequences

- Invalid books are unrepresentable on the event path: tests that injected disordered or zero-quantity books into the capture writer now prove the type refuses them and that the reader still refuses them in raw frames. The writer keeps applying the reader's rules to every frame it writes.
- The book needs no allocation after construction; owned events remain 3 allocations per snapshot on the feed thread.
- The engine refuses to join a generation mid-stream (sequence must start at 1). The live consumer always sees a generation from its first snapshot; a replay must start at a generation boundary.
- A faulted generation needs a reconnection to recover. Lot 03 has no channel from the engine to the source; the source reconnects only on its own rules. Lot 07 risk control must add an explicit resubscription request if needed.
- Changing `MAX_BOOK_DEPTH` is a material change: it alters book memory, the capture header range and the largest capture record, and requires amending this ADR and ADR 0005.
