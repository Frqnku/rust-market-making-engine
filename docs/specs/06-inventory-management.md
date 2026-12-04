# Inventory Management and Optimization

Lot 06 adds the venue-independent inventory engine and its offline composition with Lot 05 pricing. The owner chooses an explicit policy at activation. The outputs are advisory. Lot 04 keeps accounting and placement eligibility, and Lot 07 will independently enforce exposure limits. [ADR 0013](../adr/0013-inventory-management.md)

## Ownership and flow

1. The engine writer applies book and trading inputs through their existing entry points. It provides explicit monotonic timestamps.
2. The inventory engine reads one immutable sample from TradingState. It advances the filled and projected regimes, and optionally samples analytics. It returns typed diagnostics and a sizing policy. It never writes to the trading state.
3. The composition selects per-side amendment context from one retained-order scan. It sizes and normalizes each side, then passes that quantity, and one reservation shift where applicable, to pricing.
4. Pricing obtains a current quotable book, extracts features and exact fair value, and applies the volatility, spread, price normalization, crossing and final notional rules. A side disabled by inventory cannot veto a surviving side through the crossing policy.
5. The repricer reuses the order scan. Lot 04 authorization still filters all placements and amendments. The pipeline returns intentions and recommendations to the caller.

Use InventoryEngine::evaluate after trading transitions even when there is no market. InventoryPricingEngine::observe_inventory supplies that entry point when the two engines are composed. InventoryPricingEngine::evaluate observes a current book, samples inventory, builds intentions and evaluates repricing. The normal Lot 05 PricingEngine remains available for compatibility without Lot 06 sizing or cancellation policy. The public market data capture has no trading integration.

## Position, projections and capacity

Positions and order quantities use base atoms (10⁻⁶); prices use price atoms (10⁻⁶ quote per base); money uses 10⁻¹² quote units. The configured signed interval is [U, L], where U is the minimum position and L the maximum. The policy target t must be in the interval. Nonnegative directional band widths define the inclusive neutral range around t. Either boundary may be zero, target may equal either boundary, and both boundaries may coincide.

Given filled position q and directional reservations B and S:

```text
q_long  = q + B
q_short = q - S
buy incremental capacity  = max(0, L - q_long)
sell incremental capacity = max(0, q_short - U)
```

B and S come directly from the Lot 04 incremental aggregates. Pending new orders, cancellations, larger pending amendments and uncertain outcomes retain their reservations. Executions already applied move filled inventory and reduce outstanding exposure atomically. Terminal orders with unapplied executions remain reserved. Unattributed or unresolved facts can make the local projections incomplete. The decision retains the local numbers as diagnostics and exposes the Lot 04 business block as policy unavailability. Unrepresentable projections return a typed overflow. Clock regression refuses the decision and leaves hysteresis state intact; projection overflow resets both directional memories before recovery.

Mixed signed and unsigned checked arithmetic projects across the full position range. Signed deviations are represented as a direction and unsigned distance, which can span the whole i128 range. Capacity uses unsigned differences after sign-aware ordering. No reservation is netted against the opposite side. Actual, target, projected positions, the policy's desired position and boundaries are separate concepts. The desired position is the target in normal operation and an advisory stopping position during unwind.

## Utilization, regimes and pressure

Actual utilization uses the side of actual deviation from t. Projected utilization uses the positive directional distance d of each endpoint from t, with width w from t to its directional boundary. Utilization preserves d/w exactly, including values above one. A zero width with zero usage is explicit, as is positive usage with zero width. At equality the side has zero incremental capacity. A breach is strictly beyond the boundary.

Each direction maintains two independent hysteresis tracks, one for filled inventory and one for the projected position. Neutral/neutral represents a neutral pair. Elevated buy/sell represent long/short pressure, and critical buy/sell represent critical long/short. Both projected sides can be active simultaneously. The decision reports unavailability separately from these known local regimes.

Evaluate this table from top to bottom. Thresholds are exact rational comparisons with ppm entry and exit values. Configuration requires 0 ≤ exit < enter ≤ critical exit < critical enter ≤ 1,000,000.

| Condition | Next directional regime |
| --- | --- |
| Beyond the directional boundary | Breached |
| Utilization reaches critical entry | Critical |
| Previous critical or breached and utilization reaches critical exit | Critical |
| Outside the neutral band and utilization reaches entry | Elevated |
| Outside the neutral band, previous elevated or higher, and utilization reaches exit | Elevated |
| Otherwise | Neutral |

