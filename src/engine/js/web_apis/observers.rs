use crate::engine::js::common::{dom_node, is_callable, node_dom_id, with_host, with_host_mut};
use crate::engine::js::web_apis::dom::element::{
    element_layout_metrics, element_layout_size, make_dom_rect,
};
use pixi_byte::value::jsobject::{JSObject, Property};
use pixi_byte::vm::VM;
use pixi_byte::{JSError, JSResult, JSValue};
use std::cell::RefCell;
use std::rc::Rc;

// --- MutationObserver ---

const MUTATION_OBSERVER_CALLBACK: &str = "__orinium_mutation_observer_callback";
const MUTATION_OBSERVER_SCHEDULED: &str = "__orinium_mutation_observer_scheduled";

pub(crate) fn install_mutation_observer(engine: &mut pixi_byte::JSEngine) {
    let mut constructor = JSObject::new();
    constructor.set(
        "__construct__".to_string(),
        JSValue::from_native_function(mutation_observer_constructor),
    );
    engine.global_mut().borrow_mut().set(
        "MutationObserver".to_string(),
        JSValue::from_object(Rc::new(RefCell::new(constructor))),
    );
}

fn mutation_observer_constructor(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let callback = args.get(1).cloned().unwrap_or(JSValue::undefined());
    if !is_callable(&callback) {
        return Err(JSError::TypeError(
            "MutationObserver callback must be callable".to_string(),
        ));
    }
    let mut observer = JSObject::new();
    observer.set(MUTATION_OBSERVER_CALLBACK.to_string(), callback);
    observer.set(
        "observe".to_string(),
        JSValue::from_native_function(mutation_observer_observe),
    );
    observer.set(
        "disconnect".to_string(),
        JSValue::from_native_function(mutation_observer_disconnect),
    );
    observer.set(
        "takeRecords".to_string(),
        JSValue::from_native_function(mutation_observer_take_records),
    );
    Ok(JSValue::from_object(Rc::new(RefCell::new(observer))))
}

fn mutation_observer_observe(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    if !args.get(1).is_some_and(JSValue::is_object) {
        return Err(JSError::TypeError(
            "MutationObserver.observe target must be a Node".to_string(),
        ));
    }
    let Some(observer) = args.first().and_then(JSValue::as_object) else {
        return Err(JSError::TypeError(
            "MutationObserver.observe called on an invalid receiver".to_string(),
        ));
    };
    if !observer
        .borrow()
        .get(MUTATION_OBSERVER_SCHEDULED)
        .to_boolean()
    {
        let callback = observer.borrow().get(MUTATION_OBSERVER_CALLBACK);
        observer.borrow_mut().set(
            MUTATION_OBSERVER_SCHEDULED.to_string(),
            JSValue::from_bool(true),
        );
        vm.enqueue_job(
            callback,
            JSValue::undefined(),
            vec![
                vm.array_from_values(Vec::new()),
                JSValue::from_object(Rc::clone(&observer)),
            ],
        );
    }
    Ok(JSValue::undefined())
}

fn mutation_observer_disconnect(_vm: &mut VM, _args: Vec<JSValue>) -> JSResult<JSValue> {
    Ok(JSValue::undefined())
}

fn mutation_observer_take_records(vm: &mut VM, _args: Vec<JSValue>) -> JSResult<JSValue> {
    Ok(vm.array_from_values(Vec::new()))
}

// --- ResizeObserver ---

const RESIZE_OBSERVER_CALLBACK: &str = "__orinium_resize_observer_callback";
/// Per-observer storage key: maps target dom_id (as string) -> target JSValue.
const RESIZE_OBSERVER_OBSERVATIONS: &str = "__orinium_resize_observations";

pub(crate) fn install_resize_observer(engine: &mut pixi_byte::JSEngine) {
    let mut constructor = JSObject::new();
    constructor.set(
        "__construct__".to_string(),
        JSValue::from_native_function(resize_observer_constructor),
    );
    engine.global_mut().borrow_mut().set(
        "ResizeObserver".to_string(),
        JSValue::from_object(Rc::new(RefCell::new(constructor))),
    );
}

