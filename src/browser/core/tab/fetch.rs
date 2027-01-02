//! Fetch result delivery and CORS policy for a tab.

use super::*;

impl Tab {
    /// Whether a `fetch()`/`XMLHttpRequest` response may be read by the given
    /// frame.
    ///
    /// Read authority is decided by exactly two things: whether the frame is
    /// privileged (chrome, which bypasses CORS entirely) and, otherwise, CORS
    /// (same-origin or `Access-Control-Allow-Origin`). The scheme capabilities
    /// in `permissions` are deliberately ignored here: reaching a URL and being
    /// allowed to read its response are separate questions, so a response header
    /// can never substitute for a missing scheme capability, nor a scheme
    /// capability for CORS.
    pub(super) fn may_read_fetch_response(
        &self,
        initiator: &Origin,
        permissions: Permissions,
        url: &Url,
        headers: &[(String, String)],
    ) -> bool {
        if permissions.is_chrome() {
            return true;
        }
        match url.scheme() {
            "http" | "https" => {
                let response_origin = Origin::from_url_string(url.as_str());
                initiator.same_origin(&response_origin) || headers_allow_cors(headers, initiator)
            }
            "data" => true,
            "blob" => crate::engine::js::web_apis::blob_url::blob_url_allows_origin(
                url.as_str(),
                initiator,
            ),
            _ => false,
        }
    }

    /// Tab 内の状態を 1 ステップ進める
    ///
    /// - WebView.tick() を呼び出す
    /// - 発生した Task を BrowserApp に返す
    pub(crate) fn set_animation_visible(&mut self, visible: bool) {
        if let Some(wv) = self.webview.as_mut() {
            wv.set_animation_visible(visible);
        }
    }

    pub fn tick(&mut self) -> Vec<TabTask> {
        let mut tasks = Vec::new();
        let page_origin = self.root_origin();
        let page_permissions = self.root_permissions();
        let Some(wv) = self.webview.as_mut() else {
            return tasks;
        };

        // Handle navigations after the loop: they replace the webview, which
        // would invalidate the `wv` borrow mid-iteration.
        let mut navigation = None;
        for task in wv.tick() {
            match task {
                WebViewTask::Fetch { url, kind } => {
                    log::info!("Fetch requested in Tab: url={}", url);
                    tasks.push(TabTask::Fetch {
                        url,
                        kind,
                        origin: page_origin.clone(),
                        permissions: page_permissions,
                        generation: self.document_generation,
                    });
                }
                WebViewTask::Navigate { url, post_body } => {
                    // Script-initiated navigation (form submit): replace the
                    // document URL and restart the load cycle.
                    log::info!("Navigating (script): {url}");
                    navigation = Some((url, post_body));
                }
                WebViewTask::AskTabHtml => {
                    let (origin, permissions, body) = self
                        .pending_navigation
                        .take()
                        .unwrap_or_else(|| (page_origin.clone(), page_permissions, None));
                    tasks.push(TabTask::Fetch {
                        url: self.document_url.as_ref().unwrap().clone(),
                        kind: body.map_or(FetchKind::Html, |body| FetchKind::FormPost { body }),
                        origin,
                        permissions,
                        generation: self.document_generation,
                    });
                }
                WebViewTask::DevToolsRequest { id, method, params } => {
                    tasks.push(TabTask::DevToolsRequest { id, method, params });
                }
            }
        }

        if wv.needs_redraw() {
            tasks.push(TabTask::NeedsRedraw);
        }

        // Apply the navigation last: it drops `wv`, so this must be after all
        // other uses of the borrow above.
        if let Some((url, body)) = navigation {
            self.navigate(url);
            self.pending_navigation = Some((page_origin, page_permissions, body));
            return tasks;
        }

        tasks
    }

