# Lot 08-C-R2 Funding attribution, account compatibility and security qualification

## Scope

Lot 08-C-R2 corrects the findings of the Lot 08-C-R1 audit that block Lot 08-D, offline and without any new venue access:

- **F2, funding attribution.** A venue funding settlement reaches engine accounting only when the engine proves that the whole venue position at the settlement time was its own. Otherwise the settlement is kept as an unresolved obligation, with its evidence. The adapter, the engine, reconciliation and the journal are all changed. The journal payload revision is defined and documented, and older records keep their meaning.
- **F3, account mode.** Only the standard (manual) mode, reported exactly as `disabled`, is supported. Every other mode fails closed. The official switching procedure is documented, and the software never changes the mode.
- **F4, order-history audit.** The offline correction is preserved. Grouping is now robust to repeated rows, equal timestamps, conflicting terminal statuses and inconsistent identities. A new read-only campaign plan is prepared but not approved or run.
- **F5, dependency security.** `serde_json` is upgraded to 1.0.157. Both advisories are checked against their official sources and reproduced in regression tests. The official `cargo-audit` run was refused by the session's execution policy and is reported as unavailable.
- Windows and WSL2 qualification on identical sources: the 139 inherited mutations plus 39 targeted ones, the oracles, allocation contracts, crash tests, signing vectors, WAL invariants and replay, and the audit package.

Not in scope: Lot 08-D, any account-specific observation, any signed action and any change to the account. `VenueObserved` stays unauthoritative and `VenueAttestation` stays sealed.

## Starting state

Lot 08-C-R1 (2026-12-07) observed the funded, manually traded Testnet account once, read-only. It left these findings open:

- F2: the adapter turned every BTC settlement into `Input::Funding`, which the engine applied whenever its own position was non-zero.
- F3: the account reported `default`, which the adapter accepted as standard by inference, while the coordinator held on `unsupported` for that run.
- F4: the order-history audit miscounted status rows. It was corrected offline only.
- F5: RUSTSEC-2026-0649 and RUSTSEC-2026-0650 affected `serde_json` 1.0.154, judged unreachable from venue input.

## Implementation

| Area | Change |
| --- | --- |
| Engine attribution (`mm_engine::attribution`) | `Timeline`: a ring of 1,024 fills preallocated at construction (32 KiB) that holds the traced segment. An anchor is an in-order engine fill with `startPosition` zero while the engine is flat. The trace breaks on a foreign, parked or out-of-order fill, on a `startPosition` mismatch and on lost facts. `attribute` applies the precedence ZeroPosition, NoAnchor, Broken, InFlux, EqualTimestamp, Evicted, PositionMismatch. A fill at or before an attributed settlement contradicts it |
| Engine inputs (`trading.rs`) | `Input::VenueFill`, `Input::VenueFunding` and `Input::ForeignActivity`. `venue_funding` recognizes duplicates and conflicts first, then attributes. An unattributed settlement is retained as `UnresolvedEvent::VenueFunding` (`FundingUnattributed`), blocks placement and is reprocessed by `Input::Retry`. `attribution_in_flux` adds reserved buy or sell quantity to the existing flux conditions. `Input::Funding` and `Execution(Fill)` keep their meaning |
| Risk writer (`risk/permit.rs`, `risk/monitor.rs`) | The new facts are admitted as private facts. A `VenueFill` addresses grants like the fill it carries. Monitor invalidation resets the timeline |
| Restatement | A successful restatement resets the timeline, and `heap_bytes` includes the ring. The restatement footprint contract is now 5,079,040 bytes (+32,768) |
| Adapter (`mm-hyperliquid`, `mm-app::account_data`) | Fill rows carry venue time and `startPosition` (`TimedFill`), and funding rows carry `szi` (`FundingSettlement`). The stream coordinator sends `VenueFill`, `ForeignActivity` for fills of known foreign orders, and `VenueFunding` |
| History candidates (`evidence::account_history`) | Funding rows must be attributed from the fill history: `szi` equals the running sum, or, with fills in the same millisecond, lies within the range those fills allow. Outside the range, or with a zero position, the result is `FundingUnattributed` and the attempt holds with `FinancialObligation`; this takes precedence over every ambiguity. Inside it, the result is `FundingAmbiguous` and the history is omitted |
| Journal (`execution_runtime.rs`) | Payload variants `venue_fill`, `venue_funding` and `foreign_activity`. Version 1 framing is unchanged. Older readers refuse the new variants, and a committed pre-revision fixture replays with its original meaning |
| Account mode (`private.rs`, `account_data.rs`, `testnet_observation.rs`) | `AccountMode {Standard, Unsupported(UnsupportedMode), Unread}`. Only `disabled` is standard. The diagnostics and the campaign report print `account_mode` and `account_mode_class` |
| Order-history audit (`testnet_observation/audit.rs`) | Rows are grouped by venue order id across coins. Coherence also requires the same coin, owner classification and client-identifier presence |
| Campaign plan | Revision 3 states the account-mode criterion, the grouping and the funding mapping. New digest `351a929d…`, not approved |
| Dependency | `serde_json` 1.0.154 → 1.0.157 (manifest requirement and lockfile; version and checksum only) |
| Tests | `r2_funding_attribution` (9 scenarios, including restatement); `r2_attribution_fence` (a new private session discards the trace at the risk writer); `r2_attribution_trace` (6,000 seeded venue simulations); runtime journal, replay and crash tests; coordinator and model updates; `attribution_allocations`; `serde_json_advisories` (5) and a stream envelope test; audit grouping test |
| Bench | `cargo bench -p mm-engine --bench attribution` |

