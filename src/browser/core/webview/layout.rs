//! Layout, style resolution, geometry publishing and animation state.

use super::*;

/// Inputs owned by the page loader and resource pipeline that a layout build
/// needs to snapshot.
#[derive(Clone, Copy)]
pub(super) struct LayoutContext<'a> {
    pub(super) document: Option<&'a DocumentInfo>,
    pub(super) images: &'a HashMap<String, Image>,
    pub(super) audio: &'a HashMap<String, Arc<[u8]>>,
    pub(super) scripting_mode: ScriptingMode,
}

/// Owns the document's resolved styles, background layout task, positioned
/// layout tree, geometry publishing, and animation runtime.
pub(super) struct LayoutEngine {
    pub(super) resolved_styles: Arc<layouter::css_resolver::ResolvedStyles>,
    pub(super) resolved_keyframes: Arc<layouter::css_resolver::KeyframesRegistry>,
    pub(super) resolved_styles_version: u64,
    pub(super) layout_and_info: Option<(LayoutNode, InfoNode)>,

    pub(super) dirty: FrameDirty,

    pub(super) text_measurer: Option<Arc<PlatformTextMeasurer>>,
    pub(super) audio_sinks: Arc<dyn AudioSinkFactory>,

    pub(super) system_color_scheme: ColorScheme,
    pub(super) viewport: (f32, f32),

    pub(super) layout_processor: layouter::LayoutProcessor,
    pub(super) layout_pending: bool,
    pub(super) layout_requested_version: u64,
    pub(super) layout_applied_version: u64,
    pub(super) positioned_layout: Option<(u64, (f32, f32))>,
    pub(super) geometry: GeometryHub,
    pub(super) layout_dom_refs: Vec<Weak<RefCell<TreeNode<HtmlNodeType>>>>,
    pub(super) interaction_state: Arc<InteractionState>,
    pub(super) interaction_version: u64,
    pub(super) snapshot_cache: Option<SnapshotCache>,
    pub(super) iframe_content: HashMap<u64, DomSnapshot>,

    pub(super) animation_runtime: AnimationRuntime,
    pub(super) animation_last_tick: Option<Instant>,
    pub(super) animation_time_ms: f64,
    pub(super) animated_overrides: AnimatedOverrides,
    pub(super) animation_visible: bool,
    pub(super) latest_animation_inputs: crate::engine::animation::AnimationInputs,

    pub(super) write_back_tx: mpsc::Sender<(u32, crate::engine::ui::registry::DomWrite)>,
    pub(super) write_back_rx: mpsc::Receiver<(u32, crate::engine::ui::registry::DomWrite)>,

    pub(super) pending_fragment_scroll: Option<String>,
    pub(super) fragment_ready_version: Option<u64>,
}

impl LayoutEngine {
    pub(super) fn new(system_color_scheme: ColorScheme) -> Self {
        let (write_back_tx, write_back_rx) = mpsc::channel();
        Self {
            resolved_styles: Arc::new(layouter::css_resolver::ResolvedStyles::default()),
            resolved_keyframes: Arc::new(layouter::css_resolver::KeyframesRegistry::new()),
            resolved_styles_version: 0,
            layout_and_info: None,
            dirty: FrameDirty::default(),
            text_measurer: None,
            audio_sinks: default_audio_sink_factory(),
            system_color_scheme,
            viewport: (800.0, 600.0),
            layout_processor: layouter::LayoutProcessor::new(),
            layout_pending: false,
            layout_requested_version: 0,
            layout_applied_version: 0,
            positioned_layout: None,
            geometry: GeometryHub::default(),
            layout_dom_refs: Vec::new(),
            interaction_state: Arc::new(InteractionState::default()),
            interaction_version: 0,
            snapshot_cache: None,
            iframe_content: HashMap::new(),
            animation_runtime: AnimationRuntime::new(),
            animation_last_tick: None,
            animation_time_ms: 0.0,
            animated_overrides: HashMap::new(),
            animation_visible: true,
            latest_animation_inputs: HashMap::new(),
            write_back_tx,
            write_back_rx,
            pending_fragment_scroll: None,
            fragment_ready_version: None,
        }
    }

