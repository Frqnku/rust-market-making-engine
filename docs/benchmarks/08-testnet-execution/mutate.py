"""Run targeted Lot 08 mutations on a disposable source copy."""

import argparse
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
EXCHANGE = "crates/hyperliquid/src/exchange.rs"
NONCE = "crates/hyperliquid/src/nonce.rs"
STREAM = "crates/hyperliquid/src/account_stream.rs"
WAL = "crates/app/src/execution_journal.rs"
RUN = "crates/app/src/execution_scenario.rs"
RISK = "crates/engine/src/risk/permit.rs"
CRASH = "forced_process_termination"
MUTANTS = [
    ("mainnet_environment", EXCHANGE, '&& agent_source == "b"', '|| agent_source == "b"',
     "mm-hyperliquid", "refuses_environment_and_invalid_order_terms"),
    ("mainnet_signing_source", EXCHANGE, 'source: "b".into()', 'source: "a".into()',
     "mm-hyperliquid", "official_sdk_signing_vectors"),
    ("nonce_reuse", NONCE, "prior.checked_add(1)", "prior.checked_add(0)",
     "mm-hyperliquid", "regression_and_exhaustion_preserve_the_durable_floor"),
    ("obsolete_account_scope", STREAM, "scoped_user(message.user, self.user)?;",
     "let _ = (message.user, self.user);", "mm-hyperliquid",
     "wrong_account_or_missing_initial_snapshot_invalidates_continuity"),
    ("journal_ignores_sync_error", WAL, "    file.sync_record()\n",
     "    let _ = file.sync_record();\n    Ok(())\n",
     "mm-app", "partial_write_and_sync_failure_never_return_success"),
    ("skip_frame_crc", WAL, "if frame_crc(&header, &body) != read_u32(&crc) {",
     "if frame_crc(&header, &body) != read_u32(&crc) && next == u64::MAX {",
     "mm-app", "refuses_bad_version_sequence_length_crc_and_identity"),
    ("accept_incomplete_body", WAL, "Ok(0) => return Err(Error::Incomplete(sequence)),",
     "Ok(0) => return Ok(false),", "mm-app", "all_nonempty_frame_prefixes_refuse_reopen"),
    ("permit_deadline_equality", RISK, "if now >= grant.expires {",
     "if now > grant.expires {", "mm-app", "expired_prepared_intent_cannot_reach_the_fake_venue"),
    ("trust_foreign_receipt", RUN, "if !self.journal.recognizes(&commit, Kind::Intent) {",
     "if !self.journal.recognizes(&commit, Kind::Intent) && commit.sequence() == 0 {",
     "mm-app", "a_receipt_from_another_journal_cannot_authorize_handoff"),
    ("lose_unknown_on_replay", RUN, "coordinator.record_response(intent_sequence, intent.timeout()?)?;",
     "let _ = (intent_sequence, intent);", "mm-app", CRASH),
    ("lose_fill_on_replay", RUN, "            initialized = true;",
     "            if frame.kind == Kind::Fill { return Ok(()); }\n            initialized = true;",
     "mm-app", CRASH),
    ("lose_sticky_halt_on_replay", RUN, "            initialized = true;",
     "            if frame.kind == Kind::Halt { return Ok(()); }\n            initialized = true;",
     "mm-app", CRASH),
    ("automatic_startup_activation", RUN,
     "coordinator.record(Entry::Shutdown, Lane::Control)?;\n        Ok(coordinator)",
     "coordinator.record(Entry::Shutdown, Lane::Control)?;\n        coordinator.runtime.activation = true;\n        Ok(coordinator)",
     "mm-app", CRASH),
]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("platform")
    args = parser.parse_args()
    logs = HERE / "mutation" / args.platform
    logs.mkdir(parents=True, exist_ok=True)
    environment = dict(os.environ, CARGO_NET_OFFLINE="true")
    results = []
    with tempfile.TemporaryDirectory(prefix="mm-lot08-mutation-") as directory:
        work = Path(directory)
        shutil.copytree(REPO / "crates", work / "crates")
        for name in ("Cargo.toml", "Cargo.lock", "rust-toolchain.toml"):
            shutil.copyfile(REPO / name, work / name)
        for name, file, before, after, crate, test in MUTANTS:
            path = work / file
            original = path.read_text(encoding="utf-8")
            if before not in original:
                raise RuntimeError(f"mutation anchor missing: {name}")
            path.write_text(original.replace(before, after, 1), encoding="utf-8")
            try:
                result = subprocess.run(
                    ["cargo", "test", "--offline", "--locked", "-p", crate, "--lib", test],
                    cwd=work, env=environment, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                    check=False,
                )
            finally:
                path.write_text(original, encoding="utf-8")
            (logs / f"{name}.log").write_bytes(result.stdout)
            if result.returncode == 0:
                status = "SURVIVED"
            elif b"test result: FAILED" in result.stdout:
                status = "DETECTED"
            else:
                status = "INVALID"
            results.append(f"{name} {status}")
            print(results[-1], flush=True)
            (logs / "summary.txt").write_text("\n".join(results) + "\n", encoding="utf-8")
    return int(any(not row.endswith(" DETECTED") for row in results))


if __name__ == "__main__":
    raise SystemExit(main())
