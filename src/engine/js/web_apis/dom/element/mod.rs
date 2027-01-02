use crate::engine::html::util::split_html_space;
use crate::engine::html::{DomTree, HtmlNodeType, Parser as HtmlParser};
use crate::engine::js::JsHost;
use crate::engine::js::common::{
    UNDEFINED, dom_node, is_callable, mark_dom_dirty, node_dom_id, noop, resolved_promise,
    with_host, with_host_mut,
};
use crate::engine::js::web_apis::dom::custom_elements::{
    fire_attribute_changed_callback, notify_subtree_connected, notify_subtree_disconnected,
};
use crate::engine::js::web_apis::dom::document::{
    create_text_node, document_get_elements_by_class_name, expose_detached_node, expose_node,
    expose_node_list, make_iframe_document,
};
use crate::engine::js::web_apis::dom::dom_exception::throw_dom_exception;
use crate::engine::js::web_apis::dom::events::event_flag;
use crate::engine::js::{
    JsDynamicImageRequest, JsDynamicScriptRequest, JsDynamicScriptSource, JsDynamicStyleRequest,
    JsIframeFetchRequest, JsLayoutMetrics,
};
use crate::engine::layouter::css_resolver::MediaEnvironment;
use crate::engine::origin::Origin;
use crate::engine::permissions::Permissions;
use crate::engine::tree::{NodeRef, TreeNode};
use pixi_byte::value::JSArray;
use pixi_byte::value::jsobject::{JSObject, Property};
use pixi_byte::vm::VM;
use pixi_byte::{JSError, JSResult, JSValue};
use std::cell::RefCell;
use std::rc::Rc;

pub(crate) const HTML_NAMESPACE: &str = "http://www.w3.org/1999/xhtml";
pub(crate) const SVG_NAMESPACE: &str = "http://www.w3.org/2000/svg";
pub(crate) const MATHML_NAMESPACE: &str = "http://www.w3.org/1998/Math/MathML";

mod attributes;
mod canvas;
mod events;
mod forms;
mod geometry;
mod iframe;
mod media;
mod node_ops;
mod nodes;
mod slots;
mod style;
mod table;

use self::attributes::*;
use self::canvas::*;
use self::events::*;
use self::forms::*;
use self::geometry::*;
use self::iframe::*;
use self::media::*;
use self::node_ops::*;
use self::nodes::*;
use self::slots::*;
use self::style::*;
use self::table::*;

pub(crate) use self::attributes::{qualified_attribute_name, set_named_attribute};
pub(crate) use self::events::element_dispatch_event;
pub(crate) use self::forms::{activate_submit_button, request_submit};
pub(crate) use self::geometry::{element_layout_metrics, element_layout_size, make_dom_rect};
pub(crate) use self::iframe::queue_iframe_fetch_if_needed;
pub(crate) use self::node_ops::{
    append_child, clone_node, get_element_children, get_inner_html, get_parent_element,
    import_node, insert_before, insert_nodes, namespace_uri, remove_child, replace_child,
    set_inner_html,
};
pub(crate) use self::nodes::{
    define_node_constants, make_comment_node, make_doctype_node, make_document_fragment,
    make_element, make_processing_instruction_node, make_text_node,
};
pub(crate) use self::slots::{slot_assigned_elements, slot_assigned_nodes};
pub(crate) use self::style::get_computed_style_declaration;
#[cfg(test)]
pub(crate) use self::style::style_property_name;

