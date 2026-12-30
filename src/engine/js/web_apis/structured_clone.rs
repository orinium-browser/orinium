//! Thread-safe value snapshots for `structuredClone` and cross-thread messages.
//!
//! [`SerializedValue`] is a plain `Send` tree. It contains no `JSValue`, `Rc`,
//! or DOM reference, so later worker stages can move it across threads.
//! Cycles and shared references use [`SerializedValue::BackRef`]: the index is
//! the pre-order number of the container that first held the object.
//! Values outside the supported set raise a `DataCloneError` DOMException.

use crate::engine::js::common::interface_object;
use crate::engine::js::web_apis::dom::dom_exception::throw_dom_exception;
use crate::engine::js::web_apis::{encoding, file};
use pixi_byte::value::jsobject::JSObject;
use pixi_byte::value::jsvalue::JsValueKind;
use pixi_byte::vm::VM;
use pixi_byte::{JSError, JSResult, JSValue};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

/// A `Send` snapshot of a JavaScript value.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum SerializedValue {
    Undefined,
    Null,
    Bool(bool),
    Number(f64),
    String(String),
    BigInt(String),
    Array(Vec<SerializedValue>),
    Object(Vec<(String, SerializedValue)>),
    Map(Vec<(SerializedValue, SerializedValue)>),
    Set(Vec<SerializedValue>),
    Date(f64),
    ArrayBuffer(Vec<u8>),
    TypedArray { kind: String, bytes: Vec<u8> },
    Blob { data: String, mime: String },
    /// A MessagePort transferred with this value. Holds the native endpoint id.
    TransferredPort(u64),
    /// Reference to an earlier container at this pre-order index.
    BackRef(usize),
}

/// MessagePort wrappers adopted while deserializing one value or message.
#[derive(Default)]
pub(crate) struct PortTransfers {
    pub(crate) ports: HashMap<u64, JSValue>,
}

/// Why a value cannot be cloned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DataCloneError {
    pub(crate) message: String,
}

