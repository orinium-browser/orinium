//! Minimal JS runtime backed by `pixi_byte`.
//!
//! Installs a small set of DOM bindings (`console`, `document.getElementById`,
//! element properties). The engine never imports `platform`; DOM access goes
//! through the shared host slot that `JsRuntime` registers on the VM. The
//! runtime normally lives on a background thread (see [`processor`]), owning a
//! private mirror of the DOM that is synced with the UI thread via
//! [`DomSnapshot`] commits. It can also be used directly on any thread.

use crate::engine::html::{DomTree, HtmlNodeType};
use crate::engine::js::web_apis::dom::computed_style;
use crate::engine::js::web_apis::dom::document::IframeDocument;
use crate::engine::layouter::dom_snapshot::DomSnapshot;
use crate::engine::permissions::Permissions;
use crate::engine::tree::NodeRef;
use crate::engine::ui::custom_node::MediaControlState;
use pixi_byte::value::jsobject::JSObject;
use pixi_byte::{JSError, JSValue};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::{Duration, Instant};

pub mod devtools;
pub mod processor;
pub use devtools::JsDevToolsRequest;
pub use processor::{JsProcessor, JsTask, JsTaskResult};

mod common;
mod document_url;
mod import_map;
pub mod loader;
pub(crate) mod module;
mod modules;
pub(crate) mod runtime;
mod trace;
pub use document_url::DocumentUrl;
pub use module::{ChannelModuleFetcher, ImportMap, JsModuleFetchRequest, ModuleFetcher, ModuleMap};
pub use trace::{JsActiveTrace, JsTraceBatch, JsTraceEvent, JsTraceKind};
pub(crate) mod web_apis;
pub use web_apis::missing_api_detector;
pub(crate) mod worker;

/// Whether a freshly created runtime records JavaScript execution by default.
pub fn default_trace_enabled() -> bool {
    trace::default_enabled()
}

// Re-export items needed by sibling modules.
pub(crate) use common::{
    host_read_only_property, is_callable, node_dom_id, with_host, with_host_mut,
};
pub(crate) use web_apis::dom::document::expose_node;
pub(crate) use web_apis::dom::events::{event_flag, make_event};
pub(crate) use web_apis::network::{make_fetch_response, resolve_xml_http_request};

// ---------------------------------------------------------------------------
// Core types
// ---------------------------------------------------------------------------

pub(crate) struct JsTimer {
    id: u64,
    callback: JSValue,
    arguments: Vec<JSValue>,
    deadline: Instant,
    interval: Option<Duration>,
}

pub(crate) struct JsFetchCapability {
    resolve: JSValue,
    reject: JSValue,
}

/// A fetch request waiting to be dispatched by the browser network layer.
#[derive(Debug)]
pub struct JsFetchRequest {
    pub id: u64,
    pub url: String,
    pub method: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub(crate) use_cookies: bool,
}

/// Playback state of one HTML media element (`<audio>`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MediaElementState {
    pub paused: bool,
    pub ended: bool,
    pub duration: f64,
    pub current_time: f64,
    pub ready_state: u8,
    pub volume: f64,
    pub muted: bool,
}

impl Default for MediaElementState {
    fn default() -> Self {
        Self {
            paused: true,
            ended: false,
            duration: 0.0,
            current_time: 0.0,
            ready_state: 0,
            volume: 1.0,
            muted: false,
        }
    }
}

/// A playback request queued by a script for the browser-side media component.
#[derive(Debug, Clone, PartialEq)]
pub enum JsMediaCommand {
    Play { dom_id: u64 },
    Pause { dom_id: u64 },
    Seek { dom_id: u64, time: f64 },
    Load { dom_id: u64 },
}

impl JsMediaCommand {
    /// JS-facing DOM id of the media element this command targets.
    pub fn dom_id(&self) -> u64 {
        match self {
            Self::Play { dom_id }
            | Self::Pause { dom_id }
            | Self::Seek { dom_id, .. }
            | Self::Load { dom_id } => *dom_id,
        }
    }
}

/// A document navigation. The body is kept out of the URL and history.
#[derive(Debug)]
pub(crate) struct JsNavigation {
    pub url: String,
    pub post_body: Option<Vec<u8>>,
}

/// An `<iframe src="...">` whose content has to be fetched and parsed.
#[derive(Debug)]
pub struct JsIframeFetchRequest {
    /// The DOM id of the `<iframe>` element requesting the load.
    pub dom_id: u64,
    /// The absolute (resolved) URL of the iframe source.
    pub url: String,
}

/// The serialized content document of a single `<iframe>`, carried from the JS
/// thread so the layout can render it nested inside the host page.
#[derive(Debug)]
pub struct IframeContentSnapshot {
    /// The JS-facing DOM id of the `<iframe>` element this content belongs to.
    pub iframe_dom_id: u64,
    /// The iframe's content document tree, serialized as a movable snapshot.
    pub content: DomSnapshot,
}

/// An error from a script, module, promise reaction or event handler.
///
/// The browser layer converts these into `window.onerror` and
/// `unhandledrejection` events; the runtime never does that conversion itself.
#[derive(Debug, Clone)]
pub struct JsErrorReport {
    pub message: String,
    /// Source URL of the code that failed, when known.
    pub source: Option<String>,
    /// True when the error came from a rejected promise nobody handled.
    pub unhandled_rejection: bool,
}

/// A script element inserted by JavaScript after the initial HTML parse.
#[derive(Debug)]
pub(crate) struct JsDynamicScriptRequest {
    pub(crate) node_id: u64,
    pub(crate) source: JsDynamicScriptSource,
    pub(crate) kind: crate::engine::html::parser::ScriptKind,
}

pub(crate) use crate::engine::html::parser::ClassicScriptSource as JsDynamicScriptSource;

#[derive(Debug)]
pub(crate) struct JsDynamicStyleRequest {
    pub(crate) node_id: u64,
    pub(crate) url: String,
}

/// An image element created or populated after the initial HTML parse.
#[derive(Debug)]
pub(crate) struct JsDynamicImageRequest {
    pub(crate) source: String,
}

/// A page `Worker` lifecycle request handled by the browser layer.
#[derive(Debug)]
pub(crate) enum JsWorkerRequest {
    /// Fetch the worker script, then start the thread on this endpoint pair.
    Create {
        worker_id: u64,
        worker_endpoint: u64,
        url: String,
        name: String,
        origin: String,
        module: bool,
        shared_port: Option<u64>,
    },
    /// Stop the worker thread and release its endpoints.
    Terminate { worker_id: u64 },
}

/// Geometry produced by the committed layout tree for a live DOM element.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct JsLayoutMetrics {
    pub offset_left: f64,
    pub offset_top: f64,
    pub offset_width: f64,
    pub offset_height: f64,
    pub client_width: f64,
    pub client_height: f64,
    pub rect_left: f64,
    pub rect_top: f64,
    pub rect_width: f64,
    pub rect_height: f64,
}

/// The response data exposed to a JavaScript `Response` object.
#[derive(Debug)]
pub struct JsFetchResponse {
    pub url: String,
    pub status: u16,
    pub status_text: String,
    pub redirected: bool,
    pub body: Vec<u8>,
    pub headers: Vec<(String, String)>,
}

/// A registered custom element definition.
#[derive(Clone)]
pub(crate) struct CustomElementDefinition {
    pub(crate) constructor: JSValue,
    pub(crate) connected_callback: Option<JSValue>,
    pub(crate) disconnected_callback: Option<JSValue>,
    pub(crate) attribute_changed_callback: Option<JSValue>,
    pub(crate) observed_attributes: Vec<String>,
    /// Resolve functions for pending `whenDefined()` promises.
    pub(crate) when_defined_resolvers: Vec<JSValue>,
}

/// A single `addEventListener` registration on `document`/`window`/`EventTarget`.
///
/// `once` marks listeners that must be removed after their first invocation.
#[derive(Clone)]
pub(crate) struct DocumentEventListener {
    pub(crate) listener: JSValue,
    pub(crate) once: bool,
}

/// localStorage / sessionStorage / document.cookie state.
#[derive(Default)]
pub(crate) struct StorageHost {
    pub(crate) local: HashMap<String, String>,
    pub(crate) session: HashMap<String, String>,
    pub(crate) cookies: HashMap<String, String>,
}

/// Pending DevTools inspection exchanges.
#[derive(Default)]
pub(crate) struct DevToolsHost {
    pub(crate) requests: Vec<JsDevToolsRequest>,
    pub(crate) capabilities: HashMap<u64, devtools::JsDevToolsCapability>,
    pub(crate) constructing_capability: Option<devtools::JsDevToolsCapability>,
    pub(crate) next_id: u64,
}

/// Pending fetch / iframe / dynamic resource requests and their capabilities.
#[derive(Default)]
pub(crate) struct FetchHost {
    pub(crate) requests: Vec<JsFetchRequest>,
    pub(crate) iframe_requests: Vec<JsIframeFetchRequest>,
    pub(crate) navigation_requests: Vec<JsNavigation>,
    pub(crate) pending_iframe_fetches: std::collections::HashSet<u64>,
    pub(crate) dynamic_script_requests: Vec<JsDynamicScriptRequest>,
    pub(crate) queued_dynamic_scripts: HashSet<u64>,
    pub(crate) dynamic_style_requests: Vec<JsDynamicStyleRequest>,
    pub(crate) queued_dynamic_styles: HashSet<u64>,
    pub(crate) dynamic_image_requests: Vec<JsDynamicImageRequest>,
    pub(crate) worker_requests: Vec<JsWorkerRequest>,
    pub(crate) queued_dynamic_images: HashMap<u64, String>,
    pub(crate) finished_image_sources: HashSet<String>,
    pub(crate) capabilities: HashMap<u64, JsFetchCapability>,
    pub(crate) urls: HashMap<u64, String>,
    pub(crate) signals: HashMap<u64, Rc<RefCell<JSObject>>>,
    pub(crate) xhr_requests: HashMap<u64, Rc<RefCell<JSObject>>>,
    pub(crate) next_id: u64,
}

/// Timer queue and its id counter.
#[derive(Default)]
pub(crate) struct TimerHost {
    pub(crate) entries: Vec<JsTimer>,
    pub(crate) next_id: u64,
}

