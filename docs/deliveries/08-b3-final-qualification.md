# Lot 08-B3 final runtime qualification

## Scope

Lot 08-B3 independently requalifies the Lot 08-B2 offline execution runtime on Windows and Linux (WSL2) from one final source tree. It audits blocking calls and durable authorization ordering, corrects one demonstrated WAL defect, reruns the inherited gates and mutation campaigns, performs a fresh RustSec audit and records Linux benchmarks. It does not add features. Lot 08-C, live Testnet, mainnet, wallets, group commit, WAL compaction, strategies and the dashboard remain out of scope. No credentials were used and no signed action was submitted.

The previous Lot 08-B3 attempt left unverified files in this lot's evidence directory. They were moved unchanged to [prior-agent-unverified](../benchmarks/08-b3-final-qualification/prior-agent-unverified/). Every result below was rerun in this campaign. The prior files are cited only where they hold the sole capture of a transient state.

## WSL diagnosis and recovery

**Cause.** The host system drive had about 3.1 GB free on a 1 TB volume. The Ubuntu distribution uses a dynamically expanding `ext4.vhdx` (57.5 GB allocated) on that drive. When the virtual disk could not grow, the guest kernel reported read I/O errors on its virtual block device, at sectors 63849152 and 2147183560. Ext4 was then remounted read-only, and `wsl.exe` failed process creation with `I/O error @util.cpp:1358 (UtilInitGroups)`. The persistent journal of that boot ends at 10:45:01 because later writes failed. WSL restarted at 11:40:23. Ext4 journal recovery completed and one orphan inode was released. [Transient capture](../benchmarks/08-b3-final-qualification/prior-agent-unverified/wsl-diagnostics.log)

**Non-destructive recovery.** The distribution was not unregistered, reset, repaired or compacted. No filesystem repair tool ran. Four regenerable Cargo target caches were removed from the host temporary directory, about 26.8 GB in total. Each was verified before removal: a `CACHEDIR.TAG` was present and the root held only `debug`, `release` and `.rustc_info.json`. Host free space rose from 3.12 GB to 30.78 GB. No source, journal, capture or evidence file was removed. [Host cache removal](../benchmarks/08-b3-final-qualification/recovery/host-cache-removal.log)

**Health checks.**

- The root filesystem is mounted read-write.
- `dumpe2fs -h` reports state `clean` and no recorded error. The ext4 `errors_count` is 0.
- Both previously failing sectors read successfully with `O_DIRECT`.
- No kernel I/O or ext4 error has been logged since boot.
- A full read of 337,409 files in the guest returned no error.

[Root diagnostics](../benchmarks/08-b3-final-qualification/recovery/guest-root-diagnostics.log) · [Guest diagnostics](../benchmarks/08-b3-final-qualification/recovery/guest-diagnostics.log) · [Read scan](../benchmarks/08-b3-final-qualification/recovery/guest-read-scan.log) · [Host state](../benchmarks/08-b3-final-qualification/recovery/host-state.log)

**Toolchain.** WSL provides Rust 1.91.1 with Clippy and rustfmt, `cc` 11.4, GNU ld 2.38, Python 3.10.12 and the populated offline registry. [Toolchain](../benchmarks/08-b3-final-qualification/recovery/guest-toolchain.log)

**Residual risks.**

- Ubuntu's `D /tmp` tmpfiles rule empties `/tmp` at every boot. That removed the earlier `/tmp` WSL workspace and its logs, so this campaign uses `~/mm-08-b3` on the Linux filesystem.
- The virtual disk still grows on the host drive. Keep tens of gigabytes free on the host before a WSL campaign.

## Blocking-path audit

The runtime writer is the thread that calls the `ExecutionRuntime` methods in [driver.rs](../../crates/app/src/execution_runtime/driver.rs). Every writer-path method uses non-blocking operations only: `try_append_with_room`, `PendingCommit::poll`, signer `offer` through `try_send` on a one-slot channel, `try_recv`, and transport `try_send` and `try_recv`. The std channel operations take an internal lock briefly and never hold it across I/O.

