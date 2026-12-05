# Lot 08-B4 recovery and emergency capacity

## Scope

Lot 08-B4 corrects the two availability defects that Lot 08-B3 left open and makes the manual halt durable:

- **D2.** Recovery after risk fact exhaustion.
- **D3.** WAL byte accounting at admission, so ordinary exhaustion cannot disable protected records.
- **D4.** Manual halt durability states.

It preserves the Lot 08-B3 D1 correction (ordinal integrity after a refused append) and requalifies the runtime offline on Windows and Linux (WSL2) from one source tree. The design is recorded in [ADR 0018](../adr/0018-recovery-and-emergency-capacity.md).

The following stay out of scope:

- Lot 08-C and private Hyperliquid data qualification
- live Testnet and mainnet execution
- wallets
- group commit and WAL compaction
- strategies, paper trading and the dashboard

No credentials were used, no signed action was submitted, and the market-data capture format is unchanged. No dependency was added and `Cargo.lock` is unchanged.

## Starting state

Lot 08-B3 demonstrated two defects with audit probes. Both are reproduced again in this lot by the unchanged B3 probes on the B3 source snapshot ([Windows](../benchmarks/08-b4-recovery-emergency-capacity/probes/windows-msvc/probes-b3-original.log), [Linux](../benchmarks/08-b4-recovery-emergency-capacity/probes/linux-wsl/probes-b3-original.log)):

- **D2.** With the Lot 07 fact segment full, P2 reopen fails with `Err(Risk(JournalFull))`. In P5 each timeout appends a response frame that the risk writer refuses, so the handoff stays in flight.
- **D3.** In P2b an ordinary record over the byte quota faults the journal worker. The halt and the emergency cancellation that follow return `Faulted`.

A manual halt was latched only when its record was applied and was reported only as accepted.

## Implementation

| File | Change |
| --- | --- |
| [execution_journal.rs](../../crates/app/src/execution_journal.rs) | Admission ledger, `Budget`, typed refusals, follow-up `Reservation`, protected floor and slot, ledger rebuild on reopen, ledger and lifecycle tests, seeded admission trace |
| [execution_runtime.rs](../../crates/app/src/execution_runtime.rs) | Record bounds, risk preflight before every journaled event, all-or-nothing recovery plan, `RecoveryHeld`, halt latch on replay, reservation restore for recovered lifecycles |
| [driver.rs](../../crates/app/src/execution_runtime/driver.rs) | Reservations through the lifecycle, `HaltDurability`, immediate halt latch, deferred halt flush, fail-closed halt state |
| [risk.rs](../../crates/engine/src/risk.rs), [permit.rs](../../crates/engine/src/risk/permit.rs), [config.rs](../../crates/engine/src/risk/config.rs), [monitor.rs](../../crates/engine/src/risk/monitor.rs) | Outcome and restart reserves, `Preflight`, `reconstruction_preflight`, `recovery_reserves`, snapshot fields |
| [recovery_tests.rs](../../crates/app/src/execution_runtime/recovery_tests.rs) | New B4 recovery, admission, halt, crash-checkpoint and capacity tests (1,520 lines) |
| [execution_scenario.rs](../../crates/app/src/execution_scenario.rs), [benches/execution.rs](../../crates/app/benches/execution.rs) | Configuration and API adaptation only |

### D2: recovery capacity in the risk writer

The Lot 07 risk journal now holds two reserves that ordinary facts cannot consume:

- **Outcome reserve.** Finishing a grant as `Handoff` or `PossibleHandoff` reserves one outcome record. Exactly one correlated `TransportUnknown`, or a `TransportAnswer` that only answers, consumes it. A response with no reserved record is invalid.
- **Restart reserve.** `JournalLimits::restarts`, default 16 per session. Writer reconstruction does not renew it. The preallocated record capacity now counts three records per attempt plus the restart reserve.

`RiskEngine::preflight` classifies an event as `Accept`, `Fault` or `Refuse` without changing state. The runtime journals an event only when preflight does not refuse it. A refused response therefore never reaches the WAL.

Reopen builds a `RecoveryPlan` before it writes. The plan:

1. checks one reserved outcome per unanswered handoff and one restart record;
2. encodes every recovery record;
3. restores the follow-up reservations of recovered lifecycles;
4. checks the protected WAL room for those records.

