use super::*;

pub(super) fn canvas_dimension(
    vm: &mut VM,
    args: &[JSValue],
    name: &str,
    default: f64,
) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::from_number(default));
    };
    if node.borrow().value.tag_name() != Some("canvas") {
        return Ok(JSValue::undefined());
    }
    let value = node
        .borrow()
        .value
        .get_attr(name)
        .and_then(|value| value.parse::<f64>().ok())
        .filter(|value| value.is_finite() && *value >= 0.0)
        .unwrap_or(default);
    Ok(JSValue::from_number(value))
}

pub(super) fn set_canvas_dimension(vm: &mut VM, args: &[JSValue], name: &str) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::undefined());
    };
    if node.borrow().value.tag_name() != Some("canvas") {
        return Ok(JSValue::undefined());
    }
    let value = args.get(1).map(JSValue::to_number).unwrap_or(0.0);
    let value = if value.is_finite() && value > 0.0 {
        value.floor().min(u32::MAX as f64) as u32
    } else {
        0
    };
    node.borrow_mut().value.set_attr(name, value.to_string());
    mark_dom_dirty(vm);
    Ok(JSValue::undefined())
}

pub(super) fn get_element_width(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    canvas_dimension(vm, &args, "width", 300.0)
}

pub(super) fn set_element_width(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    set_canvas_dimension(vm, &args, "width")
}

pub(super) fn get_element_height(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    canvas_dimension(vm, &args, "height", 150.0)
}

pub(super) fn set_element_height(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    set_canvas_dimension(vm, &args, "height")
}

pub(super) fn canvas_get_context(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let this = args.first().unwrap_or(&UNDEFINED);
    let Some(node_id) = node_dom_id(this) else {
        return Err(JSError::TypeError(
            "getContext called on incompatible receiver".to_string(),
        ));
    };
    let Some(node) = dom_node(vm, this) else {
        return Ok(JSValue::null());
    };
    if node.borrow().value.tag_name() != Some("canvas") {
        return Err(JSError::TypeError(
            "getContext called on incompatible receiver".to_string(),
        ));
    }
    let kind = args.get(1).unwrap_or(&UNDEFINED).to_string();
    if !matches!(
        kind.as_str(),
        "2d" | "webgl" | "experimental-webgl" | "webgl2"
    ) {
        return Ok(JSValue::null());
    }
    if let Some(context) =
        with_host(vm, |host| host.canvas_contexts.get(&node_id).cloned()).flatten()
    {
        let existing = context.borrow().get(CANVAS_CONTEXT_KIND).to_string();
        let compatible = existing == kind
            || matches!(
                (existing.as_str(), kind.as_str()),
                ("webgl", "experimental-webgl") | ("experimental-webgl", "webgl")
            );
        return Ok(if compatible {
            JSValue::from_object(context)
        } else {
            JSValue::null()
        });
    }

    let context = if kind == "2d" {
        make_canvas_2d_context(node_id)
    } else {
        let width = canvas_dimension(vm, std::slice::from_ref(this), "width", 300.0)?.to_number();
        let height = canvas_dimension(vm, std::slice::from_ref(this), "height", 150.0)?.to_number();
        make_webgl_context(node_id, &kind, width, height)
    };
    let _ = with_host_mut(vm, |host| {
        host.canvas_contexts.insert(node_id, Rc::clone(&context));
    });
    Ok(JSValue::from_object(context))
}