Entry and retention thresholds are inclusive. Critical and breached states take precedence over a wide neutral band. Construction and reset start in neutral, and the first sample can immediately escalate. A configuration ID and ordered samples identify the replay; equal timestamps are allowed. No wall clock is read.

For adjustment, with band b use x = floor(10⁶ × max(0, d − b)/(w − b))/10⁶ below the boundary. When unused, pressure is zero. At a positive-width boundary or beyond it, pressure is one. A zero-width side becomes full pressure upon breach. If b = w > 0, the boundary deliberately takes priority over the band.

Linear pressure uses x. Nonlinear pressure uses (1 − a)x + ax², with a = curvature ppm / 10⁶. Floor the result to ppm. Before quantization, the branch with b < w is continuous at the band and boundary, has nonnegative derivative 1 − a + 2ax, and rising marginal pressure for a > 0. The polynomial stays in [0, 1]. Quantization makes it monotone in steps; saturation does not conceal breach diagnostics. The nonlinear shape makes low utilization cheaper than the linear model and increases sensitivity near the limit.

## Policies and sizes

| Policy | Reservation shift | Sizing and unwinding |
| --- | --- | --- |
| Static | Strategy-native, with matching target when it has native skew | Base size plus independent capacity and cancellation on breach |
| Linear | Central signed difference of projected linear pressures | Directional scaling, optional unwind at critical/elevated thresholds, automatic on breach |
| Nonlinear | Central signed difference of projected polynomial pressures | Directional scaling, optional unwind at critical/elevated thresholds, automatic on breach |
| Unwind | Central signed difference of projected polynomial pressures | Suppresses worsening sides at elevated, critical or breached regimes |

The signed central shift in price atoms is max shift × (buy pressure − sell pressure). Divide by the ppm scale, subtract its ceiling on the bid and its floor on the ask. A positive shift moves the reservation downward, a negative shift upward. Equal projected pressure can yield zero price shift and simultaneous quantity reductions. Fair value stays exact. Fixed and dynamic native skew or the Avellaneda–Stoikov native shift can be selected under Static. Adaptive policies replace the native reservation shift for all three strategies.

Sizing floors the ppm factor 1 − own pressure × configured cut + opposite pressure × configured boost. Boost is available only in the direction toward the filled position's target. Multiply by base size and floor. Bound the result by the configured multiplier, maximum quantity, incremental room plus one eligible amendment reservation if applicable, and the unwind stop. Normalize downward to the venue lot and suppress below either minimum. Pricing checks minimum notional with the final normalized size and price. All quantities used by the strategy are the final venue lot quantities. The integrated path applies one configured base per side from the inventory policy.

Normal market making can cross the inventory target or zero while respecting the signed position interval. In normal adaptive operation, a direction toward the target is bounded at the target when the opposing directional pressure is nonzero. The stop is clipped at zero when zero lies between the filled position and the target. This target-directed mode can increase absolute inventory when the same-sign target is farther from zero.

Active unwind permits only a direction that reduces the absolute filled position and moves toward the target. At flat inventory, or when the two directions disagree, neither side can increase exposure. The permitted endpoint includes all reservations on the reducing side, including pending and uncertain quantities, and excludes opposite-side reservations from the available room. Same-side fills transfer atoms from reservations to filled inventory without increasing this room. Lot rounding is down, and a quote below the lot or notional minimum is suppressed. If existing reservations exceed a stop, the engine recommends cancellations and keeps counting those reservations. It cannot remove a pre-existing breach until qualified evidence arrives.

These are snapshot guarantees within the known exposure and the atomic-amendment model. A subsequent position change can invalidate a previously compliant order. Local policy cannot guarantee a sign-preserving fill at the venue in the presence of external or unattributed position changes or other unmodeled execution races. The reduce-only hint conveys that requirement for future execution design. Venue execution remains unavailable.

When the market is stale, invalid, or the reducing quote cannot be made passive under the configured crossing policy, use the normal suppression reasons. A business block suppresses both sides and retains cancellations. Provisional accounting alone is recorded separately from eligibility, as in Lot 04. Valuation uses the exact midpoint from a valid book, gives absolute notional floored to a money atom and reuses Lot 04 unrealized PnL. Missing or unrepresentable valuation is an explicit result. Fee assumptions are reported for the dynamic strategy. A horizon risk or exit cost estimate would require separate calibrated assumptions. No funding, margin, liquidation or fill model is derived.

