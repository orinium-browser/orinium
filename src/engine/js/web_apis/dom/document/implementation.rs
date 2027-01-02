//! DOMImplementation APIs.

use super::*;

pub(super) fn get_document_implementation(vm: &mut VM, _args: Vec<JSValue>) -> JSResult<JSValue> {
    let implementation = with_host(vm, |host| {
        host.document_implementation.as_ref().map(Rc::clone)
    })
    .flatten();
    Ok(implementation
        .map(JSValue::from_object)
        .unwrap_or(JSValue::undefined()))
}

pub(super) fn install_document_implementation(engine: &mut pixi_byte::JSEngine) {
    let mut implementation = JSObject::new();
    implementation.set(
        "createDocumentType".to_string(),
        JSValue::from_native_function(dom_implementation_create_document_type),
    );
    implementation.set(
        "createDocument".to_string(),
        JSValue::from_native_function(dom_implementation_create_document),
    );
    implementation.set(
        "hasFeature".to_string(),
        JSValue::from_native_function(dom_implementation_has_feature),
    );
    implementation.set(
        "createHTMLDocument".to_string(),
        JSValue::from_native_function(dom_implementation_create_html_document),
    );
    let implementation = Rc::new(RefCell::new(implementation));
    let _ = with_host_mut(engine.vm(), |host| {
        host.document_implementation = Some(Rc::clone(&implementation));
    });
}

pub(super) fn dom_implementation_has_feature(
    _vm: &mut VM,
    _args: Vec<JSValue>,
) -> JSResult<JSValue> {
    Ok(JSValue::from_bool(true))
}

pub(super) fn dom_implementation_create_document_type(
    vm: &mut VM,
    args: Vec<JSValue>,
) -> JSResult<JSValue> {
    let Some(qualified_name) = args.get(1).and_then(JSValue::as_string) else {
        return Err(throw_dom_exception(
            vm,
            "Must provide a qualified name",
            "SyntaxError",
        ));
    };
    let qualified_name = qualified_name.trim();
    if validate_qualified_name(qualified_name).is_err() {
        return Err(throw_dom_exception(
            vm,
            "The qualified name provided is not a valid name",
            "NamespaceError",
        ));
    }
    if qualified_name.contains(':') {
        // A qualified name for a DocumentType must not contain a prefix.
        return Err(throw_dom_exception(
            vm,
            "A DocumentType qualified name must not have a prefix",
            "NamespaceError",
        ));
    }
    let public_id = args
        .get(2)
        .map(JSValue::to_console_string)
        .unwrap_or_default();
    let system_id = args
        .get(3)
        .map(JSValue::to_console_string)
        .unwrap_or_default();
    let node = TreeNode::new(HtmlNodeType::Doctype {
        name: Some(qualified_name.to_string()),
        public_id: Some(public_id),
        system_id: Some(system_id),
    });
    Ok(expose_detached_node(vm, node).unwrap_or(JSValue::null()))
}

/// `document.implementation.createDocument(namespace, qualifiedName, doctype)`:
/// creates a new, empty document with its own tree, so nothing created through
/// it can reach the top-level document's nodes.
pub(super) fn dom_implementation_create_document(
    vm: &mut VM,
    args: Vec<JSValue>,
) -> JSResult<JSValue> {
    let namespace = args
        .get(1)
        .filter(|value| value.is_string())
        .map(|value| value.as_string().unwrap_or("").to_string())
        .unwrap_or_default();
    let qualified_name = args
        .get(2)
        .and_then(JSValue::as_string)
        .map(|name| name.trim().to_string())
        .unwrap_or_default();
    // The doctype is the third argument; `createDocumentType` leaves it without
    // an owner until a document adopts it.
    let doctype = dom_node(vm, args.get(3).unwrap_or(&JSValue::undefined()));

    let node = TreeNode::new(HtmlNodeType::Document);
    let doc = expose_detached_node(vm, Rc::clone(&node)).unwrap_or(JSValue::null());
    let doc_dom_id = node_dom_id(&doc);

    // A doctype passed in becomes the document's first child and, from that
    // moment on, reports this document as its owner.
    if let (Some(doctype), Some(doc_dom_id)) = (doctype, doc_dom_id) {
        doctype.borrow().set_owner_document(doc_dom_id);
        TreeNode::insert_child_at(&node, 0, doctype);
    }

    if !qualified_name.is_empty() {
        let (prefix, local_name) = validate_qualified_name(&qualified_name).map_err(|code| {
            throw_dom_exception(
                vm,
                "The qualified name provided is not a valid name",
                exception_name_for_code(code),
            )
        })?;
        validate_namespace(&prefix, &local_name, &namespace).map_err(|code| {
            throw_dom_exception(
                vm,
                "The qualified name and namespace provided are not valid",
                exception_name_for_code(code),
            )
        })?;
        let element = TreeNode::new(HtmlNodeType::Element {
            tag_name: qualified_name,
            attributes: Vec::new(),
        });
        if let Some(doc_dom_id) = doc_dom_id {
            element.borrow().set_owner_document(doc_dom_id);
        }
        let value = expose_detached_node(vm, Rc::clone(&element)).unwrap_or(JSValue::null());
        if let Some(dom_id) = node_dom_id(&value) {
            let _ = with_host_mut(vm, |host| {
                host.namespaces.insert(dom_id, namespace);
            });
        }
        TreeNode::append_child(&node, element);
    }
    mark_dom_dirty(vm);
    Ok(doc)
}