## Decisions and trade-offs

- **Prove ownership, never infer it** ([ADR 0020](../adr/0020-funding-attribution-and-payload-revision.md)). Equal sizes are not ownership, and the position on arrival is not the position at the settlement time. The engine traces the venue position from a flat anchor through its own fills, using the venue's own `startPosition` on every fill. Every gap produces a refusal, never a guess.
- **Quiescence instead of ordering assumptions.** No ordering is documented within or across `userFills`, `userFundings` and `userEvents`. While an own order can still fill, an undelivered fill before the settlement cannot be excluded, so the settlement is retained and retried later. This favors false holds over unproven cash.
- **Retain, do not drop.** An unattributable settlement is a financial obligation with its full evidence (amount, `szi`, time, reason). It blocks placement until it is resolved.
- **Additive journal revision.** New payload variants instead of new semantics for old ones. Existing journals replay unchanged, and an old build holds on a new journal instead of misreading it.
- **The engine owns attribution.** The adapter only reports facts with venue times. A second position model in the adapter would duplicate the engine and could disagree with it.
- **Strict account mode** ([ADR 0021](../adr/0021-standard-account-mode.md)). `default` is undefined and cannot be selected through `userSetAbstraction`, so it is not treated as standard.
- **Accepted cost of F5.** In 1.0.157, `RawValue::from_borrowed` parses again, which doubles the market-data envelope split (below). The fix is accepted as is; avoiding the double parse is a Lot 11 candidate.
- **`cargo-audit` not bypassed.** The binary's digest matched the published one, but running it was refused. It was not run through WSL or by any other route.

## End-to-end data flow

1. The account stream delivers `userFills` and `userFundings` rows. `private::fill` and `private::funding` normalize them with their venue time, `startPosition` and `szi`.
2. The coordinator classifies each instrument fill. One of our orders, or an order not yet known, becomes `VenueFill`. A known foreign order becomes `ForeignActivity`. Rows of other coins or from before the session start are counted as foreign. Each instrument settlement becomes `VenueFunding`.
3. The writer journals each fact (`venue_fill`, `foreign_activity`, `venue_funding`) before applying it, like every input.
4. The engine applies `VenueFill` as an execution, then traces it. `ForeignActivity` breaks the trace at its time.
5. For `VenueFunding`, the engine checks the funding ledger for duplicates and conflicts, then for an already retained settlement with the same identity. It then attributes the settlement. If attribution succeeds, funding is applied and the attribution time recorded. If it fails, the settlement is retained and placement is blocked.
6. Later, when the engine is quiescent, `Input::Retry` reprocesses the retained settlement. It is applied only if the rule now holds.
7. Replay rebuilds the same timeline and obligations from the journal. A crash at any cut keeps the settlement retained at most once and never applied.
8. Reconciliation history follows the same rule. An attempt with an unattributable REST settlement holds, an ambiguous one omits the history, and the candidate stays `VenueObserved`.

## Testing and qualification

Environment: Windows 11 (x86_64-pc-windows-msvc) and Ubuntu on WSL2 (x86_64-unknown-linux-gnu), Rust 1.91.1 pinned, `--locked --offline`. Both platforms ran on the same final source (`source_tree_sha256 47af2e2b…`, the same `Cargo.lock` `0c54a13c…`). The WSL copy was checked identical to the Windows checkout with `diff -r` before the run. Evidence: `docs/benchmarks/08-c-r2-funding-account-security/<platform>/`.

