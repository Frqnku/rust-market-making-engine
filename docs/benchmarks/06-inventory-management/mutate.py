#!/usr/bin/env python3
"""Targeted mutations. Production files are changed only in a temporary copy."""
import argparse
import os
import shutil
import subprocess
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
ENGINE = "crates/engine/src"
DOMAIN = "crates/domain/src"

# Each edit must match exactly once. A compile error never counts as a kill.
MUTANTS = [
    ("net_buy_exposure", f"{ENGINE}/orders.rs",
     "checked_add_unsigned(self.reserved_buy.atoms())",
     "checked_add_unsigned(self.reserved_buy.atoms().saturating_sub(self.reserved_sell.atoms()))", "inventory_oracle"),
    ("invert_short_projection", f"{ENGINE}/orders.rs",
     "checked_sub_unsigned(self.reserved_sell.atoms())",
     "checked_add_unsigned(self.reserved_sell.atoms())", "inventory_oracle"),
    ("hide_projection_overflow", f"{ENGINE}/inventory.rs",
     "(exposure.maximum_position(), exposure.minimum_position())",
     "(exposure.maximum_position().or(Some(i128::MAX)), exposure.minimum_position())", "inventory_oracle"),
    ("breach_at_equality", f"{ENGINE}/inventory.rs",
     "distance > width,", "distance >= width,", "inventory_oracle"),
    ("skip_critical_hysteresis", f"{ENGINE}/inventory.rs",
     "utilization.at_least(t.critical_exit)", "utilization.at_least(t.critical_enter)", "inventory_oracle"),
    ("omit_signed_price_ceiling", f"{ENGINE}/inventory/policy.rs",
     "ceil_atoms: -(-numerator).div_euclid(scale)", "ceil_atoms: numerator.div_euclid(scale)", "inventory_oracle"),
    ("ignore_capacity_in_sizing", f"{ENGINE}/inventory/policy.rs",
     "scaled.min(u128::from(self.maximum_remaining(side, amendment_credit)))",
     "scaled.min(if self.limits.get(side).cancel { 0 } else { u128::from(q.maximum.atoms()) })",
     "inventory_oracle"),
    ("release_pending_cancel", f"{DOMAIN}/order.rs",
     "pub const fn reserved(&self) -> Quantity {\n",
     "pub const fn reserved(&self) -> Quantity {\n        if self.pending_cancel().is_some() { return Quantity::from_atoms(0); }\n",
     "inventory_integration"),
    ("drop_pending_amend_reservation", f"{DOMAIN}/order.rs",
     "let ceiling = self.ceiling().atoms();", "let ceiling = self.quantity().atoms();", "order_position_model"),
    ("deny_partial_amendment_credit", f"{ENGINE}/pricing/repricing.rs",
     "order.filled() >= order.reported()", "order.filled() == order.reported()", "inventory_integration"),
    ("stack_during_cancel", f"{ENGINE}/pricing/repricing.rs",
     "if let Some(canceling) = orders.canceling {", "if let Some(canceling) = orders.canceling.filter(|_| false) {",
     "inventory_integration"),
    ("use_stale_size_coefficient", f"{ENGINE}/pricing/strategy.rs",
     "if size == cached_size {", "if size == cached_size || !size.is_zero() {", "inventory_integration"),
    ("skip_inventory_block", f"{ENGINE}/inventory.rs",
     "Some(block) => Err(InventoryError::TradingBlocked(block)),",
     "Some(_) => Ok(InventorySizing::new(self.config, state)),", "inventory_integration"),
    ("use_right_endpoint_in_time_integral", f"{ENGINE}/inventory/analytics.rs",
     "let area = previous", "let area = magnitude", "inventory_oracle"),
    ("tolerate_strict_size_excess", f"{ENGINE}/pricing/repricing.rs",
     "let reason = if exceeds_inventory {",
     "let reason = if exceeds_inventory && size > tolerance {", "inventory_integration"),
    ("amend_credit_includes_applied_executions", f"{ENGINE}/pricing/repricing.rs",
     "Some((order.client_id(), order.reserved()))",
     "Some((order.client_id(), order.quantity()))", "inventory_integration"),
    ("reuse_credit_with_multiple_orders", f"{ENGINE}/pricing/repricing.rs",
     "self.candidates == 1", "self.candidates >= 1", "inventory_integration"),
    ("reuse_credit_while_canceling", f"{ENGINE}/pricing/repricing.rs",
     "&& self.canceling.is_none()", "&& self.canceling.is_none_or(|_| true)", "inventory_integration"),
    ("count_worsening_orders_as_unwind_room", f"{ENGINE}/inventory/policy.rs",
     "capacity(projected, stop, side)",
     "capacity(projected, stop, side).saturating_add(state.outstanding.get(opposite))", "inventory_integration"),
    ("round_model_spread_inward", f"{ENGINE}/pricing/strategy.rs",
     "Ok(value.ceil() as u64)", "Ok(value.floor() as u64)", "inventory_oracle"),
    ("throttle_strict_inventory_correction", f"{ENGINE}/pricing/repricing.rs",
     "if !reason.is_risk() && age < config.min_interval {",
     "if (!reason.is_risk() || reason == ReplaceReason::InventoryCapacity) && age < config.min_interval {",
     "inventory_integration"),
    ("ignore_pending_marketable_price", f"{ENGINE}/pricing/repricing.rs",
     " || pending.is_some_and(|amend| marketable(amend.price))", "", "inventory_integration"),
    ("tolerate_dynamic_floor_violation", f"{ENGINE}/pricing/repricing.rs",
     "if violates_boundary(order.price())", "if false && violates_boundary(order.price())", "inventory_integration"),
    ("clamp_below_dynamic_minimum", f"{ENGINE}/pricing/strategy.rs",
     "if minimum > maximum {", "if false && minimum > maximum {", "pricing_strategies"),
]


