"""Lot 08-C-R3 mutation campaigns (plan revision 6, correction R3-F1).

Default: the R3 targeted mutations of the precondition gate, the live
classification, the two-way order and fill reconciliation, the window fill
chain, the funding requirement, the coverage and the verdict, and (plan
revision 6, correction R3-F1) the field-by-field order comparison, the
unavailable outcome, the adapter's observed values of foreign rows and the
live row collection. Each mutant runs the adapter's order tests (`cargo
test -p mm-hyperliquid --lib private::`) and the campaign tests (`cargo
test -p mm-app --lib testnet_observation`, including the chain from raw
venue messages) on a scratch copy of the source. A mutant is DETECTED when
a test fails and INVALID when the mutated source does not compile; compile
failures never count as detections.

`--r1` reruns the 24 Lot 08-C-R1 cases, `--r2` the 39 Lot 08-C-R2 cases and
`--c08` the 34 Lot 08-C cases (with the two anchors Lot 08-C-R2 adapted)
with the Lot 08-C-R2 suite and models, because they target the campaign
module and the adapter this lot changed. One R1 anchor moved: the live classification of
rows by venue time is now `live::timing`, shared by the counters and the
live qualification. As in earlier lots, the same edit with the same intent
is applied to the code that now holds it (`boundary_rows_live`). Every other
case is unchanged. Logs are written under this directory; earlier lots'
evidence is not modified.

Usage: mutate.py <platform> [--r1 | --r2 | --c08 | --check] [--case NAME ...]
"""
import argparse
import importlib.util
from pathlib import Path
import sys

HERE = Path(__file__).resolve().parent
BENCH = HERE.parent
R1 = BENCH / "08-c-r1-active-account-observation"
R2 = BENCH / "08-c-r2-funding-account-security"
C08 = BENCH / "08-c-private-data-reconciliation"
sys.dont_write_bytecode = True

LIVE = "crates/app/src/testnet_observation/live.rs"
CAMPAIGN = "crates/app/src/testnet_observation.rs"
PRIVATE = "crates/hyperliquid/src/private.rs"

