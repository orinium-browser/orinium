//! 組み込み Array objectの 実装

use crate::value::JSValue;
use crate::value::jsobject::{JSObject, Property};
use crate::value::jsvalue::JsValueKind;
use std::cell::RefCell;
use std::rc::Rc;

// NativeFunction シグネチャ: fn(&mut VM, Vec<JSValue>) -> JSResult<JSValue>

fn builtin_method(function: crate::NativeFunctionType) -> Property {
    Property {
        value: JSValue::from_native_function(function),
        enumerable: false,
        writable: true,
        configurable: true,
        getter: None,
        setter: None,
    }
}

fn define_method(object: &mut JSObject, name: &str, function: crate::NativeFunctionType) {
    object.define_property(name.to_string(), builtin_method(function));
}

fn receiver(args: &[JSValue], method: &str) -> crate::error::JSResult<Rc<RefCell<JSObject>>> {
    let Some(value) = args.first() else {
        return Err(crate::error::JSError::TypeError(format!(
            "Array.prototype.{method}: missing receiver"
        )));
    };
    match value.kind() {
        JsValueKind::Object => Ok(value.as_object().unwrap()),
        JsValueKind::String => {
            // Array prototype methods are generic. ToObject(string) exposes
            // UTF-16 code units through indexed properties and a length.
            let s = value.as_string().unwrap();
            let units: Vec<_> = s.encode_utf16().collect();
            let mut object = JSObject::new();
            for (index, unit) in units.iter().enumerate() {
                object.set(
                    index.to_string(),
                    JSValue::from_str(&String::from_utf16_lossy(&[*unit])),
                );
            }
            object.set(
                "length".to_string(),
                JSValue::from_number(units.len() as f64),
            );
            Ok(Rc::new(RefCell::new(object)))
        }
        JsValueKind::Boolean | JsValueKind::Number => {
            // Boxed number/boolean values are valid generic receivers and are
            // simply empty when they do not define array-like properties.
            let mut object = JSObject::new();
            object.set("length".to_string(), JSValue::from_number(0.0));
            Ok(Rc::new(RefCell::new(object)))
        }
        JsValueKind::Undefined | JsValueKind::Null => Err(crate::error::JSError::TypeError(
            format!("Array.prototype.{method}: null or undefined receiver"),
        )),
        _ => Err(crate::error::JSError::TypeError(format!(
            "Array.prototype.{method}: invalid receiver ({})",
            value.type_of()
        ))),
    }
}

fn length(object: &Rc<RefCell<JSObject>>) -> usize {
    object
        .borrow()
        .get("length")
        .to_number()
        .max(0.0)
        .min(MAX_SAFE_LENGTH as f64) as usize
}

// ToLength applies to generic array-likes. Actual Array lengths are uint32.
const MAX_SAFE_LENGTH: usize = 9_007_199_254_740_991u64 as usize;

fn array_with_length(vm: &crate::vm::VM, length: usize) -> crate::JSResult<JSValue> {
    if length > u32::MAX as usize {
        return Err(crate::JSError::RangeError("Invalid array length".into()));
    }
    // Length alone creates holes. Elements are allocated on first write.
    let result = vm.array_from_values(Vec::new());
    set_length(&result.as_object().unwrap(), length);
    Ok(result)
}

fn set_length(object: &Rc<RefCell<JSObject>>, length: usize) {
    object
        .borrow_mut()
        .set("length".to_string(), JSValue::from_number(length as f64));
}

fn normalized_index(value: Option<&JSValue>, length: usize, default: isize) -> usize {
    let index = value.map(JSValue::to_number).unwrap_or(default as f64) as isize;
    if index < 0 {
        (length as isize + index).max(0) as usize
    } else {
        (index as usize).min(length)
    }
}

const ITERATOR_SOURCE: &str = "__array_iterator_source";
const ITERATOR_INDEX: &str = "__array_iterator_index";
const ITERATOR_KIND: &str = "__array_iterator_kind";

fn array_iterator(source: Rc<RefCell<JSObject>>, kind: &str) -> JSValue {
    let mut iterator = JSObject::new();
    iterator.set(ITERATOR_SOURCE.to_string(), JSValue::from_object(source));
    iterator.set(ITERATOR_INDEX.to_string(), JSValue::from_number(0.0));
    iterator.set(ITERATOR_KIND.to_string(), JSValue::from_str(kind));
    iterator.set(
        "next".to_string(),
        JSValue::from_native_function(array_iterator_next),
    );
    iterator.set(
        "@@iterator".to_string(),
        JSValue::from_native_function(array_iterator_identity),
    );
    JSValue::from_object(Rc::new(RefCell::new(iterator)))
}

fn array_iterator_identity(
    _vm: &mut crate::vm::VM,
    args: Vec<JSValue>,
) -> crate::error::JSResult<JSValue> {
    Ok(args.first().cloned().unwrap_or(JSValue::undefined()))
}