pub(super) fn make_canvas_2d_context(node_id: u64) -> Rc<RefCell<JSObject>> {
    let mut context = JSObject::new();
    context.define_property(
        CANVAS_CONTEXT_KIND.to_string(),
        Property::read_only(JSValue::from_string("2d".to_string())),
    );
    context.define_property(
        CANVAS_NODE_ID.to_string(),
        Property {
            value: JSValue::from_number(node_id as f64),
            enumerable: false,
            writable: false,
            configurable: false,
            getter: None,
            setter: None,
        },
    );
    context.set(
        "fillStyle".to_string(),
        JSValue::from_string("#000000".to_string()),
    );
    context.set(
        "strokeStyle".to_string(),
        JSValue::from_string("#000000".to_string()),
    );
    context.set("globalAlpha".to_string(), JSValue::from_number(1.0));
    context.set("lineWidth".to_string(), JSValue::from_number(1.0));
    context.set(
        "font".to_string(),
        JSValue::from_string("10px sans-serif".to_string()),
    );
    // TODO: Implement the Canvas 2D state stack, paths, transforms, fill, and stroke commands.
    context.set("save".to_string(), JSValue::from_native_function(noop));
    context.set("restore".to_string(), JSValue::from_native_function(noop));
    context.set("beginPath".to_string(), JSValue::from_native_function(noop));
    context.set("closePath".to_string(), JSValue::from_native_function(noop));
    context.set("moveTo".to_string(), JSValue::from_native_function(noop));
    context.set("lineTo".to_string(), JSValue::from_native_function(noop));
    context.set("rect".to_string(), JSValue::from_native_function(noop));
    context.set("arc".to_string(), JSValue::from_native_function(noop));
    context.set("fill".to_string(), JSValue::from_native_function(noop));
    context.set("stroke".to_string(), JSValue::from_native_function(noop));
    context.set("translate".to_string(), JSValue::from_native_function(noop));
    context.set("rotate".to_string(), JSValue::from_native_function(noop));
    context.set("scale".to_string(), JSValue::from_native_function(noop));
    context.set(
        "setTransform".to_string(),
        JSValue::from_native_function(canvas_set_transform),
    );
    context.set(
        "resetTransform".to_string(),
        JSValue::from_native_function(canvas_reset_transform),
    );
    context.set(
        "fillRect".to_string(),
        JSValue::from_native_function(canvas_fill_rect),
    );
    context.set(
        "clearRect".to_string(),
        JSValue::from_native_function(canvas_clear_rect),
    );
    context.set(
        "strokeRect".to_string(),
        JSValue::from_native_function(canvas_stroke_rect),
    );
    context.set(
        "fillText".to_string(),
        JSValue::from_native_function(canvas_fill_text),
    );
    context.set(
        "measureText".to_string(),
        JSValue::from_native_function(canvas_measure_text),
    );
    context.set(
        "getImageData".to_string(),
        JSValue::from_native_function(canvas_get_image_data),
    );
    context.set(
        "putImageData".to_string(),
        JSValue::from_native_function(canvas_record_command),
    );
    context.set(
        "drawImage".to_string(),
        JSValue::from_native_function(canvas_record_command),
    );
    context.set(
        "createLinearGradient".to_string(),
        JSValue::from_native_function(canvas_create_gradient),
    );
    context.set(
        "createRadialGradient".to_string(),
        JSValue::from_native_function(canvas_create_gradient),
    );
    context.set(CANVAS_COMMANDS.to_string(), JSArray::new().to_object());
    Rc::new(RefCell::new(context))
}