fn resize_observer_constructor(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let callback = args.get(1).cloned().unwrap_or(JSValue::undefined());
    if !is_callable(&callback) {
        return Err(JSError::TypeError(
            "ResizeObserver callback must be callable".to_string(),
        ));
    }
    let mut observer = JSObject::new();
    observer.set(RESIZE_OBSERVER_CALLBACK.to_string(), callback);
    observer.set(
        RESIZE_OBSERVER_OBSERVATIONS.to_string(),
        JSValue::from_object(Rc::new(RefCell::new(JSObject::new()))),
    );
    observer.set(
        "observe".to_string(),
        JSValue::from_native_function(resize_observer_observe),
    );
    observer.set(
        "unobserve".to_string(),
        JSValue::from_native_function(resize_observer_unobserve),
    );
    observer.set(
        "disconnect".to_string(),
        JSValue::from_native_function(resize_observer_disconnect),
    );
    Ok(JSValue::from_object(Rc::new(RefCell::new(observer))))
}

fn resize_observer_observe(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(observer) = args.first().and_then(JSValue::as_object) else {
        return Err(JSError::TypeError(
            "ResizeObserver.observe called on an invalid receiver".to_string(),
        ));
    };
    let Some(target) = args.get(1).cloned() else {
        return Err(JSError::TypeError(
            "ResizeObserver.observe target must be an Element".to_string(),
        ));
    };
    let Some(dom_id) = node_dom_id(&target) else {
        return Err(JSError::TypeError(
            "ResizeObserver.observe target must be an Element".to_string(),
        ));
    };
    let Some((width, height)) = element_layout_size(vm, &target) else {
        return Err(JSError::TypeError(
            "ResizeObserver.observe target must be an Element".to_string(),
        ));
    };
    // Register the target in this observer's subscription list (dedup by dom_id).
    if let Some(observations) = observer
        .borrow()
        .get(RESIZE_OBSERVER_OBSERVATIONS)
        .as_object()
    {
        let key = dom_id.to_string();
        if observations.borrow().get(&key).kind()
            == pixi_byte::value::jsvalue::JsValueKind::Undefined
        {
            observations.borrow_mut().set(key, target.clone());
        }
    }
    let mut entry = JSObject::new();
    entry.define_property("target".to_string(), Property::read_only(target));
    entry.define_property(
        "contentRect".to_string(),
        Property::read_only(make_dom_rect(0.0, 0.0, width, height)),
    );
    let callback = observer.borrow().get(RESIZE_OBSERVER_CALLBACK);
    vm.enqueue_job(
        callback,
        JSValue::undefined(),
        vec![
            vm.array_from_values(vec![JSValue::from_object(Rc::new(RefCell::new(entry)))]),
            JSValue::from_object(Rc::clone(&observer)),
        ],
    );
    Ok(JSValue::undefined())
}

/// `observer.unobserve(target)` — removes the target from this observer's
/// subscription list so it no longer produces resize entries.
fn resize_observer_unobserve(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(observer) = args.first().and_then(JSValue::as_object) else {
        return Err(JSError::TypeError(
            "ResizeObserver.unobserve called on an invalid receiver".to_string(),
        ));
    };
    let Some(target) = args.get(1).cloned() else {
        return Ok(JSValue::undefined());
    };
    let Some(dom_id) = node_dom_id(&target) else {
        return Ok(JSValue::undefined());
    };
    if let Some(observations) = observer
        .borrow()
        .get(RESIZE_OBSERVER_OBSERVATIONS)
        .as_object()
    {
        observations.borrow_mut().delete(&dom_id.to_string());
    }
    Ok(JSValue::undefined())
}

/// `observer.disconnect()` — clears all observed targets for this observer.
fn resize_observer_disconnect(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(observer) = args.first().and_then(JSValue::as_object) else {
        return Err(JSError::TypeError(
            "ResizeObserver.disconnect called on an invalid receiver".to_string(),
        ));
    };
    if let Some(observations) = observer
        .borrow()
        .get(RESIZE_OBSERVER_OBSERVATIONS)
        .as_object()
    {
        let keys: Vec<String> = observations.borrow().keys().into_iter().collect();
        for key in keys {
            observations.borrow_mut().delete(&key);
        }
    }
    Ok(JSValue::undefined())
}

// --- IntersectionObserver ---

