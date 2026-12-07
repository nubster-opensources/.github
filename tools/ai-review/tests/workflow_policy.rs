use std::fs;
use std::path::{Path, PathBuf};

fn repository_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn read_repository_file(path: &str) -> String {
    let full_path = repository_root().join(path);
    fs::read_to_string(&full_path)
        .unwrap_or_else(|error| panic!("failed to read {}: {error}", full_path.display()))
}

fn assert_remote_actions_are_pinned(workflow_path: &str) {
    let workflow = read_repository_file(workflow_path);
    for line in workflow.lines() {
        let Some(uses) = line.trim().strip_prefix("- uses: ") else {
            continue;
        };
        if uses.starts_with("./") {
            continue;
        }
        let reference = uses
            .split('#')
            .next()
            .expect("split always returns one item")
            .trim()
            .rsplit_once('@')
            .unwrap_or_else(|| panic!("action has no revision in {workflow_path}: {uses}"))
            .1;
        assert!(
            reference.len() == 40
                && reference
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
            "action is not pinned to a full commit SHA in {workflow_path}: {uses}"
        );
    }
}

#[test]
fn reusable_workflow_checks_out_its_own_revision() {
    let workflow = read_repository_file(".github/workflows/ai-review.yml");

    assert!(workflow.contains("repository: ${{ job.workflow_repository }}"));
    assert!(workflow.contains("ref: ${{ job.workflow_sha }}"));
    assert!(!workflow.contains("repository: nubster-opensources/.github"));
    assert!(!workflow.contains("ref: main"));
    assert!(workflow.contains("AI_REVIEW_REVISION: ${{ job.workflow_sha }}"));
    assert!(workflow.contains("AI_REVIEW_COMMENT_AUTHOR: github-actions[bot]"));
}

#[test]
fn reusable_workflow_skips_untrusted_pull_requests_before_using_secrets() {
    let workflow = read_repository_file(".github/workflows/ai-review.yml");

    assert!(workflow.contains("mistral-api-key:\n        required: false"));
    assert!(workflow.contains("github.event.pull_request.head.repo.full_name == github.repository"));
    assert!(workflow.contains("github.actor != 'dependabot[bot]'"));
    assert!(workflow.contains("ai-review-skipped:"));
}

#[test]
fn reusable_workflow_cancels_stale_runs_per_pr_and_mode() {
    let workflow = read_repository_file(".github/workflows/ai-review.yml");

    assert!(workflow.contains(
        "group: ai-review-${{ github.repository }}-${{ inputs.pr-number }}-${{ inputs.mode }}"
    ));
    assert!(workflow.contains("cancel-in-progress: true"));
}

#[test]
fn workflows_pin_every_remote_action_to_a_commit() {
    assert_remote_actions_are_pinned(".github/workflows/ai-review.yml");
    assert_remote_actions_are_pinned(".github/workflows/ci.yml");
}

#[test]
fn documented_caller_is_safe_for_forks_and_stale_runs() {
    let readme = read_repository_file("README.md");

    assert!(readme.contains("github.event.pull_request.head.repo.full_name == github.repository"));
    assert!(readme.contains("cancel-in-progress: true"));
    assert!(readme.contains("@<reviewed-commit-sha>"));
    assert!(!readme.contains("ai-review.yml@main"));
}

#[test]
fn dependency_updates_respect_the_declared_msrv() {
    let cargo_config = read_repository_file(".cargo/config.toml");
    let manifest = read_repository_file("tools/ai-review/Cargo.toml");

    assert!(cargo_config.contains("incompatible-rust-versions = \"fallback\""));
    assert!(manifest.contains("rust-version = \"1.94\""));
    assert!(manifest.contains("default-features = false"));
}

#[test]
fn the_github_client_pulls_no_unmaintained_or_vulnerable_crate() {
    let manifest = read_repository_file("tools/ai-review/Cargo.toml");
    let lockfile = read_repository_file("Cargo.lock");

    // GitHub is reached through the in-house reqwest adapter: octocrab pulled
    // `chrono` (RUSTSEC-2026-0543, unmaintained) and, through its JWT backends,
    // either `rsa` (RUSTSEC-2023-0071) or a native crypto build.
    assert!(!manifest.contains("octocrab"));
    for banned in ["octocrab", "chrono", "rsa"] {
        let entry = format!("name = \"{banned}\"");
        assert!(
            !lockfile.lines().any(|line| line.trim_end() == entry),
            "{banned} is back in Cargo.lock"
        );
    }
}

#[test]
fn every_job_that_runs_steps_is_bounded_by_a_timeout() {
    let workflow = read_repository_file(".github/workflows/ai-review.yml");
    let mut in_jobs = false;
    let mut jobs: Vec<(String, bool, bool)> = Vec::new();
    for line in workflow.lines() {
        if !line.starts_with(' ') && !line.trim().is_empty() && !line.starts_with('#') {
            in_jobs = line.trim_end() == "jobs:";
            continue;
        }
        if !in_jobs {
            continue;
        }
        let is_job_header =
            line.starts_with("  ") && !line.starts_with("   ") && line.trim_end().ends_with(':');
        if is_job_header {
            jobs.push((line.trim().trim_end_matches(':').to_string(), false, false));
        } else if let Some(job) = jobs.last_mut() {
            if line.starts_with("    runs-on:") {
                job.1 = true;
            }
            if line.starts_with("    timeout-minutes:") {
                job.2 = true;
            }
        }
    }

    assert!(!jobs.is_empty(), "no job found in the workflow");
    for (name, has_runner, has_timeout) in jobs {
        assert!(
            !has_runner || has_timeout,
            "job {name} runs steps but sets no timeout-minutes"
        );
    }
}
