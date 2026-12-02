# ADR 0007 — Order and Position Management

**Status** Proposed with Lot 04 (2026-12-02); review returned NO-GO; amended by Lot 04-R1 (decisions 12–17), Lot 04-R2 (decisions 18–20; decision 20 approved by the owner as option C and recorded in [ADR 0008](0008-accounting-restatement.md)) and Lot 04-R3 ([ADR 0009](0009-execution-authorization-and-evidence-authority.md)). Items 18 and 19 below are owner decisions 21 and 22; the owner decision register in ADR 0009 maps every owner decision number to the item that states it. Implemented in [Lot 04](../deliveries/04-order-position-management.md), [Lot 04-R1](../deliveries/04-r1-accounting-integrity.md) and [Lot 04-R2](../deliveries/04-r2-accounting-recovery.md). Specification: [04-order-position-management](../specs/04-order-position-management.md). Completes the accounting proposals of [ADR 0002](0002-units-and-time.md).

## Context

Later lots (pricing, inventory, risk, Testnet execution, replay) need an order lifecycle and an instrument ledger that stay correct under asynchronous, duplicated, delayed and contradictory venue facts, with bounded memory and no allocation on the engine path. Venue execution semantics (amendment behavior, fill identity fields, terminal cumulative quantities) are not yet verified against Testnet; Lot 04 must not assume them.

## Decision

1. **One writer, one state.** `TradingState` owns the order manager, position manager and reconciliation state; `process(&Input)` is the only mutator. A fill commits order, reservations, execution identity, position, realized PnL and fees together.
2. **Enum state machine in the domain.** `mm_domain::Order` has private fields and pure transitions returning the next value (`Transition::Changed` or `Unchanged(Duplicate | Stale)`) or a typed error. Execution state (`filled`), venue-reported state (`reported`) and outstanding requests (cancel, amend, each `Sent` or `Uncertain`) are separate fields. No typestate.
3. **Prepare and commit, no rollback.** All checks and checked arithmetic produce plans; commits are assignments and index insertions whose preconditions were established. Refusals may raise requirements and retain events, never touch financial state.
4. **Preallocated generational arena and fixed indexes.** Slots with `u32` generations (retired at `u32::MAX`), LIFO free list, open-addressing indexes (linear probing, load ≤ 1/2, backward-shift deletion, fixed SplitMix64 hash). Defaults: 4,096 orders, 4,096 tombstones, 16,384 execution identities, 1,024 funding identities, 256 unresolved events, each configurable within `1..=2²⁴`. Nothing grows during trading.
5. **Release on settlement.** A slot is released only when its order is terminal and every reported execution is applied; a tombstone keeps identity, status, quantity and final cumulative. Tombstones never prove that a late execution is a duplicate.
6. **Pinned execution identities.** Identities of retained orders are never evicted, so a miss for a retained order means a new execution; identities become evictable when their order is released. Saturation by pinned identities refuses the fill.
7. **Client order identifiers** `session << 64 | counter`, Hyperliquid `cloid`-compatible, deterministic, exhaustion refused. The session must be durably established before emission (Lot 08); not claimed by Lot 04.
8. **Weighted average cost** on aggregate entry cost, truncated proportional allocation with the residual kept, exact flips, 256-bit multiply-divide. Unrealized PnL from an exact half-atom `ValuationPrice`, rounded toward negative infinity; missing or stale valuations give no PnL.
9. **Conservative reservations.** Pending, unknown, uncertain and reported-but-unapplied executions stay reserved; amendments reserve the maximum of old and new quantity under the atomic-amendment assumption; cancel-and-replace reserves both orders.
10. **Fail-closed reconciliation.** Reconciliation obligations block placement and amendment (not cancellation); uncertain outcomes, missing executions and unattributed events block as derived conditions. Superseded in detail by decision 13.
11. **Write-ahead journal contract** defined; an in-memory adapter qualifies determinism and replay. No durability claimed.

## Amendment — Lot 04-R1 (2026-12-02)

The review found that matching positions and open orders could clear unresolved financial discrepancies, that answers to an earlier request could resolve a later one, that a lost event could be reported as parked, that order evidence checked identifiers only, and that representable PnL results could be refused because an intermediate value overflowed.

