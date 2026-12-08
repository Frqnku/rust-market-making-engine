#!/usr/bin/env python3
"""Independent oracle for the Lot 05 pricing vectors.

Recomputes every vector of crates/engine/tests/fixtures/pricing-vectors.txt
with Python's exact rationals (fractions.Fraction) and 50-digit decimal
arithmetic (decimal, with its own exp and ln), sharing no code with the Rust
implementation, and compares:

  exp, ln1p   deterministic kernel against the exact value: error in units in
              the last place of the correctly rounded result (tolerance 4 ulp,
              the documented bound);
  micro       exact microprice (whole, numerator, denominator): equal;
  relceil     ceil(fair x ppm / 10^6), exact: equal;
  norm        directional price normalization against a string-based
              definition of validity (significant figures, decimals, integer
              exception) and a candidate search: equal;
  fixed       fixed spread with bounded inventory skew, exact: equal;
  vol         EWMA variance rate: relative error below 1e-12 (rounding of
              about 40 recursive updates, each a few ulp);
  as          Avellaneda-Stoikov shift and half-spread: relative error below
              1e-12; the integer roundings (floor/ceil of the shift, ceil of
              the half-spread) equal unless the exact value lies within 1e-9
              of an integer (reported as near-boundary, never silently).

Usage: python3 tools/pricing_oracle.py verify <vectors>
"""

import struct
import sys
from decimal import Decimal, getcontext, ROUND_CEILING, ROUND_FLOOR
from fractions import Fraction
import math

getcontext().prec = 50
ATOMS = 10**6


def f64(hex_bits):
    return struct.unpack(">d", bytes.fromhex(hex_bits))[0]


def ulp_error(value, exact):
    """|value - exact| in ulps of the double nearest to exact."""
    if exact == 0:
        return 0 if value == 0 else math.inf
    nearest = float(exact)
    if math.isinf(nearest):
        return 0 if math.isinf(value) else math.inf
    ulp = math.ulp(nearest)
    return abs(Decimal(value) - exact) / Decimal(ulp)


def dexp(x):
    return Decimal(x).exp()


def dln1p(x):
    return (Decimal(1) + Decimal(x)).ln()


