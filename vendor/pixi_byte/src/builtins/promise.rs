//! Minimal ECMAScript Promise implementation backed by the VM job queue.

use std::cell::RefCell;
use std::rc::Rc;

use crate::error::{JSError, JSResult};
use crate::value::jsobject::JSObject;
use crate::value::jsvalue::BoundFunctionData;
use crate::value::{JSValue, Property};
use crate::vm::VM;

const STATE: &str = "__promise_state";
const RESULT: &str = "__promise_result";
const REACTION_COUNT: &str = "__promise_reaction_count";

fn is_callable(value: &JSValue) -> bool {
    value.is_callable()
}

fn new_promise(vm: &VM) -> Rc<RefCell<JSObject>> {
    let prototype = vm
        .global_object
        .borrow()
        .get("Promise")
        .as_object()
        .and_then(|constructor| {
            let proto = constructor.borrow().get("prototype");
            proto.as_object()
        });
    crate::census::promise_created();
    if crate::census::attribution_enabled() {
        let site = vm.attribution_site();
        crate::census::note("promise", &site);
    }
    let mut promise = JSObject::with_prototype(prototype);
    promise.set(
        STATE.to_string(),
        JSValue::from_string("pending".to_string()),
    );
    promise.set(RESULT.to_string(), JSValue::undefined());
    promise.set(REACTION_COUNT.to_string(), JSValue::from_number(0.0));
    Rc::new(RefCell::new(promise))
}

fn bound_settler(
    function: fn(&mut VM, Vec<JSValue>) -> JSResult<JSValue>,
    promise: &Rc<RefCell<JSObject>>,
) -> JSValue {
    JSValue::from_bound_function(BoundFunctionData::new(
        JSValue::from_native_function(function),
        JSValue::from_object(Rc::clone(promise)),
        Vec::new(),
    ))
}

fn promise_constructor(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let executor = args.get(1).cloned().unwrap_or(JSValue::undefined());
    if !is_callable(&executor) {
        return Err(JSError::TypeError(
            "Promise executor must be callable".to_string(),
        ));
    }

    let promise = new_promise(vm);
    let resolve = bound_settler(promise_resolve, &promise);
    let reject = bound_settler(promise_reject, &promise);
    if let Err(err) = vm.call(executor, JSValue::undefined(), vec![resolve, reject]) {
        let reason = crate::builtins::error_object::js_value_from_error(vm, err);
        settle_promise(vm, &promise, true, reason);
    }
    Ok(JSValue::from_object(promise))
}

fn promise_resolve(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let promise = promise_receiver(args.first())?;
    let value = args.get(1).cloned().unwrap_or(JSValue::undefined());
    resolve_promise(vm, &promise, value);
    Ok(JSValue::undefined())
}

fn promise_reject(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let promise = promise_receiver(args.first())?;
    let reason = args.get(1).cloned().unwrap_or(JSValue::undefined());
    settle_promise(vm, &promise, true, reason);
    Ok(JSValue::undefined())
}

pub(crate) fn promise_resolve_static(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let value = args.get(1).cloned().unwrap_or(JSValue::undefined());
    if let Some(object) = value.as_object()
        && object.borrow().has_own_property(STATE)
    {
        return Ok(value);
    }

    let promise = new_promise(vm);
    resolve_promise(vm, &promise, value);
    Ok(JSValue::from_object(promise))
}

fn promise_reject_static(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let reason = args.get(1).cloned().unwrap_or(JSValue::undefined());
    let promise = new_promise(vm);
    settle_promise(vm, &promise, true, reason);
    Ok(JSValue::from_object(promise))
}

