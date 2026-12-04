"""Run five independent release benchmark processes and summarize their means."""

import csv
import os
from pathlib import Path
import re
from statistics import median, pstdev
import subprocess
import sys

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]


def main(platform):
    output = HERE / "results" / platform
    output.mkdir(parents=True, exist_ok=True)
    env = dict(os.environ, CARGO_NET_OFFLINE="true")
    by_stage = {}
    for run in range(1, 6):
        result = subprocess.run(["cargo", "bench", "--locked", "--offline", "-p", "mm-app", "--bench", "execution"],
                                cwd=REPO, env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE, check=False)
        (output / f"run-{run}.csv").write_bytes(result.stdout)
        (output / f"run-{run}.log").write_bytes(result.stderr)
        result.check_returncode()
        for row in csv.DictReader(result.stdout.decode().splitlines()):
            by_stage.setdefault(row["stage"], []).append(row)
        print(f"release process {run} passed", flush=True)
    with (output / "summary.csv").open("w", encoding="utf-8", newline="") as stream:
        writer = csv.writer(stream)
        metrics = ("mean_ns", "p50_ns", "p95_ns", "p99_ns", "p999_ns", "ops_per_second")
        writer.writerow(("stage", *(f"median_{x}" for x in metrics), "cv_mean_pct"))
        for stage, batches in by_stage.items():
            assert len(batches) == 5
            means = [float(row["mean_ns"]) for row in batches]
            cv = 100 * pstdev(means) / (sum(means) / len(means))
            writer.writerow((stage, *(f"{median(float(row[x]) for row in batches):.2f}" for x in metrics), f"{cv:.2f}"))


def risk_stages(platform):
    output = HERE / "results" / platform
    output.mkdir(parents=True, exist_ok=True)
    log = HERE / "qualification" / platform / "bench-build.log"
    match = re.search(r"Executable benches[/\\]risk\.rs \((.*)\)", log.read_text(encoding="utf-8"))
    binary = REPO / match.group(1)
    for run in range(1, 6):
        result = subprocess.run([binary, "10000"], cwd=REPO, stdout=subprocess.PIPE,
                                stderr=subprocess.PIPE, check=False)
        (output / f"risk-{run}.csv").write_bytes(result.stdout)
        (output / f"risk-{run}.log").write_bytes(result.stderr)
        result.check_returncode()


if __name__ == "__main__":
    if "--risk" in sys.argv:
        risk_stages(sys.argv[1])
    else:
        main(sys.argv[1])
