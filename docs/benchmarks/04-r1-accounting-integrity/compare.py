#!/usr/bin/env python3
"""Compares two benchmark campaigns (median of run means per row).

Usage: python3 compare.py <baseline results dir> <new results dir>
Standard library only. Rows present in only one campaign are listed as such.
"""

import csv
import statistics
import sys
from collections import defaultdict


def load(directory):
    rows = defaultdict(list)
    with open(f"{directory}/orders.csv", encoding="utf-8") as source:
        for row in csv.DictReader(source):
            rows[(row["operation"], row["occupancy"], row["distribution"])].append(row)
    summary = {}
    for key, group in rows.items():
        means = [float(r["mean_ns"]) for r in group]
        summary[key] = {
            "mean": statistics.median(means),
            "p50": statistics.median(float(r["p50_ns"]) for r in group),
            "p99": statistics.median(float(r["p99_ns"]) for r in group),
            "p999": statistics.median(float(r["p99_9_ns"]) for r in group),
            "cv": statistics.pstdev(means) / statistics.fmean(means) if len(means) > 1 else 0.0,
        }
    return summary


def main(baseline_dir, new_dir):
    base, new = load(baseline_dir), load(new_dir)
    print("# Lot 04-R1 versus Lot 04 (median of run means, ns per operation)\n")
    print("| Operation | Occupancy | Identifiers | Lot 04 mean | R1 mean | Change | Lot 04 p99 | R1 p99 | R1 p99.9 | R1 CV |")
    print("| --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |")
    for key in sorted(set(base) | set(new)):
        b, n = base.get(key), new.get(key)
        if b and n:
            change = f"{100 * (n['mean'] - b['mean']) / b['mean']:+.0f} %"
            print(f"| {key[0]} | {key[1]} | {key[2]} | {b['mean']:.2f} | {n['mean']:.2f} | {change} "
                  f"| {b['p99']:.0f} | {n['p99']:.0f} | {n['p999']:.0f} | {100 * n['cv']:.1f} % |")
        elif n:
            print(f"| {key[0]} | {key[1]} | {key[2]} | — (new) | {n['mean']:.2f} | — | — "
                  f"| {n['p99']:.0f} | {n['p999']:.0f} | {100 * n['cv']:.1f} % |")
        else:
            print(f"| {key[0]} | {key[1]} | {key[2]} | {b['mean']:.2f} | — (removed) | — | {b['p99']:.0f} | — | — | — |")


if __name__ == "__main__":
    main(sys.argv[1], sys.argv[2])
