# Lot 04-R2 delivery — Accounting Restatement and Recovery

**Verdict** GO for human approval of Lot 04 as completed by Lot 04-R1 and Lot 04-R2, subject to the owner's review of the decisions taken in this lot without prior approval (section 15.3). NO-GO for venue emission (Lot 07 and Lot 08 obligations, section 15). Lot 05 has not started. The [Lot 04](04-order-position-management.md) and [Lot 04-R1](04-r1-accounting-integrity.md) reports and their benchmark results are preserved unchanged.

## 1. Executive summary

| Item | Result |
| --- | --- |
| Restatement | New explicit inputs `BeginRecovery`, `Restate(RestatementEvidence)`, `AbandonRecovery`, distinct from `Reconcile`. A qualified complete history is replayed in authoritative order into a separate candidate state, which is verified and then committed by one move assignment. A failed history verification never triggers it. |
| Consistency boundary | Recovery identity plus the count of venue facts processed. Evidence older than the current count is refused (`StaleEvidence`); facts arriving meanwhile are processed normally and never overwritten. |
| Qualification | 34 named refusals in three classes (5 inconclusive, 15 invalid evidence, 14 contradiction); contradictions raise `AccountingDivergence`. Provenance (`InternallyValidated` / `ExternallyAuthenticated`) is recorded, never trusted; the authentication type cannot be constructed in this lot. |
| Recovery results | In the model simulations, every ordering divergence (20 of 24 consistent seeds, 133 in fault runs) is restated to exactly the independent venue-order reference; 264 insufficient or stale candidates are refused without effect. Lot 04-R1 left those seeds blocked. |
| Journal | Each `Restate` input is followed by a `RestatementAudit` record; room for both is checked before processing; replay regenerates and verifies the audit. Original records are never rewritten. |
| Cancellation audit | Found and fixed a Lot 04-R1 defect: an answer to a still-pending request whose ledger record was evicted was unmatchable. Added a cancellation reserve of request identifiers. Cancellation verified available under every saturation and during recovery. Remaining limitation after full exhaustion documented with the Lot 07/08 contract. |
| Amendment audit | Executions beyond the confirmed quantity now prove only the amended quantity: price and acceptance are no longer inferred, uncertainty is preserved, the request outcome is `Evidenced`. |
| Memory defect found | `TradingState::clone` lost the stores' spare capacity (`Vec::clone` keeps the length only); a committed candidate would have allocated on the engine path. Stores now clone with their reserved capacity; tested. |
| Tests | 368 passed, 0 failed, 1 ignored on Windows and WSL Ubuntu (Lot 04-R1: 335; 33 new; 1 Lot 04-R1 assertion corrected). 13 mutation checks, all detected (one equivalent mutant explained). |
| Allocations | Steady state 249,972 inputs, 0 blocks, 0 bytes (unchanged); also 0 after a restatement of 1,000, 10,000 and 100,000 executions; stale refusals and recovery inputs 0. |
| Restatement cost (WSL, median) | 1.93 ms (1,000 executions), 3.54 ms (10,000), 20.6 ms (100,000), 217 ms (1,000,000). Temporary memory: one candidate (5,046,272 bytes at default capacities) plus about 112 bytes per execution. |
| Hot path (WSL, 5 processes) | Within run-to-run noise of Lot 04-R1 (section 12). |
| Unchanged | No dependency (`Cargo.lock` SHA-256 `262875ce…ab87`, 142 packages), no `unsafe`, no floating point, no lock; capture format and golden capture (`82957d3f…8347`) byte-identical; market data code untouched. |

## 2. Approved architectural decision

Owner decision 20, option C, recorded in [ADR 0008](../adr/0008-accounting-restatement.md) and as decision 20 of [ADR 0007](../adr/0007-order-and-position-management.md): authoritative execution ordering in normal operation; fail closed on divergence; controlled reconstruction from complete authoritative history; atomic replacement of qualified accounting state; preservation of the original journal and audit trail.

The repository did not contain the written text of decision 20 or of options A and B. ADR 0008 records option C as worded in the Lot 04-R2 brief; the owner should confirm that the record matches the approved text. Decisions 18 (amendment inference) and 19 (cancellation availability) were numbered and taken by this lot; they need approval (section 15.3).

## 3. Restatement architecture

```text
                      venue facts keep flowing (applied / retained / never discarded)
                                         │
BeginRecovery ──▶ boundary (r, venue_sequence) ──▶ placements and amendments blocked, cancels allowed
                                         │
Restate(evidence @ boundary) ──▶ PREPARE (no live mutation)
   1 boundary: same recovery, venue_sequence unchanged          ─ else StaleRecovery / StaleEvidence
   2 lifecycle determinable: no uncertain outcome or pending amendment
   3 qualify evidence: identity, currency, flat opening, counts, ordering keys,
     unique ids, funding order, exact reconstruction, positions, open orders
   4 cross-check local facts: applied ⊆ history (payloads equal), orders, tombstones, capacity
   5 candidate = capacity-preserving clone; rebuild position, funding ledger,
     execution identities, orders (ordinary plan/commit), obligations
   6 verify candidate: footprint, no uncertainty, position, every open-order field, reservations scan
       │ any failure ─▶ refused, live state unchanged, recovery stays open,
       │                contradiction ─▶ AccountingDivergence raised; audit recorded
       ▼
COMMIT: *self = candidate (one move; nothing fallible) ─▶ audit recorded ─▶ placement re-evaluated
```

