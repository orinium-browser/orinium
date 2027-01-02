//! Element.attributes and its live Attr wrappers.
use super::element::{
    accessor_property, qualified_attribute_name, read_only_accessor_property, set_named_attribute,
};
use crate::engine::html::HtmlNodeType;
use crate::engine::js::common::{dom_node, interface_object, node_dom_id, with_host};
use pixi_byte::value::jsobject::{HOST_GET_PROPERTY, JSObject, Property};
use pixi_byte::{JSError, JSResult, JSValue, vm::VM};
use std::{cell::RefCell, rc::Rc};

const MAP: &str = "__orinium_attribute_map";
const OWNER: &str = "__orinium_attribute_owner";
const DETACHED: &str = "__orinium_detached_value";

fn wrapper(value: &JSValue) -> JSResult<Rc<RefCell<JSObject>>> {
    value
        .as_object()
        .ok_or_else(|| JSError::TypeError("Invalid attribute receiver".into()))
}

fn owner(vm: &VM, value: &JSValue) -> Option<JSValue> {
    let id = value.as_object()?.borrow().get(OWNER).as_number()? as u64;
    with_host(vm, |host| host.objects.get(&id).cloned())
        .flatten()
        .map(JSValue::from_object)
}

fn hidden(value: JSValue) -> Property {
    Property {
        enumerable: false,
        ..Property::data(value)
    }
}

pub(super) fn attributes(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let element = wrapper(&args[0])?;
    let cached = element.borrow().get(MAP);
    if !cached.is_undefined() {
        return Ok(cached);
    }
    let id =
        node_dom_id(&args[0]).ok_or_else(|| JSError::TypeError("Expected an Element".into()))?;
    let mut map = interface_object(vm, "NamedNodeMap");
    map.define_property(OWNER.into(), hidden(JSValue::from_number(id as f64)));
    map.define_property("length".into(), read_only_accessor_property(length));
    map.set("item".into(), JSValue::from_native_function(item));
    map.set(
        "getNamedItem".into(),
        JSValue::from_native_function(get_named_item),
    );
    map.set(
        HOST_GET_PROPERTY.into(),
        JSValue::from_native_function(index),
    );
    map.set(
        "@@iterator".into(),
        JSValue::from_native_function(super::document::live_list_iterator),
    );
    let value = JSValue::from_object(Rc::new(RefCell::new(map)));
    element
        .borrow_mut()
        .define_property(MAP.into(), hidden(value.clone()));
    Ok(value)
}

fn length(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let len = owner(vm, &args[0])
        .and_then(|element| dom_node(vm, &element))
        .map(|node| match &node.borrow().value {
            HtmlNodeType::Element { attributes, .. } => attributes.len(),
            _ => 0,
        })
        .unwrap_or_default();
    Ok(JSValue::from_number(len as f64))
}

fn index(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let key = args[1].to_string();
    let value = match key.parse::<usize>() {
        Ok(i) if i.to_string() == key => at(vm, &args[0], i)?,
        _ => get_named_item(vm, args)?,
    };
    Ok(if value.is_null() {
        JSValue::undefined()
    } else {
        value
    })
}

fn item(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let i = args
        .get(1)
        .ok_or_else(|| JSError::TypeError("Expected an index".into()))?
        .to_number()
        .trunc()
        .rem_euclid(4294967296.0) as usize;
    at(vm, &args[0], i)
}

fn at(vm: &VM, map: &JSValue, i: usize) -> JSResult<JSValue> {
    let Some(node) = owner(vm, map).and_then(|element| dom_node(vm, &element)) else {
        return Ok(JSValue::null());
    };
    if let HtmlNodeType::Element { attributes, .. } = &node.borrow().value
        && let Some(attr) = attributes.get(i)
    {
        return attribute(vm, map, &attr.name);
    }
    Ok(JSValue::null())
}

fn get_named_item(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(element) = owner(vm, &args[0]) else {
        return Ok(JSValue::null());
    };
    let key = args
        .get(1)
        .ok_or_else(|| JSError::TypeError("Expected an attribute name".into()))?
        .to_string();
    let name = qualified_attribute_name(vm, &element, &key)?;
    if dom_node(vm, &element).is_some_and(|node| node.borrow().value.has_attr(&name)) {
        return attribute(vm, &args[0], &name);
    }
    Ok(JSValue::null())
}

fn attribute(vm: &VM, map: &JSValue, name: &str) -> JSResult<JSValue> {
    let map = wrapper(map)?;
    let key = format!("__attr:{name}");
    let existing = map.borrow().get(&key);
    if !existing.is_undefined() {
        return Ok(existing);
    }
    let mut attr = interface_object(vm, "Attr");
    attr.define_property(OWNER.into(), hidden(map.borrow().get(OWNER)));
    attr.define_property(
        "ownerElement".into(),
        read_only_accessor_property(owner_element),
    );
    attr.define_property(
        "nodeType".into(),
        Property::read_only(JSValue::from_number(2.0)),
    );
    for prop in ["name", "localName", "nodeName"] {
        attr.define_property(
            prop.into(),
            Property::read_only(JSValue::from_string(name.into())),
        );
    }
    for prop in ["value", "nodeValue", "textContent"] {
        attr.define_property(prop.into(), accessor_property(get_value, set_value));
    }
    let value = JSValue::from_object(Rc::new(RefCell::new(attr)));
    map.borrow_mut().define_property(key, hidden(value.clone()));
    Ok(value)
}

fn owner_element(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    Ok(owner(vm, &args[0]).unwrap_or_else(JSValue::null))
}

fn get_value(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let attr = wrapper(&args[0])?;
    let name = attr.borrow().get("name").to_string();
    if let Some(element) = owner(vm, &args[0])
        && let Some(node) = dom_node(vm, &element)
    {
        return Ok(JSValue::from_string(
            node.borrow()
                .value
                .get_attr(&name)
                .unwrap_or_default()
                .into(),
        ));
    }
    Ok(attr.borrow().get(DETACHED))
}

fn set_value(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let attr = wrapper(&args[0])?;
    let value = JSValue::from_string(args[1].to_string());
    if let Some(element) = owner(vm, &args[0]) {
        let name = attr.borrow().get("name").to_string();
        return set_named_attribute(
            vm,
            &[element, JSValue::from_string(name.clone()), value],
            &name,
        );
    }
    attr.borrow_mut().set(DETACHED.into(), value);
    Ok(JSValue::undefined())
}

pub(super) fn detach(element: &JSValue, name: &str, old_value: &str) {
    let Some(map) = element
        .as_object()
        .and_then(|obj| obj.borrow().get(MAP).as_object())
    else {
        return;
    };
    let key = format!("__attr:{name}");
    let attr = map.borrow().get(&key).as_object();
    if let Some(attr) = attr {
        map.borrow_mut().delete(&key);
        attr.borrow_mut().delete(OWNER);
        attr.borrow_mut().define_property(
            DETACHED.into(),
            hidden(JSValue::from_string(old_value.into())),
        );
    }
}