/// `document.implementation.createHTMLDocument(title)`:
/// creates a new, detached HTML document with `<head><title>…</title></head>`
/// and `<body>` children under `<html>`.
pub(super) fn dom_implementation_create_html_document(
    vm: &mut VM,
    args: Vec<JSValue>,
) -> JSResult<JSValue> {
    let title_text = args
        .get(1)
        .map(JSValue::to_console_string)
        .unwrap_or_default();

    let doc_node = TreeNode::new(HtmlNodeType::Document);
    let html_node = TreeNode::new(HtmlNodeType::Element {
        tag_name: "html".to_string(),
        attributes: Vec::new(),
    });
    let head_node = TreeNode::new(HtmlNodeType::Element {
        tag_name: "head".to_string(),
        attributes: Vec::new(),
    });
    let body_node = TreeNode::new(HtmlNodeType::Element {
        tag_name: "body".to_string(),
        attributes: Vec::new(),
    });
    let title_node = TreeNode::new(HtmlNodeType::Element {
        tag_name: "title".to_string(),
        attributes: Vec::new(),
    });
    let title_text_node = TreeNode::new(HtmlNodeType::Text(title_text.clone()));

    TreeNode::add_child(&doc_node, Rc::clone(&html_node));
    TreeNode::add_child(&html_node, Rc::clone(&head_node));
    TreeNode::add_child(&html_node, Rc::clone(&body_node));
    TreeNode::add_child(&head_node, Rc::clone(&title_node));
    TreeNode::add_child(&title_node, Rc::clone(&title_text_node));

    let html_value = expose_detached_node(vm, html_node).unwrap_or(JSValue::null());
    let head_value = expose_detached_node(vm, head_node).unwrap_or(JSValue::null());
    let body_value = expose_detached_node(vm, body_node).unwrap_or(JSValue::null());

    let mut document = JSObject::new();
    document.define_property(
        "nodeType".to_string(),
        Property::read_only(JSValue::from_number(9.0)),
    );
    document.define_property(
        "nodeName".to_string(),
        Property::read_only(JSValue::from_string("#document".to_string())),
    );
    define_node_constants(&mut document);
    document.define_property(
        "namespaceURI".to_string(),
        Property::read_only(JSValue::from_string(
            "http://www.w3.org/1999/xhtml".to_string(),
        )),
    );
    document.set("documentElement".to_string(), html_value);
    document.set("head".to_string(), head_value);
    document.set("body".to_string(), body_value);
    document.set("title".to_string(), JSValue::from_string(title_text));
    document.set(
        "createElement".to_string(),
        JSValue::from_native_function(create_element),
    );
    document.set(
        "createElementNS".to_string(),
        JSValue::from_native_function(create_element_ns),
    );
    document.set(
        "createTextNode".to_string(),
        JSValue::from_native_function(create_text_node),
    );
    document.set(
        "createComment".to_string(),
        JSValue::from_native_function(create_comment),
    );
    document.set(
        "createDocumentFragment".to_string(),
        JSValue::from_native_function(create_document_fragment),
    );
    document.set(
        "createEvent".to_string(),
        JSValue::from_native_function(super::super::events::make_create_event),
    );
    document.set(
        "createNodeIterator".to_string(),
        JSValue::from_native_function(create_node_iterator),
    );
    document.set(
        "createTreeWalker".to_string(),
        JSValue::from_native_function(create_tree_walker),
    );
    document.set(
        "querySelector".to_string(),
        JSValue::from_native_function(document_query_selector),
    );
    document.set(
        "querySelectorAll".to_string(),
        JSValue::from_native_function(document_query_selector_all),
    );
    document.set(
        "getElementById".to_string(),
        JSValue::from_native_function(get_element_by_id),
    );
    document.set(
        "getElementsByTagName".to_string(),
        JSValue::from_native_function(document_get_elements_by_tag_name),
    );
    document.set(
        "getElementsByClassName".to_string(),
        JSValue::from_native_function(document_get_elements_by_class_name),
    );
    document.set(
        "dispatchEvent".to_string(),
        JSValue::from_native_function(window_dispatch_event),
    );
    let detached_doc = Rc::new(RefCell::new(document));
    let _ = with_host_mut(vm, |host| {
        host.detached_documents.push(Rc::clone(&detached_doc));
    });
    Ok(JSValue::from_object(detached_doc))
}