    /// Delivers the result of a resource fetch to this tab.
    ///
    /// This is shared by regular browser tabs and the DevTools tab embedded in
    /// the browser chrome so both follow the same loading and error handling
    /// path.
    ///
    /// `generation` identifies the document that issued the fetch. Results from
    /// a previous navigation (generation mismatch) are dropped so stale
    /// resources cannot mutate the current document state.
    pub(crate) fn deliver_fetch(
        &mut self,
        kind: FetchKind,
        url: Url,
        origin: Origin,
        permissions: Permissions,
        response: Result<BrowserResponse, BrowserNetworkError>,
        generation: u64,
    ) {
        if generation != self.document_generation {
            log::info!(
                "Dropping stale fetch delivery for generation={} (current={}) url={}",
                generation,
                self.document_generation,
                url
            );
            return;
        }
        match response {
            Ok(resp) => match kind {
                FetchKind::Html | FetchKind::FormPost { .. } => {
                    // Resolve scripts, links, and the new document's origin
                    // against the response URL after HTTP redirects.
                    if matches!(url.scheme(), "http" | "https")
                        && let Ok(mut final_url) = Url::parse(&resp.url)
                        && matches!(final_url.scheme(), "http" | "https")
                    {
                        if final_url.fragment().is_none() {
                            final_url.set_fragment(url.fragment());
                        }
                        self.document_url = Some(final_url);
                    }
                    let html = String::from_utf8_lossy(&resp.body).to_string();
                    self.on_fetch_succeeded_html(html);
                }
                FetchKind::JavaScript { request_id, .. } => {
                    let response_url = Url::parse(&resp.url);
                    if response_url.as_ref().is_ok_and(|response_url| {
                        self.may_read_fetch_response(
                            &origin,
                            permissions,
                            response_url,
                            &resp.headers,
                        )
                    }) {
                        let redirected = resp.url != url.as_str();
                        self.on_fetch_succeeded_js(request_id, resp, redirected);
                    } else {
                        log::warn!(
                            "Blocked CORS read of {} from {}",
                            resp.url,
                            origin.ascii_serialization()
                        );
                        self.on_fetch_failed_js(
                            request_id,
                            "Cross-origin response blocked by CORS policy".to_string(),
                        );
                    }
                }
                kind => {
                    if let Some(wv) = self.webview.as_mut() {
                        wv.on_resource_fetched(kind, &resp, &url);
                    }
                }
            },
            Err(err) => match kind {
                FetchKind::Html | FetchKind::FormPost { .. } | FetchKind::Css => {
                    self.on_fetch_failed(err, url)
                }
                FetchKind::JavaScript { request_id, .. } => {
                    self.on_fetch_failed_js(request_id, err.to_string());
                }
                kind => {
                    if let Some(wv) = self.webview.as_mut() {
                        wv.on_resource_fetched_failed(kind, &err, &url);
                    }
                }
            },
        }
    }

    /// BrowserApp からの HTML fetch 完了を通知
    pub fn on_fetch_succeeded_html(&mut self, html: String) {
        let Some(wv) = self.webview.as_mut() else {
            return;
        };

        wv.on_html_fetched(html, self.document_url.as_ref().unwrap().clone());
        self.title = wv.title().cloned();
        let base_url = wv.base_url().unwrap().clone();
        log::info!("HTML fetched, base_url={}", base_url);
        self.base_url = Some(base_url);

        if let TabState::Error(TabError::NetworkError(err), url_opt) = &self.state {
            let error_message = match url_opt {
                Some(url) => format!("Failed to load {}: {}", url, err),
                None => format!("Failed to load page: {}", err),
            };

            let error_message_element = wv
                .document_info()
                .unwrap()
                .dom
                .get_elements_by_class_name("error-message");
            let error_message_element = error_message_element.first().unwrap();
            let new_child = TreeNode::new(HtmlNodeType::Text(error_message));
            TreeNode::replace_child(error_message_element, 0, new_child);

            // Update page to show error message
            // This is a stub implementation for now as you can see in WebView.update_page().
            wv.update_page();
        } else {
            self.state = TabState::Loaded;
        }
    }

    /// Delivers a completed JavaScript `fetch()` response.
    pub fn on_fetch_succeeded_js(
        &mut self,
        request_id: u64,
        response: BrowserResponse,
        redirected: bool,
    ) {
        if let Some(webview) = self.webview.as_mut() {
            webview.on_js_fetch_succeeded(
                request_id,
                JsFetchResponse {
                    url: response.url,
                    status: response.status.as_u16(),
                    status_text: response.status_text,
                    redirected,
                    body: response.body,
                    headers: response.headers,
                },
            );
        }
    }

    /// Delivers a JavaScript `fetch()` network failure without navigating away.
    pub fn on_fetch_failed_js(&mut self, request_id: u64, reason: String) {
        if let Some(webview) = self.webview.as_mut() {
            webview.on_js_fetch_failed(request_id, reason);
        }
    }

    /// Display error page on fetch failure
    pub fn on_fetch_failed(&mut self, err: BrowserNetworkError, failed_url: Url) {
        self.navigate("resource:///error.html".parse().unwrap());
        self.state = TabState::Error(TabError::NetworkError(err), Some(failed_url));
    }
}