    /// Resets all layout state for a new navigation.
    pub(super) fn reset(&mut self) {
        Arc::make_mut(&mut self.resolved_styles).clear();
        Arc::make_mut(&mut self.resolved_keyframes).clear();
        self.layout_and_info = None;
        self.dirty.clear();
        self.layout_processor = layouter::LayoutProcessor::new();
        self.layout_pending = false;
        self.layout_requested_version = 0;
        self.layout_applied_version = 0;
        self.positioned_layout = None;
        self.geometry.reset();
        self.layout_dom_refs.clear();
        self.interaction_state = Arc::new(InteractionState::default());
        self.interaction_version = 0;
        self.snapshot_cache = None;
        self.iframe_content.clear();
        self.animation_runtime.clear();
        self.animation_last_tick = None;
        self.animation_time_ms = 0.0;
        self.animated_overrides.clear();
        self.animation_visible = true;
        self.latest_animation_inputs.clear();
        self.pending_fragment_scroll = None;
        self.fragment_ready_version = None;
        let (write_back_tx, write_back_rx) = mpsc::channel();
        self.write_back_tx = write_back_tx;
        self.write_back_rx = write_back_rx;
    }

    /// Resets per-document layout state when a fresh HTML document arrives.
    pub(super) fn reset_document_state(&mut self) {
        self.geometry.reset();
        self.snapshot_cache = None;
        self.iframe_content.clear();
    }

    pub(super) fn begin_document_fragment(&mut self, fragment: Option<String>) {
        self.pending_fragment_scroll = fragment;
        self.fragment_ready_version = None;
    }

    pub(super) fn set_fragment_ready(&mut self, version: u64) {
        self.fragment_ready_version = Some(version);
    }

    pub(super) fn set_user_agent_styles(&mut self) {
        let ua_styles = layouter::css_resolver::CssResolver::resolve_stylesheet_with_origin(
            &CssParser::new(USER_AGENT_CSS).parse().unwrap(),
            layouter::css_resolver::StyleOrigin::UserAgent,
        );
        layouter::css_resolver::append_resolved_styles(
            Arc::make_mut(&mut self.resolved_styles),
            ua_styles.declarations,
        );
        Arc::make_mut(&mut self.resolved_keyframes).extend(ua_styles.keyframes);
        self.resolved_styles_version += 1;
    }

    pub(super) fn append_inline_stylesheet(&mut self, source: &str) {
        let sheet = CssParser::new(source).parse_lossy();
        let resolved = layouter::css_resolver::CssResolver::resolve_stylesheet(&sheet);
        layouter::css_resolver::append_resolved_styles(
            Arc::make_mut(&mut self.resolved_styles),
            resolved.declarations,
        );
        Arc::make_mut(&mut self.resolved_keyframes).extend(resolved.keyframes);
        self.resolved_styles_version += 1;
    }

    pub(super) fn apply_resolved_styles_and_relayout(
        &mut self,
        resolved: layouter::css_resolver::StylesheetResolution,
        ctx: LayoutContext<'_>,
    ) {
        layouter::css_resolver::append_resolved_styles(
            Arc::make_mut(&mut self.resolved_styles),
            resolved.declarations,
        );
        Arc::make_mut(&mut self.resolved_keyframes).extend(resolved.keyframes);
        self.resolved_styles_version += 1;
        self.update_layout(ctx);
    }

    pub(super) fn rebuild_styles_and_layout(
        &mut self,
        ctx: LayoutContext<'_>,
        linked_css: &[String],
    ) {
        let Some(document) = ctx.document else {
            self.dirty.clear_style();
            self.update_layout(ctx);
            return;
        };
        self.dirty.clear_style();
        perf_scope!(resolve_styles);
        let mut resolved = layouter::css_resolver::CssResolver::resolve_stylesheet_with_origin(
            &CssParser::new(USER_AGENT_CSS).parse().unwrap(),
            layouter::css_resolver::StyleOrigin::UserAgent,
        );
        #[cfg(any(feature = "profile", debug_assertions))]
        let mut stylesheet_count = 1;
        for source in linked_css {
            let sheet = CssParser::new(source).parse_lossy();
            resolved.append(layouter::css_resolver::CssResolver::resolve_stylesheet(
                &sheet,
            ));
            #[cfg(any(feature = "profile", debug_assertions))]
            {
                stylesheet_count += 1;
            }
        }
        for style in document.dom.get_elements_by_tag_name("style") {
            let source = DomTree::inner_text(&style);
            let sheet = CssParser::new(&source).parse_lossy();
            let mut sheet_resolution =
                layouter::css_resolver::CssResolver::resolve_stylesheet(&sheet);
            if let Some(shadow_root_id) = crate::engine::html::parser::shadow_root_owner_id(&style)
            {
                sheet_resolution.set_shadow_root(shadow_root_id);
            }
            resolved.append(sheet_resolution);
            #[cfg(any(feature = "profile", debug_assertions))]
            {
                stylesheet_count += 1;
            }
        }
        #[cfg(any(feature = "profile", debug_assertions))]
        let resolve_styles_time = resolve_styles.elapsed();
        profile_log!(
            target: "PageLoad",
            log::Level::Info,
            "[StyleResolve] stylesheet_resolve: {:?} (sheets: {})",
            resolve_styles_time,
            stylesheet_count,
        );
        self.resolved_styles = Arc::new(resolved.declarations);
        self.resolved_keyframes = Arc::new(resolved.keyframes);
        self.resolved_styles_version += 1;
        self.update_layout(ctx);
    }

