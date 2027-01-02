//! Resource pipeline: images, audio, scripts, styles, modules, iframes and
//! network fetch queues owned by the web view.

use super::*;
use crate::engine::background_worker::BackgroundWorker;
use crate::engine::url::resolve_url;

struct CssImageJob {
    generation: u64,
    css: String,
    base_url: Url,
}

struct CssImageJobResult {
    generation: u64,
    images: Vec<(String, Url)>,
}

fn spawn_css_image_worker() -> BackgroundWorker<CssImageJob, CssImageJobResult> {
    BackgroundWorker::new(1, |job: CssImageJob| {
        let stylesheet = CssParser::new(&job.css).parse_lossy();
        let images = collect_css_image_sources(&stylesheet)
            .into_iter()
            .filter_map(|source| {
                resolve_url(&job.base_url, &source)
                    .ok()
                    .map(|url| (source, url))
            })
            .collect();
        CssImageJobResult {
            generation: job.generation,
            images,
        }
    })
}

pub(super) struct ResourcePipeline {
    pub(super) pending_images: Vec<(String, Url)>,
    pub(super) pending_audio: Vec<(String, Url)>,
    pub(super) images: HashMap<String, Image>,
    pub(super) image_decoder: ImageDecoder,
    pub(super) pending_image_decodes: usize,
    pub(super) decoded_image_events: Vec<String>,
    pub(super) audio: HashMap<String, Arc<[u8]>>,
    requested_images: HashSet<Url>,
    /// Source text -> resolved URL and the reverse, so one fetch serves every
    /// `src` spelling that resolves to the same URL.
    image_source_urls: HashMap<String, Url>,
    image_url_sources: HashMap<Url, Vec<String>>,
    css_image_worker: Option<BackgroundWorker<CssImageJob, CssImageJobResult>>,
    css_image_generation: u64,

    pub(super) pending_js_fetches: Vec<JsFetchRequest>,
    pub(super) pending_module_fetches: Vec<JsModuleFetchRequest>,
    pub(super) pending_module_fetch_urls: HashMap<u64, Url>,
    pub(super) pending_devtools_requests: Vec<JsDevToolsRequest>,
    pub(super) pending_dynamic_scripts: Vec<JsDynamicScriptRequest>,
    pub(super) pending_dynamic_styles: Vec<JsDynamicStyleRequest>,
    pub(super) pending_dynamic_images: Vec<JsDynamicImageRequest>,
    pub(super) pending_navigations: Vec<crate::engine::js::JsNavigation>,
    pub(super) pending_iframe_fetches: Vec<JsIframeFetchRequest>,
}

impl ResourcePipeline {
    pub(super) fn new() -> Self {
        Self {
            pending_images: Vec::new(),
            pending_audio: Vec::new(),
            images: HashMap::new(),
            image_decoder: ImageDecoder::new(),
            pending_image_decodes: 0,
            decoded_image_events: Vec::new(),
            audio: HashMap::new(),
            requested_images: HashSet::new(),
            image_source_urls: HashMap::new(),
            image_url_sources: HashMap::new(),
            css_image_worker: None,
            css_image_generation: 0,
            pending_js_fetches: Vec::new(),
            pending_module_fetches: Vec::new(),
            pending_module_fetch_urls: HashMap::new(),
            pending_devtools_requests: Vec::new(),
            pending_dynamic_scripts: Vec::new(),
            pending_dynamic_styles: Vec::new(),
            pending_dynamic_images: Vec::new(),
            pending_navigations: Vec::new(),
            pending_iframe_fetches: Vec::new(),
        }
    }

    pub(super) fn reset_for_navigation(&mut self) {
        self.pending_images.clear();
        self.pending_audio.clear();
        self.pending_navigations.clear();
        self.images.clear();
        self.decoded_image_events.clear();
        self.audio.clear();
        self.requested_images.clear();
        self.image_source_urls.clear();
        self.image_url_sources.clear();
        self.css_image_generation += 1;
        self.pending_js_fetches.clear();
        self.pending_devtools_requests.clear();
        self.pending_dynamic_scripts.clear();
        self.pending_dynamic_styles.clear();
        self.pending_dynamic_images.clear();
        self.pending_iframe_fetches.clear();
        self.pending_module_fetches.clear();
        self.pending_module_fetch_urls.clear();
    }

