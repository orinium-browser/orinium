//! Browser UI components and window render state.

// Sub-modules
mod basic_chrome;
mod basic_context_menu;
mod chrome;
mod context_menu;
mod renderer;

pub use basic_chrome::BasicChrome;
pub use basic_context_menu::{BasicContextMenu, MenuItem};
pub use chrome::{Chrome, ChromeAction, ChromeEventResult};
pub use context_menu::{ClickContext, ContextMenu, MenuEventResult};
pub use renderer::BrowserRenderer;

use std::collections::HashMap;

use url::Url;
use winit::event::{ElementState, Ime, KeyEvent, MouseButton, MouseScrollDelta, WindowEvent};
use winit::window::CursorIcon;

use crate::browser::Tab;
use crate::browser::core::resource_loader::{BrowserNetworkError, BrowserResponse};
use crate::browser::core::tab::{FetchKind, TabTask};
use crate::engine::layouter::types::{ColorScheme, CursorKeyword, CursorStyle};
use crate::engine::origin::Origin;
use crate::engine::permissions::Permissions;
use crate::engine::renderer_model::{DrawCommand, Rect};
use crate::engine::ui::PointerEvent;
use crate::engine::ui::input_text_types::{InputTextEvent, InputTextKey};
use crate::platform::renderer::draw_sink::DrawSink;

use super::BrowserCommand;

/// Render state for a browser window.
#[derive(Debug, Clone)]
pub struct RenderState {
    /// List of draw commands generated from the layout engine.
    pub draw_commands: Vec<DrawCommand>,
    /// Current window size in pixels (width, height).
    pub window_size: (u32, u32),
    /// Current scale factor (for HiDPI displays).
    pub scale_factor: f64,
    /// Current window title.
    pub window_title: String,
}

impl Default for RenderState {
    fn default() -> Self {
        Self {
            draw_commands: Vec::new(),
            window_size: (1280, 800),
            scale_factor: 1.0,
            window_title: String::new(),
        }
    }
}

impl RenderState {
    /// Creates a new `RenderState` with the specified size, scale factor, and title.
    pub fn new(window_size: (u32, u32), scale_factor: f64, window_title: String) -> Self {
        Self {
            draw_commands: Vec::new(),
            window_size,
            scale_factor,
            window_title,
        }
    }

    /// Calculates the viewport dimensions in scaled logical pixels.
    pub fn viewport(&self) -> (f32, f32) {
        let sf = self.scale_factor as f32;
        (
            self.window_size.0 as f32 / sf,
            self.window_size.1 as f32 / sf,
        )
    }
}

/// Stores input-related state for a single browser window.
#[derive(Default)]
struct InputState {
    /// Current mouse position in window coordinates.
    mouse_position: (f64, f64),
    /// Current keyboard modifier state (Ctrl, Shift, Alt, etc.).
    modifiers: winit::keyboard::ModifiersState,
}

/// タブから発生したリソース取得リクエスト。
pub(crate) struct TabFetchRequest {
    pub(crate) tab_id: TabId,
    pub(crate) request: FetchRequest,
}

pub struct FetchRequest {
    pub url: Url,
    pub kind: FetchKind,
    /// The origin of the document that requested this resource.
    pub origin: crate::engine::origin::Origin,
    /// The effective capabilities of the requesting frame.
    pub permissions: crate::engine::permissions::Permissions,
    /// Generation of the document that created this request. Stale responses
    /// from older navigations are ignored.
    pub generation: u64,
}

/// [`BrowserUi::tick`] の結果。
pub(crate) struct BrowserUiTick {
    pub(crate) fetches: Vec<TabFetchRequest>,
    pub(crate) needs_redraw: bool,
}

/// TabId(0) is BrowserChrome.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TabId(pub usize);

impl std::fmt::Display for TabId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}", self)
    }
}

/// BrowserUi は 1 ウィンドウ分の状態管理を担当する。
///
/// 責務:
/// - タブとアクティブタブの管理
/// - ウィンドウ・入力イベント（キーボード / IME / マウス / スクロール）の処理
/// - タブの tick と fetch 結果の配送
/// - 実際の描画は [`BrowserRenderer`] へ委譲する
pub struct BrowserUi {
    tabs: HashMap<TabId, Tab>,
    active_tab_id: TabId,
    next_tab_id: TabId,
    renderer: BrowserRenderer,
    input: InputState,
    /// Pending cursor icon to apply to the window on the next frame.
    pending_cursor: Option<winit::window::CursorIcon>,

    /// ToDo: add set color scheme event
    system_color_scheme: ColorScheme,

    /// Reads the system clipboard text when Ctrl+V is pressed.
    /// Set by the OS shell after the window is created.
    clipboard_reader: Option<Box<dyn Fn() -> Option<String>>>,
    /// Synchronous loader shared with tabs for worker `importScripts`.
    worker_script_fetcher: Option<crate::engine::js::worker::ScriptFetcher>,
}

impl Default for BrowserUi {
    fn default() -> Self {
        Self::new()
    }
}

