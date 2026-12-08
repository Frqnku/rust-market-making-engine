#!/usr/bin/env python3
"""Cross-checks order book indicators logged by mm-app against the capture.

Usage: python3 tools/book_crosscheck.py <export.jsonl> <run.log>

<export.jsonl> is the `--export-capture` rendering of the run's capture.
<run.log> is the run's stderr: the `book applied` lines (log level debug)
and the periodic `book` status lines. For every logged book, the snapshot
with the same generation and sequence is found in the export and best bid,
best ask, spread, midpoint, depths, cumulative quantities and the exact
imbalance are recomputed here with Python integers and fractions, without
any code of the engine. Exit status 0 when every value is equal.
Standard library only.
"""

import json
import re
import sys
from fractions import Fraction

ANSI = re.compile(r"\x1b\[[0-9;]*m")
FIELD = re.compile(r"(\w+)=(\S+)")
SCALE = 10**6


def decimal(text):
    """An exact decimal string as a fraction; '-' stays None."""
    return None if text == "-" else Fraction(text)


def atoms(fraction):
    return fraction * SCALE


def expected(snapshot, levels):
    bids, asks = snapshot["bids"], snapshot["asks"]
    price = lambda level: Fraction(int(level["price_atoms"]), SCALE)
    qty = lambda side: sum(int(level["quantity_atoms"]) for level in side[:levels])
    best_bid = price(bids[0]) if bids else None
    best_ask = price(asks[0]) if asks else None
    two_sided = best_bid is not None and best_ask is not None
    bid_qty, ask_qty = qty(bids), qty(asks)
    total = bid_qty + ask_qty
    return {
        "bids": len(bids),
        "asks": len(asks),
        "best_bid": best_bid,
        "best_ask": best_ask,
        "spread": best_ask - best_bid if two_sided else None,
        "mid": (best_bid + best_ask) / 2 if two_sided else None,
        "bid_qty": Fraction(bid_qty, SCALE),
        "ask_qty": Fraction(ask_qty, SCALE),
        "imbalance_exact": f"{bid_qty - ask_qty}/{total}" if total else "no_liquidity",
    }


def logged(fields):
    return {
        "bids": int(fields["bids"]),
        "asks": int(fields["asks"]),
        "best_bid": decimal(fields["best_bid"]),
        "best_ask": decimal(fields["best_ask"]),
        "spread": decimal(fields["spread"]),
        "mid": decimal(fields["mid"]),
        "bid_qty": decimal(fields["bid_qty"]),
        "ask_qty": decimal(fields["ask_qty"]),
        "imbalance_exact": fields["imbalance_exact"],
    }


def main(export_path, log_path):
    snapshots = {}
    with open(export_path, encoding="utf-8") as export:
        for line in export:
            record = json.loads(line)
            if record.get("kind") == "snapshot":
                key = (int(record["generation"]), int(record["sequence"]))
                snapshots[key] = record
    checked, missing, mismatches, values = 0, 0, [], 0
    keys = set()
    # Snapshot age must never decrease while the same snapshot is reported.
    last_age, age_regressions, max_age = {}, [], 0
    with open(log_path, encoding="utf-8", errors="replace") as log:
        for raw in log:
            line = ANSI.sub("", raw)
            if "book applied" not in line and not re.search(r"\bbook=instrument=", line):
                continue
            fields = dict(FIELD.findall(line))
            if "generation" not in fields or "imbalance_exact" not in fields:
                continue
            key = (int(fields["generation"]), int(fields["sequence"]))
            snapshot = snapshots.get(key)
            if snapshot is None:
                missing += 1
                continue
            age = fields.get("age_ms")
            if age is not None and age.isdigit():
                age = int(age)
                max_age = max(max_age, age)
                if age < last_age.get(key, 0):
                    age_regressions.append((key, last_age[key], age))
                last_age[key] = age
            want = expected(snapshot, int(fields["imbalance_levels"]))
            got = logged(fields)
            for name, value in want.items():
                values += 1
                if got[name] != value:
                    mismatches.append((key, name, got[name], value))
            checked += 1
            keys.add(key)
    print(
        f"{checked} logged books ({len(keys)} distinct snapshots), {values} values, "
        f"{len(snapshots)} snapshots in the export, {missing} logged books not in the export"
    )
    print(f"snapshot age: monotonic per snapshot, {len(age_regressions)} regressions, maximum {max_age} ms")
    for key, earlier, later in age_regressions[:20]:
        print(f"AGE REGRESSION generation {key[0]} sequence {key[1]}: {earlier} ms then {later} ms")
    for key, name, got, want in mismatches[:20]:
        print(f"MISMATCH generation {key[0]} sequence {key[1]} {name}: logged {got}, expected {want}")
    if mismatches or age_regressions or checked == 0 or missing:
        print("NOT EQUAL")
        return 1
    print("EQUAL")
    return 0


if __name__ == "__main__":
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    sys.exit(main(sys.argv[1], sys.argv[2]))
