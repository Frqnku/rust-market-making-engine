# Lot 07-R1 — Risk recovery and authorization safety

## Scope and pre-change audit

Lot 07-R1 adds an offline continuity protocol while preserving single-writer reservation ownership and the simulation-only handoff. The accepted Lot 07 baseline was 532 tests, 20 checks, 24 detected mutants and 795 independent exact vectors per platform. The baseline mutation, qualification and performance evidence remains in the original lot. [Lot 07 delivery](07-risk-management.md)

| Hypothesis | Finding |
| --- | --- |
| Queue and fact journal faults can resume in the old writer | They were intentionally terminal in Lot 07. The public constructor bootstrapped empty state and provided no custody transfer for outstanding orders or halt reasons. A fresh constructor is still a new empty simulation. R1 now transfers authority and preserves continuity in process |
| Evidence collected in an older private session can qualify the next one | Confirmed. Session changes dropped qualification without fencing the Lot 04 evidence sequence. Four regression cases reproduce on the original code, including this evidence relabeling case |
| A known old duplicate should not revoke current authority | Confirmed. The old branch dropped qualification for every mismatched envelope. Exact proven duplicates now remain audit facts without changing financial state or invalidating current authority |
| Ordinary current reconciliation can hide an unresolved stale financial fact | Confirmed. Returning a session mismatch dropped the claim from the risk gate. An equal-to-local snapshot could restore authorization without resolving the financial interval. Ambiguous packets now create a private-history hold and require a fresh qualified restatement |
| Cancellation can hand off after a private transport epoch change | Confirmed. Cancellation revalidation checked target identity, request and expiry but no private epoch. It now requires the bound private epoch. Cancellation can still proceed through a loss halt or public feed revocation |
| Public shutdown can appear as a book fault | Final WSL testing exposed the race in the original Lot 07 gate. The source interpreted any revocation as `InvalidInput`, including shutdown revocation published before the stop signal. The adapter now signals contextual faults separately. The source waits for the cause after plain eligibility revocation and preserves the existing capture end reason |
| Expiry or a foreign permit can retire another action | Rejected. Writer brand, journal intent identity and the prepared request boundary prevent it. Exact expiry, dropped and abandoned permits, wrong-writer collision and reservation retention after handoff are tested |
| Order transitions underestimate the existing limit-notional bound | Rejected within the atomic-amendment model. An independent retained-order scan matches the incremental quantity, notional and count under quantity-only, price-only, mixed, partial, uncertain, rejected, pending cancellation and terminal/missing-execution paths. The cold restatement candidate now verifies all three aggregate dimensions against its own scan |
| Ordinary traffic or replacement replenish emergency resources | Rejected. The independent identifier range, correlation ring, journal and rate bucket retain their state. The signed maximum identifier, rate-limit boundary and exhaustion are exercised together |

[Original Lot 07 risk reproduction](../benchmarks/07-r1-risk-safety/baseline-reproduction.log) · [Initial pre-change assertions](../benchmarks/07-r1-risk-safety/original-reproduction.log) · [Original shutdown race reproduction](../benchmarks/07-r1-risk-safety/shutdown-original-reproduction.log)

## Recovery contract

