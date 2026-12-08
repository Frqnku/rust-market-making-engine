# Lot 08-C-R1 Read-only observation of the active Testnet account

## Scope

After the Lot 08-C campaign observed an empty account, the owner funded the Testnet account with mock USDC and traded BTC-PERP manually. That activity included several long executions, a limit order placed and canceled, trading fees, a funding payment, and a full close with realized PnL. Lot 08-C-R1 observes this account read-only and checks the evidence against venue responses. It covers:

- a sustained, fixed 60 s observation window, replacing the Lot 08-C deadline;
- classification of every account-connection message, and separation of historical evidence from events received live;
- a report-only venue-consistency audit of order statuses, fill identities, fees, funding, realized PnL and the final position;
- classification of the manual activity as foreign, with nothing adopted into engine accounting;
- one owner-approved campaign (plan digest `8afb5925…`), followed by the Windows and Linux (WSL2) qualification, the mutation campaigns and the audit package.

Out of scope, unchanged: Lot 08-D, any signed action, a signing wallet, order submission (still technically unavailable), Mainnet, the correction of finding F2, and any change to reconciliation authority. `VenueObserved` stays unauthoritative in every mode, and `VenueAttestation` stays sealed. No credential was read, and no dependency was added. `Cargo.lock` is unchanged.

## Starting state

Lot 08-C closed with:

- offline GO;
- read-only Testnet GO for the empty-account case only;
- execution NO-GO.

It recorded two campaign limits. First, `duration_ms` was a deadline, and the command ended once acquisition completed. Second, frames received during acquisition were counted but not classified. Orders, fills, funding and positions were unqualified on real data.

## Implementation

| File | Change |
| --- | --- |
| [account_stream.rs](../../crates/hyperliquid/src/account_stream.rs) | `ControlCounts`: acknowledgements, pongs, transport control frames and pings sent. A missing pong is `StreamError::Heartbeat`, distinct from the `Deadline` that ends a window |
| [detail.rs](../../crates/hyperliquid/src/detail.rs) (new) | Report-only decoder of `historicalOrders` and `orderStatus` rows: status class, sizes, price, trigger, reduce-only, times. It never produces an engine input |
| [info.rs](../../crates/hyperliquid/src/info.rs) | `InfoRequest::OrderStatusByOid` (weight 2) |
| [evidence.rs](../../crates/hyperliquid/src/evidence.rs) | F1 fix: history attribution runs before the equal-timestamp check |
| [testnet_observation.rs](../../crates/app/src/testnet_observation.rs) | Plan revision 2. It adds the fixed window (startup and final limits of 30 s each), message classification by channel and phase, live, replayed or boundary rows by venue time, initial and final acquisitions, audit reads, and a report with summary sections plus an owner-only detail section |
| [audit.rs](../../crates/app/src/testnet_observation/audit.rs) (new) | A pure venue-consistency audit with 12 checks. It uses exact rational average-cost PnL and groups `historicalOrders` status rows by order |
| [audit_tests.rs](../../crates/app/src/testnet_observation/audit_tests.rs), [account_data/tests.rs](../../crates/app/src/account_data/tests.rs) | Consistent manual-activity scenario, one failure per check, empty account, flips and shorts, formats, grouped status history, tied foreign fills |
| [model.py](../benchmarks/08-c-private-data-reconciliation/model.py) | The reference model applies the same attribution-first precedence |

## Findings

**F1. Equal timestamps hid foreign fills (fixed before the campaign).** `account_history` returned `OrderingAmbiguous` before it attributed fills. One market order crossing two resting orders produces fills in the same millisecond. With foreign fills like that, the coordinator dropped the history and built a candidate instead of holding on `foreign_exposure`. On a flat account with no open order, that candidate would have matched local state, so manual activity would have passed as verified. Attribution now runs first.

Evidence:

- On the seeded trace, the pre-R1 precedence disagrees with the current rule in 60 of 4,000 scenarios. The updated model matches all 4,000 (`r1-precedence`).
- The mutation `ordering_before_attribution` is detected.

**F2. Stream funding is not attributed to a position (open; blocks Lot 08-D; not corrected).** The coordinator forwards every BTC funding settlement after the session start as an engine fact. `apply_funding` does not compare the venue position size with the engine position. With a writer attached, funding paid on a manually opened position would enter the engine's funding ledger.

The campaign showed this exact case: one settlement on a position built by foreign fills. The command has no writer, so the settlement was only counted. The correction changes the journaled `FundingEvent`, which carries no position size, so it needs its own decision. Lot 08-D must not start before F2 is corrected and qualified.