fn array_iterator_next(
    vm: &mut crate::vm::VM,
    args: Vec<JSValue>,
) -> crate::error::JSResult<JSValue> {
    let iterator = receiver(&args, "iterator.next")?;
    let Some(source) = iterator.borrow().get(ITERATOR_SOURCE).as_object() else {
        return Err(crate::error::JSError::TypeError(
            "Array iterator has no source".to_string(),
        ));
    };
    let index = iterator.borrow().get(ITERATOR_INDEX).to_number() as usize;
    let done = index >= length(&source);
    let value = if done {
        JSValue::undefined()
    } else {
        iterator.borrow_mut().set(
            ITERATOR_INDEX.to_string(),
            JSValue::from_number((index + 1) as f64),
        );
        match iterator.borrow().get(ITERATOR_KIND).to_string().as_str() {
            "key" => JSValue::from_number(index as f64),
            "entry" => vm.array_from_values(vec![
                JSValue::from_number(index as f64),
                source.borrow().get_index(index),
            ]),
            _ => source.borrow().get_index(index),
        }
    };
    let mut result = JSObject::new();
    result.set("value".to_string(), value);
    result.set("done".to_string(), JSValue::from_bool(done));
    Ok(JSValue::from_object(Rc::new(RefCell::new(result))))
}

fn array_entries(_vm: &mut crate::vm::VM, args: Vec<JSValue>) -> crate::error::JSResult<JSValue> {
    Ok(array_iterator(receiver(&args, "entries")?, "entry"))
}

fn array_keys(_vm: &mut crate::vm::VM, args: Vec<JSValue>) -> crate::error::JSResult<JSValue> {
    Ok(array_iterator(receiver(&args, "keys")?, "key"))
}

fn array_values(_vm: &mut crate::vm::VM, args: Vec<JSValue>) -> crate::error::JSResult<JSValue> {
    Ok(array_iterator(receiver(&args, "values")?, "value"))
}

fn array_push(_vm: &mut crate::vm::VM, mut args: Vec<JSValue>) -> crate::error::JSResult<JSValue> {
    // args: [this, value1, value2, ...] or if called via CallFunction maybe only values
    if args.is_empty() {
        return Err(crate::error::JSError::TypeError(
            "Array.prototype.push: missing receiver".to_string(),
        ));
    }

    let receiver = args.remove(0);

    if let Some(obj_ref) = receiver.as_object() {
        // determine length
        let len_val = obj_ref.borrow().get("length");
        let mut len = len_val.to_number();
        if len.is_nan() {
            len = 0.0;
        }
        let mut idx = len as usize;
        // push all remaining args
        for v in args.into_iter() {
            obj_ref.borrow_mut().set_index(idx, v);
            idx += 1;
        }
        // update length
        obj_ref
            .borrow_mut()
            .set("length".to_string(), JSValue::from_number(idx as f64));
        Ok(JSValue::from_number(idx as f64))
    } else {
        Err(crate::error::JSError::TypeError(
            "Array.prototype.push: receiver is not an object".to_string(),
        ))
    }
}

fn array_pop(_vm: &mut crate::vm::VM, mut args: Vec<JSValue>) -> crate::error::JSResult<JSValue> {
    if args.is_empty() {
        return Err(crate::error::JSError::TypeError(
            "Array.prototype.pop: missing receiver".to_string(),
        ));
    }

    let receiver = args.remove(0);

    if let Some(obj_ref) = receiver.as_object() {
        let len_val = obj_ref.borrow().get("length");
        let mut len = len_val.to_number();
        if len.is_nan() {
            len = 0.0;
        }
        if len == 0.0 {
            // nothing to pop
            obj_ref
                .borrow_mut()
                .set("length".to_string(), JSValue::from_number(0.0));
            return Ok(JSValue::undefined());
        }
        let idx = (len as usize).saturating_sub(1);
        let element = obj_ref.borrow().get_index(idx);
        // delete property
        obj_ref.borrow_mut().delete_index(idx);
        // update length
        obj_ref
            .borrow_mut()
            .set("length".to_string(), JSValue::from_number(idx as f64));
        Ok(element)
    } else {
        Err(crate::error::JSError::TypeError(
            "Array.prototype.pop: receiver is not an object".to_string(),
        ))
    }
}

fn array_shift(_vm: &mut crate::vm::VM, args: Vec<JSValue>) -> crate::error::JSResult<JSValue> {
    let object = receiver(&args, "shift")?;
    let length = length(&object);
    if length == 0 {
        set_length(&object, 0);
        return Ok(JSValue::undefined());
    }
    let first = object.borrow().get("0");
    for index in 1..length {
        let value = object.borrow().get_index(index);
        object.borrow_mut().set_index(index - 1, value);
    }
    object.borrow_mut().delete_index(length - 1);
    set_length(&object, length - 1);
    Ok(first)
}

fn array_unshift(_vm: &mut crate::vm::VM, args: Vec<JSValue>) -> crate::error::JSResult<JSValue> {
    let object = receiver(&args, "unshift")?;
    let length = length(&object);
    let additions = args.len().saturating_sub(1);
    for index in (0..length).rev() {
        let value = object.borrow().get_index(index);
        object.borrow_mut().set_index(index + additions, value);
    }
    for (index, value) in args.into_iter().skip(1).enumerate() {
        object.borrow_mut().set_index(index, value);
    }
    let new_length = length + additions;
    set_length(&object, new_length);
    Ok(JSValue::from_number(new_length as f64))
}

