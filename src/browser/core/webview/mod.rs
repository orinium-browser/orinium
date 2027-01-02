//! ブラウザのwebview機能。タスクとレンダリング情報の管理を行う。

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::{Rc, Weak};
use std::sync::{Arc, mpsc};
use std::time::Instant;

use crate::engine::animation::{AnimatedOverrides, AnimationRuntime};
use crate::engine::bridge::audio::AudioSinkFactory;
use crate::engine::image_decoder::ImageDecoder;
use crate::engine::layouter::types::{ColorScheme, CursorKeyword, CursorStyle, TextFlowStyle};
use crate::engine::{
    css::{
        self,
        matcher::ElementChain,
        parser::{CssNode, CssNodeType, Parser as CssParser},
        values::CssValue,
    },
    html::HtmlNodeType,
    html::parser::{
        ClassicScriptExecution, ClassicScriptSource, DomTree, Parser as HtmlParser, ScriptKind,
        ScriptingMode,
    },
    input::{hit_dom_id, hit_test},
    js::{
        JsDevToolsRequest, JsDynamicImageRequest, JsDynamicScriptRequest, JsDynamicScriptSource,
        JsDynamicStyleRequest, JsFetchRequest, JsFetchResponse, JsIframeFetchRequest,
        JsMediaCommand, JsModuleFetchRequest, JsProcessor, JsTask, JsTraceEvent, JsWorkerRequest,
    },
    layouter::{
        self, InheritedCss, LayoutResult, NodeId,
        dom_snapshot::DomSnapshot,
        types::{InfoNode, InteractionState, NodeKind},
    },
    origin::Origin,
    permissions::Permissions,
    renderer_model::Image,
    tree::{NodeRef, TreeNode},
    ui::custom_node::{MediaControl, MediaControlState},
};
use crate::platform::{
    audio::default_audio_sink_factory, renderer::text_measurer::PlatformTextMeasurer,
};
use crate::{perf_scope, profile_log};
use ui_layout::{LayoutChild, LayoutNode};
use url::Url;

use self::frame::FrameDirty;
use self::geometry::GeometryHub;
#[cfg(test)]
pub(crate) use self::geometry::MAX_POST_LAYOUT_PASSES;
use self::script::ScriptRuntime;

const USER_AGENT_CSS: &str = include_str!("../../../../resource/user-agent.css");

pub enum WebViewTask {
    AskTabHtml,
    Fetch {
        url: Url,
        kind: FetchKind,
    },
    /// A script requested a top-level navigation (e.g. `form.submit()`);
    /// the tab must re-fetch the page at this URL.
    Navigate {
        url: Url,
        post_body: Option<Vec<u8>>,
    },
    /// A page asked the DevTools bridge to inspect rendered state.
    DevToolsRequest {
        id: u64,
        method: String,
        params: String,
    },
}

mod css_imports;
mod document_parse;
mod fetch;
mod frame;
mod geometry;
mod inspector;
mod layout;
mod loader;
mod resources;
mod script;
mod worker;

use self::layout::LayoutEngine;
use self::loader::PageLoader;
use self::resources::ResourcePipeline;
use self::worker::WorkerManager;

#[derive(Debug, Clone, PartialEq)]
pub enum FetchKind {
    Html,
    FormPost {
        body: Vec<u8>,
    },
    Css,
    Script {
        index: usize,
    },
    DynamicScript {
        node_id: u64,
    },
    /// A module source requested by the JS thread while evaluating. The JS
    /// thread blocks until the response arrives; the UI thread keeps ticking.
    JsModule {
        request_id: u64,
    },
    DynamicCss {
        node_id: u64,
    },
    /// An `@import`-ed stylesheet inside another stylesheet. `target` is the
    /// sheet URL to fetch; the import resolves relative to its own sheet, not
    /// the document base.
    CssImport {
        target: Url,
    },
    Image {
        source: String,
    },
    Audio {
        source: String,
    },
    JavaScript {
        request_id: u64,
        use_cookies: bool,
        method: String,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    },
    Iframe {
        dom_id: u64,
    },
    WorkerScript {
        worker_id: u64,
        worker_endpoint: u64,
        name: String,
        origin: String,
        module: bool,
        shared_port: Option<u64>,
    },
}

/// CSS application strategy.
///
/// - `Batch`: wait for all external CSS to be fetched, then process everything
///   at once on a background thread and apply the result.
/// - `Incremental`: process each CSS file on a background thread as it arrives,
///   applying results progressively.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CssApplicationStrategy {
    Batch,
    Incremental,
}

