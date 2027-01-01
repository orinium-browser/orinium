//! ShadowRoot interface and node exposure helpers.

use super::*;

pub(crate) fn expose_detached_node(vm: &mut VM, node: NodeRef<HtmlNodeType>) -> Option<JSValue> {
    let value = expose_node(vm, Rc::clone(&node))?;
    let dom_id = node_dom_id(&value)?;
    with_host_mut(vm, |host| {
        host.detached_nodes.insert(dom_id, node);
    })?;
    Some(value)
}

// Expose a DOM node as a JavaScript object.
pub(crate) fn expose_node(vm: &VM, node: NodeRef<HtmlNodeType>) -> Option<JSValue> {
    let node_kind = {
        let borrowed = node.borrow();
        match &borrowed.value {
            HtmlNodeType::Element { tag_name, .. } => NodeKind::Element {
                tag_name: tag_name.clone(),
                id: borrowed.value.get_attr("id").unwrap_or("").to_string(),
            },
            HtmlNodeType::Text(_) => NodeKind::Text,
            HtmlNodeType::Comment(_) => NodeKind::Comment,
            HtmlNodeType::ProcessingInstruction { .. } => NodeKind::ProcessingInstruction,
            HtmlNodeType::DocumentFragment => NodeKind::Fragment,
            HtmlNodeType::Doctype {
                name,
                public_id: _,
                system_id: _,
            } => NodeKind::Doctype { name: name.clone() },
            HtmlNodeType::Document => NodeKind::Document,
            _ => return None,
        }
    };

    expose_node_inner(vm, node, node_kind)
}

pub(super) enum NodeKind {
    Element { tag_name: String, id: String },
    Text,
    Comment,
    ProcessingInstruction,
    Fragment,
    Doctype { name: Option<String> },
    Document,
}

pub(super) fn expose_node_inner(
    vm: &VM,
    node: NodeRef<HtmlNodeType>,
    kind: NodeKind,
) -> Option<JSValue> {
    let dom_id = with_host_mut(vm, |host| {
        if let Some(dom_id) = host.dom_id_for_node(&node) {
            return dom_id;
        }
        host.next_id += 1;
        let dom_id = host.next_id;
        host.register_ref(dom_id, &node);
        dom_id
    })?;

    let obj = with_host_mut(vm, |host| {
        if let Some(existing) = host.objects.get(&dom_id) {
            return Rc::clone(existing);
        }

        let is_element = matches!(kind, NodeKind::Element { .. });

        let obj = match &kind {
            NodeKind::Element { tag_name, id } => {
                // `<slot>` elements use the HTMLSlotElement prototype so that
                // `slot instanceof HTMLSlotElement` holds and the `name`
                // accessor property is available.
                let (proto, ctor) = if tag_name.eq_ignore_ascii_case("slot") {
                    let proto = host
                        .slot_prototype
                        .clone()
                        .unwrap_or_else(|| Rc::clone(&host.element_prototype));
                    let ctor = vm
                        .global_object
                        .borrow()
                        .get("HTMLSlotElement")
                        .as_object()
                        .map(|o| Rc::clone(&o))
                        .unwrap_or_else(|| Rc::clone(&host.element_constructor));
                    (proto, ctor)
                } else {
                    (
                        Rc::clone(&host.element_prototype),
                        Rc::clone(&host.element_constructor),
                    )
                };
                make_element(tag_name.clone(), id.clone(), dom_id, proto, ctor)
            }
            NodeKind::Text => make_text_node(dom_id),
            NodeKind::Comment => make_comment_node(dom_id),
            NodeKind::ProcessingInstruction => make_processing_instruction_node(dom_id),
            NodeKind::Fragment => make_document_fragment(dom_id),
            NodeKind::Doctype { name } => make_doctype_node(dom_id, name.clone()),
            // The main document keeps its long-lived object; a document made by
            // `DOMImplementation.createDocument` gets its own interface, which
            // is what makes the two trees independent.
            NodeKind::Document => match host.document.as_ref().cloned() {
                Some(document) if host.main_document_dom_id == Some(dom_id) => document,
                _ => make_secondary_document_object(dom_id),
            },
        };

        // Custom elements inherit the class prototype so their methods are
        // reachable from `this` inside lifecycle callbacks and event handlers.
        if let NodeKind::Element { tag_name, .. } = &kind
            && let Some(definition) = host.custom_elements.get(tag_name)
            && let Some(class_proto) = link_custom_element_prototype(&obj, definition)
        {
            obj.borrow_mut().set_prototype(Some(class_proto));
        }

        // Non-element nodes are created without a prototype; wire them to
        // their interface prototype so they inherit node methods (getRootNode,
        // contains, dispatchEvent, …). Fragments chain the dedicated
        // DocumentFragment prototype; other nodes chain Node.prototype.
        if !is_element {
            let proto = match &kind {
                NodeKind::Fragment => host.fragment_prototype.clone(),
                NodeKind::Text => host
                    .text_prototype
                    .clone()
                    .or_else(|| host.node_prototype.clone()),
                NodeKind::Comment => host
                    .comment_prototype
                    .clone()
                    .or_else(|| host.node_prototype.clone()),
                _ => host.node_prototype.clone(),
            };
            if let Some(proto) = proto {
                obj.borrow_mut().set_prototype(Some(proto));
            }
        }

        host.objects.insert(dom_id, Rc::clone(&obj));
        obj
    })?;

    Some(JSValue::from_object(obj))
}

