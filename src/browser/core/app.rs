//! Browser core: application entry and lifecycle manager.
//!
//! Responsibilities:
//! - Manage the window collection and each window's [`BrowserUi`].
//! - Forward winit window events to the owning window's UI.
//! - Coordinate network/resource loading and route responses to the owning window.
//!
//! Tab state, input handling, and rendering are delegated to [`BrowserUi`] /
//! [`BrowserRenderer`]; this type stays a thin orchestrator.
//!
//! Processing flow (high-level):
//! 1. Initialize platform components (system window, GPU renderer, network core).
//! 2. Create and register `BrowserUi` instances and navigate to initial URLs.
//! 3. Enter event loop: forward events -> delegate to `BrowserUi` -> route fetches.
//!
//! Example (for contributors / local testing):
//! ```no_run
//! use orinium_browser::browser::{BrowserApp, BrowserUi, Tab};
//!
//! let mut tab = Tab::default();
//! tab.navigate("resource:///test/test.html".parse().unwrap());
//! let mut app = BrowserApp::default();
//! app.set_default_ui(BrowserUi::with_tab(tab));
//! app.run().unwrap();
//! ```
//!
//! Developer notes:
//! - For parsing and layout details see `engine::html`, `engine::css`, and `engine::layouter`.
//! - For platform integration see `platform::{network, renderer, system}`.
//! - Keep public API small and document invariants for Tab lifecycle and fetch handling.

use anyhow::Result;
use std::collections::{HashMap, hash_map::DefaultHasher};
use std::hash::{Hash, Hasher};
use std::time::{SystemTime, UNIX_EPOCH};
use std::{env, io};
use url::Url;
use winit::event::WindowEvent;
use winit::window::WindowId;

use super::tab::FetchKind;
use super::ui::{BrowserUi, FetchParams};
use super::{BrowserCommand, resource_loader::BrowserResourceLoader};
use crate::browser::core::ui::TabId;
use crate::engine::origin::Origin;
use crate::engine::permissions::Permissions;
use crate::platform::network::{NetworkCore, NetworkRequest};
use crate::platform::renderer::draw_sink::DrawSink;
use crate::platform::system::App;
use crate::platform::system::shell::{BrowserHost, ShellCommand, WindowGeometry};

/// A resource fetch in flight from a tab.
pub(crate) struct PendingFetch {
    window_id: WindowId,
    tab_id: TabId,
    kind: FetchKind,
    url: Url,
    generation: u64,
    /// The origin of the frame that requested the resource.
    origin: Origin,
    /// The effective capabilities of the requesting frame, retained so the
    /// response can be handed back to the correct frame.
    permissions: Permissions,
}

pub(crate) struct PendingFetches {
    /// Maps generated fetch ids to the request they belong to.
    map: HashMap<usize, PendingFetch>,
    counter: usize,
}

impl PendingFetches {
    pub fn new() -> Self {
        Self {
            map: HashMap::new(),
            counter: 0,
        }
    }
    /// URLとFetchKindを受け取り、一意IDを生成して登録
    #[allow(clippy::too_many_arguments)]
    pub fn insert(
        &mut self,
        window_id: WindowId,
        tab_id: TabId,
        kind: FetchKind,
        url: Url,
        generation: u64,
        origin: Origin,
        permissions: Permissions,
    ) -> usize {
        self.counter += 1;

        let id = self.generate_id(&url);

        self.map.insert(
            id,
            PendingFetch {
                window_id,
                tab_id,
                kind,
                url,
                generation,
                origin,
                permissions,
            },
        );
        id
    }

    fn generate_id(&self, url: &Url) -> usize {
        // URLをハッシュ化
        let mut hasher = DefaultHasher::new();
        url.hash(&mut hasher);
        let url_hash = hasher.finish() as usize;

        // 現在時刻ナノ秒
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("Time went backwards")
            .as_nanos() as usize;

        // ナノ秒 XOR カウンタ XOR URLハッシュ
        now ^ self.counter ^ url_hash
    }

