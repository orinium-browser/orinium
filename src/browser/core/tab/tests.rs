use super::*;
use crate::test_support::parse_url as url;

#[test]
fn navigate_records_history() {
    let mut tab = Tab::default();
    tab.navigate(url("https://example.test/a"));
    tab.navigate(url("https://example.test/b"));

    assert!(tab.can_go_back());
    assert_eq!(
        tab.document_url().as_ref().map(Url::as_str),
        Some("https://example.test/b")
    );
}

#[test]
fn navigating_to_same_url_does_not_duplicate_history() {
    let mut tab = Tab::default();
    tab.navigate(url("https://example.test/a"));
    tab.navigate(url("https://example.test/a"));
    assert!(!tab.can_go_back());
}

#[test]
fn go_back_restores_previous_url() {
    let mut tab = Tab::default();
    tab.navigate(url("https://example.test/a"));
    tab.navigate(url("https://example.test/b"));

    assert!(tab.go_back());
    assert_eq!(
        tab.document_url().as_ref().map(Url::as_str),
        Some("https://example.test/a")
    );
    assert!(!tab.can_go_back());
    // No history left: going back again reports failure.
    assert!(!tab.go_back());
}

#[test]
fn reload_keeps_url_without_recording_history() {
    let mut tab = Tab::default();
    tab.navigate(url("https://example.test/a"));
    tab.reload();
    assert_eq!(
        tab.document_url().as_ref().map(Url::as_str),
        Some("https://example.test/a")
    );
    assert!(!tab.can_go_back());
}

#[test]
fn fragment_only_url_change_is_a_same_document_navigation() {
    assert!(same_document_navigation(
        Some(&url("https://example.test/a#one")),
        &url("https://example.test/a#two"),
    ));
    assert!(same_document_navigation(
        Some(&url("https://example.test/a?q=1#one")),
        &url("https://example.test/a?q=1#two"),
    ));
    assert!(same_document_navigation(
        Some(&url("https://example.test/a")),
        &url("https://example.test/a"),
    ));
    assert!(!same_document_navigation(
        Some(&url("https://example.test/a")),
        &url("https://example.test/b"),
    ));
    assert!(!same_document_navigation(
        Some(&url("https://www.example.test/a#one")),
        &url("https://example.test/a#one"),
    ));
    assert!(!same_document_navigation(
        Some(&url("https://example.test/a?q=1")),
        &url("https://example.test/a?q=2#x"),
    ));
    assert!(!same_document_navigation(
        None,
        &url("https://example.test/a#x")
    ));
}

