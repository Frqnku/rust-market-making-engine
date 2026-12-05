# Lot 08-B2 execution runtime integration

## Scope and ownership

The offline execution scenario drives `ExecutionRuntime`. Callers supply the validated single-market risk and trading configuration, journal namespace, normalized observations and execution proposals. The two exact-profile scenarios vary the session namespace, prices, valuation, order side, risk limits, permit lifetime and financial event order. One uses a single-frame restatement. The other uses a counted manifest, chunks and commit.

`RiskEngine` owns the orders, position, request ledger, accounting, risk and rate budgets. The runtime owns the WAL, identity floors, asynchronous stages and a bounded set of transport correlations. The signing and transport workers own their respective I/O. The sealed venue authorization boundary remains in the adapter. Lots 08-C and 08-D still own private authority and operational Testnet qualification.

## End-to-end flow

1. The driver offers a normalized observation at a logical monotonic tick. WAL enqueue assigns its expected ordinal. The same ordered input is applied to the writer while the worker synchronizes it. The receipt must match its owner, ordinal, kind, lane and exact body.
2. The writer reserves terms and exposure through `RiskEngine`. The app tracks the prepared grant and correlation. A committed identity range must exist before the writer exposes a client or request identity.
3. The app qualifies a wall-clock nonce against the current block-time window and commits it with the intent. The intent receipt enables signing on an ordinary or protected worker. Current risk is checked before signed possible-handoff evidence is enqueued.
4. The marker receipt and transport capacity allow one final permit check and local handoff. The handoff binds the exact reservation, quote provenance, signer and signed terms. A lost response retains exposure and requires reconciliation.
5. Reopen validates the complete frame prefix and replays its exact typed inputs and logical ticks. Unanswered markers restore uncertainty. An intent without a marker can retire. Restart invalidates public, private and valuation freshness and requires explicit activation after fresh qualification.

| Boundary | In-flight policy |
| --- | --- |
| Intent receipt | Authorized financial inputs can continue. Exact persistence enables a new risk check before signing |
| Signing completion | Independent workers. A stale grant cannot proceed to a signed marker |
| Handoff receipt | Durable evidence represents possible delivery. Recovery keeps corresponding exposure |
| Transport capacity | The driver waits for a wake or deadline and revalidates immediately before offer |
| Outcome | Local timeouts preserve uncertainty even when the private session changed |

## Decisions and failure boundaries

Ordinary client and request ranges reserve up to 64 values and refill at exhaustion. The emergency space reserves one value at a time to limit loss of its finite budget. Restart burns the unused durable range tails. This amortizes synchronization for ordinary actions without replenishing emergency attempt or rate budgets. The signer commits a nonce per intent. Window constraints apply both at selection and before transport. [Hyperliquid nonce contract](https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/nonces-and-api-wallets)

The writer applies accepted inputs before receipt to remain available during I/O latency. Process loss can discard an unsynchronized suffix. A marker always restores possible exposure. Replay derives risk, order and accounting state from the accepted input prefix. A truncated, corrupt or incompatible frame refuses reopen. The recovered clock maps a new local monotonic origin to the final WAL tick and adds no downtime.

The runtime uses separate emergency journal admission, identity, signing and transport resources. Public revocation does not itself invalidate a correlated cancel. A private epoch or relevant lifecycle change can invalidate it. The same physical WAL serves all lanes, so a failed storage device can prevent cancellation. A delayed or failed venue response can preserve uncertain exposure.

