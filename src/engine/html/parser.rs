//! HTMLパーサー。トークンストリームをDOMツリーに変換する。

use crate::engine::html::tokenizer::{Token, Tokenizer};
use crate::engine::html::util as html_util;
use crate::engine::{
    css::{
        matcher::{ElementChain, ElementInfo},
        parser::{CssNodeType, Parser as CssParser},
    },
    tree::{NodeRef, Tree, TreeNode},
};
use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShadowRootMode {
    Open,
    Closed,
}

/// Owned attribute used by the parsed DOM tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnedAttribute {
    pub name: String,
    pub value: String,
}

#[derive(Debug, Clone)]
pub enum HtmlNodeType {
    Document,
    DocumentFragment,
    Element {
        tag_name: String,
        attributes: Vec<OwnedAttribute>,
    },
    /// Shadow root attached to a host element.
    /// Children live here and are not part of the host's normal children.
    ShadowRoot {
        mode: ShadowRootMode,
        /// Identity of this shadow tree, unique for the process. Selector
        /// matching and stylesheet scoping compare it, so a `<style>` inside a
        /// shadow root only applies to that tree.
        id: u64,
    },
    Text(String),
    Comment(String),
    Doctype {
        name: Option<String>,
        public_id: Option<String>,
        system_id: Option<String>,
    },
    /// Processing instruction (e.g. `<?xml-stylesheet ...?>`).
    ProcessingInstruction {
        target: String,
        data: String,
    },
    InvalidNode(String, String), // 不正なトークン用 (トークンのデバッグ表示, エラーメッセージ)
}

impl HtmlNodeType {
    pub fn tag_name(&self) -> Option<&str> {
        match self {
            HtmlNodeType::Element { tag_name, .. } => Some(tag_name),
            _ => None,
        }
    }

    pub fn get_attr(&self, name: &str) -> Option<&str> {
        match self {
            HtmlNodeType::Element { attributes, .. } => attributes
                .iter()
                .find(|attr| attr.name == name)
                .map(|attr| attr.value.as_str()),
            _ => None,
        }
    }
    /// Parse the leading non-negative HTML integer and enforce cell limits.
    /// Only rowspan permits zero (all remaining rows of the row group).
    pub(crate) fn cell_span(&self, name: &str) -> usize {
        let raw = self
            .get_attr(name)
            .unwrap_or_default()
            .trim_start_matches([' ', '\t', '\r', '\n', '\x0c']);
        let digits = raw.strip_prefix('+').unwrap_or(raw);
        let mut digits = digits.bytes().take_while(u8::is_ascii_digit).peekable();
        if digits.peek().is_none() {
            return 1;
        }
        let value = digits.fold(0usize, |value, digit| {
            (value * 10 + usize::from(digit - b'0')).min(65534)
        });
        if name == "rowspan" {
            value
        } else {
            value.clamp(1, 1000)
        }
    }

    pub fn set_attr(&mut self, name: &str, value: String) {
        if let HtmlNodeType::Element { attributes, .. } = self {
            if let Some(attr) = attributes.iter_mut().find(|attr| attr.name == name) {
                attr.value = value;
            } else {
                attributes.push(OwnedAttribute {
                    name: name.to_string(),
                    value,
                });
            }
        }
    }
    pub fn remove_attr(&mut self, name: &str) -> Option<String> {
        if let HtmlNodeType::Element { attributes, .. } = self {
            attributes
                .iter()
                .position(|attr| attr.name == name)
                .map(|pos| attributes.remove(pos).value)
        } else {
            None
        }
    }
    pub fn has_attr(&self, name: &str) -> bool {
        match self {
            HtmlNodeType::Element { attributes, .. } => {
                attributes.iter().any(|attr| attr.name == name)
            }
            _ => false,
        }
    }
}

pub type DomTree = Tree<HtmlNodeType>;

/// Source of a classic JavaScript script in document order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClassicScriptSource {
    Inline(String),
    External(String),
}

/// Whether scripting is enabled while parsing.
///
/// Browsers run scripts by default, so the default mode is [`ScriptingMode::Enabled`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ScriptingMode {
    #[default]
    Enabled,
    Disabled,
}

/// Scheduling mode selected by attributes on a classic script element.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ClassicScriptExecution {
    #[default]
    Default,
    Defer,
    Async,
}

/// A classic script source together with its requested scheduling mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClassicScriptDescriptor {
    pub source: ClassicScriptSource,
    pub execution: ClassicScriptExecution,
    /// True for `<script type="module">`. Module scripts are deferred by
    /// default and evaluated through the module graph, not the classic path.
    pub is_module: bool,
}

impl DomTree {
    /// Returns all elements with the given tag name
    pub fn get_elements_by_tag_name(&self, tag_name: &str) -> Vec<NodeRef<HtmlNodeType>> {
        self.find_all(|n| {
            if let HtmlNodeType::Element { tag_name: t, .. } = n {
                t.eq_ignore_ascii_case(tag_name)
            } else {
                false
            }
        })
        .into_iter()
        .filter(|node| !is_inside_template(node))
        .collect()
    }

    /// Returns the element with the given id
    pub fn get_element_by_id(&self, id: &str) -> Option<NodeRef<HtmlNodeType>> {
        self.find_all(|n| {
            if let HtmlNodeType::Element { attributes, .. } = n {
                attributes
                    .iter()
                    .any(|attr| attr.name == "id" && attr.value == id)
            } else {
                false
            }
        })
        .into_iter()
        .find(|node| !is_inside_template(node))
    }

    /// Returns all elements that have the given class
    pub fn get_elements_by_class_name(&self, class_name: &str) -> Vec<NodeRef<HtmlNodeType>> {
        self.find_all(|n| {
            if let HtmlNodeType::Element { attributes, .. } = n {
                attributes.iter().any(|attr| {
                    attr.name == "class" && attr.value.split_whitespace().any(|c| c == class_name)
                })
            } else {
                false
            }
        })
        .into_iter()
        .filter(|node| !is_inside_template(node))
        .collect()
    }

    /// Returns the concatenated text content of this node (including children).
    /// Shadow root children are skipped (they are not part of light DOM text).
    pub fn inner_text(node: &NodeRef<HtmlNodeType>) -> String {
        let n = node.borrow();
        match &n.value {
            HtmlNodeType::Text(content) => content.clone(),
            HtmlNodeType::Element { .. } | HtmlNodeType::DocumentFragment => n
                .children()
                .iter()
                // Skip shadow root children — not part of light DOM.
                .filter(|c| !matches!(c.borrow().value, HtmlNodeType::ShadowRoot { .. }))
                .map(DomTree::inner_text)
                .collect(),
            HtmlNodeType::ShadowRoot { .. } => {
                // Inside a shadow root, traverse its children.
                n.children().iter().map(DomTree::inner_text).collect()
            }
            _ => "".to_string(),
        }
    }

    /// Replace all text content of this node with the given string
    pub fn set_text_content(node: &NodeRef<HtmlNodeType>, new_text: &str) {
        // Do not hold a borrow across child mutations (would double-borrow).
        if let HtmlNodeType::Text(content) = &mut node.borrow_mut().value {
            *content = new_text.to_string();
            return;
        }

        // `node.borrow()` must end before mutating below, so evaluate the
        // condition in its own statement.
        let is_element = matches!(node.borrow().value, HtmlNodeType::Element { .. });
        if is_element {
            // remove all children and add a single Text node
            node.borrow_mut().clear_children();
            let text_node = TreeNode::new(HtmlNodeType::Text(new_text.to_string()));
            TreeNode::add_child(node, text_node);
        }
    }

