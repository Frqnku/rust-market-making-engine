"""F1 evidence: the Lot 08-C model under both history rules.

Runs the independent Lot 08-C model on a coordinator trace twice: with the
current rule (attribution before the equal-timestamp check) and with the
pre-R1 rule (equal timestamps checked first, which hid foreign and
unattributed fills). The current rule must match every trace; the old rule
must disagree on the scenarios the fix changed. The old variant is written
to a temporary directory and never replaces the model.

Usage: precedence.py <coordinator trace log>
"""
from pathlib import Path
import re
import subprocess
import sys
import tempfile

HERE = Path(__file__).resolve().parent
MODEL = HERE.parent / "08-c-private-data-reconciliation" / "model.py"

CURRENT = """    for (oid, _), _ in rows:
        owner = acquisition.index.get(oid)
        if owner == "foreign":
            return f"{read} {held('foreign_exposure')}"
        if owner is None:
            return f"{read} {held('history_incomplete')}"
    if len(set(times)) != len(times):
        history = "none"
    else:
"""
OLD = """    if len(set(times)) != len(times):
        history = "none"
    else:
        for (oid, _), _ in rows:
            owner = acquisition.index.get(oid)
            if owner == "foreign":
                return f"{read} {held('foreign_exposure')}"
            if owner is None:
                return f"{read} {held('history_incomplete')}"
"""


def mismatches(model, trace):
    process = subprocess.run([sys.executable, "-B", "-I", str(model), str(trace)], check=False,
                             stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    text = process.stdout.decode(errors="replace")
    traces = re.search(r"traces=(\d+) matched=(\d+)", text)
    found = re.search(r"mismatches=(\d+)", text)
    if not traces or not found:
        raise SystemExit(f"unexpected model output:\n{text}")
    return int(traces.group(1)), int(found.group(1))


def main():
    trace = Path(sys.argv[1])
    source = MODEL.read_text(encoding="utf-8")
    if source.count(CURRENT) != 1:
        raise SystemExit("model rule anchor not found")
    traces, current = mismatches(MODEL, trace)
    with tempfile.TemporaryDirectory(prefix="mm-r1-precedence-") as directory:
        old_model = Path(directory) / "model_pre_r1.py"
        old_model.write_text(source.replace(CURRENT, OLD), encoding="utf-8")
        _, old = mismatches(old_model, trace)
    print(f"r1_precedence traces={traces} current_rule_mismatches={current} pre_r1_rule_mismatches={old}")
    return int(current != 0 or old == 0)


if __name__ == "__main__":
    sys.exit(main())
