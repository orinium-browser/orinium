use super::*;

/// Cleans up iframe-related state when an iframe element is removed from the
/// DOM, preventing stale content documents and pending fetches from lingering.
pub(super) fn cleanup_iframe_state(vm: &mut VM, dom_id: u64) {
    let _ = with_host_mut(vm, |host| {
        host.iframe_documents.remove(&dom_id);
        host.fetch.pending_iframe_fetches.remove(&dom_id);
        host.failed_iframe_fetches.remove(&dom_id);
    });
}

/// Queues a network fetch for an `<iframe>`'s `src` whenever the attribute is
/// set, so the iframe content (and its `load` event) becomes available without
/// first touching `contentDocument`. When `src` changes, any in-flight fetch
/// and stale content document for this iframe are discarded so the new URL is
/// fetched immediately.
pub(super) fn queue_iframe_source_if_needed(vm: &mut VM, value: &JSValue) {
    let Some(node_id) = node_dom_id(value) else {
        return;
    };
    let Some(node) = dom_node(vm, value) else {
        return;
    };
    let source = {
        let node = node.borrow();
        if node.value.tag_name() != Some("iframe") {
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
    let resolved = with_host(vm, |host| resolved_iframe_url(&host.document_url, &source))
        .flatten()
        .unwrap_or(source);
    let _ = with_host_mut(vm, |host| {
        // When src changes, discard any in-flight fetch and stale content
        // document so the new URL is fetched immediately.
        host.fetch.pending_iframe_fetches.remove(&node_id);
        host.failed_iframe_fetches.remove(&node_id);
        host.iframe_documents.remove(&node_id);
        host.fetch.pending_iframe_fetches.insert(node_id);
        host.fetch.iframe_requests.push(JsIframeFetchRequest {
            dom_id: node_id,
            url: resolved,
        });
    });
}

pub(super) fn is_iframe_same_origin(document_url: &str, iframe_url: &str) -> bool {
    let trimmed = iframe_url.trim();
    if trimmed.is_empty() || trimmed == "about:blank" {
        return true;
    }
    let resolved =
        resolved_iframe_url(document_url, trimmed).unwrap_or_else(|| trimmed.to_string());
    let Ok(iframe_url) = url::Url::parse(&resolved) else {
        return false;
    };
    if iframe_url.as_str() == "about:blank" {
        return true;
    }
    let Ok(doc_url) = url::Url::parse(document_url) else {
        return false;
    };
    doc_url.origin() == iframe_url.origin()
}

/// Whether the top-level document may access the content of iframe `dom_id`.
///
/// A frame that carries its own origin and capabilities is admitted only when
/// the parent could itself load its scheme and the origins match; a frame whose
/// content has not been resolved yet falls back to a URL-based comparison.
pub(super) fn iframe_content_accessible(host: &JsHost, dom_id: u64, src: &str) -> bool {
    if let Some(doc) = host.iframe_documents.get(&dom_id) {
        let doc = doc.borrow();
        if doc.document_url.is_empty() || doc.document_url == "about:blank" {
            return true;
        }
        if !doc.permissions.allows_str(&doc.document_url) {
            return false;
        }
        return Origin::from_url_string(&host.document_url).same_origin(&doc.origin);
    }
    let url = resolved_iframe_url(&host.document_url, src).unwrap_or_else(|| src.to_string());
    is_iframe_same_origin(&host.document_url, &url)
}

pub(super) fn get_iframe_content_document(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let this = args.first().unwrap_or(&UNDEFINED);
    let Some(dom_id) = node_dom_id(this) else {
        return Ok(JSValue::null());
    };

    let Some(node) = dom_node(vm, this) else {
        return Ok(JSValue::null());
    };
    let src = node
        .borrow()
        .value
        .get_attr("src")
        .unwrap_or("")
        .to_string();
    let is_same_origin =
        with_host(vm, |host| iframe_content_accessible(host, dom_id, &src)).unwrap_or(false);
    if !is_same_origin {
        return Ok(JSValue::null());
    }

    let existing = with_host(vm, |host| {
        host.iframe_documents
            .get(&dom_id)
            .map(|doc| Rc::clone(&doc.borrow().document))
    })
    .flatten();
    if let Some(existing) = existing {
        return Ok(JSValue::from_object(existing));
    }

    let _ = with_host_mut(vm, |host| {
        queue_iframe_fetch_if_needed(host, dom_id, &src);
    });
    let (document_url, origin, permissions) = with_host(vm, |host| {
        let resolved = resolved_iframe_url(&host.document_url, &src).unwrap_or_else(|| src.clone());
        (
            host.document_url.as_str().to_string(),
            Origin::from_url_string(&resolved),
            host.permissions.for_child_frame(&resolved),
        )
    })
    .unwrap_or_else(|| (String::new(), Origin::opaque(), Permissions::none()));
    let iframe_doc = make_iframe_document(dom_id, document_url, origin, permissions);
    let document = Rc::clone(&iframe_doc.borrow().document);
    let _ = with_host_mut(vm, |host| {
        host.iframe_documents.insert(dom_id, iframe_doc);
    });
    Ok(JSValue::from_object(document))
}

/// Returns a lightweight window-like proxy for the iframe's content window.
/// The proxy exposes `document` pointing to the iframe's contentDocument, so
/// `iframe.contentWindow.document === iframe.contentDocument` holds true.
pub(super) fn get_iframe_content_window(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let this = args.first().unwrap_or(&UNDEFINED);
    let Some(dom_id) = node_dom_id(this) else {
        return Ok(JSValue::null());
    };
    let Some(node) = dom_node(vm, this) else {
        return Ok(JSValue::null());
    };
    let src = node
        .borrow()
        .value
        .get_attr("src")
        .unwrap_or("")
        .to_string();
    let is_same_origin =
        with_host(vm, |host| iframe_content_accessible(host, dom_id, &src)).unwrap_or(false);
    if !is_same_origin {
        return Ok(JSValue::null());
    }

    let existing = with_host(vm, |host| {
        host.iframe_documents
            .get(&dom_id)
            .map(|doc| Rc::clone(&doc.borrow().document))
    })
    .flatten();
    let Some(content_document) = existing else {
        return Ok(JSValue::null());
    };
    let mut window_proxy = JSObject::new();
    window_proxy.define_property(
        "document".to_string(),
        Property::read_only(JSValue::from_object(content_document)),
    );
    Ok(JSValue::from_object(Rc::new(RefCell::new(window_proxy))))
}

/// Resolves an iframe `src` against the current document URL, producing an
/// absolute URL. Falls back to the raw source when it cannot be resolved.
pub(super) fn resolved_iframe_url(document_url: &str, src: &str) -> Option<String> {
    let base = url::Url::parse(document_url).ok()?;
    base.join(src).ok().map(|u| u.to_string())
}

/// Queues an iframe fetch request if the dom_id is not already pending, failed,
/// or loaded. Shared by the `src` setter, `contentDocument` getter, and the
/// markup-declared iframe scan.
pub(crate) fn queue_iframe_fetch_if_needed(host: &mut JsHost, dom_id: u64, src: &str) {
    if src.is_empty()
        || host.fetch.pending_iframe_fetches.contains(&dom_id)
        || host.failed_iframe_fetches.contains(&dom_id)
        || host.iframe_documents.contains_key(&dom_id)
    {
        return;
    }
    let resolved = resolved_iframe_url(&host.document_url, src).unwrap_or_else(|| src.to_string());
    host.fetch.pending_iframe_fetches.insert(dom_id);
    host.fetch.iframe_requests.push(JsIframeFetchRequest {
        dom_id,
        url: resolved,
    });
}
