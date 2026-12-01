# Lot 02B — Binary market data capture (schema version 2)

Status: implemented in `mm-app` (`crates/app/src/capture/`). It is the only capture format. The decision is recorded in [ADR 0005](../adr/0005-market-capture-and-dependencies.md), the evidence in the [research report](../research/market-data-capture-encoding.md), and the results in the [delivery report](../deliveries/02b-binary-capture.md).

## 1. Purpose and rationale

A capture is the durable, ordered record of the observations one market data session accepted: generation boundaries, validated `l2Book` snapshots and the end of the run. Replay (Lot 09) reads it many times. The format must detect damage, keep every integer exact, replay quickly and cost nothing on the feed path.

| Property | Means |
| --- | --- |
| Integrity | CRC-32C on the preamble and on every frame. The research found that JSON Lines v1 accepted 7.5 % of single-bit flips with altered content; this format rejects every single-bit flip of the tested captures (section 8). |
| Exact values | Fixed-width little-endian integers. No decimal text, no floating point. |
| Size | 852 payload bytes for a snapshot of 20 levels per side, against 3,048 bytes in JSON Lines v1. |
| Simplicity | Safe Rust, no dependency, no code generator, explicit `to_le_bytes` and `from_le_bytes` for every field. |
| Inspection | A diagnostic export to JSON Lines (section 10). It is not a capture format. |

The capture does not prove venue continuity: Hyperliquid `l2Book` carries no exchange sequence. Local generations and sequences prove local ordering and completeness only.

## 2. File structure

```text
+----------------------------+
| preamble (24 bytes)        |
+----------------------------+
| frame 1: header (JSON)     |
+----------------------------+
| frame 2 .. n: records      |  generation_started, snapshot, generation_ended
+----------------------------+
| frame n+1: footer record   |  last frame; nothing may follow it
+----------------------------+
```

Every multi-byte integer is **little-endian**. Offsets below are in bytes from the start of the enclosing unit. No field is padded or aligned, and no Rust value is ever written through its memory representation.

## 3. Preamble

| Offset | Width | Type | Field | Value in this version | Meaning |
| ---: | ---: | --- | --- | --- | --- |
| 0 | 8 | bytes | `magic` | `4D 4D 43 41 50 00 0D 0A` (`"MMCAP\0\r\n"`) | Identifies a capture. The NUL and CR LF expose text-mode transfer and line-ending conversion. |
| 8 | 2 | `u16` | `container_version` | 1 | Preamble layout and frame layout (length, CRC, payload). |
| 10 | 2 | `u16` | `codec` | 1 | Record payloads use the fixed layout of section 6. |
| 12 | 2 | `u16` | `schema_id` | 1001 | The market data capture schema. |
| 14 | 2 | `u16` | `schema_version` | 2 | Version 1 was the retired JSON Lines format. |
| 16 | 4 | `u32` | `checksum` | 1 | Algorithm of every checksum in the file: 1 = CRC-32C. |
| 20 | 4 | `u32` | `preamble_crc` | CRC-32C of bytes 0..20 | Detects damage to the identifiers. |

The reader checks, in this order: the magic (else "not a capture file"), the preamble CRC (else "preamble checksum mismatch"), then each identifier against the single value this build supports (else "unsupported *field* *value*").

## 4. Frames

| Offset | Width | Type | Field | Meaning |
| ---: | ---: | --- | --- | --- |
| 0 | 4 | `u32` | `length` | Payload bytes. At most 1,048,576 (1 MiB). |
| 4 | 4 | `u32` | `crc` | CRC-32C over the 4 `length` bytes followed by the payload. |
| 8 | `length` | bytes | `payload` | The header JSON (first frame) or one record (section 6). |

- The CRC covers the length so that a damaged length is caught by the checksum, not by a large read. The writer and reader feed the two parts to the same incremental CRC; nothing is concatenated.
- A reader validates `length` against the 1 MiB bound **before** it reads the payload or grows a buffer. The largest legitimate record is 2,612 bytes (64 levels per side, the shared book depth since Lot 03).
- The stream may end only on a frame boundary after the footer. Any byte after the footer is an error.

