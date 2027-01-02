//! Enumerate the official manifest once in the parent. Workers only open
//! the source of their selected test, never the entire manifest.
use super::{Options, Suite};
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::{fs, path::Path};

#[derive(Debug)]
pub(super) struct Case {
    pub id: String,
    pub source: String,
    pub kind: String,
    pub long_timeout: bool,
}

impl Case {
    pub fn unsupported(&self) -> Option<&'static str> {
        match self.kind.as_str() {
            "test262" => return None,
            "testharness" | "reftest" | "crashtest" => (),
            _ => return Some("unsupported WPT test type"),
        }
        let path = self.source.as_str();
        if ![".html", ".htm", ".window.js", ".any.js"]
            .iter()
            .any(|s| path.ends_with(s))
        {
            return Some("unsupported source format");
        }
        if self.id != self.source && self.id != format!("{}.html", path.trim_end_matches(".js")) {
            return Some("requires another global or a test variant");
        }
        None
    }
}

#[test]
fn includes_variants_and_non_html_tests_but_excludes_other_paths() {
    let mut opt = Options::parse(&[]).unwrap();
    opt.selector = "dom".into();
    let node = serde_json::json!({
        "dom":{"example.any.js":["hash",["dom/example.any.html",{"timeout":"long"}],["dom/example.any.worker.html",{}]],
               "other.xhtml":["hash",[null,{}]]},
        "dom-extra":{"ignored.html":["hash",[null,{}]]}
    });
    let mut cases = Vec::new();
    collect(&node, "", "testharness", &opt, &mut cases).unwrap();
    assert_eq!(cases.len(), 3);
    assert_eq!(cases.iter().filter(|c| c.long_timeout).count(), 1);
    assert_eq!(
        cases.iter().filter(|c| c.unsupported().is_none()).count(),
        1
    );
    opt.filter = "worker".into();
    cases.clear();
    collect(&node, "", "testharness", &opt, &mut cases).unwrap();
    assert_eq!(cases.len(), 1);
    assert_eq!(cases[0].source, "dom/example.any.js");
}

fn collect(
    node: &Value,
    path: &str,
    kind: &str,
    opt: &Options,
    tests: &mut Vec<Case>,
) -> Result<()> {
    if let Some(children) = node.as_object() {
        for (key, child) in children {
            ensure!(
                !key.is_empty()
                    && !key.contains(['/', '\\', ':'])
                    && !matches!(key.as_str(), "." | ".."),
                "invalid manifest path component"
            );
            let next = if path.is_empty() {
                key.clone()
            } else {
                format!("{path}/{key}")
            };
            collect(child, &next, kind, opt, tests)?;
        }
        return Ok(());
    }
    // Each leaf contains a source hash followed by one record per test URL.
    let records = node.as_array().context("invalid WPT manifest leaf")?;
    for record in records.iter().skip(1) {
        let id = record[0].as_str().unwrap_or(path).trim_start_matches('/');
        if opt.selector != "all"
            && !Path::new(path).starts_with(&opt.selector)
            && opt.selector != id
        {
            continue;
        }
        if path.contains(&opt.filter) || id.contains(&opt.filter) {
            tests.push(Case {
                id: id.to_owned(),
                source: path.to_owned(),
                kind: kind.to_owned(),
                long_timeout: record
                    .as_array()
                    .and_then(|parts| parts.last())
                    .and_then(|meta| meta.get("timeout"))
                    .is_some_and(|timeout| timeout == "long"),
            });
        }
    }
    Ok(())
}

pub(super) fn discover(suite: &Suite, opt: &Options) -> Result<Vec<Case>> {
    let manifest = suite.root.join("MANIFEST.json");
    if !manifest.try_exists()? {
        eprintln!(
            "No MANIFEST.json in {}. Scanning for HTML and Window tests.",
            suite.root.display()
        );
        return Ok(suite
            .discover(&opt.selector, &opt.filter, opt.limit)?
            .into_iter()
            .map(|id| Case {
                source: id.clone(),
                id,
                kind: "testharness".into(),
                long_timeout: false,
            })
            .collect());
    }
    let data: Value =
        serde_json::from_slice(&fs::read(&manifest)?).context("invalid WPT MANIFEST.json")?;
    let mut tests = Vec::new();
    for (kind, node) in data["items"]
        .as_object()
        .context("missing WPT manifest items")?
    {
        if kind != "support" {
            collect(node, "", kind, opt, &mut tests)?;
        }
    }
    tests.sort_unstable_by(|a, b| a.id.cmp(&b.id));
    tests.truncate(opt.limit);
    ensure!(!tests.is_empty(), "no matching WPT tests");
    Ok(tests)
}
