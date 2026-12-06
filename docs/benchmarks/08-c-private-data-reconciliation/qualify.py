"""Lot 08-C qualification for one platform.

Runs the inherited offline gate, the Lot 08-B gateway probes, the Lot 08-B2
runtime checks and model, the D1 regressions, the Lot 08-B4 journal and
recovery tests and model, the Lot 08-B3 audit probes (Lot 08-B4 semantics),
then the Lot 08-C steps: adapter normalization tests, allocation
measurement, coordinator and seeded trace, the independent model, runtime
WAL, replay, fencing and crash tests, and the held Testnet commands. Every
log is written under this directory; earlier lots' evidence is not touched.

`--benchmarks` runs five release processes of the Lot 08-C account workload
and five of the inherited Lot 08-B3 runtime workload, and compares the B3
medians with the Lot 08-B4 campaign on the same platform.
Usage: qualify.py <platform> [--benchmarks | --summary | --fingerprints]
"""
import argparse
import csv
import importlib.util
import os
from pathlib import Path
import re
import statistics
import subprocess
import sys

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
BENCH = HERE.parent
B2 = BENCH / "08-b2-runtime-integration"
B4 = BENCH / "08-b4-recovery-emergency-capacity"
sys.dont_write_bytecode = True


def load(path, name):
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


BASE = load(B4 / "qualify.py", "lot08b4_qualify")
ENV = BASE.ENV
LIB_TEST = BASE.LIB_TEST
RECOVERY = BASE.RECOVERY
ACCOUNT = "execution_runtime::runtime_tests::account"
WORKLOADS = {
    "c08": ("c08_account", f"{ACCOUNT}::c08_account_probe",
            ("sample", "decode_order_frame_ns", "decode_fill_page_ns", "decode_funding_page_ns",
             "ledger_insert_ns", "ledger_duplicate_ns", "history_ns", "acquisition_simulated_ns",
             "decision_ns", "stream_fact_ns", "fence_ns", "candidate_commit_ns", "replay_ns",
             "queue_frame_ns", "writer_heap_bytes")),
    "b3": BASE.WORKLOADS["b3"],
}
HELD_CONFIG = HERE / "held-observe.json"


