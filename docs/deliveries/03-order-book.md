# Lot 03 delivery — Order Book Engine

**Verdict** GO for final human approval. The human review approved Lot 03 subject to one fail-closed correction, now implemented (section 17): every failure that ends a generation revokes or latches the gate at its detection site, before any report. The approved decisions are implemented as specified: one 64-level depth limit across the pipeline, a domain `ValidatedBookSnapshot` invariant, a single-writer order book in fixed arrays with prefix sums, exact indicators, and a quotable view separated from diagnostics. Every gate passes on Windows and Linux (WSL), steady-state application and queries allocate nothing, the final benchmarks ran after the last production code change, and live Testnet runs on both platforms match an independent recomputation of every logged indicator. The binary capture layout and golden fixture are unchanged. No production dependency was added. Lot 04 has not started.

## 1. Executive summary

| Item | Result |
| --- | --- |
| Depth | `mm_domain::MAX_BOOK_DEPTH = 64` is the only limit: feed configuration `1..=64`, adapter decode buffer, domain snapshot, capture header, encoder and decoder, book storage. 65 and 1,024 are refused everywhere; nothing is truncated. |
| Invariant | `ValidatedBookSnapshot` (private fields, checked constructors): ≤ 64 levels per side, positive quantity and order count, strictly ordered and unique sides, not crossed or locked. It is the type of `MarketDataUpdate.snapshot`. |
| Book | `OrderBook` owns `BookDepth`: `[BookLevel; 64]` and `[CumulativeQuantity; 64]` per side plus lengths, 5,264 bytes inline, safe Rust, Array of Structures. Contextual checks before an infallible commit. |
| Indicators | Best bid and ask, spread, exact midpoint (`MidPrice { twice_atoms: u128 }`), cumulative quantities (prefix sums), exact imbalance (`i128 / u128`). No floating point in domain or engine. |
| Eligibility | `BookState::{Unavailable, Quotable, NonQuotable(reason)}`; `quotable_view(&gate, now)` re-checks gate, fault, clock, freshness and sides at each call; `diagnostic_view()` is separate. |
| Performance (WSL, 5 processes, mean) | Complete `apply`: 15.4 / 46.4 / 167.4 ns at 5 / 20 / 64 levels. Queries 0.4–4.5 ns; all queries combined about 12 ns; quotable view about 4 ns. |
| Allocations | 0 blocks for 2,000 applications and for every query at 5, 20 and 64 levels. Initialization 0 (inline storage). Owned event 3 blocks (feed thread). Diagnostic line 19–20 blocks (consumer, outside the engine). |
| Tests | 239 pass, 1 ignored, on Windows and Linux (190 before the lot; 235 at first delivery, 4 added by the final correction). CRC baseline build: 82 pass, 1 ignored, both platforms. Study: 16 pass. |
| Live | Windows and Linux 120 s standard-feed runs: 23 and 24 snapshots, all accepted, none rejected; 306 and 324 indicator values equal to an independent computation from the export; captures qualify and decode identically. |

## 2. Implemented scope

- Shared depth limit through the whole market data pipeline (section 3.1 of the request); documented that captures declaring more than 64 levels are no longer supported (none migrated or deleted).
- `mm-domain`: `BookLevel` (moved from `mm-engine`), `BookSide`, `check_book_sides`, `BookInvariantError`, `ValidatedBookSnapshot`, `Spread`, `MidPrice`, `CumulativeQuantity`, `Imbalance`, `ImbalanceError`.
- `mm-engine`: `OrderBook`, `BookDepth`, `BookView`, `QuotableView`, `BookState`, `NonQuotableReason`, `ApplyError`, `Applied`, `Discard`, `Admission`, `BookCounters`, `fill_cumulative_quantities`; `MarketView` and `ViewStatus` removed.
- `mm-hyperliquid`: depth range from the domain constant, buffer clamped to 64, structural validation through the domain function, owned snapshot built as a `ValidatedBookSnapshot`.
- `mm-app`: capture header and codec bounded by 64; qualification book rules through the domain function; replay events built as validated snapshots; the market consumer owns the `OrderBook`; diagnostic `book` status line, per-snapshot debug line, final book in the session report; `--imbalance-depth` option.
- Tests, benchmark harness and campaign, allocation qualification, replay cross-check, live cross-check tool, documentation, ADR 0006.

Not in scope and not started: order management, strategies, inventory, risk, private streams, trades, execution, backtesting, dashboard.

## 3. Architecture and ownership

```text
mm-domain   BookLevel, MAX_BOOK_DEPTH, check_book_sides, ValidatedBookSnapshot,
            Spread, MidPrice, CumulativeQuantity, Imbalance            (std only)
   ▲
mm-engine   MarketDataUpdate { generation, sequence, received_at, snapshot: ValidatedBookSnapshot }
            GenerationGate, OrderBook { BookDepth, context, fault, counters }   (depends on mm-domain only)
   ▲
mm-hyperliquid   decode → validate (precision + domain rules) → ValidatedBookSnapshot::from_slices
   ▲
mm-app      market consumer task = engine writer: owns the OrderBook, formats diagnostics
            capture thread: header/codec bounded by 64, qualification via domain rules
```

