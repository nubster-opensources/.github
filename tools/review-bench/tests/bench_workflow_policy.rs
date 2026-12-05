use std::fs;
use std::path::{Path, PathBuf};

const WORKFLOW_PATH: &str = ".github/workflows/bench.yml";

fn repository_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn read_workflow() -> String {
    let full_path = repository_root().join(WORKFLOW_PATH);
    fs::read_to_string(&full_path)
        .unwrap_or_else(|error| panic!("failed to read {}: {error}", full_path.display()))
}

#[test]
fn the_benchmark_runs_on_pull_requests_and_never_on_pull_request_target() {
    let workflow = read_workflow();

    assert!(workflow.contains("pull_request:"));
    assert!(!workflow.contains("pull_request_target"));
}

#[test]
fn the_benchmark_only_runs_when_the_review_or_the_corpus_changes() {
    let workflow = read_workflow();

    assert!(workflow.contains("tools/ai-review/**"));
    assert!(workflow.contains("tools/review-bench/**"));
    assert!(workflow.contains("bench/**"));
}

#[test]
fn the_benchmark_token_is_read_only() {
    let workflow = read_workflow();

    assert!(workflow.contains("contents: read"));
    assert!(!workflow.contains(": write"));
}

#[test]
fn every_remote_action_is_pinned_to_a_full_commit_sha() {
    let workflow = read_workflow();
    let mut pinned_actions = 0;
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
            .unwrap_or_else(|| panic!("action has no revision: {uses}"))
            .1;
        assert!(
            reference.len() == 40
                && reference
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
            "action is not pinned to a full commit SHA: {uses}"
        );
        pinned_actions += 1;
    }
    assert!(pinned_actions > 0, "the workflow uses no action at all");
}

#[test]
fn stale_benchmark_runs_are_cancelled() {
    let workflow = read_workflow();

    assert!(workflow.contains("concurrency:"));
    assert!(workflow.contains("cancel-in-progress: true"));
}

#[test]
fn the_api_key_comes_from_the_repository_secret() {
    let workflow = read_workflow();

    assert!(workflow.contains("secrets.MISTRAL_API_KEY"));
}

#[test]
fn the_benchmark_command_targets_the_committed_corpus_and_baseline() {
    let workflow = read_workflow();

    assert!(workflow.contains("review-bench"));
    assert!(workflow.contains("--cases bench/cases"));
    assert!(workflow.contains("--baseline bench/baseline.toml"));
}

#[test]
fn every_cargo_invocation_uses_the_lockfile() {
    let workflow = read_workflow();

    assert!(workflow.contains("--locked"));
}

#[test]
fn the_build_runs_before_the_api_key_appears_in_the_workflow() {
    let workflow = read_workflow();

    let build = workflow
        .find("cargo build")
        .expect("the workflow builds the bench");
    let secret = workflow
        .find("secrets.MISTRAL_API_KEY")
        .expect("the workflow passes the API key");
    assert!(
        build < secret,
        "the key must not be in the environment while the code compiles"
    );
}
