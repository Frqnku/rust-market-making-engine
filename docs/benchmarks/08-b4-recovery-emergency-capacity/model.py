"""Independent Lot 08-B4 model: WAL admission capacity, lifecycle
reservations, risk recovery reserves, manual halt durability and restart.

The model never imports or calls production code. It regenerates the seeded
admission trace from its own pseudo-random generator and ledger rules, then
compares every logged step. It checks the recovery, halt and crash
checkpoint lines of the production tests against its own predictions, and it
explores seeded scenarios and boundary cases of the combined state machine.

Usage: model.py <log containing the B4 test output, run with --nocapture>
"""
from dataclasses import dataclass, field
from itertools import product
from pathlib import Path
import random
import re
import sys

FRAME, CRC = 16, 4
MASK = (1 << 64) - 1
LANES = ("Ordinary", "Emergency", "Control")
BUDGETS = ("Ordinary", "Emergency", "Control", "Protected")
PARTS = ("Marker", "Response", "Unsent")
BOUNDS = (384, 240, 96)


def frame(payload):
    return FRAME + payload + CRC


def lane(budget):
    return {"Ordinary": 0, "Emergency": 1, "Control": 2, "Protected": 2}[budget]


class Refused(Exception):
    def __init__(self, budget):
        super().__init__(budget)
        self.budget = budget


class Invariant(Exception):
    pass


@dataclass
class Ledger:
    limits: tuple
    floor: int
    used: list = field(default_factory=lambda: [0, 0, 0])
    reserved: list = field(default_factory=lambda: [0, 0, 0])

    def available(self, budget):
        index = lane(budget)
        ceiling = self.limits[index] - (self.floor if budget == "Control" else 0)
        return max(0, ceiling - self.used[index] - self.reserved[index])

    def check(self, demands):
        extra = [0, 0, 0]
        for budget, size in demands:
            extra[lane(budget)] += size
        for budget, _ in demands:
            if extra[lane(budget)] > self.available(budget):
                raise Refused(budget)

    def admit(self, budget, payload):
        self.check([(budget, frame(payload))])
        self.used[lane(budget)] += frame(payload)

    def lifecycle(self, budget, payload, unsent_budget):
        parts = [(budget, frame(BOUNDS[0])), (budget, frame(BOUNDS[1])),
                 (unsent_budget, frame(BOUNDS[2]))]
        self.check([(budget, frame(payload))] + parts)
        self.used[lane(budget)] += frame(payload)
        for part_budget, size in parts:
            self.reserved[lane(part_budget)] += size
        return {name: part for name, part in zip(PARTS, parts)}

    def unreserve(self, part):
        budget, size = part
        if self.reserved[lane(budget)] < size:
            raise Invariant("reservation released twice")
        self.reserved[lane(budget)] -= size

    def consume(self, holding, name, payload):
        budget, size = holding.pop(name)
        if frame(payload) > size:
            raise Invariant("record exceeds its reserved bound")
        self.unreserve((budget, size))
        self.used[lane(budget)] += frame(payload)

    def release(self, holding, name):
        self.unreserve(holding.pop(name))

    def sound(self):
        return all(u + r <= limit for u, r, limit in zip(self.used, self.reserved, self.limits))


def xorshift(seed):
    state = seed

    def next_value():
        nonlocal state
        state ^= (state << 13) & MASK
        state ^= state >> 7
        state ^= (state << 17) & MASK
        return state
    return next_value


