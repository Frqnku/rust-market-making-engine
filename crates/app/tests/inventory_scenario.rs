use mm_app::cli::{Command, parse};
use mm_app::inventory_scenario::run_inventory_scenario;
use std::ffi::OsString;

#[test]
fn offline_inventory_scenario_replays_and_matches_the_fixture() {
    let report = run_inventory_scenario();
    assert!(report.passed, "{}", report.text);
    assert_eq!(report, run_inventory_scenario());
    assert_eq!(
        report.text,
        include_str!("fixtures/inventory-scenario.txt").replace("\r\n", "\n")
    );
    assert_eq!(
        parse(["--inventory-scenario"].map(OsString::from)),
        Ok(Command::InventoryScenario)
    );
    assert!(parse(["--inventory-scenario", "--order-scenario"].map(OsString::from)).is_err());
}
