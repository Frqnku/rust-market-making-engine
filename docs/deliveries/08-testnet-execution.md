# Lot 08-A Hyperliquid Testnet signing and journal foundations

## Status

Historical Lot 08-A delivery. This build supplies a durable fake-venue handoff, bounded Testnet account sampling and a Testnet action and signing codec. [Lot 08-B delivery](08-b-execution-gateway.md)

| Acceptance gate | Verdict | Remaining acceptance evidence |
|---|---|---|
| Offline execution architecture | **NO-GO** | Production-shaped venue permit and transport seam, durable replay of all relevant risk inputs and restatement, fault/model coverage of continuous recovery and protected transport |
| Testnet observation | **NO-GO** | Dedicated account and signer association observed on Testnet, full private stream qualification, collateral and authoritative reconciliation |
| Testnet order execution | **NO-GO** | Both prerequisite gates, exact owner-approved envelope, controlled order lifecycle, cancellation and settlement |

## Preliminary audit

The Lot 07-R1 archive manifest verified 674 files. Comparing its 137 existing Rust paths with this workspace showed six edited paths, confined to app dispatch and exports, adapter exports and the additive read-only risk permit description. The audit covered the actual risk and journal writers, Lot 04 trading and accounting, private-evidence fences, generation gates, journal quotas and Hyperliquid source.

The offline permit binds to its writer and ordinal, revalidates revision, deadlines and exposure state, and is consumed once. Cancellation applies only to the same live target and private epoch. Lost acknowledgement retains exposure and grants no retry authority. Writer replacement rotates the permit identity, preserves reservation and sticky reasons, and requires fresh private and recovery evidence.

The order store owns worst-case quantity and notional. It keeps reported-but-unapplied fills reserved, deduplicates executions across the retained scope, and correlates modify/cancel answers to their request identities. Lot 04 restatement requires current-boundary authoritative history. The original source denies venue authorization and seals VenueAttestation. Both controls remain active.

The official protocol pages were checked on 2026-12-04. Modify describes a cancel and place interaction without establishing the engine's atomic-amendment assumptions. Fixture-only modify signing and fake amendment exercise remain in scope. The intended live policy is sequential replacement after qualified terminal evidence. Hyperliquid's account REST and WS responses offer no documented common recovery boundary for the required ordering and coverage. Equal positions can hide offsetting executions and changes in fees or PnL. [Protocol audit](../specs/08-testnet-execution.md)

## Implementation and decisions

1. The offline scenario qualifies a simulated book and account, then explicitly activates the single risk writer.
2. Risk reserves and allocates identities for an exact order proposal. The coordinator synchronizes the intent and nonce before accepting a file-bound receipt.
3. Before any possible delivery, the coordinator synchronizes the handoff marker and consumes the exact permit through the current writer.
4. The fake venue can apply an action and discard the response. A timeout uses the original correlation and retains exposure. Partial fills and terminal facts pass back to the authoritative trading state.
5. On process loss, replay validates framing and re-derives reservations and identities from logged inputs. An unanswered handoff reconstructs as uncertain. An unused durable intent burns its nonce and identity. Recovery closes the private session and clears coordinator activation.

The bounded journal uses explicit little-endian framing, sequence and length checks and CRC-32C. Read-only cryptographic authority and financial authority are separate. Each durable receipt follows file sync. Unix creation also synchronizes directory metadata. Windows directory durability and actual power-loss behavior are unqualified. Corrupt and incomplete tails stay held. Logical emergency and control quotas are separate from ordinary records. Disk exhaustion may disable them all. The current payload schema covers the offline scenario subset. Group commit, authenticated WAL, rotation and repair are outside this prototype. [ADR](../adr/0015-durable-execution-boundary.md) [WAL specification](../specs/08-execution-journal.md)

