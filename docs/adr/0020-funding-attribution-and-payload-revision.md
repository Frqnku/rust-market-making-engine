# ADR 0020 Funding attribution and journal payload revision

Implemented offline in Lot 08-C-R2. Amends [ADR 0019](0019-venue-observed-evidence.md). [Specification](../specs/08-c-private-data-reconciliation.md#45-funding-attribution) · [Journal](../specs/08-execution-journal.md#lot-08-c-r2-payload-revision) · [Delivery](../deliveries/08-c-r2-funding-account-security.md)

## Context

Hyperliquid settles funding on the whole account position of a coin (`szi`), whoever opened it. In Lot 08-C the adapter turned every BTC settlement into `Input::Funding`, and the engine applied it whenever the local position was non-zero. Two defects followed (finding F2 of the Lot 08-C-R1 audit):

- a settlement paid on a position the engine did not own, wholly or partly (manual trades, another tool, a position opened before the session), was booked as engine cash;
- the comparison used the engine position when the settlement arrived, not the position at the settlement time. No ordering is documented between `userFills`, `userFundings` and `userEvents`, or within a millisecond, so a later fill could already have changed it.

The funding row carries `szi`, and every fill row carries the venue time and `startPosition` (the venue position before the fill). These two fields allow a historical check. Equality of sizes alone is not ownership: a foreign trade and an engine trade of opposite sides can leave the same size.

## Decision

1. **Attribution is proven, never assumed.** A venue settlement is applied to engine accounting only when the engine shows, from its own applied fills, that the whole venue position at the settlement time was its own:
   - an anchor: an in-order engine fill whose `startPosition` is zero while the engine position before it is zero;
   - from the anchor, every venue fill of the instrument is an engine fill, applied in venue time order, and each `startPosition` equals the traced position;
   - no foreign activity, no lost facts (queue fault, disconnect, restart, session change, restatement) and no out-of-order fill between the anchor and the settlement;
   - no fill in the settlement millisecond, and a traced position at the settlement equal to `szi` and non-zero;
   - no own execution can still be undelivered: no order with remaining quantity, no uncertain outcome, no missing executions and no fill awaiting attribution.
2. **The engine keeps the trace.** `mm_engine::attribution::Timeline` holds the traced segment and up to 1,024 fills in a ring preallocated at construction (32 KiB, no allocation afterwards). Every change is a function of journaled inputs, so replay rebuilds it exactly. A fill at or before an attributed settlement contradicts that attribution and raises `AccountingDivergence`.
3. **New inputs.** The adapter sends `Input::VenueFill` (fill, venue time, `startPosition`), `Input::VenueFunding` (settlement, `szi`) and `Input::ForeignActivity` (venue time of a foreign fill of the instrument). `Input::Funding` and `Input::Execution(Fill)` keep their meaning: facts the engine is authoritative for, from the simulated venue and from journals written before this lot.
4. **Unattributed settlements are retained.** A settlement that cannot be attributed is refused with `FundingUnattributed` and its reason (`NoAnchor`, `Broken`, `Evicted`, `EqualTimestamp`, `PositionMismatch`, `ZeroPosition`, `InFlux`). It stays an unresolved obligation with its complete evidence and blocks placement. `Input::Retry` reprocesses it, for example once the engine is quiescent. One obligation exists per settlement time; a second, different payload for the same time is a `ContradictoryEvent`.
5. **History candidates follow the same rule.** A REST funding row enters a reconciliation candidate only when it is attributed from the fill history. Without a fill at the settlement time, `szi` must equal the running sum of our fills. With fills at that time, `szi` must lie between the position before them plus all tied sells and plus all tied buys. Inside that range the order of the tied rows is unknown, and history is omitted (`FundingAmbiguous`). Outside it, or with `szi` zero, the attempt holds (`FundingUnattributed`); that verdict takes precedence over every ambiguity.
6. **Journal payload revision.** The version 1 frame is unchanged. Three payload variants are added: `venue_fill`, `venue_funding` and `foreign_activity`. A reader that predates them refuses the record ("unknown variant") rather than reinterpreting it. Records written before this lot (`funding`, `exact_funding`, `fill`, `exact_fill`) are replayed with their original meaning, including a pre-revision journal that keeps applied funding without attribution. Existing journal files are neither rewritten nor migrated.

## Consequences

- A settlement on a mixed or foreign position never reaches engine PnL. The cost is false holds: any order resting at the settlement time, a restart, or more than 1,024 fills before the settlement makes it unattributed. The operator retries, or resolves it as described in the specification, section 9.
- The engine is the single owner of attribution. The adapter only reports facts and their venue times.
- An older build refuses a journal that contains the new variants. Downgrading after writing them requires the journal to be archived first.
- `heap_bytes` of the engine and the restatement footprint grow by the ring (32,768 bytes). Attributing a settlement scans at most the ring: about 1 µs on the development host.

## Alternatives considered

| Alternative | Outcome |
| --- | --- |
| Compare `szi` with the engine position at arrival | Rejected: wrong under undocumented cross-stream ordering, and blind to opposite foreign trades. |
| Pro-rate funding by the engine share of the position | Rejected: the share is not known when continuity is broken; it would book unproven cash. |
| Reinterpret journaled `funding` records with the new rule | Rejected: changes the meaning of existing journals. Old records keep their semantics. |
| Drop unattributable settlements | Rejected: loses evidence of a financial obligation. They are retained and block placement. |
| Unbounded fill history | Rejected: violates the bounded-state rule. Eviction makes the settlement unattributed instead. |
