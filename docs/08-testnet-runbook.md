# Hyperliquid Testnet operator runbook

## Preparation

The offline Lot 08-B workflow uses deterministic fixtures. Account and wallet preparation here applies to the future owner-approved Testnet campaign.

1. Use the Testnet application and a dedicated account funded with fictitious collateral. The owner provisions and authorizes a separate Testnet API wallet. Keep that signer exclusive to one account process and signer store. Record both public addresses. [Testnet application](https://app.hyperliquid-testnet.xyz/) [API wallets](https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/nonces-and-api-wallets)
2. Keep the signer secret in a local secret manager. The Rust codec accepts a bounded reader for a local provider or inherited input. Observation requires public addresses only. The held execution CLI exits before opening a secret source.
3. Use a private local working directory for evidence and any future journal. Keep the raw journal and account evidence out of shared captures and archives. Keep signer state and its journal together. An agent that was deregistered must be retired according to the venue nonce rules.

## Run offline

From the repository root with Rust 1.91.1 and the locked dependency cache:

~~~sh
cargo run --locked --offline -p mm-app -- --execution-scenario
cargo test --locked --offline -p mm-app --lib execution_journal::tests
cargo test --locked --offline -p mm-app --lib forced_process_termination -- --nocapture
~~~

The scenario verifies the signed offline handoff, funding and restatement replay and prints the golden transcript. The crash tests verify the original eight checkpoints and four additional durable intent, signed marker and restatement cuts. All orders in this workflow are fake. [Golden transcript](../crates/app/tests/fixtures/execution-scenario.txt)

## Read-only Testnet account observation (Lot 08-C)

The campaign reads one account with its public address only. It reads no key and signs nothing. It runs only after the owner approves the exact printed plan. [Specification](specs/08-c-private-data-reconciliation.md#12-read-only-testnet-campaign)

1. Copy the [example configuration](specs/08-testnet-observe.example.json) to a private local directory. Set `account` to the public Testnet trading-account address (master or sub-account, never an API wallet). `signing_wallet` is optional; when set, the report checks that it is an agent of the account. Set `session_start_ms` to the Unix time in milliseconds from which fills and funding belong to the observed session, `trading_session` to the client-order namespace, and `duration_ms` (1,000 to 600,000; since Lot 08-C-R1 a fixed observation window that starts once every subscription is acknowledged and the initial snapshots have arrived) and `request_timeout_ms` (100 to 10,000).
2. Print the plan and its digest:

   ~~~sh
   cargo run --locked -p mm-app -- --testnet-observe-plan PATH_TO_OBSERVE_JSON
   ~~~

   The plan lists the endpoints, the address, the subscriptions, the REST requests and weight budget, the duration, the output and the retention. Any change to the configuration changes the digest.
3. After the owner approves that plan, copy the digest into `approved_plan` and run:

   ~~~sh
   cargo run --locked -p mm-app -- --testnet-observe PATH_TO_OBSERVE_JSON
   ~~~

Expected result: a report that starts with `TESTNET OBSERVATION ONLY` and shows the account redacted to its first six and last four hexadecimal digits. It contains timing (configured and observed window), every account-connection message by channel and phase, historical evidence, live evidence, the coordinator's decision (`candidate (not submitted) …` or `held: …`), the venue-consistency audit, the final acquisition, the line `HELD: venue-observed evidence is not authoritative; this campaign does not qualify execution`, and an owner-only detail section. Commit the summary sections only. Keep the owner-only detail with the private configuration, because exact fill times, prices and sizes can identify the account on the public tape. Do not trade on the account during the run. Nothing is written to disk. Without the matching digest the command exits with status 1 before any network request.

An empty account qualifies only the empty case. Orders, fills, funding and margin behavior are qualified only by evidence the account actually contains. Foreign orders or positions, any account mode other than standard (`disabled`), incomplete windows and equal fill timestamps are reported as holds, not failures of the command.

An approval covers one run of one digest. The Lot 08-C-R1 campaign (2026-12-07) showed that an account set up through the Testnet web interface can report the account mode `default`, which holds the coordinator on `unsupported` before any other rule. To rerun after a code change to the plan text, print the plan again and get a fresh approval of its new digest.

## Final read-only qualification with manual trading (Lot 08-C-R3)

Plan revision 6 qualifies live order updates, fills, cancellations, non-zero positions and, when the schedule expects one, a live funding settlement. It does this with the owner's own manual trading in the Testnet web interface during a 600-second window. The command still signs nothing and sends no order; every order is foreign and is never adopted. **The command never places an order: the owner places, cancels and closes every order by hand.** Campaign 1 (2026-12-08) ran without the manual sequence and is NOT QUALIFIED. Campaign 2 (revision 5) is NOT QUALIFIED on finding R3-F1, a defect in the `live_orders` check that revision 6 corrects. Campaign 3 (revision 6) has its own digest and needs its own approval. [Plan](benchmarks/08-c-r3-final-read-only-qualification/plan.md)

Preconditions: the account is in standard mode (`disabled`), and the perps withdrawable is at least 110% of 0.0006 BTC at the best ask (about 63 USDC at 95,000). The BTC best bid is at least 44,445 USDC, so that the S1 order is worth 12 USDC. No position and no open order exist on any coin. No engine process or other observation runs. The command checks every precondition itself at the end of the initial acquisition and announces T0 only when all hold; otherwise it prints `PRECONDITION FAILED … do not trade`.

1. Start the approved command between HH:53:30 and HH:56:00 UTC, so that the position held from S4 to S6 spans a full hour.
2. Watch standard error. Do nothing until the lines `preconditions hold: …` and `T0 = … the manual sequence may start`. The lines that follow give the UTC time of each step, the exact S1 price and whether a settlement is expected. After `PRECONDITION FAILED`, do not trade.
3. Perform S1 to S6 at the printed times (±10 s), BTC perpetual only, in the Testnet web interface:
   - S1 places a resting limit buy of 0.0003 BTC at exactly the printed S1 price.
   - S2 cancels it.
   - S3 is a market buy of 0.0006 BTC.
   - S4 is a market sell of 0.0003 BTC.
   - S5 holds the remaining 0.0003 BTC.
   - S6 market-closes the whole position and checks that no order is open.
4. Do nothing after the printed stop time, and no transfer, leverage, margin or mode change during the window. Wait for the report.

If any step cannot be performed as written, stop trading, close any position after the command ends, and record the deviation. The report records what happened, and a rerun needs a new plan and approval.

The report ends its summary with a `QUALIFICATION VERDICT`. It reads `QUALIFIED` only when every required check passes: the twelve audit checks and the nine live checks, with `funding_position` and `live_funding` required only when the schedule expected a settlement (funding is otherwise reported `UNQUALIFIED`). A required check that is `N/A`, or any `FAIL`, gives `NOT QUALIFIED`. `QUALIFIED` covers read-only observation only; execution stays NO-GO.

## Account mode: standard only

Since Lot 08-C-R2 the only supported account mode is manual / standard, which `userAbstraction` reports as exactly `disabled`. `default`, `unifiedAccount`, `portfolioMargin`, `dexAbstraction` and any undocumented answer hold the coordinator. The report prints `account_mode=<value> account_mode_class=<class>`. [ADR 0021](adr/0021-standard-account-mode.md)

The software never changes the account mode. It contains no code that builds or signs `userSetAbstraction` or `agentSetAbstraction`. Switching is an owner action outside this repository:

1. Make sure no engine process, journal writer or observation run is active for the account. Do not trade on the account during the switch.
2. Use an official Hyperliquid Testnet interface with the account owner's own wallet. The documented exchange action is `userSetAbstraction` with `"abstraction": "disabled"` and `"hyperliquidChain": "Testnet"` ([exchange endpoint](https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/exchange-endpoint)); its agent form `agentSetAbstraction` uses `"i"`. The [modes page](https://hyperliquid.gitbook.io/hyperliquid-docs/trading/account-abstraction-modes) points to the official Python SDK for examples. The documentation does not state where the setting appears in the web interface, which signer the action requires, or whether open positions or orders prevent a switch. Do not infer these; if the official interface does not offer the choice, stop and record it.
3. Never put the key, a signed payload or the full address in this repository.
4. Confirm the result only through a newly approved read-only campaign plan (fresh digest). The campaign is valid for this purpose only if its report shows `account_mode=disabled account_mode_class=Standard`.

A switch is an account change. It is recorded by the owner with its date in the private campaign notes, and the next campaign report is the evidence.

## Unattributed funding (Lot 08-C-R2)

A venue funding settlement is booked only when the engine can trace the whole venue position at the settlement time to its own fills from a flat point ([ADR 0020](adr/0020-funding-attribution-and-payload-revision.md)). Otherwise it is retained as an unresolved obligation with reason `funding_unattributed` and blocks placement. The most common cause is an order resting at the settlement time (`InFlux`). Once no order can fill and no outcome is uncertain, `Input::Retry` with the obligation identity reprocesses it. Retry never forces attribution: a settlement on a foreign, mixed or untraceable position stays held and follows the operator-assisted path of the [specification](specs/08-c-private-data-reconciliation.md#9-held-and-operator-assisted-recovery).

## Execution approval gate

`--testnet-execution` currently exits with status 1 before loading credentials or contacting the exchange. A controlled test requires independently qualified offline and observation stages. Owner approval must specify the dedicated account and signer addresses, BTC instrument, maximum order quantity and notional, maximum position, maximum outstanding exposure, maximum order count, session deadline and loss limits.

For future venue provisioning, use one access-controlled local registry directory. Its signer-specific lock and WAL path bind the account, session and effective configuration. Leave the lock file in place after exit. The OS releases ownership on exit. Recover from existing files and require fresh private evidence before activation. A separate path cannot serve as authority to reuse the signing wallet. [Signer and recovery contract](specs/08-b-execution-gateway.md#nonce-and-ownership)

The intended test is one smallest owner-approved and venue-valid post-only order at a time, first and second sides explicitly approved, with acknowledgement and order lookup before cancellation. Verify terminal cumulative executions, settlement and journal restart before proceeding. The envelope covers only these controlled actions. Approval and numerical limits remain unset.

## Emergency halt and recovery

Stop new admissions first. Preserve the journal and unresolved order identities, nonce high-water and recent evidence. The offline emergency lane exercises cancellation while the halt remains latched. If a future venue order is outstanding during a failure, an operator needs to verify and cancel that order on Testnet through an approved out-of-band account channel. Verify the final fill and funding history and every terminal order before any restart. Use a distinct approval for any action against a foreign order.

Before inspecting a WAL, stop its writer and work from a preserved copy. A corrupted or incomplete WAL remains held. Confirm the last intact record, identify each uncertain handoff, find all owned orders by cloid or oid, align full fills and funding with the account and carry unresolved exposure forward. Matching the position alone leaves missing financial evidence unresolved. This prototype holds an unreadable WAL for manual investigation. [Journal specification](specs/08-execution-journal.md)
