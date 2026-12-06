# Lot 08-C Hyperliquid private data and reconciliation

Status: implemented offline in Lot 08-C. Decision record: [ADR 0019](../adr/0019-venue-observed-evidence.md). Delivery and qualification: [delivery](../deliveries/08-c-private-data-reconciliation.md).

This specification covers the read-only account-data adapter, the normalization of Hyperliquid private evidence into engine inputs, observation-session fencing, and the reconciliation coordinator that acquires evidence outside the authoritative writer. Order submission remains technically unavailable.

## 1. Official protocol research

Sources were accessed on 2026-12-06. Quotations are short excerpts.

| Source | URL |
| --- | --- |
| WebSocket overview | <https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/websocket> |
| Subscriptions | <https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/websocket/subscriptions> |
| Timeouts and heartbeats | <https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/websocket/timeouts-and-heartbeats> |
| Info endpoint | <https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/info-endpoint> |
| Perpetuals info | <https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/info-endpoint/perpetuals> |
| Rate limits | <https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/rate-limits-and-user-limits> |
| Nonces and API wallets | <https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/nonces-and-api-wallets> |
| Account abstraction modes | <https://hyperliquid.gitbook.io/hyperliquid-docs/trading/account-abstraction-modes> |
| Official Python SDK | <https://github.com/hyperliquid-dex/hyperliquid-python-sdk>, tag `0.24.1`, commit `4e436273ab1bec32ca9cd78918f203daaf4fc0a5` (the same release the Lot 08-A signing vectors use). `info.py` and `websocket_manager.py` were read on `master` at the access date. |

The Testnet endpoints are `https://api.hyperliquid-testnet.xyz/info` and `wss://api.hyperliquid-testnet.xyz/ws`. Both are fixed at composition. There is no Mainnet configuration and no network fallback.

### 1.1 Account identity

- Documented: "API wallets are only used to sign. To query the account data associated with a master or sub-account, you must pass in the actual address of that account." Querying the agent address "leads to an empty result".
- Documented: info requests carry only `Content-Type: application/json`. No signature or key is documented for them. Every account-data request in this lot therefore uses the public trading-account address only.
- Documented: `userRole` returns `user`, `agent` (with `data.user`), `subAccount` (with `data.master`), `vault` or `missing`.
- Interpretation: an address-scoped stream or response proves only that the server answered for that address over a server-authenticated TLS channel. It does not prove that the caller controls the account, and anyone can subscribe to any address.

### 1.2 Streams

Subscription: `{"method":"subscribe","subscription":{"type":<type>,"user":<address>}}`, acknowledged on channel `subscriptionResponse` with the subscription echoed.

| Stream | Payload (documented fields) | Snapshot | Identity fields |
| --- | --- | --- | --- |
| `orderUpdates` | `WsOrder[]`: `order {coin, side, limitPx, sz, oid, timestamp, origSz, cloid?}`, `status`, `statusTimestamp` | Not documented | `oid`, optional `cloid` |
| `userFills` | `WsUserFills {isSnapshot?, user, fills: WsFill[]}`; `WsFill {coin, px, sz, side, time, startPosition, dir, closedPnl, hash, oid, crossed, fee, tid, liquidation?, feeToken, builderFee?}` | First message `isSnapshot: true` | `oid`, `tid`; `hash` is the L1 transaction hash. No `cloid` |
| `userFundings` | `WsUserFunding {time, coin, usdc, szi, fundingRate}` (wrapper not defined; observed `{isSnapshot?, user, fundings}`) | First message `isSnapshot: true` | `coin`, `time` |
| `userEvents` (channel `user`) | One of `fills`, `funding`, `liquidation`, `nonUserCancel` | Not documented | As for the payload |
| `allDexsClearinghouseState` | `{user, clearinghouseStates: [[dex, state]]}` | Not documented | `user`, `dex` |

Documented statements on delivery:

- "Missed data during the reconnect will be present in the snapshot ack on reconnect." The page does not say which channels this covers.
- Snapshot messages "can be ignored if the previous messages were already processed".
- No sequence number, ordering guarantee, delivery guarantee or gap detection is documented for any stream.
- "The server will close any connection if it hasn't sent a message to it in the last 60 seconds." Client ping `{"method":"ping"}`, reply `{"channel":"pong"}`. The SDK pings every 50 s (SDK choice, not a server rule).
- The SDK keys `orderUpdates` and `userEvents` without a user and refuses a second subscription to them. One connection therefore carries one account.

### 1.3 Info requests

All are `POST /info`.