## 5. Header frame

The first frame holds one UTF-8 JSON object, the run metadata of Lot 02:

```json
{"kind":"header","schema_version":2,"run_id":"…","environment":"testnet",
 "started_at_unix_ms":"…","instrument":{…},"metadata":{…},"config":{…}}
```

| Rule | Detail |
| --- | --- |
| Encoding | Every `u64` is a decimal string of ASCII digits; every `u32` and `u16` a JSON integer. A double-precision reader keeps every value exact. |
| Fields | `instrument`: `instrument_id`, `venue`, `symbol`, `asset_index`, `size_decimals`, `price_scale`, `quantity_scale`. `metadata`: `source`, `fetched_at_unix_ms`, `universe_len`, `response_bytes`, `response_fingerprint` (FNV-1a 64 of the metadata response). `config`: the effective feed and queue configuration, including `max_depth`. |
| Strictness | Unknown fields are rejected at every level. `kind` must be `header`. |
| Validation | `schema_version` equals the preamble value; `environment` is `testnet`; `instrument_id` is nonzero; `price_scale` and `quantity_scale` equal the domain scales (1,000,000); `max_depth` is within 1..=64 (`mm_domain::MAX_BOOK_DEPTH`; 1..=1,024 before Lot 03, and a capture declaring more than 64 is no longer supported). The writer applies the same validation, so it cannot write a capture the reader refuses. |

The header is written once and read once, so a self-describing JSON object costs nothing measurable and keeps run metadata readable in a hex dump. It is not a JSON Lines capture: it is the payload of one checksummed frame.

## 6. Record payloads (codec 1)

Every record starts with a 4-byte prefix:

| Offset | Width | Type | Field | Meaning |
| ---: | ---: | --- | --- | --- |
| 0 | 1 | `u8` | `kind` | 1 generation started, 2 snapshot, 3 generation ended, 4 footer. Zero and 5..255 are unassigned. |
| 1 | 1 | `u8` | `level_stride` | Bytes per book level. 20 for a snapshot, 0 for every other kind. |
| 2 | 2 | `u16` | `block_len` | Bytes of the fixed block that follows the prefix. |

The fixed block starts at payload offset 4. Offsets in the tables below are relative to the start of the block; add 4 for the payload offset.

### 6.1 `generation_started` (kind 1, `block_len` 24, payload 28 bytes)

| Offset | Width | Type | Field | Meaning |
| ---: | ---: | --- | --- | --- |
| 0 | 8 | `u64` | `record_seq` | Position in the session stream, contiguous from 1. |
| 8 | 8 | `u64` | `generation` | Connection generation, contiguous from 1. |
| 16 | 8 | `u64` | `observed_mono_ns` | Session monotonic time when the source started the generation. |

### 6.2 `snapshot` (kind 2, `block_len` 48, `level_stride` 20)

| Offset | Width | Type | Field | Meaning |
| ---: | ---: | --- | --- | --- |
| 0 | 8 | `u64` | `record_seq` | As above. |
| 8 | 8 | `u64` | `generation` | Generation that accepted the snapshot. |
| 16 | 8 | `u64` | `observed_mono_ns` | Session monotonic receipt time of the message. |
| 24 | 8 | `u64` | `source_time_unix_ms` | Venue `time`, Unix milliseconds. Metadata only. |
| 32 | 8 | `u64` | `sequence` | Local snapshot sequence in the generation, from 1. |
| 40 | 4 | `u32` | `instrument_id` | Local instrument ID; equals the header. |
| 44 | 2 | `u16` | `bid_count` | Bid levels that follow. At most the header `max_depth`, itself at most 64. |
| 46 | 2 | `u16` | `ask_count` | Ask levels that follow the bids. At most the header `max_depth`, itself at most 64. |

