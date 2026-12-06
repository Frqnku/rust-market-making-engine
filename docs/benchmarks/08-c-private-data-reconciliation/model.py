"""Lot 08-C independent reference model.

Recomputes, from each generated venue scenario, the outcome of a first
coordinator attempt against a flat local state, using only the rules of the
specification (docs/specs/08-c-private-data-reconciliation.md sections 6, 7
and 10) and the documented venue behavior. It never calls production code.

Input: the output of the Rust tests `account_data::tests::trace` run with
`--nocapture` (lines `c08_trace <scenario> | <outcome>` and
`c08_status name=<status> class=<class>`).

Rules modeled:
- request order: userAbstraction, clearinghouseState, frontendOpenOrders,
  historicalOrders, userFillsByTime pages, userFunding pages,
  clearinghouseState, frontendOpenOrders; one request in flight;
- local weight budget charged before sending (clearinghouseState 2, others
  20), plus ceil(rows / 20) after historicalOrders, fill and funding pages,
  saturating at the window budget; request cap per attempt;
- inclusive [cursor, end] pages: a page shorter than the page limit
  completes the window; otherwise the cursor moves to the page's largest
  time; a full page on one millisecond is non-progressing; page budget;
  fill retention margin; ledger capacity; identity conflicts;
- error classes: transport and rate limits retry while attempts remain,
  protocol and resource hold;
- decision order: account mode, two-pass stability, foreign exposure and
  history completeness, then history attribution, then ordering (Lot
  08-C-R1: equal timestamps never hide a foreign or unattributed fill).

Usage: model.py <trace log>
"""
import math
from pathlib import Path
import re
import sys

START = 1_000_000
END = START + 10_000
WEIGHT = {"clearinghouseState": 2}
ROW_WEIGHTED = {"historicalOrders", "userFillsByTime", "userFunding"}
FAILURES = {"transport": "transport", "429": "venue_429", "500": "protocol"}
RETRYABLE = {"transport": "transport", "local_budget": "rate_limited", "venue_429": "rate_limited"}
HOLD_ORDER = ("unknown_placement", "uncertain_order", "history_incomplete", "ordering_ambiguous",
              "foreign_exposure", "financial_obligation", "unstable", "unsupported", "rejected",
              "rate_limited", "transport", "protocol", "resource", "journal")

# Documented orderStatus strings, in documentation order (29).
DOCUMENTED = (
    "open filled canceled triggered rejected marginCanceled vaultWithdrawalCanceled "
    "openInterestCapCanceled selfTradeCanceled reduceOnlyCanceled siblingFilledCanceled "
    "delistedCanceled liquidatedCanceled scheduledCancel tickRejected minTradeNtlRejected "
    "perpMarginRejected reduceOnlyRejected badAloPxRejected iocCancelRejected "
    "badTriggerPxRejected marketOrderNoLiquidityRejected "
    "positionIncreaseAtOpenInterestCapRejected positionFlipAtOpenInterestCapRejected "
    "tooAggressiveAtOpenInterestCapRejected openInterestIncreaseRejected "
    "insufficientSpotBalanceRejected oracleRejected perpMaxPositionRejected"
).split()


def status_class(name):
    """Specification 4.1: lifecycle class of a status for an order of ours."""
    if name not in DOCUMENTED:
        return "fault:unsupported(status)"
    if name == "open":
        return "live:open"
    if name == "filled":
        return "terminal:filled"
    if name == "triggered":
        return "fault:unsupported(trigger)"
    if name == "rejected" or name.endswith("Rejected"):
        return "terminal:rejected"
    if name == "canceled" or name.endswith("Canceled") or name == "scheduledCancel":
        return "terminal:canceled"
    raise AssertionError(name)


class Failed(Exception):
    pass


def parse_orders(text):
    if text == "-":
        return []
    return [(int(oid), owner, coin) for oid, owner, coin in
            (item.split(":") for item in text.split(","))]