    /// 指定したタグ名の要素のテキストノードをすべて集める
    pub fn collect_text_by_tag(&self, tag_name: &str) -> Vec<String> {
        let mut texts = Vec::new();

        self.traverse(|node| {
            let n = node.borrow();
            if let HtmlNodeType::Element { tag_name: t, .. } = &n.value
                && t.eq_ignore_ascii_case(tag_name)
            {
                let text_of_this_node: String = n
                    .children()
                    .iter()
                    .filter_map(|child| {
                        let child_ref = child.borrow();
                        if let HtmlNodeType::Text(content) = &child_ref.value {
                            Some(content.clone())
                        } else {
                            None
                        }
                    })
                    .collect();

                texts.push(text_of_this_node);
            }
        });

        texts
    }

    /// Collects classic scripts in document order.
    ///
    /// Module scripts and data blocks with a non-JavaScript MIME type are not
    /// classic scripts and are ignored here.
    pub fn collect_classic_scripts(&self) -> Vec<ClassicScriptSource> {
        self.collect_classic_script_descriptors()
            .into_iter()
            .map(|script| script.source)
            .collect()
    }

    /// Returns the first element matching `selector` in document order.
    pub fn query_selector(&self, selector: &str) -> Option<NodeRef<HtmlNodeType>> {
        self.query_selector_all(selector).into_iter().next()
    }

    /// Returns all elements matching `selector` in document order.
    pub fn query_selector_all(&self, selector: &str) -> Vec<NodeRef<HtmlNodeType>> {
        query_selector_all_from(&self.root, selector, true)
    }

    /// Returns the first matching descendant of `scope` in document order.
    ///
    /// The scope element itself is not considered, matching Element's DOM API.
    pub fn query_selector_within(
        scope: &NodeRef<HtmlNodeType>,
        selector: &str,
    ) -> Option<NodeRef<HtmlNodeType>> {
        Self::query_selector_all_within(scope, selector)
            .into_iter()
            .next()
    }

    /// Returns all matching descendants of `scope` in document order.
    ///
    /// The scope element itself is not included in the result.
    pub fn query_selector_all_within(
        scope: &NodeRef<HtmlNodeType>,
        selector: &str,
    ) -> Vec<NodeRef<HtmlNodeType>> {
        query_selector_all_from(scope, selector, false)
    }

    /// Returns `true` if the element itself matches the given CSS selector.
    pub fn element_matches_selector(node: &NodeRef<HtmlNodeType>, selector: &str) -> bool {
        let selectors = parse_query_selectors(selector);
        if selectors.is_empty() {
            return false;
        }
        let chain = element_chain(node);
        selectors.iter().any(|s| s.matches(&chain))
    }

    /// Walks ancestors starting from `node` and returns the first ancestor
    /// (including the node itself) that matches the given CSS selector.
    pub fn element_closest(
        node: &NodeRef<HtmlNodeType>,
        selector: &str,
    ) -> Option<NodeRef<HtmlNodeType>> {
        let selectors = parse_query_selectors(selector);
        if selectors.is_empty() {
            return None;
        }

        let mut current = Some(Rc::clone(node));
        while let Some(n) = current.clone() {
            // Stop at shadow boundary — closest() should not cross it.
            if matches!(n.borrow().value, HtmlNodeType::ShadowRoot { .. }) {
                break;
            }
            let chain = element_chain(&n);
            if selectors.iter().any(|s| s.matches(&chain)) {
                return Some(Rc::clone(&n));
            }
            current = n.borrow().parent();
        }

        None
    }

    /// Collects classic scripts and their scheduling attributes in document order.
    ///
    /// Scripts nested inside a `<template>` element are skipped: template
    /// contents are inert until the template is cloned.
    pub fn collect_classic_script_descriptors(&self) -> Vec<ClassicScriptDescriptor> {
        self.get_elements_by_tag_name("script")
            .into_iter()
            .filter(|node| !is_inside_template(node))
            .filter_map(|node| {
                let n = node.borrow();
                let script_type = n.value.get_attr("type").unwrap_or("").trim();
                if !is_classic_javascript_type(script_type) {
                    return None;
                }

                let is_module = script_type.eq_ignore_ascii_case("module");
                match n.value.get_attr("src").map(str::trim) {
                    // TODO: For real ES modules, use module graph loader; collect separately.
                    Some(src) if !src.is_empty() => Some(ClassicScriptDescriptor {
                        source: ClassicScriptSource::External(src.to_string()),
                        is_module,
                        execution: if is_module {
                            if n.value.has_attr("async") {
                                ClassicScriptExecution::Async
                            } else {
                                // HTML modules are deferred by default.
                                ClassicScriptExecution::Defer
                            }
                        } else if n.value.has_attr("async") {
                            ClassicScriptExecution::Async
                        } else if n.value.has_attr("defer") {
                            ClassicScriptExecution::Defer
                        } else {
                            ClassicScriptExecution::Default
                        },
                    }),
                    Some(_) => None,
                    None => {
                        let source = DomTree::inner_text(&node);
                        // Inline module scripts run through the module graph
                        // (including ones with top-level `import`/`export`).
                        // A pure `import(...)` expression also parses as a
                        // module, matching browsers.
                        if is_module {
                            return Some(ClassicScriptDescriptor {
                                source: ClassicScriptSource::Inline(source),
                                is_module,
                                execution: if n.value.has_attr("async") {
                                    ClassicScriptExecution::Async
                                } else {
                                    ClassicScriptExecution::Defer
                                },
                            });
                        }
                        Some(ClassicScriptDescriptor {
                            source: ClassicScriptSource::Inline(source),
                            is_module,
                            // `async` and `defer` have no effect on inline classic scripts.
                            execution: ClassicScriptExecution::Default,
                        })
                    }
                }
            })
            .collect()
    }

    /// Collects every JavaScript `<script>` element in document order.
    ///
    /// The parser only records the attributes. Execution order (blocking,
    /// `defer`, `async`, modules) belongs to the script runner.
    pub fn collect_scripts(&self) -> Vec<crate::engine::html::script::ScriptDescriptor> {
        use crate::engine::html::script::ScriptDescriptor;
        self.get_elements_by_tag_name("script")
            .into_iter()
            .filter(|node| !is_inside_template(node))
            .filter_map(|node| {
                let n = node.borrow();
                let script_type = n.value.get_attr("type").unwrap_or("").trim();
                let is_module = script_type.eq_ignore_ascii_case("module");
                if !is_module && !is_classic_javascript_type(script_type) {
                    return None;
                }
                let has_src = n.value.has_attr("src");
                let src = n
                    .value
                    .get_attr("src")
                    .map(str::trim)
                    .filter(|src| !src.is_empty())
                    .map(str::to_string);
                if has_src && src.is_none() {
                    return None;
                }
                let inline = if src.is_some() {
                    None
                } else {
                    Some(DomTree::inner_text(&node))
                };
                Some(ScriptDescriptor {
                    src,
                    inline,
                    is_module,
                    defer: n.value.has_attr("defer"),
                    is_async: n.value.has_attr("async"),
                    no_module: n.value.has_attr("nomodule"),
                    node: Some(Rc::clone(&node)),
                })
            })
            .collect()
    }

    /// Collects only inline classic scripts.
    ///
    /// Kept for callers that do not yet fetch external script resources.
    pub fn collect_inline_scripts(&self) -> Vec<String> {
        self.collect_classic_scripts()
            .into_iter()
            .filter_map(|script| match script {
                ClassicScriptSource::Inline(source) => Some(source),
                ClassicScriptSource::External(_) => None,
            })
            .collect()
    }
}

