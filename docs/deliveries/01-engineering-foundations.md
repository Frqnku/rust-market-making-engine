# Phase 01 delivery — Engineering Foundations

**Verdict** GO for Lot 02, Market Data Engine.

## Summary

The working directory was empty and had no Git metadata. Phase 01 delivers a Rust 1.91.1 workspace, a venue-independent domain, runtime-neutral snapshot and clock contracts, Linux CI configuration, and English handoff documentation. The target is a single BTC-PERP instrument with public market data, signed execution on Hyperliquid Testnet, and paper execution. Mainnet, real capital and concurrent multi-market trading are outside the MVP.

## Implementation and repository tree

```text
.
├── .gitattributes
├── .github/
│   └── workflows/
│       └── ci.yml
├── .gitignore
├── AGENTS.md
├── ARCHITECTURE.md
├── CLAUDE.md
├── Cargo.lock
├── Cargo.toml
├── README.md
├── ROADMAP.md
├── rust-toolchain.toml
├── crates/
│   ├── domain/
│   │   ├── Cargo.toml
│   │   └── src/lib.rs
│   └── engine/
│       ├── Cargo.toml
│       └── src/lib.rs
└── docs/
    ├── adr/
    │   ├── 0001-workspace-boundaries.md
    │   ├── 0002-units-and-time.md
    │   └── 0003-single-writer-and-bounded-io.md
    ├── deliveries/
    │   └── 01-engineering-foundations.md
    ├── specs/
    │   ├── 02-market-data.md
    │   ├── financial-model.md
    │   └── ports.md
    ├── glossary.md
    ├── performance.md
    ├── security.md
    └── testing.md
```

