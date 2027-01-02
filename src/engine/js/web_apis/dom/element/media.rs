//! HTML media element state, properties, playback methods and events.

use super::*;
use crate::engine::js::common::settled_promise;
use crate::engine::js::{JsMediaCommand, MediaElementState};

/// Returns the DOM id when `this` is a media element (`<audio>` or `<video>`).
fn media_dom_id(vm: &VM, args: &[JSValue]) -> Option<u64> {
    let this = args.first()?;
    let dom_id = node_dom_id(this)?;
    let node = dom_node(vm, this)?;
    let is_media = matches!(
        node.borrow().value.tag_name(),
        Some("audio") | Some("video")
    );
    is_media.then_some(dom_id)
}

/// The source URL of a media element: its `src` attribute, or the first
/// `<source src>` child.
fn media_source(node: &NodeRef<HtmlNodeType>) -> String {
    let borrow = node.borrow();
    if let Some(src) = borrow.value.get_attr("src") {
        let trimmed = src.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    let child = borrow.children().iter().find_map(|child| {
        let child = child.borrow();
        (child.value.tag_name() == Some("source"))
            .then(|| {
                child
                    .value
                    .get_attr("src")
                    .map(str::trim)
                    .map(str::to_string)
            })
            .flatten()
            .filter(|src| !src.is_empty())
    });
    child.unwrap_or_default()
}

fn read_state<R>(vm: &VM, dom_id: u64, f: impl FnOnce(&MediaElementState) -> R) -> Option<R> {
    with_host(vm, |host| host.media_elements.get(&dom_id).map(f)).flatten()
}

/// Current state of the media element in `args`, or its defaults.
fn media_state(vm: &VM, args: &[JSValue]) -> MediaElementState {
    media_dom_id(vm, args)
        .and_then(|dom_id| read_state(vm, dom_id, |state| *state))
        .unwrap_or_default()
}

fn update_state<R>(
    vm: &mut VM,
    dom_id: u64,
    f: impl FnOnce(&mut MediaElementState) -> R,
) -> Option<R> {
    with_host_mut(vm, |host| f(host.media_elements.entry(dom_id).or_default()))
}

fn push_command(vm: &mut VM, command: JsMediaCommand) {
    let _ = with_host_mut(vm, |host| host.media_commands.push(command));
}

fn media_error_object(name: &str, message: &str) -> JSObject {
    let mut error = JSObject::new();
    error.set("name".to_string(), JSValue::from_string(name.to_string()));
    error.set(
        "message".to_string(),
        JSValue::from_string(message.to_string()),
    );
    error
}

/// Builds a non-bubbling event and runs capture/target/bubble propagation on
/// `this`. Media events do not bubble.
fn dispatch_media_event(vm: &mut VM, this: &JSValue, event_type: &str) {
    let Some(target) = this.as_object() else {
        return;
    };
    let mut event = JSObject::new();
    event.set(
        "type".to_string(),
        JSValue::from_string(event_type.to_string()),
    );
    event.set("bubbles".to_string(), JSValue::from_bool(false));
    event.set("cancelable".to_string(), JSValue::from_bool(false));
    event.set("composed".to_string(), JSValue::from_bool(false));
    event.set("defaultPrevented".to_string(), JSValue::from_bool(false));
    event.set("cancelBubble".to_string(), JSValue::from_bool(false));
    event.set("eventPhase".to_string(), JSValue::from_number(0.0));
    event.set("timeStamp".to_string(), JSValue::from_number(0.0));
    event.set("target".to_string(), JSValue::null());
    event.set("currentTarget".to_string(), JSValue::null());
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
    let target_obj = Rc::clone(&target);
    let path = vec![Rc::clone(&target_obj)];
    let _ = super::events::propagate_event(vm, &target_obj, &event, path, false);
}

pub(super) fn get_media_paused(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    Ok(JSValue::from_bool(media_state(vm, &args).paused))
}

pub(super) fn get_media_ended(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    Ok(JSValue::from_bool(media_state(vm, &args).ended))
}

pub(super) fn get_media_duration(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    Ok(JSValue::from_number(media_state(vm, &args).duration))
}

pub(super) fn get_media_ready_state(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    Ok(JSValue::from_number(f64::from(
        media_state(vm, &args).ready_state,
    )))
}

pub(super) fn get_media_current_time(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    Ok(JSValue::from_number(media_state(vm, &args).current_time))
}

pub(super) fn set_media_current_time(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(dom_id) = media_dom_id(vm, &args) else {
        return Ok(JSValue::undefined());
    };
    let Some(value) = args
        .get(1)
        .map(JSValue::to_number)
        .filter(|value| value.is_finite() && *value >= 0.0)
    else {
        return Ok(JSValue::undefined());
    };
    let duration = read_state(vm, dom_id, |state| state.duration).unwrap_or(0.0);
    let time = if duration > 0.0 {
        value.min(duration)
    } else {
        value
    };
    update_state(vm, dom_id, |state| state.current_time = time);
    push_command(vm, JsMediaCommand::Seek { dom_id, time });
    Ok(JSValue::undefined())
}

pub(super) fn get_media_volume(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    Ok(JSValue::from_number(media_state(vm, &args).volume))
}

pub(super) fn set_media_volume(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(dom_id) = media_dom_id(vm, &args) else {
        return Ok(JSValue::undefined());
    };
    let Some(value) = args
        .get(1)
        .map(JSValue::to_number)
        .filter(|value| value.is_finite())
    else {
        return Ok(JSValue::undefined());
    };
    update_state(vm, dom_id, |state| state.volume = value.clamp(0.0, 1.0));
    Ok(JSValue::undefined())
}

pub(super) fn get_media_muted(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    Ok(JSValue::from_bool(media_state(vm, &args).muted))
}

pub(super) fn set_media_muted(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(dom_id) = media_dom_id(vm, &args) else {
        return Ok(JSValue::undefined());
    };
    let muted = args.get(1).map(JSValue::to_boolean).unwrap_or(false);
    update_state(vm, dom_id, |state| state.muted = muted);
    Ok(JSValue::undefined())
}

pub(super) fn element_media_play(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let this = args.first().unwrap_or(&UNDEFINED).clone();
    let Some(dom_id) = media_dom_id(vm, &args) else {
        return Err(JSError::TypeError(
            "play called on incompatible receiver".to_string(),
        ));
    };
    let source = dom_node(vm, &this)
        .map(|node| media_source(&node))
        .unwrap_or_default();
    if source.is_empty() {
        let error = media_error_object(
            "NotSupportedError",
            "The media element has no source to play.",
        );
        return settled_promise(vm, true, JSValue::from_object(Rc::new(RefCell::new(error))));
    }
    update_state(vm, dom_id, |state| {
        state.paused = false;
        state.ended = false;
    });
    push_command(vm, JsMediaCommand::Play { dom_id });
    dispatch_media_event(vm, &this, "play");
    dispatch_media_event(vm, &this, "playing");
    resolved_promise(vm, JSValue::undefined())
}

pub(super) fn element_media_pause(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let this = args.first().unwrap_or(&UNDEFINED).clone();
    let Some(dom_id) = media_dom_id(vm, &args) else {
        return Err(JSError::TypeError(
            "pause called on incompatible receiver".to_string(),
        ));
    };
    let was_paused = read_state(vm, dom_id, |state| state.paused).unwrap_or(true);
    if !was_paused {
        update_state(vm, dom_id, |state| state.paused = true);
        push_command(vm, JsMediaCommand::Pause { dom_id });
        dispatch_media_event(vm, &this, "pause");
    }
    Ok(JSValue::undefined())
}

pub(super) fn element_media_load(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(dom_id) = media_dom_id(vm, &args) else {
        return Err(JSError::TypeError(
            "load called on incompatible receiver".to_string(),
        ));
    };
    update_state(vm, dom_id, |state| *state = MediaElementState::default());
    push_command(vm, JsMediaCommand::Load { dom_id });
    Ok(JSValue::undefined())
}

/// Resets the media state when a script changes `src` on a media element.
pub(super) fn reset_media_element_for_src(vm: &mut VM, element: &JSValue) {
    let Some(node) = dom_node(vm, element) else {
        return;
    };
    let is_media = matches!(
        node.borrow().value.tag_name(),
        Some("audio") | Some("video")
    );
    if !is_media {
        return;
    }
    let Some(dom_id) = node_dom_id(element) else {
        return;
    };
    update_state(vm, dom_id, |state| *state = MediaElementState::default());
    if !media_source(&node).is_empty() {
        push_command(vm, JsMediaCommand::Load { dom_id });
    }
}
