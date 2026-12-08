#!/usr/bin/env python3
"""Independent arbitrary-precision oracle for weighted average cost accounting.

Uses only Python integers and fractions (unbounded precision), not the Rust
implementation. It generates boundary vectors with their exact expected
results, or verifies an existing vector file.

  python3 tools/accounting_oracle.py generate crates/domain/tests/fixtures/accounting-vectors.txt
  python3 tools/accounting_oracle.py verify   crates/domain/tests/fixtures/accounting-vectors.txt

Rules (docs/specs/04-order-position-management.md, section 7):
- open/increase: C += p*x; close: allocation floor(C*x/|q|) or C on a full
  close; flip opens the residual at p.
- a stored value (position, entry cost, realized PnL) outside the signed
  128-bit range makes the fill fail: OVERFLOW (nothing after it applies).
- unrealized at m = twice/2: floor(m*|q| - C) long, floor(C - m*|q|) short;
  OVERFLOW when the result is outside the signed 128-bit range.

Line format: name;fills;mark_twice;quantity;entry_cost;realized;unrealized
where fills = B:price:qty,S:price:qty,... and every result is an integer or
OVERFLOW.
"""

import random
import sys
from fractions import Fraction

I128_MIN = -(1 << 127)
I128_MAX = (1 << 127) - 1
U64_MAX = (1 << 64) - 1


def fits(value):
    return I128_MIN <= value <= I128_MAX


def apply(state, side, price, qty):
    q, cost, realized = state
    d = 1 if side == "B" else -1
    if q == 0 or (q > 0) == (d > 0):
        q2, c2, r2 = q + d * qty, cost + price * qty, realized
    else:
        held = abs(q)
        closed = min(qty, held)
        allocated = cost if closed == held else (cost * closed) // held
        pnl = price * closed - allocated if q > 0 else allocated - price * closed
        r2 = realized + pnl
        c2 = cost - allocated
        opened = qty - closed
        if opened:
            q2, c2 = d * opened, price * opened
        else:
            q2 = q + d * closed
    if not (fits(q2) and fits(c2) and fits(r2)):
        return None
    return (q2, c2, r2)


def unrealized(state, twice):
    q, cost, _ = state
    if q == 0:
        return 0
    value = Fraction(twice * abs(q), 2)
    exact = value - cost if q > 0 else cost - value
    result = exact.numerator // exact.denominator  # floor
    return result if fits(result) else None


def evaluate(fills, twice):
    state = (0, 0, 0)
    for side, price, qty in fills:
        state = apply(state, side, price, qty)
        if state is None:
            return ["OVERFLOW"] * 4
    u = unrealized(state, twice)
    return [str(state[0]), str(state[1]), str(state[2]), "OVERFLOW" if u is None else str(u)]


def vectors():
    big = U64_MAX
    half = 1 << 63
    cases = [
        ("open_long", [("B", 100, 3)], 201),
        ("partial_close_truncates", [("B", 3, 2), ("B", 4, 1), ("S", 5, 1)], 10),
        ("flip_long_to_short", [("B", 100, 2), ("S", 120, 5)], 230),
        ("flip_short_to_long", [("S", 120, 3), ("B", 110, 4)], 221),
        ("half_atom_short", [("S", 100, 3)], 201),
        ("realized_proceeds_beyond_i128", [("B", half - 1, big), ("S", big, big)], 2),
        ("unrealized_value_beyond_i128", [("B", half - 1, big)], 2 * (half + 1)),
        ("unrealized_short_min_boundary", [("S", 1, big)], 3),
        ("notional_beyond_i128", [("B", big, big)], 2),
        ("cost_accumulates_beyond_i128", [("B", big // 2, big // 2)] * 3, 2),
        ("wide_allocation", [("B", big // 4, big // 4)] * 3 + [("S", big // 4, big // 2)], big // 2),
        ("unrealized_unrepresentable", [("S", 1, big)], 2 * big),
    ]
    rng = random.Random(0x0410)
    for n in range(60):
        fills = []
        for _ in range(rng.randint(1, 8)):
            scale = rng.choice([10, 1 << 20, 1 << 40, 1 << 62, U64_MAX])
            price = rng.randint(1, scale)
            qty = rng.randint(1, rng.choice([10, 1 << 32, U64_MAX]))
            fills.append((rng.choice("BS"), price, qty))
        twice = rng.randint(2, 2 * U64_MAX)
        cases.append((f"random_{n:02}", fills, twice))
    return cases


def line(name, fills, twice):
    encoded = ",".join(f"{s}:{p}:{q}" for s, p, q in fills)
    return ";".join([name, encoded, str(twice)] + evaluate(fills, twice))


def parse(text):
    name, encoded, twice, *expected = text.split(";")
    fills = []
    for item in encoded.split(","):
        side, price, qty = item.split(":")
        fills.append((side, int(price), int(qty)))
    return name, fills, int(twice), expected


def main(argv):
    if len(argv) != 3 or argv[1] not in ("generate", "verify"):
        print(__doc__)
        return 2
    path = argv[2]
    if argv[1] == "generate":
        with open(path, "w", encoding="utf-8", newline="\n") as out:
            for name, fills, twice in vectors():
                out.write(line(name, fills, twice) + "\n")
        print(f"wrote {len(vectors())} vectors to {path}")
        return 0
    mismatches = 0
    count = 0
    with open(path, encoding="utf-8") as source:
        for text in source:
            text = text.strip()
            if not text:
                continue
            name, fills, twice, expected = parse(text)
            count += 1
            actual = evaluate(fills, twice)
            if actual != expected:
                mismatches += 1
                print(f"MISMATCH {name}: expected {expected}, oracle {actual}")
    print(f"{'EQUAL' if mismatches == 0 else 'NOT EQUAL'}: {count} vectors, {mismatches} mismatches")
    return 0 if mismatches == 0 else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv))
