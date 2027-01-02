use std::fs;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use orinium_browser::{
    browser::core::{
        resource_loader::{BrowserResponse, DataURI},
        webview::{FetchKind, WebView, WebViewTask},
    },
    engine::{js::JsFetchResponse, renderer_model},
    platform::{network::StatusCode, renderer::gpu::GpuRenderer},
};
use url::Url;

use super::report::{Outcome, Status};
use super::suite::Suite;

const VIEWPORT: (f32, f32) = (800.0, 600.0);

fn fetch(view: &mut WebView, suite: &Suite, url: &Url, kind: FetchKind) -> Result<()> {
    if let FetchKind::Script { index } = &kind
        && url.path() == "/resources/testharnessreport.js"
    {
        view.on_script_fetched(*index, String::new());
        return Ok(());
    }

    let bytes = suite.read(url)?;
    match kind {
        FetchKind::Image { source } => view.on_image_fetched(source, &bytes)?,
        FetchKind::Audio { source } => view.on_audio_fetched(source, &bytes),
        FetchKind::Script { index } => {
            let mut text = String::from_utf8(bytes)?;
            if url.path() == "/resources/testharness.js" {
                text.push_str("\n;");
                text.push_str(include_str!("reporter.js"));
            }
            view.on_script_fetched(index, text);
        }
        FetchKind::Css => view.on_css_fetched_from(String::from_utf8(bytes)?, url),
        FetchKind::CssImport { .. } => view.on_css_import_fetched(String::from_utf8(bytes)?, url),
        FetchKind::DynamicCss { node_id } => {
            view.on_dynamic_style_fetched(node_id, String::from_utf8(bytes)?, url)
        }
        FetchKind::DynamicScript { node_id } => {
            view.on_dynamic_script_fetched(node_id, String::from_utf8(bytes)?, url)
        }
        FetchKind::Iframe { dom_id } => {
            view.on_iframe_fetched(dom_id, String::from_utf8(bytes)?, url.clone())
        }
        FetchKind::JavaScript {
            request_id, method, ..
        } if method == "GET" => {
            view.on_js_fetch_succeeded(
                request_id,
                JsFetchResponse {
                    url: url.to_string(),
                    status: 200,
                    status_text: "OK".into(),
                    redirected: false,
                    body: bytes,
                    headers: if url.path().ends_with(".js") || url.path().ends_with(".mjs") {
                        vec![("Content-Type".into(), "text/javascript".into())]
                    } else {
                        vec![]
                    },
                },
            );
        }
        kind @ FetchKind::WorkerScript { .. } => {
            let body = if url.scheme() == "data" {
                DataURI::decode(url.as_str())?
            } else {
                suite.read(url)?
            };
            let response = BrowserResponse {
                url: url.to_string(),
                status: StatusCode(200),
                status_text: "OK".into(),
                body,
                headers: vec![("Content-Type".into(), "text/javascript".into())],
            };
            view.on_resource_fetched(kind, &response, url);
        }
        _ => bail!("unsupported request {kind:?}: {url}"),
    }
    Ok(())
}

