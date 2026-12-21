use crate::engine::html::util::split_html_space;
use crate::engine::html::{DomTree, HtmlNodeType, Parser as HtmlParser};
use crate::engine::js::JsHost;
use crate::engine::js::common::{
    UNDEFINED, dom_node, is_callable, mark_dom_dirty, node_dom_id, noop, resolved_promise,
    with_host, with_host_mut,
};
use crate::engine::js::web_apis::dom::custom_elements::{
    fire_attribute_changed_callback, notify_subtree_connected, notify_subtree_disconnected,
};
use crate::engine::js::web_apis::dom::document::{
    create_text_node, document_get_elements_by_class_name, expose_detached_node, expose_node,
    expose_node_list, make_iframe_document,
};
use crate::engine::js::web_apis::dom::dom_exception::throw_dom_exception;
use crate::engine::js::web_apis::dom::events::event_flag;
use crate::engine::js::{
    JsDynamicImageRequest, JsDynamicScriptRequest, JsDynamicScriptSource, JsDynamicStyleRequest,
    JsIframeFetchRequest, JsLayoutMetrics,
};
use crate::engine::layouter::css_resolver::MediaEnvironment;
use crate::engine::origin::Origin;
use crate::engine::permissions::Permissions;
use crate::engine::tree::{NodeRef, TreeNode};
use pixi_byte::value::JSArray;
use pixi_byte::value::jsobject::{JSObject, Property};
use pixi_byte::vm::VM;
use pixi_byte::{JSError, JSResult, JSValue};
use std::cell::RefCell;
use std::rc::Rc;

pub(crate) const HTML_NAMESPACE: &str = "http://www.w3.org/1999/xhtml";
pub(crate) const SVG_NAMESPACE: &str = "http://www.w3.org/2000/svg";
pub(crate) const MATHML_NAMESPACE: &str = "http://www.w3.org/1998/Math/MathML";

mod canvas;
mod iframe;
mod nodes;
mod table;

use self::canvas::*;
pub(crate) use self::iframe::queue_iframe_fetch_if_needed;
use self::iframe::*;
pub(crate) use self::nodes::*;
use self::table::*;

pub(crate) fn make_element_interface() -> (Rc<RefCell<JSObject>>, Rc<RefCell<JSObject>>) {
    let mut prototype = JSObject::new();
    prototype.set(
        "toggleAttribute".into(),
        JSValue::from_native_function(toggle_attribute),
    );
    prototype.define_property(
        "value".to_string(),
        accessor_property(get_element_value, set_element_value),
    );
    prototype.define_property(
        "src".to_string(),
        accessor_property(get_element_src, set_element_src),
    );
    prototype.define_property(
        "href".to_string(),
        accessor_property(get_element_href, set_element_href),
    );
    prototype.define_property(
        "rel".to_string(),
        accessor_property(get_element_rel, set_element_rel),
    );
    prototype.define_property(
        "type".to_string(),
        accessor_property(get_element_type, set_element_type),
    );
    prototype.define_property(
        "charset".to_string(),
        accessor_property(get_element_charset, set_element_charset),
    );
    prototype.define_property(
        "crossOrigin".to_string(),
        accessor_property(get_element_cross_origin, set_element_cross_origin),
    );
    prototype.define_property(
        "width".to_string(),
        accessor_property(get_element_width, set_element_width),
    );
    prototype.define_property(
        "height".to_string(),
        accessor_property(get_element_height, set_element_height),
    );
    prototype.define_property(
        "clientWidth".to_string(),
        read_only_accessor_property(get_element_client_width),
    );
    prototype.define_property(
        "clientHeight".to_string(),
        read_only_accessor_property(get_element_client_height),
    );
    prototype.define_property(
        "offsetWidth".to_string(),
        read_only_accessor_property(get_element_offset_width),
    );
    prototype.define_property(
        "offsetHeight".to_string(),
        read_only_accessor_property(get_element_offset_height),
    );
    prototype.define_property(
        "offsetLeft".to_string(),
        read_only_accessor_property(get_element_offset_left),
    );
    prototype.define_property(
        "offsetTop".to_string(),
        read_only_accessor_property(get_element_offset_top),
    );
    prototype.define_property(
        "checked".to_string(),
        accessor_property(get_element_checked, set_element_checked),
    );
    prototype.define_property(
        "defaultChecked".to_string(),
        accessor_property(get_element_default_checked, set_element_default_checked),
    );
    prototype.define_property(
        "selected".to_string(),
        accessor_property(get_element_selected, set_element_selected),
    );
    prototype.define_property(
        "hidden".to_string(),
        accessor_property(get_element_hidden, set_element_hidden),
    );
    prototype.define_property(
        "options".to_string(),
        read_only_accessor_property(get_element_options),
    );
    prototype.define_property(
        "selectedIndex".to_string(),
        accessor_property(get_element_selected_index, set_element_selected_index),
    );
    prototype.define_property(
        "disabled".to_string(),
        accessor_property(get_element_disabled, set_element_disabled),
    );
    prototype.define_property(
        "multiple".to_string(),
        accessor_property(get_element_multiple, set_element_multiple),
    );
    prototype.define_property(
        "async".to_string(),
        accessor_property(get_element_async, set_element_async),
    );
    prototype.define_property(
        "defer".to_string(),
        accessor_property(get_element_defer, set_element_defer),
    );
    prototype.set(
        "getContext".to_string(),
        JSValue::from_native_function(canvas_get_context),
    );
    prototype.set(
        "toDataURL".to_string(),
        JSValue::from_native_function(canvas_to_data_url),
    );
    prototype.set(
        "getBoundingClientRect".to_string(),
        JSValue::from_native_function(get_bounding_client_rect),
    );
    // Selector and adjacency helpers are also on the interface prototype:
    // libraries feature-detect them with `Element.prototype.matches` before
    // using them on individual elements.
    prototype.set(
        "closest".to_string(),
        JSValue::from_native_function(element_closest),
    );
    prototype.set(
        "matches".to_string(),
        JSValue::from_native_function(element_matches),
    );
    prototype.set(
        "insertAdjacentElement".to_string(),
        JSValue::from_native_function(element_insert_adjacent_element),
    );
    prototype.set(
        "insertAdjacentHTML".to_string(),
        JSValue::from_native_function(element_insert_adjacent_html),
    );
    prototype.set(
        "insertAdjacentText".to_string(),
        JSValue::from_native_function(element_insert_adjacent_text),
    );
    prototype.set(
        "getAttributeNames".to_string(),
        JSValue::from_native_function(get_attribute_names),
    );
    prototype.set(
        "hasAttributes".to_string(),
        JSValue::from_native_function(has_attributes),
    );
    prototype.define_property(
        "previousElementSibling".to_string(),
        read_only_accessor_property(get_previous_element_sibling),
    );
    prototype.define_property(
        "nextElementSibling".to_string(),
        read_only_accessor_property(get_next_element_sibling),
    );
    prototype.set(
        "getAnimations".to_string(),
        JSValue::from_native_function(element_get_animations),
    );
    prototype.set(
        "requestFullscreen".to_string(),
        JSValue::from_native_function(element_request_fullscreen),
    );
    prototype.set(
        "scrollIntoView".to_string(),
        JSValue::from_native_function(element_scroll_into_view),
    );
    prototype.set(
        "scrollTo".to_string(),
        JSValue::from_native_function(element_scroll_to),
    );
    // `scroll()` and `scrollBy()` share `scrollTo`'s geometry handling.
    prototype.set(
        "scroll".to_string(),
        JSValue::from_native_function(element_scroll_to),
    );
    prototype.set(
        "scrollBy".to_string(),
        JSValue::from_native_function(element_scroll_to),
    );
    prototype.set(
        "attachShadow".to_string(),
        JSValue::from_native_function(super::shadow_dom::element_attach_shadow),
    );
    prototype.define_property(
        "shadowRoot".to_string(),
        read_only_accessor_property(super::shadow_dom::get_shadow_root),
    );
    // `ParentNode` mixin: `append`, `prepend`, `replaceChildren`. Shared with
    // `Document`, `DocumentFragment`, and `ShadowRoot`.
    super::parent_node::install_parent_node_methods(&mut prototype);
    let prototype = Rc::new(RefCell::new(prototype));
    let mut constructor = JSObject::new();
    constructor.define_property(
        "prototype".to_string(),
        Property::read_only(JSValue::from_object(Rc::clone(&prototype))),
    );
    (prototype, Rc::new(RefCell::new(constructor)))
}

/// Builds the `Node` interface (constructor + prototype).
///
/// Exposes the tree-traversal accessors as *configurable* properties so
/// WebComponents polyfills (which gate on
/// `Object.getOwnPropertyDescriptor(Node.prototype, "firstChild").configurable`)
/// recognize native-like light-DOM behavior and skip invasive patching.
pub(crate) fn make_node_interface() -> (Rc<RefCell<JSObject>>, Rc<RefCell<JSObject>>) {
    let mut prototype = JSObject::new();
    prototype.define_property(
        "firstChild".to_string(),
        configurable_read_only_accessor_property(get_first_child),
    );
    prototype.define_property(
        "lastChild".to_string(),
        configurable_read_only_accessor_property(get_last_child),
    );
    prototype.define_property(
        "childNodes".to_string(),
        configurable_read_only_accessor_property(get_child_nodes),
    );
    prototype.define_property(
        "parentNode".to_string(),
        configurable_read_only_accessor_property(get_parent_node),
    );
    prototype.define_property(
        "parentElement".to_string(),
        configurable_read_only_accessor_property(get_parent_element),
    );
    prototype.define_property(
        "nextSibling".to_string(),
        configurable_read_only_accessor_property(get_next_sibling),
    );
    prototype.define_property(
        "previousSibling".to_string(),
        configurable_read_only_accessor_property(get_previous_sibling),
    );
    prototype.define_property(
        "textContent".to_string(),
        configurable_accessor_property(get_text_content, set_text_content),
    );
    prototype.define_property(
        "isConnected".to_string(),
        configurable_read_only_accessor_property(get_is_connected),
    );
    prototype.define_property(
        "ownerDocument".to_string(),
        configurable_read_only_accessor_property(get_owner_document),
    );
    prototype.set(
        "dispatchEvent".to_string(),
        JSValue::from_native_function(element_dispatch_event),
    );
    prototype.set(
        "addEventListener".to_string(),
        JSValue::from_native_function(add_element_event_listener),
    );
    prototype.set(
        "removeEventListener".to_string(),
        JSValue::from_native_function(remove_element_event_listener),
    );
    prototype.set(
        "getRootNode".to_string(),
        JSValue::from_native_function(node_get_root_node),
    );
    prototype.set(
        "appendChild".to_string(),
        JSValue::from_native_function(append_child),
    );
    prototype.set(
        "insertBefore".to_string(),
        JSValue::from_native_function(insert_before),
    );
    prototype.set(
        "removeChild".to_string(),
        JSValue::from_native_function(remove_child),
    );
    prototype.set(
        "cloneNode".to_string(),
        JSValue::from_native_function(clone_node),
    );
    prototype.set(
        "before".to_string(),
        JSValue::from_native_function(node_before),
    );
    prototype.set(
        "after".to_string(),
        JSValue::from_native_function(node_after),
    );
    prototype.set(
        "replaceWith".to_string(),
        JSValue::from_native_function(node_replace_with),
    );
    prototype.set(
        "dispatchEvent".to_string(),
        JSValue::from_native_function(element_dispatch_event),
    );
    prototype.set(
        "contains".to_string(),
        JSValue::from_native_function(element_contains),
    );
    prototype.set(
        "hasChildNodes".to_string(),
        JSValue::from_native_function(element_has_child_nodes),
    );
    prototype.define_property(
        "assignedSlot".to_string(),
        read_only_accessor_property(element_assigned_slot),
    );
    prototype.define_property(
        "slot".to_string(),
        accessor_property(get_element_slot, set_element_slot),
    );
    prototype.define_property(
        "open".to_string(),
        accessor_property(get_element_open, set_element_open),
    );
    let prototype = Rc::new(RefCell::new(prototype));
    let mut constructor = JSObject::new();
    constructor.define_property(
        "prototype".to_string(),
        Property::read_only(JSValue::from_object(Rc::clone(&prototype))),
    );
    (prototype, Rc::new(RefCell::new(constructor)))
}

pub(crate) fn append_child(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(parent) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::null());
    };
    let is_document = matches!(parent.borrow().value, HtmlNodeType::Document);
    if !is_document
        && !matches!(
            parent.borrow().value,
            HtmlNodeType::Element { .. }
                | HtmlNodeType::DocumentFragment
                | HtmlNodeType::ShadowRoot { .. }
        )
    {
        return Ok(JSValue::null());
    }
    let Some(child_value) = args.get(1).cloned() else {
        return Ok(JSValue::null());
    };
    let Some(child) = dom_node(vm, &child_value) else {
        return Ok(JSValue::null());
    };

    // A fragment or shadow root appended into itself is a no-op. Browsers
    // never reach this through DOM APIs (they raise HIERARCHY_REQUEST_ERR),
    // but ShadyDOM's `shadyUpgradeFragment` upgrade hands the upgrade fragment
    // back as `element.shadowRoot` and then performs
    // `element.shadowRoot.appendChild(fragment)`, i.e. `fragment.append(fragment)`.
    // Treating that as "nothing to do" keeps the lifecycle callback alive while
    // elements and documents still reject self-appends below.
    if Rc::ptr_eq(&child, &parent)
        && matches!(
            child.borrow().value,
            HtmlNodeType::DocumentFragment | HtmlNodeType::ShadowRoot { .. }
        )
    {
        return Ok(child_value);
    }

    if TreeNode::is_inclusive_ancestor(&child, &parent) {
        return Err(throw_dom_exception(
            vm,
            "The new child element is an ancestor of the parent element",
            "HierarchyRequestError",
        ));
    }

    // Per DOM spec, a document may hold an element or a doctype, but never a
    // fragment's contents spliced in directly.
    if is_document && matches!(child.borrow().value, HtmlNodeType::DocumentFragment) {
        return Err(throw_dom_exception(
            vm,
            "Cannot append a DocumentFragment to a Document",
            "HierarchyRequestError",
        ));
    }

    // Per DOM spec, appending a DocumentFragment moves its children.
    if matches!(child.borrow().value, HtmlNodeType::DocumentFragment) {
        let fragment_children: Vec<_> = child.borrow().children().to_vec();
        for fragment_child in fragment_children {
            let _ = TreeNode::append_child(&parent, Rc::clone(&fragment_child));
            notify_subtree_connected(vm, &fragment_child);
            mark_dom_dirty(vm);
        }
        return Ok(child_value);
    }

    // A node that already has a parent is moved, not inserted: the old position
    // is a removal, so the subtree is told it disconnected before reconnecting.
    if child.borrow().parent().is_some() {
        notify_subtree_disconnected(vm, &child);
    }
    if !TreeNode::append_child(&parent, Rc::clone(&child)) {
        return Ok(JSValue::null());
    }

    // If a node with a `slot` attribute is appended into a shadow tree,
    // dispatch `slotchange` on the affected `<slot>` element(s).
    let parent_is_shadow_or_slot = matches!(parent.borrow().value, HtmlNodeType::ShadowRoot { .. })
        || matches!(
            &parent.borrow().value,
            HtmlNodeType::Element { tag_name, .. }
                if tag_name.eq_ignore_ascii_case("slot")
        );
    if parent_is_shadow_or_slot {
        let child_slot_attr = {
            let b = child.borrow();
            match &b.value {
                HtmlNodeType::Element { attributes, .. } => attributes
                    .iter()
                    .find(|a| a.name == "slot")
                    .map(|a| a.value.clone()),
                _ => None,
            }
        };
        if let Some(slot_name) = child_slot_attr {
            // Walk up to find the enclosing shadow root.
            let mut current = Some(Rc::clone(&parent));
            let mut shadow_root: Option<
                crate::engine::tree::NodeRef<crate::engine::html::HtmlNodeType>,
            > = None;
            while let Some(n) = current.clone() {
                if matches!(n.borrow().value, HtmlNodeType::ShadowRoot { .. }) {
                    shadow_root = Some(n);
                    break;
                }
                current = n.borrow().parent();
            }
            if let Some(sr) = shadow_root {
                let target_slot = find_assigned_slot_internal(&sr, Some(slot_name));
                if let Some(target_slot) = target_slot {
                    let _ = dispatch_slotchange(vm, &target_slot);
                }
            }
        }
    }

    // Inserting into a document adopts the node, so `ownerDocument` follows the
    // node instead of the document that happened to create it.
    if is_document
        && let (Some(document_dom_id), Some(child_dom_id)) = (
            node_dom_id(args.first().unwrap_or(&UNDEFINED)),
            node_dom_id(&child_value),
        )
        && let Some(adopted) = with_host(vm, |host| host.refs.get(&child_dom_id).cloned()).flatten()
        && let Some(node) = adopted.upgrade()
    {
        node.borrow().set_owner_document(document_dom_id);
    }

    if let Some(dom_id) = node_dom_id(&child_value) {
        let _ = with_host_mut(vm, |host| {
            host.detached_nodes.remove(&dom_id);
        });
    }
    // `connectedCallback` fires only when the inserted subtree is actually
    // connected to a document (e.g. appending to a detached parent must not
    // fire it), for every custom element in it, not just the inserted node.
    notify_subtree_connected(vm, &child);
    queue_dynamic_script(vm, &child_value);
    queue_dynamic_stylesheet(vm, &child_value);
    queue_dynamic_image(vm, &child_value);
    mark_dom_dirty(vm);
    Ok(child_value)
}

pub(super) fn element_append(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let receiver = args.first().cloned().unwrap_or(JSValue::undefined());
    insert_nodes(vm, &receiver, None, args.into_iter().skip(1))
}

