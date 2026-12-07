"""Lot 08-C-R2 qualification for one platform.

Runs every Lot 08-C-R1 step with the inherited scripts (offline gate through
gate.py, whose lockfile check also accepts the approved serde_json upgrade, with
workspace tests, oracles, determinism, WAL, crash and scenario checks; Lot
08-B gateway probes; Lot 08-B2 runtime and model; D1 regressions; Lot 08-B4
journal, recovery and model; Lot 08-B3 audit probes; adapter tests,
allocations, coordinator and seeded trace, runtime WAL, replay, fencing and
crash tests; held Testnet commands; campaign tests). The coordinator trace is
checked with the R2 model (model.py, here) instead of the Lot 08-C model,
whose funding and account-mode rules this lot replaced. Then the R2 steps:

- r2-precedence: each pre-R2 rule disagrees with the trace (precedence.py);
- r2-engine: attribution unit scenarios and the seeded venue simulation;
- r2-attribution-model: the independent attribution model and oracle;
- r2-allocations: attribution and restatement footprints (release), and the
  hyperliquid market-data allocation contract after the serde_json upgrade;
- r2-advisories: the serde_json advisory regression tests.

Absolute benchmarks are deferred to Lot 11; the targeted benchmarks of the
modified paths are in ab.py.
Usage: qualify.py <platform> [--fingerprints]
"""
import argparse
import importlib.util
from pathlib import Path
import re
import sys

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
BENCH = HERE.parent
C08 = BENCH / "08-c-private-data-reconciliation"
R1 = BENCH / "08-c-r1-active-account-observation"
sys.dont_write_bytecode = True


def load(path, name):
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


C = load(C08 / "qualify.py", "lot08c_qualify")
# Probe logs and the fingerprints that read them live here; earlier evidence
# is not modified.
C.HERE = HERE
BASE = C.BASE
LIB_TEST = C.LIB_TEST
RELEASE_TEST = ["cargo", "test", "--offline", "--locked", "--release"]


def unprefixed(path):
    """With --nocapture the first line a test prints follows `test name ... `.
    The Lot 08-C helper strips that prefix only before `c08_` lines; the R2
    tests print other first lines (`r2_`, allocation reports), so the prefix
    is stripped before any printed text that is not a test result."""
    if not path.exists():
        return []
    return [re.sub(r"^test \S+ \.\.\. (?!(ok|FAILED|ignored)$)", "", line)
            for line in path.read_text(encoding="utf-8", errors="replace").splitlines()]


# The Lot 08-C line selectors use this helper too; their patterns only match
# `c08_` lines, so their rows are unchanged.
C.unprefixed = unprefixed


class Runner(C.Runner):
    def record(self, label, code):
        self.status.append(f"{label} {code}")
        (self.output / "r2-summary.txt").write_text("\n".join(self.status) + "\n", encoding="utf-8")
        print(self.status[-1], flush=True)


def fingerprints(output, digest):
    C.fingerprints(output, digest)
    lines = C.c08_lines
    rows = [f"r1-observation {line}" for line in BASE.test_names(output / "r1-observation.log")]
    held = output / "c08-held.log"
    text = held.read_text(encoding="utf-8", errors="replace") if held.exists() else ""
    digests = re.findall(r"^plan digest: ([0-9a-f]{64})$", text, re.MULTILINE)
    rows.append(f"r2-held-plan-digest {' '.join(digests) or 'missing'}")
    rows += [f"r2-runtime {line}" for line in lines(output / "c08-runtime.log", r"^r2_")]
    rows += [f"r2-precedence {line}" for line in lines(output / "r2-precedence.log", r"^r2_precedence")]
    rows += [f"r2-engine {line}" for line in BASE.test_names(output / "r2-engine.log")]
    rows += [f"r2-engine {line}" for line in lines(output / "r2-engine.log",
                                                  r"^r2_timeline_(count|corrupt|unseen)")]
    trace = [line for line in unprefixed(output / "r2-engine.log") if line.startswith("r2_timeline seed=")]
    rows.append(f"r2-trace digest {BASE.sha256(chr(10).join(trace).encode())} lines={len(trace)}")
    rows += [f"r2-attribution-model {line}" for line in lines(output / "r2-attribution-model.log",
                                                              r"^r2_model")]
    rows += [f"r2-allocations {line}" for line in BASE.test_names(output / "r2-allocations.log")]
    rows += [f"r2-allocations {line}" for line in lines(output / "r2-allocations.log",
                                                       r"^(initialization:|phase [AB] |100 unattributed|live state|stale restatement|"
                                                       r"restatement n=|model n=|after restatement|oversized evidence)")]
    rows += [f"r2-market-allocations {line}" for line in BASE.test_names(output / "r2-market-allocations.log")]
    rows += [f"r2-advisories {line}" for line in BASE.test_names(output / "r2-advisories.log")]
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
    # The inherited Lot 08 gate, with its lockfile check accepting the approved
    # serde_json replacement (gate.py); every other check is unchanged.
    runner.run("inherited-gate", py, str(HERE / "gate.py"), args.platform, "--output", str(gate))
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
    runner.run("c08-model", py, str(HERE / "model.py"), str(output / "c08-coordinator.log"))
    runner.run("c08-runtime", *LIB_TEST, C.ACCOUNT, "--", "--nocapture", "--test-threads=1")
    C.held_commands(runner, output)
    runner.run("r1-observation", *LIB_TEST, "testnet_observation", "--", "--nocapture", "--test-threads=1")
    runner.run("r2-precedence", py, str(HERE / "precedence.py"), str(output / "c08-coordinator.log"))
    runner.run("r2-engine", "cargo", "test", "--offline", "--locked", "-p", "mm-engine",
               "--test", "r2_funding_attribution", "--test", "r2_attribution_trace",
               "--test", "r2_attribution_fence",
               "--", "--nocapture", "--test-threads=1")
    runner.run("r2-attribution-model", py, str(HERE / "attribution_model.py"), str(output / "r2-engine.log"))
    runner.run("r2-allocations", *RELEASE_TEST, "-p", "mm-app", "--test", "attribution_allocations",
               "--test", "restatement_allocations", "--", "--nocapture", "--test-threads=1")
    runner.run("r2-market-allocations", *RELEASE_TEST, "-p", "mm-hyperliquid", "--test", "allocations",
               "--", "--nocapture", "--test-threads=1")
    runner.run("r2-advisories", "cargo", "test", "--offline", "--locked", "-p", "mm-hyperliquid",
               "--test", "serde_json_advisories", "--", "--nocapture")
    fingerprints(output, digest)
    gate_rows = (gate / "summary.txt").read_text().splitlines() if (gate / "summary.txt").exists() else []
    probe_rows = (gate / "08-b-summary.txt").read_text().splitlines() if (gate / "08-b-summary.txt").exists() else []
    failures = [row for row in runner.status + gate_rows + probe_rows if not row.endswith(" 0")]
    print(f"inherited checks {len(gate_rows)}, gateway probes {len(probe_rows)}, 08-C-R2 steps "
          f"{len(runner.status)}, failures {failures}")
    return int(bool(failures))


if __name__ == "__main__":
    sys.exit(main())