- One writer: the consumer task owns the book by value and is the only caller of `apply`. Readers borrow `BookView` or `QuotableView`; the borrow checker forbids mutation while a view lives.
- No mutex, `RwLock`, atomic book state, engine thread or async dependency. The only shared state the book reads is the existing atomic generation gate.
- Verified: `cargo tree -p mm-domain` has no dependency; `cargo tree -p mm-engine` has only `mm-domain`; no `tokio`, `serde`, adapter or application import and no `f32`/`f64` in either crate's source.

## 4. Data flow

```text
WebSocket text ─▶ decode_book (bounded by max_depth ≤ 64, refuses the 65th level)
  ─▶ validate_book: size precision (szDecimals) + check_book_sides
  ─▶ dedup / reorder rules ─▶ reserve capture and market slots
  ─▶ ValidatedBookSnapshot::from_slices (re-check of the copy, 2 exact-size Vecs)
  ─▶ Arc<MarketDataUpdate> ──▶ capture queue ─▶ writer (encode ≤ 64, decode, qualify, write)
                           └─▶ market queue ─▶ consumer: OrderBook::apply(&update, gate)
        apply: gate current? ─ no ─▶ Discarded(GenerationNotCurrent)
               generation faulted? ─ yes ─▶ Discarded(GenerationFaulted)
               instrument, generation order, sequence, receipt time ─ fail ─▶ Err, fault generation
               commit: BookDepth::replace (copy + prefix sums), metadata ─▶ Accepted
        consumer: state(gate, now) on update, gate change and freshness deadline
                  status timer ─▶ `book` line (diagnostic view, formatted outside the engine)
trading code (Lot 05+) ─▶ quotable_view(gate, now) ─▶ Some only when quotable
```

## 5. Memory layout

| Type | `size_of` | `align_of` | Note |
| --- | ---: | ---: | --- |
| `BookLevel` | 24 | 8 | `Price` 8 + `Quantity` 8 + `u32` 4 + 4 padding. The capture level is 20 bytes (`u64`, `u64`, `u32` little-endian, no padding): the in-memory and serialized forms are different representations. |
| `CumulativeQuantity` | 16 | 16 | `u128`; 16-byte alignment on x86-64 with Rust 1.77+. |
| `BookDepth` | 5,152 | 16 | 2 × (64 × 24 + 64 × 16 + `len`), padded. |
| `OrderBook` | 5,264 | 16 | `BookDepth` + instrument, freshness, metadata, fault, counters. |
| `MarketDataUpdate` | 88 | 8 | Owned event header; levels live in two heap `Vec`s. |

Levels are stored as an array of structures: a level's price, quantity and order count are adjacent, which is what replacement (whole-level copy) and top-of-book reads use. The book is 5.3 KB, which fits in the 48 KiB L1 data cache of a core of the test machine; no cache-miss figure was measured (WSL exposes no performance counters), so no cache claim is made. Unused slots hold a filler level (price 1 atom, quantity 0, count 0) and are never exposed: every accessor slices `[..len]`.

## 6. Structural and contextual invariants

| Rule | Where | Error |
| --- | --- | --- |
| ≤ 64 levels per side (checked before reading levels) | Domain (`check_book_sides`), adapter decode, capture codec | `DepthExceeded`; adapter `DepthExceeded`; codec `Depth` |
| Positive price | Type (`Price` is `NonZeroU64`) | unrepresentable |
| Positive quantity and order count | Domain; adapter decode; capture layout | `ZeroQuantity`, `ZeroOrderCount` |
| Bids strictly descending, asks strictly ascending (unique) | Domain | `Unordered`, `DuplicatePrice` (side and index) |
| Not crossed, not locked | Domain | `Crossed`, `Locked` |
| Instrument equals the book's | Engine | `InstrumentMismatch` |
| Gate names the update's generation | Engine | discarded, not an error |
| Generation not older than the stored one | Engine | `GenerationRegression` |
| Sequence contiguous, starting at 1 per generation | Engine | `SequenceGap` |
| Receipt time nondecreasing (equal allowed) | Engine | `ObservationTimeRegression` |
| Freshness `now − received_at < max_age`; `now ≥ received_at` | Engine, at each state or view request | `Stale`, `ClockFault` |

Empty and one-sided snapshots are valid and stored; they are never quotable. A contextual rejection faults the update's generation: later updates of that generation are discarded and the state reports `GenerationFaulted(error)` until a newer generation's snapshot is accepted. The persistence boundary keeps every Lot 02B rule; its book checks now call the domain function, so the rules exist once.

## 7. Financial formulas and exact arithmetic

| Indicator | Formula | Representation and bounds |
| --- | --- | --- |
| Spread | `ask − bid` | `Spread(NonZeroU64)`, exists only when `bid < ask`. |
| Midpoint | `(bid + ask) / 2` | `MidPrice { twice_atoms: u128 }` = `bid + ask` ≤ 2 × (2⁶⁴ − 1) < 2⁶⁵. Exact decomposition `integer_atoms + 0.5 × has_half_atom`; never rounded into a `Price` (executable rounding belongs to pricing). |
| Cumulative quantity at `n` | `Σ quantity[0..min(n, len)]` | Prefix sums in `u128`; `n = 0` or an empty side gives 0; `n` beyond the stored depth uses every level. A sum of up to 2⁶⁴ `u64` values fits a `u128`: overflow is impossible for any slice. |
| Imbalance at `n` | `(B − A) / (B + A)` | `Imbalance { numerator: i128, denominator: u128 }`, unreduced; checked add, checked conversion to `i128`, checked subtraction; `B + A = 0` gives `ImbalanceError::NoLiquidity`; −1, 0, +1 are exact (`numerator = −denominator`, `0`, `denominator`). |

