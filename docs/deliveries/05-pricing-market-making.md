# Lot 05 delivery — Pricing and Market Making Engine

**Verdict** GO for human approval of Lot 05 as an offline pricing and quote-intention subsystem. NO-GO for any execution: quote intentions and repricing recommendations authorize nothing, venue-connected execution stays refused by Lot 04 (`authorization()`), and no parameter in the repository is calibrated. Lot 06 has not started. Lot 04 guarantees are preserved; its only change is a bounded order iteration (section 2, decision 8), measured and regression-tested.

## 1. Executive summary

| Item | Result |
| --- | --- |
| Scope | Market features, exact fair value (midpoint, best-level microprice), time-normalized EWMA volatility with readiness and discontinuity resets, fixed spread with bounded inventory skew, dynamic spread, Avellaneda–Stoikov with an explicit quote size (rolling-horizon adaptation, original finite horizon available), venue-independent instrument constraints with directional normalization and the Hyperliquid perpetual mapping, passive policy, typed quote intentions with provenance, repricing recommendations, deterministic `f64` kernel, offline `--pricing-scenario`, benchmarks |
| Safety | Pricing reads the book only through `quotable_view` and the trading state by shared reference; invalid, stale, revoked, one-sided or empty books yield no quote and a cancellation recommendation; uncertain, pending and unacknowledged orders wait; exposure-increasing recommendations are withheld while `authorization()` denies them; nothing converts an intention into an order |
| Numerics | Exact integer layer for every price, size and comparison; `f64` only inside `mm_engine::pricing`, with deterministic `exp`/`ln_1p`; checked, widening conversion; no NaN or infinity can reach an intention |
| Determinism | Pinned digest of 7,200 decisions (all floating-point diagnostics included) `5ea7b7a7e1764358` and 14,560 pinned vectors: identical on Windows (MSVC) and Linux (glibc) |
| Independent oracle | `tools/pricing_oracle.py` (50-digit decimal, exact rationals): EQUAL, 14,560 vectors, 0 mismatches; worst 0.99 ulp (`exp`), 2.59 ulp (`ln_1p`), 7.5·10⁻¹⁶ (volatility), 4.9·10⁻¹⁶ (Avellaneda–Stoikov) relative |
| Tests | 487 passed, 0 failed, 1 ignored on both platforms (Lot 04-R3: 414); mutation campaign 31 of 31 mutants detected (plus one equivalent control) |
| Allocations | 0 blocks, 0 bytes over 48,000 steady-state decisions (4 strategies × 5/20/64 levels, with live orders, amendments, cancellations and fills); activation 8 blocks, 3,315 bytes once; persistent state 976 bytes inline, no heap |
| Performance (WSL, median of 5 processes) | Complete pipeline 205–266 ns per decision at 5, 20 and 64 levels (3.8–4.9 M decisions/s); features 38–42 ns, volatility update 52 ns, fixed spread 11 ns, dynamic 55 ns, Avellaneda–Stoikov 47 ns (62 ns without precomputation), normalization 11 ns, quote generation 34 ns, repricing 34 ns |
| Unchanged | No dependency (`Cargo.lock` `262875ce…ab87`), no `unsafe`, capture format and golden capture unchanged, market data code untouched, `mm-engine` → `mm-domain` only |

## 2. Architectural decisions

ADRs: [0010](../adr/0010-pricing-pipeline-and-quote-intentions.md) (pipeline, intentions, repricing, bounded iteration), [0011](../adr/0011-pricing-numerical-policy.md) (numerical policy), [0012](../adr/0012-avellaneda-stoikov-adaptation.md) (Avellaneda–Stoikov). Specification: [05-pricing-market-making](../specs/05-pricing-market-making.md).

