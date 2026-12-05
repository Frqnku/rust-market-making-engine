"""Run the Lot 08-B3 audit probes against a scratch copy of the workspace.

The repository tree is never modified. The probes are appended to the copied
runtime test module so they can use the same private test hooks as the
product tests. Usage: run_probes.py <platform> [--source DIR] [--label NAME]
"""
import argparse
import hashlib
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[3]
TESTS = Path("crates/app/src/execution_runtime/tests.rs")


def tree_digest(root):
    digest = hashlib.sha256()
    files = [root / name for name in ("Cargo.toml", "Cargo.lock", "rust-toolchain.toml")]
    files += sorted(path for path in (root / "crates").rglob("*")
                    if path.is_file() and "target" not in path.relative_to(root).parts)
    for path in files:
        digest.update(path.relative_to(root).as_posix().encode() + b"\0")
        digest.update(hashlib.sha256(path.read_bytes()).digest())
    return digest.hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("platform")
    parser.add_argument("--source", type=Path, default=REPO)
    parser.add_argument("--label", default="final")
    parser.add_argument("--target", type=Path)
    args = parser.parse_args()
    source = args.source.resolve()
    output = HERE / args.platform
    output.mkdir(parents=True, exist_ok=True)
    env = dict(os.environ, CARGO_NET_OFFLINE="true", CARGO_INCREMENTAL="0")
    env.setdefault("CARGO_BUILD_JOBS", "2")
    with tempfile.TemporaryDirectory(prefix="mm-b3-probe-") as directory:
        root = Path(directory)
        shutil.copytree(source / "crates", root / "crates",
                        ignore=shutil.ignore_patterns("target"))
        for name in ("Cargo.toml", "Cargo.lock", "rust-toolchain.toml"):
            shutil.copyfile(source / name, root / name)
        source_digest = tree_digest(root)
        with (root / TESTS).open("a", encoding="utf-8") as file:
            file.write("\n" + (HERE / "b3_probes.rs").read_text(encoding="utf-8"))
        env["CARGO_TARGET_DIR"] = str(args.target or (root / "target"))
        command = ["cargo", "test", "--offline", "--locked", "-p", "mm-app", "--lib",
                   "execution_runtime::runtime_tests::b3_probe", "--", "--nocapture", "--test-threads=1"]
        process = subprocess.run(command, cwd=root, env=env, check=False,
                                 stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    log = output / f"probes-{args.label}.log"
    header = (f"source_tree_sha256={source_digest}\nprobe_sha256="
              f"{hashlib.sha256((HERE / 'b3_probes.rs').read_bytes()).hexdigest()}\n"
              f"command={' '.join(command)}\nexit={process.returncode}\n\n")
    log.write_bytes(header.encode() + process.stdout)
    for line in process.stdout.decode(errors="replace").splitlines():
        if line.startswith("b3_probe=") or line.startswith("test ") or "panicked" in line:
            print(line)
    print(f"exit={process.returncode} log={log}")
    return process.returncode


if __name__ == "__main__":
    sys.exit(main())