fn array_slice(vm: &mut crate::vm::VM, args: Vec<JSValue>) -> crate::error::JSResult<JSValue> {
    let object = receiver(&args, "slice")?;
    let length = length(&object);
    let start = normalized_index(args.get(1), length, 0);
    let end = normalized_index(args.get(2), length, length as isize).max(start);
    let values = (start..end)
        .map(|index| object.borrow().get_index(index))
        .collect();
    Ok(vm.array_from_values(values))
}

fn array_splice(vm: &mut crate::vm::VM, args: Vec<JSValue>) -> crate::error::JSResult<JSValue> {
    let object = receiver(&args, "splice")?;
    let old_length = length(&object);
    let start = normalized_index(args.get(1), old_length, 0);
    let delete_count = match args.len() {
        0 | 1 => 0,
        2 => old_length - start,
        _ => (args[2].to_number() as usize).min(old_length - start),
    };
    let inserted = args.into_iter().skip(3);
    let count = inserted.len();
    let new_length = (old_length - delete_count)
        .checked_add(count)
        .filter(|&len| len <= MAX_SAFE_LENGTH)
        .ok_or_else(|| crate::JSError::TypeError("Splice exceeds maximum safe length".into()))?;
    let removed = array_with_length(vm, delete_count)?;
    let mut receiver = object.borrow_mut();
    if receiver.is_array() && new_length > u32::MAX as usize {
        return Err(crate::JSError::RangeError("Invalid array length".into()));
    }
    let result = removed.as_object().unwrap();
    for i in 0..delete_count {
        if receiver.has_index(start + i) {
            result
                .borrow_mut()
                .set_index(i, receiver.get_index(start + i));
        }
    }

    // Move only the affected tail, in the direction that keeps unread
    // entries intact. Generic receivers can have lengths up to 2^53 - 1.
    let read_only = || crate::JSError::TypeError("Cannot modify splice receiver".into());
    let mut shift = |offset: usize| -> crate::JSResult<()> {
        let from = start + delete_count + offset;
        let to = start + count + offset;
        let ok = if receiver.has_index(from) {
            let value = receiver.get_index(from);
            receiver.set_index(to, value)
        } else {
            receiver.delete_index(to)
        };
        if !ok {
            return Err(read_only());
        }
        Ok(())
    };
    let tail = 0..old_length - start - delete_count;
    if count < delete_count {
        for offset in tail {
            shift(offset)?;
        }
        for index in (new_length..old_length).rev() {
            if !receiver.delete_index(index) {
                return Err(read_only());
            }
        }
    } else if count > delete_count {
        for offset in tail.rev() {
            shift(offset)?;
        }
    }
    for (i, value) in inserted.enumerate() {
        if !receiver.set_index(start + i, value) {
            return Err(read_only());
        }
    }
    if !receiver.set_str("length", JSValue::from_number(new_length as f64)) {
        return Err(read_only());
    }
    Ok(removed)
}

fn array_concat(vm: &mut crate::vm::VM, args: Vec<JSValue>) -> crate::error::JSResult<JSValue> {
    let object = receiver(&args, "concat")?;
    let mut values: Vec<_> = (0..length(&object))
        .map(|index| object.borrow().get_index(index))
        .collect();
    for value in args.into_iter().skip(1) {
        if value.is_object() {
            let array = value.as_object().unwrap();
            if array.borrow().is_array() {
                for index in 0..length(&array) {
                    values.push(array.borrow().get_index(index));
                }
            } else {
                values.push(value);
            }
        } else {
            values.push(value);
        }
    }
    Ok(vm.array_from_values(values))
}

fn array_for_each(vm: &mut crate::vm::VM, args: Vec<JSValue>) -> crate::error::JSResult<JSValue> {
    let object = receiver(&args, "forEach")?;
    let callback = args.get(1).cloned().unwrap_or(JSValue::undefined());
    require_callback("Array.prototype.forEach", &callback)?;
    let this_arg = args.get(2).cloned().unwrap_or(JSValue::undefined());
    let array = JSValue::from_object(Rc::clone(&object));
    for index in 0..length(&object) {
        if !object.borrow().has_index(index) {
            continue;
        }
        let value = object.borrow().get_index(index);
        vm.call(
            callback.clone(),
            this_arg.clone(),
            vec![value, JSValue::from_number(index as f64), array.clone()],
        )?;
    }
    Ok(JSValue::undefined())
}

fn array_map(vm: &mut crate::vm::VM, args: Vec<JSValue>) -> crate::error::JSResult<JSValue> {
    let object = receiver(&args, "map")?;
    let callback = args.get(1).cloned().unwrap_or(JSValue::undefined());
    require_callback("Array.prototype.map", &callback)?;
    let this_arg = args.get(2).cloned().unwrap_or(JSValue::undefined());
    let array = JSValue::from_object(Rc::clone(&object));
    let length = length(&object);
    let result = array_with_length(vm, length)?;
    let mapped = result.as_object().unwrap();
    for index in 0..length {
        if object.borrow().has_index(index) {
            let value = object.borrow().get_index(index);
            let value = vm.call(
                callback.clone(),
                this_arg.clone(),
                vec![value, JSValue::from_number(index as f64), array.clone()],
            )?;
            mapped.borrow_mut().set_index(index, value);
        }
    }
    Ok(result)
}