Then `bid_count` bid levels in descending price order, then `ask_count` ask levels in ascending price order, each exactly `level_stride` bytes. Each level:

| Offset | Width | Type | Field | Meaning |
| ---: | ---: | --- | --- | --- |
| 0 | 8 | `u64` | `price_atoms` | Price in millionths of the quote currency. Nonzero. |
| 8 | 8 | `u64` | `quantity_atoms` | Size in millionths of the base unit. Nonzero. |
| 16 | 4 | `u32` | `order_count` | Orders at the level (`n`). Nonzero. |

Payload length = 4 + 48 + 20 × (`bid_count` + `ask_count`): 52 bytes for an empty book, 252 at 5 levels per side, 852 at 20 and 2,612 at 64. Empty and one-sided books are valid records.

### 6.3 `generation_ended` (kind 3, `block_len` 25, payload 29 bytes)

| Offset | Width | Type | Field | Meaning |
| ---: | ---: | --- | --- | --- |
| 0 | 8 | `u64` | `record_seq` | As above. |
| 8 | 8 | `u64` | `generation` | The open generation. |
| 16 | 8 | `u64` | `observed_mono_ns` | Session monotonic time of the end. |
| 24 | 1 | `u8` | `reason` | 1 `connect_failed`, 2 `subscribe_failed`, 3 `transport_closed`, 4 `heartbeat_timeout`, 5 `stale`, 6 `invalid_input`, 7 `market_overflow`, 8 `shutdown`. Zero and 9..255 are unassigned. |

### 6.4 `footer` (kind 4, `block_len` 8, payload 12 bytes)

| Offset | Width | Type | Field | Meaning |
| ---: | ---: | --- | --- | --- |
| 0 | 8 | `u64` | `last_record_seq` | `record_seq` of the last feed record, 0 for an empty session. |

## 7. Qualification rules

A capture qualifies only if the reader reaches a valid footer followed by the end of the stream. The reader applies every rule as it streams, so verification, export and replay reject a file at the first violation, with the frame number and byte offset.

| Layer | Rejected |
| --- | --- |
| Path | A `.partial` file name. |
| Preamble | Short stream, wrong magic, preamble CRC mismatch, any unsupported identifier. |
| Frame | Length above 1 MiB, CRC mismatch, stream ending inside a frame, missing header frame, missing footer, bytes after the footer. |
| Header | Invalid JSON, unknown or missing field, a `u64` not written as a decimal string, any validation failure of section 5. |
| Layout | Payload shorter than the prefix, unknown kind, `block_len` below the version minimum, invalid `level_stride`, payload length different from the prefix and counts, a side above `max_depth`, a zero price, quantity or order count, an unknown end reason. Counts are checked before any level is read. |
| Stream | `record_seq` not contiguous from 1 (missing, duplicated or reordered records), observation time going backwards, a generation starting while one is open or not following the previous one, a snapshot outside its generation, a non-contiguous snapshot sequence, source time going backwards inside a generation, an instrument different from the header, an unordered side, a crossed or locked book, an end record without its generation, a footer while a generation is open or with a wrong count. |

These are the Lot 02 rules, applied to the binary records; none was weakened. The header validation, the strict unknown-field check and the depth check at decode are new.

## 8. Integrity guarantees and limits

