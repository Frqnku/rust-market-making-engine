# Pricing and Market Making specification (Lot 05)

**Status** Implemented in [Lot 05](../deliveries/05-pricing-market-making.md). Decisions: [ADR 0010](../adr/0010-pricing-pipeline-and-quote-intentions.md) (pipeline, intentions, repricing), [ADR 0011](../adr/0011-pricing-numerical-policy.md) (numerical policy), [ADR 0012](../adr/0012-avellaneda-stoikov-adaptation.md) (Avellaneda–Stoikov). Units: [financial model](financial-model.md).

## 1. Scope and ownership

The engine writer owns one `PricingEngine` per instrument next to the `OrderBook` (Lot 03) and the `TradingState` (Lot 04). Pricing produces quote intentions and repricing recommendations. It never registers, signs, sends, amends or cancels an order, never allocates a request identifier and never changes the trading state: it reads the book through `quotable_view` and the trading state by shared reference.

Out of scope: inventory optimization and limits (Lot 06), risk approval (Lot 07), execution and post-only enforcement (Lot 08), backtesting and calibration (Lot 09).

Code: `mm-domain` (`fair_value.rs`: `FairValue`, `PartsPerMillion`, `FeeRate`, `RelativeSpread`; `constraints.rs`: `InstrumentConstraints`, `PriceRules`, `QuantityRules`, `Rounding`), `mm-engine` (`pricing.rs` and `pricing/`: `features`, `volatility`, `detmath`, `strategy`, `quote`, `repricing`), `mm-hyperliquid` (`constraints.rs`), `mm-app` (`pricing_scenario.rs`, `--pricing-scenario`).

## 2. Units

| Quantity | Representation | Unit |
| --- | --- | --- |
| Price, spread, half-spread, shift | `u64` / `i128` atoms | 10⁻⁶ quote per base |
| Fair value | `whole + n/d` atoms, `d ≤ 2⁶⁵` | 10⁻⁶ quote per base, exact |
| Quantity, position, deviation | `u64` / `i128` atoms | 10⁻⁶ base |
| Relative rate, fee rate | `u32` / `i32` parts per million | 10⁻⁶ (1 bp = 100 ppm) |
| Notional | `i128` atoms | 10⁻¹² quote |
| Time | `MonotonicNanos` | ns, session timeline |
| Return variance rate | `f64` | per second (dimensionless return² / s) |
| Price variance rate | `f64` | (quote/base)² per second |
| γ, κ | `f64` | per quote unit; per (quote/base) |

## 3. Pipeline and API

The standalone Lot 05 path retains the formulas and repricing behavior below. Lot 06 adds a composition that reads an independent inventory policy, prices the final normalized quantity, and selects sequential cancellation and replacement when an atomic amendment is unavailable. Static inventory policy retains native skew. Adaptive policy supplies the sole reservation shift. [Inventory specification](06-inventory-management.md)

```text
observe(book, gate, now)         → volatility observation (a quotable snapshot)
quote(book, gate, &trading, now) → PricingDecision { book state, features, fair value, volatility,
                                     inventory, strategic quote, raw prices, QuoteSet }
reprice(&decision, &trading)     → RepricingPlan { bid, ask }
evaluate(book, gate, &trading, now) = observe + quote + reprice   (the engine path)
```

Every call is O(1) in book depth (prefix sums) and O(peak retained orders) in repricing, and allocation-free after `PricingEngine::new`. `PricingEngine::new(PricingConfig)` validates every part (section 13) and precomputes the coefficients; its only allocation renders the configuration digest.

## 4. Market features

`MarketFeatures::extract(&QuotableView, &FeatureConfig, now)`; a `QuotableView` exists only for the current generation, a fresh book, a non-faulted generation and two non-empty sides.

| Feature | Definition | Source |
| --- | --- | --- |
| Best bid, best ask | first level of each side (price, quantity, order count) | Lot 03 |
| Midpoint | `(bid + ask) / 2`, exact (`MidPrice`, half atom kept) | Lot 03 |
| Absolute spread | `ask − bid > 0` atoms | Lot 03 |
| Relative spread | `2·spread / (bid + ask)`, exact ratio; `ppm_floor`, `ppm_ceil` | new |
| Best-level quantities | from the best levels | Lot 03 |
| Depth quantities | sum of the first `depth_levels` levels (prefix sums) and the number of levels actually summed; never padded with zeros | Lot 03 |
| Imbalance | `(bid − ask)/(bid + ask)` at the top and over `depth_levels`, exact | Lot 03 |
| Microprice | section 5 | new |
| Book age | `now − received_at`; `now` before receipt is a clock fault | Lot 03 |
| Generation, sequence, receipt and venue times | from the view | Lot 03 |

