# ADR 0013 — Inventory policy and pricing composition

**Status** Implemented for Lot 06; owner approval pending. [Specification](../specs/06-inventory-management.md)

## Decision

- Keep InventoryEngine in mm-engine. It reads a constant-size Lot 04 sample and owns configuration, regime history and optional diagnostics. Keep zero dynamic dispatch, startup validation, integer policy arithmetic and one writer. Trade reconciliation and execution authorization retain their existing owners.
- Track directional filled and projected utilization independently, with exact comparisons. Use an inclusive neutral band, exact breach detection, immediate critical entry and hysteretic exit. Choose separate directional state so simultaneous projected pressure stays visible.
- Keep the static policy and Lot 05 native shifts as the compatibility path. Use exactly one central shift for adaptive policies. Fixed and dynamic spread still price spread inputs, while Avellaneda–Stoikov still prices the volatility, horizon, arrival and quantity terms.
- Size before pricing. Reuse an Avellaneda–Stoikov coefficient only at its original normalized quantity. Recompute other terms with the existing kernel. This prices the requested lot size exactly within the prior floating-point policy and needs no search, per-decision growth or quantization of size.
- Pass only a specific eligible order's retained reservation as amendment credit. Scan once for both sides, choose at most one action per side, and use cancel-confirm-re-evaluate when atomic amendment is unavailable. Keep legacy repricing reachable for Lot 05.
- Make analytics fail explicitly on discontinuity. Require an engine timestamp and a sample for every trading transition. Leave authoritative fills, PnL and reconciliation in Lot 04.

## Alternatives

| Alternative | Outcome |
| --- | --- |
| Derive risk from net buy/sell exposure | Can miss a breach when only one side fills |
| Add a second reservation ledger | Introduces conflicting authoritative state during fills, amendments and recovery |
| Keep policy native for all pricing strategies | Cannot represent projected inventory, capacity, quantity and unwind consistently across strategy families |
| Add central and native skew | Counts the same filled inventory aversion twice when both are active |
| Compose distinct market and inventory responsibilities | Chosen. Keep the strategy's width and let one source move the reservation |
| Precompute a dense exact quantity grid | Fast lookup on a configured bounded grid with startup and persistent memory proportional to its width |
| Round quantities into a bounded bucket table | Requires changing the actual venue size or accepting spread error; retain as a benchmark comparison |
| Add a mutable coefficient cache | Would add invalidation and replay-state surface; existing exact-size base reuse covers the static case |
| Emit an arena-sized cancellation batch | Adds storage and a coordination contract before execution exists; deterministic per-side sweeps suffice for offline evaluation |

The full pipeline scans historically occupied order slots. The inventory policy itself has constant work in the number of orders. The existing authorization and capture formats are unaffected by the composition. [Performance evidence](../benchmarks/06-inventory-management/README.md)

## Lot 06-R1 amendment

Repricing receives the strict remaining cap separately from the normalized desired quantity. Retention uses the named order's own reservation only to assess that order. Sizing can use reservation credit only in the eligible atomic-amendment context. Canceling, terminal-but-unapplied, and other orders remain fully represented by Lot 04. An existing directional breach or an exceeded unwind stop calls for cancellation without speculative reservation release. Price and size tolerances remain for optimization inside the strict bounds. [Safety delivery](../deliveries/06-r1-inventory-safety.md)
