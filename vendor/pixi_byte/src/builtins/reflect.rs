//! Reflect 組み込みオブジェクト
//!
//! Reflect.construct を実装。newTarget の明示的な指定に対応。

use std::cell::RefCell;
use std::rc::Rc;

use crate::error::{JSError, JSResult};
use crate::value::JSValue;
use crate::value::jsobject::JSObject;
use crate::value::jsvalue::JsValueKind;
use crate::vm::VM;

fn is_constructor_value(value: &JSValue) -> bool {
    match value.kind() {
        JsValueKind::Function | JsValueKind::NativeFunction => true,
        JsValueKind::ArrowFunction => false,
        JsValueKind::BoundFunction => value
            .as_bound_function()
            .is_some_and(|bound| is_constructor_value(&bound.target)),
        JsValueKind::Object => {
            let object = value.as_object().unwrap();
            let borrowed = object.borrow();
            if !borrowed.get("__construct__").is_undefined() {
                return true;
            }
            let call = borrowed.get("__call__");
            matches!(
                call.kind(),
                JsValueKind::Function | JsValueKind::BoundFunction
            ) && is_constructor_value(&call)
        }
        _ => false,
    }
}

fn reflect_construct(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let target = args.get(1).cloned().unwrap_or(JSValue::undefined());

    if !is_constructor_value(&target) {
        return Err(JSError::TypeError(
            "Reflect.construct: target is not a constructor".to_string(),
        ));
    }

    let explicit_new_target = args.get(3).cloned();
    if let Some(ref nt) = explicit_new_target
        && !is_constructor_value(nt)
    {
        return Err(JSError::TypeError(
            "Reflect.construct: newTarget is not a constructor".to_string(),
        ));
    }

    let args_list = args.get(2).cloned().unwrap_or(JSValue::undefined());
    let Some(args_obj) = args_list.as_object() else {
        return Err(JSError::TypeError(
            "Reflect.construct: argumentsList must be an object".to_string(),
        ));
    };

    let raw_len = args_obj.borrow().get("length").to_number();
    let len = if raw_len.is_finite() && raw_len > 0.0 {
        raw_len.floor() as usize
    } else {
        0
    };
    let mut ctor_args = Vec::with_capacity(len);
    for i in 0..len {
        ctor_args.push(args_obj.borrow().get_index(i));
    }

    vm.construct_with_new_target(target, ctor_args, explicit_new_target, None)
}

pub fn install(global: &Rc<RefCell<JSObject>>) {
    let mut reflect = JSObject::new();
    reflect.set(
        "construct".to_string(),
        JSValue::from_native_function(reflect_construct),
    );

    global.borrow_mut().set(
        "Reflect".to_string(),
        JSValue::from_object(Rc::new(RefCell::new(reflect))),
    );
}
