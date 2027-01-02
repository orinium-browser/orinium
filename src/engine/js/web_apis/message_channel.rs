//! `MessageChannel` / `MessagePort` over native, thread-safe port pairs.
//!
//! Each port endpoint lives in a process-wide registry keyed by an id. The
//! endpoint holds an inbox of `SerializedValue` messages, so a later worker
//! stage can look up the same endpoint from another thread and post to it.
//! A JS wrapper object belongs to one runtime at a time; transferring a port
//! detaches the sender's wrapper and creates a new wrapper for the same
//! endpoint in the receiving runtime.
//!
//! Delivery is asynchronous: `postMessage` only pushes to the peer inbox and
//! schedules one microtask job that drains started ports owned by this runtime
//! and dispatches `message` events.

use crate::engine::js::common::{is_function, with_port_table_mut};
use crate::engine::js::web_apis::dom::dom_exception::throw_dom_exception;
use crate::engine::js::web_apis::structured_clone::{
    self, DataCloneError, PortTransfers, SerializedValue,
};
use pixi_byte::value::jsobject::{JSObject, Property};
use pixi_byte::vm::VM;
use pixi_byte::{JSError, JSResult, JSValue};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};

const PORT_ID: &str = "__orinium_port_id";
const PORT_DETACHED: &str = "__orinium_port_detached";
const PORT_LISTENERS_PREFIX: &str = "__orinium_port_listeners_";
const ONMESSAGE_VALUE: &str = "__orinium_port_onmessage";
const ONMESSAGEERROR_VALUE: &str = "__orinium_port_onmessageerror";

/// One queued message in an endpoint inbox.
pub(crate) struct PortMessage {
    pub(crate) data: SerializedValue,
    /// Endpoint ids of the ports transferred with this message.
    pub(crate) ports: Vec<u64>,
}

/// Port wrappers owned by one runtime, plus its delivery microtask flag.
///
/// Page runtimes keep this in `JsHost`; worker runtimes keep it in
/// `WorkerHost`. `with_port_table_mut` finds either one.
#[derive(Default)]
pub(crate) struct PortTable {
    pub(crate) ports: HashMap<u64, Rc<RefCell<JSObject>>>,
    pub(crate) delivery_scheduled: bool,
}

impl Drop for PortTable {
    fn drop(&mut self) {
        for id in self.ports.keys() {
            release_endpoint(*id);
        }
    }
}

#[derive(Default)]
struct EndpointState {
    peer: u64,
    inbox: VecDeque<PortMessage>,
    /// Set by `start()`; also implied by an `onmessage` handler or a
    /// `message` listener on the owning wrapper.
    started: bool,
    closed: bool,
}

type Endpoint = Arc<Mutex<EndpointState>>;

static ENDPOINTS: LazyLock<Mutex<HashMap<u64, Endpoint>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static NEXT_ENDPOINT_ID: AtomicU64 = AtomicU64::new(1);

fn lock_endpoints() -> std::sync::MutexGuard<'static, HashMap<u64, Endpoint>> {
    ENDPOINTS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn lookup_endpoint(id: u64) -> Option<Endpoint> {
    lock_endpoints().get(&id).cloned()
}

#[cfg(test)]
pub(crate) fn endpoint_count() -> usize {
    lock_endpoints().len()
}

/// Unregisters endpoint `id` and closes its state. Safe to call repeatedly.
pub(crate) fn release_endpoint(id: u64) {
    let Some(endpoint) = lock_endpoints().remove(&id) else {
        return;
    };
    let mut state = endpoint
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    state.closed = true;
    state.started = false;
    state.inbox.clear();
}

/// Installs the `MessageChannel` constructor on the global scope.
pub(crate) fn install_message_channel(engine: &mut pixi_byte::JSEngine) {
    let mut constructor = JSObject::new();
    constructor.set(
        "__construct__".to_string(),
        JSValue::from_native_function(message_channel_constructor),
    );
    constructor.set(
        "__call__".to_string(),
        JSValue::from_native_function(message_channel_constructor),
    );
    engine.global_mut().borrow_mut().set(
        "MessageChannel".to_string(),
        JSValue::from_object(Rc::new(RefCell::new(constructor))),
    );
}

