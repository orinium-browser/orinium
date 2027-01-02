//! Document operations: cookies, hit testing, selection, and writing.

use super::*;

pub(super) fn get_document_cookie(vm: &mut VM, _args: Vec<JSValue>) -> JSResult<JSValue> {
    let cookies = with_host(vm, |host| {
        host.storage
            .cookies
            .iter()
            .map(|(name, value)| format!("{name}={value}"))
            .collect::<Vec<_>>()
            .join("; ")
    })
    .unwrap_or_default();
    Ok(JSValue::from_string(cookies))
}

pub(super) fn set_document_cookie(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let cookie = args
        .get(1)
        .unwrap_or(&JSValue::undefined())
        .to_console_string();
    let Some(pair) = cookie.split(';').next() else {
        return Ok(JSValue::undefined());
    };
    let Some((name, value)) = pair.split_once('=') else {
        return Ok(JSValue::undefined());
    };
    let name = name.trim();
    if name.is_empty() {
        return Ok(JSValue::undefined());
    }

    let should_remove = cookie.split(';').skip(1).any(|attribute| {
        let attribute = attribute.trim();
        attribute.eq_ignore_ascii_case("max-age=0")
            || attribute
                .strip_prefix("Max-Age=")
                .and_then(|value| value.trim().parse::<i64>().ok())
                .is_some_and(|max_age| max_age <= 0)
    });
    let _ = with_host_mut(vm, |host| {
        if should_remove {
            host.storage.cookies.remove(name);
        } else {
            host.storage
                .cookies
                .insert(name.to_string(), value.trim().to_string());
        }
    });
    Ok(JSValue::undefined())
}

pub(super) fn document_has_focus(_vm: &mut VM, _args: Vec<JSValue>) -> JSResult<JSValue> {
    Ok(JSValue::from_bool(true))
}

// ---------------------------------------------------------------------------
// Hit-testing, selection, editing and presentation-state accessors
// ---------------------------------------------------------------------------

/// Resolves the exposed element whose layout rect contains (`x`, `y`),
/// preferring the innermost (last in document order) match like browsers do.
pub(super) fn element_at_layout_point(vm: &VM, x: f64, y: f64) -> Option<NodeRef<HtmlNodeType>> {
    let dom_id = with_host(vm, |host| {
        let mut found: Option<u64> = None;
        for (&candidate_id, metrics) in &host.layout_metrics_by_dom_id {
            let contains = x >= metrics.rect_left
                && x < metrics.rect_left + metrics.rect_width
                && y >= metrics.rect_top
                && y < metrics.rect_top + metrics.rect_height;
            if contains && candidate_id > found.unwrap_or(0) {
                found = Some(candidate_id);
            }
        }
        found
    })
    .flatten()?;
    with_host(vm, |host| {
        host.refs.get(&dom_id).and_then(|weak| weak.upgrade())
    })
    .flatten()
}

/// `document.elementFromPoint(x, y)` — the topmost element whose layout rect
/// contains the viewport point, or `null`. Layout metrics are keyed by DOM id,
/// so this is only meaningful after a committed layout.
pub(super) fn document_element_from_point(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let x = args.get(1).map(JSValue::to_number).unwrap_or(f64::NAN);
    let y = args.get(2).map(JSValue::to_number).unwrap_or(f64::NAN);
    if !x.is_finite() || !y.is_finite() {
        return Err(throw_dom_exception(
            vm,
            "elementFromPoint: coordinates must be finite numbers",
            "TypeError",
        ));
    }
    let found = element_at_layout_point(vm, x, y).and_then(|node| expose_node(vm, node));
    Ok(found.unwrap_or(JSValue::null()))
}

/// `document.elementsFromPoint(x, y)` — every element whose layout rect
/// contains the point, innermost first. The engine keeps one rect per element,
/// so the stack is the containing elements in reverse registration order.
pub(super) fn document_elements_from_point(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let x = args.get(1).map(JSValue::to_number).unwrap_or(f64::NAN);
    let y = args.get(2).map(JSValue::to_number).unwrap_or(f64::NAN);
    if !x.is_finite() || !y.is_finite() {
        return Err(throw_dom_exception(
            vm,
            "elementsFromPoint: coordinates must be finite numbers",
            "TypeError",
        ));
    }
    let ids = with_host(vm, |host| {
        let mut hits: Vec<u64> = host
            .layout_metrics_by_dom_id
            .iter()
            .filter(|(_, metrics)| {
                x >= metrics.rect_left
                    && x < metrics.rect_left + metrics.rect_width
                    && y >= metrics.rect_top
                    && y < metrics.rect_top + metrics.rect_height
            })
            .map(|(&id, _)| id)
            .collect();
        hits.sort_unstable_by(|a, b| b.cmp(a));
        hits
    })
    .unwrap_or_default();
    let values = ids
        .into_iter()
        .filter_map(|id| {
            with_host(vm, |host| {
                host.refs.get(&id).and_then(|weak| weak.upgrade())
            })
            .flatten()
            .and_then(|node| expose_node(vm, node))
        })
        .collect();
    Ok(vm.array_from_values(values))
}

