//! Page loading pipeline: document parsing, stylesheet resolution, script
//! progression and page phase transitions.

use super::layout::{LayoutContext, LayoutEngine};
use super::resources::ResourcePipeline;
use super::*;
use crate::engine::url::resolve_url;
use crate::{perf_scope, profile_log};

pub(super) struct PageLoader {
    pub(super) phase: PagePhase,
    pub(super) docment_info: Option<DocumentInfo>,

    pub(super) pending_css_urls: Vec<Url>,
    pub(super) pending_css_imports: Vec<(Url, Url)>,
    pub(super) css_sheets: HashMap<Url, CssSheetState>,
    pub(super) css_import_fetches: HashSet<Url>,
    pub(super) loaded_css: Vec<String>,
    pub(super) linked_css: Vec<String>,
    pub(super) css_processor: css::processor::CssProcessor,
    pub(super) css_strategy: CssApplicationStrategy,
    pub(super) css_results_expected: usize,
    pub(super) css_results_received: usize,

    pub(super) js_policy: JsPolicy,
    pub(super) privileged: bool,

    pub(super) classic_scripts: Vec<ClassicScript>,
    pub(super) script_node_ids: Vec<Option<u64>>,
    pub(super) next_script_index: usize,
    pub(super) non_blocking_scripts_scheduled: bool,
    pub(super) next_deferred_script_index: usize,
    pub(super) window_load_dispatched: bool,
}

impl PageLoader {
    pub(super) fn new(js_policy: JsPolicy) -> Self {
        Self {
            phase: PagePhase::Init,
            docment_info: None,
            pending_css_urls: Vec::new(),
            pending_css_imports: Vec::new(),
            css_sheets: HashMap::new(),
            css_import_fetches: HashSet::new(),
            loaded_css: Vec::new(),
            linked_css: Vec::new(),
            css_processor: css::processor::CssProcessor::new(),
            css_strategy: CssApplicationStrategy::Incremental,
            css_results_expected: 0,
            css_results_received: 0,
            js_policy,
            privileged: false,
            classic_scripts: Vec::new(),
            script_node_ids: Vec::new(),
            next_script_index: 0,
            non_blocking_scripts_scheduled: false,
            next_deferred_script_index: 0,
            window_load_dispatched: false,
        }
    }

    pub(super) fn reset_for_navigation(&mut self) {
        if self.phase != PagePhase::Init {
            self.phase = PagePhase::BeforeHtmlParsing;
        }
        self.docment_info = None;
        self.pending_css_urls.clear();
        self.pending_css_imports.clear();
        self.css_sheets.clear();
        self.css_import_fetches.clear();
        self.loaded_css.clear();
        self.linked_css.clear();
        self.css_processor = css::processor::CssProcessor::new();
        self.css_results_expected = 0;
        self.css_results_received = 0;
        self.classic_scripts.clear();
        self.script_node_ids.clear();
        self.next_script_index = 0;
        self.non_blocking_scripts_scheduled = false;
        self.next_deferred_script_index = 0;
        self.window_load_dispatched = false;
    }

    pub(super) fn scripting_mode(&self) -> ScriptingMode {
        self.js_policy.into()
    }

    pub(super) fn document(&self) -> Option<&DocumentInfo> {
        self.docment_info.as_ref()
    }

    pub(super) fn base_url(&self) -> Option<&Url> {
        self.docment_info.as_ref().map(|info| &info.base_url)
    }

    pub(super) fn document_url(&self) -> Option<&Url> {
        self.docment_info.as_ref().map(|info| &info.document_url)
    }

    pub(super) fn title(&self) -> Option<&String> {
        self.docment_info.as_ref().map(|d| &d.title)
    }

    pub(super) fn mark_document_dirty(&mut self) {
        if let Some(doc_info) = self.docment_info.as_mut() {
            doc_info.dom.mark_dirty();
        }
    }

    pub(super) fn page_permissions_for(&self, url: &Url) -> Permissions {
        if self.privileged {
            Permissions::chrome()
        } else {
            Permissions::content_for(url)
        }
    }

