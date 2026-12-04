"""Five paired Lot 07 / 07-R1 risk benchmark processes per platform."""

import argparse
import csv
from hashlib import sha256
import importlib.util
import json
import os
from pathlib import Path
import platform
import statistics
import subprocess
import sys
import tempfile
from zipfile import ZipFile

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
SPEC = importlib.util.spec_from_file_location("lot07_runner", HERE.parent / "07-risk-management/run.py")
BASE = importlib.util.module_from_spec(SPEC)
sys.dont_write_bytecode = True
SPEC.loader.exec_module(BASE)


def build(root, env):
    build = subprocess.run(
        ["cargo", "bench", "--locked", "--offline", "-p", "mm-engine", "--bench", "risk",
         "--no-run", "--message-format=json"],
        cwd=root, env=env, stdout=subprocess.PIPE, text=True, check=True,
    )
    for line in build.stdout.splitlines():
        artifact = json.loads(line)
        if artifact.get("executable") and artifact["target"]["name"] == "risk":
            return Path(artifact["executable"])
    raise RuntimeError("cargo produced no risk benchmark executable")


def medians(output, stem, runs):
    samples = {}
    for run in range(1, runs + 1):
        with (output / f"{stem}-{run}.csv").open(newline="", encoding="utf-8") as file:
            for row in csv.DictReader(file):
                samples.setdefault((row["operation"], row["occupancy"]), []).append(float(row["mean_ns"]))
    return {key: (statistics.median(values), min(values), max(values)) for key, values in samples.items()}


def compare(output, runs):
    old = medians(output, "baseline-risk", runs)
    new = medians(output, "risk", runs)
    lines = ["| Workload | Occupancy | Lot 07 median ns | R1 median ns | Delta | Ranges overlap |",
             "| --- | --- | ---: | ---: | ---: | --- |"]
    for (operation, occupancy), (before, low_before, high_before) in old.items():
        after, low_after, high_after = new[(operation, occupancy)]
        delta = (after / before - 1) * 100
        overlap = max(low_before, low_after) <= min(high_before, high_after)
        lines.append(f"| {operation} | {occupancy} | {before:.3f} | {after:.3f} | {delta:+.1f}% | {overlap} |")
    (output / "paired.md").write_text("\n".join(lines) + "\n", encoding="utf-8")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("label")
    parser.add_argument("--ops", type=int, default=10_000)
    parser.add_argument("--runs", type=int, default=5)
    parser.add_argument("--output", type=Path)
    args = parser.parse_args()
    if args.ops < 1_000 or args.runs < 1:
        parser.error("require at least 1000 operations and one process")
    output = args.output or HERE / "results" / args.label
    output.mkdir(parents=True, exist_ok=True)
    env = dict(os.environ, CARGO_NET_OFFLINE="true")
    env.setdefault("CARGO_BUILD_JOBS", "4")
    with tempfile.TemporaryDirectory(prefix="mm-risk-baseline-") as directory:
        baseline = Path(directory)
        with ZipFile(REPO / "lot-07-audit.zip") as archive:
            members = [name for name in archive.namelist()
                       if name.startswith("crates/") or name in ("Cargo.toml", "Cargo.lock", "rust-toolchain.toml")]
            archive.extractall(baseline, members)
        binaries = {
            "baseline-risk": build(baseline, {**env, "CARGO_TARGET_DIR": str(baseline / "target")}),
            "risk": build(REPO, env),
        }
        affinity = "not pinned"
        cpu = os.environ.get("PROCESSOR_IDENTIFIER", platform.processor())
        if hasattr(os, "sched_getaffinity"):
            logical = min(os.sched_getaffinity(0))
            os.sched_setaffinity(0, {logical})
            affinity = f"logical CPU {logical}"
            cpu = next(s for s in Path("/proc/cpuinfo").read_text().splitlines() if s.startswith("model name"))
        environment = [platform.platform(), cpu, affinity, f"{args.runs} release processes per workload",
                       f"{args.ops} samples per steady-state row, 1000 warm-up iterations",
                       subprocess.check_output(["rustc", "-Vv"], text=True).strip()]
        for name, binary in binaries.items():
            environment.append(f"{name} binary SHA256 {sha256(binary.read_bytes()).hexdigest()}")
        (output / "environment.txt").write_text("\n".join(environment) + "\n", encoding="utf-8")
        for run in range(1, args.runs + 1):
            order = tuple(binaries)
            for name in order if run % 2 else reversed(order):
                with (output / f"{name}-{run}.csv").open("wb") as csv_file, (output / f"{name}-{run}.log").open("wb") as log:
                    subprocess.run([binaries[name], str(args.ops)], cwd=REPO, check=True, stdout=csv_file, stderr=log)
            print(f"{args.label} process {run}/{args.runs}", flush=True)
    for name in ("baseline-risk", "risk"):
        BASE.PREVIOUS.summarize(output, args.runs, name, f"{name}-summary.md")
    compare(output, args.runs)


if __name__ == "__main__":
    main()
