# Lot 08 risk gateway integration checklist

Lot 07 qualifies simulation. Each open item below gates signed Testnet execution.

| Area | Qualified offline contract | Evidence required in Lot 08 |
| --- | --- | --- |
| Durable intent | Bounded ordered journal, intent and terminal records, reservation before permit | Crash-consistent write-ahead append and durable acknowledgement before any handoff. Preserve terminal semantics and test crash windows |
| Persistent identity | Unique client and ordinary/emergency request identities within one process and trading session | Durable session allocation and counter high-water marks. Restore or rotate before reuse and qualify duplicate/out-of-order correlation |
| Private data | Explicit connected session, local evidence fences, audited obsolete duplicates and continuity holds for ambiguous facts | Authenticate stream and account, bind user/instrument, establish execution ordering, detect gaps and buffer facts over the recovery boundary. Establish authoritative coverage across private reconnects |
| Account | Provenance, validity, equity, available collateral, margin used, mark and timestamp | Venues must define collateral currency, equity and PnL scope, margin source/tiers, encumbrances, account mode, position and price references, liquidation semantics and timestamp/continuity guarantees |
| Constraints | Exact price/size/notional checks against configured rules | Validate current Testnet metadata, min notional and update semantics. Confirm atomic amendments with one shared cumulative executed quantity or use sequential cancel and replace |
| Rates | Independent integer local request buckets | Document observed venue limits and account budgets. Qualify retries, throttling and the bounded emergency path |
| Post-only | Local exact passivity against current top | Enforce exchange-side post-only and qualify venue rejection behavior |
| Reduce-only | Local worst-case check across all same-side reservations | Enforce exchange-side reduce-only where supported. Independently validate matching and cap semantics |
| Handoff | Action-bound single-use permit, clock deadline and immediate generation recheck | Consume only confirmed durable, venue-authorized permits on the exact qualified route. Define the synchronization point and preserve uncertainty after it |
| Unknown outcomes | Correlated timeouts keep conservative reservations | Qualify lost acknowledgements, venue reports with final cumulative executions, pending amendments and reconnect recovery |
| Emergency path | Isolated offline request IDs, journal quota, tokens and bounded target scan | Isolate durable acknowledgement and transport capacity from exposure sends. Qualify identity exhaustion, private disconnection, queue saturation and venue limits |
| Reconciliation | Independently scoped obligations and simulated complete history | Establish authenticated authoritative sequencing, open-order completeness, fees/funding scope and current account alignment |
| Restart | In-process replacement preserves live state, holds, rate budgets, identifiers and audit. Only the fact lane receives a bounded continuation. Activation requires a new private session and a complete restatement | Recover journal and outstanding reservations after process loss. Persist writer/session continuity, high-water marks and fault obligations. Treat ambiguous handoff conservatively, reconcile fresh private data and require explicit activation |
| Environment | Venue authorization is denied | Hard-bound Testnet signer, endpoint and account. Exercise configuration faults and prove Mainnet and real capital unreachable |

Local checks cannot repeal an external execution. Include deterministic disconnect, emergency cancel and partial failure drills in the Testnet qualification gate.

Lot 08-B binds offline submissions to exact OS-synchronized intent and signed handoff records. It verifies selected process restart outcomes against a separate external fixture. Protected HTTP workers exist with separate queues and connection pools. User-scoped Testnet observations remain diagnostic. The venue permit issuer, complete account history and real emergency cancellation remain open. [Gateway specification](08-b-execution-gateway.md) [Journal format](08-execution-journal.md) [Delivery](../deliveries/08-b-execution-gateway.md)