    pub fn remove(&mut self, id: usize) -> Option<PendingFetch> {
        self.map.remove(&id)
    }
}

/// Whether a fetch result captured at `fetch_generation` is stale for a tab
/// currently at `current_generation`.
///
/// A tab's generation is bumped on every navigation, so a result produced for a
/// previous document must be dropped rather than delivered to the new one. This
/// is a pure function so the decision can be tested directly, and kept as the
/// single place the staleness rule lives.
fn fetch_is_stale(current_generation: u64, fetch_generation: u64) -> bool {
    current_generation != fetch_generation
}

/// Main browser application struct.
///
/// Responsibilities:
/// - Manage the window collection and per-window [`BrowserUi`] instances.
/// - Forward winit window events to each window's UI.
/// - Coordinate resource loading and route fetched results to the owning window.
///
/// Tab state, input handling, and rendering are delegated to [`BrowserUi`] /
/// [`BrowserRenderer`].
///
/// Typical lifecycle:
/// 1. Construct `BrowserApp::new(...)`, which wires platform components (network, system).
/// 2. Create `Tab` objects, wrap them in a `BrowserUi`, and call `set_default_ui`.
/// 3. Call `run()` to start the event loop. Each loop iteration:
///    - Forward winit events to the owning window's `BrowserUi`.
///    - Tick the UI, forward fetch requests to the network, and route responses back.
///
/// Example usage:
/// ```no_run
/// use orinium_browser::browser::{BrowserApp, BrowserUi, Tab};
///
/// let mut tab = Tab::default();
/// tab.navigate("resource:///test/test.html".parse().unwrap());
/// let mut app = BrowserApp::default();
/// app.set_default_ui(BrowserUi::with_tab(tab));
/// app.run().unwrap();
/// ```
pub struct BrowserApp {
    /// Maps each window to its UI (tabs, input state, renderer).
    windows: HashMap<WindowId, BrowserUi>,
    /// Default window size used when opening a new window.
    default_window_size: (u32, u32),
    /// Default window title used when opening a new window.
    default_window_title: String,
    network: BrowserResourceLoader,
    pending_fetches: PendingFetches,
    /// UI used when the first window opens (if set before `run()`).
    default_ui: Option<BrowserUi>,
}

impl Default for BrowserApp {
    fn default() -> Self {
        Self::new((1280, 800), "Orinium Browser".to_string()).unwrap()
    }
}

impl BrowserApp {
    /// Starts the main browser event loop asynchronously.
    /// Returns an error if no default UI was set via `set_default_ui`.
    pub fn run(self) -> Result<()> {
        if self.default_ui.is_none() {
            anyhow::bail!("set_default_ui must be called before run()");
        }
        run_with_winit_backend(self)
    }

    /// Creates a new browser instance with the given default window size and title.
    /// Windows are registered later via `open_window`.
    pub fn new(
        default_window_size: (u32, u32),
        default_window_title: String,
    ) -> Result<Self, io::Error> {
        let network = BrowserResourceLoader::with_network(NetworkCore::new()?);

        Ok(Self {
            windows: HashMap::new(),
            default_window_size,
            default_window_title,
            network,
            pending_fetches: PendingFetches::new(),
            default_ui: None,
        })
    }

    /// Opens a window showing a caller-supplied UI.
    ///
    /// This is the in-process entry point used by embedders that build one UI
    /// per window. The [`BrowserHost`] port deliberately offers no such hook:
    /// the OS shell only knows how to describe a window, never what to put in
    /// it.
    pub fn open_window_with_ui(
        &mut self,
        window_id: WindowId,
        geometry: WindowGeometry,
        root_ui: BrowserUi,
    ) {
        self.register_window(window_id, &geometry, root_ui);
    }

