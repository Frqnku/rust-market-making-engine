# Lot 02 delivery — Market Data Engine

> **Capture format superseded.** Lot 02B replaced the JSON Lines v1 capture described below with the binary schema version 2 ([specification](../specs/02b-binary-capture.md), [delivery](02b-binary-capture.md)). JSON Lines v1 is no longer written or read by the product; the commands and results below are the Lot 02 record. Use `.mmcap` captures and `--export-capture` for inspection.

**Verdict** GO for Lot 03 on the standard profile. Offline qualification and the 60 s public Testnet smoke passed on Windows and WSL Ubuntu. Five items stay open and are listed under Limits: a longer soak, a Linux smoke, hosted CI, the capture-format decision, and the experimental `fast` profile.

Written for: engineers and the project owner reviewing the feed contract before the order-book lot.

## Summary

Lot 02 delivers a read-only public client for one Hyperliquid Testnet perpetual, `mm-app`, a runnable CLI, a capture in JSON Lines schema v1, and a verifier. The feed resolves metadata at startup, subscribes to `l2Book`, validates and normalizes every snapshot in exact fixed-point arithmetic, and publishes to two bounded queues guarded by a generation gate. The capture thread owns all file I/O.

The specification assumed a 3 s freshness threshold. Testnet measurements showed the documented default stream sends a 20-level book about every 5.2 s, so that threshold would reconnect in a loop. ADR 0004 records the resulting decision: `standard` is the default with a 10 s threshold, and the experimental `fast` profile is opt-in.

## Scope and deliverables

| Item | Status |
| --- | --- |
| Metadata request, exact symbol resolution, `szDecimals` 0..=6, duplicate and delisted rejection, 4 MiB cap, FNV-1a fingerprint | Done |
| TLS WebSocket to `wss://api.hyperliquid-testnet.xyz/ws`, subscription, exact acknowledgement check | Done |
| Ping/Pong handling with one outstanding heartbeat, 20 s interval, 5 s pong deadline | Done |
| Normalization, checked decimal parsing, validation of order, precision, crossing and depth | Done |
| Duplicate, reordered and same-timestamp handling, per-generation sequence, source-time window | Done |
| Generation gate, bounded market (256) and capture (1,024) queues, nonblocking reservations | Done |
| Reconnect with jittered exponential backoff (1 to 30 s), healthy-reset after 30 s | Done |
| Capture JSONL v1, `.partial` publication, footer, sync, verifier | Done |
| CLI `--symbol`, `--capture`, `--book-feed`, verifier mode, graceful stop within 5 s | Done |
| Counters, latency histograms, source-age range, periodic status | Done |
| Criterion benches for decode, validation and publication | Done |
| Book analytics, orders, private streams, dashboard, `trades` | Out of scope |

## Components

Created:

- `crates/hyperliquid` (`mm-hyperliquid`): `config`, `decimal`, `metadata`, `wire`, `book`, `clock`, `backoff`, `stats`, `gate`, `transport`, `websocket`, `source`. Tests live in `tests/` with a controlled transport in `tests/support`.
- `crates/app` (`mm-app`): `cli`, `clock`, `capture/{format,writer,reader}`, `consumer`, `session`, `runtime`, `main`. Tests cover the capture, consumer, session, binary and command line.
- `crates/engine` additions: `gate` (atomic generation gate with a terminal latch), `record` (feed events and capture messages), `view` (consumer eligibility).

Modified:

- `Cargo.toml` (workspace members, pinned workspace dependencies, release debug info), `Cargo.lock` (regenerated; it only lost entries from the earlier placeholder manifest).
- `ROADMAP.md`, `ARCHITECTURE.md`, `README.md`.

Added documents: ADR 0004 (profile), ADR 0005 (capture format and dependencies), this report, and the Lot 03 preparation in `docs/specs/03-order-book.md`.

## Architecture and data flow

