"""Lot 08-C-R2 mutation campaigns.

Default: the Lot 08-C-R2 targeted mutations (funding attribution, history
funding attribution, account mode, journal payload revision, admission and
the F4 audit grouping). Each mutant runs the R2 suite on a scratch copy of
the source: the mm-hyperliquid library tests; the mm-engine attribution unit
tests and the R2 engine tests; the mm-app coordinator, trace, runtime account
and campaign tests; then the two independent models (the R2 coordinator model
over the seeded coordinator trace, the attribution model over the seeded
timeline trace). A mutant is DETECTED when a selected test fails or a model
reports a mismatch, and INVALID when the mutated source does not compile.
Compile failures never count as detections.

The 139 inherited mutations are preserved and rerun against this source:
`--r1` (24 Lot 08-C-R1 cases) and `--c08` (34 Lot 08-C cases) with the R2
suite, `--inherited` (46 Lot 08-B2/B3/B4 execution cases) and `--risk` (35
Lot 07-R1 risk cases) with the Lot 08-B4 runner, unchanged. Logs are written
under this directory; earlier lots' evidence is not modified.

Two Lot 08-C anchors moved with the F3 account-mode change (the strict
`disabled` parsing replaced `StandardInferred`). As in Lot 08-B4, the same
edit with the same intent is applied to the code that now holds it:
`unsupported_account_mode_accepted` accepts unified and portfolio margin as
standard, and `account_valid_with_foreign_positions` drops the foreign
position condition. Every other inherited case is unchanged.

Usage: mutate.py <platform> [--r1 | --c08 | --inherited | --risk | --check] [--case NAME ...]
"""
import argparse
import importlib.util
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
BENCH = HERE.parent
R1 = BENCH / "08-c-r1-active-account-observation"
C08 = BENCH / "08-c-private-data-reconciliation"
sys.dont_write_bytecode = True

TIMELINE = "crates/engine/src/attribution.rs"
TRADING = "crates/engine/src/trading.rs"
MONITOR = "crates/engine/src/risk/monitor.rs"
PERMIT = "crates/engine/src/risk/permit.rs"
EVIDENCE = "crates/hyperliquid/src/evidence.rs"
PRIVATE = "crates/hyperliquid/src/private.rs"
COORDINATOR = "crates/app/src/account_data.rs"
RUNTIME = "crates/app/src/execution_runtime.rs"
AUDIT = "crates/app/src/testnet_observation/audit.rs"

