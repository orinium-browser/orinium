//! `customElements` Web API — registers and instantiates custom element classes.
//!
//! Supports `define`, `get`, `upgrade`, and `whenDefined`.  Lifecycle callbacks
//! (`connectedCallback`, `disconnectedCallback`, `attributeChangedCallback`) are
//! dispatched when elements are added/removed from the DOM or have observed
//! attributes changed.
//!
//! `connectedCallback` fires only when an element transitions into a connected
//! state (an ancestor chain reaches a `Document`).  A detached upgrade (e.g.
//! from `createElement`, `createElementNS` (HTML namespace), or `define()` on a
//! detached node) does not fire `connectedCallback`; it fires later when the
//! element is inserted into a connected tree via `appendChild` /
//! `insertBefore`.  Insertion and removal notify the whole inserted/removed
//! subtree, and elements that are inserted without a class (`innerHTML`,
//! `cloneNode`) are upgraded on insertion, so a container holding components
//! behaves like it does in a browser.
//!
//! Upgrading an element that already carries observed attributes reports each of
//! them through `attributeChangedCallback` (with a null old value) before
//! `connectedCallback`, as the Custom Elements spec requires.

use crate::engine::html::HtmlNodeType;
use crate::engine::js::common::{dom_node, is_callable, with_host, with_host_mut};
use crate::engine::js::web_apis::dom::dom_exception::throw_dom_exception;
use crate::engine::js::{CustomElementDefinition, JsHost};
use crate::engine::tree::{NodeRef, TreeNode};
use pixi_byte::value::jsobject::JSObject;
use pixi_byte::vm::VM;
use pixi_byte::{JSError, JSResult, JSValue};
use std::cell::RefCell;
use std::rc::Rc;

// Cached JS helper for reading prototype callbacks from class constructors.
// pixi_byte class constructors are `Function` values (not `JSObject`s), so
// their `.prototype` is not accessible from native code.  The helper does
// `c.prototype[n]` — the VM resolves property access through its internal
// `user_function_object` map.
thread_local! {
    static CE_READ_CB: RefCell<Option<JSValue>> = const { RefCell::new(None) };
}

/// Wrapper property recording that the custom element constructor has run.
const CE_FAILED_FLAG: &str = "__orinium_ce_failed";
const CE_CONSTRUCTED_FLAG: &str = "__orinium_ce_constructed";
/// Wrapper property recording that `connectedCallback` was delivered and has not
/// been undone by a removal since.
///
/// Without it, re-entrant insertion (a constructor or `connectedCallback` adding
/// children to a connected node) would deliver `connectedCallback` twice for the
/// children of the node being visited.
const CE_CONNECTED_FLAG: &str = "__orinium_ce_connected";

pub(crate) fn install_custom_elements(engine: &mut pixi_byte::JSEngine) {
    // Define the JS helper in the global scope.  Must run after
    // `install_global_aliases` so `globalThis` exists.
    let _ = engine.eval(
        "var __ce_read_cb = function(c, n) { \
            if (c && c[n] !== undefined) return c[n]; \
            var p = c && c.prototype; \
            return (p && p[n] !== undefined) ? p[n] : undefined; \
        }",
    );
    if let Ok(val) = engine.eval("__ce_read_cb") {
        CE_READ_CB.with(|cell| *cell.borrow_mut() = Some(val));
    }

    // `CustomElementRegistry` interface: the singleton `customElements`
    // instance carries a `__host_has_instance__` hook so
    // `x instanceof CustomElementRegistry` works for scripts that probe the
    // interface before using the registry.
    let registry_prototype = Rc::new(RefCell::new(JSObject::new()));
    let mut registry_constructor = JSObject::new();
    // `__call__` makes `typeof CustomElementRegistry` report "function".
    registry_constructor.set(
        "__call__".to_string(),
        JSValue::from_native_function(custom_elements_construct_error),
    );
    registry_constructor.set(
        "__construct__".to_string(),
        JSValue::from_native_function(custom_elements_construct_error),
    );
    registry_constructor.define_property(
        "prototype".to_string(),
        pixi_byte::value::jsobject::Property::read_only(JSValue::from_object(Rc::clone(
            &registry_prototype,
        ))),
    );
    registry_constructor.set(
        "__host_has_instance__".to_string(),
        JSValue::from_native_function(custom_elements_has_instance),
    );

    let mut custom_elements = JSObject::with_prototype(Some(registry_prototype));
    custom_elements.set(
        "define".to_string(),
        JSValue::from_native_function(custom_elements_define),
    );
    custom_elements.set(
        "get".to_string(),
        JSValue::from_native_function(custom_elements_get),
    );
    custom_elements.set(
        "upgrade".to_string(),
        JSValue::from_native_function(custom_elements_upgrade),
    );
    custom_elements.set(
        "whenDefined".to_string(),
        JSValue::from_native_function(custom_elements_when_defined),
    );
    let mut global = engine.global_mut().borrow_mut();
    global.set(
        "CustomElementRegistry".to_string(),
        JSValue::from_object(Rc::new(RefCell::new(registry_constructor))),
    );
    global.set(
        "customElements".to_string(),
        JSValue::from_object(Rc::new(RefCell::new(custom_elements))),
    );
}

