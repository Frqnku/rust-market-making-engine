# Lot 08-C-R3 campaign 2 (plan revision 5, digest `ef5de01b…`): 20 of 21 PASS, NOT QUALIFIED on a check defect (R3-F1)

| Item | Value |
| --- | --- |
| Approval | Owner, 2026-12-08, one run of digest `ef5de01b38af8d6575cae85e0163fb83e2698f262fc4b268a85a63be30f1e66d`. Consumed: the private configuration was reset to `approved_plan: null` after the run |
| Run | 2026-12-08, window 13:54:20.385Z to 14:04:20.390Z (14:54:20 to 15:04:20 Paris), exit status 0, report 12,978 bytes |
| Files here | `report-summary.txt`: every summary section, the owner-only detail section removed. `console.txt`: standard error, unchanged |
| Private files | `observe-r3-c2-report.txt` (SHA-256 `3847b737…`), `observe-r3-c2-console.txt` (`75be2eca…`), `observe-r3-c2-run-approved.json` (`5fa72ed1…`) |
| Verdict printed | `required checks: 21 (audit 12, live 9); PASS 20, FAIL 1, N/A 0`; `funding: required`; `verdict: NOT QUALIFIED (failed: live_orders)` |

## The 21 required checks

| # | Check | Result | Evidence |
| --- | --- | --- | --- |
| 1 | history_start | PASS | No row before the history start |
| 2 | snapshot_matches_rest | PASS | 3 fills and 1 settlement identical between the stream snapshot and REST |
| 3 | fill_identity | PASS | 6 fills, 6 distinct identities, trade ids and hashes |
| 4 | order_fill_linkage | PASS | 8 orders from 16 `historicalOrders` status rows (F4 grouping), all consistent with their fills |
| 5 | order_status_by_oid | PASS | 8 of 8 `orderStatus` answers agree with `historicalOrders` |
| 6 | position_chain | PASS | No continuity break; chain end 0 |
| 7 | final_position | PASS | 0 in the chain, both final passes and the last stream frame; 0 open orders |
| 8 | realized_pnl | PASS | closedPnl −0.1817 reproduced by the independent recomputation, 6 of 6 fills |
| 9 | fee_rates | PASS | Taker 449.941 to 449.997 ppm, consistent within 1 ppm |
| 10 | funding_position | PASS | 2 settlements, each on the fill-chain position |
| 11 | foreign_classification | PASS | 8 orders, 6 fills, 2 settlements foreign; none applied; 0 engine rows |
| 12 | window_stability | PASS | 4 rows added in the window (3 fills, 1 settlement), all received live with the same payload; initial history unchanged |
| 13 | preconditions | PASS | All held at T0 13:54:22.533Z; S1 price 43,554 (90% of 48,394, rounded); order values 13.07 to 29.06 USDC; required withdrawable 31.97 against 998.79 USDC; settlement expected at 14:00Z |
| 14 | account_mode | PASS | `disabled` in both acquisitions |
| 15 | perps_collateral | PASS | 998.79 USDC at T0, 998.732263 at the end, requirement covered |
| 16 | collateral_change | PASS | Account value change −0.057737 USDC = window closedPnl − fees + funding, difference 0 |
| 17 | **live_orders** | **FAIL** | 8 live rows for 4 orders (open 4, filled 3, canceled 1); none missing from `historicalOrders`; none placed or changed without a live update (two-way check passed); no status regression; **4 of 4 "with another status, side, size or owner"**: see R3-F1 |
| 18 | live_fills | PASS | 3 live fills identical to REST, all REST fills of the window received live |
| 19 | live_position | PASS | Window chain 0 → 0.0006 → 0.0003 → 0, all linked; 126 stream frames (54 changes) follow it in arrival order; last streamed 0 |
| 20 | live_funding | PASS | Live settlement at 14:00:00.035Z on 0.0003 BTC = the chain position, confirmed by the final history |
| 21 | live_coverage | PASS | After T0 only: an order seen open then canceled, live fills, a non-zero streamed position, flat at the end |

## Finding R3-F1: `live_orders` compares a size the adapter does not decode for foreign orders

