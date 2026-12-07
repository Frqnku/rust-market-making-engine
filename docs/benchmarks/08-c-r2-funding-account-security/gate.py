"""Lot 08-C-R2 wrapper of the inherited Lot 08 offline gate.

The inherited gate (08-testnet-execution/qualify.py) accepts exactly one
lockfile change against the Lot 07-R1 lockfile: pin-project-lite 0.2.18 ->
0.2.19. Lot 08-C-R2 makes one more change, approved by the owner:
serde_json 1.0.154 -> 1.0.157 (RUSTSEC-2026-0649 and RUSTSEC-2026-0650).
This wrapper runs the inherited gate unchanged except for that check. The
replacement check accepts exactly these two replacements, requires the new
versions with their checksums, and still verifies every pinned baseline hash
(Cargo.lock against the Lot 07-R1 lockfile, fixtures against the working
tree). The inherited script is not modified.

Usage: gate.py <platform> --output <directory>
"""
from hashlib import sha256
import importlib.util
from pathlib import Path
import sys
from zipfile import ZipFile

HERE = Path(__file__).resolve().parent
BENCH = HERE.parent
REPO = HERE.parents[2]
CRATES_IO = "registry+https://github.com/rust-lang/crates.io-index"
sys.dont_write_bytecode = True

SPEC = importlib.util.spec_from_file_location("lot08_gate", BENCH / "08-testnet-execution/qualify.py")
GATE = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(GATE)

REPLACED = {
    ("pin-project-lite", "0.2.18", CRATES_IO),
    ("serde_json", "1.0.154", CRATES_IO),
}
REPLACEMENTS = {
    ("pin-project-lite", "0.2.19", CRATES_IO): None,
    ("serde_json", "1.0.157", CRATES_IO): "debc07d7854b58dfc9e9b75c1ed833dbc8fa7e5a1458fc0c7e33d217567eb9cc",
}


def integrity(self, logfile):
    baseline = REPO / "docs/benchmarks/06-inventory-management/baseline-sha256.txt"
    with ZipFile(REPO / "lot-07-r1-audit.zip") as archive:
        old_lock = archive.read("Cargo.lock")
    current_lock = (REPO / "Cargo.lock").read_bytes()
    old, current = GATE.packages(old_lock), GATE.packages(current_lock)
    replaced = {key for key, value in old.items() if current.get(key) != value or key not in current}
    assert replaced == REPLACED, sorted(replaced)
    for key, checksum in REPLACEMENTS.items():
        assert key in current, key
        assert checksum is None or current[key] == checksum, key
    with logfile.open("w", encoding="utf-8") as log:
        for line in baseline.read_text(encoding="utf-8").splitlines():
            digest, relative = line.split(maxsplit=1)
            data = old_lock if relative == "Cargo.lock" else (REPO / relative).read_bytes()
            assert sha256(data).hexdigest() == digest, relative
            print(f"baseline {relative} {digest}", file=log)
        print(f"lot08 Cargo.lock {sha256(current_lock).hexdigest()}", file=log)
        print(f"packages preserved={len(old) - len(replaced)} added={len(current.keys() - old.keys())}", file=log)
        print("replacement pin-project-lite 0.2.18 -> 0.2.19 (yanked, upstream issue 100)", file=log)
        print("replacement serde_json 1.0.154 -> 1.0.157 (RUSTSEC-2026-0649, RUSTSEC-2026-0650; Lot 08-C-R2)",
              file=log)


GATE.Campaign.integrity = integrity

if __name__ == "__main__":
    sys.exit(GATE.main())