The diagnostic line renders prices and the midpoint as exact decimals (a half atom becomes a seventh decimal digit, for example `60475.0000005`), the imbalance as the exact `numerator/denominator` and a six-decimal truncation for reading. Formatting uses integers only and runs in the consumer, never in the engine.

## 8. Freshness and generation state transitions

```text
                 no accepted snapshot ──────────────▶ Unavailable
accepted snapshot of generation g:
  gate latched ─▶ NonQuotable(GateLatched)
  gate revoked ─▶ NonQuotable(GateRevoked)
  gate names a faulted generation ─▶ NonQuotable(GenerationFaulted(error))
  gate names h ≠ g ─▶ NonQuotable(GenerationNotCurrent)      (reconnection, awaiting h's first snapshot)
  now < received_at ─▶ NonQuotable(ClockFault)
  now − received_at ≥ max_age ─▶ NonQuotable(Stale)
  empty / no bids / no asks ─▶ NonQuotable(EmptyBook | MissingBids | MissingAsks)
  otherwise ─▶ Quotable
```

- Delayed updates of an earlier generation are discarded by the gate check and cannot restore eligibility; a newer generation needs its own first snapshot (sequence 1).
- A one-sided snapshot replaces a two-sided book: no fallback to older levels.
- Freshness uses only `MonotonicNanos`. Thresholds: 10 s (`standard`, the documented qualification threshold) and 3 s (experimental `fast`, isolated). They are not validated quoting parameters; Lot 05 decides pricing freshness.
- The consumer re-evaluates the state on every dequeued update, every gate change and at `expires_at()`, so expiry is observed without traffic.

## 9. Files added and modified

**Added**: `crates/domain/src/{book,indicators}.rs`; `crates/engine/src/book.rs`; `crates/engine/tests/order_book.rs`; `crates/hyperliquid/tests/fail_closed.rs` (final correction); `crates/engine/benches/order_book.rs`; `crates/app/tests/{book_allocations,book_replay}.rs`; `tools/book_crosscheck.py`; `docs/adr/0006-order-book-engine.md`; `docs/benchmarks/03-order-book/` (`run.sh`, `summarize.py`, `README.md`, `results/`); this report.

**Modified by the final correction**: `crates/hyperliquid/src/source.rs` (invalidation at every detection site), `crates/app/src/session.rs` (revocation before the shutdown report), ADR 0006 (depth wording, decision 10), `ARCHITECTURE.md` and `ROADMAP.md` (future risk requirements), `docs/specs/03-order-book.md` (acquisition-time guarantee), this report.

**Modified**: `crates/domain/src/lib.rs`; `crates/engine/src/lib.rs`, `crates/engine/Cargo.toml` (bench target); `crates/hyperliquid/src/{book,config,source}.rs`, `crates/hyperliquid/tests/{source,allocations}.rs`, `crates/hyperliquid/benches/market_data.rs`; `crates/app/src/{consumer,session,cli,main}.rs`, `crates/app/src/capture/{container,layout,header,qualify,reader,writer,export}.rs`, `crates/app/tests/{common/mod,capture,format,consumer,session,allocations,export}.rs`, `crates/app/benches/capture.rs`; the study's imports, accessors and its codec-equivalence extremes (section 15); `README.md`, `ARCHITECTURE.md`, `ROADMAP.md`, ADR 0005, `docs/specs/{03-order-book,02-market-data,02b-binary-capture,ports,financial-model}.md`, `docs/{testing,glossary}.md`.

**Removed**: `crates/engine/src/view.rs` (`MarketView`, `ViewStatus`; replaced by the order book).

**After the final runs**: one documentation comment in `crates/app/src/capture/container.rs` was corrected (largest record 2,612 bytes at 64 levels, not 41,012 at 1,024); no code changed, and `cargo fmt --check` and Clippy were re-run clean on Windows.

**Unchanged**: `Cargo.lock` (142 packages, file untouched), the study lockfile, `crates/app/tests/fixtures/golden-v2.mmcap` (SHA-256 `82957d3f…8347`, last written 2026-12-01 21:13 UTC), the capture layout and schema identifiers.

## 10. Automated test results

Final qualification, after the final correction (2026-12-02 09:27 UTC on both platforms):

| Platform | fmt | check | clippy `-D warnings` | test | release build | allocation regression tests |
| --- | --- | --- | --- | --- | --- | --- |
| Windows 11 Home 10.0.26300, MSVC, Rust 1.91.1 | pass | pass | pass | 239 passed, 0 failed, 1 ignored | pass | pass (`mm-app` `allocations`, `book_allocations`; `mm-hyperliquid` `allocations`); 0 blocks for applications and queries at 5, 20, 64 levels |
| Ubuntu 22.04.5 on WSL 2, kernel 6.6.87.2, Rust 1.91.1 | pass | pass | pass | 239 passed, 0 failed, 1 ignored | pass | pass, same figures |

