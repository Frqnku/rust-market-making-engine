#!/usr/bin/env python3
"""Summarizes the restatement benchmark (median across independent runs).

Usage: python3 summarize_restatement.py results/restatement.csv
Standard library only.
"""

import csv
import statistics
import sys
from collections import defaultdict


def main(path):
    rows = defaultdict(list)
    with open(path, encoding="utf-8") as source:
        for row in csv.DictReader(source):
            rows[(row["phase"], int(row["executions"]))].append(row)
    print("# Lot 04-R2 restatement (cold path)\n")
    print("Median across independent processes of each run's median; range of run medians.\n")
    print("| Phase | Executions | Runs x repetitions | Median ms | Range ms | ns per execution | Max ms |")
    print("| --- | ---: | ---: | ---: | ---: | ---: | ---: |")
    for (phase, n), group in sorted(rows.items(), key=lambda item: (item[0][0] != "qualification", item[0][1])):
        medians = [float(r["median_ns"]) for r in group]
        median = statistics.median(medians)
        worst = max(float(r["max_ns"]) for r in group)
        print(f"| {phase} | {n:,} | {len(group)} x {group[0]['runs']} | {median / 1e6:.3f} "
              f"| {min(medians) / 1e6:.3f}–{max(medians) / 1e6:.3f} | {median / n:.1f} | {worst / 1e6:.3f} |")


if __name__ == "__main__":
    main(sys.argv[1])
