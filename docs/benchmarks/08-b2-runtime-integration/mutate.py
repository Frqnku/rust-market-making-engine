"""Requalify inherited execution mutations and the new runtime mutations."""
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
CORE = "crates/app/src/execution_runtime.rs"
DRIVER = "crates/app/src/execution_runtime/driver.rs"
SCENARIO = "crates/app/src/execution_scenario.rs"
sys.dont_write_bytecode = True


def load(path, name):
    spec = importlib.util.spec_from_file_location(name, HERE.parent / path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def execution_cases():
    inherited = load("08-b-execution-gateway/mutate.py", "lot08b")
    for name, file, before, after, crate, test in inherited.mutations():
        if file == inherited.PRIOR.RUN and name != "settle_unknown_cancel":
            file = CORE
        if name == "signed_action_substitution":
            original = "&self\n                        .actions"
            before = before.replace(original, "&self\n                        .runtime\n                        .actions")
        yield name, file, before, after, crate, test
    yield ("expose_range_before_ack", DRIVER,
           "self.refill[slot] = Some(sequence);\n        Ok(false)",
           "self.refill[slot] = Some(sequence);\n        Ok(true)",
           "mm-app", "writer_observes_and_queues_emergency_while_storage_is_stalled")
    yield ("reuse_unused_client_range", "crates/engine/src/trading.rs",
           "self.orders.skip_identities_through(through);",
           "self.orders.skip_identities_through(through.saturating_sub(64));",
           "mm-app", "restart_burns_ranges_and_rebases_monotonic_time")
    yield ("reset_signer_floor", CORE,
           "Entry::Restart if self.legacy.is_none() => {",
           "Entry::Restart if self.legacy.is_none() => { self.nonce = None;",
           "mm-app", "restart_burns_ranges_and_rebases_monotonic_time")
    yield ("replay_loses_account_values", CORE,
           "Entry::Valuation { account } =>",
           "Entry::Valuation { account: _ } if sequence > 0 => None,\n            Entry::Valuation { account } =>",
           "mm-app", "runtime_reuses_configuration_and_replays_nonfixture_financial_inputs")
    yield ("skip_stale_async_permit", DRIVER,
           "return self.retire(now);\n            }\n            match &mut self.stage",
           "return Ok(());\n            }\n            match &mut self.stage",
           "mm-app", "writer_invalidates_at_each_asynchronous_boundary")
    yield ("share_protected_transport_slot", DRIVER,
           "lane != Lane::Control && self.pending[lane as usize].is_none()",
           "lane != Lane::Control && self.pending[0].is_none()",
           "mm-app", "protected_transport_acknowledges_emergency_with_ordinary_worker_blocked")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("platform")
    parser.add_argument("--risk", action="store_true")
    parser.add_argument("--check-anchors", action="store_true")
    args = parser.parse_args()
    if args.risk:
        risk = load("07-r1-risk-safety/mutate.py", "risk")
        sys.argv = [sys.argv[0], args.platform]
        return risk.BASE.main(risk.CASES, ("risk_recovery",), HERE / "inherited-risk")
    cases = list(execution_cases())
    assert len(cases) == 26
    for name, file, before, *rest in cases:
        assert before in (REPO / file).read_text(encoding="utf-8"), f"missing mutation anchor: {name}"
    if args.check_anchors:
        print(f"{len(cases)} mutation anchors")
        return 0
    logs = HERE / "mutation" / args.platform
    logs.mkdir(parents=True, exist_ok=True)
    env = dict(os.environ, CARGO_NET_OFFLINE="true", CARGO_INCREMENTAL="0")
    env.setdefault("CARGO_BUILD_JOBS", "4")
    rows = []
    with tempfile.TemporaryDirectory(prefix="mm-lot08b2-mutation-") as directory:
        root = Path(directory)
        env["CARGO_TARGET_DIR"] = str(root / "target")
        shutil.copytree(REPO / "crates", root / "crates")
        for file in ("Cargo.toml", "Cargo.lock", "rust-toolchain.toml"):
            shutil.copyfile(REPO / file, root / file)
        prefix = ["cargo", "test", "--offline", "--locked"]
        baseline = subprocess.run([*prefix, "-p", "mm-app", "--lib", "execution"],
                                  cwd=root, env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, check=False)
        (logs / "baseline.log").write_bytes(baseline.stdout)
        baseline.check_returncode()
        for name, file, before, after, crate, test in cases:
            path = root / file
            original = path.read_text(encoding="utf-8")
            path.write_text(original.replace(before, after, 1), encoding="utf-8")
            try:
                result = subprocess.run([*prefix, "-p", crate, "--lib", test],
                                        cwd=root, env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, check=False)
            finally:
                path.write_text(original, encoding="utf-8")
            (logs / f"{name}.log").write_bytes(result.stdout)
            status = "SURVIVED" if result.returncode == 0 else (
                "DETECTED" if b"test result: FAILED" in result.stdout else "INVALID")
            rows.append(f"{name} {status} {test}")
            print(rows[-1], flush=True)
            (logs / "summary.txt").write_text("\n".join(rows) + "\n", encoding="utf-8")
    return int(any(" DETECTED " not in row for row in rows))


if __name__ == "__main__":
    sys.exit(main())
