# Lot 03 — Order book benchmarks

Raw results of the final Lot 03 benchmark campaign, measured with the release harness `crates/engine/benches/order_book.rs` (standard library only) after the last production code change.

| File | Content |
| --- | --- |
| `run.sh` | Builds the harness in the workspace release profile, runs it in `RUNS` independent processes pinned to one logical CPU, records allocations with `dhat` and writes `results/`. |
| `summarize.py` | Medians across runs, ranges and coefficient of variation of the means (Python 3 standard library). |
| `results/environment.txt` | Host, kernel, toolchain, CPU, clock source, load, pinning, run counts, binary digest. |
| `results/book.csv` | Raw rows, one per operation, depth and process. |
| `results/memory.csv` | `size_of` and `align_of` of the in-memory types, and the 20-byte serialized level for comparison. |
| `results/allocations.txt` | Heap blocks and bytes by origin: owned event, engine initialization, application, queries, diagnostic formatting. |
| `results/summary.md` | The table used in the [Lot 03 delivery](../../deliveries/03-order-book.md). |

Operations, each at 5, 20 and 64 levels per side over 4,096 distinct preconstructed snapshots: structural validation (`check_book_sides`), contextual validation (`OrderBook::admit`), snapshot application (`BookDepth::replace`: copy and prefix sums), prefix sums alone (`fill_cumulative_quantities`, both sides), single queries on a `QuotableView` (best bid, best ask, spread, midpoint, cumulative quantity, imbalance), all queries combined, quotable view acquisition (gate, freshness and sides checked) and complete engine processing (`OrderBook::apply`; the harness sets the next sequence and receipt time on the pooled update with two stores).

Method: 20,000 warm-up operations, 100,000 timed individually (nearest-rank percentiles; the `timer` row gives the cost of an empty timed sample, about 23 ns at p50), then 100,000 under one timer for the mean. For operations of a few nanoseconds the percentiles measure the timer; read the mean.

Reproduce on Linux or WSL from the repository root, on an otherwise idle machine:

```sh
docs/benchmarks/03-order-book/run.sh
# RUNS, CPU, OPS, BENCH_HOME and OUT override the defaults (5, 2, 100000, ~/mm-03-book, results/).
```

The reported campaign took about one minute after the build. Results vary between machines and runs on a laptop; read the ranges in `summary.md`.