1. A queue fault or a refused fact append latches its specific reason and fences the private-evidence sequence. Fresh quotes, an account refresh, a private reconnect, an unrelated operator reset and an ordinary reconciliation cannot clear the hold.
2. Call `reconstruct(now)` on the single owner. It validates monotonic time and mode, checks the configured continuation count and reserves memory for a fact segment. If that fails, the incumbent state is unchanged and remains held. The original journal stays intact. The replacement marker, new writer identity and private fence are replayed in order.
3. An unconsumed grant first receives its reserved terminal record and is retired under proof that it was never handed off. Already handed-off requests stay in the same order and request stores. Positions, reservations, uncertain cancellations and amendments, applied executions/funding, deduplication, verification records, all existing risk reasons, peak/baseline, request counters, rate budgets, instrument and trading session remain with the writer. Private qualification and the old account observation are invalidated.
4. Connect a newer private session and refresh account data. Obtain authoritative lifecycle facts for any still-uncertain outcomes. Begin a new recovery boundary and provide complete, ordered simulated history with declared counts, open orders, cumulative executions, position, fees and funding. Repeat evidence collection if any intervening fact or fault fences that boundary. Internally validated, stale, obsolete or incomplete evidence is refused.
5. The successful current-session restatement settles only the continuity reasons it covers. Other trading and risk obligations retain their separate authority rules. Clear any manual and permitted loss or execution-failure latches explicitly and activate against fresh qualified market, private and account observations. Exposure and emergency attempt budgets remain finite and retain their spent counts.
6. If another fault occurs during recovery, the evidence is fenced again. The default configuration allows one extra fact segment per risk session. An operator can configure more up front, within record and heap bounds. With no continuation left the writer stays held. A crash or process loss is a different condition and requires durable reconstitution before venue use.

The alternatives were a privileged in-place fault reset, an empty new session and an unbounded rolling audit. A reset would lack financial evidence, an empty session would lose the ledger, and an unbounded journal would remove the local resource limit. The bounded in-process authority transfer keeps the original risk and trading configuration and high-water marks. [Revised specification](../specs/07-risk-management.md) · [ADR amendment](../adr/0014-risk-writer-and-permits.md)

## Permit retirement

| Transition | Transmission and authoritative effect |
| --- | --- |
| Issued and unused | The intent and reservation are committed. The opaque token is the only handoff credential. One terminal slot is reserved |
| Rust token dropped | The authoritative state stays as it was. Explicit reap at expiration or later invalidation records disposition and retires only the unused intent |
| Explicit abandonment or deadline equality | Record one terminal disposition before local retirement. Expired and abandoned requests retain their consumed identity, rate and audit budget. Unsent cancellation retires the request while keeping the order reservation |
| Valid-clock consumption refuses its own grant | Record refusal then retire the matching unsent reservation. A wrong writer or intent leaves the active grant unchanged. A clock-regressed call leaves cleanup to a valid-clock operation |
| New current target fact, fill, private epoch, public generation or kill switch | Exposure is held until the applicable validity checks or a known-unsent terminal record retire it. A matching cancellation can survive public revocation and partial fills, subject to private epoch and live order identity |
| Writer replacement | Retire the only resident unsent grant using its terminal slot. Rotate writer identity while retaining earlier journal ordinals and handoffs |
| Successful handoff, timeout or delayed outcome | Record handoff once. Authoritative Lot 04 facts alone settle or change remaining exposure. An ambiguous timeout never uses local unsent retirement |

Obsolete evidence packets cannot retire another action or requalify a session. Unverified financial and lifecycle packets are retained for audit as hints and denied entry to the trading ledger. An exact remembered economic duplicate with compatible proven identities is recognized without reapplication. A genuine delayed fill can be imported through a current authoritative restatement, including its fee, identity and corresponding reduction in reserved quantity.

## Notional and emergency boundaries

Uncertain amendments reserve the highest credible limit against the largest plausible unsettled remaining quantity. Terminal reports preserve the high price while cumulative reported but unapplied fills remain. Rejecting an amendment based on current authoritative evidence removes only its speculative terms. A pending cancellation grants no exposure credit. Arithmetic failures cannot create admissible capacity. Quantities, wide unsigned notionals and retained counts are validated through restatement and the independent seeded lifecycle scan.

The emergency window is the remaining intersection of the emergency token bucket, unique identifiers and audit attempts. A single terminal record per attempt always remains available after issuance, even when the fact lane is full. A canceled or otherwise terminal order settles only from qualified facts. A cancellation already pending cannot be planned again. Exhausted capacity remains visible after replacement. Token refill follows elapsed monotonic time. The future venue adapter must supply independent transport, durable acknowledgement, outcome deadlines and continuity evidence. [Lot 08 checklist](../specs/07-risk-gateway-checklist.md)