    /// Parses a newly fetched document and resets document/load state.
    pub(super) fn load_html(
        &mut self,
        html: String,
        document_url: Url,
        resources: &mut ResourcePipeline,
        layout: &mut LayoutEngine,
        script: &mut ScriptRuntime,
    ) {
        log::info!("Fetched HTML: {}", document_url);
        layout.begin_document_fragment(document_url.fragment().map(str::to_string));
        perf_scope!(html_parse);
        let parsed = parse_html(&html, document_url, self.js_policy.into());
        #[cfg(any(feature = "profile", debug_assertions))]
        let html_parse_time = html_parse.elapsed();

        resources.reset_document_state();
        self.pending_css_urls = parsed.style_links;
        resources.set_parsed_sources(parsed.image_sources, parsed.audio_sources);
        self.classic_scripts = parsed.scripts;
        self.next_script_index = 0;
        self.non_blocking_scripts_scheduled = false;
        self.next_deferred_script_index = 0;
        self.css_results_expected = self.pending_css_urls.len();

        #[cfg(any(feature = "profile", debug_assertions))]
        let mut js_snapshot_time = std::time::Duration::ZERO;
        if self.js_policy == JsPolicy::Enabled {
            perf_scope!(js_snapshot);
            let (snapshot, dom_ids) = js_snapshot_from_tree(&parsed.dom);
            #[cfg(any(feature = "profile", debug_assertions))]
            {
                js_snapshot_time = js_snapshot.elapsed();
            }
            let permissions = self.page_permissions_for(&parsed.document_url);
            script.start(
                snapshot,
                dom_ids,
                parsed.document_url.to_string(),
                permissions,
                layout.viewport,
            );
        } else {
            script.teardown();
        }
        layout.reset_document_state();
        self.script_node_ids = {
            let js_dom_ids = script.dom_ids();
            parsed
                .script_elements
                .iter()
                .map(|element| js_dom_ids.get(element).copied())
                .collect()
        };
        self.window_load_dispatched = false;

        let css_base_url = parsed.base_url.clone();
        let docment_info = DocumentInfo {
            origin: Origin::from_url(&parsed.document_url),
            document_url: parsed.document_url,
            base_url: parsed.base_url,
            dom: parsed.dom,
            title: parsed.title,
        };
        self.docment_info = Some(docment_info);

        for inline_css in &parsed.inline_styles {
            resources.queue_css_images(inline_css, &css_base_url);
            layout.append_inline_stylesheet(inline_css);
        }
        self.phase = PagePhase::HtmlParsed;
        profile_log!(
            target: "PageLoad",
            log::Level::Info,
            "[HtmlParse] html_parse: {:?} | js_snapshot: {:?}",
            html_parse_time,
            js_snapshot_time,
        );
    }

    fn layout_context<'a>(&'a self, resources: &'a ResourcePipeline) -> LayoutContext<'a> {
        LayoutContext {
            document: self.docment_info.as_ref(),
            images: &resources.images,
            audio: &resources.audio,
            scripting_mode: self.js_policy.into(),
        }
    }

    /// Runs the page-loading phase for one tick.
    pub(super) fn tick_page(
        &mut self,
        layout: &mut LayoutEngine,
        resources: &mut ResourcePipeline,
        script: &mut ScriptRuntime,
        tasks: &mut Vec<WebViewTask>,
        on_fetch: Option<&dyn Fn(&Url, FetchKind)>,
    ) {
        match self.phase {
            PagePhase::Init => {
                layout.set_user_agent_styles();
                tasks.push(WebViewTask::AskTabHtml);
                self.phase = PagePhase::BeforeHtmlParsing;
            }
            PagePhase::BeforeHtmlParsing => {}
            PagePhase::HtmlParsed => {
                layout.ensure_text_measurer();
                let ctx = self.layout_context(resources);
                layout.update_layout(ctx);
                resources.emit_initial_resources(on_fetch, tasks);

                if self.pending_css_urls.is_empty() {
                    layout.set_fragment_ready(layout.layout_requested_version);
                    self.phase = PagePhase::CssApplied;
                } else {
                    for url in &self.pending_css_urls {
                        log::info!("Fetch requested in WebView: url={}", url);
                        if let Some(cb) = on_fetch {
                            cb(url, FetchKind::Css);
                        }
                        tasks.push(WebViewTask::Fetch {
                            url: url.clone(),
                            kind: FetchKind::Css,
                        });
                    }
                    self.phase = PagePhase::CssPending;
                }
            }
            PagePhase::CssPending => {
                self.try_apply_css_results(resources, layout);
            }
            PagePhase::CssProcessing => {
                self.try_apply_batch_result(resources, layout);
            }
            PagePhase::CssApplied => {
                self.advance_classic_scripts(layout, script, tasks);
            }
            PagePhase::ScriptApplied => {}
        }
    }

    pub(super) fn on_css_fetched(
        &mut self,
        css: String,
        resources: &mut ResourcePipeline,
        layout: &mut LayoutEngine,
        script: &mut ScriptRuntime,
    ) {
        let base_url = self
            .docment_info
            .as_ref()
            .map(|info| info.base_url.clone())
            .unwrap_or_else(|| Url::parse("about:blank").expect("valid fallback URL"));
        self.on_css_fetched_from(css, &base_url, resources, layout, script);
    }

    pub(super) fn on_css_fetched_from(
        &mut self,
        css: String,
        stylesheet_url: &Url,
        resources: &mut ResourcePipeline,
        layout: &mut LayoutEngine,
        script: &mut ScriptRuntime,
    ) {
        self.accept_stylesheet(
            stylesheet_url,
            css,
            Some(CssSink::External),
            resources,
            layout,
            script,
        );
    }

