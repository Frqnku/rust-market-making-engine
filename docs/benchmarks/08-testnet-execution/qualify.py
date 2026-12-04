"""Re-run the prior offline gate and collect Lot 08 evidence."""

import argparse
from hashlib import sha256
import importlib.util
from pathlib import Path
import re
import sys
from zipfile import ZipFile

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
SPEC = importlib.util.spec_from_file_location("risk", HERE.parent / "07-risk-management/qualify.py")
BASE = importlib.util.module_from_spec(SPEC)
sys.dont_write_bytecode = True
SPEC.loader.exec_module(BASE)


def packages(data):
    result = {}
    for package in data.decode().split("[[package]]")[1:]:
        fields = dict(re.findall(r'^(\w+) = "([^"]+)"$', package, re.MULTILINE))
        key = fields["name"], fields["version"], fields.get("source")
        result[key] = fields.get("checksum")
    return result


class Campaign(BASE.Campaign):
    def integrity(self, logfile):
        baseline = REPO / "docs/benchmarks/06-inventory-management/baseline-sha256.txt"
        with ZipFile(REPO / "lot-07-r1-audit.zip") as archive:
            old_lock = archive.read("Cargo.lock")
        current_lock = (REPO / "Cargo.lock").read_bytes()
        old, current = packages(old_lock), packages(current_lock)
        replaced = {key for key, value in old.items() if current.get(key) != value or key not in current}
        assert replaced == {("pin-project-lite", "0.2.18", "registry+https://github.com/rust-lang/crates.io-index")}
        assert ("pin-project-lite", "0.2.19", "registry+https://github.com/rust-lang/crates.io-index") in current
        with logfile.open("w", encoding="utf-8") as log:
            for line in baseline.read_text(encoding="utf-8").splitlines():
                digest, relative = line.split(maxsplit=1)
                data = old_lock if relative == "Cargo.lock" else (REPO / relative).read_bytes()
                assert sha256(data).hexdigest() == digest, relative
                print(f"baseline {relative} {digest}", file=log)
            print(f"lot08 Cargo.lock {sha256(current_lock).hexdigest()}", file=log)
            print(f"packages preserved={len(old) - len(replaced)} added={len(current.keys() - old.keys())}", file=log)
            print("replacement pin-project-lite 0.2.18 -> 0.2.19 (yanked, upstream issue 100)", file=log)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("platform")
    parser.add_argument("--benchmarks", action="store_true")
    parser.add_argument("--output", type=Path)
    args = parser.parse_args()
    output = args.output or HERE / "qualification" / args.platform
    BASE.Campaign = Campaign
    sys.argv = [sys.argv[0], args.platform, "--output", str(output)]
    base_result = BASE.main()

    campaign = Campaign(output)
    campaign.status = (output / "summary.txt").read_text().splitlines()
    actions = [
        ("execution-scenario", lambda log: campaign.scenario(log, "execution")),
        ("execution-repeat", lambda log: campaign.scenario(log, "execution")),
        ("signing", lambda log: campaign.cargo(log, "test", "--locked", "-p", "mm-hyperliquid",
            "--lib", "official_sdk_signing_vectors", "--", "--nocapture")),
        ("execution-allocations", lambda log: campaign.cargo(log, "test", "--locked", "-p", "mm-app",
            "--release", "--test", "execution_allocations", "--", "--nocapture")),
        ("wal", lambda log: campaign.cargo(log, "test", "--locked", "-p", "mm-app",
            "--lib", "execution_journal::tests", "--", "--nocapture")),
        ("crash", lambda log: campaign.cargo(log, "test", "--locked", "-p", "mm-app",
            "--lib", "forced_process_termination", "--", "--nocapture")),
        ("independent-model", lambda log: campaign.run(log, sys.executable,
            str(HERE / "model.py"), str(output / "crash.log"))),
        ("dependency-tree", lambda log: campaign.cargo(log, "tree", "--workspace", "--locked",
            "-e", "normal,build", "--no-dedupe")),
        ("execution-activation-held", lambda log: check_held(campaign, log)),
    ]
    for name, run in actions:
        campaign.check(name, run)
    if args.benchmarks:
        bench = HERE / "results" / args.platform
        bench.mkdir(parents=True, exist_ok=True)
        for run in range(1, 6):
            name = f"edge-{run}"
            campaign.check(name, lambda log: (bench / f"{name}.csv").write_bytes(
                campaign.run(log, "cargo", "bench", "--locked", "-p", "mm-app", "--bench",
                             "execution", separate=True)))
    return int(base_result or any(status.endswith(" 1") for status in campaign.status))


def check_held(campaign, log):
    output = campaign.run(log, "cargo", "run", "--quiet", "--locked", "-p", "mm-app",
                          "--", "--testnet-execution", valid=(1,))
    assert b"Testnet execution held" in output


if __name__ == "__main__":
    sys.exit(main())
