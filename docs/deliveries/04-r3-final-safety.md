# Lot 04-R3 delivery — Final Safety Hardening

**Verdict** GO for human approval of the completed Lot 04 (offline business subsystem: order and position management with Lots 04-R1, 04-R2 and 04-R3). NO-GO for venue-connected execution, which this build refuses by construction until Lots 07 and 08. Lot 05 has not started. The [Lot 04](04-order-position-management.md), [Lot 04-R1](04-r1-accounting-integrity.md) and [Lot 04-R2](04-r2-accounting-recovery.md) reports and their benchmark results are preserved unchanged.

## 1. Executive summary

| Item | Result |
| --- | --- |
| Defects | Seven reproduced on the unmodified Lot 04-R2 code before any production change (D1–D5c, D7; section 3), all corrected. One suspected weakness (D6, abandoning a recovery) was disproved. |
| Authorization | `ExecutionMode` (`Simulation`, `Venue`) in the configuration, venue-connected by default. `authorization()` separates permission from `AccountingStatus`. A venue-connected session refuses every placement, amendment and cancel-replace in this build; nothing (flag, constructor, test path) can grant it. |
| Evidence authority | `HistoryProvenance::SimulatedVenue` added. Internally validated evidence verifies and fails closed but never resolves an obligation, proves an absence or restates. Simulated-venue evidence is authoritative in simulation and inadmissible in a venue session. |
| Obligations | Resolution is per event and per unbacked reason, by evidence that covers it: included, proven invalid, superseded, non-financial, or kept (out of scope, unresolved). Reconciliation evidence carries its boundary and provenance. A reason-resolution matrix covers all 14 reasons. |
| Boundary | Recorded, evidence and current venue sequences must be equal; any venue fact invalidates the boundary; relabeled evidence is refused. Recovery identities and the venue sequence cannot wrap. |
| Memory | `RecoveryBudget` (default 262,144 executions, 65,536 fundings, 4,096 open orders, 32 MiB qualification, 16 MiB candidate, 64 MiB working) checked in O(1), with checked arithmetic, before any fingerprint, sort, clone or replay; journal records bounded in bytes. Oversized evidence of 300,000 and 1,000,000 executions refused with 0 allocations. |
| Tests | 414 passed, 0 failed, 1 ignored on Windows and Ubuntu WSL (Lot 04-R2: 368; 46 new). 24 mutants: 23 detected, 1 equivalent. Model qualification extended with adversarial probes. |
| Performance (WSL) | Hot path within run-to-run variation of Lot 04-R2 (section 15). Restatement 1.90 ms (1,000), 3.57 ms (10,000), 21.7 ms (100,000), 214 ms (1,000,000 with an explicit budget). Oversized refusal 33 ns at 300,000 and at 3,000,000 executions; authorization 8 ns; budget admission 12 ns. Zero steady-state allocations before and after restatement. |
| Unchanged | No dependency (`Cargo.lock` SHA-256 `262875ce…ab87`, 142 packages), no `unsafe`, no floating point, no lock; capture format and golden capture (`82957d3f…8347`) byte-identical; market data code untouched. |

## 2. Approved decisions and ADR mapping

