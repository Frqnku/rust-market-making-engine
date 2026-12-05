"""Independent async admission and identity recovery expectations."""
from dataclasses import dataclass
from enum import Enum, auto
from itertools import product
from pathlib import Path
import re
import sys


class Cut(Enum):
    IntentPending = auto()
    SigningPending = auto()
    HandoffPending = auto()
    TransportCapacity = auto()


@dataclass(frozen=True)
class Evidence:
    intent: bool
    marker: bool
    outcome: bool = False

    def recover(self):
        return int(self.marker and not self.outcome)


def verify(log):
    text = log.read_text(encoding="utf-8-sig")
    stages = re.findall(r"async_cut=(\w+) sent=(\d+) retained=(\d+) uncertain=(\d+)", text)
    assert {name for name, *_ in stages} == set(Cut.__members__), stages
    for name, sent, retained, uncertain in stages:
        cut = Cut[name]
        marker = cut in (Cut.HandoffPending, Cut.TransportCapacity)
        evidence = Evidence(cut != Cut.IntentPending, marker)
        assert tuple(map(int, (sent, retained, uncertain))) == (0, evidence.recover(), evidence.recover())

    cuts = {"before_range", "range_durable", "allocated_before_intent", "intent_durable", "handoff_durable"}
    identities = re.findall(r"identity_cut=(\w+) restart=(\d+) exposed=(\d+) next=(\d+) uncertain=(\d+)", text)
    assert {(name, int(restart)) for name, restart, *_ in identities} == set(product(cuts, (0, 1)))
    assert "identity_cut=torn_range refused=1" in text
    for name, _, exposed, next_id, uncertain in identities:
        available = 1 if name == "before_range" else 1 + 64
        exposed = int(exposed)
        assert int(next_id) == available and (exposed & ((1 << 64) - 1)) < available
        assert int(uncertain) == (name == "handoff_durable")

    cases = 0
    for intent, signed, marker, valid, capacity, outcome in product((False, True), repeat=6):
        if (signed and not intent) or (marker and not signed):
            continue
        sent = marker and valid and capacity
        if outcome and not sent:
            continue
        evidence = Evidence(intent, marker, outcome)
        assert not sent or evidence.intent
        assert not sent or evidence.marker
        assert not (sent and not outcome) or evidence.recover() == 1
        cases += 1
    print(f"{len(stages)} asynchronous writer cuts, {len(identities)} repeated crash recoveries, "
          f"one torn range and {cases} model configurations match")


if __name__ == "__main__":
    verify(Path(sys.argv[1]))