/// Converts a `Node` or a string to a node. Strings become text nodes.
pub(crate) fn to_node(vm: &mut VM, value: JSValue) -> JSResult<JSValue> {
    if dom_node(vm, &value).is_some() {
        Ok(value)
    } else {
        create_text_node(vm, vec![JSValue::undefined(), value])
    }
}

/// The single insertion routine behind `append`, `prepend`, `before`, `after`
/// and `replaceWith`.
///
/// `before` is the node to insert in front of, or `None` to append. Strings in
/// `nodes` are converted with [`to_node`].
pub(crate) fn insert_nodes(
    vm: &mut VM,
    parent: &JSValue,
    before: Option<&JSValue>,
    nodes: impl IntoIterator<Item = JSValue>,
) -> JSResult<JSValue> {
    if dom_node(vm, parent).is_none() {
        return Ok(JSValue::undefined());
    }
    for value in nodes {
        // A DocumentFragment is not inserted itself: its children move in
        // order and the fragment is left empty. Svelte 5 inserts whole
        // fragments with `before()`/`append()`, so missing this left the
        // rendered content inside a detached fragment.
        if let Some(fragment) = dom_node(vm, &value)
            .filter(|node| matches!(node.borrow().value, HtmlNodeType::DocumentFragment))
        {
            let children: Vec<_> = fragment.borrow().children().to_vec();
            for child in children {
                let Some(child_value) = expose_node(vm, Rc::clone(&child)) else {
                    continue;
                };
                let mut args = vec![parent.clone(), child_value];
                if let Some(before) = before {
                    args.push(before.clone());
                } else {
                    args.push(JSValue::null());
                }
                insert_before(vm, args)?;
            }
            continue;
        }
        let child = to_node(vm, value)?;
        let mut args = vec![parent.clone(), child];
        if let Some(before) = before {
            args.push(before.clone());
        } else {
            args.push(JSValue::null());
        }
        insert_before(vm, args)?;
    }
    Ok(JSValue::undefined())
}

/// `node.before(...nodes)` — inserts nodes before this node.
fn node_before(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let this = args.first().cloned().unwrap_or(JSValue::undefined());
    let Some(node) = dom_node(vm, &this) else {
        return Ok(JSValue::undefined());
    };
    let Some(parent) = node.borrow().parent() else {
        return Ok(JSValue::undefined());
    };
    let Some(parent_value) = expose_node(vm, parent) else {
        return Ok(JSValue::undefined());
    };
    insert_nodes(vm, &parent_value, Some(&this), args.into_iter().skip(1))
}

/// `node.after(...nodes)` — inserts nodes after this node.
fn node_after(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let this = args.first().cloned().unwrap_or(JSValue::undefined());
    let Some(node) = dom_node(vm, &this) else {
        return Ok(JSValue::undefined());
    };
    let Some(parent) = node.borrow().parent() else {
        return Ok(JSValue::undefined());
    };
    // The reference is the next sibling; multiple nodes insert before it in
    // argument order, which places them all after `this`.
    let reference = {
        let children = parent.borrow().children().to_vec();
        children
            .iter()
            .position(|child| Rc::ptr_eq(child, &node))
            .and_then(|index| children.get(index + 1).cloned())
    };
    let Some(parent_value) = expose_node(vm, parent) else {
        return Ok(JSValue::undefined());
    };
    match reference {
        Some(reference) => {
            let Some(reference_value) = expose_node(vm, reference) else {
                return Ok(JSValue::undefined());
            };
            insert_nodes(
                vm,
                &parent_value,
                Some(&reference_value),
                args.into_iter().skip(1),
            )
        }
        None => insert_nodes(vm, &parent_value, None, args.into_iter().skip(1)),
    }
}

/// `node.replaceWith(...nodes)` — inserts nodes before this node, then removes it.
fn node_replace_with(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let this = args.first().cloned().unwrap_or(JSValue::undefined());
    let Some(node) = dom_node(vm, &this) else {
        return Ok(JSValue::undefined());
    };
    let Some(parent) = node.borrow().parent() else {
        return Ok(JSValue::undefined());
    };
    let Some(parent_value) = expose_node(vm, parent) else {
        return Ok(JSValue::undefined());
    };
    insert_nodes(vm, &parent_value, Some(&this), args.into_iter().skip(1))?;
    remove_child(vm, vec![parent_value, this])?;
    Ok(JSValue::undefined())
}

pub(crate) fn insert_before(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(parent) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::null());
    };
    let Some(child_value) = args.get(1).cloned() else {
        return Ok(JSValue::null());
    };
    let Some(child) = dom_node(vm, &child_value) else {
        return Ok(JSValue::null());
    };

    let reference_value = args.get(2).cloned();
    let reference = match &reference_value {
        Some(val) if val.is_null() || val.is_undefined() => None,
        Some(val) => dom_node(vm, val),
        None => None,
    };

    // Per DOM spec, inserting a DocumentFragment moves its children.
    if matches!(child.borrow().value, HtmlNodeType::DocumentFragment) {
        let fragment_children: Vec<_> = child.borrow().children().to_vec();
        for fragment_child in fragment_children {
            let inserted = match &reference {
                Some(r) => TreeNode::insert_before(&parent, Rc::clone(&fragment_child), r),
                None => TreeNode::append_child(&parent, Rc::clone(&fragment_child)),
            };
            if inserted {
                notify_subtree_connected(vm, &fragment_child);
                mark_dom_dirty(vm);
            }
        }
        return Ok(child_value);
    }

    // Moving an existing node is a removal from its old position first.
    if child.borrow().parent().is_some() {
        notify_subtree_disconnected(vm, &child);
    }
    let inserted = match &reference {
        Some(r) => TreeNode::insert_before(&parent, Rc::clone(&child), r),
        None => TreeNode::append_child(&parent, Rc::clone(&child)),
    };
    if !inserted {
        return Ok(JSValue::null());
    }
    if let Some(dom_id) = node_dom_id(&child_value) {
        let _ = with_host_mut(vm, |host| {
            host.detached_nodes.remove(&dom_id);
        });
    }
    notify_subtree_connected(vm, &child);
    queue_dynamic_script(vm, &child_value);
    queue_dynamic_stylesheet(vm, &child_value);
    queue_dynamic_image(vm, &child_value);
    mark_dom_dirty(vm);
    Ok(child_value)
}

pub(super) fn queue_dynamic_script(vm: &mut VM, value: &JSValue) {
    let Some(node_id) = node_dom_id(value) else {
        return;
    };
    let Some(node) = dom_node(vm, value) else {
        return;
    };
    let (source, kind) = {
        let node_ref = node.borrow();
        if node_ref.value.tag_name() != Some("script") {
            return;
        }
        let Some(kind) = crate::engine::html::parser::ScriptKind::from_element(&node_ref.value)
        else {
            return;
        };
        let source = match node_ref.value.get_attr("src").map(str::trim) {
            Some(src) if !src.is_empty() => JsDynamicScriptSource::External(src.to_string()),
            Some(_) => return,
            None => JsDynamicScriptSource::Inline(DomTree::inner_text(&node)),
        };
        (source, kind)
    };
    let _ = with_host_mut(vm, |host| {
        if host.fetch.queued_dynamic_scripts.insert(node_id) {
            host.fetch
                .dynamic_script_requests
                .push(JsDynamicScriptRequest {
                    node_id,
                    source,
                    kind,
                });
        }
    });
}

pub(super) fn queue_dynamic_stylesheet(vm: &mut VM, value: &JSValue) {
    let Some(node_id) = node_dom_id(value) else {
        return;
    };
    let Some(node) = dom_node(vm, value) else {
        return;
    };
    let url = {
        let node = node.borrow();
        if node.value.tag_name() != Some("link")
            || !node
                .value
                .get_attr("rel")
                .is_some_and(|rel| rel.eq_ignore_ascii_case("stylesheet"))
        {
            return;
        }
        let Some(url) = node.value.get_attr("href").map(str::trim) else {
            return;
        };
        if url.is_empty() {
            return;
        }
        url.to_string()
    };
    let _ = with_host_mut(vm, |host| {
        if host.fetch.queued_dynamic_styles.insert(node_id) {
            host.fetch
                .dynamic_style_requests
                .push(JsDynamicStyleRequest { node_id, url });
        }
    });
}

pub(super) fn get_image_complete(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::undefined());
    };
    let node = node.borrow();
    let source = node.value.get_attr("src").unwrap_or_default().trim();
    let complete = source.is_empty()
        || with_host(vm, |host| {
            host.fetch.finished_image_sources.contains(source)
        })
        .unwrap_or(false);
    Ok(JSValue::from_bool(complete))
}

pub(super) fn queue_dynamic_image(vm: &mut VM, value: &JSValue) {
    let Some(node_id) = node_dom_id(value) else {
        return;
    };
    let Some(node) = dom_node(vm, value) else {
        return;
    };
    let source = {
        let node = node.borrow();
        if node.value.tag_name() != Some("img") {
            return;
        }
        let Some(source) = node.value.get_attr("src").map(str::trim) else {
            return;
        };
        if source.is_empty() {
            return;
        }
        source.to_string()
    };
    let _ = with_host_mut(vm, |host| {
        if host.fetch.queued_dynamic_images.get(&node_id) != Some(&source) {
            host.fetch
                .queued_dynamic_images
                .insert(node_id, source.clone());
            host.fetch
                .dynamic_image_requests
                .push(JsDynamicImageRequest { source });
        }
    });
}

pub(crate) fn remove_child(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(parent) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::null());
    };
    let Some(child_value) = args.get(1).cloned() else {
        return Ok(JSValue::null());
    };
    let Some(child) = dom_node(vm, &child_value) else {
        return Ok(JSValue::null());
    };
    // Find the child's assigned slot before removal.
    let old_slot = find_node_assigned_slot(&child);
    let Some(detached) = TreeNode::remove_child(&parent, &child) else {
        return Ok(JSValue::null());
    };
    // Dispatch slotchange on the slot the child was assigned to.
    if let Some(slot) = old_slot {
        let _ = dispatch_slotchange(vm, &slot);
    }
    notify_subtree_disconnected(vm, &detached);
    if let Some(dom_id) = node_dom_id(&child_value) {
        cleanup_iframe_state(vm, dom_id);
        let _ = with_host_mut(vm, |host| {
            host.detached_nodes.insert(dom_id, detached);
        });
    }
    mark_dom_dirty(vm);
    Ok(child_value)
}

pub(super) fn remove_node(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let this = args.first().unwrap_or(&UNDEFINED);
    let Some(node) = dom_node(vm, this) else {
        return Ok(JSValue::undefined());
    };
    // Find the node's assigned slot before removal.
    let old_slot = find_node_assigned_slot(&node);
    if TreeNode::detach(&node) {
        // Dispatch slotchange on the slot the node was assigned to.
        if let Some(slot) = old_slot {
            let _ = dispatch_slotchange(vm, &slot);
        }
        notify_subtree_disconnected(vm, &node);
        if let Some(dom_id) = node_dom_id(this) {
            cleanup_iframe_state(vm, dom_id);
            let _ = with_host_mut(vm, |host| {
                host.detached_nodes.insert(dom_id, node);
            });
        }
        mark_dom_dirty(vm);
    }
    Ok(JSValue::undefined())
}

pub(crate) fn replace_child(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(parent) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::null());
    };
    let Some(new_child_value) = args.get(1).cloned() else {
        return Ok(JSValue::null());
    };
    let Some(new_child) = dom_node(vm, &new_child_value) else {
        return Ok(JSValue::null());
    };
    let Some(old_child_value) = args.get(2).cloned() else {
        return Ok(JSValue::null());
    };
    let Some(old_child) = dom_node(vm, &old_child_value) else {
        return Ok(JSValue::null());
    };
    // Find the old child's assigned slot before replacement.
    let old_slot = find_node_assigned_slot(&old_child);
    let inserted = TreeNode::insert_before(&parent, Rc::clone(&new_child), &old_child);
    if !inserted {
        return Ok(JSValue::null());
    }
    let Some(detached) = TreeNode::remove_child(&parent, &old_child) else {
        return Ok(JSValue::null());
    };
    // Dispatch slotchange on the old child's assigned slot.
    if let Some(ref slot) = old_slot {
        let _ = dispatch_slotchange(vm, slot);
    }
    // Dispatch slotchange on the new child's assigned slot (if different).
    let new_slot = find_node_assigned_slot(&new_child);
    if let Some(slot) = &new_slot
        && old_slot
            .as_ref()
            .map(|s| !Rc::ptr_eq(s, slot))
            .unwrap_or(true)
    {
        let _ = dispatch_slotchange(vm, slot);
    }
    notify_subtree_disconnected(vm, &detached);
    if let Some(dom_id) = node_dom_id(&old_child_value) {
        cleanup_iframe_state(vm, dom_id);
        let _ = with_host_mut(vm, |host| {
            host.detached_nodes.insert(dom_id, detached);
        });
    }
    if let Some(dom_id) = node_dom_id(&new_child_value) {
        let _ = with_host_mut(vm, |host| {
            host.detached_nodes.remove(&dom_id);
        });
    }
    notify_subtree_connected(vm, &new_child);
    queue_dynamic_script(vm, &new_child_value);
    queue_dynamic_stylesheet(vm, &new_child_value);
    queue_dynamic_image(vm, &new_child_value);
    mark_dom_dirty(vm);
    Ok(old_child_value)
}

pub(crate) fn clone_node(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let this = args.first().unwrap_or(&UNDEFINED);
    let Some(node) = dom_node(vm, this) else {
        return Ok(JSValue::null());
    };

    let deep = args.get(1).is_some_and(JSValue::to_boolean);
    let cloned = if deep {
        deep_clone_tree(&node)
    } else {
        shallow_clone_node(&node)
    };

    Ok(expose_detached_node(vm, cloned).unwrap_or(JSValue::null()))
}

/// `document.importNode(node, deep)` — adopts a copy of `node` into this
/// document. Deep-clones by default like `cloneNode`, and is the canonical
/// way to instantiate `<template>` content:
/// `document.importNode(template.content, true)` returns a detached fragment
/// whose children can be appended into the page.
pub(crate) fn import_node(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.get(1).unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::null());
    };
    // Spec: `importNode(node)` defaults `deep` to true.
    let deep = args.get(2).map(JSValue::to_boolean).unwrap_or(true);
    let cloned = if deep {
        deep_clone_tree(&node)
    } else {
        shallow_clone_node(&node)
    };
    Ok(expose_detached_node(vm, cloned).unwrap_or(JSValue::null()))
}

pub(super) fn shallow_clone_node(node: &NodeRef<HtmlNodeType>) -> NodeRef<HtmlNodeType> {
    let value = match &node.borrow().value {
        HtmlNodeType::Document => HtmlNodeType::Element {
            tag_name: "__document__".to_string(),
            attributes: Vec::new(),
        },
        value => value.clone(),
    };

    TreeNode::new(value)
}

pub(super) fn deep_clone_tree(node: &NodeRef<HtmlNodeType>) -> NodeRef<HtmlNodeType> {
    let cloned = shallow_clone_node(node);
    for child in node.borrow().children() {
        let cloned_child = deep_clone_tree(child);
        TreeNode::append_child(&cloned, cloned_child);
    }
    cloned
}

/// `form.elements` — the form's submittable descendants (`input`, `select`,
/// `textarea`, `button`), as an array-like with a `namedItem(name)` method.
fn get_form_elements(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(form) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(vm.array_from_values(Vec::new()));
    };
    let nodes = form_controls_of(&form);
    let values: Vec<JSValue> = nodes
        .into_iter()
        .filter_map(|node| expose_node(vm, node))
        .collect();
    let array = vm.array_from_values(values);
    // Attach `namedItem` so `form.elements.namedItem("name")` works
    // (HTMLFormControlsCollection API used by Reddit's challenge page).
    if let Some(object) = array.as_object() {
        object.borrow_mut().set(
            "namedItem".to_string(),
            JSValue::from_native_function(form_elements_named_item),
        );
    }
    Ok(array)
}

/// Collects the form controls that belong to `form` (its `input`, `select`,
/// `textarea` and `button` descendants).
fn form_controls_of(form: &NodeRef<HtmlNodeType>) -> Vec<NodeRef<HtmlNodeType>> {
    let mut controls = Vec::new();
    let mut stack = form.borrow().children().to_vec();
    while let Some(child) = stack.pop() {
        let tag = child.borrow().value.tag_name().map(str::to_ascii_lowercase);
        match tag.as_deref() {
            Some("input") | Some("select") | Some("textarea") | Some("button") => {
                controls.push(Rc::clone(&child));
            }
            // Do not descend into nested forms (invalid HTML anyway).
            Some("form") => {}
            _ => stack.extend(child.borrow().children().iter().cloned()),
        }
    }
    controls.reverse();
    controls
}

/// Returns the form submission value for a `<select>` element: the selected
/// option's value (text content if no `value` attribute, per HTML spec),
/// falling back to the first option's value, or empty string if no options.
fn select_form_value(select: &TreeNode<HtmlNodeType>) -> String {
    // Value attribute synced via DomWrite::Value after user interaction
    if let Some(val) = select.value.get_attr("value")
        && !val.is_empty()
    {
        return val.to_string();
    }
    // Get an option's value: `value` attribute, else text content.
    let option_value = |child: &TreeNode<HtmlNodeType>| -> Option<String> {
        child
            .value
            .get_attr("value")
            .map(str::to_string)
            .or_else(|| {
                child.children().iter().find_map(|gc| {
                    let gc = gc.borrow();
                    if let HtmlNodeType::Text(content) = &gc.value {
                        Some(content.clone())
                    } else {
                        None
                    }
                })
            })
    };
    // Find the option with `selected` attribute
    if let Some(child) = select.children().iter().find(|c| {
        let c = c.borrow();
        c.value.tag_name() == Some("option") && c.value.has_attr("selected")
    }) && let Some(val) = option_value(&child.borrow())
    {
        return val;
    }
    // Fall back to first option
    if let Some(child) = select
        .children()
        .iter()
        .find(|c| c.borrow().value.tag_name() == Some("option"))
        && let Some(val) = option_value(&child.borrow())
    {
        return val;
    }
    String::new()
}

