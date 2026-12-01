# ADR 0002 — Financial units and clock domains

**Status** Accepted for price, quantity, instrument ID, and the two time domains. Accounting representations implemented in Lot 04 ([ADR 0007](0007-order-and-position-management.md)); balance and funding rate remain proposed.

## Decision

Represent boundary prices and quantities as integer millionths with distinct Rust newtypes. Parse exact venue decimal strings at the adapter. Keep instrument-specific admissibility and rounding rules in catalog metadata; the price step can vary with magnitude. Use checked widened arithmetic for accounting. Model-driven estimates can use floating point and convert through explicit, checked rules at the quote boundary.

Use venue Unix milliseconds for provenance and session-relative monotonic nanoseconds for elapsed time. The replay clock advances by recorded inputs. The engine never subtracts wall and monotonic timestamps. See the [financial model](../specs/financial-model.md) for units, rounding and bounds.

## Alternatives and consequences

| Alternative | Trade-off |
| --- | --- |
| Floating point for ledger values | Good model ergonomics. Decimal conversion and summation order can change booked amounts. |
| A decimal library | Explicit scale and convenient rounding modes. Adds a dependency and requires an overflow and cost audit. Revisit for additional venues or currency scales. |
| Instrument ticks alone | Compact. Hyperliquid price precision depends on magnitude and instrument metadata. |
| Wall clock for elapsed time | Easy to compare to remote timestamps. Clock steps can invalidate timeout and replay behavior. |

Fixed-point keeps wire precision auditable and comparisons cheap. Owners must specify scaling, intermediate width, error behavior, and rounding at each conversion.