| Location | Operation | Thread | Phase | Maximum blocking | Can delay authoritative processing | Justification |
| --- | --- | --- | --- | --- | --- | --- |
| `crates/app/src/execution_runtime.rs:1809` `Coordinator::append` | `try_append(..).wait()` | Caller of `create` or `reopen` | Bootstrap: profile record, replayed timeout responses, retired unsent, restart fence | One write and `sync_all` per record. Unbounded if storage hangs | Delays startup only. No writer exists yet and nothing is authorized | Recovery must establish a synchronized prefix before the runtime is returned |
| `crates/app/src/execution_runtime.rs:1842`, `:1934` | `wait()` in `prepare_with_clock` and `handoff_with_expiry` | Test thread | `#[cfg(test)]` | Test-bounded | No, absent from builds | Legacy synchronous test hooks |
| `crates/app/src/execution_journal.rs:219-231` `Journal::create` | Create-new, file lock, header `sync_all`, Unix parent directory sync | Caller | Bootstrap | Storage latency | Startup only | Durable creation contract |
| `crates/app/src/execution_journal.rs:244-291` `Journal::reopen` | Bounded streaming scan and `sync_all` | Caller | Bootstrap | Proportional to file size | Startup only | Replay requires the full prefix |
| `crates/app/src/execution_journal.rs:442-482` worker loop | `recv()`, write, `sync_all` | Journal worker | Running | Per-record storage latency. Unbounded on hung storage | No. The writer only enqueues and polls. A stall postpones receipts and therefore handoff, never writer progress | One bounded worker owns the file |
| `crates/app/src/execution_journal.rs:446` | Test pause mutex and `recv_timeout(8 s)` | Journal worker | `#[cfg(test)]` | 8 s | No, absent from builds | Stall injection |
| `crates/app/src/execution_journal.rs:370-379` `PendingCommit` | `poll` uses `try_recv`. `wait` uses `recv` | Writer for `poll`. Bootstrap or tests for `wait` | Running for `poll` | None for `poll` | No | `wait` is not reachable from the writer path |
| `crates/app/src/execution_journal.rs:584-602` `shutdown`, `close`, `Drop` | Close the channel and `join` | Owner | Shutdown | Drains queued records. Unbounded on hung storage | After the writer stops | Documented shutdown contract. Drop must not lose accepted records |
| `crates/app/src/execution_runtime/driver.rs:154-176` signer threads | `recv()` and ECDSA signing | Signer worker per lane | Running | One signature | No. The writer offers at line 191 and polls at line 612 | Keeps ECDSA off the writer |
| `crates/app/src/execution_runtime/driver.rs:458-954` writer methods | `try_*` operations only | Writer | Running | No blocking call | — | Probe P1 below |
| `crates/hyperliquid/src/signed_transport.rs:213-225` workers | `recv()` and blocking HTTP with configured timeout | Transport worker per lane | Running | HTTP timeout | No. The writer uses `try_send` at line 235 and `try_recv` at line 176 | Separate ordinary and protected workers, one queued slot each |
| `crates/hyperliquid/src/signed_transport.rs:250-260` `close`, `Drop` | `join` | Owner | Shutdown | One in-flight HTTP timeout | After the writer stops | Bounded by the request timeout |
| `crates/app/src/execution_identity.rs:63-68` | Lock and `sync_all` of the signer store | Caller | Bootstrap | Storage latency | Startup only | Durable signer binding |
| `crates/app/src/execution_identity.rs:118` | `thread::sleep(1 ms)` retry | Test thread | Test-only | 2 s deadline | No | Crash-test handle inheritance |
| `crates/app/src/execution_runtime/tests.rs` | `wait`, sleeps and joins in the harness | Test thread | Tests | Test deadlines | No | Harness only |

**Probe P1** (writer during a held append) held the journal worker inside each record kind: identity range, intent, handoff, response, input, account and halt. The worker stays held until the probe releases it, or for at most 8 s. During the stall the writer accepted a timer, a durability query, `advance`, a market observation, an emergency cancellation proposal and a halt. None of these calls waited for the held append. The slowest call took 2.24 ms (debug build) against a 500 ms assertion bound. The writer reported that durability was still pending. After release, every runtime reopened and replayed successfully. **No blocking hot-path defect was found in normal writer operation.**

## Durable-prefix audit