def run(root, target):
    return subprocess.run(
        ["cargo", "test", "--offline", "--locked", "-p", "mm-engine", "--test", target],
        cwd=root, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, timeout=300,
        env={**os.environ, "CARGO_TARGET_DIR": str(root / "target")},
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("label")
    parser.add_argument("--output", type=Path)
    args = parser.parse_args()
    if not args.label.replace("-", "").isalnum():
        parser.error("use an alphanumeric label with optional hyphens")
    out = args.output or HERE / "mutation" / args.label
    out.mkdir(parents=True, exist_ok=True)
    outcomes = []
    with tempfile.TemporaryDirectory(prefix="mm-inventory-mutation-") as directory:
        root = Path(directory)
        shutil.copytree(REPO / "crates", root / "crates")
        for file in ("Cargo.toml", "Cargo.lock", "rust-toolchain.toml"):
            shutil.copyfile(REPO / file, root / file)
        for suite in sorted({suite for *_, suite in MUTANTS}):
            base = run(root, suite)
            (out / f"baseline-{suite}.log").write_text(base.stdout, encoding="utf-8")
            if base.returncode:
                raise RuntimeError(f"baseline failed for {suite}")
        for name, file, old, new, suite in MUTANTS:
            source = root / file
            before = source.read_text(encoding="utf-8")
            if before.count(old) != 1:
                result = f"{name} INVALID (source match count {before.count(old)})"
            else:
                source.write_text(before.replace(old, new), encoding="utf-8")
                try:
                    execution = run(root, suite)
                finally:
                    source.write_text(before, encoding="utf-8")
                (out / f"{name}.log").write_text(execution.stdout, encoding="utf-8")
                status = "SURVIVED" if execution.returncode == 0 else (
                    "KILLED" if "test result: FAILED" in execution.stdout else "INVALID")
                result = f"{name} {status} {suite}"
            outcomes.append(result)
            print(result, flush=True)
    (out / "summary.txt").write_text("\n".join(outcomes) + "\n", encoding="utf-8")
    if any(" KILLED " not in result for result in outcomes):
        raise SystemExit(1)


if __name__ == "__main__":
    main()
