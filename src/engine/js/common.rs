use crate::engine::html::HtmlNodeType;
use crate::engine::js::JsHost;
use crate::engine::js::worker::WorkerHost;
use crate::engine::js::web_apis::message_channel::PortTable;
use crate::engine::tree::NodeRef;
use pixi_byte::value::jsobject::{JSObject, Property};
use pixi_byte::vm::VM;
use pixi_byte::{JSError, JSResult, JSValue};
use std::any::Any;

/// `&JSValue` sentinel for `undefined`. A `const fn` call can't be a promoted
/// rvalue, so `&JSValue::undefined()` wouldn't outlive the statement.
pub(crate) static UNDEFINED: JSValue = JSValue::undefined();

pub(crate) fn exception_message(value: &JSValue) -> String {
    if let Some(object) = value.as_object() {
        let object = object.borrow();
        if let Some(message) = object.get("message").as_string() {
            let name = object.get("name");
            return format!("{}: {message}", name.as_string().unwrap_or("Error"));
        }
    }
    value.to_string()
}

/// Use the current document's interface prototype for host-created instances,
/// including objects returned by fetch or by static factory methods.
pub(crate) fn interface_object(vm: &VM, name: &str) -> JSObject {
    let prototype = vm
        .global_object
        .borrow()
        .get(name)
        .as_object()
        .and_then(|ctor| ctor.borrow().get("prototype").as_object());
    JSObject::with_prototype(prototype)
}

/// Runs `f` with an immutable borrow of the host data, if set and downcastable.
pub(crate) fn with_host<R>(vm: &VM, f: impl FnOnce(&JsHost) -> R) -> Option<R> {
    let host = vm.host.as_ref()?;
    let host_ref = host.borrow();
    let js_host = (&*host_ref as &dyn Any).downcast_ref::<JsHost>()?;
    Some(f(js_host))
}

/// Runs `f` with a mutable borrow of the host data, if set and downcastable.
pub(crate) fn with_host_mut<R>(vm: &VM, f: impl FnOnce(&mut JsHost) -> R) -> Option<R> {
    let host = vm.host.as_ref()?;
    let mut host_ref = host.borrow_mut();
    let js_host = (&mut *host_ref as &mut dyn Any).downcast_mut::<JsHost>()?;
    Some(f(js_host))
}

