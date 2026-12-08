"""Generate or verify exact, deterministic Lot 07 vectors.

Exposure is a scan of independent order reservations. Fractions express
relative prices and token refill, with no machine-size intermediate bounds.
"""

import argparse
from fractions import Fraction
from hashlib import sha256
from pathlib import Path
import random

U64 = (1 << 64) - 1
LOW = -(1 << 127)
HIGH = (1 << 127) - 1
MASK = (1 << 128) - 1


def wide(number):
    return f"{number >> 128},{number & MASK}"


def exposure(position, orders, mark):
    buy = [item for item in orders if item[0] == "buy"]
    sell = [item for item in orders if item[0] == "sell"]
    bids = sum(qty for _, _, qty in buy)
    asks = sum(qty for _, _, qty in sell)
    buy_money = sum(price * qty for _, price, qty in buy)
    sell_money = sum(price * qty for _, price, qty in sell)
    endpoints = [position + bids, position - asks]
    result = ["overflow"]
    if all(LOW <= endpoint <= HIGH for endpoint in endpoints):
        result = [*endpoints, *(wide(abs(q) * mark) for q in [position, *endpoints]),
                  wide(buy_money + sell_money)]
    return ["X", position, bids, asks, mark, wide(buy_money), wide(sell_money), *result]


def deviation(bid, ask, price, ppm):
    center = Fraction(bid + ask, 2)
    accept = abs(Fraction(price) / center - 1) <= Fraction(ppm, 1_000_000)
    return ["D", bid, ask, price, ppm, int(accept)]


def loss(realized, marked, base_realized, base_marked, peak):
    current = [realized - base_realized, marked - base_marked]
    result = ["overflow"]
    if all(LOW <= value <= HIGH for value in current):
        # The highest point in the segment includes both the old and new marks.
        high = max(peak, current[1])
        result = [*current, high, high - current[1]]
    return ["L", realized, marked, base_realized, base_marked, peak, *result]


def rate(burst, interval, times):
    reservoir = Fraction(burst)
    watermark = 0
    fields = []
    for now in times:
        if now < watermark:
            fields.append(f"{now}:old")
            continue
        at_now = min(burst, reservoir + Fraction(now - watermark, interval))
        if at_now < 1:
            fields.append(f"{now}:limited")
            continue
        reservoir = at_now - 1
        watermark = now
        fields.append(f"{now}:{int(reservoir)}")
    return ["R", burst, interval, *fields]


def amend(old_price, old_qty, new_price, new_qty, applied):
    # A fill can come from either version before the replacement is observed.
    # Bound value over the Cartesian product of credible price/quantity limits.
    leaves = [total - applied for total in (old_qty, new_qty)]
    monetary_bound = max(price * qty for price in (old_price, new_price) for qty in leaves)
    return ["M", old_price, old_qty, new_price, new_qty, applied, max(leaves), monetary_bound]


def permit(issued, lifetime, now):
    deadline = issued + lifetime
    result = "overflow" if deadline > U64 else "valid" if now < deadline else "expired"
    return ["T", issued, lifetime, now, result]


def admission(long, short, size, order, outstanding, count, tokens, attempts, buy, sell):
    admitted = []
    answers = []
    for side, price, qty, room in [("buy", 990, buy, long), ("sell", 1010, sell, short)]:
        candidate = admitted + [(side, price, qty)]
        quantities = sum(q for s, _, q in candidate if s == side)
        money = sum(p * q for _, p, q in candidate)
        decision = next((name for allowed, name in [
            (qty <= size, "OrderQuantity"),
            (price * qty <= order, "OrderNotional"),
            (quantities <= room, "Position"),
            (money <= outstanding, "OutstandingNotional"),
            (len(candidate) <= count, "OrderCount"),
            (len(candidate) <= tokens, "RateLimited"),
            (len(candidate) <= attempts, "JournalFull"),
        ] if not allowed), "accepted")
        answers.append(decision)
        if decision == "accepted":
            admitted = candidate
    return ["A", long, short, size, order, outstanding, count, tokens, attempts, buy, sell, *answers]


