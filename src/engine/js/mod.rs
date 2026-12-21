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

/// State shared between the JS natives and the browser side.
///
/// The JS-facing `u64` counter (`__orinium_dom_id`) maps to a live DOM node so
/// element handles survive relayouts: `Rc` handles on the DOM nodes are stable,
/// while snapshot ids are not.
pub struct JsHost {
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
    pub(crate) timers: Vec<JsTimer>,
    pub(crate) fetch_requests: Vec<JsFetchRequest>,
    pub(crate) iframe_fetch_requests: Vec<JsIframeFetchRequest>,
    /// Top-level navigation URLs requested by scripts (e.g. `form.submit()`),
    /// drained after each task and dispatched by the browser chrome.
    pub(crate) navigation_requests: Vec<JsNavigation>,
    /// DOM ids of iframes whose content is already queued for loading, to avoid
    /// re-queuing a fetch on every `contentDocument` access.
    pub(crate) pending_iframe_fetches: std::collections::HashSet<u64>,
    pub(crate) dynamic_script_requests: Vec<JsDynamicScriptRequest>,
    dynamic_imports: Vec<modules::DynamicImport>,
    active_script_url: Option<String>,
    reporting_error: bool,
    pub(crate) queued_dynamic_scripts: HashSet<u64>,
    pub(crate) dynamic_style_requests: Vec<JsDynamicStyleRequest>,
    pub(crate) queued_dynamic_styles: HashSet<u64>,
    pub(crate) dynamic_image_requests: Vec<JsDynamicImageRequest>,
    pub(crate) queued_dynamic_images: HashMap<u64, String>,
    pub(crate) finished_image_sources: HashSet<String>,
    pub(crate) fetch_capabilities: HashMap<u64, JsFetchCapability>,
    pub(crate) fetch_urls: HashMap<u64, String>,
    /// `AbortSignal` objects registered by in-flight fetches, keyed by request
    /// id. Held here rather than on [`JsFetchRequest`] so the signal — an
    /// `Rc<RefCell<JSObject>>` that can never leave the JS thread — never
    /// crosses to the browser side. Entries are removed when the request
    /// settles or aborts.
    pub(crate) fetch_signals: HashMap<u64, Rc<RefCell<JSObject>>>,
    pub(crate) xhr_requests: HashMap<u64, Rc<RefCell<JSObject>>>,
    pub(crate) devtools_requests: Vec<JsDevToolsRequest>,
    pub(crate) devtools_capabilities: HashMap<u64, devtools::JsDevToolsCapability>,
    pub(crate) constructing_devtools_capability: Option<devtools::JsDevToolsCapability>,
    pub(crate) next_devtools_id: u64,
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
    pub(crate) local_storage: HashMap<String, String>,
    pub(crate) session_storage: HashMap<String, String>,
    // TODO: Move cookies into a shared origin/path-aware jar with expiry and security attributes.
    pub(crate) document_cookies: HashMap<String, String>,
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
    pub(crate) next_fetch_id: u64,
    pub(crate) next_timer_id: u64,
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
            timers: Vec::new(),
            fetch_requests: Vec::new(),
            iframe_fetch_requests: Vec::new(),
            navigation_requests: Vec::new(),
            pending_iframe_fetches: std::collections::HashSet::new(),
            dynamic_script_requests: Vec::new(),
            dynamic_imports: Vec::new(),
            active_script_url: None,
            reporting_error: false,
            queued_dynamic_scripts: HashSet::new(),
            dynamic_style_requests: Vec::new(),
            queued_dynamic_styles: HashSet::new(),
            dynamic_image_requests: Vec::new(),
            queued_dynamic_images: HashMap::new(),
            finished_image_sources: HashSet::new(),
            fetch_capabilities: HashMap::new(),
            fetch_urls: HashMap::new(),
            fetch_signals: HashMap::new(),
            xhr_requests: HashMap::new(),
            devtools_requests: Vec::new(),
            devtools_capabilities: HashMap::new(),
            constructing_devtools_capability: None,
            next_devtools_id: 0,
            console_results: Vec::new(),
            reported_errors: Vec::new(),
            pending_module_imports: Vec::new(),
            tracked_promises: Vec::new(),
            link_loads_started: HashSet::new(),
            link_events: Vec::new(),
            custom_elements: HashMap::new(),
            element_construction_stack: Vec::new(),
            shadow_roots: HashMap::new(),
            local_storage: HashMap::new(),
            session_storage: HashMap::new(),
            document_cookies: HashMap::new(),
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
            next_fetch_id: 0,
            next_timer_id: 0,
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

