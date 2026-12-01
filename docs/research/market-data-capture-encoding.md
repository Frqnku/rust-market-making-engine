# Market data capture encoding: JSON Lines, SBE or a custom fixed layout

**Status** Investigation complete. **Decision taken on 2026-12-01:** the human owners approved the recommended binary capture schema v2 (custom fixed layout, checksummed container, safe CRC-32C), and Lot 02B made it the only capture format; JSON Lines v1 was removed from the product. This report is kept as the record of the investigation; the "pending" and "not applied" wording below describes the state at the time of writing. Related records: [ADR 0005](../adr/0005-market-capture-and-dependencies.md), [specification](../specs/02b-binary-capture.md), [Lot 02B delivery](../deliveries/02b-binary-capture.md).

**Date** 2026-12-01. **Code and raw data** [studies/capture-encoding/](../../studies/capture-encoding/), a standalone workspace that the product workspace excludes.

## 1. Executive summary

Three encodings were compared on identical normalized data: the production JSON Lines v1 implementation, SBE through three Rust code generators, and a hand-written fixed little-endian layout. All binary variants were wrapped in the same checksummed container, and every format reproduces all four recorded Testnet captures byte for byte through a binary form and back to JSON Lines.

| Finding | Evidence |
| --- | --- |
| Binary encodings are much faster and smaller | At 20 levels per side a snapshot decodes in 55 ns (custom) to 93–207 ns (SBE) against 13,989 ns for the production reader, and encodes in 33–308 ns against 3,737 ns. Replay of 200,000 snapshots, building the engine event, runs at 1.9–2.6 M records/s against 72 k records/s. A binary record is 3.6× smaller (3.25× on the recorded Testnet data). |
| The gain does not matter on the live path | Capture runs on its own thread, and the production writer already keeps up. One flushed JSON record costs a median 5.0 µs (p99.9 52 µs) against a snapshot every 0.52 s (`fast`) or 5.2 s (`standard`). |
| It matters for replay volume | A parameter sweep that replays a year of captures many times is the first workload where JSON decoding (13.7 µs per record) dominates. |
| **JSON Lines v1 does not detect corruption** | Of all 318,744 single-bit flips of one recorded capture, 23,751 (7.5 %) were accepted with different content, 22,738 of them changing a market record. A binary file without a checksum is worse: 64.7 % of flips are accepted and altered. With a CRC-32C on each record, 0 of 97,816 (binary) and 0 of 319,968 (JSON Lines) were accepted. |
| Integrity needs a checksum in every option | Truncation, a removed, duplicated or swapped record and 16-byte overwrites are caught by the footer and `record_seq`, in all formats. Only a per-record checksum catches single-bit damage. |
| SBE is an encoding, not a capture format | The same container, footer, sequencing and verifier are needed for SBE and for the custom layout. SBE saves none of that work. |
| The Rust SBE ecosystem is young | The only mature generator is the official Java tool (JVM at build time, generated decoders panic on bad input). The three Rust-native generators tested are 4 weeks to 11 months old with one maintainer each, and two of them have correctness defects (section 4.3). |
| A custom layout is as fast as or faster than any SBE variant here | 1.7–3.8× faster decode than the SBE generators at 20 levels, with the same wire structure (block length, group stride) and the same evolution mechanism. It also costs us the maintenance of each record layout. |

**Recommendation (not applied).** Adopt a binary capture schema v2: the custom fixed layout inside the checksummed container, written in safe Rust with no new dependency (with a table-driven CRC-32C a validating replay costs 0.57 µs per record in total). Keep JSON Lines as the export, inspection and legacy-reader format. Do not adopt SBE now; section 11 lists what would change that. If the owners prefer the smallest change, JSON Lines v2 with a per-line CRC-32C closes the integrity gap alone, at a cost of 0.3 % more bytes and 3 % more replay time, and keeps the 3.6× size and the replay cost. Lot 03 does not depend on this choice: it consumes `MarketDataUpdate`, not the file.

## 2. Scope and what was not done

In scope: the market data capture of Lot 02 (header, generation start, snapshot, generation end, footer). Out of scope and untouched: the production capture code, Lot 03, and every file outside `docs/research/`, `docs/adr/0005-…` and `studies/`. A checksum of all product files taken before the work shows no change.

Not done, and why:

- **The official SBE generator was not executed.** It needs a JVM 17 or newer (release 1.33.0 and later; 1.32.2 is the last release compiled for Java 8). The machine has only Java 8. Downloading a JDK, and then an older generator release for Java 8, were both refused by the permission policy of this session, and I stopped there. Statements about the official generator come from its documentation, release history and 1.42.1 source (`LibRsDef.java`, `RustGenerator.java`), read without running it. Its output was not compiled, benchmarked or fuzzed.
- No hardware counters. The WSL2 kernel reports `no PMU driver, software events only` and `perf` is absent. Cycles, cache misses and branch mispredictions were not measured. Instruction counts come from Cachegrind; its cache and branch figures are simulated.
- No cold page cache replay, no bare-metal run, no soak, no multi-thread contention test.
- `mmap` and zero-cost casts were not tried: they need `unsafe` or a dependency that contains it.

## 3. Technical comparison

