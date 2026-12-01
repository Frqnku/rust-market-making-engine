# Engine ports

The Lot 07 writer provides action-bound simulation permits and isolated cancellation resources. The venue execution adapter must qualify durable acknowledgement, same-action handoff and private recovery before transport can use those contracts. [Risk gateway checklist](07-risk-gateway-checklist.md)

Phase 01 includes the Rust clock and market snapshot contracts. Lot 03 moved the book level and the snapshot invariant to `mm-domain` (`BookLevel`, `ValidatedBookSnapshot`, `MAX_BOOK_DEPTH = 64`) and added the engine-owned `OrderBook` (section OrderBook). The remaining signatures describe messages and ownership for the lots that first use them. They can evolve with those implementations.

## Clock

`Clock::now(&self) -> MonotonicNanos` synchronously reads a nondecreasing session-relative timeline. Equal samples are valid. Live ingress and engine share an epoch based on `Instant`. Replay injects a clock and advances it before applying each recorded input. The adapter supplies the venue's `UnixMillis` separately. A reversed elapsed-time comparison is an explicit error. The live boundary treats span overflow or a detectable clock failure as a fault. Wall time for protocol operations stays in adapters. Replay records time-dependent inputs and tie order.

## OrderBook

The single engine writer owns one `OrderBook` per instrument (Lot 03, [specification](03-order-book.md), [ADR 0006](../adr/0006-order-book-engine.md)). Input: `apply(&MarketDataUpdate, &GenerationGate) -> Result<Applied, ApplyError>`, synchronous, allocation-free, with contextual checks before an infallible commit. Outputs are borrowed views only: `quotable_view(&GenerationGate, MonotonicNanos) -> Option<QuotableView>` for trading code, re-checked at every call, and `diagnostic_view() -> Option<BookView>` for observability. `state(&GenerationGate, MonotonicNanos) -> BookState` names why a retained book is not quotable. No lock, thread or async dependency; projections for the dashboard copy values out of a view.

## TradingState

The single engine writer owns one `TradingState` per instrument and account (Lot 04, [specification](04-order-position-management.md), [ADR 0007](../adr/0007-order-and-position-management.md)). Input: `process(&Input) -> Result<Outcome, ProcessError>`, synchronous, allocation-free in steady state, prepare then infallible commit. Inputs are commands (`Place`, `Cancel`, `Amend`, `CancelReplace`), normalized `ExecutionEvent`s, `FundingEvent`s, position observations, reconciliation evidence and, since Lot 04-R2, recovery inputs (`BeginRecovery`, `AbandonRecovery`, `Restate` with complete qualified evidence; [ADR 0008](../adr/0008-accounting-restatement.md)). Outputs: the outcome, read-only accessors (`orders()`, `position()`, `reconciliation()`), `exposure()`, `placement_block()` and, since Lot 04-R3, `authorization()` (business blocks plus the configured `ExecutionMode`; venue-connected execution unavailable before Lot 08; [ADR 0009](../adr/0009-execution-authorization-and-evidence-authority.md)) for Lot 07, `pnl(valuation, now, max_age)` for observability. The journal contract (write-ahead, durable acknowledgement before emission, exact replay) is in the specification; Lot 04 provides an in-memory adapter only.

## MarketDataGateway

A concrete async source owns `connect → subscribe → read → reconnect`. Its input is a validated Testnet source config with one catalog instrument and an injected clock. Its output is a bounded FIFO of `MarketDataUpdate`, a level-triggered generation gate, and structured source status for supervision. The producer publishes normalized events synchronously with a nonblocking enqueue. The engine consumes them synchronously. Fixtures can drive the same queue and gate. A gateway trait can wait for a use case that needs one.

Source ordering is FIFO for validated snapshots inside a generation. Reconnect starts a new generation. Sequence is local and provides no continuity proof at the venue. Transport, timeout, protocol, precision, saturation and closed consumer errors have distinct dispositions. Only validated fresh snapshots in the current generation can establish a market view. See the [Lot 02 contract](02-market-data.md).

## ExecutionGateway

Use an async runner around a bounded command receiver and a separate control/cancel receiver. Inputs are expiring approved commands carrying a single-use command ID, instrument, client order ID and normalized order payload. Command variants include place, cancel, amend and reconciliation requests. Approval capability construction belongs in the engine risk module, with a restricted read-only payload API for adapters.

Outputs are typed, correlated acknowledgements, venue order updates, fills, funding and reconciliation results. Each records source metadata and an observation timestamp where applicable. Transport receipt, venue acceptance, rejection and executed quantity are distinct facts. Events can arrive before a command acknowledgement. Source order is per stream. Engine sequence defines cross-stream application order. Deduplicate fills before accounting by venue/account-scoped immutable identity (`ExecutionId`; the trading state never treats a cache miss for a settled order as novelty). Terminal confirmations must carry the final cumulative executed quantity. Confirm authoritative venue fields and signed-action semantics with Testnet fixtures before Lot 08.

Return explicit rejected, definitely-unsent and outcome-unknown categories. A timeout after handoff is outcome-unknown. Gate new exposure, keep the corresponding reservation and query authoritative order status by client/venue ID plus open orders, fills and positions. Reconcile under one writer, reach a verified watermark if available, then reopen. A private-event queue stall or dropped message invalidates execution health even when market data is current.

The Testnet runner owns signing, TLS, rate limits and connection recovery. Its signed endpoint is fixed at composition. A simulated runner produces the same fact types. The replay scheduler may drive the simulated runner synchronously at deterministic times.

## EventStore

The hot path offers an owned, versioned record to a bounded writer queue and receives an immediate outcome of queued, full or closed. The background owner writes batches, flushes or checkpoints, and reports durable progress or a typed persistence failure. A durable acknowledgement means data reached the configured durability boundary, including the recorded sequence, with the relevant OS sync operation completed. A queued record has provisional status. Order intents require durability before dispatch.

Readers open a segment, validate schema and sequence, and stream ordered records. Replay can use blocking reads outside engine transitions. Reports distinguish missing data, format/version errors, integrity or sequence failures, and I/O errors. An incomplete required segment cannot yield a qualified replay. A crash restart inspects the last durable sequence, gaps and unresolved intent IDs before resuming execution. Storage formats can be selected independently of the in-memory event contracts.

Lot 02 starts with a single writer and a market capture, stored since Lot 02B in the checksummed binary format of the [binary capture specification](02b-binary-capture.md). Later execution and deterministic replay add durable intent acknowledgements and core-applied event sequencing. Benchmark Parquet for offline analytics once datasets warrant columnar storage. [Architecture](../../ARCHITECTURE.md)