fn cursor_style_to_icon(style: &CursorStyle) -> CursorIcon {
    match style {
        CursorStyle::Keyword(kw) => match kw {
            CursorKeyword::Auto => CursorIcon::Default,
            CursorKeyword::Default => CursorIcon::Default,
            CursorKeyword::None => CursorIcon::Default,
            CursorKeyword::Pointer => CursorIcon::Pointer,
            CursorKeyword::Text => CursorIcon::Text,
            CursorKeyword::Move => CursorIcon::Move,
            CursorKeyword::NotAllowed => CursorIcon::NotAllowed,
            CursorKeyword::Wait => CursorIcon::Wait,
            CursorKeyword::Crosshair => CursorIcon::Crosshair,
            CursorKeyword::Grab => CursorIcon::Grab,
            CursorKeyword::Grabbing => CursorIcon::Grabbing,
        },
        CursorStyle::Custom { .. } => CursorIcon::Default,
    }
}

/// Parameters for delivering a fetched resource to a tab.
pub(crate) struct FetchParams {
    pub(crate) kind: FetchKind,
    pub(crate) url: Url,
    pub(crate) origin: Origin,
    pub(crate) permissions: Permissions,
    pub(crate) response: Result<BrowserResponse, BrowserNetworkError>,
    pub(crate) generation: u64,
}

impl BrowserUi {
    /// Creates a UI with the default [`BasicChrome`], the default
    /// [`BasicContextMenu`] and no tabs.
    pub fn new() -> Self {
        Self::with_chrome(Box::new(BasicChrome::new()))
    }

    /// Creates a UI with one tab and the default [`BasicChrome`].
    pub fn with_tab(tab: Tab) -> Self {
        Self::with_tab_and_chrome(tab, Box::new(BasicChrome::new()))
    }

    /// Creates a UI with a custom chrome, the default [`BasicContextMenu`]
    /// and no tabs.
    pub fn with_chrome(chrome: Box<dyn Chrome>) -> Self {
        Self::with_chrome_and_menu(chrome, Box::new(BasicContextMenu::new()))
    }

    /// Creates a UI with one tab, a custom chrome and the default
    /// [`BasicContextMenu`].
    pub fn with_tab_and_chrome(tab: Tab, chrome: Box<dyn Chrome>) -> Self {
        Self::with_tab_and_menu(tab, chrome, Box::new(BasicContextMenu::new()))
    }

    /// Creates a UI with a custom chrome, a custom context menu and no tabs.
    pub fn with_chrome_and_menu(chrome: Box<dyn Chrome>, menu: Box<dyn ContextMenu>) -> Self {
        Self {
            tabs: HashMap::new(),
            active_tab_id: TabId(0),
            next_tab_id: TabId(1),
            renderer: BrowserRenderer::with_chrome_and_menu(chrome, menu),
            input: InputState::default(),
            system_color_scheme: dark_light::detect().map(Into::into).unwrap_or_else(|e| {
                log::error!("Failed to detect system color scheme, using default: {e}");
                Default::default()
            }),
            pending_cursor: None,
            clipboard_reader: None,
            worker_script_fetcher: None,
        }
    }
    pub fn with_tab_and_menu(
        mut tab: Tab,
        chrome: Box<dyn Chrome>,
        menu: Box<dyn ContextMenu>,
    ) -> Self {
        let system_color_scheme = dark_light::detect().map(Into::into).unwrap_or_else(|e| {
            log::error!("Failed to detect system color scheme, using default: {e}");
            Default::default()
        });

        tab.set_system_color_scheme(system_color_scheme);

        let tab_id = TabId(1);

        let mut tabs = HashMap::new();
        tabs.insert(tab_id, tab);

        Self {
            tabs,
            active_tab_id: tab_id,
            next_tab_id: TabId(tab_id.0 + 1),
            renderer: BrowserRenderer::with_chrome_and_menu(chrome, menu),
            input: InputState::default(),
            system_color_scheme,
            pending_cursor: None,
            clipboard_reader: None,
            worker_script_fetcher: None,
        }
    }

    /// Returns the active tab, if any.
    pub fn active_tab_id(&self) -> Option<TabId> {
        if self.active_tab_id.0 == 0 {
            None
        } else {
            Some(self.active_tab_id)
        }
    }

    pub fn active_tab(&self) -> Option<&Tab> {
        self.active_tab_id().and_then(|id| self.tabs.get(&id))
    }

    pub fn active_tab_mut(&mut self) -> Option<&mut Tab> {
        self.active_tab_id().and_then(|id| self.tabs.get_mut(&id))
    }

    /// Returns the tab list.
    pub fn tab(&self, id: &TabId) -> Option<&Tab> {
        self.tabs.get(id)
    }

    pub fn tab_mut(&mut self, id: &TabId) -> Option<&mut Tab> {
        self.tabs.get_mut(id)
    }

    /// Adds a tab and returns its id.
    ///
    /// The active tab is left alone: opening a second window should not yank
    /// focus away from the page the user is reading.
    pub fn add_tab(&mut self, mut tab: Tab) -> TabId {
        tab.set_system_color_scheme(self.system_color_scheme);
        if let Some(fetcher) = self.worker_script_fetcher.clone() {
            tab.set_worker_script_fetcher(fetcher);
        }
        let id = self.next_tab_id;
        self.next_tab_id.0 += 1;
        self.tabs.insert(id, tab);
        id
    }

