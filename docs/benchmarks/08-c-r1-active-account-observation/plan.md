# Lot 08-C-R1 read-only observation of the active Testnet account: plan

Status: **approved and run once (2026-12-07); the approval is consumed.** The outcome, the post-run audit correction and finding F3 are in [testnet-observation.txt](testnet-observation.txt) and the [delivery report](../../deliveries/08-c-r1-active-account-observation.md). Lot 08-D is not started. Execution stays NO-GO.

| Item | Value |
| --- | --- |
| Plan digest | `8afb5925188531573e72fbaeaf2bf3d55c02031e49b8d874223c376259cf05ca` |
| Configuration | Private, outside the repository (`observe-r1.json`): the same public trading account as Lot 08-C (`0xfbbca1…d833`), no signing wallet, `session_start_ms` 1796572800000 (2026-12-06T16:00:00Z), `trading_session` 1, `request_timeout_ms` 5000, `duration_ms` 60000 |
| Full plan text | Printed by `--testnet-observe-plan` and kept with the configuration; it names the full address, so it is not committed |
| Command after approval | `cargo run --locked --offline -p mm-app -- --testnet-observe <private observe-r1.json>` |

## Why a new campaign

The owner funded the Testnet account with mock USDC and traded BTC-PERP manually: several long executions, a limit order placed and canceled, trading fees, a funding payment, and a full close with realized PnL. The Lot 08-C campaign observed the account while it was empty, so none of this evidence has been qualified on real data. This campaign observes it read-only.

## History coverage

The history start is unchanged from Lot 08-C: 2026-12-06T16:00:00Z. The approved Lot 08-C run (2026-12-06T19:37:55Z to 19:37:59Z) found no order, fill, funding or position, and the `userFills` and `userFundings` snapshots were empty. All trading since funding therefore happened after this start. The audit also checks it: any stream snapshot row older than the start fails `history_start`.

## Changes made offline for this plan

| Change | Reason |
| --- | --- |
| The observation window is a fixed `duration_ms` that starts once every subscription is acknowledged and the initial snapshots have arrived. The command ends only when the window elapses or the account stream faults. Startup has a separate 30 s limit, and the final acquisition a 30 s limit | Lot 08-C limit: `duration_ms` was a deadline, and the command ended once acquisition completed |
| Every message on the account connection is counted once, by channel and phase (startup, window, final): data frames by channel, plus `subscriptionResponse`, `pong` and WebSocket control frames (new `ControlCounts` in the account stream). The report checks that the received total equals the sum of the classes | Lot 08-C limit: frames received during acquisition were counted but not classified |
| Update rows are classified by venue time against the connection time: live (more than 2 s after it), historical replay (more than 2 s before it), or boundary. Snapshot rows and REST rows are historical | Requirement: distinguish historical evidence from events received live |
| A missing `pong` is now `StreamError::Heartbeat`, distinct from `Deadline` | The normal end of the window must not look like a fault |
| A final acquisition at the window end, compared with the initial one (`window_stability`) | Sustained observation, not one snapshot |
| Report-only order decoding (`mm_hyperliquid::detail`) and `orderStatus` by venue order id | The engine path decodes foreign orders by identity only (sizes zero, price placeholder), so their statuses could not be checked against fills. The new decoder returns report values and never an engine input |
| A pure venue-consistency audit (`testnet_observation/audit.rs`) | Requirement: validate statuses, fill identities, fees, funding, realized PnL and the final position against venue responses |
| **Defect fix:** history attribution now runs before the equal-timestamp check (`evidence::account_history`, and the same order in the reference model) | See finding F1 |

Unchanged: `VenueObserved` stays non-authoritative in every mode, `VenueAttestation` stays sealed, the campaign has no writer or journal, and the execution runtime accepts only simulation mode.

## Findings from the review of the existing code

