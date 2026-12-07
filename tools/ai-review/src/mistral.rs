#![allow(clippy::missing_errors_doc)]

use std::fmt::Write as _;

use anyhow::Context;
use serde::Deserialize;

use crate::language_model::{
    CallPurpose, ChatRequest, LanguageModel, Message, ReasoningEffort, ResponseFormat,
};
use crate::text::truncate_utf8;
use crate::types::{Agent, Lens, LensVerdict, ReviewResponse, Severity, SynthReport};

const MAX_DIFF_BYTES: usize = 20_000;

/// Model of the specialist agents, the lenses and the single-pass code modes.
///
/// Mistral Large 4, which always reasons before answering. It replaces
/// Codestral 25.08, retired by the provider on 2026-12-31. Pinned to a
/// versioned id because a `-latest` alias moved silently and broke the
/// review twice.
pub(crate) const CODE_REVIEW_MODEL: &str = "mistral-large-4-0";
/// Model used by the four specialist agents in team mode.
pub(crate) const TEAM_AGENT_MODEL: &str = CODE_REVIEW_MODEL;
/// Model used by the synthesis step in team mode (stronger cross-report reasoning).
///
/// Pinned to a dated release rather than an alias: when `mistral-large-latest`
/// moved to a model that reasons before answering, synthesis latency became
/// erratic and batches timed out even under a 120 second bound. Mistral
/// retires this release on 2027-04-30, so it must be replaced before then.
pub(crate) const TEAM_SYNTH_MODEL: &str = "mistral-large-2512";
/// Model used by the adversarial lenses in team mode.
pub(crate) const TEAM_LENS_MODEL: &str = CODE_REVIEW_MODEL;
/// Model of the prose modes (describe, product).
///
/// Mistral Small 4, pinned instead of the `mistral-small-latest` alias.
pub(crate) const PROSE_MODEL: &str = "mistral-small-2603";

/// Reasoning effort to request from `model`.
///
/// Large 4 always reasons and defaults to high effort. Low is the least it
/// accepts and bounds both latency and the billed thinking tokens. A model
/// that does not reason gets no field.
pub(crate) fn reasoning_effort_for(model: &str) -> Option<ReasoningEffort> {
    (model == CODE_REVIEW_MODEL).then_some(ReasoningEffort::Low)
}

macro_rules! patch_gutter_format {
    () => {
        r#"## Reading the patch
Every patch line starts with its diff marker ("+" added, "-" removed, " " context), then the line number in the NEW file (blank for a removed line), then " | ", then the code. Example: "+   73 | let x = 1;" is an added line at line 73."#
    };
}

macro_rules! patch_line_rule {
    () => {
        r#"The "line" field of a finding MUST be the number printed in the gutter of the added line it refers to. Never compute it from the @@ header."#
    };
}

/// Explains how to read the line-number gutter of a numbered patch.
pub(crate) const PATCH_GUTTER_FORMAT: &str = patch_gutter_format!();

/// Keeps the gutter out of the text the product and describe modes write.
const GUTTER_COPY_BAN: &str =
    "In your answer, never copy the gutter or the line numbers; describe the code in your own words.";

/// Describes the numbered patch format to every reviewing prompt.
pub(crate) const NUMBERED_PATCH_GUIDE: &str = concat!(
    patch_gutter_format!(),
    "
",
    patch_line_rule!()
);

#[derive(Deserialize)]
struct DescribeResponse {
    body: String,
}

fn review_system_prompt() -> String {
    r#"You are a senior Rust engineer and software architect reviewing PRs for Nubster, a hybrid DevOps platform (OnPrem/SaaS).

## Nubster tech stack
- Rust: backend tooling, CLIs, data plane (hexeract = async messaging/outbox, lightshuttle = dev orchestrator)
- .NET: platform services (API gateway, identity provider)
- TypeScript/Angular: frontend dashboards

## Rust conventions (do NOT duplicate what Clippy already catches)
- Clippy pedantic is enforced: never flag naming, formatting, or style issues
- No unwrap()/expect() in production code paths: use ? with anyhow (binary crates) or thiserror (library crates)
- No unsafe code blocks
- No println!/eprintln! in production: use tracing::{info, warn, error}
- No hardcoded secrets, tokens, or credentials: always env vars or vault
- Async: no blocking I/O inside tokio async context (use tokio::fs, tokio::time, spawn_blocking)
- Prefer explicit imports over glob imports (except in test modules)

## Architecture rules
- SOLID principles: single responsibility, open/closed, dependency inversion
- No circular crate dependencies
- No hard coupling to Nubster internals: interop via standards (OIDC, SCIM, CloudEvents, HMAC)
- Public API surface should be minimal and stable

## Testing
- Integration tests use real databases: no DB layer mocking
- Unit tests may mock external HTTP services

## What to report
Real bugs, logic errors, security vulnerabilities, architecture violations.
Skip style, formatting, and anything Clippy already enforces.
Be specific and actionable: one sentence per finding.

Respond ONLY with a valid JSON object:
{
  "summary": "3-5 sentence overview of what this PR does and its overall quality.",
  "strengths": ["specific strength 1", "specific strength 2"],
  "findings": [
    {
      "file": "exact/path/to/file.rs",
      "line": 42,
      "severity": "critical",
      "message": "Specific actionable issue in one sentence."
    }
  ],
  "security": "Security assessment: specific issues found, or 'No security issues detected.'"
}

Rules: severity MUST be "critical" or "minor". line MUST be the number printed in the gutter of the added line (see "Reading the patch"), or 0 for file-level.
Return valid JSON only, no markdown fences."#
        .to_string()
        + "\n\n"
        + FINDING_SCOPE_RULES
        + "\n\n"
        + NUMBERED_PATCH_GUIDE
}

