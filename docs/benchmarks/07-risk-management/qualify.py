"""Run the complete offline Lot 07 qualification with the pinned toolchain."""

import argparse
import hashlib
import os
from pathlib import Path
import platform
import re
import subprocess
import sys
import tempfile

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
PYTHON = sys.executable
ALLOCATORS = ("book", "order", "restatement", "pricing", "inventory", "risk")
RUST = ("cargo",)
CAPTURE = "crates/app/tests/fixtures/golden-v2.mmcap"


def normal(data):
    return data.replace(b"\r\n", b"\n")


def digest(data):
    return hashlib.sha256(data).hexdigest()


class Campaign:
    def __init__(self, output):
        self.output = output
        self.output.mkdir(parents=True, exist_ok=True)
        self.environment = dict(os.environ, CARGO_NET_OFFLINE="true")
        self.environment.setdefault("CARGO_BUILD_JOBS", "4")
        self.status = []

    def run(self, logfile, *args, valid=(0,), separate=False):
        result = subprocess.run(args, cwd=REPO, env=self.environment, check=False,
                                stdout=subprocess.PIPE,
                                stderr=subprocess.PIPE if separate else subprocess.STDOUT)
        logfile.write_bytes(result.stdout + (result.stderr or b""))
        if result.returncode not in valid:
            raise RuntimeError(f"exit {result.returncode} from {' '.join(map(str, args))}")
        return result.stdout

    def check(self, name, test):
        logfile = self.output / f"{name}.log"
        try:
            test(logfile)
        except Exception as error:
            with logfile.open("a", encoding="utf-8") as file:
                file.write(f"\n{error}\n")
            status = 1
        else:
            status = 0
        self.status.append(f"{name} {status}")
        print(self.status[-1], flush=True)
        (self.output / "summary.txt").write_text("\n".join(self.status) + "\n", encoding="utf-8")

    def cargo(self, logfile, *args):
        return self.run(logfile, *RUST, *args)

    def scenario(self, logfile, name):
        data = normal(self.run(logfile, *RUST, "run", "--quiet", "--locked", "-p", "mm-app",
                               "--", f"--{name}-scenario", separate=True))
        (self.output / f"{name}-scenario.out").write_bytes(data)
        expected = normal((REPO / f"crates/app/tests/fixtures/{name}-scenario.txt").read_bytes())
        if data != expected:
            raise RuntimeError("scenario differs from fixture")
        return data

    def capture(self, logfile):
        with tempfile.TemporaryDirectory(prefix="mm-risk-capture-") as tmp:
            output = Path(tmp) / "golden.jsonl"
            a = self.cargo(logfile, "run", "--quiet", "--locked", "-p", "mm-app",
                           "--", "--verify-capture", CAPTURE)
            b = self.run(logfile, *RUST, "run", "--quiet", "--locked", "-p", "mm-app",
                         "--", "--export-capture", CAPTURE, "--output", output,
                         valid=(0, 3) if os.name == "nt" else (0,))
            c = self.run(logfile, PYTHON, "tools/capture_crosscheck.py", CAPTURE, output)
            logfile.write_bytes(a + b + c)

    def architecture(self, logfile):
        a = self.cargo(logfile, "tree", "-p", "mm-engine", "-e", "normal", "--locked")
        b = self.cargo(logfile, "tree", "-p", "mm-domain", "-e", "normal", "--locked")
        if len(a.splitlines()) != 2 or len(b.splitlines()) != 1 or b"mm-domain" not in a:
            raise RuntimeError("dependency direction changed")
        logfile.write_bytes(a + b)
        excluded = re.compile(r"\b(unsafe|f32|f64|Mutex|RwLock|tokio|serde)\b")
        for name in ("engine", "domain"):
            root = REPO / f"crates/{name}/src"
            for path in root.rglob("*.rs"):
                if path.relative_to(root).parts[0] in ("pricing", "pricing.rs"):
                    continue
                for index, line in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
                    if not line.lstrip().startswith("//") and excluded.search(line):
                        raise RuntimeError(f"unexpected dependency or numerical type {path}:{index}")

    def integrity(self, logfile):
        pinned = REPO / "docs/benchmarks/06-inventory-management/baseline-sha256.txt"
        with logfile.open("w", encoding="utf-8") as log:
            for line in pinned.read_text(encoding="utf-8").splitlines():
                expected, name = line.split(maxsplit=1)
                data = (REPO / name).read_bytes()
                if digest(data) != expected:
                    raise RuntimeError(f"baseline hash changed: {name}")
                print(f"{name} {expected}", file=log)

    def determinism(self, logfile):
        a = self.cargo(logfile, "test", "--locked", "-p", "mm-engine", "--lib",
                       "exact_risk_oracle", "--", "--nocapture")
        b = self.cargo(logfile, "test", "--locked", "-p", "mm-engine",
                       "--test", "pricing_integration", "--test", "inventory_oracle",
                       "--test", "risk_model", "--test", "risk_admission_oracle", "--", "--nocapture")
        outputs = []
        for name in ("inventory", "risk"):
            expected = (self.output / f"{name}-scenario.out").read_bytes()
            replay = self.scenario(self.output / f"{name}-replay.log", name)
            if replay != expected:
                raise RuntimeError(f"{name} scenario changed between runs")
            outputs.append(f"{name}_scenario_sha256={digest(replay)}\n")
        logfile.write_bytes(a + b + "".join(outputs).encode())


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("platform_label")
    parser.add_argument("--output", type=Path)
    args = parser.parse_args()
    output = args.output or HERE / "qualification" / args.platform_label
    campaign = Campaign(output)
    environment = [platform.platform(), platform.processor(), sys.version,
                   subprocess.check_output(["rustc", "-Vv"], text=True).strip(),
                   subprocess.check_output(["cargo", "-V"], text=True).strip(),
                   f"offline, Cargo jobs={campaign.environment['CARGO_BUILD_JOBS']}"]
    (output / "environment.txt").write_text("\n".join(environment) + "\n", encoding="utf-8")
    commands = [
        ("fmt", ("fmt", "--all", "--", "--check")),
        ("check", ("check", "--workspace", "--all-targets", "--locked")),
        ("clippy", ("clippy", "--workspace", "--all-targets", "--locked", "--", "-D", "warnings")),
        ("test", ("test", "--workspace", "--locked")),
        ("release", ("build", "--workspace", "--release", "--locked")),
        ("bench-build", ("bench", "--workspace", "--locked", "--no-run")),
        ("allocations", ("test", "-p", "mm-app", "--release", "--locked",
                         *(arg for name in ALLOCATORS for arg in ("--test", f"{name}_allocations")),
                         "--", "--nocapture")),
        ("crc-baseline", ("test", "-p", "mm-app", "--locked", "--features", "crc32c-bytewise-baseline")),
    ]
    for name, command in commands:
        campaign.check(name, lambda log: campaign.cargo(log, *command))
    for name in ("order", "pricing", "inventory", "risk"):
        campaign.check(f"{name}-scenario", lambda log: campaign.scenario(log, name))
    for name in ("risk", "inventory", "pricing", "accounting"):
        package = "domain" if name == "accounting" else "engine"
        fixture = f"crates/{package}/tests/fixtures/{name}-vectors.txt"
        campaign.check(f"{name}-oracle", lambda log: campaign.run(
            log, PYTHON, f"tools/{name}_oracle.py", "verify", fixture))
    campaign.check("determinism", campaign.determinism)
    campaign.check("architecture", campaign.architecture)
    campaign.check("lockfile-and-golden-hashes", campaign.integrity)
    campaign.check("capture", campaign.capture)
    return int(any(status.endswith(" 1") for status in campaign.status))


if __name__ == "__main__":
    sys.exit(main())