/// `new CustomElementRegistry()` is forbidden: the platform exposes exactly
/// one registry per window.
fn custom_elements_construct_error(_vm: &mut VM, _args: Vec<JSValue>) -> JSResult<JSValue> {
    Err(JSError::TypeError(
        "Illegal constructor: CustomElementRegistry cannot be constructed directly".to_string(),
    ))
}

/// `instanceof CustomElementRegistry` hook: true for the singleton registry.
fn custom_elements_has_instance(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let matches = args
        .get(1)
        .and_then(JSValue::as_object)
        .map(|object| {
            let registry = vm.global_object.borrow().get("customElements");
            registry
                .as_object()
                .is_some_and(|registry| std::rc::Rc::ptr_eq(&object, &registry))
        })
        .unwrap_or(false);
    Ok(JSValue::from_bool(matches))
}

// ---------------------------------------------------------------------------
// `customElements.define(name, constructor, options?)`
// ---------------------------------------------------------------------------

fn custom_elements_define(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    log::info!(
        target: "ytprobe",
        "customElements.define called: args.len={}, arg1={:?}, arg1_kind={:?}, arg2_kind={:?}, arg2_name={:?}, arg2_is={:?}",
        args.len(),
        args.get(1).map(JSValue::to_string),
        args.get(1).map(JSValue::kind),
        args.get(2).map(JSValue::kind),
        args.get(2).and_then(JSValue::as_object).map(|o| o.borrow().get("name").to_string()),
        args.get(2).and_then(JSValue::as_object).map(|o| o.borrow().get("is").to_string()),
    );
    // WebIDL DOMString conversion: apply ToString coercion to the name
    // argument so callers passing a non-string value (e.g. a number or
    // string-like object) are accepted rather than rejected with a TypeError.
    let name_arg = args.get(1).cloned().unwrap_or(JSValue::undefined());
    let name = name_arg.to_console_string().trim().to_ascii_lowercase();
    if name.is_empty() || !is_valid_custom_element_name(&name) {
        let msg = if name.is_empty() {
            "customElements.define requires a name string".to_string()
        } else {
            format!("The element name '{name}' is not a valid custom element name")
        };
        return if name.is_empty() {
            Err(JSError::TypeError(msg))
        } else {
            Err(throw_dom_exception(vm, &msg, "NotSupportedError"))
        };
    }
    let Some(constructor) = args.get(2).cloned() else {
        return Err(JSError::TypeError(
            "customElements.define requires a constructor".to_string(),
        ));
    };
    if !is_callable(&constructor) {
        return Err(JSError::TypeError(
            "customElements.define constructor must be callable".to_string(),
        ));
    }

    // Duplicate registration: same name already defined -> NotSupportedError.
    let already_defined =
        with_host(vm, |host| host.custom_elements.contains_key(&name)).unwrap_or(false);
    if already_defined {
        return Err(throw_dom_exception(
            vm,
            &format!(
                "Failed to execute 'define' on 'CustomElementRegistry': the name '{name}' has already been used with this registry"
            ),
            "NotSupportedError",
        ));
    }
    // Same constructor registered under a different name -> NotSupportedError.
    let constructor_used = with_host(vm, |host| {
        host.custom_elements
            .values()
            .any(|d| d.constructor.strict_equals(&constructor))
    })
    .unwrap_or(false);
    if constructor_used {
        return Err(throw_dom_exception(
            vm,
            "Failed to execute 'define' on 'CustomElementRegistry': this constructor has already been used with this registry",
            "NotSupportedError",
        ));
    }

    let connected_callback = get_prototype_callback(vm, &constructor, "connectedCallback");
    let disconnected_callback = get_prototype_callback(vm, &constructor, "disconnectedCallback");
    let attribute_changed_callback =
        get_prototype_callback(vm, &constructor, "attributeChangedCallback");
    let observed_attributes = get_observed_attributes(vm, &constructor);

    let definition = CustomElementDefinition {
        constructor: constructor.clone(),
        connected_callback,
        disconnected_callback,
        attribute_changed_callback,
        observed_attributes,
        when_defined_resolvers: Vec::new(),
    };

    with_host_mut(vm, |host| {
        host.custom_elements
            .insert(name.clone(), definition.clone());
    });

    // Upgrade existing elements with this tag name: link the class prototype
    // and run the custom element constructor per the Custom Elements spec.
    let matching_nodes: Vec<crate::engine::tree::NodeRef<crate::engine::html::HtmlNodeType>> =
        with_host(vm, |host| {
            let mut nodes = host.dom.find_all(|n| {
                n.tag_name()
                    .map(|t| t.eq_ignore_ascii_case(&name))
                    .unwrap_or(false)
            });
            for node in host.detached_nodes.values() {
                let matches = node
                    .borrow()
                    .value
                    .tag_name()
                    .map(|t| t.eq_ignore_ascii_case(&name))
                    .unwrap_or(false);
                if matches && !nodes.iter().any(|existing| Rc::ptr_eq(existing, node)) {
                    nodes.push(Rc::clone(node));
                }
            }
            for weak in host.refs.values() {
                if let Some(node) = weak.upgrade() {
                    let matches = node
                        .borrow()
                        .value
                        .tag_name()
                        .map(|t| t.eq_ignore_ascii_case(&name))
                        .unwrap_or(false);
                    if matches && !nodes.iter().any(|existing| Rc::ptr_eq(existing, &node)) {
                        nodes.push(node);
                    }
                }
            }
            nodes
        })
        .unwrap_or_default();

    for node in matching_nodes {
        upgrade_custom_element(vm, &node, &definition);
    }

    // Resolve pending `whenDefined()` promises.
    let resolvers: Vec<JSValue> = with_host_mut(vm, |host| {
        if let Some(def) = host.custom_elements.get_mut(&name) {
            std::mem::take(&mut def.when_defined_resolvers)
        } else {
            Vec::new()
        }
    })
    .unwrap_or_default();

    for resolver in resolvers {
        let _ = vm.call(resolver, JSValue::undefined(), vec![]);
    }

    Ok(JSValue::undefined())
}

