//! Background JavaScript runtime and its task accounting for one [`WebView`].
//!
//! The JS engine runs on a worker thread and keeps a mirror of the page DOM.
//! [`ScriptRuntime`] owns that channel, counts ordered tasks still in flight,
//! tracks when the UI DOM must be synced back to the mirror, and holds script
//! tasks that wait for layout or for a deferred script position.
//!
//! [`WebView`]: super::WebView

use std::cell::RefCell;
use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

use crate::engine::html::HtmlNodeType;
use crate::engine::html::parser::{ClassicScriptExecution, DomTree};
use crate::engine::js::{JsModuleFetchRequest, JsProcessor, JsTask, JsTaskResult};
use crate::engine::layouter::dom_snapshot::DomSnapshot;
use crate::engine::permissions::Permissions;
use crate::engine::tree::{NodeRef, TreeNode};
use crate::platform::locale;

/// Owns the JS worker, its mirror DOM mapping, and script wait queues.
pub(super) struct ScriptRuntime {
    /// JS runtime on a background thread, sharing a mirror of the document.
    pub(super) processor: Option<JsProcessor>,
    /// JS-facing dom id per live node address of the committed tree.
    dom_ids: HashMap<usize, u64>,
    /// Number of ordered JS tasks sent but not yet applied. Mirror syncs wait
    /// until this reaches zero so the mirror and the real tree cannot diverge
    /// in the middle of a task.
    pub(super) pending_tasks: usize,
    /// Versions of the counted tasks above. Tracking by version keeps timer
    /// pokes (which are tracked separately) from decrementing the count.
    pending_counted: HashSet<u64>,
    /// The real DOM diverged from the JS thread's mirror and needs syncing.
    dom_dirty: bool,
    /// Version of the newest `RunTimers` poke still in flight. Write-backs are
    /// not synced while one is pending: a timer callback can mutate the mirror,
    /// and a snapshot produced behind the sync would clobber it.
    in_flight_timer_version: Option<u64>,
    /// Deadline hint reported by the JS thread for the next timer. `None`
    /// means no timers are known to be scheduled.
    next_timer_due: Option<Instant>,
    /// Script tasks that must wait for the current layout to finish.
    awaiting_layout: Vec<JsTask>,
    /// External classic scripts waiting for their fetched source.
    pending_script_fetches: HashMap<usize, ClassicScriptExecution>,
    /// Deferred script results waiting for earlier parser scripts to finish.
    deferred_script_results: HashMap<usize, Option<JsTask>>,
    /// Whether the JS thread still owns module scripts that have not settled.
    pending_module_scripts: bool,
}

impl Default for ScriptRuntime {
    fn default() -> Self {
        Self {
            processor: None,
            dom_ids: HashMap::new(),
            pending_tasks: 0,
            pending_counted: HashSet::new(),
            dom_dirty: false,
            in_flight_timer_version: None,
            next_timer_due: None,
            awaiting_layout: Vec::new(),
            pending_script_fetches: HashMap::new(),
            deferred_script_results: HashMap::new(),
            pending_module_scripts: false,
        }
    }
}

impl ScriptRuntime {
    /// Starts a fresh JS worker with `snapshot` and the initial document setup
    /// tasks. Resets all previous task, mirror, timer, and script wait state.
    pub(super) fn start(
        &mut self,
        snapshot: DomSnapshot,
        dom_ids: HashMap<usize, u64>,
        document_url: String,
        permissions: Permissions,
        viewport: (f32, f32),
    ) {
        *self = Self::default();
        self.dom_ids = dom_ids;
        self.processor = Some(JsProcessor::new(snapshot));
        self.send(JsTask::SetDocumentUrl { url: document_url });
        self.send(JsTask::SetPermissions { permissions });
        self.send(JsTask::SetViewport {
            width: viewport.0,
            height: viewport.1,
        });
        self.send(JsTask::SetLanguage {
            language: locale::preferred_language(),
        });
    }

    /// Drops the worker and clears every task, mirror, timer, and script wait
    /// entry.
    pub(super) fn teardown(&mut self) {
        *self = Self::default();
    }

