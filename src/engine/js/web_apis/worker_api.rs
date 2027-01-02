//! `Worker` constructor and Worker object for page and worker scopes.
//!
//! A Worker object owns the owner end of the native port pair used to talk to
//! the worker thread. It shares the `MessagePort` message state so incoming
//! worker messages are delivered to the Worker object itself. Script loading
//! and thread creation are requested through `JsWorkerRequest`.

use crate::engine::js::JsWorkerRequest;
use crate::engine::js::common::{
    is_function, push_worker_request, with_port_table_mut, worker_script_base_url,
};
use crate::engine::js::web_apis::dom::dom_exception::throw_dom_exception;
use crate::engine::js::web_apis::message_channel::{
    self, dispatch_event_callbacks, init_port_state, object_endpoint_id, port_add_event_listener,
    port_dispatch_event, port_onmessage_get, port_onmessage_set, port_onmessageerror_get,
    port_onmessageerror_set, port_remove_event_listener,
};
use crate::engine::origin::Origin;
use pixi_byte::value::jsobject::{JSObject, Property};
use pixi_byte::vm::VM;
use pixi_byte::{JSError, JSResult, JSValue};
use std::cell::RefCell;
use std::rc::Rc;

const WORKER_ENDPOINT: &str = "__orinium_worker_endpoint";
const WORKER_TERMINATED: &str = "__orinium_worker_terminated";
const WORKER_ONERROR: &str = "__orinium_worker_onerror";

/// Installs the `Worker` constructor on a page or worker global scope.
pub(crate) fn install_worker_api(engine: &mut pixi_byte::JSEngine) {
    let mut constructor = JSObject::new();
    constructor.set(
        "__construct__".to_string(),
        JSValue::from_native_function(worker_constructor),
    );
    constructor.set(
        "__call__".to_string(),
        JSValue::from_native_function(worker_illegal_call),
    );
    let mut shared = JSObject::new();
    shared.set(
        "__construct__".to_string(),
        JSValue::from_native_function(shared_worker_constructor),
    );
    shared.set(
        "__call__".to_string(),
        JSValue::from_native_function(worker_illegal_call),
    );
    let mut global = engine.global_mut().borrow_mut();
    global.set(
        "Worker".to_string(),
        JSValue::from_object(Rc::new(RefCell::new(constructor))),
    );
    global.set(
        "SharedWorker".to_string(),
        JSValue::from_object(Rc::new(RefCell::new(shared))),
    );
}

fn worker_illegal_call(_vm: &mut VM, _args: Vec<JSValue>) -> JSResult<JSValue> {
    Err(JSError::TypeError(
        "Failed to construct 'Worker': Please use the 'new' operator.".to_string(),
    ))
}

fn worker_options(args: &[JSValue]) -> JSResult<(String, bool)> {
    let options = args.get(2).and_then(JSValue::as_object);
    let option = |key: &str| {
        options
            .as_ref()
            .map(|object| object.borrow().get(key))
            .unwrap_or_else(JSValue::undefined)
    };
    let type_value = option("type");
    let worker_type = if type_value.is_undefined() {
        "classic".to_string()
    } else {
        type_value.to_string()
    };
    let name_value = option("name");
    let name = if name_value.is_undefined() {
        String::new()
    } else {
        name_value.to_string()
    };
    if worker_type != "classic" && worker_type != "module" {
        return Err(JSError::TypeError(
            "Failed to construct 'Worker': invalid type.".to_string(),
        ));
    }
    Ok((name, worker_type == "module"))
}

