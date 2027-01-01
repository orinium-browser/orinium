//! Direct characterization tests for the extracted webview components:
//! [`PageLoader`], [`ResourcePipeline`], and [`ScriptRuntime`].

use super::*;
use crate::engine::js::{JsDynamicScriptRequest, JsDynamicScriptSource};
use std::time::Duration;

fn parsed_loader(html: &str) -> (PageLoader, ResourcePipeline, LayoutEngine, ScriptRuntime) {
    let mut loader = PageLoader::new(JsPolicy::Disabled);
    let mut resources = ResourcePipeline::new();
    let mut layout = LayoutEngine::new(ColorScheme::default());
    let mut script = ScriptRuntime::default();
    loader.load_html(
        html.to_string(),
        Url::parse("https://example.test/page").unwrap(),
        &mut resources,
        &mut layout,
        &mut script,
    );
    (loader, resources, layout, script)
}

#[test]
fn page_loader_parses_document_sources_and_resolves_base_url() {
    let (loader, resources, layout, _script) = parsed_loader(
        r#"<html><head>
            <base href="https://example.test/app/">
            <title>Test Page</title>
            <link rel="stylesheet" href="css/site.css">
            <style>p { color: red; }</style>
        </head><body>
            <img src="img/logo.png">
            <audio src="media/a.mp3"></audio>
        </body></html>"#,
    );
    assert_eq!(loader.phase, PagePhase::HtmlParsed);
    assert_eq!(loader.title().map(String::as_str), Some("Test Page"));
    assert_eq!(
        loader.base_url().unwrap().as_str(),
        "https://example.test/app/"
    );
    assert_eq!(
        loader.pending_css_urls,
        vec![Url::parse("https://example.test/app/css/site.css").unwrap()]
    );
    assert_eq!(
        resources.pending_images,
        vec![(
            "img/logo.png".to_string(),
            Url::parse("https://example.test/app/img/logo.png").unwrap()
        )]
    );
    assert_eq!(
        resources.pending_audio,
        vec![(
            "media/a.mp3".to_string(),
            Url::parse("https://example.test/app/media/a.mp3").unwrap()
        )]
    );
    assert_eq!(layout.resolved_styles_version, 1);
    assert!(loader.linked_css.is_empty());
}

