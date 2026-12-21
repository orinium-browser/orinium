use super::*;

pub(crate) fn make_element(
    tag_name: String,
    _attr_id: String,
    dom_id: u64,
    prototype: Rc<RefCell<JSObject>>,
    constructor: Rc<RefCell<JSObject>>,
) -> Rc<RefCell<JSObject>> {
    let mut obj = JSObject::with_prototype(Some(prototype));
    define_node_id(&mut obj, dom_id);
    define_node_constants(&mut obj);
    obj.define_property(
        "constructor".to_string(),
        Property {
            configurable: true,
            enumerable: false,
            ..Property::read_only(JSValue::from_object(constructor))
        },
    );
    // Namespaced elements (created via createElementNS) keep their qualified
    // name exactly (e.g. "prefix:localname"); HTML elements are uppercased per
    // the legacy DOM convention (e.g. "div" -> "DIV").
    let display_name = if tag_name.contains(':') {
        tag_name.clone()
    } else {
        tag_name.to_ascii_uppercase()
    };
    let (prefix, local_name) = match tag_name.split_once(':') {
        Some((prefix, local)) => (Some(prefix.to_string()), local.to_string()),
        None => (None, tag_name.clone()),
    };
    obj.define_property(
        "nodeType".to_string(),
        Property::read_only(JSValue::from_number(1.0)),
    );
    obj.define_property(
        "nodeName".to_string(),
        Property::read_only(JSValue::from_string(display_name.clone())),
    );
    obj.define_property(
        "tagName".to_string(),
        Property::read_only(JSValue::from_string(display_name)),
    );
    obj.define_property(
        "localName".to_string(),
        Property::read_only(JSValue::from_string(local_name)),
    );
    obj.define_property(
        "prefix".to_string(),
        Property::read_only(match prefix {
            Some(prefix) => JSValue::from_string(prefix),
            None => JSValue::null(),
        }),
    );
    if tag_name.eq_ignore_ascii_case("iframe") {
        obj.define_property(
            "contentDocument".to_string(),
            read_only_accessor_property(get_iframe_content_document),
        );
        obj.define_property(
            "contentWindow".to_string(),
            read_only_accessor_property(get_iframe_content_window),
        );
    }
    match tag_name.to_ascii_lowercase().as_str() {
        "img" => {
            obj.define_property(
                "complete".to_string(),
                read_only_accessor_property(get_image_complete),
            );
        }
        "style" => {
            obj.define_property(
                "sheet".into(),
                read_only_accessor_property(super::super::stylesheet::get_sheet),
            );
        }
        "meta" => {
            obj.define_property(
                "name".into(),
                accessor_property(get_element_name, set_element_name),
            );
            obj.define_property(
                "content".into(),
                accessor_property(get_meta_content, set_meta_content),
            );
        }
        "template" => {
            obj.define_property(
                "content".to_string(),
                read_only_accessor_property(get_template_content),
            );
        }
        "table" => {
            obj.define_property(
                "tBodies".to_string(),
                read_only_accessor_property(get_table_bodies),
            );
            obj.define_property(
                "rows".to_string(),
                read_only_accessor_property(get_table_rows),
            );
            obj.define_property(
                "caption".to_string(),
                accessor_property(get_table_caption, set_table_caption),
            );
            obj.define_property(
                "tHead".to_string(),
                accessor_property(get_table_section_head, set_table_section_head),
            );
            obj.define_property(
                "tFoot".to_string(),
                accessor_property(get_table_section_foot, set_table_section_foot),
            );
            obj.set(
                "insertRow".to_string(),
                JSValue::from_native_function(insert_row),
            );
            obj.set(
                "createCaption".to_string(),
                JSValue::from_native_function(create_table_caption),
            );
            obj.set(
                "deleteCaption".to_string(),
                JSValue::from_native_function(delete_table_caption),
            );
            obj.set(
                "createTHead".to_string(),
                JSValue::from_native_function(create_table_section_head),
            );
            obj.set(
                "deleteTHead".to_string(),
                JSValue::from_native_function(delete_table_section_head),
            );
            obj.set(
                "createTFoot".to_string(),
                JSValue::from_native_function(create_table_section_foot),
            );
            obj.set(
                "deleteTFoot".to_string(),
                JSValue::from_native_function(delete_table_section_foot),
            );
            obj.set(
                "deleteRow".to_string(),
                JSValue::from_native_function(delete_row),
            );
        }
        "tbody" | "thead" | "tfoot" => {
            obj.define_property(
                "rows".to_string(),
                read_only_accessor_property(get_section_rows),
            );
            obj.set(
                "insertRow".to_string(),
                JSValue::from_native_function(section_insert_row),
            );
            obj.set(
                "deleteRow".to_string(),
                JSValue::from_native_function(delete_section_row),
            );
        }
        "td" | "th" => {
            obj.define_property(
                "colSpan".into(),
                accessor_property(get_cell_span::<false>, set_cell_span::<false>),
            );
            obj.define_property(
                "rowSpan".into(),
                accessor_property(get_cell_span::<true>, set_cell_span::<true>),
            );
        }
        "tr" => {
            obj.define_property(
                "cells".to_string(),
                read_only_accessor_property(get_row_cells),
            );
            obj.define_property(
                "rowIndex".to_string(),
                read_only_accessor_property(get_row_index),
            );
            obj.define_property(
                "sectionRowIndex".to_string(),
                read_only_accessor_property(get_section_row_index),
            );
            obj.set(
                "insertCell".to_string(),
                JSValue::from_native_function(insert_cell),
            );
            obj.set(
                "deleteCell".to_string(),
                JSValue::from_native_function(delete_cell),
            );
        }
        "form" => {
            obj.define_property(
                "elements".to_string(),
                read_only_accessor_property(get_form_elements),
            );
            obj.define_property(
                "action".to_string(),
                accessor_property(get_element_action, set_element_action),
            );
            obj.define_property(
                "method".to_string(),
                accessor_property(get_element_method, set_element_method),
            );
            obj.set(
                "requestSubmit".to_string(),
                JSValue::from_native_function(form_request_submit),
            );
            obj.set(
                "submit".to_string(),
                JSValue::from_native_function(form_submit),
            );
        }
        "input" | "select" | "textarea" | "button" => {
            obj.define_property(
                "name".to_string(),
                accessor_property(get_element_name, set_element_name),
            );
        }
        _ => {}
    }
    if tag_name == "select" {
        obj.set("add".to_string(), JSValue::from_native_function(select_add));
    }
    if tag_name == "object" {
        // `object.data` reflects the `data` attribute as a resolved URL, so it
        // goes through the same URL resolution as `href`/`src`.
        obj.define_property(
            "data".to_string(),
            read_only_accessor_property(get_element_object_data),
        );
    }
    obj.define_property(
        "id".to_string(),
        accessor_property(get_element_id, set_element_id),
    );
    obj.define_property(
        "textContent".to_string(),
        accessor_property(get_text_content, set_text_content),
    );
    obj.define_property(
        "innerText".to_string(),
        accessor_property(get_inner_text, set_inner_text),
    );
    obj.define_property(
        "innerHTML".to_string(),
        accessor_property(get_inner_html, set_inner_html),
    );
    obj.define_property(
        "outerHTML".to_string(),
        read_only_accessor_property(get_outer_html),
    );
    obj.define_property(
        "parentNode".to_string(),
        read_only_accessor_property(get_parent_node),
    );
    obj.define_property(
        "parentElement".to_string(),
        read_only_accessor_property(get_parent_element),
    );
    obj.define_property(
        "isConnected".to_string(),
        read_only_accessor_property(get_is_connected),
    );
    obj.define_property(
        "ownerDocument".to_string(),
        read_only_accessor_property(get_owner_document),
    );
    obj.define_property(
        "namespaceURI".to_string(),
        read_only_accessor_property(get_namespace_uri),
    );
    obj.define_property(
        "childNodes".to_string(),
        read_only_accessor_property(get_child_nodes),
    );
    obj.define_property(
        "firstChild".to_string(),
        read_only_accessor_property(get_first_child),
    );
    obj.define_property(
        "lastChild".to_string(),
        read_only_accessor_property(get_last_child),
    );
    obj.define_property(
        "nextSibling".to_string(),
        read_only_accessor_property(get_next_sibling),
    );
    obj.define_property(
        "previousSibling".to_string(),
        read_only_accessor_property(get_previous_sibling),
    );
    obj.define_property(
        "children".to_string(),
        read_only_accessor_property(get_element_children),
    );
    obj.define_property(
        "classList".to_string(),
        read_only_accessor_property(get_class_list),
    );
    obj.define_property(
        "attributes".into(),
        read_only_accessor_property(super::super::attributes::attributes),
    );
    obj.define_property(
        "dataset".to_string(),
        read_only_accessor_property(get_dataset),
    );
    obj.define_property(
        "className".to_string(),
        accessor_property(get_class_name, set_class_name),
    );
    obj.define_property("style".to_string(), read_only_accessor_property(get_style));
    obj.set(
        "getAttribute".to_string(),
        JSValue::from_native_function(get_attribute),
    );
    obj.set(
        "hasAttribute".to_string(),
        JSValue::from_native_function(has_attribute),
    );
    obj.set(
        "setAttribute".to_string(),
        JSValue::from_native_function(set_attribute),
    );
    obj.set(
        "setAttributeNS".to_string(),
        JSValue::from_native_function(set_attribute_ns),
    );
    obj.set(
        "removeAttribute".to_string(),
        JSValue::from_native_function(remove_attribute),
    );
    obj.set(
        "addEventListener".to_string(),
        JSValue::from_native_function(add_element_event_listener),
    );
    obj.set(
        "removeEventListener".to_string(),
        JSValue::from_native_function(remove_element_event_listener),
    );
    obj.set(
        "querySelector".to_string(),
        JSValue::from_native_function(element_query_selector),
    );
    obj.set(
        "querySelectorAll".to_string(),
        JSValue::from_native_function(element_query_selector_all),
    );
    obj.set(
        "getElementsByTagName".to_string(),
        JSValue::from_native_function(element_get_elements_by_tag_name),
    );
    obj.set(
        "getElementsByClassName".to_string(),
        JSValue::from_native_function(document_get_elements_by_class_name),
    );
    obj.set(
        "dispatchEvent".to_string(),
        JSValue::from_native_function(element_dispatch_event),
    );
    obj.set(
        "contains".to_string(),
        JSValue::from_native_function(element_contains),
    );
    obj.set(
        "hasChildNodes".to_string(),
        JSValue::from_native_function(element_has_child_nodes),
    );
    obj.set(
        "click".to_string(),
        JSValue::from_native_function(element_click),
    );
    obj.set(
        "focus".to_string(),
        JSValue::from_native_function(focus_element),
    );
    obj.set(
        "blur".to_string(),
        JSValue::from_native_function(blur_element),
    );
    obj.set(
        "appendChild".to_string(),
        JSValue::from_native_function(append_child),
    );
    obj.set(
        "append".to_string(),
        JSValue::from_native_function(element_append),
    );
    obj.set(
        "insertBefore".to_string(),
        JSValue::from_native_function(insert_before),
    );
    obj.set(
        "removeChild".to_string(),
        JSValue::from_native_function(remove_child),
    );
    obj.set(
        "remove".to_string(),
        JSValue::from_native_function(remove_node),
    );
    obj.set(
        "replaceChild".to_string(),
        JSValue::from_native_function(replace_child),
    );
    obj.set(
        "cloneNode".to_string(),
        JSValue::from_native_function(clone_node),
    );
    obj.set(
        "closest".to_string(),
        JSValue::from_native_function(element_closest),
    );
    obj.set(
        "matches".to_string(),
        JSValue::from_native_function(element_matches),
    );
    obj.set(
        "insertAdjacentElement".to_string(),
        JSValue::from_native_function(element_insert_adjacent_element),
    );
    Rc::new(RefCell::new(obj))
}