The audit probes are appended to a scratch copy of the runtime test module, so the repository is never modified. They run against the original snapshot and the final source. [Probe source](../benchmarks/08-b3-final-qualification/probes/b3_probes.rs) · [Runner](../benchmarks/08-b3-final-qualification/probes/run_probes.py) · [Original snapshot](../benchmarks/08-b3-final-qualification/probes/windows-msvc/probes-original.log) · [Corrected source](../benchmarks/08-b3-final-qualification/probes/windows-msvc/probes-corrected.log)

| Property | Evidence | Result |
| --- | --- | --- |
| No external action from an unsynchronized prefix | P6 held each enabling input unsynchronized: an account observation and a market observation before a placement, and a market observation and a fill before a cancellation. Over 20 `advance` calls the stage stayed `IntentPending` and nothing was sent. The enabling marker is written after the input on disk, at ordinal +2. The action is sent only after release | Established |
| Input and intent ordering | One FIFO, predicted contiguous ordinals, and receipts verified by owner, ordinal, kind, lane and exact bytes. A non-cancellation handoff requires an empty receipt queue and a durable marker | Established |
| Receipt mismatch or worker fault | `poll_receipts` fails closed: admission is held, activation cleared and the gate revoked | Established |
| Lost acknowledgement | An unanswered marker replays as possible exposure and resolves to local timeout. The B2 crash cuts and the model verify this | Established. Reconfirmed by the gate crash tests |
| Unsynchronized fill lost by a crash | P4b: the restarted runtime shows a position of 0 while the venue reports 230. Reconciliation fails with `PositionMismatch`, activation is `RecoveryRefused`, and placement is blocked by `position_divergence` | Established. Exposure is restored only through venue evidence |
| Kill switch lost by a crash | P4a: the durable halt survives restart. A halt whose receipt was not yet synchronized is lost, and after a fresh qualification activation returns `Observed` | **Not established for unsynchronized halts.** The latch is durable only after its receipt |
| Crash after an unsynchronized suffix | The restart stays held until fresh private qualification and explicit activation, as in P4a, P4b and the B2 crash cuts | Established |
| Refused append | P3 (original): after a quota refusal the worker wrote later records under shifted ordinals, and reopen failed with `Payload(114)` | **Defect D1, corrected** |
| Ordinary WAL byte-quota exhaustion | P2b: control halt and emergency cancellation return `Faulted`. Exposure is retained on reopen | **Defect D3, open** |
| Risk fact exhaustion | P2 and P5: reopen fails with `JournalFull`. With an unanswered handoff, timeouts and writer reconstruction are refused, and each reopen attempt appends a response frame | **Defect D2, open** |

### D1: writes after a refused append (corrected)

The writer assigns predicted ordinals when it queues each record. Previously, when the worker refused one record for lane quota, it answered `Full` and kept writing later queued records. They reached the file under ordinals one lower than the writer predicted. The runtime saw a receipt mismatch and failed closed, but the file now contained frames the writer never authorized at those ordinals, such as a halt at 113 and a retired-unsent record at 114. Reopen then refused the file with `Payload(114)`. That stranded recovery even though authorization had held.

The correction faults the worker on the first refused append in [execution_journal.rs](../../crates/app/src/execution_journal.rs). Every later queued record is answered with `Faulted` and none is written. The file stays a contiguous prefix of the predicted ordinals. On the corrected source, P3 shows the disk ending at 112 and reopen succeeding. The deterministic regression `execution_journal::tests::refused_append_keeps_later_offers_out_of_the_file` queues four offers before the worker answers, then checks the replies, the fault state and the reopened sequence list. The new mutation `write_after_refused_append` removes the correction, and the regression detects it.

### D2: risk fact exhaustion strands recovery (open)

When the Lot 07 risk fact segment is exhausted, `ExecutionRestart` and `TransportUnknown` return `JournalFull`, because only halt and queue-fault records are critical controls. Consequences:

- With nothing in flight (P2), reopen fails with `Err(Risk(JournalFull))`.
- With an unanswered handoff (P5), each `try_timeout` appends a response frame that `apply` refuses, so `inflight` remains set.
- The runtime refuses writer reconstruction while a handoff is in flight.
- Each reopen attempt appends another response frame.

The state stays fail-closed: no action is authorized and exposure is not released. But no supported recovery path exists, and the journal grows on each attempt. Options include reserved risk capacity for `ExecutionRestart` and `TransportUnknown`, or replay that does not write before the risk writer accepts. These are engine design decisions and were not made in this lot.