If any check fails, reopen returns `Error::RecoveryHeld` with `Reservations`, `Wal`, `RestartReserve` or `OutcomeReserve`, and the file is unchanged. Repeated attempts on a held session do not grow the file. Recovery turns an unanswered handoff into an unknown outcome with its exposure retained. It never resolves uncertainty to make reconstruction succeed.

### D3: admission-time WAL accounting

The writer charges bytes synchronously before it assigns an ordinal. The ledger keeps `used` and `reserved` per lane with checked arithmetic.

| Budget | Ceiling |
| --- | --- |
| `Ordinary` | Ordinary quota |
| `Emergency` | Emergency quota |
| `Control` | Control quota minus `Limits::protected_bytes`, and one queue slot fewer |
| `Protected` | Whole control quota and every control slot. Halt, queue fault, revocation, reconstruction, retirement, restart and shutdown |

An admitted intent reserves its marker, response and unsent retirement with fixed bounds. The bounds cover the measured maxima (`record_bounds_cover_maximal_encodings`):

| Record | Bound (payload bytes) | Largest measured encoding |
| --- | ---: | ---: |
| Intent | 704 | 649 |
| Marker | 384 | 374 |
| Response | 240 | 225 |
| Unsent retirement | 96 | 87 |

Each part is consumed or released exactly once. A second release or a consumption of a released part fails with `Invariant` and leaves the ledger unchanged. `Quota(budget)` and `Backpressure(lane)` are recoverable refusals: they assign no ordinal, leave the worker healthy and consume no protected capacity. A worker-side quota refusal means the two accounts disagree. It is treated as an invariant violation and faults the worker, which preserves D1. The WAL stays one file with one global order. Reopen rebuilds `used` from the file.

### D4: manual halt durability

`try_halt` sets the in-memory latch before anything is queued. The latch refuses ordinary proposals and activation at once. Emergency cancellation stays available. The state is reported as `HaltDurability`:

| State | Meaning |
| --- | --- |
| `Inactive` | No manual halt |
| `AppliedUnqueued` | Latched; the control lane was full. The writer queues it again on each turn |
| `PersistencePending(n)` | Latched; record `n` queued, receipt not yet verified |
| `Durable(n)` | The receipt for exactly record `n` was verified |
| `PersistenceFailed` | Latched; admission or the worker failed. The process stays held |

No fsync runs on the writer. Replay restores the latch from a durable halt record. Restart never activates. Only an explicit `ResetManualHalt` clears the latch, after the halt record is queued, and activation then needs its own command.

## Decisions and trade-offs

- **Reserves instead of write-after-accept alone.** Preflight alone would stop repeated growth but leave a fact-exhausted session unrecoverable. The reserves cost three preallocated records per attempt plus 16 restart records.
- **One WAL with budgets instead of one file per lane.** Separate files isolate bytes but lose the single global order that defines replay.
- **Fixed follow-up bounds.** Each open lifecycle holds up to three bounded follow-ups, which reduces the ordinary room. The bounds leave 9 to 55 bytes of margin over the largest encodings and are checked by a test.
- **Held state instead of degraded recovery.** When the restart reserve is spent, reopen is held explicitly and the WAL does not grow. This lot defines no procedure that leaves that state; it is deliberately terminal for the session.
- **Equivalent mutation.** Removing the reset guard for an unqueued or failed halt is equivalent. An unqueued halt implies a full control lane, so the reset is refused with `Backpressure`. A failed halt implies failed admission, so the reset is refused with `Faulted`. The guard stays as an explicit precondition. The justification is recorded in [mutate.py](../benchmarks/08-b4-recovery-emergency-capacity/mutate.py).

## End-to-end data flow

1. The writer validates a proposal and runs the risk preflight.
2. It admits the intent in the WAL ledger, reserving the three follow-ups, and only then predicts the ordinal and queues the record.
3. The journal worker writes and synchronizes, then replies.
4. The writer verifies owner, ordinal, kind, lane and bytes, runs signing on the signer worker and queues the marker against its reservation.
5. After the marker receipt, the final Lot 07 check runs and the transport `try_send` hands off. Finishing the grant reserves one risk outcome record.
6. The response, a timeout `TransportUnknown` or an unsent retirement consumes its reserved part and the outcome reserve.