pub(crate) fn make_text_node(dom_id: u64) -> Rc<RefCell<JSObject>> {
    let mut obj = JSObject::new();
    define_node_id(&mut obj, dom_id);
    define_node_constants(&mut obj);
    obj.define_property(
        "nodeType".to_string(),
        Property::read_only(JSValue::from_number(3.0)),
    );
    obj.define_property(
        "nodeName".to_string(),
        Property::read_only(JSValue::from_string("#text".to_string())),
    );
    obj.define_property(
        "textContent".to_string(),
        accessor_property(get_text_content, set_text_content),
    );
    obj.define_property(
        "nodeValue".to_string(),
        accessor_property(get_text_content, set_text_content),
    );
    obj.define_property(
        "data".to_string(),
        accessor_property(get_text_content, set_text_content),
    );
    obj.define_property(
        "parentNode".to_string(),
        read_only_accessor_property(get_parent_node),
    );
    obj.define_property(
        "parentElement".to_string(),
        read_only_accessor_property(get_parent_element),
    );
    obj.define_property(
        "isConnected".to_string(),
        read_only_accessor_property(get_is_connected),
    );
    obj.define_property(
        "ownerDocument".to_string(),
        read_only_accessor_property(get_owner_document),
    );
    obj.define_property(
        "childNodes".to_string(),
        read_only_accessor_property(get_child_nodes),
    );
    obj.define_property(
        "firstChild".to_string(),
        read_only_accessor_property(get_first_child),
    );
    obj.define_property(
        "lastChild".to_string(),
        read_only_accessor_property(get_last_child),
    );
    obj.define_property(
        "nextSibling".to_string(),
        read_only_accessor_property(get_next_sibling),
    );
    obj.define_property(
        "previousSibling".to_string(),
        read_only_accessor_property(get_previous_sibling),
    );
    obj.set(
        "remove".to_string(),
        JSValue::from_native_function(remove_node),
    );
    Rc::new(RefCell::new(obj))
}