/// State shared between the JS natives and the browser side.
///
/// The JS-facing `u64` counter (`__orinium_dom_id`) maps to a live DOM node so
/// element handles survive relayouts: `Rc` handles on the DOM nodes are stable,
/// while snapshot ids are not.
pub struct JsHost {
    pub(crate) storage: StorageHost,
    pub(crate) devtools: DevToolsHost,
    pub(crate) fetch: FetchHost,
    /// Media element state keyed by JS-facing DOM id.
    pub(crate) media_elements: HashMap<u64, MediaElementState>,
    /// Playback commands queued by scripts since the last drain.
    pub(crate) media_commands: Vec<JsMediaCommand>,
    /// Live `MessagePort` wrappers owned by this runtime, keyed by endpoint id.
    pub(crate) ports: web_apis::message_channel::PortTable,
    pub(crate) timers: TimerHost,
    pub(crate) dom: Rc<DomTree>,
    pub(crate) refs: HashMap<
        u64,
        std::rc::Weak<std::cell::RefCell<crate::engine::tree::TreeNode<HtmlNodeType>>>,
    >,
    /// Reverse index from a node's address to its DOM id.
    ///
    /// Looking a node up in `refs` alone is linear in the number of registered
    /// nodes, and every `expose_node` and custom element upgrade does such a
    /// lookup; on a component-heavy page that is quadratic. `refs` holds weak
    /// handles, so an address can be reused after a node is dropped: lookups
    /// re-check that the entry still points at the same node and otherwise
    /// report "not registered".
    pub(crate) node_ids: HashMap<usize, u64>,
    /// Element JS objects per DOM id, kept alive so `onclick` handlers
    /// registered on them survive and can be invoked on user clicks.
    pub(crate) objects: HashMap<u64, Rc<RefCell<JSObject>>>,
    /// Stable `CSSStyleDeclaration` wrappers for exposed elements.
    pub(crate) styles: HashMap<u64, Rc<RefCell<JSObject>>>,
    /// Stable 2D rendering contexts for canvas elements.
    pub(crate) canvas_contexts: HashMap<u64, Rc<RefCell<JSObject>>>,
    /// Explicit namespaces assigned through `document.createElementNS`.
    pub(crate) namespaces: HashMap<u64, String>,
    pub(crate) element_prototype: Rc<RefCell<JSObject>>,
    pub(crate) element_constructor: Rc<RefCell<JSObject>>,
    pub(crate) node_prototype: Option<Rc<RefCell<JSObject>>>,
    pub(crate) fragment_prototype: Option<Rc<RefCell<JSObject>>>,
    pub(crate) text_prototype: Option<Rc<RefCell<JSObject>>>,
    pub(crate) comment_prototype: Option<Rc<RefCell<JSObject>>>,
    /// `ShadowRoot` interface prototype assigned to exposed shadow-root
    /// wrappers so `instanceof ShadowRoot` holds.
    pub(crate) shadow_root_prototype: Option<Rc<RefCell<JSObject>>>,
    /// `HTMLSlotElement` interface prototype assigned to exposed `<slot>`
    /// wrappers so `instanceof HTMLSlotElement` holds.
    pub(crate) slot_prototype: Option<Rc<RefCell<JSObject>>>,
    pub(crate) document: Option<Rc<RefCell<JSObject>>>,
    pub(crate) document_implementation: Option<Rc<RefCell<JSObject>>>,
    /// Independent document instances for `<iframe>` elements, keyed by the
    /// iframe element's DOM id. Each iframe gets its own DOM tree.
    pub(crate) iframe_documents: HashMap<u64, Rc<RefCell<IframeDocument>>>,
    /// DOM ids of iframes whose content failed to load; a failed load is not
    /// retried automatically (only a new `src` re-queues it).
    pub(crate) failed_iframe_fetches: HashSet<u64>,
    pub(crate) document_event_listeners: HashMap<String, Vec<DocumentEventListener>>,
    pub(crate) media_query_lists: Vec<Rc<RefCell<JSObject>>>,
    /// Stable `Selection` singleton returned by `document.getSelection()`.
    pub(crate) document_selection: Option<Rc<RefCell<JSObject>>>,
    /// Element event listeners keyed by dom id and event type. Each entry is a
    /// `(callback, capture)` pair; the capture phase flag distinguishes
    /// capturing listeners from bubbling ones.
    pub(crate) element_event_listeners: HashMap<u64, HashMap<String, Vec<(JSValue, bool)>>>,
    /// Inline event-handler content attributes mapped onto the Window per the
    /// HTML spec (e.g. `<body onload="...">` registers a `load` event handler
    /// on the Window). Keyed by event type; populated once when the DOM is
    /// bound to the runtime so dispatching never re-scans the tree.
    pub(crate) window_inline_event_handlers: HashMap<String, String>,
    pub(crate) active_element: Option<u64>,
    /// DOM id of the element that last entered fullscreen via
    /// `requestFullscreen()`, or `None` when the page is not fullscreen.
    pub(crate) fullscreen_element: Option<u64>,
    /// Keeps JS-created or removed nodes alive while their wrappers exist.
    pub(crate) detached_nodes: HashMap<u64, NodeRef<HtmlNodeType>>,
    /// Detached document objects created via
    /// `document.implementation.createHTMLDocument`, kept alive for scripts.
    pub(crate) detached_documents: Vec<Rc<RefCell<JSObject>>>,
    /// DOM id of the main document node, so that `ownerDocument` and the
    /// `this`-relative document accessors can recognise the top-level document.
    pub(crate) main_document_dom_id: Option<u64>,
    /// Top-level navigation URLs requested by scripts (e.g. `form.submit()`),
    /// drained after each task and dispatched by the browser chrome.
    /// DOM ids of iframes whose content is already queued for loading, to avoid
    /// re-queuing a fetch on every `contentDocument` access.
    dynamic_imports: Vec<modules::DynamicImport>,
    active_script_url: Option<String>,
    reporting_error: bool,
    /// `AbortSignal` objects registered by in-flight fetches, keyed by request
    /// id. Held here rather than on [`JsFetchRequest`] so the signal — an
    /// `Rc<RefCell<JSObject>>` that can never leave the JS thread — never
    /// crosses to the browser side. Entries are removed when the request
    /// settles or aborts.
    pub(crate) console_results: Vec<(u64, String)>,
    /// Errors waiting for the browser layer to turn into `onerror` /
    /// `unhandledrejection` events.
    pub(crate) reported_errors: Vec<JsErrorReport>,
    /// Dynamic `import()` calls waiting for their module graph.
    pub(crate) pending_module_imports: Vec<module::ModuleImportRequest>,
    /// Host-created promises (module imports, fetches) kept for diagnostics so
    /// the harness can name a promise that never settles.
    pub(crate) tracked_promises: Vec<(String, JSValue)>,
    /// `<link>` elements whose resource fetch has already been handed to the
    /// host, keyed by DOM id.
    pub(crate) link_loads_started: HashSet<u64>,
    /// Finished link loads waiting for their `load`/`error` event task.
    pub(crate) link_events: Vec<(u64, bool)>,
    /// Registered custom element definitions keyed by lowercase tag name.
    pub(crate) custom_elements: HashMap<String, CustomElementDefinition>,
    /// Active upgrades by constructor. The HTMLElement constructor takes the
    /// existing node once, even when a base class uses Reflect.construct.
    pub(crate) element_construction_stack: Vec<(JSValue, Option<JSValue>)>,
    /// Shadow root associations: host_dom_id -> shadow_root_dom_id.
    pub(crate) shadow_roots: HashMap<u64, u64>,
    // TODO: Persist localStorage per origin and sessionStorage per top-level browsing context.
    // TODO: Move cookies into a shared origin/path-aware jar with expiry and security attributes.
    /// DOM id of the script currently being evaluated, exposed as
    /// `document.currentScript`.
    pub(crate) current_script_dom_id: Option<u64>,
    /// Each Document and ShadowRoot exposes its own live list.
    pub(crate) adopted_style_sheets: HashMap<u64, JSValue>,
    /// Stable `document.fonts` (`FontFaceSet`) singleton.
    pub(crate) document_fonts: Option<Rc<RefCell<JSObject>>>,
    pub(crate) document_url: DocumentUrl,
    /// Value exposed by `history.state`; updated by `pushState`/`replaceState`.
    pub(crate) history_state: JSValue,
    /// Effective capabilities of the top-level document, inherited by any child
    /// frame. Defaults to no capabilities until the browser sets them.
    pub(crate) permissions: Permissions,
    pub(crate) viewport: (f64, f64),
    /// Committed layout measurements keyed by the address of a live DOM node.
    pub(crate) layout_metrics: HashMap<usize, JsLayoutMetrics>,
    /// Committed layout measurements keyed by stable JS-facing DOM id.
    pub(crate) layout_metrics_by_dom_id: HashMap<u64, JsLayoutMetrics>,
    /// Active `IntersectionObserver` registrations, re-evaluated whenever
    /// layout metrics or the viewport change.
    pub(crate) intersection_observations: Vec<web_apis::observers::IntersectionObservation>,
    /// Serialized computed CSS values (`name: value`) keyed by stable
    /// JS-facing DOM id, rebuilt after each committed layout so
    /// `getComputedStyle` reflects the resolved cascade instead of only the
    /// inline `style` attribute.
    pub(crate) computed_styles: HashMap<u64, Vec<(String, String)>>,
    /// Stable read-only `CSSStyleDeclaration` wrappers backing
    /// `getComputedStyle` results, keyed by DOM id.
    pub(crate) computed_style_declarations: HashMap<u64, Rc<RefCell<JSObject>>>,
    /// On-demand cascade resolution used when no committed layout snapshot is
    /// available (headless callers, and reads before the first layout).
    pub(crate) computed_style_resolver: computed_style::Resolver,
    pub(crate) time_origin: Instant,
    pub(crate) user_timing: Vec<web_apis::performance::Entry>,
    pub(crate) dom_content_loaded_fired: bool,
    pub(crate) window_load_fired: bool,
    pub(crate) next_id: u64,
    pub(crate) needs_redraw: Rc<Cell<bool>>,
    /// Bounded JavaScript execution trace shown by the DevTools pane.
    pub(crate) trace: trace::JsTraceSession,
}

impl JsHost {
    /// Registers `node` under `dom_id`, keeping the reverse index in sync.
    pub(crate) fn register_ref(&mut self, dom_id: u64, node: &NodeRef<HtmlNodeType>) {
        self.refs.insert(dom_id, Rc::downgrade(node));
        self.node_ids.insert(Rc::as_ptr(node) as usize, dom_id);
    }

    /// Rebuilds the reverse index from `refs` (after `refs` was replaced).
    pub(crate) fn rebuild_node_ids(&mut self) {
        self.node_ids.clear();
        for (&dom_id, weak) in &self.refs {
            if let Some(node) = weak.upgrade() {
                self.node_ids.insert(Rc::as_ptr(&node) as usize, dom_id);
            }
        }
    }

    /// Finds the JS-facing DOM id registered for a live DOM node, if any.
    pub(crate) fn dom_id_for_node(&self, node: &NodeRef<HtmlNodeType>) -> Option<u64> {
        let pointer = Rc::as_ptr(node) as usize;
        let dom_id = *self.node_ids.get(&pointer)?;
        // A recycled address must not resolve to the old node's id.
        match self.refs.get(&dom_id).and_then(std::rc::Weak::upgrade) {
            Some(live) if Rc::as_ptr(&live) as usize == pointer => Some(dom_id),
            _ => None,
        }
    }
}

/// A JS engine instance with DOM bindings installed.
pub struct JsRuntime {
    engine: pixi_byte::JSEngine,
    modules: modules::ModuleLoader,
    needs_redraw: Rc<Cell<bool>>,
    /// Module records, fetch configuration and import map.
    module_map: ModuleMap,
    /// Evaluated module namespaces keyed by resolved URL.
    module_namespaces: HashMap<String, JSValue>,
    /// Stylesheet sources fetched through `<link rel=stylesheet>`, keyed by URL.
    loaded_stylesheets: HashMap<String, String>,
}

/// One `<link>` resource the host still has to fetch.
pub struct JsLinkLoad {
    pub dom_id: u64,
    pub url: String,
    pub rel: String,
}