pub(crate) fn make_element_interface() -> (Rc<RefCell<JSObject>>, Rc<RefCell<JSObject>>) {
    let mut prototype = JSObject::new();
    prototype.set(
        "toggleAttribute".into(),
        JSValue::from_native_function(toggle_attribute),
    );
    prototype.define_property(
        "value".to_string(),
        accessor_property(get_element_value, set_element_value),
    );
    prototype.define_property(
        "src".to_string(),
        accessor_property(get_element_src, set_element_src),
    );
    prototype.define_property(
        "href".to_string(),
        accessor_property(get_element_href, set_element_href),
    );
    for (name, getter) in [
        (
            "pathname",
            get_element_pathname as pixi_byte::NativeFunctionType,
        ),
        ("search", get_element_search),
        ("hash", get_element_hash),
        ("protocol", get_element_protocol),
        ("host", get_element_host),
        ("hostname", get_element_hostname),
        ("port", get_element_port),
        ("origin", get_element_origin),
    ] {
        prototype.define_property(name.to_string(), read_only_accessor_property(getter));
    }
    prototype.define_property(
        "rel".to_string(),
        accessor_property(get_element_rel, set_element_rel),
    );
    prototype.define_property(
        "type".to_string(),
        accessor_property(get_element_type, set_element_type),
    );
    prototype.define_property(
        "charset".to_string(),
        accessor_property(get_element_charset, set_element_charset),
    );
    prototype.define_property(
        "crossOrigin".to_string(),
        accessor_property(get_element_cross_origin, set_element_cross_origin),
    );
    prototype.define_property(
        "width".to_string(),
        accessor_property(get_element_width, set_element_width),
    );
    prototype.define_property(
        "height".to_string(),
        accessor_property(get_element_height, set_element_height),
    );
    prototype.define_property(
        "clientWidth".to_string(),
        read_only_accessor_property(get_element_client_width),
    );
    prototype.define_property(
        "clientHeight".to_string(),
        read_only_accessor_property(get_element_client_height),
    );
    prototype.define_property(
        "offsetWidth".to_string(),
        read_only_accessor_property(get_element_offset_width),
    );
    prototype.define_property(
        "offsetHeight".to_string(),
        read_only_accessor_property(get_element_offset_height),
    );
    prototype.define_property(
        "offsetLeft".to_string(),
        read_only_accessor_property(get_element_offset_left),
    );
    prototype.define_property(
        "offsetTop".to_string(),
        read_only_accessor_property(get_element_offset_top),
    );
    prototype.define_property(
        "checked".to_string(),
        accessor_property(get_element_checked, set_element_checked),
    );
    prototype.define_property(
        "defaultChecked".to_string(),
        accessor_property(get_element_default_checked, set_element_default_checked),
    );
    prototype.define_property(
        "selected".to_string(),
        accessor_property(get_element_selected, set_element_selected),
    );
    prototype.define_property(
        "hidden".to_string(),
        accessor_property(get_element_hidden, set_element_hidden),
    );
    prototype.define_property(
        "options".to_string(),
        read_only_accessor_property(get_element_options),
    );
    prototype.define_property(
        "selectedIndex".to_string(),
        accessor_property(get_element_selected_index, set_element_selected_index),
    );
    prototype.define_property(
        "disabled".to_string(),
        accessor_property(get_element_disabled, set_element_disabled),
    );
    prototype.define_property(
        "multiple".to_string(),
        accessor_property(get_element_multiple, set_element_multiple),
    );
    prototype.define_property(
        "async".to_string(),
        accessor_property(get_element_async, set_element_async),
    );
    prototype.define_property(
        "defer".to_string(),
        accessor_property(get_element_defer, set_element_defer),
    );
    prototype.define_property(
        "paused".to_string(),
        read_only_accessor_property(get_media_paused),
    );
    prototype.define_property(
        "ended".to_string(),
        read_only_accessor_property(get_media_ended),
    );
    prototype.define_property(
        "duration".to_string(),
        read_only_accessor_property(get_media_duration),
    );
    prototype.define_property(
        "readyState".to_string(),
        read_only_accessor_property(get_media_ready_state),
    );
    prototype.define_property(
        "currentTime".to_string(),
        accessor_property(get_media_current_time, set_media_current_time),
    );
    prototype.define_property(
        "volume".to_string(),
        accessor_property(get_media_volume, set_media_volume),
    );
    prototype.define_property(
        "muted".to_string(),
        accessor_property(get_media_muted, set_media_muted),
    );
    prototype.set(
        "play".to_string(),
        JSValue::from_native_function(element_media_play),
    );
    prototype.set(
        "pause".to_string(),
        JSValue::from_native_function(element_media_pause),
    );
    prototype.set(
        "load".to_string(),
        JSValue::from_native_function(element_media_load),
    );
    prototype.set(
        "getContext".to_string(),
        JSValue::from_native_function(canvas_get_context),
    );
    prototype.set(
        "toDataURL".to_string(),
        JSValue::from_native_function(canvas_to_data_url),
    );
    prototype.set(
        "getBoundingClientRect".to_string(),
        JSValue::from_native_function(get_bounding_client_rect),
    );
    // Selector and adjacency helpers are also on the interface prototype:
    // libraries feature-detect them with `Element.prototype.matches` before
    // using them on individual elements.
    prototype.set(
        "closest".to_string(),
        JSValue::from_native_function(element_closest),
    );
    prototype.set(
        "matches".to_string(),
        JSValue::from_native_function(element_matches),
    );
    prototype.set(
        "querySelector".to_string(),
        JSValue::from_native_function(element_query_selector),
    );
    prototype.set(
        "querySelectorAll".to_string(),
        JSValue::from_native_function(element_query_selector_all),
    );
    prototype.set(
        "insertAdjacentElement".to_string(),
        JSValue::from_native_function(element_insert_adjacent_element),
    );
    prototype.set(
        "insertAdjacentHTML".to_string(),
        JSValue::from_native_function(element_insert_adjacent_html),
    );
    prototype.set(
        "insertAdjacentText".to_string(),
        JSValue::from_native_function(element_insert_adjacent_text),
    );
    prototype.set(
        "getAttribute".to_string(),
        JSValue::from_native_function(get_attribute),
    );
    prototype.set(
        "setAttribute".to_string(),
        JSValue::from_native_function(set_attribute),
    );
    prototype.set(
        "setAttributeNS".to_string(),
        JSValue::from_native_function(set_attribute_ns),
    );
    prototype.set(
        "hasAttribute".to_string(),
        JSValue::from_native_function(has_attribute),
    );
    prototype.set(
        "removeAttribute".to_string(),
        JSValue::from_native_function(remove_attribute),
    );
    prototype.set(
        "getAttributeNames".to_string(),
        JSValue::from_native_function(get_attribute_names),
    );
    prototype.set(
        "hasAttributes".to_string(),
        JSValue::from_native_function(has_attributes),
    );
    prototype.set(
        "focus".to_string(),
        JSValue::from_native_function(focus_element),
    );
    prototype.set(
        "blur".to_string(),
        JSValue::from_native_function(blur_element),
    );
    prototype.set(
        "click".to_string(),
        JSValue::from_native_function(element_click),
    );
    prototype.define_property(
        "previousElementSibling".to_string(),
        read_only_accessor_property(get_previous_element_sibling),
    );
    prototype.define_property(
        "nextElementSibling".to_string(),
        read_only_accessor_property(get_next_element_sibling),
    );
    prototype.set(
        "getAnimations".to_string(),
        JSValue::from_native_function(element_get_animations),
    );
    prototype.set(
        "requestFullscreen".to_string(),
        JSValue::from_native_function(element_request_fullscreen),
    );
    prototype.set(
        "scrollIntoView".to_string(),
        JSValue::from_native_function(element_scroll_into_view),
    );
    prototype.set(
        "scrollTo".to_string(),
        JSValue::from_native_function(element_scroll_to),
    );
    // `scroll()` and `scrollBy()` share `scrollTo`'s geometry handling.
    prototype.set(
        "scroll".to_string(),
        JSValue::from_native_function(element_scroll_to),
    );
    prototype.set(
        "scrollBy".to_string(),
        JSValue::from_native_function(element_scroll_to),
    );
    prototype.set(
        "attachShadow".to_string(),
        JSValue::from_native_function(super::shadow_dom::element_attach_shadow),
    );
    prototype.define_property(
        "shadowRoot".to_string(),
        read_only_accessor_property(super::shadow_dom::get_shadow_root),
    );
    // `ParentNode` mixin: `append`, `prepend`, `replaceChildren`. Shared with
    // `Document`, `DocumentFragment`, and `ShadowRoot`.
    super::parent_node::install_parent_node_methods(&mut prototype);
    let prototype = Rc::new(RefCell::new(prototype));
    let mut constructor = JSObject::new();
    constructor.define_property(
        "prototype".to_string(),
        Property::read_only(JSValue::from_object(Rc::clone(&prototype))),
    );
    (prototype, Rc::new(RefCell::new(constructor)))
}