pub(crate) fn make_comment_node(dom_id: u64) -> Rc<RefCell<JSObject>> {
    let mut obj = JSObject::new();
    define_node_id(&mut obj, dom_id);
    define_node_constants(&mut obj);
    obj.define_property(
        "nodeType".to_string(),
        Property::read_only(JSValue::from_number(8.0)),
    );
    obj.define_property(
        "nodeName".to_string(),
        Property::read_only(JSValue::from_string("#comment".to_string())),
    );
    obj.define_property(
        "textContent".to_string(),
        accessor_property(get_comment_data, set_comment_data),
    );
    obj.define_property(
        "nodeValue".to_string(),
        accessor_property(get_comment_data, set_comment_data),
    );
    obj.define_property(
        "data".to_string(),
        accessor_property(get_comment_data, set_comment_data),
    );
    obj.define_property(
        "parentNode".to_string(),
        read_only_accessor_property(get_parent_node),
    );
    obj.define_property(
        "parentElement".to_string(),
        read_only_accessor_property(get_parent_element),
    );
    obj.define_property(
        "isConnected".to_string(),
        read_only_accessor_property(get_is_connected),
    );
    obj.define_property(
        "ownerDocument".to_string(),
        read_only_accessor_property(get_owner_document),
    );
    obj.define_property(
        "childNodes".to_string(),
        read_only_accessor_property(get_child_nodes),
    );
    obj.define_property(
        "firstChild".to_string(),
        read_only_accessor_property(get_first_child),
    );
    obj.define_property(
        "lastChild".to_string(),
        read_only_accessor_property(get_last_child),
    );
    obj.define_property(
        "nextSibling".to_string(),
        read_only_accessor_property(get_next_sibling),
    );
    obj.define_property(
        "previousSibling".to_string(),
        read_only_accessor_property(get_previous_sibling),
    );
    obj.set(
        "remove".to_string(),
        JSValue::from_native_function(remove_node),
    );
    Rc::new(RefCell::new(obj))
}