/// Generate the Window variant normally provided by wptserve. Do not run
/// tests declared for workers only in a Window global.
pub(super) fn window_page(script: &Url, source: &str) -> Option<String> {
    let mut html = String::from(
        r#"<!doctype html><meta charset="utf-8"><script src="/resources/testharness.js"></script>"#,
    );
    let mut add_script = |src: &str| {
        let src = src
            .replace('&', "&amp;")
            .replace('"', "&quot;")
            .replace('<', "&lt;");
        html.push_str(&format!(r#"<script src="{src}"></script>"#));
    };
    for line in source.lines() {
        let Some((key, value)) = line
            .trim()
            .strip_prefix("// META:")
            .and_then(|s| s.trim().split_once('='))
        else {
            continue;
        };
        match key.trim() {
            "global" if !value.split(',').any(|g| g.trim() == "window") => return None,
            "variant" => return None,
            "script" => add_script(value.trim()),
            _ => {}
        }
    }
    add_script(script.path());
    Some(html)
}

pub(super) fn load(url: &Url, html: String) -> WebView {
    let mut view = WebView::default();
    view.set_js_tracing(true);
    view.tick();
    view.relayout(VIEWPORT);
    view.on_html_fetched(html, url.clone());
    view
}

/// Pump the same background JS, styles and layout workers as a normal tab.
/// The parent enforces a hard deadline even if a worker never yields.
fn settle(suite: &Suite, view: &mut WebView) -> Result<()> {
    loop {
        for task in view.tick() {
            match task {
                WebViewTask::Fetch { url, kind } => {
                    fetch(view, suite, &url, kind).with_context(|| format!("loading {url}"))?
                }
                WebViewTask::Navigate { url, .. } => bail!("unsupported navigation to {url}"),
                WebViewTask::AskTabHtml => bail!("unexpected HTML request"),
                WebViewTask::DevToolsRequest { .. } => bail!("unexpected DevTools request"),
            }
        }
        view.relayout(VIEWPORT);
        if view.is_ready_for_snapshot() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn check_scripts(view: &mut WebView) -> Result<()> {
    let trace = view.inspect("getTrace", "{}").map_err(|e| anyhow!(e))?;
    for event in trace["events"].as_array().context("missing JS trace")? {
        if let Some(error) = event["error"].as_str()
            && event["kind"] != "console"
            && event["label"] != "caught async exception"
        {
            bail!("{}: {error}", event["label"].as_str().unwrap_or("script"));
        }
    }
    Ok(())
}

pub(super) fn harness(suite: &Suite, mut view: WebView) -> Result<Outcome> {
    settle(suite, &mut view)?;
    check_scripts(&mut view)?;
    loop {
        view.inspect("evaluate", r#"{"id":1,"source":"__oriniumWptResult"}"#)
            .map_err(|e| anyhow!(e))?;
        settle(suite, &mut view)?;
        let result = view
            .inspect("getConsoleResult", r#"{"id":1}"#)
            .map_err(|e| anyhow!(e))?;
        let result = result["value"]
            .as_str()
            .context("missing JS evaluation result")?;
        if result != "null" {
            check_scripts(&mut view)?;
            return Outcome::from_callback(result).with_context(|| {
                format!(
                    "invalid harness report: {}",
                    result.chars().take(100).collect::<String>()
                )
            });
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn paint(suite: &Suite, mut view: WebView, renderer: &mut GpuRenderer) -> Result<image::RgbaImage> {
    settle(suite, &mut view)?;
    check_scripts(&mut view)?;
    let (layout, info) = view.layout_and_info().context("missing layout")?;
    let mut commands = Vec::new();
    renderer_model::generate_draw_commands(&mut commands, layout, info, VIEWPORT);
    renderer.snapshot(&commands)
}

fn reftest(
    suite: &Suite,
    view: WebView,
    reference: &Url,
    expect_match: bool,
    artifacts: Option<&Path>,
) -> Result<Outcome> {
    if !reference.path().ends_with(".html") && !reference.path().ends_with(".htm") {
        return Ok(Outcome::new(
            Status::Skip,
            "only HTML references are supported",
        ));
    }
    let expected_view = load(reference, String::from_utf8(suite.read(reference)?)?);
    let mut gpu = pollster::block_on(GpuRenderer::offscreen(VIEWPORT.0 as u32, VIEWPORT.1 as u32))?;
    let actual = paint(suite, view, &mut gpu)?;
    let expected = paint(suite, expected_view, &mut gpu)?;
    let diff = actual
        .pixels()
        .zip(expected.pixels())
        .filter(|(a, b)| a != b)
        .count();
    let ok = (diff == 0) == expect_match;
    if !ok && let Some(dir) = artifacts {
        fs::create_dir_all(dir)?;
        actual.save(dir.join("actual.png"))?;
        expected.save(dir.join("reference.png"))?;
    }
    let relation = if expect_match { "match" } else { "mismatch" };
    Ok(Outcome::new(
        if ok { Status::Pass } else { Status::Fail },
        format!(
            "expected {relation} with {}, {diff} different pixels",
            reference.path()
        ),
    ))
}

pub(super) fn crash_check(suite: &Suite, id: &str) -> Result<Outcome> {
    if id.contains(".sub.") || id.contains(".https.") {
        return Ok(Outcome::new(Status::Skip, "requires wptserve or HTTPS"));
    }
    let url = suite.url(id)?;
    let mut page = load(&url, String::from_utf8(suite.read(&url)?)?);
    loop {
        settle(suite, &mut page)?;
        let dom = &page.document_info().context("missing document")?.dom;
        if dom.query_selector(".reftest-wait, .test-wait").is_none() {
            break;
        }
        std::thread::sleep(Duration::from_millis(8));
    }
    let mut renderer =
        pollster::block_on(GpuRenderer::offscreen(VIEWPORT.0 as u32, VIEWPORT.1 as u32))?;
    paint(suite, page, &mut renderer)?;
    Ok(Outcome::new(
        Status::Pass,
        "completed load and offscreen paint",
    ))
}

pub fn run(suite: &Suite, id: &str, artifacts: Option<&Path>) -> Result<Outcome> {
    if id.contains(".sub.") || id.contains(".https.") || id.ends_with("-manual.html") {
        return Ok(Outcome::new(
            Status::Skip,
            "requires wptserve, HTTPS or manual interaction",
        ));
    }
    let mut url = suite.url(id)?;
    let source = String::from_utf8(suite.read(&url)?)?;
    let html = if id.ends_with(".js") {
        let Some(html) = window_page(&url, &source) else {
            return Ok(Outcome::new(
                Status::Skip,
                "requires another global or a test variant",
            ));
        };
        url.set_path(&format!("{}.html", url.path().trim_end_matches(".js")));
        html
    } else {
        source
    };
    let view = load(&url, html);
    let dom = &view.document_info().context("missing document")?.dom;
    if dom
        .query_selector("meta[name=variant], meta[name=fuzzy], .reftest-wait")
        .is_some()
    {
        return Ok(Outcome::new(
            Status::Skip,
            "requires unsupported WPT features",
        ));
    }
    let mut is_harness = false;
    for script in dom.get_elements_by_tag_name("script") {
        if let Some(src) = script.borrow().value.get_attr("src") {
            let path = url.join(src)?;
            match path.path() {
                "/resources/testharness.js" => is_harness = true,
                "/resources/testdriver.js" => {
                    return Ok(Outcome::new(Status::Skip, "requires testdriver"));
                }
                _ => {}
            }
        }
    }
    if is_harness {
        return harness(suite, view);
    }
    let mut refs = Vec::new();
    for link in dom.get_elements_by_tag_name("link") {
        let node = link.borrow();
        let rel = node
            .value
            .get_attr("rel")
            .unwrap_or("")
            .to_ascii_lowercase();
        if matches!(rel.as_str(), "match" | "mismatch") {
            let href = node
                .value
                .get_attr("href")
                .context("reference has no href")?;
            refs.push((view.base_url().unwrap_or(&url).join(href)?, rel == "match"));
        }
    }
    if refs.len() != 1 {
        return Ok(Outcome::new(
            Status::Skip,
            "expected testharness.js or one HTML reference",
        ));
    }
    reftest(suite, view, &refs[0].0, refs[0].1, artifacts)
}

#[cfg(test)]
#[test]
#[ignore = "requires a wgpu adapter"]
fn offscreen_snapshots_compare_pixels_and_exclude_row_padding() {
    let suite = Suite::new(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/wpt")
            .as_path(),
    )
    .unwrap();
    let url = Url::parse("http://web-platform.test:8000/sample.html").unwrap();
    let mut gpu = pollster::block_on(GpuRenderer::offscreen(800, 600)).unwrap();
    let mut snapshot = |html: &str| paint(&suite, load(&url, html.to_owned()), &mut gpu).unwrap();
    let red = snapshot("<!doctype html><div style='background:red;width:100px;height:60px'></div>");
    let same = snapshot(
        "<!doctype html><style>div{background:red;width:100px;height:60px}</style><div></div>",
    );
    let blue =
        snapshot("<!doctype html><div style='background:blue;width:100px;height:60px'></div>");
    assert_eq!(red.dimensions(), (800, 600));
    assert!(red == same);
    assert_eq!(
        red.pixels()
            .zip(blue.pixels())
            .filter(|(a, b)| a != b)
            .count(),
        6000
    );
}
