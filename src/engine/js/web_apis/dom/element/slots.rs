//! Slot assignment and HTMLDetailsElement APIs.

use super::*;

/// `element.assignedSlot`: returns the `<slot>` element this node is assigned
/// to, or null if not assigned to any slot.
pub(super) fn element_assigned_slot(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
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
pub(super) fn collect_slots(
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
pub(super) fn get_element_slot(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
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
pub(super) fn set_element_slot(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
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
pub(super) fn get_element_open(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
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
pub(super) fn set_element_open(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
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
pub(super) fn find_node_assigned_slot(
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
pub(super) fn find_assigned_slot_internal(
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
pub(super) fn find_assigned_nodes_for_slot(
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
pub(super) fn dispatch_slotchange(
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
