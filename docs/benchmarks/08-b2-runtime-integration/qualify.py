"""Run the inherited offline gate and collect five runtime benchmark processes."""
import argparse
import csv
import os
from pathlib import Path
import platform
import statistics
import subprocess
import sys

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
ENV = dict(os.environ, CARGO_NET_OFFLINE="true")
ENV.setdefault("CARGO_BUILD_JOBS", "4")
RUNTIME_TEST = ("cargo", "test", "--offline", "--locked", "-p", "mm-app", "--lib")
COLUMNS = ("sample", "refill_ns", "allocate_ns", "writer_event_ns", "transition_ns",
           "response_ack_wait_ns", "emergency_schedule_ns", "emergency_ack_ns", "replay_ns",
           "writer_heap_bytes", "runtime_inline_bytes")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("platform")
    parser.add_argument("--skip-inherited", action="store_true")
    parser.add_argument("--advisory-db", type=Path)
    args = parser.parse_args()
    output = HERE / "qualification" / args.platform
    output.mkdir(parents=True, exist_ok=True)
    raw = HERE / "raw" / args.platform
    raw.mkdir(parents=True, exist_ok=True)
    statuses = []

    def run(label, *command):
        process = subprocess.run(command, cwd=REPO, env=ENV, check=False,
                                 stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        (output / f"b2-{label}.log").write_bytes(process.stdout)
        statuses.append(f"{label} {process.returncode}")
        (output / "b2-summary.txt").write_text("\n".join(statuses) + "\n", encoding="utf-8")
        print(statuses[-1], flush=True)
        return process

    (output / "host.txt").write_text(platform.platform() + "\n" + sys.version + "\n", encoding="utf-8")
    if not args.skip_inherited:
        run("inherited", sys.executable, str(HERE.parent / "08-testnet-execution/qualify.py"),
            args.platform, "--output", str(output))
        run("gateway", sys.executable, str(HERE.parent / "08-b-execution-gateway/verify.py"), str(output))
    run("runtime", *RUNTIME_TEST, "execution_runtime::runtime_tests", "--", "--nocapture")
    run("model", sys.executable, str(HERE / "model.py"), str(output / "b2-runtime.log"))
    audit = ("--db", str(args.advisory_db.resolve())) if args.advisory_db else ()
    run("rustsec", "cargo", "audit", "--no-fetch", *audit)
    run("runtime-allocations", "cargo", "test", "--offline", "--locked", "--release", "-p", "mm-app",
        "--test", "runtime_allocations", "--", "--nocapture")
    rows = []
    for process in range(1, 6):
        result = run(f"release-probe-{process}", *RUNTIME_TEST, "--release", "execution_runtime::runtime_tests::runtime_latency_probe",
                     "--", "--ignored", "--exact", "--nocapture")
        if result.returncode == 0:
            samples = [line.split(",")[1:] for line in result.stdout.decode().splitlines()
                       if line.startswith("runtime_latency,")]
            if len(samples) != 20:
                # The exact Rust test filter includes its module path.
                statuses.append(f"release-samples-{process} 1")
                continue
            with (raw / f"process-{process}.csv").open("w", newline="", encoding="utf-8") as file:
                writer = csv.writer(file)
                writer.writerow(COLUMNS)
                writer.writerows(samples)
            rows.extend([list(map(int, sample)) for sample in samples])
    if len(rows) == 100:
        with (raw / "summary.csv").open("w", newline="", encoding="utf-8") as file:
            writer = csv.writer(file)
            writer.writerow(("metric", "median", "p99", "max"))
            for index, name in enumerate(COLUMNS[1:], 1):
                values = sorted(sample[index] for sample in rows)
                writer.writerow((name, statistics.median(values), values[98], values[-1]))
    (output / "b2-summary.txt").write_text("\n".join(statuses) + "\n", encoding="utf-8")
    return int(any(not row.endswith(" 0") for row in statuses))


if __name__ == "__main__":
    sys.exit(main())