| | JSON Lines v1 (production) | SBE | Custom fixed layout |
| --- | --- | --- | --- |
| Encoding | UTF-8 text, `u64` as decimal strings | Little-endian binary, 8-byte message header, 4-byte group headers | Little-endian binary, 4-byte prefix, counts in the fixed block |
| Payload bytes per snapshot (5 / 20 / 64 levels), before the 8-byte frame | 899 / 3,048 / 9,351 | 260 / 860 / 2,620 | 252 / 852 / 2,612 |
| Framing and integrity | Newline; none | None defined: needs an external frame | None defined: same container |
| Evolution | Added fields ignored by old readers; new values rejected | `blockLength`, `sinceVersion`, group `blockLength`, standardized | `block_len` and `level_stride`, same idea, defined by us |
| Schema tooling | Rust types (`serde`) | XML schema and a generator per language | Documentation and tests |
| Human inspection | Any text tool | Exporter or generated dumper | Exporter (`export`, tested) |
| Dependencies for the codec | `serde`, `serde_json` | Generator at build time, small runtime | None |
| `unsafe` | None first-party | None in any generated code seen | None |

Schema identification and version live in the container preamble (codec, schema ID, schema version, checksum kind) for the binary formats and in the header record for JSON Lines.

## 4. Rust ecosystem investigation

### 4.1 Candidates

Data from the crates.io and GitHub APIs on 2026-12-01. "Rust-native" means a generator written in Rust that runs under cargo.

| Implementation | Kind | Version, license | First release → latest | Maintenance evidence | MSRV | Verdict |
| --- | --- | --- | --- | --- | --- | --- |
| Official SBE (`aeron-io/simple-binary-encoding`) | Java generator, Rust output | 1.42.1, Apache-2.0 | 2013 → 2026-11-23 | 3,535 stars, 608 forks, 64 open issues, pushed 2026-11-30, a release about every month; top contributor 1,975 commits | Output declares edition 2021 and no dependencies | Mature, but needs a JVM 17+. Rust support was removed in 1.17.0 (2020) and later reinstated; Rust fixes continue (latest 2026-11-12). Not executed here. |
| `turbofan-sbe` | Rust-native, generated code plus small runtime | 0.14.2, Apache-2.0 | 2026-11-03 → 2026-11-28 | One author (294 commits), 0 stars, 402 downloads, 20 releases in 4 weeks | 1.89 | **Tested.** Clean. Very young. |
| `sbe_gen` | Rust-native, `zerocopy` views | 0.7.3, MIT OR Apache-2.0 | 2026-01-07 → 2026-04-27 | One owner, 13 releases, 20.9 k downloads, no repository link on crates.io | none declared | **Tested.** Defect found (4.3). |
| `ironsbe-*` | Rust-native, plus transport crates | 0.9.1, MIT | 2026-01-27 → 2026-11-23 | One owner, 18 releases, 23 stars, one author with 91 commits | none declared | **Tested.** Defect found (4.3). |
| `ergo-sbe` | Rust-native | 0.1.42, Apache-2.0 | 2026-07-26 → 2026-12-01 | One owner, 43 releases | **1.99** | Excluded: above the pinned 1.91.1. Its README documents `unsafe *_unchecked` tiers. |
| `wire-kit` | Hand-written block codecs, no schema generator | 0.1.1 | 2026-10-03 | 2 releases | 1.85 | Excluded: no schema code generation. |
| `rustysbe`, `sbe-codegen`, `sbe-schema`, `sbe` 0.0.3, `omni-sbe`, `enc-sbe`, `truefix-binary`, `protowire-sbe` | Assorted | | | Single release, abandoned (last 2024–2025), decoder only or experimental; `sbe-codegen` states that generation is broken on stable | | Excluded |

No SBE implementation exists in the Rust ecosystem outside the official generator that has more than one maintainer or more than a year of history.

### 4.2 Findings by requirement

| Requirement | Result |
| --- | --- |
| Compatibility with Rust 1.91.1 | The three tested generators build and their output compiles under `#![forbid(unsafe_code)]`. `sbe_gen` output uses `zerocopy` derives, whose internal `unsafe` is not reported to the forbidding crate. |
| Repeating groups | All three generate groups with a per-group `blockLength`, which is what makes appended entry fields skippable. Group order is positional: `sbe_gen` finds the second group only through the first group's iterator, IronSBE walks preceding groups on each access, and `turbofan-sbe` scans every entry once to check it and again to iterate. |
| Schema evolution | Tested in section 8. |
| Zero-copy decoding | `sbe_gen` returns real in-place views (`&Entry` cast by `zerocopy`). `turbofan-sbe` and IronSBE return accessors that read each field from the buffer. Either way the engine's `BookSnapshot` holds a `Vec<BookLevel>` of 24-byte levels, so building it copies and allocates (3 blocks, 1,064 B at 20 levels), in every format. |
| Allocation-free steady state | Encode and decode into reused buffers: 0 allocations per operation in every binary variant (measured with `dhat`). `turbofan-sbe` needs a reused intermediate array of generated entry structs to encode. |
| Decoding hostile input | The official generator's read buffer indexes slices and calls `expect`: bad input panics by design (source reading). In the tested ones, `turbofan-sbe` returns errors from a checked wrap. IronSBE's `decode` checks the header, block and groups, but reading fields on an unwrapped decoder panics. `sbe_gen` returns `Option`, yet its group iterator stops early without an error: 400 of 804 parseable truncations of one snapshot returned fewer levels silently unless the caller compares the count (the study adapter does). |
| Integration complexity | A generator in `build.rs` (3 lines to call, no JVM for the Rust-native ones) plus an adapter of 174–293 lines per generator to map the generated types to engine types, to check lengths, counts, schema ID and unknown enums, and to reject trailing bytes. |

### 4.3 Defects found by test (each is a test in `tests/evolution.rs`)

