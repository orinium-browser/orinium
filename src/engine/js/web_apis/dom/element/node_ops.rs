//! DOM node tree operations, traversal, cloning, and serialization.

use super::*;

pub(crate) fn append_child(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(parent) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::null());
    };
    let is_document = matches!(parent.borrow().value, HtmlNodeType::Document);
    if !is_document
        && !matches!(
            parent.borrow().value,
            HtmlNodeType::Element { .. }
                | HtmlNodeType::DocumentFragment
                | HtmlNodeType::ShadowRoot { .. }
        )
    {
        return Ok(JSValue::null());
    }
    let Some(child_value) = args.get(1).cloned() else {
        return Ok(JSValue::null());
    };
    let Some(child) = dom_node(vm, &child_value) else {
        return Ok(JSValue::null());
    };

    // A fragment or shadow root appended into itself is a no-op. Browsers
    // never reach this through DOM APIs (they raise HIERARCHY_REQUEST_ERR),
    // but ShadyDOM's `shadyUpgradeFragment` upgrade hands the upgrade fragment
    // back as `element.shadowRoot` and then performs
    // `element.shadowRoot.appendChild(fragment)`, i.e. `fragment.append(fragment)`.
    // Treating that as "nothing to do" keeps the lifecycle callback alive while
    // elements and documents still reject self-appends below.
    if Rc::ptr_eq(&child, &parent)
        && matches!(
            child.borrow().value,
            HtmlNodeType::DocumentFragment | HtmlNodeType::ShadowRoot { .. }
        )
    {
        return Ok(child_value);
    }

    if TreeNode::is_inclusive_ancestor(&child, &parent) {
        return Err(throw_dom_exception(
            vm,
            "The new child element is an ancestor of the parent element",
            "HierarchyRequestError",
        ));
    }

    // Per DOM spec, a document may hold an element or a doctype, but never a
    // fragment's contents spliced in directly.
    if is_document && matches!(child.borrow().value, HtmlNodeType::DocumentFragment) {
        return Err(throw_dom_exception(
            vm,
            "Cannot append a DocumentFragment to a Document",
            "HierarchyRequestError",
        ));
    }

    // Per DOM spec, appending a DocumentFragment moves its children.
    if matches!(child.borrow().value, HtmlNodeType::DocumentFragment) {
        let fragment_children: Vec<_> = child.borrow().children().to_vec();
        for fragment_child in fragment_children {
            let _ = TreeNode::append_child(&parent, Rc::clone(&fragment_child));
            notify_subtree_connected(vm, &fragment_child);
            mark_dom_dirty(vm);
        }
        return Ok(child_value);
    }

    // A node that already has a parent is moved, not inserted: the old position
    // is a removal, so the subtree is told it disconnected before reconnecting.
    if child.borrow().parent().is_some() {
        notify_subtree_disconnected(vm, &child);
    }
    if !TreeNode::append_child(&parent, Rc::clone(&child)) {
        return Ok(JSValue::null());
    }

    // If a node with a `slot` attribute is appended into a shadow tree,
    // dispatch `slotchange` on the affected `<slot>` element(s).
    let parent_is_shadow_or_slot = matches!(parent.borrow().value, HtmlNodeType::ShadowRoot { .. })
        || matches!(
            &parent.borrow().value,
            HtmlNodeType::Element { tag_name, .. }
                if tag_name.eq_ignore_ascii_case("slot")
        );
    if parent_is_shadow_or_slot {
        let child_slot_attr = {
            let b = child.borrow();
            match &b.value {
                HtmlNodeType::Element { attributes, .. } => attributes
                    .iter()
                    .find(|a| a.name == "slot")
                    .map(|a| a.value.clone()),
                _ => None,
            }
        };
        if let Some(slot_name) = child_slot_attr {
            // Walk up to find the enclosing shadow root.
            let mut current = Some(Rc::clone(&parent));
            let mut shadow_root: Option<
                crate::engine::tree::NodeRef<crate::engine::html::HtmlNodeType>,
            > = None;
            while let Some(n) = current.clone() {
                if matches!(n.borrow().value, HtmlNodeType::ShadowRoot { .. }) {
                    shadow_root = Some(n);
                    break;
                }
                current = n.borrow().parent();
            }
            if let Some(sr) = shadow_root {
                let target_slot = find_assigned_slot_internal(&sr, Some(slot_name));
                if let Some(target_slot) = target_slot {
                    let _ = dispatch_slotchange(vm, &target_slot);
                }
            }
        }
    }

    // Inserting into a document adopts the node, so `ownerDocument` follows the
    // node instead of the document that happened to create it.
    if is_document
        && let (Some(document_dom_id), Some(child_dom_id)) = (
            node_dom_id(args.first().unwrap_or(&UNDEFINED)),
            node_dom_id(&child_value),
        )
        && let Some(adopted) = with_host(vm, |host| host.refs.get(&child_dom_id).cloned()).flatten()
        && let Some(node) = adopted.upgrade()
    {
        node.borrow().set_owner_document(document_dom_id);
    }

    if let Some(dom_id) = node_dom_id(&child_value) {
        let _ = with_host_mut(vm, |host| {
            host.detached_nodes.remove(&dom_id);
        });
    }
    // `connectedCallback` fires only when the inserted subtree is actually
    // connected to a document (e.g. appending to a detached parent must not
    // fire it), for every custom element in it, not just the inserted node.
    notify_subtree_connected(vm, &child);
    queue_dynamic_script(vm, &child_value);
    queue_dynamic_stylesheet(vm, &child_value);
    queue_dynamic_image(vm, &child_value);
    mark_dom_dirty(vm);
    Ok(child_value)
}

