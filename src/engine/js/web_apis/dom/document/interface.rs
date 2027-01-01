//! Document interface installation and constructors.

use super::*;

pub(crate) fn install_document(engine: &mut pixi_byte::JSEngine) {
    install_collection_interfaces(engine);
    let document_obj = Rc::new(RefCell::new(JSObject::new()));
    {
        let mut document = document_obj.borrow_mut();
        define_document_interface(&mut document);
    }

    let _ = with_host_mut(engine.vm(), |host| {
        host.document = Some(Rc::clone(&document_obj));
    });
    // Register the main document node so that `this`-relative document
    // accessors can resolve it through `dom_node`, exactly as they do for a
    // document created by `DOMImplementation.createDocument`.
    let _ = with_host_mut(engine.vm(), |host| {
        let root = Rc::clone(&host.dom.root);
        let dom_id = match host.dom_id_for_node(&root) {
            Some(dom_id) => dom_id,
            None => {
                host.next_id += 1;
                let dom_id = host.next_id;
                host.register_ref(dom_id, &root);
                dom_id
            }
        };
        document_obj.borrow_mut().set(
            "__orinium_dom_id".to_string(),
            JSValue::from_number(dom_id as f64),
        );
        host.main_document_dom_id = Some(dom_id);
    });
    install_document_implementation(engine);
    install_range(engine);
    engine
        .global_mut()
        .borrow_mut()
        .set("document".to_string(), JSValue::from_object(document_obj));

    if let Some(element_constructor) =
        with_host(engine.vm(), |host| Rc::clone(&host.element_constructor))
    {
        element_constructor
            .borrow_mut()
            .set_prototype(Some(Rc::clone(&engine.vm().function_prototype)));
        element_constructor.borrow_mut().set(
            "__call__".to_string(),
            JSValue::from_native_function(html_element_constructor_call),
        );
        element_constructor.borrow_mut().set(
            "__construct__".to_string(),
            JSValue::from_native_function(html_element_constructor_call),
        );
        let mut global = engine.global_mut().borrow_mut();
        global.set(
            "Element".to_string(),
            JSValue::from_object(Rc::clone(&element_constructor)),
        );
        global.set(
            "HTMLElement".to_string(),
            JSValue::from_object(element_constructor),
        );
    }

    let mut iframe_constructor = JSObject::new();
    iframe_constructor.set(
        "__host_has_instance__".to_string(),
        JSValue::from_native_function(html_iframe_element_has_instance),
    );
    engine.global_mut().borrow_mut().set(
        "HTMLIFrameElement".to_string(),
        JSValue::from_object(Rc::new(RefCell::new(iframe_constructor))),
    );

    // HTMLTemplateElement constructor with a prototype chained onto the
    // element prototype. Polymer and webcomponents-sd feature-detect
    // `window.HTMLTemplateElement` and read `template.content`.
    if let Some(element_prototype) =
        with_host(engine.vm(), |host| Rc::clone(&host.element_prototype))
    {
        let template_prototype = JSObject::with_prototype(Some(element_prototype));
        let template_prototype = Rc::new(RefCell::new(template_prototype));
        let mut template_constructor = JSObject::new();
        // `__call__` makes `typeof X` report "function" and `__construct__`
        // makes `new X(...)` work (returning an instance linked to `X.prototype`).
        template_constructor.set("__call__".to_string(), JSValue::from_native_function(noop));
        template_constructor.set(
            "__construct__".to_string(),
            JSValue::from_native_function(noop),
        );
        template_constructor.set(
            "__host_has_instance__".to_string(),
            JSValue::from_native_function(html_template_element_has_instance),
        );
        template_constructor.define_property(
            "prototype".to_string(),
            Property::read_only(JSValue::from_object(Rc::clone(&template_prototype))),
        );
        engine.global_mut().borrow_mut().set(
            "HTMLTemplateElement".to_string(),
            JSValue::from_object(Rc::new(RefCell::new(template_constructor))),
        );
    }

    // `Image`: `new Image(width, height)` creates an `<img>` element (same as
    // `document.createElement('img')`). YouTube's prewarm script does
    // `new Image().src = "https://…"`.
    engine.global_mut().borrow_mut().set(
        "Image".to_string(),
        JSValue::from_native_function(image_constructor),
    );
    engine.global_mut().borrow_mut().set(
        "Audio".to_string(),
        JSValue::from_native_function(audio_constructor),
    );

    super::super::stylesheet::install(engine);

    // DOMException constructor
    engine.global_mut().borrow_mut().set(
        "DOMException".to_string(),
        JSValue::from_object(super::super::dom_exception::make_dom_exception_constructor()),
    );
    // Link DOMException.prototype -> Error.prototype so instanceof checks work.
    // We use Object.setPrototypeOf via eval since pixi_byte doesn't expose
    // the prototype chain through JSObject APIs.
    let _ = engine.eval("Object.setPrototypeOf(DOMException.prototype, Error.prototype)");

    // `ShadowRoot` interface constructor. `new ShadowRoot()` is illegal, but
    // scripts feature-detect `typeof ShadowRoot === 'function'` and check
    // `shadowRoot instanceof ShadowRoot`; the host hook matches the exposed
    // shadow-root wrapper objects (their `__orinium_is_shadow_root` marker).
    {
        // The `Node`/`DocumentFragment` interfaces are built later in this
        // function, so the prototype chain is completed once they exist.
        let shadow_prototype = Rc::new(RefCell::new(JSObject::new()));
        shadow_prototype.borrow_mut().define_property(
            "adoptedStyleSheets".into(),
            accessor_property(get_adopted_style_sheets, set_adopted_style_sheets),
        );
        let mut shadow_constructor = JSObject::new();
        // `__call__` makes `typeof ShadowRoot` report "function".
        shadow_constructor.set(
            "__call__".to_string(),
            JSValue::from_native_function(shadow_root_construct_error),
        );
        shadow_constructor.set(
            "__construct__".to_string(),
            JSValue::from_native_function(shadow_root_construct_error),
        );
        shadow_constructor.define_property(
            "prototype".to_string(),
            Property::read_only(JSValue::from_object(Rc::clone(&shadow_prototype))),
        );
        shadow_constructor.set(
            "__host_has_instance__".to_string(),
            JSValue::from_native_function(shadow_root_has_instance),
        );
        // Mark the interface prototype so exposed wrappers can be recognized.
        shadow_prototype.borrow_mut().set(
            "__orinium_shadow_root_interface".to_string(),
            JSValue::from_bool(true),
        );
        engine.global_mut().borrow_mut().set(
            "ShadowRoot".to_string(),
            JSValue::from_object(Rc::new(RefCell::new(shadow_constructor))),
        );
        // Exposed shadow-root wrappers chain this interface prototype so
        // `instanceof ShadowRoot` and feature detection see the full chain.
        let _ = with_host_mut(engine.vm(), |host| {
            host.shadow_root_prototype = Some(shadow_prototype);
        });
    }

    // `HTMLSlotElement` interface. `new HTMLSlotElement()` is illegal, but
    // scripts feature-detect `typeof HTMLSlotElement === 'function'` and
    // check `slot instanceof HTMLSlotElement`; the host hook matches the
    // exposed `<slot>` wrapper objects. `<slot>` elements also get a live
    // `name` property reflecting the `name` content attribute.
    {
        let slot_prototype = Rc::new(RefCell::new(JSObject::with_prototype(Some(
            with_host(engine.vm(), |host| Rc::clone(&host.element_prototype))
                .expect("element_prototype must be set"),
        ))));
        slot_prototype.borrow_mut().define_property(
            "name".to_string(),
            configurable_accessor_property(get_slot_name, set_slot_name),
        );
        slot_prototype.borrow_mut().define_property(
            "assignedNodes".to_string(),
            read_only_accessor_property(slot_assigned_nodes),
        );
        slot_prototype.borrow_mut().define_property(
            "assignedElements".to_string(),
            read_only_accessor_property(slot_assigned_elements),
        );
        let mut slot_constructor = JSObject::new();
        slot_constructor.set(
            "__call__".to_string(),
            JSValue::from_native_function(slot_construct_error),
        );
        slot_constructor.set(
            "__construct__".to_string(),
            JSValue::from_native_function(slot_construct_error),
        );
        slot_constructor.define_property(
            "prototype".to_string(),
            Property::read_only(JSValue::from_object(Rc::clone(&slot_prototype))),
        );
        slot_constructor.set(
            "__host_has_instance__".to_string(),
            JSValue::from_native_function(slot_has_instance),
        );
        engine.global_mut().borrow_mut().set(
            "HTMLSlotElement".to_string(),
            JSValue::from_object(Rc::new(RefCell::new(slot_constructor))),
        );
        let _ = with_host_mut(engine.vm(), |host| {
            host.slot_prototype = Some(slot_prototype);
        });
    }

    // Miscellaneous DOM interface constructors. Polymer and the
    // webcomponents polyfills feature-detect these as `typeof X === 'function'`
    // / `instanceof` before using them; missing ones make large chunks of
    // kevlar_base.js throw and get swallowed by `_._DumpException`, which
    // then never reaches `_.nb`/`customElements.define`.
    // Each constructor gets a prototype chaining to the element prototype
    // (matching the naked `Element`/`HTMLElement` exposure above) so
    // `SVGElement.prototype` etc. resolve.
    if let Some(element_prototype) =
        with_host(engine.vm(), |host| Rc::clone(&host.element_prototype))
    {
        for (name, _tag) in [
            ("SVGElement", "svg"),
            ("SVGAElement", "a"),
            ("SVGSVGElement", "svg"),
            ("SVGGraphicsElement", "svg"),
            ("SVGPathElement", "path"),
            ("SVGUseElement", "use"),
            ("SVGTextElement", "text"),
            ("SVGImageElement", "svg"),
            ("SVGRectElement", "rect"),
            ("SVGCircleElement", "circle"),
            ("SVGEllipseElement", "ellipse"),
            ("SVGLineElement", "line"),
            ("SVGPolygonElement", "polygon"),
            ("SVGPolylineElement", "polyline"),
            ("SVGDefsElement", "defs"),
            ("SVGLinearGradientElement", "linearGradient"),
            ("SVGRadialGradientElement", "radialGradient"),
            ("SVGStopElement", "stop"),
            ("SVGFilterElement", "filter"),
            ("SVGTextPathElement", "textPath"),
        ] {
            let prototype = JSObject::with_prototype(Some(Rc::clone(&element_prototype)));
            let prototype = Rc::new(RefCell::new(prototype));
            let mut constructor = JSObject::new();
            // `__call__` makes `typeof X` report "function" and `__construct__`
            // makes `new X(...)` work (returning an instance linked to `X.prototype`).
            constructor.set("__call__".to_string(), JSValue::from_native_function(noop));
            constructor.set(
                "__construct__".to_string(),
                JSValue::from_native_function(noop),
            );
            constructor.define_property(
                "prototype".to_string(),
                Property::read_only(JSValue::from_object(Rc::clone(&prototype))),
            );
            engine.global_mut().borrow_mut().set(
                name.to_string(),
                JSValue::from_object(Rc::new(RefCell::new(constructor))),
            );
        }
        for name in [
            "HTMLDocument",
            "HTMLUnknownElement",
            "HTMLLinkElement",
            "HTMLStyleElement",
            "HTMLScriptElement",
            "HTMLHeadElement",
            "HTMLBodyElement",
            "HTMLDivElement",
            "HTMLSpanElement",
            "HTMLParagraphElement",
            "HTMLAnchorElement",
            "HTMLButtonElement",
            "HTMLInputElement",
            "HTMLFormElement",
            "HTMLUListElement",
            "HTMLLIElement",
            "HTMLHRElement",
            "HTMLBRElement",
            "HTMLHeadingElement",
            "HTMLVideoElement",
            "HTMLAudioElement",
            "HTMLMediaElement",
            "HTMLCanvasElement",
            "HTMLSourceElement",
            "HTMLMetaElement",
            "HTMLLabelElement",
            "HTMLSelectElement",
            "HTMLTextAreaElement",
            "HTMLOptionElement",
            "HTMLImageElement",
            "HtmlElement",
            "HTMLPictureElement",
            "HTMLEmbedElement",
            "HTMLObjectElement",
            "HTMLTrackElement",
            "HTMLTableElement",
            "HTMLTableRowElement",
            "HTMLTableCellElement",
            "HTMLTableSectionElement",
            "HTMLModElement",
            "HTMLHRElement",
        ] {
            let prototype = JSObject::with_prototype(Some(Rc::clone(&element_prototype)));
            let prototype = Rc::new(RefCell::new(prototype));
            let mut constructor = JSObject::new();
            // `__call__` makes `typeof X` report "function" and `__construct__`
            // makes `new X(...)` work (returning an instance linked to `X.prototype`).
            constructor.set("__call__".to_string(), JSValue::from_native_function(noop));
            constructor.set(
                "__construct__".to_string(),
                JSValue::from_native_function(noop),
            );
            constructor.define_property(
                "prototype".to_string(),
                Property::read_only(JSValue::from_object(Rc::clone(&prototype))),
            );
            engine.global_mut().borrow_mut().set(
                name.to_string(),
                JSValue::from_object(Rc::new(RefCell::new(constructor))),
            );
        }
    }

    // Node constants
    let (node_prototype, node_constructor) = make_node_interface();
    // Every DOM wrapper chains to `Node.prototype`, so linking the node
    // interface to `Object.prototype` gives elements, documents and fragments
    // the ordinary object surface (`__proto__`, `hasOwnProperty`, `toString`)
    // that real pages expect. Polyfills such as webcomponents-sd assign
    // `fragment.__proto__ = ShadowRoot.prototype`; without the `__proto__`
    // accessor that write was a plain data property and the prototype never
    // changed.
    node_prototype
        .borrow_mut()
        .set_prototype(Some(Rc::clone(&engine.vm().object_prototype)));
    {
        let mut node_obj = node_constructor.borrow_mut();
        node_obj.define_property(
            "ELEMENT_NODE".to_string(),
            Property::read_only(JSValue::from_number(1.0)),
        );
        node_obj.define_property(
            "ATTRIBUTE_NODE".to_string(),
            Property::read_only(JSValue::from_number(2.0)),
        );
        node_obj.define_property(
            "TEXT_NODE".to_string(),
            Property::read_only(JSValue::from_number(3.0)),
        );
        node_obj.define_property(
            "CDATA_SECTION_NODE".to_string(),
            Property::read_only(JSValue::from_number(4.0)),
        );
        node_obj.define_property(
            "PROCESSING_INSTRUCTION_NODE".to_string(),
            Property::read_only(JSValue::from_number(7.0)),
        );
        node_obj.define_property(
            "COMMENT_NODE".to_string(),
            Property::read_only(JSValue::from_number(8.0)),
        );
        node_obj.define_property(
            "DOCUMENT_NODE".to_string(),
            Property::read_only(JSValue::from_number(9.0)),
        );
        node_obj.define_property(
            "DOCUMENT_TYPE_NODE".to_string(),
            Property::read_only(JSValue::from_number(10.0)),
        );
        node_obj.define_property(
            "DOCUMENT_FRAGMENT_NODE".to_string(),
            Property::read_only(JSValue::from_number(11.0)),
        );
    }
    let _ = with_host_mut(engine.vm(), |host| {
        host.node_prototype = Some(Rc::clone(&node_prototype));
    });
    engine
        .global_mut()
        .borrow_mut()
        .set("Node".to_string(), JSValue::from_object(node_constructor));
    // Wire Element.prototype -> Node.prototype so element instances inherit
    // Node methods (getRootNode, contains, …).
    let _ = engine.eval("Object.setPrototypeOf(Element.prototype, Node.prototype)");

    // Character-data constructors: `Text`, `Comment`, `CDATASection`,
    // `ProcessingInstruction` and `CharacterData`, plus `Document`.
    // WebComponents polyfills read `window.Text.prototype` (via `Object.create`)
    // while feature-detecting, so each constructor carries a prototype object.
    // CharacterData sits between Text/Comment and Node in the WebIDL
    // inheritance chain, so `text instanceof CharacterData` also holds.
    let character_data_prototype = {
        let mut inner = JSObject::new();
        inner.set_prototype(Some(Rc::clone(&node_prototype)));
        Rc::new(RefCell::new(inner))
    };
    let mut text_prototype_for_host = None;
    let mut comment_prototype_for_host = None;
    for name in [
        "Text",
        "Comment",
        "CDATASection",
        "ProcessingInstruction",
        "CharacterData",
        "Document",
        "DocumentType",
    ] {
        let prototype = if name == "CharacterData" {
            Rc::clone(&character_data_prototype)
        } else {
            let mut prototype = JSObject::new();
            let parent = if matches!(
                name,
                "Text" | "Comment" | "CDATASection" | "ProcessingInstruction"
            ) {
                Rc::clone(&character_data_prototype)
            } else {
                Rc::clone(&node_prototype)
            };
            prototype.set_prototype(Some(parent));
            Rc::new(RefCell::new(prototype))
        };
        if name == "Text" {
            text_prototype_for_host = Some(Rc::clone(&prototype));
        }
        if name == "Comment" {
            comment_prototype_for_host = Some(Rc::clone(&prototype));
        }
        let mut constructor = JSObject::new();
        constructor.define_property(
            "prototype".to_string(),
            Property::read_only(JSValue::from_object(Rc::clone(&prototype))),
        );
        engine.global_mut().borrow_mut().set(
            name.to_string(),
            JSValue::from_object(Rc::new(RefCell::new(constructor))),
        );
    }
    let _ = with_host_mut(engine.vm(), |host| {
        host.text_prototype = text_prototype_for_host;
        host.comment_prototype = comment_prototype_for_host;
    });

    // DocumentFragment: instances get a dedicated prototype (chained onto
    // Node.prototype) so `fragment instanceof DocumentFragment` works and
    // `template.content`/document.createDocumentFragment results are recognized.
    let fragment_prototype = {
        let mut inner = JSObject::new();
        inner.set_prototype(Some(Rc::clone(&node_prototype)));
        super::super::parent_node::install_parent_node_methods(&mut inner);
        Rc::new(RefCell::new(inner))
    };
    {
        let mut constructor = JSObject::new();
        // `__call__` makes `typeof X` report "function" and `__construct__`
        // makes `new X(...)` work (returning an instance linked to `X.prototype`).
        constructor.set("__call__".to_string(), JSValue::from_native_function(noop));
        constructor.set(
            "__construct__".to_string(),
            JSValue::from_native_function(document_fragment_constructor),
        );
        constructor.define_property(
            "prototype".to_string(),
            Property::read_only(JSValue::from_object(Rc::clone(&fragment_prototype))),
        );
        engine.global_mut().borrow_mut().set(
            "DocumentFragment".to_string(),
            JSValue::from_object(Rc::new(RefCell::new(constructor))),
        );
    }
    let _ = with_host_mut(engine.vm(), |host| {
        host.fragment_prototype = Some(Rc::clone(&fragment_prototype));
    });
    // `ShadowRoot` inherits `DocumentFragment`, so its interface prototype now
    // chains onto the fragment prototype and through it onto `Node.prototype`.
    // That is what makes `shadowRoot.getRootNode()`, `contains()` and
    // `shadowRoot instanceof Node` work.
    if let Some(shadow_prototype) =
        with_host(engine.vm(), |host| host.shadow_root_prototype.clone()).flatten()
    {
        shadow_prototype
            .borrow_mut()
            .set_prototype(Some(Rc::clone(&fragment_prototype)));
    }
}

