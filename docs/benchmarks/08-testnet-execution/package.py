"""Package and verify the source and collected Lot 08 evidence."""

import argparse
from hashlib import sha256
import json
from pathlib import Path
from zipfile import ZIP_DEFLATED, ZipFile, ZipInfo

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
ARCHIVE = REPO / "lot-08-audit.zip"
FIXED = [
    "AGENTS.md", "CLAUDE.md", "ARCHITECTURE.md", "Cargo.toml", "Cargo.lock",
    "README.md", "ROADMAP.md", "rust-toolchain.toml", "lot-07-r1-audit.zip",
    "docs/benchmarks/06-inventory-management/baseline-sha256.txt",
    "docs/benchmarks/07-risk-management/qualify.py",
    "docs/benchmarks/07-risk-management/mutate.py",
    "docs/benchmarks/07-r1-risk-safety/mutate.py",
]
SOURCE_SUFFIXES = {".rs", ".toml", ".txt", ".json", ".hex", ".mmcap"}
EVIDENCE_SUFFIXES = {".py", ".md", ".txt", ".csv", ".out", ".log", ".json"}


def files():
    paths = {REPO / name for name in FIXED}
    for path in (REPO / "crates").rglob("*"):
        if path.is_file() and path.suffix in SOURCE_SUFFIXES:
            paths.add(path)
    paths.update((REPO / "tools").glob("*.py"))
    paths.update((REPO / "docs").glob("*.md"))
    for folder in ("adr", "specs", "deliveries"):
        for path in (REPO / "docs" / folder).iterdir():
            if path.is_file() and path.suffix in {".md", ".json"}:
                paths.add(path)
    for path in HERE.rglob("*"):
        if path.is_file() and path.suffix in EVIDENCE_SUFFIXES and not path.name.startswith("."):
            paths.add(path)
    return sorted(paths, key=lambda path: path.relative_to(REPO).as_posix())


def digest(data):
    return sha256(data).hexdigest()


def build():
    manifest = {
        "lot": "08",
        "scope": "Partial offline execution and Testnet observation evidence",
        "files": {},
    }
    with ZipFile(ARCHIVE, "x", compression=ZIP_DEFLATED, compresslevel=9) as archive:
        for path in files():
            name = path.relative_to(REPO).as_posix()
            payload = path.read_bytes()
            # Only the small, synthetic baseline market-data capture belongs here.
            if path.suffix == ".mmcap" and path.name != "golden-v2.mmcap":
                raise ValueError(f"unapproved capture: {name}")
            entry = ZipInfo(name, date_time=(2026, 12, 4, 0, 0, 0))
            entry.compress_type = ZIP_DEFLATED
            archive.writestr(entry, payload, compresslevel=9)
            manifest["files"][name] = {"size": len(payload), "sha256": digest(payload)}
        entry = ZipInfo("MANIFEST.json", date_time=(2026, 12, 4, 0, 0, 0))
        entry.compress_type = ZIP_DEFLATED
        archive.writestr(entry, json.dumps(manifest, indent=2, sort_keys=True) + "\n")


def verify():
    with ZipFile(ARCHIVE) as archive:
        assert archive.testzip() is None
        members = archive.namelist()
        manifest = json.loads(archive.read("MANIFEST.json"))
        assert len(members) == len(set(members))
        assert set(members) == manifest["files"].keys() | {"MANIFEST.json"}
        for name, metadata in manifest["files"].items():
            payload = archive.read(name)
            assert len(payload) == metadata["size"] and digest(payload) == metadata["sha256"]
    print(f"{ARCHIVE.name} entries={len(members)} sha256={digest(ARCHIVE.read_bytes())}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--verify", action="store_true")
    args = parser.parse_args()
    if not args.verify:
        build()
    verify()
