"""Run independent release processes for risk and prior decision workloads."""

import argparse
import importlib.util
import os
from pathlib import Path
import platform
import statistics
import subprocess
import sys
from collections import defaultdict
import csv
from hashlib import sha256

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
SPEC = importlib.util.spec_from_file_location("lot06_runner", HERE.parent / "06-inventory-management/run.py")
PREVIOUS = importlib.util.module_from_spec(SPEC)
sys.dont_write_bytecode = True
SPEC.loader.exec_module(PREVIOUS)


def paired(output, runs, workload):
    def read(stem):
        values = defaultdict(list)
        for run in range(1, runs + 1):
            with (output / f"{stem}-{run}.csv").open(newline="", encoding="utf-8") as file:
                for entry in csv.DictReader(file):
                    if not entry.get("mean_ns"):
                        continue
                    if workload == "inventory" and not (entry["operation"].startswith("pipeline_") or entry["operation"] == "timer"):
                        continue
                    dimension = "/".join(entry.get(field, "") for field in ("occupancy", "distribution", "depth")).strip("/")
                    key = (entry["operation"], dimension)
                    values[key].append(float(entry["mean_ns"]))
        return values

    baseline, current = read(f"baseline-{workload}"), read(workload)
    rows = ["| Workload | Occupancy | Baseline median ns | Current median ns | Delta | Ranges overlap |",
            "| --- | --- | ---: | ---: | ---: | --- |"]
    for key, before in baseline.items():
        after = current.get(key)
        if not after:
            continue
        old, new = statistics.median(before), statistics.median(after)
        overlap = max(min(before), min(after)) <= min(max(before), max(after))
        rows.append(f"| {key[0]} | {key[1]} | {old:.3f} | {new:.3f} | {(new/old-1)*100:+.1f}% | {overlap} |")
    (output / f"paired-{workload}.md").write_text("\n".join(rows) + "\n", encoding="utf-8")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("label")
    parser.add_argument("--ops", type=int, default=10_000)
    parser.add_argument("--runs", type=int, default=5)
    parser.add_argument("--output", type=Path)
    parser.add_argument("--baseline-inventory", type=Path)
    parser.add_argument("--baseline-pricing", type=Path)
    parser.add_argument("--baseline-order-position", type=Path)
    args = parser.parse_args()
    if args.ops < 1000 or args.runs < 1:
        parser.error("require at least 1000 operations and one process")
    os.environ.setdefault("CARGO_BUILD_JOBS", "4")
    output = args.output or HERE / "results" / args.label
    output.mkdir(parents=True, exist_ok=True)
    names = ("risk", "inventory", "pricing", "order_position")
    binaries = {name: PREVIOUS.build(name) for name in names}
    baselines = {
        name: getattr(args, f"baseline_{name}") for name in names if name != "risk"
    }
    for name, baseline in baselines.items():
        if baseline:
            binaries[f"baseline-{name}"] = baseline.resolve(strict=True)
    affinity = "not pinned"
    cpu = os.environ.get("PROCESSOR_IDENTIFIER", platform.processor())
    if hasattr(os, "sched_getaffinity"):
        logical = min(os.sched_getaffinity(0))
        os.sched_setaffinity(0, {logical})
        affinity = f"logical CPU {logical}"
        cpu = next(s for s in Path("/proc/cpuinfo").read_text().splitlines() if s.startswith("model name"))
    environment = [platform.platform(), cpu, affinity, f"{args.runs} release processes per workload",
                   f"{args.ops} samples per risk row, 1000 risk warmup iterations",
                   subprocess.check_output(["rustc", "-Vv"], text=True).strip()]
    for name, binary in binaries.items():
        environment.append(f"{name} binary SHA256 {sha256(binary.read_bytes()).hexdigest()}")
    (output / "environment.txt").write_text("\n".join(environment) + "\n", encoding="utf-8")
    for run in range(1, args.runs + 1):
        ordered = list(binaries.items())
        if run % 2:
            ordered.reverse()
        for name, binary in ordered:
            with (output / f"{name}-{run}.csv").open("wb") as csv_file, (output / f"{name}-{run}.log").open("wb") as log:
                subprocess.run([binary, str(args.ops)], cwd=REPO, check=True, stdout=csv_file, stderr=log)
        print(f"{args.label} process {run}/{args.runs}", flush=True)
    for name in ("risk", "inventory"):
        PREVIOUS.summarize(output, args.runs, name, f"{name}-summary.md")
    if args.baseline_inventory:
        PREVIOUS.summarize(output, args.runs, "baseline-inventory", "baseline-summary.md")
    for name, baseline in baselines.items():
        if baseline:
            paired(output, args.runs, name)


if __name__ == "__main__":
    main()
