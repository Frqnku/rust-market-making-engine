"""Package Lot 07-R1 and verify the included SHA-256 manifest."""

from hashlib import sha256
import importlib.util
import json
from pathlib import Path
import sys
from zipfile import ZIP_DEFLATED, ZipFile, ZipInfo

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
SPEC = importlib.util.spec_from_file_location("lot07_package", HERE.parent / "07-risk-management/package.py")
BASE = importlib.util.module_from_spec(SPEC)
sys.dont_write_bytecode = True
SPEC.loader.exec_module(BASE)


def check_campaigns():
    for platform in ("windows-msvc", "linux-wsl"):
        checks = (HERE / "qualification" / platform / "summary.txt").read_text().splitlines()
        mutants = (HERE / "mutation" / platform / "summary.txt").read_text().splitlines()
        if len(checks) != 20 or any(not row.endswith(" 0") for row in checks):
            raise SystemExit(f"incomplete qualification for {platform}")
        if len(mutants) != 35 or any(not row.endswith(" DETECTED") for row in mutants):
            raise SystemExit(f"incomplete mutations for {platform}")
        for stem in ("baseline-risk", "risk"):
            if len(list((HERE / "results" / platform).glob(f"{stem}-*.csv"))) != 5:
                raise SystemExit(f"incomplete {stem} performance evidence for {platform}")
    if b"0 passed; 4 failed" not in (HERE / "baseline-reproduction.log").read_bytes():
        raise SystemExit("missing baseline reproduction")


def main():
    check_campaigns()
    BASE.ROOTS["docs/benchmarks/07-r1-risk-safety"] = BASE.ROOTS["docs/benchmarks/07-risk-management"]
    BASE.FIXED.append("lot-07-audit.zip")
    manifest = {"lot": "07-R1", "scope": "Offline risk and writer-continuity qualification", "files": {}}
    archive = REPO / "lot-07-r1-audit.zip"
    with ZipFile(archive, "w", compression=ZIP_DEFLATED, compresslevel=9) as output:
        for path in BASE.selected():
            name = path.relative_to(REPO).as_posix()
            data = path.read_bytes()
            info = ZipInfo(name, date_time=(2026, 12, 4, 0, 0, 0))
            info.compress_type = ZIP_DEFLATED
            output.writestr(info, data, compresslevel=9)
            manifest["files"][name] = {"size": len(data), "sha256": sha256(data).hexdigest()}
        output.writestr("MANIFEST.json", json.dumps(manifest, indent=2, sort_keys=True) + "\n")
    with ZipFile(archive) as output:
        assert output.testzip() is None
        assert set(output.namelist()) == set(manifest["files"]) | {"MANIFEST.json"}
        for name, metadata in manifest["files"].items():
            data = output.read(name)
            assert len(data) == metadata["size"] and sha256(data).hexdigest() == metadata["sha256"]
    print(f"{archive.name} verified entries={len(manifest['files']) + 1} sha256={sha256(archive.read_bytes()).hexdigest()}")


if __name__ == "__main__":
    main()