fn query_selector_all_from(
    scope: &NodeRef<HtmlNodeType>,
    selector: &str,
    include_scope: bool,
) -> Vec<NodeRef<HtmlNodeType>> {
    let selectors = parse_query_selectors(selector);
    if selectors.is_empty() {
        return Vec::new();
    }

    // A compound without pseudo-classes needs no sibling positions or
    // ancestor chain. Rebuilding those per candidate is quadratic for large
    // sibling lists, e.g. a table with 65,534 rows.
    let local = selectors.iter().all(|selector| {
        selector.parts.len() == 1
            && selector.parts[0].selector.pseudo_classes.is_empty()
            && selector.parts[0].selector.pseudo_element.is_none()
    });
    let mut candidates = Vec::new();
    collect_element_nodes(scope, include_scope, &mut candidates);
    candidates
        .into_iter()
        .filter(|node| {
            let chain = if local {
                ElementChain::default().prepend(basic_element_info(node))
            } else {
                element_chain(node)
            };
            selectors.iter().any(|selector| selector.matches(&chain))
        })
        .collect()
}

pub(crate) fn parse_query_selectors(
    selector: &str,
) -> Vec<crate::engine::css::parser::ComplexSelector> {
    if selector.trim().is_empty() {
        return Vec::new();
    }

    let source = format!("{selector} {{}} ");
    let Ok(stylesheet) = CssParser::new(&source).parse() else {
        return Vec::new();
    };
    stylesheet
        .children()
        .iter()
        .find_map(|node| match node.node() {
            CssNodeType::Rule { selectors } => Some(selectors.clone()),
            _ => None,
        })
        .unwrap_or_default()
}

pub(crate) fn collect_element_nodes(
    node: &NodeRef<HtmlNodeType>,
    include_node: bool,
    output: &mut Vec<NodeRef<HtmlNodeType>>,
) {
    let (is_element, is_shadow, is_template, children) = {
        let node = node.borrow();
        (
            matches!(node.value, HtmlNodeType::Element { .. }),
            matches!(node.value, HtmlNodeType::ShadowRoot { .. }),
            node.value
                .tag_name()
                .is_some_and(|t| t.eq_ignore_ascii_case("template")),
            node.children().to_vec(),
        )
    };
    if include_node && is_element {
        output.push(Rc::clone(node));
    }
    // Shadow root children are inside the shadow tree — only
    // reachable through the shadow root, not through the host element's
    // light DOM traversal.  Skip them when traversing light DOM.
    if !is_shadow {
        for child in children {
            // Skip shadow root children during light DOM traversal.
            let is_child_shadow = matches!(child.borrow().value, HtmlNodeType::ShadowRoot { .. });
            // Skip template contents: a `<template>`'s DocumentFragment child
            // is inert, so document-wide element queries never descend into
            // it (matching browsers; `template.content` must be queried
            // directly, in which case the fragment itself is the traversal
            // root and this skip does not apply).
            let is_child_template_content =
                is_template && matches!(child.borrow().value, HtmlNodeType::DocumentFragment);
            if !is_child_shadow && !is_child_template_content {
                collect_element_nodes(&child, true, output);
            }
        }
    } else {
        // We're inside a shadow root — do traverse its children
        // (shadow tree is traversable from within).
        for child in children {
            collect_element_nodes(&child, true, output);
        }
    }
}

/// The `id` of the shadow root that owns `node`, when the node lives inside a
/// shadow tree.
pub fn shadow_root_owner_id(node: &NodeRef<HtmlNodeType>) -> Option<u64> {
    let mut current = node.borrow().parent();
    while let Some(parent) = current {
        if let HtmlNodeType::ShadowRoot { id, .. } = parent.borrow().value {
            return Some(id);
        }
        current = parent.borrow().parent();
    }
    None
}

pub(crate) fn element_chain(node: &NodeRef<HtmlNodeType>) -> ElementChain {
    let mut chain = Vec::new();
    let mut current = Some(Rc::clone(node));
    while let Some(node) = current {
        // Stop at shadow boundary — element chains should not cross it.
        if matches!(node.borrow().value, HtmlNodeType::ShadowRoot { .. }) {
            break;
        }
        if let Some(info) = element_info(&node) {
            chain.push(info);
        }
        current = node.borrow().parent();
    }
    ElementChain::from_vec(chain)
}

/// The effective checkedness of a checkbox or radio: the live state when the
/// script has set one, otherwise the presence of the `checked` content
/// attribute, which supplies the initial value (`defaultChecked`).
pub fn checkedness(node: &NodeRef<HtmlNodeType>) -> bool {
    let node = node.borrow();
    node.checkedness()
        .unwrap_or_else(|| node.value.get_attr("checked").is_some())
}

/// The `lang` attribute in effect for a node: its own, or failing that the
/// nearest ancestor's. `:lang()` matches against this rather than the raw
/// attribute, so language is inherited through the tree.
fn effective_lang(node: &NodeRef<HtmlNodeType>) -> Option<Arc<str>> {
    let mut current = Some(Rc::clone(node));
    while let Some(candidate) = current {
        if let Some(lang) = candidate
            .borrow()
            .value
            .get_attr("lang")
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            return Some(Arc::from(lang));
        }
        current = candidate.borrow().parent();
    }
    None
}

/// The Selectors 4 `:empty` test: no element children, and no text node whose
/// data is non-empty. Comments and processing instructions are ignored, as are
/// empty text nodes.
fn is_empty_element(node: &NodeRef<HtmlNodeType>) -> bool {
    node.borrow()
        .children()
        .iter()
        .all(|child| match &child.borrow().value {
            HtmlNodeType::Text(text) => text.is_empty(),
            HtmlNodeType::Element { .. } => false,
            _ => true,
        })
}

fn element_info(node: &NodeRef<HtmlNodeType>) -> Option<ElementInfo> {
    let (tag_name, attributes, parent) = {
        let node = node.borrow();
        let HtmlNodeType::Element {
            tag_name,
            attributes,
        } = &node.value
        else {
            return None;
        };
        (tag_name.clone(), attributes.clone(), node.parent())
    };

    let has_parent = has_element_parent(node);
    let lang = effective_lang(node);
    let checked = checkedness(node);
    let siblings = parent
        .map(|parent| parent.borrow().children().to_vec())
        .unwrap_or_else(|| vec![Rc::clone(node)]);
    let sibling_elements: Vec<_> = siblings
        .into_iter()
        .filter_map(|sibling| basic_element_info(&sibling).map(|info| (sibling, info)))
        .collect();
    let element_count = sibling_elements.len();
    let mut type_counts = HashMap::<String, usize>::new();
    for (_, sibling) in &sibling_elements {
        *type_counts.entry(sibling.tag_name.to_string()).or_default() += 1;
    }

    let position = sibling_elements
        .iter()
        .position(|(sibling, _)| Rc::ptr_eq(sibling, node))?;
    let element_index = position + 1;
    let type_index = sibling_elements[..=position]
        .iter()
        .filter(|(_, sibling)| sibling.tag_name.as_ref() == tag_name)
        .count();
    let previous_siblings = ElementChain::from_document_order(
        sibling_elements[..position]
            .iter()
            .map(|(_, sibling)| sibling.clone()),
    );

    Some(ElementInfo {
        tag_name: tag_name.as_str().into(),
        id: attributes
            .iter()
            .find(|attribute| attribute.name.eq_ignore_ascii_case("id"))
            .map(|attribute| Arc::from(attribute.value.as_str())),
        classes: attributes
            .iter()
            .find(|attribute| attribute.name.eq_ignore_ascii_case("class"))
            .map(|attribute| {
                attribute
                    .value
                    .split_whitespace()
                    .map(Arc::<str>::from)
                    .collect()
            })
            .unwrap_or_default(),
        attributes: attributes
            .into_iter()
            .map(|attribute| {
                (
                    Arc::<str>::from(attribute.name),
                    Arc::<str>::from(attribute.value),
                )
            })
            .collect(),
        element_index,
        element_count,
        type_index,
        type_count: type_counts[&tag_name],
        previous_siblings,
        has_parent,
        is_empty: is_empty_element(node),
        lang,
        checked,
        hovered: false,
        active: false,
        shadow_root_id: None,
        slotted_root: None,
    })
}