### D3: byte-quota exhaustion disables protected lanes (open)

Lane byte quotas are checked by the worker after enqueue. When an ordinary record exceeds the ordinary byte quota, the worker refuses it. Since D1, that refusal is terminal, and the runtime fails closed on the receipt error. P2b shows that after this the control halt and the emergency cancellation both return `Faulted`. This contradicts the separately charged lanes and the Lot 07 protected cancellation path. It was already true before D1: the original driver failed closed on the same receipt error. Exposure is retained on reopen.

Queue occupancy is refused synchronously with a recoverable `Backpressure`. The byte quota and the follow-up room for the marker and response (`[512, 256]`) are checked only by the worker when it writes the intent. That room is not reserved: the code comment leaves protection to the caller, and the driver does not provide it. Remediation needs synchronous admission-time byte accounting that returns a recoverable `Full`, plus reserved room for marker and response follow-ups. That is a WAL admission design change and is outside a qualification lot.

## Source change and end-to-end data flow

The only product change is D1 in `crates/app/src/execution_journal.rs`: the worker-loop fault condition, its documentation and one regression test. The flow is unchanged otherwise. The writer validates an observation or proposal, queues the WAL record with a predicted ordinal and keeps processing. The journal worker writes and synchronizes the record, then replies. The writer polls the receipt and verifies owner, ordinal, kind, lane and bytes. Once the intent receipt and an empty receipt queue allow it, signing runs on the signer worker. The writer then queues the handoff marker. After the marker receipt, the final Lot 07 check and the transport `try_send` run. Responses and fills return as new durable inputs. After D1, a refused record ends the file at the last accepted ordinal, and the writer fails closed on the receipt error.

## Qualification results

Both platforms ran the same final source tree. Its SHA-256 over `Cargo.toml`, `Cargo.lock`, `rust-toolchain.toml`, `crates/` and `tools/` (188 files) is `50722eb406a08e6f3735a47dcdf11d259506fa062b9fe4ec4d695e7281e6b52f`. `Cargo.lock` is `a0bd0ca8d30b96929ec9f8cb1cdb7c56d07bb45db4bf407f01951b093941abae`, unchanged from Lot 08-B2. The WSL workspace was copied to `~/mm-08-b3`, and its digest was checked before the run.

| Check | Windows 11 x86-64 MSVC | Linux WSL2 x86-64 GNU |
| --- | --- | --- |
| Inherited gate: fmt, check, Clippy `-D warnings`, tests, release and bench builds, scenarios, oracles, CRC32C, golden capture, determinism, architecture, signing, WAL, crash, independent model, held Testnet | 29/29 passed | 29/29 passed |
| Workspace tests | 583 passed, 0 failed, 4 ignored | 583 passed, 0 failed, 4 ignored |
| Lot 08-B gateway probes | 4/4 | 4/4 |
| Lot 08-B2 runtime tests and independent model (4 asynchronous cuts, 10 repeated recoveries, 1 torn range, 17 configurations) | Passed | Passed |
| Allocation contracts (7) and runtime allocation probe | Passed | Passed |
| Lot 08-B3 regression and audit probes | Passed | Passed |
| Execution mutations (26 from B2 and 1 from B3) | 27/27 detected | 27/27 detected |
| Inherited risk mutations | 35/35 detected | 35/35 detected |

The workspace count is one higher than in Lot 08-B2 because of the D1 regression. A mutant is detected only if the selected tests compile, run and report `test result: FAILED`. A compile failure is classified `INVALID`; none occurred, and no mutant survived. The B3 mutant fails on the intended assertion: the halt that follows the refused record is written instead of answered `Faulted`.

The held Testnet command prints `Testnet execution held: venue recovery and controlled order qualification are pending` on both platforms. The official SDK signing vectors, the CRC32C references and the golden capture comparison (`EQUAL`, 6 records, all CRCs verified) pass on both.

Environment:

- **Windows:** Rust 1.91.1 MSVC and Python 3.13.2.
- **Linux:** kernel 6.6.87.2 (WSL2), glibc 2.35, Rust 1.91.1 GNU, `cc` 11.4 and Python 3.10.12.
- **Both:** 24 logical CPUs, `CARGO_BUILD_JOBS=2`, incremental compilation off, debug info off, offline and locked.
- The Windows `linker` line in `environment.txt` shows the first `link.exe` on `PATH`, which is Git's coreutils. rustc finds the MSVC linker through its own toolchain discovery.

