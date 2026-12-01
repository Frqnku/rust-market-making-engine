# ADR 0005 — Market capture format and Lot 02 dependencies

**Status** Accepted. Amended for Lot 02B on 2026-12-01: the human owners approved the binary capture format recommended by the [research report](../research/market-data-capture-encoding.md), and it replaced JSON Lines v1. The format is specified in [02b-binary-capture](../specs/02b-binary-capture.md) and delivered in [Lot 02B](../deliveries/02b-binary-capture.md). Corrections approved after the Lot 02B architecture review and code audit (2026-12-01): slicing-by-8 CRC-32C, qualification at the persistence boundary, transactional framing, explicit publication durability states and fixed end-reason counters; the binary format is unchanged. Amended for Lot 03 (2026-12-01): the per-side depth a capture may declare is limited to the shared book depth of 64 ([ADR 0006](0006-order-book-engine.md)); layout, schema identifiers and golden fixture are unchanged.

## Decision

1. **Capture format (Lot 02B, approved).** Market capture is schema version 2: a custom fixed-layout little-endian encoding in a checksummed binary container. A 24-byte preamble carries the magic `MMCAP\0\r\n`, container version 1, codec 1, schema ID 1001, schema version 2, checksum algorithm 1 (CRC-32C) and a CRC of the preamble. Every frame is `length:u32 | crc32c:u32 | payload`, the CRC covering the length and the payload, with payloads of at most 1 MiB. The first frame holds the run header as a JSON object; later frames hold `generation_started`, `snapshot`, `generation_ended` and `footer` records with the Lot 02 semantics. A book level is exactly 20 bytes (`price_atoms:u64`, `quantity_atoms:u64`, `order_count:u32`). `block_len` and `level_stride` allow appended fields; every other change is a new schema version.
2. **Only one format.** The binary format is the only capture format. JSON Lines v1 capture writing, reading and verification were removed. There is no compatibility layer, no format selection, no reader for v1 and no conversion. JSON Lines remains only as an offline diagnostic export (`--export-capture`) that no reader accepts as input.
3. **Integrity.** CRC-32C (Castagnoli, reflected `0x82F63B78`, initial and final XOR `0xFFFFFFFF`) in safe first-party Rust. **Amended after the Lot 02B review:** slicing-by-8 with eight static tables of 256 `u32` entries (8 KiB, compile time), replacing the initially approved single 1 KiB table processed byte by byte; same values, same format. The byte-at-a-time method remains only as a test reference and as a benchmark baseline build behind the non-default `crc32c-bytewise-baseline` feature. No dependency, no runtime algorithm selection. It detects accidental corruption and does not authenticate. Hardware CRC-32C is deferred to Lot 11 and must be justified by profiling.
4. **Persistence boundary (Lot 02B review).** The writer decodes each frame it encodes and applies the reader's qualification rules before writing it, so a published capture qualifies by construction; trusted producer invariants that leave no trace in a record (decimal text, wall-clock tolerance, deduplication, freshness) stay with the source. `append_frame` restores the buffer on any error. Publication distinguishes unpublished, published and durable, and published with directory durability not established (directory sync failed, or unavailable on Windows); the last is reported with exit status 3, never as durable.
5. **Unchanged.** The single capture owner thread, the bounded capture queue, the generation gate, record sequencing, overflow and failure semantics, the unique `.partial` file, `sync_all`, hard-link publication without overwrite, and the `MarketDataUpdate` contract.
6. **Integer encoding in JSON.** In the header frame and in the diagnostic export, `u64` values are decimal strings and `u32` values JSON integers, so a reader limited to double precision keeps every value exact.
7. **Dependencies.** Introduced in Lot 02 and listed in its delivery report with versions, licenses, MSRV and enabled features: `tokio`, `tokio-tungstenite` with `rustls-tls-webpki-roots`, `rustls` with the `ring` provider, `webpki-roots`, `ureq` with rustls, `serde`, `serde_json`, `tracing`, `tracing-subscriber`, `futures-util`, and the development-only `criterion` and `dhat`. Native TLS and the platform verifier are not enabled. Lot 02B adds no production dependency; `serde` and `serde_json` stay for the header frame, the export and the Hyperliquid protocol. `mm-app` gains the existing `dhat` as a development dependency.

