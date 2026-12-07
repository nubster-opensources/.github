//! Pull request review and description tooling powered by the Mistral API.

#![warn(missing_docs)]

mod batching;
mod diff_context;
mod github;
mod github_http;
mod head_file_source;
mod language_model;
mod mistral;
mod mistral_http;
mod numbered_patch;
mod review;
mod team;
mod team_cache;
mod team_review;
#[cfg(test)]
mod test_support;
mod text;
mod token_usage;
mod types;

pub use diff_context::DiffContext;
pub use head_file_source::HeadFileSource;
pub use language_model::{CallPurpose, ChatRequest, LanguageModel, Message};
pub use mistral_http::MistralHttp;
pub use team_review::{run_team_review, TeamOutcome, TeamReview, TeamReviewInput};
pub use token_usage::TokenUsage;
pub use types::{
    Agent, Category, ChangedFile, ChangedFileStatus, CoverageGap, CoverageGapKind, FindingVerdict,
    Lens, PatchAvailability, ReviewPriority, Severity, SynthFinding, Verdict,
};

use anyhow::Context;
use github::InlineComment;
use types::Mode;

struct Clients {
    github: github_http::GitHubHttp,
    github_token: String,
    mistral: std::sync::Arc<mistral_http::MistralHttp>,
}

/// Runs the mode selected by `AI_MODE` against the pull request named by the
/// GitHub Actions environment.
///
/// # Errors
///
/// Returns an error when the environment is incomplete or invalid, or when a
/// review step fails.
pub async fn run_from_env() -> anyhow::Result<()> {
    let mode = Mode::from_env()?;

    let pr_number: u64 = std::env::var("PR_NUMBER")
        .context("PR_NUMBER not set")?
        .parse()
        .context("PR_NUMBER must be a number")?;

    let repository = std::env::var("GITHUB_REPOSITORY").context("GITHUB_REPOSITORY not set")?;
    let (owner, repo) = repository
        .split_once('/')
        .context("GITHUB_REPOSITORY must be in owner/repo format")?;

    let github_token = std::env::var("GITHUB_TOKEN").context("GITHUB_TOKEN not set")?;
    let mistral_key = require_mistral_api_key(
        std::env::var("MISTRAL_API_KEY").context("MISTRAL_API_KEY not set")?,
    )?;

    let clients = Clients {
        github: github_http::GitHubHttp::new(github_token.clone())?,
        github_token,
        mistral: std::sync::Arc::new(mistral_http::MistralHttp::new(mistral_key)?),
    };

    match mode {
        Mode::Review | Mode::Security | Mode::Architecture | Mode::Performance => {
            run_analysis(&mode, &clients, owner, repo, pr_number).await?;
        }
        Mode::Product => {
            run_product(&clients, owner, repo, pr_number).await?;
        }
        Mode::Describe => {
            run_describe(&clients, owner, repo, pr_number).await?;
        }
        Mode::Team => {
            team::run_team(&clients, owner, repo, pr_number).await?;
        }
    }

    Ok(())
}

fn require_mistral_api_key(mistral_api_key: String) -> anyhow::Result<String> {
    if mistral_api_key.trim().is_empty() {
        anyhow::bail!("MISTRAL_API_KEY is empty")
    }
    Ok(mistral_api_key)
}

async fn run_analysis(
    mode: &Mode,
    clients: &Clients,
    owner: &str,
    repo: &str,
    pr_number: u64,
) -> anyhow::Result<()> {
    let model = mode.mistral_model();
    let marker = mode.comment_marker();
    let label = mode.display_label();

    println!("Fetching PR #{pr_number} diff…");
    let ctx = github::fetch_diff_context(&clients.github, owner, repo, pr_number).await?;
    let diff = &ctx.full;

    if diff.trim().is_empty() {
        println!("Empty diff: nothing to review.");
        return Ok(());
    }

    println!("Calling Mistral ({model}): {label}…");
    let (response, truncated) = match mode {
        Mode::Review => mistral::call_review(clients.mistral.as_ref(), model, diff).await?,
        Mode::Security => mistral::call_security(clients.mistral.as_ref(), model, diff).await?,
        Mode::Architecture => {
            mistral::call_architecture(clients.mistral.as_ref(), model, diff).await?
        }
        Mode::Performance => {
            mistral::call_performance(clients.mistral.as_ref(), model, diff).await?
        }
        _ => unreachable!(),
    };

    let global_body =
        review::render_global_comment(&response, ctx.file_count, model, truncated, marker, label);
    println!("Upserting global comment…");
    github::upsert_global_comment(
        &clients.github,
        owner,
        repo,
        pr_number,
        &global_body,
        marker,
    )
    .await?;

    let inline: Vec<_> = review::inline_findings(&response)
        .into_iter()
        .filter(|finding| ctx.line_is_added_at(&finding.file, finding.line) == Some(true))
        .collect();
    let head_sha = github::fetch_head_sha(&clients.github, owner, repo, pr_number).await?;
    let comments: Vec<InlineComment> = inline
        .into_iter()
        .map(|f| InlineComment {
            path: f.file.clone(),
            line: f.line,
            body: f.message.clone(),
        })
        .collect();

    println!("Upserting {} inline comment(s)…", comments.len());
    github::upsert_inline_comments(
        &clients.github_token,
        owner,
        repo,
        pr_number,
        &head_sha,
        marker,
        &comments,
    )
    .await?;

    println!("{label} complete.");
    Ok(())
}

async fn run_product(
    clients: &Clients,
    owner: &str,
    repo: &str,
    pr_number: u64,
) -> anyhow::Result<()> {
    let model = Mode::Product.mistral_model();
    let marker = Mode::Product.comment_marker();
    let label = Mode::Product.display_label();

    println!("Fetching PR #{pr_number} diff for product review…");
    let (diff, _) = github::fetch_diff(&clients.github, owner, repo, pr_number).await?;

    if diff.trim().is_empty() {
        println!("Empty diff: nothing to review.");
        return Ok(());
    }

    println!("Calling Mistral ({model}): {label}…");
    let body = mistral::call_product(clients.mistral.as_ref(), model, &diff).await?;

    let full_body = format!("{marker}\n{body}");
    println!("Upserting product comment…");
    github::upsert_global_comment(&clients.github, owner, repo, pr_number, &full_body, marker)
        .await?;

    println!("{label} complete.");
    Ok(())
}

async fn run_describe(
    clients: &Clients,
    owner: &str,
    repo: &str,
    pr_number: u64,
) -> anyhow::Result<()> {
    let current_body = github::fetch_pr_body(&clients.github, owner, repo, pr_number).await?;
    let is_empty = current_body.trim().is_empty() || current_body.trim().starts_with("<!--");

    if !is_empty {
        println!("PR body already set: skipping describe mode.");
        return Ok(());
    }

    println!("Fetching PR #{pr_number} diff for description…");
    let (diff, _) = github::fetch_diff(&clients.github, owner, repo, pr_number).await?;

    let model = Mode::Describe.mistral_model();
    println!("Calling Mistral ({model})…");
    let generated_body = mistral::call_describe(clients.mistral.as_ref(), model, &diff).await?;

    println!("Updating PR body…");
    github::update_pr_body(&clients.github, owner, repo, pr_number, &generated_body).await?;

    println!("Description generated.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_mistral_key_is_rejected_before_api_calls() {
        assert!(require_mistral_api_key("valid-key".to_string()).is_ok());
        assert!(require_mistral_api_key("   ".to_string()).is_err());
    }
}