fn array_filter(vm: &mut crate::vm::VM, args: Vec<JSValue>) -> crate::error::JSResult<JSValue> {
    let object = receiver(&args, "filter")?;
    let callback = args.get(1).cloned().unwrap_or(JSValue::undefined());
    require_callback("Array.prototype.filter", &callback)?;
    let this_arg = args.get(2).cloned().unwrap_or(JSValue::undefined());
    let array = JSValue::from_object(Rc::clone(&object));
    let mut values = Vec::new();
    for index in 0..length(&object) {
        if !object.borrow().has_index(index) {
            continue;
        }
        let value = object.borrow().get_index(index);
        if vm
            .call(
                callback.clone(),
                this_arg.clone(),
                vec![
                    value.clone(),
                    JSValue::from_number(index as f64),
                    array.clone(),
                ],
            )?
            .to_boolean()
        {
            values.push(value);
        }
    }
    Ok(vm.array_from_values(values))
}

fn array_some(vm: &mut crate::vm::VM, args: Vec<JSValue>) -> crate::error::JSResult<JSValue> {
    let object = receiver(&args, "some")?;
    let callback = args.get(1).cloned().unwrap_or(JSValue::undefined());
    require_callback("Array.prototype.some", &callback)?;
    let this_arg = args.get(2).cloned().unwrap_or(JSValue::undefined());
    let array = JSValue::from_object(Rc::clone(&object));
    for index in 0..length(&object) {
        if !object.borrow().has_index(index) {
            continue;
        }
        let value = object.borrow().get_index(index);
        if vm
            .call(
                callback.clone(),
                this_arg.clone(),
                vec![value, JSValue::from_number(index as f64), array.clone()],
            )?
            .to_boolean()
        {
            return Ok(JSValue::from_bool(true));
        }
    }
    Ok(JSValue::from_bool(false))
}

fn array_every(vm: &mut crate::vm::VM, args: Vec<JSValue>) -> crate::error::JSResult<JSValue> {
    let object = receiver(&args, "every")?;
    let callback = args.get(1).cloned().unwrap_or(JSValue::undefined());
    require_callback("Array.prototype.every", &callback)?;
    let this_arg = args.get(2).cloned().unwrap_or(JSValue::undefined());
    let array = JSValue::from_object(Rc::clone(&object));
    for index in 0..length(&object) {
        if !object.borrow().has_index(index) {
            continue;
        }
        let value = object.borrow().get_index(index);
        if !vm
            .call(
                callback.clone(),
                this_arg.clone(),
                vec![value, JSValue::from_number(index as f64), array.clone()],
            )?
            .to_boolean()
        {
            return Ok(JSValue::from_bool(false));
        }
    }
    Ok(JSValue::from_bool(true))
}

fn array_reduce(vm: &mut crate::vm::VM, args: Vec<JSValue>) -> crate::error::JSResult<JSValue> {
    let object = receiver(&args, "reduce")?;
    let callback = args.get(1).cloned().unwrap_or(JSValue::undefined());
    require_callback("Array.prototype.reduce", &callback)?;
    let array = JSValue::from_object(Rc::clone(&object));
    let length = length(&object);
    let mut index = 0;
    let mut accumulator = if let Some(initial) = args.get(2) {
        initial.clone()
    } else {
        loop {
            if index >= length {
                return Err(crate::error::JSError::TypeError(
                    "Reduce of empty array with no initial value".to_string(),
                ));
            }
            if object.borrow().has_index(index) {
                let value = object.borrow().get_index(index);
                index += 1;
                break value;
            }
            index += 1;
        }
    };
    while index < length {
        if object.borrow().has_index(index) {
            let value = object.borrow().get_index(index);
            accumulator = vm.call(
                callback.clone(),
                JSValue::undefined(),
                vec![
                    accumulator,
                    value,
                    JSValue::from_number(index as f64),
                    array.clone(),
                ],
            )?;
        }
        index += 1;
    }
    Ok(accumulator)
}

fn array_reduce_right(
    vm: &mut crate::vm::VM,
    args: Vec<JSValue>,
) -> crate::error::JSResult<JSValue> {
    let object = receiver(&args, "reduceRight")?;
    let callback = args.get(1).cloned().unwrap_or(JSValue::undefined());
    require_callback("Array.prototype.reduceRight", &callback)?;
    let array = JSValue::from_object(Rc::clone(&object));
    let mut index = length(&object) as isize - 1;
    let mut accumulator = if let Some(initial) = args.get(2) {
        initial.clone()
    } else {
        loop {
            if index < 0 {
                return Err(crate::error::JSError::TypeError(
                    "Reduce of empty array with no initial value".to_string(),
                ));
            }
            if object.borrow().has_index(index as usize) {
                let value = object.borrow().get_index(index as usize);
                index -= 1;
                break value;
            }
            index -= 1;
        }
    };
    while index >= 0 {
        if object.borrow().has_index(index as usize) {
            let value = object.borrow().get_index(index as usize);
            accumulator = vm.call(
                callback.clone(),
                JSValue::undefined(),
                vec![
                    accumulator,
                    value,
                    JSValue::from_number(index as f64),
                    array.clone(),
                ],
            )?;
        }
        index -= 1;
    }
    Ok(accumulator)
}

