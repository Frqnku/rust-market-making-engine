#!/usr/bin/env python3
"""Summarizes results/orders.csv: medians across runs and the range of means.

Usage: python3 summarize.py <results directory>   (standard library only)
"""

import csv
import statistics
import sys
from collections import defaultdict

OCCUPANCY = ["-", "low", "half", "ninety", "near_full"]
DISTRIBUTION = ["-", "sequential", "random", "colliding"]


def main(directory):
    rows = defaultdict(list)
    order = []
    with open(f"{directory}/orders.csv", encoding="utf-8") as source:
        for row in csv.DictReader(source):
            key = (row["operation"], row["occupancy"], row["distribution"])
            if key not in rows:
                order.append(key)
            rows[key].append(row)
    runs = len({row["run"] for group in rows.values() for row in group})
    print(f"# Lot 04 order and position benchmark summary ({runs} runs)\n")
    print("Nanoseconds per operation. Percentiles: individually timed samples, timer cost")
    print("included (see the `timer` row); median across runs. Mean: one timer over batches")
    print("of 64, median across runs, with the range of run means. Throughput from the")
    print("median mean. Occupancy: retained orders out of 4,096 (low 64, half 2,048,")
    print("ninety 3,686, near_full 4,032 rising to 4,096 within a batch).\n")
    print("| Operation | Occupancy | Identifiers | p50 | p95 | p99 | p99.9 | Mean (range) | M ops/s | CV of means |")
    print("| --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |")
    operations = []
    for operation, _, _ in order:
        if operation not in operations:
            operations.append(operation)
    for operation in operations:
        keys = [key for key in order if key[0] == operation]
        keys.sort(key=lambda k: (OCCUPANCY.index(k[1]), DISTRIBUTION.index(k[2])))
        for key in keys:
            group = rows[key]
            median = lambda name: statistics.median(float(row[name]) for row in group)
            means = [float(row["mean_ns"]) for row in group]
            mean = statistics.median(means)
            spread = statistics.pstdev(means) / statistics.fmean(means) if len(means) > 1 else 0.0
            print(
                f"| {operation} | {key[1]} | {key[2]} | {median('p50_ns'):.0f} | {median('p95_ns'):.0f} "
                f"| {median('p99_ns'):.0f} | {median('p99_9_ns'):.0f} "
                f"| {mean:.2f} ({min(means):.2f}–{max(means):.2f}) | {1000 / mean:.2f} "
                f"| {100 * spread:.1f} % |"
            )
    print("\n## Venue identifier index probe lengths (run 1)\n")
    print("| Occupancy | Identifiers | Keys | Max probes | Mean probes |")
    print("| --- | --- | ---: | ---: | ---: |")
    with open(f"{directory}/probes.csv", encoding="utf-8") as source:
        for row in csv.DictReader(source):
            if row["run"] == "1":
                print(
                    f"| {row['occupancy']} | {row['distribution']} | {row['keys']} "
                    f"| {row['max_probes']} | {row['mean_probes']} |"
                )


if __name__ == "__main__":
    main(sys.argv[1] if len(sys.argv) > 1 else "results")
