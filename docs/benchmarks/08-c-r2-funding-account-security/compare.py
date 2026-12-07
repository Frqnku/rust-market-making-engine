"""Compare the Lot 08-C-R2 evidence of two platforms built from the same source.

Writes comparison.txt with every fingerprint row, the mutation outcomes and
the platform-specific environment lines. Exit status 1 means a source,
fingerprint or mutation mismatch. Usage: compare.py [left] [right]
"""
import argparse
from pathlib import Path
import sys

HERE = Path(__file__).resolve().parent


def rows(path):
    return path.read_text(encoding="utf-8").splitlines() if path.exists() else [f"missing {path.name}"]


def keyed(lines):
    result = {}
    for line in lines:
        key = " ".join(line.split()[:2])
        index = 0
        while (key, index) in result:
            index += 1
        result[key, index] = line
    return result


def mutation_outcomes(platform):
    outcomes = {}
    for group in ("mutation-execution", "mutation-r2", "mutation-r1", "mutation-c08", "mutation-risk"):
        for line in rows(HERE / platform / group / "summary.txt"):
            fields = line.split()
            if group != "mutation-risk" and len(fields) >= 3:
                outcomes[f"execution {fields[0]} {fields[1]}"] = fields[2]
            elif len(fields) == 2:
                outcomes[f"risk {fields[0]}"] = fields[1]
            else:
                outcomes[f"{group} {line}"] = "unparsed"
    return outcomes


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("left", nargs="?", default="windows-msvc")
    parser.add_argument("right", nargs="?", default="linux-wsl")
    args = parser.parse_args()
    left = keyed(rows(HERE / args.left / "fingerprints.txt"))
    right = keyed(rows(HERE / args.right / "fingerprints.txt"))
    report, mismatches = [f"# {args.left} vs {args.right}", "", "## Fingerprints"], []
    for key in sorted(left.keys() | right.keys()):
        a, b = left.get(key, "missing"), right.get(key, "missing")
        status = "MATCH" if a == b else "DIFFER"
        report.append(f"{status} {a}" if a == b else f"{status}\n  {args.left}: {a}\n  {args.right}: {b}")
        if a != b:
            mismatches.append(key)
    report += ["", "## Mutations"]
    left_m, right_m = mutation_outcomes(args.left), mutation_outcomes(args.right)
    for name in sorted(left_m.keys() | right_m.keys()):
        a, b = left_m.get(name, "missing"), right_m.get(name, "missing")
        report.append(f"{'MATCH' if a == b == 'DETECTED' else 'CHECK'} {name} {args.left}={a} {args.right}={b}")
        if not a == b == "DETECTED":
            mismatches.append(name)
    report += ["", "## Environment (expected to differ)"]
    for platform in (args.left, args.right):
        report += [f"{platform}: {line}" for line in rows(HERE / platform / "environment.txt")
                   if not line.startswith(("source_tree", "cargo_lock", "rust_toolchain"))]
    report += ["", f"fingerprint rows {len(left)} / {len(right)}, mutation rows {len(left_m)} / {len(right_m)}",
               f"mismatches {len(mismatches)}"]
    report += [f"  {item}" for item in mismatches]
    (HERE / "comparison.txt").write_text("\n".join(report) + "\n", encoding="utf-8")
    print("\n".join(report[-1 - len(mismatches):]))
    return int(bool(mismatches))


if __name__ == "__main__":
    sys.exit(main())
