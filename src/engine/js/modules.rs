//! Per-document module map. Only URLs, sources and fetch responses cross
//! the JS thread boundary. Namespace objects and promise callbacks stay here.
use super::{
    JsDynamicScriptSource, JsFetchCapability, JsFetchRequest, JsFetchResponse, JsRuntime,
    JsTraceKind, trace, with_host_mut,
};
use pixi_byte::builtins::promise::pending_promise;
use pixi_byte::value::jsobject::{JSObject, Property};
use pixi_byte::{JSEngine, JSError, JSResult, JSValue, vm::VM};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use url::Url;

type Namespace = Rc<RefCell<JSObject>>;

#[derive(Clone, PartialEq, Eq, Hash)]
enum Key {
    External(Url),
    // Two inline scripts with the same base URL still have distinct scopes.
    Inline(u64),
}

struct Dependency {
    specifier: String,
    key: Key,
    export_all: bool,
}

struct Source {
    base: Url,
    text: String,
    dependencies: Vec<Dependency>,
}

enum Entry {
    Fetching,
    Parsed(Source, Namespace),
    Evaluated(Namespace),
    Failed(String),
}

enum Target {
    Script {
        node_id: Option<u64>,
        deferred: Option<usize>,
    },
    Import(JsFetchCapability),
}

struct Root {
    key: Key,
    target: Target,
}

pub(super) struct DynamicImport {
    base: String,
    specifier: String,
    capability: JsFetchCapability,
}

#[derive(Default)]
pub(super) struct ModuleLoader {
    import_map: super::import_map::ImportMap,
    entries: HashMap<Key, Entry>,
    pub(super) requests: HashMap<u64, Url>,
    pending: Vec<Root>,
    deferred: HashMap<usize, Root>,
    next_inline: u64,
    changed: bool,
}

pub(super) fn install(engine: &mut JSEngine) {
    let mut importer = Property::read_only(JSValue::from_native_function(dynamic_import));
    importer.enumerable = false;
    engine
        .global_mut()
        .borrow_mut()
        .define_property("__pixi_dynamic_import__".into(), importer);
}

fn dynamic_import(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    // Native calls have the receiver in slot zero. PixiByte appends the
    // referring module's URL after the import arguments.
    let specifier = args.get(1).map(JSValue::to_string).unwrap_or_default();
    let (promise, resolve, reject) = pending_promise(vm);
    with_host_mut(vm, |host| {
        let base = args
            .last()
            .filter(|value| args.len() >= 3 && value.is_string())
            .map(JSValue::to_string)
            .or_else(|| host.active_script_url.clone())
            .unwrap_or_else(|| host.document_url.to_string());
        host.dynamic_imports.push(DynamicImport {
            base,
            specifier,
            capability: JsFetchCapability { resolve, reject },
        });
    })
    .ok_or_else(|| JSError::InternalError("Module host is unavailable".into()))?;
    Ok(promise)
}

impl ModuleLoader {
    /// Postorder traversal with an explicit stack. Marking on entry prevents
    /// cycles and diamonds from scheduling a module twice.
    fn order(&self, root: &Key) -> Option<Result<Vec<Key>, String>> {
        let mut stack = vec![(root, false)];
        let mut seen = HashSet::new();
        let mut order = Vec::new();
        let mut waiting = false;
        while let Some((key, visited)) = stack.pop() {
            if visited {
                order.push(key.clone());
                continue;
            }
            if !seen.insert(key) {
                continue;
            }
            match &self.entries[key] {
                Entry::Fetching => waiting = true,
                Entry::Failed(reason) => return Some(Err(reason.clone())),
                Entry::Evaluated(_) => {}
                Entry::Parsed(source, _) => {
                    stack.push((key, true));
                    stack.extend(
                        source
                            .dependencies
                            .iter()
                            .rev()
                            .map(|dep| (&dep.key, false)),
                    );
                }
            }
        }
        (!waiting).then_some(Ok(order))
    }

    fn namespace(&self, key: &Key) -> Namespace {
        match &self.entries[key] {
            Entry::Parsed(_, namespace) | Entry::Evaluated(namespace) => namespace.clone(),
            _ => unreachable!("a module must be linked before evaluation"),
        }
    }
}

impl JsRuntime {
    pub(super) fn register_import_map(&mut self, source: &str, base: &Url) {
        if let Err(error) = self.modules.import_map.register(source, base) {
            log::warn!("Invalid import map at {base}: {error}");
        }
    }

    pub(super) fn queue_module(
        &mut self,
        source: JsDynamicScriptSource,
        base: Url,
        node_id: Option<u64>,
        deferred: Option<usize>,
    ) {
        let mut inline_key = || {
            self.modules.next_inline += 1;
            Key::Inline(self.modules.next_inline)
        };
        let key = match source {
            JsDynamicScriptSource::Inline(text) => {
                let key = inline_key();
                self.parse_module(key.clone(), base, text);
                key
            }
            JsDynamicScriptSource::External(src) => match base.join(&src) {
                Ok(url) => self.request_module(url),
                Err(err) => {
                    let key = inline_key();
                    self.modules
                        .entries
                        .insert(key.clone(), Entry::Failed(err.to_string()));
                    key
                }
            },
        };
        self.modules.pending.push(Root {
            key,
            target: Target::Script { node_id, deferred },
        });
        self.modules.changed = true;
    }