pub(super) fn make_webgl_context(
    node_id: u64,
    kind: &str,
    width: f64,
    height: f64,
) -> Rc<RefCell<JSObject>> {
    let mut context = JSObject::new();
    for (name, value) in [
        (CANVAS_CONTEXT_KIND, JSValue::from_string(kind.to_string())),
        (CANVAS_NODE_ID, JSValue::from_number(node_id as f64)),
        ("drawingBufferWidth", JSValue::from_number(width)),
        ("drawingBufferHeight", JSValue::from_number(height)),
    ] {
        context.define_property(name.to_string(), Property::read_only(value));
    }
    for (name, value) in [
        ("DEPTH_BUFFER_BIT", 0x00000100),
        ("STENCIL_BUFFER_BIT", 0x00000400),
        ("COLOR_BUFFER_BIT", 0x00004000),
        ("POINTS", 0x0000),
        ("LINES", 0x0001),
        ("TRIANGLES", 0x0004),
        ("ZERO", 0),
        ("ONE", 1),
        ("SRC_ALPHA", 0x0302),
        ("ONE_MINUS_SRC_ALPHA", 0x0303),
        ("ARRAY_BUFFER", 0x8892),
        ("ELEMENT_ARRAY_BUFFER", 0x8893),
        ("STATIC_DRAW", 0x88E4),
        ("DYNAMIC_DRAW", 0x88E8),
        ("FLOAT", 0x1406),
        ("UNSIGNED_BYTE", 0x1401),
        ("UNSIGNED_SHORT", 0x1403),
        ("RGBA", 0x1908),
        ("RGB", 0x1907),
        ("TEXTURE_2D", 0x0DE1),
        ("TEXTURE0", 0x84C0),
        ("TEXTURE_MIN_FILTER", 0x2801),
        ("TEXTURE_MAG_FILTER", 0x2800),
        ("TEXTURE_WRAP_S", 0x2802),
        ("TEXTURE_WRAP_T", 0x2803),
        ("NEAREST", 0x2600),
        ("LINEAR", 0x2601),
        ("CLAMP_TO_EDGE", 0x812F),
        ("VERTEX_SHADER", 0x8B31),
        ("FRAGMENT_SHADER", 0x8B30),
        ("COMPILE_STATUS", 0x8B81),
        ("LINK_STATUS", 0x8B82),
        ("FRAMEBUFFER", 0x8D40),
        ("RENDERBUFFER", 0x8D41),
        ("FRAMEBUFFER_COMPLETE", 0x8CD5),
        ("BLEND", 0x0BE2),
        ("DEPTH_TEST", 0x0B71),
        ("SCISSOR_TEST", 0x0C11),
        ("MAX_TEXTURE_SIZE", 0x0D33),
        ("MAX_TEXTURE_IMAGE_UNITS", 0x8872),
        ("VERSION", 0x1F02),
        ("SHADING_LANGUAGE_VERSION", 0x8B8C),
        ("VENDOR", 0x1F00),
        ("RENDERER", 0x1F01),
    ] {
        context.define_property(
            name.to_string(),
            Property::read_only(JSValue::from_number(value as f64)),
        );
    }
    // TODO: Implement a real WebGL command pipeline and render target; Scratch cannot render while these calls are no-ops.
    for name in [
        "createBuffer",
        "createFramebuffer",
        "createProgram",
        "createRenderbuffer",
        "createShader",
        "createTexture",
        "getUniformLocation",
    ] {
        context.set(
            name.to_string(),
            JSValue::from_native_function(webgl_create_handle),
        );
    }
    for name in [
        "activeTexture",
        "attachShader",
        "bindAttribLocation",
        "bindBuffer",
        "bindFramebuffer",
        "bindRenderbuffer",
        "bindTexture",
        "blendEquation",
        "blendFunc",
        "bufferData",
        "bufferSubData",
        "clear",
        "clearColor",
        "colorMask",
        "compileShader",
        "deleteBuffer",
        "deleteFramebuffer",
        "deleteProgram",
        "deleteRenderbuffer",
        "deleteShader",
        "deleteTexture",
        "disable",
        "disableVertexAttribArray",
        "drawArrays",
        "drawElements",
        "enable",
        "enableVertexAttribArray",
        "framebufferRenderbuffer",
        "framebufferTexture2D",
        "generateMipmap",
        "linkProgram",
        "pixelStorei",
        "renderbufferStorage",
        "scissor",
        "shaderSource",
        "texImage2D",
        "texParameteri",
        "texSubImage2D",
        "uniform1f",
        "uniform1fv",
        "uniform1i",
        "uniform1iv",
        "uniform2f",
        "uniform2fv",
        "uniform3f",
        "uniform3fv",
        "uniform4f",
        "uniform4fv",
        "uniformMatrix3fv",
        "uniformMatrix4fv",
        "useProgram",
        "validateProgram",
        "vertexAttribPointer",
        "viewport",
    ] {
        context.set(name.to_string(), JSValue::from_native_function(noop));
    }
    for name in ["getShaderParameter", "getProgramParameter"] {
        context.set(name.to_string(), JSValue::from_native_function(webgl_true));
    }
    for name in ["getShaderInfoLog", "getProgramInfoLog"] {
        context.set(
            name.to_string(),
            JSValue::from_native_function(webgl_empty_string),
        );
    }
    for name in ["getAttribLocation", "getError"] {
        context.set(name.to_string(), JSValue::from_native_function(webgl_zero));
    }
    context.set(
        "checkFramebufferStatus".to_string(),
        JSValue::from_native_function(webgl_framebuffer_complete),
    );
    context.set(
        "getParameter".to_string(),
        JSValue::from_native_function(webgl_get_parameter),
    );
    context.set(
        "getExtension".to_string(),
        JSValue::from_native_function(webgl_get_extension),
    );
    context.set(
        "getSupportedExtensions".to_string(),
        JSValue::from_native_function(webgl_supported_extensions),
    );
    Rc::new(RefCell::new(context))
}