pub(super) fn element_append(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let receiver = args.first().cloned().unwrap_or(JSValue::undefined());
    insert_nodes(vm, &receiver, None, args.into_iter().skip(1))
}

/// Converts a `Node` or a string to a node. Strings become text nodes.
pub(super) fn to_node(vm: &mut VM, value: JSValue) -> JSResult<JSValue> {
    if dom_node(vm, &value).is_some() {
        Ok(value)
    } else {
        create_text_node(vm, vec![JSValue::undefined(), value])
    }
}

/// The single insertion routine behind `append`, `prepend`, `before`, `after`
/// and `replaceWith`.
///
/// `before` is the node to insert in front of, or `None` to append. Strings in
/// `nodes` are converted with [`to_node`].
pub(crate) fn insert_nodes(
    vm: &mut VM,
    parent: &JSValue,
    before: Option<&JSValue>,
    nodes: impl IntoIterator<Item = JSValue>,
) -> JSResult<JSValue> {
    if dom_node(vm, parent).is_none() {
        return Ok(JSValue::undefined());
    }
    for value in nodes {
        // A DocumentFragment is not inserted itself: its children move in
        // order and the fragment is left empty. Svelte 5 inserts whole
        // fragments with `before()`/`append()`, so missing this left the
        // rendered content inside a detached fragment.
        if let Some(fragment) = dom_node(vm, &value)
            .filter(|node| matches!(node.borrow().value, HtmlNodeType::DocumentFragment))
        {
            let children: Vec<_> = fragment.borrow().children().to_vec();
            for child in children {
                let Some(child_value) = expose_node(vm, Rc::clone(&child)) else {
                    continue;
                };
                let mut args = vec![parent.clone(), child_value];
                if let Some(before) = before {
                    args.push(before.clone());
                } else {
                    args.push(JSValue::null());
                }
                insert_before(vm, args)?;
            }
            continue;
        }
        let child = to_node(vm, value)?;
        let mut args = vec![parent.clone(), child];
        if let Some(before) = before {
            args.push(before.clone());
        } else {
            args.push(JSValue::null());
        }
        insert_before(vm, args)?;
    }
    Ok(JSValue::undefined())
}

/// `node.before(...nodes)` — inserts nodes before this node.
pub(super) fn node_before(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let this = args.first().cloned().unwrap_or(JSValue::undefined());
    let Some(node) = dom_node(vm, &this) else {
        return Ok(JSValue::undefined());
    };
    let Some(parent) = node.borrow().parent() else {
        return Ok(JSValue::undefined());
    };
    let Some(parent_value) = expose_node(vm, parent) else {
        return Ok(JSValue::undefined());
    };
    insert_nodes(vm, &parent_value, Some(&this), args.into_iter().skip(1))
}

/// `node.after(...nodes)` — inserts nodes after this node.
pub(super) fn node_after(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let this = args.first().cloned().unwrap_or(JSValue::undefined());
    let Some(node) = dom_node(vm, &this) else {
        return Ok(JSValue::undefined());
    };
    let Some(parent) = node.borrow().parent() else {
        return Ok(JSValue::undefined());
    };
    // The reference is the next sibling; multiple nodes insert before it in
    // argument order, which places them all after `this`.
    let reference = {
        let children = parent.borrow().children().to_vec();
        children
            .iter()
            .position(|child| Rc::ptr_eq(child, &node))
            .and_then(|index| children.get(index + 1).cloned())
    };
    let Some(parent_value) = expose_node(vm, parent) else {
        return Ok(JSValue::undefined());
    };
    match reference {
        Some(reference) => {
            let Some(reference_value) = expose_node(vm, reference) else {
                return Ok(JSValue::undefined());
            };
            insert_nodes(
                vm,
                &parent_value,
                Some(&reference_value),
                args.into_iter().skip(1),
            )
        }
        None => insert_nodes(vm, &parent_value, None, args.into_iter().skip(1)),
    }
}

/// `node.replaceWith(...nodes)` — inserts nodes before this node, then removes it.
pub(super) fn node_replace_with(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let this = args.first().cloned().unwrap_or(JSValue::undefined());
    let Some(node) = dom_node(vm, &this) else {
        return Ok(JSValue::undefined());
    };
    let Some(parent) = node.borrow().parent() else {
        return Ok(JSValue::undefined());
    };
    let Some(parent_value) = expose_node(vm, parent) else {
        return Ok(JSValue::undefined());
    };
    insert_nodes(vm, &parent_value, Some(&this), args.into_iter().skip(1))?;
    remove_child(vm, vec![parent_value, this])?;
    Ok(JSValue::undefined())
}