- **Detected:** every error confined to one frame's checksummed bytes that is a single bit or a burst of at most 32 bits (a property of any 32-bit CRC with a fixed extent), truncation at any byte, removed, duplicated or reordered records, trailing data. A damaged length changes the extent the CRC covers, so it is detected with probability about 1 − 2⁻³² rather than with certainty; every damaged length in the tests was rejected. The test suite flips every bit of four representative captures (5, 20 and 64 levels per side and the lifecycle stream), truncates them at every byte and applies two-byte bursts to every frame head: all are rejected.
- **Probabilistic:** larger random damage passes one frame CRC with probability about 2⁻³². It must then also pass the layout and qualification rules.
- **Not provided:** authentication. CRC-32C detects accidental corruption only. Anyone who can write the file can recompute every checksum. Captures are trusted only as far as their storage is.
- **CRC-32C parameters:** width 32, polynomial `0x1EDC6F41` (reflected `0x82F63B78`), initial value `0xFFFFFFFF`, reflected input and output, final XOR `0xFFFFFFFF`, check value `CRC32C("123456789") = 0xE3069283` (CRC-32/ISCSI in the CRC catalogue). Implemented in safe Rust by slicing-by-8: eight static tables of 256 `u32` entries (8 KiB, computed at compile time); each main iteration folds the register into the first four bytes of an 8-byte block and combines eight independent table lookups, and the remaining 0 to 7 bytes go through the first table one byte at a time. No heap allocation, no runtime algorithm selection. The byte-at-a-time method (1 KiB) exists only as a test reference and as the benchmark baseline build (`--features crc32c-bytewise-baseline`, never enabled in production); both produce identical values, and every `mm-app` test, including the unchanged golden fixture, passes in both builds. Hardware CRC-32C is deferred to Lot 11 and requires profiling evidence.

## 9. Schema evolution

| Change | Rule |
| --- | --- |
| Append fields at the end of a fixed block | Allowed without a new schema version. The writer increases `block_len`; readers skip the bytes they do not know. An appended field must not change the meaning of any existing field. A reader that needs the new field checks that `block_len` covers it. |
| Append fields at the end of a level | Allowed the same way through `level_stride` (minimum 20). |
| New record kind or end-reason code | New schema version. Older readers reject unknown codes, which fails closed. |
| Remove, reorder, resize or reinterpret a field; change a unit, scale or the header meaning; add a header field | New schema version. The header rejects unknown fields. |
| New codec, checksum algorithm or framing | New `codec`, `checksum` or `container_version` value. |

A reader accepts exactly the identifiers it implements: container 1, codec 1, schema 1001, schema version 2, checksum 1. Any other value is rejected as unsupported, and a block or level shorter than this version defines is rejected as an incompatible layout. There is no reader for schema version 1 (JSON Lines) and no conversion tool: development captures are not migrated.

## 10. Diagnostic export

`mm-app --export-capture <CAPTURE> --output <NEW.jsonl>` writes a JSON Lines rendering for people:

1. An `export` line naming the source container, codec, schema ID, schema version and checksum, with `"purpose":"diagnostic export; not a capture or replay input"`.
2. The header object, as stored.
3. One line per record (`generation_started`, `snapshot`, `generation_ended`), then the `footer`. `u64` values are decimal strings, `u32` values integers, levels `{"price_atoms","quantity_atoms","order_count"}`, end reasons by name.

The export reads through the same reader as verification, so it applies every check above. Output goes to a unique `.partial` file that is removed on any failure; the destination name appears only after the whole source qualified, and an existing file is never overwritten. No reader accepts the export as a capture (its first bytes are not the magic), and no import or conversion back to binary exists.

## 11. Writer lifecycle, ownership and failure handling

The thread, queue, gate and `.partial` lifecycle are unchanged from Lot 02.

1. The run reserves a unique `<path>.<run_id>.partial` file with `create_new` before connecting; the final name must not exist.
2. The capture owner thread (`mm-capture`) validates the header with the reader's rules, writes the preamble and header frame in one write and flushes.
3. The source enqueues each `FeedRecord` on the bounded capture queue (default 1,024) before the market queue. For each record the writer encodes the frame into its reused buffer, **decodes that frame with the reader's layout decoder and applies the reader's qualification rules** (section 11.1), and only then appends it to a 64 KiB buffered file. It flushes when the queue is momentarily empty.
4. On `Complete { last_record_seq }` it encodes the footer and applies the same rules to it (the count must match, no generation may be open), writes it, flushes, calls `sync_all`, then publishes (section 11.2).
5. Any failure (I/O, a sequence or count mismatch, a record that breaks a rule, a depth above the header limit, an oversize payload, queue overflow, abandonment) latches the feed gate, leaves the `.partial` file unpublished and makes the run incomplete. A refused record is never written. A killed process leaves only the `.partial` file.