1. **`sbe_gen` reads the schema ID from an attribute named `schemaId`; the standard attribute is `id`.** With a conforming schema it emits `SCHEMA_ID = 0`. Its messages carry schema 0 and are rejected by the other implementations; theirs are rejected by it. It also means a stored capture would lose its schema identity.
2. **IronSBE maps any unknown enum value to the first variant.** A version-0 reader decodes a `ClockFault` (9) as `ConnectFailed`, silently. Its optional fields return the raw null value (`u64::MAX`) as data and return whatever the buffer held when the encoder never set them.
3. `turbofan-sbe` and IronSBE produce identical bytes for version 0. `turbofan-sbe` preserves unknown enum values as `Unknown(9)`, maps optional nulls to `None`, and rejects every damaged message the study produced without panicking. Its README says its test vectors match the official codecs; that was not verified here.

SBE also declares `u64::MAX` as the null of an optional `uint64`. Required fields keep every bit in all three generators (the test round-trips `u64::MAX` quantities), but a schema author must never mark such a field optional.

## 5. Benchmark methodology

### 5.1 Environment (`studies/capture-encoding/results/environment.txt`)

Windows 11 Home 10.0.26300, Intel Core i9-12950HX (16 cores, 24 threads, hybrid), 32 GB, Windows power plan **Silent**. Benchmarks ran in WSL 2.6.3 (Ubuntu 22.04.5, kernel 6.6.87.2, 24 vCPUs, 15 GB), Rust 1.91.1 (LLVM 21.1.2), `cargo build --release` with the product profile (`debug = "line-tables-only"`, no LTO), clocksource `tsc`, data on a native ext4 volume of the WSL VM. Single-threaded runs were pinned with `taskset` to one vCPU. The hypervisor decides which physical core backs that vCPU. Valgrind 3.18.1. The study was run on an otherwise idle machine; the editor and Windows services were running.

### 5.2 Formats and equivalence

- **`jsonl`** is the production implementation: the production `Line`, `Levels` and `LevelRecord` types, `serde_json::to_writer` plus a newline for encoding (as `CaptureWriter::write_line`), and `serde_json::from_slice::<Line<Vec<LevelRecord>>>` for decoding (as `verify_stream`). Its bytes equal those of the unmodified production `CaptureWriter` on the 200,000-snapshot stream (the two files compare identical) and on the four recorded captures.
- **`jsonl-tuned`** writes the same bytes (tested) with hand-written number formatting and a non-allocating `serde_json` decoder. It separates the cost of the format from the cost of the implementation.
- **`custom`** and the three **`sbe-*`** codecs encode the same fields: record sequence, generation, observation time, source time, local sequence, instrument and both sides, with `u64` and `u32` values kept exact (tests cover `u64::MAX`, empty sides, 64 levels and all eight end reasons). The run header is the same JSON object in every format.
- Every decoder rejects wrong kinds, truncation, trailing bytes, more than 64 levels, unknown end reasons and zero prices, and builds the same `Decoded` result. A replay digest over all fields is identical across all 11 formats.

### 5.3 Datasets

| Dataset | Content |
| --- | --- |
| `synthetic-5`, `-20`, `-64` | 4,096 distinct snapshots each, deterministic (SplitMix64), BTC-like prices in whole dollars and sizes at `szDecimals = 5` spread over seven decades. Cycled, so the branch predictor cannot learn one input. |
| `testnet-recorded` | The 146 snapshots of the four public Testnet captures recorded in Lot 02 (`data/`, SHA-256 in `SHA256SUMS`): 5 levels (`fast`) and 20 levels (`standard`). Small, so repeated many times. |
| High-frequency stream | 200,000 snapshots of 20 levels, random-walk book, one update per 100 µs, a new generation every 10,000 snapshots (200,040 records). |

### 5.4 Measurements

- **Codec only** (`codec_bench`): no file, no channel, no checksum. Each operation: 20,000 warm-up operations, then 100,000 timed individually (p50, p95, p99, p99.9, exact nearest-rank), 100,000 in batches of 64 (batch means), and 100,000 under one timer (mean ns per operation, records per second, MB per second). 5 independent runs, codec order rotated between runs. The empty-operation cost of the timer (two clock reads) is **16 ns at p50 and 18 ns at p99**, and is included in every per-operation figure.
- **Operations.** `encode` into a reused buffer. `decode` into reused buffers and domain types. `decode_owned` adds the construction of the `Arc<MarketDataUpdate>` that the engine consumes (3 allocations). `borrow` reads every field in place and sums it: no object, no copy of levels. JSON has no `borrow`.
- **Allocations** (`alloc`): `dhat` over 10,000 operations after 4,096 warm-up operations, in a separate binary.
- **Instructions** (`cg`, Cachegrind): per-operation cost is the difference between a run of 20,000 operations and a run of none.
- **End-to-end capture** (`capture_bench`): the writer thread logic of the product (bounded channel, flush when idle, one reused buffer, one `write_all` per record, same counters, footer, flush, `sync_all`, hard-link publication), with the product `CaptureFile` (64 KiB buffer) as sink for every format. *Saturated*: the channel is filled first, then the writer is timed. *Flushed*: one record at a time with a flush, which is what the live writer does because its queue peak is 1. A calibration run drives the unmodified product `CaptureWriter` the same way.
- **End-to-end replay** (`replay_bench`): reads the file through a 64 KiB `BufReader`, checks integrity, decodes, applies the product verifier's rules (contiguous `record_seq`, generation lifecycle, source-time order, instrument, book order, depth), optionally builds the engine event, and requires a footer and end of file. Page cache warm, one unrecorded pass, then 3 passes × 5 runs. Peak resident memory is the process high-water mark, one format per process. Peak heap comes from `dhat`.

### 5.5 Limits of the numbers