pub(crate) fn insert_before(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(parent) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::null());
    };
    let Some(child_value) = args.get(1).cloned() else {
        return Ok(JSValue::null());
    };
    let Some(child) = dom_node(vm, &child_value) else {
        return Ok(JSValue::null());
    };

    let reference_value = args.get(2).cloned();
    let reference = match &reference_value {
        Some(val) if val.is_null() || val.is_undefined() => None,
        Some(val) => dom_node(vm, val),
        None => None,
    };

    // Per DOM spec, inserting a DocumentFragment moves its children.
    if matches!(child.borrow().value, HtmlNodeType::DocumentFragment) {
        let fragment_children: Vec<_> = child.borrow().children().to_vec();
        for fragment_child in fragment_children {
            let inserted = match &reference {
                Some(r) => TreeNode::insert_before(&parent, Rc::clone(&fragment_child), r),
                None => TreeNode::append_child(&parent, Rc::clone(&fragment_child)),
            };
            if inserted {
                notify_subtree_connected(vm, &fragment_child);
                mark_dom_dirty(vm);
            }
        }
        return Ok(child_value);
    }

    // Moving an existing node is a removal from its old position first.
    if child.borrow().parent().is_some() {
        notify_subtree_disconnected(vm, &child);
    }
    let inserted = match &reference {
        Some(r) => TreeNode::insert_before(&parent, Rc::clone(&child), r),
        None => TreeNode::append_child(&parent, Rc::clone(&child)),
    };
    if !inserted {
        return Ok(JSValue::null());
    }
    if let Some(dom_id) = node_dom_id(&child_value) {
        let _ = with_host_mut(vm, |host| {
            host.detached_nodes.remove(&dom_id);
        });
    }
    notify_subtree_connected(vm, &child);
    queue_dynamic_script(vm, &child_value);
    queue_dynamic_stylesheet(vm, &child_value);
    queue_dynamic_image(vm, &child_value);
    mark_dom_dirty(vm);
    Ok(child_value)
}

pub(super) fn queue_dynamic_script(vm: &mut VM, value: &JSValue) {
    let Some(node_id) = node_dom_id(value) else {
        return;
    };
    let Some(node) = dom_node(vm, value) else {
        return;
    };
    let (source, kind) = {
        let node_ref = node.borrow();
        if node_ref.value.tag_name() != Some("script") {
            return;
        }
        let Some(kind) = crate::engine::html::parser::ScriptKind::from_element(&node_ref.value)
        else {
            return;
        };
        let source = match node_ref.value.get_attr("src").map(str::trim) {
            Some(src) if !src.is_empty() => JsDynamicScriptSource::External(src.to_string()),
            Some(_) => return,
            None => JsDynamicScriptSource::Inline(DomTree::inner_text(&node)),
        };
        (source, kind)
    };
    let _ = with_host_mut(vm, |host| {
        if host.fetch.queued_dynamic_scripts.insert(node_id) {
            host.fetch
                .dynamic_script_requests
                .push(JsDynamicScriptRequest {
                    node_id,
                    source,
                    kind,
                });
        }
    });
}

pub(super) fn queue_dynamic_stylesheet(vm: &mut VM, value: &JSValue) {
    let Some(node_id) = node_dom_id(value) else {
        return;
    };
    let Some(node) = dom_node(vm, value) else {
        return;
    };
    let url = {
        let node = node.borrow();
        if node.value.tag_name() != Some("link")
            || !node
                .value
                .get_attr("rel")
                .is_some_and(|rel| rel.eq_ignore_ascii_case("stylesheet"))
        {
            return;
        }
        let Some(url) = node.value.get_attr("href").map(str::trim) else {
            return;
        };
        if url.is_empty() {
            return;
        }
        url.to_string()
    };
    let _ = with_host_mut(vm, |host| {
        if host.fetch.queued_dynamic_styles.insert(node_id) {
            host.fetch
                .dynamic_style_requests
                .push(JsDynamicStyleRequest { node_id, url });
        }
    });
}

pub(super) fn get_image_complete(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::undefined());
    };
    let node = node.borrow();
    let source = node.value.get_attr("src").unwrap_or_default().trim();
    let complete = source.is_empty()
        || with_host(vm, |host| {
            host.fetch.finished_image_sources.contains(source)
        })
        .unwrap_or(false);
    Ok(JSValue::from_bool(complete))
}

pub(super) fn queue_dynamic_image(vm: &mut VM, value: &JSValue) {
    let Some(node_id) = node_dom_id(value) else {
        return;
    };
    let Some(node) = dom_node(vm, value) else {
        return;
    };
    let source = {
        let node = node.borrow();
        if node.value.tag_name() != Some("img") {
            return;
        }
        let Some(source) = node.value.get_attr("src").map(str::trim) else {
            return;
        };
        if source.is_empty() {
            return;
        }
        source.to_string()
    };
    let _ = with_host_mut(vm, |host| {
        if host.fetch.queued_dynamic_images.get(&node_id) != Some(&source) {
            host.fetch
                .queued_dynamic_images
                .insert(node_id, source.clone());
            host.fetch
                .dynamic_image_requests
                .push(JsDynamicImageRequest { source });
        }
    });
}

pub(crate) fn remove_child(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(parent) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::null());
    };
    let Some(child_value) = args.get(1).cloned() else {
        return Ok(JSValue::null());
    };
    let Some(child) = dom_node(vm, &child_value) else {
        return Ok(JSValue::null());
    };
    // Find the child's assigned slot before removal.
    let old_slot = find_node_assigned_slot(&child);
    let Some(detached) = TreeNode::remove_child(&parent, &child) else {
        return Ok(JSValue::null());
    };
    // Dispatch slotchange on the slot the child was assigned to.
    if let Some(slot) = old_slot {
        let _ = dispatch_slotchange(vm, &slot);
    }
    notify_subtree_disconnected(vm, &detached);
    if let Some(dom_id) = node_dom_id(&child_value) {
        cleanup_iframe_state(vm, dom_id);
        let _ = with_host_mut(vm, |host| {
            host.detached_nodes.insert(dom_id, detached);
        });
    }
    mark_dom_dirty(vm);
    Ok(child_value)
}

