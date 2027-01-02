//! Worker runtime: a DOM-free JS runtime on its own thread.
//!
//! The worker owns a private `JSEngine` and a `WorkerHost` instead of the
//! page's `JsHost`. It connects to the owner through an implicit native port
//! pair: worker global `postMessage` writes to the owner endpoint, and the
//! owner's messages to the worker endpoint are dispatched on the worker
//! global (`onmessage` and `message` listeners).
//!
//! The event loop is a simple polling loop. It drains microtasks, runs due
//! timers, delivers global messages and adopted ports, then waits for the
//! next command or timer deadline. While idle it polls every few milliseconds
//! so messages posted by another thread reach the worker without an explicit
//! wake signal.

use super::JsWorkerRequest;
use super::TimerHost;
use super::common::is_function;
use super::web_apis::dom::dom_exception::{make_dom_exception_constructor, throw_dom_exception};
use super::web_apis::message_channel::{self, PortTable};
use super::web_apis::structured_clone::{self, PortTransfers};
use crate::engine::origin::Origin;
use base64::Engine as _;
use pixi_byte::value::jsobject::{JSObject, Property};
use pixi_byte::vm::VM;
use pixi_byte::{JSEngine, JSError, JSResult, JSValue};
use std::any::Any;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
#[cfg(test)]
use std::thread::ThreadId;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// Idle poll interval. Cross-thread messages are picked up on this cadence.
const IDLE_POLL: Duration = Duration::from_millis(3);

/// Synchronous script loader used by `importScripts` for `http(s)://` URLs.
pub(crate) type ScriptFetcher = Arc<dyn Fn(&str) -> Result<String, String> + Send + Sync>;

/// A command sent from the owner to the worker thread.
pub(crate) enum WorkerCommand {
    /// Evaluates a script on the worker global.
    #[cfg(test)]
    RunScript {
        source: String,
        label: Option<String>,
    },
    /// Stops the worker event loop and joins the thread.
    Terminate,
}

/// A status event sent from the worker thread back to the owner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum WorkerOutput {
    /// A script, timer, microtask, or listener threw an error.
    Error(String),
    /// The worker thread ended its event loop.
    Terminated,
}

/// A dynamic `import()` waiting for its module graph on a worker thread.
pub(crate) struct WorkerImportRequest {
    specifier: String,
    base: String,
    resolve: JSValue,
    reject: JSValue,
}

type ModuleCache = HashMap<String, Rc<RefCell<JSObject>>>;

/// Startup settings for a worker thread.
pub(crate) struct WorkerConfig {
    pub(crate) origin: String,
    pub(crate) name: String,
    pub(crate) base_url: String,
    pub(crate) script_fetcher: Option<ScriptFetcher>,
    pub(crate) module: bool,
    pub(crate) shared_port: Option<u64>,
}

/// State shared between the worker's JS natives and its event loop.
pub(crate) struct WorkerHost {
    pub(crate) origin: String,
    pub(crate) base_url: String,
    pub(crate) name: String,
    pub(crate) ports: PortTable,
    pub(crate) timers: TimerHost,
    pub(crate) worker_endpoint: u64,
    pub(crate) listeners: HashMap<String, Vec<JSValue>>,
    pub(crate) script_fetcher: Option<ScriptFetcher>,
    pub(crate) module: bool,
    pub(crate) worker_requests: Vec<JsWorkerRequest>,
    pub(crate) children: HashMap<u64, WorkerRuntime>,
    pub(crate) imports: Vec<WorkerImportRequest>,
    pub(crate) shared_port: Option<u64>,
    pub(crate) closed: bool,
    pub(crate) stop: Arc<AtomicBool>,
}

/// Handle to a running worker thread.
pub(crate) struct WorkerRuntime {
    commands: Sender<WorkerCommand>,
    outputs: Receiver<WorkerOutput>,
    stop: Arc<AtomicBool>,
    #[cfg(test)]
    owner_endpoint: u64,
    worker_endpoint: u64,
    #[cfg(test)]
    thread_id: ThreadId,
    join: Option<JoinHandle<()>>,
}

impl WorkerRuntime {
    /// Starts a worker thread and evaluates `source` as its first script.
    ///
    /// `owner_endpoint` is the endpoint the owner wraps to talk to the worker;
    /// `worker_endpoint` is the worker's implicit global port endpoint.
    #[cfg(test)]
    pub(crate) fn spawn(source: String, origin: String, name: String) -> Self {
        let (owner_endpoint, worker_endpoint) = message_channel::create_endpoint_pair();
        let base_url = origin.clone();
        Self::spawn_with_endpoints(
            source,
            WorkerConfig {
                origin,
                name,
                base_url,
                script_fetcher: None,
                module: false,
                shared_port: None,
            },
            owner_endpoint,
            worker_endpoint,
        )
        .expect("failed to spawn test worker thread")
    }

