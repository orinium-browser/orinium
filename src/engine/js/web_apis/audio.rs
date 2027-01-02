//! Web Audio API surface (`AudioContext` and friends).
//!
//! This is a *shape* implementation. Pages build an `AudioContext` while their
//! module evaluates — `new (window.AudioContext || window.webkitAudioContext)`
//! at top level — and a missing global aborts the whole bundle before anything
//! is rendered. The graph is accepted and reported back, but the nodes are
//! silent: rendering into the platform mixer needs a real audio graph
//! (`platform::audio` currently plays decoded files through `SoundManager`).
//!
//! Implemented: construction, `state`/`currentTime`/`sampleRate`/`destination`,
//! the `create*` node and buffer factories, `decodeAudioData`, and node
//! `connect`/`disconnect`/`start`/`stop` with `AudioParam`-shaped properties.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::OnceLock;
use std::time::Instant;

use pixi_byte::value::jsobject::{JSObject, Property};
use pixi_byte::vm::VM;
use pixi_byte::{JSError, JSResult, JSValue};

use crate::engine::js::common::resolved_promise;

/// Process-wide epoch used for `AudioContext.currentTime`.
fn audio_epoch() -> Instant {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    *EPOCH.get_or_init(Instant::now)
}

/// Sample rate reported by every context, matching the platform mixer's
/// default conversion rate.
const SAMPLE_RATE: f64 = 48_000.0;

pub(crate) fn install_audio(engine: &mut pixi_byte::JSEngine) {
    for name in ["AudioContext", "webkitAudioContext"] {
        let mut constructor = JSObject::new();
        constructor.set(
            "__construct__".to_string(),
            JSValue::from_native_function(audio_context_constructor),
        );
        constructor.set(
            "__call__".to_string(),
            JSValue::from_native_function(audio_context_constructor_without_new),
        );
        engine.global_mut().borrow_mut().set(
            name.to_string(),
            JSValue::from_object(Rc::new(RefCell::new(constructor))),
        );
    }
}

fn audio_context_constructor_without_new(_vm: &mut VM, _args: Vec<JSValue>) -> JSResult<JSValue> {
    Err(JSError::TypeError(
        "Failed to construct 'AudioContext': Please use the 'new' operator.".to_string(),
    ))
}

fn audio_context_constructor(_vm: &mut VM, _args: Vec<JSValue>) -> JSResult<JSValue> {
    let mut context = JSObject::new();
    context.set(
        "state".to_string(),
        JSValue::from_string("running".to_string()),
    );
    context.set("sampleRate".to_string(), JSValue::from_number(SAMPLE_RATE));
    context.set("baseLatency".to_string(), JSValue::from_number(0.01));
    context.set("outputLatency".to_string(), JSValue::from_number(0.01));
    context.set("maxChannelCount".to_string(), JSValue::from_number(2.0));
    context.set("destination".to_string(), make_node(NodeKind::Destination));
    context.define_property(
        "currentTime".to_string(),
        Property {
            value: JSValue::undefined(),
            enumerable: true,
            writable: false,
            configurable: false,
            getter: Some(JSValue::from_native_function(current_time)),
            setter: None,
        },
    );
    for (name, function) in [
        (
            "resume",
            audio_context_resume as pixi_byte::NativeFunctionType,
        ),
        ("suspend", audio_context_suspend),
        ("close", audio_context_close),
        ("decodeAudioData", audio_context_decode),
        ("createGain", create_gain),
        ("createBufferSource", create_buffer_source),
        ("createOscillator", create_oscillator),
        ("createAnalyser", create_analyser),
        ("createBiquadFilter", create_biquad_filter),
        ("createDynamicsCompressor", create_dynamics_compressor),
        ("createDelay", create_delay),
        ("createStereoPanner", create_stereo_panner),
        ("createChannelSplitter", create_channel_splitter),
        ("createChannelMerger", create_channel_merger),
        ("createConvolver", create_convolver),
        ("createWaveShaper", create_wave_shaper),
        ("createPanner", create_panner),
        ("createConstantSource", create_constant_source),
        ("createMediaElementSource", create_media_element_source),
        ("createMediaStreamSource", create_media_stream_source),
        ("createBuffer", create_buffer),
        ("addEventListener", noop),
        ("removeEventListener", noop),
        ("dispatchEvent", noop_event_dispatch),
    ] {
        context.set(name.to_string(), JSValue::from_native_function(function));
    }
    Ok(JSValue::from_object(Rc::new(RefCell::new(context))))
}

