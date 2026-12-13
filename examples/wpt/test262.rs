use super::{
    Suite,
    report::{Outcome, Status::*},
};
use anyhow::{Context, Result, anyhow};
use orinium_browser::engine::{html::parser::Parser, js::JsRuntime};
use std::{rc::Rc, time::Duration};

#[derive(serde::Deserialize, Default)]
#[serde(default)]
struct Metadata {
    flags: Vec<String>,
    includes: Vec<String>,
    negative: Option<serde_json::Value>,
}

fn metadata(source: &str) -> Result<Metadata> {
    let (_, rest) = source
        .split_once("/*---")
        .context("missing Test262 metadata")?;
    let (yaml, _) = rest
        .split_once("---*/")
        .context("unterminated Test262 metadata")?;
    Ok(serde_yaml_ng::from_str(yaml)?)
}

fn script(js: &mut JsRuntime, src: &str, label: &str) -> Result<()> {
    js.try_run_script(src, Some(label))
        .map_err(|e| anyhow!("{}: {}", label, e))
}
pub(super) fn run(suite: &Suite, id: &str) -> Result<Outcome> {
    let url = suite.url(id)?;
    let mut src = String::from_utf8(suite.read(&url)?)?;
    let Metadata {
        flags,
        includes,
        negative,
    } = metadata(&src)?;
    if flags
        .iter()
        .any(|flag| matches!(flag.as_str(), "module" | "raw"))
    {
        return Ok(Outcome::new(
            Skip,
            "requires module or raw script execution",
        ));
    }
    if negative.is_some() {
        return Ok(Outcome::new(
            Skip,
            "requires distinguishing Test262 error phases",
        ));
    }
    let strict = flags.iter().any(|flag| flag == "onlyStrict");
    let asynchronous = flags.iter().any(|flag| flag == "async");
    let read =
        |file: &str| -> Result<String> { Ok(String::from_utf8(suite.read(&url.join(file)?)?)?) };
    let dom = Rc::new(Parser::new("<!doctype html><meta charset=utf-8><body></body>").parse());
    let mut js = JsRuntime::new(dom);
    js.set_document_url(&url.as_str().replace(".js", ".test262-test.html"));
    js.set_page_origin(&url.origin().ascii_serialization());
    script(
        &mut js,
        "var __orinium262=null; window.parent=window; window.test262HarnessDone=function(code, msg){__orinium262=JSON.stringify([code,msg]);};",
        "parent",
    )?;
    for name in [
        "/resources/test262/test262-reporter.js",
        "/third_party/test262/harness/assert.js",
        "/third_party/test262/harness/sta.js",
        "/resources/test262/test262-provider.js",
    ] {
        script(&mut js, &read(name)?, name)?;
    }
    if asynchronous {
        script(&mut js, "test262IsAsync(true)", "async")?;
    }
    for name in includes
        .iter()
        .map(String::as_str)
        .chain(asynchronous.then_some("doneprintHandle.js"))
    {
        script(
            &mut js,
            &read(&format!("/third_party/test262/harness/{name}"))?,
            name,
        )?;
    }
    script(&mut js, "test262Setup()", "setup")?;
    if strict {
        src.insert_str(0, "\"use strict\";\n");
    }
    if let Err(error) = js.try_run_script(&src, Some(url.as_str())) {
        return Ok(Outcome::new(
            Fail,
            error.chars().take(400).collect::<String>(),
        ));
    }
    js.dispatch_dom_content_loaded();
    js.dispatch_window_load();
    loop {
        js.run_due_timers();
        js.drain_microtasks();
        let raw = js.eval_value("__orinium262").to_string();
        if raw != "null" {
            let (code, msg): (u32, String) =
                serde_json::from_str(&raw).context("bad Test262 completion")?;
            return Ok(Outcome::new(
                match code {
                    0 => Pass,
                    1 => Fail,
                    _ => Error,
                },
                msg,
            ));
        }
        if !asynchronous {
            return Ok(Outcome::new(Error, "no Test262 load completion callback"));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn reads_test262_frontmatter() {
    let meta = metadata("/*---\nflags: [onlyStrict, async]\nincludes: [a.js]\n---*/").unwrap();
    assert_eq!(meta.flags, ["onlyStrict", "async"]);
    assert_eq!(meta.includes, ["a.js"]);
    assert!(metadata("/*---").is_err());
}
