//! Document node and element factories.

use super::*;

/// `new Image(width, height)` — creates an `<img>` element just like
/// `document.createElement('img')`. Matching browsers, `Image.prototype`
/// inherits from `HTMLElement.prototype`, so `new Image() instanceof
/// HTMLElement` is true.
pub(super) fn image_constructor(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let node = TreeNode::new(HtmlNodeType::Element {
        tag_name: "img".to_string(),
        attributes: Vec::new(),
    });
    let value = expose_detached_node(vm, node).unwrap_or(JSValue::null());
    if let (Some(node_id), Some(width), Some(height)) = (
        node_dom_id(&value),
        args.first().and_then(|a| a.as_number()),
        args.get(1).and_then(|a| a.as_number()),
    ) {
        let _ = with_host_mut(vm, |host| {
            if let Some(node) = host.refs.get(&node_id).and_then(|n| n.upgrade()) {
                node.borrow_mut().value.set_attr("width", width.to_string());
                node.borrow_mut()
                    .value
                    .set_attr("height", height.to_string());
            }
        });
    }
    Ok(value)
}

/// `new Audio(src)` — creates an `<audio>` element just like
/// `document.createElement('audio')`.
pub(super) fn audio_constructor(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let node = TreeNode::new(HtmlNodeType::Element {
        tag_name: "audio".to_string(),
        attributes: Vec::new(),
    });
    let value = expose_detached_node(vm, node).unwrap_or(JSValue::null());
    if let (Some(node_id), Some(src)) = (
        node_dom_id(&value),
        args.first().and_then(JSValue::as_string),
    ) {
        let src = src.to_string();
        let _ = with_host_mut(vm, |host| {
            if let Some(node) = host.refs.get(&node_id).and_then(|n| n.upgrade()) {
                node.borrow_mut().value.set_attr("src", src);
            }
        });
    }
    Ok(value)
}

/// Records the creating document on a freshly created node.
///
/// `Node.ownerDocument` must be correct before the node is inserted anywhere,
/// so the creator is captured at creation time rather than derived by walking
/// the parent chain.
pub(super) fn adopt_owner_document(this: &JSValue, node: &NodeRef<HtmlNodeType>) {
    if let Some(dom_id) = node_dom_id(this) {
        node.borrow().set_owner_document(dom_id);
    }
}

pub(crate) fn create_element(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(tag_name) = args.get(1).and_then(JSValue::as_string) else {
        return Err(throw_dom_exception(
            vm,
            "Must provide a tag name",
            "SyntaxError",
        ));
    };
    let tag_name = tag_name.trim().to_ascii_lowercase();
    if !is_valid_element_name(&tag_name) {
        return Err(throw_dom_exception(
            vm,
            &format!("The tag name provided ('{tag_name}') is not a valid name"),
            "InvalidCharacterError",
        ));
    }
    let node = TreeNode::new(HtmlNodeType::Element {
        tag_name: tag_name.clone(),
        attributes: Vec::new(),
    });
    adopt_owner_document(args.first().unwrap_or(&JSValue::undefined()), &node);
    let val = expose_detached_node(vm, Rc::clone(&node)).unwrap_or(JSValue::null());
    if let Some(definition) =
        with_host(vm, |host| host.custom_elements.get(&tag_name).cloned()).flatten()
    {
        super::super::custom_elements::upgrade_custom_element(vm, &node, &definition);
    }
    Ok(val)
}