Owner decisions 20 to 31 were approved before this lot. Owner decision numbers and ADR item numbers had diverged (Lot 04-R2 numbered its decisions 18 and 19 inside ADR 0007; the owner approved them as 21 and 22). They are reconciled by a register in [ADR 0009](../adr/0009-execution-authorization-and-evidence-authority.md#owner-decision-register): each owner decision is stated in exactly one place; ADR 0007 keeps its item numbers so existing references stay valid, and its status line points to the register.

| Owner decision | Where | Implementation |
| --- | --- | --- |
| 20 Restatement, option C | ADR 0008 (ADR 0007 item 20) | Lot 04-R2; hardened here |
| 21 Conservative amendment inference | ADR 0007 item 18 | Lot 04-R2; audited here (section 9) |
| 22 Request identifier reservation for cancellations | ADR 0007 item 19 | Lot 04-R2; audited here (section 10) |
| 23 Simulation versus venue authorization | ADR 0009 decision 1 | `ExecutionMode`, `authorization()` |
| 24 Evidence-based resolution of missing events | ADR 0009 decision 3 | `classify_authoritative`, `resolve_with_evidence` |
| 25 Strict recovery consistency boundary | ADR 0009 decision 4 | `admit_boundary`, `Input::is_venue_fact` |
| 26 Configurable recovery memory budget | ADR 0009 decision 5 | `RecoveryBudget`, journal memory limit |
| 27 Monotonic funding watermark | ADR 0009 decision 7 | rebuild maximum, candidate check |
| 28 Individual, evidence-based obligation resolution | ADR 0009 decision 3 | per-event and per-reason resolution |
| 29 Fail closed on contradictions | ADR 0009 decision 6 | refusal classes |
| 30 Lot 04-R2 API and journal changes | Lot 04-R2 report | preserved |
| 31 Provenance and authorization separation | ADR 0009 decisions 1 and 2 | evidence authority table |

ADR 0008's status records that ADR 0009 supersedes its decisions 2, 5 and 7 in detail. The architecture, roadmap, specification (sections 2, 5, 6, 7, 10–13), security, testing, glossary and ports documents are updated.

## 3. Confirmed defects and reproduction cases

Each case was first written as a test asserting the safe behavior and run against the unmodified Lot 04-R2 code (`crates/engine/tests/r3_reproduction.rs`, replaced after the corrections by the `dN_…` tests of `r3_final_safety.rs`). Raw output: [`docs/benchmarks/04-r3-final-safety/reproduction/`](../benchmarks/04-r3-final-safety/reproduction/).

| # | Defect (confirmed) | Reproduction on Lot 04-R2 | Severity | Correction |
| --- | --- | --- | --- | --- |
| D1 | Internally validated history reopened placement: after a restatement from unauthenticated evidence a new placement succeeded; nothing separated accounting status from permission to emit. | `Ok(Placed { … })` after the restatement | High (venue emission on unauthenticated evidence once Lot 08 wires emission) | `ExecutionMode` and `authorization()`; unauthoritative evidence never restates (`ProvenanceInsufficient`); venue mode always unavailable |
| D2 | A retained execution absent from an unauthenticated history was classified invalid and its obligation cleared. | `ForgottenOrder` obligation gone | High (a genuine execution silently erased) | Absence proves invalidity only for authoritative complete history at the current boundary |
| D3 | Evidence relabeled with the current venue sequence under the older recovery identity was accepted after an intervening fact. | `Ok(Restated)` | High (stale evidence accepted) | Three equal sequences; `BoundaryInvalidated`, `StaleEvidence` |
| D4 | No operational memory budget: a 300,000-execution history was fingerprinted, sorted, cloned and committed. | `Ok(Restated)` | Medium (unbounded cold-path memory; process abort under memory pressure) | `RecoveryBudget` admission in O(1) before any processing |
| D5a | A reconciliation history without provenance or boundary resolved a retained fill as invalid and cleared every unbacked obligation (`UnknownOrder`, `PositionDivergence`). | required set empty | High | Evidence carries `venue_sequence` and `provenance`; only authoritative evidence resolves, per event and per reason |
| D5b | A retained funding in another currency (outside a settlement-currency history) was resolved as invalid. | `CurrencyMismatch` gone | Medium | `OutOfScope`: kept |
| D5c | Order evidence of unknown provenance resolved non-financial retained events (an acknowledgement naming an order never issued, possibly a live foreign order). | `UnknownOrder` gone | Medium | Non-financial resolution requires authoritative evidence |
| D7 | An unbacked obligation count (`u32`) overflowed at `u32::MAX`: a panic in debug builds, a wrap to zero in release builds that silently cleared the obligation (for example `PositionDivergence` after 2³² mismatching observations). | debug: `attempt to add with overflow`; release: obligation cleared | Medium (unlikely volume, silent unblock) | Saturating counts and counters |
| D6 | Not a defect: `AbandonRecovery` never reopened placement while an obligation or derived block remained. | test passed on Lot 04-R2 | — | Kept as a regression test |

Adjacent risks examined and not confirmed as defects are in section 12.

## 4. Authorization architecture

```text
TradingConfig { mode: Simulation | Venue (default), recovery: RecoveryBudget, … }   ← journal header; no input changes it
                       │
Place / Amend / CancelReplace ──▶ authorization()
     1. placement_block()  (obligations ▸ recovery ▸ attribution ▸ uncertainty ▸ missing executions)
          └─ Some(block) ──▶ ProcessError::PlacementBlocked(block)
     2. mode
          ├─ Simulation ──▶ Ok(Simulation)      (orders reach the simulated venue only)
          └─ Venue      ──▶ ProcessError::VenueExecutionUnavailable   (always, in this build)
Cancel ──▶ never authorized: always processed (risk-reducing)

AccountingStatus { Provisional | Reconciled | Restated } + accounting_provenance()  ── informs, grants nothing
```

| Provenance | Simulation | Venue | What it may do when authoritative |
| --- | --- | --- | --- |
| `InternallyValidated` | unauthoritative | unauthoritative | — (verify and fail closed; dry run) |
| `SimulatedVenue` | authoritative | inadmissible | resolve covered obligations; restate |
| `ExternallyAuthenticated(VenueAttestation)` | authoritative | authoritative | same (not constructible in Lot 04) |

Venue authorization requires, from Lot 08 and Lot 07: authenticated history (`VenueAttestation` obtained by verification of the venue's data, never by a flag), established completeness and an authoritative execution ordering key with continuity proof, a qualified consistency boundary, resolved financial obligations, a durable journal with acknowledged write-ahead, and Lot 07 risk approval. None exists here, so `Venue` is unavailable whatever the status: there is no public constructor, trusted boolean, test-only path or placeholder credential. `compile_fail` doctests prove that the attestation cannot be constructed and the mode cannot be assigned outside the crate. The domain (`mm-domain`) is untouched and independent of Hyperliquid, networking and runtime.

## 5. Evidence and obligation resolution matrix

Resolution paths, audited (code: `reconciliation.rs::resolve_with_evidence`, `restatement.rs::classify_authoritative`, `trading.rs::reconcile`, `retry`):

| Path | Before (Lot 04-R2) | Now |
| --- | --- | --- |
| `Retry` | per event: applied or already applied | unchanged |
| `Reconcile` without history | every non-financial retained event, any evidence | authoritative evidence only; non-financial `NonFinancial`, financial kept `Unresolved`; no unbacked obligation |
| `Reconcile` with history | every retained event and every unbacked obligation (`resolve_by_history`), any evidence, no boundary | current boundary required; authoritative evidence only; per event (`Included`, `Invalid`, `Superseded`, `NonFinancial`, `OutOfScope` kept); covered unbacked reasons only |
| `Restate` | everything (`resolve_by_restatement`) | authoritative evidence only (else refused); same per-event classification; covered unbacked reasons only; a commit may leave obligations |
| Unauthoritative evidence | treated like any other | verifies and fails closed; resolves nothing |

Evidence categories (brief section 6): *included and verified* = `Included`; *proven invalid* = `Invalid` (authoritative, complete, current boundary, scope covers the identity); *authoritatively superseded* = `Superseded`; *non-financial and independently resolved* = `NonFinancial` (authoritative complete open-order evidence); *unresolved* = `Unresolved` (kept); *contradictory* = a locally applied fact differing from authoritative evidence refuses the restatement (`Contradiction`, `AccountingDivergence` raised), while a retained copy differing from authoritative history is `Invalid`.

Simulation sufficiency: the simulated venue's own ledger, complete since the session started flat, in its execution order, collected at the current boundary (the model simulations build it from their venue truth).

The complete **reason-resolution matrix** (14 reasons, raised by, retry, snapshot, history, what history keeps, what remains blocked) is section 10 of the [specification](../specs/04-order-position-management.md#10-reconciliation). Lost events (`StorageSaturation` and the lost event's reason), position and accounting divergences are unbacked and resolved only by authoritative complete history at the current boundary; a lost event in another currency keeps its `CurrencyMismatch` and one `StorageSaturation`. Historical counters are never reset; the restatement audit records counts by justification, the reasons resolved and the reasons remaining.

## 6. Recovery consistency boundary

| Question | Answer |
| --- | --- |
| Equality required | Open recovery identity = evidence recovery; recorded sequence (`BeginRecovery`) = evidence sequence = current `venue_sequence`. Checked in that order: `StaleRecovery`, `BoundaryInvalidated` (a fact intervened: re-arm), `StaleEvidence` (older or relabeled). |
| Inputs advancing the sequence (`Input::is_venue_fact`) | Every `Execution` event (acknowledgements, rejections, timeouts, fills, reports, cancel and amend answers), `Funding`, `PositionObservation`, `Retry`: everything that can change financial or authoritative lifecycle facts, whatever its outcome. |
| Inputs that do not | `Place`, `Amend`, `CancelReplace` (blocked during a recovery), `Cancel` (records a pending request the candidate preserves; compatible with reconstruction, tested), `Reconcile`, `BeginRecovery`, `AbandonRecovery`, `Restate` (a refusal changes no fact). |
| Relabeling | Refused: a relabeled sequence differs from the recorded one, and an intervening fact makes the recorded one differ from the current one. |
| Re-arming | `BeginRecovery` while open issues a new identity at the current sequence; evidence of the old one is `StaleRecovery`. |
| Pending cancellations | Survive the restatement with their request state; the ledger is untouched; their answers correlate afterwards (tested). |
| Exhaustion | Recovery identities: `BeginRecovery` refused (`SequenceExhausted`), the open recovery stays. Venue sequence: saturates and latches; every boundary refused afterwards. Both need 2⁶⁴ inputs; white-box unit tests. |
| Authenticity | A local count proves that the engine processed nothing in between; it never proves that the external history is authentic. |

Lot 08 synchronization and bounded buffering contract: specification section 12.1.

## 7. Recovery memory budget and formulas

Limits (configuration, journal header, nonzero, validated at construction) and the byte model are in specification section 12.8. Formulas (x86-64 sizes, printed by the tests):

- restatement evidence = 160 + 96·E + 32·F + 80·O; qualification = 112·h + 160·C; candidate = H + 1,936; working = evidence + qualification + candidate + 496;
- reconciliation evidence = 80·E + 32·F + 80·O; verification = 96·h + 16·f.

E, F, O are allocated slots (capacity, not length: a 100,000-slot empty list is refused, tested), h and f the larger of list length and declared count, C the order capacity, H the preallocated heap (5,046,272 bytes by default). Every operation is checked (`BudgetError::Overflow`, tested with `u64` extremes).

Default justification: 262,144 executions fit 25 MiB of evidence and 28.6 MiB of qualification buffers plus the 4.8 MiB candidate inside 64 MiB; 65,536 hourly settlements cover more than seven years; 4,096 open orders equal the order capacity (more cannot be retained). At the defaults a maximal recovery needs about 62.7 MB of working memory on top of the 5 MB live state. A larger session must rotate or configure a larger budget explicitly (the benchmark does so for 1,000,000 executions).

| Accounted | How |
| --- | --- |
| Existing live state | not in the working figure (persistent, 5,046,272 bytes); reported separately |
| Capacity-preserving candidate clone | H + inline `TradingState` |
| Execution identity sorting, per-order aggregation, temporary indexes | 112 bytes per execution (restatement), 96 (+16 per funding) for verification; per-order plan and pinned list 160 bytes per order slot |
| Evidence storage, journal-owned evidence | by allocated capacity; the journal checks its own byte limit before appending (default 256 MiB), refusing without journaling or processing |
| Audit records | 496 bytes per journaled audit |
| Allocator and container overhead | not modeled (headers, fragmentation, retention): the model is logical, not RSS |

Measured (dhat, release, both platforms identical): restatements of 1,000 / 10,000 / 100,000 executions allocate 5,160,208 / 6,168,208 / 16,248,208 bytes, 0.887 / 0.904 / 0.961 of the modeled qualification and candidate bytes; dry-run qualification 112,000 / 1,120,000 / 11,200,000 bytes (model 767,360 / 1,775,360 / 11,855,360, the per-order-slot term being an upper bound); peak above the live heap 5,080,208 (1,000) and 5,368,208 (10,000) bytes; for 100,000 dhat attributes the qualification peak (11,200,000), the restatement peak being bounded by its 16,248,208 allocated bytes.

Admission order and cost: boundary, budget and authority checks read lengths and capacities only; a refusal there allocates nothing and does not fingerprint (`evidence_digest: None`). The submission path never clones evidence (`JournaledState::submit` moves it into the journal; the engine takes it by reference). Fallible allocation is not used for the decision: a refusal that depended on available memory would make replay diverge; an allocator failure within the budget aborts like any other allocation (no recoverability is claimed). The Lot 08 adapter must check declared counts against the budget before building lists.

## 8. Funding and deduplication guarantees

| Situation | Guarantee | Evidence |
| --- | --- | --- |
| Successful restatement | watermark = max(previous, rebuilt), verified on the candidate | `the_watermark_survives_a_rebuild_that_would_lower_it` (out-of-order delivery 5 then 3) |
| Failed restatement | live state untouched | `the_funding_watermark_is_monotonic_across_recovery_refusal_and_replay` |
| Repeated recovery | never below | same |
| Identity eviction | watermark = highest evicted, never decreases | Lot 04 tests |
| Journal replay | identical watermark and state | same |
| Historical funding below the watermark | recovered by an authoritative restatement exactly once; a later delivery refused as unverifiable, never applied again | `historical_funding_below_the_watermark_is_recovered_exactly_once` |
| Unknown historical identity | never a duplicate: `Unverifiable` (retained) | same |
| Missing or conflicting remembered identity | contradiction (`LocalFundingMissing`, `FundingAmount`), never overwritten | `missing_and_conflicting_funding_identities_are_contradictions` |
| Retained funding absent from unauthenticated history | stays unresolved | `a_retained_funding_absent_from_unauthenticated_history_stays_unresolved` |

The watermark is a deduplication horizon, not proof that every earlier settlement was received. Lot 08 must establish that venue funding identifiers increase with the settled interval and are unique per account and instrument (the ordering the watermark relies on).

## 9. Amendment inference audit

The Lot 04-R2 correction is preserved (no code change). Executions beyond the confirmed quantity establish only that the amended quantity was in force; never the amended price or the request outcome.

| Case | Behavior | Test |
| --- | --- | --- |
| Partial fills within the old quantity | nothing adopted; reservation `max(old, new) − filled` | `amendment_inference_never_exceeds_the_evidence` |
| Fills beyond the confirmed quantity | quantity proven in force, amendment stays pending (`Sent`/`Uncertain`), uncertainty keeps blocking | `executions_beyond_the_confirmed_quantity_do_not_confirm_an_uncertain_amendment` |
| Terminal fill at the amended quantity | quantity adopted, price not; outcome `Evidenced` | `a_terminal_fill_at_the_amended_quantity_records_evidence_not_acceptance` |
| Delayed acceptance | applies price and quantity | `amendment_inference_never_exceeds_the_evidence` |
| Delayed rejection | confirmed parameters kept; a rejection contradicting executions beyond them is quarantined | same; `a_rejection_contradicting_…` |
| Contradictory responses | a rejection after `Evidenced` is `RequestMismatch`; opposite answers contradict | `a_terminal_fill_…` |
| Quantity decrease | acceptance contradicted by executions beyond the new quantity | `a_report_beyond_the_confirmed_quantity_keeps_the_amendment_pending` |
| Cancellation during an amendment | confirmation ends the order; amendment `Moot`; a later answer stale | `amendment_inference_never_exceeds_the_evidence` |
| Ledger eviction | an answer to a still-pending amendment correlates through the order | `an_amendment_answer_after_ledger_eviction_still_correlates_while_pending` |
| Restatement and amended orders | pending amendment: `PendingAmendment` (inconclusive); accepted earlier: restated with the amended fields; terminal `Evidenced`: tombstone total verified | `uncertain_outcomes_and_pending_amendments_…`, `amendment_inference_never_exceeds_the_evidence` |

No Hyperliquid amendment semantics are assumed. Evidence required from Lot 08: an authoritative order report carrying the limit price and total quantity in force; the venue's amendment semantics (in-place modify with one cumulative quantity, or cancel-and-new with a new order identifier and separate cumulative quantities, in which case the adapter models it as cancel-replace); the request correlation of every amendment answer.

## 10. Cancellation availability matrix

| Condition | Cancellation request | Answer | Evidence |
| --- | --- | --- | --- |
| Order capacity saturated | accepted | applied | `cancellation_stays_available_under_every_saturation` (R2) |
| Execution identities saturated | accepted | applied (missing executions stay reserved) | same |
| Funding identities saturated | accepted (cancellation never reads the funding ring) | applied | `cancellation_stays_available_with_a_saturated_funding_ledger` |
| Unresolved store saturated, event lost | accepted | applied | R2 test |
| Tombstone ring saturated | accepted | applied | R2 test |
| Request ledger saturated | accepted (oldest record evicted) | correlated through the order's pending identity | R2 test; amendment variant in R3 |
| Recovery in progress | accepted, boundary unchanged, survives the commit | applied | `pending_cancellations_and_request_records_survive_restatement` |
| Failed restatement (contradiction) | accepted | applied | `cancellation_stays_available_under_recovery_refusals_and_divergence` |
| Budget refusal | accepted | applied | same |
| Accounting divergence | accepted | applied | same |
| Missing provenance (unauthoritative evidence refused) | accepted | applied | same |
| Venue-connected mode | not subject to authorization (refused only for an unknown order) | — | `cancellation_needs_no_authorization_in_a_venue_session` |
| Request identifiers near exhaustion | last `order_capacity` identifiers reserved | applied | `request_identities_near_exhaustion_are_kept_for_cancellations` |
| Request identifiers exhausted | not representable (`IdsExhausted`) | an authoritative `CancelConfirmed`/`OrderReport` without request identity still ends the order | same |
| Journal memory limit reached | accepted (owns no heap bytes) | applied | `journal_admission_checks_record_memory_before_appending_or_processing` |
| Journal full (records) | **refused** (`JournalError::Full`): write-ahead is never bypassed | — | `journal_saturation_refuses_every_input_including_cancellations` |

Journal saturation is a separate failure condition: ordinary cancellation cannot proceed safely without its write-ahead record. Emergency cancellation contract required from Lots 07 and 08 (specification section 12.7): an independent venue-side path (cancel by order identifier, or a scheduled cancel armed while healthy) that does not depend on ordinary placement capacity, request identities or journal admission; its effect is learned only from authoritative facts without a request identity, which the engine processes under every block; Lot 08 reserves durable journal capacity for cancellations and venue facts and rotates the session before identifier exhaustion. No live venue cancellation is implemented.

## 11. Journal and replay guarantees

| Guarantee | How |
| --- | --- |
| Recovery boundaries, budget decisions, authorization policy | derived from the journaled configuration (mode, budget) and ordered inputs only; never from available RAM |
| Successful and refused restatements, audits | `Restate` journaled write-ahead, `RestatementAudit` after it; replay regenerates and compares (digest `None` when refused at admission, footprint recorded when admitted) |
| Accounting status, provenance, placement blocks, obligations, watermarks, reservations | reconstructed exactly (state equality after replay) |
| Admission before mutation | `submit` checks records and owned bytes before appending or processing; refused inputs are neither journaled nor processed |
| Journal memory | owned heap bytes tracked by allocated capacity, bounded (default 256 MiB); fixed record array reported separately |
| Original records | never rewritten or removed |

Test: `replay_reproduces_every_recovery_decision_and_refusal` (unauthoritative and authoritative failed reconciliations, refusals of every admission class, a contradiction, two commits, a verification; seven audits; counters by class; identical state, outcomes, authorization and audits after replay). The journal stays in memory; durability and crash recovery are Lot 08.

## 12. Adjacent invariant audit

| Area | Finding |
| --- | --- |
| Sentinels and reserved values | Index vacancy `u32::MAX` unreachable (capacities ≤ 2²⁴); `RequestId` vacancy `u64::MAX` is a placeholder never compared; client identifier 0 never issued. No defect. |
| Identifier exhaustion and wrapping | Client order and request identifiers refuse (Lot 04). New: retained-event identities refuse the last value; recovery identities and the venue sequence cannot wrap (section 6); obligation counts and counters saturate (D7). Remaining `u64` diagnostic counters in the order and position managers (placements, releases, fills applied) need 2⁶⁴ events; not reachable, unchanged. |
| Integer conversions | `as u32` conversions bounded by capacities ≤ 2²⁴ or checked (`HistoryTooLarge`); budget arithmetic checked. No defect. |
| Fixed-index insertion and deletion, generational slot reuse | Unchanged (backward-shift deletion, retirement at `u32::MAX`); covered by Lot 04 tests and the model. |
| Duplicate execution handling, forgotten orders | Unchanged; a retained duplicate copy differing by fee only is now proven invalid by authoritative history (new test). Evicted applied identities are verified only in aggregate (counts, tombstone totals): a residual limit, settled by authoritative evidence. |
| Request correlation | Unchanged; amendment answers after ledger eviction tested. |
| Capacity-preserving cloning | Candidate footprint check kept; heap bytes equal after restatement (tested). |
| Exposure conservation | Full-scan check after every harness input; candidate reservation scan. |
| Prepare and commit atomicity | Admission and qualification pure; refusals change only counters, audit and justified obligations (tested by state comparison). |
| Obligation lifecycles | Wholesale clearing removed (D2, D5a–c). |
| Recovery abandonment | No defect (D6). |
| Authorization transitions | Mode immutable; status changes never change authorization (tested). |
| Journal admission and replay | Byte limit added; refused admissions not journaled. |
| Resource refusals | `Capacity(ExecutionIdentities)` was classified a contradiction in Lot 04-R2 and raised `AccountingDivergence`; it says nothing about local facts and is now `ResourceExhaustion` (the recovery stays open, placement stays blocked). |

Potential risks (not defects): `SimulatedVenue` is a configuration-level scope that any caller in a simulation can claim (no external effect is possible in simulation, and it is inadmissible in a venue session); the in-memory journal refuses cancellations when full (documented contract); `Input` grew from 112 to 128 bytes.

## 13. Regression and model-based tests

New: `crates/engine/tests/r3_final_safety.rs` (40 tests), unit tests in `reconciliation.rs` (2) and `trading/restatement.rs` (2), two `compile_fail` doctests; `crates/app/tests/restatement_allocations.rs` extended (oversized refusals, budget model). Total 414 passed, 0 failed, 1 ignored (Lot 04-R2: 368).

| Required case (brief section 15) | Test |
| --- | --- |
| Simulation recovery with sufficient evidence | `simulation_recovery_with_simulated_venue_evidence_authorizes_simulated_placement` |
| Venue recovery with internally validated evidence | `venue_connected_execution_is_unavailable_whatever_the_evidence`, `d1_…` |
| Reconciliation attempting venue authorization | `ordinary_reconciliation_never_authorizes_venue_execution` |
| Status changes without authorization changes | `accounting_status_changes_without_authorization_changes` |
| Abandonment with unresolved obligations | `d6_abandoning_a_recovery_keeps_every_obligation` |
| No constructible authentication bypass | `compile_fail` doctests; `the_venue_attestation_cannot_be_constructed_and_the_mode_cannot_change` |
| Retained fill / funding absent from unauthenticated history | `d2_…`, `a_retained_funding_absent_from_unauthenticated_history_stays_unresolved` |
| Matching history resolving; conflicting payloads | `matching_and_conflicting_histories_resolve_retained_events_with_their_justification`, `a_retained_fill_differing_only_by_its_fee_is_proven_invalid` |
| Unrelated obligations surviving reconstruction | `d5b_…`, `a_lost_event_in_another_currency_keeps_its_obligations` |
| Lost events without completeness evidence | `snapshot_evidence_keeps_financial_events_and_lost_events_need_a_complete_history` |
| All three sequences; stale identity; intervening facts; relabeling; re-arming | `matching_recovery_identity_and_all_three_sequences_commit`, `d3_…`, `every_venue_fact_invalidates_the_boundary_and_commands_do_not`, `evidence_labeled_with_another_sequence_than_the_boundary_is_stale`, R2 `stale_candidates_are_rejected` |
| Pending cancellations surviving | `pending_cancellations_and_request_records_survive_restatement` |
| Identifier and sequence exhaustion | unit tests `recovery_identities_never_wrap`, `the_venue_sequence_never_wraps`, `unresolved_identities_never_wrap`; R2 request reserve test |
| Exactly at limits; one beyond each; combined; overflow | `evidence_exactly_at_every_limit_is_admitted`, `one_entry_or_byte_beyond_each_limit_is_refused_without_effect`, `budget_arithmetic_overflow_is_a_refusal_never_a_wrap`, `the_budget_counts_allocated_capacity_not_length`, `a_declared_count_beyond_the_budget_is_refused_before_the_lists_are_read`, `reconciliation_histories_are_bounded_by_the_same_budget` |
| Oversized refused before processing | `d4_…` (digest and footprint absent), `restatement_allocations` (0 allocations) |
| Journal admission under memory budget | `journal_admission_checks_record_memory_before_appending_or_processing` |
| Failed recovery preserving state; capacities preserved | state comparisons in every refusal test; `evidence_exactly_at_every_limit_is_admitted`; allocation tests |
| Watermark; funding below it; repeated restatement; missing and conflicting identities | section 8 tests; R2 `repeated_restatement_is_financially_idempotent` |
| Exposure conservation | harness full scan after every input |
| Deterministic replay across recovery and refusals | `replay_reproduces_every_recovery_decision_and_refusal` |

Model-based qualification (`order_position_model.rs`, independent `i128` WAC reference): the model is configured as a simulation and its venue truth is submitted as simulated-venue evidence stamped with the current boundary. New adversarial probes: before every authoritative reconciliation, the same truth submitted as internally validated evidence must never lower any obligation count; every fault recovery also submits the complete truth as internally validated evidence and a relabeled candidate after an intervening fact, both refused without effect.

| Run (both platforms identical) | Lot 04-R2 | Lot 04-R3 |
| --- | --- | --- |
| Consistent, 24 seeds | 30,474 records; 4 verified, 20 restated to the reference; 26 foreign answers | 30,498 records (one unauthoritative probe per final reconciliation); same verification and restatement counts |
| Faults, 16 seeds | 6,200 refusals; 133 restatements equal to the reference; 264 insufficient or stale restatements refused | 6,597 refusals; 133 restatements equal to the reference; 528 insufficient, stale, unauthoritative or relabeled restatements refused without effect |

**Existing assertions changed** (corrections of encoded behavior, none weakened):

| Test | Change | Why |
| --- | --- | --- |
| R1, R2, lifecycle, model, scenario, benches, allocation tests: evidence builders | provenance `InternallyValidated` → `SimulatedVenue`; reconciliation evidence stamped with the current venue sequence; configurations set `ExecutionMode::Simulation` | The evidence represented the (simulated) venue's truth; with internally validated evidence they relied on defects D1, D2 and D5. Every original assertion still holds. |
| `r2_restatement::stale_candidates_are_rejected` | class `Inconclusive` → `Stale` | New class required by the brief (section 12) |
| `r2_restatement::events_after_the_boundary_…` | `StaleEvidence` → `BoundaryInvalidated` | The intervening fact now invalidates the boundary itself (same refusal, more precise reason) |
| `r2_restatement::identity_currency_opening_…` | recorded provenance `SimulatedVenue` | follows the builder |
| Golden scenario output | step 11 shows the refused unauthoritative attempt (the commit becomes attempt 2); new step 12; replay is step 13 (38 records) | New checks; steps 1–10 byte-identical |

## 14. Mutation testing

Each mutant applied by script to a pristine copy, the engine test suite run, the file restored (raw: [`mutation/`](../benchmarks/04-r3-final-safety/mutation/)).

| # | Mutation | Result |
| --- | --- | --- |
| R3-M1 | boundary not invalidated by an intervening fact | detected |
| R3-M2 | evidence sequence not compared with the recorded one | survived the first run (test gap: evidence relabeled with another sequence but otherwise consistent); new test `evidence_labeled_with_another_sequence_than_the_boundary_is_stale`; detected |
| R3-M3 | internally validated evidence authoritative | detected |
| R3-M4 | simulated-venue evidence admitted in a venue session | detected |
| R3-M5 | venue mode authorizes placement | detected |
| R3-M6 | out-of-scope funding classified invalid | detected |
| R3-M7 | fee ignored when classifying a retained fill | detected (test added before the campaign) |
| R3-M8 | lost foreign-currency events resolved | detected |
| R3-M9 | restatement budget not enforced | detected |
| R3-M10 | reconciliation staleness not checked | detected |
| R3-M11 | reconciliation resolves with unauthoritative evidence | detected |
| R3-M12 | snapshot resolves financial events | detected |
| R3-M13 | unbacked count wraps | detected |
| R3-M14 | retained-event identities wrap | detected |
| R3-M15 | venue sequence exhaustion not latched | detected |
| R3-M16 | recovery identities wrap | detected |
| R3-M17 | retries do not advance the venue sequence | detected (rerun: the first pattern did not match after formatting) |
| R3-M18 | journal memory limit not enforced | detected |
| R3-M19 | budget counts length instead of capacity | detected |
| R3-M20 | restatement may lower the funding watermark | detected |
| R3-M21 | candidate watermark verification removed | survived: equivalent mutant; the rebuild already takes the maximum (R3-M20 proves it is tested); kept as defense in depth |
| R3-M22 | placement not authorized | detected |
| R3-M23 | contradictions no longer fail closed | detected |
| R3-M24 | resource exhaustion classified as contradiction | detected |

## 15. Performance and memory qualification

Machine and method as Lots 04 to 04-R2: Intel Core i9-12950HX, **WSL 2** Ubuntu 22.04.5, Rust 1.91.1, logical CPU 2 pinned, five independent processes, 100,000 operations per row. Raw: [`docs/benchmarks/04-r3-final-safety/results/`](../benchmarks/04-r3-final-safety/results/) (median comparison `comparison.md`, minimum comparison `comparison-min.md`, restatement and probes `restatement.md`).

**Campaigns.** A first complete campaign (started at a 1-minute load of 0.85 just after the qualification builds, while the IDE was re-checking edited sources) showed coefficients of variation of 30–60 % and moved rows whose code did not change (`position_flip` +35 %, `timer` +36 %); it is preserved in `results-noisy-run/` and not used, as in Lot 04-R2. The comparable campaign started 2026-12-03 09:26 UTC at load 0.85 (0.94 after), with no other activity from this session. Its coefficients of variation are still higher than Lot 04-R2's on several rows (up to 56 %: some processes ran slower than others), so the minimum of the five run means is reported next to the median.

**Existing processing** (ns per operation, Lot 04-R2 → Lot 04-R3):

| Operation (sequential identifiers) | Median of run means, by occupancy low / half / ninety / near_full | Minimum of run means, same order |
| --- | --- | --- |
| Partial fill | 176.3→182.5, 198.0→175.3, 206.9→206.0, 213.6→216.0 | 167.0→171.3, 180.8→167.7, 183.2→190.7, 184.2→194.2 |
| Complete fill | 304.3→337.3, 315.8→327.7, 378.9→375.9, 368.0→402.8 | 272.3→285.6, 288.7→306.1, 328.8→343.8, 344.2→339.8 |
| Duplicate fill | 13.0→15.5, 13.0→15.8, 15.1→14.8, 15.2→14.3 | 12.2→12.3, 12.6→13.4, 12.4→12.9, 12.7→13.5 |
| Amendment | 166.2→166.3, 186.6→176.9, 181.1→207.3, 195.6→197.7 | 155.4→161.7, 156.1→172.9, 175.5→191.9, 176.1→183.0 |
| Cancellation | 291.2→316.7, 305.4→330.0, 369.7→359.8, 364.9→366.0 | 249.4→284.1, 302.7→311.6, 309.4→353.3, 346.7→350.5 |
| Registration | 37.1→41.8, 40.6→50.9, 54.2→58.3, 54.3→55.8 | 30.4→33.0, 35.9→46.7, 49.6→52.5, 50.7→51.2 |
| Request correlation (duplicate answer) | 34.0→33.5, 39.8→40.1, 49.1→50.8, 48.8→56.0 | — (see `comparison-min.md`) |
| Exposure query | 1.26→1.35, 1.35→1.28, 1.34→1.32, 1.24→1.35 | — |
| Unchanged code (controls): `position_flip`, `position_increase`, `timer` | 18.6→22.3, 14.8→16.5, 0.25→0.31 | 17.6→20.1, 14.0→13.4, 0.23→0.23 |

Percentiles (p50, p95, p99, p99.9) per row are in `summary.md` and `comparison.md`; for example near_full p99 complete fill 611 → 661 ns, cancellation 585 → 676 ns, p99.9 1,665 and 1,233 ns. Reading: the order and position rows move between −16 % and +25 % by medians and between −7 % and +14 % by minima, the same band as unchanged control code (+14 % to +24 %); `registration` at half occupancy (+30 % by minimum) is the only row above it and is +1 % to +9 % at the other occupancies. Lot 04-R3 adds to these paths an O(1) mode comparison on placements, amendments and cancel-replace, a checked increment of the venue sequence, saturating counters, and 16 more bytes in `Input` (128 bytes). **No regression is measurable beyond run-to-run variation on this machine; with these coefficients of variation a systematic change below about 10 % cannot be excluded either.** Bare-metal confirmation belongs to Lot 11.

**Cold path** (five independent processes per size; median of run medians):

| Executions | Budget | Qualification (dry run) | Restatement | ns per execution | Lot 04-R2 restatement |
| ---: | --- | ---: | ---: | ---: | ---: |
| 1,000 | default | 0.136 ms | 1.90 ms | 1,902 | 1.93 ms |
| 10,000 | default | 1.18 ms | 3.57 ms | 357 | 3.54 ms |
| 100,000 | default | 8.26 ms | 21.7 ms | 217 | 20.6 ms |
| 1,000,000 | explicit (default refuses) | 73.9 ms | 214 ms | 214 | 217 ms |

**Constant-cost recovery operations** (per-call means of batches of 1,000; median over 20 processes):

| Operation | p50 | p95 | p99 | p99.9 |
| --- | ---: | ---: | ---: | ---: |
| Oversized refusal, 300,000 executions | 32 ns | 36 ns | 44 ns | 60 ns |
| Oversized refusal, 3,000,000 executions | 33 ns | 37 ns | 45 ns | 86 ns |
| Budget admission (`RecoveryBudget::admit`) | 12 ns | 14 ns | 20 ns | 64 ns |
| Authorization (`authorization()`) | 8 ns | 8 ns | 12 ns | 33 ns |
| Recovery boundary (`BeginRecovery`) | 3 ns | 4 ns | 4 ns | 13 ns |

The refusal of oversized evidence costs the same at 300,000 and 3,000,000 executions (no proportional processing) and allocates nothing (dhat).

**Memory** (dhat, release, identical on both platforms):

| Item | Value |
| --- | --- |
| Persistent preallocated memory | 5,046,272 bytes, unchanged |
| Inline sizes | `TradingState` 1,776 → 1,936 bytes; `Input` 112 → 128 bytes; `Order` 128, `Outcome` 64, `Fill` 112 unchanged |
| Steady state | 249,972 inputs, 0 blocks, 0 bytes; after a restatement of 1,000 / 10,000 / 100,000 executions: 10,001 inputs, 0 blocks, 0 bytes each |
| Refusals before processing | stale 0 blocks; oversized 300,000 and 1,000,000 executions 0 blocks, 0 bytes |
| Temporary memory | qualification 112,000 / 1,120,000 / 11,200,000 bytes; restatement 5,160,208 / 6,168,208 / 16,248,208 bytes (0.887 / 0.904 / 0.961 of the budget model) |
| Peak above the live heap | 5,080,208 (1,000), 5,368,208 (10,000) bytes; 100,000: bounded by 16,248,208 allocated bytes |
| Peak recovery memory (model, defaults, maximal evidence) | about 62.7 MB working memory on top of the 5 MB live state |


## 16. Exact reproducible manual testing instructions

From a clean checkout, Windows (MSVC) or Linux, Rust 1.91.1 from `rust-toolchain.toml`:

| Step | Command | Expected |
| --- | --- | --- |
| 1 | `cargo fmt --all -- --check`; `cargo check --workspace --all-targets --locked`; `cargo clippy --workspace --all-targets --locked -- -D warnings`; `cargo test --workspace --locked`; `cargo build --workspace --release --locked` | all exit 0; 414 passed, 1 ignored |
| 2 | `cargo test -p mm-engine --locked --test r3_final_safety` | 40 passed |
| 3 | `cargo test -p mm-engine --locked --lib` | 14 passed (including the exhaustion tests) |
| 4 | `cargo test -p mm-engine --locked --doc` | 2 passed (`compile_fail`) |
| 5 | `cargo test -p mm-engine --locked --test order_position_model -- --nocapture` | the two lines of section 17 |
| 6 | `cargo run --locked -p mm-app -- --order-scenario` | 13 steps, every check `ok`, `journal records: 38; replay: IDENTICAL`, `result: PASSED`; identical to `crates/app/tests/fixtures/order-scenario.txt` |
| 7 | `cargo test -p mm-app --release --locked --test order_allocations -- --nocapture` | `steady state: 249972 inputs … 0 blocks, 0 bytes` |
| 8 | `cargo test -p mm-app --release --locked --test restatement_allocations -- --nocapture` | stale refusal 0 blocks; three `after restatement … 0 blocks, 0 bytes`; three `model n=…` lines with a ratio below 1; two `oversized evidence … 0 blocks, 0 bytes` |
| 9 | `cargo test -p mm-app --locked --features crc32c-bytewise-baseline` | 86 passed, 1 ignored |
| 10 | `cargo run --locked -p mm-app -- --verify-capture crates/app/tests/fixtures/golden-v2.mmcap` | `QUALIFIED …`, exit 0 |
| 11 | `python3 tools/accounting_oracle.py verify crates/domain/tests/fixtures/accounting-vectors.txt` (Linux or WSL) | `EQUAL: 72 vectors, 0 mismatches` |
| 12 | `cargo tree -p mm-engine -e normal --locked`; `sha256sum Cargo.lock` | `mm-engine` → `mm-domain` only; `262875ce…ab87` |
| 13 | `cargo bench -p mm-engine --bench restatement` | `restatement` rows for 1,000, 10,000 and 100,000 executions (`budget,default`), then `probe` rows for oversized refusal at 300,000 and 3,000,000, budget admission, authorization and recovery boundary |
| 14 | `docs/benchmarks/04-r3-final-safety/run.sh` (Linux or WSL, idle) | `results/` rewritten, including `comparison.md` and `restatement.md` |
| 15 | Mutation (optional): copy the listed sources to a pristine directory, then `docs/benchmarks/04-r3-final-safety/mutation/mutate.sh <repo> <dir>` with `mutants.txt` in `<dir>` | every mutant `DETECTED` except R3-M21 (equivalent) |

## 17. Expected outputs

Model tests (step 5):

```text
30498 records; 4 seeds verified against venue order, 20 fail-closed on input order then restated (20 restatements equal to the venue-order reference); 26 foreign answers checked
6597 refusals, 153 verified reconciliations, 133 fail-closed, 133 restatements equal to the venue-order reference, 528 insufficient or stale restatements refused without effect
```

Scenario (step 6): steps 1–10 are byte-identical to Lot 04-R2. Step 11 and the new steps:

```text
     restate from an internally validated copy: refused: restatement refused (inconclusive): ProvenanceInsufficient
     ok   evidence without authority never replaces accounting
     restate from the qualified history (4 executions in venue order, 1 funding): Restated { ordinal: 2, accounting_changed: true }
     realized 1.2 -> 1.5; entry_cost 241.4 -> 241.1; status Restated
     ...
[12] execution authorization and recovery budget (Lot 04-R3)
     simulation session: Ok(Simulation)
     ok   simulated-venue evidence restored simulated placement only
     venue-connected session: Ok(Err(VenueExecutionUnavailable))
     ok   venue-connected execution is unavailable whatever the accounting status
     restate declaring 1,000,000 executions: refused: restatement refused (resource_exhaustion): Budget(Executions { demand: 1000000, limit: 262144 })
     ok   oversized evidence refused at admission, before any processing
     abandon recovery: RecoveryAbandoned
     ok   nothing else was blocking: placement available again
[13] deterministic replay
     journal records: 38; replay: IDENTICAL
```

Allocation lines (step 8, both platforms):

```text
oversized evidence n=300000 (28800160 evidence bytes) refused at admission: 0 blocks, 0 bytes
oversized evidence n=1000000 (96000160 evidence bytes) refused at admission: 0 blocks, 0 bytes
model n=100000: evidence 9600160 bytes, qualification 11855360 bytes, candidate 5048208 bytes, working 26504224 bytes; measured restatement 16248208 bytes (0.961 of the model)
after restatement n=100000: 10001 steady-state inputs, 0 blocks, 0 bytes
```

## 18. Remaining limitations

- Venue-connected execution is unavailable by design until Lot 08; there is no venue authorization path to exercise.
- `SimulatedVenue` authority is a scope chosen by configuration, not authentication: within a simulation any caller can label evidence with it (no external effect is possible).
- Evicted applied execution and funding identities are verified in aggregate only (counts, tombstone totals); authoritative evidence settles them, and a durable identity index is Lot 08.
- A funding at or below the watermark that a rebuild evicted is refused on re-delivery (conservative: it may block on a harmless duplicate until authoritative evidence resolves it).
- A funding in another currency (retained or lost) stays blocked: multi-currency accounting is out of scope (operator investigation).
- The budget model is logical (not RSS); allocator failures within it abort the process; fallible reservation is not used for decisions.
- The in-memory journal refuses every input, cancellations included, when full; the durable journal and its reserve are Lot 08.
- `Input` (112 → 128 bytes) and `TradingState` (1,776 → 1,936 bytes) grew.
- Benchmarks are WSL 2 measurements on a laptop, not bare metal; no hosted CI, Testnet run or soak was performed.

## 19. Lot 07 and Lot 08 obligations

**Lot 07.** Approve exposure-increasing actions only when `authorization()` allows them; never derive permission from `AccountingStatus` or provenance; treat `Reconciled` or `Restated` from internally validated or simulated-venue evidence as unauthenticated in loss limits; keep cancellations and the emergency path authorized under every block, including journal saturation and venue-unavailable states; base limits on `exposure()`.

**Lot 08.** Authenticated history (`VenueAttestation` from verified venue data) with completeness, the authoritative execution ordering key and continuity proof; a durable journal with acknowledged write-ahead, audit records, crash recovery, and reserved capacity for cancellations and venue facts; the recovery synchronization and bounded buffering contract (specification 12.1); recovery budget limits enforced on declared counts before building evidence; increasing, unique funding identifiers; authoritative order reports with the price and quantity in force and the venue's amendment semantics; request correlation of every answer; session rotation before identifier exhaustion; an emergency cancellation path independent of ordinary capacity, request identities and journal admission; a durable identity index or checkpoints so histories need not start at the session's flat opening; then the venue authorization conditions of section 4.

## 20. Interview knowledge transfer

- **Status is not permission.** "How were these figures established?" and "may I send an order?" are different questions with different owners. Putting permission behind the configured mode and an explicit gate means no accounting improvement can accidentally authorize emission.
- **Authority comes from who vouches, not from consistency.** Internally consistent evidence can be fabricated or stale; it may still *disprove* local state (fail closed), but only an authority (the venue, or the simulated venue in a simulation) can prove an absence or replace state.
- **Absence needs completeness and scope.** "Not in the history" proves "did not happen" only if the history is complete, current, authoritative and covers that kind of event; a settlement-currency history says nothing about a funding in another currency.
- **Boundaries are counts, and every fact moves them.** Requiring the recorded, claimed and current counts to be equal turns staleness and relabeling into simple equality checks; the controller re-arms instead of the engine guessing.
- **Budget before work.** Reading lengths and capacities costs nothing; sorting or cloning a hostile input costs everything. Deterministic logical budgets keep replay exact, which a "try to allocate" decision would not.
- **Counters that can wrap can clear safety state.** An obligation count is a safety latch; it must saturate.
- **Mutation testing finds tests that only look strict.** R3-M2 showed that every existing "stale" test also had a second reason to fail; a dedicated case was needed.

## 21. Acceptance checklist

- [x] Internally validated evidence cannot authorize venue execution (venue mode unavailable; unauthoritative evidence never restates or resolves).
- [x] Missing unauthenticated evidence cannot silently invalidate retained financial events (D2, D5a).
- [x] Every resolved obligation has sufficient specific justification (per event and per reason, with scope; audited).
- [x] All three recovery sequences must match (D3, mutants R3-M1, R3-M2).
- [x] Recovery memory consumption is governed by explicit operational limits (`RecoveryBudget`, journal memory limit).
- [x] Oversized evidence is refused before expensive processing (O(1), 0 allocations, no fingerprint).
- [x] Funding watermark and deduplication guarantees remain intact (section 8).
- [x] Accounting contradictions fail closed (`Contradiction`, `InternalInvariant` raise `AccountingDivergence`; R3-M23).
- [x] Cancellation availability is preserved within documented constraints (section 10; journal saturation contract).
- [x] Restatement remains atomic and deterministic (candidate and move; replay identical).
- [x] Journal replay reproduces safety decisions (section 11).
- [x] No unresolved obligation is silently cleared (D2, D5a–c, D7).
- [x] Successful steady-state processing remains allocation-free, before and after restatement.
- [x] All applicable qualification checks pass on Windows and Ubuntu WSL after the last production change (section 22).
- [x] No confirmed critical or high-severity Lot 04 defect remains unresolved.
- [ ] Human approval of Lot 04 (with R1, R2 and R3) and of the technical decisions of section 22.3.

## 22. Final GO / NO-GO recommendation

**GO** for human approval of the completed Lot 04 as an offline business subsystem: every acceptance criterion of the Lot 04-R3 brief is met and evidenced on both platforms by reproductions, regression tests, model-based qualification with adversarial probes, mutation testing, allocation measurements and benchmarks. **NO-GO** for venue-connected execution: the engine refuses it by construction until Lot 07 and Lot 08 obligations (section 19) are met. **NO-GO** for Lot 05 until human approval.

### 22.1 Qualification record

Run after the last production change (and again after the last test and benchmark change). Logs: [`qualification/`](../benchmarks/04-r3-final-safety/qualification/).

| Check | Windows 11 Home 10.0.26300, MSVC, Rust 1.91.1 | WSL 2 Ubuntu 22.04.5, Rust 1.91.1 |
| --- | --- | --- |
| Formatting | pass | pass |
| Workspace compilation (`check --all-targets`) | pass | pass (also after cleaning the workspace crates) |
| Clippy `-D warnings` | pass | pass (also after cleaning the workspace crates) |
| Full workspace tests | 414 passed, 0 failed, 1 ignored | 414 passed, 0 failed, 1 ignored |
| Release build; benchmark build | pass; pass | pass; pass |
| Allocation qualification (`book_allocations`, `order_allocations`, `restatement_allocations`) | pass | pass |
| Benchmark qualification | Windows smoke run of both benches (not a campaign) | five-process campaign, section 15 |
| CRC baseline tests | 86 passed, 1 ignored | 86 passed, 1 ignored |
| Independent Python accounting oracle | not run (no Python on the host) | `EQUAL: 72 vectors, 0 mismatches` |
| Offline business scenario | identical to the fixture, `PASSED` | identical to the fixture, `PASSED` |
| Deterministic journal replay | `replay: IDENTICAL` (scenario), replay tests pass | same |
| Architecture dependency check (`cargo tree -e normal`) | `mm-engine` → `mm-domain`; `mm-domain` none | same |
| `Cargo.lock` | `262875ce…ab87` (142 packages), unchanged | same |
| Binary capture compatibility | golden capture `82957d3f…8347` unchanged, `QUALIFIED` | same |
| Forbidden constructs (`unsafe`, `f32`, `f64`, locks, Tokio, serde) in `mm-domain`/`mm-engine` | none | — |

The ignored test is the existing golden-capture regeneration helper. Model outputs identical on both platforms (section 17).


### 22.2 Not executed

Hosted CI; Testnet; bare-metal benchmarks; soak; the Lot 02B CRC throughput campaign (`docs/benchmarks/02b-crc32c/run.sh`; only the CRC baseline build and its tests were run, as in previous lots); the capture-encoding study workspace (untouched).

### 22.3 Technical decisions taken under delegation, deviations

| # | Decision | Why | Risk |
| --- | --- | --- | --- |
| 1 | Third provenance `SimulatedVenue`; `InternallyValidated` never authoritative, refused by `Restate`, usable in dry runs | The brief requires simulation evidence "within the simulated venue's authority" and forbids arbitrary internal evidence erasing facts; letting unauthoritative evidence restate would rewrite remembered identities and could make later authoritative recovery impossible | Simulations must label their venue's evidence explicitly |
| 2 | `TradingConfig::new` defaults to `ExecutionMode::Venue`; venue authorization always unavailable (no anchor logic implemented ahead of Lot 08) | Fail closed by default; no untestable code path | Every offline caller must opt into simulation (done in this workspace) |
| 3 | New `ProcessError::VenueExecutionUnavailable`; `placement_block()` unchanged; `authorization()` added | Keeps business blocks and permission separate | Lot 07 must call `authorization()` |
| 4 | `ReconciliationEvidence` gains `venue_sequence` and `provenance` (API change) | A reconciliation without a boundary resolved events with stale evidence (D5a) | Callers updated in this workspace |
| 5 | Snapshot evidence resolves only non-financial events; complete history resolves only covered unbacked reasons | Specific justification per obligation | More conservative unblocking |
| 6 | Foreign-currency funding kept (`OutOfScope`); a lost foreign-currency event keeps one `StorageSaturation` | Scope of a settlement-currency history | Such obligations need operator action |
| 7 | Refusal classes split (`Stale`, `ResourceExhaustion`, `InternalInvariant`); `Capacity` no longer raises `AccountingDivergence` | The brief distinguishes resource exhaustion from contradiction | An operator may abandon a recovery refused for capacity without a new obligation (existing obligations remain) |
| 8 | Budget defaults (section 7), capacity-based evidence bytes, declared counts included, also applied to reconciliation histories | Bound what is held, not what is claimed | Larger sessions need explicit configuration |
| 9 | Journal memory limit 256 MiB; refused admissions not journaled; no journal reserve for cancellations | In-memory adapter only; the durable reserve is a Lot 08 contract | Cancellation refused when the in-memory journal is full (documented) |
| 10 | No fallible reservation for decisions | Replay determinism | Allocator failure within the budget aborts |
| 11 | Audit: `evidence_digest: Option`, `footprint`, `AccountingSnapshot::funding_watermark`; counters by class; `RestatementResolutions` gains `out_of_scope` and `unresolved`; `EventResolution` gains `OutOfScope` and `Unresolved` (API changes) | Audit budget decisions and kept obligations | Callers updated |
| 12 | Saturating counters; retained-event, recovery and venue-sequence exhaustion handling | D7 and the brief's no-wrap requirement | None practical |
| 13 | Candidate watermark verification (equivalent mutant R3-M21) | Defense in depth | None |
| 14 | Decision register in ADR 0009; ADR 0007 item numbers kept | No duplicate or conflicting numbering; historical references valid | None |
| 15 | WSL was unresponsive and was restarted (`wsl --shutdown`) with the owner's approval before the Linux qualification | Environmental | None on the repository |
| 16 | The `order_position` benchmark harness stamps its untimed reconciliation evidence with the current venue sequence (it reused evidence built before the timed facts, now refused as stale); restatement benchmark uses simulated-venue evidence and an explicit budget above 262,144 executions | Required by the new boundary and authority rules; timed operations unchanged | None on the measured paths |
| 17 | First benchmark campaign discarded as noisy (kept as `results-noisy-run/`), campaign repeated; minimum-of-runs comparison added | Unchanged control code moved by about 35 % | The comparable campaign is still noisier than Lot 04-R2's (section 15) |

Deviations from the brief: none intended. The reproduction tests were run on the unmodified code and then replaced (they used the old API); their output is preserved.
