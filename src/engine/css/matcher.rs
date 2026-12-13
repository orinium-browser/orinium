//! CSSセレクターマッチング処理。DOM要素とセレクターの照合を行う。

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::{Arc, OnceLock};

use crate::engine::css::parser::AttributeSelectorOperator;

use super::parser::{Combinator, ComplexSelector, PseudoClass, Selector};

/// A single element's identity as the selector matcher sees it.
///
/// The string-bearing fields are shared through `Arc` because the same element
/// is described many times per layout build: once when its parent builds the
/// sibling list and again inside the ancestor/sibling [`ElementChain`] links.
/// Cheap `Clone` keeps that repeated description from re-cloning every
/// attribute string on the hot path.
#[derive(Debug, Clone, Default)]
pub struct ElementInfo {
    pub tag_name: Arc<str>,
    pub id: Option<Arc<str>>,
    pub classes: Arc<[Arc<str>]>,
    pub attributes: Arc<[(Arc<str>, Arc<str>)]>,
    /// One-based index among element siblings.
    pub element_index: usize,
    /// Number of element siblings including this element.
    pub element_count: usize,
    /// One-based index among siblings with the same tag name.
    pub type_index: usize,
    /// Number of siblings with the same tag name.
    pub type_count: usize,
    /// Element siblings preceding this element in document order, nearest
    /// first. Links are shared through `Arc`, so building it per sibling is
    /// O(1).
    pub previous_siblings: ElementChain,
    /// Whether this element has a parent element.
    ///
    /// The tree root is an element with no parent, and structural
    /// pseudo-classes such as `:first-child` must not match it.
    pub has_parent: bool,
    /// Whether a checkbox or radio is currently checked. This is live
    /// checkedness, not the `checked` content attribute, which is
    /// `defaultChecked` and does not affect `:checked`.
    pub checked: bool,
    /// The language tag in effect for this element: its own `lang` attribute, or
    /// failing that the nearest ancestor's. `:lang()` matches against this.
    pub lang: Option<Arc<str>>,
    /// Whether this element is `:empty` under the Selectors 4 definition:
    /// no element children, and no text node with non-empty data. Comments and
    /// processing instructions do not count.
    pub is_empty: bool,
    /// Whether this element or an ancestor is under the pointer.
    pub hovered: bool,
    /// Whether this element or an ancestor is the active (pressed) target.
    pub active: bool,
    /// Identity of the shadow tree this element lives in, if any. Stylesheets
    /// are scoped by comparing it with the tree that declared them.
    pub shadow_root_id: Option<u64>,
    /// The shadow tree whose slot projects this element, when it is light-DOM
    /// content assigned to a slot (`::slotted()` can reach it).
    pub slotted_root: Option<u64>,
}

/// One link of an [`ElementChain`].
#[derive(Debug)]
struct ChainLink {
    info: ElementInfo,
    /// Ancestors (parent, grandparent, …), shared with the parent's chain.
    next: Option<Arc<ChainLink>>,
    /// Lazily built [`ChainSummary`] covering this link and every link after
    /// it. Shared links compute it once per layout run.
    summary: OnceLock<Box<ChainSummary>>,
}

impl Drop for ChainLink {
    fn drop(&mut self) {
        // The last sibling can own a chain of every previous sibling.
        // Stop at the first link still shared by another selector cursor.
        let mut next = self.next.take();
        while let Some(mut link) = next.and_then(Arc::into_inner) {
            next = link.next.take();
        }
    }
}

/// Tag/id/class strings appearing anywhere along a chain, used to reject
/// descendant and sibling walks without traversing them.
#[derive(Debug, Default, Clone)]
struct ChainSummary {
    tags: HashSet<Box<str>>,
    ids: HashSet<Box<str>>,
    classes: HashSet<Box<str>>,
}

impl ChainSummary {
    fn collect(start: &ChainLink) -> Box<Self> {
        // Reuse an already-built summary further down the chain when present.
        let mut summary = match start.next.as_deref().and_then(|next| next.summary.get()) {
            Some(cached) => (**cached).clone(),
            None => {
                let mut summary = Self::default();
                let mut link = start.next.as_deref();
                while let Some(current) = link {
                    summary.add(&current.info);
                    link = current.next.as_deref();
                }
                summary
            }
        };
        summary.add(&start.info);
        Box::new(summary)
    }

    fn add(&mut self, info: &ElementInfo) {
        self.tags.insert(info.tag_name.as_ref().into());
        if let Some(id) = &info.id {
            self.ids.insert(id.as_ref().into());
        }
        for class in info.classes.iter() {
            self.classes.insert(class.as_ref().into());
        }
    }

    /// Returns `false` only when no element in the chain can satisfy the
    /// non-structural parts of `selector`: a required tag, id or class that
    /// appears nowhere rules every candidate out at once.
    fn could_match(&self, selector: &Selector) -> bool {
        if let Some(tag) = &selector.tag
            && !self.tags.contains(tag.as_str())
        {
            return false;
        }
        if let Some(id) = &selector.id
            && !self.ids.contains(id.as_str())
        {
            return false;
        }
        selector
            .classes
            .iter()
            .all(|class| self.classes.contains(class.as_str()))
    }
}

impl ChainLink {
    /// Summary of this link and every link after it, built on first use.
    fn summary(&self) -> &ChainSummary {
        self.summary.get_or_init(|| ChainSummary::collect(self))
    }
}

/// 右（自分）→ 左（祖先）
///
/// Cloning is O(1) and prepending an element is O(1): descendant chains share
/// their ancestor links through `Arc`.
#[derive(Debug, Clone, Default)]
pub struct ElementChain {
    head: Option<Arc<ChainLink>>,
}

impl ElementChain {
    /// Returns this chain extended with `info` as the innermost element.
    ///
    /// Passing `None` yields an equivalent chain without allocating.
    pub fn prepend(&self, info: Option<ElementInfo>) -> Self {
        match info {
            Some(info) => Self {
                head: Some(Arc::new(ChainLink {
                    info,
                    next: self.head.clone(),
                    summary: OnceLock::new(),
                })),
            },
            None => self.clone(),
        }
    }

