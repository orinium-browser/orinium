//! Routing of resource fetch results to the matching web view handler.

use super::*;
use crate::browser::core::resource_loader::{BrowserNetworkError, BrowserResponse};

impl WebView {
    /// Routes a successful resource fetch to the matching handler. The caller
    /// must handle `Html`, `FormPost`, and `JavaScript` (which needs the tab's
    /// origin state for CORS).
    pub fn on_resource_fetched(&mut self, kind: FetchKind, response: &BrowserResponse, url: &Url) {
        let body_text = || String::from_utf8_lossy(&response.body).to_string();
        match kind {
            FetchKind::Css => self.on_css_fetched_from(body_text(), url),
            FetchKind::Script { index } => self.on_script_fetched(index, body_text()),
            FetchKind::JsModule { request_id } => {
                self.on_module_fetched(request_id, body_text());
            }
            FetchKind::DynamicScript { node_id } => {
                self.on_dynamic_script_fetched(node_id, body_text(), url);
            }
            FetchKind::DynamicCss { node_id } => {
                self.on_dynamic_style_fetched(node_id, body_text(), url);
            }
            FetchKind::CssImport { target } => {
                self.on_css_import_fetched(body_text(), &target);
            }
            FetchKind::Image { source } => {
                if let Err(error) = self.on_image_fetched(source, &response.body) {
                    log::warn!("Failed to decode fetched image: {error}");
                }
            }
            FetchKind::Audio { source } => self.on_audio_fetched(source, &response.body),
            FetchKind::WorkerScript {
                worker_id,
                worker_endpoint,
                name,
                origin,
                module,
                shared_port,
            } => {
                let base_url = Url::parse(&response.url)
                    .map(|final_url| final_url.to_string())
                    .unwrap_or_else(|_| url.to_string());
                self.workers.on_script_fetched(
                    worker_id,
                    worker_endpoint,
                    name,
                    origin,
                    base_url,
                    body_text(),
                    module,
                    shared_port,
                    &mut self.script,
                );
            }
            FetchKind::Iframe { dom_id } => match Url::parse(&response.url) {
                Ok(final_url) => self.on_iframe_fetched(dom_id, body_text(), final_url),
                Err(error) => {
                    log::warn!(
                        "Iframe response has invalid final URL {}: {error}",
                        response.url
                    );
                    self.on_iframe_fetch_failed(dom_id);
                }
            },
            FetchKind::Html | FetchKind::FormPost { .. } | FetchKind::JavaScript { .. } => {}
        }
    }

    /// Routes a failed resource fetch. The caller must handle `Html`,
    /// `FormPost`, `Css`, and `JavaScript`.
    pub(crate) fn on_resource_fetched_failed(
        &mut self,
        kind: FetchKind,
        error: &BrowserNetworkError,
        url: &Url,
    ) {
        match kind {
            FetchKind::Image { source } => {
                log::warn!("Image fetch failed without aborting page load: {url}");
                self.finish_image(source, false);
            }
            FetchKind::Audio { .. } => {
                log::warn!("Media fetch failed without aborting page load: {url}");
            }
            FetchKind::WorkerScript {
                worker_id,
                worker_endpoint,
                ..
            } => {
                log::warn!("Worker script fetch failed: {url}: {error}");
                self.workers.on_script_failed(
                    worker_id,
                    worker_endpoint,
                    error.to_string(),
                    &mut self.script,
                );
            }
            FetchKind::Iframe { dom_id } => {
                log::warn!("Iframe fetch failed without aborting page load: {url}");
                self.on_iframe_fetch_failed(dom_id);
            }
            FetchKind::Script { index } => {
                log::warn!("Classic script fetch failed without aborting page load: {url}");
                self.on_script_fetch_failed(index);
            }
            FetchKind::JsModule { request_id } => {
                self.on_module_fetch_failed(request_id, error.to_string());
            }
            FetchKind::DynamicScript { node_id } => {
                log::warn!("Dynamic script fetch failed without aborting page load: {url}");
                self.on_dynamic_script_fetch_failed(node_id);
            }
            FetchKind::DynamicCss { node_id } => {
                log::warn!("Dynamic stylesheet fetch failed without aborting page load: {url}");
                self.on_dynamic_style_fetch_failed(node_id);
            }
            FetchKind::CssImport { target } => {
                log::warn!("CSS import fetch failed without aborting page load: {url}");
                self.on_css_import_fetch_failed(&target);
            }
            FetchKind::Html
            | FetchKind::FormPost { .. }
            | FetchKind::Css
            | FetchKind::JavaScript { .. } => {}
        }
    }
}