## Alternatives

| Alternative | Outcome |
| --- | --- |
| Custom fixed layout in the checksummed container | **Chosen.** Measured in the research at 3.2–3.6× smaller records than JSON Lines v1 and 36–67× faster replay with a hardware CRC. No generator, no dependency, the same evolution mechanism as SBE. The cost is owning and testing each record layout. |
| Simple Binary Encoding (SBE) | Not adopted. It defines an encoding only: framing, integrity, sequencing and the verifier must still be built. The mature generator needs a JVM 17+ at build time and panics on malformed input; the Rust-native generators are 1 to 11 months old, single-maintainer, and two of three tested had correctness defects. Revisit if an external consumer needs SBE, if record types and variable-length fields multiply, or if a Rust generator with more than one maintainer and a year of releases appears. The layout mirrors SBE's block and group structure, so a later move is a codec change behind the same container. |
| JSON Lines v2 with a per-line CRC-32C | Not adopted. It closes the integrity gap alone and stays readable, but keeps the 3.6× size and most of the replay cost. |
| JSON Lines v1 (Lot 02) | Retired. Readable, but it has no corruption detection (7.5 % of single-bit flips accepted with altered content) and the slowest replay. |
| Parquet | Deferred. Strong for offline analytics, not for append-only live writes with a footer. |

## Investigation summary (2026-12-01)

Full method, data and limits are in the [research report](../research/market-data-capture-encoding.md); code and raw results are in [`studies/capture-encoding/`](../../studies/capture-encoding/), a standalone workspace outside the product graph that keeps a frozen copy of the JSON Lines v1 implementation (`src/legacy.rs`) as its baseline.

- Decode at 20 levels per side: 54.9 ns (custom), 93–207 ns (SBE), 13,989 ns (JSON Lines v1). Encode: 33 ns, 58–308 ns, 3,737 ns.
- Integrity: with a CRC-32C per record no format accepted any single-bit flip; without one a binary file accepted 64.7 %.
- Live path: capture runs on its own thread, and one flushed JSON record cost a median 5.0 µs against a snapshot every 0.52 s at best. The speed gain matters for replay volume, not live latency.
- The research measured its "safe table" CRC with an 8 KiB slicing-by-8 table (1.34 M records/s replay with owned events). The first Lot 02B implementation used one 256-entry table; the review approved slicing-by-8, and the production harness measured both builds on the same dataset ([results](../benchmarks/02b-crc32c/results/summary.md)).


## Consequences

- Capture encoding and checksums stay on the capture thread, off the feed and engine paths. The queue is bounded, and an overflow ends the run incomplete.
- Captures recorded before Lot 02B (JSON Lines v1) are no longer readable by the product. They were development data; the study keeps reading its four recorded files through its own frozen copy.
- Any change other than an appended field requires a new schema version, an amendment of this ADR, an update of the specification and a delivery report.
- A per-frame CRC detects accidental damage only. Local sequences and generations prove local ordering and completeness of the capture, not venue continuity.
- The layout is ours to keep correct: golden bytes written from the specification with an independent CRC, exhaustive bit-flip and truncation tests, and an independent decoder used in qualification are the defence against a silent offset error.
- Depth (resolved in Lot 03): the header `max_depth` is limited to `1..=64`, the shared `MAX_BOOK_DEPTH`, and the encoder and decoder refuse a side above it whatever the header says. Captures declaring more than 64 levels per side are no longer supported; none are migrated or deleted. The largest snapshot payload is 2,612 bytes.
- Deferred contract: streaming validation proves a file complete only at the footer and end of stream, and Lot 09 must not produce qualified backtesting results from a capture that did not reach them.
