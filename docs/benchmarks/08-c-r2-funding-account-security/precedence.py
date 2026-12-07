"""F2 and F3 evidence: the Lot 08-C-R2 model against its pre-R2 rules.

Runs the independent R2 model (model.py, here) on a coordinator trace with
the current rules, then with each earlier rule restored in a temporary copy:

- `default_mode_accepted`: Lot 08-C / 08-C-R1 accepted `default` as standard
  mode by inference (finding F3);
- `funding_not_attributed`: before Lot 08-C-R2 a history settlement entered
  the candidate without attribution to the session's own fills (finding F2);
- `ambiguity_first`: equal fill timestamps omit the history before the
  settlements are attributed, so an unattributable settlement in a tied
  window would no longer hold.

The current rules must match every trace; every earlier rule must disagree
on at least one. The variants never replace the model.

Usage: precedence.py <coordinator trace log>
"""
from pathlib import Path
import re
import subprocess
import sys
import tempfile

HERE = Path(__file__).resolve().parent
MODEL = HERE / "model.py"

VARIANTS = {
    "default_mode_accepted": (
        '    if scenario["mode"] != "disabled":\n',
        '    if scenario["mode"] not in ("default", "disabled"):\n',
    ),
    "funding_not_attributed": (
        "    for time in sorted(funding[1]):\n        szi = funding[1][time][1]\n",
        "    for time in []:\n        szi = funding[1][time][1]\n",
    ),
    "ambiguity_first": (
        "    for time in sorted(funding[1]):\n        szi = funding[1][time][1]\n",
        "    for time in ([] if ambiguous else sorted(funding[1])):\n        szi = funding[1][time][1]\n",
    ),
}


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
    source = MODEL.read_bytes().decode("utf-8")
    traces, current = mismatches(MODEL, trace)
    results = {}
    with tempfile.TemporaryDirectory(prefix="mm-r2-precedence-") as directory:
        for name, (anchor, replacement) in VARIANTS.items():
            if source.count(anchor) != 1:
                raise SystemExit(f"model rule anchor not found: {name}")
            variant = Path(directory) / f"model_{name}.py"
            variant.write_bytes(source.replace(anchor, replacement).encode("utf-8"))
            results[name] = mismatches(variant, trace)[1]
    print(f"r2_precedence traces={traces} current_rule_mismatches={current}")
    for name, count in results.items():
        print(f"r2_precedence variant={name} mismatches={count}")
    return int(current != 0 or any(count == 0 for count in results.values()))


if __name__ == "__main__":
    sys.exit(main())