const INTERSECTION_OBSERVER_CALLBACK: &str = "__orinium_intersection_observer_callback";
const INTERSECTION_OBSERVER_THRESHOLDS: &str = "__orinium_intersection_observer_thresholds";

/// One `observer.observe(target)` registration. Kept in the host so later
/// layout-metric and viewport updates can re-evaluate intersection.
pub(crate) struct IntersectionObservation {
    pub(crate) observer: Rc<RefCell<JSObject>>,
    callback: JSValue,
    target: JSValue,
    target_dom_id: u64,
    thresholds: Vec<f64>,
    last_is_intersecting: bool,
    last_ratio: f64,
}

struct IntersectionGeometry {
    target_rect: (f64, f64, f64, f64),
    root_bounds: (f64, f64, f64, f64),
    intersection_rect: (f64, f64, f64, f64),
    ratio: f64,
    is_intersecting: bool,
}

pub(crate) fn install_intersection_observer(engine: &mut pixi_byte::JSEngine) {
    let mut constructor = JSObject::new();
    constructor.set(
        "__construct__".to_string(),
        JSValue::from_native_function(intersection_observer_constructor),
    );
    engine.global_mut().borrow_mut().set(
        "IntersectionObserver".to_string(),
        JSValue::from_object(Rc::new(RefCell::new(constructor))),
    );
}

fn intersection_observer_constructor(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let callback = args.get(1).cloned().unwrap_or(JSValue::undefined());
    if !is_callable(&callback) {
        return Err(JSError::TypeError(
            "IntersectionObserver callback must be callable".to_string(),
        ));
    }
    let thresholds = parse_intersection_thresholds(args.get(2));
    let threshold_values: Vec<JSValue> = thresholds
        .iter()
        .map(|threshold| JSValue::from_number(*threshold))
        .collect();
    let mut observer = JSObject::new();
    observer.set(INTERSECTION_OBSERVER_CALLBACK.to_string(), callback);
    observer.set(
        INTERSECTION_OBSERVER_THRESHOLDS.to_string(),
        vm.array_from_values(threshold_values),
    );
    observer.set(
        "observe".to_string(),
        JSValue::from_native_function(intersection_observer_observe),
    );
    observer.set(
        "unobserve".to_string(),
        JSValue::from_native_function(intersection_observer_unobserve),
    );
    observer.set(
        "disconnect".to_string(),
        JSValue::from_native_function(intersection_observer_disconnect),
    );
    observer.set(
        "takeRecords".to_string(),
        JSValue::from_native_function(intersection_observer_take_records),
    );
    Ok(JSValue::from_object(Rc::new(RefCell::new(observer))))
}

fn parse_intersection_thresholds(options: Option<&JSValue>) -> Vec<f64> {
    let mut thresholds = Vec::new();
    if let Some(options) = options.and_then(JSValue::as_object) {
        let threshold = options.borrow().get("threshold");
        if let Some(number) = threshold.as_number() {
            thresholds.push(number.clamp(0.0, 1.0));
        } else if let Some(array) = threshold.as_object() {
            let length = array
                .borrow()
                .get("length")
                .as_number()
                .unwrap_or(0.0)
                .max(0.0) as usize;
            for index in 0..length {
                if let Some(number) = array.borrow().get(&index.to_string()).as_number() {
                    thresholds.push(number.clamp(0.0, 1.0));
                }
            }
        }
    }
    thresholds.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    thresholds.dedup();
    if thresholds.is_empty() {
        thresholds.push(0.0);
    }
    thresholds
}

fn observer_thresholds(observer: &Rc<RefCell<JSObject>>) -> Vec<f64> {
    let value = observer.borrow().get(INTERSECTION_OBSERVER_THRESHOLDS);
    let Some(array) = value.as_object() else {
        return vec![0.0];
    };
    let length = array
        .borrow()
        .get("length")
        .as_number()
        .unwrap_or(0.0)
        .max(0.0) as usize;
    let mut thresholds: Vec<f64> = (0..length)
        .filter_map(|index| array.borrow().get(&index.to_string()).as_number())
        .collect();
    if thresholds.is_empty() {
        thresholds.push(0.0);
    }
    thresholds
}