impl JsRuntime {
    /// Creates a runtime sharing the given DOM tree with the browser side.
    pub fn new(dom: Rc<DomTree>) -> Self {
        let needs_redraw = Rc::new(Cell::new(false));
        let (element_prototype, element_constructor) =
            web_apis::dom::element::make_element_interface();
        let mut host = JsHost {
            storage: StorageHost::default(),
            devtools: DevToolsHost::default(),
            fetch: FetchHost::default(),
            media_elements: HashMap::new(),
            media_commands: Vec::new(),
            ports: Default::default(),
            timers: TimerHost::default(),
            dom,
            refs: HashMap::new(),
            node_ids: HashMap::new(),
            objects: HashMap::new(),
            styles: HashMap::new(),
            canvas_contexts: HashMap::new(),
            namespaces: HashMap::new(),
            element_prototype,
            element_constructor,
            node_prototype: None,
            fragment_prototype: None,
            text_prototype: None,
            comment_prototype: None,
            shadow_root_prototype: None,
            slot_prototype: None,
            document: None,
            document_implementation: None,
            iframe_documents: HashMap::new(),
            failed_iframe_fetches: HashSet::new(),
            document_event_listeners: HashMap::new(),
            media_query_lists: Vec::new(),
            document_selection: None,
            element_event_listeners: HashMap::new(),
            window_inline_event_handlers: HashMap::new(),
            active_element: None,
            fullscreen_element: None,
            detached_nodes: HashMap::new(),
            dynamic_imports: Vec::new(),
            active_script_url: None,
            reporting_error: false,
            console_results: Vec::new(),
            reported_errors: Vec::new(),
            pending_module_imports: Vec::new(),
            tracked_promises: Vec::new(),
            link_loads_started: HashSet::new(),
            link_events: Vec::new(),
            custom_elements: HashMap::new(),
            element_construction_stack: Vec::new(),
            shadow_roots: HashMap::new(),
            current_script_dom_id: None,
            adopted_style_sheets: HashMap::new(),
            document_fonts: None,
            document_url: DocumentUrl::default(),
            history_state: JSValue::null(),
            permissions: Permissions::none(),
            viewport: (800.0, 600.0),
            layout_metrics: HashMap::new(),
            layout_metrics_by_dom_id: HashMap::new(),
            intersection_observations: Vec::new(),
            computed_styles: HashMap::new(),
            computed_style_declarations: HashMap::new(),
            computed_style_resolver: computed_style::Resolver::new(),
            time_origin: Instant::now(),
            user_timing: Vec::new(),
            dom_content_loaded_fired: false,
            window_load_fired: false,
            next_id: 0,
            needs_redraw: Rc::clone(&needs_redraw),
            detached_documents: Vec::new(),
            main_document_dom_id: None,
            trace: trace::JsTraceSession::new(),
        };
        Self::register_window_event_handlers(&mut host);

        let host = Rc::new(RefCell::new(host));

        let mut engine = pixi_byte::JSEngine::new();
        engine.set_host(host);

        web_apis::console::install_console(&mut engine);
        trace::install_caught_exception_hook(&mut engine);
        web_apis::dom::document::install_document(&mut engine);

        web_apis::observers::install_mutation_observer(&mut engine);
        web_apis::observers::install_resize_observer(&mut engine);
        web_apis::observers::install_intersection_observer(&mut engine);
        web_apis::audio::install_audio(&mut engine);
        web_apis::timers::install_timers(&mut engine);
        web_apis::performance::install_performance(&mut engine);
        web_apis::message_channel::install_message_channel(&mut engine);
        web_apis::worker_api::install_worker_api(&mut engine);
        runtime::microtasks::install_microtasks(&mut engine);
        web_apis::network::install_headers(&mut engine);
        web_apis::network::install_request(&mut engine);
        web_apis::network::install_fetch(&mut engine);
        web_apis::network::install_xml_http_request(&mut engine);
        web_apis::network::install_response(&mut engine);
        web_apis::abort::install_abort_apis(&mut engine);
        web_apis::file::install_blob_apis(&mut engine);
        devtools::install(&mut engine);
        web_apis::url::install_url_apis(&mut engine);
        web_apis::encoding::install_encoding_apis(&mut engine);
        web_apis::browser_env::install_browser_environment(&mut engine);
        web_apis::browser_env::install_global_aliases(&mut engine);
        web_apis::misc::install_misc_apis(&mut engine);
        web_apis::dom::custom_elements::install_custom_elements(&mut engine);
        web_apis::css::install_css(&mut engine);
        module::install_dynamic_import(&mut engine);

        // `structuredClone` uses the sendable `SerializedValue` snapshot that
        // `postMessage` will also use. Unsupported values throw DataCloneError.
        web_apis::structured_clone::install_structured_clone(&mut engine);
        engine
            .eval(include_str!("web_apis/performance_observer.js"))
            .expect("built-in PerformanceObserver must initialize");
        engine
            .eval(include_str!("web_apis/readable_stream.js"))
            .expect("built-in ReadableStream must initialize");

        Self {
            engine,
            modules: modules::ModuleLoader::default(),
            needs_redraw,
            module_map: ModuleMap::new(),
            module_namespaces: HashMap::new(),
            loaded_stylesheets: HashMap::new(),
        }
    }

    /// Updates the CSS-pixel viewport exposed through the Window API.
    pub fn set_viewport(&mut self, width: f32, height: f32) {
        let width = width.max(0.0) as f64;
        let height = height.max(0.0) as f64;
        let mut global = self.engine.global_mut().borrow_mut();
        global.set("innerWidth".to_string(), JSValue::from_number(width));
        global.set("innerHeight".to_string(), JSValue::from_number(height));
        global.set("outerWidth".to_string(), JSValue::from_number(width));
        global.set("outerHeight".to_string(), JSValue::from_number(height));
        drop(global);
        with_host_mut(self.engine.vm(), |host| host.viewport = (width, height));
        // Notify MediaQueryList objects whose `matches` changed.
        let lists: Vec<Rc<RefCell<JSObject>>> =
            with_host(self.engine.vm(), |host| host.media_query_lists.clone()).unwrap_or_default();
        for list in lists {
            let media = list.borrow().get("media").to_string();
            let old_matches = list.borrow().get("matches").to_boolean();
            let new_matches = crate::engine::js::web_apis::browser_env::evaluate_match_media(
                &media,
                self.engine.vm(),
            );
            if new_matches != old_matches {
                list.borrow_mut()
                    .set("matches".to_string(), JSValue::from_bool(new_matches));
                let lv = list.borrow().get("_listeners");
                let listeners: Vec<JSValue> = if let Some(o) = lv.as_object() {
                    let o = o.borrow();
                    let len = o.get("length").to_number() as usize;
                    (0..len).map(|i| o.get_index(i)).collect()
                } else {
                    Vec::new()
                };
                let onchange = list.borrow().get("onchange");
                let mut event_obj = JSObject::new();
                event_obj.set(
                    "type".to_string(),
                    JSValue::from_string("change".to_string()),
                );
                event_obj.set("media".to_string(), JSValue::from_string(media));
                event_obj.set("matches".to_string(), JSValue::from_bool(new_matches));
                let event_rc = Rc::new(RefCell::new(event_obj));
                for cb in listeners {
                    if crate::engine::js::common::is_callable(&cb) {
                        let _ = self.engine.vm_mut().call(
                            cb,
                            JSValue::from_object(Rc::clone(&list)),
                            vec![JSValue::from_object(Rc::clone(&event_rc))],
                        );
                    }
                }
                if crate::engine::js::common::is_callable(&onchange) {
                    let _ = self.engine.vm_mut().call(
                        onchange,
                        JSValue::from_object(Rc::clone(&list)),
                        vec![JSValue::from_object(Rc::clone(&event_rc))],
                    );
                }
            }
        }
    }

    /// Replaces geometry exposed by DOM measurement APIs with the latest
    /// committed layout result.
    #[cfg(test)]
    pub(crate) fn set_layout_metrics(&mut self, metrics: HashMap<usize, JsLayoutMetrics>) {
        with_host_mut(self.engine.vm(), |host| host.layout_metrics = metrics);
    }

    /// Replaces geometry using stable DOM ids supplied by the browser UI
    /// thread, whose live node addresses differ from this runtime's mirror.
    pub(crate) fn set_layout_metrics_by_dom_id(&mut self, metrics: HashMap<u64, JsLayoutMetrics>) {
        with_host_mut(self.engine.vm(), |host| {
            host.layout_metrics_by_dom_id = metrics
        });
    }

    /// Post-layout observer stage: re-evaluates `IntersectionObserver`
    /// registrations against the geometry that was just applied.
    ///
    /// Callbacks are queued as jobs and run when the runtime settles after the
    /// task, so observer DOM changes are visible before later tasks (such as
    /// `Scroll`) run. The browser UI reaches this only through the geometry
    /// publish and viewport tasks, which keeps the post-layout order in one
    /// place.
    pub(crate) fn evaluate_post_layout_observers(&mut self) {
        web_apis::observers::evaluate_intersection_observers(self.engine.vm_mut());
    }

    /// Replaces the serialized computed CSS values using stable DOM ids.
    pub(crate) fn set_computed_styles_by_dom_id(
        &mut self,
        computed_styles: HashMap<u64, Vec<(String, String)>>,
    ) {
        with_host_mut(self.engine.vm(), |host| {
            // A committed snapshot is authoritative from here on, so any
            // on-demand values resolved before it are superseded.
            host.computed_style_resolver.invalidate();
            host.computed_styles = computed_styles
        });
    }

    /// Updates the language preferences exposed through `navigator`.
    pub fn set_language(&mut self, language: &str) {
        let language = language.trim();
        if language.is_empty() {
            return;
        }
        let mut languages = vec![JSValue::from_string(language.to_string())];
        if let Some(base) = language.split('-').next()
            && !base.eq_ignore_ascii_case(language)
        {
            languages.push(JSValue::from_string(base.to_string()));
        }
        if !language.eq_ignore_ascii_case("en-US") {
            languages.push(JSValue::from_string("en-US".to_string()));
        }

        let global = self.engine.global_mut().borrow_mut();
        let Some(navigator) = global.get("navigator").as_object() else {
            return;
        };
        drop(global);
        let mut navigator = navigator.borrow_mut();
        navigator.define_property(
            "language".to_string(),
            host_read_only_property(JSValue::from_string(language.to_string())),
        );
        navigator.define_property(
            "languages".to_string(),
            host_read_only_property(self.engine.vm().array_from_values(languages)),
        );
    }

    /// Starts a traced operation, or returns `None` when tracing is paused.
    fn begin_trace(
        &self,
        kind: JsTraceKind,
        label: String,
        detail: String,
        source: Option<String>,
    ) -> Option<trace::JsTraceSpan> {
        if !trace::is_enabled(self.engine.vm()) {
            return None;
        }
        let active_id = trace::begin_active(
            self.engine.vm(),
            kind,
            label.clone(),
            detail.clone(),
            source.clone(),
        );
        Some(trace::JsTraceSpan {
            active_id,
            started: Instant::now(),
            kind,
            label,
            detail,
            source,
        })
    }

    /// Finishes a traced operation and records it in the DevTools stream.
    fn end_trace(
        &mut self,
        span: Option<trace::JsTraceSpan>,
        error: Option<String>,
        stack: Vec<String>,
    ) {
        let Some(span) = span else {
            return;
        };
        trace::end_active(self.engine.vm(), span.active_id);
        let duration_us = span.started.elapsed().as_micros() as u64;
        let variables = if error.is_some() {
            self.engine.last_error_variables().to_vec()
        } else {
            Vec::new()
        };
        let program_counter = error.as_ref().and_then(|_| self.engine.last_error_pc());
        trace::record(
            self.engine.vm(),
            span.kind,
            span.label,
            span.detail,
            duration_us,
            error,
            stack,
            span.source,
            variables,
            program_counter,
        );
    }