fn current_time(_vm: &mut VM, _args: Vec<JSValue>) -> JSResult<JSValue> {
    Ok(JSValue::from_number(audio_epoch().elapsed().as_secs_f64()))
}

fn audio_context_resume(vm: &mut VM, _args: Vec<JSValue>) -> JSResult<JSValue> {
    resolved_promise(vm, JSValue::undefined())
}

fn audio_context_suspend(vm: &mut VM, _args: Vec<JSValue>) -> JSResult<JSValue> {
    resolved_promise(vm, JSValue::undefined())
}

fn audio_context_close(vm: &mut VM, _args: Vec<JSValue>) -> JSResult<JSValue> {
    resolved_promise(vm, JSValue::undefined())
}

fn noop(_vm: &mut VM, _args: Vec<JSValue>) -> JSResult<JSValue> {
    Ok(JSValue::undefined())
}

fn noop_event_dispatch(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    Ok(JSValue::from_bool(
        args.get(1).map(JSValue::to_boolean).unwrap_or(false),
    ))
}

/// Which kind of audio node a stub represents. The kind decides which
/// `AudioParam`s (`gain`, `frequency`, …) and extra members it exposes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum NodeKind {
    Destination,
    Gain,
    BufferSource,
    Oscillator,
    Analyser,
    BiquadFilter,
    DynamicsCompressor,
    Delay,
    StereoPanner,
    ChannelSplitter,
    ChannelMerger,
    Convolver,
    WaveShaper,
    Panner,
    ConstantSource,
    MediaSource,
}

fn make_node(kind: NodeKind) -> JSValue {
    let mut node = JSObject::new();
    node.set("numberOfInputs".to_string(), JSValue::from_number(1.0));
    node.set(
        "numberOfOutputs".to_string(),
        JSValue::from_number(if kind == NodeKind::Destination {
            0.0
        } else {
            1.0
        }),
    );
    for (name, function) in [
        ("connect", node_connect as pixi_byte::NativeFunctionType),
        ("disconnect", noop),
        ("start", noop),
        ("stop", noop),
        ("addEventListener", noop),
        ("removeEventListener", noop),
        ("dispatchEvent", noop_event_dispatch),
        ("getChannelData", node_get_channel_data),
    ] {
        node.set(name.to_string(), JSValue::from_native_function(function));
    }
    match kind {
        NodeKind::Gain => {
            node.set("gain".to_string(), make_param(1.0));
        }
        NodeKind::BufferSource | NodeKind::MediaSource => {
            node.set("buffer".to_string(), JSValue::null());
            node.set("playbackRate".to_string(), make_param(1.0));
            node.set("loop".to_string(), JSValue::from_bool(false));
        }
        NodeKind::Oscillator | NodeKind::ConstantSource => {
            node.set("frequency".to_string(), make_param(440.0));
            node.set("detune".to_string(), make_param(0.0));
            node.set("type".to_string(), JSValue::from_string("sine".to_string()));
            node.set("offset".to_string(), make_param(1.0));
        }
        NodeKind::BiquadFilter => {
            node.set("frequency".to_string(), make_param(350.0));
            node.set("detune".to_string(), make_param(0.0));
            node.set("Q".to_string(), make_param(1.0));
            node.set("gain".to_string(), make_param(0.0));
            node.set(
                "type".to_string(),
                JSValue::from_string("lowpass".to_string()),
            );
        }
        NodeKind::Analyser => {
            node.set("fftSize".to_string(), JSValue::from_number(2048.0));
            node.set(
                "frequencyBinCount".to_string(),
                JSValue::from_number(1024.0),
            );
            node.set("minDecibels".to_string(), JSValue::from_number(-100.0));
            node.set("maxDecibels".to_string(), JSValue::from_number(-30.0));
            node.set(
                "smoothingTimeConstant".to_string(),
                JSValue::from_number(0.8),
            );
        }
        NodeKind::DynamicsCompressor => {
            for name in ["threshold", "knee", "ratio", "attack", "release"] {
                node.set(name.to_string(), make_param(0.0));
            }
            node.set("reduction".to_string(), JSValue::from_number(0.0));
        }
        NodeKind::Delay => {
            node.set("delayTime".to_string(), make_param(0.0));
        }
        NodeKind::StereoPanner => {
            node.set("pan".to_string(), make_param(0.0));
        }
        NodeKind::ChannelSplitter => {
            node.set("numberOfOutputs".to_string(), JSValue::from_number(6.0));
        }
        NodeKind::ChannelMerger => {
            node.set("numberOfInputs".to_string(), JSValue::from_number(6.0));
        }
        NodeKind::Convolver => {
            node.set("buffer".to_string(), JSValue::null());
            node.set("normalize".to_string(), JSValue::from_bool(true));
        }
        NodeKind::WaveShaper => {
            node.set("curve".to_string(), JSValue::null());
            node.set(
                "oversample".to_string(),
                JSValue::from_string("none".to_string()),
            );
        }
        NodeKind::Panner => {
            node.set(
                "panningModel".to_string(),
                JSValue::from_string("equalpower".to_string()),
            );
            node.set("positionX".to_string(), make_param(0.0));
            node.set("positionY".to_string(), make_param(0.0));
            node.set("positionZ".to_string(), make_param(0.0));
        }
        NodeKind::Destination => {}
    }
    JSValue::from_object(Rc::new(RefCell::new(node)))
}

