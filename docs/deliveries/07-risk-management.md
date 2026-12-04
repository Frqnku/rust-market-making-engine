# Lot 07 — Independent risk management delivery

## Summary

The offline execution path now owns and independently qualifies every trading action that reaches the simulation boundary. It commits intent and conservative reservation before returning an opaque, expiring, single-use permit. Emergency cancellation has dedicated rate, request identifier, correlation and journal capacity. Public reconnection, private recovery, accounting, valuation and operator controls have independent evidence requirements. The venue mode cannot issue or consume these permits.

- [Risk specification and complete transition rules](../specs/07-risk-management.md)
- [Architecture decision](../adr/0014-risk-writer-and-permits.md)
- [Qualification commands and raw evidence](../benchmarks/07-risk-management/README.md)
- [Lot 08 integration checklist](../specs/07-risk-gateway-checklist.md)

## Preliminary implementation audit

| Inspected path | Finding and change |
| --- | --- |
| Phase 01 Rust workspace, normalized types and composition | The domain and engine are synchronous and dependency-light. The app owns the clock, protocol adapter and capture. Lot 07 stays in the engine and uses explicit virtual time |
| Lot 02 public source, gate, bounded queue and capture | Queue pressure and transport faults already revoke the gate across backlog. Existing capture input is read-only and carries publication order. The book consumer now conditionally revokes a contextually faulted generation and wakes reconnect. Older or repeated generation opens are refused. Capture bytes are unchanged |
| Lot 03 book acquisition, sequence and freshness | A borrowed view could become stale or revoked after acquisition. Preflight qualifies the current snapshot and exact origin. Consumption validates freshness, generation and state again. The original book defense against a foreign older gate remains tested |
| Lot 04 direct requests and transition plans | `Input::Place`, `Amend`, `Cancel` and overlapping `CancelReplace` mutate the model state. The new execution writer owns a private model and refuses those inputs as facts. It commits an internal prepared transition and hands off only an opaque permit |
| Lot 04 reservations, execution facts and funding | Pending, uncertain and reported-but-unapplied quantities already survive until settlement. There was no aggregate limit notional or retained count by side. These now update inside the same prepare/commit path, including cold restatement. Higher credible pending limits survive terminal reports until missing fills settle |
| Lot 04 request correlation and resources | Pending orders retain request IDs after ordinary ledger eviction. Last-ID reserves already protect cancellation against legacy amendments; the old append-only journal can still fill for all commands. Lot 07 separates the emergency ID range, ledger, journal and bucket while preserving correlation and audit |
| Lot 04 reconciliation and authority | `authorization()` checks placement blocks and mode. Accounting verification and its provenance are separate. Lot 07 requires both eligible trading state and authoritative accounting for quantified losses. Local rollback does not increment the private fact sequence |
| Lots 05, 06 and 06-R1 | Quote intentions, inventory capacity and safety replacements are read-only recommendations. Approximate pricing and strict repricing corrections do not establish hard risk limits. The risk writer recomputes passivity, size, price deviation, reservations and count, and enforces the recommendation's source deadline separately |

The accepted starting point reported 507 Rust tests, 18 platform checks and 24 targeted mutations per platform, a deterministic inventory scenario and zero steady-state allocations. The Windows offline suite ran before implementation. The prior qualification, allocation and timing records and the unchanged release executables were used for regression comparisons. [Lot 06-R1 handoff](06-r1-inventory-safety.md)

## State, actions and failure decisions

| State or condition | Allowed behavior and recovery |
| --- | --- |
| Initializing | Observe and reconcile. An operator activation requires qualified state. Known live orders can be canceled |
| Operational | Authorize individually qualified exposure and cancellation actions |
| Degraded market, account or private health | Refuse quote permits and allow qualified cancellations. Fresh evidence restores its own reason. A new private session requires a fresh authoritative reconciliation |
| Reduce-only on an existing limit breach | Admit only a passive reduction or reducing amendment which preserves every other boundary and worsens no breached dimension. Cancel without crediting its reservation |
| Recovery required | Refuse new quotes while accounting, private continuity or an original Lot 04 obligation remains. Reconciliation and restatement apply their existing authority rules. Cancel through an available lane |
| Manual Halt | Latches immediately. ResetManualHalt clears only that reason |
| Loss/drawdown halt | Latches even if a favorable mark or restatement follows. If enabled, a later reconciliation and explicit loss session restart establish the new baseline |
| Consecutive outcome failure halt | A successful correlated outcome may reset the streak. A later reconciliation and explicit qualified reset clear only the latch |
| Queue loss or fact journal fault | Latches and requires a newly qualified session with the lost interval reconciled. Protected control and emergency resources remain available within their own capacity |