fn require_callback(name: &str, callback: &JSValue) -> crate::error::JSResult<()> {
    let kind = callback.clone().kind();
    if kind == JsValueKind::Undefined || kind == JsValueKind::Null {
        Err(crate::error::JSError::TypeError(format!(
            "{name}: callback is not callable (found {})",
            callback.type_of()
        )))
    } else {
        Ok(())
    }
}

fn array_index_of(_vm: &mut crate::vm::VM, args: Vec<JSValue>) -> crate::error::JSResult<JSValue> {
    let object = receiver(&args, "indexOf")?;
    let needle = args.get(1).cloned().unwrap_or(JSValue::undefined());
    let start = normalized_index(args.get(2), length(&object), 0);
    for index in start..length(&object) {
        if object.borrow().get_index(index).strict_equals(&needle) {
            return Ok(JSValue::from_number(index as f64));
        }
    }
    Ok(JSValue::from_number(-1.0))
}

fn array_includes(_vm: &mut crate::vm::VM, args: Vec<JSValue>) -> crate::error::JSResult<JSValue> {
    let object = receiver(&args, "includes")?;
    let needle = args.get(1).cloned().unwrap_or(JSValue::undefined());
    let start = normalized_index(args.get(2), length(&object), 0);
    for index in start..length(&object) {
        let value = object.borrow().get_index(index);
        let both_nan = value.clone().as_number().is_some_and(|a| {
            needle
                .clone()
                .as_number()
                .is_some_and(|b| a.is_nan() && b.is_nan())
        });
        if both_nan || value.strict_equals(&needle) {
            return Ok(JSValue::from_bool(true));
        }
    }
    Ok(JSValue::from_bool(false))
}

fn array_join(vm: &mut crate::vm::VM, args: Vec<JSValue>) -> crate::error::JSResult<JSValue> {
    let object = receiver(&args, "join")?;
    let separator = match args.get(1) {
        Some(value) if value.clone().kind() != JsValueKind::Undefined => {
            vm.to_string_value(value.clone())?
        }
        _ => ",".to_string(),
    };
    let mut parts = Vec::with_capacity(length(&object));
    for index in 0..length(&object) {
        let value = object.borrow().get_index(index);
        parts.push(match value.clone().kind() {
            JsValueKind::Null | JsValueKind::Undefined => String::new(),
            _ => vm.to_string_value(value)?,
        });
    }
    let values = parts.join(&separator);
    Ok(JSValue::from_str(&values))
}

fn array_to_string(vm: &mut crate::vm::VM, args: Vec<JSValue>) -> crate::error::JSResult<JSValue> {
    let receiver = args.first().cloned().unwrap_or(JSValue::undefined());
    let join = vm.resolve_method_property(&receiver, "join")?;
    if vm.is_callable(&join) {
        vm.call(join, receiver, Vec::new())
    } else {
        crate::builtins::object::object_to_string(vm, vec![receiver])
    }
}

fn array_sort(vm: &mut crate::vm::VM, args: Vec<JSValue>) -> crate::error::JSResult<JSValue> {
    let array = receiver(&args, "sort")?;
    let comparator = args.get(1).cloned().filter(|value| {
        let kind = value.clone().kind();
        kind != JsValueKind::Undefined && kind != JsValueKind::Null
    });
    let mut values = (0..length(&array))
        .map(|index| array.borrow().get_index(index))
        .collect::<Vec<_>>();
    let mut merged = vec![JSValue::undefined(); values.len()];
    let mut width = 1;
    while width < values.len() {
        for start in (0..values.len()).step_by(width.saturating_mul(2)) {
            let middle = start.saturating_add(width).min(values.len());
            let end = start
                .saturating_add(width.saturating_mul(2))
                .min(values.len());
            let (mut left, mut right) = (start, middle);
            for output in &mut merged[start..end] {
                let take_left = if left >= middle {
                    false
                } else if right >= end {
                    true
                } else {
                    array_sort_compare(vm, comparator.as_ref(), &values[left], &values[right])?
                        <= 0.0
                };
                if take_left {
                    *output = values[left].clone();
                    left += 1;
                } else {
                    *output = values[right].clone();
                    right += 1;
                }
            }
        }
        std::mem::swap(&mut values, &mut merged);
        width = width.saturating_mul(2);
    }
    for (index, value) in values.into_iter().enumerate() {
        array.borrow_mut().set_index(index, value);
    }
    Ok(JSValue::from_object(array))
}