enum RuntimeHostMut<'a> {
    Page(&'a mut JsHost),
    Worker(&'a mut WorkerHost),
}

enum RuntimeHostRef<'a> {
    Page(&'a JsHost),
    Worker(&'a WorkerHost),
}

/// Runs `f` with whichever runtime host owns `vm`.
fn with_runtime_host_mut<R>(vm: &VM, f: impl FnOnce(RuntimeHostMut<'_>) -> R) -> Option<R> {
    let host = vm.host.as_ref()?;
    let mut host_ref = host.borrow_mut();
    let host = &mut *host_ref;
    if let Some(js_host) = host.downcast_mut::<JsHost>() {
        return Some(f(RuntimeHostMut::Page(js_host)));
    }
    host.downcast_mut::<WorkerHost>()
        .map(|host| f(RuntimeHostMut::Worker(host)))
}

/// Runs `f` with whichever runtime host owns `vm`.
fn with_runtime_host<R>(vm: &VM, f: impl FnOnce(RuntimeHostRef<'_>) -> R) -> Option<R> {
    let host = vm.host.as_ref()?;
    let host_ref = host.borrow();
    let host = &*host_ref;
    if let Some(js_host) = host.downcast_ref::<JsHost>() {
        return Some(f(RuntimeHostRef::Page(js_host)));
    }
    host.downcast_ref::<WorkerHost>()
        .map(|host| f(RuntimeHostRef::Worker(host)))
}

/// Port wrapper table helpers shared by page and worker runtimes.
pub(crate) fn with_port_table_mut<R>(
    vm: &VM,
    f: impl FnOnce(&mut PortTable) -> R,
) -> Option<R> {
    with_runtime_host_mut(vm, |host| match host {
        RuntimeHostMut::Page(host) => f(&mut host.ports),
        RuntimeHostMut::Worker(host) => f(&mut host.ports),
    })
}

/// Timer queue helpers shared by page and worker runtimes.
pub(crate) fn with_timer_table_mut<R>(
    vm: &VM,
    f: impl FnOnce(&mut crate::engine::js::TimerHost) -> R,
) -> Option<R> {
    with_runtime_host_mut(vm, |host| match host {
        RuntimeHostMut::Page(host) => f(&mut host.timers),
        RuntimeHostMut::Worker(host) => f(&mut host.timers),
    })
}

/// The URL that worker URLs resolve against for the runtime that owns `vm`.
pub(crate) fn worker_script_base_url(vm: &VM) -> Option<String> {
    with_runtime_host(vm, |host| match host {
        RuntimeHostRef::Page(host) => host.document_url.to_string(),
        RuntimeHostRef::Worker(host) => host.base_url.clone(),
    })
}

/// Queues a worker create/terminate request on either a page or a worker host.
pub(crate) fn push_worker_request(vm: &VM, request: crate::engine::js::JsWorkerRequest) {
    let _ = with_runtime_host_mut(vm, |host| match host {
        RuntimeHostMut::Page(host) => host.fetch.worker_requests.push(request),
        RuntimeHostMut::Worker(host) => host.worker_requests.push(request),
    });
}

/// The origin of the runtime that owns `vm`, when the host has one.
pub(crate) fn runtime_origin(vm: &VM) -> Option<String> {
    with_runtime_host(vm, |host| match host {
        RuntimeHostRef::Page(host) => host.document_url.origin(),
        RuntimeHostRef::Worker(host) => host.origin.clone(),
    })
}

/// Records a DOM mutation: bumps the tree version and flags a relayout.
pub(crate) fn mark_dom_dirty(vm: &VM) {
    if let Some(host) = vm.host.as_ref() {
        let host_ref = host.borrow();
        if let Some(js_host) = (&*host_ref as &dyn Any).downcast_ref::<JsHost>() {
            js_host.dom.mark_dirty();
            js_host.needs_redraw.set(true);
        }
    }
}

/// Extracts the hidden DOM id counter from an element `this` object.
pub(crate) fn node_dom_id(this: &JSValue) -> Option<u64> {
    let obj = this.as_object()?;
    let n = obj.borrow().get("__orinium_dom_id").as_number()?;
    Some(n as u64)
}

/// Resolves the `this` element back to a live DOM node (dead node -> None).
pub(crate) fn dom_node(vm: &VM, this: &JSValue) -> Option<NodeRef<HtmlNodeType>> {
    let dom_id = node_dom_id(this)?;
    with_host(vm, |host| host.refs.get(&dom_id).and_then(|w| w.upgrade())).flatten()
}

pub(crate) fn host_read_only_property(value: JSValue) -> Property {
    let mut property = Property::read_only(value);
    // The host may refresh this state, while page assignments remain blocked.
    property.configurable = true;
    property
}

pub(crate) fn is_callable(value: &JSValue) -> bool {
    value.is_callable()
}

/// Whether `value` is a concrete JS function, not a plain object.
pub(crate) fn is_function(value: &JSValue) -> bool {
    matches!(
        value.kind(),
        pixi_byte::value::jsvalue::JsValueKind::Function
            | pixi_byte::value::jsvalue::JsValueKind::ArrowFunction
            | pixi_byte::value::jsvalue::JsValueKind::NativeFunction
            | pixi_byte::value::jsvalue::JsValueKind::BoundFunction
    )
}

pub(crate) fn noop(_vm: &mut VM, _args: Vec<JSValue>) -> JSResult<JSValue> {
    Ok(JSValue::undefined())
}

/// Creates a promise already settled with `value` via the built-in
/// `Promise.resolve` / `Promise.reject` statics.
///
/// Used by host natives that must return a promise (e.g. `Blob.text()`);
/// rejections run their handlers at the next microtask checkpoint, matching
/// platform semantics.
pub(crate) fn settled_promise(vm: &mut VM, rejected: bool, value: JSValue) -> JSResult<JSValue> {
    let promise = vm.global_object.borrow().get("Promise");
    let Some(constructor) = promise.as_object() else {
        return Err(JSError::InternalError(
            "Promise constructor is unavailable".to_string(),
        ));
    };
    let settle = constructor
        .borrow()
        .get(if rejected { "reject" } else { "resolve" });
    vm.call(settle, promise, vec![value])
}

/// `Promise.resolve(value)`
pub(crate) fn resolved_promise(vm: &mut VM, value: JSValue) -> JSResult<JSValue> {
    settled_promise(vm, false, value)
}

pub(crate) fn read_only_accessor_property(getter: pixi_byte::NativeFunctionType) -> Property {
    Property {
        value: JSValue::undefined(),
        enumerable: true,
        writable: false,
        configurable: false,
        getter: Some(JSValue::from_native_function(getter)),
        setter: None,
    }
}
