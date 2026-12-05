//! Markdown summary of a benchmark measure.

use std::fmt::Write;

use crate::baseline::{Baseline, GateVerdict};
use crate::case::BenchCase;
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

/// Renders every finding of every run, kept or dropped, as a collapsible block.
///
/// Messages and reasons come from the model: they are untrusted text, so they
/// are flattened to one line, escaped and truncated before entering Markdown.
#[must_use]
pub fn render_findings(score: &BenchScore, cases: &[BenchCase]) -> String {
    let mut out = String::from("<details><summary>Findings per case and run</summary>\n\n");
    for case in cases {
        let _ = writeln!(out, "#### {}\n", escape_cell(&case.id, usize::MAX));
        for bug in &case.expected_bugs {
            let _ = writeln!(
                out,
                "Expected: `{}` lines {}-{} ({})",
                escape_cell(&bug.file, usize::MAX),
                bug.first_line,
                bug.last_line,
                escape_cell(&bug.keywords.join(", "), usize::MAX)
            );
        }
        let _ = writeln!(out, "\n| Run | Location | Kept | Reason | Message |");
        let _ = writeln!(out, "| --- | --- | --- | --- | --- |");
        for (index, run) in score.runs.iter().enumerate() {
            let number = index + 1;
            let traces = run
                .traces
                .iter()
                .find(|(case_id, _)| *case_id == case.id)
                .map(|(_, traces)| traces.as_slice())
                .unwrap_or_default();
            if traces.is_empty() {
                let _ = writeln!(out, "| {number} | - | - | - | no finding |");
            }
            for trace in traces {
                let _ = writeln!(
                    out,
                    "| {number} | {} | {} | {} | {} |",
                    escape_cell(&format!("{}:{}", trace.file, trace.line), usize::MAX),
                    if trace.confirmed { "yes" } else { "no" },
                    escape_cell(&trace.reasons.join(" / "), MESSAGE_LIMIT),
                    escape_cell(&trace.message, MESSAGE_LIMIT)
                );
            }
        }
        out.push('\n');
    }
    out.push_str("</details>\n");
    out
}

/// Longest message shown in a findings table, in characters.
const MESSAGE_LIMIT: usize = 200;

/// Makes untrusted text safe for one Markdown table cell.
///
/// Truncates to `limit` characters (with a trailing ellipsis when cut), then
/// flattens line breaks and escapes the characters that could break the table
/// or inject markup.
fn escape_cell(text: &str, limit: usize) -> String {
    let mut characters = text.chars();
    let cut: String = characters.by_ref().take(limit).collect();
    let is_truncated = characters.next().is_some();
    let mut out = String::with_capacity(cut.len());
    for character in cut.chars() {
        match character {
            '\n' | '\r' => out.push(' '),
            '|' => out.push_str("\\|"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            other => out.push(other),
        }
    }
    if is_truncated {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::baseline::{Baseline, GateVerdict};
    use crate::case::{BenchCase, CaseOrigin, ExpectedBug};
    use crate::finding_trace::FindingTrace;
    use crate::matching::CaseScore;
    use crate::runner::{BenchScore, RunScore};
    use std::collections::HashMap;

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
            traces: Vec::new(),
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

    fn bench_case(id: &str) -> BenchCase {
        BenchCase {
            id: id.to_string(),
            origin: CaseOrigin::Injected,
            files: Vec::new(),
            head_files: HashMap::new(),
            expected_bugs: vec![ExpectedBug {
                file: "src/lib.rs".to_string(),
                first_line: 2,
                last_line: 4,
                keywords: vec!["panic".to_string(), "overflow".to_string()],
            }],
        }
    }

    fn trace(confirmed: bool, reasons: &[&str], message: &str) -> FindingTrace {
        FindingTrace {
            file: "src/lib.rs".to_string(),
            line: 3,
            confirmed,
            reasons: reasons.iter().map(|reason| (*reason).to_string()).collect(),
            message: message.to_string(),
        }
    }

    fn scored_runs(runs: Vec<Vec<FindingTrace>>) -> BenchScore {
        let runs: Vec<RunScore> = runs
            .into_iter()
            .map(|traces| RunScore {
                per_case: Vec::new(),
                found: 0,
                false_alerts: 0,
                traces: vec![("case-a".to_string(), traces)],
            })
            .collect();
        BenchScore {
            runs,
            median_found: 0,
            median_false_alerts: 0,
            cases: 1,
            expected_bugs: 1,
        }
    }

    fn findings_of(runs: Vec<Vec<FindingTrace>>) -> String {
        render_findings(&scored_runs(runs), &[bench_case("case-a")])
    }

    #[test]
    fn the_findings_block_lists_expected_bugs_and_one_row_per_finding() {
        let text = findings_of(vec![vec![
            trace(true, &[], "init may panic"),
            trace(false, &["not reachable", "dead code"], "other"),
        ]]);

        assert!(text.starts_with("<details><summary>Findings per case and run</summary>"));
        assert!(text.trim_end().ends_with("</details>"));
        assert!(text.contains("case-a"));
        assert!(text.contains("src/lib.rs"));
        assert!(text.contains("2-4"));
        assert!(text.contains("panic"));
        assert!(text.contains("overflow"));
        assert!(text.contains("| Run | Location | Kept | Reason | Message |"));
        assert!(text.contains("| 1 | src/lib.rs:3 | yes |  | init may panic |"));
        assert!(text.contains("| 1 | src/lib.rs:3 | no | not reachable / dead code | other |"));
    }

    #[test]
    fn a_run_without_finding_says_so() {
        let text = findings_of(vec![vec![trace(true, &[], "a")], Vec::new()]);

        assert!(text.contains("| 2 |"));
        assert!(text.contains("no finding"));
    }

    #[test]
    fn newlines_are_replaced_by_a_space() {
        let text = findings_of(vec![vec![trace(true, &[], "one\ntwo\r\nthree")]]);

        assert!(text.contains("one two  three"));
    }

    #[test]
    fn pipes_are_escaped_in_messages_and_reasons() {
        let text = findings_of(vec![vec![trace(false, &["a|b"], "x|y")]]);

        assert!(text.contains(r"a\|b"));
        assert!(text.contains(r"x\|y"));
    }

    #[test]
    fn angle_brackets_are_escaped_so_a_message_cannot_close_the_block() {
        let text = findings_of(vec![vec![trace(
            true,
            &["</details>"],
            "</details><script>alert(1)</script>",
        )]]);

        assert!(!text.contains("<script>"));
        assert_eq!(text.matches("</details>").count(), 1);
        assert!(text.contains("&lt;/details&gt;&lt;script&gt;"));
    }

    #[test]
    fn a_long_message_is_cut_at_200_characters_with_an_ellipsis() {
        let text = findings_of(vec![vec![trace(true, &[], &"a".repeat(250))]]);

        assert!(text.contains(&format!("| {}… |", "a".repeat(200))));
        assert!(!text.contains(&"a".repeat(201)));
    }

    #[test]
    fn a_message_of_exactly_200_characters_is_not_cut() {
        let text = findings_of(vec![vec![trace(true, &[], &"a".repeat(200))]]);

        assert!(text.contains(&format!("| {} |", "a".repeat(200))));
        assert!(!text.contains('…'));
    }

    #[test]
    fn a_multibyte_message_is_cut_on_a_character_boundary() {
        let text = findings_of(vec![vec![trace(true, &[], &"é".repeat(250))]]);

        assert!(text.contains(&format!("| {}… |", "é".repeat(200))));
    }
}