/// `form.elements.namedItem(name)` — the first control whose `name` or `id`
/// attribute matches, or `null`.
fn form_elements_named_item(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(receiver) = args.first().and_then(JSValue::as_object) else {
        return Ok(JSValue::null());
    };
    let Some(name) = args.get(1).and_then(JSValue::as_string) else {
        return Ok(JSValue::null());
    };
    // Resolve the collection's entries by index so we reuse the exposed
    // wrappers (and their dom ids) instead of re-exposing raw nodes.
    let length = receiver.borrow().get("length").to_number().max(0.0) as usize;
    for index in 0..length {
        let entry = receiver.borrow().get(&index.to_string());
        let matches = entry
            .as_object()
            .and_then(|object| {
                let dom_id = object.borrow().get("__orinium_dom_id").to_number();
                with_host(vm, |host| {
                    host.refs.get(&(dom_id as u64)).and_then(|w| w.upgrade())
                })
                .flatten()
            })
            .is_some_and(|node| {
                let borrowed = node.borrow();
                let name_attr = borrowed.value.get_attr("name").map(str::to_string);
                let id_attr = borrowed.value.get_attr("id").map(str::to_string);
                name_attr.as_deref() == Some(name) || id_attr.as_deref() == Some(name)
            });
        if matches {
            return Ok(entry);
        }
    }
    Ok(JSValue::null())
}

pub(super) fn form_submit(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    if let Some(form) = args.first().and_then(|v| dom_node(vm, v)) {
        queue_form(vm, &form, None);
    }
    Ok(JSValue::undefined())
}

pub(super) fn form_request_submit(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    if let Some(form) = args.first().and_then(|v| dom_node(vm, v)) {
        let submitter = args.get(1).and_then(|v| dom_node(vm, v));
        request_submit(vm, &form, submitter.as_ref())?;
    }
    Ok(JSValue::undefined())
}

pub(crate) fn request_submit(
    vm: &mut VM,
    form: &NodeRef<HtmlNodeType>,
    submitter: Option<&NodeRef<HtmlNodeType>>,
) -> JSResult<()> {
    let Some(target) = expose_node(vm, Rc::clone(form)) else {
        return Ok(());
    };
    let mut event = JSObject::new();
    event.set("type".into(), JSValue::from_string("submit".into()));
    event.set("bubbles".into(), JSValue::from_bool(true));
    event.set("cancelable".into(), JSValue::from_bool(true));
    event.set("defaultPrevented".into(), JSValue::from_bool(false));
    event.set(
        "preventDefault".into(),
        JSValue::from_native_function(super::events::event_prevent_default),
    );
    event.set(
        "stopPropagation".into(),
        JSValue::from_native_function(super::events::event_stop_propagation),
    );
    event.set(
        "submitter".into(),
        submitter
            .and_then(|s| expose_node(vm, Rc::clone(s)))
            .unwrap_or(JSValue::null()),
    );
    let event = JSValue::from_object(Rc::new(RefCell::new(event)));
    if element_dispatch_event(vm, vec![target, event])?.to_boolean() {
        queue_form(vm, form, submitter);
    }
    Ok(())
}

/// Activate the nearest submit button even when the click hit an inner span.
pub(crate) fn activate_submit_button(
    vm: &mut VM,
    target: &NodeRef<HtmlNodeType>,
) -> JSResult<bool> {
    let mut current = Some(Rc::clone(target));
    let mut button = None;
    while let Some(node) = current {
        current = node.borrow().parent();
        let tag = node.borrow().value.tag_name().map(str::to_owned);
        match tag.as_deref() {
            Some("button" | "input") => {
                let control = node.borrow();
                let default = if tag.as_deref() == Some("button") {
                    "submit"
                } else {
                    "text"
                };
                if control.value.has_attr("disabled")
                    || !control
                        .value
                        .get_attr("type")
                        .unwrap_or(default)
                        .eq_ignore_ascii_case("submit")
                {
                    break;
                }
                button = Some(Rc::clone(&node));
            }
            Some("form") => {
                if button.is_some() {
                    request_submit(vm, &node, button.as_ref())?;
                    return Ok(true);
                }
                break;
            }
            _ => {}
        }
    }
    Ok(false)
}

pub(super) fn queue_form(
    vm: &mut VM,
    form: &NodeRef<HtmlNodeType>,
    submitter: Option<&NodeRef<HtmlNodeType>>,
) {
    let Some(base) = with_host(vm, |host| url::Url::parse(&host.document_url).ok()).flatten()
    else {
        return;
    };
    let form_node = form.borrow();
    let field = |name: &str, default: &str| {
        submitter
            .and_then(|button| {
                button
                    .borrow()
                    .value
                    .get_attr(&format!("form{name}"))
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| {
                form_node
                    .value
                    .get_attr(name)
                    .unwrap_or(default)
                    .to_string()
            })
    };
    let action = field("action", "");
    let Ok(mut target) = base.join(&action) else {
        return;
    };
    let method = field("method", "get").to_ascii_lowercase();
    if !matches!(target.scheme(), "http" | "https") || method == "dialog" {
        return;
    }
    let post = method == "post";
    // This navigation path supports first-party URL-encoded forms only.
    if post
        && (base.origin() != target.origin()
            || !field("enctype", "application/x-www-form-urlencoded")
                .eq_ignore_ascii_case("application/x-www-form-urlencoded"))
    {
        return;
    }
    let mut data = url::form_urlencoded::Serializer::new(String::new());
    for control in form_controls_of(form) {
        let node = control.borrow();
        let Some(name) = node.value.get_attr("name") else {
            continue;
        };
        if name.is_empty() || node.value.has_attr("disabled") {
            continue;
        }
        let tag = node.value.tag_name().unwrap_or("");
        let ty = node
            .value
            .get_attr("type")
            .unwrap_or("")
            .to_ascii_lowercase();
        let active = submitter.is_some_and(|s| Rc::ptr_eq(s, &control));
        let value = match (tag, ty.as_str()) {
            ("button", _) | ("input", "submit" | "image") if !active => continue,
            ("input", "file" | "button" | "reset") => continue,
            ("input", "checkbox" | "radio") => {
                if !crate::engine::html::parser::checkedness(&control) {
                    continue;
                }
                node.value.get_attr("value").unwrap_or("on").to_string()
            }
            ("select", _) => select_form_value(&node),
            ("textarea", _) if !node.value.has_attr("value") => DomTree::inner_text(&control),
            _ => node.value.get_attr("value").unwrap_or("").to_string(),
        };
        let value = value
            .replace("\r\n", "\n")
            .replace('\r', "\n")
            .replace('\n', "\r\n");
        data.append_pair(name, &value);
    }
    let encoded = data.finish();
    let post_body = if post {
        Some(encoded.into_bytes())
    } else {
        target.set_query(Some(&encoded));
        None
    };
    with_host_mut(vm, |host| {
        host.fetch
            .navigation_requests
            .push(crate::engine::js::JsNavigation {
                url: target.to_string(),
                post_body,
            });
    });
}

pub(super) fn element_closest(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::null());
    };
    let Some(selector) = args.get(1).and_then(JSValue::as_string) else {
        return Ok(JSValue::null());
    };
    let Some(closest) = DomTree::element_closest(&node, selector) else {
        return Ok(JSValue::null());
    };
    Ok(expose_node(vm, closest).unwrap_or(JSValue::null()))
}

pub(super) fn element_insert_adjacent_element(
    vm: &mut VM,
    args: Vec<JSValue>,
) -> JSResult<JSValue> {
    let Some(this_value) = args.first().cloned() else {
        return Ok(JSValue::null());
    };
    let Some(this) = dom_node(vm, &this_value) else {
        return Ok(JSValue::null());
    };
    let position = args
        .get(1)
        .and_then(JSValue::as_string)
        .unwrap_or_default()
        .to_ascii_lowercase();
    let Some(child_value) = args.get(2).cloned() else {
        return Ok(JSValue::null());
    };
    if dom_node(vm, &child_value).is_none() {
        return Ok(JSValue::null());
    }
    let Some(parent) = this.borrow().parent() else {
        return Ok(JSValue::null());
    };
    match position.as_str() {
        "beforebegin" => {
            insert_before(
                vm,
                vec![
                    expose_node(vm, Rc::clone(&parent)).unwrap_or(JSValue::null()),
                    child_value.clone(),
                    this_value,
                ],
            )?;
        }
        "afterbegin" => {
            let first = parent.borrow().children().first().cloned();
            match first {
                Some(reference) => {
                    insert_before(
                        vm,
                        vec![
                            expose_node(vm, Rc::clone(&parent)).unwrap_or(JSValue::null()),
                            child_value.clone(),
                            expose_node(vm, reference).unwrap_or(JSValue::null()),
                        ],
                    )?;
                }
                None => {
                    append_child(
                        vm,
                        vec![
                            expose_node(vm, Rc::clone(&parent)).unwrap_or(JSValue::null()),
                            child_value.clone(),
                        ],
                    )?;
                }
            }
        }
        "beforeend" => {
            append_child(
                vm,
                vec![
                    expose_node(vm, Rc::clone(&parent)).unwrap_or(JSValue::null()),
                    child_value.clone(),
                ],
            )?;
        }
        "afterend" => {
            let next = {
                let siblings = parent.borrow().children().to_vec();
                siblings
                    .iter()
                    .position(|node| Rc::ptr_eq(node, &this))
                    .and_then(|index| siblings.get(index + 1).cloned())
            };
            match next {
                Some(reference) => {
                    insert_before(
                        vm,
                        vec![
                            expose_node(vm, Rc::clone(&parent)).unwrap_or(JSValue::null()),
                            child_value.clone(),
                            expose_node(vm, reference).unwrap_or(JSValue::null()),
                        ],
                    )?;
                }
                None => {
                    append_child(
                        vm,
                        vec![
                            expose_node(vm, Rc::clone(&parent)).unwrap_or(JSValue::null()),
                            child_value.clone(),
                        ],
                    )?;
                }
            }
        }
        _ => return Ok(JSValue::null()),
    }
    Ok(child_value)
}

pub(super) fn get_previous_element_sibling(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::null());
    };
    let Some(parent) = node.borrow().parent() else {
        return Ok(JSValue::null());
    };
    let siblings = parent.borrow().children().to_vec();
    let Some(index) = siblings.iter().position(|child| Rc::ptr_eq(child, &node)) else {
        return Ok(JSValue::null());
    };
    let previous = siblings[..index]
        .iter()
        .rev()
        .find(|child| matches!(child.borrow().value, HtmlNodeType::Element { .. }))
        .cloned();
    Ok(previous
        .and_then(|child| expose_node(vm, child))
        .unwrap_or(JSValue::null()))
}

pub(super) fn get_next_element_sibling(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::null());
    };
    let Some(parent) = node.borrow().parent() else {
        return Ok(JSValue::null());
    };
    let siblings = parent.borrow().children().to_vec();
    let Some(index) = siblings.iter().position(|child| Rc::ptr_eq(child, &node)) else {
        return Ok(JSValue::null());
    };
    let next = siblings[index + 1..]
        .iter()
        .find(|child| matches!(child.borrow().value, HtmlNodeType::Element { .. }))
        .cloned();
    Ok(next
        .and_then(|child| expose_node(vm, child))
        .unwrap_or(JSValue::null()))
}

pub(super) fn get_attribute_names(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(vm.array_from_values(Vec::new()));
    };
    let names = match &node.borrow().value {
        HtmlNodeType::Element { attributes, .. } => attributes
            .iter()
            .map(|attribute| JSValue::from_string(attribute.name.clone()))
            .collect(),
        _ => Vec::new(),
    };
    Ok(vm.array_from_values(names))
}

pub(super) fn has_attributes(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::from_bool(false));
    };
    let has = match &node.borrow().value {
        HtmlNodeType::Element { attributes, .. } => !attributes.is_empty(),
        _ => false,
    };
    Ok(JSValue::from_bool(has))
}

pub(super) fn element_insert_adjacent_html(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    insert_adjacent(vm, args, true)
}

pub(super) fn element_insert_adjacent_text(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    insert_adjacent(vm, args, false)
}

/// Shared implementation of `insertAdjacentHTML` and `insertAdjacentText`.
fn insert_adjacent(vm: &mut VM, args: Vec<JSValue>, parse_html: bool) -> JSResult<JSValue> {
    let Some(this_value) = args.first().cloned() else {
        return Err(JSError::TypeError(
            "insertAdjacent called on an invalid receiver".to_string(),
        ));
    };
    let Some(this) = dom_node(vm, &this_value) else {
        return Err(JSError::TypeError(
            "insertAdjacent called on an invalid receiver".to_string(),
        ));
    };
    let position = args
        .get(1)
        .and_then(JSValue::as_string)
        .unwrap_or_default()
        .to_ascii_lowercase();
    if !matches!(
        position.as_str(),
        "beforebegin" | "afterbegin" | "beforeend" | "afterend"
    ) {
        return Err(throw_dom_exception(
            vm,
            "Invalid position for insertAdjacent",
            "SyntaxError",
        ));
    }
    let text = args.get(2).map(JSValue::to_string).unwrap_or_default();

    let (parent_value, reference) = match position.as_str() {
        "beforebegin" | "afterend" => {
            let Some(parent) = this.borrow().parent() else {
                return Ok(JSValue::undefined());
            };
            let parent_value = expose_node(vm, Rc::clone(&parent)).unwrap_or(JSValue::null());
            let reference = if position == "beforebegin" {
                Some(this_value.clone())
            } else {
                let siblings = parent.borrow().children().to_vec();
                siblings
                    .iter()
                    .position(|child| Rc::ptr_eq(child, &this))
                    .and_then(|index| siblings.get(index + 1).cloned())
                    .and_then(|next| expose_node(vm, next))
            };
            (parent_value, reference)
        }
        "afterbegin" => {
            let first = this.borrow().children().first().cloned();
            let reference = first.and_then(|child| expose_node(vm, child));
            (this_value.clone(), reference)
        }
        _ => (this_value.clone(), None),
    };

    let values: Vec<JSValue> = if parse_html {
        let mut parser = HtmlParser::new(&text);
        let fragment = parser.parse_fragment();
        let children = fragment.root.borrow().children().to_vec();
        children
            .into_iter()
            .filter_map(|child| expose_detached_node(vm, child))
            .collect()
    } else {
        let text_node =
            create_text_node(vm, vec![JSValue::undefined(), JSValue::from_string(text)])?;
        vec![text_node]
    };
    for value in values {
        insert_before(
            vm,
            vec![
                parent_value.clone(),
                value,
                reference.clone().unwrap_or(JSValue::null()),
            ],
        )?;
    }
    Ok(JSValue::undefined())
}

pub(super) fn element_matches(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::from_bool(false));
    };
    let Some(selector) = args.get(1).and_then(JSValue::as_string) else {
        return Ok(JSValue::from_bool(false));
    };
    Ok(JSValue::from_bool(DomTree::element_matches_selector(
        &node, selector,
    )))
}

pub(super) fn element_query_selector(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(scope) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::null());
    };
    let Some(selector) = args.get(1).and_then(JSValue::as_string) else {
        return Ok(JSValue::null());
    };
    super::stylesheet::validate_selector(vm, selector)?;
    let Some(node) = DomTree::query_selector_within(&scope, selector) else {
        return Ok(JSValue::null());
    };
    Ok(expose_node(vm, node).unwrap_or(JSValue::null()))
}

pub(super) fn element_query_selector_all(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(scope) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(vm.array_from_values(Vec::new()));
    };
    let Some(selector) = args.get(1).and_then(JSValue::as_string) else {
        return Ok(vm.array_from_values(Vec::new()));
    };
    super::stylesheet::validate_selector(vm, selector)?;
    let nodes = DomTree::query_selector_all_within(&scope, selector);
    Ok(expose_node_list(vm, nodes))
}

pub(super) fn element_get_elements_by_tag_name(
    vm: &mut VM,
    args: Vec<JSValue>,
) -> JSResult<JSValue> {
    let Some(scope) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(vm.array_from_values(Vec::new()));
    };
    let tag_name = args.get(1).unwrap_or(&UNDEFINED).to_string();
    let selector = if tag_name == "*" {
        "*".to_string()
    } else {
        tag_name.to_ascii_lowercase()
    };
    let nodes = DomTree::query_selector_all_within(&scope, &selector);
    Ok(expose_node_list(vm, nodes))
}