- Sub-100 ns operations are close to the timer cost. For them the throughput mean is more reliable than the percentiles, and **run-to-run spread reaches 3×** (the "mean range" column in `results/summary.md`; for example `custom` encode at 5 levels ranges from 14.4 to 43.9 ns). Ratios of 50× or more between JSON and binary are robust. Differences of 2–3× among the binary variants are indicative.
- Whole-file timings contain `fsync` on a virtual disk. One of five runs had `sync_all` stalls of 0.2 to 1.3 s on every format. Medians and ranges are reported, and "before sync" is separated.
- No hardware counters, so no cycles per snapshot. Cachegrind instruction counts are deterministic. Its simulated data cache misses are near zero for all variants, and its simulated branch mispredictions are model figures.
- The synthetic books have more entropy than real ones; compression ratios on them are not representative. Only 146 real snapshots exist.
- The product delivery's Criterion figures used the `dev` profile on Windows and are not comparable.

## 6. Results

Raw files: `studies/capture-encoding/results/*.csv`; tables: `results/summary.md`. All figures are medians across runs.

### 6.1 Codec only, 20 levels per side (nanoseconds, release profile, timer cost 16 ns included in the percentiles)

| Codec | Operation | p50 | p95 | p99 | p99.9 | Mean (1 timer) | M records/s |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| jsonl | encode | 3,639 | 4,442 | 6,339 | 25,312 | 3,737 | 0.27 |
| jsonl-tuned | encode | 1,285 | 1,815 | 2,225 | 11,894 | 1,458 | 0.69 |
| custom | encode | 44 | 69 | 108 | 215 | 33.0 | 30.3 |
| sbe-turbofan | encode | 319 | 386 | 487 | 1,060 | 308 | 3.25 |
| sbe-sbe_gen | encode | 65 | 85 | 96 | 147 | 57.7 | 17.3 |
| sbe-ironsbe | encode | 115 | 132 | 165 | 238 | 112 | 8.90 |
| jsonl | decode | 12,867 | 15,198 | 23,143 | 88,137 | 13,989 | 0.07 |
| jsonl-tuned | decode | 5,698 | 6,859 | 9,350 | 34,483 | 5,653 | 0.18 |
| custom | decode | 56 | 67 | 81 | 139 | 54.9 | 18.2 |
| sbe-turbofan | decode | 208 | 235 | 273 | 554 | 207 | 4.84 |
| sbe-sbe_gen | decode | 204 | 224 | 309 | 445 | 180 | 5.56 |
| sbe-ironsbe | decode | 120 | 134 | 156 | 275 | 93.4 | 10.7 |
| jsonl | decode + build event | 12,807 | 16,095 | 23,482 | 88,261 | 13,665 | 0.07 |
| custom | decode + build event | 117 | 145 | 180 | 335 | 93.2 | 10.7 |
| sbe-turbofan | decode + build event | 282 | 309 | 399 | 865 | 270 | 3.71 |
| sbe-sbe_gen | decode + build event | 241 | 266 | 335 | 667 | 210 | 4.77 |
| sbe-ironsbe | decode + build event | 147 | 170 | 187 | 343 | 138 | 7.27 |
| custom | borrow (in place) | 57 | 69 | 80 | 171 | 33.3 | 30.1 |
| sbe-turbofan | borrow | 193 | 213 | 252 | 541 | 207 | 4.84 |
| sbe-sbe_gen | borrow | 136 | 145 | 171 | 288 | 132 | 7.55 |
| sbe-ironsbe | borrow | 89 | 106 | 115 | 261 | 64.6 | 15.5 |

Two sample-size notes: 100,000 timed samples give 100 samples above p99.9, so the 99.9th percentiles are stable only to within the run spread; batch percentiles (`results/summary.md`) are lower because they average 64 operations.

### 6.2 Mean cost per operation by depth (nanoseconds, one timer around 100,000 operations)

| Codec | encode 5 | encode 20 | encode 64 | encode recorded | decode 5 | decode 20 | decode 64 | decode recorded |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| jsonl | 1,237 | 3,737 | 11,814 | 1,605 | 3,862 | 13,989 | 39,736 | 5,562 |
| jsonl-tuned | 377 | 1,458 | 4,202 | 452 | 1,573 | 5,653 | 17,034 | 2,346 |
| custom | 15.9 | 33.0 | 113 | 18.8 | 16.9 | 54.9 | 171 | 26.8 |
| sbe-turbofan | 127 | 308 | 984 | 160 | 87.2 | 207 | 625 | 109 |
| sbe-sbe_gen | 20.4 | 57.7 | 156 | 23.9 | 49.8 | 180 | 470 | 81.8 |
| sbe-ironsbe | 50.0 | 112 | 287 | 52.5 | 43.7 | 93.4 | 254 | 50.5 |

`jsonl-tuned` shows that 2.3–2.7× of the baseline's cost is implementation, not format. The remaining 100× to 250× between JSON and binary is the format: parsing and printing decimal text. The product reader's decoder allocates 43, 137 and 403 blocks per snapshot at 5, 20 and 64 levels (4.5, 16.5 and 46.6 KB); every other decoder allocates nothing into reused buffers.

### 6.3 Instructions, simulated cache and branch behaviour (Cachegrind, per operation at 20 levels)

| Codec | encode instructions | decode instructions | decode simulated branch mispredictions |
| --- | ---: | ---: | ---: |
| jsonl | 68,188 | 171,074 | 1,542 |
| jsonl-tuned | 19,749 | 88,542 | 846 |
| custom | 559 | 1,035 | 2 |
| sbe-turbofan | 4,996 | 3,618 | 4 |
| sbe-sbe_gen | 851 | 3,465 | 4 |
| sbe-ironsbe | 2,225 | 1,954 | 2 |
| CRC-32C (crate, hardware) over 852 B | 587 | | 1 |
| CRC-32C (safe table) over 852 B | 3,262 | | 1 |

