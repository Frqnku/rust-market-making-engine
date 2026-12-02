#!/usr/bin/env python3
"""Summarizes results/book.csv: medians across runs and the range of means.

Usage: python3 summarize.py <results directory>   (standard library only)
"""

import csv
import statistics
import sys
from collections import defaultdict

ORDER = [
    "timer",
    "structural_validation",
    "contextual_validation",
    "snapshot_application",
    "prefix_sums",
    "query_best_bid",
    "query_best_ask",
    "query_spread",
    "query_mid",
    "query_cumulative_quantity",
    "query_imbalance",
    "queries_combined",
    "quotable_view",
    "engine_apply",
]


def main(directory):
    rows = defaultdict(list)
    with open(f"{directory}/book.csv", encoding="utf-8") as source:
        for row in csv.DictReader(source):
            rows[(row["operation"], int(row["depth"]))].append(row)
    runs = len({row["run"] for group in rows.values() for row in group})
    print(f"# Lot 03 order book benchmark summary ({runs} runs)\n")
    print("Nanoseconds per operation. Percentiles: individually timed samples, timer cost")
    print("included (see the `timer` row); median across runs. Mean: one timer over all")
    print("operations, median across runs, with the range of run means. Throughput from")
    print("the median mean.\n")
    print("| Operation | Depth | p50 | p95 | p99 | p99.9 | Mean (range) | M ops/s | CV of means |")
    print("| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |")
    for operation in ORDER:
        for depth in sorted(depth for (name, depth) in rows if name == operation):
            group = rows[(operation, depth)]
            median = lambda key: statistics.median(float(row[key]) for row in group)
            means = [float(row["mean_ns"]) for row in group]
            mean = statistics.median(means)
            spread = statistics.pstdev(means) / statistics.fmean(means) if len(means) > 1 else 0.0
            print(
                f"| {operation} | {depth} | {median('p50_ns'):.0f} | {median('p95_ns'):.0f} "
                f"| {median('p99_ns'):.0f} | {median('p99_9_ns'):.0f} "
                f"| {mean:.2f} ({min(means):.2f}–{max(means):.2f}) | {1000 / mean:.1f} "
                f"| {100 * spread:.1f} % |"
            )


if __name__ == "__main__":
    main(sys.argv[1] if len(sys.argv) > 1 else "results")
