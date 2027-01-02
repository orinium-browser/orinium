//! Runs the page's JavaScript runtime on a dedicated background thread.
//!
//! Script evaluation, DOM events, timers, and fetch settlement are processed
//! off the UI thread. The executor maintains a private DOM mirror and sends
//! [`DomSnapshot`]s back when the DOM is mutated.
//!
//! This is not a Web Worker: scripts have full `window`/`document` access.
//! Tasks are processed FIFO, with coalescable timer wakeups.

use crate::{perf_scope, profile_log};

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;

use super::{
    ChannelModuleFetcher, IframeContentSnapshot, JsDevToolsRequest, JsDynamicImageRequest,
    JsDynamicScriptRequest, JsDynamicStyleRequest, JsFetchRequest, JsFetchResponse,
    JsIframeFetchRequest, JsLayoutMetrics, JsModuleFetchRequest, JsRuntime, JsTraceBatch,
    JsWorkerRequest,
};
use crate::engine::layouter::dom_snapshot::DomSnapshot;
use crate::engine::permissions::Permissions;
use crate::engine::ui::custom_node::MediaControlState;

/// What the background JS thread should do next.
#[derive(Debug)]
pub enum JsTask {
    /// Set the URL exposed through `document` and related browser APIs.
    SetDocumentUrl {
        url: String,
    },
    /// Install the effective capabilities of the top-level document, inherited
    /// by any child frame.
    SetPermissions {
        permissions: Permissions,
    },
    /// Update CSS-pixel dimensions exposed through the Window API.
    SetViewport {
        width: f32,
        height: f32,
    },
    /// Update the language preferences exposed through `navigator`.
    SetLanguage {
        language: String,
    },
    /// Replace DOM geometry and computed styles exposed by measurement APIs.
    ///
    /// Either half may be omitted when it is unchanged since the previous
    /// update; the JS runtime then keeps the map it already has. A frame that
    /// only scrolled still needs fresh geometry but not fresh computed styles.
    SetLayoutMetrics {
        metrics: Option<HashMap<u64, JsLayoutMetrics>>,
        computed_styles: Option<HashMap<u64, Vec<(String, String)>>>,
        /// Whether to run the post-layout observer stage after applying the
        /// snapshot. False for the final geometry publish after the automatic
        /// re-pass budget is spent.
        evaluate_observers: bool,
    },
    /// Execute a classic (blocking or deferred) script.
    RunScript {
        source: String,
        /// Human-readable source label shown in DevTools (e.g. script URL).
        label: Option<String>,
    },
    /// Execute an ES module script whose source the UI already fetched.
    /// Dependencies still go through the module fetcher.
    RunModuleScript {
        url: String,
        source: String,
    },
    RunElementScript {
        source: String,
        label: Option<String>,
        node_id: Option<u64>,
    },
    RegisterImportMap {
        source: String,
        base: url::Url,
    },
    /// Prepare the module graph on the JS thread, sharing the page's fetch pipeline.
    LoadModule {
        source: crate::engine::html::parser::ClassicScriptSource,
        base: url::Url,
        node_id: Option<u64>,
        deferred: Option<usize>,
    },
    EvaluateModule {
        index: usize,
    },
    /// Dispatch `DOMContentLoaded` to document listeners.
    DispatchDomContentLoaded,
    /// Dispatch the window `load` event (fires `window.onload`).
    DispatchWindowLoad,
    /// Run timer callbacks whose deadlines have elapsed (coalescable).
    RunTimers,
    /// Dispatch a click on the element with the given JS-facing dom id.
    Click {
        dom_id: u64,
    },
    /// Dispatch a `scroll` event on the element with the given JS-facing dom id.
    Scroll {
        dom_id: u64,
    },
    /// Dispatch an event on the element with the given JS-facing dom id.
    DispatchElementEvent {
        dom_id: u64,
        event_type: String,
    },
    /// Update the state of a media element reported by the browser side.
    SetMediaState {
        dom_id: u64,
        state: MediaControlState,
    },
    /// Complete image requests after fetching and decoding their resource.
    FinishImage {
        source: String,
        success: bool,
    },
    /// Resolve a pending JavaScript `fetch()` with a network response.
    ResolveFetch {
        id: u64,
        response: JsFetchResponse,
    },
    /// Reject a pending JavaScript `fetch()` after a network failure.
    RejectFetch {
        id: u64,
        reason: String,
    },
    /// Settle a pending DevTools inspection request with its JSON envelope.
    ResolveDevTools {
        id: u64,
        result: String,
    },
    /// Parse fetched iframe HTML and install it as the host element's
    /// `contentDocument`, recording the effective URL, then fire its `load` event.
    ResolveIframe {
        dom_id: u64,
        html: String,
        url: String,
    },
    /// Mark an iframe load as failed so later `contentDocument` accesses do not
    /// keep re-queuing a fetch.
    RejectIframe {
        dom_id: u64,
    },
    /// Start or stop JavaScript execution tracing.
    SetTracing {
        enabled: bool,
    },
    /// Clear the buffered JavaScript execution trace.
    ClearTrace,
    /// Evaluate a DevTools console expression in the page's JavaScript runtime.
    EvaluateConsole {
        id: u64,
        source: String,
    },
    /// Deliver queued messages to started ports and Worker objects.
    DeliverMessagePorts,
    /// Report a Worker startup failure to the page Worker object.
    WorkerError {
        worker_id: u64,
        message: String,
    },
    /// Replace the JS thread's mirror DOM with the UI's tree (write-backs).
    UpdateDom {
        snapshot: DomSnapshot,
    },
}