```text
meta POST ──► metadata (startup, immutable mapping)
                     │
  WebSocket ──► source (single owner: state machine, dedup, generation)
                     │ decode borrowed ─► validate ─► one copy to owned snapshot
                     │ reserve capture slot, then market slot (nonblocking)
          ┌──────────┴──────────┐
  market queue (256)     capture queue (1,024)
          │                     │
  consumer (view + gate)   capture thread (file I/O, sync, publish)
```

1. The transport delivers a complete text message. The source stamps it with the session monotonic clock and local UTC before decoding, and checks wall-clock steps against the monotonic progress between observations.
2. The envelope is split without copying the payload. The book decodes straight into a preallocated buffer with bounded depth. Prices and sizes are parsed exactly into millionths; the side budget is enforced while decoding.
3. Validation checks size precision against `szDecimals`, strict ordering, duplicate levels and the uncrossed top. Source age must lie within the past and future tolerances.
4. Deduplication: an older time is dropped; an equal time with identical levels is dropped and keeps freshness; any other equal-time change or a newer time is accepted.
5. Publication reserves both queue slots first. If either is full, the gate is revoked and the generation ends. Only then are the update and the capture record sent. Both consumers share one immutable `Arc<MarketDataUpdate>`.
6. The consumer re-checks the gate on every use and expires its view on a timer. The capture thread writes records in order and publishes only after a clean footer.

Generations: the gate opens only after the matching acknowledgement and is revoked before any cleanup. A new connection needs a new acknowledgement and a first usable snapshot. The first snapshot has the same freshness deadline.

## Decisions and alternatives

| Decision | Alternatives and reasons |
| --- | --- |
| Profile `standard` by default, `fast` opt-in (ADR 0004) | `fast` by default would depend on an undocumented parameter and give 5 levels. A 3 s threshold on `standard` loops. |
| Exact decimal parser over `f64` or a decimal crate | Exactness at six places needs no rounding rules. The parser rejects signs, exponents and excess digits and never reports malformed input as overflow. |
| Books decoded directly into a reused buffer | Owned `Vec` per message would allocate on every message. One copy at publication is required because queues cross threads. |
| One `Arc` shared by market and capture | Two owned copies would double the publication cost. |
| Nonblocking reservations, capture slot first | Blocking would stall the transport. Reserving the capture slot first prevents a market-only publication. |
| Gate with terminal latch in one atomic word | Mutex-free; a writer failure cannot be overwritten by a reconnect. |
| Capture thread instead of async file I/O | Blocking `sync_all` stays off the transport executor. |
| JSON Lines v1 (ADR 0005) | SBE or a binary layout is an open decision; see Limits. |
| `rustls` with `ring` and bundled `webpki-roots` | Native roots would depend on the host store; the bundled set is pinned by the lockfile. |
| `ureq` with rustls for metadata | A minimal HTTP client that is reused by no other path; no redirects, no proxy, body cap. |
| Testnet and loopback destinations fixed in code | No configuration can redirect the feed. Loopback is used only by tests. |

## Dependencies

Every crate was checked with `cargo info` on 2026-12-01 and by reading its manifest in the registry. Advisories were not checked with a RustSec tool; see Limits.

