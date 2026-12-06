//! Final decision of a benchmark run: the summary to print and the exit code.

use std::collections::BTreeMap;

use crate::baseline::{compare, Baseline, GateVerdict};
use crate::case::BenchCase;
use crate::report::{render_findings, render_summary, render_usage};
use crate::runner::{BenchError, BenchScore};

/// Exit code of a run that is a regression.
const EXIT_REGRESSION: u8 = 1;
/// Exit code of a run that could not measure or judge.
const EXIT_NOT_JUDGED: u8 = 2;

/// Renders the text to print and the exit code of a finished run.
///
/// A run that could not measure states its reason in the text and exits with
/// 2. A measure exits with 1 on a regression, with 2 when the gate cannot
/// judge it (changed corpus, baseline never measured) and with 0 otherwise.
/// The token usage table closes the text in every case.
#[must_use]
pub fn render_outcome(
    result: Result<BenchScore, BenchError>,
    baseline: &Baseline,
    cases: &[BenchCase],
    usage: &BTreeMap<String, ai_review::TokenUsage>,
) -> (String, u8) {
    match result {
        Err(error) => (
            format!("not measured: {error}\n\n{}", render_usage(usage)),
            EXIT_NOT_JUDGED,
        ),
        Ok(score) => {
            let verdict = compare(&score, baseline);
            let code = match verdict {
                GateVerdict::Regression { .. } => EXIT_REGRESSION,
                GateVerdict::CorpusChanged { .. } | GateVerdict::NotCalibrated { .. } => {
                    EXIT_NOT_JUDGED
                }
                GateVerdict::Pass | GateVerdict::Improved { .. } => 0,
            };
            let text = format!(
                "{}\n{}\n{}",
                render_summary(&score, baseline, &verdict),
                render_findings(&score, cases),
                render_usage(usage)
            );
            (text, code)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn baseline() -> Baseline {
        Baseline {
            window: 3,
            cases: 5,
            expected_bugs: 12,
            found: 10,
            false_alerts: 4,
            found_drop_tolerance: 2,
            false_alert_rise_tolerance: 3,
            calibrated: true,
        }
    }

    fn score(found: usize, false_alerts: usize) -> BenchScore {
        BenchScore {
            runs: Vec::new(),
            median_found: found,
            median_false_alerts: false_alerts,
            cases: 5,
            expected_bugs: 12,
        }
    }

    fn usage() -> BTreeMap<String, ai_review::TokenUsage> {
        let mut usage = BTreeMap::new();
        usage.insert(
            "model-x".to_string(),
            ai_review::TokenUsage {
                calls: 3,
                calls_without_usage: 0,
                prompt_tokens: 30,
                completion_tokens: 6,
            },
        );
        usage
    }

    #[test]
    fn a_failed_measure_states_its_reason_and_the_usage_and_exits_with_two() {
        let (text, code) = render_outcome(Err(BenchError::NoCase), &baseline(), &[], &usage());

        assert_eq!(code, 2);
        assert!(text.starts_with("not measured: "));
        assert!(text.contains(&BenchError::NoCase.to_string()));
        assert!(text.contains("### Token usage"));
        assert!(text.contains("| model-x | 3 | 0 | 30 | 6 |"));
    }

    #[test]
    fn a_measure_prints_the_summary_then_the_usage() {
        let (text, code) = render_outcome(Ok(score(10, 4)), &baseline(), &[], &usage());

        assert_eq!(code, 0);
        assert!(text.contains("Verdict: pass"));
        assert!(text.contains("### Token usage"));
        assert!(text.find("Verdict").unwrap() < text.find("### Token usage").unwrap());
    }

    #[test]
    fn a_reference_below_the_tolerance_warns_that_found_bugs_cannot_regress() {
        let reference = Baseline {
            found: 0,
            ..baseline()
        };
        let (text, _) = render_outcome(Ok(score(0, 4)), &reference, &[], &usage());

        assert!(
            text.contains("the found-bugs axis cannot report a regression against this baseline")
        );
    }

    #[test]
    fn a_reference_at_or_above_the_tolerance_does_not_warn() {
        let reference = Baseline {
            found: 5,
            ..baseline()
        };
        let (text, _) = render_outcome(Ok(score(5, 4)), &reference, &[], &usage());

        assert!(!text.contains("cannot report a regression"));
    }

    #[test]
    fn an_improvement_exits_with_zero() {
        let (text, code) = render_outcome(Ok(score(11, 4)), &baseline(), &[], &usage());

        assert_eq!(code, 0);
        assert!(text.contains("improved"));
    }

    #[test]
    fn a_regression_exits_with_one() {
        let (text, code) = render_outcome(Ok(score(8, 4)), &baseline(), &[], &usage());

        assert_eq!(code, 1);
        assert!(text.contains("regression"));
    }

    #[test]
    fn a_changed_corpus_exits_with_two() {
        let mut changed = score(10, 4);
        changed.cases = 6;
        let (text, code) = render_outcome(Ok(changed), &baseline(), &[], &usage());

        assert_eq!(code, 2);
        assert!(text.contains("corpus changed"));
    }

    #[test]
    fn an_uncalibrated_baseline_exits_with_two() {
        let uncalibrated = Baseline {
            calibrated: false,
            ..baseline()
        };
        let (text, code) = render_outcome(Ok(score(10, 50)), &uncalibrated, &[], &usage());

        assert_eq!(code, 2);
        assert!(text.contains("never been measured"));
    }

    #[test]
    fn a_measure_prints_the_summary_then_the_findings_then_the_usage() {
        use crate::case::{BenchCase, CaseOrigin};
        use crate::finding_trace::FindingTrace;
        use crate::runner::RunScore;
        use std::collections::HashMap;

        let case = BenchCase {
            id: "case-a".to_string(),
            origin: CaseOrigin::Injected,
            files: Vec::new(),
            head_files: HashMap::new(),
            expected_bugs: Vec::new(),
        };
        let mut measured = score(10, 4);
        measured.runs = vec![RunScore {
            per_case: Vec::new(),
            found: 10,
            false_alerts: 4,
            traces: vec![(
                "case-a".to_string(),
                vec![FindingTrace {
                    file: "src/lib.rs".to_string(),
                    line: 3,
                    confirmed: false,
                    reasons: vec!["not reachable".to_string()],
                    message: "init may panic".to_string(),
                }],
            )],
        }];
        let (text, _) = render_outcome(Ok(measured), &baseline(), &[case], &usage());

        assert!(text.contains("init may panic"));
        assert!(text.contains("not reachable"));
        let verdict = text.find("Verdict").unwrap();
        let findings = text.find("Findings per case and run").unwrap();
        let tokens = text.find("### Token usage").unwrap();
        assert!(verdict < findings && findings < tokens);
    }
}
