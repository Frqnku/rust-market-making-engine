"""Run the original 24 risk mutations plus the 11 recovery mutations."""

import importlib.util
from pathlib import Path
import sys

HERE = Path(__file__).resolve().parent
SPEC = importlib.util.spec_from_file_location("lot07_mutations", HERE.parent / "07-risk-management/mutate.py")
BASE = importlib.util.module_from_spec(SPEC)
sys.dont_write_bytecode = True
SPEC.loader.exec_module(BASE)
MONITOR, PERMIT, ORDER = BASE.MONITOR, BASE.PERMIT, BASE.ORDER

CASES = BASE.CASES | {
    "clear-queue-fault-during-replacement": [
        (MONITOR, "self.reconstruction_required = false;",
         "self.reconstruction_required = false; self.sticky.set(RiskReason::QueueFault, false);"),
    ],
    "clear-journal-fault-during-replacement": [
        (MONITOR, "self.reconstruction_required = false;",
         "self.reconstruction_required = false; self.sticky.set(RiskReason::FactJournalFault, false);"),
    ],
    "accept-obsolete-restatement-envelope": [
        (MONITOR, "&& !self.accepts_private(*session)",
         "&& !self.accepts_private(*session) && !matches!(input, crate::Input::Restate(_))"),
    ],
    "accept-old-permit-after-replacement": [
        (PERMIT, "Arc::ptr_eq(&self.identity, &permit.identity) && permit.intent == grant.intent",
         "(Arc::ptr_eq(&self.identity, &permit.identity) && permit.intent == grant.intent) || self.journal.writer_epoch > 0"),
    ],
    "lose-loss-halt-on-replacement": [
        (MONITOR, "self.reconstruction_required = false;",
         "self.reconstruction_required = false; self.sticky.set(RiskReason::MarkedLoss, false);"),
    ],
    "release-uncertain-order-on-replacement": [
        (PERMIT, "self.runtime.replace_writer_authority(now);",
         """self.runtime.replace_writer_authority(now);
        let target = self.runtime.trade.orders().orders().find(|(_, order)| order.is_uncertain())
            .map(|(_, order)| (order.client_id(), order.filled()));
        if let Some((client_id, cumulative_filled)) = target {
            let _ = self.runtime.trade.process(&Input::Execution(crate::ExecutionEvent::CancelConfirmed {
                client_id, cumulative_filled, request_id: None,
            }));
        }"""),
    ],
    "allow-repeated-retirement": [
        (PERMIT, "self.pending = None;\n        if matches!(\n            disposition,\n            Disposition::Handoff | Disposition::PossibleHandoff\n        ) {",
         "if matches!(disposition, Disposition::Handoff | Disposition::PossibleHandoff) { self.pending = None; }\n        if matches!(disposition, Disposition::Handoff | Disposition::PossibleHandoff) {"),
    ],
    "accept-expired-cancellation": [
        (PERMIT, "if now >= grant.expires {",
         "if now >= grant.expires && !grant.proposal.operation.is_cancel() {"),
    ],
    "omit-terminal-journal-record": [
        (PERMIT, """        self.journal.push(
            now,
            gate,
            Entry::Finish {
                intent: grant.intent,
                disposition,
            },
        );""", "        let _ = gate;"),
    ],
    "ordinary-cancel-consumes-emergency-lane": [
        (PERMIT, "(ActionClass::Cancellation, 2, 3)", "(ActionClass::Cancellation, 3, 4)"),
    ],
    "understate-uncertain-amendment-notional": [
        (ORDER, "self.reservation_price.max(amend.price)\n        });",
         """if amend.state == RequestState::Uncertain {
                self.reservation_price
            } else {
                self.reservation_price.max(amend.price)
            }
        });"""),
    ],
}

if __name__ == "__main__":
    raise SystemExit(BASE.main(CASES, ("risk_recovery",), HERE))
