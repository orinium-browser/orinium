//! Iframe document interface and operations.

use super::*;

/// A lightweight per-iframe document. Holds the iframe's own DOM tree and the
/// JS `document` object exposed as `iframe.contentDocument`.
pub(crate) struct IframeDocument {
    pub(crate) tree: Rc<DomTree>,
    pub(crate) document: Rc<RefCell<JSObject>>,
    /// Effective URL after redirects; used to enforce iframe same-origin access.
    pub(crate) document_url: String,
    /// The frame's own origin, derived from its document URL.
    pub(crate) origin: Origin,
    /// Effective capabilities of the frame: the base capabilities of its origin
    /// intersected with the parent frame's permissions.
    pub(crate) permissions: Permissions,
    /// The exposed `<html>` element node of this iframe document.
    pub(super) document_element: NodeRef<HtmlNodeType>,
}

/// Builds an `iframe.contentDocument`-compatible object: an empty document
/// with its own DOM tree whose `documentElement` is `<html>`.
pub(crate) fn make_iframe_document(
    host_dom_id: u64,
    document_url: String,
    origin: Origin,
    permissions: Permissions,
) -> Rc<RefCell<IframeDocument>> {
    let document = TreeNode::new(HtmlNodeType::Document);
    let html = TreeNode::new(HtmlNodeType::Element {
        tag_name: "html".to_string(),
        attributes: Vec::new(),
    });
    let head = TreeNode::new(HtmlNodeType::Element {
        tag_name: "head".to_string(),
        attributes: Vec::new(),
    });
    let body = TreeNode::new(HtmlNodeType::Element {
        tag_name: "body".to_string(),
        attributes: Vec::new(),
    });
    TreeNode::add_child(&document, Rc::clone(&html));
    TreeNode::add_child(&html, Rc::clone(&head));
    TreeNode::add_child(&html, Rc::clone(&body));
    let tree = Rc::new(DomTree::from_root(document));

    let document_obj = build_iframe_document_object(host_dom_id, &tree);

    Rc::new(RefCell::new(IframeDocument {
        tree,
        document: document_obj,
        document_url,
        origin,
        permissions,
        document_element: html,
    }))
}

/// Parses fetched HTML and installs it as the content document of the iframe
/// with the given DOM id. Returns `true` if a document was installed.
pub(crate) fn install_parsed_iframe_document(
    host: &mut JsHost,
    iframe_dom_id: u64,
    html: &str,
    document_url: &str,
) -> bool {
    let tree = Rc::new(HtmlParser::new(html).parse());
    let document_element = tree
        .query_selector("html")
        .unwrap_or_else(|| Rc::clone(&tree.root));
    let document_obj = build_iframe_document_object(iframe_dom_id, &tree);
    let origin = Origin::from_url_string(document_url);
    let permissions = host.permissions.for_child_frame(document_url);
    let iframe_doc = Rc::new(RefCell::new(IframeDocument {
        tree,
        document: document_obj,
        document_url: document_url.to_string(),
        origin,
        permissions,
        document_element,
    }));
    host.iframe_documents.insert(iframe_dom_id, iframe_doc);
    true
}

pub(super) fn build_iframe_document_object(
    host_dom_id: u64,
    _tree: &Rc<DomTree>,
) -> Rc<RefCell<JSObject>> {
    let mut document = JSObject::new();
    document.define_property(
        "__orinium_iframe_id".to_string(),
        Property {
            value: JSValue::from_number(host_dom_id as f64),
            enumerable: false,
            writable: false,
            configurable: false,
            getter: None,
            setter: None,
        },
    );
    document.define_property(
        "nodeType".to_string(),
        Property::read_only(JSValue::from_number(9.0)),
    );
    define_node_constants(&mut document);
    document.define_property(
        "documentElement".to_string(),
        read_only_accessor_property(iframe_document_element),
    );
    document.define_property(
        "body".to_string(),
        read_only_accessor_property(iframe_document_body),
    );
    document.define_property(
        "head".to_string(),
        read_only_accessor_property(iframe_document_head),
    );
    // Acid3's selector tests reach for `iframe.contentDocument.defaultView`
    // to call `getComputedStyle`; a secondary document belongs to the same
    // window as the top-level one, so the global object is the right answer.
    document.define_property(
        "defaultView".to_string(),
        read_only_accessor_property(get_document_default_view),
    );
    document.set(
        "getElementById".to_string(),
        JSValue::from_native_function(iframe_get_element_by_id),
    );
    document.set(
        "querySelector".to_string(),
        JSValue::from_native_function(iframe_query_selector),
    );
    document.set(
        "querySelectorAll".to_string(),
        JSValue::from_native_function(iframe_query_selector_all),
    );
    document.set(
        "getElementsByTagName".to_string(),
        JSValue::from_native_function(iframe_get_elements_by_tag_name),
    );
    document.set(
        "getElementsByClassName".to_string(),
        JSValue::from_native_function(iframe_get_elements_by_class_name),
    );
    document.set(
        "createElement".to_string(),
        JSValue::from_native_function(create_element),
    );
    document.set(
        "createElementNS".to_string(),
        JSValue::from_native_function(create_element_ns),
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
        "appendChild".to_string(),
        JSValue::from_native_function(iframe_append_child),
    );
    document.set(
        "removeChild".to_string(),
        JSValue::from_native_function(iframe_remove_child),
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
        "createRange".to_string(),
        JSValue::from_native_function(create_range),
    );
    document.set(
        "dispatchEvent".to_string(),
        JSValue::from_native_function(window_dispatch_event),
    );
    document.set(
        "write".to_string(),
        JSValue::from_native_function(iframe_document_write),
    );
    document.set(
        "open".to_string(),
        JSValue::from_native_function(iframe_document_open),
    );
    document.set(
        "close".to_string(),
        JSValue::from_native_function(iframe_document_close),
    );
    Rc::new(RefCell::new(document))
}