#[test]
fn resource_pipeline_extracts_css_images_on_worker() {
    let mut resources = ResourcePipeline::new();
    let base = Url::parse("https://example.test/css/main.css").unwrap();
    resources.queue_css_images(
        r#"
            @font-face { src: url("/fonts/scratch.woff2"); }
            .logo { background: white url('/images/logo.svg') no-repeat center; }
            .hero { background-image: url("../images/hero.png"); }
            "#,
        &base,
    );
    assert!(resources.pending_images.is_empty());

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while resources.pending_images.len() < 2 {
        assert!(
            std::time::Instant::now() < deadline,
            "CSS image extraction did not finish before the timeout"
        );
        resources.poll_css_images();
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(
        resources.pending_images,
        vec![
            (
                "/images/logo.svg".to_string(),
                Url::parse("https://example.test/images/logo.svg").unwrap()
            ),
            (
                "../images/hero.png".to_string(),
                Url::parse("https://example.test/images/hero.png").unwrap()
            ),
        ]
    );
}

#[test]
fn page_loader_preserves_script_document_order_and_execution_modes() {
    let (loader, _resources, _layout, _script) = parsed_loader(
        r#"<html><body>
            <script src="js/a.js"></script>
            <script defer src="js/b.js"></script>
            <script async src="js/c.js"></script>
            <script type="module" src="js/m.js"></script>
        </body></html>"#,
    );
    assert_eq!(loader.classic_scripts.len(), 4);

    let external_url = |script: &ClassicScript| match script {
        ClassicScript::External { url, execution } => (url.as_str().to_string(), *execution),
        ClassicScript::Module { .. } => ("<module>".to_string(), ClassicScriptExecution::Defer),
        other => panic!("unexpected script kind: {other:?}"),
    };
    assert_eq!(
        external_url(&loader.classic_scripts[0]),
        (
            "https://example.test/js/a.js".to_string(),
            ClassicScriptExecution::Default
        )
    );
    assert_eq!(
        external_url(&loader.classic_scripts[1]),
        (
            "https://example.test/js/b.js".to_string(),
            ClassicScriptExecution::Defer
        )
    );
    assert_eq!(
        external_url(&loader.classic_scripts[2]),
        (
            "https://example.test/js/c.js".to_string(),
            ClassicScriptExecution::Async
        )
    );
    assert!(matches!(
        &loader.classic_scripts[3],
        ClassicScript::Module {
            source: ClassicScriptSource::External(url),
            ..
        } if url == "js/m.js"
    ));
}

#[test]
fn page_loader_deferred_css_import_resolves_relative_to_sheet() {
    let mut loader = PageLoader::new(JsPolicy::Disabled);
    let mut resources = ResourcePipeline::new();
    let mut layout = LayoutEngine::new(ColorScheme::default());
    let mut script = ScriptRuntime::default();
    let sheet_url = Url::parse("https://example.test/css/main.css").unwrap();

    loader.on_css_fetched_from(
        "@import url(\"../sub/base.css\");body { color: red; }".to_string(),
        &sheet_url,
        &mut resources,
        &mut layout,
        &mut script,
    );
    assert!(loader.linked_css.is_empty());

    let mut tasks = Vec::new();
    loader.schedule_css_imports(&mut tasks);
    assert_eq!(tasks.len(), 1);
    let target_url = Url::parse("https://example.test/sub/base.css").unwrap();
    match &tasks[0] {
        WebViewTask::Fetch {
            url,
            kind: FetchKind::CssImport { target },
        } => {
            assert_eq!(url, &target_url);
            assert_eq!(target, &target_url);
        }
        _ => panic!("expected CSS import fetch"),
    }

    loader.on_css_import_fetched(
        "div { font-weight: bold; }\n".to_string(),
        &target_url,
        &mut resources,
        &mut layout,
        &mut script,
    );
    assert_eq!(
        loader.linked_css,
        vec!["div { font-weight: bold; }\nbody { color: red; }".to_string()]
    );
}

#[test]
fn resource_pipeline_schedules_dynamic_scripts_against_base_url() {
    let mut pipeline = ResourcePipeline::new();
    pipeline
        .pending_dynamic_scripts
        .push(JsDynamicScriptRequest {
            node_id: 42,
            source: JsDynamicScriptSource::External("js/late.js".to_string()),
            kind: ScriptKind::Classic,
        });
    let mut script = ScriptRuntime::default();
    let base = Url::parse("https://example.test/app/page").unwrap();
    let mut tasks = Vec::new();
    pipeline.schedule_tasks(Some(&base), false, &mut script, None, None, &mut tasks);

    assert_eq!(tasks.len(), 1);
    match &tasks[0] {
        WebViewTask::Fetch {
            url,
            kind: FetchKind::DynamicScript { node_id },
        } => {
            assert_eq!(url.as_str(), "https://example.test/app/js/late.js");
            assert_eq!(*node_id, 42);
        }
        _ => panic!("expected dynamic script fetch"),
    }
    assert!(pipeline.pending_dynamic_scripts.is_empty());
}

#[test]
fn script_runtime_tracks_counted_tasks_until_results_apply() {
    let mut parser = HtmlParser::new("<html><body><p>x</p></body></html>");
    let dom = Rc::new(parser.parse());
    let (snapshot, dom_ids) = loader::js_snapshot_from_tree(&dom);
    let mut script = ScriptRuntime::default();
    script.start(
        snapshot,
        dom_ids,
        "https://example.test/".to_string(),
        Permissions::none(),
        (800.0, 600.0),
    );
    assert!(script.has_runtime());
    assert!(script.pending_tasks() > 0);

    let deadline = Instant::now() + Duration::from_secs(5);
    while script.pending_tasks() > 0 {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for initial JS tasks"
        );
        for result in script.drain_results() {
            script.accept_result_meta(&result);
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(script.is_idle());

    assert!(script.send(JsTask::RunScript {
        source: "1 + 1".to_string(),
        label: None,
    }));
    assert_eq!(script.pending_tasks(), 1);
    while script.pending_tasks() > 0 {
        assert!(Instant::now() < deadline, "timed out waiting for script");
        for result in script.drain_results() {
            script.accept_result_meta(&result);
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(script.is_idle());
}
