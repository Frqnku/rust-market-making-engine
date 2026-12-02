     # Lot 04 delivery — Order and Position Management

     **Verdict** GO for human approval of the in-memory business functionality. NO-GO for any venue emission: exchange integration, durable journal and durable session identity are Lot 08 work and are not claimed here. Lot 05 has not started.

     ## 1. Executive summary

     | Item | Result |
     | --- | --- |
     | Components | `TradingState` (single writer) owning `OrderManager`, `PositionManager` and `Reconciliation`; every change through `process(&Input)` with prepare and an infallible commit. Pure rules in `mm-domain` (`Order`, `PositionAccounting`, amounts, identifiers, `mul_div`). |
     | Lifecycle | Enum state machine: `PendingNew`, `Open`, `PartiallyFilled`, `Filled`, `Canceled`, `Rejected`, `Unknown`; applied executions, venue-reported cumulative and pending cancel/amend requests (`Sent`, `Uncertain`) kept separately. |
     | Storage | Generational arena of 4,096 slots (configurable), fixed open-addressing indexes for client and venue identifiers, 4,096 tombstones, 16,384 pinned/evictable execution identities, 1,024 funding identities with a watermark, 256 unresolved events. 4,390,912 heap bytes allocated once; nothing grows. |
     | Accounting | Weighted average cost on aggregate entry cost, truncated proportional allocation with the residual kept, exact flips, 256-bit multiply-divide; fees and funding booked once; unrealized PnL from an exact half-atom mid or mark, rounded toward −∞; missing or stale valuation gives no PnL. |
     | Safety | Reservations for pending, unknown, uncertain and reported-but-unapplied executions; sticky reconciliation requirements and derived conditions block placement and amendment (never cancellation); reconciliation verifies evidence and never overwrites accounting. |
     | Tests | 305 pass, 1 ignored, on Windows and Linux (WSL) (239 before; 66 new). About 30,000 inputs in 24 consistent venue simulations and 16 fault-injection simulations, each checked against independent references and replayed. |
     | Allocations | 0 blocks and 0 bytes over 241,639 steady-state inputs; fault transitions, reconciliation verification and journal appends 0 blocks. |
     | Performance (WSL, 5 processes, mean) | Registration 35–40 ns; partial fill 175–193 ns; complete fill with release 323–356 ns; cancellation 193–271 ns; duplicate fill 13–16 ns; lookups 4–7 ns; exposure query about 1.3 ns, from 64 to 4,032 retained orders. Colliding identifiers: venue lookup up to 1.2 µs (documented worst case). |
     | Unchanged | No dependency (`Cargo.lock` byte-identical, 142 packages), no `unsafe`, capture format and golden fixture byte-identical, market data code untouched. |

     ## 2. Implementation scope

     Implemented: everything in sections 4–19 of the request at the in-memory level: order and position managers, lifecycle, identifiers, arena, tombstones, deduplication, out-of-order handling, amend and cancel-replace, numeric types, WAC, fees, funding, valuation, prepare/commit, reservations, reconciliation requirements and contracts, journal contract with an in-memory adapter and replay, benchmarks, allocation qualification, offline end-to-end scenario (`mm-app --order-scenario`), documentation.

     Not implemented (excluded or later lots): venue requests, private streams, signing, risk limits, durable journal or session, crash recovery, backtesting, dashboard, multi-instrument or margin accounting. No Lot 05 work.

     ## 3. Architecture

     ```text
     mm-domain   ids (ClientOrderId, ClientOrderIdSequence, ExchangeOrderId, ExecutionId, FundingId,
               SessionId, CurrencyId) · amounts (SignedQuantity, Notional, Pnl, Fee, Funding)
               order (Order state machine, OrderStatus, RequestState, ReportedStatus, OrderError)
               accounting (PositionAccounting WAC, ValuationPrice) · wide (widening_mul, mul_div)   (std only)
     ▲
     mm-engine   execution (ExecutionEvent, Fill, OrderRef, FundingEvent) · index (FixedIndex)
               orders (OrderManager: arena, indexes, tombstones, execution store, reservations)
               position (PositionManager: WAC state, fees, funding ledger, valuation)
               reconciliation (requirements, unresolved store) · trading (TradingState, Input, Outcome)
               journal (InMemoryJournal, JournaledState, replay)                         (mm-domain only)
     ▲
     mm-app      scenario (offline end-to-end scenario, --order-scenario); allocation qualification test
     ```

     `cargo tree -e normal`: `mm-domain` has no dependency, `mm-engine` only `mm-domain`. No Tokio, serde, network, storage or venue import in either; no `f32`/`f64` in their sources; no lock, atomic or thread in the trading state. Static dispatch only (`FixedIndex<K: IndexKey>` is monomorphized). `mm-hyperliquid` is unchanged.

     End-to-end data flow (today offline; Lot 08 fills the venue side):

     ```text
     command (Place / Cancel / Amend / CancelReplace) ─┐
     venue fact (ack, fill, report, timeout, answer) ──┼─▶ journal append (write-ahead) ─▶ TradingState::process
     funding settlement / position observation ────────┘
     process: placement block? ─▶ locate identifiers (live slot | tombstone | forgotten | unknown | unattributed)
               ─▶ dedup (executions, funding) ─▶ pure transition (Order) + accounting (PositionAccounting)
               ─▶ plan (reservations, record target, binding, settlement) ─▶ commit (infallible)
               refused ─▶ raise requirement, retain event, counters (no financial mutation)
               binding of a venue id ─▶ apply events parked for it
     reads: exposure() · placement_block() · pnl(valuation, now, max_age) · orders() · position()
     ```

     ## 4. Order lifecycle diagram

     ```text
                         Place
                         │
                         ▼
     timeout   ┌──── PendingNew ────┐ rejected (no execution, not acknowledged)
     ┌──────────┤        │ ack       ├───────────────────────────────▶ Rejected (terminal)
     ▼          │        ▼           │
     Unknown ─ack─┼──▶   Open ─────────┤ fill (any non-terminal state)
     │ rejected │        │ fill      │
     └──────────┼────────▼───────────┘
               │   PartiallyFilled ──fill to ceiling──▶ Filled (terminal)
               │        │                                  ▲
               │        │ cancel confirmed / report        │ report Filled
               └────────┴──────────────▶ Canceled (terminal)┘ (from any live state)

     Requests are not states: cancel {Sent → Uncertain on timeout}, amend {Sent → Uncertain};
     a terminal transition clears them. Filled/Canceled with reported > filled still accept
     the missing fills (catch-up) and are released only when filled = reported.
     ```

     ## 5. State transition table

     The complete table, with every valid, idempotent and invalid transition, is in [specification section 3.2](../specs/04-order-position-management.md#32-transition-table); handling of events for settled, forgotten, unknown and unattributed orders is in section 3.3. Summary of invalid categories and their reconciliation reasons:

     | Error | Example | Reason raised (events) |
     | --- | --- | --- |
     | `Terminal`, `NotAcknowledged`, `RequestPending`, `InvalidAmendment` | cancel a filled order; amend before ack; second cancel | none (commands refused; no state change) |
     | `ExchangeIdConflict`, identity conflict | ack with another venue id; fill naming two orders | `ConflictingIdentifiers` |
     | `Overfill`, `SideMismatch`, `Contradiction` | fill beyond ceiling; sell fill on a buy; fill after rejection; Filled after Canceled | `ContradictoryEvent` |
     | `UnexpectedCumulative` | terminal cumulative below applied fills or changing | `UnexpectedCumulative` |
     | `ZeroQuantity`, no identifier | zero fill | `InvalidEvent` |
     | `Overflow` | price × quantity beyond `i128` | `ArithmeticOverflow` |

     ## 6. Storage and identifier design

     | Item | Design |
     | --- | --- |
     | Arena | `Vec<Slot>` of `order_capacity`, allocated once; LIFO free list (warm slots reused first). `Slot { generation: u32, order: Option<Order>, executions: u32 }`. |
     | Handles | `OrderHandle { index, generation }`; `get(handle)` checks both. Release increments the generation; at `u32::MAX` the slot is retired (counter `retired_slots`), so no wraparound can revive a stale handle. |
     | Indexes | `FixedIndex<K>`: buckets `max(2, next_pow2(2 × capacity))` (8,192 for 4,096), linear probing from `mix(key) & mask`, backward-shift deletion. Expected O(1); worst case O(capacity) for colliding keys (measured, section 15). |
     | Client order id | `session << 64 \| counter`, 128 bits, `0x` + 32 hex digits for Hyperliquid `cloid`; deterministic sequence; `IdsExhausted` after `u64::MAX`; failed placements consume nothing. |
     | Session contract | The session id and counter high-water mark must be durable before any emission (Lot 08). Not guaranteed by Lot 04's in-memory state. |
     | Tombstones | Ring of `tombstone_capacity` settled orders with client and venue indexes; oldest evicted (counted). |
     | Execution identities | Records pinned while their order is retained; evictable (FIFO by release) afterwards. All pinned and full: fill refused (`DeduplicationUncertain`). |
     | Capacity limits | Each capacity in `1..=2²⁴` (`u32` positions with a sentinel; bounds a misconfiguration). |

     Saturation guarantees: a full arena refuses placements (`CapacityExhausted`, counted in `capacity_rejections`) while fills, cancellations and reports on existing orders continue; no active or unsettled order is ever overwritten; a full unresolved store drops the event from memory (counted, `StorageSaturation`), never grows.

     ## 7. Financial formulas

     Units: price and quantity atoms 10⁻⁶; notional, PnL, fee, funding 10⁻¹² quote units (price atom × quantity atom, exact). Position `q` (`i128`), entry cost `C ≥ 0`, realized `R`; fill `x` at `p`, direction `d`:

     - open or increase (`q = 0` or `sign(q) = d`): `C += p·x`, `q += d·x`;
     - reduce (`x < |q|`): `A = ⌊C·x/|q|⌋`, `C −= A`, `R += p·x − A` (long) or `A − p·x` (short), `q += d·x`;
     - close (`x = |q|`): `A = C`, so `q = 0` and `C = 0` exactly;
     - flip (`x > |q|`): close, then `C = p·(x − |q|)`, `q = d·(x − |q|)`;
     - unrealized at `m = twice/2`: `m·|q| − C` long, `C − m·|q|` short, rounded toward −∞;
     - `net = realized + unrealized − fees + funding`, each step checked;
     - conservation, exact: `R − sign(q)·C = Σ sell p·x − Σ buy p·x`.

     `mul_div(a, b, d)` computes `a·b` in 256 bits (four 64-bit partial products, no step overflows), divides natively when the product fits `u128`, otherwise by restoring long division over 128 bits with an explicit carry; it refuses `d = 0` or a quotient beyond `u128`. Proportional allocation never overflows when its result is representable (it is at most `C`).

     ## 8. WAC accounting examples

     From `mm-app --order-scenario` (exact output in `crates/app/tests/fixtures/order-scenario.txt`) and `position_accounting.rs`:

     | Step | Fill | Position | Entry cost | Realized |
     | --- | --- | ---: | ---: | ---: |
     | Open long | buy 0.004 @ 60,000 | +0.004 | 240 | 0 |
     | Flip | sell 0.010 @ 60,200 | −0.006 | 361.2 | 0.8 (closed 0.004: 240.8 − 240) |
     | Multi-price (test) | buy 1 @ 60,000, buy 0.5 @ 61,000 | +1.5 | 90,500 | 0 |
     | Partial close (test) | sell 0.7 @ 62,000 | +0.8 | 90,500 − ⌊90,500 × 0.7/1.5⌋ | 43,400 − 42,233.333333333333 |
     | Flip (test) | sell 1.3 @ 59,000 | −0.5 | 29,500 | all remaining cost released |
     | Close (test) | buy 0.5 @ 58,000 | 0 | 0 exactly | conservation holds |
     | Rounding (unit) | cost 10 over 3 atoms, close 1 | 2 atoms | 7 (allocated ⌊10/3⌋ = 3) | final close realizes the residual |

     Scenario valuation: short 0.006 at cost 361.2, mid (60,150 + 60,150.000001)/2 = 60,150.0000005: value 360.900000003, unrealized +0.299999997; with fees 0.0000358 and funding −0.000012345678, net 1.099951851322. Ten seconds later (age = limit) unrealized and net are unavailable.

     ## 9. Rounding guarantees

     - Opening, fees, funding and realized PnL of whole closes are exact (no division).
     - The only division of accounting, the proportional allocation, truncates a nonnegative value at 10⁻¹²; the remainder stays in `C` and is realized at the final close, so no unit is lost: the conservation identity holds exactly (checked after every simulated fill set).
     - Unrealized PnL is exact over 2 and rounded toward −∞ when a half 10⁻¹² unit remains; a gain is never overstated.
     - The average entry price is never stored; `average_entry_price()` returns the exact ratio `(C, |q|)`.
     - No saturation, wraparound or floating point in financial code (hashing and the benchmark RNG use explicit wrapping multiplication; they are not financial).

     ## 10. Exposure reservation model

     Per order on its side: live `max(ceiling, reported) − filled` with `ceiling = max(quantity, pending amendment)`; `Filled`/`Canceled` `reported − filled`; `Rejected` 0. Aggregates update by `old − new` reservation at each commit; `maximum = position + reserved_buy`, `minimum = position − reserved_sell` in O(1). A fill moves its quantity from reservation to position in the same commit. Pending, uncertain or unknown outcomes keep the full reservation. Max is valid for amendments only if the venue applies an amendment atomically to one order with one cumulative quantity; cancel-and-replace sums both orders until the cancellation is confirmed. An independent full scan (`tests/support/mod.rs`, written from public fields) matches the aggregates after every input of every test and simulation.

     ## 11. Fill atomicity

     Prepare (no mutation): quantity, currency, execution identity (duplicate or conflict), identifier resolution, `Order::on_fill` and `on_identified`, `PositionAccounting::after_fill`, fee sum, execution-record target (free or evictable), reservation aggregates, settlement. Commit: bind the venue id, insert the execution record, write the order, aggregates and counters, position and fees; release to a tombstone if settled. Index insertions in the commit have their room and absence established in prepare. Tests inject invalid identities, zero quantities, overflow (notional and fee), contradictory data (overfill, side, payload), unknown orders and execution-store saturation, and assert that orders, position, fees, funding, reservations and execution identities are unchanged. This is in-memory atomicity only.

     ## 12. Deduplication and reconciliation

     - Executions: identity checked first; identical payload → `DuplicateExecution`, different → `ContradictoryEvent`; retained orders keep every identity (pinned), so a miss proves novelty only for them; a late fill for a settled order with an unknown identity → `UnverifiableExecution`, retained, never applied.
     - Funding: ring plus watermark; at or below the watermark and unknown → `DeduplicationUncertain`.
     - Events naming only an unbound venue id are parked and applied when an acknowledgement, report or fill binds that id; never applied on a guessed identity.
     - Sticky reasons (12) block placement and amendment until `Reconcile(evidence)` verifies: no uncertain outcome, no missing execution, equal position, the sorted list of open orders equal to the retained orders (venue id, cumulative = applied). Success clears requirements and dismisses retained events; failure changes nothing.
     - Contracts for Lot 08 (stream continuity, durable identity lookup, safe eviction, replay) are in [specification section 6](../specs/04-order-position-management.md#6-deduplication-contracts).

     ## 13. Persistence contracts

     Write-ahead journal contract ([specification section 11](../specs/04-order-position-management.md#11-journal-and-replay)): configuration header; every input (refused ones included) appended with a contiguous sequence before processing; deterministic processing; durable acknowledgement before any input leading to emission reaches the transport; exact reconstruction of orders, identities and counter, accounting, fees, funding, reservations, execution and funding identities, tombstones and reconciliation state; gaps, reordering or a missing header make a journal ineligible. Implemented: `InMemoryJournal` (bounded, refuses when full), `JournaledState::submit` (append then process), `replay` (sequence check, identical state and results, tested on scenarios with duplicates and contradictions and on every simulation). Not implemented: durability, crash recovery, durable exactly-once processing. The market data capture format is untouched.

     ## 14. Memory layout

     | Type | `size_of` | `align_of` |
     | --- | ---: | ---: |
     | `Order` | 96 | 16 |
     | `Tombstone` | 64 | 16 |
     | `ExecutionRecord` | 96 | 16 |
     | `Fill` | 112 | 16 |
     | `Input` | 112 | 16 |
     | `Outcome` | 64 | 16 |
     | `TradingState` (inline part) | 928 | 16 |

     Preallocated heap at default capacities (dhat and `heap_bytes()` agree to the byte): order manager 4,276,224 bytes (slots, free list, two 8,192-bucket indexes, 4,096 tombstones with two indexes, 16,384 execution records with free list, 32,768-bucket index and eviction ring), position manager 81,920 (funding ring and index), reconciliation 32,768 (256 unresolved events); total 4,390,912 bytes (4.19 MiB) in 14 blocks. The 16-byte alignment comes from `u128` fields (client and execution identifiers, `i128` amounts).

     ## 15. Performance results

     **Environment** ([raw files](../benchmarks/04-order-position-management/results/)): Intel Core i9-12950HX, **WSL 2** Ubuntu 22.04.5, kernel 6.6.87.2, Rust 1.91.1, workspace release profile (no LTO), clocksource `tsc`, logical CPU 2 pinned, 5 independent processes, 100,000 timed operations per row after 10,000 warm-up, mean from batches of 64. Started 2026-12-02 17:28 UTC, after the last production code change. Load average 1.18 before; 5.68 after, raised by the allocation-test build that ends the script. Timer cost: p50 16 ns per individually timed sample; for sub-20 ns operations read the mean.

     Mean ns per operation (median of 5 process means; full table with ranges and coefficient of variation in [`summary.md`](../benchmarks/04-order-position-management/results/summary.md)):

     | Operation | low (64) | half (2,048) | ninety (3,686) | near_full (4,032+) |
     | --- | ---: | ---: | ---: | ---: |
     | Registration (`Place`) | 34.5 | 37.5 | 38.8 | 39.6 |
     | Slot reuse cycle (place, reject, release) | 133.4 | 153.7 | 160.1 | 155.1 |
     | Acknowledgement | 59.9 | 69.4 | 85.8 | 89.9 |
     | Partial fill | 175.2 | 183.7 | 193.2 | 187.1 |
     | Complete fill (incl. release to tombstone) | 322.9 | 346.8 | 352.9 | 355.7 |
     | Duplicate fill | 14.4 | 15.5 | 13.0 | 14.5 |
     | Cancellation (request + confirmation, release) | 193.1 | 214.6 | 256.9 | 270.6 |
     | Amendment (request + acceptance) | 75.6 | 76.7 | 83.3 | 96.7 |
     | Exposure query | 1.24 | 1.24 | 1.54 | 1.30 |
     | Reconciliation fault transition | 26.6 | 29.6 | 32.9 | 30.5 |
     | Client id lookup (sequential / random) | 5.8 / 5.7 | 5.4 / 5.0 | 6.1 / 5.4 | 6.7 / 6.2 |
     | Venue id lookup (sequential / random) | 3.9 / 4.0 | 3.7 / 3.6 | 4.0 / 3.7 | 4.3 / 4.2 |
     | Venue id lookup, **colliding** identifiers | 24.3 | 499.9 | 930.0 | 1,184.5 |

     Occupancy-independent: client order id generation 0.96 ns; position increase 14.8 ns, reduction 18.5 ns, flip 19.9 ns (prepare and commit of accounting alone); reduction with a 256-bit allocation (entry cost near 2¹²⁶, prepare only) 217.4 ns. Percentiles of individually timed samples (timer included), near_full: partial fill p50 226 / p95 321 / p99 394 / p99.9 619 ns; complete fill 348 / 477 / 562 / 1,047 ns; cancellation 251 / 356 / 414 / 523 ns.

     Probe lengths of the venue identifier index (run 1): sequential and random identifiers mean 1.00–1.49, max 21 at 4,032 keys; colliding identifiers (four home buckets) form one cluster: mean 2,015, max 4,031 probes at 4,032 keys.

     Observations, without extrapolation: lookups and exposure queries stay at a few nanoseconds from 64 to 4,032 retained orders with sequential or random identifiers; state transitions grow by 10–40 % with occupancy (larger, colder tables); a complete fill costs about twice a partial fill because it releases the slot (tombstone with two index insertions and up to two evictions, two index removals, execution records made evictable); the worst case of the open-addressing index is real and linear in the cluster (about 1.2 µs at near saturation), which is why worst-case O(1) is not claimed. These are WSL measurements on a virtualized laptop, not bare-metal; no cache-miss counter is available; they exclude any venue or network latency.

     ## 16. Allocation results

     `dhat`, `crates/app/tests/order_allocations.rs`, debug and release identical, Windows and Linux:

     | Origin | Blocks | Bytes |
     | --- | ---: | ---: |
     | `TradingState::new`, default capacities | 14 | 4,390,912 |
     | Steady state: 241,639 inputs over 24,997 lifecycles (place, lookups, ack, partial fill, duplicate, amend, cancel, cancel-replace, complete fill, funding and duplicate, exposure, valuation); 33,333 releases, 29,237 tombstone and 16,949 execution-identity evictions | 0 | 0 |
     | Fault transition (placement and contradictory fill retained) | 0 | 0 |
     | Reconciliation verification | 0 | 0 |
     | Reconciliation evidence construction (caller, cold path) | 1 | 128 |
     | Journal adapter initialization (state + 1,024 records) | 15 | 4,521,984 |
     | 1,000 journal appends and inputs | 0 | 0 |
     | Diagnostic formatting of one line (outside the engine) | 6 | 386 |

     Genuinely allocation-free: registration, identifier generation, lookups, slot reuse, acknowledgements, fills (prepare and commit), duplicates, position accounting, exposure, cancellations, amendments, cancel-replace, tombstone insertion and eviction, execution-identity eviction, funding, valuation, fault transitions, reconciliation verification, journal appends. Allocating: construction (once), evidence vectors, formatting, `ClientOrderId::to_hex`.

     ## 17. Automated test results

     Final qualification after the last production change (Windows 2026-12-02 17:22–17:24 UTC, Linux 17:25–17:27 UTC):

     | Platform | fmt | check | clippy `-D warnings` | test | release build | allocation tests | CRC baseline build | scenario |
     | --- | --- | --- | --- | --- | --- | --- | --- | --- |
     | Windows 11 Home 10.0.26300, MSVC, Rust 1.91.1 | pass | pass | pass | 305 passed, 0 failed, 1 ignored | pass | pass (`order_allocations`, `book_allocations`) | 85 passed, 1 ignored | golden output (fixture written on Windows) |
     | Ubuntu 22.04.5 on WSL 2, Rust 1.91.1 | pass | pass | pass | 305 passed, 0 failed, 1 ignored | pass | pass (`order_allocations`, `book_allocations`, `mm-hyperliquid allocations`) | 85 passed, 1 ignored | release binary output byte-identical to the fixture (`cmp`) |

     Baseline before the lot: 239 passed, 1 ignored (Windows, same day). New tests: 66. The ignored test is the existing golden-capture regeneration helper. Per crate: `mm-domain` 36 (18 new: `wide` 3, `amount` 5, `ids` 2, `accounting` 8); `mm-engine` 80 (45 new: `index` 3 unit; `order_lifecycle` 20, `order_storage` 10, `position_accounting` 7, `order_position_model` 2, `journal_replay` 3); `mm-hyperliquid` 104 (unchanged); `mm-app` 85 (3 new: `order_allocations` 1, `order_scenario` 2).

     Other checks: `Cargo.lock` SHA-256 `262875ce…ab87` unchanged (142 packages, no dependency added); golden capture `82957d3f…8347` unchanged; `cargo tree -e normal`: `mm-domain` none, `mm-engine` → `mm-domain`; no `f32`, `f64`, `unsafe`, lock, Tokio or serde in `mm-domain` or `mm-engine` sources (one existing gate concurrency test uses `std::thread::scope`). The study workspace was not rebuilt (untouched). Hosted CI not run.

     Coverage of the requested cases: every documented transition and invalid category (domain table tests); duplicate acknowledgements; fill before acknowledgement; fills during pending cancellation and amendment; partial fill then cancellation; complete fill then delayed acknowledgement; timeout then acknowledgement; cancellation timeout resolved by a report; conflicting identifiers; missing executions; late events on settled orders; unknown and forgotten orders; unattributed events and their attribution; full capacity, exhaustion and continued processing; slot reuse and stale handles; generation retirement; identifier exhaustion; colliding identifiers through deletion and reinsertion; tombstone, execution-identity and unresolved-event saturation; WAC across prices, partial close, flips, rounding and residual conservation; positive and negative fees and funding; duplicate and conflicting funding, watermark; half-atom, missing, stale and clock-fault valuations; extreme values and overflow; injected preparation failures without financial mutation; reconciliation success and every failure; journal replay, gaps and capacity; 40 seeded venue simulations (about 30,000 inputs consistent plus 16 with fault injection) against independent references (exposure scan, lifecycle monotonicity, exactly-once application, independent `i128` WAC, conservation, reconciliation, replay).

     ## 18. Exact reproducible manual testing instructions

     Prerequisites: the toolchain of the [README](../../README.md); no network; Python 3 only for step 5.

     | Step | Command | Expected |
     | --- | --- | --- |
     | 1 | `cargo fmt --all -- --check`; `cargo check --workspace --all-targets --locked`; `cargo clippy --workspace --all-targets --locked -- -D warnings`; `cargo test --workspace --locked`; `cargo build --workspace --release --locked` | All exit 0; 305 passed, 1 ignored. |
     | 2 | `cargo run --locked -p mm-app -- --order-scenario` | 11 numbered steps, every check `ok`, last lines `journal records: 19; replay: IDENTICAL` and `result: PASSED`, exit 0. Output identical to `crates/app/tests/fixtures/order-scenario.txt` (`diff` or `fc` shows nothing). |
     | 3 | `cargo test -p mm-app --locked --test order_allocations -- --nocapture` | `steady state: 241639 inputs … 0 blocks, 0 bytes`; initialization 14 blocks, 4390912 bytes. |
     | 4 | `cargo test -p mm-engine --locked --test order_position_model` | 2 passed (24 consistent and 16 fault-injection simulations, about 9 s in debug). |
     | 5 | `docs/benchmarks/04-order-position-management/run.sh` (Linux or WSL, idle) | `results/` rewritten; `summary.md` comparable to section 15; `allocations.txt` with 0 steady-state blocks. |
     | 6 | `cargo run --locked -p mm-app -- --order-scenario --capture x` | `error: --order-scenario takes no other option`, exit 2. |
     | 7 | `cargo tree -p mm-engine -e normal --locked` | `mm-engine` → `mm-domain` only. |

     ## 19. Expected outputs

     Step 2 (abridged; the fixture is the reference):

     ```text
     [03] partial execution
          fill 1 (0.004 @ 60000, fee 0.000096): Filled { status: PartiallyFilled, … opened: 4000 … }
          position=0.004 entry_cost=240 realized=0 fees=0.000096 funding=0 reserved_buy=0.006 reserved_sell=0.01 max_position=0.01 min_position=-0.006 block=none
     [04] duplicate execution
          fill 1 again: DuplicateExecution
     [05] amendment
          … reserved_buy=0.008 … (max(0.010, 0.012) − 0.004)
     [08] position reduction and flip
          position=-0.006 entry_cost=361.2 realized=0.8 fees=0.0000358 …
     [09] funding
          mid 60150.0000005: unrealized=0.299999997 net=1.099951851322; 10 s later: unrealized=unavailable (valuation price is stale (10s old))
     [10] reconciliation detection
          venue reports position -0.005: refused: event refused (position_divergence): …
          new placement: refused: placement blocked: reconciliation required (position_divergence)
          reconcile with venue evidence (position -0.006, A open 0.004): Reconciled { dismissed: 0 }
     [11] deterministic replay
          journal records: 19; replay: IDENTICAL
     result: PASSED
     ```

     ## 20. Known limitations

     - No venue integration: event semantics (terminal cumulative quantities, execution identity fields, amendment behavior, `oid` changes on modify) are contracts for Lot 08, not verified against Hyperliquid.
     - No durability: session identity, counter high-water mark, journal and execution identities live in memory; uniqueness across restarts and exactly-once processing across crashes are not provided.
     - Reconciliation compares quantities and identities; two offsetting errors could pass the position check (fill-history watermarks are Lot 08). Dismissed events are counted, not reapplied.
     - A position observation is only meaningful aligned with the execution stream; unaligned snapshots can raise a spurious `PositionDivergence` (fail-closed).
     - Hash indexes are unkeyed: adversarial colliding identifiers degrade lookups to O(cluster) (measured); acceptable for engine and venue identifiers, not for untrusted third parties.
     - Funding deduplication assumes increasing `FundingId`s; an out-of-order identifier below the watermark is refused (reconciliation), not applied.
     - Amendment reservations use `max(old, new)` under the atomic-amendment assumption; if the venue behaves otherwise the adapter must model cancel-and-replace.
     - Amendments are refused under a placement block, like placements (conservative); cancellations are never blocked.
     - WAC differs from venue conventions in general; no automatic comparison of entry price or venue PnL.
     - Benchmarks on one virtualized laptop under WSL; no bare-metal, cache-miss or cross-core measurement; Windows timer resolution (100 ns) makes Windows percentiles unusable.
     - Hosted CI still not run.

     ## 21. Interview knowledge transfer

     - **Order state versus execution state.** The status says what the venue confirmed about the order's life; `filled` says what this process applied; `reported` says what the venue says executed. They diverge legitimately (a fill before its acknowledgement, a cancel confirmation before the last fill message). Merging them either double-counts (a report moving the position) or loses executions (a terminal status discarding missing fills).
     - **Pending cancellations are exposure.** Until the venue confirms with a final cumulative, the order can still fill; releasing the reservation on request (or on timeout) under-states worst-case position exactly when the market is moving.
     - **WAC over FIFO.** A perpetual has one net position and the venue reports an averaged entry; WAC needs one aggregate cost (O(1), no lot list, bounded memory) and gives deterministic flips. FIFO needs an unbounded or capped lot queue and differs from the venue anyway.
     - **Aggregate cost, not average price.** An average rounded at each fill drifts with every partial close; the aggregate is exact, the truncation happens once per reduction and the remainder is kept, so closes are exact and the conservation identity holds to the unit.
     - **Generational handles.** Slots are reused; a bare index held across a release would silently name another order. The generation makes the old handle fail, and retiring a slot at `u32::MAX` keeps that true forever.
     - **A cache miss does not prove novelty.** Bounded caches evict; after eviction a replayed fill looks new. Pinning identities of retained orders makes a miss meaningful for them; for settled or unknown orders a miss is routed to reconciliation.
     - **Prepare and commit over rollback.** Rollback needs an undo for every step and the undo can fail or be forgotten; computing the complete next state first and committing with assignments leaves no partial state to repair, and refusals are trivially mutation-free.
     - **Reconcile with the venue.** Local state is derived from messages that can be lost, duplicated, reordered or contradicted; the venue's account is the external truth. Reconciliation verifies, and corrections arrive as events, so the local ledger stays auditable and never silently overwritten.
     - **Genuinely allocation-free.** Every steady-state path listed in section 16, measured with `dhat` over 241,639 inputs including evictions. Not allocation-free: construction, evidence vectors, journal records (reserved up front), formatting.
     - **Measured versus theoretical.** Measured: latencies and throughput per occupancy (section 15), zero allocations, probe lengths. Theoretical: expected O(1) lookups (uniform hashing), O(128)-step division bound, cache-residency arguments; worst-case O(capacity) lookup is real and measured with colliding identifiers.

     ## 22. Acceptance checklist

     - [x] Repository inspected; baseline (239 passed, 1 ignored) and working tree preserved; no unrelated change.
     - [x] Domain and engine independent of network, Tokio, serialization, storage and venue APIs; no new dependency, no `unsafe`, no locks, no floating point in financial code.
     - [x] Order Manager and Position Manager distinct, owned by one writer; fills atomic across both.
     - [x] Enum lifecycle with private fields, typed errors, separate requests; every listed guarantee (timeouts, unconfirmed cancels, delayed acks, terminal with missing executions, duplicates, contradictions, no silent exposure loss) tested.
     - [x] Preallocated generational arena (4,096 default), stale-handle rejection, generation retirement, fixed indexes, saturation behavior; lookup complexity documented without a false worst-case O(1) claim.
     - [x] Client, venue, execution and funding identifiers typed; `cloid`-compatible 128-bit client id; exhaustion; durable-session contract stated, not claimed.
     - [x] Bounded tombstones; slot release only after settlement; late events never attached to reused slots.
     - [x] Bounded execution identity tracking; conflicts and saturation fail closed; contracts for continuity, durable lookup, reconciliation, eviction and replay.
     - [x] Out-of-order events: fill before ack, unattributed events parked and attributed, missing executions visible.
     - [x] Amendment and cancel-and-replace with conservative reservations and documented max/sum assumptions.
     - [x] Numeric types and checked arithmetic; 256-bit multiply-divide documented and independently tested.
     - [x] WAC with exact formulas, truncation, residual conservation, flips; fees and funding with sign conventions; currency checks; valuation with source, time, freshness, exact half atom.
     - [x] Prepare and commit; injected failures mutate no financial state.
     - [x] Incremental reservations equal a full scan after every event.
     - [x] Reconciliation requirements, placement block, verification without overwrite.
     - [x] Journal contract, in-memory adapter, replay identical including duplicates and contradictions.
     - [x] Benchmarks (five runs, four occupancies, three identifier distributions, timer cost, memory) and allocation qualification.
     - [x] Offline end-to-end scenario with golden output; documentation (spec, ADR 0007, architecture, roadmap, financial model, ports, testing, glossary, README).
     - [x] Qualification on Windows and WSL (section 17).
     - [ ] Human approval of Lot 04.

     ## 23. GO / NO-GO

     **GO** for human approval of Lot 04 as in-memory business functionality: the order lifecycle, storage, identifiers, deduplication, accounting, reservations, reconciliation requirements and replay determinism are implemented to the specification, every gate passes on Windows and Linux, steady-state processing allocates nothing, and the benchmarks ran after the last production change.

     **NO-GO** for exchange order emission on this basis alone: durable session identity, the durable write-ahead journal, crash recovery, private stream integration and verification of Hyperliquid semantics (terminal cumulative quantities, execution identity, amendment behavior) are Lot 08 requirements, and exposure limits are Lot 07. **NO-GO** for starting Lot 05 until the owner approves.