    /// Rebuilds layout after a DOM commit. Stylesheets are resolved again only
    /// when the style flag is set; a plain DOM mutation reuses resolved styles.
    pub(super) fn refresh_layout_after_dom_change(
        &mut self,
        ctx: LayoutContext<'_>,
        linked_css: &[String],
    ) {
        if self.dirty.needs_style() {
            self.rebuild_styles_and_layout(ctx, linked_css);
        } else {
            self.update_layout(ctx);
        }
    }

    pub(super) fn ensure_text_measurer(&mut self) {
        if self.text_measurer.is_none() {
            self.text_measurer = Some(Arc::new(PlatformTextMeasurer::new().unwrap()));
        }
    }

    pub(super) fn set_text_measurer(&mut self, measurer: Option<Arc<PlatformTextMeasurer>>) {
        if let Some(measurer) = &measurer {
            self.text_measurer = Some(Arc::clone(measurer));
        } else {
            self.text_measurer = None;
        }
    }

    pub(super) fn text_measurer(&self) -> Option<&Arc<PlatformTextMeasurer>> {
        self.text_measurer.as_ref()
    }

    pub(super) fn set_system_color_scheme(&mut self, scheme: ColorScheme, ctx: LayoutContext<'_>) {
        if self.system_color_scheme == scheme {
            return;
        }
        self.system_color_scheme = scheme;
        self.update_layout(ctx);
    }

    /// Builds a snapshot and hands the heavy tree construction to the background.
    pub(super) fn update_layout(&mut self, ctx: LayoutContext<'_>) {
        let Some(doc_info) = ctx.document else {
            return;
        };
        self.ensure_text_measurer();

        let dom_version = doc_info.dom.version();
        #[cfg(any(feature = "profile", debug_assertions))]
        let mut snapshot_build_time = std::time::Duration::ZERO;
        #[cfg(any(feature = "profile", debug_assertions))]
        let mut snapshot_cached = false;

        let (snapshot, dom_refs) = if let Some(cache) = &self.snapshot_cache
            && cache.dom_version == dom_version
        {
            #[cfg(any(feature = "profile", debug_assertions))]
            {
                snapshot_cached = true;
            }
            (Arc::clone(&cache.snapshot), cache.dom_refs.clone())
        } else {
            perf_scope!(snapshot_build);
            let (snapshot, dom_refs) = DomSnapshot::from_tree(&doc_info.dom.root);
            #[cfg(any(feature = "profile", debug_assertions))]
            {
                snapshot_build_time = snapshot_build.elapsed();
            }
            let snapshot = Arc::new(snapshot);
            self.snapshot_cache = Some(SnapshotCache {
                dom_version,
                snapshot: Arc::clone(&snapshot),
                dom_refs: dom_refs.clone(),
            });
            (snapshot, dom_refs)
        };
        profile_log!(
            target: "PageLoad",
            log::Level::Info,
            "[DomSnapshot] build: {:?} (cache hit: {})",
            snapshot_build_time,
            snapshot_cached,
        );
        let root = snapshot.roots()[0];

        let media_environment =
            layouter::css_resolver::MediaEnvironment::new(self.viewport, self.system_color_scheme);
        let existing_custom_nodes = self.collect_custom_nodes();
        let task = layouter::LayoutTask {
            snapshot,
            root,
            resolved_styles: Arc::clone(&self.resolved_styles),
            media_environment,
            measurer: self.text_measurer.clone().unwrap(),
            audio_sinks: Arc::clone(&self.audio_sinks),
            system_color_scheme: self.system_color_scheme,
            scripting_mode: ctx.scripting_mode,
            images: ctx.images.clone(),
            audio: ctx.audio.clone(),
            parent: InheritedCss {
                text_flow_style: TextFlowStyle {
                    font_size: 16.0,
                    ..Default::default()
                },
                ..Default::default()
            },
            chain: ElementChain::default(),
            write_back_sender: Some(self.write_back_tx.clone()),
            styles_version: self.resolved_styles_version,
            dom_version,
            version: 0,
            interaction: Arc::clone(&self.interaction_state),
            interaction_version: self.interaction_version,
            existing_custom_nodes,
            animated_overrides: self.animated_overrides.clone(),
        };
        self.layout_dom_refs = dom_refs;
        self.layout_requested_version = self.layout_processor.send(task);
        self.layout_pending = true;
    }