def ceil_fraction(f):
    return -((-f.numerator) // f.denominator)


def floor_fraction(f):
    return f.numerator // f.denominator


# Normalization: an independent definition of validity.
def valid(atoms, decimals, sig, exempt):
    if atoms <= 0:
        return False
    if atoms % 10 ** (6 - decimals) != 0:
        return False
    if exempt and atoms % ATOMS == 0:
        return True
    digits = str(atoms).rstrip("0")
    return len(digits) <= sig


def normalize(atoms, decimals, sig, exempt, direction):
    """The nearest valid price in `direction`: the best valid candidate among
    floors (ceilings) to every power of ten (see the delivery report for the
    proof that the extreme valid price is one of them)."""
    best = None
    for e in range(0, 21):
        step = 10**e
        if direction == "down":
            c = atoms - atoms % step
            if c > 0 and valid(c, decimals, sig, exempt) and (best is None or c > best):
                best = c
        else:
            c = -(-atoms // step) * step
            if c < 2**64 and valid(c, decimals, sig, exempt) and (best is None or c < best):
                best = c
    return best


def check_fixed(parts):
    bid, ask = int(parts[1]), int(parts[2])
    half, sens, max_shift, target, position = parts[3], int(parts[4]), int(parts[5]), int(parts[6]), int(parts[7])
    fair = Fraction(bid + ask, 2)
    if half[0] == "a":
        h = int(half[1:])
    else:
        h = ceil_fraction(fair * int(half[1:]) / ATOMS)
    deviation = position - target
    shift = Fraction(sens * deviation, ATOMS)
    if abs(shift) >= max_shift:
        shift = Fraction(max_shift if deviation > 0 else -max_shift)
    raw_bid = floor_fraction(fair) - ceil_fraction(shift) - h
    raw_ask = ceil_fraction(fair) - floor_fraction(shift) + h
    return (raw_bid, raw_ask) == (int(parts[8]), int(parts[9]))


def check_vol(parts):
    half_life = Decimal(int(parts[1])) / Decimal(10**9)
    points = [tuple(map(int, p.split(":"))) for p in parts[2].split(",")]
    tau = half_life / Decimal(2).ln()
    s = t = Decimal(0)
    for (t0, p0), (t1, p1) in zip(points, points[1:]):
        dt = Decimal(t1 - t0) / Decimal(10**9)
        decay = (-dt / tau).exp()
        r = (Decimal(p1) / Decimal(p0)).ln()
        s = decay * s + r * r
        t = decay * t + dt
    exact = s / t
    found = Decimal(f64(parts[3]))
    return abs(found - exact) / exact if exact else abs(found)


def check_as(parts):
    gamma, kappa, variance = (Decimal(f64(p)) for p in parts[1:4])
    tau, fair, deviation, size = Decimal(int(parts[4])), int(parts[5]), int(parts[6]), int(parts[7])
    shift_found, half_found = f64(parts[8]), f64(parts[9])
    floor_found, ceil_found, half_ceil_found = int(parts[10]), int(parts[11]), int(parts[12])
    s = Decimal(fair) / ATOMS
    sigma2 = variance * s * s
    risk = gamma * sigma2 * tau
    q = Decimal(size) / ATOMS
    shift = Decimal(deviation) * risk
    x = gamma * q / kappa
    half = risk * q / 2 * ATOMS + (Decimal(1) + x).ln() / (gamma * q) * ATOMS
    errors = []
    for found, exact in ((shift_found, shift), (half_found, half)):
        errors.append(abs(Decimal(found) - exact) / abs(exact) if exact else abs(Decimal(found)))
    near = []
    for found_int, exact, rounding in (
        (floor_found, shift, ROUND_FLOOR),
        (ceil_found, shift, ROUND_CEILING),
        (half_ceil_found, half, ROUND_CEILING),
    ):
        expected = int(exact.to_integral_value(rounding=rounding))
        if found_int != expected:
            distance = abs(exact - exact.to_integral_value())
            near.append((found_int, expected, distance))
    return max(errors), near


def verify(path):
    counts, failures = {}, []
    worst = {"exp": Decimal(0), "ln1p": Decimal(0), "vol": Decimal(0), "as": Decimal(0)}
    near_boundary = 0
    with open(path, encoding="utf-8") as handle:
        for number, line in enumerate(handle, 1):
            line = line.strip()
            if not line or line.startswith("#"):
                continue
            parts = line.split()
            kind = parts[0]
            counts[kind] = counts.get(kind, 0) + 1
            ok = True
            if kind in ("exp", "ln1p"):
                x, y = f64(parts[1]), f64(parts[2])
                exact = dexp(x) if kind == "exp" else dln1p(x)
                if kind == "exp" and float(exact) == 0.0:
                    ok = y == 0.0 or y == 5e-324
                else:
                    error = ulp_error(y, exact)
                    worst[kind] = max(worst[kind], error)
                    ok = error <= 4
            elif kind == "micro":
                bid, ask, bq, aq, whole, num, den = map(int, parts[1:])
                exact = Fraction(ask * bq + bid * aq, bq + aq)
                ok = Fraction(whole) + Fraction(num, den) == exact and 0 <= num < den
            elif kind == "relceil":
                whole, num, den, ppm, out = map(int, parts[1:])
                fair = Fraction(whole) + Fraction(num, den)
                ok = ceil_fraction(fair * ppm / ATOMS) == out
            elif kind == "norm":
                decimals, sig, exempt, atoms = (int(p) for p in parts[1:5])
                expected = normalize(atoms, decimals, sig, exempt == 1, parts[5])
                ok = (str(expected) if expected is not None else "none") == parts[6]
            elif kind == "fixed":
                ok = check_fixed(parts)
            elif kind == "vol":
                error = check_vol(parts)
                worst["vol"] = max(worst["vol"], error)
                ok = error < Decimal("1e-12")
            elif kind == "as":
                error, near = check_as(parts)
                worst["as"] = max(worst["as"], error)
                ok = error < Decimal("1e-12")
                for found_int, expected, distance in near:
                    if distance < Decimal("1e-9"):
                        near_boundary += 1
                    else:
                        ok = False
            else:
                ok = False
            if not ok:
                failures.append((number, line[:160]))
    total = sum(counts.values())
    print("vectors: " + ", ".join(f"{k} {v}" for k, v in sorted(counts.items())))
    print(
        f"worst: exp {float(worst['exp']):.3f} ulp, ln1p {float(worst['ln1p']):.3f} ulp, "
        f"vol {float(worst['vol']):.2e} relative, as {float(worst['as']):.2e} relative; "
        f"near-boundary roundings {near_boundary}"
    )
    for number, line in failures[:20]:
        print(f"MISMATCH line {number}: {line}")
    if failures:
        print(f"NOT EQUAL: {total} vectors, {len(failures)} mismatches")
        return 1
    print(f"EQUAL: {total} vectors, 0 mismatches")
    return 0


if __name__ == "__main__":
    if len(sys.argv) != 3 or sys.argv[1] != "verify":
        print(__doc__)
        sys.exit(2)
    sys.exit(verify(sys.argv[2]))