    /// Returns the error's JavaScript stack, or an empty stack on success.
    fn trace_error_stack(&self, error: &Option<String>) -> Vec<String> {
        if error.is_some() {
            self.engine.last_error_stack().to_vec()
        } else {
            Vec::new()
        }
    }

    /// Drains traced events for transport to the browser thread.
    pub(crate) fn take_trace_batch(&mut self) -> JsTraceBatch {
        trace::take_batch(self.engine.vm())
    }

    /// Enables or disables JavaScript execution tracing.
    pub(crate) fn set_js_tracing(&mut self, enabled: bool) {
        trace::set_enabled(self.engine.vm(), enabled);
    }

    /// Clears the buffered JavaScript execution trace.
    pub(crate) fn clear_js_trace(&mut self) {
        trace::clear(self.engine.vm());
    }

    /// Evaluates a DevTools console expression and queues its printable result.
    pub(crate) fn evaluate_console(&mut self, id: u64, source: &str) {
        let result = match self.engine.eval(source) {
            Ok(value) => trace::format_console_value(&value),
            Err(error) => format!("Uncaught {error}"),
        };
        with_host_mut(self.engine.vm(), |host| {
            host.console_results.push((id, result))
        });
    }

    /// Drains completed DevTools console evaluations.
    pub(crate) fn take_console_results(&mut self) -> Vec<(u64, String)> {
        with_host_mut(self.engine.vm(), |host| {
            std::mem::take(&mut host.console_results)
        })
        .unwrap_or_default()
    }

    /// Evaluates a script, logging JS errors instead of crashing the page.
    pub fn run_script(&mut self, source: &str, label: Option<&str>) {
        self.run_element_script(source, label, None);
    }

    fn run_element_script(&mut self, source: &str, label: Option<&str>, node_id: Option<u64>) {
        let display_label = label.unwrap_or("script").to_string();
        let span = self.begin_trace(
            JsTraceKind::Script,
            display_label,
            trace::source_summary(source),
            Some(trace::source_preview(source)),
        );
        // `import.meta.url` follows the script being evaluated: bundled module
        // code resolves its assets against it (`new URL(asset, import.meta.url)`).
        // Inline scripts and probes fall back to the document URL.
        let import_meta_url = label
            .filter(|label| label.starts_with("http://") || label.starts_with("https://"))
            .map(str::to_string)
            .or_else(|| with_host(self.engine.vm(), |host| host.document_url.to_string()));
        if let Some(url) = &import_meta_url {
            self.engine.vm_mut().set_import_meta_url(url);
        }
        with_host_mut(self.engine.vm(), |host| {
            host.active_script_url = import_meta_url;
            host.current_script_dom_id = node_id;
        });
        let result = self.engine.eval(source);
        // Promise reactions and other queued callbacks run outside the script.
        with_host_mut(self.engine.vm(), |host| {
            host.active_script_url = None;
            host.current_script_dom_id = None;
        });
        let error = result.as_ref().err().map(ToString::to_string);
        match result {
            Ok(_) => {}
            Err(err) => {
                if let JSError::Thrown(value) = &err
                    && let Some(object) = value.as_object()
                {
                    let object = object.borrow();
                    let details = object
                        .keys()
                        .into_iter()
                        .map(|key| format!("{key}={}", object.get(&key).to_console_string()))
                        .collect::<Vec<_>>()
                        .join(", ");
                    log::info!("JS error: uncaught object ({details})");
                }
                log::info!(
                    "JS error: {} (label {:?}, source {:?}, pc={:?}, fn={:?}, stack={:?})",
                    err,
                    label,
                    source.chars().take(60).collect::<String>(),
                    self.engine.last_error_pc(),
                    self.engine.last_error_fn(),
                    self.engine
                        .last_error_stack()
                        .iter()
                        .take(10)
                        .collect::<Vec<_>>(),
                );
            }
        }
        let stack = self.trace_error_stack(&error);
        if let Some(error) = &error {
            self.report_error(error.clone());
        }
        self.end_trace(span, error, stack);
        self.settle();
    }

    /// Evaluates a script, returning the first JS error (parse or compile
    /// failure, or an uncaught thrown value). Diagnostic harnesses use this to
    /// distinguish "script ran clean" from "never parsed"; runtime exceptions
    /// that the page itself catches still surface as `Ok`.
    pub fn try_run_script(&mut self, source: &str, label: Option<&str>) -> Result<(), String> {
        let display_label = label.unwrap_or("script").to_string();
        let span = self.begin_trace(
            JsTraceKind::Script,
            display_label,
            trace::source_summary(source),
            Some(trace::source_preview(source)),
        );
        let result = self.engine.eval(source);
        let error = result.as_ref().err().map(ToString::to_string);
        let stack = self.trace_error_stack(&error);
        self.end_trace(span, error, stack);
        self.settle();
        match result {
            Ok(_) => Ok(()),
            Err(err) => Err(err.to_string()),
        }
    }

    /// Evaluates an expression and returns its value, or `undefined` on error.
    pub fn eval_value(&mut self, source: &str) -> JSValue {
        let result = self.engine.eval(source);
        self.settle();
        match result {
            Ok(value) => value,
            Err(err) => {
                log::info!("JS error evaluating {source:?}: {err}");
                JSValue::undefined()
            }
        }
    }

    /// Diagnostic: sizes of the host-side maps that hold JS values.
    #[doc(hidden)]
    pub fn host_stats(&self) -> String {
        with_host(self.engine.vm(), |host| {
            let doc_listeners: usize = host
                .document_event_listeners
                .values()
                .map(std::vec::Vec::len)
                .sum();
            let elem_listeners: usize = host
                .element_event_listeners
                .values()
                .flat_map(|by_type| by_type.values().map(std::vec::Vec::len))
                .sum();
            format!(
                "timers={} doc_listeners={} elem_listener_types={} elem_listeners={} \
                 objects={} styles={} canvas={} namespaces={} detached_nodes={} \
                 detached_docs={} fetch_signals={} xhr={} fetch_requests={} iframes={} \
                 layout_metrics={} computed_styles={} computed_decls={} custom_elements={}",
                host.timers.entries.len(),
                doc_listeners,
                host.element_event_listeners.len(),
                elem_listeners,
                host.objects.len(),
                host.styles.len(),
                host.canvas_contexts.len(),
                host.namespaces.len(),
                host.detached_nodes.len(),
                host.detached_documents.len(),
                host.fetch.signals.len(),
                host.fetch.xhr_requests.len(),
                host.fetch.requests.len(),
                host.iframe_documents.len(),
                host.layout_metrics.len() + host.layout_metrics_by_dom_id.len(),
                host.computed_styles.len(),
                host.computed_style_declarations.len(),
                host.custom_elements.len(),
            )
        })
        .unwrap_or_default()
    }

    /// Sets the element exposed as `document.currentScript` while a classic
    /// script runs. Module scripts pass `None`.
    pub fn set_current_script(&mut self, node: Option<&NodeRef<HtmlNodeType>>) {
        let dom_id = node.and_then(|node| {
            with_host_mut(self.engine.vm(), |host| {
                if let Some(dom_id) = host.dom_id_for_node(node) {
                    return dom_id;
                }
                host.next_id += 1;
                let dom_id = host.next_id;
                host.register_ref(dom_id, node);
                dom_id
            })
        });
        with_host_mut(self.engine.vm(), |host| {
            host.current_script_dom_id = dom_id;
        });
    }

    /// Records a JavaScript error for the browser layer's error events.
    ///
    /// Every error path funnels through here: script/module evaluation,
    /// promise reactions, timer callbacks and event handlers.
    pub fn report_error(&mut self, message: impl Into<String>) {
        self.report_error_kind(message, false);
    }

    /// Records an unhandled promise rejection for the browser layer.
    pub fn report_unhandled_rejection(&mut self, message: impl Into<String>) {
        self.report_error_kind(message, true);
    }

    fn report_error_kind(&mut self, message: impl Into<String>, unhandled_rejection: bool) {
        let message = message.into();
        let source = with_host(self.engine.vm(), |host| {
            host.document_url.as_str().to_string()
        });
        log::info!("JS error: {message}");
        let _ = with_host_mut(self.engine.vm(), |host| {
            host.reported_errors.push(JsErrorReport {
                message,
                source,
                unhandled_rejection,
            });
        });
    }

    /// Drains errors waiting to become `onerror` / `unhandledrejection` events.
    pub fn take_reported_errors(&mut self) -> Vec<JsErrorReport> {
        with_host_mut(self.engine.vm(), |host| {
            std::mem::take(&mut host.reported_errors)
        })
        .unwrap_or_default()
    }

    /// Installs the module fetcher used for dependency graphs.
    pub fn set_module_fetcher(&mut self, fetcher: Box<dyn ModuleFetcher>) {
        self.module_map.set_fetcher(fetcher);
    }

    /// Installs the import map used to resolve bare specifiers.
    pub fn set_import_map(&mut self, import_map: ImportMap) {
        self.module_map.set_import_map(import_map);
    }

    /// Registers a module script whose source the caller already fetched, and
    /// loads its dependencies through the configured fetcher.
    pub fn import_module(&mut self, url: &str, source: &str) -> Result<(), String> {
        self.module_map.load_root(url, source)
    }

    /// Fetches a module and its dependency graph.
    pub fn load_module(&mut self, url: &str) -> Result<(), String> {
        self.module_map.ensure_loaded(url)
    }

    /// Evaluates `url` and every dependency in post-order.
    pub fn module_evaluate(&mut self, url: &str) -> Result<(), String> {
        for module in self.module_map.evaluation_order(url) {
            match self.module_map.record(&module).map(|record| record.state) {
                Some(module::ModuleState::Evaluated) => continue,
                Some(module::ModuleState::Failed) => {
                    return Err(format!("module failed: {module}"));
                }
                _ => {}
            }
            self.evaluate_one_module(&module)?;
        }
        Ok(())
    }

    fn evaluate_one_module(&mut self, url: &str) -> Result<(), String> {
        let Some(record) = self.module_map.record(url).cloned() else {
            return Err(format!("module not loaded: {url}"));
        };

        let imports = Rc::new(RefCell::new(JSObject::new()));
        for (specifier, resolved) in &record.imports {
            let namespace = self
                .module_namespaces
                .get(resolved)
                .cloned()
                .unwrap_or_else(JSValue::undefined);
            imports.borrow_mut().set(specifier.clone(), namespace);
        }
        let exports = Rc::new(RefCell::new(JSObject::new()));
        {
            let mut global = self.engine.global_mut().borrow_mut();
            global.set(
                "__pixi_module_imports__".to_string(),
                JSValue::from_object(Rc::clone(&imports)),
            );
            global.set(
                "__pixi_module_exports__".to_string(),
                JSValue::from_object(Rc::clone(&exports)),
            );
        }
        let result = self.engine.eval_module_at(&record.source, Some(url));
        if let Err(error) = result {
            let message = format!("module {url}: {error}");
            self.module_map.set_state(url, module::ModuleState::Failed);
            self.report_error(message.clone());
            return Err(message);
        }

        // `export * from` copies every enumerable export except `default`.
        for (_, resolved) in &record.export_all {
            let Some(namespace) = self.module_namespaces.get(resolved).cloned() else {
                continue;
            };
            let Some(object) = namespace.as_object() else {
                continue;
            };
            let keys = object.borrow().keys();
            for key in keys {
                if key == "default" {
                    continue;
                }
                let value = object.borrow().get(&key);
                exports.borrow_mut().set(key, value);
            }
        }

        if log::log_enabled!(log::Level::Debug) {
            let keys = exports.borrow().keys();
            log::debug!("module evaluated: {url} exports={keys:?}");
        }
        self.module_namespaces
            .insert(url.to_string(), JSValue::from_object(exports));
        self.module_map
            .set_state(url, module::ModuleState::Evaluated);
        self.perform_microtask_checkpoint();
        Ok(())
    }