    /// Clears per-document JS resource queues when fresh HTML is loaded.
    pub(super) fn reset_document_state(&mut self) {
        self.requested_images.clear();
        self.image_source_urls.clear();
        self.image_url_sources.clear();
        self.css_image_generation += 1;
        self.pending_module_fetches.clear();
        self.pending_module_fetch_urls.clear();
        self.pending_js_fetches.clear();
        self.pending_devtools_requests.clear();
        self.pending_dynamic_scripts.clear();
        self.pending_dynamic_styles.clear();
        self.pending_dynamic_images.clear();
        self.pending_iframe_fetches.clear();
    }

    pub(super) fn teardown_script_resources(&mut self) {
        self.pending_js_fetches.clear();
        self.pending_devtools_requests.clear();
        self.pending_dynamic_scripts.clear();
        self.pending_dynamic_styles.clear();
        self.pending_dynamic_images.clear();
        self.pending_iframe_fetches.clear();
        self.pending_module_fetches.clear();
        self.pending_module_fetch_urls.clear();
    }

    pub(super) fn set_parsed_sources(
        &mut self,
        images: Vec<(String, Url)>,
        audio: Vec<(String, Url)>,
    ) {
        self.pending_images.clear();
        for (source, url) in images {
            self.register_image_source(source.clone(), url.clone());
            if self.requested_images.insert(url.clone()) {
                self.pending_images.push((source, url));
            }
        }
        self.pending_audio = audio;
    }

    /// Queues CSS image extraction on a background worker. Results arrive on a
    /// later call to [`Self::poll_css_images`], so the main thread never parses
    /// stylesheets just to discover their background images.
    pub(super) fn queue_css_images(&mut self, css: &str, base_url: &Url) {
        let job = CssImageJob {
            generation: self.css_image_generation,
            css: css.to_string(),
            base_url: base_url.clone(),
        };
        self.css_image_worker
            .get_or_insert_with(spawn_css_image_worker)
            .send(job);
    }

    /// Drains completed CSS image extraction jobs and queues any newly found
    /// images for fetching.
    pub(super) fn poll_css_images(&mut self) {
        let mut results = Vec::new();
        if let Some(worker) = &self.css_image_worker {
            while let Some(result) = worker.try_receive() {
                results.push(result);
            }
        }
        for result in results {
            if result.generation != self.css_image_generation {
                continue;
            }
            for (source, url) in result.images {
                self.push_pending_image(source, url);
            }
        }
    }

    fn register_image_source(&mut self, source: String, url: Url) {
        self.image_source_urls.insert(source.clone(), url.clone());
        let sources = self.image_url_sources.entry(url).or_default();
        if !sources.contains(&source) {
            sources.push(source);
        }
    }

    fn push_pending_image(&mut self, source: String, url: Url) {
        self.register_image_source(source.clone(), url.clone());
        if self.images.contains_key(&source)
            || self
                .pending_images
                .iter()
                .any(|(_, pending)| pending == &url)
            || !self.requested_images.insert(url.clone())
        {
            return;
        }
        self.pending_images.push((source, url));
    }

    pub(super) fn emit_initial_resources(
        &mut self,
        on_fetch: Option<&dyn Fn(&Url, FetchKind)>,
        tasks: &mut Vec<WebViewTask>,
    ) {
        for (source, url) in std::mem::take(&mut self.pending_images) {
            log::info!("Image fetch requested in WebView: url={}", url);
            if let Some(cb) = on_fetch {
                cb(
                    &url,
                    FetchKind::Image {
                        source: source.clone(),
                    },
                );
            }
            tasks.push(WebViewTask::Fetch {
                url,
                kind: FetchKind::Image { source },
            });
        }
        for (source, url) in std::mem::take(&mut self.pending_audio) {
            log::info!("Audio fetch requested in WebView: url={}", url);
            if let Some(cb) = on_fetch {
                cb(
                    &url,
                    FetchKind::Audio {
                        source: source.clone(),
                    },
                );
            }
            tasks.push(WebViewTask::Fetch {
                url,
                kind: FetchKind::Audio { source },
            });
        }
    }

    pub(super) fn schedule_pending_images(&mut self, tasks: &mut Vec<WebViewTask>) {
        for (source, url) in std::mem::take(&mut self.pending_images) {
            tasks.push(WebViewTask::Fetch {
                url,
                kind: FetchKind::Image { source },
            });
        }
    }

    pub(super) fn on_image_fetched(&mut self, source: String, bytes: &[u8]) -> anyhow::Result<()> {
        self.pending_image_decodes += 1;
        self.image_decoder.decode(source, bytes.to_vec());
        Ok(())
    }

