//! Element event dispatch, listeners, click, and focus APIs.

use super::*;

pub(crate) fn element_dispatch_event(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(target) = args.first().and_then(JSValue::as_object) else {
        return Err(JSError::TypeError(
            "dispatchEvent called on incompatible receiver".to_string(),
        ));
    };
    let Some(event) = args.get(1).and_then(JSValue::as_object) else {
        return Err(JSError::TypeError(
            "dispatchEvent requires an Event".to_string(),
        ));
    };
    let event_type = event.borrow().get("type").to_string();
    if event_type.is_empty() {
        return Err(JSError::TypeError(
            "Event type must not be empty".to_string(),
        ));
    }

    let target_obj = Rc::clone(&target);
    let composed = event.borrow().get("composed").to_boolean();

    // Build the ancestor path of exposed JS objects: [target, ..., root].
    // Track shadow-root boundaries so that non-composed events stop at the
    // shadow boundary and composedPath() reflects the correct path.
    let mut path: Vec<Rc<RefCell<JSObject>>> = vec![Rc::clone(&target_obj)];
    let mut composed_path: Vec<Rc<RefCell<JSObject>>> = vec![Rc::clone(&target_obj)];
    let mut stopped_at_shadow = false;
    if let Some(mut node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) {
        loop {
            let parent = node.borrow().parent();
            let Some(parent) = parent else { break };
            // Detect crossing from a normal node into a shadow root.
            let crossing_into_shadow =
                matches!(parent.borrow().value, HtmlNodeType::ShadowRoot { .. })
                    && !matches!(node.borrow().value, HtmlNodeType::ShadowRoot { .. });
            node = parent;
            if let Some(object) =
                expose_node(vm, Rc::clone(&node)).and_then(|value| value.as_object())
            {
                path.push(Rc::clone(&object));
                composed_path.push(Rc::clone(&object));
            }
            // For non-composed events, stop at the shadow boundary: do not
            // include nodes above the shadow root, and remember we stopped.
            if !composed && crossing_into_shadow {
                stopped_at_shadow = true;
                break;
            }
        }
    }

    // Set __composedPath on the event object.
    let path_values: Vec<JSValue> = composed_path
        .iter()
        .map(|obj| JSValue::from_object(Rc::clone(obj)))
        .collect();
    event.borrow_mut().set(
        "__composedPath".to_string(),
        vm.array_from_values(path_values),
    );

    propagate_event(vm, &target_obj, &event, path, stopped_at_shadow)
}

/// Runs the capture/target/bubble propagation for an event whose `target` is
/// `target_obj` and whose ancestor path (target first) is `path`.
///
/// `stopped_at_shadow` is true when the path was truncated at a shadow boundary
/// because the event is not composed. In that case, listeners above the shadow
/// root should see the shadow host as the event target (retargeting).
pub(super) fn propagate_event(
    vm: &mut VM,
    target_obj: &Rc<RefCell<JSObject>>,
    event: &Rc<RefCell<JSObject>>,
    path: Vec<Rc<RefCell<JSObject>>>,
    stopped_at_shadow: bool,
) -> JSResult<JSValue> {
    let event_type = event.borrow().get("type").to_string();
    let bubbles = event.borrow().get("bubbles").to_boolean();

    // Reset propagation state for this dispatch.
    event.borrow_mut().set(
        "__orinium_immediate_propagation_stopped".to_string(),
        JSValue::from_bool(false),
    );
    event
        .borrow_mut()
        .set("cancelBubble".to_string(), JSValue::from_bool(false));
    event.borrow_mut().set(
        "target".to_string(),
        JSValue::from_object(Rc::clone(target_obj)),
    );
    event
        .borrow_mut()
        .set("__orinium_bubbles".to_string(), JSValue::from_bool(bubbles));

    // The retarget target is the shadow host (last element in the path) when
    // the event was stopped at a shadow boundary.
    let retarget_target = if stopped_at_shadow { path.last() } else { None };

    // Capture phase: from the root down to (but excluding) the target.
    for ancestor in path.iter().skip(1).rev() {
        if event_flag(event, "cancelBubble") {
            break;
        }
        dispatch_at_phase(
            vm,
            ancestor,
            event,
            &event_type,
            1, /* capture */
            retarget_target,
        )?;
    }

    // Target phase: the target's own handlers (both capturing and bubbling).
    if !event_flag(event, "cancelBubble") {
        dispatch_at_phase(
            vm,
            target_obj,
            event,
            &event_type,
            2, /* target */
            None,
        )?;
    }

    // Bubble phase: from the target's ancestors up to the root.
    if bubbles {
        for ancestor in path.iter().skip(1) {
            if event_flag(event, "cancelBubble") {
                break;
            }
            dispatch_at_phase(
                vm,
                ancestor,
                event,
                &event_type,
                3, /* bubble */
                retarget_target,
            )?;
        }
    }

    Ok(JSValue::from_bool(!event_flag(event, "defaultPrevented")))
}