pub(crate) fn expose_node_list(vm: &mut VM, nodes: Vec<NodeRef<HtmlNodeType>>) -> JSValue {
    let values = nodes
        .into_iter()
        .filter_map(|node| expose_node(vm, node))
        .collect();
    vm.array_from_values(values)
}

// ---------------------------------------------------------------------------
// ShadowRoot exposure
// ---------------------------------------------------------------------------

/// Creates or retrieves the JS object wrapping a shadow root DOM node.
pub(crate) fn expose_shadow_root(
    vm: &VM,
    node: &NodeRef<HtmlNodeType>,
    dom_id: u64,
) -> Option<Rc<RefCell<JSObject>>> {
    let mode_str = match &node.borrow().value {
        HtmlNodeType::ShadowRoot { mode, .. } => match mode {
            crate::engine::html::ShadowRootMode::Open => "open",
            crate::engine::html::ShadowRootMode::Closed => "closed",
        },
        _ => return None,
    };

    with_host_mut(vm, |host| {
        if let Some(existing) = host.objects.get(&dom_id) {
            return Rc::clone(existing);
        }
        let mut obj = JSObject::new();
        // __orinium_dom_id for DOM tree lookups
        obj.define_property(
            "__orinium_dom_id".to_string(),
            Property {
                value: JSValue::from_number(dom_id as f64),
                enumerable: false,
                configurable: false,
                writable: false,
                getter: None,
                setter: None,
            },
        );
        // nodeType = 11 (DOCUMENT_FRAGMENT_NODE)
        obj.define_property(
            "nodeType".to_string(),
            Property::read_only(JSValue::from_number(11.0)),
        );
        obj.define_property(
            "nodeName".to_string(),
            Property::read_only(JSValue::from_string("#document-fragment".to_string())),
        );
        obj.define_property(
            "mode".to_string(),
            Property::read_only(JSValue::from_string(mode_str.to_string())),
        );
        // `host` is the element the shadow root is attached to, i.e. its
        // parent in the DOM tree. It is exposed for closed roots too.
        obj.define_property(
            "host".to_string(),
            read_only_accessor_property(super::super::element::get_parent_element),
        );
        obj.define_property(
            "textContent".to_string(),
            accessor_property(get_shadow_text_content, set_shadow_text_content),
        );
        obj.define_property(
            "innerHTML".to_string(),
            accessor_property(
                super::super::element::get_inner_html,
                super::super::element::set_inner_html,
            ),
        );
        // querySelector / querySelectorAll / getElementById
        obj.define_property(
            "querySelector".to_string(),
            Property::read_only(JSValue::from_native_function(shadow_query_selector)),
        );
        obj.define_property(
            "querySelectorAll".to_string(),
            Property::read_only(JSValue::from_native_function(shadow_query_selector_all)),
        );
        obj.define_property(
            "getElementById".to_string(),
            Property::read_only(JSValue::from_native_function(shadow_get_element_by_id)),
        );
        // DOM mutation methods (delegate to element functions).
        obj.set(
            "appendChild".to_string(),
            JSValue::from_native_function(super::super::element::append_child),
        );
        obj.set(
            "removeChild".to_string(),
            JSValue::from_native_function(super::super::element::remove_child),
        );
        obj.set(
            "insertBefore".to_string(),
            JSValue::from_native_function(super::super::element::insert_before),
        );
        obj.set(
            "replaceChild".to_string(),
            JSValue::from_native_function(super::super::element::replace_child),
        );
        obj.set(
            "cloneNode".to_string(),
            JSValue::from_native_function(super::super::element::clone_node),
        );
        obj.define_property(
            "children".to_string(),
            read_only_accessor_property(super::super::element::get_element_children),
        );
        // `ParentNode` mixin: `append`, `prepend`, `replaceChildren`. Shadow
        // roots inherit `DocumentFragment` and share these methods.
        super::super::parent_node::install_parent_node_methods(&mut obj);
        let host_obj = Rc::new(RefCell::new(obj));
        // Shadow roots chain the `ShadowRoot` interface prototype (falling
        // back to Node.prototype) so `instanceof ShadowRoot` holds.
        let proto = host
            .shadow_root_prototype
            .clone()
            .or_else(|| host.node_prototype.clone());
        if let Some(proto) = proto {
            host_obj.borrow_mut().set_prototype(Some(proto));
        }
        host.objects.insert(dom_id, Rc::clone(&host_obj));
        host_obj
    })
}

