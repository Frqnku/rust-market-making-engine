# Lot 08-C-R3 campaign 1 (plan revision 5, digest `cc2c7567…`): NOT QUALIFIED, operator sequence not performed

| Item | Value |
| --- | --- |
| Approval | Owner, 2026-12-08, one run of digest `cc2c7567f7ac59f9f74d2b0c618898d80e6cf642480bfa6a4d8eadc4bee9b5e6`. Consumed: the private configuration was reset to `approved_plan: null` after the run |
| Run | 2026-12-08, window 12:53:23.924Z to 13:03:23.933Z (13:53:23 to 14:03:23 Paris), exit status 0, report 11,621 bytes |
| Files here | `report-summary.txt`: every summary section of the report, the owner-only detail section removed. `console.txt`: standard error, unchanged (no address or identifier) |
| Private files | `observe-r3-report.txt` (SHA-256 `cf22cc44…`), `observe-r3-console.txt` (`06ff3002…`), `observe-r3-run1-approved.json` (`60bad8ff…`) in the private directory, outside the repository |
| Private report status | Found empty (0 bytes) during correction R3-F1: the private `observe-r3-report.txt` was last written on 2026-12-08 at 13:54:06Z, the start of campaign 2, which suggests an output redirection to this file name. Its SHA-256 at delivery was `cf22cc44…`. The redacted `report-summary.txt` here and the console output remain. The owner-only detail of campaign 1 is no longer available unless the owner holds another copy. Nothing in this lot writes to that file |
| Verdict | `NOT QUALIFIED (failed: live_funding, live_coverage; required but not applicable: live_orders, live_fills)` |

## What happened

The command ran exactly as planned. The precondition gate passed at T0 = 12:53:25.908Z, and the console announced the schedule, the S1 price (43,605) and the expected settlement at 13:00:00Z. The owner placed no order: they believed the orders were automated. The command never sends an order (plan: "never used by this command: … order"). With no manual activity, the live checks had nothing to observe, and the hardened verdict refused the qualification as designed.

This is an operating error, not a software defect. The engine and the command are unchanged. The runbook and the plan now state in bold that every order is placed by hand in the web interface.

## Evidence qualified by this run (real venue responses)

| Area | Result |
| --- | --- |
| Account mode (F3) | `userAbstraction` = `disabled` in both acquisitions (`account_mode_class=Standard`): the owner's switch is confirmed by the venue |
| Precondition gate | PASS on real data: flat on every coin, no open order, pass A = pass B, healthy stream, venue-valid S1 price 43,605 (90% of the bid 48,451, rounded down), order values 13.08 / 29.07 / 14.54 / 14.54 USDC, required withdrawable 31.98 USDC against 998.79 |
| Perps collateral | Account value and withdrawable 998.79 USDC at both acquisitions; `collateral_change` PASS (0 change, 0 rows) |
| Venue consistency audit | 12 checks, 0 failed, on the history read after the window: 3 fills, 1 settlement, 4 orders from 8 `historicalOrders` status rows |
| F4 grouping on the venue | `order_fill_linkage` and `order_status_by_oid` PASS on the same orders that failed in Lot 08-C-R1 (two status rows per order): the R2 correction holds against real responses |
| Realized PnL, fees, funding | closedPnl −0.1517 reproduced by the independent recomputation; taker fee rate 449.949 to 449.981 ppm, consistent within 1 ppm; the historical settlement's position equals the fill chain |
| Foreign classification | 4 orders, 3 fills and the settlement foreign, none applied; coordinator `held: foreign_exposure`, no candidate |
| Account stream | 600,009 ms observed window, 157 messages all classified, 29 pings and 29 pongs, no fault, 121 account frames all flat (`live_position` PASS) |
| Window stability | PASS: no row added, initial history unchanged, pass A = pass B |

## Not qualified (needs campaign 2)

Live order updates, a live cancellation, live fills, a non-zero streamed position and a live funding settlement. `live_orders` and `live_fills` were N/A and `live_coverage` and `live_funding` failed: none of them can pass without the manual sequence.

## Observations

- The stream sends `allDexsClearinghouseState` about every 5 s (121 frames in 600 s) even when nothing changes. Its rows count toward the per-channel limit (4,096), far above this window's needs.
- The initial acquisition took 1.98 s and the final acquisition and audit reads 3.1 s, within the 30 s limits.
