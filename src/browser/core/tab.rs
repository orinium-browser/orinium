//! ブラウザのタブ機能。WebView を保持し、ページのタイトルや URL などのメタ情報を管理する。

use std::sync::Arc;

use crate::{
    browser::core::{
        resource_loader::{BrowserNetworkError, BrowserResponse},
        webview::JsPolicy,
    },
    engine::{
        html::HtmlNodeType,
        input::HitItem,
        js::{JsFetchResponse, worker::ScriptFetcher},
        layouter::{
            self,
            types::{ColorScheme, ContainerRole, CursorStyle, InfoNode, NodeKind},
        },
        origin::Origin,
        permissions::Permissions,
        renderer_model::{self, DrawCommand},
        tree::TreeNode,
        ui::{CustomNode, PointerEvent, input_text_types::InputTextEvent},
    },
};
use ui_layout::LayoutNode;
use url::Url;
use winit::event::ElementState;

mod debug;
mod fetch;
#[cfg(test)]
mod tests;

pub use super::webview::{CssApplicationStrategy, FetchKind, WebView, WebViewTask};

pub enum TabTask {
    Fetch {
        url: Url,
        kind: FetchKind,
        /// The origin of the document that requested this resource.
        origin: Origin,
        /// The effective capabilities of the requesting frame.
        permissions: Permissions,
        /// Monotonic generation of the document that issued the fetch.
        generation: u64,
    },
    NeedsRedraw,
    /// A page asked the DevTools bridge to inspect rendered state.
    DevToolsRequest {
        id: u64,
        method: String,
        params: String,
    },
}

#[derive(Debug)]
enum TabError {
    NetworkError(BrowserNetworkError),
}

#[derive(Debug)]
enum TabState {
    Loading,
    Loaded,
    Error(TabError, Option<Url>), // エラーの種類と、失敗した URL（ある場合）
}

/// Tab はブラウザで開かれた 1 つのページを表す構造体です。
///
/// 主な責務:
/// - 現在表示しているページのタイトルの保持
/// - ページ内容を扱う WebView の保持
///
/// WebView が「ページそのもの」の状態を管理するのに対し、
/// Tab は UI 上のタブとしてのメタ情報（タイトルなど）を管理します。
pub struct Tab {
    title: Option<String>,
    base_url: Option<Url>,
    document_url: Option<Url>,
    webview: Option<WebView>,

    system_color_scheme: ColorScheme,

    /// Policy controlling whether page scripts are executed and how
    /// `<noscript>` contents are parsed.
    js_policy: JsPolicy,

    /// Whether this tab is a browser-created chrome context (the shell or the
    /// DevTools pane). Only chrome contexts hold [`Permissions::chrome`].
    privileged: bool,

    /// Text measurer shared by every [`WebView`] this tab has created.
    ///
    /// Reusing one measurer keeps its shaping cache warm across navigations, so
    /// text shared between documents (chrome, common markup, repeated phrases)
    /// is not re-shaped from scratch on each page load.
    text_measurer: Option<Arc<crate::platform::renderer::text_measurer::PlatformTextMeasurer>>,
    /// Synchronous loader shared with page WebViews for worker `importScripts`.
    worker_script_fetcher: Option<ScriptFetcher>,

    state: TabState,
    /// Monotonically increasing generation for the current document.
    document_generation: u64,
    /// Source of a page-initiated navigation. Consume the body once so
    /// reload and history traversal can never resubmit a form silently.
    pending_navigation: Option<(Origin, Permissions, Option<Vec<u8>>)>,
    /// Previously visited URLs, most recent last. Used by the back button.
    history: Vec<Url>,

    /// The custom node currently under the pointer, if any.
    hovered: Option<Arc<dyn CustomNode>>,
    /// DOM path (root-to-target) currently under the pointer.
    hovered_dom_path: Vec<u32>,
    /// DOM path (root-to-target) for the active/pressed target.
    active_dom_path: Vec<u32>,
    /// The DOM node under the pointer when the left button was pressed.
    ///
    /// Used to detect a completed click (press and release on the same node),
    /// which is forwarded to the page's JS `onclick` handler.
    pressed_dom_id: Option<u32>,
}

