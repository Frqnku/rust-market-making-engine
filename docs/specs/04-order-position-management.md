# Order and Position Management specification (Lot 04)

**Status** Implemented in [Lot 04](../deliveries/04-order-position-management.md), hardened in [Lot 04-R1](../deliveries/04-r1-accounting-integrity.md) (request identities, obligation-based reconciliation, complete order evidence, history verification, exact arithmetic boundaries), completed in [Lot 04-R2](../deliveries/04-r2-accounting-recovery.md) (accounting restatement and recovery, amendment inference narrowed, cancellation availability), safety-hardened in [Lot 04-R3](../deliveries/04-r3-final-safety.md) (execution authorization separate from accounting, evidence authority, per-event resolution with scope, strict consistency boundary, recovery memory budget). Decisions: [ADR 0007](../adr/0007-order-and-position-management.md), [ADR 0008](../adr/0008-accounting-restatement.md), [ADR 0009](../adr/0009-execution-authorization-and-evidence-authority.md). Units: [financial model](financial-model.md).

## 1. Scope and ownership

One engine writer owns a `TradingState`: the `OrderManager` (orders, identities, tombstones, execution identities, reservations), the `PositionManager` (weighted average cost, fees, funding, valuation), the `RequestLedger` (request identities and outcomes) and `Reconciliation` (obligations, unresolved events). Every change goes through `TradingState::process(&Input) -> Result<Outcome, ProcessError>`, synchronously, in engine sequence order. No lock, thread, async runtime, serialization framework or venue API is involved; `mm-domain` holds the pure rules (`Order`, `PositionAccounting`, amounts, identifiers, `mul_div`), `mm-engine` the stateful stores.

The `TradingConfig` fixes the execution mode (`Simulation` or `Venue`, the default) and the recovery budget; `authorization()` decides whether exposure-increasing actions may proceed (section 13).

Not in scope: venue requests and private streams (Lot 08), risk limits and approval (Lot 07), venue authentication and the durable journal (Lot 08), multi-instrument or account margin accounting.

## 2. Inputs

| Input | Meaning | Blocked by a placement block |
| --- | --- | --- |
| `Place(OrderParams)` | Register an order with the next client identifier; refused unless `authorization()` allows it (section 13) | yes |
| `Cancel { client_id }` | Record a cancellation request; returns its `RequestId` | no (risk-reducing) |
| `Amend { client_id, price, quantity }` | Record an amendment request (new total quantity); returns its `RequestId`; authorized like a placement | yes (can add exposure) |
| `CancelReplace { client_id, replacement }` | Cancellation request and a new order in one step; authorized like a placement | yes |
| `Execution(ExecutionEvent)` | Venue fact: acknowledgement, rejection, placement timeout, fill, order report, cancel and amend answers and timeouts | no |
| `Funding(FundingEvent)` | One funding settlement with its identity | no |
| `PositionObservation(SignedQuantity)` | Venue position, compared with the local one | no |
| `Retry { id }` | Reprocess one retained event (explicit per-event resolution) | no |
| `Reconcile(ReconciliationEvidence)` | Verify position, complete open-order evidence and, optionally, a complete history, collected at the current venue sequence; resolve what authoritative evidence covers (section 10); never replaces accounting | no |
| `BeginRecovery` | Open (or re-arm) a recovery and fix its consistency boundary; any later venue fact invalidates it (section 12) | no |
| `AbandonRecovery` | Close the open recovery without restating; obligations stay | no |
| `Restate(RestatementEvidence)` | Restate accounting from complete, qualified evidence, authoritative for the execution mode, at the open recovery's boundary (section 12) | no |

A recovery blocks placements, amendments and cancel-replace while it is open (`PlacementBlock::RecoveryInProgress`); cancellations stay available. Venue facts (`Execution`, `Funding`, `PositionObservation`, `Retry`) advance the venue sequence (`Input::is_venue_fact`).

Producer contracts: every request-specific answer and timeout (`CancelRejected`, `CancelTimedOut`, `AmendAccepted`, `AmendRejected`, `AmendTimedOut`) carries the `RequestId` of the request it answers, which the adapter establishes from its own request correlation, never from guesswork; an answer it cannot correlate is not emitted as a request answer (the order status is then established by an authoritative `OrderReport`). `CancelConfirmed` is an authoritative order fact and carries the `RequestId` only when correlated. A terminal confirmation (`CancelConfirmed`, `OrderReport` `Filled`/`Canceled`) carries the final cumulative executed quantity; a fill carries a venue-scoped `ExecutionId`, at least one order identifier and its fee currency; no event carries a guessed identifier. A position observation is meaningful only when aligned with the execution stream (every execution it includes already delivered); the Lot 08 adapter must guarantee that alignment.

## 3. Order lifecycle

### 3.1 State

`Order` keeps, separately: status (`PendingNew`, `Open`, `PartiallyFilled`, `Filled`, `Canceled`, `Rejected`, `Unknown`); `acknowledged`; confirmed `price` and `quantity` (requested until acknowledged); `filled`, the locally applied executions; `reported`, the highest cumulative executed quantity the venue reported; a pending cancellation (its `RequestId`, `Sent` or `Uncertain`); a pending amendment (its `RequestId`, requested price, total quantity, `Sent` or `Uncertain`); the venue identifier once known. `Filled`, `Canceled`, `Rejected` are terminal. Terminal transitions clear pending requests.

`ceiling = max(quantity, pending amendment quantity)`: the largest quantity that may be in force.

### 3.2 Transition table

Columns are the current status; `PN` PendingNew, `U` Unknown, `O` Open, `PF` PartiallyFilled, `F` Filled, `C` Canceled, `R` Rejected. *dup* and *stale* are accepted without change (`Outcome::Unchanged`). Errors leave the order unchanged.