[Windows](../benchmarks/08-b3-final-qualification/windows-msvc/) · [Linux](../benchmarks/08-b3-final-qualification/linux-wsl/) · [Windows gate](../benchmarks/08-b3-final-qualification/windows-msvc/gate/summary.txt) · [Linux gate](../benchmarks/08-b3-final-qualification/linux-wsl/gate/summary.txt) · [Execution mutations, Linux](../benchmarks/08-b3-final-qualification/linux-wsl/mutation-execution/summary.txt) · [Risk mutations, Linux](../benchmarks/08-b3-final-qualification/linux-wsl/mutation-risk/summary.txt)

## Cross-platform comparison

[compare.py](../benchmarks/08-b3-final-qualification/compare.py) compared 67 fingerprint rows and 62 mutation outcomes. There were **0 mismatches**. [Comparison](../benchmarks/08-b3-final-qualification/comparison.txt)

The matching rows cover:

- source, lock and toolchain digests;
- workspace test counts;
- the five scenario transcript digests (order, pricing, inventory, risk, execution);
- the risk (795 vectors), inventory (291), pricing (14,560) and accounting (72) oracle results;
- the determinism digests;
- the seven WAL tests;
- the identity crash cuts, including next identity, exposed range and uncertainty at each cut and restart;
- the asynchronous writer cuts;
- the model result;
- every audit probe result, without durations or poll counts.

Recovered-clock rebasing and emergency budget continuity are asserted by `restart_burns_ranges_and_rebases_monotonic_time`, by the emergency protected-lane tests and by the identity crash cuts. The emergency space burns its single reserved value on restart. All pass on both platforms.

Allocation totals of the end-to-end runtime probe differ slightly between platforms, as expected from the standard library: 1,523 allocations and 24,596,847 bytes on Windows, 1,516 allocations and 24,596,179 bytes on Linux. Peak live bytes are 12,245,250 and 12,245,219. Retained writer heap is 4,093,800 bytes and the runtime instance is 11,584 inline bytes on both. These values are reported, not fingerprinted.

## RustSec audit

`cargo-audit` 0.23.0, the latest release, was downloaded from the RustSec GitHub release. Its Windows and Linux archive digests match the published SHA-256 values. A fresh shallow clone of `advisory-db` was taken: revision `7720381ba9643c278c87f0a39c94c5e129d1522d`, committed 2026-12-05T00:15:37+01:00, with 1,617 advisories. Both platforms audited the same lockfile with `--no-fetch --stale` against that database. The tool is not a project dependency and nothing was installed into the toolchain.

| Result | Windows | Linux |
| --- | --- | --- |
| Crates scanned | 204 | 204 |
| Vulnerabilities | 0 | 0 |
| Warnings | 1 unmaintained: `paste` 1.0.15, RUSTSEC-2024-0436, no fixed upgrade | Same |

`paste` is a procedural macro reached only through `alloy-primitives` 1.7.3 and `syn-solidity` 1.7.3, under `mm-hyperliquid`. It runs at compile time and contributes no runtime code. Per the lot rules, dependencies were not changed. On Linux, `cargo-audit` could not open the crates.io index and therefore skipped its yanked-crate check. The Windows run had no such warning. [Database and tool](../benchmarks/08-b3-final-qualification/rustsec/database.txt) · [Windows](../benchmarks/08-b3-final-qualification/rustsec/windows-audit.txt) · [Linux](../benchmarks/08-b3-final-qualification/rustsec/linux-audit.txt) · [Dependency path](../benchmarks/08-b3-final-qualification/rustsec/paste-dependency-path.txt)

## Benchmarks

Each platform ran five independent release processes with 20 samples each (n = 100) of the eight Lot 08-B2 workloads, on the same host. Processes ran one platform at a time with no other campaign active. Values are wall time. With n = 100 the nearest-rank p99.9 equals the maximum, so p99.9 and the tail p99 rest on one or two samples. The coefficient of variation is computed over the five process medians. [Windows summary](../benchmarks/08-b3-final-qualification/windows-msvc/raw/summary.csv) · [Linux summary](../benchmarks/08-b3-final-qualification/linux-wsl/raw/summary.csv) · [Windows raw](../benchmarks/08-b3-final-qualification/windows-msvc/raw/) · [Linux raw](../benchmarks/08-b3-final-qualification/linux-wsl/raw/)