    fn collect_custom_nodes(
        &self,
    ) -> std::collections::HashMap<u32, Arc<dyn crate::engine::ui::custom_node::CustomNode>> {
        fn walk(
            info: &InfoNode,
            out: &mut std::collections::HashMap<
                u32,
                Arc<dyn crate::engine::ui::custom_node::CustomNode>,
            >,
        ) {
            if let NodeKind::Custom { node, .. } = &info.kind
                && let Some(dom_id) = info.dom_id
            {
                out.entry(dom_id).or_insert_with(|| Arc::clone(node));
            }
            for child in &info.children {
                walk(child, out);
            }
        }
        let mut out = std::collections::HashMap::new();
        if let Some((_, info)) = &self.layout_and_info {
            walk(info, &mut out);
        }
        out
    }

    /// Takes completed layout results from the thread and makes them drawable.
    /// Returns whether a result was applied (and layout was re-run).
    pub(super) fn try_apply_layout_results(
        &mut self,
        ctx: LayoutContext<'_>,
        script: &mut ScriptRuntime,
    ) -> bool {
        let mut applied_any = false;
        while let Some(result) = self.layout_processor.try_receive() {
            let LayoutResult {
                layout,
                mut info,
                animation_inputs,
                version,
            } = result;
            if version < self.layout_requested_version {
                continue;
            }
            if let Some((_, old_info)) = self.layout_and_info.as_ref() {
                let mut scroll_offsets = HashMap::new();
                capture_scroll_offsets(old_info, &mut scroll_offsets);
                apply_scroll_offsets(&mut info, &scroll_offsets);
            }

            self.layout_and_info = Some((layout, info));
            self.latest_animation_inputs = animation_inputs;
            self.layout_applied_version = version;
            self.layout_pending = false;
            self.geometry.finish_dom_relayout();
            self.dirty.mark_paint();
            self.relayout(self.viewport, ctx, script);
            applied_any = true;
        }
        applied_any
    }

    pub(super) fn position_layout_if_needed(&mut self) {
        let viewport = self.viewport;
        if self.positioned_layout == Some((self.layout_applied_version, viewport)) {
            return;
        }
        let Some((layout, info)) = self.layout_and_info.as_mut() else {
            return;
        };

        let mut position = || {
            for _ in 0..3 {
                ui_layout::LayoutEngine::layout(layout, viewport.0, viewport.1);
                if !layouter::constrain_auto_grid_track_items(layout) {
                    break;
                }
            }
            layouter::correct_atomic_inline_spacing_with_info(layout, info);
            layouter::align_table_columns(layout, info);
            layouter::refresh_missing_text_layout_results(layout, info, viewport);
            layouter::resolve_anchor_positioning(layout, info);
        };
        if let Some(cache) = &self.snapshot_cache {
            cache.snapshot.with_layout_stack(position);
        } else {
            position();
        }

        self.positioned_layout = Some((self.layout_applied_version, viewport));
    }

    pub(super) fn set_interaction_paths(
        &mut self,
        hovered_path: Vec<u32>,
        active_path: Vec<u32>,
        ctx: LayoutContext<'_>,
    ) -> bool {
        let next = InteractionState {
            hovered_path,
            active_path,
        };
        if *self.interaction_state == next {
            return false;
        }
        self.interaction_state = Arc::new(next);
        self.interaction_version = self.interaction_version.saturating_add(1);
        self.update_layout(ctx);
        true
    }

    pub(super) fn clear_active_interaction(&mut self, ctx: LayoutContext<'_>) -> bool {
        if self.interaction_state.active_path.is_empty() {
            return false;
        }
        let next = InteractionState {
            hovered_path: self.interaction_state.hovered_path.clone(),
            active_path: Vec::new(),
        };
        self.interaction_state = Arc::new(next);
        self.interaction_version = self.interaction_version.saturating_add(1);
        self.update_layout(ctx);
        true
    }