pub(crate) fn make_processing_instruction_node(dom_id: u64) -> Rc<RefCell<JSObject>> {
    let mut obj = JSObject::new();
    define_node_id(&mut obj, dom_id);
    define_node_constants(&mut obj);
    obj.define_property(
        "nodeType".to_string(),
        Property::read_only(JSValue::from_number(7.0)),
    );
    obj.define_property(
        "nodeName".to_string(),
        Property::read_only(JSValue::from_string(String::new())),
    );
    obj.define_property(
        "textContent".to_string(),
        accessor_property(get_pi_data, set_pi_data),
    );
    obj.define_property(
        "nodeValue".to_string(),
        accessor_property(get_pi_data, set_pi_data),
    );
    obj.define_property(
        "data".to_string(),
        accessor_property(get_pi_data, set_pi_data),
    );
    obj.define_property(
        "parentNode".to_string(),
        read_only_accessor_property(get_parent_node),
    );
    obj.define_property(
        "parentElement".to_string(),
        read_only_accessor_property(get_parent_element),
    );
    obj.define_property(
        "isConnected".to_string(),
        read_only_accessor_property(get_is_connected),
    );
    obj.define_property(
        "ownerDocument".to_string(),
        read_only_accessor_property(get_owner_document),
    );
    obj.define_property(
        "childNodes".to_string(),
        read_only_accessor_property(get_child_nodes),
    );
    obj.define_property(
        "firstChild".to_string(),
        read_only_accessor_property(get_first_child),
    );
    obj.define_property(
        "lastChild".to_string(),
        read_only_accessor_property(get_last_child),
    );
    obj.define_property(
        "nextSibling".to_string(),
        read_only_accessor_property(get_next_sibling),
    );
    obj.define_property(
        "previousSibling".to_string(),
        read_only_accessor_property(get_previous_sibling),
    );
    obj.set(
        "remove".to_string(),
        JSValue::from_native_function(remove_node),
    );
    Rc::new(RefCell::new(obj))
}