/// A task stamped with its position in the ordered stream.
#[derive(Debug)]
enum JsCommand {
    Task { task: JsTask, version: u64 },
}

/// The outcome of a JS task, ready to be applied on the UI thread.
#[derive(Debug)]
pub struct JsTaskResult {
    pub(crate) ready_modules: Vec<usize>,
    pub(crate) pending_module_scripts: bool,
    /// The JS thread's mirror DOM, present only when a script mutated it.
    pub dom: Option<DomSnapshot>,
    /// The serialized content documents of any `<iframe>`s, present alongside
    /// `dom` so layout can render them nested inside the host page.
    pub iframe_documents: Vec<IframeContentSnapshot>,
    /// Whether the DOM changed and the UI needs to relayout and redraw.
    pub needs_redraw: bool,
    /// `fetch()` requests queued by scripts while running this task.
    pub fetch_requests: Vec<JsFetchRequest>,
    pub module_requests: Vec<JsModuleFetchRequest>,
    /// `<iframe src="...">` fetch requests queued while running this task.
    pub iframe_fetch_requests: Vec<JsIframeFetchRequest>,
    /// DevTools inspection requests queued by scripts while running this task.
    pub devtools_requests: Vec<JsDevToolsRequest>,
    /// JavaScript execution trace events recorded while running this task.
    pub js_trace: JsTraceBatch,
    /// Results of DevTools console evaluations completed by this task.
    pub console_results: Vec<(u64, String)>,
    /// Dynamically inserted script elements discovered while running this task.
    pub(crate) dynamic_script_requests: Vec<JsDynamicScriptRequest>,
    /// Dynamically inserted stylesheet links discovered while running this task.
    pub(crate) dynamic_style_requests: Vec<JsDynamicStyleRequest>,
    /// Page `Worker` create/terminate requests discovered while running this task.
    pub(crate) worker_requests: Vec<JsWorkerRequest>,
    /// Images created or populated while running this task.
    pub(crate) dynamic_image_requests: Vec<JsDynamicImageRequest>,
    /// Top-level navigation URLs requested by scripts while running this task.
    pub(crate) navigation_requests: Vec<super::JsNavigation>,
    /// Playback commands requested by scripts while running this task.
    pub(crate) media_commands: Vec<super::JsMediaCommand>,
    /// Milliseconds until the JS runtime's next timer deadline, or `None` when
    /// no timers are scheduled. `Some(0)` means a timer is already due.
    pub next_timer_due_in_ms: Option<u64>,
    /// The sequence number of the task that produced this result.
    pub version: u64,
}

