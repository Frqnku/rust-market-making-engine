# Lot 08-C-R3: final read-only Testnet qualification

Status: **final report, updated for correction R3-F1. Campaign 1: NOT QUALIFIED (manual sequence not performed). Campaign 2: 20 of 21 required checks PASS, NOT QUALIFIED because `live_orders` failed on a defect of the check itself (finding R3-F1). That verdict of record is unchanged. Correction R3-F1 (plan revision 6) is delivered and requalified offline on Windows and WSL. Campaign 2 cannot be requalified offline (missing evidence, not reconstructed). Campaign 3 (revision 6, digest `3a192227…`) is prepared and awaits the owner's approval; nothing was run.** Lot 08-D is not started. Execution stays NO-GO.

## Scope

- Plan revision 5: the owner's manual trading in the Testnet web interface during a 600 s read-only observation window, audited against the venue's history.
- Owner-requested hardening of the qualification:
  1. preconditions enforced before T0;
  2. a window-specific fill chain for positions;
  3. two-way live order reconciliation;
  4. live events separated from historical replay and boundary events;
  5. live funding required when expected, `UNQUALIFIED` otherwise;
  6. no successful verdict with a required `N/A`;
  7. the rounded S1 price and order values validated against the minimum;
  8. regression and mutation tests on Windows and WSL.