| Crate | Version | License | MSRV | Features and use |
| --- | --- | --- | --- | --- |
| tokio | 1.54.1 | MIT | 1.85 | `macros, net, sync, time, rt-multi-thread, signal`; scheduling, bounded channels, timers |
| tokio-tungstenite | 0.30.0 | MIT | 1.85 | `connect, handshake, rustls-tls-webpki-roots`; WebSocket |
| tungstenite | 0.30.0 | MIT OR Apache-2.0 | 1.85 | pulled by tokio-tungstenite; frame limits |
| rustls | 0.23.46 | Apache-2.0 OR ISC OR MIT | 1.85 | `ring, std, tls12` |
| ring | 0.17.14 | Apache-2.0 AND ISC | 1.66 | TLS provider, pulled by rustls |
| webpki-roots | 1.0.12 | CDLA-Permissive-2.0 | 1.71 | bundled public roots. Its data license is not an OSI software license; review it before distribution. |
| ureq | 3.5.2 | MIT OR Apache-2.0 | 1.85 | `rustls` only (no gzip, no cookies, no native TLS); metadata request |
| serde | 1.0.229 | MIT OR Apache-2.0 | 1.56 | `derive, std`; decoding and encoding |
| serde_json | 1.0.154 | MIT OR Apache-2.0 | 1.71 | `std, raw_value` |
| tracing | 0.1.44 | MIT | 1.65 | `std` |
| tracing-subscriber | 0.3.23 | MIT | 1.65 | `fmt, std`; CLI only |
| futures-util | 0.3.34 | MIT OR Apache-2.0 | 1.71 | `sink, std`; WebSocket stream |
| criterion (dev) | 0.8.2 | Apache-2.0 OR MIT | 1.86 | benches only |
| dhat (dev) | 0.3.3 | MIT OR Apache-2.0 | not declared | allocation tests only |

All MSRVs are at most 1.86, below the pinned 1.91.1. No native-TLS, OpenSSL, or platform-verifier path is enabled. `cargo tree --workspace --locked -e normal` lists 135 packages in the normal graph, including the local crates. The dependency edges are `mm-app → mm-hyperliquid → mm-engine → mm-domain`.

## Optimizations and allocations

Measured by the `dhat` test `the_book_path_allocates_only_where_documented`:

- Splitting the envelope allocates 1 block and 8 bytes per message. This is serde_json's nesting stack while it skips the payload. It is accepted and asserted.
- Decoding and validating a 20-level book allocates 0 blocks across 1,000 iterations.
- Publishing one update allocates 3 blocks (1 shared `Arc` and one exact `Vec` per side), about 1,064 bytes, of which 960 bytes are level storage.
- Levels are 16 bytes each (`u64` price, `u64` quantity, `u32` count, padded).

Residual copies and allocations:

- One copy of both sides at publication, required because the two queues cross threads.
- The envelope split reads the payload twice (once to classify, once to decode). A second parse of a few hundred bytes was accepted to keep the classifier allocation-free.
- Capture encoding writes through a reused line buffer; no per-record allocation after warm-up apart from serde's internal state.

## Benchmarks and measurement method

Criterion 0.8.2, `cargo bench -p mm-hyperliquid --locked --bench market_data -- --warm-up-time 1 --measurement-time 5`, on Windows 11, Intel i9-12950HX, Rust 1.91.1 MSVC, `dev` profile as the benches default. Fixture: the Testnet BTC standard book (1,581 bytes, 20 levels per side).

| Stage | Median time | Throughput |
| --- | --- | --- |
| Envelope split | 1.9 µs | about 800 MiB/s |
| Decode and validate | 4.5 µs | about 300 MiB/s |
| Publication copy | 0.12 µs | not applicable |

Runs vary: a second run in the same session reported decode at −10 % and envelope split at +6 % against the first. Treat these numbers as a baseline, not a claim. The `dev` profile is not representative of release throughput; a release-profile rerun is recommended before Lot 11.

Runtime measurements from the release binary (`--release`, the smoke runs below), the counters report:

- Receipt to publication: p50 ≤ 22 µs, p99 ≤ 73–119 µs (bucketed upper bounds).
- Receipt to consumer dequeue: p99 ≤ 101–136 µs.
- Capture record write (encode plus buffered write): p50 ≤ 7.7 µs, p99 ≤ 21 µs.
- Capture queue peak: 1 in every run.

Under saturation the bounded queues hold the stated capacities; the controlled tests prove the overflow paths (see Tests).

## Automated tests actually run

Commands (Windows, `cargo` 1.91.1 MSVC, repository at its working tree):