pub(crate) fn make_document_fragment(dom_id: u64) -> Rc<RefCell<JSObject>> {
    let mut obj = JSObject::new();
    define_node_id(&mut obj, dom_id);
    define_node_constants(&mut obj);
    obj.define_property(
        "nodeType".to_string(),
        Property::read_only(JSValue::from_number(11.0)),
    );
    obj.define_property(
        "nodeName".to_string(),
        Property::read_only(JSValue::from_string("#document-fragment".to_string())),
    );
    obj.define_property(
        "textContent".to_string(),
        accessor_property(get_text_content, set_text_content),
    );
    obj.define_property(
        "parentNode".to_string(),
        read_only_accessor_property(get_parent_node),
    );
    obj.define_property(
        "parentElement".to_string(),
        read_only_accessor_property(get_parent_element),
    );
    obj.define_property(
        "isConnected".to_string(),
        read_only_accessor_property(get_is_connected),
    );
    obj.define_property(
        "ownerDocument".to_string(),
        read_only_accessor_property(get_owner_document),
    );
    obj.define_property(
        "childNodes".to_string(),
        read_only_accessor_property(get_child_nodes),
    );
    obj.define_property(
        "firstChild".to_string(),
        read_only_accessor_property(get_first_child),
    );
    obj.define_property(
        "lastChild".to_string(),
        read_only_accessor_property(get_last_child),
    );
    obj.define_property(
        "nextSibling".to_string(),
        read_only_accessor_property(get_next_sibling),
    );
    obj.define_property(
        "previousSibling".to_string(),
        read_only_accessor_property(get_previous_sibling),
    );
    obj.define_property(
        "children".to_string(),
        read_only_accessor_property(get_element_children),
    );
    obj.set(
        "appendChild".to_string(),
        JSValue::from_native_function(append_child),
    );
    obj.set(
        "insertBefore".to_string(),
        JSValue::from_native_function(insert_before),
    );
    obj.set(
        "removeChild".to_string(),
        JSValue::from_native_function(remove_child),
    );
    obj.set(
        "replaceChild".to_string(),
        JSValue::from_native_function(replace_child),
    );
    obj.set(
        "cloneNode".to_string(),
        JSValue::from_native_function(clone_node),
    );
    obj.set(
        "remove".to_string(),
        JSValue::from_native_function(remove_node),
    );
    obj.set(
        "querySelector".to_string(),
        JSValue::from_native_function(element_query_selector),
    );
    obj.set(
        "querySelectorAll".to_string(),
        JSValue::from_native_function(element_query_selector_all),
    );
    Rc::new(RefCell::new(obj))
}