def parse_scenario(text):
    fields = dict(item.split("=", 1) for item in text.split())
    scenario = {
        "seed": int(fields["seed"]), "mode": fields["mode"], "attempts": int(fields["attempts"]),
        "page": int(fields["page"]), "world_page": int(fields["world_page"]),
        "max_pages": int(fields["max_pages"]),
        "retention": None if fields["retention"] == "none" else int(fields["retention"]),
        "ledger": int(fields["ledger"]), "budget": int(fields["budget"]),
        "max_requests": int(fields["max_requests"]),
        "fail": None if fields["fail"] == "none" else tuple(fields["fail"].split(":")),
        "position": int(fields["position"]), "foreign_positions": fields["foreign_positions"] == "1",
        "historical": parse_orders(fields["historical"]), "open": parse_orders(fields["open"]),
        "open2": parse_orders(fields["open2"]),
        "fills": [] if fields["fills"] == "-" else [
            dict(oid=int(a), tid=int(b), time=int(c), coin=d, size=int(e))
            for a, b, c, d, e in (item.split(":") for item in fields["fills"].split(","))],
        "funding": [] if fields["funding"] == "-" else [
            dict(time=int(a), coin=b, amount=int(c))
            for a, b, c in (item.split(":") for item in fields["funding"].split(","))],
    }
    return scenario


class Acquisition:
    def __init__(self, scenario):
        self.s = scenario
        self.used = 0
        self.requests = 0
        self.calls = 0
        self.index = {}

    def read(self, kind):
        if self.requests >= self.s["max_requests"]:
            raise Failed("resource")
        weight = WEIGHT.get(kind, 20)
        if self.used + weight > self.s["budget"]:
            raise Failed("local_budget")
        self.used += weight
        self.requests += 1
        self.calls += 1
        if self.s["fail"] and self.s["fail"][0] == kind:
            raise Failed(FAILURES[self.s["fail"][1]])

    def rows(self, kind, count):
        if kind in ROW_WEIGHTED:
            self.used = min(self.s["budget"], self.used + math.ceil(count / 20))

    def record(self, orders):
        for oid, owner, coin in orders:
            if coin == "BTC" or owner == "foreign":
                self.index[oid] = owner

    def snapshot(self, orders):
        self.read("clearinghouseState")
        self.read("frontendOpenOrders")
        self.record(orders)
        ours = sorted(oid for oid, owner, coin in orders if owner == "ours" and coin == "BTC")
        return (self.s["position"], tuple(ours), len(orders) - len(ours), self.s["foreign_positions"])

    def window(self, kind, rows, key, payload, retention):
        """Returns (state, instrument ledger, foreign identities)."""
        ledger, foreign = {}, set()
        cursor, pages = START, 0
        while True:
            self.read(kind)
            page = sorted((row for row in rows if cursor <= row["time"] <= END),
                          key=lambda row: row["time"])[:self.s["world_page"]]
            self.rows(kind, len(page))
            error = None
            for row in page:
                identity = key(row)
                if row["coin"] == "BTC":
                    if identity in ledger:
                        if ledger[identity] != payload(row):
                            error = "conflict"
                            break
                    elif len(ledger) + len(foreign) >= self.s["ledger"]:
                        error = "capacity"
                        break
                    else:
                        ledger[identity] = payload(row)
                elif identity not in foreign:
                    if len(ledger) + len(foreign) >= self.s["ledger"]:
                        error = "capacity"
                        break
                    foreign.add(identity)
            pages += 1
            if error:
                return error, ledger, foreign
            if retention is not None and len(ledger) + len(foreign) >= retention:
                return "retention", ledger, foreign
            if len(page) < self.s["page"]:
                return "complete", ledger, foreign
            last = max(row["time"] for row in page)
            if last == cursor:
                return "nonprogressing", ledger, foreign
            if pages >= self.s["max_pages"]:
                return "pagebudget", ledger, foreign
            cursor = last

    def run(self):
        s = self.s
        self.read("userAbstraction")
        first = self.snapshot(s["open"])
        self.read("historicalOrders")
        self.rows("historicalOrders", len(s["historical"]))
        self.record(s["historical"])
        fills = self.window("userFillsByTime", s["fills"], lambda row: (row["oid"], row["tid"]),
                            lambda row: (row["time"], row["size"]), s["retention"])
        funding = self.window("userFunding", s["funding"], lambda row: row["time"],
                              lambda row: row["amount"], None)
        second = self.snapshot(s["open2"])
        return first, second, fills, funding