`append_frame` is transactional: if a payload cannot be encoded or exceeds 1 MiB, the buffer is truncated back to its previous length, so no partial frame can be written.

### 11.1 Trusted producer invariants and persistence-boundary checks

| Rule | Established by | Checked again by the writer |
| --- | --- | --- |
| Exact decimal parsing of venue prices and sizes, `szDecimals`, rejection of signs, exponents and zero values in text | Source (`mm-hyperliquid`) | No: the text is not persisted. |
| Source time within the past and future tolerances of the local wall clock, deduplication, freshness | Source | No: not representable in a record. |
| Nonzero price, quantity and order count; depth at most `max_depth` and at most 64 | Source and the `ValidatedBookSnapshot` type | Yes (layout decoder). |
| Strict side order, no crossed or locked book, instrument equal to the header | Source and the `ValidatedBookSnapshot` type (book rules); source (instrument) | Yes (qualification rules, through the domain `check_book_sides`). |
| Contiguous `record_seq`; generation started before its snapshots, contiguous generations, one end per start; contiguous snapshot sequence; nondecreasing observation time; nondecreasing source time in a generation | Source state machine | Yes (qualification rules). |
| Footer count equal to the records written, no open generation | Source completion message | Yes (qualification rules). |

The first two rows are trusted producer invariants. Since Lot 03 the book rows are also carried by the event type: a `FeedRecord` cannot hold a disordered, crossed, zero-field or over-deep book, so these writer checks are unreachable from typed input; they stay, and the reader keeps applying them to files written by anything else. Every rule a reader enforces is enforced at the persistence boundary by the same code (`qualify.rs`, `layout.rs`), so a published capture qualifies by construction and a producer defect fails the run instead of publishing an unreadable file. The check costs no allocation: decoded sides go to buffers reserved at `max_depth` when the writer starts.

### 11.2 Publication and durability

Publication links the synced `.partial` file to the requested name with a hard link, which fails if the name exists (no overwrite, even of a file created during the run), removes the `.partial` name, then syncs the parent directory.

| State | Meaning | Reported as |
| --- | --- | --- |
| Unpublished | The link was not created. Only the `.partial` file exists, and it never qualifies. | Capture error; `result: INCOMPLETE`, exit status 1. |
| Published, durable | Link created and the parent directory synced afterwards. | `durability: durable (file and directory entry synced)`; `result: COMPLETE`, exit status 0. |
| Published, directory durability uncertain | Link created and file contents synced, but the directory entry was not confirmed durable: the directory sync failed (`DirectorySync::Failed`), or the platform offers no directory sync through the standard library (`DirectorySync::Unsupported`, Windows). A crash may lose the name. | `durability: file synced; directory entry durability not established (…)`; `result: COMPLETE, DURABILITY NOT ESTABLISHED`, exit status 3. |

Once the link exists the capture is published whatever happens next, so later failures are reported in the publication outcome instead of as an error that would deny a visible file. If the `.partial` name cannot be removed, the report says so; that name never qualifies. The diagnostic export uses the same publication and reports the same states.

## 12. Buffers and allocation

| Component | Buffers | Steady-state heap allocations |
| --- | --- | --- |
| Writer | One frame `Vec` reserved at start for the largest snapshot the header allows; bid and ask `Vec<BookLevel>` reserved at `max_depth` for the boundary check; a 64 KiB `BufWriter`. | 0 per record, measured with `dhat` over 2,000 snapshots and 16 generation records covering every end reason. |
| CRC-32C | Eight static tables, 8 KiB, computed at compile time. | 0. |
| Reader | A 64 KiB `BufReader` (file input), a payload `Vec` that grows once to the largest frame (bounded by 1 MiB), bid and ask `Vec<BookLevel>` reserved at `max_depth` from the header. Decoded records borrow these buffers. End reasons are counted in a fixed array of eight counters indexed by an explicit mapping, not a map. | 0 per record, including the first occurrence of every end reason. Construction: 19 blocks, 13,356 bytes (header strings and buffers). |
| Replay event | `Record::to_feed_record` builds the owned `FeedRecord` the engine contract requires: one `Arc<MarketDataUpdate>` and one exactly sized `Vec` per nonempty side. | 3 blocks, 1,064 bytes at 20 levels per side. Measured separately from decoding. |

