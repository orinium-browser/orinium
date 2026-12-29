//! Form, input, and select element APIs.

use super::*;

/// `form.elements` — the form's submittable descendants (`input`, `select`,
/// `textarea`, `button`), as an array-like with a `namedItem(name)` method.
pub(super) fn get_form_elements(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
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
pub(super) fn form_controls_of(form: &NodeRef<HtmlNodeType>) -> Vec<NodeRef<HtmlNodeType>> {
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
pub(super) fn select_form_value(select: &TreeNode<HtmlNodeType>) -> String {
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
pub(super) fn form_elements_named_item(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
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
        JSValue::from_native_function(super::super::events::event_prevent_default),
    );
    event.set(
        "stopPropagation".into(),
        JSValue::from_native_function(super::super::events::event_stop_propagation),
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

/// The lowercase `type` of an `input`, defaulting to `text` when unset, which
/// is what decides whether it can be checked.
pub(super) fn input_type(node: &NodeRef<HtmlNodeType>) -> String {
    node.borrow()
        .value
        .get_attr("type")
        .unwrap_or("text")
        .trim()
        .to_ascii_lowercase()
}

/// The name shared by a radio group, which is scoped to the tree so that
/// same-named radios in different documents stay independent.
pub(super) fn radio_group_name(node: &NodeRef<HtmlNodeType>) -> Option<String> {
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
pub(super) fn set_checked_state(node: &NodeRef<HtmlNodeType>, checked: bool) {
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
pub(super) fn run_form_control_activation(node: &NodeRef<HtmlNodeType>) {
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
pub(super) fn get_element_default_checked(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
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
pub(super) fn select_options(select: &NodeRef<HtmlNodeType>) -> Vec<NodeRef<HtmlNodeType>> {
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
pub(super) fn select_option_value(option: &NodeRef<HtmlNodeType>) -> String {
    if let Some(value) = option.borrow().value.get_attr("value") {
        return value.to_string();
    }
    DomTree::inner_text(option).trim().to_string()
}

/// `select.value`: the option carrying the `selected` attribute. A value
/// written by the renderer (the user picked in the native popup) is mirrored
/// on the select itself, so that is consulted before falling back to the first
/// option, which a single select exposes when nothing is explicitly selected.
pub(super) fn select_value(select: &NodeRef<HtmlNodeType>) -> String {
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
pub(super) fn set_select_value(vm: &mut VM, select: &NodeRef<HtmlNodeType>, value: &str) {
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
pub(super) fn get_element_options(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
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
pub(super) fn element_options_item(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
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
pub(super) fn get_element_type(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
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
pub(super) fn select_add(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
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