pub(crate) fn make_doctype_node(dom_id: u64, name: Option<String>) -> Rc<RefCell<JSObject>> {
    let mut obj = JSObject::new();
    define_node_id(&mut obj, dom_id);
    define_node_constants(&mut obj);
    obj.define_property(
        "nodeType".to_string(),
        Property::read_only(JSValue::from_number(10.0)),
    );
    obj.define_property(
        "nodeName".to_string(),
        Property::read_only(JSValue::from_string(name.unwrap_or_default())),
    );
    obj.define_property(
        "parentNode".to_string(),
        read_only_accessor_property(get_parent_node),
    );
    obj.define_property(
        "parentElement".to_string(),
        read_only_accessor_property(get_parent_element),
    );
    obj.define_property(
        "isConnected".to_string(),
        read_only_accessor_property(get_is_connected),
    );
    obj.define_property(
        "ownerDocument".to_string(),
        read_only_accessor_property(get_owner_document),
    );
    obj.define_property(
        "childNodes".to_string(),
        read_only_accessor_property(get_child_nodes),
    );
    obj.define_property(
        "firstChild".to_string(),
        read_only_accessor_property(get_first_child),
    );
    obj.define_property(
        "lastChild".to_string(),
        read_only_accessor_property(get_last_child),
    );
    obj.define_property(
        "nextSibling".to_string(),
        read_only_accessor_property(get_next_sibling),
    );
    obj.define_property(
        "previousSibling".to_string(),
        read_only_accessor_property(get_previous_sibling),
    );
    Rc::new(RefCell::new(obj))
}

/// Defines the legacy `Node`-level numeric constants on a node object so they
/// are reachable from any node instance (e.g. `element.ELEMENT_NODE`).
pub(crate) fn define_node_constants(obj: &mut JSObject) {
    for (name, value) in [
        ("ELEMENT_NODE", 1.0),
        ("ATTRIBUTE_NODE", 2.0),
        ("TEXT_NODE", 3.0),
        ("CDATA_SECTION_NODE", 4.0),
        ("ENTITY_REFERENCE_NODE", 5.0),
        ("ENTITY_NODE", 6.0),
        ("PROCESSING_INSTRUCTION_NODE", 7.0),
        ("COMMENT_NODE", 8.0),
        ("DOCUMENT_NODE", 9.0),
        ("DOCUMENT_TYPE_NODE", 10.0),
        ("DOCUMENT_FRAGMENT_NODE", 11.0),
        ("NOTATION_NODE", 12.0),
        ("DOCUMENT_POSITION_DISCONNECTED", 1.0),
        ("DOCUMENT_POSITION_PRECEDING", 2.0),
        ("DOCUMENT_POSITION_FOLLOWING", 4.0),
        ("DOCUMENT_POSITION_CONTAINS", 8.0),
        ("DOCUMENT_POSITION_CONTAINED_BY", 16.0),
        ("DOCUMENT_POSITION_IMPLEMENTATION_SPECIFIC", 32.0),
    ] {
        obj.define_property(
            name.to_string(),
            Property::read_only(JSValue::from_number(value)),
        );
    }
}

pub(crate) fn define_node_id(obj: &mut JSObject, dom_id: u64) {
    obj.define_property(
        "__orinium_dom_id".to_string(),
        Property {
            value: JSValue::from_number(dom_id as f64),
            enumerable: false,
            writable: false,
            configurable: false,
            getter: None,
            setter: None,
        },
    );
}