Invalid strategy or inventory output, invalid price and quantity, overflow, disconnections, delayed or duplicate execution facts, missing outcomes, failed reconciliation, excess exposure, loss and rate, collateral insufficiency, queue and journal exhaustion and restart are covered by the failure model. No local risk check can prevent every breach caused by external facts or invalidate an action after the simulator has received it.

Absolute endpoints are q+B and q-S. Price and size use 10^-6 atoms, position uses signed 10^-6 and money uses 10^-12. Outstanding order notional is the per-side sum of worst credible quantity times the highest potentially applied limit. Position notional uses the explicit account mark. Wide exact arithmetic keeps unrepresentable i128 values visible long enough to reject or reduce safely. A quantity-reducing amendment can still increase limit notional or marketability. Reducing-side placements qualify as passive reductions only when the entire projected side cannot cross zero.

The current exact book midpoint is the independent price reference. Order counts, notional, request budgets and optional local collateral are shared across both sides. A one-permit admission sequence sees the preceding action's committed reservation. Side priority alternates by book sequence. Cancellation retains all existing exposure. Sequential replacement requires terminal proof and a separate placement admission.

Fees and funding contribute to net realized and marked PnL. Gross realized, fees, funding, unrealized, total marked, peak and drawdown remain distinguishable. Account equity is a separate observation. Collateral admission uses an illustrative conservative local multiplier and a configured floor. The engine does not model venue liquidation. Integer token credit refills in monotonic nanoseconds with explicit saturation at the burst ceiling. Cancellation and emergency traffic have separate budgets.

## End-to-end lifecycle

1. A recommendation carries book generation, sequence and deadline. Risk independently qualifies the book, private session, accounting, valuation, constraints and financial usage.
2. The single writer prepares the exact order transition and its resource cost. The bounded in-memory journal appends the intent, with a terminal slot reserved. The state transition commits, and only then can a token exist.
3. The simulation consumer moves that token into the same writer. The writer validates its writer identity, action, revision, generation and deadline. The final gate check is immediately before handoff.
4. Expiry or a provably unused token retires the local request using the reserved audit slot. A target fact that arrives first cannot be presented as the outcome of an unsent local intent. An uncertain post-handoff outcome stays reserved. Timed-out cancellations cannot be repeated while pending.
5. The bounded cancellation cursor can scan without public pricing, including after ordinary journal or request exhaustion. It skips pending cancellations. The emergency limit is the remaining quota and local token budget. Its own exhaustion, unavailable transport and process loss require separate handling.
6. Replay re-applies original capacities and evidence, checks restatement audits, intent bindings and terminal transitions, and compares final risk and accounting state.

## Reproduce from a clean checkout

Use the pinned Rust toolchain, native linker and an offline dependency cache. Windows uses the MSVC Rust host and Ubuntu WSL uses the GNU host. On Windows substitute the installed Python executable and the `windows-msvc` label.

```sh
rustc -Vv
cargo -V
cargo fmt --all -- --check
cargo check --workspace --all-targets --locked --offline
cargo clippy --workspace --all-targets --locked --offline -- -D warnings
cargo test --workspace --locked --offline
cargo build --workspace --release --locked --offline
cargo bench --workspace --locked --offline --no-run
cargo run --locked --offline -p mm-app -- --risk-scenario
python3 docs/benchmarks/07-risk-management/qualify.py linux-wsl
python3 docs/benchmarks/07-risk-management/mutate.py linux-wsl
python3 docs/benchmarks/07-risk-management/run.py linux-wsl
```

The scenario exits zero and matches the [frozen output](../../crates/app/tests/fixtures/risk-scenario.txt). It starts at `Initializing`, prices two recommendations, observes committed reservation and one-time handoff, refuses an expired/retired permit, tests strict limits and shared capacity, retains exposure through pending cancellation and uncertainty, then tests market/private invalidation. It ends with sticky loss and manual halt, isolated emergency cancellation, targeted simulated recovery, exhausted intent capacity, exact replay and `VenueUnavailable`. A compiler test rejects attempts to construct or reuse the opaque token.

