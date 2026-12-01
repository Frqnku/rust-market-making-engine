# Lot 02B delivery — Binary market data capture

**Verdict** GO for human qualification. The approved binary format is the only capture format. The corrections approved after the architecture review and code audit are implemented: slicing-by-8 CRC-32C, transactional framing, qualification at the persistence boundary, explicit publication durability states, and fixed end-reason counters. The binary format did not change. Every gate passes on Windows and Linux (WSL), and the final benchmarks ran after the last production code change. Live Testnet captures on both platforms qualify, export, match an independent decoder and reject deliberate damage. The Windows Ctrl-C test now passes. Lot 03 has not started.

## 1. Executive summary

| Item | Result |
| --- | --- |
| Format | Schema version 2: 24-byte preamble, frames of length, CRC-32C and payload, JSON header frame, fixed little-endian records, 20-byte levels. [Specification](../specs/02b-binary-capture.md). Unchanged by the corrections; the golden fixture is unmodified. |
| CRC-32C | Slicing-by-8 in safe Rust, eight compile-time tables (8 KiB). 4.16× faster than the byte-at-a-time method at 20 levels (368 against 1,529 ns per 852 bytes), same values: every `mm-app` test passes in both builds, and both write byte-identical 172 MB captures. |
| Replay | Validating replay of 200,040 records: 1,729,630 records/s (slicing-by-8) against 588,655 (byte-at-a-time, same harness, 2.94×) and 74,354 (JSON Lines v1 verifier, 23×). With owned engine events: 1,447,310 against 548,570 and 74,228. |
| Writer | Decodes each frame it encodes and applies the reader's qualification rules before writing it. An unclosed generation, an invalid transition, a sequence or count mismatch, a disordered book or a zero quantity fails the run and is never published. |
| Publication | Three states: unpublished; published and durable (exit 0); published with directory durability not established (exit 3: directory sync failed, or unavailable on Windows). Never reported as durable without a directory sync. |
| Allocations | Zero per record in steady state for the encoder, CRC, checked decoder, reader (including the first occurrence of each of the eight end reasons) and writer (including its qualification). Owned engine events: 3 blocks, 1,064 bytes at 20 levels per side. |
| Integrity | Every truncation point (14,764) and every single-bit flip (118,112) of four representative captures is rejected without a panic. |
| Tests | 190 pass on Windows and Linux, 1 maintenance test ignored (147 before the lot, 177 before the corrections). The 75 `mm-app` tests also pass in the byte-at-a-time baseline build. |
| Live | Windows and Linux 90 s standard-feed captures: qualified, exported, every value equal to the independent decoder, 13 damaged copies each rejected. Windows Ctrl-C, Linux SIGINT: clean stop and qualified capture. Hard kill: nothing published. |
| Dependencies | None added or removed. The lockfile still holds 142 packages; its only change in the lot is `dhat` in `mm-app`'s development dependencies. |

## 2. Scope

In scope: the capture writer, reader, verifier, CLI, tests, benchmarks and documentation of Lot 02, migrated to the approved format; removal of the JSON Lines capture; an offline JSON Lines diagnostic export; the study kept reproducible; the corrections of the review (section 3).

Unchanged by design: the binary format, the engine contracts (`MarketDataUpdate`, `FeedRecord`, `CaptureMessage`), feed subscription and validation, the generation gate, queue capacities and overflow policy, the capture owner thread and `.partial` publication. The execution journal is not yet built. Lot 03 has not started.

## 3. Corrections after the review