**F3. The account mode is unsupported (new; Lot 08-D prerequisite).** `userAbstraction` returned a mode outside the supported standard set, most likely the unified mode the Testnet web interface enables by default. The perp clearinghouse reports an account value of 0 on a funded account, which is consistent with that mode. The coordinator therefore held on `unsupported`, the first rule it applies, rather than on `foreign_exposure` as the plan expected. The hold is correct and fails closed. Lot 08-D needs one of two things before any signed action:

- an account in a supported mode;
- a reviewed extension of the supported set.

The report does not print the raw mode string, which is a known limit.

**F4. Venue order history has one row per status change (audit defect, corrected after the run).** `historicalOrders` returned 8 rows for 4 orders. Each order appears as `open` and again with its terminal status (3 filled, 1 canceled), and both rows can carry the same timestamp. The audit treated each row as an order, so two checks failed:

- `order_fill_linkage`, because the open rows showed no filled size;
- `order_status_by_oid`, because the open rows did not match the terminal `orderStatus` answers.

The per-order data agree: 4 of 4 `orderStatus` answers match the terminal rows, and the 3 filled orders link to the 3 fills. After the run, the audit was changed to group rows by order and take the terminal row as the representative. An incoherent group fails: two terminal statuses, or a different side, original size or placement time. The regression test is `status_history_rows_are_grouped_by_order`, and the mutations `status_history_rank_ignored` and `incoherent_status_history_accepted` are detected. The corrected checks have not been rerun against the venue: the approval covered one run. The engine path is unaffected: it uses `historicalOrders` only for the order identity index (oid to owner), where repeated rows collapse into one entry (`indexed_orders=4` in the report).

**F5. New `serde_json` advisories (recorded; dependency unchanged).** A fresh RustSec database (2026-12-07) flags `serde_json 1.0.154` with two advisories published on 2026-12-06. Both are patched in 1.0.157:

- RUSTSEC-2026-0649: `RawValue` deserialized from a `Map` skips validation.
- RUSTSEC-2026-0650: stack overflow when parsing `Value` from untrusted input.

The workspace enables `raw_value`. Venue input is decoded from text into typed structs and borrowed `&RawValue`, a path that 0649 states is unaffected. The `Value` deserializer, which 0650 abuses, parses only the body that the simulation itself produced. Neither advisory is reachable from venue input in the qualified source. The patched release is not in the offline cache, and an upgrade changes the qualified source, so it is left for a separate change before Lot 08-D ([analysis](../benchmarks/08-c-r1-active-account-observation/rustsec/database.txt)).

## Campaign

The owner approved digest `8afb5925…` on 2026-12-07, and the campaign ran once: 2026-12-07T13:33:10Z to 13:34:15Z, exit 0. The approval is consumed. [Redacted report and analysis](../benchmarks/08-c-r1-active-account-observation/testnet-observation.txt).

| Observation | Result |
| --- | --- |
| Window | Configured 60,000 ms; observed 60,014 ms; ended by elapsing. 3 pings, 3 pongs |
| Account-connection messages | 24 received = 16 evidence frames + 5 acknowledgements + 3 pongs + 0 control frames; 16 of 16 evidence frames classified |
| Historical evidence | Two snapshots (3 fills, 1 funding settlement), and REST history identical to them. 4 orders (8 status rows), 4 of 4 `orderStatus` reads |
| Live evidence | No financial row received during the window. 14 clearinghouse-state frames, unchanged |
| Classification | 0 engine rows. 4 foreign orders, 3 foreign fills, 1 funding settlement on a foreign position; nothing applied or adopted |
| Coordinator | `held: unsupported` (F3); no candidate, no writer, nothing submitted |
| Audit (10 of 12 PASS) | PASS: history start, snapshot against REST, fill identity, position chain, final position (flat in six sources, no open order), realized PnL (venue `closedPnl` is gross and matches the exact recomputation), fee rates (taker, consistent within 1 ppm), funding against the fill-chain position, foreign classification, window stability. FAIL: order linkage and `orderStatus` agreement, both from F4 |
| Totals | Closed PnL −0.1517, fees 0.035753, funding −0.017999; net trading result −0.205452 USDC |

The owner-only detail is kept outside the repository with the private configuration: exact times, prices and sizes. It maps the activity to the owner's description:

- two buys;
- a limit buy that was canceled;
- one funding settlement;
- a reduce-only sell that closed the position.