fn resolve_worker_script(vm: &mut VM, script_url: &str) -> JSResult<(url::Url, String)> {
    let base = worker_script_base_url(vm).unwrap_or_default();
    let Ok(base) = url::Url::parse(&base) else {
        return Err(throw_dom_exception(
            vm,
            "Failed to construct 'Worker': the document has no valid URL.",
            "SyntaxError",
        ));
    };
    let resolved = url::Url::parse(script_url)
        .or_else(|_| base.join(script_url))
        .map_err(|_| {
            throw_dom_exception(
                vm,
                "Failed to construct 'Worker': invalid script URL.",
                "SyntaxError",
            )
        })?;
    let script_origin = Origin::from_url(&base);
    let allowed = match resolved.scheme() {
        "http" | "https" => resolved.origin() == base.origin(),
        "blob" => {
            super::blob_url::resolve_blob_url(resolved.as_str()).is_some()
                && super::blob_url::blob_url_allows_origin(resolved.as_str(), &script_origin)
        }
        "data" => true,
        _ => {
            return Err(throw_dom_exception(
                vm,
                "Failed to construct 'Worker': script URL scheme is not supported.",
                "SecurityError",
            ));
        }
    };
    if !allowed {
        return Err(throw_dom_exception(
            vm,
            "Failed to construct 'Worker': script URL is cross-origin.",
            "SecurityError",
        ));
    }
    let origin = match resolved.scheme() {
        "blob" => super::blob_url::blob_url_origin(resolved.as_str())
            .unwrap_or_else(|| "null".to_string()),
        "data" => "null".to_string(),
        _ => Origin::from_url(&resolved).ascii_serialization(),
    };
    Ok((resolved, origin))
}

fn worker_constructor(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let script_url = args
        .get(1)
        .filter(|value| !value.is_undefined())
        .map(JSValue::to_string)
        .unwrap_or_default();
    let (name, module) = worker_options(&args)?;
    let (resolved, origin) = resolve_worker_script(vm, &script_url)?;
    let (page_endpoint, worker_endpoint) = message_channel::create_endpoint_pair();
    push_worker_request(
        vm,
        JsWorkerRequest::Create {
            worker_id: page_endpoint,
            worker_endpoint,
            url: resolved.to_string(),
            name: name,
            origin,
            module,
            shared_port: None,
        },
    );

    let mut worker = JSObject::new();
    worker.set(
        WORKER_ENDPOINT.to_string(),
        JSValue::from_number(worker_endpoint as f64),
    );
    worker.set(WORKER_TERMINATED.to_string(), JSValue::from_bool(false));
    worker.set(WORKER_ONERROR.to_string(), JSValue::null());
    for (name, getter, setter) in [
        (
            "onmessage",
            port_onmessage_get as pixi_byte::NativeFunctionType,
            port_onmessage_set as pixi_byte::NativeFunctionType,
        ),
        (
            "onmessageerror",
            port_onmessageerror_get,
            port_onmessageerror_set,
        ),
        ("onerror", worker_onerror_get, worker_onerror_set),
    ] {
        worker.define_property(
            name.to_string(),
            Property {
                value: JSValue::undefined(),
                enumerable: true,
                writable: false,
                configurable: true,
                getter: Some(JSValue::from_native_function(getter)),
                setter: Some(JSValue::from_native_function(setter)),
            },
        );
    }
    type Method = fn(&mut VM, Vec<JSValue>) -> JSResult<JSValue>;
    for (name, method) in [
        ("postMessage", worker_post_message as Method),
        ("terminate", worker_terminate as Method),
        ("addEventListener", port_add_event_listener as Method),
        ("removeEventListener", port_remove_event_listener as Method),
        ("dispatchEvent", port_dispatch_event as Method),
    ] {
        worker.set(name.to_string(), JSValue::from_native_function(method));
    }
    let worker = Rc::new(RefCell::new(worker));
    init_port_state(vm, page_endpoint, &worker);
    Ok(JSValue::from_object(worker))
}

fn shared_worker_constructor(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let script_url = args
        .get(1)
        .filter(|value| !value.is_undefined())
        .map(JSValue::to_string)
        .unwrap_or_default();
    let (name, module) = worker_options(&args)?;
    let (resolved, origin) = resolve_worker_script(vm, &script_url)?;
    let (port_endpoint, worker_endpoint) = message_channel::create_endpoint_pair();
    let port = message_channel::create_port_wrapper(vm, port_endpoint);
    push_worker_request(
        vm,
        JsWorkerRequest::Create {
            worker_id: port_endpoint,
            worker_endpoint,
            url: resolved.to_string(),
            name,
            origin,
            module,
            shared_port: Some(worker_endpoint),
        },
    );
    let mut shared = JSObject::new();
    shared.set(WORKER_TERMINATED.to_string(), JSValue::from_bool(false));
    shared.set("port".to_string(), port);
    Ok(JSValue::from_object(Rc::new(RefCell::new(shared))))
}