pub(crate) fn element_dispatch_event(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(target) = args.first().and_then(JSValue::as_object) else {
        return Err(JSError::TypeError(
            "dispatchEvent called on incompatible receiver".to_string(),
        ));
    };
    let Some(event) = args.get(1).and_then(JSValue::as_object) else {
        return Err(JSError::TypeError(
            "dispatchEvent requires an Event".to_string(),
        ));
    };
    let event_type = event.borrow().get("type").to_string();
    if event_type.is_empty() {
        return Err(JSError::TypeError(
            "Event type must not be empty".to_string(),
        ));
    }

    let target_obj = Rc::clone(&target);
    let composed = event.borrow().get("composed").to_boolean();

    // Build the ancestor path of exposed JS objects: [target, ..., root].
    // Track shadow-root boundaries so that non-composed events stop at the
    // shadow boundary and composedPath() reflects the correct path.
    let mut path: Vec<Rc<RefCell<JSObject>>> = vec![Rc::clone(&target_obj)];
    let mut composed_path: Vec<Rc<RefCell<JSObject>>> = vec![Rc::clone(&target_obj)];
    let mut stopped_at_shadow = false;
    if let Some(mut node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) {
        loop {
            let parent = node.borrow().parent();
            let Some(parent) = parent else { break };
            // Detect crossing from a normal node into a shadow root.
            let crossing_into_shadow =
                matches!(parent.borrow().value, HtmlNodeType::ShadowRoot { .. })
                    && !matches!(node.borrow().value, HtmlNodeType::ShadowRoot { .. });
            node = parent;
            if let Some(object) =
                expose_node(vm, Rc::clone(&node)).and_then(|value| value.as_object())
            {
                path.push(Rc::clone(&object));
                composed_path.push(Rc::clone(&object));
            }
            // For non-composed events, stop at the shadow boundary: do not
            // include nodes above the shadow root, and remember we stopped.
            if !composed && crossing_into_shadow {
                stopped_at_shadow = true;
                break;
            }
        }
    }

    // Set __composedPath on the event object.
    let path_values: Vec<JSValue> = composed_path
        .iter()
        .map(|obj| JSValue::from_object(Rc::clone(obj)))
        .collect();
    event.borrow_mut().set(
        "__composedPath".to_string(),
        vm.array_from_values(path_values),
    );

    propagate_event(vm, &target_obj, &event, path, stopped_at_shadow)
}

/// Runs the capture/target/bubble propagation for an event whose `target` is
/// `target_obj` and whose ancestor path (target first) is `path`.
///
/// `stopped_at_shadow` is true when the path was truncated at a shadow boundary
/// because the event is not composed. In that case, listeners above the shadow
/// root should see the shadow host as the event target (retargeting).
fn propagate_event(
    vm: &mut VM,
    target_obj: &Rc<RefCell<JSObject>>,
    event: &Rc<RefCell<JSObject>>,
    path: Vec<Rc<RefCell<JSObject>>>,
    stopped_at_shadow: bool,
) -> JSResult<JSValue> {
    let event_type = event.borrow().get("type").to_string();
    let bubbles = event.borrow().get("bubbles").to_boolean();

    // Reset propagation state for this dispatch.
    event.borrow_mut().set(
        "__orinium_immediate_propagation_stopped".to_string(),
        JSValue::from_bool(false),
    );
    event
        .borrow_mut()
        .set("cancelBubble".to_string(), JSValue::from_bool(false));
    event.borrow_mut().set(
        "target".to_string(),
        JSValue::from_object(Rc::clone(target_obj)),
    );
    event
        .borrow_mut()
        .set("__orinium_bubbles".to_string(), JSValue::from_bool(bubbles));

    // The retarget target is the shadow host (last element in the path) when
    // the event was stopped at a shadow boundary.
    let retarget_target = if stopped_at_shadow { path.last() } else { None };

    // Capture phase: from the root down to (but excluding) the target.
    for ancestor in path.iter().skip(1).rev() {
        if event_flag(event, "cancelBubble") {
            break;
        }
        dispatch_at_phase(
            vm,
            ancestor,
            event,
            &event_type,
            1, /* capture */
            retarget_target,
        )?;
    }

    // Target phase: the target's own handlers (both capturing and bubbling).
    if !event_flag(event, "cancelBubble") {
        dispatch_at_phase(
            vm,
            target_obj,
            event,
            &event_type,
            2, /* target */
            None,
        )?;
    }

    // Bubble phase: from the target's ancestors up to the root.
    if bubbles {
        for ancestor in path.iter().skip(1) {
            if event_flag(event, "cancelBubble") {
                break;
            }
            dispatch_at_phase(
                vm,
                ancestor,
                event,
                &event_type,
                3, /* bubble */
                retarget_target,
            )?;
        }
    }

    Ok(JSValue::from_bool(!event_flag(event, "defaultPrevented")))
}

/// Invokes the listeners/pending on-element handlers stored on `current` during
/// the given propagation phase.
///
/// `phase` is `1` (capture), `2` (target) or `3` (bubble). During capture only
/// capturing listeners run; during bubble only non-capturing listeners run; the
/// target runs both, plus any inline `on<type>` handler.
///
/// `retarget_target` is `Some(host)` when the event is not composed and crossed
/// a shadow boundary; listeners outside the shadow tree see `host` as `event.target`
/// instead of the original target inside the shadow tree.
fn dispatch_at_phase(
    vm: &mut VM,
    current: &Rc<RefCell<JSObject>>,
    event: &Rc<RefCell<JSObject>>,
    event_type: &str,
    phase: u8,
    retarget_target: Option<&Rc<RefCell<JSObject>>>,
) -> JSResult<()> {
    let current_js = JSValue::from_object(Rc::clone(current));
    event
        .borrow_mut()
        .set("currentTarget".to_string(), current_js.clone());
    event
        .borrow_mut()
        .set("eventPhase".to_string(), JSValue::from_number(phase as f64));

    // Retarget `target` when crossing a shadow boundary for non-composed events.
    if phase != 2
        && let Some(retarget) = retarget_target
    {
        event.borrow_mut().set(
            "target".to_string(),
            JSValue::from_object(Rc::clone(retarget)),
        );
    }

    let dom_id = node_dom_id(&current_js).unwrap_or(0);
    if dom_id == 0 {
        return Ok(());
    }
    let listeners = with_host(vm, |host| {
        host.element_event_listeners
            .get(&dom_id)
            .and_then(|events| events.get(event_type))
            .cloned()
            .unwrap_or_default()
    })
    .unwrap_or_default();

    if phase == 2 {
        let handler = current.borrow().get(&format!("on{event_type}"));
        if is_callable(&handler) {
            vm.call(
                handler,
                current_js.clone(),
                vec![JSValue::from_object(Rc::clone(event))],
            )?;
        }
    }

    for (listener, capture) in listeners {
        if event_flag(event, "__orinium_immediate_propagation_stopped") {
            break;
        }
        if (phase == 1 && !capture) || (phase == 3 && capture) {
            continue;
        }
        vm.call(
            listener,
            current_js.clone(),
            vec![JSValue::from_object(Rc::clone(event))],
        )?;
    }

    // stopImmediatePropagation halts all remaining propagation.
    if event_flag(event, "__orinium_immediate_propagation_stopped") {
        event
            .borrow_mut()
            .set("cancelBubble".to_string(), JSValue::from_bool(true));
    }
    Ok(())
}

/// The DOM `node.hasChildNodes()` method: returns true if the node has at
/// least one child node.
pub(crate) fn element_has_child_nodes(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::from_bool(false));
    };
    Ok(JSValue::from_bool(!node.borrow().children().is_empty()))
}

/// The DOM `element.click()` method: synthesizes a bubbling click event
/// (detail 1) and dispatches it through the capture/bubble propagation engine.
fn element_click(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(target) = args.first().and_then(JSValue::as_object) else {
        return Ok(JSValue::undefined());
    };
    // A checkbox or radio updates its checkedness as part of the activation
    // behaviour, which is what makes it observable through `:checked`.
    let clicked = dom_node(vm, args.first().unwrap_or(&JSValue::undefined()));
    if let Some(node) = &clicked {
        run_form_control_activation(node);
        mark_dom_dirty(vm);
    }
    let mut event = JSObject::new();
    event.set(
        "type".to_string(),
        JSValue::from_string("click".to_string()),
    );
    event.set("bubbles".to_string(), JSValue::from_bool(true));
    event.set("cancelable".to_string(), JSValue::from_bool(true));
    event.set("detail".to_string(), JSValue::from_number(1.0));
    event.set("defaultPrevented".to_string(), JSValue::from_bool(false));
    event.set("cancelBubble".to_string(), JSValue::from_bool(false));
    event.set("eventPhase".to_string(), JSValue::from_number(0.0));
    event.set(
        "preventDefault".to_string(),
        JSValue::from_native_function(super::events::event_prevent_default),
    );
    event.set(
        "stopPropagation".to_string(),
        JSValue::from_native_function(super::events::event_stop_propagation),
    );
    event.set(
        "stopImmediatePropagation".to_string(),
        JSValue::from_native_function(super::events::event_stop_immediate_propagation),
    );
    let event = Rc::new(RefCell::new(event));

    // Build the ancestor path (target first) like element_dispatch_event.
    let target_obj = Rc::clone(&target);
    let mut path: Vec<Rc<RefCell<JSObject>>> = vec![Rc::clone(&target_obj)];
    if let Some(mut node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) {
        loop {
            let parent = node.borrow().parent();
            let Some(parent) = parent else { break };
            node = parent;
            if let Some(object) =
                expose_node(vm, Rc::clone(&node)).and_then(|value| value.as_object())
            {
                path.push(object);
            }
        }
    }
    let allowed = propagate_event(vm, &target_obj, &event, path, false)?;
    if allowed.to_boolean()
        && let Some(node) = clicked
    {
        activate_submit_button(vm, &node)?;
    }
    Ok(allowed)
}

pub(crate) fn element_contains(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(container) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::from_bool(false));
    };
    let Some(mut candidate) = args.get(1).and_then(|value| dom_node(vm, value)) else {
        return Ok(JSValue::from_bool(false));
    };

    loop {
        if Rc::ptr_eq(&container, &candidate) {
            return Ok(JSValue::from_bool(true));
        }
        let parent = { candidate.borrow().parent() };
        let Some(parent) = parent else {
            return Ok(JSValue::from_bool(false));
        };
        candidate = parent;
    }
}

/// `element.assignedSlot`: returns the `<slot>` element this node is assigned
/// to, or null if not assigned to any slot.
fn element_assigned_slot(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::null());
    };

    let Some(slot_node) = find_node_assigned_slot(&node) else {
        return Ok(JSValue::null());
    };

    Ok(
        crate::engine::js::web_apis::dom::document::expose_node(vm, slot_node)
            .unwrap_or(JSValue::null()),
    )
}

/// Recursively collect all `<slot>` elements under the given node.
pub(crate) fn collect_slots(
    node: &crate::engine::tree::NodeRef<crate::engine::html::HtmlNodeType>,
    output: &mut Vec<crate::engine::tree::NodeRef<crate::engine::html::HtmlNodeType>>,
) {
    let b = node.borrow();
    if let crate::engine::html::HtmlNodeType::Element { tag_name, .. } = &b.value
        && tag_name.eq_ignore_ascii_case("slot")
    {
        output.push(Rc::clone(node));
    }
    for child in b.children() {
        collect_slots(child, output);
    }
    drop(b);
}

/// `element.slot` getter: returns the `slot` content attribute value.
fn get_element_slot(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::undefined());
    };
    let value = {
        let b = node.borrow();
        match &b.value {
            crate::engine::html::HtmlNodeType::Element { attributes, .. } => attributes
                .iter()
                .find(|a| a.name == "slot")
                .map(|a| a.value.clone()),
            _ => None,
        }
    };
    Ok(JSValue::from_string(value.unwrap_or_default()))
}

/// `element.slot` setter: sets the `slot` content attribute.
fn set_element_slot(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::undefined());
    };
    let value = args.get(1).cloned().unwrap_or(JSValue::undefined());
    let value_str = value.as_string().unwrap_or_default();

    // Find old assigned slot before modification.
    let old_slot = find_node_assigned_slot(&node);

    let mut b = node.borrow_mut();
    if let crate::engine::html::HtmlNodeType::Element { attributes, .. } = &mut b.value {
        attributes.retain(|a| a.name != "slot");
        if !value_str.is_empty() {
            attributes.push(crate::engine::html::parser::OwnedAttribute {
                name: "slot".to_string(),
                value: value_str.to_string(),
            });
        }
    }
    drop(b);

    // Find new assigned slot after modification.
    let new_slot = find_node_assigned_slot(&node);

    // Dispatch `slotchange` on affected slots.
    let old_ptr = old_slot.as_ref().map(|s| Rc::as_ptr(s).cast::<*const ()>());
    let new_ptr = new_slot.as_ref().map(|s| Rc::as_ptr(s).cast::<*const ()>());
    if let Some(old) = &old_slot
        && old_ptr != new_ptr
    {
        let _ = dispatch_slotchange(vm, old);
    }
    if let Some(new) = &new_slot
        && new_ptr != old_ptr
    {
        let _ = dispatch_slotchange(vm, new);
    }

    Ok(JSValue::undefined())
}

/// `HTMLDetailsElement.open` getter: reflects the `open` content attribute.
fn get_element_open(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::undefined());
    };
    let is_details = {
        let b = node.borrow();
        matches!(&b.value, crate::engine::html::HtmlNodeType::Element { tag_name, .. } if tag_name.eq_ignore_ascii_case("details"))
    };
    if !is_details {
        return Ok(JSValue::undefined());
    }
    let open = {
        let b = node.borrow();
        match &b.value {
            crate::engine::html::HtmlNodeType::Element { attributes, .. } => attributes
                .iter()
                .any(|a| a.name.eq_ignore_ascii_case("open")),
            _ => false,
        }
    };
    Ok(JSValue::from_bool(open))
}

/// `HTMLDetailsElement.open` setter: reflects to the `open` content attribute.
fn set_element_open(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::undefined());
    };
    let is_details = {
        let b = node.borrow();
        matches!(&b.value, crate::engine::html::HtmlNodeType::Element { tag_name, .. } if tag_name.eq_ignore_ascii_case("details"))
    };
    if !is_details {
        return Ok(JSValue::undefined());
    }
    let value = args.get(1).cloned().unwrap_or(JSValue::undefined());
    let should_open = value.as_boolean().unwrap_or(false);

    let mut b = node.borrow_mut();
    if let crate::engine::html::HtmlNodeType::Element { attributes, .. } = &mut b.value {
        attributes.retain(|a| !a.name.eq_ignore_ascii_case("open"));
        if should_open {
            attributes.push(crate::engine::html::parser::OwnedAttribute {
                name: "open".to_string(),
                value: String::new(),
            });
        }
    }
    drop(b);

    Ok(JSValue::undefined())
}

/// Find the `<slot>` element that the given node is currently assigned to,
/// or None if not assigned to any slot.
fn find_node_assigned_slot(
    node: &crate::engine::tree::NodeRef<crate::engine::html::HtmlNodeType>,
) -> Option<crate::engine::tree::NodeRef<crate::engine::html::HtmlNodeType>> {
    // Read the `slot` content attribute.
    let slot_name = {
        let b = node.borrow();
        match &b.value {
            crate::engine::html::HtmlNodeType::Element { attributes, .. } => attributes
                .iter()
                .find(|a| a.name == "slot")
                .map(|a| a.value.clone()),
            _ => None,
        }
    };

    // Find the enclosing shadow root. For nodes inside a shadow tree, the
    // shadow root is an ancestor. For light DOM children of a shadow host,
    // the shadow root is a child of the host element (a sibling in tree
    // terms), so we look for a ShadowRoot child of the parent element.
    let shadow_root = {
        // First: walk up looking for a ShadowRoot ancestor.
        let mut current = Some(Rc::clone(node));
        while let Some(n) = current.clone() {
            if matches!(
                n.borrow().value,
                crate::engine::html::HtmlNodeType::ShadowRoot { .. }
            ) {
                break;
            }
            current = n.borrow().parent();
        }
        if let Some(root) = current {
            Some(root)
        } else {
            // Fallback: check if the parent element hosts a shadow root.
            let parent = node.borrow().parent()?;
            let parent_b = parent.borrow();
            let is_parent_element = matches!(
                parent_b.value,
                crate::engine::html::HtmlNodeType::Element { .. }
            );
            drop(parent_b);
            if !is_parent_element {
                return None;
            }
            parent
                .borrow()
                .children()
                .iter()
                .find(|child| {
                    matches!(
                        child.borrow().value,
                        crate::engine::html::HtmlNodeType::ShadowRoot { .. }
                    )
                })
                .cloned()
        }
    };

    let shadow_root = shadow_root?;

    find_assigned_slot_internal(&shadow_root, slot_name)
}

/// Find the slot element in the shadow tree matching the given slot name.
fn find_assigned_slot_internal(
    shadow_root: &crate::engine::tree::NodeRef<crate::engine::html::HtmlNodeType>,
    slot_name: Option<String>,
) -> Option<crate::engine::tree::NodeRef<crate::engine::html::HtmlNodeType>> {
    let mut slots: Vec<crate::engine::tree::NodeRef<crate::engine::html::HtmlNodeType>> =
        Vec::new();
    collect_slots(shadow_root, &mut slots);

    if let Some(name) = slot_name {
        for slot in &slots {
            let b = slot.borrow();
            if let crate::engine::html::HtmlNodeType::Element { attributes, .. } = &b.value
                && attributes
                    .iter()
                    .any(|a| a.name == "name" && a.value == name)
            {
                return Some(Rc::clone(slot));
            }
        }
        None
    } else {
        for slot in &slots {
            let b = slot.borrow();
            if let crate::engine::html::HtmlNodeType::Element { attributes, .. } = &b.value
                && !attributes.iter().any(|a| a.name == "name")
            {
                return Some(Rc::clone(slot));
            }
        }
        None
    }
}

