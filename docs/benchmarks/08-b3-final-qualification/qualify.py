"""Lot 08-B3 final qualification for one platform.

Runs the inherited offline gate, the Lot 08-B gateway probes, the Lot 08-B2
runtime checks, the Lot 08-B3 regression and audit probes, and collects
platform fingerprints. `--benchmarks` runs only the five release processes.
Usage: qualify.py <platform> [--benchmarks | --summary | --fingerprints]
"""
import argparse
import csv
import hashlib
import math
import os
from pathlib import Path
import platform
import re
import statistics
import subprocess
import sys

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
BENCH = HERE.parent
B2 = BENCH / "08-b2-runtime-integration"
ENV = dict(os.environ, CARGO_NET_OFFLINE="true", CARGO_INCREMENTAL="0")
ENV.setdefault("CARGO_BUILD_JOBS", "2")
for _profile in ("DEV", "TEST", "RELEASE", "BENCH"):
    ENV.setdefault(f"CARGO_PROFILE_{_profile}_DEBUG", "0")
LIB_TEST = ("cargo", "test", "--offline", "--locked", "-p", "mm-app", "--lib")
COLUMNS = ("sample", "refill_ns", "allocate_ns", "writer_event_ns", "transition_ns",
           "response_ack_wait_ns", "emergency_schedule_ns", "emergency_ack_ns", "replay_ns",
           "writer_heap_bytes", "runtime_inline_bytes")
SCENARIOS = ("order", "pricing", "inventory", "risk", "execution")
sys.dont_write_bytecode = True


def sha256(data):
    return hashlib.sha256(data).hexdigest()


def source_files():
    files = [REPO / name for name in ("Cargo.toml", "Cargo.lock", "rust-toolchain.toml")]
    for root in ("crates", "tools"):
        files += [path for path in (REPO / root).rglob("*")
                  if path.is_file() and not {"target", "__pycache__"} & set(path.relative_to(REPO).parts)]
    return sorted(files, key=lambda path: path.relative_to(REPO).as_posix())


def source_manifest():
    rows = [f"{sha256(path.read_bytes())}  {path.relative_to(REPO).as_posix()}" for path in source_files()]
    return rows, sha256(("\n".join(rows) + "\n").encode())


