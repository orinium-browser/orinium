//! Inline and computed style APIs.

use super::*;

pub(super) fn get_style(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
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
pub(super) fn css_style_declaration_prototype(vm: &VM) -> Option<Rc<RefCell<JSObject>>> {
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
pub(super) fn style_to_string(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    get_style_css_text(vm, args)
}

pub(super) fn style_value_of(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    Ok(args.first().cloned().unwrap_or(JSValue::undefined()))
}

/// True when the receiver is a computed-style declaration, i.e. the final
/// cascade result rather than the element's inline `style` attribute.
pub(super) fn is_computed_style_receiver(vm: &mut VM, args: &[JSValue]) -> bool {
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
pub(super) fn style_call(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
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
pub(super) fn is_plausible_css_property_key(key: &str) -> bool {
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
pub(super) fn tree_root_of(node: &NodeRef<HtmlNodeType>) -> NodeRef<HtmlNodeType> {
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
pub(super) fn computed_style_declarations(
    vm: &mut VM,
    node: &NodeRef<HtmlNodeType>,
) -> Vec<(String, String)> {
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
pub(super) fn lookup_declaration(declarations: &[(String, String)], name: &str) -> Option<String> {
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