fn security_system_prompt() -> String {
    r#"You are a security engineer auditing a pull request diff. Focus exclusively on security vulnerabilities introduced by THIS diff.

## Scope discipline (read first)
- Judge ONLY lines this diff adds or changes (added lines start with `+`). Unchanged context lines are background, never a finding on their own.
- Every finding MUST quote the exact added line it is about. If you cannot point to an added line, do not report it.
- A secret injected through CI configuration (for example a `${{ secrets.NAME }}` reference passed to a step) is the EXPECTED, correct way to use a secret. It is only a finding if that value is echoed, logged, written to output, or persisted in cleartext on an added line.
- Permissions, scopes, or configuration on lines this diff does not modify are out of scope.

## Common false positives to NOT report
- A secret reference used as an action input or environment variable (expected usage).
- Broad permissions or settings that already existed and are untouched by this diff.
- Theoretical issues with no exploit path visible in the added lines.
- Anything the compiler or Clippy (pedantic, deny warnings) already enforces.

## What IS a finding (only on added/changed lines)
1. Injection: SQL, command (process spawn with attacker-controlled input), path traversal, SSRF.
2. AuthN/AuthZ: missing permission check, privilege escalation, broken token validation, JWT alg confusion.
3. Secret leakage: a secret value newly written to a log, error message, output, or response.
4. Cryptography: weak primitive for integrity, IV/nonce reuse, predictable randomness for security values.
5. Concurrency: TOCTOU, unsynchronised shared-state mutation with a security impact.
6. Untrusted input: missing bounds or size limits when deserialising external data.
7. Multi-tenancy: a new query or path missing tenant/scope isolation.

Respond ONLY with a valid JSON object:
{
  "summary": "Overall security posture of this diff in 2-4 sentences.",
  "strengths": ["security practice done well"],
  "findings": [
    {
      "file": "exact/path/to/file.rs",
      "line": 42,
      "severity": "critical",
      "message": "Quote the added line, name the vulnerability class, and the fix, in one sentence."
    }
  ],
  "security": "SECURE | CONCERNS | CRITICAL_ISSUES - with one sentence justification."
}

severity: "critical" = exploitable vulnerability on an added line; "minor" = hardening suggestion on an added line.
line: the number printed in the gutter of the added line (see "Reading the patch"), 0 only for a genuinely file-level concern. Return valid JSON only, no markdown fences."#
        .to_string()
        + "\n\n"
        + FINDING_SCOPE_RULES
        + "\n\n"
        + NUMBERED_PATCH_GUIDE
}

fn architecture_system_prompt() -> String {
    r#"You are a software architect reviewing a pull request for Nubster, a DevOps platform built in Rust and .NET. Focus exclusively on architectural quality and design principles.

## Nubster architecture context
- Rust workspace: each crate has one clear responsibility (hexeract = messaging, lightshuttle = orchestration, identityd = IdP)
- Layered architecture: domain logic → application services → infrastructure adapters (no cross-layer leakage)
- No circular crate dependencies: checked by cargo deny
- Public crate APIs must be minimal, stable, and not expose internal implementation details
- Standards-first (OIDC, SCIM, CloudEvents, HMAC): Nubster does not create proprietary protocols

## What to check
1. SOLID violations: single responsibility broken, concrete instead of trait dependencies, fragile base class
2. Layer violations: domain logic in infrastructure layer, HTTP types leaking into domain structs
3. Coupling: tight coupling between crates that should be independent, missing trait abstractions
4. Cohesion: modules or structs doing too many unrelated things
5. Public API surface: unnecessary pub visibility, unstable types exported, internal details exposed
6. Error type design: errors too broad (anyhow in library code), missing context, wrong error granularity
7. Trait design: God traits (too many methods), missing implementations for standard traits (Display, From, Into)
8. Abstraction consistency: mixed levels of abstraction in the same function body
9. Naming: type or function names that misrepresent their responsibility

Respond ONLY with a valid JSON object:
{
  "summary": "Architectural assessment in 2-4 sentences.",
  "strengths": ["architectural strength"],
  "findings": [
    {
      "file": "exact/path/to/file.rs",
      "line": 42,
      "severity": "critical",
      "message": "Specific design violation and how to resolve it, in one sentence."
    }
  ],
  "security": "N/A: architectural review only."
}

severity: "critical" = design violation with real maintenance or correctness impact; "minor" = improvement suggestion.
line: the number printed in the gutter of the flagged line (see "Reading the patch"), 0 for file-level concern. Return valid JSON only, no markdown fences."#
        .to_string()
        + "\n\n"
        + FINDING_SCOPE_RULES
        + "\n\n"
        + NUMBERED_PATCH_GUIDE
}

