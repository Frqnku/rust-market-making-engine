# Lot 06-R1 — Inventory Safety Hardening

## Findings and corrections

| Hypothesis | Result | Correction or reason |
| --- | --- | --- |
| Quantity tolerance can retain 1,000 buy atoms above a directional position limit admitting 950 | Rejected on the integrated baseline | The directional projection is already breached. Inventory suppression selects cancellation before repricing. The one-atom excess also cancels. An eligible order at equality can remain. |
| Quantity tolerance can retain 1,000 atoms when the strict per-order maximum is 950 | Reproduced | Repricing previously saw only the desired quantity. It now checks the strict remaining cap first and recommends an eligible reducing amendment or a safety cancellation. The 100-atom tolerance still works when the same 50-atom difference is inside the strict cap. |
| Price tolerance can retain a passive order inside the exact dynamic minimum half-spread | Reproduced | The combined path passes the reservation-relative minimum separately and cancels violating confirmed or pending prices. |
| A pending amendment can delay marketability correction | Reproduced | Confirmed and pending prices now receive marketability checks before the integrated pending-amendment wait. A cancellation already outstanding remains reserved. |
| Dynamic clamping can quote below the configured minimum | Reproduced with mixed absolute and relative bounds | Resolve both bounds at the current fair value and suppress if the interval is empty. Clamp remains available for the model and observed-spread components inside that interval. |
| An amendment can draw credit from another or canceling order | Rejected | The unique eligible order's Lot 04 reservation is tied to its ID. Pending cancels and amendments stay in the aggregates. Credit now reads Lot 04's reservation directly. |
| Strict unwind counts worsening orders as future room or reverses a known position | Rejected under the snapshot model | Same-side directional reservations count against the stop. Already excessive reservations cause cancellation and remain counted. |
| Small-gamma Avellaneda–Stoikov rounds the exact real-valued half-spread outward in the two published cases | Rejected | The computed binary64 value rounds to the boundary before the integer ceiling. The model remains approximate. See the numerical audit. |

[Inventory specification](../specs/06-inventory-management.md) · [Pricing specification](../specs/05-pricing-market-making.md) · [ADR 0013](../adr/0013-inventory-management.md)

## Data flow and invariants

1. Lot 04 applies fills, order confirmations and pending requests as the single writer. Position, reserved buy and reserved sell are sampled together. Invalid or unavailable inventory suppresses new exposure.
2. The inventory engine computes independent directional projected endpoints. A hard positional breach or exceeded unwind stop suppresses the relevant side. Pricing adds one reservation shift, sizes down to the lot grid and validates the final passive price and minimum notional.
3. Integrated repricing uses a single retained-order scan. Place spends only fresh directional room. Keep compares the order's reservation against a strict cap before applying optimization tolerances. Amend uses the current order's exact reservation once and submits filled quantity plus desired remaining quantity. Cancel sends no new quantity. Sequential replacement waits for qualified cancellation and recomputes from the new snapshot. The combined pipeline never issues an overlapping CancelReplace.
4. A pending atomic amendment reserves the greater credible quantity. A partial fill reduces the reservation and changes filled inventory in one transition. Terminal reports with missing executions continue to reserve those executions. A pair of recommendations uses separate buy and sell capacity. Consuming successive decisions requires a new state after each accepted action. Recommendations carry no execution authority.

An existing breach can still fill during cancellation or before a reducing amendment takes effect. A corrective amendment adds zero incremental exposure, and a cancellation recommendation releases zero atoms. Hard position and unwind breaches trigger cancellation without credit. Multiple live candidates are swept oldest first, at most one per side per evaluation.

Market freshness, invalidated generations, trading blocks and arithmetic refusal suppress placement and amendment. Safety cancellation remains available. Lot 04 independently refuses venue execution. Freshness and inventory decisions are current-snapshot checks. Venue post-only and reduce-only enforcement belong to future execution design.

## Unwinding