    /// Runs one module script to completion, including dynamic imports that
    /// its evaluation queues.
    pub fn run_module_script(&mut self, url: &str, source: &str) -> Result<(), String> {
        self.import_module(url, source)?;
        self.module_evaluate(url)?;
        self.settle();
        Ok(())
    }

    fn take_module_import(&mut self) -> Option<module::ModuleImportRequest> {
        with_host_mut(self.engine.vm(), |host| {
            if host.pending_module_imports.is_empty() {
                None
            } else {
                Some(host.pending_module_imports.remove(0))
            }
        })
        .flatten()
    }

    fn has_pending_module_imports(&self) -> bool {
        with_host(self.engine.vm(), |host| {
            !host.pending_module_imports.is_empty()
        })
        .unwrap_or(false)
    }

    /// Resolves, fetches and evaluates queued dynamic imports, settling each
    /// promise after its module graph has run.
    pub fn pump_dynamic_imports(&mut self) {
        for _ in 0..64 {
            let Some(request) = self.take_module_import() else {
                break;
            };
            log::debug!(
                "dynamic import {:?} from {} (import.meta {})",
                request.specifier,
                request.base,
                self.engine
                    .vm()
                    .global_object
                    .borrow()
                    .get(pixi_byte::vm::VM::IMPORT_META_GLOBAL)
                    .as_object()
                    .and_then(|meta| meta.borrow().get("url").as_string().map(str::to_string))
                    .unwrap_or_default()
            );
            let outcome = self
                .module_map
                .resolve_from(&request.base, &request.specifier)
                .and_then(|url| {
                    self.module_map.ensure_loaded(&url)?;
                    self.module_evaluate(&url)?;
                    Ok(url)
                });
            match outcome {
                Ok(url) => {
                    let namespace = self
                        .module_namespaces
                        .get(&url)
                        .cloned()
                        .unwrap_or_else(JSValue::undefined);
                    if let Err(error) =
                        self.engine
                            .call(request.resolve, JSValue::undefined(), vec![namespace])
                    {
                        self.report_unhandled_rejection(error.to_string());
                    }
                }
                Err(error) => {
                    self.report_error(error.clone());
                    let _ = self.engine.call(
                        request.reject,
                        JSValue::undefined(),
                        vec![JSValue::from_string(error)],
                    );
                }
            }
            self.perform_microtask_checkpoint();
        }
    }

    /// Collects `<link>` elements whose resource has not been requested yet.
    ///
    /// Browsers fetch these as soon as the element is in the document, whether
    /// the parser or a script put it there. The harness calls this after every
    /// pump round so late `appendChild` calls are seen too.
    pub fn take_link_loads(&mut self) -> Vec<JsLinkLoad> {
        with_host_mut(self.engine.vm(), |host| {
            let base = host.document_url.to_string();
            let mut loads = Vec::new();
            for node in host.dom.query_selector_all("link") {
                let (href, rel) = {
                    let borrowed = node.borrow();
                    if !matches!(
                        borrowed.value,
                        crate::engine::html::HtmlNodeType::Element { .. }
                    ) {
                        continue;
                    }
                    (
                        borrowed.value.get_attr("href").unwrap_or("").to_string(),
                        borrowed
                            .value
                            .get_attr("rel")
                            .unwrap_or("")
                            .to_ascii_lowercase(),
                    )
                };
                if href.trim().is_empty() {
                    continue;
                }
                let url = match url::Url::parse(&base).and_then(|base| base.join(&href)) {
                    Ok(url) => url.to_string(),
                    Err(_) => continue,
                };
                let dom_id = match host.dom_id_for_node(&node) {
                    Some(dom_id) => dom_id,
                    None => {
                        host.next_id += 1;
                        let dom_id = host.next_id;
                        host.register_ref(dom_id, &node);
                        dom_id
                    }
                };
                if !host.link_loads_started.insert(dom_id) {
                    continue;
                }
                loads.push(JsLinkLoad { dom_id, url, rel });
            }
            loads
        })
        .unwrap_or_default()
    }

    /// Stores the fetched resource and queues the element's `load` (or `error`)
    /// task. The event runs later in [`JsRuntime::run_link_events`], never
    /// inside the fetch callback.
    pub fn complete_link_load(
        &mut self,
        dom_id: u64,
        rel: &str,
        url: &str,
        ok: bool,
        source: Option<String>,
    ) {
        if ok {
            if let Some(source) = &source {
                match rel {
                    "stylesheet" => {
                        self.loaded_stylesheets
                            .insert(url.to_string(), source.clone());
                    }
                    "modulepreload" => {
                        let _ = self.module_map.load_root(url, source);
                    }
                    _ => {}
                }
            }
        } else {
            self.report_error(format!("failed to load <link rel={rel}> {url}"));
        }
        if matches!(rel, "stylesheet" | "modulepreload") {
            let _ = with_host_mut(self.engine.vm(), |host| {
                host.link_events.push((dom_id, ok));
            });
        }
    }

    /// Dispatches the queued `load`/`error` events on their `<link>` elements,
    /// then drains the microtasks their listeners queued.
    pub fn run_link_events(&mut self) {
        let events = with_host_mut(self.engine.vm(), |host| {
            std::mem::take(&mut host.link_events)
        })
        .unwrap_or_default();
        for (dom_id, ok) in events {
            let node = with_host_mut(self.engine.vm(), |host| {
                host.refs.get(&dom_id).and_then(std::rc::Weak::upgrade)
            })
            .flatten();
            let Some(node) = node else {
                continue;
            };
            let Some(element) =
                crate::engine::js::web_apis::dom::document::expose_node(self.engine.vm(), node)
            else {
                continue;
            };
            let script = if ok {
                "new Event('load')"
            } else {
                "new Event('error')"
            };
            let Ok(event) = self.engine.eval(script) else {
                continue;
            };
            let _ = crate::engine::js::web_apis::dom::element::element_dispatch_event(
                self.engine.vm_mut(),
                vec![element, event],
            );
        }
        self.perform_microtask_checkpoint();
    }

    /// Names of tracked host promises that are still pending.
    pub fn pending_promise_labels(&mut self) -> Vec<String> {
        with_host_mut(self.engine.vm(), |host| {
            host.tracked_promises
                .retain(|(_, promise)| pixi_byte::builtins::promise::is_pending_promise(promise));
            host.tracked_promises
                .iter()
                .map(|(label, _)| label.clone())
                .collect()
        })
        .unwrap_or_default()
    }

    /// Diagnostic counters for headless harnesses: queued jobs and dynamic
    /// imports still waiting at this moment.
    pub fn pending_work_counts(&mut self) -> (usize, usize) {
        (
            usize::from(self.engine.has_pending_jobs()),
            usize::from(self.has_pending_module_imports()),
        )
    }

    /// Diagnostic counters for the most recent microtask checkpoint:
    /// jobs it ran, jobs still queued, and jobs the VM dropped because its
    /// queue was full. Lets harnesses tell "queue empty" apart from
    /// "queue drained without progress".
    pub fn last_checkpoint_stats(&self) -> (usize, usize, u64) {
        (
            self.engine.last_checkpoint_jobs(),
            self.engine.last_checkpoint_pending(),
            pixi_byte::vm::VM::dropped_jobs(),
        )
    }

    /// Settles microtasks and dynamic imports until the runtime is idle.
    pub fn settle(&mut self) {
        for _ in 0..64 {
            self.perform_microtask_checkpoint();
            if !self.has_pending_module_imports() && !self.engine.has_pending_jobs() {
                return;
            }
            self.pump_dynamic_imports();
            if !self.has_pending_module_imports() && !self.engine.has_pending_jobs() {
                return;
            }
        }
        log::warn!("module/microtask settling stopped after 64 rounds");
    }

    /// Updates the URL exposed through the window's `location` object.
    ///
    /// The origin and every URL component read through `location` are derived
    /// from this one value; there is no second place to keep in sync.
    pub fn set_document_url(&mut self, url: &str) {
        let _ = with_host_mut(self.engine.vm(), |host| {
            host.document_url = DocumentUrl::new(url);
        });
    }

    /// Installs the effective capabilities of the top-level document.
    ///
    /// Child frames derive their own permissions by inheriting from this set, so
    /// an embedded document can never hold a capability the page lacks.
    pub fn set_page_permissions(&mut self, permissions: Permissions) {
        let _ = with_host_mut(self.engine.vm(), |host| {
            host.permissions = permissions;
        });
    }

    /// Dispatches `DOMContentLoaded` to document listeners once.
    ///
    /// Returns `true` only for the first dispatch attempt. Listener errors are
    /// logged and do not prevent the remaining listeners from running.
    pub fn dispatch_dom_content_loaded(&mut self) -> bool {
        let Some((document, listeners)) = with_host_mut(self.engine.vm(), |host| {
            if host.dom_content_loaded_fired {
                return None;
            }

            host.dom_content_loaded_fired = true;
            Some((
                host.document.as_ref().cloned(),
                host.document_event_listeners
                    .get("DOMContentLoaded")
                    .cloned()
                    .unwrap_or_default(),
            ))
        })
        .flatten() else {
            return false;
        };

        let Some(document) = document else {
            return true;
        };
        let span = self.begin_trace(
            JsTraceKind::Event,
            "DOMContentLoaded".to_string(),
            format!("{} listener(s)", listeners.len()),
            None,
        );
        let mut first_error = None;
        for entry in listeners {
            let event = make_event(
                "DOMContentLoaded",
                Rc::clone(&document),
                Rc::clone(&document),
            );
            if let Err(err) = self.engine.call(
                entry.listener,
                JSValue::from_object(Rc::clone(&document)),
                vec![JSValue::from_object(event)],
            ) {
                log::info!("JS error on DOMContentLoaded: {}", err);
                first_error.get_or_insert_with(|| err.to_string());
            }
        }
        let stack = self.trace_error_stack(&first_error);
        self.end_trace(span, first_error, stack);
        self.perform_microtask_checkpoint();
        true
    }

