# ADR 0021 Standard account mode only

Implemented offline in Lot 08-C-R2. Amends [ADR 0019](0019-venue-observed-evidence.md). [Specification](../specs/08-c-private-data-reconciliation.md#16-account-modes) · [Runbook](../08-testnet-runbook.md#account-mode-standard-only) · [Delivery](../deliveries/08-c-r2-funding-account-security.md)

## Context

Hyperliquid accounts run in one of several abstraction modes ([account abstraction modes](https://hyperliquid.gitbook.io/hyperliquid-docs/trading/account-abstraction-modes)): unified account, portfolio margin, manual / standard ("recommended for market makers, high volume automated users, and deployers/builders") and the discontinued DEX abstraction. The same page states: "For API users, unified account and portfolio margin show all balances and holds in the spot clearinghouse state. Individual perp dex user states are not meaningful." It also limits unified account and portfolio margin to 50k user actions per day.

The adapter reads per-DEX margin fields from `clearinghouseState`, so it is correct only in standard mode. Lot 08-C read the mode with the info request `userAbstraction`, whose documented answers are `"unifiedAccount" | "portfolioMargin" | "disabled" | "default" | "dexAbstraction"` ([info endpoint](https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/info-endpoint)), without definitions. It accepted both `default` and `disabled` as standard by inference. The Lot 08-C-R1 Testnet campaign observed `default` on the empty Testnet account (finding F3).

The exchange action that sets the mode, `userSetAbstraction`, accepts exactly `"disabled"`, `"unifiedAccount"` and `"portfolioMargin"` ([exchange endpoint](https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/exchange-endpoint)); its agent form `agentSetAbstraction` uses `"i"`, `"u"` and `"p"` for the same three. `disabled` is therefore the only value that is both an answer of `userAbstraction` and an explicit selection of manual / standard mode. `default` is not a value a user can select, and nothing documents which mode it behaves as.

## Decision

1. **Standard mode is `disabled`, exactly.** `parse_account_mode` maps `disabled` to `AccountMode::Standard`. Every other answer is `AccountMode::Unsupported`, classified as `Default`, `UnifiedAccount`, `PortfolioMargin`, `DexAbstraction` or `Undocumented` (any other string; not retained). A malformed answer is a schema fault. A mode not read in this process is `Unread`, which is never standard.
2. **Fail closed.** An account observation is valid only in standard mode. Acquisition holds before any history request when the mode is not standard, and the diagnostics report the wire value and its class (`account_mode=default account_mode_class=Unsupported(Default)`).
3. **The software never changes the mode.** No code path builds, signs or sends `userSetAbstraction` or `agentSetAbstraction`. Switching is an owner action, documented in the runbook and performed outside this repository.
4. **Confirmation is a read-only observation.** After a switch, the mode is confirmed by a `userAbstraction` answer of `disabled`. That is account-specific network access, so it is done only under an approved read-only campaign plan with a fresh digest.

## Consequences

- The current Testnet account (`default` on 2026-12-07) is unsupported until the owner switches it to standard mode and a read-only campaign confirms `disabled`.
- If the venue later defines `default` as standard, accepting it needs a documented source and a new decision; it is not inferred.
- The undocumented signer of `userSetAbstraction` stays undocumented here. Its fields (`hyperliquidChain`, `signatureChainId`, `user`) match the user-signed action shape and the modes page refers to "agent- and user-signed actions", but neither page states which signer is required. The runbook directs the owner to the official interface rather than to an inferred signing procedure.

## Alternatives considered

| Alternative | Outcome |
| --- | --- |
| Keep accepting `default` as standard | Rejected: an inference from an undefined value; the margin fields could be meaningless. |
| Switch the mode automatically | Rejected: an account-changing signed action, prohibited in this lot and outside the observation scope. |
| Read margin from the spot clearinghouse in unified modes | Rejected: a second accounting model and the 50k actions per day limit; standard mode is the documented choice for market makers. |