pub(super) fn remove_node(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let this = args.first().unwrap_or(&UNDEFINED);
    let Some(node) = dom_node(vm, this) else {
        return Ok(JSValue::undefined());
    };
    // Find the node's assigned slot before removal.
    let old_slot = find_node_assigned_slot(&node);
    if TreeNode::detach(&node) {
        // Dispatch slotchange on the slot the node was assigned to.
        if let Some(slot) = old_slot {
            let _ = dispatch_slotchange(vm, &slot);
        }
        notify_subtree_disconnected(vm, &node);
        if let Some(dom_id) = node_dom_id(this) {
            cleanup_iframe_state(vm, dom_id);
            let _ = with_host_mut(vm, |host| {
                host.detached_nodes.insert(dom_id, node);
            });
        }
        mark_dom_dirty(vm);
    }
    Ok(JSValue::undefined())
}

pub(crate) fn replace_child(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(parent) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::null());
    };
    let Some(new_child_value) = args.get(1).cloned() else {
        return Ok(JSValue::null());
    };
    let Some(new_child) = dom_node(vm, &new_child_value) else {
        return Ok(JSValue::null());
    };
    let Some(old_child_value) = args.get(2).cloned() else {
        return Ok(JSValue::null());
    };
    let Some(old_child) = dom_node(vm, &old_child_value) else {
        return Ok(JSValue::null());
    };
    // Find the old child's assigned slot before replacement.
    let old_slot = find_node_assigned_slot(&old_child);
    let inserted = TreeNode::insert_before(&parent, Rc::clone(&new_child), &old_child);
    if !inserted {
        return Ok(JSValue::null());
    }
    let Some(detached) = TreeNode::remove_child(&parent, &old_child) else {
        return Ok(JSValue::null());
    };
    // Dispatch slotchange on the old child's assigned slot.
    if let Some(ref slot) = old_slot {
        let _ = dispatch_slotchange(vm, slot);
    }
    // Dispatch slotchange on the new child's assigned slot (if different).
    let new_slot = find_node_assigned_slot(&new_child);
    if let Some(slot) = &new_slot
        && old_slot
            .as_ref()
            .map(|s| !Rc::ptr_eq(s, slot))
            .unwrap_or(true)
    {
        let _ = dispatch_slotchange(vm, slot);
    }
    notify_subtree_disconnected(vm, &detached);
    if let Some(dom_id) = node_dom_id(&old_child_value) {
        cleanup_iframe_state(vm, dom_id);
        let _ = with_host_mut(vm, |host| {
            host.detached_nodes.insert(dom_id, detached);
        });
    }
    if let Some(dom_id) = node_dom_id(&new_child_value) {
        let _ = with_host_mut(vm, |host| {
            host.detached_nodes.remove(&dom_id);
        });
    }
    notify_subtree_connected(vm, &new_child);
    queue_dynamic_script(vm, &new_child_value);
    queue_dynamic_stylesheet(vm, &new_child_value);
    queue_dynamic_image(vm, &new_child_value);
    mark_dom_dirty(vm);
    Ok(old_child_value)
}

pub(crate) fn clone_node(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let this = args.first().unwrap_or(&UNDEFINED);
    let Some(node) = dom_node(vm, this) else {
        return Ok(JSValue::null());
    };

    let deep = args.get(1).is_some_and(JSValue::to_boolean);
    let cloned = if deep {
        deep_clone_tree(&node)
    } else {
        shallow_clone_node(&node)
    };

    Ok(expose_detached_node(vm, cloned).unwrap_or(JSValue::null()))
}

/// `document.importNode(node, deep)` — adopts a copy of `node` into this
/// document. Deep-clones by default like `cloneNode`, and is the canonical
/// way to instantiate `<template>` content:
/// `document.importNode(template.content, true)` returns a detached fragment
/// whose children can be appended into the page.
pub(crate) fn import_node(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.get(1).unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::null());
    };
    // Spec: `importNode(node)` defaults `deep` to true.
    let deep = args.get(2).map(JSValue::to_boolean).unwrap_or(true);
    let cloned = if deep {
        deep_clone_tree(&node)
    } else {
        shallow_clone_node(&node)
    };
    Ok(expose_detached_node(vm, cloned).unwrap_or(JSValue::null()))
}

pub(super) fn shallow_clone_node(node: &NodeRef<HtmlNodeType>) -> NodeRef<HtmlNodeType> {
    let value = match &node.borrow().value {
        HtmlNodeType::Document => HtmlNodeType::Element {
            tag_name: "__document__".to_string(),
            attributes: Vec::new(),
        },
        value => value.clone(),
    };

    TreeNode::new(value)
}

pub(super) fn deep_clone_tree(node: &NodeRef<HtmlNodeType>) -> NodeRef<HtmlNodeType> {
    let cloned = shallow_clone_node(node);
    for child in node.borrow().children() {
        let cloned_child = deep_clone_tree(child);
        TreeNode::append_child(&cloned, cloned_child);
    }
    cloned
}

