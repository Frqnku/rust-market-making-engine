"""Lot 08-C-R1 qualification for one platform.

Runs every Lot 08-C step with the Lot 08-C scripts (inherited offline gate,
Lot 08-B gateway probes, Lot 08-B2 runtime and model, D1 regressions, Lot
08-B4 journal, recovery and model, Lot 08-B3 audit probes with Lot 08-B4
semantics, adapter tests, allocations, coordinator and seeded trace, the
independent model, runtime WAL, replay, fencing and crash tests, held
Testnet commands), writing the logs here. Then the R1 steps: the campaign
tests (classification, audit, plan digest) and the F1 precedence evidence.

`--benchmarks` runs five release processes of the Lot 08-C account workload
and five of the inherited Lot 08-B3 workload, and compares both with the
Lot 08-C campaign on the same platform.
Usage: qualify.py <platform> [--benchmarks | --summary | --fingerprints]
"""
import argparse
import csv
import importlib.util
from pathlib import Path
import re
import sys

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
BENCH = HERE.parent
C08 = BENCH / "08-c-private-data-reconciliation"
sys.dont_write_bytecode = True


def load(path, name):
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


C = load(C08 / "qualify.py", "lot08c_qualify")
# Probe logs and the fingerprints that read them live here; the Lot 08-C
# evidence is not modified.
C.HERE = HERE
BASE = C.BASE
LIB_TEST = C.LIB_TEST


class Runner(C.Runner):
    def record(self, label, code):
        self.status.append(f"{label} {code}")
        (self.output / "r1-summary.txt").write_text("\n".join(self.status) + "\n", encoding="utf-8")
        print(self.status[-1], flush=True)


def fingerprints(output, digest):
    C.fingerprints(output, digest)
    rows = [f"r1-observation {line}" for line in BASE.test_names(output / "r1-observation.log")]
    rows += [f"r1-precedence {line}" for line in C.c08_lines(output / "r1-precedence.log", r"^r1_precedence")]
    held = output / "c08-held.log"
    text = held.read_text(encoding="utf-8", errors="replace") if held.exists() else ""
    digests = re.findall(r"^plan digest: ([0-9a-f]{64})$", text, re.MULTILINE)
    rows.append(f"r1-held-plan-digest {' '.join(digests) or 'missing'}")
    with (output / "fingerprints.txt").open("a", encoding="utf-8") as file:
        file.write("\n".join(rows) + "\n")


def c08_comparison(output):
    """Medians on the R1 source against the Lot 08-C campaign."""
    rows = [("workload", "metric", "c08_median", "r1_median", "ratio")]
    for workload in C.WORKLOADS:
        baseline = C08 / output.name / "raw" / f"{workload}-summary.csv"
        current = output / "raw" / f"{workload}-summary.csv"
        if not (baseline.exists() and current.exists()):
            rows.append((workload, "missing", "", "", ""))
            continue
        with current.open(newline="", encoding="utf-8") as file:
            medians = {row["metric"]: float(row["median"]) for row in csv.DictReader(file)}
        with baseline.open(newline="", encoding="utf-8") as file:
            for row in csv.DictReader(file):
                value = medians.get(row["metric"])
                previous = float(row["median"])
                if value is not None:
                    rows.append((workload, row["metric"], previous, value,
                                 round(value / previous, 3) if previous else ""))
    with (output / "raw" / "c08-baseline-comparison.csv").open("w", newline="", encoding="utf-8") as file:
        csv.writer(file).writerows(rows)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("platform")
    parser.add_argument("--benchmarks", action="store_true")
    parser.add_argument("--summary", action="store_true", help="recompute summaries from raw process CSVs")
    parser.add_argument("--fingerprints", action="store_true", help="recompute fingerprints from existing logs")
    parser.add_argument("--probes", action="store_true", help=argparse.SUPPRESS)
    args = parser.parse_args()
    output = HERE / args.platform
    output.mkdir(parents=True, exist_ok=True)
    if args.probes:
        return C.probes(args.platform)
    if args.benchmarks:
        BASE.environment(output)
        code = C.benchmarks(output)
        c08_comparison(output)
        return code
    if args.summary:
        C.summaries(output / "raw")
        c08_comparison(output)
        return 0
    if args.fingerprints:
        fingerprints(output, BASE.environment(output))
        return 0
    digest = BASE.environment(output)
    runner = Runner(output)
    gate = output / "gate"
    py = sys.executable
    runner.run("inherited-gate", py, str(BENCH / "08-testnet-execution/qualify.py"), args.platform,
               "--output", str(gate))
    runner.run("gateway-probes", py, str(BENCH / "08-b-execution-gateway/verify.py"), str(gate))
    runner.run("b2-runtime", *LIB_TEST, "execution_runtime::runtime_tests", "--", "--nocapture")
    runner.run("b2-model", py, str(C.B2 / "model.py"), str(output / "b2-runtime.log"))
    runner.run("b2-runtime-allocations", "cargo", "test", "--offline", "--locked", "--release", "-p", "mm-app",
               "--test", "runtime_allocations", "--", "--nocapture")
    runner.run("d1-regressions", *LIB_TEST, "execution_journal::tests::refused_", "--", "--nocapture")
    runner.run("b4-journal", *LIB_TEST, "execution_journal::tests", "--", "--nocapture", "--test-threads=1")
    runner.run("b4-recovery", *LIB_TEST, C.RECOVERY, "--", "--nocapture", "--test-threads=1")
    model_input = output / "b4-model-input.log"
    model_input.write_bytes((output / "b4-journal.log").read_bytes() + (output / "b4-recovery.log").read_bytes())
    runner.run("b4-model", py, str(C.B4 / "model.py"), str(model_input))
    model_input.unlink()
    runner.run("b3-audit-probes", py, str(HERE / "qualify.py"), args.platform, "--probes")
    runner.run("c08-hyperliquid", "cargo", "test", "--offline", "--locked", "-p", "mm-hyperliquid", "--lib",
               "--", "--nocapture", "--test-threads=1")
    runner.run("c08-allocations", "cargo", "test", "--offline", "--locked", "--release", "-p", "mm-hyperliquid",
               "--test", "private_allocations", "--", "--nocapture")
    runner.run("c08-coordinator", *LIB_TEST, "account_data", "--", "--nocapture", "--test-threads=1")
    runner.run("c08-model", py, str(C08 / "model.py"), str(output / "c08-coordinator.log"))
    runner.run("c08-runtime", *LIB_TEST, C.ACCOUNT, "--", "--nocapture", "--test-threads=1")
    C.held_commands(runner, output)
    runner.run("r1-observation", *LIB_TEST, "testnet_observation", "--", "--nocapture", "--test-threads=1")
    runner.run("r1-precedence", py, str(HERE / "precedence.py"), str(output / "c08-coordinator.log"))
    fingerprints(output, digest)
    gate_rows = (gate / "summary.txt").read_text().splitlines() if (gate / "summary.txt").exists() else []
    probe_rows = (gate / "08-b-summary.txt").read_text().splitlines() if (gate / "08-b-summary.txt").exists() else []
    failures = [row for row in runner.status + gate_rows + probe_rows if not row.endswith(" 0")]
    print(f"inherited checks {len(gate_rows)}, gateway probes {len(probe_rows)}, 08-C-R1 steps "
          f"{len(runner.status)}, failures {failures}")
    return int(bool(failures))


if __name__ == "__main__":
    sys.exit(main())