12. **Request identities.** Every cancellation and amendment request has a `RequestId` (monotonic, exhaustion refused). Answers carry it; a bounded `RequestLedger` (8,192 records) classifies answers to non-pending requests as duplicate, stale or contradictory; an answer never mutates another request.
13. **Obligation-based reconciliation.** Each retained refused event is an obligation with its reason; lost events, position divergences and failed history verifications are unbacked obligations. Resolutions are per event (retry), by verified order evidence (non-financial events only), or by a verified complete history (everything). Position and open-order consistency alone never resolve a financial obligation; no reason is cleared wholesale.
14. **Complete order evidence.** Evidence lists every open order with side, price, quantity, cumulative and optional remaining quantity, sorted and unique; a pending amendment makes the parameters in force undeterminable and fails verification.
15. **History verification, not restatement.** A complete venue history (contract: complete since a flat session start, venue execution order, continuity, Lot 08 provenance) is verified by exact venue-order WAC replay against local accounting, counts, payloads and per-order totals. Local accounting is `Provisional` until such a verification; a mismatch, including one caused only by execution order, raises `AccountingDivergence` and stays blocked. Restating local accounting from a history is a separate decision requiring approval; it is not implemented.
16. **Explicit loss.** A lost event is an explicit failure and an unbacked obligation; attribution failures are re-retained and counted.
17. **Exact arithmetic boundaries.** Realized and unrealized PnL subtract in `u128` with an exact signed difference; net PnL sums in a 256-bit accumulator; only final results must fit `i128`. An arbitrary-precision oracle (Python standard library) qualifies 72 boundary vectors.

Consequences: 655,360 more preallocated bytes (request ledger and larger order slots), about 5.0 MB in total; amendments and cancellations cost one ledger insertion and lookup; reconciliation with history is a cold path that allocates.

## Amendment — Lot 04-R2 (2026-12-02)

18. **Amendment inference narrowed.** Executions or a reported cumulative beyond the confirmed quantity while an amendment is pending prove, under the atomic-amendment assumption, that the amended *quantity* was in force; they prove neither the amended price nor the venue's answer. A live order keeps its confirmed price and quantity and its pending amendment (`Sent` or `Uncertain`, so uncertainty keeps blocking placement); the reservation stays `max(old, new) − filled`. At a terminal transition the amended quantity is adopted (the final cumulative cannot exceed the quantity in force), never the price, and the request is recorded `Evidenced`: a later acceptance is consistent, a later rejection a contradiction. Supersedes the adoption rule implemented in Lot 04-R1 (specification section 3.2). Lot 08 must supply an authoritative order report carrying the price and quantity in force.
19. **Cancellation availability.** An answer to a request whose ledger record was evicted is correlated when the live order still holds that request as pending (the order carries the identity); before, a saturated ledger made such answers unmatchable. The last `order_capacity` request identifiers are reserved for cancellations: amendments and cancel-replace are refused with `ReservedForCancellation` before they could consume them. Beyond full exhaustion no request is representable; the independent emergency path (venue-side cancellation reported through authoritative facts without a request identity) is a Lot 07 and Lot 08 contract. Store clones keep their reserved capacity.
20. **Accounting restatement (option C, approved by the owner).** See [ADR 0008](0008-accounting-restatement.md). Decision 15 is extended: verification still never replaces accounting; an explicit, qualified and audited restatement may.

Items 18 and 19 were numbered by Lot 04-R2 and approved by the owner as decisions 21 and 22 (2026-12-03); their item numbers are kept so that existing references stay valid.

## Amendment — Lot 04-R3 (2026-12-03)

Recorded in [ADR 0009](0009-execution-authorization-and-evidence-authority.md) (owner decisions 23 to 31): execution mode and authorization separate from accounting status; evidence authority by provenance and mode (`SimulatedVenue` added; internally validated evidence never resolves, proves an absence or restates); per-event and per-reason resolution with scope (item 13 refined: a verified history no longer resolves everything); strict three-sequence consistency boundary; recovery memory budget and journal memory limit; refusal classes; saturating obligation counts.


## Alternatives

| Alternative | Outcome |
| --- | --- |
| Typestate orders (`Order<Open>` …) | Rejected: venue events arrive for orders whose state the caller does not know statically; every handler would re-dispatch at runtime. |
| `HashMap` / `BTreeMap` storage | Rejected: growth allocates on the hot path and capacity is not a startup property. |
| FIFO or LIFO lot accounting | Rejected: needs a lot list per position (unbounded or capped), and Hyperliquid reports a single averaged entry; WAC keeps one cost aggregate. |
| Storing the average entry price | Rejected: rounding at every fill drifts; the aggregate cost is exact and the average is derived. |
| Rollback after partial mutation | Rejected: every mutation would need an undo path that can itself fail; prepare/commit has none. |
| Treating a dedup cache miss as novelty | Rejected: after eviction it double-counts replays. |
| Keyed (randomized) hashing | Deferred: it breaks bit-exact replay of index layouts; identifiers come from this engine and the venue. |

## Consequences

- About 4.4 MB of preallocated memory at default capacities; zero steady-state allocations, measured.
- Expected O(1) lookups; adversarial identifier collisions degrade to O(cluster), measured in the benchmarks.
- Placement can stop for reconciliation; trading continuity is subordinate to accounting integrity.
- Lot 07 decides limits from `Exposure`; Lot 08 must supply terminal cumulative quantities, execution identity mapping, stream continuity, aligned position snapshots, durable session and journal, and confirm amendment semantics.