def expected_trace(seed):
    """Regenerates the Rust seeded admission trace from the model rules."""
    ledger = Ledger((8192, 4096, 3072), 1024)
    draw = xorshift(seed)
    open_reservations, accepted, lines = [], 0, []
    for step in range(200):
        operation = draw() % 4
        if operation in (0, 1):
            if operation == 0:
                budget = BUDGETS[draw() % 4]
                payload = 1 + draw() % 400
                admit = lambda: ledger.admit(budget, payload)
            else:
                emergency = draw() % 2 == 1
                budget = BUDGETS[int(emergency)]
                payload = 1 + draw() % 700
                unsent = "Protected" if emergency else "Control"
                admit = lambda: ledger.lifecycle(budget, payload, unsent)
            try:
                holding = admit()
                accepted += 1
                if operation == 1:
                    open_reservations.append((accepted, holding))
                result = f"ok:{accepted}"
            except Refused as refusal:
                result = f"quota:{refusal.budget}"
            name = "append" if operation == 0 else "lifecycle"
            line = f"op={name} budget={budget} payload={payload} result={result}"
        elif not open_reservations:
            line = "op=skip"
        else:
            index = draw() % len(open_reservations)
            intent, holding = open_reservations[index]
            held = [name for name in PARTS if name in holding]
            name = held[draw() % len(held)]
            if operation == 2:
                payload = 1 + draw() % BOUNDS[PARTS.index(name)]
                ledger.consume(holding, name, payload)
                accepted += 1
                line = f"op=consume intent={intent} part={name} payload={payload} result=ok:{accepted}"
            else:
                ledger.release(holding, name)
                line = f"op=release intent={intent} part={name}"
            if not holding:
                open_reservations[index] = open_reservations[-1]
                open_reservations.pop()
        assert ledger.sound()
        lines.append(f"b4_ledger seed={seed} step={step} {line} "
                     f"used={list(ledger.used)} reserved={list(ledger.reserved)}".replace(", ", ", "))
    return lines, accepted, list(ledger.used)


def verify_trace(text):
    # libtest may print "test name ... " before the first line of output.
    logged = [line[line.index("b4_ledger seed="):].strip() for line in text.splitlines()
              if "b4_ledger seed=" in line]
    reopens = dict((int(seed), (int(records), used)) for seed, records, used in
                   re.findall(r"b4_ledger_reopen seed=(\d+) records=(\d+) used=(\[[^\]]*\])", text))
    assert len(logged) == 16 * 200 and len(reopens) == 16, (len(logged), len(reopens))
    counts = {"quota": 0, "consume": 0, "release": 0, "lifecycle": 0}
    for seed in range(1, 17):
        lines, accepted, used = expected_trace(seed)
        actual = [line for line in logged if line.startswith(f"b4_ledger seed={seed} ")]
        for want, got in zip(lines, actual, strict=True):
            assert want == got, f"\nmodel: {want}\nrust:  {got}"
        assert reopens[seed] == (accepted, str(used)), (seed, reopens[seed], accepted, used)
        for line in lines:
            counts["quota"] += "result=quota" in line
            counts["consume"] += "op=consume" in line
            counts["release"] += "op=release" in line
            counts["lifecycle"] += "op=lifecycle" in line and "result=ok" in line
    return counts


@dataclass
class Session:
    """Risk recovery reserves of one session, after the B4 rules."""
    facts: int
    restarts: int
    outcomes: int = 0
    inflight: int = 0
    uncertain: int = 0
    fault: bool = False
    wal: int = 0
    emergency: int = 8

    def fact(self):
        if self.facts:
            self.facts -= 1
            self.wal += 1
            return True
        if not self.fault:
            self.fault = True
            self.wal += 1
        return False

    def handoff(self):
        self.outcomes += 1
        self.inflight += 1
        self.wal += 2

    def outcome(self, known):
        assert self.outcomes and self.inflight
        self.outcomes -= 1
        self.inflight -= 1
        self.uncertain += 0 if known else 1
        self.wal += 1

    def reopen(self):
        """Returns appended records, or None when held."""
        if self.outcomes < self.inflight:
            return None
        if self.restarts == 0:
            return None
        appended = self.inflight + 1
        while self.inflight:
            self.outcome(known=False)
        self.restarts -= 1
        self.wal += 1
        return appended