// ShadowRoot native functions

pub(super) fn get_shadow_text_content(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let this = args.first().cloned().unwrap_or(JSValue::undefined());
    let dom_id = node_dom_id(&this)
        .ok_or_else(|| JSError::TypeError("textContent: not a node".to_string()))?;
    let node = with_host(vm, |host| host.refs.get(&dom_id).cloned())
        .flatten()
        .and_then(|w| w.upgrade())
        .ok_or_else(|| JSError::TypeError("textContent: node not found".to_string()))?;
    Ok(JSValue::from_string(DomTree::inner_text(&node)))
}

pub(super) fn set_shadow_text_content(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let this = args.first().cloned().unwrap_or(JSValue::undefined());
    let new_text = args.get(1).and_then(JSValue::as_string).unwrap_or("");
    let dom_id = node_dom_id(&this)
        .ok_or_else(|| JSError::TypeError("textContent: not a node".to_string()))?;
    let node = with_host(vm, |host| host.refs.get(&dom_id).cloned())
        .flatten()
        .and_then(|w| w.upgrade())
        .ok_or_else(|| JSError::TypeError("textContent: node not found".to_string()))?;
    DomTree::set_text_content(&node, new_text);
    Ok(JSValue::undefined())
}

pub(super) fn shadow_query_selector(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let this = args.first().cloned().unwrap_or(JSValue::undefined());
    let dom_id = node_dom_id(&this)
        .ok_or_else(|| JSError::TypeError("querySelector: not a node".to_string()))?;
    let selector = args.get(1).and_then(JSValue::as_string).unwrap_or("");
    let node = with_host(vm, |host| host.refs.get(&dom_id).cloned())
        .flatten()
        .and_then(|w| w.upgrade())
        .ok_or_else(|| JSError::TypeError("querySelector: node not found".to_string()))?;
    let result = DomTree::query_selector_all_within(&node, selector)
        .into_iter()
        .next();
    match result {
        Some(found) => {
            Ok(super::super::document::expose_node(vm, found).unwrap_or(JSValue::null()))
        }
        None => Ok(JSValue::null()),
    }
}

pub(super) fn shadow_query_selector_all(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let this = args.first().cloned().unwrap_or(JSValue::undefined());
    let dom_id = node_dom_id(&this)
        .ok_or_else(|| JSError::TypeError("querySelectorAll: not a node".to_string()))?;
    let selector = args.get(1).and_then(JSValue::as_string).unwrap_or("");
    let node = with_host(vm, |host| host.refs.get(&dom_id).cloned())
        .flatten()
        .and_then(|w| w.upgrade())
        .ok_or_else(|| JSError::TypeError("querySelectorAll: node not found".to_string()))?;
    let results = DomTree::query_selector_all_within(&node, selector);
    Ok(super::super::document::expose_node_list(vm, results))
}

pub(super) fn shadow_get_element_by_id(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let this = args.first().cloned().unwrap_or(JSValue::undefined());
    let dom_id = node_dom_id(&this)
        .ok_or_else(|| JSError::TypeError("getElementById: not a node".to_string()))?;
    let id = args.get(1).and_then(JSValue::as_string).unwrap_or("");
    let node = with_host(vm, |host| host.refs.get(&dom_id).cloned())
        .flatten()
        .and_then(|w| w.upgrade())
        .ok_or_else(|| JSError::TypeError("getElementById: node not found".to_string()))?;
    let found = find_element_by_id_within(&node, id);
    match found {
        Some(found_node) => {
            Ok(super::super::document::expose_node(vm, found_node).unwrap_or(JSValue::null()))
        }
        None => Ok(JSValue::null()),
    }
}

pub(super) fn find_element_by_id_within(
    root: &NodeRef<HtmlNodeType>,
    id: &str,
) -> Option<NodeRef<HtmlNodeType>> {
    let mut stack = vec![Rc::clone(root)];
    while let Some(current) = stack.pop() {
        if let HtmlNodeType::Element { attributes, .. } = &current.borrow().value
            && attributes
                .iter()
                .any(|attr| attr.name == "id" && attr.value == id)
        {
            return Some(Rc::clone(&current));
        }
        for child in current.borrow().children().iter().rev() {
            if !matches!(child.borrow().value, HtmlNodeType::ShadowRoot { .. }) {
                stack.push(Rc::clone(child));
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// document.write / document.writeln
// ---------------------------------------------------------------------------
