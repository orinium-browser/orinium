use std::collections::BTreeMap;
use std::fmt;

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Status {
    Pass,
    Fail,
    Timeout,
    Crash,
    Error,
    Skip,
    #[serde(rename = "NOTRUN")]
    NotRun,
    PreconditionFailed,
}

impl fmt::Display for Status {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PreconditionFailed => f.write_str("PRECONDITION_FAILED"),
            _ => f.write_str(&format!("{self:?}").to_ascii_uppercase()),
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Subtest {
    pub name: String,
    pub status: Status,
    pub message: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Outcome {
    pub status: Status,
    pub message: Option<String>,
    pub subtests: Vec<Subtest>,
}

impl Outcome {
    pub fn new(status: Status, message: impl Into<String>) -> Self {
        Self {
            status,
            message: Some(message.into()),
            subtests: vec![],
        }
    }

    /// Harness status and subtest status use different numeric codes in testharness.js.
    pub fn from_callback(json: &str) -> Result<Self> {
        #[derive(Deserialize)]
        struct Completion {
            status: u8,
            message: Option<String>,
            tests: Vec<(String, u8, Option<String>)>,
        }
        let result: Completion = serde_json::from_str(json)?;
        let mut subtests = Vec::new();
        for (name, code, message) in result.tests {
            let status = match code {
                0 => Status::Pass,
                1 => Status::Fail,
                2 => Status::Timeout,
                3 => Status::NotRun,
                4 => Status::PreconditionFailed,
                _ => anyhow::bail!("unknown subtest status {code}"),
            };
            subtests.push(Subtest {
                name,
                status,
                message,
            });
        }
        ensure!(
            result.status != 0 || !subtests.is_empty(),
            "harness completed without subtests"
        );
        let has = |s| subtests.iter().any(|t| t.status == s);
        let status = match result.status {
            0 if has(Status::Timeout) => Status::Timeout,
            0 if has(Status::Fail) || has(Status::NotRun) => Status::Fail,
            0 if has(Status::PreconditionFailed) => Status::Skip,
            0 => Status::Pass,
            1 => Status::Error,
            2 => Status::Timeout,
            3 => Status::Skip,
            code => anyhow::bail!("unknown harness status {code}"),
        };
        Ok(Self {
            status,
            message: result.message,
            subtests,
        })
    }
}

#[derive(Serialize)]
pub struct Entry {
    pub test: String,
    pub duration_ms: u128,
    #[serde(flatten)]
    pub outcome: Outcome,
}

#[derive(Default, Serialize)]
pub struct Counts {
    pub total: usize,
    pub pass: usize,
    pub fail: usize,
    pub timeout: usize,
    pub crash: usize,
    pub error: usize,
    pub skip: usize,
}

impl Counts {
    fn add(&mut self, status: Status) {
        self.total += 1;
        match status {
            Status::Pass => self.pass += 1,
            Status::Fail | Status::NotRun => self.fail += 1,
            Status::Timeout => self.timeout += 1,
            Status::Crash => self.crash += 1,
            Status::Error => self.error += 1,
            Status::Skip | Status::PreconditionFailed => self.skip += 1,
        }
    }

    pub fn success(&self) -> bool {
        self.pass > 0 && self.pass + self.skip == self.total
    }
}

impl fmt::Display for Counts {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} total | {} PASS | {} FAIL | {} TIMEOUT | {} CRASH | {} ERROR | {} SKIP",
            self.total, self.pass, self.fail, self.timeout, self.crash, self.error, self.skip
        )
    }
}

#[derive(Default, Serialize)]
pub struct Report {
    pub summary: Counts,
    pub suites: BTreeMap<String, Counts>,
    pub subtests: Counts,
    pub results: Vec<Entry>,
}

impl Report {
    pub fn record(&mut self, entry: Entry) {
        let suite = entry.test.split_once('/').map_or(".", |(suite, _)| suite);
        self.suites
            .entry(suite.to_owned())
            .or_default()
            .add(entry.outcome.status);
        self.summary.add(entry.outcome.status);
        for test in &entry.outcome.subtests {
            self.subtests.add(test.status);
        }
        self.results.push(entry);
    }
}
