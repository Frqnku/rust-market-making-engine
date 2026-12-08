"""Lot 08-C-R3 qualification for one platform (plan revision 6, correction R3-F1).

Runs every inherited step exactly as the Lot 08-C-R2 qualification does,
with the Lot 08-C-R2 scripts read from their directory (gate.py with the
approved lockfile replacements, the R2 coordinator model, the precedence and
attribution models): the inherited Lot 08 offline gate, Lot 08-B gateway
probes, Lot 08-B2 runtime and model, D1 regressions, Lot 08-B4 journal,
recovery and model, Lot 08-B3 audit probes, adapter, allocation,
coordinator, model, runtime and held-command steps, the campaign tests and
the R2 engine, attribution, allocation and advisory steps. Then the R3 step:

- r3-live: the live qualification tests (precondition gate, S1 price and
  order values, live classification, two-way order and fill reconciliation,
  window fill chain, funding requirement, coverage and verdict) and, since
  correction R3-F1, the field-by-field order comparison and the chain from
  raw venue messages through the real account session and parsers. The
  adapter's observed values are tested in the inherited c08-hyperliquid
  step.

Logs and fingerprints are written under this directory; earlier lots'
evidence is not modified.
Usage: qualify.py <platform> [--fingerprints]
"""
import argparse
import importlib.util
from pathlib import Path
import re
import sys

HERE = Path(__file__).resolve().parent
BENCH = HERE.parent
R2 = BENCH / "08-c-r2-funding-account-security"
sys.dont_write_bytecode = True


def load(path, name):
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


Q2 = load(R2 / "qualify.py", "lot08cr2_qualify")
C = Q2.C
# Probe logs and the fingerprints that read them live here.
C.HERE = HERE
BASE = C.BASE
LIB_TEST = C.LIB_TEST
RELEASE_TEST = Q2.RELEASE_TEST


class Runner(C.Runner):
    def record(self, label, code):
        self.status.append(f"{label} {code}")
        (self.output / "r3-summary.txt").write_text("\n".join(self.status) + "\n", encoding="utf-8")
        print(self.status[-1], flush=True)


def fingerprints(output, digest):
    Q2.fingerprints(output, digest)
    rows = [f"r3-live {line}" for line in BASE.test_names(output / "r3-live.log")]
    held = output / "c08-held.log"
    text = held.read_text(encoding="utf-8", errors="replace") if held.exists() else ""
    headers = re.findall(r"^READ-ONLY TESTNET ACCOUNT OBSERVATION PLAN \((.*)\)$", text, re.MULTILINE)
    rows.append(f"r3-held-plan-revision {' | '.join(headers) or 'missing'}")
    with (output / "fingerprints.txt").open("a", encoding="utf-8") as file:
        file.write("\n".join(rows) + "\n")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("platform")
    parser.add_argument("--fingerprints", action="store_true", help="recompute fingerprints from existing logs")
    parser.add_argument("--probes", action="store_true", help=argparse.SUPPRESS)
    args = parser.parse_args()
    output = HERE / args.platform
    output.mkdir(parents=True, exist_ok=True)
    if args.probes:
        return C.probes(args.platform)
    if args.fingerprints:
        fingerprints(output, BASE.environment(output))
        return 0
    digest = BASE.environment(output)
    runner = Runner(output)
    gate = output / "gate"
    py = sys.executable
    runner.run("inherited-gate", py, str(R2 / "gate.py"), args.platform, "--output", str(gate))
    runner.run("gateway-probes", py, str(BENCH / "08-b-execution-gateway/verify.py"), str(gate))
    runner.run("b2-runtime", *LIB_TEST, "execution_runtime::runtime_tests", "--", "--nocapture")
    runner.run("b2-model", py, str(C.B2 / "model.py"), str(output / "b2-runtime.log"))
    runner.run("b2-runtime-allocations", *RELEASE_TEST, "-p", "mm-app",
               "--test", "runtime_allocations", "--", "--nocapture")
    runner.run("d1-regressions", *LIB_TEST, "execution_journal::tests::refused_", "--", "--nocapture")
    runner.run("b4-journal", *LIB_TEST, "execution_journal::tests", "--", "--nocapture", "--test-threads=1")
    runner.run("b4-recovery", *LIB_TEST, C.RECOVERY, "--", "--nocapture", "--test-threads=1")
    model_input = output / "b4-model-input.log"
    model_input.write_bytes((output / "b4-journal.log").read_bytes() + (output / "b4-recovery.log").read_bytes())
    runner.run("b4-model", py, str(C.B4 / "model.py"), str(model_input))
    model_input.unlink()
    runner.run("b3-audit-probes", py, str(HERE / "qualify.py"), args.platform, "--probes")
    runner.run("c08-hyperliquid", "cargo", "test", "--offline", "--locked", "-p", "mm-hyperliquid", "--lib",
               "--", "--nocapture", "--test-threads=1")
    runner.run("c08-allocations", *RELEASE_TEST, "-p", "mm-hyperliquid",
               "--test", "private_allocations", "--", "--nocapture")
    runner.run("c08-coordinator", *LIB_TEST, "account_data", "--", "--nocapture", "--test-threads=1")
    runner.run("c08-model", py, str(R2 / "model.py"), str(output / "c08-coordinator.log"))
    runner.run("c08-runtime", *LIB_TEST, C.ACCOUNT, "--", "--nocapture", "--test-threads=1")
    C.held_commands(runner, output)
    runner.run("r1-observation", *LIB_TEST, "testnet_observation", "--", "--nocapture", "--test-threads=1")
    runner.run("r2-precedence", py, str(R2 / "precedence.py"), str(output / "c08-coordinator.log"))
    runner.run("r2-engine", "cargo", "test", "--offline", "--locked", "-p", "mm-engine",
               "--test", "r2_funding_attribution", "--test", "r2_attribution_trace",
               "--test", "r2_attribution_fence",
               "--", "--nocapture", "--test-threads=1")
    runner.run("r2-attribution-model", py, str(R2 / "attribution_model.py"), str(output / "r2-engine.log"))
    runner.run("r2-allocations", *RELEASE_TEST, "-p", "mm-app", "--test", "attribution_allocations",
               "--test", "restatement_allocations", "--", "--nocapture", "--test-threads=1")
    runner.run("r2-market-allocations", *RELEASE_TEST, "-p", "mm-hyperliquid", "--test", "allocations",
               "--", "--nocapture", "--test-threads=1")
    runner.run("r2-advisories", "cargo", "test", "--offline", "--locked", "-p", "mm-hyperliquid",
               "--test", "serde_json_advisories", "--", "--nocapture")
    runner.run("r3-live", *LIB_TEST, "testnet_observation::live::tests", "--", "--nocapture",
               "--test-threads=1")
    fingerprints(output, digest)
    gate_rows = (gate / "summary.txt").read_text().splitlines() if (gate / "summary.txt").exists() else []
    probe_rows = (gate / "08-b-summary.txt").read_text().splitlines() if (gate / "08-b-summary.txt").exists() else []
    failures = [row for row in runner.status + gate_rows + probe_rows if not row.endswith(" 0")]
    print(f"inherited checks {len(gate_rows)}, gateway probes {len(probe_rows)}, 08-C-R3 steps "
          f"{len(runner.status)}, failures {failures}")
    return int(bool(failures))


if __name__ == "__main__":
    sys.exit(main())