    pub(super) fn relayout(
        &mut self,
        viewport: (f32, f32),
        ctx: LayoutContext<'_>,
        script: &mut ScriptRuntime,
    ) {
        if self.viewport != viewport {
            self.viewport = viewport;
            self.geometry.reset_budget();
            script.send(JsTask::SetViewport {
                width: viewport.0,
                height: viewport.1,
            });
            self.update_layout(ctx);
        }
        self.position_layout_if_needed();

        if fragment_layout_is_ready(self.fragment_ready_version, self.layout_applied_version)
            && let Some((layout, info)) = self.layout_and_info.as_mut()
            && fragment_scroll_update(
                layout,
                info,
                &self.layout_dom_refs,
                self.pending_fragment_scroll.as_deref(),
                viewport.1,
            )
        {
            self.pending_fragment_scroll = None;
            self.dirty.mark_paint();
        }

        self.run_post_layout(viewport, script);
    }

    pub(super) fn scroll_at(
        &mut self,
        px: f32,
        py: f32,
        dx: f32,
        dy: f32,
        viewport: (f32, f32),
        ctx: LayoutContext<'_>,
        script: &mut ScriptRuntime,
    ) {
        let Some(scrolled_id) = self.layout_and_info_mut().and_then(|(layout, info)| {
            crate::engine::input::scroll_at(layout, info, viewport, px, py, dx, dy)
        }) else {
            return;
        };
        self.geometry.reset_budget();
        if scrolled_id != crate::engine::input::NO_SCROLL_DOM_ID {
            self.geometry.queue_scroll_event(scrolled_id);
        }
        self.relayout(viewport, ctx, script);
    }

    fn run_post_layout(&mut self, viewport: (f32, f32), script: &mut ScriptRuntime) {
        for _ in 0..self::geometry::MAX_POST_LAYOUT_PASSES {
            let published = self.publish_geometry(viewport, script);
            let dispatched = if published {
                false
            } else {
                self.dispatch_scroll_events(script)
            };
            if !published && !dispatched {
                break;
            }
        }
    }

    fn publish_geometry(&mut self, viewport: (f32, f32), script: &mut ScriptRuntime) -> bool {
        let Some((layout, info)) = self.layout_and_info.as_ref() else {
            return false;
        };
        self.geometry
            .publish(
                layout,
                info,
                &self.layout_dom_refs,
                viewport,
                self.layout_applied_version,
                script,
            )
            .is_some()
    }

    pub(super) fn dispatch_scroll_events(&mut self, script: &mut ScriptRuntime) -> bool {
        if !self.geometry.can_dispatch_scroll_events() {
            return false;
        }
        let sent = self
            .geometry
            .dispatch_scroll_events(&self.layout_dom_refs, script);
        sent > 0
    }

    pub(super) fn scroll_to_fragment(&mut self, url: &Url, script: &mut ScriptRuntime) {
        self.geometry.reset_budget();
        script.send(JsTask::SetDocumentUrl {
            url: url.to_string(),
        });
        self.pending_fragment_scroll = Some(url.fragment().unwrap_or("").to_string());
        self.fragment_ready_version = Some(self.layout_applied_version);
        self.dirty.mark_paint();
    }

    pub(super) fn layout_and_info(&self) -> Option<(&LayoutNode, &InfoNode)> {
        self.layout_and_info.as_ref().map(|(l, i)| (l, i))
    }

    pub(super) fn layout_and_info_mut(&mut self) -> Option<(&LayoutNode, &mut InfoNode)> {
        self.layout_and_info.as_mut().map(|(l, i)| (&*l, i))
    }

    pub(super) fn cursor_at(&self, x: f32, y: f32) -> Option<CursorStyle> {
        let (layout, info) = self.layout_and_info.as_ref()?;
        let path = hit_test(layout, info, x, y);

        let mut has_text_node = false;
        for hit in path.iter() {
            match &hit.info.kind {
                NodeKind::Text { .. } => {
                    has_text_node = true;
                }
                NodeKind::Container { style, .. }
                | NodeKind::Custom { style, .. }
                | NodeKind::Svg { style, .. } => match &style.cursor {
                    CursorStyle::Keyword(CursorKeyword::Auto) => continue,
                    other => return Some(other.clone()),
                },
                _ => continue,
            }
        }

        if has_text_node {
            Some(CursorStyle::Keyword(CursorKeyword::Text))
        } else {
            Some(CursorStyle::Keyword(CursorKeyword::Default))
        }
    }