    pub(super) fn on_audio_fetched(&mut self, source: String, bytes: &[u8]) -> bool {
        self.audio.insert(source, Arc::from(bytes));
        true
    }

    /// Polls the image decoder. Returns whether any decoded image needs a
    /// layout refresh.
    pub(super) fn try_apply_decoded_images(&mut self, script: &mut ScriptRuntime) -> bool {
        let mut needs_layout = false;
        while let Some((source, result)) = self.image_decoder.try_receive() {
            self.pending_image_decodes -= 1;
            match result {
                Ok(image) => {
                    let sources = self
                        .image_source_urls
                        .get(&source)
                        .and_then(|url| self.image_url_sources.get(url))
                        .cloned()
                        .unwrap_or_else(|| vec![source.clone()]);
                    for alias in sources {
                        self.images.insert(alias.clone(), image.clone());
                        self.decoded_image_events.push(alias);
                    }
                    needs_layout = true;
                }
                Err(error) => {
                    log::warn!("Image decode failed: {error:#}");
                    script.send(JsTask::FinishImage {
                        source,
                        success: false,
                    });
                }
            }
        }
        needs_layout
    }

    pub(super) fn finish_decoded_images(&mut self, script: &mut ScriptRuntime) {
        for source in std::mem::take(&mut self.decoded_image_events) {
            script.send(JsTask::FinishImage {
                source,
                success: true,
            });
        }
    }

    pub(super) fn collect_module_fetch_requests(&mut self, script: &mut ScriptRuntime) {
        self.pending_module_fetches
            .extend(script.take_module_requests());
    }

    /// Emits fetch/navigation tasks for all queued script-driven resources.
    pub(super) fn schedule_tasks(
        &mut self,
        base_url: Option<&Url>,
        layout_pending: bool,
        script: &mut ScriptRuntime,
        on_fetch: Option<&dyn Fn(&Url, FetchKind)>,
        on_navigation: Option<&dyn Fn(&Url)>,
        tasks: &mut Vec<WebViewTask>,
    ) {
        self.schedule_module_fetches(base_url, script, on_fetch, tasks);
        self.schedule_js_fetches(base_url, script, on_fetch, tasks);
        self.schedule_iframe_fetches(script, on_fetch, tasks);
        self.schedule_navigations(base_url, on_navigation, tasks);
        self.schedule_dynamic_scripts(base_url, layout_pending, script, on_fetch, tasks);
        for request in std::mem::take(&mut self.pending_devtools_requests) {
            tasks.push(WebViewTask::DevToolsRequest {
                id: request.id,
                method: request.method,
                params: request.params,
            });
        }
        self.schedule_dynamic_styles(base_url, script, on_fetch, tasks);
        self.schedule_dynamic_images(base_url, script, on_fetch, tasks);
    }

    fn schedule_module_fetches(
        &mut self,
        base_url: Option<&Url>,
        script: &mut ScriptRuntime,
        on_fetch: Option<&dyn Fn(&Url, FetchKind)>,
        tasks: &mut Vec<WebViewTask>,
    ) {
        let requests = std::mem::take(&mut self.pending_module_fetches);
        for request in requests {
            match resolve_with_base(base_url, &request.url) {
                Ok(url) => {
                    self.pending_module_fetch_urls
                        .insert(request.id, url.clone());
                    if let Some(cb) = on_fetch {
                        cb(
                            &url,
                            FetchKind::JsModule {
                                request_id: request.id,
                            },
                        );
                    }
                    tasks.push(WebViewTask::Fetch {
                        url,
                        kind: FetchKind::JsModule {
                            request_id: request.id,
                        },
                    });
                }
                Err(error) => script.provide_module_source(
                    request.id,
                    Err(format!("Failed to parse module URL: {error}")),
                ),
            }
        }
    }

    fn schedule_js_fetches(
        &mut self,
        base_url: Option<&Url>,
        script: &mut ScriptRuntime,
        on_fetch: Option<&dyn Fn(&Url, FetchKind)>,
        tasks: &mut Vec<WebViewTask>,
    ) {
        let requests = std::mem::take(&mut self.pending_js_fetches);
        for request in requests {
            match resolve_with_base(base_url, &request.url) {
                Ok(url) => {
                    if let Some(cb) = on_fetch {
                        cb(
                            &url,
                            FetchKind::JavaScript {
                                request_id: request.id,
                                use_cookies: request.use_cookies,
                                method: request.method.clone(),
                                headers: request.headers.clone(),
                                body: request.body.clone(),
                            },
                        );
                    }
                    tasks.push(WebViewTask::Fetch {
                        url,
                        kind: FetchKind::JavaScript {
                            request_id: request.id,
                            use_cookies: request.use_cookies,
                            method: request.method,
                            headers: request.headers,
                            body: request.body,
                        },
                    });
                }
                Err(error) => {
                    script.send(JsTask::RejectFetch {
                        id: request.id,
                        reason: format!("Failed to parse fetch URL: {error}"),
                    });
                }
            }
        }
    }