    fn accept_stylesheet(
        &mut self,
        url: &Url,
        css: String,
        sink: Option<CssSink>,
        resources: &mut ResourcePipeline,
        layout: &mut LayoutEngine,
        script: &mut ScriptRuntime,
    ) {
        if let Some(existing) = self.css_sheets.get_mut(url) {
            match existing {
                CssSheetState::Applied {
                    text,
                    sink: current,
                } if sink.is_some() => {
                    *current = sink;
                    if let Some(sink) = sink {
                        let text = text.clone();
                        self.apply_stylesheet(text, sink, resources, layout, script);
                    }
                }
                CssSheetState::Deferred { sink: current, .. } if current.is_none() => {
                    *current = sink;
                }
                _ => {}
            }
            return;
        }

        resources.queue_css_images(&css, url);
        let (imports, body) = split_css_imports(&css);
        if imports.is_empty() {
            self.css_sheets.insert(
                url.clone(),
                CssSheetState::Applied {
                    text: css.clone(),
                    sink,
                },
            );
            if let Some(sink) = sink {
                self.apply_stylesheet(css, sink, resources, layout, script);
            }
            return;
        }

        let mut entries = Vec::new();
        for raw in imports {
            let Ok(target) = resolve_url(url, &raw) else {
                continue;
            };
            if target == *url {
                continue;
            }
            let text = match self.css_sheets.get(&target) {
                Some(CssSheetState::Applied { text, .. }) => Some(text.clone()),
                Some(CssSheetState::Deferred { .. }) => Some(String::new()),
                _ => None,
            };
            if text.is_none() && self.css_import_fetches.insert(target.clone()) {
                self.pending_css_imports.push((url.clone(), target.clone()));
            }
            entries.push(CssImportEntry { url: target, text });
        }

        self.css_sheets.insert(
            url.clone(),
            CssSheetState::Deferred {
                source: body,
                entries,
                sink,
            },
        );
        self.settle_css_imports(resources, layout, script);
    }

    pub(super) fn on_dynamic_style_fetched(
        &mut self,
        node_id: u64,
        source: String,
        stylesheet_url: &Url,
        resources: &mut ResourcePipeline,
        layout: &mut LayoutEngine,
        script: &mut ScriptRuntime,
    ) {
        self.accept_stylesheet(
            stylesheet_url,
            source,
            Some(CssSink::Dynamic(node_id)),
            resources,
            layout,
            script,
        );
    }

    pub(super) fn on_css_import_fetched(
        &mut self,
        source: String,
        url: &Url,
        resources: &mut ResourcePipeline,
        layout: &mut LayoutEngine,
        script: &mut ScriptRuntime,
    ) {
        self.accept_stylesheet(url, source, None, resources, layout, script);
        self.settle_css_imports(resources, layout, script);
    }

    pub(super) fn on_css_import_fetch_failed(
        &mut self,
        url: &Url,
        resources: &mut ResourcePipeline,
        layout: &mut LayoutEngine,
        script: &mut ScriptRuntime,
    ) {
        self.css_import_fetches.remove(url);
        self.css_sheets.insert(
            url.clone(),
            CssSheetState::Applied {
                text: String::new(),
                sink: None,
            },
        );
        self.settle_css_imports(resources, layout, script);
    }

    pub(super) fn schedule_css_imports(&mut self, tasks: &mut Vec<WebViewTask>) {
        for (_, target) in std::mem::take(&mut self.pending_css_imports) {
            tasks.push(WebViewTask::Fetch {
                url: target.clone(),
                kind: FetchKind::CssImport { target },
            });
        }
    }

    fn settle_css_imports(
        &mut self,
        resources: &mut ResourcePipeline,
        layout: &mut LayoutEngine,
        script: &mut ScriptRuntime,
    ) {
        loop {
            let mut ready: Vec<(Url, String, Option<CssSink>)> = Vec::new();
            for (url, state) in &self.css_sheets {
                let CssSheetState::Deferred {
                    source,
                    entries,
                    sink,
                } = state
                else {
                    continue;
                };
                let mut text = String::new();
                let mut done = true;
                for entry in entries {
                    let resolved = match &entry.text {
                        Some(text) => text.clone(),
                        None => match self.css_sheets.get(&entry.url) {
                            Some(CssSheetState::Applied { text, .. }) => text.clone(),
                            _ => {
                                done = false;
                                break;
                            }
                        },
                    };
                    text.push_str(&resolved);
                }
                if done {
                    text.push_str(source);
                    ready.push((url.clone(), text, *sink));
                }
            }
            if ready.is_empty() {
                break;
            }
            for (url, text, sink) in ready {
                self.css_import_fetches.remove(&url);
                self.css_sheets.insert(
                    url.clone(),
                    CssSheetState::Applied {
                        text: text.clone(),
                        sink,
                    },
                );
                if let Some(sink) = sink {
                    self.apply_stylesheet(text, sink, resources, layout, script);
                }
            }
        }
    }