First delivery (08:45–08:50 UTC, before the correction): 235 passed, 1 ignored on both platforms; CRC baseline build 82 passed, 1 ignored on both (not re-run after the correction, which does not touch the capture code); study 16 pass (after the correction: study `cargo check` passes).

The ignored test is the existing golden-fixture regeneration helper. Per crate: `mm-domain` 18 (15 new); `mm-engine` 7 unit + 28 `order_book` (8 `MarketView` tests removed with it); `mm-hyperliquid` 104 (3 new at delivery, 4 in `fail_closed`); `mm-app` 82 (unit 19, `allocations` 1, `binary` 5, `book_allocations` 1, `book_replay` 1, `capture` 21, `consumer` 5, `export` 5, `format` 14, `integrity` 3, `session` 7). Study (separate workspace, Windows): fmt and Clippy clean, 16 pass.

Coverage of the requested cases:

| Area | Tests |
| --- | --- |
| Structural | valid books at depths 0, 1, 5, 20, 64; unordered and duplicate prices with side and index; crossed; locked; zero quantity and order count; empty and one-sided; 65 and 1,024 refused before any level is read (domain); adapter 64 accepted, 65 refused, buffer never grows; error mapping. |
| Replacement | 64 → 5 → 20 → 1 → 64 → 0 levels with all prefix depths; shorter snapshot hides used slots; empty and one-sided replacing two-sided; rejected updates leave levels, sums and metadata identical; `BookDepth` storage. |
| Indicators | best prices, spread, odd and even midpoint, `u64::MAX` prices and 64 levels of `u64::MAX` quantity, prefix sums at 0, 1, depth, depth + 1, 64, `usize::MAX`, balanced and skewed imbalance, exact ±1, zero denominator, overflow paths of `Imbalance`. 2,000 random books against an independent computation. |
| Generation and freshness | initial `Unavailable`; first snapshot; revocation and latch; reconnection; delayed previous-generation updates; sequence gap, repeat and non-1 start; instrument mismatch; receipt time regression and equal times; freshness at limit − 1 and limit; stale-on-arrival; recovery; clock fault; reason precedence; faulted generation recovery only through a new generation; 40 seeds × 600 random events against a reference model; identical traces for identical inputs. Consumer under virtual time: expiry without traffic, revocation with backlog, latch, sequence fault, final report indicators. |
| Capture regression | golden fixture byte-identical, CRC, truncation and bit-flip tests unchanged; header depth 64 accepted (64-level capture written and qualified), 65 and 1,024 refused by writer and reader; a raw 65- and 1,024-level record refused whatever the declared limit; export tests unchanged; replay of 9,000 snapshots through the book equal to an independent computation. |

## 11. Reproducible manual qualification

Prerequisites: the toolchain in [README](../../README.md); network access to public Hyperliquid Testnet for steps 3–6; Python 3 for steps 5 and 7.

| Step | Command | Expected |
| --- | --- | --- |
| 1 | `cargo fmt --all -- --check`; `cargo check --workspace --all-targets --locked`; `cargo clippy --workspace --all-targets --locked -- -D warnings`; `cargo test --workspace --locked`; `cargo build --workspace --release --locked` | All exit 0; 239 tests pass, 1 ignored. |
| 2 | `cargo test -p mm-app --locked --test book_allocations -- --nocapture` | Per depth: `owned event 3 blocks`, `OrderBook::new 0 blocks`, `2000 applications 0 blocks; queries 0 blocks`, diagnostic formatting about 20 blocks. |
| 3 | `cargo run --release --locked -p mm-app -- --symbol BTC --capture ./btc.mmcap --run-seconds 120 --log-level debug 2> run.log` | About 23 snapshots; `order book: accepted N, discarded 0, rejected 0, became quotable 1, final non_quotable (gate_revoked)`; a `last book:` line with depths 20/20. Linux: `result: COMPLETE`, exit 0. Windows: `COMPLETE, DURABILITY NOT ESTABLISHED`, exit 3. |
| 4 | `cargo run --release --locked -p mm-app -- --verify-capture ./btc.mmcap` and `--export-capture ./btc.mmcap --output ./btc.jsonl` | `QUALIFIED`, depth `(20, 20)`; `EXPORTED` (exit 0 Linux, 3 Windows). |
| 5 | `python3 tools/book_crosscheck.py ./btc.jsonl ./run.log`; `python3 tools/capture_crosscheck.py ./btc.mmcap ./btc.jsonl` | `snapshot age: monotonic per snapshot, 0 regressions`, `EQUAL`; capture `EQUAL …, header and all CRCs verified`. |
| 6 | `… --capture ./x.mmcap --max-depth 65` and `--imbalance-depth 0` | `error: invalid configuration: depth limit must be within 1..=64` and `error: imbalance depth must be within 1..=64`, exit 2, no file created. |
| 7 | `docs/benchmarks/03-order-book/run.sh` (Linux or WSL, idle) | `results/` rewritten; `summary.md` close to section 13; `allocations.txt` with 0 blocks for applications and queries. |

## 12. Live Testnet evidence (2026-12-02, public data, no credentials, final release builds)