fn array_sort_compare(
    vm: &mut crate::vm::VM,
    comparator: Option<&JSValue>,
    left: &JSValue,
    right: &JSValue,
) -> crate::error::JSResult<f64> {
    if left.clone().kind() == JsValueKind::Undefined
        && right.clone().kind() == JsValueKind::Undefined
    {
        return Ok(0.0);
    }
    if left.clone().kind() == JsValueKind::Undefined {
        return Ok(1.0);
    }
    if right.clone().kind() == JsValueKind::Undefined {
        return Ok(-1.0);
    }
    if let Some(comparator) = comparator {
        let ordering = vm
            .call(
                comparator.clone(),
                JSValue::undefined(),
                vec![left.clone(), right.clone()],
            )?
            .to_number();
        return Ok(if ordering.is_nan() { 0.0 } else { ordering });
    }
    Ok(
        match vm
            .to_string_value(left.clone())?
            .cmp(&vm.to_string_value(right.clone())?)
        {
            std::cmp::Ordering::Less => -1.0,
            std::cmp::Ordering::Equal => 0.0,
            std::cmp::Ordering::Greater => 1.0,
        },
    )
}

fn array_find(vm: &mut crate::vm::VM, args: Vec<JSValue>) -> crate::error::JSResult<JSValue> {
    let array = receiver(&args, "find")?;
    let callback = args.get(1).cloned().unwrap_or(JSValue::undefined());
    let array_value = JSValue::from_object(Rc::clone(&array));
    for index in 0..length(&array) {
        let value = array.borrow().get_index(index);
        if vm
            .call(
                callback.clone(),
                JSValue::undefined(),
                vec![
                    value.clone(),
                    JSValue::from_number(index as f64),
                    array_value.clone(),
                ],
            )?
            .to_boolean()
        {
            return Ok(value);
        }
    }
    Ok(JSValue::undefined())
}

fn array_find_index(vm: &mut crate::vm::VM, args: Vec<JSValue>) -> crate::error::JSResult<JSValue> {
    let array = receiver(&args, "findIndex")?;
    let callback = args.get(1).cloned().unwrap_or(JSValue::undefined());
    let array_value = JSValue::from_object(Rc::clone(&array));
    for index in 0..length(&array) {
        let value = array.borrow().get_index(index);
        if vm
            .call(
                callback.clone(),
                JSValue::undefined(),
                vec![
                    value,
                    JSValue::from_number(index as f64),
                    array_value.clone(),
                ],
            )?
            .to_boolean()
        {
            return Ok(JSValue::from_number(index as f64));
        }
    }
    Ok(JSValue::from_number(-1.0))
}

fn relative_index(value: Option<&JSValue>, default: isize, length: isize) -> isize {
    let Some(value) = value else {
        return default;
    };
    if value.is_undefined() {
        return default;
    }
    let value = value.to_number();
    if value.is_nan() {
        return 0;
    }
    let value = value.trunc() as isize;
    if value < 0 {
        (length + value).max(0)
    } else {
        value.min(length)
    }
}

fn array_fill(_vm: &mut crate::vm::VM, args: Vec<JSValue>) -> crate::error::JSResult<JSValue> {
    let array = receiver(&args, "fill")?;
    let value = args.get(1).cloned().unwrap_or(JSValue::undefined());
    let length = length(&array) as isize;
    let start = relative_index(args.get(2), 0, length);
    let end = relative_index(args.get(3), length, length);
    for index in start..end {
        array.borrow_mut().set_index(index as usize, value.clone());
    }
    Ok(JSValue::from_object(array))
}

fn array_copy_within(
    _vm: &mut crate::vm::VM,
    args: Vec<JSValue>,
) -> crate::error::JSResult<JSValue> {
    let array = receiver(&args, "copyWithin")?;
    let length = length(&array) as isize;
    let target = relative_index(args.get(1), 0, length);
    let start = relative_index(args.get(2), 0, length);
    let end = relative_index(args.get(3), length, length);
    let count = (end - start).min(length - target).max(0);
    let values: Vec<JSValue> = (0..count)
        .map(|offset| array.borrow().get_index((start + offset) as usize))
        .collect();
    for (offset, value) in values.into_iter().enumerate() {
        array
            .borrow_mut()
            .set_index((target + offset as isize) as usize, value);
    }
    Ok(JSValue::from_object(array))
}

fn array_find_last(vm: &mut crate::vm::VM, args: Vec<JSValue>) -> crate::error::JSResult<JSValue> {
    let array = receiver(&args, "findLast")?;
    let callback = args.get(1).cloned().unwrap_or(JSValue::undefined());
    let array_value = JSValue::from_object(Rc::clone(&array));
    for index in (0..length(&array)).rev() {
        let value = array.borrow().get_index(index);
        if vm
            .call(
                callback.clone(),
                JSValue::undefined(),
                vec![
                    value.clone(),
                    JSValue::from_number(index as f64),
                    array_value.clone(),
                ],
            )?
            .to_boolean()
        {
            return Ok(value);
        }
    }
    Ok(JSValue::undefined())
}