    fn schedule_iframe_fetches(
        &mut self,
        script: &mut ScriptRuntime,
        on_fetch: Option<&dyn Fn(&Url, FetchKind)>,
        tasks: &mut Vec<WebViewTask>,
    ) {
        let requests = std::mem::take(&mut self.pending_iframe_fetches);
        for request in requests {
            match Url::parse(&request.url) {
                Ok(url) => {
                    log::info!("Iframe fetch requested in WebView: url={}", url);
                    if let Some(cb) = on_fetch {
                        cb(
                            &url,
                            FetchKind::Iframe {
                                dom_id: request.dom_id,
                            },
                        );
                    }
                    tasks.push(WebViewTask::Fetch {
                        url,
                        kind: FetchKind::Iframe {
                            dom_id: request.dom_id,
                        },
                    });
                }
                Err(error) => {
                    log::warn!("Failed to parse iframe URL: {error}");
                    script.send(JsTask::RejectIframe {
                        dom_id: request.dom_id,
                    });
                }
            }
        }
    }

    fn schedule_navigations(
        &mut self,
        base_url: Option<&Url>,
        on_navigation: Option<&dyn Fn(&Url)>,
        tasks: &mut Vec<WebViewTask>,
    ) {
        let requests = std::mem::take(&mut self.pending_navigations);
        for crate::engine::js::JsNavigation {
            url: url_text,
            post_body,
        } in requests
        {
            match resolve_with_base(base_url, &url_text) {
                Ok(url) => {
                    log::info!("Script navigation requested: {url}");
                    if let Some(cb) = on_navigation {
                        cb(&url);
                    }
                    tasks.push(WebViewTask::Navigate { url, post_body });
                }
                Err(error) => {
                    log::warn!("Dropping script navigation to {url_text}: {error}");
                }
            }
        }
    }

    fn schedule_dynamic_scripts(
        &mut self,
        base_url: Option<&Url>,
        layout_pending: bool,
        script: &mut ScriptRuntime,
        on_fetch: Option<&dyn Fn(&Url, FetchKind)>,
        tasks: &mut Vec<WebViewTask>,
    ) {
        let requests = std::mem::take(&mut self.pending_dynamic_scripts);
        for request in requests {
            if request.kind == ScriptKind::ImportMap {
                if let JsDynamicScriptSource::Inline(source) = request.source
                    && let Some(base) = base_url.cloned()
                {
                    script.send_script(JsTask::RegisterImportMap { source, base }, layout_pending);
                }
                continue;
            }
            if request.kind == ScriptKind::Module {
                if let Some(base) = base_url.cloned() {
                    script.send_script(
                        JsTask::LoadModule {
                            source: request.source,
                            base,
                            node_id: Some(request.node_id),
                            deferred: None,
                        },
                        layout_pending,
                    );
                }
                continue;
            }
            match request.source {
                JsDynamicScriptSource::Inline(source) => {
                    let label = format!("dynamic inline script #{}", request.node_id);
                    script.send_script(
                        JsTask::RunElementScript {
                            source,
                            label: Some(label),
                            node_id: Some(request.node_id),
                        },
                        layout_pending,
                    );
                    script.send_script(
                        JsTask::DispatchElementEvent {
                            dom_id: request.node_id,
                            event_type: "load".to_string(),
                        },
                        layout_pending,
                    );
                }
                JsDynamicScriptSource::External(source) => {
                    match resolve_with_base(base_url, &source) {
                        Ok(url) => {
                            if let Some(cb) = on_fetch {
                                cb(
                                    &url,
                                    FetchKind::DynamicScript {
                                        node_id: request.node_id,
                                    },
                                );
                            }
                            tasks.push(WebViewTask::Fetch {
                                url,
                                kind: FetchKind::DynamicScript {
                                    node_id: request.node_id,
                                },
                            });
                        }
                        Err(error) => {
                            log::warn!("Failed to resolve dynamic script URL: {error}");
                            script.send_script(
                                JsTask::DispatchElementEvent {
                                    dom_id: request.node_id,
                                    event_type: "error".to_string(),
                                },
                                layout_pending,
                            );
                        }
                    }
                }
            }
        }
    }