/// `new DocumentFragment()` returns a real detached fragment node. A bare
/// noop constructor made a plain object without a DOM id, so `appendChild`
/// and `cloneNode` silently did nothing.
pub(super) fn document_fragment_constructor(vm: &mut VM, _args: Vec<JSValue>) -> JSResult<JSValue> {
    let node = TreeNode::new(HtmlNodeType::DocumentFragment);
    Ok(expose_detached_node(vm, node).unwrap_or(JSValue::null()))
}

pub(super) fn install_collection_interfaces(engine: &mut pixi_byte::JSEngine) {
    fn illegal_constructor(_: &mut VM, _: Vec<JSValue>) -> JSResult<JSValue> {
        Err(JSError::TypeError("Illegal constructor".into()))
    }
    for name in ["NodeList", "HTMLCollection", "NamedNodeMap", "Attr"] {
        let mut prototype =
            JSObject::with_prototype(Some(Rc::clone(&engine.vm().object_prototype)));
        prototype.define_property(
            "@@toStringTag".into(),
            Property {
                enumerable: false,
                writable: false,
                ..Property::data(JSValue::from_str(name))
            },
        );
        let mut constructor = JSObject::new();
        for key in ["__call__", "__construct__"] {
            constructor.set(
                key.into(),
                JSValue::from_native_function(illegal_constructor),
            );
        }
        constructor.define_property(
            "prototype".into(),
            Property::read_only(JSValue::from_object(Rc::new(RefCell::new(prototype)))),
        );
        engine.global_mut().borrow_mut().set(
            name.into(),
            JSValue::from_object(Rc::new(RefCell::new(constructor))),
        );
    }
}

