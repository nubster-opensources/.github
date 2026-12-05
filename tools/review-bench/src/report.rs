//! Markdown summary of a benchmark measure.

use std::fmt::Write;

use crate::baseline::{Baseline, GateVerdict};
use crate::runner::BenchScore;

fn signed_gap(measured: usize, reference: usize) -> String {
    if measured >= reference {
        format!("+{}", measured - reference)
    } else {
        format!("-{}", reference - measured)
    }
}

/// Renders the verdict, the global table, the per-case table of the median run
/// and, on improvement, the suggested baseline.
#[must_use]
pub fn render_summary(score: &BenchScore, baseline: &Baseline, verdict: &GateVerdict) -> String {
    let mut out = String::new();
    let verdict_line = match verdict {
        GateVerdict::Pass => "Verdict: pass".to_string(),
        GateVerdict::Improved { .. } => {
            "Verdict: improved, a new baseline is suggested".to_string()
        }
        GateVerdict::CorpusChanged {
            expected_cases,
            actual_cases,
            expected_bugs,
            actual_bugs,
            ..
        } => format!(
            "Verdict: corpus changed: {actual_cases} cases / {actual_bugs} expected bugs, baseline has {expected_cases} cases / {expected_bugs} expected bugs"
        ),
        GateVerdict::NotCalibrated { .. } => {
            "Verdict: not calibrated: the baseline has never been measured, commit the suggested baseline below once the numbers are accepted".to_string()
        }
        GateVerdict::Regression {
            found_drop,
            false_alert_rise,
        } => format!(
            "Verdict: regression (found bugs -{found_drop}, false alerts +{false_alert_rise})"
        ),
    };
    let _ = writeln!(out, "{verdict_line}\n");
    let _ = writeln!(out, "| Measure | Median | Baseline | Delta |");
    let _ = writeln!(out, "| --- | --- | --- | --- |");
    let _ = writeln!(
        out,
        "| Bugs found (out of {}) | {} | {} | {} |",
        score.expected_bugs,
        score.median_found,
        baseline.found,
        signed_gap(score.median_found, baseline.found)
    );
    let _ = writeln!(
        out,
        "| False alerts | {} | {} | {} |\n",
        score.median_false_alerts,
        baseline.false_alerts,
        signed_gap(score.median_false_alerts, baseline.false_alerts)
    );
    if let Some(run) = score
        .runs
        .iter()
        .find(|run| run.found == score.median_found)
    {
        let _ = writeln!(
            out,
            "| Case | Found / expected | Missed | False alerts | Duplicates |"
        );
        let _ = writeln!(out, "| --- | --- | --- | --- | --- |");
        for (case_id, case) in &run.per_case {
            let _ = writeln!(
                out,
                "| {case_id} | {} / {} | {} | {} | {} |",
                case.found.len(),
                case.found.len() + case.missed.len(),
                case.missed.len(),
                case.false_alerts,
                case.duplicates
            );
        }
        out.push('\n');
    }
    if let GateVerdict::Improved { suggested }
    | GateVerdict::CorpusChanged { suggested, .. }
    | GateVerdict::NotCalibrated { suggested } = verdict
    {
        let _ = write!(
            out,
            "Suggested baseline:\n\n```toml\n{}```\n",
            suggested.to_toml()
        );
    }
    out
}

