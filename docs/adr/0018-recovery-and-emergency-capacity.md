# ADR 0018 Recovery and emergency capacity

Implemented offline in Lot 08-B4. Extends [ADR 0014](0014-risk-writer-and-permits.md) and [ADR 0017](0017-ordered-execution-runtime.md). [Delivery](../deliveries/08-b4-recovery-emergency-capacity.md)

## Context

Lot 08-B3 left two availability defects open and one durability limit:

- **D2.** When the Lot 07 risk fact segment was full, `ExecutionRestart` and `TransportUnknown` were refused with `JournalFull`. Reopen failed, a timed-out handoff could not be resolved, writer reconstruction was refused while it was in flight, and each reopen appended another response frame that the writer refused.
- **D3.** The journal worker charged lane byte quotas after enqueue. An ordinary byte refusal faulted the worker, and halt and emergency records were then refused too.
- **D4.** A manual halt was latched only when its record was applied, and it was reported only as accepted. A crash before its receipt lost it without telling the operator.

## Decision

### Recovery capacity in the risk writer

The risk journal keeps two reserves that ordinary facts cannot consume:

- **Outcome reserve.** Each handoff or possible handoff that finishes a grant adds one outcome record. Exactly one correlated `TransportUnknown` or `TransportAnswer` consumes it. Answers carry no owned bytes. Without a reserved record, a response is invalid.
- **Restart reserve.** `JournalLimits::restarts` (default 16) execution restart records per session. Writer reconstruction does not renew it. Its size is counted in the preallocated record capacity.

`RiskEngine::preflight` classifies an event as `Accept`, `Fault` (the first exhausting fact records the fact-journal fault) or `Refuse`, without changing state. `reconstruction_preflight` does the same for writer reconstruction. The runtime journals an event only if preflight did not refuse it, so a refusal never reaches the WAL.

Reopen builds a recovery plan before it writes anything. The plan checks the outcome reserve against every unanswered handoff and checks the restart reserve. It encodes each recovery record and restores the reservations of recovered lifecycles. It also checks the protected byte room for the restart record. If any check fails, reopen returns `RecoveryHeld` with the reason and writes nothing. Repeated reopen attempts of a held session are idempotent: the file does not grow. Recovery never resolves uncertainty to make progress: an unanswered handoff always becomes an unknown outcome with its exposure retained.

### Admission-time WAL accounting

The writer charges bytes synchronously, before it assigns an ordinal. The worker no longer decides quota. A worker-side quota refusal means the two accounts disagree, so it is an invariant violation and faults the worker, preserving D1. The ledger keeps `used` and `reserved` bytes per lane with checked arithmetic.

| Budget | Lane | Ceiling | Records |
| --- | --- | --- | --- |
| `Ordinary` | Ordinary | Ordinary quota | Inputs, ordinary intents, markers and responses |
| `Emergency` | Emergency | Emergency quota | Emergency intents, markers and responses |
| `Control` | Control | Control quota minus the protected floor; one queue slot fewer | Timers, activation, resets, restatement and other general control |
| `Protected` | Control | Whole control quota and every queue slot | Halt, queue fault, market revocation, writer reconstruction, retirement, restart, shutdown |

Admission of an intent reserves its follow-up records with justified upper bounds: marker 384 bytes, response 240 and retirement 96 payload bytes, plus frame overhead. The largest encodings measured for every record variant are 374, 225 and 87 bytes. The intent bound is 704 against a maximum of 649. The ordinary retirement is reserved under `Control`; the emergency retirement under `Protected`. A reserved follow-up consumes its own part and returns the unused remainder. Each part is consumed or released exactly once and the reservation must be settled before it is dropped. A reservation is bound to the worker that issued it.

Refusals are typed: `Quota(budget)` and `Backpressure(lane)` are recoverable admission refusals and leave the worker healthy. `Invariant`, `Io`, `Faulted` and receipt mismatches fail closed. The WAL remains one file with one globally ordered FIFO.

Reopen rebuilds `used` from the file. The runtime restores the reservations of recovered lifecycles before writing their recovery records.

### Manual halt durability

`try_halt` sets an in-memory latch before it queues anything, and reports `HaltDurability`: `Inactive`, `AppliedUnqueued`, `PersistencePending(ordinal)`, `Durable(ordinal)` or `PersistenceFailed`. `Durable` is reported only after the receipt for that exact record. The latch refuses ordinary proposals and activation in every non-inactive state. A deferred halt is queued again by the writer. A failed append leaves the process held. Replay restores the latch from a durable halt record. Only an explicit `ResetManualHalt` clears it, and only once the halt record is queued. Restart never activates.

## Consequences

- Ordinary exhaustion leaves halt, revocation, emergency cancellation, outcome records and restart available.
- Fact exhaustion leaves timeout, restart and writer reconstruction available. After the restart reserve is exhausted, the session stays explicitly held without WAL growth.
- Lifecycle reservations reduce the bytes available to ordinary inputs by up to three bounded follow-ups per open lifecycle.
- A process loss keeps every written byte. A power loss can lose a written but unsynchronized halt. Before the loss that halt was reported only `PersistencePending`, never `Durable`; after restart it is absent and the halt state is `Inactive`, but the restarted runtime is still held until fresh qualification and explicit activation.
- Physical storage exhaustion or I/O failure still stops every lane. The WAL is not compacted.

## Alternatives considered

- **Replay that never writes before acceptance, without reserves.** It removes repeated growth but leaves a fact-exhausted session unrecoverable.
- **Separate WAL files per lane.** They would isolate bytes, but lose the single global order that defines replay.
- **Per-record worker quotas with pre-checks.** The check and charge would not be atomic with the predicted ordinal.