def verify_recovery(text):
    cases = dict(re.findall(r"b4_d2 case=(\w+) ([^\n]*)", text))
    placement = Session(facts=0, restarts=16)
    placement.handoff()
    placement.outcome(known=False)
    appended = [placement.reopen() for _ in range(3)]
    assert appended == [1, 1, 1]
    assert "restarts=3 appended_per_restart=1" in cases["placement"]
    for name, lanes in (("cancellation", 1), ("placement_and_emergency", 2)):
        session = Session(facts=0, restarts=16)
        for _ in range(lanes):
            session.handoff()
        assert not session.fact()
        assert session.reopen() == lanes + 1 and session.reopen() == 1
        assert f"outstanding={lanes} appended={lanes + 1}" in cases[name], cases[name]
    held = Session(facts=4, restarts=2)
    held.handoff()
    assert held.reopen() == 2 and held.reopen() == 1
    wal = held.wal
    assert all(held.reopen() is None for _ in range(5)) and held.wal == wal
    assert "held_reopens=5" in cases["restart_reserve"]
    # Reconstruction renews facts only; restarts and emergency use stay used.
    reserves = Session(facts=0, restarts=16)
    assert reserves.reopen() == 1
    reserves.emergency -= 1
    reserves.facts, reserves.fault = 4, False
    assert reserves.reopen() == 1
    assert (f"emergency_attempts={reserves.emergency} emergency_ids={reserves.emergency} "
            f"restarts={reserves.restarts}") == cases["session_reserves"], cases["session_reserves"]
    quota = re.search(r"b4_d3 case=ordinary_quota accepted_market_records=(\d+) "
                      r"available_ordinary=(\d+) emergency_sent=1", text)
    # The remainder is smaller than any public market record frame (> 256 B).
    assert quota and int(quota.group(2)) < 256 and int(quota.group(1)) > 0
    return len(cases) + 1


HALT_FILE = {"halt_written", "halt_synced", "halt_confirmed", "protected_admission"}
MARKER = {"marker_durable", "outcome_durable", "unknown_after_exhaustion",
          "recovery_written", "restart_fenced"}


def verify_cuts(text):
    rows = re.findall(r"b4_cut=(\w+) image=(\w+)(?: exposed=\d+)? (?:halt=(\w+(?:\(\d+\))?) )?"
                      r"uncertain=(\d+)", text)
    seen = set()
    for cut, image, halt, uncertain in rows:
        seen.add((cut, image))
        # A process loss keeps written bytes; power loss keeps the synced prefix.
        in_file = cut in HALT_FILE and image == "process"
        if halt:
            assert halt.startswith("Durable") == in_file, (cut, image, halt)
        marker = cut in MARKER
        assert int(uncertain) == int(marker), (cut, image, uncertain)
    expected = {
        "admission_reserved", "intent_written", "marker_durable", "outcome_durable",
        "protected_admission", "unknown_after_exhaustion", "recovery_written",
        "halt_unqueued", "halt_enqueued", "halt_written", "halt_synced",
        "halt_confirmed", "reset_confirmed", "restart_fenced",
    }
    assert {cut for cut, image in seen if image == "process"} == expected
    assert ("intent_written", "power_loss_synchronized_prefix") in seen
    assert ("halt_written", "power_loss_synchronized_prefix") in seen
    assert ("recovery_written", "between_recovery_records") in seen
    return len(rows)


HALT_EVENTS = ("request", "backpressure", "queued", "written", "synced",
               "receipt", "failure", "reset", "crash")


def halt_machine(events):
    """Operator halt durability. Returns the final state and safety flags."""
    state, latched, durable = "Inactive", False, False
    for event in events:
        if event == "request" and state in ("Inactive", "Durable"):
            latched = True
            state = "PersistencePending"
        elif event == "backpressure" and state == "PersistencePending" and not durable:
            state = "AppliedUnqueued"
        elif event == "queued" and state == "AppliedUnqueued":
            state = "PersistencePending"
        elif event == "receipt" and state == "PersistencePending":
            state, durable = "Durable", True
        elif event == "failure" and state in ("PersistencePending", "AppliedUnqueued"):
            state = "PersistenceFailed"
        elif event == "reset" and state == "Durable":
            state, latched, durable = "Inactive", False, False
        elif event == "crash":
            # Only a durable halt survives; nothing activates on restart.
            latched = durable
            state = "Durable" if durable else "Inactive"
        assert latched or state == "Inactive"
        assert state != "Durable" or durable
    return state, latched