    fn apply_stylesheet(
        &mut self,
        css: String,
        sink: CssSink,
        resources: &mut ResourcePipeline,
        layout: &mut LayoutEngine,
        script: &mut ScriptRuntime,
    ) {
        match sink {
            CssSink::External => {
                self.linked_css.push(css.clone());
                match self.css_strategy {
                    CssApplicationStrategy::Batch => {
                        self.loaded_css.push(css);
                        if self.loaded_css.len() == self.pending_css_urls.len() {
                            let all_css = std::mem::take(&mut self.loaded_css);
                            self.css_results_expected = 1;
                            self.css_results_received = 0;
                            self.css_processor.process(all_css);
                            self.phase = PagePhase::CssProcessing;
                        }
                    }
                    CssApplicationStrategy::Incremental => {
                        self.css_processor.process(vec![css]);
                    }
                }
            }
            CssSink::Dynamic(node_id) => {
                self.linked_css.push(css);
                layout.dirty.mark_style();
                let ctx = LayoutContext {
                    document: self.docment_info.as_ref(),
                    images: &resources.images,
                    audio: &resources.audio,
                    scripting_mode: self.js_policy.into(),
                };
                layout.rebuild_styles_and_layout(ctx, &self.linked_css);
                layout.dirty.mark_paint();
                script.send(JsTask::DispatchElementEvent {
                    dom_id: node_id,
                    event_type: "load".to_string(),
                });
            }
        }
    }

    fn try_apply_css_results(&mut self, resources: &ResourcePipeline, layout: &mut LayoutEngine) {
        while let Some(resolved) = self.css_processor.try_receive() {
            self.css_results_received += 1;
            let ctx = LayoutContext {
                document: self.docment_info.as_ref(),
                images: &resources.images,
                audio: &resources.audio,
                scripting_mode: self.js_policy.into(),
            };
            layout.apply_resolved_styles_and_relayout(resolved, ctx);
            layout.dirty.mark_paint();
            if self.css_results_received >= self.css_results_expected {
                layout.set_fragment_ready(layout.layout_requested_version);
                self.phase = PagePhase::CssApplied;
            }
        }
    }

    fn try_apply_batch_result(&mut self, resources: &ResourcePipeline, layout: &mut LayoutEngine) {
        if let Some(resolved) = self.css_processor.try_receive() {
            self.css_results_received += 1;
            let ctx = LayoutContext {
                document: self.docment_info.as_ref(),
                images: &resources.images,
                audio: &resources.audio,
                scripting_mode: self.js_policy.into(),
            };
            layout.apply_resolved_styles_and_relayout(resolved, ctx);
            layout.dirty.mark_paint();
            layout.set_fragment_ready(layout.layout_requested_version);
            self.phase = PagePhase::CssApplied;
        }
    }

    fn queue_script_task(script: &mut ScriptRuntime, layout_pending: bool, task: JsTask) {
        script.send_script(task, layout_pending);
    }

    #[cfg(test)]
    pub(super) fn send_script(
        &mut self,
        source: &str,
        label: Option<&str>,
        script: &mut ScriptRuntime,
        layout_pending: bool,
    ) {
        Self::queue_script_task(
            script,
            layout_pending,
            JsTask::RunScript {
                source: source.to_string(),
                label: label.map(str::to_string),
            },
        );
    }

    fn dispatch_js_element_event(script: &mut ScriptRuntime, dom_id: u64, event_type: &str) {
        script.send(JsTask::DispatchElementEvent {
            dom_id,
            event_type: event_type.to_string(),
        });
    }

    pub(super) fn on_dynamic_script_fetched(
        &mut self,
        node_id: u64,
        source: String,
        url: &Url,
        script: &mut ScriptRuntime,
        layout_pending: bool,
    ) {
        Self::queue_script_task(
            script,
            layout_pending,
            JsTask::RunElementScript {
                source,
                label: Some(url.to_string()),
                node_id: Some(node_id),
            },
        );
        Self::dispatch_js_element_event(script, node_id, "load");
    }

