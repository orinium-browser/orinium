//! Fetching module source.
//!
//! The network does not belong to the JS engine. Callers pass a
//! [`ModuleFetcher`] so headless harnesses can load from disk or a test map
//! while a browser supplies its own loader.

use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::time::Duration;

/// How long [`ChannelModuleFetcher`] waits for the UI thread to answer.
///
/// A GUI page load issues its module fetches asynchronously, so this only
/// bounds a wedged or torn-down UI thread; it is never part of normal loads.
const MODULE_FETCH_TIMEOUT: Duration = Duration::from_secs(60);

/// A module source the JS thread needs from the UI thread's network layer.
#[derive(Debug, Clone)]
pub struct JsModuleFetchRequest {
    /// Sequence number the UI echoes back with the fetched source.
    pub id: u64,
    /// Absolute module URL to fetch.
    pub url: String,
}

/// A [`ModuleFetcher`] that asks the owning UI thread to fetch via channels.
///
/// The JS thread blocks on the response channel while the UI thread keeps
/// ticking: it drains requests with
/// [`super::super::JsProcessor::try_receive_module_requests`], issues the
/// ordinary asynchronous fetch, and answers through
/// [`super::super::JsProcessor::provide_module_source`]. No second network
/// process is spawned and the UI thread's own non-blocking fetch path is
/// untouched, so in-flight page fetches cannot be stolen.
pub struct ChannelModuleFetcher {
    requests: Sender<JsModuleFetchRequest>,
    responses: Receiver<(u64, Result<String, String>)>,
    next_id: u64,
}

impl ChannelModuleFetcher {
    pub fn new(
        requests: Sender<JsModuleFetchRequest>,
        responses: Receiver<(u64, Result<String, String>)>,
    ) -> Self {
        Self {
            requests,
            responses,
            next_id: 0,
        }
    }
}

impl ModuleFetcher for ChannelModuleFetcher {
    fn fetch(&mut self, url: &str) -> Result<String, String> {
        self.next_id += 1;
        let id = self.next_id;
        self.requests
            .send(JsModuleFetchRequest {
                id,
                url: url.to_string(),
            })
            .map_err(|_| format!("module fetcher closed while requesting {url}"))?;
        match self.responses.recv_timeout(MODULE_FETCH_TIMEOUT) {
            Ok((response_id, result)) if response_id == id => result,
            Ok((response_id, _)) => Err(format!(
                "module fetch response {response_id} does not match request {id} for {url}"
            )),
            Err(RecvTimeoutError::Timeout) => {
                Err(format!("timed out waiting for module fetch of {url}"))
            }
            Err(RecvTimeoutError::Disconnected) => {
                Err(format!("module fetcher closed while fetching {url}"))
            }
        }
    }
}

/// Fetches and returns the source text of `url`.
pub trait ModuleFetcher {
    fn fetch(&mut self, url: &str) -> Result<String, String>;
}

/// A fetcher that answers from a fixed map, for tests.
#[allow(dead_code)]
#[derive(Debug, Default)]
pub struct MapFetcher {
    sources: std::collections::HashMap<String, String>,
}

#[allow(dead_code)]
impl MapFetcher {
    pub fn new(entries: impl IntoIterator<Item = (String, String)>) -> Self {
        Self {
            sources: entries.into_iter().collect(),
        }
    }
}

impl ModuleFetcher for MapFetcher {
    fn fetch(&mut self, url: &str) -> Result<String, String> {
        self.sources
            .get(url)
            .cloned()
            .ok_or_else(|| format!("module not found: {url}"))
    }
}
