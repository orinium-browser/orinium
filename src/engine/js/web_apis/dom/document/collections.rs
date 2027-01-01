//! Document element collections, queries, scripts, fonts, and forms.

use super::*;

pub(super) fn get_element_by_id(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(id) = args.get(1).and_then(JSValue::as_string) else {
        return Ok(JSValue::null());
    };

    let tree = document_tree(vm, args.first().unwrap_or(&JSValue::undefined()));
    let Some(node) = tree.get_element_by_id(id) else {
        return Ok(JSValue::null());
    };
    Ok(expose_node(vm, node).unwrap_or(JSValue::null()))
}

pub(super) fn document_query_selector(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(selector) = args.get(1).and_then(JSValue::as_string) else {
        return Ok(JSValue::null());
    };
    let tree = document_tree(vm, args.first().unwrap_or(&JSValue::undefined()));
    super::super::stylesheet::validate_selector(vm, selector)?;
    let Some(node) = tree.query_selector(selector) else {
        return Ok(JSValue::null());
    };
    Ok(expose_node(vm, node).unwrap_or(JSValue::null()))
}

pub(super) fn document_query_selector_all(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(selector) = args.get(1).and_then(JSValue::as_string) else {
        return Ok(vm.array_from_values(Vec::new()));
    };
    let tree = document_tree(vm, args.first().unwrap_or(&JSValue::undefined()));
    super::super::stylesheet::validate_selector(vm, selector)?;
    Ok(expose_node_list(vm, tree.query_selector_all(selector)))
}

pub(super) fn document_get_elements_by_tag_name(
    vm: &mut VM,
    args: Vec<JSValue>,
) -> JSResult<JSValue> {
    let tag_name = args.get(1).unwrap_or(&JSValue::undefined()).to_string();
    let tree = document_tree(vm, args.first().unwrap_or(&JSValue::undefined()));
    let nodes = if tag_name == "*" {
        tree.find_all(|node| node.tag_name().is_some())
    } else {
        tree.get_elements_by_tag_name(&tag_name.to_ascii_lowercase())
    };
    Ok(expose_node_list(vm, nodes))
}

pub(super) fn class_selector(value: &JSValue) -> String {
    value
        .to_string()
        .split_whitespace()
        .filter(|class| !class.is_empty())
        .map(|class| format!(".{class}"))
        .collect()
}

/// Keep the query root and tokens rather than a snapshot of matching nodes.
/// Re-evaluating on access also covers mutations performed outside JS.
pub(crate) fn document_get_elements_by_class_name(
    vm: &mut VM,
    args: Vec<JSValue>,
) -> JSResult<JSValue> {
    live_element_list(vm, args, false)
}

pub(super) fn document_get_elements_by_name(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    if args.len() < 2 {
        return Err(JSError::TypeError(
            "getElementsByName requires a name".into(),
        ));
    }
    live_element_list(vm, args, true)
}

pub(super) fn live_element_list(vm: &VM, args: Vec<JSValue>, by_name: bool) -> JSResult<JSValue> {
    use pixi_byte::value::jsobject::HOST_GET_PROPERTY;
    let mut list = crate::engine::js::common::interface_object(
        vm,
        if by_name {
            "NodeList"
        } else {
            "HTMLCollection"
        },
    );
    let scope = args.first().cloned().unwrap_or(JSValue::undefined());
    let tokens = args.get(1).map(JSValue::to_string).unwrap_or_default();
    list.define_property(
        "__by_name".into(),
        Property::read_only(JSValue::from_bool(by_name)),
    );
    list.define_property("__root".into(), Property::read_only(scope));
    list.define_property(
        "__tokens".into(),
        Property::read_only(JSValue::from_string(tokens)),
    );
    list.define_property(
        "length".into(),
        read_only_accessor_property(live_list_length),
    );
    list.set(
        HOST_GET_PROPERTY.into(),
        JSValue::from_native_function(live_list_index),
    );
    list.set("item".into(), JSValue::from_native_function(live_list_item));
    list.set(
        "@@iterator".into(),
        JSValue::from_native_function(live_list_iterator),
    );
    Ok(JSValue::from_object(Rc::new(RefCell::new(list))))
}

