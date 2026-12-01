# Glossary

| Term | Meaning |
| --- | --- |
| Perpetual future | Derivative with no scheduled expiry. Funding periodically transfers value between sides under venue rules. |
| Base / quote / settlement | Base is the traded unit. Quote is the price denomination. Settlement is the currency of cash movements. |
| L2 book | Aggregated visible quantity by price level and side. Published depth can cover a subset of the full order book. |
| Best bid / ask | Highest visible buy and lowest visible sell price. Their difference is spread and their average is midpoint. |
| Depth / imbalance | Available size in selected levels, and a normalized measure of the relative quantities on the two sides. |
| Locked / crossed book | Best bid equal to (locked) or above (crossed) the best ask. Both are refused as invalid snapshots. |
| Prefix sum | Running total `q0 + … + qi` stored per level, so the quantity of the first `n` levels is one lookup. |
| Quotable book | A book of the current generation, fresh, two-sided and not faulted. Only it yields a `QuotableView`; any other retained book is diagnostic. |
| Generation fault | A contextual rejection (sequence gap, time regression, instrument mismatch) that keeps a generation non-quotable until a newer one delivers a snapshot. |
| Quote intention | Lot 05 strategy output: a desired passive price and size for one side with its provenance (generation, sequence, receipt and creation times, expiry, strategy, configuration digest). Not an order, request, permit or exchange identifier; Lot 07 risk approval decides. |
| Fair value | The exact price a strategy quotes around: the midpoint or the microprice, kept as an exact rational number of atoms until a quote price is formed. |
| Microprice | Best-level fair value `(ask × bid_qty + bid × ask_qty) / (bid_qty + ask_qty)`: it leans toward the side with less resting quantity. No predictive power is claimed without empirical qualification. |
| Reservation price | The fair value shifted against the inventory (`fair − shift`, lower when long): the price at which the dealer is indifferent to trading one more unit. |
| Half-spread | Distance from the reservation price to one quote; the full spread is the distance between bid and ask. |
| EWMA variance rate | Time-decayed realized variance of log returns divided by the time it covers (return variance per second); consistent for irregularly spaced snapshots. |
| Avellaneda–Stoikov | Optimal market-making model for a CARA dealer with Brownian prices and exponential order arrival intensity; Lot 05 uses it with an explicit quote size and a rolling horizon (an adaptation for perpetuals). |
| Rolling horizon | A constant risk horizon applied at every decision instead of the time remaining to a terminal date. |
| Directional normalization | Rounding a quote to a venue-valid price in the passive direction: bids down, asks up; sizes always down. |
| Passive quote | A quote that does not reach the opposite best price of the observed book; it may still cross on arrival, so execution must use post-only orders. |
| Repricing recommendation | Keep, place, amend, cancel-and-replace, cancel, wait, suppress or withheld: what pricing suggests for the live orders of one side; never executed by pricing. |
| Hysteresis (repricing) | An asymmetric tolerance band: an order more aggressive than desired is replaced at once, a less aggressive one only beyond a larger tolerance and after a minimum interval. |
| Adverse selection | The tendency of passive fills to precede price moves against the filled side (informed flow); priced by an explicit buffer in the dynamic spread. |
| Deterministic kernel | `exp` and `ln_1p` built only from IEEE 754 basic operations, so pricing decisions are bit-identical across platforms (the standard library versions are not). |