// ---------------------------------------------------------------------------
// `customElements.get(name)`
// ---------------------------------------------------------------------------

fn custom_elements_get(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let name_arg = args.get(1).cloned().unwrap_or(JSValue::undefined());
    let name = name_arg.to_console_string().trim().to_ascii_lowercase();
    if name.is_empty() {
        return Ok(JSValue::undefined());
    }
    Ok(with_host(vm, |host| {
        host.custom_elements
            .get(&name)
            .map(|def| def.constructor.clone())
    })
    .flatten()
    .unwrap_or(JSValue::undefined()))
}

// ---------------------------------------------------------------------------
// `customElements.upgrade(root)`
// ---------------------------------------------------------------------------

fn custom_elements_upgrade(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let root_value = args.get(1).cloned().unwrap_or(JSValue::undefined());
    let Some(root) = dom_node(vm, &root_value) else {
        return Err(JSError::TypeError(
            "customElements.upgrade requires a Node".to_string(),
        ));
    };
    upgrade_subtree(vm, &root);
    Ok(JSValue::undefined())
}

/// Upgrades the undefined custom elements in `root`'s subtree, in tree order.
///
/// The root's subtree is exactly the set `upgrade(root)` covers, so walking it
/// is both the spec shape and much cheaper than collecting candidates from the
/// whole document (and every detached node) and then testing each one's
/// ancestors.
fn upgrade_subtree(vm: &mut VM, root: &NodeRef<HtmlNodeType>) {
    if !has_definitions(vm) {
        return;
    }
    walk_subtree(vm, root, |vm, node| {
        let Some(definition) = custom_element_definition(vm, node) else {
            return;
        };
        if !is_custom_element_constructed(vm, node) {
            upgrade_custom_element(vm, node, &definition);
        }
    });
}

/// Direct construction starts inside the registered class. Allocate the DOM
/// node without invoking the constructor a second time on insertion.
pub(crate) fn construct_element(
    vm: &mut VM,
    target: &JSValue,
    receiver: &JSValue,
) -> JSResult<JSValue> {
    let (name, document_id) = with_host(vm, |host| {
        if target.strict_equals(&JSValue::from_object(Rc::clone(&host.element_constructor))) {
            return None;
        }
        let (name, _) = host
            .custom_elements
            .iter()
            .find(|(_, definition)| definition.constructor.strict_equals(target))?;
        Some((name.clone(), host.main_document_dom_id?))
    })
    .flatten()
    .ok_or_else(|| JSError::TypeError("Illegal HTMLElement constructor".into()))?;
    let node = TreeNode::new(HtmlNodeType::Element {
        tag_name: name,
        attributes: Vec::new(),
    });
    node.borrow().set_owner_document(document_id);
    let value = super::document::expose_detached_node(vm, node)
        .ok_or_else(|| JSError::TypeError("Could not create custom element".into()))?;
    let element = value.as_object().unwrap();
    let mut wrapper = element.borrow_mut();
    wrapper.delete("constructor");
    if let Some(prototype) = receiver
        .as_object()
        .and_then(|obj| obj.borrow().get_prototype())
    {
        wrapper.set_prototype(Some(prototype));
    }
    wrapper.set(CE_CONSTRUCTED_FLAG.into(), JSValue::from_bool(true));
    Ok(value)
}

