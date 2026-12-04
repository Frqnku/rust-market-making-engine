"""Compile each deliberately unsafe change and require a test assertion to fail."""

import argparse
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
PERMIT = "crates/engine/src/risk/permit.rs"
CHECKS = "crates/engine/src/risk/checks.rs"
MONITOR = "crates/engine/src/risk/monitor.rs"
ORDER = "crates/domain/src/order.rs"
AUTHORITY = "crates/engine/src/trading/authorization.rs"
TRADING = "crates/engine/src/trading.rs"
BOOK = "crates/engine/src/book.rs"
RISK = "crates/engine/src/risk.rs"

CASES = {
    "net-directional-exposure": [(CHECKS, ".checked_add_unsigned(orders.buy.quantity.atoms())",
        ".checked_add_unsigned(orders.buy.quantity.atoms().saturating_sub(orders.sell.quantity.atoms()))")],
    "discard-pending-cancel-reservation": [(ORDER, "pub const fn reserved(&self) -> Quantity {",
        "pub const fn reserved(&self) -> Quantity {\n        if self.cancel.is_some() { return Quantity::from_atoms(0); }")],
    "reuse-amendment-reservation-credit": [(ORDER, "if self.cancel.is_some() || self.amend.is_some() {",
        "if self.cancel.is_some() {")],
    "ignore-outstanding-permit": [(PERMIT, "if self.pending.is_some() {\n            return Err(Rejection::PermitPending);",
        "if false {\n            return Err(Rejection::PermitPending);")],
    "skip-quantity-limit": [(CHECKS, "if params.quantity > config.max_order_quantity {",
        "if params.quantity > config.max_order_quantity && false {")],
    "skip-order-notional-limit": [(CHECKS, "> config.max_order_notional\n",
        "> config.max_order_notional && false\n")],
    "allow-one-atom-position-over-limit": [(CHECKS, "after > bound && (!corrective || after > before)",
        "after > bound + 1 && (!corrective || after > before)")],
    "skip-handoff-generation": [
        (PERMIT, "if gate != grant.gate {", "if gate != grant.gate && false {"),
        (PERMIT, "if !grant.proposal.operation.is_cancel() && gate != grant.gate {",
         "if !grant.proposal.operation.is_cancel() && gate != grant.gate && false {"),
    ],
    "accept-stale-book-at-boundary": [(BOOK, "if age >= self.max_age", "if age > self.max_age")],
    "ignore-private-state": [(PERMIT, "        runtime.private_health(now)?;", "        let _ = runtime.private_health(now);")],
    "clear-unrelated-reasons": [(MONITOR,
        "RiskEvent::ResetManualHalt => self.sticky.set(RiskReason::ManualHalt, false),",
        "RiskEvent::ResetManualHalt => self.sticky = super::RiskReasons::default(),")],
    "automatically-clear-loss": [(MONITOR, "self.last_loss_breach = self.revision;\n            }",
        "self.last_loss_breach = self.revision;\n            } else if !breached { self.sticky.set(reason, false); }")],
    "retain-consumed-grant": [(PERMIT,
        "        self.pending = None;\n        if matches!(\n            disposition,\n            Disposition::Handoff | Disposition::PossibleHandoff\n        ) {",
        "        if !matches!(disposition, Disposition::Handoff | Disposition::PossibleHandoff) { self.pending = None; }\n        if matches!(disposition, Disposition::Handoff | Disposition::PossibleHandoff) {")],
    "accept-expired-permit": [(PERMIT, "if now >= grant.expires {", "if now > grant.expires {")],
    "ignore-action-mismatch": [(PERMIT, "expected.is_some_and(|expected| expected != grant.proposal)",
        "expected.is_some_and(|expected| expected == grant.proposal)")],
    "issue-without-journal-intent": [(PERMIT, "        self.journal.push(now, gate, Entry::Intent(grant));",
        "        // Lost journal acknowledgement.")],
    "issue-without-exposure-reservation": [(PERMIT, "        self.runtime.trade.commit_risk_request(prepared);",
        "        let _ = prepared;")],
    "release-uncertain-placement": [(ORDER, "next.status = OrderStatus::Unknown;",
        "next.terminate(OrderStatus::Rejected, Quantity::from_atoms(0));")],
    "release-uncertain-amendment": [(ORDER, "next.amend = Some(PendingAmend {\n                        state: RequestState::Uncertain,\n                        ..amend\n                    });",
        "next.amend = None;")],
    "starve-emergency-request-identity": [(TRADING,
        "fn risk_request_id(&self, emergency: bool) -> Result<RequestId, ProcessError> {\n        if emergency {",
        "fn risk_request_id(&self, emergency: bool) -> Result<RequestId, ProcessError> {\n        if emergency && false {")],
    "starve-emergency-journal": [(PERMIT, "(ActionClass::EmergencyCancellation, 3, 4)",
        "(ActionClass::EmergencyCancellation, 1, 4)")],
    "accept-simulated-venue-evidence": [(AUTHORITY,
        "(HistoryProvenance::SimulatedVenue, Self::Venue) => EvidenceAuthority::Inadmissible",
        "(HistoryProvenance::SimulatedVenue, Self::Venue) => EvidenceAuthority::Authoritative")],
    "allow-simulation-handoff-in-venue-mode": [(RISK,
        "if self.runtime.trade.mode() == ExecutionMode::Simulation {",
        "if self.runtime.trade.mode() == ExecutionMode::Simulation || true {")],
    "ignore-quote-halt": [(PERMIT, "if !runtime.sticky.is_empty() {", "if !runtime.sticky.is_empty() && false {")],
}


