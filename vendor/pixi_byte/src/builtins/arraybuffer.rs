//! ArrayBuffer 組み込みオブジェクト

use std::cell::RefCell;
use std::rc::Rc;

use crate::error::{JSError, JSResult};
use crate::value::JSValue;
use crate::value::jsobject::{JSObject, Property};
use crate::vm::VM;

fn array_buffer_constructor(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let this = args.first().cloned().unwrap_or(JSValue::undefined());
    let length_val = args.get(1).cloned().unwrap_or(JSValue::from_number(0.0));
    let length = length_val.to_number();
    if !length.is_finite() || length < 0.0 || length.fract() != 0.0 {
        return Err(JSError::RangeError(
            "Invalid ArrayBuffer length".to_string(),
        ));
    }
    let length = length as usize;

    let object = this
        .as_object()
        .ok_or_else(|| JSError::TypeError("ArrayBuffer constructor: invalid this".to_string()))?;
    object.borrow_mut().set_binary_data(vec![0u8; length]);

    Ok(JSValue::undefined())
}

fn array_buffer_byte_length_getter(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let this = args.first().cloned().unwrap_or(JSValue::undefined());
    let object = this.as_object().ok_or_else(|| {
        JSError::TypeError("ArrayBuffer.prototype.byteLength: invalid receiver".to_string())
    })?;
    let len = object.borrow().binary_data_len();
    Ok(JSValue::from_number(len as f64))
}

fn array_buffer_slice(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let this = args.first().cloned().unwrap_or(JSValue::undefined());
    let object = this.as_object().ok_or_else(|| {
        JSError::TypeError("ArrayBuffer.prototype.slice: invalid receiver".to_string())
    })?;

    let data = object.borrow().get_binary_data().ok_or_else(|| {
        JSError::TypeError("ArrayBuffer.prototype.slice: detached buffer".to_string())
    })?;
    let data = data.borrow();
    let len = data.len();

    let start = args.get(1).map(|v| v.to_number() as isize).unwrap_or(0);
    let end = args
        .get(2)
        .map(|v| v.to_number() as isize)
        .unwrap_or(len as isize);

    let start = if start < 0 {
        (len as isize + start).max(0) as usize
    } else {
        start.min(len as isize) as usize
    };
    let end = if end < 0 {
        (len as isize + end).max(0) as usize
    } else {
        end.min(len as isize) as usize
    };

    let new_data = data[start..end].to_vec();

    // 新しい ArrayBuffer オブジェクトを作成し、ArrayBuffer.prototype をプロトタイプに設定
    let mut new_buffer = JSObject::new();
    new_buffer.set_binary_data(new_data);

    // ArrayBuffer.prototype をプロトタイプチェーンに繋ぐ
    if let Some(ctor) = vm.global_object.borrow().get("ArrayBuffer").as_object()
        && let Some(proto) = ctor.borrow().get("prototype").as_object()
    {
        new_buffer.set_prototype(Some(Rc::clone(&proto)));
    }

    Ok(JSValue::from_object(Rc::new(RefCell::new(new_buffer))))
}

pub fn install(global: &Rc<RefCell<JSObject>>) {
    // ArrayBuffer.prototype オブジェクト
    let mut proto = JSObject::new();
    proto.define_property(
        "byteLength".to_string(),
        Property {
            value: JSValue::undefined(),
            enumerable: false,
            writable: false,
            configurable: true,
            getter: Some(JSValue::from_native_function(
                array_buffer_byte_length_getter,
            )),
            setter: None,
        },
    );
    proto.set(
        "slice".to_string(),
        JSValue::from_native_function(array_buffer_slice),
    );

    // ArrayBuffer コンストラクタ
    let mut constructor = JSObject::new();
    constructor.set(
        "__construct__".to_string(),
        JSValue::from_native_function(array_buffer_constructor),
    );
    constructor.set(
        "prototype".to_string(),
        JSValue::from_object(Rc::new(RefCell::new(proto))),
    );

    global.borrow_mut().set(
        "ArrayBuffer".to_string(),
        JSValue::from_object(Rc::new(RefCell::new(constructor))),
    );
}