/// An `AudioParam`-shaped object: a writable `value` plus the scheduling
/// methods pages call (timeline automation is not applied to playback).
fn make_param(initial: f64) -> JSValue {
    let mut param = JSObject::new();
    let mut value_property = Property::read_only(JSValue::from_number(initial));
    value_property.writable = true;
    param.define_property("value".to_string(), value_property);
    param.set("defaultValue".to_string(), JSValue::from_number(initial));
    param.set(
        "minValue".to_string(),
        JSValue::from_number(f64::NEG_INFINITY),
    );
    param.set("maxValue".to_string(), JSValue::from_number(f64::INFINITY));
    for method in [
        "setValueAtTime",
        "linearRampToValueAtTime",
        "exponentialRampToValueAtTime",
        "setTargetAtTime",
        "setValueCurveAtTime",
        "cancelScheduledValues",
        "cancelAndHoldAtTime",
    ] {
        param.set(
            method.to_string(),
            JSValue::from_native_function(param_return_self),
        );
    }
    JSValue::from_object(Rc::new(RefCell::new(param)))
}

fn param_return_self(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let _ = vm;
    Ok(args.first().cloned().unwrap_or_else(JSValue::undefined))
}

fn node_connect(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    if args.len() < 2 {
        return Err(JSError::TypeError(
            "AudioNode.connect: 1 argument required".to_string(),
        ));
    }
    Ok(args[1].clone())
}

fn node_get_channel_data(vm: &mut VM, _args: Vec<JSValue>) -> JSResult<JSValue> {
    Ok(vm.array_from_values(Vec::new()))
}

fn create_gain(_vm: &mut VM, _args: Vec<JSValue>) -> JSResult<JSValue> {
    Ok(make_node(NodeKind::Gain))
}

fn create_buffer_source(_vm: &mut VM, _args: Vec<JSValue>) -> JSResult<JSValue> {
    Ok(make_node(NodeKind::BufferSource))
}

fn create_oscillator(_vm: &mut VM, _args: Vec<JSValue>) -> JSResult<JSValue> {
    Ok(make_node(NodeKind::Oscillator))
}

fn create_analyser(_vm: &mut VM, _args: Vec<JSValue>) -> JSResult<JSValue> {
    Ok(make_node(NodeKind::Analyser))
}

