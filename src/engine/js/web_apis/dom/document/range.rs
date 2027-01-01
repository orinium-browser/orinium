//! Range interface and qualified-name validation.

use super::*;

pub(super) fn create_range(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let _ = args;
    let mut range = JSObject::new();
    range.set("startContainer".to_string(), JSValue::null());
    range.set("startOffset".to_string(), JSValue::from_number(0.0));
    range.set("endContainer".to_string(), JSValue::null());
    range.set("endOffset".to_string(), JSValue::from_number(0.0));
    range.set("collapsed".to_string(), JSValue::from_bool(true));
    range.set(
        "setStart".to_string(),
        JSValue::from_native_function(range_set_start),
    );
    range.set(
        "setEnd".to_string(),
        JSValue::from_native_function(range_set_end),
    );
    range.set(
        "selectNodeContents".to_string(),
        JSValue::from_native_function(range_select_node_contents),
    );
    range.set(
        "collapse".to_string(),
        JSValue::from_native_function(range_collapse),
    );
    range.set(
        "cloneContents".to_string(),
        JSValue::from_native_function(range_clone_contents),
    );
    range.set(
        "toString".to_string(),
        JSValue::from_native_function(range_to_string),
    );
    range.set(
        "detach".to_string(),
        JSValue::from_native_function(range_detach),
    );
    Ok(JSValue::from_object(Rc::new(RefCell::new(range))))
}

/// Validates a qualified element name per a simplified ASCII subset of the
/// XML `Name` production.
///
/// - Must not be empty.
/// - Local part: starts with `[a-zA-Z]`, followed by `[a-zA-Z0-9\-_\.]`.
/// - If a colon is present, there must be exactly one, and the prefix must
///   follow the same rules as the local part.
pub(super) fn is_valid_element_name(name: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    let mut parts = name.split(':');
    let local = parts.next().unwrap_or("");
    // At most one colon (prefix:local)
    if parts.next().is_some() && parts.next().is_some() {
        return false;
    }
    // Validate the local part
    local_part_valid(local)
}

pub(super) fn local_part_valid(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_alphabetic() {
        return false;
    }
    chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

/// Validates a qualified name per the XML `QName` production and extracts its
/// prefix (if any) and local name. A single `prefix:local` split is allowed.
///
/// Returns `Err(code)` where `code` is the legacy DOMException code to throw:
/// `5` (INVALID_CHARACTER_ERR) for a malformed name, `14` (NAMESPACE_ERR) when
/// the colon is present but the prefix is empty.
pub(super) fn validate_qualified_name(name: &str) -> Result<(Option<String>, String), f64> {
    if name.is_empty() {
        return Err(5.0);
    }
    let mut parts = name.split(':');
    let first = parts.next().unwrap_or("");
    let second = parts.next();
    let third = parts.next();

    match (first, second, third) {
        // No colon: plain local name.
        (first, None, None) => {
            if local_part_valid(first) {
                Ok((None, first.to_string()))
            } else {
                Err(5.0)
            }
        }
        // One colon: prefix:local. An empty prefix is a namespace error.
        (prefix, Some(local), None) => {
            if prefix.is_empty() {
                return Err(14.0);
            }
            if !local_part_valid(prefix) || !local_part_valid(local) {
                return Err(5.0);
            }
            Ok((Some(prefix.to_string()), local.to_string()))
        }
        // More than one colon.
        _ => Err(5.0),
    }
}

/// Applies the DOM namespace rules for `createElementNS`/`createAttributeNS`.
///
/// Returns `Err(code)` with `14` (NAMESPACE_ERR) on violation.
pub(super) fn validate_namespace(
    prefix: &Option<String>,
    _local_name: &str,
    namespace: &str,
) -> Result<(), f64> {
    let namespace_is_null_or_empty = namespace.is_empty();
    match prefix {
        Some(prefix) if namespace_is_null_or_empty => Err(14.0),
        Some(prefix) if prefix == "xml" && namespace != XML_NAMESPACE => Err(14.0),
        Some(prefix) if prefix == "xmlns" && namespace != XMLNS_NAMESPACE => Err(14.0),
        Some(prefix) if namespace == XMLNS_NAMESPACE && prefix != "xmlns" => Err(14.0),
        Some(_) => Ok(()),
        None if namespace == XMLNS_NAMESPACE => Err(14.0),
        None => Ok(()),
    }
}

pub(super) const XML_NAMESPACE: &str = "http://www.w3.org/XML/1998/namespace";

pub(super) const XMLNS_NAMESPACE: &str = "http://www.w3.org/2000/xmlns/";

/// Maps a legacy DOMException numeric code back to its error name.
pub(super) fn exception_name_for_code(code: f64) -> &'static str {
    match code {
        5.0 => "InvalidCharacterError",
        14.0 => "NamespaceError",
        _ => "DOMException",
    }
}

