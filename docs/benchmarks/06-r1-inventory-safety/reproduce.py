#!/usr/bin/env python3
"""Reproduce the observed behavior with Lot 06 sources from the original audit ZIP."""

import os
import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path
from zipfile import ZipFile

REPO = Path(__file__).resolve().parents[3]
INTEGRATION = Path("crates/engine/tests/inventory_integration.rs")
STRATEGIES = Path("crates/engine/tests/pricing_strategies.rs")

INTEGRATION_CASES = {
    "positional_breach_is_suppressed_before_quantity_tolerance": "ok",
    "quantity_tolerance_applies_inside_the_configured_order_maximum": "FAILED",
    "price_tolerance_cannot_keep_a_quote_inside_the_dynamic_minimum": "FAILED",
    "pending_marketability_is_canceled_before_waiting": "FAILED",
}


def run(root, suite, cases):
    result = subprocess.run(
        ["cargo", "test", "--offline", "--locked", "-p", "mm-engine", "--test", suite],
        cwd=root, env={**os.environ, "CARGO_TARGET_DIR": str(root / "target")},
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, timeout=300,
    )
    print(result.stdout, end="")
    for name, status in cases.items():
        if f"test {name} ... {status}" not in result.stdout.splitlines():
            raise RuntimeError(f"baseline did not reproduce {name}: expected {status}")
    if "test result: FAILED" not in result.stdout:
        raise RuntimeError(f"expected observed Lot 06 failures in {suite}")


def main():
    archive = Path(sys.argv[1]) if len(sys.argv) > 1 else REPO / "lot-06-audit.zip"
    with tempfile.TemporaryDirectory(prefix="mm-06-baseline-") as directory, ZipFile(archive) as original:
        root = Path(directory)
        shutil.copytree(REPO / "crates", root / "crates")
        for name in ("Cargo.toml", "Cargo.lock", "rust-toolchain.toml"):
            shutil.copyfile(REPO / name, root / name)
        for name in ("inventory/policy.rs", "pricing/inventory.rs", "pricing/repricing.rs", "pricing/strategy.rs"):
            source = f"crates/engine/src/{name}"
            (root / source).write_bytes(original.read(source))
        integration = original.read(INTEGRATION.as_posix()).decode("utf-8")
        current = (REPO / INTEGRATION).read_text(encoding="utf-8")
        for name in INTEGRATION_CASES:
            match = re.search(rf"^#\[test\]\nfn {name}\(\) \{{.*?^\}}\n", current, re.M | re.S)
            if match is None:
                raise RuntimeError(f"missing regression {name}")
            integration += f"\n{match[0]}"
        (root / INTEGRATION).write_text(integration, encoding="utf-8")
        run(root, INTEGRATION.stem, INTEGRATION_CASES)
        run(root, STRATEGIES.stem, {"dynamic_clamping_cannot_narrow_the_exact_configured_minimum": "FAILED"})


if __name__ == "__main__":
    main()