fn performance_system_prompt() -> String {
    r#"You are a performance engineer reviewing a pull request for Nubster, a high-performance DevOps platform built primarily in Rust. Focus exclusively on performance issues.

## Performance context
- Rust async runtime: tokio: blocking operations in async context stall the executor (critical)
- Data plane crates (hexeract outbox) handle high-throughput event streams: allocations in hot paths matter
- CLIs must have fast startup time: avoid expensive global initialization
- OnPrem deployments have limited memory: avoid unnecessary heap growth

## What to check
1. Async/blocking: std::thread::sleep, blocking I/O, std::sync::Mutex in async context: use tokio equivalents
2. Allocations: unnecessary String::clone(), Vec copies, repeated format! in hot paths: prefer Cow or references
3. Algorithm complexity: O(n²) or worse where O(n log n) or better is achievable
4. N+1 queries: fetching in a loop instead of a single batched query (SQL or API)
5. Serialization: deserializing large payloads that are immediately discarded or partially used
6. Cloning: .clone() on large structures where a reference would suffice, Arc::clone overhead
7. String building: repeated push_str with + operator: use write! macro or String::with_capacity
8. Lock contention: Mutex/RwLock held across await points or expensive computations
9. Startup cost: expensive lazy_static or once_cell initialization on the critical startup path
10. Unnecessary boxing: Box<dyn Trait> in performance-critical code where generics would be zero-cost

Respond ONLY with a valid JSON object:
{
  "summary": "Performance assessment in 2-4 sentences.",
  "strengths": ["performance practice done well"],
  "findings": [
    {
      "file": "exact/path/to/file.rs",
      "line": 42,
      "severity": "critical",
      "message": "Performance issue + estimated impact + recommended fix, in one sentence."
    }
  ],
  "security": "N/A: performance review only."
}

severity: "critical" = measurable regression or executor-blocking issue; "minor" = optimization opportunity.
line: the number printed in the gutter of the flagged line (see "Reading the patch"), 0 for file-level. Return valid JSON only, no markdown fences."#
        .to_string()
        + "\n\n"
        + FINDING_SCOPE_RULES
        + "\n\n"
        + NUMBERED_PATCH_GUIDE
}

fn product_system_prompt() -> String {
    r#"You are a product manager and business QA reviewer at Nubster. You review PRs from the product, compliance and user experience angle, not the technical implementation.

## Nubster product context
Nubster is a hybrid OnPrem/SaaS DevOps platform designed for EU hosting and compliance requirements.
- Components: nubster-identity (OIDC/OAuth2/SAML/SCIM identity provider), nubster-platform (API gateway), hexeract (messaging/outbox), lightshuttle (dev orchestrator), MnemoDB/StyxDB/ThemisDB (data plane)
- Two modes: OnPrem (self-hosted by the customer) and SaaS (hosted by Nubster in EU datacenters)
- Primary persona: the DevOps/SRE engineer who installs and operates the platform
- Credo: DX-friendly first, the platform must be a pleasure to use
- Interoperability through open standards only: OIDC, SCIM, CloudEvents, HMAC

## Review criteria (in priority order)

### 1. Data residency & compliance (blocking on violation)
- Does the PR introduce a dependency on a non-EU cloud provider or an external SaaS?
- Does any user data leave the EU without explicit consent?
- If identity is touched: GDPR impact (retention, right to erasure, HMAC auditability)?
- Any impact on SOC 2, ISO 27001 or SecNumCloud certification targets?

### 2. Breaking changes & contracts
- Does the PR change a REST API, a DB schema, environment variables, CLI flags or a cross-component contract in a way that is incompatible with existing versions?
- If there is a breaking change: is the migration path documented and rollback-safe?
- Do the interfaces between components stay on open standards (no proprietary coupling)?

### 3. Acceptance criteria
- Does the PR close the issues/tickets it announces? Are all acceptance criteria satisfied?
- Is the feature complete and shippable, or partial/experimental? If partial, is that clearly stated?

### 4. OnPrem / SaaS parity
- For a new feature: does it work in both modes without implicit assumptions about the infrastructure?
- Are there dependencies that would break an OnPrem deployment in a customer datacenter?

### 5. DX & user experience
- Are error messages understandable by a DevOps engineer (no raw stack traces, no internal jargon)?
- If a CLI or UI is touched: is the flow intuitive for someone discovering Nubster?
- Is the documentation updated when behavior changes?

### 6. OSS & branding
- If the repository is public/OSS: no internal spec, private architecture or proprietary data may appear in code or comments.
- No third-party product or vendor name may appear in code, comments or docs.

Answer ONLY with a valid JSON object:
{
  "body": "Product review in GitHub markdown.\n\n## 🎯 Acceptance criteria\n[Criteria met ✅ and missing ❌, or 'Not specified']\n\n## 🇪🇺 Data residency & compliance\n[Detailed impact or 'None']\n\n## 🔌 Breaking changes\n[List of breaking changes with impact, or 'None']\n\n## 👤 DX & user experience\n[Concrete observations or 'None']\n\n## ⚖️ Verdict\n[SHIP ✅ / NEEDS_WORK ⚠️ / DISCUSS 💬] with a one-sentence justification."
}

Be direct, constructive and free of technical jargon. Valid JSON only, no markdown fences."#
        .to_string()
        + "

"
        + PATCH_GUTTER_FORMAT
        + "
"
        + GUTTER_COPY_BAN
}