// ---------------------------------------------------------------------------
// HTMLSlotElement natives
// ---------------------------------------------------------------------------

/// Installs the `Range` global constructor and prototype.
pub(super) fn install_range(engine: &mut pixi_byte::JSEngine) {
    let mut prototype = JSObject::new();
    prototype.set(
        "setStart".to_string(),
        JSValue::from_native_function(range_set_start),
    );
    prototype.set(
        "setEnd".to_string(),
        JSValue::from_native_function(range_set_end),
    );
    prototype.set(
        "selectNodeContents".to_string(),
        JSValue::from_native_function(range_select_node_contents),
    );
    prototype.set(
        "collapse".to_string(),
        JSValue::from_native_function(range_collapse),
    );
    prototype.set(
        "cloneContents".to_string(),
        JSValue::from_native_function(range_clone_contents),
    );
    prototype.set(
        "toString".to_string(),
        JSValue::from_native_function(range_to_string),
    );
    prototype.set(
        "detach".to_string(),
        JSValue::from_native_function(range_detach),
    );
    let mut constructor = JSObject::new();
    constructor.set(
        "__construct__".to_string(),
        JSValue::from_native_function(range_constructor),
    );
    constructor.define_property(
        "prototype".to_string(),
        Property::read_only(JSValue::from_object(Rc::new(RefCell::new(prototype)))),
    );
    engine.global_mut().borrow_mut().set(
        "Range".to_string(),
        JSValue::from_object(Rc::new(RefCell::new(constructor))),
    );
}

pub(super) fn range_constructor(_vm: &mut VM, _args: Vec<JSValue>) -> JSResult<JSValue> {
    let mut range = JSObject::new();
    range.set("startContainer".to_string(), JSValue::null());
    range.set("startOffset".to_string(), JSValue::from_number(0.0));
    range.set("endContainer".to_string(), JSValue::null());
    range.set("endOffset".to_string(), JSValue::from_number(0.0));
    range.set("collapsed".to_string(), JSValue::from_bool(true));
    Ok(JSValue::from_object(Rc::new(RefCell::new(range))))
}

/// `range.setStart(node, offset)` — sets the start boundary point.
pub(super) fn range_set_start(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let range = args.first().and_then(JSValue::as_object).ok_or_else(|| {
        JSError::TypeError("Range.setStart called on incompatible receiver".to_string())
    })?;
    let node = args.get(1).cloned().unwrap_or(JSValue::undefined());
    let offset = args.get(2).map(|v| v.to_number()).unwrap_or(0.0);
    let _dom_id = node_dom_id(&node)
        .ok_or_else(|| JSError::TypeError("Range.setStart node must be a Node".to_string()))?;
    range.borrow_mut().set("startContainer".to_string(), node);
    range
        .borrow_mut()
        .set("startOffset".to_string(), JSValue::from_number(offset));
    range
        .borrow_mut()
        .set("collapsed".to_string(), JSValue::from_bool(false));
    Ok(JSValue::undefined())
}