| Workload | B2 Windows median | Windows median / p95 / p99 / p99.9 | Windows mean, CV | Linux median / p95 / p99 / p99.9 | Linux mean, CV |
| --- | ---: | ---: | ---: | ---: | ---: |
| Identity range refill | 0.443 ms | 0.415 / 0.558 / 0.625 / 0.649 ms | 0.434 ms, 6.2% | 1.741 / 2.854 / 3.402 / 3.533 ms | 1.836 ms, 6.4% |
| Identity use, reservation and intent enqueue | 16.6 µs | 24.8 / 37.0 / 38.8 / 38.8 µs | 25.4 µs, 13.6% | 41.6 / 55.0 / 89.4 / 93.4 µs | 43.2 µs, 6.5% |
| Writer event while intent receipt is pending | 2.50 µs | 3.10 / 5.40 / 6.90 / 8.10 µs | 3.30 µs, 11.8% | 4.33 / 6.20 / 8.42 / 8.54 µs | 4.52 µs, 4.5% |
| Intent through signing, marker and outcome enqueue | 1.339 ms | 1.317 / 1.786 / 1.858 / 2.034 ms | 1.366 ms, 4.9% | 5.305 / 7.582 / 8.165 / 11.433 ms | 5.522 ms, 2.7% |
| Remaining wait for outcome WAL receipt | 0.417 ms | 0.418 / 0.569 / 0.681 / 0.715 ms | 0.435 ms, 6.3% | 1.748 / 2.726 / 3.931 / 4.464 ms | 1.858 ms, 6.3% |
| Emergency scheduling under ordinary capacity pressure | 0.437 ms | 0.458 / 0.603 / 0.663 / 0.669 ms | 0.469 ms, 4.5% | 1.788 / 2.414 / 2.820 / 2.989 ms | 1.838 ms, 6.0% |
| Emergency scheduling through durable outcome | 1.874 ms | 1.937 / 2.389 / 2.797 / 2.814 ms | 1.974 ms, 2.3% | 7.348 / 9.687 / 12.274 / 13.021 ms | 7.591 ms, 6.4% |
| Durable replay and restart fence | 2.499 ms | 2.868 / 3.476 / 4.334 / 17.324 ms | 3.031 ms, 5.7% | 4.343 / 6.649 / 7.826 / 7.837 ms | 4.629 ms, 3.2% |

Other side measurements:

| Measurement | Windows | Linux |
| --- | ---: | ---: |
| Protected acknowledgement with the ordinary worker blocked | 0.904–1.323 ms | 3.226–4.628 ms |
| Writer account observation with the WAL worker held | 6.0–15.1 µs | 7.8–11.9 µs |
| Emergency completion after release | 3.106–4.775 ms | 12.073–17.376 ms |

The Windows results reproduce the B2 Windows campaign within run-to-run variation. On Linux, each `sync_all` passes through the WSL2 virtual disk to the host, and synchronization-bound workloads take about four times longer there. CPU-bound writer work stays within the same order: 4.3 µs on Linux against 3.1 µs on Windows. One Windows replay sample of 17.3 ms is an isolated outlier; B2 recorded a similar 15.4 ms first sample. WSL2 timings are not bare-metal Linux evidence. No optimization was attempted.

## Clean-clone reproduction

Use Rust 1.91.1, the lockfile, Python 3 and the cached offline registry. On Windows use `py -3` and platform `windows-msvc` on NTFS. On Linux use `python3`, platform `linux-wsl`, and a workspace on the Linux filesystem outside `/tmp`.

```text
python3 docs/benchmarks/08-b3-final-qualification/qualify.py linux-wsl
python3 docs/benchmarks/08-b3-final-qualification/mutate.py linux-wsl
python3 docs/benchmarks/08-b3-final-qualification/mutate.py linux-wsl --risk
python3 docs/benchmarks/08-b3-final-qualification/qualify.py linux-wsl --benchmarks
python3 docs/benchmarks/08-b3-final-qualification/probes/run_probes.py linux-wsl --label final
python3 docs/benchmarks/08-b3-final-qualification/compare.py windows-msvc linux-wsl
python3 docs/benchmarks/08-b3-final-qualification/package.py
python3 docs/benchmarks/08-b3-final-qualification/package.py --verify
cargo-audit audit --no-fetch --stale --db <advisory-db clone> --file Cargo.lock
```