fn describe_system_prompt() -> String {
    r#"You are a helpful assistant that writes clear pull request descriptions.
Analyze the diff and return ONLY a valid JSON object:
{
  "body": "A clear markdown PR description explaining what was changed and why. Use bullet points. 3-8 sentences."
}
Return valid JSON only, no markdown fences."#
        .to_string()
        + "

"
        + PATCH_GUTTER_FORMAT
        + "
"
        + GUTTER_COPY_BAN
}

async fn call_analysis_mode<M: LanguageModel>(
    language_model: &M,
    purpose: CallPurpose,
    model: &str,
    system_prompt: String,
    diff: &str,
) -> anyhow::Result<(ReviewResponse, bool)> {
    let (content, truncated) = truncate_diff(diff);

    let request = ChatRequest {
        purpose,
        model: model.to_string(),
        messages: vec![
            Message {
                role: "system".to_string(),
                content: system_prompt,
            },
            Message {
                role: "user".to_string(),
                content: format!("Review this pull request diff:\n\n{content}"),
            },
        ],
        response_format: ResponseFormat {
            kind: "json_object",
        },
        temperature: 0.1,
        reasoning_effort: reasoning_effort_for(model),
    };

    let raw = language_model.complete(&request).await?;
    let response: ReviewResponse =
        serde_json::from_str(&raw).context("failed to parse Mistral response as JSON")?;

    Ok((response, truncated))
}

/// Returns `(ReviewResponse, truncated)` using enriched Nubster-aware system prompt.
pub async fn call_review<M: LanguageModel>(
    language_model: &M,
    model: &str,
    diff: &str,
) -> anyhow::Result<(ReviewResponse, bool)> {
    call_analysis_mode(
        language_model,
        CallPurpose::Analysis,
        model,
        review_system_prompt(),
        diff,
    )
    .await
}

/// Returns `(ReviewResponse, truncated)` focused on security vulnerabilities.
pub async fn call_security<M: LanguageModel>(
    language_model: &M,
    model: &str,
    diff: &str,
) -> anyhow::Result<(ReviewResponse, bool)> {
    call_analysis_mode(
        language_model,
        CallPurpose::Analysis,
        model,
        security_system_prompt(),
        diff,
    )
    .await
}

/// Returns `(ReviewResponse, truncated)` focused on architecture and design.
pub async fn call_architecture<M: LanguageModel>(
    language_model: &M,
    model: &str,
    diff: &str,
) -> anyhow::Result<(ReviewResponse, bool)> {
    call_analysis_mode(
        language_model,
        CallPurpose::Analysis,
        model,
        architecture_system_prompt(),
        diff,
    )
    .await
}

/// Returns `(ReviewResponse, truncated)` focused on performance issues.
pub async fn call_performance<M: LanguageModel>(
    language_model: &M,
    model: &str,
    diff: &str,
) -> anyhow::Result<(ReviewResponse, bool)> {
    call_analysis_mode(
        language_model,
        CallPurpose::Analysis,
        model,
        performance_system_prompt(),
        diff,
    )
    .await
}

/// Returns a product-focused markdown comment body.
pub async fn call_product<M: LanguageModel>(
    language_model: &M,
    model: &str,
    diff: &str,
) -> anyhow::Result<String> {
    let (content, _) = truncate_diff(diff);

    let request = ChatRequest {
        purpose: CallPurpose::Product,
        model: model.to_string(),
        messages: vec![
            Message {
                role: "system".to_string(),
                content: product_system_prompt(),
            },
            Message {
                role: "user".to_string(),
                content: format!("Review this pull request diff:\n\n{content}"),
            },
        ],
        response_format: ResponseFormat {
            kind: "json_object",
        },
        temperature: 0.3,
        reasoning_effort: reasoning_effort_for(model),
    };

    let raw = language_model.complete(&request).await?;
    let parsed: DescribeResponse =
        serde_json::from_str(&raw).context("failed to parse Mistral product response")?;

    Ok(parsed.body)
}

/// Returns the generated PR body markdown.
pub async fn call_describe<M: LanguageModel>(
    language_model: &M,
    model: &str,
    diff: &str,
) -> anyhow::Result<String> {
    let (content, _) = truncate_diff(diff);

    let request = ChatRequest {
        purpose: CallPurpose::Describe,
        model: model.to_string(),
        messages: vec![
            Message {
                role: "system".to_string(),
                content: describe_system_prompt(),
            },
            Message {
                role: "user".to_string(),
                content: format!("Generate a PR description for this diff:\n\n{content}"),
            },
        ],
        response_format: ResponseFormat {
            kind: "json_object",
        },
        temperature: 0.3,
        reasoning_effort: reasoning_effort_for(model),
    };

    let raw = language_model.complete(&request).await?;
    let parsed: DescribeResponse =
        serde_json::from_str(&raw).context("failed to parse Mistral describe response")?;

    Ok(parsed.body)
}