    /// Registers a window with its per-window UI.
    fn register_window(
        &mut self,
        window_id: WindowId,
        geometry: &WindowGeometry,
        mut root_ui: BrowserUi,
    ) {
        root_ui.set_window(geometry.size, geometry.scale_factor, geometry.title.clone());
        if let Some(fetcher) = self.network.worker_script_fetcher() {
            root_ui.set_worker_script_fetcher(fetcher);
        }
        self.windows.insert(window_id, root_ui);
    }

    /// Removes a window's state when the window is closed.
    pub fn close_window(&mut self, window_id: WindowId) {
        self.windows.remove(&window_id);
    }

    /// Sets the UI to use when the first window opens.
    /// Must be called before `run()`.
    pub fn set_default_ui(&mut self, ui: BrowserUi) {
        self.default_ui = Some(ui);
    }

    /// Handles a `winit` window event for the given window and returns a `BrowserCommand`.
    pub fn handle_window_event(
        &mut self,
        window_id: WindowId,
        event: WindowEvent,
        sink: &mut dyn DrawSink,
    ) -> BrowserCommand {
        let browser_cmd = match self.windows.get_mut(&window_id) {
            Some(ui) => ui.handle_window_event(event, sink),
            None => BrowserCommand::None,
        };
        let cmd_from_tick = self.tick(window_id);
        match browser_cmd {
            BrowserCommand::None => {
                if matches!(cmd_from_tick, BrowserCommand::RequestRedraw) {
                    self.redraw(window_id, sink);
                }
                cmd_from_tick
            }
            BrowserCommand::RenameWindowTitle => {
                if matches!(cmd_from_tick, BrowserCommand::RequestRedraw) {
                    // tick() が追加の処理を要求 → RequestRedraw に昇格させる。
                    // RequestRedraw のハンドラはタイトル設定も行うので情報は失われない。
                    self.redraw(window_id, sink);
                    BrowserCommand::RequestRedraw
                } else {
                    browser_cmd
                }
            }
            _ => {
                if matches!(cmd_from_tick, BrowserCommand::RequestRedraw) {
                    self.redraw(window_id, sink);
                }
                browser_cmd
            }
        }
    }

    /// Rebuilds the render tree and sends draw commands to the GPU for the given window.
    pub fn redraw(&mut self, window_id: WindowId, sink: &mut dyn DrawSink) {
        let Some(ui) = self.windows.get_mut(&window_id) else {
            return;
        };
        ui.redraw(sink);
    }

    /// Applies the current draw commands for the given window to the GPU renderer.
    pub fn apply_draw_commands(&self, window_id: WindowId, sink: &mut dyn DrawSink) {
        if let Some(ui) = self.windows.get(&window_id) {
            ui.apply_draw_commands(sink);
        }
    }

    /// Advances background page work for a window between OS events.
    ///
    /// This keeps animated custom controls, such as an active audio timer,
    /// repainting even when the user is not moving the pointer.
    pub(crate) fn poll_window(&mut self, window_id: WindowId) -> bool {
        matches!(self.tick(window_id), BrowserCommand::RequestRedraw)
    }

    /// Returns the current window size for the given window as `(width, height)` in floating-point pixels.
    pub fn window_size(&self, window_id: WindowId) -> (f32, f32) {
        match self.windows.get(&window_id) {
            Some(ui) => {
                let (width, height) = ui.window_size();
                (width as f32, height as f32)
            }
            None => (
                self.default_window_size.0 as f32,
                self.default_window_size.1 as f32,
            ),
        }
    }

    /// Returns the window title for the given window.
    pub fn window_title(&self, window_id: WindowId) -> String {
        match self.windows.get(&window_id) {
            Some(ui) => ui.window_title(),
            None => self.default_window_title.clone(),
        }
    }