pub(super) fn matching_elements(vm: &VM, list: &JSValue) -> Vec<NodeRef<HtmlNodeType>> {
    let Some(obj) = list.as_object() else {
        return vec![];
    };
    let scope = obj.borrow().get("__root");
    let tokens = obj.borrow().get("__tokens").to_string();
    let tree = document_tree(vm, &scope);
    if obj.borrow().get("__by_name").to_boolean() {
        return tree
            .find_all(|node| node.get_attr("name") == Some(tokens.as_str()))
            .into_iter()
            .filter(|node| {
                expose_node(vm, Rc::clone(node))
                    .and_then(|element| super::super::element::namespace_uri(vm, &element).ok())
                    .is_some_and(|ns| ns.as_string() == Some(HTML_NAMESPACE))
            })
            .collect();
    }
    let mut required = tokens.split_ascii_whitespace();
    let Some(first) = required.next() else {
        return vec![];
    };
    let mut nodes = tree.get_elements_by_class_name(first);
    nodes.retain(|node| {
        !Rc::ptr_eq(node, &tree.root)
            && required.clone().all(|token| {
                node.borrow()
                    .value
                    .get_attr("class")
                    .is_some_and(|v| v.split_ascii_whitespace().any(|c| c == token))
            })
    });
    nodes
}

pub(super) fn live_list_length(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    Ok(JSValue::from_number(
        matching_elements(vm, &args[0]).len() as f64
    ))
}

pub(super) fn live_list_index(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let key = args[1].to_string();
    let Ok(index) = key.parse::<usize>() else {
        return Ok(JSValue::undefined());
    };
    if index.to_string() != key {
        return Ok(JSValue::undefined());
    }
    Ok(matching_elements(vm, &args[0])
        .into_iter()
        .nth(index)
        .and_then(|node| expose_node(vm, node))
        .unwrap_or(JSValue::undefined()))
}

pub(super) fn live_list_item(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let index = args
        .get(1)
        .map(JSValue::to_number)
        .unwrap_or_default()
        .trunc()
        .rem_euclid(4294967296.0) as usize;
    Ok(matching_elements(vm, &args[0])
        .into_iter()
        .nth(index)
        .and_then(|node| expose_node(vm, node))
        .unwrap_or(JSValue::null()))
}

pub(crate) fn live_list_iterator(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let mut iter = JSObject::new();
    iter.set("list".into(), args[0].clone());
    iter.set("index".into(), JSValue::from_number(0.0));
    iter.set("next".into(), JSValue::from_native_function(live_list_next));
    Ok(JSValue::from_object(Rc::new(RefCell::new(iter))))
}

pub(super) fn live_list_next(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let iter = args[0]
        .as_object()
        .ok_or_else(|| JSError::TypeError("Invalid iterator".into()))?;
    let index = iter.borrow().get("index");
    let list = iter.borrow().get("list");
    let getter = list
        .as_object()
        .ok_or_else(|| JSError::TypeError("Invalid collection".into()))?
        .borrow()
        .get(pixi_byte::value::jsobject::HOST_GET_PROPERTY);
    let value = vm.call(getter, list, vec![index.clone()])?;
    iter.borrow_mut().set(
        "index".into(),
        JSValue::from_number(index.to_number() + 1.0),
    );
    let mut result = JSObject::new();
    result.set("done".into(), JSValue::from_bool(value.is_undefined()));
    result.set("value".into(), value);
    Ok(JSValue::from_object(Rc::new(RefCell::new(result))))
}

/// `document.scripts` — every `<script>` element in document order.
pub(super) fn get_document_scripts(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let tree = document_tree(vm, args.first().unwrap_or(&JSValue::undefined()));
    Ok(expose_node_list(
        vm,
        tree.get_elements_by_tag_name("script"),
    ))
}

/// Only a classic script has a current script element during evaluation.
pub(super) fn get_document_current_script(vm: &mut VM, _args: Vec<JSValue>) -> JSResult<JSValue> {
    let dom_id = with_host(vm, |host| host.current_script_dom_id).flatten();
    let Some(node) = dom_id
        .and_then(|id| with_host(vm, |host| host.refs.get(&id).and_then(|n| n.upgrade())))
        .flatten()
    else {
        return Ok(JSValue::null());
    };
    Ok(expose_node(vm, node).unwrap_or(JSValue::null()))
}

pub(super) fn get_adopted_style_sheets(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let id = args
        .first()
        .and_then(node_dom_id)
        .ok_or_else(|| JSError::TypeError("Expected a Document or ShadowRoot".into()))?;
    with_host_mut(vm, |host| {
        host.adopted_style_sheets
            .entry(id)
            .or_insert_with(|| vm.array_from_values(Vec::new()))
            .clone()
    })
    .ok_or_else(|| JSError::TypeError("Missing document".into()))
}