pub(super) fn create_element_ns(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let namespace = match args.get(1) {
        Some(value) if value.is_string() => value.as_string().unwrap_or("").to_string(),
        Some(value) if value.is_null() || value.is_undefined() => String::new(),
        Some(value) => value.to_console_string(),
        None => String::new(),
    };
    let Some(qualified_name) = args.get(2).and_then(JSValue::as_string) else {
        return Err(throw_dom_exception(
            vm,
            "Must provide a qualified name",
            "SyntaxError",
        ));
    };
    // The qualified name is preserved exactly (case and prefix) so it can be
    // reported through tagName/nodeName/localName/prefix per the DOM spec.
    let qualified_name = qualified_name.trim().to_string();
    let (prefix, local_name) = match validate_qualified_name(&qualified_name) {
        Ok(parts) => parts,
        Err(code) => {
            return Err(throw_dom_exception(
                vm,
                "The qualified name provided is not a valid name",
                exception_name_for_code(code),
            ));
        }
    };
    validate_namespace(&prefix, &local_name, &namespace).map_err(|code| {
        throw_dom_exception(
            vm,
            "The qualified name and namespace provided are not valid",
            exception_name_for_code(code),
        )
    })?;

    let node = TreeNode::new(HtmlNodeType::Element {
        tag_name: qualified_name,
        attributes: Vec::new(),
    });
    adopt_owner_document(args.first().unwrap_or(&JSValue::undefined()), &node);
    let value = expose_detached_node(vm, Rc::clone(&node)).unwrap_or(JSValue::null());
    if let Some(dom_id) = node_dom_id(&value) {
        let _ = with_host_mut(vm, |host| {
            host.namespaces.insert(dom_id, namespace.clone());
        });
    }
    // HTML-namespace autonomous custom elements are upgraded like
    // `createElement`; other namespaces are left unchanged.
    if namespace == HTML_NAMESPACE
        && let Some(definition) = with_host(vm, |host| {
            host.custom_elements
                .get(&local_name.to_ascii_lowercase())
                .cloned()
        })
        .flatten()
    {
        upgrade_custom_element(vm, &node, &definition);
    }
    Ok(value)
}

pub(super) fn create_node_iterator(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let root = args.get(1).cloned().unwrap_or(JSValue::undefined());
    let what_to_show = args
        .get(2)
        .map(JSValue::to_number)
        .unwrap_or(node_iterator::SHOW_ALL as f64) as u32;
    let filter = args.get(3).cloned();
    make_node_iterator(vm, root, what_to_show, filter)
}

pub(super) fn create_tree_walker(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let root = args.get(1).cloned().unwrap_or(JSValue::undefined());
    let what_to_show = args
        .get(2)
        .map(JSValue::to_number)
        .unwrap_or(node_iterator::SHOW_ALL as f64) as u32;
    let filter = args.get(3).cloned();
    make_tree_walker(vm, root, what_to_show, filter)
}

pub(crate) fn create_text_node(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let text = args
        .get(1)
        .map(JSValue::to_console_string)
        .unwrap_or_default();
    let node = TreeNode::new(HtmlNodeType::Text(text));
    adopt_owner_document(args.first().unwrap_or(&JSValue::undefined()), &node);
    Ok(expose_detached_node(vm, node).unwrap_or(JSValue::null()))
}

pub(super) fn create_document_fragment(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let node = TreeNode::new(HtmlNodeType::DocumentFragment);
    adopt_owner_document(args.first().unwrap_or(&JSValue::undefined()), &node);
    Ok(expose_detached_node(vm, node).unwrap_or(JSValue::null()))
}

pub(super) fn create_comment(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let data = args
        .get(1)
        .map(JSValue::to_console_string)
        .unwrap_or_default();
    let node = TreeNode::new(HtmlNodeType::Comment(data));
    adopt_owner_document(args.first().unwrap_or(&JSValue::undefined()), &node);
    Ok(expose_detached_node(vm, node).unwrap_or(JSValue::null()))
}

pub(super) fn create_processing_instruction(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let target = args
        .get(1)
        .map(JSValue::to_console_string)
        .unwrap_or_default();
    let data = args
        .get(2)
        .map(JSValue::to_console_string)
        .unwrap_or_default();
    if target.is_empty() {
        return Err(throw_dom_exception(
            vm,
            "Processing instruction target must not be empty",
            "SyntaxError",
        ));
    }
    let node = TreeNode::new(HtmlNodeType::ProcessingInstruction { target, data });
    Ok(expose_detached_node(vm, node).unwrap_or(JSValue::null()))
}

/// Returns the tree a `Document` interface object stands for.
///
/// Document accessors are invoked with the document as `this`, so a document
/// created by `DOMImplementation.createDocument` must read its own tree rather
/// than the top-level one. Falls back to the top-level tree when `this` does
/// not resolve to a document node.
pub(super) fn document_tree(vm: &VM, this: &JSValue) -> Rc<DomTree> {
    match dom_node(vm, this) {
        Some(root) => Rc::new(DomTree::from_root(root)),
        None => Rc::clone(&with_host(vm, |host| Rc::clone(&host.dom)).unwrap()),
    }
}
