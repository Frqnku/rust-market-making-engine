"""Run the Lot 08-B probes after the inherited qualification campaign."""

import argparse
from hashlib import sha256
import os
from pathlib import Path
import subprocess
import sys

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]


def run(output):
    commands = {
        "fault-injection": ("cargo", "test", "--locked", "--offline", "-p", "mm-app", "--lib", "execution", "--", "--nocapture"),
        "signed-loopback-and-isolation": ("cargo", "test", "--locked", "--offline", "-p", "mm-hyperliquid", "--lib", "signed_transport", "--", "--nocapture"),
        "recovery-model": (sys.executable, str(HERE / "model.py"), str(output / "crash.log")),
        "paste-dependency-path": ("cargo", "tree", "--workspace", "--locked", "--offline", "-i", "paste", "-e", "normal,build"),
    }
    rows = []
    for label, command in commands.items():
        process = subprocess.run(command, cwd=REPO, env=dict(os.environ, CARGO_NET_OFFLINE="true"),
                                 stdout=subprocess.PIPE, stderr=subprocess.STDOUT, check=False)
        (output / f"{label}.log").write_bytes(process.stdout)
        rows.append(f"{label} {process.returncode}")
        print(rows[-1], flush=True)
    (output / "08-b-summary.txt").write_text("\n".join(rows) + "\n", encoding="utf-8")
    return int(any(not row.endswith(" 0") for row in rows))


def compare():
    platforms = [HERE / "qualification" / f"{platform}-verified" for platform in ("windows-msvc", "linux-wsl")]
    names = ("order", "pricing", "inventory", "risk", "execution")
    rows = []
    for name in names:
        snapshots = [(platform / f"{name}-scenario.out").read_bytes() for platform in platforms]
        assert snapshots[0] == snapshots[1], name
        rows.append(f"{name} {sha256(snapshots[0]).hexdigest()}")
    (HERE / "cross-platform-fingerprints.txt").write_text("\n".join(rows) + "\n", encoding="utf-8")
    print("\n".join(rows))
    return 0


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", nargs="?", type=Path)
    parser.add_argument("--compare", action="store_true")
    args = parser.parse_args()
    if not args.compare and args.output is None:
        parser.error("set the platform qualification output directory")
    sys.exit(compare() if args.compare else run(args.output.resolve()))