CASES = [
    # F2: the attribution timeline (ADR 0020).
    ("anchor_without_account_flat", TIMELINE,
     "let flat = before.is_zero() && timed.venue_start_position.is_zero();",
     "let flat = before.is_zero();"),
    ("out_of_order_fill_in_order", TIMELINE,
     "let in_order = self.last_ms.is_none_or(|last| time_ms >= last);",
     "let in_order = true;"),
    ("start_position_mismatch_ignored", TIMELINE,
     "} else if timed.venue_start_position != before {", "} else if false {"),
    ("foreign_activity_not_breaking", TIMELINE,
     "        self.break_after(time_ms.saturating_sub(1));\n        if contradicts {",
     "        if contradicts {"),
    ("equal_timestamp_attributed", TIMELINE,
     "if entry.time_ms == time_ms {", "if false {"),
    ("current_position_used", TIMELINE,
     "if entry.time_ms < time_ms {", "if true {"),
    ("eviction_ignored", TIMELINE,
     "None if self.evicted_through_ms.is_some() => Err(Unattributed::Evicted),",
     "None if false => Err(Unattributed::Evicted),"),
    ("zero_position_attributed", TIMELINE,
     "if settlement.venue_position.is_zero() {", "if false {"),
    ("flux_ignored", TIMELINE, "if in_flux {", "if false {"),
    ("break_bound_unchecked", TIMELINE,
     "if time_ms > segment.valid_through_ms {", "if false {"),
    ("anchor_bound_unchecked", TIMELINE,
     "if time_ms < segment.anchor_ms {", "if false {"),
    ("contradiction_unchecked", TIMELINE,
     ".is_some_and(|last| time_ms <= last)", ".is_some_and(|_| false)"),
    ("reset_keeps_segment", TIMELINE,
     "        self.segment = None;\n        self.clear_entries();\n",
     "        self.clear_entries();\n"),
    # F2: the authoritative engine.
    ("live_orders_not_in_flux", TRADING,
     "            || self.orders.reserved_buy().atoms() > 0\n"
     "            || self.orders.reserved_sell().atoms() > 0\n", ""),
    ("retained_settlement_not_recognized", TRADING,
     "if let Some(other) = retained {", "if let Some(other) = retained.filter(|_| false) {"),
    ("retained_conflict_accepted", TRADING,
     "return if other == *settlement {", "return if true {"),
    ("late_fill_contradiction_not_raised", TRADING,
     "if recorded == Recorded::Contradicts {", "if false {"),
    ("parked_fill_not_breaking", TRADING,
     "_ => self.timeline.foreign(timed.venue_time_ms),", "_ => Recorded::Broke,"),
    ("unattributed_settlement_applied", TRADING,
     "            .attribute(settlement, self.attribution_in_flux())\n",
     "            .attribute(settlement, self.attribution_in_flux())\n"
     "            .and(Err(crate::attribution::Unattributed::NoAnchor))\n"
     "            .or(Ok::<(), crate::attribution::Unattributed>(()))\n"),
    ("attribution_not_recorded", TRADING,
     "                    self.timeline.attributed(settlement.time_ms());\n", ""),
    ("restatement_keeps_timeline", TRADING,
     "                if matches!(result, Ok(Outcome::Restated { .. })) {\n"
     "                    self.timeline.reset();\n                }\n", ""),
    ("invalidation_keeps_timeline", MONITOR,
     "        self.trade.reset_attribution();\n", ""),
    ("venue_funding_not_admitted", PERMIT,
     "                        | Input::VenueFunding(_)\n", ""),
    # F2: the adapter and the coordinator.
    ("history_settlement_unchecked", EVIDENCE,
     "if venue.is_zero() || !consistent {", "if false {"),
    ("history_tie_enclosure_unchecked", EVIDENCE,
     "low.atoms() <= venue.atoms() && venue.atoms() <= high.atoms()", "true"),
    ("ambiguity_hides_unattributed", EVIDENCE,
     "    if let Err(gap @ HistoryGap::FundingUnattributed(_)) = funding_gap {\n"
     "        return Err(gap);\n    }\n", ""),
    ("timed_fill_start_dropped", PRIVATE,
     "venue_start_position: self.start_position,",
     "venue_start_position: SignedQuantity::from_atoms(0),"),
    ("settlement_position_dropped", PRIVATE,
     "venue_position: self.position,", "venue_position: SignedQuantity::from_atoms(1),"),
    ("foreign_fill_not_reported", COORDINATOR,
     "self.fact(id, Input::ForeignActivity { venue_time_ms }, out);", "let _ = venue_time_ms;"),
    ("stream_funding_authoritative", COORDINATOR,
     "self.fact(id, Input::VenueFunding(settlement), out);",
     "self.fact(id, Input::Funding(settlement.funding), out);"),
    ("unattributed_history_omitted", COORDINATOR,
     "Err(HistoryGap::OrderingAmbiguous | HistoryGap::FundingAmbiguous) => None,",
     "Err(HistoryGap::OrderingAmbiguous | HistoryGap::FundingAmbiguous "
     "| HistoryGap::FundingUnattributed(_)) => None,"),
    # F2: the journal payload revision.
    ("venue_funding_journaled_as_exact", RUNTIME,
     "                    fact: Fact::VenueFunding {\n"
     "                        funding: FundingRecord::encode(settlement.funding),\n"
     "                        position: settlement.venue_position.atoms(),\n"
     "                    },\n",
     "                    fact: Fact::ExactFunding {\n"
     "                        funding: FundingRecord::encode(settlement.funding),\n"
     "                    },\n"),
    ("venue_fill_start_not_replayed", RUNTIME,
     "venue_start_position: SignedQuantity::from_atoms(start),",
     "venue_start_position: SignedQuantity::from_atoms(0),"),
    ("legacy_funding_reinterpreted", RUNTIME,
     "Self::ExactFunding { funding } => return Ok(Input::Funding(funding.event()?)),",
     "Self::ExactFunding { funding } => {\n"
     "                return Ok(Input::VenueFunding(FundingSettlement {\n"
     "                    funding: funding.event()?,\n"
     "                    venue_position: SignedQuantity::from_atoms(0),\n"
     "                }));\n            }"),
    # F3: account mode.
    ("default_mode_standard", PRIVATE,
     '"default" => AccountMode::Unsupported(UnsupportedMode::Default),',
     '"default" => AccountMode::Standard,'),
    ("unread_mode_standard", PRIVATE,
     "matches!(self, Self::Standard)", "matches!(self, Self::Standard | Self::Unread)"),
    ("mode_gate_skipped", COORDINATOR,
     "if !acquired.mode.is_standard() {", "if false {"),
    # F4: status-history identity.
    ("status_owner_unchecked", AUDIT,
     "                        && detail.owner == representative.owner\n", ""),
    ("foreign_coin_rows_dropped", AUDIT,
     "for detail in input.orders {",
     "for detail in input.orders.iter().filter(|detail| detail.instrument) {"),
]

