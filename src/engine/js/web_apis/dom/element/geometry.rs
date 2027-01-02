//! Element geometry, layout metrics, scrolling, and fullscreen APIs.

use super::*;

pub(crate) fn element_layout_size(vm: &VM, value: &JSValue) -> Option<(f64, f64)> {
    let node = dom_node(vm, value)?;
    let node = node.borrow();
    let tag = node.value.tag_name()?;
    let is_slick_list = node.value.get_attr("class").is_some_and(|classes| {
        classes
            .split_whitespace()
            .any(|class| class == "slick-list")
    });
    let viewport = with_host(vm, |host| host.viewport).unwrap_or((800.0, 600.0));
    let default = match tag {
        "canvas" => (300.0, 150.0),
        "html" | "body" => viewport,
        _ if is_slick_list => (800.0, 0.0),
        _ => (0.0, 0.0),
    };
    let attr = |name: &str, fallback: f64| {
        node.value
            .get_attr(name)
            .and_then(|value| value.parse::<f64>().ok())
            .filter(|value| value.is_finite() && *value >= 0.0)
            .unwrap_or(fallback)
    };
    let mut size = (attr("width", default.0), attr("height", default.1));
    if let Some(style) = node.value.get_attr("style") {
        for declaration in style.split(';') {
            let Some((name, value)) = declaration.split_once(':') else {
                continue;
            };
            let Some(value) = value.trim().strip_suffix("px") else {
                continue;
            };
            let Ok(value) = value.trim().parse::<f64>() else {
                continue;
            };
            if !value.is_finite() || value < 0.0 {
                continue;
            }
            match name.trim().to_ascii_lowercase().as_str() {
                "width" => size.0 = value,
                "height" => size.1 = value,
                _ => {}
            }
        }
    }
    Some(size)
}

pub(crate) fn element_layout_metrics(vm: &VM, value: &JSValue) -> Option<JsLayoutMetrics> {
    let node = dom_node(vm, value)?;
    let node_key = Rc::as_ptr(&node) as usize;
    let dom_id = node_dom_id(value);
    with_host(vm, |host| {
        dom_id
            .and_then(|id| host.layout_metrics_by_dom_id.get(&id).copied())
            .or_else(|| host.layout_metrics.get(&node_key).copied())
    })
    .flatten()
}

pub(super) fn measured_or_fallback(
    vm: &VM,
    value: &JSValue,
    measured: impl FnOnce(JsLayoutMetrics) -> f64,
    fallback: impl FnOnce((f64, f64)) -> f64,
) -> f64 {
    if let Some(metrics) = element_layout_metrics(vm, value) {
        return measured(metrics);
    }
    // Force a synchronous style/layout flush when geometry is read before
    // the first committed layout so the browser thread recomputes metrics.
    mark_dom_dirty(vm);
    element_layout_size(vm, value).map(fallback).unwrap_or(0.0)
}

pub(super) fn measurement_receiver(args: &[JSValue]) -> &JSValue {
    args.first().unwrap_or(&UNDEFINED)
}

pub(super) fn get_element_client_width(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    Ok(JSValue::from_number(
        measured_or_fallback(
            vm,
            measurement_receiver(&args),
            |metrics| metrics.client_width,
            |size| size.0,
        )
        .round(),
    ))
}

pub(super) fn get_element_client_height(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    Ok(JSValue::from_number(
        measured_or_fallback(
            vm,
            measurement_receiver(&args),
            |metrics| metrics.client_height,
            |size| size.1,
        )
        .round(),
    ))
}

pub(super) fn get_element_offset_width(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    Ok(JSValue::from_number(
        measured_or_fallback(
            vm,
            measurement_receiver(&args),
            |metrics| metrics.offset_width,
            |size| size.0,
        )
        .round(),
    ))
}

pub(super) fn get_element_offset_height(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    Ok(JSValue::from_number(
        measured_or_fallback(
            vm,
            measurement_receiver(&args),
            |metrics| metrics.offset_height,
            |size| size.1,
        )
        .round(),
    ))
}

pub(super) fn get_element_offset_left(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let receiver = measurement_receiver(&args);
    let metrics = element_layout_metrics(vm, receiver);
    let value = metrics.map(|m| m.offset_left).unwrap_or(0.0);
    if metrics.is_none() {
        mark_dom_dirty(vm);
    }
    Ok(JSValue::from_number(value.round()))
}

