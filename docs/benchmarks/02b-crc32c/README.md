# Lot 02B — CRC-32C implementation comparison

Raw results of the final Lot 02B benchmark: slicing-by-8 (production) against the byte-at-a-time method (baseline), both measured in the production benchmark harness `crates/app/benches/capture.rs`.

| File | Content |
| --- | --- |
| `run.sh` | Builds the harness twice (default, and `--features crc32c-bytewise-baseline`), runs both on the same dataset in interleaved, pinned, independent processes, checks that both builds write byte-identical captures, and writes `results/`. |
| `summarize.py` | Medians, run ranges and ratios from the raw CSV files (Python 3 standard library). |
| `results/environment.txt` | Host, kernel, toolchain, CPU, file system, pinning, run counts, binary digests. |
| `results/{codec,capture,flushed,replay}.csv` | Raw rows, one per measurement and process. |
| `results/identity.txt` | Byte identity of the two builds' 172 MB captures. |
| `results/summary.md` | The summary tables used in the [Lot 02B delivery](../../deliveries/02b-binary-capture.md). |

Only the body of `Crc32c::update` differs between the two builds: same encoder, decoder, reader, qualification rules, writer, dataset (the capture-encoding study's generator and seeds), compiler, release profile and machine. Generated captures (about 172 MB each) stay in `$BENCH_HOME` (default `~/mm-02b-crc`) and are not committed.

Reproduce on Linux or WSL from the repository root, on an otherwise idle machine:

```sh
docs/benchmarks/02b-crc32c/run.sh
# RUNS, CPU, SNAPSHOTS, OPS, BENCH_HOME and OUT override the defaults.
```

The reported run (5 runs of each build) took about 90 seconds after the two builds. Results vary between machines and between runs on a laptop; compare ratios, and read the ranges in `summary.md`.

## JSON Lines v1 baseline

`results/jsonl-baseline-*.{csv,txt}` hold the retired format, measured right after the CRC comparison (2026-12-01 21:30 UTC, same machine, same 200,000 snapshots, CPU 2) with the capture-encoding study's frozen Lot 02 writer and verifier (`studies/capture-encoding/src/legacy.rs`), 3 runs:

| Measurement (median, range) | JSON Lines v1 | Binary, slicing-by-8 (`summary.md`) |
| --- | ---: | ---: |
| File bytes | 609,691,514 | 172,002,385 (3.54× smaller) |
| Saturated capture, ms before `sync_all` | 1,203 (1,015–1,229) | 215 (207–530) |
| Validating replay, records/s (Lot 02 `verify_capture`) | 74,354 (71,084–75,485) | 1,729,630 (654,782–1,782,333) |
| Replay with owned events, records/s | 74,228 (72,630–75,132) | 1,447,310 (1,241,479–1,530,878) |
| Peak RSS during replay | 2,304 KiB | 2,304 KiB |

Reproduce with the study's `capture_bench saturated production` and `replay_bench jsonl <file> production|materialize 3` (see `studies/capture-encoding/README.md`).
