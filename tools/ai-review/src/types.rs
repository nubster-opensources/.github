use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

/// Normalised status of a file changed by a pull request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangedFileStatus {
    /// File added by the pull request.
    Added,
    /// File removed by the pull request.
    Removed,
    /// File modified in place.
    Modified,
    /// File renamed, possibly with edits.
    Renamed,
    /// File copied from another path.
    Copied,
    /// File whose mode or type changed.
    Changed,
    /// File listed without any change.
    Unchanged,
}

/// Availability of the textual patch returned by GitHub.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PatchAvailability {
    /// The patch text provided by the forge.
    Present(String),
    /// GitHub did not provide a patch and did not expose enough metadata to
    /// distinguish a large/truncated file from another unsupported patch.
    Missing,
}

/// One changed file with the metadata required to account for review coverage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangedFile {
    /// Path of the file in the head commit.
    pub path: String,
    /// How the file changed.
    pub status: ChangedFileStatus,
    /// Path before a rename or copy, when there is one.
    pub previous_path: Option<String>,
    /// Number of added lines.
    pub additions: u64,
    /// Number of deleted lines.
    pub deletions: u64,
    /// Textual patch of the file, when available.
    pub patch: PatchAvailability,
    /// Line numbers, in the head file, of the added lines.
    pub added_lines: BTreeSet<u32>,
}

impl ChangedFile {
    /// Builds a changed file whose added lines are always derived from its patch.
    /// An empty or absent patch is recorded as missing.
    #[must_use]
    pub fn from_patch(
        path: String,
        status: ChangedFileStatus,
        diff_patch: Option<String>,
        additions: u64,
        deletions: u64,
    ) -> Self {
        let availability = diff_patch
            .filter(|text| !text.is_empty())
            .map_or(PatchAvailability::Missing, PatchAvailability::Present);
        let added_lines = match &availability {
            PatchAvailability::Present(text) => crate::diff_context::parse_added_lines(text),
            PatchAvailability::Missing => BTreeSet::new(),
        };
        Self {
            path,
            status,
            previous_path: None,
            additions,
            deletions,
            patch: availability,
            added_lines,
        }
    }

    /// Whether a missing patch is explained by the file holding binary content.
    ///
    /// The files endpoint omits the patch for two unrelated reasons, binary
    /// content and a diff too large to inline, and separates them only through
    /// the line counts: binary content reports none, an omitted patch keeps
    /// its own. A file whose patch is present is never in question.
    #[must_use]
    pub fn has_binary_content(&self) -> bool {
        matches!(self.patch, PatchAvailability::Missing)
            && self.additions == 0
            && self.deletions == 0
    }
}

/// Reason why part of a pull request could not be put in a model batch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoverageGapKind {
    /// The forge returned no textual patch for the file.
    PatchUnavailable,
    /// The file holds binary content with no textual patch.
    BinaryContent,
    /// The patch could not be parsed.
    MalformedPatch,
    /// The input did not fit in the model batch budget.
    BatchBudgetExceeded,
    /// A single line exceeded the batch budget.
    OversizedLine,
    /// A specialist agent failed on a batch.
    AgentFailed,
    /// The synthesis of a batch failed.
    SynthesisFailed,
    /// The forge file list was incomplete.
    GitHubFileListIncomplete,
}

/// Ranks review input by how much a missed review would cost.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ReviewPriority {
    /// Source code, the costliest input to miss.
    SourceCode,
    /// Configuration files.
    Configuration,
    /// Documentation and other prose.
    Prose,
}

/// Explicit accounting for one piece of review input that was not analysed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoverageGap {
    /// Why the input was not analysed.
    pub kind: CoverageGapKind,
    /// Path of the file concerned.
    pub file: String,
    /// Human readable detail of the gap.
    pub detail: String,
    /// Priority of the file concerned.
    pub priority: ReviewPriority,
}

impl CoverageGap {
    /// Whether this gap must fail the run.
    ///
    /// Binary content is never blocking: no textual patch exists to read, and
    /// no retry or larger budget would produce one. A batch-budget gap blocks
    /// only when it fell on source code or configuration; one that fell
    /// entirely on prose means every line a reviewer needed was already
    /// covered, and treating that as a failure would leave any large pull
    /// request permanently red for cutting text nobody needed to read. Every
    /// other kind marks text a reviewer needed and did not get, so the run
    /// cannot honestly claim to have covered the change.
    #[must_use]
    pub fn is_blocking(&self) -> bool {
        match self.kind {
            CoverageGapKind::BinaryContent => false,
            CoverageGapKind::BatchBudgetExceeded => self.priority != ReviewPriority::Prose,
            _ => true,
        }
    }
}

