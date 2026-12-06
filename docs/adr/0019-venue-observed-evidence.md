# ADR 0019 Venue-observed evidence and observation sessions

Implemented offline in Lot 08-C. Extends [ADR 0009](0009-execution-authorization-and-evidence-authority.md) and [ADR 0014](0014-risk-writer-and-permits.md). [Specification](../specs/08-c-private-data-reconciliation.md) · [Delivery](../deliveries/08-c-private-data-reconciliation.md)

## Context

Lot 08-C connects Hyperliquid account data (orders, fills, funding, margin) to the engine. ADR 0009 reserves authoritative venue evidence for `ExternallyAuthenticated(VenueAttestation)`. Only a source that proves the continuity and order of the account history can construct it.

The documented Hyperliquid API does not provide that proof:

- no global or per-stream sequence number;
- no ordering of rows that share a millisecond, and no statement that `tid` is unique or monotonic;
- no consistency point shared by the info endpoint and the WebSocket streams;
- only the 10,000 most recent fills are retrievable, and funding retention is not documented;
- address-scoped subscriptions and requests are not authenticated: anyone can read any address.

Evidence read over TLS from the configured Testnet host, scope-checked and complete under a stated pagination policy is still useful. It can detect divergence and resolve lifecycle uncertainty. It cannot prove that no fill or funding payment is missing.

## Decision

1. Add `HistoryProvenance::VenueObserved`. It is `Unauthoritative` in every mode: it verifies local state and fails closed when it disagrees, but never resolves an obligation, never proves an absence and never restates. Anyone may construct it, because it grants nothing. `VenueAttestation` stays sealed with no constructor.
2. Lifecycle uncertainty is resolved by facts, not by reconciliation evidence. A terminal `orderStatus` row for an uncertain order of ours is delivered as an `OrderReport` of the current observation session, with the fills of that order. The writer applies it like any venue fact.
3. Financial obligations (quarantined fills, lost events, position or accounting divergence) stay held. The owner's options are documented in the specification, section 9. No procedure in this lot resolves them from venue-observed evidence.
4. Each account-data connection is an observation session with an identity strictly greater than every session in the WAL. The writer journals `Private {session, connected}`. A disconnect fences the session. Overflow, malformed evidence and identity conflicts may have lost facts, so they also journal `QueueFault` and the writer requires reconstruction. Replay restores the last session. The coordinator continues above it, and a late fact of an older session is either a recognized duplicate or a history gap.
5. Acquisition runs outside the writer, one request at a time, with a local weight budget. It reads two snapshots around the history windows and accepts the candidate only if both agree, no financial event arrived and the writer's venue sequence did not move. Only the candidate is journaled (`ReconcileExact` with provenance `VenueObserved`). A failed, unstable or held attempt appends nothing.
6. History enters a candidate only when every fill is attributed to one of our orders and no two fills share a millisecond. Otherwise the candidate verifies position and open orders only, or the coordinator holds.
7. Execution stays unavailable. `VenueObserved` never qualifies accounting or valuation, so the risk writer never becomes operational on it. The execution runtime still accepts only the simulation mode.

## Consequences

- The adapter provides evidence; the engine decides. No order or position manager is duplicated in the adapter.
- Read-only observation needs only the public trading-account address. No key is read and nothing is signed.
- A divergence found by venue-observed evidence blocks the session until an operator acts. False holds are preferred to an unproven release of exposure.
- The provenance code `3` is a new WAL value. Earlier WALs never contain it, and a build that predates it refuses such a record.
- A later lot needs an authoritative, ordered source (for example a qualified node feed) before any financial obligation can be resolved automatically.

## Alternatives considered

| Alternative | Outcome |
| --- | --- |
| Treat Testnet info and WebSocket data as `ExternallyAuthenticated` | Rejected: no documented continuity or ordering, so it could prove an absence it cannot see. |
| Order history by `tid` | Rejected: ordering and uniqueness of `tid` are undocumented. |
| Infer cancellation from an order absent from `frontendOpenOrders` | Rejected: absence is not a fact, and a fill may have consumed it. |
| A separate journal for account evidence | Rejected: a second authoritative journal would need its own ordering against the WAL. |
| Resolve uncertain orders by reconciliation instead of facts | Rejected: unauthoritative evidence must not resolve obligations. A terminal status row is a fact with a session. |
