# ADR 0015 durable execution boundary

Status: accepted for Lot 08-A offline prototypes and read-only Testnet sampling. ADR 0016 describes the Lot 08-B extension. [ADR 0016](0016-protected-execution-handoff.md)

Reuse the Lot 07 writer, order reservations and opaque simulation permits. Keep filesystem I/O in the app edge and protocol logic in the Hyperliquid adapter. Use a separate framed WAL because execution records need ordered, synchronized intent and handoff evidence. Existing market capture remains byte compatible.

Select one append and one sync per record. Embedded durable stores offer mature transactional recovery but add a storage dependency and checkpoint behaviors. A segmented log would improve rotation and bounded restart but adds multi-file publication. The current bounded journal refuses any unreadable tail and leaves repair to an explicit recovery procedure.

Record a proposed handoff before the last risk check and transport. A restart classifies a marked, unanswered handoff as uncertain. Keep unconfirmed cancellation exposure. Map Testnet account transport to diagnostic evidence until the adapter can prove the venue recovery boundary. Disable live modify because the venue contract describes cancellation and placement without proving the engine's atomic-amendment assumptions.

The alternative that promotes account agreement or a recent REST page to complete authoritative history can release unresolved financial obligations incorrectly. The node schemas are a candidate for future completeness evidence. The read-only pilot and SDK fixture tests leave this decision open. [Execution specification](../specs/08-testnet-execution.md) [Journal format](../specs/08-execution-journal.md)