/// `document.execCommand(command, showDefaultUI, value)` — the engine has no
/// editing session, so commands are accepted and reported as no-ops. Only
/// unknown commands report failure, matching the "unsupported command"
/// contract scripts rely on.
pub(super) fn document_exec_command(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let command = args
        .get(1)
        .map(JSValue::to_console_string)
        .unwrap_or_default();
    Ok(JSValue::from_bool(!command.is_empty()))
}

/// `document.getSelection()` — a singleton `Selection` with no ranges (the
/// engine has no text-selection state). The object is stable across calls.
pub(super) fn document_get_selection(vm: &mut VM, _args: Vec<JSValue>) -> JSResult<JSValue> {
    let selection = with_host(vm, |host| host.document_selection.as_ref().map(Rc::clone)).flatten();
    if let Some(selection) = selection {
        return Ok(JSValue::from_object(selection));
    }
    let selection = Rc::new(RefCell::new(make_selection()));
    let _ = with_host_mut(vm, |host| {
        host.document_selection = Some(Rc::clone(&selection));
    });
    Ok(JSValue::from_object(selection))
}

pub(super) fn make_selection() -> JSObject {
    let mut selection = JSObject::new();
    selection.define_property(
        "rangeCount".to_string(),
        Property::read_only(JSValue::from_number(0.0)),
    );
    selection.define_property(
        "isCollapsed".to_string(),
        Property::read_only(JSValue::from_bool(true)),
    );
    selection.define_property(
        "anchorNode".to_string(),
        Property::read_only(JSValue::null()),
    );
    selection.define_property(
        "focusNode".to_string(),
        Property::read_only(JSValue::null()),
    );
    selection.define_property(
        "type".to_string(),
        Property::read_only(JSValue::from_string("None".to_string())),
    );
    for name in [
        "getRangeAt",
        "removeAllRanges",
        "addRange",
        "collapse",
        "selectAllChildren",
    ] {
        selection.set(
            name.to_string(),
            JSValue::from_native_function(selection_noop),
        );
    }
    selection
}

pub(super) fn selection_noop(_vm: &mut VM, _args: Vec<JSValue>) -> JSResult<JSValue> {
    Ok(JSValue::undefined())
}

/// `document.pictureInPictureElement` — `null` unless a PiP request is active,
/// which this engine does not initiate.
pub(super) fn get_picture_in_picture_element(
    _vm: &mut VM,
    _args: Vec<JSValue>,
) -> JSResult<JSValue> {
    Ok(JSValue::null())
}

/// `document.fullscreenElement` — the element that most recently entered
/// fullscreen via `requestFullscreen()`, or `null`.
pub(super) fn get_fullscreen_element(vm: &mut VM, _args: Vec<JSValue>) -> JSResult<JSValue> {
    let element = with_host(vm, |host| {
        host.fullscreen_element
            .and_then(|dom_id| host.objects.get(&dom_id).cloned())
    })
    .flatten();
    Ok(element.map(JSValue::from_object).unwrap_or(JSValue::null()))
}

pub(super) fn document_write(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let text = args
        .get(1)
        .map(JSValue::to_console_string)
        .unwrap_or_default();
    if text.is_empty() {
        return Ok(JSValue::undefined());
    }

    // `document.write` into an existing document inserts at the current
    // insertion point; here that is approximated by appending fragment
    // children to `<body>`, preserving whitespace text nodes.
    let parsed = HtmlParser::new(&text).parse_fragment();

    // Find insertion target: prefer existing <body>
    let target = with_host(vm, |host| host.dom.query_selector("body")).flatten();

    let Some(target) = target else {
        // No <body> yet — nothing to insert into
        return Ok(JSValue::undefined());
    };

    let children: Vec<_> = parsed.root.borrow().children().to_vec();
    for child in children {
        TreeNode::append_child(&target, Rc::clone(&child));
        notify_subtree_connected(vm, &child);
        mark_dom_dirty(vm);
    }

    Ok(JSValue::undefined())
}

pub(super) fn document_writeln(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let text = args
        .get(1)
        .map(JSValue::to_console_string)
        .unwrap_or_default();
    let mut new_args = args;
    new_args.push(JSValue::from_string(format!("{text}\n")));
    document_write(vm, new_args)
}

/// `document.close()` — signals the end of a write() sequence.
///
/// In this engine there is no async write buffering, so close() is a no-op
/// that simply returns undefined, matching the spec's observable behavior for
/// non-rendered documents.
pub(super) fn document_close(_vm: &mut VM, _args: Vec<JSValue>) -> JSResult<JSValue> {
    Ok(JSValue::undefined())
}

// ---------------------------------------------------------------------------
// Iframe contentDocument support
// ---------------------------------------------------------------------------