| Event | PN | U | O | PF | F | C | R |
| --- | --- | --- | --- | --- | --- | --- | --- |
| `Acknowledged(x)` | O (PF if executions) | O / PF | dup, or binds | PF (binds) | binds or dup; no regression | binds or dup | `Contradiction` |
| `PlacementRejected` | R if no execution and not acknowledged | R, same condition | `Contradiction` | `Contradiction` | `Contradiction` | `Contradiction` | dup |
| `PlacementTimedOut` | U | dup | stale | stale | stale | stale | stale |
| `Fill(q)` | PF, or F at ceiling | PF / F | PF / F | PF / F | F while `filled + q ≤ reported` (catch-up), else `Overfill` | same, C stays C | `Contradiction` |
| `Report Open(n)` | PF/O, ack, `reported = max` | same | same | same | stale if `n ≤ reported`, else `UnexpectedCumulative` | same | `Contradiction` |
| `Report Filled(n)` | F if `n` equals the quantity or the pending amendment's, `n ≥ filled`, `n ≥ reported` | same | same | same | dup if `n = reported`, else `UnexpectedCumulative` | `Contradiction` | `Contradiction` |
| `Report Canceled(n)` / `CancelConfirmed(n)` | C if `filled ≤ n ≤ ceiling` and `n ≥ reported` | same | same | same | `Contradiction` | dup if `n = reported`, else `UnexpectedCumulative` | `Contradiction` |
| `Report Rejected(0)` | R (as `PlacementRejected`) | R | `Contradiction` (acknowledged) | `Contradiction` | `Contradiction` | `Contradiction` | dup |
| `Cancel` (request `r`) | cancel `r` `Sent` | `Sent` | `Sent` | `Sent` | `Terminal` | `Terminal` | `Terminal` |
| `CancelRejected(r)` | clears request `r`, or stale if `r` is not pending | same | same | same | stale | stale | stale |
| `CancelTimedOut(r)` | `r`: `Sent → Uncertain`; dup if `Uncertain`; stale if `r` is not pending | same | same | same | stale | stale | stale |
| `Amend` (request `r`) | `NotAcknowledged` | `NotAcknowledged` | amend `Sent` | amend `Sent` | `Terminal` | `Terminal` | `Terminal` |
| `AmendAccepted(r)` | stale | stale | applies `r` (F if `filled` = new quantity) | same | stale | stale | stale |
| `AmendRejected(r)` | stale | stale | clears `r` (F if `filled` = quantity) | same | stale | stale | stale |
| `AmendTimedOut(r)` | stale | stale | `r`: `Sent → Uncertain`; dup; stale | same | stale | stale | stale |

Further rules: a request while one is outstanding is `RequestPending` (a cancellation is allowed while an amendment is pending; nothing else); an amendment must change price or quantity, exceed `filled` and not be below `reported` (`InvalidAmendment`); a fill on the wrong side is `SideMismatch`; a zero quantity is `ZeroQuantity`; a venue identifier different from the bound one is `ExchangeIdConflict`; a report `n > ceiling` is `Overfill`; an amendment accepted or rejected while executions exceed the new or confirmed quantity is `Contradiction`. A fill carrying a venue identifier binds it (`on_identified`) without acknowledging.

**Amendment inference (Lot 04-R2).** Executions (or a reported cumulative) beyond the confirmed quantity while a larger amendment is pending establish, under the atomic-amendment assumption, only that the amended *quantity* was in force (`Order::amendment_evidenced`). They establish neither the amended price nor the venue's answer, and the order keeps its confirmed price and quantity and its pending amendment with its state (`Sent`, or `Uncertain` which keeps blocking placement). The reservation stays `max(quantity, amended) − filled`. A later acceptance applies the amendment (price included); a later rejection is a `Contradiction`. At a terminal transition (a fill reaching the ceiling, `Filled` at the amended quantity, `Canceled` or `CancelConfirmed` beyond the confirmed quantity) the amended quantity is adopted, never the price, and the request outcome is `Evidenced`. Lot 04-R1 adopted price and quantity and recorded `Accepted`; that exceeded the evidence. Required from the Lot 08 adapter: an authoritative order report with the price and quantity in force (and the venue's amendment semantics), so that an amendment whose answer is lost can be resolved without inference.

An answer naming a request other than the pending one of its kind never changes the order (`Unchanged(Stale)` in the domain); the engine classifies it first (section 3.4).

### 3.3 Events on orders that are not retained

| Location of the identifiers | Fill | Other events |
| --- | --- | --- |
| Live slot | Applied through the table above | Applied through the table above |
| Tombstone (settled order) | Known execution identity: duplicate. Unknown identity: `UnverifiableExecution`, retained, never applied | Consistent with the tombstone: dup or stale. Otherwise `ContradictoryEvent` or `UnexpectedCumulative` |
| Client identifier issued by this session, tombstone evicted | `ForgottenOrder`, retained | same |
| Client identifier never issued | `UnknownOrder`, retained | same |
| Only a venue identifier, bound nowhere | Parked: `AwaitingAttribution`, applied when an acknowledgement, report or fill binds that identifier | Parked likewise |
| Identifiers leading to two orders, or a venue identifier bound elsewhere | `ConflictingIdentifiers`, retained | same |
| No identifier | `InvalidEvent`, retained | — |

A tombstone is never proof that every execution of an order has been seen: a late fill with an unknown identity always requires reconciliation.

### 3.4 Request correlation

Every `Cancel`, `Amend` and `CancelReplace` receives a `RequestId` from one monotonic sequence (configurable first value, exhaustion refused with `RequestError::IdsExhausted`, never reused). The `RequestLedger` keeps the last `request_capacity` records (default 8,192) of client order, kind and outcome (`Pending`, `Accepted`, `Rejected`, `Moot`). For every request-specific answer:

1. The ledger checks the identity: never issued (`Unknown`), evicted (`Evicted`), issued for another order (`WrongOrder`) or as another kind (`WrongKind`) are refused with `RequestMismatch` and retained.
2. If the request is the order's pending request of that kind, the order transition applies it.
3. Otherwise the answer is classified against the recorded outcome: same outcome, `Duplicate`; a timeout of a resolved request or an answer to a `Moot` request, `Stale`; the opposite outcome, `RequestMismatch` (`ContradictsOutcome`). It never touches another request.

Outcomes are recorded at commit: from the answer itself; `Evidenced` when the order ended with executions beyond the confirmed quantity before the amendment was answered (a later acceptance is a duplicate, a later rejection a contradiction); `Moot` when the order became terminal first.

Ledger saturation never makes a pending request unanswerable: when the record of a request was evicted but the live order still holds that request as pending (the order carries its identity), the answer is correlated and applied (Lot 04-R2; Lot 04-R1 refused it as `Evicted`). Identifier exhaustion: the last `order_capacity` identifiers are reserved for cancellations; `Amend` and `CancelReplace` are refused with `RequestError::ReservedForCancellation` before they could consume them. After full exhaustion no request can be represented (`IdsExhausted`); an authoritative `CancelConfirmed` or `OrderReport` without a request identity still ends an order (the emergency cancellation contract for Lots 07 and 08, section 12.7). A `CancelConfirmed` naming a request whose recorded outcome is `Rejected` is a contradiction; otherwise it is processed as the authoritative fact it is. Executions are never discarded because a related request is stale. Pending, timed-out and uncertain requests keep their conservative reservations.

