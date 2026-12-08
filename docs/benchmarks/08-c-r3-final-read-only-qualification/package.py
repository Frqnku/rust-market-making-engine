"""Build the scoped Lot 08-C-R3 audit archive and verify every manifest entry.

The archive holds the final source, documentation, the Lot 08-C, Lot 08-C-R1,
Lot 08-C-R2 and Lot 08-C-R3 evidence trees (including the redacted campaign 1
summary), the inherited scripts they call, the Lot 08-B4
probe sources and the Lot 08-B4 benchmark summaries used as baseline. The
private campaign report, configuration and account address stay outside the
repository and are never archived. Build outputs, dependency
caches, version-control metadata and credential-like files are excluded.

Address policy: every 20-byte hexadecimal address in an archived text file
must be a synthetic fixture (one byte repeated) or a listed well-known test
vector. A real account address would have to be redacted first, so the
build fails on any other address.
Usage: package.py [--verify]
"""
import argparse
from hashlib import sha256
from pathlib import Path, PurePosixPath
import re
from zipfile import ZIP_DEFLATED, ZipFile

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
ARCHIVE = REPO / "lot-08-c-r3-audit.zip"
MANIFEST = "MANIFEST.sha256"
EXCLUDED_PARTS = {"target", "__pycache__", ".git", "node_modules"}
EXCLUDED_SUFFIXES = {".pem", ".key", ".p12", ".pfx", ".keystore"}
EXCLUDED_NAMES = {".env", "credentials.json", "settings.local.json", "id_rsa", "id_ed25519"}
ADDRESS = re.compile(rb"0x[0-9a-fA-F]{40}(?![0-9a-fA-F])")
# Addresses of the secp256k1 private keys 1 and 2: public test vectors used by
# the Lot 08 signing fixtures. They hold no Testnet account of the owner.
TEST_VECTORS = {b"0x7e5f4552091a69125d5dfcb7b8c2659029395bdf", b"0x2b5ad5c4795c026514f8317c7a215e218dccd6cf"}


def allowed(relative):
    parts = set(relative.parts)
    return (not EXCLUDED_PARTS & parts and relative.suffix not in EXCLUDED_SUFFIXES
            and relative.name not in EXCLUDED_NAMES and not relative.name.startswith("."))


def synthetic(address):
    body = address[2:].lower()
    return body == body[:2] * 20


def evidence_files():
    roots = [
        "crates/app", "crates/engine", "crates/domain", "crates/hyperliquid",
        "docs/adr", "docs/specs", "docs/deliveries", "docs/benchmarks/08-c-private-data-reconciliation",
        "docs/benchmarks/08-c-r1-active-account-observation",
        "docs/benchmarks/08-c-r2-funding-account-security",
        "docs/benchmarks/08-c-r3-final-read-only-qualification", "tools",
    ]
    inherited = (
        "07-risk-management", "07-r1-risk-safety", "08-testnet-execution", "08-b-execution-gateway",
        "08-b2-runtime-integration", "08-b3-final-qualification", "08-b4-recovery-emergency-capacity",
    )
    files = [
        REPO / name for name in (
            "Cargo.toml", "Cargo.lock", "rust-toolchain.toml", "ARCHITECTURE.md", "ROADMAP.md",
            "README.md", "AGENTS.md", "CLAUDE.md", "docs/security.md", "docs/08-testnet-runbook.md",
            "docs/benchmarks/06-inventory-management/baseline-sha256.txt",
            "docs/benchmarks/08-b3-final-qualification/probes/b3_probes.rs",
            "docs/benchmarks/08-b4-recovery-emergency-capacity/probes/b4_probes.rs",
            "docs/benchmarks/08-b4-recovery-emergency-capacity/probes/run_probes.py",
            "docs/benchmarks/08-b4-recovery-emergency-capacity/windows-msvc/raw/b3-summary.csv",
            "docs/benchmarks/08-b4-recovery-emergency-capacity/linux-wsl/raw/b3-summary.csv",
        )
    ]
    for root in roots:
        for path in (REPO / root).rglob("*"):
            relative = path.relative_to(REPO)
            if path.is_file() and not path.is_symlink() and allowed(relative):
                files.append(path)
    for name in inherited:
        files.extend((REPO / "docs" / "benchmarks" / name).glob("*.py"))
    return sorted(set(files), key=lambda path: path.relative_to(REPO).as_posix())


def check_addresses(name, data):
    for address in set(ADDRESS.findall(data)):
        if not synthetic(address) and address.lower() not in TEST_VECTORS:
            raise SystemExit(f"unredacted address in {name}")


def verify():
    with ZipFile(ARCHIVE) as archive:
        assert archive.testzip() is None
        expected = {}
        for record in archive.read(MANIFEST).decode("utf-8").splitlines():
            digest, name = record.split("  ", 1)
            path = PurePosixPath(name)
            assert len(digest) == 64 and not path.is_absolute() and ".." not in path.parts
            assert name not in expected and allowed(path), name
            expected[name] = digest
        names = archive.namelist()
        assert len(names) == len(set(names)) == len(expected) + 1
        assert set(names) == set(expected) | {MANIFEST}
        for name, digest in expected.items():
            data = archive.read(name)
            assert sha256(data).hexdigest() == digest, name
            check_addresses(name, data)
            source = REPO / name
            assert source.is_file() and sha256(source.read_bytes()).hexdigest() == digest, f"stale {name}"
    print(f"{len(expected)} paths verified against archive and working tree, no unredacted address, "
          f"archive SHA-256 {sha256(ARCHIVE.read_bytes()).hexdigest()}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--verify", action="store_true")
    args = parser.parse_args()
    if not args.verify:
        with ZipFile(ARCHIVE, "w", compression=ZIP_DEFLATED, compresslevel=8) as archive:
            rows = []
            for path in evidence_files():
                name = path.relative_to(REPO).as_posix()
                data = path.read_bytes()
                check_addresses(name, data)
                archive.writestr(name, data)
                rows.append(f"{sha256(data).hexdigest()}  {name}")
            archive.writestr(MANIFEST, "\n".join(rows) + "\n")
    verify()


if __name__ == "__main__":
    main()