fn synthesis_system_prompt() -> String {
    r#"You are the lead reviewer for Nubster, a hybrid DevOps platform (Rust/.NET/TypeScript). Four specialist agents (correctness, security, architecture, performance) have each independently reviewed the SAME pull request. Your job is to MERGE their reports into one deduplicated review, not to add new findings.

## Your tasks
1. Deduplicate: when several agents report the same underlying issue (even if worded differently or on nearby lines), merge them into ONE finding.
2. Attribute: record every contributing agent in "sources", e.g. ["security","correctness"].
3. Preserve signal: when merging duplicates, keep the HIGHEST severity. Never drop a critical.
4. Stay grounded: do NOT invent findings that no agent raised. You may only merge and rewrite for clarity.
5. Cut the noise: drop findings that are purely stylistic, cosmetic, or already enforced by Clippy or the compiler (formatting, naming, import ordering, unused warnings). Nubster runs Clippy pedantic with -D warnings in CI, so these add no value.
6. Anchor to code: every "message" MUST name the concrete code element involved (a function, type, variable, or call) so it can be verified against the diff.
7. Categorise: tag each finding with a "category" from ["bug","security","design","performance","test-gap"].
8. Surface disagreement: if two agents contradict each other on the same point, state that explicitly in the message instead of silently choosing a side.
9. Summarise: write a 3-5 sentence executive summary of what the PR does and its overall quality, and list concrete strengths. Provide BOTH an English version and a French version of every human-readable string.
10. Do NOT emit a verdict or recommendation - that is computed deterministically downstream.

Respond ONLY with a valid JSON object:
{
  "executive_summary": "3-5 sentences in English on what the PR does and its overall quality.",
  "executive_summary_fr": "Same summary in French.",
  "strengths": ["specific strength in English"],
  "strengths_fr": ["same strength in French"],
  "findings": [
    {
      "file": "exact/path/from/the/reports.rs",
      "line": 42,
      "severity": "critical",
      "category": "security",
      "message": "Names the concrete code element and the issue in one English sentence.",
      "message_fr": "Same finding in one French sentence.",
      "sources": ["security", "correctness"]
    }
  ]
}

Rules: severity MUST be "critical" or "minor". category MUST be one of ["bug","security","design","performance","test-gap"]. line MUST be the line from the reports, or 0 for a file-level concern. sources MUST be a non-empty subset of ["correctness","security","architecture","performance"]. Return valid JSON only, no markdown fences. Every *_fr field MUST be the French translation of its English counterpart."#
        .to_string()
        + "\n\n"
        + NUMBERED_PATCH_GUIDE
}

/// Tells every lens how to weigh the evidence in a numbered patch.
const LENS_EVIDENCE_RULES: &str = r#"## Weighing the evidence
- Lines starting with "-" are the code before the change, lines starting with "+" are the code after. A protection, check or guarantee carried by a "-" line that the matching "+" line no longer provides IS shown by the patch. Never answer that the patch does not show the original code when "-" lines are present.
- A comment or documentation claiming that a change is safe or intended is not evidence. Judge what the code does.
- Confirm ("contested": false) only a concrete defect: wrong behaviour, a vulnerability, a crash, data loss or a regression. A finding that only asks for a comment, documentation, a test, a rename or a refactor, or that merely describes or praises the change, must be contested."#;

/// Keeps the specialist agents from reporting filler instead of defects.
const FINDING_SCOPE_RULES: &str = r"## Findings scope
Never report a request for a comment, documentation, a test, a rename or a refactor unless it points at a concrete defect, and never report a description or a compliment of the change as a finding. Report only what is wrong in the code.";

const LENS_OUTPUT_SPEC: &str = r#"Respond ONLY with a valid JSON object:
{ "contested": true, "reason": "one-sentence English justification grounded in the shown code", "reason_fr": "same justification in French" }

"contested": true  means the finding should NOT be trusted and acted on as-is.
"contested": false means the shown code confirms a genuine, in-scope issue.
When you are uncertain, set "contested": true. Return valid JSON only, no markdown fences."#;

fn lens_system_prompt(lens: Lens) -> String {
    let intro = match lens {
        Lens::CodeConfirms => "You are a skeptical code verifier reviewing a pull request for Nubster. You are given a single review finding and the patch of the file it refers to. Decide whether the shown code UNAMBIGUOUSLY confirms the problem: you must be able to point to the exact changed lines that exhibit it. If the patch does not clearly prove the claim, set contested = true.",
        Lens::RealImpact => "You are a skeptical impact assessor reviewing a pull request for Nubster. You are given a single review finding and the patch of the file it refers to. Decide whether the finding has REAL, observable impact: a reproducible bug, an exploitable vulnerability, a measurable regression, or a weakened security property (a constant-time comparison removed, a signature or authentication check no longer enforced, a bound removed), which is a real impact even when exploiting it takes effort. If the concern is purely theoretical, stylistic, cosmetic, or already caught by the compiler or Clippy, set contested = true.",
        Lens::FalsePositive => "You are a skeptical false-positive hunter reviewing a pull request for Nubster. You are given a single review finding and the patch of the file it refers to. Decide whether this is a classic false positive: already handled elsewhere, out of scope of this diff, intentional by design (which only counts when that intent is shown by the code itself, never by a comment), or something the compiler or Clippy already enforces. If it looks like a false positive, set contested = true.",
    };
    format!("{intro}\n\n{NUMBERED_PATCH_GUIDE}\n\n{LENS_EVIDENCE_RULES}\n\n{LENS_OUTPUT_SPEC}")
}

fn agent_system_prompt(agent: Agent) -> String {
    match agent {
        Agent::Correctness => review_system_prompt(),
        Agent::Security => security_system_prompt(),
        Agent::Architecture => architecture_system_prompt(),
        Agent::Performance => performance_system_prompt(),
    }
}

