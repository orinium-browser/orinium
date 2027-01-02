//! Document event listener registration.

use super::*;

pub(crate) fn add_document_event_listener(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(event_type) = args.get(1).and_then(JSValue::as_string_owned) else {
        return Ok(JSValue::undefined());
    };
    let Some(listener) = args.get(2).filter(|value| is_callable(value)).cloned() else {
        return Ok(JSValue::undefined());
    };

    let options = args.get(3).and_then(JSValue::as_object);
    let once = options
        .as_ref()
        .map(|object| object.borrow().get("once").to_boolean())
        .unwrap_or(false);
    let signal = options.as_ref().map(|object| object.borrow().get("signal"));

    let signal_aborted = signal.as_ref().map(signal_is_aborted).unwrap_or(false);

    let _ = with_host_mut(vm, |host| {
        if signal_aborted {
            return;
        }
        let listeners = host
            .document_event_listeners
            .entry(event_type.clone())
            .or_default();
        if !listeners
            .iter()
            .any(|candidate| candidate.listener.strict_equals(&listener))
        {
            listeners.push(DocumentEventListener {
                listener: listener.clone(),
                once,
            });
        }
    });

    // A listener bound to an already-aborted signal is never registered.
    if signal_aborted {
        return Ok(JSValue::undefined());
    }

    // When the signal aborts, drop this listener so it is never invoked.
    if let Some(signal_rc) = signal.as_ref().and_then(JSValue::as_object) {
        let handler = JSValue::from_bound_function(BoundFunctionData::new(
            JSValue::from_native_function(remove_document_event_listener),
            JSValue::undefined(),
            vec![JSValue::from_string(event_type), listener],
        ));
        let add_listener = signal_rc.borrow().get("addEventListener");
        if is_callable(&add_listener) {
            let _ = vm.call(
                add_listener,
                JSValue::from_object(Rc::clone(&signal_rc)),
                vec![JSValue::from_string("abort".to_string()), handler],
            );
        }
    }

    Ok(JSValue::undefined())
}

pub(crate) fn remove_document_event_listener(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(event_type) = args.get(1).and_then(JSValue::as_string) else {
        return Ok(JSValue::undefined());
    };
    let Some(listener) = args.get(2) else {
        return Ok(JSValue::undefined());
    };
    let _ = with_host_mut(vm, |host| {
        if let Some(listeners) = host.document_event_listeners.get_mut(event_type) {
            listeners.retain(|candidate| !candidate.listener.strict_equals(listener));
        }
    });
    Ok(JSValue::undefined())
}