/// Creates a linked pair of native endpoints and returns `(first, second)`.
/// Worker runtimes use the pair as their implicit connection to the owner.
pub(crate) fn create_endpoint_pair() -> (u64, u64) {
    let id1 = NEXT_ENDPOINT_ID.fetch_add(1, Ordering::Relaxed);
    let id2 = NEXT_ENDPOINT_ID.fetch_add(1, Ordering::Relaxed);
    let mut endpoints = lock_endpoints();
    endpoints.insert(
        id1,
        Arc::new(Mutex::new(EndpointState {
            peer: id2,
            ..EndpointState::default()
        })),
    );
    endpoints.insert(
        id2,
        Arc::new(Mutex::new(EndpointState {
            peer: id1,
            ..EndpointState::default()
        })),
    );
    (id1, id2)
}

fn message_channel_constructor(vm: &mut VM, _args: Vec<JSValue>) -> JSResult<JSValue> {
    let (id1, id2) = create_endpoint_pair();
    let port1 = create_port_wrapper(vm, id1);
    let port2 = create_port_wrapper(vm, id2);
    let mut channel = JSObject::new();
    channel.set("port1".to_string(), port1);
    channel.set("port2".to_string(), port2);
    Ok(JSValue::from_object(Rc::new(RefCell::new(channel))))
}

/// Creates a JS wrapper for an existing endpoint and registers it as owned by
/// this runtime so local delivery can find it.
pub(crate) fn create_port_wrapper(vm: &mut VM, id: u64) -> JSValue {
    let mut port = JSObject::new();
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
    ] {
        port.define_property(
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
        ("postMessage", port_post_message as Method),
        ("start", port_start as Method),
        ("close", port_close as Method),
        ("addEventListener", port_add_event_listener as Method),
        ("removeEventListener", port_remove_event_listener as Method),
        ("dispatchEvent", port_dispatch_event as Method),
    ] {
        port.set(name.to_string(), JSValue::from_native_function(method));
    }
    let port = Rc::new(RefCell::new(port));
    init_port_state(vm, id, &port);
    JSValue::from_object(port)
}

/// Marks `object` as the port wrapper for endpoint `id` in this runtime.
///
/// Worker objects share this state so port message delivery dispatches to the
/// Worker object itself.
pub(crate) fn init_port_state(vm: &mut VM, id: u64, object: &Rc<RefCell<JSObject>>) {
    {
        let mut port = object.borrow_mut();
        port.set(PORT_ID.to_string(), JSValue::from_number(id as f64));
        port.set(PORT_DETACHED.to_string(), JSValue::from_bool(false));
        port.set(ONMESSAGE_VALUE.to_string(), JSValue::null());
        port.set(ONMESSAGEERROR_VALUE.to_string(), JSValue::null());
    }
    let _ = with_port_table_mut(vm, |table| {
        table.ports.insert(id, Rc::clone(object));
    });
}

/// Creates a wrapper in this runtime for an endpoint transferred from
/// elsewhere (structured clone or message delivery).
pub(crate) fn adopt_port(vm: &mut VM, id: u64) -> JSResult<JSValue> {
    if lookup_endpoint(id).is_none() {
        return Err(JSError::InternalError(
            "MessagePort endpoint is not available".to_string(),
        ));
    }
    Ok(create_port_wrapper(vm, id))
}

/// Returns the wrapper owned by this runtime for endpoint `id`.
pub(crate) fn owned_port(vm: &VM, id: u64) -> Option<Rc<RefCell<JSObject>>> {
    with_port_table_mut(vm, |table| table.ports.get(&id).cloned()).flatten()
}

/// Endpoint id stored on a port-like wrapper object.
pub(crate) fn object_endpoint_id(object: &Rc<RefCell<JSObject>>) -> Option<u64> {
    object.borrow().get(PORT_ID).as_number().map(|id| id as u64)
}

/// Returns the endpoint id when `value` is a MessagePort wrapper.
pub(crate) fn port_id(value: &JSValue) -> Option<u64> {
    let object = value.as_object()?;
    let borrowed = object.borrow();
    // A Worker object carries a port id for its implicit connection, but a
    // Worker cannot be cloned or transferred.
    if !borrowed.has_own_property(PORT_ID) || borrowed.has_own_property("__orinium_worker_endpoint")
    {
        return None;
    }
    borrowed.get(PORT_ID).as_number().map(|n| n as u64)
}