    fn advance_classic_scripts(
        &mut self,
        layout: &LayoutEngine,
        script: &mut ScriptRuntime,
        tasks: &mut Vec<WebViewTask>,
    ) {
        if self.js_policy == JsPolicy::Disabled {
            self.phase = PagePhase::ScriptApplied;
            return;
        }

        self.schedule_non_blocking_scripts(script, tasks);

        while self.next_script_index < self.classic_scripts.len() {
            let script_desc = self.classic_scripts[self.next_script_index].clone();
            let label = script_desc.label();
            let node_id = self
                .script_node_ids
                .get(self.next_script_index)
                .copied()
                .flatten();
            match script_desc {
                ClassicScript::ImportMap(source) => {
                    self.next_script_index += 1;
                    if let Some(base) = self.base_url().cloned() {
                        Self::queue_script_task(
                            script,
                            layout.layout_pending,
                            JsTask::RegisterImportMap { source, base },
                        );
                    }
                }
                ClassicScript::Module { source, execution } => {
                    let index = self.next_script_index;
                    self.next_script_index += 1;
                    if let Some(info) = self.document() {
                        Self::queue_script_task(
                            script,
                            layout.layout_pending,
                            JsTask::LoadModule {
                                source,
                                base: info.base_url.clone(),
                                node_id,
                                deferred: (execution == ClassicScriptExecution::Defer)
                                    .then_some(index),
                            },
                        );
                    }
                }
                ClassicScript::Inline(source) => {
                    self.next_script_index += 1;
                    Self::queue_script_task(
                        script,
                        layout.layout_pending,
                        JsTask::RunElementScript {
                            source,
                            label,
                            node_id,
                        },
                    );
                }
                ClassicScript::External { url, execution } => {
                    if execution != ClassicScriptExecution::Default {
                        self.next_script_index += 1;
                        continue;
                    }
                    let index = self.next_script_index;
                    if script.begin_blocking_script_fetch(index) {
                        tasks.push(WebViewTask::Fetch {
                            url,
                            kind: FetchKind::Script { index },
                        });
                    }
                    return;
                }
            }
        }

        self.advance_deferred_scripts(script, layout.layout_pending);
    }

    fn schedule_non_blocking_scripts(
        &mut self,
        script: &mut ScriptRuntime,
        tasks: &mut Vec<WebViewTask>,
    ) {
        if self.non_blocking_scripts_scheduled {
            return;
        }
        self.non_blocking_scripts_scheduled = true;
        for (index, script_desc) in self.classic_scripts.iter().enumerate() {
            let ClassicScript::External { url, execution } = script_desc else {
                continue;
            };
            if *execution == ClassicScriptExecution::Default {
                continue;
            }
            script.track_script_fetch(index, *execution);
            tasks.push(WebViewTask::Fetch {
                url: url.clone(),
                kind: FetchKind::Script { index },
            });
        }
    }

    fn advance_deferred_scripts(&mut self, script: &mut ScriptRuntime, layout_pending: bool) {
        loop {
            let Some(index) =
                (self.next_deferred_script_index..self.classic_scripts.len()).find(|&index| {
                    matches!(
                        self.classic_scripts.get(index),
                        Some(
                            ClassicScript::Module {
                                execution: ClassicScriptExecution::Defer,
                                ..
                            } | ClassicScript::External {
                                execution: ClassicScriptExecution::Defer,
                                ..
                            }
                        )
                    )
                })
            else {
                Self::queue_script_task(script, layout_pending, JsTask::DispatchDomContentLoaded);
                self.phase = PagePhase::ScriptApplied;
                return;
            };

            let Some(task) = script.take_deferred_script_result(index) else {
                return;
            };
            self.next_deferred_script_index = index + 1;
            if let Some(task) = task {
                Self::queue_script_task(script, layout_pending, task);
            }
        }
    }

    pub(super) fn on_script_fetched(
        &mut self,
        index: usize,
        source: String,
        layout: &LayoutEngine,
        script: &mut ScriptRuntime,
    ) {
        let Some(execution) = script.script_fetch_execution(index) else {
            log::warn!("Ignoring unexpected classic script response at index {index}");
            return;
        };
        if execution == ClassicScriptExecution::Default && self.next_script_index != index {
            log::warn!("Ignoring out-of-order blocking script response at index {index}");
            return;
        }
        script.finish_script_fetch(index);
        let label = self
            .classic_scripts
            .get(index)
            .and_then(ClassicScript::label);
        let task = JsTask::RunElementScript {
            source,
            label,
            node_id: self.script_node_ids.get(index).copied().flatten(),
        };
        match execution {
            ClassicScriptExecution::Default => {
                self.next_script_index += 1;
                Self::queue_script_task(script, layout.layout_pending, task);
            }
            ClassicScriptExecution::Defer => {
                script.defer_script_result(index, Some(task));
            }
            ClassicScriptExecution::Async => {
                Self::queue_script_task(script, layout.layout_pending, task);
            }
        }
    }

    pub(super) fn on_script_fetch_failed(&mut self, index: usize, script: &mut ScriptRuntime) {
        let Some(execution) = script.script_fetch_execution(index) else {
            log::warn!("Ignoring unexpected classic script failure at index {index}");
            return;
        };
        if execution == ClassicScriptExecution::Default && self.next_script_index != index {
            log::warn!("Ignoring out-of-order blocking script failure at index {index}");
            return;
        }
        script.finish_script_fetch(index);
        match execution {
            ClassicScriptExecution::Default => self.next_script_index += 1,
            ClassicScriptExecution::Defer => {
                script.defer_script_result(index, None);
            }
            ClassicScriptExecution::Async => {}
        }
    }