| Request | Body | Response and limits |
| --- | --- | --- |
| `clearinghouseState` | `{type, user, dex?}` | `assetPositions[].position {coin, szi, entryPx, leverage {type, value}, liquidationPx, marginUsed, positionValue, unrealizedPnl, cumFunding, ...}`, `marginSummary`, `crossMarginSummary`, `crossMaintenanceMarginUsed`, `withdrawable`, `time`. Weight 2 |
| `frontendOpenOrders` | `{type, user, dex?}` | Array of `{coin, side, limitPx, sz, oid, timestamp, origSz, cloid?, reduceOnly, orderType, isTrigger, ...}`. No limit or ordering documented. Weight 20 |
| `orderStatus` | `{type, user, oid}`; `oid` is a u64 or a 16-byte hex client order identifier | `{"status":"order","order":{"order":{...},"status":..., "statusTimestamp":...}}` or `{"status":"unknownOid"}`. Weight 2 |
| `userFillsByTime` | `{type, user, startTime, endTime?, aggregateByTime?}` | "Returns at most 2000 fills per response and only the 10000 most recent fills are available". Both bounds are inclusive. Weight 20 plus 1 per 20 rows |
| `userFunding` | `{type, user, startTime, endTime?}` | `[{time, hash, delta {type:"funding", coin, usdc, szi, fundingRate, nSamples}}]`. Bounds inclusive. Weight 20 plus 1 per 20 rows |
| `historicalOrders` | `{type, user}` | "at most 2000 most recent historical orders". No time filter. Weight 20 plus 1 per 20 rows |
| `userAbstraction` | `{type, user}` | One of `unifiedAccount`, `portfolioMargin`, `disabled`, `default`, `dexAbstraction`. The values are not defined further |
| `userRole` | `{type, user}` | See 1.1. Weight 60 |

Pagination: "Responses that take a time range will only return 500 elements or distinct blocks of data. To query larger ranges, use the last returned timestamp as the next `startTime`." The same page states 2,000 rows per `userFillsByTime` response. The two statements are not reconciled.

The pages are silent on row ordering, on `tid` uniqueness or monotonicity, on the ordering of rows with equal timestamps, on the retention of funding rows, and on the HTTP status returned when a rate limit applies.

### 1.4 Order statuses

`orderStatus` documents 29 status strings (`unknownOid` is the separate answer for a missing order): `open`, `filled`, `canceled`, `triggered`, `rejected`, `marginCanceled`, `vaultWithdrawalCanceled`, `openInterestCapCanceled`, `selfTradeCanceled`, `reduceOnlyCanceled`, `siblingFilledCanceled`, `delistedCanceled`, `liquidatedCanceled`, `scheduledCancel`, `tickRejected`, `minTradeNtlRejected`, `perpMarginRejected`, `reduceOnlyRejected`, `badAloPxRejected`, `iocCancelRejected`, `badTriggerPxRejected`, `marketOrderNoLiquidityRejected`, `positionIncreaseAtOpenInterestCapRejected`, `positionFlipAtOpenInterestCapRejected`, `tooAggressiveAtOpenInterestCapRejected`, `openInterestIncreaseRejected`, `insufficientSpotBalanceRejected`, `oracleRejected`, `perpMaxPositionRejected`. `WsOrder.status` refers to the same list. The pages do not document which transitions are possible or whether `filled` can be partial.

### 1.5 Limits

- REST: 1,200 weight per minute per IP. The rate-limit page does not state the response to an exceeded limit.
- WebSocket: at most 10 connections, 30 new connections per minute, 1,000 subscriptions, 10 unique users across user subscriptions and 2,000 client messages per minute.
- Address-based limits apply to actions only, not to info requests.

### 1.6 Account modes