pub(super) fn element_insert_adjacent_element(
    vm: &mut VM,
    args: Vec<JSValue>,
) -> JSResult<JSValue> {
    let Some(this_value) = args.first().cloned() else {
        return Ok(JSValue::null());
    };
    let Some(this) = dom_node(vm, &this_value) else {
        return Ok(JSValue::null());
    };
    let position = args
        .get(1)
        .and_then(JSValue::as_string)
        .unwrap_or_default()
        .to_ascii_lowercase();
    let Some(child_value) = args.get(2).cloned() else {
        return Ok(JSValue::null());
    };
    if dom_node(vm, &child_value).is_none() {
        return Ok(JSValue::null());
    }
    let Some(parent) = this.borrow().parent() else {
        return Ok(JSValue::null());
    };
    match position.as_str() {
        "beforebegin" => {
            insert_before(
                vm,
                vec![
                    expose_node(vm, Rc::clone(&parent)).unwrap_or(JSValue::null()),
                    child_value.clone(),
                    this_value,
                ],
            )?;
        }
        "afterbegin" => {
            let first = parent.borrow().children().first().cloned();
            match first {
                Some(reference) => {
                    insert_before(
                        vm,
                        vec![
                            expose_node(vm, Rc::clone(&parent)).unwrap_or(JSValue::null()),
                            child_value.clone(),
                            expose_node(vm, reference).unwrap_or(JSValue::null()),
                        ],
                    )?;
                }
                None => {
                    append_child(
                        vm,
                        vec![
                            expose_node(vm, Rc::clone(&parent)).unwrap_or(JSValue::null()),
                            child_value.clone(),
                        ],
                    )?;
                }
            }
        }
        "beforeend" => {
            append_child(
                vm,
                vec![
                    expose_node(vm, Rc::clone(&parent)).unwrap_or(JSValue::null()),
                    child_value.clone(),
                ],
            )?;
        }
        "afterend" => {
            let next = {
                let siblings = parent.borrow().children().to_vec();
                siblings
                    .iter()
                    .position(|node| Rc::ptr_eq(node, &this))
                    .and_then(|index| siblings.get(index + 1).cloned())
            };
            match next {
                Some(reference) => {
                    insert_before(
                        vm,
                        vec![
                            expose_node(vm, Rc::clone(&parent)).unwrap_or(JSValue::null()),
                            child_value.clone(),
                            expose_node(vm, reference).unwrap_or(JSValue::null()),
                        ],
                    )?;
                }
                None => {
                    append_child(
                        vm,
                        vec![
                            expose_node(vm, Rc::clone(&parent)).unwrap_or(JSValue::null()),
                            child_value.clone(),
                        ],
                    )?;
                }
            }
        }
        _ => return Ok(JSValue::null()),
    }
    Ok(child_value)
}

pub(super) fn get_previous_element_sibling(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::null());
    };
    let Some(parent) = node.borrow().parent() else {
        return Ok(JSValue::null());
    };
    let siblings = parent.borrow().children().to_vec();
    let Some(index) = siblings.iter().position(|child| Rc::ptr_eq(child, &node)) else {
        return Ok(JSValue::null());
    };
    let previous = siblings[..index]
        .iter()
        .rev()
        .find(|child| matches!(child.borrow().value, HtmlNodeType::Element { .. }))
        .cloned();
    Ok(previous
        .and_then(|child| expose_node(vm, child))
        .unwrap_or(JSValue::null()))
}

pub(super) fn get_next_element_sibling(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::null());
    };
    let Some(parent) = node.borrow().parent() else {
        return Ok(JSValue::null());
    };
    let siblings = parent.borrow().children().to_vec();
    let Some(index) = siblings.iter().position(|child| Rc::ptr_eq(child, &node)) else {
        return Ok(JSValue::null());
    };
    let next = siblings[index + 1..]
        .iter()
        .find(|child| matches!(child.borrow().value, HtmlNodeType::Element { .. }))
        .cloned();
    Ok(next
        .and_then(|child| expose_node(vm, child))
        .unwrap_or(JSValue::null()))
}

pub(super) fn element_insert_adjacent_html(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    insert_adjacent(vm, args, true)
}

pub(super) fn element_insert_adjacent_text(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    insert_adjacent(vm, args, false)
}

/// Shared implementation of `insertAdjacentHTML` and `insertAdjacentText`.
pub(super) fn insert_adjacent(
    vm: &mut VM,
    args: Vec<JSValue>,
    parse_html: bool,
) -> JSResult<JSValue> {
    let Some(this_value) = args.first().cloned() else {
        return Err(JSError::TypeError(
            "insertAdjacent called on an invalid receiver".to_string(),
        ));
    };
    let Some(this) = dom_node(vm, &this_value) else {
        return Err(JSError::TypeError(
            "insertAdjacent called on an invalid receiver".to_string(),
        ));
    };
    let position = args
        .get(1)
        .and_then(JSValue::as_string)
        .unwrap_or_default()
        .to_ascii_lowercase();
    if !matches!(
        position.as_str(),
        "beforebegin" | "afterbegin" | "beforeend" | "afterend"
    ) {
        return Err(throw_dom_exception(
            vm,
            "Invalid position for insertAdjacent",
            "SyntaxError",
        ));
    }
    let text = args.get(2).map(JSValue::to_string).unwrap_or_default();

    let (parent_value, reference) = match position.as_str() {
        "beforebegin" | "afterend" => {
            let Some(parent) = this.borrow().parent() else {
                return Ok(JSValue::undefined());
            };
            let parent_value = expose_node(vm, Rc::clone(&parent)).unwrap_or(JSValue::null());
            let reference = if position == "beforebegin" {
                Some(this_value.clone())
            } else {
                let siblings = parent.borrow().children().to_vec();
                siblings
                    .iter()
                    .position(|child| Rc::ptr_eq(child, &this))
                    .and_then(|index| siblings.get(index + 1).cloned())
                    .and_then(|next| expose_node(vm, next))
            };
            (parent_value, reference)
        }
        "afterbegin" => {
            let first = this.borrow().children().first().cloned();
            let reference = first.and_then(|child| expose_node(vm, child));
            (this_value.clone(), reference)
        }
        _ => (this_value.clone(), None),
    };

    let values: Vec<JSValue> = if parse_html {
        let mut parser = HtmlParser::new(&text);
        let fragment = parser.parse_fragment();
        let children = fragment.root.borrow().children().to_vec();
        children
            .into_iter()
            .filter_map(|child| expose_detached_node(vm, child))
            .collect()
    } else {
        let text_node =
            create_text_node(vm, vec![JSValue::undefined(), JSValue::from_string(text)])?;
        vec![text_node]
    };
    for value in values {
        insert_before(
            vm,
            vec![
                parent_value.clone(),
                value,
                reference.clone().unwrap_or(JSValue::null()),
            ],
        )?;
    }
    Ok(JSValue::undefined())
}

