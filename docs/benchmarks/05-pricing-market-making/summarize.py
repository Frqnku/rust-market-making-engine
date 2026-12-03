#!/usr/bin/env python3
"""Summarizes the Lot 05 pricing campaign: per row, the median over the
independent runs of each statistic, the minimum run mean and the
coefficient of variation of the run means (run-to-run variation).

Usage: python3 summarize.py <results dir>. Standard library only.
"""

import csv
import statistics
import sys
from collections import defaultdict


def main(directory):
    rows = defaultdict(list)
    with open(f"{directory}/pricing.csv", encoding="utf-8") as source:
        for row in csv.DictReader(source):
            rows[(row["operation"], int(row["depth"]))].append(row)
    timer = statistics.median(float(r["mean_ns"]) for r in rows[("timer", 0)])
    print("# Lot 05 pricing benchmarks (median over runs)\n")
    print(f"Timer overhead (individually timed samples include it): mean {timer:.2f} ns.\n")
    print("| Operation | Depth | Runs | Mean ns (median) | Min mean | CV % | p50 | p95 | p99 | p99.9 | M ops/s |")
    print("| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |")
    for (operation, depth), group in rows.items():
        means = [float(r["mean_ns"]) for r in group]
        med = lambda key: statistics.median(int(r[key]) for r in group)
        cv = statistics.pstdev(means) / statistics.mean(means) * 100 if len(means) > 1 else 0.0
        mean = statistics.median(means)
        print(
            f"| {operation} | {depth or '—'} | {len(group)} | {mean:.2f} | {min(means):.2f} | {cv:.1f} | "
            f"{med('p50_ns'):.0f} | {med('p95_ns'):.0f} | {med('p99_ns'):.0f} | {med('p99_9_ns'):.0f} | "
            f"{1000.0 / mean:.2f} |"
        )


if __name__ == "__main__":
    main(sys.argv[1])
