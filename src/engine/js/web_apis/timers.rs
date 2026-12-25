use crate::engine::js::JsTimer;
use crate::engine::js::common::{is_callable, with_host_mut};
use pixi_byte::vm::VM;
use pixi_byte::{JSResult, JSValue};
use std::time::{Duration, Instant};

pub(crate) fn install_timers(engine: &mut pixi_byte::JSEngine) {
    let mut global = engine.global_mut().borrow_mut();
    global.set(
        "setTimeout".to_string(),
        JSValue::from_native_function(set_timeout),
    );
    global.set(
        "clearTimeout".to_string(),
        JSValue::from_native_function(clear_timer),
    );
    global.set(
        "setInterval".to_string(),
        JSValue::from_native_function(set_interval),
    );
    global.set(
        "clearInterval".to_string(),
        JSValue::from_native_function(clear_timer),
    );
}

fn set_timeout(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    schedule_timer(vm, args, false)
}

fn set_interval(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    schedule_timer(vm, args, true)
}

fn schedule_timer(vm: &mut VM, args: Vec<JSValue>, mut repeating: bool) -> JSResult<JSValue> {
    let Some(callback) = args.get(1).filter(|value| is_callable(value)).cloned() else {
        return Ok(JSValue::from_number(0.0));
    };
    let delay = timer_delay(args.get(2));
    // Prevent zero-delay interval storms that can create OOM-like loops.
    if repeating && delay == Duration::ZERO {
        // Still allow once? Tests expect interval with 0 delay to run.
        // Fall through but treat like timeout to avoid infinite storm.
        repeating = false;
    }
    let arguments = args.into_iter().skip(3).collect();
    const MAX_TIMERS: usize = 4096;
    let Some(id) = with_host_mut(vm, |host| {
        if host.timers.entries.len() >= MAX_TIMERS {
            return 0u64;
        }
        host.timers.next_id += 1;
        let id = host.timers.next_id;
        host.timers.entries.push(JsTimer {
            id,
            callback,
            arguments,
            deadline: Instant::now() + delay,
            interval: repeating.then_some(delay),
        });
        id
    }) else {
        return Ok(JSValue::from_number(0.0));
    };
    if id == 0 {
        return Ok(JSValue::from_number(0.0));
    }
    Ok(JSValue::from_number(id as f64))
}

fn timer_delay(value: Option<&JSValue>) -> Duration {
    let milliseconds = value.map(JSValue::to_number).unwrap_or(0.0);
    if !milliseconds.is_finite() || milliseconds <= 0.0 {
        Duration::ZERO
    } else {
        let milliseconds = milliseconds.min(i32::MAX as f64);
        Duration::from_secs_f64(milliseconds / 1000.0)
    }
}

pub(crate) fn clear_timer(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let id = args.get(1).map(JSValue::to_number).unwrap_or(0.0) as u64;
    let _ = with_host_mut(vm, |host| {
        host.timers.entries.retain(|timer| timer.id != id);
    });
    Ok(JSValue::undefined())
}