/// Find the light-DOM nodes currently assigned to the given `<slot>` element.
pub(crate) fn find_assigned_nodes_for_slot(
    slot_node: &crate::engine::tree::NodeRef<crate::engine::html::HtmlNodeType>,
) -> Vec<crate::engine::tree::NodeRef<crate::engine::html::HtmlNodeType>> {
    // Read the slot's `name` attribute.
    let slot_name = {
        let b = slot_node.borrow();
        match &b.value {
            crate::engine::html::HtmlNodeType::Element { attributes, .. } => attributes
                .iter()
                .find(|a| a.name == "name")
                .map(|a| a.value.clone()),
            _ => None,
        }
    };

    // Walk up from the slot to find the enclosing shadow root.
    let shadow_root = {
        let mut current = Some(Rc::clone(slot_node));
        while let Some(n) = current.clone() {
            if matches!(
                n.borrow().value,
                crate::engine::html::HtmlNodeType::ShadowRoot { .. }
            ) {
                break;
            }
            current = n.borrow().parent();
        }
        current
    };

    let Some(shadow_root) = shadow_root else {
        return Vec::new();
    };

    // The shadow root's parent is the host element; its other children are
    // the light DOM children eligible for slot assignment.
    let host = match shadow_root.borrow().parent() {
        Some(h) => h,
        None => return Vec::new(),
    };
    let light_children: Vec<_> = host
        .borrow()
        .children()
        .iter()
        .filter(|c| {
            !matches!(
                c.borrow().value,
                crate::engine::html::HtmlNodeType::ShadowRoot { .. }
            )
        })
        .cloned()
        .collect();

    let mut assigned: Vec<crate::engine::tree::NodeRef<crate::engine::html::HtmlNodeType>> =
        Vec::new();

    for lc in &light_children {
        let lc_b = lc.borrow();
        match &lc_b.value {
            crate::engine::html::HtmlNodeType::Element { attributes, .. } => {
                let child_slot_attr = attributes
                    .iter()
                    .find(|a| a.name == "slot")
                    .map(|a| a.value.clone());
                drop(lc_b);
                match (&slot_name, &child_slot_attr) {
                    (Some(name), Some(attr)) if attr == name => {
                        assigned.push(Rc::clone(lc));
                    }
                    (None, None) => {
                        assigned.push(Rc::clone(lc));
                    }
                    _ => {}
                }
            }
            _ => {
                drop(lc_b);
            }
        }
    }

    assigned
}

/// `slot.assignedNodes()`: returns the nodes assigned to this slot.
pub(crate) fn slot_assigned_nodes(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let this = args.first().cloned().unwrap_or(JSValue::undefined());
    let Some(slot_node) = dom_node(vm, &this) else {
        return Ok(JSValue::undefined());
    };
    let nodes = find_assigned_nodes_for_slot(&slot_node);
    Ok(expose_node_list(vm, nodes))
}

/// `slot.assignedElements()`: returns the elements assigned to this slot.
pub(crate) fn slot_assigned_elements(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    // In this implementation, only elements are assigned to slots (text nodes
    // are not projected), so assignedElements is equivalent to assignedNodes.
    slot_assigned_nodes(vm, args)
}

/// Dispatch a `slotchange` event on the given `<slot>` element.
pub(crate) fn dispatch_slotchange(
    vm: &mut VM,
    slot_node: &crate::engine::tree::NodeRef<crate::engine::html::HtmlNodeType>,
) -> JSResult<()> {
    let slot_obj =
        crate::engine::js::web_apis::dom::document::expose_node(vm, Rc::clone(slot_node))
            .and_then(|v| v.as_object().map(|o| Rc::clone(&o)));
    let Some(slot_obj) = slot_obj else {
        return Ok(());
    };

    // Create the slotchange event: bubbles: false, composed: false
    let event_prototype = vm
        .global_object
        .borrow()
        .get("Event")
        .as_object()
        .and_then(|ctor| ctor.borrow().get("prototype").as_object());
    let mut event = match event_prototype {
        Some(p) => JSObject::with_prototype(Some(p)),
        None => JSObject::new(),
    };
    event.define_property(
        "type".to_string(),
        Property::read_only(JSValue::from_string("slotchange".to_string())),
    );
    event.define_property(
        "bubbles".to_string(),
        Property::read_only(JSValue::from_bool(false)),
    );
    event.define_property(
        "cancelable".to_string(),
        Property::read_only(JSValue::from_bool(false)),
    );
    event.define_property(
        "composed".to_string(),
        Property::read_only(JSValue::from_bool(false)),
    );
    event.set(
        "target".to_string(),
        JSValue::from_object(Rc::clone(&slot_obj)),
    );
    event.set(
        "currentTarget".to_string(),
        JSValue::from_object(Rc::clone(&slot_obj)),
    );

    let _ = element_dispatch_event(
        vm,
        vec![
            JSValue::from_object(slot_obj),
            JSValue::from_object(Rc::new(RefCell::new(event))),
        ],
    );
    Ok(())
}

pub(super) fn focus_element(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(dom_id) = node_dom_id(args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::undefined());
    };
    let _ = with_host_mut(vm, |host| {
        host.active_element = Some(dom_id);
    });
    Ok(JSValue::undefined())
}

pub(super) fn blur_element(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(dom_id) = node_dom_id(args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::undefined());
    };
    let _ = with_host_mut(vm, |host| {
        if host.active_element == Some(dom_id) {
            host.active_element = None;
        }
    });
    Ok(JSValue::undefined())
}

pub(super) fn add_element_event_listener(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(dom_id) = node_dom_id(args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::undefined());
    };
    let Some(event_type) = args.get(1).and_then(JSValue::as_string_owned) else {
        return Ok(JSValue::undefined());
    };
    let Some(listener) = args.get(2).filter(|value| is_callable(value)).cloned() else {
        return Ok(JSValue::undefined());
    };
    let capture = args.get(3).is_some_and(|v| match v.as_object() {
        Some(o) => o.borrow().get("capture").to_boolean(),
        None => v.as_boolean() == Some(true),
    });

    let _ = with_host_mut(vm, |host| {
        let listeners = host
            .element_event_listeners
            .entry(dom_id)
            .or_default()
            .entry(event_type.clone())
            .or_default();
        if !listeners
            .iter()
            .any(|(candidate, c)| c == &capture && candidate.strict_equals(&listener))
        {
            listeners.push((listener, capture));
        }
    });
    Ok(JSValue::undefined())
}

pub(super) fn remove_element_event_listener(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(dom_id) = node_dom_id(args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::undefined());
    };
    let Some(event_type) = args.get(1).and_then(JSValue::as_string) else {
        return Ok(JSValue::undefined());
    };
    let Some(listener) = args.get(2) else {
        return Ok(JSValue::undefined());
    };
    let _ = with_host_mut(vm, |host| {
        if let Some(listeners) = host
            .element_event_listeners
            .get_mut(&dom_id)
            .and_then(|events| events.get_mut(event_type))
        {
            listeners.retain(|(candidate, _)| !candidate.strict_equals(listener));
        }
    });
    Ok(JSValue::undefined())
}

pub(crate) fn accessor_property(
    getter: pixi_byte::NativeFunctionType,
    setter: pixi_byte::NativeFunctionType,
) -> Property {
    Property {
        value: JSValue::undefined(),
        enumerable: true,
        writable: false,
        configurable: false,
        getter: Some(JSValue::from_native_function(getter)),
        setter: Some(JSValue::from_native_function(setter)),
    }
}

pub(crate) fn read_only_accessor_property(getter: pixi_byte::NativeFunctionType) -> Property {
    Property {
        value: JSValue::undefined(),
        enumerable: true,
        writable: false,
        configurable: false,
        getter: Some(JSValue::from_native_function(getter)),
        setter: None,
    }
}

/// Configurable, non-enumerable read-only accessor property.
///
/// Prototype interfaces (e.g. `Node.prototype`) expose their accessors as
/// configurable per the DOM spec. WebComponent polyfills gate on this via
/// `Object.getOwnPropertyDescriptor(...).configurable`.
pub(crate) fn configurable_read_only_accessor_property(
    getter: pixi_byte::NativeFunctionType,
) -> Property {
    Property {
        value: JSValue::undefined(),
        enumerable: false,
        writable: false,
        configurable: true,
        getter: Some(JSValue::from_native_function(getter)),
        setter: None,
    }
}

/// Configurable, non-enumerable accessor property with getter and setter.
pub(crate) fn configurable_accessor_property(
    getter: pixi_byte::NativeFunctionType,
    setter: pixi_byte::NativeFunctionType,
) -> Property {
    Property {
        value: JSValue::undefined(),
        enumerable: false,
        writable: false,
        configurable: true,
        getter: Some(JSValue::from_native_function(getter)),
        setter: Some(JSValue::from_native_function(setter)),
    }
}

pub(crate) fn get_parent_node(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::null());
    };
    let Some(parent) = node.borrow().parent() else {
        return Ok(JSValue::null());
    };
    Ok(expose_node(vm, parent).unwrap_or(JSValue::null()))
}

pub(crate) fn get_parent_element(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::null());
    };
    let Some(parent) = node.borrow().parent() else {
        return Ok(JSValue::null());
    };
    if !matches!(parent.borrow().value, HtmlNodeType::Element { .. }) {
        return Ok(JSValue::null());
    }
    Ok(expose_node(vm, parent).unwrap_or(JSValue::null()))
}

pub(crate) fn get_is_connected(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(mut node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::from_bool(false));
    };

    loop {
        let (is_document, parent) = {
            let node = node.borrow();
            (matches!(node.value, HtmlNodeType::Document), node.parent())
        };
        if is_document {
            return Ok(JSValue::from_bool(true));
        }
        let Some(parent) = parent else {
            return Ok(JSValue::from_bool(false));
        };
        node = parent;
    }
}

/// `Node.ownerDocument`.
///
/// The creating document is recorded on the node itself, so this stays correct
/// for a node that is not in a tree yet and for a node belonging to a document
/// made by `DOMImplementation.createDocument`. Falls back to the tree root when
/// a node was parsed or cloned into a document without going through one of its
/// factory methods, and to the top-level document as a last resort.
pub(crate) fn get_owner_document(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::null());
    };
    let recorded = node.borrow().owner_document();
    let mut root = Some(Rc::clone(&node));
    while let Some(current) = root {
        if matches!(current.borrow().value, HtmlNodeType::Document) {
            if with_host(vm, |host| host.dom_id_for_node(&current)).is_some() {
                return Ok(super::document::expose_node(vm, current).unwrap_or(JSValue::null()));
            }
            break;
        }
        root = current.borrow().parent();
    }
    if let Some(document_dom_id) = recorded
        && let Some(document) =
            with_host(vm, |host| host.objects.get(&document_dom_id).cloned()).flatten()
    {
        return Ok(JSValue::from_object(document));
    }
    Ok(with_host(vm, |host| host.document.as_ref().cloned())
        .flatten()
        .map(JSValue::from_object)
        .unwrap_or(JSValue::null()))
}

/// `Node.getRootNode()`: returns the root of the node's tree
/// (a document, document fragment, or shadow root).
///
/// A shadow root keeps its host element as `parent` in this DOM tree, so the
/// walk stops at the boundary by default; `{composed: true}` continues through
/// the host and returns the shadow-including root (usually the document).
pub(crate) fn node_get_root_node(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(mut node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::null());
    };
    let composed = args
        .get(1)
        .and_then(JSValue::as_object)
        .map(|options| options.borrow().get("composed").to_boolean())
        .unwrap_or(false);
    loop {
        if !composed && matches!(node.borrow().value, HtmlNodeType::ShadowRoot { .. }) {
            break;
        }
        let parent = { node.borrow().parent() };
        let Some(parent) = parent else { break };
        node = parent;
    }
    if matches!(node.borrow().value, HtmlNodeType::ShadowRoot { .. }) {
        let shadow_dom_id = with_host(vm, |host| {
            host.refs.iter().find_map(|(id, weak)| {
                weak.upgrade()
                    .is_some_and(|n| Rc::ptr_eq(&n, &node))
                    .then_some(*id)
            })
        })
        .flatten();
        if let Some(dom_id) = shadow_dom_id {
            return Ok(super::document::expose_shadow_root(vm, &node, dom_id)
                .map(JSValue::from_object)
                .unwrap_or(JSValue::null()));
        }
    }
    Ok(expose_node(vm, node).unwrap_or(JSValue::null()))
}

pub(super) fn get_namespace_uri(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    namespace_uri(vm, args.first().unwrap_or(&UNDEFINED))
}

pub(super) fn namespace_uri(vm: &VM, this: &JSValue) -> JSResult<JSValue> {
    if let Some(dom_id) = node_dom_id(this)
        && let Some(namespace) =
            with_host(vm, |host| host.namespaces.get(&dom_id).cloned()).flatten()
    {
        return if namespace.is_empty() {
            Ok(JSValue::null())
        } else {
            Ok(JSValue::from_string(namespace))
        };
    }

    let Some(mut node) = dom_node(vm, this) else {
        return Ok(JSValue::null());
    };
    loop {
        let (tag_name, parent) = {
            let node = node.borrow();
            (
                node.value.tag_name().map(str::to_ascii_lowercase),
                node.parent(),
            )
        };
        match tag_name.as_deref() {
            Some("svg") => return Ok(JSValue::from_string(SVG_NAMESPACE.to_string())),
            Some("math") => return Ok(JSValue::from_string(MATHML_NAMESPACE.to_string())),
            _ => {}
        }
        let Some(parent) = parent else {
            return Ok(JSValue::from_string(HTML_NAMESPACE.to_string()));
        };
        node = parent;
    }
}

pub(crate) fn get_child_nodes(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(vm.array_from_values(Vec::new()));
    };
    let children = node.borrow().children().to_vec();
    Ok(expose_node_list(vm, children))
}

pub(super) fn get_template_content(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::undefined());
    };
    // A parsed `<template>` keeps its inert children in a DocumentFragment
    // child (`template.content`); runtime-created templates get one lazily so
    // that `template.content` is never undefined.
    let existing = {
        let borrowed = node.borrow();
        borrowed
            .children()
            .iter()
            .find(|c| matches!(c.borrow().value, HtmlNodeType::DocumentFragment))
            .cloned()
    };
    let fragment = existing
        .unwrap_or_else(|| TreeNode::add_child_value(&node, HtmlNodeType::DocumentFragment));
    Ok(expose_node(vm, fragment).unwrap_or(JSValue::undefined()))
}

pub(crate) fn get_first_child(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    get_edge_child(vm, &args, true)
}

pub(crate) fn get_last_child(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    get_edge_child(vm, &args, false)
}

pub(super) fn get_edge_child(vm: &mut VM, args: &[JSValue], first: bool) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::null());
    };
    let child = if first {
        node.borrow().children().first().cloned()
    } else {
        node.borrow().children().last().cloned()
    };
    Ok(child
        .and_then(|child| expose_node(vm, child))
        .unwrap_or(JSValue::null()))
}

pub(crate) fn get_next_sibling(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    get_sibling(vm, &args, 1)
}

pub(crate) fn get_previous_sibling(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    get_sibling(vm, &args, -1)
}

pub(super) fn get_sibling(vm: &mut VM, args: &[JSValue], offset: isize) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::null());
    };
    let Some(parent) = node.borrow().parent() else {
        return Ok(JSValue::null());
    };
    let sibling = {
        let parent = parent.borrow();
        let Some(index) = parent
            .children()
            .iter()
            .position(|candidate| Rc::ptr_eq(candidate, &node))
        else {
            return Ok(JSValue::null());
        };
        let sibling_index = index as isize + offset;
        (sibling_index >= 0)
            .then(|| parent.children().get(sibling_index as usize).cloned())
            .flatten()
    };
    Ok(sibling
        .and_then(|sibling| expose_node(vm, sibling))
        .unwrap_or(JSValue::null()))
}

pub(crate) fn get_element_children(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(vm.array_from_values(Vec::new()));
    };
    let children = node
        .borrow()
        .children()
        .iter()
        .filter(|child| matches!(child.borrow().value, HtmlNodeType::Element { .. }))
        .cloned()
        .collect();
    Ok(expose_node_list(vm, children))
}

pub(super) fn element_tag_name(node: &NodeRef<HtmlNodeType>) -> Option<String> {
    match &node.borrow().value {
        HtmlNodeType::Element { tag_name, .. } => Some(tag_name.to_ascii_lowercase()),
        _ => None,
    }
}

pub(super) fn get_class_list(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(dom_id) = node_dom_id(args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::null());
    };
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::null());
    };
    let class_list = vm.array_from_values(
        class_tokens(&node)
            .into_iter()
            .map(JSValue::from_string)
            .collect(),
    );
    let Some(class_list_object) = class_list.as_object() else {
        unreachable!("array_from_values must return an object");
    };
    let mut class_list = class_list_object.borrow_mut();
    define_node_id(&mut class_list, dom_id);
    class_list.set(
        "contains".to_string(),
        JSValue::from_native_function(class_list_contains),
    );
    class_list.set(
        "add".to_string(),
        JSValue::from_native_function(class_list_add),
    );
    class_list.set(
        "remove".to_string(),
        JSValue::from_native_function(class_list_remove),
    );
    class_list.set(
        "toggle".to_string(),
        JSValue::from_native_function(class_list_toggle),
    );
    drop(class_list);
    Ok(JSValue::from_object(class_list_object))
}

pub(super) fn get_class_name(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::from_string(String::new()));
    };
    let value = node
        .borrow()
        .value
        .get_attr("class")
        .unwrap_or("")
        .to_string();
    Ok(JSValue::from_string(value))
}

pub(super) fn get_element_id(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::from_string(String::new()));
    };
    let id = node.borrow().value.get_attr("id").unwrap_or("").to_string();
    Ok(JSValue::from_string(id))
}

/// Returns a DOMStringMap snapshot from the element's `data-*` attributes.
fn get_dataset(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let mut dataset = JSObject::new();
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::from_object(Rc::new(RefCell::new(dataset))));
    };
    let borrowed = node.borrow();
    let HtmlNodeType::Element { attributes, .. } = &borrowed.value else {
        return Ok(JSValue::from_object(Rc::new(RefCell::new(dataset))));
    };
    for attribute in attributes {
        let Some(suffix) = attribute.name.strip_prefix("data-") else {
            continue;
        };
        let mut key = String::with_capacity(suffix.len());
        let mut uppercase_next = false;
        for character in suffix.chars() {
            if character == '-' {
                uppercase_next = true;
            } else if uppercase_next && character.is_ascii_lowercase() {
                key.push(character.to_ascii_uppercase());
                uppercase_next = false;
            } else {
                key.push(character);
                uppercase_next = false;
            }
        }
        dataset.set(key, JSValue::from_string(attribute.value.clone()));
    }
    Ok(JSValue::from_object(Rc::new(RefCell::new(dataset))))
}