pub(super) fn get_element_offset_top(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let receiver = measurement_receiver(&args);
    let metrics = element_layout_metrics(vm, receiver);
    let value = metrics.map(|m| m.offset_top).unwrap_or(0.0);
    if metrics.is_none() {
        mark_dom_dirty(vm);
    }
    Ok(JSValue::from_number(value.round()))
}

/// `Element.prototype.getAnimations()` — returns the CSS animations/transitions
/// running on this element. The engine does not run the CSS animation timeline,
/// so the list is always empty (matching an element with no active animations).
pub(super) fn element_get_animations(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    if dom_node(vm, args.first().unwrap_or(&UNDEFINED)).is_none() {
        return Err(throw_dom_exception(
            vm,
            "getAnimations called on incompatible receiver",
            "TypeMismatchError",
        ));
    }
    Ok(vm.array_from_values(Vec::new()))
}

/// `Element.prototype.requestFullscreen()` — this engine has no fullscreen
/// presentation state, so the request resolves without firing
/// `fullscreenchange` (the element is treated as already displayed).
pub(super) fn element_request_fullscreen(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    if dom_node(vm, args.first().unwrap_or(&UNDEFINED)).is_none() {
        return Err(throw_dom_exception(
            vm,
            "requestFullscreen called on incompatible receiver",
            "TypeMismatchError",
        ));
    }
    let receiver = args.first().cloned().unwrap_or(JSValue::undefined());
    with_host_mut(vm, |host| {
        host.fullscreen_element = node_dom_id(&receiver);
    });
    resolved_promise(vm, JSValue::undefined())
}

/// `Element.prototype.scrollIntoView([arg])` — accepts the boolean or options
/// bag form and marks the runtime dirty so a relayout includes the scroll.
pub(super) fn element_scroll_into_view(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    if dom_node(vm, args.first().unwrap_or(&UNDEFINED)).is_none() {
        return Err(throw_dom_exception(
            vm,
            "scrollIntoView called on incompatible receiver",
            "TypeMismatchError",
        ));
    }
    // The argument is ignored: without a scroll container the element is
    // already in view.
    mark_dom_dirty(vm);
    Ok(JSValue::undefined())
}

/// `Element.prototype.scrollTo(x, y)` / `scrollTo(options)` (also used for
/// `scroll()` and `scrollBy()`). Accepts both call shapes, validates options,
/// and flags a relayout so scroll-driven layout state refreshes.
pub(super) fn element_scroll_to(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    if dom_node(vm, args.first().unwrap_or(&UNDEFINED)).is_none() {
        return Err(throw_dom_exception(
            vm,
            "scrollTo called on incompatible receiver",
            "TypeMismatchError",
        ));
    }
    if let Some(options) = args.get(1).and_then(JSValue::as_object) {
        for name in ["left", "top"] {
            let value = options.borrow().get(name);
            if !value.is_undefined() && value.to_number().is_nan() {
                return Err(JSError::TypeError(
                    "Failed to construct 'ScrollToOptions': The provided double value is non-finite"
                        .to_string(),
                ));
            }
        }
    }
    mark_dom_dirty(vm);
    Ok(JSValue::undefined())
}

pub(crate) fn make_dom_rect(left: f64, top: f64, width: f64, height: f64) -> JSValue {
    let mut rect = JSObject::new();
    for (name, value) in [
        ("x", left),
        ("y", top),
        ("left", left),
        ("top", top),
        ("width", width),
        ("height", height),
        ("right", left + width),
        ("bottom", top + height),
    ] {
        rect.define_property(
            name.to_string(),
            Property::read_only(JSValue::from_number(value)),
        );
    }
    JSValue::from_object(Rc::new(RefCell::new(rect)))
}

pub(super) fn get_bounding_client_rect(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let receiver = measurement_receiver(&args);
    if dom_node(vm, receiver).is_none() {
        return Err(JSError::TypeError(
            "getBoundingClientRect called on incompatible receiver".to_string(),
        ));
    }
    let (left, top, width, height) = element_layout_metrics(vm, receiver).map_or_else(
        || {
            mark_dom_dirty(vm);
            let (width, height) = element_layout_size(vm, receiver).unwrap_or_default();
            (0.0, 0.0, width, height)
        },
        |metrics| {
            (
                metrics.rect_left,
                metrics.rect_top,
                metrics.rect_width,
                metrics.rect_height,
            )
        },
    );
    Ok(make_dom_rect(left, top, width, height))
}
