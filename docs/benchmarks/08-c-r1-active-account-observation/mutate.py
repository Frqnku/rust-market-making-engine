"""Lot 08-C-R1 mutation campaigns.

Default: the Lot 08-C-R1 targeted mutations. Each mutant runs the R1 suite
on a scratch copy of the source: the mm-hyperliquid library tests; the
mm-app coordinator, trace, runtime account and campaign tests; then the
independent Lot 08-C model over the seeded trace those tests print. A
mutant is DETECTED when a selected test fails or the model reports a
mismatch, and INVALID when the mutated source does not compile. Compile
failures never count as detections.

`--c08` reruns the 34 Lot 08-C targeted mutations with the R1 suite (the
history attribution order changed in this lot). `--inherited` reruns the 46
Lot 08-B2/B3/B4 execution mutations and `--risk` the 35 Lot 07-R1 risk
mutations with the Lot 08-B4 runner, unchanged. Logs are written under this
directory; earlier lots' evidence is not modified.

Usage: mutate.py <platform> [--c08 | --inherited | --risk | --check] [--case NAME ...]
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
C08 = BENCH / "08-c-private-data-reconciliation"
sys.dont_write_bytecode = True

STREAM = "crates/hyperliquid/src/account_stream.rs"
DETAIL = "crates/hyperliquid/src/detail.rs"
EVIDENCE = "crates/hyperliquid/src/evidence.rs"
INFO = "crates/hyperliquid/src/info.rs"
AUDIT = "crates/app/src/testnet_observation/audit.rs"
CAMPAIGN = "crates/app/src/testnet_observation.rs"

CASES = [
    # F1: attribution before ordering (specification 6).
    ("ordering_before_attribution", EVIDENCE,
     "    rows.sort_by_key(|row| (row.time_ms, row.oid.get(), row.tid));\n    let executions = rows\n",
     "    rows.sort_by_key(|row| (row.time_ms, row.oid.get(), row.tid));\n"
     "    if rows.windows(2).any(|pair| pair[0].time_ms == pair[1].time_ms) {\n"
     "        return Err(HistoryGap::OrderingAmbiguous);\n    }\n    let executions = rows\n"),
    # Account stream: control messages and the heartbeat fault.
    ("heartbeat_reported_as_deadline", STREAM,
     "Err(_) if self.pong_deadline.is_some() => Err(StreamError::Heartbeat),",
     "Err(_) if self.pong_deadline.is_some() => Err(StreamError::Deadline),"),
    ("acknowledgement_not_counted", STREAM,
     "                self.control.acknowledgements += 1;\n", ""),
    ("ping_not_counted", STREAM,
     "        self.control.pings_sent += 1;\n", ""),
    # Report-only order decoding.
    ("detail_trigger_undocumented", DETAIL,
     '        if status == "triggered" {\n            return Self::Triggered;\n        }\n', ""),
    ("detail_status_identity_unchecked", DETAIL,
     "if row.oid != oid {", "if false {"),
    ("detail_foreign_session_adopted", DETAIL,
     "Some(Ok(client)) if scope.owns(client) => Owner::Ours(client),",
     "Some(Ok(client)) => Owner::Ours(client),"),
    ("status_by_oid_sent_as_cloid", INFO,
     '"type": "orderStatus", "user": user, "oid": oid.get()',
     '"type": "orderStatus", "user": user, "oid": format!("0x{:032x}", oid.get())'),
    # Venue-consistency audit.
    ("pnl_tolerance_ignored", AUDIT,
     "Some(difference.abs() <= tolerance.checked_mul(denominator)?)",
     "Some(difference.abs() >= 0 || tolerance > denominator)"),
    ("average_cost_direction_fixed", AUDIT,
     "let direction = self.position.signum();", "let direction: i128 = 1;"),
    ("chain_ignores_start_positions", AUDIT,
     ".position(|row| row.start_position.atoms() == position)", ".position(|_| true)"),
    ("funding_position_unchecked", AUDIT,
     ".filter(|entry| entry.chain_position != Some(entry.row.position.atoms()))",
     ".filter(|entry| entry.chain_position.is_none())"),
    ("snapshot_payload_unchecked", AUDIT,
     "Some(found) if **found == *row => matched += 1,", "Some(_) => matched += 1,"),
    ("history_start_unchecked", AUDIT,
     "pass_if(early_fills == 0 && early_funding == 0),", "pass_if(early_funding == 0),"),
    ("status_history_rank_ignored", AUDIT,
     "VenueStatus::Documented { class, .. } => u8::from(class.is_terminal()),",
     "VenueStatus::Documented { .. } => 0,"),
    ("incoherent_status_history_accepted", AUDIT,
     "let coherent = terminal.len() <= 1", "let coherent = true || terminal.len() <= 1"),
    ("order_status_disagreement_ignored", AUDIT,
     "pass_if(agreed == checked)", "pass_if(agreed <= checked)"),
    ("fee_rate_spread_ignored", AUDIT,
     "high - low <= FEE_RATE_TOLERANCE", "low <= high"),
    ("engine_rows_ignored", AUDIT,
     "pass_if(engine_orders == 0 && engine_fills == 0 && input.stream_engine_rows == 0),",
     "pass_if(input.stream_engine_rows == 0),"),
    ("funding_attributed_to_engine", AUDIT,
     "let foreign_position = row.position.atoms() != 0",
     "let foreign_position = row.position.atoms() == i128::MIN"),
    ("window_change_accepted", AUDIT,
     "stability.live_financial_rows > 0", "stability.live_financial_rows == 0"),
    # Campaign classification and plan.
    ("boundary_rows_live", CAMPAIGN,
     "} else if time_ms > connected_ms.saturating_add(BOUNDARY_MS) {",
     "} else if time_ms >= connected_ms {"),
    ("control_delta_cumulative", CAMPAIGN,
     "pongs: later.pongs - earlier.pongs,", "pongs: later.pongs,"),
    ("plan_window_described_as_deadline", CAMPAIGN,
     '"observation window: fixed {} ms', '"observation window: up to {} ms'),
]

SUITE = (
    ("hyperliquid", ["cargo", "test", "--offline", "--locked", "-p", "mm-hyperliquid", "--lib"]),
    ("app", ["cargo", "test", "--offline", "--locked", "-p", "mm-app", "--lib", "--",
             "account_data", "execution_runtime::runtime_tests::account", "testnet_observation",
             "--nocapture", "--test-threads=1"]),
)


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


def check(cases, selected):
    failures = 0
    for name, file, before, *_ in cases:
        if selected and name not in selected:
            continue
        count = (REPO / file).read_text(encoding="utf-8").count(before)
        if count != 1:
            print(f"anchor {name} count={count}")
            failures += 1
    print(f"cases {len(cases)} anchor_failures {failures}")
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
        if label == "app" and results[label] != "invalid":
            trace = logs / f"{name}.trace.log"
            trace.write_bytes(process.stdout)
            model = subprocess.run([sys.executable, "-B", str(C08 / "model.py"), str(trace)],
                                   check=False, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
            trace.unlink()
            text += b"$ model.py\n" + model.stdout
            results["model"] = "match" if model.returncode == 0 else "mismatch"
    (logs / f"{name}.log").write_bytes(text)
    return results


def campaign(platform, cases, selected, group, prefix):
    if check(cases, selected):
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
        if baseline != {"hyperliquid": "pass", "app": "pass", "model": "match"}:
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
            elif "fail" in results.values() or results.get("model") == "mismatch":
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
    group.add_argument("--c08", action="store_true")
    group.add_argument("--inherited", action="store_true")
    group.add_argument("--risk", action="store_true")
    group.add_argument("--check", action="store_true")
    parser.add_argument("--case", action="append", default=[])
    args = parser.parse_args()
    selected = set(args.case)
    c08_cases = load(C08 / "mutate.py", "lot08c_mutations").CASES
    if args.check:
        return check(CASES, selected) | check(c08_cases, selected)
    if args.c08:
        return campaign(args.platform, c08_cases, selected, "mutation-c08", "c08")
    if args.inherited:
        return inherited_runner().execution(args.platform, selected)
    if args.risk:
        return inherited_runner().risk(args.platform)
    return campaign(args.platform, CASES, selected, "mutation-r1", "r1")


if __name__ == "__main__":
    sys.exit(main())
