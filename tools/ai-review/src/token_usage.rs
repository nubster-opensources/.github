//! Running total of the tokens a model API bills, summed per requested model.

use std::collections::BTreeMap;
use std::sync::Mutex;

/// Tokens billed by the model API for one model, summed over every call.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TokenUsage {
    /// Successful calls whose response reported its usage.
    pub calls: u64,
    /// Successful calls whose response carried no usage block.
    ///
    /// Such a call is never counted as zero tokens: a missing measure must
    /// stay visible instead of lowering the total in silence.
    pub calls_without_usage: u64,
    /// Tokens of the prompts sent.
    pub prompt_tokens: u64,
    /// Tokens of the completions returned.
    pub completion_tokens: u64,
}

/// Running total of billed tokens per requested model, shared across tasks.
#[derive(Debug, Default)]
pub struct UsageLedger {
    totals: Mutex<BTreeMap<String, TokenUsage>>,
}

impl UsageLedger {
    /// Records one successful call made for `model`.
    ///
    /// `usage` holds the prompt and completion tokens the response reported,
    /// or `None` when the response carried no usage block.
    pub fn record(&self, model: &str, usage: Option<(u64, u64)>) {
        let mut totals = self
            .totals
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entry = totals.entry(model.to_string()).or_default();
        match usage {
            Some((prompt, completion)) => {
                entry.calls = entry.calls.saturating_add(1);
                entry.prompt_tokens = entry.prompt_tokens.saturating_add(prompt);
                entry.completion_tokens = entry.completion_tokens.saturating_add(completion);
            }
            None => entry.calls_without_usage = entry.calls_without_usage.saturating_add(1),
        }
    }

    /// Returns the totals recorded so far, keyed by requested model.
    #[must_use]
    pub fn snapshot(&self) -> BTreeMap<String, TokenUsage> {
        self.totals
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recording_twice_sums_calls_and_tokens() {
        let ledger = UsageLedger::default();
        ledger.record("m", Some((12, 5)));
        ledger.record("m", Some((12, 5)));

        let usage = ledger.snapshot()["m"];
        assert_eq!(usage.calls, 2);
        assert_eq!(usage.prompt_tokens, 24);
        assert_eq!(usage.completion_tokens, 10);
        assert_eq!(usage.calls_without_usage, 0);
    }

    #[test]
    fn a_call_without_usage_only_raises_the_missing_counter() {
        let ledger = UsageLedger::default();
        ledger.record("m", Some((3, 4)));
        ledger.record("m", None);

        let usage = ledger.snapshot()["m"];
        assert_eq!(usage.calls_without_usage, 1);
        assert_eq!(usage.calls, 1);
        assert_eq!(usage.prompt_tokens, 3);
        assert_eq!(usage.completion_tokens, 4);
    }

    #[test]
    fn two_models_stay_separate_in_the_snapshot() {
        let ledger = UsageLedger::default();
        ledger.record("small", Some((1, 2)));
        ledger.record("large", Some((10, 20)));

        let snapshot = ledger.snapshot();
        assert_eq!(snapshot.len(), 2);
        assert_eq!(snapshot["small"].prompt_tokens, 1);
        assert_eq!(snapshot["large"].completion_tokens, 20);
    }

    #[test]
    fn concurrent_recording_loses_no_call() {
        let ledger = UsageLedger::default();
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    for _ in 0..100 {
                        ledger.record("m", Some((1, 2)));
                    }
                });
            }
        });

        let usage = ledger.snapshot()["m"];
        assert_eq!(usage.calls, 800);
        assert_eq!(usage.prompt_tokens, 800);
        assert_eq!(usage.completion_tokens, 1600);
    }
}