#[test]
fn pointer_move_between_press_and_release_keeps_click_pending() {
    let mut tab = Tab::default();
    tab.navigate(url("https://example.test/a"));
    tab.on_fetch_succeeded_html("<html><body><p>click me</p></body></html>".to_string());

    // Force a relayout, wait for the background layout thread, then draw
    // again so the applied tree gets its boxes positioned.
    let mut buf = Vec::new();
    tab.draw(&mut buf, 800.0, 600.0);
    for _ in 0..500 {
        for _ in tab.tick() {}
        if tab.layout_and_info().is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    tab.draw(&mut buf, 800.0, 600.0);

    // Press on the page, move before releasing: the move must not
    // complete or cancel the in-flight press.
    tab.handle_mouse_input(400.0, 12.0, ElementState::Pressed);
    assert!(tab.has_pending_press(), "press should land on an element");

    tab.handle_pointer_move(401.0, 13.0);
    assert!(
        tab.has_pending_press(),
        "a pointer move must not cancel an in-flight press"
    );

    // The release completes the click and clears the pending press.
    tab.handle_mouse_input(401.0, 13.0, ElementState::Released);
    assert!(!tab.has_pending_press());
}

#[test]
fn tab_mouse_click_dispatches_to_hit_button_and_requests_redraw() {
    let mut tab = Tab::default();
    tab.navigate(url("https://example.test/click"));
    tab.on_fetch_succeeded_html(
        r#"<body style="margin:0"><div id="root"><button id="counter" data-count="0">Click me</button></div>
            <script>document.getElementById("root").addEventListener("click", function (event) {
                if (event.target.id !== "counter") return;
                event.target.setAttribute("data-count", String(Number(event.target.getAttribute("data-count")) + 1));
            });</script></body>"#.into(),
    );

    let mut commands = Vec::new();
    tab.draw(&mut commands, 800.0, 600.0);
    for _ in 0..500 {
        tab.tick();
        if tab.has_layout() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    tab.draw(&mut commands, 800.0, 600.0);

    let button = tab
        .webview
        .as_ref()
        .unwrap()
        .document_info()
        .unwrap()
        .dom
        .get_element_by_id("counter")
        .unwrap();
    let button_dom_id = tab
        .webview
        .as_ref()
        .unwrap()
        .document_info()
        .unwrap()
        .dom
        .find_all(|_| true)
        .iter()
        .position(|node| std::rc::Rc::ptr_eq(node, &button))
        .expect("button is in the layout DOM map") as u32;

    // Find a point inside the button and use its layout DOM id as the target.
    let point = (0..800)
        .step_by(8)
        .flat_map(|y| (0..800).step_by(8).map(move |x| (x as f32, y as f32)))
        .find(|&(x, y)| {
            crate::engine::input::hit_dom_id(&tab.hit_test(x, y)) == Some(button_dom_id)
        })
        .expect("the button is hit-testable");

    tab.handle_mouse_input(point.0, point.1, ElementState::Pressed);
    let (needs_redraw, _) = tab.handle_mouse_input(point.0, point.1, ElementState::Released);
    assert!(needs_redraw, "queued click requests a redraw");

    for _ in 0..500 {
        tab.tick();
        let count = tab
            .webview
            .as_ref()
            .unwrap()
            .document_info()
            .and_then(|info| info.dom.get_element_by_id("counter"))
            .and_then(|button| {
                button
                    .borrow()
                    .value
                    .get_attr("data-count")
                    .map(str::to_string)
            });
        if count.as_deref() == Some("1") {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    panic!("the clicked button's DOM handler did not update the count");
}

#[test]
fn clicking_in_a_padded_input_places_the_caret_and_dismisses_a_popup() {
    use crate::engine::input::hit_custom_node;
    use crate::engine::ui::input_text_types::InputTextKey;

    let mut tab = Tab::new(ColorScheme::default(), JsPolicy::Disabled);
    tab.navigate(url("https://example.test/"));
    tab.on_fetch_succeeded_html(
        r#"<body style="margin:0">
            <input style="display:block;padding-left:40px;height:30px" value="Wi">
            <select style="display:block"><option>One</option></select>
        </body>"#
            .into(),
    );
    let mut commands = Vec::new();
    tab.draw(&mut commands, 800.0, 600.0);
    for _ in 0..500 {
        tab.tick();
        if tab.has_layout() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    tab.draw(&mut commands, 800.0, 600.0);
    let input = Arc::clone(hit_custom_node(&tab.hit_test(45.0, 10.0)).unwrap());
    let select = Arc::clone(hit_custom_node(&tab.hit_test(10.0, 40.0)).unwrap());
    let popup_open = || {
        select
            .popup(&Default::default(), &Default::default())
            .is_some()
    };
    tab.handle_mouse_input(10.0, 40.0, ElementState::Pressed);
    tab.handle_mouse_input(10.0, 40.0, ElementState::Released);
    assert!(popup_open());

    // The left padding belongs to the input, before its first character.
    tab.handle_mouse_input(35.0, 10.0, ElementState::Pressed);
    tab.handle_mouse_input(35.0, 10.0, ElementState::Released);
    assert!(!popup_open());
    assert!(tab.dispatch_text_input(InputTextEvent::Key(InputTextKey::Right)));
    assert!(tab.dispatch_text_input(InputTextEvent::Insert("!".into())));
    assert_eq!(input.value().as_deref(), Some("W!i"));
}

#[test]
fn select_click_lands_on_custom_node() {
    use crate::engine::layouter::types::{InfoNode, NodeKind, TextFlowStyle, TextStyle};

    let mut tab = Tab::default();
    tab.navigate(url("https://example.test/a"));
    tab.on_fetch_succeeded_html(
        "<html><body><select id=\"sel\"><option>One</option><option>Two</option></select></body></html>"
            .to_string(),
    );

    // Force a relayout, wait for the background layout thread, then draw
    // again so the applied tree gets its boxes positioned.
    let mut buf = Vec::new();
    tab.draw(&mut buf, 800.0, 600.0);
    for _ in 0..500 {
        for _ in tab.tick() {}
        if tab.layout_and_info().is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    tab.draw(&mut buf, 800.0, 600.0);

    let (cx_base, cy_base, width, height, select_node) = {
        let (layout, info) = tab.layout_and_info().unwrap();

        // Find the select custom node in the layout tree and its box position.
        type BoxInfo<'a> = (f32, f32, f32, f32, &'a Arc<dyn CustomNode>);
        fn find_custom_box<'a>(
            layout: &'a ui_layout::LayoutNode,
            info: &'a InfoNode,
        ) -> Option<BoxInfo<'a>> {
            if let NodeKind::Custom { node, .. } = &info.kind
                && let Some(bm) = layout.layout_box.iter().next()
            {
                let (x, y, w, h) = (
                    bm.content_box.x,
                    bm.content_box.y,
                    bm.border_box.width,
                    bm.border_box.height,
                );
                return Some((x, y, w, h, node));
            }
            for (child_layout, child_info) in layout.children.iter().zip(&info.children) {
                if let Some(child_node) = child_layout.node()
                    && let Some(result) = find_custom_box(child_node, child_info)
                {
                    return Some(result);
                }
            }
            None
        }

        let Some((cx_base, cy_base, width, height, select_node)) = find_custom_box(layout, info)
        else {
            panic!("select custom node not found in layout tree");
        };
        (cx_base, cy_base, width, height, Arc::clone(select_node))
    };

    // Popup should be closed initially.
    assert!(
        select_node
            .popup(&TextStyle::default(), &TextFlowStyle::default())
            .is_none(),
        "popup should start closed"
    );

    // Click at the center of the select box to open the popup.
    let cx = cx_base + width / 2.0;
    let cy = cy_base + height / 2.0;
    tab.handle_mouse_input(cx, cy, ElementState::Pressed);
    assert!(
        tab.has_pending_press(),
        "press should land on the select element"
    );
    tab.handle_mouse_input(cx, cy, ElementState::Released);
    assert!(!tab.has_pending_press());

    // Popup should be open after clicking the select box.
    assert!(
        select_node
            .popup(&TextStyle::default(), &TextFlowStyle::default())
            .is_some(),
        "popup should be open after clicking select box"
    );

    // Popup should be open after clicking the select box.
    assert!(
        select_node
            .popup(&TextStyle::default(), &TextFlowStyle::default())
            .is_some(),
        "popup should be open after clicking select box"
    );

    // Clicking on the select box again should toggle the popup closed.
    tab.handle_mouse_input(cx, cy, ElementState::Pressed);
    assert!(tab.has_pending_press());
    tab.handle_mouse_input(cx, cy, ElementState::Released);
    assert!(!tab.has_pending_press());
    assert!(
        select_node
            .popup(&TextStyle::default(), &TextFlowStyle::default())
            .is_none(),
        "popup should close when clicking select box again (toggle)"
    );
}

#[test]
fn cross_origin_fetch_requires_matching_cors_header() {
    let tab = Tab::default();
    let web_origin = Origin::from_url_string("https://example.test/index.html");
    let permissions = Permissions::content_for_str("https://example.test/index.html");
    let url = Url::parse("https://other.test/data.json").unwrap();

    assert!(!tab.may_read_fetch_response(&web_origin, permissions, &url, &[]));

    let wildcard = vec![("Access-Control-Allow-Origin".to_string(), "*".to_string())];
    assert!(tab.may_read_fetch_response(&web_origin, permissions, &url, &wildcard));

    let matching = vec![(
        "Access-Control-Allow-Origin".to_string(),
        "https://example.test".to_string(),
    )];
    assert!(tab.may_read_fetch_response(&web_origin, permissions, &url, &matching));

    let other = vec![(
        "Access-Control-Allow-Origin".to_string(),
        "https://other.test".to_string(),
    )];
    assert!(!tab.may_read_fetch_response(&web_origin, permissions, &url, &other));
}

#[test]
fn same_origin_fetch_is_readable_without_cors_header() {
    let tab = Tab::default();
    let web_origin = Origin::from_url_string("https://example.test/");
    let permissions = Permissions::content_for_str("https://example.test/");
    let url = Url::parse("https://example.test:443/api").unwrap();
    assert!(tab.may_read_fetch_response(&web_origin, permissions, &url, &[]));
}

#[test]
fn internal_page_reads_any_response_without_cors() {
    let tab = Tab::default();
    let internal = Origin::internal();
    let url = Url::parse("https://other.test/api").unwrap();
    assert!(tab.may_read_fetch_response(&internal, Permissions::chrome(), &url, &[]));
}

#[test]
fn data_page_cannot_read_internal_scheme_responses() {
    let tab = Tab::default();
    let data_origin = Origin::from_url(&Url::parse("data:text/html,test").unwrap());
    let permissions = Permissions::content_for_str("data:text/html,test");
    let resource_url = Url::parse("resource:///devtools/index.html").unwrap();
    assert!(!tab.may_read_fetch_response(&data_origin, permissions, &resource_url, &[]));
    let file_url = Url::parse("file:///etc/passwd").unwrap();
    assert!(!tab.may_read_fetch_response(&data_origin, permissions, &file_url, &[]));
}

#[test]
fn opaque_origin_cannot_read_internal_scheme_responses() {
    let tab = Tab::default();
    let opaque = Origin::opaque();
    let resource_url = Url::parse("resource:///devtools/index.html").unwrap();
    assert!(!tab.may_read_fetch_response(&opaque, Permissions::none(), &resource_url, &[]));
    let file_url = Url::parse("file:///etc/passwd").unwrap();
    assert!(!tab.may_read_fetch_response(&opaque, Permissions::none(), &file_url, &[]));
}

#[test]
fn web_page_reads_internal_scheme_responses_without_cors() {
    // The resource loader refuses to serve internal schemes to web origins,
    // so such responses never reach this check in practice.
    let tab = Tab::default();
    let web_origin = Origin::from_url_string("https://example.test/");
    let permissions = Permissions::content_for_str("https://example.test/");
    let url = Url::parse("data:text/plain,hello").unwrap();
    assert!(tab.may_read_fetch_response(&web_origin, permissions, &url, &[]));
}

#[test]
fn blob_url_fetch_is_readable_only_by_creating_origin() {
    let tab = Tab::default();
    let same = Origin::from_url_string("https://example.test/");
    let other = Origin::from_url_string("https://other.test/");
    let permissions = Permissions::content_for_str("https://example.test/");
    let url = Url::parse("blob:https://example.test/00000000-0000-4000-8000-000000000000").unwrap();
    assert!(tab.may_read_fetch_response(&same, permissions, &url, &[]));
    assert!(!tab.may_read_fetch_response(&other, permissions, &url, &[]));

    let opaque_url = Url::parse("blob:null/00000000-0000-4000-8000-000000000000").unwrap();
    assert!(tab.may_read_fetch_response(&Origin::opaque(), Permissions::none(), &opaque_url, &[]));
    assert!(!tab.may_read_fetch_response(&same, permissions, &opaque_url, &[]));
}

#[test]
fn privileged_tab_holds_chrome_permissions() {
    let mut tab = Tab::default();
    tab.set_privileged(true);
    tab.navigate("resource:///devtools/index.html".parse().unwrap());
    assert_eq!(tab.root_permissions(), Permissions::chrome());
    assert!(tab.root_origin().is_internal());
}

#[test]
fn ordinary_resource_page_gets_no_chrome_permissions() {
    let mut tab = Tab::default();
    tab.navigate("resource:///test/index.html".parse().unwrap());
    let permissions = tab.root_permissions();
    assert!(!permissions.is_chrome());
    assert!(!permissions.file);
    assert!(permissions.resource);
    assert!(!tab.root_origin().is_internal());
}

#[test]
fn navigating_bumps_document_generation() {
    // The generation a fetch is tagged with must change on every
    // navigation, so results from a previous document are detectable.
    let mut tab = Tab::default();
    let before = tab.document_generation();
    tab.navigate("resource:///test/a.html".parse().unwrap());
    assert_eq!(tab.document_generation(), before + 1);
    tab.navigate("resource:///test/b.html".parse().unwrap());
    assert_eq!(tab.document_generation(), before + 2);
}

#[test]
fn navigation_reuses_the_same_text_measurer() {
    // A tab shares one measurer across its web views so the shaping cache
    // survives navigation. Skip when no system font is available, since
    // then there is nothing to share.
    let mut tab = Tab::default();
    tab.navigate("resource:///test/a.html".parse().unwrap());
    let Some(first) = tab.text_measurer.clone() else {
        return;
    };
    tab.navigate("resource:///test/b.html".parse().unwrap());
    let Some(second) = tab.text_measurer.clone() else {
        panic!("the measurer must outlive a navigation");
    };
    assert!(Arc::ptr_eq(&first, &second));
    // The live web view must be using the shared instance, not its own.
    assert!(Arc::ptr_eq(
        &first,
        tab.webview.as_ref().unwrap().text_measurer().unwrap()
    ));
}

#[test]
fn headers_allow_cors_requires_exact_origin_value() {
    let initiator = Origin::from_url_string("https://example.test/");
    assert!(headers_allow_cors(
        &[("Access-Control-Allow-Origin".to_string(), "*".to_string())],
        &initiator
    ));
    assert!(headers_allow_cors(
        &[(
            "ACCEss-cOntRoL-aLLow-orIgIn".to_string(),
            "https://example.test".to_string()
        )],
        &initiator
    ));
    assert!(!headers_allow_cors(
        &[(
            "Access-Control-Allow-Origin".to_string(),
            "https://other.test".to_string()
        )],
        &initiator
    ));
}

#[test]
fn scheme_capabilities_do_not_bypass_cors() {
    // Every scheme capability present, but not privileged: a cross-origin
    // response is still unreadable without CORS.
    let tab = Tab::default();
    let initiator = Origin::from_url_string("https://a.test/");
    let permissions = Permissions {
        network: true,
        resource: true,
        file: true,
        privileged: false,
    };
    let url = Url::parse("https://b.test/x").unwrap();

    assert!(!tab.may_read_fetch_response(&initiator, permissions, &url, &[]));
    assert!(tab.may_read_fetch_response(
        &initiator,
        permissions,
        &url,
        &[(
            "Access-Control-Allow-Origin".to_string(),
            "https://a.test".to_string()
        )],
    ));
}

#[test]
fn privilege_is_the_only_cors_bypass() {
    let tab = Tab::default();
    let initiator = Origin::from_url_string("https://a.test/");
    let url = Url::parse("https://b.test/x").unwrap();

    let privileged = Permissions {
        network: true,
        resource: true,
        file: true,
        privileged: true,
    };
    assert!(tab.may_read_fetch_response(&initiator, privileged, &url, &[]));

    let unprivileged = Permissions {
        privileged: false,
        ..privileged
    };
    assert!(!tab.may_read_fetch_response(&initiator, unprivileged, &url, &[]));
}

#[test]
fn cors_headers_do_not_grant_local_file_read() {
    // A response header can never establish access to a non-http scheme.
    let tab = Tab::default();
    let initiator = Origin::from_url_string("https://a.test/");
    let permissions = Permissions::content_for_str("https://a.test/");
    let url = Url::parse("file:///etc/passwd").unwrap();

    assert!(!tab.may_read_fetch_response(
        &initiator,
        permissions,
        &url,
        &[("Access-Control-Allow-Origin".to_string(), "*".to_string())],
    ));
}