The observer uses separate public and user-address sessions, with fixed Testnet TLS endpoints, size limits and deadlines. It validates account scope, initial snapshot markers and wallet association and gathers bounded read-only account, collateral, order, fill and funding evidence. Cash and fees use exact 10^-12 units. Diagnostic fill matching retains coin, time, tid, oid and transaction hash and refuses conflicting rows. This sample carries no accounting authority. The domain and engine gain no dependencies. The market capture format remains byte compatible.

## Signing and dependencies

The official Hyperliquid Python SDK 0.24.1, release revision 4e43627, generated five independent vectors for both placement sides, reduce-only as a wire field, fixture-only modify, both cancellation identifiers, expiry presence and absence, and unsigned nonce boundaries. Tests compare complete MessagePack encodings, action hashes and EIP-712 digests and recover the same signer from the wire signature.

| New direct dependency | Pin, declared MSRV and license | Role |
|---|---|---|
| alloy-primitives | 1.7.3, Rust 1.85, MIT or Apache-2.0 | Keccak, fixed byte and Ethereum integer types from maintained Alloy Core. [Upstream](https://github.com/alloy-rs/core) |
| alloy-sol-types | 1.7.3, Rust 1.85, MIT or Apache-2.0 | Typed EIP-712 domain and Agent digest generation with default features disabled. [Upstream](https://github.com/alloy-rs/core) |
| k256 | 0.14.0, Rust 1.85, MIT or Apache-2.0 | Recoverable secp256k1 ECDSA with precomputed tables and std. RustCrypto publishes security notes and audit history. [Release](https://github.com/RustCrypto/elliptic-curves/releases/tag/k256%2Fv0.14.0) |
| rmp-serde | 1.3.1, Rust 1.85, MIT | Named MessagePack maps from the same Rust types as JSON. [Upstream](https://github.com/3Hren/msgpack-rust) |
| zeroize | 1.9.2, Rust 1.85, Apache-2.0 or MIT | Clear temporary decoded secret and signed body buffers after use. This version was already present transitively. [Upstream](https://github.com/RustCrypto/utils/tree/master/zeroize) |

The signer accepts an injected reader, refuses primary account keys by address and avoids Debug and Display for secret or signed request types. The command-line path consumes no secrets. RustSec rejected the first k256 0.13.4 candidate because crypto-bigint 0.5.5 fell under a timing advisory. The final k256 pin resolves crypto-bigint 0.7.11. The lockfile also replaces yanked pin-project-lite 0.2.18 with upstream's soundness fix in 0.2.19. [Timing advisory](https://rustsec.org/advisories/RUSTSEC-2026-0387.html) [Pinning fix](https://github.com/taiki-e/pin-project-lite/issues/100)

## Reproduction

Run from the repository root with Rust 1.91.1, the native linker and cached locked dependencies. Select windows-msvc with the native Windows Python and linux-wsl with Python 3 on Ubuntu. The platform campaign runs the README checks, existing scenarios and independent oracles, then the Lot 08 checks and five release benchmark processes.

~~~sh
cargo fetch --locked
cargo run --locked --offline -p mm-app -- --execution-scenario
python3 docs/benchmarks/08-testnet-execution/qualify.py linux-wsl --benchmarks
python3 docs/benchmarks/08-testnet-execution/mutate.py linux-wsl
python3 docs/benchmarks/07-r1-risk-safety/mutate.py linux-wsl --output docs/benchmarks/08-testnet-execution/risk-r1-mutation/linux-wsl
python3 docs/benchmarks/08-testnet-execution/package.py --verify
~~~

The frozen transcript starts with explicit activation and exercises both sides, partial and duplicate fills, fake amend, explicit rejection, unknown placement and cancellation, account reconnection, sequential replacement, sticky halt and emergency cancellation. It ends with nonce and client ID recovery and Mainnet refusal. Process checkpoint tests kill the child owner and compare with separately persisted fake-venue effects. Repeating restart leaves external state unchanged. [Expected transcript](../../crates/app/tests/fixtures/execution-scenario.txt) [Evidence guide](../benchmarks/08-testnet-execution/README.md)

## Qualification and performance

Windows x86-64 MSVC and Ubuntu WSL x86-64 GNU each passed 562 Rust tests and all 34 scripted checks on Rust and Cargo 1.91.1. The capture regeneration test and the crash child worker are intentionally ignored by the normal Rust harness. The crash parent executes the child at all eight independent reference cuts. Both platforms detected all 13 Lot 08 mutations and all 35 inherited Lot 07-R1 mutations. The execution transcript SHA-256 is `611c2d202b591ace2edcd513468d0be239016496c53c118c1eb048a4413df5db` on both platforms. [Windows checks](../benchmarks/08-testnet-execution/qualification/windows-msvc/summary.txt) [WSL checks](../benchmarks/08-testnet-execution/qualification/linux-wsl/summary.txt)

The final lock audit passed with zero reported vulnerabilities and one unmaintained build-time macro dependency warning for paste 1.0.15. A disk exhaustion interrupted the first final Windows campaign. The completed Windows run used two build jobs and disabled incremental compilation after cleanup of disposable Lot 08 targets. The pinned Rust version and release profile were retained. [Final lock audit](../benchmarks/08-testnet-execution/rustsec.log)

Five release processes per platform measured each local codec and storage stage. Median process mean signing and JSON time was 34.45 microseconds on Windows and 45.24 on WSL. Median process mean for an individual 128-byte sync was 0.330 milliseconds on Windows and 1.392 on WSL. Instrumented release signing and JSON measured 4,608 allocations and 467,200 bytes across 256 iterations, with a peak of 644 live bytes on both platforms. Existing steady-state risk allocation checks passed. Live queue, transport, continuous recovery and end-to-end admission latency remain unmeasured. [Measurement guide](../benchmarks/08-testnet-execution/README.md)

## Testnet results and limitations

Both public Testnet runs resolved BTC at asset index 3 with size decimals 5, acknowledged the standard TLS subscription and accepted three snapshots. Windows returned the existing capture exit status 3 after file synchronization because directory entry durability was unavailable. The final WSL release synchronized the file and directory entry and exited 0. The private stage lacked an owner-supplied Testnet account, agent association and fictitious collateral. The observer cannot complete the venue evidence boundary. No signed order was sent. Numerical risk limits and test approval remain unset. [Redacted public observation](../benchmarks/08-testnet-execution/testnet-public.md) [Operator runbook and proposed action sequence](../08-testnet-runbook.md)

Venue execution still needs a qualified full history source and snapshot boundary, process-scoped signer identity, full durable restatement and risk replay, real-time revalidation inside the delivery path, startup and continuous reconciliation, emergency transport and controlled shutdown. The process-crash harness establishes behavior with the journal path present. Bare-metal, AArch64 and power-loss behavior remain unverified.

## Knowledge transfer

Trace a partial fill and an unknown cancel through the venue order, local reservation and cancellation request. Explain why the durable marker moves the crash boundary before the network syscall. Explain the distinct purposes of a CRC, successful sync and process file lock. Discuss wall-clock regression against the durable nonce floor and a separate monotonic deadline. Distinguish cryptographic signature validity from the authority of a user-address subscription.

## Acceptance checklist

- [x] Re-audit Lot 07-R1 authorization, reservations, fences and recovery. Preserve venue authorization refusal.
- [x] Fixed Testnet action domain and independent SDK digests, exact native BTC constraints and read-only public connection.
- [x] Offline durable intent, nonce and identity replay, process-crash uncertainty and frozen scenario.
- [ ] Complete qualified venue-permit architecture, full storage/fault/recovery model and protected network transport.
- [ ] Observe a dedicated Testnet account, establish authoritative private continuity and verify collateral and startup limits.
- [ ] Receive explicit owner-approved parameters, place and cancel controlled Testnet orders, prove terminal settlement and restart recovery.
