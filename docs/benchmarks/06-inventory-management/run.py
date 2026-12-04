#!/usr/bin/env python3
"""Build once, then run each qualification benchmark in independent processes."""
import argparse
import csv
import hashlib
import json
import os
import platform
import statistics
import subprocess
from collections import defaultdict
from datetime import datetime, timezone
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]


def build(bench):
    result = subprocess.run(
        ["cargo", "bench", "-p", "mm-engine", "--bench", bench, "--locked",
         "--offline", "--no-run", "--message-format=json"],
        cwd=REPO, check=True, stdout=subprocess.PIPE, text=True,
    )
    for line in result.stdout.splitlines():
        artifact = json.loads(line)
        if artifact.get("executable") and artifact["target"]["name"] == bench:
            return Path(artifact["executable"])
    raise RuntimeError(f"benchmark executable was not built: {bench}")


def summarize(path, runs, stem="inventory", report="summary.md"):
    groups = defaultdict(list)
    for i in range(1, runs + 1):
        with (path / f"{stem}-{i}.csv").open(newline="", encoding="utf-8") as file:
            for row in csv.DictReader(file):
                groups[row["operation"], row["occupancy"]].append(row)
    result = ["| Operation | Occupancy | Mean ns median | Mean ns range | CV % | p50 ns | p95 ns | p99 ns | p99.9 ns | M ops/s |",
              "| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |"]
    for (operation, occupancy), rows in groups.items():
        means = [float(row["mean_ns"]) for row in rows]
        median = [statistics.median(float(row[key]) for row in rows)
                  for key in ("p50_ns", "p95_ns", "p99_ns", "p99_9_ns", "m_ops_s")]
        cv = statistics.pstdev(means) * 100 / statistics.mean(means)
        numbers = " | ".join(f"{n:.3f}" for n in median)
        result.append(f"| {operation} | {occupancy} | {statistics.median(means):.3f} | "
                      f"{min(means):.3f}–{max(means):.3f} | {cv:.2f} | {numbers} |")
    (path / report).write_text("\n".join(result) + "\n", encoding="utf-8")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("label")
    parser.add_argument("--ops", type=int, default=10_000)
    parser.add_argument("--runs", type=int, default=5)
    parser.add_argument("--cpu", type=int)
    parser.add_argument("--output", type=Path)
    parser.add_argument("--inventory-only", action="store_true")
    parser.add_argument("--baseline-inventory", type=Path)
    args = parser.parse_args()
    if args.ops < 1_000 or args.runs < 1 or not args.label.replace("-", "").isalnum():
        parser.error("use at least 1000 operations, a positive run count and a platform label")
    if args.baseline_inventory and not args.inventory_only:
        parser.error("--baseline-inventory requires --inventory-only")
    out = args.output or HERE / "results" / args.label
    out.mkdir(parents=True, exist_ok=True)
    names = ("inventory",) if args.inventory_only else ("inventory", "pricing", "order_position", "restatement")
    executables = {name: build(name) for name in names}
    if args.baseline_inventory:
        executables["baseline-inventory"] = args.baseline_inventory.resolve(strict=True)
    cpu_name = os.environ.get("PROCESSOR_IDENTIFIER", platform.processor())
    if Path("/proc/cpuinfo").exists():
        cpu_name = next(line for line in Path("/proc/cpuinfo").read_text().splitlines() if line.startswith("model name"))
    affinity = "not pinned"
    if hasattr(os, "sched_getaffinity"):
        cpu = args.cpu if args.cpu is not None else min(os.sched_getaffinity(0))
        os.sched_setaffinity(0, {cpu})
        affinity = f"logical CPU {cpu}"
    if args.cpu is not None and affinity == "not pinned":
        parser.error("--cpu requires Linux scheduling affinity")
    environment = [
        datetime.now(timezone.utc).isoformat(), platform.platform(), cpu_name,
        f"logical CPUs {os.cpu_count()}; {affinity}; {args.runs} runs; {args.ops} operations",
        f"release profile, inventory warm-up 5000 calls per row; 512 primitive inputs",
        subprocess.check_output(["rustc", "-Vv"], cwd=REPO, text=True).strip(),
    ]
    for name, binary in executables.items():
        data = binary.read_bytes()
        environment.append(f"{name} binary SHA256 {hashlib.sha256(data).hexdigest()} {len(data)} bytes")
    (out / "environment.txt").write_text("\n".join(environment) + "\n", encoding="utf-8")
    for run in range(1, args.runs + 1):
        ordered = list(executables.items())
        if args.baseline_inventory and run % 2:
            ordered.reverse()
        for name, binary in ordered:
            detail = ["1000", "10000"] if name == "restatement" else [str(args.ops)]
            with (out / f"{name}-{run}.csv").open("wb") as csv_file, (out / f"{name}-{run}.log").open("wb") as log:
                subprocess.run([binary, *detail], stdout=csv_file, stderr=log, cwd=REPO, check=True)
        print(f"{args.label} run {run}/{args.runs}", flush=True)
    summarize(out, args.runs)
    if args.baseline_inventory:
        summarize(out, args.runs, "baseline-inventory", "baseline-summary.md")


if __name__ == "__main__":
    main()