An ordinary refusal stops at step 2 with no ordinal and no record. A halt sets the latch before step 2 and uses the `Protected` budget. On reopen the WAL is replayed, the ledger is rebuilt and the recovery plan is checked. The recovery records are then written in one batch ending in `RecoveryComplete`, or reopen returns `RecoveryHeld` and writes nothing.

## Testing

### Independent model

[model.py](../benchmarks/08-b4-recovery-emergency-capacity/model.py) does not call production code. It:

- replays the 16 seeded Rust admission traces (3,200 steps) step by step and compares every line and the reopened ledger;
- checks the recovery reserves (6 cases), the halt machine (6,561 paths), the crash checkpoints (17 images), 4,000 seeded scenarios and 12 boundary cases.

Result on both platforms: `b4_model trace_steps=3200 quota_refusals=918 lifecycles=197 consumed=290 released=301 recovery_cases=6 crash_images=17 seeded_scenarios=4000 refusals=129132 held_sessions=4000 halt_paths=6561 boundary_cases=12 result=match`.

### Crash checkpoints

`forced_process_termination_preserves_b4_invariants` runs a child process that terminates at 14 checkpoints: `admission_reserved`, `intent_written`, `marker_durable`, `outcome_durable`, `protected_admission`, `unknown_after_exhaustion`, `recovery_written`, `halt_unqueued`, `halt_enqueued`, `halt_written`, `halt_synced`, `halt_confirmed`, `reset_confirmed` and `restart_fenced`.

- **Process crash.** The image keeps every written byte.
- **Power loss.** For `intent_written` and `halt_written`, a second image keeps only the synchronized prefix. A third image cuts between two recovery records.

Every image is reopened twice. The checks are:

- the runtime is not operational and activation is off;
- the emergency budget is not replenished;
- no outcome reserve is outstanding and nothing is in flight;
- the next client identity is above the exposed one;
- the carried state is identical across the two reopens;
- the second reopen appends exactly one `RecoveryComplete`.

The halt cuts behave as specified. Before its receipt a halt is reported `PersistencePending` and never `Durable`. A halt that was only enqueued or only written is absent after a power loss, so restart reports `Inactive`. The runtime is still held, because restart never activates. From `halt_written` on, the process image restarts `Durable`, and the latch is restored. `reset_confirmed` restarts `Inactive`, because the reset is durable.

### Mutation testing

[mutate.py](../benchmarks/08-b4-recovery-emergency-capacity/mutate.py) applies each mutant to a scratch copy and runs the named test filter. A mutant counts as detected only if the tests compile, run and report `test result: FAILED`. A compile failure would be `INVALID`; none occurred.

| Campaign | Cases | Windows | Linux |
| --- | ---: | --- | --- |
| Inherited B2 execution | 26 | 26 detected | 26 detected |
| Inherited B3 (D1) | 1 | 1 detected | 1 detected |
| New B4 | 19 | 19 detected | 19 detected |
| Inherited Lot 07-R1 risk | 35 | 35 detected | 35 detected |

The new mutants cover:

- **D3:** general control using the protected floor or the last control slot, ordinary admission charged to the emergency lane, a missing follow-up reservation, premature reservation release, double release, an ordinal assigned after a refused admission, and an ordinary quota refusal that faults the worker.
- **D2:** an outcome reserve not granted, a recovery record written before acceptance, concurrent uncertainty lost at restart or during reconstruction, emergency budget replenished by reconstruction or restart, and the restart reserve renewed by reconstruction.
- **D4:** a halt reported durable before its receipt, the latch applied late, a failed halt reported pending, and the latch lost on replay.