## Decisions and trade-offs

- **Report-only decoding next to the engine path.** The engine decodes foreign orders by identity only, so it cannot check their sizes. A separate decoder gives the audit full values without widening what the engine accepts.
- **Audit outside reconciliation.** The audit compares venue responses with each other and produces a report, never an engine input. A PASS adds no authority, and a FAIL does not change the coordinator's decision.
- **Exact arithmetic.** Realized PnL is recomputed with exact rationals (average cost, flips and shorts), then compared per fill within 0.000001 USDC, either gross or net of fee. The convention is reported rather than assumed.
- **Live versus historical by venue time.** The stream gives no live marker. Rows more than 2 s after the connection are live, rows more than 2 s before it are replays, and anything in between is labelled boundary rather than guessed.
- **One run per approval.** The F4 correction is offline only. Rerunning it against the venue needs a new plan digest and a new approval.
- **No F2 correction and no dependency upgrade in this lot.** Both change journaled or locked inputs, and both were left out of scope by the owner's instruction or by the lot's scope rule.

## End-to-end data flow

1. `--testnet-observe <config>` checks that `approved_plan` equals the digest of the printed plan, then fetches public metadata and the book.
2. The account stream subscribes to five channels. Once every acknowledgement and snapshot has arrived, the window starts.
3. The acquisition worker runs the initial acquisition: account mode, two passes of state and open orders, and paginated fills and funding from the history start. It then runs the audit reads (`historicalOrders`, `orderStatus` by oid). The coordinator decides on the initial acquisition. Its writer events are counted but never submitted.
4. The stream is read for the whole window. Each message is counted by channel and phase, and each row is labelled live, replayed or boundary.
5. At window end, the final acquisition repeats step 3. The pure audit compares all responses, and the report separates summary sections from owner-only detail.

## Testing and qualification

All default tests are offline and deterministic. The workspace has 647 tests per platform (637 at the end of Lot 08-C) and 8 ignored workers or release probes run by the qualification scripts.

| Layer | Evidence |
| --- | --- |
| Account stream | Acknowledgement, pong and ping counts; a missing pong is a heartbeat fault, distinct from the deadline (paused-time test with a silent connector) |
| Report decoder and `orderStatus` by oid | Status classes, trigger and undocumented statuses, identity check of the answer against the requested oid |
| F1 | Tied foreign and unattributed fills hold in both the evidence test and a coordinator test; the reference model applies the same precedence |
| Campaign (`r1-observation`, 8 tests) | Plan digest and no credentials; live, replayed and boundary rows by venue time; a consistent manual-activity scenario passes all 12 checks and stays foreign; each inconsistency fails its own check; an empty account is N/A, not validated; exact average cost through flips and shorts; exact formats; status history grouped by order |
| Held commands | Plan prints with its digest (exit 0); an unapproved run refuses before any network request (exit 1); `--testnet-execution` exits held (exit 1) |

Final source tree SHA-256 `ad8ed6dfbfb6964c33a74215e2a4589415864157e1557b2b3d290e428d0781c6`, `Cargo.lock` `a0bd0ca8…` (unchanged), Rust 1.91.1, on both platforms: Windows 11 (x86_64-pc-windows-msvc, Python 3.13.2) and Ubuntu 22.04 on WSL2 (kernel 6.6.87.2, x86_64-unknown-linux-gnu, Python 3.10.12). Raw logs: [`docs/benchmarks/08-c-r1-active-account-observation/`](../benchmarks/08-c-r1-active-account-observation/README.md).

| Check | Windows | Linux (WSL2) |
| --- | --- | --- |
| `cargo fmt --check`, `clippy -D warnings`, workspace tests | pass, 647 passed, 0 failed, 8 ignored | pass, 647 passed, 0 failed, 8 ignored |
| Inherited gate (29 checks) and gateway probes (4) | pass | pass |
| Steps (18): Lot 08-B2 to 08-C steps, held commands, `r1-observation`, `r1-precedence` | pass | pass |
| Reference model | 4,000 / 4,000 traces, 32 / 32 statuses, 0 mismatches | identical |
| F1 precedence | current rule 0 mismatches, pre-R1 rule 60 | identical |
| Targeted R1 mutations | 24 / 24 detected | 24 / 24 detected |
| Lot 08-C mutations | 34 / 34 detected | 34 / 34 detected |
| Inherited execution mutations (Lots 08-B2 to 08-B4) | 46 / 46 detected | 46 / 46 detected |
| Inherited risk mutations (Lot 07-R1) | 35 / 35 detected | 35 / 35 detected |
| Fingerprints (335 rows) and mutation results (139 rows) | [comparison](../benchmarks/08-c-r1-active-account-observation/comparison.txt): 474 rows match, 0 mismatches | |
| RustSec (fresh database, 2026-12-07) | 2 vulnerabilities (`serde_json`, F5), 1 accepted warning (`paste`) | platform-independent scan, not repeated |

