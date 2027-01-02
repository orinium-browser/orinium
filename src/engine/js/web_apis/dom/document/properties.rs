//! Document property getters and setters.

use super::*;

pub(super) fn get_document_element(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let tree = document_tree(vm, args.first().unwrap_or(&JSValue::undefined()));
    let node = tree
        .root
        .borrow()
        .children()
        .iter()
        .find(|child| matches!(child.borrow().value, HtmlNodeType::Element { .. }))
        .cloned();
    Ok(node
        .and_then(|node| expose_node(vm, node))
        .unwrap_or(JSValue::null()))
}

pub(super) fn get_document_child_nodes(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let tree = document_tree(vm, args.first().unwrap_or(&JSValue::undefined()));
    let children = tree.root.borrow().children().to_vec();
    Ok(expose_node_list(vm, children))
}

pub(super) fn get_document_first_child(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let tree = document_tree(vm, args.first().unwrap_or(&JSValue::undefined()));
    Ok(tree
        .root
        .borrow()
        .children()
        .first()
        .cloned()
        .and_then(|node| expose_node(vm, node))
        .unwrap_or(JSValue::null()))
}

pub(super) fn get_document_last_child(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let tree = document_tree(vm, args.first().unwrap_or(&JSValue::undefined()));
    Ok(tree
        .root
        .borrow()
        .children()
        .last()
        .cloned()
        .and_then(|node| expose_node(vm, node))
        .unwrap_or(JSValue::null()))
}

pub(super) fn get_document_body(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let tree = document_tree(vm, args.first().unwrap_or(&JSValue::undefined()));
    let node = tree.query_selector("body");
    Ok(node
        .and_then(|node| expose_node(vm, node))
        .unwrap_or(JSValue::null()))
}

pub(super) fn get_document_head(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let tree = document_tree(vm, args.first().unwrap_or(&JSValue::undefined()));
    let node = tree.query_selector("head");
    Ok(node
        .and_then(|node| expose_node(vm, node))
        .unwrap_or(JSValue::null()))
}

/// `document.title`: the text of the `<title>` element in `<head>`, or the
/// empty string when the document has none. Reads through the tree so that
/// mutating `title.textContent` is reflected immediately.
pub(super) fn get_document_title(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let tree = document_tree(vm, args.first().unwrap_or(&JSValue::undefined()));
    let title = tree.query_selector("title");
    Ok(JSValue::from_string(
        title.map(|node| text_content_of(&node)).unwrap_or_default(),
    ))
}

pub(super) fn set_document_title(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let this = args.first().cloned().unwrap_or(JSValue::undefined());
    let tree = document_tree(vm, &this);
    let value = args
        .get(1)
        .map(JSValue::to_console_string)
        .unwrap_or_default();
    let head = tree.query_selector("head");
    // Without a `<head>` there is nowhere to put the title.
    let Some(head) = head else {
        return Ok(JSValue::undefined());
    };
    let title = match DomTree::query_selector_within(&head, "title") {
        Some(title) => title,
        None => {
            let title = TreeNode::new(HtmlNodeType::Element {
                tag_name: "title".to_string(),
                attributes: Vec::new(),
            });
            TreeNode::append_child(&head, Rc::clone(&title));
            title
        }
    };
    let text = TreeNode::new(HtmlNodeType::Text(value));
    title.borrow_mut().clear_children();
    TreeNode::append_child(&title, text);
    mark_dom_dirty(vm);
    Ok(JSValue::undefined())
}

/// Concatenates the text of a node and its descendants.
pub(super) fn text_content_of(node: &NodeRef<HtmlNodeType>) -> String {
    let mut out = String::new();
    fn visit(node: &NodeRef<HtmlNodeType>, out: &mut String) {
        match &node.borrow().value {
            HtmlNodeType::Text(text) => out.push_str(text),
            HtmlNodeType::Comment(_) | HtmlNodeType::Doctype { .. } => {}
            HtmlNodeType::Element { .. }
            | HtmlNodeType::Document
            | HtmlNodeType::DocumentFragment => {
                for child in node.borrow().children() {
                    visit(child, out);
                }
            }
            _ => {}
        }
    }
    visit(node, &mut out);
    out
}

pub(super) fn get_active_element(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let active = with_host(vm, |host| {
        host.active_element
            .and_then(|dom_id| host.objects.get(&dom_id).cloned())
    })
    .flatten();
    if let Some(active) = active {
        return Ok(JSValue::from_object(active));
    }
    get_document_body(vm, args)
}

pub(super) fn get_document_default_view(vm: &mut VM, _args: Vec<JSValue>) -> JSResult<JSValue> {
    Ok(JSValue::from_object(Rc::clone(&vm.global_object)))
}

pub(super) fn get_document_ready_state(vm: &mut VM, _args: Vec<JSValue>) -> JSResult<JSValue> {
    let complete = with_host(vm, |host| host.dom_content_loaded_fired).unwrap_or(false);
    Ok(JSValue::from_string(
        if complete { "complete" } else { "loading" }.to_string(),
    ))
}

pub(super) fn get_document_origin(vm: &mut VM, _args: Vec<JSValue>) -> JSResult<JSValue> {
    let origin =
        with_host(vm, |host| host.document_url.origin()).unwrap_or_else(|| "null".to_string());
    Ok(JSValue::from_string(origin))
}

pub(super) fn get_document_domain(vm: &mut VM, _args: Vec<JSValue>) -> JSResult<JSValue> {
    // Use the assigned origin, including for opaque documents. A base URL
    // affects URL resolution only. Domain relaxation is not supported.
    let origin = with_host(vm, |host| url::Url::parse(&host.document_url.origin()).ok()).flatten();
    let domain = origin
        .as_ref()
        .and_then(url::Url::host_str)
        .unwrap_or_default();
    Ok(JSValue::from_string(domain.to_owned()))
}

pub(super) fn get_document_url(vm: &mut VM, _args: Vec<JSValue>) -> JSResult<JSValue> {
    let url = with_host(vm, |host| host.document_url.as_str().to_string())
        .unwrap_or_else(|| "about:blank".to_string());
    Ok(JSValue::from_string(url))
}

/// `<base href>` if present, otherwise the document URL.
pub(super) fn get_document_base_uri(vm: &mut VM, _args: Vec<JSValue>) -> JSResult<JSValue> {
    let base = with_host(vm, |host| {
        let document_url = host.document_url.as_str().to_string();
        let href = host
            .dom
            .query_selector_all("base")
            .into_iter()
            .find_map(|node| node.borrow().value.get_attr("href").map(str::to_string));
        match href {
            Some(href) => url::Url::parse(&document_url)
                .and_then(|base| base.join(&href))
                .map(|url| url.to_string())
                .unwrap_or(document_url),
            None => document_url,
        }
    })
    .unwrap_or_else(|| "about:blank".to_string());
    Ok(JSValue::from_string(base))
}

/// `document.location` is the same Location object as `window.location`.
pub(super) fn get_document_location(vm: &mut VM, _args: Vec<JSValue>) -> JSResult<JSValue> {
    Ok(vm.global_object.borrow().get("location"))
}

pub(super) fn get_document_referrer(_vm: &mut VM, _args: Vec<JSValue>) -> JSResult<JSValue> {
    Ok(JSValue::from_string(String::new()))
}
