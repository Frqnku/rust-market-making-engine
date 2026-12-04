"""Independent expected process-crash ledger from external checkpoints."""

import re
import sys
from pathlib import Path


def expected(stage):
    external_order = stage >= 3
    if stage < 2:
        return (0, 0, int(external_order), "false")
    if stage < 4:
        return (1, 1, int(external_order), "false")
    return (1, 0, int(external_order), str(stage >= 6).lower())


def main():
    text = Path(sys.argv[1]).read_text(encoding="utf-8")
    evidence = re.findall(
        r"checkpoint=(\d+) retained=(\d+) uncertain=(\d+) external=(\d+) sticky_halt=(true|false)",
        text,
    )
    assert len(evidence) == 8
    for index, fields in enumerate(evidence):
        stage, retained, uncertain, external = map(int, fields[:-1])
        assert stage == index
        assert (retained, uncertain, external, fields[-1]) == expected(stage), fields
    print("qualified 8 independent crash-cut expectations")


if __name__ == "__main__":
    main()