fn promise_all(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let values = args.get(1).and_then(|v| v.as_object()).ok_or_else(|| {
        JSError::TypeError("Promise.all expects an array-like object".to_string())
    })?;
    let length = values.borrow().get("length").to_number() as usize;
    let result = new_promise(vm);
    if length == 0 {
        let values = vm.array_from_values(Vec::new());
        resolve_promise(vm, &result, values);
        return Ok(JSValue::from_object(result));
    }

    let mut tracker = JSObject::new();
    tracker.set("remaining".to_string(), JSValue::from_number(length as f64));
    tracker.set(
        "result".to_string(),
        JSValue::from_object(Rc::clone(&result)),
    );
    tracker.set(
        "values".to_string(),
        vm.array_from_values(vec![JSValue::undefined(); length]),
    );
    let tracker = Rc::new(RefCell::new(tracker));

    for index in 0..length {
        let value = values.borrow().get_index(index);
        let promise = promise_resolve_static(vm, vec![JSValue::undefined(), value])?;
        let on_fulfilled = JSValue::from_bound_function(BoundFunctionData::new(
            JSValue::from_native_function(promise_all_fulfill),
            JSValue::from_object(Rc::clone(&tracker)),
            vec![JSValue::from_number(index as f64)],
        ));
        let on_rejected = bound_settler(promise_reject, &result);
        let _ = promise_then(vm, vec![promise, on_fulfilled, on_rejected])?;
    }

    Ok(JSValue::from_object(result))
}

fn promise_all_fulfill(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let tracker = args
        .first()
        .and_then(|v| v.as_object())
        .ok_or_else(|| JSError::TypeError("invalid Promise.all tracker".to_string()))?;
    let index = args.get(1).map(JSValue::to_number).unwrap_or(0.0) as usize;
    let value = args.get(2).cloned().unwrap_or(JSValue::undefined());
    let values = tracker.borrow().get("values");
    if let Some(values_object) = values.as_object() {
        values_object.borrow_mut().set_index(index, value);
    }

    let remaining = tracker.borrow().get("remaining").to_number() as usize - 1;
    tracker.borrow_mut().set(
        "remaining".to_string(),
        JSValue::from_number(remaining as f64),
    );
    if remaining == 0 {
        let result = tracker.borrow().get("result");
        if let Some(result_object) = result.as_object() {
            resolve_promise(vm, &result_object, values);
        }
    }
    Ok(JSValue::undefined())
}

/// `Promise.race(iterable)` — settles the result with whichever input settles
/// first (fulfilment or rejection).
fn promise_race(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let values = args.get(1).and_then(|v| v.as_object()).ok_or_else(|| {
        JSError::TypeError("Promise.race expects an array-like object".to_string())
    })?;
    let length = values.borrow().get("length").to_number() as usize;
    let result = new_promise(vm);
    if length == 0 {
        return Ok(JSValue::from_object(result));
    }
    let mut tracker = JSObject::new();
    tracker.set("settled".to_string(), JSValue::from_bool(false));
    tracker.set(
        "result".to_string(),
        JSValue::from_object(Rc::clone(&result)),
    );
    let tracker = Rc::new(RefCell::new(tracker));

    for index in 0..length {
        let value = values.borrow().get_index(index);
        let promise = promise_resolve_static(vm, vec![JSValue::undefined(), value])?;
        let on_fulfilled = JSValue::from_bound_function(BoundFunctionData::new(
            JSValue::from_native_function(promise_race_settle),
            JSValue::from_object(Rc::clone(&tracker)),
            vec![JSValue::from_string("fulfilled".to_string())],
        ));
        let on_rejected = JSValue::from_bound_function(BoundFunctionData::new(
            JSValue::from_native_function(promise_race_settle),
            JSValue::from_object(Rc::clone(&tracker)),
            vec![JSValue::from_string("rejected".to_string())],
        ));
        let _ = promise_then(vm, vec![promise, on_fulfilled, on_rejected])?;
    }
    Ok(JSValue::from_object(result))
}

