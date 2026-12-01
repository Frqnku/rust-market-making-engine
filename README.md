# Rust Market-Making Engine

A Rust engine for studying market making in perpetual futures. The first instrument is BTC-PERP, mapped to Hyperliquid's native `BTC` perpetual. The architecture supports one configured instrument per process.

Lot 02 provides a read-only public client for Hyperliquid Testnet, with validated `l2Book` snapshots, a generation gate and bounded queues. Lot 02B stores the session in a checksummed binary capture, the only capture format. Lot 03 maintains an engine-owned L2 order book (at most 64 levels per side) with exact best prices, spread, midpoint, cumulative depth and imbalance, and separates a quotable book from one kept for diagnostics. Lot 04 adds order and position management: a single-writer trading state with the order lifecycle, preallocated order storage, deduplication, weighted average cost accounting, fees, funding, exposure reservations and reconciliation requirements, exercised offline (no venue orders yet). Lot 05 prices quotes from the book, the position and a volatility estimate, and recommends passive quote intentions (no order is sent). Paper execution, deterministic backtesting, signed Testnet execution, and a read-only Leptos dashboard are planned. Mainnet, real capital, and concurrent multi-market trading are outside the MVP.

Record a short Testnet capture (public, read-only, no credentials):

```sh
cargo run --locked -p mm-app -- --symbol BTC --capture ./btc-testnet.mmcap
# Ctrl-C to stop (or add --run-seconds 60), then qualify the published capture
cargo run --locked -p mm-app -- --verify-capture ./btc-testnet.mmcap
# Optional: a JSON Lines rendering for inspection only, never a capture input
cargo run --locked -p mm-app -- --export-capture ./btc-testnet.mmcap --output ./btc-testnet.jsonl
```

While it runs, the process logs a `book` line every `--status-interval-secs` (instrument, generation, sequence, state and reason, depths, best prices, spread, exact midpoint, imbalance over `--imbalance-depth` levels, snapshot age); `--log-level debug` adds one `book applied` line per snapshot, which `python3 tools/book_crosscheck.py <export.jsonl> <log>` recomputes independently from the export. The capture appears under its name only after a clean stop; until then it is a `.partial` file that never qualifies. Exit status 0 means complete and durable; 3 means published but the directory entry was not confirmed durable, which is always the case on Windows (no directory sync in the standard library). The byte layout is in the [binary capture specification](docs/specs/02b-binary-capture.md). The experimental `--book-feed fast` profile is documented in [ADR 0004](docs/adr/0004-book-stream-profile.md). The [Lot 02](docs/deliveries/02-market-data-engine.md) and [Lot 02B](docs/deliveries/02b-binary-capture.md) deliveries list the results and limits.

## Install and verify

