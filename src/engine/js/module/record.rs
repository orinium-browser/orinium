//! One fetched module and its lifecycle state.

/// Where a module is in the fetch → instantiate → evaluate pipeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModuleState {
    /// A fetch has been requested and its source is not available yet.
    Fetching,
    /// Source and dependency list are known.
    Fetched,
    /// Every dependency is instantiated.
    Instantiated,
    /// The module body has run.
    Evaluated,
    /// Fetch, parse or evaluation failed.
    Failed,
}

/// A fetched module. `imports` keeps both the raw specifier (the key of the
/// import bindings object) and the resolved URL (the graph edge).
#[derive(Debug, Clone)]
pub struct ModuleRecord {
    pub url: String,
    pub source: String,
    pub state: ModuleState,
    /// `(raw specifier, resolved URL)` for static imports and re-exports.
    pub imports: Vec<(String, String)>,
    /// `(raw specifier, resolved URL)` for `export * from`.
    pub export_all: Vec<(String, String)>,
}

impl ModuleRecord {
    pub fn fetching(url: &str) -> Self {
        Self {
            url: url.to_string(),
            source: String::new(),
            state: ModuleState::Fetching,
            imports: Vec::new(),
            export_all: Vec::new(),
        }
    }

    /// Dependency edges, in the order they were requested.
    pub fn dependencies(&self) -> impl Iterator<Item = &str> {
        self.imports
            .iter()
            .chain(self.export_all.iter())
            .map(|(_, resolved)| resolved.as_str())
    }
}