/// Invokes the listeners/pending on-element handlers stored on `current` during
/// the given propagation phase.
///
/// `phase` is `1` (capture), `2` (target) or `3` (bubble). During capture only
/// capturing listeners run; during bubble only non-capturing listeners run; the
/// target runs both, plus any inline `on<type>` handler.
///
/// `retarget_target` is `Some(host)` when the event is not composed and crossed
/// a shadow boundary; listeners outside the shadow tree see `host` as `event.target`
/// instead of the original target inside the shadow tree.
pub(super) fn dispatch_at_phase(
    vm: &mut VM,
    current: &Rc<RefCell<JSObject>>,
    event: &Rc<RefCell<JSObject>>,
    event_type: &str,
    phase: u8,
    retarget_target: Option<&Rc<RefCell<JSObject>>>,
) -> JSResult<()> {
    let current_js = JSValue::from_object(Rc::clone(current));
    event
        .borrow_mut()
        .set("currentTarget".to_string(), current_js.clone());
    event
        .borrow_mut()
        .set("eventPhase".to_string(), JSValue::from_number(phase as f64));

    // Retarget `target` when crossing a shadow boundary for non-composed events.
    if phase != 2
        && let Some(retarget) = retarget_target
    {
        event.borrow_mut().set(
            "target".to_string(),
            JSValue::from_object(Rc::clone(retarget)),
        );
    }

    let dom_id = node_dom_id(&current_js).unwrap_or(0);
    if dom_id == 0 {
        return Ok(());
    }
    let listeners = with_host(vm, |host| {
        host.element_event_listeners
            .get(&dom_id)
            .and_then(|events| events.get(event_type))
            .cloned()
            .unwrap_or_default()
    })
    .unwrap_or_default();

    if phase == 2 {
        let handler = current.borrow().get(&format!("on{event_type}"));
        if is_callable(&handler) {
            vm.call(
                handler,
                current_js.clone(),
                vec![JSValue::from_object(Rc::clone(event))],
            )?;
        }
    }

    for (listener, capture) in listeners {
        if event_flag(event, "__orinium_immediate_propagation_stopped") {
            break;
        }
        if (phase == 1 && !capture) || (phase == 3 && capture) {
            continue;
        }
        vm.call(
            listener,
            current_js.clone(),
            vec![JSValue::from_object(Rc::clone(event))],
        )?;
    }

    // stopImmediatePropagation halts all remaining propagation.
    if event_flag(event, "__orinium_immediate_propagation_stopped") {
        event
            .borrow_mut()
            .set("cancelBubble".to_string(), JSValue::from_bool(true));
    }
    Ok(())
}

