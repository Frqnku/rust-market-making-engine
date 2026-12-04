#!/usr/bin/env python3
"""Compare five-process campaigns and verify cross-platform decisions."""

import csv
import hashlib
import re
import statistics
from collections import defaultdict
from pathlib import Path

HERE = Path(__file__).resolve().parent
BASELINE = HERE.parent / "06-inventory-management"
PLATFORMS = ("windows-msvc", "linux-wsl")
ROWS = {
    "timer", "inventory_varied", "inventory_decision", "pipeline_accepted",
    "pipeline_duplicate", "pipeline_older", "as_recompute",
    "pipeline_inventory_amend", "pipeline_inventory_cancel",
}


def means(path, stem="inventory"):
    results = defaultdict(list)
    for run in range(1, 6):
        with (path / f"{stem}-{run}.csv").open(newline="", encoding="utf-8") as file:
            for row in csv.DictReader(file):
                if row["operation"] in ROWS:
                    results[row["operation"], row["occupancy"]].append(float(row["mean_ns"]))
    if any(len(values) != 5 for values in results.values()):
        raise ValueError(f"incomplete benchmark campaign at {path}")
    return results


def stats(values):
    if not values:
        return "—"
    cv = statistics.pstdev(values) * 100 / statistics.mean(values)
    return f"{statistics.median(values):.2f} [{min(values):.2f}, {max(values):.2f}] {cv:.1f}%"


def compare():
    lines = [
        "# Lot 06 and Lot 06-R1 performance",
        "",
        "Each cell shows median batch mean in ns, range across five processes and population CV.",
        "Both versions use 10,000 operations and 5,000 warm-up calls. Windows is unpinned",
        "and WSL pins a logical CPU. The paired campaign alternates the order of the original",
        "and hardened binaries. Historical host load and scheduling are uncontrolled.",
        "Ranges and CV show observed dispersion. The two correction workloads are new.",
        "Per-process CSVs and platform summaries report timer-inclusive percentiles and throughput.",
    ]
    for platform in PLATFORMS:
        original_dir = BASELINE / "results" / platform
        current_dir = HERE / "results" / platform
        original = (original_dir / "environment.txt").read_text(encoding="utf-8")
        current = (current_dir / "environment.txt").read_text(encoding="utf-8")
        baseline_hash = re.search(r"^inventory binary SHA256 ([0-9a-f]{64}) ", original, re.M)[1]
        before = means(original_dir)
        paired = {}
        identity = "This campaign uses the archived rows as the only baseline."
        if (current_dir / "baseline-inventory-1.csv").is_file():
            paired = means(current_dir, "baseline-inventory")
            if f"baseline-inventory binary SHA256 {baseline_hash} " in current:
                identity = "The paired baseline binary matches the archived Lot 06 SHA-256."
            else:
                identity = "The supplied paired baseline binary differs from the archived SHA-256."
        after = means(current_dir)
        lines += [
            "", f"## {platform}", "", identity, "",
            "| Operation | Occupancy | Archived Lot 06 | Paired Lot 06 | Paired Lot 06-R1 |",
            "| --- | --- | ---: | ---: | ---: |",
        ]
        for key, values in after.items():
            lines.append(
                f"| {key[0]} | {key[1]} | {stats(before.get(key))} | "
                f"{stats(paired.get(key))} | {stats(values)} |"
            )
    (HERE / "comparison.md").write_text("\n".join(lines) + "\n", encoding="utf-8")


def determinism():
    roots = [HERE / "qualification" / platform for platform in PLATFORMS]
    lines = []
    for scenario in ("inventory", "pricing", "order"):
        first, second = [(root / f"{scenario}-scenario.out").read_bytes() for root in roots]
        if first != second:
            raise ValueError(f"{scenario} scenario differs across platforms")
        if scenario == "inventory":
            for root in roots:
                if first != (root / "inventory-replay.out").read_bytes():
                    raise ValueError(f"inventory replay differs at {root}")
        lines.append(f"{scenario} scenario SHA-256 {hashlib.sha256(first).hexdigest()}")
    values = [
        re.findall(r"(?:model fingerprint |pricing determinism digest: )([0-9a-f]{16})\b",
                   (root / "determinism.log").read_text(encoding="utf-8"))
        for root in roots
    ]
    if any(len(value) != 2 for value in values) or sorted(values[0]) != sorted(values[1]):
        raise ValueError("model/replay fingerprints differ across platforms")
    lines.append(f"Cross-platform model and replay fingerprints: {', '.join(sorted(set(values[0])))}")
    (HERE / "cross-platform.txt").write_text("\n".join(lines) + "\n", encoding="utf-8")


if __name__ == "__main__":
    determinism()
    compare()