The quoting freshness `max_book_age` (at most the book's own limit) refuses older books with `BookTooOld`. L2 snapshots carry no order-level queue information and none is claimed.

## 5. Fair value and microprice

`FairValueSource::Midpoint` or `Microprice`.

```text
microprice = (ask × bid_qty + bid × ask_qty) / (bid_qty + ask_qty)
           = bid + spread × bid_qty / (bid_qty + ask_qty)          (computed form)
```

The computed form needs only `spread × bid_qty < 2¹²⁸` and `bid_qty + ask_qty < 2⁶⁵`; the result is stored as `whole + n/d` with `d = bid_qty + ask_qty`, never rounded. Properties (tested, extreme quantities included): equal quantities give the midpoint; a heavier bid moves it toward the ask; a heavier ask toward the bid; it lies strictly between bid and ask; swapping the quantities mirrors it around the midpoint. A one-sided, locked, crossed or empty top has no microprice. No predictive power is claimed: it is a fair value choice to be qualified empirically (Lot 09). A multi-level weighted fair value is not implemented: its weights would be an uncalibrated model choice and deeper levels of the 20-level L2 feed are less informative and more often stale.

## 6. Volatility estimator

**Return.** `rᵢ = ln(Pᵢ/Pᵢ₋₁)` of the exact midpoint of consecutive accepted observations of one generation, computed as `ln_1p((Pᵢ − Pᵢ₋₁)/Pᵢ₋₁)`.

**Variance rate.**

```text
Sₙ = e^(−Δtₙ/τ)·Sₙ₋₁ + rₙ²      Tₙ = e^(−Δtₙ/τ)·Tₙ₋₁ + Δtₙ      σ² = Sₙ / Tₙ
```

`Δt` in seconds of monotonic receipt time, `τ = half_life / ln 2` (decay rate precomputed). Equivalently `σ² = Σ wᵢ rᵢ² / Σ wᵢ Δtᵢ` with `wᵢ = e^(−(tₙ − tᵢ)/τ)`: an exponentially weighted realized variance per unit time. For a Brownian log price `E[rᵢ²] = σ²Δtᵢ`, so the ratio is consistent for irregular spacing, and each return weighs in proportion to the time it covers (a short interval with a large move cannot dominate, unlike `r²/Δt`). A common decay cancels in the ratio, so the estimate does not decay between observations; staleness is a separate state. Volatility `σ = √σ²` per √s; over `h` seconds `σ√h`. Initialization: `S = T = 0`; the first observation is an anchor.

**Readiness.** `Unavailable(NoObservation | ClockFault)`, `Warming { samples, elapsed }` (fewer than `min_samples` returns or less than `min_elapsed` observed time since the last reset), `Stale { age }` (`now − last observation ≥ max_staleness`), `Ready(estimate)`. Missing data is never zero volatility; constant prices once warm are a genuine zero estimate.

| Input | Behavior |
| --- | --- |
| Same sequence again | `Duplicate`, nothing changes |
| Older sequence, earlier time, older generation | `Refused`, nothing changes |
| Newer sequence at the anchor's receipt time | `Coalesced`: anchor price and time kept, the move is measured at the next observation |
| Unchanged price | a zero return (information) |
| Newer generation (reconnection) | reset: prices across a reconnection are not contiguous |
| Interval ≥ `max_gap` | reset: a return over an unobserved period of unknown content |
| `|r| > max_abs_return` or a non-finite value | reset |

Reset (rather than keeping decayed sums) is deterministic and conservative: the estimate becomes `Warming` until `min_samples` returns covering `min_elapsed` accumulate again, and strategies that need volatility quote nothing (or use an explicit fallback). The Hyperliquid standard L2 stream was observed at about one snapshot per 5 s on Testnet (Lot 02) and faster at other times; no cadence is assumed: `max_gap` and `max_staleness` are configuration, the illustrative values are 30 s and 15 s with a 60 s half-life, 5 samples and 5 s of warm-up.

## 7. Fixed spread and inventory skew

```text
bid = fair − shift − h        ask = fair − shift + h
h   = SpreadDistance::Atoms(a)  → a atoms
      SpreadDistance::Relative(p) → ⌈fair × p / 10⁶⌉ atoms           (a half-spread)
shift = clamp(sensitivity × (position − target) / 10⁶, ±max_shift)    (InventorySkewConfig, optional)
```

`sensitivity` is in price atoms per base unit of inventory deviation, `max_shift` in price atoms; positive deviation (long) shifts both quotes down. The full spread is `2h`. Exact integer arithmetic; the shift is bracketed by its floor and ceiling and the bid uses the ceiling, the ask the floor. A zero or ≥ 100 % half-spread is refused at activation. Quote size: `QuoteQuantityConfig` per side, normalized down to the lot at activation (refused if below the minimum).

**Inventory representations.** Filled position (drives every strategy), target inventory (configured), outstanding exposure (`Exposure`: reservations of pending, open, uncertain orders and unapplied executions), worst-case positions (`minimum_position`, `maximum_position`). Outstanding orders are never treated as inventory; worst cases are diagnostics for Lot 06 and Lot 07.

## 8. Dynamic spread

```text
fee        = ⌈fair × max(maker, 0)⌉              maker fee per side (a rebate never tightens)
adverse    = adverse_selection at fair          (absolute or relative buffer)
volatility = ⌈m × σ × √h × fair⌉                 m multiplier, σ per √s, h seconds (horizon)
model      = fee + adverse + volatility         distinct costs: additive
market     = ⌈f × spread / 2⌉                    f fraction (ppm) of the observed half-spread
half       = max(minimum, model, market)
half > maximum → Suppress (default) | Clamp
```

The observed spread already embeds the market's compensation for volatility and adverse selection, so it is a floor (`max`), never an addend (no double counting). Inventory shifts the center (optional skew), not the width. Fees are configuration (`FeeAssumptions { maker, taker }`, ±10 % bound, taker ≥ maker); the taker rate is recorded for exits (Lot 06). Missing volatility: `VolatilityFallback::NoQuote` (default) or an explicit positive `VarianceRate`; never zero. A fee-covering spread does not guarantee profitability.

The configured minimum half-spread is exact. Mixed absolute and relative bounds are checked at the current fair value. When the resolved maximum is below the minimum, both cap policies suppress. Otherwise `Clamp` can narrow the model or market component down to the allowed maximum.

## 9. Avellaneda–Stoikov (ADR 0012)

**Derivation with an explicit quote size.** Value function of the CARA dealer (classical approximation): `v(x, s, q, t) = −exp(−γx)·exp(−γqs)·exp(γ²q²σ²τ/2)`, `τ = T − t`. The ask indifference price `rᵃ` for selling `Q` solves `v(x + Q·rᵃ, s, q − Q) = v(x, s, q)`:

```text
−γ(x + Q·rᵃ) − γ(q − Q)s + γ²(q − Q)²σ²τ/2 = −γx − γqs + γ²q²σ²τ/2
⇒ Q·rᵃ = Q·s + γσ²τ(Q² − 2qQ)/2
⇒ rᵃ = s − qγσ²τ + γσ²τQ/2,   and symmetrically   rᵇ = s − qγσ²τ − γσ²τQ/2
reservation r = (rᵃ + rᵇ)/2 = s − qγσ²τ
```

With `λ(δ) = A·e^(−κδ)` the optimal distance from the indifference price maximizes `λ(δ)(1 − e^(−γQ(δ − δᵣ)))`; the first-order condition `κ(1 − e^(−γQx)) = γQ·e^(−γQx)` gives `x = ln(1 + γQ/κ)/(γQ)`. Hence, per side,

```text
reservation = s − q·γ·σ²·τ
half-spread = γ·σ²·τ·Q/2 + ln(1 + γQ/κ)/(γQ)
```

which is the classical `γσ²τ/2 + ln(1 + γ/κ)/γ` for `Q = 1`. `σ² = σ²_return × s²` (section 6, `s` in quote units). `q` = filled position − target (base units). The shift is converted to atoms (`q_atoms × γσ²τ`), bounded by `max_shift`; the half-spread (atoms) is rounded up and capped by `max_half_spread` (suppress by default).

**Horizon.** `Rolling(τ)`: constant `τ` (adaptation, MVP). `SessionEnd(t_end)`: `τ = max(t_end − now, 0)` (original model). **Limit γ → 0**: `ln(1 + x)/x → 1`, evaluated with `ln_1p_over_x` (exact at 0), so the half-spread tends to `1/κ`. **Validation**: γ, κ finite and positive; rolling τ in (0, 1 day]; positive bounds; quote sizes positive; the precomputed arrival term finite, positive and not above the maximum half-spread. **Assumptions and limitations**: ADR 0012.

## 10. Quote generation, normalization and passive policy

**Raw prices** (atoms, checked `i128`): `bid = ⌊fair⌋ − ⌈shift⌉ − h_bid`, `ask = ⌈fair⌉ − ⌊shift⌋ + h_ask`. A raw price that is not a positive `u64` suppresses its side (`PriceOutOfRange`).

**Instrument constraints** (`InstrumentConstraints`): `PriceRules { max_decimals ≤ 6, max_significant_digits, integer_exempt }`, `QuantityRules { step (power of ten ≤ 1 unit), minimum }`, optional `min_notional`. In the decimal band `[10^(L−1), 10^L)` atoms the valid prices are exactly the multiples of `step(L) = 10^max(dec, sig')`, with `dec = 6 − max_decimals` and `sig' = L − max_significant_digits` (capped at 6 under the integer exception). Normalization: bid `⌊p / step⌋·step` (refused if zero), ask `⌈p / step⌉·step` (the result may be the next band's power of ten, re-normalized there); the result is checked against the direct definition (`is_valid`). Hyperliquid perpetuals (documentation "Tick and lot size", read 2026-12-03): 5 significant figures, `6 − szDecimals` decimals, integers exempt, sizes to `szDecimals`; no documented general minimum order value, so `min_notional` is configuration (`None` by default). BTC (`szDecimals = 5`): 0.1 below 10,000 USD, 1 USD from 10,000 USD, 1 USD above 100,000 USD (integer exception).

*Independence of the oracle*: the largest valid price `v ≤ p` equals `max{⌊p⌋ₑ : valid}` over powers of ten `10^e`: with `t` the trailing zeros of `v`, `⌊p⌋ₜ ≥ v` satisfies the decimal rule, has the same length as `v` (otherwise `10^len(v) ≤ p` would be a larger valid price) and therefore at most as many significant digits; symmetrically for the smallest valid `v ≥ p`. `tools/pricing_oracle.py` implements this search with a string-based validity test.

**Sizes**: rounded down to the step (never up), refused below the minimum; `price × size ≥ min_notional` (exact `u128`) or `BelowMinimumNotional`.

**Passive checks**: after normalization a bid must be below the best ask and an ask above the best bid; otherwise `CrossingPolicy` (`Suppress` default, `RepriceToPassive`, `RejectResult`; ADR 0010). Both sides together must satisfy `bid < ask`, else both are suppressed (`InternallyCrossed`; unreachable with positive half-spreads, checked regardless). Local passivity is evaluated against the observed book only; a quote can still cross on arrival: Lot 08 must send post-only (Hyperliquid ALO) orders.

**Suppression reasons**: `BookNotQuotable(reason)`, `BookTooOld`, `ClockFault`, `InvalidFeatures`, `InstrumentMismatch`, `VolatilityUnavailable`, `SpreadAboveMaximum`, `NumericalFailure`, `ArithmeticOverflow`, `PriceOutOfRange`, `PriceNotRepresentable`, `WouldCross`, `ResultRejected`, `InternallyCrossed`, `QuantityBelowMinimum`, `BelowMinimumNotional`.

## 11. Repricing policy

Configuration: `risk_tolerance` and `opportunity_tolerance` (price atoms, opportunity ≥ risk), `quantity_tolerance`, `min_interval`, `max_order_age` (> `min_interval`), `replace_mode` (`CancelReplace` default, `Amend`). The policy remembers, per side, when it first saw the managed order's current parameters.

| Situation (per side, in order) | Recommendation | Throttled |
| --- | --- | --- |
| Several candidates (live, no cancellation outstanding) | `Cancel { oldest, ExcessOrder }` | no |
| No candidate, a cancellation outstanding | `Wait { CancellationPending }` | — |
| No candidate, no desired quote | `Suppress { reason }` | — |
| No candidate, desired quote | `Place` (or `Withheld`) | — |
| Candidate, no valid desired quote (stale, revoked, invalid, suppressed) | `Cancel { QuoteSuppressed(reason) }`, any lifecycle | no |
| Unknown placement or uncertain amendment | `Wait { UncertainOutcome }` | — |
| Amendment outstanding | `Wait { AmendmentPending }` | — |
| Not acknowledged | `Wait { NotAcknowledged }` | — |
| Marketable against the current book | `Cancel { Marketable }` | no |
| Parameters older than `max_order_age` | replace (`TooOld`) | no |
| More aggressive than desired by > risk tolerance; resting size above desired by > quantity tolerance | replace (`TooAggressive`, `ExcessSize`) | no |
| Less aggressive by > opportunity tolerance; size below desired by > tolerance | replace (`TooPassive`, `InsufficientSize`) | `min_interval` |
| Otherwise | `Keep { WithinTolerance }` | — |

Replace = `Amend` (only in `Amend` mode and when Lot 04 would accept it: acknowledged, no request outstanding, new total quantity `= executed + desired` above the executed quantity) or `CancelReplace`. While `authorization()` denies exposure-increasing actions, `Place`, `Amend` and `CancelReplace` become `Withheld { denied }`, and a risk-driven replacement becomes `Cancel { ReplacementWithheld }`. Amendments are not assumed to keep queue priority.

**Rate limits.** At most one action per side per evaluation; opportunity replacements are throttled per order; cancellations are never throttled. The execution adapter (Lot 08) must apply the venue's request limits with a reserved lane for cancellations (ARCHITECTURE: execution egress) and may coalesce successive recommendations for one side (only the latest matters).

## 12. Freshness and invalidation

| Condition | Quote | Existing orders |
| --- | --- | --- |
| No snapshot, revoked or latched gate, generation not current or faulted, stale, empty, one-sided | none (`BookNotQuotable(reason)`) | cancel |
| Older than the quoting freshness | none (`BookTooOld`) | cancel |
| Clock before receipt | none (`ClockFault`) | cancel |
| Volatility unavailable (warming, stale, reset) for a volatility strategy without fallback | none | cancel |
| Invalid configuration | the engine is not created | — |
| Unrepresentable value | the side is suppressed | cancel on that side |

A previous quote is never reused. Each decision recomputes from the current view. The Lot 06 composition checks strict remaining quantity and any exact dynamic half-spread floor independently of repricing tolerance. It checks marketability against both the confirmed and pending amendment prices before waiting. [Inventory repricing and reservations](06-inventory-management.md#repricing-and-reservations)

Intentions carry generation, sequence, receipt time, creation time and `valid_until` for Lot 07 and Lot 08 to recheck. Pricing never reopens a Lot 04 block.

## 13. Configuration

| Part | Validation (at activation) |
| --- | --- |
| `FeatureConfig` | 1 ≤ depth ≤ 64; positive quoting freshness |
| `FairValueSource` | — |
| `VolatilityConfig` | positive half-life, gap, staleness (each ≤ 2⁶⁴ ns); ≥ 1 sample; positive finite return bound |
| `StrategyConfig` | section 7, 8, 9 rules; skew sensitivity and bound positive |
| `QuoteQuantityConfig` | both sizes normalize to at least the minimum lot |
| `InstrumentConstraints` | same instrument as the configuration; rules checked by their constructors |
| `CrossingPolicy`, `quote_validity` | validity positive |
| `RepricingConfig` | opportunity ≥ risk tolerance; `max_order_age > min_interval` |

`PricingConfig` is `Copy`; its `Debug` rendering is canonical and its FNV-1a digest is in every intention (offline replay identifies the snapshot). Illustrative configurations (tests, scenario, benchmarks) are not calibrated trading parameters.

## 14. Determinism

ADR 0011. Same inputs, same binary: identical decisions. Across Windows (MSVC) and Linux (glibc): identical decisions and floating-point diagnostics (pinned digest `5ea7b7a7e1764358` in `pricing_integration.rs`, fixture `pricing-vectors.txt`, scenario golden output).

## 15. Requirements on later lots

Lot 07 accepts the recommendation's market identity and deadline as additional restrictions. It recomputes passivity, spread, price deviation, financial limits and exposure from the current book and trading state. A recommendation carries no execution authority. [Risk management specification](07-risk-management.md)

- **Lot 06**: inventory limits and bounds of the skew and of the Avellaneda–Stoikov shift; size adjustment with inventory; use worst-case positions from `InventorySnapshot.exposure`.
- **Lot 07**: convert recommendations into inputs only after risk approval and `authorization()`; recheck the intention's generation, freshness and `valid_until`; never treat an intention as a permit.
- **Lot 08**: post-only (ALO) orders; venue rate limits with a cancellation lane; the generation check at send time; confirm amendment semantics and queue priority before using `ReplaceMode::Amend`.
- **Lot 09**: calibration of γ, κ (and `A` for stationary models), volatility parameters and fee assumptions; empirical qualification of the microprice; fill models for strategy comparison.
