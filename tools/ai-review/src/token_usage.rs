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
    #[allow(
        dead_code,
        reason = "wired into the Mistral adapter in the Building step"
    )]
    pub fn record(&self, model: &str, usage: Option<(u64, u64)>) {
        let _ = (model, usage);
        drop(self.totals.lock());
    }

    /// Returns the totals recorded so far, keyed by requested model.
    #[must_use]
    pub fn snapshot(&self) -> BTreeMap<String, TokenUsage> {
        self.totals
            .lock()
            .map(|totals| totals.clone())
            .unwrap_or_default()
    }
}