    fn request_module(&mut self, url: Url) -> Key {
        let key = Key::External(url.clone());
        if self.modules.entries.contains_key(&key) {
            return key;
        }
        let id = with_host_mut(self.engine.vm(), |host| {
            host.fetch.next_id += 1;
            let id = host.fetch.next_id;
            host.fetch.requests.push(JsFetchRequest {
                id,
                url: url.to_string(),
                method: "GET".into(),
                headers: vec![],
                body: vec![],
                use_cookies: true,
            });
            id
        })
        .expect("the JS runtime installs its host before loading scripts");
        self.modules.requests.insert(id, url);
        self.modules.entries.insert(key.clone(), Entry::Fetching);
        key
    }

    pub(super) fn module_failed(&mut self, url: Url, reason: String) {
        self.modules
            .entries
            .insert(Key::External(url), Entry::Failed(reason));
        self.modules.changed = true;
    }

    pub(super) fn module_response(&mut self, url: Url, response: JsFetchResponse) {
        let mime = response
            .headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("content-type"))
            .and_then(|(_, value)| value.split(';').next())
            .unwrap_or_default()
            .trim();
        if !(200..300).contains(&response.status) {
            self.module_failed(
                url,
                format!("HTTP {} for {}", response.status, response.url),
            );
        } else if mime.is_empty() || !crate::engine::html::parser::is_classic_javascript_type(mime)
        {
            self.module_failed(
                url,
                format!("Invalid module MIME type {mime:?} for {}", response.url),
            );
        } else if let Ok(base) = Url::parse(&response.url) {
            let bytes = response
                .body
                .strip_prefix(&[0xEF, 0xBB, 0xBF])
                .unwrap_or(&response.body);
            self.parse_module(
                Key::External(url),
                base,
                String::from_utf8_lossy(bytes).into_owned(),
            );
        } else {
            self.module_failed(url, format!("Invalid module response URL {}", response.url));
        }
    }

    fn parse_module(&mut self, key: Key, base: Url, text: String) {
        self.modules.changed = true;
        let parsed = pixi_byte::module_dependencies(&text)
            .map_err(|error| error.to_string())
            .and_then(|deps| {
                let imports = deps.imports.into_iter().map(|s| (s, false));
                let stars = deps.export_all.into_iter().map(|s| (s, true));
                imports
                    .chain(stars)
                    .map(|(specifier, export_all)| {
                        let url = self.modules.import_map.resolve(&base, &specifier)?;
                        Ok(Dependency {
                            key: self.request_module(url),
                            specifier,
                            export_all,
                        })
                    })
                    .collect::<Result<Vec<_>, String>>()
            });
        let entry = match parsed {
            Ok(dependencies) => Entry::Parsed(
                Source {
                    base,
                    text,
                    dependencies,
                },
                Rc::new(RefCell::new(JSObject::with_prototype(None))),
            ),
            Err(reason) => Entry::Failed(format!("{base}: {reason}")),
        };
        self.modules.entries.insert(key, entry);
    }

    /// Notify the document scheduler only after the entire graph is available.
    /// Async scripts and import() promises don't occupy a deferred slot.
    pub(super) fn poll_modules(&mut self) -> (Vec<usize>, bool) {
        let mut ready = Vec::new();
        loop {
            let imports = with_host_mut(self.engine.vm(), |host| {
                std::mem::take(&mut host.dynamic_imports)
            })
            .unwrap_or_default();
            if imports.is_empty() && !self.modules.changed {
                break;
            }
            self.modules.changed = false;
            for DynamicImport {
                base,
                specifier,
                capability,
            } in imports
            {
                let url = Url::parse(&base)
                    .map_err(|err| err.to_string())
                    .and_then(|base| self.modules.import_map.resolve(&base, &specifier));
                match url {
                    Ok(url) => {
                        let key = self.request_module(url);
                        self.modules.pending.push(Root {
                            key,
                            target: Target::Import(capability),
                        });
                    }
                    Err(reason) => self.settle_import(capability, Err(reason)),
                }
            }
            for root in std::mem::take(&mut self.modules.pending) {
                match self.modules.order(&root.key) {
                    None => self.modules.pending.push(root),
                    Some(result) => {
                        if let Target::Script {
                            deferred: Some(index),
                            ..
                        } = &root.target
                        {
                            ready.push(*index);
                            self.modules.deferred.insert(*index, root);
                        } else {
                            self.finish_module(root, result);
                        }
                    }
                }
            }
        }
        let pending = self
            .modules
            .pending
            .iter()
            .any(|root| matches!(root.target, Target::Script { .. }));
        (ready, pending)
    }

    pub(super) fn evaluate_deferred_module(&mut self, index: usize) {
        if let Some(root) = self.modules.deferred.remove(&index) {
            // Other roots may already have evaluated part of this graph.
            let order = self
                .modules
                .order(&root.key)
                .expect("deferred graph is ready");
            self.finish_module(root, order);
        }
    }

    fn finish_module(&mut self, root: Root, order: Result<Vec<Key>, String>) {
        let result = order.and_then(|order| {
            for key in order {
                self.evaluate_module(key)?;
            }
            Ok(JSValue::from_object(self.modules.namespace(&root.key)))
        });
        if matches!(root.key, Key::Inline(_)) {
            self.modules.entries.remove(&root.key);
        }
        match root.target {
            Target::Import(capability) => self.settle_import(capability, result),
            Target::Script { node_id, .. } => {
                if let Err(reason) = &result {
                    log::warn!("Module script failed: {reason}");
                }
                if let Some(node_id) = node_id {
                    if result.is_err() {
                        self.dispatch_element_event(node_id, "error");
                    } else if matches!(root.key, Key::External(_)) {
                        self.dispatch_element_event(node_id, "load");
                    }
                }
                self.perform_microtask_checkpoint();
            }
        }
    }

    fn settle_import(&mut self, capability: JsFetchCapability, result: Result<JSValue, String>) {
        let (callback, value) = match result {
            Ok(value) => (capability.resolve, value),
            Err(reason) => {
                let ctor = self.engine.global_mut().borrow().get("TypeError");
                let message = JSValue::from_string(reason);
                let error = self
                    .engine
                    .call(ctor, JSValue::undefined(), vec![message.clone()])
                    .unwrap_or(message);
                (capability.reject, error)
            }
        };
        if let Err(error) = self
            .engine
            .call(callback, JSValue::undefined(), vec![value])
        {
            log::warn!("Module promise callback failed: {error}");
        }
        self.perform_microtask_checkpoint();
    }

    fn evaluate_module(&mut self, key: Key) -> Result<(), String> {
        let namespace = self.modules.namespace(&key);
        // Publish the preallocated object for cycles. No other JS task runs
        // until this graph has finished evaluating.
        let Some(Entry::Parsed(source, _)) = self
            .modules
            .entries
            .insert(key.clone(), Entry::Evaluated(namespace.clone()))
        else {
            return Ok(());
        };
        let mut imports = JSObject::with_prototype(None);
        for dep in &source.dependencies {
            imports.set(
                dep.specifier.clone(),
                JSValue::from_object(self.modules.namespace(&dep.key)),
            );
        }
        let span = self.begin_trace(
            JsTraceKind::Script,
            source.base.to_string(),
            trace::source_summary(&source.text),
            Some(trace::source_preview(&source.text)),
        );
        let result = eval_with_bindings(&mut self.engine, &source, imports, namespace.clone());
        let error = result.err().map(|err| {
            let message = match &err {
                JSError::Thrown(value) => {
                    format!("Uncaught {}", super::common::exception_message(value))
                }
                _ => err.to_string(),
            };
            format!(
                "{}: {message} (pc={:?}, function={:?})",
                source.base,
                self.engine.last_error_pc(),
                self.engine.last_error_fn()
            )
        });
        let stack = self.trace_error_stack(&error);
        self.end_trace(span, error.clone(), stack);
        if let Some(reason) = error {
            self.modules
                .entries
                .insert(key, Entry::Failed(reason.clone()));
            return Err(reason);
        }
        let mut exports = namespace.borrow_mut();
        for dep in source.dependencies.iter().filter(|dep| dep.export_all) {
            let other = self.modules.namespace(&dep.key);
            if Rc::ptr_eq(&other, &namespace) {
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
        Ok(())
    }
}

// PixiByte's module API expects two host-provided global slots. Preserve
// previous descriptors even when parsing or evaluation throws.
fn eval_with_bindings(
    engine: &mut JSEngine,
    source: &Source,
    imports: JSObject,
    exports: Namespace,
) -> JSResult<JSValue> {
    let global = engine.global_mut().clone();
    let bindings = [
        ("__pixi_module_imports__", Rc::new(RefCell::new(imports))),
        ("__pixi_module_exports__", exports),
    ];
    let mut saved = Vec::new();
    let result = (|| {
        for (name, object) in bindings {
            let mut global = global.borrow_mut();
            let previous = global.get_property_descriptor(name);
            let mut slot = Property::data(JSValue::from_object(object));
            slot.enumerable = false;
            slot.writable = false;
            if !global.define_property(name.into(), slot) {
                return Err(JSError::TypeError(format!(
                    "Cannot install module binding {name}"
                )));
            }
            saved.push((name, previous));
        }
        engine.eval_module_at(&source.text, Some(source.base.as_str()))
    })();
    for (name, previous) in saved {
        let mut global = global.borrow_mut();
        if let Some(property) = previous {
            global.define_property(name.into(), property);
        } else {
            global.delete(name);
        }
    }
    result
}
