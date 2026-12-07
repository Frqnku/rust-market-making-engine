"""Match Cargo.lock against a RustSec advisory-db checkout.

Independent of cargo-audit: it reads the advisory front matter and applies
the `patched` and `unaffected` version requirements with semantic-version
precedence. A crates.io package is vulnerable to an advisory when no
requirement matches its version. Informational advisories (unmaintained,
unsound, notice) are reported as warnings. Withdrawn advisories are skipped.
Requirements it cannot parse fail the scan instead of being ignored.

Usage: py -3 -I scan.py <advisory-db> <Cargo.lock>
Exit status: 0 when no vulnerability matches, 1 otherwise, 2 on a parse error.
"""
from pathlib import Path
import re
import sys
import tomllib

VERSION = re.compile(r"^(\d+)(?:\.(\d+))?(?:\.(\d+))?(?:-([0-9A-Za-z.-]+))?(?:\+[0-9A-Za-z.-]+)?$")
COMPARATOR = re.compile(r"^(>=|<=|>|<|=|\^|~)?\s*(\S+)$")


def parse(text):
    match = VERSION.match(text.strip())
    if not match:
        raise ValueError(f"version {text!r}")
    major, minor, patch, pre = match.groups()
    parts = (int(major), minor is not None, int(minor or 0), patch is not None, int(patch or 0))
    return parts, tuple(pre.split(".")) if pre else ()


def key(version):
    (major, _, minor, _, patch), pre = version
    # A release ranks above every pre-release of the same version.
    identifiers = tuple((0, int(part), "") if part.isdigit() else (1, 0, part) for part in pre)
    return (major, minor, patch, 0 if pre else 1, identifiers)


def bound(major, minor, patch):
    return key(((major, True, minor, True, patch), ()))


def comparator(text):
    match = COMPARATOR.match(text.strip())
    if not match:
        raise ValueError(f"comparator {text!r}")
    operator, raw = match.groups()
    version = parse(raw)
    (major, has_minor, minor, has_patch, patch), _ = version
    low = key(version)
    if operator in (None, "^"):
        if major > 0 or not has_minor:
            high = bound(major + 1, 0, 0)
        elif minor > 0 or not has_patch:
            high = bound(0, minor + 1, 0)
        else:
            high = bound(0, 0, patch + 1)
        return lambda v: low <= v < high
    if operator == "~":
        high = bound(major, minor + 1, 0) if has_minor else bound(major + 1, 0, 0)
        return lambda v: low <= v < high
    if operator == "=":
        if has_patch:
            return lambda v: v == low
        high = bound(major, minor + 1, 0) if has_minor else bound(major + 1, 0, 0)
        return lambda v: low <= v < high
    if operator in ("<", ">="):
        return (lambda v: v < low) if operator == "<" else (lambda v: v >= low)
    if not has_patch:
        # `> 1.2` means above every 1.2.x, `<= 1.2` includes every 1.2.x.
        high = bound(major, minor + 1, 0) if has_minor else bound(major + 1, 0, 0)
        return (lambda v: v >= high) if operator == ">" else (lambda v: v < high)
    return (lambda v: v > low) if operator == ">" else (lambda v: v <= low)


def requirement(text):
    comparators = [comparator(part) for part in text.split(",") if part.strip()]
    return lambda v: all(check(v) for check in comparators)


def front_matter(path):
    text = path.read_text(encoding="utf-8")
    match = re.match(r"\s*```toml\s*\n(.*?)\n```", text, re.S)
    if not match:
        raise ValueError(f"front matter {path}")
    return tomllib.loads(match.group(1))


def main():
    database, lockfile = Path(sys.argv[1]), Path(sys.argv[2])
    packages = [package for package in tomllib.loads(lockfile.read_text(encoding="utf-8"))["package"]
                if package.get("source", "").startswith("registry+")]
    advisories, findings, warnings = 0, [], []
    for path in sorted((database / "crates").rglob("RUSTSEC-*.md")):
        advisories += 1
    try:
        for package in packages:
            folder = database / "crates" / package["name"]
            if not folder.is_dir():
                continue
            version = key(parse(package["version"]))
            for path in sorted(folder.glob("RUSTSEC-*.md")):
                document = front_matter(path)
                advisory = document["advisory"]
                if advisory.get("withdrawn"):
                    continue
                ranges = document.get("versions", {})
                safe = [requirement(text) for text in ranges.get("patched", []) + ranges.get("unaffected", [])]
                if any(check(version) for check in safe):
                    continue
                row = f"{advisory['id']} {package['name']} {package['version']}"
                if advisory.get("informational"):
                    warnings.append(f"{row} informational={advisory['informational']}")
                else:
                    findings.append(row)
    except (ValueError, KeyError, tomllib.TOMLDecodeError) as error:
        print(f"parse error: {error}")
        return 2
    print(f"advisories {advisories} registry_packages {len(packages)}")
    for row in findings:
        print(f"vulnerability {row}")
    for row in warnings:
        print(f"warning {row}")
    print(f"vulnerabilities {len(findings)} warnings {len(warnings)}")
    return 1 if findings else 0


if __name__ == "__main__":
    sys.exit(main())