/// The DOM `node.hasChildNodes()` method: returns true if the node has at
/// least one child node.
pub(super) fn element_has_child_nodes(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::from_bool(false));
    };
    Ok(JSValue::from_bool(!node.borrow().children().is_empty()))
}

pub(super) fn element_contains(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(container) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::from_bool(false));
    };
    let Some(mut candidate) = args.get(1).and_then(|value| dom_node(vm, value)) else {
        return Ok(JSValue::from_bool(false));
    };

    loop {
        if Rc::ptr_eq(&container, &candidate) {
            return Ok(JSValue::from_bool(true));
        }
        let parent = { candidate.borrow().parent() };
        let Some(parent) = parent else {
            return Ok(JSValue::from_bool(false));
        };
        candidate = parent;
    }
}

pub(super) fn get_parent_node(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::null());
    };
    let Some(parent) = node.borrow().parent() else {
        return Ok(JSValue::null());
    };
    Ok(expose_node(vm, parent).unwrap_or(JSValue::null()))
}

pub(crate) fn get_parent_element(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::null());
    };
    let Some(parent) = node.borrow().parent() else {
        return Ok(JSValue::null());
    };
    if !matches!(parent.borrow().value, HtmlNodeType::Element { .. }) {
        return Ok(JSValue::null());
    }
    Ok(expose_node(vm, parent).unwrap_or(JSValue::null()))
}

pub(super) fn get_is_connected(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(mut node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::from_bool(false));
    };

    loop {
        let (is_document, parent) = {
            let node = node.borrow();
            (matches!(node.value, HtmlNodeType::Document), node.parent())
        };
        if is_document {
            return Ok(JSValue::from_bool(true));
        }
        let Some(parent) = parent else {
            return Ok(JSValue::from_bool(false));
        };
        node = parent;
    }
}

/// `Node.ownerDocument`.
///
/// The creating document is recorded on the node itself, so this stays correct
/// for a node that is not in a tree yet and for a node belonging to a document
/// made by `DOMImplementation.createDocument`. Falls back to the tree root when
/// a node was parsed or cloned into a document without going through one of its
/// factory methods, and to the top-level document as a last resort.
pub(super) fn get_owner_document(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::null());
    };
    let recorded = node.borrow().owner_document();
    let mut root = Some(Rc::clone(&node));
    while let Some(current) = root {
        if matches!(current.borrow().value, HtmlNodeType::Document) {
            if with_host(vm, |host| host.dom_id_for_node(&current)).is_some() {
                return Ok(
                    super::super::document::expose_node(vm, current).unwrap_or(JSValue::null())
                );
            }
            break;
        }
        root = current.borrow().parent();
    }
    if let Some(document_dom_id) = recorded
        && let Some(document) =
            with_host(vm, |host| host.objects.get(&document_dom_id).cloned()).flatten()
    {
        return Ok(JSValue::from_object(document));
    }
    Ok(with_host(vm, |host| host.document.as_ref().cloned())
        .flatten()
        .map(JSValue::from_object)
        .unwrap_or(JSValue::null()))
}

/// `Node.getRootNode()`: returns the root of the node's tree
/// (a document, document fragment, or shadow root).
///
/// A shadow root keeps its host element as `parent` in this DOM tree, so the
/// walk stops at the boundary by default; `{composed: true}` continues through
/// the host and returns the shadow-including root (usually the document).
pub(super) fn node_get_root_node(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(mut node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::null());
    };
    let composed = args
        .get(1)
        .and_then(JSValue::as_object)
        .map(|options| options.borrow().get("composed").to_boolean())
        .unwrap_or(false);
    loop {
        if !composed && matches!(node.borrow().value, HtmlNodeType::ShadowRoot { .. }) {
            break;
        }
        let parent = { node.borrow().parent() };
        let Some(parent) = parent else { break };
        node = parent;
    }
    if matches!(node.borrow().value, HtmlNodeType::ShadowRoot { .. }) {
        let shadow_dom_id = with_host(vm, |host| {
            host.refs.iter().find_map(|(id, weak)| {
                weak.upgrade()
                    .is_some_and(|n| Rc::ptr_eq(&n, &node))
                    .then_some(*id)
            })
        })
        .flatten();
        if let Some(dom_id) = shadow_dom_id {
            return Ok(
                super::super::document::expose_shadow_root(vm, &node, dom_id)
                    .map(JSValue::from_object)
                    .unwrap_or(JSValue::null()),
            );
        }
    }
    Ok(expose_node(vm, node).unwrap_or(JSValue::null()))
}