class Runner:
    def __init__(self, output):
        self.output = output
        self.status = []

    def run(self, label, *command, log=None):
        process = subprocess.run(command, cwd=REPO, env=ENV, check=False,
                                 stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        (log or self.output / f"{label}.log").write_bytes(process.stdout)
        self.record(label, process.returncode)
        return process

    def record(self, label, code):
        self.status.append(f"{label} {code}")
        (self.output / "c08-summary.txt").write_text("\n".join(self.status) + "\n", encoding="utf-8")
        print(self.status[-1], flush=True)


def held_commands(runner, output):
    """The Testnet commands stay held offline: execution exits before any
    credential or network use; observation without the owner's approval
    digest refuses before any network use; the plan prints offline."""
    binary = ["cargo", "run", "--offline", "--locked", "-q", "-p", "mm-app", "--"]
    checks = (
        ("execution", [*binary, "--testnet-execution"], 1, None),
        ("observe-example", [*binary, "--testnet-observe", "docs/specs/08-testnet-observe.example.json"],
         1, "invalid"),
        ("observe-plan", [*binary, "--testnet-observe-plan", str(HELD_CONFIG)], 0, "plan digest: "),
        ("observe-unapproved", [*binary, "--testnet-observe", str(HELD_CONFIG)], 1, "not approved"),
    )
    lines, failures = [], 0
    for name, command, expected, needle in checks:
        process = subprocess.run(command, cwd=REPO, env=ENV, check=False,
                                 stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        text = process.stdout.decode(errors="replace")
        ok = process.returncode == expected and (needle is None or needle in text)
        failures += not ok
        lines += [f"$ {' '.join(command)}", text.rstrip(),
                  f"c08_held {name} exit={process.returncode} expected={expected} "
                  f"{'ok' if ok else 'FAILED'}", ""]
    (output / "c08-held.log").write_text("\n".join(lines) + "\n", encoding="utf-8")
    runner.record("c08-held", int(bool(failures)))


def unprefixed(path):
    # With --nocapture the first line a test prints follows `test name ... `.
    # The inherited helper strips it only before `key=value`; 08-C lines start with `c08_`.
    if not path.exists():
        return []
    return [re.sub(r"^test \S+ \.\.\. (?=c08_)", "", line)
            for line in path.read_text(encoding="utf-8", errors="replace").splitlines()]


def c08_lines(path, pattern):
    if not path.exists():
        return [f"missing {path.name}"]
    rows = []
    for line in unprefixed(path):
        if re.match(pattern, line):
            fields = [field for field in line.split()
                      if not re.search(r"_ns=|longest_ns|^calls=|^wal_bytes=", field)]
            rows.append(" ".join(fields))
    return sorted(rows)


def fingerprints(output, digest):
    gate = output / "gate"
    rows = [f"source_tree_sha256 {digest}",
            f"cargo_lock_sha256 {BASE.sha256((REPO / 'Cargo.lock').read_bytes())}",
            f"rust_toolchain_sha256 {BASE.sha256((REPO / 'rust-toolchain.toml').read_bytes())}"]
    passed, failed, ignored = BASE.test_counts(gate / "test.log")
    rows.append(f"workspace_tests passed={passed} failed={failed} ignored={ignored}")
    for name in BASE.SCENARIOS:
        path = gate / f"{name}-scenario.out"
        rows.append(f"scenario {name} " + (BASE.sha256(path.read_bytes().replace(b'\r\n', b'\n'))
                                            if path.exists() else "missing"))
    for name in ("risk-oracle", "inventory-oracle", "pricing-oracle", "accounting-oracle"):
        path = gate / f"{name}.log"
        text = path.read_text(encoding="utf-8", errors="replace").strip() if path.exists() else "missing"
        rows.append(f"{name} {' | '.join(text.splitlines())}")
    stable = BASE.stable_lines
    rows += [f"determinism {line}" for line in stable(gate / "determinism.log", r".*(sha256|digest)")]
    rows += [f"wal {line}" for line in BASE.test_names(gate / "wal.log")]
    rows += [f"crash {line}" for line in stable(gate / "crash.log", r"^(identity_cut|cut|crash|b4_cut|c08_cut)")]
    rows += [f"b2 {line}" for line in stable(output / "b2-runtime.log",
                                            r"^(async_cut|identity_cut|restart|replay)")]
    rows += [f"b2-model {line}" for line in stable(output / "b2-model.log", r".")]
    rows += [f"b4-journal {line}" for line in stable(output / "b4-journal.log",
                                                    r"^(test .* ok$|b4_ledger_reopen|b4_ledger_digest)")]
    rows += [f"b4-recovery {line}" for line in stable(output / "b4-recovery.log", r"^(test .* ok$|b4_)")]
    rows += [f"b4-model {line}" for line in stable(output / "b4-model.log", r"^b4_model")]
    rows += [f"probe {line}" for line in stable(HERE / "probes" / output.name / "probes-c08.log",
                                               r"^b3_probe=")]
    rows += [f"c08-hyperliquid {line}" for line in BASE.test_names(output / "c08-hyperliquid.log")]
    rows += [f"c08-allocations {line}" for line in c08_lines(output / "c08-allocations.log", r"^c08_alloc")]
    rows += [f"c08-coordinator {line}" for line in BASE.test_names(output / "c08-coordinator.log")]
    rows += [f"c08-trace {line}" for line in c08_lines(output / "c08-coordinator.log",
                                                      r"^(c08_trace_count|c08_status)")]
    trace = [line for line in unprefixed(output / "c08-coordinator.log") if line.startswith("c08_trace ")]
    rows.append(f"c08-trace digest {BASE.sha256(chr(10).join(trace).encode())} lines={len(trace)}")
    rows += [f"c08-model {line}" for line in c08_lines(output / "c08-model.log", r"^c08_model")]
    rows += [f"c08-runtime {line}" for line in c08_lines(output / "c08-runtime.log", r"^(test .* ok$|c08_)")]
    rows += [f"c08-held {line}" for line in c08_lines(output / "c08-held.log", r"^c08_held")]
    (output / "fingerprints.txt").write_text("\n".join(rows) + "\n", encoding="utf-8")


def summarize(raw, workload):
    columns = WORKLOADS[workload][2]
    processes = []
    for process in range(1, 6):
        with (raw / f"{workload}-process-{process}.csv").open(newline="", encoding="utf-8") as file:
            rows = list(csv.reader(file))
        assert tuple(rows[0]) == columns and len(rows) == 21
        processes.append([[int(value) for value in row] for row in rows[1:]])
    medians_by_metric = {}
    with (raw / f"{workload}-summary.csv").open("w", newline="", encoding="utf-8") as file:
        writer = csv.writer(file)
        writer.writerow(("metric", "samples", "mean", "median", "p95", "p99", "p99_9", "max", "stdev",
                         "process_median_mean", "process_median_stdev", "process_median_cv_percent"))
        for index, name in enumerate(columns[1:], 1):
            values = sorted(sample[index] for samples in processes for sample in samples)
            medians = [statistics.median(sample[index] for sample in samples) for samples in processes]
            spread = statistics.stdev(medians)
            center = statistics.mean(medians)
            medians_by_metric[name] = statistics.median(values)
            writer.writerow((name, len(values), round(statistics.mean(values), 1), statistics.median(values),
                             BASE.quantile(values, 0.95), BASE.quantile(values, 0.99),
                             BASE.quantile(values, 0.999), values[-1], round(statistics.stdev(values), 1),
                             round(center, 1), round(spread, 1),
                             round(100 * spread / center, 2) if center else 0))
    return medians_by_metric


def b4_comparison(output, medians):
    """B3 workload medians on the 08-C source against the Lot 08-B4 campaign."""
    baseline = B4 / output.name / "raw" / "b3-summary.csv"
    rows = [("metric", "b4_median", "c08_median", "ratio")]
    if baseline.exists():
        with baseline.open(newline="", encoding="utf-8") as file:
            for row in csv.DictReader(file):
                current = medians.get(row["metric"])
                if current is not None:
                    previous = float(row["median"])
                    rows.append((row["metric"], previous, current,
                                 round(current / previous, 3) if previous else ""))
    with (output / "raw" / "b4-baseline-comparison.csv").open("w", newline="", encoding="utf-8") as file:
        csv.writer(file).writerows(rows)


def summaries(raw, complete=None):
    for workload in WORKLOADS:
        if complete is None or complete[workload]:
            medians = summarize(raw, workload)
            if workload == "b3":
                b4_comparison(raw.parent, medians)


def benchmarks(output):
    runner = Runner(output)
    raw = output / "raw"
    raw.mkdir(parents=True, exist_ok=True)
    complete = {}
    for workload, (prefix, test, columns) in WORKLOADS.items():
        count = 0
        for process in range(1, 6):
            result = runner.run(f"release-{workload}-{process}", *LIB_TEST, "--release", test,
                                "--", "--ignored", "--exact", "--nocapture")
            samples = [list(map(int, line.split(",")[1:])) for line in result.stdout.decode().splitlines()
                       if line.startswith(f"{prefix},")]
            if result.returncode != 0 or len(samples) != 20:
                runner.record(f"release-samples-{workload}-{process}", 1)
                continue
            with (raw / f"{workload}-process-{process}.csv").open("w", newline="", encoding="utf-8") as file:
                writer = csv.writer(file)
                writer.writerow(columns)
                writer.writerows(samples)
            count += 1
        complete[workload] = count == 5
    summaries(raw, complete)
    return int(any(not row.endswith(" 0") for row in runner.status))


def probes(platform):
    """The Lot 08-B4 audit probes, with their log written here."""
    module = load(B4 / "probes/run_probes.py", "lot08b4_probes")
    module.HERE = HERE / "probes"
    argv = sys.argv
    sys.argv = [argv[0], platform, "--label", "c08"]
    try:
        return module.main()
    finally:
        sys.argv = argv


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
        return probes(args.platform)
    if args.benchmarks:
        BASE.environment(output)
        return benchmarks(output)
    if args.summary:
        summaries(output / "raw")
        return 0
    if args.fingerprints:
        fingerprints(output, BASE.environment(output))
        return 0
    digest = BASE.environment(output)
    runner = Runner(output)
    gate = output / "gate"
    runner.run("inherited-gate", sys.executable, str(BENCH / "08-testnet-execution/qualify.py"),
               args.platform, "--output", str(gate))
    runner.run("gateway-probes", sys.executable, str(BENCH / "08-b-execution-gateway/verify.py"), str(gate))
    runner.run("b2-runtime", *LIB_TEST, "execution_runtime::runtime_tests", "--", "--nocapture")
    runner.run("b2-model", sys.executable, str(B2 / "model.py"), str(output / "b2-runtime.log"))
    runner.run("b2-runtime-allocations", "cargo", "test", "--offline", "--locked", "--release", "-p", "mm-app",
               "--test", "runtime_allocations", "--", "--nocapture")
    runner.run("d1-regressions", *LIB_TEST, "execution_journal::tests::refused_", "--", "--nocapture")
    runner.run("b4-journal", *LIB_TEST, "execution_journal::tests", "--", "--nocapture", "--test-threads=1")
    runner.run("b4-recovery", *LIB_TEST, RECOVERY, "--", "--nocapture", "--test-threads=1")
    model_input = output / "b4-model-input.log"
    model_input.write_bytes((output / "b4-journal.log").read_bytes() + (output / "b4-recovery.log").read_bytes())
    runner.run("b4-model", sys.executable, str(B4 / "model.py"), str(model_input))
    model_input.unlink()
    runner.run("b3-audit-probes", sys.executable, str(HERE / "qualify.py"), args.platform, "--probes")
    runner.run("c08-hyperliquid", "cargo", "test", "--offline", "--locked", "-p", "mm-hyperliquid", "--lib",
               "--", "--nocapture", "--test-threads=1")
    runner.run("c08-allocations", "cargo", "test", "--offline", "--locked", "--release", "-p", "mm-hyperliquid",
               "--test", "private_allocations", "--", "--nocapture")
    runner.run("c08-coordinator", *LIB_TEST, "account_data", "--", "--nocapture", "--test-threads=1")
    runner.run("c08-model", sys.executable, str(HERE / "model.py"), str(output / "c08-coordinator.log"))
    runner.run("c08-runtime", *LIB_TEST, ACCOUNT, "--", "--nocapture", "--test-threads=1")
    held_commands(runner, output)
    fingerprints(output, digest)
    gate_rows = (gate / "summary.txt").read_text().splitlines() if (gate / "summary.txt").exists() else []
    probe_rows = (gate / "08-b-summary.txt").read_text().splitlines() if (gate / "08-b-summary.txt").exists() else []
    failures = [row for row in runner.status + gate_rows + probe_rows if not row.endswith(" 0")]
    print(f"inherited checks {len(gate_rows)}, gateway probes {len(probe_rows)}, 08-C steps {len(runner.status)}, "
          f"failures {failures}")
    return int(bool(failures))


if __name__ == "__main__":
    sys.exit(main())