/// Whether `node` sits below a parent *element*. A document or shadow root does
/// not count, so the root element fails `:first-child` and friends.
fn has_element_parent(node: &NodeRef<HtmlNodeType>) -> bool {
    node.borrow()
        .parent()
        .is_some_and(|parent| matches!(parent.borrow().value, HtmlNodeType::Element { .. }))
}

fn basic_element_info(node: &NodeRef<HtmlNodeType>) -> Option<ElementInfo> {
    let has_parent = has_element_parent(node);
    let is_empty = is_empty_element(node);
    let lang = effective_lang(node);
    let checked = checkedness(node);
    let node = node.borrow();
    let HtmlNodeType::Element {
        tag_name,
        attributes,
    } = &node.value
    else {
        return None;
    };
    Some(ElementInfo {
        tag_name: tag_name.as_str().into(),
        id: attributes
            .iter()
            .find(|attribute| attribute.name.eq_ignore_ascii_case("id"))
            .map(|attribute| Arc::from(attribute.value.as_str())),
        classes: attributes
            .iter()
            .find(|attribute| attribute.name.eq_ignore_ascii_case("class"))
            .map(|attribute| {
                attribute
                    .value
                    .split_whitespace()
                    .map(Arc::<str>::from)
                    .collect()
            })
            .unwrap_or_default(),
        attributes: attributes
            .iter()
            .map(|attribute| {
                (
                    Arc::<str>::from(attribute.name.as_str()),
                    Arc::<str>::from(attribute.value.as_str()),
                )
            })
            .collect(),
        element_index: 1,
        element_count: 1,
        type_index: 1,
        type_count: 1,
        previous_siblings: ElementChain::default(),
        has_parent,
        is_empty,
        lang,
        checked,
        hovered: false,
        active: false,
        shadow_root_id: None,
        slotted_root: None,
    })
}

// TODO: temporary handling of ES modules as classic scripts until real ES
// module support exists (module graph, import/export, top-level await,
// strict mode, CORS, etc.). Remove once proper module loading is implemented.
fn is_classic_javascript_type(script_type: &str) -> bool {
    if script_type.is_empty() {
        return true;
    }

    matches!(
        script_type.to_ascii_lowercase().as_str(),
        "text/javascript"
            | "application/javascript"
            | "text/ecmascript"
            | "application/ecmascript"
            | "application/x-javascript"
            | "module"
    )
}

pub struct Parser<'a> {
    tokenizer: Tokenizer<'a>,
    tree: DomTree,
    stack: Vec<Rc<RefCell<TreeNode<HtmlNodeType>>>>,
    tag_stack: Vec<String>,
    special_text_mode: Option<String>, // script/style/noscript 用
    scripting_mode: ScriptingMode,
}

impl<'a> Parser<'a> {
    pub fn new(input: &'a str) -> Self {
        let document = Tree::new(HtmlNodeType::Document);

        Self {
            tokenizer: Tokenizer::new(input),
            tree: document.clone(),
            stack: vec![document.root],
            tag_stack: vec![],
            special_text_mode: None,
            scripting_mode: ScriptingMode::default(),
        }
    }

    /// Sets the scripting mode used while parsing `<noscript>` contents.
    pub fn with_scripting_mode(mut self, mode: ScriptingMode) -> Self {
        self.scripting_mode = mode;
        self
    }

    /// Parses `input` as a fragment (the `innerHTML` algorithm), not as a
    /// whole document. The returned tree's root is a `DocumentFragment`
    /// holding the fragment's children in order, whitespace text nodes
    /// included: no implied `<html>`/`<head>`/`<body>` is wrapped around
    /// them and [`split_head_and_body`] never drops a whitespace-only node.
    /// Templates in the fragment still own their content fragment.
    ///
    /// This matters beyond fidelity: template-driven frameworks (Svelte 5)
    /// count siblings between comment anchors (`nextSibling` steps), and a
    /// dropped space shifts every anchor after it onto the wrong node.
    pub fn parse_fragment(&mut self) -> DomTree {
        self.parse_inner(true)
    }

    pub fn parse(&mut self) -> DomTree {
        self.parse_inner(false)
    }

    fn parse_inner(&mut self, fragment: bool) -> DomTree {
        if fragment {
            let root = Tree::new(HtmlNodeType::DocumentFragment);
            self.stack = vec![Rc::clone(&root.root)];
            self.tree = root;
        }
        loop {
            let token = {
                let mut tokenizer = std::mem::take(&mut self.tokenizer);
                let token = tokenizer.next_token();
                let token = match token {
                    Some(t) => t.into_owned_static(),
                    None => break,
                };
                self.tokenizer = tokenizer;
                token
            };

            log::debug!(target:"HtmlParser::Token" ,"Processing token: {token:?}");
            match token {
                Token::StartTag { .. } => self.handle_start_tag(token),
                Token::EndTag { .. } => self.handle_end_tag(token),
                Token::Doctype { .. } => self.handle_doctype(token),
                Token::Comment(_) => self.handle_comment(token),
                Token::Text(_) => self.handle_text(token),
            }
        }
        if fragment {
            return DomTree::from_root(Rc::clone(&self.tree.root));
        }
        self.autofill_elements();
        apply_suspense_replacements(&self.tree);

        self.tree.clone()
    }