    /// The innermost (current) element.
    pub fn first(&self) -> Option<&ElementInfo> {
        self.head.as_deref().map(|link| &link.info)
    }

    /// Builds a chain from elements ordered innermost-first.
    pub fn from_vec(elements: Vec<ElementInfo>) -> Self {
        let mut chain = Self::default();
        for info in elements.into_iter().rev() {
            chain = chain.prepend(Some(info));
        }
        chain
    }

    /// Builds a chain by prepending `elements` in iteration order, so the
    /// last element becomes the nearest link. Feeding siblings in document
    /// order therefore yields a nearest-first chain.
    pub fn from_document_order(elements: impl IntoIterator<Item = ElementInfo>) -> Self {
        let mut chain = Self::default();
        for info in elements {
            chain = chain.prepend(Some(info));
        }
        chain
    }
}

thread_local! {
    /// Parsed arguments of `::slotted(...)` selectors, so the inner selector is
    /// parsed once per spelling instead of once per matched element.
    static SLOTTED_SELECTORS: RefCell<HashMap<String, Rc<Vec<ComplexSelector>>>> =
        RefCell::new(HashMap::new());
}

/// Splits a functional pseudo-element such as `slotted(.a)` into its argument,
/// comparing the function name case-insensitively without allocating.
fn pseudo_argument<'a>(pseudo: &'a str, name: &str) -> Option<&'a str> {
    let body = pseudo.strip_suffix(')')?;
    let prefix = body.get(..name.len() + 1)?;
    if !prefix[..name.len()].eq_ignore_ascii_case(name) || !prefix.ends_with('(') {
        return None;
    }
    Some(&body[name.len() + 1..])
}

/// Builds an element chain (innermost-first) from a chain link.
fn chain_from_link(link: &ChainLink) -> ElementChain {
    let mut elements = Vec::new();
    let mut current = Some(link);
    while let Some(link) = current {
        elements.push(link.info.clone());
        current = link.next.as_deref();
    }
    ElementChain::from_vec(elements)
}

/// Returns the shadow host of `link` if that element exports `part_name` via
/// its `part` attribute. The host is the nearest ancestor outside the element's
/// shadow tree.
fn exported_part_host<'a>(link: &'a ChainLink, part_name: &str) -> Option<&'a ChainLink> {
    let exports = link.info.attributes.iter().any(|(name, value)| {
        name.eq_ignore_ascii_case("part")
            && value
                .split_ascii_whitespace()
                .any(|token| token == part_name)
    });
    if !exports {
        return None;
    }
    let shadow_root_id = link.info.shadow_root_id;
    let mut current = link.next.as_deref();
    while let Some(ancestor) = current {
        if ancestor.info.shadow_root_id == shadow_root_id {
            current = ancestor.next.as_deref();
            continue;
        }
        return Some(ancestor);
    }
    None
}

/// Matches the selector argument of `::slotted(sel)` against a projected
/// element. An unparsable argument never matches, so a malformed rule cannot
/// style unrelated content.
fn slotted_inner_matches(inner: &str, cursor: MatchCursor<'_>) -> bool {
    let selectors = SLOTTED_SELECTORS.with(|cache| {
        let mut cache = cache.borrow_mut();
        if let Some(selectors) = cache.get(inner) {
            return Rc::clone(selectors);
        }
        let parsed = Rc::new(crate::engine::html::parser::parse_query_selectors(inner));
        cache.insert(inner.to_string(), Rc::clone(&parsed));
        parsed
    });
    if selectors.is_empty() {
        return false;
    }
    let chain = chain_from_link(cursor.link);
    selectors.iter().any(|selector| selector.matches(&chain))
}

#[derive(Clone, Copy)]
struct MatchCursor<'a> {
    link: &'a ChainLink,
    /// Link of the sibling being matched when a sibling combinator walks the
    /// preceding siblings; `None` while matching the element itself.
    sibling_link: Option<&'a ChainLink>,
}

/// Whether an element is an `input` whose type makes it a checkbox or a radio,
/// the only inputs that can ever be `:checked`.
fn is_checkable_input(element: &ElementInfo) -> bool {
    if !element.tag_name.eq_ignore_ascii_case("input") {
        return false;
    }
    match element
        .attributes
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("type"))
    {
        Some((_, value)) => {
            let value = value.trim();
            value.eq_ignore_ascii_case("checkbox") || value.eq_ignore_ascii_case("radio")
        }
        // A missing `type` attribute means `type=text`.
        None => false,
    }
}

/// `:lang(<language>)` matches when the element's language tag is exactly the
/// requested one, or a subtag of it: `:lang(en)` matches `en` and `en-GB`, but
/// not `enx`. Comparison is ASCII case-insensitive, as HTML requires.
fn matches_lang(element: &ElementInfo, language: &str) -> bool {
    let Some(tag) = element.lang.as_deref() else {
        return false;
    };
    if tag.eq_ignore_ascii_case(language) {
        return true;
    }
    // Compare the byte prefix safely: `language.len()` may not fall on a char
    // boundary of `tag`, in which case there is no match rather than a panic.
    tag.get(..language.len())
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(language))
        && tag.as_bytes().get(language.len()) == Some(&b'-')
}

fn matches_an_plus_b(index: usize, a: i32, b: i32) -> bool {
    // Widen to `i128` so neither `index - b` nor the modulo/division can
    // overflow for large element indices or extreme `a`/`b` values.
    let index = index as i128;
    let a = i128::from(a);
    let b = i128::from(b);
    if a == 0 {
        return index == b;
    }
    let delta = index - b;
    delta % a == 0 && delta / a >= 0
}