/// Whether the wrapper is detached (closed or transferred away).
pub(crate) fn is_port_detached(value: &JSValue) -> bool {
    value
        .as_object()
        .map(|object| object.borrow().get(PORT_DETACHED).as_boolean() == Some(true))
        .unwrap_or(false)
}

fn object_is_detached(object: &Rc<RefCell<JSObject>>) -> bool {
    object.borrow().get(PORT_DETACHED).as_boolean() == Some(true)
}

fn object_port_id(object: &Rc<RefCell<JSObject>>) -> u64 {
    object.borrow().get(PORT_ID).as_number().unwrap_or(0.0) as u64
}

/// Detaches a sender wrapper after a successful transfer. The endpoint and
/// its inbox stay alive for the new owner.
pub(crate) fn detach_port_wrapper(vm: &mut VM, wrapper: &JSValue) {
    let Some(object) = wrapper.as_object() else {
        return;
    };
    let id = object_port_id(&object);
    object
        .borrow_mut()
        .set(PORT_DETACHED.to_string(), JSValue::from_bool(true));
    let _ = with_port_table_mut(vm, |table| {
        if table
            .ports
            .get(&id)
            .is_some_and(|owned| Rc::ptr_eq(owned, &object))
        {
            table.ports.remove(&id);
        }
    });
}

/// Validates a transfer list argument (structured clone options or
/// `postMessage`'s second argument). Each entry must be a live MessagePort;
/// duplicates are rejected.
pub(crate) fn take_transfer_ports(
    list: Option<&JSValue>,
) -> Result<Vec<(u64, JSValue)>, DataCloneError> {
    let Some(list) = list else {
        return Ok(Vec::new());
    };
    if list.is_undefined() || list.is_null() {
        return Ok(Vec::new());
    }
    let Some(object) = list.as_object() else {
        return Err(DataCloneError::new(
            "Transfer list must be an array of transferable objects.",
        ));
    };
    let length = object.borrow().get("length").to_number();
    if !length.is_finite() || length <= 0.0 {
        return Ok(Vec::new());
    }
    let length = length.trunc().min(1_000_000.0) as usize;
    let mut ports = Vec::new();
    let mut seen = HashSet::new();
    for index in 0..length {
        let item = object.borrow().get_index(index);
        let Some(id) = port_id(&item) else {
            return Err(DataCloneError::new(
                "Transfer list contains an object that is not a MessagePort.",
            ));
        };
        if is_port_detached(&item) {
            return Err(DataCloneError::new("MessagePort is detached."));
        }
        if !seen.insert(id) {
            return Err(DataCloneError::new(
                "MessagePort is listed more than once in the transfer list.",
            ));
        }
        ports.push((id, item));
    }
    Ok(ports)
}

fn port_receiver(args: &[JSValue]) -> JSResult<Rc<RefCell<JSObject>>> {
    let Some(object) = args.first().and_then(JSValue::as_object) else {
        return Err(JSError::TypeError(
            "MessagePort method called on incompatible receiver".to_string(),
        ));
    };
    let is_port = {
        let borrowed = object.borrow();
        borrowed.has_own_property(PORT_ID) && borrowed.get(PORT_ID).as_number().is_some()
    };
    if !is_port {
        return Err(JSError::TypeError(
            "MessagePort method called on incompatible receiver".to_string(),
        ));
    }
    Ok(object)
}

pub(crate) fn port_onmessage_get(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(port) = args.first().and_then(JSValue::as_object) else {
        return Ok(JSValue::null());
    };
    Ok(port.borrow().get(ONMESSAGE_VALUE))
}

pub(crate) fn port_onmessage_set(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(port) = args.first().and_then(JSValue::as_object) else {
        return Ok(JSValue::undefined());
    };
    let value = args.get(1).cloned().unwrap_or(JSValue::null());
    let stored = if is_function(&value) {
        value
    } else {
        JSValue::null()
    };
    port.borrow_mut().set(ONMESSAGE_VALUE.to_string(), stored);
    if !object_is_detached(&port) {
        schedule_delivery(vm);
    }
    Ok(JSValue::undefined())
}

