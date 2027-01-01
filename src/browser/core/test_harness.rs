//! Headless driver for the page rendering pipeline.
//!
//! A test using this harness never opens a window. It owns a [`Tab`] and
//! advances the same path the GUI uses:
//!
//! 1. `tick()` the tab,
//! 2. answer every `TabTask::Fetch` from an in-memory fixture or the bundled
//!    `resource/` tree,
//! 3. draw when the tab asks for a redraw (this is how the viewport and the JS
//!    measurement snapshot are refreshed in the GUI),
//! 4. wait for a condition or for the whole pipeline to become idle.
//!
//! JS runs on a background thread, so the wait helpers loop with a bounded
//! wall-clock timeout and yield between iterations.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use url::Url;

use crate::browser::core::resource_loader::{
    BrowserNetworkError, BrowserResourceLoader, BrowserResponse,
};
use crate::browser::core::tab::{Tab, TabTask};
use crate::browser::core::webview::{JsPolicy, WebView};
use crate::engine::html::HtmlNodeType;
use crate::engine::layouter::types::{ColorScheme, InfoNode};
use crate::engine::tree::NodeRef;
use crate::platform::network::StatusCode;

/// Upper bound on how long a wait helper may spin for the background JS or
/// layout workers. Debug builds can be slow, so this is generous.
const WAIT_TIMEOUT: Duration = Duration::from_secs(10);

/// A windowless page session driven by ticking a [`Tab`].
pub(crate) struct PipelineHarness {
    tab: Tab,
    viewport: (f32, f32),
    loader: BrowserResourceLoader,
    fixtures: HashMap<String, Vec<u8>>,
}

impl PipelineHarness {
    /// Creates a session with JS enabled and the given viewport size in CSS
    /// pixels.
    pub(crate) fn new(viewport: (f32, f32)) -> Self {
        Self {
            tab: Tab::new(ColorScheme::default(), JsPolicy::Enabled),
            viewport,
            loader: BrowserResourceLoader::offline(),
            fixtures: HashMap::new(),
        }
    }

    /// Makes `url` resolve to `body` when the page requests it.
    ///
    /// Fixtures take priority over the bundled resources, so a test can also
    /// replace an external stylesheet or script of a bundled page by URL.
    pub(crate) fn register_fixture(&mut self, url: &str, body: impl AsRef<[u8]>) {
        let url = Url::parse(url).expect("fixture URL must parse");
        self.fixtures
            .insert(url.to_string(), body.as_ref().to_vec());
    }

    /// Navigates to `url` and waits for the page to load and settle.
    pub(crate) fn load_url(&mut self, url: &str) -> &mut Self {
        let url = Url::parse(url).expect("page URL must parse");
        self.tab.navigate(url);
        self.settle();
        self
    }

    /// Registers `html` as the document at `url`, loads it, and waits for the
    /// page to load and settle.
    pub(crate) fn load_html(&mut self, url: &str, html: &str) -> &mut Self {
        self.register_fixture(url, html);
        self.load_url(url)
    }

    /// Mutable access to the tab for tests that drive input directly.
    pub(crate) fn tab_mut(&mut self) -> &mut Tab {
        &mut self.tab
    }

    /// Advances the pipeline by one GUI-like frame.
    pub(crate) fn step(&mut self) {
        // The GUI keeps the layout applied for the window size and publishes
        // fresh geometry to JS while drawing.
        self.tab.relayout(self.viewport);
        let tasks = self.tab.tick();
        for task in tasks {
            match task {
                TabTask::Fetch {
                    url,
                    kind,
                    origin,
                    permissions,
                    generation,
                } => {
                    let response = self.resolve_fetch(&url);
                    self.tab
                        .deliver_fetch(kind, url, origin, permissions, response, generation);
                }
                TabTask::NeedsRedraw | TabTask::DevToolsRequest { .. } => {}
            }
        }
        if self.tab.needs_redraw() {
            let mut commands = Vec::new();
            self.tab
                .draw(&mut commands, self.viewport.0, self.viewport.1);
        }
    }