/// Renders the billed tokens per model as a Markdown table, for the step summary.
///
/// A model whose calls carried no usage block is shown with that count, so a
/// missing measure never reads as zero tokens.
#[must_use]
pub fn render_usage(usage: &std::collections::BTreeMap<String, ai_review::TokenUsage>) -> String {
    let mut out = String::from("### Token usage\n\n");
    if usage.is_empty() {
        out.push_str("no call recorded\n");
        return out;
    }
    let _ = writeln!(
        out,
        "| Model | Calls | Calls without usage | Prompt tokens | Completion tokens |"
    );
    let _ = writeln!(out, "| --- | --- | --- | --- | --- |");
    let mut total = ai_review::TokenUsage::default();
    for (model, tokens) in usage {
        let _ = writeln!(
            out,
            "| {model} | {} | {} | {} | {} |",
            tokens.calls,
            tokens.calls_without_usage,
            tokens.prompt_tokens,
            tokens.completion_tokens
        );
        total.calls = total.calls.saturating_add(tokens.calls);
        total.calls_without_usage = total
            .calls_without_usage
            .saturating_add(tokens.calls_without_usage);
        total.prompt_tokens = total.prompt_tokens.saturating_add(tokens.prompt_tokens);
        total.completion_tokens = total
            .completion_tokens
            .saturating_add(tokens.completion_tokens);
    }
    let _ = writeln!(
        out,
        "| **Total** | {} | {} | {} | {} |",
        total.calls, total.calls_without_usage, total.prompt_tokens, total.completion_tokens
    );
    if total.calls_without_usage > 0 {
        out.push_str(
            "\nSome calls reported no usage: the totals above are a lower bound of the billed tokens.\n",
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::baseline::{Baseline, GateVerdict};
    use crate::matching::CaseScore;
    use crate::runner::{BenchScore, RunScore};

    #[test]
    fn the_summary_names_the_verdict_and_each_case() {
        let per_case = vec![(
            "case-a".to_string(),
            CaseScore {
                found: vec![0],
                missed: vec![1],
                false_alerts: 2,
                duplicates: 1,
            },
        )];
        let run = RunScore {
            per_case,
            found: 1,
            false_alerts: 2,
        };
        let score = BenchScore {
            runs: vec![run],
            median_found: 1,
            median_false_alerts: 2,
            cases: 1,
            expected_bugs: 2,
        };
        let baseline = Baseline {
            window: 3,
            cases: 1,
            expected_bugs: 2,
            found: 1,
            false_alerts: 2,
            found_drop_tolerance: 2,
            false_alert_rise_tolerance: 3,
            calibrated: true,
        };
        let summary = render_summary(&score, &baseline, &GateVerdict::Pass);
        assert!(summary.contains("case-a"));
        assert!(summary.contains("1 / 2"));
        assert!(summary.to_lowercase().contains("pass"));
        assert!(summary.contains("| Measure | Median | Baseline | Delta |"));
        assert!(
            summary.contains("| Case | Found / expected | Missed | False alerts | Duplicates |")
        );
    }

    #[test]
    fn a_changed_corpus_is_rendered_with_the_suggested_baseline() {
        let score = BenchScore {
            runs: Vec::new(),
            median_found: 1,
            median_false_alerts: 2,
            cases: 4,
            expected_bugs: 9,
        };
        let baseline = Baseline {
            window: 3,
            cases: 1,
            expected_bugs: 2,
            found: 1,
            false_alerts: 2,
            found_drop_tolerance: 2,
            false_alert_rise_tolerance: 3,
            calibrated: true,
        };
        let verdict = crate::baseline::compare(&score, &baseline);
        assert!(matches!(verdict, GateVerdict::CorpusChanged { .. }));
        let summary = render_summary(&score, &baseline, &verdict);
        assert!(summary.contains(
            "corpus changed: 4 cases / 9 expected bugs, baseline has 1 cases / 2 expected bugs"
        ));
        assert!(summary.contains("cases = 4"));
    }

    #[test]
    fn an_uncalibrated_baseline_is_rendered_with_the_block_to_commit() {
        let score = BenchScore {
            runs: Vec::new(),
            median_found: 4,
            median_false_alerts: 50,
            cases: 1,
            expected_bugs: 2,
        };
        let baseline = Baseline {
            window: 3,
            cases: 1,
            expected_bugs: 2,
            found: 0,
            false_alerts: 0,
            found_drop_tolerance: 2,
            false_alert_rise_tolerance: 3,
            calibrated: false,
        };
        let verdict = crate::baseline::compare(&score, &baseline);
        let summary = render_summary(&score, &baseline, &verdict);

        assert!(summary.contains("never been measured"));
        assert!(summary.contains("commit"));
        assert!(summary.contains("Suggested baseline:"));
        assert!(summary.contains("false_alerts = 50"));
        assert!(summary.contains("calibrated = true"));
    }

    #[test]
    fn usage_totals_saturate_instead_of_overflowing() {
        let mut usage = std::collections::BTreeMap::new();
        usage.insert("a".to_string(), usage_of(1, 1, u64::MAX, u64::MAX));
        usage.insert("b".to_string(), usage_of(1, 1, 5, 5));
        let rendered = render_usage(&usage);

        let max = u64::MAX;
        assert!(rendered.contains(&format!("| **Total** | 2 | 2 | {max} | {max} |")));
    }

    fn usage_of(
        calls: u64,
        calls_without_usage: u64,
        prompt_tokens: u64,
        completion_tokens: u64,
    ) -> ai_review::TokenUsage {
        ai_review::TokenUsage {
            calls,
            calls_without_usage,
            prompt_tokens,
            completion_tokens,
        }
    }

    #[test]
    fn an_empty_usage_map_says_no_call_was_recorded() {
        let rendered = render_usage(&std::collections::BTreeMap::new());
        assert!(rendered.contains("no call recorded"));
    }

    #[test]
    fn usage_is_rendered_as_a_table_with_a_total_row() {
        let mut usage = std::collections::BTreeMap::new();
        usage.insert("mistral-small-2506".to_string(), usage_of(10, 0, 1200, 300));
        usage.insert("mistral-large-2512".to_string(), usage_of(2, 0, 800, 100));
        let rendered = render_usage(&usage);

        assert!(rendered.contains("### Token usage"));
        assert!(rendered.contains(
            "| Model | Calls | Calls without usage | Prompt tokens | Completion tokens |"
        ));
        let large = rendered
            .find("| mistral-large-2512 | 2 | 0 | 800 | 100 |")
            .expect("large model row");
        let small = rendered
            .find("| mistral-small-2506 | 10 | 0 | 1200 | 300 |")
            .expect("small model row");
        assert!(large < small);
        assert!(rendered.contains("| **Total** | 12 | 0 | 2000 | 400 |"));
        assert!(!rendered.contains("reported no usage"));
    }

    #[test]
    fn a_model_with_calls_lacking_usage_triggers_a_lower_bound_note() {
        let mut usage = std::collections::BTreeMap::new();
        usage.insert("m".to_string(), usage_of(3, 2, 30, 6));
        let rendered = render_usage(&usage);

        let note = rendered
            .lines()
            .find(|line| line.contains("reported no usage"))
            .expect("a note about missing usage");
        assert!(note.contains("lower bound"));
    }
}