    /// Ticks the given window's UI and forwards its fetch requests to the network.
    fn tick(&mut self, window_id: WindowId) -> BrowserCommand {
        self.handle_network_messages();

        let Some(ui) = self.windows.get_mut(&window_id) else {
            return BrowserCommand::None;
        };
        let outcome = ui.tick();

        for fetch in outcome.fetches {
            let url = fetch.request.url;
            let mut kind = fetch.request.kind;
            let initiator = fetch.request.origin;
            let permissions = fetch.request.permissions;
            log::info!("Fetch requested in App: url={}", url);
            let mut request = match &mut kind {
                FetchKind::FormPost { body } => NetworkRequest {
                    method: "POST".into(),
                    headers: vec![(
                        "Content-Type".into(),
                        "application/x-www-form-urlencoded".into(),
                    )],
                    body: std::mem::take(body),
                    ..NetworkRequest::get(url.to_string())
                },
                FetchKind::JavaScript {
                    method,
                    headers,
                    body,
                    ..
                } => NetworkRequest {
                    url: url.to_string(),
                    use_cookies: false,
                    method: method.clone(),
                    headers: headers.clone(),
                    body: body.clone(),
                },
                _ => NetworkRequest::get(url.to_string()),
            };
            // Add browser-controlled Origin / Referer headers and strip any the
            // page script supplied, so internal resource URLs never leak to
            // external servers.
            apply_fetch_headers(&mut request, &initiator, &kind);
            let id = self.pending_fetches.insert(
                window_id,
                fetch.tab_id,
                kind,
                url,
                fetch.request.generation,
                initiator.clone(),
                permissions,
            );
            // The frame's permissions gate access to internal schemes inside the
            // loader. We also track the originating document generation so stale
            // results from an earlier navigation are dropped when they arrive.
            self.network
                .fetch_request_async(request, id, &initiator, permissions);
        }

        if outcome.needs_redraw {
            BrowserCommand::RequestRedraw
        } else {
            BrowserCommand::None
        }
    }

    fn handle_network_messages(&mut self) {
        let messages = self.network.try_receive();

        for msg in messages {
            log::info!("Network message received in App for fetch_id={}", msg.id);

            // pending_fetches から fetch 情報を取得
            let Some(pending) = self.pending_fetches.remove(msg.id) else {
                log::warn!("No pending fetch found for fetch_id={}", msg.id);
                continue;
            };
            let PendingFetch {
                window_id,
                tab_id,
                kind,
                url,
                generation,
                origin,
                permissions,
            } = pending;

            let Some(ui) = self.windows.get_mut(&window_id) else {
                log::warn!("There is no window called id={:?}", window_id);
                continue;
            };
            if tab_id.0 != 0 {
                let Some(tab) = ui.tab(&tab_id) else {
                    log::warn!("Tab was closed before fetch completed: tab_id={}", tab_id);
                    continue;
                };
                let current_generation = tab.document_generation();
                if fetch_is_stale(current_generation, generation) {
                    log::info!(
                        "Dropping stale fetch result for tab_id={} generation={} (current={})",
                        tab_id,
                        generation,
                        current_generation
                    );
                    continue;
                }
            }
            ui.deliver_fetch(
                &tab_id,
                FetchParams {
                    kind,
                    url,
                    origin,
                    permissions,
                    response: msg.response,
                    generation,
                },
            );
        }
    }
}

/// Bridges the browser core to the OS shell.
///
/// The trait lives in [`crate::platform::system::shell`] so the event loop can
/// be driven by any host without naming a browser type.
impl BrowserHost for BrowserApp {
    fn default_window_size(&self) -> (u32, u32) {
        self.default_window_size
    }

    fn default_window_title(&self) -> String {
        self.default_window_title.clone()
    }

    fn open_window(
        &mut self,
        window_id: WindowId,
        geometry: WindowGeometry,
        clipboard_reader: Box<dyn Fn() -> Option<String>>,
    ) {
        // The first window shows the UI handed to `set_default_ui`; any later
        // window (Ctrl+N) starts empty.
        let root_ui = self
            .default_ui
            .take()
            .unwrap_or_else(|| BrowserUi::with_tab(super::Tab::default()));
        self.open_window_with_ui(window_id, geometry, root_ui);
        // Wire the clipboard reader onto the freshly registered UI so Ctrl+V
        // paste works in focused text fields.
        if let Some(ui) = self.windows.get_mut(&window_id) {
            ui.set_clipboard_reader(clipboard_reader);
        }
    }

