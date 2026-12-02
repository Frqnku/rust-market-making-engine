//! The offline order and position scenario: deterministic output equal to the
//! golden text, every check passing, and command line parsing.

use mm_app::cli::{Command, parse};
use mm_app::scenario::run_order_scenario;
use std::ffi::OsString;

const GOLDEN: &str = include_str!("fixtures/order-scenario.txt");

fn args(list: &[&str]) -> Vec<OsString> {
    list.iter().map(OsString::from).collect()
}

#[test]
fn the_scenario_passes_and_matches_the_golden_output() {
    let first = run_order_scenario();
    assert!(first.passed, "{}", first.text);
    assert_eq!(first, run_order_scenario(), "deterministic");
    // Line endings are normalized by .gitattributes (eol=lf).
    assert_eq!(first.text, GOLDEN.replace("\r\n", "\n"));
    assert!(first.text.contains("replay: IDENTICAL"));
    assert!(!first.text.contains("FAIL"));
}

#[test]
fn the_scenario_command_takes_no_other_option() {
    assert_eq!(
        parse(args(&["--order-scenario"])),
        Ok(Command::OrderScenario)
    );
    assert!(parse(args(&["--order-scenario", "--capture", "x"])).is_err());
    assert!(parse(args(&["--capture", "x", "--order-scenario"])).is_err());
}