### 6.4 Sensitivity to the build profile

Rebuilding with `lto = "fat"` and one codegen unit (3 runs) changes the binary results more than the JSON ones, because the SBE runtimes are separate crates. At 20 levels `sbe-turbofan` encode drops from 308 to 84 ns and decode from 207 to 76 ns, `sbe-ironsbe` decode stays near 100 ns, `sbe_gen` decode stays near 186 ns, `custom` stays within 10 % (31.6 ns encode, 56.4 ns decode), and JSON within about 12 %. The product release profile has no LTO, so the main tables use it; an LTO build would narrow the gap among the binary variants to under 2× except for `sbe_gen` decode. The gap to JSON is unchanged.

### 6.5 Sizes

| Format | 200,000-snapshot stream (20 levels) | Recorded Testnet (4 files, 146 snapshots) |
| --- | ---: | ---: |
| jsonl (production) | 609.7 MB | 196,306 B |
| jsonl-tuned + CRC-32C per line | 611.5 MB (+0.3 %) | 197,755 B |
| custom + CRC-32C | 172.0 MB (3.54×) | 60,483 B (3.25×) |
| SBE + CRC-32C | 173.6 MB (3.51×) | 61,691 B (3.18×) |
| `gzip -6`: jsonl / custom + CRC / SBE + CRC | 61.1 / 58.2 / 58.4 MB | 11,034 / 11,128 / 11,232 B |

Compressed, the formats are within 5 % of each other on both datasets. The binary advantage in size is for data that is read uncompressed; if captures are archived compressed, JSON Lines costs nothing extra.

### 6.6 End-to-end capture (200,000 snapshots, 200,040 records, 5 runs)