    fn handle_start_tag(&mut self, token: Token<'a>) {
        if let Token::StartTag {
            name,
            attributes,
            self_closing,
        } = token
        {
            let name: String = name.into_owned();
            let attributes: Vec<OwnedAttribute> = attributes
                .into_iter()
                .map(|attr| OwnedAttribute {
                    name: attr.name.into_owned(),
                    value: attr.value.into_owned(),
                })
                .collect();
            let mut parent = Rc::clone(self.stack.last().unwrap());
            if self.special_text_mode.is_some() {
                // TODO:
                // attributes, self_closing
                TreeNode::add_child_value(&parent, HtmlNodeType::Text(format!("<{}>", name)));
                return;
            }

            // Row and cell end tags are optional, including in innerHTML
            // fragments. Never close a row belonging to an outer table.
            if matches!(name.as_str(), "tr" | "td" | "th") {
                let close = self
                    .tag_stack
                    .iter()
                    .rev()
                    .take_while(|tag| {
                        !matches!(
                            tag.as_str(),
                            "table" | "thead" | "tbody" | "tfoot" | "template"
                        )
                    })
                    .find(|tag| {
                        if name == "tr" {
                            *tag == "tr"
                        } else {
                            matches!(tag.as_str(), "td" | "th" | "tr")
                        }
                    });
                if let Some(tag) = close
                    && (name == "tr" || tag != "tr")
                {
                    self.handle_end_tag(Token::EndTag {
                        name: Cow::Owned(tag.clone()),
                    });
                    parent = Rc::clone(self.stack.last().unwrap());
                }
            }

            // Table-context auto-insertion: a <tbody> is implied around
            // <tr>/<td>/<th> (and sections around <caption>/<col>/<colgroup>)
            // inserted directly into a <table>.
            if matches!(name.as_str(), "tr" | "td" | "th")
                && let Some(top) = self.stack.last()
                && top
                    .borrow()
                    .value
                    .tag_name()
                    .is_some_and(|t| t.eq_ignore_ascii_case("table"))
            {
                let tbody = TreeNode::add_child_value(
                    &parent,
                    HtmlNodeType::Element {
                        tag_name: "tbody".to_string(),
                        attributes: Vec::new(),
                    },
                );
                self.tag_stack.push("tbody".to_string());
                self.stack.push(tbody);
                parent = Rc::clone(self.stack.last().unwrap());
            }

            if matches!(name.as_str(), "td" | "th")
                && self
                    .tag_stack
                    .last()
                    .is_some_and(|tag| matches!(tag.as_str(), "thead" | "tbody" | "tfoot"))
            {
                parent = TreeNode::add_child_value(
                    &parent,
                    HtmlNodeType::Element {
                        tag_name: "tr".into(),
                        attributes: Vec::new(),
                    },
                );
                self.tag_stack.push("tr".into());
                self.stack.push(Rc::clone(&parent));
            }

            // noscript は scripting フラグに応じて特別な処理を行う
            if name == "noscript" {
                self.handle_noscript(attributes);
                return;
            }

            // <template> keeps its children in a DocumentFragment
            // (template.content). The contents are inert: layout and script
            // collection never descend into the fragment.
            if name == "template" {
                let template = TreeNode::add_child_value(
                    &parent,
                    HtmlNodeType::Element {
                        tag_name: name.clone(),
                        attributes,
                    },
                );
                let content = TreeNode::new(HtmlNodeType::DocumentFragment);
                TreeNode::add_child(&template, Rc::clone(&content));
                self.tag_stack.push(name);
                // Push the template element (for end-tag matching) and the
                // fragment on top, so contents are inserted into the fragment.
                self.stack.push(Rc::clone(&template));
                self.stack.push(content);
                return;
            }

            while self.check_start_tag_with_invalid_nesting(&name, &parent) {
                if let HtmlNodeType::Element { tag_name, .. } = &parent.borrow().value {
                    log::info!(target:"HtmlParser::AutoClosing" ,"Auto-closing tag: <{}> to allow <{}> inside it.", tag_name, name);
                    self.handle_end_tag(Token::EndTag {
                        name: Cow::Owned(tag_name.clone()),
                    });
                }
                parent = Rc::clone(self.stack.last().unwrap());
            }

            let new_node = TreeNode::add_child_value(
                &parent,
                HtmlNodeType::Element {
                    tag_name: name.clone(),
                    attributes,
                },
            );

            // script/style は special mode に
            if name == "script" || name == "style" {
                self.special_text_mode = Some(name.clone());
            }

            // HTML の void 要素は自行終了扱い（stack に push しない）
            let is_void = matches!(
                name.as_str(),
                "area"
                    | "base"
                    | "br"
                    | "col"
                    | "embed"
                    | "hr"
                    | "img"
                    | "input"
                    | "link"
                    | "meta"
                    | "param"
                    | "source"
                    | "track"
                    | "wbr"
            );
            // Self-closing タグは stack に push しない
            if !self_closing && !is_void {
                self.tag_stack.push(name.clone());
                self.stack.push(new_node);
                log::debug!(target:"HtmlParser::Stack" ,"Stack len: {}, +Pushed <{}> to stack.", self.stack.len(), name);
            }
        }
    }

    fn handle_noscript(&mut self, attributes: Vec<OwnedAttribute>) {
        let in_head = self
            .stack
            .last()
            .and_then(|node| node.borrow().value.tag_name().map(str::to_string))
            .is_some_and(|tag| tag.eq_ignore_ascii_case("head"));

        if in_head {
            self.handle_noscript_in_head(attributes);
        } else {
            self.handle_noscript_in_body(attributes);
        }
    }

    /// 現時点では body と同じ扱い（scripting 有効なら raw text）で、
    /// spec の "in head noscript" 挿入モード（link/meta/style の処理など）は
    /// head の挿入モードを導入した際に実装する。
    fn handle_noscript_in_head(&mut self, attributes: Vec<OwnedAttribute>) {
        match self.scripting_mode {
            ScriptingMode::Enabled => self.parse_noscript_as_raw_text(attributes),
            ScriptingMode::Disabled => self.parse_noscript_as_html(attributes),
        }
    }

    /// scripting 有効なら raw text
    /// scripting 無効なら 通常の HTML
    fn handle_noscript_in_body(&mut self, attributes: Vec<OwnedAttribute>) {
        match self.scripting_mode {
            ScriptingMode::Enabled => self.parse_noscript_as_raw_text(attributes),
            ScriptingMode::Disabled => self.parse_noscript_as_html(attributes),
        }
    }

    /// `<noscript>` の内容を raw text としてパースする
    fn parse_noscript_as_raw_text(&mut self, attributes: Vec<OwnedAttribute>) {
        self.push_element("noscript", attributes);
        self.special_text_mode = Some("noscript".to_string());
    }

    /// `<noscript>` の内容を通常の HTML としてパースする
    fn parse_noscript_as_html(&mut self, attributes: Vec<OwnedAttribute>) {
        self.push_element("noscript", attributes);
    }

    /// 要素を生成して stack に push する。
    fn push_element(&mut self, name: &str, attributes: Vec<OwnedAttribute>) {
        let parent = Rc::clone(self.stack.last().unwrap());
        let node = TreeNode::add_child_value(
            &parent,
            HtmlNodeType::Element {
                tag_name: name.to_string(),
                attributes,
            },
        );
        self.tag_stack.push(name.to_string());
        self.stack.push(node);
    }

    fn handle_end_tag(&mut self, token: Token<'a>) {
        if let Token::EndTag { ref name } = token {
            // special mode を解除
            if self.special_text_mode.as_deref() == Some(name.as_ref()) {
                self.special_text_mode = None;
            }

            if self.special_text_mode.is_some() {
                let parent = Rc::clone(self.stack.last().unwrap());
                TreeNode::add_child_value(&parent, HtmlNodeType::Text(format!("</{}>", name)));
                return;
            }

            let name: String = name.to_string();
            if self.tag_stack.contains(&name) {
                while let Some(top) = self.stack.pop() {
                    if let HtmlNodeType::Element { tag_name, .. } = &top.borrow().value {
                        self.tag_stack.pop();
                        if tag_name == &name {
                            log::debug!(target:"HtmlParser::Stack" ,"Stack len: {}, -Popped </{}> from stack.", self.stack.len(), name);
                            break;
                        } else {
                            log::debug!(target:"HtmlParser::Stack" ,"Stack len: {}, Unmatched end tag: </{}>, Find <{}>", self.stack.len(), name, tag_name);
                        }
                    }
                }
            } else {
                let parent = Rc::clone(self.stack.last().unwrap());
                TreeNode::add_child_value(
                    &parent,
                    HtmlNodeType::InvalidNode(
                        format!("{token:?}"),
                        format!("No matching start tag for </{}>", name),
                    ),
                );
                log::debug!(target:"HtmlParser::Invalid" ,"Invalid end tag: </{}>", name);
            }
        }
    }

    fn handle_text(&mut self, token: Token<'a>) {
        if let Token::Text(data) = token {
            let parent = Rc::clone(self.stack.last().unwrap());

            // special mode 中はそのままテキスト追加
            if self.special_text_mode.is_some() {
                TreeNode::add_child_value(&parent, HtmlNodeType::Text(data.into_owned()));
                return;
            }

            TreeNode::add_child_value(&parent, HtmlNodeType::Text(data.into_owned()));
        }
    }

    fn handle_comment(&mut self, token: Token<'a>) {
        if let Token::Comment(data) = token {
            let parent = Rc::clone(self.stack.last().unwrap());
            TreeNode::add_child_value(&parent, HtmlNodeType::Comment(data.into_owned()));
        }
    }