def main(cases=CASES, extra_tests=(), evidence_root=HERE):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("label")
    parser.add_argument("--output", type=Path)
    parser.add_argument("--case", action="append", choices=cases)
    args = parser.parse_args()
    output = args.output or evidence_root / "mutation" / args.label
    output.mkdir(parents=True, exist_ok=True)
    names = args.case or tuple(cases)
    summary = []
    with tempfile.TemporaryDirectory(prefix="mm-risk-mutation-") as directory:
        clone = Path(directory)
        shutil.copytree(REPO / "crates", clone / "crates")
        for name in ("Cargo.toml", "Cargo.lock", "rust-toolchain.toml"):
            shutil.copy2(REPO / name, clone)
        environment = dict(os.environ, CARGO_NET_OFFLINE="true")
        environment["CARGO_TARGET_DIR"] = str(clone / "target")
        environment.setdefault("CARGO_BUILD_JOBS", "4")
        command = ["cargo", "test", "--offline", "--locked", "-p", "mm-engine", "--lib",
                   "--test", "risk_integration", "--test", "risk_model", "--test", "risk_admission_oracle",
                   "--test", "r3_final_safety"]
        for test in extra_tests:
            command.extend(("--test", test))

        def run(log):
            result = subprocess.run(command, cwd=clone, env=environment, check=False,
                                    stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
            log.write_bytes(result.stdout)
            return result

        baseline = run(output / "unmodified.log")
        if baseline.returncode:
            raise SystemExit("unmodified mutation workspace failed")
        for name in names:
            originals = {}
            try:
                for relative, expression, replacement in cases[name]:
                    path = clone / relative
                    text = path.read_text(encoding="utf-8")
                    originals.setdefault(path, text)
                    if text.count(expression) != 1:
                        raise ValueError(f"{name} anchor count {text.count(expression)} in {path}")
                    path.write_text(text.replace(expression, replacement, 1), encoding="utf-8")
                result = run(output / f"{name}.log")
                if result.returncode == 0:
                    outcome = "SURVIVED"
                elif re.search(rb"^test result: FAILED", result.stdout, re.M) and b"panicked at" in result.stdout:
                    outcome = "DETECTED"
                else:
                    outcome = "INVALID"
            finally:
                for path, text in originals.items():
                    path.write_text(text, encoding="utf-8")
            summary.append(f"{name} {outcome}")
            print(summary[-1], flush=True)
            (output / "summary.txt").write_text("\n".join(summary) + "\n", encoding="utf-8")
    return int(any(not row.endswith(" DETECTED") for row in summary))


if __name__ == "__main__":
    raise SystemExit(main())
