# Lot 04-R1 delivery — Accounting Integrity and Reconciliation Hardening

**Verdict** GO for human approval of the corrected Lot 04 business functionality, with one decision explicitly left to the owner (restating accounting from a verified history, section 9). NO-GO for venue emission (Lot 08 obligations, section 17). Lot 05 has not started. The original [Lot 04 report](04-order-position-management.md) is preserved unchanged as historical evidence.

## 1. Executive summary

| Item | Result |
| --- | --- |
| Defects | All seven reported or audited defects reproduced on the Lot 04 code, corrected and covered by regression tests; ten mutation checks restoring the unsafe behaviors are all detected. |
| Reconciliation | Per-obligation model: each retained refused event needs its own resolution; lost events, position divergences and failed history verifications are unbacked obligations. A position and order snapshot resolves only non-financial discrepancies; a verified complete history (exact venue-order WAC replay) resolves the rest. Nothing is cleared wholesale; counters are never reset. |
| Requests | `RequestId` per cancellation and amendment; every answer carries it; a bounded `RequestLedger` classifies answers to non-pending requests (duplicate, stale, contradiction); an answer never mutates another request. |
| Saturation | A lost event is an explicit failure (`EventLost`, `retained: false`) and an unbacked obligation; attribution failures are re-retained and counted. |
| Order evidence | Side, price, quantity, cumulative, optional remaining quantity and status, sorted and unique; pending amendments make the parameters in force undeterminable and fail verification. |
| Ordering | Accounting is `Provisional` until a verified history reproduces it in venue order; a divergence (including one caused only by order) fails closed. No reordering, no restatement. In the simulations, reordered delivery diverged in 20 of 24 seeds. |
| Arithmetic | Realized and unrealized PnL use an exact signed difference of `u128` values; net PnL a 256-bit sum; only genuinely unrepresentable results are refused. 72 vectors agree with an arbitrary-precision Python oracle. |
| Tests | 335 passed, 0 failed, 1 ignored on Windows and WSL Ubuntu (Lot 04: 305; 30 new; 6 Lot 04 tests corrected because they asserted the defects, section 11). |
| Allocations | 0 blocks and 0 bytes over 249,972 steady-state inputs (now including duplicated request answers); snapshot verification 0; history verification (cold path) 3 blocks per 1,000 executions. |
| Memory | 5,046,272 preallocated bytes (+655,360: request ledger 524,288, larger order slots 131,072). `Order` 96 → 128 bytes. |
| Performance (WSL, mean) | Fills, lookups, duplicates, exposure and fault transitions unchanged within noise; amendment +94–144 % and cancellation +38–62 % (request ledger); registration +12–44 % (larger slots, obligation check). Section 13. |
| Unchanged | No dependency (`Cargo.lock` byte-identical, 142 packages), no `unsafe`, capture format and golden capture byte-identical, market data code untouched. |

## 2. Original defects and reproduction scenarios

Each scenario was written as a test asserting the safe behavior and run against the Lot 04 code before any change (2026-12-02, Windows). All failed:

| # | Defect | Scenario | Lot 04 result |
| --- | --- | --- | --- |
| D1 | Reconciliation dismisses unresolved financial events | Two refused executions (buy 1 @ 60,000, sell 1 @ 60,100); `Reconcile` with position 0 and no open orders | `Reconciled`, placement reopened |
| D2 | Stale amendment answer resolves a newer amendment | A accepted; B requested; A's acceptance repeated | B applied: quantity 20 instead of 12 |
| D2b | Same class on cancellations (audit) | A rejected; B requested; A's rejection repeated | B cleared |
| D3 | Lost event reported as parked | Unresolved capacity 1; two unattributed fills | second: `Ok(AwaitingAttribution)` |
| D4 | Order evidence checks identifiers only | Evidence type cannot carry side, price or quantity | `Reconciled` |
| D5 | Representable net PnL refused | `net(i128::MAX, 1, fee 1, 0)` | `None` |
| D5b | Representable unrealized PnL refused | Valuation above `i128::MAX`, difference representable | refused (see note) |