    /// ウィンドウの初期サイズ・スケール・タイトルを設定する。
    pub fn set_window(&mut self, window_size: (u32, u32), scale_factor: f64, window_title: String) {
        self.renderer
            .set_window(window_size, scale_factor, window_title);
    }

    /// Sets the clipboard reader callback. Invoked when Ctrl+V is pressed.
    pub fn set_clipboard_reader(&mut self, reader: Box<dyn Fn() -> Option<String>>) {
        self.clipboard_reader = Some(reader);
    }

    /// Shares the synchronous worker `importScripts` loader with every tab.
    pub fn set_worker_script_fetcher(&mut self, fetcher: crate::engine::js::worker::ScriptFetcher) {
        for tab in self.tabs.values_mut() {
            tab.set_worker_script_fetcher(fetcher.clone());
        }
        self.worker_script_fetcher = Some(fetcher);
    }

    /// Returns the window size in physical pixels.
    pub fn window_size(&self) -> (u32, u32) {
        self.renderer.render_state.window_size
    }

    /// Returns the current window title.
    pub fn window_title(&self) -> String {
        self.renderer.render_state.window_title.clone()
    }

    /// Rebuilds the render tree and sends draw commands to `sink`.
    pub fn redraw(&mut self, sink: &mut dyn DrawSink) {
        let id = self.active_tab_id();
        self.renderer.redraw(&mut self.tabs, id, sink);
    }

    /// Applies the current draw commands to `sink` without presenting.
    pub fn apply_draw_commands(&self, sink: &mut dyn DrawSink) {
        self.renderer.apply_draw_commands(sink);
    }

    /// Ticks all tabs and collects fetch requests and redraw demands.
    pub(crate) fn tick(&mut self) -> BrowserUiTick {
        let mut fetches = Vec::new();
        let mut needs_redraw = false;
        let mut chrome_actions = Vec::new();

        let tab_ids: Vec<_> = self.tabs.keys().copied().collect();

        for tab_id in &tab_ids {
            let is_active = self.active_tab_id().is_some_and(|active| active == *tab_id);
            let Some(tab) = self.tab_mut(tab_id) else {
                continue;
            };
            tab.set_animation_visible(is_active);
            for task in tab.tick() {
                match task {
                    TabTask::Fetch {
                        url,
                        kind,
                        origin,
                        permissions,
                        generation,
                    } => {
                        log::info!("Fetch requested in BrowserUi: url={}", url);
                        fetches.push(TabFetchRequest {
                            tab_id: *tab_id,
                            request: FetchRequest {
                                url,
                                kind,
                                origin,
                                permissions,
                                generation,
                            },
                        });
                    }
                    TabTask::NeedsRedraw => {
                        needs_redraw = true;
                    }
                    TabTask::DevToolsRequest { id, .. } => {
                        // The DevTools pane inspects the visible page; any
                        // other tab answers for itself.

                        let response = serde_json::json!({
                            "ok": false,
                            "error": "no inspected page",
                        })
                        .to_string();

                        if let Some(requester) = self.tab_mut(tab_id) {
                            requester.on_devtools_response(id, response);
                        }
                    }
                }
            }
        }

        fetches.extend(
            self.renderer
                .chrome
                .tick(&mut chrome_actions)
                .0
                .into_iter()
                .map(|request| TabFetchRequest {
                    tab_id: TabId(0),
                    request,
                }),
        );

        for action in chrome_actions {
            match action {
                ChromeAction::DevToolsRequest { id, method, params } => {
                    self.handle_devtools_request(id, method, params);
                    needs_redraw = true;
                }
                ChromeAction::Repaint => needs_redraw = true,
                action => log::warn!("Ignoring unsupported action from chrome tick: {action:?}"),
            }
        }

        BrowserUiTick {
            fetches,
            needs_redraw,
        }
    }

    /// Delivers a fetched resource to the target tab.
    pub(crate) fn deliver_fetch(&mut self, tab_id: &TabId, params: FetchParams) {
        let FetchParams {
            kind,
            url,
            origin,
            permissions,
            response,
            generation,
        } = params;
        if tab_id == &TabId(0) {
            self.renderer.chrome.deliver_fetch(
                kind,
                url,
                origin,
                permissions,
                response,
                generation,
            );
            return;
        }

        let Some(tab) = self.tab_mut(tab_id) else {
            log::warn!("There is no Tab called id={}", tab_id);
            return;
        };

        log::info!("Delivering fetch result in BrowserUi for tab_id={}", tab_id);
        tab.deliver_fetch(kind, url, origin, permissions, response, generation);
    }