| Item | Windows | Linux (WSL) |
| --- | --- | --- |
| Metadata | `BTC`, asset index 3, `szDecimals` 5, universe 213 | same |
| 120 s standard feed | 25 records, 23 snapshots, 20,827 bytes, 0 reconnects, 0 malformed | 26 records, 24 snapshots, 21,687 bytes, same counters |
| Order book | accepted 23, discarded 0, rejected 0; quotable from the first snapshot until shutdown revoked the gate | accepted 24, discarded 0, rejected 0; same |
| Snapshot age | monotonic per snapshot, max 5,354 ms (below 10 s) | monotonic, max 5,193 ms |
| Indicator cross-check (`book_crosscheck.py`) | EQUAL: 34 logged books (23 distinct), 306 values | EQUAL: 36 logged books (24 distinct), 324 values |
| Negative control | one changed imbalance numerator: `NOT EQUAL`, exit 1 | — |
| Capture | `QUALIFIED`, depth (20, 20); export 69,552 bytes; independent decoder EQUAL (2,898 values, all CRCs) | `QUALIFIED`; independent decoder EQUAL (3,024 values) |
| Session latency (histogram bounds) | receipt → publication p50 ≤ 26.6 µs; → consumer dequeue p50 ≤ 36.9 µs; capture write p50 ≤ 6.1 µs | ≤ 45.1 µs; ≤ 61.4 µs; ≤ 5.6 µs |
| Clean shutdown, exit status | run limit: drain 4.0 ms, `COMPLETE, DURABILITY NOT ESTABLISHED`, exit 3 | run limit: drain 11.1 ms, `COMPLETE`, durable, exit 0; SIGINT after 20 s: 4 snapshots, `COMPLETE`, qualified, exit 0 |

Example line (Linux, status): `book=instrument=1 generation=1 sequence=5 state=quotable reason=- bids=20 asks=20 best_bid=60565 best_ask=60584 spread=19 mid=60574.5 imbalance_levels=5 bid_qty=0.01733 ask_qty=0.00666 imbalance=+0.444768 imbalance_exact=10670/23990 age_ms=1709`.

Generation invalidation, stale data, reconnection and sequence faults did not occur live; they are covered by the deterministic tests of section 10 (engine, adapter source under a controlled transport and virtual time, consumer under paused time). Raw outputs are in the session scratchpad, not in the repository.

## 13. Performance and allocation results

**Environment** ([raw files](../benchmarks/03-order-book/)): Intel Core i9-12950HX, WSL 2 Ubuntu 22.04.5, kernel 6.6.87.2, Rust 1.91.1, workspace release profile (opt-level 3, `debug = "line-tables-only"`, no LTO), clocksource `tsc`, logical CPU 2, 5 independent processes, 100,000 timed operations per row after 20,000 warm-up, 4,096 distinct snapshots per depth. Started 2026-12-02 08:47 UTC, after the last production code change. Load average 5.25 before (the preceding build) and 8.61 after (the allocation test build at the end).

Mean ns per operation (median of 5 process means; range):

| Operation | 5 levels | 20 levels | 64 levels |
| --- | ---: | ---: | ---: |
| 1. Structural validation (`check_book_sides`) | 11.8 (11.7–16.1) | 42.6 (33.5–49.0) | 179.3 (133.3–193.6) |
| 2. Contextual validation (`admit`) | 2.7 (2.3–2.8) | 2.9 (2.1–5.0) | 3.0 (2.7–6.5) |
| 3. Snapshot application (`BookDepth::replace`) | 11.8 (9.7–14.7) | 36.4 (30.9–42.1) | 162.8 (127.7–199.5) |
| 4. Prefix sums, both sides | 7.7 (7.4–8.6) | 29.2 (25.9–36.9) | 150.2 (121.6–176.3) |
| 5. Best bid / best ask | 0.5 / 0.5 | 0.6 / 0.5 | 0.5 / 0.5 |
| 5. Spread / midpoint | 0.4 / 0.5 | 0.4 / 0.5 | 0.4 / 0.5 |
| 5. Cumulative quantity / imbalance | 2.3 / 4.2 | 2.4 / 4.5 | 2.5 / 4.2 |
| 6. All queries combined | 12.3 (10.2–26.6) | 13.0 (11.2–16.5) | 12.0 (10.1–17.2) |
| 7. Quotable view acquisition | 4.1 | 4.5 | 4.2 |
| 8. Complete `apply` | 15.4 (14.1–20.1) | 46.4 (40.3–51.8) | 167.4 (141.4–197.5) |
| Throughput of `apply` (M updates/s) | 64.9 | 21.6 | 6.0 |

Percentiles of individually timed samples (median across runs, timer cost about 23 ns at p50 included) for complete `apply`: 5 levels p50 33 / p95 38 / p99 50 / p99.9 70 ns; 20 levels 58 / 76 / 101 / 182 ns; 64 levels 154 / 290 / 385 / 531 ns. Every row with p95 and the coefficient of variation is in [`summary.md`](../benchmarks/03-order-book/results/summary.md). Queries are below the timer resolution individually; read their means.

Observations, without extrapolation: query and view costs do not depend on depth (O(1)); application grows linearly with depth and is dominated by the prefix sums (a dependent chain of 128-bit additions: about 150 of 167 ns at 64 levels); contextual validation is constant. At the observed Testnet cadence (one 20-level snapshot every 5.2 s) application uses about 46 ns per snapshot. The producer-side re-check of the owned copy costs one structural validation (42.6 ns at 20 levels), against 4.5 µs for the JSON decode and validation of a 20-level message measured in Lot 02.