Note on D5b: the first reproduction used a case whose valuation (2¹²⁷ − 2⁶⁴) is in fact below `i128::MAX`; it failed on its own premise assertion, not on the defect. The defect was then established on a correct case (long 2⁶⁴ − 1 at 2⁶³ − 1 marked at 2⁶³ + 1; valuation 2¹²⁷ + 2⁶⁴ − 2⁶³ − 1; difference 2·(2⁶⁴ − 1)) by a mutation check: restoring the Lot 04 subtraction makes the new test fail (M6). The realized-PnL variant (proceeds (2⁶⁴ − 1)² above `i128::MAX`, realized 2¹²⁷ − 2⁶³ representable) is established the same way (M6b).

The reproduction file targeted the Lot 04 API and could not compile after the request identity change; its scenarios live on, rewritten for the new API, in `crates/engine/tests/r1_regressions.rs` and the domain tests.

## 3. Root cause analysis

- **D1.** Reconciliation was modeled as one boolean state: verified position and orders called `complete()`, which cleared every reason and dismissed every event. Position and order equality is a necessary condition for accounting integrity, not a sufficient one: offsetting executions, prices, fees and funding are invisible to it.
- **D2.** A pending request was a state without an identity; answers named only the order, so any answer of the right kind matched whatever was pending.
- **D3.** `retain()` returned whether it stored the event; `park()` ignored the result.
- **D4.** `ReportedOrder` was designed for cumulative quantities only; confirmed parameters were never compared.
- **D5.** Intermediate values were converted into `i128` before subtracting (valuation, proceeds) or summed stepwise (net), so a large intermediate refused a small result.

## 4. Corrections

| Area | Change | Files |
| --- | --- | --- |
| Requests | `RequestId`, `RequestIdSequence`, `RequestKind`; `PendingCancel`, `PendingAmend.request`; answers act only on the matching pending request; `RequestLedger` ring (8,192) with index; correlation before order lookup; outcomes recorded at commit (`Accepted`, `Rejected`, `Moot`, `Accepted` when executions prove an amendment) | `domain/src/ids.rs`, `domain/src/order.rs`, `engine/src/requests.rs`, `engine/src/execution.rs`, `engine/src/trading.rs` |
| Reconciliation | Obligations per reason (`open`, `unbacked`), stable `UnresolvedId`, `Retry` input, resolutions by kind, `resolve_non_financial`, `resolve_by_history`; new reasons `RequestMismatch`, `AccountingDivergence` | `engine/src/reconciliation.rs`, `engine/src/trading.rs` |
| Evidence | `ReportedOrder` full fields; `AccountHistory`, `HistoryExecution`; `verify_orders`, `verify_history`; `AccountingStatus` | `engine/src/trading.rs`, `engine/src/position.rs` (`funding_amount`) |
| Saturation | `park` and `refuse` report loss explicitly; lost events are unbacked obligations; attribution outcomes counted | `engine/src/trading.rs`, `engine/src/reconciliation.rs` |
| Arithmetic | `signed_difference`, `WideSum`; used in realized, unrealized and net | `domain/src/wide.rs`, `domain/src/accounting.rs`, `domain/src/amount.rs` |
| Qualification | `r1_regressions.rs`, extended `order_position_model.rs`, domain boundary tests, oracle test and tool, allocation test, benchmark rows, scenario | tests, `tools/accounting_oracle.py`, `crates/app/src/scenario.rs` |

## 5. Updated reconciliation model