pub(super) fn webgl_create_handle(_vm: &mut VM, _args: Vec<JSValue>) -> JSResult<JSValue> {
    Ok(JSValue::from_object(Rc::new(RefCell::new(JSObject::new()))))
}

pub(super) fn webgl_true(_vm: &mut VM, _args: Vec<JSValue>) -> JSResult<JSValue> {
    Ok(JSValue::from_bool(true))
}

pub(super) fn webgl_zero(_vm: &mut VM, _args: Vec<JSValue>) -> JSResult<JSValue> {
    Ok(JSValue::from_number(0.0))
}

pub(super) fn webgl_empty_string(_vm: &mut VM, _args: Vec<JSValue>) -> JSResult<JSValue> {
    Ok(JSValue::from_string(String::new()))
}

pub(super) fn webgl_framebuffer_complete(_vm: &mut VM, _args: Vec<JSValue>) -> JSResult<JSValue> {
    Ok(JSValue::from_number(0x8CD5 as f64))
}

pub(super) fn webgl_get_parameter(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let parameter = args.get(1).map(JSValue::to_number).unwrap_or(0.0) as u32;
    Ok(match parameter {
        0x1F00 => JSValue::from_string("Orinium".to_string()),
        0x1F01 => JSValue::from_string("Orinium WebGL Compatibility Renderer".to_string()),
        0x1F02 => JSValue::from_string("WebGL 1.0 (Orinium)".to_string()),
        0x8B8C => JSValue::from_string("WebGL GLSL ES 1.0 (Orinium)".to_string()),
        0x0D33 => JSValue::from_number(4096.0),
        0x8872 => JSValue::from_number(8.0),
        _ => JSValue::from_number(0.0),
    })
}

pub(super) fn webgl_get_extension(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let name = args.get(1).unwrap_or(&UNDEFINED).to_string();
    if matches!(
        name.as_str(),
        "OES_texture_float" | "OES_element_index_uint" | "WEBGL_lose_context"
    ) {
        Ok(JSValue::from_object(Rc::new(RefCell::new(JSObject::new()))))
    } else {
        Ok(JSValue::null())
    }
}

pub(super) fn webgl_supported_extensions(vm: &mut VM, _args: Vec<JSValue>) -> JSResult<JSValue> {
    Ok(vm.array_from_values(
        [
            "OES_texture_float",
            "OES_element_index_uint",
            "WEBGL_lose_context",
        ]
        .into_iter()
        .map(|name| JSValue::from_string(name.to_string()))
        .collect(),
    ))
}

pub(super) fn canvas_command(vm: &mut VM, args: Vec<JSValue>, name: &str) -> JSResult<JSValue> {
    let Some(context) = args.first().and_then(JSValue::as_object) else {
        return Err(JSError::TypeError(
            "Canvas method called on incompatible receiver".to_string(),
        ));
    };
    let mut command = JSObject::new();
    command.set("name".to_string(), JSValue::from_string(name.to_string()));
    command.set(
        "arguments".to_string(),
        vm.array_from_values(args.iter().skip(1).cloned().collect()),
    );
    command.set("fillStyle".to_string(), context.borrow().get("fillStyle"));
    command.set(
        "strokeStyle".to_string(),
        context.borrow().get("strokeStyle"),
    );
    let commands = context.borrow().get(CANVAS_COMMANDS);
    if let Some(commands) = commands.as_object() {
        let length = commands.borrow().get("length").to_number().max(0.0) as usize;
        commands.borrow_mut().set(
            length.to_string(),
            JSValue::from_object(Rc::new(RefCell::new(command))),
        );
        commands.borrow_mut().set(
            "length".to_string(),
            JSValue::from_number((length + 1) as f64),
        );
    }
    if matches!(name, "fillRect" | "clearRect" | "strokeRect") {
        let node_id = context.borrow().get(CANVAS_NODE_ID).to_number() as u64;
        let style = if name == "strokeRect" {
            context.borrow().get("strokeStyle").to_string()
        } else {
            context.borrow().get("fillStyle").to_string()
        };
        let numbers = (1..=4)
            .map(|index| args.get(index).map(JSValue::to_number).unwrap_or(0.0))
            .map(|number| if number.is_finite() { number } else { 0.0 })
            .map(|number| number.to_string())
            .collect::<Vec<_>>()
            .join("|");
        let record = format!("{name}|{}|{numbers}", style.replace('|', ""));
        let _ = with_host_mut(vm, |host| {
            if let Some(node) = host.refs.get(&node_id).and_then(|node| node.upgrade()) {
                let existing = node
                    .borrow()
                    .value
                    .get_attr("data-orinium-canvas-commands")
                    .unwrap_or("")
                    .to_string();
                let value = if existing.is_empty() {
                    record
                } else {
                    format!("{existing}\n{record}")
                };
                node.borrow_mut()
                    .value
                    .set_attr("data-orinium-canvas-commands", value);
            }
        });
    }
    mark_dom_dirty(vm);
    Ok(JSValue::undefined())
}