/// Builds the `Node` interface (constructor + prototype).
///
/// Exposes the tree-traversal accessors as *configurable* properties so
/// WebComponents polyfills (which gate on
/// `Object.getOwnPropertyDescriptor(Node.prototype, "firstChild").configurable`)
/// recognize native-like light-DOM behavior and skip invasive patching.
pub(crate) fn make_node_interface() -> (Rc<RefCell<JSObject>>, Rc<RefCell<JSObject>>) {
    let mut prototype = JSObject::new();
    prototype.define_property(
        "firstChild".to_string(),
        configurable_read_only_accessor_property(get_first_child),
    );
    prototype.define_property(
        "lastChild".to_string(),
        configurable_read_only_accessor_property(get_last_child),
    );
    prototype.define_property(
        "childNodes".to_string(),
        configurable_read_only_accessor_property(get_child_nodes),
    );
    prototype.define_property(
        "parentNode".to_string(),
        configurable_read_only_accessor_property(get_parent_node),
    );
    prototype.define_property(
        "parentElement".to_string(),
        configurable_read_only_accessor_property(get_parent_element),
    );
    prototype.define_property(
        "nextSibling".to_string(),
        configurable_read_only_accessor_property(get_next_sibling),
    );
    prototype.define_property(
        "previousSibling".to_string(),
        configurable_read_only_accessor_property(get_previous_sibling),
    );
    prototype.define_property(
        "textContent".to_string(),
        configurable_accessor_property(get_text_content, set_text_content),
    );
    prototype.define_property(
        "isConnected".to_string(),
        configurable_read_only_accessor_property(get_is_connected),
    );
    prototype.define_property(
        "ownerDocument".to_string(),
        configurable_read_only_accessor_property(get_owner_document),
    );
    prototype.set(
        "dispatchEvent".to_string(),
        JSValue::from_native_function(element_dispatch_event),
    );
    prototype.set(
        "addEventListener".to_string(),
        JSValue::from_native_function(add_element_event_listener),
    );
    prototype.set(
        "removeEventListener".to_string(),
        JSValue::from_native_function(remove_element_event_listener),
    );
    prototype.set(
        "getRootNode".to_string(),
        JSValue::from_native_function(node_get_root_node),
    );
    prototype.set(
        "appendChild".to_string(),
        JSValue::from_native_function(append_child),
    );
    prototype.set(
        "insertBefore".to_string(),
        JSValue::from_native_function(insert_before),
    );
    prototype.set(
        "removeChild".to_string(),
        JSValue::from_native_function(remove_child),
    );
    prototype.set(
        "cloneNode".to_string(),
        JSValue::from_native_function(clone_node),
    );
    prototype.set(
        "before".to_string(),
        JSValue::from_native_function(node_before),
    );
    prototype.set(
        "after".to_string(),
        JSValue::from_native_function(node_after),
    );
    prototype.set(
        "replaceWith".to_string(),
        JSValue::from_native_function(node_replace_with),
    );
    prototype.set(
        "dispatchEvent".to_string(),
        JSValue::from_native_function(element_dispatch_event),
    );
    prototype.set(
        "contains".to_string(),
        JSValue::from_native_function(element_contains),
    );
    prototype.set(
        "hasChildNodes".to_string(),
        JSValue::from_native_function(element_has_child_nodes),
    );
    prototype.define_property(
        "assignedSlot".to_string(),
        read_only_accessor_property(element_assigned_slot),
    );
    prototype.define_property(
        "slot".to_string(),
        accessor_property(get_element_slot, set_element_slot),
    );
    prototype.define_property(
        "open".to_string(),
        accessor_property(get_element_open, set_element_open),
    );
    let prototype = Rc::new(RefCell::new(prototype));
    let mut constructor = JSObject::new();
    constructor.define_property(
        "prototype".to_string(),
        Property::read_only(JSValue::from_object(Rc::clone(&prototype))),
    );
    (prototype, Rc::new(RefCell::new(constructor)))
}

