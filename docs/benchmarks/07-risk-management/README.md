# Lot 07 qualification and timing

Use the pinned Rust toolchain from the repository root. The qualification commands assume an already available Cargo cache.

```sh
python3 docs/benchmarks/07-risk-management/qualify.py linux-wsl
python3 docs/benchmarks/07-risk-management/mutate.py linux-wsl
python3 docs/benchmarks/07-risk-management/run.py linux-wsl
```

On Windows use the installed Windows Python and the label `windows-msvc`. Set `CARGO_TARGET_DIR` to a platform-appropriate writable target outside a shared target directory when both hosts use one checkout.

`qualify.py` records formatting, lint, locked builds, workspace tests, release allocator tests, CRC baseline, deterministic CLI scenarios, four exact oracles, dependency direction, pinned lockfile and fixture hashes, and capture replay verification. `mutate.py` uses a fresh temporary copy, verifies the non-mutated suite, then compiles each mutation independently. A compiler failure is invalid. The prior lot's campaigns remain reproducible in their original directories.

`run.py` uses five independent release processes per executable, 10,000 risk latency samples per row, 1,000 warm-up iterations per risk workload, a timer control and varied inputs. It records individual process means, p50, p95, p99, p99.9, throughput estimates and fixed workload memory. On Linux it pins the benchmark processes to the first available logical CPU. Windows samples are unpinned. The risk harness uses staged setup/cleanup for stateful operations. Their means include per-sample timing overhead. The independent preflight measurements contain neither reserve/journal work nor transport. Reservation and intent issue use the same timed transaction. Position and notional share the pure exposure snapshot. Market, rate, size, price and notional rejection rows include their preceding checks. Post-trade mark includes valuation and loss checks. Accepted full pipeline includes applying the new market snapshot; duplicate and older paths evaluate pricing observations without reapplying a duplicate or old sequence to the authoritative book. The older case exercises risk refusal of the old recommendation. The estimator's three paths and resulting admissions are asserted.

Risk preflight ranges include a low arena, a formerly full arena with released slots, and a retained arena. Snapshot extraction and price/position/notional checks use incremental aggregates. Emergency cursor cost depends on slot budget and historical occupancy. The benchmark includes neither disk acknowledgements nor network. The paired Lot 06-R1 inventory, pricing and order tests compare unchanged and new binaries on the same host, reversing the sequence every other round. Pass unchanged release executables with the `--baseline-inventory`, `--baseline-pricing` and `--baseline-order-position` flags. A checkout of the accepted Lot 06-R1 is the reference source. Build benchmarks with `cargo bench -p mm-engine --locked --offline --no-run` in that checkout.

- Platform logs are under [qualification](qualification/).
- Exact vectors and lifecycle validation are part of the [delivery report](../../deliveries/07-risk-management.md).
- Raw per-process data, environment, hashes, summaries and paired comparisons are under [results](results/).
- Mutation assertions and summaries are under [mutation](mutation/).

Run `python3 docs/benchmarks/07-risk-management/package.py` after completing the campaigns. It creates `lot-07-audit.zip` with repository-relative paths and verifies the SHA-256 manifest against the files in the archive.
