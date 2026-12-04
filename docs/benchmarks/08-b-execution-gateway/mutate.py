"""Run inherited and added execution mutations in a disposable source copy."""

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
sys.dont_write_bytecode = True
SPEC = importlib.util.spec_from_file_location("prior", HERE.parent / "08-testnet-execution/mutate.py")
PRIOR = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(PRIOR)


def mutations():
    for name, file, before, after, crate, test in PRIOR.MUTANTS:
        if name == "automatic_startup_activation":
            before, after = before.replace("Entry::Shutdown", "Entry::Restart"), after.replace("Entry::Shutdown", "Entry::Restart")
        yield name, file, before, after, crate, test
    yield ("receipt_ignores_body", PRIOR.WAL, "&& *self.body == *body", "&& (self.body.len() == body.len())",
           "mm-app", "worker_receipt_binds_exact_bytes_and_dropped_ack_still_replays")
    yield ("omit_revalidation_after_marker", PRIOR.RISK,
           "let (result, gate) = self.check_handoff(grant, Some(expected), now);",
           "let (_, gate) = self.check_handoff(grant, Some(expected), now);\n        let result: Result<(), Rejection> = Ok(());",
           "mm-app", "durable_marker_does_not_authorize_after_market_revocation")
    yield ("signed_action_substitution", PRIOR.RUN,
           "&self\n                        .actions\n                        .from_prepared(self.runtime.risk.prepared_execution(permit)?)?,",
           "{ let _ = permit; &action },",
           "mm-app", "matching_marker_cannot_authorize_different_order_terms")
    yield ("wrong_signer_same_digest", PRIOR.RUN, "&& signed.signer().bytes() == signing.signer",
           "&& signed.signer().bytes().len() == signing.signer.len()",
           "mm-app", "another_signer_cannot_use_the_same_action_digest")
    yield ("lose_durable_restatement", PRIOR.RUN, "if frame.kind != event.entry.kind() {",
           "if matches!(event.entry, Entry::RestatementCommit { .. }) { return Ok(()); }\n            if frame.kind != event.entry.kind() {",
           "mm-app", "restatement_is_replayed_only_after_its_commit_record")
    yield ("settle_unknown_cancel", PRIOR.RUN, "            intent.timeout()\n        } else {",
           "            if matches!(intent.command, Command::Cancel { .. }) { return Ok(fact); }\n            intent.timeout()\n        } else {",
           "mm-app", "execution_scenario_matches_transcript")
    yield ("overfill_ordinary_transport_queue", "crates/hyperliquid/src/signed_transport.rs",
           "mpsc::sync_channel::<Work<T, R>>(1)", "mpsc::sync_channel::<Work<T, R>>(2)",
           "mm-hyperliquid", "emergency_queue_proceeds_while_ordinary_transport_is_saturated")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("platform")
    parser.add_argument("--added-only", action="store_true")
    args = parser.parse_args()
    logs = HERE / "mutation" / args.platform
    logs.mkdir(parents=True, exist_ok=True)
    env = dict(os.environ, CARGO_NET_OFFLINE="true", CARGO_INCREMENTAL="0")
    results = []
    with tempfile.TemporaryDirectory(prefix="mm-lot08b-mutation-") as temporary:
        root = Path(temporary)
        env["CARGO_TARGET_DIR"] = str(root / "target")
        shutil.copytree(REPO / "crates", root / "crates")
        for name in ("Cargo.toml", "Cargo.lock", "rust-toolchain.toml"):
            shutil.copyfile(REPO / name, root / name)
        baseline = subprocess.run(["cargo", "test", "--locked", "--offline", "-p", "mm-app", "--lib", "execution"],
                                  cwd=root, env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, check=False)
        (logs / "unmodified.log").write_bytes(baseline.stdout)
        baseline.check_returncode()
        for index, (name, file, before, after, crate, test) in enumerate(mutations()):
            if args.added_only and index < len(PRIOR.MUTANTS):
                continue
            path = root / file
            original = path.read_text(encoding="utf-8")
            if before not in original:
                raise ValueError(f"missing mutation anchor: {name}")
            path.write_text(original.replace(before, after, 1), encoding="utf-8")
            try:
                process = subprocess.run(["cargo", "test", "--locked", "--offline", "-p", crate, "--lib", test],
                                         cwd=root, env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, check=False)
            finally:
                path.write_text(original, encoding="utf-8")
            (logs / f"{name}.log").write_bytes(process.stdout)
            if process.returncode == 0:
                verdict = "SURVIVED"
            elif b"test result: FAILED" in process.stdout:
                verdict = "DETECTED"
            else:
                verdict = "INVALID"
            results.append(f"{name} {verdict} {test}")
            (logs / "summary.txt").write_text("\n".join(results) + "\n", encoding="utf-8")
            print(results[-1], flush=True)
    return int(any(" DETECTED " not in row for row in results))


if __name__ == "__main__":
    sys.exit(main())
