# Lot 04-R1 — Accounting integrity benchmarks

Raw results of the Lot 04-R1 campaign, measured with the same release harness (`crates/engine/benches/order_position.rs`), method, machine and pinning as [Lot 04](../04-order-position-management/README.md), after the last R1 production change. The Lot 04 results are preserved unchanged in `../04-order-position-management/results/`.

| File | Content |
| --- | --- |
| `run.sh` | Lot 04 campaign script with its own `BENCH_HOME` and output; also writes the comparison. |
| `compare.py` | Median of run means per row, R1 versus Lot 04, with p99, p99.9 and coefficient of variation (Python 3 standard library). |
| `results/environment.txt`, `orders.csv`, `probes.csv`, `memory.csv`, `allocations.txt`, `summary.md` | As for Lot 04. |
| `results/comparison.md` | Row-by-row comparison with Lot 04. |

Harness changes since Lot 04 (all required by the corrections, none to the timed operation of an existing row unless stated):

- `cancellation` confirms with the request identity; `amendment` answers with the request identity. Both now include one request-ledger insertion (and, for the answer, one lookup and outcome update) inside the timed operation: this is the cost of request correlation.
- New row `duplicate_request_answer`: a repeated acceptance of an already accepted amendment (ledger lookup and classification, no state change).
- `reconciliation_fault` times the same operation as Lot 04 (an unknown-order fill: requirement raised, event retained). Its untimed cleanup changed: a position and order snapshot no longer clears a financial obligation, so the cleanup verifies a complete (empty) history on a fresh instance with the same occupancy and no executions.
- A `memory` row reports the request ledger.

Reproduce on Linux or WSL from the repository root, on an otherwise idle machine:

```sh
docs/benchmarks/04-r1-accounting-integrity/run.sh
# RUNS, CPU, OPS, BENCH_HOME and OUT override the defaults (5, 2, 100000, ~/mm-04-r1, results/).
```

These are WSL 2 measurements on a virtualized laptop, not bare-metal figures; they exclude venue and network latency. Compare rows only within one machine.
