"""Summarize five independent edge runs and compare platform transcripts."""

import csv
from hashlib import sha256
from pathlib import Path
import re
import statistics

HERE = Path(__file__).resolve().parent
PLATFORMS = ("windows-msvc", "linux-wsl")


def normalized(data):
    return data.replace(b"\r\n", b"\n")


def benchmark_table(label):
    runs = []
    for index in range(1, 6):
        with (HERE / "results" / label / f"edge-{index}.csv").open(newline="") as stream:
            runs.append({row["stage"]: row for row in csv.DictReader(stream)})
    assert runs[0] and all(run.keys() == runs[0].keys() for run in runs)
    lines = [
        f"## {label}", "",
        "| Stage | Samples per run | Mean ns | p50 ns | p95 ns | p99 ns | p99.9 ns | Ops/s | Mean CV % |",
        "|---|---:|---:|---:|---:|---:|---:|---:|---:|",
    ]
    for stage, first in runs[0].items():
        rows = [run[stage] for run in runs]
        fields = ("mean_ns", "p50_ns", "p95_ns", "p99_ns", "p999_ns", "ops_per_second")
        medians = [statistics.median(float(row[field]) for row in rows) for field in fields]
        means = [float(row["mean_ns"]) for row in rows]
        cv = statistics.stdev(means) / statistics.mean(means) * 100
        values = " | ".join(f"{value:.2f}" for value in medians)
        lines.append(f"| {stage} | {first['samples']} | {values} | {cv:.2f} |")
    return lines + [""]


def main():
    lines = [
        "# Lot 08 edge measurements", "",
        "Medians across five independent release processes. CV uses the sample standard deviation of run means.",
        "WAL synchronization includes file writes and OS sync. The scan includes full frame validation and sync.",
        "Scan has 40 samples per run, so high quantiles share the maximum. Process timing and filesystem effects remain in the data.", "",
    ]
    transcripts = []
    for platform in PLATFORMS:
        lines += benchmark_table(platform)
        root = HERE / "qualification" / platform
        evidence = normalized((root / "execution-scenario.out").read_bytes())
        transcripts.append(evidence)
        text = (root / "test.log").read_text(encoding="utf-8")
        counts = re.findall(r"^test result: ok\. (\d+) passed; \d+ failed; (\d+) ignored;", text, re.MULTILINE)
        assert counts
        lines += [f"{platform} passed {sum(int(row[0]) for row in counts)} Rust tests, "
                  f"{sum(int(row[1]) for row in counts)} ignored.", ""]
    assert transcripts[0] == transcripts[1]
    lines += [f"Execution transcript SHA-256 {sha256(transcripts[0]).hexdigest()}.", ""]
    path = HERE / "results" / "summary.md"
    path.write_text("\n".join(lines), encoding="utf-8")
    print(path)


if __name__ == "__main__":
    main()
