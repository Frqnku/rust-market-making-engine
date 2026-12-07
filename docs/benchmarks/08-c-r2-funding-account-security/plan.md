# Lot 08-C-R2 read-only Testnet campaign: plan (prepared, not approved, not run)

Status: **prepared only. Not approved and not run.** The Lot 08-C-R1 approval (`8afb5925…`) was consumed on 2026-12-07 and does not cover this plan. The campaign runs only after the owner approves the exact digest below. Lot 08-D is not started. Execution stays NO-GO.

| Item | Value |
| --- | --- |
| Plan digest | `351a929d73182f74cc967648227a2cb2d3a6c9faea5a0e64ea22064704735a31` |
| Plan revision | `READ-ONLY TESTNET ACCOUNT OBSERVATION PLAN (Lot 08-C-R2, revision 3)` |
| Configuration | Private, outside the repository (`observe-r2.json`): the same public trading account as Lots 08-C and 08-C-R1 (`0xfbbca1…d833`), no signing wallet, `session_start_ms` 1796572800000 (2026-12-06T16:00:00Z), `trading_session` 1, `request_timeout_ms` 5000, `duration_ms` 60000, `approved_plan` null |
| Full plan text | Printed by `--testnet-observe-plan` and kept with the configuration (`observe-r2-plan.txt`); it names the full address, so it is not committed |
| Print the plan | `cargo run --locked --offline -p mm-app -- --testnet-observe-plan <private observe-r2.json>` |
| Command after approval | `cargo run --locked --offline -p mm-app -- --testnet-observe <private observe-r2.json>` |

Without the matching `approved_plan` the command exits with status 1 before any network request.

## Purpose

1. **F3, account mode.** Read `userAbstraction` once more and report the exact value and class. The campaign confirms standard mode only if the report shows `account_mode=disabled account_mode_class=Standard`.
2. **F4, order-history audit.** Run the corrected `historicalOrders` grouping (one group per venue order id across coins, latest status row, identity coherence) against the account's real rows, which include repeated `open`/terminal rows with equal timestamps.
3. **F2, funding mapping.** Show on real rows that stream fills and settlements map to `VenueFill`, `ForeignActivity` and `VenueFunding` (with `startPosition` and `szi`), and that the owner's manual funding is never attributed. Nothing is applied: the command has no writer.

## Owner precondition (optional, outside this repository)

The Lot 08-C-R1 report showed `default`, which is unsupported since this lot. If the owner wants this campaign to confirm standard mode, the owner switches the account first, following the [runbook](../../08-testnet-runbook.md#account-mode-standard-only), and does not trade during the run. The software never performs the switch. If the owner does not switch, the campaign still qualifies F4 and the F2 mapping, and it records the unchanged mode.

## Changes since the Lot 08-C-R1 plan

| Plan line | Change |
| --- | --- |
| Header | Lot 08-C-R2, revision 3 |
| `account mode` (new) | Only `disabled` is standard; every other answer holds as unsupported; mode and class are printed; the mode is never changed |
| `order history` (new) | Grouping by venue order id across coins; tolerated repetitions and ties; identity conflicts fail |
| `funding attribution` (new) | Venue fills, foreign activity and settlements with their positions are counted and never applied; history settlements need attribution |

Endpoints, subscriptions, requests, weight budget, window, output and retention are unchanged from the [Lot 08-C-R1 plan](../08-c-r1-active-account-observation/plan.md): about 18 to 50 info requests with at most one in flight, no exchange endpoint, no signature, no order, cancellation, transfer, leverage, margin or mode change.

## Expected results

| Case | Expected |
| --- | --- |
| Mode switched by the owner | `account_mode=disabled account_mode_class=Standard`. Coordinator `held: foreign_exposure` (every order, fill and funding on the account is the owner's manual activity) |
| Mode not switched | `account_mode=default account_mode_class=Unsupported(Default)`. Coordinator `held: unsupported` before any other rule |
| Both | Order checks PASS with the corrected grouping (the R1 post-run correction now runs in the shipped audit). `funding_position` PASS. Every settlement classified foreign; engine rows 0; no candidate submitted; `HELD: venue-observed evidence is not authoritative` |

An unexpected value, a FAIL or a fault is recorded as found; it is not retried without a new plan and approval.
