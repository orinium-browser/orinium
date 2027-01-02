mod browser;
mod dependencies;

use anyhow::{Result, bail, ensure};
use browser::BrowserReport;
use serde::Serialize;
use std::{env, path::Path, process::ExitCode};

const HELP: &str = "\
cargo security-audit [--dependencies-only | --browser-only | --dynamic-only] [--offline] [--json]

Check the browser Cargo.lock against RustSec and run Orinium security tests.
  --dependencies-only  Check only the browser lockfile
  --browser-only       Run local regression tests and dynamic scenarios
  --dynamic-only       Run only headless page scenarios over loopback HTTP
  --offline            Use cached advisories and offline Cargo (loopback still used)
  --json               Print the machine-readable report to stdout
  -h, --help           Print this help

Exit codes: 0 passed, 1 findings or failed checks, 2 incomplete audit or usage error.";

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Scope {
    #[default]
    All,
    Dependencies,
    Browser,
    Dynamic,
}

#[derive(Default)]
struct Options {
    scope: Scope,
    offline: bool,
    json: bool,
}

impl Options {
    fn select(&mut self, scope: Scope) -> Result<()> {
        ensure!(
            self.scope == Scope::All || self.scope == scope,
            "select at most one --*-only option"
        );
        self.scope = scope;
        Ok(())
    }

    fn parse(args: &[String]) -> Result<Self> {
        let mut options = Self::default();
        for arg in args {
            match arg.as_str() {
                "--dependencies-only" => options.select(Scope::Dependencies)?,
                "--browser-only" => options.select(Scope::Browser)?,
                "--dynamic-only" => options.select(Scope::Dynamic)?,
                "--offline" => options.offline = true,
                "--json" => options.json = true,
                _ => bail!("unknown argument {arg}"),
            }
        }
        Ok(options)
    }
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum Status {
    Pass,
    Fail,
    Incomplete,
}

#[derive(Default, Serialize)]
struct Audit {
    offline: bool,
    dependencies: Option<rustsec::Report>,
    browser: Option<BrowserReport>,
    dynamic: Option<BrowserReport>,
    errors: Vec<String>,
}

impl Audit {
    fn run(root: &Path, options: &Options) -> Self {
        let mut audit = Self {
            offline: options.offline,
            ..Self::default()
        };
        if matches!(options.scope, Scope::All | Scope::Dependencies) {
            match dependencies::run(root, options.offline) {
                Ok(report) => audit.dependencies = Some(report),
                Err(err) => audit.errors.push(format!("Dependencies: {err:#}")),
            }
        }
        if matches!(options.scope, Scope::All | Scope::Browser) {
            match browser::run(root, options.offline, browser::CHECKS) {
                Ok(report) => audit.browser = Some(report),
                Err(err) => audit.errors.push(format!("Browser: {err:#}")),
            }
        }
        if options.scope != Scope::Dependencies {
            match browser::run(root, options.offline, browser::DYNAMIC_CHECKS) {
                Ok(report) => audit.dynamic = Some(report),
                Err(err) => audit.errors.push(format!("Dynamic: {err:#}")),
            }
        }
        audit
    }

    fn status(&self) -> Status {
        let reports = self.browser.iter().chain(&self.dynamic);
        if !self.errors.is_empty()
            || (reports.clone().next().is_none() && self.dependencies.is_none())
            || reports.clone().any(|b| !b.not_run.is_empty())
        {
            Status::Incomplete
        } else if self
            .dependencies
            .as_ref()
            .is_some_and(|d| d.vulnerabilities.found)
            || reports.into_iter().any(|b| !b.failed.is_empty())
        {
            Status::Fail
        } else {
            Status::Pass
        }
    }

