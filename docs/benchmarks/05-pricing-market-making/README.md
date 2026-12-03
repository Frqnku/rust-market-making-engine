# Lot 05 benchmarks — pricing and market making

Release-mode measurements of the pricing subsystem, the Lot 04 suite after the order iteration bound, allocation qualification and the mutation campaign. Method and results: [delivery report](../../deliveries/05-pricing-market-making.md), sections 17 and 18.

| Path | Content |
| --- | --- |
| `run.sh` | Linux or WSL campaign: five independent processes of `crates/engine/benches/pricing.rs` and `order_position.rs` pinned to one logical CPU, then the allocation test; writes `results/` |
| `summarize.py` | Median over runs per row, minimum run mean, coefficient of variation |
| `results/pricing.csv` | Raw rows: run, operation, depth, ops, p50, p95, p99, p99.9, mean (ns), M ops/s |
| `results/summary.md` | Summary of `pricing.csv` |
| `results/orders.csv`, `results/lot04-comparison.md` | Lot 04 order and position suite, compared with the Lot 04-R3 campaign (`../04-r3-final-safety/compare.py`) |
| `results/memory.csv`, `results/allocations.txt`, `results/environment.txt` | Type sizes, dhat counts, host and toolchain |
| `windows-smoke.csv` | One Windows process (timer resolution 100 ns: means only) |
| `mutation/` | `mutants.txt`, `mutate.sh` and the campaign results |
| `qualification/` | Logs of the final qualification commands on both platforms |

Reproduce on an idle Linux host from the repository root: `docs/benchmarks/05-pricing-market-making/run.sh` (environment variables `RUNS`, `CPU`, `OPS`, `BENCH_HOME`). Microbenchmarks of isolated stages are not end-to-end trading latency.