**Allocations** (`dhat`, `crates/app/tests/book_allocations.rs`, release and debug identical):

| Origin | Blocks | Bytes |
| --- | ---: | ---: |
| Transport and owned-event construction (feed thread), per update at 5 / 20 / 64 levels | 3 | 344 / 1,064 / 3,176 |
| Engine initialization (`OrderBook::new`, inline storage) | 0 | 0 |
| Placing the book in its owner once (measured with a `Box`; the consumer future is boxed once by `tokio::spawn`) | 1 | 5,264 |
| Snapshot application, 2,000 updates per depth | 0 | 0 |
| All queries, state and view acquisition, 66 depths per side | 0 | 0 |
| `BookSummary::of` (copying indicator values) | 0 | 0 |
| Diagnostic formatting of one book line (consumer, outside the engine) | 19–20 | 790–822 |

The acceptance requirement, zero additional heap allocations during steady-state application and queries, is met. Processing is not zero-copy: application copies each level from the shared event into the engine-owned arrays by design.

## 14. Technical trade-offs

- **Validated type on the event versus validation in the engine.** The invariant travels with the data, so the engine checks only context and invalid books are unrepresentable for the writer and the book. Cost: the producer checks its decode buffer and the domain constructor re-checks the copy (one extra linear pass on the feed path), and Lot 02B writer tests that injected invalid books were replaced by tests proving the type refuses them and the reader still refuses them in raw frames.
- **Prefix sums at application.** O(depth) per snapshot buys O(1) for every depth query. Snapshots arrive every 0.5–5 s while later lots will query many times per decision. Cost measured: about 150 ns at 64 levels.
- **`u128` cumulative quantities.** Removes any overflow case (a 64-level side sums below 2⁷⁰) at the price of 16-byte entries (2 KB of the 5.3 KB book) and wider additions.
- **Non-quotable reasons as an enum with precedence.** Explicit and testable; adding a reason is a source change that review sees.
- **Faulting a generation on a contextual error.** Fail closed: one gap makes the generation untrusted. Recovery depends on the source reconnecting; no engine-to-source request exists yet.
- **`MarketView` removed.** One eligibility model instead of two; the adapter and consumer tests now exercise the real book.
- **`BookDepth` public.** Needed to benchmark application separately from context; it accepts only validated snapshots and carries no eligibility, so it cannot be used to trade on stale data.
- **No double buffer.** Replacement is an infallible in-place copy; a second buffer would double memory without making anything safer.

## 15. Known limitations

- A faulted generation stays non-quotable until the source reconnects for its own reasons (heartbeat, staleness, transport). An explicit recovery mechanism is required no later than Lot 07 (architecture and roadmap).
- A `QuotableView` guarantees eligibility at acquisition time only. The Lot 07 risk engine and execution authorization boundary must recheck generation validity and freshness before authorizing order emission; nothing in Lot 03 enforces this downstream.
- Live runs and benchmarks of sections 12 and 13 predate the final correction. The correction changes only adapter and session failure paths, not the engine code the benchmarks measure; a 60 s live smoke with the corrected binaries passed on both platforms (section 17). The stop request itself (signal or run limit) is logged by the runtime before the session revokes the gate; it is a requested stop, not a market data failure.
- The source's in-generation failures and terminal persistence failures were audited; the connect and subscribe phases still log before the idempotent revocation in `supervise`, because the gate names no generation there (it is opened only after the acknowledgement), so there is nothing to revoke at detection.
- The book refuses to join a generation mid-stream (sequence must start at 1). Live consumption always starts at the generation start; a replay must start at a generation boundary.
- Live runs exercised only the nominal path (one generation, two-sided books, half-dollar midpoints); half-atom midpoints, one-sided books, faults and reconnection are covered offline only.
- Benchmarks on one virtualized laptop: no bare-metal, cache-miss or cross-core measurement; run means vary up to about 1.5× between processes for the smallest operations.
- Captures declaring `max_depth` above 64 no longer qualify. All captures produced by this project declared 64 (the default since Lot 02); none were migrated or deleted.
- The study's codec-equivalence fixture changed two extreme records that are now invalid books (a zero-quantity level and a crossed 64/64 book) to the closest valid extremes; the study's recorded results and its frozen JSON Lines code are unchanged.
- Hosted CI has still not run; no soak test.

## 16. Knowledge transfer and interview preparation

