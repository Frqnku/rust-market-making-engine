# ADR 0014 — Risk writer, reservations and offline execution permits

Status: Implemented in Lot 07.

## Decision

Compose the book and Lot 04 state in a new single writer with immutable risk limits. Reuse prepared order transitions and extend the order manager's aggregate to quantity, limit notional and retained count by side. A u256 accumulator preserves exact subtraction and addition even when legacy model orders exceed the i128 money limit. Keep the highest credible limit until potentially delayed fills are retired. Require exact price, size, state, generation, loss and shared budget checks independently of strategy and inventory.

Admit one pending permit per writer, with an in-memory intent and a pre-reserved disposition record. Keep the permit and simulation handoff opaque, bind by writer identity, and check current generations and timestamps at both boundaries. Model-local rollback is possible before handoff. Post-handoff uncertainty belongs to Lot 04. Partition emergency request identities, correlation records, rate and audit capacity. Keep public, private, accounting, loss and operator recovery reasons independent.

## Alternatives and trade-offs

A second ledger could supply notional in isolation but would duplicate mutable order authority and introduce divergence on fill/recovery paths. Scanning as a query would scale each approval with retained and historical occupancy. Incremental additions move bounded arithmetic onto order transitions and preserve cheap extraction.

Allowing multiple pending capabilities would need per-capability revisions, queue reservations and conflict handling. Immediate sequential admission exposes every committed reservation to the next action, with deterministic bid/ask alternation per public sequence. The trade-off is one pending handoff and a bounded delay behind another live cancellation.

The integer token bucket preserves fractional refill and caps idle bursts. A timestamp queue would require storage proportional to the request budget. A single shared journal or identity lane offers no emergency protection during ordinary saturation.

The offline contract includes no durable or venue authority. Testnet execution depends on the [Lot 08 checklist](../specs/07-risk-gateway-checklist.md).

## Lot 07-R1 amendment

The original queue and fact journal faults were terminal for the existing writer. A fresh constructor left no continuity path. Simply clearing either reason would allow a healthy but incomplete local view to resume quoting. Reconstruct in process by retaining the authoritative state, rotating writer identity and opening a bounded continuation of the fact journal. Other resource lanes keep their original budgets and identifiers. The full tape records the replacement and remains replayable. This uses one mutable owner throughout.

Fence evidence on private session changes and continuity interruptions. Preserve exact deduplication separately from transport identity. An unproven obsolete fact stays as a journaled hint until a fresh authoritative restatement settles the lost interval. Disallow activation after replacement until a newer session and scoped recovery qualify. Use the same rule for a repeated fault before recovery completes.

An in-place privileged reset could discard the financial interval. An empty replacement could discard reservations and halt reasons. An unbounded rolling journal would remove the resource guarantee. The bounded replacement keeps all three constraints and requires durable reconstitution before any future venue use. [Revised risk specification](../specs/07-risk-management.md)