CASES = [
    # 1. The precondition gate before T0.
    ("precondition_mode_ignored", LIVE,
     "acquired.mode == AccountMode::Standard,", "true,"),
    ("precondition_position_ignored", LIVE,
     "positions.iter().all(|value| *value == 0),", "true,"),
    ("precondition_account_position_skipped", LIVE,
     "                acquired.account.position.atoms(),\n", ""),
    ("precondition_summary_foreign_positions_ignored", LIVE,
     "\n                    && acquired.account.foreign_positions == 0,", ","),
    ("precondition_pass_b_orders_ignored", LIVE,
     "\n                    && acquired.second.foreign_orders == 0,", ","),
    ("precondition_passes_not_compared", LIVE,
     "acquired.first == acquired.second,", "true,"),
    ("precondition_stream_state_optional", LIVE,
     'None => fail(false, "no account stream state received".to_owned()),', "None => {}"),
    ("precondition_stream_fault_ignored", LIVE,
     'fail(false, format!("account stream unhealthy ({cause})"));', "let _ = cause;"),
    ("precondition_margin_ignored", LIVE,
     "stop_ms + MANUAL_MARGIN_S * 1_000 <= input.window_end_ms,",
     "stop_ms <= input.window_end_ms,"),
    ("precondition_crossed_book_accepted", LIVE,
     "Some((bid, ask)) if bid >= ask =>", "Some((bid, ask)) if bid > ask =>"),
    ("precondition_schedule_despite_failure", LIVE,
     "Some((s1_price, values, required_collateral)) if failed.is_empty() =>",
     "Some((s1_price, values, required_collateral)) =>"),
    # 7. The S1 price, sizes and order values.
    ("s1_price_unrounded", LIVE,
     "match rules.price.normalize(target, Rounding::Down) {",
     "match Price::from_atoms(target).ok_or(()) {"),
    ("s1_value_at_best_bid", LIVE, '("S1", _) => s1,', '("S1", _) => bid,'),
    ("order_value_margin_dropped", LIVE,
     "let minimum = MIN_ORDER_VALUE * ORDER_VALUE_MARGIN_PERCENT / 100;",
     "let minimum = MIN_ORDER_VALUE;"),
    ("manual_s3_size_changed", LIVE, '("S3", Side::Buy, 600),', '("S3", Side::Buy, 500),'),
    ("collateral_cover_dropped", LIVE,
     "value(ask, MAX_POSITION_ATOMS) * COLLATERAL_COVER_PERCENT / 100;",
     "value(ask, MAX_POSITION_ATOMS);"),
    ("collateral_not_gated", LIVE, "withdrawable >= required", "withdrawable >= 0"),
    ("collateral_sufficiency_not_checked_live", LIVE,
     "pass_if(funded(initial) && funded(last) && sufficient),",
     "pass_if(funded(initial) && funded(last)),"),
    # 4. Live, historical replay and boundary rows.
    ("timing_boundary_before_is_historical", LIVE,
     "if time_ms.saturating_add(BOUNDARY_MS) < reference_ms {",
     "if time_ms < reference_ms {"),
    ("coverage_counts_events_before_t0", LIVE,
     ".is_some_and(|schedule| timing(time_ms, schedule.t0_ms) == Timing::Live)",
     ".is_some_and(|_| true)"),
    ("replayed_order_rows_counted", LIVE,
     "if !is_live(order_time(row)) {", "if false {"),
    ("replayed_fill_rows_counted", LIVE,
     "        .copied()\n        .filter(|row| is_live(row.time_ms))\n", "        .copied()\n"),
    ("replayed_settlements_counted", LIVE,
     ".filter(|row| row.time_ms >= input.history_start_ms && is_live(row.time_ms))",
     ".filter(|row| row.time_ms >= input.history_start_ms)"),
    ("coverage_position_before_t0", LIVE,
     "*received > schedule.t0_ms && *position != 0", "*position != 0"),
    # 3. Two-way order reconciliation.
    ("orders_missing_live_updates_ignored", LIVE,
     "    let unseen = changed\n        .iter()\n        .filter(|oid| !latest.contains_key(oid))\n        .count();",
     "    let unseen = 0;"),
    ("orders_changed_by_placement_only", LIVE,
     "(is_live(detail.placed_ms) || is_live(detail.status_ms))",
     "is_live(detail.placed_ms)"),
    ("order_status_regression_ignored", LIVE, "regressions.insert(oid);", "let _ = oid;"),
    ("order_after_terminal_accepted", LIVE,
     "\n                || (previous.class.is_terminal() && previous.class != row.class)", ""),
    # Two-way fill reconciliation.
    ("fills_missing_live_rows_ignored", LIVE,
     "pass_if(confirmed == in_scope.len() && unlinked == 0 && unseen_fills == 0)",
     "pass_if(confirmed == in_scope.len() && unlinked == 0)"),
    # 2. The window fill chain.
    ("chain_from_whole_history", LIVE,
     "Chain::build(state.position, &reconciliation.added_fills)",
     "Chain::build(state.position, input.final_fills)"),
    ("chain_linkage_ignored", LIVE,
     ".position(|row| row.start_position.atoms() == current)", ".position(|_| true)"),
    ("chain_broken_accepted", LIVE, "chain.broken == 0\n", "true\n"),
    ("chain_end_not_compared", LIVE, "\n                        && chain.end() == end.position", ""),
    ("last_streamed_not_compared", LIVE,
     "\n                        && streamed_end == Some(chain.end()),", ","),
    ("walk_may_go_backwards", LIVE, "Some(step) => cursor += step,", "Some(_) => {}"),
    ("chain_position_at_inclusive", LIVE,
     "*index == 0 || *time < time_ms", "*index == 0 || *time <= time_ms"),
    # 5. Funding.
    ("funding_never_required", LIVE,
     "let hour = input.schedule.and_then(|schedule| schedule.funding_hour);",
     "let hour: Option<u64> = None;"),
    ("funding_expected_without_margin", LIVE,
     "if hour + FUNDING_MARGIN_MS <= hold_end {", "if hour <= hold_end {"),
    ("funding_time_unbounded", LIVE,
     "(hour..hour + FUNDING_MARGIN_MS).contains(&row.time_ms)", "(hour..).contains(&row.time_ms)"),
    ("funding_position_not_compared", LIVE,
     "chain.at(row.time_ms) == row.position.atoms()", "chain.at(row.time_ms) == chain.at(0)"),
    ("funding_unconfirmed_accepted", LIVE,
     "added.get(&row.time_ms) == Some(&row)", "added.get(&row.time_ms).is_some()"),
    ("unexpected_inconsistent_settlement_ignored", LIVE,
     "            if inconsistent > 0 {", "            if false {"),
    # Coverage.
    ("coverage_cancel_without_open", LIVE,
     "OrderClass::Canceled(_) if opened.contains(&row.oid.get()) =>",
     "OrderClass::Canceled(_) =>"),
    ("coverage_last_frame_ignored", LIVE,
     "        && input.open_orders == Some(0)\n        && input\n",
     "        && input.open_orders == Some(0)\n        || input\n"),
    # 6. The verdict.
    ("verdict_accepts_not_applicable", LIVE,
     "let qualified = !all.is_empty() && failed.is_empty() && unproven.is_empty();",
     "let qualified = !all.is_empty() && failed.is_empty();"),
    ("verdict_empty_qualifies", LIVE,
     "let qualified = !all.is_empty() && failed.is_empty() && unproven.is_empty();",
     "let qualified = failed.is_empty() && unproven.is_empty();"),
    ("verdict_funding_always_optional", LIVE,
     "let required = |check: &&Check| funding_expected || !FUNDING_CHECKS.contains(&check.name);",
     "let required = |check: &&Check| !FUNDING_CHECKS.contains(&check.name);"),
    ("verdict_optional_failure_ignored", LIVE,
     "let failed = names(&|check| check.verdict == Verdict::Fail);",
     "let failed = names(&|check| required(check) && check.verdict == Verdict::Fail);"),
    # 8. Correction R3-F1 (plan revision 6): every field compared, on the
    # venue's values, unavailable never an agreement, one diagnostic each.
    ("field_unavailable_agrees", LIVE,
     "        _ => Field::Unavailable,\n", "        _ => Field::Agrees,\n"),
    ("field_status_dropped", LIVE,
     "        field(Some(row.class), detail.status.class()),\n", "        Field::Agrees,\n"),
    ("field_side_dropped", LIVE,
     "        field(Some(row.side), Some(detail.side)),\n", "        Field::Agrees,\n"),
    ("field_owner_dropped", LIVE,
     "        field(Some(row.owner), Some(detail.owner)),\n", "        Field::Agrees,\n"),
    ("field_instrument_dropped", LIVE,
     "        field(Some(row.instrument), Some(detail.instrument)),\n", "        Field::Agrees,\n"),
    ("field_placement_time_dropped", LIVE,
     "        field(Some(row.placed_ms), Some(detail.placed_ms)),\n", "        Field::Agrees,\n"),
    ("field_status_time_dropped", LIVE,
     "        field(row.status_ms, Some(detail.status_ms)),\n", "        Field::Agrees,\n"),
    ("field_limit_price_dropped", LIVE,
     "        field(observed.map(|values| values.price), detail.limit_price),\n",
     "        Field::Agrees,\n"),
    ("field_original_dropped", LIVE,
     "        field(observed.map(|values| values.original), detail.original),\n",
     "        Field::Agrees,\n"),
    ("field_remaining_dropped", LIVE,
     "        field(observed.map(|values| values.remaining), detail.remaining),\n",
     "        Field::Agrees,\n"),
    # The defect itself: the engine placeholders of a foreign row compared.
    ("field_original_placeholder", LIVE,
     "        field(observed.map(|values| values.original), detail.original),\n",
     "        field(Some(row.original), detail.original),\n"),
    ("fields_unavailable_ignored", LIVE,
     "let fields_clean = differs.iter().chain(&unavailable).all(|count| *count == 0);",
     "let fields_clean = differs.iter().all(|count| *count == 0);"),
    ("fields_differ_ignored", LIVE,
     "let fields_clean = differs.iter().chain(&unavailable).all(|count| *count == 0);",
     "let fields_clean = unavailable.iter().all(|count| *count == 0);"),
    ("diagnostic_unavailable_as_differ", LIVE,
     "                Field::Unavailable => unavailable[index] += 1,",
     "                Field::Unavailable => differs[index] += 1,"),
    ("diagnostic_fields_misnamed", LIVE,
     '    "limit price",\n    "original size",\n', '    "original size",\n    "limit price",\n'),
    ("live_rows_keep_snapshots", LIVE,
     "            Evidence::Fills {\n                snapshot: false,\n                rows,\n            } => {",
     "            Evidence::Fills { rows, .. } => {"),
    ("live_rows_keep_other_coins", LIVE,
     "for row in rows.iter().filter(|row| row.instrument) {", "for row in rows {"),
    # The adapter's observed values of foreign rows.
    ("observed_values_dropped", PRIVATE,
     "            observed: if instrument {\n                observe(wire, scope)\n"
     "            } else {\n                None\n            },\n",
     "            observed: None,\n"),
    ("observed_other_instrument", PRIVATE,
     "            observed: if instrument {\n                observe(wire, scope)\n"
     "            } else {\n                None\n            },\n",
     "            observed: observe(wire, scope),\n"),
    ("observed_off_step_accepted", PRIVATE,
     "let on_step = |quantity: Quantity| quantity.atoms().is_multiple_of(scope.size_step_atoms);",
     "let on_step = |_: Quantity| true;"),
    ("observed_remaining_as_original", PRIVATE,
     "    let remaining = quantity(wire.sz).ok().filter(|value| on_step(*value))?;",
     "    let remaining = quantity(wire.orig_sz).ok().filter(|value| on_step(*value))?;"),
    ("ours_values_from_observed", PRIVATE,
     "            (Owner::Ours(_), true) => Some(VenueValues {",
     "            (Owner::Ours(_), true) if self.observed.is_some() => Some(VenueValues {"),
    # The plan the owner approves states the gate and the verdict rule.
    ("plan_omits_preconditions", CAMPAIGN,
     'line(format!(\n        "preconditions (checked by the command at the end',
     'line(format!(\n        "checks (by the command at the end'),
]