fn intersection_geometry(vm: &VM, target: &JSValue) -> IntersectionGeometry {
    let target_metrics = element_layout_metrics(vm, target);
    let viewport = with_host(vm, |host| host.viewport).unwrap_or((800.0, 600.0));
    let root_bounds = (0.0, 0.0, viewport.0, viewport.1);
    let target_rect = match target_metrics {
        Some(metrics) => (
            metrics.rect_left,
            metrics.rect_top,
            metrics.rect_width,
            metrics.rect_height,
        ),
        None => {
            // Fallback for headless callers without committed layout metrics.
            let (width, height) = element_layout_size(vm, target).unwrap_or((0.0, 0.0));
            (0.0, 0.0, width, height)
        }
    };

    let ix = target_rect.0.max(root_bounds.0);
    let iy = target_rect.1.max(root_bounds.1);
    let ir = (target_rect.0 + target_rect.2).min(root_bounds.0 + root_bounds.2);
    let ib = (target_rect.1 + target_rect.3).min(root_bounds.1 + root_bounds.3);
    let intersection_width = (ir - ix).max(0.0);
    let intersection_height = (ib - iy).max(0.0);
    let intersection_area = intersection_width * intersection_height;
    let target_area = target_rect.2 * target_rect.3;
    let ratio = if target_area > 0.0 {
        (intersection_area / target_area).clamp(0.0, 1.0)
    } else {
        0.0
    };
    IntersectionGeometry {
        target_rect,
        root_bounds,
        intersection_rect: (ix, iy, intersection_width, intersection_height),
        ratio,
        is_intersecting: intersection_area > 0.0,
    }
}

fn intersection_entry(target: &JSValue, geometry: &IntersectionGeometry) -> JSValue {
    let mut entry = JSObject::new();
    entry.define_property("target".to_string(), Property::read_only(target.clone()));
    entry.define_property(
        "boundingClientRect".to_string(),
        Property::read_only(make_dom_rect(
            geometry.target_rect.0,
            geometry.target_rect.1,
            geometry.target_rect.2,
            geometry.target_rect.3,
        )),
    );
    entry.define_property(
        "rootBounds".to_string(),
        Property::read_only(make_dom_rect(
            geometry.root_bounds.0,
            geometry.root_bounds.1,
            geometry.root_bounds.2,
            geometry.root_bounds.3,
        )),
    );
    entry.define_property(
        "intersectionRect".to_string(),
        Property::read_only(make_dom_rect(
            geometry.intersection_rect.0,
            geometry.intersection_rect.1,
            geometry.intersection_rect.2,
            geometry.intersection_rect.3,
        )),
    );
    entry.define_property(
        "intersectionRatio".to_string(),
        Property::read_only(JSValue::from_number(geometry.ratio)),
    );
    entry.define_property(
        "isIntersecting".to_string(),
        Property::read_only(JSValue::from_bool(geometry.is_intersecting)),
    );
    entry.define_property(
        "time".to_string(),
        Property::read_only(JSValue::from_number(0.0)),
    );
    JSValue::from_object(Rc::new(RefCell::new(entry)))
}

fn enqueue_intersection_callback(
    vm: &mut VM,
    observer: &Rc<RefCell<JSObject>>,
    callback: &JSValue,
    target: &JSValue,
    geometry: &IntersectionGeometry,
) {
    let entry = intersection_entry(target, geometry);
    vm.enqueue_job(
        callback.clone(),
        JSValue::undefined(),
        vec![
            vm.array_from_values(vec![entry]),
            JSValue::from_object(Rc::clone(observer)),
        ],
    );
}

