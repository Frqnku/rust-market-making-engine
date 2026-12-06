"""Lot 08-C mutation campaigns.

Default: the Lot 08-C targeted mutations. Each mutant runs the 08-C suite
on a scratch copy of the source: the mm-hyperliquid library tests, the
mm-app coordinator, trace and runtime account tests, then the independent
model (model.py) over the seeded trace those tests print. A mutant is
DETECTED when a selected test fails or the model reports a mismatch, and
INVALID when the mutated source does not compile. Compile failures never
count as detections.

`--inherited` reruns the 46 Lot 08-B2/B3/B4 execution mutations and
`--risk` the 35 Lot 07-R1 risk mutations with the Lot 08-B4 runner,
unchanged, writing their logs under this directory. The Lot 08-B4 evidence
is not modified.

Usage: mutate.py <platform> [--inherited | --risk | --check] [--case NAME ...]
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
sys.dont_write_bytecode = True

PRIVATE = "crates/hyperliquid/src/private.rs"
EVIDENCE = "crates/hyperliquid/src/evidence.rs"
INFO = "crates/hyperliquid/src/info.rs"
DATA = "crates/app/src/account_data.rs"
AUTHORIZATION = "crates/engine/src/trading/authorization.rs"

CASES = [
    # Evidence authority (specification 5).
    ("venue_observed_authoritative", AUTHORIZATION,
     "(HistoryProvenance::InternallyValidated | HistoryProvenance::VenueObserved, _) => {",
     "(HistoryProvenance::VenueObserved, _) => EvidenceAuthority::Authoritative,\n"
     "            (HistoryProvenance::InternallyValidated, _) => {"),
    ("candidate_simulated_provenance", EVIDENCE,
     "provenance: HistoryProvenance::VenueObserved,\n        position: snapshot.position,",
     "provenance: HistoryProvenance::SimulatedVenue,\n        position: snapshot.position,"),
    # Order status mapping (specification 4.1).
    ("trigger_status_supported", PRIVATE,
     '"triggered" => return Err(Fault::Unsupported(Unsupported::Trigger)),',
     '"triggered" => return Ok(OrderClass::Live),'),
    ("undocumented_status_releases_exposure", PRIVATE,
     "        .map(|index| OrderClass::Rejected(index as u8))\n"
     "        .ok_or(Fault::Unsupported(Unsupported::Status))",
     "        .map_or(Ok(OrderClass::Canceled(CancelCause::User)), |index| {\n"
     "            Ok(OrderClass::Rejected(index as u8))\n        })"),
    ("acknowledgement_reports_fill", PRIVATE,
     "(self.cumulative().atoms() > 0).then(|| report(ReportedStatus::Open)),",
     "Some(report(ReportedStatus::Filled)),"),
    ("foreign_session_order_adopted", PRIVATE,
     "            Ok(if scope.owns(client) {\n                Owner::Ours(client)\n"
     "            } else {\n                Owner::Foreign\n            })",
     "            Ok(Owner::Ours(client))"),
    ("off_lot_order_accepted", PRIVATE,
     "    if original.atoms() % scope.size_step_atoms != 0\n"
     "        || remaining.atoms() % scope.size_step_atoms != 0\n    {",
     "    if false {"),
    # Fill identity and fees (specification 4.2).
    ("execution_identity_tid_only", PRIVATE,
     "ExecutionId::new(((oid.get() as u128) << 64) | tid as u128)",
     "ExecutionId::new(tid as u128)"),
    ("liquidation_fill_accepted", PRIVATE,
     "    if wire.liquidation.is_some() {\n        return Err(Fault::Unsupported(Unsupported::Liquidation));",
     "    if false {\n        return Err(Fault::Unsupported(Unsupported::Liquidation));"),
    ("foreign_fee_token_accepted", PRIVATE,
     "if wire.fee_token != SETTLEMENT_TOKEN {",
     "if false {"),
    # Funding (specification 4.3).
    ("funding_sign_inverted", PRIVATE,
     "amount: Funding::from_atoms(signed_atoms(wire.usdc, 12)?),",
     "amount: Funding::from_atoms(-signed_atoms(wire.usdc, 12)?),"),
    ("pre_session_funding_forwarded", DATA,
     "if funding.time_ms >= self.config.session_start_ms =>",
     "if true =>"),
    # Account (specification 4.4).
    ("unsupported_account_mode_accepted", PRIVATE,
     '"default" | "disabled" => AccountMode::StandardInferred,',
     '"default" | "disabled" | "unifiedAccount" | "portfolioMargin" => AccountMode::StandardInferred,'),
    ("account_valid_with_foreign_positions", PRIVATE,
     "valid: mode == AccountMode::StandardInferred && self.foreign_positions == 0,",
     "valid: mode == AccountMode::StandardInferred,"),
    # Ledgers and pagination (specification 6).
    ("fill_conflict_accepted", EVIDENCE,
     "                Some(_) => Err(LedgerError::Conflict),\n"
     "                None if self.len() >= self.capacity => Err(LedgerError::Capacity),\n"
     "                None => {\n                    self.rows.insert(row.execution_id(), row);",
     "                Some(_) => Ok(Inserted::Duplicate),\n"
     "                None if self.len() >= self.capacity => Err(LedgerError::Capacity),\n"
     "                None => {\n                    self.rows.insert(row.execution_id(), row);"),
    ("fill_capacity_ignored", EVIDENCE,
     "                None if self.len() >= self.capacity => Err(LedgerError::Capacity),\n"
     "                None => {\n                    self.rows.insert(row.execution_id(), row);",
     "                None if false => Err(LedgerError::Capacity),\n"
     "                None => {\n                    self.rows.insert(row.execution_id(), row);"),
    ("exclusive_page_cursor", EVIDENCE,
     "self.cursor = last;",
     "self.cursor = last + 1;"),
    ("non_progressing_page_accepted", EVIDENCE,
     "        if last == self.cursor {\n            return self.fail(Incomplete::NonProgressing);\n        }\n",
     ""),
    ("fill_retention_ignored", EVIDENCE,
     ".is_some_and(|limit| distinct >= limit)",
     ".is_some_and(|_| false)"),
    ("full_page_treated_complete", EVIDENCE,
     "if times.len() < self.policy.page_limit {",
     "if times.len() <= self.policy.page_limit {"),
    ("page_budget_ignored", EVIDENCE,
     "if self.pages >= self.policy.max_pages {",
     "if false {"),
    ("tied_fills_ordered", EVIDENCE,
     "    if rows\n        .windows(2)",
     "    if false\n        && rows\n        .windows(2)"),
    ("unattributed_fill_omitted", EVIDENCE,
     "None => Err(HistoryGap::Unattributed(row.oid)),",
     "None => Err(HistoryGap::OrderingAmbiguous),"),
    # Request budget (specification 10).
    ("budget_never_refuses", INFO,
     "if next > self.per_window {",
     "if false {"),
    # Coordinator (specification 7 and 8).
    ("unstable_snapshot_accepted", DATA,
     "let stable = acquired.first == acquired.second",
     "let stable = true || acquired.first == acquired.second"),
    ("foreign_exposure_ignored", DATA,
     "            reasons = reasons.with(HoldReason::ForeignExposure);\n        }\n"
     "        if acquired.fill_window",
     "        }\n        if acquired.fill_window"),
    ("incomplete_history_accepted", DATA,
     "            reasons = reasons.with(HoldReason::HistoryIncomplete);\n        }\n"
     "        if !reasons.is_empty()",
     "        }\n        if !reasons.is_empty()"),
    ("unknown_placement_ignored", DATA,
     "StatusAnswer::Unknown => unknown = true,",
     "StatusAnswer::Unknown => {}"),
    ("stale_session_accepted", DATA,
     "if self.session.is_some_and(|old| session <= old) {",
     "if false {"),
    ("replayed_session_forgotten", DATA,
     "session: last.map(ObservationSession::new),",
     "session: last.and(None),"),
    ("overflow_keeps_continuity", DATA,
     "!matches!(self, Self::Disconnect)",
     "matches!(self, Self::Conflict)"),
    ("snapshot_fills_forwarded", DATA,
     "            Evidence::Fills {\n                snapshot: true,\n                rows,\n            } => {\n"
     "                self.counters.snapshot_rows += rows.len() as u64;\n            }\n"
     "            Evidence::Fills {\n                snapshot: false,",
     "            Evidence::Fills {\n                snapshot: _,"),
    ("journal_refusal_reported_verified", DATA,
     "            Err(error) if error.is_admission_refusal() => {\n"
     "                self.hold(HoldReasons::default().with(HoldReason::Journal));",
     "            Err(error) if error.is_admission_refusal() => {\n"
     "                self.stage = Stage::Verified;"),
    ("remaining_obligation_reported_verified", DATA,
     "if remaining.is_empty() {",
     "if true {"),
]

SUITE = (
    ("hyperliquid", ["cargo", "test", "--offline", "--locked", "-p", "mm-hyperliquid", "--lib"]),
    ("app", ["cargo", "test", "--offline", "--locked", "-p", "mm-app", "--lib", "--",
             "account_data", "execution_runtime::runtime_tests::account", "--nocapture",
             "--test-threads=1"]),
)


def environment(root):
    env = dict(os.environ, CARGO_NET_OFFLINE="true", CARGO_INCREMENTAL="0",
               CARGO_TARGET_DIR=str(root / "target"))
    env.setdefault("CARGO_BUILD_JOBS", "2")
    for profile in ("DEV", "TEST", "RELEASE", "BENCH"):
        env.setdefault(f"CARGO_PROFILE_{profile}_DEBUG", "0")
    return env


def check(selected):
    failures = 0
    for name, file, before, *_ in CASES:
        if selected and name not in selected:
            continue
        count = (REPO / file).read_text(encoding="utf-8").count(before)
        if count != 1:
            print(f"anchor {name} count={count}")
            failures += 1
    print(f"cases {len(CASES)} anchor_failures {failures}")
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
            model = subprocess.run([sys.executable, "-B", str(HERE / "model.py"), str(trace)],
                                   check=False, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
            trace.unlink()
            text += b"$ model.py\n" + model.stdout
            results["model"] = "match" if model.returncode == 0 else "mismatch"
    (logs / f"{name}.log").write_bytes(text)
    return results


def targeted(platform, selected):
    if check(selected):
        return 1
    logs = HERE / platform / "mutation-c08"
    logs.mkdir(parents=True, exist_ok=True)
    rows = []
    with tempfile.TemporaryDirectory(prefix="mm-c08-mutation-") as directory:
        root = Path(directory)
        env = environment(root)
        shutil.copytree(REPO / "crates", root / "crates", ignore=shutil.ignore_patterns("target"))
        for file in ("Cargo.toml", "Cargo.lock", "rust-toolchain.toml"):
            shutil.copyfile(REPO / file, root / file)
        baseline = suite(root, env, logs, "baseline")
        print(f"baseline {baseline}", flush=True)
        if baseline != {"hyperliquid": "pass", "app": "pass", "model": "match"}:
            return 1
        for name, file, before, after in CASES:
            if selected and name not in selected:
                continue
            path = root / file
            original = path.read_bytes()
            text = original.decode("utf-8")
            path.write_bytes(text.replace(before, after, 1).encode("utf-8"))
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
            rows.append(f"c08 {name} {status} {detail}")
            print(rows[-1], flush=True)
            (logs / "summary.txt").write_text("\n".join(rows) + "\n", encoding="utf-8")
    return int(any(" DETECTED " not in row for row in rows))


def inherited_runner():
    spec = importlib.util.spec_from_file_location(
        "lot08b4_mutations", BENCH / "08-b4-recovery-emergency-capacity/mutate.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    # Write the logs here; the Lot 08-B4 evidence stays unchanged.
    module.HERE = HERE
    return module


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("platform")
    group = parser.add_mutually_exclusive_group()
    group.add_argument("--inherited", action="store_true")
    group.add_argument("--risk", action="store_true")
    group.add_argument("--check", action="store_true")
    parser.add_argument("--case", action="append", default=[])
    args = parser.parse_args()
    if args.check:
        return check(set(args.case))
    if args.inherited:
        return inherited_runner().execution(args.platform, set(args.case))
    if args.risk:
        return inherited_runner().risk(args.platform)
    return targeted(args.platform, set(args.case))


if __name__ == "__main__":
    sys.exit(main())
