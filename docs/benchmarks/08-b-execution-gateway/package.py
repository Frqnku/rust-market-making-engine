"""Build and verify the Lot 08-B source and evidence archive."""

import argparse
from hashlib import sha256
import json
from pathlib import Path
from zipfile import ZIP_DEFLATED, ZipFile, ZipInfo

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
ARCHIVE = REPO / "lot-08-b-audit.zip"
SOURCE_SUFFIXES = {".rs", ".toml", ".txt", ".json", ".hex"}
EVIDENCE_SUFFIXES = {".py", ".md", ".txt", ".csv", ".out", ".log", ".json"}


def files():
    fixed = {"AGENTS.md", "CLAUDE.md", "ARCHITECTURE.md", "ROADMAP.md", "README.md",
             "Cargo.toml", "Cargo.lock", "rust-toolchain.toml",
             "crates/app/tests/fixtures/golden-v2.mmcap",
             "docs/specs/08-testnet-observe.example.json",
             "docs/benchmarks/06-inventory-management/baseline-sha256.txt",
             "docs/benchmarks/08-testnet-execution/model.py",
             "docs/benchmarks/08-testnet-execution/qualify.py",
             "docs/benchmarks/08-testnet-execution/mutate.py",
             "docs/benchmarks/07-risk-management/qualify.py",
             "docs/benchmarks/07-risk-management/mutate.py",
             "docs/benchmarks/07-r1-risk-safety/mutate.py"}
    paths = {REPO / name for name in fixed}
    for crate in (REPO / "crates").iterdir():
        paths.add(crate / "Cargo.toml")
        for folder in ("src", "tests", "benches"):
            paths.update(path for path in (crate / folder).rglob("*")
                         if path.is_file() and path.suffix in SOURCE_SUFFIXES)
    paths.update((REPO / "tools").glob("*.py"))
    for folder in ("docs", "docs/adr", "docs/specs", "docs/deliveries"):
        paths.update((REPO / folder).glob("*.md"))
    for path in HERE.rglob("*"):
        parts = path.relative_to(HERE).parts
        if path.suffix not in EVIDENCE_SUFFIXES or path.name.startswith("risk-stages."):
            continue
        if parts[0] in {"qualification", "results"} and not parts[1].endswith("-verified"):
            continue
        if parts[:2] == ("mutation", "linux-wsl"):
            continue
        paths.add(path)
    return sorted(paths)


def hash_bytes(blob):
    return sha256(blob).hexdigest()


def write(archive, name, content):
    metadata = ZipInfo(name, date_time=(2026, 12, 4, 0, 0, 0))
    metadata.compress_type = ZIP_DEFLATED
    archive.writestr(metadata, content, compresslevel=9)


def build():
    manifest = {"lot": "08-B", "files": {}}
    with ZipFile(ARCHIVE, "x") as archive:
        for path in files():
            assert path.is_file() and not path.is_symlink()
            name = path.relative_to(REPO).as_posix()
            contents = path.read_bytes()
            write(archive, name, contents)
            manifest["files"][name] = {"bytes": len(contents), "sha256": hash_bytes(contents)}
        write(archive, "MANIFEST.json", json.dumps(manifest, indent=2, sort_keys=True) + "\n")


def verify():
    with ZipFile(ARCHIVE) as archive:
        assert archive.testzip() is None
        names = archive.namelist()
        manifest = json.loads(archive.read("MANIFEST.json"))
        assert manifest["lot"] == "08-B"
        assert len(names) == len(set(names))
        assert set(names) == manifest["files"].keys() | {"MANIFEST.json"}
        for name, metadata in manifest["files"].items():
            path = Path(name)
            assert not path.is_absolute() and ".." not in path.parts
            data = archive.read(name)
            assert metadata == {"bytes": len(data), "sha256": hash_bytes(data)}
    print(f"{ARCHIVE.name} entries={len(names)} sha256={hash_bytes(ARCHIVE.read_bytes())}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--verify", action="store_true")
    args = parser.parse_args()
    if not args.verify:
        build()
    verify()