/// A bounded model input assembled from complete file/hunk units.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewBatch {
    pub id: usize,
    pub content: String,
    pub files: Vec<String>,
}

/// How serious a finding is.
#[derive(Debug, Deserialize, Clone, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    /// A problem that must be fixed before merging.
    Critical,
    /// A problem worth fixing that does not block the merge.
    Minor,
}

#[derive(Debug, Deserialize, Clone)]
pub struct Finding {
    pub file: String,
    pub line: u32,
    pub severity: Severity,
    pub message: String,
}

#[derive(Debug, Deserialize)]
pub struct ReviewResponse {
    pub summary: String,
    pub strengths: Vec<String>,
    pub findings: Vec<Finding>,
    pub security: String,
}

#[derive(Debug)]
pub enum Mode {
    Review,
    Describe,
    Security,
    Architecture,
    Performance,
    Product,
    Team,
}

impl Mode {
    /// Every mode. A test forces a new variant to be listed here.
    #[cfg(test)]
    pub const ALL: [Mode; 7] = [
        Mode::Review,
        Mode::Describe,
        Mode::Security,
        Mode::Architecture,
        Mode::Performance,
        Mode::Product,
        Mode::Team,
    ];

    pub fn from_env() -> anyhow::Result<Self> {
        match std::env::var("AI_MODE").as_deref() {
            Ok("review") | Err(_) => Ok(Self::Review),
            Ok("describe") => Ok(Self::Describe),
            Ok("security") => Ok(Self::Security),
            Ok("architecture") => Ok(Self::Architecture),
            Ok("performance") => Ok(Self::Performance),
            Ok("product") => Ok(Self::Product),
            Ok("team") => Ok(Self::Team),
            Ok(other) => anyhow::bail!("unknown AI_MODE: {other}"),
        }
    }

    pub fn mistral_model(&self) -> &'static str {
        match self {
            Self::Review | Self::Security | Self::Architecture | Self::Performance | Self::Team => {
                crate::mistral::CODE_REVIEW_MODEL
            }
            Self::Describe | Self::Product => crate::mistral::PROSE_MODEL,
        }
    }

    pub fn comment_marker(&self) -> &'static str {
        match self {
            Self::Review => "<!-- ai-review-bot -->",
            Self::Security => "<!-- ai-security-bot -->",
            Self::Architecture => "<!-- ai-architecture-bot -->",
            Self::Performance => "<!-- ai-performance-bot -->",
            Self::Product => "<!-- ai-product-bot -->",
            Self::Team => "<!-- ai-team-bot -->",
            Self::Describe => "",
        }
    }

    pub fn display_label(&self) -> &'static str {
        match self {
            Self::Review => "Code Review",
            Self::Security => "Security Review",
            Self::Architecture => "Architecture Review",
            Self::Performance => "Performance Review",
            Self::Product => "Product Review",
            Self::Team => "Team Review",
            Self::Describe => "Description",
        }
    }
}

/// One of the four specialised review angles run in parallel in team mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Agent {
    /// Reviews logic and correctness.
    Correctness,
    /// Reviews security.
    Security,
    /// Reviews design and structure.
    Architecture,
    /// Reviews performance.
    Performance,
}

impl Agent {
    /// Returns the human-readable label for this agent.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Correctness => "Correctness",
            Self::Security => "Security",
            Self::Architecture => "Architecture",
            Self::Performance => "Performance",
        }
    }
}

/// One adversarial lens applied to a synthesised finding during verification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lens {
    /// Checks that the code confirms the finding.
    CodeConfirms,
    /// Checks that the finding has a real impact.
    RealImpact,
    /// Looks for reasons the finding is a false positive.
    FalsePositive,
}

impl Lens {
    /// Returns the human-readable label for this lens.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::CodeConfirms => "code-confirms",
            Self::RealImpact => "real-impact",
            Self::FalsePositive => "false-positive",
        }
    }
}