The detailed [WAL coverage matrix](../specs/08-b-execution-gateway.md#coverage-matrix) and [journal specification](../specs/08-execution-journal.md#lot-08-b2-payloads-and-receipts) document the representations and replay order. [ADR 0017](../adr/0017-ordered-execution-runtime.md)

## Clean-clone reproduction

Use Rust 1.91.1, the workspace lockfile, Python 3 and cached offline dependencies. The RustSec check also uses a local advisory database.

```text
cargo run --locked --offline -p mm-app -- --execution-scenario
cargo run --locked --offline -p mm-app -- --testnet-execution
cargo test --locked --offline -p mm-app --lib execution_runtime:: -- --nocapture
python3 docs/benchmarks/08-b2-runtime-integration/qualify.py linux-wsl
python3 docs/benchmarks/08-b2-runtime-integration/mutate.py linux-wsl
python3 docs/benchmarks/08-b2-runtime-integration/mutate.py linux-wsl --risk
python3 docs/benchmarks/08-b2-runtime-integration/package.py
python3 docs/benchmarks/08-b2-runtime-integration/package.py --verify
```

Use the native Windows toolchain on NTFS and select `windows-msvc` with the installed Python interpreter. Use the Linux filesystem for the WSL2 campaign. The execution scenario must match the golden transcript. The Testnet command exits 1 with a held status. Process-kill tests must preserve exposure at possible-handoff cuts and refuse the torn range. Reopen must skip each durable identity range consistently across repeated restarts.

## Qualification and measurements

The final Windows source passed 582 Rust tests with four deliberately ignored tests. All 29 inherited scripted checks and the four Lot 08-B probes passed. These include formatting, workspace checks and Clippy, locked release and benchmark builds, signing, CRC, the golden market capture, deterministic replay, numerical oracles, dependency direction and the held Testnet command. All 26 execution mutations were detected, including the 20 inherited mutations. All 35 inherited risk mutations were detected. Compile errors did not contribute to detection. [Windows gate](../benchmarks/08-b2-runtime-integration/qualification/windows-msvc-final/summary.txt) · [Gateway probes](../benchmarks/08-b2-runtime-integration/qualification/windows-msvc-final/08-b-summary.txt) · [Execution mutations](../benchmarks/08-b2-runtime-integration/mutation/windows-msvc-final/summary.txt) · [Risk mutations](../benchmarks/08-b2-runtime-integration/inherited-risk/mutation/windows-msvc-final/summary.txt)

The Windows runs used Rust 1.91.1 x86-64 MSVC, Python 3.13.2, two Cargo build jobs, disabled incremental compilation and disabled dev, test and release debug symbols. Host disk exhaustion interrupted earlier attempts. The final run reused space freed by removing regenerable Cargo target caches. [Environment](../benchmarks/08-b2-runtime-integration/qualification/windows-msvc-final/environment.txt)

The new independent model matched four asynchronous invalidation cuts, ten repeated recoveries and the torn range refusal. The runtime crash test added six forced-process checkpoints to the twelve inherited cuts. Both the exact restatement formats and both effective configurations passed. [Focused runtime tests](../benchmarks/08-b2-runtime-integration/qualification/windows-msvc-final/b2-runtime.log) · [Model results](../benchmarks/08-b2-runtime-integration/qualification/windows-msvc-final/b2-model.log)

Five independent native release processes each completed twenty workloads. Values are wall duration on this host. [Raw measurements](../benchmarks/08-b2-runtime-integration/raw/windows-msvc-final/) · [Summary](../benchmarks/08-b2-runtime-integration/raw/windows-msvc-final/summary.csv)

| Metric | Median | p99 |
| --- | ---: | ---: |
| Identity range refill | 0.443 ms | 0.691 ms |
| Identity use, reservation and intent enqueue | 16.6 µs | 38.9 µs |
| Writer event while intent receipt is pending | 2.50 µs | 6.80 µs |
| Intent through signing, marker and outcome enqueue | 1.339 ms | 2.125 ms |
| Remaining wait for outcome WAL receipt | 0.417 ms | 0.663 ms |
| Emergency scheduling under ordinary capacity pressure | 0.437 ms | 0.690 ms |
| Emergency scheduling through durable outcome | 1.874 ms | 2.690 ms |
| Durable replay and restart fence | 2.499 ms | 3.247 ms |

With the real ordinary worker blocked, protected acknowledgement took 0.937–2.414 ms across the five processes. The writer applied an account observation in 5.8–33.2 µs with a forced WAL-worker pause. Emergency completion after releasing that pause took 3.582–9.682 ms. The writer reported 4,093,800 retained heap bytes and the runtime instance occupied 11,584 inline bytes for this profile. The end-to-end allocator probe recorded 1,523 allocations, 24,596,847 allocated bytes and 12,245,250 peak live bytes. This includes signing, JSON, the scenario driver and the replay candidate. The isolated engine allocation contract passed with zero steady-state allocations. [Release logs](../benchmarks/08-b2-runtime-integration/qualification/windows-msvc-final/b2-release-probe-1.log) · [Allocation probe](../benchmarks/08-b2-runtime-integration/qualification/windows-msvc-final/b2-runtime-allocations.log) · [Engine allocations](../benchmarks/08-b2-runtime-integration/qualification/windows-msvc-final/allocations.log)

The final-source WSL workspace test command exited successfully. The subsequent complete WSL gate and both final WSL mutation campaigns failed when Ubuntu's filesystem began returning I/O errors during the host disk exhaustion. Ubuntu still rejects new process launches after host cache cleanup. The detailed WSL test log is in the unavailable Linux filesystem. Final WSL regression, mutation and benchmark evidence remains incomplete. [WSL interruption](../benchmarks/08-b2-runtime-integration/wsl-interruption.log)

The native RustSec command could not start because `cargo-audit` is absent on Windows. The fresh WSL check is still pending. The lockfile and toolchain pin exactly match the earlier Lot 08-B audit, which reported the informational `paste` maintenance warning and no vulnerabilities in its cached database. [Native audit attempt](../benchmarks/08-b2-runtime-integration/qualification/windows-msvc-final/b2-rustsec.log) · [Lockfile proof](../benchmarks/08-b2-runtime-integration/shared-lock-proof.txt) · [Prior audit](../benchmarks/08-b-execution-gateway/rustsec.log)

## Limits

The offline profile supports one simulation market with the BTC signing adapter. Single-frame reconciliation evidence is bounded by the payload cap. Chunked restatement uses the engine recovery budget. The configuration profile has a versioned representation whose evolution requires a compatibility migration.

The campaign qualifies process termination, synthetic storage delay, simulated ordinary load and local worker delivery. Physical power-loss, bare-metal, live venue and authoritative private-history qualification remain open. Individual WAL synchronization stays in place. Group commit, compaction and transport optimization remain deferred.

## Engineering handoff

- Explain what intent and marker persistence guarantee at every process-loss cut. An intent consumes identities, and a marker records possible exposure. Only live revalidation can grant a simulation handoff.
- Trace a fill from its exact normalized representation through order accounting, identity deduplication and reconciliation. Replay uses the same writer and input order.
- Explain the ordinary and emergency refill sizes and why signer nonces use the synchronized intent instead of a time range.
- Explain how a rebased clock can maintain rate windows while requiring new readiness evidence.
- Distinguish scheduling capacity in the protected lanes from durable storage availability and venue action success.

## Acceptance

| Requirement | Result |
| --- | --- |
| Reusable runtime and normal offline entry point | Implemented and exercised with two exact profiles and the golden scenario |
| Resumable non-blocking lifecycle | Passed the delayed receipt, signing, capacity, halt and protected worker tests |
| Durable identity allocation | Passed range use, repeated reopen, torn-record refusal and protected budget tests |
| Durable replay and recovered clock | Passed lifecycle, accounting, restatement, uncertainty and freshness checks for supported inputs |
| Independent models and mutations | Passed on Windows. Final WSL mutation evidence is incomplete |
| Windows and WSL final regression and fresh RustSec audit | Windows scripted regression passed. The full WSL rerun and fresh shared-lock audit are blocked |
| Actual venue submission held | Verified through the CLI and the sealed transport types |

**NO-GO.** The offline implementation is integrated. Completion requires the full final WSL campaign and a fresh audit of the shared lockfile. Ubuntu must recover before those checks can resume. Actual Testnet qualification remains gated on Lots 08-C and 08-D.