    /// Dispatches the window `load` event once the page has finished loading.
    ///
    /// Supports the body `onload` inline handler, the `window.onload` property,
    /// and `addEventListener("load", ...)` registrations in that order. Returns
    /// `true` only for the first dispatch attempt.
    pub fn dispatch_window_load(&mut self) -> bool {
        let state = with_host_mut(self.engine.vm(), |host| {
            if host.window_load_fired {
                return None;
            }
            host.window_load_fired = true;
            Some((
                host.window_inline_event_handlers
                    .get("load")
                    .cloned()
                    .unwrap_or_default(),
                host.document_event_listeners
                    .get("load")
                    .cloned()
                    .unwrap_or_default(),
            ))
        });
        let Some((body_onload, listeners)) = state.flatten() else {
            return false;
        };

        let window_object = Rc::clone(self.engine.global_mut());
        let span = self.begin_trace(
            JsTraceKind::Event,
            "load".to_string(),
            format!("{} listener(s)", listeners.len()),
            None,
        );
        let mut first_error = None;

        // The body `onload` is a window-level inline event handler that fires
        // first, as if it had been registered first by the parser.
        if !body_onload.trim().is_empty()
            && let Some(error) =
                self.call_inline_load_handler(&window_object, &body_onload, "body onload")
        {
            first_error.get_or_insert(error);
        }

        let onload = window_object.borrow().get("onload");
        if is_callable(&onload)
            && let Some(error) = self.call_load_handler(&window_object, onload, "window.onload")
        {
            first_error.get_or_insert(error);
        }

        for entry in listeners {
            if let Some(error) =
                self.call_load_handler(&window_object, entry.listener, "window load listener")
            {
                first_error.get_or_insert(error);
            }
        }

        let stack = self.trace_error_stack(&first_error);
        self.end_trace(span, first_error, stack);
        self.perform_microtask_checkpoint();
        true
    }

    /// Compiles and runs an inline event-handler content attribute (e.g.
    /// `<body onload="...">`) with `this` bound to the Window and an `event`
    /// parameter, per the HTML spec's inline event handler activation.
    fn call_inline_load_handler(
        &mut self,
        window: &Rc<RefCell<JSObject>>,
        code: &str,
        label: &str,
    ) -> Option<String> {
        let span = self.begin_trace(
            JsTraceKind::Script,
            label.to_string(),
            "inline handler".to_string(),
            Some(trace::source_preview(code)),
        );
        let event = make_event("load", Rc::clone(window), Rc::clone(window));
        // Per HTML spec, the inline handler is compiled as a function whose
        // `event` parameter and `this` (the Window) are set; invoking it runs
        // the assigned code (e.g. Acid3's body onload="update()").
        let wrapped = format!("(function(event) {{ {code} \n}})");
        let handler = match self.engine.eval(&wrapped) {
            Ok(handler) => handler,
            Err(err) => {
                let error = err.to_string();
                log::info!("JS error in {label}: {err}");
                let stack = self.trace_error_stack(&Some(error.clone()));
                self.end_trace(span, Some(error.clone()), stack);
                return Some(error);
            }
        };
        let error = if is_callable(&handler) {
            match self.engine.call(
                handler,
                JSValue::from_object(Rc::clone(window)),
                vec![JSValue::from_object(event)],
            ) {
                Ok(_) => None,
                Err(err) => {
                    log::info!("JS error in {label}: {err}");
                    Some(err.to_string())
                }
            }
        } else {
            None
        };
        let stack = self.trace_error_stack(&error);
        self.end_trace(span, error.clone(), stack);
        error
    }

    /// Invokes a registered window `load` listener with the Window as `this`.
    fn call_load_handler(
        &mut self,
        window: &Rc<RefCell<JSObject>>,
        handler: JSValue,
        label: &str,
    ) -> Option<String> {
        let span = self.begin_trace(
            JsTraceKind::Event,
            label.to_string(),
            "load listener".to_string(),
            None,
        );
        let event = make_event("load", Rc::clone(window), Rc::clone(window));
        let error = match self.engine.call(
            handler,
            JSValue::from_object(Rc::clone(window)),
            vec![JSValue::from_object(event)],
        ) {
            Ok(_) => None,
            Err(err) => {
                log::info!("JS error in {label}: {err}");
                Some(err.to_string())
            }
        };
        let stack = self.trace_error_stack(&error);
        self.end_trace(span, error.clone(), stack);
        error
    }

    /// Returns milliseconds until the next timer deadline, or `None` when no
    /// timers are scheduled. `Some(0)` means at least one timer is already due.
    pub(crate) fn next_timer_due_in_ms(&self) -> Option<u64> {
        with_host(self.engine.vm(), |host| {
            let now = Instant::now();
            host.timers
                .entries
                .iter()
                .map(|timer| {
                    timer
                        .deadline
                        .saturating_duration_since(now)
                        .as_millis()
                        .min(u64::MAX as u128) as u64
                })
                .min()
        })
        .flatten()
    }

    /// Advances the timer clock to the next pending deadline and runs due
    /// callbacks, so headless harnesses do not need to wait in real time for
    /// long (for example 5s) timers that gate rendering.
    ///
    /// Only forward-only: it sets an earliest deadline to now by shifting
    /// that single deadline. Intervals are left alone.
    pub fn run_next_timer_now(&mut self) -> bool {
        let shifted = with_host_mut(self.engine.vm(), |host| {
            let now = Instant::now();
            let earliest = host
                .timers
                .entries
                .iter()
                .filter(|timer| timer.interval.is_none())
                .map(|timer| timer.deadline)
                .min();
            let Some(deadline) = earliest else {
                return false;
            };
            if deadline <= now {
                return true;
            };
            for timer in &mut host.timers.entries {
                if timer.interval.is_none() && timer.deadline == deadline {
                    timer.deadline = now;
                    return true;
                }
            }
            false
        })
        .unwrap_or(false);
        if shifted {
            self.run_due_timers()
        } else {
            false
        }
    }

    /// Runs timer callbacks whose deadlines have elapsed.
    ///
    /// Processes due callbacks within a time budget so timer-heavy pages make
    /// progress without requiring a JS/UI round trip per callback, while still
    /// yielding regularly so rendering and other tasks can interleave.
    /// Repeating timers are rescheduled before invocation so they can cancel
    /// themselves.
    pub fn run_due_timers(&mut self) -> bool {
        const MAX_BUDGET: std::time::Duration = std::time::Duration::from_millis(4);

        let start = std::time::Instant::now();
        let mut ran_any = false;

        while start.elapsed() < MAX_BUDGET {
            let invocation = with_host_mut(self.engine.vm(), |host| {
                let now = Instant::now();
                let mut index = 0;
                while index < host.timers.entries.len() {
                    if host.timers.entries[index].deadline > now {
                        index += 1;
                        continue;
                    }

                    let callback = host.timers.entries[index].callback.clone();
                    let arguments = host.timers.entries[index].arguments.clone();
                    let is_interval = host.timers.entries[index].interval.is_some();
                    if let Some(interval) = host.timers.entries[index].interval {
                        host.timers.entries[index].deadline = now + interval;
                    } else {
                        host.timers.entries.remove(index);
                    }
                    return Some((callback, arguments, is_interval));
                }
                None
            })
            .flatten();

            let Some((callback, arguments, is_interval)) = invocation else {
                break;
            };

            ran_any = true;
            let label = if is_interval {
                "setInterval"
            } else {
                "setTimeout"
            };
            let span = self.begin_trace(
                JsTraceKind::Timer,
                label.to_string(),
                format!("{} argument(s)", arguments.len()),
                None,
            );
            let error = match self.engine.call(callback, JSValue::undefined(), arguments) {
                Ok(_) => None,
                Err(err) => {
                    log::info!("JS error in timer callback: {}", err);
                    Some(err.to_string())
                }
            };
            let stack = self.trace_error_stack(&error);
            if let Some(error) = &error {
                self.report_error(error.clone());
            }
            self.end_trace(span, error, stack);
            self.perform_microtask_checkpoint();
        }

        ran_any
    }

    /// Returns whether a script mutated the DOM and a relayout is needed.
    pub fn needs_redraw(&self) -> bool {
        self.needs_redraw.get()
    }

    /// Clears and returns the redraw flag.
    pub fn take_needs_redraw(&self) -> bool {
        self.needs_redraw.replace(false)
    }

    /// Flags that the runtime produced visible state (e.g. an iframe content
    /// document) that must be carried back to the browser side even though the
    /// host DOM tree itself did not mutate.
    pub(crate) fn mark_needs_redraw(&self) {
        self.needs_redraw.set(true);
    }

    /// Takes fetch requests queued by JavaScript since the previous call.
    pub fn take_fetch_requests(&mut self) -> Vec<JsFetchRequest> {
        with_host_mut(self.engine.vm(), |host| {
            std::mem::take(&mut host.fetch.requests)
        })
        .unwrap_or_default()
    }

    /// Takes playback commands queued by scripts since the previous call.
    pub(crate) fn take_media_commands(&mut self) -> Vec<JsMediaCommand> {
        with_host_mut(self.engine.vm(), |host| {
            std::mem::take(&mut host.media_commands)
        })
        .unwrap_or_default()
    }

    /// Applies playback state reported by the browser-side media component.
    /// Script-owned `volume` and `muted` values stay unchanged.
    pub(crate) fn set_media_state(&mut self, dom_id: u64, source: MediaControlState) {
        with_host_mut(self.engine.vm(), |host| {
            let state = host.media_elements.entry(dom_id).or_default();
            state.paused = source.paused;
            state.ended = source.ended;
            state.duration = source.duration;
            state.current_time = source.current_time;
            state.ready_state = u8::from(source.duration > 0.0);
        });
    }

    /// Drain navigations for URL-only embedders. A POST must never be
    /// silently converted into a GET by a read-only caller.
    pub fn take_navigation_requests(&mut self) -> Vec<String> {
        self.take_navigations()
            .into_iter()
            .filter(|request| request.post_body.is_none())
            .map(|request| request.url)
            .collect()
    }

    pub(crate) fn take_navigations(&mut self) -> Vec<JsNavigation> {
        with_host_mut(self.engine.vm(), |host| {
            std::mem::take(&mut host.fetch.navigation_requests)
        })
        .unwrap_or_default()
    }

    /// Takes iframe-loading requests queued by JavaScript since the previous
    /// call. Each must be resolved via `resolve_iframe_fetch` once fetched.
    pub fn take_iframe_fetch_requests(&mut self) -> Vec<JsIframeFetchRequest> {
        with_host_mut(self.engine.vm(), |host| {
            std::mem::take(&mut host.fetch.iframe_requests)
        })
        .unwrap_or_default()
    }

    /// Parses fetched iframe HTML, installs it as the iframe's `contentDocument`
    /// and fires the iframe's `load` event.
    pub fn resolve_iframe_fetch(&mut self, dom_id: u64, html: String, url: String) {
        let installed = with_host_mut(self.engine.vm(), |host| {
            host.fetch.pending_iframe_fetches.remove(&dom_id);
            host.failed_iframe_fetches.remove(&dom_id);
            web_apis::dom::document::install_parsed_iframe_document(host, dom_id, &html, &url)
        });
        if installed.unwrap_or(false) {
            self.dispatch_element_event(dom_id, "load");
            // Installing a content document does not mutate the host tree, so
            // nothing would otherwise flag this task's result: mark the runtime
            // so the processor ships the snapshot with the iframe documents and
            // the browser thread grafts them into layout.
            self.mark_needs_redraw();
        }
    }

    /// Marks an iframe load as failed so later `contentDocument` accesses do not
    /// keep re-queuing a fetch.
    pub fn reject_iframe_fetch(&mut self, dom_id: u64) {
        with_host_mut(self.engine.vm(), |host| {
            host.fetch.pending_iframe_fetches.remove(&dom_id);
            host.failed_iframe_fetches.insert(dom_id);
        });
    }