    fn has_pending_default_window(&self) -> bool {
        self.default_ui.is_some()
    }

    fn close_window(&mut self, window_id: WindowId) {
        self.windows.remove(&window_id);
    }

    fn window_title(&self, window_id: WindowId) -> String {
        match self.windows.get(&window_id) {
            Some(ui) => ui.window_title(),
            None => self.default_window_title.clone(),
        }
    }

    fn handle_window_event(
        &mut self,
        window_id: WindowId,
        event: WindowEvent,
        sink: &mut dyn DrawSink,
    ) -> ShellCommand {
        BrowserApp::handle_window_event(self, window_id, event, sink)
    }

    fn apply_draw_commands(&mut self, window_id: WindowId, sink: &mut dyn DrawSink) {
        BrowserApp::apply_draw_commands(self, window_id, sink);
    }

    fn poll_window(&mut self, window_id: WindowId) -> bool {
        self.poll_window(window_id)
    }
}

/// Applies the browser-controlled `Origin` / `Referer` request headers.
///
/// - Any `Origin` / `Referer` supplied by page scripts is stripped.
/// - An `Origin` header is sent for CORS-mode requests (`fetch`/`XMLHttpRequest`)
///   and for non-GET requests; the value is the initiator's serialized origin
///   (`"null"` for opaque/internal pages), as required by the Fetch standard.
/// - A `Referer` origin-only header is sent for network origins only; opaque
///   pages never send one, so bundled `resource:` URLs cannot be leaked.
fn apply_fetch_headers(request: &mut NetworkRequest, initiator: &Origin, kind: &FetchKind) {
    request.use_cookies = false;
    request.headers.retain(|(name, _)| {
        let name = name.to_ascii_lowercase();
        !matches!(
            name.as_str(),
            "origin"
                | "referer"
                | "cookie"
                | "cookie2"
                | "host"
                | "content-length"
                | "transfer-encoding"
        )
    });

    if !request.url.starts_with("http://") && !request.url.starts_with("https://") {
        return;
    }

    // Only first-party requests can use the in-memory session. Do not let
    // page-provided headers or credentials: "include" grant third-party access.
    request.use_cookies = initiator.is_network()
        && initiator.same_origin(&Origin::from_url_string(&request.url))
        && !matches!(
            kind,
            FetchKind::JavaScript {
                use_cookies: false,
                ..
            } | FetchKind::Iframe { .. }
        );
    let is_cors_request = matches!(kind, FetchKind::JavaScript { .. }) || request.method != "GET";
    if is_cors_request {
        request
            .headers
            .push(("Origin".to_string(), initiator.ascii_serialization()));
    }
    if initiator.is_network() {
        request
            .headers
            .push(("Referer".to_string(), initiator.ascii_serialization()));
    }
}

fn run_with_winit_backend(app: BrowserApp) -> Result<()> {
    configure_winit_backend_for_wslg();
    if env::var_os("ORINIUM_FORCE_X11").is_some() {
        configure_winit_backend_forced_x11();
    }

    run_event_loop(app)
}

fn run_event_loop(app: BrowserApp) -> Result<()> {
    let event_loop = winit::event_loop::EventLoop::new()?;
    event_loop.set_control_flow(winit::event_loop::ControlFlow::Poll);
    let mut app = App::new(Box::new(app));
    event_loop.run_app(&mut app)?;
    Ok(())
}

fn configure_winit_backend_forced_x11() {
    let current = env::var("WINIT_UNIX_BACKEND").ok();
    let should_force_x11 = !matches!(current.as_deref(), Some("x11"));

    if should_force_x11 {
        unsafe {
            env::set_var("WINIT_UNIX_BACKEND", "x11");
            env::remove_var("WAYLAND_DISPLAY");
        }
        log::info!("Forcing X11 (WINIT_UNIX_BACKEND=x11, WAYLAND_DISPLAY cleared)");
    }
}

