"""Lot 08-B3 mutation campaigns on the final source.

Execution: the 26 Lot 08-B2 mutations, unchanged, plus the Lot 08-B3 WAL
prefix mutation, reported separately. Risk: the 35 inherited Lot 07-R1
mutations. A mutant counts as detected only when the selected tests compile,
run and report `test result: FAILED`. Usage: mutate.py <platform> [--risk]
"""
import argparse
import importlib.util
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
BENCH = HERE.parent
WAL = "crates/app/src/execution_journal.rs"
sys.dont_write_bytecode = True

B3_CASES = [
    ("write_after_refused_append", WAL,
     "if result.is_err() {\n                        journal.faulted = true;",
     "if result.is_err() && false {\n                        journal.faulted = true;",
     "mm-app", "execution_journal::tests::refused_append_keeps_later_offers_out_of_the_file"),
]


def load(path, name):
    spec = importlib.util.spec_from_file_location(name, BENCH / path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def environment(root):
    env = dict(os.environ, CARGO_NET_OFFLINE="true", CARGO_INCREMENTAL="0",
               CARGO_TARGET_DIR=str(root / "target"))
    env.setdefault("CARGO_BUILD_JOBS", "2")
    for profile in ("DEV", "TEST", "RELEASE", "BENCH"):
        env.setdefault(f"CARGO_PROFILE_{profile}_DEBUG", "0")
    return env


def execution(platform):
    inherited = list(load("08-b2-runtime-integration/mutate.py", "lot08b2").execution_cases())
    assert len(inherited) == 26
    cases = [("b2", case) for case in inherited] + [("b3", case) for case in B3_CASES]
    for _, (name, file, before, *_rest) in cases:
        assert (REPO / file).read_text(encoding="utf-8").count(before) >= 1, f"missing anchor: {name}"
    logs = HERE / platform / "mutation-execution"
    logs.mkdir(parents=True, exist_ok=True)
    rows = []
    with tempfile.TemporaryDirectory(prefix="mm-b3-mutation-") as directory:
        root = Path(directory)
        env = environment(root)
        shutil.copytree(REPO / "crates", root / "crates", ignore=shutil.ignore_patterns("target"))
        for file in ("Cargo.toml", "Cargo.lock", "rust-toolchain.toml"):
            shutil.copyfile(REPO / file, root / file)
        prefix = ["cargo", "test", "--offline", "--locked"]
        baseline = subprocess.run([*prefix, "-p", "mm-app", "--lib", "execution"], cwd=root, env=env,
                                  stdout=subprocess.PIPE, stderr=subprocess.STDOUT, check=False)
        (logs / "baseline.log").write_bytes(baseline.stdout)
        baseline.check_returncode()
        for group, (name, file, before, after, crate, test) in cases:
            path = root / file
            original = path.read_text(encoding="utf-8")
            path.write_text(original.replace(before, after, 1), encoding="utf-8")
            try:
                result = subprocess.run([*prefix, "-p", crate, "--lib", test], cwd=root, env=env,
                                        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, check=False)
            finally:
                path.write_text(original, encoding="utf-8")
            (logs / f"{name}.log").write_bytes(result.stdout)
            if result.returncode == 0:
                status = "SURVIVED"
            elif b"test result: FAILED" in result.stdout:
                status = "DETECTED"
            else:
                status = "INVALID"
            rows.append(f"{group} {name} {status} {test}")
            print(rows[-1], flush=True)
            (logs / "summary.txt").write_text("\n".join(rows) + "\n", encoding="utf-8")
    return int(any(" DETECTED " not in row for row in rows))


def risk(platform):
    lot07r1 = load("07-r1-risk-safety/mutate.py", "lot07r1")
    output = HERE / platform / "mutation-risk"
    sys.argv = [sys.argv[0], platform, "--output", str(output)]
    return lot07r1.BASE.main(lot07r1.CASES, ("risk_recovery",), HERE)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("platform")
    parser.add_argument("--risk", action="store_true")
    args = parser.parse_args()
    return risk(args.platform) if args.risk else execution(args.platform)


if __name__ == "__main__":
    sys.exit(main())