| # | Correction | Implementation | Regression tests |
| --- | --- | --- | --- |
| 1 | CRC-32C slicing-by-8 | `crc32c.rs`: `TABLES: [[u32; 256]; 8]` built by a `const fn`; main loop over `as_chunks::<8>()`; tail through `TABLES[0]`. The incremental `Crc32c` API is unchanged. The byte-at-a-time function remains only for tests and for the benchmark baseline build (non-default feature `crc32c-bytewise-baseline`; compile-time, never in production). | Seven known-answer vectors against slicing, byte-at-a-time and bitwise; table construction; every length 0..=4,096; offsets 0..16; every split point of 852- and 2,612-byte messages; three-part and per-byte updates with empty updates; 2,000 random messages against the bitwise reference; the unchanged golden fixture in both builds. |
| 2 | Transactional `append_frame` | On an encoder error or a payload above 1 MiB, `out.truncate(start)`: earlier bytes unchanged, no partial frame, no allocation or copy. | Encoder failure after a partial payload, 1 MiB + 1 byte payload, exact 1 MiB payload, with capacity unchanged. |
| 3 | Writer completeness | New `qualify.rs` holds the qualification rules once. The writer decodes the frame it just encoded (`layout::decode_record`, reused buffers) and applies `Qualifier::apply` before writing it; the footer goes through the same rules. Producer invariants and boundary checks are listed in [specification 11.1](../specs/02b-binary-capture.md#111-trusted-producer-invariants-and-persistence-boundary-checks). | Nine invalid transitions (generation start before end, skipped generation, end without or of another generation, snapshot outside or of another generation, sequence gap, time going backwards), premature completion (mock and real file), completion counts below and above, a backward `record_seq`, five disordered books, a zero quantity. Each is refused by the writer (nothing published, gate latched, refused frame not written) and, assembled without the writer, by the reader with the same rule. |
| 4 | Publication semantics | `CaptureSink::publish() -> io::Result<Publication>`: an error means unpublished; `Ok` carries `DirectorySync::{Synced, Unsupported, Failed}` and `partial_left`. Publication steps (link, remove, sync) run through an internal trait so each stage can fail in tests. The session report and the export print the durability; exit status 3 for "published, durability not established". | Link failure (no later step runs), partial removal failure, directory sync failure and unsupported sync on injected steps; a failed directory sync through the writer (published, not durable, capture qualifies); real publication reports `Synced` on Linux and `Unsupported` on Windows; CLI exit status per platform. |
| 5 | Fixed end-reason counters | `EndReasonCounts([u64; 8])` indexed by an explicit `match` (`slot`), not by discriminants; `iter()` in name order; `Debug` prints the same `{"shutdown": 1}` map as before. | Slot bijection and name order; printing; allocation test over a stream with all eight reasons. |
| 6 | Benchmark methodology | Both CRC builds in the production harness, interleaved independent processes, identical everything else; raw results and environment in [`docs/benchmarks/02b-crc32c/`](../benchmarks/02b-crc32c/), with the run script. | Byte identity of the two builds' captures, checked by the script. |
| 7 | Deferred contracts | Documented in the specification (12.1), ADR 0005 and the roadmap (Lots 03 and 09), and in the reader's module documentation. | — |
| — | Reader error latch (first round) | After any error `next_record` returns `Stopped`. | `a_reader_cannot_continue_past_a_rejected_record`. |

## 4. Implementation

All code is in `crates/app/src/capture/`, safe Rust under the workspace `unsafe_code = "forbid"` lint.

| Module | Responsibility |
| --- | --- |
| `crc32c.rs` | CRC-32C slicing-by-8 (8 KiB compile-time tables), incremental `Crc32c { update, finish }`, `checksum`, `IMPLEMENTATION` name for benchmark reports. |
| `container.rs` | Preamble, `check_preamble`, transactional `append_frame`, `read_frame` (length bounded before any read or growth; CRC fed with the length bytes then the payload). |
| `layout.rs` | Record payload codec: `encode_feed_record`, `encode_footer`, `decode_record`, typed errors, `Record`/`SnapshotRecord` borrowing reused level buffers, `Record::to_feed_record()`. |
| `header.rs` | Strict JSON header and its validation, shared by writer and reader. |
| `qualify.rs` | The qualification rules (`Qualifier`), `CaptureSummary` and `EndReasonCounts`; used by the reader and the writer. |
| `reader.rs` | `CaptureReader`: streaming, all checks, first error latched; `verify_capture`, `verify_stream`, `VerifyError` with frame number and byte offset. |
| `writer.rs` | `CaptureWriter` (encode, boundary qualification, write, footer, sync, publish), `CaptureFile`, `CaptureSink`, `Publication`, `DirectorySync`, `CaptureStats`. |
| `export.rs` | JSON Lines diagnostic export through `CaptureReader`, published only after full qualification, with the same publication report. |

CLI: `--capture`, `--verify-capture`, `--export-capture <PATH> --output <PATH>`. Exit status: 0 complete and durable (or qualified); 1 failed, incomplete, not qualified or not exported; 2 invalid usage; 3 published but the directory entry was not confirmed durable.

## 5. Architecture and data flow

```text
Hyperliquid WS ─▶ mm-hyperliquid source ──(bounded market queue)──▶ consumer / engine
                        │  producer invariants: decimals, order, crossing, depth,
                        │  time tolerances, dedup, freshness
                        └──(bounded capture queue, Arc<MarketDataUpdate>)──▶ mm-capture thread
                                                       encode frame in reused Vec (transactional)
                                                       CRC-32C slicing-by-8 (length ‖ payload)
                                                       decode own frame ─▶ qualification rules
                                                       (refused ⇒ run fails, nothing written)
                                                                              ▼
                                              BufWriter 64 KiB ─▶ <name>.<run>.partial
                         footer (same rules), flush, sync_all, hard link ─▶ <name>, directory sync
                                              ─▶ durable │ durability not established │ unpublished

<name> ─▶ preamble ─▶ header ─▶ frames: length bound ─▶ CRC ─▶ layout ─▶ same rules ─▶ Record<'_>
          ├─ --verify-capture   ├─ --export-capture (.partial, published after the footer)
          └─ replay (Lot 09): complete only at footer + end of stream
```

The feed thread's work is unchanged: it shares the same `Arc` with the capture queue. Encoding, checksums and the boundary check run only on the capture thread.

## 6. Format summary

See the [specification](../specs/02b-binary-capture.md) for every field's offset, width, type, meaning and byte order. Preamble 24 bytes; frame head 8 bytes (`length:u32`, `crc32c:u32` over length and payload; payload ≤ 1 MiB); header JSON; `generation_started` 28 bytes; `snapshot` 52 + 20 per level (252 / 852 / 2,612 at 5 / 20 / 64 per side); `generation_ended` 29; `footer` 12. Fields may be appended at the end of a block or a level; any other change needs a new schema version.

## 7. Files

**Added**: `crates/app/src/capture/{container,crc32c,header,layout,qualify,export}.rs`; `crates/app/tests/{format,integrity,export,allocations}.rs`; `crates/app/tests/fixtures/golden-v2.mmcap`; `crates/app/benches/capture.rs`; `tools/capture_crosscheck.py`, `tools/capture_corrupt.py`; `docs/specs/02b-binary-capture.md`; `docs/benchmarks/02b-crc32c/` (`run.sh`, `summarize.py`, `README.md`, `results/`); this report; `studies/capture-encoding/src/legacy.rs`.

**Modified**: `crates/app/src/capture/{mod,reader,writer}.rs`; `crates/app/src/{cli,main,session}.rs`; `crates/app/tests/{capture,binary,session}.rs` and `tests/common/mod.rs`; `crates/app/Cargo.toml` (dev-dependency `dhat`, bench target, `crc32c-bytewise-baseline` feature); `Cargo.lock` (one dependency edge); `.gitattributes`; `README.md`, `ARCHITECTURE.md`, `ROADMAP.md`, ADR 0005, `docs/specs/{02-market-data,ports,03-order-book}.md`, `docs/{testing,security,glossary}.md`, the research report status, a note in the Lot 02 delivery; the study's imports, `CaptureSink` implementations, `README.md` and comments.

**Removed**: `crates/app/src/capture/format.rs` (JSON Lines record types).

## 8. Legacy removal audit

| Legacy element | Status |
| --- | --- |
| JSON Lines record schema (`Line`, `Levels`, `LevelRecord`) | Removed. `text_u64` remains only for the header JSON and the export. |
| JSON Lines writer, reader and verifier | Replaced by frame encoding and `CaptureReader`. |
| Format selection | None existed, none added. The CRC feature selects an implementation of the same checksum, not a format. |
| Tests and documentation | Replaced; no document presents JSON Lines as a capture format. |
| User captures | None deleted. |

Only one production capture format remains; the export is rejected by every reader ("not a capture file").

## 9. Dependency audit

No production dependency was added or removed. `serde` and `serde_json` remain for the header frame, the export and the venue protocol. `dhat 0.3.3` (MIT OR Apache-2.0, already a workspace development dependency) is a development dependency of `mm-app`. The `crc32c-bytewise-baseline` feature adds no dependency. `Cargo.lock` differs from Lot 02 only by `"dhat"` in `mm-app`'s list; 142 packages; the study lockfile is unchanged.

## 10. Decisions and trade-offs

- **8 KiB of tables for 3–4× less CRC time.** The tables are static, compile-time and read-only; they add 3,672 bytes to the release binary (19,050,752 against 19,047,080) and nothing to the heap or to peak RSS (2,304 KiB in both builds). The 8 KiB fit in the 48 KiB L1 data cache of a core here; under heavy cache pressure the gain could shrink, which this benchmark does not measure.
- **Baseline as a compile-time feature.** Comparing the CRC inside the production reader and writer requires the production code to run with the other CRC. A non-default feature does that without runtime selection and without a second copy of the reader. Risk: someone enables it; it is named as a baseline, documented, and changes only speed.
- **Re-checking producer invariants at persistence.** The writer decodes and qualifies its own frames: one checked decode (60 ns mean at 20 levels, section 11.2) plus the rule checks, which were not timed separately; the saturated capture figures include both. In exchange "published ⇒ qualifies" holds even if the source or the encoder has a defect, and the rules exist once.
- **Windows exit status 3.** The standard library offers no directory sync on Windows, so a Windows capture is reported as published with directory durability not established, exit status 3. This is a visible change for Windows users; it is the honest report. Opening the directory with backup semantics and calling `FlushFileBuffers` is possible in safe Rust but its effect on directory entries is not documented by Microsoft, so it was not adopted.
- **Publication errors after the link are reported, not returned.** Once the name exists, returning an error would deny a visible file. The outcome carries the failure instead.
- **Encoder style** is unchanged (fields appended one by one); it is 17–19 % of the framed encode cost now that the CRC is faster.

## 11. Performance

### 11.1 Environment and method

Raw files, script and environment: [`docs/benchmarks/02b-crc32c/`](../benchmarks/02b-crc32c/). Windows 11 Home 10.0.26300, Intel Core i9-12950HX (16 cores, 24 threads), power plan Silent; WSL 2, Ubuntu 22.04.5, kernel 6.6.87.2, Rust 1.91.1, workspace release profile (`debug = "line-tables-only"`, no LTO), clocksource `tsc`, data on ext4, every process pinned to logical CPU 2. Started 2026-12-01 21:22:55 UTC, after the last production code change.

The production harness (`crates/app/benches/capture.rs`) was built twice from the same source; only `Crc32c::update` differs. Five runs per build, the build order alternating between runs. Codec: 4,096 distinct snapshots per depth (study generator and seeds), 20,000 warm-up operations, 100,000 timed individually (nearest-rank percentiles, timer cost 15 ns at p50 included), 100,000 under one timer (mean). End to end: 200,000 snapshots (20 levels per side, a generation every 10,000; 200,040 records) through the production `CaptureWriter` and `CaptureFile` with a pre-filled queue; the live path (encode, frame and write with a flush per record); replay through `CaptureReader` (read only, validate, validate + owned events), 3 passes after a warm-up pass. Medians across runs; ranges of run values in parentheses. The JSON Lines baseline was measured right after, with the study's frozen Lot 02 code, 3 runs.

Note: the `flushed` mode times encode, frame and write with flush per record using the public functions, without the writer's boundary check; `capture` runs the full writer.

### 11.2 CRC and codec, nanoseconds per operation

| Operation | Depth | Slicing-by-8 p50 / p99 / p99.9 | Mean (range) | Byte-at-a-time p50 / p99 / p99.9 | Mean (range) | Ratio of means |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| CRC-32C of the payload | 5 | 154 / 175 / 195 | 108.0 (102.3–117.7) | 463 / 548 / 1,600 | 404.2 (380.4–536.0) | 3.74× |
| CRC-32C of the payload | 20 | 454 / 539 / 1,309 | 367.9 (338.3–400.3) | 1,398 / 1,727 / 9,242 | 1,529.1 (1,392.5–1,770.2) | 4.16× |
| CRC-32C of the payload | 64 | 1,153 / 1,427 / 10,138 | 1,166.7 (1,141.5–1,690.4) | 4,593 / 6,689 / 28,341 | 4,760.7 (4,520.9–5,034.4) | 4.08× |
| Framed encode | 5 | 172 / 216 / 414 | 160.9 (138.1–178.4) | 500 / 563 / 1,843 | 481.6 (451.7–617.6) | 2.99× |
| Framed encode | 20 | 517 / 651 / 2,658 | 489.2 (443.7–563.5) | 1,659 / 2,028 / 12,539 | 1,596.7 (1,508.6–1,772.9) | 3.26× |
| Framed encode | 64 | 1,564 / 1,899 / 10,302 | 1,503.2 (1,483.6–3,927.6) | 4,841 / 8,447 / 29,213 | 5,098.7 (4,947.4–5,286.9) | 3.39× |
| Framed decode (CRC + checked decode) | 5 | 194 / 233 / 358 | 162.1 (142.3–176.4) | 485 / 578 / 1,819 | 482.3 (438.4–571.0) | 2.98× |
| Framed decode | 20 | 522 / 660 / 2,458 | 499.8 (468.3–610.2) | 1,512 / 1,846 / 10,373 | 1,621.1 (1,496.5–1,846.1) | 3.24× |
| Framed decode | 64 | 1,471 / 1,742 / 11,045 | 1,441.7 (1,376.2–3,796.2) | 4,729 / 7,502 / 28,351 | 5,061.0 (4,934.8–5,731.5) | 3.51× |
| Framed decode + owned event | 20 | 554 / 708 / 3,457 | 551.9 (501.4–566.8) | 1,704 / 2,340 / 10,515 | 1,716.4 (1,563.8–2,113.4) | 3.11× |

p95 values and the unframed encode, decode and owned-event rows (unaffected by the CRC: ratios 0.85–1.25 within run noise) are in [`results/summary.md`](../benchmarks/02b-crc32c/results/summary.md). At 20 levels the CRC is now about 75 % of the framed cost (368 of 490–500 ns) instead of about 95 %.

### 11.3 End to end, 200,000 snapshots

| Measurement | Slicing-by-8 | Byte-at-a-time | JSON Lines v1 |
| --- | ---: | ---: | ---: |
| File bytes | 172,002,385 | 172,002,385 (identical file) | 609,691,514 |
| Saturated capture, ms before `sync_all` | 215 (207–530) | 431 (413–435) | 1,203 (1,015–1,229) |
| `sync_all` ms | 79 (57–232) | 82 (59–206) | 229 (179–230) |
| Saturated capture, records/s (total) | 490,009 (328,656–748,463) | 395,477 (314,284–417,787) | 142,034 (139,625–160,718) |
| Live path per record p50 / p99 / p99.9 ns | 968 / 3,086 / 10,867 | 2,077 / 4,727 / 22,026 | — |
| Validating replay, records/s | 1,729,630 (654,782–1,782,333) | 588,655 (554,022–610,264) | 74,354 (71,084–75,485) |
| Replay with owned events, records/s | 1,447,310 (1,241,479–1,530,878) | 548,570 (464,404–574,074) | 74,228 (72,630–75,132) |
| Peak RSS during replay | 2,304 KiB | 2,304 KiB | 2,304 KiB |

The research reference (about 1.34 M records/s with owned events) is matched: 1.45 M. Against the first Lot 02B implementation measured in the same harness, validating replay is 2.94× and owned-event replay 2.64× faster; against JSON Lines v1, 23× and 19.5×. No claim is made about live trading latency: capture runs on its own thread, and the live smoke shows a record write p50 of at most 4.1 µs (Linux) against a snapshot every 5.2 s.

### 11.4 Allocations (`dhat`, `crates/app/tests/allocations.rs`, both builds identical)

| Operation | Blocks | Bytes |
| --- | ---: | ---: |
| Framed encode of 2,000 snapshots into a reused buffer | 0 | 0 |
| CRC-32C, 2,000 times | 0 | 0 |
| Frame read + checked decode, 2,000 times | 0 | 0 |
| `CaptureReader` over 2,016 records ending generations with all eight reasons | 0 | 0 |
| `CaptureReader` construction (header strings, buffers) | 19 | 13,356 |
| `CaptureWriter::run` with boundary qualification, 2,000 snapshots, 16 generation records, all eight reasons | 0 | 0 |
| Owned engine event per 20-level snapshot | 3 | 1,064 |
| Replay peak heap, 1,004- and 10,040-record files | — | 73,245 (identical) |
| Peak heap, frame declaring 1 MiB (truncated) | — | 1,051,692 |
| Frame declaring 4 GiB | refused before allocation | — |

### 11.5 Limits and variance

- One virtualized laptop on a "Silent" power plan. The slowest run of several operations was 2–2.6× its median (for example slicing-by-8 framed encode at 64 levels: 1,484–3,928 ns, validating replay 0.65–1.78 M records/s). Ratios of medians above 2.5× are consistent across runs; small differences (the unframed codec rows) are noise.
- The load average was 5.8 when measurements began, from the two builds that preceded them; it decayed during the first run. Runs alternated build order, so this affects both builds.
- Warm page cache; no cold cache, bare metal, soak, contention or hardware counters (WSL exposes no PMU).
- The JSON Lines baseline ran 8 minutes after the CRC campaign, not interleaved with it.
- Results of the first Lot 02B report (before the corrections) are superseded by these.

## 12. Manual verification from a clean clone

Prerequisites: the toolchain in [README](../../README.md); network access to public Hyperliquid Testnet for steps 3–7; Python 3 for steps 5, 6 and 9.

| Step | Command | Expected |
| --- | --- | --- |
| 1 | `cargo fmt --all -- --check`; `cargo check --workspace --all-targets --locked`; `cargo clippy --workspace --all-targets --locked -- -D warnings`; `cargo test --workspace --locked`; `cargo build --workspace --release --locked` | All exit 0; 190 tests pass, 1 ignored. |
| 2 | `cargo clippy -p mm-app --all-targets --locked --features crc32c-bytewise-baseline -- -D warnings`; `cargo test -p mm-app --locked --features crc32c-bytewise-baseline` | Exit 0; 75 pass, 1 ignored: the baseline CRC gives the same values. |
| 3 | `cargo run --release --locked -p mm-app -- --symbol BTC --capture ./btc.mmcap --run-seconds 60` | About 11 snapshots, `capture queue peak: 1`. Linux: `durability: durable …`, `result: COMPLETE`, exit 0. Windows: `durability: file synced; directory entry durability not established (no directory sync on this platform)`, `result: COMPLETE, DURABILITY NOT ESTABLISHED`, exit 3. |
| 4 | `cargo run --release --locked -p mm-app -- --verify-capture ./btc.mmcap` | `QUALIFIED`, `container 1 codec 1 schema 1001 v2 checksum crc32c`, depth `(20, 20)`, `{"shutdown": 1}`, exit 0. |
| 5 | `… --export-capture ./btc.mmcap --output ./btc.jsonl`, then `python3 tools/capture_crosscheck.py ./btc.mmcap ./btc.jsonl` | `EXPORTED …` with the durability line (exit 0 Linux, 3 Windows); then `EQUAL …, header and all CRCs verified`. |
| 6 | `python3 tools/capture_corrupt.py ./btc.mmcap ./damaged`, then `--verify-capture` on each `./damaged/*.mmcap` | Each: `NOT QUALIFIED`, exit 1, naming the frame and byte offset. |
| 7 | Start step 3 without `--run-seconds`; after 15 s press Ctrl-C (or `kill -INT`) | `stop signal received`, a published capture that qualifies. Killing the process instead (`kill -KILL`, Task Manager) leaves only a `.partial` file, refused by `--verify-capture`; a renamed copy fails with "capture has no footer and is incomplete". |
| 8 | `cargo test -p mm-app --locked --test allocations -- --nocapture` | Prints the replay peak, the 1 MiB bound, "reader construction: 19 blocks, 13356 bytes; per record: 0", "3 blocks and 1064 bytes per snapshot". |
| 9 | `docs/benchmarks/02b-crc32c/run.sh` (Linux or WSL) | `results/` rewritten, `identity.txt` reports byte-identical captures, `summary.md` with ratios near those of section 11. |

## 13. Automated results (final, after the last code change)

| Platform | fmt | check | clippy | clippy, baseline build | test | test, baseline build | release build |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Windows 11, MSVC, Rust 1.91.1 (21:24 UTC) | pass | pass | pass | pass | 190 passed, 0 failed, 1 ignored | 75 passed, 0 failed, 1 ignored | pass |
| Ubuntu 22.04.5 on WSL 2, Rust 1.91.1 (21:28 UTC) | pass | pass | pass | pass | 190 passed, 0 failed, 1 ignored | 75 passed, 0 failed, 1 ignored | pass |

`mm-app` test binaries: unit 17 (CRC 6, container 1, qualification 2, publication 2, CLI 5, consumer 1), `allocations` 1, `binary` 5, `capture` 20, `consumer` 3, `export` 5, `format` 14 (+1 ignored maintenance test `regenerate_golden_fixture`), `integrity` 3 (14,764 truncations and 118,112 bit flips), `session` 7. Other crates: 115, unchanged. Study: fmt and Clippy clean, 16 tests pass on Windows.

## 14. Live Testnet qualification (2026-12-01, public data, no credentials, final release builds)

| Item | Windows | Linux (WSL) |
| --- | --- | --- |
| 90 s capture, standard feed | 20 records, 18 snapshots, 16,526 bytes, queue peak 1, 0 reconnects, 0 malformed | 21 records, 19 snapshots, 17,387 bytes, same counters |
| Result and exit status | `COMPLETE, DURABILITY NOT ESTABLISHED`, exit 3 | `COMPLETE`, durable, exit 0 |
| Capture record write (session histogram) | p50 ≤ 6.1 µs, p99 ≤ 11.5 µs | p50 ≤ 4.1 µs, p99 ≤ 18.4 µs |
| Receipt to publication | p50 ≤ 49 µs | p50 ≤ 57 µs |
| `--verify-capture` | QUALIFIED, depth (20, 20) | QUALIFIED, depth (20, 20) |
| `--export-capture` | 54,776 bytes, exit 3 (durability) | 57,773 bytes, exit 0 |
| Independent decoder against export | EQUAL, 2,268 snapshot values, all CRCs | EQUAL, 2,394 snapshot values, all CRCs |
| 13 damaged copies | 13 NOT QUALIFIED | 13 NOT QUALIFIED |
| Clean stop by signal | **Ctrl-C (real `CTRL_C_EVENT`) after 20 s**: "stop signal received", 7 records, 5 snapshots, published, QUALIFIED, exit 3 | SIGINT after 15 s: 6 records, 4 snapshots, durable, QUALIFIED, exit 0 |
| Hard kill | after 20 s: only `.partial`; refused; renamed copy "no footer" | after 15 s: same |

The Windows Ctrl-C was delivered by a helper process that attaches to the capture's own console (`AttachConsole`, `GenerateConsoleCtrlEvent`); the script is in the session scratchpad (`ctrlc.ps1`) and is not part of the repository. Raw outputs are in the session scratchpad (`live2/`).

## 15. Security and integrity guarantees

- Every capture is untrusted input: lengths are bounded before any read or allocation, no input can panic (random payloads and files, every truncation, every bit flip tested) or allocate without bound (peak heap measured).
- CRC-32C on the preamble and every frame; every single-bit error and every burst up to 32 bits that leaves a frame's length intact is detected by construction; anything else escapes one frame CRC with probability about 2⁻³² and must still pass the layout and sequence rules. Every tested case was rejected.
- No authentication: anyone who can write a capture can recompute the CRC ([security](../security.md)).
- Fail closed: unknown identifiers, shorter layouts, trailing bytes rejected; the reader stops at its first error; the writer refuses any record a reader would refuse and never publishes an unclosed or inconsistent capture; the export publishes nothing from an invalid source; durability is never claimed without a directory sync.
- No `unsafe`, `transmute` or struct-memory serialization in `crates/`.

## 16. Deferred contracts and known limits

- **Lot 03, depth.** The format and feed configuration accept up to 1,024 levels per side; the approved Order Book Engine capacity is 64. Lot 03 must reconcile them explicitly (refuse or fail on deeper snapshots, or raise the capacity) and never truncate silently.
- **Lot 09, completeness.** Streaming validation proves a file complete only at a valid footer followed by the end of the stream. Lot 09 must not produce qualified backtesting results from a capture that did not reach it.
- Windows captures always report directory durability not established (exit 3).
- Captures made before Lot 02B cannot be read (by decision). A capture proves local completeness, not venue continuity.
- No soak; hosted CI has not run; 90 s live captures per platform.

## 17. Technical debt

- Hardware CRC-32C remains for Lot 11, if profiling of a real replay workload asks for it.
- The encoder appends field by field; the study's pre-sized writer encoded a 20-level snapshot about 60 ns faster in an earlier session.
- `CaptureFile` serves captures and exports; rename it if a third use appears.
- The cross-check and the Ctrl-C helper are scripts outside Rust; a Rust example would remove the Python prerequisite.
- Hosted CI does not run the release build, the baseline build or the benchmarks.

## 18. Knowledge transfer

- **Slicing-by-8.** A reflected CRC processes one byte per step: `crc = T0[(crc ^ b) & 0xFF] ^ (crc >> 8)`, a chain of dependent table loads. Slicing-by-8 precomputes `Tk[b]`, the remainder of byte `b` followed by `k` zero bytes. For an 8-byte block it XORs the register into the first four bytes, then XORs eight lookups `T7[x0] … T4[x3] ^ T3[b4] … T0[b7]`. The lookups are independent, so the CPU overlaps them. Linearity of the CRC over GF(2) makes the result identical to eight single steps. The cost is 8 KiB of tables instead of 1 KiB.
- **Persistence boundary versus producer invariants.** Trust the producer for the live view; at the boundary where data becomes durable and shareable, verify with the consumer's own rules. Re-using the reader's decoder on the writer's own bytes also catches encoder bugs.
- **Durability of a rename or link.** Data reaches disk with `fsync` of the file; the name reaches disk only with `fsync` of the directory. Hard links never overwrite, which a rename can. When the directory cannot be synced, say so.
- **Transactional buffers.** Record the length, truncate on failure: no allocation, no copy, no partial frame.
- **Fixed counters for finite sets.** An explicit mapping function keeps storage independent of enum discriminants and of declaration order; printing in name order preserves the old map output.
- **Measuring one change.** Build the same harness twice and change only the component under test; interleave runs; check that the outputs are identical; report medians and ranges, not single runs.
- Earlier topics (framing, CRC properties, little-endian fields, evolution through `block_len`, zero-allocation reading, golden bytes and exhaustive damage tests) are unchanged; see the [specification](../specs/02b-binary-capture.md).

## 19. Acceptance checklist

- [x] One production capture format; no JSON Lines capture, compatibility layer, negotiation, import or migration.
- [x] Specification with every field's offset, width, type, meaning and byte order; evolution rules; integrity limits; producer invariants versus boundary checks; publication states; deferred contracts.
- [x] Preamble, framing, 1 MiB bound, 20-byte levels, explicit little-endian conversion, no `unsafe`, no `transmute`; format and golden fixture unchanged by the corrections.
- [x] CRC-32C slicing-by-8: eight compile-time tables (8 KiB), eight bytes per iteration, correct tail, incremental API unchanged, no allocation, no dependency, no runtime selection, no hardware acceleration; byte-at-a-time kept only as test and benchmark reference.
- [x] CRC tests: known-answer vectors, every length 0..=4,096, alignment, every split point, multiple and empty updates, random equivalence with the bitwise reference, golden fixture unmodified.
- [x] `append_frame` transactional, tested, no extra allocation or copy.
- [x] Writer cannot publish an unclosed generation or an invalid lifecycle; rules shared with the reader without duplication or allocation; producer invariants versus boundary checks documented; tests for invalid transitions, premature completion and inconsistent sequence numbers.
- [x] Publication states defined, documented and reported; durability never claimed without a directory sync; no overwrite; failure injection for every stage.
- [x] End-reason counters in fixed storage with an explicit mapping; output unchanged; zero allocation measured across all eight reasons.
- [x] Both CRC implementations compared in the production harness with everything else identical; latency percentiles at 5, 20 and 64 levels, framed encode and decode, replay throughput with and without owned events, allocations, memory; multiple independent processes with variance; run after the last production change; raw results and environment in the repository, no large capture committed.
- [x] Deferred Lot 03 and Lot 09 contracts documented.
- [x] Final gates, allocation and integrity tests, independent decoder, live capture, verification and export on Windows and Linux; Windows Ctrl-C test performed.
- [x] ADR 0005, specification, architecture, roadmap, README and this report updated.
- [ ] Human qualification of this lot.

## 20. GO / NO-GO

**GO** for human qualification of Lot 02B. Every approved correction is implemented with regression tests, the binary format and golden fixture are unchanged, both platforms pass every gate, the final benchmarks were taken after the last code change, and live qualification passed on both platforms, including the Windows Ctrl-C test. Points for the reviewer: Windows runs now exit 3 because directory durability cannot be established there, and the Lot 03 depth and Lot 09 completeness contracts are recorded but not yet implemented. **NO-GO** for starting Lot 03 until the owner qualifies this lot.