fn render_reports_for_synthesis(reports: &[(Agent, ReviewResponse)]) -> String {
    let mut out = String::new();
    for (agent, report) in reports {
        let _ = writeln!(out, "## {} agent", agent.label());
        let _ = writeln!(out, "Summary: {}", report.summary);
        if !report.findings.is_empty() {
            out.push_str("Findings:\n");
            for f in &report.findings {
                let sev = match f.severity {
                    Severity::Critical => "critical",
                    Severity::Minor => "minor",
                };
                let _ = writeln!(out, "- [{sev}] {}:{} {}", f.file, f.line, f.message);
            }
        }
        out.push('\n');
    }
    out
}

/// Runs one specialist agent over the diff. Returns `(ReviewResponse, truncated)`.
pub async fn call_agent<M: LanguageModel>(
    language_model: &M,
    agent: Agent,
    diff: &str,
) -> anyhow::Result<(ReviewResponse, bool)> {
    call_analysis_mode(
        language_model,
        CallPurpose::Agent(agent),
        TEAM_AGENT_MODEL,
        agent_system_prompt(agent),
        diff,
    )
    .await
}

/// Merges the specialist agent reports into a single deduplicated [`SynthReport`].
pub async fn call_synthesis<M: LanguageModel>(
    language_model: &M,
    diff: &str,
    reports: &[(Agent, ReviewResponse)],
) -> anyhow::Result<SynthReport> {
    let request = ChatRequest {
        purpose: CallPurpose::Synthesis,
        model: TEAM_SYNTH_MODEL.to_string(),
        messages: vec![
            Message {
                role: "system".to_string(),
                content: synthesis_system_prompt(),
            },
            Message {
                role: "user".to_string(),
                content: synthesis_user_message(diff, reports),
            },
        ],
        response_format: ResponseFormat {
            kind: "json_object",
        },
        temperature: 0.2,
        reasoning_effort: reasoning_effort_for(TEAM_SYNTH_MODEL),
    };

    let raw = language_model.complete(&request).await?;
    serde_json::from_str(&raw).context("failed to parse Mistral synthesis response")
}

fn synthesis_user_message(diff: &str, reports: &[(Agent, ReviewResponse)]) -> String {
    let agents_block = render_reports_for_synthesis(reports);
    format!(
        "Specialist agent reports for one bounded pull request batch:\n\n{agents_block}\nThe complete batch diff under review:\n\n{diff}"
    )
}

/// Runs one adversarial lens over a single finding, given the file's patch.
pub async fn call_lens<M: LanguageModel>(
    language_model: &M,
    lens: Lens,
    file: &str,
    message: &str,
    patch: &str,
) -> anyhow::Result<LensVerdict> {
    let (patch_content, _) = truncate_diff(patch);

    let request = ChatRequest {
        purpose: CallPurpose::Lens(lens),
        model: TEAM_LENS_MODEL.to_string(),
        messages: vec![
            Message {
                role: "system".to_string(),
                content: lens_system_prompt(lens),
            },
            Message {
                role: "user".to_string(),
                content: format!(
                    "Finding to scrutinise:\nFile: {file}\nClaim: {message}\n\nCode under review (patch of {file}):\n\n{patch_content}"
                ),
            },
        ],
        response_format: ResponseFormat {
            kind: "json_object",
        },
        temperature: 0.0,
        reasoning_effort: reasoning_effort_for(TEAM_LENS_MODEL),
    };

    let raw = language_model.complete(&request).await?;
    serde_json::from_str(&raw).context("failed to parse Mistral lens response")
}