- **Fixed arrays.** `[BookLevel; 64]` has its size known at compile time; it lives inline in its owner, so there is no allocator call, no capacity growth and no pointer to chase. A logical `len` says how much is valid; the rest is filler that the API never exposes (`&levels[..len]`). Trade-off: memory is reserved for 64 levels even when the venue sends 20; a type-level limit forces deeper data to be refused rather than silently stored.
- **AoS versus SoA.** Array of Structures keeps each level's fields together (good for copying whole levels and reading the top of book); Structure of Arrays keeps one field contiguous across levels (good for vectorized scans of one field, such as summing quantities). With O(1) queries from prefix sums and whole-level replacement, AoS fits; SoA would be justified only by a profile showing field scans dominate.
- **Ownership and single writer.** The consumer owns the `OrderBook` by value; `apply` takes `&mut self`, so the compiler guarantees one mutator at a time without a lock. Determinism follows: the state depends only on the ordered inputs and the clock values passed in.
- **Borrowing.** `quotable_view` returns `QuotableView<'_>`, a borrow of the book. While it lives, `apply` cannot be called: a reader can never observe a half-replaced book. Diagnostics copy values out (`BookSummary`) instead of holding the borrow.
- **Invariant types ("parse, don't validate").** `ValidatedBookSnapshot` has private fields and only checked constructors, so holding one proves the rules hold. Every consumer downstream relies on the type instead of re-checking, and impossible states (crossed book in the writer) become unrepresentable rather than tested for.
- **Prefix sums.** Store `S[i] = q[0] + … + q[i]`; the quantity of the first `n` levels is `S[n−1]` in O(1), and any range `[a, b]` is `S[b] − S[a−1]`. Building costs O(n) once per snapshot.
- **Exact financial arithmetic.** Prices and quantities are integer atoms. A midpoint of two odd-sum prices has a half atom: keep `bid + ask` and an implicit denominator 2 rather than rounding. Imbalance is kept as an unreduced fraction of integers; comparisons and display convert at the edge. Width analysis (`u64 + u64 < 2⁶⁵`, 64 × `u64` < 2⁷⁰) proves which operations cannot overflow; the others are checked and return typed errors, never saturate.
- **Cache locality.** The whole book (5.3 KB) fits in L1d; top-of-book reads touch the first cache lines of each side; a 20-level replacement writes about 1.6 KB of contiguous memory. These are structural arguments, not measurements: the measured result is that queries cost about 0.5–4.5 ns.
- **Deterministic state machines.** States (`Unavailable`, `Quotable`, `NonQuotable(reason)`) are a pure function of the stored book, the fault marker, the gate and `now`. With a virtual clock, identical inputs give identical state traces (tested), which is what deterministic replay in Lot 09 needs. Revocation is level-triggered through the gate, so a backlog of old updates cannot delay or reverse it.
- **Likely interview questions.** Why not truncate deeper snapshots? (Silent data loss changes depth and imbalance.) Why can the commit not fail halfway? (All checks first; the only fallible step borrows the destination before writing; additions cannot overflow.) Why `u128` for sums? (Overflow-free by width.) How do you stop a stale or old-generation book from being traded? (`quotable_view` re-reads gate and clock on every call; delayed updates are discarded by generation.) Why are benchmark percentiles near 20 ns for sub-nanosecond queries? (Timer cost; use the mean of a batch.)

## 17. Final fail-closed correction (human review, 2026-12-02)

**Audit.** Every path that ends a generation was traced from detection to the gate operation.

| Path | Before | After |
| --- | --- | --- |
| Live generation failures: pong deadline, freshness deadline, heartbeat send failure or timeout, peer close, transport end, binary or oversize frame, protocol error, invalid book or decimal, size precision, profile mismatch, source time stale or ahead, wall-clock fault, venue error, decode error | Warning (and counter) at detection; revocation only after `run_generation` returned, in `supervise` | `invalidate` revokes first, then counter and warning |
| Market queue full | Revoke, then warning (already correct) | Unchanged order, through `invalidate` |
| Market queue closed (consumer gone), sequence exhaustion | No gate action until `supervise` | Revoked at detection |
| Capture queue full | Latch, then warning (already correct) | Unchanged order, through `invalidate` |
| Capture owner closed: in `publish`, `record`, the end marker, completion, or observed by an interrupt in any phase | Revoked in `supervise`, latched only in `run()`, after an awaited connection close | Latched at detection |
| Shutdown interrupt | Revoked in `supervise` after return | Revoked at detection |
| Session shutdown request | `info!("shutdown requested")` then revoke | Revoke, then report |
| Connect and subscribe failures | Logged; gate names no generation (opened only after the acknowledgement) | Unchanged: nothing to revoke; the idempotent revocation in `supervise` remains |
| Capture writer failure (capture thread) | Latch, then error (already correct) | Unchanged |
| Order book contextual rejection | Fault recorded inside `apply` before the consumer logs (already correct) | Unchanged |

**Implementation.** `MarketDataSource::invalidate(exit)` latches the gate for a terminal persistence failure (`CaptureOverflow`, `CaptureClosed`) and revokes it otherwise, then returns the exit; each detection site constructs its exit through it before logging, counting, awaiting or cleaning up. Revocation and latching are idempotent, so the existing revocation in `supervise` and the latch in `run()` remain as backstops. The distinction between recoverable invalidation (revoke, reconnect) and terminal persistence failures (latch, run incomplete) is unchanged. No new revocation case was introduced: every path invalidated earlier was already invalidated later, and paths that keep the generation (ignored channels, other symbols, duplicates, reordered and pre-acknowledgement books, unsolicited pongs) still do not revoke.

**Regression tests** (`crates/hyperliquid/tests/fail_closed.rs`, controlled transport, paused virtual time). A `tracing` subscriber reads the gate synchronously inside every warning and error the source emits, so ordering is checked at the instant of each report, without timing assumptions.