| Check | Windows | WSL2 |
| --- | --- | --- |
| `cargo fmt --check`, `cargo clippy -D warnings` | Pass | Pass (inside the qualification) |
| Workspace tests | 676 passed, 0 failed, 9 ignored | 676 passed, 0 failed, 9 ignored |
| Inherited Lot 08 offline gate (29 checks: baselines, signing vectors, independent model, dependency tree, held execution) | 29 of 29 | 29 of 29 |
| Lot 08-B gateway probes | 4 of 4 | 4 of 4 |
| Inherited runtime, journal, recovery and audit steps (B2, D1, B4, B3) and their models | Pass | Pass |
| Lot 08-C adapter (76), coordinator (16), runtime WAL and crash tests (10), allocation contracts | Pass | Pass |
| Lot 08-C coordinator model with the R2 rules | 4,000 of 4,000 traces, 0 mismatches | Same |
| Held commands (plan printed, unapproved campaign refused, execution held) | Pass | Pass |
| R1 campaign tests | 9 passed | 9 passed |
| `r2-precedence` | R2 rule 0 mismatches; earlier rules disagree: `default` accepted 226, funding not attributed 60, ambiguity first 4 | Same |
| `r2-engine` (`r2_funding_attribution` 9, `r2_attribution_fence` 2, `r2_attribution_trace` 1) | 12 passed | 12 passed |
| Attribution model and ownership oracle | 6,000 of 6,000 simulations, 140,452 steps, 0 mismatches, 0 oracle failures | Same |
| `r2-allocations` | Initialization 17 blocks, 5,079,040 bytes; 0 blocks after (6,144 traced fills, 1,000 re-anchors, 100 retained and redelivered settlements); restatement bounds unchanged apart from the ring | Same |
| `r2-market-allocations` | Unchanged book contract (1,064 bytes per published update) | Same |
| `r2-advisories` (5 regression tests) | 5 passed | 5 passed |
| Advisory control on 1.0.154 | 5 of 5 fail (one by stack overflow) | 5 of 5 fail |
| R2 targeted mutations | 39 of 39 detected | 39 of 39 detected |
| Inherited mutations: R1 24, Lot 08-C 34, Lot 08-B2/B3/B4 46, Lot 07-R1 risk 35 | 139 of 139 detected | 139 of 139 detected |
| `compare.py` | 0 mismatches (fingerprints, trace digests, model counts, 178 mutation outcomes) | |

Seeded attribution classes (identical on both platforms): attributed 3,421; zero position 8,344; no anchor 12,880; broken 11,083; equal timestamp 1,339; in flux 815; position mismatch 657; evicted 127.

The first R2 mutation campaign left four gaps: a restatement or a new private session keeping the old trace, the adapter dropping `startPosition`, and a panicking crash worker removing its parent's directory, which made the run INVALID instead of DETECTED. Each gap was closed with a test (`a_restatement_discards_the_trace_it_replaced`, `r2_attribution_fence`, an assertion on `TimedFill`, `ManuallyDrop` in `r2_funding_crash_worker`). The four mutants were rerun and were then detected. The outputs from before the fix are kept outside the repository and are not part of the evidence.

Security:

- Fresh RustSec database scan of the final lockfile: 1,607 advisories, 200 registry packages, 0 vulnerabilities, 1 informational warning (`paste` 1.0.15 unmaintained, RUSTSEC-2024-0436, inherited). The R1 control lockfile still reports both `serde_json` advisories.
- Official `cargo-audit`: **not run**. The pinned binary's digest matched the published one, but executing it was refused by the session's execution policy. It was not bypassed. The owner must run it (see Reproduction).
- No credential, account address or signing key in source, tests or evidence; `package.py` checks every packaged file for unredacted addresses.

## Performance

Absolute performance is deferred to Lot 11. Following the owner's instruction, nothing was rerun only because of the host. Targeted A/B runs of the modified paths (`ab.py`) ran on the final source, five interleaved rounds per platform. Each round alternates the variant order, and serde_json 1.0.154 (the Lot 08-C-R1 manifest and lockfile) is the only difference.

`serde_json` 1.0.154 against 1.0.157, median of the five round medians, in ns:

| Path | Windows 1.0.154 | Windows 1.0.157 | Ratio | WSL2 1.0.154 | WSL2 1.0.157 | Ratio |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Market-data envelope split (`RawValue` borrow) | 1,721.8 | 3,711.5 | 2.16 | 1,670.6 | 3,741.9 | 2.24 |
| Market-data decode and validate | 4,026.9 | 4,074.9 | 1.01 | 4,172.6 | 4,445.1 | 1.07 |
| Market-data publish copy | 132.6 | 131.8 | 0.99 | 68.8 | 71.8 | 1.04 |
| Account fill page decode | 34,300 | 32,750 | 0.95 | 31,036 | 32,813 | 1.06 |
| Account funding page decode | 360,150 | 344,350 | 0.96 | 313,858.5 | 326,540 | 1.04 |
| Account order frame decode | 9.5 | 9.5 | 1.00 | 9.5 | 9.5 | 1.00 |

The envelope split is the only path with a material regression. 1.0.157 validates a borrowed `RawValue` again, which is the F5 fix itself, so the split parses the payload twice. That costs about 2 µs per market-data frame on both platforms. The other paths are within ±7%, which is round-to-round noise on these hosts. The cost is accepted. Removing the double parse (for example by deserializing the channel payload directly) is a Lot 11 candidate.

Engine attribution bench (`cargo bench -p mm-engine --bench attribution`), on 1.0.157, in ns (31 runs):

| Metric | Windows median | Windows p90 | WSL2 median | WSL2 p90 |
| --- | ---: | ---: | ---: | ---: |
| Round trip with fills as `Execution(Fill)` (pre-R2 path) | 1,015.7 | 1,095.8 | 1,056.0 | 1,167.4 |
| Round trip with fills as `VenueFill` (R2 path, traced) | 1,064.3 | 1,190.4 | 1,130.2 | 1,274.0 |
| `Timeline::attribute` over a full ring (1,024 fills, worst case) | 796.4 | 847.5 | 900.6 | 973.9 |
| One attributed `VenueFunding` through the trading state | 24.7 | 28.5 | 24.3 | 26.9 |

Tracing fills adds about 5% (Windows) and 7% (WSL2) to a place, acknowledge, fill and close round trip of two orders, or 25 to 40 ns per fill. The worst-case attribution scan stays under 1 µs and runs once per settlement (hourly), never per quote. None of these paths allocate after construction (see `r2-allocations`). Raw rounds are in `<platform>/ab/ab-raw.csv`.

## Clean-clone reproduction

From a clean clone with Rust 1.91.1, the locked dependency cache (`cargo fetch --locked` once if `serde_json` 1.0.157 is not cached) and the earlier `lot-*-audit.zip` archives at the repository root:

~~~sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked --offline -- -D warnings
cargo test --workspace --locked --offline
python docs/benchmarks/08-c-r2-funding-account-security/qualify.py <platform>
python docs/benchmarks/08-c-r2-funding-account-security/mutate.py <platform> --check
python docs/benchmarks/08-c-r2-funding-account-security/mutate.py <platform>
python docs/benchmarks/08-c-r2-funding-account-security/mutate.py <platform> --r1
python docs/benchmarks/08-c-r2-funding-account-security/mutate.py <platform> --c08
python docs/benchmarks/08-c-r2-funding-account-security/mutate.py <platform> --inherited
python docs/benchmarks/08-c-r2-funding-account-security/mutate.py <platform> --risk
python docs/benchmarks/08-c-r2-funding-account-security/ab.py <platform> --rounds 5
python docs/benchmarks/08-c-r2-funding-account-security/rustsec/advisory_control.py <scratch dir> <output file>
python docs/benchmarks/08-c-r2-funding-account-security/compare.py
python docs/benchmarks/08-c-r2-funding-account-security/package.py
python docs/benchmarks/08-c-r2-funding-account-security/package.py --verify
python -I docs/benchmarks/08-c-private-data-reconciliation/rustsec/scan.py <advisory-db clone> Cargo.lock
cargo-audit audit --no-fetch --stale --db <advisory-db clone> --file Cargo.lock   # owner, see Limits
~~~

`<platform>` is `windows-msvc` or `linux-wsl`. Use `py -3` on Windows and `python3` on Linux. On WSL, `wsl-campaign.sh` runs the same commands on a copy under `~` and copies the evidence back. Never share one `CARGO_TARGET_DIR` between two checkouts.

Expected results:

- Every qualification step reports exit 0. The summary line reports the inherited checks, the gateway probes and the R2 steps with no failure.
- `r2-precedence` reports zero mismatches for the R2 rule, and every earlier rule disagrees with the trace.
- `r2-attribution-model` reports zero mismatches and zero oracle failures over 6,000 simulations.
- The allocation contracts report the initialization footprint and zero allocations after it.
- Every mutation is `DETECTED` (39 + 24 + 34 + 46 + 35 = 178 per platform), with no `INVALID` or `SURVIVED` case.
- `compare.py` reports `mismatches 0`.
- `package.py --verify` verifies every path and finds no unredacted address.
- The RustSec scan reports no vulnerability in `Cargo.lock`, and one informational warning (RUSTSEC-2024-0436, `paste` 1.0.15 unmaintained, inherited).
- `advisory_control.py` shows each of the five regression tests passing on 1.0.157 and failing on 1.0.154, one of them by stack overflow.

No command contacts the venue. The qualification reruns the held commands (`--testnet-observe-plan`, an unapproved `--testnet-observe`, `--testnet-execution`), and each must refuse. A real campaign needs the private configuration, the printed plan and a fresh owner approval of its digest ([runbook](../08-testnet-runbook.md)).

## Limits

- **No venue evidence in this lot.** F2, F3 and F4 are corrected and qualified offline only. Live fills, funding, `userEvents` and the corrected audit grouping are unqualified on real data until an approved campaign runs plan revision 3 (`351a929d…`).
- **The Testnet account is unsupported as it stands.** It reported `default` on 2026-12-07. Every observation holds before any history request until the owner switches it to standard mode and an approved read-only run confirms `disabled`.
- **Attribution trusts the venue's rows.** `VenueObserved` has no completeness or continuity proof. In the seeded simulation, 3,421 settlements were attributed. In 4 of them the venue had withheld fills that netted out inside the traced segment, and in 4 the settlement's `szi` had been corrupted to a value that the engine's own fills happened to match. In every attribution the oracle confirms that the reported position equals the engine's own delivered fills since a flat anchor. These cases cannot be detected from the rows themselves. The rule is sound only for an account whose activity is the engine's alone and whose rows the venue delivers in full.
- **Attribution needs quiescence.** While an own order rests or a position change is in flight, every settlement is retained, so a quoting engine that is never flat retains hourly funding. Retry is manual (`Input::Retry`): nothing schedules it.
- **Bounded trace.** The timeline holds 1,024 fills. A settlement whose anchor has been evicted is retained (`Evicted`), and so is a settlement in the same millisecond as a fill (`EqualTimestamp`).
- **Legacy path.** `Input::Funding` is still accepted with its original meaning, for the simulated venue and for records written before this lot. The adapter no longer sends it.
- **One-way journal compatibility.** An older build holds at replay on a journal that contains the new payload variants, instead of reading it. That is intended, but rolling back the binary needs a new journal.
- **`cargo-audit` not run.** Running it was refused by the session's execution policy. The independent RustSec scan and the advisory regression tests stand in for it, but the owner must run the official tool before Lot 08-D.
- **Cost of the F5 fix.** The market-data envelope split is about twice as slow on 1.0.157 (see Performance). Absolute performance is deferred to Lot 11.
- WSL2 timings are not bare-metal Linux evidence.

## Engineering handoff