## Reproduction and qualification

From a clean source checkout use pinned Rust 1.91.1, the native linker and an offline Cargo cache. The paired benchmark and original reproduction use the included `lot-07-audit.zip` at the repository root.

```sh
python3 docs/benchmarks/07-r1-risk-safety/reproduce-original.py
python3 docs/benchmarks/07-risk-management/qualify.py linux-wsl --output docs/benchmarks/07-r1-risk-safety/qualification/linux-wsl
python3 docs/benchmarks/07-r1-risk-safety/mutate.py linux-wsl
python3 docs/benchmarks/07-r1-risk-safety/run.py linux-wsl
cargo run --locked --offline -p mm-app -- --risk-scenario
python3 docs/benchmarks/07-r1-risk-safety/package.py
```

On Windows use the installed Windows Python and `windows-msvc` for the label and qualification output directory. The old-source reproduction expects four assertion failures and a successful compilation. The new scenario must match the [golden transcript](../../crates/app/tests/fixtures/risk-scenario.txt). It shows both continuity faults, a held ordinary reconciliation, an authorized writer replacement after restatement, unchanged exhausted quote attempts and exact replay.

## Automated evidence

Windows x86-64 MSVC and Ubuntu WSL2 x86-64 GNU each passed 543 Rust tests and all 20 scripted offline checks under Cargo and Rust 1.91.1. The capture-regeneration maintenance test remains intentionally ignored. The final gate preserves the dependency direction, pinned lockfile and previous golden capture, CRC baseline, original offline scenarios and all four numerical oracles. Independent capture decode matched 6 records, 2 snapshots and 30 values. The unchanged risk numerical fingerprint is `5258fc5419415e66` across 795 exact vectors. The R1 risk transcript SHA-256 is `da76dea5df8f62baa83d5531ddebcc511a918443d410b37038510619282f382d`. The builds and tests used an offline dependency cache. Bare-metal, AArch64 and live venue execution were outside qualification. [Windows checks](../benchmarks/07-r1-risk-safety/qualification/windows-msvc/summary.txt) · [WSL checks](../benchmarks/07-r1-risk-safety/qualification/linux-wsl/summary.txt)

Both platforms compiled and detected all 35 mutants with assertions. The original 24 cases are preserved. The new cases exercise premature queue/journal recovery, stale evidence, old permit reuse, loss and uncertain reservation preservation, repeated retirement, cancellation expiry, missing terminal records, emergency lane diversion and uncertain amendment notional. There were zero survivors and zero invalid mutations. The mutation campaign exercises the risk engine. The public shutdown fix is covered by the dedicated source regression and the workspace capture-session tests. [Windows mutations](../benchmarks/07-r1-risk-safety/mutation/windows-msvc/summary.txt) · [WSL mutations](../benchmarks/07-r1-risk-safety/mutation/linux-wsl/summary.txt)

## Allocation and benchmark method

The paired campaign builds the accepted Lot 07 sources from their audit archive. It alternates five independent release processes per revision with a 1,000-iteration warm-up. Risk measurements use 10,000 steady-state samples and 1,000 samples per cold row. Windows measurements are unpinned. WSL uses a fixed logical CPU. Reported throughput describes the local workload. Stateful stage means include the measured per-sample timing overhead. There are no disk acknowledgements or network handoffs in these workloads.

Release instrumentation on both platforms measured zero blocks and zero bytes through 4,000 steady-state risk cycles. The writer is 8,928 B inline, versus 8,880 B in Lot 07. The allocator workload models 7,781,864 B of heap for the enlarged records and configured stores. A small empty-account replacement used two cold allocations totaling 254,336 B and retained 278,856 B of modeled heap. Its subsequent empty authoritative restatement used 20 cold allocations totaling 27,040 B and retained 279,512 B. These are fixture values. They exclude process RSS and stack frames. The original book, order, restatement, pricing and inventory release allocation contracts remain part of the platform gate. [Windows allocator](../benchmarks/07-r1-risk-safety/qualification/windows-msvc/allocations.log) · [WSL allocator](../benchmarks/07-r1-risk-safety/qualification/linux-wsl/allocations.log)

