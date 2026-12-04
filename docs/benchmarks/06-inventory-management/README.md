# Lot 06 qualification and benchmark evidence

From a clean checkout with cached workspace dependencies, pinned Rust and Python 3:

```sh
bash docs/benchmarks/06-inventory-management/qualify.sh linux-wsl
python3 docs/benchmarks/06-inventory-management/mutate.py linux-wsl
python3 docs/benchmarks/06-inventory-management/run.py linux-wsl
```

On Windows, run qualification in Git Bash and pass the native Python executable as the second argument. Run the release campaign with that same native Python interpreter. In WSL, load the Linux Rustup environment before running the scripts. Use a target directory on the Linux filesystem if compiling from a Windows checkout.

- Qualification saves command logs, environment and exit statuses under `qualification/<label>`. It compares the CLI output with both the fixture and a second run.
- Mutation runs in a temporary local checkout. Rust compilation failures are recorded as invalid mutants, not kills.
- The release campaign saves raw outputs under `results/<label>`. Each operation warms up before samples. The throughput mean is timed in a separate loop. Reported p50, p95, p99 and p99.9 include the individual timer cost, printed in the `timer` row. The inventory summary gives the median and range of per-process means and population coefficient of variation across those means. Linux processes inherit fixed logical CPU affinity. Windows runs are unpinned.

## Workloads

Inventory primitives cycle through 512 deterministic inputs. The full inventory decision reuses the same Lot 04 sample interface as production. The analytics update uses consecutive fill samples and explicit timestamps.

The pricing pipeline uses fresh five-level books with monotonically increasing sequence and receipt time for accepted observations. The duplicate path uses the seeded sequence. The older path deliberately prices a still-fresh prior snapshot against an estimator already anchored to a newer sequence and confirms sequence refusal. Market book setup is outside the timing boundary. The combined pipeline includes analytics, valuation, inventory, volatility, strategy, venue normalization and recommendations. Occupancy cases are 2 historical and retained orders, 3,000 historically occupied slots followed by release down to 2 retained orders, and 3,000 retained orders. Legacy repricing is timed separately for comparison. Its two scans differ from the combined path's single scan.

Avellaneda–Stoikov alternatives use γ = 0.8, κ = 0.1 and 512 varied quantities on a 10-atom lot grid up to 500,000 atoms. The exact table covers all 50,000 lots. The bucket table samples at 4,000-atom intervals and evaluates the width error when the bucket size is substituted for the actual quote quantity. The live path retains only base-size coefficients and uses deterministic recomputation on cache misses. The benchmark reports the table footprint and measured error. Whole-engine allocation evidence is in the release allocator logs. Rust inline sizes and harness temporary buffers are printed by each benchmark process.

The same campaign reruns Lot 05 pricing, Lot 04 order processing and restatement at 1,000 and 10,000 executions. The Lot 05 pipeline workload remains an older-observation case with low arena history. Its times cannot be interpreted as a fresh-stage comparison.

## Pre-change baseline

On Windows x86-64 MSVC, the original offline workspace regression and both release allocation tests passed. Lot 04 applied 249,972 inputs with zero steady-state allocations. Lot 05 measured zero allocations across 4,000 decisions per strategy and depth. Its inline PricingEngine occupied 976 bytes. The cached pre-change Windows release executable, sampled at 10,000 operations per row, measured the older-observation five-level pipeline at 258.18 ns fixed, 247.52 ns dynamic and 215.35 ns Avellaneda–Stoikov in one process. The timer batch mean was 0.34 ns. The existing five-process Lot 05 WSL results are the pre-change Linux baseline. [Lot 05 raw evidence](../05-pricing-market-making/results/summary.md)
