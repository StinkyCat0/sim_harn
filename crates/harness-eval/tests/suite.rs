#[test]
fn suite_passes_on_the_current_tree() {
    let report = harness_eval::run_suite();
    for case in &report.cases {
        assert!(
            case.passed,
            "{} failed: {:#?}",
            case.name,
            case.checks
                .iter()
                .filter(|c| !c.passed)
                .collect::<Vec<_>>()
        );
    }
    assert_eq!(report.score, 1.0);
    assert_eq!(report.passed, report.total);
}

#[test]
fn suite_is_deterministic() {
    let a = harness_eval::run_suite();
    let b = harness_eval::run_suite();
    assert_eq!(
        a.cases.iter().map(|c| (&c.id, c.passed)).collect::<Vec<_>>(),
        b.cases.iter().map(|c| (&c.id, c.passed)).collect::<Vec<_>>()
    );
}
