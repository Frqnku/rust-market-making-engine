# Lot 04 — Order and position management benchmarks

Raw results of the Lot 04 benchmark campaign, measured with the release harness `crates/engine/benches/order_position.rs` (standard library only) after the last production code change.

| File | Content |
| --- | --- |
| `run.sh` | Builds the harness in the workspace release profile, runs it in `RUNS` independent processes pinned to one logical CPU, records allocations with `dhat` and writes `results/`. |
| `summarize.py` | Medians across runs, ranges and coefficient of variation of the means, probe lengths (Python 3 standard library). |
| `results/environment.txt` | Host, kernel, toolchain, CPU, clock source, load, pinning, run counts, binary digest. |
| `results/orders.csv` | Raw rows, one per operation, occupancy, identifier distribution and process. |
| `results/probes.csv` | Probe lengths of the venue identifier index per occupancy and distribution. |
| `results/memory.csv` | `size_of` and `align_of` of the main types and the heap footprint of each store. |
| `results/allocations.txt` | Heap blocks and bytes by origin: initialization, steady state, fault transition, reconciliation, journal, formatting. |
| `results/summary.md` | The tables used in the [Lot 04 delivery](../../deliveries/04-order-position-management.md). |

Workload: a `TradingState` with the default capacities (4,096 orders, 4,096 tombstones, 16,384 execution identities). Occupancies: `low` 64 retained orders, `half` 2,048, `ninety` 3,686, `near_full` 4,032 (a batch of 64 brings it to 4,096). Residents are acknowledged and spread over the arena (every slot filled, then all but the residents released). Venue identifier distributions: `sequential`, `random` (SplitMix64 values) and `colliding` (every identifier hashes to one of four home buckets of the 8,192-bucket index: the worst case).

Operations: `timer` (empty sample), `client_id_generation`, `position_increase`, `position_reduction` (128-bit fast path), `position_reduction_wide` (prepare only, entry cost near 2¹²⁶ so the 256-bit division runs), `position_flip`, `lookup_client_id`, `lookup_exchange_id` (three distributions), `registration` (`Place`), `slot_reuse_cycle` (`Place` then rejection and release), `acknowledgement`, `partial_fill`, `complete_fill` (includes release to a tombstone), `duplicate_fill`, `cancellation` (request and confirmation, release), `amendment` (request and acceptance), `exposure_query`, `reconciliation_fault` (an unknown-order fill: requirement raised, event retained). Untimed preparation and cleanup keep occupancy constant.

Method: 10,000 warm-up operations, 100,000 timed individually (nearest-rank percentiles, timer cost included: see the `timer` row), then 100,000 in batches of 64 under one timer for the mean. For operations of a few nanoseconds the percentiles measure the timer; read the mean.

Reproduce on Linux or WSL from the repository root, on an otherwise idle machine:

```sh
docs/benchmarks/04-order-position-management/run.sh
# RUNS, CPU, OPS, BENCH_HOME and OUT override the defaults (5, 2, 100000, ~/mm-04-orders, results/).
```

Results vary between machines and runs on a laptop; read the ranges in `summary.md`. These are WSL 2 measurements on a virtualized laptop, not bare-metal figures, and do not include any venue or network latency.