SUITE = (
    ("hyperliquid", ["cargo", "test", "--offline", "--locked", "-p", "mm-hyperliquid", "--lib"]),
    ("engine", ["cargo", "test", "--offline", "--locked", "-p", "mm-engine", "--lib",
                "--test", "r2_funding_attribution", "--test", "r2_attribution_trace",
                "--test", "r2_attribution_fence",
                "--test", "r3_final_safety", "--", "--nocapture", "--test-threads=1"]),
    ("app", ["cargo", "test", "--offline", "--locked", "-p", "mm-app", "--lib", "--",
             "account_data", "execution_runtime::runtime_tests::account", "testnet_observation",
             "--nocapture", "--test-threads=1"]),
)

MODELS = {
    "engine": ("attribution_model", HERE / "attribution_model.py"),
    "app": ("model", HERE / "model.py"),
}


ADAPTED = {
    "unsupported_account_mode_accepted": (
        PRIVATE,
        '"disabled" => AccountMode::Standard,',
        '"disabled" | "unifiedAccount" | "portfolioMargin" => AccountMode::Standard,'),
    "account_valid_with_foreign_positions": (
        PRIVATE,
        "valid: mode.is_standard() && self.foreign_positions == 0,",
        "valid: mode.is_standard(),"),
}


def adapt(cases):
    adapted = []
    for name, file, before, after in cases:
        if name in ADAPTED:
            file, before, after = ADAPTED[name]
        adapted.append((name, file, before, after))
    return adapted


def load(path, name):
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def environment(root):
    env = dict(os.environ, CARGO_NET_OFFLINE="true", CARGO_INCREMENTAL="0",
               CARGO_TARGET_DIR=str(root / "target"))
    env.setdefault("CARGO_BUILD_JOBS", "2")
    for profile in ("DEV", "TEST", "RELEASE", "BENCH"):
        env.setdefault(f"CARGO_PROFILE_{profile}_DEBUG", "0")
    return env


def check(cases, selected, label):
    failures = 0
    for name, file, before, *_ in cases:
        if selected and name not in selected:
            continue
        count = (REPO / file).read_text(encoding="utf-8").count(before)
        if count != 1:
            print(f"anchor {label} {name} count={count}")
            failures += 1
    print(f"{label} cases {len(cases)} anchor_failures {failures}")
    return int(bool(failures))


def outcome(process):
    if process.returncode == 0:
        return "pass"
    if b"test result: FAILED" in process.stdout:
        return "fail"
    return "invalid"