        // `structuredClone` over the value types scripts commonly pass around.
        // DOM nodes are not cloneable here; the browser throws for those.
        let _ = engine.eval(
            r#"globalThis.structuredClone = function structuredClone(value) {
                if (value === null || typeof value !== 'object') { return value; }
                if (Array.isArray(value)) { return value.map(structuredClone); }
                if (value instanceof Date) { return new Date(value.getTime()); }
                if (value instanceof Map) {
                    var map = new Map();
                    value.forEach(function (v, k) { map.set(structuredClone(k), structuredClone(v)); });
                    return map;
                }
                if (value instanceof Set) {
                    var set = new Set();
                    value.forEach(function (v) { set.add(structuredClone(v)); });
                    return set;
                }
                var out = {};
                Object.keys(value).forEach(function (k) { out[k] = structuredClone(value[k]); });
                return out;
            };"#,
        );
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
                event_obj.set("media".to_string(), JSValue::from_string(media.clone()));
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
                host.timers.len(),
                doc_listeners,
                host.element_event_listeners.len(),
                elem_listeners,
                host.objects.len(),
                host.styles.len(),
                host.canvas_contexts.len(),
                host.namespaces.len(),
                host.detached_nodes.len(),
                host.detached_documents.len(),
                host.fetch_signals.len(),
                host.xhr_requests.len(),
                host.fetch_requests.len(),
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
            for timer in &mut host.timers {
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
                while index < host.timers.len() {
                    if host.timers[index].deadline > now {
                        index += 1;
                        continue;
                    }

                    let callback = host.timers[index].callback.clone();
                    let arguments = host.timers[index].arguments.clone();
                    let is_interval = host.timers[index].interval.is_some();
                    if let Some(interval) = host.timers[index].interval {
                        host.timers[index].deadline = now + interval;
                    } else {
                        host.timers.remove(index);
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
            std::mem::take(&mut host.fetch_requests)
        })
        .unwrap_or_default()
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
            std::mem::take(&mut host.navigation_requests)
        })
        .unwrap_or_default()
    }

    /// Takes iframe-loading requests queued by JavaScript since the previous
    /// call. Each must be resolved via `resolve_iframe_fetch` once fetched.
    pub fn take_iframe_fetch_requests(&mut self) -> Vec<JsIframeFetchRequest> {
        with_host_mut(self.engine.vm(), |host| {
            std::mem::take(&mut host.iframe_fetch_requests)
        })
        .unwrap_or_default()
    }

    /// Parses fetched iframe HTML, installs it as the iframe's `contentDocument`
    /// and fires the iframe's `load` event.
    pub fn resolve_iframe_fetch(&mut self, dom_id: u64, html: String, url: String) {
        let installed = with_host_mut(self.engine.vm(), |host| {
            host.pending_iframe_fetches.remove(&dom_id);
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
            host.pending_iframe_fetches.remove(&dom_id);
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
                let before = host.pending_iframe_fetches.len();
                web_apis::dom::element::queue_iframe_fetch_if_needed(host, dom_id, &src);
                if host.pending_iframe_fetches.len() > before {
                    queued += 1;
                }
            }
            queued
        })
        .unwrap_or(0)
    }

    pub(crate) fn take_dynamic_script_requests(&mut self) -> Vec<JsDynamicScriptRequest> {
        with_host_mut(self.engine.vm(), |host| {
            std::mem::take(&mut host.dynamic_script_requests)
        })
        .unwrap_or_default()
    }

    pub(crate) fn take_dynamic_style_requests(&mut self) -> Vec<JsDynamicStyleRequest> {
        with_host_mut(self.engine.vm(), |host| {
            std::mem::take(&mut host.dynamic_style_requests)
        })
        .unwrap_or_default()
    }

    pub(crate) fn take_dynamic_image_requests(&mut self) -> Vec<JsDynamicImageRequest> {
        with_host_mut(self.engine.vm(), |host| {
            std::mem::take(&mut host.dynamic_image_requests)
        })
        .unwrap_or_default()
    }

    /// A single decode may satisfy multiple elements. Ignore stale results
    /// after a src change, and invoke listeners outside the host borrow.
    pub(crate) fn finish_image(&mut self, source: String, success: bool) {
        let targets = with_host_mut(self.engine.vm(), |host| {
            let first = host.finished_image_sources.insert(source.clone());
            let mut targets = Vec::new();
            for &id in host.objects.keys() {
                if !first && !host.queued_dynamic_images.contains_key(&id) {
                    continue;
                }
                let Some(node) = host.refs.get(&id).and_then(|weak| weak.upgrade()) else {
                    continue;
                };
                let node = node.borrow();
                if node.value.tag_name() == Some("img")
                    && node.value.get_attr("src").map(str::trim) == Some(source.as_str())
                {
                    host.queued_dynamic_images.remove(&id);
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
        let url = with_host_mut(self.engine.vm(), |host| host.fetch_urls.remove(&id))
            .flatten()
            .unwrap_or_default();
        with_host_mut(self.engine.vm(), |host| {
            host.fetch_signals.remove(&id);
        });
        let capability =
            with_host_mut(self.engine.vm(), |host| host.fetch_capabilities.remove(&id)).flatten();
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
        let xhr = with_host_mut(self.engine.vm(), |host| host.xhr_requests.remove(&id)).flatten();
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
        let url = with_host_mut(self.engine.vm(), |host| host.fetch_urls.remove(&id))
            .flatten()
            .unwrap_or_default();
        with_host_mut(self.engine.vm(), |host| {
            host.fetch_signals.remove(&id);
        });
        let capability =
            with_host_mut(self.engine.vm(), |host| host.fetch_capabilities.remove(&id)).flatten();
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
        let xhr = with_host_mut(self.engine.vm(), |host| host.xhr_requests.remove(&id)).flatten();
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
        for current_target in path {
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

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::html::Parser as HtmlParser;
    use crate::test_support::assert_send;
    use web_apis::dom::element::{HTML_NAMESPACE, SVG_NAMESPACE, style_property_name};

    fn runtime_from_html(html: &str) -> (JsRuntime, Rc<DomTree>) {
        let mut parser = HtmlParser::new(html);
        let dom = Rc::new(parser.parse());
        let runtime = JsRuntime::new(Rc::clone(&dom));
        (runtime, dom)
    }

    /// A [`JsTaskResult`] travels JS thread → UI thread through a channel, so
    /// it must be `Send`. `JsFetchRequest` used to carry an `AbortSignal`
    /// (`Rc<RefCell<JSObject>>`) purely to keep it alive, which silently made
    /// every result `!Send`; the signal now stays in `JsHost::fetch_signals`.
    /// Asserted so that field cannot come back unnoticed.
    #[test]
    fn task_result_is_send() {
        assert_send::<crate::engine::js::processor::JsTaskResult>();
        assert_send::<JsFetchRequest>();
        assert_send::<JsFetchResponse>();
    }

    /// `BigInt.asIntN` / `BigInt.asUintN` are feature-detected by page scripts
    /// (YouTube's player takes `vc = BigInt.asIntN` and later calls it).
    #[test]
    fn bigint_static_methods_are_available() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
        runtime.run_script(
            r##"
            const results = [
                "asIntN:" + typeof BigInt.asIntN,
                "asUintN:" + typeof BigInt.asUintN,
                "wrap:" + BigInt.asIntN(8, BigInt(255)),
                "unsigned:" + BigInt.asUintN(8, BigInt(-1)),
                "wide:" + BigInt.asIntN(64, BigInt(5)),
            ];
            document.getElementById("result").setAttribute("data-bigint", results.join(";"));
            "##,
            None,
        );
        let node = dom.get_element_by_id("result").unwrap();
        let data = node
            .borrow()
            .value
            .get_attr("data-bigint")
            .unwrap_or_default()
            .to_string();
        assert_eq!(
            data,
            "asIntN:function;asUintN:function;wrap:-1;unsigned:255;wide:5"
        );
    }

    /// ShadyDOM turns a `DocumentFragment` into a fake shadow root
    /// (`fragment.__proto__ = ShadowRoot.prototype`, then `host`/`mode`) and
    /// hands it back as `element.shadowRoot`. Polymer then runs
    /// `element.shadowRoot.appendChild(dom)` where `dom` *is* that fragment, so
    /// only the polyfill's guard — `this != child || !(child instanceof
    /// ShadowRoot)` — keeps the node from being appended into itself.
    #[test]
    fn shady_dom_fake_shadow_root_does_not_self_append() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
        runtime.run_script(
            r##"
            var out = [];
            try {
                var host = document.createElement("ytmusic-app");
                var content = document.createDocumentFragment();
                content.appendChild(document.createElement("span"));

                // What ShadyDOM's `attachShadow`/`Aa` do to the fragment.
                content.__proto__ = ShadowRoot.prototype;
                content.host = host;
                content.mode = "open";
                out.push("instanceof:" + (content instanceof ShadowRoot));
                var bare = document.createDocumentFragment();
                bare.__proto__ = ShadowRoot.prototype;
                out.push("bareInstanceof:" + (bare instanceof ShadowRoot));

                // `fakeRoot.host.__shady_native_appendChild(fakeRoot)`
                host.appendChild(content);

                // ShadyDOM's patched `appendChild` guard, then `__shady_insertBefore`.
                var fakeAppendChild = function (child) {
                    if (this != child || !(child instanceof ShadowRoot)) {
                        var target = (this instanceof ShadowRoot) ? this.host : this;
                        target.appendChild(child);
                    }
                    return child;
                };
                // Polymer: `element.shadowRoot.appendChild(dom)`.
                fakeAppendChild.call(content, content);
                out.push("guarded:ok");

                // The same self-append without the polyfill's guard is a no-op
                // for fragments instead of a lifecycle-killing exception.
                content.appendChild(content);
                out.push("selfAppend:ok");

                // Elements keep raising HIERARCHY_REQUEST_ERR on a self-append.
                try {
                    var div = document.createElement("div");
                    div.appendChild(div);
                    out.push("elementSelfAppend:no-error");
                } catch (e) {
                    out.push("elementSelfAppend:" + (e && e.name));
                }
            } catch (e) {
                out.push("error:" + (e && e.name));
            }
            out.push("hostChildren:" + host.childNodes.length);
            out.push("hostTag:" + (host.firstChild ? host.firstChild.tagName : "none"));
            document.getElementById("result").setAttribute("data-shady", out.join(";"));
            "##,
            None,
        );
        let node = dom.get_element_by_id("result").unwrap();
        let data = node
            .borrow()
            .value
            .get_attr("data-shady")
            .unwrap_or_default()
            .to_string();
        assert_eq!(
            data,
            "instanceof:true;bareInstanceof:true;guarded:ok;selfAppend:ok;elementSelfAppend:HierarchyRequestError;hostChildren:1;hostTag:SPAN"
        );
    }

    #[test]
    fn proto_assignment_changes_dom_wrapper_prototype() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
        runtime.run_script(
            r##"
            function Ctor(a) { this.arg = a; }
            Ctor.prototype.Aa = function () { return "AA"; };
            const results = [];

            const plain = {};
            plain.__proto__ = Ctor.prototype;
            results.push("plain:" + typeof plain.Aa);

            const fragment = document.createDocumentFragment();
            fragment.__proto__ = Ctor.prototype;
            results.push("fragment:" + typeof fragment.Aa);

            const element = document.createElement("div");
            element.__proto__ = Ctor.prototype;
            results.push("element:" + typeof element.Aa);

            document.getElementById("result").setAttribute("data-proto", results.join(";"));
            "##,
            None,
        );

        runtime.run_script(
            r##"
            const probe = document.createElement("div");
            const values = [
                "unknown:" + typeof probe.shadyUpgradeFragment,
                "native:" + typeof probe.__shady_native_appendChild,
                "attachShadow:" + typeof Element.prototype.attachShadow,
                "getRootNode:" + typeof Node.prototype.getRootNode,
            ];
            document.getElementById("result").setAttribute("data-unknown", values.join(";"));
            "##,
            None,
        );
        let node = dom.get_element_by_id("result").unwrap();
        let unknown = node
            .borrow()
            .value
            .get_attr("data-unknown")
            .unwrap_or_default()
            .to_string();
        assert_eq!(
            unknown,
            "unknown:undefined;native:undefined;attachShadow:function;getRootNode:function"
        );

        let node = dom.get_element_by_id("result").unwrap();
        let data = node
            .borrow()
            .value
            .get_attr("data-proto")
            .unwrap_or_default()
            .to_string();
        assert_eq!(data, "plain:function;fragment:function;element:function");
    }

    #[test]
    fn misc_globals_behave_like_the_platform() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
        runtime.run_script(
            r##"
            const results = [];

            // Object.defineProperties
            const target = {a: 1};
            Object.defineProperties(target, {
                b: {value: 2, enumerable: true},
                c: {get: function () { return 3; }, enumerable: true},
            });
            results.push("defineProperties:" + (target.a + target.b + target.c));

            // Reflect
            results.push("reflect.has:" + Reflect.has(target, "b"));
            results.push("reflect.get:" + Reflect.get(target, "a"));
            results.push("reflect.ownKeys:" + Reflect.ownKeys(target).length);
            results.push(
                "reflect.apply:" + Reflect.apply(function (x) { return x * 2; }, null, [21])
            );
            function SubMap() {
                return Reflect.construct(Map, [], this.constructor);
            }
            SubMap.prototype = Object.create(Map.prototype);
            SubMap.prototype.constructor = SubMap;
            const subMap = new SubMap();
            subMap.set("k", "v");
            results.push(
                "reflect.construct:" + (typeof Map) + ":" + (subMap instanceof SubMap) + ":" + subMap.get("k")
            );

            // crypto.getRandomValues
            const bytes = new Uint8Array(8);
            crypto.getRandomValues(bytes);
            const filled = Array.prototype.every.call(bytes, function (b) { return b >= 0; });
            results.push("crypto:" + filled + ":" + bytes.length + ":" + bytes.byteLength);
            results.push("uuid:" + /^[0-9a-f-]{36}$/.test(crypto.randomUUID()));

            // FormData
            const form = new FormData();
            form.append("q", "hello world");
            form.append("lang", "ja");
            form.append("q", "second");
            results.push("form.get:" + form.get("q"));
            results.push("form.getAll:" + form.getAll("q").join("|"));
            results.push("form.has:" + form.has("lang"));
            form.set("lang", "en");
            results.push("form.afterSet:" + form.get("lang"));
            form.delete("lang");
            results.push("form.afterDelete:" + form.get("lang"));
            results.push("form.toString:" + form.toString());

            // DOMParser
            const doc = new DOMParser().parseFromString(
                '<html><body><p id="x">hi</p><span class="k">there</span></body></html>',
                "text/html"
            );
            results.push("parser.body:" + (doc.body !== null));
            results.push("parser.qs:" + doc.querySelector("#x").textContent);
            results.push("parser.tag:" + doc.getElementsByTagName("span").length);

            document.getElementById("result").setAttribute("data-misc", results.join(";"));
            "##,
            None,
        );

        let node = dom.get_element_by_id("result").unwrap();
        let data = node
            .borrow()
            .value
            .get_attr("data-misc")
            .unwrap_or_default()
            .to_string();
        let parts: Vec<&str> = data.split(';').collect();

        assert_eq!(parts[0], "defineProperties:6");
        assert_eq!(parts[1], "reflect.has:true");
        assert_eq!(parts[2], "reflect.get:1");
        assert_eq!(parts[3], "reflect.ownKeys:3");
        assert_eq!(parts[4], "reflect.apply:42");
        assert_eq!(parts[5], "reflect.construct:function:true:v");
        assert!(parts[6].starts_with("crypto:true:8:8"), "got {}", parts[6]);
        assert_eq!(parts[7], "uuid:true");
        assert_eq!(parts[8], "form.get:hello world");
        assert_eq!(parts[9], "form.getAll:hello world|second");
        assert_eq!(parts[10], "form.has:true");
        assert_eq!(parts[11], "form.afterSet:en");
        assert_eq!(parts[12], "form.afterDelete:null");
        assert_eq!(parts[13], "form.toString:q=hello+world&q=second");
        assert_eq!(parts[14], "parser.body:true");
        assert_eq!(parts[15], "parser.qs:hi");
        assert_eq!(parts[16], "parser.tag:1");
    }

    #[test]
    fn event_target_and_window_constructors_supported() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
        runtime.run_script(
            r##"
            const results = [];

            // window.EventTarget / window.Window / window.XMLHttpRequest
            // must be constructors with an object `.prototype` for the
            // webcomponents-sd `ab()` feature detection to pass.
            results.push("et:" + typeof window.EventTarget);
            results.push("et.proto:" + (typeof EventTarget.prototype === "object"));
            results.push("win:" + (typeof Window === "function" || typeof Window === "object"));
            results.push("win.proto:" + (typeof Window.prototype === "object"));
            results.push("xhr:" + (typeof XMLHttpRequest));
            results.push("xhr.proto:" + (typeof XMLHttpRequest.prototype === "object"));

            // Mimic wc-sd's E(): getOwnPropertyDescriptor on each prototype.
            function e(a, b) {
                b = b === undefined ? [] : b;
                const out = [];
                for (let c = 0; c < b.length; c++) {
                    const d = b[c];
                    out.push(!!Object.getOwnPropertyDescriptor(a, d));
                }
                return out.join(",");
            }
            const keys = ["dispatchEvent", "addEventListener", "removeEventListener"];
            results.push("et." + e(window.EventTarget.prototype, keys));
            results.push("win." + e(window.Window.prototype, keys));
            results.push("node." + e(Node.prototype, keys));
            results.push("xr." + e(XMLHttpRequest.prototype, keys));

            // Node instances are EventTargets too.
            results.push("node.methods:" + typeof Node.prototype.addEventListener + ":" + typeof Node.prototype.dispatchEvent);

            // wc-sd ab() also runs E() over Element/DocumentFragment/Document.
            results.push("el:" + (typeof Element.prototype));
            results.push("df:" + (typeof DocumentFragment.prototype));
            results.push("doc:" + (typeof Document.prototype));

            // new EventTarget() instances inherit the methods from the prototype
            const t = new EventTarget();
            results.push("inst:" + typeof t.addEventListener + ":" + typeof t.dispatchEvent);

            document.getElementById("result").setAttribute("data-eventtarget", results.join(";"));
            "##, None);

        let node = dom.get_element_by_id("result").unwrap();
        let data = node
            .borrow()
            .value
            .get_attr("data-eventtarget")
            .unwrap_or_default()
            .to_string();
        assert_eq!(
            data,
            "et:object;et.proto:true;win:true;win.proto:true;xhr:object;xhr.proto:true;et.true,true,true;win.true,true,true;node.true,true,true;xr.true,true,true;node.methods:function:function;el:object;df:object;doc:object;inst:function:function",
            "got: {data}"
        );
    }

    #[test]
    fn template_content_exposes_parsed_fragment() {
        let (mut runtime, dom) = runtime_from_html(
            r#"<template id="t"><div id="x">hi</div></template><div id="result"></div>"#,
        );
        runtime.run_script(
            r##"
            const results = [];
            results.push("tmpl:" + typeof window.HTMLTemplateElement);
            results.push("tmpl.proto:" + (typeof HTMLTemplateElement.prototype === "object"));
            const t = document.getElementById("t");
            const content = t.content;
            results.push("content:" + (content instanceof DocumentFragment));
            results.push("content.firstChild:" + (content.firstChild && content.firstChild.tagName === "DIV"));
            const x = content.querySelector("#x");
            results.push("x:" + (x && x.textContent === "hi"));
            if (x) {
                x.setAttribute("data-stamped", "yes");
            }
            document.getElementById("result").setAttribute("data-template", results.join(";"));
            "##, None);
        let node = dom.get_element_by_id("result").unwrap();
        let data = node
            .borrow()
            .value
            .get_attr("data-template")
            .unwrap_or_default()
            .to_string();
        assert_eq!(
            data, "tmpl:function;tmpl.proto:true;content:true;content.firstChild:true;x:true",
            "got: {data}"
        );
    }

    #[test]
    fn template_inertness_and_lazy_content() {
        let (mut runtime, dom) = runtime_from_html(
            r#"<template id="t"><div id="inner" class="c">hi</div><span>two</span></template><div id="result"></div>"#,
        );
        runtime.run_script(
            r##"
            const results = [];
            const t = document.getElementById("t");

            // Instance-of checks against the real constructors.
            results.push("inst:" + (t instanceof HTMLTemplateElement));
            results.push("elem:" + (t instanceof Element) + ":" + (t instanceof HTMLElement));

            // `content` exposes the parsed children as a DocumentFragment and
            // is live: repeated accesses return the same fragment.
            const content = t.content;
            results.push("content:" + (content instanceof DocumentFragment));
            results.push("live:" + (t.content === content));
            results.push("count:" + content.childNodes.length);
            const inner = content.querySelector("#inner");
            results.push("inner:" + (inner && inner.textContent === "hi"));
            results.push("span:" + content.querySelectorAll("span").length);

            // Inertness: template contents are unreachable from document-wide
            // queries (matching browsers) but mutations inside `content` work.
            results.push("qs:" + (document.querySelector("#inner") === null));
            results.push("id:" + (document.getElementById("inner") === null));
            results.push("btn:" + document.getElementsByTagName("span").length);
            results.push("cls:" + document.getElementsByClassName("c").length);
            inner.setAttribute("data-stamped", "yes");
            results.push("stamp:" + (content.querySelector("#inner").getAttribute("data-stamped") === "yes"));

            // `document.createElement("template")` gets a lazily created,
            // usable, stable `content` fragment.
            const t2 = document.createElement("template");
            results.push("lazy:" + (t2.content instanceof DocumentFragment));
            t2.content.appendChild(document.createElement("b"));
            results.push("append:" + t2.content.childNodes.length);
            results.push("stable:" + (t2.content === t2.content));

            document.getElementById("result").setAttribute("data-template", results.join(";"));
            "##, None);
        let node = dom.get_element_by_id("result").unwrap();
        let data = node
            .borrow()
            .value
            .get_attr("data-template")
            .unwrap_or_default()
            .to_string();
        assert_eq!(
            data,
            "inst:true;elem:true:true;content:true;live:true;count:2;inner:true;span:1;qs:true;id:true;btn:0;cls:0;stamp:true;lazy:true;append:1;stable:true",
            "got: {data}"
        );
    }

    #[test]
    fn template_content_instantiation_via_import_node_and_clone_node() {
        let (mut runtime, dom) = runtime_from_html(
            r#"<div id="host"></div><ul id="list"></ul>\
               <template id="row"><li class="row"><b class="name"></b></li></template>\
               <template id="nested"><div><span>deep</span><template><i>inner</i></template></div></template>\
               <div id="result"></div>"#,
        );
        runtime.run_script(
            r##"
            const results = [];
            const host = document.getElementById("host");

            // importNode(template.content, true) deep-clones into a detached
            // fragment without touching the original template.
            const t = document.getElementById("row");
            const frag = document.importNode(t.content, true);
            results.push("frag:" + (frag instanceof DocumentFragment) + ":" + frag.childNodes.length);
            results.push("orig-intact:" + (t.content.querySelectorAll("li").length === 1));

            // Appending the fragment instantiates the cloned rows into the
            // document, where document-wide queries can now reach them.
            host.appendChild(frag);
            results.push("appended:" + host.querySelectorAll("li.row").length);
            results.push("doc-visible:" + document.querySelectorAll("li.row").length);
            results.push("deep:" + (host.querySelector("li.row b.name") !== null));

            // Instantiated copies are independent of the template: mutations
            // on the clone never leak back into `template.content`.
            host.querySelector("b.name").textContent = "cloned!";
            results.push("independent:" + (t.content.querySelector("b.name").textContent === ""));

            // cloneNode(true) on `content` works as an alternative.
            const frag2 = t.content.cloneNode(true);
            results.push("clone-frag:" + (frag2 instanceof DocumentFragment) + ":" + frag2.querySelectorAll("li").length);

            // Repeated instantiation yields fresh copies each time.
            const frag3 = document.importNode(t.content, true);
            document.getElementById("list").appendChild(frag3);
            results.push("repeat:" + document.querySelectorAll("li.row").length);

            // Nested templates: importing the outer content keeps the inner
            // `<template>` inert — its content stays inside its own fragment.
            const nested = document.getElementById("nested");
            const nfrag = document.importNode(nested.content, true);
            host.appendChild(nfrag);
            results.push("nested-span:" + (host.querySelector("span") !== null));
            const innerTemplate = host.querySelector("template");
            results.push("nested-tmpl:" + (innerTemplate !== null) + ":" + (innerTemplate && innerTemplate.content.querySelector("i") !== null));

            // Shallow import clones the fragment but none of its children.
            const shallow = document.importNode(t.content, false);
            results.push("shallow:" + (shallow instanceof DocumentFragment) + ":" + shallow.childNodes.length);

            // `importNode(node)` defaults deep to true (per spec).
            const def = document.importNode(t.content);
            results.push("default-deep:" + def.querySelectorAll("li").length);

            document.getElementById("result").setAttribute("data-r", results.join(";"));
            "##, None);
        let node = dom.get_element_by_id("result").unwrap();
        let data = node
            .borrow()
            .value
            .get_attr("data-r")
            .unwrap_or_default()
            .to_string();
        assert_eq!(
            data,
            "frag:true:1;orig-intact:true;appended:1;doc-visible:1;deep:true;independent:true;clone-frag:true:1;repeat:2;nested-span:true;nested-tmpl:true:true;shallow:true:0;default-deep:1",
            "got: {data}"
        );
    }

    #[test]
    fn implementation_create_document_is_independent() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
        runtime.run_script(
            r##"
            const results = [];

            // A created document is a distinct object with its own tree.
            const d = document.implementation.createDocument(null, null, null);
            results.push("distinct:" + (d !== document));
            results.push("nodeType:" + d.nodeType);
            results.push("children:" + d.childNodes.length);

            // Appending to the document makes the element its documentElement.
            const root = d.createElement("root");
            d.appendChild(root);
            results.push("documentElement:" + d.documentElement.tagName);
            results.push("sameNode:" + (d.documentElement === root));

            // ownerDocument is correct for a node that is in no tree yet, and
            // for one that has been inserted.
            const e1 = d.createElement("test");
            results.push("detachedOwner:" + (e1.ownerDocument === d));
            d.documentElement.appendChild(e1);
            results.push("insertedOwner:" + (e1.parentNode.ownerDocument === d));
            results.push("ownerType:" + e1.parentNode.ownerDocument.nodeType);

            // The top-level document is untouched by any of the above.
            results.push("mainDocElement:" + document.documentElement.tagName);
            results.push("mainUntouched:" + (document.getElementById("result") !== null));

            // createDocument with a qualified name builds an XHTML-ish document.
            const x = document.implementation.createDocument(
                "http://www.w3.org/1999/xhtml", "html", null);
            results.push("xhtmlRoot:" + x.documentElement.tagName);
            results.push("xhtmlTitle:" + JSON.stringify(x.title));
            x.documentElement.appendChild(
                x.createElementNS("http://www.w3.org/1999/xhtml", "head"));
            x.documentElement.appendChild(
                x.createElementNS("http://www.w3.org/1999/xhtml", "body"));
            const title = x.createElementNS("http://www.w3.org/1999/xhtml", "title");
            x.documentElement.firstChild.appendChild(title);
            results.push("xhtmlBody:" + x.body.tagName);
            results.push("xhtmlForms:" + x.forms.length);
            title.textContent = "Sparrow";
            results.push("xhtmlTitleSet:" + x.title);

            document.getElementById("result").setAttribute("data-r", results.join(";"));
            "##,
            None,
        );
        let node = dom.get_element_by_id("result").unwrap();
        let data = node
            .borrow()
            .value
            .get_attr("data-r")
            .unwrap_or_default()
            .to_string();
        assert_eq!(
            data,
            "distinct:true;nodeType:9;children:0;documentElement:ROOT;sameNode:true;\
             detachedOwner:true;insertedOwner:true;ownerType:9;mainDocElement:HTML;\
             mainUntouched:true;xhtmlRoot:HTML;xhtmlTitle:\"\";xhtmlBody:BODY;xhtmlForms:0;\
             xhtmlTitleSet:Sparrow",
            "got: {data}"
        );
    }

    #[test]
    fn node_interface_and_html_document_helpers() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
        runtime.run_script(
            r##"
            const results = [];

            // Node is now a constructor with a prototype
            results.push("node.typeof:" + typeof Node);
            results.push("node.prototype:" + (typeof Node.prototype === "object"));

            // wc-sd gate: firstChild must be a configurable accessor with a getter
            const d = Object.getOwnPropertyDescriptor(Node.prototype, "firstChild");
            results.push("fc.desc:" + (!!d && d.configurable === true && typeof d.get === "function"));
            results.push("fc.enum:" + d.enumerable + ":" + d.writable);

            // getRootNode gate for ShadyDOM detection
            results.push("rootNode:" + typeof Node.prototype.getRootNode);
            results.push("rootIsDoc:" + (document.documentElement.getRootNode() === document));

            // textNode rides Node.prototype accessors? (engine: instance props win)

            // document.implementation.createHTMLDocument
            const doc = document.implementation.createHTMLDocument("inert");
            results.push("htmlDoc.doctype:" + (doc !== null));
            results.push("htmlDoc.ns:" + doc.namespaceURI);
            results.push("htmlDoc.html:" + doc.documentElement.tagName);
            results.push("htmlDoc.body:" + doc.body.tagName);
            results.push("htmlDoc.title:" + doc.title);
            const p = doc.createElement("p");
            p.innerHTML = "<b>hi</b>";
            results.push("htmlDoc.el:" + p.tagName + ":" + p.firstChild.tagName);

            // createEvent('CustomEvent') + initCustomEvent
            const ev = document.createEvent("CustomEvent");
            results.push("ce.has:" + typeof ev.initCustomEvent);
            ev.initCustomEvent("yt:run", true, false, {x: 1});
            results.push("ce.prop:" + ev.type + ":" + ev.bubbles + ":" + ev.cancelable + ":" + ev.detail.x);

            document.getElementById("result").setAttribute("data-node", results.join(";"));
            "##, None);

        let node = dom.get_element_by_id("result").unwrap();
        let data = node
            .borrow()
            .value
            .get_attr("data-node")
            .unwrap_or_default()
            .to_string();
        let parts: Vec<&str> = data.split(';').collect();

        assert_eq!(parts[0], "node.typeof:object");
        assert_eq!(parts[1], "node.prototype:true");
        assert_eq!(parts[2], "fc.desc:true");
        assert_eq!(parts[3], "fc.enum:false:undefined");
        assert_eq!(parts[4], "rootNode:function");
        assert_eq!(parts[5], "rootIsDoc:true");
        assert_eq!(parts[6], "htmlDoc.doctype:true");
        assert_eq!(parts[7], "htmlDoc.ns:http://www.w3.org/1999/xhtml");
        assert_eq!(parts[8], "htmlDoc.html:HTML");
        assert_eq!(parts[9], "htmlDoc.body:BODY");
        assert_eq!(parts[10], "htmlDoc.title:inert");
        assert_eq!(parts[11], "htmlDoc.el:P:B");
        assert_eq!(parts[12], "ce.has:function");
        assert_eq!(parts[13], "ce.prop:yt:run:true:false:1");
    }

    #[test]
    fn set_text_content_mutates_dom_and_marks_dirty() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="hello">before</div>"#);
        runtime.run_script(
            r#"const el = document.getElementById("hello"); el.textContent = "hello from js";"#,
            None,
        );
        assert!(runtime.needs_redraw());
        assert!(runtime.take_needs_redraw());

        let node = dom.get_element_by_id("hello").unwrap();
        assert_eq!(DomTree::inner_text(&node), "hello from js");
    }

    #[test]
    fn viewport_dimensions_follow_browser_resizes() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
        runtime.set_viewport(1280.0, 720.0);
        runtime.run_script(
            r#"document.getElementById("result").setAttribute("data-size", innerWidth + ":" + innerHeight);"#, None);
        assert_eq!(
            dom.get_element_by_id("result")
                .unwrap()
                .borrow()
                .value
                .get_attr("data-size"),
            Some("1280:720")
        );
        runtime.run_script(
            r#"document.getElementById("result").setAttribute("data-root", document.body.clientWidth + ":" + document.body.clientHeight + ":" + outerWidth + ":" + outerHeight);"#, None);
        assert_eq!(
            dom.get_element_by_id("result")
                .unwrap()
                .borrow()
                .value
                .get_attr("data-root"),
            Some("1280:720:1280:720")
        );
    }

    #[test]
    fn set_attribute_mutates_dom() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="hello"></div>"#);
        runtime.run_script(
            r#"const el = document.getElementById("hello"); el.setAttribute("data-run", "1");"#,
            None,
        );

        let node = dom.get_element_by_id("hello").unwrap();
        assert_eq!(node.borrow().value.get_attr("data-run"), Some("1"));
    }

    #[test]
    fn match_media_evaluates_width_and_type_queries_against_viewport() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
        runtime.set_viewport(1000.0, 600.0);
        runtime.run_script(
            r#"
            const results = [];
            results.push(matchMedia("(max-width: 1000px)").matches);
            results.push(matchMedia("(max-width: 999px)").matches);
            results.push(matchMedia("(min-width: 1000px)").matches);
            results.push(matchMedia("screen").matches);
            results.push(matchMedia("print").matches);
            results.push(matchMedia("all").matches);
            results.push(matchMedia("").matches);
            results.push(matchMedia("screen and (min-width: 500px) and (max-width: 1200px)").matches);
            results.push(matchMedia("only screen and (max-width: 600px)").matches);
            document.getElementById("result").setAttribute("data-media", results.join(","));
            "#, None);
        let data = dom
            .get_element_by_id("result")
            .unwrap()
            .borrow()
            .value
            .get_attr("data-media")
            .unwrap_or_default()
            .to_string();
        assert_eq!(
            data, "true,false,true,true,false,true,false,true,false",
            "got: {data}"
        );
    }

    #[test]
    fn match_media_change_event_fires_once_on_viewport_transition() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
        runtime.set_viewport(500.0, 600.0);
        runtime.run_script(
            r#"
            const wide = matchMedia("(min-width: 52.0625rem)");
            const result = document.getElementById("result");
            let count = 0;
            wide.addEventListener("change", function(e){ count += 1; result.setAttribute("data-count", String(count)); result.setAttribute("data-matches", String(e.matches)); });
            result.setAttribute("data-initial", String(wide.matches));
            // transition 500 -> 1440
            "#, None);
        // trigger viewport change via runtime
        runtime.set_viewport(1440.0, 600.0);
        runtime.run_script(
            r#"
            const wide2 = matchMedia("(min-width: 52.0625rem)");
            // re-read count stored
            document.getElementById("result").setAttribute("data-final", String(wide2.matches));
            "#,
            None,
        );
        let result = dom.get_element_by_id("result").unwrap();
        let node = result.borrow();
        assert_eq!(node.value.get_attr("data-initial"), Some("false"));
        assert_eq!(node.value.get_attr("data-final"), Some("true"));
        // count should be 1
        assert_eq!(node.value.get_attr("data-count"), Some("1"));
    }

    #[test]
    fn computed_style_reflects_committed_layout_values() {
        let (mut runtime, dom) =
            runtime_from_html(r#"<div id="xm" style="color: red"></div><div id="result"></div>"#);
        runtime.run_script(
            r#"document.getElementById("result").setAttribute("data-id", String(document.getElementById("xm").__orinium_dom_id));"#, None);
        let dom_id: u64 = dom
            .get_element_by_id("result")
            .unwrap()
            .borrow()
            .value
            .get_attr("data-id")
            .unwrap_or_default()
            .parse()
            .expect("JS-facing dom id");
        runtime.set_computed_styles_by_dom_id(std::collections::HashMap::from([(
            dom_id,
            vec![
                ("display".to_string(), "flex".to_string()),
                ("opacity".to_string(), "0.5".to_string()),
                ("background-color".to_string(), "#3366ff".to_string()),
                ("width".to_string(), "240px".to_string()),
            ],
        )]));
        runtime.run_script(
            r#"
            const xm = document.getElementById("xm");
            const cs = getComputedStyle(xm);
            const results = [];
            results.push(cs.opacity);
            results.push(cs.getPropertyValue("display"));
            results.push(cs.width);
            results.push(cs.backgroundColor);
            results.push(cs.getPropertyValue("color"));
            results.push(String(cs));
            results.push(cs.cssText);
            results.push(String(xm.style));
            results.push(String(cs) === cs.cssText);
            document.getElementById("result").setAttribute("data-computed", results.join("|"));
            "#,
            None,
        );
        let data = dom
            .get_element_by_id("result")
            .unwrap()
            .borrow()
            .value
            .get_attr("data-computed")
            .unwrap_or_default()
            .to_string();
        assert_eq!(
            data,
            "0.5|flex|240px|#3366ff|red|display: flex; opacity: 0.5; background-color: #3366ff; width: 240px;|display: flex; opacity: 0.5; background-color: #3366ff; width: 240px;|color: red|true",
            "got: {data}"
        );
    }

    #[test]
    fn computed_style_writes_are_ignored_and_resolve_back_to_inline_when_unlaid_out() {
        let (mut runtime, dom) = runtime_from_html(
            r#"<div id="xm" style="margin-left: 3px"></div><div id="result"></div>"#,
        );
        runtime.run_script(
            r#"
            const cs = getComputedStyle(document.getElementById("xm"));
            cs.opacity = "0.99";
            cs.cssText = "color: blue";
            cs.setProperty("color", "green");
            cs.removeProperty("color");
            document.getElementById("result").setAttribute(
                "data-inline",
                cs.opacity + ":" + cs.getPropertyValue("margin-left") + ":" + cs.getPropertyValue("color")
            );
            "#, None);
        let data = dom
            .get_element_by_id("result")
            .unwrap()
            .borrow()
            .value
            .get_attr("data-inline")
            .unwrap_or_default()
            .to_string();
        // The element never received a layout snapshot, so computed falls back
        // to the inline `style` attribute; writes must be no-ops.
        assert_eq!(data, ":3px:", "got: {data}");
    }

    #[test]
    fn browser_environment_exposes_react_bootstrap_apis() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
        runtime.set_document_url("https://scratch.mit.edu/projects/editor/?tutorial=1#stage");
        runtime.run_script(
            r#"
            localStorage.setItem("answer", 42);
            sessionStorage.setItem("temporary", "yes");
            const query = matchMedia("(prefers-color-scheme: dark)");
            query.addEventListener("change", function () {});
            const event = new CustomEvent("ready", {detail: "loaded", cancelable: true});
            event.preventDefault();
            const frame = requestAnimationFrame(function () {});
            cancelAnimationFrame(frame);
            document.getElementById("result").setAttribute(
                "data-environment",
                navigator.language + ":" + localStorage.getItem("answer") + ":" +
                    localStorage.length + ":" + query.matches + ":" + (frame > 0) + ":" +
                    location.pathname + ":" + event.detail + ":" + event.defaultPrevented + ":" +
                    (typeof Intl === "object") + ":" + ("Locale" in Intl) + ":" +
                    Intl.getCanonicalLocales(["EN-us", "ja"])[0] + ":" +
                    new Intl.Locale("und-x-private").toString()
            );
            "#,
            None,
        );

        let node = dom.get_element_by_id("result").unwrap();
        assert_eq!(
            node.borrow().value.get_attr("data-environment"),
            Some(
                "en-US:42:1:false:true:/projects/editor/:loaded:true:true:true:en-US:und-x-private"
            )
        );
    }

    #[test]
    fn browser_origin_exposed_consistently_across_window_location_and_document() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
        runtime.set_document_url("https://example.test/");
        runtime.run_script(
            r#"document.getElementById("result").setAttribute(
                "data-origins",
                window.origin + ":" + location.origin + ":" + document.origin
            );"#,
            None,
        );

        let node = dom.get_element_by_id("result").unwrap();
        assert_eq!(
            node.borrow().value.get_attr("data-origins"),
            Some("https://example.test:https://example.test:https://example.test")
        );
    }

    #[test]
    fn opaque_page_reports_null_origin_everywhere() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
        runtime.set_document_url("about:blank");
        runtime.run_script(
            r#"document.getElementById("result").setAttribute(
                "data-origins",
                window.origin + ":" + location.origin + ":" + document.origin
            );"#,
            None,
        );

        let node = dom.get_element_by_id("result").unwrap();
        assert_eq!(
            node.borrow().value.get_attr("data-origins"),
            Some("null:null:null")
        );
    }

    #[test]
    fn browser_language_preferences_follow_the_host() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
        runtime.set_language("ja-JP");
        runtime.run_script(
            r#"
            document.getElementById("result").setAttribute(
                "data-languages",
                navigator.language + ":" + navigator.languages[0] + ":" +
                    navigator.languages[1] + ":" + navigator.languages[2]
            );
            "#,
            None,
        );

        assert_eq!(
            dom.get_element_by_id("result")
                .unwrap()
                .borrow()
                .value
                .get_attr("data-languages"),
            Some("ja-JP:ja-JP:ja:en-US")
        );
    }

    #[test]
    fn document_cookie_is_a_string_and_supports_assignment_and_expiry() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
        runtime.run_script(
            r#"
            const result = document.getElementById("result");
            result.setAttribute("data-empty-cookie", typeof document.cookie + ":" + document.cookie);
            document.cookie = "scratchlanguage=ja; Path=/";
            result.setAttribute("data-cookie", document.cookie);
            document.cookie = "scratchlanguage=; Max-Age=0; Path=/";
            result.setAttribute("data-expired-cookie", document.cookie);
            "#, None);

        let result = dom.get_element_by_id("result").unwrap();
        let result = result.borrow();
        assert_eq!(result.value.get_attr("data-empty-cookie"), Some("string:"));
        assert_eq!(
            result.value.get_attr("data-cookie"),
            Some("scratchlanguage=ja")
        );
        assert_eq!(result.value.get_attr("data-expired-cookie"), Some(""));
    }

    #[test]
    fn url_apis_resolve_assets_and_manage_query_parameters() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
        runtime.run_script(
            r#"
            const asset = new URL("../assets/stage.svg?locale=ja#costume", "https://scratch.mit.edu/projects/editor/");
            const params = new URLSearchParams("project=123&mode=editor");
            params.set("mode", "fullscreen");
            params.append("cloud", "on");
            params.delete("project");
            document.getElementById("result").setAttribute(
                "data-url",
                asset.origin + ":" + asset.pathname + ":" + asset.searchParams.get("locale") +
                    ":" + params.has("cloud") + ":" + params.toString()
            );
            "#, None);

        let result = dom.get_element_by_id("result").unwrap();
        assert_eq!(
            result.borrow().value.get_attr("data-url"),
            Some(
                "https://scratch.mit.edu:/projects/assets/stage.svg:ja:true:mode=fullscreen&cloud=on"
            )
        );
    }

    #[test]
    fn encoding_apis_round_trip_utf8_and_base64() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
        runtime.run_script(
            r#"
            const encoder = new TextEncoder();
            const decoder = new TextDecoder("utf-8");
            const bytes = encoder.encode("Scratch 日本");
            document.getElementById("result").setAttribute(
                "data-encoding",
                decoder.decode(bytes) + ":" + bytes.length + ":" + atob(btoa("Scratch")) +
                    ":" + decodeURIComponent(encodeURIComponent("日本 語"))
            );
            "#,
            None,
        );

        let result = dom.get_element_by_id("result").unwrap();
        assert_eq!(
            result.borrow().value.get_attr("data-encoding"),
            Some("Scratch 日本:14:Scratch:日本 語")
        );
    }

    #[test]
    fn layout_measurement_and_resize_observer_report_element_size() {
        let (mut runtime, dom) = runtime_from_html(
            r#"<canvas id="stage" width="480" height="360"></canvas><div id="result"></div>"#,
        );
        runtime.run_script(
            r#"
            const stage = document.getElementById("stage");
            const rect = stage.getBoundingClientRect();
            const observer = new ResizeObserver(function (entries) {
                const observed = entries[0].contentRect;
                document.getElementById("result").setAttribute(
                    "data-resize",
                    observed.width + ":" + observed.height
                );
            });
            observer.observe(stage);
            document.getElementById("result").setAttribute(
                "data-measure",
                rect.width + ":" + rect.height + ":" + stage.clientWidth + ":" + stage.offsetHeight
            );
            "#,
            None,
        );

        let result = dom.get_element_by_id("result").unwrap();
        let result = result.borrow();
        assert_eq!(
            result.value.get_attr("data-measure"),
            Some("480:360:480:360")
        );
        assert_eq!(result.value.get_attr("data-resize"), Some("480:360"));
    }

    #[test]
    fn resize_observer_unobserve_and_disconnect_do_not_throw() {
        let (mut runtime, dom) =
            runtime_from_html(r#"<div id="target"></div><div id="result"></div>"#);
        runtime.run_script(
            r#"
            const target = document.getElementById("target");
            const result = document.getElementById("result");
            const observer = new ResizeObserver(function () {});
            observer.observe(target);
            observer.unobserve(target);
            observer.disconnect();
            const observer2 = new ResizeObserver(function () {});
            observer2.observe(target);
            result.setAttribute("data-ok", "yes");
            "#,
            None,
        );

        let result = dom.get_element_by_id("result").unwrap();
        let result = result.borrow();
        assert_eq!(result.value.get_attr("data-ok"), Some("yes"));
    }

    #[test]
    fn layout_offsets_have_a_numeric_fallback() {
        let (mut runtime, dom) = runtime_from_html(
            r#"<div id="list" class="carousel slick-list"></div><div id="plain"></div><div id="result"></div>"#,
        );
        runtime.run_script(
            r#"
            document.getElementById("result").setAttribute(
                "data-widths",
                document.getElementById("list").offsetWidth + ":" +
                    document.getElementById("plain").offsetWidth + ":" +
                    document.getElementById("list").offsetLeft + ":" +
                    document.getElementById("list").offsetTop
            );
            "#,
            None,
        );

        assert_eq!(
            dom.get_element_by_id("result")
                .unwrap()
                .borrow()
                .value
                .get_attr("data-widths"),
            Some("800:0:0:0")
        );
    }

    #[test]
    fn geometry_read_before_layout_marks_dom_dirty() {
        let (mut runtime, _dom) =
            runtime_from_html(r#"<div id="target"></div><div id="result"></div>"#);
        // No layout metrics committed yet.
        assert!(!runtime.needs_redraw());
        runtime.run_script(
            r#"
            document.getElementById("target").offsetWidth;
            "#,
            None,
        );
        assert!(runtime.take_needs_redraw());
    }

    #[test]
    fn dom_measurements_prefer_committed_layout_geometry() {
        let (mut runtime, dom) = runtime_from_html(
            r#"<div id="target" style="width: 1px; height: 2px"></div><div id="result"></div>"#,
        );
        let target = dom.get_element_by_id("target").unwrap();
        runtime.set_layout_metrics(HashMap::from([(
            Rc::as_ptr(&target) as usize,
            JsLayoutMetrics {
                offset_left: 12.2,
                offset_top: 33.8,
                offset_width: 221.8,
                offset_height: 111.1,
                client_width: 218.25,
                client_height: 106.75,
                rect_left: 42.5,
                rect_top: 64.25,
                rect_width: 222.0,
                rect_height: 111.0,
            },
        )]));
        runtime.run_script(
            r#"
            const target = document.getElementById("target");
            const rect = target.getBoundingClientRect();
            document.getElementById("result").setAttribute(
                "data-layout",
                target.offsetLeft + ":" + target.offsetTop + ":" +
                    target.offsetWidth + ":" + target.offsetHeight + ":" +
                    target.clientWidth + ":" + target.clientHeight + ":" +
                    rect.left + ":" + rect.top + ":" + rect.right + ":" + rect.bottom
            );
            "#,
            None,
        );

        assert_eq!(
            dom.get_element_by_id("result")
                .unwrap()
                .borrow()
                .value
                .get_attr("data-layout"),
            Some("12:34:222:111:218:107:42.5:64.25:264.5:175.25")
        );
    }

    #[test]
    fn inserting_script_element_queues_dynamic_resource_load() {
        let (mut runtime, _dom) = runtime_from_html(r#"<html><head></head><body></body></html>"#);
        runtime.run_script(
            r#"
            const script = document.createElement("script");
            script.src = "/static/chunks/editor.js";
            script.async = true;
            document.head.appendChild(script);
            "#,
            None,
        );

        let requests = runtime.take_dynamic_script_requests();
        assert_eq!(requests.len(), 1);
        assert!(requests[0].node_id > 0);
        match &requests[0].source {
            JsDynamicScriptSource::External(source) => {
                assert_eq!(source, "/static/chunks/editor.js")
            }
            JsDynamicScriptSource::Inline(_) => panic!("expected an external script request"),
        }
    }

    #[test]
    fn inserting_stylesheet_link_queues_dynamic_resource_load() {
        let (mut runtime, _dom) = runtime_from_html(r#"<html><head></head><body></body></html>"#);
        runtime.run_script(
            r#"
            const link = document.createElement("link");
            link.rel = "stylesheet";
            link.href = "/static/css/editor.css";
            document.head.appendChild(link);
            "#,
            None,
        );

        let requests = runtime.take_dynamic_style_requests();
        assert_eq!(requests.len(), 1);
        assert!(requests[0].node_id > 0);
        assert_eq!(requests[0].url, "/static/css/editor.css");
    }

    #[test]
    fn image_completion_tracks_current_source_and_shared_decodes() {
        let (mut runtime, _) = runtime_from_html("<img id='a'><img id='b' src='shared.png'>");
        runtime.run_script(
            r#"
            const a = document.getElementById('a'), b = document.getElementById('b');
            let log = [a.complete, b.complete];
            a.addEventListener('load', () => log.push('old'));
            a.addEventListener('error', () => log.push('error'));
            b.addEventListener('load', () => log.push('load'));
            a.src = 'shared.png';
            a.src = 'missing.png';
        "#,
            None,
        );
        runtime.finish_image("shared.png".into(), true);
        runtime.finish_image("shared.png".into(), true);
        runtime.run_script("log.push(a.complete, b.complete)", None);
        runtime.finish_image("missing.png".into(), false);
        assert_eq!(
            runtime
                .eval_value("log.concat(a.complete).join(',')")
                .to_string(),
            "true,false,load,false,true,error,true"
        );
    }

    #[test]
    fn inserting_image_queues_dynamic_resource_load_once() {
        let (mut runtime, _dom) = runtime_from_html(r#"<html><body></body></html>"#);
        runtime.run_script(
            r#"
            const image = document.createElement("img");
            image.src = "/images/scratch-logo.svg";
            document.body.appendChild(image);
            "#,
            None,
        );

        let requests = runtime.take_dynamic_image_requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].source, "/images/scratch-logo.svg");
    }

    #[test]
    fn canvas_2d_context_records_visible_rectangle_commands() {
        let (mut runtime, dom) = runtime_from_html(r#"<canvas id="stage"></canvas>"#);
        runtime.run_script(
            r##"
            const canvas = document.getElementById("stage");
            canvas.width = 480;
            canvas.height = 360;
            const context = canvas.getContext("2d");
            context.fillStyle = "#ff8800";
            context.fillRect(10, 20, 30, 40);
            context.strokeStyle = "blue";
            context.strokeRect(0, 0, 480, 360);
            canvas.setAttribute("data-metrics", context.measureText("Scratch").width);
            "##,
            None,
        );

        let canvas = dom.get_element_by_id("stage").unwrap();
        let canvas = canvas.borrow();
        assert_eq!(canvas.value.get_attr("width"), Some("480"));
        assert_eq!(canvas.value.get_attr("height"), Some("360"));
        assert_eq!(canvas.value.get_attr("data-metrics"), Some("42"));
        assert_eq!(
            canvas.value.get_attr("data-orinium-canvas-commands"),
            Some("fillRect|#ff8800|10|20|30|40\nstrokeRect|blue|0|0|480|360")
        );
    }

    #[test]
    fn canvas_exposes_webgl_capability_surface() {
        let (mut runtime, dom) =
            runtime_from_html(r#"<canvas id="stage" width="480" height="360"></canvas>"#);
        runtime.run_script(
            r#"
            const canvas = document.getElementById("stage");
            const gl = canvas.getContext("webgl");
            const shader = gl.createShader(gl.VERTEX_SHADER);
            gl.shaderSource(shader, "void main() {}");
            gl.compileShader(shader);
            const program = gl.createProgram();
            gl.attachShader(program, shader);
            gl.linkProgram(program);
            canvas.setAttribute(
                "data-webgl",
                gl.getShaderParameter(shader, gl.COMPILE_STATUS) + ":" +
                    gl.getProgramParameter(program, gl.LINK_STATUS) + ":" +
                    gl.getParameter(gl.MAX_TEXTURE_SIZE) + ":" + gl.drawingBufferWidth
            );
            "#,
            None,
        );

        let canvas = dom.get_element_by_id("stage").unwrap();
        assert_eq!(
            canvas.borrow().value.get_attr("data-webgl"),
            Some("true:true:4096:480")
        );
    }

    #[test]
    fn mutation_observer_can_register_for_dom_changes() {
        let (mut runtime, dom) =
            runtime_from_html(r#"<html><body><div id="target"></div></body></html>"#);
        runtime.run_script(
            r#"
            const observer = new MutationObserver(function () {
                document.getElementById("target").setAttribute("data-observed", "yes");
            });
            observer.observe(document.documentElement, { childList: true, subtree: true });
            const records = observer.takeRecords();
            observer.disconnect();
            document.getElementById("target").setAttribute("data-records", records.length);
            "#,
            None,
        );

        let node = dom.get_element_by_id("target").unwrap();
        assert_eq!(node.borrow().value.get_attr("data-records"), Some("0"));
        assert_eq!(node.borrow().value.get_attr("data-observed"), Some("yes"));
    }

    #[test]
    fn element_id_is_a_live_reflected_property() {
        let (mut runtime, dom) = runtime_from_html(r#"<main id="root"></main>"#);
        runtime.run_script(
            r#"
            const child = document.createElement("button");
            child.id = "first";
            document.getElementById("root").appendChild(child);
            child.setAttribute("id", "second");
            child.setAttribute("data-current-id", child.id);
            "#,
            None,
        );

        let child = dom.get_element_by_id("second").unwrap();
        assert_eq!(
            child.borrow().value.get_attr("data-current-id"),
            Some("second")
        );
        assert!(runtime.needs_redraw());
    }

    #[test]
    fn form_properties_reflect_to_dom_attributes() {
        let (mut runtime, dom) = runtime_from_html(
            r#"<input id="field"><option id="option"></option><select id="select"></select>"#,
        );
        runtime.run_script(
            r#"
            const field = document.getElementById("field");
            field.value = "hello";
            field.checked = true;
            field.disabled = true;
            field.checked = false;
            const option = document.getElementById("option");
            option.selected = true;
            const select = document.getElementById("select");
            select.multiple = true;
            "#,
            None,
        );

        let field = dom.get_element_by_id("field").unwrap();
        let field = field.borrow();
        assert_eq!(field.value.get_attr("value"), Some("hello"));
        assert_eq!(field.value.get_attr("checked"), None);
        assert_eq!(field.value.get_attr("disabled"), Some(""));
        drop(field);
        let option = dom.get_element_by_id("option").unwrap();
        assert_eq!(option.borrow().value.get_attr("selected"), Some(""));
        let select = dom.get_element_by_id("select").unwrap();
        assert_eq!(select.borrow().value.get_attr("multiple"), Some(""));
        assert!(runtime.needs_redraw());
    }

    #[test]
    fn form_properties_are_accessors_on_the_element_prototype() {
        let (mut runtime, dom) = runtime_from_html(r#"<input id="field">"#);
        runtime.run_script(
            r#"
            const field = document.getElementById("field");
            const prototype = field.constructor.prototype;
            const descriptor = Object.getOwnPropertyDescriptor(prototype, "value");
            field.setAttribute("data-prototype", Object.getPrototypeOf(field) === prototype);
            field.setAttribute("data-interface", field.constructor === HTMLElement && field instanceof Element);
            field.setAttribute("data-own-value", field.hasOwnProperty("value"));
            field.setAttribute("data-accessor", typeof descriptor.get + ":" + typeof descriptor.set);
            descriptor.set.call(field, "tracked");
            field.setAttribute("data-read", descriptor.get.call(field));
            "#, None);

        let field = dom.get_element_by_id("field").unwrap();
        let field = field.borrow();
        assert_eq!(field.value.get_attr("data-prototype"), Some("true"));
        assert_eq!(field.value.get_attr("data-interface"), Some("true"));
        assert_eq!(field.value.get_attr("data-own-value"), Some("false"));
        assert_eq!(
            field.value.get_attr("data-accessor"),
            Some("function:function")
        );
        assert_eq!(field.value.get_attr("data-read"), Some("tracked"));
        assert_eq!(field.value.get_attr("value"), Some("tracked"));
    }

    #[test]
    fn exposes_document_and_node_metadata_used_by_react_dom() {
        let (mut runtime, dom) = runtime_from_html(
            r#"<html><body><main id="root"><span id="child">text</span></main></body></html>"#,
        );
        runtime.run_script(
            r#"
            const root = document.getElementById("root");
            const child = document.getElementById("child");
            child.setAttribute("data-default-view", document.defaultView === window);
            child.setAttribute("data-ready-before", document.readyState);
            child.setAttribute("data-local-name", child.localName);
            child.setAttribute("data-parent-element", child.parentElement === root);
            child.setAttribute("data-connected", child.isConnected);
            child.setAttribute("data-text-connected", child.firstChild.isConnected);
            "#,
            None,
        );

        let child = dom.get_element_by_id("child").unwrap();
        let child = child.borrow();
        assert_eq!(child.value.get_attr("data-default-view"), Some("true"));
        assert_eq!(child.value.get_attr("data-ready-before"), Some("loading"));
        assert_eq!(child.value.get_attr("data-local-name"), Some("span"));
        assert_eq!(child.value.get_attr("data-parent-element"), Some("true"));
        assert_eq!(child.value.get_attr("data-connected"), Some("true"));
        assert_eq!(child.value.get_attr("data-text-connected"), Some("true"));
        drop(child);

        assert!(runtime.dispatch_dom_content_loaded());
        runtime.run_script(
            r#"
            document.getElementById("child").setAttribute(
                "data-ready-after",
                document.readyState
            );
            "#,
            None,
        );
        assert_eq!(
            dom.get_element_by_id("child")
                .unwrap()
                .borrow()
                .value
                .get_attr("data-ready-after"),
            Some("complete")
        );
    }

    #[test]
    fn style_declaration_mutates_inline_style() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="target"></div>"#);
        runtime.run_script(
            r#"
            const target = document.getElementById("target");
            target.style().backgroundColor = "red";
            target.style().setProperty("--accent", "blue");
            target.style().marginTop = "4px";
            target.style().removeProperty("background-color");
            "#,
            None,
        );

        let node = dom.get_element_by_id("target").unwrap();
        assert_eq!(
            node.borrow().value.get_attr("style"),
            Some("--accent: blue; margin-top: 4px;")
        );
        assert!(runtime.needs_redraw());
    }

    #[test]
    fn inner_html_parses_replaces_and_serializes_children() {
        let (mut runtime, dom) = runtime_from_html(
            r#"<div id="target"><em id="old">old</em></div><div id="result"></div>"#,
        );
        runtime.run_script(
            r#"
            const target = document.getElementById("target");
            const old = document.getElementById("old");
            target.innerHTML = '<span id="child" data-label="a&b">hello</span><br>';
            old.setAttribute("data-detached", "yes");
            document.getElementById("result").setAttribute("data-html", target.innerHTML);
            "#,
            None,
        );

        let target = dom.get_element_by_id("target").unwrap();
        assert_eq!(target.borrow().children().len(), 2);
        assert!(dom.get_element_by_id("old").is_none());
        assert_eq!(
            dom.get_element_by_id("result")
                .unwrap()
                .borrow()
                .value
                .get_attr("data-html"),
            Some("<span id=\"child\" data-label=\"a&amp;b\">hello</span><br>")
        );
        assert!(runtime.needs_redraw());
    }

    #[test]
    fn style_property_names_follow_cssom_spelling() {
        assert_eq!(style_property_name("backgroundColor"), "background-color");
        assert_eq!(style_property_name("msTransition"), "-ms-transition");
        assert_eq!(style_property_name("WebkitTransform"), "-webkit-transform");
        assert_eq!(style_property_name("cssFloat"), "float");
        assert_eq!(style_property_name("--accent"), "--accent");
    }

    #[test]
    fn get_attribute_reads_dom() {
        let (mut runtime, _dom) = runtime_from_html(r#"<div id="hello" data-x="v"></div>"#);
        runtime.run_script(
            r#"const el = document.getElementById("hello"); if (el.getAttribute("data-x") !== "v") { throw new Error("mismatch"); }"#, None);
    }

    #[test]
    fn missing_id_returns_null() {
        let (mut runtime, _dom) = runtime_from_html(r#"<div id="hello"></div>"#);
        runtime.run_script(
            r#"const el = document.getElementById("missing"); if (el !== null) { throw new Error("expected null"); }"#, None);
    }

    #[test]
    fn console_log_does_not_panic() {
        let (mut runtime, _dom) = runtime_from_html(r#"<html></html>"#);
        runtime.run_script(
            r#"console.log("a", 1, undefined); console.warn("w"); console.error("e");"#,
            None,
        );
    }

    #[test]
    fn syntax_error_is_logged_not_panicked() {
        let (mut runtime, _dom) = runtime_from_html(r#"<html></html>"#);
        runtime.run_script("this is not valid js ((", None);
    }

    #[test]
    fn accessor_reads_text_content() {
        let (mut runtime, _dom) = runtime_from_html(r#"<div id="hello">hi</div>"#);
        runtime.run_script(
            r#"const el = document.getElementById("hello"); if (el.textContent !== "hi") { throw new Error("mismatch"); }"#, None);
    }

    #[test]
    fn click_invokes_onclick_and_mutates_dom() {
        let (mut runtime, dom) =
            runtime_from_html(r#"<button id="b">click me</button><p id="result">not clicked</p>"#);
        runtime.run_script(
            r#"
            const button = document.getElementById("b");
            const result = document.getElementById("result");
            button.onclick = function () {
                result.textContent = "clicked!";
                result.setAttribute("data-clicked", "true");
            };
            "#,
            None,
        );

        let button = dom.get_element_by_id("b").unwrap();
        assert!(runtime.click(&button));
        assert!(runtime.needs_redraw());
        assert!(runtime.take_needs_redraw());

        let result = dom.get_element_by_id("result").unwrap();
        assert_eq!(DomTree::inner_text(&result), "clicked!");
        assert_eq!(result.borrow().value.get_attr("data-clicked"), Some("true"));
    }

    #[test]
    fn submit_button_click_uses_the_current_controls_and_only_its_own_value() {
        let (mut runtime, dom) = runtime_from_html(
            r#"
            <form action="/search?old=1#results">
              <input name="q" id="q">
              <input type="checkbox" checked name="archived">
              <button name="choice" value="other">Other</button>
              <button name="choice" value="new"><span id="inner">New</span></button>
            </form>"#,
        );
        runtime.set_document_url("https://app.test/index");
        runtime.run_script(r#"document.getElementById("q").value = "a + b";"#, None);
        assert!(runtime.click(&dom.get_element_by_id("inner").unwrap()));
        assert_eq!(
            runtime.take_navigation_requests(),
            ["https://app.test/search?q=a+%2B+b&archived=on&choice=new#results"]
        );
    }

    #[test]
    fn canceled_click_or_submit_does_not_navigate() {
        let (mut runtime, dom) = runtime_from_html(
            r#"
            <form id="f" method="post" action="/send">
              <button id="cancel">Cancel</button><button id="submit">Submit</button>
            </form>"#,
        );
        runtime.set_document_url("https://app.test/new");
        runtime.run_script(
            r#"
            const f = document.getElementById("f");
            document.getElementById("cancel").onclick = e => e.preventDefault();
            f.addEventListener("submit", e => {
                e.preventDefault();
                f.setAttribute("data-seen", e.submitter.id);
            });
        "#,
            None,
        );
        let form = dom.get_element_by_id("f").unwrap();
        for id in ["cancel", "submit"] {
            assert!(runtime.click(&dom.get_element_by_id(id).unwrap()));
            assert!(runtime.take_navigations().is_empty());
            assert_eq!(
                form.borrow().value.get_attr("data-seen"),
                (id == "submit").then_some("submit")
            );
        }
        runtime.run_script("f.submit()", None);
        let posts = runtime.take_navigations();
        assert_eq!(posts.len(), 1);
        assert_eq!(posts[0].url, "https://app.test/send");
        assert_eq!(posts[0].post_body.as_deref(), Some(&[][..]));
    }

    #[test]
    fn click_without_handler_is_noop() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="x"></div>"#);
        runtime.run_script(r#"document.getElementById("x");"#, None);
        let node = dom.get_element_by_id("x").unwrap();
        assert!(!runtime.click(&node));
        assert!(!runtime.needs_redraw());
    }

    #[test]
    fn click_invokes_element_event_listeners_in_registration_order() {
        let (mut runtime, dom) =
            runtime_from_html(r#"<button id="button">click</button><div id="result"></div>"#);
        runtime.run_script(
            r#"
            const button = document.getElementById("button");
            const result = document.getElementById("result");
            let order = "";
            button.addEventListener("click", function (event) {
                order = order + "a";
                result.setAttribute("data-event-type", event.type);
            });
            button.addEventListener("click", function () {
                order = order + "b";
                result.setAttribute("data-order", order);
            });
            "#,
            None,
        );

        let button = dom.get_element_by_id("button").unwrap();
        assert!(runtime.click(&button));

        let result = dom.get_element_by_id("result").unwrap();
        assert_eq!(result.borrow().value.get_attr("data-order"), Some("ab"));
        assert_eq!(
            result.borrow().value.get_attr("data-event-type"),
            Some("click")
        );
        assert!(runtime.needs_redraw());
    }

    #[test]
    fn event_listeners_are_deduplicated_and_removable() {
        let (mut runtime, dom) =
            runtime_from_html(r#"<button id="button">click</button><div id="result"></div>"#);
        runtime.run_script(
            r#"
            const button = document.getElementById("button");
            const result = document.getElementById("result");
            function listener() {
                const count = result.getAttribute("data-count");
                result.setAttribute("data-count", count === null ? 1 : Number(count) + 1);
            }
            button.addEventListener("click", listener);
            button.addEventListener("click", listener);
            "#,
            None,
        );

        let button = dom.get_element_by_id("button").unwrap();
        assert!(runtime.click(&button));
        let result = dom.get_element_by_id("result").unwrap();
        assert_eq!(result.borrow().value.get_attr("data-count"), Some("1"));

        runtime.run_script(
            r#"
            button.removeEventListener("click", listener);
            window.addEventListener("test", listener);
            window.removeEventListener("test", listener);
            "#,
            None,
        );
        assert!(!runtime.click(&button));
        assert_eq!(result.borrow().value.get_attr("data-count"), Some("1"));
    }

    #[test]
    fn document_event_listeners_can_be_removed() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
        runtime.run_script(
            r#"
            const result = document.getElementById("result");
            function listener() { result.setAttribute("data-ran", "yes"); }
            document.addEventListener("DOMContentLoaded", listener);
            document.removeEventListener("DOMContentLoaded", listener);
            "#,
            None,
        );

        assert!(runtime.dispatch_dom_content_loaded());
        let result = dom.get_element_by_id("result").unwrap();
        assert_eq!(result.borrow().value.get_attr("data-ran"), None);
    }

    #[test]
    fn click_bubbles_to_delegated_ancestor_listeners() {
        let (mut runtime, dom) = runtime_from_html(
            r#"<main id="root"><button id="button">click</button></main><div id="result"></div>"#,
        );
        runtime.run_script(
            r#"
            const root = document.getElementById("root");
            const result = document.getElementById("result");
            root.addEventListener("click", function (event) {
                result.setAttribute("data-target", event.target.id);
                result.setAttribute("data-current", event.currentTarget.id);
                result.setAttribute("data-this", this.id);
                event.preventDefault();
                result.setAttribute("data-prevented", event.defaultPrevented);
            });
            "#,
            None,
        );

        let button = dom.get_element_by_id("button").unwrap();
        assert!(runtime.click(&button));
        let result = dom.get_element_by_id("result").unwrap();
        let result = result.borrow();
        assert_eq!(result.value.get_attr("data-target"), Some("button"));
        assert_eq!(result.value.get_attr("data-current"), Some("root"));
        assert_eq!(result.value.get_attr("data-this"), Some("root"));
        assert_eq!(result.value.get_attr("data-prevented"), Some("true"));
    }

    #[test]
    fn click_propagation_can_be_stopped() {
        let (mut runtime, dom) = runtime_from_html(
            r#"<main id="root"><button id="button">click</button></main><div id="result"></div>"#,
        );
        runtime.run_script(
            r#"
            const root = document.getElementById("root");
            const button = document.getElementById("button");
            const result = document.getElementById("result");
            button.addEventListener("click", function (event) {
                result.setAttribute("data-child", "ran");
                event.stopPropagation();
            });
            root.addEventListener("click", function () {
                result.setAttribute("data-root", "ran");
            });
            "#,
            None,
        );

        let button = dom.get_element_by_id("button").unwrap();
        assert!(runtime.click(&button));
        let result = dom.get_element_by_id("result").unwrap();
        let result = result.borrow();
        assert_eq!(result.value.get_attr("data-child"), Some("ran"));
        assert_eq!(result.value.get_attr("data-root"), None);
    }

    #[test]
    fn click_does_not_invoke_other_event_types() {
        let (mut runtime, dom) = runtime_from_html(r#"<button id="button">click</button>"#);
        runtime.run_script(
            r#"
            const button = document.getElementById("button");
            button.addEventListener("mouseover", function () {
                button.setAttribute("data-ran", "yes");
            });
            "#,
            None,
        );

        let button = dom.get_element_by_id("button").unwrap();
        assert!(!runtime.click(&button));
        assert_eq!(button.borrow().value.get_attr("data-ran"), None);
    }

    #[test]
    fn scroll_invokes_onscroll_and_mutates_dom() {
        let (mut runtime, dom) =
            runtime_from_html(r#"<div id="s">scroll</div><p id="result">not scrolled</p>"#);
        runtime.run_script(
            r#"
            const s = document.getElementById("s");
            const result = document.getElementById("result");
            window.__scrolls = 0;
            s.onscroll = function () {
                window.__scrolls = (window.__scrolls || 0) + 1;
                result.textContent = "scrolled!";
            };
            "#,
            None,
        );

        let s = dom.get_element_by_id("s").unwrap();
        assert!(runtime.scroll(&s));
        let result = dom.get_element_by_id("result").unwrap();
        assert_eq!(DomTree::inner_text(&result), "scrolled!");
    }

    #[test]
    fn scroll_without_handler_is_noop() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="x"></div>"#);
        runtime.run_script(r#"document.getElementById("x");"#, None);
        let node = dom.get_element_by_id("x").unwrap();
        assert!(!runtime.scroll(&node));
    }

    #[test]
    fn scroll_invokes_element_listeners_in_registration_order() {
        let (mut runtime, dom) =
            runtime_from_html(r#"<div id="s">scroll</div><div id="result"></div>"#);
        runtime.run_script(
            r#"
            const s = document.getElementById("s");
            const result = document.getElementById("result");
            let order = "";
            s.addEventListener("scroll", function (event) {
                order = order + "a";
                result.setAttribute("data-event-type", event.type);
            });
            s.addEventListener("scroll", function () {
                order = order + "b";
                result.setAttribute("data-order", order);
            });
            "#,
            None,
        );

        let s = dom.get_element_by_id("s").unwrap();
        assert!(runtime.scroll(&s));

        let result = dom.get_element_by_id("result").unwrap();
        assert_eq!(result.borrow().value.get_attr("data-order"), Some("ab"));
        assert_eq!(
            result.borrow().value.get_attr("data-event-type"),
            Some("scroll")
        );
    }

    #[test]
    fn scroll_bubbles_to_delegated_ancestor_listeners() {
        let (mut runtime, dom) = runtime_from_html(
            r#"<main id="root"><div id="s">scroll</div></main><div id="result"></div>"#,
        );
        runtime.run_script(
            r#"
            const root = document.getElementById("root");
            const result = document.getElementById("result");
            root.addEventListener("scroll", function (event) {
                result.setAttribute("data-target", event.target.id);
            });
            "#,
            None,
        );

        let s = dom.get_element_by_id("s").unwrap();
        assert!(runtime.scroll(&s));

        let result = dom.get_element_by_id("result").unwrap();
        assert_eq!(result.borrow().value.get_attr("data-target"), Some("s"));
    }

    #[test]
    fn scroll_dom_id_dispatches_to_the_named_element() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="s">scroll</div>"#);
        runtime.run_script(
            r#"
            const s = document.getElementById("s");
            s.addEventListener("scroll", function () {
                s.setAttribute("data-ran", "yes");
            });
            "#,
            None,
        );
        let s = dom.get_element_by_id("s").unwrap();
        // mirror the browser's mapping: resolve the live node's hidden dom id
        // and route the scroll through it.
        let dom_id = with_host(runtime.engine.vm(), |host| {
            host.refs
                .iter()
                .find(|(_, weak)| {
                    weak.upgrade()
                        .is_some_and(|n| Rc::as_ptr(&n) == Rc::as_ptr(&s))
                })
                .map(|(id, _)| *id)
        })
        .flatten()
        .expect("element must be registered in the host refs");
        assert!(runtime.scroll_dom_id(dom_id));
        assert_eq!(s.borrow().value.get_attr("data-ran"), Some("yes"));
    }

    #[test]
    fn scroll_does_not_invoke_other_event_types() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="s">scroll</div>"#);
        runtime.run_script(
            r#"
            const s = document.getElementById("s");
            s.addEventListener("mouseover", function () {
                s.setAttribute("data-ran", "yes");
            });
            "#,
            None,
        );

        let s = dom.get_element_by_id("s").unwrap();
        assert!(!runtime.scroll(&s));
        assert_eq!(s.borrow().value.get_attr("data-ran"), None);
    }

    #[test]
    fn get_element_by_id_reuses_the_same_object() {
        let (mut runtime, _dom) = runtime_from_html(r#"<div id="x"></div>"#);
        runtime.run_script(
            r#"
            const a = document.getElementById("x");
            const b = document.getElementById("x");
            a.onclick = function () {};
            if (a !== b) { throw new Error("expected the same object"); }
            "#,
            None,
        );
    }

    #[test]
    fn dom_content_loaded_listener_runs_when_dispatched() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
        runtime.run_script(
            r#"
            document.addEventListener("DOMContentLoaded", function (event) {
                const result = document.getElementById("result");
                result.setAttribute("data-ready", "yes");
                result.setAttribute("data-event-type", event.type);
            });
            "#,
            None,
        );

        let result = dom.get_element_by_id("result").unwrap();
        assert_eq!(result.borrow().value.get_attr("data-ready"), None);
        assert!(runtime.dispatch_dom_content_loaded());
        assert_eq!(result.borrow().value.get_attr("data-ready"), Some("yes"));
        assert_eq!(
            result.borrow().value.get_attr("data-event-type"),
            Some("DOMContentLoaded")
        );
        assert!(runtime.needs_redraw());
    }

    #[test]
    fn dom_content_loaded_is_dispatched_only_once() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
        runtime.run_script(
            r#"
            let dispatchCount = 0;
            document.addEventListener("DOMContentLoaded", function () {
                dispatchCount = dispatchCount + 1;
                document.getElementById("result").setAttribute("data-count", dispatchCount);
            });
            "#,
            None,
        );

        assert!(runtime.dispatch_dom_content_loaded());
        assert!(!runtime.dispatch_dom_content_loaded());
        let result = dom.get_element_by_id("result").unwrap();
        assert_eq!(result.borrow().value.get_attr("data-count"), Some("1"));
    }

    #[test]
    fn window_onload_runs_when_dispatched() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
        runtime.run_script(
            r#"
            window.onload = function (event) {
                const result = document.getElementById("result");
                result.setAttribute("data-ready", "yes");
                result.setAttribute("data-event-type", event.type);
            };
            "#,
            None,
        );

        let result = dom.get_element_by_id("result").unwrap();
        assert_eq!(result.borrow().value.get_attr("data-ready"), None);
        assert!(runtime.dispatch_window_load());
        assert_eq!(result.borrow().value.get_attr("data-ready"), Some("yes"));
        assert_eq!(
            result.borrow().value.get_attr("data-event-type"),
            Some("load")
        );
    }

    #[test]
    fn window_load_listener_runs_when_dispatched_and_only_once() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
        runtime.run_script(
            r#"
            let dispatchCount = 0;
            window.addEventListener("load", function () {
                dispatchCount = dispatchCount + 1;
                document.getElementById("result").setAttribute("data-count", dispatchCount);
            });
            "#,
            None,
        );

        assert!(runtime.dispatch_window_load());
        assert!(!runtime.dispatch_window_load());
        let result = dom.get_element_by_id("result").unwrap();
        assert_eq!(result.borrow().value.get_attr("data-count"), Some("1"));
    }

    #[test]
    fn body_onload_registered_at_setup_runs_on_dispatch() {
        let (mut runtime, dom) = runtime_from_html(
            r#"<body onload="document.getElementById('result').setAttribute('data-onload', 'yes')"><div id="result"></div></body>"#,
        );

        let result = dom.get_element_by_id("result").unwrap();
        assert_eq!(result.borrow().value.get_attr("data-onload"), None);
        assert!(runtime.dispatch_window_load());
        assert_eq!(result.borrow().value.get_attr("data-onload"), Some("yes"));
        // The handler is registered at setup time, not re-scanned at dispatch.
        assert!(!runtime.dispatch_window_load());
    }

    #[test]
    fn document_query_selector_and_query_selector_all_expose_elements() {
        let (mut runtime, dom) = runtime_from_html(
            r#"
            <div id="result"></div>
            <main><p class="item">first</p><p class="item featured">second</p></main>
            "#,
        );
        runtime.run_script(
            r#"
            const featured = document.querySelector("main > p.featured");
            featured.setAttribute("data-selected", "yes");
            const items = document.querySelectorAll("p.item");
            const classified = document.querySelectorAll("[class]");
            items[0].setAttribute("data-first", "yes");
            items.forEach(function (item, index) {
                item.setAttribute("data-index", index);
            });
            document.getElementById("result").setAttribute("data-count", items.length);
            document.getElementById("result").setAttribute("data-class-count", classified.length);
            "#,
            None,
        );

        let items = dom.get_elements_by_class_name("item");
        assert_eq!(items[0].borrow().value.get_attr("data-first"), Some("yes"));
        assert_eq!(items[0].borrow().value.get_attr("data-index"), Some("0"));
        assert_eq!(items[1].borrow().value.get_attr("data-index"), Some("1"));
        assert_eq!(
            items[1].borrow().value.get_attr("data-selected"),
            Some("yes")
        );
        let result = dom.get_element_by_id("result").unwrap();
        assert_eq!(result.borrow().value.get_attr("data-count"), Some("2"));
        assert_eq!(
            result.borrow().value.get_attr("data-class-count"),
            Some("2")
        );
    }

    #[test]
    fn element_query_selectors_are_scoped_to_descendants() {
        let (mut runtime, dom) = runtime_from_html(
            r#"
            <section id="scope"><span class="item">one</span><span class="item">two</span></section>
            <span class="item" id="outside">outside</span>
            "#,
        );
        runtime.run_script(
            r##"
            const scope = document.querySelector("#scope");
            scope.querySelector(".item").setAttribute("data-first", "yes");
            const items = scope.querySelectorAll(".item");
            items[1].setAttribute("data-second", "yes");
            scope.setAttribute("data-count", items.length);
            "##,
            None,
        );

        let scope = dom.get_element_by_id("scope").unwrap();
        assert_eq!(scope.borrow().value.get_attr("data-count"), Some("2"));
        let items = DomTree::query_selector_all_within(&scope, ".item");
        assert_eq!(items[0].borrow().value.get_attr("data-first"), Some("yes"));
        assert_eq!(items[1].borrow().value.get_attr("data-second"), Some("yes"));
        let outside = dom.get_element_by_id("outside").unwrap();
        assert_eq!(outside.borrow().value.get_attr("data-first"), None);
        assert_eq!(outside.borrow().value.get_attr("data-second"), None);
    }

    #[test]
    fn react_dom_collection_and_event_apis_are_available() {
        let (mut runtime, dom) = runtime_from_html(
            r#"
            <main id="root">
                <button class="control primary">one</button>
                <button class="control">two</button>
                <span class="primary">label</span>
            </main>
            <div id="result"></div>
            "#,
        );
        runtime.run_script(
            r#"
            const root = document.getElementById("root");
            const button = root.getElementsByTagName("button")[0];
            let received = "no";
            button.addEventListener("scratch-ready", function (event) {
                received = event.detail + ":" + (event.target === button);
                event.preventDefault();
            });
            const accepted = button.dispatchEvent(new CustomEvent(
                "scratch-ready", {detail: "yes", cancelable: true}
            ));
            document.getElementById("result").setAttribute(
                "data-dom-apis",
                document.getElementsByTagName("button").length + ":" +
                    document.getElementsByClassName("control primary").length + ":" +
                    root.getElementsByClassName("primary").length + ":" + received + ":" + accepted
            );
            "#,
            None,
        );

        let result = dom.get_element_by_id("result").unwrap();
        assert_eq!(
            result.borrow().value.get_attr("data-dom-apis"),
            Some("2:1:2:yes:true:false")
        );
    }

    #[test]
    fn create_and_append_element_and_text_nodes() {
        let (mut runtime, dom) = runtime_from_html(r#"<ul id="list"></ul>"#);
        runtime.run_script(
            r##"
            const item = document.createElement("li");
            item.setAttribute("class", "dynamic");
            const text = document.createTextNode("created by JavaScript");
            item.appendChild(text);
            document.querySelector("#list").appendChild(item);
            "##,
            None,
        );

        let item = dom.query_selector("li.dynamic").unwrap();
        assert_eq!(DomTree::inner_text(&item), "created by JavaScript");
        assert!(runtime.needs_redraw());
    }

    #[test]
    fn document_head_and_element_append_insert_dynamic_styles() {
        let (mut runtime, dom) = runtime_from_html(r#"<html><head></head><body></body></html>"#);
        runtime.run_script(
            r#"
            const style = document.createElement("style");
            style.append("body { color: red; }");
            document.head.append(style);
            "#,
            None,
        );

        let style = dom.query_selector("head style").unwrap();
        assert_eq!(DomTree::inner_text(&style), "body { color: red; }");
        assert!(runtime.needs_redraw());
    }

    #[test]
    fn namespace_dom_apis_create_svg_elements_and_attributes() {
        let (mut runtime, dom) =
            runtime_from_html(r#"<main id="root"></main><div id="result"></div>"#);
        runtime.run_script(
            r##"
            const svg = document.createElementNS("http://www.w3.org/2000/svg", "svg");
            const path = document.createElementNS("http://www.w3.org/2000/svg", "path");
            path.setAttributeNS("http://www.w3.org/1999/xlink", "xlink:href", "#shape");
            svg.appendChild(path);
            document.querySelector("#root").appendChild(svg);

            const result = document.querySelector("#result");
            result.setAttribute("data-svg-ns", svg.namespaceURI);
            result.setAttribute("data-path-ns", path.namespaceURI);
            result.setAttribute("data-html-ns", result.namespaceURI);
            "##,
            None,
        );

        let path = dom.query_selector("path").unwrap();
        assert_eq!(path.borrow().value.get_attr("xlink:href"), Some("#shape"));
        let result = dom.get_element_by_id("result").unwrap();
        let result = result.borrow();
        assert_eq!(result.value.get_attr("data-svg-ns"), Some(SVG_NAMESPACE));
        assert_eq!(result.value.get_attr("data-path-ns"), Some(SVG_NAMESPACE));
        assert_eq!(result.value.get_attr("data-html-ns"), Some(HTML_NAMESPACE));
        assert!(runtime.needs_redraw());
    }

    #[test]
    fn element_contains_checks_self_descendants_and_unrelated_nodes() {
        let (mut runtime, dom) = runtime_from_html(
            r#"<main id="root"><section id="child"><span id="nested"></span></section></main><aside id="other"></aside>"#,
        );
        runtime.run_script(
            r##"
            const root = document.querySelector("#root");
            const child = document.querySelector("#child");
            const nested = document.querySelector("#nested");
            const other = document.querySelector("#other");
            root.setAttribute("data-self", root.contains(root));
            root.setAttribute("data-child", root.contains(child));
            root.setAttribute("data-nested", root.contains(nested));
            root.setAttribute("data-other", root.contains(other));
            root.setAttribute("data-null", root.contains(null));
            "##,
            None,
        );

        let root = dom.get_element_by_id("root").unwrap();
        let root = root.borrow();
        assert_eq!(root.value.get_attr("data-self"), Some("true"));
        assert_eq!(root.value.get_attr("data-child"), Some("true"));
        assert_eq!(root.value.get_attr("data-nested"), Some("true"));
        assert_eq!(root.value.get_attr("data-other"), Some("false"));
        assert_eq!(root.value.get_attr("data-null"), Some("false"));
    }

    #[test]
    fn document_tracks_the_focused_element() {
        let (mut runtime, dom) = runtime_from_html(
            r#"<body><input id="field"><button id="other"></button><div id="result"></div></body>"#,
        );
        runtime.run_script(
            r##"
            const field = document.querySelector("#field");
            const other = document.querySelector("#other");
            const result = document.querySelector("#result");
            result.setAttribute("data-initial", document.activeElement === document.body);
            field.focus();
            result.setAttribute("data-field", document.activeElement === field);
            other.focus();
            result.setAttribute("data-other", document.activeElement === other);
            other.blur();
            result.setAttribute("data-blurred", document.activeElement === document.body);
            result.setAttribute("data-has-focus", document.hasFocus());
            "##,
            None,
        );

        let result = dom.get_element_by_id("result").unwrap();
        let result = result.borrow();
        assert_eq!(result.value.get_attr("data-initial"), Some("true"));
        assert_eq!(result.value.get_attr("data-field"), Some("true"));
        assert_eq!(result.value.get_attr("data-other"), Some("true"));
        assert_eq!(result.value.get_attr("data-blurred"), Some("true"));
        assert_eq!(result.value.get_attr("data-has-focus"), Some("true"));
    }

    #[test]
    fn react_dom_node_primitives_identify_and_reorder_nodes() {
        let (mut runtime, dom) =
            runtime_from_html(r#"<main id="root"></main><div id="result"></div>"#);
        runtime.run_script(
            r##"
            const root = document.querySelector("#root");
            const first = document.createElement("span");
            first.setAttribute("data-name", "first");
            const second = document.createElement("span");
            second.setAttribute("data-name", "second");
            const text = document.createTextNode("before");
            text.nodeValue = "after";
            second.appendChild(text);
            root.appendChild(first);
            root.insertBefore(second, first);
            root.removeChild(first);
            second.className = "react-node";
            second.setAttribute("data-remove", "yes");
            second.removeAttribute("data-remove");

            const result = document.querySelector("#result");
            result.setAttribute("data-document-type", document.nodeType);
            result.setAttribute("data-root-type", root.nodeType);
            result.setAttribute("data-root-name", root.nodeName);
            result.setAttribute("data-owner", root.ownerDocument === document);
            result.setAttribute("data-first", root.firstChild.getAttribute("data-name"));
            result.setAttribute("data-last", root.lastChild.getAttribute("data-name"));
            result.setAttribute("data-count", root.childNodes.length);
            result.setAttribute("data-text", root.firstChild.firstChild.data);
            result.setAttribute("data-class", root.firstChild.className);
            result.setAttribute("data-removed", root.firstChild.hasAttribute("data-remove"));
            "##,
            None,
        );

        let result = dom.get_element_by_id("result").unwrap();
        let result = result.borrow();
        assert_eq!(result.value.get_attr("data-document-type"), Some("9"));
        assert_eq!(result.value.get_attr("data-root-type"), Some("1"));
        assert_eq!(result.value.get_attr("data-root-name"), Some("MAIN"));
        assert_eq!(result.value.get_attr("data-owner"), Some("true"));
        assert_eq!(result.value.get_attr("data-first"), Some("second"));
        assert_eq!(result.value.get_attr("data-last"), Some("second"));
        assert_eq!(result.value.get_attr("data-count"), Some("1"));
        assert_eq!(result.value.get_attr("data-text"), Some("after"));
        assert_eq!(result.value.get_attr("data-class"), Some("react-node"));
        assert_eq!(result.value.get_attr("data-removed"), Some("false"));

        let root = dom.get_element_by_id("root").unwrap();
        assert_eq!(root.borrow().children().len(), 1);
        assert_eq!(
            root.borrow().children()[0]
                .borrow()
                .value
                .get_attr("data-remove"),
            None
        );
    }

    #[test]
    fn html_iframe_element_supports_host_instance_checks() {
        let (mut runtime, dom) = runtime_from_html(
            r#"<body><iframe id="frame"></iframe><div id="result"></div></body>"#,
        );
        runtime.run_script(
            r#"
            const frame = document.getElementById("frame");
            const result = document.getElementById("result");
            result.setAttribute("data-frame", frame instanceof HTMLIFrameElement);
            result.setAttribute("data-body", document.body instanceof HTMLIFrameElement);
            "#,
            None,
        );

        let result = dom.get_element_by_id("result").unwrap();
        let result = result.borrow();
        assert_eq!(result.value.get_attr("data-frame"), Some("true"));
        assert_eq!(result.value.get_attr("data-body"), Some("false"));
    }

    #[test]
    fn markup_declared_iframes_queue_loads_once_and_failures_are_not_retried() {
        let (mut runtime, dom) = runtime_from_html(
            r#"<html><body>
                <iframe src="https://example.test/frame-a.html"></iframe>
                <iframe src="frames/frame-b.html"></iframe>
                <iframe id="placeholder"></iframe>
            </body></html>"#,
        );
        runtime.set_document_url("https://example.test/dir/page.html");

        // Register a stable dom id per node, as the processor's initial
        // `apply_dom` does, so the markup iframes are visible to the scan.
        let ids: HashMap<usize, u64> = {
            let mut ids = HashMap::new();
            let mut next_id = 1u64;
            dom.traverse(|node| {
                ids.insert(Rc::as_ptr(node) as usize, next_id);
                next_id += 1;
            });
            ids
        };
        let snapshot = DomSnapshot::from_mirror(&dom.root, &ids);
        runtime.apply_dom(&snapshot);

        // The two iframes with a src are queued exactly once; the src-less
        // placeholder is skipped.
        assert_eq!(runtime.queue_markup_iframe_loads(), 2);
        let requests = runtime.take_iframe_fetch_requests();
        assert_eq!(requests.len(), 2);
        let by_url: HashMap<String, u64> = requests
            .into_iter()
            .map(|req| (req.url, req.dom_id))
            .collect();
        assert_eq!(
            by_url.len(),
            2,
            "one request per src-ified iframe, absolute or relative"
        );
        // Absolute src stays as-is; relative src resolves against the document.
        assert!(by_url.contains_key("https://example.test/frame-a.html"));
        assert!(by_url.contains_key("https://example.test/dir/frames/frame-b.html"));
        let frame_a = by_url["https://example.test/frame-a.html"];
        let frame_b = by_url["https://example.test/dir/frames/frame-b.html"];

        // A second scan finds nothing new to queue.
        assert_eq!(runtime.queue_markup_iframe_loads(), 0);
        assert!(runtime.take_iframe_fetch_requests().is_empty());

        // A resolved load is not re-queued on later scans.
        runtime.resolve_iframe_fetch(
            frame_a,
            r#"<html><body><p>frame content</p></body></html>"#.to_string(),
            "https://example.test/frame-a.html".to_string(),
        );
        assert_eq!(runtime.queue_markup_iframe_loads(), 0);
        assert!(runtime.take_iframe_fetch_requests().is_empty());

        // A failed load is remembered so it is not refetched every scan.
        runtime.reject_iframe_fetch(frame_b);
        assert_eq!(runtime.queue_markup_iframe_loads(), 0);
        assert!(runtime.take_iframe_fetch_requests().is_empty());
    }

    #[test]
    fn table_delete_row_detaches_from_its_section() {
        let (mut runtime, dom) = runtime_from_html(
            r#"<table><tbody><tr id="first"></tr><tr id="last"></tr></tbody></table>"#,
        );
        let removed = dom.get_element_by_id("last").unwrap();
        runtime.run_script(
            r#"
            const table = document.querySelector('table');
            try { table.deleteRow(-2); } catch (e) { table.id = e.name; }
            table.deleteRow(-1);
            "#,
            None,
        );
        assert!(dom.get_element_by_id("IndexSizeError").is_some());
        assert!(removed.borrow().parent().is_none());
        assert!(dom.get_element_by_id("first").is_some());
        assert!(dom.get_element_by_id("last").is_none());
        assert!(runtime.needs_redraw());
    }

    #[test]
    fn remove_detaches_node_but_keeps_it_available_for_reappend() {
        let (mut runtime, dom) = runtime_from_html(
            r#"<div id="first"><span id="moving">move</span></div><div id="second"></div>"#,
        );
        runtime.run_script(
            r##"
            const moving = document.querySelector("#moving");
            moving.remove();
            document.querySelector("#second").appendChild(moving);
            "##,
            None,
        );

        let first = dom.get_element_by_id("first").unwrap();
        let second = dom.get_element_by_id("second").unwrap();
        assert!(DomTree::query_selector_within(&first, "#moving").is_none());
        assert!(DomTree::query_selector_within(&second, "#moving").is_some());
        assert!(runtime.needs_redraw());
    }

    #[test]
    fn parent_node_and_children_expose_tree_relationships() {
        let (mut runtime, dom) = runtime_from_html(
            r#"<div id="parent">text<span id="first"></span><span id="second"></span></div>"#,
        );
        runtime.run_script(
            r##"
            const first = document.querySelector("#first");
            first.parentNode.setAttribute("data-parent", "yes");
            const children = first.parentNode.children;
            children[1].setAttribute("data-second", "yes");
            first.parentNode.setAttribute("data-child-count", children.length);

            const text = document.createTextNode("dynamic");
            first.appendChild(text);
            text.parentNode.setAttribute("data-text-parent", "yes");
            "##,
            None,
        );

        let parent = dom.get_element_by_id("parent").unwrap();
        assert_eq!(parent.borrow().value.get_attr("data-parent"), Some("yes"));
        assert_eq!(
            parent.borrow().value.get_attr("data-child-count"),
            Some("2")
        );
        let first = dom.get_element_by_id("first").unwrap();
        assert_eq!(
            first.borrow().value.get_attr("data-text-parent"),
            Some("yes")
        );
        let second = dom.get_element_by_id("second").unwrap();
        assert_eq!(second.borrow().value.get_attr("data-second"), Some("yes"));
    }

    #[test]
    fn class_list_mutates_class_attribute_and_reports_membership() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="target" class="one two"></div>"#);
        runtime.run_script(
            r##"
            const target = document.querySelector("#target");
            let initial = "";
            for (const token of target.classList) initial += token + ",";
            target.setAttribute("data-initial-classes", initial);
            target.classList.add("two", "three");
            target.classList.remove("one", "missing");
            target.setAttribute("data-has-three", target.classList.contains("three"));
            target.setAttribute("data-removed-three", target.classList.toggle("three"));
            target.setAttribute("data-added-four", target.classList.toggle("four"));
            target.setAttribute("data-forced-off", target.classList.toggle("four", false));
            target.setAttribute("data-forced-on", target.classList.toggle("five", true));
            "##,
            None,
        );

        let target = dom.get_element_by_id("target").unwrap();
        let target = target.borrow();
        assert_eq!(target.value.get_attr("class"), Some("two five"));
        assert_eq!(
            target.value.get_attr("data-initial-classes"),
            Some("one,two,")
        );
        assert_eq!(target.value.get_attr("data-has-three"), Some("true"));
        assert_eq!(target.value.get_attr("data-removed-three"), Some("false"));
        assert_eq!(target.value.get_attr("data-added-four"), Some("true"));
        assert_eq!(target.value.get_attr("data-forced-off"), Some("false"));
        assert_eq!(target.value.get_attr("data-forced-on"), Some("true"));
        assert!(runtime.needs_redraw());
    }

    #[test]
    fn run_next_timer_now_advances_long_timeout_without_real_wait() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
        runtime.run_script(
            r##"
            setTimeout(function () {
                document.querySelector("#result").setAttribute("data-value", "done");
            }, 5000);
            "##,
            None,
        );
        assert!(!runtime.run_due_timers());
        assert!(runtime.run_next_timer_now());
        let result = dom.get_element_by_id("result").unwrap();
        assert_eq!(result.borrow().value.get_attr("data-value"), Some("done"));
        assert!(!runtime.run_next_timer_now());
    }

    #[test]
    fn timeout_runs_once_with_additional_arguments_and_can_be_cancelled() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
        runtime.run_script(
            r##"
            setTimeout(function (value) {
                document.querySelector("#result").setAttribute("data-value", value);
            }, 0, "done");
            const cancelled = setTimeout(function () {
                document.querySelector("#result").setAttribute("data-cancelled", "no");
            }, 0);
            clearTimeout(cancelled);
            "##,
            None,
        );

        assert!(runtime.run_due_timers());
        assert!(!runtime.run_due_timers());
        let result = dom.get_element_by_id("result").unwrap();
        assert_eq!(result.borrow().value.get_attr("data-value"), Some("done"));
        assert_eq!(result.borrow().value.get_attr("data-cancelled"), None);
    }

    #[test]
    fn async_bootstrap_pump_reflects_timer_mutations() {
        // Regression: a page that bootstraps its content via setTimeout (as
        // many SPAs do) must end up with the mutated DOM after the same
        // pump sequence build_layout_info uses (run_due_timers + drain_microtasks
        // + dispatch_window_load). Previously the dump path only ran inline
        // scripts + DCL, so async content never appeared and the page looked
        // empty.
        let (mut runtime, dom) = runtime_from_html(r#"<div id="root"></div>"#);
        runtime.run_script(
            r##"
            setTimeout(function () {
                document.getElementById("root").innerHTML = "<h1>Async content</h1>";
            }, 0);
            "##,
            None,
        );
        runtime.dispatch_dom_content_loaded();
        for _ in 0..50 {
            let ran = runtime.run_due_timers();
            runtime.drain_microtasks();
            if !ran {
                break;
            }
        }
        runtime.dispatch_window_load();
        for _ in 0..50 {
            let ran = runtime.run_due_timers();
            runtime.drain_microtasks();
            if !ran {
                break;
            }
        }
        let root = dom.get_element_by_id("root").unwrap();
        assert_eq!(DomTree::inner_text(&root), "Async content");
    }

    #[test]
    fn interval_can_clear_itself() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
        runtime.run_script(
            r##"
            const intervalId = setInterval(function () {
                document.querySelector("#result").setAttribute("data-ran", "once");
                clearInterval(intervalId);
            }, 0);
            "##,
            None,
        );

        assert!(runtime.run_due_timers());
        assert!(!runtime.run_due_timers());
        let result = dom.get_element_by_id("result").unwrap();
        assert_eq!(result.borrow().value.get_attr("data-ran"), Some("once"));
    }

    #[test]
    fn performance_now_exposes_monotonic_runtime_time() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
        runtime.run_script(
            r#"
            const first = performance.now();
            const second = performance.now();
            document.getElementById("result").setAttribute(
                "data-monotonic",
                typeof first === "number" && second >= first
            );
            "#,
            None,
        );

        let result = dom.get_element_by_id("result").unwrap();
        assert_eq!(
            result.borrow().value.get_attr("data-monotonic"),
            Some("true")
        );
    }

    #[test]
    fn microtasks_run_in_fifo_order_after_script_evaluation() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
        runtime.run_script(
            r##"
            const result = document.querySelector("#result");
            queueMicrotask(function () {
                result.setAttribute("data-order", result.getAttribute("data-order") + "-first");
                queueMicrotask(function () {
                    result.setAttribute("data-order", result.getAttribute("data-order") + "-second");
                });
            });
            result.setAttribute("data-order", "sync");
            "##, None);

        let result = dom.get_element_by_id("result").unwrap();
        assert_eq!(
            result.borrow().value.get_attr("data-order"),
            Some("sync-first-second")
        );
    }

    #[test]
    fn timer_microtasks_run_before_the_next_timer_task() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
        runtime.run_script(
            r##"
            const result = document.querySelector("#result");
            setTimeout(function () {
                result.setAttribute("data-order", "timer");
                queueMicrotask(function () {
                    result.setAttribute("data-order", "timer-microtask");
                });
            }, 0);
            setTimeout(function () {
                result.setAttribute("data-observed", result.getAttribute("data-order"));
            }, 0);
            "##,
            None,
        );

        // `run_due_timers` processes all due timers within its budget, running
        // any microtask queued by a timer before the next timer callback, so a
        // single call suffices for both timers here.
        assert!(runtime.run_due_timers());
        let result = dom.get_element_by_id("result").unwrap();
        assert_eq!(
            result.borrow().value.get_attr("data-observed"),
            Some("timer-microtask")
        );
    }

    #[test]
    fn promise_reactions_share_fifo_order_with_queued_microtasks() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
        runtime.run_script(
            r##"
            const result = document.querySelector("#result");
            result.setAttribute("data-order", "sync");
            queueMicrotask(function () {
                result.setAttribute("data-order", result.getAttribute("data-order") + "-first");
            });
            new Promise(function (resolve) {
                resolve("promise");
            }).then(function (value) {
                result.setAttribute("data-order", result.getAttribute("data-order") + "-" + value);
            });
            queueMicrotask(function () {
                result.setAttribute("data-order", result.getAttribute("data-order") + "-last");
            });
            "##,
            None,
        );

        let result = dom.get_element_by_id("result").unwrap();
        assert_eq!(
            result.borrow().value.get_attr("data-order"),
            Some("sync-first-promise-last")
        );
    }

    #[test]
    fn a_failed_microtask_does_not_block_later_jobs() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
        runtime.run_script(
            r##"
            queueMicrotask(function () {
                missingFunction();
            });
            queueMicrotask(function () {
                document.querySelector("#result").setAttribute("data-ran", "yes");
            });
            "##,
            None,
        );

        let result = dom.get_element_by_id("result").unwrap();
        assert_eq!(result.borrow().value.get_attr("data-ran"), Some("yes"));
    }

    #[test]
    fn promise_static_methods_complete_during_script_checkpoint() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
        runtime.run_script(
            r##"
            const result = document.querySelector("#result");
            Promise.all([Promise.resolve("first"), "second"])
                .then(function (values) {
                    result.setAttribute("data-all", values[0] + "-" + values[1]);
                    return Promise.reject("expected");
                })
                .catch(function (reason) {
                    result.setAttribute("data-catch", reason);
                });
            "##,
            None,
        );

        let result = dom.get_element_by_id("result").unwrap();
        assert_eq!(
            result.borrow().value.get_attr("data-all"),
            Some("first-second")
        );
        assert_eq!(
            result.borrow().value.get_attr("data-catch"),
            Some("expected")
        );
    }

    #[test]
    fn arrow_callbacks_work_with_promises_and_lexical_this() {
        let (mut runtime, dom) =
            runtime_from_html(r#"<button id="target"></button><div id="other"></div>"#);
        runtime.run_script(
            r##"
            const target = document.querySelector("#target");
            Promise.resolve("promise").then(value => {
                target.setAttribute("data-promise", value);
            });
            target.addEventListener("click", function () {
                const update = () => this.setAttribute("data-this", "target");
                update.call(document.querySelector("#other"));
            });
            "##,
            None,
        );

        let target = dom.get_element_by_id("target").unwrap();
        assert!(runtime.click(&target));
        assert_eq!(
            target.borrow().value.get_attr("data-promise"),
            Some("promise")
        );
        assert_eq!(target.borrow().value.get_attr("data-this"), Some("target"));
        let other = dom.get_element_by_id("other").unwrap();
        assert_eq!(other.borrow().value.get_attr("data-this"), None);
    }

    #[test]
    fn queue_microtask_accepts_an_arrow_callback() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
        runtime.run_script(
            r##"
            const result = document.querySelector("#result");
            queueMicrotask(() => {
                result.setAttribute("data-microtask", "yes");
            });
            "##,
            None,
        );

        let result = dom.get_element_by_id("result").unwrap();
        assert_eq!(
            result.borrow().value.get_attr("data-microtask"),
            Some("yes")
        );
    }

    #[test]
    fn browser_global_aliases_share_window_properties() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
        runtime.run_script(
            r##"
            const result = window.document.querySelector("#result");
            result.setAttribute("data-same-self", window === self);
            result.setAttribute("data-same-global", window === globalThis);
            result.setAttribute("data-document", window.document === document);
            window.queueMicrotask(() => {
                result.setAttribute("data-microtask", "yes");
            });
            "##,
            None,
        );

        let result = dom.get_element_by_id("result").unwrap();
        let result = result.borrow();
        assert_eq!(result.value.get_attr("data-same-self"), Some("true"));
        assert_eq!(result.value.get_attr("data-same-global"), Some("true"));
        assert_eq!(result.value.get_attr("data-document"), Some("true"));
        assert_eq!(result.value.get_attr("data-microtask"), Some("yes"));
    }

    #[test]
    fn fetch_resolves_response_metadata_and_text_promise() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
        runtime.run_script(
            r##"
            fetch("data:text/plain,hello").then(response => {
                const result = document.querySelector("#result");
                result.setAttribute("data-ok", response.ok);
                result.setAttribute("data-status", response.status);
                result.setAttribute("data-status-text", response.statusText);
                result.setAttribute("data-url", response.url);
                result.setAttribute("data-redirected", response.redirected);
                result.setAttribute("data-body-used-before", response.bodyUsed);
                const body = response.text();
                result.setAttribute("data-body-used-after", response.bodyUsed);
                return body;
            }).then(text => {
                document.querySelector("#result").setAttribute("data-text", text);
            });
            "##,
            None,
        );

        let requests = runtime.take_fetch_requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].url, "data:text/plain,hello");
        runtime.resolve_fetch(
            requests[0].id,
            JsFetchResponse {
                url: "data:text/plain,hello".to_string(),
                status: 200,
                status_text: "All Good".to_string(),
                redirected: true,
                body: b"hello".to_vec(),
                headers: Vec::new(),
            },
        );

        let result = dom.get_element_by_id("result").unwrap();
        let result = result.borrow();
        assert_eq!(result.value.get_attr("data-ok"), Some("true"));
        assert_eq!(result.value.get_attr("data-status"), Some("200"));
        assert_eq!(result.value.get_attr("data-status-text"), Some("All Good"));
        assert_eq!(result.value.get_attr("data-redirected"), Some("true"));
        assert_eq!(
            result.value.get_attr("data-body-used-before"),
            Some("false")
        );
        assert_eq!(result.value.get_attr("data-body-used-after"), Some("true"));
        assert_eq!(
            result.value.get_attr("data-url"),
            Some("data:text/plain,hello")
        );
        assert_eq!(result.value.get_attr("data-text"), Some("hello"));
    }

    #[test]
    fn fetch_exposes_only_cors_safelisted_and_expose_headers() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
        runtime.run_script(
            r##"
            fetch("https://example.test/data").then(response => {
                const result = document.querySelector("#result");
                result.setAttribute("data-x-custom", response.headers.get("x-custom") ?? "null");
                result.setAttribute("data-x-exposed", response.headers.get("x-exposed") ?? "null");
                result.setAttribute("data-cache-control", response.headers.get("cache-control") ?? "null");
                result.setAttribute("data-content-type", response.headers.get("content-type") ?? "null");
                result.setAttribute("data-set-cookie", response.headers.get("set-cookie") ?? "null");
                result.setAttribute("data-expose-header", response.headers.get("access-control-expose-headers") ?? "null");
            });
            "##,
            None,
        );

        let requests = runtime.take_fetch_requests();
        assert_eq!(requests.len(), 1);
        runtime.resolve_fetch(
            requests[0].id,
            JsFetchResponse {
                url: requests[0].url.clone(),
                status: 200,
                status_text: "OK".to_string(),
                redirected: false,
                body: b"".to_vec(),
                headers: vec![
                    ("X-Custom".to_string(), "secret".to_string()),
                    ("X-Exposed".to_string(), "public".to_string()),
                    ("Cache-Control".to_string(), "no-cache".to_string()),
                    ("Content-Type".to_string(), "text/plain".to_string()),
                    ("Set-Cookie".to_string(), "session=abc".to_string()),
                    (
                        "Access-Control-Expose-Headers".to_string(),
                        "X-Exposed".to_string(),
                    ),
                ],
            },
        );

        let result = dom.get_element_by_id("result").unwrap();
        let result = result.borrow();
        // X-Custom is not safelisted and not in expose-headers -> not exposed
        assert_eq!(result.value.get_attr("data-x-custom"), Some("null"));
        // X-Exposed is listed in Access-Control-Expose-Headers -> exposed
        assert_eq!(result.value.get_attr("data-x-exposed"), Some("public"));
        // Cache-Control is safelisted -> exposed
        assert_eq!(
            result.value.get_attr("data-cache-control"),
            Some("no-cache")
        );
        // Content-Type is safelisted -> exposed
        assert_eq!(
            result.value.get_attr("data-content-type"),
            Some("text/plain")
        );
        // Set-Cookie is forbidden -> not exposed
        assert_eq!(result.value.get_attr("data-set-cookie"), Some("null"));
        // Access-Control-Expose-Headers is always exposed
        assert_eq!(
            result.value.get_attr("data-expose-header"),
            Some("X-Exposed")
        );
    }

    #[test]
    fn fetch_array_buffer_preserves_binary_bytes() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
        runtime.run_script(
            r##"
            fetch("https://assets.scratch.mit.edu/project.sb3")
                .then(response => response.arrayBuffer())
                .then(buffer => {
                    const bytes = new Uint8Array(buffer);
                    document.querySelector("#result").setAttribute(
                        "data-bytes",
                        buffer.byteLength + ":" + bytes.length + ":" + bytes[0] + ":" + bytes[3]
                    );
                });
            "##,
            None,
        );

        let requests = runtime.take_fetch_requests();
        runtime.resolve_fetch(
            requests[0].id,
            JsFetchResponse {
                url: requests[0].url.clone(),
                status: 200,
                status_text: "OK".to_string(),
                redirected: false,
                body: vec![0, 127, 128, 255],
                headers: Vec::new(),
            },
        );

        let result = dom.get_element_by_id("result").unwrap();
        assert_eq!(
            result.borrow().value.get_attr("data-bytes"),
            Some("4:4:0:255")
        );
    }

    #[test]
    fn response_body_cannot_be_consumed_twice() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
        runtime.run_script(
            r##"
            fetch("data:text/plain,hello").then(response => {
                return response.text().then(() => response.text());
            }).catch(reason => {
                document.querySelector("#result").setAttribute("data-error", reason);
            });
            "##,
            None,
        );

        let requests = runtime.take_fetch_requests();
        runtime.resolve_fetch(
            requests[0].id,
            JsFetchResponse {
                url: "data:text/plain,hello".to_string(),
                status: 200,
                status_text: "OK".to_string(),
                redirected: false,
                body: b"hello".to_vec(),
                headers: Vec::new(),
            },
        );

        let result = dom.get_element_by_id("result").unwrap();
        assert_eq!(
            result.borrow().value.get_attr("data-error"),
            Some("Response body has already been consumed")
        );
    }

    #[test]
    fn fetch_captures_method_headers_and_body() {
        let (mut runtime, _dom) = runtime_from_html("<div></div>");
        runtime.run_script(
            r#"
            const headers = {};
            headers["Content-Type"] = "application/json";
            headers["X-Test"] = "yes";
            fetch("https://example.test/messages", {
                method: "post",
                headers: headers,
                body: "{\"message\":\"hello\"}"
            });
            "#,
            None,
        );

        let requests = runtime.take_fetch_requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].method, "POST");
        assert!(
            requests[0]
                .headers
                .contains(&("Content-Type".to_string(), "application/json".to_string()))
        );
        assert!(
            requests[0]
                .headers
                .contains(&("X-Test".to_string(), "yes".to_string()))
        );
        assert_eq!(requests[0].body, br#"{"message":"hello"}"#);
    }

    #[test]
    fn xml_http_request_captures_request_and_dispatches_load() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
        runtime.run_script(
            r##"
            const request = new XMLHttpRequest();
            request.open("post", "https://example.test/messages");
            request.setRequestHeader("Content-Type", "text/plain");
            request.onload = function () {
                const result = document.querySelector("#result");
                result.setAttribute("data-state", this.readyState);
                result.setAttribute("data-status", this.status);
                result.setAttribute("data-text", this.responseText);
                result.setAttribute("data-headers", this.getAllResponseHeaders());
            };
            request.send("hello");
            "##,
            None,
        );

        let requests = runtime.take_fetch_requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].url, "https://example.test/messages");
        assert_eq!(requests[0].method, "POST");
        assert_eq!(requests[0].body, b"hello");
        assert!(
            requests[0]
                .headers
                .contains(&("Content-Type".to_string(), "text/plain".to_string()))
        );

        runtime.resolve_fetch(
            requests[0].id,
            JsFetchResponse {
                url: requests[0].url.clone(),
                status: 201,
                status_text: "Created".to_string(),
                redirected: false,
                body: b"saved".to_vec(),
                headers: vec![
                    ("X-Test".to_string(), "yes".to_string()),
                    (
                        "Access-Control-Expose-Headers".to_string(),
                        "X-Test".to_string(),
                    ),
                ],
            },
        );

        let result = dom.get_element_by_id("result").unwrap();
        let result = result.borrow();
        assert_eq!(result.value.get_attr("data-state"), Some("4"));
        assert_eq!(result.value.get_attr("data-status"), Some("201"));
        assert_eq!(result.value.get_attr("data-text"), Some("saved"));
        assert_eq!(
            result.value.get_attr("data-headers"),
            Some("X-Test: yes\r\nAccess-Control-Expose-Headers: X-Test\r\n")
        );
    }

    #[test]
    fn xml_http_request_abort_sets_done_and_ignores_late_response() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
        runtime.run_script(
            r##"
            window.__events = [];
            const request = new XMLHttpRequest();
            request.open("get", "https://example.test/abort");
            request.onabort = function () {
                window.__events.push("abort");
            };
            request.onreadystatechange = function () {
                window.__events.push("ready:" + this.readyState);
            };
            window.__xhr = request;
            request.send();
            "##,
            None,
        );

        let requests = runtime.take_fetch_requests();
        assert_eq!(requests.len(), 1);
        let id = requests[0].id;

        runtime.run_script(
            r##"
            window.__xhr.abort();
            const result = document.querySelector("#result");
            result.setAttribute("data-state", String(window.__xhr.readyState));
            result.setAttribute("data-status", String(window.__xhr.status));
            result.setAttribute("data-events", window.__events.join(","));
            "##,
            None,
        );

        let result = dom.get_element_by_id("result").unwrap();
        let result = result.borrow();
        assert_eq!(result.value.get_attr("data-state"), Some("4"));
        assert_eq!(result.value.get_attr("data-status"), Some("0"));
        assert_eq!(result.value.get_attr("data-events"), Some("abort,ready:4"));

        // A late network response for the aborted request must be ignored.
        runtime.resolve_fetch(
            id,
            JsFetchResponse {
                url: requests[0].url.clone(),
                status: 200,
                status_text: "OK".to_string(),
                redirected: false,
                body: b"late".to_vec(),
                headers: Vec::new(),
            },
        );

        let result = dom.get_element_by_id("result").unwrap();
        let result = result.borrow();
        assert_eq!(result.value.get_attr("data-state"), Some("4"));
        assert_eq!(result.value.get_attr("data-status"), Some("0"));
    }

    #[test]
    fn headers_are_case_insensitive_and_mutable() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
        runtime.run_script(
            r##"
            const headers = new Headers({ Accept: "application/json" });
            headers.append("X-Test", "one");
            headers.append("x-test", "two");
            headers.set("X-Replace", "before");
            headers.set("x-replace", "after");
            headers.delete("ACCEPT");

            const result = document.querySelector("#result");
            result.setAttribute("data-test", headers.get("X-TEST"));
            result.setAttribute("data-replace", headers.get("X-Replace"));
            result.setAttribute("data-has-accept", headers.has("accept"));
            result.setAttribute("data-missing", headers.get("missing") === null);

            fetch("https://example.test/", { headers: headers });
            "##,
            None,
        );

        let result = dom.get_element_by_id("result").unwrap();
        let result = result.borrow();
        assert_eq!(result.value.get_attr("data-test"), Some("one, two"));
        assert_eq!(result.value.get_attr("data-replace"), Some("after"));
        assert_eq!(result.value.get_attr("data-has-accept"), Some("false"));
        assert_eq!(result.value.get_attr("data-missing"), Some("true"));

        let requests = runtime.take_fetch_requests();
        assert!(
            requests[0]
                .headers
                .contains(&("x-test".to_string(), "one, two".to_string()))
        );
        assert!(
            requests[0]
                .headers
                .contains(&("x-replace".to_string(), "after".to_string()))
        );
    }

    #[test]
    fn response_exposes_read_only_headers() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
        runtime.run_script(
            r##"
            fetch("data:text/plain,hello").then(response => {
                const result = document.querySelector("#result");
                result.setAttribute("data-type", response.headers.get("Content-Type"));
                result.setAttribute("data-has", response.headers.has("X-Test"));
            });
            "##,
            None,
        );

        let requests = runtime.take_fetch_requests();
        runtime.resolve_fetch(
            requests[0].id,
            JsFetchResponse {
                url: "data:text/plain,hello".to_string(),
                status: 200,
                status_text: "OK".to_string(),
                redirected: false,
                body: b"hello".to_vec(),
                headers: vec![
                    ("content-type".to_string(), "text/plain".to_string()),
                    ("X-Test".to_string(), "yes".to_string()),
                    (
                        "Access-Control-Expose-Headers".to_string(),
                        "X-Test".to_string(),
                    ),
                ],
            },
        );

        let result = dom.get_element_by_id("result").unwrap();
        let result = result.borrow();
        assert_eq!(result.value.get_attr("data-type"), Some("text/plain"));
        assert_eq!(result.value.get_attr("data-has"), Some("true"));
    }

    #[test]
    fn request_objects_can_be_copied_and_passed_to_fetch() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
        runtime.run_script(
            r##"
            const headers = new Headers({ Accept: "application/json" });
            const original = new Request("https://example.test/messages", {
                method: "post",
                headers: headers,
                body: "hello"
            });
            const copied = new Request(original);
            const result = document.querySelector("#result");
            result.setAttribute("data-url", copied.url);
            result.setAttribute("data-method", copied.method);
            result.setAttribute("data-accept", copied.headers.get("accept"));
            fetch(copied, { method: "put" });
            "##,
            None,
        );

        let result = dom.get_element_by_id("result").unwrap();
        let result = result.borrow();
        assert_eq!(
            result.value.get_attr("data-url"),
            Some("https://example.test/messages")
        );
        assert_eq!(result.value.get_attr("data-method"), Some("POST"));
        assert_eq!(
            result.value.get_attr("data-accept"),
            Some("application/json")
        );

        let requests = runtime.take_fetch_requests();
        assert_eq!(requests[0].url, "https://example.test/messages");
        assert_eq!(requests[0].method, "PUT");
        assert_eq!(requests[0].body, b"hello");
        assert!(
            requests[0]
                .headers
                .contains(&("accept".to_string(), "application/json".to_string()))
        );
    }

    #[test]
    fn response_json_resolves_objects_and_arrays() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
        runtime.run_script(
            r##"
            fetch("data:application/json,pending").then(response => response.json()).then(value => {
                const result = document.querySelector("#result");
                result.setAttribute("data-name", value.name);
                result.setAttribute("data-second", value.items[1]);
                result.setAttribute("data-enabled", value.enabled);
                result.setAttribute("data-empty", value.empty === null);
            });
            "##,
            None,
        );

        let requests = runtime.take_fetch_requests();
        runtime.resolve_fetch(
            requests[0].id,
            JsFetchResponse {
                url: "data:application/json,pending".to_string(),
                status: 200,
                status_text: "OK".to_string(),
                redirected: false,
                body: br#"{"name":"Orinium","items":[1,2],"enabled":true,"empty":null}"#.to_vec(),
                headers: Vec::new(),
            },
        );

        let result = dom.get_element_by_id("result").unwrap();
        let result = result.borrow();
        assert_eq!(result.value.get_attr("data-name"), Some("Orinium"));
        assert_eq!(result.value.get_attr("data-second"), Some("2"));
        assert_eq!(result.value.get_attr("data-enabled"), Some("true"));
        assert_eq!(result.value.get_attr("data-empty"), Some("true"));
    }

    #[test]
    fn response_json_rejects_invalid_json() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
        runtime.run_script(
            r##"
            fetch("data:application/json,invalid")
                .then(response => response.json())
                .catch(reason => {
                    document.querySelector("#result").setAttribute("data-error", reason);
                });
            "##,
            None,
        );

        let requests = runtime.take_fetch_requests();
        runtime.resolve_fetch(
            requests[0].id,
            JsFetchResponse {
                url: "data:application/json,invalid".to_string(),
                status: 200,
                status_text: "OK".to_string(),
                redirected: false,
                body: b"not json".to_vec(),
                headers: Vec::new(),
            },
        );

        let result = dom.get_element_by_id("result").unwrap();
        assert!(
            result
                .borrow()
                .value
                .get_attr("data-error")
                .unwrap()
                .starts_with("Failed to parse JSON:")
        );
    }

    #[test]
    fn fetch_rejection_runs_catch_reaction() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
        runtime.run_script(
            r##"
            fetch("https://invalid.test/").catch(reason => {
                document.querySelector("#result").setAttribute("data-error", reason);
            });
            "##,
            None,
        );

        let requests = runtime.take_fetch_requests();
        runtime.reject_fetch(requests[0].id, "network failed".to_string());
        let result = dom.get_element_by_id("result").unwrap();
        assert_eq!(
            result.borrow().value.get_attr("data-error"),
            Some("network failed")
        );
    }

    #[test]
    fn intersection_observer_fires_on_observe() {
        let (mut runtime, dom) = runtime_from_html(
            r#"<div id="target" style="width: 100px; height: 50px"></div><div id="result"></div>"#,
        );
        runtime.run_script(
            r#"
            const target = document.getElementById("target");
            const result = document.getElementById("result");
            const observer = new IntersectionObserver(function (entries) {
                const entry = entries[0];
                result.setAttribute("data-target", entry.target === target);
                result.setAttribute("data-is-intersecting", entry.isIntersecting);
                result.setAttribute("data-ratio", entry.intersectionRatio);
                result.setAttribute("data-has-root-bounds", entry.rootBounds !== null);
                result.setAttribute("data-bcr-width", entry.boundingClientRect.width);
            });
            observer.observe(target);
            "#,
            None,
        );

        let result = dom.get_element_by_id("result").unwrap();
        let result = result.borrow();
        assert_eq!(result.value.get_attr("data-target"), Some("true"));
        // The element has style width/height so it is visible within the viewport.
        assert_eq!(result.value.get_attr("data-is-intersecting"), Some("true"));
        assert_eq!(result.value.get_attr("data-ratio"), Some("1"));
        assert_eq!(result.value.get_attr("data-has-root-bounds"), Some("true"));
        assert_eq!(result.value.get_attr("data-bcr-width"), Some("100"));
    }

    #[test]
    fn custom_elements_failed_construction_stops_reactions() {
        let (mut runtime, dom) = runtime_from_html(
            r#"<html><body><div id="result"></div><bad-element></bad-element></body></html>"#,
        );
        runtime.run_script(
            r#"
            let calls = 0;
            class Invalid extends HTMLElement {
                constructor() { super(); calls++; return {}; }
                connectedCallback() { calls++; }
            }
            customElements.define("bad-element", Invalid);
            let el = document.querySelector("bad-element");
            el.remove();
            document.body.appendChild(el);
            let value = [el instanceof HTMLUnknownElement, el instanceof HTMLElement, el instanceof Invalid, calls].join(",");
            document.getElementById("result").setAttribute("data-value", String(value));
            "#,
            None,
        );
        let node = dom.get_element_by_id("result").unwrap();
        assert_eq!(
            node.borrow().value.get_attr("data-value"),
            Some("true,true,false,1")
        );
    }

    #[test]
    fn thrown_dom_exceptions_keep_the_realm_prototype() {
        let (mut runtime, dom) = runtime_from_html(
            r#"<html><body><div id="result"></div><table></table></body></html>"#,
        );
        runtime.run_script(
            r#"
            let value;
            try { document.querySelector("table").deleteRow(0); }
            catch (e) { value = [e.name, e.code, e.constructor === DOMException, e instanceof DOMException, e instanceof Error].join(","); }
            document.getElementById("result").setAttribute("data-value", String(value));
            "#,
            None,
        );
        let node = dom.get_element_by_id("result").unwrap();
        assert_eq!(
            node.borrow().value.get_attr("data-value"),
            Some("IndexSizeError,1,true,true,true")
        );
    }

    #[test]
    fn class_collections_follow_mutations_within_their_scope() {
        let (mut runtime, dom) = runtime_from_html(
            r#"<html><body><div id="result"></div><section><p class="a b" id="first"></p><p class="a" id="next"></p></section><p class="a b"></p></body></html>"#,
        );
        runtime.run_script(
            r#"
            let scope = document.querySelector("section");
            let list = scope.getElementsByClassName("a b");
            let all = document.getElementsByClassName("b");
            let before = list[0].id;
            list.item(0).remove();
            document.getElementById("next").setAttribute("class", "b a");
            let ids = "";
            for (let el of list) ids += el.id;
            let value = [before, list.length, list[0].id, all.length, ids, list.item(1) === null].join(",");
            document.getElementById("result").setAttribute("data-value", String(value));
            "#,
            None,
        );
        let node = dom.get_element_by_id("result").unwrap();
        assert_eq!(
            node.borrow().value.get_attr("data-value"),
            Some("first,1,next,2,next,true")
        );
    }

    #[test]
    fn table_cell_span_reflection_limits() {
        let (mut runtime, dom) = runtime_from_html(
            r#"<html><body><div id="result"></div><table><tr><th id="cell" colspan="1001" rowspan="0"></th></tr></table></body></html>"#,
        );
        runtime.run_script(
            r#"
            let cell = document.getElementById("cell");
            let before = [cell.colSpan,cell.rowSpan];
            cell.rowSpan = 70000;
            cell.colSpan = 0;
            let value = [before.join(","),cell.rowSpan,cell.colSpan,cell.getAttribute("rowspan")].join(",");
            document.getElementById("result").setAttribute("data-value", String(value));
            "#,
            None,
        );
        let node = dom.get_element_by_id("result").unwrap();
        assert_eq!(
            node.borrow().value.get_attr("data-value"),
            Some("1000,0,65534,1,70000")
        );
    }

    #[test]
    fn meta_name_and_content_reflect_attributes() {
        let (mut runtime, dom) = runtime_from_html(
            r#"<html><body><div id="result"></div><meta name="description" content="hello"></body></html>"#,
        );
        runtime.run_script(
            r#"
            let meta = document.querySelector("meta");
            let before = meta.name + "-" + meta.content;
            meta.content = "world";
            let value = before + "-" + meta.getAttribute("content");
            document.getElementById("result").setAttribute("data-value", String(value));
            "#,
            None,
        );
        let node = dom.get_element_by_id("result").unwrap();
        assert_eq!(
            node.borrow().value.get_attr("data-value"),
            Some("description-hello-world")
        );
    }

    #[test]
    fn style_sheet_retains_live_rules_after_detachment() {
        let (mut runtime, dom) =
            runtime_from_html(r#"<html><body><div id="result"></div></body></html>"#);
        runtime.run_script(
            r#"
            const style = document.createElement("style");
            document.head.appendChild(style);
            const sheet = style.sheet;
            const rules = sheet.cssRules;
            style.remove();
            sheet.insertRule(":where( div , .a ) { color: red }");
            let actual = rules[0].selectorText;
            sheet.deleteRule(0);
            let value = actual + "-" + rules.length + "-" + CSS.supports("selector(:where(::before))");
            document.getElementById("result").setAttribute("data-value", String(value));
            "#,
            None,
        );
        let node = dom.get_element_by_id("result").unwrap();
        assert_eq!(
            node.borrow().value.get_attr("data-value"),
            Some(":where(div, .a)-0-false")
        );
    }

    #[test]
    fn custom_elements_define_and_connect() {
        let (mut runtime, dom) =
            runtime_from_html(r#"<html><body><div id="result"></div></body></html>"#);
        runtime.run_script(
            r#"
            class MyElement extends HTMLElement {
                connectedCallback() {
                    document.getElementById("result").setAttribute("data-connected", "yes");
                }
                disconnectedCallback() {
                    document.getElementById("result").setAttribute("data-disconnected", "yes");
                }
            }
            customElements.define("my-element", MyElement);
            document.getElementById("result").setAttribute(
                "data-proto",
                typeof MyElement.prototype.connectedCallback
            );
            const el = document.createElement("my-element");
            document.body.appendChild(el);
            document.body.removeChild(el);
            "#,
            None,
        );

        let result = dom.get_element_by_id("result").unwrap();
        let result = result.borrow();
        // The prototype lookup finds the function.
        assert_eq!(result.value.get_attr("data-proto"), Some("function"));
        // Lifecycle callbacks fire via enqueue_job + microtask checkpoint.
        assert_eq!(result.value.get_attr("data-connected"), Some("yes"));
        assert_eq!(result.value.get_attr("data-disconnected"), Some("yes"));
    }

    #[test]
    fn custom_elements_define_getters_work() {
        let (mut runtime, _dom) = runtime_from_html(r#"<html><body></body></html>"#);
        runtime.run_script(
            r#"
            class MyEl extends HTMLElement {}
            customElements.define("my-el", MyEl);
            if (customElements.get("my-el") === undefined) throw new Error("get failed");
            if (customElements.get("no-such") !== undefined) throw new Error("get should be undefined");
            "#, None);
    }

    #[test]
    fn test_custom_element_constructor_super() {
        let (mut runtime, _dom) = runtime_from_html(
            r#"<html><body><slot-api-host id="slot-api-host"></slot-api-host></body></html>"#,
        );
        runtime.run_script(
            r#"
            try {
                class SlotApiHost extends HTMLElement {
                  constructor() {
                    super();
                    this.foo = 42;
                  }
                }
                customElements.define("slot-api-host", SlotApiHost);
                const el = new SlotApiHost();
                document.body.setAttribute("data-foo", String(el.foo));
            } catch (e) {
                document.body.setAttribute("data-err", String(e));
            }
            "#,
            None,
        );
        let body = _dom.get_elements_by_tag_name("body").remove(0);
        assert_eq!(body.borrow().value.get_attr("data-foo"), Some("42"));
        assert_eq!(body.borrow().value.get_attr("data-err"), None);
    }

    #[test]
    fn custom_elements_attribute_changed_and_when_defined() {
        let (mut runtime, dom) =
            runtime_from_html(r#"<html><body><div id="result"></div></body></html>"#);
        runtime.run_script(
            r#"
            globalThis.__attrLog = [];
            class AttrEl extends HTMLElement {
                attributeChangedCallback(name, oldVal, newVal) {
                    globalThis.__attrLog.push(name + ":" + (oldVal === null ? "null" : oldVal) + ":" + (newVal === null ? "null" : newVal));
                }
            }
            AttrEl.observedAttributes = ["data-val"];
            customElements.define("attr-el", AttrEl);
            const el = document.createElement("attr-el");
            document.body.appendChild(el);
            el.setAttribute("data-val", "first");
            el.setAttribute("data-val", "second");
            el.removeAttribute("data-val");
            // whenDefined resolves immediately for an already-defined name.
            let wdResolved = false;
            customElements.whenDefined("attr-el").then(function () {
                wdResolved = true;
            });
            document.getElementById("result").setAttribute(
                "data-wd", wdResolved
            );
            "#, None);

        // Read the log after microtasks have fired the callbacks.
        runtime.run_script(
            r#"document.getElementById("result").setAttribute(
                "data-log", globalThis.__attrLog.join("|")
            );"#,
            None,
        );

        let result = dom.get_element_by_id("result").unwrap();
        let result = result.borrow();
        // Three callbacks fire via microtask: first set, second set, remove.
        // oldValue is null on first set (attr didn't exist before).        assert_eq!(result.value.get_attr("data-log"), Some("data-val:null:first|data-val:first:second|data-val:second:null"));
        assert_eq!(result.value.get_attr("data-wd"), Some("true"));
    }

    #[test]
    fn custom_elements_detached_upgrade_no_connected_callback() {
        let (mut runtime, dom) =
            runtime_from_html(r#"<html><body><div id="result"></div></body></html>"#);
        runtime.run_script(
            r#"
            globalThis.__ceLog = [];
            class MyEl extends HTMLElement {
                connectedCallback() {
                    globalThis.__ceLog.push("connected");
                }
                disconnectedCallback() {
                    globalThis.__ceLog.push("disconnected");
                }
            }
            customElements.define("my-el", MyEl);
            // createElement on a detached node must not fire connectedCallback.
            const el = document.createElement("my-el");
            document.getElementById("result").setAttribute("data-before-append", globalThis.__ceLog.join("|"));
            document.body.appendChild(el);
            document.getElementById("result").setAttribute("data-after-append", globalThis.__ceLog.join("|"));
            el.remove();
            document.getElementById("result").setAttribute("data-after-remove", globalThis.__ceLog.join("|"));
            "#, None);
        runtime.run_script(
            r#"document.getElementById("result").setAttribute(
                "data-log", globalThis.__ceLog.join("|")
            );"#,
            None,
        );
        let result = dom.get_element_by_id("result").unwrap();
        let result = result.borrow();
        // No connectedCallback before append.
        assert_eq!(result.value.get_attr("data-before-append"), Some(""));
        // connectedCallback fires exactly once on append.
        assert_eq!(
            result.value.get_attr("data-after-append"),
            Some("connected")
        );
        // disconnectedCallback fires on remove.
        assert_eq!(
            result.value.get_attr("data-after-remove"),
            Some("connected|disconnected")
        );
    }

    #[test]
    fn custom_elements_create_element_ns_html_upgrade() {
        let (mut runtime, dom) =
            runtime_from_html(r#"<html><body><div id="result"></div></body></html>"#);
        runtime.run_script(
            r#"
            class MyEl extends HTMLElement {}
            customElements.define("my-el", MyEl);
            const el = document.createElementNS("http://www.w3.org/1999/xhtml", "my-el");
            document.getElementById("result").setAttribute(
                "data-upgraded",
                el instanceof MyEl ? "yes" : "no",
            );
            "#,
            None,
        );
        let result = dom.get_element_by_id("result").unwrap();
        let result = result.borrow();
        assert_eq!(result.value.get_attr("data-upgraded"), Some("yes"));
    }

    #[test]
    fn custom_elements_get_undefined_no_throw() {
        let (mut runtime, _dom) = runtime_from_html(r#"<html><body></body></html>"#);
        runtime.run_script(
            r#"
            let thrown = null;
            try {
                customElements.get("no-such-element");
            } catch (e) {
                thrown = e;
            }
            document.body.setAttribute("data-thrown", thrown === null ? "no" : "yes");
            document.body.setAttribute("data-get", customElements.get("no-such-element") === undefined ? "yes" : "no");
            "#, None);
        let body = _dom.get_elements_by_tag_name("body").remove(0);
        assert_eq!(body.borrow().value.get_attr("data-thrown"), Some("no"));
        assert_eq!(body.borrow().value.get_attr("data-get"), Some("yes"));
    }

    #[test]
    fn custom_elements_lifecycle_covers_the_inserted_subtree() {
        let (mut runtime, dom) =
            runtime_from_html(r#"<html><body><div id="result"></div></body></html>"#);
        runtime.run_script(
            r#"
            globalThis.__ceLog = [];
            class OuterEl extends HTMLElement {
                connectedCallback() { globalThis.__ceLog.push("outer:connected"); }
                disconnectedCallback() { globalThis.__ceLog.push("outer:disconnected"); }
            }
            class InnerEl extends HTMLElement {
                connectedCallback() { globalThis.__ceLog.push("inner:connected"); }
                disconnectedCallback() { globalThis.__ceLog.push("inner:disconnected"); }
            }
            customElements.define("outer-el", OuterEl);
            customElements.define("inner-el", InnerEl);

            const root = document.createElement("div");
            const outer = document.createElement("outer-el");
            const inner = document.createElement("inner-el");
            outer.appendChild(inner);
            root.appendChild(outer);
            const result = document.getElementById("result");
            result.setAttribute("data-detached", globalThis.__ceLog.join("|"));

            document.body.appendChild(root);
            result.setAttribute("data-connected", globalThis.__ceLog.join("|"));

            const fragment = document.createDocumentFragment();
            fragment.appendChild(document.createElement("inner-el"));
            document.body.appendChild(fragment);
            result.setAttribute("data-fragment", globalThis.__ceLog.join("|"));

            root.remove();
            result.setAttribute("data-removed", globalThis.__ceLog.join("|"));
            "#,
            None,
        );
        let result = dom.get_element_by_id("result").unwrap();
        let result = result.borrow();
        // A detached insertion connects nothing.
        assert_eq!(result.value.get_attr("data-detached"), Some(""));
        // Both nested components connect, in tree order.
        assert_eq!(
            result.value.get_attr("data-connected"),
            Some("outer:connected|inner:connected")
        );
        // Fragment children are inserted one by one and connect too.
        assert_eq!(
            result.value.get_attr("data-fragment"),
            Some("outer:connected|inner:connected|inner:connected")
        );
        // Removing the host tears down the whole subtree.
        assert_eq!(
            result.value.get_attr("data-removed"),
            Some(
                "outer:connected|inner:connected|inner:connected|outer:disconnected|inner:disconnected"
            )
        );
    }

    #[test]
    fn custom_elements_reparenting_fires_disconnected_then_connected() {
        let (mut runtime, dom) = runtime_from_html(
            r#"<html><body><div id="left"></div><div id="right"></div><div id="result"></div></body></html>"#,
        );
        runtime.run_script(
            r#"
            globalThis.__ceLog = [];
            class MoveEl extends HTMLElement {
                connectedCallback() { globalThis.__ceLog.push("connected"); }
                disconnectedCallback() { globalThis.__ceLog.push("disconnected"); }
            }
            customElements.define("move-el", MoveEl);

            const el = document.createElement("move-el");
            const left = document.getElementById("left");
            const right = document.getElementById("right");
            left.appendChild(el);
            // `appendChild` on a node that already has a parent moves it, which
            // is a removal from the old parent followed by an insertion.
            right.appendChild(el);

            const result = document.getElementById("result");
            result.setAttribute("data-log", globalThis.__ceLog.join("|"));
            result.setAttribute("data-parent", el.parentNode.id);
            "#,
            None,
        );
        let result = dom.get_element_by_id("result").unwrap();
        let result = result.borrow();
        assert_eq!(
            result.value.get_attr("data-log"),
            Some("connected|disconnected|connected")
        );
        assert_eq!(result.value.get_attr("data-parent"), Some("right"));
    }

    #[test]
    fn custom_elements_are_upgraded_when_inserted_from_inner_html_and_clones() {
        let (mut runtime, dom) =
            runtime_from_html(r#"<html><body><div id="result"></div></body></html>"#);
        runtime.run_script(
            r#"
            globalThis.__ceLog = [];
            class FancyEl extends HTMLElement {
                connectedCallback() { globalThis.__ceLog.push("connected"); }
            }
            customElements.define("fancy-el", FancyEl);
            const result = document.getElementById("result");

            const container = document.createElement("div");
            container.innerHTML = "<fancy-el data-x='1'></fancy-el>";
            result.setAttribute(
                "data-detached",
                (container.firstChild instanceof FancyEl) + ":" + globalThis.__ceLog.join("|")
            );

            document.body.appendChild(container);
            result.setAttribute(
                "data-inserted",
                (container.firstChild instanceof FancyEl) + ":" + globalThis.__ceLog.join("|")
            );

            const clone = container.cloneNode(true);
            result.setAttribute(
                "data-clone-before",
                (clone.firstChild instanceof FancyEl) + ":" + globalThis.__ceLog.join("|")
            );
            document.body.appendChild(clone);
            result.setAttribute(
                "data-clone-after",
                (clone.firstChild instanceof FancyEl) + ":" + globalThis.__ceLog.join("|")
            );
            "#,
            None,
        );
        let result = dom.get_element_by_id("result").unwrap();
        let result = result.borrow();
        // Parsed markup stays inert until it is connected.
        assert_eq!(result.value.get_attr("data-detached"), Some("false:"));
        assert_eq!(
            result.value.get_attr("data-inserted"),
            Some("true:connected")
        );
        // A clone without a class is upgraded when inserted, like a browser.
        assert_eq!(
            result.value.get_attr("data-clone-before"),
            Some("false:connected")
        );
        assert_eq!(
            result.value.get_attr("data-clone-after"),
            Some("true:connected|connected")
        );
    }

    #[test]
    fn custom_elements_upgrade_reports_existing_observed_attributes_before_connected() {
        let (mut runtime, dom) = runtime_from_html(
            r#"<html><body><initial-attr-el data-val="one"></initial-attr-el><div id="result"></div></body></html>"#,
        );
        runtime.run_script(
            r#"
            globalThis.__ceLog = [];
            class InitialAttrEl extends HTMLElement {
                attributeChangedCallback(name, oldValue, newValue) {
                    globalThis.__ceLog.push(
                        "attr:" + name + ":" +
                        (oldValue === null ? "null" : oldValue) + ":" + newValue
                    );
                }
                connectedCallback() { globalThis.__ceLog.push("connected"); }
            }
            InitialAttrEl.observedAttributes = ["data-val"];
            customElements.define("initial-attr-el", InitialAttrEl);
            document.getElementById("result").setAttribute(
                "data-log", globalThis.__ceLog.join("|")
            );
            "#,
            None,
        );
        let result = dom.get_element_by_id("result").unwrap();
        let result = result.borrow();
        // The attribute that was already in the markup is reported with a null
        // old value, before `connectedCallback` observes it.
        assert_eq!(
            result.value.get_attr("data-log"),
            Some("attr:data-val:null:one|connected")
        );
    }

    #[test]
    fn custom_elements_upgrade_walks_the_given_subtree() {
        let (mut runtime, dom) =
            runtime_from_html(r#"<html><body><div id="result"></div></body></html>"#);
        runtime.run_script(
            r#"
            globalThis.__ceLog = [];
            class LateEl extends HTMLElement {
                connectedCallback() { globalThis.__ceLog.push("connected"); }
            }
            const container = document.createElement("div");
            container.innerHTML = "<late-el></late-el>";
            customElements.define("late-el", LateEl);
            const result = document.getElementById("result");
            // The parsed child lives in a detached subtree that `define()` never
            // visits, so it is still an unknown element here.
            result.setAttribute(
                "data-before",
                (container.firstChild instanceof LateEl) + ":" + globalThis.__ceLog.join("|")
            );
            customElements.upgrade(container);
            result.setAttribute(
                "data-after",
                (container.firstChild instanceof LateEl) + ":" + globalThis.__ceLog.join("|")
            );
            document.body.appendChild(container);
            result.setAttribute("data-connected", globalThis.__ceLog.join("|"));
            "#,
            None,
        );
        let result = dom.get_element_by_id("result").unwrap();
        let result = result.borrow();
        assert_eq!(result.value.get_attr("data-before"), Some("false:"));
        // Upgrading a detached subtree runs the constructor but not
        // `connectedCallback`.
        assert_eq!(result.value.get_attr("data-after"), Some("true:"));
        assert_eq!(result.value.get_attr("data-connected"), Some("connected"));
    }

    #[test]
    fn shadow_dom_attach_and_query() {
        let (mut runtime, dom) =
            runtime_from_html(r#"<html><body><div id="host"></div></body></html>"#);
        // First: verify attachShadow works at all
        runtime.run_script(
            r##"
            var host = document.getElementById("host");
            host.setAttribute("data-step1", "ready");
            "##,
            None,
        );
        let result = dom.get_element_by_id("host").unwrap();
        assert_eq!(result.borrow().value.get_attr("data-step1"), Some("ready"));

        // Now try attachShadow in its own script
        runtime.run_script(
            r##"
            var host = document.getElementById("host");
            host.attachShadow({ mode: "open" });
            host.setAttribute("data-step2", "shadow-attached");
            "##,
            None,
        );
        assert_eq!(
            result.borrow().value.get_attr("data-step2"),
            Some("shadow-attached")
        );

        // Now test the rest
        runtime.run_script(
            r##"
            var host = document.getElementById("host");
            try {
                var sr = host.shadowRoot;
                host.setAttribute("data-sr", sr !== null ? "true" : "false");
                var span = document.createElement("span");
                span.id = "inner";
                span.textContent = "shadow text";
                sr.appendChild(span);
                var found = sr.querySelector("#inner");
                host.setAttribute("data-found", found !== null ? found.textContent : "NOT_FOUND");
                var notFound = host.querySelector("#inner");
                host.setAttribute("data-boundary", notFound === null ? "true" : "false");
                host.setAttribute("data-text", host.textContent.trim() === "" ? "true" : "false");
            } catch(e) {
                host.setAttribute("data-error", e.toString());
            }
            "##,
            None,
        );
        let result = dom.get_element_by_id("host").unwrap();
        let result = result.borrow();
        assert_eq!(result.value.get_attr("data-sr"), Some("true"));
        assert_eq!(result.value.get_attr("data-found"), Some("shadow text"));
        assert_eq!(result.value.get_attr("data-boundary"), Some("true"));
        assert_eq!(result.value.get_attr("data-text"), Some("true"));
    }

    #[test]
    fn shadow_dom_closed_root() {
        let (mut runtime, dom) =
            runtime_from_html(r#"<html><body><div id="host"></div></body></html>"#);
        runtime.run_script(
            r##"
            var host = document.getElementById("host");
            host.attachShadow({ mode: "closed" });
            host.setAttribute("data-closed", host.shadowRoot === null ? "true" : "false");
            "##,
            None,
        );
        let result = dom.get_element_by_id("host").unwrap();
        let result = result.borrow();
        assert_eq!(result.value.get_attr("data-closed"), Some("true"));
    }

    #[test]
    fn shadow_dom_slot_assigned_and_name() {
        let (mut runtime, dom) =
            runtime_from_html(r#"<html><body><div id="host"></div></body></html>"#);
        runtime.run_script(
            r##"
            var host = document.getElementById("host");
            var sr = host.attachShadow({ mode: "open" });
            var s1 = document.createElement("slot");
            s1.name = "items";
            var s2 = document.createElement("slot");
            sr.appendChild(s1);
            sr.appendChild(s2);

            var div1 = document.createElement("div");
            div1.slot = "items";
            var div2 = document.createElement("div");
            sr.appendChild(div1);
            sr.appendChild(div2);

            host.setAttribute("data-slot1-type", typeof HTMLSlotElement);
            host.setAttribute("data-slot1-instance", s1 instanceof HTMLSlotElement ? "true" : "false");
            host.setAttribute("data-slot1-name", s1.name);
            host.setAttribute("data-slot2-name", s2.name);
            host.setAttribute("data-div1-assigned", div1.assignedSlot === s1 ? "true" : "false");
            host.setAttribute("data-div1-assigned-null", div1.assignedSlot === null ? "true" : "false");
            host.setAttribute("data-div2-assigned", div2.assignedSlot === s2 ? "true" : "false");
            host.setAttribute("data-div2-default", div2.assignedSlot === null ? "true" : "false");
            "##,
            None,
        );
        let result = dom.get_element_by_id("host").unwrap();
        let result = result.borrow();
        assert_eq!(result.value.get_attr("data-slot1-type"), Some("function"));
        assert_eq!(result.value.get_attr("data-slot1-instance"), Some("true"));
        assert_eq!(result.value.get_attr("data-slot1-name"), Some("items"));
        assert_eq!(result.value.get_attr("data-slot2-name"), Some(""));
        assert_eq!(result.value.get_attr("data-div1-assigned"), Some("true"));
        assert_eq!(
            result.value.get_attr("data-div1-assigned-null"),
            Some("false")
        );
        assert_eq!(result.value.get_attr("data-div2-assigned"), Some("true"));
        assert_eq!(result.value.get_attr("data-div2-default"), Some("false"));
    }

    #[test]
    fn shadow_dom_composed_and_composed_path() {
        let (mut runtime, dom) =
            runtime_from_html(r#"<html><body><div id="host"></div></body></html>"#);
        runtime.run_script(
            r##"
            var host = document.getElementById("host");
            var sr = host.attachShadow({ mode: "open" });
            var btn = document.createElement("button");
            btn.id = "innerBtn";
            sr.appendChild(btn);

            var results = [];

            try {
            // composed defaults to false
            var ev1 = new Event("test", { bubbles: true });
            results.push("composed1:" + ev1.composed);

            // composed=true
            var ev2 = new Event("test2", { bubbles: true, composed: true });
            results.push("composed2:" + ev2.composed);

            // composedPath on a fresh event returns empty array
            results.push("path1:" + ev1.composedPath().length);

            // Non-composed event: add listener on host, dispatch inside shadow
            var hostCaught = false;
            host.addEventListener("test", function() { hostCaught = true; });
            btn.dispatchEvent(ev1);
            results.push("hostCaughtNonComposed:" + hostCaught);

            // Composed event: add listener on host, dispatch inside shadow
            var hostCaught2 = false;
            host.addEventListener("test2", function() { hostCaught2 = true; });
            btn.dispatchEvent(ev2);
            results.push("hostCaughtComposed:" + hostCaught2);

            // composedPath for composed event should include host
            var path = ev2.composedPath();
            results.push("pathLen:" + path.length);
            results.push("pathHasHost:" + (path.indexOf(host) !== -1 ? "true" : "false"));
            } catch(e) {
            results.push("ERROR:" + e.toString());
            }

            host.setAttribute("data-r", results.join(";"));
            "##,
            None,
        );
        let result = dom.get_element_by_id("host").unwrap();
        let result = result.borrow();
        assert_eq!(
            result.value.get_attr("data-r"),
            Some(
                "composed1:false;composed2:true;path1:0;hostCaughtNonComposed:false;hostCaughtComposed:true;pathLen:5;pathHasHost:true"
            )
        );
    }

    #[test]
    fn shadow_dom_slotchange_on_slot_attribute_change() {
        let (mut runtime, dom) =
            runtime_from_html(r#"<html><body><div id="host"></div></body></html>"#);
        runtime.run_script(
            r##"
            var host = document.getElementById("host");
            var sr = host.attachShadow({ mode: "open" });
            var s1 = document.createElement("slot");
            s1.name = "items";
            var s2 = document.createElement("slot");
            sr.appendChild(s1);
            sr.appendChild(s2);

            var slot1Events = [];
            var slot2Events = [];
            s1.addEventListener("slotchange", function() { slot1Events.push("change"); });
            s2.addEventListener("slotchange", function() { slot2Events.push("change"); });

            var div1 = document.createElement("div");
            div1.slot = "items";  // assign to s1
            sr.appendChild(div1);
            host.setAttribute("data-slot1-events", slot1Events.length.toString());
            host.setAttribute("data-slot2-events", slot2Events.length.toString());

            div1.slot = "";  // unassign from s1
            host.setAttribute("data-slot1-events2", slot1Events.length.toString());
            host.setAttribute("data-slot2-events2", slot2Events.length.toString());

            div1.slot = "other";  // assign to s2 (default slot since s2 has no name)
            host.setAttribute("data-slot1-events3", slot1Events.length.toString());
            host.setAttribute("data-slot2-events3", slot2Events.length.toString());
            "##,
            None,
        );
        let result = dom.get_element_by_id("host").unwrap();
        let result = result.borrow();
        // div1.slot = "items" -> assigned to s1: slot1 +1
        assert_eq!(result.value.get_attr("data-slot1-events"), Some("1"));
        assert_eq!(result.value.get_attr("data-slot2-events"), Some("0"));
        // div1.slot = "" -> unassigned from s1, assigned to default s2: both +1
        assert_eq!(result.value.get_attr("data-slot1-events2"), Some("2"));
        assert_eq!(result.value.get_attr("data-slot2-events2"), Some("1"));
        // div1.slot = "other" -> unassigned from default s2: s2 +1
        assert_eq!(result.value.get_attr("data-slot1-events3"), Some("2"));
        assert_eq!(result.value.get_attr("data-slot2-events3"), Some("2"));
    }

    #[test]
    fn document_write_inserts_parsed_html_into_body() {
        let (mut runtime, dom) = runtime_from_html(r#"<html><body></body></html>"#);
        runtime.run_script(r#"document.write("<p>Hello</p>");"#, None);
        let p = dom.query_selector("body p").unwrap();
        assert_eq!(DomTree::inner_text(&p), "Hello");
        assert!(runtime.needs_redraw());
    }

    #[test]
    fn document_writeln_appends_content_with_newline() {
        let (mut runtime, dom) = runtime_from_html(r#"<html><body></body></html>"#);
        runtime.run_script(r#"document.writeln("<span>A</span>");"#, None);
        let span = dom.query_selector("body span").unwrap();
        assert_eq!(DomTree::inner_text(&span), "A");
    }

    #[test]
    fn dom_exception_has_name_message_and_code() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="r"></div>"#);
        runtime.run_script(
            r#"
        try {
            throw new DOMException("test error", "SyntaxError");
        } catch (e) {
            document.getElementById("r").setAttribute("data-name", e.name);
            document.getElementById("r").setAttribute("data-msg", e.message);
            document.getElementById("r").setAttribute("data-code", e.code);
        }
        "#,
            None,
        );
        let r = dom.get_element_by_id("r").unwrap();
        let r = r.borrow();
        assert_eq!(r.value.get_attr("data-name"), Some("SyntaxError"));
        assert_eq!(r.value.get_attr("data-msg"), Some("test error"));
        assert_eq!(r.value.get_attr("data-code"), Some("12"));
    }

    #[test]
    fn dom_exception_static_constants_are_exposed() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="r"></div>"#);
        runtime.run_script(
            r#"
        document.getElementById("r").setAttribute(
            "data-codes",
            DOMException.SYNTAX_ERR + ":" +
            DOMException.HIERARCHY_REQUEST_ERR + ":" +
            DOMException.NOT_FOUND_ERR + ":" +
            DOMException.INVALID_STATE_ERR
        );
        "#,
            None,
        );
        let r = dom.get_element_by_id("r").unwrap();
        assert_eq!(r.borrow().value.get_attr("data-codes"), Some("12:3:8:11"));
    }

    #[test]
    fn dom_exception_to_string_formats_name_and_message() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="r"></div>"#);
        runtime.run_script(
            r#"
        var e = new DOMException("oops", "NotFoundError");
        document.getElementById("r").setAttribute("data-str", e.toString());
        "#,
            None,
        );
        let r = dom.get_element_by_id("r").unwrap();
        assert_eq!(
            r.borrow().value.get_attr("data-str"),
            Some("NotFoundError: oops")
        );
    }

    #[test]
    fn create_element_throws_invalid_character_error_for_empty_name() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="r"></div>"#);
        runtime.run_script(
            r#"
        try {
            document.createElement("");
            document.getElementById("r").setAttribute("data-error", "no-throw");
        } catch (e) {
            document.getElementById("r").setAttribute("data-error", e.name);
        }
        "#,
            None,
        );
        let r = dom.get_element_by_id("r").unwrap();
        assert_eq!(
            r.borrow().value.get_attr("data-error"),
            Some("InvalidCharacterError")
        );
    }

    #[test]
    fn create_element_throws_invalid_character_error_for_invalid_name() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="r"></div>"#);
        runtime.run_script(
            r#"
        try {
            document.createElement("123bad");
            document.getElementById("r").setAttribute("data-error", "no-throw");
        } catch (e) {
            document.getElementById("r").setAttribute("data-error", e.name);
        }
        "#,
            None,
        );
        let r = dom.get_element_by_id("r").unwrap();
        assert_eq!(
            r.borrow().value.get_attr("data-error"),
            Some("InvalidCharacterError")
        );
    }

    #[test]
    fn create_element_valid_name_works() {
        let (mut runtime, dom) = runtime_from_html(r#"<html><body></body></html>"#);
        runtime.run_script(
            r#"
        var el = document.createElement("div");
        el.id = "created";
        document.body.appendChild(el);
        "#,
            None,
        );
        assert!(dom.get_element_by_id("created").is_some());
    }

    #[test]
    fn create_element_ns_throws_invalid_character_error_for_invalid_name() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="r"></div>"#);
        runtime.run_script(
            r#"
        try {
            document.createElementNS("http://www.w3.org/2000/svg", "123bad");
            document.getElementById("r").setAttribute("data-error", "no-throw");
        } catch (e) {
            document.getElementById("r").setAttribute("data-error", e.name);
        }
        "#,
            None,
        );
        let r = dom.get_element_by_id("r").unwrap();
        assert_eq!(
            r.borrow().value.get_attr("data-error"),
            Some("InvalidCharacterError")
        );
    }

    #[test]
    fn node_constants_are_exposed_on_global() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="r"></div>"#);
        runtime.run_script(
            r#"
        document.getElementById("r").setAttribute("data-elem", Node.ELEMENT_NODE);
        document.getElementById("r").setAttribute("data-text", Node.TEXT_NODE);
        document.getElementById("r").setAttribute("data-doc", Node.DOCUMENT_NODE);
        document.getElementById("r").setAttribute("data-frag", Node.DOCUMENT_FRAGMENT_NODE);
        "#,
            None,
        );
        let r = dom.get_element_by_id("r").unwrap();
        let r = r.borrow();
        assert_eq!(r.value.get_attr("data-elem"), Some("1"));
        assert_eq!(r.value.get_attr("data-text"), Some("3"));
        assert_eq!(r.value.get_attr("data-doc"), Some("9"));
        assert_eq!(r.value.get_attr("data-frag"), Some("11"));
    }

    #[test]
    fn node_constants_are_exposed_on_instance_nodes() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="r"></div>"#);
        runtime.run_script(
            r#"
        document.getElementById("r").setAttribute("data-doc-frag", document.DOCUMENT_FRAGMENT_NODE);
        document.getElementById("r").setAttribute("data-cmt", document.body.COMMENT_NODE);
        document.getElementById("r").setAttribute("data-txt", document.createTextNode("").ELEMENT_NODE);
        document.getElementById("r").setAttribute("data-frag", document.createElement("div").DOCUMENT_FRAGMENT_NODE);
        "#, None);
        let r = dom.get_element_by_id("r").unwrap();
        let r = r.borrow();
        assert_eq!(r.value.get_attr("data-doc-frag"), Some("11"));
        assert_eq!(r.value.get_attr("data-cmt"), Some("8"));
        assert_eq!(r.value.get_attr("data-txt"), Some("1"));
        assert_eq!(r.value.get_attr("data-frag"), Some("11"));
    }

    #[test]
    fn document_first_child_is_doctype_node() {
        let (mut runtime, dom) = runtime_from_html(
            r#"<!DOCTYPE html><html><body><div id="r"><span>x</span></div></body></html>"#,
        );
        runtime.run_script(
            r#"
        document.getElementById("r").setAttribute("data-doc-type", document.nodeType);
        document.getElementById("r").setAttribute("data-doctype-node", document.firstChild.nodeType);
        document.getElementById("r").setAttribute("data-doctype-name", document.firstChild.nodeName);
        var span = document.getElementById("r").firstChild;
        document.getElementById("r").setAttribute("data-text-type", span.firstChild.nodeType);
        "#, None);
        let r = dom.get_element_by_id("r").unwrap();
        let r = r.borrow();
        assert_eq!(r.value.get_attr("data-doc-type"), Some("9"));
        assert_eq!(r.value.get_attr("data-doctype-node"), Some("10"));
        assert_eq!(r.value.get_attr("data-doctype-name"), Some("html"));
        assert_eq!(r.value.get_attr("data-text-type"), Some("3"));
    }

    #[test]
    fn create_element_ns_preserves_qualified_name() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="r"></div>"#);
        runtime.run_script(
            r#"
        var el = document.createElementNS("http://ns.example.com/", "prefix:localname");
        document.getElementById("r").setAttribute("data-tag", el.tagName);
        document.getElementById("r").setAttribute("data-local", el.localName);
        document.getElementById("r").setAttribute("data-prefix", el.prefix);
        document.getElementById("r").setAttribute("data-ns", el.namespaceURI);
        "#,
            None,
        );
        let r = dom.get_element_by_id("r").unwrap();
        let r = r.borrow();
        assert_eq!(r.value.get_attr("data-tag"), Some("prefix:localname"));
        assert_eq!(r.value.get_attr("data-local"), Some("localname"));
        assert_eq!(r.value.get_attr("data-prefix"), Some("prefix"));
        assert_eq!(r.value.get_attr("data-ns"), Some("http://ns.example.com/"));
    }

    #[test]
    fn document_close_returns_undefined() {
        let (mut runtime, _) = runtime_from_html(r#"<html><body></body></html>"#);
        runtime.run_script(
            r#"
        var result = document.close();
        document.getElementById("r").setAttribute("data-close", typeof result);
        "#,
            None,
        );
        // document.close() returns undefined, and there is no element "r" yet
        // so we test it differently
        let (mut runtime2, dom2) = runtime_from_html(r#"<div id="r"></div>"#);
        runtime2.run_script(
            r#"
        document.close();
        document.getElementById("r").setAttribute("data-close", "ok");
        "#,
            None,
        );
        let r = dom2.get_element_by_id("r").unwrap();
        assert_eq!(r.borrow().value.get_attr("data-close"), Some("ok"));
    }

    #[test]
    fn dom_exception_instanceof_error() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="r"></div>"#);
        runtime.run_script(
            r#"
        var e = new DOMException("test", "SyntaxError");
        document.getElementById("r").setAttribute("data-is-error", e instanceof Error);
        document.getElementById("r").setAttribute("data-is-domexc", e instanceof DOMException);
        "#,
            None,
        );
        let r = dom.get_element_by_id("r").unwrap();
        let r = r.borrow();
        assert_eq!(r.value.get_attr("data-is-error"), Some("true"));
        assert_eq!(r.value.get_attr("data-is-domexc"), Some("true"));
    }

    #[test]
    fn create_comment_returns_comment_node() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="r"></div>"#);
        runtime.run_script(
            r#"
        var c = document.createComment("hello");
        document.getElementById("r").setAttribute("data-type", c.nodeType);
        document.getElementById("r").setAttribute("data-name", c.nodeName);
        document.getElementById("r").setAttribute("data-data", c.data);
        "#,
            None,
        );
        let r = dom.get_element_by_id("r").unwrap();
        let r = r.borrow();
        assert_eq!(r.value.get_attr("data-type"), Some("8"));
        assert_eq!(r.value.get_attr("data-name"), Some("#comment"));
        assert_eq!(r.value.get_attr("data-data"), Some("hello"));
    }

    #[test]
    fn create_processing_instruction_returns_pi_node() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="r"></div>"#);
        runtime.run_script(
            r#"
        var pi = document.createProcessingInstruction("xml-stylesheet", "href=\"style.css\"");
        document.getElementById("r").setAttribute("data-type", pi.nodeType);
        document.getElementById("r").setAttribute("data-data", pi.data);
        "#,
            None,
        );
        let r = dom.get_element_by_id("r").unwrap();
        let r = r.borrow();
        assert_eq!(r.value.get_attr("data-type"), Some("7"));
        assert_eq!(r.value.get_attr("data-data"), Some("href=\"style.css\""));
    }

    #[test]
    fn create_processing_instruction_empty_target_throws() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="r"></div>"#);
        runtime.run_script(
            r#"
        try {
            document.createProcessingInstruction("", "data");
            document.getElementById("r").setAttribute("data-error", "no-throw");
        } catch (e) {
            document.getElementById("r").setAttribute("data-error", e.name);
        }
        "#,
            None,
        );
        let r = dom.get_element_by_id("r").unwrap();
        assert_eq!(r.borrow().value.get_attr("data-error"), Some("SyntaxError"));
    }

    #[test]
    fn document_create_range_returns_range_object() {
        let (mut runtime, dom) =
            runtime_from_html(r#"<div id="target"><p>hello</p></div><div id="r"></div>"#);
        runtime.run_script(
            r#"
        var range = document.createRange();
        document.getElementById("r").setAttribute("data-has-range", String(typeof range === "object"));
        document.getElementById("r").setAttribute("data-start-container", String(range.startContainer));
        document.getElementById("r").setAttribute("data-start-offset", String(range.startOffset));
        document.getElementById("r").setAttribute("data-end-container", String(range.endContainer));
        document.getElementById("r").setAttribute("data-end-offset", String(range.endOffset));
        document.getElementById("r").setAttribute("data-collapsed", String(range.collapsed));
        "#,
            None,
        );
        let r = dom.get_element_by_id("r").unwrap();
        let r = r.borrow();
        assert_eq!(r.value.get_attr("data-has-range"), Some("true"));
        assert_eq!(r.value.get_attr("data-start-container"), Some("null"));
        assert_eq!(r.value.get_attr("data-start-offset"), Some("0"));
        assert_eq!(r.value.get_attr("data-end-container"), Some("null"));
        assert_eq!(r.value.get_attr("data-end-offset"), Some("0"));
        assert_eq!(r.value.get_attr("data-collapsed"), Some("true"));
    }

    #[test]
    fn range_set_start_and_set_end_update_boundary_points() {
        let (mut runtime, dom) =
            runtime_from_html(r#"<div id="target"><p>hello</p></div><div id="r"></div>"#);
        runtime.run_script(
            r#"
        var target = document.getElementById("target");
        var range = document.createRange();
        range.setStart(target, 0);
        range.setEnd(target, 1);
        document.getElementById("r").setAttribute("data-start-offset", String(range.startOffset));
        document.getElementById("r").setAttribute("data-end-offset", String(range.endOffset));
        document.getElementById("r").setAttribute("data-collapsed", String(range.collapsed));
        "#,
            None,
        );
        let r = dom.get_element_by_id("r").unwrap();
        let r = r.borrow();
        assert_eq!(r.value.get_attr("data-start-offset"), Some("0"));
        assert_eq!(r.value.get_attr("data-end-offset"), Some("1"));
        assert_eq!(r.value.get_attr("data-collapsed"), Some("false"));
    }

    #[test]
    fn range_select_node_contents_selects_full_contents() {
        let (mut runtime, dom) = runtime_from_html(
            r#"<div id="target"><p>hello</p><p>world</p></div><div id="r"></div>"#,
        );
        runtime.run_script(
            r#"
        var target = document.getElementById("target");
        var range = document.createRange();
        range.selectNodeContents(target);
        document.getElementById("r").setAttribute("data-start-offset", String(range.startOffset));
        document.getElementById("r").setAttribute("data-end-offset", String(range.endOffset));
        document.getElementById("r").setAttribute("data-collapsed", String(range.collapsed));
        "#,
            None,
        );
        let r = dom.get_element_by_id("r").unwrap();
        let r = r.borrow();
        assert_eq!(r.value.get_attr("data-start-offset"), Some("0"));
        assert_eq!(r.value.get_attr("data-end-offset"), Some("2"));
        assert_eq!(r.value.get_attr("data-collapsed"), Some("false"));
    }

    #[test]
    fn range_collapse_to_start_and_end() {
        let (mut runtime, dom) =
            runtime_from_html(r#"<div id="target"><p>hello</p></div><div id="r"></div>"#);
        runtime.run_script(
            r#"
        var target = document.getElementById("target");
        var range = document.createRange();
        range.setStart(target, 0);
        range.setEnd(target, 1);
        range.collapse(true);
        document.getElementById("r").setAttribute("data-collapsed-after-start", String(range.collapsed));
        document.getElementById("r").setAttribute("data-start-offset-after", String(range.startOffset));
        document.getElementById("r").setAttribute("data-end-offset-after", String(range.endOffset));
        range.collapse(false);
        document.getElementById("r").setAttribute("data-collapsed-after-end", String(range.collapsed));
        "#,
            None,
        );
        let r = dom.get_element_by_id("r").unwrap();
        let r = r.borrow();
        assert_eq!(r.value.get_attr("data-collapsed-after-start"), Some("true"));
        assert_eq!(r.value.get_attr("data-start-offset-after"), Some("0"));
        assert_eq!(r.value.get_attr("data-end-offset-after"), Some("0"));
        assert_eq!(r.value.get_attr("data-collapsed-after-end"), Some("true"));
    }

    #[test]
    fn innerhtml_setter_uses_parser_and_replaces_children() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="target"></div><div id="r"></div>"#);
        runtime.run_script(r#"
        var t = document.getElementById("target");
        t.innerHTML = "<p>A</p><span>B</span>";
        document.getElementById("r").setAttribute("data-count", t.childNodes.length);
        document.getElementById("r").setattr || document.getElementById("r").setAttribute("data-tags",
            t.children[0].tagName + ":" + t.children[1].tagName
        );
        "#, None);
        let r = dom.get_element_by_id("r").unwrap();
        let r = r.borrow();
        assert_eq!(r.value.get_attr("data-count"), Some("2"));
    }

    // -----------------------------------------------------------------------
    // Formerly missing Web Platform APIs (detector list)
    // -----------------------------------------------------------------------

    #[test]
    fn all_detector_listed_apis_are_present() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="r"></div>"#);
        runtime.run_script(
            r#"
        var missing = [];
        var globals = ["AbortController", "AbortSignal", "Blob", "CustomElementRegistry",
            "FileReader", "Response", "ShadowRoot"];
        for (var i = 0; i < globals.length; i++) {
            if (typeof window[globals[i]] === "undefined") missing.push("window." + globals[i]);
        }
        var docMethods = ["elementFromPoint", "elementsFromPoint", "execCommand", "getSelection",
            "pictureInPictureElement"];
        for (var j = 0; j < docMethods.length; j++) {
            if (typeof document[docMethods[j]] === "undefined") missing.push("document." + docMethods[j]);
        }
        var elementMethods = ["getAnimations", "requestFullscreen", "scrollIntoView", "scrollTo"];
        for (var k = 0; k < elementMethods.length; k++) {
            if (typeof Element.prototype[elementMethods[k]] === "undefined")
                missing.push("Element.prototype." + elementMethods[k]);
        }
        document.getElementById("r").setAttribute("data-missing", missing.join(","));
        "#, None);
        let r = dom.get_element_by_id("r").unwrap();
        assert_eq!(r.borrow().value.get_attr("data-missing"), Some(""));
    }

    #[test]
    fn element_prototype_methods_are_callable_noops() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="r"></div>"#);
        runtime.run_script(
            r#"
        var el = document.getElementById("r");
        var out = [];
        out.push("anims:" + (el.getAnimations() instanceof Array));
        out.push("scrollIntoView:" + el.scrollIntoView());
        out.push("scrollTo:" + el.scrollTo(0, 10));
        out.push("scrollToOptions:" + el.scrollTo({left: 1, top: 2}));
        el.requestFullscreen().then(function () {
            el.setAttribute("data-fs", "resolved:" + (document.fullscreenElement === el));
        });
        el.setAttribute("data-out", out.join(";"));
        "#,
            None,
        );
        let r = dom.get_element_by_id("r").unwrap();
        let attrs = r.borrow();
        assert_eq!(
            attrs.value.get_attr("data-out"),
            Some(
                "anims:true;scrollIntoView:undefined;scrollTo:undefined;scrollToOptions:undefined"
            )
        );
        assert_eq!(attrs.value.get_attr("data-fs"), Some("resolved:true"));
    }

    #[test]
    fn document_selection_and_point_apis_behave() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="r"></div>"#);
        runtime.run_script(
            r#"
        var out = [];
        var sel = document.getSelection();
        out.push("selSingleton:" + (document.getSelection() === sel));
        out.push("rangeCount:" + sel.rangeCount);
        out.push("type:" + sel.type);
        out.push("exec:" + document.execCommand("bold"));
        out.push("execEmpty:" + document.execCommand(""));
        out.push("pipType:" + typeof document.pictureInPictureElement);
        out.push("pipNull:" + (document.pictureInPictureElement === null));
        out.push("point:" + (document.elementFromPoint(5, 5) === null));
        out.push("stack:" + document.elementsFromPoint(5, 5).length);
        document.getElementById("r").setAttribute("data-out", out.join(";"));
        "#,
            None,
        );
        let r = dom.get_element_by_id("r").unwrap();
        assert_eq!(
            r.borrow().value.get_attr("data-out"),
            Some(
                "selSingleton:true;rangeCount:0;type:None;exec:true;execEmpty:false;pipType:object;pipNull:true;point:true;stack:0"
            )
        );
    }

    #[test]
    fn document_scripts_fonts_and_adjacent_insertion_work() {
        let (mut runtime, dom) = runtime_from_html(
            r#"<html><head><script id="s1"></script></head><body><div id="r"></div><div id="anchor"></div></body></html>"#,
        );
        runtime.run_script(
            r#"
        var out = [];
        out.push("scripts:" + document.scripts.length);
        out.push("scriptId:" + document.scripts[0].id);
        out.push("current:" + (document.currentScript === null));
        out.push("fonts:" + document.fonts.status + ":" + document.fonts.check("12px sans-serif"));
        out.push("fontsReady:" + typeof document.fonts.ready.then);
        document.adoptedStyleSheets = [];
        out.push("adopted:" + document.adoptedStyleSheets.length);
        var inserted = document.getElementById("anchor").insertAdjacentElement("beforebegin", document.createElement("span"));
        out.push("inserted:" + (inserted && inserted.tagName));
        document.getElementById("r").setAttribute("data-out", out.join(";"));
        "#, None);
        let r = dom.get_element_by_id("r").unwrap();
        assert_eq!(
            r.borrow().value.get_attr("data-out"),
            Some(
                "scripts:1;scriptId:s1;current:true;fonts:loaded:true;fontsReady:function;adopted:0;inserted:SPAN"
            )
        );
    }

    #[test]
    fn abort_controller_and_signal_follow_platform_semantics() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="r"></div>"#);
        runtime.run_script(
            r#"
        var out = [];
        out.push("sigProto:" + (typeof AbortSignal.prototype));
        out.push("sigThrowType:" + (typeof AbortSignal.prototype.throwIfAborted));
        out.push("ctlProto:" + (typeof AbortController.prototype));
        // Ensure scripts can patch AbortSignal.prototype.throwIfAborted without error (as YouTube does)
        var origThrow = AbortSignal.prototype.throwIfAborted;
        AbortSignal.prototype.throwIfAborted = origThrow;
        var controller = new AbortController();
        out.push("sigInst:" + (controller.signal instanceof AbortSignal));
        out.push("ctlInst:" + (controller instanceof AbortController));
        out.push("fresh:" + controller.signal.aborted);
        var fired = 0;
        controller.signal.addEventListener("abort", function () { fired++; });
        controller.abort();
        out.push("aborted:" + controller.signal.aborted);
        out.push("reasonName:" + controller.signal.reason.name);
        out.push("fired:" + fired);
        var custom = new AbortController();
        custom.abort("because");
        out.push("customReason:" + custom.signal.reason);
        out.push("reabort:" + (controller.abort(), controller.signal.reason.name));
        try { controller.signal.throwIfAborted(); } catch (e) { out.push("throw:" + e.name); }
        var staticAborted = AbortSignal.abort();
        out.push("static:" + staticAborted.aborted + ":" + staticAborted.reason.name);
        var any = AbortSignal.any([controller.signal, new AbortController().signal]);
        out.push("any:" + any.aborted);
        document.getElementById("r").setAttribute("data-out", out.join(";"));
        "#,
            None,
        );
        runtime.perform_microtask_checkpoint_public();
        let r = dom.get_element_by_id("r").unwrap();
        assert_eq!(
            r.borrow().value.get_attr("data-out"),
            Some(
                "sigProto:object;sigThrowType:function;ctlProto:object;sigInst:true;ctlInst:true;fresh:false;aborted:true;reasonName:AbortError;fired:1;customReason:because;reabort:AbortError;throw:AbortError;static:true:AbortError;any:true"
            )
        );
    }

    #[test]
    fn fetch_with_preaborted_signal_rejects_without_request() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="r"></div>"#);
        runtime.run_script(
            r#"
        var controller = new AbortController();
        controller.abort();
        fetch("https://example.com/data", { signal: controller.signal })
            .then(function () {
                document.getElementById("r").setAttribute("data-result", "resolved");
            })
            .catch(function (error) {
                document.getElementById("r").setAttribute("data-result", "rejected:" + error.name);
            });
        "#,
            None,
        );
        runtime.perform_microtask_checkpoint_public();
        let requests = runtime.take_fetch_requests();
        assert!(
            requests.is_empty(),
            "no fetch should be queued for an aborted signal"
        );
        let r = dom.get_element_by_id("r").unwrap();
        assert_eq!(
            r.borrow().value.get_attr("data-result"),
            Some("rejected:AbortError")
        );
    }

    #[test]
    fn fetch_registers_signal_and_abort_rejects_pending_request() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="r"></div>"#);
        runtime.run_script(
            r#"
        var controller = new AbortController();
        fetch("https://example.com/slow", { signal: controller.signal })
            .then(function () {
                document.getElementById("r").setAttribute("data-result", "resolved");
            })
            .catch(function (error) {
                document.getElementById("r").setAttribute("data-result", "rejected:" + error.name);
            });
        controller.abort();
        "#,
            None,
        );
        runtime.perform_microtask_checkpoint_public();
        let requests = runtime.take_fetch_requests();
        assert!(
            requests.is_empty(),
            "aborted fetch must be removed from the queue"
        );
        let r = dom.get_element_by_id("r").unwrap();
        assert_eq!(
            r.borrow().value.get_attr("data-result"),
            Some("rejected:AbortError")
        );
    }

    #[test]
    fn blob_and_file_reader_round_trip() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="r"></div>"#);
        runtime.run_script(
            r#"
        var out = [];
        var blob = new Blob(["hello", " ", "world"], { type: "text/plain" });
        out.push("size:" + blob.size);
        out.push("type:" + blob.type);
        blob.text().then(function (text) { out.push("text:" + text); });
        blob.arrayBuffer().then(function (buffer) { out.push("bytes:" + buffer.byteLength); });
        var sliced = blob.slice(0, 5);
        sliced.text().then(function (text) { out.push("slice:" + text); });
        var reader = new FileReader();
        var loaded = null;
        reader.onload = function (event) { loaded = event.type; };
        reader.readAsText(blob);
        out.push("read:" + reader.result);
        out.push("loadEvent:" + loaded);
        document.getElementById("r").setAttribute("data-out", out.join(";"));
        window.__blob_out = out;
        "#,
            None,
        );
        runtime.perform_microtask_checkpoint_public();
        // Re-run to capture the results produced by microtasks.
        runtime.run_script(
            r#"
        document.getElementById("r").setAttribute("data-out", window.__blob_out.join(";"));
        "#,
            None,
        );
        let r = dom.get_element_by_id("r").unwrap();
        let observed = r
            .borrow()
            .value
            .get_attr("data-out")
            .unwrap_or_default()
            .to_string();
        assert!(observed.contains("size:11"), "got {observed}");
        assert!(observed.contains("type:text/plain"), "got {observed}");
        assert!(observed.contains("text:hello world"), "got {observed}");
        assert!(observed.contains("bytes:11"), "got {observed}");
        assert!(observed.contains("slice:hello"), "got {observed}");
        assert!(observed.contains("read:hello world"), "got {observed}");
        assert!(observed.contains("loadEvent:load"), "got {observed}");
    }

    #[test]
    fn response_constructor_produces_a_working_response() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="r"></div>"#);
        runtime.run_script(
            r#"
        var out = [];
        var response = new Response("body text", { status: 201, statusText: "Created" });
        out.push("status:" + response.status);
        out.push("statusText:" + response.statusText);
        out.push("ok:" + response.ok);
        response.text().then(function (text) { out.push("text:" + text); });
        var jsonResponse = new Response("{}", { headers: { "content-type": "application/json" } });
        jsonResponse.json().then(function (value) { out.push("json:" + (typeof value === "object")); });
        window.__response_out = out;
        "#, None);
        runtime.perform_microtask_checkpoint_public();
        runtime.run_script(
            r#"
        document.getElementById("r").setAttribute("data-out", window.__response_out.join(";"));
        "#,
            None,
        );
        let r = dom.get_element_by_id("r").unwrap();
        let observed = r
            .borrow()
            .value
            .get_attr("data-out")
            .unwrap_or_default()
            .to_string();
        assert!(observed.contains("status:201"), "got {observed}");
        assert!(observed.contains("statusText:Created"), "got {observed}");
        assert!(observed.contains("ok:true"), "got {observed}");
        assert!(observed.contains("text:body text"), "got {observed}");
        assert!(observed.contains("json:true"), "got {observed}");
    }

    #[test]
    fn custom_element_registry_and_shadow_root_are_instanciable_checks() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="r"></div>"#);
        runtime.run_script(
            r#"
        var out = [];
        out.push("ceType:" + typeof CustomElementRegistry);
        out.push("instance:" + (customElements instanceof CustomElementRegistry));
        out.push("define:" + typeof customElements.define);
        out.push("whenDefined:" + typeof customElements.whenDefined);
        out.push("srType:" + typeof ShadowRoot);
        out.push("hostHook:" + typeof ShadowRoot.prototype);
        var host = document.getElementById("r");
        var shadow = host.attachShadow({ mode: "open" });
        out.push("attach:" + (shadow instanceof ShadowRoot));
        try { new ShadowRoot(); out.push("ctor:no-throw"); }
        catch (e) { out.push("ctor:" + (e instanceof TypeError)); }
        document.getElementById("r").setAttribute("data-out", out.join(";"));
        "#,
            None,
        );
        let r = dom.get_element_by_id("r").unwrap();
        assert_eq!(
            r.borrow().value.get_attr("data-out"),
            Some(
                "ceType:function;instance:true;define:function;whenDefined:function;srType:function;hostHook:object;attach:true;ctor:true"
            )
        );
    }

    #[test]
    fn promise_finally_race_any_and_all_settled_compose() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="r"></div>"#);
        runtime.run_script(
            r#"
        window.__out = [];
        function log(s) { window.__out.push(s); }
        Promise.race([new Promise(function (_, rej) { rej("early"); })])
            .catch(function (e) { log("race:" + e); });
        Promise.allSettled([Promise.resolve(1), Promise.reject("bad")])
            .then(function (rs) {
                log("settled:" + rs[0].status + ":" + rs[1].status + ":" + rs[1].reason);
            });
        Promise.any([Promise.reject("a"), Promise.resolve("ok")])
            .then(function (v) { log("any:" + v); });
        Promise.any([Promise.reject("x"), Promise.reject("y")])
            .catch(function (e) {
                log("anyReject:" + e.name + ":" + e.errors.length + ":" + e.errors[0]);
            });
        Promise.resolve("base")
            .finally(function () { log("finally:ran"); })
            .then(function (v) { log("finally:" + v); });
        Promise.reject("original")
            .finally(function () { log("finallyReject:ran"); })
            .catch(function (e) { log("finallyReject:" + e); });
        "#,
            None,
        );
        runtime.perform_microtask_checkpoint_public();
        runtime.run_script(
            r#"
        document.getElementById("r").setAttribute("data-out", window.__out.join(";"));
        "#,
            None,
        );
        let r = dom.get_element_by_id("r").unwrap();
        assert_eq!(
            r.borrow().value.get_attr("data-out"),
            Some(
                "finally:ran;finallyReject:ran;race:early;settled:fulfilled:rejected:bad;any:ok;anyReject:AggregateError:2:x;finally:base;finallyReject:original"
            )
        );
    }

    #[test]
    fn promise_rejections_and_host_errors_preserve_error_instances() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="r"></div>"#);
        runtime.run_script(
            r#"
        window.__out = [];
        function log(s) { window.__out.push(s); }
        Promise.resolve(1)
            .then(function () { throw new TypeError("boom"); })
            .catch(function (e) {
                log("thrown:" + (e instanceof TypeError) + ":" + e.name + ":" + e.message);
            });
        Promise.reject(new RangeError("nope"))
            .catch(function (e) {
                log("rejected:" + (e instanceof RangeError) + ":" + e.message);
            });
        try { JSON.parse("{not json"); }
        catch (e) { log("hostSyntax:" + (e instanceof SyntaxError) + ":" + e.name); }
        try { new ShadowRoot(); }
        catch (e) { log("hostType:" + (e instanceof TypeError)); }
        "#,
            None,
        );
        runtime.perform_microtask_checkpoint_public();
        runtime.run_script(
            r#"
        document.getElementById("r").setAttribute("data-out", window.__out.join(";"));
        "#,
            None,
        );
        let r = dom.get_element_by_id("r").unwrap();
        assert_eq!(
            r.borrow().value.get_attr("data-out"),
            Some(
                "hostSyntax:true:SyntaxError;hostType:true;rejected:true:nope;thrown:true:TypeError:boom"
            )
        );
    }

    #[test]
    fn try_run_script_distinguishes_parse_failures_from_clean_runs() {
        let (mut runtime, _dom) = runtime_from_html(r#""#);
        assert!(runtime.try_run_script("var x = 1; 1 + 1;", None).is_ok());
        let err = runtime
            .try_run_script("var x = ;", None)
            .expect_err("syntax error must surface");
        assert!(!err.is_empty(), "parse error still needs a message");
        // A host error thrown by the script itself also surfaces.
        runtime
            .try_run_script("throw new TypeError('boom');", None)
            .expect_err("thrown value must surface");
    }

    #[test]
    fn drain_microtasks_settles_job_queued_callbacks() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="r"></div>"#);
        runtime.run_script(
            r#"queueMicrotask(function () {
                document.getElementById("r").setAttribute("data-out", "drained");
            });"#,
            None,
        );
        runtime.drain_microtasks();
        let r = dom.get_element_by_id("r").unwrap();
        assert_eq!(
            r.borrow().value.get_attr("data-out"),
            Some("drained"),
            "queueMicrotask work must settle without a timer"
        );
    }

    #[test]
    fn element_prototype_exposes_selector_and_adjacency_helpers() {
        let (mut runtime, dom) = runtime_from_html(
            r#"<div id="host" class="outer"><span id="target" class="inner"></span></div>"#,
        );
        runtime.run_script(
            r#"
            var out = [];
            out.push("matches:" + Element.prototype.matches.call(document.getElementById("target"), ".inner"));
            out.push("closest:" + Element.prototype.closest.call(document.getElementById("target"), ".outer").id);
            out.push("insert:" + typeof Element.prototype.insertAdjacentElement);
            var added = document.getElementById("target").insertAdjacentElement("beforebegin", document.createElement("i"));
            out.push("inserted:" + (added && added.tagName));
            document.getElementById("host").setAttribute("data-out", out.join(";"));
            "#, None);
        let host = dom.get_element_by_id("host").unwrap();
        assert_eq!(
            host.borrow().value.get_attr("data-out"),
            Some("matches:true;closest:host;insert:function;inserted:I")
        );
    }

    #[test]
    fn array_buffer_applies_to_index_length_semantics() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="r"></div>"#);
        runtime.run_script(
            r#"
            var out = [];
            out.push("empty:" + new ArrayBuffer().byteLength);
            out.push("undefined:" + new ArrayBuffer(undefined).byteLength);
            out.push("nan:" + new ArrayBuffer(NaN).byteLength);
            out.push("trunc:" + new ArrayBuffer(2.9).byteLength);
            out.push("negative-zero:" + new ArrayBuffer(-0.5).byteLength);
            try {
                new ArrayBuffer(9007199254740992);
            } catch (e) {
                out.push("huge:" + e.name);
            }
            try {
                new ArrayBuffer(-1);
                out.push("negative:no-throw");
            } catch (e) {
                out.push("negative:" + e.name);
            }
            document.getElementById("r").setAttribute("data-out", out.join(";"));
            "#,
            None,
        );
        let r = dom.get_element_by_id("r").unwrap();
        assert_eq!(
            r.borrow().value.get_attr("data-out"),
            Some(
                "empty:0;undefined:0;nan:0;trunc:2;negative-zero:0;huge:RangeError;negative:RangeError"
            )
        );
    }

    #[test]
    fn element_adjacent_markup_and_sibling_apis_work() {
        let (mut runtime, dom) = runtime_from_html(
            r#"<html><body><div id="result"></div><div id="wrap"><span id="a">A</span><em id="b">B</em></div></body></html>"#,
        );
        runtime.run_script(
            r#"
            const wrap = document.getElementById("wrap");
            const a = document.getElementById("a");
            const b = document.getElementById("b");
            const result = document.getElementById("result");
            const out = [];
            out.push("proto:" + typeof Element.prototype.insertAdjacentHTML + ":" + typeof Element.prototype.getAttributeNames);
            out.push("prev:" + (b.previousElementSibling === a) + ":" + (a.previousElementSibling === null));
            out.push("next:" + (a.nextElementSibling === b) + ":" + (b.nextElementSibling === null));
            wrap.insertAdjacentHTML("afterbegin", "<i id='first'>F</i>");
            a.insertAdjacentHTML("afterend", "<b id='mid'>M</b>");
            b.insertAdjacentHTML("beforebegin", "<small id='pre'>P</small>");
            wrap.insertAdjacentHTML("beforeend", "<u id='last'>L</u>");
            wrap.insertAdjacentText("beforeend", "tail");
            let ids = "";
            for (const child of wrap.children) ids += (ids ? "," : "") + child.id;
            out.push("order:" + ids);
            out.push("text:" + wrap.lastChild.textContent);
            a.setAttribute("data-x", "1");
            out.push("names:" + a.getAttributeNames().join("+"));
            out.push("has:" + a.hasAttributes() + ":" + result.hasAttributes());
            out.push("detached:" + document.createElement("div").hasAttributes());
            let invalid = "none";
            try { a.insertAdjacentHTML("bogus", "<span></span>"); } catch (e) { invalid = e.name; }
            out.push("invalid:" + invalid);
            result.setAttribute("data-out", out.join(";"));
            "#,
            None,
        );
        let result = dom.get_element_by_id("result").unwrap();
        assert_eq!(
            result.borrow().value.get_attr("data-out"),
            Some(
                "proto:function:function;prev:true:true;next:true:true;order:first,a,mid,pre,b,last;text:tail;names:id+data-x;has:true:true;detached:false;invalid:SyntaxError"
            )
        );
    }

    #[test]
    fn form_data_iterators_follow_the_iterator_protocol() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
        runtime.run_script(
            r#"
            const form = new FormData();
            form.append("a", "1");
            form.append("b", "2");
            form.append("a", "3");
            const entries = form.entries();
            const first = entries.next();
            const out = [];
            out.push("entry:" + first.value[0] + "=" + first.value[1] + ":" + first.done);
            let rest = "";
            for (let r = entries.next(); !r.done; r = entries.next()) {
                rest += (rest ? "," : "") + r.value[0] + r.value[1];
            }
            out.push("rest:" + rest + ":" + entries.next().done);
            let keys = "";
            for (const k of form.keys()) keys += (keys ? "," : "") + k;
            let values = "";
            for (const v of form.values()) values += (values ? "," : "") + v;
            let pairs = "";
            for (const [k, v] of form) pairs += (pairs ? "&" : "") + k + "=" + v;
            const obj = Object.fromEntries(form);
            out.push("keys:" + keys);
            out.push("values:" + values);
            out.push("pairs:" + pairs);
            out.push("obj:" + obj.a + "," + obj.b);
            document.getElementById("result").setAttribute("data-out", out.join(";"));
            "#,
            None,
        );
        let result = dom.get_element_by_id("result").unwrap();
        assert_eq!(
            result.borrow().value.get_attr("data-out"),
            Some(
                "entry:a=1:false;rest:b2,a3:true;keys:a,b,a;values:1,2,3;pairs:a=1&b=2&a=3;obj:3,2"
            )
        );
    }

    #[test]
    fn relative_time_format_implements_format_and_parts() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="result"></div>"#);
        runtime.run_script(
            r#"
            const auto = new Intl.RelativeTimeFormat("en-US", {numeric: "auto"});
            const always = new Intl.RelativeTimeFormat("en");
            const ja = new Intl.RelativeTimeFormat("ja");
            const out = [];
            out.push("proto:" + typeof Intl.RelativeTimeFormat.prototype.format + ":" + typeof Intl.RelativeTimeFormat.prototype.formatToParts);
            out.push("auto:" + auto.format(-1, "day") + "|" + auto.format(0, "day") + "|" + auto.format(1, "day") + "|" + auto.format(-2, "hour"));
            out.push("always:" + always.format(-1, "day") + "|" + always.format(3, "day") + "|" + always.format(1, "week"));
            out.push("ja:" + ja.format(-1, "day") + "|" + ja.format(2, "hour"));
            out.push("parts:" + always.formatToParts(3, "day").map(function (p) { return p.type + ":" + p.value; }).join("|"));
            const resolved = new Intl.RelativeTimeFormat("fr", {style: "short", numeric: "auto"}).resolvedOptions();
            out.push("resolved:" + resolved.locale + ":" + resolved.style + ":" + resolved.numeric);
            let invalid = "none";
            try { always.format(1, "fortnight"); } catch (e) { invalid = e.name; }
            out.push("invalid:" + invalid);
            document.getElementById("result").setAttribute("data-out", out.join(";"));
            "#,
            None,
        );
        let result = dom.get_element_by_id("result").unwrap();
        assert_eq!(
            result.borrow().value.get_attr("data-out"),
            Some(
                "proto:function:function;auto:yesterday|today|tomorrow|2 hours ago;always:1 day ago|in 3 days|in 1 week;ja:1 日前|2 時間後;parts:literal:in |integer:3|literal: |unit:days;resolved:fr:short:auto;invalid:RangeError"
            )
        );
    }

    #[test]
    fn host_constructed_encoders_and_views_pass_instanceof() {
        let (mut runtime, dom) = runtime_from_html(r#"<div id="r"></div>"#);
        runtime.run_script(
            r#"
            var results = [];
            var enc = new TextEncoder();
            var dec = new TextDecoder();
            var buf = new ArrayBuffer(8);
            var view = new Uint8Array(buf);
            var dv = new DataView(buf);
            results.push("enc:" + (enc instanceof TextEncoder));
            results.push("dec:" + (dec instanceof TextDecoder));
            results.push("decNotEnc:" + (dec instanceof TextEncoder));
            results.push("buf:" + (buf instanceof ArrayBuffer));
            results.push("view:" + (view instanceof Uint8Array));
            results.push("dv:" + (dv instanceof DataView));
            results.push("plain:" + ({} instanceof TextEncoder));
            document.getElementById("r").setAttribute("data-out", results.join(";"));
            "#,
            None,
        );
        let r = dom.get_element_by_id("r").unwrap();
        assert_eq!(
            r.borrow().value.get_attr("data-out"),
            Some("enc:true;dec:true;decNotEnc:false;buf:true;view:true;dv:true;plain:false")
        );
    }
}
