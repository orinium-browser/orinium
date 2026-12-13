//! CSSOM access to the style rules associated with a style element.
use super::{custom_elements::is_node_connected, dom_exception::throw_dom_exception};
use crate::engine::{
    css::selector_text::parse_selector_text,
    html::DomTree,
    js::common::{dom_node, mark_dom_dirty},
};
use pixi_byte::{
    JSError, JSResult, JSValue,
    value::jsobject::{JSObject, Property},
    vm::VM,
};
use std::{cell::RefCell, rc::Rc};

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
    let mut sheet = JSObject::new();
    let text = DomTree::inner_text(&owner);
    let rules = text.split_inclusive('}').filter_map(style_rule).collect();
    sheet.define_property(
        "cssRules".into(),
        Property::read_only(vm.array_from_values(rules)),
    );
    sheet.set(
        "insertRule".into(),
        JSValue::from_native_function(edit_rules::<true>),
    );
    sheet.set(
        "deleteRule".into(),
        JSValue::from_native_function(edit_rules::<false>),
    );
    sheet.set("ownerNode".into(), args[0].clone());
    let sheet = JSValue::from_object(Rc::new(RefCell::new(sheet)));
    wrapper
        .borrow_mut()
        .set("__styleSheet".into(), sheet.clone());
    Ok(sheet)
}

fn edit_rules<const INSERT: bool>(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let sheet = args[0]
        .as_object()
        .ok_or_else(|| JSError::TypeError("Invalid stylesheet".into()))?;
    let rules = sheet
        .borrow()
        .get("cssRules")
        .as_object()
        .ok_or_else(|| JSError::TypeError("Invalid rule list".into()))?;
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
    let new_len;
    let mut rules = rules.borrow_mut();
    if INSERT {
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
        new_len = len + 1;
    } else {
        for i in index + 1..len {
            let value = rules.get_index(i);
            rules.set_index(i - 1, value);
        }
        rules.delete_index(len - 1);
        new_len = len - 1;
    }
    rules.set("length".into(), JSValue::from_number(new_len as f64));
    let owner = sheet.borrow().get("ownerNode");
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
