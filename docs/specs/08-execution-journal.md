# Lot 08 execution journal

The app owns a dedicated append-only journal for the durable offline execution runtime. The risk writer retains orders, risk state and accounting. Replay constructs a candidate risk writer from durable inputs and derives each reservation and correlation identity again. The journal stores evidence in admission order. [Lot 08-B coverage matrix](08-b-execution-gateway.md#coverage-matrix)

## Version 1 framing

All integers in headers are unsigned little-endian. Offsets start at zero. CRC-32C protects against accidental corruption. A process with write access can change content and recompute the checksum.

| File header offset | Bytes | Value |
|---:|---:|---|
| 0 | 8 | ASCII MMEXWAL followed by one zero byte |
| 8 | 2 | Format version 1 |
| 10 | 2 | Reserved, zero |
| 12 | 8 | Persistent trading session, nonzero |
| 20 | 32 | Configuration identity |
| 52 | 20 | Signer identity, zero reserved for offline |
| 72 | 4 | CRC-32C of bytes 0 through 71 |

| Frame offset | Bytes | Value |
|---:|---:|---|
| 0 | 8 | Contiguous ordinal starting at 1 |
| 8 | 4 | Payload length, maximum 65,536 |
| 12 | 1 | Record kind |
| 13 | 1 | Lane, ordinary 0, emergency 1, control 2 |
| 14 | 2 | Reserved, zero |
| 16 | Length | Payload |
| 16 + length | 4 | CRC-32C of frame header and payload |

Kinds 1 through 17 are session, input, intent, handoff, unused retirement, response, lifecycle, fill, funding, account, risk transition, halt, reconciliation, restatement, writer reconstruction, shutdown and recovery completion. Kind 18 persists an identity range. The framing reader accepts these identifiers and the consuming replay schema must understand the record payload. The payload is UTF-8 JSON with integer nanoseconds and externally tagged records. Price and quantity are millionths. Fee and cash fields are 10^-12 quote units. Exact identifiers and balances use integer JSON tokens up to 128 bits. Readers must preserve those tokens without binary float conversion.

The offline fixture profile binds a fixed session, configuration identifier and zero signer. A venue profile requires a persistently allocated namespace, a digest of validated effective configuration and exclusive binding to the signing identity. Reopen validates the expected header and all frames. Unknown framing versions, record kinds, lane values and payload variants require explicit conversion or a new format version. Keep the original file for audit.

## Persistence contract

Creation uses create-new semantics, acquires an OS file lock and synchronizes the header. Unix then synchronizes the parent directory. Portable Windows directory publication durability has no proof in this implementation. The Windows process-crash test establishes file behavior with the directory entry present.

Each append writes the header, payload and CRC to the OS, then calls `File::sync_all`. The bounded worker returns a receipt only after synchronization. The receipt binds the open file owner, kind, ordinal, lane and exact encoded bytes. A new file owner cannot recreate an old receipt. Any write or synchronization failure poisons the owner and suppresses authorization using its receipts. The worker shares one ordered FIFO with independently charged lane occupancy and byte quotas. Physical disk exhaustion can prevent all three lanes. Byte quotas are charged by the writer at admission since Lot 08-B4; a refusal by the worker is terminal. See the Lot 08-B2 receipt section and Lot 08-B4 admission section.

Opening streams frames through a bounded workspace and replays into a quarantined candidate. A synchronized prefix is required before return. The offline coordinator charges each action for its intent, possible handoff and correlated response. It writes the handoff marker before the final Lot 07 risk check and first opportunity to send. A surviving intent alone burns its nonce and client or request identity. A handoff without a response restores uncertainty and leaves exposure reserved. A successful response and all subsequent fills are separate durable inputs. A restart records a closed private stream and requires a fresh explicit activation in the coordinator.

## Recovery of incomplete files

Any nonempty incomplete header, body or CRC refuses reopen. Wrong checksums, sequence gaps and invalid lengths also refuse. Files are never truncated automatically. Preserve the original and determine the final valid frame with an independent, offline scan. Establish the exact tail boundary and whether the last associated intent could have been handed off. If the uncertainty cannot be resolved from external evidence, retain its full exposure and hold operation. This lot ships no operator-approved repair utility or authorized venue repair procedure.

Lot 08-B preserves the version 1 framing and adds explicit payload variants for signed handoffs, funding, recovery, restatement evidence and commits, writer reconstruction and shutdown. Older payload variants retain their representation. An older reader refuses new variants. New signed handoff markers add the signer address, expiry and signing digest to the intent sequence. Recovery reconstructs the digest from the exact intent. Signed bodies are excluded. A restatement commit references its start ordinal and consumes only a complete bounded draft. A restart discards uncommitted drafts.

Per-record synchronization gives an observable handoff contract. Embedded storage could supply mature crash and transaction machinery at higher dependency and operational cost. Segmentation could bound segment size and facilitate rotation at the cost of cross-segment publication and continuity. This WAL uses one bounded file and individual synchronization. [Storage decision](../adr/0016-protected-execution-handoff.md)

## Lot 08-B2 payloads and receipts

New profiles write the exact effective configuration in the first profile frame and store exact normalized financial and observation fields. They retain the version 1 framing. A new payload variant is refused by older readers. Legacy offline scenario records are admitted only with their matching migration context.

One writer allocates predicted contiguous ordinals for accepted enqueues. The journal worker maintains the actual ordinals and replies after individual synchronization. The runtime checks the owner, ordinal, kind, lane and exact body against its bounded FIFO of outstanding receipts. Any mismatch or terminal worker failure holds admission. Pending inputs are visible to the in-process writer. The durable prefix determines process-loss recovery.

Since Lot 08-B3 the first refused append faults the worker. Every later queued record is answered with `Faulted` and none is written, so the file stays a contiguous prefix of the predicted ordinals. Previously a quota refusal let later records reach the file under shifted ordinals. Reopen then refused the payload. [Lot 08-B3 audit](../deliveries/08-b3-final-qualification.md)

Inclusive identity range ends are recorded separately for client IDs, ordinary request IDs and protected requests. Reopen processes the full prefix before adopting the restart fence. It discards unused range tails. Nonces remain synchronized per intent. The restatement manifest carries the evidence scope and declared object counts. Chunks contain one execution, funding record or reported order and reference the manifest ordinal. A commit must reference a complete draft. Replaying a committed draft uses the existing recovery and evidence-authority checks.

Possible-handoff markers reference an exact intent. Reopen applies markers as possible exposure and resolves unanswered markers to local timeout. The frame contains the signing evidence needed to reproduce the digest. The signature and HTTP body remain ephemeral. `restart` invalidates public, private and valuation freshness at the last durable tick. See the [complete coverage matrix](08-b-execution-gateway.md#coverage-matrix).

## Lot 08-B4 admission and recovery capacity

The writer charges every record against a byte ledger before it assigns the ordinal. Ordinary, emergency and control lanes keep separate `used` and `reserved` counts with checked arithmetic. `Limits::protected_bytes` is a floor inside the control quota. General control records may use the control quota minus that floor and every control queue slot except one. Halt, queue fault, market revocation, writer reconstruction, retirement, restart and shutdown records may use the whole control quota and every slot. A quota refusal returns `Quota(budget)` and a full queue returns `Backpressure(lane)`. Neither consumes an ordinal or faults the worker. The worker no longer applies quotas. If it would refuse for quota, the accounts disagree. It reports an invariant violation and faults, as in Lot 08-B3.

Admitting an intent also reserves its marker, response and retirement records with conservative payload bounds of 384, 240 and 96 bytes. The bounds are checked against the widest encoding of every variant by `record_bounds_cover_maximal_encodings`. An ordinary retirement is reserved under the general control budget; an emergency retirement under the protected budget. Each follow-up consumes its own part and returns the unused remainder. A part that can no longer be used is released once. The ledger refuses a second release, and a reservation issued by another worker is refused. Reopen recomputes `used` from the frames. The runtime restores the parts that recovered lifecycles can still need before it writes their records.

Reopen plans recovery before writing. It checks the risk outcome reserve for every unanswered handoff and the session restart reserve. It encodes every response, retirement and restart record and restores their reservations. It also checks protected room for the restart record. If any check fails, reopen returns `RecoveryHeld` and writes nothing, so repeated attempts do not grow the file. [ADR 0018](../adr/0018-recovery-and-emergency-capacity.md)

A halt record is applied in memory when it is requested. Its durability is reported from the receipt of that exact ordinal. Replay restores the halt latch from a durable halt record. A process loss keeps written bytes. A power loss keeps only the synchronized prefix.


## Lot 08-C-R2 payload revision

The version 1 framing, the record kinds and the lanes are unchanged. The `fact` payload of a runtime `PrivateFact` record gains three variants ([ADR 0020](../adr/0020-funding-attribution-and-payload-revision.md)):

| Variant | Fields | Engine input |
| --- | --- | --- |
| `venue_fill` | `fill` (the `exact_fill` record), `venue_ms`, `start` (venue position before the fill, signed atoms) | `Input::VenueFill` |
| `venue_funding` | `funding` (the `exact_funding` record), `position` (venue position `szi`, signed atoms) | `Input::VenueFunding` |
| `foreign_activity` | `venue_ms` | `Input::ForeignActivity` |

Rules:

- The existing variants keep their meaning. `exact_funding` and `funding` are funding the engine is authoritative for and are applied without attribution; `exact_fill` and `fill` are executions without venue time. A record written before this lot is never read with the new rules.
- The adapter writes only `venue_fill`, `venue_funding` and `foreign_activity` for venue fills and settlements from this lot on. The simulated venue keeps writing `exact_funding`.
- A reader that predates the revision refuses a record with a new variant (`deny_unknown_fields`, "unknown variant"): it holds instead of reinterpreting. `revised_payload_variants_round_trip_and_older_readers_refuse_them` checks this against the pre-revision variant set.
- Existing journal files are neither rewritten nor migrated. `a_pre_revision_journal_replays_with_its_original_semantics` replays the committed pre-revision fixture `crates/app/tests/fixtures/runtime-wal-v1-funding.hex` (applied funding of -5 without attribution) and appends to it, keeping the original bytes as the prefix.
- Replay rebuilds the attribution timeline from the journaled inputs. A retained unattributed settlement is journaled before it is applied and is restored as the same unresolved obligation after a process loss (`forced_process_termination_around_an_unattributed_settlement`, cuts `funding_admitted`, `funding_written`, `funding_synced` and `funding_durable`).
- Admission is unchanged: a private fact is charged to the Lot 08-B4 byte ledger at its actual encoded size. The lifecycle bounds (intent, marker, response, retirement) do not apply to facts and are unchanged.