Install [Rustup](https://rustup.rs/) and a native linker. Linux CI uses Ubuntu 24.04 with the default C toolchain. On Windows, use the MSVC Rust host and Visual Studio Build Tools with the C++ workload and Windows SDK.

Run from the root of the checkout. `rust-toolchain.toml` pins Rust 1.91.1, rustfmt, and Clippy.

```sh
rustc -Vv
cargo -V
cargo fmt --all -- --check
cargo check --workspace --all-targets --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo build --workspace --release --locked
```

Capture benchmarks (release mode) run with `cargo bench -p mm-app --bench capture -- codec`; the other modes (`capture`, `flushed`, `replay`) are documented at the top of `crates/app/benches/capture.rs`. Order book benchmarks run with `cargo bench -p mm-engine --bench order_book`; the reproducible Linux campaign is `docs/benchmarks/03-order-book/run.sh`. Allocation checks: `cargo test -p mm-app --locked --test book_allocations -- --nocapture`. Order and position management: `cargo run --locked -p mm-app -- --order-scenario` runs the offline end-to-end scenario (expected output: `crates/app/tests/fixtures/order-scenario.txt`), `cargo test -p mm-app --locked --test order_allocations -- --nocapture` qualifies allocations, `cargo bench -p mm-engine --bench order_position` measures it, and `docs/benchmarks/04-order-position-management/run.sh` is the Linux campaign. Lot 04-R1: `python3 tools/accounting_oracle.py verify crates/domain/tests/fixtures/accounting-vectors.txt` recomputes the accounting boundary vectors with arbitrary precision, and `docs/benchmarks/04-r1-accounting-integrity/run.sh` reruns the campaign and compares it with Lot 04. Lot 04-R2 (accounting restatement and recovery): `cargo test -p mm-engine --locked --test r2_restatement` runs the regressions, `cargo test -p mm-app --release --locked --test restatement_allocations -- --nocapture` qualifies restatement memory, `cargo bench -p mm-engine --bench restatement` measures it (sizes as arguments), and `docs/benchmarks/04-r2-accounting-recovery/run.sh` is the Linux campaign; the offline scenario includes a restatement step. Lot 04-R3 (execution authorization, evidence authority, strict recovery boundary, recovery memory budget): `cargo test -p mm-engine --locked --test r3_final_safety` runs the regressions (including reproductions of the defects found on the Lot 04-R2 code), `cargo bench -p mm-engine --bench restatement` also times the constant-cost recovery operations, and `docs/benchmarks/04-r3-final-safety/run.sh` is the Linux campaign. `TradingConfig::new` is venue-connected and refuses every placement in this build; offline uses set `mode: ExecutionMode::Simulation`.

Lot 05 adds pricing and quote generation (`mm_engine::pricing`): exact market features and fair value (midpoint or best-level microprice), a time-normalized EWMA volatility estimator, fixed spread with inventory skew, dynamic spread and an Avellaneda–Stoikov rolling-horizon adaptation, venue-normalized passive quote intentions and repricing recommendations. Quote intentions authorize nothing and no order is sent. `cargo run --locked -p mm-app -- --pricing-scenario` runs the offline pricing scenario (expected output: `crates/app/tests/fixtures/pricing-scenario.txt`); `cargo test -p mm-engine --locked --test pricing_integration` checks the invariants and the cross-platform determinism digest; `cargo test -p mm-app --release --locked --test pricing_allocations -- --nocapture` qualifies allocations; `python3 tools/pricing_oracle.py verify crates/engine/tests/fixtures/pricing-vectors.txt` recomputes the numerical vectors with 50-digit arithmetic; `cargo bench -p mm-engine --bench pricing` measures it and `docs/benchmarks/05-pricing-market-making/run.sh` is the Linux campaign. All pricing parameters in the repository are illustrative, not calibrated.

`mm-domain` supplies the instrument ID, side, timestamp, price and quantity types, the book level, the `ValidatedBookSnapshot` invariant and exact indicators. `mm-domain` also supplies the order lifecycle (`Order`), identifiers, signed amounts and weighted average cost accounting. `mm-engine` supplies the monotonic clock contract, the normalized market data events and the `OrderBook`. It also supplies the `TradingState` (order manager, position manager, reconciliation, execution events, in-memory journal and replay). See the [Phase 01 delivery](docs/deliveries/01-engineering-foundations.md) for a manual walkthrough.

Lot 06 adds independent inventory policy and passive unwinding. Run the offline scenario with `cargo run --locked -p mm-app -- --inventory-scenario`. Verify the independent numerical vectors with `python3 tools/inventory_oracle.py verify crates/engine/tests/fixtures/inventory-vectors.txt` and run `cargo bench --locked -p mm-engine --bench inventory` for the release measurement. [Specification](docs/specs/06-inventory-management.md) · [Qualification](docs/benchmarks/06-inventory-management/README.md)

Lot 06-R1 qualifies hard size and price limits in integrated repricing, amendment reservation reuse and passive unwind boundaries. [Delivery and reproduction commands](docs/deliveries/06-r1-inventory-safety.md)

Lot 07 adds the independent simulation execution boundary. Run `cargo run --locked -p mm-app -- --risk-scenario` and compare against `crates/app/tests/fixtures/risk-scenario.txt`. The scenario exercises readiness, shared budgets, permit expiry, uncertainty, halt and recovery. Run `python3 docs/benchmarks/07-risk-management/qualify.py <platform>` for the offline acceptance campaign. [Risk specification](docs/specs/07-risk-management.md) · [Delivery](docs/deliveries/07-risk-management.md)

Lot 07-R1 extends the same scenario with continuity faults, writer replacement and qualified recovery. [Reproduction and delivery](docs/deliveries/07-r1-risk-safety.md)

Lot 08-A delivers the signing and durable journal foundations and read-only Testnet observation. Lot 08-B exercises the signed offline handoff, journal worker and simulated restatement replay with `cargo run --locked --offline -p mm-app -- --execution-scenario`. The Testnet execution command exits held. [Operator runbook](docs/08-testnet-runbook.md) · [Lot 08-A](docs/deliveries/08-testnet-execution.md) · [Lot 08-B](docs/deliveries/08-b-execution-gateway.md)

Lot 08-B2 runs the offline scenario through the reusable execution runtime. For platform gates, process-kill tests, mutation campaigns and benchmark reproduction, see the [delivery](docs/deliveries/08-b2-runtime-integration.md) and [qualification commands](docs/benchmarks/08-b2-runtime-integration/README.md).

Lot 08-B3 requalifies the same final source on Windows and Linux (WSL2), with audit probes, mutations, a fresh RustSec audit, benchmarks and a cross-platform comparison. See the [delivery and reproduction commands](docs/deliveries/08-b3-final-qualification.md).

Lot 08-B4 keeps halt, emergency cancellation, timeout and restart available after ordinary WAL or risk fact exhaustion, and reports manual halt durability. See the [delivery and reproduction commands](docs/deliveries/08-b4-recovery-emergency-capacity.md).

Lot 08-C adds read-only Hyperliquid account data: typed Testnet account scope, strict normalization of orders, fills, funding and margin, paginated history with explicit completeness, observation-session fencing and a reconciliation coordinator. Venue-observed evidence verifies local state and fails closed but never resolves an obligation, and execution stays unavailable. `cargo run --locked --offline -p mm-app -- --testnet-observe-plan <CONFIG>` prints the read-only campaign and its approval digest; `--testnet-observe <CONFIG>` runs only with that digest in the configuration. Run `python docs/benchmarks/08-c-private-data-reconciliation/qualify.py <platform>` for the offline campaign. [Specification](docs/specs/08-c-private-data-reconciliation.md) · [Delivery and reproduction commands](docs/deliveries/08-c-private-data-reconciliation.md)

Lot 08-C-R2 attributes venue funding in the engine and refuses any settlement it cannot trace to its own position ([ADR 0020](docs/adr/0020-funding-attribution-and-payload-revision.md)), supports only the standard account mode ([ADR 0021](docs/adr/0021-standard-account-mode.md)) and upgrades `serde_json` to 1.0.157. `cargo test -p mm-engine --locked --test r2_funding_attribution --test r2_attribution_fence --test r2_attribution_trace -- --nocapture` runs the attribution scenarios and the seeded venue simulation, `cargo test -p mm-app --release --locked --test attribution_allocations -- --nocapture` qualifies its memory, `cargo test -p mm-hyperliquid --locked --test serde_json_advisories` reproduces the advisories, and `cargo bench -p mm-engine --bench attribution` measures the attribution path. `python docs/benchmarks/08-c-r2-funding-account-security/qualify.py <platform>` is the offline campaign. [Delivery and reproduction commands](docs/deliveries/08-c-r2-funding-account-security.md)

## Project references

- [Architecture and ownership](ARCHITECTURE.md)
- [Roadmap and acceptance gates](ROADMAP.md)
- [Architecture decisions](docs/adr/)
- [Market Data Engine specification](docs/specs/02-market-data.md)
- [Binary capture specification](docs/specs/02b-binary-capture.md)
- [Order Book Engine specification](docs/specs/03-order-book.md)
- [Order and Position Management specification](docs/specs/04-order-position-management.md)
- [Pricing and Market Making specification](docs/specs/05-pricing-market-making.md)
- [Inventory Management specification](docs/specs/06-inventory-management.md)
- [Private data and reconciliation specification](docs/specs/08-c-private-data-reconciliation.md)
- [Financial units and rounding](docs/specs/financial-model.md)
- [Testing](docs/testing.md), [performance](docs/performance.md), [security](docs/security.md), and [glossary](docs/glossary.md)
- [Shared agent instructions](AGENTS.md)