    fn schedule_dynamic_styles(
        &mut self,
        base_url: Option<&Url>,
        script: &mut ScriptRuntime,
        on_fetch: Option<&dyn Fn(&Url, FetchKind)>,
        tasks: &mut Vec<WebViewTask>,
    ) {
        let requests = std::mem::take(&mut self.pending_dynamic_styles);
        for request in requests {
            match resolve_with_base(base_url, &request.url) {
                Ok(url) => {
                    if let Some(cb) = on_fetch {
                        cb(
                            &url,
                            FetchKind::DynamicCss {
                                node_id: request.node_id,
                            },
                        );
                    }
                    tasks.push(WebViewTask::Fetch {
                        url,
                        kind: FetchKind::DynamicCss {
                            node_id: request.node_id,
                        },
                    });
                }
                Err(error) => {
                    log::warn!("Failed to resolve dynamic stylesheet URL: {error}");
                    script.send(JsTask::DispatchElementEvent {
                        dom_id: request.node_id,
                        event_type: "error".to_string(),
                    });
                }
            }
        }
    }

    fn schedule_dynamic_images(
        &mut self,
        base_url: Option<&Url>,
        script: &mut ScriptRuntime,
        on_fetch: Option<&dyn Fn(&Url, FetchKind)>,
        tasks: &mut Vec<WebViewTask>,
    ) {
        let requests = std::mem::take(&mut self.pending_dynamic_images);
        for request in requests {
            match resolve_with_base(base_url, &request.source) {
                Ok(url) => {
                    if let Some(cb) = on_fetch {
                        cb(
                            &url,
                            FetchKind::Image {
                                source: request.source.clone(),
                            },
                        );
                    }
                    tasks.push(WebViewTask::Fetch {
                        url,
                        kind: FetchKind::Image {
                            source: request.source,
                        },
                    });
                }
                Err(error) => {
                    log::warn!("Failed to resolve dynamic image URL: {error}");
                    script.send(JsTask::FinishImage {
                        source: request.source,
                        success: false,
                    });
                }
            }
        }
    }

    pub(super) fn has_pending_subresource_work(&self, script: &ScriptRuntime) -> bool {
        script.has_pending_script_loads()
            || !self.pending_module_fetches.is_empty()
            || !self.pending_module_fetch_urls.is_empty()
            || !self.pending_js_fetches.is_empty()
            || !self.pending_iframe_fetches.is_empty()
            || !self.pending_dynamic_scripts.is_empty()
            || !self.pending_dynamic_styles.is_empty()
            || !self.pending_dynamic_images.is_empty()
    }
}

fn resolve_with_base(base_url: Option<&Url>, url: &str) -> Result<Url, url::ParseError> {
    let base = base_url.ok_or(url::ParseError::RelativeUrlWithoutBase)?;
    resolve_url(base, url)
}

pub(super) fn collect_css_image_sources(stylesheet: &CssNode) -> Vec<String> {
    fn collect_value(value: &CssValue, sources: &mut Vec<String>) {
        match value {
            CssValue::Function(name, arguments) if name.eq_ignore_ascii_case("url") => {
                if let Some(source) = arguments.iter().find_map(|argument| match argument {
                    CssValue::String(source) => Some(source.clone()),
                    CssValue::Keyword(source) => Some(source.to_string()),
                    _ => None,
                }) && !source.is_empty()
                    && !sources.contains(&source)
                {
                    sources.push(source);
                }
            }
            CssValue::Function(_, arguments) => {
                for argument in arguments.iter() {
                    collect_value(argument, sources);
                }
            }
            CssValue::List(arguments) => {
                for argument in arguments.iter() {
                    collect_value(argument, sources);
                }
            }
            _ => {}
        }
    }

    fn visit(node: &CssNode, sources: &mut Vec<String>) {
        if let CssNodeType::Declaration { name, value } = node.node()
            && matches!(
                name.to_ascii_lowercase().as_str(),
                "background" | "background-image"
            )
        {
            for item in value.iter() {
                collect_value(item, sources);
            }
        }
        for child in node.children() {
            visit(child, sources);
        }
    }

    let mut sources = Vec::new();
    visit(stylesheet, &mut sources);
    sources
}