fn array_find_last_index(
    vm: &mut crate::vm::VM,
    args: Vec<JSValue>,
) -> crate::error::JSResult<JSValue> {
    let array = receiver(&args, "findLastIndex")?;
    let callback = args.get(1).cloned().unwrap_or(JSValue::undefined());
    let array_value = JSValue::from_object(Rc::clone(&array));
    for index in (0..length(&array)).rev() {
        let value = array.borrow().get_index(index);
        if vm
            .call(
                callback.clone(),
                JSValue::undefined(),
                vec![
                    value,
                    JSValue::from_number(index as f64),
                    array_value.clone(),
                ],
            )?
            .to_boolean()
        {
            return Ok(JSValue::from_number(index as f64));
        }
    }
    Ok(JSValue::from_number(-1.0))
}

fn flatten_values(value: JSValue, depth: usize, output: &mut Vec<JSValue>) {
    if depth > 0 && value.is_object() {
        let object = value.as_object().unwrap();
        if object.borrow().is_array() {
            for index in 0..length(&object) {
                flatten_values(object.borrow().get_index(index), depth - 1, output);
            }
            return;
        }
    }
    output.push(value);
}

fn array_flat(vm: &mut crate::vm::VM, args: Vec<JSValue>) -> crate::error::JSResult<JSValue> {
    let array = receiver(&args, "flat")?;
    let depth = args.get(1).map(JSValue::to_number).unwrap_or(1.0).max(0.0) as usize;
    let mut values = Vec::new();
    for index in 0..length(&array) {
        flatten_values(array.borrow().get_index(index), depth, &mut values);
    }
    Ok(vm.array_from_values(values))
}

fn array_flat_map(vm: &mut crate::vm::VM, args: Vec<JSValue>) -> crate::error::JSResult<JSValue> {
    let array = receiver(&args, "flatMap")?;
    let callback = args.get(1).cloned().unwrap_or(JSValue::undefined());
    let this_arg = args.get(2).cloned().unwrap_or(JSValue::undefined());
    let array_value = JSValue::from_object(Rc::clone(&array));
    let mut values = Vec::new();
    for index in 0..length(&array) {
        let value = array.borrow().get_index(index);
        let mapped = vm.call(
            callback.clone(),
            this_arg.clone(),
            vec![
                value,
                JSValue::from_number(index as f64),
                array_value.clone(),
            ],
        )?;
        flatten_values(mapped, 1, &mut values);
    }
    Ok(vm.array_from_values(values))
}

fn array_reverse(_vm: &mut crate::vm::VM, args: Vec<JSValue>) -> crate::error::JSResult<JSValue> {
    let array = receiver(&args, "reverse")?;
    let length = length(&array);
    for index in 0..length / 2 {
        let opposite = length - index - 1;
        let left = array.borrow().get_index(index);
        let right = array.borrow().get_index(opposite);
        array.borrow_mut().set_index(index, right);
        array.borrow_mut().set_index(opposite, left);
    }
    Ok(JSValue::from_object(array))
}

fn array_at(_vm: &mut crate::vm::VM, args: Vec<JSValue>) -> crate::error::JSResult<JSValue> {
    let array = receiver(&args, "at")?;
    let length = length(&array) as isize;
    let requested = args.get(1).map(JSValue::to_number).unwrap_or(0.0) as isize;
    let index = if requested < 0 {
        length + requested
    } else {
        requested
    };
    if index < 0 || index >= length {
        Ok(JSValue::undefined())
    } else {
        Ok(array.borrow().get_index(index as usize))
    }
}

fn array_is_array(_vm: &mut crate::vm::VM, args: Vec<JSValue>) -> crate::error::JSResult<JSValue> {
    let value = if args.len() > 1 {
        args.get(1)
    } else {
        args.first()
    };
    let is_array = value.is_some_and(|v| v.as_object().is_some_and(|obj| obj.borrow().is_array()));
    Ok(JSValue::from_bool(is_array))
}

fn array_from(vm: &mut crate::vm::VM, args: Vec<JSValue>) -> crate::error::JSResult<JSValue> {
    let source = args.get(1).cloned().unwrap_or(JSValue::undefined());
    if source.is_null() || source.is_undefined() {
        return Err(crate::error::JSError::TypeError(
            "Array.from requires an array-like or iterable value".to_string(),
        ));
    }
    let mapper = args
        .get(2)
        .cloned()
        .filter(|value| !value.is_undefined() && !value.is_null());
    let mapper_this = args.get(3).cloned().unwrap_or(JSValue::undefined());

    let mut values = if source.is_string() {
        source
            .as_string()
            .unwrap()
            .chars()
            .map(JSValue::from_char)
            .collect::<Vec<_>>()
    } else if source.is_object() {
        let object = source.as_object().unwrap();
        let length = object.borrow().get("length").to_number();
        if length.is_finite() && length >= 0.0 {
            (0..length.floor() as usize)
                .map(|index| object.borrow().get_index(index))
                .collect()
        } else {
            let iterator_method = object.borrow().get("@@iterator");
            if iterator_method.is_undefined() || iterator_method.is_null() {
                Vec::new()
            } else {
                let iterator = vm
                    .call(iterator_method, source.clone(), Vec::new())
                    .map_err(|error| {
                        crate::error::JSError::TypeError(format!(
                            "Array.from iterator method failed: {error}"
                        ))
                    })?;
                let Some(iterator_object) = iterator.as_object() else {
                    return Err(crate::error::JSError::TypeError(
                        "Array.from iterator must return an object".to_string(),
                    ));
                };
                let next = iterator_object.borrow().get("next");
                let mut output = Vec::new();
                loop {
                    let result = vm
                        .call(next.clone(), iterator.clone(), Vec::new())
                        .map_err(|error| {
                            crate::error::JSError::TypeError(format!(
                                "Array.from iterator next failed: {error}"
                            ))
                        })?;
                    let Some(result) = result.as_object() else {
                        return Err(crate::error::JSError::TypeError(
                            "Array.from iterator result must be an object".to_string(),
                        ));
                    };
                    if result.borrow().get("done").to_boolean() {
                        break;
                    }
                    output.push(result.borrow().get("value"));
                }
                output
            }
        }
    } else {
        Vec::new()
    };

    if let Some(mapper) = mapper {
        for (index, value) in values.iter_mut().enumerate() {
            *value = vm
                .call(
                    mapper.clone(),
                    mapper_this.clone(),
                    vec![value.clone(), JSValue::from_number(index as f64)],
                )
                .map_err(|error| {
                    crate::error::JSError::TypeError(format!(
                        "Array.from mapping callback failed: {error}"
                    ))
                })?;
        }
    }
    Ok(vm.array_from_values(values))
}