Code: `crates/engine/src/trading/restatement.rs` (a child module of `trading`, so it shares the single writer's private state without widening any public mutation path). Domain: `Order::restated` (executions established from history, lifecycle never inferred), `Order::amendment_evidenced`. Stores: `OrderManager::rebuild_executions`, `restate_order`, `PositionManager::restate`, `Reconciliation::resolve_by_restatement`, `clone_reserved`.

## 4. History qualification contract

| Area | Check | Class on failure |
| --- | --- | --- |
| Session and instrument | evidence session equals the state's session; instrument equals `TradingConfig::instrument` (new field) | invalid evidence |
| Accounting currency | evidence, every fee and every funding in the settlement currency | invalid evidence |
| Starting state | `opening_position` flat (sessions start flat; carried positions unsupported) | invalid evidence |
| Completeness | declared execution and funding counts equal the lists; local applied counts ≤ history counts; every remembered execution and funding present; open orders complete in both directions; terminal and settled orders' totals equal their final cumulative | invalid evidence / contradiction |
| Authoritative ordering | `OrderedExecution::sequence` strictly increasing; the list order is the application order; timestamps are never used | invalid evidence |
| Execution identity | unique; a repeat with the same payload `DuplicateExecution`, with another `ConflictingExecution` | invalid evidence |
| Funding identity | strictly increasing identifiers (also proves uniqueness) | invalid evidence |
| Conflicting payloads | a locally applied execution or funding whose payload differs: refused, never overwritten (fees included) | contradiction |
| Order identity | every execution names an order this session issued (`ForeignExecution`); one side per order; side equal to the local order's | contradiction / invalid evidence |
| Quantities and prices | positive quantities; prices positive by type; per-order totals within `u64` | invalid evidence / contradiction |
| Arithmetic | the complete reconstruction is checked; any overflow refuses | contradiction |
| History versus order evidence | each open order's cumulative equals its history executions; each live order's totals at least its applied and reported executions and below its quantity | invalid evidence / contradiction |

**Internally validated versus externally authenticated.** `HistoryProvenance::InternallyValidated` is what tests, the offline scenario and paper trading produce: the engine checked it, nobody authenticated it. `ExternallyAuthenticated(VenueAttestation)` is reserved for Lot 08; `VenueAttestation` has a private field and no constructor, so nothing in this codebase can claim authentication. Provenance is recorded in the audit and changes no check; there is no trusted flag. The accounting status after a restatement is `Restated`, distinct from `Reconciled`, so Lot 07 can tell reconstructed figures apart. History retrieval, provenance, durable checkpoints and the authoritative ordering key remain Lot 08 obligations; the offline qualification adapter is not production authentication.

## 5. Prepare and commit implementation

- **Prepare** (`qualify`, then `prepare`): every check of section 4 on the live state through shared references; then `Box::new(self.clone())` and the rebuild on the candidate only: `PositionManager::restate` (accounting, fees, funding, counts, funding ledger in history order, watermark never decreasing); `rebuild_executions` (history order; identities of live orders pinned and linked to their slot; others evictable oldest first); each retained order replaced by `Order::restated(total)` through the ordinary `plan_update`/`commit_update` (reservations, uncertain and missing counts, settlement, tombstones); `resolve_by_restatement`; verification marker; recovery closed. Then the candidate is verified: footprint equal to the live state's, no uncertain outcome, no missing execution, position equal to the evidence, the Lot 04-R1 `verify_orders` on the candidate (every open-order field), reservations equal to a full scan.
- **Commit**: counters and audit written on the candidate, then `*self = *candidate`. No arithmetic, no lookup, no allocation can fail there.
- **Refusal**: live financial state untouched (orders, position, fees, funding, reservations, identities, requests); the audit and counters are updated; a contradiction raises an unbacked `AccountingDivergence`; the recovery stays open so placement stays blocked.
- **Evidence an order lifecycle needs** is never derived from executions: uncertain outcomes, pending amendments, unacknowledged or missing live orders, terminal orders reported open all refuse. Lifecycle corrections arrive as ordinary events first.

## 6. Consistency boundaries

| Question | Answer |
| --- | --- |
| What defines the boundary? | `(RecoveryId, venue_sequence)`: `venue_sequence` counts `Execution`, `Funding`, `PositionObservation` and `Retry` inputs, whatever their outcome. |
| Events arriving during collection or qualification | Processed normally by the single writer: applied, duplicated, retained or parked; never discarded. They move `venue_sequence`, so the evidence becomes stale and is refused; the controller re-arms the recovery and collects again. |
| Newer events and older snapshots | A restatement commits only when no venue fact was processed since the evidence boundary: the history covers every financial fact the engine holds (and every remembered one is checked). An older snapshot can never overwrite a newer event. |
| Stale candidates | Evidence of a previous recovery: `StaleRecovery`. Evidence before newer facts: `StaleEvidence`. Both inconclusive, both allocation-free. |
| Placements, amendments, cancellations | Placements, amendments and cancel-replace blocked while a recovery is open (`PlacementBlock::RecoveryInProgress`); cancellations accepted, they do not move the boundary, and pending cancellations survive the restatement. |
| After the restatement | The adapter releases buffered facts: those in the history are duplicates of the reconstructed identities; newer ones apply on top and make accounting provisional again. |
| Network buffering and exchange synchronization | Lot 08. The engine contract is tested offline and deterministically. |

## 7. Recovery scenarios and limitations

| Scenario | Lot 04-R2 | Evidence (test) | Still requires |
| --- | --- | --- | --- |
| Correct executions applied in the wrong order | Restated exactly to the venue-order reference | `a_qualified_history_corrects_an_ordering_divergence`, `the_same_executions_in_any_delivery_order_…`, model simulations | Lot 08 ordering key and continuity |
| Missing executions (live and terminal orders) | Reconstructed; terminal orders settle and release exposure | `missing_opposite_side_executions_…`, `incomplete_history_cannot_authorize_recovery`, `exposure_is_consistent_after_recovery` | — |
| Missing fees | Reconstructed with their execution | `a_lost_execution_with_its_fee_…` | — |
| A local fee or payload that differs from the venue's | Refused (contradiction), never overwritten | `a_locally_applied_fee_that_differs_is_never_overwritten` | Journal recovery or investigation |
| Missing funding (never delivered, below the watermark) | Reconstructed; watermark never decreases | `a_lost_execution_with_its_fee_and_missing_funding_are_recovered` | — |
| Genuine executions of settled orders (identity evicted, re-delivered) | Included once | `recovery_involving_settled_forgotten_and_evicted_orders` | — |
| Genuine execution beyond a settled order's final cumulative | Refused (contradiction) | `a_late_execution_beyond_a_settled_orders_final_cumulative_stays_blocked` | Venue evidence on that order (Lot 08) |
| Genuine executions of forgotten orders | Accounting reconstructed; no lifecycle recreated | `recovery_involving_settled_forgotten_and_evicted_orders` | History provenance (Lot 08) |
| Previously lost events | Financial content reconstructed; lifecycle verified through open orders | `a_lost_execution_with_its_fee_…` | Durable journal (Lot 08) |
| Execution identity eviction | Store rebuilt from the history | same | — |
| Accounting divergence | Restated | model simulations | Authentication (Lot 08) |
| Uncertain outcomes, pending amendments, unacknowledged or missing live orders | Refused (inconclusive or contradiction) | `uncertain_outcomes_and_pending_amendments_…`, `incorrect_order_evidence_is_refused` | Authoritative order reports (Lot 08) |
| Executions of another session's orders | Refused (contradiction) | `executions_of_orders_this_session_never_issued_…` | Single-session account contract |
| Identities pinned by live orders beyond capacity | Refused | `pinned_identities_beyond_capacity_…` | Larger configured capacity |

## 8. Journal and replay semantics

- `JournalRecord { sequence, entry }` with `JournalEntry::Input(Input)` or `JournalEntry::RestatementAudit(Box<RestatementAudit>)` (previously `input` directly; breaking for the in-memory adapter only).
- `JournaledState::submit` requires room for two records before a `Restate` input is appended or processed; a full journal refuses it unprocessed (`journal_saturation_is_detected_before_a_restatement_is_processed`).
- The audit holds: attempt ordinal, `venue_sequence`, boundary, provenance, a deterministic 64-bit evidence fingerprint (not a MAC), history counts, accounting before and after, exposure before and after, remaining obligations, and `Committed(RestatementDecision)` (added executions and fundings, orders updated and settled, identities retained, accounting changed, resolutions by justification) or `Refused(RestatementError)`. With the preceding input (which carries the full evidence) it reproduces the original state, the evidence, the decision, the corrected state, the obligations and the exposure.
- `replay` processes inputs, verifies each audit against the regenerated one (`AuditMismatch`), refuses an audit following no restatement (`UnexpectedAudit`) and a restatement lacking its audit except as the last record (`MissingAudit`, a crash between the two appends).
- Original execution records are never rewritten or removed; the scenario checks the five original fill records after its restatement; tests check identical final state and results across a refused, a committed and an idempotent restatement, and that a tampered or misplaced audit makes the journal ineligible.
- This is deterministic in-memory journal semantics. Durable storage, crash recovery and fsync semantics are Lot 08. The `Restate` record embeds the evidence (about 96 bytes per execution); a durable journal must budget for it.

## 9. Emergency cancellation audit

| Condition | Cancellation request | Its answer | Evidence |
| --- | --- | --- | --- |
| Order arena saturated | available (needs no slot) | applied | `cancellation_stays_available_under_every_saturation` |
| Execution identities saturated by pinned records | available | applied (a confirmation with missing executions keeps them reserved) | same |
| Unresolved store saturated, event lost | available | applied | same |
| Tombstone ring saturated | available | applied | same |
| Request ledger saturated | available (issuing evicts the oldest record) | **was refused in Lot 04-R1** when the pending request's record had been evicted (`RequestMismatch`, `Evicted`), contradicting the module documentation; now correlated through the order's pending identity | `an_evicted_ledger_record_never_prevents_answering_a_pending_cancellation` (fails on the Lot 04-R1 rule: mutation R-M7) |
| Reconciliation required | available | applied | Lot 04-R1 tests, same |
| Recovery open, restatement in progress or refused | available; does not stale the evidence; survives the commit | applied | `recovery_blocks_placements_and_amendments_but_never_cancellations` |
| Request identifier exhaustion | the last `order_capacity` identifiers are reserved for cancellations; amendments and cancel-replace refused with `ReservedForCancellation` | — | `request_identities_near_exhaustion_are_kept_for_cancellations` |
| Full exhaustion | not representable (`IdsExhausted`) | an authoritative `CancelConfirmed` or `OrderReport` without a request identity still ends the order | same |

No request identifier is reused and no correlation rule is bypassed. Limitation and contract for Lots 07 and 08: after full exhaustion of a session's request space no cancellation can be correlated; Lot 08 must rotate to a new durable session well before exhaustion and expose an independent emergency path (venue cancel by order, or a venue-side scheduled cancel) whose effect is learned only from authoritative facts; Lot 07 must keep that path authorized under every block. A cancellation whose outcome is uncertain cannot be re-requested (one pending cancellation per order); a resend is an adapter retry of the same request under Lot 08 semantics. Exchange cancellation is not implemented.

## 10. Amendment inference audit

What an execution beyond the confirmed quantity (or a reported cumulative beyond it) establishes, with one amendment pending and the atomic-amendment assumption:

| Fact | Established? | Lot 04-R1 | Lot 04-R2 |
| --- | --- | --- | --- |
| Effective quantity | Only that the amended quantity was in force (the order executed more than the old one) | adopted | live: not adopted (exposure `max(old, new) − filled` kept); terminal: adopted, because the final cumulative cannot exceed the quantity in force |
| Effective price | No: a fill price bounds the limit, it does not reveal it | adopted | never adopted from executions |
| Request identity | Only the single pending amendment can be in force; no other request is touched | correct | unchanged |
| Amendment outcome | Not the venue's answer; the request may still be answered | `Accepted`, pending cleared, uncertainty cleared (placement reopened) | live: request stays pending with its `Sent`/`Uncertain` state (uncertainty keeps blocking); terminal: `Evidenced`; a later acceptance is a duplicate, a later rejection a contradiction |

Regression tests: `executions_beyond_the_confirmed_quantity_do_not_confirm_an_uncertain_amendment`, `a_rejection_contradicting_executions_beyond_the_confirmed_quantity_is_quarantined`, `a_terminal_fill_at_the_amended_quantity_records_evidence_not_acceptance`, `a_cancel_confirmation_beyond_the_confirmed_quantity_is_ambiguous_about_price`, `a_report_beyond_the_confirmed_quantity_keeps_the_amendment_pending` (including a decrease contradicted by executions). Mutations R-M10 and R-M11 restore the Lot 04-R1 inference and are detected.

Evidence required from the Lot 08 adapter: an authoritative order report carrying the limit price and total quantity in force (Hyperliquid order status), the venue's amendment semantics (in-place modify versus cancel-and-new with a new order identifier and separate cumulative quantities, in which case it must be modeled as cancel-replace), and the request correlation of each amendment answer. An amendment whose answer is lost is resolved by that report, not by inference.

## 11. Regression and model-based tests

New: `crates/engine/tests/r2_restatement.rs` (32 tests, listed by section: restatement correctness 5, history qualification 6, consistency boundary 4, atomicity, idempotence, journal and replay 4, recovery scenarios 5, emergency cancellation 3, amendment inference 5) and `crates/app/tests/restatement_allocations.rs` (1). Required cases and where they are covered:

| Required case | Test |
| --- | --- |
| Same executions delivered in different orders | `the_same_executions_in_any_delivery_order_restate_to_the_venue_order_reference` (4 delivery permutations, identical snapshots) |
| Restatement correcting WAC divergence | `a_qualified_history_corrects_an_ordering_divergence` |
| Missing opposite-side executions, unchanged net position | `missing_opposite_side_executions_with_unchanged_net_position_are_recovered` |
| Missing fees and funding | `a_lost_execution_with_its_fee_and_missing_funding_are_recovered` |
| Duplicate and conflicting identities | `duplicate_conflicting_and_unordered_identities_are_refused` |
| Incomplete history | `incomplete_history_cannot_authorize_recovery`, `identity_currency_opening_and_completeness_header_are_qualified` |
| Incorrect order evidence | `incorrect_order_evidence_is_refused` |
| Arithmetic overflow | `arithmetic_overflow_during_reconstruction_is_refused` |
| Stale candidates; events after the boundary | `stale_candidates_are_rejected`, `events_after_the_boundary_are_processed_and_make_the_candidate_stale` |
| Failed restatement preserves state | `failed_restatements_leave_financial_state_unchanged` and a state comparison after every refusal in the other tests |
| Repeated restatement idempotent | `repeated_restatement_is_financially_idempotent` |
| Journal saturation before commit | `journal_saturation_is_detected_before_a_restatement_is_processed` |
| Replay across multiple restatements | `replay_reproduces_multiple_restatements_and_verifies_their_audits` |
| Settled and forgotten orders | `recovery_involving_settled_forgotten_and_evicted_orders`, `a_late_execution_beyond_…` |
| Exposure after recovery | `exposure_is_consistent_after_recovery` (and the full-scan check of `Harness::run` after every input) |
| Cancellation during reconciliation | section 9 tests |
| Ambiguous amendment inference | section 10 tests |

**Model-based qualification** (`order_position_model.rs`, independent `i128` WAC reference). When a reconciliation fails because input order differs from venue order, the simulation now opens a recovery and restates from the venue truth; the restated position, entry cost, realized PnL, fees and funding must equal the independent reference computed in venue (identifier) order exactly, placement must reopen and the status must be `Restated`. The accounting order of the reference follows the engine (venue order after each restatement, application order afterwards). In fault runs, every recovery first submits a history missing its last execution and a candidate made stale by a duplicate funding; both must be refused with orders and position unchanged and placement blocked. Final checks (exactly once, conservation, replay identical) are unchanged.

| Run (both platforms identical) | Lot 04-R1 | Lot 04-R2 |
| --- | --- | --- |
| Consistent, 24 seeds | 30,414 records; 4 verified, 20 fail-closed for the rest of the run; 29 foreign answers | 30,474 records; 4 verified, 20 fail-closed then restated to the reference (20 restatements); 26 foreign answers |
| Faults, 16 seeds | 6,435 refusals, 77 verified reconciliations, 200 fail-closed | 6,200 refusals, 153 verified reconciliations, 133 fail-closed, 133 restatements equal to the reference, 264 insufficient or stale restatements refused |

The fail-closed count drops because a restated seed verifies at later reconciliations instead of failing again; the record and foreign-answer counts change because restatement adds records and the narrowed amendment inference keeps amendments pending longer in the simulated streams.

**Mutation checks** (each applied temporarily, targeted tests run, source restored):

| # | Mutation | Result |
| --- | --- | --- |
| R-M1 | no staleness check | detected (`events_after_the_boundary_…`) |
| R-M2 | no check that local executions are in the history | detected (4 tests) |
| R-M3 | no live-order-in-evidence check in qualification | survived: equivalent mutant, the candidate's second verification refuses with the same error |
| R-M3b | R-M3 and no candidate order verification | detected (`incorrect_order_evidence_is_refused`) |
| R-M4 | ordering keys not checked | detected |
| R-M5 | tombstone totals not checked | detected |
| R-M6 | invalid retained fills counted as included | detected |
| R-M7 | Lot 04-R1 ledger eviction rule restored | detected |
| R-M8 | journal checks room for one record only | detected |
| R-M9 | no cancellation reserve | detected |
| R-M10 | terminal adoption also adopts the amended price | detected (2 tests) |
| R-M11 | Lot 04-R1 live amendment adoption restored | detected (4 tests) |
| R-M12 | stores clone with `Vec::clone` | detected (`restatement_allocations`) |
| R-M13 | reconstruction ignores authoritative order (reverse) | detected by both model tests |

**Corrected Lot 04-R1 assertion** (a correction, not a weakening): `order_lifecycle::every_invalid_transition_category_is_refused` asserted that a fill beyond the confirmed quantity adopts the amendment (quantity 20, no pending amendment). It now asserts the confirmed quantity and price unchanged, the amendment pending and evidenced, the reservation `max(10, 20) − 15`, and that a rejection then contradicts. No other existing test changed.

## 12. Performance and memory results

Machine and method as Lot 04 and Lot 04-R1: Intel Core i9-12950HX, **WSL 2** Ubuntu 22.04.5, Rust 1.91.1, logical CPU 2 pinned, five independent processes, 100,000 operations per row. Campaign started 2026-12-02 22:15:40 UTC after the last production change, once the 1-minute load average was below 1.5 (load 1.25 before, 1.13 after; Lot 04-R1: 1.57 and 4.47). A first campaign started at load 6.89 is preserved in `results-loaded-run/` and not used. Raw: [`docs/benchmarks/04-r2-accounting-recovery/`](../benchmarks/04-r2-accounting-recovery/); row by row: [`comparison.md`](../benchmarks/04-r2-accounting-recovery/results/comparison.md).

**Existing processing** (mean ns, median of 5 run means; Lot 04-R1 → Lot 04-R2):

| Operation | low | half | ninety | near_full | Reading |
| --- | --- | --- | --- | --- | --- |
| Partial fill | 184.8 → 176.3 | 183.7 → 198.0 | 201.3 → 206.9 | 200.2 → 213.6 | −5 to +8 %, CV 5–13 % |
| Complete fill | 287.9 → 304.3 | 324.0 → 315.8 | 357.5 → 378.9 | 342.9 → 368.0 | +6/+6/+7 % at three occupancies, −3 % at half; CV 7–13 %; not attributed (the fill path gained one counter increment and a changed outcome computation for cleared amendments) |
| Duplicate fill | 14.0 → 13.0 | 14.3 → 13.0 | 15.0 → 15.1 | 12.9 → 15.2 | −9 to +18 % (CV up to 43 %) |
| Amendment | 172.9 → 166.2 | 186.7 → 186.6 | 196.4 → 181.1 | 187.8 → 195.6 | −8 to +4 % (reserve check added) |
| Cancellation | 303.3 → 291.2 | 346.9 → 305.4 | 408.6 → 369.7 | 373.6 → 364.9 | −12 to −2 % |
| Registration | 38.6 → 37.1 | 44.4 → 40.6 | 55.8 → 54.2 | 55.4 → 54.3 | −9 to −2 % (recovery check added) |
| Acknowledgement, reconciliation fault, lookups, exposure, duplicate request answer, slot reuse, position rows | | | | | −19 to +16 %, within each row's CV |

Percentiles are in `summary.md`; for example near_full p99 complete fill 602 → 611 ns, cancellation 561 → 585 ns. Conclusion: no measurable regression beyond run-to-run variation; the restatement code is not on these paths.

**Restatement (cold path)**, five independent processes per size, median of run medians:

| Executions | Qualification (dry run) | Restatement (qualification + candidate + verification + commit) | ns per execution (restatement) |
| ---: | ---: | ---: | ---: |
| 1,000 | 0.117 ms | 1.93 ms | 1,933 |
| 10,000 | 1.23 ms | 3.54 ms | 354 |
| 100,000 | 7.77 ms | 20.6 ms | 206 |
| 1,000,000 | 75.3 ms | 217 ms | 217 |

Ranges of run medians and maxima are in `restatement.md` (one run per size showed outliers up to 2.5× the median). The 1,000-execution figure is dominated by the fixed cost of cloning and rebuilding the 5 MB of preallocated stores. Windows smoke run (not a campaign): 1.93, 3.73 and 20.8 ms.

**Complexity.** Qualification O(h log h + n + t + e) time (sort of h identifiers, per-order totals, n open orders, t tombstones, e remembered identities) and O(h) space; candidate O(C + h) time and O(C) space, C the configured store capacities; commit O(1) (a move; the old state is dropped). Engine path unchanged: O(1) expected per input.

**Memory** (dhat, release, both platforms identical):

| Item | Value |
| --- | --- |
| Persistent preallocated memory | 5,046,272 bytes, unchanged |
| `TradingState` inline | 1,248 → 1,776 bytes (audit record, recovery state, instrument, counters); `Order`, `Input`, `Outcome`, `Fill` unchanged (128, 112, 64, 112 B) |
| Steady state | 249,972 inputs, 0 blocks, 0 bytes; after a restatement of 1,000 / 10,000 / 100,000 executions: 10,001 inputs, 0 blocks, 0 bytes each |
| Stale refusal; abandon and begin recovery | 0 blocks, 0 bytes |
| Qualification temporary memory | 3 blocks; 112,000 / 1,120,000 / 11,200,000 bytes for 1,000 / 10,000 / 100,000 executions (112 bytes per execution) |
| Restatement temporary memory | 20 blocks; 5,160,048 / 6,168,048 / 16,248,048 bytes (one candidate of 5,046,272 bytes plus the qualification buffers and the boxed audit) |
| Peak above the live heap | 5,080,048 bytes (1,000); 5,368,048 (10,000); for 100,000 dhat could attribute only the qualification peak (11,200,000), the restatement peak being bounded by its 16,248,048 allocated bytes |
| Evidence itself (caller-owned) | 96 bytes per execution |

## 13. Exact reproducible manual testing instructions

From a clean checkout, Windows (MSVC) or Linux, Rust 1.91.1 from `rust-toolchain.toml`:

| Step | Command | Expected |
| --- | --- | --- |
| 1 | `cargo fmt --all -- --check`; `cargo check --workspace --all-targets --locked`; `cargo clippy --workspace --all-targets --locked -- -D warnings`; `cargo test --workspace --locked`; `cargo build --workspace --release --locked` | all exit 0; 368 passed, 1 ignored |
| 2 | `cargo test -p mm-engine --locked --test r2_restatement` | 32 passed |
| 3 | `cargo test -p mm-engine --locked --test order_position_model -- --nocapture` | the two lines of section 14 |
| 4 | `cargo run --locked -p mm-app -- --order-scenario` | 12 steps, every check `ok`, `journal records: 32; replay: IDENTICAL`, `result: PASSED`; identical to `crates/app/tests/fixtures/order-scenario.txt` |
| 5 | `cargo test -p mm-app --release --locked --test order_allocations -- --nocapture` | `steady state: 249972 inputs … 0 blocks, 0 bytes`; initialization 16 blocks, 5046272 bytes |
| 6 | `cargo test -p mm-app --release --locked --test restatement_allocations -- --nocapture` | stale refusal 0 blocks; three `after restatement … 0 blocks, 0 bytes` lines; `heap_bytes after 5046272` |
| 7 | `cargo test -p mm-app --locked --features crc32c-bytewise-baseline` | 86 passed, 1 ignored |
| 8 | `cargo run --locked -p mm-app -- --verify-capture crates/app/tests/fixtures/golden-v2.mmcap` | `QUALIFIED …`, exit 0 |
| 9 | `python3 tools/accounting_oracle.py verify crates/domain/tests/fixtures/accounting-vectors.txt` (Linux or WSL) | `EQUAL: 72 vectors, 0 mismatches` |
| 10 | `cargo tree -p mm-engine -e normal --locked`; `sha256sum Cargo.lock` | `mm-engine` → `mm-domain` only; `262875ce…ab87` |
| 11 | `cargo bench -p mm-engine --bench restatement` | CSV rows for 1,000, 10,000 and 100,000 executions, every restatement `accounting_changed: true` (asserted) |
| 12 | `docs/benchmarks/04-r2-accounting-recovery/run.sh` (Linux or WSL, idle) | `results/` rewritten, including `comparison.md` and `restatement.md` |

## 14. Expected outputs

Model tests (step 3):

```text
30474 records; 4 seeds verified against venue order, 20 fail-closed on input order then restated (20 restatements equal to the venue-order reference); 26 foreign answers checked
6200 refusals, 153 verified reconciliations, 133 fail-closed, 133 restatements equal to the venue-order reference, 264 insufficient or stale restatements refused without effect
```

Scenario (step 4): steps 1–10 are byte-identical to Lot 04-R1. New step 11 and the replay step:

```text
[11] accounting restatement (Lot 04-R2)
     fill 4 (D buy 0.004 @ 60100), delivered in engine order: Filled { … realized: Pnl(400000000000) }
     fill 3 (F sell 0.002 @ 60500), delivered in engine order: Filled { … opened: 2000 … }
     position=-0.004 entry_cost=241.4 realized=1.2 fees=0.00010808 …
     reconcile with the venue-order history: refused: reconciliation failed: History(Accounting)
     ok   an ordering divergence fails closed; reconciliation never restates
     begin recovery: RecoveryStarted { boundary: EvidenceBoundary { recovery: RecoveryId(1), venue_sequence: 17 } }
     new placement during recovery: refused: placement blocked: reconciliation required (accounting_divergence)
     restate from the qualified history (4 executions in venue order, 1 funding): Restated { ordinal: 1, accounting_changed: true }
     realized 1.2 -> 1.5; entry_cost 241.4 -> 241.1; status Restated
     ok   venue-order accounting restated atomically; placement reopened
     ok   original execution records intact (5 fill inputs journaled)
[12] deterministic replay
     journal records: 32; replay: IDENTICAL
```

Independent derivation (in the code comment and checked): short 0.006 at cost 361.2; venue order adds F (sell 0.002 at 60,500, cost 482.2), then D buys 0.004 back, allocating half the cost (241.1) against proceeds 240.4: +0.7 realized on top of 0.8, cost 241.1. The engine order (D first) realized 0.4 and left 241.4.

## 15. Remaining Lot 07 and Lot 08 obligations

**Lot 07.** Limits on `exposure()`; consult `placement_block()` (now including `RecoveryInProgress`); treat `AccountingStatus::Provisional` and `Restated` from internally validated evidence as unauthenticated in loss limits; keep cancellations authorized under every block and during recovery; define with Lot 08 the emergency cancellation path that needs no request identity.

**Lot 08.** Everything listed by Lot 04 and Lot 04-R1, plus: history retrieval with provenance, authentication (`VenueAttestation`), continuity proof and the authoritative execution ordering key; buffering (bounded) of private facts across a recovery boundary and their release after the restatement; durable journal with audit records and crash recovery; authoritative order reports with the price and quantity in force and the venue's amendment semantics; session rotation before request identifier exhaustion and an independent emergency cancellation path; durable checkpoints so that histories do not need to start at the session's flat opening.

### 15.3 Decisions taken in this lot without prior approval, limitations, deviations

| # | Item | Why | Risk |
| --- | --- | --- | --- |
| 1 | Decision 18: amendment inference narrowed (live orders keep the pending amendment; terminal adopts quantity only; `Evidenced` outcome) | Mandated by the audit (section 10); the shape is this lot's | Amendments whose answer is lost stay pending until an order report (Lot 08) |
| 2 | Decision 19: ledger eviction correlation fix; reserve of `order_capacity` request identifiers for cancellations | Defect found by the audit; reserve keeps cancellations available | Amendments refused in the last 4,096 identifiers of a 2⁶⁴ space |
| 3 | Restatement resolves retained order reports and cancel confirmations as `Superseded` | Complete open-order evidence and per-order histories were verified on the candidate | A lifecycle fact contradicting the evidence is dismissed; it is counted in the audit |
| 4 | Refusal classes; contradictions (including arithmetic and capacity) raise `AccountingDivergence` | Fail closed on evidence that local state cannot be trusted | An operator abandoning a recovery stays blocked until evidence verifies |
| 5 | Boundary counts every venue fact (including position observations and retries); evidence must equal the current count | Simplest proof that no newer fact exists | The adapter must pause delivery while collecting |
| 6 | Restatement allowed with no obligation outstanding (explicit operator input) | Explicit and qualified like any restatement | None beyond the audit |
| 7 | Placement reopens after a restatement from internally validated evidence | Same rule as a Lot 04-R1 verified history; status `Restated` distinguishes it | Unauthenticated evidence until Lot 08 (NO-GO for emission stands) |
| 8 | Funding watermark after restatement is the maximum of the previous and rebuilt ones | Never accept as new what was refused as unverifiable | More conservative refusals |
| 9 | Stores clone with their reserved capacity (`Clone` implemented by hand for three stores) | Defect found: clones lost capacity | None |
| 10 | Public API changes: `TradingConfig::new(instrument, session, currency)` and `instrument` field; `JournalRecord::entry`; new enum variants (`AccountingStatus::Restated`, `PlacementBlock::RecoveryInProgress`, `RequestOutcome::Evidenced`, `RequestError::ReservedForCancellation`, `ProcessError::Restatement`, `Resolution::Restatement`); `ReconciliationCounters::resolved` now `[u64; 5]` | Instrument identity qualification, journal audit, new outcomes | Callers updated in this workspace |
| 11 | Execution identity store rebuilt in history order: which old identities remain remembered can differ from normal processing | Deterministic and bounded | An evicted identity can only turn a re-delivery into a reconciliation requirement, never into a double application |
| 12 | Peak memory attributable by dhat for some sizes only | dhat keeps one process-wide maximum | Upper bound reported (allocated bytes) |
| 13 | Text of decision 20 options A and B not available | Not in the repository | ADR 0008 wording to be confirmed by the owner |

Deviations from the brief: none intended. Not executed: hosted CI; the Lot 02B CRC throughput campaign (`docs/benchmarks/02b-crc32c/run.sh`; only the CRC baseline build and its tests were run, as in previous lots); the capture-encoding study workspace (untouched); a live Testnet run (out of scope). Benchmarks are WSL measurements, not bare metal.

## 16. Interview knowledge transfer

- **Verification versus restatement.** Verification asks "does my state equal the truth?" and can only block. Restatement asks "what state does the truth imply?" and must prove three things before replacing anything: the evidence is complete and well formed, it is current, and the result is internally consistent. Keeping them separate means a failed check can never silently change the books.
- **Reconstruct, don't overwrite.** Copying the venue's position and average price would hide which events were missing and import its conventions. Replaying qualified executions with the engine's own rules gives figures that are explainable line by line and reproducible in replay.
- **Consistency boundary.** In a single-writer system "current" is a count, not a time: the number of venue facts processed. Evidence stamped with that count is current only if the count has not moved; anything newer is processed normally and simply makes the candidate stale.
- **Prepare and commit with a candidate.** Building the new state on a copy and committing by one move makes atomicity structural: there is nothing to undo. The cost is a cold-path copy of the preallocated stores (about 1.5 ms for 5 MB here), and the copy must keep capacities, or the committed state allocates later.
- **Provenance is data, not trust.** A "trusted" flag invites bypass. Recording provenance and running every check whatever it says keeps the offline adapter honest; an authentication type nobody can construct makes the future gap explicit.
- **Inference must not exceed evidence.** An execution beyond the old quantity proves that more quantity was live; it does not prove the price or the answer. Keeping the amendment pending and the reservation conservative is cheaper than being wrong about a resting order's price.
- **Saturation audits.** Every bounded store needs a statement of what happens when it is full, and the safety path (cancellation) must not depend on the store that just filled. Here the request ledger could evict the very record a pending cancellation needed.
- **Mutation checks.** A surviving mutant is either a missing test or an equivalent mutant; R-M3 was equivalent because the candidate verification repeats the check, which R-M3b proves.

## 17. Acceptance checklist

- [x] Qualified history corrects accounting ordering divergence (scenario, regression tests, 153 model restatements equal to the independent venue-order reference).
- [x] Recovery is atomic and deterministic (candidate plus move; refusal leaves state unchanged; replay identical across multiple restatements).
- [x] Incomplete evidence cannot authorize recovery (declared counts, local subset, terminal totals, open orders; 264 model refusals).
- [x] Original journal entries remain intact (audit appended after the input; no rewrite; tampering detected).
- [x] Replay reproduces corrected accounting and restatement outcomes (audit verified by replay).
- [x] Newer financial events cannot be overwritten by stale evidence (`StaleEvidence`, `StaleRecovery`).
- [x] Exposure and deduplication guarantees intact (full scan after every input; reconstructed identities deduplicate delayed deliveries).
- [x] Unresolved obligations cannot be silently cleared (each resolution classified and audited; contradictions raise obligations).
- [x] Emergency cancellation limitations explicitly identified (section 9) and a defect fixed.
- [x] Amendment inference does not exceed available evidence (section 10).
- [x] Successful steady-state processing remains allocation-free, including after a restatement.
- [x] All applicable qualification checks pass on Windows and WSL; no dependency, no `unsafe`, capture format unchanged; previous reports and benchmarks preserved.
- [ ] Owner confirmation of ADR 0008's wording of decision 20, and approval of decisions 18 and 19 and of the items of section 15.3.
- [ ] Human approval of Lot 04 (with R1 and R2).

## 18. GO / NO-GO

**GO** for human approval: every final acceptance criterion of the Lot 04-R2 brief is met and evidenced on both platforms by regression tests, model-based qualification against an independent reference, mutation checks, allocation measurements and an unchanged hot path. Approval should cover the decisions of section 15.3, in particular decisions 18 and 19, which were not approved beforehand. **NO-GO** for exchange emission until Lot 07 and Lot 08 obligations are met (authenticated history, durable journal, emergency cancellation path). **NO-GO** for Lot 05 until approval.

## Qualification record

| Platform | fmt | check | clippy `-D warnings` | test | release build | CRC baseline build | allocation tests | oracle | scenario | capture | lockfile / golden |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| Windows 11 Home 10.0.26300, MSVC, Rust 1.91.1 | pass | pass | pass | 368 passed, 0 failed, 1 ignored | pass | 86 passed, 1 ignored | pass (`order_allocations`, `book_allocations`, `restatement_allocations`) | not run (no Python on the host) | golden output (fixture written on Windows) | covered by tests | unchanged |
| WSL 2 Ubuntu 22.04.5, Rust 1.91.1 | pass | pass | pass | 368 passed, 0 failed, 1 ignored | pass | 86 passed, 1 ignored | pass (same three) | `EQUAL: 72 vectors, 0 mismatches` | identical to the fixture | `QUALIFIED`, exit 0 | `262875ce…ab87`, `82957d3f…8347` |

The ignored test is the existing golden-capture regeneration helper. Dependency direction (`cargo tree -e normal`): `mm-domain` none, `mm-engine` → `mm-domain`. No `f32`, `f64`, `unsafe`, lock, Tokio or serde in `mm-domain` or `mm-engine` sources (the only atomic is the existing market-data generation gate).