- `mm-domain` owns prices, quantities, instrument IDs, order side and venue timestamps. It depends on `std`.
- `mm-engine` owns the normalized snapshot envelope, monotonic timestamp, and injected clock contract. Generations and local sequences are nonzero. Its only Cargo dependency is `mm-domain`.
- GitHub Actions uses Ubuntu 24.04, Rust via the version-pinned toolchain file, and a lockfile. `actions/checkout` v6.1.0 is pinned by commit with read-only contents and credential persistence disabled. [Checkout commit](https://github.com/actions/checkout/commit/d23441a48e516b6c34aea4fa41551a30e30af803)
- Shared instructions govern safety, testing, dependency review and delivery reports. `CLAUDE.md` imports `AGENTS.md`.

## Architecture and alternatives

| Decision | Rationale and alternatives considered |
| --- | --- |
| Two initial crates | Cargo enforces dependency direction at low cost. A single crate relies on review for runtime isolation. More crates add build and integration overhead before they own distinct responsibilities. |
| Fixed-point price and quantity with six decimal places | Exact perpetual wire representation and type-checked units. Decimal libraries offer richer rounding tools with an extra dependency. Floating point remains suitable for some statistical inputs. |
| Venue wall time plus a monotonic session timeline | Independent provenance and freshness. A wall clock can step and would make elapsed-time logic unreliable. |
| Single writer with bounded I/O | Coupled state changes can be atomic, and input order can be recorded. Shared locks complicate invariants and distributed actors introduce additional delivery and ordering risks. |
| Async at the edge, concrete channels for market ingress | The runtime can change without rewriting rules. An async gateway trait can wait for an actual substitutability need. Background workers absorb I/O; core policy determines when queue or disk failures close admission. |

No third-party Rust dependency was introduced. The checkout action is CI-only. The external actionlint binary was verified against its published SHA-256 and used from a temporary directory. [Architecture decisions](../adr/) · [Actionlint release](https://github.com/rhysd/actionlint/releases/tag/v1.7.12)

Checkout v6.1.0 is a maintained release with an MIT license. Its Node 24 runtime is supported by current GitHub-hosted runners. The upstream repository listed no published security advisories at review time. [Release](https://github.com/actions/checkout/releases/tag/v6.1.0) · [License](https://github.com/actions/checkout/blob/v6.1.0/LICENSE) · [Advisories](https://github.com/actions/checkout/security/advisories) · [Hosted image](https://github.com/actions/runner-images/blob/main/images/ubuntu/Ubuntu2404-Readme.md)

## Data flow

The implemented contracts carry an internal instrument ID, venue Unix timestamp and two ordered level vectors. Each level carries a typed price, quantity and order count. The update adds source generation, local sequence and receive time. A clock reader compares session-relative samples with checked subtraction. There is no running producer or consumer in this phase.

Lot 02 will fetch Testnet metadata, subscribe to full L2 snapshots, validate wire fields, and publish updates to bounded market and capture queues. The generation gate revokes old data immediately on disconnect, staleness or saturation. Later lots apply snapshots on the writer and replay captured decisions using the engine's recorded order. [Market Data spec](../specs/02-market-data.md) · [Ports](../specs/ports.md)

## Manual verification from a fresh clone

1. Install Git, Rustup and a native linker. Use Ubuntu with a C toolchain or an MSVC developer shell with the Windows SDK. Obtain the project Git URL containing this delivery.
2. In a POSIX shell set `REPO_URL` to that URL and clone into a new directory.

   ```sh
   git clone "$REPO_URL" mm-phase01
   cd mm-phase01
   ```

3. Run the same qualification commands as the project CI.

   ```sh
   rustc -Vv
   cargo -V
   cargo fmt --all -- --check
   cargo check --workspace --all-targets --locked
   cargo clippy --workspace --all-targets --locked -- -D warnings
   cargo test --workspace --locked
   cargo tree --workspace --locked --offline
   ```

4. Expect Rust and Cargo 1.91.1, a clean format check, both crates to check, no Clippy diagnostics, and four unit tests to pass. Expect `mm-engine → mm-domain` as the only local dependency edge. After toolchain setup these checks require no venue connection or credentials.

The qualification commands ran against the delivered workspace. Cloning the delivery and running it through GitHub Actions depend on a Git repository containing these files.

## Automated checks and results

Final Rust checks ran in the workspace on Windows x86-64 MSVC and Ubuntu 22.04.5 x86-64 under WSL. Both used rustc 1.91.1 and Cargo 1.91.1. WSL used the exact Rustup channel declared in the repository. Windows selected the locally available `stable` alias, verified at 1.91.1, and the installed MSVC linker and SDK explicitly. Build outputs went to temporary directories.

| Command | Observed result |
| --- | --- |
| `rustc -Vv` and `cargo -V` | Both hosts reported the pinned versions. |
| `cargo fmt --all -- --check` | Exit 0 on both hosts after correcting the initial format finding. |
| `cargo check --workspace --all-targets --locked` | Exit 0 on both hosts. |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | Exit 0 on both hosts, zero warnings. |
| `cargo test --workspace --locked` | Both hosts passed 4 unit tests, 0 failures. There were 0 doctests. |
| `cargo generate-lockfile --offline` | Generated in a temporary copy. The workspace lockfile matched the generated file by hash. |
| `cargo tree --workspace --locked --offline` | Exit 0. Only the local engine-to-domain dependency edge. |
| `cargo check --workspace --all-targets --locked --offline --target x86_64-unknown-linux-gnu` | Exit 0 for the Windows-hosted cross-target check. |
| `actionlint .github/workflows/ci.yml` | Version 1.7.12 under WSL, exit 0 with no diagnostics. |

GitHub-hosted CI awaits a run. The local Linux check used Ubuntu 22.04.5. The hosted runner label is Ubuntu 24.04.

A local PowerShell link check resolved all 40 relative Markdown references across 16 files and verified the Claude import.

## Performance

The workspace has no continuous processing workload. No benchmarks, latency or allocation results were collected. Queue waiting, snapshot allocation and copies, book locality, and storage sync are the first hypotheses to measure. [Performance methodology](../performance.md)

## Limits and open questions

- Lot 02 must confirm Testnet BTC metadata, snapshot depth, and freshness thresholds in an opt-in smoke run. Source-time checks depend on reliable host UTC.
- The market capture design preserves selected observations and explicit discontinuities. It cannot reconstruct unseen venue updates or queue priority. Simulator fill-model assumptions enter Lot 09.
- Settlement precision, official fill identities and nonce behavior need empirical verification before finalizing accounting and signed execution.
- The stable compiler pin was chosen to match the verified local toolchain. Revisit it if Lot 02 dependencies require a more recent compiler.
- On-disk Git metadata and a configured remote were absent. This delivery leaves files in the workspace for the user's Git workflow.

## Knowledge transfer

- **Rust** — A nominal newtype makes base size and quote price incompatible at compile time. `NonZeroU64` encodes the positivity of price and the nonzero feed counters. Ownership moves a level vector across a boundary without copying its buffer. Borrowed wire values must be normalized or owned before the receive buffer is reclaimed.
- **Finance and arithmetic** — A BTC-PERP size is in base units. Its product with quote price gives notional. Multiplying two six-decimal integers yields twelve decimal places before narrowing. An L2 snapshot describes visible levels and can replace the prior book atomically. Risk must account for open and uncertain orders as well as current position.
- **Time and architecture** — A venue snapshot timestamp identifies provenance. Local monotonic time establishes elapsed freshness, with checked subtraction guarding reversed observations. Feed generations invalidate old work even when its queue is full. A recorded total application order is required for repeatable replay across different queue timings.

## Acceptance checklist

- [x] Workspace checks, formatting, Clippy and tests pass.
- [x] Stable Rust and lockfile are pinned. The two crates and checkout action are justified.
- [x] Linux CI workflow is configured and statically validated. The CI commands passed under Ubuntu WSL.
- [x] Architecture, risks, engineering practices, glossary, roadmap and shared instructions are documented.
- [x] MVP limits and future ports are explicit.
- [x] The next adapter has protocol, ordering, freshness, backpressure, recording and acceptance specs.

Proceed with [Lot 02 — Market Data Engine](../specs/02-market-data.md). Begin with offline normalization fixtures and the generation/capture handoff, then qualify public Testnet.