impl Selector {
    /// Matches the non-structural portion of this selector against one element.
    fn matches_base(&self, element: &ElementInfo) -> bool {
        // tag
        if let Some(tag) = &self.tag
            && tag.as_str() != element.tag_name.as_ref()
        {
            return false;
        }

        // id
        if let Some(expected_id) = &self.id {
            match element.id.as_deref() {
                Some(actual_id) if actual_id == expected_id => {}
                _ => return false,
            }
        }

        // class
        for class in &self.classes {
            if !element.classes.iter().any(|c| c.as_ref() == class.as_str()) {
                return false;
            }
        }

        for expected in &self.attributes {
            let actual = element
                .attributes
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case(expected.name.as_str()));

            match (&expected.operator, &expected.value, actual) {
                (AttributeSelectorOperator::Exists, _, Some(_)) => {}
                (
                    AttributeSelectorOperator::Equals,
                    Some(expected_value),
                    Some((_, actual_value)),
                ) if actual_value.as_ref() == expected_value.as_str() => {}
                (
                    AttributeSelectorOperator::Includes,
                    Some(expected_value),
                    Some((_, actual_value)),
                ) if actual_value
                    .split_ascii_whitespace()
                    .any(|value| value == expected_value.as_str()) => {}
                (
                    AttributeSelectorOperator::DashMatch,
                    Some(expected_value),
                    Some((_, actual_value)),
                ) if actual_value.as_ref() == expected_value.as_str()
                    || actual_value
                        .strip_prefix(expected_value.as_str())
                        .is_some_and(|rest| rest.starts_with('-')) => {}
                (
                    AttributeSelectorOperator::Prefix,
                    Some(expected_value),
                    Some((_, actual_value)),
                ) if actual_value.starts_with(expected_value.as_str()) => {}
                (
                    AttributeSelectorOperator::Suffix,
                    Some(expected_value),
                    Some((_, actual_value)),
                ) if actual_value.ends_with(expected_value.as_str()) => {}
                (
                    AttributeSelectorOperator::Substring,
                    Some(expected_value),
                    Some((_, actual_value)),
                ) if actual_value.contains(expected_value.as_str()) => {}

                _ => return false,
            }
        }

        true
    }

    fn matches_pseudo_classes(&self, cursor: MatchCursor<'_>, is_root: bool) -> bool {
        let element = ComplexSelector::element_at(cursor);
        self.pseudo_classes.iter().all(|pseudo| match pseudo {
            PseudoClass::Lang(language) => matches_lang(element, language),
            PseudoClass::Simple(pseudo) => {
                let has_attribute = |name: &str| {
                    element
                        .attributes
                        .iter()
                        .any(|(attribute, _)| attribute.eq_ignore_ascii_case(name))
                };
                let is_form_control = matches!(
                    element.tag_name.as_ref(),
                    "button" | "fieldset" | "input" | "optgroup" | "option" | "select" | "textarea"
                );
                if pseudo.eq_ignore_ascii_case("root") {
                    is_root
                } else if pseudo.eq_ignore_ascii_case("defined") {
                    // Custom element tag names always contain a hyphen
                    // (HTML spec), so an element with no hyphen is a
                    // defined standard element. This keeps `:not(:defined)`
                    // selectors (e.g. reddit's `visibility: hidden` on
                    // unhydrated custom elements) from matching the whole
                    // document tree.
                    !element.tag_name.contains('-')
                } else if pseudo.eq_ignore_ascii_case("link")
                    || pseudo.eq_ignore_ascii_case("any-link")
                {
                    matches!(element.tag_name.as_ref(), "a" | "area") && has_attribute("href")
                } else if pseudo.eq_ignore_ascii_case("disabled") {
                    is_form_control && has_attribute("disabled")
                } else if pseudo.eq_ignore_ascii_case("enabled") {
                    is_form_control && !has_attribute("disabled")
                } else if pseudo.eq_ignore_ascii_case("checked") {
                    // Only checkboxes and radios are ever `:checked`; the
                    // `checked` content attribute alone does not qualify,
                    // because it only sets the default.
                    is_checkable_input(element) && element.checked
                        || (element.tag_name.as_ref() == "option" && has_attribute("selected"))
                } else if pseudo.eq_ignore_ascii_case("required") {
                    is_form_control && has_attribute("required")
                } else if pseudo.eq_ignore_ascii_case("optional") {
                    is_form_control && !has_attribute("required")
                } else if pseudo.eq_ignore_ascii_case("first-child") {
                    element.has_parent && element.element_index == 1
                } else if pseudo.eq_ignore_ascii_case("last-child") {
                    element.has_parent && element.element_index == element.element_count
                } else if pseudo.eq_ignore_ascii_case("only-child") {
                    element.has_parent && element.element_count == 1
                } else if pseudo.eq_ignore_ascii_case("empty") {
                    element.is_empty
                } else if pseudo.eq_ignore_ascii_case("first-of-type") {
                    element.has_parent && element.type_index == 1
                } else if pseudo.eq_ignore_ascii_case("last-of-type") {
                    element.has_parent && element.type_index == element.type_count
                } else if pseudo.eq_ignore_ascii_case("only-of-type") {
                    element.has_parent && element.type_count == 1
                } else if pseudo.eq_ignore_ascii_case("hover") {
                    element.hovered
                } else if pseudo.eq_ignore_ascii_case("active") {
                    element.active
                } else {
                    false
                }
            }
            PseudoClass::SelectorList { name, selectors } => {
                if selectors.is_empty() {
                    return false;
                }
                let any_matches = selectors
                    .iter()
                    .any(|selector| selector.matches_from(cursor, 0));
                match name.as_str() {
                    "is" | "where" => any_matches,
                    "not" => !any_matches,
                    _ => false,
                }
            }
            PseudoClass::Nth { name, a, b } => {
                let index = match name.as_str() {
                    "nth-child" => element.element_index,
                    "nth-last-child" => element
                        .element_count
                        .saturating_add(1)
                        .saturating_sub(element.element_index),
                    "nth-of-type" => element.type_index,
                    "nth-last-of-type" => element
                        .type_count
                        .saturating_add(1)
                        .saturating_sub(element.type_index),
                    _ => return false,
                };
                matches_an_plus_b(index, *a, *b)
            }
        })
    }

    fn matches_at(&self, cursor: MatchCursor<'_>, apply_pseudo: bool) -> bool {
        let element = ComplexSelector::element_at(cursor);
        let is_root = cursor.sibling_link.is_none() && cursor.link.next.is_none();
        if !self.matches_base(element) || !self.matches_pseudo_classes(cursor, is_root) {
            return false;
        }
        if !apply_pseudo {
            return true;
        }
        let Some(pseudo) = &self.pseudo_element else {
            return true;
        };
        // ::before / ::after always match their originating element.
        if pseudo.eq_ignore_ascii_case("before") || pseudo.eq_ignore_ascii_case("after") {
            return true;
        }
        // ::slotted(sel) only matches a light-DOM element that is actually
        // assigned to a slot of a shadow host and itself matches `sel`.
        // Elements that are not projected never match, so a rule such as
        // `::slotted(.badge)` cannot style an unassigned child.
        if let Some(inner) = pseudo_argument(pseudo, "slotted") {
            if element.slotted_root.is_none() {
                return false;
            }
            let inner = inner.trim();
            if inner.is_empty() || inner == "*" {
                return true;
            }
            return slotted_inner_matches(inner, cursor);
        }
        // `::part()` was resolved against the host chain before this compound
        // was reached, and `::shadow` cannot bridge the stylesheet scope.
        // Every other pseudo-element is not yet supported.
        false
    }
}