fn promise_race_settle(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let tracker = args
        .first()
        .and_then(|v| v.as_object())
        .ok_or_else(|| JSError::TypeError("invalid Promise.race tracker".to_string()))?;
    if tracker.borrow().get("settled").as_boolean() == Some(true) {
        return Ok(JSValue::undefined());
    }
    tracker
        .borrow_mut()
        .set("settled".to_string(), JSValue::from_bool(true));
    let mode = args.get(1).map(JSValue::to_string).unwrap_or_default();
    let value = args.get(2).cloned().unwrap_or(JSValue::undefined());
    let result = tracker.borrow().get("result");
    if let Some(result_object) = result.as_object() {
        if mode == "rejected" {
            settle_promise(vm, &result_object, true, value);
        } else {
            resolve_promise(vm, &result_object, value);
        }
    }
    Ok(JSValue::undefined())
}

/// `Promise.allSettled(iterable)` — waits for every input and reports each
/// outcome as `{ status, value | reason }` without rejecting early.
fn promise_all_settled(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let values = args.get(1).and_then(|v| v.as_object()).ok_or_else(|| {
        JSError::TypeError("Promise.allSettled expects an array-like object".to_string())
    })?;
    let length = values.borrow().get("length").to_number() as usize;
    let result = new_promise(vm);
    if length == 0 {
        let values = vm.array_from_values(Vec::new());
        resolve_promise(vm, &result, values);
        return Ok(JSValue::from_object(result));
    }
    let mut tracker = JSObject::new();
    tracker.set("remaining".to_string(), JSValue::from_number(length as f64));
    tracker.set(
        "result".to_string(),
        JSValue::from_object(Rc::clone(&result)),
    );
    tracker.set(
        "values".to_string(),
        vm.array_from_values(vec![JSValue::undefined(); length]),
    );
    let tracker = Rc::new(RefCell::new(tracker));

    for index in 0..length {
        let value = values.borrow().get_index(index);
        let promise = promise_resolve_static(vm, vec![JSValue::undefined(), value])?;
        let bind = |mode: &str| {
            JSValue::from_bound_function(BoundFunctionData::new(
                JSValue::from_native_function(promise_all_settled_reaction),
                JSValue::from_object(Rc::clone(&tracker)),
                vec![
                    JSValue::from_number(index as f64),
                    JSValue::from_string(mode.to_string()),
                ],
            ))
        };
        let on_fulfilled = bind("fulfilled");
        let on_rejected = bind("rejected");
        let _ = promise_then(vm, vec![promise, on_fulfilled, on_rejected])?;
    }
    Ok(JSValue::from_object(result))
}

fn promise_all_settled_reaction(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let tracker = args
        .first()
        .and_then(|v| v.as_object())
        .ok_or_else(|| JSError::TypeError("invalid Promise.allSettled tracker".to_string()))?;
    let index = args.get(1).map(JSValue::to_number).unwrap_or(0.0) as usize;
    let mode = args.get(2).map(JSValue::to_string).unwrap_or_default();
    let value = args.get(3).cloned().unwrap_or(JSValue::undefined());

    let mut entry = JSObject::new();
    entry.define_property(
        "status".to_string(),
        Property::read_only(JSValue::from_string(mode.clone())),
    );
    if mode == "rejected" {
        entry.set("reason".to_string(), value);
    } else {
        entry.set("value".to_string(), value);
    }

    let values = tracker.borrow().get("values");
    if let Some(values_object) = values.as_object() {
        values_object
            .borrow_mut()
            .set_index(index, JSValue::from_object(Rc::new(RefCell::new(entry))));
    }
    let remaining = tracker.borrow().get("remaining").to_number() as usize - 1;
    tracker.borrow_mut().set(
        "remaining".to_string(),
        JSValue::from_number(remaining as f64),
    );
    if remaining == 0 {
        let result = tracker.borrow().get("result");
        if let Some(result_object) = result.as_object() {
            resolve_promise(vm, &result_object, values);
        }
    }
    Ok(JSValue::undefined())
}

