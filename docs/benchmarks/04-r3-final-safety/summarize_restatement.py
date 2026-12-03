#!/usr/bin/env python3
"""Summarizes the Lot 04-R3 restatement benchmark (median across independent
processes) and its constant-cost probes.

Usage: python3 summarize_restatement.py results/restatement.csv results/recovery-probes.csv
Standard library only.
"""

import csv
import statistics
import sys
from collections import defaultdict


def restatement(path):
    rows = defaultdict(list)
    with open(path, encoding="utf-8") as source:
        for row in csv.DictReader(source):
            rows[(row["phase"], int(row["executions"]))].append(row)
    print("# Lot 04-R3 restatement (cold path)\n")
    print("Median across independent processes of each run's median; range of run medians. "
          "Sizes above 262,144 executions run with an explicitly larger budget (`budget,explicit` "
          "lines of the raw output); the default budget refuses them.\n")
    print("| Phase | Executions | Runs x repetitions | Median ms | Range ms | ns per execution | Max ms |")
    print("| --- | ---: | ---: | ---: | ---: | ---: | ---: |")
    for (phase, n), group in sorted(rows.items(), key=lambda item: (item[0][0] != "qualification", item[0][1])):
        medians = [float(r["median_ns"]) for r in group]
        median = statistics.median(medians)
        worst = max(float(r["max_ns"]) for r in group)
        print(f"| {phase} | {n:,} | {len(group)} x {group[0]['runs']} | {median / 1e6:.3f} "
              f"| {min(medians) / 1e6:.3f}–{max(medians) / 1e6:.3f} | {median / n:.1f} | {worst / 1e6:.3f} |")


def probes(path):
    rows = defaultdict(list)
    with open(path, encoding="utf-8") as source:
        for row in csv.DictReader(source):
            rows[(row["phase"], int(row["size"]))].append(row)
    print("\n# Lot 04-R3 constant-cost recovery operations\n")
    print("Each process times batches of 1,000 calls; percentiles are over the per-call means of the "
          "batches, then the median across processes (one per run and restatement size).\n")
    print("| Operation | Evidence size | Processes | p50 ns | p95 ns | p99 ns | p99.9 ns | max ns (worst) |")
    print("| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |")
    for (phase, size), group in sorted(rows.items()):
        med = lambda key: statistics.median(float(r[key]) for r in group)
        worst = max(float(r["max_ns"]) for r in group)
        print(f"| {phase} | {size:,} | {len(group)} | {med('p50_ns'):.0f} | {med('p95_ns'):.0f} "
              f"| {med('p99_ns'):.0f} | {med('p999_ns'):.0f} | {worst:.0f} |")


if __name__ == "__main__":
    restatement(sys.argv[1])
    probes(sys.argv[2])
