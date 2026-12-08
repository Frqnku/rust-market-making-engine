#!/usr/bin/env python3
"""Independent Lot 06 vectors. Uses only Python's standard library."""
import argparse
from decimal import Decimal, ROUND_CEILING, localcontext
from fractions import Fraction
from itertools import product
from pathlib import Path
from random import Random

PPM = 10**6
MIN = -(2**127)
MAX = 2**127 - 1
ENTRY, EXIT, CRITICAL, RELEASE = 400_000, 300_000, 800_000, 650_000


def floor(value):
    return value.numerator // value.denominator


def utilization(position, target, boundary, direction):
    distance = max(0, direction * (position - target))
    width = abs(boundary - target)
    return distance, width


def band_pressure(distance, width, band, weight):
    if not distance:
        return 0
    if distance >= width:
        return PPM
    x = Fraction(max(0, distance - band), width - band)
    # Ppm quantization before the model. The polynomial itself is exact.
    x = Fraction(floor(x * PPM), PPM)
    return floor(((1 - weight) * x + weight * x**2) * PPM)


def regime(previous, distance, width, band):
    if distance > width:
        return 3
    ratio = Fraction(distance, width) * PPM if width else 0
    if ratio >= (RELEASE if previous >= 2 else CRITICAL):
        return 2
    if distance > band and ratio >= (EXIT if previous >= 1 else ENTRY):
        return 1
    return 0