    fn handle_doctype(&mut self, token: Token<'a>) {
        if let Token::Doctype {
            name,
            public_id,
            system_id,
            ..
        } = token
        {
            let parent = Rc::clone(self.stack.last().unwrap());
            TreeNode::add_child_value(
                &parent,
                HtmlNodeType::Doctype {
                    name: name.map(|c| c.into_owned()),
                    public_id: public_id.map(|c| c.into_owned()),
                    system_id: system_id.map(|c| c.into_owned()),
                },
            );
        }
    }

    fn check_start_tag_with_invalid_nesting(
        &self,
        name: &String,
        parent: &Rc<RefCell<TreeNode<HtmlNodeType>>>,
    ) -> bool {
        if let HtmlNodeType::Element { tag_name, .. } = &parent.borrow().value {
            // <html> 以外の中に <body> が来た場合、そのタグを閉じる
            if tag_name != "html" && name == "body" {
                println!("here we can see 「お行儀の悪いコード」");
                return true;
            }
            // <p> の中に <p> が来た場合、前の <p> を閉じる
            if tag_name == "p" && name == "p" {
                return true;
            }
            // <li> の中に <li> が来た場合、前の <li> を閉じる
            if tag_name == "li" && name == "li" {
                return true;
            }
            // <a> の中に <a> が来た場合、前の <a> を閉じる
            if tag_name == "a" && name == "a" {
                return true;
            }
            // <dt> の中に <dt> または <dd> が来た場合、前の <dt> を閉じる
            if tag_name == "dt" && (name == "dt" || name == "dd") {
                return true;
            }
            // <dd> の中に <dt> または <dd> が来た場合、前の <dd> を閉じる
            if tag_name == "dd" && (name == "dt" || name == "dd") {
                return true;
            }
            // <option> の中に <option> が来た場合、前の <option> を閉じる
            if tag_name == "option" && name == "option" {
                return true;
            }
            // <p> の中にブロック要素が来た場合、前の <p> を閉じる
            if matches!(
                tag_name.as_str(),
                "p" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6"
            ) && html_util::is_block_level_element(name)
            {
                return true;
            }
        }
        false
    }

    /// DOCTYPE宣言、html, head, body 要素が存在しない場合に補完する
    fn autofill_elements(&mut self) {
        let root = Rc::clone(&self.stack[0]);
        let html_node = root
            .borrow()
            .children()
            .iter()
            .find(|c| {
                matches!(&c.borrow().value, HtmlNodeType::Element { tag_name, .. } if tag_name.eq_ignore_ascii_case("html"))
            })
            .map(Rc::clone);
        if let Some(html_node) = html_node {
            // <html> が明示されている場合でも head/body が無ければ補完する
            let has_head_and_body = {
                let children = html_node.borrow().children().to_vec();
                let has_head = children.iter().any(|c| {
                    matches!(&c.borrow().value, HtmlNodeType::Element { tag_name, .. } if tag_name.eq_ignore_ascii_case("head"))
                });
                let has_body = children.iter().any(|c| {
                    matches!(&c.borrow().value, HtmlNodeType::Element { tag_name, .. } if tag_name.eq_ignore_ascii_case("body"))
                });
                has_head && has_body
            };
            if !has_head_and_body {
                let children = html_node.borrow().children().to_vec();
                let (head_node, body_node, head_content, body_content) =
                    split_head_and_body(children);
                let head_node = match head_node {
                    Some(node) => node,
                    None => TreeNode::new(HtmlNodeType::Element {
                        tag_name: "head".to_string(),
                        attributes: vec![],
                    }),
                };
                let body_node = match body_node {
                    Some(node) => node,
                    None => TreeNode::new(HtmlNodeType::Element {
                        tag_name: "body".to_string(),
                        attributes: vec![],
                    }),
                };
                html_node.borrow_mut().clear_children();
                TreeNode::add_child(&html_node, Rc::clone(&head_node));
                TreeNode::add_child(&html_node, Rc::clone(&body_node));
                for node in head_content {
                    TreeNode::add_child(&head_node, node);
                }
                for node in body_content {
                    TreeNode::add_child(&body_node, node);
                }
            }
            return;
        }

        // <html> が無い場合: ドキュメント直下のノードを head/body に振り分けて
        // 暗示的な <html> で包む。既存の <head>/<body> 要素はそのまま再利用する。
        let mut doctype_node = None;
        let mut orphan_nodes = Vec::new();
        let root_children = root.borrow().children().to_vec();
        for child in root_children {
            let is_doctype = matches!(&child.borrow().value, HtmlNodeType::Doctype { .. });
            if is_doctype {
                doctype_node = Some(child);
            } else {
                orphan_nodes.push(child);
            }
        }

        root.borrow_mut().clear_children();

        if let Some(dt) = doctype_node {
            TreeNode::add_child(&root, dt);
        } else {
            TreeNode::add_child_value(
                &root,
                HtmlNodeType::Doctype {
                    name: Some("html".to_string()),
                    public_id: None,
                    system_id: None,
                },
            );
        }

        let html_node = TreeNode::add_child_value(
            &root,
            HtmlNodeType::Element {
                tag_name: "html".to_string(),
                attributes: vec![],
            },
        );

        let (head_node, body_node, head_content, body_content) = split_head_and_body(orphan_nodes);
        let head_node = match head_node {
            Some(node) => node,
            None => TreeNode::new(HtmlNodeType::Element {
                tag_name: "head".to_string(),
                attributes: vec![],
            }),
        };
        let body_node = match body_node {
            Some(node) => node,
            None => TreeNode::new(HtmlNodeType::Element {
                tag_name: "body".to_string(),
                attributes: vec![],
            }),
        };

        TreeNode::add_child(&html_node, Rc::clone(&head_node));
        TreeNode::add_child(&html_node, Rc::clone(&body_node));

        for node in head_content {
            TreeNode::add_child(&head_node, node);
        }
        for node in body_content {
            TreeNode::add_child(&body_node, node);
        }
    }
}

/// Returns true if `node` is nested inside a `<template>` element.
///
/// Template contents are inert, so this excludes them from collectable
/// things such as document classic scripts. The `<template>` element
/// itself is *not* considered inside (it is a normal element).
fn is_inside_template(node: &NodeRef<HtmlNodeType>) -> bool {
    let mut current = node.borrow().parent();
    while let Some(n) = current {
        if n.borrow().value.tag_name() == Some("template") {
            return true;
        }
        current = n.borrow().parent();
    }
    false
}