/// `Promise.any(iterable)` — resolves with the first fulfilled input; rejects
/// with an `AggregateError` once every input has rejected.
fn promise_any(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let values = args.get(1).and_then(|v| v.as_object()).ok_or_else(|| {
        JSError::TypeError("Promise.any expects an array-like object".to_string())
    })?;
    let length = values.borrow().get("length").to_number() as usize;
    let result = new_promise(vm);
    if length == 0 {
        let errors = vm.array_from_values(Vec::new());
        let error = make_aggregate_error(errors);
        settle_promise(vm, &result, true, error);
        return Ok(JSValue::from_object(result));
    }
    let mut tracker = JSObject::new();
    tracker.set("remaining".to_string(), JSValue::from_number(length as f64));
    tracker.set(
        "result".to_string(),
        JSValue::from_object(Rc::clone(&result)),
    );
    tracker.set(
        "errors".to_string(),
        vm.array_from_values(vec![JSValue::undefined(); length]),
    );
    let tracker = Rc::new(RefCell::new(tracker));

    for index in 0..length {
        let value = values.borrow().get_index(index);
        let promise = promise_resolve_static(vm, vec![JSValue::undefined(), value])?;
        let on_rejected = JSValue::from_bound_function(BoundFunctionData::new(
            JSValue::from_native_function(promise_any_rejected),
            JSValue::from_object(Rc::clone(&tracker)),
            vec![JSValue::from_number(index as f64)],
        ));
        let _ = promise_then(
            vm,
            vec![
                promise,
                bound_settler(promise_resolve, &result),
                on_rejected,
            ],
        )?;
    }
    Ok(JSValue::from_object(result))
}

fn promise_any_rejected(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let tracker = args
        .first()
        .and_then(|v| v.as_object())
        .ok_or_else(|| JSError::TypeError("invalid Promise.any tracker".to_string()))?;
    let index = args.get(1).map(JSValue::to_number).unwrap_or(0.0) as usize;
    let value = args.get(2).cloned().unwrap_or(JSValue::undefined());
    let errors = tracker.borrow().get("errors");
    if let Some(errors_object) = errors.as_object() {
        errors_object.borrow_mut().set_index(index, value);
    }
    let remaining = tracker.borrow().get("remaining").to_number() as usize - 1;
    tracker.borrow_mut().set(
        "remaining".to_string(),
        JSValue::from_number(remaining as f64),
    );
    if remaining == 0 {
        let result = tracker.borrow().get("result");
        if let Some(result_object) = result.as_object() {
            settle_promise(vm, &result_object, true, make_aggregate_error(errors));
        }
    }
    Ok(JSValue::undefined())
}

/// Builds an `AggregateError`-shaped object carrying the accumulated `errors`.
fn make_aggregate_error(errors: JSValue) -> JSValue {
    let mut error = JSObject::new();
    error.set(
        "name".to_string(),
        JSValue::from_string("AggregateError".to_string()),
    );
    error.set(
        "message".to_string(),
        JSValue::from_string("All promises were rejected".to_string()),
    );
    error.set("errors".to_string(), errors);
    JSValue::from_object(Rc::new(RefCell::new(error)))
}

/// `Promise.prototype.finally(onFinally)` — waits for `onFinally()` to settle
/// before re-resolving/re-rejecting the child with the original value.
fn promise_finally(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let promise = promise_receiver(args.first())?;
    let on_finally = args.get(1).cloned().unwrap_or(JSValue::undefined());
    let child = new_promise(vm);

    let wrap = |rejected: bool| {
        JSValue::from_bound_function(BoundFunctionData::new(
            JSValue::from_native_function(promise_finally_handler),
            JSValue::from_object(Rc::clone(&child)),
            vec![
                on_finally.clone(),
                JSValue::from_string(if rejected { "rejected" } else { "fulfilled" }.to_string()),
            ],
        ))
    };

    let (state, result) = {
        let promise = promise.borrow();
        (promise.get(STATE).to_string(), promise.get(RESULT))
    };
    if state == "pending" {
        let index = promise.borrow().get(REACTION_COUNT).to_number() as usize;
        crate::census::reaction_registered();
        let mut promise = promise.borrow_mut();
        promise.set(format!("__promise_fulfill_{index}"), wrap(false));
        promise.set(format!("__promise_reject_{index}"), wrap(true));
        promise.set(
            format!("__promise_child_{index}"),
            JSValue::from_object(new_promise(vm)),
        );
        promise.set(
            REACTION_COUNT.to_string(),
            JSValue::from_number((index + 1) as f64),
        );
    } else {
        enqueue_reaction(
            vm,
            new_promise(vm),
            wrap(state == "rejected"),
            result,
            state == "rejected",
        );
    }
    Ok(JSValue::from_object(child))
}