- `cargo fmt --all -- --check` — passed after formatting.
- `cargo check --workspace --all-targets --locked` — passed.
- `cargo clippy --workspace --all-targets --locked -- -D warnings` — passed, zero warnings.
- `cargo test --workspace --locked` — passed.
- `cargo bench -p mm-hyperliquid --locked --bench market_data` — completed (numbers above).

Same gate under WSL Ubuntu 22.04.5 with `CARGO_TARGET_DIR` in the Linux home directory, toolchain `1.91.1-x86_64-unknown-linux-gnu`: fmt, check, clippy, and tests passed, and `cargo tree --workspace --locked -e normal` listed the local crates.

Test counts (last full run): 6 `mm-app` lib, 4 binary, 12 capture, 3 consumer, 7 session, 3 `mm-domain`, 15 `mm-engine`, 45 `mm-hyperliquid` lib, 1 allocation, 4 fixture, 5 metadata HTTP, 34 source scenarios, 8 WebSocket. All pass; none depends on venue network access.

Scenarios covered by the source suite (virtual time, controlled transport): acknowledgement before a book, mismatched or error acknowledgements, missing acknowledgement deadline, delayed acknowledgement inside its deadline, first-snapshot deadline, freshness extended only by accepted updates, equal and older timestamps, stale and future source time at both tolerance edges, wall-clock unavailable and stepped, 15 invalid-input classes, precision mismatch ending the run, unrelated and other-symbol traffic, empty sides, the fast profile never falling back, heartbeat and silent peer, a busy peer that cannot postpone deadlines, remote close with queued old updates, backoff curve and healthy reset, market overflow with immediate revocation, capture overflow (terminal), capture closed, a latched gate that cannot be reopened, a closed consumer, shutdown interrupting connect and backoff, a stalled capture at shutdown.

Session and capture tests: complete publication and qualification, record encoding (string u64, integer u32), empty session, unusable destinations, discard, no overwrite at publication, abandoned stream stays partial, each storage fault latches and does not publish, sequence errors, and verifier rejection of truncation, schema, gaps, inconsistent books and generations. Real-thread session tests prove a stalled writer overflows the bounded queue and a writer failure ends the run.

WebSocket tests against a loopback server: text round trip, limit boundary (256 KiB passes, one byte more fails), an oversize frame header rejected before payload, fragmented message bounded as a whole, control ping and close, abrupt disconnect, redirects not followed, and the source over a real socket.

## Manual procedures

Linux or WSL:

```sh
cargo run --locked -p mm-app -- --symbol BTC --capture ./btc-testnet.jsonl
# stop with Ctrl-C; then
cargo run --locked -p mm-app -- --verify-capture ./btc-testnet.jsonl
```

PowerShell (Windows):

```powershell
cargo run --locked -p mm-app -- --symbol BTC --capture .\btc-testnet.jsonl
# stop with Ctrl-C; then
cargo run --locked -p mm-app -- --verify-capture .\btc-testnet.jsonl
```

Expected: a log line `instrument resolved ... asset_index=3 size_decimals=5`, then `subscription acknowledged`, `first snapshot accepted`, `market view usable` with 20 levels per side. Every ten seconds a `status` line with `view=Usable`. On stop, `shutdown requested`, `generation ended ... reason="shutdown"`, a `session report` ending `result: COMPLETE`, and exit status 0. The verifier prints `QUALIFIED` and exits 0.

Opt-in experimental profile: `--book-feed fast` prints a warning and reports 5 levels per side with 3 s freshness.

## Testnet smoke results (real, public, read-only)

Host: Windows 11 Famille 10.0.26300, Intel i9-12950HX (16 cores, 24 threads), 32 GB RAM, Silent power plan, release build. Date: 2026-12-01, UTC 16:13–16:15. Network: direct from the host.

Observed venue facts:

- Metadata: HTTP 200, 16,829 bytes, 213 universe entries. BTC at index 3 with `szDecimals` 5 (ETH 4, SOL 2). MATIC is delisted and is rejected by the resolver.
- Acknowledgement: `{"channel":"subscriptionResponse", ... "nSigFigs":null,"mantissa":null,"fast":false}` for the standard request. The documented request omits `fast`, and the venue echoes `fast` as `false`. The verifier accepts both forms.
- Standard BTC: 20 levels per side, about 1,580 bytes; interval median 5.2 s (max 5.4 s). First snapshot about 0.7 s after subscribe.
- Fast BTC: 5 levels per side, about 470 bytes; interval median 0.52 s (max 1.4 s).
- Errors: a duplicate subscribe returns `{"channel":"error","data":"Already subscribed: ..."}`; this is recorded as a fixture.
- Heartbeat: `{"channel":"pong"}` answers `{"method":"ping"}`. No unsolicited pong.
- Source-to-local skew: local UTC minus venue time was between −398 ms and −203 ms in the standard run, and between −420 ms and +48 ms over the fast run (the upper value is a message with a fresher timestamp in transit). Venue timestamps were ahead of the host clock, within the 2 s future tolerance. The host clock itself reported an offset of about +0.79 s against `time.windows.com` in `w32tm` on this machine; the NTP reference was not synchronized to this run.

Runs (release build):

| Run | Profile | Duration | Result | Records | Snapshots | Bytes | Reconnects | Errors |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| A | fast | 60 s | COMPLETE, exit 0 | 116 | 114 | 100,641 | 0 | 0 |
| B | standard | 60 s | COMPLETE, exit 0 | 15 | 13 | 39,843 | 0 | 0 |
| C | standard | 25 s (earlier) | COMPLETE, exit 0 | 8 | 6 | 18,970 | 0 | 0 |