    /// Ticks until `done` holds, or panics after the wait timeout.
    pub(crate) fn pump_until(&mut self, mut done: impl FnMut(&Tab) -> bool, what: &str) {
        let deadline = Instant::now() + WAIT_TIMEOUT;
        while !done(&self.tab) {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            self.step();
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Ticks until the page has loaded, no JS task is in flight, the layout
    /// tree is applied for the current inputs, and any side effects of the
    /// last JS measurement snapshot (for example observer callbacks) have
    /// been committed.
    pub(crate) fn settle(&mut self) -> &mut Self {
        self.pump_until(
            |tab| tab.webview().is_some_and(WebView::is_ready_for_snapshot),
            "the page pipeline to settle",
        );
        self
    }

    /// Scrolls at the center of the viewport by `(dx, dy)`, then settles.
    ///
    /// Returns whether any scroll offset moved.
    pub(crate) fn scroll_by(&mut self, dx: f32, dy: f32) -> bool {
        let before = self.scroll_signature();
        let (x, y) = (self.viewport.0 / 2.0, self.viewport.1 / 2.0);
        self.tab.scroll_at(x, y, dx, dy, self.viewport);
        let moved = self.scroll_signature() != before;
        self.settle();
        moved
    }

    /// Runs `source` in the page's JS runtime, then settles so any DOM commit,
    /// relayout, and observer callback it caused are visible to the test.
    pub(crate) fn eval(&mut self, source: &str) -> &mut Self {
        {
            let webview = self.tab.webview_mut().expect("a loaded webview");
            assert!(
                webview.run_test_script(source, Some("pipeline harness")),
                "an enabled JS runtime"
            );
        }
        self.settle();
        self
    }

    /// Evaluates a JS expression and returns its string value.
    ///
    /// The value is stored in a fresh attribute on `<html>` so it arrives
    /// through a normal DOM commit. Each call uses a new attribute, so a
    /// failed expression cannot leave a previous value behind.
    pub(crate) fn eval_value(&mut self, expression: &str) -> String {
        static NEXT_PROBE: AtomicUsize = AtomicUsize::new(0);
        let attribute = format!(
            "data-harness-probe-{}",
            NEXT_PROBE.fetch_add(1, Ordering::Relaxed)
        );
        self.eval(&format!(
            "document.documentElement.setAttribute('{attribute}', String(({expression})));"
        ));
        self.attr_of_tag("html", &attribute)
            .unwrap_or_else(|| panic!("probe expression stored no value: {expression}"))
    }

    /// Version of the resolved stylesheet set.
    pub(crate) fn style_resolution_version(&self) -> u64 {
        self.tab
            .webview()
            .map_or(0, WebView::style_resolution_version)
    }

    /// Attribute value of the first element with the given tag name.
    pub(crate) fn attr_of_tag(&self, tag: &str, attribute: &str) -> Option<String> {
        let dom = &self.tab.webview()?.document_info()?.dom;
        let node = dom.get_elements_by_tag_name(tag).into_iter().next()?;
        let value = node.borrow().value.get_attr(attribute).map(str::to_owned);
        value
    }

    /// Attribute value of the element with the given id.
    pub(crate) fn attr_by_id(&self, id: &str, attribute: &str) -> Option<String> {
        let dom = &self.tab.webview()?.document_info()?.dom;
        let node = dom.get_element_by_id(id)?;
        let value = node.borrow().value.get_attr(attribute).map(str::to_owned);
        value
    }

    /// All elements that carry the given class token.
    pub(crate) fn elements_by_class(&self, class_name: &str) -> Vec<NodeRef<HtmlNodeType>> {
        self.tab
            .webview()
            .and_then(|wv| wv.document_info())
            .map(|info| info.dom.get_elements_by_class_name(class_name))
            .unwrap_or_default()
    }

    /// Whether the live DOM node has the given class token.
    pub(crate) fn node_has_class(node: &NodeRef<HtmlNodeType>, class_name: &str) -> bool {
        let borrowed = node.borrow();
        let has = borrowed
            .value
            .get_attr("class")
            .is_some_and(|classes| classes.split_whitespace().any(|token| token == class_name));
        has
    }

    fn resolve_fetch(&self, url: &Url) -> Result<BrowserResponse, BrowserNetworkError> {
        if let Some(body) = self.fixtures.get(url.as_str()) {
            return Ok(BrowserResponse {
                url: url.to_string(),
                status: StatusCode(200),
                status_text: "OK".to_string(),
                body: body.clone(),
                headers: Vec::new(),
            });
        }
        self.loader
            .fetch_blocking(url.clone())
            .map_err(BrowserNetworkError::AnyhowError)
    }

    /// Every non-zero scroll offset in the current layout tree. Comparing two
    /// signatures tells whether a scroll landed on any container.
    fn scroll_signature(&self) -> Vec<(u32, u32)> {
        let Some((_, info)) = self.tab.layout_and_info() else {
            return Vec::new();
        };
        fn walk(info: &InfoNode, out: &mut Vec<(u32, u32)>) {
            let (x, y) = info.kind.scroll_offsets();
            if x != 0.0 || y != 0.0 {
                out.push((x.to_bits(), y.to_bits()));
            }
            for child in &info.children {
                walk(child, out);
            }
        }
        let mut out = Vec::new();
        walk(info, &mut out);
        out
    }
}