- One approved campaign run (campaign 1), its analysis and evidence, and a new campaign for a new approval.
- Campaign 2 (approved, run once) and its analysis.
- Correction R3-F1, approved by the owner after campaign 2 (section [Correction R3-F1](#correction-r3-f1-plan-revision-6)):
  - the `live_orders` comparison on every decoded field;
  - end-to-end fixtures from raw venue messages;
  - the assessment of campaign 2's evidence;
  - campaign 3 prepared;
  - Lot 08-D integration requirements documented.
- Out of scope:
  - signed actions and a signing wallet;
  - any order sent by the software;
  - any network access to the account after campaign 2;
  - Lot 08-D;
  - changes to the execution engine.

## Starting state

- Lot 08-C-R2 was delivered: GO offline, NO-GO for execution. Its fixes were F2 (funding attribution), F3 (only `disabled` is standard), F4 (order-history grouping) and F5 (serde_json 1.0.157).
- On 2026-12-08 the owner switched the account to standard mode and moved USDC to perps.
- Plan revision 4 (`5ab44a7c…`) was prepared and never approved. Revision 5 superseded it.

## Implementation

| Change | Where |
| --- | --- |
| Precondition gate `live::readiness`. At T0 it checks: <br>• mode `disabled`; <br>• BTC position zero in pass A, pass B, the account summary and the last stream frame; <br>• no other-coin or DEX position; <br>• no open order in either pass; <br>• pass A = pass B; <br>• stream healthy (no fault, coordinator neither fenced nor disconnected, no overflow); <br>• the sequence ends at least 60 s before the window closes; <br>• S1 price = 90% of the best bid, rounded down to a venue-valid price, below the bid; <br>• sizes on the size step; <br>• every order value at least 12 USDC; <br>• withdrawable at least 110% of 0.0006 BTC at the ask. <br>On failure: `PRECONDITION FAILED … do not trade`, no T0, and a failing `preconditions` check | `crates/app/src/testnet_observation/live.rs`, `testnet_observation.rs` |
| `live::timing`: one live / historical / boundary rule (2 s), shared by the message counters and the qualification. Coverage only after T0 + 2 s | `live.rs` |
| `live_orders` in both directions: <br>• every BTC order placed or changed live in `historicalOrders` must have a live update; <br>• per order, no status time going back and nothing after a terminal status | `live.rs` |
| `live_fills` in both directions: every REST fill with a live venue time must have been received live with the same payload | `live.rs` |
| `live::Chain`: the window's added fills, ordered by time and by start-position linkage. Streamed positions follow it in arrival order, with repeats and skips allowed and no going back; the last streamed position is the chain end | `live.rs` |
| `live_funding`: required when the hold covers a full hour plus 60 s, and `UNQUALIFIED` otherwise | `live.rs` |
| `live::verdict` and the report's `QUALIFICATION VERDICT` section | `live.rs`, `testnet_observation.rs` |
| Stream rows are kept in all phases and classified by venue time. Streamed positions carry their wall receipt time | `testnet_observation.rs` |
| Plan text revision 5 and report header | `testnet_observation.rs` |
| Tests: 12 live qualification tests (8 new) and plan-text assertions | `live_tests.rs`, `testnet_observation.rs` |
| R3 qualification and mutation drivers, WSL driver, audit packaging | `docs/benchmarks/08-c-r3-final-read-only-qualification/` |

Revision 5 changed no crate outside `mm-app`. Correction R3-F1 also changes the adapter's order-row normalization in `mm-hyperliquid` (observation-only field, below). No dependency or lockfile change. No `unsafe`.

### Correction R3-F1 (plan revision 6)

**What `normalize_order` decodes.** For every row: oid, owner (ours only when the client id is in the session namespace), instrument, side, status class, placement time and status time. Only rows of ours on the instrument also carry the validated limit price and sizes (step-checked, fault on invalid values). A foreign row, or a row of another coin, had a placeholder price (1 atom) and zero sizes, and nothing kept the venue's values.

| Change | Where |
| --- | --- |
| `OrderRow::observed: Option<VenueValues>`: a foreign row of the instrument keeps the venue's limit price and sizes when they decode on the size step. Otherwise it is `None`: unavailable, never zero, never a fault. Our rows keep `None` there. `OrderRow::venue_values()` returns the validated values of our rows and `observed` otherwise. The engine fields of a foreign row stay placeholders. `engine_events()` still returns nothing for foreign rows, and no engine path reads `observed` | `crates/hyperliquid/src/private.rs` |
| `live::compare_order`: the last live row of each order against its `historicalOrders` row on nine fields (status, side, owner, instrument, placement time, status time, limit price, original size, remaining size). Outcomes: `Agrees`, `Differs` or `Unavailable`. A history status that is not classified (triggered, undocumented) is `Unavailable` | `live.rs` |
| `live_orders` passes only when every field of every live order agrees. Its note gives per-field counts: `fields that differ (orders): …` and `fields unavailable (orders): …`. The two-way rules and the regression rules are unchanged | `live.rs` |
| `live::LiveRows::collect`: the stream row collection, a pure function shared by the campaign and the tests (`Stream::frame` delegates to it) | `live.rs`, `testnet_observation.rs` |
| `live::order_rows_detail`: the owner-only detail lists every live `orderUpdates` row (ordinals, no identifiers) with its per-field comparison | `live.rs`, `testnet_observation.rs` |
| Fixtures from raw venue messages. Order rows are built as JSON and parsed by `parse_order_updates` and `parse_order_details`; fills by `parse_fills`; settlements by `parse_funding_history`. The end-to-end test drives the real `UserSession` with raw account WebSocket frames, the REST answers through the real parsers, then `reconcile`, `qualify` and `verdict` | `live_tests.rs` |
| Plan text revision 6, report header | `testnet_observation.rs` |

**Other R3 checks reviewed for the same fixture divergence.** Fills, settlements, account states and order-history rows are fully decoded by the adapter: no field is a placeholder, and campaign 2 passed those checks on real data. The `Acquired` values the gate reads are decoded domain values. Only foreign `OrderRow` prices and sizes were placeholders. The R3 fixtures now build fills, settlements and order rows through the parsers as well, so a fixture cannot hold a value the adapter never produces.

## Decisions and trade-offs

- **The gate does not adjust the sequence.** If a price or the collateral does not fit, T0 is not announced, rather than the sizes being changed silently. A different sequence needs a new plan and a new approval.
- **Collateral requirement at 1x.** The gate requires withdrawable ≥ 110% of the full notional of 0.0006 BTC. This is conservative: the account's leverage is not assumed.
- **Minimum order value of 10 USDC.** This is the venue's minimum, taken as a stated assumption in the plan. A 20% margin covers price moves before each step.
- **No common sequence across channels.** The position walk tolerates delivery delays between `allDexsClearinghouseState`, `userFills` and `orderUpdates` (repeats and skips), but never a step backwards along the chain.
- **Funding.** It is required only when the schedule makes a settlement certain. Otherwise it is reported `UNQUALIFIED`, never `QUALIFIED`. An inconsistent settlement fails in both cases.
- **Unavailable is a failure.** A value the venue sent but the adapter or the history does not decode cannot prove agreement. Treating it as a pass, or as zero, would hide exactly the kind of defect R3-F1 was. Each field is reported separately so that a failure names its cause.
- **Observed values stay out of the engine.** Keeping the venue's sizes in the engine fields of foreign rows would have changed what the engine-facing type means. A separate, optional observation field keeps foreign-order isolation unchanged: `engine_events`, `reported_orders` and attribution read only rows of ours.
- **Off-step sizes are unavailable.** For our rows they are a fault (unchanged). For a foreign row the observation is dropped, so the comparison fails as unavailable rather than comparing a value the engine would reject.
- **No offline requalification of campaign 2.** Its report kept only counts for live order rows. Rebuilding the live side from the history would compare the history with itself.
- **Campaign 2's distinct digest.** An approval covers one run. Campaign 2 changes only the trading-session namespace (1 → 2), which gives it its own digest without a code change. The engine submits no order in either namespace.

## End-to-end data flow

1. The configuration carries the approved digest.
2. The command opens the account connection and the public book.
3. Startup: acknowledgements and snapshots.
4. The window opens, and the initial acquisition runs on a worker while the stream is read.
5. The coordinator decides (held: foreign exposure). `live::readiness` checks the preconditions, then T0 and the schedule are printed, or `PRECONDITION FAILED`.
6. The owner trades by hand while the stream is read.
7. At window end: the final acquisition, then the audit reads.
8. Checks, all pure functions:
   - `reconcile`: the initial history against the final history and the live rows;
   - the twelve audit checks;
   - `live::qualify` (nine checks; `live_orders` field by field since revision 6);
   - `live::verdict`.
9. The redacted report is written to standard output. Since revision 6 the owner-only detail ends with every live order row.

No writer, no journal, no exchange endpoint, no signature.

## Testing and qualification

### Correction R3-F1 requalification (plan revision 6)

Sources were identical on both platforms (`wsl-campaign.sh srcdiff`: crates, manifests and toolchain identical).

| Gate | Windows 11 (MSVC) | WSL2 Ubuntu 22.04 |
| --- | --- | --- |
| Workspace tests | 697 passed, 0 failed, 9 ignored | 697 passed, 0 failed, 9 ignored |
| R3 qualification steps (`qualify.py`) | 24 of 24 | 24 of 24 |
| Inherited Lot 08 gate checks | 29 of 29 | 29 of 29 |
| Gateway probes | 4 of 4 | 4 of 4 |
| R3 live tests (`r3-live`) | 19 passed | 19 passed |
| R3 targeted mutations (49 + 22 for R3-F1) | 71 of 71 detected | 71 of 71 detected |
| Lot 08-C-R1 mutations (`--r1`) | 24 of 24 detected | 24 of 24 detected |
| Lot 08-C-R2 mutations (`--r2`) | 39 of 39 detected | 39 of 39 detected |
| Lot 08-C mutations (`--c08`, two anchors as adapted in Lot 08-C-R2) | 34 of 34 detected | 34 of 34 detected |
| Fingerprints | 461 lines | identical to Windows (line endings aside) |

- `cargo fmt --check` and `cargo clippy --workspace --all-targets --locked --offline -D warnings` are clean.
- New tests (8):
  - adapter: `foreign_rows_keep_observed_values_without_faulting` (observed values, other coin, undecodable price, off-step and malformed sizes, rows of ours unchanged and still faulting);
  - `foreign_rows_are_compared_on_their_observed_values_not_placeholders` (the R3-F1 regression: the old comparison fails every order, the new one passes);
  - `each_compared_field_has_its_own_diagnostic` (one negative case per field, plus the positive case);
  - `an_unavailable_field_is_never_an_agreement` (unavailable on either side, zero against unavailable);
  - `engine_owned_rows_stay_strict`;
  - `the_report_keeps_the_live_order_rows_for_the_owner`;
  - `raw_venue_messages_qualify_through_the_whole_chain`: raw frames through `UserSession`, in both arrival orders (fills before and after `orderUpdates`), with `userEvents` duplicates, a replayed order and an other-coin order; 21 of 21 and `QUALIFIED`, identical checks in both orders;
  - `raw_venue_divergences_fail_through_the_whole_chain`: another size or status time in the history, missing order updates, an altered live fill.
- The existing R3 tests now read order rows, fills and settlements through the parsers.
- The 22 new mutations cover:
  - each of the nine fields removed from the comparison;
  - the defect itself (placeholders compared);
  - unavailable taken as agreement or ignored;
  - differences ignored;
  - unavailable counted as a difference;
  - field names swapped;
  - snapshot fills or other-coin orders collected as live;
  - the adapter's observation (dropped, kept for another coin, off-step accepted, remaining read from the original size, our rows reading `observed`).
- The R3 mutation suite now also runs the adapter's `private::` tests.
- The revision 5 results are archived unchanged in [revision-5](../benchmarks/08-c-r3-final-read-only-qualification/revision-5/README.md).

**Safety guarantees, unchanged and re-verified.**
- Foreign rows produce no engine event.
- Rows of ours still fault on invalid sizes.
- `VenueObserved` stays unauthoritative and `VenueAttestation` sealed (inherited gate steps).
- The coordinator held on foreign exposure.
- No writer, journal, exchange endpoint or signature exists in the command.
- The R1, R2 and 08-C mutation sets were rerun because the adapter and the campaign module changed.

### Plan revision 5 qualification (before campaigns 1 and 2)

Sources were identical on both platforms (`wsl-campaign.sh srcdiff`: crates, manifests and toolchain identical).

| Gate | Windows 11 (MSVC) | WSL2 Ubuntu 22.04 |
| --- | --- | --- |
| Workspace tests (inherited gate) | 689 passed, 0 failed, 9 ignored | 689 passed, 0 failed, 9 ignored |
| Inherited Lot 08 gate checks | 29 of 29 | 29 of 29 |
| Gateway probes | 4 of 4 | 4 of 4 |
| R3 qualification steps (`qualify.py`) | 24 of 24 | 24 of 24 |
| R3 live tests | 12 passed | 12 passed |
| R3 targeted mutations (`mutate.py`) | 49 of 49 detected | 49 of 49 detected |
| Lot 08-C-R1 mutations (`--r1`, one anchor adapted to `live::timing`) | 24 of 24 detected | 24 of 24 detected |
| Fingerprints | 446 lines | identical to Windows |

- Both platforms used Rust 1.91.1 with `--locked --offline`.
- `cargo fmt --check` and `cargo clippy --workspace --all-targets -D warnings` are clean.
- The R3 mutations cover:
  - every precondition;
  - S1 rounding and order values;
  - collateral;
  - the live, replay and boundary classification and the T0 coverage;
  - both directions of orders and fills;
  - status regressions;
  - the window chain (source, linkage, end, last frame, no going back, time comparison);
  - funding (required, time window, position, confirmation, unexpected inconsistency);
  - coverage (cancel after open, last frame);
  - the verdict (required `N/A`, empty input, optional funding, optional failure);
  - the plan text.

Not rerun for revision 5: the 39 Lot 08-C-R2 mutations and the Lot 08-C, 08-B and 07-R1 inherited campaigns. Revision 6 reran the R2 and 08-C sets (above). The 08-B and 07-R1 campaigns target code neither revision changed, and the inherited qualification steps that exercise that code all passed.

### Campaign 1 (approved digest `cc2c7567…`, 2026-12-08 12:53:23Z to 13:03:23Z)

Exit status 0. The command behaved as planned: the precondition gate passed and the schedule and expected settlement were announced. The owner then placed no order, believing the orders were automated.

Qualified on real venue responses:
- account mode `disabled` in both acquisitions;
- perps collateral 998.79 USDC;
- the precondition gate (S1 price 43,605 rounded from 90% of 48,451; order values 13.08 to 29.07 USDC);
- the twelve audit checks, 0 failed, including the F4 grouping on the orders that failed in Lot 08-C-R1;
- realized PnL reproduced, fee rates consistent, the historical settlement on the fill-chain position;
- foreign classification, with the coordinator held and no candidate;
- a 600 s stream with 157 messages, all classified, 29 of 29 heartbeats answered, no fault.

Verdict: `NOT QUALIFIED (failed: live_funding, live_coverage; required but not applicable: live_orders, live_fills)`. This is the correct outcome: the hardened verdict did not qualify an empty window. Analysis and redacted report: [campaign 1](../benchmarks/08-c-r3-final-read-only-qualification/campaign-1/README.md).

### Campaign 2 (approved digest `ef5de01b…`, 2026-12-08 13:54:20Z to 14:04:20Z)

Same code and plan revision 5, configuration `observe-r3-c2.json` (`trading_session` 2). Exit status 0. The owner performed S1 to S6 by hand. S1 to S4 were 32 to 51 s late against the ±10 s guidance, and S6 was 4.8 s late. The order of the steps was kept, the hold covered 14:00Z with 147 s after it, and the last action came 25 s before the stop. No check depends on these deviations.

Printed verdict: `required checks: 21 (audit 12, live 9); PASS 20, FAIL 1, N/A 0`, `funding: required`, `NOT QUALIFIED (failed: live_orders)`.

Qualified on real venue responses:
- **History and audit:** the twelve audit checks over 8 orders (16 status rows), 6 fills and 2 settlements. They include the F4 grouping, an independent PnL recomputation, the fee rates and funding on the chain position.
- **Window stability:** the 4 window rows were all received live with the same payload.
- **Account and collateral:** the preconditions at T0, the account mode, the perps collateral, and the collateral change (difference 0 against closedPnl − fees + funding).
- **Live checks:** fills reconciled in both directions; streamed positions on the window chain (126 frames, last 0); the live funding settlement at 14:00:00.035Z on 0.0003 BTC; and the coverage (an order seen open then canceled, fills, a non-zero position, flat end).

**Finding R3-F1 (defect in this lot's qualification code).**
- `live_orders` compares the live row's original size with `historicalOrders`. For foreign orders, `normalize_order` deliberately decodes identity only and sets sizes to 0, so every foreign order differs. In this lot every order is foreign.
- Reproduced offline after the run on a scratch copy: a foreign `orderUpdates` row with `origSz` 0.0006 decodes to `original=0`.
- The offline fixture had built foreign rows with real sizes, which the adapter never produces, so tests and mutations could not see it.
- The two-way part of the check passed: no order missing, none changed without a live update, no status regression. The live terminal statuses (1 canceled, 3 filled) match the history.
- Side and owner agreement are masked by the size mismatch and remain unproven.
- Correction: proposed after the run, approved by the owner, delivered as plan revision 6 (above).

**Requalification of campaign 2 after the correction: not possible.**
- The revision 5 report kept per-row values only for the history, fills and settlements. Live `orderUpdates` rows were reduced to counts per class, owner and phase. The adapter had already replaced their prices and sizes with placeholders.
- The corrected check needs both sides of nine fields. Rebuilding the live side from the history would compare the history with itself, which is a reconstruction of missing data.
- The verdict of record therefore stays `NOT QUALIFIED (failed: live_orders)`. No later result replaces it. Revision 6 records every live order row so that future campaigns can be re-derived.

Other observations:
- For market orders, `userFills` arrived before `orderUpdates`, so the coordinator mapped the three fills to `VenueFill` without a client id rather than `ForeignActivity` (fail-closed, never applied).
- `userEvents` duplicated 3 fills and 1 settlement.

Both are now recorded as Lot 08-D requirements (below).

### Campaign 3 (prepared, not approved, not run)

- Plan revision 6; private configuration `observe-r3-c3.json` (SHA-256 `22770d16…`): campaign 2's values with `trading_session` 3 and `approved_plan` null.
- Plan text `observe-r3-c3-plan.txt`: 9,364 bytes, SHA-256 `30361a64…`, printed locally without network access.
- Digest: `3a19222798763240c9a20ed90de60f6ae09f5e7854705ee7b3dfaa63c4371251`.
- Manual sequence and preconditions unchanged. Run instructions are in the [plan](../benchmarks/08-c-r3-final-read-only-qualification/plan.md).

### Lot 08-D integration requirements (documented, not implemented)

From the campaign 2 observations. Recorded in [specification section 12](../specs/08-c-private-data-reconciliation.md#12-read-only-testnet-campaign), [ARCHITECTURE](../../ARCHITECTURE.md) and the [ROADMAP](../../ROADMAP.md):

1. A fill can arrive before the `orderUpdates` row of its order. A fill of an order not yet known stays unattributed and blocking until the order's identity is established, and is then attributed exactly once.
2. Attribution never depends on arrival order across `orderUpdates`, `userFills`, `userFundings`, `userEvents` and REST history: the same facts give the same attribution in any order.
3. `userEvents` repeats of fills and settlements stay idempotent by execution and settlement identity. A repeat with another payload is a conflict.
4. An unattributed fill or settlement keeps exposure-increasing actions blocked until its attribution is established. It is never adopted, guessed or released by a timeout.

The observation qualification already satisfies (2) for its own checks: the end-to-end test requires identical results in both arrival orders.

Details and the 21-check table: [campaign 2](../benchmarks/08-c-r3-final-read-only-qualification/campaign-2/README.md).

## Performance

No hot path changed. The qualification runs once per campaign on bounded inputs (at most 4,096 live rows per channel; the chain is O(n log n) in the window's fills). Campaign 1:
- startup 690 ms;
- initial acquisition 1.98 s;
- final acquisition and audit reads 3.1 s;
- 156 weight units used in the last budget window.

## Clean-clone reproduction

~~~bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked --offline -- -D warnings
cargo test -p mm-app --lib --locked --offline testnet_observation
python docs/benchmarks/08-c-r3-final-read-only-qualification/qualify.py <platform>
python docs/benchmarks/08-c-r3-final-read-only-qualification/mutate.py <platform> [--r1 | --r2 | --c08]
python docs/benchmarks/08-c-r3-final-read-only-qualification/package.py --verify
~~~

Expected: the results in the table above.

Printing a plan needs a private configuration (see the [plan](../benchmarks/08-c-r3-final-read-only-qualification/plan.md)). A campaign needs the owner's approval of the exact digest and Testnet network access; the default tests are offline.

## Limits

- The live checks qualify only what the owner actually does. Campaign 1 qualified no live behavior.
- R3-F1 is corrected offline, but live order agreement (any field) is still unproven on the venue. Campaign 3 is needed.
- The comparison relies on the venue reporting the same placement and status times, prices and sizes in `orderUpdates` and `historicalOrders`. This is expected but not documented by the venue. If campaign 3 shows a systematic difference, the diagnostic names the field, and any tolerance needs a new decision and plan revision.
- The campaign 1 private report was found empty (see [campaign 1](../benchmarks/08-c-r3-final-read-only-qualification/campaign-1/README.md)). Its redacted summary remains.
- Fills can arrive before their order updates. Lot 08-D requirements are listed above.
- `observe()` itself (network glue, assembly of the stream health, the progress printing) is not unit-tested. The decisions it relies on (`readiness`, `qualify`, `verdict`) are pure and tested.
- The defensive condition that rejects a settlement on a zero position has no dedicated mutation.
- The minimum order value is the venue's documented 10 USDC, not read from the API.
- The official `cargo-audit` run remains the owner's (command in the plan).

## Engineering handoff

- **Where to look.** `live.rs` holds every R3 rule as a pure function. `testnet_observation.rs` wires them and prints the report.
- **What "live" means.** It is decided by venue time against the connection; coverage additionally requires a time after T0. Both use the same 2 s boundary.
- **Why positions are a walk, not a set.** A set accepts a position the chain reached earlier, after it has been left behind. The walk detects such a regression while tolerating independent channel delays.
- **Why the verdict exists.** Separate PASS / FAIL / N/A lines made an empty window look acceptable. The verdict makes a missing observation as blocking as a contradiction.
- **What R3-F1 teaches.** A test proves a rule only for the inputs it is given. The fixture held values the adapter never produces, so 49 mutations of the rule could not reveal a wrong input. The fixtures now pass through the same parsers and session as a campaign. A placeholder is not data: compare only what both sides decoded, and say when they did not.

## Acceptance checklist

- [x] Preconditions enforced programmatically before T0.
- [x] Window-specific fill chain and chronological position walk.
- [x] Bidirectional live order (and fill) reconciliation.
- [x] Live events separated from replay and boundary events; coverage only after T0.
- [x] Live funding required when expected, `UNQUALIFIED` otherwise.
- [x] A required `N/A` prevents `QUALIFIED`.
- [x] Rounded S1 price and order values validated before T0.
- [x] Regression tests and 49 targeted mutations, plus 24 inherited R1 mutations, on Windows and WSL; inherited qualification gates passed on both.
- [x] Plan revision 5 and digest; campaign 1 run once on approval, evidence kept (redacted in the repository, full report private).
- [x] Consumed approval removed from the configuration; campaign 2 prepared with its own digest.
- [x] Live fills, cancellation coverage, non-zero position, window chain and live funding qualified on the venue (campaign 2).
- [ ] Live order agreement (`live_orders`): FAIL in campaign 2 on finding R3-F1. Not qualified on the venue.
- [x] Correction R3-F1: field-by-field comparison, unavailable never a pass, one diagnostic per field, rows of ours as strict as before, fail-closed behavior kept.
- [x] End-to-end fixtures from raw venue messages through the real parsers and session; positive and negative tests per field; other R3 checks reviewed.
- [x] Requalification of revision 6 on Windows and WSL: tests, qualification steps, R3 (71), R1 (24), R2 (39) and 08-C (34) mutations.
- [x] Campaign 2 evidence assessed: no rigorous offline requalification possible; original verdict kept.
- [x] Campaign 3 prepared with its own digest (`3a192227…`), not approved, not run.
- [x] Lot 08-D integration requirements documented.
- [ ] Official `cargo-audit` output (owner).

## Decision

- **NOT QUALIFIED.** The verdict of record is campaign 2's: 20 of 21 PASS, `live_orders` FAIL. It is not requalified, because the evidence it needs was not recorded.
- **GO offline for correction R3-F1 (plan revision 6):** requalified on Windows and WSL with no regression of the safety guarantees.
- **NO-GO** for execution and Lot 08-D.
- Next step, the owner's decision: approve campaign 3 (digest `3a19222798763240c9a20ed90de60f6ae09f5e7854705ee7b3dfaa63c4371251`) for one run.
