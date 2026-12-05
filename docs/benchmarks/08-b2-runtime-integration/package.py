"""Build the scoped Lot 08-B2 audit archive and verify every manifest entry."""
import argparse
from hashlib import sha256
from pathlib import Path, PurePosixPath
from zipfile import ZIP_DEFLATED, ZipFile

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
MANIFEST = "MANIFEST.sha256"


def evidence_files():
    roots = [
        "crates/app", "crates/engine", "crates/domain", "crates/hyperliquid",
        "docs/adr", "docs/specs", "docs/deliveries", "docs/benchmarks/08-b2-runtime-integration",
        "tools",
    ]
    baseline = (
        "07-risk-management", "07-r1-risk-safety", "08-testnet-execution", "08-b-execution-gateway",
    )
    files = [
        REPO / name for name in (
            "Cargo.toml", "Cargo.lock", "rust-toolchain.toml", "ARCHITECTURE.md", "ROADMAP.md",
            "README.md", "AGENTS.md", "docs/security.md", "docs/08-testnet-runbook.md",
            "docs/benchmarks/06-inventory-management/baseline-sha256.txt",
            "docs/benchmarks/08-b-execution-gateway/rustsec.log",
        )
    ]
    for root in roots:
        for path in (REPO / root).rglob("*"):
            relative = path.relative_to(REPO)
            if path.is_file() and not path.is_symlink() and "target" not in relative.parts:
                if "__pycache__" not in relative.parts and not path.name.startswith("."):
                    files.append(path)
    for name in baseline:
        files.extend((REPO / "docs" / "benchmarks" / name).glob("*.py"))
    return sorted(set(files), key=lambda path: path.relative_to(REPO).as_posix())


def verify(archive_path):
    with ZipFile(archive_path) as archive:
        assert archive.testzip() is None
        expected = {}
        for record in archive.read(MANIFEST).decode("utf-8").splitlines():
            digest, name = record.split("  ", 1)
            path = PurePosixPath(name)
            assert len(digest) == 64 and not path.is_absolute() and ".." not in path.parts
            assert name not in expected and not {"target", "__pycache__", ".git"}.intersection(path.parts)
            expected[name] = digest
        names = archive.namelist()
        assert len(names) == len(set(names)) == len(expected) + 1
        assert set(names) == set(expected) | {MANIFEST}
        for name, digest in expected.items():
            assert sha256(archive.read(name)).hexdigest() == digest, name
    print(f"{len(expected)} paths verified, archive SHA-256 {sha256(archive_path.read_bytes()).hexdigest()}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--verify", action="store_true")
    args = parser.parse_args()
    archive_path = REPO / "lot-08-b2-audit.zip"
    if not args.verify:
        with ZipFile(archive_path, "w", compression=ZIP_DEFLATED, compresslevel=8) as archive:
            rows = []
            for path in evidence_files():
                name = path.relative_to(REPO).as_posix()
                data = path.read_bytes()
                archive.writestr(name, data)
                rows.append(f"{sha256(data).hexdigest()}  {name}")
            archive.writestr(MANIFEST, "\n".join(rows) + "\n")
    verify(archive_path)


if __name__ == "__main__":
    main()