def vectors():
    yield ["# Lot 07 exact reference vectors v1"]
    for row in [
        exposure(HIGH, [("buy", 1, 1)], 1),
        exposure(LOW, [("sell", 1, 1)], 1),
        exposure(LOW, [("buy", U64, U64)] * 4, U64),
        exposure(0, [("buy", U64, U64), ("sell", U64, U64)], U64),
        deviation(990, 1010, 975, 25000),
        deviation(990, 1010, 974, 25000),
        deviation(999, 1000, 999, 500),
        deviation(999, 1000, 999, 501),
        deviation(U64 - 1, U64, U64, 1),
        loss(LOW, LOW, 0, 0, HIGH),
        loss(HIGH, HIGH, -1, 0, 0),
        loss(10, -25, 2, 2, 1),
        rate(1, 10, [5, 5, 14, 15, 14, 24, 25, U64, U64]),
        rate(2**32 - 1, U64, [0, 1, U64, U64]),
        amend(10, 4, 8, 6, 1),
        amend(U64 - 1, U64, U64, U64 - 1, 0),
        permit(10, 3, 12),
        permit(10, 3, 13),
        permit(10, 3, 14),
        permit(U64 - 2, 2, U64 - 1),
        permit(U64 - 2, 2, U64),
        permit(U64 - 2, 3, U64),
        admission(50, 50, 50, 50_500, 100_000, 2, 2, 2, 50, 50),
        admission(50, 50, 50, 50_500, 99_999, 2, 2, 2, 50, 50),
        admission(50, 50, 50, 50_500, 100_000, 1, 2, 2, 50, 50),
        admission(50, 50, 50, 50_500, 100_000, 2, 1, 2, 50, 50),
        admission(50, 50, 50, 50_500, 100_000, 2, 2, 1, 50, 50),
    ]:
        yield row
    rng = random.Random(0x7007)
    for _ in range(128):
        book = [("buy" if rng.getrandbits(1) else "sell", rng.randrange(1, U64 + 1),
                 rng.randrange(1, U64 + 1)) for _ in range(rng.randrange(1, 18))]
        yield exposure(rng.randrange(LOW, HIGH + 1), book, rng.randrange(1, U64 + 1))
        bid = rng.randrange(1, U64)
        ask = rng.randrange(bid + 1, U64 + 1)
        yield deviation(bid, ask, rng.randrange(1, U64 + 1), rng.randrange(1, 1_000_001))
        yield loss(*(rng.randrange(LOW, HIGH + 1) for _ in range(4)), rng.randrange(0, HIGH + 1))
        old_price, new_price = rng.sample(range(1, 10_000), 2)
        old_qty, new_qty = [rng.randrange(1, U64 + 1) for _ in range(2)]
        yield amend(old_price, old_qty, new_price, new_qty, rng.randrange(min(old_qty, new_qty)))
        interval = rng.randrange(1, 100)
        times = [1, 1, interval, 2 * interval, interval - 1, U64, U64]
        yield rate(rng.randrange(1, 10), interval, times)
    for _ in range(64):
        issued = rng.randrange(1, U64 - 10_000)
        lifetime = rng.randrange(1, 5_000)
        yield permit(issued, lifetime, issued + lifetime + rng.randrange(-1, 2))
        money = rng.randrange(10_000, 95_000)
        yield admission(rng.randrange(1, 60), rng.randrange(1, 60), rng.randrange(1, 52),
                        rng.randrange(100, money + 1), money, *(rng.choice((1, 2)) for _ in range(3)),
                        rng.randrange(1, 53), rng.randrange(1, 53))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=["generate", "verify"])
    parser.add_argument("fixture", type=Path)
    args = parser.parse_args()
    rows = [" ".join(map(str, row)) for row in vectors()]
    result = ("\n".join(rows) + "\n").encode()
    if args.command == "generate":
        args.fixture.write_bytes(result)
    elif args.fixture.read_bytes().replace(b"\r\n", b"\n") != result:
        raise SystemExit("risk fixture differs from independent reference")
    print(f"{len(rows) - 1} exact risk vectors sha256={sha256(result).hexdigest()}")


if __name__ == "__main__":
    main()
