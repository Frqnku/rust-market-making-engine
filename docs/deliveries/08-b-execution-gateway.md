# Lot 08-B Execution gateway and durable recovery

## Verdicts

| Acceptance gate | Verdict | Remaining work |
|---|---|---|
| Lot 08-B gateway and full local durable recovery | **NO-GO** | Finish reusable runtime composition, exhaustive write-ahead inputs, preallocated identity ranges and asynchronous fault and recovery qualification |
| Complete Lot 08 architecture | **NO-GO** | Qualify private continuity, complete authoritative history, continuous reconciliation and venue attestation in Lot 08-C |
| Actual Testnet execution | **NO-GO** | Finish the preceding gates and complete the owner-approved controlled Testnet campaign in Lot 08-D |

No signed order was sent to Hyperliquid. Signed HTTP qualification used loopback. The execution CLI remains held before any credential read.

## Source audit

The audit traced Lot 08-A from its CLI through the WAL, fake venue, codec, `RiskEngine`, request ledger, order storage and `TradingState` restatement. The reusable infrastructure is the single risk/trading writer, generation revocation, exact order and accounting arithmetic, private epoch fencing, simulation permits, WAL framing and lock primitives, signing codec and read-only edge transports. The scenario owned configured fixture prices and valuation, direct synchronous append orchestration, simulated facts and a fixture-specific replay schema. Its one outstanding proposal simplified capacity accounting. It did not qualify actual transport, production valuation, all authoritative transitions, or venue evidence.

The original marker replay repeated live permit consumption at the recorded marker time. A stale live decision after storage can differ from that replay decision. The new replay deliberately preserves a possible handoff without producing an authorization token. The live coordinator checks the exact receipt and permits against the current writer after storage. The signed body carries the signing wallet address in process metadata, preventing a second key signing the same digest from borrowing the original wallet's marker.

## Implementation and end-to-end trace

1. The authoritative writer independently checks the proposal and reserves the predicted exposure. The coordinator queues the complete prepared intent and nonce. The WAL worker synchronizes the record and returns a receipt scoped to the open file and exact body.
2. The coordinator signs from the writer's exact reservation. It persists the signing digest, signer address and expiry in the marker, checks the marker receipt and revalidates the action and current risk state before consumption. The local consumption is the final authorization point. A venue can apply an action after local revocation races with physical delivery.
3. The fake venue can apply an action without returning an answer. Its response is admitted through the original request correlation. The trading writer alone updates orders, exposure, funding and position. Timeout keeps the original identity and conservative reservation. Sequential replacement requires terminal cancellation and fresh admission.
4. Replay scans and qualifies the WAL before publishing the candidate writer. An unanswered marker holds exposure. A durable unused intent retires while retaining its durable identities. Staged restatement evidence changes accounting only after its complete commit. Restart closes the private session and clears market eligibility. The shutdown records show whether local evidence settled the exposure.