```text
refused event ──▶ store has room? ── yes ──▶ retained with reason (event obligation, UnresolvedId)
                                  └─ no ───▶ lost: reason + StorageSaturation (unbacked)
position observation ≠ local ─────────────▶ PositionDivergence (unbacked)
history verification fails ───────────────▶ AccountingDivergence (unbacked)

Retry { id } ── applied / already applied ─▶ that event resolved ── refused again ─▶ re-retained
Reconcile(position, open orders) verified ─▶ non-financial events resolved; financial ones remain
Reconcile(…, complete history) verified ──▶ every event and unbacked obligation resolved; accounting Reconciled
any failure ───────────────────────────────▶ nothing resolved
```

A failed or incomplete reconciliation never reopens placement: `placement_block()` is derived from the remaining obligations. Full rules: [specification section 10](../specs/04-order-position-management.md#10-reconciliation).

## 6. Reconciliation reason resolution matrix

| Reason | Raised by | Resolved by | Per event | Complete history | In Lot 04 | Until Lot 08 |
| --- | --- | --- | --- | --- | --- | --- |
| `UnknownOrder` | never-issued client id | order evidence (non-financial), history (financial) | yes | financial | yes | history provenance |
| `ForgottenOrder` | tombstone evicted | as above | yes | financial | if invalid | re-applying genuine executions |
| `UnverifiableExecution` | unknown identity for a settled order | history | yes | yes | if counted or invalid | genuine missing execution |
| `ConflictingIdentifiers` | ids lead to two orders | order evidence / history | yes | financial | yes | — |
| `ContradictoryEvent` | overfill, conflicting payload, terminal contradictions | history; retry if transient | yes | yes | yes | — |
| `UnexpectedCumulative` | impossible cumulative | history (per-order totals) | yes | yes | yes | — |
| `InvalidEvent` | zero quantity, no identifier | history | yes | yes | yes | adapter defect |
| `CurrencyMismatch` | other currency | history | yes | yes | yes | multi-currency (out of scope) |
| `ArithmeticOverflow` | stored value beyond `i128` | history if invalid | yes | yes | if invalid | genuine unrepresentable fill |
| `DeduplicationUncertain` | pinned execution store; funding below watermark | retry when evictable; history | yes | funding | yes | an order pinning the whole store |
| `StorageSaturation` | lost event | history only | no | yes | yes | durable journal recovery |
| `PositionDivergence` | position differs | history only | no | yes | yes | aligned snapshots |
| `RequestMismatch` | uncorrelatable answer | order evidence; history for confirmations | yes | confirmations | yes | adapter correlation |
| `AccountingDivergence` | history does not reproduce local accounting | a later verifying history | no | yes | if local state later matches | restatement (approval) or journal recovery |

## 7. Request identity and correlation model

- **Distinctions.** Order identity (`ClientOrderId`), request identity (`RequestId`), request kind (`RequestKind`), confirmed parameters (`Order::price`/`quantity`), requested parameters (`PendingAmend`), outstanding state (`RequestState::Sent`/`Uncertain`), outcome (`RequestOutcome` in the ledger).
- **Generation.** One `RequestIdSequence` per state, from `first_request_id` (default 1, zero raised to 1), monotonic, refused after `u64::MAX` (`RequestError::IdsExhausted`); a refused request consumes nothing. Deterministic and replayed identically. The high-water mark must be durable before emission (Lot 08).
- **Correlation.** Identity checked first (never issued, evicted, other order, other kind → `RequestMismatch`); the order's matching pending request is transitioned; any other answer is classified against the recorded outcome (duplicate, stale, contradiction) and never touches the pending request. Answers carry no executions; executions are never discarded because a request is stale.
- **Authoritative facts.** `CancelConfirmed` and `OrderReport` end the order whatever request is pending; a confirmation naming a request recorded as `Rejected` is a contradiction. Pending requests then become `Moot` (or `Accepted` when the confirmation names them, or when executions proved an amendment).
- **Adapter contract.** Hyperliquid answers are correlated by the adapter from its own request bookkeeping; the venue is not assumed to echo identifiers. An answer the adapter cannot correlate must not be emitted as a request answer; the order's state is then established by an authoritative report (fail closed until then: uncertain requests keep their reservations and block placement).
- **Memory.** Ledger 524,288 bytes; `Order` +32 bytes (two request identities and alignment).

## 8. Event saturation guarantees

- Retained, attributed, applied, refused and lost are distinct outcomes: `AwaitingAttribution` only when stored; `Event { retained: true }` when quarantined; `Event { retained: false, fault: EventLost }` when lost; attribution results counted (`attributed_applied`, `attributed_refused`).
- An event removed from the store for attribution and then refused is re-retained in the slot it just freed (room is guaranteed), never lost.
- A lost event creates an unbacked `StorageSaturation` obligation (and its own reason unbacked): only a verified complete history resolves it; snapshots and retries do not.
- Placements and amendments are blocked; cancellations, executions on known orders and requests answers continue. No storage grows.

## 9. Accounting ordering guarantees and limitations

| Order | Definition | Guarantee |
| --- | --- | --- |
| Engine input order | Journal sequence | Deterministic processing and replay (tested) |
| Accounting application order | Input order, plus parked executions in parking order at attribution | Equal to journal replay order (tested) |
| Venue execution order | The venue's order (Lot 08 defines the key) | Not established by Lot 04 |
| Journal replay order | Journal sequence | Identical state and results (tested) |

WAC depends on order: buy 1 @ 100, buy 1 @ 200, sell 1 @ 150 realizes 0 and leaves cost 150; buy, sell, buy realizes 50 and leaves 200 (`the_same_executions_in_another_order_give_other_accounting`). The engine therefore reports accounting as `Provisional` until a verified history reproduces it in venue order. A history whose venue-order replay differs raises `AccountingDivergence` and keeps placement blocked (`applying_executions_out_of_venue_order_is_detected_and_fail_closed`). The simulations quantify the risk: with delivery reordered within a window of 1 to 6 events, 20 of 24 seeds diverged and failed closed; 4 verified.

**Decision required (not implemented).** Resolving an ordering divergence needs either guaranteed in-order delivery (Lot 08 contract) or restating local accounting from the verified history. Restatement overwrites local accounting with venue-derived values and is a material architectural decision: it is reported for approval, not implemented. No timestamp-based reordering is attempted.

## 10. Financial arithmetic corrections

| Operation | Lot 04 | Lot 04-R1 | Genuinely unrepresentable |
| --- | --- | --- | --- |
| Realized PnL of a close | proceeds converted to `i128` first | `signed_difference(u128 proceeds, allocated)` | cumulative realized outside `i128` |
| Unrealized PnL | valuation converted to `i128` first | `signed_difference(u128 valuation, cost)` (long) or `(cost, ⌈valuation⌉)` (short) | valuation beyond `u128`, result outside `i128` |
| Net PnL | stepwise checked `i128` | `WideSum` (two 128-bit limbs), final check only | total outside `i128` (for example −`i128::MIN` fee) |
| Proportional allocation, closes, flips | exact | unchanged (exact, `mul_div` unchanged) | — |
| Exposure bounds | `i128::try_from(reserved)` | unchanged: reserved ≤ 2²⁴ × 2⁶⁴ < 2⁸⁸, conversion cannot fail | — |

Exact: opening cost, allocation (floor), residual, closes, flips, realized, unrealized (floor toward −∞), net, fees and funding sums. The independent oracle (`tools/accounting_oracle.py`, Python integers and fractions) generated 72 vectors (12 boundary cases including those above, 60 random over magnitudes up to `u64::MAX`); production equals all of them (`crates/domain/tests/accounting_oracle.rs`), and the oracle re-verifies its own file on Linux (`EQUAL: 72 vectors`).

Audit of adjacent items: signed minimum handled (`unsigned_abs`, `i128::MIN` result accepted exactly in `signed_difference`, negation of `i128::MIN` fee exact in `WideSum`); position magnitude conversions use `unsigned_abs`; no saturation, no floating point.

## 11. Regression test results

`crates/engine/tests/r1_regressions.rs` (24 tests): the 12 required reconciliation cases (offsetting missing executions; identical positions with different realized PnL; missing fees; missing funding; conflicting execution identity; forgotten order with an unverifiable execution; storage overflow; position verified with unresolved financial events; partial reconciliation; complete reconciliation; idempotent repetition; replay), the 12 request cases (A/B acceptance and rejection duplicates, delayed timeout, answers after settlement, unknown, wrong kind and wrong order identities, duplicate cancellation answers, timeout then confirmation, executions during pending requests, identifier exhaustion, replay with reordered and duplicated answers), saturation (lost event, attribution failure), complete order evidence (side, price, quantity, venue id, remaining, cumulative, status, duplicates, missing, unknown, pending amendment), ordering (pure and engine) and index placeholders as ordinary values. Domain: `signed_difference`, `WideSum`, realized and unrealized boundaries, request-mismatched answers; oracle vectors.

Lot 04 tests corrected because they asserted a defect (each change is a correction, not a weakening):

| Test | Lot 04 assertion | Corrected assertion |
| --- | --- | --- |
| `amount::net_pnl_applies_the_sign_conventions` | intermediate overflow refuses a representable net | net equals `i128::MAX`; `−i128::MIN` fee alone still refused |
| `position_accounting::extreme_positions_and_signed_bounds_are_exact_or_refused` | short marked at `u64::MAX` overflows | exact −2¹²⁷ + 2⁶³; a genuinely unrepresentable case added |
| `order_storage::unresolved_event_saturation_…` | lost event `Ok(AwaitingAttribution)` | `Err(EventLost, retained: false)` |
| `order_lifecycle::reconciliation_verifies_evidence_…` | snapshot dismisses a foreign execution and reopens trading | snapshot leaves it; history resolves it; every evidence field checked |
| `order_lifecycle::late_events_…`, `order_storage::tombstone_saturation_…` | cancel rejection without a request is stale | a placement timeout is the stale answer (a request answer without a request is now `RequestMismatch`) |

Mutation checks (unsafe behavior restored temporarily, then reverted; each run fails):

| # | Mutation | Detected by |
| --- | --- | --- |
| M1 | snapshot reconcile resolves everything | 4 tests in `r1_regressions` |
| M2 | lost event reported as parked | `r1_regressions` |
| M3 | domain ignores request identity | `order_lifecycle` (added test) |
| M3b | engine skips ledger correlation | 4 tests in `r1_regressions` |
| M4 | evidence ignores side, price, quantity | `r1_regressions` |
| M5 | history ignores execution counts | `r1_regressions` |
| M6, M6b | unrealized, realized convert before subtracting | domain tests (added) |
| M7 | net PnL summed stepwise | domain test |
| M8 | history compares only the position | both model tests |

M3, M6 and M7 survived a first run (no direct test, or a mutation that did not compile); the missing tests were added and the mutations re-run until detected.

## 12. Model-based qualification

`crates/engine/tests/order_position_model.rs`, reference model independent of production decisions:

- The simulated venue now issues answers with request identities, keeps each order's price and quantity in force and its executions in venue order; evidence is complete (open orders with every field, history in venue order with fundings).
- Per input: reservations against a full scan; lifecycle monotonicity; no financial mutation on refusal; **request non-interference** (an answer to a request other than the order's pending one leaves the order identical; 29 cases in consistent runs, more in fault runs); placement must fail while an injected fault awaits a verified history.
- Final: exactly-once application; independent `i128` WAC in application order; conservation; reconciliation must succeed **exactly when** the independent reference computed in venue order equals the one in application order, and otherwise fail with `HistoryMismatch::Accounting` and stay blocked; replay identical.
- Faults added: unknown request identity, wrong request kind (besides foreign, conflicting, overfill, currency, zero-quantity executions).
- Results (both platforms): consistent runs 30,414 inputs over 24 seeds, 4 verified, 20 fail-closed on ordering; fault runs 6,435 refusals, 77 verified reconciliations, 200 fail-closed reconciliations.

## 13. Performance comparison

Same harness, method, machine (Intel Core i9-12950HX, **WSL 2** Ubuntu 22.04.5, Rust 1.91.1, CPU 2 pinned, 5 processes, 100,000 operations per row), campaign started 2026-12-02 18:43 UTC after the last production change; load 1.57 before, 4.47 after (allocation-test build at the end). Raw: [`docs/benchmarks/04-r1-accounting-integrity/`](../benchmarks/04-r1-accounting-integrity/); row-by-row: [`comparison.md`](../benchmarks/04-r1-accounting-integrity/results/comparison.md). Mean ns (median of 5 run means):

| Operation | low | half | ninety | near_full | Change vs Lot 04 | Cause |
| --- | ---: | ---: | ---: | ---: | --- | --- |
| Partial fill | 184.8 | 183.7 | 201.3 | 200.2 | 0 to +7 % | noise (hot path unchanged) |
| Complete fill | 287.9 | 324.0 | 357.5 | 342.9 | −11 to +1 % | noise |
| Duplicate fill | 14.0 | 14.3 | 15.0 | 12.9 | −11 to +15 % | noise |
| Exposure query | 1.25 | 1.20 | 1.32 | 1.23 | ≈ 0 | — |
| Lookups (sequential, random) | 3.6–6.2 | | | | ≈ 0 | — |
| Reconciliation fault transition | 27.1 | 31.1 | 31.4 | 31.7 | −4 to +5 % | — |
| Registration | 38.6 | 44.4 | 55.8 | 55.4 | +12 to +44 % | larger order slots (+32 B), obligation check over 14 reasons |
| Slot reuse cycle | 171.2 | 183.2 | 206.5 | 183.1 | +18 to +29 % | same |
| Acknowledgement | 72.0 | 86.0 | 93.3 | 96.5 | +7 to +24 % | request settlement check, larger order copies |
| Amendment (request + acceptance) | 172.9 | 186.7 | 196.4 | 187.8 | +94 to +144 % | ledger issue (ring eviction: index removal and insertion), correlation, outcome update |
| Cancellation (request + confirmation) | 303.3 | 346.9 | 408.6 | 373.6 | +38 to +62 % | same |
| Duplicate request answer (new) | 34.5 | 41.2 | 51.4 | 51.1 | — | ledger lookup and classification |

Percentiles (near_full, individually timed, timer included, median of 5 runs) p50 / p95 / p99 / p99.9: amendment 192 / 267 / 321 / 544 ns; cancellation 360 / 488 / 561 / 1,320 ns; duplicate request answer 51 / 76 / 95 / 142 ns. Throughput at near_full: amendment 5.3 M/s, cancellation 2.7 M/s, duplicate answer 19.6 M/s. Run-to-run coefficient of variation mostly 3–15 %. Cold path (not benchmarked): history verification O(h log h); 1,000 executions allocate 3 blocks (80,000 bytes). The request-path increase (about 100 ns per request) is the measured cost of correlation; it was not optimized in this lot (correctness first). Candidate optimizations for Lot 11 if profiling warrants: cache the required-reason set instead of recomputing it per placement; size the ledger to avoid steady-state eviction.

## 14. Allocation and memory comparison

| Origin | Lot 04 | Lot 04-R1 |
| --- | --- | --- |
| Initialization (default) | 14 blocks, 4,390,912 B | 16 blocks, 5,046,272 B |
| Steady state | 241,639 inputs, 0 | 249,972 inputs (incl. duplicated request answers), 0 |
| Fault transition | 0 | 0 |
| Snapshot verification | 0 (incomplete evidence) | 0 (complete evidence of retained orders) |
| History verification, 1,000 executions | — | 3 blocks, 80,000 B (cold path) |
| Journal appends | 0 | 0 |
| Diagnostic line | 6 blocks, 386 B | unchanged |

| Store | Lot 04 bytes | R1 bytes |
| --- | ---: | ---: |
| Order manager | 4,276,224 | 4,407,296 (`Order` 96 → 128 B, align 16) |
| Request ledger | — | 524,288 (8,192 × 32 B records + 16,384-bucket index) |
| Position manager | 81,920 | 81,920 |
| Reconciliation | 32,768 | 32,768 |
| `TradingState` inline | 928 | 1,248 |

## 15. Exact manual testing instructions

| Step | Command | Expected |
| --- | --- | --- |
| 1 | `cargo fmt --all -- --check`; `cargo check --workspace --all-targets --locked`; `cargo clippy --workspace --all-targets --locked -- -D warnings`; `cargo test --workspace --locked`; `cargo build --workspace --release --locked` | all exit 0; 335 passed, 1 ignored |
| 2 | `cargo test -p mm-engine --locked --test r1_regressions` | 24 passed |
| 3 | `cargo test -p mm-engine --locked --test order_position_model -- --nocapture` | `30414 inputs; 4 seeds verified against venue order, 20 fail-closed on input order; 29 foreign answers checked` and `6435 refusals, 77 verified reconciliations, 200 fail-closed` |
| 4 | `cargo run --locked -p mm-app -- --order-scenario` | 11 steps, every check `ok`, `journal records: 21; replay: IDENTICAL`, `result: PASSED`; identical to `crates/app/tests/fixtures/order-scenario.txt` |
| 5 | `cargo test -p mm-app --locked --test order_allocations -- --nocapture` | `steady state: 249972 inputs … 0 blocks, 0 bytes`; initialization 16 blocks, 5046272 bytes |
| 6 | `python3 tools/accounting_oracle.py verify crates/domain/tests/fixtures/accounting-vectors.txt` (Linux or WSL) | `EQUAL: 72 vectors, 0 mismatches` |
| 7 | `docs/benchmarks/04-r1-accounting-integrity/run.sh` (Linux or WSL, idle) | `results/` and `comparison.md` rewritten |

## 16. Expected outputs

Scenario fixture changes (all required by the corrections):

| Line | Lot 04 | Lot 04-R1 | Why |
| --- | --- | --- | --- |
| amendment request | `AmendRequested` | `AmendRequested { request_id: RequestId(1) }` | request identities |
| cancellation request | `CancelRequested` | `CancelRequested { request_id: RequestId(2) }` | same |
| delayed events | — | `duplicated acceptance of the amendment request: Unchanged(Duplicate)` + check | demonstrates correlation |
| reconciliation | snapshot → `Reconciled { dismissed: 0 }`, unblocked | snapshot → `Reconciled { resolved: 0, history_verified: false, remaining: ReasonSet(position_divergence) }`, still blocked; complete history → `Reconciled { …, history_verified: true, remaining: ReasonSet(-) }`, unblocked, accounting reconciled | D1 corrected |
| journal | 19 records | 21 records | two added inputs |

```text
[10] reconciliation detection
     venue reports position -0.005: refused: event refused (position_divergence): PositionMismatch { … }, not retained
     new placement: refused: placement blocked: reconciliation required (position_divergence)
     reconcile with position -0.006 and open order A (0.012 @ 60010, 0.004 filled): Reconciled { resolved: 0, history_verified: false, remaining: ReasonSet(position_divergence) }
     ok   position and orders alone cannot clear a divergence
     reconcile with the venue's complete history (2 executions, 1 funding): Reconciled { resolved: 0, history_verified: true, remaining: ReasonSet(-) }
     ok   a verified history clears the requirement; accounting reconciled
[11] deterministic replay
     journal records: 21; replay: IDENTICAL
result: PASSED
```

## 17. Remaining Lot 07 and Lot 08 obligations

- **Lot 07**: limits on `exposure()`; consult `placement_block()` before any placement or amendment; keep cancellation available under blocks; treat `AccountingStatus::Provisional` as an input to loss limits (provisional PnL).
- **Lot 08**: durable session, client counter and request identifier high-water marks; write-ahead durable journal with acknowledgement before transport; correlation of every request answer to its `RequestId`; terminal events with final cumulative quantities; documented `ExecutionId` mapping and stream continuity; executions in venue order with an ordering key, or provisional accounting; complete open-order evidence and continuity-proven history retrieval with provenance; aligned position snapshots; confirmed amendment semantics; recovery of genuine executions for forgotten or settled orders; the decision on restatement (requires approval).

## 18. Interview knowledge transfer

- **Why matching positions prove nothing.** Net position is a sum; offsetting errors (a missing buy and a missing sell) cancel in it but not in realized PnL, fees or cost. Integrity needs the executions themselves: counts, payloads and an exact replay.
- **Obligations, not flags.** A flag cleared by one call lets an unrelated verification erase an unresolved discrepancy. Counting obligations per reason and resolving each with a named justification makes partial reconciliation safe and auditable.
- **Request identity.** Asynchronous answers can be delayed, duplicated and reordered; without the identity of the request they answer, a late answer to A is indistinguishable from an answer to B. A monotonic identity plus a bounded outcome ledger turns duplicates and stale answers into no-ops and contradictions into reconciliation.
- **Authoritative facts versus answers.** A cancel confirmation or order report states what the order is; a request answer states what happened to one request. The first always applies (unless contradictory); the second applies only to its own request.
- **Order dependence of WAC.** Average cost is path-dependent when reductions interleave with increases at different prices. Deterministic replay proves reproducibility of the engine's order, not equivalence to the venue's.
- **Exact arithmetic at boundaries.** Convert after subtracting, not before; sum in a wider accumulator; refuse only results that cannot be represented. Check against an oracle with unbounded integers.
- **Mutation checks.** A regression test is only as good as its ability to fail: restoring each defect and watching the suite fail is the evidence.

## 19. Acceptance checklist

- [x] Matching positions cannot hide unresolved accounting discrepancies (D1 tests, M1, M5, M8).
- [x] Missing opposite-side executions cannot be silently dismissed.
- [x] Reconciliation cannot clear unrelated or unjustified requirements (partial reconciliation test, matrix).
- [x] Delayed request answers cannot mutate newer requests (12 request tests, simulation non-interference, M3, M3b).
- [x] Lost events are never reported as retained (M2).
- [x] Open-order reconciliation verifies every confirmed field (M4).
- [x] Accounting ordering assumptions explicit and fail-closed (`Provisional`, `AccountingDivergence`, 20 of 24 seeds fail closed).
- [x] Financial arithmetic boundaries handled; oracle agreement (M6, M6b, M7).
- [x] Exposure and atomicity guarantees intact (full scan and no-mutation checks on every simulated input).
- [x] All applicable qualification checks pass on Windows and WSL; steady state allocation-free.
- [x] No dependency, no `unsafe`, capture format unchanged, original Lot 04 report and benchmarks preserved.
- [ ] Owner decision on restating accounting from a verified history (section 9).
- [ ] Human approval of Lot 04 (with R1).

## 20. GO / NO-GO

**GO** for human approval: every acceptance criterion of the review is met and evidenced by reproductions, regression tests, mutation checks, model-based qualification on both platforms and an independent arithmetic oracle; steady-state processing remains allocation-free. One item is deliberately left open for the owner: whether a verified history may restate local accounting (today an ordering divergence stays blocked). **NO-GO** for exchange emission (section 17). **NO-GO** for Lot 05 until approval.