fn configure_winit_backend_for_wslg() {
    let is_wsl = env::var_os("WSL_DISTRO_NAME").is_some() || env::var_os("WSL_INTEROP").is_some();
    if !is_wsl {
        return;
    }

    // On WSLg, Wayland is often unstable; default to X11 unless explicitly requested.
    if env::var_os("ORINIUM_PREFER_WAYLAND").is_some() {
        return;
    }

    let current = env::var("WINIT_UNIX_BACKEND").ok();
    let should_force_x11 = !matches!(current.as_deref(), Some("x11"));

    if should_force_x11 {
        unsafe {
            env::set_var("WINIT_UNIX_BACKEND", "x11");
            env::remove_var("WAYLAND_DISPLAY");
        }
        log::info!("WSLg detected: defaulting to X11 backend for stability");
    }
}

#[cfg(test)]
mod security_scenarios;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::assert_send;

    /// Pins the `Send` bound reached so far, and documents what still blocks
    /// `BrowserApp` from becoming `Send`.
    ///
    /// Everything the resource path owns is movable now that
    /// [`BrowserResourceLoader`] holds its `NetworkCore` outright instead of
    /// behind an `Rc`. The remaining blockers are all page-boundary state:
    ///
    /// - `Box<dyn Chrome>` / `Box<dyn ContextMenu>` (UI trait objects that
    ///   predate the layering fix)
    /// - `ui_layout::CustomLayouter` (reached through `LayoutNode`, and today
    ///   sidestepped by `SendableResult`'s raw pointer)
    /// - `Rc<DomTree>` and `Weak<RefCell<TreeNode<HtmlNodeType>>>` (the live
    ///   DOM the browser layer still mutates directly)
    ///
    /// Add assertions here as each group is removed, so the progress is
    /// visible and the bound can never silently regress.
    #[test]
    fn resource_path_is_send() {
        assert_send::<BrowserResourceLoader>();
        assert_send::<super::PendingFetches>();
    }

    fn js_fetch(method: &str) -> FetchKind {
        FetchKind::JavaScript {
            request_id: 1,
            use_cookies: true,
            method: method.to_string(),
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    fn header<'a>(request: &'a NetworkRequest, name: &str) -> Option<&'a str> {
        request
            .headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    #[test]
    fn web_fetch_gets_browser_origin_and_origin_only_referer() {
        let initiator = Origin::from_url_string("https://example.test/index.html");
        let mut request = NetworkRequest::get("https://api.example.test/data".to_string());
        request
            .headers
            .push(("Origin".to_string(), "https://evil.test".to_string()));
        request
            .headers
            .push(("Referer".to_string(), "https://evil.test/leak".to_string()));

        apply_fetch_headers(&mut request, &initiator, &js_fetch("GET"));

        assert_eq!(header(&request, "Origin"), Some("https://example.test"));
        assert_eq!(header(&request, "Referer"), Some("https://example.test"));
    }

    #[test]
    fn page_headers_cannot_override_cookie_policy() {
        let initiator = Origin::from_url_string("https://app.test/");
        let mut request = NetworkRequest::get("https://app.test/data");
        request
            .headers
            .push(("CoOkIe".into(), "fixture=untrusted".into()));
        let mut kind = js_fetch("GET");
        apply_fetch_headers(&mut request, &initiator, &kind);
        assert!(request.use_cookies);
        assert_eq!(header(&request, "cookie"), None);
        request.url = "https://other.test/data".into();
        apply_fetch_headers(&mut request, &initiator, &kind);
        assert!(!request.use_cookies);
        request.url = "https://app.test/data".into();
        if let FetchKind::JavaScript { use_cookies, .. } = &mut kind {
            *use_cookies = false;
        }
        apply_fetch_headers(&mut request, &initiator, &kind);
        assert!(!request.use_cookies);
    }

    #[test]
    fn non_get_requests_carry_origin_without_requiring_fetch_kind() {
        let initiator = Origin::from_url_string("https://example.test/");
        let mut request = NetworkRequest {
            url: "https://api.example.test/items".to_string(),
            use_cookies: false,
            method: "POST".to_string(),
            headers: Vec::new(),
            body: b"{}".to_vec(),
        };

        apply_fetch_headers(
            &mut request,
            &initiator,
            &FetchKind::Image {
                source: "irrelevant".to_string(),
            },
        );

        assert_eq!(header(&request, "Origin"), Some("https://example.test"));
        assert_eq!(header(&request, "Referer"), Some("https://example.test"));
    }

    #[test]
    fn plain_subresources_skip_origin_header() {
        let initiator = Origin::from_url_string("https://example.test/");
        let mut request = NetworkRequest::get("https://cdn.example.test/pic.png".to_string());

        apply_fetch_headers(
            &mut request,
            &initiator,
            &FetchKind::Image {
                source: "pic".to_string(),
            },
        );

        assert_eq!(header(&request, "Origin"), None);
        assert_eq!(header(&request, "Referer"), Some("https://example.test"));
    }

    #[test]
    fn opaque_pages_never_leak_referer_or_internal_scheme() {
        let initiator = Origin::opaque();
        let mut request = NetworkRequest::get("resource:///devtools/index.html".to_string());
        request
            .headers
            .push(("Referer".to_string(), "resource:///secret".to_string()));

        apply_fetch_headers(&mut request, &initiator, &js_fetch("GET"));

        assert!(
            request.headers.is_empty(),
            "headers = {:?}",
            request.headers
        );
    }

    #[test]
    fn opaque_fetch_sends_null_origin_but_no_referer() {
        let initiator = Origin::opaque();
        let mut request = NetworkRequest::get("https://api.example.test/data".to_string());

        apply_fetch_headers(&mut request, &initiator, &js_fetch("GET"));

        assert_eq!(header(&request, "Origin"), Some("null"));
        assert_eq!(header(&request, "Referer"), None);
    }

    #[test]
    fn only_a_matching_generation_is_fresh() {
        assert!(fetch_is_stale(1, 0));
        assert!(fetch_is_stale(2, 1));
        assert!(fetch_is_stale(0, 1));
        assert!(!fetch_is_stale(0, 0));
        assert!(!fetch_is_stale(7, 7));
    }

    fn pending_request(generation: u64, permissions: Permissions) -> (usize, PendingFetches) {
        let mut pending = PendingFetches::new();
        let id = pending.insert(
            WindowId::from(0u64),
            TabId(1),
            FetchKind::Image {
                source: "pic".to_string(),
            },
            Url::parse("https://example.test/pic.png").unwrap(),
            generation,
            Origin::from_url_string("https://example.test/"),
            permissions,
        );
        (id, pending)
    }

    #[test]
    fn pending_fetch_round_trips_origin_permissions_and_generation() {
        let origin = Origin::from_url_string("https://example.test/");
        let permissions = Permissions::content_for_str("https://example.test/");
        let (id, mut pending) = pending_request(3, permissions);

        let fetch = pending.remove(id).expect("just inserted");
        assert_eq!(fetch.tab_id, TabId(1));
        assert_eq!(fetch.generation, 3);
        assert_eq!(fetch.origin, origin);
        assert_eq!(fetch.permissions, permissions);

        assert!(
            pending.remove(id).is_none(),
            "a fetch id must be consumed exactly once"
        );
    }

    #[test]
    fn pending_fetch_snapshots_privilege_at_request_time() {
        // Privilege is captured with the request; it is not re-derived from the
        // tab later, so a navigation cannot retroactively widen an old fetch.
        let (id, mut pending) = pending_request(0, Permissions::chrome());
        let fetch = pending.remove(id).expect("just inserted");
        assert!(fetch.permissions.is_chrome());
    }
}