**F1. Equal timestamps hid foreign fills (fixed).** `account_history` returned `OrderingAmbiguous` before it checked which order each fill belonged to. Suppose foreign BTC fills shared a millisecond, as one market order crossing two resting orders does. The coordinator then dropped the history and built a candidate (`Submit`) instead of holding on `ForeignExposure`. For this account, a flat position with no open order, that candidate would have matched local state, so manual activity would have passed as verified. The fix checks attribution first. Evidence: the old precedence disagrees with the current trace on 60 of the 4,000 seeded scenarios. The updated model matches all 4,000. Reintroducing the old order makes the evidence test and the new coordinator test fail.

**F2. Funding is not attributed to a position (open, blocks Lot 08-D).** On the stream, the coordinator forwards every BTC funding settlement dated after the session start as a fact of the engine. The engine's `apply_funding` does not compare the venue position size (`szi`) with its own position. If a writer were attached, funding on a manually opened position would enter the engine's funding ledger. This campaign has no writer, so nothing can be adopted. The report counts such events as "mapped but not submitted", and the audit attributes each settlement to the fills that built its position. A fix touches the journaled `FundingEvent` (it carries no position size), so it needs its own decision before Lot 08-D.

## What the command does

1. Fetches public BTC metadata. Connects the account WebSocket, subscribes to `orderUpdates`, `userFills`, `userFundings`, `allDexsClearinghouseState` and `userEvents`, and reads the first public `l2Book` (separate connection).
2. When all five acknowledgements and the fills, funding and account snapshots have arrived, the 60 s window starts.
3. At window start, one worker (one request in flight, 600 weight per minute) runs the initial acquisition: `userAbstraction`, pass A (`clearinghouseState`, `frontendOpenOrders`), `historicalOrders`, paginated `userFillsByTime` and `userFunding` from the history start, and pass B. It then runs the audit reads: `historicalOrders` for report decoding, and `orderStatus` by venue order id for at most 32 BTC orders placed, updated or filled since the history start. The coordinator decides on the initial acquisition as in Lot 08-C.
4. The account stream is read for the whole window. Every frame is classified and offered to the coordinator, whose writer events are counted and never submitted. The heartbeat pings after 20 s and requires a pong within 5 s.
5. At window end, the final acquisition repeats step 3's acquisition while the stream stays open. Then the stream closes.
6. The report prints timing, message classification, historical evidence, live evidence, coordinator decision, audit summary, final acquisition and an owner-only detail section.

Requests: about 18 to 50 info requests in total (eight per acquisition with single pages, one `historicalOrders` and up to 32 `orderStatus`), with at most one in flight. No exchange endpoint, signature, order, cancellation, transfer, leverage or margin change.

## Audit checks

Each check reports PASS, FAIL or N/A. N/A means no evidence for that check; absence of evidence is not validation.

| Check | Venue responses compared | PASS when |
| --- | --- | --- |
| `history_start` | `userFills` and `userFundings` snapshots, history start | No snapshot row predates the start |
| `snapshot_matches_rest` | WebSocket snapshots and `userFillsByTime` / `userFunding` | Every snapshot row since the start is in REST with an identical payload (price, size, fee, start position, closed PnL, time, hash) |
| `fill_identity` | `userFillsByTime` | One identity `(oid << 64) \| tid` per row. Distinct `tid` and hash counts are reported |
| `order_fill_linkage` | `historicalOrders` and fills | Every fill's order is listed. For each order, the sum of its fills equals `origSz − sz`; `filled` has `sz = 0`; rejected has no fill. `triggered` or undocumented statuses fail |
| `order_status_by_oid` | `orderStatus` and `historicalOrders` | Status, original and remaining size agree for every checked order |
| `position_chain` | Fills (`startPosition`, side, size) | The first fill starts flat, and each fill starts where the previous one ended. Within one millisecond the start positions decide the order |
| `final_position` | Chain end, both passes of both acquisitions, last `allDexsClearinghouseState` frame | All equal. Open orders are reported |
| `realized_pnl` | Venue `closedPnl` and an independent exact average-cost recomputation from venue prices and sizes | Every fill within 0.000001 USDC, either gross or net of its fee (the convention is reported) |
| `fee_rates` | Fees and notional per fill | Rates within one liquidity class (taker or maker) differ by at most 1 ppm. The fee schedule itself is not validated |
| `funding_position` | `userFunding` `szi` and the fill chain | Each settlement's position equals the sum of the fills before it |
| `foreign_classification` | All orders, fills, funding and live rows | No row is classified as the engine's. Funding on a position built by foreign fills is reported as foreign |
| `window_stability` | Final and initial acquisitions | Fills, funding, positions and open orders are equal, or live financial rows explain the difference |