impl std::fmt::Debug for Tab {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tab")
            .field("title", &self.title)
            .field("base_url", &self.base_url)
            .field("document_url", &self.document_url)
            .field("system_color_scheme", &self.system_color_scheme)
            .field("js_policy", &self.js_policy)
            .field("state", &self.state)
            .field("history", &self.history)
            .finish()
    }
}

impl Default for Tab {
    fn default() -> Self {
        Self::new(ColorScheme::default(), JsPolicy::default())
    }
}

impl Tab {
    pub fn new(system_color_scheme: ColorScheme, js_policy: JsPolicy) -> Self {
        Self {
            title: None,
            base_url: None,
            document_url: None,
            webview: None,

            system_color_scheme,

            js_policy,

            privileged: false,

            text_measurer: None,
            worker_script_fetcher: None,

            state: TabState::Loading,
            document_generation: 0,
            pending_navigation: None,
            history: Vec::new(),

            hovered: None,
            hovered_dom_path: Vec::new(),
            active_dom_path: Vec::new(),
            pressed_dom_id: None,
        }
    }

    /// Marks this tab as a browser-created chrome context, granting it
    /// [`Permissions::chrome`]. Only the shell and the DevTools pane should.
    pub fn set_privileged(&mut self, privileged: bool) {
        self.privileged = privileged;
    }

    /// The tab's root origin.
    ///
    /// Chrome contexts are internal; ordinary tabs derive their origin from the
    /// loaded document, and a tab with no document yet is opaque.
    fn root_origin(&self) -> Origin {
        if self.privileged {
            return Origin::internal();
        }
        self.document_url
            .as_ref()
            .map(Origin::from_url)
            .unwrap_or_else(Origin::opaque)
    }

    /// The effective capabilities of the tab's top-level document.
    fn root_permissions(&self) -> Permissions {
        if self.privileged {
            return Permissions::chrome();
        }
        self.document_url
            .as_ref()
            .map(Permissions::content_for)
            .unwrap_or_else(Permissions::none)
    }

    pub(crate) fn document_generation(&self) -> u64 {
        self.document_generation
    }

    pub fn set_worker_script_fetcher(&mut self, fetcher: ScriptFetcher) {
        if let Some(webview) = self.webview.as_mut() {
            webview.set_worker_script_fetcher(fetcher.clone());
        }
        self.worker_script_fetcher = Some(fetcher);
    }

    /// The page view this tab owns, for the headless pipeline test harness.
    #[cfg(test)]
    pub(crate) fn webview(&self) -> Option<&WebView> {
        self.webview.as_ref()
    }

    /// Mutable page view access for the headless pipeline test harness.
    #[cfg(test)]
    pub(crate) fn webview_mut(&mut self) -> Option<&mut WebView> {
        self.webview.as_mut()
    }

    /// Answers a DevTools inspection query against this tab's page.
    pub fn inspect(&mut self, method: &str, params: &str) -> Result<serde_json::Value, String> {
        match self.webview.as_mut() {
            Some(webview) => webview.inspect(method, params),
            None => Err("no page".to_string()),
        }
    }

    pub fn draw(&mut self, cmd_buf: &mut Vec<DrawCommand>, width: f32, height: f32) {
        self.relayout((width, height));

        if let Some((layout, info)) = self.layout_and_info() {
            let page_start = cmd_buf.len();
            renderer_model::generate_draw_commands(cmd_buf, layout, info, (width, height));
            self.clear_redraw_flag();
            self.gui_dump_probe(&cmd_buf[page_start..]);
        } else {
            log::debug!(target: "Tab", "No layout/info available for tab");
        }
    }

