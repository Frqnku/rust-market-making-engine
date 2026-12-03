# ADR 0009 — Execution authorization, evidence authority and recovery limits

**Status** Accepted with Lot 04-R3 (2026-12-03): records owner decisions 21 to 31, approved before the lot, and the technical decisions the owner delegated for it. Implemented in [Lot 04-R3](../deliveries/04-r3-final-safety.md). Extends [ADR 0007](0007-order-and-position-management.md) and [ADR 0008](0008-accounting-restatement.md). Specification: [04-order-position-management](../specs/04-order-position-management.md), sections 10 to 13.

## Owner decision register

Owner decisions and ADR items were numbered separately. ADR 0007 numbers its items 1 to 20; Lot 04-R2 numbered two of its own decisions 18 and 19 there, which the owner then approved as decisions 21 and 22. Historical references stay valid; this table is the mapping. No decision is recorded twice: each row names the one place that states it.

| Owner decision | Subject | Recorded in |
| --- | --- | --- |
| 20 | Controlled accounting restatement, option C | [ADR 0008](0008-accounting-restatement.md) (also ADR 0007 item 20) |
| 21 | Conservative amendment inference | ADR 0007 item 18 |
| 22 | Request identifier reservation for cancellations | ADR 0007 item 19 |
| 23 | Strict separation between simulation and venue execution authorization | this ADR, decision 1 |
| 24 | Evidence-based resolution of missing historical events | this ADR, decision 3 |
| 25 | Strict recovery consistency boundary | this ADR, decision 4 |
| 26 | Configurable recovery memory budget | this ADR, decision 5 |
| 27 | Monotonic funding watermark | this ADR, decision 7 (ADR 0008 decision 3 introduced it) |
| 28 | Individual, evidence-based reconciliation obligation resolution | this ADR, decision 3 (refines ADR 0007 item 13) |
| 29 | Fail-closed behavior on accounting contradictions | this ADR, decision 6 (refines ADR 0008 decision 7) |
| 30 | Lot 04-R2 API and journal changes accepted | [Lot 04-R2 report](../deliveries/04-r2-accounting-recovery.md), section 15.3, item 10 |
| 31 | Explicit provenance and authorization separation | this ADR, decisions 1 and 2 |

## Context

The review of Lot 04-R2 confirmed that internally validated (unauthenticated) evidence reopened placement after a restatement, that a retained execution absent from such a history was declared invalid, that evidence could be relabeled with a later venue sequence after an intervening fact, that recovery memory had no practical limit, and that verifications resolved obligations without evidence specific to them. Lot 04-R3 reproduced each case on the Lot 04-R2 code before changing it.

## Decision

1. **Execution mode and authorization (owner decisions 23, 31).** `TradingConfig::mode` is `Simulation` (offline and paper: orders reach a simulated venue only) or `Venue` (Testnet or Mainnet). The mode is part of the configuration and of the journal header; no input changes it. `TradingConfig::new` defaults to `Venue`. `TradingState::authorization()` answers whether an exposure-increasing action (placement, amendment, cancel-replace) may proceed: business blocks first (`placement_block()`), then the mode. In this build `Venue` is always `VenueExecutionUnavailable`: authenticated history, the authoritative ordering key with continuity proof and the durable journal belong to Lot 08, and there is no flag, constructor or test path that grants them. Cancellations need no authorization. `AccountingStatus` (`Provisional`, `Reconciled`, `Restated`) describes how figures were established and grants nothing; `accounting_provenance()` names the evidence behind it.
2. **Evidence authority.** `HistoryProvenance` gains `SimulatedVenue`: evidence produced by the simulated venue of an offline or paper session from its own ledger. Authority depends on provenance and mode:

   | Provenance | Simulation | Venue |
   | --- | --- | --- |
   | `InternallyValidated` | unauthoritative | unauthoritative |
   | `SimulatedVenue` | authoritative | inadmissible |
   | `ExternallyAuthenticated(VenueAttestation)` | authoritative | authoritative (not constructible in Lot 04) |

   Unauthoritative evidence may verify local state and fails closed when it disagrees, but never resolves an obligation, never proves an absence and never replaces state (`Restate` refuses it with `ProvenanceInsufficient`; the dry run `qualify_restatement` still checks it). `SimulatedVenue` is a scope, not an authentication: the simulated venue is the only venue of a simulation, and its evidence is refused in a venue-connected session (`ProvenanceInadmissible`).
