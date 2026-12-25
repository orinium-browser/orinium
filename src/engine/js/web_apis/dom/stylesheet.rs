//! Shared CSSOM rule lists for constructed sheets and style elements.
use super::{custom_elements::is_node_connected, dom_exception::throw_dom_exception};
use crate::engine::{
    css::selector_text::parse_selector_text,
    html::DomTree,
    js::common::{dom_node, interface_object, mark_dom_dirty, settled_promise},
};
use pixi_byte::{
    JSError, JSResult, JSValue,
    value::jsobject::{JSObject, Property},
    vm::VM,
};
use std::{cell::RefCell, rc::Rc};

pub(super) fn install(engine: &mut pixi_byte::JSEngine) {
    let mut prototype = JSObject::with_prototype(Some(Rc::clone(&engine.vm().object_prototype)));
    prototype.set(
        "insertRule".into(),
        JSValue::from_native_function(edit_rules::<true>),
    );
    prototype.set(
        "deleteRule".into(),
        JSValue::from_native_function(edit_rules::<false>),
    );
    prototype.set(
        "replaceSync".into(),
        JSValue::from_native_function(replace::<false>),
    );
    prototype.set(
        "replace".into(),
        JSValue::from_native_function(replace::<true>),
    );
    let mut constructor = JSObject::new();
    constructor.set(
        "__construct__".into(),
        JSValue::from_native_function(construct),
    );
    constructor.define_property(
        "prototype".into(),
        Property::read_only(JSValue::from_object(Rc::new(RefCell::new(prototype)))),
    );
    engine.global_mut().borrow_mut().set(
        "CSSStyleSheet".into(),
        JSValue::from_object(Rc::new(RefCell::new(constructor))),
    );
}

fn construct(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let disabled = args
        .get(1)
        .and_then(JSValue::as_object)
        .is_some_and(|options| options.borrow().get("disabled").to_boolean());
    Ok(make_sheet(vm, JSValue::null(), "", disabled))
}

fn make_sheet(vm: &VM, owner: JSValue, text: &str, disabled: bool) -> JSValue {
    let mut sheet = interface_object(vm, "CSSStyleSheet");
    sheet.define_property("ownerNode".into(), Property::read_only(owner));
    for name in ["href", "ownerRule", "parentStyleSheet", "title"] {
        sheet.define_property(name.into(), Property::read_only(JSValue::null()));
    }
    sheet.set("disabled".into(), JSValue::from_bool(disabled));
    sheet.define_property(
        "type".into(),
        Property::read_only(JSValue::from_string("text/css".into())),
    );
    sheet.define_property(
        "cssRules".into(),
        Property::read_only(vm.array_from_values(style_rules(text).collect())),
    );
    JSValue::from_object(Rc::new(RefCell::new(sheet)))
}

fn style_rules(text: &str) -> impl Iterator<Item = JSValue> + '_ {
    text.split_inclusive('}').filter_map(style_rule)
}

pub(super) fn validate_selector(vm: &VM, selector: &str) -> JSResult<()> {
    if parse_selector_text(selector).is_none() {
        return Err(throw_dom_exception(vm, "Invalid selector", "SyntaxError"));
    }
    Ok(())
}

fn style_rule(css: &str) -> Option<JSValue> {
    let (selector, body) = css.trim().strip_suffix('}')?.split_once('{')?;
    let selector = parse_selector_text(selector)?;
    let mut rule = JSObject::new();
    rule.set(
        "selectorText".into(),
        JSValue::from_string(selector.text.clone()),
    );
    rule.set(
        "cssText".into(),
        JSValue::from_string(format!("{} {{ {} }}", selector.text, body.trim())),
    );
    Some(JSValue::from_object(Rc::new(RefCell::new(rule))))
}

