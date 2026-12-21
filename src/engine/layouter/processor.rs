//! A processor that runs the layout builder on a background thread.
//!
//! `build_layout_and_info_*` is expensive (CSS cascade, text measurement,
//! layout-tree construction), so it is offloaded to a background thread to
//! keep the UI thread responsive. The builder walks a `Send` [`DomSnapshot`],
//! so the snapshot is the only input that needs to be handed to the thread.
//!
//! Per-frame lightweight layout (`LayoutEngine::layout`) still runs on the UI
//! thread as before. This processor only handles the heavier tree build.
//!
//! Tasks are coalesced: each task carries a monotonic sequence number, and the
//! thread skips a task as soon as a newer one has been queued. The newest task
//! always captures the latest DOM/styles/images, so the skipped build's work
//! would be wasted anyway.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use ui_layout::LayoutNode;

use super::builder::{InheritedCss, build_layout_and_info_from_snapshot_with_viewport};
use super::css_resolver::{MediaEnvironment, ResolvedStyles};
use super::dom_snapshot::{DomSnapshot, NodeId};
use super::match_cache::SelectorMatchCache;
use super::types::InfoNode;
use crate::engine::background_worker::BackgroundWorker;
use crate::engine::bridge::audio::AudioSinkFactory;
use crate::engine::bridge::text::TextMeasurer;
use crate::engine::css::matcher::ElementChain;
use crate::engine::html::ScriptingMode;
use crate::engine::layouter::css_resolver::RuleSet;
use crate::engine::layouter::types::ColorScheme;
use crate::engine::layouter::types::InteractionState;
use crate::engine::renderer_model::Image;
use crate::engine::ui::custom_node::CustomNode;
use crate::engine::ui::registry::DomWriteBack;
use crate::{perf_scope, profile_log};

/// The complete set of inputs the builder needs to run on the background thread.
pub struct LayoutTask {
    pub snapshot: Arc<DomSnapshot>,
    pub root: NodeId,
    pub resolved_styles: Arc<ResolvedStyles>,
    pub media_environment: MediaEnvironment,
    pub measurer: Arc<dyn TextMeasurer>,
    pub audio_sinks: Arc<dyn AudioSinkFactory>,
    pub system_color_scheme: ColorScheme,
    pub scripting_mode: ScriptingMode,
    pub images: HashMap<String, Image>,
    pub audio: HashMap<String, Arc<[u8]>>,
    pub parent: InheritedCss,
    pub chain: ElementChain,
    pub write_back_sender: Option<DomWriteBack>,
    /// Monotonic version of `resolved_styles` at task creation time. Assigned
    /// by the UI thread; see [`LayoutProcessor`] for how it drives the
    /// [`RuleSet`] cache.
    pub styles_version: u64,
    /// Monotonic version of the DOM snapshot handed to the task. Selector match
    /// results are only reused across tasks with the same version.
    pub dom_version: u64,
    /// Monotonic sequence number used to coalesce stale tasks. Assigned by
    /// [`LayoutProcessor::send`], ignore when constructing a task.
    pub version: u64,
    /// Pointer interaction state (hover/active) for CSS pseudo-class matching.
    pub interaction: Arc<InteractionState>,
    /// Monotonic version of `interaction`; selector match results depend on it.
    pub interaction_version: u64,
    /// Existing custom node instances keyed by snapshot DOM node id, reused
    /// across relayouts to preserve component-local UI state.
    pub existing_custom_nodes: HashMap<u32, Arc<dyn CustomNode>>,
    /// Per-element animated style overrides applied on top of cascaded/base styles.
    pub animated_overrides: crate::engine::animation::AnimatedOverrides,
}