    /// Handles a `winit` window event for this window and returns a `BrowserCommand`.
    pub fn handle_window_event(
        &mut self,
        event: WindowEvent,
        sink: &mut dyn DrawSink,
    ) -> BrowserCommand {
        match event {
            WindowEvent::CloseRequested => BrowserCommand::Exit,

            WindowEvent::RedrawRequested => {
                self.redraw(sink);
                BrowserCommand::RenameWindowTitle
            }

            WindowEvent::Resized(size) => {
                self.renderer.render_state.window_size = (size.width, size.height);
                sink.resize((size.width, size.height));
                self.redraw(sink);
                BrowserCommand::RequestRedraw
            }

            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                sink.set_scale_factor(scale_factor);
                self.renderer.render_state.scale_factor = scale_factor;
                self.redraw(sink);
                BrowserCommand::RequestRedraw
            }

            WindowEvent::MouseWheel { delta, .. } => {
                self.handle_scroll(delta);
                BrowserCommand::RequestRedraw
            }

            WindowEvent::CursorMoved { position, .. } => {
                self.input.mouse_position = (position.x, position.y);
                if self.handle_pointer_move(position.x, position.y) {
                    self.pending_cursor
                        .take()
                        .map(BrowserCommand::SetCursorIcon)
                        .unwrap_or(BrowserCommand::RequestRedraw)
                } else {
                    self.pending_cursor
                        .take()
                        .map(BrowserCommand::SetCursorIcon)
                        .unwrap_or(BrowserCommand::None)
                }
            }

            WindowEvent::MouseInput { button, state, .. } => self.handle_mouse_input(button, state),

            WindowEvent::ModifiersChanged(modifiers) => {
                self.input.modifiers = modifiers.state();
                BrowserCommand::None
            }

            WindowEvent::KeyboardInput { event, .. } => self.handle_keyboard_input(event),

            WindowEvent::Ime(event) => self.handle_ime_input(event),

            _ => BrowserCommand::None,
        }
    }

    /// Handles keyboard input events and returns a `BrowserCommand`.
    fn handle_keyboard_input(&mut self, event: KeyEvent) -> BrowserCommand {
        if event.state != ElementState::Pressed {
            return BrowserCommand::None;
        }

        let ctrl = self.input.modifiers.control_key();

        let Some(tab_id) = &self.active_tab_id() else {
            return BrowserCommand::None;
        };

        // Ctrl+V: paste from the system clipboard into the focused text field.
        if ctrl {
            if let winit::keyboard::Key::Character(ch) = &event.logical_key {
                if ch == "v" || ch == "V" {
                    if let Some(text) = self.clipboard_reader.as_ref().and_then(|r| r()) {
                        if self.renderer.chrome.accepts_text_input() {
                            return match self.renderer.chrome.paste(&text) {
                                ChromeAction::Repaint => BrowserCommand::RequestRedraw,
                                _ => BrowserCommand::None,
                            };
                        }
                        let Some(tab) = self.tab(tab_id) else {
                            return BrowserCommand::None;
                        };
                        if tab.dispatch_text_input(InputTextEvent::Paste(text)) {
                            return BrowserCommand::RequestRedraw;
                        }
                    }
                    return BrowserCommand::None;
                }
            }
        }

        // While the chrome owns text input (e.g. the address bar is focused),
        // keyboard input drives the chrome instead of the page.
        if self.renderer.chrome.accepts_text_input() {
            let action = self.renderer.chrome.key_event(&event, ctrl);
            return self.apply_chrome_action(action);
        }

        let Some(tab) = self.tab(tab_id) else {
            return BrowserCommand::None;
        };

        let input = key_to_text_event(
            &event.logical_key,
            event.text.as_deref(),
            ctrl,
            tab.is_text_input_composing(),
        );
        if input.is_some_and(|input| tab.dispatch_text_input(input)) {
            BrowserCommand::RequestRedraw
        } else {
            BrowserCommand::None
        }
    }

    /// Handles IME composition updates for the focused text input.
    fn handle_ime_input(&mut self, event: Ime) -> BrowserCommand {
        // While the chrome owns text input (e.g. the address bar is focused),
        // IME events drive the chrome instead of the page.
        if self.renderer.chrome.accepts_text_input() {
            let action = self.renderer.chrome.ime_event(&event);
            return match action {
                ChromeAction::Repaint => BrowserCommand::RequestRedraw,
                _ => BrowserCommand::None,
            };
        }

        let event = match event {
            Ime::Preedit(text, _) => InputTextEvent::Preedit(text),
            Ime::Commit(text) => InputTextEvent::Commit(text),
            Ime::Disabled => InputTextEvent::CancelComposition,
            Ime::Enabled => return BrowserCommand::None,
        };

        let Some(tab) = self.active_tab() else {
            return BrowserCommand::None;
        };

        if tab.dispatch_text_input(event) {
            BrowserCommand::RequestRedraw
        } else {
            BrowserCommand::None
        }
    }

    /// Handles mouse input events for the active tab.
    ///
    /// An open context menu intercepts every press and release before the
    /// chrome and the page; a right-press over the web content opens it.
    fn handle_mouse_input(&mut self, button: MouseButton, state: ElementState) -> BrowserCommand {
        let (x, y, sf) = (
            self.input.mouse_position.0,
            self.input.mouse_position.1,
            self.renderer.render_state.scale_factor,
        );
        let (px, py) = ((x / sf) as f32, (y / sf) as f32);

        let width = self.renderer.render_state.viewport().0;
        let height = self.renderer.render_state.viewport().1;

        // An open context menu gets every press/release before the chrome
        // and the page. Events it declines fall through to the normal flow.
        if self.renderer.menu.is_open() {
            let window_event = match state {
                ElementState::Pressed => PointerEvent::Down { x: px, y: py },
                ElementState::Released => PointerEvent::Up { x: px, y: py },
            };
            let result = self
                .renderer
                .menu
                .pointer_event(width, height, window_event);
            if result.consumed {
                return self.dispatch_action(result.action, ActionSource::ContextMenu);
            }
        } else if button == MouseButton::Right {
            // A right-press over the web content opens the context menu.
            if state == ElementState::Pressed {
                return self.open_context_menu(px, py);
            }
            return BrowserCommand::None;
        }

        if button != MouseButton::Left {
            return BrowserCommand::None;
        }

        // Click inside the chrome.
        let window_event = match state {
            ElementState::Pressed => PointerEvent::Down { x: px, y: py },
            ElementState::Released => PointerEvent::Up { x: px, y: py },
        };
        let result = self
            .renderer
            .chrome
            .pointer_event(width, height, window_event, state);
        if result.consumed {
            let source = if state == ElementState::Pressed {
                ActionSource::ChromePress
            } else {
                ActionSource::Chrome
            };
            return self.dispatch_action(result.action, source);
        }

        // Content area: dispatch to the active tab in page coordinates.
        let Rect { x: dx, y: dy, .. } = self.renderer.chrome.content_rect(width, height);

        let (px, py) = (px - dx, py - dy);

        let (tab_redraw, input_focused) = if let Some(tab) = self.active_tab_mut() {
            tab.handle_mouse_input(px, py, state)
        } else {
            (false, false)
        };

        // Focus changes on press only. SetImeAllowed also requests a redraw,
        // so a dirty input must not mask the IME update.
        if state == ElementState::Pressed {
            self.renderer.chrome.blur();
            BrowserCommand::SetImeAllowed {
                allowed: input_focused,
                position: (x, y),
            }
        } else if tab_redraw {
            BrowserCommand::RequestRedraw
        } else {
            BrowserCommand::None
        }
    }

    /// Applies an action produced by the chrome while it owns text input
    /// (e.g. Enter in the address bar).
    ///
    /// Chrome-originated actions always target the active page tab — never
    /// the pane that happens to own keyboard focus — so navigating from the
    /// address bar cannot load into the hidden DevTools pane tab.
    fn apply_chrome_action(&mut self, action: ChromeAction) -> BrowserCommand {
        match action {
            ChromeAction::Repaint => BrowserCommand::RequestRedraw,
            ChromeAction::None => BrowserCommand::None,
            action => self.dispatch_action(action, ActionSource::Chrome),
        }
    }

    /// Applies a [`ChromeAction`] produced by the chrome or the context menu
    /// to the active tab.
    ///
    /// Only a press or an explicit IME request transfers focus to the chrome.
    fn dispatch_action(&mut self, action: ChromeAction, source: ActionSource) -> BrowserCommand {
        let enable_ime = action == ChromeAction::EnableIme;
        match action {
            ChromeAction::Back => {
                if let Some(tab) = self.active_tab_mut() {
                    tab.go_back();
                }
            }
            ChromeAction::Reload => {
                if let Some(tab) = self.active_tab_mut() {
                    tab.reload();
                }
            }
            ChromeAction::Navigate(url) => {
                if let Some(tab) = self.active_tab_mut() {
                    tab.navigate(url);
                }
            }
            ChromeAction::SetJsPolicy(policy) => {
                if let Some(tab) = self.active_tab_mut() {
                    tab.set_js_policy(policy);
                    tab.reload();
                }
            }
            ChromeAction::DevToolsRequest { id, method, params } => {
                self.handle_devtools_request(id, method, params)
            }
            ChromeAction::InspectElement { dom_id } => {
                if let Some(tab) = self.active_tab_mut() {
                    let params = serde_json::json!({ "domId": dom_id }).to_string();
                    if let Err(e) = tab.inspect("selectElement", &params) {
                        log::warn!("selectElement (domId {dom_id}) failed: {e}");
                    }
                }
                self.renderer.chrome.open_devtools();
            }
            ChromeAction::EnableIme | ChromeAction::Repaint | ChromeAction::None => {}
        }

        if source == ActionSource::ChromePress || enable_ime {
            if let Some(tab) = self.active_tab() {
                tab.defocus_text_input();
            }
            return BrowserCommand::SetImeAllowed {
                allowed: enable_ime || self.renderer.chrome.accepts_text_input(),
                position: self.input.mouse_position,
            };
        }
        let needs_repaint = match source {
            ActionSource::Chrome | ActionSource::ChromePress => {
                self.renderer.chrome.needs_repaint()
            }
            ActionSource::ContextMenu => self.renderer.menu.needs_repaint(),
        };
        if needs_repaint {
            BrowserCommand::RequestRedraw
        } else {
            BrowserCommand::None
        }
    }

    /// Opens the context menu for a right-press at window logical `(px, py)`.
    ///
    /// Builds a [`ClickContext`] (positions, link under the cursor, document
    /// URL, element under the cursor) and hands it to the menu. The menu only
    /// opens over the inspected page pane, never over the chrome or the
    /// DevTools pane.
    fn open_context_menu(&mut self, px: f32, py: f32) -> BrowserCommand {
        let width = self.renderer.render_state.viewport().0;
        let height = self.renderer.render_state.viewport().1;

        let Rect {
            x: dx,
            y: dy,
            width: content_width,
            height: content_height,
        } = self.renderer.chrome.content_rect(width, height);
        if px < dx || py < dy || px > dx + content_width || py > dy + content_height {
            return BrowserCommand::None;
        }

        let page_pos = (px - dx, py - dy);

        let Some(tab) = self.active_tab_mut() else {
            return BrowserCommand::None;
        };
        let document_url = tab.document_url().map(|url| url.to_string());
        let link_url = tab.link_at(page_pos.0, page_pos.1);

        // Hit-test the page to find the DOM element under the cursor, so the
        // menu can offer "Inspect" for it.
        let dom_id = tab.inspect_element_at(page_pos.0, page_pos.1);

        let ctx = ClickContext {
            window_pos: (px, py),
            page_pos,
            link_url,
            document_url,
            dom_id,
        };

        if self.renderer.menu.open(&ctx) {
            BrowserCommand::RequestRedraw
        } else {
            BrowserCommand::None
        }
    }

    /// Dispatches a pointer move and updates hover state for the active tab.
    ///
    /// Returns whether the move changed any visual state (and thus requires a
    /// repaint).
    fn handle_pointer_move(&mut self, x: f64, y: f64) -> bool {
        let sf = self.renderer.render_state.scale_factor;
        let (px, py) = ((x / sf) as f32, (y / sf) as f32);
        let v_width = self.renderer.render_state.viewport().0;
        let v_height = self.renderer.render_state.viewport().1;

        // An open context menu intercepts every move before chrome/page.
        if self.renderer.menu.is_open()
            && self
                .renderer
                .menu
                .pointer_event(v_width, v_height, PointerEvent::Move { x: px, y: py })
                .consumed
        {
            return self.renderer.menu.needs_repaint();
        }

        // The chrome receives every move so it can track its own hover state.
        let result = self.renderer.chrome.pointer_event(
            v_width,
            v_height,
            PointerEvent::Move { x: px, y: py },
            ElementState::Released,
        );

        if result.consumed {
            return self.renderer.chrome.needs_repaint();
        }

        // Forward to the active tab for page hover tracking.
        let Rect { x: dx, y: dy, .. } = self.renderer.chrome.content_rect(v_width, v_height);
        let (px, py) = (px - dx, py - dy);
        let tab_repaint = self
            .active_tab_mut()
            .is_some_and(|tab| tab.handle_pointer_move(px, py).0);

        // Update the pending cursor from the element under the pointer.
        self.pending_cursor = self
            .active_tab_mut()
            .and_then(|tab| tab.cursor_at(px, py))
            .map(|cs| cursor_style_to_icon(&cs));

        tab_repaint || self.renderer.chrome.needs_repaint()
    }

    /// Handles scrolling for the pane under the pointer, updating its layout
    /// container offsets; scrolls outside web content go to the chrome.
    fn handle_scroll(&mut self, delta: MouseScrollDelta) {
        let (scroll_x, scroll_y) = match delta {
            MouseScrollDelta::LineDelta(x, y) => (-x * 60.0, -y * 60.0),
            MouseScrollDelta::PixelDelta(pos) => (-pos.x as f32, -pos.y as f32),
        };

        let (w_width, w_height) = self.renderer.render_state.viewport();
        let Rect {
            x: sx,
            y: sy,
            width,
            height,
        } = self.renderer.chrome.content_rect(w_width, w_height);

        let sf = self.renderer.render_state.scale_factor;
        let (mouse_x, mouse_y) = (
            (self.input.mouse_position.0 / sf) as f32 - sx,
            (self.input.mouse_position.1 / sf) as f32 - sy,
        );

        // `mouse_x`/`mouse_y` are already relative to the content rect.
        let outside_content = mouse_x < 0.0 || mouse_y < 0.0 || mouse_x > width || mouse_y > height;

        if outside_content {
            self.renderer
                .chrome
                .handle_scroll(w_width, w_height, mouse_x, mouse_y, scroll_x, scroll_y);
            return;
        }

        let Some(tab) = self.active_tab_mut() else {
            return;
        };

        // Prefer the scrollable container under the cursor.
        tab.scroll_at(mouse_x, mouse_y, scroll_x, scroll_y, (width, height));
    }

    fn handle_devtools_request(&mut self, id: u64, method: String, params: String) {
        // getVersion does not strictly require a page tab: when a page is
        // loaded, return its real version info so the DevTools pane can load
        // the DOM tree. When no page is loaded yet, return a minimal response
        // so the DevTools pane can connect and show "connected" status.
        if method == "getVersion" {
            if let Some(target_tab) = self.active_tab_mut()
                && let Ok(data) = target_tab.inspect("getVersion", "{}")
            {
                let response = serde_json::json!({ "ok": true, "data": data }).to_string();
                self.renderer.chrome.on_devtools_response(id, response);
                return;
            }
            let response = serde_json::json!({
                "ok": true,
                "data": {
                    "domVersion": 0,
                    "layoutVersion": 0,
                    "url": null,
                }
            })
            .to_string();
            self.renderer.chrome.on_devtools_response(id, response);
            return;
        }

        let response = match self.active_tab_mut() {
            Some(target_tab) => match target_tab.inspect(&method, &params) {
                Ok(data) => serde_json::json!({ "ok": true, "data": data }).to_string(),
                Err(error) => serde_json::json!({ "ok": false, "error": error }).to_string(),
            },
            None => serde_json::json!({
                "ok": false,
                "error": "no inspected page",
            })
            .to_string(),
        };
        self.renderer.chrome.on_devtools_response(id, response);
    }
}