/// JavaScript execution policy for a page.
///
/// This drives both the HTML parser's scripting mode (so `<noscript>` fallbacks
/// are either hidden or shown) and whether the WebView executes scripts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum JsPolicy {
    /// Scripts run and `<noscript>` contents are kept as raw text.
    #[default]
    Enabled,
    /// Scripts are never executed and `<noscript>` fallbacks are shown.
    Disabled,
}

impl From<JsPolicy> for ScriptingMode {
    fn from(value: JsPolicy) -> ScriptingMode {
        match value {
            JsPolicy::Enabled => ScriptingMode::Enabled,
            JsPolicy::Disabled => ScriptingMode::Disabled,
        }
    }
}

impl From<ScriptingMode> for JsPolicy {
    fn from(value: ScriptingMode) -> JsPolicy {
        match value {
            ScriptingMode::Enabled => JsPolicy::Enabled,
            ScriptingMode::Disabled => JsPolicy::Disabled,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
enum PagePhase {
    Init,
    BeforeHtmlParsing,
    HtmlParsed,
    CssPending,
    CssProcessing,
    CssApplied,
    ScriptApplied,
}

type NavigationCb = Box<dyn Fn(&Url)>;
type FetchCb = Box<dyn Fn(&Url, FetchKind)>;
type ConsoleCb = Box<dyn Fn(u32, &str)>;
type InspectRequestCb = Box<dyn Fn(u64, &str, &str)>;

/// Finds the media control for `snapshot_id` in an info tree.
fn find_media_control(info: &InfoNode, snapshot_id: NodeId) -> Option<&dyn MediaControl> {
    if info.dom_id == Some(snapshot_id)
        && let NodeKind::Custom { node, .. } = &info.kind
        && let Some(control) = node.media_control()
    {
        return Some(control);
    }
    info.children
        .iter()
        .find_map(|child| find_media_control(child, snapshot_id))
}

/// Collects every media control in an info tree with its snapshot DOM id.
fn collect_media_nodes<'a>(info: &'a InfoNode, out: &mut Vec<(NodeId, &'a dyn MediaControl)>) {
    if let NodeKind::Custom { node, .. } = &info.kind
        && let Some(control) = node.media_control()
        && let Some(snapshot_id) = info.dom_id
    {
        out.push((snapshot_id, control));
    }
    for child in &info.children {
        collect_media_nodes(child, out);
    }
}

/// The public window into a page. State and work are owned by the extracted
/// [`LayoutEngine`], [`PageLoader`] and [`ResourcePipeline`] components; this
/// type wires them together and exposes the embedder-facing API.
pub struct WebView {
    loader: PageLoader,
    resources: ResourcePipeline,
    layout: LayoutEngine,
    /// Background JS runtime, its task accounting, mirror sync and script
    /// execution wait queues.
    script: ScriptRuntime,
    /// Page Worker threads, script loads and message wakeups.
    workers: WorkerManager,
    /// Page Worker create/terminate requests waiting for the next tick.
    worker_requests: Vec<JsWorkerRequest>,
    /// Media playback commands waiting for a laid-out media component.
    pending_media_commands: Vec<JsMediaCommand>,
    /// Last media state sent to scripts, keyed by JS-facing DOM id.
    media_states: HashMap<u64, MediaControlState>,

    /// JavaScript execution trace events collected from applied JS results.
    js_trace_events: Vec<JsTraceEvent>,
    /// JavaScript operations currently in progress (best-effort snapshot).
    js_trace_active: Vec<crate::engine::js::JsActiveTrace>,
    js_trace_enabled: bool,
    js_trace_total: u64,
    js_trace_dropped: u64,
    /// Results waiting for DevTools console polling.
    js_console_results: HashMap<u64, String>,
    /// Stable DOM ids for the inspector, assigned lazily over the live tree.
    inspector_ids: RefCell<inspector::DomIdRegistry>,
    selected_dom_id: Option<u64>,

    on_navigation: Option<NavigationCb>,
    on_fetch: Option<FetchCb>,
    on_console: Option<ConsoleCb>,
    on_inspect_request: Option<InspectRequestCb>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ClassicScript {
    Inline(String),
    ImportMap(String),
    Module {
        source: ClassicScriptSource,
        execution: ClassicScriptExecution,
    },
    External {
        url: Url,
        execution: ClassicScriptExecution,
    },
}

impl ClassicScript {
    fn label(&self) -> Option<String> {
        match self {
            Self::Inline(_) => Some("inline script".to_string()),
            Self::Module { .. } | Self::ImportMap(_) => None,
            Self::External { url, .. } => Some(url.as_str().to_string()),
        }
    }
}

/// DocumentInfo holds basic information about the HTML document.
/// It includes the document URL, base URL, title, and DOM tree.
///
/// - document_url: The URL of the document.
/// - base_url: The base URL for resolving relative URLs.
/// - origin: The origin of the document.
/// - title: The title of the document.
/// - dom: The DOM tree of the document.
#[derive(Debug)]
pub struct DocumentInfo {
    document_url: Url,
    base_url: Url,
    pub origin: crate::engine::origin::Origin,
    title: String,
    pub dom: Rc<DomTree>,
}

impl Default for WebView {
    fn default() -> Self {
        Self::new(ColorScheme::default(), JsPolicy::default())
    }
}
impl WebView {
    pub fn new(system_color_scheme: ColorScheme, js_policy: JsPolicy) -> Self {
        Self {
            loader: PageLoader::new(js_policy),
            resources: ResourcePipeline::new(),
            layout: LayoutEngine::new(system_color_scheme),
            script: ScriptRuntime::default(),
            workers: WorkerManager::default(),
            worker_requests: Vec::new(),
            pending_media_commands: Vec::new(),
            media_states: HashMap::new(),
            js_trace_events: Vec::new(),
            js_trace_active: Vec::new(),
            js_trace_enabled: crate::engine::js::default_trace_enabled(),
            js_trace_total: 0,
            js_trace_dropped: 0,
            js_console_results: HashMap::new(),
            inspector_ids: RefCell::new(inspector::DomIdRegistry::default()),
            selected_dom_id: None,
            on_navigation: None,
            on_fetch: None,
            on_console: None,
            on_inspect_request: None,
        }
    }

    pub fn set_css_strategy(&mut self, strategy: CssApplicationStrategy) {
        self.loader.css_strategy = strategy;
    }

    pub fn set_js_policy(&mut self, policy: JsPolicy) {
        if self.loader.js_policy == policy {
            return;
        }
        self.loader.js_policy = policy;
        if policy == JsPolicy::Disabled {
            self.teardown_script_execution();
        } else if !self.script.has_runtime()
            && let Some(dom) = self.loader.document().map(|info| Rc::clone(&info.dom))
        {
            let document_url = self
                .loader
                .document()
                .map(|info| info.document_url.to_string())
                .unwrap_or_default();
            let permissions = self
                .loader
                .document()
                .map(|info| self.loader.page_permissions_for(&info.document_url))
                .unwrap_or_else(Permissions::none);
            let (snapshot, dom_ids) = loader::js_snapshot_from_tree(&dom);
            self.script.start(
                snapshot,
                dom_ids,
                document_url,
                permissions,
                self.layout.viewport,
            );
            self.layout.geometry.reset();
            self.reset_js_trace_buffer();
            self.sync_initial_js_tracing();
        }
    }

    fn reset_js_trace_buffer(&mut self) {
        self.js_trace_events.clear();
        self.js_trace_active.clear();
        self.js_trace_total = 0;
        self.js_trace_dropped = 0;
    }

    fn sync_initial_js_tracing(&mut self) {
        if self.js_trace_enabled == crate::engine::js::default_trace_enabled() {
            return;
        }
        self.script.send(JsTask::SetTracing {
            enabled: self.js_trace_enabled,
        });
    }

    pub fn set_js_tracing(&mut self, enabled: bool) {
        if self.js_trace_enabled == enabled {
            return;
        }
        self.js_trace_enabled = enabled;
        self.script.send(JsTask::SetTracing { enabled });
    }

    pub fn clear_js_trace(&mut self) {
        self.reset_js_trace_buffer();
        self.script.send(JsTask::ClearTrace);
    }

    pub fn js_policy(&self) -> JsPolicy {
        self.loader.js_policy
    }

    pub fn set_privileged(&mut self, privileged: bool) {
        self.loader.privileged = privileged;
    }

    fn teardown_script_execution(&mut self) {
        self.workers.teardown();
        self.worker_requests.clear();
        self.loader
            .teardown_script_execution(&mut self.script, &mut self.resources);
        self.reset_js_trace_buffer();
        self.inspector_ids.borrow_mut().clear();
        self.selected_dom_id = None;
    }

    pub fn tick(&mut self) -> Vec<WebViewTask> {
        let mut tasks = Vec::new();
        self.resources.poll_css_images();
        self.loader.tick_page(
            &mut self.layout,
            &mut self.resources,
            &mut self.script,
            &mut tasks,
            self.on_fetch.as_deref(),
        );

        self.try_apply_js_results();
        self.resources
            .collect_module_fetch_requests(&mut self.script);
        self.resources.schedule_tasks(
            self.loader.base_url(),
            self.layout.layout_pending,
            &mut self.script,
            self.on_fetch.as_deref(),
            self.on_navigation.as_deref(),
            &mut tasks,
        );
        self.schedule_worker_requests(&mut tasks);
        self.workers.poll(&mut self.script);
        self.loader.schedule_css_imports(&mut tasks);
        self.resources.schedule_pending_images(&mut tasks);
        let images_need_layout = self.resources.try_apply_decoded_images(&mut self.script);
        if images_need_layout {
            let ctx = self.loader.layout_context(&self.resources);
            self.layout.update_layout(ctx);
        }
        self.script.run_due_js_timers();
        let ctx = self.loader.layout_context(&self.resources);
        self.layout.try_apply_layout_results(ctx, &mut self.script);
        self.layout.dispatch_scroll_events(&mut self.script);
        self.apply_media_commands();
        self.sync_media_state();
        if !self.layout.layout_pending {
            self.script.release_awaiting_scripts();
            self.resources.finish_decoded_images(&mut self.script);
        }
        self.drain_write_backs();
        self.sync_dom_to_worker();
        let ctx = self.loader.layout_context(&self.resources);
        self.layout.sample_animation_runtime(ctx);
        self.loader
            .maybe_dispatch_window_load(&mut self.script, &self.layout, &self.resources);
        tasks
    }

    pub fn on_html_fetched(&mut self, html: String, document_url: Url) {
        self.workers.teardown();
        self.worker_requests.clear();
        self.pending_media_commands.clear();
        self.media_states.clear();
        self.loader.load_html(
            html,
            document_url,
            &mut self.resources,
            &mut self.layout,
            &mut self.script,
        );
        self.reset_js_trace_buffer();
        self.sync_initial_js_tracing();
        self.inspector_ids.borrow_mut().clear();
        self.selected_dom_id = None;
    }

    pub fn on_css_fetched(&mut self, css: String) {
        self.loader
            .on_css_fetched(css, &mut self.resources, &mut self.layout, &mut self.script);
    }

    pub fn on_css_fetched_from(&mut self, css: String, stylesheet_url: &Url) {
        self.loader.on_css_fetched_from(
            css,
            stylesheet_url,
            &mut self.resources,
            &mut self.layout,
            &mut self.script,
        );
    }

    pub fn on_css_import_fetched(&mut self, source: String, url: &Url) {
        self.loader.on_css_import_fetched(
            source,
            url,
            &mut self.resources,
            &mut self.layout,
            &mut self.script,
        );
    }

    pub fn on_css_import_fetch_failed(&mut self, url: &Url) {
        self.loader.on_css_import_fetch_failed(
            url,
            &mut self.resources,
            &mut self.layout,
            &mut self.script,
        );
    }

    pub fn on_image_fetched(&mut self, source: String, bytes: &[u8]) -> anyhow::Result<()> {
        self.resources.on_image_fetched(source, bytes)
    }

    pub fn on_audio_fetched(&mut self, source: String, bytes: &[u8]) {
        if self.resources.on_audio_fetched(source, bytes) {
            let ctx = self.loader.layout_context(&self.resources);
            self.layout.update_layout(ctx);
        }
    }

    pub fn on_script_fetched(&mut self, index: usize, source: String) {
        self.loader
            .on_script_fetched(index, source, &self.layout, &mut self.script);
    }

    pub fn on_script_fetch_failed(&mut self, index: usize) {
        self.loader.on_script_fetch_failed(index, &mut self.script);
    }

    pub fn on_dynamic_script_fetched(&mut self, node_id: u64, source: String, url: &Url) {
        self.loader.on_dynamic_script_fetched(
            node_id,
            source,
            url,
            &mut self.script,
            self.layout.layout_pending,
        );
    }

    pub fn on_dynamic_script_fetch_failed(&mut self, node_id: u64) {
        self.script.send_script(
            JsTask::DispatchElementEvent {
                dom_id: node_id,
                event_type: "error".to_string(),
            },
            self.layout.layout_pending,
        );
    }

    pub fn on_dynamic_style_fetched(&mut self, node_id: u64, source: String, stylesheet_url: &Url) {
        self.loader.on_dynamic_style_fetched(
            node_id,
            source,
            stylesheet_url,
            &mut self.resources,
            &mut self.layout,
            &mut self.script,
        );
    }

    pub fn on_dynamic_style_fetch_failed(&mut self, node_id: u64) {
        self.script.send(JsTask::DispatchElementEvent {
            dom_id: node_id,
            event_type: "error".to_string(),
        });
    }

    pub fn on_js_fetch_succeeded(&mut self, request_id: u64, response: JsFetchResponse) {
        self.script.send(JsTask::ResolveFetch {
            id: request_id,
            response,
        });
    }

    pub fn on_js_fetch_failed(&mut self, request_id: u64, reason: String) {
        self.script.send(JsTask::RejectFetch {
            id: request_id,
            reason,
        });
    }

    pub fn on_module_fetched(&mut self, request_id: u64, source: String) {
        self.resources.pending_module_fetch_urls.remove(&request_id);
        self.script.provide_module_source(request_id, Ok(source));
    }

    pub fn on_module_fetch_failed(&mut self, request_id: u64, reason: String) {
        self.resources.pending_module_fetch_urls.remove(&request_id);
        self.script.provide_module_source(request_id, Err(reason));
    }

    pub fn on_iframe_fetched(&mut self, dom_id: u64, html: String, final_url: Url) {
        self.script.send(JsTask::ResolveIframe {
            dom_id,
            html,
            url: final_url.to_string(),
        });
    }

    pub fn on_iframe_fetch_failed(&mut self, dom_id: u64) {
        self.script.send(JsTask::RejectIframe { dom_id });
    }

    pub fn on_devtools_response(&mut self, id: u64, result: String) {
        self.script.send(JsTask::ResolveDevTools { id, result });
    }

    pub fn inspect(&mut self, method: &str, params: &str) -> Result<serde_json::Value, String> {
        if method == "evaluate" {
            let parsed: serde_json::Value =
                serde_json::from_str(params).map_err(|error| error.to_string())?;
            let id = parsed
                .get("id")
                .and_then(serde_json::Value::as_u64)
                .ok_or_else(|| "params must include an integer id".to_string())?;
            let source = parsed
                .get("source")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| "params must include a source string".to_string())?;
            if !self.script.has_runtime() {
                return Err("page JavaScript runtime is not ready".to_string());
            }
            self.script.send(JsTask::EvaluateConsole {
                id,
                source: source.to_string(),
            });
            return Ok(serde_json::json!({"id": id, "pending": true}));
        }
        inspector::handle(self, method, params)
    }

    pub fn update_page(&mut self) {
        self.loader.mark_document_dirty();
        self.layout.ensure_text_measurer();
        let ctx = self.loader.layout_context(&self.resources);
        self.layout.update_layout(ctx);
        self.script.mark_dom_dirty();
    }

    pub fn on_js_click(&mut self, dom_id: u32) -> bool {
        let Some(js_dom_id) = self
            .script
            .js_dom_id_for_snapshot(&self.layout.layout_dom_refs, dom_id)
        else {
            return false;
        };
        // The click runs on the JS worker. Request another frame so the next
        // tick can collect its DOM snapshot and paint any resulting updates.
        self.script.send(JsTask::Click { dom_id: js_dom_id })
    }

    pub fn set_text_measurer(&mut self, measurer: Option<Arc<PlatformTextMeasurer>>) {
        self.layout.set_text_measurer(measurer);
    }

    pub fn text_measurer(&self) -> Option<&Arc<PlatformTextMeasurer>> {
        self.layout.text_measurer()
    }

    pub fn cursor_at(&self, x: f32, y: f32) -> Option<CursorStyle> {
        self.layout.cursor_at(x, y)
    }

    pub fn inspect_element_at(&mut self, x: f32, y: f32) -> Option<u64> {
        let node = {
            let (layout, info) = self.layout.layout_and_info.as_ref()?;
            let path = hit_test(layout, info, x, y);
            let layout_dom_id = hit_dom_id(&path)? as usize;
            self.layout
                .snapshot_cache
                .as_ref()
                .and_then(|cache| cache.dom_refs.get(layout_dom_id))
                .and_then(Weak::upgrade)?
        };
        let mut registry = self.inspector_ids.borrow_mut();
        Some(registry.intern(&node))
    }

    pub fn navigate(&mut self) {
        self.reset_for_navigation();
    }

    pub fn load_url(&mut self, url: &Url) {
        if let Some(cb) = &self.on_navigation {
            cb(url);
        } else {
            self.reset_for_navigation();
        }
    }

    pub fn set_on_navigation<F>(&mut self, cb: F)
    where
        F: Fn(&Url) + 'static,
    {
        self.on_navigation = Some(Box::new(cb));
    }

    pub fn set_on_fetch<F>(&mut self, cb: F)
    where
        F: Fn(&Url, FetchKind) + 'static,
    {
        self.on_fetch = Some(Box::new(cb));
    }

    pub fn set_on_console<F>(&mut self, cb: F)
    where
        F: Fn(u32, &str) + 'static,
    {
        self.on_console = Some(Box::new(cb));
    }

    pub fn set_on_inspect_request<F>(&mut self, cb: F)
    where
        F: Fn(u64, &str, &str) + 'static,
    {
        self.on_inspect_request = Some(Box::new(cb));
    }

    fn reset_for_navigation(&mut self) {
        self.loader.reset_for_navigation();
        self.resources.reset_for_navigation();
        self.layout.reset();
        self.script.teardown();
        self.pending_media_commands.clear();
        self.media_states.clear();
        self.reset_js_trace_buffer();
        self.inspector_ids.borrow_mut().clear();
        self.selected_dom_id = None;
    }

    pub fn set_system_color_scheme(&mut self, scheme: ColorScheme) {
        let ctx = self.loader.layout_context(&self.resources);
        self.layout.set_system_color_scheme(scheme, ctx);
    }

    pub fn title(&self) -> Option<&String> {
        self.loader.title()
    }

    pub fn set_interaction_paths(&mut self, hovered_path: Vec<u32>, active_path: Vec<u32>) -> bool {
        let ctx = self.loader.layout_context(&self.resources);
        self.layout
            .set_interaction_paths(hovered_path, active_path, ctx)
    }

    pub fn clear_active_interaction(&mut self) -> bool {
        let ctx = self.loader.layout_context(&self.resources);
        self.layout.clear_active_interaction(ctx)
    }

    pub fn relayout(&mut self, viewport: (f32, f32)) {
        let ctx = self.loader.layout_context(&self.resources);
        self.layout.relayout(viewport, ctx, &mut self.script);
    }

    pub fn scroll_at(&mut self, px: f32, py: f32, dx: f32, dy: f32, viewport: (f32, f32)) {
        let ctx = self.loader.layout_context(&self.resources);
        self.layout
            .scroll_at(px, py, dx, dy, viewport, ctx, &mut self.script);
    }

    pub fn scroll_to_fragment(&mut self, url: &Url) {
        if let Some(info) = self.loader.document_info.as_mut() {
            info.document_url = url.clone();
        }
        self.layout.scroll_to_fragment(url, &mut self.script);
    }

    pub fn is_ready_for_snapshot(&self) -> bool {
        self.loader.phase == PagePhase::ScriptApplied
            && (!self.script.has_runtime() || self.loader.window_load_dispatched)
            && self.script.is_idle()
            && !self.resources.has_pending_subresource_work(&self.script)
            && self.resources.pending_image_decodes == 0
            && !self.layout.layout_pending
            && !self.layout.geometry.has_pending_scroll_events()
            && self.layout.layout_and_info.is_some()
    }

    pub fn layout_and_info(&self) -> Option<(&LayoutNode, &InfoNode)> {
        self.layout.layout_and_info()
    }

    pub fn layout_and_info_mut(&mut self) -> Option<(&LayoutNode, &mut InfoNode)> {
        self.layout.layout_and_info_mut()
    }

    pub fn document_info(&self) -> Option<&DocumentInfo> {
        self.loader.document()
    }

    pub fn document_url(&self) -> Option<&Url> {
        self.loader.document_url()
    }

    pub fn base_url(&self) -> Option<&Url> {
        self.loader.base_url()
    }

    /// Returns the classic scripts collected from the document, in order.
    pub fn classic_scripts(&self) -> &[ClassicScript] {
        &self.loader.classic_scripts
    }

    /// Returns the background JS processor, if one is running.
    pub fn js_processor(&self) -> Option<&JsProcessor> {
        self.script.processor.as_ref()
    }

    /// Returns the number of JS tasks sent but not yet applied.
    pub fn pending_js_tasks(&self) -> usize {
        self.script.pending_tasks()
    }

    /// Increments the pending JS task counter.
    pub fn add_pending_js_task(&mut self) {
        self.script.pending_tasks += 1;
    }

    pub fn set_animation_visible(&mut self, visible: bool) {
        self.layout.set_animation_visible(visible);
    }

    pub fn needs_redraw(&self) -> bool {
        self.layout.needs_redraw()
    }

    pub fn clear_redraw_flag(&mut self) {
        self.layout.clear_redraw_flag();
    }

    fn try_apply_js_results(&mut self) {
        let results = self.script.drain_results();
        if results.is_empty() {
            return;
        }
        for result in results {
            self.script.accept_result_meta(&result);
            let from_post_layout = self.layout.geometry.finish_task(result.version);
            if !from_post_layout && result.dom.is_some() {
                self.layout.geometry.reset_budget();
            }
            self.resources
                .pending_js_fetches
                .extend(result.fetch_requests);
            self.resources
                .pending_module_fetches
                .extend(result.module_requests);
            self.resources
                .pending_devtools_requests
                .extend(result.devtools_requests);
            let trace = result.js_trace;
            self.js_trace_total = trace.total;
            self.js_trace_dropped = trace.dropped;
            self.js_trace_active = trace.active;
            if !trace.events.is_empty() {
                self.js_trace_events.extend(trace.events);
                const MAX_UI_TRACE_EVENTS: usize = 1024;
                if self.js_trace_events.len() > MAX_UI_TRACE_EVENTS {
                    let excess = self.js_trace_events.len() - MAX_UI_TRACE_EVENTS;
                    self.js_trace_events.drain(..excess);
                }
            }
            self.js_console_results.extend(result.console_results);
            self.resources
                .pending_dynamic_scripts
                .extend(result.dynamic_script_requests);
            self.resources
                .pending_dynamic_styles
                .extend(result.dynamic_style_requests);
            self.resources
                .pending_dynamic_images
                .extend(result.dynamic_image_requests);
            self.worker_requests.extend(result.worker_requests);
            self.resources
                .pending_iframe_fetches
                .extend(result.iframe_fetch_requests);
            self.resources
                .pending_navigations
                .extend(result.navigation_requests);
            self.pending_media_commands.extend(result.media_commands);

            let Some(snapshot) = result.dom else {
                continue;
            };
            if from_post_layout {
                self.layout.geometry.consume_post_layout_budget();
            }
            let style_sources_changed = {
                let Some(info) = self.loader.document_info.as_mut() else {
                    continue;
                };
                let previous_style_signature = loader::inline_style_signature(&info.dom);
                let previous_dom_version = info.dom.version();
                let (tree, dom_ids) = snapshot.into_tree();
                self.layout.iframe_content.clear();
                for iframe_doc in result.iframe_documents {
                    self.layout
                        .iframe_content
                        .insert(iframe_doc.iframe_dom_id, iframe_doc.content);
                }
                info.dom = Rc::new(tree);
                info.dom.set_version_at_least(previous_dom_version + 1);
                let style_sources_changed =
                    previous_style_signature != loader::inline_style_signature(&info.dom);
                self.script.replace_dom_ids(dom_ids);
                self.layout.geometry.note_dom_commit();
                loader::graft_iframe_documents(
                    &info.dom,
                    self.script.dom_ids(),
                    &self.layout.iframe_content,
                );
                self.layout.snapshot_cache = None;
                self.layout.layout_dom_refs.clear();
                self.layout.interaction_state = Arc::new(InteractionState::default());
                self.layout.interaction_version = 0;
                style_sources_changed
            };
            if style_sources_changed {
                self.layout.dirty.mark_style();
            }
            let ctx = self.loader.layout_context(&self.resources);
            self.layout
                .refresh_layout_after_dom_change(ctx, &self.loader.linked_css);
            self.layout.dirty.mark_paint();
        }
    }

    /// Finds the media control for a JS-facing DOM id in the committed layout.
    fn media_control_for_js_id(&self, js_dom_id: u64) -> Option<&dyn MediaControl> {
        let (_, info) = self.layout.layout_and_info.as_ref()?;
        let snapshot_id =
            self.layout
                .layout_dom_refs
                .iter()
                .enumerate()
                .find_map(|(index, weak)| {
                    let node = weak.upgrade()?;
                    (self.script.js_dom_id_for_node(&node) == Some(js_dom_id))
                        .then_some(index as NodeId)
                })?;
        find_media_control(info, snapshot_id)
    }

    /// Applies playback commands from scripts to laid-out media components.
    ///
    /// Commands that arrive before layout finishes stay queued; commands for
    /// elements without a component (detached elements) are dropped.
    fn apply_media_commands(&mut self) {
        if self.pending_media_commands.is_empty() {
            return;
        }
        let commands = std::mem::take(&mut self.pending_media_commands);
        let layout_pending = self.layout.layout_pending;
        let mut retry = Vec::new();
        for command in commands {
            let dom_id = command.dom_id();
            let Some(control) = self.media_control_for_js_id(dom_id) else {
                if layout_pending {
                    retry.push(command);
                }
                continue;
            };
            let result = match command {
                JsMediaCommand::Play { .. } => control.play(),
                JsMediaCommand::Pause { .. } => control.pause(),
                JsMediaCommand::Seek { time, .. } => control.seek(time),
                JsMediaCommand::Load { .. } => {
                    control.load();
                    Ok(())
                }
            };
            if let Err(error) = result {
                log::warn!("media command failed for element {dom_id}: {error}");
            }
        }
        self.pending_media_commands = retry;
    }

    /// Sends current playback state and media events back to scripts.
    fn sync_media_state(&mut self) {
        let entries: Vec<(u64, MediaControlState)> = {
            let Some((_, info)) = self.layout.layout_and_info.as_ref() else {
                return;
            };
            let mut media_nodes = Vec::new();
            collect_media_nodes(info, &mut media_nodes);
            media_nodes
                .into_iter()
                .filter_map(|(snapshot_id, control)| {
                    let js_dom_id = self
                        .script
                        .js_dom_id_for_snapshot(&self.layout.layout_dom_refs, snapshot_id)?;
                    Some((js_dom_id, control.state()))
                })
                .collect()
        };
        let layout_pending = self.layout.layout_pending;
        let mut live_ids = HashSet::new();
        for (js_dom_id, state) in entries {
            live_ids.insert(js_dom_id);
            let previous = self.media_states.get(&js_dom_id).copied();
            let changed = previous.map_or(true, |p| {
                p.paused != state.paused
                    || p.ended != state.ended
                    || (p.duration - state.duration).abs() > 0.001
                    || (p.current_time - state.current_time).abs() >= 0.05
            });
            let metadata_event =
                previous.is_some_and(|p| p.duration <= 0.0) && state.duration > 0.0;
            let ended_event = previous.is_some_and(|p| !p.ended && state.ended);
            if changed {
                self.script.send(JsTask::SetMediaState {
                    dom_id: js_dom_id,
                    state,
                });
            }
            for (fire, event_type) in [(metadata_event, "loadedmetadata"), (ended_event, "ended")] {
                if fire {
                    self.script.send_script(
                        JsTask::DispatchElementEvent {
                            dom_id: js_dom_id,
                            event_type: event_type.to_string(),
                        },
                        layout_pending,
                    );
                }
            }
            self.media_states.insert(js_dom_id, state);
        }
        self.media_states.retain(|id, _| live_ids.contains(id));
    }

    fn sync_dom_to_worker(&mut self) {
        let Some(doc_info) = self.loader.document() else {
            return;
        };
        self.script.sync_mirror(&doc_info.dom);
    }

    fn drain_write_backs(&mut self) {
        let ctx = self.loader.layout_context(&self.resources);
        let (applied, submits) = self.layout.apply_write_backs(ctx);
        if applied {
            self.loader.mark_document_dirty();
            self.script.mark_dom_dirty();
        }
        if !submits.is_empty() {
            self.sync_dom_to_worker();
            if !self.script.has_runtime() {
                return;
            }
            for node_id in submits {
                let Some(js_dom_id) = self
                    .script
                    .js_dom_id_for_snapshot(&self.layout.layout_dom_refs, node_id)
                else {
                    continue;
                };
                self.script.send(JsTask::DispatchElementEvent {
                    dom_id: js_dom_id,
                    event_type: "submit".to_string(),
                });
            }
        }
    }

    #[cfg(test)]
    fn rebuild_styles_and_layout(&mut self) {
        let ctx = self.loader.layout_context(&self.resources);
        self.layout
            .rebuild_styles_and_layout(ctx, &self.loader.linked_css);
    }

    #[cfg(test)]
    fn send_script(&mut self, source: &str, label: Option<&str>) {
        self.loader
            .send_script(source, label, &mut self.script, self.layout.layout_pending);
    }

    #[cfg(test)]
    pub(crate) fn run_test_script(&mut self, source: &str, label: Option<&str>) -> bool {
        self.script.send(JsTask::RunScript {
            source: source.to_string(),
            label: label.map(str::to_string),
        })
    }

    #[cfg(test)]
    pub(crate) fn style_resolution_version(&self) -> u64 {
        self.layout.resolved_styles_version
    }

    pub(super) fn finish_image(&mut self, source: String, success: bool) {
        self.script.send(JsTask::FinishImage { source, success });
    }
}

#[cfg(test)]
mod component_tests;
#[cfg(test)]
mod tests;