Saturated writer (the channel is full, so this is the writer's capacity, not the live behaviour):

| Format | File | Total ms (range) | Before sync ms | Sync ms | k records/s |
| --- | ---: | ---: | ---: | ---: | ---: |
| production `CaptureWriter` | 609.7 MB | 1,583 (1,187–6,055) | 1,206 | 208 | 126 |
| jsonl (study writer) | 609.7 MB | 1,382 (1,277–5,139) | 1,220 | 241 | 145 |
| jsonl-tuned | 609.7 MB | 985 (698–2,930) | 686 | 224 | 203 |
| jsonl-tuned + CRC-32C | 611.5 MB | 1,016 (771–4,447) | 561 | 243 | 197 |
| custom + CRC-32C | 172.0 MB | 269 (162–1,437) | 115 | 163 | 744 |
| custom + CRC-32C safe table | 172.0 MB | 317 (268–605) | 186 | 128 | 631 |
| sbe-turbofan + CRC-32C | 173.6 MB | 334 (223–970) | 164 | 176 | 598 |
| sbe-sbe_gen + CRC-32C | 173.6 MB | 273 (160–733) | 103 | 173 | 733 |
| sbe-ironsbe + CRC-32C | 173.6 MB | 322 (216–1,426) | 119 | 201 | 622 |

The study writer and the product writer are equivalent within run spread (their files are byte-identical and the ranges overlap). `fsync` is 0.12–0.24 s for every format and dominates the binary totals; the checksum choice is invisible here.

Live path, one flush per record (nanoseconds, 100,000 records, 5 runs):

| Format | p50 | p95 | p99 | p99.9 |
| --- | ---: | ---: | ---: | ---: |
| jsonl | 4,987 | 7,312 | 23,431 | 52,025 |
| jsonl-tuned + CRC-32C | 2,917 | 4,346 | 12,708 | 31,295 |
| custom + CRC-32C | 449 | 1,696 | 2,545 | 14,506 |
| sbe-turbofan + CRC-32C | 763 | 2,511 | 3,975 | 13,976 |
| sbe-sbe_gen + CRC-32C | 480 | 1,789 | 2,588 | 9,804 |
| sbe-ironsbe + CRC-32C | 594 | 1,906 | 2,706 | 11,055 |

The tail of every row is the `write` system call and scheduling, not the encoding. A snapshot arrives every 0.52 s at best, so JSON Lines at 52 µs for p99.9 leaves a factor of 10,000.

### 6.7 End-to-end replay (200,040 records, warm cache, 5 runs × 3 passes)

| Format | Validate ms | Records/s | Build engine events ms | Records/s | MB/s (building events) | Peak RSS |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| file read only (64 KiB reads) | 13–47 | | | | 12,300–13,500 | 2.2 MiB |
| jsonl (study reader) | 2,744 | 73 k | 2,781 | 72 k | 219 | 2.4 MiB |
| jsonl (product `verify_capture`) | 2,791 | 72 k | | | 218 | 2.4 MiB |
| jsonl-tuned | 1,180 | 170 k | 1,231 | 162 k | 495 | 2.4 MiB |
| jsonl-tuned + CRC-32C | 1,218 | 164 k | 1,242 | 161 k | 492 | 2.4 MiB |
| custom, no checksum | 31.9 | 6.27 M | 66.6 | 3.00 M | 2,583 | 2.4 MiB |
| custom + CRC-32C (crate) | 41.2 | 4.86 M | 76.7 | 2.61 M | 2,243 | 2.4 MiB |
| custom + CRC-32C (safe table) | 114 | 1.75 M | 150 | 1.34 M | 1,149 | 2.4 MiB |
| sbe-turbofan + CRC-32C | 71.3 | 2.81 M | 103.7 | 1.93 M | 1,674 | 2.4 MiB |
| sbe-sbe_gen + CRC-32C | 66.5 | 3.01 M | 99.4 | 2.01 M | 1,747 | 2.4 MiB |
| sbe-ironsbe + CRC-32C | 51.5 | 3.89 M | 83.8 | 2.39 M | 2,071 | 2.4 MiB |

Replay memory is bounded by the reader buffer in every format: the heap peak is 76–88 KB (`dhat`). Total allocations over the replay are 28.0 M blocks and 3.5 GB for the production decoder against 0.6 M blocks and 213 MB for the others (the 3 blocks per snapshot of the engine event). The CRC-32C of the crate adds 29 % to a validating replay and 15 % when events are built; the safe table adds 3.6× to validation and still replays 24× faster than JSON Lines. All replays produced the same digest (1 distinct value).

Extrapolation, labelled as such: one year of continuous capture of one instrument is 6.1 M `standard` snapshots (20 levels, 5.2 s) or 60.6 M `fast` snapshots (5 levels, 0.52 s). At the measured per-record costs the 20-level year replays in about 83 s from JSON Lines against 1.2–2.3 s from binary, and takes 18.5 GB against 5.2 GB uncompressed.

## 7. Capture integrity and replay

### 7.1 What each approach needs

| Guarantee of JSON Lines v1 | JSON Lines | Custom layout | SBE |
| --- | --- | --- | --- |
| Format version and schema identification | `schema_version` in the header | Container preamble: codec, schema ID, schema version | The same preamble; SBE messages carry schema ID and version too |
| Record framing | Newline | Length prefix: 4 bytes | Length prefix: 4 bytes. SBE has no message length, so a frame (for example SOFH or ours) is mandatory |
| Contiguous `record_seq`, generation boundaries, footer | In the records | In the records | In the records |
| Deterministic replay | Yes | Yes (same digest) | Yes (same digest) |
| Truncation detection | Missing newline or footer | Short frame or missing footer | Same |
| Corruption detection | **None** | CRC-32C per frame (4 bytes) | Same |
| Clean shutdown | `.partial`, footer, `sync_all`, hard-link publication | Unchanged: the container writes through the same `CaptureFile` | Unchanged |
| Forward and backward compatibility | Fields added, values rejected | `block_len`, `level_stride` | `blockLength`, `sinceVersion` |

The container prototyped in the study is a 24-byte preamble (magic ending in `\r\n`, container version, codec, schema, schema version, checksum kind, CRC) and, per record, `length:u32 | crc32c(length, payload):u32 | payload`. The first frame is the header JSON, the last is the footer record. A frame larger than 1 MiB is corrupt. The CRC covers the length so that a damaged length is caught by the CRC and not by a huge read. Per-record overhead is 8 bytes (0.9 % at 20 levels). The CRC-32C of `crc32c` runs at 23 GB/s (37 ns for 852 B); the safe table at 2.3 GB/s (373 ns).

### 7.2 Damage experiments (`results/integrity.csv`)

One recorded capture (`std-run2`, 15 records) was re-encoded in each format and damaged. A file counts as rejected when the qualifying replay rejects it; for JSON Lines the product `verify_stream` is used and agrees with the study reader on every case. "Altered" means accepted with different content.

| Damage | Cases | jsonl (product verifier) | binary, no checksum | any format with CRC-32C |
| --- | ---: | --- | --- | --- |
| Truncation at every byte | 39,843 / 12,227 / 12,343 | 0 accepted | 0 accepted | 0 accepted |
| Single-bit flip, every bit | 318,744 / 97,816 / 98,744 | **23,751 altered (7.5 %)**, 22,738 changing a market record | **63,290 altered (64.7 %)** (custom) | **0** (JSON 319,968 cases; binary 97,816–98,744 cases) |
| 16 random bytes at a random place | 20,000 | 0 accepted | **346 altered (1.7 %)** | 0 |
| Record removed / duplicated / swapped | 16 / 16 / 15 | 0 accepted | 0 accepted | 0 accepted |

Without a checksum, binary is less safe than JSON Lines, because almost any byte is a valid number. A checksum is therefore a precondition of any binary format, and it also closes the JSON Lines gap.

Decoders in isolation (no container; 2,100–7,463 truncations, 160 extensions, 16,800–59,704 bit flips and 10,000 random payloads per codec, through the study adapters): no panic in any codec, no truncation or extension produced altered content (5 truncations that only drop the trailing newline of a JSON line decode identically), and bit flips are accepted with altered values by every format: 10 % of them for JSON, 96–98 % for the binary payloads. The adapters add checks the generated code lacks (group entry count for `sbe_gen`, raw enum check for IronSBE).

## 8. Schema evolution

Tested with schema version 0 and a version 1 that adds an optional root field, an optional field to both group entries, an enum value and a message (`tests/evolution.rs`).

| Case | custom | turbofan-sbe | sbe_gen | IronSBE | JSON Lines |
| --- | --- | --- | --- | --- | --- |
| Old reader, newer data with longer block and entries | skips | skips | skips (after patching its schema ID) | skips | ignores added fields silently |
| New reader, old data | needs hand-written presence checks | absent | absent | absent | n/a |
| New enum value in old reader | rejected | `Unknown(9)`, adapter rejects | raw 9, `as_enum` none, adapter rejects | **decodes as `ConnectFailed`** | rejected |
| New message type in old reader | rejected | rejected | rejected | rejected | rejected |
| Optional null | n/a | `None` | `Some(None)` | **raw `u64::MAX` as data** | n/a |
| Schema ID as written | container | 1001 | **0** | 1001 | n/a |

The custom layout offers the same evolution as SBE for appended fields and nothing for removed or reordered ones; so does SBE. JSON Lines tolerates added fields in old readers, which is convenient and also lets a corrupted key name that happens to be unknown pass.

## 9. Architectural impact

- **Hot and cold path.** Encoding happens on the capture thread. The feed thread reserves a slot and sends a shared `Arc`, so neither format changes the receive-to-publication latency measured in Lot 02 (p50 ≤ 22 µs). The capture queue (1,024) peaked at 1 in every run. Measured writer capacity is 126 k records/s (JSON) and 744 k records/s (custom + CRC), against at most 2 records/s live.
- **Capture worker.** A `Format` trait with `write_header`, `write_record`, `read_header` and `read_record` replaced the product's `Line` handling in the study without touching the queue, the gate, the `.partial` publication or the sequence check. `CaptureSink` is reused as is.
- **Engine contract.** `MarketDataUpdate` carries `Vec<BookLevel>`, so replay through the engine event costs three allocations per snapshot whatever the format (about 40 ns of the 93 ns of the custom `decode + build event`). The Lot 03 book copies depth into its own storage, so a replay driver can use the allocation-free `decode` into reused buffers. That is a Lot 03 and Lot 09 interface choice, independent of the file format.
- **Future events.** Orders, fills and execution events need strings (client order IDs) and optional fields. SBE has `varData`, `optional` and `sinceVersion` generated for it. The custom layout needs length-prefixed strings added and hand-written codecs per record, about 100 lines each plus tests. The execution journal ([ports](../specs/ports.md), EventStore) is a different workload: small records, `fsync`-bound, where encoding speed is irrelevant. Nothing here decides its format.
- **Deterministic backtesting.** Every format replays to an identical digest. Binary replay is 36–67× faster, which matters only when the simulation loop costs well under 13.7 µs per event.
- **Debugging.** A binary capture cannot be read with a text tool. The study provides `export` (binary to JSON Lines, byte-identical to the original for all four recorded captures through all 11 formats) and `convert` (JSON Lines to any format). The `.partial` file and the verifier error messages keep their meaning.
- **Migration.** A new schema version with its own reader, as ADR 0005 already states, and readers for both versions. The study's `codec/custom.rs` (277 lines) and `container.rs` (435 lines) are evaluation code, not a drop-in: they would be reviewed and extended with a typed error model and a documented layout.

## 10. Risks and limitations

- Measurements come from one virtualized, hybrid-core laptop under a "Silent" power plan. Absolute figures will differ on bare-metal Linux; ratios of 50× or more should hold, small ratios may not.
- Variance. The smallest operations vary up to 3× between runs and the `fsync` of one run stalled for 1.3 s.
- The official SBE generator, the reference for the standard, was not run, so no claim is made about its speed or its conformance. Its per-field `expect` suggests panics on malformed input; only source reading supports that.
- The Rust-native SBE generators are 1 to 11 months old with one maintainer each. Every one of the three has a defect, a restriction or an interop caveat; versions in this report may be fixed later.
- The custom layout is ours to document, version and test. A mistake in a field offset is a silent data error that a CRC does not catch; the round-trip and byte-identity tests are the defence.
- Corruption experiments used one 15-record capture and 16-byte overwrites. They show the order of magnitude, not a rate for all damage.
- `crc32c` and `crc32fast` contain `unsafe` internally and `crc32c` declares no MSRV. They are optional: the safe table has no dependency.
- Advisory status: no RustSec advisory applies to any of the 144 packages of the study lockfile, nor to the 142 of the product lockfile, against the advisory database at commit `8b46c1ad6c00` (2026-12-01). This was matched locally with a script validated by a positive control, not with `cargo audit`. That closes the "RustSec check" item of the Lot 02 delivery for the current lockfile as of that date.

## 11. Recommendation (pending human approval)

**Recommended capture schema v2: custom fixed layout in the checksummed container.**

1. **Why binary at all.** The integrity gap in JSON Lines v1 is real and silent (7.5 % of bit flips alter data), the size is 3.3–3.6× larger than needed, and replay is 36–67× slower. None of these breaks the MVP, but all three get worse as captures accumulate and as Lot 09 replays them repeatedly.
2. **Why not SBE now.** The measurements show no advantage for SBE over the custom layout (decode is 1.7–4× slower in the generators tested, encode up to 9× slower, similar size), and SBE does not provide framing, integrity, sequencing or a verifier. Its advantages are external interoperability and generated codecs, and no consumer outside this process exists. The mature generator adds a JVM to the build and panics on bad input; the Rust-native ones are immature, and two of three failed a correctness test. Adopting SBE because it is a standard would not be supported by this evidence.
3. **Why the custom layout.** It matches the SBE wire structure, so a later move to SBE is a codec swap behind the same container. It uses no `unsafe` and no dependency, and it was the fastest in every codec test.
4. **Integrity.** CRC-32C per frame is required. Start with the safe table (a validating replay then costs 0.57 µs per record in total, no dependency); adopt the `crc32c` crate only if profiling of a real workload asks for it, and record its advisory, MSRV and license then.
5. **Keep JSON Lines.** As the export format, as the reader of existing v1 captures, and as the format of fixtures and Lot 03 golden tests. The recorded captures remain valid.
6. **Smaller alternative.** JSON Lines v2 with a per-line CRC-32C (`jsonl-tuned+crc32c`): 0 undetected bit flips, 0.3 % larger, replay 2.3× faster than today with the tuned decoder, fully readable. It does not reduce the size or the replay cost to the level of binary. It is the right choice if human readability of the raw files outweighs the volume argument.

What would change this recommendation: an external consumer or a counterpart that needs SBE; more than about twenty record types or variable-length fields becoming the dominant work; the official generator becoming acceptable in CI (JVM 17) with panic-free input pre-validation; a Rust-native generator with more than one maintainer and a year of releases. In the SBE case `turbofan-sbe` was the only Rust-native generator with no defect in these tests; adopting it would call for vendoring the generated code, pinning the version and keeping the golden-byte and evolution tests of the study.

If approved, the next steps are an ADR amendment, a written layout specification, the container and verifier in `mm-app` beside the v1 reader, the study tests ported to `tests/`, and a short delivery report. None of this was started.

## 12. Reproducible commands

Linux or WSL, from `studies/capture-encoding/`. The product workspace is not involved (`exclude = ["studies"]`).

```sh
scripts/run-all.sh env          # environment record
scripts/run-all.sh tests        # fmt, Clippy -D warnings, 16 tests (round trip, byte identity, evolution)
scripts/run-all.sh integrity    # truncation, bit flips, bursts, decoder fuzz
RUNS=5 scripts/run-all.sh codec # section 6.1, 6.2 (about 6 minutes)
scripts/run-all.sh alloc        # allocations per operation
scripts/run-all.sh e2e          # 6.6 (200,000 snapshots by default; about 2 minutes)
scripts/run-all.sh replay       # 6.7, sizes (needs e2e; about 8 minutes)
scripts/run-all.sh recorded     # recorded captures: sizes and lossless round trip
scripts/run-all.sh cachegrind   # 6.3 (needs valgrind; about 5 minutes)
scripts/run-all.sh lto          # 6.4
scripts/run-all.sh report       # results/summary.md
```

`cargo test --release --locked` in the same directory runs the 16 tests on Windows as well (verified). The product gate was also run on the same WSL host with the study folder present: `cargo fmt --all -- --check`, `cargo check --workspace --all-targets --locked`, `cargo clippy --workspace --all-targets --locked -- -D warnings` and `cargo test --workspace --locked` all passed, 147 tests, 0 failures. Dependency pins are in `studies/capture-encoding/Cargo.lock`, copied from the product lockfile so that shared crates resolve to the same versions.

Observed durations on this machine for the reported campaign: integrity 2 min 18 s, codec 6 min 29 s, alloc 44 s, e2e 1 min 36 s, replay 8 min 29 s, Cachegrind 4 min 28 s, LTO 4 min 23 s.

## 13. Dependencies added by the study (none enters the product)

| Crate | Version | License | MSRV | Use | Evidence |
| --- | --- | --- | --- | --- | --- |
| turbofan-sbe | 0.14.2 | Apache-2.0 | 1.89 | SBE generator and runtime | 4 weeks old, one author, 402 downloads |
| sbe_gen | 0.7.3 | MIT OR Apache-2.0 | none declared | SBE generator, build time | 11 months, 20.9 k downloads, one owner |
| ironsbe-codegen, -core, -schema | 0.9.1 | MIT | none declared | SBE generator and runtime | 10 months, one owner; runtime brings `crossbeam-queue` 0.3.14, `thiserror` 2, build-time `quick-xml` 0.42.0 (MSRV 1.86) |
| zerocopy | 0.8.66 | BSD-2-Clause OR Apache-2.0 OR MIT | 1.56 | Runtime of `sbe_gen` output | Google, 1.2 billion downloads |
| crc32c | 0.6.9 | MIT OR Apache-2.0 | none declared | Hardware CRC-32C candidate | 106 million downloads, released 2026-11-02 |
| crc32fast | 1.5.6 | MIT OR Apache-2.0 | 1.63 | CRC-32 candidate | 938 million downloads, released 2026-11-24 |
| dhat | 0.3.3 | MIT OR Apache-2.0 | none declared | Allocation counting (already a product dev dependency) | |
| clap 4.6.10 and `anstream`/`anstyle*`/`colorchoice`/`strsim`/`heck`/`utf8parse` (via `sbe_gen`), `roxmltree` 0.19.0 and 0.21.2, `semver`, `rustc_version`, `thiserror` 1.0.69 | | MIT or Apache-2.0 | ≤ 1.85 | Build-time only | Licenses read from `cargo metadata`; individual maintenance not reviewed |

The study lockfile adds 28 third-party packages (and the study crate itself) to the 142 of the product lockfile (build-time generators and CRC crates), and drops 27 that only Criterion pulled in. No advisory applies.

## 14. Sources

- Official SBE: [releases](https://github.com/aeron-io/simple-binary-encoding/releases), [change log](https://github.com/aeron-io/simple-binary-encoding/wiki/Change-Log), [Rust generator source at 1.42.1](https://github.com/aeron-io/simple-binary-encoding/tree/1.42.1/sbe-tool/src/main/java/uk/co/real_logic/sbe/generation/rust), [issue 813, Rust reinstatement](https://github.com/real-logic/simple-binary-encoding/issues/813).
- Crates: [turbofan-sbe](https://crates.io/crates/turbofan-sbe), [sbe_gen](https://crates.io/crates/sbe_gen), [ironsbe-codegen](https://crates.io/crates/ironsbe-codegen), [ergo-sbe](https://crates.io/crates/ergo-sbe), [wire-kit](https://crates.io/crates/wire-kit), [IronSBE repository](https://github.com/joaquinbejar/IronSBE).
- [RustSec advisory database](https://github.com/rustsec/advisory-db), commit `8b46c1ad6c00`.