/// The kind of issue a synthesised finding describes.
#[derive(Debug, Deserialize, Clone, Copy, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub enum Category {
    /// A defect in behaviour.
    Bug,
    /// A security weakness.
    Security,
    /// A design or structure issue.
    Design,
    /// A performance issue.
    Performance,
    /// Missing test coverage.
    TestGap,
    #[serde(other)]
    /// Any other kind of issue.
    Other,
}

impl Category {
    /// Returns the human-readable label for this category.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Bug => "bug",
            Self::Security => "security",
            Self::Design => "design",
            Self::Performance => "performance",
            Self::TestGap => "test-gap",
            Self::Other => "other",
        }
    }
}

/// A finding merged by the synthesis agent, tracking which agents raised it.
#[derive(Debug, Deserialize, Clone)]
pub struct SynthFinding {
    /// Path of the file the finding is about.
    pub file: String,
    /// Line of the finding in the head file, 0 when unknown.
    #[serde(default)]
    pub line: u32,
    /// Severity of the finding.
    #[serde(default = "default_severity")]
    pub severity: Severity,
    /// Category of the finding.
    #[serde(default = "default_category")]
    pub category: Category,
    /// Description of the finding, in English.
    pub message: String,
    /// Description of the finding, in French.
    #[serde(default)]
    pub message_fr: String,
    /// Names of the agents that raised the finding.
    #[serde(default)]
    pub sources: Vec<String>,
}

/// Output of the synthesis agent: a merged, deduplicated cross-agent review.
#[derive(Debug, Deserialize)]
pub struct SynthReport {
    pub executive_summary: String,
    #[serde(default)]
    pub executive_summary_fr: String,
    #[serde(default)]
    pub strengths: Vec<String>,
    #[serde(default)]
    pub strengths_fr: Vec<String>,
    #[serde(default)]
    pub findings: Vec<SynthFinding>,
}

/// Verdict returned by one adversarial lens for a single finding.
#[derive(Debug, Deserialize, Clone)]
pub struct LensVerdict {
    #[serde(deserialize_with = "de_bool_loose")]
    pub contested: bool,
    pub reason: String,
    #[serde(default)]
    pub reason_fr: String,
}

/// Aggregated verdict for one finding after the multi-lens vote.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FindingVerdict {
    /// Whether the vote contests the finding.
    pub contested: bool,
    /// Reasons given by the lenses, in English.
    pub reasons: Vec<String>,
    /// Reasons given by the lenses, in French.
    pub reasons_fr: Vec<String>,
}

/// Final overall verdict computed deterministically after verification.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Verdict {
    /// Nothing blocks the merge.
    Ship,
    /// Confirmed critical findings block the merge.
    NeedsWork,
    /// Only contested or minor findings remain.
    Discuss,
    /// Coverage was incomplete, so the run cannot vouch for the change.
    Incomplete,
}

/// Default severity for a finding whose severity field is missing or unparseable.
fn default_severity() -> Severity {
    Severity::Minor
}

/// Default category for a finding whose category field is missing.
fn default_category() -> Category {
    Category::Other
}

/// Deserializes a boolean from `true`/`false`, `"true"`/`"false"`, `"yes"`/`"no"`,
/// or `0`/`1`, defaulting to `true` (the sceptical stance) when the value cannot
/// be interpreted. Language models are inconsistent about boolean encoding.
fn de_bool_loose<'de, D>(deserializer: D) -> Result<bool, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Loose {
        Bool(bool),
        Int(i64),
        Str(String),
    }

    let parsed = match Loose::deserialize(deserializer)? {
        Loose::Bool(b) => b,
        Loose::Int(n) => n != 0,
        Loose::Str(s) => !matches!(s.trim().to_ascii_lowercase().as_str(), "false" | "0" | "no"),
    };
    Ok(parsed)
}

#[cfg(test)]
mod tests {
    fn listed_position(mode: &Mode) -> usize {
        match mode {
            Mode::Review => 0,
            Mode::Describe => 1,
            Mode::Security => 2,
            Mode::Architecture => 3,
            Mode::Performance => 4,
            Mode::Product => 5,
            Mode::Team => 6,
        }
    }

    #[test]
    fn every_mode_is_listed_in_all() {
        let positions: Vec<usize> = Mode::ALL.iter().map(listed_position).collect();
        assert_eq!(positions, (0..Mode::ALL.len()).collect::<Vec<_>>());
    }

