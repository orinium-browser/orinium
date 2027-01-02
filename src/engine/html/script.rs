//! Script element descriptors produced by the HTML parser.
//!
//! The parser only records what the markup says. It does not decide execution
//! order; [`crate::engine::js::loader::DocumentScriptRunner`] owns that.

/// One `<script>` element, in document order.
#[derive(Clone)]
pub struct ScriptDescriptor {
    /// `src` attribute, trimmed. `None` for inline scripts.
    pub src: Option<String>,
    /// Inline body for scripts without `src`.
    pub inline: Option<String>,
    /// `type="module"`.
    pub is_module: bool,
    /// `defer` attribute.
    pub defer: bool,
    /// `async` attribute.
    pub is_async: bool,
    /// `nomodule` attribute.
    pub no_module: bool,
    /// The live element, used to expose `document.currentScript` while the
    /// script runs.
    pub node: Option<crate::engine::tree::NodeRef<crate::engine::html::parser::HtmlNodeType>>,
}

impl std::fmt::Debug for ScriptDescriptor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScriptDescriptor")
            .field("src", &self.src)
            .field("inline", &self.inline)
            .field("is_module", &self.is_module)
            .field("defer", &self.defer)
            .field("is_async", &self.is_async)
            .field("no_module", &self.no_module)
            .field("has_node", &self.node.is_some())
            .finish()
    }
}

impl ScriptDescriptor {
    /// Inline source, if this is an inline script.
    pub fn inline_source(&self) -> Option<&str> {
        self.inline.as_deref()
    }
}

/// True when `script_type` names a classic JavaScript MIME type (or is empty).
pub fn is_classic_javascript_type(script_type: &str) -> bool {
    let script_type = script_type.trim();
    script_type.is_empty()
        || matches!(
            script_type.to_ascii_lowercase().as_str(),
            "text/javascript"
                | "application/javascript"
                | "text/ecmascript"
                | "application/ecmascript"
                | "application/x-javascript"
        )
}

/// True when the `type` attribute makes the element an ES module.
pub fn is_module_type(script_type: &str) -> bool {
    script_type.trim().eq_ignore_ascii_case("module")
}