/// Per-worker caches reused across layout tasks.
///
/// The rule set and the selector match results are both derived from the
/// resolved styles and the DOM snapshot, so they stay valid until the UI
/// thread reports a newer [`LayoutTask::styles_version`] or
/// [`LayoutTask::dom_version`].
struct WorkerCache {
    /// Styles version the cached rule set was built from.
    styles_version: u64,
    /// Media environment the cached rule set was built against.
    media_environment: MediaEnvironment,
    /// The cached rule set; valid only when `have_rule_set` is set.
    rule_set: RuleSet,
    /// Whether `rule_set` has been populated at least once.
    have_rule_set: bool,
    /// Memoized selector match results for the current rule set and DOM.
    match_cache: SelectorMatchCache,
    /// DOM version the match cache entries are valid for.
    match_cache_dom_version: u64,
    /// Interaction version the match cache entries are valid for.
    match_cache_interaction_version: u64,
}

impl Default for WorkerCache {
    fn default() -> Self {
        Self {
            styles_version: 0,
            media_environment: MediaEnvironment::new((0.0, 0.0), ColorScheme::Light),
            rule_set: RuleSet::default(),
            have_rule_set: false,
            match_cache: SelectorMatchCache::new(),
            match_cache_dom_version: 0,
            match_cache_interaction_version: 0,
        }
    }
}

/// The layout the builder finished on the background thread.
pub struct LayoutResult {
    pub layout: LayoutNode,
    pub info: InfoNode,
    /// Per-element animation inputs collected during style build.
    pub animation_inputs: crate::engine::animation::AnimationInputs,
    /// Sequence number of the task that produced this result.
    pub version: u64,
}

enum LayoutCommand {
    Build(LayoutTask),
}

/// A pointer wrapper that transfers a [`LayoutResult`] across a channel.
///
/// `LayoutNode` contains ui_layout's `Box<dyn CustomLayouter>`, which is not
/// `Send`. The result is therefore leaked onto the heap with `Box::into_raw`
/// and sent as a pointer; the receiving side rebuilds it with `Box::from_raw`
/// as the single owner.
///
/// Safety is guaranteed by the command/response protocol:
/// - The `Box` is allocated by the thread and leaked with `into_raw`.
/// - The raw pointer is transferred through an `mpsc` channel (which
///   establishes a happens-before relationship between send and receive).
/// - The receiving (UI) thread rebuilds the `Box` exactly once, so there is
///   exactly one owner at any point in time.
///
/// This holds only because producer and consumer are threads of one process
/// sharing an address space. The `unsafe impl Send` below asserts addressable
/// memory, not that the payload is meaningful anywhere else, so a
/// `LayoutResult` must never be written to a socket, a file or shared memory.
/// Moving layout across a process boundary requires a `Serialize`/
/// `Deserialize` representation of the tree instead of this pointer, and the
/// `CustomLayouter` callbacks it holds would have to be addressed by id
/// rather than by vtable.
struct SendableResult(*mut LayoutResult);

// SAFETY: the pointed-to `Box` is accessed only by the receiving side after
// the channel delivers it; no other thread touches it.
unsafe impl Send for SendableResult {}

/// A processor that accepts a [`DomSnapshot`] and returns the layout result
/// produced by the thread.
pub struct LayoutProcessor {
    worker: BackgroundWorker<LayoutCommand, Option<SendableResult>>,
    /// Latest task sequence number; shared with the thread so it can detect
    /// and skip superseded tasks.
    latest: Arc<AtomicU64>,
}

impl std::fmt::Debug for LayoutProcessor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("LayoutProcessor")
    }
}

impl Default for LayoutProcessor {
    fn default() -> Self {
        Self::new()
    }
}