- **Why ownership is traced and not inferred.** A settlement pays on the venue position at the settlement time, and that position can include activity the engine never saw. Equal sizes prove nothing. The only safe proof is a continuous trace from a flat anchor through fills that are all the engine's own, checked against the venue's `startPosition` on each fill. Anything else is a refusal, never a guess.
- **Why retained and not dropped.** A refused settlement is still cash that moved. Dropping it would silently corrupt PnL and margin. Retaining it as an obligation keeps the evidence and stops placement until someone resolves it.
- **Why the journal gained variants instead of fields.** Adding `szi` to the old funding payload would change what old records mean. New variants leave old records exactly as they were and make old binaries refuse what they cannot read.
- **Why `default` is not standard.** It is a documented answer with no documented meaning, and it cannot be selected. Accepting it would be an inference about margin semantics.
- **What remains before Lot 08-D (authority).** Each item needs the owner's explicit approval:
  1. Switch the Testnet account to standard mode through the official interface ([runbook](../08-testnet-runbook.md#account-mode-standard-only)). The software never does this.
  2. Approve and run the read-only plan revision 3 once, to confirm `disabled`, the corrected audit grouping and the funding mapping on venue data.
  3. Run the official `cargo-audit` on the final lockfile.
  4. Dedicate the account to the engine. Manual activity breaks attribution, and every later settlement is then retained.
  5. Accept that financial obligations cannot be resolved from Hyperliquid evidence. `VenueObserved` stays unauthoritative, and `VenueAttestation` stays sealed until a source with an authoritative ordering key and a continuity proof is qualified. Retained settlements go through the operator-assisted path of specification section 9.
  6. Approve a signing wallet and its limits separately. That is Lot 08-D scope and is not started.
- **Interview questions this lot answers.** How to attribute funding without a position snapshot at the settlement time, why quiescence replaces ordering assumptions between independent streams, how to evolve a write-ahead log without reinterpreting history, and why a dependency advisory is fixed even when it is judged unreachable.

## Acceptance checklist

| Criterion | Result |
| --- | --- |
| F2: attribution corrected across adapter, engine, reconciliation and WAL | Met. `TimedFill` and `FundingSettlement` in the adapter; `Timeline` and `Input::VenueFunding` in the engine; the history enclosure rule in reconciliation; payload variants in the journal |
| F2: never attribute without proven ownership and continuity | Met. Seven refusal reasons with a fixed precedence. The ownership oracle has 0 failures over 6,000 simulations. Restatement and new private sessions discard the trace |
| F2: unresolved obligations kept with their evidence | Met. `UnresolvedEvent::VenueFunding` retains amount, `szi`, time and reason, blocks placement, survives replay and crashes, and is retried only through `Input::Retry` |
| F2: journal schema evolution defined; old records keep their meaning; existing journals preserved | Met. [Journal spec](../specs/08-execution-journal.md#lot-08-c-r2-payload-revision) and [ADR 0020](../adr/0020-funding-attribution-and-payload-revision.md). The committed pre-revision fixture replays unchanged. No journal file was modified |
| F2: model coverage, crash tests, targeted mutations | Met. Attribution model and oracle, coordinator model, funding crash cuts, 39 targeted mutations detected on both platforms |
| F3: standard mode only, exact value, official switching procedure, no automatic change | Met. `disabled` only; [ADR 0021](../adr/0021-standard-account-mode.md) and [runbook](../08-testnet-runbook.md#account-mode-standard-only); no code path sends `userSetAbstraction` |
| F3: unsupported modes fail closed | Met. Every other answer, and a mode not yet read, holds before history is used |
| F3/F4: account-specific access only under a separate read-only plan | Met. Plan revision 3 prepared (`351a929d…`). It is not approved and was not run |
| F4: offline correction kept; repeated rows, equal timestamps, conflicting terminal statuses and inconsistent identities tested | Met |
| F5: `serde_json` 1.0.157, advisories verified | Met. Official sources recorded; 5 regression tests pass on 1.0.157 and fail on 1.0.154; the RustSec scan reports 0 vulnerabilities |
| F5: official `cargo-audit` | **Not met: unavailable.** Execution was refused by policy and not bypassed. Owner action before 08-D |
| `VenueObserved` unauthoritative; `VenueAttestation` sealed | Met. No change to authority. The requirements that remain before 08-D are listed in the handoff |
| Windows and WSL on identical final sources | Met. Same source and lockfile digests; `compare.py` 0 mismatches |
| 139 inherited mutations preserved, targeted mutations added | Met. 139 + 39 = 178 of 178 detected per platform |
| Oracles, allocation contracts, crash tests, signing vectors, WAL invariants, replay | Met. All inherited steps pass |
| Targeted benchmarks of modified paths; no rerun for host conditions | Met. A/B of `serde_json` 1.0.154 against 1.0.157 and the attribution bench; absolute performance deferred to Lot 11 |
| Disk space checked; no source, journal, capture or evidence deleted | Met. 234 GB free on the host, 902 GB on WSL. Outputs from before the test fixes were moved outside the repository, not deleted |
| Deliverables: delivery report, benchmark evidence, ADRs, spec, runbook, architecture, roadmap, `lot-08-c-r2-audit.zip` | Met |
| No Mainnet, credential, `unsafe`, account change, signed action, Lot 08-D work, commit or push | Met |

## Decision

**GO** for Lot 08-C-R2 as an offline correction lot. F2, F3, F4 and F5 are corrected and qualified on both platforms, with one exception: the official `cargo-audit` run is unavailable in this session.

**NO-GO** for actual venue execution and for starting Lot 08-D. Before 08-D, the owner must take these actions in order (each needs explicit approval):

1. Switch the account to standard mode.
2. Approve and run plan revision 3 once.
3. Run `cargo-audit`.
4. Dedicate the account to the engine.
5. Approve a signing wallet separately.

No account-specific observation or signed action was performed in this lot.