/// Upgrades an element instance to a custom element per the Custom Elements spec.
pub(crate) fn upgrade_custom_element(
    vm: &mut VM,
    node: &crate::engine::tree::NodeRef<crate::engine::html::HtmlNodeType>,
    definition: &CustomElementDefinition,
) {
    let Some(element_val) = super::document::expose_node(vm, Rc::clone(node)) else {
        return;
    };
    let Some(dom_id) = with_host(vm, |host| host.dom_id_for_node(node)).flatten() else {
        return;
    };

    if custom_element_flag(vm, dom_id, CE_FAILED_FLAG) {
        return;
    }

    let should_construct = element_val
        .as_object()
        .map(|obj| {
            if obj.borrow().get(CE_CONSTRUCTED_FLAG).to_boolean() {
                false
            } else {
                obj.borrow_mut()
                    .set(CE_CONSTRUCTED_FLAG.to_string(), JSValue::from_bool(true));
                true
            }
        })
        .unwrap_or(false);

    if should_construct {
        if let Some(class_proto) = custom_element_class_prototype(vm, definition)
            && let Some(element) = element_val.as_object()
        {
            let mut element = element.borrow_mut();
            // Let the class prototype supply this.constructor to base classes.
            element.delete("constructor");
            element.set_prototype(Some(class_proto));
        }
        with_host_mut(vm, |host| {
            host.element_construction_stack
                .push((definition.constructor.clone(), Some(element_val.clone())));
        });
        let result = vm.call_with_new_target(
            definition.constructor.clone(),
            element_val.clone(),
            vec![],
            definition.constructor.clone(),
        );
        with_host_mut(vm, |host| {
            host.element_construction_stack.pop();
        });
        if !matches!(&result, Ok(value) if value.strict_equals(&element_val)) {
            if let Err(err) = result {
                log::info!("JS error in custom element constructor: {}", err);
            }
            // The parser keeps the node in the tree, but a failed construction
            // must not expose the class or enqueue further custom reactions.
            set_custom_element_flag(vm, dom_id, CE_FAILED_FLAG, true);
            let constructor = vm.global_object.borrow().get("HTMLUnknownElement");
            if let Some(element) = element_val.as_object()
                && let Some(ctor) = constructor.as_object()
                && let Some(proto) = ctor.borrow().get("prototype").as_object()
            {
                element.borrow_mut().set_prototype(Some(proto));
                element
                    .borrow_mut()
                    .set("constructor".to_string(), constructor);
            }
            return;
        }

        // Per the Custom Elements spec, upgrading reports every observed
        // attribute the element already carries (with a null old value) before
        // `connectedCallback`.  Components that mirror attributes onto
        // properties (Polymer, Lit) rely on this to build their first frame from
        // the markup's values instead of their defaults, and the callback runs
        // synchronously here so `connectedCallback` already sees them.
        let initial_attributes: Vec<(String, String)> = {
            let borrowed = node.borrow();
            definition
                .observed_attributes
                .iter()
                .filter_map(|name| {
                    borrowed
                        .value
                        .get_attr(name)
                        .map(|value| (name.clone(), value.to_string()))
                })
                .collect()
        };
        for (name, value) in initial_attributes {
            dispatch_attribute_changed(vm, dom_id, &name, None, Some(&value), true);
        }
    }

    // `connectedCallback` fires only when the element is connected to a
    // document.  A detached upgrade (e.g. from `createElement` or `define()`
    // on a detached node) must not fire `connectedCallback`; it fires later
    // when the element is inserted into a connected tree via `appendChild` /
    // `insertBefore`.
    if is_node_connected(node) {
        fire_connected_once(vm, dom_id);
    }
}

/// Reads a boolean wrapper flag for the element with `dom_id`.
fn custom_element_flag(vm: &VM, dom_id: u64, flag: &str) -> bool {
    with_host(vm, |host| {
        host.objects
            .get(&dom_id)
            .map(|object| object.borrow().get(flag).to_boolean())
            .unwrap_or(false)
    })
    .unwrap_or(false)
}

/// Sets a boolean wrapper flag; a missing wrapper is not an error (the element
/// has never been handed to script).
fn set_custom_element_flag(vm: &mut VM, dom_id: u64, flag: &str, value: bool) {
    let _ = with_host_mut(vm, |host| {
        if let Some(object) = host.objects.get(&dom_id) {
            object
                .borrow_mut()
                .set(flag.to_string(), JSValue::from_bool(value));
        }
    });
}

// ---------------------------------------------------------------------------
// `customElements.whenDefined(name)`
// ---------------------------------------------------------------------------

