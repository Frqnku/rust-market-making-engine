# Lot 04-R2 — Accounting recovery benchmarks

Raw results of the Lot 04-R2 campaign: the primary Lot 04 order and position suite rerun with the same harness (`crates/engine/benches/order_position.rs`), method, machine and pinning as [Lot 04](../04-order-position-management/README.md) and [Lot 04-R1](../04-r1-accounting-integrity/README.md), plus the new cold-path restatement benchmark (`crates/engine/benches/restatement.rs`) and memory qualification (`crates/app/tests/restatement_allocations.rs`). Earlier campaigns are preserved unchanged.

| File | Content |
| --- | --- |
| `run.sh` | The campaign: five independent `order_position` processes, five independent processes per restatement size (1,000, 10,000, 100,000 and 1,000,000 executions), allocation tests, summaries. |
| `compare.py` | Median of run means per row, Lot 04-R2 versus Lot 04-R1 (Python 3 standard library). |
| `summarize_restatement.py` | Median and range of run medians per restatement phase and size. |
| `results/environment.txt` | Machine, toolchain, load before and after, binary hashes. |
| `results/orders.csv`, `probes.csv`, `memory.csv`, `summary.md` | As for Lot 04. |
| `results/comparison.md` | Row-by-row comparison with Lot 04-R1. |
| `results/restatement.csv`, `restatement.md` | Qualification and restatement latencies. |
| `results/allocations.txt`, `restatement-memory.txt` | dhat counts: steady state, cold paths, restatement memory and steady state after a restatement. |
| `results-loaded-run/` | A first complete campaign started with a 1-minute load average of 6.89 (just after the qualification build). Kept as raw evidence; not used for comparison because unchanged rows (for example the pure-domain `position_flip`, +50 %, CV 27 %) moved with load. |

Reproduce on Linux or WSL from the repository root, on an otherwise idle machine:

```sh
docs/benchmarks/04-r2-accounting-recovery/run.sh
# RUNS, CPU, OPS, SIZES, BENCH_HOME and OUT override the defaults (5, 2, 100000, "1000 10000 100000 1000000", ~/mm-04-r2, results/).
```

The comparable campaign was started only once the 1-minute load average was below 1.5. These are WSL 2 measurements on a virtualized laptop, not bare-metal figures; they exclude venue and network latency. Compare rows only within one machine.