    /// Returns (needs repaint, focused a text input on this press).
    /// Releases leave keyboard focus unchanged.
    pub fn handle_mouse_input(&mut self, px: f32, py: f32, state: ElementState) -> (bool, bool) {
        // Hit-test the content area, dispatch the pointer event to custom
        // nodes, and remember which DOM element the press/release landed on.
        let Some((_, info)) = self.layout_and_info() else {
            return (false, false);
        };

        let path = self.hit_test(px, py);
        let dom_id = crate::engine::input::hit_dom_id(&path);

        let mut repaint = false;
        let mut input_focused = false;

        match state {
            ElementState::Pressed => {
                let pointer_consumed = crate::engine::input::dispatch_pointer(
                    &path,
                    PointerEvent::Down { x: px, y: py },
                );

                let input_target = path.iter().find_map(|hit| {
                    if let layouter::types::NodeKind::Custom { node, .. } = &hit.info.kind
                        && node.accepts_text_input()
                    {
                        Some(Arc::clone(node))
                    } else {
                        None
                    }
                });

                input_focused = crate::engine::input::focus_text_input(info, input_target.as_ref());

                // Text inputs consume presses to position the caret, but
                // clicking one must still dismiss another control's popup.
                if !pointer_consumed || input_focused {
                    repaint |= crate::engine::input::dismiss_open_popups(info, &path, px, py);
                }

                let href = path.iter().find_map(|hit| {
                    if let layouter::types::NodeKind::Container { role, .. } = &hit.info.kind
                        && let layouter::types::ContainerRole::Link { href } = role
                    {
                        Some(href.clone())
                    } else {
                        None
                    }
                });
                let active_dom_path = crate::engine::input::hit_dom_path(&path);

                repaint |= input_focused | pointer_consumed;

                if let Some(href) = href {
                    self.move_to(&href);
                }

                self.pressed_dom_id = dom_id;
                self.active_dom_path = active_dom_path;
                if let Some(wv) = self.webview.as_mut() {
                    repaint |= wv.set_interaction_paths(
                        self.hovered_dom_path.clone(),
                        self.active_dom_path.clone(),
                    );
                }
            }

            ElementState::Released => {
                repaint |= crate::engine::input::dispatch_pointer(
                    &path,
                    PointerEvent::Up { x: px, y: py },
                );

                let pressed = self.pressed_dom_id.take();
                if let (Some(pressed), Some(released)) = (pressed, dom_id)
                    && pressed == released
                {
                    repaint |= self.on_js_click(released);
                }
                if !self.active_dom_path.is_empty() {
                    self.active_dom_path.clear();
                    if let Some(wv) = self.webview.as_mut() {
                        repaint |= wv.clear_active_interaction();
                    }
                }
            }
        }

        repaint |= self.handle_pointer_move(px, py).0;
        (repaint, input_focused)
    }

    /// Dispatches a pointer move and updates hover state without touching
    /// click bookkeeping. Unlike [`Tab::handle_mouse_input`] it never
    /// synthesizes press/release events, so it is safe to call on every
    /// cursor movement.
    pub fn handle_pointer_move(&mut self, px: f32, py: f32) -> (bool, bool) {
        let move_path = self.hit_test(px, py);

        let move_consumed =
            crate::engine::input::dispatch_pointer(&move_path, PointerEvent::Move { x: px, y: py });

        let previous = self.hovered.as_ref();
        let hover_changed = crate::engine::input::update_hover(&move_path, previous);
        let next_hovered = crate::engine::input::hit_custom_node(&move_path).cloned();
        let hovered_dom_path = crate::engine::input::hit_dom_path(&move_path);

        let mut repaint = false;
        if hover_changed {
            repaint = true;
        }
        self.hovered = next_hovered;

        if hovered_dom_path != self.hovered_dom_path {
            self.hovered_dom_path = hovered_dom_path;
            if let Some(wv) = self.webview.as_mut() {
                repaint |= wv.set_interaction_paths(
                    self.hovered_dom_path.clone(),
                    self.active_dom_path.clone(),
                );
            }
        }

        (repaint, move_consumed)
    }

    /// Clears pointer interaction state when the pointer leaves the content.
    pub fn handle_pointer_leave(&mut self) -> bool {
        let mut repaint = false;
        if let Some(prev) = self.hovered.take() {
            prev.set_hovered(false);
            repaint = true;
        }
        if !self.hovered_dom_path.is_empty() || !self.active_dom_path.is_empty() {
            self.hovered_dom_path.clear();
            self.active_dom_path.clear();
            if let Some(wv) = self.webview.as_mut() {
                repaint |= wv.set_interaction_paths(Vec::new(), Vec::new());
            }
        }
        self.pressed_dom_id = None;
        repaint
    }

    /// Whether a press is waiting for its release to complete a click.
    #[cfg(test)]
    pub(crate) fn has_pending_press(&self) -> bool {
        self.pressed_dom_id.is_some()
    }

    /// Sends a text-input event (key, insert, composition) to the focused
    /// text input, if one exists.
    pub fn dispatch_text_input(&self, event: InputTextEvent) -> bool {
        let Some((_, info)) = self.layout_and_info() else {
            return false;
        };
        crate::engine::input::dispatch_text_input(info, event)
    }