## Variable-size Avellaneda–Stoikov

For base size Q, price variance per second σ², time τ in seconds, risk aversion γ in inverse quote units and arrival decay κ in base units per quote unit:

```text
half spread = γ σ² τ Q / 2 + ln(1 + γ Q / κ) / (γ Q)
native shift = (q − native target) γ σ² τ
```

Both terms are in quote units per base unit. The return variance is scaled by fair value squared before using it as price variance. Adaptive policies remove the native shift contribution and retain these size-dependent spread terms. The model uses both terms at the final per-side normalized size. It reuses the activation coefficient only on exact atom equality and recomputes otherwise with the existing deterministic kernel. Suppressed sides have no coefficient calculation. Unrepresentable results are refused within the existing numeric policy. The exact deviation remains available in the inventory report when it cannot fit the signed shift diagnostic and pricing consequently suppresses. See [ADR 0011](../adr/0011-pricing-numerical-policy.md) and [ADR 0012](../adr/0012-avellaneda-stoikov-adaptation.md).

## Repricing and reservations

Select the oldest non-canceling order when several live orders remain on a side. Cancel one per side per evaluation, including when pricing is unavailable. Re-evaluation continues until excess orders are removed or pending; no list proportional to arena occupancy is produced. Terminal retained orders still contribute to Lot 04 reservations. An unknown order or pending request remains present. While a cancellation is pending, cancellation recommendations for other live orders may still be emitted. New placements and amendments on that side wait.

The desired remaining quantity is an optimization result. The strict cap is the lesser of the configured maximum remaining order quantity and available directional room, with the exact order's own reservation added only for retention or eligible atomic amendment. When a projected endpoint already breaches a strict positional limit or unwind stop, policy suppresses that side and requests cancellation. Tolerance applies within the hard cap. A strict size excess selects `InventoryCapacity` ahead of age, tolerance and cooldown. A pending action that prevents a safe amendment leads to cancellation. Both confirmed and pending prices are tested against the current opposite best and the exact dynamic spread minimum before a recommendation can wait on an amendment.

Only a unique acknowledged amendable order with no pending request, no pending cancel on its side and every reported execution already applied can contribute credit to sizing. The credit is the order's Lot 04 reservation and is bound to its client ID in `InventoryPricingReport`. The current resting quantity excludes known executions. The reservation also accounts for unapplied executions and the largest credible pending total. For an eligible amendment the two quantities agree. The new total is applied executions plus desired remaining quantity R. The added reservation is max(0, R − the existing reservation). Lot 04 keeps the larger of the old and new reservations until it has evidence.

If amendment is unsuitable or disabled, recommend cancellation first and independently recompute after qualifying evidence. An existing order with no positive fresh quote can be canceled at equality in sequential replacement mode. An eligible atomic amendment can use its own reservation at equality. Each side spends only its directional capacity. Repeated evaluations of the same snapshot are alternative recommendations. The caller must apply and observe each transition before consuming a new recommendation. The combined pipeline never emits overlapping `CancelReplace`.

## Analytics and provenance

The writer samples each trading transition using monotonic engine time. The previous observed state covers the elapsed interval. Peak is the largest absolute filled position sampled, neutral time integrates the filled band flag, critical time integrates either projected critical or breached flag, and absolute inventory integrates |q| × elapsed ns in unsigned atom-nanoseconds. Turnover is the sum of absolute changes from consecutive single-fill samples. Accumulation and reduction count the opened and closed portions separately, including both legs of a flip. Directional age measures time since the filled sign began, or since the first sample if already positioned. This is exposure duration. Weighted average cost cannot identify individual lot holding times.

Gaps of more than one applied fill, restatement, clock regression, projection failure and accumulator overflow make the analytics segment unavailable until reset. Position and exposure decisions can recover independently. Transitions skipped between samples cannot be recovered from endpoint snapshots. Format reports outside the hot path.

The inventory configuration digest is versioned FNV-1a over explicit little-endian fields. The combined quote configuration digest binds inventory and pricing snapshots. Lot 07 checks the recommendation's generation, sequence, receipt, creation and deadline on admission, then independently validates exposure and execution eligibility. [Risk management specification](07-risk-management.md)