| Workload, low occupancy | Windows mean / p99 ns | WSL mean / p99 ns |
| --- | ---: | ---: |
| Preflight | 220 / 300 | 224 / 307 |
| Reserve and issue | 356 / 600 | 427 / 1,586 |
| Revalidate | 46 / 100 | 41 / 79 |
| Consume | 156 / 400 | 200 / 1,258 |
| Abandon | 202 / 500 | 140 / 210 |
| Expire and retire | 241 / 500 | 166 / 253 |
| Post-trade mark | 136 / 500 | 95 / 186 |
| Post-trade timer | 105 / 400 | 71 / 117 |
| Emergency scan | 100 / 200 | 93 / 150 |
| Pricing, inventory and risk, accepted | 1,156 / 1,700 | 1,098 / 1,635 |
| Pricing, inventory and risk, duplicate | 1,055 / 1,100 | 941 / 1,961 |
| Pricing, inventory and risk, older refused | 493 / 700 | 485 / 862 |
| Writer replacement | 10,083 / 54,100 | 128 / 165 |
| Empty recovery restatement | 2,154 / 3,300 | 1,690 / 2,725 |

Values are medians across the five processes. The individual timer p99 was 100 ns on Windows and 19 ns on WSL. The paired preflight, permit and complete pipeline ranges overlap on both platforms. WSL kill-switch activation moved from 83.5 ns to 183.2 ns median mean with disjoint ranges. Its p50 moved from 82 to 86 ns and its p99 from 105 to 1,298 ns. Windows ranges overlap for that row. The timings show an increased WSL tail in this workload and do not isolate its cause. Windows cold replacement was variable, with a 50.49% coefficient of variation across process means. It includes reserving and possibly moving accumulated journal storage. The empty restatement fixture does not estimate tail latency for large histories. Per-process p50, p95, p99, p99.9, means and throughput are recorded in the CSV outputs. [Windows results](../benchmarks/07-r1-risk-safety/results/windows-msvc/risk-summary.md) · [WSL results](../benchmarks/07-r1-risk-safety/results/linux-wsl/risk-summary.md) · [Windows pair](../benchmarks/07-r1-risk-safety/results/windows-msvc/paired.md) · [WSL pair](../benchmarks/07-r1-risk-safety/results/linux-wsl/paired.md)

## Operational boundary and interview notes

Explain the difference between the writer epoch, private transport session, public feed generation and trading session. Walk an unconsumed cancellation and a handed-off uncertain cancellation through the same replacement and identify the different terminal proofs. Explain why matching local totals cannot settle an unobserved financial interval. Identify why a private hint stays outside an automatic retry queue. Describe where durable intent and private transport evidence would be required to recover after process loss.

## Acceptance and approval

- [x] Reproduced the four risk defects on the prior source and the adjacent public shutdown race on the unchanged adapter. Added deterministic regressions for each.
- [x] Writer replacement preserves exposure, uncertain outcomes, identities, accounting, independent halts and finite emergency budgets. A fenced restatement and explicit activation are required before new exposure resumes.
- [x] Obsolete private messages and exact duplicates follow distinct rules. Qualified recovery imports genuine delayed facts once.
- [x] Permit expiry, abandonment, old-writer refusal and terminal replay remain valid under journal exhaustion. The independent model checks both sides' quantity and notional through recovery.
- [x] Windows and WSL passed the complete offline gate. Both platforms detected all 35 mutants and preserved zero measured steady-state allocations.
- [x] Paired and cold measurements, source, reproduction steps and platform evidence are included in the manifest-verified archive.

**GO for human approval of Lot 07-R1 offline operation. NO-GO for venue-connected execution.** Durable recovery and authenticated venue integration remain Lot 08 work.