impl ComplexSelector {
    pub fn matches(&self, chain: &ElementChain) -> bool {
        self.matches_in_scope(chain, None)
    }

    /// Matches this selector for a declaration owned by `origin`: `None` for the
    /// document's stylesheets, `Some(shadow tree id)` for a `<style>` inside
    /// that shadow root. A stylesheet only styles its own tree; `::slotted()`
    /// is the one bridge from a shadow root to the light content it projects,
    /// and `::part()` reaches exported parts from outside.
    pub fn matches_in_scope(&self, chain: &ElementChain, origin: Option<u64>) -> bool {
        if self.parts.is_empty() {
            return false;
        }
        let Some(link) = chain.head.as_deref() else {
            return false;
        };

        // `::part(name)` is resolved against the part the shadow host exports,
        // so the subject compound has to match the *host*, not the part element.
        if let Some(part_name) = self.subject_part_name() {
            return self.matches_shadow_part(link, part_name);
        }

        let in_scope = if self.subject_is_slotted() {
            // `::slotted()` only exists inside a shadow tree's stylesheet, and
            // then only reaches the light-DOM content that tree projects.
            origin.is_some() && link.info.slotted_root == origin
        } else {
            link.info.shadow_root_id == origin
        };
        if !in_scope {
            return false;
        }

        self.matches_from(
            MatchCursor {
                link,
                sibling_link: None,
            },
            0,
        )
    }

    /// The pseudo-element on the subject compound (`parts[0]`), if any.
    fn subject_pseudo_element(&self) -> Option<&str> {
        self.parts.first()?.selector.pseudo_element.as_deref()
    }

    /// Whether the subject compound is a `::slotted()` selector.
    fn subject_is_slotted(&self) -> bool {
        self.subject_pseudo_element()
            .is_some_and(|pseudo| pseudo_argument(pseudo, "slotted").is_some())
    }

    /// If the subject compound carries `::part(name)`, returns the part name.
    pub(crate) fn subject_part_name(&self) -> Option<&str> {
        let name = pseudo_argument(self.subject_pseudo_element()?, "part")?.trim();
        (!name.is_empty()).then_some(name)
    }

    /// Matches a `host::part(name)` selector: the tested element must export
    /// `name`, and the rest of the selector must match the element's shadow
    /// host (the first ancestor outside the element's shadow tree).
    fn matches_shadow_part(&self, link: &ChainLink, part_name: &str) -> bool {
        let Some(host) = exported_part_host(link, part_name) else {
            return false;
        };
        // The host satisfies the compound that carried `::part()`, so the
        // pseudo-element check is skipped for that compound only.
        self.matches_from_inner(
            MatchCursor {
                link: host,
                sibling_link: None,
            },
            0,
            false,
        )
    }

    fn element_at(cursor: MatchCursor<'_>) -> &ElementInfo {
        match cursor.sibling_link {
            Some(link) => &link.info,
            None => &cursor.link.info,
        }
    }