    /// Queues network loads for every `<iframe src>` in the bound DOM that has
    /// not yet been queued, loaded, or failed.
    ///
    /// Markup-declared iframes (and frames inserted through fragment parsing
    /// such as `innerHTML`) never pass through the `src` setter, so nothing
    /// would otherwise request their content. The processor runs this after
    /// each task so those frames load like any other subresource. Returns the
    /// number of loads newly queued.
    pub(crate) fn queue_markup_iframe_loads(&mut self) -> usize {
        with_host_mut(self.engine.vm(), |host| {
            let iframes = host.dom.find_all(|node| node.tag_name() == Some("iframe"));
            let mut queued = 0;
            for node in iframes {
                let src = {
                    let node_ref = node.borrow();
                    node_ref
                        .value
                        .get_attr("src")
                        .map(str::trim)
                        .unwrap_or("")
                        .to_string()
                };
                if src.is_empty() {
                    continue;
                }
                let Some(dom_id) = host.dom_id_for_node(&node) else {
                    continue;
                };
                let before = host.fetch.pending_iframe_fetches.len();
                web_apis::dom::element::queue_iframe_fetch_if_needed(host, dom_id, &src);
                if host.fetch.pending_iframe_fetches.len() > before {
                    queued += 1;
                }
            }
            queued
        })
        .unwrap_or(0)
    }

    pub(crate) fn take_dynamic_script_requests(&mut self) -> Vec<JsDynamicScriptRequest> {
        with_host_mut(self.engine.vm(), |host| {
            std::mem::take(&mut host.fetch.dynamic_script_requests)
        })
        .unwrap_or_default()
    }

    pub(crate) fn take_worker_requests(&mut self) -> Vec<JsWorkerRequest> {
        with_host_mut(self.engine.vm(), |host| {
            std::mem::take(&mut host.fetch.worker_requests)
        })
        .unwrap_or_default()
    }

    /// Delivers queued messages to started ports and Worker objects.
    pub(crate) fn deliver_pending_ports(&mut self) {
        web_apis::message_channel::run_pending_deliveries(self.engine.vm_mut());
    }

    /// Dispatches an error event on the page Worker object for `worker_id`.
    pub(crate) fn dispatch_worker_error(&mut self, worker_id: u64, message: String) {
        web_apis::worker_api::dispatch_worker_error(self.engine.vm_mut(), worker_id, &message);
    }

    pub(crate) fn take_dynamic_style_requests(&mut self) -> Vec<JsDynamicStyleRequest> {
        with_host_mut(self.engine.vm(), |host| {
            std::mem::take(&mut host.fetch.dynamic_style_requests)
        })
        .unwrap_or_default()
    }

    pub(crate) fn take_dynamic_image_requests(&mut self) -> Vec<JsDynamicImageRequest> {
        with_host_mut(self.engine.vm(), |host| {
            std::mem::take(&mut host.fetch.dynamic_image_requests)
        })
        .unwrap_or_default()
    }

    /// A single decode may satisfy multiple elements. Ignore stale results
    /// after a src change, and invoke listeners outside the host borrow.
    pub(crate) fn finish_image(&mut self, source: String, success: bool) {
        let targets = with_host_mut(self.engine.vm(), |host| {
            let first = host.fetch.finished_image_sources.insert(source.clone());
            let mut targets = Vec::new();
            for &id in host.objects.keys() {
                if !first && !host.fetch.queued_dynamic_images.contains_key(&id) {
                    continue;
                }
                let Some(node) = host.refs.get(&id).and_then(|weak| weak.upgrade()) else {
                    continue;
                };
                let node = node.borrow();
                if node.value.tag_name() == Some("img")
                    && node.value.get_attr("src").map(str::trim) == Some(source.as_str())
                {
                    host.fetch.queued_dynamic_images.remove(&id);
                    targets.push(id);
                }
            }
            targets.sort_unstable();
            targets
        })
        .unwrap_or_default();
        for id in targets {
            self.dispatch_element_event(id, if success { "load" } else { "error" });
        }
    }

    /// Dispatches a non-bubbling event to a dynamically inserted element.
    pub(crate) fn dispatch_element_event(&mut self, node_id: u64, event_type: &str) {
        if event_type == "submit"
            && let Some(form) = with_host(self.engine.vm(), |host| {
                host.refs.get(&node_id).and_then(|node| node.upgrade())
            })
            .flatten()
        {
            if let Err(err) =
                web_apis::dom::element::request_submit(self.engine.vm_mut(), &form, None)
            {
                log::info!("JS error in submit listener: {err}");
            }
            self.perform_microtask_checkpoint();
            return;
        }
        let Some((target, listeners)) = with_host(self.engine.vm(), |host| {
            let target = host.objects.get(&node_id).cloned()?;
            let listeners = host
                .element_event_listeners
                .get(&node_id)
                .and_then(|events| events.get(event_type))
                .cloned()
                .unwrap_or_default();
            Some((target, listeners))
        })
        .flatten() else {
            return;
        };
        let handler = target.borrow().get(&format!("on{event_type}"));
        let event = make_event(event_type, Rc::clone(&target), Rc::clone(&target));
        let span = self.begin_trace(
            JsTraceKind::Event,
            event_type.to_string(),
            format!("{} listener(s)", listeners.len()),
            None,
        );
        let mut first_error = None;
        if is_callable(&handler)
            && let Err(error) = self.engine.call(
                handler,
                JSValue::from_object(Rc::clone(&target)),
                vec![JSValue::from_object(Rc::clone(&event))],
            )
        {
            log::info!("JS error in on{event_type}: {error}");
            first_error.get_or_insert_with(|| error.to_string());
        }
        for listener in listeners {
            if event_flag(&event, "__orinium_immediate_propagation_stopped") {
                break;
            }
            if let Err(error) = self.engine.call(
                listener.0,
                JSValue::from_object(Rc::clone(&target)),
                vec![JSValue::from_object(Rc::clone(&event))],
            ) {
                log::info!("JS error in {event_type} listener: {error}");
                first_error.get_or_insert_with(|| error.to_string());
            }
        }
        let stack = self.trace_error_stack(&first_error);
        self.end_trace(span, first_error, stack);
    }

    /// Resolves a pending JavaScript fetch and runs its microtask checkpoint.
    pub fn resolve_fetch(&mut self, id: u64, response: JsFetchResponse) {
        if let Some(url) = self.modules.requests.remove(&id) {
            self.module_response(url, response);
            return;
        }
        let url = with_host_mut(self.engine.vm(), |host| host.fetch.urls.remove(&id))
            .flatten()
            .unwrap_or_default();
        with_host_mut(self.engine.vm(), |host| {
            host.fetch.signals.remove(&id);
        });
        let capability =
            with_host_mut(self.engine.vm(), |host| host.fetch.capabilities.remove(&id)).flatten();
        if let Some(capability) = capability {
            let span = self.begin_trace(
                JsTraceKind::Fetch,
                "fetch resolve".to_string(),
                format!("{url} — HTTP {} {}", response.status, response.status_text),
                None,
            );
            let response = make_fetch_response(self.engine.vm(), response);
            let error = match self.engine.call(
                capability.resolve,
                JSValue::undefined(),
                vec![JSValue::from_object(response)],
            ) {
                Ok(_) => None,
                Err(err) => {
                    log::info!("JS error while resolving fetch: {}", err);
                    Some(err.to_string())
                }
            };
            let stack = self.trace_error_stack(&error);
            self.end_trace(span, error, stack);
            self.perform_microtask_checkpoint();
            return;
        }
        let xhr =
            with_host_mut(self.engine.vm(), |host| host.fetch.xhr_requests.remove(&id)).flatten();
        let Some(xhr) = xhr else { return };
        let span = self.begin_trace(
            JsTraceKind::Fetch,
            "XHR load".to_string(),
            format!("request {id}"),
            None,
        );
        resolve_xml_http_request(&mut self.engine, xhr, response);
        self.end_trace(span, None, Vec::new());
        self.perform_microtask_checkpoint();
    }

    /// Rejects a pending JavaScript fetch and runs its microtask checkpoint.
    pub fn reject_fetch(&mut self, id: u64, reason: String) {
        if let Some(url) = self.modules.requests.remove(&id) {
            self.module_failed(url, reason);
            return;
        }
        let url = with_host_mut(self.engine.vm(), |host| host.fetch.urls.remove(&id))
            .flatten()
            .unwrap_or_default();
        with_host_mut(self.engine.vm(), |host| {
            host.fetch.signals.remove(&id);
        });
        let capability =
            with_host_mut(self.engine.vm(), |host| host.fetch.capabilities.remove(&id)).flatten();
        if let Some(capability) = capability {
            let span = self.begin_trace(
                JsTraceKind::Fetch,
                "fetch reject".to_string(),
                format!("{url} — {reason}"),
                None,
            );
            let reason_value = JSValue::from_string(reason.clone());
            let error =
                match self
                    .engine
                    .call(capability.reject, JSValue::undefined(), vec![reason_value])
                {
                    Ok(_) => None,
                    Err(err) => {
                        log::info!("JS error while rejecting fetch: {}", err);
                        Some(err.to_string())
                    }
                };
            let stack = self.trace_error_stack(&error);
            self.end_trace(span, Some(error.unwrap_or(reason)), stack);
            self.perform_microtask_checkpoint();
            return;
        }
        let xhr =
            with_host_mut(self.engine.vm(), |host| host.fetch.xhr_requests.remove(&id)).flatten();
        let Some(xhr) = xhr else { return };
        let span = self.begin_trace(
            JsTraceKind::Fetch,
            "XHR error".to_string(),
            format!("request {id}"),
            None,
        );
        let handler = xhr.borrow().get("onerror");
        let error = if is_callable(&handler) {
            match self.engine.call(
                handler,
                JSValue::from_object(Rc::clone(&xhr)),
                vec![JSValue::from_string(reason)],
            ) {
                Ok(_) => None,
                Err(err) => Some(err.to_string()),
            }
        } else {
            None
        };
        self.end_trace(span, error, Vec::new());
        self.perform_microtask_checkpoint();
    }

    /// Serializes the current mirror DOM for the browser side.
    ///
    /// Nodes exposed to scripts keep their stable `dom_id` so the UI thread can
    /// rebuild the tree and re-register references on commit.
    pub fn snapshot(&self) -> DomSnapshot {
        let Some((root, dom_ids)) = with_host(self.engine.vm(), |host| {
            let mut reverse = HashMap::new();
            for (dom_id, weak) in &host.refs {
                if let Some(node) = weak.upgrade() {
                    reverse.insert(Rc::as_ptr(&node) as usize, *dom_id);
                }
            }
            (Rc::clone(&host.dom.root), reverse)
        }) else {
            return DomSnapshot::default();
        };
        DomSnapshot::from_mirror(&root, &dom_ids)
    }

    /// Serializes every iframe's content document into movable snapshots so the
    /// layout can render each `<iframe>`'s content nested inside the host page.
    pub fn snapshot_iframe_documents(&self) -> Vec<IframeContentSnapshot> {
        let Some(docs) = with_host(self.engine.vm(), |host| {
            let mut out: Vec<(u64, Rc<DomTree>)> = Vec::new();
            for (dom_id, doc) in &host.iframe_documents {
                out.push((*dom_id, Rc::clone(&doc.borrow().tree)));
            }
            Some(out)
        })
        .flatten() else {
            return Vec::new();
        };
        let mut snapshots = Vec::with_capacity(docs.len());
        for (dom_id, tree) in docs {
            let (content, _refs) = DomSnapshot::from_tree(&tree.root);
            snapshots.push(IframeContentSnapshot {
                iframe_dom_id: dom_id,
                content,
            });
        }
        snapshots
    }