fn promise_finally_handler(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let child = args
        .first()
        .and_then(|v| v.as_object())
        .ok_or_else(|| JSError::TypeError("invalid 'finally' handler".to_string()))?;
    let on_finally = args.get(1).cloned().unwrap_or(JSValue::undefined());
    let rejected = args.get(2).map(JSValue::to_string).unwrap_or_default() == "rejected";
    let carried = args.get(3).cloned().unwrap_or(JSValue::undefined());

    let finally_result = if is_callable(&on_finally) {
        match vm.call(on_finally, JSValue::undefined(), Vec::new()) {
            Ok(value) => value,
            Err(err) => {
                let reason = crate::builtins::error_object::js_value_from_error(vm, err);
                settle_promise(vm, &child, true, reason);
                return Ok(JSValue::undefined());
            }
        }
    } else {
        JSValue::undefined()
    };
    let intermediate = promise_resolve_static(vm, vec![JSValue::undefined(), finally_result])?;
    let mode = if rejected { "rejected" } else { "fulfilled" };
    let carry = JSValue::from_bound_function(BoundFunctionData::new(
        JSValue::from_native_function(promise_finally_carry),
        JSValue::from_object(Rc::clone(&child)),
        vec![JSValue::from_string(mode.to_string()), carried],
    ));
    let reject = bound_settler(promise_reject, &child);
    let _ = promise_then(vm, vec![intermediate, carry, reject])?;
    Ok(JSValue::undefined())
}

fn promise_finally_carry(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let child = args
        .first()
        .and_then(|v| v.as_object())
        .ok_or_else(|| JSError::TypeError("invalid 'finally' handler".to_string()))?;
    let rejected = args.get(1).map(JSValue::to_string).unwrap_or_default() == "rejected";
    let carried = args.get(2).cloned().unwrap_or(JSValue::undefined());
    if rejected {
        settle_promise(vm, &child, true, carried);
    } else {
        resolve_promise(vm, &child, carried);
    }
    Ok(JSValue::undefined())
}

fn promise_then(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let promise = promise_receiver(args.first())?;
    let on_fulfilled = args.get(1).cloned().unwrap_or(JSValue::undefined());
    let on_rejected = args.get(2).cloned().unwrap_or(JSValue::undefined());
    let child = new_promise(vm);

    let (state, result) = {
        let promise = promise.borrow();
        (promise.get(STATE).to_string(), promise.get(RESULT))
    };
    if state == "pending" {
        let index = promise.borrow().get(REACTION_COUNT).to_number() as usize;
        crate::census::reaction_registered();
        let mut promise = promise.borrow_mut();
        promise.set(format!("__promise_fulfill_{index}"), on_fulfilled);
        promise.set(format!("__promise_reject_{index}"), on_rejected);
        promise.set(
            format!("__promise_child_{index}"),
            JSValue::from_object(Rc::clone(&child)),
        );
        promise.set(
            REACTION_COUNT.to_string(),
            JSValue::from_number((index + 1) as f64),
        );
    } else {
        enqueue_reaction(
            vm,
            child.clone(),
            if state == "rejected" {
                on_rejected
            } else {
                on_fulfilled
            },
            result,
            state == "rejected",
        );
    }

    Ok(JSValue::from_object(child))
}

fn promise_catch(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let promise = args.first().cloned().unwrap_or(JSValue::undefined());
    let on_rejected = args.get(1).cloned().unwrap_or(JSValue::undefined());
    promise_then(vm, vec![promise, JSValue::undefined(), on_rejected])
}

