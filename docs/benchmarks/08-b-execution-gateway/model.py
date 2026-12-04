"""Independent arithmetic and commit-boundary expectations for the new crash cuts."""

import re
import sys
from pathlib import Path


def expected(cut):
    # External game state. The independent fake saw a 300-atom order and a
    # 70-atom fill only after the two handoff-only cuts.
    external_order = cut >= 10
    possible_handoff = cut >= 9
    committed_fill = 70 if cut == 11 else 0
    quantity = (300 if possible_handoff else 0) - committed_fill
    return quantity, quantity * 99_995 * 10**6, committed_fill, int(external_order), int(cut == 9)


def verify(path):
    text = path.read_text(encoding="utf-8-sig", errors="replace")
    rows = re.findall(r"durable_cut=(\d+) quantity=(\d+) notional=(\d+) position=(\d+) external=(\d+) uncertain=(\d+)", text)
    assert len(rows) == 4, rows
    for index, row in enumerate(rows, 8):
        cut, *observed = map(int, row)
        assert cut == index and tuple(observed) == expected(cut), row
    print("4 independent durable cut expectations match quantity, notional, position and uncertainty")


if __name__ == "__main__":
    verify(Path(sys.argv[1]))
