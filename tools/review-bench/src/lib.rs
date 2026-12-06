//! Benchmark of the ai-review team review against a corpus of known bugs.

#![warn(missing_docs)]

pub mod baseline;
pub mod case;
pub mod finding_trace;
pub mod fixture_head_files;
pub mod matching;
pub mod outcome;
pub mod report;
pub mod runner;
