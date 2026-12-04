# Lot 06 — Inventory Management and Optimization

**GO for offline Lot 06, pending owner approval.** Scope is single-market pricing and inventory recommendations. Lot 07 remains an independent approval step.

## Executive summary and flow

The engine reads conservative Lot 04 buy and sell aggregates in constant time, classifies filled and worst-case inventory, and computes advisory capacity, price and size. Repricing can cancel existing worsening orders when the market is stale or the trading state is blocked. Cancellations retain exposure until Lot 04 receives qualifying evidence. Inventory, pricing intentions, business authorization and execution permission remain distinct. The single-writer engine holds regime and analytics state independently from order and accounting state.

The path is book and execution facts → order book and TradingState → inventory policy and market features → final lot size and spread calculation → passive venue-normalized intentions → repricing recommendations. The Lot 05 offline path remains available. [Specification](../specs/06-inventory-management.md) · [ADR 0013](../adr/0013-inventory-management.md)

## Architecture and numerical decisions

The pre-change audit found separate incremental buy and sell exposure in Lot 04, and two native skew models based on filled deviation in Lot 05. Fixed spread sensitivity in price atoms per base unit multiplied by quantity atoms and divided by 10⁶ gives price atoms. Avellaneda–Stoikov risk aversion in inverse quote units multiplied by σ²τ in (quote/base)² and filled deviation in base units gives quote/base. Both computations are dimensionally consistent. Composing them with another shift of the same responsibility would apply filled inventory aversion twice.

Use one native reservation shift under Static and one centralized shift under the adaptive policies. Keep volatility, spread and normalization inside pricing. Preserve the AS width terms and recompute them whenever normalized Q differs from the precomputed base. Bounded bucket and exact table lookups were benchmarked as alternatives. The cost and accuracy measurements are listed below. No new dependency or first-party unsafe code was introduced.

Positions use i128 base atoms, quantities use u64 base atoms, projection inputs use unsigned aggregate quantity, and price and money retain the Lot 05 and Lot 04 units. With filled position q and outstanding buys B and sells S, the independent endpoints are q+B and q−S. Room is max(0, L−(q+B)) for a buy and max(0, (q−S)−U) for a sell. The projection functions now share checked mixed signed/unsigned arithmetic across the full position range. Exact utilization preserves breaches. The pressure polynomial is monotone and bounded; its marginal slope increases toward the limit. The quantity model floors to the lot grid and minimum notional is checked after normalization. [Mathematics, units, rounding and transition table](../specs/06-inventory-management.md)

## Policies, reservations and execution boundary

| Mode | Behavior |
| --- | --- |
| Static | Base size with directional capacity and native price skew |
| Linear | Linear projected pressure, central skew, directional scaling and configured unwind |
| Nonlinear | Convex pressure with bounded central skew and size response |
| Unwind | Nonlinear response and passive reduction from elevated or critical regimes |

Filled and projected regimes track long and short pressure independently. Critical entry and breach are immediate. Retention uses lower thresholds. Target, desired unwind stop, zero position and hard boundaries have distinct meanings.

A specific eligible order contributes its remaining reservation to atomic amendment sizing. Pending cancels and amendments stay reserved. The recommendation carries the new total with prior executions included. Only the incremental increase consumes unused room. When amendment is unavailable, the repricer cancels, waits and sizes from a new snapshot after confirmation. Multiple live orders are swept oldest first, one per side per evaluation. Existing Lot 04 accounting and reconciliation are authoritative. All quoted unwinding stays passive, and venue execution remains refused by Lot 04.

## Reproduction and expected scenario output

From a clean checkout with the pinned Rust toolchain and cached dependencies:

```sh
cargo run --locked -p mm-app -- --inventory-scenario
cargo test --locked -p mm-engine --test inventory_integration --test inventory_oracle --test order_position_model
cargo test --release --locked -p mm-app --test inventory_allocations -- --nocapture
python3 tools/inventory_oracle.py verify crates/engine/tests/fixtures/inventory-vectors.txt
```

Compare stdout with the golden scenario. Steps 01–07 show neutral, accumulated, outstanding, filled and canceled inventory. Steps 08–09 reserve the larger pending amendment and retain it under uncertainty. Steps 10–16 show critical, breached, reducing and short cases, including passive one-sided quotes. Steps 17–19 show neutral, stale market and reconciliation block. The venue refusal is explicit. Peak absolute quantity is 110,000 atoms and turnover is 350,000 atoms. [Expected output](../../crates/app/tests/fixtures/inventory-scenario.txt)

To reproduce the full workspace check, cross-platform comparisons and benchmark campaign, follow the evidence instructions. The scripted qualification runs the README format, check, Clippy, tests and release commands as well as dedicated allocation, CRC-32C, dependency, lockfile, oracle and capture checks. [Commands and evidence structure](../benchmarks/06-inventory-management/README.md)

