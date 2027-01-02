//! ES module loading.
//!
//! [`ModuleMap`] owns the record for every fetched module and the fetch queue.
//! It never runs JavaScript: [`crate::engine::js::JsRuntime`] evaluates the
//! graph in [`graph::evaluation_order`] with pixi_byte's module compiler.
//!
//! A dynamic `import()` does not block the caller. The native function below
//! resolves the specifier, creates a pending promise, and queues the request on
//! the host. `JsRuntime` drains that queue between tasks, evaluates the graph,
//! and settles the promise.

pub mod fetch;
pub mod graph;
pub mod record;
pub mod resolve;

pub use fetch::{ChannelModuleFetcher, JsModuleFetchRequest, ModuleFetcher};
pub use record::{ModuleRecord, ModuleState};
pub use resolve::{ImportMap, resolve_specifier};

use crate::engine::js::common::with_host_mut;
use pixi_byte::vm::VM;
use pixi_byte::{JSResult, JSValue};
use std::collections::HashMap;

/// A dynamic `import()` waiting for its module graph.
pub(crate) struct ModuleImportRequest {
    pub(crate) specifier: String,
    /// URL of the module (or document) that called `import()`.
    pub(crate) base: String,
    pub(crate) resolve: JSValue,
    pub(crate) reject: JSValue,
}

/// The module map: one record per URL, plus the fetch configuration.
pub struct ModuleMap {
    records: HashMap<String, ModuleRecord>,
    fetcher: Option<Box<dyn ModuleFetcher>>,
    import_map: ImportMap,
}

impl Default for ModuleMap {
    fn default() -> Self {
        Self::new()
    }
}

impl ModuleMap {
    pub fn new() -> Self {
        Self {
            records: HashMap::new(),
            fetcher: None,
            import_map: ImportMap::default(),
        }
    }

    pub fn set_fetcher(&mut self, fetcher: Box<dyn ModuleFetcher>) {
        self.fetcher = Some(fetcher);
    }

    pub fn set_import_map(&mut self, import_map: ImportMap) {
        self.import_map = import_map;
    }

    pub fn record(&self, url: &str) -> Option<&ModuleRecord> {
        self.records.get(url)
    }

    pub fn set_state(&mut self, url: &str, state: ModuleState) {
        if let Some(record) = self.records.get_mut(url) {
            record.state = state;
        }
    }

    pub fn evaluation_order(&self, root: &str) -> Vec<String> {
        graph::evaluation_order(&self.records, root)
    }

    pub fn resolve_from(&self, base: &str, specifier: &str) -> Result<String, String> {
        resolve_specifier(base, specifier, &self.import_map)
    }

    /// Registers a module whose source the caller already fetched, then loads
    /// its dependency graph.
    pub fn load_root(&mut self, url: &str, source: &str) -> Result<(), String> {
        self.load(url, Some(source.to_string()))
    }

    /// Loads a module and its dependency graph, fetching it if needed.
    pub fn ensure_loaded(&mut self, url: &str) -> Result<(), String> {
        self.load(url, None)
    }

    fn load(&mut self, url: &str, root_source: Option<String>) -> Result<(), String> {
        // A record in Fetching/Fetched/Instantiated/Evaluated means the source
        // is known or already being loaded (a cycle).
        if let Some(record) = self.records.get(url)
            && record.state != ModuleState::Failed
        {
            return Ok(());
        }

        let source = match root_source {
            Some(source) => source,
            None => {
                let fetcher = self
                    .fetcher
                    .as_mut()
                    .ok_or_else(|| format!("no module fetcher configured for {url}"))?;
                match fetcher.fetch(url) {
                    Ok(source) => source,
                    Err(error) => {
                        self.records
                            .insert(url.to_string(), ModuleRecord::fetching(url));
                        self.set_state(url, ModuleState::Failed);
                        return Err(error);
                    }
                }
            }
        };

        let dependencies = match pixi_byte::module_dependencies(&source) {
            Ok(dependencies) => dependencies,
            Err(error) => {
                self.records
                    .insert(url.to_string(), ModuleRecord::fetching(url));
                self.set_state(url, ModuleState::Failed);
                return Err(format!("cannot parse module {url}: {error}"));
            }
        };

        let mut record = ModuleRecord {
            url: url.to_string(),
            source,
            state: ModuleState::Fetched,
            imports: Vec::new(),
            export_all: Vec::new(),
        };
        for specifier in &dependencies.imports {
            let resolved = self.resolve_from(url, specifier)?;
            record.imports.push((specifier.clone(), resolved));
        }
        for specifier in &dependencies.export_all {
            let resolved = self.resolve_from(url, specifier)?;
            record.export_all.push((specifier.clone(), resolved));
        }
        self.records.insert(url.to_string(), record);

        let dependencies: Vec<String> = self
            .records
            .get(url)
            .map(|record| record.dependencies().map(str::to_string).collect())
            .unwrap_or_default();
        for dependency in dependencies {
            if let Err(error) = self.load(&dependency, None) {
                self.set_state(url, ModuleState::Failed);
                return Err(error);
            }
        }
        self.set_state(url, ModuleState::Instantiated);
        Ok(())
    }
}

/// Installs the `__pixi_dynamic_import__` global that pixi_byte calls.
pub(crate) fn install_dynamic_import(engine: &mut pixi_byte::JSEngine) {
    engine.global_mut().borrow_mut().set(
        "__pixi_dynamic_import__".to_string(),
        JSValue::from_native_function(dynamic_import),
    );
}

/// Current module URL, taken from the shared `import.meta` object.
fn current_module_url(vm: &VM) -> String {
    vm.global_object
        .borrow()
        .get(VM::IMPORT_META_GLOBAL)
        .as_object()
        .and_then(|meta| meta.borrow().get("url").as_string().map(str::to_string))
        .unwrap_or_else(|| "about:blank".to_string())
}

fn dynamic_import(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    // The compiler appends the importing module's URL as the last string
    // argument. Without it (older bytecode) fall back to the shared
    // `import.meta` global.
    let mut strings = args
        .iter()
        .filter_map(|value| value.as_string().map(str::to_string));
    let specifier = strings.next().unwrap_or_default();
    let base = strings.next().unwrap_or_else(|| current_module_url(vm));
    let (promise, resolve, reject) = pixi_byte::builtins::promise::pending_promise(vm);
    let label = format!("import {specifier}");

    if specifier.trim().is_empty() {
        let reason = JSValue::from_string("empty module specifier".to_string());
        let _ = vm.call(reject, JSValue::undefined(), vec![reason]);
        return Ok(promise);
    }

    let _ = with_host_mut(vm, |host| {
        host.tracked_promises.push((label.clone(), promise.clone()));
        host.pending_module_imports.push(ModuleImportRequest {
            specifier,
            base,
            resolve,
            reject,
        });
    });
    Ok(promise)
}