    /// Starts a worker thread on an existing endpoint pair.
    ///
    /// The page creates the pair so its Worker object already owns the owner
    /// endpoint before the script fetch completes.
    pub(crate) fn spawn_with_endpoints(
        source: String,
        config: WorkerConfig,
        owner_endpoint: u64,
        worker_endpoint: u64,
    ) -> Result<Self, String> {
        #[cfg(not(test))]
        let _ = owner_endpoint;
        let (command_tx, command_rx) = mpsc::channel();
        let (output_tx, output_rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let join = thread::Builder::new()
            .name(format!("orinium-worker-{}", config.name))
            .spawn(move || {
                worker_thread(
                    source,
                    config,
                    worker_endpoint,
                    command_rx,
                    output_tx,
                    thread_stop,
                );
            })
            .map_err(|error| format!("failed to spawn worker thread: {error}"))?;
        #[cfg(test)]
        let thread_id = join.thread().id();
        Ok(Self {
            commands: command_tx,
            outputs: output_rx,
            stop,
            #[cfg(test)]
            owner_endpoint,
            worker_endpoint,
            #[cfg(test)]
            thread_id,
            join: Some(join),
        })
    }

    /// Endpoint the owner adopts or wraps to post to the worker.
    #[cfg(test)]
    pub(crate) fn owner_endpoint(&self) -> u64 {
        self.owner_endpoint
    }

    /// Thread id of the worker thread.
    #[cfg(test)]
    pub(crate) fn thread_id(&self) -> ThreadId {
        self.thread_id
    }

    /// Queues a script to run on the worker thread.
    #[cfg(test)]
    pub(crate) fn run_script(&self, source: String, label: Option<String>) {
        let _ = self
            .commands
            .send(WorkerCommand::RunScript { source, label });
    }

    /// Returns one pending output without blocking.
    pub(crate) fn try_recv_output(&mut self) -> Option<WorkerOutput> {
        self.outputs.try_recv().ok()
    }

    /// Waits for an output up to `timeout`.
    #[cfg(test)]
    pub(crate) fn recv_output_timeout(&mut self, timeout: Duration) -> Option<WorkerOutput> {
        self.outputs.recv_timeout(timeout).ok()
    }

    /// Signals the worker to stop without waiting for the thread.
    pub(crate) fn terminate(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = self.commands.send(WorkerCommand::Terminate);
        // The worker thread also releases this endpoint when it exits. Release
        // is idempotent, and doing it here closes the endpoint immediately.
        message_channel::release_endpoint(self.worker_endpoint);
        // Detach the thread handle here. Thread reclamation is separate from
        // VM interruption so a running script or importScripts cannot block
        // the caller of terminate().
        self.join.take();
    }

    /// Waits for the worker thread to finish after termination was requested.
    #[allow(dead_code)]
    pub(crate) fn join(&mut self) {
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

impl Drop for WorkerRuntime {
    fn drop(&mut self) {
        self.terminate();
    }
}

fn with_worker_host<R>(vm: &VM, f: impl FnOnce(&WorkerHost) -> R) -> Option<R> {
    let host = vm.host.as_ref()?;
    let host_ref = host.borrow();
    let worker_host = (&*host_ref as &dyn Any).downcast_ref::<WorkerHost>()?;
    Some(f(worker_host))
}

fn with_worker_host_mut<R>(vm: &VM, f: impl FnOnce(&mut WorkerHost) -> R) -> Option<R> {
    let host = vm.host.as_ref()?;
    let mut host_ref = host.borrow_mut();
    let worker_host = (&mut *host_ref as &mut dyn Any).downcast_mut::<WorkerHost>()?;
    Some(f(worker_host))
}

fn worker_closed(vm: &VM) -> bool {
    with_worker_host(vm, |host| host.closed || host.stop.load(Ordering::Relaxed)).unwrap_or(true)
}

fn report_error(outputs: Option<&Sender<WorkerOutput>>, message: String) {
    log::warn!("worker error: {message}");
    if let Some(outputs) = outputs {
        let _ = outputs.send(WorkerOutput::Error(message));
    }
}

fn format_js_error(error: &JSError) -> String {
    match error {
        JSError::Thrown(value) => super::common::exception_message(value),
        other => other.to_string(),
    }
}

fn run_worker_script(
    engine: &mut JSEngine,
    source: &str,
    label: Option<String>,
    module: bool,
    base_url: &str,
    script_fetcher: Option<&ScriptFetcher>,
    modules: &mut ModuleCache,
    outputs: &Sender<WorkerOutput>,
) {
    let result = if module {
        url::Url::parse(base_url)
            .map_err(|_| format!("invalid worker URL {base_url}"))
            .and_then(|base| {
                evaluate_worker_module(
                    engine,
                    base_url,
                    Some(source),
                    &base,
                    script_fetcher,
                    modules,
                )
                .map(|_| ())
            })
    } else {
        engine
            .eval(source)
            .map(|_| ())
            .map_err(|error| format_js_error(&error))
    };
    if let Err(error) = result {
        if worker_closed(engine.vm()) {
            return;
        }
        let prefix = match &label {
            Some(label) => format!("worker script {label} failed"),
            None => "worker script failed".to_string(),
        };
        report_error(Some(outputs), format!("{prefix}: {error}"));
    }
    drain_jobs(engine.vm_mut(), Some(outputs));
}

/// Builds a worker engine with the DOM-free global API surface.
fn build_worker_engine(
    origin: String,
    base_url: String,
    name: String,
    worker_endpoint: u64,
    script_fetcher: Option<ScriptFetcher>,
    module: bool,
    shared_port: Option<u64>,
    stop: Arc<AtomicBool>,
) -> JSEngine {
    let host = WorkerHost {
        origin,
        base_url,
        name,
        ports: PortTable::default(),
        timers: TimerHost::default(),
        worker_endpoint,
        listeners: HashMap::new(),
        script_fetcher,
        module,
        worker_requests: Vec::new(),
        children: HashMap::new(),
        imports: Vec::new(),
        shared_port,
        closed: false,
        stop: Arc::clone(&stop),
    };
    let host: Rc<RefCell<dyn Any>> = Rc::new(RefCell::new(host));
    let mut engine = JSEngine::new();
    engine.set_host(host);
    engine.vm_mut().set_interrupt_flag(Some(stop));

    super::web_apis::console::install_console(&mut engine);
    super::runtime::microtasks::install_microtasks(&mut engine);
    super::web_apis::timers::install_timers(&mut engine);
    super::web_apis::message_channel::install_message_channel(&mut engine);
    super::web_apis::file::install_blob_apis(&mut engine);
    super::web_apis::url::install_url_apis(&mut engine);
    super::web_apis::encoding::install_encoding_apis(&mut engine);
    install_dom_exception(&mut engine);
    super::web_apis::structured_clone::install_structured_clone(&mut engine);
    super::web_apis::worker_api::install_worker_api(&mut engine);
    engine.global_mut().borrow_mut().set(
        "__pixi_dynamic_import__".to_string(),
        JSValue::from_native_function(worker_dynamic_import),
    );
    install_worker_globals(&mut engine);
    engine
}

fn install_dom_exception(engine: &mut JSEngine) {
    let constructor = make_dom_exception_constructor();
    engine.global_mut().borrow_mut().set(
        "DOMException".to_string(),
        JSValue::from_object(constructor),
    );
    let _ = engine.eval(
        "if (typeof DOMException === 'function' && typeof Error === 'function') {\n\
             Object.setPrototypeOf(DOMException.prototype, Error.prototype);\n\
         }",
    );
}

fn install_worker_globals(engine: &mut JSEngine) {
    let global_rc = Rc::clone(&engine.vm().global_object);
    let name = with_worker_host(engine.vm(), |host| host.name.clone()).unwrap_or_default();
    let mut global = engine.global_mut().borrow_mut();
    global.set(
        "self".to_string(),
        JSValue::from_object(Rc::clone(&global_rc)),
    );
    global.set(
        "globalThis".to_string(),
        JSValue::from_object(Rc::clone(&global_rc)),
    );
    global.set("name".to_string(), JSValue::from_string(name));
    global.set(
        "postMessage".to_string(),
        JSValue::from_native_function(worker_post_message),
    );
    global.set(
        "close".to_string(),
        JSValue::from_native_function(worker_close),
    );
    global.set(
        "importScripts".to_string(),
        JSValue::from_native_function(worker_import_scripts),
    );
    global.set(
        "addEventListener".to_string(),
        JSValue::from_native_function(worker_add_event_listener),
    );
    global.set(
        "removeEventListener".to_string(),
        JSValue::from_native_function(worker_remove_event_listener),
    );
    global.set(
        "dispatchEvent".to_string(),
        JSValue::from_native_function(worker_dispatch_event),
    );
    // Plain data properties so both `onmessage = fn` and `self.onmessage = fn`
    // work; the worker loop always delivers.
    global.set("onmessage".to_string(), JSValue::null());
    global.set("onmessageerror".to_string(), JSValue::null());
    global.set("onconnect".to_string(), JSValue::null());

    let mut constructor = JSObject::new();
    constructor.set(
        "__construct__".to_string(),
        JSValue::from_native_function(message_event_constructor),
    );
    constructor.set(
        "__call__".to_string(),
        JSValue::from_native_function(message_event_constructor),
    );
    global.set(
        "MessageEvent".to_string(),
        JSValue::from_object(Rc::new(RefCell::new(constructor))),
    );
}

fn worker_dynamic_import(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let mut strings = args
        .iter()
        .filter_map(|value| value.as_string().map(str::to_string));
    let specifier = strings.next().unwrap_or_default();
    let base = strings
        .next()
        .or_else(|| with_worker_host(vm, |host| host.base_url.clone()))
        .unwrap_or_default();
    let (promise, resolve, reject) = pixi_byte::builtins::promise::pending_promise(vm);
    if specifier.trim().is_empty() {
        let reason = JSValue::from_string("empty module specifier".to_string());
        let _ = vm.call(reject, JSValue::undefined(), vec![reason]);
        return Ok(promise);
    }
    let queued = with_worker_host_mut(vm, |host| {
        host.imports.push(WorkerImportRequest {
            specifier,
            base,
            resolve,
            reject,
        });
    })
    .is_some();
    if !queued {
        return Err(JSError::InternalError(
            "Worker host is not available".to_string(),
        ));
    }
    Ok(promise)
}

// ---------------------------------------------------------------------------
// Worker global messaging/events
// ---------------------------------------------------------------------------

fn worker_post_message(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    if worker_closed(vm) {
        return Ok(JSValue::undefined());
    }
    let Some(worker_endpoint) = with_worker_host(vm, |host| host.worker_endpoint) else {
        return Err(JSError::InternalError(
            "Worker endpoint is not available".to_string(),
        ));
    };
    let message = args.get(1).cloned().unwrap_or_else(JSValue::undefined);
    message_channel::post_message_to_peer(vm, worker_endpoint, &message, args.get(2))?;
    Ok(JSValue::undefined())
}

fn worker_import_scripts(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some((base_url, fetcher, module)) = with_worker_host(vm, |host| {
        (
            host.base_url.clone(),
            host.script_fetcher.clone(),
            host.module,
        )
    }) else {
        return Err(JSError::InternalError(
            "Worker host is not available".to_string(),
        ));
    };
    if module {
        return Err(throw_dom_exception(
            vm,
            "importScripts is not allowed in module workers.",
            "TypeError",
        ));
    }
    let base = url::Url::parse(&base_url).map_err(|_| {
        throw_dom_exception(
            vm,
            "Failed to load script: worker URL is invalid.",
            "NetworkError",
        )
    })?;
    for value in args.iter().skip(1) {
        if worker_closed(vm) {
            return Ok(JSValue::undefined());
        }
        let input = value.to_string();
        let resolved = url::Url::parse(&input)
            .or_else(|_| base.join(&input))
            .map_err(|_| {
                throw_dom_exception(
                    vm,
                    &format!("Failed to load script: invalid URL {input}"),
                    "SyntaxError",
                )
            })?;
        let source = load_worker_script(&resolved, &base, fetcher.as_deref())
            .map_err(|message| throw_dom_exception(vm, &message, "NetworkError"))?;
        if worker_closed(vm) {
            return Ok(JSValue::undefined());
        }
        let eval = vm.global_object.borrow().get("eval");
        vm.call(
            eval,
            JSValue::undefined(),
            vec![JSValue::from_string(source)],
        )?;
    }
    Ok(JSValue::undefined())
}

fn load_worker_script(
    url: &url::Url,
    base: &url::Url,
    fetcher: Option<&(dyn Fn(&str) -> Result<String, String> + Send + Sync)>,
) -> Result<String, String> {
    match url.scheme() {
        "blob" => {
            let initiator = Origin::from_url(base);
            if !super::web_apis::blob_url::blob_url_allows_origin(url.as_str(), &initiator) {
                return Err(format!("Failed to load script {url}: blob origin mismatch"));
            }
            super::web_apis::blob_url::resolve_blob_url(url.as_str())
                .map(|(data, _)| data)
                .ok_or_else(|| format!("Failed to load script: blob not found {url}"))
        }
        "data" => decode_data_url(url.as_str()),
        "http" | "https" => {
            if url.origin() != base.origin() {
                return Err(format!(
                    "Failed to load script {url}: cross-origin import is not allowed"
                ));
            }
            match fetcher {
                Some(fetcher) => fetcher(url.as_str()),
                None => Err(format!(
                    "Failed to load script {url}: no script loader is available"
                )),
            }
        }
        scheme => Err(format!(
            "Failed to load script {url}: unsupported scheme {scheme}"
        )),
    }
}

struct WorkerModuleSource {
    source: String,
    imports: Vec<(String, String)>,
    export_all: Vec<(String, String)>,
}

/// Loads, links, and evaluates a module worker script and its static imports.
fn evaluate_worker_module(
    engine: &mut JSEngine,
    entry_url: &str,
    entry_source: Option<&str>,
    base: &url::Url,
    fetcher: Option<&ScriptFetcher>,
    cache: &mut ModuleCache,
) -> Result<JSValue, String> {
    let mut sources: HashMap<String, WorkerModuleSource> = HashMap::new();
    let mut order = Vec::new();
    let mut visiting = HashSet::new();
    let mut visited = HashSet::new();
    collect_worker_module(
        entry_url,
        entry_source.map(str::to_string),
        base,
        fetcher,
        &mut sources,
        &mut order,
        &mut visiting,
        &mut visited,
    )?;
    let mut new_namespaces: ModuleCache = HashMap::new();
    for url in &order {
        if !cache.contains_key(url) {
            new_namespaces.insert(
                url.clone(),
                Rc::new(RefCell::new(JSObject::with_prototype(None))),
            );
        }
    }
    for url in order {
        if cache.contains_key(&url) {
            continue;
        }
        let module = sources
            .remove(&url)
            .ok_or_else(|| format!("module {url} was not loaded"))?;
        let mut imports = JSObject::with_prototype(None);
        for (specifier, dep_url) in &module.imports {
            let namespace = cache
                .get(dep_url)
                .or_else(|| new_namespaces.get(dep_url))
                .ok_or_else(|| format!("module {url} dependency {dep_url} is missing"))?;
            imports.set(
                specifier.clone(),
                JSValue::from_object(Rc::clone(namespace)),
            );
        }
        let namespace = new_namespaces
            .get(&url)
            .ok_or_else(|| format!("module {url} namespace is missing"))?
            .clone();
        eval_worker_module_source(engine, &module.source, &url, imports, Rc::clone(&namespace))?;
        let mut exports = namespace.borrow_mut();
        for (_, dep_url) in &module.export_all {
            let Some(other) = cache.get(dep_url).or_else(|| new_namespaces.get(dep_url)) else {
                continue;
            };
            if Rc::ptr_eq(other, &namespace) {
                continue;
            }
            let other = other.borrow();
            for name in other.keys() {
                if name != "default"
                    && !exports.has_own_property(&name)
                    && let Some(property) = other.get_property_descriptor(&name)
                {
                    exports.define_property(name, property);
                }
            }
        }
        for name in exports.keys() {
            if let Some(mut property) = exports.get_property_descriptor(&name) {
                property.configurable = false;
                property.writable = false;
                exports.define_property(name, property);
            }
        }
        exports.prevent_extensions();
    }
    let entry = cache
        .get(entry_url)
        .or_else(|| new_namespaces.get(entry_url))
        .cloned()
        .ok_or_else(|| format!("module {entry_url} namespace is missing"))?;
    cache.extend(new_namespaces);
    Ok(JSValue::from_object(entry))
}

#[allow(clippy::too_many_arguments)]
fn collect_worker_module(
    url: &str,
    provided: Option<String>,
    base: &url::Url,
    fetcher: Option<&ScriptFetcher>,
    sources: &mut HashMap<String, WorkerModuleSource>,
    order: &mut Vec<String>,
    visiting: &mut HashSet<String>,
    visited: &mut HashSet<String>,
) -> Result<(), String> {
    if visited.contains(url) || !visiting.insert(url.to_string()) {
        return Ok(());
    }
    let parsed = url::Url::parse(url).map_err(|_| format!("invalid module URL {url}"))?;
    let source = match provided {
        Some(source) => source,
        None => load_worker_script(&parsed, base, fetcher.map(|f| &**f))
            .map_err(|error| format!("module {url} failed to load: {error}"))?,
    };
    let dependencies = pixi_byte::module_dependencies(&source)
        .map_err(|error| format!("cannot parse module {url}: {error}"))?;
    let mut imports = Vec::new();
    for specifier in dependencies.imports {
        let resolved = resolve_worker_module(&parsed, &specifier, url)?;
        imports.push((specifier, resolved.clone()));
        collect_worker_module(
            &resolved, None, base, fetcher, sources, order, visiting, visited,
        )?;
    }
    let mut export_all = Vec::new();
    for specifier in dependencies.export_all {
        let resolved = resolve_worker_module(&parsed, &specifier, url)?;
        export_all.push((specifier, resolved.clone()));
        collect_worker_module(
            &resolved, None, base, fetcher, sources, order, visiting, visited,
        )?;
    }
    visiting.remove(url);
    visited.insert(url.to_string());
    sources.insert(
        url.to_string(),
        WorkerModuleSource {
            source,
            imports,
            export_all,
        },
    );
    order.push(url.to_string());
    Ok(())
}

fn resolve_worker_module(
    module_url: &url::Url,
    specifier: &str,
    importer: &str,
) -> Result<String, String> {
    module_url
        .join(specifier)
        .map(|url| url.to_string())
        .map_err(|error| format!("invalid module specifier {specifier} in {importer}: {error}"))
}

fn eval_worker_module_source(
    engine: &mut JSEngine,
    source: &str,
    url: &str,
    imports: JSObject,
    exports: Rc<RefCell<JSObject>>,
) -> Result<(), String> {
    let global = engine.global_mut().clone();
    let bindings = [
        ("__pixi_module_imports__", Rc::new(RefCell::new(imports))),
        ("__pixi_module_exports__", exports),
    ];
    let mut saved = Vec::new();
    let result = (|| {
        for (name, object) in bindings {
            let mut global_ref = global.borrow_mut();
            let previous = global_ref.get_property_descriptor(name);
            let mut slot = Property::data(JSValue::from_object(object));
            slot.enumerable = false;
            slot.writable = false;
            if !global_ref.define_property(name.into(), slot) {
                return Err(format!("cannot install module binding {name}"));
            }
            saved.push((name, previous));
        }
        engine
            .eval_module_at(source, Some(url))
            .map(|_| ())
            .map_err(|error| format!("module {url} failed: {}", format_js_error(&error)))
    })();
    for (name, previous) in saved {
        let mut global_ref = global.borrow_mut();
        if let Some(property) = previous {
            global_ref.define_property(name.into(), property);
        } else {
            global_ref.delete(name);
        }
    }
    result
}

fn decode_data_url(url: &str) -> Result<String, String> {
    let rest = url
        .strip_prefix("data:")
        .ok_or_else(|| "Not a data: URL".to_string())?;
    let (metadata, payload) = rest
        .split_once(',')
        .ok_or_else(|| "data: URL is missing the ',' delimiter".to_string())?;
    let bytes = if metadata.to_ascii_lowercase().contains(";base64") {
        let decoded = percent_decode_bytes(payload);
        let cleaned: Vec<u8> = decoded
            .into_iter()
            .filter(|byte| !byte.is_ascii_whitespace())
            .collect();
        base64::engine::general_purpose::STANDARD
            .decode(cleaned)
            .map_err(|error| format!("failed to decode data: URL: {error}"))?
    } else {
        percent_decode_bytes(payload)
    };
    Ok(String::from_utf8_lossy(&bytes).to_string())
}

fn percent_decode_bytes(input: &str) -> Vec<u8> {
    fn hex_value(byte: u8) -> Option<u8> {
        match byte {
            b'0'..=b'9' => Some(byte - b'0'),
            b'a'..=b'f' => Some(byte - b'a' + 10),
            b'A'..=b'F' => Some(byte - b'A' + 10),
            _ => None,
        }
    }
    let bytes = input.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && index + 2 < bytes.len()
            && let (Some(high), Some(low)) =
                (hex_value(bytes[index + 1]), hex_value(bytes[index + 2]))
        {
            output.push((high << 4) | low);
            index += 3;
            continue;
        }
        output.push(bytes[index]);
        index += 1;
    }
    output
}

fn worker_close(vm: &mut VM, _args: Vec<JSValue>) -> JSResult<JSValue> {
    let children = with_worker_host_mut(vm, |host| {
        host.closed = true;
        host.timers.entries.clear();
        host.listeners.clear();
        std::mem::take(&mut host.children)
    });
    if let Some(children) = children {
        for (_, mut runtime) in children {
            runtime.terminate();
        }
    }
    Ok(JSValue::undefined())
}

fn worker_add_event_listener(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let event_type = args.get(1).map(JSValue::to_string).unwrap_or_default();
    if event_type.is_empty() {
        return Ok(JSValue::undefined());
    }
    let Some(listener) = args.get(2).filter(|value| is_function(value)).cloned() else {
        return Ok(JSValue::undefined());
    };
    let _ = with_worker_host_mut(vm, |host| {
        host.listeners.entry(event_type).or_default().push(listener);
    });
    Ok(JSValue::undefined())
}

fn worker_remove_event_listener(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let event_type = args.get(1).map(JSValue::to_string).unwrap_or_default();
    let Some(listener) = args.get(2).cloned() else {
        return Ok(JSValue::undefined());
    };
    let _ = with_worker_host_mut(vm, |host| {
        if let Some(listeners) = host.listeners.get_mut(&event_type) {
            listeners.retain(|existing| !existing.strict_equals(&listener));
        }
    });
    Ok(JSValue::undefined())
}

fn worker_dispatch_event(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let event = args.get(1).cloned().unwrap_or_else(JSValue::undefined);
    let event_type = event
        .as_object()
        .map(|object| object.borrow().get("type").to_string())
        .unwrap_or_default();
    if event_type.is_empty() {
        return Ok(JSValue::from_bool(false));
    }
    dispatch_worker_callbacks(vm, &event_type, &event, None);
    Ok(JSValue::from_bool(true))
}

/// Reads the `onmessage` / `onmessageerror` handler from the worker global.
fn global_object_handler(vm: &VM, event_type: &str) -> JSValue {
    let key = match event_type {
        "message" => "onmessage",
        "messageerror" => "onmessageerror",
        "connect" => "onconnect",
        _ => return JSValue::undefined(),
    };
    vm.global_object.borrow().get(key)
}

fn message_event_constructor(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let event_type = args.get(1).map(JSValue::to_string).unwrap_or_default();
    let init = args.get(2).and_then(JSValue::as_object);
    let data = init
        .as_ref()
        .map(|object| object.borrow().get("data"))
        .unwrap_or_else(JSValue::undefined);
    let ports = match init.as_ref().map(|object| object.borrow().get("ports")) {
        Some(ports) if ports.as_object().is_some() => ports,
        _ => vm.array_from_values(Vec::new()),
    };
    let global = Rc::clone(&vm.global_object);
    Ok(make_worker_event(&event_type, data, ports, &global))
}

fn make_worker_event(
    event_type: &str,
    data: JSValue,
    ports: JSValue,
    global: &Rc<RefCell<JSObject>>,
) -> JSValue {
    let mut event = JSObject::new();
    event.set(
        "type".to_string(),
        JSValue::from_string(event_type.to_string()),
    );
    event.set("data".to_string(), data);
    event.set("ports".to_string(), ports);
    event.set(
        "target".to_string(),
        JSValue::from_object(Rc::clone(global)),
    );
    event.set(
        "currentTarget".to_string(),
        JSValue::from_object(Rc::clone(global)),
    );
    JSValue::from_object(Rc::new(RefCell::new(event)))
}

/// Calls the global `on<type>` handler, then listeners registered for `type`.
/// With `outputs: None` (direct `dispatchEvent`) failures only log.
fn dispatch_worker_callbacks(
    vm: &mut VM,
    event_type: &str,
    event: &JSValue,
    outputs: Option<&Sender<WorkerOutput>>,
) {
    let handler = global_object_handler(vm, event_type);
    let Some(listeners) = with_worker_host(vm, |host| {
        host.listeners.get(event_type).cloned().unwrap_or_default()
    }) else {
        return;
    };
    let this = JSValue::from_object(Rc::clone(&vm.global_object));
    let mut callbacks = Vec::new();
    if is_function(&handler) {
        callbacks.push(handler);
    }
    callbacks.extend(listeners);
    for callback in callbacks {
        if worker_closed(vm) {
            return;
        }
        if let Err(error) = vm.call(callback, this.clone(), vec![event.clone()]) {
            if worker_closed(vm) {
                return;
            }
            report_error(
                outputs,
                format!(
                    "worker {event_type} listener failed: {}",
                    format_js_error(&error)
                ),
            );
        }
        drain_jobs(vm, outputs);
    }
}

fn deliver_worker_messages(engine: &mut JSEngine, outputs: &Sender<WorkerOutput>) {
    let Some(worker_endpoint) = with_worker_host(engine.vm(), |host| host.worker_endpoint) else {
        return;
    };
    let messages = message_channel::drain_endpoint_inbox(worker_endpoint);
    for message in messages {
        if worker_closed(engine.vm()) {
            return;
        }
        let mut transfers = PortTransfers::default();
        let data = match structured_clone::deserialize_value_with_transfers(
            engine.vm_mut(),
            &message.data,
            &mut transfers,
        ) {
            Ok(data) => data,
            Err(error) => {
                for port_id in &message.ports {
                    message_channel::release_endpoint(*port_id);
                }
                report_error(
                    Some(outputs),
                    format!(
                        "worker message could not be deserialized: {}",
                        format_js_error(&error)
                    ),
                );
                continue;
            }
        };
        let mut event_ports = Vec::new();
        let mut failed = false;
        for port_id in &message.ports {
            if let Some(existing) = transfers.ports.get(port_id) {
                event_ports.push(existing.clone());
                continue;
            }
            match message_channel::adopt_port(engine.vm_mut(), *port_id) {
                Ok(wrapper) => {
                    transfers.ports.insert(*port_id, wrapper.clone());
                    event_ports.push(wrapper);
                }
                Err(error) => {
                    report_error(
                        Some(outputs),
                        format!(
                            "worker MessagePort transfer failed: {}",
                            format_js_error(&error)
                        ),
                    );
                    failed = true;
                    break;
                }
            }
        }
        if failed {
            continue;
        }
        let ports = engine.vm_mut().array_from_values(event_ports);
        let global = Rc::clone(&engine.vm().global_object);
        let event = make_worker_event("message", data, ports, &global);
        dispatch_worker_callbacks(engine.vm_mut(), "message", &event, Some(outputs));
    }
}

// ---------------------------------------------------------------------------
// Worker event loop
// ---------------------------------------------------------------------------

fn drain_jobs(vm: &mut VM, outputs: Option<&Sender<WorkerOutput>>) {
    if worker_closed(vm) {
        return;
    }
    for _ in 0..50 {
        match vm.run_jobs() {
            Ok(()) => {
                if !vm.has_pending_jobs() {
                    break;
                }
            }
            Err(error) => {
                if worker_closed(vm) {
                    break;
                }
                report_error(
                    outputs,
                    format!("worker microtask failed: {}", format_js_error(&error)),
                );
            }
        }
    }
}

fn run_due_timers(engine: &mut JSEngine, outputs: &Sender<WorkerOutput>) {
    const MAX_BUDGET: Duration = Duration::from_millis(4);
    let start = Instant::now();
    while start.elapsed() < MAX_BUDGET {
        let now = Instant::now();
        let next = with_worker_host_mut(engine.vm(), |host| {
            let mut index = 0;
            while index < host.timers.entries.len() {
                let timer = &mut host.timers.entries[index];
                if timer.deadline > now {
                    index += 1;
                    continue;
                }
                let callback = timer.callback.clone();
                let arguments = timer.arguments.clone();
                let interval = timer.interval;
                if let Some(interval) = interval {
                    timer.deadline = now + interval;
                }
                if interval.is_none() {
                    host.timers.entries.remove(index);
                }
                return Some((callback, arguments));
            }
            None
        })
        .flatten();
        let Some((callback, arguments)) = next else {
            break;
        };
        if let Err(error) = engine.call(callback, JSValue::undefined(), arguments) {
            if worker_closed(engine.vm()) {
                return;
            }
            report_error(
                Some(outputs),
                format!("worker timer callback failed: {}", format_js_error(&error)),
            );
        }
        drain_jobs(engine.vm_mut(), Some(outputs));
        if worker_closed(engine.vm()) {
            return;
        }
    }
}

fn poll_wait(vm: &VM) -> Duration {
    let next = with_worker_host(vm, |host| {
        host.timers.entries.iter().map(|timer| timer.deadline).min()
    })
    .flatten();
    match next {
        Some(deadline) => deadline
            .saturating_duration_since(Instant::now())
            .min(IDLE_POLL),
        None => IDLE_POLL,
    }
}

fn dispatch_shared_connect(engine: &mut JSEngine, outputs: &Sender<WorkerOutput>) {
    let Some(port_id) = with_worker_host(engine.vm(), |host| host.shared_port).flatten() else {
        return;
    };
    let port = match message_channel::adopt_port(engine.vm_mut(), port_id) {
        Ok(port) => port,
        Err(error) => {
            report_error(
                Some(outputs),
                format!(
                    "SharedWorker connect port failed: {}",
                    format_js_error(&error)
                ),
            );
            return;
        }
    };
    let ports = engine.vm_mut().array_from_values(vec![port]);
    let global = Rc::clone(&engine.vm().global_object);
    let event = make_worker_event("connect", JSValue::undefined(), ports, &global);
    dispatch_worker_callbacks(engine.vm_mut(), "connect", &event, Some(outputs));
    drain_jobs(engine.vm_mut(), Some(outputs));
}

fn process_worker_requests(engine: &mut JSEngine, outputs: &Sender<WorkerOutput>) {
    let requests = with_worker_host_mut(engine.vm(), |host| {
        std::mem::take(&mut host.worker_requests)
    })
    .unwrap_or_default();
    if requests.is_empty() {
        return;
    }
    let Some((base_url, fetcher)) = with_worker_host(engine.vm(), |host| {
        (host.base_url.clone(), host.script_fetcher.clone())
    }) else {
        return;
    };
    let base = url::Url::parse(&base_url).ok();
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
            } => {
                if worker_closed(engine.vm()) {
                    message_channel::release_endpoint(worker_id);
                    message_channel::release_endpoint(worker_endpoint);
                    continue;
                }
                let loaded = base
                    .as_ref()
                    .ok_or_else(|| "Worker URL is invalid".to_string())
                    .and_then(|base| {
                        let parsed = url::Url::parse(&url)
                            .map_err(|_| format!("Invalid worker script URL: {url}"))?;
                        load_worker_script(&parsed, base, fetcher.as_deref())
                            .map(|source| (source, parsed.to_string()))
                    });
                if worker_closed(engine.vm()) {
                    message_channel::release_endpoint(worker_id);
                    message_channel::release_endpoint(worker_endpoint);
                    continue;
                }
                match loaded {
                    Ok((source, script_url)) => {
                        match WorkerRuntime::spawn_with_endpoints(
                            source,
                            WorkerConfig {
                                origin,
                                name,
                                base_url: script_url,
                                script_fetcher: fetcher.clone(),
                                module,
                                shared_port,
                            },
                            worker_id,
                            worker_endpoint,
                        ) {
                            Ok(runtime) => {
                                with_worker_host_mut(engine.vm(), |host| {
                                    host.children.insert(worker_id, runtime);
                                });
                            }
                            Err(message) => {
                                message_channel::release_endpoint(worker_id);
                                message_channel::release_endpoint(worker_endpoint);
                                super::web_apis::worker_api::dispatch_worker_error(
                                    engine.vm_mut(),
                                    worker_id,
                                    &format!("Failed to start worker thread: {message}"),
                                );
                                drain_jobs(engine.vm_mut(), Some(outputs));
                            }
                        }
                    }
                    Err(message) => {
                        message_channel::release_endpoint(worker_id);
                        message_channel::release_endpoint(worker_endpoint);
                        super::web_apis::worker_api::dispatch_worker_error(
                            engine.vm_mut(),
                            worker_id,
                            &message,
                        );
                        drain_jobs(engine.vm_mut(), Some(outputs));
                    }
                }
            }
            JsWorkerRequest::Terminate { worker_id } => {
                let runtime =
                    with_worker_host_mut(engine.vm(), |host| host.children.remove(&worker_id))
                        .flatten();
                if let Some(mut runtime) = runtime {
                    runtime.terminate();
                }
            }
        }
    }
}