# The R1 case whose code moved to `live::timing` (same edit, same intent).
ADAPTED = {
    "boundary_rows_live": (
        LIVE,
        "} else if time_ms > reference_ms.saturating_add(BOUNDARY_MS) {",
        "} else if time_ms >= reference_ms {"),
}

SUITE = (
    ("hyperliquid", ["cargo", "test", "--offline", "--locked", "-p", "mm-hyperliquid", "--lib",
                     "--", "private::"]),
    ("app", ["cargo", "test", "--offline", "--locked", "-p", "mm-app", "--lib", "--",
             "testnet_observation", "--test-threads=1"]),
)


def load(path, name):
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def runner(r3_suite):
    """The Lot 08-C-R2 runner, writing its logs here. With `r3_suite` it
    runs the campaign tests only, without models."""
    module = load(R2 / "mutate.py", "lot08cr2_mutations")
    module.HERE = HERE
    if r3_suite:
        module.SUITE = SUITE
        module.MODELS = {}
        module.BASELINE = {"hyperliquid": "pass", "app": "pass"}
    return module


def adapt(cases):
    return [(name, *ADAPTED.get(name, (file, before, after)))
            for name, file, before, after in cases]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("platform")
    group = parser.add_mutually_exclusive_group()
    group.add_argument("--r1", action="store_true")
    group.add_argument("--r2", action="store_true")
    group.add_argument("--c08", action="store_true")
    group.add_argument("--check", action="store_true")
    parser.add_argument("--case", action="append", default=[])
    args = parser.parse_args()
    selected = set(args.case)
    r1_cases = adapt(load(R1 / "mutate.py", "lot08cr1_mutations").CASES)
    r2_module = load(R2 / "mutate.py", "lot08cr2_cases")
    r2_cases = r2_module.CASES
    c08_cases = r2_module.adapt(load(C08 / "mutate.py", "lot08c_cases").CASES)
    assert len(r1_cases) == 24 and len(r2_cases) == 39 and len(c08_cases) == 34
    names = [case[0] for case in CASES]
    assert len(names) == len(set(names))
    if args.check:
        module = runner(True)
        return (module.check(CASES, selected, "r3") | module.check(r1_cases, selected, "r1")
                | module.check(r2_cases, selected, "r2")
                | module.check(c08_cases, selected, "c08"))
    if args.r1:
        return runner(False).campaign(args.platform, r1_cases, selected, "mutation-r1", "r1")
    if args.r2:
        return runner(False).campaign(args.platform, r2_cases, selected, "mutation-r2", "r2")
    if args.c08:
        return runner(False).campaign(args.platform, c08_cases, selected, "mutation-c08", "c08")
    return runner(True).campaign(args.platform, CASES, selected, "mutation-r3", "r3")


if __name__ == "__main__":
    sys.exit(main())