## Qualification evidence

Both platforms passed 532 Rust tests and all 20 scripted offline checks. The platform logs record Rust and Cargo 1.91.1, offline dependency resolution, four build workers, Windows x86-64 MSVC with Python 3.13.2, and Ubuntu WSL2 x86-64 GNU with Python 3.10.12. The ignored capture-regeneration maintenance test was intentionally skipped. CRC baseline, independent capture decode, every offline scenario, architecture and pinned files are included. The existing golden capture matched 1,311 bytes, 6 records, 2 snapshots and 30 decoded values. Bare-metal, AArch64 and live venue execution are outside this qualification. [Windows](../benchmarks/07-risk-management/qualification/windows-msvc/summary.txt) · [WSL](../benchmarks/07-risk-management/qualification/linux-wsl/summary.txt)

The risk oracle covers 795 exact vectors, with 139 exercised through the real permit and journal writer, including shared notional/count/rate/journal limits and expiration and overflow boundaries. The adversarial lifecycle test scans orders independently after each transition over 24 seeded sequences and verifies reservation, duplicate fill, pending cancellation, uncertain amendment and replay invariants. It combines those lifecycles with alternative permit invalidations from funding, account state, a separate-thread gate revocation, private disconnection, expiration and operator halt. The exact risk vector fingerprint is `5258fc5419415e66`. The risk scenario SHA-256 is `263ca6b56a090955d2ffbb45fdbc0398439e8cdfe450474cf6f3ffe663500ac8`. [Windows determinism](../benchmarks/07-risk-management/qualification/windows-msvc/determinism.log) · [WSL determinism](../benchmarks/07-risk-management/qualification/linux-wsl/determinism.log)

Both campaigns compiled all 24 mutants and detected all 24 with test assertions, with zero survivors and zero invalid mutations. The cases exercise directional netting, early cancellation credit, lost or reused reservation, one-atom limits, stale generation and time, private health, independent halt reasons, post-consumption state, action binding, missing intent/reservation, uncertain outcomes, emergency starvation and simulation authority. The logs identify the assertion that detected each mutation. [Windows mutations](../benchmarks/07-risk-management/mutation/windows-msvc/summary.txt) · [WSL mutations](../benchmarks/07-risk-management/mutation/linux-wsl/summary.txt)

## Performance and allocation

Five independent release processes per workload on each platform ran 10,000 risk samples per row after 1,000 warm-up iterations. WSL ran on logical CPU 0 of an Intel Core i9-12950HX. Windows ran unpinned on the same host. Medians below are across processes. Stateful stage means include their timer overhead. Timer batch medians are 0.22 ns on Windows and 0.24 ns on WSL. Individual timer p99 is 100 ns and 17 ns respectively. Short individual Windows timings are limited by the timestamp increment.

| Workload | Windows mean / p99 ns | WSL mean / p99 ns |
| --- | ---: | ---: |
| Preflight, low occupancy | 210 / 400 | 197 / 240 |
| Preflight, 768 retained | 210 / 300 | 197 / 245 |
| Reserve, journal and issue | 367 / 1,500 | 452 / 1,937 |
| Permit revalidation | 39 / 100 | 37 / 68 |
| Handoff | 141 / 400 | 173 / 1,190 |
| Expire and retire locally | 173 / 300 | 157 / 248 |
| Full pipeline, accepted observation | 1,125 / 1,800 | 1,054 / 1,247 |
| Full pipeline, duplicate observation | 981 / 1,100 | 870 / 1,009 |
| Full pipeline, older observation refused | 479 / 700 | 446 / 529 |

Measured preflight mean ranges overlap for low, released and high retained arenas. The constant-work exposure check uses incremental aggregates, while the emergency cursor is bounded by the requested scan span and historical occupancy. The raw results include position/notional, health, quantity, deviation, terminal phases, post-trade mark/timer, rate, snapshot, kill and scan workloads. They include p50, p95, p99, p99.9, throughput estimates and run variance. No timing includes a transport or durable acknowledgement. [Windows timings](../benchmarks/07-risk-management/results/windows-msvc/risk-summary.md) · [WSL timings](../benchmarks/07-risk-management/results/linux-wsl/risk-summary.md)