/// A processor that accepts [`JsTask`]s and returns the results produced by the
/// background JS thread.
pub struct JsProcessor {
    cmd_tx: mpsc::Sender<JsCommand>,
    result_rx: mpsc::Receiver<JsTaskResult>,
    module_request_rx: mpsc::Receiver<JsModuleFetchRequest>,
    module_response_tx: mpsc::Sender<(u64, Result<String, String>)>,
    /// Latest task sequence number; shared with the background thread so it can
    /// detect and skip superseded timer pokes.
    latest: Arc<AtomicU64>,
}

impl std::fmt::Debug for JsProcessor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("JsProcessor")
    }
}

impl JsProcessor {
    /// Starts the background JS thread initialized with a snapshot of the
    /// parsed document.
    pub fn new(initial: DomSnapshot) -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel::<JsCommand>();
        let (result_tx, result_rx) = mpsc::channel::<JsTaskResult>();
        let (module_request_tx, module_request_rx) = mpsc::channel::<JsModuleFetchRequest>();
        let (module_response_tx, module_response_rx) =
            mpsc::channel::<(u64, Result<String, String>)>();

        let latest = Arc::new(AtomicU64::new(0));
        let thread_latest = Arc::clone(&latest);

        thread::spawn(move || {
            perf_scope!(init);
            let (tree, _dom_ids) = initial.into_tree();
            let mut runtime = JsRuntime::new(Rc::new(tree));
            // WebView resolves imports asynchronously via its regular fetch queue.
            super::modules::install(&mut runtime.engine);
            // Without a fetcher, `import()` and static module imports fail with
            // "no module fetcher configured" and the page never mounts.
            runtime.set_module_fetcher(Box::new(ChannelModuleFetcher::new(
                module_request_tx,
                module_response_rx,
            )));
            perf_scope!(apply_dom);
            runtime.apply_dom(&initial);
            profile_log!(
                target: "JsProc",
                log::Level::Info,
                "[JsMetrics] runtime_init: {:?} | initial_apply_dom: {:?}",
                init.elapsed(),
                apply_dom.elapsed(),
            );

            for cmd in cmd_rx {
                let JsCommand::Task { task, version } = cmd;
                // A newer task queued after this timer poke supersedes it.
                if matches!(task, JsTask::RunTimers)
                    && version < thread_latest.load(Ordering::SeqCst)
                {
                    continue;
                }

                perf_scope!(total);
                // Markup-declared `<iframe src>` elements (and frames inserted
                // via fragment parsing) never hit the `src` setter, so queue
                // their loads whenever the document URL or bound tree changes.
                let tree_may_have_new_iframes = matches!(
                    &task,
                    JsTask::SetDocumentUrl { .. } | JsTask::UpdateDom { .. }
                );
                perf_scope!(run);
                #[cfg_attr(not(feature = "profile"), allow(unused_variables))]
                let did_work = run_task(&mut runtime, task);
                if tree_may_have_new_iframes || did_work {
                    runtime.queue_markup_iframe_loads();
                }
                // Settle the page after every task, not just scripts: an event,
                // timer or fetch response can resolve a promise whose
                // continuation imports modules and mounts the app. A single
                // checkpoint stops at the first `await`, which left SPAs like
                // SvelteKit's half-bootstrapped in the GUI path while the
                // headless harness (which settles in a loop) finished the load.
                runtime.settle();
                let (ready_modules, pending_module_scripts) = runtime.poll_modules();
                #[cfg(any(feature = "profile", debug_assertions))]
                let run_time = run.elapsed();

                perf_scope!(collect);
                let needs_redraw = runtime.take_needs_redraw();
                let fetch_requests = runtime.take_fetch_requests();
                // Module requests block the JS thread, so they never arrive
                // here; this stays empty until a non-blocking path exists.
                let module_requests = Vec::new();
                let iframe_fetch_requests = runtime.take_iframe_fetch_requests();
                let devtools_requests = runtime.take_devtools_requests();
                let js_trace = runtime.take_trace_batch();
                let console_results = runtime.take_console_results();
                let dynamic_script_requests = runtime.take_dynamic_script_requests();
                let dynamic_style_requests = runtime.take_dynamic_style_requests();
                let dynamic_image_requests = runtime.take_dynamic_image_requests();
                let worker_requests = runtime.take_worker_requests();
                let navigation_requests = runtime.take_navigations();
                let media_commands = runtime.take_media_commands();
                // A host callback run while collecting (or a reaction queued by
                // one) can also queue follow-up work; settle once more so the
                // next task starts from an idle page.
                runtime.settle();
                let dom = if needs_redraw {
                    Some(runtime.snapshot())
                } else {
                    None
                };
                let iframe_documents = if needs_redraw {
                    runtime.snapshot_iframe_documents()
                } else {
                    Vec::new()
                };
                #[cfg(any(feature = "profile", debug_assertions))]
                let collect_time = collect.elapsed();

                let _ = result_tx.send(JsTaskResult {
                    ready_modules,
                    pending_module_scripts,
                    dom,
                    iframe_documents,
                    needs_redraw,
                    fetch_requests,
                    module_requests,
                    iframe_fetch_requests,
                    devtools_requests,
                    js_trace,
                    console_results,
                    dynamic_script_requests,
                    dynamic_style_requests,
                    dynamic_image_requests,
                    worker_requests,
                    navigation_requests,
                    media_commands,
                    next_timer_due_in_ms: runtime.next_timer_due_in_ms(),
                    version,
                });
                profile_log!(
                    target: "JsProc",
                    if did_work {
                        log::Level::Info
                    } else {
                        log::Level::Debug
                    },
                    "[JsMetrics] total: {:?} | run_task: {:?} | collect: {:?}",
                    total.elapsed(),
                    run_time,
                    collect_time,
                );
            }
        });