pub(crate) fn accessor_property(
    getter: pixi_byte::NativeFunctionType,
    setter: pixi_byte::NativeFunctionType,
) -> Property {
    Property {
        value: JSValue::undefined(),
        enumerable: true,
        writable: false,
        // Web IDL attributes live on interface prototypes as configurable
        // accessors. React and similar libraries install an own-property
        // value tracker on form controls, which must be allowed to shadow
        // this prototype accessor.
        configurable: true,
        getter: Some(JSValue::from_native_function(getter)),
        setter: Some(JSValue::from_native_function(setter)),
    }
}

pub(crate) fn read_only_accessor_property(getter: pixi_byte::NativeFunctionType) -> Property {
    Property {
        value: JSValue::undefined(),
        enumerable: true,
        writable: false,
        configurable: false,
        getter: Some(JSValue::from_native_function(getter)),
        setter: None,
    }
}

/// Configurable, non-enumerable read-only accessor property.
///
/// Prototype interfaces (e.g. `Node.prototype`) expose their accessors as
/// configurable per the DOM spec. WebComponent polyfills gate on this via
/// `Object.getOwnPropertyDescriptor(...).configurable`.
pub(crate) fn configurable_read_only_accessor_property(
    getter: pixi_byte::NativeFunctionType,
) -> Property {
    Property {
        value: JSValue::undefined(),
        enumerable: false,
        writable: false,
        configurable: true,
        getter: Some(JSValue::from_native_function(getter)),
        setter: None,
    }
}

/// Configurable, non-enumerable accessor property with getter and setter.
pub(crate) fn configurable_accessor_property(
    getter: pixi_byte::NativeFunctionType,
    setter: pixi_byte::NativeFunctionType,
) -> Property {
    Property {
        value: JSValue::undefined(),
        enumerable: false,
        writable: false,
        configurable: true,
        getter: Some(JSValue::from_native_function(getter)),
        setter: Some(JSValue::from_native_function(setter)),
    }
}

const CANVAS_NODE_ID: &str = "__orinium_canvas_node_id";

const CANVAS_COMMANDS: &str = "__orinium_canvas_commands";

const CANVAS_CONTEXT_KIND: &str = "__orinium_canvas_context_kind";