fn worker_receiver(args: &[JSValue]) -> JSResult<Rc<RefCell<JSObject>>> {
    let Some(object) = args.first().and_then(JSValue::as_object) else {
        return Err(JSError::TypeError(
            "Worker method called on incompatible receiver".to_string(),
        ));
    };
    let is_worker = object.borrow().has_own_property(WORKER_ENDPOINT);
    if !is_worker {
        return Err(JSError::TypeError(
            "Worker method called on incompatible receiver".to_string(),
        ));
    }
    Ok(object)
}

fn worker_post_message(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let worker = worker_receiver(&args)?;
    if worker.borrow().get(WORKER_TERMINATED).as_boolean() == Some(true) {
        return Ok(JSValue::undefined());
    }
    let Some(endpoint) = object_endpoint_id(&worker) else {
        return Err(JSError::InternalError(
            "Worker endpoint is not available".to_string(),
        ));
    };
    let message = args.get(1).cloned().unwrap_or_else(JSValue::undefined);
    message_channel::post_message_to_peer(vm, endpoint, &message, args.get(2))?;
    Ok(JSValue::undefined())
}

fn worker_terminate(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let worker = worker_receiver(&args)?;
    if worker.borrow().get(WORKER_TERMINATED).as_boolean() == Some(true) {
        return Ok(JSValue::undefined());
    }
    worker
        .borrow_mut()
        .set(WORKER_TERMINATED.to_string(), JSValue::from_bool(true));
    let Some(worker_id) = object_endpoint_id(&worker) else {
        return Ok(JSValue::undefined());
    };
    push_worker_request(vm, JsWorkerRequest::Terminate { worker_id });
    let _ = with_port_table_mut(vm, |table| {
        if table
            .ports
            .get(&worker_id)
            .is_some_and(|owned| Rc::ptr_eq(owned, &worker))
        {
            table.ports.remove(&worker_id);
        }
    });
    message_channel::release_endpoint(worker_id);
    Ok(JSValue::undefined())
}

fn worker_onerror_get(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(worker) = args.first().and_then(JSValue::as_object) else {
        return Ok(JSValue::null());
    };
    Ok(worker.borrow().get(WORKER_ONERROR))
}

fn worker_onerror_set(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(worker) = args.first().and_then(JSValue::as_object) else {
        return Ok(JSValue::undefined());
    };
    let value = args.get(1).cloned().unwrap_or(JSValue::null());
    let stored = if is_function(&value) {
        value
    } else {
        JSValue::null()
    };
    worker.borrow_mut().set(WORKER_ONERROR.to_string(), stored);
    Ok(JSValue::undefined())
}

/// Dispatches an `error` event on the page Worker object for `worker_id`.
pub(crate) fn dispatch_worker_error(vm: &mut VM, worker_id: u64, message: &str) {
    let Some(worker) = message_channel::owned_port(vm, worker_id) else {
        return;
    };
    let mut event = JSObject::new();
    event.set(
        "type".to_string(),
        JSValue::from_string("error".to_string()),
    );
    event.set(
        "message".to_string(),
        JSValue::from_string(message.to_string()),
    );
    event.set(
        "target".to_string(),
        JSValue::from_object(Rc::clone(&worker)),
    );
    event.set(
        "currentTarget".to_string(),
        JSValue::from_object(Rc::clone(&worker)),
    );
    let event = JSValue::from_object(Rc::new(RefCell::new(event)));
    let handler = worker.borrow().get(WORKER_ONERROR);
    dispatch_event_callbacks(vm, &worker, handler, "error", event);
}