## Qualification results

The final workspace passed all 18 scripted checks and 499 Rust tests per platform on Windows x86-64 MSVC and Ubuntu WSL2 x86-64 GNU, using Rust/Cargo 1.91.1. The checks include format, workspace check, Clippy with warnings denied, locked release and benchmark builds, allocator tests, CRC-32C baseline, all three offline scenarios, golden capture verification and independent decode, dependency scan and baseline SHA-256 verification. The Windows build used two Cargo workers after the host exhausted its paging allowance during a wider build. Golden export returned the documented Windows durability status after publishing the file. The independent decoder matched all six records, two snapshots, 30 snapshot values and the capture CRCs on both platforms. [Windows exit statuses](../benchmarks/06-inventory-management/qualification/windows-msvc/summary.txt) · [WSL exit statuses](../benchmarks/06-inventory-management/qualification/linux-wsl/summary.txt)

### Numerical qualification and replay

The independent Python standard-library oracle generated 281 vectors covering exact capacities, projections, utilization, transition boundaries, pressures, skew, sizing, lots, analytics and high-precision model terms. The seeded Lot 04 lifecycle test independently scans every retained order after each randomized transition and compares the reference reservations with both Lot 04 totals and Lot 06 projections and capacity. The existing pricing and accounting oracles also passed on both hosts.

All rational and integer checks matched. The maximum measured relative discrepancy for Avellaneda–Stoikov was 3.977 × 10⁻¹⁶ within the existing 10⁻¹² model tolerance. Two cases differed by one price atom at a ceiling boundary. Both use γ = 10⁻¹⁴ and κ = 2, at Q = 10 and Q = 1,000 quantity atoms, with the high-precision value within 10⁻⁹ atoms of the rounding boundary. They produced identical hardware decisions across the two qualified builds.

The scenario replay was byte-identical across processes and platforms, with scenario fingerprint `047689dc7003886d`, Avellaneda–Stoikov oracle fingerprint `2c758cd3df09b6f5` and legacy pricing digest `5ea7b7a7e1764358`. The complete scenario SHA-256 is `7c8694b8b2d3aeb370e306bab5166373855c4ab022515ad6e69870d384f6edf5`. [Windows determinism log](../benchmarks/06-inventory-management/qualification/windows-msvc/determinism.log) · [WSL determinism log](../benchmarks/06-inventory-management/qualification/linux-wsl/determinism.log)

### Mutation testing

The isolated WSL campaign killed 14 of 14 targeted mutants by test failures. It covered netted reservations, reversed short projection, hidden overflow, equality at the boundary, critical hysteresis, signed rounding, ignored capacity, released pending cancellation, lost amendment reservation, lost partial-fill credit, placement during cancellation, stale size coefficients, bypassed trading blocks and an incorrect analytics interval endpoint. [Mutation results](../benchmarks/06-inventory-management/mutation/linux-wsl/summary.txt)

### Performance and allocation

Each release campaign ran five independent processes, with 5,000 warm-up calls and 10,000 operations per inventory row on an i9-12950HX. WSL ran on logical CPU 0. Windows ran unpinned and its individual timer reported mostly 100 ns increments. The tables below use medians of batch means. Raw per-process results include timer overhead, p50, p95, p99, p99.9, throughput and run-to-run variance. [Windows summary](../benchmarks/06-inventory-management/results/windows-msvc/summary.md) · [WSL summary](../benchmarks/06-inventory-management/results/linux-wsl/summary.md)

| Workload | Order arena history / retained | Windows | WSL |
| --- | --- | ---: | ---: |
| Standalone inventory, varied inputs | Synthetic aggregate sample | 102.29 ns | 94.57 ns |
| Inventory decision incl. sample and analytics | 2 / 2 | 119.39 ns | 107.62 ns |
| Inventory decision incl. sample and analytics | 3,000 / 2 | 115.00 ns | 120.32 ns |
| Inventory decision incl. sample and analytics | 3,000 / 3,000 | 147.12 ns | 106.59 ns |
| Combined, accepted fresh | 2 / 2 | 0.596 µs | 0.561 µs |
| Combined, duplicate | 2 / 2 | 0.477 µs | 0.507 µs |
| Combined, older refused | 2 / 2 | 0.475 µs | 0.501 µs |
| Combined, accepted fresh | 3,000 / 2 | 1.983 µs | 1.901 µs |
| Combined, duplicate | 3,000 / 2 | 1.727 µs | 2.058 µs |
| Combined, older refused | 3,000 / 2 | 1.678 µs | 1.681 µs |
| Combined, accepted fresh | 3,000 / 3,000 | 6.107 µs | 5.998 µs |
| Combined, duplicate | 3,000 / 3,000 | 6.237 µs | 5.811 µs |
| Combined, older refused | 3,000 / 3,000 | 5.902 µs | 5.717 µs |

