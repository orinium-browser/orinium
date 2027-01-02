//! Evaluate the browser lockfile locally using the same advisory source as CI.
use anyhow::{Context, Result, ensure};
use rustsec::{Database, Lockfile, Report, Repository, advisory::Informational, report::Settings};
use std::path::Path;

pub fn run(root: &Path, offline: bool) -> Result<Report> {
    let lockfile =
        Lockfile::load(root.join("Cargo.lock")).context("cannot read browser Cargo.lock")?;
    ensure!(!lockfile.packages.is_empty(), "empty browser Cargo.lock");
    let db = if offline {
        let repo = Repository::open(Repository::default_path())
            .context("cannot open cached RustSec database; run once without --offline")?;
        ensure!(
            repo.latest_commit()?.is_fresh(),
            "cached RustSec database is stale; run without --offline"
        );
        Database::load_from_repo(&repo)?
    } else {
        Database::fetch().context("could not refresh the RustSec advisory database")?
    };
    ensure!(db.iter().next().is_some(), "empty RustSec database");
    Ok(evaluate(&db, &lockfile))
}

fn evaluate(db: &Database, lockfile: &Lockfile) -> Report {
    let settings = Settings {
        informational_warnings: vec![
            Informational::Notice,
            Informational::Unmaintained,
            Informational::Unsound,
        ],
        ..Settings::default()
    };
    Report::generate(db, lockfile, &settings)
}

pub fn print(report: &Report, offline: bool) {
    let warnings: usize = report.warnings.values().map(Vec::len).sum();
    println!(
        "Dependencies  {} vulnerabilities, {} warnings",
        report.vulnerabilities.count, warnings
    );
    if let Some(date) = report.database.last_updated {
        println!(
            "  RustSec database {}{}",
            date.date(),
            if offline { " (cached)" } else { "" }
        );
    }
    for finding in &report.vulnerabilities.list {
        let advisory = &finding.advisory;
        let package = &finding.package;
        println!(
            "  FAIL  {} {}  {}  {}",
            package.name, package.version, advisory.id, advisory.title
        );
        let ranges = finding
            .versions
            .patched()
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>();
        if ranges.is_empty() {
            println!("        No patched version listed");
        } else {
            println!("        Patched in {}", ranges.join(" or "));
        }
        if let Some(url) = advisory.id.url() {
            println!("        {url}");
        }
    }
    for warning in report.warnings.values().flatten() {
        let package = &warning.package;
        let id = warning.advisory.as_ref().map_or("", |adv| adv.id.as_str());
        println!(
            "  WARN  {} {}  {}  {}",
            package.name, package.version, id, warning.kind
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distinguishes_affected_and_patched_versions_without_a_network_request() {
        let db = Database::open(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/db"))
            .unwrap();
        let check = |version: &str| {
            let lock = format!(
                r#"version = 4

[[package]]
name = "audit-fixture"
version = "{version}"
source = "registry+https://github.com/rust-lang/crates.io-index"
"#
            );
            evaluate(&db, &lock.parse().unwrap())
        };
        let result = check("1.0.0");
        assert_eq!(result.vulnerabilities.count, 1);
        assert_eq!(
            result.vulnerabilities.list[0].versions.patched()[0].to_string(),
            ">=1.0.1"
        );
        assert!(!check("1.0.1").vulnerabilities.found);
    }
}