/// Applies Reddit-style `<suspense-replace>` streaming-SSR swaps.
///
/// Reddit (and other suspense-based frontends) stream pages as:
///
/// ```html
/// <suspense-placeholder id="s_1">…skeleton…</suspense-placeholder>
/// <template for="s_1">…real content (shreddit-feed, posts)…</template>
/// <suspense-replace target="#s_1" template="template[for=s_1]"></suspense-replace>
/// ```
///
/// The real content lives inside a `<template>`, which is inert per the HTML
/// spec, and their client script swaps it into the placeholder on load. Since
/// real posts are only reachable after that swap, the parser performs it
/// eagerly: each placeholder is replaced by a deep clone of the matching
/// template's fragment children, and the `<suspense-replace>` markers are
/// dropped. Pages without this pattern are unaffected.
fn apply_suspense_replacements(tree: &DomTree) {
    // Collect (target_id, template_selector) from every <suspense-replace>.
    let replacements: Vec<(String, String)> = tree
        .find_all(|n| n.tag_name() == Some("suspense-replace"))
        .iter()
        .filter_map(|node| {
            let n = node.borrow();
            let target = n.value.get_attr("target")?.trim().to_string();
            let template = n.value.get_attr("template")?.trim().to_string();
            Some((target, template))
        })
        .collect();
    if replacements.is_empty() {
        return;
    }

    // The `template` attribute value is a selector of the shape
    // `template[for=<id>]`; extract the id once per replacement.
    for (target, template_selector) in replacements {
        let template_id = template_selector
            .strip_prefix("template[for=")
            .and_then(|rest| rest.strip_suffix(']'))
            .map(str::to_string);
        let Some(template_id) = template_id else {
            log::warn!(
                target: "HtmlParser::Suspense",
                "unsupported suspense-replace template selector: {template_selector}"
            );
            continue;
        };

        // Source content: the <template for=...>'s DocumentFragment child.
        let fragment = tree
            .find_all(|n| n.tag_name() == Some("template"))
            .iter()
            .find(|node| {
                node.borrow()
                    .value
                    .get_attr("for")
                    .is_some_and(|f| f == template_id)
            })
            .and_then(|template| {
                template.borrow().children().first().and_then(|first| {
                    let is_fragment =
                        matches!(&first.borrow().value, HtmlNodeType::DocumentFragment);
                    is_fragment.then(|| Rc::clone(first))
                })
            });
        let Some(fragment) = fragment else {
            log::warn!(
                target: "HtmlParser::Suspense",
                "suspense-replace target {target}: no <template for={template_id}> content"
            );
            continue;
        };

        // Destination: the placeholder element with the target id.
        let Some(placeholder) = find_element_by_id(tree, target.trim_start_matches('#')) else {
            continue;
        };
        let Some(placeholder_parent) = placeholder.borrow().parent() else {
            continue;
        };

        // Insert a deep clone of every fragment child at the placeholder's
        // position, then drop the placeholder (and its skeleton contents).
        let fragment_children: Vec<_> = fragment.borrow().children().to_vec();
        let mut all_inserted = true;
        for child in fragment_children {
            let clone = deep_clone_subtree(&child);
            all_inserted &= TreeNode::insert_before(&placeholder_parent, clone, &placeholder);
        }
        if all_inserted {
            TreeNode::remove_child(&placeholder_parent, &placeholder);
        }

        // Remove the <suspense-replace> marker element itself.
        let marker = tree
            .find_all(|n| n.tag_name() == Some("suspense-replace"))
            .into_iter()
            .find(|node| {
                node.borrow()
                    .value
                    .get_attr("target")
                    .is_some_and(|t| t.trim() == target)
            });
        if let Some(marker) = marker {
            let marker_parent = marker.borrow().parent();
            if let Some(marker_parent) = marker_parent {
                TreeNode::remove_child(&marker_parent, &marker);
            }
        }
    }
}

/// Finds an element by `id` anywhere in the tree (outside templates).
fn find_element_by_id(tree: &DomTree, id: &str) -> Option<NodeRef<HtmlNodeType>> {
    tree.find_all(|n| n.tag_name().is_some() && n.get_attr("id").is_some_and(|v| v == id))
        .iter()
        .find(|node| !is_inside_template(node))
        .map(Rc::clone)
}

/// Deep-clones a subtree, dropping parent links.
fn deep_clone_subtree(node: &NodeRef<HtmlNodeType>) -> NodeRef<HtmlNodeType> {
    let clone = TreeNode::new(node.borrow().value.clone());
    for child in node.borrow().children() {
        let cloned_child = deep_clone_subtree(child);
        TreeNode::add_child(&clone, cloned_child);
    }
    clone
}

/// 要素が head 内にのみ置ける要素 (meta, title, link, style, script, ...) か
fn is_head_only_element(tag_name: &str) -> bool {
    matches!(
        tag_name.to_ascii_lowercase().as_str(),
        "base"
            | "basefont"
            | "bgsound"
            | "link"
            | "meta"
            | "noscript"
            | "script"
            | "style"
            | "template"
            | "title"
    )
}

/// ドキュメント直下 (または <html> 直下) のノード列を head 側と body 側に
/// 振り分ける。既存の <head>/<body> 要素があればそれをそのまま返し、
/// 無ければ None を返す (呼び出し側が新規作成する)。
type HeadBodySplit = (
    Option<NodeRef<HtmlNodeType>>,
    Option<NodeRef<HtmlNodeType>>,
    Vec<NodeRef<HtmlNodeType>>,
    Vec<NodeRef<HtmlNodeType>>,
);