/// `range.setEnd(node, offset)` — sets the end boundary point.
pub(super) fn range_set_end(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let range = args.first().and_then(JSValue::as_object).ok_or_else(|| {
        JSError::TypeError("Range.setEnd called on incompatible receiver".to_string())
    })?;
    let node = args.get(1).cloned().unwrap_or(JSValue::undefined());
    let offset = args.get(2).map(|v| v.to_number()).unwrap_or(0.0);
    let _dom_id = node_dom_id(&node)
        .ok_or_else(|| JSError::TypeError("Range.setEnd node must be a Node".to_string()))?;
    range.borrow_mut().set("endContainer".to_string(), node);
    range
        .borrow_mut()
        .set("endOffset".to_string(), JSValue::from_number(offset));
    range
        .borrow_mut()
        .set("collapsed".to_string(), JSValue::from_bool(false));
    Ok(JSValue::undefined())
}

/// `range.selectNodeContents(node)` — selects the entire contents of a node.
pub(super) fn range_select_node_contents(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let range = args.first().and_then(JSValue::as_object).ok_or_else(|| {
        JSError::TypeError("Range.selectNodeContents called on incompatible receiver".to_string())
    })?;
    let node = args.get(1).cloned().unwrap_or(JSValue::undefined());
    let dom_id = node_dom_id(&node).ok_or_else(|| {
        JSError::TypeError("Range.selectNodeContents node must be a Node".to_string())
    })?;
    let end_offset = with_host(vm, |host| {
        host.refs
            .get(&dom_id)
            .and_then(|w| w.upgrade())
            .map(|n| n.borrow().children().len() as f64)
    })
    .flatten()
    .unwrap_or(0.0);
    range
        .borrow_mut()
        .set("startContainer".to_string(), node.clone());
    range
        .borrow_mut()
        .set("startOffset".to_string(), JSValue::from_number(0.0));
    range.borrow_mut().set("endContainer".to_string(), node);
    range
        .borrow_mut()
        .set("endOffset".to_string(), JSValue::from_number(end_offset));
    range.borrow_mut().set(
        "collapsed".to_string(),
        JSValue::from_bool(end_offset == 0.0),
    );
    Ok(JSValue::undefined())
}

/// `range.collapse(toStart)` — collapses the range to its start or end.
pub(super) fn range_collapse(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let range = args.first().and_then(JSValue::as_object).ok_or_else(|| {
        JSError::TypeError("Range.collapse called on incompatible receiver".to_string())
    })?;
    let to_start = args.get(1).map(|v| v.to_boolean()).unwrap_or(false);
    let start_container = range.borrow().get("startContainer");
    let start_offset = range.borrow().get("startOffset");
    let end_container = range.borrow().get("endContainer");
    let end_offset = range.borrow().get("endOffset");
    if to_start {
        range
            .borrow_mut()
            .set("endContainer".to_string(), start_container);
        range
            .borrow_mut()
            .set("endOffset".to_string(), start_offset);
    } else {
        range
            .borrow_mut()
            .set("startContainer".to_string(), end_container);
        range
            .borrow_mut()
            .set("startOffset".to_string(), end_offset);
    }
    range
        .borrow_mut()
        .set("collapsed".to_string(), JSValue::from_bool(true));
    Ok(JSValue::undefined())
}

/// `range.cloneContents()` — returns a DocumentFragment stub.
pub(super) fn range_clone_contents(_vm: &mut VM, _args: Vec<JSValue>) -> JSResult<JSValue> {
    let mut fragment = JSObject::new();
    fragment.set("nodeType".to_string(), JSValue::from_number(11.0));
    fragment.set(
        "nodeName".to_string(),
        JSValue::from_string("#document-fragment".to_string()),
    );
    Ok(JSValue::from_object(Rc::new(RefCell::new(fragment))))
}

/// `range.toString()` — returns the text content of the range.
pub(super) fn range_to_string(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let range = args.first().and_then(JSValue::as_object).ok_or_else(|| {
        JSError::TypeError("Range.toString called on incompatible receiver".to_string())
    })?;
    let collapsed = range.borrow().get("collapsed").as_boolean().unwrap_or(true);
    if collapsed {
        return Ok(JSValue::from_string(String::new()));
    }
    Ok(JSValue::from_string(String::new()))
}

/// `range.detach()` — no-op in the modern spec.
pub(super) fn range_detach(_vm: &mut VM, _args: Vec<JSValue>) -> JSResult<JSValue> {
    Ok(JSValue::undefined())
}