pub(crate) fn port_onmessageerror_get(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(port) = args.first().and_then(JSValue::as_object) else {
        return Ok(JSValue::null());
    };
    Ok(port.borrow().get(ONMESSAGEERROR_VALUE))
}

pub(crate) fn port_onmessageerror_set(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(port) = args.first().and_then(JSValue::as_object) else {
        return Ok(JSValue::undefined());
    };
    let value = args.get(1).cloned().unwrap_or(JSValue::null());
    let stored = if is_function(&value) {
        value
    } else {
        JSValue::null()
    };
    port.borrow_mut()
        .set(ONMESSAGEERROR_VALUE.to_string(), stored);
    Ok(JSValue::undefined())
}

fn listener_key(event_type: &str) -> String {
    format!("{PORT_LISTENERS_PREFIX}{event_type}")
}

pub(crate) fn read_listeners(port: &Rc<RefCell<JSObject>>, event_type: &str) -> Vec<JSValue> {
    let array = {
        let borrowed = port.borrow();
        borrowed.get(&listener_key(event_type))
    };
    let Some(array) = array.as_object() else {
        return Vec::new();
    };
    let length = array.borrow().get("length").to_number().max(0.0) as usize;
    (0..length)
        .map(|index| array.borrow().get_index(index))
        .collect()
}

fn schedule_delivery(vm: &mut VM) {
    let already_scheduled = with_port_table_mut(vm, |table| {
        if table.delivery_scheduled {
            true
        } else {
            table.delivery_scheduled = true;
            false
        }
    })
    .unwrap_or(true);
    if already_scheduled {
        return;
    }
    vm.enqueue_job(
        JSValue::from_native_function(deliver_ports),
        JSValue::undefined(),
        Vec::new(),
    );
}

/// Microtask job: drains inboxes of started ports owned by this runtime and
/// dispatches their `message` events.
fn deliver_ports(vm: &mut VM, _args: Vec<JSValue>) -> JSResult<JSValue> {
    let _ = with_port_table_mut(vm, |table| {
        table.delivery_scheduled = false;
    });
    let ports: Vec<Rc<RefCell<JSObject>>> =
        with_port_table_mut(vm, |table| table.ports.values().cloned().collect())
            .unwrap_or_default();
    for port in ports {
        if object_is_detached(&port) {
            continue;
        }
        let id = object_port_id(&port);
        let Some(endpoint) = lookup_endpoint(id) else {
            continue;
        };
        let (onmessage, listeners) = {
            let borrowed = port.borrow();
            (
                borrowed.get(ONMESSAGE_VALUE),
                read_listeners(&port, "message"),
            )
        };
        let started = {
            let state = endpoint
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if state.closed {
                continue;
            }
            state.started || is_function(&onmessage) || !listeners.is_empty()
        };
        if !started {
            continue;
        }
        let messages: Vec<PortMessage> = {
            let mut state = endpoint
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.inbox.drain(..).collect()
        };
        for message in messages {
            let mut transfers = PortTransfers::default();
            let data = match structured_clone::deserialize_value_with_transfers(
                vm,
                &message.data,
                &mut transfers,
            ) {
                Ok(data) => data,
                Err(error) => {
                    log::warn!("MessagePort message could not be deserialized: {error}");
                    for port_id in &message.ports {
                        release_endpoint(*port_id);
                    }
                    continue;
                }
            };
            let mut event_ports = Vec::new();
            let mut ports_failed = false;
            for port_id in &message.ports {
                if let Some(existing) = transfers.ports.get(port_id) {
                    event_ports.push(existing.clone());
                    continue;
                }
                match adopt_port(vm, *port_id) {
                    Ok(wrapper) => {
                        transfers.ports.insert(*port_id, wrapper.clone());
                        event_ports.push(wrapper);
                    }
                    Err(error) => {
                        log::warn!("MessagePort transfer could not be adopted: {error}");
                        ports_failed = true;
                        break;
                    }
                }
            }
            if ports_failed {
                continue;
            }
            let event = make_message_event(vm, "message", data, event_ports, &port);
            dispatch_port_event(vm, &port, "message", event);
        }
    }
    Ok(JSValue::undefined())
}