    pub(super) fn has_runtime(&self) -> bool {
        self.processor.is_some()
    }

    pub(super) fn dom_ids(&self) -> &HashMap<usize, u64> {
        &self.dom_ids
    }

    /// Replaces the mirror mapping after a committed DOM snapshot.
    pub(super) fn replace_dom_ids(&mut self, dom_ids: HashMap<usize, u64>) {
        self.dom_ids = dom_ids;
    }

    /// JS-facing dom id of a live node in the committed tree.
    pub(super) fn js_dom_id_for_node(&self, node: &NodeRef<HtmlNodeType>) -> Option<u64> {
        self.dom_ids.get(&(Rc::as_ptr(node) as usize)).copied()
    }

    /// JS-facing dom id of a snapshot node id from the current layout tree.
    pub(super) fn js_dom_id_for_snapshot(
        &self,
        dom_refs: &[Weak<RefCell<TreeNode<HtmlNodeType>>>],
        dom_id: u32,
    ) -> Option<u64> {
        let node = dom_refs.get(dom_id as usize)?.upgrade()?;
        self.js_dom_id_for_node(&node)
    }

    pub(super) fn pending_tasks(&self) -> usize {
        self.pending_tasks
    }

    pub(super) fn timer_in_flight(&self) -> bool {
        self.in_flight_timer_version.is_some()
    }

    /// Whether no counted task or timer poke is in flight.
    pub(super) fn is_idle(&self) -> bool {
        self.pending_tasks == 0 && self.in_flight_timer_version.is_none()
    }

    /// Sends an ordered task to the JS worker and counts it as pending.
    /// Returns whether a worker was available.
    pub(super) fn send(&mut self, task: JsTask) -> bool {
        self.send_versioned(task).is_some()
    }

    /// Sends an ordered task and returns its sequence version, or `None` when
    /// no JS worker exists.
    pub(super) fn send_versioned(&mut self, task: JsTask) -> Option<u64> {
        let processor = self.processor.as_ref()?;
        let version = processor.send(task);
        self.pending_counted.insert(version);
        self.pending_tasks += 1;
        Some(version)
    }

    /// Queues a script task, holding it until layout completes when
    /// `layout_pending` is true. Returns whether the task was sent at once.
    pub(super) fn send_script(&mut self, task: JsTask, layout_pending: bool) -> bool {
        if !self.has_runtime() {
            return false;
        }
        if layout_pending {
            self.awaiting_layout.push(task);
            false
        } else {
            self.send(task)
        }
    }

    /// Sends every script task that was waiting for layout.
    pub(super) fn release_awaiting_scripts(&mut self) {
        for task in std::mem::take(&mut self.awaiting_layout) {
            self.send(task);
        }
    }

    /// Takes every completed JS task result, in thread order.
    pub(super) fn drain_results(&self) -> Vec<JsTaskResult> {
        let Some(processor) = self.processor.as_ref() else {
            return Vec::new();
        };
        let mut results = Vec::new();
        while let Some(result) = processor.try_receive() {
            results.push(result);
        }
        results
    }

    /// Applies the bookkeeping carried by one JS task result: pending count,
    /// deferred module evaluations, timer deadline, and module-script state.
    /// Returns whether the result belongs to a timer poke (which must not
    /// refresh the post-layout re-pass budget unless it changed the DOM).
    pub(super) fn accept_result_meta(&mut self, result: &JsTaskResult) -> bool {
        let is_timer_poke = self.in_flight_timer_version == Some(result.version);
        if self.pending_counted.remove(&result.version) {
            self.pending_tasks = self.pending_tasks.saturating_sub(1);
        }
        self.pending_module_scripts = result.pending_module_scripts;
        for &index in &result.ready_modules {
            self.deferred_script_results
                .insert(index, Some(JsTask::EvaluateModule { index }));
        }
        self.next_timer_due = result
            .next_timer_due_in_ms
            .map(|ms| Instant::now() + Duration::from_millis(ms));
        if let Some(in_flight) = self.in_flight_timer_version
            && result.version >= in_flight
        {
            // The newest timer poke has been processed (run or superseded),
            // so its snapshot can no longer race the write-back sync.
            self.in_flight_timer_version = None;
        }
        is_timer_poke
    }