/// Where a [`ChromeAction`] came from; decides whose repaint flag closes the
/// event handling in [`BrowserUi::dispatch_action`].
#[derive(Debug, Clone, Copy, PartialEq)]
enum ActionSource {
    /// A pointer press on the chrome also transfers keyboard focus.
    ChromePress,
    /// The action was produced by the chrome.
    Chrome,
    /// The action was produced by the context menu.
    ContextMenu,
}

/// While the IME owns a preedit, keys such as Enter and Backspace operate
/// on the composition. Only IME events should change the field in that case.
fn key_to_text_event(
    key: &winit::keyboard::Key,
    text: Option<&str>,
    ctrl: bool,
    composing: bool,
) -> Option<InputTextEvent> {
    use winit::keyboard::{Key, NamedKey};

    if composing {
        return None;
    }
    match key {
        Key::Character(ch) if ctrl => match ch.as_str() {
            "z" | "Z" => Some(InputTextEvent::Undo),
            "y" | "Y" => Some(InputTextEvent::Redo),
            _ => None,
        },
        Key::Named(NamedKey::Enter) => Some(InputTextEvent::Enter),
        Key::Named(NamedKey::Backspace) => Some(InputTextEvent::Key(InputTextKey::Backspace)),
        Key::Named(NamedKey::Delete) => Some(InputTextEvent::Key(InputTextKey::Delete)),
        Key::Named(NamedKey::ArrowLeft) => Some(InputTextEvent::Key(InputTextKey::Left)),
        Key::Named(NamedKey::ArrowRight) => Some(InputTextEvent::Key(InputTextKey::Right)),
        Key::Named(NamedKey::Home) => Some(InputTextEvent::Key(InputTextKey::Home)),
        Key::Named(NamedKey::End) => Some(InputTextEvent::Key(InputTextKey::End)),
        _ if !ctrl => text.map(|text| InputTextEvent::Insert(text.to_owned())),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::browser::core::webview::JsPolicy;
    use crate::engine::renderer_model::DrawCommand;

    fn ui_with_one_tab() -> BrowserUi {
        let tab = Tab::new(ColorScheme::default(), JsPolicy::default());
        BrowserUi::with_tab(tab)
    }

    #[test]
    fn composition_keys_do_not_submit_or_edit_the_field() {
        use winit::keyboard::{Key, NamedKey};
        for key in [
            Key::Named(NamedKey::Enter),
            Key::Named(NamedKey::Backspace),
            Key::Named(NamedKey::ArrowLeft),
            Key::Character("a".into()),
        ] {
            assert_eq!(key_to_text_event(&key, Some("a"), false, true), None);
        }
        assert_eq!(
            key_to_text_event(&Key::Named(NamedKey::Enter), None, false, false),
            Some(InputTextEvent::Enter)
        );
    }

    /// A sink that records frames instead of presenting them.
    ///
    /// Before the `DrawSink` port the whole redraw path required a real
    /// `wgpu` surface, so none of it was reachable from a unit test. Recording
    /// the frames is enough to assert what the browser layer produced.
    #[derive(Default)]
    struct RecordingSink {
        frames: Vec<Vec<crate::engine::renderer_model::DrawCommand>>,
        pending: Vec<crate::engine::renderer_model::DrawCommand>,
        size: (u32, u32),
        scale_factor: f64,
    }

    impl DrawSink for RecordingSink {
        fn upload(&mut self, commands: &[crate::engine::renderer_model::DrawCommand]) {
            self.pending.extend_from_slice(commands);
        }

        fn present(&mut self) -> Result<(), crate::platform::renderer::draw_sink::DrawError> {
            self.frames.push(std::mem::take(&mut self.pending));
            Ok(())
        }

        fn resize(&mut self, size: (u32, u32)) {
            self.size = size;
        }

        fn set_scale_factor(&mut self, scale_factor: f64) {
            self.scale_factor = scale_factor;
        }
    }

    #[test]
    fn redraw_produces_a_frame_without_a_gpu() {
        let mut ui = ui_with_one_tab();
        ui.set_window((800, 600), 1.0, "test".to_string());
        let mut sink = RecordingSink::default();

        ui.redraw(&mut sink);

        assert_eq!(
            sink.frames.len(),
            1,
            "redraw must present exactly one frame"
        );
        let frame = &sink.frames[0];
        assert!(!frame.is_empty());
        // The frame is a balanced clip/transform scope: page, then chrome, then
        // the context menu on top.
        assert!(matches!(frame.first(), Some(DrawCommand::PushClip { .. })));
        assert_eq!(
            frame
                .iter()
                .filter(|c| matches!(c, DrawCommand::PopClip))
                .count(),
            frame
                .iter()
                .filter(|c| matches!(c, DrawCommand::PushClip { .. }))
                .count(),
            "clip scopes must be balanced: {frame:?}"
        );
    }

    #[test]
    fn apply_draw_commands_does_not_present() {
        let mut ui = ui_with_one_tab();
        ui.set_window((800, 600), 1.0, "test".to_string());

        // `apply_draw_commands` re-sends what is already recorded rather than
        // rebuilding, so the buffer has to be populated first.
        let mut priming = RecordingSink::default();
        ui.redraw(&mut priming);
        assert!(!priming.frames.is_empty());

        let mut sink = RecordingSink::default();
        ui.apply_draw_commands(&mut sink);

        assert!(
            sink.frames.is_empty(),
            "apply_draw_commands records without presenting"
        );
        assert!(
            !sink.pending.is_empty(),
            "apply_draw_commands must upload the recorded frame"
        );
    }

    #[test]
    fn resize_reaches_the_sink_as_plain_pixels() {
        // `WindowEvent::ScaleFactorChanged` carries a winit-internal
        // `InnerSizeWriter` that cannot be constructed outside winit, so the
        // scale-factor half of the forwarding is covered by
        // `platform::renderer::draw_sink` instead.
        let mut ui = ui_with_one_tab();
        ui.set_window((800, 600), 1.0, "test".to_string());
        let mut sink = RecordingSink::default();

        let cmd = ui.handle_window_event(
            WindowEvent::Resized(winit::dpi::PhysicalSize::new(1024, 768)),
            &mut sink,
        );

        assert!(matches!(cmd, BrowserCommand::RequestRedraw));
        // The port speaks `(u32, u32)`, not `PhysicalSize<u32>`: the browser
        // layer stays free of winit's pixel types.
        assert_eq!(sink.size, (1024, 768));
        assert_eq!(sink.frames.len(), 1, "a resize repaints");
    }

    #[test]
    fn redraw_requested_event_presents_a_frame() {
        let mut ui = ui_with_one_tab();
        ui.set_window((800, 600), 1.0, "test".to_string());
        let mut sink = RecordingSink::default();

        let cmd = ui.handle_window_event(WindowEvent::RedrawRequested, &mut sink);

        assert!(matches!(cmd, BrowserCommand::RenameWindowTitle));
        assert_eq!(sink.frames.len(), 1);
    }

    /// `add_tab` used to bump the id counter and drop the tab on the floor, so
    /// a second tab could never be reached.
    #[test]
    fn add_tab_inserts_without_stealing_focus() {
        let mut ui = ui_with_one_tab();
        let original = ui.active_tab_id().expect("the fixture has a tab");

        let first = ui.add_tab(Tab::new(ColorScheme::default(), JsPolicy::default()));
        let second = ui.add_tab(Tab::new(ColorScheme::default(), JsPolicy::default()));

        assert_ne!(first, second, "each tab gets its own id");
        assert_ne!(first, original);
        assert_ne!(second, first);
        assert!(ui.tab(&first).is_some(), "first tab is retrievable");
        assert!(ui.tab(&second).is_some(), "second tab is retrievable");
        assert_eq!(
            ui.active_tab_id(),
            Some(original),
            "adding a tab must not move the active tab"
        );
    }

    #[test]
    fn tab_ids_are_not_reused() {
        let mut ui = BrowserUi::with_chrome(Box::new(BasicChrome::new()));
        let first = ui.add_tab(Tab::new(ColorScheme::default(), JsPolicy::default()));
        let second = ui.add_tab(Tab::new(ColorScheme::default(), JsPolicy::default()));

        assert_ne!(first, second);
        assert!(ui.active_tab_id().is_none(), "no tab is active yet");
    }

    #[test]
    fn get_document_serializes_children_under_the_document_root() {
        let mut ui = ui_with_one_tab();
        ui.active_tab_mut()
            .unwrap()
            .navigate("https://example.test/index.html".parse().expect("url"));
        ui.active_tab_mut()
            .unwrap()
            .on_fetch_succeeded_html("<html><body><p id=\"a\">hello</p></body></html>".to_string());

        let doc = ui
            .active_tab_mut()
            .unwrap()
            .inspect("getDocument", "{}")
            .expect("document payload");
        assert_eq!(doc["type"], "document");

        // The frontend descends into synthetic roots, so the document node
        // must expose element children (e.g. <html>).
        let children = doc["children"].as_array().expect("children array");
        assert!(
            children
                .iter()
                .any(|child| child["type"] == "element" && child["tag"] == "html"),
            "document root must expose the <html> element: {doc}"
        );
    }

    #[test]
    fn get_version_reports_document_url() {
        let mut ui = ui_with_one_tab();
        ui.active_tab_mut()
            .unwrap()
            .navigate("https://example.test/index.html".parse().expect("url"));
        ui.active_tab_mut()
            .unwrap()
            .on_fetch_succeeded_html("<html><body>hi</body></html>".to_string());

        let version = ui
            .active_tab_mut()
            .unwrap()
            .inspect("getVersion", "{}")
            .expect("version payload");
        assert_eq!(
            version["url"].as_str(),
            Some("https://example.test/index.html"),
            "getVersion must expose the inspected document URL: {version}"
        );
        assert!(
            version["domVersion"].is_u64(),
            "domVersion must be a number: {version}"
        );
        assert!(
            version["layoutVersion"].is_u64(),
            "layoutVersion must be a number: {version}"
        );
    }
}