/// The DOM `element.click()` method: synthesizes a bubbling click event
/// (detail 1) and dispatches it through the capture/bubble propagation engine.
pub(super) fn element_click(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(target) = args.first().and_then(JSValue::as_object) else {
        return Ok(JSValue::undefined());
    };
    // A checkbox or radio updates its checkedness as part of the activation
    // behaviour, which is what makes it observable through `:checked`.
    let clicked = dom_node(vm, args.first().unwrap_or(&JSValue::undefined()));
    if let Some(node) = &clicked {
        run_form_control_activation(node);
        mark_dom_dirty(vm);
    }
    let mut event = JSObject::new();
    event.set(
        "type".to_string(),
        JSValue::from_string("click".to_string()),
    );
    event.set("bubbles".to_string(), JSValue::from_bool(true));
    event.set("cancelable".to_string(), JSValue::from_bool(true));
    // Populate the primary-button fields expected by delegated MouseEvent
    // consumers, including React's click plugin.
    event.set("composed".to_string(), JSValue::from_bool(true));
    event.set("detail".to_string(), JSValue::from_number(1.0));
    event.set("button".to_string(), JSValue::from_number(0.0));
    event.set("buttons".to_string(), JSValue::from_number(0.0));
    event.set("which".to_string(), JSValue::from_number(1.0));
    event.set("defaultPrevented".to_string(), JSValue::from_bool(false));
    event.set("cancelBubble".to_string(), JSValue::from_bool(false));
    event.set("eventPhase".to_string(), JSValue::from_number(0.0));
    event.set(
        "preventDefault".to_string(),
        JSValue::from_native_function(super::super::events::event_prevent_default),
    );
    event.set(
        "stopPropagation".to_string(),
        JSValue::from_native_function(super::super::events::event_stop_propagation),
    );
    event.set(
        "stopImmediatePropagation".to_string(),
        JSValue::from_native_function(super::super::events::event_stop_immediate_propagation),
    );
    let event = Rc::new(RefCell::new(event));

    // Build the ancestor path (target first) like element_dispatch_event.
    let target_obj = Rc::clone(&target);
    let mut path: Vec<Rc<RefCell<JSObject>>> = vec![Rc::clone(&target_obj)];
    if let Some(mut node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) {
        loop {
            let parent = node.borrow().parent();
            let Some(parent) = parent else { break };
            node = parent;
            if let Some(object) =
                expose_node(vm, Rc::clone(&node)).and_then(|value| value.as_object())
            {
                path.push(object);
            }
        }
    }
    let allowed = propagate_event(vm, &target_obj, &event, path, false)?;
    if allowed.to_boolean()
        && let Some(node) = clicked
    {
        activate_submit_button(vm, &node)?;
    }
    Ok(allowed)
}

pub(super) fn focus_element(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(dom_id) = node_dom_id(args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::undefined());
    };
    let _ = with_host_mut(vm, |host| {
        host.active_element = Some(dom_id);
    });
    Ok(JSValue::undefined())
}

pub(super) fn blur_element(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(dom_id) = node_dom_id(args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::undefined());
    };
    let _ = with_host_mut(vm, |host| {
        if host.active_element == Some(dom_id) {
            host.active_element = None;
        }
    });
    Ok(JSValue::undefined())
}

pub(super) fn add_element_event_listener(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(dom_id) = node_dom_id(args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::undefined());
    };
    let Some(event_type) = args.get(1).and_then(JSValue::as_string_owned) else {
        return Ok(JSValue::undefined());
    };
    let Some(listener) = args.get(2).filter(|value| is_callable(value)).cloned() else {
        return Ok(JSValue::undefined());
    };
    let capture = args.get(3).is_some_and(|v| match v.as_object() {
        Some(o) => o.borrow().get("capture").to_boolean(),
        None => v.as_boolean() == Some(true),
    });

    let _ = with_host_mut(vm, |host| {
        let listeners = host
            .element_event_listeners
            .entry(dom_id)
            .or_default()
            .entry(event_type.clone())
            .or_default();
        if !listeners
            .iter()
            .any(|(candidate, c)| c == &capture && candidate.strict_equals(&listener))
        {
            listeners.push((listener, capture));
        }
    });
    Ok(JSValue::undefined())
}

pub(super) fn remove_element_event_listener(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(dom_id) = node_dom_id(args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::undefined());
    };
    let Some(event_type) = args.get(1).and_then(JSValue::as_string) else {
        return Ok(JSValue::undefined());
    };
    let Some(listener) = args.get(2) else {
        return Ok(JSValue::undefined());
    };
    let _ = with_host_mut(vm, |host| {
        if let Some(listeners) = host
            .element_event_listeners
            .get_mut(&dom_id)
            .and_then(|events| events.get_mut(event_type))
        {
            listeners.retain(|(candidate, _)| !candidate.strict_equals(listener));
        }
    });
    Ok(JSValue::undefined())
}
