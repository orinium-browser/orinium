//! Document script execution order.
//!
//! [`DocumentScriptRunner`] is a state machine over the parser's
//! [`ScriptDescriptor`] list. It owns the order:
//!
//! 1. non-deferred classic scripts, in document order,
//! 2. module scripts (fetch, instantiate, evaluate),
//! 3. deferred classic scripts, in document order,
//! 4. a microtask checkpoint, `DOMContentLoaded`, another checkpoint,
//! 5. `async` scripts through the same module/classic paths.
//!
//! Module scripts and dynamic `import()` both go through [`JsRuntime`]'s module
//! layer; the runner never rewrites source text.

use crate::engine::html::script::ScriptDescriptor;
use crate::engine::js::{JsRuntime, ModuleFetcher};
use std::collections::HashMap;

/// A stage of the document script order. Callers (and tests) can inspect the
/// state between stages instead of duplicating the ordering rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScriptPhase {
    ClassicBlocking,
    Modules,
    Deferred,
    Async,
    DomContentLoaded,
    Done,
}

pub struct DocumentScriptRunner {
    scripts: Vec<ScriptDescriptor>,
    base_url: String,
    fetcher: Box<dyn ModuleFetcher>,
    phase: ScriptPhase,
}

impl DocumentScriptRunner {
    pub fn new(
        scripts: Vec<ScriptDescriptor>,
        base_url: String,
        fetcher: Box<dyn ModuleFetcher>,
    ) -> Self {
        Self {
            scripts,
            base_url,
            fetcher,
            phase: ScriptPhase::ClassicBlocking,
        }
    }

    pub fn phase(&self) -> ScriptPhase {
        self.phase
    }

    /// Runs the document's scripts and fires `DOMContentLoaded`.
    pub fn run(mut self, runtime: &mut JsRuntime) -> Result<(), String> {
        // Fetch every external script before running anything, so a blocking
        // script sees a fully loaded set of files (browsers preload too).
        let mut sources: HashMap<String, String> = HashMap::new();
        for script in &self.scripts {
            if script.no_module {
                continue;
            }
            let Some(src) = &script.src else {
                continue;
            };
            if sources.contains_key(src) {
                continue;
            }
            let url = match resolve_url(&self.base_url, src) {
                Ok(url) => url,
                Err(error) => {
                    log::warn!("script URL resolution failed: {error} src={src:?}");
                    sources.insert(src.clone(), String::new());
                    continue;
                }
            };
            match self.fetcher.fetch(&url) {
                Ok(source) => {
                    sources.insert(src.clone(), source);
                }
                Err(error) => {
                    log::warn!("script fetch failed: {error} url={url} src={src:?}");
                    sources.insert(src.clone(), String::new());
                }
            }
        }

        // Module dependencies are fetched by the runtime through this same
        // fetcher, so hand ownership over once static fetches are done.
        runtime.set_module_fetcher(self.fetcher);

        self.phase = ScriptPhase::ClassicBlocking;
        for (index, script) in self.scripts.iter().enumerate() {
            if script.is_module || script.defer || script.is_async || script.no_module {
                continue;
            }
            let source = script_source(script, &sources);
            run_classic(
                runtime,
                script,
                &source,
                &script_label(script, &self.base_url, index),
            );
        }

        runtime.set_current_script(None);
        self.phase = ScriptPhase::Modules;
        for (index, script) in self.scripts.iter().enumerate() {
            if !script.is_module || script.is_async || script.no_module {
                continue;
            }
            let source = script_source(script, &sources);
            let url = match &script.src {
                Some(src) => resolve_url(&self.base_url, src)?,
                None => format!("{}#inline-module-{index}", self.base_url),
            };
            if let Err(error) = runtime.run_module_script(&url, &source) {
                log::warn!("module script failed ({url}): {error}");
            }
        }

        self.phase = ScriptPhase::Deferred;
        for (index, script) in self.scripts.iter().enumerate() {
            if script.is_module || !script.defer || script.is_async || script.no_module {
                continue;
            }
            let source = script_source(script, &sources);
            run_classic(
                runtime,
                script,
                &source,
                &script_label(script, &self.base_url, index),
            );
        }

        self.phase = ScriptPhase::Async;
        for (index, script) in self.scripts.iter().enumerate() {
            if !script.is_async || script.no_module {
                continue;
            }
            let source = script_source(script, &sources);
            if script.is_module {
                let url = match &script.src {
                    Some(src) => resolve_url(&self.base_url, src)?,
                    None => format!("{}#inline-async-module-{index}", self.base_url),
                };
                if let Err(error) = runtime.run_module_script(&url, &source) {
                    log::warn!("async module script failed ({url}): {error}");
                }
            } else {
                run_classic(
                    runtime,
                    script,
                    &source,
                    &script_label(script, &self.base_url, index),
                );
            }
        }
        runtime.set_current_script(None);

        self.phase = ScriptPhase::DomContentLoaded;
        runtime.settle();
        runtime.dispatch_dom_content_loaded();
        runtime.settle();
        self.phase = ScriptPhase::Done;
        Ok(())
    }
}

fn run_classic(runtime: &mut JsRuntime, script: &ScriptDescriptor, source: &str, label: &str) {
    runtime.set_current_script(script.node.as_ref());
    runtime.run_script(source, Some(label));
    runtime.set_current_script(None);
}

fn script_source(script: &ScriptDescriptor, sources: &HashMap<String, String>) -> String {
    match &script.src {
        Some(src) => sources.get(src).cloned().unwrap_or_default(),
        None => script.inline.clone().unwrap_or_default(),
    }
}

fn script_label(script: &ScriptDescriptor, base_url: &str, index: usize) -> String {
    match &script.src {
        Some(src) => {
            resolve_url(base_url, src).unwrap_or_else(|_| format!("{base_url}#script-{index}"))
        }
        None => format!("{base_url}#inline-script-{index}"),
    }
}

fn resolve_url(base_url: &str, src: &str) -> Result<String, String> {
    let base = url::Url::parse(base_url)
        .map_err(|error| format!("invalid document URL {base_url:?}: {error}"))?;
    crate::engine::url::resolve_url(&base, src)
        .map(|url| url.to_string())
        .map_err(|error| format!("cannot resolve script URL {src:?}: {error}"))
}
