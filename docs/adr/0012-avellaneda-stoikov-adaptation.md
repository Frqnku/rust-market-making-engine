# ADR 0012 — Avellaneda–Stoikov rolling-horizon adaptation for a perpetual

**Status** Accepted with Lot 05 (2026-12-03) under the technical delegation of the owner; awaiting human approval of the lot. Implemented in [Lot 05](../deliveries/05-pricing-market-making.md) (`mm_engine::pricing::strategy::AvellanedaStoikov`). Derivation: [specification](../specs/05-pricing-market-making.md), section 9.

## Context

Avellaneda and Stoikov (2008, "High-frequency trading in a limit order book", Quantitative Finance 8(3)) derive quotes for a dealer with exponential (CARA) utility of terminal wealth at a finite horizon `T`, a mid price following arithmetic Brownian motion with absolute variance rate `σ²`, and Poisson order arrivals at intensity `λ(δ) = A·e^(−κδ)` for a quote at distance `δ`, each fill trading one unit. The classical approximation gives

```text
reservation price r = s − q·γ·σ²·(T − t)
optimal spread δᵃ + δᵇ = γ·σ²·(T − t) + (2/γ)·ln(1 + γ/κ)
```

A perpetual future has no terminal date, the model trades unit sizes, and `σ²` is an absolute (price) variance rate, whereas the estimator measures return variance.

## Decision

1. **Explicit quote size.** With fills of `Q` base units, the indifference prices and the first-order condition give
   `r = s − q·γ·σ²·τ` and, per side, `half-spread = γ·σ²·τ·Q/2 + ln(1 + γQ/κ)/(γQ)` (derivation in the specification). With `Q = 1` this is the classical formula. Units: `s` quote/base, `q` and `Q` base, `γ` per quote unit, `κ` per (quote/base), `σ²` (quote/base)² per second, `τ` seconds; `γQ/κ` is dimensionless and every term is a price. The unit-size formula applied to a 0.001 BTC quote would mis-scale the spread term by a factor of up to 1,000 (`ln(1 + γ/κ)/γ` against `ln(1 + γQ/κ)/(γQ)`).
2. **Variance consistency.** `σ² = σ²_return × s²`, with `σ²_return` the estimator's return variance per second and `s` the fair value in quote units. Return variance is never substituted directly.
3. **Rolling horizon (MVP).** `τ` is a configured constant risk horizon (`AsHorizon::Rolling`, 1 s to 1 day): at every decision the dealer is assumed to hold inventory for another `τ` seconds. This is an adaptation, labeled as such, not the original model. The original finite-horizon model is available as `AsHorizon::SessionEnd(t_end)` for comparison and qualification: `τ = max(t_end − t, 0)`, so the inventory term and the volatility term vanish at the end.
4. **Inventory.** `q` is the filled position minus a configured target. Outstanding orders are not inventory. The shift is bounded (`max_shift`, clamped and flagged); the half-spread is capped (`max_half_spread`, suppress by default). Inventory limits are Lot 06 and Lot 07.
5. **Numerical form.** `ln(1 + x)/x` with `x = γQ/κ` is evaluated as `detmath::ln_1p_over_x`, exact at `x = 0` (value 1) and free of cancellation, so the spread term tends to `1/κ` as `γ → 0`. The term is precomputed per side at activation (it depends on configuration only); measured 61 → 37 ns per decision. `γ ≤ 0`, `κ ≤ 0`, non-finite values, a zero or over-long horizon, zero bounds and an arrival term above the maximum half-spread are refused at activation.
6. **No calibration.** `γ`, `κ` and `τ` in tests, the scenario and the benchmarks are illustrative. Calibration from data (fill probabilities by distance for `κ` and `A`, risk preferences for `γ`) belongs to Lot 09 research.

## Alternatives considered

| Horizon | Behavior on a perpetual | Decision |
| --- | --- | --- |
| Explicit finite horizon (original) | Spreads and inventory aversion decay to the arrival term as `t → T`, then restart: a sawtooth unrelated to market risk. Useful as a reference. | Implemented for comparison (`SessionEnd`) |
| Fixed rolling horizon | Stationary quotes for a given inventory and volatility; `τ` is interpretable as an expected holding period; not an optimal-control solution of a perpetual problem. | **MVP** |
| Infinite-horizon / stationary solutions (Guéant, Lehalle and Fernandez-Tapia 2013, with inventory bounds; or a discounted objective) | The principled perpetual formulation; closed-form approximations require the arrival scale `A` as well as `κ`, and inventory bounds; quotes depend nonlinearly on `q`. | Deferred: needs calibrated `A`, `κ` and Lot 06 inventory bounds |

## Assumptions and limitations (the model's optimality does not extend beyond them)

- Arrival intensity: exponential in distance, independent of time, volatility, imbalance and queue position; one size; no partial fills.
- Adverse selection: absent from the model (fills are independent of future price moves); toxic flow makes the optimal spread wider than the model's.
- Queue priority and discrete prices: the model's continuous distances are rounded to venue ticks (whole dollars for BTC above 10,000 USD), which can dominate the arrival term; queue position is not modeled (L2 data has none).
- Market impact and latency: none; quotes are assumed to rest instantly at the computed distance.
- Fees and funding: not in the objective; the dynamic spread strategy adds an explicit fee component, the Avellaneda–Stoikov strategy does not.
- Inventory constraints: none in the classical model beyond the bounded shift here.
- Brownian mid price: no jumps, constant volatility over the horizon; the estimator's EWMA is a proxy.

## Consequences

Comparisons with the fixed and dynamic spreads on identical observations are available offline (scenario, tests). Any claim about performance requires backtesting with an explicit fill model (Lot 09).
