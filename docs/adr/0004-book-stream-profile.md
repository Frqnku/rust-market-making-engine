# ADR 0004 — Book stream profile and freshness

**Status** Accepted in Lot 02.

## Context

The Lot 02 specification assumed a 3 s book freshness threshold and an `l2Book` subscription without parameters. On public Testnet on 2026-12-01 the documented default stream delivered 20 levels per side about every 5.2 s (median; maximum 5.4 s, measured over 100 s on BTC and ETH). A 3 s freshness limit would therefore expire the feed between almost every pair of snapshots and reconnect in a loop.

The `fast: true` parameter, which the venue acknowledges in `subscriptionResponse`, delivered 5 levels per side about every 0.5 s (median; maximum 1.4 s). The official subscriptions page does not document this parameter. Third-party sources report the same behaviour and disagree on the default cadence.

## Decision

- The default profile is `standard`: the documented subscription with default aggregation, 20 levels per side, freshness 10 s. A session subscribes with exactly the documented message.
- `fast` is an explicit, experimental profile selected with `--book-feed fast`. It uses freshness 3 s, prints a warning at startup, and carries 5 levels per side. The acknowledgement must echo `fast: true`, and every book must carry `"fast": true`. Both are enforced.
- A session never changes profile. A venue that ignores `fast` fails the subscription; it does not fall back to `standard`.
- Freshness remains configurable. Its default follows the profile.

## Alternatives and consequences

| Alternative | Trade-off |
| --- | --- |
| `fast` with 3 s freshness as default | Lowest latency and a 3 s bound, but it relies on an undocumented parameter and reduces depth to 5 levels, which limits the Lot 03 book analytics. Rejected as default. |
| `standard` with 3 s freshness | Violates the observed 5.2 s cadence and loops on reconnect. Rejected. |
| `standard` with 10 s freshness (chosen) | Uses the documented format and depth. A usable view can be up to about 10 s old, so the margin is weaker. Acceptable for qualification; the market-making lot must revisit the threshold against quoting risk. |
| Silent switching between profiles | Hides a change in depth and staleness from the operator. Prohibited. |

The 10 s default is a qualification value, not a trading threshold. Lot 05 must justify any quoting threshold from measured staleness and risk.

## Evidence

Measured through the release binary and the probe scripts recorded in the Lot 02 delivery. Standard: 20 levels, about 1.6 KB per message, interval median 5.2 s. Fast: 5 levels, about 0.47 KB per message, interval median 0.52 s.
