"""Lot 08-C-R2 independent funding attribution model (ADR 0020).

Recomputes, from each seeded venue scenario printed by the Rust test
`crates/engine/tests/r2_attribution_trace.rs` (lines `r2_timeline ...`), the
result of every delivered step using only the ADR 0020 rules, and checks the
ownership oracle against the venue ground truth. It never calls production
code. Unbounded Python lists replace the ring; the capacity is modeled by
explicit eviction.

Rules modeled:
- a segment starts at an in-order own fill when the engine and the account
  are both flat before it and no intact segment covers its time; the
  segment's positions are known from its anchor through `valid_through`;
- a foreign fill, or an out-of-order own fill, at time t makes positions from
  t unknown (valid_through = t - 1); a fill whose venue start position
  differs from the engine position before it makes positions after the last
  traced time unknown;
- a lost own fill (fence) resets the segment and the retained fills;
- at most CAPACITY fills are retained; a settlement whose preceding position
  needs an evicted fill is unattributed;
- a settlement is attributed only with a non-zero venue position, an anchor
  at or before it, inside the valid range, not in flux, no fill in its
  millisecond, and the traced position strictly before it equal to szi;
- a fill or foreign fill at or before the latest attributed settlement
  contradicts it.

Oracle: for every attributed settlement, szi equals the sum in venue order of
the engine-known own fills (not lost, whenever delivered) from the anchoring
fill up to the settlement, and the account was flat before the anchor.

Usage: attribution_model.py <trace log>
"""
import re
import sys
from pathlib import Path

CAPACITY = 1024
INF = float("inf")


class Timeline:
    def __init__(self):
        self.entries = []  # (time, position_after)
        self.evicted = False
        self.segment = None  # [anchor, valid_through]
        self.last = None
        self.attributed = None

    def _contradicts(self, t):
        return self.attributed is not None and t <= self.attributed

    def _limit(self, known):
        if self.segment is not None and known < self.segment[1]:
            self.segment[1] = known

    def reset(self):
        self.segment = None
        self.entries = []
        self.evicted = False

    def foreign(self, t):
        contradicts = self._contradicts(t)
        self.last = t if self.last is None else max(self.last, t)
        self._limit(max(t - 1, 0))
        return "contradicts" if contradicts else "broke"

    def fill(self, t, start, before, after):
        contradicts = self._contradicts(t)
        in_order = self.last is None or t >= self.last
        result = "traced"
        if in_order and before == 0 and start == 0 and (
                self.segment is None or self.segment[1] < t):
            self.entries = []
            self.evicted = False
            self.segment = [t, INF]
        elif not in_order:
            self._limit(max(t - 1, 0))
            result = "broke"
        elif start != before:
            last = 0 if self.last is None else self.last
            self._limit(min(last, max(t - 1, 0)))
            result = "broke"
        self.last = t if self.last is None else max(self.last, t)
        if self.segment is not None:
            if len(self.entries) == CAPACITY:
                self.entries.pop(0)
                self.evicted = True
            self.entries.append((t, after))
        return "contradicts" if contradicts else result

    def attribute(self, t, szi, flux):
        if szi == 0:
            return "zero_position"
        if self.segment is None or t < self.segment[0]:
            return "no_anchor"
        if t > self.segment[1]:
            return "broken"
        if flux:
            return "in_flux"
        if any(time == t for time, _ in self.entries):
            return "equal_timestamp"
        before = [position for time, position in self.entries if time < t]
        if before:
            position = before[-1]
        elif self.evicted:
            return "evicted"
        else:
            position = 0
        if position != szi:
            return "position_mismatch"
        self.attributed = t if self.attributed is None else max(self.attributed, t)
        return "ok"


def parse(line):
    head, results = line.split(" | ")
    fields = dict(item.split("=", 1) for item in head.split()[1:])
    venue = []
    for item in fields["venue"].split(","):
        parts = item.split(":")
        kind = parts[0]
        values = [int(value) for value in parts[1:]]
        venue.append((kind, values))
    delivery = [item.split(":") for item in fields["delivery"].split(",")]
    return int(fields["seed"]), venue, delivery, results.split(",")


def run(venue, delivery):
    lost = set(int(step[0]) for step in delivery if step[1] in ("L", "H"))
    timeline = Timeline()
    engine = 0
    anchor = None
    results = []
    failures = []
    for step in delivery:
        index, mode = int(step[0]), step[1]
        kind, values = venue[index]
        if mode == "L":
            timeline.reset()
            anchor = None
            results.append("reset")
        elif mode == "H":
            results.append("hidden")
        elif mode == "X":
            results.append(timeline.foreign(values[0]))
        elif mode == "D":
            time, size, start = values
            before, engine = engine, engine + size
            prior = None if timeline.segment is None else tuple(timeline.segment)
            results.append(timeline.fill(time, start, before, engine))
            now = None if timeline.segment is None else tuple(timeline.segment)
            if now is not None and now[0] == time and now[1] == INF and prior != now:
                anchor = index
        elif mode == "S":
            time, szi, _corrupt = values
            outcome = timeline.attribute(time, szi, step[2] == "1")
            results.append(outcome)
            if outcome == "ok":
                own = sum(venue[i][1][1] for i in range(anchor, index)
                          if venue[i][0] == "O" and i not in lost)
                flat = venue[anchor][0] == "O" and venue[anchor][1][2] == 0
                if own != szi or not flat:
                    failures.append(f"settlement {index}: szi={szi} own={own} flat={flat}")
        else:
            raise AssertionError(mode)
    return results, failures


def main():
    text = Path(sys.argv[1]).read_text(encoding="utf-8", errors="replace")
    traces = matched = steps = 0
    classes = {}
    mismatches = []
    oracle = []
    for line in text.splitlines():
        line = re.sub(r"^test \S+ \.\.\. ", "", line)
        if not line.startswith("r2_timeline seed="):
            continue
        seed, venue, delivery, rust = parse(line)
        model, failures = run(venue, delivery)
        traces += 1
        steps += len(model)
        for result in model:
            classes[result] = classes.get(result, 0) + 1
        if model == rust:
            matched += 1
        else:
            first = next(i for i, (a, b) in enumerate(zip(model, rust)) if a != b) \
                if len(model) == len(rust) else min(len(model), len(rust))
            mismatches.append(f"seed={seed} step={first} rust={rust[first:first + 3]} "
                              f"model={model[first:first + 3]}")
        oracle += [f"seed={seed} {failure}" for failure in failures]
    for key in sorted(classes):
        print(f"r2_model class {key} {classes[key]}")
    print(f"r2_model traces={traces} matched={matched} steps={steps}")
    print(f"r2_model mismatches={len(mismatches)} oracle_failures={len(oracle)}")
    for item in (mismatches + oracle)[:20]:
        print(item)
    required = {"ok", "no_anchor", "broken", "evicted", "equal_timestamp",
                "position_mismatch", "zero_position", "in_flux", "contradicts",
                "traced", "broke", "reset"}
    missing = sorted(required - classes.keys())
    print(f"r2_model missing_classes={','.join(missing) or '-'}")
    ok = traces >= 6_000 and not mismatches and not oracle and not missing
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