    fn previous_sibling_cursor(cursor: MatchCursor<'_>) -> Option<MatchCursor<'_>> {
        let farther = match cursor.sibling_link {
            Some(link) => link.next.as_deref(),
            None => cursor.link.info.previous_siblings.head.as_deref(),
        };
        farther.map(|link| MatchCursor {
            link: cursor.link,
            sibling_link: Some(link),
        })
    }

    fn matches_from(&self, cursor: MatchCursor<'_>, selector_index: usize) -> bool {
        self.matches_from_inner(cursor, selector_index, true)
    }

    /// Walks the selector right-to-left. `apply_pseudo` is `false` only for the
    /// compound whose `::part()` has already been resolved against the host.
    fn matches_from_inner(
        &self,
        cursor: MatchCursor<'_>,
        selector_index: usize,
        apply_pseudo: bool,
    ) -> bool {
        // A forgiving selector list can retain an empty branch (e.g. :is(,a)).
        let Some(part) = self.parts.get(selector_index) else {
            return false;
        };

        if !part.selector.matches_at(cursor, apply_pseudo) {
            return false;
        }

        // セレクタが尽きた → 完全一致
        if selector_index + 1 == self.parts.len() {
            return true;
        }

        match part.combinator {
            Some(Combinator::Descendant) => {
                let next_selector = &self.parts[selector_index + 1].selector;
                let Some(ancestors) = cursor.link.next.as_deref() else {
                    return false;
                };
                // Fast-fail: no ancestor carries a required tag/id/class.
                if !ancestors.summary().could_match(next_selector) {
                    return false;
                }
                let mut ancestor = Some(ancestors);
                while let Some(link) = ancestor {
                    if self.matches_from(
                        MatchCursor {
                            link,
                            sibling_link: None,
                        },
                        selector_index + 1,
                    ) {
                        return true;
                    }
                    ancestor = link.next.as_deref();
                }
                false
            }
            Some(Combinator::Child) => cursor.link.next.as_deref().is_some_and(|parent| {
                self.matches_from(
                    MatchCursor {
                        link: parent,
                        sibling_link: None,
                    },
                    selector_index + 1,
                )
            }),
            Some(Combinator::NextSibling) => Self::previous_sibling_cursor(cursor)
                .is_some_and(|previous| self.matches_from(previous, selector_index + 1)),
            Some(Combinator::SubsequentSibling) => {
                let next_selector = &self.parts[selector_index + 1].selector;
                let remaining = match cursor.sibling_link {
                    Some(link) => link.next.as_deref(),
                    None => cursor.link.info.previous_siblings.head.as_deref(),
                };
                // Fast-fail: no preceding sibling carries a required tag/id/class.
                if !remaining.is_some_and(|siblings| siblings.summary().could_match(next_selector))
                {
                    return false;
                }
                let mut previous = Self::previous_sibling_cursor(cursor);
                while let Some(candidate) = previous {
                    if self.matches_from(candidate, selector_index + 1) {
                        return true;
                    }
                    previous = Self::previous_sibling_cursor(candidate);
                }
                false
            }
            None => false,
        }
    }

    pub fn specificity(&self) -> (u32, u32, u32) {
        let mut a = 0; // id
        let mut b = 0; // class / attr / pseudo-class
        let mut c = 0; // tag / pseudo-element

        for part in &self.parts {
            let sel = &part.selector;

            if sel.id.is_some() {
                a += 1;
            }
            b += (sel.classes.len() + sel.attributes.len()) as u32;
            for pseudo in &sel.pseudo_classes {
                match pseudo {
                    PseudoClass::Simple(_) | PseudoClass::Nth { .. } | PseudoClass::Lang(_) => {
                        b += 1
                    }
                    PseudoClass::SelectorList { name, selectors } if name == "where" => {}
                    PseudoClass::SelectorList { selectors, .. } => {
                        let nested = selectors
                            .iter()
                            .map(ComplexSelector::specificity)
                            .max()
                            .unwrap_or_default();
                        a += nested.0;
                        b += nested.1;
                        c += nested.2;
                    }
                }
            }
            if sel.tag.is_some() {
                c += 1;
            }
            c += u32::from(sel.pseudo_element.is_some());
        }

        (a, b, c)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::css::parser::{
        AttributeSelector, AttributeSelectorOperator, Parser, SelectorPart,
    };

    fn input_selector(value: Option<&str>) -> ComplexSelector {
        ComplexSelector {
            parts: vec![SelectorPart {
                selector: Selector {
                    is_nesting: false,
                    tag: Some("input".into()),
                    id: None,
                    classes: Vec::<String>::new(),
                    attributes: vec![AttributeSelector {
                        name: "type".into(),
                        operator: match value {
                            Some(_) => AttributeSelectorOperator::Includes,
                            None => AttributeSelectorOperator::Exists,
                        },
                        value: value.map(Into::into),
                    }],
                    pseudo_classes: Vec::new(),
                    pseudo_element: None,
                },
                combinator: None,
            }],
        }
    }

    fn input(attributes: &[(&str, &str)]) -> ElementInfo {
        ElementInfo {
            tag_name: "input".into(),
            id: None,
            classes: Arc::default(),
            attributes: attributes
                .iter()
                .map(|(name, value)| ((*name).into(), (*value).into()))
                .collect(),
            ..ElementInfo::default()
        }
    }

    fn chain(elements: impl IntoIterator<Item = ElementInfo>) -> ElementChain {
        ElementChain::from_vec(elements.into_iter().collect())
    }

    #[test]
    fn exact_attribute_selector_requires_matching_value() {
        let selector = input_selector(Some("hidden"));

        assert!(selector.matches(&chain([input(&[("type", "hidden")])])));
        assert!(!selector.matches(&chain([input(&[])])));
        assert!(!selector.matches(&chain([input(&[("type", "text")])])));
    }

    #[test]
    fn presence_attribute_selector_requires_attribute() {
        let selector = input_selector(None);

        assert!(selector.matches(&chain([input(&[("type", "text")])])));
        assert!(!selector.matches(&chain([input(&[])])));
    }

    #[test]
    fn child_combinator_requires_direct_parent() {
        let stylesheet = Parser::new("main > p { color: red; }").parse().unwrap();
        let selector = match stylesheet.children().first().unwrap().node() {
            crate::engine::css::parser::CssNodeType::Rule { selectors } => &selectors[0],
            _ => panic!("expected CSS rule"),
        };
        let paragraph = ElementInfo {
            tag_name: "p".into(),
            id: None,
            classes: Arc::default(),
            attributes: Arc::default(),
            ..ElementInfo::default()
        };
        let section = ElementInfo {
            tag_name: "section".into(),
            id: None,
            classes: Arc::default(),
            attributes: Arc::default(),
            ..ElementInfo::default()
        };
        let main = ElementInfo {
            tag_name: "main".into(),
            id: None,
            classes: Arc::default(),
            attributes: Arc::default(),
            ..ElementInfo::default()
        };

        assert!(selector.matches(&chain([paragraph.clone(), main.clone()])));
        assert!(!selector.matches(&chain([paragraph, section, main])));
    }

    fn parse_selector(source: &str) -> ComplexSelector {
        let stylesheet = Parser::new(&format!("{source} {{ color: red; }}"))
            .parse()
            .unwrap();
        match stylesheet.children().first().unwrap().node() {
            crate::engine::css::parser::CssNodeType::Rule { selectors } => selectors[0].clone(),
            _ => panic!("expected CSS rule"),
        }
    }

    fn part_element(part: &str, shadow_root_id: u64) -> ElementInfo {
        ElementInfo {
            tag_name: "div".into(),
            attributes: vec![(Arc::from("part"), Arc::from(part))].into(),
            shadow_root_id: Some(shadow_root_id),
            ..ElementInfo::default()
        }
    }

    fn host(tag: &str) -> ElementInfo {
        ElementInfo {
            tag_name: tag.into(),
            ..ElementInfo::default()
        }
    }

    #[test]
    fn part_selector_matches_exported_part_through_its_host() {
        let selector = parse_selector("style-host::part(panel)");

        assert!(selector.matches(&chain([part_element("panel", 7), host("style-host")])));
        // The part token must be exported by the element itself.
        assert!(!selector.matches(&chain([part_element("other", 7), host("style-host")])));
        // A selector for a different host must not reach the part.
        assert!(
            !parse_selector("other-host::part(panel)")
                .matches(&chain([part_element("panel", 7), host("style-host")]))
        );
    }

    #[test]
    fn slotted_selector_only_matches_projected_elements() {
        let selector = parse_selector("::slotted(.slotted-target)");

        let projected = ElementInfo {
            tag_name: "span".into(),
            classes: vec![Arc::from("slotted-target")].into(),
            slotted_root: Some(1),
            ..ElementInfo::default()
        };
        let unprojected = ElementInfo {
            slotted_root: None,
            ..projected.clone()
        };
        let wrong_class = ElementInfo {
            classes: vec![Arc::from("other")].into(),
            ..projected.clone()
        };

        // Only the shadow tree that projects the element may style it.
        assert!(selector.matches_in_scope(&chain([projected.clone()]), Some(1)));
        assert!(!selector.matches_in_scope(&chain([projected.clone()]), Some(2)));
        assert!(!selector.matches_in_scope(&chain([projected]), None));
        assert!(!selector.matches_in_scope(&chain([unprojected]), Some(1)));
        assert!(!selector.matches_in_scope(&chain([wrong_class]), Some(1)));
    }

    #[test]
    fn stylesheet_scope_confines_rules_to_their_shadow_tree() {
        let selector = parse_selector(".internal-only");

        let mut inner = element("span", &["internal-only"], 1, 1, 1, 1);
        inner.shadow_root_id = Some(9);
        // Document stylesheets cannot reach into a shadow tree…
        assert!(!selector.matches_in_scope(&chain([inner.clone()]), None));
        // …its own stylesheet can…
        assert!(selector.matches_in_scope(&chain([inner.clone()]), Some(9)));
        // …and a sibling tree's stylesheet cannot.
        assert!(!selector.matches_in_scope(&chain([inner]), Some(10)));

        // A shadow tree's stylesheet must not style document content either.
        let light = element("span", &["internal-only"], 1, 1, 1, 1);
        assert!(selector.matches_in_scope(&chain([light.clone()]), None));
        assert!(!selector.matches_in_scope(&chain([light]), Some(9)));
    }

    #[test]
    fn root_pseudo_class_only_matches_the_root_element() {
        let selector = parse_selector(":root");
        let html = ElementInfo {
            tag_name: "html".into(),
            id: None,
            classes: Arc::default(),
            attributes: Arc::default(),
            ..ElementInfo::default()
        };
        let body = ElementInfo {
            tag_name: "body".into(),
            id: None,
            classes: Arc::default(),
            attributes: Arc::default(),
            ..ElementInfo::default()
        };

        assert!(selector.matches(&chain([html.clone()])));
        assert!(!selector.matches(&chain([body, html])));
    }

    #[test]
    fn defined_pseudo_class_matches_standard_elements_only() {
        let html = element("html", &[], 1, 1, 1, 1);
        let custom = element("shreddit-app", &[], 1, 1, 1, 1);

        assert!(parse_selector(":defined").matches(&chain([html.clone()])));
        assert!(!parse_selector(":defined").matches(&chain([custom.clone()])));

        assert!(!parse_selector(":not(:defined)").matches(&chain([html])));
        assert!(parse_selector(":not(:defined)").matches(&chain([custom])));
    }

    #[test]
    fn link_pseudo_class_requires_an_href() {
        let selector = parse_selector("a:link");

        assert!(selector.matches(&chain([ElementInfo {
            tag_name: "a".into(),
            id: None,
            classes: Arc::default(),
            attributes: vec![("href".into(), "/next".into())].into(),
            ..ElementInfo::default()
        }])));
        assert!(!selector.matches(&chain([ElementInfo {
            tag_name: "a".into(),
            id: None,
            classes: Arc::default(),
            attributes: Arc::default(),
            ..ElementInfo::default()
        }])));
    }

    fn element(
        tag_name: &str,
        classes: &[&str],
        element_index: usize,
        element_count: usize,
        type_index: usize,
        type_count: usize,
    ) -> ElementInfo {
        ElementInfo {
            tag_name: tag_name.into(),
            classes: classes.iter().map(|class| (*class).into()).collect(),
            element_index,
            element_count,
            type_index,
            type_count,
            // These fixtures always describe elements that sit below a parent,
            // which is what the structural pseudo-classes require.
            has_parent: true,
            ..ElementInfo::default()
        }
    }

    #[test]
    fn sibling_combinators_match_preceding_elements() {
        let heading = element("h2", &[], 1, 3, 1, 1);
        let aside = element("aside", &[], 2, 3, 1, 1);
        let mut paragraph = element("p", &[], 3, 3, 1, 1);
        paragraph.previous_siblings = ElementChain::from_document_order([heading, aside]);

        assert!(parse_selector("aside + p").matches(&chain([paragraph.clone()])));
        assert!(!parse_selector("h2 + p").matches(&chain([paragraph.clone()])));
        assert!(parse_selector("h2 ~ p").matches(&chain([paragraph.clone()])));
        assert!(!parse_selector("nav ~ p").matches(&chain([paragraph])));
    }

    #[test]
    fn descendant_combinator_matches_deep_ancestors() {
        let span = element("span", &[], 1, 1, 1, 1);
        let section = element("section", &[], 1, 1, 1, 1);
        let card_body = element("body", &["card"], 1, 1, 1, 1);
        let html = element("html", &[], 1, 1, 1, 1);

        assert!(parse_selector(".card span").matches(&chain([
            span.clone(),
            section.clone(),
            card_body.clone(),
            html.clone()
        ])));
        assert!(parse_selector("html span").matches(&chain([span, section, card_body, html])));
    }

    #[test]
    fn descendant_combinator_rejects_when_no_ancestor_qualifies() {
        let span = element("span", &[], 1, 1, 1, 1);
        let div = element("div", &[], 1, 1, 1, 1);
        let main = ElementInfo {
            tag_name: "main".into(),
            id: Some("app".into()),
            classes: vec!["root".into()].into(),
            attributes: Arc::default(),
            ..ElementInfo::default()
        };

        // Tag, class and id requirements that appear nowhere up the chain.
        assert!(!parse_selector(".card span").matches(&chain([
            span.clone(),
            div.clone(),
            main.clone()
        ])));
        assert!(!parse_selector("#missing span").matches(&chain([
            span.clone(),
            div.clone(),
            main.clone()
        ])));
        assert!(!parse_selector("nav span").matches(&chain([
            span.clone(),
            div.clone(),
            main.clone()
        ])));

        // Attribute-only and universal compounds cannot be ruled out by the
        // summary and must still walk the chain.
        let mut hidden_main = main.clone();
        hidden_main.attributes = vec![("hidden".into(), "true".into())].into();
        assert!(parse_selector("[hidden] span").matches(&chain([
            span.clone(),
            div.clone(),
            hidden_main
        ])));
        assert!(parse_selector("* span").matches(&chain([span, div, main])));
    }

    #[test]
    fn subsequent_sibling_rejects_when_no_preceding_element_qualifies() {
        let heading = element("h2", &[], 1, 2, 1, 1);
        let mut paragraph = element("p", &[], 2, 2, 1, 1);
        paragraph.previous_siblings = ElementChain::from_document_order([heading]);

        assert!(!parse_selector(".x ~ p").matches(&chain([paragraph.clone()])));
        assert!(!parse_selector("aside ~ p").matches(&chain([paragraph])));

        let aside = element("aside", &["x"], 1, 2, 1, 1);
        let heading = element("h2", &[], 2, 2, 1, 1);
        let mut paragraph = element("p", &[], 3, 3, 1, 1);
        paragraph.previous_siblings = ElementChain::from_document_order([aside, heading]);
        assert!(parse_selector(".x ~ p").matches(&chain([paragraph])));
    }

    #[test]
    fn structural_pseudo_classes_use_element_and_type_positions() {
        let second_paragraph = element("p", &[], 3, 5, 2, 3);

        assert!(parse_selector("p:nth-child(2n+1)").matches(&chain([second_paragraph.clone()])));
        assert!(parse_selector("p:nth-of-type(even)").matches(&chain([second_paragraph.clone()])));
        assert!(parse_selector("p:nth-last-child(3)").matches(&chain([second_paragraph.clone()])));
        assert!(
            parse_selector("p:nth-last-of-type(2)").matches(&chain([second_paragraph.clone()]))
        );
        assert!(parse_selector("p:nth-child(-n+3)").matches(&chain([second_paragraph.clone()])));
        assert!(!parse_selector("p:first-child").matches(&chain([second_paragraph.clone()])));
        assert!(!parse_selector("p:last-of-type").matches(&chain([second_paragraph])));
    }

    fn input_element(input_type: &str, checked: bool) -> ElementInfo {
        let mut element = element("input", &[], 1, 1, 1, 1);
        element.checked = checked;
        if input_type != "text" {
            let mut attributes: Vec<(Arc<str>, Arc<str>)> =
                element.attributes.iter().cloned().collect();
            attributes.push(("type".into(), input_type.into()));
            element.attributes = attributes.into();
        }
        element
    }

    #[test]
    fn tree_root_does_not_match_structural_pseudo_classes() {
        // A root element has no parent *element*: the document above it does not
        // count, so `:first-child` and friends must not match it.
        let mut root = element("html", &[], 1, 1, 1, 1);
        root.has_parent = false;

        for selector in [
            ":first-child",
            ":last-child",
            ":only-child",
            ":first-of-type",
            ":last-of-type",
        ] {
            assert!(
                !parse_selector(selector).matches(&chain([root.clone()])),
                "{selector} matched a parentless root"
            );
        }
        let mut child = element("head", &[], 1, 1, 1, 1);
        child.has_parent = true;
        assert!(parse_selector(":first-child").matches(&chain([child])));
    }

    #[test]
    fn empty_pseudo_class_ignores_comments_and_blank_text() {
        let mut empty = element("p", &[], 1, 1, 1, 1);
        empty.is_empty = true;
        assert!(parse_selector(":empty").matches(&chain([empty.clone()])));

        empty.is_empty = false;
        assert!(!parse_selector(":empty").matches(&chain([empty])));
    }

    #[test]
    fn lang_pseudo_class_matches_own_and_inherited_tags() {
        let mut british = element("div", &[], 1, 1, 1, 1);
        british.lang = Some("en-GB".into());
        assert!(parse_selector(":lang(en)").matches(&chain([british.clone()])));
        assert!(parse_selector(":lang(en-GB)").matches(&chain([british.clone()])));
        assert!(!parse_selector(":lang(enx)").matches(&chain([british.clone()])));

        british.lang = Some("fr".into());
        assert!(!parse_selector(":lang(en)").matches(&chain([british.clone()])));

        // Case-insensitive, per HTML.
        british.lang = Some("EN-gb".into());
        assert!(parse_selector(":lang(en)").matches(&chain([british])));

        // A missing language never matches.
        let mut untagged = element("div", &[], 1, 1, 1, 1);
        untagged.lang = None;
        assert!(!parse_selector(":lang(en)").matches(&chain([untagged])));
    }

    #[test]
    fn lang_pseudo_class_handles_non_ascii_boundaries() {
        // `language.len()` lands inside a multi-byte character of the tag;
        // this must not panic and must not match.
        let mut subject = element("div", &[], 1, 1, 1, 1);
        subject.lang = Some("é".into());
        assert!(!parse_selector(":lang(e)").matches(&chain([subject.clone()])));

        // A valid ASCII prefix followed by a multi-byte subtag still matches.
        subject.lang = Some("en-日本語".into());
        assert!(parse_selector(":lang(en)").matches(&chain([subject])));
    }

    #[test]
    fn nth_pseudo_class_is_immune_to_index_overflow() {
        // An element index above `i32::MAX` previously truncated to a negative
        // `i32`, yielding a wrong answer and risking arithmetic overflow.
        let huge = element("p", &[], 2_147_483_649, 3_000_000_000, 1, 1);
        assert!(parse_selector(":nth-child(odd)").matches(&chain([huge.clone()])));
        // `:nth-child(-n)` has a = -1; on `i32::MIN` the modulo/division used to
        // overflow and panic.
        assert!(!parse_selector(":nth-child(-n)").matches(&chain([huge])));
    }

    #[test]
    fn checked_pseudo_class_requires_a_checkable_input() {
        let mut checkbox = input_element("checkbox", true);
        assert!(parse_selector(":checked").matches(&chain([checkbox.clone()])));

        // Live checkedness, not the `checked` attribute, decides.
        checkbox.checked = false;
        checkbox.attributes = vec![("checked".into(), "".into())].into();
        assert!(!parse_selector(":checked").matches(&chain([checkbox])));

        // A text input is never `:checked`, however its state reads.
        let mut text = input_element("text", true);
        text.checked = true;
        assert!(!parse_selector(":checked").matches(&chain([text])));

        // A missing `type` means `type=text`.
        let mut untyped = input_element("text", false);
        untyped.checked = true;
        assert!(!parse_selector(":checked").matches(&chain([untyped])));
    }

    #[test]
    fn long_sibling_chains_release_without_recursing() {
        let row = element("tr", &[], 1, 1, 1, 1);
        let siblings = ElementChain::from_document_order(std::iter::repeat_n(row, 65_534));
        let shared = siblings.clone();
        drop(siblings);
        assert!(shared.first().is_some());
    }

    #[test]
    fn empty_forgiving_selector_branches_do_not_match() {
        let target = chain([element("div", &[], 1, 1, 1, 1)]);
        for name in ["is", "where"] {
            assert!(!parse_selector(&format!(":{name}(,,,)")).matches(&target));
            assert!(parse_selector(&format!(":{name}(,div)")).matches(&target));
        }
    }

    #[test]
    fn selector_list_pseudo_classes_and_multiple_pseudos_match() {
        let visible_first = element("li", &["item"], 1, 3, 1, 3);
        let hidden_first = element("li", &["item", "hidden"], 1, 3, 1, 3);
        let selector = parse_selector("li.item:first-child:not(.hidden)");

        assert!(selector.matches(&chain([visible_first.clone()])));
        assert!(!selector.matches(&chain([hidden_first])));
        assert!(parse_selector(":is(article, li.item)").matches(&chain([visible_first.clone()])));
        assert!(parse_selector(":where(.item, .card)").matches(&chain([visible_first])));
    }

    #[test]
    fn selector_list_pseudo_classes_follow_specificity_rules() {
        assert_eq!(
            parse_selector(":where(#main, .item)").specificity(),
            (0, 0, 0)
        );
        assert_eq!(parse_selector(":is(#main, .item)").specificity(), (1, 0, 0));
        assert_eq!(
            parse_selector("li:not(.hidden):first-child").specificity(),
            (0, 2, 1)
        );
    }

    #[test]
    fn hover_and_active_pseudo_classes_match_element_state() {
        let selector = parse_selector("button:hover");
        let mut el = element("button", &[], 1, 1, 1, 1);
        assert!(!selector.matches(&chain([el.clone()])));
        el.hovered = true;
        assert!(selector.matches(&chain([el])));

        let selector = parse_selector("a:active");
        let mut el = element("a", &[], 1, 1, 1, 1);
        el.attributes = vec![("href".into(), "/".into())].into();
        assert!(!selector.matches(&chain([el.clone()])));
        el.active = true;
        assert!(selector.matches(&chain([el])));
    }

    #[test]
    fn hover_and_active_contribute_to_specificity() {
        assert_eq!(parse_selector("a:hover").specificity(), (0, 1, 1));
        assert_eq!(parse_selector("a:active").specificity(), (0, 1, 1));
    }

    #[test]
    fn shadow_dom_css_encapsulation_blocks_external_selectors() {
        // An element inside a shadow tree must not match external selectors
        // that don't use ::part or ::slotted.
        let mut el_in_shadow = element("div", &[], 1, 1, 1, 1);
        el_in_shadow.shadow_root_id = Some(42);

        let selector = parse_selector("div");
        assert!(!selector.matches(&chain([el_in_shadow.clone()])));

        let selector = parse_selector(".foo");
        assert!(!selector.matches(&chain([el_in_shadow.clone()])));

        let selector = parse_selector("#bar");
        assert!(!selector.matches(&chain([el_in_shadow])));
    }

    #[test]
    fn shadow_dom_css_encapsulation_allows_part_and_slotted() {
        // ::part(...) CAN cross the shadow boundary: it names a part the host
        // exports, and the rest of the selector must match that host.
        let mut el_in_shadow = element("div", &[], 1, 1, 1, 1);
        el_in_shadow.shadow_root_id = Some(42);
        el_in_shadow.attributes = vec![("part".into(), "foo".into())].into();

        let selector = parse_selector("style-host::part(foo)");
        assert!(selector.matches(&chain([el_in_shadow.clone(), host("style-host")])));
        assert!(!selector.matches(&chain([el_in_shadow.clone(), host("other-host")])));

        // Without a shadow host above it, the part is not exported to anyone.
        assert!(!parse_selector("::part(foo)").matches(&chain([el_in_shadow])));
    }

    #[test]
    fn shadow_dom_css_encapsulation_allows_elements_outside_shadow() {
        // Elements NOT inside a shadow tree should still match normally.
        let el_outside = element("div", &[], 1, 1, 1, 1);

        let selector = parse_selector("div");
        assert!(selector.matches(&chain([el_outside.clone()])));

        let selector = parse_selector(".foo");
        assert!(!selector.matches(&chain([el_outside])));
    }
}
