# Lot 08-C Hyperliquid private data and reconciliation

## Scope

Lot 08-C connects read-only Hyperliquid Testnet account data to the engine:

- a typed account scope (Testnet only, one trading account, BTC perpetual, one trading session, USDC settlement);
- strict normalization of orders, fills, funding and margin into engine inputs;
- identity ledgers, paginated history with an explicit completeness assessment;
- observation sessions journaled in the WAL, with fencing after disconnects, overflow, malformed evidence and restart;
- a reconciliation coordinator that acquires evidence outside the writer and submits candidates through the journaled writer entry point;
- a read-only Testnet campaign that runs only after the owner approves its printed plan.

The adapter provides evidence; the engine decides. No order or position manager is duplicated in the adapter. The design is recorded in the [specification](../specs/08-c-private-data-reconciliation.md) and [ADR 0019](../adr/0019-venue-observed-evidence.md).

Out of scope, unchanged: Lot 08-D, any order submission (venue submission stays technically unavailable), Mainnet, wallet creation or funding, leverage changes, live amendments, liquidation handling, group commit, WAL compaction, strategies, paper trading, backtesting and the dashboard. No credential was used, no private key was requested and no action was signed. No dependency was added; `Cargo.lock` is unchanged. The market-data capture format is unchanged.

## Starting state

Lot 08-B4 closed with offline GO for recovery and emergency capacity (603 tests per platform, 81 inherited mutations detected, zero RustSec vulnerabilities). The engine already had reconciliation with evidence authority by provenance (ADR 0009), the risk writer's private-session fences (Lot 07-R1) and the WAL runtime (Lots 08-B2 to 08-B4). Lot 08-A had a sample observer for account data, which reported counts only.

## Protocol research