fn intersection_observer_observe(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(observer) = args.first().and_then(JSValue::as_object) else {
        return Err(JSError::TypeError(
            "IntersectionObserver.observe called on an invalid receiver".to_string(),
        ));
    };
    let Some(target) = args.get(1).cloned() else {
        return Err(JSError::TypeError(
            "IntersectionObserver.observe target must be an Element".to_string(),
        ));
    };
    let Some(target_dom_id) = node_dom_id(&target) else {
        return Err(JSError::TypeError(
            "IntersectionObserver.observe target must be an Element".to_string(),
        ));
    };
    if dom_node(vm, &target).is_none() {
        return Err(JSError::TypeError(
            "IntersectionObserver.observe target must be an Element".to_string(),
        ));
    }

    let already_observed = with_host(vm, |host| {
        host.intersection_observations.iter().any(|observation| {
            Rc::ptr_eq(&observation.observer, &observer)
                && observation.target_dom_id == target_dom_id
        })
    })
    .unwrap_or(false);
    if already_observed {
        return Ok(JSValue::undefined());
    }

    let geometry = intersection_geometry(vm, &target);
    let callback = observer.borrow().get(INTERSECTION_OBSERVER_CALLBACK);
    let thresholds = observer_thresholds(&observer);
    with_host_mut(vm, |host| {
        host.intersection_observations
            .push(IntersectionObservation {
                observer: Rc::clone(&observer),
                callback: callback.clone(),
                target: target.clone(),
                target_dom_id,
                thresholds,
                last_is_intersecting: geometry.is_intersecting,
                last_ratio: geometry.ratio,
            });
    });
    enqueue_intersection_callback(vm, &observer, &callback, &target, &geometry);
    Ok(JSValue::undefined())
}

/// Re-evaluates every observed target after layout metrics or the viewport
/// change, queuing a callback only for targets whose intersection state or a
/// threshold crossing changed.
pub(crate) fn evaluate_intersection_observers(vm: &mut VM) {
    let observations: Vec<(usize, Rc<RefCell<JSObject>>, JSValue, JSValue, Vec<f64>)> =
        with_host(vm, |host| {
            host.intersection_observations
                .iter()
                .enumerate()
                .map(|(index, observation)| {
                    (
                        index,
                        Rc::clone(&observation.observer),
                        observation.callback.clone(),
                        observation.target.clone(),
                        observation.thresholds.clone(),
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    if observations.is_empty() {
        return;
    }

    let mut dead_indices = Vec::new();
    let mut deliveries = Vec::new();
    for (index, observer, callback, target, thresholds) in observations {
        if dom_node(vm, &target).is_none() {
            dead_indices.push(index);
            continue;
        }
        let geometry = intersection_geometry(vm, &target);
        let changed = with_host_mut(vm, |host| {
            let Some(observation) = host.intersection_observations.get_mut(index) else {
                return false;
            };
            let mut changed = geometry.is_intersecting != observation.last_is_intersecting;
            if !changed {
                for threshold in &thresholds {
                    if *threshold <= 0.0 {
                        continue;
                    }
                    if (geometry.ratio >= *threshold) != (observation.last_ratio >= *threshold) {
                        changed = true;
                        break;
                    }
                }
            }
            observation.last_is_intersecting = geometry.is_intersecting;
            observation.last_ratio = geometry.ratio;
            changed
        })
        .unwrap_or(false);
        if changed {
            deliveries.push((observer, callback, target, geometry));
        }
    }

    if !dead_indices.is_empty() {
        with_host_mut(vm, |host| {
            for index in dead_indices.into_iter().rev() {
                if index < host.intersection_observations.len() {
                    host.intersection_observations.remove(index);
                }
            }
        });
    }

    for (observer, callback, target, geometry) in deliveries {
        enqueue_intersection_callback(vm, &observer, &callback, &target, &geometry);
    }
}

fn intersection_observer_unobserve(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(observer) = args.first().and_then(JSValue::as_object) else {
        return Err(JSError::TypeError(
            "IntersectionObserver.unobserve called on an invalid receiver".to_string(),
        ));
    };
    let Some(target_dom_id) = args.get(1).and_then(node_dom_id) else {
        return Ok(JSValue::undefined());
    };
    with_host_mut(vm, |host| {
        host.intersection_observations.retain(|observation| {
            !(Rc::ptr_eq(&observation.observer, &observer)
                && observation.target_dom_id == target_dom_id)
        });
    });
    Ok(JSValue::undefined())
}

fn intersection_observer_disconnect(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(observer) = args.first().and_then(JSValue::as_object) else {
        return Err(JSError::TypeError(
            "IntersectionObserver.disconnect called on an invalid receiver".to_string(),
        ));
    };
    with_host_mut(vm, |host| {
        host.intersection_observations
            .retain(|observation| !Rc::ptr_eq(&observation.observer, &observer));
    });
    Ok(JSValue::undefined())
}

fn intersection_observer_take_records(vm: &mut VM, _args: Vec<JSValue>) -> JSResult<JSValue> {
    Ok(vm.array_from_values(Vec::new()))
}