/// Defines the `Document` interface on `document`.
///
/// Shared by the top-level document and by documents produced by
/// `DOMImplementation.createDocument`, so both expose the same surface and
/// both resolve their accessors relative to their own tree.
pub(super) fn define_document_interface(document: &mut JSObject) {
    document.define_property(
        "nodeType".to_string(),
        Property::read_only(JSValue::from_number(9.0)),
    );
    document.define_property(
        "nodeName".to_string(),
        Property::read_only(JSValue::from_string("#document".to_string())),
    );
    define_node_constants(document);
    document.define_property(
        "documentElement".to_string(),
        read_only_accessor_property(get_document_element),
    );
    document.define_property(
        "childNodes".to_string(),
        read_only_accessor_property(get_document_child_nodes),
    );
    document.define_property(
        "firstChild".to_string(),
        read_only_accessor_property(get_document_first_child),
    );
    document.define_property(
        "lastChild".to_string(),
        read_only_accessor_property(get_document_last_child),
    );
    document.define_property(
        "body".to_string(),
        read_only_accessor_property(get_document_body),
    );
    document.define_property(
        "head".to_string(),
        read_only_accessor_property(get_document_head),
    );
    document.define_property(
        "activeElement".to_string(),
        read_only_accessor_property(get_active_element),
    );
    document.define_property(
        "defaultView".to_string(),
        read_only_accessor_property(get_document_default_view),
    );
    document.define_property(
        "readyState".to_string(),
        read_only_accessor_property(get_document_ready_state),
    );
    document.define_property(
        "title".to_string(),
        accessor_property(get_document_title, set_document_title),
    );
    document.define_property(
        "origin".to_string(),
        read_only_accessor_property(get_document_origin),
    );
    document.define_property(
        "domain".to_string(),
        read_only_accessor_property(get_document_domain),
    );
    document.define_property(
        "URL".to_string(),
        read_only_accessor_property(get_document_url),
    );
    document.define_property(
        "baseURI".to_string(),
        read_only_accessor_property(get_document_base_uri),
    );
    document.define_property(
        "location".to_string(),
        read_only_accessor_property(get_document_location),
    );
    document.define_property(
        "documentURI".to_string(),
        read_only_accessor_property(get_document_url),
    );
    document.define_property(
        "referrer".to_string(),
        read_only_accessor_property(get_document_referrer),
    );
    document.define_property(
        "implementation".to_string(),
        read_only_accessor_property(get_document_implementation),
    );
    document.define_property(
        "cookie".to_string(),
        accessor_property(get_document_cookie, set_document_cookie),
    );
    document.set(
        "hasFocus".to_string(),
        JSValue::from_native_function(document_has_focus),
    );
    document.set(
        "elementFromPoint".to_string(),
        JSValue::from_native_function(document_element_from_point),
    );
    document.set(
        "elementsFromPoint".to_string(),
        JSValue::from_native_function(document_elements_from_point),
    );
    document.set(
        "execCommand".to_string(),
        JSValue::from_native_function(document_exec_command),
    );
    document.set(
        "getSelection".to_string(),
        JSValue::from_native_function(document_get_selection),
    );
    document.define_property(
        "pictureInPictureElement".to_string(),
        read_only_accessor_property(get_picture_in_picture_element),
    );
    document.define_property(
        "fullscreenElement".to_string(),
        read_only_accessor_property(get_fullscreen_element),
    );
    document.define_property(
        "pictureInPictureEnabled".to_string(),
        Property::read_only(JSValue::from_bool(true)),
    );
    document.define_property(
        "fullscreenEnabled".to_string(),
        Property::read_only(JSValue::from_bool(true)),
    );
    document.set(
        "getElementById".to_string(),
        JSValue::from_native_function(get_element_by_id),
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
        "getElementsByTagName".to_string(),
        JSValue::from_native_function(document_get_elements_by_tag_name),
    );
    document.set(
        "getElementsByName".to_string(),
        JSValue::from_native_function(document_get_elements_by_name),
    );
    document.set(
        "getElementsByClassName".to_string(),
        JSValue::from_native_function(document_get_elements_by_class_name),
    );
    document.define_property(
        "forms".to_string(),
        read_only_accessor_property(get_document_forms),
    );
    document.define_property(
        "scripts".to_string(),
        read_only_accessor_property(get_document_scripts),
    );
    document.define_property(
        "currentScript".to_string(),
        read_only_accessor_property(get_document_current_script),
    );
    document.define_property(
        "adoptedStyleSheets".to_string(),
        accessor_property(get_adopted_style_sheets, set_adopted_style_sheets),
    );
    document.define_property(
        "fonts".to_string(),
        read_only_accessor_property(get_document_fonts),
    );
    document.set(
        "createElement".to_string(),
        JSValue::from_native_function(create_element),
    );
    document.set(
        "importNode".to_string(),
        JSValue::from_native_function(crate::engine::js::web_apis::dom::element::import_node),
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
        "createTextNode".to_string(),
        JSValue::from_native_function(create_text_node),
    );
    document.set(
        "createDocumentFragment".to_string(),
        JSValue::from_native_function(create_document_fragment),
    );
    document.set(
        "createComment".to_string(),
        JSValue::from_native_function(create_comment),
    );
    document.set(
        "createProcessingInstruction".to_string(),
        JSValue::from_native_function(create_processing_instruction),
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
        "addEventListener".to_string(),
        JSValue::from_native_function(add_document_event_listener),
    );
    document.set(
        "removeEventListener".to_string(),
        JSValue::from_native_function(remove_document_event_listener),
    );
    document.set(
        "dispatchEvent".to_string(),
        JSValue::from_native_function(window_dispatch_event),
    );
    document.set(
        "write".to_string(),
        JSValue::from_native_function(document_write),
    );
    document.set(
        "writeln".to_string(),
        JSValue::from_native_function(document_writeln),
    );
    document.set(
        "close".to_string(),
        JSValue::from_native_function(document_close),
    );
    // `ParentNode` mixin: `append`, `prepend`, `replaceChildren`. Shared with
    // `Element`, `DocumentFragment`, and `ShadowRoot`.
    super::super::parent_node::install_parent_node_methods(document);
}