    /// Defocuses any focused text input.
    pub fn defocus_text_input(&self) -> bool {
        let Some((_, info)) = self.layout_and_info() else {
            return false;
        };
        crate::engine::input::focus_text_input(info, None)
    }

    /// Returns the href of the link under the given page coordinates, if any.
    pub fn link_at(&self, px: f32, py: f32) -> Option<String> {
        let (layout, info) = self.layout_and_info()?;
        let path = crate::engine::input::hit_test(layout, info, px, py);
        path.iter().find_map(|hit| {
            if let NodeKind::Container {
                role: ContainerRole::Link { href },
                ..
            } = &hit.info.kind
            {
                Some(href.clone())
            } else {
                None
            }
        })
    }

    /// Scrolls the scrollable container under the cursor.
    pub fn scroll_at(&mut self, px: f32, py: f32, dx: f32, dy: f32, viewport: (f32, f32)) {
        if let Some(wv) = self.webview.as_mut() {
            wv.scroll_at(px, py, dx, dy, viewport);
        }
    }

    /// Whether this tab has a layout tree ready for drawing or hit-testing.
    pub fn has_layout(&self) -> bool {
        self.layout_and_info().is_some()
    }

    /// Whether the currently focused text input is in the middle of a
    /// composition (e.g. IME preedit).
    pub fn is_text_input_composing(&self) -> bool {
        let Some((_, info)) = self.layout_and_info() else {
            return false;
        };
        crate::engine::input::focused_text_input_is_composing(info)
    }