fn custom_elements_when_defined(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let name_arg = args.get(1).cloned().unwrap_or(JSValue::undefined());
    let name = name_arg.to_console_string().trim().to_ascii_lowercase();
    if name.is_empty() {
        return Err(JSError::TypeError(
            "customElements.whenDefined requires a name string".to_string(),
        ));
    }
    let is_defined =
        with_host(vm, |host| host.custom_elements.contains_key(&name)).unwrap_or(false);

    if is_defined {
        return Ok(make_resolved_promise_stub());
    }

    // Create a thenable promise.  The `then` method stores the
    // onFulfilled callback in the definition's pending queue so that
    // `define()` can invoke it when the name is registered.
    //
    // We store the element name as a property on the promise object so
    // the native `then` function can read it from `this`.
    let mut promise = JSObject::new();
    promise.set("__ce_name__".to_string(), JSValue::from_string(name));
    promise.set(
        "then".to_string(),
        JSValue::from_native_function(when_defined_then),
    );

    Ok(JSValue::from_object(Rc::new(RefCell::new(promise))))
}

fn make_resolved_promise_stub() -> JSValue {
    let mut promise = JSObject::new();
    promise.set(
        "then".to_string(),
        JSValue::from_native_function(then_invoke),
    );
    JSValue::from_object(Rc::new(RefCell::new(promise)))
}

/// Resolved-promise `then`: immediately invokes the onFulfilled callback.
fn then_invoke(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let callback = args.get(1).cloned().unwrap_or(JSValue::undefined());
    if is_callable(&callback) {
        let _ = vm.call(callback, JSValue::undefined(), vec![]);
    }
    Ok(JSValue::undefined())
}

/// Native function for `whenDefined().then(callback)`.  Reads the element
/// name from `this.__ce_name__` and stores the callback in the definition's
/// pending queue.
fn when_defined_then(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let this = args.first().cloned().unwrap_or(JSValue::undefined());
    let callback = args.get(1).cloned().unwrap_or(JSValue::undefined());
    if !is_callable(&callback) {
        return Ok(JSValue::undefined());
    }
    let name = if let Some(obj) = this.as_object() {
        obj.borrow()
            .get("__ce_name__")
            .as_string()
            .unwrap_or("")
            .to_string()
    } else {
        return Ok(JSValue::undefined());
    };
    if name.is_empty() {
        return Ok(JSValue::undefined());
    }
    // If the name is already defined, invoke the callback immediately
    // (mimicking a resolved promise).
    let already_defined =
        with_host(vm, |host| host.custom_elements.contains_key(&name)).unwrap_or(false);
    if already_defined {
        let _ = vm.call(callback, JSValue::undefined(), vec![]);
        return Ok(JSValue::undefined());
    }
    // Otherwise, store for later resolution by define().
    with_host_mut(vm, |host| {
        if let Some(def) = host.custom_elements.get_mut(&name) {
            def.when_defined_resolvers.push(callback);
        }
    });
    Ok(JSValue::undefined())
}

// ---------------------------------------------------------------------------
// Prototype callback extraction
// ---------------------------------------------------------------------------

/// Reads a lifecycle callback from the constructor's `prototype` property.
///
/// For JSObject constructors (e.g. `HTMLElement`), reads directly.
/// For `class` constructors (Function values), uses the cached JS helper
/// `__ce_read_cb(constructor, propName)` which the VM resolves through
/// its internal `user_function_object` mechanism.
fn get_prototype_callback(vm: &mut VM, constructor: &JSValue, prop_name: &str) -> Option<JSValue> {
    // Fast path: JSObject constructors (e.g. HTMLElement).
    if let Some(obj) = constructor.as_object() {
        let prototype_value = obj.borrow().get("prototype");
        if let Some(prototype) = prototype_value.as_object() {
            let value = prototype.borrow().get(prop_name);
            if is_callable(&value) {
                return Some(value);
            }
        }
    }
    // Slow path: class constructors (Function values).
    let helper_fn = CE_READ_CB.with(|cell| cell.borrow().clone())?;
    let result = vm.call(
        helper_fn,
        JSValue::undefined(),
        vec![
            constructor.clone(),
            JSValue::from_string(prop_name.to_string()),
        ],
    );
    match result {
        Ok(value) if is_callable(&value) => Some(value),
        _ => None,
    }
}

/// Reads the `observedAttributes` static property from a constructor.
/// For class constructors, this is a `static` property on the constructor
/// itself (not on the prototype).
fn get_observed_attributes(vm: &mut VM, constructor: &JSValue) -> Vec<String> {
    // Fast path: JSObject constructors — read directly.
    if let Some(obj) = constructor.as_object() {
        let attrs_value = obj.borrow().get("observedAttributes");
        let result = extract_string_array(&attrs_value);
        if !result.is_empty() {
            return result;
        }
    }
    // Slow path: class constructors (Function values).
    // The JS helper reads `c[n]` first (static properties), then
    // `c.prototype[n]` (instance methods).
    let helper_fn = match CE_READ_CB.with(|cell| cell.borrow().clone()) {
        Some(f) => f,
        None => return Vec::new(),
    };
    let result = vm.call(
        helper_fn,
        JSValue::undefined(),
        vec![
            constructor.clone(),
            JSValue::from_string("observedAttributes".to_string()),
        ],
    );
    match result {
        Ok(value) => extract_string_array(&value),
        _ => Vec::new(),
    }
}