pub(super) fn iframe_get_iframe_doc(
    vm: &VM,
    this: &JSValue,
) -> Option<Rc<RefCell<IframeDocument>>> {
    let iframe_id = this.as_object().and_then(|o| {
        o.borrow()
            .get("__orinium_iframe_id")
            .as_number()
            .map(|n| n as u64)
    })?;
    with_host(vm, |host| {
        host.iframe_documents.get(&iframe_id).map(Rc::clone)
    })
    .flatten()
}

pub(super) fn iframe_document_element(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let this = args.first().cloned().unwrap_or(JSValue::undefined());
    let Some(doc) = iframe_get_iframe_doc(vm, &this) else {
        return Ok(JSValue::null());
    };
    Ok(expose_node(vm, Rc::clone(&doc.borrow().document_element)).unwrap_or(JSValue::null()))
}

pub(super) fn iframe_document_body(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let this = args.first().cloned().unwrap_or(JSValue::undefined());
    let Some(doc) = iframe_get_iframe_doc(vm, &this) else {
        return Ok(JSValue::null());
    };
    Ok(doc
        .borrow()
        .tree
        .query_selector("body")
        .map(|node| expose_node(vm, node).unwrap_or(JSValue::null()))
        .unwrap_or(JSValue::null()))
}

pub(super) fn iframe_document_head(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let this = args.first().cloned().unwrap_or(JSValue::undefined());
    let Some(doc) = iframe_get_iframe_doc(vm, &this) else {
        return Ok(JSValue::null());
    };
    Ok(doc
        .borrow()
        .tree
        .query_selector("head")
        .map(|node| expose_node(vm, node).unwrap_or(JSValue::null()))
        .unwrap_or(JSValue::null()))
}

pub(super) fn iframe_receiver_tree(vm: &VM, args: &[JSValue]) -> Option<Rc<DomTree>> {
    let this = args.first().cloned().unwrap_or(JSValue::undefined());
    iframe_get_iframe_doc(vm, &this).map(|doc| Rc::clone(&doc.borrow().tree))
}

pub(super) fn iframe_get_element_by_id(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(id) = args.get(1).and_then(JSValue::as_string) else {
        return Ok(JSValue::null());
    };
    let Some(tree) = iframe_receiver_tree(vm, &args) else {
        return Ok(JSValue::null());
    };
    let Some(node) = tree.get_element_by_id(id) else {
        return Ok(JSValue::null());
    };
    Ok(expose_node(vm, node).unwrap_or(JSValue::null()))
}

pub(super) fn iframe_query_selector(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(selector) = args.get(1).and_then(JSValue::as_string) else {
        return Ok(JSValue::null());
    };
    let Some(tree) = iframe_receiver_tree(vm, &args) else {
        return Ok(JSValue::null());
    };
    let Some(node) = tree.query_selector(selector) else {
        return Ok(JSValue::null());
    };
    Ok(expose_node(vm, node).unwrap_or(JSValue::null()))
}

pub(super) fn iframe_query_selector_all(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(selector) = args.get(1).and_then(JSValue::as_string) else {
        return Ok(vm.array_from_values(Vec::new()));
    };
    let Some(tree) = iframe_receiver_tree(vm, &args) else {
        return Ok(vm.array_from_values(Vec::new()));
    };
    let nodes = tree.query_selector_all(selector);
    Ok(expose_node_list(vm, nodes))
}