    /// Marks the real DOM as diverged from the JS mirror.
    pub(super) fn mark_dom_dirty(&mut self) {
        self.dom_dirty = true;
    }

    /// Syncs the real DOM to the JS mirror once all ordered tasks are done and
    /// no timer poke is in flight. Returns whether `UpdateDom` was sent.
    pub(super) fn sync_mirror(&mut self, dom: &DomTree) -> bool {
        if !self.dom_dirty || self.pending_tasks != 0 || self.in_flight_timer_version.is_some() {
            return false;
        }
        if self.processor.is_none() {
            return false;
        }
        let snapshot = DomSnapshot::from_mirror(&dom.root, &self.dom_ids);
        self.send(JsTask::UpdateDom { snapshot });
        self.dom_dirty = false;
        true
    }

    /// Pokes the JS thread when a timer deadline is due. The poke is tracked
    /// by its own version, not by the ordered task counter.
    pub(super) fn run_due_js_timers(&mut self) -> bool {
        if self.dom_dirty || self.in_flight_timer_version.is_some() {
            // A write-back sync is owed, or a timer tick is already in flight.
            // Avoid queuing redundant timer pokes while the JS worker is busy.
            return false;
        }
        let Some(due) = self.next_timer_due else {
            return false;
        };
        if due > Instant::now() {
            return false;
        }
        let Some(processor) = self.processor.as_ref() else {
            return false;
        };
        let version = processor.send(JsTask::RunTimers);
        self.in_flight_timer_version = Some(version);
        true
    }

    /// Drains module fetch requests the blocked JS thread is waiting on.
    pub(super) fn take_module_requests(&self) -> Vec<JsModuleFetchRequest> {
        self.processor
            .as_ref()
            .map(JsProcessor::try_receive_module_requests)
            .unwrap_or_default()
    }

    /// Answers a blocking module fetch request.
    pub(super) fn provide_module_source(
        &mut self,
        request_id: u64,
        result: Result<String, String>,
    ) {
        if let Some(processor) = self.processor.as_ref() {
            processor.provide_module_source(request_id, result);
        }
    }

    pub(super) fn script_fetch_execution(&self, index: usize) -> Option<ClassicScriptExecution> {
        self.pending_script_fetches.get(&index).copied()
    }

    /// Marks a parser-blocking external script as fetching. Returns `false`
    /// when this index was already requested.
    pub(super) fn begin_blocking_script_fetch(&mut self, index: usize) -> bool {
        if let Entry::Vacant(entry) = self.pending_script_fetches.entry(index) {
            entry.insert(ClassicScriptExecution::Default);
            true
        } else {
            false
        }
    }

    /// Records an async or defer external script fetch.
    pub(super) fn track_script_fetch(&mut self, index: usize, execution: ClassicScriptExecution) {
        self.pending_script_fetches.insert(index, execution);
    }

    /// Clears the pending fetch entry for `index`, returning its execution
    /// mode when it was known.
    pub(super) fn finish_script_fetch(&mut self, index: usize) -> Option<ClassicScriptExecution> {
        self.pending_script_fetches.remove(&index)
    }

    /// Stores a deferred script result (`None` when its fetch failed).
    pub(super) fn defer_script_result(&mut self, index: usize, task: Option<JsTask>) {
        self.deferred_script_results.insert(index, task);
    }

    /// Takes the deferred result for `index`. `None` means the fetch has not
    /// reported back yet; `Some(None)` means it failed and can be skipped.
    pub(super) fn take_deferred_script_result(&mut self, index: usize) -> Option<Option<JsTask>> {
        self.deferred_script_results.remove(&index)
    }

    /// Script-related subresource work that still awaits a round trip.
    pub(super) fn has_pending_script_loads(&self) -> bool {
        !self.pending_script_fetches.is_empty() || self.pending_module_scripts
    }
}