impl LayoutProcessor {
    pub fn new() -> Self {
        let latest = Arc::new(AtomicU64::new(0));
        let latest_clone = Arc::clone(&latest);
        let cache = Arc::new(Mutex::new(WorkerCache::default()));

        let worker = BackgroundWorker::new(1, move |cmd: LayoutCommand| {
            match cmd {
                LayoutCommand::Build(task) => {
                    // A newer task queued after this one supersedes it: the
                    // newest task's snapshot/styles/images include every
                    // change made up to that point, so skip the build.
                    if task.version < latest_clone.load(Ordering::SeqCst) {
                        return None;
                    }
                    let _version = task.version;
                    perf_scope!(worker_total);

                    let mut cache = cache.lock().expect("layout worker cache poisoned");
                    let media_environment_changed =
                        cache.media_environment != task.media_environment;
                    let cache_hit = cache.have_rule_set
                        && cache.styles_version == task.styles_version
                        && !media_environment_changed;

                    #[cfg(any(feature = "profile", debug_assertions))]
                    let ruleset_build_time;
                    if cache_hit {
                        #[cfg(any(feature = "profile", debug_assertions))]
                        {
                            ruleset_build_time = std::time::Duration::ZERO;
                        }
                    } else {
                        perf_scope!(ruleset_build);
                        let selectors_preserved = cache.have_rule_set
                            && cache.rule_set.update_from_declarations(
                                &task.resolved_styles,
                                &task.media_environment,
                                media_environment_changed,
                            );
                        if !cache.have_rule_set {
                            cache.rule_set = RuleSet::from_declarations(
                                &task.resolved_styles,
                                &task.media_environment,
                            );
                        }
                        #[cfg(any(feature = "profile", debug_assertions))]
                        {
                            ruleset_build_time = ruleset_build.elapsed();
                        }
                        cache.styles_version = task.styles_version;
                        cache.media_environment = task.media_environment;
                        cache.have_rule_set = true;
                        // Cached matches are keyed by selector allocation and
                        // node id; clear them only when selectors were rebuilt.
                        if !selectors_preserved {
                            cache.match_cache.clear();
                        }
                    }

                    // Selector match results also embed the DOM (ancestors,
                    // siblings, :checked, …), so a new snapshot invalidates
                    // them even when the rule set is unchanged. Interaction state
                    // affects :hover/:active matching, so it must invalidate too.
                    if cache.match_cache_dom_version != task.dom_version
                        || cache.match_cache_interaction_version != task.interaction_version
                    {
                        cache.match_cache.clear();
                        cache.match_cache_dom_version = task.dom_version;
                        cache.match_cache_interaction_version = task.interaction_version;
                    }

                    let WorkerCache {
                        rule_set,
                        match_cache,
                        ..
                    } = &mut *cache;
                    let (layout, info, animation_inputs) =
                        build_layout_and_info_from_snapshot_with_viewport(
                            &task.snapshot,
                            task.root,
                            rule_set,
                            task.measurer,
                            task.audio_sinks,
                            task.parent,
                            task.chain,
                            task.system_color_scheme,
                            task.scripting_mode,
                            &task.images,
                            &task.audio,
                            task.write_back_sender,
                            Some(match_cache),
                            &task.interaction,
                            &task.existing_custom_nodes,
                            &task.animated_overrides,
                            task.media_environment.viewport(),
                        );
                    let result = LayoutResult {
                        layout,
                        info,
                        animation_inputs,
                        version: task.version,
                    };

                    profile_log!(
                        target: "LayoutRun",
                        log::Level::Info,
                        "[LayoutRun] build: total {:?} | ruleset_build: {:?} | cache_hit: {} | {} | selector_match_cache: {}/{} (skips {})",
                        worker_total.elapsed(),
                        ruleset_build_time,
                        cache_hit,
                        cache.match_cache.stats(),
                        cache.match_cache.len(),
                        cache.match_cache.capacity(),
                        cache.match_cache.stats().skips,
                    );
                    Some(SendableResult(Box::into_raw(Box::new(result))))
                }
            }
        });

        Self { worker, latest }
    }

    /// Sends a layout task to the thread.
    ///
    /// The task is stamped with a fresh sequence number; tasks that fall behind
    /// the newest one are skipped by the thread.
    pub fn send(&self, task: LayoutTask) -> u64 {
        let mut task = task;
        task.version = self.latest.fetch_add(1, Ordering::SeqCst) + 1;
        let version = task.version;
        self.worker.send(LayoutCommand::Build(task));
        version
    }