The documented Hyperliquid API was read on 2026-12-06 (sources, quotes and SDK revision `4e436273…` in the [specification](../specs/08-c-private-data-reconciliation.md#1-official-protocol-research)). The findings that shape the lot:

- Account data is read with the trading-account address. An API wallet address returns an empty result. Address-scoped requests and subscriptions are not authenticated.
- No global or per-stream sequence, no ordering of rows that share a millisecond, no statement that `tid` is unique, and no common REST and WebSocket consistency point are documented.
- `userFillsByTime` returns at most 2,000 rows per response, and only the 10,000 most recent fills are retrievable. Bounds are inclusive. Funding retention is not documented.
- `orderStatus` documents 29 status strings and `unknownOid` for a missing order.
- `userAbstraction` reports the account mode. Unified and portfolio-margin modes make per-dex state meaningless and are unsupported here.

Consequently authoritative history (`VenueAttestation`) cannot be built from documented guarantees. This is the central decision of the lot.

## Implementation

| File | Change |
| --- | --- |
| [scope.rs](../../crates/hyperliquid/src/scope.rs) | `Network::Testnet` (the only value), `TradingAccount`, `SigningWallet`, `AccountScope`, `ObservationSession`, address redaction, plan digest |
| [private.rs](../../crates/hyperliquid/src/private.rs) | Borrowed wire rows; status mapping; order rows with ownership, lot-step and lifecycle checks; fills with `ExecutionId = oid << 64 | tid`; funding; account mode; clearinghouse state. Pure functions, no I/O |
| [evidence.rs](../../crates/hyperliquid/src/evidence.rs) | Bounded fill and funding ledgers (duplicate, conflict, capacity), `HistoryWindow`, snapshots, order index, history attribution and ordering, candidate construction |
| [info.rs](../../crates/hyperliquid/src/info.rs) | Typed info requests with documented bodies and weights, `InfoSource`, bounded HTTPS client, `RequestBudget` |
| [account_stream.rs](../../crates/hyperliquid/src/account_stream.rs), [account.rs](../../crates/hyperliquid/src/account.rs) | Stream session bound to an `AccountScope`; normalized `Evidence` frames; shared decimal helpers |
| [restatement.rs](../../crates/engine/src/trading/restatement.rs), [authorization.rs](../../crates/engine/src/trading/authorization.rs), [records.rs](../../crates/app/src/execution_runtime/records.rs) | `HistoryProvenance::VenueObserved`, unauthoritative in every mode, WAL code 3 |
| [account_data.rs](../../crates/app/src/account_data.rs) | Acquisition, error classes, hold reasons, `Coordinator`, `Diagnostics`, acquisition worker, bounded event queue |
| [testnet_observation.rs](../../crates/app/src/testnet_observation.rs), [cli.rs](../../crates/app/src/cli.rs) | `--testnet-observe-plan`, approval digest, redacted read-only campaign |
| [account_data/tests.rs](../../crates/app/src/account_data/tests.rs), [trace_tests.rs](../../crates/app/src/account_data/trace_tests.rs), [account_tests.rs](../../crates/app/src/execution_runtime/account_tests.rs), [private_allocations.rs](../../crates/hyperliquid/tests/private_allocations.rs) | Coordinator, seeded trace, runtime WAL, replay, fencing, crash and allocation tests, release probe |

### Normalization

- **Decimals.** Prices and sizes use 10^-6 atoms; fees, funding, PnL and margin use 10^-12 USDC. Signs on unsigned fields, exponents, excess precision and overflow are refused. Nothing is rounded.
- **Ownership.** An order is ours only if its client order identifier carries the trading session in its upper 64 bits. Other rows are foreign: classified, never applied, never adopted.
- **Statuses.** `open` is live; `filled` is terminal filled and needs `sz = 0`; ten cancellation statuses are terminal canceled; `rejected` and the 15 `*Rejected` statuses are terminal rejected with no execution. `triggered` and any undocumented string are unsupported faults: they never release exposure. A live row produces `Acknowledged`; a cumulative execution produces an open `OrderReport`. No fill is inferred from an acknowledgement or a status.
- **Fills.** `ExecutionId = (oid << 64) | tid` is injective without assuming `tid` uniqueness. Fees must be in USDC; liquidation fills are unsupported. A duplicate with an identical payload is ignored; a different payload with the same identity is a conflict.
- **Funding.** Identity is the settlement time. Positive is received, negative paid. Funding never enters the cost basis or fees.
- **Account.** The clearinghouse state is a `VenueObserved` account observation. It is valid only in a supported account mode without foreign positions. It carries no mark, so it never values the position, never replaces the local cost basis and never authorizes exposure. Leverage must be cross; isolated or hedge positions are unsupported.

### Evidence assembly and completeness

`HistoryWindow` reads `[cursor, end]` pages with inclusive bounds, deduplicates the boundary millisecond and finishes on a short page. A full page on one millisecond is `NonProgressing`. Page budget (64), ledger capacity (16,384 rows) and the fill retention margin (9,000 of 10,000) make a window `Incomplete`. History enters a candidate only when no two fills share a millisecond and every fill belongs to one of our orders. Otherwise the candidate omits history (equal timestamps) or the coordinator holds (unattributed or foreign fills).

### Reconciliation protocol and authority

The coordinator separates the seven stages of the specification. Acquisition runs on a worker with one request in flight and a 600-weight-per-minute budget. It reads pass A, the history windows, `orderStatus` for uncertain orders and pass B. A candidate is built only when both passes agree, no financial stream fact arrived and the writer's venue sequence did not move. Terminal status rows for uncertain orders are delivered first as facts of the current session, with their fills. The candidate is `ReconciliationEvidence` with provenance `VenueObserved`.

`VenueObserved` is unauthoritative in every mode: it verifies and fails closed, but never resolves an obligation, never proves an absence and never restates. `Verified` therefore means only that the evidence matched local state. It never activates the runtime. The execution runtime still accepts only simulation mode, and venue execution remains `VenueExecutionUnavailable`.

### Observation sessions

Each connection journals `Private {session, connected: true}`. A disconnect journals `connected: false`. Overflow, malformed or unsupported financial evidence and identity conflicts also journal `QueueFault`, so the writer requires reconstruction; a later matching reconciliation does not clear it. Replay restores the highest session, and the coordinator continues strictly above it. A late fact of an older session is a recognized duplicate (`PrivateDuplicate`) or sets the private history gap (`PrivateSessionMismatch`).

## Decisions and trade-offs

- **No authoritative venue history.** The documented API cannot prove continuity or order, so `VenueAttestation` stays sealed and financial obligations stay held. False holds are preferred to an unproven release of exposure ([ADR 0019](../adr/0019-venue-observed-evidence.md)).
- **Lifecycle by facts.** An uncertain placement or cancellation is resolved by a terminal `orderStatus` row delivered as a fact, not by reconciliation evidence. `unknownOid` holds (`UnknownPlacement`).
- **Absence is not cancellation.** An order missing from `frontendOpenOrders` is never inferred canceled.
- **Snapshot rows are not facts.** Initial `isSnapshot` fills and funding predate the session; they are counted, not forwarded. Funding before the session start is not forwarded.
- **One journal.** Facts, candidates and session events use the existing WAL and its ordinary budget. Only submitted candidates are journaled, so failed or held attempts add nothing. No second authoritative journal exists.
- **Operator path.** The documented options are to stay held, to stop and verify every order terminal on the venue, or to start a new trading session from a flat, order-free account (specification section 9).
- **Approval digest.** The account-specific campaign is bound to the exact printed plan. Any change to the configuration changes the digest.

## End-to-end data flow

1. The stream task opens observation session N and subscribes to `orderUpdates`, `userFills`, `userFundings`, `allDexsClearinghouseState` and `userEvents`. The coordinator returns `Private {N, connected}`, which the writer journals.
2. Each frame is normalized in the adapter (`private`) and offered to a bounded queue. Overflow stops the producer and fences the session.
3. The coordinator maps frames to `PrivateFact {N, …}` events and submits them through `ExecutionRuntime::try_observe`, which preflights, journals (`Fact`, `Valuation`) and applies them in the risk writer.
4. The acquisition worker reads pass A, history windows, `orderStatus` and pass B under the request budget.
5. The coordinator assesses mode, stability, foreign exposure, completeness and attribution, then returns `Facts`, `Retry`, `Held(reasons)` or `Submit(candidate)`.
6. The candidate is journaled as `ReconcileExact` (provenance code 3) and verified by the engine. The coordinator maps the answer to `Verified`, `Held(FinancialObligation)`, `Held(Journal)` or `Held(Rejected)`.
7. `Diagnostics` reports public market health, account connection, session, account age, stage, obligations, uncertainty and execution eligibility, with no address.

## Testing

All default tests are offline and deterministic. The workspace has 637 tests per platform (603 at the end of Lot 08-B4) and 8 ignored workers or release probes run by the qualification scripts.

| Layer | Evidence |
| --- | --- |
| Adapter (`mm-hyperliquid`, 72 tests) | Decimal limits, every documented status, ownership, lot step, lifecycle consistency, fill identity, duplicates and conflicts, funding sign and session filter, account mode, clearinghouse validity with foreign positions, pagination (short page, boundary millisecond, non-progressing page, page budget, retention, capacity), request budget |
| Coordinator (16 tests) | Stream facts and foreign isolation, pre-session fills and funding, fencing, clean verification, no resolution or restatement from `VenueObserved`, tied and unattributed history, incomplete history, bounded retry, foreign exposure, unsupported modes, transport failures, uncertain placement and cancellation, missing live order, position and funding divergence, identity conflict, bounded queue |
| Seeded trace (4,000 scenarios) | Every scenario prints its inputs and outcome. The independent [model](../benchmarks/08-c-private-data-reconciliation/model.py) recomputes each outcome and the class of all 32 statuses (29 documented, `unknownOid`, two undocumented) from the specification, without production code: 4,000 of 4,000 and 32 of 32 match |
| Runtime and WAL | The candidate is journaled once and replays identically; failed and held attempts do not grow the WAL; ordinary quota exhaustion holds reconciliation and keeps halt capacity; fencing for disconnect, overflow, malformed evidence and conflict, including after restart |
| Process termination | A child process is killed at four cuts around the reconciliation commit (admitted, written, synced, durable), plus a power-loss image of the synchronized prefix. Committed candidates after reopen: 0, 1, 1, 1; power loss 0. The WAL stays contiguous |
| Allocations (dhat) | Decoding allocates a logarithmic number of blocks per page (16 blocks for 500 rows); a duplicate ledger insert allocates nothing; the clearinghouse state allocates one block |
| Held commands | Plan prints with its digest (exit 0); unapproved, example and execution commands refuse before any network use (exit 1) |
| Mutation testing | 34 targeted 08-C mutations, the 46 inherited execution mutations and the 35 inherited risk mutations, each run against the final source on both platforms |

Two targeted mutations survived the first campaign: forwarding stream funding from before the session start, and accepting a clearinghouse state with foreign positions as valid. Both were test gaps. The stream test now sends a pre-session funding row, and the adapter test checks that a foreign position invalidates the observation. Both mutations are detected in the final campaigns.

The Linux mutation baseline exposed a pre-existing intermittent failure: `Lock(WouldBlock)` when a test reopens a journal it has just closed. It reproduces on the Lot 08-B4 source (5 of 40 runs). Crash tests spawn worker processes, and with a vfork-style spawn the child still shares the open file descriptions of the test process until the kernel closes them during `exec`, after `spawn` has returned. In test builds only, the journal lock now retries `WouldBlock` for up to 2 s, the bound already used by the signer-store tests. Release builds are unchanged. Result: 0 failures in 80 runs ([evidence](../benchmarks/08-c-private-data-reconciliation/linux-wsl/lock-race.txt)).

## Qualification results

Final source tree SHA-256 `749bede3aa26994851d377982f45f4ee1b90aec626f65ab7e60f4aa43346bdaf`, `Cargo.lock` `a0bd0ca8…` (unchanged), Rust 1.91.1, on both platforms: Windows 11 (x86_64-pc-windows-msvc, Python 3.13.2) and Ubuntu 22.04 on WSL2 (kernel 6.6.87.2, x86_64-unknown-linux-gnu, Python 3.10.12). The raw logs are in [`docs/benchmarks/08-c-private-data-reconciliation/`](../benchmarks/08-c-private-data-reconciliation/README.md).

| Check | Windows | Linux (WSL2) |
| --- | --- | --- |
| `cargo fmt --check`, `clippy -D warnings`, workspace tests | pass, 637 passed, 0 failed, 8 ignored | pass, 637 passed, 0 failed, 8 ignored |
| Inherited gate (29 checks: offline gate, oracles, scenarios, WAL, crash, B2, B4, D1) | pass | pass |
| Gateway probes (4) and B3 audit probes with B4 semantics | pass | pass |
| 08-C steps (16): adapter, allocations, coordinator and trace, model, runtime, held commands | pass | pass |
| Independent model | 4,000 / 4,000 traces, 32 / 32 statuses, 0 mismatches | identical |
| Targeted 08-C mutations | 34 / 34 detected | 34 / 34 detected |
| Inherited execution mutations (Lots 08-B2 to 08-B4) | 46 / 46 detected | 46 / 46 detected |
| Inherited risk mutations (Lot 07-R1) | 35 / 35 detected | 35 / 35 detected |
| Fingerprints (321 rows) and mutation results (115 rows) | [comparison](../benchmarks/08-c-private-data-reconciliation/comparison.txt): 436 rows match, 0 mismatches | |
| RustSec | 0 vulnerabilities, 1 accepted warning (`paste` unmaintained) | skipped, see below |

**RustSec.** The advisory database was cloned fresh (revision `7720381b…`, committed 2026-12-05, 1,597 crate advisories). Running the downloaded `cargo-audit 0.23.0` binary (archive digests match the published ones) was not permitted in this session. Instead, [`rustsec/scan.py`](../benchmarks/08-c-private-data-reconciliation/rustsec/scan.py) applies every advisory's `patched` and `unaffected` requirements to `Cargo.lock`. It parses all 1,877 requirements in the database and flags a control lockfile of known vulnerable versions. Result: 0 vulnerabilities and the `paste` warning, the same result `cargo-audit` gave on the same lockfile and database revision in Lot 08-B4. The scan is platform-independent; WSL's Python 3.10 has no TOML parser, so it ran on Windows only. The owner can rerun `cargo-audit` with the command in the reproduction section.

**Performance.** Five independent release processes of 20 samples per workload and platform. Medians in nanoseconds (p99 in parentheses). A page is 500 rows; the order frame holds 64 updates; acquisition and decision cover 2,000 fills in four pages; stream fact is the mean per fact over 64 funding facts through the journaled writer.

| 08-C account workload | Windows | Linux (WSL2) |
| --- | --- | --- |
| Decode an order-update frame (64 orders) | 34,800 (102,700) | 28,445 (117,882) |
| Decode a fill page / funding page | 342,200 / 167,200 | 306,482 / 171,856 |
| Ledger insert of a page / duplicate page | 58,600 / 22,500 | 59,474 / 24,731 |
| History attribution and ordering | 39,450 | 20,445 |
| Simulated acquisition (two passes, 2,000 fills) | 14.2 ms | 13.2 ms |
| Coordinator decision (2,000 fills) | 195,750 | 126,041 |
| Stream fact mapping | 4,765 | 7,725 |
| Session fence (coordinator and writer events) | 21,150 | 39,920 |
| Candidate commit through the WAL (write and sync) | 399,250 | 1,434,138 |
| Replay of the journaled run | 16.1 ms | 3.4 ms |
| Bounded queue offer | 42 | 46 |
| Writer heap | 4,108,904 bytes | 4,108,904 bytes |

The account path is off the writer's hot path: decoding, ledgers and the decision run on the acquisition side, and the writer receives only journaled events. The writer heap of the inherited B3 workload is unchanged (4,106,856 bytes); the account workload's writer holds 2,048 bytes more. Engine hot paths still allocate nothing in steady state (B2 runtime allocation step). Decoding allocates: 16 blocks for a 500-row page, measured with dhat. No allocation-free JSON claim is made.

Inherited B3 workload against the Lot 08-B4 medians on the same platform ([Windows](../benchmarks/08-c-private-data-reconciliation/windows-msvc/raw/b4-baseline-comparison.csv), [Linux](../benchmarks/08-c-private-data-reconciliation/linux-wsl/raw/b4-baseline-comparison.csv)): on Windows, ratios from 0.93 to 1.13. The largest, `writer_event_ns` (2.3 to 2.6 µs), has a between-process CV of 29 %, so it is noise. Heap and inline sizes are unchanged. On WSL2 every timing is 0.59 to 0.69 of the Lot 08-B4 campaign, with identical heap figures. That is a host difference between campaigns, not a code effect, and WSL2 timings are not bare-metal Linux evidence.

## Clean-clone reproduction

From a clean clone with Rust 1.91.1, the locked dependency cache and the earlier `lot-*-audit.zip` archives at the repository root (the inherited gate verifies their golden hashes):

~~~sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked --offline -- -D warnings
cargo test --workspace --locked --offline
python docs/benchmarks/08-c-private-data-reconciliation/qualify.py <platform>
python docs/benchmarks/08-c-private-data-reconciliation/qualify.py <platform> --benchmarks
python docs/benchmarks/08-c-private-data-reconciliation/mutate.py <platform>
python docs/benchmarks/08-c-private-data-reconciliation/mutate.py <platform> --inherited
python docs/benchmarks/08-c-private-data-reconciliation/mutate.py <platform> --risk
python docs/benchmarks/08-c-private-data-reconciliation/compare.py
python docs/benchmarks/08-c-private-data-reconciliation/package.py
python -I docs/benchmarks/08-c-private-data-reconciliation/rustsec/scan.py <advisory-db clone> Cargo.lock
cargo-audit audit --no-fetch --stale --db <advisory-db clone> --file Cargo.lock
~~~

Expected: every qualification step reports exit 0, the model reports `traces=4000 matched=4000` and `mismatches=0`, every mutation is `DETECTED`, `compare.py` reports `mismatches 0`, and `package.py` verifies every path with no unredacted address. Use `py -3` on Windows and `python3` on Linux.

Manual checks of the held commands (offline):

~~~sh
cargo run --locked --offline -p mm-app -- --testnet-observe-plan docs/benchmarks/08-c-private-data-reconciliation/held-observe.json
cargo run --locked --offline -p mm-app -- --testnet-observe docs/benchmarks/08-c-private-data-reconciliation/held-observe.json
cargo run --locked --offline -p mm-app -- --testnet-execution
~~~

Expected: the plan prints with `plan digest: …` (exit 0); observation refuses with `the campaign is not approved` (exit 1) before any network request; execution exits held (exit 1).

## Limits

- Venue-observed evidence never resolves a financial obligation. A divergence, a quarantined fill or a lost event keeps the session held until an operator acts.
- History is omitted when two fills share a millisecond, which is common for one aggressive order crossing several resting orders. The candidate then verifies position and open orders only.
- Accounts with more than 9,000 fills in the session window, unified or portfolio-margin accounts, isolated or hedge positions, trigger orders, liquidation fills, non-USDC fees and foreign activity on the account are held as unsupported or incomplete.
- `userEvents` and `allDexsClearinghouseState` are used only as hints and for foreign-position detection.
- The request budget is local. Another process on the same IP shares the venue limit.
- The read-only Testnet campaign observed an empty account. It qualifies the empty case only: order statuses, fills, funding, positions, foreign activity, pagination, `userEvents` and live fencing remain unqualified on real data.
- `duration_ms` is a deadline, not a fixed observation time, and the report classifies only the frames received before acquisition starts.
- WSL2 timings are not bare-metal Linux evidence.

## Engineering handoff

- **Where evidence becomes input.** Only `mm_hyperliquid::private` turns wire rows into engine types, and only `Coordinator` turns them into writer events. Everything reaches the writer through `try_observe`, which preflights and journals before applying.
- **Why `VenueObserved` exists and grants nothing.** Provenance encodes what was proven. Venue-observed data can be checked but not trusted to be complete, so the authority table makes it unable to resolve, prove absence or restate in every mode.
- **Why `(oid << 64) | tid`.** The documentation does not state that `tid` is unique. The pair is unique if trades are unique per order, and the encoding is injective, so no collision is possible between orders.
- **Why two passes.** No REST/WebSocket consistency point exists. Two equal snapshots around the history read, with no stream fact and no writer change in between, are the conservative substitute. It is evidence of stability, not proof.
- **Why fencing writes a queue fault for malformed data.** A frame that cannot be applied is a lost fact for accounting purposes. Treating it like overflow keeps one recovery path (Lot 07-R1 reconstruction).
- **What to change for authoritative history.** A source with an ordering key and continuity proof (for example a qualified node feed) would construct `VenueAttestation` in a narrow verified boundary. Nothing else in the coordinator needs to change: the authority table decides.
- **Interview questions this lot answers.** How to reconcile without sequence numbers; how to paginate inclusive time windows without loss; why absence is not cancellation; how session identities fence late evidence across restarts; why a failed acquisition must not grow the WAL.

## Acceptance checklist

| Criterion | Result |
| --- | --- |
| Protocol research with sources, date and SDK revision; guarantees used and not used | Met. Specification section 1; 29 documented statuses verified against the official page |
| Typed account scope: Testnet only, one account, BTC perpetual, no Mainnet value, no network fallback, no wallet generation, no key for observation | Met. `Network` has one value; scope mismatches are refused; observation reads only the public address |
| Adapter provides evidence; no duplicated order or position manager | Met. `private` and `evidence` are pure; the engine applies facts and verifies candidates |
| Status mapping: no fill from an acknowledgement, absence is not cancellation, unsupported status never releases exposure, live amendments disabled | Met. Status tests and mutants `undocumented_status_releases_exposure`, `trigger_status_supported` and `acknowledgement_reports_fill` detected |
| Fill identity, duplicates and conflicts; funding identity and session filter | Met. Ledger tests; `fill_conflict_accepted` and `pre_session_funding_forwarded` detected |
| Account observations never replace the cost basis, never value exposure, no liquidation model, no leverage change | Met. `VenueObserved` account carries no mark; foreign positions invalidate it; `account_valid_with_foreign_positions` detected |
| History completeness with explicit pagination, retention, budget and capacity | Met. `HistoryWindow` tests; five pagination mutants detected |
| Seven-stage coordinator; no public constructor of external authority | Met. `VenueAttestation` sealed; `VenueObserved` unauthoritative in every mode; `venue_observed_authoritative` detected |
| Uncertain orders resolved only by terminal venue facts | Met. Placement and cancellation tests; `unknownOid` holds |
| Observation-session fencing, including after restart | Met. Four fence causes; stale sessions refused; late facts recognized or gapped; `stale_session_accepted`, `replayed_session_forgotten` and `overflow_keeps_continuity` detected |
| WAL integration: one journal, no growth on failed or held attempts, restart held until requalification and explicit activation | Met. Runtime tests; WAL length unchanged; replay identical; process and power-loss cuts |
| Request budget and diagnostics without address | Met. `RequestBudget` tests; diagnostics carry no address |
| Venue submission technically unavailable | Met. Runtime accepts only simulation mode; `--testnet-execution` exits held |
| Independent reference model, not calling production code | Met. 4,000 traces and 32 statuses, 0 mismatches on both platforms |
| 81 inherited mutations preserved and detected, targeted mutations detected, no compile failure counted | Met. 46 + 35 inherited and 34 targeted detected on both platforms |
| Five release processes per platform; median, mean, p95, p99, p99.9; no unmeasured allocation claim | Met. Summaries per platform; allocations measured with dhat |
| Final qualification on Windows and WSL with the same source and lockfile | Met. Source `749bede3…`, lockfile `a0bd0ca8…`, 436 comparison rows, 0 mismatches |
| RustSec | Met with a substitute: 0 vulnerabilities by an independent advisory scan of a fresh database; the `cargo-audit` run itself is skipped (not permitted in this session) |
| Documentation: specification, ADR, architecture, roadmap, README, security, runbook | Met. ADR 0019 |
| Audit package with verified manifest and no unredacted address | Met. `lot-08-c-audit.zip`; `package.py --verify` |
| No Mainnet, wallet, funding, private key, signed action, dependency, `unsafe`, commit or push | Met |
| Read-only Testnet observation of the owner's account | Met for the empty case only. Owner-approved plan `01b86de0…`, run 2026-12-06, exit 0: all five account subscriptions acknowledged, two equal passes, complete windows, empty `VenueObserved` candidate. No order, fill, funding or position existed, so their handling is not qualified on real data. [Report](../benchmarks/08-c-private-data-reconciliation/testnet-observation.txt) |

## Decision

**GO for Lot 08-C offline**: private-data normalization, evidence assembly, venue-observed reconciliation, observation-session fencing and WAL integration. Every offline criterion is met on Windows and Linux (WSL2) from one source tree.

**Read-only Testnet observation: GO for the empty-account case only.** The owner approved plan `01b86de0…` and the campaign ran on 2026-12-06 ([report](../benchmarks/08-c-private-data-reconciliation/testnet-observation.txt)). The adapter decoded real metadata, book, subscription acknowledgements, snapshots, account mode, account state, open orders and history windows, and built an empty venue-observed candidate from two equal passes. The account held no order, fill, funding or position, so none of their handling is qualified on real data. Absence of events is not evidence that they are handled.

**Venue execution: NO-GO.** Venue-observed evidence cannot resolve financial obligations, and the execution runtime stays simulation-only. Live Testnet execution remains NO-GO until Lot 08-D is delivered and the owner gives explicit approval.