fn poll_child_workers(engine: &mut JSEngine, outputs: &Sender<WorkerOutput>) {
    let (errors, terminated) = with_worker_host_mut(engine.vm(), |host| {
        let mut errors = Vec::new();
        let mut terminated = Vec::new();
        for (&worker_id, runtime) in host.children.iter_mut() {
            while let Some(output) = runtime.try_recv_output() {
                match output {
                    WorkerOutput::Error(message) => errors.push((worker_id, message)),
                    WorkerOutput::Terminated => terminated.push(worker_id),
                }
            }
        }
        (errors, terminated)
    })
    .unwrap_or_default();
    for (worker_id, message) in errors {
        super::web_apis::worker_api::dispatch_worker_error(engine.vm_mut(), worker_id, &message);
        drain_jobs(engine.vm_mut(), Some(outputs));
    }
    if !terminated.is_empty() {
        let finished = with_worker_host_mut(engine.vm(), |host| {
            terminated
                .iter()
                .filter_map(|worker_id| host.children.remove(worker_id))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
        drop(finished);
    }
}

fn process_worker_imports(
    engine: &mut JSEngine,
    outputs: &Sender<WorkerOutput>,
    modules: &mut ModuleCache,
) {
    let requests = with_worker_host_mut(engine.vm(), |host| std::mem::take(&mut host.imports))
        .unwrap_or_default();
    if requests.is_empty() {
        return;
    }
    let Some((base_url, fetcher)) = with_worker_host(engine.vm(), |host| {
        (host.base_url.clone(), host.script_fetcher.clone())
    }) else {
        return;
    };
    let worker_base = match url::Url::parse(&base_url) {
        Ok(base) => base,
        Err(error) => {
            let reason = format!("invalid worker URL {base_url}: {error}");
            for request in requests {
                settle_worker_import(engine, request, Err(reason.clone()), outputs);
            }
            return;
        }
    };
    for request in requests {
        let importer = url::Url::parse(&request.base).unwrap_or_else(|_| worker_base.clone());
        let result = importer
            .join(&request.specifier)
            .map_err(|error| {
                format!(
                    "invalid module specifier {} in {}: {error}",
                    request.specifier, request.base
                )
            })
            .and_then(|resolved| {
                evaluate_worker_module(
                    engine,
                    resolved.as_str(),
                    None,
                    &worker_base,
                    fetcher.as_ref(),
                    modules,
                )
            });
        settle_worker_import(engine, request, result, outputs);
    }
}

fn settle_worker_import(
    engine: &mut JSEngine,
    request: WorkerImportRequest,
    result: Result<JSValue, String>,
    outputs: &Sender<WorkerOutput>,
) {
    let (callback, value) = match result {
        Ok(value) => (request.resolve, value),
        Err(reason) => {
            let ctor = engine.global_mut().borrow().get("TypeError");
            let message = JSValue::from_string(reason);
            let error = engine
                .call(ctor, JSValue::undefined(), vec![message.clone()])
                .unwrap_or(message);
            (request.reject, error)
        }
    };
    if let Err(error) = engine.call(callback, JSValue::undefined(), vec![value]) {
        if worker_closed(engine.vm()) {
            return;
        }
        report_error(
            Some(outputs),
            format!("worker import callback failed: {}", format_js_error(&error)),
        );
    }
    drain_jobs(engine.vm_mut(), Some(outputs));
}

fn pump_worker_tasks(
    engine: &mut JSEngine,
    outputs: &Sender<WorkerOutput>,
    modules: &mut ModuleCache,
) {
    drain_jobs(engine.vm_mut(), Some(outputs));
    run_due_timers(engine, outputs);
    if worker_closed(engine.vm()) {
        return;
    }
    deliver_worker_messages(engine, outputs);
    if worker_closed(engine.vm()) {
        return;
    }
    process_worker_imports(engine, outputs, modules);
    process_worker_requests(engine, outputs);
    poll_child_workers(engine, outputs);
    message_channel::run_pending_deliveries(engine.vm_mut());
    drain_jobs(engine.vm_mut(), Some(outputs));
}

fn worker_thread(
    source: String,
    config: WorkerConfig,
    worker_endpoint: u64,
    commands: Receiver<WorkerCommand>,
    outputs: Sender<WorkerOutput>,
    stop: Arc<AtomicBool>,
) {
    let WorkerConfig {
        origin,
        name,
        base_url,
        script_fetcher,
        module,
        shared_port,
    } = config;
    let mut engine = build_worker_engine(
        origin,
        base_url.clone(),
        name,
        worker_endpoint,
        script_fetcher.clone(),
        module,
        shared_port,
        Arc::clone(&stop),
    );
    let mut modules = ModuleCache::new();
    run_worker_script(
        &mut engine,
        &source,
        None,
        module,
        &base_url,
        script_fetcher.as_ref(),
        &mut modules,
        &outputs,
    );
    if !worker_closed(engine.vm()) {
        dispatch_shared_connect(&mut engine, &outputs);
    }

    while !worker_closed(engine.vm()) {
        pump_worker_tasks(&mut engine, &outputs, &mut modules);
        if worker_closed(engine.vm()) {
            break;
        }
        match commands.recv_timeout(poll_wait(engine.vm())) {
            #[cfg(test)]
            Ok(WorkerCommand::RunScript { source, label }) => {
                run_worker_script(
                    &mut engine,
                    &source,
                    label,
                    module,
                    &base_url,
                    script_fetcher.as_ref(),
                    &mut modules,
                    &outputs,
                );
            }
            Ok(WorkerCommand::Terminate) => break,
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    message_channel::release_endpoint(worker_endpoint);
    let _ = outputs.send(WorkerOutput::Terminated);
}
