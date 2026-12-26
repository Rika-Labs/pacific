//! Strict end-to-end integration test executing all 5 `pacific-eval` suites across 3 seeds.

use pacific_eval::{EvalConfig, render_markdown_scorecard, run_campaign};

#[tokio::test]
async fn all_five_strict_eval_suites_pass() {
    let config = EvalConfig {
        runs: 3,
        strict: true,
        ..EvalConfig::default()
    };

    let report = run_campaign(&config)
        .await
        .expect("strict 5-suite eval campaign must execute without error");

    assert_eq!(
        report.suites.len(),
        5,
        "expected all 5 suites (A -> E), got {}",
        report.suites.len()
    );
    assert_eq!(
        report.total_unique_tasks, 151,
        "expected 151 unique tasks (40+30+35+21+25), got {}",
        report.total_unique_tasks
    );
    assert_eq!(
        report.total_trials, 453,
        "expected 453 total trials (151 * 3), got {}",
        report.total_trials
    );

    if !report.all_gates_passed {
        let scorecard = render_markdown_scorecard(&report);
        let mut failed_gates = Vec::new();
        for suite in &report.suites {
            for gate in &suite.gates {
                if !gate.passed {
                    failed_gates.push(format!(
                        "[{}] {}: observed={} {} threshold={} ({})",
                        suite.suite_id,
                        gate.name,
                        gate.observed,
                        gate.comparator,
                        gate.threshold,
                        gate.detail
                    ));
                }
            }
            if !suite.all_gates_passed && suite.gates.iter().all(|g| g.passed) {
                failed_gates.push(format!(
                    "[{}] suite marked all_gates_passed=false with no individual gate failures",
                    suite.suite_id
                ));
            }
        }

        eprintln!("{scorecard}");
        eprintln!("FAILED GATES ({}):", failed_gates.len());
        for line in &failed_gates {
            eprintln!("  - {line}");
        }

        panic!(
            "{} strict evaluation gate(s) failed ({}/{} passed):\n{}",
            failed_gates.len(),
            report.passed_gates,
            report.total_gates,
            failed_gates.join("\n")
        );
    }
}