Peak replay heap is 73,245 bytes for captures of 1,004 and 10,040 records alike, and at most one 1 MiB payload buffer when a frame declares the maximum length. A frame declaring more than 1 MiB is refused before any buffer grows.

### 12.1 Contracts deferred to later lots

- **Depth (resolved in Lot 03).** Feed, header and codec share `MAX_BOOK_DEPTH = 64`: the header accepts 1..=64, and the encoder and decoder refuse a side above `min(max_depth, 64)` before reading any level. Nothing is truncated. Captures declaring a deeper `max_depth` fail header validation; existing files are not migrated or deleted. See [ADR 0006](../adr/0006-order-book-engine.md).
- **Whole-file completeness (Lot 09).** The reader validates each record as it streams, but a file is complete only once the footer and the end of the stream are validated. A later frame can still be damaged or missing. Lot 09 must not report qualified backtesting results from a capture whose reader did not reach a valid footer, for example by computing results only after `CaptureReader::finish`-equivalent completion or by discarding them on any reader error.

## 13. Worked example

The golden fixture `crates/app/tests/fixtures/golden-v2.mmcap` (1,311 bytes) holds the six-record test stream. Its first bytes:

```text
preamble   4d 4d 43 41 50 00 0d 0a  01 00  01 00  e9 03  02 00  01 00 00 00  16 63 a7 07
           magic                    cont.  codec  1001   v2     crc32c       preamble CRC
frame 1    69 03 00 00  7d 7c e7 de  {"kind":"header",...}           873-byte JSON header
frame 2    1c 00 00 00  c7 53 34 c3                                  length 28, CRC
           01 00 18 00                                               kind 1, stride 0, block 24
           01 00 00 00 00 00 00 00                                   record_seq 1
           01 00 00 00 00 00 00 00                                   generation 1
           0a 00 00 00 00 00 00 00                                   observed_mono_ns 10
frame 3    70 00 00 00  88 ae 8a 1b                                  length 112, CRC
           02 14 30 00                                               kind 2, stride 20, block 48
           02 00 … 01 00 … 14 00 … 01 50 5c 18 a3 01 00 00 01 00 …   record_seq 2, generation 1,
                                                                     observed 20, source time
                                                                     1,800,000,000,001, sequence 1
           01 00 00 00  02 00  01 00                                 instrument 1, 2 bids, 1 ask
           00 e1 f5 05 00 00 00 00  ff ff ff ff ff ff ff ff  ff ff ff ff
                                                                     bid 0: price 100,000,000,
                                                                     quantity u64::MAX, count u32::MAX
…
frame 8    0c 00 00 00  cb da e9 3d  04 00 08 00  06 00 00 00 00 00 00 00
                                                                     footer, last_record_seq 6
```

The test `the_writer_produces_the_specified_golden_bytes` rebuilds this file field by field from the tables above with an independent bit-at-a-time CRC, and requires the writer output, the rebuilt bytes and the committed file to be identical.

## 14. Commands

```sh
cargo run --locked -p mm-app -- --symbol BTC --capture ./btc-testnet.mmcap
cargo run --locked -p mm-app -- --verify-capture ./btc-testnet.mmcap
cargo run --locked -p mm-app -- --export-capture ./btc-testnet.mmcap --output ./btc-testnet.jsonl
```

Exit status: 0 capture complete and durable, capture qualified, or export complete and durable; 1 failed, incomplete, not qualified or not exported; 2 invalid usage; 3 published but the directory entry was not confirmed durable (always the case on Windows, section 11.2).