    /// Replaces the mirror DOM with a snapshot produced by the browser side.
    ///
    /// The mirror is rebuilt from `snapshot` and node references are re-registered
    /// so existing JS element handles keep resolving. JS-created (detached) nodes
    /// are preserved; they are not part of the committed DOM but may still be
    /// referenced from scripts.
    pub fn apply_dom(&mut self, snapshot: &DomSnapshot) {
        let (tree, dom_ids) = snapshot.into_tree();
        with_host_mut(self.engine.vm(), |host| {
            host.dom = Rc::new(tree);
            let mut refs = std::mem::take(&mut host.refs);
            host.dom.traverse(|node| {
                if let Some(&dom_id) = dom_ids.get(&(Rc::as_ptr(node) as usize)) {
                    refs.insert(dom_id, Rc::downgrade(node));
                }
            });
            for (&dom_id, node) in &host.detached_nodes {
                refs.entry(dom_id).or_insert_with(|| Rc::downgrade(node));
            }
            host.refs = refs;
            host.rebuild_node_ids();
            if let Some(max_id) = dom_ids.values().max() {
                host.next_id = host.next_id.max(*max_id);
            }
            Self::register_window_event_handlers(host);
        });
    }

    /// Hoists the document's event-handler content attributes that the HTML
    /// spec maps onto the Window (`<body onload="...">`) into the host's
    /// handler registry, so dispatching never searches the DOM again.
    ///
    /// Called once when a DOM is bound to the runtime (initial parse and every
    /// `apply_dom`), mirroring how the parser activates a `load` handler on the
    /// `<body>` element as it is parsed.
    fn register_window_event_handlers(host: &mut JsHost) {
        for node in host.dom.find_all(|node| node.tag_name() == Some("body")) {
            if let Some(code) = node.borrow().value.get_attr("onload") {
                host.window_inline_event_handlers
                    .insert("load".to_string(), code.to_string());
            }
        }
    }

    /// Dispatches a click to the handlers registered on the element with the
    /// given JS-facing dom id. Returns whether at least one handler ran.
    pub fn click_dom_id(&mut self, dom_id: u64) -> bool {
        let Some(node) = with_host(self.engine.vm(), |host| {
            host.refs.get(&dom_id).and_then(|w| w.upgrade())
        })
        .flatten() else {
            return false;
        };
        self.click(&node)
    }

    /// Dispatches a click to the handlers registered on `node`.
    ///
    /// Both the `onclick` property and `addEventListener("click", ...)` are
    /// supported. The event bubbles through exposed ancestor elements so
    /// delegated listeners such as React's root listener receive it.
    /// Returns whether at least one handler ran.
    pub fn click(&mut self, node: &NodeRef<HtmlNodeType>) -> bool {
        let mut path = Vec::new();
        let mut current = Some(Rc::clone(node));
        while let Some(node) = current {
            current = node.borrow().parent();
            if let Some(object) = expose_node(self.engine.vm(), node).and_then(|v| v.as_object()) {
                path.push(object);
            }
        }
        let Some(target) = path.first().cloned() else {
            return false;
        };

        let span = self.begin_trace(
            JsTraceKind::Event,
            "click".to_string(),
            format!("{} target(s)", path.len()),
            None,
        );
        let mut first_error = None;
        let mut ran_handler = false;
        let mut canceled = false;
        for (phase_index, current_target) in path.into_iter().enumerate() {
            let Some(dom_id) = node_dom_id(&JSValue::from_object(Rc::clone(&current_target)))
            else {
                continue;
            };
            let onclick = current_target.borrow().get("onclick");
            let listeners = with_host(self.engine.vm(), |host| {
                host.element_event_listeners
                    .get(&dom_id)
                    .and_then(|events| events.get("click"))
                    .cloned()
                    .unwrap_or_default()
            })
            .unwrap_or_default();
            let has_onclick = is_callable(&onclick);
            if !has_onclick && listeners.is_empty() {
                continue;
            }

            ran_handler = true;
            let event = make_event("click", Rc::clone(&target), Rc::clone(&current_target));
            event.borrow_mut().set(
                "eventPhase".to_string(),
                JSValue::from_number(if phase_index == 0 { 2.0 } else { 3.0 }),
            );
            if has_onclick
                && let Err(err) = self.engine.call(
                    onclick,
                    JSValue::from_object(Rc::clone(&current_target)),
                    vec![JSValue::from_object(Rc::clone(&event))],
                )
            {
                log::info!("JS error in onclick: {}", err);
                first_error.get_or_insert_with(|| err.to_string());
            }
            if !event_flag(&event, "__orinium_immediate_propagation_stopped") {
                for listener in listeners {
                    if let Err(err) = self.engine.call(
                        listener.0,
                        JSValue::from_object(Rc::clone(&current_target)),
                        vec![JSValue::from_object(Rc::clone(&event))],
                    ) {
                        log::info!("JS error in click listener: {}", err);
                        first_error.get_or_insert_with(|| err.to_string());
                    }
                    if event_flag(&event, "__orinium_immediate_propagation_stopped") {
                        break;
                    }
                }
            }
            canceled |= event_flag(&event, "defaultPrevented");
            if event_flag(&event, "cancelBubble") {
                break;
            }
        }
        if !canceled {
            match web_apis::dom::element::activate_submit_button(self.engine.vm_mut(), node) {
                Ok(activated) => ran_handler |= activated,
                Err(err) => {
                    first_error.get_or_insert_with(|| err.to_string());
                }
            }
        }
        let stack = self.trace_error_stack(&first_error);
        self.end_trace(span, first_error, stack);
        if ran_handler {
            self.perform_microtask_checkpoint();
        }
        ran_handler
    }

    /// Dispatches a `scroll` event to the handlers registered on the element
    /// with the given JS-facing dom id. Returns whether at least one handler
    /// ran.
    pub fn scroll_dom_id(&mut self, dom_id: u64) -> bool {
        let Some(node) = with_host(self.engine.vm(), |host| {
            host.refs.get(&dom_id).and_then(|w| w.upgrade())
        })
        .flatten() else {
            return false;
        };
        self.scroll(&node)
    }

    /// Dispatches a `scroll` event that bubbles through `node`'s exposed
    /// ancestors.
    ///
    /// Both the `onscroll` property and `addEventListener("scroll", ...)` are
    /// supported. Returns whether at least one handler ran.
    pub fn scroll(&mut self, node: &NodeRef<HtmlNodeType>) -> bool {
        let mut path = Vec::new();
        let mut current = Some(Rc::clone(node));
        while let Some(node) = current {
            current = node.borrow().parent();
            if let Some(object) = expose_node(self.engine.vm(), node).and_then(|v| v.as_object()) {
                path.push(object);
            }
        }
        let Some(target) = path.first().cloned() else {
            return false;
        };

        let span = self.begin_trace(
            JsTraceKind::Event,
            "scroll".to_string(),
            format!("{} target(s)", path.len()),
            None,
        );
        let mut first_error = None;
        let mut ran_handler = false;
        for current_target in path {
            let Some(dom_id) = node_dom_id(&JSValue::from_object(Rc::clone(&current_target)))
            else {
                continue;
            };
            let onscroll = current_target.borrow().get("onscroll");
            let listeners = with_host(self.engine.vm(), |host| {
                host.element_event_listeners
                    .get(&dom_id)
                    .and_then(|events| events.get("scroll"))
                    .cloned()
                    .unwrap_or_default()
            })
            .unwrap_or_default();
            let has_onscroll = is_callable(&onscroll);
            if !has_onscroll && listeners.is_empty() {
                continue;
            }

            ran_handler = true;
            let event = make_event("scroll", Rc::clone(&target), Rc::clone(&current_target));
            if has_onscroll
                && let Err(err) = self.engine.call(
                    onscroll,
                    JSValue::from_object(Rc::clone(&current_target)),
                    vec![JSValue::from_object(Rc::clone(&event))],
                )
            {
                log::info!("JS error in onscroll: {}", err);
                first_error.get_or_insert_with(|| err.to_string());
            }
            if !event_flag(&event, "__orinium_immediate_propagation_stopped") {
                for listener in listeners {
                    if let Err(err) = self.engine.call(
                        listener.0,
                        JSValue::from_object(Rc::clone(&current_target)),
                        vec![JSValue::from_object(Rc::clone(&event))],
                    ) {
                        log::info!("JS error in scroll listener: {}", err);
                        first_error.get_or_insert_with(|| err.to_string());
                    }
                    if event_flag(&event, "__orinium_immediate_propagation_stopped") {
                        break;
                    }
                }
            }
            if event_flag(&event, "cancelBubble") {
                break;
            }
        }
        let stack = self.trace_error_stack(&first_error);
        self.end_trace(span, first_error, stack);
        if ran_handler {
            self.perform_microtask_checkpoint();
        }
        ran_handler
    }
    /// Drains queued microtasks; exposed for tests and harnesses that call
    /// native APIs directly between script evaluations.
    #[cfg(test)]
    pub(crate) fn perform_microtask_checkpoint_public(&mut self) {
        self.perform_microtask_checkpoint();
    }

    /// Drains queued microtasks/jobs without requiring a timer to be due.
    ///
    /// Framework schedulers (React's `MessageChannel`-based pump) queue their
    /// work as jobs rather than timers, so harnesses need this to settle them.
    pub fn drain_microtasks(&mut self) {
        self.perform_microtask_checkpoint();
    }

    /// Drains queued microtasks in FIFO order, including jobs queued by jobs.
    fn perform_microtask_checkpoint(&mut self) {
        let span = if self.engine.has_pending_jobs() {
            self.begin_trace(
                JsTraceKind::Microtask,
                "microtasks".to_string(),
                "checkpoint".to_string(),
                None,
            )
        } else {
            None
        };
        let mut first_error = None;
        const MAX_ROUNDS: usize = 50;
        let mut rounds = 0;
        loop {
            rounds += 1;
            if rounds > MAX_ROUNDS {
                log::warn!(
                    "microtask checkpoint stopped after {rounds} rounds (limit {MAX_ROUNDS}); jobs still pending: {}",
                    self.engine.has_pending_jobs()
                );
                break;
            }
            match self.engine.run_jobs() {
                Ok(()) => break,
                Err(err) => {
                    if let JSError::Thrown(value) = &err
                        && let Some(object) = value.as_object()
                    {
                        let object = object.borrow();
                        let details = object
                            .keys()
                            .into_iter()
                            .map(|key| format!("{key}={}", object.get(&key).to_console_string()))
                            .collect::<Vec<_>>()
                            .join(", ");
                        log::info!("JS error in microtask: {} ({details})", err);
                    } else {
                        log::info!("JS error in microtask: {}", err);
                    }
                    self.report_error(err.to_string());
                    first_error.get_or_insert_with(|| err.to_string());
                }
            }
        }
        let stack = self.trace_error_stack(&first_error);
        self.end_trace(span, first_error, stack);
    }
}

#[cfg(test)]
mod tests;