| # | Decision | Why | Risk / trade-off |
| --- | --- | --- | --- |
| 1 | Exact rules in `mm-domain` (`FairValue`, `PartsPerMillion`, `FeeRate`, `RelativeSpread`, `InstrumentConstraints`); stateful and model code in one engine module `mm_engine::pricing`; Hyperliquid rules in `mm-hyperliquid::constraints` | Dependency direction toward the domain; no crate proliferation; the domain stays free of floating point and venues | Engine module grows (about 2,000 lines with tests in separate files) |
| 2 | Closed enum `Strategy` over `PricingModel` implementations | Fixed-size `Copy` state, exhaustive matching; enum, trait object and generic calls measured equal within variation | Adding a strategy edits the enum |
| 3 | Pricing takes `&TradingState`, outputs `QuoteSet` and `RepricingPlan` only | Read-only by type; Lot 07 owns approval | Lot 07 must translate recommendations |
| 4 | `f64` confined to pricing; deterministic `exp`/`ln_1p` from IEEE 754 basic operations | Rust documents standard transcendental functions as platform-dependent; measured differences of 1–3 ulp on 10–47 % of arguments; bit-identical results across platforms | 70 lines of kernel code, independently qualified |
| 5 | Exact `FairValue` with conservative rounding at the quote boundary (`⌊fair⌋ − ⌈shift⌉ − h`, `⌈fair⌉ − ⌊shift⌋ + h`) | No premature rounding; every rounding widens | Up to one atom (10⁻⁶ USD) wider per term, far below a tick |
| 6 | Volatility: EWMA of squared log returns divided by EWMA of elapsed time; reset on generation change, gaps and implausible returns | Consistent for irregular L2 snapshots; deterministic and conservative after discontinuities | Warm-up after each reset (no quote for volatility strategies) |
| 7 | Avellaneda–Stoikov with explicit quote size `Q` and `σ² = σ²_return·s²`; rolling horizon as MVP | Dimensional consistency (the unit-size formula mis-scales a 0.001 BTC quote's arrival term by up to 1,000×); perpetuals have no terminal date | An adaptation, labeled; stationary solutions need calibrated `A`, `κ` |
| 8 | `OrderManager::orders()` stops at one past the highest slot ever occupied (Lot 04 change) | Repricing walked 4,096 slots twice: 2,706 ns → 28.5 ns; pipeline about 3 µs → about 0.2 µs (Windows smoke); identical results | One `u32` in `OrderManager`; monotonic; `PartialEq` includes it (replay reproduces it) |
| 9 | Default crossing policy `Suppress`; default replacement cancel-and-replace; minimum notional a configuration input | Safest defaults; amendment semantics and queue priority unconfirmed; the venue documents no general minimum order value | Fewer quotes when the model is beyond the touch |
| 10 | Dynamic spread: market spread as a floor (`max`), fee + adverse + volatility additive; rebates never tighten | No double counting of the risk the market spread already prices | Conservative width |
| 11 | Repricing hysteresis as an asymmetric band (risk tolerance ≤ opportunity tolerance) and a minimum interval for opportunity-driven changes only | Never delays a risk-reducing change; limits churn | Passive orders may lag by the opportunity tolerance |

## 3. Pricing pipeline

```text
Market data → OrderBook (Lot 03) ──quotable_view(gate, now)──┐
     │ accepted snapshot                                      ▼
     └─▶ PricingEngine::observe ─▶ VolatilityEstimator   MarketFeatures (exact, O(1))
                                         │ state(now)          │ fair_value(source)
TradingState (Lot 04, &) ─▶ InventorySnapshot (position, exposure)
                                         ▼                     ▼
                         Strategy::price(StrategyInput) ─▶ StrategicQuote (shift, half-spreads, atoms)
                                         ▼ raw_prices()
              build_quotes: u64 check → normalize (bid ↓, ask ↑) → passive vs opposite best →
                            sizes, min notional → bid < ask           ─▶ QuoteSet (intents + reasons)
                                         ▼
              RepricingState::evaluate(QuoteSet, live orders, authorization(), best prices, now)
                                         ─▶ RepricingPlan { bid, ask }  (recommendations only)
```

The engine writer calls `observe` after each accepted snapshot and `evaluate` (observe, quote, reprice) when it decides; each call is synchronous, O(1) in depth, allocation-free. The market data adapter, the book, the trading state, risk (Lot 07) and execution (Lot 08) are unchanged boundaries.

## 4. Market feature definitions

Specification section 4. All exact, from the Lot 03 indicators: best levels, exact midpoint (half atom kept), absolute spread, relative spread (`2·spread/(bid + ask)`, exact ratio, floor and ceiling in ppm), best-level quantities, depth quantities over a configured number of levels with the number actually summed (never zero-padded), top and depth imbalance (exact unreduced ratios), best-level microprice, age, generation, sequence, receipt and venue times. A quoting freshness limit (`max_book_age`) applies on top of the book's own. No order-level queue information is claimed.

## 5. Numerical policy and reproducibility

ADR 0011. Two layers; the exact layer holds every executable value. The quantitative layer uses `f64` with `detmath::exp` (Cody–Waite reduction, degree-13 Taylor, exact scaling) and `detmath::ln_1p` (`2·atanh` series with range reduction and the rounding correction of `1 + x`), `sqrt` (correctly rounded) and basic operations only. Conversions to atoms are checked (finite, range, sign) and conservative; values beyond configured bounds are clamped and flagged (shift) or suppressed (spread, default).

| Guarantee | Scope | Evidence |
| --- | --- | --- |
| Replay on a qualified platform is bit-identical | same binary, inputs and configuration | integration replay (12 runs compared run-by-run), scenario run twice (`replay: IDENTICAL`) |
| Bit-identical decisions and diagnostics across platforms | IEEE 754 binary64 with correctly rounded, unfused basic operations (Rust default on x86-64 and AArch64) | digest `5ea7b7a7e1764358` and the vector fixture identical on Windows (MSVC CRT) and Linux (glibc); the standard library differs (probe below) |
| Not covered | x87 extended precision targets, other compilers, a future change of Rust float semantics | — |

**Measured platform divergence of the standard library** (`platform_math_probe`, 10⁶ arguments each in the decision domains): on identical inputs the standard library differs from the deterministic kernel on 99,850 `exp` and 466,894 `ln_1p` arguments on Windows (MSVC CRT) and on 101,576 and 407,616 on Linux (glibc), by at most 1 and 3 ulp; the standard-library digests differ (`57a0e4ced61f351e` Windows, `958103d8b2f8bec9` Linux), so the standard functions disagree **between the platforms** on thousands of arguments, while the kernel is identical on both. A one-ulp difference changes an executable price only when the model value lies within one ulp of an integer atom (probability about 10⁻¹⁰ per conversion at BTC magnitudes) — rare, but not zero, and replay must be exact: hence the kernel.

**Finding during qualification.** The first Linux run of the pinned vectors failed on one line: the fixture *generator* drew a random Avellaneda–Stoikov variance with `f64::powf`, which returned `0x3d9634b6efd2a086` on Linux and `…a085` on Windows for the same argument. The production outputs of that line were nevertheless bit-identical on both platforms. The generator now builds its inputs with exact powers of ten and the deterministic kernel (`negative_pow10`, `log_uniform`), the fixture was regenerated and verified again on both platforms and by the oracle. This is the hazard ADR 0011 addresses, observed in practice; no standard transcendental or power function remains on the decision path or in pinned test inputs.

## 6. Volatility estimator derivation

Return `rᵢ = ln(Pᵢ/Pᵢ₋₁)` of the exact midpoint; `Sₙ = e^(−Δtₙ/τ)Sₙ₋₁ + rₙ²`, `Tₙ = e^(−Δtₙ/τ)Tₙ₋₁ + Δtₙ`, `σ² = Sₙ/Tₙ` per second, `τ = half_life/ln 2`. Equivalent to `Σwᵢrᵢ²/ΣwᵢΔtᵢ` with exponential weights. Under a Brownian log price `E[rᵢ²] = σ²Δtᵢ`, so numerator and denominator have proportional expectations whatever the spacing; each return weighs in proportion to the time it covers. The common decay cancels in the ratio: the estimate does not fade between observations; staleness is an explicit state. Units: `σ²` per second, `σ` per √s, `σ√h` over `h` seconds.

Warm-up: `min_samples` returns and `min_elapsed` observed time since the last reset (illustrative 5 and 5 s); half-life 60 s; gap 30 s; staleness 15 s; `|r| ≤ 5 %`. States: `Unavailable`, `Warming`, `Stale`, `Ready`. Duplicates are ignored; older sequences, earlier times and older generations are refused without effect; equal receipt times are coalesced (the anchor is kept so no move is lost); unchanged prices are zero returns; a new generation, a gap, an implausible or non-finite return reset the estimator (decision and rationale: specification section 6). Missing observations are never zero volatility. The Hyperliquid standard feed cadence (about 5 s on Testnet in Lot 02) is not assumed anywhere.

## 7. Fixed spread strategy

`bid = fair − shift − h`, `ask = fair − shift + h`; `h` is explicitly a half-spread, either absolute atoms or relative ppm (`⌈fair × ppm / 10⁶⌉`, exact); the full spread is `2h`. Quote sizes are configured per side and normalized at activation. Deterministic behavior: zero or ≥ 100 % half-spread refused at activation; a nonpositive bid (`PriceOutOfRange`), no valid price in the passive direction (`PriceNotRepresentable`), a quote at or beyond the opposite best (`WouldCross`), sizes below the lot (`QuantityBelowMinimum`), notional below the configured minimum (`BelowMinimumNotional`), missing fair value (no quotable book). Reference cases: 97,000.5 ± 5 → raw 96,995.5 / 97,005.5 → venue 96,995 / 97,006; 5 bp → half 48.50025 exactly; an odd midpoint widens each side by half an atom.

## 8. Microprice and fair value

`microprice = (ask·bid_qty + bid·ask_qty)/(bid_qty + ask_qty)`, computed as `bid + spread·bid_qty/(bid_qty + ask_qty)` and stored exactly (`whole + n/d`, `d < 2⁶⁵`). Verified: equal quantities give the midpoint (exact value comparison), a heavier bid moves it toward the ask and conversely, strictly inside the top, mirror symmetry under swapped quantities (2,000 random books), extreme quantities (`u64::MAX`) exact, one-sided or invalid tops have none. `FairValueSource::{Midpoint, Microprice}` is configuration. No predictive claim; a multi-level weighted fair value was not implemented (uncalibrated weights, less informative deep levels).

## 9. Inventory-adjusted reservation price

`reservation = fair − shift`; skew `shift = clamp(sensitivity × (position − target)/10⁶, ±max_shift)` with `sensitivity` in price atoms per base unit, position and target in quantity atoms, `max_shift` in price atoms. Long shifts down, short up, zero inventory none (tested symmetric over 5,000 positions; extreme positions saturate at the bound without overflow; target moves the neutral point). Inventory representations: filled position (drives every strategy), target (configured), outstanding exposure and worst-case positions (reported in `InventorySnapshot`, never treated as inventory; test: a pending 1 BTC buy does not change the quote, its fill shifts it by 20 USD). Limits and optimization are Lot 06.

## 10. Dynamic spread model

`half = max(minimum, fee + adverse + volatility, market)`, capped at `maximum` (suppress by default, clamp on request); `fee = ⌈fair·max(maker, 0)⌉`, `adverse` absolute or relative, `volatility = ⌈m·σ·√h·fair⌉`, `market = ⌈f·spread/2⌉`. Units are price atoms for every term. The market spread is a floor, not an addend (it already prices volatility and adverse selection: adding it would double count); inventory moves the center only. Fees: configured maker and taker rates (taker for Lot 06 exits), ±10 % bound, taker ≥ maker; rebates never tighten. Missing volatility: no quote or an explicit positive fallback; never zero. No profitability claim.

## 11. Avellaneda–Stoikov derivation and adaptation

ADR 0012, specification section 9. With fills of size `Q`: `r = s − qγσ²τ`, half-spread `γσ²τQ/2 + ln(1 + γQ/κ)/(γQ)` (the classical formula at `Q = 1`); `σ² = σ²_return·s²`. Parameters: γ per quote unit, κ per (quote/base), τ seconds, `q` and `Q` base units; validated at activation. Rolling horizon (`Rolling(τ)`, adaptation, MVP) and the original finite horizon (`SessionEnd`, tested: the terms vanish at the end). γ → 0: `ln_1p_over_x`, exact at 0, tends to `1/κ` (tested to γ = 10⁻³⁰⁰). Precomputed arrival terms: 61 → 37 ns per decision (Windows smoke; WSL in section 18). Assumptions and limitations (arrival intensity, adverse selection, queue priority, impact, latency, discrete prices, fees, funding, inventory constraints, Brownian prices): ADR 0012. No calibrated γ or κ: illustrative γ = 0.01/USD, κ = 0.5 per USD/BTC, τ = 60 s.

## 12. Quote generation

`QuoteIntent { side, price, quantity, provenance }`, `QuoteProvenance { instrument, generation, sequence, book_received_at, created_at, valid_until, strategy, config_digest }`, `valid_until = min(book receipt + quoting freshness, now + quote_validity)`. `QuoteSet { bid, ask }` of `SideQuote::{Quote, Suppressed(reason)}`; shapes two-sided, bid-only, ask-only, none. `Copy`, fixed size (160 bytes), no heap. Distinct from orders, requests, permits and exchange identifiers by type; no conversion exists.

## 13. Venue normalization

`InstrumentConstraints` (domain, venue-independent): price decimals, significant digits, integer exception, quantity step and minimum, optional minimum notional. In each decimal band valid prices are multiples of one step; bids round down, asks up, sizes down; results are checked against the direct definition. Hyperliquid perpetuals (source: "Tick and lot size", read 2026-12-03): 5 significant figures, `6 − szDecimals` decimals, integer prices always valid, sizes to `szDecimals`. The documented examples are tests. No general minimum order value is documented on the tick-and-lot, order-types or fees pages: `min_notional` is configuration (`None` by default), never invented. BTC (`szDecimals = 5`): 0.1 USD below 10,000, 1 USD at and above 10,000 (integer exception above 100,000); transitions tested (9,999.95 → 9,999.9 / 10,000; 99,999.6 → 99,999 / 100,000). Normalization is compared with an exhaustive scan (domain tests) and with an independent candidate search in Python over 6,000 random rule sets and prices (proof of the search: specification section 10).

## 14. Passive quote guarantees

After normalization, every intention satisfies: valid price and size for the instrument; bid strictly below the observed best ask, ask strictly above the observed best bid; bid strictly below ask; size at most the configured size; normalization only moves quotes away from the market. Checked on every decision of the property tests (3,000 random books and configurations), the integration runs (7,200 decisions) and the scenario; boundary cases (exactly at the touch, locked pair) are tested. Default policy for a quote that would reach the touch: `Suppress`; alternatives `RepriceToPassive` (one valid step inside, never through) and `RejectResult`. **Limit**: passive against the observed book only; the book can move before arrival. Lot 08 must send post-only (Hyperliquid ALO: "added to the order book but doesn't execute immediately"). Local validation does not guarantee maker execution.

## 15. Repricing policy

Specification section 11 (decision table). Recommendations only; at most one per side per evaluation. Invalid or stale quotes are canceled immediately, never throttled, whatever the lifecycle; uncertain outcomes, outstanding amendments and unacknowledged orders wait; no order is stacked on an unresolved cancellation; risk-driven replacements ignore the minimum interval, opportunity-driven ones respect it (asymmetric band); `Amend` only when Lot 04 would accept it and only in `Amend` mode (cancel-and-replace by default: amendments are not assumed to keep queue priority). Under `authorization()` denial, exposure-increasing recommendations are `Withheld` and risk-driven replacements become cancellations. Rate limits: per-side single action, per-order throttle, Lot 08 applies venue limits with a cancellation lane and may coalesce successive recommendations.

## 16. Safety and invalidation behavior

| Condition | Quote | Live orders | Test |
| --- | --- | --- | --- |
| No book, revoked or latched gate, generation not current, stale, empty, one-sided | none, reason from Lot 03 | cancel | `missing_and_invalid_books_never_produce_features_or_quotes`, `invalid_or_stale_quotes_are_canceled_immediately_whatever_the_throttle` |
| Quoting freshness exceeded, clock fault | none | cancel | `freshness_is_enforced_with_the_pricing_limit` |
| Instrument mismatch | none | cancel | `an_instrument_mismatch_never_quotes` |
| Volatility unavailable (warming, stale, reset) | none (volatility strategies) | cancel | scenario step 10, repricing test |
| Unrepresentable or non-finite values | side suppressed | cancel side | `extreme_volatility_is_suppressed_clamped_or_refused_never_propagated` |
| Lot 04 block or venue mode | intentions exist | exposure increases withheld, cancellations recommended | `authorization_is_never_bypassed`, `venue_mode_recommends_nothing_exposure_increasing` |
| Any | trading state unchanged | — | `assert_eq!(before, after)` on evaluations in four test files |

Pricing never reuses a previous quote, never reopens a Lot 04 block and never emits an input.

## 17. Tests and independent numerical qualification

| File | Tests | Covers |
| --- | ---: | --- |
| `crates/domain/src/fair_value.rs`, `constraints.rs` (unit) | 12 | microprice properties and extremes, exact scaling, rates; normalization against an exhaustive scan, Hyperliquid examples, transitions, quantities |
| `crates/hyperliquid/src/constraints.rs` (unit) | 2 | documented examples, BTC steps |
| `crates/engine/src/pricing/detmath.rs` (unit) | 3 | kernel against the standard library (≤ 4 ulp), special values, γ → 0 continuity |
| `pricing_features.rs` | 8 | exact features, shallow sides, symmetry, extremes, freshness, missing and invalid books, configuration, instrument mismatch |
| `pricing_volatility.rs` | 8 | direct-definition reference (200 irregular sequences, < 10⁻¹² relative), warm-up, duplicates, coalescing, regressions, resets, staleness, 10⁶-update stability, configuration |
| `pricing_strategies.rs` | 14 | fixed references, skew symmetry and bounds, target, dynamic components and caps, Avellaneda–Stoikov reference (2,000 cases), γ → 0, invalid parameters, extreme volatility, finite horizon, dispatch equality |
| `pricing_quotes.rs` | 8 | passive/valid/directional/uncrossed property (3,000 books), transitions, sizes and minimum notional, crossing policies, unrepresentable prices, boundaries, provenance, configuration |
| `pricing_repricing.rs` | 9 | place/keep, risk vs opportunity, hysteresis, size, amend mode accepted by Lot 04, pending and uncertain outcomes, immediate cancellation, excess/marketable/old orders, authorization |
| `pricing_integration.rs` | 4 | 12 long runs (4 strategies × 3 depths) with invariants on every decision, replay, pinned cross-platform digest, inventory from fills only, venue mode, bounded order iteration under churn |
| `pricing_oracle.rs` | 2 | 14,560 pinned vectors; platform math probe |
| `crates/app/tests/pricing_allocations.rs`, `pricing_scenario.rs` | 3 | zero allocations; golden scenario; CLI |

**Independent oracle** (`tools/pricing_oracle.py`, Python standard library: `fractions`, `decimal` at 50 digits with its own `exp` and `ln`, no shared code): exact equality for microprice (500), relative distances (500), normalization (6,000), fixed-spread prices (500); kernel `exp` (3,000) and `ln_1p` (3,000) within 4 ulp of the exact value (worst 0.99 and 2.59); volatility (60 sequences of 40 points) and Avellaneda–Stoikov (1,000) within 10⁻¹² relative (worst 7.5·10⁻¹⁶ and 4.9·10⁻¹⁶), integer roundings equal (0 near-boundary cases). Tolerance justification: ADR 0011, decision 7. Result: `EQUAL: 14560 vectors, 0 mismatches` (Linux).

**Mutation testing** (`docs/benchmarks/05-pricing-market-making/mutation/`): 32 mutants on the critical safety and numerical invariants (`mutants.txt`: one exact text replacement each), run on a scratch copy of the final code with `cargo test -p mm-domain -p mm-engine --no-fail-fast --lib --tests`. Result (`mutation-results.txt`): **31 detected, 1 survived — P5-M29, the control (an equivalent rewrite of the quotable-view acquisition), expected to survive**.

| Mutant | Invariant broken | Detected by (excerpt) |
| --- | --- | --- |
| P5-M1, M2 | bid rounds up; downward rounding overshoots | exhaustive-scan and directional tests, passive property, integration |
| P5-M3, M9 | quantity not rounded to the lot; minimum notional ignored | quantity tests, sizes and notional test, passive property |
| P5-M4 | integer exception applied without the rule | magnitude-transition test |
| P5-M5, M6 | microprice weights swapped; relative distance rounded down | microprice properties and symmetry; exact scaling; pinned vectors |
| P5-M7, M8 | a bid locking the best ask accepted; a locked pair accepted | boundary test (added after the first campaign, where both survived) |
| P5-M10, M11, M31 | shift rounding narrows a side; bounded skew sign | pinned vectors (independently recomputed by the oracle), skew symmetry |
| P5-M12 | missing volatility treated as zero | integration, repricing, dynamic and Avellaneda–Stoikov tests |
| P5-M13 | dynamic spread maximum not enforced | caps test |
| P5-M14, M15 | Avellaneda–Stoikov unit-size formula; return variance as price variance | independent computation, pinned vectors, integration |
| P5-M16–M20, M32 | volatility: no reset on generation or gap, stale reported ready, warm-up bypassed, no coalescing, time in nanoseconds | volatility tests, integration digest, pinned vectors |
| P5-M21, M30 | quoting freshness; trading-state instrument | freshness test; instrument test |
| P5-M22–M25 | uncertain outcomes not waited; risk replacements throttled; authorization ignored; order stacked on a pending cancellation | repricing tests, integration |
| P5-M26, M27 | kernel polynomial truncated; `ln_1p` correction dropped | kernel tests, pinned vectors |
| P5-M28 | bounded order iteration misses the highest slot | 108 tests, mostly Lot 04 (lifecycle, storage, reconciliation, restatement), and the churn test |

The first campaign (on an earlier snapshot, `mutation-results-first-run.txt`) found two survivors, P5-M7 and P5-M8: no test placed a quote exactly at the opposite best price or produced an exactly locked pair. Boundary tests were added; both are detected now.


## 18. Performance and allocation results

Machine and method as Lots 03 and 04: Intel Core i9-12950HX, **WSL 2** Ubuntu 22.04.5 (kernel 6.6.87.2), Rust 1.91.1, workspace release profile, logical CPU 2 pinned (`taskset`), five independent processes, 100,000 timed operations per row after 20,000 warm-up operations, pools of 4,096 varied inputs and 256 distinct books per depth (no constant inputs). Campaign 2026-12-03 17:16 UTC, 1-minute load 1.65 before and 1.39 after (no other activity from this session). Raw: [`results/`](../benchmarks/05-pricing-market-making/results/) (`pricing.csv`, `summary.md`, `orders.csv`, `lot04-comparison.md`, `memory.csv`, `allocations.txt`, `environment.txt`); Windows smoke run: `windows-smoke.csv` (QueryPerformanceCounter resolution 100 ns: means only).

**Measurement overhead.** Individually timed samples include one monotonic clock read: the `timer` row has p50 18 ns, so percentiles of operations below about 50 ns are dominated by it and the mean (timed in one block, 0.27 ns overhead per operation) is the meaningful figure. **Run-to-run variation**: coefficient of variation of the five run means 4–18 % (column CV).

| Stage | Depth | Mean ns (median of runs) | Min of run means | CV % | p50 | p95 | p99 | p99.9 | M ops/s |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Market feature extraction | 5 / 20 / 64 | 38.3 / 41.7 / 40.7 | 36.1 / 39.2 / 37.0 | 10 / 6 / 15 | 59 / 59 / 62 | 63 / 65 / 67 | 75 / 68 / 97 | 214 / 105 / 199 | 26.1 / 24.0 / 24.6 |
| Microprice | — | 16.0 | 13.9 | 18 | 36 | 41 | 42 | 109 | 62.5 |
| Volatility update | — | 51.5 | 42.4 | 15 | 112 | 117 | 127 | 203 | 19.4 |
| Volatility query | — | 2.3 | 2.1 | 14 | 24 | 25 | 26 | 28 | 427 |
| Fixed spread | — | 11.2 | 10.4 | 8 | 42 | 44 | 46 | 53 | 89.1 |
| Inventory adjustment (skew alone) | — | 16.3 | 14.9 | 4 | 38 | 43 | 51 | 79 | 61.4 |
| Fixed spread with skew | — | 27.0 | 23.3 | 14 | 51 | 56 | 61 | 79 | 37.0 |
| Dynamic spread | — | 54.7 | 54.2 | 4 | 77 | 86 | 112 | 198 | 18.3 |
| Avellaneda–Stoikov (precomputed arrival terms) | — | 46.8 | 41.7 | 9 | 74 | 76 | 77 | 97 | 21.4 |
| Avellaneda–Stoikov (terms recomputed per call) | — | 62.5 | 55.5 | 9 | 88 | 90 | 103 | 202 | 16.0 |
| Price normalization | — | 10.5 | 8.9 | 9 | 39 | 53 | 64 | 74 | 95.1 |
| Quote generation (`build_quotes`) | — | 34.1 | 27.5 | 9 | 55 | 69 | 78 | 102 | 29.3 |
| Repricing (two live orders, 4,096-slot arena) | — | 34.1 | 29.7 | 9 | 61 | 70 | 97 | 169 | 29.3 |
| Complete pipeline, fixed + skew | 5 / 20 / 64 | 209 / 221 / 217 | 193 / 207 / 213 | 11 / 7 / 8 | 222 / 235 / 232 | 289 / 279 / 261 | 415 / 458 / 435 | 593 / 710 / 621 | 4.8 / 4.5 / 4.6 |
| Complete pipeline, dynamic | 5 / 20 / 64 | 261 / 249 / 266 | 216 / 235 / 236 | 12 / 13 / 10 | 280 / 277 / 279 | 341 / 383 / 313 | 542 / 587 / 521 | 755 / 823 / 727 | 3.8 / 4.0 / 3.8 |
| Complete pipeline, Avellaneda–Stoikov | 5 / 20 / 64 | 221 / 227 / 205 | 202 / 208 / 198 | 6 / 7 / 15 | 237 / 238 / 252 | 273 / 291 / 268 | 454 / 503 / 434 | 686 / 798 / 631 | 4.5 / 4.4 / 4.9 |

The pipeline is `PricingEngine::evaluate`: observation (refused as older here, the estimator being warm), features, fair value, volatility state, strategy, quote generation and repricing against two live orders. Depth barely matters: prefix sums make depth quantities O(1).

**Precomputation.** The Avellaneda–Stoikov arrival term (one `ln_1p` and two divisions per side) precomputed at activation: 62.5 → 46.8 ns (−25 %). Also precomputed: the volatility decay rate (`ln 2 / half-life`), the dynamic spread's `m·√h`, normalized sizes.

**Dispatch** (same fixed spread with skew, same inputs): closed enum 24.5 ns, trait object 27.0 ns, monomorphized generic 25.6 ns: equal within the 10–13 % coefficients of variation; the arithmetic dominates. The enum is kept for its fixed-size `Copy` state (ADR 0010).

**Bounded order iteration** (Windows smoke, before and after the change, same binary otherwise): repricing 2,705.5 → 28.5 ns; complete pipeline about 3,000 → 190–270 ns. The Lot 04 suite rerun after the change ([`lot04-comparison.md`](../benchmarks/05-pricing-market-making/results/lot04-comparison.md), against the Lot 04-R3 campaign, 74 rows): median change +7 %, range −14 % to +37 %. The extremes are nanosecond-scale index lookups whose code did not change (largest: `lookup_client_id` ninety random 5.35 → 7.32 ns); the unchanged controls move too (`timer` +3 %, `position_flip` −6 %, `position_increase` +10 %); registration, the only Lot 04 path that changed (one `max` in `commit_place`), moves −6 % to +13 %. **No regression is measurable beyond run-to-run variation on this machine; a systematic change below about 10 % cannot be excluded.** Bare-metal confirmation belongs to Lot 11.

**Memory** (`size_of`, x86-64): `PricingEngine` 976 bytes (configuration 432, strategy 176, volatility estimator 208, repricing memory 96), no heap; `MarketFeatures` 336, `QuoteSet` 160, `PricingDecision` 1,008, `PricingReport` 1,280, `StrategyInput` 112; `TradingState` 1,936 → 1,952 bytes inline (`OrderManager::occupied` and alignment padding; preallocated heap unchanged). **Allocations** (dhat, release, identical on both platforms): activation 8 blocks, 3,315 bytes (configuration digest rendering, once); steady state 0 blocks, 0 bytes for each of the 12 strategy and depth combinations (48,000 decisions including book application, observation, quote generation, repricing and the simulated order lifecycle); one diagnostic `Debug` rendering 7 blocks, 1,651 bytes (cold path, outside the engine path).

No end-to-end trading latency is claimed: these are isolated in-process stages on a virtualized laptop core.


## 19. Exact reproducible manual testing instructions

From a clean checkout, Windows (MSVC) or Linux, Rust 1.91.1 from `rust-toolchain.toml`:

| Step | Command | Expected |
| --- | --- | --- |
| 1 | `cargo fmt --all -- --check`; `cargo check --workspace --all-targets --locked`; `cargo clippy --workspace --all-targets --locked -- -D warnings`; `cargo test --workspace --locked`; `cargo build --workspace --release --locked` | all exit 0; 487 passed, 1 ignored |
| 2 | `cargo run --locked -p mm-app -- --pricing-scenario` | 11 steps, every check `ok`, `decision digest c3372d9066bad820; replay: IDENTICAL`, `result: PASSED`; identical to `crates/app/tests/fixtures/pricing-scenario.txt` |
| 3 | `cargo test -p mm-engine --locked --test pricing_integration -- --nocapture` | `pricing determinism digest: 5ea7b7a7e1764358`, 4 passed |
| 4 | `cargo test -p mm-engine --locked --test pricing_oracle -- --nocapture` | 2 passed; the probe line (section 5) |
| 5 | `python3 tools/pricing_oracle.py verify crates/engine/tests/fixtures/pricing-vectors.txt` (Linux, WSL or any Python 3) | `EQUAL: 14560 vectors, 0 mismatches` |
| 6 | `cargo test -p mm-app --release --locked --test pricing_allocations -- --nocapture` | twelve `steady state 4000 decisions … 0 blocks, 0 bytes` lines |
| 7 | `cargo run --locked -p mm-app -- --order-scenario` | unchanged Lot 04 output, `PASSED` |
| 8 | `cargo bench -p mm-engine --bench pricing` | CSV rows `pricing,…` and `memory,…` |
| 9 | `docs/benchmarks/05-pricing-market-making/run.sh` (Linux or WSL, idle) | `results/` rewritten with `summary.md` and `lot04-comparison.md` |
| 10 | `docs/benchmarks/05-pricing-market-making/qualify.sh <label>` | `qualification/<label>/summary.txt`, every status 0 |
| 11 | Mutation (optional): copy the repository to a scratch directory, then `docs/benchmarks/05-pricing-market-making/mutation/mutate.sh <copy> <out>` | every mutant `DETECTED` except P5-M29 (control) |

## 20. Expected outputs

Scenario (step 2), excerpts:

```text
[02] venue normalization (bid rounds down, ask rounds up; quantity never up)
              9999.95 → bid    9999.9 ask     10000 (step 0.1)
             10000.04 → bid     10000 ask     10001 (step 1)
[03] warm-up on a balanced market (one snapshot per second)
     book gen=1 seq=6 age=0ms  bid 97001 x 0.5  ask 97002 x 0.5  spread 1 (0.10bp)
     volatility ready σ²=1.062790e-10/s σ=1.030917e-5/√s (5 returns); position 0 BTC, worst case [0, 0]
     A fixed       fair 97001.500000  shift [0, 0]  half 5/5  raw 96996.5/97006.5
                   quotes [two_sided] bid 96996 x 0.001 | ask 97007 x 0.001; plan bid place 96996 | ask place 97007
     D avellaneda  fair 97001.500000  shift [0, 0]  half 2.000281/2.000281  raw 96999.499719/97003.500281
[06] positive inventory (simulated fill: buy 0.2 BTC)
     D avellaneda  fair 97152.500000  shift [50, 50] bounded  half 2.249885/2.249885  raw 97100.250115/97104.749885
                   quotes [bid_only] bid 97100 x 0.001 | ask none (would_cross)
[09] stale market data (no snapshot for 11 s)
     ok   live orders (the uncertain one included) are recommended for cancellation at once
[11] deterministic replay
     decision digest c3372d9066bad820; replay: IDENTICAL
result: PASSED
```

Allocation (step 6): `depth 64 avellaneda: activation 8 blocks 3315 bytes; steady state 4000 decisions (3976 bid quotes, 4029 recommendations acted on, position 0.042): 0 blocks, 0 bytes`.

## 21. Limitations and future calibration requirements

- Every parameter is illustrative; none is calibrated. Lot 09 must calibrate γ, κ (and `A` for stationary models), the volatility half-life, warm-up and gap, the fee assumptions and the adverse-selection buffer from data, and qualify the microprice empirically.
- The Avellaneda–Stoikov strategy is a rolling-horizon adaptation; its optimality does not extend beyond the model's assumptions (ADR 0012). The infinite-horizon (Guéant–Lehalle–Fernandez-Tapia) form is deferred.
- Passive validation is local; post-only execution, venue rate limits and amendment semantics are Lot 08.
- The minimum notional is configuration only; the venue documentation read states none.
- Volatility uses midpoints of L2 snapshots: bid-ask bounce inflates it at high snapshot rates; resets cost a warm-up period.
- Repricing manages one order per side; layering is out of scope.
- Cross-platform determinism is evidenced on x86-64 Windows (MSVC) and Linux (glibc) only; no AArch64 run.
- No live Testnet pricing run, no hosted CI, no bare-metal benchmark, no soak.
- `TradingState` equality now includes `OrderManager::occupied` (replays reproduce it; two states with the same orders but different histories compare unequal).

## 22. Interview knowledge transfer

- **Fair value is a choice, not a fact.** The midpoint ignores the queue imbalance at the touch; the microprice weights each side's price by the *other* side's quantity, so a thin ask pulls the fair value up (the ask is likely to be taken first). It is a short-horizon heuristic whose usefulness must be measured.
- **Reservation price vs spread.** Inventory risk is handled by moving the *center* (a long dealer lowers both quotes, making sales more likely and purchases less likely); the *width* compensates costs and risk per trade. Mixing the two double counts.
- **Why time-normalized volatility.** Snapshots arrive irregularly. Dividing decayed squared returns by decayed elapsed time estimates variance per second consistently (`E[r²] = σ²Δt`), whereas averaging `r²` per observation would depend on the sampling rate.
- **Avellaneda–Stoikov in one paragraph.** A risk-averse dealer (CARA utility, γ) with Brownian prices (σ²) and fill probability decaying exponentially with distance (κ) quotes around `s − qγσ²τ` with half-spread `γσ²τQ/2 + ln(1 + γQ/κ)/(γQ)`: the first term pays for inventory risk over the horizon, the second trades fill probability against edge. As γ → 0 the dealer is risk-neutral and quotes at `1/κ`, the monopolist's optimal markup for exponential demand. Units matter: σ² must be absolute price variance, and the quote size must appear or the formula silently assumes one unit.
- **A perpetual has no terminal time.** The original finite-horizon solution shrinks risk to zero at the end; a rolling horizon keeps a constant risk window, which is a modeling choice, not a theorem.
- **Spread economics.** A spread covering fees is necessary, not sufficient: adverse selection (fills that precede moves against you), fill probability and inventory risk decide profitability.
- **Rounding direction is a safety property.** Every rounding should make a quote less aggressive: bids down, asks up, sizes down, model offsets up. Then rounding cannot turn a passive quote into a crossing one.
- **Determinism needs more than IEEE 754.** Basic operations are reproducible; library transcendental functions are not. A one-ulp difference rarely changes a price, but replay and audits need "never": compute them from basic operations and pin a digest across platforms.
- **Recommendations are not actions.** Separating "what quote do we want" from "what should happen to the live order" lets risk, uncertainty and rate limits be handled where they belong; cancellations must never wait behind throttles.

## 23. Acceptance checklist

- [x] All required strategies produce mathematically qualified results (references, independent oracle).
- [x] Financial outputs preserve exact fixed-point guarantees (integer layer; checked conversions; exact oracle equality).
- [x] Quantitative approximations are justified and independently tested (ADR 0011; ≤ 0.99 / 2.59 ulp).
- [x] Avellaneda–Stoikov assumptions and units are correct (explicit `Q`, absolute variance, mutants P5-M14 and P5-M15 detected).
- [x] Invalid or stale market data cannot produce actionable quotes (section 16).
- [x] Passive quote constraints survive normalization (section 14).
- [x] Repricing respects existing order uncertainty (section 15).
- [x] Pricing cannot mutate accounting or bypass execution authorization (shared reference; equality checks; `Withheld`).
- [x] Successful steady-state processing remains allocation-free (section 18).
- [x] Replay is deterministic within explicitly qualified guarantees (section 5).
- [x] Existing subsystem tests remain green (487 passed on both platforms; Lot 04 suites unchanged and passing).
- [x] Performance and memory results are reproducible (`run.sh`, raw results).
- [x] No confirmed critical or high-severity defect remains unresolved.
- [ ] Human approval of Lot 05 and of the decisions of section 25.

## 24. GO / NO-GO recommendation

**GO** for human approval of Lot 05 as an offline pricing and quote-intention subsystem: every acceptance criterion is met and evidenced on Windows and Ubuntu WSL. **NO-GO** for using any illustrative parameter for trading, and for execution of any kind until Lots 06–08. **NO-GO** for Lot 06 until human approval.

## 25. Qualification record, decisions under delegation and deviations

### 25.1 Qualification record

Run after the last production change (logs: [`qualification/`](../benchmarks/05-pricing-market-making/qualification/), script `qualify.sh`).

| Check | Windows 11 Home 10.0.26300, MSVC, Rust 1.91.1 | WSL 2 Ubuntu 22.04.5, Rust 1.91.1 |
| --- | --- | --- |
| Formatting | pass | pass |
| Workspace check (`--all-targets`) | pass | pass |
| Clippy `-D warnings` | pass | pass |
| Full workspace tests | 487 passed, 0 failed, 1 ignored | 487 passed, 0 failed, 1 ignored |
| Release build; benchmark build | pass; pass | pass; pass |
| Allocation qualification (book, order, restatement, pricing) | pass (pricing: 12 × 0 blocks) | pass (pricing: 12 × 0 blocks) |
| Pricing benchmarks | smoke run (`windows-smoke.csv`) | five-process campaign (section 18) |
| Independent numerical oracle (`pricing_oracle.py`) | not run (no Python on the host) | `EQUAL: 14560 vectors, 0 mismatches` |
| Existing accounting oracle | not run (no Python on the host) | `EQUAL: 72 vectors, 0 mismatches` |
| CRC baseline tests | pass | pass |
| Offline order scenario | identical to the fixture | identical to the fixture |
| Offline pricing scenario | identical to the fixture, `PASSED`, digest `c3372d9066bad820` | same |
| Deterministic replay and cross-platform digest | `5ea7b7a7e1764358`, replay identical | `5ea7b7a7e1764358`, replay identical |
| Platform math probe (standard library) | digest `57a0e4ced61f351e` | digest `958103d8b2f8bec9` (differs: section 5) |
| Architecture (`cargo tree -e normal`) | `mm-engine` → `mm-domain`; `mm-domain` none | same |
| `Cargo.lock` | `262875ce…ab87`, unchanged | same |
| Binary capture compatibility | golden capture `82957d3f…8347` unchanged, `QUALIFIED` | same |
| Fixtures | pricing vectors `694b1e7d…935e`, pricing scenario `824be29c…4a1c`, order scenario `7f7a15a8…d6bf` | identical hashes |
| Forbidden constructs (`unsafe`, `f32`, `f64`, locks, Tokio, serde) in `mm-domain` and `mm-engine` outside `pricing` | none | none |
| Mutation campaign | 31 / 31 detected, control survived (Windows) | — |

The ignored test is the existing golden-capture regeneration helper.

### 25.2 Not executed

Hosted CI; Testnet or live pricing run; bare-metal benchmarks; soak; AArch64 determinism; the Python oracles on Windows (no interpreter on the host; run on Linux); the Lot 02B CRC throughput campaign; the capture-encoding study workspace (untouched).

### 25.3 Technical decisions under delegation and deviations

| # | Decision or deviation | Why | Risk |
| --- | --- | --- | --- |
| 1 | Deterministic `exp`/`ln_1p` kernel instead of the standard library | Measured cross-platform divergence of the standard library (section 5); the brief asks for a deterministic policy when differences can change decisions | About 70 lines of numerical code (oracle-qualified) |
| 2 | Lot 04 change: `OrderManager::orders()` bounded by the occupied slots | Repricing cost (2.7 µs → 29 ns); identical results; tested under churn and by mutant P5-M28 | `TradingState` equality now includes the bound (replay reproduces it) |
| 3 | Avellaneda–Stoikov generalized with an explicit quote size | Dimensional consistency; reduces to the brief's formula at `Q = 1` | Users comparing with textbook numbers must set `Q = 1` |
| 4 | Defaults: `Suppress` crossing, cancel-and-replace, no minimum notional, volatility `NoQuote` fallback, spread cap `Suppress` | Conservative; venue facts not established | Fewer quotes |
| 5 | Volatility resets on discontinuities rather than keeping decayed sums | Deterministic, conservative | Warm-up after reconnections |
| 6 | No multi-level weighted fair value | Uncalibrated weights; brief allows it only if justified | — |
| 7 | Repricing manages one order per side; extra orders are canceled one per evaluation | Single-quote market making in the MVP | Layered quoting needs a redesign |
| 8 | `SuppressionReason::InstrumentMismatch` for a composition fault | Explicit refusal | — |
| 9 | The first mutation campaign found two survivors (boundary cases); tests were added and the campaign rerun on the final code | Mutation testing purpose | — |
| 10 | The first Linux run found a platform-dependent `powf` in the fixture generator (test inputs, not production); fixed and re-qualified | Section 5 | — |
| 11 | `Lot 04` status in `ROADMAP.md` updated to "approved for offline business processing" per the brief | Brief states the approval | — |

Deviations from the brief: none intended. "Inventory skew" as a separate strategy (Lot 06 in the roadmap) is provided only as the brief's configurable reservation-price adjustment of the fixed and dynamic spreads; inventory limits and optimization are not implemented.