**Mutation campaign note.** In the first R1 campaign, the mutant `average_cost_direction_fixed` did not compile on either platform (untyped literal) and was reported INVALID, not counted as detected. The mutant was corrected to `let direction: i128 = 1;`. The whole R1 campaign was then rerun on both platforms, with 24 of 24 detected. The other three campaigns ran once.

**Performance.** Five release processes of 20 samples per workload and platform, run sequentially (never both platforms at once). The medians are host-limited ([host note](../benchmarks/08-c-r1-active-account-observation/benchmark-host.txt)). The Windows power profile was a vendor quiet mode (the CPU reported 2.3 GHz), and background applications were running. The inherited B3 workload is unchanged code and serves as the control. Against the Lot 08-C medians it slowed by 1.55 to 2.26 times on Windows and 1.68 to 1.84 on WSL2. The account workload slowed by 1.35 to 3.09 and 1.75 to 2.50, with the same split: cache-resident micro-operations slowed most and I/O-bound operations least. Writer heap (4,108,904 and 4,106,856 bytes) and runtime inline size (11,968 bytes) are identical to Lot 08-C. R1 changes nothing on the measured paths except the F1 reordering (`history_ns`), whose ratio lies inside the control range. Conclusion: no code regression is shown, but these figures are not an absolute performance reference. The Lot 08-C figures remain the reference. The campaign code is off the hot path: it runs only in the read-only command, and the audit and decoder never feed the writer. Comparisons: [Windows](../benchmarks/08-c-r1-active-account-observation/windows-msvc/raw/c08-baseline-comparison.csv), [Linux](../benchmarks/08-c-r1-active-account-observation/linux-wsl/raw/c08-baseline-comparison.csv).

**Audit package.** `lot-08-c-r1-audit.zip` at the repository root holds the source, the documentation, and the Lot 08-C and R1 evidence. `package.py --verify` checks every manifest entry against the archive and the working tree and rejects any unredacted address. The private configuration, the full plan text and the raw report are outside the repository and are not archived.

## Clean-clone reproduction

From a clean clone with Rust 1.91.1, the locked dependency cache and the earlier `lot-*-audit.zip` archives at the repository root:

~~~sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked --offline -- -D warnings
cargo test --workspace --locked --offline
python docs/benchmarks/08-c-r1-active-account-observation/qualify.py <platform>
python docs/benchmarks/08-c-r1-active-account-observation/qualify.py <platform> --benchmarks
python docs/benchmarks/08-c-r1-active-account-observation/mutate.py <platform>
python docs/benchmarks/08-c-r1-active-account-observation/mutate.py <platform> --c08
python docs/benchmarks/08-c-r1-active-account-observation/mutate.py <platform> --inherited
python docs/benchmarks/08-c-r1-active-account-observation/mutate.py <platform> --risk
python docs/benchmarks/08-c-r1-active-account-observation/compare.py
python docs/benchmarks/08-c-r1-active-account-observation/package.py
python -I docs/benchmarks/08-c-private-data-reconciliation/rustsec/scan.py <advisory-db clone> Cargo.lock
~~~

Expected results:

- Every qualification step reports exit 0.
- `r1_precedence` reports `current_rule_mismatches=0 pre_r1_rule_mismatches=60`.
- Every mutation is `DETECTED`.
- `compare.py` reports `mismatches 0`.
- `package.py` verifies every path, with no unredacted address.
- The RustSec scan reports the two `serde_json` advisories of F5 until the dependency is upgraded.

Use `py -3` on Windows and `python3` on Linux. The held commands of Lot 08-C (`--testnet-observe-plan`, an unapproved `--testnet-observe`, `--testnet-execution`) are rerun by the qualification. A real campaign needs a private configuration, the printed plan, and a fresh owner approval of its digest ([runbook](../08-testnet-runbook.md)).

## Limits

