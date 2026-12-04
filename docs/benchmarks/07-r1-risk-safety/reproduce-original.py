"""Reproduce the four safety regressions on the accepted Lot 07 source."""

from pathlib import Path
import os
import subprocess
import tempfile
from zipfile import ZipFile

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]


def main():
    source = (REPO / "crates/engine/tests/risk_recovery.rs").read_text(encoding="utf-8")
    initial = source.split("\nfn evidence(", 1)[0]
    cancellation = source[source.index("#[test]\nfn cancelling_permit_is_bound_to_the_private_transport_epoch"):]
    with tempfile.TemporaryDirectory(prefix="mm-risk-original-") as directory:
        root = Path(directory)
        with ZipFile(REPO / "lot-07-audit.zip") as archive:
            members = [name for name in archive.namelist()
                       if name.startswith("crates/") or name in ("Cargo.toml", "Cargo.lock", "rust-toolchain.toml")]
            archive.extractall(root, members)
        (root / "crates/engine/tests/risk_r1_reproduction.rs").write_text(
            initial + "\n" + cancellation, encoding="utf-8",
        )
        env = dict(os.environ, CARGO_NET_OFFLINE="true", CARGO_TARGET_DIR=str(root / "target"))
        result = subprocess.run(
            ["cargo", "test", "--offline", "--locked", "-p", "mm-engine", "--test", "risk_r1_reproduction"],
            cwd=root, env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, check=False,
        )
        (HERE / "baseline-reproduction.log").write_bytes(result.stdout)
        if result.returncode == 0 or b"0 passed; 4 failed" not in result.stdout:
            raise SystemExit("the original implementation did not reproduce all four failures")
        print("Four original safety regressions reproduced")


if __name__ == "__main__":
    main()