## 4. Identifiers

- `ClientOrderId(u128) = session << 64 | counter`. Hyperliquid's `cloid` is 128 bits written as 16 bytes of hexadecimal: `to_hex()` gives `0x` + 32 digits. `ClientOrderIdSequence` issues counters from a configured first value, one by one, without allocation or randomness; after `u64::MAX` it refuses (`IdsExhausted`) instead of wrapping. A placement that fails consumes no identifier.
- `SessionId(NonZeroU64)`: **contract** — a session identifier must be durably allocated (never reissued) and the counter's high-water mark durably recorded before any order is emitted; a restart resumes above it. Lot 04 holds the session in memory only and does not claim cross-restart uniqueness.
- `ExchangeOrderId(u64)` (Hyperliquid `oid`), assigned by the venue only. `ExecutionId(u128)`: unique per venue account and environment; the adapter defines the mapping (Lot 08 fixtures). `FundingId(u64)`: unique and increasing with the funding interval. `CurrencyId(NonZeroU32)`.
- `RequestId(NonZeroU64)`: one per cancellation or amendment request, monotonic within a session; the adapter maps every request-specific answer to it. Like the client order counter, the high-water mark must be durable before emission (Lot 08).
- `OrderHandle { index: u32, generation: u32 }`, internal only; events and journals use client identifiers.

## 5. Storage

| Store | Capacity (default) | Structure |
| --- | --- | --- |
| Order slots | `order_capacity` (4,096) | `Vec<Slot>` allocated once, LIFO free list; slot = generation, `Option<Order>`, head of its execution list |
| Client and venue identifier indexes | one entry per slot | `FixedIndex`: open addressing, linear probing, power-of-two buckets ≥ 2 × capacity, backward-shift deletion |
| Tombstones | `tombstone_capacity` (4,096) | ring, oldest evicted first, with client and venue indexes |
| Execution identities | `execution_capacity` (16,384) | records with free list and index; records of a retained order are pinned (linked from its slot); at release they join a FIFO of evictable records |
| Funding identities | `funding_capacity` (1,024) | ring with index and watermark |
| Request records | `request_capacity` (8,192) | ring with an index; oldest evicted; a pending request's identity also lives in its order |
| Unresolved events | `unresolved_capacity` (256) | vector reserved once, never grown |

A lost event (store full) is reported as an explicit failure (`EventLost`, `retained: false`), never as parked or retained; it becomes an unbacked `StorageSaturation` obligation that only authoritative complete history at the current boundary resolves (section 10). A parked event that fails once attributed is re-retained in the slot it just freed and counted (`attributed_refused`). Retained-event identities never wrap: when the last identity would be needed the store behaves as full. Obligation counts saturate (Lot 04-R3 defect D7: an unbacked count at `u32::MAX` wrapped to zero in release builds).

Every capacity must be within `1..=2²⁴` (positions are `u32` with a sentinel; the bound prevents a misconfiguration from reserving gigabytes). Nothing grows after `TradingState::new`. A clone of the state (a restatement candidate, a test snapshot) keeps every store's reserved capacity (`clone_reserved`; `Vec::clone` alone keeps only the length), so a committed candidate never allocates on the engine path.

Sentinels: a vacant index bucket is marked by its position value `u32::MAX`, which no store position reaches (capacities ≤ 2²⁴); the key stored in a vacant bucket is a placeholder never compared. Every identifier value, including 0 and `u64::MAX`, is therefore an ordinary business key (tested). Client order identifier 0 can never be issued (sessions are nonzero).

**Lookup.** `hash = SplitMix64 finalizer` of the key (128-bit keys mix both halves); home bucket `hash & (buckets − 1)`; probe forward until the key or a vacant bucket. Load factor ≤ 1/2. Expected O(1) (about 1.5 probes per hit and 2.5 per miss for uniformly hashed keys); **worst case O(capacity)** when keys collide into one cluster, measured in the Lot 04 benchmarks. Deletion shifts the following cluster entries back, so no deletion marker accumulates. The hash is fixed and unkeyed (deterministic replay); it does not resist adversarial keys.

**Slot reuse.** A slot is released only when its order is settled: terminal and `filled = reported`. Release writes a tombstone, removes the identifiers from the live indexes, makes the order's execution records evictable, clears the slot and increments its generation. A slot whose generation is `u32::MAX` is retired (never reused), so a stale handle can never match a later occupancy. An active or unsettled order is never overwritten.

**Saturation.** All slots occupied: `Place` and `CancelReplace` return `PlaceError::CapacityExhausted` and increment `capacity_rejections`; events on existing orders keep processing. Tombstone ring full: the oldest is evicted (counted); later events for it become `ForgottenOrder`. Execution records all pinned: the fill is refused (`DeduplicationUncertain`), never applied without its identity recorded. Unresolved store full: the event is dropped from memory (counted, `StorageSaturation` raised); the journal still has it.

## 6. Deduplication contracts

- **Execution identity.** A fill is applied at most once: its identity is checked before anything else; an identical payload is `DuplicateExecution` (no change); a different payload under the same identity is `ContradictoryEvent`.
- **Cache miss.** A miss is evidence of novelty only for an order still retained, because the identities of a retained order are never evicted. For a settled or unknown order a miss proves nothing; the fill is retained for reconciliation.
- **Authoritative stream continuity (Lot 08).** The adapter must detect gaps in the private stream (sequence, snapshot boundaries) and raise uncertainty instead of relying on deduplication to hide losses.
- **Durable identity lookup (Lot 08).** Across restarts, applied execution and funding identities are reconstructed by replaying the journal; a durable index may replace replay for old identities.
- **Funding watermark (Lot 04-R3, decision 27).** The watermark never decreases: not on eviction, not on a successful or refused restatement (a rebuild takes the maximum of the previous and rebuilt values, verified on the candidate), not on repeated recovery, and replay reproduces it. It is a horizon, not proof that every earlier settlement was received: a funding identifier the complete history contains below it is recovered by a restatement exactly once, and a later delivery of an identifier at or below it that is not remembered is never treated as a duplicate or as new. Lot 08 must establish that venue funding identifiers increase with the settled interval (the ordering this relies on) and are unique per account and instrument.
- **Funding.** Identities above the watermark (the highest evicted identifier) are either remembered or new; at or below it and not remembered they are `Unverifiable` (`DeduplicationUncertain`), never applied.
- **Safe eviction.** Execution records only after their order is released, oldest release first; tombstones oldest first; funding identities oldest first with the watermark. Eviction can only turn a later event into a reconciliation requirement, never into a duplicate application.
- **Replay.** Replaying the journal rebuilds every store, including what was evicted, exactly (section 10).

