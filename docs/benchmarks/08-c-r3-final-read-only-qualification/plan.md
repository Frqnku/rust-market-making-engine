# Lot 08-C-R3 final read-only Testnet qualification: plan revision 6 (campaign 3 prepared, not approved)

Status: **campaign 1 ran once and is consumed (NOT QUALIFIED: the owner's manual sequence was not performed, see [campaign 1](campaign-1/README.md)). Campaign 2 ran once and is consumed: 20 of 21 required checks PASS, NOT QUALIFIED on `live_orders` because of a defect in that check (finding R3-F1, see [campaign 2](campaign-2/README.md)).** Revision 6 carries correction R3-F1 (approved by the owner): `live_orders` compares nine fields on the venue's values, with one diagnostic per field. **Campaign 3 runs revision 6. Its digest is prepared and awaits the owner's approval. Nothing has been run.** Revision 5 replaced revision 4 (`5ab44a7c…`), which was never approved. Lot 08-D is not started. Execution stays NO-GO.

**The command never places, cancels or closes an order. Every order of the sequence is placed by the owner, by hand, in the Testnet web interface.**

| Campaign | Digest | Configuration (private) | Status |
| --- | --- | --- | --- |
| 1 | `cc2c7567f7ac59f9f74d2b0c618898d80e6cf642480bfa6a4d8eadc4bee9b5e6` | `observe-r3.json`, `trading_session` 1 | Approved and run 2026-12-08 12:53Z; consumed (`approved_plan` reset to null); NOT QUALIFIED |
| 2 | `ef5de01b38af8d6575cae85e0163fb83e2698f262fc4b268a85a63be30f1e66d` | `observe-r3-c2.json` (SHA-256 `869138e9…`), `trading_session` 2 | Approved and run 2026-12-08 13:54Z; consumed (`approved_plan` reset to null); 20/21 PASS, NOT QUALIFIED (R3-F1) |
| 3 | `3a19222798763240c9a20ed90de60f6ae09f5e7854705ee7b3dfaa63c4371251` | `observe-r3-c3.json` (SHA-256 `22770d16…`), `trading_session` 3 | Plan revision 6. Prepared on 2026-12-08, **not approved, not run**; `approved_plan` null |

Campaigns 1 and 2 ran revision 5 and differ only by their trading-session namespace (1 and 2). Campaign 3 runs revision 6 in namespace 3. The engine submits no order in any of them, so every order stays foreign, and each plan text has its own digest and needs its own approval. An approval covers one run.

| Item | Value |
| --- | --- |
| Plan revision | `READ-ONLY TESTNET ACCOUNT OBSERVATION PLAN (Lot 08-C-R3, revision 6)` |
| Configuration (campaign 3) | Private, outside the repository: the same public trading account as Lots 08-C to 08-C-R2 (`0xfbbca1…d833`), no signing wallet, `session_start_ms` 1796572800000 (2026-12-06T16:00:00Z), `trading_session` 3, `request_timeout_ms` 5000, `duration_ms` 600000 (the maximum), `approved_plan` null. Same values as campaign 2 except the namespace |
| Full plan text | Printed by `--testnet-observe-plan` and kept with the configuration (campaign 3: `observe-r3-c3-plan.txt`, 9,364 bytes, SHA-256 `30361a64…`; campaign 2: `observe-r3-c2-plan.txt`, 8,994 bytes, `4d461a81…`; campaign 1: `observe-r3-plan-rev5.txt`, `b63e3b6d…`). It names the full address, so it is not committed |
| Print the plan | `cargo run --locked --offline -p mm-app -- --testnet-observe-plan <private observe-r3-c3.json>` (local only: reads the configuration, no network) |

Without the matching `approved_plan` the command exits with status 1 before any network request.

## Purpose

The owner switched the account from unified to manual (standard) mode and moved USDC from spot to perps. This campaign is the final read-only qualification before Lot 08-D:

1. **Owner preconditions, enforced by the command.** T0 is announced only when every precondition holds (`preconditions` check).
2. **Account mode (F3).** `userAbstraction` must answer `disabled` in both acquisitions (`account_mode`).
3. **Perps collateral.** Enough withdrawable collateral at T0, account value and withdrawable above zero in both acquisitions (`perps_collateral`). The account value change over the window must equal the window's closedPnl - fees + funding (`collateral_change`).
4. **The twelve historical consistency checks**, including the F4 grouping, on the history read after the window, so the window's own orders and fills are audited.
5. **Live behavior** from the owner's manual trading, counted only after T0: order updates and a cancellation reconciled in both directions, fills reconciled in both directions, streamed positions on the window's fill chain, a funding settlement when the schedule expects one (`live_orders`, `live_fills`, `live_position`, `live_funding`, `live_coverage`).
6. **A single verdict.** `QUALIFIED` only when every required check passes; a required `N/A` is not a pass.
7. **F2 mapping on live data.** Stream fills and settlements are mapped to `VenueFill`, `ForeignActivity` and `VenueFunding` and counted, never applied. Every order is foreign.

## Hardening since revision 4

| Change | Where |
| --- | --- |
| Precondition gate before T0: standard mode; BTC position zero in pass A, pass B, the account summary and the last stream frame; no position on another coin or DEX; no open order on any coin in both passes; pass A = pass B; no stream fault, coordinator neither fenced nor disconnected, live rows within limits; the sequence ends 60 s or more before the window closes. On failure the console prints `PRECONDITION FAILED … do not trade` and no T0 | `live::readiness`, `testnet_observation.rs` |
| S1 price and order values validated before T0: S1 = 90% of the first best bid rounded down to a valid venue price (5 significant figures, at most 6 - szDecimals decimals), below the bid; every size a multiple of the size step; S1, S3, S4 and S6 each worth at least 12 USDC (the 10 USDC minimum plus 20%); withdrawable at least 110% of 0.0006 BTC at the best ask | `live::readiness` |
| Live classification against the connection; coverage only from events more than 2 s after T0. Historical replay and boundary rows never count as live | `live::timing`, `live::qualify` |
| `live_orders` in both directions: every BTC order placed or changed live in `historicalOrders` must have a live update; per order, no status time going back and nothing after a terminal status | `live::qualify` |
| `live_fills` in both directions: every REST fill with a live venue time must have been received live with the same payload | `live::qualify` |
| `live_position` on the window chain: the added fills ordered by time and, at equal times, by start-position linkage from the initial position; every fill linked; the chain ends at the final position; streamed positions follow the chain in arrival order (repeats and skips allowed for cross-channel delays, never backwards) and the last one is the chain end | `live::Chain`, `live::qualify` |
| `live_funding`: required when the hold covers a full hour with 60 s after it (a live settlement within 60 s after the hour, on a non-zero position equal to the chain at that time, confirmed by the final history); otherwise `UNQUALIFIED`, not required, but an inconsistent settlement still fails | `live::qualify` |
| `QUALIFICATION VERDICT` section: the twelve audit checks and the nine live checks are required (`funding_position` and `live_funding` only when a settlement is expected); any FAIL or a required N/A gives `NOT QUALIFIED` | `live::verdict` |
| Report header names Lot 08-C-R3, plan revision 5 | `testnet_observation.rs` |

## Correction R3-F1 (revision 6)

Campaign 2 failed `live_orders` on a defect of the check: it compared the original size of a foreign `orderUpdates` row, which the adapter sets to 0, with `historicalOrders`. Revision 6 changes only the observation and qualification code:

| Change | Where |
| --- | --- |
| A foreign row of the instrument keeps the venue's limit price and sizes in `OrderRow::observed` when they decode on the size step (otherwise `None`, never zero, never a fault). The engine fields stay placeholders and no engine input reads `observed`. Rows of ours are unchanged and still fault on invalid values | `crates/hyperliquid/src/private.rs` |
| `live_orders` compares the last live row of each order with `historicalOrders` on nine fields: status, side, owner, instrument, placement time, status time, limit price, original size, remaining size. Each is `Agrees`, `Differs` or `Unavailable`; `Unavailable` fails like a difference. The note gives one count per field and outcome | `live::compare_order`, `live::qualify` |
| The owner-only detail keeps every live `orderUpdates` row (ordinals, no identifiers) with its per-field comparison, so that a later reading can re-derive the check | `live::order_rows_detail` |
| The stream rows are collected by one pure function, `live::LiveRows::collect`, used by the campaign and by the tests | `live.rs`, `testnet_observation.rs` |
| Fixtures built from raw venue messages: account WebSocket frames through the real `UserSession`, REST answers through the real parsers, then reconciliation, the live checks and the verdict, in both arrival orders | `live_tests.rs` |
| Plan text revision 6 and report header | `testnet_observation.rs` |

The manual sequence, the preconditions, the requests and every other check are unchanged.

The command still uses no exchange endpoint, signs nothing and sends no order. Requests are unchanged (about 8 per acquisition, plus at most 33 audit reads after the window). The execution engine is not modified.

## Owner preconditions

The command checks all of them at T0. Before starting, make sure that:

- The account mode is manual / standard (done by the owner, 2026-12-08).
- Perps withdrawable is at least 110% of 0.0006 BTC at the best ask: about 63 USDC at 95,000 USDC per BTC (`1.1 × 0.0006 × ask`).
- The BTC best bid is at least 44,445 USDC, so that S1 at 90% (rounded down) is worth 12 USDC. Below that, the command prints `PRECONDITION FAILED`: do not trade.
- No open order and no position on any coin. No other observation, engine process or API session on the account.
- The Testnet web interface is open on BTC-PERP, ready before the command starts.

## Run (after approval only)

1. Only after the owner's explicit approval of campaign 3, set `"approved_plan": "3a19222798763240c9a20ed90de60f6ae09f5e7854705ee7b3dfaa63c4371251"` in the private `observe-r3-c3.json`.
2. Build before the start window, so compilation does not delay the start:

   ~~~powershell
   cd C:\Users\ugoti\Desktop\DeFi\rust-market-making-engine
   cargo build --locked --offline -p mm-app
   ~~~

3. Start between **HH:53:30 and HH:56:00 UTC** (UTC, not local time). The report goes to a private file through `cmd` redirection, which keeps its bytes unchanged; progress stays on the console:

   ~~~powershell
   cmd /c ".\target\debug\mm-app.exe --testnet-observe C:\Users\ugoti\mm-testnet-private\observe-r3-c3.json > C:\Users\ugoti\mm-testnet-private\observe-r3-c3-report.txt"
   ~~~

4. Follow the console. Do nothing until `preconditions hold` and `T0 = … the manual sequence may start`. If the console prints `PRECONDITION FAILED`, do not trade: the command still completes its read-only window and the report records the cause.

## Manual sequence (Testnet web interface, BTC-PERP only)

**The owner performs every step by hand. The command only observes: if nobody trades, nothing is qualified (campaign 1).**

T0 is the end of the initial acquisition, normally 2 to 10 s after the window opens. The console prints the UTC time of every step and the exact S1 price. Perform each step within ±10 s of its printed time.

| Step | Time | Action | What it qualifies |
| --- | --- | --- | --- |
| S1 | T0+30 s | Limit **buy 0.0003 BTC**, GTC, not post-only, at **exactly the printed S1 price**. It must rest | Live `orderUpdates` `open` after T0 |
| S2 | T0+90 s | **Cancel** the S1 order | Live cancellation after T0 |
| S3 | T0+120 s | Market **buy 0.0006 BTC** | Live fill, non-zero position |
| S4 | T0+180 s | Market **sell 0.0003 BTC**. 0.0003 BTC long remains | Second fill, position change |
| S5 | T0+180 s to T0+480 s | **Hold**. With a start between HH:53:30 and HH:56:00, the next full hour falls inside the hold with at least 60 s after it; the console confirms `a live settlement is expected and required` | Live `userFundings` settlement (required when expected) |
| S6 | T0+480 s | **Market close** the whole BTC position (reduce-only), then check that no BTC order is open | Flat end, final fill |
| Stop | T0+510 s | Nothing until the command ends (about 90 s later, after the final reads) | Final acquisition on a quiet account |

Never transfer, change leverage, margin or mode, or trade another coin during the window. If a step fails (rejection, partial fill, missed time), do not improvise further steps. Close any BTC position after the command ends, and keep the console output with the report.

## Expected results

| Section | Expected |
| --- | --- |
| Console | Window open; `preconditions hold: …` with the mode, account value, withdrawable, S1 price, order values and required withdrawable; T0 and the schedule; `funding: … expected and required`; window closed |
| Historical evidence | `account_mode=disabled account_mode_class=Standard`, complete windows, `pass_a_equals_pass_b=true` |
| Coordinator | `held: foreign_exposure` or another hold: every order on the account is the owner's. No candidate submitted. Writer events include foreign activity and venue settlements, never applied |
| Venue consistency audit | 12 checks, 0 failed. `window_stability` reports the added rows (3 fills and 1 settlement), all received live |
| Live qualification | 9 checks, 0 failed: `preconditions`, `account_mode`, `perps_collateral`, `collateral_change`, `live_orders`, `live_fills`, `live_position`, `live_funding`, `live_coverage`. `live_orders` reads `last live row agrees with historicalOrders on every field for 4; … fields that differ (orders): none; fields unavailable (orders): none` |
| Owner-only detail | A `live order updates` section with every live row and, on the last row of each order, `history: every field agrees` |
| Qualification verdict | `required checks: 21 (audit 12, live 9); PASS 21, FAIL 0, N/A 0`; `funding: required`; `verdict: QUALIFIED (read-only observation only; execution stays NO-GO)` |
| Final | `HELD: venue-observed evidence is not authoritative; this campaign does not qualify execution` |

If the start time puts no full hour inside the hold, `live_funding` is `N/A` with `UNQUALIFIED`, `funding: UNQUALIFIED`, and the verdict can be `QUALIFIED` for everything except funding. An unexpected value, a FAIL, a required N/A or a fault is recorded as found. It is not retried without a new plan and approval.

## Offline qualification of revision 6

Run on identical sources on Windows and WSL (see the delivery report for results; the revision 5 results are archived in [revision-5](revision-5/README.md)):

~~~bash
python docs/benchmarks/08-c-r3-final-read-only-qualification/qualify.py <platform>
python docs/benchmarks/08-c-r3-final-read-only-qualification/mutate.py <platform>         # 71 R3 targeted mutations (49 + 22 for R3-F1)
python docs/benchmarks/08-c-r3-final-read-only-qualification/mutate.py <platform> --r1    # 24 inherited R1 mutations
python docs/benchmarks/08-c-r3-final-read-only-qualification/mutate.py <platform> --r2    # 39 inherited R2 mutations
python docs/benchmarks/08-c-r3-final-read-only-qualification/mutate.py <platform> --c08   # 34 inherited 08-C mutations
~~~

## Official cargo-audit check (owner, independent of this campaign)

Downloads the official cargo-audit 0.23.0 release, checks its published digest, and audits the final lockfile against a freshly fetched advisory database:

~~~powershell
$dir = "$env:USERPROFILE\mm-tools\cargo-audit-0.23.0"
New-Item -ItemType Directory -Force $dir | Out-Null
Invoke-WebRequest "https://github.com/rustsec/rustsec/releases/download/cargo-audit/v0.23.0/cargo-audit-x86_64-pc-windows-msvc-v0.23.0.zip" -OutFile "$dir\cargo-audit.zip"
if ((Get-FileHash "$dir\cargo-audit.zip" -Algorithm SHA256).Hash -ne "AAFEB61206730029601A72E669A12231F8674427E6248D02F6CB382CB36D56B4") { throw "digest mismatch: do not run" }
Expand-Archive "$dir\cargo-audit.zip" -DestinationPath $dir -Force
cd C:\Users\ugoti\Desktop\DeFi\rust-market-making-engine
& "$dir\cargo-audit-x86_64-pc-windows-msvc-v0.23.0\cargo-audit.exe" audit --file Cargo.lock
~~~

Expected: exit status 0, `0 vulnerabilities`, one allowed warning `RUSTSEC-2024-0436` (`paste` 1.0.15, unmaintained). Keep the full output for the delivery report.
