//! HTMLSlotElement constructors and name accessors.

use super::*;

/// `new HTMLSlotElement()` is forbidden: the platform exposes `<slot>`
/// elements only through the parser / `createElement`.
pub(super) fn slot_construct_error(_vm: &mut VM, _args: Vec<JSValue>) -> JSResult<JSValue> {
    Err(JSError::TypeError(
        "Illegal constructor: HTMLSlotElement cannot be constructed directly".to_string(),
    ))
}

/// `instanceof HTMLSlotElement` hook: true for exposed `<slot>` wrappers.
pub(super) fn slot_has_instance(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let matches = args
        .get(1)
        .and_then(JSValue::as_object)
        .map(|object| {
            // Fast path: walk the prototype chain looking for the slot interface prototype.
            let constructor = vm.global_object.borrow().get("HTMLSlotElement");
            let proto = constructor
                .as_object()
                .and_then(|c| c.borrow().get("prototype").as_object());
            if let Some(proto) = proto {
                let mut current = Some(Rc::clone(&object));
                while let Some(obj) = current {
                    if Rc::ptr_eq(&obj, &proto) {
                        return true;
                    }
                    current = obj.borrow().get_prototype();
                }
            }
            // Fallback: check whether the wrapped DOM node is a `<slot>` element.
            // This covers cases where the prototype chain was not wired through
            // `slot_prototype` (e.g. objects exposed before `install_document`).
            if let Some(node) =
                crate::engine::js::common::dom_node(vm, &JSValue::from_object(object))
                && let crate::engine::html::HtmlNodeType::Element { tag_name, .. } =
                    &node.borrow().value
            {
                return tag_name.eq_ignore_ascii_case("slot");
            }
            false
        })
        .unwrap_or(false);
    Ok(JSValue::from_bool(matches))
}

/// `slot.name` getter: reflects the `name` content attribute.
pub(super) fn get_slot_name(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let this = args.first().cloned().unwrap_or(JSValue::undefined());
    let Some(dom_id) = crate::engine::js::common::node_dom_id(&this) else {
        return Ok(JSValue::undefined());
    };
    let name = with_host(vm, |host| {
        host.refs
            .get(&dom_id)
            .and_then(|w| w.upgrade())
            .and_then(|node| {
                let b = node.borrow();
                match &b.value {
                    crate::engine::html::HtmlNodeType::Element { attributes, .. } => attributes
                        .iter()
                        .find(|a| a.name == "name")
                        .map(|a| a.value.clone()),
                    _ => None,
                }
            })
    })
    .flatten();
    Ok(JSValue::from_string(name.unwrap_or_default()))
}

/// `slot.name` setter: sets the `name` content attribute.
pub(super) fn set_slot_name(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let this = args.first().cloned().unwrap_or(JSValue::undefined());
    let value = args.get(1).cloned().unwrap_or(JSValue::undefined());
    let value_str = value.as_string().unwrap_or_default();
    let Some(dom_id) = crate::engine::js::common::node_dom_id(&this) else {
        return Ok(JSValue::undefined());
    };
    with_host_mut(vm, |host| {
        if let Some(node) = host.refs.get(&dom_id).and_then(|w| w.upgrade()) {
            let mut b = node.borrow_mut();
            if let crate::engine::html::HtmlNodeType::Element { attributes, .. } = &mut b.value {
                attributes.retain(|a| a.name != "name");
                attributes.push(crate::engine::html::parser::OwnedAttribute {
                    name: "name".to_string(),
                    value: value_str.to_string(),
                });
            }
        }
    });
    Ok(JSValue::undefined())
}

// --- Range ---