pub(super) fn set_adopted_style_sheets(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let source = args
        .get(1)
        .and_then(JSValue::as_object)
        .filter(|array| array.borrow().is_array())
        .ok_or_else(|| JSError::TypeError("Expected a list of stylesheets".into()))?;
    // Validate and snapshot first, including when the list is assigned to itself.
    let prototype = vm
        .global_object
        .borrow()
        .get("CSSStyleSheet")
        .as_object()
        .and_then(|ctor| ctor.borrow().get("prototype").as_object())
        .ok_or_else(|| JSError::TypeError("Missing CSSStyleSheet prototype".into()))?;
    let mut sheets = Vec::new();
    for index in 0..source.borrow().get("length").to_number() as usize {
        let sheet = source.borrow().get_index(index);
        let owner = sheet
            .as_object()
            .filter(|obj| {
                obj.borrow()
                    .get_prototype()
                    .is_some_and(|p| Rc::ptr_eq(&p, &prototype))
            })
            .map(|obj| obj.borrow().get("ownerNode"))
            .filter(|owner| !owner.is_undefined())
            .ok_or_else(|| JSError::TypeError("Expected a CSSStyleSheet".into()))?;
        if !owner.is_null() {
            return Err(throw_dom_exception(
                vm,
                "Only constructed stylesheets can be adopted",
                "NotAllowedError",
            ));
        }
        sheets.push(sheet);
    }
    let target = get_adopted_style_sheets(vm, args)?.as_object().unwrap();
    let mut list = target.borrow_mut();
    list.set("length".into(), JSValue::from_number(0.0));
    for (index, sheet) in sheets.into_iter().enumerate() {
        list.set_index(index, sheet);
    }
    Ok(JSValue::undefined())
}

/// `document.fonts` — a stable `FontFaceSet`-shaped object. YouTube only reads
/// `status`/`ready` and calls `fonts.load()`/`check()`.
pub(super) fn get_document_fonts(vm: &mut VM, _args: Vec<JSValue>) -> JSResult<JSValue> {
    if let Some(fonts) = with_host(vm, |host| host.document_fonts.clone()).flatten() {
        return Ok(JSValue::from_object(fonts));
    }
    let fonts = Rc::new(RefCell::new(make_font_face_set()));
    let _ = with_host_mut(vm, |host| host.document_fonts = Some(Rc::clone(&fonts)));
    Ok(JSValue::from_object(fonts))
}

pub(super) fn make_font_face_set() -> JSObject {
    let mut fonts = JSObject::new();
    fonts.set(
        "status".to_string(),
        JSValue::from_string("loaded".to_string()),
    );
    fonts.set("size".to_string(), JSValue::from_number(0.0));
    fonts.set(
        "ready".to_string(),
        JSValue::from_object(Rc::new(RefCell::new(make_resolved_thenable()))),
    );
    fonts.set(
        "check".to_string(),
        JSValue::from_native_function(font_face_set_check),
    );
    fonts.set(
        "load".to_string(),
        JSValue::from_native_function(font_face_set_load),
    );
    for name in ["add", "delete", "clear"] {
        fonts.set(name.to_string(), JSValue::from_native_function(noop));
    }
    fonts.set(
        "forEach".to_string(),
        JSValue::from_native_function(font_face_set_for_each),
    );
    fonts
}

pub(super) fn make_resolved_thenable() -> JSObject {
    let mut promise = JSObject::new();
    promise.set(
        "then".to_string(),
        JSValue::from_native_function(resolved_then),
    );
    promise
}

pub(super) fn resolved_then(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let this = args.first().cloned().unwrap_or(JSValue::undefined());
    let callback = args.get(1).cloned().unwrap_or(JSValue::undefined());
    if is_callable(&callback) {
        let _ = vm.call(callback, JSValue::undefined(), vec![this]);
    }
    Ok(JSValue::undefined())
}

pub(super) fn font_face_set_check(_vm: &mut VM, _args: Vec<JSValue>) -> JSResult<JSValue> {
    Ok(JSValue::from_bool(true))
}

pub(super) fn font_face_set_load(_vm: &mut VM, _args: Vec<JSValue>) -> JSResult<JSValue> {
    Ok(JSValue::from_object(Rc::new(RefCell::new(
        make_resolved_thenable(),
    ))))
}

pub(super) fn font_face_set_for_each(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let callback = args.get(1).cloned().unwrap_or(JSValue::undefined());
    if is_callable(&callback) {
        let this = args.first().cloned().unwrap_or(JSValue::undefined());
        let _ = vm.call(
            callback,
            JSValue::undefined(),
            vec![JSValue::undefined(), this],
        );
    }
    Ok(JSValue::undefined())
}

/// `document.forms` — the collection of `<form>` elements in the document.
/// Exposed as an array-like so `document.forms[0]` and `document.forms.length`
/// work; Reddit's challenge page relies on `document.forms[0]`.
pub(super) fn get_document_forms(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let tree = document_tree(vm, args.first().unwrap_or(&JSValue::undefined()));
    Ok(expose_node_list(vm, tree.get_elements_by_tag_name("form")))
}
