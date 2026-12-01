# ADR 0003 — Single writer and bounded I/O

**Status** Accepted for the target engine and Market Data slice.

## Decision

One writer owns coupled book, order, position and risk transitions. Transport, persistence and telemetry run outside that writer. Every crossing uses a bounded channel or an explicitly coalesced latest-value view. Feed and execution invalidation bypass queue saturation through observable health latches. Engine sequence provides the replay order. Async I/O remains on the edge.

## Alternatives and consequences

| Alternative | Trade-off |
| --- | --- |
| Shared state with locks | Can parallelize independent calculations. Coupled state needs multi-object consistency and lock ordering. |
| Independent actors for every component | Local ownership is clear. Cross-actor messages complicate atomic fills and reservation updates. |
| Custom lock-free queues | Can reduce handoff cost in a measured workload. Memory ordering, verification, portability and maintenance costs are high. |
| Unbounded channels | Absorb short bursts. Memory and stale work can grow without a defined limit. |

One writer simplifies invariants and replay. Measure headroom, ingress-to-dequeue time and tail latency before changing topology. A saturated critical queue has a defined invalidation and recovery path. [Performance plan](../performance.md)