Inventory work remains constant in order count. Repricing scans the historically occupied arena. At 3,000 retained orders the median p99 for fresh combined work was 10.3 µs on Windows and 10.0 µs on WSL. Release allocation tests measured 0 blocks and 0 bytes on both platforms across 3,999 accepted returns, 4,000 duplicates, the anchor and stale decisions, including fills and cancellation lifecycle changes. Inline storage is 368 B for InventoryEngine (including 176 B of analytics), 1,360 B for InventoryPricingEngine and 2,256 B for its returned report. The timing harness uses 132,000,000 B of prebuilt books and 160,000 B for timing samples. These harness buffers are outside the production engine. [Windows allocation log](../benchmarks/06-inventory-management/qualification/windows-msvc/allocations.log) · [WSL allocation log](../benchmarks/06-inventory-management/qualification/linux-wsl/allocations.log)

For Avellaneda–Stoikov, deterministic recomputation took 18.45 ns on Windows and 16.70 ns on WSL per term. The bucket table took 0.96 / 0.89 ns, used 1,008 B, and substituted-width error reached 116,233.683 price atoms on the sampled workload. The exact table took 1.05 / 0.83 ns and used 400,000 B for the chosen bounded grid. The production policy keeps base terms and uses recomputation on cache misses, with no bucket size approximation. The linear and nonlinear pressure primitives were similar in this campaign. Activate a policy explicitly and use Linear as the initial calibration reference for its constant slope.

### Legacy benchmark regressions

The Lot 05 five-level Avellaneda–Stoikov pipeline using the older-observation workload measured 216.73 ns on WSL versus the archived 221.15 ns. The cached strategy measured 39.31 ns versus 46.80 ns. Lot 04 position increase/reduction measured 14.79 / 22.25 ns versus 18.06 / 22.80 ns in the Lot 05 regression campaign. The 10,000-execution restatement median was 4.06 ms versus the 3.57 ms Lot 04-R3 archive. That cold-path timing was higher in this campaign. These campaigns used different host loads, affinities and pricing/order sample counts, so the timings do not establish causal changes. Accounting, restatement, allocation and replay regressions passed. [Lot 05 baseline](../benchmarks/05-pricing-market-making/results/summary.md) · [Lot 04-R3 baseline](../benchmarks/04-r3-final-safety/results/restatement.md)

## Limits and calibration

- Parameters and benchmark workloads are illustrative. Calibrate inventory objectives and neutral bands, volatility assumptions, price and quantity response, market depth needs and fee inputs before evaluating economic outcomes. The policies are deterministic heuristics.
- A valid midpoint supports position notional and unrealized PnL. The feature makes no estimate of exit cost, fill probability, funding or margin. Unrealized valuation is separate from realized accounting.
- Analytics describe observed exposure duration and require a sample per engine transition. Multiple newly applied fills between samples and restatements mark the segment unavailable. WAC has no FIFO lot history.
- Repricing cost grows with historically occupied slots. Its cancellation sweep trades batch throughput for bounded memory and clear request sequencing. Later execution must revalidate all assumptions against the venue's amendment and cancellation guarantees.
- Qualification is offline on x86-64 Windows and Ubuntu WSL. Live Testnet, Linux bare metal and AArch64 were outside the campaign.

## Technical interview notes

- **Why project each side independently?** Either set of orders can fill without the other, so matching buy and sell quantities can produce both a long breach and a short breach.
- **Why size before pricing?** The Avellaneda–Stoikov risk term and arrival term both depend on Q. Using final lots prevents the model width from referring to a different order than the intention.
- **What can be reused during an amendment?** Only the attributable remaining reservation on the exact amended order. A canceled order still reserves until the venue outcome is authoritative.
- **Why does O(1) inventory coexist with linear pipeline cost?** Lot 04 maintains aggregates incrementally. Repricing still needs to identify individual orders by scanning historically occupied slots.
- **Why distinct actual and potential regimes?** Potential exposure justifies restraint or cancellation, while a fill is required before a reduction direction can reliably unwind the position.

## Acceptance and owner decision

- [x] Checked directional capacity, utilization, symmetry, nonzero targets and boundary behavior.
- [x] Conservative reservations under uncertainty, partial fills and canceled or amended orders.
- [x] Single reservation shift, passive prices, normalized quantity and matching model coefficients.
- [x] Hysteretic replay, advisory unwinding, unchanged accounting and authorization authority.
- [x] Zero steady-state allocations, measured accepted/refused observations and arena occupancy.
- [x] Independent oracles, targeted mutations and Windows/WSL qualification.
- [x] Reproducible scenario, architecture, decisions, documentation and known limits.

**GO for offline Lot 06.** Owner approval gates Lot 07.