fn make_message_event(
    vm: &mut VM,
    event_type: &str,
    data: JSValue,
    ports: Vec<JSValue>,
    target: &Rc<RefCell<JSObject>>,
) -> JSValue {
    let mut event = JSObject::new();
    event.set(
        "type".to_string(),
        JSValue::from_string(event_type.to_string()),
    );
    event.set("data".to_string(), data);
    event.set("ports".to_string(), vm.array_from_values(ports));
    event.set(
        "target".to_string(),
        JSValue::from_object(Rc::clone(target)),
    );
    event.set(
        "currentTarget".to_string(),
        JSValue::from_object(Rc::clone(target)),
    );
    JSValue::from_object(Rc::new(RefCell::new(event)))
}

fn dispatch_port_event(
    vm: &mut VM,
    port: &Rc<RefCell<JSObject>>,
    event_type: &str,
    event: JSValue,
) {
    let handler_property = match event_type {
        "message" => ONMESSAGE_VALUE,
        "messageerror" => ONMESSAGEERROR_VALUE,
        _ => "",
    };
    let handler = if handler_property.is_empty() {
        JSValue::undefined()
    } else {
        port.borrow().get(handler_property)
    };
    dispatch_event_callbacks(vm, port, handler, event_type, event);
}

/// Calls `handler`, then listeners registered for `event_type` on `target`.
pub(crate) fn dispatch_event_callbacks(
    vm: &mut VM,
    target: &Rc<RefCell<JSObject>>,
    handler: JSValue,
    event_type: &str,
    event: JSValue,
) {
    let listeners = read_listeners(target, event_type);
    let this = JSValue::from_object(Rc::clone(target));
    let mut callbacks = Vec::new();
    if is_function(&handler) {
        callbacks.push(handler);
    }
    callbacks.extend(listeners);
    for callback in callbacks {
        if let Err(error) = vm.call(callback, this.clone(), vec![event.clone()]) {
            log::warn!("{event_type} listener failed: {error}");
        }
    }
}

/// Serializes `message`, detaches transferred wrappers, and pushes the message
/// to the peer inbox of `sender_endpoint`.
///
/// Shared by `MessagePort.postMessage` and the worker global `postMessage`.
pub(crate) fn post_message_to_peer(
    vm: &mut VM,
    sender_endpoint: u64,
    message: &JSValue,
    transfer: Option<&JSValue>,
) -> JSResult<()> {
    let transfer_ports = match take_transfer_ports(transfer) {
        Ok(ports) => ports,
        Err(error) => return Err(throw_dom_exception(vm, &error.message, "DataCloneError")),
    };
    let transfer_ids: Vec<u64> = transfer_ports.iter().map(|(id, _)| *id).collect();
    if transfer_ids.contains(&sender_endpoint) {
        return Err(throw_dom_exception(
            vm,
            "A MessagePort cannot be transferred to itself.",
            "DataCloneError",
        ));
    }
    let serialized =
        match structured_clone::serialize_value_with_transfers(vm, message, &transfer_ids) {
            Ok(serialized) => serialized,
            Err(error) => return Err(throw_dom_exception(vm, &error.message, "DataCloneError")),
        };
    for (_, wrapper) in &transfer_ports {
        detach_port_wrapper(vm, wrapper);
    }
    let Some(endpoint) = lookup_endpoint(sender_endpoint) else {
        for port_id in &transfer_ids {
            release_endpoint(*port_id);
        }
        return Err(JSError::InternalError(
            "MessagePort endpoint is not available".to_string(),
        ));
    };
    let peer_id = {
        let state = endpoint
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.peer
    };
    let mut delivered = false;
    if let Some(peer_endpoint) = lookup_endpoint(peer_id) {
        let mut state = peer_endpoint
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !state.closed {
            state.inbox.push_back(PortMessage {
                data: serialized,
                ports: transfer_ids.clone(),
            });
            delivered = true;
        }
    }
    if !delivered {
        for port_id in &transfer_ids {
            release_endpoint(*port_id);
        }
    }
    // A later stage pokes the runtime that owns a remote peer. Schedule now
    // when this runtime owns the peer wrapper (same-thread delivery).
    let peer_is_local =
        with_port_table_mut(vm, |table| table.ports.contains_key(&peer_id)).unwrap_or(false);
    if peer_is_local {
        schedule_delivery(vm);
    }
    Ok(())
}

