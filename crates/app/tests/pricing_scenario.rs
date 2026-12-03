//! The offline pricing scenario: deterministic output equal to the golden
//! text (which pins the floating-point diagnostics bit for bit, on every
//! platform), every check passing, and command line parsing.

use mm_app::cli::{Command, parse};
use mm_app::pricing_scenario::run_pricing_scenario;
use std::ffi::OsString;

const GOLDEN: &str = include_str!("fixtures/pricing-scenario.txt");

fn args(list: &[&str]) -> Vec<OsString> {
    list.iter().map(OsString::from).collect()
}

#[test]
fn the_pricing_scenario_passes_and_matches_the_golden_output() {
    let report = run_pricing_scenario();
    assert!(report.passed, "{}", report.text);
    assert_eq!(report, run_pricing_scenario(), "deterministic");
    // Line endings are normalized by .gitattributes (eol=lf).
    assert_eq!(report.text, GOLDEN.replace("\r\n", "\n"));
    assert!(report.text.contains("replay: IDENTICAL"));
    assert!(!report.text.contains("FAIL"));
}

#[test]
fn the_pricing_scenario_command_takes_no_other_option() {
    assert_eq!(
        parse(args(&["--pricing-scenario"])),
        Ok(Command::PricingScenario)
    );
    assert!(parse(args(&["--pricing-scenario", "--order-scenario"])).is_err());
    assert!(parse(args(&["--pricing-scenario", "--capture", "x"])).is_err());
    assert!(parse(args(&["--capture", "x", "--pricing-scenario"])).is_err());
}