impl DataCloneError {
    pub(crate) fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

/// Installs `structuredClone` on the global object.
pub(crate) fn install_structured_clone(engine: &mut pixi_byte::JSEngine) {
    engine.global_mut().borrow_mut().set(
        "structuredClone".to_string(),
        JSValue::from_native_function(structured_clone),
    );
}

fn structured_clone(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let value = args.get(1).cloned().unwrap_or(JSValue::undefined());
    let transfer_value = {
        let options = args.get(2).and_then(JSValue::as_object);
        options.map(|options| options.borrow().get("transfer"))
    };
    let transfer_list = transfer_value
        .as_ref()
        .filter(|value| !value.is_undefined() && !value.is_null());
    let transfer_ports = match super::message_channel::take_transfer_ports(transfer_list) {
        Ok(ports) => ports,
        Err(error) => return Err(throw_dom_exception(vm, &error.message, "DataCloneError")),
    };
    let transfer_ids: Vec<u64> = transfer_ports.iter().map(|(id, _)| *id).collect();
    let serialized = match serialize_value_with_transfers(vm, &value, &transfer_ids) {
        Ok(serialized) => serialized,
        Err(error) => return Err(throw_dom_exception(vm, &error.message, "DataCloneError")),
    };
    // Detach the sender wrappers only after serialization succeeded.
    for (_, wrapper) in &transfer_ports {
        super::message_channel::detach_port_wrapper(vm, wrapper);
    }
    let mut transfers = PortTransfers::default();
    deserialize_value_with_transfers(vm, &serialized, &mut transfers)
}

/// Converts a JavaScript value into a `Send` snapshot.
/// Kept as the transfer-free entry point for later worker stages.
#[allow(dead_code)]
pub(crate) fn serialize_value(
    vm: &VM,
    value: &JSValue,
) -> Result<SerializedValue, DataCloneError> {
    serialize_value_with_transfers(vm, value, &[])
}

/// Like [`serialize_value`], but MessagePort wrappers whose endpoint ids are
/// listed in `transferable_ports` become [`SerializedValue::TransferredPort`].
pub(crate) fn serialize_value_with_transfers(
    vm: &VM,
    value: &JSValue,
    transferable_ports: &[u64],
) -> Result<SerializedValue, DataCloneError> {
    let mut state = Serializer {
        ids: HashMap::new(),
        next_id: 0,
        transferable: transferable_ports.iter().copied().collect(),
    };
    serialize(vm, value, &mut state)
}

/// Rebuilds a JavaScript value from a snapshot.
#[allow(dead_code)]
pub(crate) fn deserialize_value(vm: &mut VM, value: &SerializedValue) -> JSResult<JSValue> {
    let mut transfers = PortTransfers::default();
    deserialize_value_with_transfers(vm, value, &mut transfers)
}

/// Like [`deserialize_value`], collecting adopted MessagePort wrappers in
/// `transfers` so a message's `ports` array can reuse the same wrappers.
pub(crate) fn deserialize_value_with_transfers(
    vm: &mut VM,
    value: &SerializedValue,
    transfers: &mut PortTransfers,
) -> JSResult<JSValue> {
    let mut state = Deserializer { refs: Vec::new() };
    deserialize(vm, value, &mut state, transfers)
}

struct Serializer {
    ids: HashMap<usize, usize>,
    next_id: usize,
    transferable: HashSet<u64>,
}

struct Deserializer {
    refs: Vec<JSValue>,
}

/// Registers a container on first visit. Returns `Err(id)` when the object was
/// already seen, so the caller emits a `BackRef` instead of a copy.
fn register_container(
    state: &mut Serializer,
    object: &Rc<RefCell<JSObject>>,
) -> Result<usize, usize> {
    let key = Rc::as_ptr(object) as usize;
    if let Some(&id) = state.ids.get(&key) {
        return Err(id);
    }
    let id = state.next_id;
    state.next_id += 1;
    state.ids.insert(key, id);
    Ok(id)
}

fn has_prototype_of(vm: &VM, object: &Rc<RefCell<JSObject>>, constructor: &str) -> bool {
    let Some(prototype) = object.borrow().get_prototype() else {
        return false;
    };
    let expected = {
        let global = vm.global_object.borrow();
        global
            .get(constructor)
            .as_object()
            .and_then(|ctor| ctor.borrow().get("prototype").as_object())
    };
    matches!(expected, Some(expected) if Rc::ptr_eq(&prototype, &expected))
}

fn serialize(
    vm: &VM,
    value: &JSValue,
    state: &mut Serializer,
) -> Result<SerializedValue, DataCloneError> {
    match value.kind() {
        JsValueKind::Undefined => Ok(SerializedValue::Undefined),
        JsValueKind::Null => Ok(SerializedValue::Null),
        JsValueKind::Boolean => Ok(SerializedValue::Bool(
            value.as_boolean().unwrap_or(false),
        )),
        JsValueKind::Number => Ok(SerializedValue::Number(
            value.as_number().unwrap_or(f64::NAN),
        )),
        JsValueKind::BigInt => {
            let text = value
                .as_bigint()
                .map(|bigint| bigint.to_string())
                .unwrap_or_default();
            Ok(SerializedValue::BigInt(text))
        }
        JsValueKind::String => Ok(SerializedValue::String(
            value.as_string_owned().unwrap_or_default(),
        )),
        JsValueKind::Symbol => Err(DataCloneError::new("Symbol value could not be cloned.")),
        JsValueKind::Function
        | JsValueKind::ArrowFunction
        | JsValueKind::NativeFunction
        | JsValueKind::BoundFunction => {
            Err(DataCloneError::new("Function could not be cloned."))
        }
        JsValueKind::Object => serialize_object(vm, value, state),
    }
}

fn serialize_object(
    vm: &VM,
    value: &JSValue,
    state: &mut Serializer,
) -> Result<SerializedValue, DataCloneError> {
    let Some(object) = value.as_object() else {
        return Err(DataCloneError::new("Value could not be cloned."));
    };

    // MessagePort wrappers are transferable, not cloneable.
    if let Some(port_id) = super::message_channel::port_id(value) {
        if super::message_channel::is_port_detached(value) {
            return Err(DataCloneError::new("MessagePort is detached."));
        }
        if !state.transferable.contains(&port_id) {
            return Err(DataCloneError::new(
                "MessagePort could not be cloned; transfer it in the transfer list.",
            ));
        }
        if let Err(id) = register_container(state, &object) {
            return Ok(SerializedValue::BackRef(id));
        }
        return Ok(SerializedValue::TransferredPort(port_id));
    }

    // Host callables (`__call__`/`__construct__`) are functions. Check the
    // concrete function kinds: `JSValue::is_callable` also reports plain
    // objects, which would reject an ordinary object that owns a property
    // named `__call__`.
    let host_callable = {
        let borrowed = object.borrow();
        let is_function = |value: &JSValue| {
            matches!(
                value.kind(),
                JsValueKind::Function
                    | JsValueKind::ArrowFunction
                    | JsValueKind::NativeFunction
                    | JsValueKind::BoundFunction
            )
        };
        is_function(&borrowed.get("__call__")) || is_function(&borrowed.get("__construct__"))
    };
    if host_callable {
        return Err(DataCloneError::new("Function could not be cloned."));
    }

    let is_proxy = object.borrow().has_own_property("__proxy_target__");
    if is_proxy {
        return Err(DataCloneError::new("Proxy object could not be cloned."));
    }

    let is_dom_node = {
        let borrowed = object.borrow();
        borrowed.has_own_property("__orinium_dom_id")
            && borrowed.get("__orinium_dom_id").as_number().is_some()
    };
    if is_dom_node {
        return Err(DataCloneError::new("DOM node could not be cloned."));
    }

    if let Some((data, mime)) = file::blob_snapshot(value) {
        return Ok(SerializedValue::Blob { data, mime });
    }

    let date_millis = {
        let borrowed = object.borrow();
        if borrowed.has_own_property("__date_value__") {
            borrowed.get("__date_value__").as_number()
        } else {
            None
        }
    };
    if let Some(millis) = date_millis {
        return Ok(SerializedValue::Date(millis));
    }

    let collection_count = {
        let borrowed = object.borrow();
        if borrowed.has_own_property("__collection_count") {
            Some(borrowed.get("__collection_count").to_number().max(0.0) as usize)
        } else {
            None
        }
    };
    if let Some(count) = collection_count {
        if has_prototype_of(vm, &object, "Map") {
            if let Err(id) = register_container(state, &object) {
                return Ok(SerializedValue::BackRef(id));
            }
            let entries: Vec<(JSValue, JSValue)> = {
                let borrowed = object.borrow();
                let mut entries = Vec::new();
                for index in 0..count {
                    if borrowed
                        .get(&format!("__collection_present_{index}"))
                        .as_boolean()
                        == Some(true)
                    {
                        entries.push((
                            borrowed.get(&format!("__collection_key_{index}")),
                            borrowed.get(&format!("__collection_value_{index}")),
                        ));
                    }
                }
                entries
            };
            let mut pairs = Vec::with_capacity(entries.len());
            for (key, entry_value) in entries {
                let key = serialize(vm, &key, state)?;
                let entry_value = serialize(vm, &entry_value, state)?;
                pairs.push((key, entry_value));
            }
            return Ok(SerializedValue::Map(pairs));
        }
        if has_prototype_of(vm, &object, "Set") {
            if let Err(id) = register_container(state, &object) {
                return Ok(SerializedValue::BackRef(id));
            }
            let values: Vec<JSValue> = {
                let borrowed = object.borrow();
                (0..count)
                    .filter(|index| {
                        borrowed
                            .get(&format!("__collection_present_{index}"))
                            .as_boolean()
                            == Some(true)
                    })
                    .map(|index| borrowed.get(&format!("__collection_key_{index}")))
                    .collect()
            };
            let mut items = Vec::with_capacity(values.len());
            for item in values {
                items.push(serialize(vm, &item, state)?);
            }
            return Ok(SerializedValue::Set(items));
        }
        return Err(DataCloneError::new(
            "WeakMap, WeakSet, and other collections could not be cloned.",
        ));
    }

    let is_array = object.borrow().is_array();
    if is_array {
        if let Err(id) = register_container(state, &object) {
            return Ok(SerializedValue::BackRef(id));
        }
        let items: Vec<JSValue> = {
            let borrowed = object.borrow();
            let length = borrowed.get("length").to_number().max(0.0) as usize;
            (0..length).map(|index| borrowed.get_index(index)).collect()
        };
        let mut out = Vec::with_capacity(items.len());
        for item in items {
            out.push(serialize(vm, &item, state)?);
        }
        return Ok(SerializedValue::Array(out));
    }

    if let Some(bytes) = encoding::array_buffer_snapshot(value) {
        return Ok(SerializedValue::ArrayBuffer(bytes));
    }
    if let Some((kind, bytes)) = encoding::typed_array_snapshot(value) {
        return Ok(SerializedValue::TypedArray { kind, bytes });
    }

    let instance_tag = {
        let borrowed = object.borrow();
        if borrowed.has_own_property("__instance_tag__") {
            Some(
                borrowed
                    .get("__instance_tag__")
                    .as_string_owned()
                    .unwrap_or_default(),
            )
        } else {
            None
        }
    };
    if let Some(tag) = instance_tag {
        let label = if tag.is_empty() {
            "Host object".to_string()
        } else {
            format!("{tag} object")
        };
        return Err(DataCloneError::new(format!("{label} could not be cloned.")));
    }

    if has_prototype_of(vm, &object, "Promise") {
        return Err(DataCloneError::new("Promise object could not be cloned."));
    }
    if has_prototype_of(vm, &object, "RegExp") {
        return Err(DataCloneError::new("RegExp object could not be cloned."));
    }

    // Host interfaces outside the supported set carry internal markers.
    let has_internal_marker = {
        let borrowed = object.borrow();
        borrowed.own_property_names().iter().any(|key| {
            key.starts_with("__orinium_")
                || key.starts_with("__message_port")
                || key.starts_with("__collection_")
                || key.starts_with("__segmenter_")
                || key == "__date_value__"
                || key == "__instance_tag__"
                || key == "__proxy_target__"
                || key == "__proxy_handler__"
        })
    };
    if has_internal_marker {
        return Err(DataCloneError::new("This object could not be cloned."));
    }

    if let Err(id) = register_container(state, &object) {
        return Ok(SerializedValue::BackRef(id));
    }
    let pairs: Vec<(String, JSValue)> = {
        let borrowed = object.borrow();
        borrowed
            .keys()
            .into_iter()
            .map(|key| {
                let property = borrowed.get(&key);
                (key, property)
            })
            .collect()
    };
    let mut properties = Vec::with_capacity(pairs.len());
    for (key, child) in pairs {
        properties.push((key, serialize(vm, &child, state)?));
    }
    Ok(SerializedValue::Object(properties))
}

fn deserialize(
    vm: &mut VM,
    value: &SerializedValue,
    state: &mut Deserializer,
    transfers: &mut PortTransfers,
) -> JSResult<JSValue> {
    match value {
        SerializedValue::Undefined => Ok(JSValue::undefined()),
        SerializedValue::Null => Ok(JSValue::null()),
        SerializedValue::Bool(boolean) => Ok(JSValue::from_bool(*boolean)),
        SerializedValue::Number(number) => Ok(JSValue::from_number(*number)),
        SerializedValue::String(text) => Ok(JSValue::from_string(text.clone())),
        SerializedValue::BigInt(text) => {
            let constructor = { vm.global_object.borrow().get("BigInt") };
            vm.call(
                constructor,
                JSValue::undefined(),
                vec![JSValue::from_string(text.clone())],
            )
        }
        SerializedValue::BackRef(index) => state.refs.get(*index).cloned().ok_or_else(|| {
            JSError::InternalError("structured clone: reference to a missing value".to_string())
        }),
        SerializedValue::TransferredPort(id) => {
            let wrapper = super::message_channel::adopt_port(vm, *id)?;
            transfers.ports.insert(*id, wrapper.clone());
            state.refs.push(wrapper.clone());
            Ok(wrapper)
        }
        SerializedValue::Date(millis) => {
            let mut object = interface_object(vm, "Date");
            object.set(
                "__date_value__".to_string(),
                JSValue::from_number(*millis),
            );
            Ok(JSValue::from_object(Rc::new(RefCell::new(object))))
        }
        SerializedValue::ArrayBuffer(bytes) => {
            Ok(encoding::make_array_buffer_from_bytes(bytes.clone()))
        }
        SerializedValue::TypedArray { kind, bytes } => {
            encoding::make_typed_array_from_bytes(vm, kind, bytes.clone())
        }
        SerializedValue::Blob { data, mime } => {
            Ok(JSValue::from_object(file::make_blob(vm, data.clone(), mime.clone())))
        }
        SerializedValue::Array(items) => {
            let array = vm.array_from_values(Vec::new());
            state.refs.push(array.clone());
            let mut children = Vec::with_capacity(items.len());
            for item in items {
                children.push(deserialize(vm, item, state, transfers)?);
            }
            if let Some(object) = array.as_object() {
                let mut object = object.borrow_mut();
                for (index, child) in children.into_iter().enumerate() {
                    object.set_index(index, child);
                }
            }
            Ok(array)
        }
        SerializedValue::Object(properties) => {
            let object = Rc::new(RefCell::new(JSObject::with_prototype(Some(Rc::clone(
                &vm.object_prototype,
            )))));
            let result = JSValue::from_object(Rc::clone(&object));
            state.refs.push(result.clone());
            for (key, child) in properties {
                let child = deserialize(vm, child, state, transfers)?;
                object.borrow_mut().set(key.clone(), child);
            }
            Ok(result)
        }
        SerializedValue::Map(entries) => {
            let object = Rc::new(RefCell::new(interface_object(vm, "Map")));
            let result = JSValue::from_object(Rc::clone(&object));
            state.refs.push(result.clone());
            let mut count = 0usize;
            for (key, entry_value) in entries {
                let key = deserialize(vm, key, state, transfers)?;
                let entry_value = deserialize(vm, entry_value, state, transfers)?;
                let mut borrowed = object.borrow_mut();
                borrowed.set(format!("__collection_key_{count}"), key);
                borrowed.set(format!("__collection_value_{count}"), entry_value);
                borrowed.set(
                    format!("__collection_present_{count}"),
                    JSValue::from_bool(true),
                );
                count += 1;
            }
            object.borrow_mut().set(
                "__collection_count".to_string(),
                JSValue::from_number(count as f64),
            );
            Ok(result)
        }
        SerializedValue::Set(values) => {
            let object = Rc::new(RefCell::new(interface_object(vm, "Set")));
            let result = JSValue::from_object(Rc::clone(&object));
            state.refs.push(result.clone());
            let mut count = 0usize;
            for item in values {
                let item = deserialize(vm, item, state, transfers)?;
                let mut borrowed = object.borrow_mut();
                borrowed.set(format!("__collection_key_{count}"), item.clone());
                borrowed.set(format!("__collection_value_{count}"), item);
                borrowed.set(
                    format!("__collection_present_{count}"),
                    JSValue::from_bool(true),
                );
                count += 1;
            }
            object.borrow_mut().set(
                "__collection_count".to_string(),
                JSValue::from_number(count as f64),
            );
            Ok(result)
        }
    }
}