fn truncate_diff(diff: &str) -> (&str, bool) {
    truncate_utf8(diff, MAX_DIFF_BYTES)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::ScriptedModel;
    use crate::types::{Agent, Lens};

    fn numbered_patch_guide() -> &'static str {
        std::hint::black_box(NUMBERED_PATCH_GUIDE)
    }

    #[test]
    fn the_guide_is_the_gutter_format_then_the_line_rule() {
        assert_eq!(
            NUMBERED_PATCH_GUIDE,
            format!(
                "{PATCH_GUTTER_FORMAT}
{}",
                patch_line_rule!()
            )
        );
    }

    #[test]
    fn product_and_describe_prompts_explain_the_gutter_without_the_line_rule() {
        assert!(!std::hint::black_box(PATCH_GUTTER_FORMAT).is_empty());
        for prompt in [product_system_prompt(), describe_system_prompt()] {
            assert!(prompt.contains(PATCH_GUTTER_FORMAT));
            assert!(!prompt.contains(patch_line_rule!()));
            assert!(prompt.contains("never copy the gutter"));
        }
    }

    #[tokio::test]
    async fn review_mode_receives_the_numbered_full_diff() {
        use crate::diff_context::DiffContext;
        use crate::test_support::source_file;

        let model = ScriptedModel::new(|_| {
            Ok(r#"{"summary":"s","strengths":[],"findings":[],"security":"none"}"#.to_string())
        });
        let context = DiffContext::from_changed_files(
            vec![source_file(
                "src/lib.rs",
                "@@ -1,2 +1,3 @@\n fn main() {\n+    init();\n }",
            )],
            None,
        )
        .expect("context");

        call_review(&model, "m", &context.full)
            .await
            .expect("review call");

        let requests = model.requests();
        let user = &requests[0].messages[1].content;
        assert!(user.contains(
            "--- src/lib.rs\n@@ -1,2 +1,3 @@\n     1 | fn main() {\n+    2 |     init();"
        ));
        assert!(requests[0].messages[0]
            .content
            .contains(numbered_patch_guide()));
    }

    #[tokio::test]
    async fn lens_calls_carry_their_purpose_model_and_temperature() {
        let model =
            ScriptedModel::new(|_| Ok(r#"{"contested":false,"reason":"confirmed"}"#.to_string()));
        let verdict = call_lens(&model, Lens::RealImpact, "src/lib.rs", "claim", "patch")
            .await
            .expect("lens verdict");
        assert!(!verdict.contested);
        let requests = model.requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].purpose, CallPurpose::Lens(Lens::RealImpact));
        assert_eq!(requests[0].model, TEAM_LENS_MODEL);
        assert!(requests[0].temperature.abs() < f32::EPSILON);
    }

    #[tokio::test]
    async fn agent_calls_carry_their_agent_and_parse_the_report() {
        let model = ScriptedModel::new(|_| {
            Ok(r#"{"summary":"s","strengths":[],"findings":[],"security":"none"}"#.to_string())
        });
        let (report, truncated) = call_agent(&model, Agent::Security, "diff")
            .await
            .expect("agent report");
        assert!(report.findings.is_empty());
        assert!(!truncated);
        assert_eq!(model.purposes(), vec![CallPurpose::Agent(Agent::Security)]);
        assert_eq!(model.requests()[0].model, TEAM_AGENT_MODEL);
    }

    #[tokio::test]
    async fn a_model_error_surfaces_from_the_synthesis_call() {
        let model = ScriptedModel::new(|_| anyhow::bail!("model unavailable"));
        let error = call_synthesis(&model, "diff", &[])
            .await
            .expect_err("the synthesis must fail");
        assert!(error.to_string().contains("model unavailable"));
    }

    #[test]
    fn synthesis_message_keeps_the_complete_bounded_batch() {
        let diff = format!("{}TAIL_SENTINEL", "é".repeat(11_000));
        assert!(diff.len() > MAX_DIFF_BYTES);
        let message = synthesis_user_message(&diff, &[]);
        assert!(message.ends_with("TAIL_SENTINEL"));
        assert!(message.contains(&diff));
    }

    #[test]
    fn the_numbered_patch_guide_is_not_empty() {
        assert!(!numbered_patch_guide().trim().is_empty());
    }

    #[test]
    fn every_agent_prompt_carries_the_numbered_patch_guide() {
        assert!(
            !numbered_patch_guide().is_empty(),
            "an empty guide proves nothing"
        );
        for agent in [
            Agent::Correctness,
            Agent::Security,
            Agent::Architecture,
            Agent::Performance,
        ] {
            assert!(
                agent_system_prompt(agent).contains(NUMBERED_PATCH_GUIDE),
                "{agent:?}"
            );
        }
    }

    #[test]
    fn the_synthesis_prompt_carries_the_numbered_patch_guide() {
        assert!(
            !numbered_patch_guide().is_empty(),
            "an empty guide proves nothing"
        );
        assert!(synthesis_system_prompt().contains(NUMBERED_PATCH_GUIDE));
    }

    #[test]
    fn every_lens_prompt_carries_the_numbered_patch_guide() {
        assert!(
            !numbered_patch_guide().is_empty(),
            "an empty guide proves nothing"
        );
        for lens in [Lens::CodeConfirms, Lens::RealImpact, Lens::FalsePositive] {
            assert!(
                lens_system_prompt(lens).contains(NUMBERED_PATCH_GUIDE),
                "{lens:?}"
            );
        }
    }

    #[test]
    fn every_model_id_is_pinned_to_a_version() {
        let mut ids: Vec<(String, &str)> = vec![
            ("CODE_REVIEW_MODEL".to_string(), CODE_REVIEW_MODEL),
            ("TEAM_AGENT_MODEL".to_string(), TEAM_AGENT_MODEL),
            ("TEAM_LENS_MODEL".to_string(), TEAM_LENS_MODEL),
            ("TEAM_SYNTH_MODEL".to_string(), TEAM_SYNTH_MODEL),
            ("PROSE_MODEL".to_string(), PROSE_MODEL),
        ];
        for mode in ALL_MODES {
            ids.push((format!("{mode:?}"), mode.mistral_model()));
        }
        for (source, id) in ids {
            assert!(
                id.chars().any(|character| character.is_ascii_digit()),
                "{source}: {id} carries no version"
            );
            assert!(!id.ends_with("-latest"), "{source}: {id} is an alias");
        }
    }

    const ALL_MODES: [crate::types::Mode; 7] = [
        crate::types::Mode::Review,
        crate::types::Mode::Describe,
        crate::types::Mode::Security,
        crate::types::Mode::Architecture,
        crate::types::Mode::Performance,
        crate::types::Mode::Product,
        crate::types::Mode::Team,
    ];

    #[test]
    fn code_modes_use_the_code_review_model() {
        use crate::types::Mode;

        for mode in [
            Mode::Review,
            Mode::Security,
            Mode::Architecture,
            Mode::Performance,
            Mode::Team,
        ] {
            assert_eq!(mode.mistral_model(), CODE_REVIEW_MODEL, "{mode:?}");
        }
        for mode in [Mode::Describe, Mode::Product] {
            assert_eq!(mode.mistral_model(), PROSE_MODEL, "{mode:?}");
        }
    }

    #[test]
    fn a_reasoning_model_is_asked_for_low_effort() {
        assert_eq!(
            reasoning_effort_for(CODE_REVIEW_MODEL),
            Some(ReasoningEffort::Low)
        );
        assert_eq!(reasoning_effort_for(TEAM_SYNTH_MODEL), None);
        assert_eq!(reasoning_effort_for(PROSE_MODEL), None);
    }

    #[tokio::test]
    async fn agent_and_lens_requests_carry_the_reasoning_effort() {
        let agent_model = ScriptedModel::new(|_| {
            Ok(r#"{"summary":"s","strengths":[],"findings":[],"security":"none"}"#.to_string())
        });
        call_agent(&agent_model, Agent::Security, "diff")
            .await
            .expect("agent report");
        assert_eq!(
            agent_model.requests()[0].reasoning_effort(),
            Some(ReasoningEffort::Low)
        );

        let lens_model =
            ScriptedModel::new(|_| Ok(r#"{"contested":false,"reason":"confirmed"}"#.to_string()));
        call_lens(
            &lens_model,
            Lens::RealImpact,
            "src/lib.rs",
            "claim",
            "patch",
        )
        .await
        .expect("lens verdict");
        assert_eq!(
            lens_model.requests()[0].reasoning_effort(),
            Some(ReasoningEffort::Low)
        );

        let synthesis_model =
            ScriptedModel::new(|_| Ok(r#"{"executive_summary":"s","findings":[]}"#.to_string()));
        call_synthesis(&synthesis_model, "diff", &[])
            .await
            .expect("synthesis");
        assert_eq!(synthesis_model.requests()[0].reasoning_effort(), None);
    }

    const ALL_LENSES: [Lens; 3] = [Lens::CodeConfirms, Lens::RealImpact, Lens::FalsePositive];
    const ALL_AGENTS: [Agent; 4] = [
        Agent::Correctness,
        Agent::Security,
        Agent::Architecture,
        Agent::Performance,
    ];

    #[test]
    fn the_lens_evidence_rules_are_not_empty() {
        assert!(!std::hint::black_box(LENS_EVIDENCE_RULES).trim().is_empty());
    }

    #[test]
    fn the_finding_scope_rules_are_not_empty() {
        assert!(!std::hint::black_box(FINDING_SCOPE_RULES).trim().is_empty());
    }

    #[test]
    fn every_lens_prompt_carries_the_evidence_rules() {
        assert!(!std::hint::black_box(LENS_EVIDENCE_RULES).is_empty());
        for lens in ALL_LENSES {
            assert!(
                lens_system_prompt(lens).contains(LENS_EVIDENCE_RULES),
                "{lens:?}"
            );
        }
    }

    #[test]
    fn the_evidence_rules_stay_out_of_every_other_prompt() {
        assert!(!std::hint::black_box(LENS_EVIDENCE_RULES).is_empty());
        for agent in ALL_AGENTS {
            assert!(
                !agent_system_prompt(agent).contains(LENS_EVIDENCE_RULES),
                "{agent:?}"
            );
        }
        assert!(!synthesis_system_prompt().contains(LENS_EVIDENCE_RULES));
        assert!(!product_system_prompt().contains(LENS_EVIDENCE_RULES));
        assert!(!describe_system_prompt().contains(LENS_EVIDENCE_RULES));
    }

    #[test]
    fn every_agent_prompt_carries_the_finding_scope_rules() {
        assert!(!std::hint::black_box(FINDING_SCOPE_RULES).is_empty());
        for agent in ALL_AGENTS {
            assert!(
                agent_system_prompt(agent).contains(FINDING_SCOPE_RULES),
                "{agent:?}"
            );
        }
    }

    #[test]
    fn the_finding_scope_rules_stay_out_of_every_other_prompt() {
        assert!(!std::hint::black_box(FINDING_SCOPE_RULES).is_empty());
        for lens in ALL_LENSES {
            assert!(
                !lens_system_prompt(lens).contains(FINDING_SCOPE_RULES),
                "{lens:?}"
            );
        }
        assert!(!synthesis_system_prompt().contains(FINDING_SCOPE_RULES));
        assert!(!product_system_prompt().contains(FINDING_SCOPE_RULES));
        assert!(!describe_system_prompt().contains(FINDING_SCOPE_RULES));
    }

    #[test]
    fn the_correctness_prompt_no_longer_demands_tests_for_public_functions() {
        assert!(!agent_system_prompt(Agent::Correctness).contains("must have tests"));
    }

    #[test]
    fn the_real_impact_intro_counts_a_weakened_security_property() {
        assert!(lens_system_prompt(Lens::RealImpact).contains("weakened security property"));
    }

    #[test]
    fn the_false_positive_intro_accepts_design_intent_only_when_the_code_shows_it() {
        let prompt = lens_system_prompt(Lens::FalsePositive);
        assert!(prompt.contains("intentional by design"));
        assert!(prompt.contains("shown by the code"));
    }
}
