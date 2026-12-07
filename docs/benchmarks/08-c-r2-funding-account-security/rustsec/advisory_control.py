"""Runs the serde_json advisory regression tests against both lockfiles.

The R2 source is copied twice into a work directory outside the repository:
once as is (serde_json 1.0.157) and once with the Lot 08-C-R1 manifest and
lockfile (serde_json 1.0.154), taken from the R1 audit package. Each test of
crates/hyperliquid/tests/serde_json_advisories.rs runs in its own process,
because a stack overflow aborts the whole test binary.

Expected: every test passes on 1.0.157; on 1.0.154 the venue decoders and
both reproducers fail (refusal missing, map smuggling accepted, or the
process aborts on stack overflow).

Usage: py -3 -I advisory_control.py <work-dir> <output-file>
"""
import os
from pathlib import Path
import shutil
import subprocess
import sys
import zipfile

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[3]
R1_PACKAGE = REPO / "lot-08-c-r1-audit.zip"
TESTS = (
    "market_data_envelope_refuses_the_private_raw_value_key",
    "deeply_nested_private_keys_in_venue_input_fail_without_exhausting_the_stack",
    "private_info_rows_refuse_the_private_raw_value_key",
    "locked_serde_json_bounds_nested_raw_value_parsing",
    "locked_serde_json_validates_raw_value_taken_from_a_map",
)


def prepare(root, legacy):
    if root.exists():
        shutil.rmtree(root)
    shutil.copytree(REPO / "crates", root / "crates", ignore=shutil.ignore_patterns("target"))
    for file in ("Cargo.toml", "Cargo.lock", "rust-toolchain.toml"):
        shutil.copyfile(REPO / file, root / file)
    if legacy:
        with zipfile.ZipFile(R1_PACKAGE) as package:
            (root / "Cargo.lock").write_bytes(package.read("Cargo.lock"))
            (root / "Cargo.toml").write_bytes(package.read("Cargo.toml"))


def cargo(arguments, root, target):
    env = dict(os.environ, CARGO_NET_OFFLINE="true", CARGO_TARGET_DIR=str(target))
    env.pop("RUSTFLAGS", None)
    return subprocess.run(["cargo", *arguments], cwd=root, env=env, check=False,
                          stdout=subprocess.PIPE, stderr=subprocess.STDOUT)


def main():
    work, output = Path(sys.argv[1]), Path(sys.argv[2])
    work.mkdir(parents=True, exist_ok=True)
    lines = []
    for variant, legacy in (("serde_json_1.0.157", False), ("serde_json_1.0.154", True)):
        root, target = work / variant, work / f"{variant}-target"
        prepare(root, legacy)
        base = ["test", "--locked", "-p", "mm-hyperliquid", "--test", "serde_json_advisories"]
        tree = cargo(["tree", "--locked", "-i", "serde_json", "-e", "normal", "--depth", "0"],
                     root, target)
        lines.append(f"{variant}: {tree.stdout.decode().strip()}")
        build = cargo([*base, "--no-run"], root, target)
        if build.returncode != 0:
            raise SystemExit(build.stdout.decode(errors="replace")[-4000:])
        for test in TESTS:
            result = cargo([*base, "--", "--exact", test], root, target)
            text = result.stdout.decode("utf-8", errors="replace")
            overflow = "has overflowed its stack" in text
            verdict = "pass" if result.returncode == 0 else ("stack-overflow" if overflow else "fail")
            lines.append(f"{variant} {test} {verdict} exit={result.returncode}")
    output.write_text("\n".join(lines) + "\n", encoding="utf-8", newline="\n")
    print("\n".join(lines))


if __name__ == "__main__":
    main()