        Self {
            cmd_tx,
            result_rx,
            module_request_rx,
            module_response_tx,
            latest,
        }
    }

    /// Sends a task to the background thread, stamped with a fresh sequence
    /// number, and returns that sequence number so the caller can track when
    /// the task's result has been applied.
    pub fn send(&self, task: JsTask) -> u64 {
        let version = self.latest.fetch_add(1, Ordering::SeqCst) + 1;
        let _ = self.cmd_tx.send(JsCommand::Task { task, version });
        version
    }

    /// Returns a completed task result, or `None` if none is ready yet.
    pub fn try_receive(&self) -> Option<JsTaskResult> {
        self.result_rx.try_recv().ok()
    }

    /// Drains module fetch requests the JS thread is blocked on.
    pub fn try_receive_module_requests(&self) -> Vec<JsModuleFetchRequest> {
        let mut requests = Vec::new();
        while let Ok(request) = self.module_request_rx.try_recv() {
            requests.push(request);
        }
        requests
    }

    /// Answers a module fetch request with the fetched source (or an error).
    pub fn provide_module_source(&self, id: u64, result: Result<String, String>) {
        let _ = self.module_response_tx.send((id, result));
    }
}

/// Executes a task on the runtime, reporting whether page JavaScript ran.
///
/// Pure state-sync tasks (`SetViewport`, `SetLayoutMetrics`, `UpdateDom`, …)
/// return `false`; they dominate the task stream even on script-less pages.
fn run_task(runtime: &mut JsRuntime, task: JsTask) -> bool {
    match task {
        JsTask::SetDocumentUrl { url } => {
            runtime.set_document_url(&url);
            false
        }
        JsTask::SetPermissions { permissions } => {
            runtime.set_page_permissions(permissions);
            false
        }
        JsTask::SetViewport { width, height } => {
            runtime.set_viewport(width, height);
            false
        }
        JsTask::SetLanguage { language } => {
            runtime.set_language(&language);
            false
        }
        JsTask::SetLayoutMetrics {
            metrics,
            computed_styles,
            evaluate_observers,
        } => {
            if let Some(metrics) = metrics {
                runtime.set_layout_metrics_by_dom_id(metrics);
            }
            if let Some(computed_styles) = computed_styles {
                runtime.set_computed_styles_by_dom_id(computed_styles);
            }
            // Post-layout observer stage: judge observers against the geometry
            // that was just applied. Their callbacks run when the runtime
            // settles jobs after this task, before any queued `Scroll` task
            // is processed. The final publish after the re-pass budget is
            // spent skips this stage.
            if evaluate_observers {
                runtime.evaluate_post_layout_observers();
            }
            false
        }
        JsTask::RunScript { source, label } => {
            runtime.run_script(&source, label.as_deref());
            true
        }
        JsTask::RunModuleScript { url, source } => {
            if let Err(error) = runtime.run_module_script(&url, &source) {
                log::warn!("module script failed ({url}): {error}");
            }
            true
        }
        JsTask::RunElementScript {
            source,
            label,
            node_id,
        } => {
            runtime.run_element_script(&source, label.as_deref(), node_id);
            true
        }
        JsTask::RegisterImportMap { source, base } => {
            runtime.register_import_map(&source, &base);
            false
        }
        JsTask::LoadModule {
            source,
            base,
            node_id,
            deferred,
        } => {
            runtime.queue_module(source, base, node_id, deferred);
            true
        }
        JsTask::EvaluateModule { index } => {
            runtime.evaluate_deferred_module(index);
            true
        }
        JsTask::DispatchDomContentLoaded => runtime.dispatch_dom_content_loaded(),
        JsTask::DispatchWindowLoad => runtime.dispatch_window_load(),
        JsTask::RunTimers => runtime.run_due_timers(),
        JsTask::Click { dom_id } => runtime.click_dom_id(dom_id),
        JsTask::Scroll { dom_id } => runtime.scroll_dom_id(dom_id),
        JsTask::DispatchElementEvent { dom_id, event_type } => {
            runtime.dispatch_element_event(dom_id, &event_type);
            true
        }
        JsTask::SetMediaState { dom_id, state } => {
            runtime.set_media_state(dom_id, state);
            false
        }
        JsTask::FinishImage { source, success } => {
            runtime.finish_image(source, success);
            true
        }
        JsTask::ResolveFetch { id, response } => {
            runtime.resolve_fetch(id, response);
            true
        }
        JsTask::RejectFetch { id, reason } => {
            runtime.reject_fetch(id, reason);
            true
        }
        JsTask::ResolveDevTools { id, result } => {
            runtime.resolve_devtools(id, result);
            true
        }
        JsTask::ResolveIframe { dom_id, html, url } => {
            runtime.resolve_iframe_fetch(dom_id, html, url);
            true
        }
        JsTask::RejectIframe { dom_id } => {
            runtime.reject_iframe_fetch(dom_id);
            true
        }
        JsTask::SetTracing { enabled } => {
            runtime.set_js_tracing(enabled);
            false
        }
        JsTask::ClearTrace => {
            runtime.clear_js_trace();
            false
        }
        JsTask::EvaluateConsole { id, source } => {
            runtime.evaluate_console(id, &source);
            true
        }
        JsTask::DeliverMessagePorts => {
            runtime.deliver_pending_ports();
            true
        }
        JsTask::WorkerError { worker_id, message } => {
            runtime.dispatch_worker_error(worker_id, message);
            true
        }
        JsTask::UpdateDom { snapshot } => {
            runtime.apply_dom(&snapshot);
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;
    use crate::engine::html::parser::Parser as HtmlParser;
    use crate::engine::layouter::NodeId;

    fn snapshot_of(html: &str) -> DomSnapshot {
        let dom = HtmlParser::new(html).parse();
        let (snapshot, _) = DomSnapshot::from_tree(&dom.root);
        snapshot
    }

    fn wait_for_result(processor: &JsProcessor) -> JsTaskResult {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(result) = processor.try_receive() {
                return result;
            }
            assert!(
                Instant::now() < deadline,
                "JS result did not arrive before the timeout"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn find_element(snapshot: &DomSnapshot, id: NodeId, tag: &str) -> Option<NodeId> {
        if snapshot.node(id).kind.tag_name() == Some(tag) {
            return Some(id);
        }
        snapshot
            .children(id)
            .iter()
            .find_map(|&c| find_element(snapshot, c, tag))
    }

    fn get_attr(snapshot: &DomSnapshot, id: NodeId, name: &str) -> Option<String> {
        snapshot.node(id).kind.get_attr(name).map(str::to_string)
    }

    #[test]
    fn script_dom_changes_are_reported_in_the_result_snapshot() {
        let processor =
            JsProcessor::new(snapshot_of("<html><body><div id='x'></div></body></html>"));
        processor.send(JsTask::RunScript {
            source: r#"document.getElementById("x").setAttribute("data-a", "1");"#.to_string(),
            label: None,
        });

        let result = wait_for_result(&processor);
        assert!(result.needs_redraw);
        let snapshot = result.dom.expect("mutating script must commit a snapshot");
        let root = snapshot.roots()[0];
        let div = find_element(&snapshot, root, "div").unwrap();
        assert_eq!(get_attr(&snapshot, div, "data-a").as_deref(), Some("1"));
    }

    #[test]
    fn ordered_scripts_run_in_send_order() {
        let processor =
            JsProcessor::new(snapshot_of("<html><body><div id='x'></div></body></html>"));
        processor.send(JsTask::RunScript {
            source: r#"globalThis.__s = "a";"#.to_string(),
            label: None,
        });
        processor.send(JsTask::RunScript {
            source: r#"
                globalThis.__s += "b";
                document.getElementById("x").setAttribute("data-s", globalThis.__s);
            "#
            .to_string(),
            label: None,
        });

        // Only the last script mutates the DOM; its snapshot must reflect both.
        let mut result = None;
        for _ in 0..2 {
            let received = wait_for_result(&processor);
            if received.needs_redraw {
                result = Some(received);
            }
        }
        let snapshot = result
            .expect("the second script must commit a snapshot")
            .dom
            .unwrap();
        let root = snapshot.roots()[0];
        let div = find_element(&snapshot, root, "div").unwrap();
        assert_eq!(get_attr(&snapshot, div, "data-s").as_deref(), Some("ab"));
    }

    #[test]
    fn update_dom_replaces_the_mirror_before_later_tasks() {
        let processor =
            JsProcessor::new(snapshot_of("<html><body><div id='x'></div></body></html>"));
        // The UI changes the value of #x and pushes the real tree over.
        processor.send(JsTask::UpdateDom {
            snapshot: snapshot_of("<html><body><div id='x' data-v='ui'></div></body></html>"),
        });
        processor.send(JsTask::RunScript {
            source: r#"
                const el = document.getElementById("x");
                el.setAttribute("data-read", el.getAttribute("data-v"));
            "#
            .to_string(),
            label: None,
        });

        // UpdateDom applies first (FIFO), so the script reads the new value.
        let update = wait_for_result(&processor);
        assert!(!update.needs_redraw);
        assert!(update.dom.is_none());

        let result = wait_for_result(&processor);
        assert!(result.needs_redraw);
        let snapshot = result.dom.unwrap();
        let root = snapshot.roots()[0];
        let div = find_element(&snapshot, root, "div").unwrap();
        assert_eq!(get_attr(&snapshot, div, "data-read").as_deref(), Some("ui"));
    }
}
