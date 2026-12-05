"""Lot 08-B4 mutation campaigns on the final source.

Execution: the 26 Lot 08-B2 mutations and the Lot 08-B3 WAL prefix mutation,
then the Lot 08-B4 recovery, admission and halt mutations, reported as
separate groups. Risk: the 35 inherited Lot 07-R1 mutations, unchanged.

One inherited anchor moved with the B4 recovery path. The B2 mutation
`automatic_startup_activation` activates the runtime after the restart
record; B4 applies the same edit after `write_recovery`, the code that now
writes that record. A mutant counts as detected only when the selected tests
compile, run and report `test result: FAILED`; a compile failure is INVALID.

Usage: mutate.py <platform> [--risk] [--case NAME ...]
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
WAL = "crates/app/src/execution_journal.rs"
RUNTIME = "crates/app/src/execution_runtime.rs"
DRIVER = "crates/app/src/execution_runtime/driver.rs"
PERMIT = "crates/engine/src/risk/permit.rs"
RECOVERY = "execution_runtime::runtime_tests::recovery"
sys.dont_write_bytecode = True

ADAPTED = {
    "automatic_startup_activation": (
        RUNTIME,
        "coordinator.write_recovery(plan)?;\n        Ok(coordinator)",
        "coordinator.write_recovery(plan)?;\n        coordinator.runtime.activation = true;\n        Ok(coordinator)",
    ),
}

B3_CASES = [
    ("write_after_refused_append", WAL,
     "if result.is_err() {\n                        journal.faulted = true;",
     "if result.is_err() && false {\n                        journal.faulted = true;",
     "mm-app", "execution_journal::tests::refused_append_keeps_later_offers_out_of_the_file"),
]

B4_CASES = [
    # D3: protected capacity and admission accounting.
    ("general_control_uses_protected_floor", WAL,
     "let ceiling = if budget == Budget::Control {",
     "let ceiling = if false {",
     "mm-app", "execution_journal::tests::protected_floor_and_slot_exclude_general_control"),
    ("general_control_takes_protected_slot", WAL,
     "if matches!(budget, Budget::Control) && limit > 1 {",
     "if false && limit > 1 {",
     "mm-app", "execution_journal::tests::protected_floor_and_slot_exclude_general_control"),
    ("ordinary_admission_uses_emergency_lane", WAL,
     "            Self::Ordinary => Lane::Ordinary,\n            Self::Emergency => Lane::Emergency,",
     "            Self::Ordinary => Lane::Emergency,\n            Self::Emergency => Lane::Emergency,",
     "mm-app", "execution_journal::tests::ordinary_quota_refusal_is_recoverable_and_keeps_protected_lanes"),
    ("missing_follow_up_reservation", WAL,
     "for (budget, bytes) in parts.into_iter().flatten() {\n            self.ledger.reserve(budget, bytes)?;",
     "for (budget, bytes) in parts.into_iter().flatten().take(0) {\n            self.ledger.reserve(budget, bytes)?;",
     "mm-app", "execution_journal::tests::lifecycle"),
    ("premature_reservation_release", DRIVER,
     "self.release(lane, Part::Unsent)?;\n                            self.core.runtime.at = now;",
     "self.release(lane, Part::Unsent)?;\n                            self.release(lane, Part::Response)?;\n                            self.core.runtime.at = now;",
     "mm-app", f"{RECOVERY}::reserved_outcome_survives_ordinary_exhaustion_and_restart"),
    ("double_release", WAL,
     "self.ledger.unreserve(budget, bound)?;\n        reservation.parts[part as usize] = None;\n        Ok(())",
     "self.ledger.unreserve(budget, bound)?;\n        Ok(())",
     "mm-app", "execution_journal::tests::lifecycle_admission_is_all_or_nothing_and_reservations_are_owned"),
    ("ordinal_after_refused_admission", DRIVER,
     "            Error::Journal(error)\n        })?;\n        self.core.sequence = sequence;",
     "            self.core.sequence = sequence;\n            Error::Journal(error)\n        })?;\n        self.core.sequence = sequence;",
     "mm-app", f"{RECOVERY}::ordinary_quota_exhaustion_keeps_halt_emergency_and_restart"),
    ("ordinary_quota_faults_worker", DRIVER,
     "if !error.is_admission_refusal() {\n                self.fail_closed();",
     "if true {\n                self.fail_closed();",
     "mm-app", f"{RECOVERY}::ordinary_quota_exhaustion_keeps_halt_emergency_and_restart"),
    # D2: recovery capacity.
    ("outcome_reserve_not_granted", PERMIT,
     "self.journal.outcomes += 1;",
     "",
     "mm-app", f"{RECOVERY}::fact_exhaustion_keeps_outcome_reconstruction_and_restart_capacity"),
    ("recovery_record_before_acceptance", RUNTIME,
     "if restarts == 0 {\n            return Err(held(RecoveryHold::RestartReserve));",
     "if false {\n            return Err(held(RecoveryHold::RestartReserve));",
     "mm-app", f"{RECOVERY}::exhausted_restart_reserve_holds_without_journal_growth"),
    ("lost_concurrent_uncertainty_at_restart", RUNTIME,
     "in runtime.inflight.into_iter().flatten().enumerate()",
     "in runtime.inflight.into_iter().flatten().take(1).enumerate()",
     "mm-app", f"{RECOVERY}::restart_resolves_uncertain_lanes_after_fact_exhaustion"),
    ("lost_uncertainty_during_reconstruction", PERMIT,
     "self.runtime.replace_writer_authority(now);",
     """self.runtime.replace_writer_authority(now);
        let target = self.runtime.trade.orders().orders().find(|(_, order)| order.is_uncertain())
            .map(|(_, order)| (order.client_id(), order.filled()));
        if let Some((client_id, cumulative_filled)) = target {
            let _ = self.runtime.trade.process(&Input::Execution(crate::ExecutionEvent::CancelConfirmed {
                client_id, cumulative_filled, request_id: None,
            }));
        }""",
     "mm-app", f"{RECOVERY}::fact_exhaustion_keeps_outcome_reconstruction_and_restart_capacity"),
    ("emergency_budget_replenished_by_reconstruction", PERMIT,
     "self.remaining[0] = self.limits.facts;",
     "self.remaining[0] = self.limits.facts;\n        self.remaining[3] = self.limits.emergency_attempts;",
     "mm-app", f"{RECOVERY}::reconstruction_and_restart_renew_no_session_reserve"),
    ("emergency_budget_replenished_by_restart", PERMIT,
     "Reserve::Restart => self.restarts -= 1,",
     "Reserve::Restart => {\n                self.restarts -= 1;\n                self.remaining[3] = self.limits.emergency_attempts;\n            }",
     "mm-app", f"{RECOVERY}::reconstruction_and_restart_renew_no_session_reserve"),
    ("restart_reserve_renewed_by_reconstruction", PERMIT,
     "self.segment_owned = 0;\n        self.fact_fault = false;",
     "self.segment_owned = 0;\n        self.fact_fault = false;\n        self.restarts = self.limits.restarts;",
     "mm-app", f"{RECOVERY}::reconstruction_and_restart_renew_no_session_reserve"),
    # D4: manual halt durability.
    ("premature_durable_halt", DRIVER,
     "self.halt = HaltDurability::PersistencePending(self.core.sequence);",
     "self.halt = HaltDurability::Durable(self.core.sequence);",
     "mm-app", f"{RECOVERY}::manual_halt_is_durable_only_after_its_receipt"),
    ("halt_latch_applied_late", DRIVER,
     "self.core.runtime.activation = false;\n        self.core.runtime.manual_hold = true;",
     "self.core.runtime.activation = false;",
     "mm-app", f"{RECOVERY}::backpressured_halt_is_applied_and_later_persisted"),
    ("failed_halt_reported_pending", DRIVER,
     "        if matches!(\n            self.halt,\n            HaltDurability::AppliedUnqueued",
     "        if false && matches!(\n            self.halt,\n            HaltDurability::AppliedUnqueued",
     "mm-app", f"{RECOVERY}::failed_halt_persistence_keeps_the_process_held"),
    ("halt_latch_lost_on_replay", RUNTIME,
     "self.manual_hold = true;\n                self.last_halt = Some(sequence);",
     "self.last_halt = Some(sequence);",
     "mm-app", f"{RECOVERY}::durable_halt_survives_restart_until_explicit_reset"),
]

# Evaluated and classified equivalent, therefore not executed. Removing the
# reset guard for an unqueued or failed halt changes no outcome. An unqueued
# halt means every control slot is occupied, so the general-control reset is
# refused with `Backpressure`; once a slot frees, `flush_halt` queues the halt
# before the reset. A failed halt has already failed admission, so the reset
# is refused with `Faulted`. The guard is kept as an explicit precondition.
EQUIVALENT = [
    ("reset_with_unqueued_halt", DRIVER,
     "if matches!(input, RiskEvent::ResetManualHalt)\n            && matches!(",
     "if false\n            && matches!("),
]


def load(path, name):
    spec = importlib.util.spec_from_file_location(name, BENCH / path)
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


def execution_cases():
    inherited = []
    for case in load("08-b2-runtime-integration/mutate.py", "lot08b2").execution_cases():
        name, file, before, after, crate, test = case
        if name in ADAPTED:
            file, before, after = ADAPTED[name]
        inherited.append((name, file, before, after, crate, test))
    assert len(inherited) == 26
    return ([("b2", case) for case in inherited] + [("b3", case) for case in B3_CASES]
            + [("b4", case) for case in B4_CASES])


def execution(platform, selected):
    cases = [(group, case) for group, case in execution_cases()
             if not selected or case[0] in selected]
    for _, (name, file, before, *_rest) in cases:
        count = (REPO / file).read_text(encoding="utf-8").count(before)
        assert count >= 1, f"missing anchor: {name}"
    logs = HERE / platform / "mutation-execution"
    logs.mkdir(parents=True, exist_ok=True)
    rows = []
    with tempfile.TemporaryDirectory(prefix="mm-b4-mutation-") as directory:
        root = Path(directory)
        env = environment(root)
        shutil.copytree(REPO / "crates", root / "crates", ignore=shutil.ignore_patterns("target"))
        for file in ("Cargo.toml", "Cargo.lock", "rust-toolchain.toml"):
            shutil.copyfile(REPO / file, root / file)
        prefix = ["cargo", "test", "--offline", "--locked"]
        baseline = subprocess.run([*prefix, "-p", "mm-app", "--lib", "execution"], cwd=root, env=env,
                                  stdout=subprocess.PIPE, stderr=subprocess.STDOUT, check=False)
        (logs / "baseline.log").write_bytes(baseline.stdout)
        baseline.check_returncode()
        for group, (name, file, before, after, crate, test) in cases:
            path = root / file
            original = path.read_text(encoding="utf-8")
            path.write_text(original.replace(before, after, 1), encoding="utf-8")
            try:
                result = subprocess.run([*prefix, "-p", crate, "--lib", test], cwd=root, env=env,
                                        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, check=False)
            finally:
                path.write_text(original, encoding="utf-8")
            (logs / f"{name}.log").write_bytes(result.stdout)
            if result.returncode == 0:
                status = "SURVIVED"
            elif b"test result: FAILED" in result.stdout:
                status = "DETECTED"
            else:
                status = "INVALID"
            rows.append(f"{group} {name} {status} {test}")
            print(rows[-1], flush=True)
            (logs / "summary.txt").write_text("\n".join(rows) + "\n", encoding="utf-8")
    return int(any(" DETECTED " not in row for row in rows))


def risk(platform):
    lot07r1 = load("07-r1-risk-safety/mutate.py", "lot07r1")
    assert len(lot07r1.CASES) == 35
    output = HERE / platform / "mutation-risk"
    sys.argv = [sys.argv[0], platform, "--output", str(output)]
    return lot07r1.BASE.main(lot07r1.CASES, ("risk_recovery",), HERE)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("platform")
    parser.add_argument("--risk", action="store_true")
    parser.add_argument("--case", action="append", default=[])
    args = parser.parse_args()
    return risk(args.platform) if args.risk else execution(args.platform, set(args.case))


if __name__ == "__main__":
    sys.exit(main())
