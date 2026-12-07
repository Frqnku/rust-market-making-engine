"""Lot 08-C-R2 targeted benchmarks for the modified paths.

1. serde_json A/B on the final R2 source: `serde_json_1.0.154` (the Lot
   08-C-R1 manifest and lockfile entries, taken from the R1 audit package)
   against `serde_json_1.0.157` (this lot). Nothing else differs. Each round
   runs both variants, alternating the order, on the same host:
   - the mm-hyperliquid `market_data` criterion bench (envelope split, which
     borrows a `RawValue`; book decode and validation; publication copy);
   - the decode columns of the Lot 08-C account probe (order frame, 500-fill
     page, 500-funding page; typed decoding of private data).
2. The engine attribution bench (`cargo bench -p mm-engine --bench
   attribution`), which alternates `Execution(Fill)` and `VenueFill` within
   one process and times attribution on a full ring.

Absolute performance qualification is deferred to Lot 11. These runs show
the relative effect of the changes on one host; the host condition is
recorded with the results.

Usage: ab.py <platform> [--rounds N]
"""
import argparse
import csv
import os
from pathlib import Path
import re
import shutil
import statistics
import subprocess
import sys
import tempfile
import zipfile

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
R1_PACKAGE = REPO / "lot-08-c-r1-audit.zip"
PROBE = "execution_runtime::runtime_tests::account::c08_account_probe"
DECODE = ("decode_order_frame_ns", "decode_fill_page_ns", "decode_funding_page_ns")
CRITERION = re.compile(r"^(market_data/\S+)\s+time:\s+\[\S+ \S+ (\S+) (\S+) \S+ \S+\]", re.MULTILINE)
UNITS = {"ps": 1e-3, "ns": 1.0, "µs": 1e3, "us": 1e3, "ms": 1e6, "s": 1e9}


def environment(target):
    env = dict(os.environ, CARGO_NET_OFFLINE="true", CARGO_TARGET_DIR=str(target))
    env.pop("RUSTFLAGS", None)
    return env


def prepare(root, variant):
    shutil.copytree(REPO / "crates", root / "crates", ignore=shutil.ignore_patterns("target"))
    for file in ("Cargo.toml", "Cargo.lock", "rust-toolchain.toml"):
        shutil.copyfile(REPO / file, root / file)
    if variant == "serde_json_1.0.154":
        with zipfile.ZipFile(R1_PACKAGE) as package:
            (root / "Cargo.lock").write_bytes(package.read("Cargo.lock"))
            (root / "Cargo.toml").write_bytes(package.read("Cargo.toml"))


def run(command, root, env):
    process = subprocess.run(command, cwd=root, env=env, check=False,
                             stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    text = process.stdout.decode("utf-8", errors="replace")
    if process.returncode != 0:
        raise SystemExit(f"{' '.join(command)} failed in {root}:\n{text[-4000:]}")
    return text


def criterion(text):
    rows = {}
    for name, value, unit in CRITERION.findall(text):
        rows[name] = float(value) * UNITS[unit]
    return rows


def probe(text):
    rows = [line.split(",") for line in text.splitlines() if line.startswith("c08_account,")]
    columns = ("sample", "decode_order_frame_ns", "decode_fill_page_ns", "decode_funding_page_ns")
    return {name: statistics.median(int(row[index]) for row in rows)
            for index, name in enumerate(columns) if index > 0}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("platform")
    parser.add_argument("--rounds", type=int, default=5)
    args = parser.parse_args()
    output = HERE / args.platform / "ab"
    output.mkdir(parents=True, exist_ok=True)
    variants = ("serde_json_1.0.154", "serde_json_1.0.157")
    samples = []
    log = []
    with tempfile.TemporaryDirectory(prefix="mm-r2-ab-") as directory:
        roots = {}
        for variant in variants:
            root = Path(directory) / variant
            prepare(root, variant)
            env = environment(root / "target")
            tree = run(["cargo", "tree", "--locked", "-i", "serde_json", "-e", "normal", "--depth", "0"],
                       root, env)
            log.append(f"{variant}: {tree.strip()}")
            run(["cargo", "bench", "--locked", "-p", "mm-hyperliquid", "--bench", "market_data",
                 "--no-run"], root, env)
            run(["cargo", "test", "--locked", "--release", "-p", "mm-app", "--lib", "--no-run"], root, env)
            roots[variant] = (root, env)
        for round_ in range(args.rounds):
            order = variants if round_ % 2 == 0 else tuple(reversed(variants))
            for variant in order:
                root, env = roots[variant]
                bench = run(["cargo", "bench", "--locked", "-p", "mm-hyperliquid", "--bench",
                             "market_data", "--", "--warm-up-time", "1", "--measurement-time", "3",
                             "--noplot"], root, env)
                for name, value in criterion(bench).items():
                    samples.append((round_, variant, name, value))
                text = run(["cargo", "test", "--locked", "--release", "-p", "mm-app", "--lib", "--",
                            "--ignored", "--exact", PROBE, "--nocapture"], root, env)
                for name, value in probe(text).items():
                    samples.append((round_, variant, f"c08_probe/{name}", value))
                print(f"round {round_} {variant} done", flush=True)
    with (output / "ab-raw.csv").open("w", newline="", encoding="utf-8") as file:
        writer = csv.writer(file)
        writer.writerow(("round", "variant", "metric", "ns"))
        writer.writerows(samples)
    metrics = sorted({row[2] for row in samples})
    lines = [*log, "", "metric,median_1.0.154_ns,median_1.0.157_ns,ratio_157_over_154,rounds"]
    for metric in metrics:
        medians = [statistics.median(row[3] for row in samples if row[1] == v and row[2] == metric)
                   for v in variants]
        lines.append(f"{metric},{medians[0]:.1f},{medians[1]:.1f},{medians[1] / medians[0]:.3f},"
                     f"{args.rounds}")
    engine = run(["cargo", "bench", "--locked", "-p", "mm-engine", "--bench", "attribution"], REPO,
                 dict(os.environ, CARGO_NET_OFFLINE="true"))
    lines += ["", *[line for line in engine.splitlines() if line.startswith("r2_attribution,")]]
    (output / "ab-summary.txt").write_text("\n".join(lines) + "\n", encoding="utf-8")
    print("\n".join(lines))
    return 0


if __name__ == "__main__":
    sys.exit(main())