Expected results:

- `qualify.py` reports 29 inherited checks, 4 gateway probes, 7 B3 steps and no failures.
- Both mutation campaigns print only `DETECTED`.
- `compare.py` reports `mismatches 0`.
- The Testnet command exits with the held status.
- To reproduce D1 on the original source, pass `--source` with a copy whose `execution_journal.rs` lacks the correction, together with `--label original`. The ordinal-shift probe then shows `disk_tail=[(113, Halt), (114, RetiredUnsent)]` and `Payload(114)`.

`qualify.py --summary` and `--fingerprints` recompute the derived files from existing logs.

## Limits

- D2 and D3 are open. Both fail closed. Neither authorizes an action or releases exposure. Both remove recovery or protected-lane availability after quota exhaustion.
- A manual halt is durable only after its receipt. A crash before synchronization loses the latch, although restart still requires fresh qualification and explicit activation.
- Shutdown and `Drop` of the journal worker can wait indefinitely on hung storage.
- WSL2 is a virtualized Linux kernel over a host virtual disk. Bare-metal Linux, physical power loss, live venue behavior and authoritative private history are not qualified.
- High quantiles rest on 100 samples per platform.
- The yanked-crate check ran on Windows only.
- Earlier WSL logs in `/tmp` were lost at boot. Lot 08-B2 WSL evidence therefore remains incomplete, and this lot supersedes it with the final-source campaign.

## Engineering handoff

- **Writer and workers.** The writer never waits on the journal, signer or transport. The receipt queue, not a blocking acknowledgement, holds a handoff until the enabling prefix is synchronized.
- **Why D1 mattered even though authorization held.** A refused append shifted the physical ordinals of later records. The writer failed closed, but recovery became impossible. Predicted ordinals require the worker to stop at the first refusal.
- **D3.** Lane quotas are charged after enqueue, inside the worker, and the driver treats any receipt error as terminal. Real isolation needs admission-time accounting and reserved follow-up room.
- **D2.** Lot 07 protects only halt and queue-fault records when the fact segment is full. Runtime restart and timeout records need reserved capacity, or replay must avoid writing before the risk writer accepts.
- **Lost halt versus lost fill.** A lost fill is recaptured by venue reconciliation. A lost unsynchronized halt is not recaptured, because restart qualification does not depend on it.

## Acceptance checklist

| Criterion | Result |
| --- | --- |
| WSL operational and restored without destructive operations | Met. Root filesystem rw and clean, no kernel errors, full read scan clean |
| Full Linux qualification passes | Met. 29/29, 4/4, 7/7, 583 tests |
| Windows remains valid for the same source | Met. Same digest, 29/29, 4/4, 7/7, 583 tests |
| All required mutations detected without compile failures | Met. 26 + 1 execution and 35 risk on both platforms |
| Fresh RustSec audit | Met. DB `7720381b`, 0 vulnerabilities, 1 informational warning (`paste`) |
| No unresolved critical blocking path in normal writer operation | Met. Matrix and P1 |
| Durable authorization ordering established | Met for authorization: P6 and receipt verification. The halt latch is durable only after its receipt |
| Cross-platform fingerprints agree | Met. 0 mismatches |
| Allocation guarantees valid | Met. 7 contracts on both platforms |
| Venue execution technically unavailable | Met. Held status and sealed transport |
| Demonstrated defects corrected or reported | D1 corrected, with a regression test and mutation. D2 and D3 reported open |

## Decision

**GO for Lot 08-B3 offline runtime qualification.** Every Lot 08-B3 acceptance criterion is met on both platforms from one source tree. The Lot 08-B2 runtime is qualified offline on Windows and Linux. This decision does not cover recovery after quota exhaustion.

D2 and D3 are open recovery and availability defects. Lot 08-C and Lot 08-D must not rely on protected-lane availability after WAL byte exhaustion, or on restart after risk fact exhaustion, until those defects are corrected and requalified. **The Lot 08 architecture and live Testnet execution remain NO-GO** until Lots 08-C and 08-D and explicit owner approval.
