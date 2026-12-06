//! Record of one finding that reached the verdict stage, kept or dropped.
//!
//! Findings cut by the verification cap before the vote are not recorded.

use ai_review::{FindingVerdict, SynthFinding};

/// What the review said about one finding and what the vote decided.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FindingTrace {
    /// Path of the file the finding is about.
    pub file: String,
    /// Line of the finding in the head file, 0 when unknown.
    pub line: u32,
    /// Whether the vote confirmed the finding, so that it is scored.
    pub confirmed: bool,
    /// Reasons given by the lenses, in English.
    pub reasons: Vec<String>,
    /// Description of the finding, in English.
    pub message: String,
}

impl FindingTrace {
    /// Builds the trace of a scored finding from the finding and its verdict.
    #[must_use]
    pub fn from_scored(finding: &SynthFinding, verdict: &FindingVerdict) -> Self {
        Self {
            file: finding.file.clone(),
            line: finding.line,
            confirmed: !verdict.contested,
            reasons: verdict.reasons.clone(),
            message: finding.message.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn finding() -> SynthFinding {
        serde_json::from_str(r#"{"file":"src/a.rs","line":7,"message":"boom"}"#)
            .expect("valid finding")
    }

    fn verdict(contested: bool) -> FindingVerdict {
        FindingVerdict {
            contested,
            reasons: vec!["not reachable".to_string()],
            reasons_fr: Vec::new(),
        }
    }

    #[test]
    fn a_contested_verdict_gives_an_unconfirmed_trace_with_its_reasons() {
        let trace = FindingTrace::from_scored(&finding(), &verdict(true));

        assert_eq!(
            trace,
            FindingTrace {
                file: "src/a.rs".to_string(),
                line: 7,
                confirmed: false,
                reasons: vec!["not reachable".to_string()],
                message: "boom".to_string(),
            }
        );
    }

    #[test]
    fn an_uncontested_verdict_gives_a_confirmed_trace() {
        assert!(FindingTrace::from_scored(&finding(), &verdict(false)).confirmed);
    }
}