pub(crate) fn await_value(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let value = args.get(1).cloned().unwrap_or(JSValue::undefined());
    let object = match value.as_object() {
        Some(o) => o,
        None => return Ok(value),
    };
    if object.borrow().has_own_property(STATE) {
        let mut state = object.borrow().get(STATE).to_string();
        if state == "pending" {
            vm.run_jobs()?;
            state = object.borrow().get(STATE).to_string();
        }
        let result = object.borrow().get(RESULT);
        return match state.as_str() {
            "fulfilled" => Ok(result),
            "rejected" => Err(JSError::Thrown(result)),
            _ => Ok(value),
        };
    }
    let sync = object.borrow().get("sync");
    if is_callable(&sync) {
        let resolved = vm.call(sync, value.clone(), Vec::new())?;
        let to_string = object.borrow().get("toString");
        if is_callable(&to_string) {
            let css = vm.call(to_string, value, Vec::new())?;
            if let Some(result_object) = resolved.as_object()
                && css.clone().is_string()
            {
                result_object.borrow_mut().set("css".to_string(), css);
            }
        }
        return Ok(resolved);
    }
    Ok(value)
}

pub(crate) fn is_pending_promise(value: &JSValue) -> bool {
    value.as_object().is_some_and(|object| {
        object.borrow().has_own_property(STATE)
            && object.borrow().get(STATE).as_string() == Some("pending")
    })
}

fn promise_receiver(value: Option<&JSValue>) -> JSResult<Rc<RefCell<JSObject>>> {
    let promise = value.and_then(|v| v.as_object()).ok_or_else(|| {
        JSError::TypeError("Promise method called on incompatible receiver".to_string())
    })?;
    if !promise.borrow().has_own_property(STATE) {
        return Err(JSError::TypeError(
            "Promise method called on incompatible receiver".to_string(),
        ));
    }
    Ok(promise)
}

fn resolve_promise(vm: &mut VM, promise: &Rc<RefCell<JSObject>>, value: JSValue) {
    if let Some(other) = value.as_object()
        && other.borrow().has_own_property(STATE)
    {
        if Rc::ptr_eq(promise, &other) {
            settle_promise(
                vm,
                promise,
                true,
                JSValue::from_string("Promise cannot resolve itself".to_string()),
            );
            return;
        }
        let resolve = bound_settler(promise_resolve, promise);
        let reject = bound_settler(promise_reject, promise);
        let _ = promise_then(vm, vec![JSValue::from_object(other), resolve, reject]);
        return;
    }
    settle_promise(vm, promise, false, value);
}

fn settle_promise(vm: &mut VM, promise: &Rc<RefCell<JSObject>>, rejected: bool, result: JSValue) {
    if promise.borrow().get(STATE).to_string() != "pending" {
        return;
    }
    crate::census::promise_settled();
    let reaction_count = promise.borrow().get(REACTION_COUNT).to_number() as usize;
    {
        let mut promise = promise.borrow_mut();
        promise.set(
            STATE.to_string(),
            JSValue::from_string(if rejected { "rejected" } else { "fulfilled" }.to_string()),
        );
        promise.set(RESULT.to_string(), result.clone());
    }

    for index in 0..reaction_count {
        let (handler, child) = {
            let promise = promise.borrow();
            let handler_key = if rejected {
                format!("__promise_reject_{index}")
            } else {
                format!("__promise_fulfill_{index}")
            };
            let handler = promise.get(&handler_key);
            let child = promise.get(&format!("__promise_child_{index}"));
            (handler, child)
        };
        if let Some(child_object) = child.as_object() {
            enqueue_reaction(vm, child_object, handler, result.clone(), rejected);
        }
    }
    // Reactions are consumed by settlement: keeping them would retain every
    // handler closure and child promise for as long as the settled promise
    // itself is alive.
    drop_reactions(promise, reaction_count);
}