The release allocator test measured zero blocks and zero bytes through 4,000 cycles of risk evaluation, market acceptance and discard, permit issue/abandon/expiry, plus initial and emergency handoff on each platform. Prior order, book, restatement, pricing and inventory allocator contracts pass. The writer occupies 8,880 B inline on both hosts. The allocator workload models 7,397,080 B of retained and preallocated heap, including its large journal. The 1,024-slot preflight fixture uses about 2.48 MB modeled heap. Each 10,000-point timing row reserves 160,000 B for the sample vector. These are configuration-specific figures and exclude process RSS and compiler stack frames. [Windows allocator](../benchmarks/07-risk-management/qualification/windows-msvc/allocations.log) · [WSL allocator](../benchmarks/07-risk-management/qualification/linux-wsl/allocations.log)

The paired Lot 06-R1 inventory and pricing pipeline run ranges overlap at the tested sizes on both hosts. WSL registration increased 21.7–34.6% in three occupancy bands (11–13 ns, disjoint ranges). The 90%-occupied partial-fill path increased from 185 to 218 ns on WSL, while the comparable Windows path moved from 294 to 210 ns. WSL near-full acknowledgement rose from 95 to 125 ns. Other disjoint WSL rows include low-depth standalone repricing and the half-occupied reconciliation fault. The incremental notional update adds work to order transitions. The campaign does not attribute every observed difference to that change or establish a portable regression for partial fills. Windows reused the accepted release executables. WSL rebuilt unchanged source from the Lot 06-R1 audit archive. [Windows order comparison](../benchmarks/07-risk-management/results/windows-msvc/paired-order_position.md) · [WSL order comparison](../benchmarks/07-risk-management/results/linux-wsl/paired-order_position.md) · [WSL pricing comparison](../benchmarks/07-risk-management/results/linux-wsl/paired-pricing.md) · [WSL inventory comparison](../benchmarks/07-risk-management/results/linux-wsl/paired-inventory.md)

## Bounds and Lot 08

Replay is an in-memory qualification mechanism. A dropped or ambiguous simulation handoff must be tracked until a timeout, outcome or reconciliation is delivered by the offline driver. A restart remains held until qualified activation. Exposure permits can be revoked while resident, but the boundary cannot recall an already handed-off message. Emergency resources are finite, and the guarantee assumes a retained target without a pending cancellation and an available owner and consumer. Cold evidence processing can allocate under the existing recovery and fact-byte budgets. No venue formula, signing, durable intent or network execution was introduced. [Lot 08 checklist](../specs/07-risk-gateway-checklist.md)

## Knowledge transfer

- Explain why a netted reserve allows one side to exceed its limit when the opposite side does not fill.
- Walk through an amendment changing both price and quantity after a partial fill. Identify the shared cumulative quantity assumption, the attributed credit and why acknowledged price cuts may retain a higher bound.
- Explain the distinction between an applied fill, a terminal cumulative report, a reserved action and handoff uncertainty.
- Explain why fresh public data, reconciled private state and loss-session recovery have distinct authority and cannot clear one another.
- Show where an authenticated durable acknowledgement and exchange-side post-only or reduce-only constraints belong, and why atomicity ends at the local handoff.

## Acceptance and approval

- [x] Independent typed checks reject unsafe strategy and inventory proposals on the sole simulation handoff path.
- [x] Exact directional, notional, count and collateral budgets account for prior and pending actions, including amendments and unapplied fills.
- [x] The journal and authoritative order plan commit before a permit. The exact action is single-use, deadline-bound and revalidated against live state.
- [x] Uncertain outcomes retain reservations. Protected emergency cancellation resources were exercised through ordinary journal and identity exhaustion.
- [x] Kill and recovery reasons are deterministic, scoped to their evidence and preserved in replay. Simulated evidence cannot authorize venue execution.
- [x] Independent vectors, scanning lifecycle model, mutation tests, cross-platform fingerprints and allocator evidence qualify the offline contract.
- [x] Windows and WSL builds, offline checks and release benchmarks passed. Measured costs and offline boundaries are recorded.
- [x] The specifications, ADR, expected scenario, Lot 08 checklist and manifest-verified archive are delivered.

**GO for human approval of Lot 07 offline operation. NO-GO for venue-connected execution.** Lot 08 integration and separate qualification are required before the venue can receive an order.
