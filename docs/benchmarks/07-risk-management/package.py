"""Build the Lot 07 source and qualification archive with a SHA-256 manifest."""

from hashlib import sha256
import json
from pathlib import Path
from zipfile import ZIP_DEFLATED, ZipFile, ZipInfo

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
FIXED = [
    "README.md", "AGENTS.md", "CLAUDE.md", "ARCHITECTURE.md", "ROADMAP.md",
    "Cargo.toml", "Cargo.lock", "rust-toolchain.toml", ".gitattributes", ".gitignore",
    "docs/security.md", "docs/performance.md", "docs/testing.md", "docs/glossary.md",
    "docs/benchmarks/06-inventory-management/run.py",
    "docs/benchmarks/06-inventory-management/baseline-sha256.txt",
    "docs/benchmarks/06-inventory-management/README.md",
    "docs/benchmarks/06-inventory-management/mutate.py",
    "docs/benchmarks/06-inventory-management/qualify.sh",
]
TOOLS = ["risk_oracle", "inventory_oracle", "pricing_oracle", "accounting_oracle",
         "capture_crosscheck", "book_crosscheck"]
ROOTS = {
    "crates": {".rs", ".toml", ".txt", ".json", ".mmcap"},
    "docs/specs": {".md"},
    "docs/adr": {".md"},
    "docs/deliveries": {".md"},
    "docs/benchmarks/07-risk-management": {".py", ".md", ".txt", ".csv", ".log", ".out"},
}


def selected():
    names = {REPO / path for path in FIXED}
    names.update(REPO / f"tools/{name}.py" for name in TOOLS)
    for root, suffixes in ROOTS.items():
        names.update(path for path in (REPO / root).rglob("*")
                     if path.is_file() and not path.is_symlink() and path.suffix in suffixes)
    return sorted(names)


def main():
    for platform in ("windows-msvc", "linux-wsl"):
        checks = (HERE / "qualification" / platform / "summary.txt").read_text().splitlines()
        mutations = (HERE / "mutation" / platform / "summary.txt").read_text().splitlines()
        if len(checks) != 20 or any(not row.endswith(" 0") for row in checks):
            raise SystemExit(f"incomplete qualification for {platform}")
        if len(mutations) != 24 or any(not row.endswith(" DETECTED") for row in mutations):
            raise SystemExit(f"incomplete mutation campaign for {platform}")
        if len(list((HERE / "results" / platform).glob("risk-*.csv"))) != 5:
            raise SystemExit(f"incomplete release benchmark campaign for {platform}")
    archive = REPO / "lot-07-audit.zip"
    packed = {}
    manifest = {"lot": "07", "scope": "Offline risk qualification", "files": {}}
    for path in selected():
        relative = path.relative_to(REPO).as_posix()
        data = path.read_bytes()
        manifest["files"][relative] = {"bytes": len(data), "sha256": sha256(data).hexdigest()}
        packed[relative] = data
    packed["MANIFEST.json"] = (json.dumps(manifest, indent=2, sort_keys=True) + "\n").encode()
    with ZipFile(archive, "w", compression=ZIP_DEFLATED, compresslevel=9) as output:
        for name, data in sorted(packed.items()):
            info = ZipInfo(name, date_time=(2026, 12, 4, 0, 0, 0))
            info.compress_type = ZIP_DEFLATED
            output.writestr(info, data, compresslevel=9)
    with ZipFile(archive) as output:
        assert output.testzip() is None
        assert set(output.namelist()) == set(packed)
        for name, entry in manifest["files"].items():
            data = output.read(name)
            assert len(data) == entry["bytes"] and sha256(data).hexdigest() == entry["sha256"]
    print(f"{archive.name} verified entries={len(packed)} sha256={sha256(archive.read_bytes()).hexdigest()}")


if __name__ == "__main__":
    main()