/// Removes the stored reactions (`then` bookkeeping) from a settled promise.
fn drop_reactions(promise: &Rc<RefCell<JSObject>>, reaction_count: usize) {
    let mut promise = promise.borrow_mut();
    for index in 0..reaction_count {
        promise.delete(&format!("__promise_fulfill_{index}"));
        promise.delete(&format!("__promise_reject_{index}"));
        promise.delete(&format!("__promise_child_{index}"));
    }
    promise.set(REACTION_COUNT.to_string(), JSValue::from_number(0.0));
    if reaction_count > 0 {
        // Deleting thousands of keys leaves the property table with the
        // capacity of the largest reaction list it ever held.
        promise.shrink_properties();
    }
}

fn enqueue_reaction(
    vm: &mut VM,
    child: Rc<RefCell<JSObject>>,
    handler: JSValue,
    value: JSValue,
    rejected: bool,
) {
    if !is_callable(&handler) {
        if rejected {
            settle_promise(vm, &child, true, value);
        } else {
            resolve_promise(vm, &child, value);
        }
        return;
    }

    let job = JSValue::from_bound_function(BoundFunctionData::new(
        JSValue::from_native_function(promise_reaction_job),
        JSValue::from_object(child),
        vec![handler, value],
    ));
    vm.enqueue_job(job, JSValue::undefined(), Vec::new());
}

fn promise_reaction_job(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let child = promise_receiver(args.first())?;
    let handler = args.get(1).cloned().unwrap_or(JSValue::undefined());
    let value = args.get(2).cloned().unwrap_or(JSValue::undefined());
    match vm.call(handler, JSValue::undefined(), vec![value]) {
        Ok(value) => resolve_promise(vm, &child, value),
        Err(err) => {
            let reason = crate::builtins::error_object::js_value_from_error(vm, err);
            settle_promise(vm, &child, true, reason);
        }
    }
    Ok(JSValue::undefined())
}

/// Installs the Promise constructor.
pub fn install(global: &Rc<RefCell<JSObject>>) {
    let mut prototype = JSObject::new();
    prototype.set(
        "then".to_string(),
        JSValue::from_native_function(promise_then),
    );
    prototype.set(
        "catch".to_string(),
        JSValue::from_native_function(promise_catch),
    );
    prototype.set(
        "finally".to_string(),
        JSValue::from_native_function(promise_finally),
    );
    prototype.set(
        "@@toStringTag".to_string(),
        JSValue::from_string("Promise".to_string()),
    );
    let prototype = Rc::new(RefCell::new(prototype));
    let mut constructor = JSObject::new();
    constructor.set(
        "__construct__".to_string(),
        JSValue::from_native_function(promise_constructor),
    );
    constructor.set(
        "resolve".to_string(),
        JSValue::from_native_function(promise_resolve_static),
    );
    constructor.set(
        "reject".to_string(),
        JSValue::from_native_function(promise_reject_static),
    );
    constructor.set(
        "all".to_string(),
        JSValue::from_native_function(promise_all),
    );
    constructor.set(
        "allSettled".to_string(),
        JSValue::from_native_function(promise_all_settled),
    );
    constructor.set(
        "any".to_string(),
        JSValue::from_native_function(promise_any),
    );
    constructor.set(
        "race".to_string(),
        JSValue::from_native_function(promise_race),
    );
    constructor.set(
        "prototype".to_string(),
        JSValue::from_object(Rc::clone(&prototype)),
    );
    let constructor = Rc::new(RefCell::new(constructor));
    prototype.borrow_mut().set(
        "constructor".to_string(),
        JSValue::from_object(Rc::clone(&constructor)),
    );
    constructor.borrow_mut().set(
        "@@species".to_string(),
        JSValue::from_object(Rc::clone(&constructor)),
    );
    global.borrow_mut().define_property(
        "Promise".to_string(),
        Property::read_only(JSValue::from_object(constructor)),
    );
    global.borrow_mut().set(
        "__pixi_await".to_string(),
        JSValue::from_native_function(await_value),
    );
}