    pub(super) fn teardown_script_execution(
        &mut self,
        script: &mut ScriptRuntime,
        resources: &mut ResourcePipeline,
    ) {
        script.teardown();
        resources.teardown_script_resources();
        self.classic_scripts.clear();
        self.script_node_ids.clear();
        self.next_script_index = 0;
        self.non_blocking_scripts_scheduled = false;
        self.next_deferred_script_index = 0;
        if self.phase == PagePhase::CssApplied {
            self.phase = PagePhase::ScriptApplied;
        }
    }

    pub(super) fn maybe_dispatch_window_load(
        &mut self,
        script: &mut ScriptRuntime,
        layout: &LayoutEngine,
        resources: &ResourcePipeline,
    ) {
        if !self.window_load_dispatched
            && self.phase == PagePhase::ScriptApplied
            && script.pending_tasks() == 0
            && !layout.layout_pending
            && resources.pending_image_decodes == 0
            && !resources.has_pending_subresource_work(script)
            && script.send(JsTask::DispatchWindowLoad)
        {
            self.window_load_dispatched = true;
        }
    }
}

impl std::fmt::Debug for PageLoader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PageLoader")
            .field("phase", &self.phase)
            .field("document_url", &self.document_url())
            .finish()
    }
}

/// Where a top-level stylesheet's rules finally land once its `@import`s have
/// all resolved.
#[derive(Debug, Clone, Copy)]
pub(super) enum CssSink {
    /// A ``<link rel="stylesheet">`` sheet, applied through the CSS processor.
    External,
    /// A JS-inserted `<link>`/`stylesheet`, applied by re-resolving styles and
    /// firing the element's `load` event afterwards.
    Dynamic(u64),
}

/// One `@import` statement inside a sheet, paired with the flattened text of
/// the imported sheet once all of *its* imports have resolved.
#[derive(Debug)]
pub(super) struct CssImportEntry {
    url: Url,
    text: Option<String>,
}

/// Processing state of one stylesheet unit (keyed by its URL).
///
/// A sheet whose `@import`s are still loading is `Deferred`; as its imports
/// complete they become `Applied` under their own URLs and the sheet settles
/// into a single flattened text.
#[derive(Debug)]
pub(super) enum CssSheetState {
    Deferred {
        /// This sheet's own rules with every `@import` statement removed.
        source: String,
        entries: Vec<CssImportEntry>,
        sink: Option<CssSink>,
    },
    Applied {
        /// The fully flattened rule text (its imports first, then its own).
        text: String,
        sink: Option<CssSink>,
    },
}

pub(super) fn js_snapshot_from_tree(dom: &DomTree) -> (DomSnapshot, HashMap<usize, u64>) {
    let mut dom_ids = HashMap::new();
    let mut next_id = 1u64;
    dom.traverse(|node| {
        dom_ids.insert(Rc::as_ptr(node) as usize, next_id);
        next_id += 1;
    });
    (DomSnapshot::from_mirror(&dom.root, &dom_ids), dom_ids)
}

/// Hash of the document's inline `<style>` sources. A DOM commit compares the
/// old and new hash so only a real stylesheet source change marks style dirty.
pub(super) fn inline_style_signature(dom: &DomTree) -> u64 {
    fn mix(hash: &mut u64, value: u64) {
        *hash = (*hash ^ value).wrapping_mul(0x0000_0100_0000_01b3);
    }
    let styles = dom.get_elements_by_tag_name("style");
    let mut hash = 0xcbf2_9ce4_8422_2325;
    mix(&mut hash, styles.len() as u64);
    for style in styles {
        let source = DomTree::inner_text(&style);
        mix(&mut hash, source.len() as u64);
        for byte in source.bytes() {
            mix(&mut hash, u64::from(byte));
        }
        let shadow_root =
            crate::engine::html::parser::shadow_root_owner_id(&style).unwrap_or(u64::MAX);
        mix(&mut hash, shadow_root);
    }
    hash
}

/// Grafts each committed iframe's content document into its host `<iframe>`
/// node so the normal layout/paint pipeline renders the content nested inside
/// the host box. The JS domain keeps iframe documents in a separate tree, so we
/// splice their `<html>` subtree under the matching host node here.
pub(super) fn graft_iframe_documents(
    dom: &Rc<DomTree>,
    js_dom_ids: &HashMap<usize, u64>,
    iframes: &HashMap<u64, DomSnapshot>,
) {
    if iframes.is_empty() {
        return;
    }
    // Build a reverse map: js_dom_id -> live node, so host lookups are O(1)
    // per iframe instead of O(n) DOM traversals.
    let mut node_by_dom_id: HashMap<u64, NodeRef<HtmlNodeType>> = HashMap::new();
    dom.traverse(|node| {
        if let Some(&dom_id) = js_dom_ids.get(&(Rc::as_ptr(node) as usize)) {
            node_by_dom_id.insert(dom_id, Rc::clone(node));
        }
    });
    for (iframe_dom_id, content) in iframes {
        let (content_tree, _ids) = content.into_tree();
        let Some(html) = content_tree.query_selector("html") else {
            continue;
        };
        let Some(host) = node_by_dom_id.get(iframe_dom_id) else {
            continue;
        };
        if host.borrow().value.tag_name() != Some("iframe") {
            continue;
        }
        TreeNode::add_child(host, html);
    }
}