3. **Evidence-based resolution (owner decisions 24, 28).** Every retained event and every unbacked reason is resolved individually, by evidence that covers it, with its justification counted: `Included` (present with an identical payload), `Invalid` (absent from, or different in, an authoritative complete history at the current boundary), `Superseded` (order reports and cancel confirmations, by authoritative complete order evidence and per-order executions), `NonFinancial` (by authoritative complete open-order evidence), or kept as `OutOfScope` (a funding in another currency than the history's) or `Unresolved` (no history for a financial event, or no authority). Unbacked obligations are resolved only by authoritative complete history at the current boundary, and only for what it covers: a lost event in another currency keeps its `CurrencyMismatch` and one `StorageSaturation`. A successful reconstruction can therefore coexist with remaining obligations, and placement stays blocked. Reconciliation evidence now states its boundary (`venue_sequence`) and its provenance; stale evidence is refused before any check.
4. **Strict consistency boundary (owner decision 25).** A restatement requires the open recovery's identity and three equal sequences: the one `BeginRecovery` recorded, the evidence's and the current one. Any venue fact (an execution event, a funding, a position observation or a retry: every input that can change financial or authoritative lifecycle facts) invalidates the boundary (`BoundaryInvalidated`); the controller must open a new recovery. Evidence labeled with another sequence is `StaleEvidence`. Cancellation requests, reconciliations and refused restatements do not move it; a pending cancellation is preserved by the candidate. Recovery identities and the venue sequence never wrap: exhaustion refuses `BeginRecovery` and latches the sequence (`SequenceExhausted`). The local sequence proves currency, not authenticity.
5. **Recovery budget (owner decision 26).** `TradingConfig::recovery` (`RecoveryBudget`) bounds history executions (default 262,144), funding settlements (65,536), open orders (4,096), qualification buffers (32 MiB), the candidate (16 MiB) and the total working memory of a recovery (64 MiB: evidence, buffers, candidate, audit). Admission reads lengths, declared counts and allocated capacities only (O(1)) and is checked before any fingerprint, sort, clone or replay, for restatements and for reconciliation histories. Every formula is checked; overflow is a refusal. The model counts element sizes times allocated slots and the candidate's preallocated stores; it is not process RSS. A refusal is typed (`Budget(BudgetError)`), deterministic (configuration and evidence sizes only, never available RAM), changes no financial state and leaves the recovery open. The in-memory journal bounds the heap bytes its records own as well as their number, checked before anything is appended or processed.
6. **Refusal classes (owner decision 29).** `Inconclusive` (no recovery, undetermined lifecycle, no authority), `Stale`, `InvalidEvidence`, `ResourceExhaustion` (budget, store capacity, history size, exhausted sequences), `Contradiction` (valid, current, authoritative evidence contradicted by local facts, or a truth that cannot be represented) and `InternalInvariant` (the candidate's own verification failed). Only the last two raise `AccountingDivergence`. Resource refusals conclude nothing about local facts.
7. **Funding watermark (owner decision 27).** The watermark (highest funding identifier ever evicted) never decreases: a rebuild takes the maximum of the previous and rebuilt values, and the candidate verification checks it. It is a deduplication horizon, not proof that every earlier funding was received: an identifier at or below it that is not remembered is refused as unverifiable, never treated as a duplicate or as new.
8. **Counters.** Obligation counts and counters saturate instead of wrapping (an unbacked count at `u32::MAX` previously wrapped to zero in release builds, clearing the obligation). Retained-event identities refuse the last value instead of wrapping.

## Alternatives

| Alternative | Outcome |
| --- | --- |
| Keep two provenances and treat `InternallyValidated` as authoritative in simulation | Rejected: arbitrary internally consistent evidence could then erase retained financial facts in simulation, and nothing would distinguish the simulated venue's ledger from tooling output. |
| Let unauthoritative evidence restate in simulation and keep the obligations | Rejected: its reconstruction rewrites the remembered execution identities, so a later authoritative history would contradict them and the recovery would be stuck; it would also change applied figures of evicted identities without any obligation. |
| A trusted boolean or a test constructor for `VenueAttestation` | Rejected: a bypass by construction. |
| Count only the record number of the journal | Rejected: one restatement record can own hundreds of megabytes. |
| Fallible reservation (`try_reserve`) as the budget decision | Rejected: the outcome would depend on available memory and replay would diverge. The logical budget is the decision; an allocator failure inside it is a process fault (abort), as for any allocation. |
| Pause venue facts in the engine during a recovery | Rejected: facts are never discarded; the adapter buffers them (Lot 08) and any fact delivered invalidates the boundary. |

## Consequences

- Venue-connected sessions cannot place, amend or cancel-replace in this build. Offline simulations must select `ExecutionMode::Simulation` explicitly and use `SimulatedVenue` evidence to recover.
- `TradingState` inline size grows from 1,776 to 1,936 bytes and `Input` from 112 to 128 bytes (reconciliation evidence carries its boundary and provenance); the preallocated footprint is unchanged (5,046,272 bytes).
- Lot 07 must call `authorization()` (not only `placement_block()`) and must never derive permission from `AccountingStatus`. Lot 08 must supply authenticated history, the ordering key, continuity, the durable journal, the buffering contract at recovery boundaries and adapter-side input limits; it must not construct oversized evidence before checking declared counts against the budget.