- The audit grouping fix (F4) is verified offline only. It has not been rerun against the venue.
- No financial event arrived live during the window, so live fills, order updates, funding updates, `userEvents` and live fencing remain unqualified on real data. The historical path is qualified for this account's evidence: 4 orders, 3 taker fills, 1 funding settlement and a flat close. Maker fills, partial fills, trigger orders, liquidations and non-USDC fees did not occur.
- The coordinator's `foreign_exposure` path was not reached on real data, because F3 holds first. It is covered offline.
- The report does not print the raw account-mode string.
- Live versus historical classification depends on the local clock against venue time. The 2 s boundary class absorbs small skew.
- The orchestration of `observe` needs the live venue and has no offline test. Its parts are tested.
- F2, F3 and F5 remain open.
- WSL2 timings are not bare-metal Linux evidence.

## Engineering handoff

- **Why status rows and not orders.** `historicalOrders` is a status log. Any consumer that reads statuses or sizes from it must group rows by oid and pick the terminal row. The engine reads only identities from it, so repeated rows are harmless there. The audit read statuses and did not group them, which F4 shows.
- **Why the hold said `unsupported`.** The coordinator checks account mode before exposure. That order is deliberate: in an unsupported mode, per-dex state is not meaningful, so exposure cannot be judged.
- **Why the window is fixed.** A deadline that ends at acquisition cannot show stability or live arrival. A fixed window plus initial and final acquisitions can.
- **What F2 needs.** A position-size field on the journaled funding fact, checked against the engine position before application, together with its WAL migration decision.
- **Interview questions this lot answers.** How to tell live events from replayed ones without a sequence number, why a status log is not an order table, how to recompute realized PnL exactly, and why a passing audit grants no authority.

## Acceptance checklist

| Criterion | Result |
| --- | --- |
| Entire trading history since funding included | Met. History start 2026-12-06T16:00Z precedes funding (the Lot 08-C run found the account empty); `history_start` PASS; complete windows |
| Sustained 60 s observation | Met. 60,014 ms observed, ended by elapsing, heartbeat 3 of 3 |
| Message classification and duration reporting corrected | Met. 24 of 24 messages classified by channel and phase; configured, observed and end cause reported |
| Order statuses, fill identities, fees, funding, realized PnL and final position checked against venue responses | Met with F4. Identities, fees, funding, PnL and the final position PASS. The two order checks failed from the audit defect; the per-order data agree, and the correction is tested offline only |
| Historical evidence separated from live events | Met. Separate report sections; 0 live rows |
| Manual activity classified as foreign and not adopted | Met. 0 engine rows; nothing applied; the coordinator held |
| Reconciliation authority restrictions preserved | Met. `VenueObserved` unauthoritative; `VenueAttestation` sealed; no writer or journal in the command |
| Plan digest approved before account-specific access; one run | Met. Digest `8afb5925…`; one run; approval consumed |
| No signed action, signing wallet or Lot 08-D work | Met |
| F2 documented as blocking Lot 08-D and not corrected | Met |
| Windows and WSL qualification, mutation campaigns, audit package | Met. Same source on both platforms; all steps pass; 139 of 139 mutations detected per platform; 474 comparison rows match; `lot-08-c-r1-audit.zip` verified. Benchmarks are host-limited, see Performance |
| RustSec | Not clean: 2 `serde_json` advisories (F5), judged unreachable from venue input; upgrade deferred |
| Documentation: specification, roadmap, architecture, runbook, evidence README | Met |
| No Mainnet, credential, dependency change, `unsafe`, commit or push | Met |

## Decision

**GO for Lot 08-C-R1 read-only observation of the historical evidence of the owner's account.** The approved campaign ran once and observed a sustained 60 s window, with every message classified. The following agree with venue responses:

- the manually generated fills (identities, the position chain, taker fees, gross realized PnL);
- the funding settlement;
- the flat final position.

The manual activity stayed foreign, and nothing was adopted. The two order checks that failed came from an audit defect (F4). The per-order data agree, and the correction is qualified offline but not rerun against the venue. Live events, maker and partial fills, trigger orders and the `foreign_exposure` path on real data remain unqualified.

**GO offline for the R1 code**: the F1 fix, stream accounting, the report decoder and the audit, on Windows and Linux (WSL2) from one source tree, with every mutation detected.

**Venue execution: NO-GO. Lot 08-D is not started and stays blocked.** Before any signed action:

- F2 (funding not attributed to a position) must be corrected and qualified; it was deliberately not corrected here.
- F3 (unsupported account mode) must be resolved.
- The F5 `serde_json` upgrade is recommended.
- The existing gates also remain: an authoritative history source or an owner-accepted procedure for unresolved obligations, and explicit owner approval.