/// ParsedDocument holds the result of parsing an HTML document.
/// It includes the document URL, base URL, DOM tree, title, style links, and inline styles.
///
/// - document_url: The URL of the document.
/// - base_url: The base URL for resolving relative URLs.
/// - dom: The DOM tree of the document.
/// - title: The title of the document.
/// - style_links: A list of URLs for linked stylesheets.
/// - inline_styles: A list of inline CSS styles.
/// - scripts: A list of inline script sources.
pub(super) struct ParsedDocument {
    pub(super) document_url: Url,
    pub(super) base_url: Url,
    pub(super) dom: Rc<DomTree>,
    pub(super) title: String,
    pub(super) style_links: Vec<Url>,
    pub(super) inline_styles: Vec<String>,
    pub(super) image_sources: Vec<(String, Url)>,
    pub(super) audio_sources: Vec<(String, Url)>,
    pub(super) scripts: Vec<ClassicScript>,
    pub(super) script_elements: Vec<usize>,
}

/// Splits a stylesheet into the raw URLs of its top-level `@import` statements
/// and the remaining rule text with those statements removed.
///
/// Only real top-level at-rules count: `@import` inside a rule block, comment
/// or string is left untouched. The import statement itself (up to and
/// including its terminating `;`) is stripped from the returned body so the
/// flattening never re-processes it.
pub(super) fn split_css_imports(css: &str) -> (Vec<String>, String) {
    let bytes = css.as_bytes();
    let mut imports = Vec::new();
    let mut removed: Vec<(usize, usize)> = Vec::new();
    let mut i = 0usize;
    let mut depth: i32 = 0;
    let mut quote: Option<u8> = None;
    let mut in_comment = false;
    let mut escaped = false;

    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if in_comment {
            if b == b'*' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                in_comment = false;
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        match b {
            b'"' | b'\'' => {
                quote = Some(b);
                i += 1;
            }
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'*' => {
                in_comment = true;
                i += 2;
            }
            b'{' => {
                depth += 1;
                i += 1;
            }
            b'}' => {
                depth = (depth - 1).max(0);
                i += 1;
            }
            b'@' if depth == 0 => {
                let tail = &bytes[i..];
                if tail.starts_with(b"@import")
                    && (tail.len() == 7
                        || !tail[7].is_ascii_alphanumeric() && tail[7] != b'_' && tail[7] != b'-')
                {
                    let (start, end) = import_statement_bounds(bytes, i);
                    if let Some(raw) = css_import_url(&css[start..end]) {
                        imports.push(raw);
                        removed.push((start, end));
                    }
                    i = end;
                    continue;
                }
                i += 1;
            }
            _ => i += 1,
        }
    }

    let mut body = String::with_capacity(css.len());
    let mut prev = 0;
    for (start, end) in removed {
        body.push_str(&css[prev..start]);
        prev = end;
    }
    body.push_str(&css[prev..]);
    (imports, body)
}

/// Returns `(start, end)` byte bounds of the `@import` statement beginning at
/// `at`, including its terminating `;`.
pub(super) fn import_statement_bounds(bytes: &[u8], at: usize) -> (usize, usize) {
    let mut j = at;
    let mut quote: Option<u8> = None;
    let mut escaped = false;
    let mut parens: i32 = 0;
    while j < bytes.len() {
        let c = bytes[j];
        if let Some(q) = quote {
            if escaped {
                escaped = false;
            } else if c == b'\\' {
                escaped = true;
            } else if c == q {
                quote = None;
            }
            j += 1;
            continue;
        }
        match c {
            b'"' | b'\'' => {
                quote = Some(c);
                j += 1;
            }
            b'(' => {
                parens += 1;
                j += 1;
            }
            b')' => {
                parens = (parens - 1).max(0);
                j += 1;
            }
            b';' if parens <= 0 => return (at, j + 1),
            _ => j += 1,
        }
    }
    (at, bytes.len())
}