def held(*reasons):
    return "decision=held reasons=" + ",".join(r for r in HOLD_ORDER if r in reasons)


def expected(scenario):
    acquisition = Acquisition(scenario)
    retry = scenario["attempts"] > 1
    try:
        first, second, fills, funding = acquisition.run()
    except Failed as failure:
        error = str(failure)
        read = f"error={error} requests={acquisition.calls}"
        if error in RETRYABLE:
            return f"{read} " + ("decision=retry" if retry else held(RETRYABLE[error]))
        return f"{read} {held(error)}"
    read = f"fill_window={fills[0]} funding_window={funding[0]} requests={acquisition.requests}"
    if scenario["mode"] not in ("default", "disabled"):
        return f"{read} {held('unsupported')}"
    if first != second:
        return f"{read} " + ("decision=retry" if retry else held("unstable"))
    reasons = set()
    if second[2] > 0 or second[3] or fills[2] or funding[2]:
        reasons.add("foreign_exposure")
    if fills[0] != "complete" or funding[0] != "complete":
        reasons.add("history_incomplete")
    if reasons:
        return f"{read} {held(*reasons)}"
    rows = sorted(fills[1].items(), key=lambda item: (item[1][0], item[0][0], item[0][1]))
    times = [payload[0] for _, payload in rows]
    for (oid, _), _ in rows:
        owner = acquisition.index.get(oid)
        if owner == "foreign":
            return f"{read} {held('foreign_exposure')}"
        if owner is None:
            return f"{read} {held('history_incomplete')}"
    if len(set(times)) != len(times):
        history = "none"
    else:
        executions = ",".join(f"{oid}:{tid}" for (oid, tid), _ in rows) or "-"
        fundings = ",".join(str(time) for time in sorted(funding[1])) or "-"
        history = f"{executions};{fundings}"
    orders = ",".join(str(oid) for oid in second[1]) or "-"
    return f"{read} decision=submit position={scenario['position']} orders={orders} history={history}"


def main():
    text = Path(sys.argv[1]).read_text(encoding="utf-8", errors="replace")
    traces = matched = 0
    mismatches = []
    classes = {}
    for line in text.splitlines():
        line = re.sub(r"^test \S+ \.\.\. ", "", line)
        if not line.startswith("c08_trace "):
            continue
        scenario_text, outcome = line[len("c08_trace "):].split(" | ")
        scenario = parse_scenario(scenario_text)
        want = expected(scenario)
        traces += 1
        decision = re.search(r"decision=(\w+)", want)[1]
        key = decision + ("" if decision != "held" else ":" + want.split("reasons=")[1])
        classes[key] = classes.get(key, 0) + 1
        if want == outcome:
            matched += 1
        else:
            mismatches.append(f"seed={scenario['seed']}\n  rust:  {outcome}\n  model: {want}")
    statuses = status_matched = 0
    seen = set()
    for match in re.finditer(r"c08_status name=(\S+) class=(\S+)", text):
        statuses += 1
        seen.add(match[1])
        if status_class(match[1]) == match[2]:
            status_matched += 1
        else:
            mismatches.append(f"status {match[1]} rust={match[2]} model={status_class(match[1])}")
    missing = [name for name in DOCUMENTED if name not in seen]
    for key in sorted(classes):
        print(f"c08_model class {key} {classes[key]}")
    print(f"c08_model traces={traces} matched={matched}")
    print(f"c08_model statuses={statuses} matched={status_matched} documented={len(DOCUMENTED)} "
          f"documented_missing={len(missing)}")
    print(f"c08_model mismatches={len(mismatches)}")
    for item in mismatches[:20]:
        print(item)
    ok = traces >= 4_000 and not mismatches and not missing and statuses >= len(DOCUMENTED)
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