fn extract_string_array(value: &JSValue) -> Vec<String> {
    let Some(obj) = value.as_object() else {
        return Vec::new();
    };
    let obj_ref = obj.borrow();
    let len = obj_ref.get("length").as_number().unwrap_or(0.0) as usize;
    (0..len)
        .filter_map(|i| {
            let key = i.to_string();
            let val = obj_ref.get(&key);
            val.as_string().map(str::to_string)
        })
        .collect()
}

/// Walks up the ancestor chain from `node` and returns `true` if a `Document`
/// node is reached, meaning the node is connected to a document.
pub(crate) fn is_node_connected(node: &NodeRef<HtmlNodeType>) -> bool {
    let mut current = Some(Rc::clone(node));
    while let Some(n) = current {
        if matches!(n.borrow().value, HtmlNodeType::Document) {
            return true;
        }
        current = n.borrow().parent();
    }
    false
}

/// Whether any custom element definition is registered at all.
///
/// Insertion and removal run on every DOM mutation, so pages that never define a
/// custom element must not pay for a subtree walk.
fn has_definitions(vm: &VM) -> bool {
    with_host(vm, |host| !host.custom_elements.is_empty()).unwrap_or(false)
}

/// Looks a tag up in the registry, without allocating for a lowercase name.
///
/// These walks run over every node of an inserted/removed subtree, and the
/// parser and `createElement` already lowercase HTML tags, so lowering a name
/// is the exception rather than the rule.
fn definition_for_tag<'a>(host: &'a JsHost, tag: &str) -> Option<&'a CustomElementDefinition> {
    if tag.bytes().any(|byte| byte.is_ascii_uppercase()) {
        host.custom_elements.get(&tag.to_ascii_lowercase())
    } else {
        host.custom_elements.get(tag)
    }
}

/// The definition registered for the node's tag, if any.
fn custom_element_definition(
    vm: &VM,
    node: &NodeRef<HtmlNodeType>,
) -> Option<CustomElementDefinition> {
    with_host(vm, |host| {
        let borrowed = node.borrow();
        definition_for_tag(host, borrowed.value.tag_name()?).cloned()
    })
    .flatten()
}

/// Whether the node is an element whose tag has a registered definition.
fn is_defined_custom_element(vm: &VM, node: &NodeRef<HtmlNodeType>) -> bool {
    with_host(vm, |host| {
        let borrowed = node.borrow();
        borrowed
            .value
            .tag_name()
            .is_some_and(|tag| definition_for_tag(host, tag).is_some())
    })
    .unwrap_or(false)
}

/// The DOM id of the node's JS wrapper, if it has one.
fn wrapper_dom_id(vm: &VM, node: &NodeRef<HtmlNodeType>) -> Option<u64> {
    with_host(vm, |host| host.dom_id_for_node(node)).flatten()
}

/// Whether the custom element constructor already ran for this node.
fn is_custom_element_constructed(vm: &VM, node: &NodeRef<HtmlNodeType>) -> bool {
    wrapper_dom_id(vm, node)
        .is_some_and(|dom_id| custom_element_flag(vm, dom_id, CE_CONSTRUCTED_FLAG))
}

/// Delivers `connectedCallback` for one connection, at most once.
fn fire_connected_once(vm: &mut VM, dom_id: u64) {
    if custom_element_flag(vm, dom_id, CE_FAILED_FLAG)
        || custom_element_flag(vm, dom_id, CE_CONNECTED_FLAG)
    {
        return;
    }
    set_custom_element_flag(vm, dom_id, CE_CONNECTED_FLAG, true);
    fire_lifecycle_callback(vm, dom_id, |d| d.connected_callback.clone());
}

/// Visits `root` and its descendants in tree order.
fn walk_subtree(
    vm: &mut VM,
    root: &NodeRef<HtmlNodeType>,
    mut visit: impl FnMut(&mut VM, &NodeRef<HtmlNodeType>),
) {
    let mut stack = vec![Rc::clone(root)];
    while let Some(node) = stack.pop() {
        visit(vm, &node);
        // Read the children after `visit`: a constructor may add its own.
        let children: Vec<_> = node.borrow().children().to_vec();
        stack.extend(children.into_iter().rev());
    }
}

/// Runs the insertion steps for a subtree: every element whose name is defined
/// is upgraded if needed and then told it became connected, in tree order.
///
/// Only the inserted node itself used to be notified, so inserting a container
/// that held components (a cloned template, `innerHTML` markup, a wrapper div)
/// left every nested component un-upgraded and unrendered.
pub(crate) fn notify_subtree_connected(vm: &mut VM, root: &NodeRef<HtmlNodeType>) {
    if !is_node_connected(root) || !has_definitions(vm) {
        return;
    }
    walk_subtree(vm, root, |vm, node| {
        let Some(definition) = custom_element_definition(vm, node) else {
            return;
        };
        match wrapper_dom_id(vm, node) {
            // Constructed already: only the connection reaction is missing.
            Some(dom_id) if custom_element_flag(vm, dom_id, CE_CONSTRUCTED_FLAG) => {
                fire_connected_once(vm, dom_id)
            }
            _ => upgrade_custom_element(vm, node, &definition),
        }
    });
}