pub(super) fn set_element_id(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::undefined());
    };
    let id = args
        .get(1)
        .map(JSValue::to_console_string)
        .unwrap_or_default();
    node.borrow_mut().value.set_attr("id", id);
    mark_dom_dirty(vm);
    Ok(JSValue::undefined())
}

pub(super) fn set_class_name(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::undefined());
    };
    let value = args.get(1).map(JSValue::to_string).unwrap_or_default();
    node.borrow_mut().value.set_attr("class", value);
    mark_dom_dirty(vm);
    Ok(JSValue::undefined())
}

pub(crate) fn get_style(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(dom_id) = node_dom_id(args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::null());
    };
    let csd_proto = css_style_declaration_prototype(vm);
    let style = with_host_mut(vm, |host| {
        if let Some(style) = host.styles.get(&dom_id) {
            return Rc::clone(style);
        }

        let style = make_style_declaration(dom_id, false, csd_proto);
        host.styles.insert(dom_id, Rc::clone(&style));
        style
    })
    .ok_or_else(|| JSError::InternalError("JS host is unavailable".to_string()))?;
    Ok(JSValue::from_object(style))
}

/// Returns (creating on demand) the read-only `CSSStyleDeclaration` backing
/// `getComputedStyle(element)`. The object is cached on the host per DOM id so
/// repeated reads observe refreshed values without allocating new wrappers.
pub(crate) fn get_computed_style_declaration(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(dom_id) = node_dom_id(args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::null());
    };
    let csd_proto = css_style_declaration_prototype(vm);
    let style = with_host_mut(vm, |host| {
        if let Some(style) = host.computed_style_declarations.get(&dom_id) {
            return Rc::clone(style);
        }
        let style = make_style_declaration(dom_id, true, csd_proto);
        host.computed_style_declarations
            .insert(dom_id, Rc::clone(&style));
        style
    })
    .ok_or_else(|| JSError::InternalError("JS host is unavailable".to_string()))?;
    Ok(JSValue::from_object(style))
}

/// Returns `CSSStyleDeclaration.prototype` from the global scope, or `None`
/// if the CSS global has not been installed yet.
fn css_style_declaration_prototype(vm: &VM) -> Option<Rc<RefCell<JSObject>>> {
    let global = vm.global_object.borrow();
    let csd = global.get("CSSStyleDeclaration");
    csd.as_object()
        .and_then(|ctor| ctor.borrow().get("prototype").as_object())
}

pub(super) fn make_style_declaration(
    dom_id: u64,
    computed: bool,
    proto: Option<Rc<RefCell<JSObject>>>,
) -> Rc<RefCell<JSObject>> {
    // Inherit from CSSStyleDeclaration.prototype when available, falling back
    // to a bare object if the CSS global has not been installed yet.
    let mut style = match proto {
        Some(p) => JSObject::with_prototype(Some(Rc::clone(&p))),
        None => JSObject::new(),
    };
    define_node_id(&mut style, dom_id);
    if computed {
        style.set(
            "__orinium_computed_style".to_string(),
            JSValue::from_bool(true),
        );
    }
    style.define_property(
        "cssText".to_string(),
        accessor_property(get_style_css_text, set_style_css_text),
    );
    style.set(
        "setProperty".to_string(),
        JSValue::from_native_function(style_set_property),
    );
    style.set(
        "getPropertyValue".to_string(),
        JSValue::from_native_function(style_get_property_value),
    );
    style.set(
        "removeProperty".to_string(),
        JSValue::from_native_function(style_remove_property),
    );
    style.set(
        "toString".to_string(),
        JSValue::from_native_function(style_to_string),
    );
    style.set(
        "valueOf".to_string(),
        JSValue::from_native_function(style_value_of),
    );
    style.set(
        "__host_get_property__".to_string(),
        JSValue::from_native_function(style_host_get_property),
    );
    style.set(
        "__host_set_property__".to_string(),
        JSValue::from_native_function(style_host_set_property),
    );
    style.set(
        "__call__".to_string(),
        JSValue::from_native_function(style_call),
    );
    Rc::new(RefCell::new(style))
}

/// `String(styleDeclaration)` resolves through `toString` to the serialized
/// declaration block, matching the CSSOM `cssText` serialization.
fn style_to_string(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    get_style_css_text(vm, args)
}

pub(super) fn style_value_of(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    Ok(args.first().cloned().unwrap_or(JSValue::undefined()))
}

/// True when the receiver is a computed-style declaration, i.e. the final
/// cascade result rather than the element's inline `style` attribute.
fn is_computed_style_receiver(vm: &mut VM, args: &[JSValue]) -> bool {
    let _ = vm;
    args.first()
        .and_then(JSValue::as_object)
        .map(|object| object.borrow().get("__orinium_computed_style").as_boolean() == Some(true))
        .unwrap_or(false)
}

pub(super) fn get_style_css_text(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    if is_computed_style_receiver(vm, &args) {
        let node = dom_node(vm, args.first().unwrap_or(&UNDEFINED));
        let css_text = node
            .as_ref()
            .map(|node| {
                let declarations = computed_style_declarations(vm, node);
                serialize_style_declarations(&declarations)
            })
            .unwrap_or_default();
        return Ok(JSValue::from_string(css_text));
    }
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::from_string(String::new()));
    };
    let css_text = node
        .borrow()
        .value
        .get_attr("style")
        .unwrap_or("")
        .to_string();
    Ok(JSValue::from_string(css_text))
}

pub(super) fn set_style_css_text(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    if is_computed_style_receiver(vm, &args) {
        return Ok(JSValue::undefined());
    }
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::undefined());
    };
    let css_text = args.get(1).map(JSValue::to_string).unwrap_or_default();
    if css_text.is_empty() {
        node.borrow_mut().value.remove_attr("style");
    } else {
        node.borrow_mut().value.set_attr("style", css_text);
    }
    mark_dom_dirty(vm);
    Ok(JSValue::undefined())
}

pub(super) fn style_set_property(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(name) = args.get(1).map(JSValue::to_string) else {
        return Ok(JSValue::undefined());
    };
    let value = args.get(2).map(JSValue::to_string).unwrap_or_default();
    let priority = args.get(3).map(JSValue::to_string).unwrap_or_default();
    set_style_property(vm, &args, &name, &value, &priority)?;
    Ok(JSValue::undefined())
}

pub(super) fn style_get_property_value(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(name) = args.get(1).map(JSValue::to_string) else {
        return Ok(JSValue::from_string(String::new()));
    };
    Ok(JSValue::from_string(read_style_property(
        vm,
        &args,
        &style_property_name(&name),
    )))
}

pub(super) fn style_remove_property(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(name) = args.get(1).map(JSValue::to_string) else {
        return Ok(JSValue::from_string(String::new()));
    };
    let previous = read_style_property(vm, &args, &style_property_name(&name));
    set_style_property(vm, &args, &style_property_name(&name), "", "")?;
    Ok(JSValue::from_string(previous))
}

pub(super) fn style_host_get_property(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(name) = args.get(1).map(JSValue::to_string) else {
        return Ok(JSValue::undefined());
    };
    if !is_plausible_css_property_key(&name) {
        return Ok(JSValue::undefined());
    }
    Ok(JSValue::from_string(read_style_property(
        vm,
        &args,
        &style_property_name(&name),
    )))
}

pub(super) fn style_host_set_property(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(name) = args.get(1).map(JSValue::to_string) else {
        return Ok(JSValue::undefined());
    };
    let value = args.get(2).map(JSValue::to_string).unwrap_or_default();
    set_style_property(vm, &args, &style_property_name(&name), &value, "")?;
    Ok(JSValue::undefined())
}

/// `style()` callable wrapper: `element.style()` returns the inline style
/// declaration object. `__call__` receives the host element as `this` and
/// resolves it back to the cached `CSSStyleDeclaration`.
fn style_call(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(dom_id) = node_dom_id(args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::null());
    };
    let style = with_host(vm, |host| host.styles.get(&dom_id).cloned())
        .ok_or_else(|| JSError::InternalError("JS host is unavailable".to_string()))?
        .ok_or_else(|| JSError::InternalError("style not found".to_string()))?;
    Ok(JSValue::from_object(style))
}

/// CSS property names are `-`-separated identifiers; engine-internal keys such
/// as `@@toPrimitive` or `<?>` must not be treated as style properties (reads
/// of those must answer `undefined`, not an empty string).
fn is_plausible_css_property_key(key: &str) -> bool {
    !key.is_empty()
        && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        && key
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '-')
}

pub(super) fn read_style_property(vm: &mut VM, args: &[JSValue], name: &str) -> String {
    if is_computed_style_receiver(vm, args) {
        return read_computed_style_property(vm, args, name);
    }
    read_inline_style_property(vm, args, name)
}

/// Walks up to the topmost ancestor, i.e. the root of the tree `node` lives
/// in. Works for the main document and for an iframe's own tree alike.
fn tree_root_of(node: &NodeRef<HtmlNodeType>) -> NodeRef<HtmlNodeType> {
    let mut current = Rc::clone(node);
    loop {
        let parent = current.borrow().parent();
        match parent {
            Some(parent) => current = parent,
            None => return current,
        }
    }
}

/// Computed declarations for `node`, preferring the snapshot the layouter
/// committed and resolving the cascade on demand when there is none.
///
/// The on-demand path serves headless callers (and any read before the first
/// committed layout), which have no laid-out box tree to serialize from.
fn computed_style_declarations(vm: &mut VM, node: &NodeRef<HtmlNodeType>) -> Vec<(String, String)> {
    let dom_id = with_host(vm, |host| host.dom_id_for_node(node)).flatten();
    let (dom_id, committed) = match dom_id {
        Some(dom_id) => {
            let committed =
                with_host(vm, |host| host.computed_styles.get(&dom_id).cloned()).flatten();
            (Some(dom_id), committed)
        }
        None => (None, None),
    };
    if let Some(declarations) = committed {
        return declarations;
    }
    // Without a dom id the element was never exposed to scripts, so nothing can
    // have a cached cascade entry for it either.
    let Some(dom_id) = dom_id else {
        return Vec::new();
    };

    let (dom_version, viewport) = with_host(vm, |host| {
        (
            host.dom.version(),
            (host.viewport.0 as f32, host.viewport.1 as f32),
        )
    })
    .unwrap_or((0, (0.0, 0.0)));
    let environment =
        MediaEnvironment::new(viewport, crate::engine::layouter::types::ColorScheme::Light);
    let root = tree_root_of(node);
    with_host_mut(vm, |host| {
        host.computed_style_resolver
            .declarations(&root, node, dom_id, dom_version, &environment)
    })
    .unwrap_or_default()
}

/// The winning value of `name` in a serialized declaration list.
fn lookup_declaration(declarations: &[(String, String)], name: &str) -> Option<String> {
    declarations
        .iter()
        .rev()
        .find(|(property, _)| property.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.clone())
}

pub(super) fn read_computed_style_property(vm: &mut VM, args: &[JSValue], name: &str) -> String {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return String::new();
    };
    let declarations = computed_style_declarations(vm, &node);
    if let Some(value) = lookup_declaration(&declarations, name) {
        return value;
    }
    // Property absent from the resolved cascade (e.g. no rule sets it): fall
    // back to the inline `style` attribute so hand-written inline values still
    // read back.
    read_inline_style_property(vm, args, name)
}

pub(super) fn read_inline_style_property(vm: &mut VM, args: &[JSValue], name: &str) -> String {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return String::new();
    };
    let style = node
        .borrow()
        .value
        .get_attr("style")
        .unwrap_or("")
        .to_string();
    parse_style_declarations(&style)
        .into_iter()
        .rev()
        .find(|(property, _)| property.eq_ignore_ascii_case(name))
        .map(|(_, value)| strip_important(&value).to_string())
        .unwrap_or_default()
}

pub(super) fn set_style_property(
    vm: &mut VM,
    args: &[JSValue],
    name: &str,
    value: &str,
    priority: &str,
) -> JSResult<()> {
    if is_computed_style_receiver(vm, args) {
        return Ok(());
    }
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(());
    };
    let style = node
        .borrow()
        .value
        .get_attr("style")
        .unwrap_or("")
        .to_string();
    let mut declarations = parse_style_declarations(&style);
    declarations.retain(|(property, _)| !property.eq_ignore_ascii_case(name));
    if !value.is_empty() {
        let value = if priority.eq_ignore_ascii_case("important") {
            format!("{} !important", value.trim())
        } else {
            value.trim().to_string()
        };
        declarations.push((name.to_string(), value));
    }

    let css_text = serialize_style_declarations(&declarations);
    if css_text.is_empty() {
        node.borrow_mut().value.remove_attr("style");
    } else {
        node.borrow_mut().value.set_attr("style", css_text);
    }
    mark_dom_dirty(vm);
    Ok(())
}

pub(super) fn parse_style_declarations(css_text: &str) -> Vec<(String, String)> {
    css_text
        .split(';')
        .filter_map(|declaration| {
            let (name, value) = declaration.split_once(':')?;
            let name = name.trim();
            (!name.is_empty()).then(|| (name.to_string(), value.trim().to_string()))
        })
        .collect()
}

pub(super) fn serialize_style_declarations(declarations: &[(String, String)]) -> String {
    declarations
        .iter()
        .map(|(name, value)| format!("{name}: {value};"))
        .collect::<Vec<_>>()
        .join(" ")
}

pub(super) fn strip_important(value: &str) -> &str {
    value
        .strip_suffix("!important")
        .map(str::trim_end)
        .unwrap_or(value)
}

pub(crate) fn style_property_name(name: &str) -> String {
    if name.starts_with("--") {
        return name.to_string();
    }
    if name == "cssFloat" {
        return "float".to_string();
    }

    let mut result = String::new();
    if name.starts_with("ms") && name.chars().nth(2).is_some_and(char::is_uppercase) {
        result.push('-');
    }
    for character in name.chars() {
        if character.is_uppercase() {
            result.push('-');
            result.extend(character.to_lowercase());
        } else {
            result.push(character);
        }
    }
    result
}

pub(super) fn class_list_contains(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::from_bool(false));
    };
    let Some(token) = class_token(args.get(1)) else {
        return Ok(JSValue::from_bool(false));
    };
    Ok(JSValue::from_bool(
        class_tokens(&node).iter().any(|class| class == token),
    ))
}

pub(super) fn class_list_add(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::undefined());
    };
    let mut classes = class_tokens(&node);
    let mut changed = false;
    for value in args.iter().skip(1) {
        let Some(token) = class_token(Some(value)) else {
            continue;
        };
        if !classes.iter().any(|class| class == token) {
            classes.push(token.to_string());
            changed = true;
        }
    }
    if changed {
        set_class_tokens(&node, &classes);
        mark_dom_dirty(vm);
    }
    Ok(JSValue::undefined())
}

pub(super) fn class_list_remove(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::undefined());
    };
    let removals: Vec<&str> = args
        .iter()
        .skip(1)
        .filter_map(|value| class_token(Some(value)))
        .collect();
    let mut classes = class_tokens(&node);
    let old_len = classes.len();
    classes.retain(|class| !removals.iter().any(|removal| class == removal));
    if classes.len() != old_len {
        set_class_tokens(&node, &classes);
        mark_dom_dirty(vm);
    }
    Ok(JSValue::undefined())
}

pub(super) fn class_list_toggle(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::from_bool(false));
    };
    let Some(token) = class_token(args.get(1)) else {
        return Ok(JSValue::from_bool(false));
    };
    let mut classes = class_tokens(&node);
    let position = classes.iter().position(|class| class == token);
    let should_have = args
        .get(2)
        .map(JSValue::to_boolean)
        .unwrap_or(position.is_none());

    let changed = match (position, should_have) {
        (Some(position), false) => {
            classes.remove(position);
            true
        }
        (None, true) => {
            classes.push(token.to_string());
            true
        }
        _ => false,
    };
    if changed {
        set_class_tokens(&node, &classes);
        mark_dom_dirty(vm);
    }
    Ok(JSValue::from_bool(should_have))
}

pub(super) fn class_token(value: Option<&JSValue>) -> Option<&str> {
    let token = value?.as_string()?;
    (!token.is_empty() && !token.chars().any(char::is_whitespace)).then_some(token)
}

pub(super) fn class_tokens(node: &NodeRef<HtmlNodeType>) -> Vec<String> {
    let value = node
        .borrow()
        .value
        .get_attr("class")
        .unwrap_or("")
        .to_string();
    split_html_space(&value).map(str::to_string).collect()
}

pub(super) fn set_class_tokens(node: &NodeRef<HtmlNodeType>, classes: &[String]) {
    node.borrow_mut().value.set_attr("class", classes.join(" "));
}

pub(crate) fn get_text_content(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::null());
    };
    Ok(JSValue::from_string(DomTree::inner_text(&node)))
}

pub(super) fn set_text_content(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::undefined());
    };
    let new_text = args
        .get(1)
        .map(|v| v.to_console_string())
        .unwrap_or_default();
    // Replacing the children removes them from the document, so any custom
    // element in them is torn down first.
    let old_children = node.borrow().children().to_vec();
    for child in &old_children {
        notify_subtree_disconnected(vm, child);
    }
    DomTree::set_text_content(&node, &new_text);
    mark_dom_dirty(vm);
    Ok(JSValue::undefined())
}

pub(super) fn get_inner_text(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    get_text_content(vm, args)
}

pub(super) fn set_inner_text(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    set_text_content(vm, args)
}

// Comment node: read/write data from HtmlNodeType::Comment(data)