The summary adds totals: venue closed PnL, fees, funding, net trading result, account value, and account value minus the net result. The owner compares that last figure with the funded amount.

## Expected results

From the activity the owner described, the expected outcome is:

- All five subscriptions are acknowledged. The window is observed for 60,000 ms and ends by elapsing. Pings and pongs are counted.
- Historical evidence includes the manual orders (statuses `filled` and `canceled`), the long fills and the closing fill, fees, and one or more funding settlements. Live financial rows: none, unless the owner trades during the window. The owner must not trade during the run.
- Every order, fill and funding settlement is foreign: no client identifier in namespace 1. Engine rows: 0.
- Coordinator decision: `held: foreign_exposure`. No candidate is built, and nothing is submitted or adopted.
- Final position 0 with no open order in every source.
- Every audit check PASS, or N/A where the account holds no such evidence.

Outcomes that are evidence, not command failures:

- A `realized_pnl` or `fee_rates` FAIL is a finding about venue semantics (rounding or convention). It is reported with per-fill detail and not adjusted.
- A trigger order (TP/SL) or undocumented status anywhere in `historicalOrders` makes the engine path fail closed (`Unsupported`). The audit decoder still reports it. History-based checks are then N/A, and a revised plan would be needed.
- A stream fault ends the window early, fences the session (writer events counted) and is reported with its time.

## Owner steps

1. Read the full plan text kept with the private configuration and check the address, history start and duration.
2. Approve by replying with the digest above. The operator then records it as `approved_plan` and runs the command once.
3. Do not trade on the account during the run (about 1.5 minutes).
4. Compare the owner-only detail with the Testnet trade history: number of fills, sides, sizes, prices, fees, the funding payment, closed PnL and the final flat position.

Only the summary sections go into the repository. The owner-only detail (times, prices, sizes and amounts that could identify the account on the public tape) stays with the private configuration.

## Offline evidence for this plan

Windows 11, Rust 1.91.1, `Cargo.lock` unchanged, no dependency added.

| Command | Result |
| --- | --- |
| `cargo fmt --all -- --check` | pass |
| `cargo clippy --workspace --all-targets --locked --offline -- -D warnings` | pass |
| `cargo test --workspace --locked --offline` | 646 passed, 0 failed, 8 ignored (637 at the end of Lot 08-C) |
| Seeded coordinator trace and `model.py` | 4,000 / 4,000 traces, 32 / 32 statuses, 0 mismatches |
| Old precedence against the same trace | 60 mismatches (the F1 scenarios) |
| Reintroduced F1 defect | `history_requires_distinct_times_and_attribution` and `foreign_exposure_unsupported_modes_and_transport_failures_hold` fail |
| Held commands | Plan prints with its digest (exit 0); an unapproved run refuses before any network request (exit 1); `--testnet-execution` exits held (exit 1) |

The Linux (WSL) pass, the mutation campaigns, the benchmarks and the audit package ran after the campaign; see the delivery report.

## Known limits

- The orchestration of `observe` needs the live venue. It is not covered by an offline test; its parts (classification, audit, decoder, heartbeat, plan digest) are.
- Live versus historical classification depends on the local clock against venue time. The 2 s boundary class absorbs small skew, and larger skew would misclassify.
- The audit reads `historicalOrders` once more and decodes it independently. Engine ingestion of foreign rows is unchanged (identity only).
- F2 remains open and blocks Lot 08-D.
- The run found two further points, described in the delivery report. First, `historicalOrders` returns one row per status change, so the audit now groups rows by order (corrected after the run, not rerun against the venue). Second, the account mode is unsupported (F3), so the coordinator held on `unsupported`, not on `foreign_exposure` as expected above.