pub(super) fn get_namespace_uri(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    namespace_uri(vm, args.first().unwrap_or(&UNDEFINED))
}

pub(crate) fn namespace_uri(vm: &VM, this: &JSValue) -> JSResult<JSValue> {
    if let Some(dom_id) = node_dom_id(this)
        && let Some(namespace) =
            with_host(vm, |host| host.namespaces.get(&dom_id).cloned()).flatten()
    {
        return if namespace.is_empty() {
            Ok(JSValue::null())
        } else {
            Ok(JSValue::from_string(namespace))
        };
    }

    let Some(mut node) = dom_node(vm, this) else {
        return Ok(JSValue::null());
    };
    loop {
        let (tag_name, parent) = {
            let node = node.borrow();
            (
                node.value.tag_name().map(str::to_ascii_lowercase),
                node.parent(),
            )
        };
        match tag_name.as_deref() {
            Some("svg") => return Ok(JSValue::from_string(SVG_NAMESPACE.to_string())),
            Some("math") => return Ok(JSValue::from_string(MATHML_NAMESPACE.to_string())),
            _ => {}
        }
        let Some(parent) = parent else {
            return Ok(JSValue::from_string(HTML_NAMESPACE.to_string()));
        };
        node = parent;
    }
}

pub(super) fn get_child_nodes(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(vm.array_from_values(Vec::new()));
    };
    let children = node.borrow().children().to_vec();
    Ok(expose_node_list(vm, children))
}

pub(super) fn get_template_content(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::undefined());
    };
    // A parsed `<template>` keeps its inert children in a DocumentFragment
    // child (`template.content`); runtime-created templates get one lazily so
    // that `template.content` is never undefined.
    let existing = {
        let borrowed = node.borrow();
        borrowed
            .children()
            .iter()
            .find(|c| matches!(c.borrow().value, HtmlNodeType::DocumentFragment))
            .cloned()
    };
    let fragment = existing
        .unwrap_or_else(|| TreeNode::add_child_value(&node, HtmlNodeType::DocumentFragment));
    Ok(expose_node(vm, fragment).unwrap_or(JSValue::undefined()))
}

pub(super) fn get_first_child(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    get_edge_child(vm, &args, true)
}

pub(super) fn get_last_child(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    get_edge_child(vm, &args, false)
}

pub(super) fn get_edge_child(vm: &mut VM, args: &[JSValue], first: bool) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::null());
    };
    let child = if first {
        node.borrow().children().first().cloned()
    } else {
        node.borrow().children().last().cloned()
    };
    Ok(child
        .and_then(|child| expose_node(vm, child))
        .unwrap_or(JSValue::null()))
}

pub(super) fn get_next_sibling(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    get_sibling(vm, &args, 1)
}

pub(super) fn get_previous_sibling(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    get_sibling(vm, &args, -1)
}

pub(super) fn get_sibling(vm: &mut VM, args: &[JSValue], offset: isize) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::null());
    };
    let Some(parent) = node.borrow().parent() else {
        return Ok(JSValue::null());
    };
    let sibling = {
        let parent = parent.borrow();
        let Some(index) = parent
            .children()
            .iter()
            .position(|candidate| Rc::ptr_eq(candidate, &node))
        else {
            return Ok(JSValue::null());
        };
        let sibling_index = index as isize + offset;
        (sibling_index >= 0)
            .then(|| parent.children().get(sibling_index as usize).cloned())
            .flatten()
    };
    Ok(sibling
        .and_then(|sibling| expose_node(vm, sibling))
        .unwrap_or(JSValue::null()))
}

pub(crate) fn get_element_children(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(vm.array_from_values(Vec::new()));
    };
    let children = node
        .borrow()
        .children()
        .iter()
        .filter(|child| matches!(child.borrow().value, HtmlNodeType::Element { .. }))
        .cloned()
        .collect();
    Ok(expose_node_list(vm, children))
}

pub(super) fn element_tag_name(node: &NodeRef<HtmlNodeType>) -> Option<String> {
    match &node.borrow().value {
        HtmlNodeType::Element { tag_name, .. } => Some(tag_name.to_ascii_lowercase()),
        _ => None,
    }
}

pub(super) fn get_text_content(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::null());
    };
    Ok(JSValue::from_string(DomTree::inner_text(&node)))
}

pub(super) fn set_text_content(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::undefined());
    };
    let new_text = args
        .get(1)
        .map(|v| v.to_console_string())
        .unwrap_or_default();
    // Replacing the children removes them from the document, so any custom
    // element in them is torn down first.
    let old_children = node.borrow().children().to_vec();
    for child in &old_children {
        notify_subtree_disconnected(vm, child);
    }
    DomTree::set_text_content(&node, &new_text);
    mark_dom_dirty(vm);
    Ok(JSValue::undefined())
}

pub(super) fn get_inner_text(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    get_text_content(vm, args)
}

pub(super) fn set_inner_text(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    set_text_content(vm, args)
}

// Comment node: read/write data from HtmlNodeType::Comment(data)

pub(super) fn get_comment_data(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::null());
    };
    let data = match &node.borrow().value {
        HtmlNodeType::Comment(d) => d.clone(),
        _ => String::new(),
    };
    Ok(JSValue::from_string(data))
}