pub(super) fn get_comment_data(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::null());
    };
    let data = match &node.borrow().value {
        HtmlNodeType::Comment(d) => d.clone(),
        _ => String::new(),
    };
    Ok(JSValue::from_string(data))
}

pub(super) fn set_comment_data(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::undefined());
    };
    let new_data = args
        .get(1)
        .map(JSValue::to_console_string)
        .unwrap_or_default();
    if let HtmlNodeType::Comment(d) = &mut node.borrow_mut().value {
        *d = new_data;
    }
    mark_dom_dirty(vm);
    Ok(JSValue::undefined())
}

// ProcessingInstruction node: read/write data from HtmlNodeType::ProcessingInstruction

pub(super) fn get_pi_data(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::null());
    };
    let data = match &node.borrow().value {
        HtmlNodeType::ProcessingInstruction { data, .. } => data.clone(),
        _ => String::new(),
    };
    Ok(JSValue::from_string(data))
}

pub(super) fn set_pi_data(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::undefined());
    };
    let new_data = args
        .get(1)
        .map(JSValue::to_console_string)
        .unwrap_or_default();
    if let HtmlNodeType::ProcessingInstruction { data, .. } = &mut node.borrow_mut().value {
        *data = new_data;
    }
    mark_dom_dirty(vm);
    Ok(JSValue::undefined())
}

pub(super) fn escape_html_text(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

pub(super) fn escape_html_attribute(value: &str) -> String {
    escape_html_text(value).replace('"', "&quot;")
}

pub(super) fn is_void_html_element(tag_name: &str) -> bool {
    matches!(
        tag_name,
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
    )
}

pub(super) fn serialize_html_node(node: &NodeRef<HtmlNodeType>) -> String {
    let (value, children) = {
        let node = node.borrow();
        (node.value.clone(), node.children().to_vec())
    };
    match value {
        HtmlNodeType::Text(text) => escape_html_text(&text),
        HtmlNodeType::Comment(comment) => format!("<!--{comment}-->"),
        HtmlNodeType::Element {
            tag_name,
            attributes,
        } => {
            let mut html = format!("<{tag_name}");
            for attribute in attributes {
                html.push(' ');
                html.push_str(&attribute.name);
                html.push_str("=\"");
                html.push_str(&escape_html_attribute(&attribute.value));
                html.push('"');
            }
            html.push('>');
            if !is_void_html_element(&tag_name) {
                for child in children {
                    html.push_str(&serialize_html_node(&child));
                }
                html.push_str("</");
                html.push_str(&tag_name);
                html.push('>');
            }
            html
        }
        _ => String::new(),
    }
}

pub(crate) fn get_inner_html(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::null());
    };
    let children = node.borrow().children().to_vec();
    Ok(JSValue::from_string(
        children.iter().map(serialize_html_node).collect::<String>(),
    ))
}

/// `element.outerHTML` — serializes the element itself and its children.
pub(crate) fn get_outer_html(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::null());
    };
    Ok(JSValue::from_string(serialize_html_node(&node)))
}

pub(crate) fn set_inner_html(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let this = args.first().cloned().unwrap_or(JSValue::undefined());
    let Some(mut node) = dom_node(vm, &this) else {
        return Ok(JSValue::undefined());
    };
    // `template.innerHTML` writes into the template's `content` fragment, not
    // into the template element's own children.
    if node.borrow().value.tag_name() == Some("template") {
        let content = get_template_content(vm, vec![this])?;
        let Some(fragment) = dom_node(vm, &content) else {
            return Ok(JSValue::undefined());
        };
        node = fragment;
    }
    if !matches!(
        node.borrow().value,
        HtmlNodeType::Element { .. }
            | HtmlNodeType::ShadowRoot { .. }
            | HtmlNodeType::DocumentFragment
    ) {
        return Ok(JSValue::undefined());
    }
    let html = args.get(1).map(JSValue::to_string).unwrap_or_default();
    let old_children = node.borrow().children().to_vec();
    let _ = with_host_mut(vm, |host| {
        for child in &old_children {
            if let Some(dom_id) = host.dom_id_for_node(child) {
                host.detached_nodes.insert(dom_id, Rc::clone(child));
            }
        }
    });
    // The replaced children are removed from the document, so their custom
    // elements are torn down before the new markup is parsed.
    for child in &old_children {
        notify_subtree_disconnected(vm, child);
    }
    node.borrow_mut().clear_children();

    // `innerHTML` is fragment parsing, not document parsing: parsing as a
    // document wrapped the markup in implied html/head/body and dropped
    // whitespace-only text nodes, which shifted Svelte's counted
    // `nextSibling` steps between comment anchors onto the wrong nodes.
    let mut parser = HtmlParser::new(&html);
    let fragment = parser.parse_fragment();
    let children = fragment.root.borrow().children().to_vec();
    for child in children {
        TreeNode::append_child(&node, child);
    }
    // `innerHTML` markup is parsed into elements that have no class yet; on a
    // connected element they are upgraded and connected here, like the parser's
    // insertion steps in a browser.
    let inserted_children: Vec<_> = node.borrow().children().to_vec();
    for child in &inserted_children {
        notify_subtree_connected(vm, child);
    }
    mark_dom_dirty(vm);
    Ok(JSValue::undefined())
}

pub(super) fn reflected_string_property(
    vm: &mut VM,
    args: &[JSValue],
    name: &str,
) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::from_string(String::new()));
    };
    let value = node.borrow().value.get_attr(name).unwrap_or("").to_string();
    Ok(JSValue::from_string(value))
}

/// `href` and `src` reflect absolute URLs, as browsers do.
///
/// Sites compare `<link>.href` with `new URL(dep, import.meta.url).href` to
/// decide whether a stylesheet or preload is already in the document, so a raw
/// attribute value here makes them append duplicate `<link>` elements and wait
/// on `load` events that never come.
fn reflected_url_property(vm: &mut VM, args: &[JSValue], name: &str) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::from_string(String::new()));
    };
    let raw = node
        .borrow()
        .value
        .get_attr(name)
        .unwrap_or("")
        .trim()
        .to_string();
    if raw.is_empty() {
        return Ok(JSValue::from_string(String::new()));
    }
    let base = with_host(vm, |host| {
        let document_url = host.document_url.as_str().to_string();
        let base_href = host
            .dom
            .query_selector_all("base")
            .into_iter()
            .find_map(|node| node.borrow().value.get_attr("href").map(str::to_string));
        match base_href {
            Some(href) => url::Url::parse(&document_url)
                .and_then(|base| base.join(&href))
                .map(|url| url.to_string())
                .unwrap_or(document_url),
            None => document_url,
        }
    })
    .unwrap_or_default();
    let resolved = url::Url::parse(&base)
        .ok()
        .and_then(|base| base.join(&raw).ok())
        .map(|url| url.to_string())
        .unwrap_or(raw);
    Ok(JSValue::from_string(resolved))
}

pub(super) fn set_reflected_string_property(
    vm: &mut VM,
    args: &[JSValue],
    name: &str,
) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::undefined());
    };
    let value = args
        .get(1)
        .map(JSValue::to_console_string)
        .unwrap_or_default();
    node.borrow_mut().value.set_attr(name, value);
    if name == "src"
        && let Some(element) = args.first()
    {
        queue_dynamic_image(vm, element);
        queue_iframe_source_if_needed(vm, element);
    }
    mark_dom_dirty(vm);
    Ok(JSValue::undefined())
}

pub(super) fn reflected_boolean_property(
    vm: &mut VM,
    args: &[JSValue],
    name: &str,
) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::from_bool(false));
    };
    Ok(JSValue::from_bool(
        node.borrow().value.get_attr(name).is_some(),
    ))
}

pub(super) fn set_reflected_boolean_property(
    vm: &mut VM,
    args: &[JSValue],
    name: &str,
) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::undefined());
    };
    let enabled = args.get(1).map(JSValue::to_boolean).unwrap_or(false);
    if enabled {
        node.borrow_mut().value.set_attr(name, String::new());
        mark_dom_dirty(vm);
    } else if node.borrow_mut().value.remove_attr(name).is_some() {
        mark_dom_dirty(vm);
    }
    Ok(JSValue::undefined())
}

/// The lowercase `type` of an `input`, defaulting to `text` when unset, which
/// is what decides whether it can be checked.
fn input_type(node: &NodeRef<HtmlNodeType>) -> String {
    node.borrow()
        .value
        .get_attr("type")
        .unwrap_or("text")
        .trim()
        .to_ascii_lowercase()
}

/// The name shared by a radio group, which is scoped to the tree so that
/// same-named radios in different documents stay independent.
fn radio_group_name(node: &NodeRef<HtmlNodeType>) -> Option<String> {
    let name = node.borrow().value.get_attr("name")?.to_string();
    let root = tree_root_of(node);
    let mut stack = vec![root];
    let mut found = None;
    while let Some(current) = stack.pop() {
        let children = current.borrow().children().to_vec();
        for child in children {
            let is_radio = child.borrow().value.tag_name() == Some("input")
                && input_type(&child) == "radio"
                && child.borrow().value.get_attr("name") == Some(name.as_str());
            if is_radio && found.is_none() {
                found = Some(Rc::clone(&child));
            }
            stack.push(child);
        }
    }
    found.map(|peer| {
        peer.borrow()
            .value
            .get_attr("name")
            .unwrap_or("")
            .to_string()
    })
}

/// Applies `input.checked = value` semantics: the live state changes while the
/// `checked` attribute, which is `defaultChecked`, is left untouched. Checking a
/// radio also unchecks the rest of its group.
fn set_checked_state(node: &NodeRef<HtmlNodeType>, checked: bool) {
    if checked && input_type(node) == "radio" {
        let name = radio_group_name(node);
        if let Some(name) = name {
            let root = tree_root_of(node);
            let mut stack = vec![root];
            while let Some(current) = stack.pop() {
                let children = current.borrow().children().to_vec();
                for child in children {
                    if child.borrow().value.tag_name() == Some("input")
                        && input_type(&child) == "radio"
                        && child.borrow().value.get_attr("name") == Some(name.as_str())
                        && !Rc::ptr_eq(&child, node)
                    {
                        child.borrow().set_checkedness(false);
                    }
                    stack.push(child);
                }
            }
        }
    }
    node.borrow().set_checkedness(checked);
}

/// The activation behaviour of a checkbox or radio when it is clicked: a
/// checkbox toggles, a radio becomes checked and clears its group.
fn run_form_control_activation(node: &NodeRef<HtmlNodeType>) {
    if node.borrow().value.tag_name() != Some("input") {
        return;
    }
    match input_type(node).as_str() {
        "checkbox" => {
            let next = !crate::engine::html::parser::checkedness(node);
            set_checked_state(node, next);
        }
        "radio" => set_checked_state(node, true),
        _ => {}
    }
}

pub(super) fn get_element_checked(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::undefined());
    };
    Ok(JSValue::from_bool(
        crate::engine::html::parser::checkedness(&node),
    ))
}

pub(super) fn set_element_checked(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::undefined());
    };
    let checked = args.get(1).map(JSValue::to_boolean).unwrap_or(false);
    set_checked_state(&node, checked);
    // Checkedness is observable through `:checked`, so the tree is dirty.
    mark_dom_dirty(vm);
    Ok(JSValue::undefined())
}

/// `defaultChecked` is the `checked` content attribute, which only seeds the
/// live checkedness and is never changed by clicking or by `checked = ...`.
fn get_element_default_checked(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::undefined());
    };
    let present = node.borrow().value.get_attr("checked").is_some();
    Ok(JSValue::from_bool(present))
}

pub(super) fn set_element_default_checked(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::undefined());
    };
    let present = args.get(1).map(JSValue::to_boolean).unwrap_or(false);
    if present {
        node.borrow_mut().value.set_attr("checked", String::new());
    } else {
        node.borrow_mut().value.remove_attr("checked");
    }
    mark_dom_dirty(vm);
    Ok(JSValue::undefined())
}

/// All `<option>` descendants of a `<select>`, in document order (including
/// options nested in `<optgroup>`).
fn select_options(select: &NodeRef<HtmlNodeType>) -> Vec<NodeRef<HtmlNodeType>> {
    let mut options = Vec::new();
    let mut stack: Vec<NodeRef<HtmlNodeType>> =
        select.borrow().children().iter().rev().cloned().collect();
    while let Some(node) = stack.pop() {
        let tag = node.borrow().value.tag_name().map(str::to_ascii_lowercase);
        match tag.as_deref() {
            Some("option") => options.push(node),
            // A nested select is invalid markup; do not leak its options.
            Some("select") => {}
            _ => {
                let children = node.borrow().children().to_vec();
                stack.extend(children.into_iter().rev());
            }
        }
    }
    options
}

/// `option.value`: the `value` content attribute, else its text content.
fn select_option_value(option: &NodeRef<HtmlNodeType>) -> String {
    if let Some(value) = option.borrow().value.get_attr("value") {
        return value.to_string();
    }
    DomTree::inner_text(option).trim().to_string()
}

/// `select.value`: the option carrying the `selected` attribute. A value
/// written by the renderer (the user picked in the native popup) is mirrored
/// on the select itself, so that is consulted before falling back to the first
/// option, which a single select exposes when nothing is explicitly selected.
fn select_value(select: &NodeRef<HtmlNodeType>) -> String {
    let options = select_options(select);
    if let Some(option) = options
        .iter()
        .find(|option| option.borrow().value.has_attr("selected"))
    {
        return select_option_value(option);
    }
    if let Some(value) = select.borrow().value.get_attr("value") {
        return value.to_string();
    }
    options.first().map(select_option_value).unwrap_or_default()
}

/// Applies `select.value = value` by moving the `selected` attribute to the
/// matching option, mirroring the value onto the select so the renderer and
/// form submission observe the same state.
fn set_select_value(vm: &mut VM, select: &NodeRef<HtmlNodeType>, value: &str) {
    let options = select_options(select);
    let mut matched = false;
    for option in &options {
        let select_it = !matched && select_option_value(option) == value;
        if select_it {
            matched = true;
        }
        let mut option = option.borrow_mut();
        if select_it {
            option.value.set_attr("selected", String::new());
        } else {
            option.value.remove_attr("selected");
        }
    }
    {
        let mut select = select.borrow_mut();
        if matched {
            select.value.set_attr("value", value.to_string());
        } else {
            select.value.remove_attr("value");
        }
    }
    mark_dom_dirty(vm);
}

pub(super) fn set_select_selected_index(vm: &mut VM, select: &NodeRef<HtmlNodeType>, index: isize) {
    let options = select_options(select);
    for (position, option) in options.iter().enumerate() {
        let select_it = position as isize == index;
        let mut option = option.borrow_mut();
        if select_it {
            option.value.set_attr("selected", String::new());
        } else {
            option.value.remove_attr("selected");
        }
    }
    let value = options
        .get(index.max(0) as usize)
        .filter(|_| index >= 0)
        .map(select_option_value);
    {
        let mut select = select.borrow_mut();
        match value {
            Some(value) => {
                select.value.set_attr("value", value);
            }
            None => {
                select.value.remove_attr("value");
            }
        }
    }
    mark_dom_dirty(vm);
}

pub(super) fn is_select_element(node: &NodeRef<HtmlNodeType>) -> bool {
    node.borrow()
        .value
        .tag_name()
        .is_some_and(|tag| tag.eq_ignore_ascii_case("select"))
}

pub(super) fn get_element_value(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    if let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) {
        if is_select_element(&node) {
            return Ok(JSValue::from_string(select_value(&node)));
        }
        let is_option = node
            .borrow()
            .value
            .tag_name()
            .is_some_and(|tag| tag.eq_ignore_ascii_case("option"));
        if is_option {
            return Ok(JSValue::from_string(select_option_value(&node)));
        }
    }
    reflected_string_property(vm, &args, "value")
}

/// `select.options`: the option elements as an array-like collection.
fn get_element_options(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(vm.array_from_values(Vec::new()));
    };
    let values: Vec<JSValue> = select_options(&node)
        .into_iter()
        .filter_map(|option| expose_node(vm, option))
        .collect();
    let array = vm.array_from_values(values);
    if let Some(object) = array.as_object() {
        object.borrow_mut().set(
            "item".to_string(),
            JSValue::from_native_function(element_options_item),
        );
    }
    Ok(array)
}

/// `select.options.item(index)`.
fn element_options_item(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let _ = vm;
    let Some(receiver) = args.first().and_then(JSValue::as_object) else {
        return Ok(JSValue::null());
    };
    let index = args.get(1).and_then(JSValue::as_number).unwrap_or(-1.0);
    if index < 0.0 {
        return Ok(JSValue::null());
    }
    let value = receiver.borrow().get(&(index as usize).to_string());
    Ok(if value.is_undefined() {
        JSValue::null()
    } else {
        value
    })
}

pub(super) fn get_element_selected_index(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::from_number(-1.0));
    };
    let options = select_options(&node);
    if let Some(index) = options
        .iter()
        .position(|option| option.borrow().value.has_attr("selected"))
    {
        return Ok(JSValue::from_number(index as f64));
    }
    let multiple = node.borrow().value.has_attr("multiple");
    if !multiple && !options.is_empty() {
        Ok(JSValue::from_number(0.0))
    } else {
        Ok(JSValue::from_number(-1.0))
    }
}

pub(super) fn set_element_selected_index(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::undefined());
    };
    let index = args.get(1).and_then(JSValue::as_number).unwrap_or(-1.0) as isize;
    set_select_selected_index(vm, &node, index);
    Ok(JSValue::undefined())
}