/// Runs the removal steps for a detached subtree: every custom element that is
/// currently connected is told it became disconnected, in tree order.
///
/// A component's nested elements belong to it, so removing the host removes
/// them too; notifying only the host left nested components' listeners and
/// timers alive after their host was gone.
pub(crate) fn notify_subtree_disconnected(vm: &mut VM, root: &NodeRef<HtmlNodeType>) {
    if !has_definitions(vm) {
        return;
    }
    walk_subtree(vm, root, |vm, node| {
        if !is_defined_custom_element(vm, node) {
            return;
        }
        let Some(dom_id) = wrapper_dom_id(vm, node) else {
            return;
        };
        if custom_element_flag(vm, dom_id, CE_CONNECTED_FLAG) {
            set_custom_element_flag(vm, dom_id, CE_CONNECTED_FLAG, false);
            fire_disconnected_callback(vm, dom_id);
        }
    });
}

// ---------------------------------------------------------------------------
// Lifecycle callback dispatch (called from element.rs)
// ---------------------------------------------------------------------------

/// Links an element wrapper to its custom element class prototype, returning
/// the class prototype on success.
pub(crate) fn link_custom_element_prototype(
    _element: &Rc<RefCell<JSObject>>,
    definition: &CustomElementDefinition,
) -> Option<Rc<RefCell<JSObject>>> {
    custom_element_class_prototype_fast(definition)
}

/// Returns the class `prototype` object of a custom element constructor so the
/// element instance can inherit its methods.
///
/// Tries the fast path (reading `.prototype` as a regular property) first,
/// then falls back to the `__ce_read_cb` helper for class constructors whose
/// prototype is stored in the VM's internal function-object map.
pub(crate) fn custom_element_class_prototype(
    vm: &mut VM,
    definition: &CustomElementDefinition,
) -> Option<Rc<RefCell<JSObject>>> {
    // Fast path: JSObject constructors (e.g. HTMLElement).
    if let Some(obj) = definition.constructor.as_object() {
        let prototype = obj.borrow().get("prototype");
        if let Some(proto) = prototype.as_object() {
            return Some(Rc::clone(&proto));
        }
    }
    // Slow path: class constructors (Function values).  The VM resolves
    // `.prototype` through its internal `user_function_object` map.
    let helper_fn = CE_READ_CB.with(|cell| cell.borrow().clone())?;
    let result = vm.call(
        helper_fn,
        JSValue::undefined(),
        vec![
            definition.constructor.clone(),
            JSValue::from_string("prototype".to_string()),
        ],
    );
    match result {
        Ok(value) => value.as_object(),
        _ => None,
    }
}

/// Fast-path-only variant used by `expose_node_inner` which only has `&VM`
/// (no `&mut VM` available for the slow-path `vm.call`).
fn custom_element_class_prototype_fast(
    definition: &CustomElementDefinition,
) -> Option<Rc<RefCell<JSObject>>> {
    let constructor = &definition.constructor;
    let prototype = constructor.as_object()?.borrow().get("prototype");
    prototype.as_object()
}

/// Dispatches `disconnectedCallback` on a custom element after removal.
pub(crate) fn fire_disconnected_callback(vm: &mut VM, dom_id: u64) {
    fire_lifecycle_callback(vm, dom_id, |d| d.disconnected_callback.clone());
}

/// Generic lifecycle callback dispatcher using stored callbacks from the
/// custom element definition.
fn fire_lifecycle_callback(
    vm: &mut VM,
    dom_id: u64,
    extract: impl FnOnce(&CustomElementDefinition) -> Option<JSValue>,
) {
    let tag_name = with_host(vm, |host| {
        host.refs
            .get(&dom_id)
            .and_then(|w| w.upgrade())
            .and_then(|node| node.borrow().value.tag_name().map(str::to_ascii_lowercase))
    })
    .flatten();

    let Some(tag_name) = tag_name else { return };

    let callback_and_obj = with_host(vm, |host| {
        let definition = host.custom_elements.get(&tag_name)?;
        let callback = extract(definition)?;
        let element_obj = host.objects.get(&dom_id).cloned()?;
        Some((callback, element_obj))
    })
    .flatten();

    let Some((callback, element_obj)) = callback_and_obj else {
        return;
    };

    if let Err(err) = vm.call(
        callback,
        JSValue::from_object(Rc::clone(&element_obj)),
        vec![],
    ) {
        // A page can throw a plain object (Polymer and Closure both do); print
        // the Error-shaped fields instead of the useless `[object Object]`.
        if let pixi_byte::JSError::Thrown(value) = &err
            && let Some(object) = value.as_object()
        {
            let object = object.borrow();
            let details = ["name", "message", "stack"]
                .iter()
                .map(|key| format!("{key}={}", object.get(key).to_console_string()))
                .collect::<Vec<_>>()
                .join(" | ");
            log::info!("JS error in lifecycle callback for <{tag_name}>: {details}");
        } else {
            log::info!("JS error in lifecycle callback for <{tag_name}>: {err}");
        }
    }
}