def inventory(row):
    q, buys, sells, target, low, high, upper_band, lower_band, curvature, shift = row
    ends = (q + buys, q - sells)
    if min(ends) < MIN or max(ends) > MAX:
        return ("I", *row, "overflow")
    boundaries = (high, low)
    directions = (1, -1)
    bands = (upper_band, lower_band)
    caps = tuple(max(0, d * (bound - end)) for d, bound, end in zip(directions, boundaries, ends))
    util = tuple(utilization(end, target, bound, d) for end, bound, d in zip(ends, boundaries, directions))
    regimes = tuple(regime(0, distance, width, band) for (distance, width), band in zip(util, bands))
    pressure = tuple(band_pressure(distance, width, band, Fraction(curvature, PPM))
                     for (distance, width), band in zip(util, bands))
    skew = Fraction(shift * (pressure[0] - pressure[1]), PPM)
    reducing = -1 if q > target else 1 if q < target else 0
    stop = target
    if min(q, target) < 0 < max(q, target):
        stop = 0

    def size(i):
        d = directions[i]
        opposite = 1 - i
        if regimes[i] == 3:
            return 0
        capacity = caps[i]
        if regimes[opposite] == 3 and not (d == reducing and d * q < 0):
            return 0
        if d == reducing and pressure[opposite]:
            capacity = min(capacity, max(0, (stop - ends[i]) * d))
        factor = 1 - Fraction(pressure[i] * 800_000, PPM**2)
        if d == reducing:
            factor += Fraction(pressure[opposite] * 500_000, PPM**2)
        factor = Fraction(floor(factor * PPM), PPM)
        amount = min(floor(2_000 * factor), capacity, 4_000)
        return 10 * (amount // 10)

    return ("I", *row, *ends, *caps, *util[0], *util[1], *regimes, *pressure,
            floor(skew), -floor(-skew), size(0), size(1))


def economic_row(gamma, kappa, quantity, variance, fair, tau):
    with localcontext() as ctx:
        ctx.prec = 100
        g, k, v = map(Decimal, (gamma, kappa, variance))
        q = Decimal(quantity) / PPM
        price = Decimal(fair) / PPM
        arrival = (1 + g * q / k).ln() / (g * q) * PPM
        half = v * price**2 * tau * g * q * (PPM // 2) + arrival
    return ("S", gamma, kappa, quantity, variance, fair, tau, f"{arrival:.27g}", f"{half:.27g}",
            half.to_integral_value(rounding=ROUND_CEILING))


def grid_row(quantity, variance, fair, decimals, float_ceil):
    row = economic_row("1e-14", "2", quantity, variance, fair, 17)
    exact_ceil = int(row[-1])
    tick = 10 ** (6 - decimals)

    def passive_prices(half):
        return (fair - half) // tick * tick, -(-(fair + half) // tick) * tick

    return ("G", *row[1:], decimals, float_ceil,
            *passive_prices(exact_ceil), *passive_prices(float_ceil))


def analytics_rows():
    times = (2, 4, 9, 20, 23, 24, 32, 99)
    positions = (0, 7_000, 8_100, -4_510, -8_500, -6_000, -10, 0)
    peak = area = outside = critical = turnover = add = reduce = age = 0
    past = 0
    fills = 0
    old_regime = [0, 0]
    for i, (now, q) in enumerate(zip(times, positions)):
        if i:
            dt = now - times[i - 1]
            area += abs(past) * dt
            outside += dt * (abs(past) > 100)
            critical += dt * (max(old_regime) >= 2)
            fills += q != past
            turnover += abs(q - past)
            same = (q > 0 and past > 0) or (q < 0 and past < 0)
            age = age + dt if same else 0
            shared = min(abs(past), abs(q)) if same else 0
            add += abs(q) - shared
            reduce += abs(past) - shared
        peak = max(peak, abs(q))
        old_regime = [regime(p, max(0, d * q), 10_000, 100)
                      for p, d in zip(old_regime, (1, -1))]
        past = q
        yield ("A", now, q, fills, peak, area, outside, critical, turnover, add, reduce, age)


def vectors():
    yield "# Lot 06 oracle v2. I inventory, R transition, S size-dependent pricing, G price grid, A analytics."
    rng = Random(606)
    rows = []
    for q, w in product((-10_001, -10_000, -101, -100, -99, 0, 99, 100, 101, 9_999, 10_000, 10_001),
                        (0, PPM // 2, PPM)):
        rows.append((q, 0, 0, 0, -10_000, 10_000, 100, 100, w, 2_000_003))
    rows.extend([
        (MIN, MAX - MIN, 0, MIN, MIN, MAX, 0, 0, PPM, 2**64 - 1),
        (MAX, 0, MAX - MIN, MAX, MIN, MAX, 0, 0, PPM, 2**64 - 1),
        (MAX, 1, 0, 0, MIN, MAX, 0, 0, PPM, 1),
        (MIN, 0, 1, 0, MIN, MAX, 0, 0, PPM, 1),
        (7, 0, 0, 7, 7, 7, 0, 0, PPM, 3),
        (7, 1, 1, 7, 7, 7, 0, 0, PPM, 3),
        (3, 0, 0, 0, -3, 3, 3, 3, PPM, 7),
    ])
    for _ in range(120):
        target = rng.randint(-10_000, 10_000)
        low, high = target - rng.randrange(1, 30_000), target + rng.randrange(1, 30_000)
        rows.append((rng.randint(low - 1_000, high + 1_000), rng.randrange(3000), rng.randrange(3000),
                     target, low, high, min(high - target, 100), min(target - low, 100),
                     rng.choice([0, PPM, rng.randint(1, PPM)]), rng.randrange(20_000_000)))
    for row in rows:
        yield inventory(row)
    for previous, threshold, delta in product(range(4), (0, EXIT, ENTRY, RELEASE, CRITICAL, PPM), (-1, 0, 1)):
        distance = threshold + delta
        if distance >= 0:
            yield ("R", previous, distance, PPM, 50, regime(previous, distance, PPM, 50))
    for distance in (0, 1):
        yield ("R", 0, distance, 0, 0, regime(0, distance, 0, 0))
    for gamma, kappa, quantity in product(("1e-14", "0.01", "80.0"), ("0.1", "2.0", "8000"), (10, 1_000, 47_530, 1_000_000)):
        yield economic_row(gamma, kappa, quantity, "0.00000000001", 100_001_000_000, 17)
    for gamma, kappa, quantity in [("1e-9", "2", 10), ("1e-9", "0.5", 123_450),
                                     ("0.01", "1.0000000000000002", 10),
                                     ("0.01", "0.9999999999999998", 10)]:
        yield economic_row(gamma, kappa, quantity, "0", 100_000_000, 0)
    for quantity in (10, 1_000):
        # At this center, the BTC price rule admits only integer prices.
        # A regular 0.1 grid puts the model quote exactly on a tick.
        for decimals in (0, 1, 6):
            yield grid_row(quantity, "1e-11", 100_001_000_000, decimals, 500_000)
        # Move the exact width across the integer from either side. The
        # second center places one raw side on a coarser tick boundary.
        yield grid_row(quantity, "1e-13", 100_001_000_000, 1, 500_000)
        yield grid_row(quantity, "1e-8", 100_001_050_000, 1, 500_001)
    yield from analytics_rows()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=["generate", "verify"])
    parser.add_argument("path", type=Path)
    args = parser.parse_args()
    source = "".join((row if isinstance(row, str) else " ".join(map(str, row))) + "\n"
                     for row in vectors())
    if args.command == "generate":
        args.path.write_bytes(source.encode("ascii"))
    elif args.path.read_text(encoding="ascii") != source:
        raise SystemExit("inventory vector mismatch")
    print(f"{len(source.splitlines()) - 1} independent inventory vectors")


if __name__ == "__main__":
    main()