class Runner:
    def __init__(self, output):
        self.output = output
        self.status = []

    def run(self, label, *command, log=None):
        process = subprocess.run(command, cwd=REPO, env=ENV, check=False,
                                 stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        (log or self.output / f"{label}.log").write_bytes(process.stdout)
        self.status.append(f"{label} {process.returncode}")
        (self.output / "b3-summary.txt").write_text("\n".join(self.status) + "\n", encoding="utf-8")
        print(self.status[-1], flush=True)
        return process


def tool_version(*command):
    try:
        return subprocess.run(command, check=False, stdout=subprocess.PIPE,
                              stderr=subprocess.STDOUT, text=True).stdout.strip().splitlines()[0]
    except (OSError, IndexError):
        return f"{command[0]} unavailable"


def environment(output):
    rows, digest = source_manifest()
    (output / "source-manifest.sha256").write_text("\n".join(rows) + "\n", encoding="utf-8")
    linker = tool_version("cc", "--version") if os.name != "nt" else tool_version("where", "link.exe")
    lines = [
        platform.platform(), platform.processor() or platform.machine(), sys.version.replace("\n", " "),
        subprocess.check_output(["rustc", "-Vv"], text=True).strip(),
        subprocess.check_output(["cargo", "-V"], text=True).strip(),
        f"linker {linker}",
        f"os.cpu_count={os.cpu_count()}",
        "env " + " ".join(f"{key}={ENV[key]}" for key in sorted(ENV)
                          if key.startswith("CARGO_") and "TOKEN" not in key and "REGISTRY" not in key),
        f"source_tree_sha256 {digest} ({len(rows)} files: Cargo.toml, Cargo.lock, rust-toolchain.toml, crates, tools)",
        f"cargo_lock_sha256 {sha256((REPO / 'Cargo.lock').read_bytes())}",
        f"rust_toolchain_sha256 {sha256((REPO / 'rust-toolchain.toml').read_bytes())}",
    ]
    (output / "environment.txt").write_text("\n".join(lines) + "\n", encoding="utf-8")
    return digest


def stable_lines(path, pattern):
    if not path.exists():
        return [f"missing {path.name}"]
    rows = []
    for line in path.read_text(encoding="utf-8", errors="replace").splitlines():
        # With --nocapture the first line a test prints follows `test name ... `.
        line = re.sub(r"^test \S+ \.\.\. (?=\S+=)", "", line)
        if re.match(pattern, line):
            # Durations, poll counts and process-local values differ between runs.
            fields = [field for field in line.split() if not re.search(r"_ns=|longest_ns|^calls=", field)]
            rows.append(" ".join(fields))
    # Parallel tests interleave their output, so compare the set of lines.
    return sorted(rows)


def test_counts(path):
    passed = failed = ignored = 0
    for match in re.finditer(r"test result: \w+\. (\d+) passed; (\d+) failed; (\d+) ignored",
                             path.read_text(encoding="utf-8", errors="replace")):
        passed, failed, ignored = (passed + int(match[1]), failed + int(match[2]), ignored + int(match[3]))
    return passed, failed, ignored


def fingerprints(output, digest):
    gate = output / "gate"
    rows = [f"source_tree_sha256 {digest}",
            f"cargo_lock_sha256 {sha256((REPO / 'Cargo.lock').read_bytes())}",
            f"rust_toolchain_sha256 {sha256((REPO / 'rust-toolchain.toml').read_bytes())}"]
    passed, failed, ignored = test_counts(gate / "test.log")
    rows.append(f"workspace_tests passed={passed} failed={failed} ignored={ignored}")
    for name in SCENARIOS:
        path = gate / f"{name}-scenario.out"
        rows.append(f"scenario {name} " + (sha256(path.read_bytes().replace(b'\r\n', b'\n'))
                                            if path.exists() else "missing"))
    for name in ("risk-oracle", "inventory-oracle", "pricing-oracle", "accounting-oracle"):
        path = gate / f"{name}.log"
        text = path.read_text(encoding="utf-8", errors="replace").strip() if path.exists() else "missing"
        rows.append(f"{name} {' | '.join(text.splitlines())}")
    rows += [f"determinism {line}" for line in stable_lines(gate / "determinism.log", r".*(sha256|digest)")]
    rows += [f"wal {line}" for line in stable_lines(gate / "wal.log", r"^test .* ok$")]
    rows += [f"crash {line}" for line in stable_lines(gate / "crash.log", r"^(identity_cut|cut|crash)")]
    rows += [f"b2 {line}" for line in stable_lines(output / "b2-runtime.log",
                                                   r"^(async_cut|identity_cut|restart|replay)")]
    rows += [f"b2-model {line}" for line in stable_lines(output / "b2-model.log", r".")]
    rows += [f"probe {line}" for line in stable_lines(HERE / "probes" / output.name / "probes-final.log",
                                                      r"^b3_probe=")]
    (output / "fingerprints.txt").write_text("\n".join(rows) + "\n", encoding="utf-8")


def quantile(values, q):
    # Nearest rank. With 100 samples p99.9 is the maximum.
    return values[max(0, math.ceil(q * len(values)) - 1)]


def summarize(raw):
    processes = []
    for process in range(1, 6):
        with (raw / f"process-{process}.csv").open(newline="", encoding="utf-8") as file:
            rows = list(csv.reader(file))
        assert tuple(rows[0]) == COLUMNS and len(rows) == 21
        processes.append([[int(value) for value in row] for row in rows[1:]])
    with (raw / "summary.csv").open("w", newline="", encoding="utf-8") as file:
        writer = csv.writer(file)
        writer.writerow(("metric", "samples", "mean", "median", "p95", "p99", "p99_9", "max", "stdev",
                         "process_median_mean", "process_median_stdev", "process_median_cv_percent"))
        for index, name in enumerate(COLUMNS[1:], 1):
            # Column 0 is the sample index.
            values = sorted(sample[index] for samples in processes for sample in samples)
            medians = [statistics.median(sample[index] for sample in samples) for samples in processes]
            spread = statistics.stdev(medians)
            center = statistics.mean(medians)
            writer.writerow((name, len(values), round(statistics.mean(values), 1), statistics.median(values),
                             quantile(values, 0.95), quantile(values, 0.99), quantile(values, 0.999),
                             values[-1], round(statistics.stdev(values), 1), round(center, 1),
                             round(spread, 1), round(100 * spread / center, 2) if center else 0))


def benchmarks(output):
    runner = Runner(output)
    raw = output / "raw"
    raw.mkdir(parents=True, exist_ok=True)
    processes = []
    for process in range(1, 6):
        result = runner.run(f"release-probe-{process}", *LIB_TEST, "--release",
                            "execution_runtime::runtime_tests::runtime_latency_probe",
                            "--", "--ignored", "--exact", "--nocapture")
        samples = [list(map(int, line.split(",")[1:])) for line in result.stdout.decode().splitlines()
                   if line.startswith("runtime_latency,")]
        if result.returncode != 0 or len(samples) != 20:
            runner.status.append(f"release-samples-{process} 1")
            continue
        with (raw / f"process-{process}.csv").open("w", newline="", encoding="utf-8") as file:
            writer = csv.writer(file)
            writer.writerow(COLUMNS)
            writer.writerows(samples)
        processes.append(samples)
    side = []
    for process in range(1, 6):
        log = output / f"release-probe-{process}.log"
        text = log.read_text(encoding="utf-8", errors="replace") if log.exists() else ""
        side.append(" ".join(re.findall(r"(?:protected_ack_ns|writer_with_storage_stalled_ns|"
                                        r"emergency_after_storage_release_ns)=\d+", text)))
    (raw / "side-measurements.txt").write_text(
        "\n".join(f"process-{index} {line}" for index, line in enumerate(side, 1)) + "\n", encoding="utf-8")
    if len(processes) == 5:
        summarize(raw)
    return int(any(not row.endswith(" 0") for row in runner.status))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("platform")
    parser.add_argument("--benchmarks", action="store_true")
    parser.add_argument("--summary", action="store_true", help="recompute summary.csv from raw process CSVs")
    parser.add_argument("--fingerprints", action="store_true", help="recompute fingerprints from existing logs")
    args = parser.parse_args()
    output = HERE / args.platform
    output.mkdir(parents=True, exist_ok=True)
    if args.benchmarks:
        environment(output)
        return benchmarks(output)
    if args.summary:
        summarize(output / "raw")
        return 0
    if args.fingerprints:
        fingerprints(output, environment(output))
        return 0
    digest = environment(output)
    runner = Runner(output)
    gate = output / "gate"
    runner.run("inherited-gate", sys.executable, str(BENCH / "08-testnet-execution/qualify.py"),
               args.platform, "--output", str(gate))
    runner.run("gateway-probes", sys.executable, str(BENCH / "08-b-execution-gateway/verify.py"), str(gate))
    runner.run("b2-runtime", *LIB_TEST, "execution_runtime::runtime_tests", "--", "--nocapture")
    runner.run("b2-model", sys.executable, str(B2 / "model.py"), str(output / "b2-runtime.log"))
    runner.run("b2-runtime-allocations", "cargo", "test", "--offline", "--locked", "--release", "-p", "mm-app",
               "--test", "runtime_allocations", "--", "--nocapture")
    runner.run("b3-wal-prefix-regression", *LIB_TEST,
               "execution_journal::tests::refused_append_keeps_later_offers_out_of_the_file",
               "--", "--exact", "--nocapture")
    runner.run("b3-audit-probes", sys.executable, str(HERE / "probes/run_probes.py"), args.platform,
               "--label", "final")
    fingerprints(output, digest)
    gate_rows = (gate / "summary.txt").read_text().splitlines() if (gate / "summary.txt").exists() else []
    probe_rows = (gate / "08-b-summary.txt").read_text().splitlines() if (gate / "08-b-summary.txt").exists() else []
    failures = [row for row in runner.status + gate_rows + probe_rows if not row.endswith(" 0")]
    print(f"inherited checks {len(gate_rows)}, gateway probes {len(probe_rows)}, B3 steps {len(runner.status)}, "
          f"failures {failures}")
    return int(bool(failures))


if __name__ == "__main__":
    sys.exit(main())