| Mode | Guarantee |
| --- | --- |
| Normal quoting | Independent buy and sell projections respect the configured position interval. An intent can cross zero or the target. |
| Target-directed adaptive sizing | With opposing pressure, room for the direction toward the target stops at the target, clipped to zero if zero lies in the path. A target farther from zero on the same side can increase absolute inventory. |
| Active strict unwind | Only a direction toward the target that reduces absolute filled inventory is eligible. Room ends at the target or zero, whichever is encountered first. The budget counts all same-side reservations and assumes zero benefit from opposite-side fills. At flat inventory, it cannot open a direction. |

A fill already included in the conservative snapshot moves exposure from reservations into filled position. The next evaluation recomputes both endpoints. Pending and uncertain amendments use the Lot 04 reservation bound and may block exposure. Lots round down. Sub-minimum lots and notional suppress the quote. The tests cover both signs, opposite-sign, same-sign and zero targets, changes in position, overshoot by one atom, pending requests and multiple retained orders. An executor cannot promise a live sign-preserving fill based on a stale local snapshot. External position changes, facts not yet applied and non-atomic venue behavior require independent controls including venue-side reduce-only where applicable. Execution stays unavailable.

If applied fills plus desired remaining quantity produce a total outside the venue lot rules, repricing requests cancellation first. Lot 04 can also refuse an action because of a new business block or a request resource limit.

## Avellaneda–Stoikov rounding

For gamma = 10⁻¹⁴, kappa = 2, fair = 100,001, variance rate = 10⁻¹¹ and horizon = 17 s, the 100-digit Decimal oracle finds the following half-spreads in price atoms.

| Q, base atoms | Decimal arrival | Decimal half-spread | Decimal ceiling | Binary64 and its ceiling |
| ---: | ---: | ---: | ---: | ---: |
| 10 | 499999.999999999999987500000 | 500000.000000000000072501700 | 500001 | 500000 |
| 1,000 | 499999.999999999998750000000 | 500000.000000000007250170001 | 500001 | 500000 |

The binary64 spacing at 500,000 is 2⁻³⁴ atoms, about 5.82 × 10⁻¹¹. The positive excess in each exact case is below half that spacing. The small-x arrival term and the summed approximate width each round to 500,000. Applying ceiling to that floating result yields one atom less half-spread, so the raw bid is one atom higher and raw ask one atom lower than the exact formula's ceilings would set.

| Price grid at the oracle center | Model bid / ask, atoms | Exact-ceiling bid / ask, atoms |
| --- | --- | --- |
| BTC perpetual integer exception at this price | 100000000000 / 100002000000 | 100000000000 / 100002000000 |
| Regular 0.1 grid | 100000500000 / 100001500000 | 100000400000 / 100001600000 |
| One-atom grid | 100000500000 / 100001500000 | 100000499999 / 100001500001 |

The two cases underestimate the mathematical width and are less conservative on grids where the normalized quotes differ. They remain passive against the controlled book and do not change quantity or inventory admissibility. Avellaneda–Stoikov exposes a maximum and no configured minimum; the dynamic strategy's exact minimum and the integer passivity checks are independent of this approximation. The model guarantees ceiling of the computed width, subject to its configured cap. It has no proof of a conservative upper rounding of the exact real-valued formula over its parameter domain. This revision keeps the existing kernel and adds vectors below and above the integer and across the BTC and regular grid transitions. [Oracle source](../../tools/inventory_oracle.py)

## Reproduction from a clean checkout

Use pinned Rust 1.91.1, cached dependencies, Bash and Python 3. Run from the repository root.