fn create_biquad_filter(_vm: &mut VM, _args: Vec<JSValue>) -> JSResult<JSValue> {
    Ok(make_node(NodeKind::BiquadFilter))
}

fn create_dynamics_compressor(_vm: &mut VM, _args: Vec<JSValue>) -> JSResult<JSValue> {
    Ok(make_node(NodeKind::DynamicsCompressor))
}

fn create_delay(_vm: &mut VM, _args: Vec<JSValue>) -> JSResult<JSValue> {
    Ok(make_node(NodeKind::Delay))
}

fn create_stereo_panner(_vm: &mut VM, _args: Vec<JSValue>) -> JSResult<JSValue> {
    Ok(make_node(NodeKind::StereoPanner))
}

fn create_channel_splitter(_vm: &mut VM, _args: Vec<JSValue>) -> JSResult<JSValue> {
    Ok(make_node(NodeKind::ChannelSplitter))
}

fn create_channel_merger(_vm: &mut VM, _args: Vec<JSValue>) -> JSResult<JSValue> {
    Ok(make_node(NodeKind::ChannelMerger))
}

fn create_convolver(_vm: &mut VM, _args: Vec<JSValue>) -> JSResult<JSValue> {
    Ok(make_node(NodeKind::Convolver))
}

fn create_wave_shaper(_vm: &mut VM, _args: Vec<JSValue>) -> JSResult<JSValue> {
    Ok(make_node(NodeKind::WaveShaper))
}

fn create_panner(_vm: &mut VM, _args: Vec<JSValue>) -> JSResult<JSValue> {
    Ok(make_node(NodeKind::Panner))
}

fn create_constant_source(_vm: &mut VM, _args: Vec<JSValue>) -> JSResult<JSValue> {
    Ok(make_node(NodeKind::ConstantSource))
}

fn create_media_element_source(_vm: &mut VM, _args: Vec<JSValue>) -> JSResult<JSValue> {
    Ok(make_node(NodeKind::MediaSource))
}

fn create_media_stream_source(_vm: &mut VM, _args: Vec<JSValue>) -> JSResult<JSValue> {
    Ok(make_node(NodeKind::MediaSource))
}

/// `createBuffer(channels, length, sampleRate)`.
fn create_buffer(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let channels = args.get(1).map(JSValue::to_number).unwrap_or(1.0).max(1.0);
    let length = args.get(2).map(JSValue::to_number).unwrap_or(0.0).max(0.0);
    let sample_rate = args
        .get(3)
        .map(JSValue::to_number)
        .unwrap_or(SAMPLE_RATE)
        .max(1.0);
    let _ = vm;
    Ok(make_audio_buffer(channels, length, sample_rate))
}

fn make_audio_buffer(channels: f64, length: f64, sample_rate: f64) -> JSValue {
    let mut buffer = JSObject::new();
    buffer.set(
        "numberOfChannels".to_string(),
        JSValue::from_number(channels),
    );
    buffer.set("length".to_string(), JSValue::from_number(length));
    buffer.set("sampleRate".to_string(), JSValue::from_number(sample_rate));
    buffer.set(
        "duration".to_string(),
        JSValue::from_number(length / sample_rate),
    );
    buffer.set(
        "getChannelData".to_string(),
        JSValue::from_native_function(node_get_channel_data),
    );
    buffer.set(
        "copyFromChannel".to_string(),
        JSValue::from_native_function(noop),
    );
    buffer.set(
        "copyToChannel".to_string(),
        JSValue::from_native_function(noop),
    );
    JSValue::from_object(Rc::new(RefCell::new(buffer)))
}

/// `decodeAudioData(arrayBuffer)` resolves with a silent buffer of unknown
/// duration: decoding compressed audio is left to the platform mixer.
fn audio_context_decode(vm: &mut VM, _args: Vec<JSValue>) -> JSResult<JSValue> {
    let buffer = make_audio_buffer(1.0, 0.0, SAMPLE_RATE);
    resolved_promise(vm, buffer)
}
