# Lot 04-R3 — Final safety hardening: evidence and measurements

Raw evidence of the Lot 04-R3 delivery ([report](../../deliveries/04-r3-final-safety.md)). Earlier campaigns are preserved unchanged.

| Path | Content |
| --- | --- |
| `reproduction/` | Output of the reproduction tests written against the unmodified Lot 04-R2 code before any production change (debug integration tests, debug and release unit test of the obligation counter). |
| `mutation/` | Mutation campaign: mutant definitions (`mutants.txt`, `mutants-rerun.txt`), the runner (`mutate.sh`), and results (`results-run1.txt`, `results-run2.txt` after closing a test gap; the rerun uses `--no-fail-fast`). |
| `qualification/` | Full qualification logs on Windows and Ubuntu WSL after the last production change. |
| `run.sh` | The benchmark campaign: five independent `order_position` processes (same harness and method as Lots 04, 04-R1 and 04-R2), five independent processes per restatement size (1,000, 10,000 and 100,000 executions under the default budget; 1,000,000 under an explicitly larger budget), the constant-cost recovery probes, allocation tests, summaries. |
| `compare.py` | Median of run means per row, Lot 04-R3 versus Lot 04-R2 (Python 3 standard library). |
| `summarize_restatement.py` | Restatement latencies and recovery probe percentiles. |
| `results/environment.txt` | Machine, toolchain, load before and after, binary hashes. |
| `results/orders.csv`, `probes.csv`, `memory.csv`, `summary.md` | As for Lot 04. |
| `results/comparison.md` | Row-by-row comparison with Lot 04-R2. |
| `results/restatement.csv`, `recovery-probes.csv`, `budgets.csv`, `restatement.md` | Qualification and restatement latencies; oversized refusal, budget admission, authorization and recovery boundary probes; the budget used per size. |
| `results/allocations.txt`, `restatement-memory.txt` | dhat counts: steady state, restatement memory against the budget model, oversized refusals, steady state after a restatement. |

Reproduce on Linux or WSL from the repository root, on an otherwise idle machine:

```sh
docs/benchmarks/04-r3-final-safety/run.sh
# RUNS, CPU, OPS, SIZES, BENCH_HOME and OUT override the defaults (5, 2, 100000, "1000 10000 100000 1000000", ~/mm-04-r3, results/).
```

Run it once the 1-minute load average is low (the wrapper used for this delivery waited for 1.5, then for 1.0 for the comparable campaign). These are WSL 2 measurements on a virtualized laptop, not bare-metal figures; they exclude venue and network latency. Compare rows only within one machine.

`results/comparison-min.md` compares the minimum of the five run means, less sensitive to host interference than the median. `results-noisy-run/` is a first complete campaign whose coefficients of variation reached 30–60 % and whose unchanged control rows moved by about 35 % (the IDE was re-checking edited sources); it is kept as raw evidence and not used.