| Test | Proves |
| --- | --- |
| `every_recoverable_failure_revokes_before_it_is_reported` | Six live generations ended by peer close, crossed book, venue error, stale source time, freshness deadline and transport end: every warning observes a revoked (not latched) gate. |
| `queued_snapshots_cannot_restore_eligibility_after_revocation` | A quotable book becomes non-quotable on failure; three snapshots of the revoked generation still queued are each discarded and never give a quotable view; recovery is unchanged (one reconnection, a new generation, quotable only after its first snapshot, gate never latched). |
| `a_persistence_failure_latches_before_it_is_reported_and_survives_reconnection` | The capture-overflow warning observes a latched gate; no reconnection is attempted; no later generation can reopen the gate, and revocation does not clear the latch; a queued snapshot gives `GateLatched`. |
| `a_closed_capture_owner_latches_the_gate_for_the_session` | A closed capture owner ends the run with the gate latched and no reconnection. |

Mutation check: with `invalidate` reduced to returning its argument (the previous behavior), the first and third tests fail; with only the latch removed, the third fails. Both pass with the fix. The existing source, consumer and session tests (reconnection, backoff, overflow, shutdown) pass unchanged.

**Live smoke after the correction** (60 s, standard feed, corrected release binaries): Windows 12 snapshots, accepted 12, rejected 0, `COMPLETE, DURABILITY NOT ESTABLISHED`, exit 3, capture qualified, indicator cross-check EQUAL (153 values); Linux 12 snapshots, `COMPLETE`, durable, capture qualified, cross-check EQUAL (162 values).

**Documentation.** ADR 0006: the 20-level depth is described as observed Testnet feed behavior, not a protocol guarantee; decision 10 records the ordering rule and the future requirements. `ARCHITECTURE.md` (queue and recovery policy) and `ROADMAP.md` (Lots 03 and 07) record that a `QuotableView` guarantees eligibility only at acquisition, that risk and execution authorization must recheck generation and freshness before order emission, and that faulted generations need an explicit recovery mechanism by Lot 07. None of these future mechanisms is implemented.

**Unchanged.** No dependency (`Cargo.lock` untouched, 142 packages), no `unsafe`, no capture format change, no change to the engine, domain or capture code, no Lot 04 work.

## 18. Acceptance checklist

- [x] Spec updated with the approved decisions before implementation; ADR 0006 records them; ADR 0005 amended for the depth restriction.
- [x] `MAX_BOOK_DEPTH = 64` single authoritative constant enforced in configuration, adapter, domain, capture header, codec and book; 1..=64 accepted; oversized data refused; layout, schema identifiers and golden fixture unchanged; obsolete 1,024 limit removed.
- [x] Fixed arrays `[BookLevel; 64]` per side with separate lengths, standard safe Rust, filler never exposed; AoS; `size_of`/`align_of` measured and distinguished from the 20-byte serialized level.
- [x] Complete replacement after all contextual checks; infallible commit; shorter snapshots replace completely; no allocation, double buffering, sorting, locks or pointer swap.
- [x] Single writer, borrowed immutable views; no mutex, `RwLock`, worker thread, shared mutable book or async dependency.
- [x] `ValidatedBookSnapshot` with private fields and checked construction integrated in the event contract; no structural re-validation in the engine; persistence boundary guarantees retained.
- [x] Hybrid indicators: O(1) best prices, spread, midpoint and imbalance; prefix sums at application; checked, wide integer arithmetic; documented depth rules.
- [x] Exact `MidPrice { twice_atoms: u128 }` and `Imbalance { numerator: i128, denominator: u128 }`; odd, even and maximum values, ±1, 0 and zero denominator tested.
- [x] State model with explicit reasons; `quotable_view(gate, now)`; diagnostic API separate; every listed eligibility rule tested; monotonic time only; 10 s standard threshold preserved; `fast` isolated.
- [x] Consumer integration preserving queues, capture-first publication, gate, capture thread, reconnect and overflow policies; diagnostic CLI output with every requested field, outside the engine.
- [x] Unit, integration and deterministic property-style tests for all listed cases; capture regression tests.
- [x] Release benchmarks of the eight operations at 5, 20, 64 levels on WSL, multiple processes, percentiles, throughput, variance, environment; allocation counts by origin; memory footprint; raw results and scripts in `docs/benchmarks/03-order-book/`; run after the last production change.
- [x] Live standard-feed runs on Windows and Linux with metadata, continuous application, independent indicator cross-check, monotonic age, capture verification, export and clean shutdown; platform exit statuses preserved (3 Windows, 0 Linux).
- [x] Final gates, allocation qualification, capture and CRC baseline regression, dependency and boundary checks on both platforms.
- [x] Architecture, roadmap, README, specifications, testing and glossary updated; this report.
- [x] Final correction: invalidation before reporting on every generation-ending path; persistence failures latched at detection; deterministic regression tests with a mutation check; future risk requirements documented; ADR 0006 depth wording corrected; final qualification on both platforms.
- [ ] Final human approval of this lot.

## 19. GO / NO-GO

**GO** for final human approval of Lot 03. The review's correction is implemented with minimal, targeted changes in the adapter source and the session, proven by deterministic regression tests that fail without it; formatting, checks, Clippy, all 239 tests, release builds and the allocation regression tests pass on Windows and Linux; a live smoke with the corrected binaries passed on both platforms. Remaining limitations (section 15) are documented requirements for Lot 07, not defects of this lot. **NO-GO** for starting Lot 04 until the owner approves.