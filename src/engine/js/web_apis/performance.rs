use crate::engine::js::common::{with_host, with_host_mut};
use crate::engine::js::web_apis::dom::dom_exception::throw_dom_exception;
use pixi_byte::value::jsobject::{JSObject, Property};
use pixi_byte::vm::VM;
use pixi_byte::{JSError, JSResult, JSValue, NativeFunctionType};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::SystemTime;

pub(crate) struct Entry {
    name: String,
    kind: &'static str,
    start: f64,
    value: JSValue,
}

pub(crate) fn install_performance(engine: &mut pixi_byte::JSEngine) {
    let mut performance = JSObject::new();
    let epoch = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default();
    performance.define_property(
        "timeOrigin".into(),
        Property::read_only(JSValue::from_number(
            epoch.as_secs_f64() * 1000.0 - now(engine.vm()),
        )),
    );
    for (name, function) in [
        ("now", performance_now as NativeFunctionType),
        ("mark", mark),
        ("measure", measure),
        ("clearMarks", clear_marks),
        ("clearMeasures", clear_measures),
        ("getEntries", get_entries),
        ("getEntriesByName", get_entries_by_name),
        ("getEntriesByType", get_entries_by_type),
    ] {
        performance.set(name.into(), JSValue::from_native_function(function));
    }
    engine.global_mut().borrow_mut().set(
        "performance".to_string(),
        JSValue::from_object(Rc::new(RefCell::new(performance))),
    );
}

fn performance_now(vm: &mut VM, _args: Vec<JSValue>) -> JSResult<JSValue> {
    Ok(JSValue::from_number(now(vm)))
}

fn now(vm: &VM) -> f64 {
    with_host(vm, |host| host.time_origin.elapsed().as_secs_f64() * 1000.0).unwrap_or_default()
}

fn required_name(args: &[JSValue]) -> JSResult<String> {
    args.get(1)
        .map(JSValue::to_string)
        .ok_or_else(|| JSError::TypeError("A performance entry name is required".into()))
}

fn option(args: &[JSValue], key: &str) -> Option<JSValue> {
    args.get(2)?
        .as_object()
        .map(|obj| obj.borrow().get(key))
        .filter(|v| !v.is_undefined())
}

fn record(
    vm: &VM,
    kind: &'static str,
    name: String,
    start: f64,
    duration: f64,
    detail: Option<JSValue>,
) -> JSValue {
    let mut obj = JSObject::new();
    for (key, value) in [
        ("entryType", JSValue::from_string(kind.into())),
        ("name", JSValue::from_string(name.clone())),
        ("startTime", JSValue::from_number(start)),
        ("duration", JSValue::from_number(duration)),
        ("detail", detail.unwrap_or_else(JSValue::null)),
    ] {
        obj.define_property(key.into(), Property::read_only(value));
    }
    let value = JSValue::from_object(Rc::new(RefCell::new(obj)));
    with_host_mut(vm, |host| {
        host.user_timing.push(Entry {
            name,
            kind,
            start,
            value: value.clone(),
        })
    });
    value
}

fn timestamp(value: &JSValue) -> JSResult<f64> {
    let t = value.to_number();
    if !t.is_finite() || t < 0.0 {
        return Err(JSError::TypeError(
            "Expected a finite non-negative timestamp".into(),
        ));
    }
    Ok(t)
}

fn mark(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let name = required_name(&args)?;
    let start = option(&args, "startTime")
        .as_ref()
        .map(timestamp)
        .transpose()?
        .unwrap_or_else(|| now(vm));
    Ok(record(
        vm,
        "mark",
        name,
        start,
        0.0,
        option(&args, "detail"),
    ))
}

fn mark_time(vm: &VM, value: &JSValue) -> JSResult<f64> {
    if value.is_number() {
        return timestamp(value);
    }
    let name = value.to_string();
    with_host(vm, |host| {
        host.user_timing
            .iter()
            .rev()
            .find(|e| e.kind == "mark" && e.name == name)
            .map(|e| e.start)
    })
    .flatten()
    .ok_or_else(|| {
        throw_dom_exception(
            vm,
            &format!("Unknown performance mark: {name}"),
            "SyntaxError",
        )
    })
}

fn measure(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let name = required_name(&args)?;
    let detail = option(&args, "detail");
    let mut start = option(&args, "start");
    let mut end = option(&args, "end");
    let duration = option(&args, "duration");
    let end_mark = args.get(3).filter(|v| !v.is_undefined());
    if start.is_some() || end.is_some() || duration.is_some() || detail.is_some() {
        if end_mark.is_some()
            || (start.is_none() && end.is_none())
            || (start.is_some() && end.is_some() && duration.is_some())
        {
            return Err(JSError::TypeError(
                "Invalid performance.measure options".into(),
            ));
        }
    } else {
        start = args.get(2).filter(|v| v.is_string()).cloned();
        end = end_mark.cloned();
    }
    let start = start.as_ref().map(|v| mark_time(vm, v)).transpose()?;
    let end = end.as_ref().map(|v| mark_time(vm, v)).transpose()?;
    let duration = duration.as_ref().map(timestamp).transpose()?;
    let end = end
        .or_else(|| start.zip(duration).map(|(t, d)| t + d))
        .unwrap_or_else(|| now(vm));
    let start = start.unwrap_or_else(|| duration.map_or(0.0, |d| end - d));
    Ok(record(vm, "measure", name, start, end - start, detail))
}

fn clear(vm: &VM, args: &[JSValue], kind: &str) -> JSResult<JSValue> {
    let name = args
        .get(1)
        .filter(|v| !v.is_undefined())
        .map(JSValue::to_string);
    with_host_mut(vm, |host| {
        host.user_timing
            .retain(|e| e.kind != kind || name.as_ref().is_some_and(|n| n != &e.name));
    });
    Ok(JSValue::undefined())
}

fn clear_marks(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    clear(vm, &args, "mark")
}

fn clear_measures(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    clear(vm, &args, "measure")
}

fn entries(vm: &VM, name: Option<&str>, kind: Option<&str>) -> JSValue {
    let values = with_host(vm, |host| {
        let mut entries = host
            .user_timing
            .iter()
            .filter(|e| name.is_none_or(|n| e.name == n) && kind.is_none_or(|k| e.kind == k))
            .collect::<Vec<_>>();
        entries.sort_by(|a, b| a.start.total_cmp(&b.start));
        entries.into_iter().map(|e| e.value.clone()).collect()
    })
    .unwrap_or_default();
    vm.array_from_values(values)
}

fn get_entries(vm: &mut VM, _: Vec<JSValue>) -> JSResult<JSValue> {
    Ok(entries(vm, None, None))
}

fn get_entries_by_name(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let name = required_name(&args)?;
    let kind = args
        .get(2)
        .filter(|v| !v.is_undefined())
        .map(JSValue::to_string);
    Ok(entries(vm, Some(&name), kind.as_deref()))
}

fn get_entries_by_type(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    Ok(entries(vm, None, Some(&required_name(&args)?)))
}