    pub(super) fn set_animation_visible(&mut self, visible: bool) {
        if self.animation_visible == visible {
            return;
        }
        self.animation_visible = visible;
        self.animation_last_tick = None;
    }

    pub(super) fn sample_animation_runtime(&mut self, ctx: LayoutContext<'_>) {
        if self.animation_visible {
            let now = Instant::now();
            if let Some(last) = self.animation_last_tick {
                self.animation_time_ms += now.duration_since(last).as_secs_f64() * 1000.0;
            }
            self.animation_last_tick = Some(now);
        } else {
            self.animation_last_tick = None;
        }

        let sample = self.animation_runtime.sample(
            self.animation_time_ms,
            self.animation_visible,
            &self.latest_animation_inputs,
            &self.resolved_keyframes,
            self.system_color_scheme,
        );

        if sample.dirty || sample.overrides != self.animated_overrides {
            self.animated_overrides = sample.overrides;
            self.update_layout(ctx);
            self.dirty.mark_paint();
        } else if sample.active {
            self.dirty.mark_paint();
        }
    }

    pub(super) fn needs_redraw(&self) -> bool {
        self.dirty.needs_paint()
            || self
                .layout_and_info
                .as_ref()
                .is_some_and(|(_, info)| crate::engine::input::any_custom_node_needs_repaint(info))
    }

    pub(super) fn clear_redraw_flag(&mut self) {
        self.dirty.clear_paint();
    }

    /// Applies form-control write-backs to the live DOM and requests layout
    /// when anything changed. Returns `(applied, form_submit_node_ids)`.
    pub(super) fn apply_write_backs(&mut self, ctx: LayoutContext<'_>) -> (bool, Vec<u32>) {
        use crate::engine::ui::registry::DomWrite;
        let mut applied = false;
        let mut submits: Vec<u32> = Vec::new();
        while let Ok((node_id, write)) = self.write_back_rx.try_recv() {
            if let Some(weak) = self.layout_dom_refs.get(node_id as usize)
                && let Some(node) = weak.upgrade()
            {
                match write {
                    DomWrite::Value(value) => node.borrow_mut().value.set_attr("value", value),
                    DomWrite::Checked(checked) => {
                        if checked
                            && node.borrow().value.tag_name() == Some("input")
                            && node
                                .borrow()
                                .value
                                .get_attr("type")
                                .is_some_and(|t| t.eq_ignore_ascii_case("radio"))
                        {
                            Self::select_radio_group(&node);
                        } else {
                            node.borrow().set_checkedness(checked);
                        }
                    }
                    DomWrite::Submit => submits.push(node_id),
                }
                applied = true;
            }
            self.dirty.mark_paint();
        }
        if applied {
            self.update_layout(ctx);
        }
        (applied, submits)
    }

    fn select_radio_group(node: &NodeRef<HtmlNodeType>) {
        let name = node.borrow().value.get_attr("name").map(str::to_owned);
        if let Some(name) = name {
            let root = Self::tree_root_of(node);
            let mut stack = vec![root];
            while let Some(current) = stack.pop() {
                let children = current.borrow().children().to_vec();
                for child in children {
                    let borrow = child.borrow();
                    let is_radio = borrow.value.tag_name() == Some("input")
                        && borrow
                            .value
                            .get_attr("type")
                            .is_some_and(|t| t.eq_ignore_ascii_case("radio"))
                        && borrow.value.get_attr("name") == Some(name.as_str());
                    drop(borrow);
                    if is_radio {
                        child
                            .borrow()
                            .set_checkedness(std::rc::Rc::ptr_eq(&child, node));
                    }
                    stack.push(child);
                }
            }
        } else {
            node.borrow().set_checkedness(true);
        }
    }

    fn tree_root_of(node: &NodeRef<HtmlNodeType>) -> NodeRef<HtmlNodeType> {
        let mut current = std::rc::Rc::clone(node);
        loop {
            let parent = current.borrow().parent();
            match parent {
                Some(p) => current = p,
                None => return current,
            }
        }
    }
}

impl std::fmt::Debug for LayoutEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LayoutEngine")
            .field("viewport", &self.viewport)
            .field("layout_pending", &self.layout_pending)
            .field("layout_applied_version", &self.layout_applied_version)
            .finish()
    }
}