- `mm_hyperliquid::private::normalize_order` decodes foreign rows (no engine client id, or another coin) for identity only. On purpose, it sets their `original` and `remaining` to 0 and their price to a placeholder. Every order in this campaign is foreign.
- `live_orders` (Lot 08-C-R3, `live.rs`) requires `historicalOrders.original == live.original`. For a foreign order this compares the venue's size (0.0006 or 0.0003) with 0, so every foreign order differs.
- **Reproduced offline** after the run, on a scratch copy and without changing the repository: a BTC `orderUpdates` row with no client id and `origSz` 0.0006 decodes to `owner=Foreign original=0 remaining=0 class=Filled`.
- **Why the offline qualification missed it.** The R3 test fixture built foreign live rows with real sizes, which the adapter never produces. The 49 mutations tested the rule, not the fidelity of its input.
- **Effect.** A false negative: the check can never pass for foreign orders, and in Lot 08-C-R3 every order is foreign. No unsafe effect: nothing was applied, and the verdict failed closed.
- **What the run still shows for orders.** Live updates arrived for every order the history shows changed in the window. Each order showed open, then its terminal status, with no regression. The terminal-status mix (1 canceled, 3 filled) equals the history's (O5 canceled, O6 to O8 filled in the private detail). Side and owner agreement cannot be confirmed from the report, because the size mismatch masks them.
- **Correction (proposed after the run, then approved by the owner and delivered as plan revision 6; see below).**
  - Compare size only when the live row carries it (the engine's own orders).
  - For foreign rows, compare status class, side, owner, coin and placement time.
  - Report each differing field separately.
  - Build the test fixture with the adapter's own parser.
  - This changes the plan text, so a new digest and a new campaign approval are required.

## After correction R3-F1: can this campaign be requalified offline?

**No. The verdict of record stays `NOT QUALIFIED (failed: live_orders)`.** Nothing below changes it, and no data was reconstructed.

The corrected `live_orders` compares nine fields of each order's last live `orderUpdates` row with `historicalOrders`. Requalifying offline would require the recorded values of both sides:

| Field | Live `orderUpdates` side, as recorded | `historicalOrders` side, as recorded |
| --- | --- | --- |
| Status | Per-class counts only (open 4, filled 3, canceled 1) | Per order (owner-only detail, O5 to O8) |
| Side, owner, instrument | Counts only (foreign 8, engine 0); no per-row side | Per order |
| Placement and status times | Phase counts only (live 8, replay 0, boundary 0) | Per order |
| Limit price, original and remaining sizes | Not recorded: the revision 5 adapter set them to placeholders, and the report printed no live row | Per order |

- The revision 5 report keeps per-row values only for the history, fills and settlements. The live order rows were reduced to counts. The console output holds the announcements only.
- Rebuilding the live rows from the history would compare the history with itself. That would be a reconstruction of missing data, which the owner excluded.
- The run is still useful evidence, and all of it is recorded above: 20 of 21 checks PASS on real responses. Live updates arrived for every order the history shows changed in the window, with no regression. The terminal-status mix equals the history's.
- Revision 6 records every live order row in the owner-only detail (`live order updates` section, ordinals only), so that a later campaign can be re-derived offline.
- Next step: campaign 3, plan revision 6, digest `3a19222798763240c9a20ed90de60f6ae09f5e7854705ee7b3dfaa63c4371251`, prepared and awaiting approval (see the [plan](../plan.md)).

## Timing of the manual sequence (T0 = 13:54:22.533Z)

| Step | Planned (Paris) | Venue time (Paris) | Deviation |
| --- | --- | --- | --- |
| S1 limit buy placed | 14:54:52.5 | 14:55:29.7 | +37.2 s |
| S2 cancel | 14:55:52.5 | 14:56:24.2 | +31.7 s |
| S3 market buy | 14:56:22.5 | 14:57:06.6 | +44.0 s |
| S4 market sell | 14:57:22.5 | 14:58:13.1 | +50.6 s |
| Funding settlement | 15:00:00.0 (expected) | 15:00:00.035 | on time, position 0.0003 held from 14:58:13 to 15:02:27 |
| S6 close | 15:02:22.5 | 15:02:27.3 | +4.8 s |
| Last action / stop | by 15:02:52.5 | 15:02:27.3 | 25 s before the stop; window closed 15:04:20 |

S1 to S4 were 32 to 51 s late, beyond the ±10 s guidance. The order of the steps was kept and the hold covered the hour with 147 s after it. Every action ended before the stop time, so no check depends on the deviation. The S1 order rested and was canceled unfilled at the printed price.

## Observations for Lot 08-D

- For the market orders, `userFills` arrived before the corresponding `orderUpdates`. The three fills were unattributed at arrival (stream tally: unattributed 3). The coordinator therefore mapped them to `VenueFill` without a client id (3), not to `ForeignActivity`. Fail-closed and never applied. Fill attribution must not assume that an order update precedes its fill.
- `userEvents` repeated the 3 fills and the settlement (4 duplicates, counted and ignored).
- These observations are recorded as Lot 08-D integration requirements in the [specification](../../../specs/08-c-private-data-reconciliation.md#12-read-only-testnet-campaign) (section 12), the architecture and the roadmap: a fill can precede its order update; attribution never depends on arrival order; `userEvents` duplicates stay idempotent; unattributed events stay blocking until their attribution is established. Since revision 6 the offline end-to-end test replays the campaign's raw frames in both arrival orders and requires the same checks.
- The stream sent 126 `allDexsClearinghouseState` frames (about 1 every 5 s), 54 of them with a change.