- Documented modes: unified account, portfolio margin, standard (manual) and the discontinued DEX abstraction.
- "For API users, unified account and portfolio margin show all balances and holds in the spot clearinghouse state. Individual perp dex user states are not meaningful."
- Consequence: per-DEX margin fields are meaningful only in standard mode.
- `userAbstraction` answers `"unifiedAccount" | "portfolioMargin" | "disabled" | "default" | "dexAbstraction"` without defining them. The exchange action `userSetAbstraction` accepts exactly `"disabled"`, `"unifiedAccount"` and `"portfolioMargin"` (agent form `agentSetAbstraction`: `"i"`, `"u"`, `"p"`). Portfolio margin and unified account are limited to 50k user actions per day; builder codes require standard mode.
- Since Lot 08-C-R2 ([ADR 0021](../adr/0021-standard-account-mode.md)) only `disabled`, the value that explicitly selects manual / standard mode, is supported. `default` (observed on the Testnet account in Lot 08-C-R1), the other modes and any undocumented answer are unsupported and fail closed; a mode not read yet is never standard. Diagnostics print the wire value and its class. The software never changes the mode; the [runbook](../08-testnet-runbook.md#account-mode-standard-only) documents the owner procedure.

### 1.7 Guarantees used and not used

| Property | Status | Use in this lot |
| --- | --- | --- |
| TLS server authentication of Testnet hosts | Transport property | Evidence is attributed to the configured venue |
| Address scoping of responses | Documented | Scope check on every message; not an ownership proof |
| Initial `isSnapshot` for fills and funding | Documented | Required before a session reports initial evidence |
| Inclusive `startTime` and `endTime` | Documented | Pagination re-reads the boundary millisecond and deduplicates |
| 2,000 rows per fills response, 10,000 retained fills | Documented | Completeness policy (section 6) |
| Global or per-stream sequence | Not documented | Never assumed |
| Row ordering, equal-timestamp ordering | Not documented | Never used as an execution ordering key |
| `tid` unique per account | Not documented | Not used alone; see section 4.2 |
| Common REST and WebSocket consistency point | Not documented | Not assumed; section 7 uses repeated observation |
| Snapshot completeness after reconnect | Partially stated, channel scope unstated | Treated as a hint; a new session needs reconciliation |

## 2. Account scope

`mm_hyperliquid::scope` defines the typed scope:

- `Network::Testnet` is the only network value. Mainnet does not exist as a value.
- `TradingAccount` and `SigningWallet` wrap `WalletAddress` separately. They cannot be swapped, and a scope refuses equal addresses.
- `AccountScope` binds the network, the trading account, the BTC perpetual instrument (`InstrumentId`, coin `BTC`), the trading session (`SessionId`) and the settlement currency (USDC).
- `ObservationSession` is a non-zero identity, strictly greater than every earlier observation session of the same WAL.

The signing wallet is optional for observation. No private key is read.

Evidence is checked against the scope:

- every `user` field must equal the trading account;
- every financial row must name `BTC`, or it is foreign-instrument activity;
- a client order identifier is ours only if its upper 64 bits equal the trading session.

## 3. Adapter structure

| Module | Role |
| --- | --- |
| `mm_hyperliquid::scope` | Typed scope and session identities |
| `mm_hyperliquid::private` | Pure normalization of wire rows into typed observations and engine inputs. No I/O |
| `mm_hyperliquid::evidence` | Fill and funding ledgers with identity deduplication, history pagination and completeness assessment, open-order and account snapshot comparison |
| `mm_hyperliquid::account_stream` | Bounded WebSocket session: subscriptions, acknowledgements, snapshots, heartbeat, scope checks |
| `mm_hyperliquid::info` | Typed info requests with documented bodies and weights, the `InfoSource` transport trait, the bounded HTTPS client (`HttpInfo`: no redirect, no proxy, 4 MiB body limit, deadline) and the request budget |
| `mm_hyperliquid::account` | Lot 08 wallet-role verification client, kept for the optional signer check |
| `mm_app::account_data` | Observation coordinator: session fencing, request budget, bounded acquisition, reconciliation protocol, diagnostics, runtime integration |

Raw JSON never reaches the engine. The adapter emits only `ExecutionEvent`, `FundingEvent`, `ReconciliationEvidence` and `AccountObservation` values built from checked fixed-point fields.

Units:

| Field | Engine type | Scale |
| --- | --- | --- |
| Price | `Price` | 10^-6 (`parse_atoms`) |
| Size and position | `Quantity`, `SignedQuantity` | 10^-6 atoms; a fill size must be a multiple of the BTC lot step |
| Fees, funding, PnL, margin | `Fee`, `Funding`, `Pnl`, `Notional` | 10^-12 USDC |

Parsing rejects signs on unsigned fields, exponents, empty fractions, excess precision and overflow. No value is rounded.

## 4. Normalization contracts

### 4.1 Order statuses

| Venue status | Class | Engine input for our order |
| --- | --- | --- |
| `open` | Live | `Acknowledged {cloid, oid}`. With `origSz − sz > 0`, also `OrderReport {Open, cumulative}` |
| `filled` | Terminal, executed | `OrderReport {Filled, cumulative = origSz}`. Requires `sz = 0` |
| `canceled`, `scheduledCancel` | Terminal, canceled | `OrderReport {Canceled, cumulative = origSz − sz}` |
| `marginCanceled`, `vaultWithdrawalCanceled`, `openInterestCapCanceled`, `selfTradeCanceled`, `reduceOnlyCanceled`, `siblingFilledCanceled`, `delistedCanceled`, `liquidatedCanceled` | Terminal, venue-initiated cancellation | Same as canceled; the cause is kept in diagnostics |
| `rejected` and the 15 `*Rejected` statuses | Terminal, rejected | `OrderReport {Rejected, cumulative = 0}`. A rejected row with `origSz − sz ≠ 0` is malformed |
| `triggered` | Unsupported (no trigger orders) | None. Fault |
| Any other string | Unsupported | None. Fault |

Rules:

- Order identity is `oid`. A row is ours only if its `cloid` is present and in our session namespace. Every other row is foreign. Foreign rows never become engine inputs.
- A foreign row decodes its identity, owner, instrument, side, status and times; its engine price and sizes are placeholders (price 1 atom, sizes 0) that nothing reads. Since Lot 08-C-R3 (finding R3-F1) a foreign row of the instrument also keeps the venue's limit price and sizes in `OrderRow::observed`, for observation only, when they decode on the size step; otherwise `observed` is `None` (unavailable, never zero) and the row is still accepted. `OrderRow::venue_values` returns the validated values of our rows and `observed` otherwise. Neither field reaches an engine input.
- An unsupported status, a malformed row or a non-BTC order of ours is a normalization fault. It never releases exposure (section 8).
- Cumulative quantity is `origSz − sz`, checked: `sz ≤ origSz` and `origSz > 0`.
- The order manager decides the effect. A terminal report whose cumulative exceeds the applied fills leaves `MissingExecutions` until the fills arrive. A stale non-terminal report cannot reopen a terminal order.
- An HTTP placement acknowledgement is a transport fact. Only a venue order row or fill establishes acceptance or execution. Live amendments stay disabled.

### 4.2 Fill identity

`ExecutionId = (oid << 64) | tid`, both u64. The mapping is injective.

Rationale:

- A trade execution of one order is identified by the order and the trade. The docs do not state that `tid` alone is unique per account. Both sides of one trade share a `tid`, so a self-trade could produce two rows with one `tid` and different `oid`s.
- Including `oid` removes that dependency.
- `time` and `hash` are not part of the identity. They are part of the payload checked for equality.

The scope of an identity is the network, trading account and instrument. Two rows with one identity must have identical payloads: coin, side, price, size, fee, fee token, time, hash, crossed, start position and closed PnL. Otherwise the second row is a conflict: a normalization fault that is never applied.

Fill to engine:

- `Fill {execution_id, order: OrderRef::exchange(oid) plus our cloid when the order is known, side, price, quantity, fee, fee_currency: USDC}`.
- `feeToken` must be `USDC`; no conversion is attempted. `builderFee` is already included in `fee`.
- A row with `liquidation` is unsupported. Liquidation fills are outside the model and invalidate the session.
- Fills carry no `cloid`. A fill for an order not yet seen is delivered by `oid` only; the order manager parks it until an acknowledgement binds the `oid`.
- A fill for a known foreign order is foreign evidence. It is not applied, and it disqualifies the account.

### 4.3 Funding identity

- `FundingId = time` in milliseconds, scoped to the network, account and coin `BTC`.
- The amount is signed USDC: positive received, negative paid, unchanged from the venue. Fees and funding stay separate, and funding never changes cost basis.
- A duplicate with an equal amount is ignored by the existing ledger. A conflicting amount is quarantined by the engine as `ContradictoryEvent`.
- Funding for another coin is foreign-instrument evidence and disqualifies the account.
- The position ledger remembers applied funding identities and keeps a watermark of evicted ones. A delayed funding above the watermark is applied or recognized. One at or below the watermark that is not remembered cannot be proven new: the engine quarantines it as `DeduplicationUncertain`. It is never dropped silently.
- Since Lot 08-C-R2 a venue settlement carries the signed venue position it was paid on (`szi`) and is applied only when attributed (section 4.5). A retained settlement is the single obligation for its identity: an identical repeat is a duplicate, a different payload is a `ContradictoryEvent`.

### 4.4 Account observations

`AccountState` keeps the venue values distinct from local accounting:

- account value, total margin used, cross maintenance margin used, withdrawable;
- BTC `szi`, entry price, unrealized PnL, liquidation price, margin used, leverage type and value;
- count of foreign positions;
- account mode from `userAbstraction`.

Rules:

- It produces `AccountObservation {provenance: VenueObserved, valid}`. `valid` requires standard mode, cross leverage, a one-way position and no foreign positions.
- The venue entry price and PnL are diagnostics. They never replace local cost basis or realized PnL.
- No leverage or margin configuration is changed.
- `VenueObserved` is not authoritative (section 5). The risk writer therefore keeps rejecting valuation, so no venue account observation can authorize an exposure-increasing action.

### 4.5 Funding attribution

Lot 08-C-R2 ([ADR 0020](../adr/0020-funding-attribution-and-payload-revision.md)). Hyperliquid pays funding on the whole account position of the coin, whoever opened it. A settlement is engine funding only when the engine proves the whole venue position at the settlement time was its own.

Adapter inputs (`mm_app::account_data`):

| Venue row | Engine input |
| --- | --- |
| Instrument fill of one of our orders, or of an order not yet known | `VenueFill {fill, venue_time_ms, venue_start_position}` (`startPosition`) |
| Instrument fill of a known foreign order, at or after the session start | `ForeignActivity {venue_time_ms}` |
| Instrument funding at or after the session start | `VenueFunding {funding, venue_position}` (`szi`) |
| Other coins, rows before the session start | Counted as foreign; no input |

Engine trace (`mm_engine::attribution::Timeline`, 1,024 fills, preallocated):

- Anchor: an in-order engine fill whose `startPosition` is zero while the engine position before it is zero, and no intact segment already covers its time.
- The segment stays intact while every instrument fill is an engine fill, applied in venue time order with `startPosition` equal to the traced position.
- Breaks: a foreign or parked fill, or foreign activity, at time t (positions known through t-1); an out-of-order fill (through t-1); a `startPosition` mismatch (through the last fill before it); lost facts (queue fault, disconnect, restart, session change) and a successful restatement reset the segment.
- A fill or foreign activity at or before an already attributed settlement contradicts it: `AccountingDivergence`.

Attribution of a settlement at time T requires, in this order of precedence:

| Check | Refusal reason |
| --- | --- |
| `szi` non-zero | `ZeroPosition` |
| A segment anchored at or before T | `NoAnchor` |
| The segment still intact at T | `Broken` |
| No order with remaining quantity, uncertain outcome, missing executions or fill awaiting attribution | `InFlux` |
| No retained fill in millisecond T | `EqualTimestamp` |
| The fills before T still retained | `Evicted` |
| Traced position at T equals `szi` | `PositionMismatch` |

A refused settlement is retained as `UnresolvedEvent::VenueFunding` with reason `FundingUnattributed`, keeps its complete evidence, blocks placement and is reprocessed by `Input::Retry`. `Input::Funding` keeps its original meaning (the simulated venue and records written before this lot) and is not sent by the adapter.

History candidates (`mm_hyperliquid::evidence::account_history`) apply the same rule to REST funding rows. Without a fill in millisecond T, `szi` must equal the running sum of our fills before T. With fills in T, `szi` must lie between the position before them plus the sum of tied sells and plus the sum of tied buys:

- outside that range, or `szi` zero: `FundingUnattributed`, the attempt holds with `FinancialObligation`; this takes precedence over every ambiguity;
- inside it: `FundingAmbiguous`, the history is omitted from the candidate (as for equal fill timestamps).

## 5. Evidence authority

`HistoryProvenance` gains `VenueObserved`. It means:

- acquired from the configured venue over a server-authenticated channel;
- scope-checked and normalized;
- assessed for completeness under section 6.

It carries no proof of history continuity or ordering, so it is `Unauthoritative` in every mode ([ADR 0019](../adr/0019-venue-observed-evidence.md)).

| Provenance | Simulation | Venue | Who constructs it |
| --- | --- | --- | --- |
| `InternallyValidated` | Unauthoritative | Unauthoritative | Any caller |
| `VenueObserved` | Unauthoritative | Unauthoritative | Any caller. Grants no authority, so forging it gains nothing |
| `SimulatedVenue` | Authoritative | Inadmissible | Simulation |
| `ExternallyAuthenticated(VenueAttestation)` | Authoritative | Authoritative | Nobody. `VenueAttestation` stays sealed in `mm-engine` with no constructor |

Consequences:

- `VenueObserved` reconciliation verifies local state and fails closed when it disagrees. It never resolves an obligation, never proves an absence and never restates.
- Lifecycle uncertainty is resolved by venue facts, not by reconciliation evidence: a terminal `orderStatus` row is delivered as an `OrderReport` of the current observation session.
- Financial obligations (quarantined fills, lost events, position or accounting divergence) cannot be resolved from Hyperliquid evidence in this lot. They stay held. Section 9 defines the operator-assisted path.
- `VenueAttestation` requires a source with an authoritative execution ordering key and a continuity proof. The documented Hyperliquid API provides neither. A qualified, block-ordered node feed is a candidate for a later lot. It is not designed here.

## 6. Historical completeness

`evidence::HistoryWindow` assesses one paginated time range `[start, end]` (milliseconds, both inclusive):

1. Request `[cursor, end]` with `cursor = start`.
2. Reject rows outside `[cursor, end]` and rows of another user (scope fault).
3. Insert each row into the identity ledger. A duplicate with an equal payload is ignored; a conflict is a fault.
4. If the page holds fewer rows than the page limit, the window is complete through `end`.
5. Otherwise set `cursor = max(time)` of the page. The boundary millisecond is read again, because the bounds are inclusive and several rows can share it.
6. If the new cursor equals the old one, the page is full of one millisecond. The window cannot progress and is `Incomplete(NonProgressing)`.
7. A page limit of 500 is used for funding (the generic rule). For fills the stricter of 2,000 and the generic 500 does not decide completeness alone: any page with 500 rows or more is treated as possibly truncated.
8. Pages are bounded per window (default 64). Exhausting the budget is `Incomplete(PageBudget)`.
9. Fills: if the window holds 9,000 rows or more, it is `Incomplete(Retention)`. Only the 10,000 most recent fills are retrievable, and a margin of 1,000 covers fills that arrive during acquisition. A window ending at the acquisition time holds the most recent fills, so below the margin every row in it is within retention.
10. The ledger has a fixed capacity (default 16,384 rows). Reaching it is `Incomplete(Capacity)`. Rows are never dropped to fit.

A complete window establishes only that the venue returned every row it would return for that range at that time. It is not a continuity proof.

Ordering: history rows are sorted by `(time, oid, tid)` for verification only when every row of the window has a distinct `time`. Attribution is checked first (Lot 08-C-R1): a foreign or unattributed fill holds even when it shares a millisecond with another fill, so a tie never hides foreign activity. If every fill is ours and two fills share a millisecond, the history is omitted from the candidate (`history: None`). The candidate then verifies position and open orders only. A sort by `tid` is never used as an ordering key.

## 7. Reconciliation protocol

The coordinator (`mm_app::account_data::Coordinator`) separates the seven stages.

1. **Acquisition.** Open a new observation session N:
   - connect;
   - subscribe to `orderUpdates`, `userFills`, `userFundings`, `allDexsClearinghouseState` and `userEvents` before any REST request;
   - require every acknowledgement and the initial fills and funding snapshots.
   The writer records `Private {session: N, connected: true}`. Stream events are normalized and forwarded as private facts of session N through a bounded queue.
2. **Normalization.** On a worker thread, outside the writer:
   - pass A: `userAbstraction`, `clearinghouseState`, `frontendOpenOrders`, paginated `userFillsByTime` from the trading-session start, and paginated `userFunding`;
   - `orderStatus` by client identifier for every local order with an uncertain placement or cancellation;
   - pass B: `clearinghouseState` and `frontendOpenOrders` again.
   Every request is charged to the request budget before it is sent (section 10).
3. **Completeness assessment.** Fills and funding windows complete (section 6). Pass A and pass B open orders and BTC position are equal. No financial stream event arrived for session N between the start of pass A and the end of pass B (counter comparison). The account mode is supported, and there is no foreign exposure.
4. **Candidate construction.** The candidate is `ReconciliationEvidence` with:
   - `venue_sequence` equal to the writer's value captured before pass A;
   - provenance `VenueObserved`;
   - the BTC position from pass B;
   - our open orders, sorted by client identifier, with every field;
   - the history when section 6 allows it.
   Before the candidate, terminal `orderStatus` rows for uncertain orders are delivered as facts, together with the history fills of those orders. The writer deduplicates them by `ExecutionId`.
5. **Validation against obligations.** The writer processes `PrivateFact {session N, Reconcile}`. The engine checks staleness (`venue_sequence`), uncertainty, missing executions, position, open orders and history. Any change of the writer's venue sequence during acquisition makes the candidate stale; it is discarded before submission.
6. **Durable commit.** The input is journaled as `ReconcileExact` before it is applied, like every writer input. Replay reproduces the outcome. A refused reconciliation leaves financial state unchanged.
7. **Session qualification.** The observation session is `Verified` only when the writer returns `Reconciled` for session N with no remaining obligation. A reconciliation refused for journal capacity is `Held(Journal)`; any other refusal is `Held(Rejected)`. `Verified` never activates the runtime and never authorizes execution: `VenueObserved` is not authoritative, and venue execution remains `VenueExecutionUnavailable`. `Verified` means that the evidence matched local state; it does not repair lost continuity. After a queue fault, the fault and the writer-reconstruction requirement remain until the Lot 07-R1 reconstruction procedure.

Retries: an unstable attempt, a transport failure or a rate limit is retried with a new pass, at most `max_attempts` times (default 3), with bounded backoff; the final state is then `Held(reason)`. Delivered terminal facts also start a new pass. Incomplete history, foreign exposure, an unsupported account mode, a protocol fault and the request cap hold at once: a new pass cannot change them. Only submitted candidates are journaled, so a failed attempt adds no WAL record.

## 8. Observation-session fencing

| Event | Effect |
| --- | --- |
| Disconnect, heartbeat timeout, subscription error | Journal `Private {N, connected: false}`. The risk writer clears private qualification. The coordinator state becomes `Fenced(N)`. A new session N+1 must reconcile again |
| Account-event queue overflow | Journal `QueueFault`. Delivery is uncertain, so the writer requires reconstruction. Session N is fenced |
| Malformed or unsupported financial evidence, conflicting identity | Same as overflow: the event cannot be applied, so it is treated as lost (`QueueFault`). The raw cause is kept in diagnostics, without the account address |
| Late fact from session M < N | The writer classifies it: a known identical fill or funding is `PrivateDuplicate` and is harmless. Anything else sets the private history gap |
| Restart | Replay restores the last private session. The writer marks it disconnected (`ExecutionRestart`). The next session identity is one more than the replayed maximum, so evidence of an older session cannot qualify a new one |

Exposure is never released by fencing. Reservations, unknown outcomes and open orders carry across sessions.

## 9. Held and operator-assisted recovery

When an obligation cannot be resolved from venue-observed evidence, the coordinator reports `Held` with its reasons:

| Reason | Meaning |
| --- | --- |
| `UnknownPlacement` | `orderStatus` answered `unknownOid` |
| `HistoryIncomplete` | Non-progressing, retention, page budget or capacity |
| `OrderingAmbiguous` | Equal fill timestamps; history omitted |
| `ForeignExposure` | Foreign open orders, positions or fills |
| `FinancialObligation` | Quarantined financial events, lost events or divergences; a history settlement that cannot be attributed (section 4.5) |
| `Unstable` | Passes disagree, or concurrent financial events |
| `Unsupported` | Account mode other than `disabled`, status or fee token |

The runtime stays held. The owner has three options:

- leave the session held;
- shut down and let all venue orders reach a terminal state, verified manually on the venue interface;
- start a new trading session from a flat, order-free account, which is verified by a new reconciliation with no history before it.

No procedure in this lot resolves a financial obligation from venue-observed evidence. An unattributed settlement retained by the engine can be retried with `Input::Retry` once the engine is quiescent; retry applies it only if the attribution rule of section 4.5 now holds.

## 10. Request budget and backpressure

`info::RequestBudget` is a fixed-window weight ledger:

- the default is 600 weight per minute, half of the documented IP limit;
- each request charges its documented base weight before it is sent;
- each response charges ceil(rows / 20) more for history requests.

A request that does not fit is refused locally as `RateLimited { retry_at_ms: Some(window end) }`, without sending. A clock that moves backwards never resets the window early. Each attempt is also capped at 256 requests (`Resource`).

Error classes:

| Class | Examples | Retry |
| --- | --- | --- |
| `Transport` | Connect, TLS, timeout, body read | Bounded, with backoff |
| `RateLimited` | HTTP 429, local budget refusal | Bounded, after the window |
| `Protocol` | Non-200 status, schema, scope | No; fault |
| `Incomplete` | Window outcome, including ledger capacity (section 6) | Held with `HistoryIncomplete` |
| `Resource` | Request cap per attempt | No; held |
| `Unsupported` | Account mode, status, fee token | No; held |
| `Configuration` | Address, network | No; permanent |

Acquisition runs on one worker with at most one request in flight. It never uses the execution transport, the signer or the protected WAL budget.

Reconciliation records use the ordinary WAL budget. An ordinary refusal (`Quota`, `Backpressure`) holds the reconciliation and appends nothing. The protected budget stays available for halt, revocation and emergency cancellation.

## 11. Diagnostics

`account_data::Diagnostics` reports:

- public market-data health, separate from account-data health;
- account-data connection state and the current observation session;
- account-state age;
- reconciliation stage, attempt and completeness;
- outstanding obligations by reason;
- execution eligibility, taken from the risk writer.

No account address appears in diagnostics or logs. A configured address is redacted to its first six and last four hexadecimal characters.

## 12. Read-only Testnet campaign

`--testnet-observe-plan <CONFIG>` prints the campaign and its digest:

- endpoints and subscriptions;
- REST requests and weights;
- duration;
- output;
- retention.

`--testnet-observe <CONFIG>` refuses to run unless the configuration's `approved_plan` field equals that digest. The configuration holds only the public trading-account address. The signing wallet is optional. No credential is read, no action is signed, and the output is a redacted diagnostic report.

Since Lot 08-C-R1 ([plan](../benchmarks/08-c-r1-active-account-observation/plan.md)):

- `duration_ms` is a fixed observation window. It starts when every subscription is acknowledged and the initial snapshots have arrived, and it ends only when it elapses or the account stream faults. Startup and the final acquisition each have a 30 s limit.
- Every account-connection message is counted once by channel and phase (startup, window, final), including acknowledgements, pongs and WebSocket control frames. Update rows are live, historical replay or boundary by venue time against the connection time (2 s boundary).
- An initial acquisition at window start, report-only audit reads (`historicalOrders` decoded by `mm_hyperliquid::detail`, `orderStatus` by venue order id for at most 32 orders) and a final acquisition at window end.
- A pure venue-consistency audit compares venue responses with each other: snapshots against REST, orders against fills, `orderStatus` against `historicalOrders`, the position chain, the final position, funding against the position, realized PnL against an independent average-cost recomputation, fee-rate consistency, foreign classification and window stability. It never builds an engine input.
- The report separates summary sections (for the repository) from an owner-only detail section that carries no address, order id, trade id or hash.
- `historicalOrders` returns one row per status change, not one row per order. An order appears as `open` and again with its terminal status, and both rows can carry the same timestamp. The audit groups rows by venue order id, across coins: a group that contains any row of the instrument is audited as a whole. The terminal row (latest status time) represents the order. A group with two different terminal statuses, or with a different side, original size, placement time, coin, owner classification or client-identifier presence, is incoherent and fails the order checks. Repeated identical rows and equal timestamps are tolerated. Observed in the R1 campaign on 2026-12-07; the grouping is covered offline since Lot 08-C-R2 (`status_history_grouping_is_robust_to_repetition_ties_and_identity_conflicts`).
- Accounts in any mode other than `disabled` are held as `unsupported` before any other rule. The R1 campaign observed `default` on the owner's account (finding F3); see section 1.6.

Since Lot 08-C-R3 (plan revision 4, [plan](../benchmarks/08-c-r3-final-read-only-qualification/plan.md)):

- The owner trades manually in the Testnet web interface during a 600-second window, following a fixed sequence that the plan text carries: a resting order placed and canceled, a market buy, a partial market sell, a hold across a full hour when the start time allows, and a full close. The command prints T0 (the end of the initial acquisition) and each step's UTC time on standard error. It still sends no order and signs nothing; every order is foreign.
- The audit reads (`historicalOrders`, `orderStatus`) follow the final acquisition, and the twelve venue-consistency checks run on the history read after the window, so the window's orders and fills are audited.
- `window_stability` no longer tolerates change because live rows exist. The initial history must survive unchanged, and every fill or settlement added during the window must have been received live with the same payload. Every live row must appear in the final history, pass A must equal pass B in each acquisition, and the initial position must lie at the end of the initial fill chain.
- A live qualification adds seven checks:
  - `account_mode`: `disabled` in both acquisitions.
  - `perps_collateral`: account value and withdrawable above zero.
  - `collateral_change`: flat at both ends, the account value change equals the window's closedPnl - fees + funding within 0.000001 USDC per row.
  - `live_orders`: the last live `orderUpdates` status, side, size and owner per order against `historicalOrders`.
  - `live_fills`: identical in the final REST history and linked to a known order.
  - `live_position`: every BTC position streamed by `allDexsClearinghouseState` lies on the fill chain.
  - `live_coverage`: an order seen open then canceled, a fill, a non-zero position, and flat with no open order at the end. A live settlement is reported but optional.
- Writer events mapped from the stream are counted by kind, including `VenueFill`, `ForeignActivity` and `VenueFunding`. None is submitted.

Since the Lot 08-C-R3 hardening (plan revision 5), the live qualification is stricter:

- **Precondition gate.** At the end of the initial acquisition the command checks, before announcing T0: account mode `disabled`; BTC position zero in pass A, pass B, the account summary and the last stream frame; no position on another coin or DEX; no open order on any coin in both passes; pass A equal to pass B; no stream fault, a coordinator neither fenced nor disconnected, live rows within limits; the sequence ending 60 s or more before the window closes. It also validates the S1 price (90% of the first best bid, rounded down to a valid venue price, below the bid), every manual size against the size step, every manual order value against the 10 USDC minimum plus 20%, and the withdrawable against 110% of the largest position at the best ask. If any condition fails, T0 is not announced and the `preconditions` check fails.
- **Live classification.** Update rows are live only when their venue time is more than 2 s after the connection. Historical replay and boundary rows never count as live evidence. Coverage counts only events more than 2 s after T0.
- **Two-way reconciliation.** `live_orders` also requires a live update for every BTC order that `historicalOrders` shows placed or changed live, and refuses a status time going back or a status after a terminal one. `live_fills` also requires every REST fill with a live venue time to have been received live with the same payload.
- **Window fill chain.** `live_position` orders the fills added during the window by venue time and, at equal times, by start-position linkage from the initial position. Every fill must be linked and the chain must end at the final position. The streamed positions, in arrival order, must follow the chain points without going back; repeats and skipped points are allowed, because the account, fill and order channels have no common sequence and deliver with independent delays. The last streamed position must be the chain end.
- **Funding.** When the hold covers a full hour with 60 s after it, `live_funding` requires a live settlement within 60 s after the hour, on a non-zero position equal to the chain at its time, confirmed by the final history. Otherwise funding is reported `UNQUALIFIED` and not required; an inconsistent settlement still fails.
- **Verdict.** `QUALIFIED` only when every required check is `PASS`. `N/A` on a required check is not a pass.

Since correction R3-F1 (plan revision 6), `live_orders` compares the last live `orderUpdates` row of each order with its `historicalOrders` row field by field: status, side, owner, instrument, placement time, status time, limit price, original size and remaining size. The order id is the join key. Prices and sizes are the venue's values (`OrderRow::venue_values`), never the placeholders of a foreign row. Each field is `Agrees`, `Differs` or `Unavailable` (not decoded on one side, or a status the history does not classify). `Unavailable` is never zero and never an agreement: it fails the check like a difference. The note gives one count per field for each outcome. The owner-only detail keeps every live order row and its comparison, so that a later reading can re-derive the check without reconstructing data. Campaign 2 recorded only counts for these rows and cannot be requalified offline.

Integration requirements for Lot 08-D, from the campaign 2 observations: (1) a fill can arrive before the `orderUpdates` row of its order (observed for every market order in campaign 2), so a fill of an order not yet known stays unattributed and blocking until the order's identity is established, and is then attributed exactly once; (2) attribution must never depend on arrival order across `orderUpdates`, `userFills`, `userFundings`, `userEvents` and REST history: the same set of facts must give the same attribution in any order; (3) `userEvents` repeats fills and settlements of the specialized streams (4 repeats in campaign 2): duplicates stay idempotent by execution identity and settlement identity and never apply twice, and a repeat with another payload is a conflict; (4) an unattributed fill or settlement keeps exposure-increasing actions blocked until its attribution is established, and is never adopted, guessed or released by a timeout.

A read-only observation qualifies the adapter against real responses only for the evidence the account actually contains. An empty account does not qualify fill, funding or lifecycle behavior.
