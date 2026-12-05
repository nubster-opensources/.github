use std::path::{Path, PathBuf};

use review_bench::baseline::Baseline;
use review_bench::case::{load_cases, BenchCase, CaseOrigin};

fn repository_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn committed_cases() -> Vec<BenchCase> {
    load_cases(&repository_root().join("bench/cases")).expect("the committed corpus loads")
}

#[test]
fn the_committed_corpus_holds_six_cases() {
    assert_eq!(committed_cases().len(), 6);
}

#[test]
fn the_committed_corpus_expects_seven_bugs() {
    let total: usize = committed_cases()
        .iter()
        .map(|case| case.expected_bugs.len())
        .sum();
    assert_eq!(total, 7);
}

#[test]
fn the_committed_corpus_mixes_three_real_and_three_injected_cases() {
    let cases = committed_cases();
    let real = cases
        .iter()
        .filter(|case| matches!(case.origin, CaseOrigin::Real { .. }))
        .count();
    let injected = cases
        .iter()
        .filter(|case| matches!(case.origin, CaseOrigin::Injected))
        .count();

    assert_eq!(real, 3);
    assert_eq!(injected, 3);
}

#[test]
fn every_real_case_names_its_source_pull_request() {
    for case in committed_cases() {
        if let CaseOrigin::Real { pull_request, .. } = &case.origin {
            assert!(
                !pull_request.trim().is_empty(),
                "case {} has no source pull request",
                case.id
            );
        }
    }
}

#[test]
fn the_committed_baseline_loads_and_describes_the_committed_corpus() {
    let baseline = Baseline::load(&repository_root().join("bench/baseline.toml"))
        .expect("the committed baseline loads");

    assert_eq!(baseline.cases, 6);
    assert_eq!(baseline.expected_bugs, 7);
    assert!(
        !baseline.calibrated,
        "the committed baseline is provisional until a first real measure"
    );
}