pub(super) fn get_sheet(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(owner) = dom_node(vm, &args[0]) else {
        return Ok(JSValue::null());
    };
    if !is_node_connected(&owner) {
        return Ok(JSValue::null());
    }
    let wrapper = args[0]
        .as_object()
        .ok_or_else(|| JSError::TypeError("Invalid style element".into()))?;
    let cached = wrapper.borrow().get("__styleSheet");
    if cached.is_object() {
        return Ok(cached);
    }
    let text = DomTree::inner_text(&owner);
    let sheet = make_sheet(vm, args[0].clone(), &text, false);
    wrapper
        .borrow_mut()
        .set("__styleSheet".into(), sheet.clone());
    Ok(sheet)
}

fn rule_list(sheet: &JSValue) -> JSResult<Rc<RefCell<JSObject>>> {
    sheet
        .as_object()
        .ok_or_else(|| JSError::TypeError("Invalid stylesheet".into()))?
        .borrow()
        .get("cssRules")
        .as_object()
        .ok_or_else(|| JSError::TypeError("Invalid rule list".into()))
}

fn replace<const ASYNC: bool>(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let sheet = args
        .first()
        .ok_or_else(|| JSError::TypeError("Invalid stylesheet".into()))?;
    let rules = rule_list(sheet)?;
    if !sheet
        .as_object()
        .unwrap()
        .borrow()
        .get("ownerNode")
        .is_null()
    {
        let err = throw_dom_exception(
            vm,
            "Only constructed stylesheets can be replaced",
            "NotAllowedError",
        );
        if ASYNC && let JSError::Thrown(value) = err {
            return settled_promise(vm, true, value);
        }
        return Err(err);
    }
    let text = args
        .get(1)
        .ok_or_else(|| JSError::TypeError("Missing stylesheet text".into()))?
        .to_string();
    // Keep the existing CSSRuleList alive across replacements.
    {
        let mut list = rules.borrow_mut();
        let old_len = list.get("length").to_number() as usize;
        let mut len = 0;
        for rule in style_rules(&text) {
            list.set_index(len, rule);
            len += 1;
        }
        for i in len..old_len {
            list.delete_index(i);
        }
        list.set("length".into(), JSValue::from_number(len as f64));
    }
    if ASYNC {
        settled_promise(vm, false, sheet.clone())
    } else {
        Ok(JSValue::undefined())
    }
}

fn edit_rules<const INSERT: bool>(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let sheet = args
        .first()
        .ok_or_else(|| JSError::TypeError("Invalid stylesheet".into()))?;
    let rules = rule_list(sheet)?;
    let owner = sheet.as_object().unwrap().borrow().get("ownerNode");
    let len = rules.borrow().get("length").to_number() as usize;
    let index = args
        .get(if INSERT { 2 } else { 1 })
        .map(JSValue::to_number)
        .unwrap_or(0.0)
        .trunc()
        .rem_euclid(4294967296.0) as usize;
    if index > len || (!INSERT && index == len) {
        return Err(throw_dom_exception(
            vm,
            "Rule index out of range",
            "IndexSizeError",
        ));
    }

    let mut rules = rules.borrow_mut();
    let new_len = if INSERT {
        let rule = args
            .get(1)
            .and_then(JSValue::as_string)
            .and_then(style_rule)
            .ok_or_else(|| throw_dom_exception(vm, "Invalid style rule", "SyntaxError"))?;
        for i in (index..len).rev() {
            let value = rules.get_index(i);
            rules.set_index(i + 1, value);
        }
        rules.set_index(index, rule);
        len + 1
    } else {
        for i in index + 1..len {
            let value = rules.get_index(i);
            rules.set_index(i - 1, value);
        }
        rules.delete_index(len - 1);
        len - 1
    };
    rules.set("length".into(), JSValue::from_number(new_len as f64));
    if let Some(node) = dom_node(vm, &owner)
        && is_node_connected(&node)
    {
        let text = (0..new_len)
            .filter_map(|i| rules.get_index(i).as_object())
            .map(|rule| rule.borrow().get("cssText").to_string())
            .collect::<Vec<_>>()
            .join("\n");
        DomTree::set_text_content(&node, &text);
        mark_dom_dirty(vm);
    }
    Ok(if INSERT {
        JSValue::from_number(index as f64)
    } else {
        JSValue::undefined()
    })
}