    /// Returns a completed layout result, or `None` if none is ready yet.
    pub fn try_receive(&self) -> Option<LayoutResult> {
        let inner = self.worker.try_receive()?;
        let SendableResult(ptr) = inner?;
        // SAFETY: `ptr` was produced by the thread with `Box::into_raw` and
        // has been delivered over the channel. We are the sole owner here.
        let boxed = unsafe { Box::from_raw(ptr) };
        Some(*boxed)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use super::*;
    use crate::engine::bridge::audio::NullAudioSinkFactory;
    use crate::engine::bridge::text::FallbackTextMeasurer;
    use crate::engine::html::parser::Parser as HtmlParser;
    use crate::engine::layouter::types::NodeKind;
    use crate::engine::ui::custom_node::CustomNode;
    use crate::engine::ui::input_text_types::InputTextEvent;

    fn sample_task(write_back_sender: Option<DomWriteBack>) -> LayoutTask {
        let html = "<html><body><p>hello</p><input value='a'></body></html>";
        let dom = HtmlParser::new(html).parse();
        let (snapshot, _dom_refs) = DomSnapshot::from_tree(&dom.root);
        let root = snapshot.roots()[0];
        LayoutTask {
            snapshot: Arc::new(snapshot),
            root,
            resolved_styles: Arc::new(ResolvedStyles::default()),
            media_environment: MediaEnvironment::new((0.0, 0.0), ColorScheme::Light),
            measurer: Arc::new(FallbackTextMeasurer),
            audio_sinks: Arc::new(NullAudioSinkFactory),
            system_color_scheme: ColorScheme::Light,
            scripting_mode: ScriptingMode::default(),
            images: HashMap::new(),
            audio: HashMap::new(),
            parent: InheritedCss::default(),
            chain: ElementChain::default(),
            write_back_sender,
            styles_version: 0,
            dom_version: 0,
            version: 0,
            interaction: Arc::new(InteractionState::default()),
            interaction_version: 0,
            existing_custom_nodes: HashMap::new(),
            animated_overrides: HashMap::new(),
        }
    }

    fn wait_for_result(processor: &LayoutProcessor) -> LayoutResult {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(result) = processor.try_receive() {
                return result;
            }
            assert!(
                Instant::now() < deadline,
                "layout result did not arrive before the timeout"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn find_custom<'i>(info: &'i InfoNode, role: &str) -> Option<&'i dyn CustomNode> {
        if let NodeKind::Custom { node, .. } = &info.kind
            && node.role() == Some(role)
        {
            return Some(&**node);
        }
        info.children.iter().find_map(|c| find_custom(c, role))
    }

    #[test]
    fn layout_task_round_trips_through_background_thread() {
        let processor = LayoutProcessor::new();
        let requested_version = processor.send(sample_task(None));

        let result = wait_for_result(&processor);
        assert_eq!(result.version, requested_version);
        assert!(
            !result.info.children.is_empty(),
            "the built layout must not be empty"
        );
    }

    #[test]
    fn input_edits_are_reported_through_write_back_channel() {
        let (tx, rx) = mpsc::channel::<(u32, crate::engine::ui::registry::DomWrite)>();
        let processor = LayoutProcessor::new();
        processor.send(sample_task(Some(tx)));

        let result = wait_for_result(&processor);
        let input = find_custom(&result.info, "textbox")
            .expect("input component must exist in the Info tree");

        input.handle_text_input(InputTextEvent::Insert("hello".into()));

        let (node_id, write) = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("write-back was never sent");
        assert!(node_id > 0, "input node id is invalid");
        assert_eq!(
            write,
            crate::engine::ui::registry::DomWrite::Value("ahello".into())
        );
    }
}
