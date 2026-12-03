# ADR 0008 — Accounting restatement and recovery

**Status** Accepted by the owner as decision 20, option C (2026-12-02); implemented in [Lot 04-R2](../deliveries/04-r2-accounting-recovery.md); hardened by [Lot 04-R3](../deliveries/04-r3-final-safety.md) under [ADR 0009](0009-execution-authorization-and-evidence-authority.md), which supersedes decision 2 (the boundary now requires three equal sequences and is invalidated by any venue fact), decision 5 (provenance now decides authority: only evidence authoritative for the execution mode restates) and decision 7 (resolution is per event and per reason, by covering evidence; resource refusals no longer raise `AccountingDivergence`). Extends [ADR 0007](0007-order-and-position-management.md) (decision 15 left restatement open). Specification: [04-order-position-management, section 12](../specs/04-order-position-management.md#12-restatement-and-recovery).

The repository did not contain the written text of decision 20 or of its options A and B; this record describes option C as stated in the Lot 04-R2 brief: authoritative execution ordering during normal operation, fail-closed behavior on divergence, controlled reconstruction from complete authoritative history, atomic replacement of qualified accounting state, preservation of the original journal and audit trail.

## Context

Weighted average cost is path dependent. Lot 04-R1 applies executions in engine input order, marks accounting `Provisional` until a complete history reproduces it, and fails closed when it does not (`AccountingDivergence`). In the Lot 04-R1 simulations 20 of 24 seeds diverged only because of delivery order and stayed blocked for the rest of the run. Other recoverable situations (missing executions, missing fees or funding, lost events, evicted identities) were blocked the same way. A way out was needed that never overwrites individual fields with venue values and never runs implicitly.

## Decision

1. **Explicit operation.** Restatement is its own input (`Input::Restate`), distinct from `Input::Reconcile`. A failed verification never triggers it.
2. **Recovery and consistency boundary.** `Input::BeginRecovery` opens a recovery (placements and amendments blocked, cancellations available) and fixes a boundary: the recovery identity and the engine's count of venue facts processed (`venue_sequence`: executions, funding, position observations, retries). Evidence states the boundary it was collected at. A restatement is refused unless the recovery is the open one and no venue fact was processed since the boundary, so an older snapshot can never overwrite newer financial events. Venue facts arriving meanwhile are processed normally (never discarded) and make the candidate stale; the controller re-arms the recovery. The Lot 08 adapter must stop delivering private facts at the boundary and release them after the restatement.
3. **Reconstruction, not overwrite.** Accounting (position, entry cost, realized PnL, fees, funding), execution identities, funding identities and watermark, per-order executions, settlement and reservations are rebuilt by applying the qualified history in its authoritative order with the Lot 04 rules. No field is copied from a venue summary.
4. **Qualification.** Session, instrument and currency identity; flat opening position; declared counts; strictly increasing authoritative ordering keys (never timestamps); unique execution and funding identities (duplicate and conflicting payloads distinguished); positive quantities; exact, checked arithmetic; every locally applied and remembered execution and funding present with an identical payload; history position equal to the evidence position; complete open-order evidence matching every live order's confirmed fields and cumulative; executions of settled orders equal to their final cumulative; storage capacity. Uncertain outcomes and pending amendments make it inconclusive. Order lifecycle is never inferred from executions.
5. **Provenance is recorded, never trusted.** `HistoryProvenance::InternallyValidated` (offline, tests, paper) or `ExternallyAuthenticated(VenueAttestation)`; the attestation type has no constructor in this lot. No provenance bypasses a check. Accounting reconstructed by a restatement is reported as `AccountingStatus::Restated`, distinct from `Reconciled`.
6. **Prepare and commit.** Prepare builds a separate candidate (a capacity-preserving clone of the trading state, cold path), rebuilds it, resolves obligations on it and verifies it (no uncertain or missing executions, position, every open-order field, reservations against a full scan, preallocated footprint). Commit is one move assignment. A refusal leaves financial state unchanged and the recovery open.
7. **Obligations.** A committed restatement resolves each retained event with a recorded justification (included in the history, invalid, superseded lifecycle fact, non-financial) and every unbacked obligation; counters are never reset. A refusal whose evidence is valid and current but contradicts local facts raises `AccountingDivergence`; inconclusive and invalid-evidence refusals conclude nothing.
8. **Journal.** The `Restate` input carries the evidence and is journaled write-ahead; a `RestatementAudit` record follows it (original and corrected accounting, exposure before and after, evidence fingerprint, decision, resolutions, remaining obligations, outcome). Room for both is checked before processing. Replay regenerates the audit and refuses a journal whose audit differs. Original records are never rewritten or removed.

## Alternatives

| Alternative | Outcome |
| --- | --- |
| Stay blocked until a journal recovery (status quo of Lot 04-R1) | Safe but every ordering divergence stops trading for good in a live session. |
| Copy venue position, entry price and PnL into local state | Rejected: venue conventions differ (entry price after partial closes, funding), and it hides which events were missing. |
| Reorder local executions by timestamp | Rejected: timestamps do not establish a total order. |
| Restate automatically on a failed verification | Rejected by the owner: replacement must be an explicit, audited operation. |
| Mutate live state in place with an undo log | Rejected: the undo path can itself fail; a candidate plus a move cannot. |

## Consequences

- Cold path: one candidate (the preallocated footprint, 5,046,272 bytes at default capacities) plus about 112 bytes per history execution; O(h log h + capacities). No change to the engine path; steady state stays allocation-free, including after a restatement.
- `TradingState` inline size grows (audit record, recovery state); `TradingConfig` gains the instrument identity.
- Lot 08 must supply the history (provenance, authentication, continuity, authoritative ordering key), buffer private facts across the boundary, and persist the journal with its audit records. Lot 07 must treat `Restated` as reconstructed from internally validated evidence until Lot 08 provides authentication.