pub(super) fn set_comment_data(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::undefined());
    };
    let new_data = args
        .get(1)
        .map(JSValue::to_console_string)
        .unwrap_or_default();
    if let HtmlNodeType::Comment(d) = &mut node.borrow_mut().value {
        *d = new_data;
    }
    mark_dom_dirty(vm);
    Ok(JSValue::undefined())
}

// ProcessingInstruction node: read/write data from HtmlNodeType::ProcessingInstruction

pub(super) fn get_pi_data(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::null());
    };
    let data = match &node.borrow().value {
        HtmlNodeType::ProcessingInstruction { data, .. } => data.clone(),
        _ => String::new(),
    };
    Ok(JSValue::from_string(data))
}

pub(super) fn set_pi_data(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::undefined());
    };
    let new_data = args
        .get(1)
        .map(JSValue::to_console_string)
        .unwrap_or_default();
    if let HtmlNodeType::ProcessingInstruction { data, .. } = &mut node.borrow_mut().value {
        *data = new_data;
    }
    mark_dom_dirty(vm);
    Ok(JSValue::undefined())
}

pub(super) fn escape_html_text(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

pub(super) fn escape_html_attribute(value: &str) -> String {
    escape_html_text(value).replace('"', "&quot;")
}

pub(super) fn is_void_html_element(tag_name: &str) -> bool {
    matches!(
        tag_name,
        "area"
            | "base"
            | "br"
            | "col"
            | "embed"
            | "hr"
            | "img"
            | "input"
            | "link"
            | "meta"
            | "param"
            | "source"
            | "track"
            | "wbr"
    )
}

pub(super) fn serialize_html_node(node: &NodeRef<HtmlNodeType>) -> String {
    let (value, children) = {
        let node = node.borrow();
        (node.value.clone(), node.children().to_vec())
    };
    match value {
        HtmlNodeType::Text(text) => escape_html_text(&text),
        HtmlNodeType::Comment(comment) => format!("<!--{comment}-->"),
        HtmlNodeType::Element {
            tag_name,
            attributes,
        } => {
            let mut html = format!("<{tag_name}");
            for attribute in attributes {
                html.push(' ');
                html.push_str(&attribute.name);
                html.push_str("=\"");
                html.push_str(&escape_html_attribute(&attribute.value));
                html.push('"');
            }
            html.push('>');
            if !is_void_html_element(&tag_name) {
                for child in children {
                    html.push_str(&serialize_html_node(&child));
                }
                html.push_str("</");
                html.push_str(&tag_name);
                html.push('>');
            }
            html
        }
        _ => String::new(),
    }
}

pub(crate) fn get_inner_html(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::null());
    };
    let children = node.borrow().children().to_vec();
    Ok(JSValue::from_string(
        children.iter().map(serialize_html_node).collect::<String>(),
    ))
}

/// `element.outerHTML` — serializes the element itself and its children.
pub(super) fn get_outer_html(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(node) = dom_node(vm, args.first().unwrap_or(&UNDEFINED)) else {
        return Ok(JSValue::null());
    };
    Ok(JSValue::from_string(serialize_html_node(&node)))
}

pub(crate) fn set_inner_html(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let this = args.first().cloned().unwrap_or(JSValue::undefined());
    let Some(mut node) = dom_node(vm, &this) else {
        return Ok(JSValue::undefined());
    };
    // `template.innerHTML` writes into the template's `content` fragment, not
    // into the template element's own children.
    if node.borrow().value.tag_name() == Some("template") {
        let content = get_template_content(vm, vec![this])?;
        let Some(fragment) = dom_node(vm, &content) else {
            return Ok(JSValue::undefined());
        };
        node = fragment;
    }
    if !matches!(
        node.borrow().value,
        HtmlNodeType::Element { .. }
            | HtmlNodeType::ShadowRoot { .. }
            | HtmlNodeType::DocumentFragment
    ) {
        return Ok(JSValue::undefined());
    }
    let html = args.get(1).map(JSValue::to_string).unwrap_or_default();
    let old_children = node.borrow().children().to_vec();
    let _ = with_host_mut(vm, |host| {
        for child in &old_children {
            if let Some(dom_id) = host.dom_id_for_node(child) {
                host.detached_nodes.insert(dom_id, Rc::clone(child));
            }
        }
    });
    // The replaced children are removed from the document, so their custom
    // elements are torn down before the new markup is parsed.
    for child in &old_children {
        notify_subtree_disconnected(vm, child);
    }
    node.borrow_mut().clear_children();

    // `innerHTML` is fragment parsing, not document parsing: parsing as a
    // document wrapped the markup in implied html/head/body and dropped
    // whitespace-only text nodes, which shifted Svelte's counted
    // `nextSibling` steps between comment anchors onto the wrong nodes.
    let mut parser = HtmlParser::new(&html);
    let fragment = parser.parse_fragment();
    let children = fragment.root.borrow().children().to_vec();
    for child in children {
        TreeNode::append_child(&node, child);
    }
    // `innerHTML` markup is parsed into elements that have no class yet; on a
    // connected element they are upgraded and connected here, like the parser's
    // insertion steps in a browser.
    let inserted_children: Vec<_> = node.borrow().children().to_vec();
    for child in &inserted_children {
        notify_subtree_connected(vm, child);
    }
    mark_dom_dirty(vm);
    Ok(JSValue::undefined())
}