def explore(seed_count=4000):
    rng = random.Random(0x08B4)
    stats = {"refused": 0, "protected_after_refusal": 0, "held": 0, "halt_paths": 0}
    for _ in range(seed_count):
        ledger = Ledger((rng.randrange(600, 3000), rng.randrange(400, 1500),
                         rng.randrange(400, 1500)), 0)
        ledger.floor = rng.randrange(0, ledger.limits[2] + 1)
        holdings = []
        for _ in range(60):
            choice = rng.random()
            try:
                if choice < 0.5:
                    ledger.admit("Ordinary", rng.randrange(1, 300))
                elif choice < 0.65:
                    ledger.admit("Control", rng.randrange(1, 200))
                elif choice < 0.8:
                    holdings.append(ledger.lifecycle("Ordinary", rng.randrange(1, 300), "Control"))
                elif holdings:
                    holding = holdings[rng.randrange(len(holdings))]
                    if holding:
                        ledger.release(holding, next(iter(holding)))
            except Refused:
                stats["refused"] += 1
                # Ordinary or general control refusal never touched protected room.
                before = (ledger.available("Emergency"), ledger.limits[2] - ledger.used[2]
                          - ledger.reserved[2])
                assert before[0] == ledger.limits[1] - ledger.used[1] - ledger.reserved[1]
            assert ledger.sound()
            # The protected floor stays usable by protected control records.
            assert ledger.available("Protected") >= min(
                ledger.floor, ledger.limits[2] - ledger.used[2] - ledger.reserved[2])
        if ledger.available("Emergency") >= frame(1):
            ledger.admit("Emergency", 1)
            stats["protected_after_refusal"] += 1
        session = Session(facts=rng.randrange(0, 5), restarts=rng.randrange(0, 4))
        for _ in range(rng.randrange(0, 3)):
            session.handoff()
        for _ in range(rng.randrange(0, 8)):
            session.fact()
        emergency = session.emergency
        while (appended := session.reopen()) is not None:
            assert appended >= 1 and session.inflight == 0 and session.emergency == emergency
        stats["held"] += 1
        wal = session.wal
        assert session.reopen() is None and session.wal == wal
    for events in product(HALT_EVENTS, repeat=4):
        halt_machine(("request",) + events)
        stats["halt_paths"] += 1
    return stats


def boundaries():
    cases = 0
    for payload in (1, 100, 700):
        size = frame(payload)
        for slack in (-1, 0, 1):
            ledger = Ledger((size + slack, 0, 0), 0)
            try:
                ledger.admit("Ordinary", payload)
                assert slack >= 0
            except Refused:
                assert slack < 0
            cases += 1
    need = frame(500) + sum(frame(bound) for bound in BOUNDS[:2])
    for slack in (-1, 0):
        ledger = Ledger((need + slack, 0, frame(BOUNDS[2])), 0)
        try:
            holding = ledger.lifecycle("Ordinary", 500, "Control")
            assert slack == 0 and ledger.available("Ordinary") == 0
            ledger.consume(holding, "Marker", BOUNDS[0])
            ledger.consume(holding, "Response", BOUNDS[1])
            ledger.release(holding, "Unsent")
            assert ledger.reserved == [0, 0, 0]
            try:
                ledger.unreserve(("Ordinary", 1))
                raise AssertionError("double release accepted")
            except Invariant:
                pass
        except Refused:
            assert slack == -1
        cases += 1
    floor = Ledger((0, 0, 1000), 400)
    floor.used[2] = 600
    assert floor.available("Control") == 0 and floor.available("Protected") == 400
    return cases + 1


def main(log):
    text = log.read_text(encoding="utf-8-sig", errors="replace")
    counts = verify_trace(text)
    recovery = verify_recovery(text)
    cuts = verify_cuts(text)
    stats = explore()
    edges = boundaries()
    print(f"b4_model trace_steps=3200 quota_refusals={counts['quota']} "
          f"lifecycles={counts['lifecycle']} consumed={counts['consume']} "
          f"released={counts['release']} recovery_cases={recovery} crash_images={cuts} "
          f"seeded_scenarios=4000 refusals={stats['refused']} held_sessions={stats['held']} "
          f"halt_paths={stats['halt_paths']} boundary_cases={edges} result=match")


if __name__ == "__main__":
    main(Path(sys.argv[1]))
