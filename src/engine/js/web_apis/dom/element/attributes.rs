//! Attribute, class list, dataset, selector, and reflected property APIs.

use super::*;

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
    super::super::stylesheet::validate_selector(vm, selector)?;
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
    super::super::stylesheet::validate_selector(vm, selector)?;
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
pub(super) fn get_dataset(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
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
pub(super) fn reflected_url_property(
    vm: &mut VM,
    args: &[JSValue],
    name: &str,
) -> JSResult<JSValue> {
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
        reset_media_element_for_src(vm, element);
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

/// `object.data` reflects the `data` attribute as an absolute URL. An absent or
/// empty attribute reflects as the empty string rather than the document URL.
pub(super) fn get_element_object_data(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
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
        pub(super) fn $getter(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
            reflected_string_property(vm, &args, $name)
        }

        pub(super) fn $setter(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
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

fn element_url(vm: &mut VM, element: &JSValue) -> Option<url::Url> {
    let href = reflected_url_property(vm, std::slice::from_ref(element), "href").ok()?;
    let href = href.as_string()?.to_string();
    if href.is_empty() {
        return None;
    }
    url::Url::parse(&href).ok()
}

macro_rules! url_component_accessors {
    ($getter:ident, $extract:expr) => {
        pub(super) fn $getter(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
            let element = args.first().unwrap_or(&UNDEFINED);
            let value = element_url(vm, element).map($extract).unwrap_or_default();
            Ok(JSValue::from_string(value))
        }
    };
}

url_component_accessors!(get_element_pathname, |url: url::Url| url.path().to_string());
url_component_accessors!(get_element_search, |url: url::Url| url
    .query()
    .map(|query| format!("?{query}"))
    .unwrap_or_default());
url_component_accessors!(get_element_hash, |url: url::Url| url
    .fragment()
    .map(|fragment| format!("#{fragment}"))
    .unwrap_or_default());
url_component_accessors!(get_element_protocol, |url: url::Url| format!(
    "{}:",
    url.scheme()
));
url_component_accessors!(get_element_hostname, |url: url::Url| url
    .host_str()
    .unwrap_or("")
    .to_string());
url_component_accessors!(get_element_host, |url: url::Url| {
    match (url.host_str(), url.port()) {
        (Some(host), Some(port)) => format!("{host}:{port}"),
        (Some(host), None) => host.to_string(),
        _ => String::new(),
    }
});
url_component_accessors!(get_element_port, |url: url::Url| url
    .port()
    .map(|port| port.to_string())
    .unwrap_or_default());
url_component_accessors!(get_element_origin, |url: url::Url| url
    .origin()
    .ascii_serialization());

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

pub(crate) fn set_named_attribute(vm: &mut VM, args: &[JSValue], name: &str) -> JSResult<JSValue> {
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
        super::super::attributes::detach(&args[0], &name, &old_value);
        if let Some(dom_id) = node_dom_id(args.first().unwrap_or(&UNDEFINED)) {
            fire_attribute_changed_callback(vm, dom_id, &name, Some(&old_value), None);
        }
        mark_dom_dirty(vm);
    }
    Ok(JSValue::undefined())
}

macro_rules! reflected_boolean_accessors {
    ($getter:ident, $setter:ident, $name:literal) => {
        pub(super) fn $getter(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
            reflected_boolean_property(vm, &args, $name)
        }

        pub(super) fn $setter(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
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

pub(crate) fn qualified_attribute_name<'a>(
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
