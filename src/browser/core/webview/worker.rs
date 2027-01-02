//! Page Worker manager for one [`WebView`].
//!
//! The manager owns each worker thread handle. It turns page requests into
//! script fetch tasks, starts threads when fetched sources arrive, stops
//! threads on `terminate()`, and wakes the page runtime when worker messages
//! are waiting.

use super::*;
use crate::engine::js::JsWorkerRequest;
use crate::engine::js::web_apis::message_channel;
use crate::engine::js::worker::{ScriptFetcher, WorkerConfig, WorkerOutput, WorkerRuntime};

#[derive(Default)]
pub(super) struct WorkerManager {
    workers: HashMap<u64, WorkerRuntime>,
    /// Worker id -> worker endpoint for script fetches still in flight.
    pending: HashMap<u64, u64>,
    /// Worker ids terminated before their script fetch completed.
    cancelled: HashSet<u64>,
    /// Synchronous loader for worker `importScripts` HTTP requests.
    script_fetcher: Option<ScriptFetcher>,
}

impl WorkerManager {
    pub(super) fn track_pending(&mut self, worker_id: u64, worker_endpoint: u64) {
        self.pending.insert(worker_id, worker_endpoint);
    }

    pub(super) fn request_terminate(&mut self, worker_id: u64) {
        if let Some(worker_endpoint) = self.pending.remove(&worker_id) {
            message_channel::release_endpoint(worker_id);
            message_channel::release_endpoint(worker_endpoint);
            self.cancelled.insert(worker_id);
        }
        if let Some(mut runtime) = self.workers.remove(&worker_id) {
            message_channel::release_endpoint(worker_id);
            runtime.terminate();
        }
    }

    pub(super) fn set_script_fetcher(&mut self, fetcher: ScriptFetcher) {
        self.script_fetcher = Some(fetcher);
    }

    pub(super) fn on_script_fetched(
        &mut self,
        worker_id: u64,
        worker_endpoint: u64,
        name: String,
        origin: String,
        base_url: String,
        source: String,
        module: bool,
        shared_port: Option<u64>,
        script: &mut ScriptRuntime,
    ) {
        self.pending.remove(&worker_id);
        if self.cancelled.remove(&worker_id) {
            return;
        }
        match WorkerRuntime::spawn_with_endpoints(
            source,
            WorkerConfig {
                origin,
                name,
                base_url,
                script_fetcher: self.script_fetcher.clone(),
                module,
                shared_port,
            },
            worker_id,
            worker_endpoint,
        ) {
            Ok(runtime) => {
                // Dropping a replaced runtime terminates its thread.
                self.workers.insert(worker_id, runtime);
            }
            Err(message) => {
                message_channel::release_endpoint(worker_id);
                message_channel::release_endpoint(worker_endpoint);
                script.send(JsTask::WorkerError {
                    worker_id,
                    message: format!("Failed to start worker thread: {message}"),
                });
            }
        }
    }

    pub(super) fn on_script_failed(
        &mut self,
        worker_id: u64,
        worker_endpoint: u64,
        message: String,
        script: &mut ScriptRuntime,
    ) {
        self.pending.remove(&worker_id);
        if self.cancelled.remove(&worker_id) {
            return;
        }
        message_channel::release_endpoint(worker_id);
        message_channel::release_endpoint(worker_endpoint);
        script.send(JsTask::WorkerError {
            worker_id,
            message: format!("Failed to load worker script: {message}"),
        });
    }

    /// Polls worker status and queued messages. Called on every WebView tick.
    pub(super) fn poll(&mut self, script: &mut ScriptRuntime) {
        let mut terminated = Vec::new();
        for (&worker_id, runtime) in &mut self.workers {
            let mut ended = false;
            while let Some(output) = runtime.try_recv_output() {
                match output {
                    WorkerOutput::Terminated => {
                        ended = true;
                        break;
                    }
                    WorkerOutput::Error(message) => {
                        script.send(JsTask::WorkerError { worker_id, message });
                    }
                }
            }
            if message_channel::endpoint_has_pending_messages(worker_id) {
                script.send(JsTask::DeliverMessagePorts);
            }
            if ended {
                terminated.push(worker_id);
            }
        }
        for worker_id in terminated {
            self.workers.remove(&worker_id);
        }
    }

    /// Stops every worker and drops their threads.
    pub(super) fn teardown(&mut self) {
        for (worker_id, worker_endpoint) in self.pending.drain() {
            message_channel::release_endpoint(worker_id);
            message_channel::release_endpoint(worker_endpoint);
            self.cancelled.insert(worker_id);
        }
        for (worker_id, mut runtime) in self.workers.drain() {
            message_channel::release_endpoint(worker_id);
            runtime.terminate();
        }
    }

    #[cfg(test)]
    pub(super) fn active_count(&self) -> usize {
        self.workers.len()
    }
}

impl WebView {
    /// Installs the synchronous loader that workers use for `importScripts`.
    pub fn set_worker_script_fetcher(&mut self, fetcher: ScriptFetcher) {
        self.workers.set_script_fetcher(fetcher);
    }

    pub(super) fn schedule_worker_requests(&mut self, tasks: &mut Vec<WebViewTask>) {
        let requests = std::mem::take(&mut self.worker_requests);
        for request in requests {
            match request {
                JsWorkerRequest::Create {
                    worker_id,
                    worker_endpoint,
                    url,
                    name,
                    origin,
                    module,
                    shared_port,
                } => match Url::parse(&url) {
                    Ok(parsed) => {
                        self.workers.track_pending(worker_id, worker_endpoint);
                        let kind = FetchKind::WorkerScript {
                            worker_id,
                            worker_endpoint,
                            name,
                            origin,
                            module,
                            shared_port,
                        };
                        if let Some(cb) = self.on_fetch.as_deref() {
                            cb(&parsed, kind.clone());
                        }
                        tasks.push(WebViewTask::Fetch { url: parsed, kind });
                    }
                    Err(error) => {
                        message_channel::release_endpoint(worker_id);
                        message_channel::release_endpoint(worker_endpoint);
                        self.script.send(JsTask::WorkerError {
                            worker_id,
                            message: format!("Invalid worker script URL: {error}"),
                        });
                    }
                },
                JsWorkerRequest::Terminate { worker_id } => {
                    self.workers.request_terminate(worker_id);
                }
            }
        }
    }
}