| Inventory skew | Quote or size adjustment that discourages additional inventory in the already exposed direction. |
| Inventory target | Configured policy objective in signed base atoms. |
| Projected inventory | Filled position plus all buy reservations for the upper endpoint, or minus all sell reservations for the lower endpoint. |
| Directional capacity | Incremental quantity up to the configured boundary from the corresponding worst-case position. |
| Inventory pressure | Bounded linear or nonlinear response to directional utilization outside the neutral band, used for quote adjustments. |
| Passive unwind | Advice to cancel worsening orders and issue passive intentions that reduce filled exposure toward a stopping position. |
| Directional exposure duration | Elapsed monotonic time since the current filled-position sign began or was first observed. |
| Post-only | An order instruction intended to rest on the book or be rejected or canceled if it would otherwise take liquidity. |
| Fill | Execution of all or part of an order. One order can produce multiple fills. |
| Cost basis / average entry | Remaining allocated acquisition or opening cost for a position, and the per-unit price derived from it. |
| Notional / exposure | Notional is price × size. Risk exposure includes current positions and worst-case outstanding orders. |
| Realized / unrealized PnL | Trading result on closed quantity, and the marked result of the remaining position. Fees and funding are tracked as separate cash flows. |
| Tick / lot | Valid increments for price and quantity. Hyperliquid price precision can vary with magnitude. |
| Client / venue order ID | Client-generated correlation ID and exchange-generated order ID, each with a defined scope. |
| Generational handle | Internal order reference of slot index and slot generation. Releasing the slot increments the generation, so an old handle never names a later order. |
| Tombstone | Bounded record of a settled order (identifiers, status, final cumulative quantity) used to recognize late events. Not proof that every execution was seen. |
| Weighted average cost (WAC) | Accounting that keeps one aggregate entry cost for the net position; a reduction releases cost pro rata. |
| Reservation | Quantity that may still change the position: open, pending, uncertain or reported-but-unapplied executions of an order. |
| Prepare and commit | Every fallible check and calculation first, then a commit that cannot fail; no rollback. |
| Reconciliation requirement | Sticky condition that blocks placement until authoritative evidence verifies local state. |
| Write-ahead journal | Each input recorded before it is processed; replay rebuilds the state exactly. |
| Request identity | Engine-issued `RequestId` of one cancellation or amendment request; every answer names it, so an answer never affects another request. |
| Reconciliation obligation | One justified resolution owed: a retained refused event, or an unbacked condition (lost event, position divergence, failed history verification). |
| Provisional accounting | Accounting applied in engine input order, not yet reproduced by a verified venue-order history. |
| Reconciliation | Resolution of internal uncertainty using authoritative exchange orders, fills and positions. |
| Restatement | Explicit replacement of the trading state's accounting by a candidate reconstructed from a complete qualified history in authoritative order; never a copy of venue figures, never implicit. |
| Consistency boundary | The recovery identity and the count of venue facts processed (`venue_sequence`) when a recovery was opened; restatement evidence must state it and the current count must still equal it (any venue fact invalidates the boundary). Reconciliation evidence states the count it was collected at. |
| Evidence authority | What evidence may establish, from its provenance and the execution mode: authoritative evidence resolves obligations it covers and may restate; unauthoritative (internally validated) evidence only verifies and fails closed. |
| Execution mode | `Simulation` (orders reach a simulated venue only) or `Venue` (Testnet or Mainnet; fail closed until Lot 08). Fixed by the configuration; decides authorization and evidence authority, independently of the accounting status. |
| Recovery budget | Configured limits on history length, open orders and the memory of verification and restatement, checked in O(1) before any processing; a deterministic, typed refusal when exceeded. |
| Provenance | Where evidence comes from: internally validated (built and checked locally) or externally authenticated (venue attestation, Lot 08). Recorded, never trusted. |
| Evidenced amendment | An amendment whose quantity executions proved, while its price and answer remain unestablished. |
| Feed generation | Local identity of one connection attempt. Invalidating it makes queued snapshots from that attempt ineligible. |
| Backpressure | Behavior when a consumer can't keep up. Bounded channels require an explicit full-queue policy. |
| Single writer | One task or thread owns mutations for a group of related state. |
| SPSC / MPSC | Single- or multi-producer queues with one consumer. |
| Fail closed | Permission defaults to blocked on missing, stale or inconsistent evidence. |
| Hot path / cold path | Latency-sensitive engine processing and adjacent work such as I/O, capture and telemetry. |
| Capture / frame | The durable record of one market data session, and one checksummed unit of it (length, CRC-32C, payload). See the [binary capture specification](specs/02b-binary-capture.md). |
| CRC-32C | 32-bit cyclic redundancy check with the Castagnoli polynomial. Detects accidental corruption; it does not authenticate. |
| Diagnostic export | JSON Lines rendering of a qualified capture for people. Never a capture or replay input. |
| Jitter | Variability in latency between comparable events. |
| NUMA | Topology where memory access cost depends on the CPU and memory node. |
| Replay | Reapply recorded inputs under explicit time, ordering and simulation assumptions. |
| Execution permit | Opaque capability for one checked action with committed reservation, journal acknowledgement, exact identity and a strict deadline. Lot 07 permits authorize only simulated handoffs. |
| Directional reservation | The unfilled or unapplied quantity, limit notional and retained slot count held for each side independently. |
| Risk session drawdown | Highest observed qualified marked session PnL minus current marked session PnL. The account equity observation is separate. |
| Durable receipt | Capability issued after a particular WAL owner synchronizes one record. The receipt is bound to the owner, record kind and sequence. |
| Handoff marker | Durable record placed before possible transmission. Without a terminal outcome, recovery conservatively retains exposure from the associated intent. |
| User-address subscription | Account observation selected by a public address over server-authenticated TLS. It supplies evidence for qualification and has no signer credential. |