/// Builds a `Document` interface object for a document node other than the
/// top-level one, bound to `dom_id`.
pub(super) fn make_secondary_document_object(dom_id: u64) -> Rc<RefCell<JSObject>> {
    let mut document = JSObject::new();
    define_document_interface(&mut document);
    document.set(
        "__orinium_dom_id".to_string(),
        JSValue::from_number(dom_id as f64),
    );
    Rc::new(RefCell::new(document))
}

/// A reflected super call may supply a fresh receiver. During an upgrade
/// the HTML constructor must return the node being upgraded instead.
pub(super) fn html_element_constructor_call(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let target = vm.current_new_target();
    let entry = with_host_mut(vm, |host| {
        host.element_construction_stack
            .iter_mut()
            .rev()
            .find(|(constructor, _)| constructor.strict_equals(&target))
            .map(|(_, element)| element.take())
    })
    .flatten();
    match entry {
        Some(Some(element)) => Ok(element),
        Some(None) => Err(JSError::TypeError("Element already constructed".into())),
        None => super::super::custom_elements::construct_element(
            vm,
            &target,
            args.first().unwrap_or(&JSValue::undefined()),
        ),
    }
}

/// `new ShadowRoot()` is illegal; shadow roots come from `attachShadow`.
pub(super) fn shadow_root_construct_error(_vm: &mut VM, _args: Vec<JSValue>) -> JSResult<JSValue> {
    Err(JSError::TypeError(
        "Illegal constructor: ShadowRoot cannot be constructed directly".to_string(),
    ))
}