/// Extracts the URL from an `@import` statement: either a string literal or a
/// `url(...)` function, each optionally followed by a media query list.
pub(super) fn css_import_url(stmt: &str) -> Option<String> {
    let rest = stmt.trim_start();
    let rest = rest.strip_prefix("@import")?;
    let rest = rest.trim_start();
    let bytes = rest.as_bytes();
    match bytes.first()? {
        b'"' | b'\'' => {
            let quote = bytes[0];
            let mut out = String::new();
            let mut i = 1;
            let mut escaped = false;
            while i < bytes.len() {
                let c = bytes[i];
                if escaped {
                    out.push(c as char);
                    escaped = false;
                } else if c == b'\\' {
                    escaped = true;
                } else if c == quote {
                    return Some(out);
                } else {
                    out.push(c as char);
                }
                i += 1;
            }
            None
        }
        _ => {
            let paren = rest.find('(')?;
            let func = rest[..paren].trim_end();
            if !func.eq_ignore_ascii_case("url") {
                return None;
            }
            let inner_start = paren + 1;
            let mut i = inner_start;
            let mut quote: Option<u8> = None;
            let mut escaped = false;
            while i < bytes.len() {
                let c = bytes[i];
                if let Some(q) = quote {
                    if escaped {
                        escaped = false;
                    } else if c == b'\\' {
                        escaped = true;
                    } else if c == q {
                        quote = None;
                    }
                } else {
                    match c {
                        b'"' | b'\'' => quote = Some(c),
                        b')' => {
                            let inner = rest[inner_start..i]
                                .trim()
                                .trim_matches(['"', '\''])
                                .to_string();
                            return Some(inner);
                        }
                        _ => {}
                    }
                }
                i += 1;
            }
            None
        }
    }
}

pub(super) fn parse_html(
    html: &str,
    document_url: Url,
    scripting_mode: ScriptingMode,
) -> ParsedDocument {
    // --- DOM パース ---
    let mut parser = HtmlParser::new(html).with_scripting_mode(scripting_mode);
    let dom = Rc::new(parser.parse());

    // --- base_url ---
    let base_url = dom
        .find_all(|n| n.tag_name() == Some("base"))
        .iter()
        .filter_map(|node_ref| {
            let html_node = &node_ref.borrow().value;
            let href = html_node.get_attr("href")?;
            document_url.join(href).ok()
        })
        .next()
        .unwrap_or_else(|| document_url.clone());

    // --- title 抽出 ---
    let title = dom
        .collect_text_by_tag("title")
        .first()
        .cloned()
        .unwrap_or("".into());

    // --- Style links ---
    // <link rel="stylesheet" href="...">
    let link_nodes = dom.find_all(|n| n.tag_name() == Some("link"));
    let mut style_links = Vec::new();

    for node in link_nodes {
        let (rel, href) = {
            let node_ref = node.borrow();
            let html_node = &node_ref.value;

            let rel = html_node.get_attr("rel").map(|s| s.to_string());
            let href = html_node.get_attr("href").map(|s| s.to_string());
            (rel, href)
        };

        if let (Some(rel), Some(href)) = (rel, href)
            && rel
                .split_ascii_whitespace()
                .any(|token| token.eq_ignore_ascii_case("stylesheet"))
        {
            let css_url = match resolve_url(&base_url, &href) {
                Ok(url) => url,
                Err(_) => continue,
            };
            style_links.push(css_url);
        }
    }

    // --- Inline styles ---
    let inline_styles = dom.collect_text_by_tag("style");

    // --- Scripts ---
    let (scripts, script_elements) = dom
        .collect_script_descriptors()
        .into_iter()
        .filter_map(|item| {
            let execution = item.script.execution;
            let script = match (item.kind, item.script.source) {
                (ScriptKind::Module, source) => ClassicScript::Module { source, execution },
                (ScriptKind::ImportMap, ClassicScriptSource::Inline(source)) => {
                    ClassicScript::ImportMap(source)
                }
                (ScriptKind::ImportMap, _) => return None,
                (ScriptKind::Classic, ClassicScriptSource::Inline(source)) => {
                    ClassicScript::Inline(source)
                }
                (ScriptKind::Classic, ClassicScriptSource::External(source)) => {
                    ClassicScript::External {
                        url: resolve_url(&base_url, &source).ok()?,
                        execution,
                    }
                }
            };
            Some((script, Rc::as_ptr(&item.element) as usize))
        })
        .unzip();

    let image_sources = dom
        .get_elements_by_tag_name("img")
        .into_iter()
        .filter_map(|node| {
            let source = node.borrow().value.get_attr("src")?.to_string();
            let url = resolve_url(&base_url, &source).ok()?;
            Some((source, url))
        })
        .collect();

    let audio_sources = dom
        .get_elements_by_tag_name("audio")
        .into_iter()
        .filter_map(|node| {
            let source = {
                let audio = node.borrow();
                audio.value.get_attr("src").map(str::to_string).or_else(|| {
                    audio.children().iter().find_map(|child| {
                        let child = child.borrow();
                        (child.value.tag_name() == Some("source"))
                            .then(|| child.value.get_attr("src").map(str::to_string))
                            .flatten()
                    })
                })
            }?;
            let url = resolve_url(&base_url, &source).ok()?;
            Some((source, url))
        })
        .collect();

    ParsedDocument {
        document_url,
        base_url,
        dom,
        title,
        style_links,
        inline_styles,
        image_sources,
        audio_sources,
        scripts,
        script_elements,
    }
}