/// Dispatches `attributeChangedCallback` on a custom element when an observed
/// attribute is set or removed.  Per spec, `oldValue` is `null` when the
/// attribute is set for the first time.
pub(crate) fn fire_attribute_changed_callback(
    vm: &mut VM,
    dom_id: u64,
    attribute_name: &str,
    old_value: Option<&str>,
    new_value: Option<&str>,
) {
    dispatch_attribute_changed(vm, dom_id, attribute_name, old_value, new_value, false);
}

/// Delivers `attributeChangedCallback` for an observed attribute.
///
/// Attribute mutations defer to the microtask queue so the callback never runs
/// while the native that changed the attribute still holds a borrow of the
/// element. An upgrade reports its existing attributes synchronously instead,
/// because `connectedCallback` must already see them.
fn dispatch_attribute_changed(
    vm: &mut VM,
    dom_id: u64,
    attribute_name: &str,
    old_value: Option<&str>,
    new_value: Option<&str>,
    sync: bool,
) {
    if custom_element_flag(vm, dom_id, CE_FAILED_FLAG) {
        return;
    }
    let tag_name = with_host(vm, |host| {
        host.refs
            .get(&dom_id)
            .and_then(|w| w.upgrade())
            .and_then(|node| node.borrow().value.tag_name().map(str::to_ascii_lowercase))
    })
    .flatten();

    let Some(tag_name) = tag_name else { return };
    let definition = with_host(vm, |host| host.custom_elements.get(&tag_name).cloned()).flatten();
    let Some(definition) = definition else {
        return;
    };

    // A wrapper can be exposed before its constructor has run (for example a
    // node inside a template fragment). Do not deliver attribute reactions yet;
    // the upgrade reports the attributes the element carries at that time.
    if !sync && !custom_element_flag(vm, dom_id, CE_CONSTRUCTED_FLAG) {
        return;
    }

    // Only fire if the attribute is in observedAttributes.
    if !definition
        .observed_attributes
        .iter()
        .any(|a| a == attribute_name)
    {
        return;
    }

    let Some(callback) = definition.attribute_changed_callback else {
        return;
    };

    let element_obj = with_host(vm, |host| host.objects.get(&dom_id).cloned()).flatten();
    let Some(element_obj) = element_obj else {
        return;
    };

    // Per spec: oldValue is null (not empty string) when the attribute didn't
    // exist before the call.
    let old_js = match old_value {
        Some(v) => JSValue::from_string(v.to_string()),
        None => JSValue::null(),
    };
    let new_js = match new_value {
        Some(v) => JSValue::from_string(v.to_string()),
        None => JSValue::null(),
    };

    let this = JSValue::from_object(Rc::clone(&element_obj));
    let callback_args = vec![
        JSValue::from_string(attribute_name.to_string()),
        old_js,
        new_js,
    ];
    if sync {
        if let Err(err) = vm.call(callback, this, callback_args) {
            log::info!("JS error in attributeChangedCallback: {}", err);
        }
    } else {
        vm.enqueue_job(callback, this, callback_args);
    }
}

/// Reserved custom element names per the HTML spec (MathML + SVG elements that
// must not be redefined as custom elements).
const RESERVED_CUSTOM_ELEMENT_NAMES: &[&str] = &[
    "annotation-xml",
    "color-profile",
    "font-face",
    "font-face-src",
    "font-face-uri",
    "font-face-format",
    "font-face-name",
    "missing-glyph",
];

/// Validates a custom element name per the HTML spec.
///
/// A valid custom element name must:
/// - contain an ASCII hyphen (`-`),
/// - consist only of ASCII lowercase alphanumerics and hyphens,
/// - start with a lowercase letter,
/// - not be a reserved name (MathML/SVG element names).
fn is_valid_custom_element_name(name: &str) -> bool {
    if name.is_empty() || !name.contains('-') {
        return false;
    }
    if RESERVED_CUSTOM_ELEMENT_NAMES.contains(&name) {
        return false;
    }
    let mut chars = name.chars();
    // Must start with a lowercase ASCII letter.
    match chars.next() {
        Some(c) if c.is_ascii_lowercase() => {}
        _ => return false,
    }
    // Remaining chars must be ASCII alphanumeric or hyphen.
    chars.all(|c| c.is_ascii_alphanumeric() || c == '-')
}
