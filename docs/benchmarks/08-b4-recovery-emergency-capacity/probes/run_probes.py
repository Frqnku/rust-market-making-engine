"""Run the Lot 08-B3 audit probes against a scratch copy of a source tree.

`--b3` runs the unchanged Lot 08-B3 probe file, for the Lot 08-B3 snapshot
(original defects). The default runs b4_probes.rs, the same probes with P3
and P4a rewritten for B4 semantics, on the B4 source.

The repository tree is never modified. The probe file is appended to the
copied runtime test module so it can use the private test hooks.
Usage: run_probes.py <platform> [--b3] [--source DIR] [--label NAME] [--target DIR]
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
B3_PROBES = REPO / "docs/benchmarks/08-b3-final-qualification/probes/b3_probes.rs"
B4_PROBES = HERE / "b4_probes.rs"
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
    parser.add_argument("--label", default="b4")
    parser.add_argument("--target", type=Path)
    parser.add_argument("--b3", action="store_true", help="run the unchanged Lot 08-B3 probe file")
    args = parser.parse_args()
    probes = B3_PROBES if args.b3 else B4_PROBES
    source = args.source.resolve()
    output = HERE / args.platform
    output.mkdir(parents=True, exist_ok=True)
    env = dict(os.environ, CARGO_NET_OFFLINE="true", CARGO_INCREMENTAL="0")
    env.setdefault("CARGO_BUILD_JOBS", "2")
    with tempfile.TemporaryDirectory(prefix="mm-b4-probe-") as directory:
        root = Path(directory)
        shutil.copytree(source / "crates", root / "crates",
                        ignore=shutil.ignore_patterns("target"))
        for name in ("Cargo.toml", "Cargo.lock", "rust-toolchain.toml"):
            shutil.copyfile(source / name, root / name)
        source_digest = tree_digest(root)
        with (root / TESTS).open("a", encoding="utf-8") as file:
            file.write("\n" + probes.read_text(encoding="utf-8"))
        env["CARGO_TARGET_DIR"] = str(args.target or (root / "target"))
        command = ["cargo", "test", "--offline", "--locked", "-p", "mm-app", "--lib",
                   "execution_runtime::runtime_tests::b3_probe", "--", "--nocapture", "--test-threads=1"]
        process = subprocess.run(command, cwd=root, env=env, check=False,
                                 stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    log = output / f"probes-{args.label}.log"
    header = (f"source_tree_sha256={source_digest}\nprobe_sha256="
              f"{hashlib.sha256(probes.read_bytes()).hexdigest()} ({probes.name})\n"
              f"command={' '.join(command)}\nexit={process.returncode}\n\n")
    log.write_bytes(header.encode() + process.stdout)
    for line in process.stdout.decode(errors="replace").splitlines():
        if "b3_probe=" in line or line.startswith("test result") or "panicked" in line:
            print(line[:400])
    print(f"exit={process.returncode} log={log}")
    return process.returncode


if __name__ == "__main__":
    sys.exit(main())