## 7. Accounting

Units: price and quantity atoms 10⁻⁶; `SignedQuantity(i128)` 10⁻⁶; `Notional`, `Pnl`, `Fee`, `Funding` `i128` at 10⁻¹² quote units (price atom × quantity atom). All arithmetic is checked; failure returns an error and mutates nothing. `i128::MIN` negation is refused; magnitudes use `unsigned_abs`.

Weighted average cost, with position `q`, aggregate entry cost `C ≥ 0`, realized `R`; a fill of `x` at `p` in direction `d`:

| Case | Condition | Result |
| --- | --- | --- |
| Open or increase | `q = 0` or `sign(q) = d` | `C' = C + p·x`, `q' = q + d·x` |
| Reduce | `sign(q) = −d`, `x < \|q\|` | `A = ⌊C·x / \|q\|⌋` (256-bit intermediate), `C' = C − A`, `R' = R + (p·x − A)` long or `R + (A − p·x)` short |
| Close | `x = \|q\|` | `A = C`; `q' = 0`, `C' = 0` exactly |
| Flip | `x > \|q\|` | close `\|q\|` as above, then `C' = p·(x − \|q\|)`, `q' = d·(x − \|q\|)` |

Rounding: only the proportional allocation rounds, toward zero (it is nonnegative), at 10⁻¹²; the truncated remainder stays in `C` and is realized by the final close. Identity, exact under any rounding: `R − sign(q)·C = Σ sell p·x − Σ buy p·x`.

`mul_div(a, b, d)`: 128 × 128 → 256-bit schoolbook product on 64-bit halves, then native division if the product fits `u128`, else restoring binary long division (128 steps); refuses a zero divisor or a quotient beyond `u128`. Checked against `q·d + r = a·b, r < d` with multiplication-only verification on 20,000 generated cases.

Fees: per accepted execution, exactly once (with the execution identity); positive expense, negative rebate. Funding: per `FundingId`, exactly once; positive received, negative paid. `net = realized + unrealized − fees + funding`, summed exactly in a 256-bit accumulator (`WideSum`): only the total must fit `i128`. Every amount is in the configured settlement currency; another currency is refused (`CurrencyMismatch`), never converted.

Unrealized PnL at a `ValuationPrice { twice_atoms }` (a `MidPrice` keeps its half atom; a mark price is doubled): `m·|q| − C` long, `C − m·|q|` short, with `m·|q|` exact over 2 and the result rounded toward negative infinity (a half 10⁻¹² unit is never counted as a gain). A `Valuation` carries its source (`Mid`, `Mark`) and observation time; unrealized and net are errors when the valuation is missing, `now − observed_at ≥ max_age` (stale), `now < observed_at` (clock fault) or unrepresentable. The last price is never substituted.

Exactness (Lot 04-R1): an intermediate value outside `i128` never refuses a representable result. Realized PnL subtracts the allocated cost from the `u128` proceeds (`u64` price × at most `u64` quantity) with `signed_difference`; unrealized PnL subtracts the cost from the `u128` valuation the same way; `net` uses `WideSum`. Genuinely unrepresentable results remain errors: a stored position, entry cost or realized PnL outside `i128` (the fill is refused), a valuation beyond `u128` or an unrealized or net result outside `i128` (the PnL is unavailable). Production results are compared with an independent arbitrary-precision oracle (`tools/accounting_oracle.py`, 72 vectors).

**Ordering.** WAC realized PnL and entry cost depend on the order in which executions are applied when reductions and increases interleave (for example buy 1 @ 100, buy 1 @ 200, sell 1 @ 150 realizes 0; buy, sell, buy realizes 50). The engine applies executions in input order, which is not proven to be venue execution order. Local accounting is therefore `Provisional` until a verified complete history reproduces it (`AccountingStatus::Reconciled`, invalidated by the next fill or funding). No reordering by timestamp is performed and reconciliation never replaces accounting: a history whose venue-order replay differs from local accounting raises `AccountingDivergence` and keeps placement blocked. The way out is an explicit restatement from complete, qualified, authoritative evidence (section 12, Lots 04-R2 and 04-R3), after which the status is `AccountingStatus::Restated` until the next fill or funding. No status grants permission to emit orders (section 13). Lot 08 contract: deliver executions in venue execution order per account (with a documented ordering key and continuity proof); otherwise the session stays provisional and, on divergence, blocked until a restatement or a journal recovery.