One B2 mutant, `automatic_startup_activation`, had to be re-anchored, because B4 moved the end of the non-legacy reopen. Its first anchored run survived on Linux: the only activation assertion was in a legacy-path test. The B4 crash checkpoint test now asserts that every reopened image is not activated, and the mutant is detected on both platforms. `reset_with_unqueued_halt` was classified equivalent (see [Decisions and trade-offs](#decisions-and-trade-offs)) and replaced by `failed_halt_reported_pending`. [Windows execution](../benchmarks/08-b4-recovery-emergency-capacity/windows-msvc/mutation-execution/summary.txt) · [Linux execution](../benchmarks/08-b4-recovery-emergency-capacity/linux-wsl/mutation-execution/summary.txt) · [Windows risk](../benchmarks/08-b4-recovery-emergency-capacity/windows-msvc/mutation-risk/summary.txt) · [Linux risk](../benchmarks/08-b4-recovery-emergency-capacity/linux-wsl/mutation-risk/summary.txt)

### Audit probes

[run_probes.py](../benchmarks/08-b4-recovery-emergency-capacity/probes/run_probes.py) appends the probes to a scratch copy of the runtime tests. The unchanged Lot 08-B3 probes run on the B3 source snapshot. [b4_probes.rs](../benchmarks/08-b4-recovery-emergency-capacity/probes/b4_probes.rs) is the same file with P3 and P4a rewritten, because both asserted B3 behaviour that B4 removes. It runs on the final source. Results, identical on both platforms:

| Probe | B3 source, B3 probes | B4 source, B4 probes |
| --- | --- | --- |
| P2b, ordinary WAL quota | `refusal=receipt:Journal(Faulted)`; halt and emergency admission `Faulted` | `refusal=offer:Journal(Quota(Ordinary))`; halt `Ok`, emergency admission `IdentityRefillPending`, one order retained on reopen |
| P5, fact exhaustion with an unanswered handoff | Timeouts and reopens `Risk(JournalFull)`; still in flight; each reopen appends a `Response` | First timeout `Ok`, then one uncertain order; reconstruction `Ok`; each reopen appends only `RecoveryComplete` |
| P2, fact exhaustion at rest | Reopen `Risk(JournalFull)` | Reopen `Ok` |
| P3, refused append | Disk ends at 112, later receipts `Faulted`, reopen `Ok` (D1) | Overflow refused with `Quota(Ordinary)` before an ordinal; the next halt takes 113, disk ends at `(113, Halt)`, receipt `Ok`, reopen `Ok` |

[B3 original, Windows](../benchmarks/08-b4-recovery-emergency-capacity/probes/windows-msvc/probes-b3-original.log) · [B4, Windows](../benchmarks/08-b4-recovery-emergency-capacity/probes/windows-msvc/probes-b4.log) · [B3 original, Linux](../benchmarks/08-b4-recovery-emergency-capacity/probes/linux-wsl/probes-b3-original.log) · [B4, Linux](../benchmarks/08-b4-recovery-emergency-capacity/probes/linux-wsl/probes-b4.log)

## Qualification results

Both platforms ran the same source tree. Its SHA-256 over `Cargo.toml`, `Cargo.lock`, `rust-toolchain.toml`, `crates/` and `tools/` (189 files) is `70a8811256b9070ddc509718f3fff44e0ca9fc9279aa16f1b51dcb9c73aaa04d`. `Cargo.lock` is `a0bd0ca8d30b96929ec9f8cb1cdb7c56d07bb45db4bf407f01951b093941abae`, unchanged. The WSL workspace was copied to `~/mm-08-b4`, and its digest was checked before the run. The evidence was copied back and its file hashes were compared.

| Check | Windows 11 x86-64 MSVC | Linux WSL2 x86-64 GNU |
| --- | --- | --- |
| Inherited gate: fmt, check, Clippy `-D warnings`, tests, locked release and bench builds, scenarios, oracles, CRC32C, golden capture, determinism, architecture, lockfile and golden hashes, signing vectors, WAL, crash, independent model, dependency tree, held Testnet | 29/29 passed | 29/29 passed |
| Workspace tests | 603 passed, 0 failed, 6 ignored | 603 passed, 0 failed, 6 ignored |
| Lot 08-B gateway probes | 4/4 | 4/4 |
| Lot 08-B2 runtime tests and model | Passed | Passed |
| Allocation contracts (6 + 1) and runtime allocation probe | Passed | Passed |
| D1 regressions, including mixed ordinary and protected lanes | 2/2 | 2/2 |
| B4 journal tests, including the 16 seeded traces | 14/14 | 14/14 |
| B4 recovery tests (2 ignored: crash worker and capacity workload) | 13/13 | 13/13 |
| B4 independent model | `result=match` | `result=match` |
| Audit probes | 8/8 | 8/8 |
| Execution mutations | 46/46 detected | 46/46 detected |
| Risk mutations | 35/35 detected | 35/35 detected |

The workspace count is 20 higher than in Lot 08-B3. The two ignored tests added by B4 run as child processes or release workloads. The golden capture compares `EQUAL` (6 records, all CRCs verified), so the capture format is unchanged. The held Testnet command prints `Testnet execution held: venue recovery and controlled order qualification are pending` on both platforms.

Allocation totals of the runtime probe: 1,523 allocations and 24,635,567 bytes on Windows; 1,516 allocations and 24,634,899 bytes on Linux. Retained writer heap is 4,106,856 bytes in the B3 workload (B3: 4,093,800). The increase comes from the third preallocated record per attempt and the restart reserve. The runtime instance grows from 11,584 to 11,968 inline bytes.

Environment:

- **Windows:** Windows 11 10.0.26300, Rust 1.91.1 MSVC, Python 3.13.2.
- **Linux:** kernel 6.6.87.2 (WSL2), glibc 2.35, Rust 1.91.1 GNU, `cc` 11.4, Python 3.10.12.
- **Both:** 24 logical CPUs, `CARGO_BUILD_JOBS=2`, incremental compilation off, debug info off, offline and locked. Host disk space was checked before each campaign: C: 18 GB free, WSL guest 47 GB used of 1 TB.

The first WSL run on an earlier source digest (`055f94c7…`) found three issues, all fixed before this campaign:

- The WSL copy omitted the earlier lot archives that the golden-hash gate verifies.
- The model rejected the first trace line, which libtest prefixes with the test name.
- The `automatic_startup_activation` mutant survived.

[Windows](../benchmarks/08-b4-recovery-emergency-capacity/windows-msvc/) · [Linux](../benchmarks/08-b4-recovery-emergency-capacity/linux-wsl/) · [Windows gate](../benchmarks/08-b4-recovery-emergency-capacity/windows-msvc/gate/summary.txt) · [Linux gate](../benchmarks/08-b4-recovery-emergency-capacity/linux-wsl/gate/summary.txt)

## Cross-platform comparison

[compare.py](../benchmarks/08-b4-recovery-emergency-capacity/compare.py) compared 147 fingerprint rows and 81 mutation outcomes: **0 mismatches**. [Comparison](../benchmarks/08-b4-recovery-emergency-capacity/comparison.txt)

The rows cover:

- source, lock and toolchain digests, and workspace test counts;
- the five scenario transcript digests, the four oracles and the determinism digests;
- the WAL tests and the inherited crash cuts;
- the B2 asynchronous cuts and model;
- the B4 journal tests, ledger reopen states and trace digests;
- every B4 crash checkpoint and recovery case;
- the B4 model result and every audit probe result.

Durations are excluded.

The first comparison found four WAL rows missing on Linux. The inherited WAL gate runs tests in parallel with `--nocapture`, and the seeded trace output split one `test … ok` line. The test passed: libtest reported 14 passed on both platforms. The WAL fingerprint now records the test names and the libtest totals. It was recomputed from the existing logs on each platform.

## RustSec audit

`cargo-audit` 0.23.0 (release archives verified against the published SHA-256) audited the unchanged lockfile `a0bd0ca8…` against a fresh shallow `advisory-db` clone. The clone is at revision `7720381ba9643c278c87f0a39c94c5e129d1522d` (1,617 advisories), the same head as Lot 08-B3, with `--no-fetch --stale`.

| Result | Windows | Linux |
| --- | --- | --- |
| Crates scanned | 204 | 204 |
| Vulnerabilities | 0 | 0 |
| Warnings | 1 unmaintained: `paste` 1.0.15, RUSTSEC-2024-0436 | Same |

`paste` is a compile-time procedural macro reached through `alloy-primitives` and `syn-solidity` under `mm-hyperliquid`. Linux skipped the yanked-crate check because it could not open the crates.io index. [Database and tool](../benchmarks/08-b4-recovery-emergency-capacity/rustsec/database.txt) · [Windows](../benchmarks/08-b4-recovery-emergency-capacity/rustsec/windows-audit.txt) · [Linux](../benchmarks/08-b4-recovery-emergency-capacity/rustsec/linux-audit.txt) · [Dependency path](../benchmarks/08-b4-recovery-emergency-capacity/rustsec/paste-dependency-path.txt)

## Benchmarks

Each platform ran five independent release processes per workload, 20 samples each (n = 100). Runs were sequential: Windows ended at 21:10:26Z and Linux started at 21:10:35Z, with no campaign active. Values are wall time. With n = 100 the nearest-rank p99.9 equals the maximum. The CV is computed over the five process medians. No optimization was attempted. [Windows](../benchmarks/08-b4-recovery-emergency-capacity/windows-msvc/raw/) · [Linux](../benchmarks/08-b4-recovery-emergency-capacity/linux-wsl/raw/)

**B3 workload on B4 source, compared with the Lot 08-B3 baseline** ([Windows comparison](../benchmarks/08-b4-recovery-emergency-capacity/windows-msvc/raw/b3-baseline-comparison.csv), [Linux comparison](../benchmarks/08-b4-recovery-emergency-capacity/linux-wsl/raw/b3-baseline-comparison.csv)):

| Workload | Windows B3 → B4 median | Ratio | CV | Linux B3 → B4 median | Ratio | CV |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Identity range refill | 0.415 → 0.382 ms | 0.92 | 4.7% | 1.741 → 2.102 ms | 1.21 | 22.8% |
| Identity use, reservation and intent enqueue | 24.8 → 15.5 µs | 0.63 | 26.0% | 41.6 → 49.4 µs | 1.19 | 33.8% |
| Writer event while intent receipt is pending | 3.10 → 2.30 µs | 0.74 | 12.4% | 4.33 → 5.94 µs | 1.37 | 34.2% |
| Intent through signing, marker and outcome enqueue | 1.317 → 1.198 ms | 0.91 | 4.0% | 5.305 → 6.311 ms | 1.19 | 21.1% |
| Remaining wait for outcome receipt | 0.418 → 0.376 ms | 0.90 | 5.3% | 1.748 → 2.022 ms | 1.16 | 23.3% |
| Emergency scheduling under ordinary pressure | 0.458 → 0.393 ms | 0.86 | 1.9% | 1.788 → 2.079 ms | 1.16 | 22.1% |
| Emergency scheduling through durable outcome | 1.937 → 1.637 ms | 0.85 | 1.9% | 7.348 → 8.550 ms | 1.16 | 21.2% |
| Durable replay and restart fence | 2.868 → 2.174 ms | 0.76 | 6.3% | 4.343 → 5.100 ms | 1.17 | 24.9% |

- **Windows.** Every B3 workload is at or below the B3 baseline, with low dispersion. Admission accounting adds no measurable cost on the hot path.
- **Linux.** The ratios cannot be interpreted. The process medians form two clusters, about 3.7–4.0 ms and 6.3–6.6 ms for the transition, in both workloads. One B3-workload process on B4 source (3.67 ms) is faster than the B3 baseline (5.31 ms). The CV is 21–34% against 3–6% in Lot 08-B3. The variation follows the WSL2 virtual disk synchronization state, not the code. No Linux regression or improvement is claimed. WSL2 timings are not bare-metal Linux evidence.

**B4 capacity workload** (new; no baseline). It uses the 24 KiB ordinary quota configuration. Replay and recovery read a WAL filled to that quota, so they cannot be compared with the B3 replay.

| Measurement | Windows median / p99 | CV | Linux median / p99 | CV |
| --- | ---: | ---: | ---: | ---: |
| Lifecycle admission with three follow-up reservations | 12.4 / 57.0 µs | 20.9% | 20.2 / 74.1 µs | 52.9% |
| Intent through outcome | 1.250 / 2.273 ms | 7.2% | 4.098 / 13.440 ms | 29.8% |
| Ordinary admission | 7.4 / 44.0 µs | 70.6% | 17.2 / 75.0 µs | 51.6% |
| Halt request (latch and enqueue, no sync) | 4.1 / 21.3 µs | 45.3% | 14.0 / 61.3 µs | 52.1% |
| Writer event while the halt sync is held | 4.5 / 17.9 µs | 12.7% | 5.1 / 21.1 µs | 47.9% |
| Ordinary quota refusal | 1.3 / 6.2 µs | 18.6% | 1.2 / 3.9 µs | 45.9% |
| Protected admission after ordinary exhaustion | 7.4 / 37.6 µs | 23.3% | 11.6 / 137.2 µs | 54.0% |
| Emergency scheduling after ordinary exhaustion | 0.363 / 0.583 ms | 6.6% | 1.270 / 2.793 ms | 25.6% |
| Emergency through durable outcome | 0.711 / 1.065 ms | 6.4% | 2.560 / 6.052 ms | 25.5% |
| Replay of a quota-full WAL | 16.16 / 20.65 ms | 3.2% | 4.56 / 10.37 ms | 29.0% |
| Recovery after fact exhaustion | 15.68 / 19.39 ms | 4.9% | 4.54 / 9.65 ms | 29.9% |
| Held recovery (restart reserve spent, no write) | 13.99 / 17.76 ms | 2.1% | 1.61 / 4.02 ms | 36.8% |

The halt request and the writer event while the halt sync is held stay in microseconds on both platforms. This is evidence that the writer does not wait for the fsync. A quota refusal costs about one microsecond. The reopen paths are slower on Windows than on Linux in this workload. Each sample creates and reopens new files; the cause was not investigated.

Side measurements:

| Measurement | Windows | Linux |
| --- | ---: | ---: |
| Protected acknowledgement with the ordinary worker blocked | 0.80–1.01 ms | 2.86–5.19 ms |
| Writer account observation with the WAL worker held | 5.7–28.0 µs | 4.3–12.6 µs |
| Emergency completion after release | 2.88–3.85 ms | 10.28–17.56 ms |

## Clean-clone reproduction

Use Rust 1.91.1, the lockfile, Python 3 and the cached offline registry. On Windows use `py -3` and platform `windows-msvc`. On Linux use `python3`, platform `linux-wsl`, and a workspace on the Linux filesystem outside `/tmp`.

```text
python3 docs/benchmarks/08-b4-recovery-emergency-capacity/qualify.py linux-wsl
python3 docs/benchmarks/08-b4-recovery-emergency-capacity/mutate.py linux-wsl
python3 docs/benchmarks/08-b4-recovery-emergency-capacity/mutate.py linux-wsl --risk
python3 docs/benchmarks/08-b4-recovery-emergency-capacity/qualify.py linux-wsl --benchmarks
python3 docs/benchmarks/08-b4-recovery-emergency-capacity/probes/run_probes.py linux-wsl --b3 --source <B3 source copy> --label b3-original
python3 docs/benchmarks/08-b4-recovery-emergency-capacity/compare.py windows-msvc linux-wsl
python3 docs/benchmarks/08-b4-recovery-emergency-capacity/package.py
python3 docs/benchmarks/08-b4-recovery-emergency-capacity/package.py --verify
cargo-audit audit --no-fetch --stale --db <advisory-db clone> --file Cargo.lock
```

Expected results:

- `qualify.py` reports 29 inherited checks, 4 gateway probes, 10 B4 steps and no failures. `b4-model.log` ends with `result=match`.
- Both mutation campaigns print only `DETECTED`.
- `compare.py` reports `mismatches 0`.
- The held Testnet command exits with the held status.
- On the B3 snapshot, the unchanged B3 probes show `JournalFull` in P2 and P5 and `Faulted` in P2b.

The `lot-*-audit.zip` archives of earlier lots must be present at the repository root, because the inherited gate verifies their golden hashes. `qualify.py --summary` and `--fingerprints` recompute derived files from existing logs.

## Limits

- When the restart reserve is spent, the session stays held. No supported procedure leaves that state in this lot; one belongs with venue reconciliation in a later lot.
- Each open lifecycle holds up to three bounded follow-ups, so ordinary inputs have less room under many concurrent lifecycles.
- Physical storage exhaustion and I/O failure still stop every lane. The WAL is not compacted.
- A power loss can lose a halt that was written but not synchronized. It was never reported `Durable`. After restart the halt state is `Inactive`, but the runtime is held until fresh qualification and explicit activation.
- Shutdown and `Drop` of the journal worker can still wait on hung storage.
- WSL2 is a virtualized kernel over a host virtual disk. Bare-metal Linux, physical power loss, live venue behaviour and authoritative private history are not qualified.
- The yanked-crate check ran on Windows only.

## Engineering handoff

- **Why admission must be synchronous.** The writer predicts ordinals. If quota is decided after enqueue, a refusal either shifts ordinals (D1) or faults the worker (D3). Charging before the ordinal makes a refusal a no-op.
- **Why follow-ups are reserved.** An admitted intent must always be able to finish: marker, response or retirement. Without a reservation, ordinary traffic could take that room and strand an open lifecycle.
- **Protected floor.** General control records cannot use the last `protected_bytes` or the last queue slot. Halt, revocation, retirement and restart always find room.
- **Why recovery is planned first.** Writing part of a recovery and then failing would leave records the risk writer refuses, and would grow the file on every attempt. The plan proves every record fits before the first write.
- **Outcome reserve.** It is sized per finished handoff, not per fact, so timeout and restart always resolve a handoff to "unknown" even with the fact segment full.
- **Halt states.** The latch protects immediately. Durability is a separate, honest report. An operator sees `Durable` only after the exact receipt.
- **Process crash versus power loss.** A process crash keeps every written byte; a power loss keeps the synchronized prefix. The tests build both images.

## Acceptance checklist

| Criterion | Result |
| --- | --- |
| D2: recovery capacity established before any durable record | Met. `RecoveryPlan` and preflight. Mutants `recovery_record_before_acceptance` and `outcome_reserve_not_granted` detected |
| D2: no repeated append of an unacceptable response | Met. P5 appends only `RecoveryComplete`. Five held reopens leave the file length unchanged |
| D2: recovered state preserved; uncertainty never resolved to proceed | Met. `carried` state equal across reopens. Two uncertainty-loss mutants detected |
| D2: explicit held state without WAL growth | Met. `RecoveryHeld(RestartReserve)`, length unchanged |
| D3: synchronous, typed admission refusals with no ordinal, fault or protected consumption | Met. P2b and P3. `ordinal_after_refused_admission` and `ordinary_quota_faults_worker` detected |
| D3: halt, emergency cancel and recovery available after ordinary exhaustion | Met. `ordinary_quota_exhaustion_keeps_halt_emergency_and_restart` and P2b |
| D3: justified lifecycle bounds; no double charge, double release, overflow or leak | Met. Measured maxima below bounds; lifecycle and seeded trace tests; `double_release` detected |
| D3: deterministic ledger reconstruction; one global WAL | Met. `b4_ledger_reopen` states match the model |
| D4: four durability states; immediate latch; `Durable` only after receipt | Met. Halt tests and four D4 mutants |
| D4: failure and restart held; no auto-activation; durable halt needs explicit reset | Met. Crash checkpoints assert no activation; `durable_halt_survives_restart_until_explicit_reset` |
| D4: no blocking fsync on the writer | Met. Writer event while the halt sync is held: 4.5 µs Windows, 5.1 µs Linux |
| D4: termination before enqueue, after enqueue, during persistence, after sync and after receipt | Met. Checkpoints `halt_unqueued` to `halt_confirmed`, process and power-loss images |
| D1 preserved, with mixed ordinary and protected tests | Met. Regressions 2/2; `write_after_refused_append` detected |
| Independent model extended; does not call production code | Met. `result=match` on both platforms |
| Crash checkpoints distinguish process crash and power loss | Met. 14 checkpoints and 17 images |
| 62 inherited mutations preserved; every non-equivalent B4 mutation detected | Met. 27 + 35 + 19 on both platforms; one equivalent justified; no compile failure |
| Release benchmarks, 5 processes per platform, against the B3 baseline | Met. Linux interpreted only as far as the data supports |
| Full regression on Windows and WSL, same source, Rust 1.91.1 | Met. Digest `70a88112…`, 0 cross-platform mismatches |
| RustSec | Met. 0 vulnerabilities, 1 informational warning (`paste`) |
| Documentation (ADR, specs, architecture, roadmap, README, security) | Met. ADR 0018 |
| Audit package with verified manifest | Met. `lot-08-b4-audit.zip`; `package.py --verify` checks every entry against the archive and the working tree |
| Out-of-scope restrictions respected | Met. No live, mainnet, wallet, credentials, signed submission, compaction, group commit, capture change, dependency or `unsafe` |

## Decision

**GO for Lot 08-B4 offline recovery and emergency capacity.** D2 and D3 are corrected, D4 is implemented, and D1 is preserved. Every acceptance criterion is met on Windows and Linux (WSL2) from one source tree.

This decision does not cover live Testnet execution. **The Lot 08 architecture and live Testnet execution remain NO-GO** until Lots 08-C and 08-D are delivered and the owner gives explicit approval.