def suite(root, env, logs, name):
    results, text = {}, b""
    for label, command in SUITE:
        process = subprocess.run(command, cwd=root, env=env, check=False,
                                 stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        text += f"$ {' '.join(command)}\nexit={process.returncode}\n".encode() + process.stdout + b"\n"
        results[label] = outcome(process)
        if label in MODELS and results[label] != "invalid":
            key, model = MODELS[label]
            trace = logs / f"{name}.{label}.trace.log"
            trace.write_bytes(process.stdout)
            run = subprocess.run([sys.executable, "-B", str(model), str(trace)],
                                 check=False, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
            trace.unlink()
            text += f"$ {model.name}\n".encode() + run.stdout
            results[key] = "match" if run.returncode == 0 else "mismatch"
    (logs / f"{name}.log").write_bytes(text)
    return results


BASELINE = {"hyperliquid": "pass", "engine": "pass", "attribution_model": "match",
            "app": "pass", "model": "match"}


def campaign(platform, cases, selected, group, prefix):
    if check(cases, selected, prefix):
        return 1
    logs = HERE / platform / group
    logs.mkdir(parents=True, exist_ok=True)
    rows = []
    with tempfile.TemporaryDirectory(prefix=f"mm-{prefix}-mutation-") as directory:
        root = Path(directory)
        env = environment(root)
        shutil.copytree(REPO / "crates", root / "crates", ignore=shutil.ignore_patterns("target"))
        for file in ("Cargo.toml", "Cargo.lock", "rust-toolchain.toml"):
            shutil.copyfile(REPO / file, root / file)
        baseline = suite(root, env, logs, "baseline")
        print(f"baseline {baseline}", flush=True)
        if baseline != BASELINE:
            return 1
        for name, file, before, after in cases:
            if selected and name not in selected:
                continue
            path = root / file
            original = path.read_bytes()
            path.write_bytes(original.decode("utf-8").replace(before, after, 1).encode("utf-8"))
            try:
                results = suite(root, env, logs, name)
            finally:
                path.write_bytes(original)
            if "invalid" in results.values():
                status = "INVALID"
            elif "fail" in results.values() or "mismatch" in results.values():
                status = "DETECTED"
            else:
                status = "SURVIVED"
            detail = " ".join(f"{key}={value}" for key, value in results.items())
            rows.append(f"{prefix} {name} {status} {detail}")
            print(rows[-1], flush=True)
            (logs / "summary.txt").write_text("\n".join(rows) + "\n", encoding="utf-8")
    return int(any(" DETECTED " not in row for row in rows))


def inherited_runner():
    module = load(BENCH / "08-b4-recovery-emergency-capacity/mutate.py", "lot08b4_mutations")
    # Write the logs here; the Lot 08-B4 evidence stays unchanged.
    module.HERE = HERE
    return module


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("platform")
    group = parser.add_mutually_exclusive_group()
    group.add_argument("--r1", action="store_true")
    group.add_argument("--c08", action="store_true")
    group.add_argument("--inherited", action="store_true")
    group.add_argument("--risk", action="store_true")
    group.add_argument("--check", action="store_true")
    parser.add_argument("--case", action="append", default=[])
    args = parser.parse_args()
    selected = set(args.case)
    r1_cases = load(R1 / "mutate.py", "lot08cr1_mutations").CASES
    c08_cases = adapt(load(C08 / "mutate.py", "lot08c_mutations").CASES)
    assert len(r1_cases) == 24 and len(c08_cases) == 34
    if args.check:
        return (check(CASES, selected, "r2") | check(r1_cases, selected, "r1")
                | check(c08_cases, selected, "c08"))
    if args.r1:
        return campaign(args.platform, r1_cases, selected, "mutation-r1", "r1")
    if args.c08:
        return campaign(args.platform, c08_cases, selected, "mutation-c08", "c08")
    if args.inherited:
        return inherited_runner().execution(args.platform, selected)
    if args.risk:
        return inherited_runner().risk(args.platform)
    return campaign(args.platform, CASES, selected, "mutation-r2", "r2")


if __name__ == "__main__":
    sys.exit(main())