Local WAC may differ from venue conventions (for example the venue's entry price after partial closes, funding rounding). Reconciliation compares quantities and identities exactly; venue PnL and entry price are compared only with documented, explicit differences (Lot 08).

## 8. Atomic processing

Prepare: identity resolution, deduplication, lifecycle transition (a pure function returning the next `Order`), accounting (`after_fill`, fee sum), reservation aggregates, execution-record target. Commit: assignments and index insertions whose preconditions (room, absent key) the prepare phase established; it cannot fail. A refused input may only raise a requirement, retain the event and update counters. In-memory atomicity is not crash consistency (section 10).

## 9. Exposure

Lot 06 consumes these aggregates by shared reference. It does not release reservations or resolve outstanding evidence. The projected position helpers support checked signed/unsigned addition and subtraction across the full position range. [Inventory specification](06-inventory-management.md)

Per order, on its side: live `max(ceiling, reported) − filled`; `Filled` or `Canceled` `reported − filled`; `Rejected` 0. Aggregates `reserved_buy`, `reserved_sell` (`u128`) change by the order's old and new reservations at each commit, so a fill moves `x` from reservation to position atomically. `maximum_position = position + reserved_buy`, `minimum_position = position − reserved_sell`, O(1), checked.

Cancellation pending or uncertain, placement unknown, amendment pending or uncertain, and reported but unapplied executions all stay reserved. An amendment reserves the maximum credible quantity under the assumption that the venue applies it atomically to one order with one cumulative quantity. The model's overlapping cancel-and-replace reserves the sum until the cancellation is confirmed. The Lot 07 authorization path instead requires sequential replacement. Its incremental limit-notional bound retains the highest credible limit for delayed fills. [Risk management specification](07-risk-management.md)

## 10. Reconciliation

Placement (and amendment) is blocked by, in precedence: reconciliation obligations; an open recovery; events awaiting attribution; uncertain outcomes; orders missing executions. Cancellation is never blocked. Permission to emit is a separate question (section 13).

**Obligations.** A refused event that is retained carries its reason (an *event obligation*). An obligation without a retained event is *unbacked*: an event lost because the unresolved store was full (its reason and `StorageSaturation`), a position divergence, a failed history verification or a contradicted restatement (`AccountingDivergence`). A reason is required while it has at least one obligation of either kind. Events never clear obligations; historical counters (`raised`, `lost`, attributions, retries, resolutions by kind, verifications) are never reset, and obligation counts and counters saturate instead of wrapping (Lot 04-R3).

**Evidence (Lot 04-R3).** `ReconciliationEvidence` states the venue sequence it was collected at (`venue_sequence`, section 12.1) and its `provenance`. It is admitted only if it is current (`StaleEvidence` otherwise), within the recovery budget (`Budget`, section 12.8) and admissible in the execution mode (`ProvenanceInadmissible` for simulated-venue evidence in a venue-connected session); a refused admission concludes and raises nothing. Its authority follows its provenance and the mode (section 13): only authoritative evidence resolves obligations.

**Verification.** No uncertain outcome or missing execution; position equal (a mismatch raises `PositionDivergence`); every open order and every retained order with every confirmed field (identifiers, side, price, quantity, cumulative), no pending amendment; with a history, internally consistent (unique identities, settlement currency), counts equal to the applied fills and fundings, every remembered execution and funding payload identical, per-order executed quantities equal for retained orders and tombstones, and a venue-order WAC replay equal to local accounting, fees and funding (a mismatch raises `AccountingDivergence`). Disagreement fails closed whatever the provenance. A verified history sets `AccountingStatus::Reconciled` with its provenance (`accounting_provenance()`); the status grants nothing.

**Resolutions.** Each retained event needs its own justified resolution:

- `Retry { id }`: reprocessing applies it (`Applied`) or recognizes it as already applied with an identical payload, a duplicate or a stale non-financial fact (`AlreadyApplied`); a new refusal re-retains it.
- Authoritative snapshot (no history): non-financial retained events (acknowledgements, placement rejections and timeouts, request answers) are `NonFinancial`: the complete open-order evidence establishes the lifecycle of every order it names and that no other order is open. Financial events stay (`Unresolved`), and so does every unbacked obligation.
- Authoritative complete history (verification, or a committed restatement, section 12.5): fills and fundings are `Included` (present with an identical payload) or `Invalid` (absent from the complete history at the current boundary, or present with another payload); order reports and cancel confirmations are `Superseded`; non-financial events `NonFinancial`; a funding in another currency stays (`OutOfScope`: the history lists settlement-currency fundings only). Unbacked obligations it covers are resolved (`AccountingDivergence`, `PositionDivergence`, lost events and their `StorageSaturation`), except a lost event in another currency (its `CurrencyMismatch` and one `StorageSaturation` per such loss stay).
- Unauthoritative evidence (`InternallyValidated`): resolves nothing. Absence from it proves nothing.

Position and open-order consistency alone never resolve a financial obligation, and no verification clears obligations wholesale. Reconciliation never writes accounting: corrections arrive as ordinary events (a missing fill for a live order, a funding settlement) before verification, or through an explicit restatement.

**Reason-resolution matrix.** "History" means authoritative, complete evidence at the current boundary (verification or committed restatement); "snapshot" means authoritative open-order evidence without a history. Unauthoritative evidence resolves no row.

| Reason | Raised by | Retry | Snapshot | History | Kept by history | Remains blocked until |
| --- | --- | --- | --- | --- | --- | --- |
| `UnknownOrder` | event naming a never-issued client identifier; lost event | no (stays unknown) | non-financial events | fill `Included`/`Invalid` (single-session account contract: absent means invalid); report or confirmation `Superseded`; lost: resolved | — | authoritative history (simulated venue now, authenticated venue in Lot 08) |
| `ForgottenOrder` | event for an order whose tombstone was evicted | no | non-financial | fill `Included` (accounting only, no lifecycle recreated) or `Invalid`; others `Superseded` | — | same |
| `UnverifiableExecution` | fill with an unknown identity for a settled order | no | — | `Included` (already counted, or added by the restatement) or `Invalid` | a genuine execution beyond a final cumulative refuses the restatement (contradiction) | venue evidence on that order (Lot 08) |
| `ConflictingIdentifiers` | identifiers leading to two orders | no | non-financial | financial events by identity or `Superseded` | — | authoritative history |
| `ContradictoryEvent` | overfill, conflicting payload, contradictory terminal facts or amendment answers | transient causes | non-financial (amendment answers) | the conflicting copy `Invalid`, or `Included`; reports `Superseded` | — | authoritative history |
| `UnexpectedCumulative` | impossible cumulative quantity | — | — | `Superseded` (per-order totals verified) | — | authoritative history |
| `InvalidEvent` | zero quantity, no identifier | no | — | `Invalid` (absent or different) | — | authoritative history |
| `CurrencyMismatch` | fee or funding in another currency | no | — | fill by identity (`Invalid` if the history's fee currency differs) | funding in another currency (`OutOfScope`); lost event in another currency | multi-currency accounting (out of scope) or operator investigation |
| `ArithmeticOverflow` | stored value beyond `i128` | no | — | `Invalid` if absent | a genuine unrepresentable fill refuses the restatement (contradiction) | operator investigation |
| `DeduplicationUncertain` | execution store saturated by pinned records; funding at or below the watermark | once records are evictable | — | `Included` or `Invalid` | — | authoritative history |
| `StorageSaturation` | event lost from the bounded store (unbacked) | — | — | resolved | one per lost event in another currency | authoritative history; durable journal recovery (Lot 08) |
| `PositionDivergence` | venue position differs (unbacked) | — | — | resolved (position and accounting established) | — | authoritative history |
| `RequestMismatch` | answer for an unknown, evicted, foreign, wrong-kind or contradicted request | — | non-financial answers | `CancelConfirmed` `Superseded` | — | adapter correlation (Lot 08) |
| `AccountingDivergence` | failed history verification, contradicted or internally inconsistent restatement (unbacked) | — | — | resolved by a verification that passes or a committed restatement | — | authoritative history; Lot 08 authentication for venue sessions |

Complexity: order verification O(n) index lookups for n evidence entries (plus O(r log n) on the failure path that names a missing order); history verification O(h log h) for h history entries (sorting copies of identifiers, cold path, within the recovery budget). Residual risk: provenance and completeness of venue evidence are the adapter's contract (Lot 08); the simulated venue's authority is a configuration-level scope, not an authentication.

## 11. Journal and replay

Contract for the durable journal (Lot 08): a header with the `TradingConfig` (session, first client order counter, first request identifier, capacities, currency, execution mode, recovery budget); every input appended with a contiguous sequence before processing, refused inputs included; processing depends only on configuration and ordered inputs; an input that leads to external emission is handed to the execution adapter only after its record is durably acknowledged; replay of a complete journal reconstructs every store exactly, including request records, obligations, retries, reconciliations, recovery boundaries, budget decisions, authorization state and funding watermarks (journaled as inputs with their evidence); a gap, reordering or missing header makes it ineligible. `InMemoryJournal` and `replay` implement the ordering and determinism for qualification; they provide no durability, crash recovery or exactly-once guarantee across restarts. No disk I/O on the hot path; the market data capture format is unchanged.

Restatement (Lot 04-R2): a `Restate` input is followed in the journal by a `JournalEntry::RestatementAudit` record (section 12.6). `JournaledState::submit` checks room for both before processing; replay regenerates the audit and refuses the journal if it differs (`AuditMismatch`), if an audit follows no restatement (`UnexpectedAudit`) or if a restatement lacks its audit anywhere but at the end (`MissingAudit`). Original records are never rewritten or removed.

Memory (Lot 04-R3): records own their inputs (moved in, never cloned). Besides the record count, `InMemoryJournal` bounds the heap bytes its records own (`memory_limit`, default 256 MiB; `Input::owned_bytes` by allocated capacity, plus 496 bytes per audit record). `submit` checks records and bytes before appending or processing; a refused input (`JournalError::Full`, `JournalError::MemoryBudget`) is neither journaled nor processed, so replay is unaffected. Saturation refuses every input, cancellations and venue facts included: write-ahead is never bypassed. The durable journal must reserve capacity for cancellations and venue facts (Lot 08), and the emergency cancellation path must not depend on it (section 12.7).

## 12. Restatement and recovery

Lot 04-R2 implements owner decision 20, option C ([ADR 0008](../adr/0008-accounting-restatement.md)): authoritative order in normal operation, fail closed on divergence, controlled reconstruction from complete qualified history, atomic replacement, preserved journal and audit. Lot 04-R3 ([ADR 0009](../adr/0009-execution-authorization-and-evidence-authority.md)) makes the boundary strict, requires evidence authoritative for the execution mode, bounds the work and refines resolution. Code: `crates/engine/src/trading/restatement.rs`, `budget.rs`, `authorization.rs`.

### 12.1 Protocol and consistency boundary

1. `BeginRecovery` opens a recovery `r` (monotonic `RecoveryId`) with boundary `(r, s)`, where `s` is `venue_sequence`. Every input that can change financial or authoritative lifecycle facts (`Execution`, `Funding`, `PositionObservation`, `Retry`) advances it, whatever the outcome. The Lot 07-R1 writer also advances it on private session changes, ambiguous obsolete facts, private queue loss and fact journal refusal. These fences apply no financial facts and prevent reuse of previously collected evidence. Placements, amendments and cancel-replace are blocked while a recovery is open. Re-arming opens a new recovery and makes evidence of the previous one stale.
2. The adapter (Lot 08) stops delivering private facts, collects complete evidence (open orders, position, history) and submits `Restate` with the boundary it collected at.
3. Admission (O(1), no allocation), in order: a recovery is open (`NoRecovery`); the venue sequence is not exhausted (`SequenceExhausted`); the evidence names the open recovery (`StaleRecovery`); no venue fact was processed since `BeginRecovery` (`BoundaryInvalidated`: the controller must open a new recovery); the evidence states the recorded sequence (`StaleEvidence`: older, or relabeled); the recovery budget (`Budget`); evidence authoritative for the mode (`ProvenanceInsufficient` for internally validated evidence, `ProvenanceInadmissible` for simulated-venue evidence in a venue session). So the recorded, evidence and current sequences must all be equal. Venue facts processed meanwhile were applied or retained normally (never discarded); older evidence can never overwrite them.
4. On commit the recovery closes; on refusal it stays open (placement stays blocked). `AbandonRecovery` closes it without restating; every obligation and derived block remains, so abandoning never reopens placement while one is outstanding.
5. Commands (cancellations), reconciliations and refused restatements do not move the boundary. A cancellation requested during the recovery records a pending request that the candidate preserves (its order stays open in the evidence until the venue confirms it), so its effect is compatible with the reconstruction. Its answer still correlates after the commit.
6. Exhaustion: `BeginRecovery` refuses once recovery identities are exhausted (`SequenceExhausted`); the venue sequence saturates at `u64::MAX` and latches, after which no boundary (restatement or reconciliation) can be represented. A new session is required; both take 2⁶⁴ inputs.

**Lot 08 synchronization and buffering contract.** The adapter reads `venue_sequence()` and `recovery()` after `BeginRecovery`, stops handing private facts to the engine, buffers them in a bounded buffer (overflow: abandon the recovery, deliver the buffer, retry later; never drop), retrieves the evidence (authenticated history with its ordering key and continuity proof, complete open orders, position) for exactly the facts already delivered, checks the declared counts against the configured budget before building the lists, submits `Restate` stamped with the boundary, then delivers the buffer in order. Facts included in the history are duplicates of reconstructed identities; newer ones apply on top (accounting provisional again). If any fact had to be delivered before the restatement, the boundary is invalid: re-arm and collect again. The local sequence proves that the engine processed nothing in between; it proves nothing about the external history's authenticity.

### 12.2 Evidence

`RestatementEvidence`: boundary, session, instrument, accounting currency, provenance, position at the boundary, every open order (sorted, every field), and `RestatementHistory`: opening position, declared execution and funding counts, executions as `OrderedExecution { sequence, execution }` in authoritative order (the venue's ordering key, strictly increasing; never inferred from timestamps), funding settlements with strictly increasing identifiers. `HistoryProvenance` is `InternallyValidated` (tooling, tests, diagnostics: never authoritative), `SimulatedVenue` (the simulated venue's own ledger: authoritative in simulation, inadmissible in a venue session) or `ExternallyAuthenticated(VenueAttestation)`, whose attestation has no constructor in Lot 04. Provenance decides authority (section 13) and is recorded in the audit; it bypasses no check.

### 12.3 Qualification (prepare, no mutation)

After admission (12.1), in order, each refusal named and classified (`RefusalClass`):

| Check | Refusal | Class |
| --- | --- | --- |
| Recovery open | `NoRecovery` | inconclusive |
| Same recovery; no venue fact since `BeginRecovery`; evidence at the recorded sequence | `StaleRecovery`, `BoundaryInvalidated`, `StaleEvidence` | stale |
| Recovery budget; sequences not exhausted | `Budget`, `SequenceExhausted` | resource exhaustion |
| Authority for the mode | `ProvenanceInsufficient` / `ProvenanceInadmissible` | inconclusive / invalid evidence |
| No uncertain outcome; no pending amendment | `UncertainOutcomes`, `PendingAmendment` | inconclusive |
| Session, instrument, currency (evidence, fees, funding); flat opening; declared counts | `SessionMismatch`, `InstrumentMismatch`, `CurrencyMismatch`, `OpeningNotFlat`, `DeclaredCount` | invalid evidence |
| History addressable by `u32` positions | `HistoryTooLarge` | resource exhaustion |
| Ordering keys strictly increasing; positive quantities; unique execution identities (same payload `DuplicateExecution`, different `ConflictingExecution`); funding identifiers strictly increasing | `OrderingKey`, `ZeroQuantity`, `DuplicateExecution`, `ConflictingExecution`, `FundingOrder` | invalid evidence |
| Exact reconstruction in authoritative order (checked WAC, fees, funding) | `Arithmetic` | contradiction |
| History position equals evidence position | `PositionMismatch` | invalid evidence |
| Open orders sorted, unique, remaining consistent, cumulative below quantity, status open; each one's cumulative equals its history executions; one side per order | `OpenOrderEvidence`, `OpenOrderCumulative`, `MixedSides` | invalid evidence |
| Every execution names an order this session issued | `ForeignExecution` | contradiction |
| Local fills and fundings applied ≤ history counts; every remembered execution and funding present with an identical payload (fees included: never overwritten) | `HistoryShorter`, `LocalExecutionMissing`, `ExecutionPayload`, `FundingShorter`, `LocalFundingMissing`, `FundingAmount` | contradiction |
| Every open order is a live, acknowledged local order with the same venue identifier, side, price and quantity; every live local order is open | `UnknownOpenOrder`, `OrderLifecycle` | contradiction |
| Per retained order, `Order::restated(total)`: live orders `total ≥ applied, ≥ reported, < quantity`; terminal orders `total = final cumulative` (they settle); side consistent | `OrderExecutions`, `ExecutionSide` | contradiction |
| Every tombstone's final cumulative equals its history total | `OrderExecutions` | contradiction |
| Executions pinned by live orders fit the identity store | `Capacity(ExecutionIdentities)` | resource exhaustion |
| The candidate verifies (footprint, derived counts, position, open orders, reservations, funding watermark) | `CandidateInconsistent` (or the `OrderLifecycle` it names) | internal invariant |

Only `Contradiction` and `InternalInvariant` raise an unbacked `AccountingDivergence` (fail closed). Inconclusive, stale, invalid-evidence and resource refusals conclude nothing about local facts and raise nothing; the recovery stays open, so placement stays blocked. `TradingState::qualify_restatement` runs boundary, budget and qualification as a pure dry run, whatever the evidence's authority.

### 12.4 Candidate and commit

Prepare then clones the state (capacity preserved) and, on the candidate only: rebuilds the position manager (accounting, fees, funding, counts, funding ledger in history order with a watermark that never decreases); rebuilds the execution identity store in history order (live orders' identities pinned, others evictable oldest first); replaces each retained order through the ordinary plan and commit (reservations, derived counts, settlement and tombstones by the usual rules); resolves obligations (12.5); records the verification (`AccountingStatus::Restated` with its provenance); closes the recovery. It then verifies the candidate: preallocated footprint unchanged, no uncertain outcome or missing execution, position equal to the evidence, funding watermark not below the live one, every open-order field (the Lot 04-R1 `verify_orders` on the candidate), reservations equal to a full scan. Any failure refuses. Commit is one move assignment of the candidate; it cannot fail.

Requests are untouched: a pending (`Sent`) cancellation survives; outcomes and identities are preserved. Historical counters are copied, never reset.

### 12.5 Obligations

| Retained or parked event | Resolution | Justification |
| --- | --- | --- |
| Fill or funding (settlement currency) in the authoritative history with an identical payload | `Included` | applied exactly once by the reconstruction |
| Fill or funding (settlement currency) absent from the authoritative complete history, or with another payload | `Invalid` | the history covers every identity received before the boundary |
| Funding in another currency | kept (`OutOfScope`) | a settlement-currency history does not cover it |
| Order report or cancel confirmation | `Superseded` | every live order verified open with its executions; every other order's executions verified |
| Acknowledgement, placement rejection or timeout, request answer | `NonFinancial` | verified complete authoritative order evidence |

Unbacked obligations: the ones the evidence covers are resolved (accounting and position divergences; lost events and their storage saturation, except those of a lost event in another currency). A committed restatement can leave obligations; placement then stays blocked. The counts by justification, the reasons resolved and the reasons remaining are in the audit.

### 12.6 Audit record

`RestatementAudit`: attempt ordinal, `venue_sequence`, boundary, provenance, evidence fingerprint (deterministic 64-bit, not a MAC; `None` when admission refused it before fingerprinting), the budget footprint when admitted, history counts, accounting before and after (`AccountingSnapshot`: position, entry cost, realized, fees, funding, fill and funding counts, funding watermark), exposure before and after, remaining obligations, and the result: `Committed(RestatementDecision)` (added executions and fundings, orders updated and settled, identities retained, whether accounting changed, resolutions by class, including kept events) or `Refused(RestatementError)`. Kept as `TradingState::last_restatement`, counted in `RestatementCounters` (by refusal class), journaled after its input.

### 12.7 Recoverable scenarios and limits

| Scenario | Lot 04-R3 | Remaining |
| --- | --- | --- |
| Correct executions applied in the wrong order | restated to the authoritative order (simulation) | authenticated history, ordering key and continuity (Lot 08) for venue sessions |
| Missing executions of live or terminal orders | reconstructed; terminal orders settle | — |
| Missing fees or funding (lost with their event, never delivered, below the funding watermark) | reconstructed, exactly once | — |
| A locally applied execution whose fee or payload differs from the venue's | refused (contradiction): never overwritten | journal recovery or operator investigation |
| Genuine execution of a settled order already counted (identity evicted) | included once | — |
| Genuine execution beyond a settled order's final cumulative | refused | venue evidence on the order (Lot 08) |
| Genuine execution of a forgotten order (tombstone evicted) | accounting reconstructed; no lifecycle recreated | provenance (Lot 08) |
| Lost events | reconstructed when financial; lifecycle verified through open orders; a lost event in another currency stays | durable journal (Lot 08) |
| Accounting divergence | restated from authoritative evidence | authentication (Lot 08) |
| Internally validated evidence | refused (inconclusive), nothing replaced or resolved | — (diagnostics only) |
| Lifecycle not established (uncertain outcome, pending amendment, live order not open, unacknowledged) | refused, inconclusive or contradiction | authoritative order reports (Lot 08) |
| Executions of orders of another session | refused | the session contract (single session per account) |
| Pinned identities beyond capacity; evidence beyond the budget | refused (resource exhaustion) | larger configured capacity or budget; session rotation |
| Evicted applied identities | verified in aggregate only (counts, tombstone totals); authoritative evidence settles them | Lot 08 durable identity index |

**Cancellation availability.** Cancellation is never blocked by reconciliation, recovery, a refused or contradicted restatement, a budget refusal, missing authority, accounting divergence, venue-connected mode, or arena, identity, funding, unresolved, tombstone or ledger saturation (tests in `r2_restatement.rs` and `r3_final_safety.rs`). It needs a request identity: the last `order_capacity` identifiers are reserved for it; after full exhaustion only an independent venue-side path remains. A journaled writer additionally needs journal room: a full journal refuses every input, cancellations included.

**Emergency cancellation contract.** Lot 07 provides an independent offline lane with dedicated request identities, correlation history, token budget and audit capacity. It retains pending cancellation exposure until authoritative evidence and issues no duplicate request while cancellation is pending. Lot 08 must qualify independent durable journaling and transport resources, session rotation and any venue-side mechanism. [Gateway checklist](07-risk-gateway-checklist.md)

### 12.8 Complexity, memory and the recovery budget

Qualification O(h log h + n + t + e) for h history executions, n open orders, t tombstones and e remembered identities; candidate O(store capacities + h): one capacity-preserving clone rebuilt in place. Admission and refusals before fingerprinting are O(1) and allocate nothing. Engine-path processing is unchanged and allocation-free, including after a restatement.

`RecoveryBudget` (part of `TradingConfig`; every limit nonzero) bounds a restatement or a reconciliation history before any O(h) work:

| Limit | Default | Applies to |
| --- | ---: | --- |
| `max_history_executions` | 262,144 | larger of list length and declared count |
| `max_history_fundings` | 65,536 | same |
| `max_open_orders` | 4,096 | open-order list length |
| `max_qualification_bytes` | 32 MiB | qualification or verification buffers |
| `max_candidate_bytes` | 16 MiB | the candidate |
| `max_working_bytes` | 64 MiB | evidence + buffers + candidate + audit |

Byte model (x86-64; `size_of` of the types, checked by the allocation tests), with E, F, O the allocated slots (capacity) of the execution, funding and open-order lists, h the executions and f the fundings stated or held, C the order capacity and H the live state's preallocated heap:

- restatement evidence = 160 + 96·E + 32·F + 80·O; qualification = 112·h + 160·C; candidate = H + 1,936; working = evidence + qualification + candidate + 496 (audit);
- reconciliation evidence = 80·E + 32·F + 80·O; verification = 96·h + 16·f; working = evidence + verification.

All arithmetic is checked (`BudgetError::Overflow`). The model is logical: allocator headers, fragmentation and retention are not counted, and it is not the process RSS. Measured (dhat, release): a restatement of 1,000 / 10,000 / 100,000 executions allocates 0.89 / 0.90 / 0.96 of its modeled qualification and candidate bytes. Peak process memory during a recovery is about the live state (5,046,272 bytes preallocated) plus the evidence (caller- or journal-owned) plus the restatement's allocations. Fallible allocation is not used for the decision (it would depend on available memory and break replay); an allocator failure inside the budget aborts like any other. The Lot 08 adapter must enforce the same limits on declared counts before building evidence lists.

## 13. Execution authorization

`TradingConfig::mode` is `ExecutionMode::Simulation` (offline and paper: orders reach a simulated venue only) or `ExecutionMode::Venue` (Testnet or Mainnet; the default). The mode is in the journal header; no input or public method changes it.

`TradingState::authorization()` decides whether an exposure-increasing action (`Place`, `Amend`, `CancelReplace`) may proceed: a business block first (`AuthorizationDenied::Blocked(placement_block())`), then the mode: `Ok(Simulation)` in simulation, `Err(VenueExecutionUnavailable)` in a venue session whatever the accounting status, because authenticated history, the authoritative ordering key with continuity proof, the durable journal and the qualified boundary of Lot 08 do not exist in this build. The inputs refuse with `ProcessError::PlacementBlocked` or `ProcessError::VenueExecutionUnavailable`. Cancellations need no authorization. Lot 07 risk approval comes on top.

Evidence authority (`ExecutionMode::authority(provenance)`):

| Provenance | Simulation | Venue |
| --- | --- | --- |
| `InternallyValidated` | unauthoritative | unauthoritative |
| `SimulatedVenue` | authoritative | inadmissible |
| `ExternallyAuthenticated(VenueAttestation)` | authoritative | authoritative (not constructible in Lot 04) |

Sufficient evidence in simulation is the simulated venue's own ledger: complete (every execution and settlement it generated since the session started flat), in its execution order, collected at the current boundary. Neither `AccountingStatus::Reconciled` nor `Restated` grants permission; `accounting_provenance()` names the evidence behind a status. Venue authorization in Lot 08 will additionally require: authenticated evidence anchoring the accounting since the last financial obligation, the authoritative ordering key with continuity, a durable journal with acknowledged write-ahead, resolved financial obligations and Lot 07 approval.