pub(super) fn iframe_get_elements_by_tag_name(
    vm: &mut VM,
    args: Vec<JSValue>,
) -> JSResult<JSValue> {
    let tag_name = args.get(1).unwrap_or(&JSValue::undefined()).to_string();
    let Some(tree) = iframe_receiver_tree(vm, &args) else {
        return Ok(vm.array_from_values(Vec::new()));
    };
    let nodes = if tag_name == "*" {
        tree.find_all(|node| node.tag_name().is_some())
    } else {
        tree.get_elements_by_tag_name(&tag_name.to_ascii_lowercase())
    };
    Ok(expose_node_list(vm, nodes))
}

pub(super) fn iframe_get_elements_by_class_name(
    vm: &mut VM,
    args: Vec<JSValue>,
) -> JSResult<JSValue> {
    let selector = class_selector(args.get(1).unwrap_or(&JSValue::undefined()));
    let Some(tree) = iframe_receiver_tree(vm, &args) else {
        return Ok(vm.array_from_values(Vec::new()));
    };
    let nodes = if selector.is_empty() {
        Vec::new()
    } else {
        tree.query_selector_all(&selector)
    };
    Ok(expose_node_list(vm, nodes))
}

/// `document.open()` on a secondary document: drops the current content so the
/// following [`iframe_document_write`] calls build a document from scratch.
pub(super) fn iframe_document_open(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(root) = iframe_document_root(vm, &args) else {
        return Ok(JSValue::undefined());
    };
    root.borrow_mut().clear_children();
    mark_dom_dirty(vm);
    Ok(JSValue::undefined())
}

/// `document.write()` on a secondary document.
///
/// An opened document is under construction, so the written markup is parsed
/// as a whole document and its doctype / `<html>` land on the document node.
/// Otherwise the write is a fragment and goes into the existing `<body>`.
pub(super) fn iframe_document_write(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(tree) = iframe_receiver_tree(vm, &args) else {
        return Ok(JSValue::undefined());
    };
    let text = args
        .get(1)
        .map(JSValue::to_console_string)
        .unwrap_or_default();
    if text.is_empty() {
        return Ok(JSValue::undefined());
    }
    let root = Rc::clone(&tree.root);
    let constructing = root.borrow().children().is_empty();
    let (target, children) = if constructing {
        let parsed = HtmlParser::new(&text).parse();
        let children: Vec<NodeRef<HtmlNodeType>> = parsed.root.borrow().children().to_vec();
        (root, children)
    } else {
        let Some(body) = tree.query_selector("body") else {
            return Ok(JSValue::undefined());
        };
        let parsed = HtmlParser::new(&text).parse_fragment();
        let children: Vec<NodeRef<HtmlNodeType>> = parsed.root.borrow().children().to_vec();
        (body, children)
    };
    for child in children {
        TreeNode::append_child(&target, Rc::clone(&child));
    }
    mark_dom_dirty(vm);
    Ok(JSValue::undefined())
}

pub(super) fn iframe_document_close(_vm: &mut VM, _args: Vec<JSValue>) -> JSResult<JSValue> {
    Ok(JSValue::undefined())
}

pub(super) fn iframe_document_root(vm: &mut VM, args: &[JSValue]) -> Option<NodeRef<HtmlNodeType>> {
    let this = args.first().cloned().unwrap_or(JSValue::undefined());
    let doc = iframe_get_iframe_doc(vm, &this)?;
    let root = Rc::clone(&doc.borrow().tree.root);
    Some(root)
}

pub(super) fn iframe_append_child(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(parent) = iframe_document_root(vm, &args) else {
        return Ok(JSValue::null());
    };
    let Some(child_value) = args.get(1).cloned() else {
        return Ok(JSValue::null());
    };
    let Some(child) = dom_node(vm, &child_value) else {
        return Ok(JSValue::null());
    };
    TreeNode::append_child(&parent, Rc::clone(&child));
    let _ = with_host_mut(vm, |host| {
        if let Some(dom_id) = node_dom_id(&child_value) {
            host.detached_nodes.remove(&dom_id);
        }
    });
    notify_subtree_connected(vm, &child);
    mark_dom_dirty(vm);
    Ok(child_value)
}

pub(super) fn iframe_remove_child(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(parent) = iframe_document_root(vm, &args) else {
        return Ok(JSValue::null());
    };
    let Some(child_value) = args.get(1).cloned() else {
        return Ok(JSValue::null());
    };
    let Some(child) = dom_node(vm, &child_value) else {
        return Ok(JSValue::null());
    };
    TreeNode::remove_child(&parent, &child);
    mark_dom_dirty(vm);
    Ok(child_value)
}