fn array_constructor(
    vm: &mut crate::vm::VM,
    args: Vec<JSValue>,
) -> crate::error::JSResult<JSValue> {
    let this_proto = if !vm.current_new_target().is_undefined() {
        args.first()
            .and_then(|value| value.as_object())
            .and_then(|object| object.borrow().get_prototype())
    } else {
        None
    };
    let values: Vec<_> = args.into_iter().skip(1).collect();
    let array = if values.len() == 1 && values[0].is_number() {
        let length = values[0].as_number().unwrap();
        if (0.0..=u32::MAX as f64).contains(&length) && length.fract() == 0.0 {
            array_with_length(vm, length as usize)?
        } else {
            return Err(crate::error::JSError::RangeError(
                "Invalid array length".to_string(),
            ));
        }
    } else {
        vm.array_from_values(values)
    };
    if let Some(proto) = this_proto
        && let Some(object) = array.as_object()
    {
        object.borrow_mut().set_prototype(Some(proto));
    }
    Ok(array)
}

pub fn install(global: &Rc<RefCell<JSObject>>) {
    // Array コンストラクタオブジェクト（最小実装）
    let mut array_ctor = JSObject::new();

    // Array.prototype オブジェクト
    let mut proto = JSObject::new();

    define_method(&mut proto, "push", array_push);
    define_method(&mut proto, "pop", array_pop);
    define_method(&mut proto, "shift", array_shift);
    define_method(&mut proto, "unshift", array_unshift);
    define_method(&mut proto, "slice", array_slice);
    define_method(&mut proto, "splice", array_splice);
    define_method(&mut proto, "concat", array_concat);
    define_method(&mut proto, "forEach", array_for_each);
    define_method(&mut proto, "map", array_map);
    define_method(&mut proto, "filter", array_filter);
    define_method(&mut proto, "some", array_some);
    define_method(&mut proto, "every", array_every);
    define_method(&mut proto, "reduce", array_reduce);
    define_method(&mut proto, "reduceRight", array_reduce_right);
    define_method(&mut proto, "indexOf", array_index_of);
    define_method(&mut proto, "includes", array_includes);
    define_method(&mut proto, "join", array_join);
    define_method(&mut proto, "toString", array_to_string);
    define_method(&mut proto, "sort", array_sort);
    define_method(&mut proto, "find", array_find);
    define_method(&mut proto, "findIndex", array_find_index);
    define_method(&mut proto, "findLast", array_find_last);
    define_method(&mut proto, "findLastIndex", array_find_last_index);
    define_method(&mut proto, "fill", array_fill);
    define_method(&mut proto, "copyWithin", array_copy_within);
    define_method(&mut proto, "flat", array_flat);
    define_method(&mut proto, "flatMap", array_flat_map);
    define_method(&mut proto, "reverse", array_reverse);
    define_method(&mut proto, "at", array_at);
    define_method(&mut proto, "entries", array_entries);
    define_method(&mut proto, "keys", array_keys);
    define_method(&mut proto, "values", array_values);
    define_method(&mut proto, "@@iterator", array_values);

    array_ctor.set(
        "prototype".to_string(),
        JSValue::from_object(Rc::new(RefCell::new(proto))),
    );
    array_ctor.set(
        "isArray".to_string(),
        JSValue::from_native_function(array_is_array),
    );
    array_ctor.set(
        "from".to_string(),
        JSValue::from_native_function(array_from),
    );
    array_ctor.set(
        "__call__".to_string(),
        JSValue::from_native_function(array_constructor),
    );
    array_ctor.set(
        "__construct__".to_string(),
        JSValue::from_native_function(array_constructor),
    );

    global.borrow_mut().set(
        "Array".to_string(),
        JSValue::from_object(Rc::new(RefCell::new(array_ctor))),
    );
}