/// Whether an endpoint inbox has at least one undelivered message.
pub(crate) fn endpoint_has_pending_messages(endpoint_id: u64) -> bool {
    let Some(endpoint) = lookup_endpoint(endpoint_id) else {
        return false;
    };
    let state = endpoint
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    !state.closed && !state.inbox.is_empty()
}

/// Removes and returns all queued messages for one endpoint.
/// Worker runtimes use this for their implicit global port.
pub(crate) fn drain_endpoint_inbox(endpoint_id: u64) -> Vec<PortMessage> {
    let Some(endpoint) = lookup_endpoint(endpoint_id) else {
        return Vec::new();
    };
    let mut state = endpoint
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if state.closed {
        return Vec::new();
    }
    state.inbox.drain(..).collect()
}

fn port_post_message(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let port = port_receiver(&args)?;
    if object_is_detached(&port) {
        return Err(throw_dom_exception(
            vm,
            "The MessagePort is detached.",
            "DataCloneError",
        ));
    }
    let message = args.get(1).cloned().unwrap_or(JSValue::undefined());
    let sender_id = object_port_id(&port);
    post_message_to_peer(vm, sender_id, &message, args.get(2))?;
    Ok(JSValue::undefined())
}

fn port_start(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let port = port_receiver(&args)?;
    if object_is_detached(&port) {
        return Ok(JSValue::undefined());
    }
    let id = object_port_id(&port);
    if let Some(endpoint) = lookup_endpoint(id) {
        endpoint
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .started = true;
    }
    schedule_delivery(vm);
    Ok(JSValue::undefined())
}

fn port_close(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let port = port_receiver(&args)?;
    if object_is_detached(&port) {
        return Ok(JSValue::undefined());
    }
    let id = object_port_id(&port);
    let wrapper = JSValue::from_object(Rc::clone(&port));
    detach_port_wrapper(vm, &wrapper);
    release_endpoint(id);
    Ok(JSValue::undefined())
}

pub(crate) fn port_add_event_listener(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let port = port_receiver(&args)?;
    if object_is_detached(&port) {
        return Ok(JSValue::undefined());
    }
    let event_type = args.get(1).map(JSValue::to_string).unwrap_or_default();
    let Some(listener) = args.get(2).filter(|value| is_function(value)).cloned() else {
        return Ok(JSValue::undefined());
    };
    let mut listeners = read_listeners(&port, &event_type);
    listeners.push(listener);
    let array = vm.array_from_values(listeners);
    port.borrow_mut().set(listener_key(&event_type), array);
    if event_type == "message" {
        schedule_delivery(vm);
    }
    Ok(JSValue::undefined())
}

pub(crate) fn port_remove_event_listener(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let port = port_receiver(&args)?;
    let event_type = args.get(1).map(JSValue::to_string).unwrap_or_default();
    let Some(listener) = args.get(2).cloned() else {
        return Ok(JSValue::undefined());
    };
    let listeners: Vec<JSValue> = read_listeners(&port, &event_type)
        .into_iter()
        .filter(|existing| !existing.strict_equals(&listener))
        .collect();
    let array = vm.array_from_values(listeners);
    port.borrow_mut().set(listener_key(&event_type), array);
    Ok(JSValue::undefined())
}

pub(crate) fn port_dispatch_event(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let port = port_receiver(&args)?;
    let event = args.get(1).cloned().unwrap_or(JSValue::undefined());
    let event_type = event
        .as_object()
        .map(|object| object.borrow().get("type").to_string())
        .unwrap_or_default();
    if event_type.is_empty() {
        return Ok(JSValue::from_bool(false));
    }
    dispatch_port_event(vm, &port, &event_type, event);
    Ok(JSValue::from_bool(true))
}

/// Drains and dispatches messages for all started ports owned by this runtime.
/// Worker runtimes call this from their event loop; page runtimes use the
/// microtask job above.
pub(crate) fn run_pending_deliveries(vm: &mut VM) {
    let _ = deliver_ports(vm, Vec::new());
}