Both 60 s captures passed `--verify-capture` (exit 0). Captures are in `C:\Users\ugoti\AppData\Local\Temp\claude\9293a0ebe1ce28d4\07bdfdda-7467-4d07-8010-fb6207c49b5f\scratchpad\smoke\`: `fast-60s.jsonl`, `std-run2.jsonl`, `first.jsonl`. The file `std-60s.jsonl` in the same folder is from an earlier attempt in this session and was not used for any result; it also verifies, but its run was not recorded in the logs.

Not observed on Testnet: a real disconnect, a heartbeat timeout, a stale snapshot, an invalid book, or a venue error during streaming. These paths are qualified only with the controlled transport and the loopback WebSocket tests. The standard profile was run for 60 s, not for hours.

The `std.log` run for B also reported stable publication latency: receipt to publication p99 ≤ 73 µs.

## Known limits and residual risks

- The `fast` profile is experimental and undocumented. A venue change can remove it; the session would then fail rather than fall back.
- With `standard`, a usable view can be up to 10 s old. This is a qualification threshold, not a quoting threshold.
- Source-time checks rely on host UTC. A host clock step beyond 2 s invalidates the feed; the 0.79 s offset reported here is within tolerance but close to what a poorly synchronized host would show.
- Capture records what this process accepted. It cannot reconstruct missed venue updates or queue priority.
- Local sequence and generation numbers prove local ordering only, not venue continuity.
- Reconnect and recovery were exercised with a controlled transport and loopback sockets, not with a real Testnet disconnect.
- Only one 60 s run per profile was taken on Testnet. No soak test exists.
- Advisories were not checked with `cargo audit` or RustSec. The webpki-roots license needs review.
- Only the Windows host ran the smoke tests. WSL ran the automated gate.
- A clean clone was not tested. Hosted GitHub CI was not run.
- The capture format decision is open: JSONL v1 is implemented, and SBE is a candidate; see ADR 0005 and the Lot 03 specification.
- `publish_latency` and similar figures are bucketed upper bounds with at most 12.5 % error.

## Knowledge transfer

- **WebSocket.** A WebSocket message is a sequence of frames. Control frames (ping, pong, close) are handled by the protocol layer and are separate from the application heartbeat, which here is a JSON `ping` answered by `{"channel":"pong"}`. The server closes a connection after 60 s without outbound traffic, so the 20 s heartbeat keeps it alive.
- **L2 order book.** A level is a price, a size and a count of orders. An `l2Book` message is a complete snapshot of the visible depth, not a delta. Replacing the whole book atomically is therefore safe; applying deltas would need sequence numbers the venue does not provide.
- **Fixed-point arithmetic.** A price of 60475.5 is stored as the integer 60,475,500,000 millionths. Parsing is exact and rejects any digit beyond the sixth place, so no rounding decision is taken silently. Multiplying two such values needs `u128` and a later lot must check overflow.
- **Borrowing and ownership.** The decoder borrows strings from the receive buffer; the book buffer is reused; one copy crosses to the queues. A borrowed value cannot outlive the buffer, which the type system enforces.
- **Zero-copy and its limits.** The envelope is split without copying. It is not zero-copy overall: the two queues and the capture thread need owned data, and serde_json's skip stack allocates. The honest measure is the allocation count, asserted in tests.
- **Preallocation.** The book buffer reserves the configured depth once. Pushes beyond the depth are refused before the vector grows, so the allocation can never happen on the hot path after warm-up.
- **Bounded queues and backpressure.** Each queue has a fixed capacity. A producer reserves both slots before publishing, so a failed publication cannot leave one consumer ahead. A full queue is a policy event: the gate is revoked first, then the generation is ended.
- **Generation gates.** A generation identifies one connection attempt. The gate is a single atomic word: zero or a generation number, or a terminal latch. Consumers check it on every use, so queued data from an old generation is ignored even when the queue is backlogged.
- **Monotonic clocks.** Elapsed time and deadlines use the monotonic session clock. Venue and host UTC are used only to validate source age; they are never subtracted from monotonic time.
- **Reconnect backoff.** Delay doubles from 1 s to a 30 s cap; jitter draws between half and one and a half times the nominal delay, bounded by the floor and cap. A generation that lived 30 s resets the backoff. Tests inject jitter so the schedule is reproducible.
- **Deterministic capture and replay limits.** The capture is a sequence of accepted observations with explicit generation boundaries. Replay can reproduce what the engine saw, but not what the venue sent and dropped, and not queue timing. The footer and sequence checks detect truncation and gaps, not omissions upstream.

## Acceptance checklist

- [x] Metadata resolution, validation and precision bounds, including delisted and duplicate symbols.
- [x] Acknowledgement verified against symbol, aggregation, and profile; mismatches fail.
- [x] Full, empty, crossed, locked, over-depth, zero, malformed, overflow and trailing-zero books have fixtures and tests.
- [x] Heartbeat (JSON ping/pong and control frames) with a single outstanding request.
- [x] Reconnect backoff with virtual time and injected jitter.
- [x] Generation invalidation, including queued old updates.
- [x] Bounded queues, overflow paths, and capture failure latching.
- [x] Capture JSONL v1 with header, contiguous sequence, footer, `.partial` publication and verifier.
- [x] CLI with fixed Testnet routing and graceful stop within the 5 s deadline.
- [x] Opt-in Testnet smoke executed for both profiles, 60 s each.
- [x] Automated gate on Windows and WSL Ubuntu.
- [ ] Linux smoke run on WSL with a live venue.
- [ ] Hosted CI.
- [ ] Multi-hour soak.
- [ ] RustSec advisory check.
- [ ] Capture-format decision (SBE versus JSONL v1).

## Verdict

**GO** for Lot 03, Order Book Engine, on the standard profile with the 10 s threshold, and for the JSONL v1 capture as the baseline.

Conditions before the next release gate: run the Linux smoke, obtain a hosted CI result, run a soak of at least one hour, run a RustSec check, and decide the capture format. None of these blocks Lot 03 development, but each must be recorded before any claim beyond public read-only qualification.

**NO-GO** for the `fast` profile in any decision that depends on it, and for any signed, order-placing or Mainnet use.