/// - 既存の <head> より前の head 系要素・コメント・空白テキストは head へ
/// - <body> が現れるまでの head 系要素は head へ
/// - それ以降のノードはすべて body へ
///
///   と振り分ける。空白のみのテキストノードは破棄する。
fn split_head_and_body(nodes: Vec<NodeRef<HtmlNodeType>>) -> HeadBodySplit {
    let mut head_node: Option<NodeRef<HtmlNodeType>> = None;
    let mut body_node: Option<NodeRef<HtmlNodeType>> = None;
    let mut head_content: Vec<NodeRef<HtmlNodeType>> = Vec::new();
    let mut body_content: Vec<NodeRef<HtmlNodeType>> = Vec::new();
    let mut body_started = false;

    for node in nodes {
        enum Slot {
            Head,
            Body,
            HeadContent,
            BodyContent,
            Drop,
        }
        let slot = match &node.borrow().value {
            HtmlNodeType::Element { tag_name, .. }
                if tag_name.eq_ignore_ascii_case("head") && head_node.is_none() =>
            {
                Slot::Head
            }
            HtmlNodeType::Element { tag_name, .. }
                if tag_name.eq_ignore_ascii_case("body") && body_node.is_none() =>
            {
                Slot::Body
            }
            HtmlNodeType::Element { tag_name, .. }
                if is_head_only_element(tag_name) && body_node.is_none() && !body_started =>
            {
                Slot::HeadContent
            }
            HtmlNodeType::Text(text) if text.trim().is_empty() => Slot::Drop,
            // Comments are meaningful anchors (Svelte keeps them in template
            // fragments), so they must survive the head/body split. They do not
            // start the body, so a following <meta> still stays in the head.
            HtmlNodeType::Comment(_) if body_started => Slot::BodyContent,
            HtmlNodeType::Comment(_) => Slot::HeadContent,
            _ => Slot::BodyContent,
        };
        if matches!(slot, Slot::Body | Slot::BodyContent) {
            body_started = true;
        }
        match slot {
            Slot::Head => head_node = Some(node),
            Slot::Body => body_node = Some(node),
            Slot::HeadContent => head_content.push(node),
            Slot::BodyContent => body_content.push(node),
            Slot::Drop => {}
        }
    }

    (head_node, body_node, head_content, body_content)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(html: &str) -> DomTree {
        Parser::new(html).parse()
    }

    #[test]
    fn wide_table_queries_keep_document_order_and_structural_matches() {
        let dom = parse(&format!(
            "<table>{}<tr id='last'><td></table>",
            "<tr><td>".repeat(512)
        ));
        assert_eq!(dom.query_selector_all("tr, td").len(), 1026);
        let last = dom.query_selector("tr#last").unwrap();
        assert!(Rc::ptr_eq(
            &last,
            &dom.query_selector("tr:last-child").unwrap()
        ));
    }

    #[test]
    fn omitted_table_end_tags_produce_sibling_rows_and_cells() {
        let dom = parse("<table><tr><td>a<th>b<tr><td><table><tr><td>x</table><td>c</table>");
        let rows = dom.get_elements_by_tag_name("tr");
        assert_eq!(rows.len(), 3);
        assert_eq!(children_of(&rows[0]).len(), 2);
        assert_eq!(children_of(&rows[1]).len(), 2);
        assert_eq!(children_of(&rows[2]).len(), 1);
        let fragment = parse("<tr><td><tr><td>");
        assert_eq!(fragment.root.borrow().children().len(), 2);
        let header = parse("<table><thead><th>a<th>b</thead></table>");
        let rows = header.get_elements_by_tag_name("tr");
        assert_eq!(rows.len(), 1);
        assert_eq!(children_of(&rows[0]).len(), 2);
    }

    fn tag_of(node: &NodeRef<HtmlNodeType>) -> Option<String> {
        node.borrow()
            .value
            .tag_name()
            .map(|t| t.to_ascii_lowercase())
    }

    fn children_of(node: &NodeRef<HtmlNodeType>) -> Vec<NodeRef<HtmlNodeType>> {
        node.borrow().children().to_vec()
    }

    fn find_first_fragment(node: &NodeRef<HtmlNodeType>) -> NodeRef<HtmlNodeType> {
        children_of(node)
            .into_iter()
            .find(|c| matches!(c.borrow().value, HtmlNodeType::DocumentFragment))
            .expect("template must own a DocumentFragment")
    }

    #[test]
    fn checkedness_falls_back_to_the_attribute_but_live_state_wins() {
        let tree = parse(r#"<input id="a" checked><input id="b">"#);

        // The `checked` attribute seeds the initial value.
        let marked = tree.query_selector("#a").expect("marked input");
        assert!(checkedness(&marked));

        let plain = tree.query_selector("#b").expect("plain input");
        assert!(!checkedness(&plain));

        // The live state overrides the attribute in both directions.
        plain.borrow().set_checkedness(true);
        assert!(checkedness(&plain));
        marked.borrow().set_checkedness(false);
        assert!(!checkedness(&marked));
        // ...and writing the live state leaves the attribute alone.
        assert!(marked.borrow().value.get_attr("checked").is_some());
    }

    #[test]
    fn empty_and_first_child_respect_the_tree_shape() {
        let tree = parse("<html><head></head><body><p>hi</p><p>  </p></body></html>");

        // The document above `<html>` is not a parent element, so the root
        // element must not match the structural pseudo-classes.
        let root = tree.query_selector("html").expect("root element");
        assert!(DomTree::element_matches_selector(&root, "html"));
        for selector in [
            ":first-child",
            ":last-child",
            ":only-child",
            ":first-of-type",
            ":last-of-type",
            ":only-of-type",
        ] {
            assert!(
                !DomTree::element_matches_selector(&root, selector),
                "{selector} matched the parentless root element"
            );
        }
        // The document node itself is not an element, so nothing matches it.
        assert!(!DomTree::element_matches_selector(
            &tree.root,
            ":first-child"
        ));

        // `<head>` has no children, `<body>` has elements, and a text node with
        // data keeps an element from being `:empty`.
        let head = tree.query_selector("head").expect("head");
        let body = tree.query_selector("body").expect("body");
        assert!(DomTree::element_matches_selector(&head, ":empty"));
        assert!(!DomTree::element_matches_selector(&body, ":empty"));

        let paragraphs = tree.query_selector_all("p");
        assert_eq!(paragraphs.len(), 2);
        assert!(!DomTree::element_matches_selector(&paragraphs[0], ":empty"));
        // Whitespace-only text still counts, per the HTML definition of `:empty`.
        assert!(!DomTree::element_matches_selector(&paragraphs[1], ":empty"));
    }

    #[test]
    fn lang_pseudo_class_is_inherited_from_the_nearest_ancestor() {
        let tree = parse(r#"<div lang="en-GB"><p><em>x</em></p></div><div lang="fr"></div>"#);

        let british = tree.query_selector("div[lang]").expect("outer div");
        let descendant = tree.query_selector("em").expect("descendant");
        let french = tree
            .query_selector_all("div")
            .into_iter()
            .nth(1)
            .expect("second div");

        assert!(DomTree::element_matches_selector(&british, ":lang(en)"));
        assert!(DomTree::element_matches_selector(&descendant, ":lang(en)"));
        assert!(!DomTree::element_matches_selector(&descendant, ":lang(fr)"));
        assert!(!DomTree::element_matches_selector(&french, ":lang(en)"));
    }

    #[test]
    fn template_contents_go_into_its_content_fragment() {
        let tree = parse(r#"<template><div id="x">hi</div></template>"#);
        let template = tree
            .query_selector("template")
            .expect("template must be in the document");
        assert_eq!(tag_of(&template).as_deref(), Some("template"));

        let fragment = find_first_fragment(&template);
        let content = children_of(&fragment);
        assert_eq!(content.len(), 1);
        assert_eq!(tag_of(&content[0]).as_deref(), Some("div"));

        // Nothing leaks to the page: <div id="x"> lives only inside the
        // template, so document-wide queries never find it.
        assert!(tree.query_selector("#x").is_none());
        let body = tree.query_selector("html > body").unwrap();
        assert!(
            !children_of(&body)
                .iter()
                .any(|c| tag_of(c).as_deref() == Some("div"))
        );

        let text = DomTree::inner_text(&content[0]);
        assert_eq!(text, "hi");
    }

    #[test]
    fn scripts_inside_template_are_inert() {
        let tree = parse(r#"<template><script>leak()</script></template><script>ok()</script>"#);
        let scripts = tree.collect_classic_scripts();
        assert_eq!(
            scripts,
            vec![ClassicScriptSource::Inline("ok()".to_string())]
        );
    }

    #[test]
    fn nested_templates_own_separate_fragments() {
        let tree = parse(r#"<template><template><b>deep</b></template><i>x</i></template>"#);

        // The inner template lives in inert content, so only the outer one is
        // reachable from document-level queries (matching browsers).
        let templates = tree.get_elements_by_tag_name("template");
        assert_eq!(templates.len(), 1);

        let outer = Rc::clone(&templates[0]);
        let outer_fragment = find_first_fragment(&outer);
        let outer_children = children_of(&outer_fragment);
        // Inner template element and the trailing <i>, in order.
        assert_eq!(outer_children.len(), 2);
        assert_eq!(tag_of(&outer_children[0]).as_deref(), Some("template"));
        assert_eq!(tag_of(&outer_children[1]).as_deref(), Some("i"));

        let inner_fragment = find_first_fragment(&outer_children[0]);
        let inner_children = children_of(&inner_fragment);
        assert_eq!(inner_children.len(), 1);
        assert_eq!(tag_of(&inner_children[0]).as_deref(), Some("b"));
        assert_eq!(DomTree::inner_text(&inner_children[0]), "deep");
    }

    #[test]
    fn template_in_head_stays_in_head() {
        let tree = parse(r#"<template><title>t</title></template>"#);
        let template = tree
            .query_selector("html > head > template")
            .expect("template in head stays in head");
        // The <title> is inert template content: unreachable from the document.
        assert!(tree.query_selector("title").is_none());
        assert_eq!(DomTree::inner_text(&find_first_fragment(&template)), "t");
    }

    #[test]
    fn fragment_keeps_whitespace_text_nodes_between_anchors() {
        let tree = Parser::new("<!----> <!----> <!----> <main><div><!----></div></main> <!---->")
            .parse_fragment();
        assert!(matches!(
            tree.root.borrow().value,
            HtmlNodeType::DocumentFragment
        ));
        let kids = children_of(&tree.root);
        assert_eq!(kids.len(), 9);
        let shape: Vec<String> = kids
            .iter()
            .map(|k| match &k.borrow().value {
                HtmlNodeType::Comment(_) => "#comment".to_string(),
                HtmlNodeType::Text(t) => format!("#text:{t}"),
                HtmlNodeType::Element { tag_name, .. } => tag_name.clone(),
                other => format!("{other:?}"),
            })
            .collect();
        assert_eq!(
            shape,
            vec![
                "#comment", "#text: ", "#comment", "#text: ", "#comment", "#text: ", "main",
                "#text: ", "#comment"
            ]
        );
    }
}