    fn hit_test<'a>(&'a self, px: f32, py: f32) -> Vec<HitItem<'a>> {
        let Some((layout, info)) = self.layout_and_info() else {
            return vec![];
        };

        crate::engine::input::hit_test(layout, info, px, py)
    }

    /// Settles a DevTools inspection request with its JSON envelope.
    pub fn on_devtools_response(&mut self, id: u64, result: String) {
        if let Some(webview) = self.webview.as_mut() {
            webview.on_devtools_response(id, result);
        }
    }

    /// Returns the cursor style for the element under the given point, if any.
    ///
    /// The point is in CSS pixels relative to the viewport origin.
    pub fn cursor_at(&self, x: f32, y: f32) -> Option<CursorStyle> {
        self.webview.as_ref().and_then(|wv| wv.cursor_at(x, y))
    }

    pub fn navigate(&mut self, url: Url) {
        self.navigate_internal(url, true);
    }

    /// Navigates to the previous URL in the history, if any.
    ///
    /// Returns `false` when there is no history to go back to.
    pub fn go_back(&mut self) -> bool {
        let Some(previous) = self.history.pop() else {
            return false;
        };
        self.navigate_internal(previous, false);
        true
    }

    /// Reloads the current document, if one is loaded.
    pub fn reload(&mut self) {
        if let Some(url) = self.document_url.clone() {
            self.navigate_internal(url, false);
        }
    }

    /// Returns whether the back button can navigate to a previous page.
    pub fn can_go_back(&self) -> bool {
        !self.history.is_empty()
    }

    /// Creates this tab's shared text measurer on first use.
    ///
    /// Failure to initialize a system font leaves the slot empty, and the web
    /// view falls back to creating its own measurer.
    fn ensure_text_measurer(&mut self) {
        if self.text_measurer.is_none() {
            self.text_measurer =
                crate::platform::renderer::text_measurer::PlatformTextMeasurer::new()
                    .ok()
                    .map(Arc::new);
        }
    }

    fn navigate_internal(&mut self, url: Url, record_history: bool) {
        self.pending_navigation = None;
        if record_history
            && self.document_url.as_ref() != Some(&url)
            && let Some(previous) = self.document_url.clone()
        {
            self.history.push(previous);
        }
        self.document_generation = self.document_generation.saturating_add(1);
        self.document_url = Some(url);
        self.ensure_text_measurer();
        let mut webview = WebView::new(self.system_color_scheme, self.js_policy);
        webview.set_privileged(self.privileged);
        webview.set_text_measurer(self.text_measurer.clone());
        if let Some(fetcher) = self.worker_script_fetcher.clone() {
            webview.set_worker_script_fetcher(fetcher);
        }
        webview.navigate();
        self.webview = Some(webview);
        self.state = TabState::Loading;
        self.title = None;
        self.base_url = None;
        self.hovered = None;
        self.hovered_dom_path.clear();
        self.active_dom_path.clear();
        self.pressed_dom_id = None;
    }

    pub fn move_to(&mut self, href: &str) {
        let Some(base_url) = self.base_url.clone() else {
            return;
        };

        let Ok(url) = crate::engine::url::resolve_url(&base_url, href) else {
            return;
        };

        // Same-document anchor navigation (`<a href="#id">`): scroll in place
        // instead of reloading the page, and record the new URL with a history
        // entry like a real browser does.
        if same_document_navigation(self.document_url.as_ref(), &url) {
            if self.document_url.as_ref() != Some(&url)
                && let Some(previous) = self.document_url.clone()
            {
                self.history.push(previous);
            }
            self.document_url = Some(url.clone());
            if let Some(webview) = self.webview.as_mut() {
                webview.scroll_to_fragment(&url);
            }
            return;
        }

        let source = (self.root_origin(), self.root_permissions(), None);
        self.navigate(url);
        self.pending_navigation = Some(source);
    }

    pub fn relayout(&mut self, viewport: (f32, f32)) {
        if let Some(wv) = self.webview.as_mut() {
            wv.relayout(viewport);
        }
    }

    /// Hit-tests the page at page-space `(x, y)` and returns the
    /// inspector-facing DOM id of the element under the cursor, if any.
    pub(crate) fn inspect_element_at(&mut self, x: f32, y: f32) -> Option<u64> {
        self.webview
            .as_mut()
            .and_then(|wv| wv.inspect_element_at(x, y))
    }

    /// Dispatches a click on a DOM node to the page's JS `onclick` handler.
    ///
    /// Returns whether the click was queued and needs another frame to apply
    /// any DOM updates produced by the JavaScript worker.
    pub fn on_js_click(&mut self, dom_id: u32) -> bool {
        self.webview
            .as_mut()
            .is_some_and(|wv| wv.on_js_click(dom_id))
    }

    pub fn set_system_color_scheme(&mut self, scheme: ColorScheme) {
        self.system_color_scheme = scheme;
        if let Some(wv) = self.webview.as_mut() {
            wv.set_system_color_scheme(scheme)
        }
    }

    /// Returns title of the document
    pub fn title(&self) -> Option<String> {
        self.title.clone()
    }

    /// Returns document url
    pub fn document_url(&self) -> Option<Url> {
        self.document_url.clone()
    }

    pub(crate) fn layout_and_info(&self) -> Option<(&LayoutNode, &InfoNode)> {
        self.webview.as_ref().and_then(|wv| wv.layout_and_info())
    }

    pub fn needs_redraw(&self) -> bool {
        self.webview.as_ref().is_some_and(|wv| wv.needs_redraw())
    }

    pub fn clear_redraw_flag(&mut self) {
        if let Some(wv) = self.webview.as_mut() {
            wv.clear_redraw_flag();
        }
    }

    pub fn set_js_policy(&mut self, policy: JsPolicy) {
        self.js_policy = policy;
        if let Some(wv) = self.webview.as_mut() {
            wv.set_js_policy(policy);
        }
    }
}

/// Whether the response headers allow `initiator` to read the response.
///
/// Credentials are not tracked, so a wildcard `*` grants access exactly as an
/// explicit origin would.
fn headers_allow_cors(headers: &[(String, String)], initiator: &Origin) -> bool {
    let serialized = initiator.ascii_serialization();
    headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("access-control-allow-origin"))
        .is_some_and(|(_, value)| value == "*" || value == &serialized)
}

/// Returns whether `next` differs from `current` only in its URL fragment,
/// i.e. navigating to `next` stays on the same already-loaded document.
fn same_document_navigation(current: Option<&Url>, next: &Url) -> bool {
    let Some(current) = current else {
        return false;
    };
    fn identity(url: &Url) -> (String, Option<String>, Option<u16>, String, Option<String>) {
        (
            url.scheme().to_string(),
            url.host_str().map(str::to_string),
            url.port(),
            url.path().to_string(),
            url.query().map(str::to_string),
        )
    }
    identity(next) == identity(current)
}
