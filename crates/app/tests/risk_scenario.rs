#[test]
fn risk_scenario_matches_reference_and_repeats() {
    let first = mm_app::risk_scenario::run_risk_scenario();
    let second = mm_app::risk_scenario::run_risk_scenario();
    assert!(first.passed);
    assert_eq!(first, second);
    assert_eq!(first.text, include_str!("fixtures/risk-scenario.txt"));
}