```sh
export CARGO_NET_OFFLINE=true CARGO_BUILD_JOBS=2
cargo test --locked -p mm-engine --test inventory_integration --test inventory_oracle --test pricing_strategies
cargo run --locked -p mm-app -- --inventory-scenario
python3 docs/benchmarks/06-r1-inventory-safety/reproduce.py lot-06-audit.zip
QUALIFICATION_OUTPUT="$PWD/docs/benchmarks/06-r1-inventory-safety/qualification/linux-wsl" \
  bash docs/benchmarks/06-inventory-management/qualify.sh linux-wsl python3
python3 docs/benchmarks/06-inventory-management/mutate.py linux-wsl \
  --output docs/benchmarks/06-r1-inventory-safety/mutation/linux-wsl
python3 docs/benchmarks/06-inventory-management/run.py linux-wsl --inventory-only \
  --output docs/benchmarks/06-r1-inventory-safety/results/linux-wsl
python3 docs/benchmarks/06-r1-inventory-safety/compare.py
```

In Git Bash on Windows use label `windows-msvc` and pass the native Python executable to the qualification script and the Python commands. In WSL use a target directory on the Linux filesystem. The original reproduction uses the separately delivered Lot 06 audit ZIP and prints four expected baseline failures plus the passing position-bound hypothesis. The final inventory scenario should match the checked-in fixture through two independent processes. Its last line records the fingerprint and result. The qualification script records each command's exit status and the environment. The comparison step requires evidence from both platforms.

The optional `--baseline-inventory /path/to/lot-06-inventory-binary` argument adds a same-session baseline. To rebuild that binary, overlay the original audit ZIP on a disposable copy of the clean checkout and run `cargo bench -p mm-engine --bench inventory --locked --offline --no-run` there. Use the printed inventory executable path. The comparison records whether its binary hash matches the original campaign. The audit package contains source and evidence, so the benchmark executable must be built or obtained locally.

## Mutation evidence

The Ubuntu WSL campaign compiled all 24 mutants and killed all 24 by test assertions. It preserves the 14 baseline mutations and adds 10 for strict size and price tolerance, applied-execution and duplicate reservation credit, credit during cancellation, unwind room, spread rounding, safety throttling, pending marketability and mixed spread bounds. There were zero survivors and zero invalid mutations. [Mutation outcomes](../benchmarks/06-r1-inventory-safety/mutation/linux-wsl/summary.txt) · [Original-code reproduction](../benchmarks/06-r1-inventory-safety/original-reproduction.log)

## Qualification environment

The workspace suite passed 507 tests per platform on Windows x86-64 MSVC and Ubuntu WSL2 x86-64 GNU using pinned Rust and Cargo 1.91.1, two Cargo workers and offline dependency resolution. Python 3.13.2 on Windows and Python 3.10.12 on WSL ran the independent oracles. Format, all-targets check and Clippy evidence was refreshed after the final test and fixture edits. The ignored maintenance test regenerates the golden capture and was skipped. The ordinary capture tests, locked fixture hashes and independent verification qualify the existing capture instead. Live feeds, execution and non-x86 hosts were outside the lot.

All 18 scripted checks passed on each platform. These include formatting, workspace check, Clippy with warnings denied, workspace tests, locked release and benchmark builds, allocator tests, CRC-32C baseline, all three offline scenarios, deterministic replay, independent inventory, pricing and accounting oracles, dependency boundaries, lockfile and golden hashes, and capture decode. The decoder matched six records, two snapshots, 30 values and the capture CRCs. Windows reported its documented directory durability limitation after successfully publishing the diagnostic export. [Windows results](../benchmarks/06-r1-inventory-safety/qualification/windows-msvc/summary.txt) · [WSL results](../benchmarks/06-r1-inventory-safety/qualification/linux-wsl/summary.txt)

The inventory, pricing and order scenarios matched their checked-in output. The inventory replay repeated byte for byte. The inventory scenario fingerprint is `047689dc7003886d`, the pricing replay digest is `5ea7b7a7e1764358`, and the expanded inventory oracle model fingerprint is `70149688acc9d936` on both hosts. The 291 vectors report maximum relative model error of 3.977 × 10⁻¹⁶. Eight rows report an inward ceiling difference, counting the two original parameter sets repeated on three grids. [Cross-platform hashes](../benchmarks/06-r1-inventory-safety/cross-platform.txt)

