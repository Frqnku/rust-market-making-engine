# Capture encoding study

Isolated benchmarks comparing JSON Lines v1 (the Lot 02 product format, retired
in Lot 02B), SBE and a custom fixed layout for market data capture. The results
are in [the research report](../../docs/research/market-data-capture-encoding.md).

This is a standalone Cargo workspace. The product workspace excludes it, it has
its own lockfile, and it does not change the product capture format. Its code is
evaluation code: do not depend on it from a product crate.

## Run

Linux or WSL, Rust 1.91.1 (picked up from the repository `rust-toolchain.toml`).
The `cachegrind` step needs Valgrind and the `report` step needs Python 3.

```sh
cd studies/capture-encoding
scripts/run-all.sh              # everything, on an idle machine
scripts/run-all.sh tests        # format, Clippy and equivalence tests only
```

Individual steps: `env`, `tests`, `integrity`, `codec`, `alloc`, `e2e`,
`replay` (after `e2e`), `recorded`, `cachegrind`, `lto`, `report`. Environment variables
`RUNS`, `SNAPSHOTS`, `CPU`, `OUT` and `STUDY_HOME` override the defaults
documented at the top of the script. Capture files go to `$STUDY_HOME/files`
and take about 4 GB.

On native Windows, `cargo test --release --locked` in this directory runs the
equivalence tests.

Convert a study capture to JSON Lines for inspection:

```sh
cargo run --release --locked --bin export -- custom+crc32c input.cap output.jsonl
```

## Contents

| Path | Content |
| --- | --- |
| `schema/` | SBE XML schema, versions 0 and 1 |
| `build.rs` | Generates the SBE codecs with `turbofan-sbe`, `sbe_gen` and `ironsbe-codegen` |
| `src/codec/` | Six record codecs behind one trait |
| `src/container.rs` | Binary framing, checksummed JSON Lines, export to JSON Lines |
| `src/legacy.rs` | Frozen copy of the Lot 02 JSON Lines v1 writer and verifier, the baseline |
| `src/capture.rs`, `src/replay.rs` | Capture writer and qualifying replay, generic over the format |
| `src/bin/` | `codec_bench`, `alloc`, `capture_bench`, `replay_bench`, `cg`, `integrity`, `export`, `convert` |
| `data/` | Four public, read-only Hyperliquid Testnet captures recorded during Lot 02, with SHA-256 sums |
| `results/` | Raw output of the reported run and `summary.md` |

## Formats

A format name is `<codec>+<checksum>`, except for plain JSON Lines.

| Name | Meaning |
| --- | --- |
| `jsonl` | Lot 02 product types and `serde_json`, frozen in `src/legacy.rs`; bytes identical to the Lot 02 writer |
| `jsonl-tuned` | Same bytes, hand-written number formatting and non-allocating decoder |
| `jsonl-tuned+crc32c` | Each line followed by a tab and its CRC-32C |
| `custom+…` | Fixed layout in the binary container |
| `sbe-turbofan+…`, `sbe-sbe_gen+…`, `sbe-ironsbe+…` | SBE from one generator in the binary container |

Checksums: `crc32c` (crate, hardware accelerated), `crc32c-table` (safe
first-party code), `crc32fast` (crate, IEEE polynomial), `none`.

## Dependencies added by the study

Recorded in the research report with versions, licenses, minimum Rust versions,
maintenance evidence and advisory status. None enters the product graph.
