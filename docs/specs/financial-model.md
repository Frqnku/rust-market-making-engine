# Financial units and rounding

The initial instrument is BTC-PERP, configured as native Hyperliquid `BTC` on Testnet. Base unit is BTC for that catalog entry. Resolve asset identity and lot precision from `meta` on the same environment. Record the resolved metadata with captures. Monetary fields carry a quote or settlement currency in the ledger context. Verify the venue quote and settlement mapping before booking cash flows. [Hyperliquid perpetual metadata](https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/info-endpoint/perpetuals)

| Type | Representation | Status |
| --- | --- | --- |
| `Price` | Positive `u64` of `10^-6` quote units per base unit | Implemented |
| `Quantity` | `u64` of `10^-6` base units, zero representable | Implemented |
| `InstrumentId` | Nonzero `u32`, stable internal catalog key | Implemented |
| Timestamps | `UnixMillis(u64)` for source metadata and `MonotonicNanos(u64)` per session | Implemented |
| `MidPrice` | `u128` numerator over an implicit 2: `bid_atoms + ask_atoms`. Never rounded into a `Price`. | Implemented in Lot 03 |
| `Spread` | Positive `u64` price atoms, `ask − bid`; exists only for an uncrossed, unlocked top | Implemented in Lot 03 |
| `CumulativeQuantity` | `u128` quantity atoms, sum of up to 64 levels (cannot overflow) | Implemented in Lot 03 |
| `Imbalance` | Exact unreduced ratio `(bid − ask) / (bid + ask)`: `i128` numerator, positive `u128` denominator; zero liquidity is an error, not a value | Implemented in Lot 03 |
| `Notional` | Nonnegative checked `i128` of `10^-12` quote units (price atom × quantity atom); also the aggregate entry cost | Implemented in Lot 04 |
| `SignedQuantity` (position) | Signed `i128` of `10^-6` base units, positive long and negative short | Implemented in Lot 04 |
| `Pnl` | Signed `i128` of `10^-12` quote units: realized, unrealized and net | Implemented in Lot 04 |
| `Fee` | Signed `i128` of `10^-12` settlement units, positive expense and negative rebate | Implemented in Lot 04 |
| `Funding` | Signed `i128` of `10^-12` settlement units, positive received and negative paid | Implemented in Lot 04 |
| `ValuationPrice` | `u128` numerator over an implicit 2: a `MidPrice` (half atom kept) or a mark price doubled | Implemented in Lot 04 |
| `CurrencyId` | Nonzero `u32` catalog code; amounts of different currencies are never combined | Implemented in Lot 04 |
| `FairValue` | Exact `whole + numerator / denominator` price atoms, denominator ≤ 2⁶⁵ (midpoint or best-level microprice); never rounded until a quote price is formed | Implemented in Lot 05 |
| `PartsPerMillion` | Nonnegative `u32` relative rate in 10⁻⁶ (1 bp = 100 ppm): relative half-spreads, buffers, fractions | Implemented in Lot 05 |
| `FeeRate` | Signed `i32` parts per million of notional, positive cost, negative rebate; a configuration input | Implemented in Lot 05 |
| `InstrumentConstraints` | Venue-independent price rules (decimals, significant digits, integer exception), quantity step and minimum, optional minimum notional | Implemented in Lot 05 |
| `Balance` | Signed `i128` of `10^-12` settlement-currency units. Reconcile collateral separately from PnL. | Proposed; account balances are outside Lot 04 |
| `FundingRate` | Signed fixed-point ratio, candidate `i64` of `10^-9` per funding interval. Verify precision against venue data before freezing. | Proposed for Lot 08 (Lot 04 books venue-reported funding amounts, no rate) |
| `Percentage` | Signed fixed-point ratio, candidate `i64` of `10^-9` with semantic bounds per use. 1% is 0.01. | Proposed for risk; pricing uses `PartsPerMillion` and `FeeRate` (Lot 05) |
| Order and event IDs | Distinct `ClientOrderId(u128)` (session in the high 64 bits, counter in the low 64 bits, Hyperliquid `cloid` compatible), `ExchangeOrderId(u64)`, `ExecutionId(u128)`, `FundingId(u64)`, `SessionId(NonZeroU64)`, each unique in a documented scope ([specification](04-order-position-management.md#4-identifiers)) | Implemented in Lot 04 |

Internal price and size units cover perpetual wire scale up to six decimal places and support integer prices beyond five significant figures. An exchange-valid price depends on its magnitude and catalog precision. For perpetual limits, Hyperliquid documents up to five significant digits for fractional prices and at most `6 - szDecimals` fractional digits. Integer prices are allowed regardless of significant digits. Quantity uses `szDecimals`. Canonical encoding removes insignificant trailing zeroes. The adapter enforces venue constraints; business types guarantee units and basic positivity. [Hyperliquid tick and lot size](https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/tick-and-lot-size)

## Arithmetic and rounding policy

- Parse venue decimal strings with checked digit accumulation and scaling. Permit trailing zeroes after the internal scale. Reject excess significant fractional digits, illegal signs on positive fields and values that overflow. Zero quantity is valid for a remainder. Snapshots, fills and order placement require strictly positive quantity.
- Multiply price atoms by size atoms in `u128`. The exact product is in `10^-12` quote units. Check conversion to the signed ledger range and configure realistic per-instrument position and order bounds. Use checked accumulation, division and time/sequence arithmetic. On overflow leave prior state intact, surface a typed error and block the affected quoting or accounting path.
- Use weighted average cost for a single net position (implemented in Lot 04, [formulas](04-order-position-management.md#7-accounting)). Add exact open-fill cost to the aggregate entry cost. On a partial close allocate the cost pro rata with a 256-bit intermediate, round the nonnegative allocation down to 10^-12, and retain the remainder in the open cost. A final close consumes the remaining cost. If a fill flips the side, close the old position first and price the residual opening size at the fill price. Realized PnL is close notional minus allocated cost for a long, with the signs reversed for a short. Unrealized PnL values the open position at an exact mid or mark price against the remaining cost with the same conventions, rounded toward negative infinity; a missing or stale valuation yields no PnL.
- Derive average entry and UI formatting from cost basis. Keep midpoint exact as the sum of best bid and ask atoms over two when a half atom matters. Quote placement rounds bid down and ask up to venue-admissible prices using each result's magnitude and metadata. Round order size down to the lot step and discard zero results. Risk uses the rounded executable order and conservative upper bounds for exposure.
- Book venue-reported fees and funding separately from realized trading PnL. Normalize fee costs as deductions and funding cash flows as signed balance changes. Reconcile in the correct settlement currency. Any estimated rate multiplication uses checked arithmetic with a named rounding policy, recorded in simulator configuration. Final balance uses booked amounts and a deterministic order of operations.
- Floating point is suitable for bounded estimates such as volatility. Check finiteness and bounds before converting an actionable result. Use fixed-point and explicit tie rules for replay-visible financial results. Since Lot 05 floating point is confined to `mm_engine::pricing`, uses deterministic `exp` and `ln_1p` built from IEEE 754 basic operations, and converts to atoms by checked rounding away from the fair value; decisions are bit-identical on Windows and Linux ([ADR 0011](../adr/0011-pricing-numerical-policy.md)).

Small newtypes prevent unit confusion and support predictable storage. A decimal library can reduce bespoke rounding at the cost of a new dependency and a review of scale and overflow semantics. Binary floating point is convenient for model estimates. Its rounding, exceptional values, and order-dependent arithmetic require controls before using it as ledger input. See [ADR 0002](../adr/0002-units-and-time.md) and [financial invariants](../testing.md).