Release allocation tests measured zero blocks and zero bytes for 3,999 accepted returns, 4,000 duplicate observations, 4,000 strict correction evaluations, the anchor and stale decisions on each platform. Standalone inventory, combined engine and returned report occupy 368 B, 1,360 B and 2,256 B inline. [Windows allocator log](../benchmarks/06-r1-inventory-safety/qualification/windows-msvc/allocations.log) · [WSL allocator log](../benchmarks/06-r1-inventory-safety/qualification/linux-wsl/allocations.log)

## Performance

The existing harness ran five independent release processes per revision on each platform, alternating the original and hardened executables. The original binary matched the archived SHA-256 on both systems. Each row uses 5,000 warm-up calls and 10,000 timed calls for each timing method. Windows ran unpinned and WSL pinned logical CPU 0. The comparison covers standalone and composed inventory decisions, all three observation outcomes at low, released and high retained occupancies, variable-size Avellaneda–Stoikov arrival recomputation, and both strict correction recommendations.

The paired Windows median batch means for the low-occupancy duplicate and older-refused paths rose 7.7% and 8.2%. Their five-run ranges were disjoint, with CV at or below 1.4%. Median p99 stayed 1.4 µs for both paths at the timer's 100 ns resolution. The low fresh-path ranges overlap. The WSL paired pipeline ranges overlap and several CVs exceed 20%, so the WSL data does not resolve a stable latency change. The original binaries were also slower in this session than in the historical measurements, including the timer controls. Historical before-and-after values alone cannot attribute a change to the revision. The arena scan still has the same occupancy-dependent work. [Paired and archived comparison](../benchmarks/06-r1-inventory-safety/comparison.md)

| Platform and strict action | Median batch mean | p99 | Million ops/s | CV |
| --- | ---: | ---: | ---: | ---: |
| Windows amend | 1.262 µs | 1.500 µs | 0.792 | 7.53% |
| Windows cancel | 1.211 µs | 1.400 µs | 0.826 | 1.67% |
| WSL amend | 0.732 µs | 1.172 µs | 1.366 | 21.02% |
| WSL cancel | 0.901 µs | 1.066 µs | 1.110 | 16.34% |

The hardened timer control was 0.730 ns on Windows and 0.611 ns on WSL by median batch mean. Individual timer p50 was 100 ns and 42 ns respectively, included in the latency percentiles. The harness measured a 5,046,272 B trading heap for all three occupancy cases. Its prebuilt books use 132,000,000 B and the sample buffer uses 160,000 B. These are harness and component sizes. [Windows percentiles and throughput](../benchmarks/06-r1-inventory-safety/results/windows-msvc/summary.md) · [WSL percentiles and throughput](../benchmarks/06-r1-inventory-safety/results/linux-wsl/summary.md)

## Acceptance and approval

- [x] Reproduced the baseline defects and corrected them with deterministic regressions.
- [x] Independently checked directional reservations, partial fills, cancellation evidence, rounding, unwind stops and strict repricing.
- [x] Passed Windows and WSL qualification, matched replay outputs, and killed 24 compiled mutants.
- [x] Preserved zero steady-state allocations and recorded paired performance evidence.
- [x] Retained the single writer, locked dependencies, capture format and offline authorization boundary.

**GO for offline Lot 06-R1, subject to human approval.** The approval covers inventory and pricing recommendations under the documented snapshot and model limits.

## Interview notes

- Why can remaining size and reservation differ? Pending larger totals and reported but unapplied fills stay in the reservation because they can still affect local position. Clean eligible orders have no such gap.
- Why compute one endpoint per side? Either side can fill without the other. Independent endpoints bound all interleavings within the model and prevent counting hoped-for offsets.
- Why does cancel leave an existing breach visible? Until evidence arrives, the order can still fill and consumes the same directional budget.
- Why can an inward model error move a quote by a whole tick? A one-atom perturbation that falls on opposite sides of a rounding threshold can select adjacent ticks.