    use super::*;

    #[test]
    fn deserializes_full_review_response() {
        let json = r#"{
            "summary": "This PR adds manifest parsing.",
            "strengths": ["Good error handling", "Tests included"],
            "findings": [
                {"file": "src/lib.rs", "line": 42, "severity": "critical", "message": "unwrap() can panic"},
                {"file": "src/lib.rs", "line": 0,  "severity": "minor",    "message": "High cyclomatic complexity"}
            ],
            "security": "No issues detected."
        }"#;
        let r: ReviewResponse = serde_json::from_str(json).unwrap();
        assert_eq!(r.summary, "This PR adds manifest parsing.");
        assert_eq!(r.strengths.len(), 2);
        assert_eq!(r.findings.len(), 2);
        assert_eq!(r.findings[0].severity, Severity::Critical);
        assert_eq!(r.findings[1].line, 0);
    }

    #[test]
    fn deserializes_empty_findings() {
        let json = r#"{
            "summary": "Minor tweak.",
            "strengths": [],
            "findings": [],
            "security": "No issues."
        }"#;
        let r: ReviewResponse = serde_json::from_str(json).unwrap();
        assert!(r.findings.is_empty());
    }

    #[test]
    fn synth_report_defaults_missing_collections() {
        let json = r#"{ "executive_summary": "Solid PR." }"#;
        let r: SynthReport = serde_json::from_str(json).unwrap();
        assert_eq!(r.executive_summary, "Solid PR.");
        assert!(r.strengths.is_empty());
        assert!(r.findings.is_empty());
    }

    #[test]
    fn synth_finding_defaults_line_severity_and_sources() {
        let json = r#"{ "file": "src/a.rs", "message": "Possible panic." }"#;
        let f: SynthFinding = serde_json::from_str(json).unwrap();
        assert_eq!(f.line, 0);
        assert_eq!(f.severity, Severity::Minor);
        assert!(f.sources.is_empty());
    }

    #[test]
    fn synth_finding_keeps_sources_and_severity() {
        let json = r#"{
            "file": "src/a.rs", "line": 12, "severity": "critical", "category": "security",
            "message": "Tenant scoping missing.", "sources": ["security", "correctness"]
        }"#;
        let f: SynthFinding = serde_json::from_str(json).unwrap();
        assert_eq!(f.severity, Severity::Critical);
        assert_eq!(f.category, Category::Security);
        assert_eq!(f.sources, vec!["security", "correctness"]);
    }

    #[test]
    fn synth_finding_category_parses_defaults_and_falls_back() {
        let known = r#"{"file": "a.rs", "message": "x", "category": "test-gap"}"#;
        assert_eq!(
            serde_json::from_str::<SynthFinding>(known)
                .unwrap()
                .category,
            Category::TestGap
        );

        let unknown = r#"{"file": "a.rs", "message": "x", "category": "whatever"}"#;
        assert_eq!(
            serde_json::from_str::<SynthFinding>(unknown)
                .unwrap()
                .category,
            Category::Other
        );

        let missing = r#"{"file": "a.rs", "message": "x"}"#;
        assert_eq!(
            serde_json::from_str::<SynthFinding>(missing)
                .unwrap()
                .category,
            Category::Other
        );
    }

    #[test]
    fn synth_finding_reads_french_and_defaults_it() {
        let with = r#"{"file":"a.rs","message":"Panic.","message_fr":"Panique."}"#;
        assert_eq!(
            serde_json::from_str::<SynthFinding>(with)
                .unwrap()
                .message_fr,
            "Panique."
        );
        let without = r#"{"file":"a.rs","message":"Panic."}"#;
        assert_eq!(
            serde_json::from_str::<SynthFinding>(without)
                .unwrap()
                .message_fr,
            ""
        );
    }

    #[test]
    fn synth_report_defaults_french_fields() {
        let json = r#"{"executive_summary":"Solid."}"#;
        let r: SynthReport = serde_json::from_str(json).unwrap();
        assert_eq!(r.executive_summary_fr, "");
        assert!(r.strengths_fr.is_empty());
    }

    #[test]
    fn lens_verdict_defaults_french_reason() {
        let json = r#"{"contested": true, "reason": "x"}"#;
        assert_eq!(
            serde_json::from_str::<LensVerdict>(json).unwrap().reason_fr,
            ""
        );
    }

    #[test]
    fn lens_verdict_parses_loose_booleans() {
        let cases = [
            (r#"{"contested": true,    "reason": "x"}"#, true),
            (r#"{"contested": false,   "reason": "x"}"#, false),
            (r#"{"contested": "true",  "reason": "x"}"#, true),
            (r#"{"contested": "false", "reason": "x"}"#, false),
            (r#"{"contested": 1,       "reason": "x"}"#, true),
            (r#"{"contested": 0,       "reason": "x"}"#, false),
            (r#"{"contested": "maybe", "reason": "x"}"#, true),
        ];
        for (json, expected) in cases {
            let v: LensVerdict = serde_json::from_str(json).unwrap();
            assert_eq!(v.contested, expected, "input was {json}");
        }
    }

    fn missing_patch_file(additions: u64, deletions: u64) -> ChangedFile {
        ChangedFile {
            path: "tests/fixtures/client.p12".to_string(),
            status: ChangedFileStatus::Added,
            previous_path: None,
            additions,
            deletions,
            patch: PatchAvailability::Missing,
            added_lines: BTreeSet::new(),
        }
    }

    #[test]
    fn binary_content_is_read_from_absent_line_counts() {
        assert!(missing_patch_file(0, 0).has_binary_content());
    }

    #[test]
    fn a_patch_omitted_for_size_is_not_read_as_binary_content() {
        assert!(
            !missing_patch_file(4_000, 12).has_binary_content(),
            "line counts survive an omitted patch, so they separate the two cases"
        );
    }

    #[test]
    fn a_file_that_has_a_patch_is_never_binary_content() {
        let mut file = missing_patch_file(0, 0);
        file.patch = PatchAvailability::Present(
            "@@ -1 +1 @@
-a
+b
"
            .to_string(),
        );
        assert!(!file.has_binary_content());
    }

    fn gap(kind: CoverageGapKind, priority: ReviewPriority) -> CoverageGap {
        CoverageGap {
            kind,
            file: "src/lib.rs".to_string(),
            detail: "d".to_string(),
            priority,
        }
    }

    #[test]
    fn coverage_gap_is_blocking_follows_the_priority_aware_rule() {
        assert!(
            !gap(CoverageGapKind::BinaryContent, ReviewPriority::SourceCode).is_blocking(),
            "no textual patch exists to read, so retrying would not help"
        );
        assert!(
            !gap(CoverageGapKind::BatchBudgetExceeded, ReviewPriority::Prose).is_blocking(),
            "a budget that only cut prose left every line of code reviewed"
        );
        assert!(
            gap(
                CoverageGapKind::BatchBudgetExceeded,
                ReviewPriority::SourceCode
            )
            .is_blocking(),
            "a budget that cut source code left a reviewer without text it needed"
        );
        assert!(
            gap(
                CoverageGapKind::BatchBudgetExceeded,
                ReviewPriority::Configuration
            )
            .is_blocking(),
            "a budget that cut configuration left a reviewer without text it needed"
        );
        assert!(
            gap(CoverageGapKind::PatchUnavailable, ReviewPriority::Prose).is_blocking(),
            "every other gap kind still blocks regardless of priority"
        );
    }

    const TWO_ADDED_LINES: &str = "@@ -1,2 +1,4 @@
 fn main() {
+    first();
+    second();
 }";

    #[test]
    fn a_file_built_from_its_patch_derives_the_added_lines() {
        let file = ChangedFile::from_patch(
            "src/lib.rs".to_string(),
            ChangedFileStatus::Modified,
            Some(TWO_ADDED_LINES.to_string()),
            2,
            0,
        );
        assert_eq!(file.added_lines, BTreeSet::from([2, 3]));
        assert_eq!(
            file.patch,
            PatchAvailability::Present(TWO_ADDED_LINES.to_string())
        );
        assert_eq!(file.previous_path, None);
    }

    #[test]
    fn an_empty_or_absent_patch_is_recorded_as_missing() {
        for patch in [None, Some(String::new())] {
            let file = ChangedFile::from_patch(
                "assets/logo.png".to_string(),
                ChangedFileStatus::Added,
                patch,
                0,
                0,
            );
            assert_eq!(file.patch, PatchAvailability::Missing);
            assert!(file.added_lines.is_empty());
            assert!(file.has_binary_content());
        }
    }
}