Separate HTTP workers, pools and queue slots isolate an ordinary transport delay from emergency cancellation. The WAL stays globally ordered. Individual sync gives one clearly defined durability result per frame. Batching increases saturated raw storage throughput by amortizing sync, while a production wait window would add low-load and emergency latency. Bounded single-file WAL capacity limits memory and disk usage. Rotation needs a separate publication and state-preservation contract. [Decision record](../adr/0016-protected-execution-handoff.md) [Durable coverage matrix](../specs/08-b-execution-gateway.md#coverage-matrix)

## Reproduction

From a clean source checkout use pinned Rust 1.91.1, the native linker and an offline Cargo cache. Run the signed offline scenario and compare its output with the golden transcript. It exercises both sides, duplicate and partial fills, explicit rejection, unknown placement and cancellation, sequential replacement, funding, durable restatement, sticky halt and emergency cancellation. The checked transcript remains the Lot 08-A text to preserve its interface. Run the held CLI independently and expect exit status 1 before credential access. [Golden transcript](../../crates/app/tests/fixtures/execution-scenario.txt)

```sh
cargo run --locked --offline -p mm-app -- --execution-scenario
cargo run --locked --offline -p mm-app -- --testnet-execution
cargo test --locked --offline -p mm-app --lib forced_process_termination -- --nocapture
cargo test --locked --offline -p mm-hyperliquid --lib signed_transport -- --nocapture
```

The release campaign, numerical oracles, capture baseline and model commands are documented with raw evidence and platform details. [Reproduction and evidence](../benchmarks/08-b-execution-gateway/README.md)

## Dependency and secret review

The lockfile and Rust version are unchanged. The transport reuses the already pinned `ureq` rustls client. `paste` 1.0.15 is a compile-time procedural macro reached through `alloy-primitives` and `syn-solidity`, part of the Alloy signing dependency graph. RustSec classifies it as an unmaintained package and lists maintained alternatives such as `pastey`. Replacing the transitive dependency would require compatible upstream releases or an override and requalification of the signing dependency graph. This lot keeps the qualified pins. The offline audit used the cached advisory database, with one informational maintenance warning and no reported vulnerabilities in that database. [RustSec advisory](https://rustsec.org/advisories/RUSTSEC-2024-0436.html) [Lock audit](../benchmarks/08-b-execution-gateway/rustsec.log)

The signer uses bounded reader input and owns a key without `Debug` or `Display`. Temporary decoded secret buffers and signed payload storage use the existing zeroization design. Source, fixtures and loopback tests use public deterministic scalars. The WAL stores signer addresses and digests. Audit artifacts exclude actual credentials, signed operational traffic and compilation output. Secret zeroization reduces exposure of selected buffers. Other copies inside a process or runtime still require normal host isolation.

## Qualification and known limits

The documented baseline was 562 tests and 34 checks per platform, 13 execution mutants, 35 risk mutants and eight process-crash checkpoints. The initial local Windows baseline build exhausted available storage. Removing only its generated incremental cache recovered sufficient space. The native Windows and WSL build commands used pinned Rust with offline dependencies. See the evidence directory for exact outcomes.

Windows x86-64 MSVC and Ubuntu WSL2 x86-64 GNU each passed 574 Rust tests, including doctests, with two deliberately ignored maintenance or child-driver cases. Each platform passed the 29 inherited scripted checks and four Lot 08-B probes. These cover the workspace build and lints, release benchmark builds, allocation tests, the signing vectors, capture compatibility and CRC baseline, deterministic scenarios, numerical oracles, and bounded loopback HTTP. Each platform detected all 20 execution mutants, including the 13 inherited cases, and all 35 inherited risk mutants. The mutation summaries name the detecting execution tests. Five scenario fingerprints agree across platforms. The original source, lockfile, toolchain pin and the unchanged golden capture are cross-checked against the Lot 08-A audit archive. [Windows gate](../benchmarks/08-b-execution-gateway/qualification/windows-msvc-verified/summary.txt) [WSL gate](../benchmarks/08-b-execution-gateway/qualification/linux-wsl-verified/summary.txt) [Counts](../benchmarks/08-b-execution-gateway/final-counts.txt) [Fingerprints](../benchmarks/08-b-execution-gateway/cross-platform-fingerprints.txt) [Source scope](../benchmarks/08-b-execution-gateway/source-and-lock-diff.txt)

Four additional process-crash cuts cover a synchronized intent without coordinator completion, a synchronized marker before final consumption, and restatement before and after commit. The independent model checks both reserved quantity and notional. The new deterministic regressions cover foreign journal receipts, exact payload mismatch, late generation revocation, order substitution and wrong signer with the same digest, lost receipt, truncated or corrupt frames, bounded transport replies, action-level rejection and emergency queue isolation. The tests exercise old simulated grants, a fixture-level shutdown deadline and replay across multiple restarts.

### Performance

The table gives median mean and median p99 across five release processes. Timings are local to the instrumented workloads. WSL used its Linux temporary filesystem for the WAL samples. The offline scenario includes initialization, fake transport, shutdown and restart. Pool isolation uses deterministic loopback and worker tests. Runs were unpinned on a shared host with other qualification work. Lot 08-A reported 0.330 ms on Windows and 1.392 ms on WSL for the small sync. The current means are higher and the campaigns were unpaired. The measurement does not isolate a code regression. [Windows raw data](../benchmarks/08-b-execution-gateway/results/windows-msvc-verified/summary.csv) [WSL raw data](../benchmarks/08-b-execution-gateway/results/linux-wsl-verified/summary.csv)

| Workload | Windows mean / p99 | WSL mean / p99 |
|---|---:|---:|
| Signing and JSON | 48.4 / 70.1 µs | 56.0 / 117.0 µs |
| 128-byte framed WAL sync | 0.397 / 0.652 ms | 1.604 / 3.077 ms |
| Journal worker enqueue to matched receipt | 0.447 / 0.750 ms | 1.805 / 3.965 ms |
| 16 ordinary records and one emergency record, drained | 6.91 / 10.16 ms | 27.58 / 44.56 ms |
| Scan and synchronize 2,020 framed records | 15.97 / 22.25 ms | 6.60 / 10.01 ms |
| Complete offline scenario and recovery | 67.70 / 78.70 ms | 112.33 / 150.64 ms |
| Engine preflight, low occupancy | 245 / 300 ns | 350 / 684 ns |
| Engine reservation and permit, low occupancy | 411 / 800 ns | 653 / 2,476 ns |
| Engine permit revalidation, low occupancy | 45 / 100 ns | 61 / 108 ns |

With zero deliberate fill wait, raw 128-byte batches of 4 and 16 averaged 0.390 and 0.443 ms per sync on Windows, against 0.421 ms for one write. WSL averaged 1.507 and 1.690 ms per batch, against 1.573 ms for one write. Batch size 16 delivered about 15 times the single-write throughput on both systems. WSL p99 rose from 3.73 ms for one write to 4.67 ms for a batch of 16. The raw experiment skips framing and worker scheduling. The saturated worker row demonstrates the shared WAL's queueing cost. Retain individual sync for the mono-asset MVP and qualify any batch scheduler with isolated cancellation latency and a physical storage campaign.

Existing steady-state risk instrumentation measured zero allocations and zero bytes through 4,000 cycles. Signing and JSON measured 4,608 blocks, 467,200 bytes and a 644-byte peak across 256 iterations, matching Lot 08-A. The gateway adds bounded buffers and reply channels. Complete gateway allocation counts, persistent memory footprint and transport load sweeps remain open.

### Remaining acceptance work

The coordinator remains coupled to the fixed-price, fixed-config offline scenario. Its driver uses synchronous waits on a dedicated WAL worker. A general runtime still needs resumable signing and acknowledgement stages and revalidation during account, private session, position, reconciliation and timing changes. Full durable recovery needs arbitrary exact account and market events, all risk and trading inputs, persistence of complete control and fault traces, broader scenario coverage and a qualified recovered-clock mapping. Identity reuse before the first durable record requires a preallocation design and crash evidence. Venue authority issuance remains sealed and future work requires qualified financial evidence. Cancellation availability still depends on durable storage, private evidence and the venue. Full adversarial differential modelling, the entire requested mutation list, per-stage gateway allocations and emergency latency at production load remain open.

## Knowledge transfer

Explain how a synchronized marker can survive without any external order, and why replay keeps the reservation in that case. Trace one timeout from signed bytes to correlation and subsequent authoritative accounting. Distinguish exact payload durability, signer binding and financial authority. Explain why matching position totals cannot resolve a missing fill or fees. Compare the transport queues with the single ordered journal, and explain which resource failures can disable both lanes.

## Acceptance checklist

- [x] Exact signed offline handoff, bounded WAL worker, exact receipts and no live-order path through the CLI.
- [x] Protected signed HTTP transport and offline classification tests.
- [x] Simulated funding and commit-boundary restatement replay, unknown-reservation recovery and explicit shutdown disposition.
- [ ] General venue-gateway lifecycle and exhaustive replay, identity and fault qualification.
- [ ] Authenticated private session, authoritative history, continuous reconciliation, sealed venue authority issuance and production rate admission.
- [ ] Controlled signed Testnet actions and terminal settlement under explicit owner approval.

Lot 08-C prerequisites are an authenticated, scoped Testnet private session, a common account and history boundary, continuous gap detection with bounded buffering, exact execution and funding identities with authoritative order, terminal order and collateral evidence, and a sealed attestation that can be invalidated before handoff. [Integration contract](../specs/08-b-execution-gateway.md#lot-08-c-contract)