pub(super) fn canvas_fill_rect(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    canvas_command(vm, args, "fillRect")
}

pub(super) fn canvas_clear_rect(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    canvas_command(vm, args, "clearRect")
}

pub(super) fn canvas_stroke_rect(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    canvas_command(vm, args, "strokeRect")
}

pub(super) fn canvas_fill_text(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    canvas_command(vm, args, "fillText")
}

pub(super) fn canvas_record_command(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    canvas_command(vm, args, "drawImage")
}

pub(super) fn canvas_set_transform(_vm: &mut VM, _args: Vec<JSValue>) -> JSResult<JSValue> {
    Ok(JSValue::undefined())
}

pub(super) fn canvas_reset_transform(_vm: &mut VM, _args: Vec<JSValue>) -> JSResult<JSValue> {
    Ok(JSValue::undefined())
}

pub(super) fn canvas_measure_text(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let text = args.get(1).unwrap_or(&UNDEFINED).to_string();
    let mut metrics = JSObject::new();
    metrics.define_property(
        "width".to_string(),
        Property::read_only(JSValue::from_number(text.chars().count() as f64 * 6.0)),
    );
    Ok(JSValue::from_object(Rc::new(RefCell::new(metrics))))
}

pub(super) fn canvas_get_image_data(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let width = args.get(3).map(JSValue::to_number).unwrap_or(0.0).max(0.0) as usize;
    let height = args.get(4).map(JSValue::to_number).unwrap_or(0.0).max(0.0) as usize;
    let mut image_data = JSObject::new();
    image_data.define_property(
        "width".to_string(),
        Property::read_only(JSValue::from_number(width as f64)),
    );
    image_data.define_property(
        "height".to_string(),
        Property::read_only(JSValue::from_number(height as f64)),
    );
    image_data.define_property(
        "data".to_string(),
        Property::read_only(
            JSArray::from_vec(vec![JSValue::from_number(0.0); width * height * 4]).to_object(),
        ),
    );
    Ok(JSValue::from_object(Rc::new(RefCell::new(image_data))))
}

pub(super) fn canvas_create_gradient(_vm: &mut VM, _args: Vec<JSValue>) -> JSResult<JSValue> {
    let mut gradient = JSObject::new();
    // TODO: Store gradient color stops and resolve them when Canvas 2D paint styles are rendered.
    gradient.set(
        "addColorStop".to_string(),
        JSValue::from_native_function(noop),
    );
    Ok(JSValue::from_object(Rc::new(RefCell::new(gradient))))
}

pub(super) fn canvas_to_data_url(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let this = args.first().unwrap_or(&UNDEFINED);
    let Some(node) = dom_node(vm, this) else {
        return Err(JSError::TypeError(
            "toDataURL called on incompatible receiver".to_string(),
        ));
    };
    if node.borrow().value.tag_name() != Some("canvas") {
        return Err(JSError::TypeError(
            "toDataURL called on incompatible receiver".to_string(),
        ));
    }
    Ok(JSValue::from_string("data:image/png;base64,".to_string()))
}