/// `instanceof ShadowRoot` hook: matches exposed shadow-root wrappers, which
/// are document fragments carrying a `mode`. A plain `DocumentFragment` has
/// the same node type but no `mode`.
///
/// The prototype chain is honoured as well: ShadyDOM builds a fake shadow root
/// by assigning `fragment.__proto__ = ShadowRoot.prototype`, and browsers then
/// report `fragment instanceof ShadowRoot`. The polyfill's patched
/// `appendChild` relies on that (`if (this != child || !(child instanceof
/// ShadowRoot))`), so without it `shadowRoot.appendChild(dom)` with the fake
/// root as both receiver and argument is inserted into itself and raises
/// `HierarchyRequestError`.
pub(super) fn shadow_root_has_instance(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(object) = args.get(1).and_then(JSValue::as_object) else {
        return Ok(JSValue::from_bool(false));
    };
    let is_shadow_fragment = {
        let borrowed = object.borrow();
        borrowed.get("nodeType").as_number() == Some(11.0)
            && borrowed.get("mode").as_string().is_some()
    };
    if is_shadow_fragment {
        return Ok(JSValue::from_bool(true));
    }
    // Walk the prototype chain for the interface marker installed on
    // `ShadowRoot.prototype`, so fakes that borrow that prototype match too.
    let mut prototype = object.borrow().get_prototype();
    while let Some(current) = prototype {
        let borrowed = current.borrow();
        if borrowed.get("__orinium_shadow_root_interface").to_boolean() {
            return Ok(JSValue::from_bool(true));
        }
        prototype = borrowed.get_prototype();
    }
    Ok(JSValue::from_bool(false))
}

pub(super) fn html_iframe_element_has_instance(
    vm: &mut VM,
    args: Vec<JSValue>,
) -> JSResult<JSValue> {
    let Some(node) = args.get(1).and_then(|value| dom_node(vm, value)) else {
        return Ok(JSValue::from_bool(false));
    };
    let is_iframe = node.borrow().value.tag_name() == Some("iframe");
    Ok(JSValue::from_bool(is_iframe))
}

pub(super) fn html_template_element_has_instance(
    vm: &mut VM,
    args: Vec<JSValue>,
) -> JSResult<JSValue> {
    let Some(node) = args.get(1).and_then(|value| dom_node(vm, value)) else {
        return Ok(JSValue::from_bool(false));
    };
    let is_template = node.borrow().value.tag_name() == Some("template");
    Ok(JSValue::from_bool(is_template))
}