    fn print(&self) {
        if let Some(report) = &self.dependencies {
            dependencies::print(report, self.offline);
        }
        for (label, report) in [("Browser", &self.browser), ("Dynamic", &self.dynamic)] {
            let Some(browser) = report else { continue };
            println!(
                "{label:<14}{} passed, {} failed, {} not run",
                browser.passed.len(),
                browser.failed.len(),
                browser.not_run.len()
            );
            if label == "Dynamic" {
                for name in &browser.passed {
                    println!("  PASS  {}", name.rsplit("::").next().unwrap());
                }
            }
            for name in &browser.failed {
                println!("  FAIL  {name}\n        cargo test --lib --locked -- --exact {name}");
            }
            for name in &browser.not_run {
                println!("  NOT RUN  {name}");
            }
        }
        for error in &self.errors {
            println!("  ERROR  {error}");
        }
        println!(
            "Audit         {}",
            match self.status() {
                Status::Pass => "PASS",
                Status::Fail => "FAIL",
                Status::Incomplete => "INCOMPLETE",
            }
        );
    }
}

fn run() -> Result<ExitCode> {
    let args: Vec<_> = env::args().skip(1).collect();
    if args
        .iter()
        .any(|arg| matches!(arg.as_str(), "-h" | "--help"))
    {
        println!("{HELP}");
        return Ok(ExitCode::SUCCESS);
    }
    let options = Options::parse(&args)?;
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let audit = Audit::run(&root, &options);
    let status = audit.status();
    if options.json {
        #[derive(Serialize)]
        struct Output<'a> {
            status: &'a Status,
            #[serde(flatten)]
            audit: &'a Audit,
        }
        serde_json::to_writer_pretty(
            std::io::stdout().lock(),
            &Output {
                status: &status,
                audit: &audit,
            },
        )?;
        println!();
    } else {
        audit.print();
    }
    Ok(match status {
        Status::Pass => ExitCode::SUCCESS,
        Status::Fail => ExitCode::FAILURE,
        Status::Incomplete => ExitCode::from(2),
    })
}

fn main() -> ExitCode {
    run().unwrap_or_else(|err| {
        eprintln!("security-audit: {err:#}");
        ExitCode::from(2)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn select_audit_scope() {
        let options = Options::parse(&[]).unwrap();
        assert_eq!(options.scope, Scope::All);
        assert!(!options.offline);
        assert_eq!(
            Options::parse(&["--dynamic-only".into()]).unwrap().scope,
            Scope::Dynamic
        );
        assert!(Options::parse(&["--browser-only".into(), "--dependencies-only".into()]).is_err());
        assert!(Options::parse(&["--dynamic-only".into(), "--dependencies-only".into()]).is_err());
        assert!(Options::parse(&["--dynamic-only".into(), "--browser-only".into()]).is_err());
        assert!(Options::parse(&["--unknown".into()]).is_err());
    }

    #[test]
    fn dynamic_results_affect_the_audit_even_when_run_alone() {
        let mut audit = Audit {
            dynamic: Some(BrowserReport {
                passed: vec!["allowed"],
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(audit.status(), Status::Pass);
        audit.dynamic.as_mut().unwrap().failed.push("denied");
        assert_eq!(audit.status(), Status::Fail);
        audit.browser = Some(BrowserReport::default());
        audit.dynamic.as_mut().unwrap().not_run.push("missing");
        assert_eq!(audit.status(), Status::Incomplete);
    }

    #[test]
    fn incomplete_audits_take_precedence_over_findings() {
        let mut audit = Audit::default();
        assert_eq!(audit.status(), Status::Incomplete);
        audit.browser = Some(BrowserReport {
            passed: vec!["a"],
            ..Default::default()
        });
        assert_eq!(audit.status(), Status::Pass);
        audit.browser.as_mut().unwrap().failed.push("b");
        assert_eq!(audit.status(), Status::Fail);
        audit.browser.as_mut().unwrap().not_run.push("c");
        assert_eq!(audit.status(), Status::Incomplete);
        audit.browser.as_mut().unwrap().not_run.clear();
        audit.errors.push("database unavailable".into());
        assert_eq!(audit.status(), Status::Incomplete);
    }
}