/// `type` is an enumerated attribute, so the IDL property reports the canonical
/// keyword rather than the raw attribute text: `<input type=HIDDEN>` keeps
/// `getAttribute("type") === "HIDDEN"` but reports `type === "hidden"`. An
/// absent attribute reports the tag's default state instead of `""`.
fn get_element_type(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::from_string(String::new()));
    };
    let node = node.borrow();
    let raw = node.value.get_attr("type").unwrap_or("").trim();
    if !raw.is_empty() {
        return Ok(JSValue::from_string(raw.to_ascii_lowercase()));
    }
    let default = match node.value.tag_name() {
        Some("button") => "submit",
        Some("input") => "text",
        _ => "",
    };
    Ok(JSValue::from_string(default.to_string()))
}

pub(super) fn set_element_type(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    set_reflected_string_property(vm, &args, "type")
}

pub(super) fn set_element_value(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let value = args.get(1).map(JSValue::to_string).unwrap_or_default();
    if let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED))
        && is_select_element(&node)
    {
        set_select_value(vm, &node, &value);
        return Ok(JSValue::undefined());
    }
    set_reflected_string_property(vm, &args, "value")
}

/// `HTMLSelectElement.add(item, before)`: inserts `item` among the select's
/// children, before `before` when one is given, otherwise at the end.
fn select_add(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(select) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::undefined());
    };
    let Some(item_value) = args.get(1).cloned() else {
        return Ok(JSValue::undefined());
    };
    let Some(item) = dom_node(vm, &item_value) else {
        return Ok(JSValue::undefined());
    };
    let before = args
        .get(2)
        .filter(|value| !value.is_null() && !value.is_undefined())
        .and_then(|value| dom_node(vm, &value.clone()));
    if let Some(before) = before.as_ref() {
        TreeNode::insert_before(&select, Rc::clone(&item), before);
    } else {
        TreeNode::append_child(&select, Rc::clone(&item));
    }
    mark_dom_dirty(vm);
    Ok(JSValue::undefined())
}

/// `object.data` reflects the `data` attribute as an absolute URL. An absent or
/// empty attribute reflects as the empty string rather than the document URL.
fn get_element_object_data(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::from_string(String::new()));
    };
    let raw = node
        .borrow()
        .value
        .get_attr("data")
        .unwrap_or("")
        .trim()
        .to_string();
    if raw.is_empty() {
        return Ok(JSValue::from_string(String::new()));
    }
    let base = with_host(vm, |host| host.document_url.clone()).unwrap_or_default();
    let resolved = url::Url::parse(&base)
        .ok()
        .and_then(|base| base.join(&raw).ok())
        .map(|url| url.to_string())
        .unwrap_or(raw);
    Ok(JSValue::from_string(resolved))
}

macro_rules! reflected_string_accessors {
    ($getter:ident, $setter:ident, $name:literal) => {
        fn $getter(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
            reflected_string_property(vm, &args, $name)
        }

        fn $setter(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
            set_reflected_string_property(vm, &args, $name)
        }
    };
}

pub(super) fn get_element_src(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    reflected_url_property(vm, &args, "src")
}

pub(super) fn set_element_src(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    set_reflected_string_property(vm, &args, "src")
}

pub(super) fn get_element_href(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    reflected_url_property(vm, &args, "href")
}

pub(super) fn set_element_href(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    set_reflected_string_property(vm, &args, "href")
}
reflected_string_accessors!(get_element_rel, set_element_rel, "rel");
reflected_string_accessors!(get_meta_content, set_meta_content, "content");
reflected_string_accessors!(get_element_charset, set_element_charset, "charset");
// Form controls expose their `name` attribute as an IDL property
// (`input.name`, used by `form.elements.namedItem` consumers).
reflected_string_accessors!(get_element_name, set_element_name, "name");
reflected_string_accessors!(get_element_action, set_element_action, "action");
reflected_string_accessors!(get_element_method, set_element_method, "method");
reflected_string_accessors!(
    get_element_cross_origin,
    set_element_cross_origin,
    "crossorigin"
);

pub(crate) fn element_layout_size(vm: &VM, value: &JSValue) -> Option<(f64, f64)> {
    let node = dom_node(vm, value)?;
    let node = node.borrow();
    let tag = node.value.tag_name()?;
    let is_slick_list = node.value.get_attr("class").is_some_and(|classes| {
        classes
            .split_whitespace()
            .any(|class| class == "slick-list")
    });
    let viewport = with_host(vm, |host| host.viewport).unwrap_or((800.0, 600.0));
    let default = match tag {
        "canvas" => (300.0, 150.0),
        "html" | "body" => viewport,
        _ if is_slick_list => (800.0, 0.0),
        _ => (0.0, 0.0),
    };
    let attr = |name: &str, fallback: f64| {
        node.value
            .get_attr(name)
            .and_then(|value| value.parse::<f64>().ok())
            .filter(|value| value.is_finite() && *value >= 0.0)
            .unwrap_or(fallback)
    };
    let mut size = (attr("width", default.0), attr("height", default.1));
    if let Some(style) = node.value.get_attr("style") {
        for declaration in style.split(';') {
            let Some((name, value)) = declaration.split_once(':') else {
                continue;
            };
            let Some(value) = value.trim().strip_suffix("px") else {
                continue;
            };
            let Ok(value) = value.trim().parse::<f64>() else {
                continue;
            };
            if !value.is_finite() || value < 0.0 {
                continue;
            }
            match name.trim().to_ascii_lowercase().as_str() {
                "width" => size.0 = value,
                "height" => size.1 = value,
                _ => {}
            }
        }
    }
    Some(size)
}

pub(crate) fn element_layout_metrics(vm: &VM, value: &JSValue) -> Option<JsLayoutMetrics> {
    let node = dom_node(vm, value)?;
    let node_key = Rc::as_ptr(&node) as usize;
    let dom_id = node_dom_id(value);
    with_host(vm, |host| {
        dom_id
            .and_then(|id| host.layout_metrics_by_dom_id.get(&id).copied())
            .or_else(|| host.layout_metrics.get(&node_key).copied())
    })
    .flatten()
}

pub(super) fn measured_or_fallback(
    vm: &VM,
    value: &JSValue,
    measured: impl FnOnce(JsLayoutMetrics) -> f64,
    fallback: impl FnOnce((f64, f64)) -> f64,
) -> f64 {
    if let Some(metrics) = element_layout_metrics(vm, value) {
        return measured(metrics);
    }
    // Force a synchronous style/layout flush when geometry is read before
    // the first committed layout so the browser thread recomputes metrics.
    mark_dom_dirty(vm);
    element_layout_size(vm, value).map(fallback).unwrap_or(0.0)
}

pub(super) fn measurement_receiver(args: &[JSValue]) -> &JSValue {
    args.first().unwrap_or(&UNDEFINED)
}

pub(super) fn get_element_client_width(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    Ok(JSValue::from_number(
        measured_or_fallback(
            vm,
            measurement_receiver(&args),
            |metrics| metrics.client_width,
            |size| size.0,
        )
        .round(),
    ))
}

pub(super) fn get_element_client_height(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    Ok(JSValue::from_number(
        measured_or_fallback(
            vm,
            measurement_receiver(&args),
            |metrics| metrics.client_height,
            |size| size.1,
        )
        .round(),
    ))
}

pub(super) fn get_element_offset_width(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    Ok(JSValue::from_number(
        measured_or_fallback(
            vm,
            measurement_receiver(&args),
            |metrics| metrics.offset_width,
            |size| size.0,
        )
        .round(),
    ))
}

pub(super) fn get_element_offset_height(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    Ok(JSValue::from_number(
        measured_or_fallback(
            vm,
            measurement_receiver(&args),
            |metrics| metrics.offset_height,
            |size| size.1,
        )
        .round(),
    ))
}

pub(super) fn get_element_offset_left(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let receiver = measurement_receiver(&args);
    let metrics = element_layout_metrics(vm, receiver);
    let value = metrics.map(|m| m.offset_left).unwrap_or(0.0);
    if metrics.is_none() {
        mark_dom_dirty(vm);
    }
    Ok(JSValue::from_number(value.round()))
}

pub(super) fn get_element_offset_top(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let receiver = measurement_receiver(&args);
    let metrics = element_layout_metrics(vm, receiver);
    let value = metrics.map(|m| m.offset_top).unwrap_or(0.0);
    if metrics.is_none() {
        mark_dom_dirty(vm);
    }
    Ok(JSValue::from_number(value.round()))
}

/// `Element.prototype.getAnimations()` — returns the CSS animations/transitions
/// running on this element. The engine does not run the CSS animation timeline,
/// so the list is always empty (matching an element with no active animations).
pub(crate) fn element_get_animations(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    if dom_node(vm, args.first().unwrap_or(&UNDEFINED)).is_none() {
        return Err(throw_dom_exception(
            vm,
            "getAnimations called on incompatible receiver",
            "TypeMismatchError",
        ));
    }
    Ok(vm.array_from_values(Vec::new()))
}

/// `Element.prototype.requestFullscreen()` — this engine has no fullscreen
/// presentation state, so the request resolves without firing
/// `fullscreenchange` (the element is treated as already displayed).
pub(crate) fn element_request_fullscreen(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    if dom_node(vm, args.first().unwrap_or(&UNDEFINED)).is_none() {
        return Err(throw_dom_exception(
            vm,
            "requestFullscreen called on incompatible receiver",
            "TypeMismatchError",
        ));
    }
    let receiver = args.first().cloned().unwrap_or(JSValue::undefined());
    with_host_mut(vm, |host| {
        host.fullscreen_element = node_dom_id(&receiver);
    });
    resolved_promise(vm, JSValue::undefined())
}

/// `Element.prototype.scrollIntoView([arg])` — accepts the boolean or options
/// bag form and marks the runtime dirty so a relayout includes the scroll.
pub(crate) fn element_scroll_into_view(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    if dom_node(vm, args.first().unwrap_or(&UNDEFINED)).is_none() {
        return Err(throw_dom_exception(
            vm,
            "scrollIntoView called on incompatible receiver",
            "TypeMismatchError",
        ));
    }
    // The argument is ignored: without a scroll container the element is
    // already in view.
    mark_dom_dirty(vm);
    Ok(JSValue::undefined())
}

/// `Element.prototype.scrollTo(x, y)` / `scrollTo(options)` (also used for
/// `scroll()` and `scrollBy()`). Accepts both call shapes, validates options,
/// and flags a relayout so scroll-driven layout state refreshes.
pub(crate) fn element_scroll_to(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    if dom_node(vm, args.first().unwrap_or(&UNDEFINED)).is_none() {
        return Err(throw_dom_exception(
            vm,
            "scrollTo called on incompatible receiver",
            "TypeMismatchError",
        ));
    }
    if let Some(options) = args.get(1).and_then(JSValue::as_object) {
        for name in ["left", "top"] {
            let value = options.borrow().get(name);
            if !value.is_undefined() && value.to_number().is_nan() {
                return Err(JSError::TypeError(
                    "Failed to construct 'ScrollToOptions': The provided double value is non-finite"
                        .to_string(),
                ));
            }
        }
    }
    mark_dom_dirty(vm);
    Ok(JSValue::undefined())
}

pub(crate) fn make_dom_rect(left: f64, top: f64, width: f64, height: f64) -> JSValue {
    let mut rect = JSObject::new();
    for (name, value) in [
        ("x", left),
        ("y", top),
        ("left", left),
        ("top", top),
        ("width", width),
        ("height", height),
        ("right", left + width),
        ("bottom", top + height),
    ] {
        rect.define_property(
            name.to_string(),
            Property::read_only(JSValue::from_number(value)),
        );
    }
    JSValue::from_object(Rc::new(RefCell::new(rect)))
}

pub(super) fn get_bounding_client_rect(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let receiver = measurement_receiver(&args);
    if dom_node(vm, receiver).is_none() {
        return Err(JSError::TypeError(
            "getBoundingClientRect called on incompatible receiver".to_string(),
        ));
    }
    let (left, top, width, height) = element_layout_metrics(vm, receiver).map_or_else(
        || {
            mark_dom_dirty(vm);
            let (width, height) = element_layout_size(vm, receiver).unwrap_or_default();
            (0.0, 0.0, width, height)
        },
        |metrics| {
            (
                metrics.rect_left,
                metrics.rect_top,
                metrics.rect_width,
                metrics.rect_height,
            )
        },
    );
    Ok(make_dom_rect(left, top, width, height))
}

const CANVAS_NODE_ID: &str = "__orinium_canvas_node_id";
const CANVAS_COMMANDS: &str = "__orinium_canvas_commands";
const CANVAS_CONTEXT_KIND: &str = "__orinium_canvas_context_kind";

pub(super) fn toggle_attribute(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let element = args.first().unwrap_or(&UNDEFINED);
    let node = dom_node(vm, element).ok_or_else(|| JSError::TypeError("Invalid element".into()))?;
    let name = args
        .get(1)
        .ok_or_else(|| JSError::TypeError("toggleAttribute requires a name".into()))?
        .to_string();
    if name.is_empty() || name.contains(['\0', ' ', '\t', '\r', '\n', '\x0c', '/', '=', '>']) {
        return Err(throw_dom_exception(
            vm,
            "Invalid attribute name",
            "InvalidCharacterError",
        ));
    }
    let name = qualified_attribute_name(vm, element, &name)?;
    let present = node.borrow().value.has_attr(&name);
    let desired = args
        .get(2)
        .filter(|v| !v.is_undefined())
        .map(JSValue::to_boolean)
        .unwrap_or(!present);
    // A forced no-op preserves both the existing value and attribute order,
    // and must not trigger custom element reactions.
    if desired != present {
        let args = vec![element.clone(), JSValue::from_string(name.into_owned())];
        if desired {
            set_attribute(vm, args)?;
        } else {
            remove_attribute(vm, args)?;
        }
    }
    Ok(JSValue::from_bool(desired))
}

pub(super) fn get_attribute(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::null());
    };
    let Some(name) = args.get(1).and_then(JSValue::as_string) else {
        return Ok(JSValue::undefined());
    };
    let name = qualified_attribute_name(vm, &args[0], name)?;
    match node.borrow().value.get_attr(&name) {
        Some(value) => Ok(JSValue::from_string(value.to_string())),
        None => Ok(JSValue::null()),
    }
}

pub(super) fn has_attribute(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::from_bool(false));
    };
    let Some(name) = args.get(1).and_then(JSValue::as_string) else {
        return Ok(JSValue::from_bool(false));
    };
    let name = qualified_attribute_name(vm, &args[0], name)?;
    Ok(JSValue::from_bool(node.borrow().value.has_attr(&name)))
}

pub(super) fn set_attribute(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(name) = args.get(1).and_then(JSValue::as_string) else {
        return Ok(JSValue::undefined());
    };
    let name = qualified_attribute_name(vm, &args[0], name)?;
    set_named_attribute(vm, &args, &name)
}

pub(super) fn set_named_attribute(vm: &mut VM, args: &[JSValue], name: &str) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::undefined());
    };
    let value = args
        .get(2)
        .map(|v| v.to_console_string())
        .unwrap_or_default();
    let old_value = node.borrow().value.get_attr(name).map(str::to_string);
    node.borrow_mut().value.set_attr(name, value.clone());
    if let Some(dom_id) = node_dom_id(args.first().unwrap_or(&UNDEFINED)) {
        fire_attribute_changed_callback(vm, dom_id, name, old_value.as_deref(), Some(&value));
    }
    if name.eq_ignore_ascii_case("src")
        && let Some(element) = args.first()
    {
        queue_dynamic_image(vm, element);
        queue_iframe_source_if_needed(vm, element);
    }
    mark_dom_dirty(vm);
    Ok(JSValue::undefined())
}

pub(super) fn set_attribute_ns(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let forwarded = vec![
        args.first().cloned().unwrap_or(JSValue::undefined()),
        args.get(2).cloned().unwrap_or(JSValue::undefined()),
        args.get(3).cloned().unwrap_or(JSValue::undefined()),
    ];
    let Some(name) = forwarded[1].as_string() else {
        return Ok(JSValue::undefined());
    };
    set_named_attribute(vm, &forwarded, name)
}

pub(super) fn remove_attribute(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::undefined());
    };
    let Some(name) = args.get(1).and_then(JSValue::as_string) else {
        return Ok(JSValue::undefined());
    };
    let name = qualified_attribute_name(vm, &args[0], name)?;
    let old_value = node.borrow_mut().value.remove_attr(&name);
    if let Some(old_value) = old_value {
        super::attributes::detach(&args[0], &name, &old_value);
        if let Some(dom_id) = node_dom_id(args.first().unwrap_or(&UNDEFINED)) {
            fire_attribute_changed_callback(vm, dom_id, &name, Some(&old_value), None);
        }
        mark_dom_dirty(vm);
    }
    Ok(JSValue::undefined())
}

macro_rules! reflected_boolean_accessors {
    ($getter:ident, $setter:ident, $name:literal) => {
        fn $getter(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
            reflected_boolean_property(vm, &args, $name)
        }

        fn $setter(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
            set_reflected_boolean_property(vm, &args, $name)
        }
    };
}

reflected_boolean_accessors!(get_element_selected, set_element_selected, "selected");
reflected_boolean_accessors!(get_element_hidden, set_element_hidden, "hidden");

reflected_boolean_accessors!(get_element_disabled, set_element_disabled, "disabled");
reflected_boolean_accessors!(get_element_multiple, set_element_multiple, "multiple");
reflected_boolean_accessors!(get_element_async, set_element_async, "async");
reflected_boolean_accessors!(get_element_defer, set_element_defer, "defer");

pub(super) fn qualified_attribute_name<'a>(
    vm: &VM,
    element: &JSValue,
    name: &'a str,
) -> JSResult<std::borrow::Cow<'a, str>> {
    if name.bytes().any(|b| b.is_ascii_uppercase())
        && namespace_uri(vm, element)?.as_string() == Some(HTML_NAMESPACE)
    {
        Ok(name.to_ascii_lowercase().into())
    } else {
        Ok(name.into())
    }
}
