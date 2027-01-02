use super::css_imports::{css_import_url, split_css_imports};
use super::document_parse::parse_html;
use super::geometry::{collect_js_layout_metrics, computed_style_declarations};
use super::layout::{
    apply_fragment_scroll, apply_scroll_offsets, capture_scroll_offsets, fragment_layout_is_ready,
    percent_decode_fragment,
};
use super::resources::collect_css_image_sources;
use super::*;
use crate::engine::js::JsLayoutMetrics;
use crate::engine::layouter::types::{ContainerRole, ContainerStyle};
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use ui_layout::{Length, LengthOrAuto};

/// Drives `tick()` until `done` holds, or panics after a timeout.
///
/// JS runs on a background thread, so effects (DOM commits, relayouts) are
/// observed a few ticks after the task that produced them was sent.
fn pump_until(webview: &mut WebView, mut done: impl FnMut(&mut WebView) -> bool, why: &str) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !done(webview) {
        assert!(Instant::now() < deadline, "timed out waiting for {why}");
        webview.tick();
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Drives `tick()` collecting tasks until `done` accepts one, then returns it.
fn pump_for_task(
    webview: &mut WebView,
    mut done: impl FnMut(&WebViewTask) -> bool,
    why: &str,
) -> WebViewTask {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let tasks = webview.tick();
        if let Some(task) = tasks.into_iter().find(&mut done) {
            return task;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {why}");
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn find_json_by_attribute<'a>(value: &'a Value, name: &str, wanted: &str) -> Option<&'a Value> {
    if value
        .get("attributes")
        .and_then(Value::as_array)
        .is_some_and(|attrs| {
            attrs
                .iter()
                .any(|attr| attr[0] == *name && attr[1] == *wanted)
        })
    {
        return Some(value);
    }
    value
        .get("children")
        .and_then(Value::as_array)
        .and_then(|children| {
            children
                .iter()
                .find_map(|child| find_json_by_attribute(child, name, wanted))
        })
}

fn styles_webview() -> WebView {
    let mut webview = WebView::default();
    // The Init phase injects the user-agent stylesheet into resolved_styles.
    webview.tick();
    webview.on_html_fetched(
        r#"<html><head><style>
                    p { color: red; }
                    .box { color: blue; }
               </style></head>
               <body><p id="t" class="box" style="margin-top: 7px">x</p></body></html>"#
            .to_string(),
        Url::parse("https://example.test/").unwrap(),
    );
    // Resolve the inline <style> block and rebuild snapshot + layout inputs.
    webview.rebuild_styles_and_layout();
    webview
}

fn box_model_webview() -> WebView {
    let mut webview = WebView::default();
    webview.tick();
    webview.on_html_fetched(
        r#"<html><head><style>
                    #box {
                        width: 100px;
                        height: 50px;
                        padding: 10px;
                        border: 2px solid red;
                        margin-top: 7px;
                    }
               </style></head>
               <body><div id="box">x</div></body></html>"#
            .to_string(),
        Url::parse("https://example.test/box").unwrap(),
    );
    webview.rebuild_styles_and_layout();
    // The heavy tree build runs on the background thread; wait for it.
    pump_until(
        &mut webview,
        |webview| webview.layout.layout_and_info.is_some(),
        "the first background layout build",
    );
    webview
}

fn dom_id_for_attribute(webview: &mut WebView, name: &str, wanted: &str) -> u64 {
    let document = webview.inspect("getDocument", "{}").expect("document");
    find_json_by_attribute(&document, name, wanted).map_or_else(
        || panic!("no element with {name}={wanted}"),
        |node| node["id"].as_u64().unwrap(),
    )
}

#[test]
fn img_uses_intrinsic_ratio_after_the_first_layout() {
    let mut webview = WebView::default();
    webview.tick();
    webview.layout.viewport = (800.0, 600.0);
    webview.on_html_fetched(
        r#"<img id="photo" src="photo.png" width="120">
               <img id="fallback" src="photo.png" width="120" style="aspect-ratio:auto 1 / 1">"#
            .to_string(),
        Url::parse("https://example.test/").unwrap(),
    );
    webview.rebuild_styles_and_layout();
    pump_until(
        &mut webview,
        |wv| wv.layout.layout_and_info.is_some() && !wv.layout.layout_pending,
        "the placeholder layout",
    );
    let fallback = dom_id_for_attribute(&mut webview, "id", "fallback");
    let params = format!(r#"{{"domId":{fallback}}}"#);
    let model = webview.inspect("getBoxModel", &params).unwrap();
    assert_eq!(model["model"]["content"], json!([120.0, 120.0]));

    let mut png = std::io::Cursor::new(Vec::new());
    image::RgbaImage::new(4, 3)
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    webview
        .on_image_fetched("photo.png".into(), png.get_ref())
        .unwrap();
    pump_until(
        &mut webview,
        |wv| wv.resources.images.contains_key("photo.png") && !wv.layout.layout_pending,
        "the decoded image layout",
    );

    let model = webview.inspect("getBoxModel", &params).unwrap();
    assert_eq!(model["model"]["content"], json!([120.0, 90.0]));
    let id = dom_id_for_attribute(&mut webview, "id", "photo");
    let model = webview
        .inspect("getBoxModel", &format!(r#"{{"domId":{id}}}"#))
        .unwrap();
    assert_eq!(model["model"]["content"], json!([120.0, 90.0]));
}

#[test]
fn computed_image_style_keeps_the_declared_ratio_and_inherited_position() {
    let mut webview = WebView::default();
    webview.tick();
    webview.layout.viewport = (800.0, 600.0);
    webview.on_html_fetched(
        r#"<div style="object-position:right 10px bottom 5%;object-fit:none">
                 <img style="width:120px;aspect-ratio:auto 4/3;object-fit:cover">
               </div>"#
            .to_string(),
        Url::parse("https://example.test/").unwrap(),
    );
    webview.rebuild_styles_and_layout();
    pump_until(
        &mut webview,
        |wv| wv.layout.layout_and_info.is_some() && !wv.layout.layout_pending,
        "the image layout",
    );
    let (layout, info) = webview.layout_and_info().unwrap();
    fn find_image(layout: &LayoutNode, info: &InfoNode) -> Option<Vec<(String, String)>> {
        if matches!(info.kind, NodeKind::Custom { .. }) {
            return Some(computed_style_declarations(layout, info));
        }
        layout
            .children
            .iter()
            .zip(&info.children)
            .find_map(|(child, info)| find_image(child.node()?, info))
    }
    let properties: HashMap<_, _> = find_image(layout, info).unwrap().into_iter().collect();
    assert_eq!(properties["aspect-ratio"], "auto 4 / 3");
    assert_eq!(properties["object-fit"], "cover");
    assert_eq!(properties["object-position"], "calc(100% - 10px) 95%");
}

#[test]
fn box_model_reports_rings_from_laid_out_geometry() {
    let mut webview = box_model_webview();
    let dom_id = dom_id_for_attribute(&mut webview, "id", "box");
    let params = format!(r#"{{"domId":{dom_id}}}"#);

    let model = webview.inspect("getBoxModel", &params).expect("box model")["model"].clone();

    // Declared margins come through as text, auto stays readable.
    assert_eq!(model["margin"][0], "7");
    assert_eq!(
        model["padding"],
        json!([10.0, 10.0, 10.0, 10.0]),
        "padding ring derives from padding vs content boxes"
    );
    assert_eq!(model["border"], json!([2.0, 2.0, 2.0, 2.0]));
    // Default box-sizing is content-box: content keeps the declared size.
    assert_eq!(model["content"], json!([100.0, 50.0]));
    assert_eq!(model["size"], json!([124.0, 74.0]));

    let info = webview
        .inspect("getLayoutInfo", &params)
        .expect("layout info")["info"]
        .clone();
    assert_eq!(info["width"], "100");
    assert_eq!(info["height"], "50");
    assert_eq!(info["scroll"], json!([0.0, 0.0]));
}

#[test]
fn devtools_positions_match_rendered_inline_buttons() {
    let mut webview = WebView::default();
    webview.tick();
    webview.layout.viewport = (720.0, 2200.0);
    webview.on_html_fetched(
        r#"<html><head><style>
                body { margin: 0; padding: 32px; }
                section { border: 1px solid; padding: 22px; }
                .grid { display: grid; grid-template-columns: 297px 297px; gap: 16px; }
                .card { border: 1px solid; padding: 16px; }
                button { margin: 3px; padding: 8px 13px; border: 1px solid; }
            </style></head><body><section><div class="grid">
                <div class="card"><button id="first">Toggle</button><div>first</div></div>
                <div class="card"><button id="second">Toggle</button><div>second</div></div>
            </div></section></body></html>"#
            .to_string(),
        Url::parse("https://example.test/").unwrap(),
    );
    webview.rebuild_styles_and_layout();
    pump_until(
        &mut webview,
        |webview| webview.layout.layout_and_info.is_some(),
        "the inline button layout",
    );
    webview.relayout((720.0, 2200.0));

    let first = dom_id_for_attribute(&mut webview, "id", "first");
    let second = dom_id_for_attribute(&mut webview, "id", "second");
    let position = |webview: &mut WebView, dom_id| {
        webview
            .inspect("getBoxModel", &format!(r#"{{"domId":{dom_id}}}"#))
            .expect("box model")["model"]["position"]
            .clone()
    };

    let (layout, info) = webview.layout_and_info().expect("positioned layout");
    let mut commands = Vec::new();
    crate::engine::renderer_model::generate_draw_commands(
        &mut commands,
        layout,
        info,
        (720.0, 2200.0),
    );
    let mut transforms = vec![crate::engine::renderer_model::AffineTransform::identity()];
    let mut toggle_text_x = Vec::new();
    for command in commands {
        match command {
            crate::engine::renderer_model::DrawCommand::PushTransform { transform } => {
                let composed = transforms.last().unwrap().then(&transform);
                transforms.push(composed);
            }
            crate::engine::renderer_model::DrawCommand::PopTransform => {
                transforms.pop().expect("balanced transform stack");
            }
            crate::engine::renderer_model::DrawCommand::DrawText { x, text, .. }
                if text.as_str() == "Toggle" =>
            {
                toggle_text_x.push(transforms.last().unwrap().apply(x, 0.0).0);
            }
            _ => {}
        }
    }

    assert_eq!(position(&mut webview, first)[0], 75.0);
    assert_eq!(position(&mut webview, second)[0], 388.0);
    assert_eq!(&toggle_text_x[..2], &[89.0, 402.0]);
}

#[test]
fn box_model_rejects_ids_outside_the_current_layout() {
    let mut webview = box_model_webview();
    let error = webview
        .inspect("getBoxModel", r#"{"domId":99999}"#)
        .expect_err("unknown id must fail");
    assert!(error.contains("unknown domId"), "unexpected error: {error}");
}

#[test]
fn applied_layout_results_are_positioned_before_any_draw() {
    // Regression: background layout results replaced the tree unpositioned
    // (geometry was only computed during draws), so a click landing between
    // an application and the next redraw hit-tested against boxes without
    // geometry and found nothing.
    let webview = box_model_webview();
    let (layout, info) = webview.layout_and_info().expect("layout applied");

    let path = crate::engine::input::hit_test(layout, info, 50.0, 25.0);
    assert!(
        crate::engine::input::hit_dom_id(&path).is_some(),
        "boxes must carry geometry as soon as a background result lands"
    );
}

#[test]
fn matched_rules_report_winners_overrides_and_inline_styles() {
    let mut webview = styles_webview();

    let document = webview.inspect("getDocument", "{}").expect("document");
    let paragraph = find_json_by_attribute(&document, "id", "t").expect("<p id=t>");
    let dom_id = paragraph["id"].as_u64().unwrap();

    let rules = webview
        .inspect("getMatchedRules", &format!(r#"{{"domId":{dom_id}}}"#))
        .expect("matched rules");
    let rules = rules["rules"].as_array().unwrap();

    let inline = rules
        .iter()
        .find(|rule| rule["inline"] == Value::Bool(true))
        .expect("inline entry");
    assert_eq!(inline["selector"], "element.style");
    assert_eq!(inline["declarations"][0]["name"], "margin-top");
    assert_eq!(inline["declarations"][0]["value"], "7px");
    assert_eq!(inline["declarations"][0]["applied"], true);

    let class_rule = rules
        .iter()
        .find(|rule| rule["selector"] == ".box")
        .expect(".box rule");
    assert_eq!(class_rule["origin"], "author");
    assert_eq!(class_rule["declarations"][0]["applied"], true);

    // The user-agent sheet also styles `p`; pick the author rule and
    // check its color declaration specifically.
    let tag_rule = rules
        .iter()
        .find(|rule| rule["selector"] == "p" && rule["origin"] == "author")
        .expect("author p rule");
    let color = tag_rule["declarations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|declaration| declaration["name"] == "color")
        .unwrap();
    assert_eq!(color["applied"], false, ".box must override the p color");

    // User-agent rules participate in the report too.
    assert!(
        rules.iter().any(|rule| rule["origin"] == "user-agent"),
        "user-agent origin rules must be reported"
    );
}

#[test]
fn computed_style_lists_winning_declarations_sorted_by_name() {
    let mut webview = styles_webview();

    let document = webview.inspect("getDocument", "{}").expect("document");
    let paragraph = find_json_by_attribute(&document, "id", "t").expect("<p id=t>");
    let dom_id = paragraph["id"].as_u64().unwrap();

    let computed = webview
        .inspect("getComputedStyle", &format!(r#"{{"domId":{dom_id}}}"#))
        .expect("computed style");
    let properties = computed["properties"].as_array().unwrap();

    let names: Vec<&str> = properties
        .iter()
        .map(|property| property["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, {
        let mut sorted = names.clone();
        sorted.sort();
        sorted
    });

    let winner = |name: &str| {
        properties
            .iter()
            .find(|property| property["name"] == *name)
            .map(|property| property["value"].as_str().unwrap().to_string())
    };
    assert_eq!(winner("color").as_deref(), Some("blue"));
    assert_eq!(winner("margin-top").as_deref(), Some("7px"));
}

#[test]
fn collects_background_images_without_treating_fonts_as_page_images() {
    let stylesheet = CssParser::new(
        r#"
            @font-face { src: url("/fonts/scratch.woff2"); }
            .logo { background: white url('/images/logo.svg') no-repeat center; }
            .hero { background-image: url("../images/hero.png"); }
            "#,
    )
    .parse_lossy();
    let sources = collect_css_image_sources(&stylesheet);
    assert_eq!(
        sources,
        vec![
            "/images/logo.svg".to_string(),
            "../images/hero.png".to_string()
        ]
    );
}

fn scrollable_info(dom_id: Option<NodeId>, scroll_y: bool, offset_y: f32) -> InfoNode {
    InfoNode {
        kind: NodeKind::Container {
            scroll_x: false,
            scroll_y,
            scroll_offset_x: 0.0,
            scroll_offset_y: offset_y,
            style: ContainerStyle::default(),
            role: ContainerRole::Normal,
        },
        children: Vec::new(),
        dom_id,
    }
}

fn scroll_offsets(info: &InfoNode) -> (f32, f32) {
    info.kind.scroll_offsets()
}

fn set_root_scroll_offset(info: &mut InfoNode, offset: f32) {
    match &mut info.kind {
        NodeKind::Container {
            scroll_offset_y, ..
        }
        | NodeKind::Custom {
            scroll_offset_y, ..
        } => *scroll_offset_y = offset,
        _ => panic!("expected a container root"),
    }
}

fn root_scroll_offset(info: &InfoNode) -> Option<f32> {
    match &info.kind {
        NodeKind::Container {
            scroll_offset_y, ..
        }
        | NodeKind::Custom {
            scroll_offset_y, ..
        } => Some(*scroll_offset_y),
        _ => None,
    }
}

fn find_scrollable_offset(info: &InfoNode) -> Option<f32> {
    if let NodeKind::Container {
        scroll_y: true,
        scroll_offset_y,
        ..
    } = &info.kind
    {
        return Some(*scroll_offset_y);
    }
    info.children.iter().find_map(find_scrollable_offset)
}

/// Total vertical page scroll: the root plus every scrollable container on
/// the page (typically the `body`, which carries the page scroll).
fn page_scroll_total(info: &InfoNode) -> f32 {
    fn sum_scrollable(info: &InfoNode, acc: &mut f32) {
        if let NodeKind::Container {
            scroll_y: true,
            scroll_offset_y,
            ..
        }
        | NodeKind::Custom {
            scroll_y: true,
            scroll_offset_y,
            ..
        } = &info.kind
        {
            *acc += *scroll_offset_y;
        }
        for child in &info.children {
            sum_scrollable(child, acc);
        }
    }
    let mut nested = 0.0;
    sum_scrollable(info, &mut nested);
    info.kind.scroll_offsets().1 + nested
}

fn set_first_scrollable_offset(info: &mut InfoNode, offset: f32) -> bool {
    if let NodeKind::Container {
        scroll_y: true,
        scroll_offset_y,
        ..
    } = &mut info.kind
    {
        *scroll_offset_y = offset;
        return true;
    }
    info.children
        .iter_mut()
        .any(|c| set_first_scrollable_offset(c, offset))
}

fn layout_box(y: f32, height: f32, children_height: f32) -> ui_layout::LayoutBox {
    let rect = |y, height| ui_layout::Rect {
        x: 0.0,
        y,
        width: 800.0,
        height,
    };
    ui_layout::LayoutBox::BlockBox(ui_layout::BoxModel {
        sticky_edges: None,
        border_box: rect(y, height),
        padding_box: rect(y, height),
        content_box: rect(y, height),
        children_box: rect(y, children_height),
    })
}

#[test]
fn dom_layout_metrics_follow_box_geometry_and_scroll_offsets() {
    let mut parser = HtmlParser::new(r#"<div id="target"></div>"#);
    let dom = Rc::new(parser.parse());
    let target = dom.get_element_by_id("target").unwrap();
    let dom_refs = vec![Rc::downgrade(&target)];

    let mut child = LayoutNode::new(ui_layout::Style::default());
    child.layout_box = ui_layout::LayoutBox::BlockBox(ui_layout::BoxModel {
        sticky_edges: None,
        border_box: ui_layout::Rect {
            x: 30.0,
            y: 40.0,
            width: 120.0,
            height: 80.0,
        },
        padding_box: ui_layout::Rect {
            x: 32.0,
            y: 42.0,
            width: 116.0,
            height: 76.0,
        },
        content_box: ui_layout::Rect {
            x: 36.0,
            y: 46.0,
            width: 108.0,
            height: 68.0,
        },
        children_box: ui_layout::Rect::default(),
    });
    let mut root = LayoutNode::with_children(ui_layout::Style::default(), [child]);
    root.layout_box = ui_layout::LayoutBox::BlockBox(ui_layout::BoxModel {
        sticky_edges: None,
        border_box: ui_layout::Rect {
            width: 800.0,
            height: 600.0,
            ..Default::default()
        },
        padding_box: ui_layout::Rect {
            width: 800.0,
            height: 600.0,
            ..Default::default()
        },
        content_box: ui_layout::Rect {
            x: 10.0,
            y: 20.0,
            width: 780.0,
            height: 580.0,
        },
        children_box: ui_layout::Rect::default(),
    });

    let mut root_info = scrollable_info(None, true, 7.0);
    if let NodeKind::Container {
        scroll_offset_x, ..
    } = &mut root_info.kind
    {
        *scroll_offset_x = 5.0;
    }
    root_info
        .children
        .push(scrollable_info(Some(0), false, 0.0));

    let js_dom_ids = HashMap::from([(Rc::as_ptr(&target) as usize, 42)]);
    let measurements =
        collect_js_layout_metrics(&root, &root_info, &dom_refs, &js_dom_ids, (800.0, 600.0));
    assert_eq!(
        measurements.get(&42),
        Some(&JsLayoutMetrics {
            offset_left: 40.0,
            offset_top: 60.0,
            offset_width: 120.0,
            offset_height: 80.0,
            client_width: 116.0,
            client_height: 76.0,
            rect_left: 35.0,
            rect_top: 53.0,
            rect_width: 120.0,
            rect_height: 80.0,
        })
    );
}

#[test]
fn dom_layout_metrics_apply_sticky_paint_offsets() {
    let mut parser = HtmlParser::new(r#"<div id="target"></div>"#);
    let dom = Rc::new(parser.parse());
    let target = dom.get_element_by_id("target").unwrap();
    let dom_refs = vec![Rc::downgrade(&target)];

    // A `position: sticky; top: 10px` header whose natural position is 5px
    // into a tall document. The renderer pushes it down to `top: 10px`
    // relative to the root scrollport, so the DOM rect must show 10, not 5.
    let sticky_edges = Some(ui_layout::EdgeOption {
        top: Some(10.0),
        ..Default::default()
    });
    let sticky_rect = |y| ui_layout::Rect {
        x: 0.0,
        y,
        width: 60.0,
        height: 40.0,
    };
    let mut sticky_layout = LayoutNode::new(ui_layout::Style {
        position: ui_layout::PositionStyle {
            kind: ui_layout::Position::Sticky,
            ..Default::default()
        },
        ..Default::default()
    });
    sticky_layout.layout_box = ui_layout::LayoutBox::BlockBox(ui_layout::BoxModel {
        sticky_edges,
        border_box: sticky_rect(5.0),
        padding_box: sticky_rect(5.0),
        content_box: sticky_rect(5.0),
        children_box: sticky_rect(5.0),
    });
    let mut root_layout = LayoutNode::with_children(ui_layout::Style::default(), [sticky_layout]);
    root_layout.layout_box = layout_box(0.0, 3000.0, 3000.0);

    let mut root_info = scrollable_info(None, true, 0.0);
    root_info
        .children
        .push(scrollable_info(Some(0), false, 0.0));

    let js_dom_ids = HashMap::from([(Rc::as_ptr(&target) as usize, 42)]);
    let measurements = collect_js_layout_metrics(
        &root_layout,
        &root_info,
        &dom_refs,
        &js_dom_ids,
        (800.0, 600.0),
    );
    assert_eq!(
        measurements.get(&42),
        Some(&JsLayoutMetrics {
            offset_left: 0.0,
            offset_top: 10.0,
            offset_width: 60.0,
            offset_height: 40.0,
            client_width: 60.0,
            client_height: 40.0,
            rect_left: 0.0,
            rect_top: 10.0,
            rect_width: 60.0,
            rect_height: 40.0,
        })
    );
}

#[test]
fn fragment_waits_for_the_styled_layout_generation() {
    assert!(!fragment_layout_is_ready(None, 5));
    assert!(!fragment_layout_is_ready(Some(5), 4));
    assert!(fragment_layout_is_ready(Some(5), 5));
    assert!(fragment_layout_is_ready(Some(5), 6));
}

#[test]
fn fragment_target_scrolls_the_page_to_its_border_box() {
    let mut target_layout = LayoutNode::new(ui_layout::Style::default());
    target_layout.layout_box = layout_box(900.0, 100.0, 100.0);
    let mut root_layout = LayoutNode::with_children(ui_layout::Style::default(), [target_layout]);
    root_layout.layout_box = layout_box(0.0, 600.0, 2000.0);

    let mut root_info = scrollable_info(Some(1), true, 0.0);
    root_info
        .children
        .push(scrollable_info(Some(7), false, 0.0));

    assert!(apply_fragment_scroll(
        &root_layout,
        &mut root_info,
        7,
        600.0
    ));
    assert_eq!(root_scroll_offset(&root_info), Some(900.0));
}

#[test]
fn fragment_scroll_scrolls_each_container_only_for_its_own_view() {
    // The layout mirrors a real page: an un-flagged document root (the
    // `html` box) containing a scrollable wrapper (the `body`) that fills
    // it, with a nested scroll box near the top of the page holding the
    // target. Scrolling an ancestor by the target's *unscrolled* position
    // (900) would carry the target past its inner clip port; each container
    // must only scroll by what is still needed after its descendants
    // scrolled, and un-flagged boxes must not move at all.
    let mut target_layout = LayoutNode::new(ui_layout::Style::default());
    target_layout.layout_box = layout_box(800.0, 100.0, 100.0);
    let mut inner_layout = LayoutNode::with_children(ui_layout::Style::default(), [target_layout]);
    inner_layout.layout_box = layout_box(100.0, 300.0, 1000.0);
    let mut outer_layout = LayoutNode::with_children(ui_layout::Style::default(), [inner_layout]);
    outer_layout.layout_box = layout_box(0.0, 600.0, 3000.0);
    let mut sibling_layout = LayoutNode::new(ui_layout::Style::default());
    sibling_layout.layout_box = layout_box(0.0, 300.0, 300.0);
    let mut root_layout =
        LayoutNode::with_children(ui_layout::Style::default(), [outer_layout, sibling_layout]);
    root_layout.layout_box = layout_box(0.0, 600.0, 3000.0);

    let target_info = scrollable_info(Some(7), false, 0.0);
    let sibling_info = scrollable_info(Some(8), true, 0.0);
    let mut inner_info = scrollable_info(Some(2), true, 0.0);
    inner_info.children.push(target_info);
    let mut outer_info = scrollable_info(Some(3), true, 0.0);
    outer_info.children.push(inner_info);
    let mut root_info = scrollable_info(Some(1), false, 0.0);
    root_info.children.push(outer_info);
    root_info.children.push(sibling_info);

    assert!(apply_fragment_scroll(
        &root_layout,
        &mut root_info,
        7,
        600.0
    ));

    let offset = |node: &InfoNode| {
        let NodeKind::Container {
            scroll_offset_y, ..
        } = &node.kind
        else {
            panic!("expected a container");
        };
        *scroll_offset_y
    };
    // The inner scroll box reveals its own content (700, its max) and the
    // body-like wrapper pans by only the remaining 200 so the target reaches
    // its top; the un-flagged root stays put.
    assert_eq!(offset(&root_info.children[0].children[0]), 700.0);
    assert_eq!(offset(&root_info.children[0]), 200.0);
    assert!(offset(&root_info).abs() < f32::EPSILON);
    // A sibling scroll container is not on the target's path: untouched.
    assert_eq!(offset(&root_info.children[1]), 0.0);
}

#[test]
fn percent_encoded_fragment_is_decoded_for_id_lookup() {
    assert_eq!(percent_decode_fragment("my%20target"), "my target");
    assert_eq!(percent_decode_fragment("plain"), "plain");
    assert_eq!(percent_decode_fragment("%E3%81%82"), "あ");
    assert_eq!(percent_decode_fragment("100%"), "100%");
    assert_eq!(percent_decode_fragment("a%2Fb"), "a/b");
}

#[test]
fn loaded_document_scrolls_plain_page_to_its_url_fragment() {
    // A long page without overflow rules: the unflagged `html` root stays
    // put and the `body` (scrolled natively) carries the page scroll, so
    // fragment navigation must scroll that flagged container.
    let html =
        r#"<html><body><div style="height: 2000px;"></div><div id="deep">deep</div></body></html>"#;
    let mut wv = WebView::new(ColorScheme::Light, JsPolicy::default());
    wv.tick();
    wv.on_html_fetched(
        html.to_string(),
        Url::parse("https://example.test/page#deep").unwrap(),
    );
    for _ in 0..500 {
        wv.tick();
        if !wv.layout.layout_pending && wv.layout_and_info().is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }

    wv.relayout((800.0, 600.0));

    let (_, info) = wv.layout_and_info().expect("layout not ready");
    let y = page_scroll_total(info);
    assert!(
        y > 1000.0,
        "expected a deep scroll near the target, got {y}"
    );
}

#[test]
fn percent_encoded_fragment_reaches_the_decoded_element() {
    let html = r#"<html><body><div style="height: 2000px;"></div><div id="my target">t</div></body></html>"#;
    let mut wv = WebView::new(ColorScheme::Light, JsPolicy::default());
    wv.tick();
    wv.on_html_fetched(
        html.to_string(),
        Url::parse("https://example.test/page#my%20target").unwrap(),
    );
    for _ in 0..500 {
        wv.tick();
        if !wv.layout.layout_pending && wv.layout_and_info().is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }

    wv.relayout((800.0, 600.0));

    let (_, info) = wv.layout_and_info().expect("layout not ready");
    let y = page_scroll_total(info);
    assert!(
        y > 1000.0,
        "expected a deep scroll near the target, got {y}"
    );
}

#[test]
fn scroll_to_fragment_scrolls_existing_document_without_reload() {
    let html =
        r#"<html><body><div style="height: 2000px;"></div><div id="another">a</div></body></html>"#;
    let mut wv = WebView::new(ColorScheme::Light, JsPolicy::default());
    wv.tick();
    wv.on_html_fetched(
        html.to_string(),
        Url::parse("https://example.test/page").unwrap(),
    );
    for _ in 0..500 {
        wv.tick();
        if !wv.layout.layout_pending && wv.layout_and_info().is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    wv.relayout((800.0, 600.0));
    assert_eq!(
        root_scroll_offset(wv.layout_and_info().unwrap().1),
        Some(0.0)
    );

    // Same-document anchor navigation: no new load, just a scroll.
    wv.scroll_to_fragment(&Url::parse("https://example.test/page#another").unwrap());
    wv.relayout((800.0, 600.0));

    let (_, info) = wv.layout_and_info().expect("layout");
    let y = page_scroll_total(info);
    assert!(y > 1000.0, "expected a deep scroll, got {y}");
    assert_eq!(
        wv.document_url().map(Url::as_str),
        Some("https://example.test/page#another")
    );
}

#[test]
fn scroll_to_empty_fragment_returns_to_the_top() {
    let html =
        r#"<html><body><div style="height: 2000px;"></div><div id="deep">deep</div></body></html>"#;
    let mut wv = WebView::new(ColorScheme::Light, JsPolicy::default());
    wv.tick();
    wv.on_html_fetched(
        html.to_string(),
        Url::parse("https://example.test/page#deep").unwrap(),
    );
    for _ in 0..500 {
        wv.tick();
        if !wv.layout.layout_pending && wv.layout_and_info().is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    wv.relayout((800.0, 600.0));
    assert!(page_scroll_total(wv.layout_and_info().unwrap().1) > 1000.0);

    // `url#` scrolls back to the top of the same document.
    wv.scroll_to_fragment(&Url::parse("https://example.test/page").unwrap());
    wv.relayout((800.0, 600.0));

    assert_eq!(page_scroll_total(wv.layout_and_info().unwrap().1), 0.0);
}

#[test]
fn resize_preserves_scroll_offset() {
    // A scroll container needs a constrained height so its content_box
    // stays smaller than children_box (auto-height boxes stretch to their
    // content in this engine and are never scrollable).
    let html = r#"<html><body><div style="height: 300px; overflow-y: auto;"><div style="height: 3000px;"></div></div></body></html>"#;
    let mut wv = WebView::new(ColorScheme::Light, JsPolicy::default());
    wv.tick();
    wv.on_html_fetched(
        html.to_string(),
        Url::parse("https://example.test/").unwrap(),
    );

    for _ in 0..500 {
        wv.tick();
        if !wv.layout.layout_pending && wv.layout_and_info().is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    {
        let (_, info) = wv.layout_and_info_mut().expect("layout not ready");
        assert!(
            set_first_scrollable_offset(info, 500.0),
            "expected a scrollable container"
        );
    }

    wv.relayout((1000.0, 700.0));

    for _ in 0..500 {
        wv.tick();
        if !wv.layout.layout_pending {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }

    let (_, info) = wv.layout_and_info().expect("layout not ready after resize");
    assert_eq!(find_scrollable_offset(info), Some(500.0));
}

#[test]
fn resize_preserves_page_scroll_on_root() {
    // A plain page without overflow rules: the wheel handler stores the
    // page scroll on the root InfoNode, which has no scroll flags set.
    let html = r#"<html><body><div style="height: 3000px;"></div></body></html>"#;
    let mut wv = WebView::new(ColorScheme::Light, JsPolicy::default());
    wv.tick();
    wv.on_html_fetched(
        html.to_string(),
        Url::parse("https://example.test/").unwrap(),
    );

    for _ in 0..500 {
        wv.tick();
        if !wv.layout.layout_pending && wv.layout_and_info().is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    {
        let (_, info) = wv.layout_and_info_mut().expect("layout not ready");
        set_root_scroll_offset(info, 500.0);
    }

    wv.relayout((1000.0, 700.0));

    for _ in 0..500 {
        wv.tick();
        if !wv.layout.layout_pending {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }

    let (_, info) = wv.layout_and_info().expect("layout not ready after resize");
    assert_eq!(root_scroll_offset(info), Some(500.0));
}

#[test]
fn captures_and_restores_scroll_offsets_across_rebuild() {
    // Old tree: parent scrolled to 100, child to 50.
    let mut old_info = scrollable_info(Some(1), true, 100.0);
    old_info.children.push(scrollable_info(Some(2), true, 50.0));

    let mut offsets = HashMap::new();
    capture_scroll_offsets(&old_info, &mut offsets);
    assert_eq!(
        offsets,
        HashMap::from([(1u32, (0.0, 100.0)), (2u32, (0.0, 50.0))])
    );

    // New tree: same DOM, offsets reset to 0 by the builder.
    let mut new_info = scrollable_info(Some(1), true, 0.0);
    new_info.children.push(scrollable_info(Some(2), true, 0.0));

    apply_scroll_offsets(&mut new_info, &offsets);

    assert_eq!(scroll_offsets(&new_info), (0.0, 100.0));
    assert_eq!(scroll_offsets(&new_info.children[0]), (0.0, 50.0));
}

#[test]
fn offsets_are_restored_verbatim_even_on_non_scrollable_axes() {
    // Old tree: the x axis was scrollable and scrolled to 50.
    let old_info = InfoNode {
        kind: NodeKind::Container {
            scroll_x: true,
            scroll_y: false,
            scroll_offset_x: 50.0,
            scroll_offset_y: 0.0,
            style: ContainerStyle::default(),
            role: ContainerRole::Normal,
        },
        children: Vec::new(),
        dom_id: Some(3),
    };

    let mut offsets = HashMap::new();
    capture_scroll_offsets(&old_info, &mut offsets);
    assert_eq!(offsets, HashMap::from([(3u32, (50.0, 0.0))]));

    // New tree: the x axis no longer scrolls. apply restores the captured
    // position verbatim; range enforcement is clamp's job, so the flag
    // change alone must not drop the offset.
    let mut new_info = InfoNode {
        kind: NodeKind::Container {
            scroll_x: false,
            scroll_y: false,
            scroll_offset_x: 0.0,
            scroll_offset_y: 0.0,
            style: ContainerStyle::default(),
            role: ContainerRole::Normal,
        },
        children: Vec::new(),
        dom_id: Some(3),
    };

    apply_scroll_offsets(&mut new_info, &offsets);

    assert_eq!(scroll_offsets(&new_info), (50.0, 0.0));
}

#[test]
fn inline_styles_recover_after_an_unsupported_rule() {
    let mut webview = WebView::default();
    webview.on_html_fetched(
        r#"<style>@media { @broken } .valid { color: green; }</style><div class="valid">ok</div>"#
            .to_string(),
        Url::parse("https://example.test/").unwrap(),
    );

    assert!(webview.layout.resolved_styles.iter().any(|declaration| {
        declaration.name == "color"
            && declaration
                .selector
                .parts
                .iter()
                .any(|part| part.selector.classes.iter().any(|class| class == "valid"))
    }));
}

#[test]
fn javascript_inserted_style_elements_are_resolved() {
    let mut webview = WebView::default();
    webview.on_html_fetched(
        r#"<html><body><div class="dynamic">ok</div></body></html>"#.to_string(),
        Url::parse("https://example.test/").unwrap(),
    );
    webview.send_script(
        r#"
            const style = document.createElement("style");
            style.textContent = ".dynamic { color: red; }";
            document.documentElement.appendChild(style);
            "#,
        Some("test: inserted style"),
    );

    pump_until(
        &mut webview,
        |wv| {
            wv.layout.resolved_styles.iter().any(|declaration| {
                declaration.name == "color"
                    && declaration
                        .selector
                        .parts
                        .iter()
                        .any(|part| part.selector.classes.iter().any(|class| class == "dynamic"))
            })
        },
        "JS-inserted style element to be resolved",
    );
}

/// Concatenates every text node under an info subtree.
fn collect_text(info: &InfoNode) -> String {
    let mut text = match &info.kind {
        NodeKind::Text { text, .. } => text.clone(),
        _ => String::new(),
    };
    for child in &info.children {
        text.push_str(&collect_text(child));
    }
    text
}

/// Whether any box in the layout is sized 300×150 — the content-box size
/// the builder gives an `<iframe>` by default (the border box is larger
/// because the UA stylesheet adds a 2px border).
fn has_300x150_box(node: &LayoutNode) -> bool {
    let sized = matches!(node.style().size.width, LengthOrAuto::Length(Length::Px(w)) if (w - 300.0).abs() < 0.001)
        && matches!(node.style().size.height, LengthOrAuto::Length(Length::Px(h)) if (h - 150.0).abs() < 0.001);
    sized
        || node
            .children
            .iter()
            .filter_map(LayoutChild::node)
            .any(has_300x150_box)
}

/// Whether some dual-axis scroll container (the `<iframe>` box, or the
/// nested `<html>` document root grafted into it) holds only the given
/// nested text and none of the host page's text.
fn iframe_holds_grafted_content(info: &InfoNode) -> bool {
    if matches!(
        info.kind,
        NodeKind::Container {
            scroll_x: true,
            scroll_y: true,
            ..
        }
    ) {
        let text = collect_text(info);
        if text.contains("grafted inner paragraph") && !text.contains("host paragraph") {
            return true;
        }
    }
    info.children.iter().any(iframe_holds_grafted_content)
}

/// Runs the committed layout through draw-command generation and returns
/// the whitespace-stripped text payload of every `DrawText` command — i.e.
/// the text that would actually be rasterized on screen.
fn paint_text(webview: &WebView) -> String {
    let Some((layout, info)) = webview.layout_and_info() else {
        return String::new();
    };
    let mut commands = Vec::new();
    crate::engine::renderer_model::generate_draw_commands(
        &mut commands,
        layout,
        info,
        (800.0, 600.0),
    );
    let mut text = String::new();
    for command in &commands {
        if let crate::engine::renderer_model::DrawCommand::DrawText { text: run, .. } = command {
            text.push_str(run);
        }
    }
    text.chars().filter(|c| !c.is_whitespace()).collect()
}

/// Viewport culling must drop what the scroller hides and keep what it
/// reveals: the draw list is regenerated per frame, so a culling mistake
/// shows up as text that disappears (or fails to appear) on scroll.
#[test]
fn deep_layout_paints_the_innermost_text() {
    let mut webview = WebView::default();
    webview.tick();
    let html = format!(
        "<html><body>{}deep{}</body></html>",
        "<div>".repeat(256),
        "</div>".repeat(256)
    );
    webview.on_html_fetched(html, Url::parse("https://example.test/deep").unwrap());
    pump_until(
        &mut webview,
        |wv| wv.layout.layout_and_info.is_some() && !wv.layout.layout_pending,
        "the deeply nested layout",
    );
    assert!(paint_text(&webview).contains("deep"));
}

#[test]
fn draw_commands_cull_text_outside_the_scrollport() {
    let mut webview = WebView::default();
    webview.tick();
    webview.on_html_fetched(
        r#"<html><head><style>
                    #scroller { height: 100px; overflow: auto }
                    #spacer { height: 400px }
               </style></head>
               <body><div id="scroller">
                   <p id="first">first line</p>
                   <div id="spacer"></div>
                   <p id="far">far line</p>
               </div></body></html>"#
            .to_string(),
        Url::parse("https://example.test/culling.html").unwrap(),
    );
    pump_until(
        &mut webview,
        |wv| wv.layout.layout_and_info.is_some() && !wv.layout.layout_pending,
        "the first settled layout",
    );

    let before = paint_text(&webview);
    assert!(before.contains("firstline"), "visible text must paint");
    assert!(
        !before.contains("farline"),
        "text below the scrollport must not emit draw commands"
    );

    {
        let (layout, info) = webview.layout_and_info_mut().expect("a layout");
        let scrolled =
            crate::engine::input::scroll_at(layout, info, (800.0, 600.0), 20.0, 60.0, 0.0, 400.0);
        assert!(scrolled.is_some(), "the scroller must scroll");
    }

    let after = paint_text(&webview);
    assert!(
        after.contains("farline"),
        "text scrolled into the scrollport must paint"
    );
    assert!(
        !after.contains("firstline"),
        "text scrolled out of the scrollport must not paint"
    );
}

/// A component-shaped page (a server-rendered shell, components that build
/// their own markup in `connectedCallback`, a nested component that only
/// exists after that markup is inserted, and a stamped clone) must come out
/// of the real load path upgraded, connected and painted — the shape a site
/// like YouTube depends on.
#[test]
fn component_page_upgrades_and_paints_nested_custom_elements() {
    let viewport = (800.0, 600.0);
    let mut webview = WebView::default();
    webview.relayout(viewport);
    webview.on_html_fetched(
        include_str!("../../../../resource/test/orinium-components-test.html").to_string(),
        Url::parse("https://example.test/components.html").unwrap(),
    );

    let report = settled_probe(&mut webview, viewport, "components");
    assert_eq!(report.len(), 7, "probe report shape: {report:?}");
    let cards: usize = report[0].parse().expect("card count");
    let upgraded: usize = report[1].parse().expect("upgraded count");
    let rendered: usize = report[2].parse().expect("rendered count");
    let badges: usize = report[3].parse().expect("badge count");
    let titled: usize = report[5].parse().expect("titled count");
    let log = &report[6];

    // Server-rendered + two dynamic cards + the stamped clone.
    assert_eq!(cards, 4, "card count, log: {log}");
    assert_eq!(upgraded, cards, "every card must be upgraded, log: {log}");
    assert_eq!(
        rendered, cards,
        "every connected card must build its tree, log: {log}"
    );
    assert_eq!(
        badges, cards,
        "each card must insert its nested badge, log: {log}"
    );
    assert_eq!(report[4], "NEW", "the nested badge must render its text");
    assert_eq!(titled, cards, "every card must fill in its title");

    // Upgrading an element that already carries an observed attribute
    // reports it (null old value) before `connectedCallback`.
    let attribute = log.find("card:attr:data-title:null=>Server rendered card");
    let connected = log.find("card:connected:0");
    assert!(
        matches!((attribute, connected), (Some(attribute), Some(connected)) if attribute < connected),
        "the attribute change must precede the connection, log: {log}"
    );
    assert!(
        log.contains("feed:connected") && log.contains("list:connected"),
        "nested and clone-stamping components must upgrade, log: {log}"
    );

    // The components are laid out and drawn, not merely upgraded.
    let painted = paint_text(&webview);
    for expected in [
        "Serverrenderedcard",
        "Dynamiccard1",
        "Dynamiccard2",
        "Clonedcard",
        "NEW",
    ] {
        assert!(
            painted.contains(expected),
            "{expected} must paint, painted: {painted}"
        );
    }
}

#[test]
fn iframe_content_documents_are_fetched_grafted_and_laid_out() {
    let mut webview = WebView::default();
    webview.tick();
    webview.on_html_fetched(
        r#"<html><body><p>host paragraph</p></body></html>"#.to_string(),
        Url::parse("https://example.test/inside-host.html").unwrap(),
    );
    // Create the iframe from JS so the src attribute is set on a live node
    // (the same path the acid3 harness exercises).
    webview.send_script(
        r#"
            const frame = document.createElement("iframe");
            document.body.appendChild(frame);
            frame.src = "https://example.test/inside.html";
            "#,
        Some("test: iframe src"),
    );

    // The JS thread reports the iframe's src as a fetch request.
    let task = pump_for_task(
        &mut webview,
        |task| {
            matches!(
                task,
                WebViewTask::Fetch {
                    kind: FetchKind::Iframe { .. },
                    ..
                }
            )
        },
        "iframe fetch request",
    );
    let (url, dom_id) = match task {
        WebViewTask::Fetch {
            url,
            kind: FetchKind::Iframe { dom_id },
        } => (url, dom_id),
        _ => unreachable!("pump_for_task only returns matching tasks"),
    };
    assert_eq!(url.as_str(), "https://example.test/inside.html");

    // The fetched HTML is parsed on the JS thread and installed as the
    // iframe's content document; the committed result must carry it back so
    // the browser can graft it under the host <iframe> node.
    webview.on_iframe_fetched(
        dom_id,
        r#"<html><body><p>grafted inner paragraph</p></body></html>"#.to_string(),
        url,
    );

    pump_until(
        &mut webview,
        |wv| {
            let Some((layout, info)) = wv.layout_and_info() else {
                return false;
            };
            iframe_holds_grafted_content(info)
                && collect_text(info).contains("host paragraph")
                && has_300x150_box(layout)
        },
        "grafted iframe content to reach the layout",
    );

    // The nested content must be reachable by the paint pass, not just the
    // layout tree.
    let painted = paint_text(&webview);
    assert!(
        painted.contains("hostparagraph"),
        "host page text must be painted"
    );
    assert!(
        painted.contains("graftedinnerparagraph"),
        "iframe content text must be painted"
    );
}

#[test]
fn markup_declared_iframes_load_content_without_javascript() {
    let mut webview = WebView::default();
    webview.tick();
    // A plain `<iframe src>` in the parsed HTML must load like any other
    // subresource: real pages declare frames in markup, and nothing sets
    // their `src` property from JavaScript.
    webview.on_html_fetched(
            r#"<html><body><p>host paragraph</p><iframe src="https://example.test/inside.html"></iframe></body></html>"#.to_string(),
            Url::parse("https://example.test/inside-host.html").unwrap(),
        );

    let task = pump_for_task(
        &mut webview,
        |task| {
            matches!(
                task,
                WebViewTask::Fetch {
                    kind: FetchKind::Iframe { .. },
                    ..
                }
            )
        },
        "fetch request for a markup-declared iframe",
    );
    let (url, dom_id) = match task {
        WebViewTask::Fetch {
            url,
            kind: FetchKind::Iframe { dom_id },
        } => (url, dom_id),
        _ => unreachable!("pump_for_task only returns matching tasks"),
    };
    assert_eq!(url.as_str(), "https://example.test/inside.html");

    webview.on_iframe_fetched(
        dom_id,
        r#"<html><body><p>grafted inner paragraph</p></body></html>"#.to_string(),
        url,
    );
    pump_until(
        &mut webview,
        |wv| {
            let Some((layout, info)) = wv.layout_and_info() else {
                return false;
            };
            iframe_holds_grafted_content(info)
                && collect_text(info).contains("host paragraph")
                && has_300x150_box(layout)
        },
        "markup-declared iframe content to reach the layout",
    );

    let painted = paint_text(&webview);
    assert!(
        painted.contains("hostparagraph"),
        "host page text must be painted"
    );
    assert!(
        painted.contains("graftedinnerparagraph"),
        "iframe content text must be painted"
    );
}

#[test]
fn parse_html_resolves_image_sources_against_base_url() {
    let parsed = parse_html(
        r#"<base href="https://cdn.example/assets/"><img src="logo.png"><img>"#,
        Url::parse("https://example.test/page/index.html").unwrap(),
        ScriptingMode::Enabled,
    );

    assert_eq!(parsed.image_sources.len(), 1);
    assert_eq!(parsed.image_sources[0].0, "logo.png");
    assert_eq!(
        parsed.image_sources[0].1.as_str(),
        "https://cdn.example/assets/logo.png"
    );
}

#[test]
fn parse_html_resolves_audio_and_child_source_urls() {
    let parsed = parse_html(
        r#"<base href="https://cdn.example/media/"><audio src="one.mp3"></audio><audio><source src="two.ogg"></audio>"#,
        Url::parse("https://example.test/index.html").unwrap(),
        ScriptingMode::Enabled,
    );

    assert_eq!(
        parsed.audio_sources,
        [
            (
                "one.mp3".to_string(),
                Url::parse("https://cdn.example/media/one.mp3").unwrap()
            ),
            (
                "two.ogg".to_string(),
                Url::parse("https://cdn.example/media/two.ogg").unwrap()
            ),
        ]
    );
}

#[test]
fn inline_module_dynamic_import_mounts_dom_via_gui_path() {
    let mut webview = WebView::default();
    webview.on_html_fetched(
            r#"<html><body><main id="root"></main><script type="module">
                import("/mod.js").then((m) => {
                    document.getElementById("root").innerHTML = "<article>" + m.label + "</article>";
                });
            </script></body></html>"#
                .to_string(),
            Url::parse("https://example.test/").unwrap(),
        );
    // GUI path: drive tasks, answer module fetches, until the article lands.
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        for task in webview.tick() {
            if let WebViewTask::Fetch {
                kind: FetchKind::JavaScript { request_id, .. },
                url,
            } = task
            {
                webview.on_js_fetch_succeeded(
                    request_id,
                    JsFetchResponse {
                        url: url.to_string(),
                        status: 200,
                        status_text: "OK".into(),
                        redirected: false,
                        body: "export const label = \"body\";".as_bytes().to_vec(),
                        headers: vec![("content-type".into(), "text/javascript".into())],
                    },
                );
            }
        }
        let has_article = webview
            .document_info()
            .map(|info| info.dom.get_elements_by_tag_name("article").len() == 1)
            .unwrap_or(false);
        if has_article {
            break;
        }
        assert!(Instant::now() < deadline, "module body never mounted");
        std::thread::sleep(Duration::from_millis(2));
    }
    let info = webview.document_info().unwrap();
    assert_eq!(info.dom.get_elements_by_tag_name("article").len(), 1);
    let mains = info.dom.get_elements_by_tag_name("main");
    let main = mains.first().unwrap();
    assert!(
        DomTree::inner_text(main).contains("body"),
        "mainText={:?}",
        DomTree::inner_text(main)
    );
}

#[test]
fn conditional_with_awaits_runs_only_the_taken_branch() {
    // Regression: the async lowering hoisted `await` out of a `?:` branch,
    // so both branches ran. SvelteKit's start has exactly this shape:
    // `r ? wait -> Or(...) : wait -> mr(...)`.
    let mut webview = WebView::default();
    webview.on_html_fetched(
        r#"<html><body><main id="root"></main><script>
                let taken = 0;
                let skipped = 0;
                async function consequent() { taken += 1; }
                async function alternate() { skipped += 1; }
                async function pick(flag) {
                    flag ? await consequent() : await alternate();
                }
                pick(false).then(() => {
                    document.getElementById("root").textContent =
                        taken + "/" + skipped;
                });
            </script></body></html>"#
            .to_string(),
        Url::parse("https://example.test/").unwrap(),
    );

    let deadline = Instant::now() + Duration::from_secs(8);
    let mut text = String::new();
    loop {
        for _task in webview.tick() {}
        if let Some(info) = webview.document_info()
            && let Some(main) = info.dom.get_elements_by_tag_name("main").first()
        {
            text = DomTree::inner_text(main);
        }
        if !text.is_empty() {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "async conditional never finished"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(text.trim(), "0/1", "both branches ran: {text:?}");
}

#[test]
fn module_function_keeps_its_own_import_meta_url_for_later_dynamic_import() {
    // Regression: `import.meta.url` used to be one global for every script,
    // so a relative `import()` inside a module callback resolved against
    // the document URL instead of the module URL.
    let mut webview = WebView::default();
    webview.on_html_fetched(
        r#"<html><body><main id="root"></main><script type="module">
                import("/page/app/a.js")
                    .then((m) => m.later())
                    .then((m) => {
                        document.getElementById("root").innerHTML =
                            "<article>" + m.label + "</article>";
                    });
            </script></body></html>"#
            .to_string(),
        Url::parse("https://example.test/page/index.html").unwrap(),
    );

    let mut requested: Vec<String> = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        for task in webview.tick() {
            if let WebViewTask::Fetch {
                url,
                kind: FetchKind::JavaScript { request_id, .. },
            } = task
            {
                let target = url.to_string();
                requested.push(target.clone());
                let source = if target.ends_with("/page/app/a.js") {
                    "export function later() { return import(\"./sub/b.js\"); }"
                } else if target.ends_with("/page/app/sub/b.js") {
                    "export const label = \"body\";"
                } else {
                    "export const label = \"wrong base\";"
                };
                webview.on_js_fetch_succeeded(
                    request_id,
                    JsFetchResponse {
                        url: url.to_string(),
                        status: 200,
                        status_text: "OK".into(),
                        redirected: false,
                        body: source.as_bytes().to_vec(),
                        headers: vec![("content-type".into(), "text/javascript".into())],
                    },
                );
            }
        }
        let mounted = webview
            .document_info()
            .map(|info| info.dom.get_elements_by_tag_name("article").len() == 1)
            .unwrap_or(false);
        if mounted {
            break;
        }
        assert!(Instant::now() < deadline, "module body never mounted");
        std::thread::sleep(Duration::from_millis(2));
    }

    assert!(
        !requested.iter().any(|url| url.ends_with("/page/sub/b.js")),
        "relative import used the document URL: {requested:?}"
    );
    let info = webview.document_info().unwrap();
    let articles = info.dom.get_elements_by_tag_name("article");
    assert_eq!(articles.len(), 1);
}

#[test]
fn parse_html_resolves_external_classic_scripts_in_document_order() {
    let parsed = parse_html(
        r#"<base href="https://cdn.example/js/"><script>let a = 1;</script><script src="one.js"></script><script src="/two.js"></script>"#,
        Url::parse("https://example.test/page/index.html").unwrap(),
        ScriptingMode::Enabled,
    );

    assert_eq!(
        parsed.scripts,
        [
            ClassicScript::Inline("let a = 1;".to_string()),
            ClassicScript::External {
                url: Url::parse("https://cdn.example/js/one.js").unwrap(),
                execution: ClassicScriptExecution::Default,
            },
            ClassicScript::External {
                url: Url::parse("https://cdn.example/two.js").unwrap(),
                execution: ClassicScriptExecution::Default,
            },
        ]
    );
}

#[test]
fn external_classic_scripts_fetch_and_execute_in_document_order() {
    let mut webview = WebView::default();
    webview.on_html_fetched(
        r#"
                <div id="result"></div>
                <script>let order = "a";</script>
                <script src="one.js"></script>
                <script>order = order + "c";</script>
                <script src="two.js"></script>
            "#
        .to_string(),
        Url::parse("https://example.test/path/index.html").unwrap(),
    );

    assert!(webview.tick().is_empty());
    let first_tasks = webview.tick();
    assert_eq!(first_tasks.len(), 1);
    match &first_tasks[0] {
        WebViewTask::Fetch {
            url,
            kind: FetchKind::Script { index },
        } => {
            assert_eq!(*index, 1);
            assert_eq!(url.as_str(), "https://example.test/path/one.js");
        }
        _ => panic!("expected first external classic script fetch"),
    }

    webview.on_script_fetched(1, r#"order = order + "b";"#.to_string());
    let second_tasks = webview.tick();
    assert_eq!(second_tasks.len(), 1);
    match &second_tasks[0] {
        WebViewTask::Fetch {
            url,
            kind: FetchKind::Script { index },
        } => {
            assert_eq!(*index, 3);
            assert_eq!(url.as_str(), "https://example.test/path/two.js");
        }
        _ => panic!("expected second external classic script fetch"),
    }

    let result = webview
        .document_info()
        .unwrap()
        .dom
        .get_element_by_id("result")
        .unwrap();
    assert_eq!(result.borrow().value.get_attr("data-order"), None);

    webview.on_script_fetched(
        3,
        r#"document.getElementById("result").setAttribute("data-order", order + "d");"#.to_string(),
    );
    pump_until(
        &mut webview,
        |wv| {
            wv.document_info()
                .unwrap()
                .dom
                .get_element_by_id("result")
                .is_some_and(|node| node.borrow().value.get_attr("data-order").is_some())
        },
        "final classic script result to be committed",
    );
    let result = webview
        .document_info()
        .unwrap()
        .dom
        .get_element_by_id("result")
        .unwrap();
    assert_eq!(result.borrow().value.get_attr("data-order"), Some("abcd"));
    assert_eq!(webview.loader.phase, PagePhase::ScriptApplied);
}

#[test]
fn failed_external_classic_script_does_not_block_later_scripts() {
    let mut webview = WebView::default();
    webview.on_html_fetched(
        r#"
                <div id="result"></div>
                <script src="missing.js"></script>
                <script>document.getElementById("result").setAttribute("data-ran", "yes");</script>
            "#
        .to_string(),
        Url::parse("https://example.test/index.html").unwrap(),
    );

    assert!(webview.tick().is_empty());
    let tasks = webview.tick();
    assert!(matches!(
        tasks.as_slice(),
        [WebViewTask::Fetch {
            kind: FetchKind::Script { index: 0 },
            ..
        }]
    ));

    webview.on_script_fetch_failed(0);
    pump_until(
        &mut webview,
        |wv| {
            wv.document_info()
                .unwrap()
                .dom
                .get_element_by_id("result")
                .is_some_and(|node| node.borrow().value.get_attr("data-ran").is_some())
        },
        "inline script after a failed external script",
    );
    let result = webview
        .document_info()
        .unwrap()
        .dom
        .get_element_by_id("result")
        .unwrap();
    assert_eq!(result.borrow().value.get_attr("data-ran"), Some("yes"));
}

#[test]
fn dom_content_loaded_fires_after_external_classic_scripts_finish() {
    let mut webview = WebView::default();
    webview.on_html_fetched(
        r#"
                <div id="result"></div>
                <script>
                    document.addEventListener("DOMContentLoaded", function () {
                        const result = document.getElementById("result");
                        result.setAttribute("data-ready", result.getAttribute("data-external"));
                    });
                </script>
                <script src="setup.js"></script>
            "#
        .to_string(),
        Url::parse("https://example.test/index.html").unwrap(),
    );

    assert!(webview.tick().is_empty());
    let tasks = webview.tick();
    assert!(matches!(
        tasks.as_slice(),
        [WebViewTask::Fetch {
            kind: FetchKind::Script { index: 1 },
            ..
        }]
    ));

    let result = webview
        .document_info()
        .unwrap()
        .dom
        .get_element_by_id("result")
        .unwrap();
    assert_eq!(result.borrow().value.get_attr("data-ready"), None);

    webview.on_script_fetched(
        1,
        r#"document.getElementById("result").setAttribute("data-external", "yes");"#.to_string(),
    );
    assert_eq!(result.borrow().value.get_attr("data-ready"), None);

    pump_until(
        &mut webview,
        |wv| {
            wv.document_info()
                .unwrap()
                .dom
                .get_element_by_id("result")
                .is_some_and(|node| node.borrow().value.get_attr("data-ready").is_some())
        },
        "DOMContentLoaded listener to run",
    );
    let result = webview
        .document_info()
        .unwrap()
        .dom
        .get_element_by_id("result")
        .unwrap();
    assert_eq!(result.borrow().value.get_attr("data-ready"), Some("yes"));
    assert_eq!(webview.loader.phase, PagePhase::ScriptApplied);
}

#[test]
fn scripts_and_load_handlers_see_the_styled_layout() {
    let mut view = WebView::default();
    view.layout.viewport = (800.0, 600.0);
    view.on_html_fetched(r#"<style>#box {width:137px; height:56px}</style>
        <div id="box"></div><script>
            let box = document.getElementById("box");
            let width = box.offsetWidth;
            window.onload = function() { box.setAttribute("sizes",width + "," + box.offsetHeight); };
        </script>"#.into(),Url::parse("https://example.test/").unwrap());
    pump_until(&mut view, |v| v.is_ready_for_snapshot(), "load dimensions");
    let node = view
        .document_info()
        .unwrap()
        .dom
        .get_element_by_id("box")
        .unwrap();
    assert_eq!(node.borrow().value.get_attr("sizes"), Some("137,56"));
}

#[test]
fn window_onload_fires_after_the_page_stabilizes() {
    let mut webview = WebView::default();
    webview.on_html_fetched(
        r#"
                <div id="result"></div>
                <script>
                    window.onload = function () {
                        document.getElementById("result").setAttribute("data-loaded", "yes");
                    };
                </script>
            "#
        .to_string(),
        Url::parse("https://example.test/index.html").unwrap(),
    );

    pump_until(
        &mut webview,
        |wv| {
            wv.document_info()
                .unwrap()
                .dom
                .get_element_by_id("result")
                .is_some_and(|node| node.borrow().value.get_attr("data-loaded").is_some())
        },
        "window.onload to run",
    );
    let result = webview
        .document_info()
        .unwrap()
        .dom
        .get_element_by_id("result")
        .unwrap();
    assert_eq!(result.borrow().value.get_attr("data-loaded"), Some("yes"));
    assert_eq!(webview.loader.phase, PagePhase::ScriptApplied);
}

#[test]
fn deferred_scripts_fetch_in_parallel_and_execute_in_document_order() {
    let mut webview = WebView::default();
    webview.on_html_fetched(
        r#"
                <div id="result"></div>
                <script>let order = "inline";</script>
                <script defer src="first.js"></script>
                <script defer src="second.js"></script>
                <script>
                    document.addEventListener("DOMContentLoaded", function () {
                        document.getElementById("result").setAttribute("data-order", order);
                    });
                </script>
            "#
        .to_string(),
        Url::parse("https://example.test/index.html").unwrap(),
    );

    assert!(webview.tick().is_empty());
    let tasks = webview.tick();
    assert_eq!(tasks.len(), 2);
    assert!(matches!(
        tasks[0],
        WebViewTask::Fetch {
            kind: FetchKind::Script { index: 1 },
            ..
        }
    ));
    assert!(matches!(
        tasks[1],
        WebViewTask::Fetch {
            kind: FetchKind::Script { index: 2 },
            ..
        }
    ));

    webview.on_script_fetched(2, r#"order = order + " > second";"#.to_string());
    assert!(webview.tick().is_empty());
    assert_ne!(webview.loader.phase, PagePhase::ScriptApplied);

    webview.on_script_fetched(1, r#"order = order + " > first";"#.to_string());
    pump_until(
        &mut webview,
        |wv| {
            wv.document_info()
                .unwrap()
                .dom
                .get_element_by_id("result")
                .is_some_and(|node| node.borrow().value.get_attr("data-order").is_some())
        },
        "deferred scripts and DOMContentLoaded to run",
    );
    let result = webview
        .document_info()
        .unwrap()
        .dom
        .get_element_by_id("result")
        .unwrap();
    assert_eq!(
        result.borrow().value.get_attr("data-order"),
        Some("inline > first > second")
    );
    assert_eq!(webview.loader.phase, PagePhase::ScriptApplied);
}

#[test]
fn async_script_executes_on_arrival_without_blocking_dom_content_loaded() {
    let mut webview = WebView::default();
    webview.on_html_fetched(
        r#"
                <div id="result"></div>
                <script async src="async.js"></script>
                <script>
                    document.addEventListener("DOMContentLoaded", function () {
                        document.getElementById("result").setAttribute("data-ready", "yes");
                    });
                </script>
            "#
        .to_string(),
        Url::parse("https://example.test/index.html").unwrap(),
    );

    assert!(webview.tick().is_empty());
    let tasks = webview.tick();
    assert!(matches!(
        tasks.as_slice(),
        [WebViewTask::Fetch {
            kind: FetchKind::Script { index: 0 },
            ..
        }]
    ));

    pump_until(
        &mut webview,
        |wv| {
            wv.document_info()
                .unwrap()
                .dom
                .get_element_by_id("result")
                .is_some_and(|node| node.borrow().value.get_attr("data-ready").is_some())
        },
        "DOMContentLoaded before the async script arrives",
    );
    let result = webview
        .document_info()
        .unwrap()
        .dom
        .get_element_by_id("result")
        .unwrap();
    assert_eq!(result.borrow().value.get_attr("data-ready"), Some("yes"));
    assert_eq!(result.borrow().value.get_attr("data-async"), None);
    assert_eq!(webview.loader.phase, PagePhase::ScriptApplied);

    webview.on_script_fetched(
        0,
        r#"document.getElementById("result").setAttribute("data-async", "yes");"#.to_string(),
    );
    pump_until(
        &mut webview,
        |wv| {
            wv.document_info()
                .unwrap()
                .dom
                .get_element_by_id("result")
                .is_some_and(|node| node.borrow().value.get_attr("data-async").is_some())
        },
        "async script to run after DOMContentLoaded",
    );
    let result = webview
        .document_info()
        .unwrap()
        .dom
        .get_element_by_id("result")
        .unwrap();
    assert_eq!(result.borrow().value.get_attr("data-async"), Some("yes"));
}

#[test]
fn javascript_fetch_uses_document_url_and_resolves_response() {
    let mut webview = WebView::default();
    webview.on_html_fetched(
        r#"
                <div id="result"></div>
                <script>
                    fetch("../message.txt")
                        .then(response => response.text())
                        .then(text => {
                            document.getElementById("result").setAttribute("data-text", text);
                        });
                </script>
            "#
        .to_string(),
        Url::parse("https://example.test/path/index.html").unwrap(),
    );

    let fetch_task = pump_for_task(
        &mut webview,
        |task| {
            matches!(
                task,
                WebViewTask::Fetch {
                    kind: FetchKind::JavaScript { .. },
                    ..
                }
            )
        },
        "the page's fetch() to be dispatched",
    );
    let request_id = match fetch_task {
        WebViewTask::Fetch {
            url,
            kind: FetchKind::JavaScript { request_id, .. },
        } => {
            assert_eq!(url.as_str(), "https://example.test/message.txt");
            request_id
        }
        _ => unreachable!("guarded by pump_for_task"),
    };

    webview.on_js_fetch_succeeded(
        request_id,
        JsFetchResponse {
            url: "https://example.test/message.txt".to_string(),
            status: 200,
            status_text: "OK".to_string(),
            redirected: false,
            body: b"hello from fetch".to_vec(),
            headers: Vec::new(),
        },
    );

    pump_until(
        &mut webview,
        |wv| {
            wv.document_info()
                .unwrap()
                .dom
                .get_element_by_id("result")
                .is_some_and(|node| node.borrow().value.get_attr("data-text").is_some())
        },
        "the fetch response microtask to run",
    );
    let result = webview
        .document_info()
        .unwrap()
        .dom
        .get_element_by_id("result")
        .unwrap();
    assert_eq!(
        result.borrow().value.get_attr("data-text"),
        Some("hello from fetch")
    );
}

#[test]
fn failed_javascript_fetch_rejects_without_navigating() {
    let mut webview = WebView::default();
    webview.on_html_fetched(
        r#"
                <div id="result"></div>
                <script>
                    fetch("missing.txt").catch(error => {
                        document.getElementById("result").setAttribute("data-error", error);
                    });
                </script>
            "#
        .to_string(),
        Url::parse("https://example.test/index.html").unwrap(),
    );

    let fetch_task = pump_for_task(
        &mut webview,
        |task| {
            matches!(
                task,
                WebViewTask::Fetch {
                    kind: FetchKind::JavaScript { .. },
                    ..
                }
            )
        },
        "the page's fetch() to be dispatched",
    );
    let request_id = match fetch_task {
        WebViewTask::Fetch {
            kind: FetchKind::JavaScript { request_id, .. },
            ..
        } => request_id,
        _ => unreachable!("guarded by pump_for_task"),
    };

    webview.on_js_fetch_failed(request_id, "network error".to_string());

    pump_until(
        &mut webview,
        |wv| {
            wv.document_info()
                .unwrap()
                .dom
                .get_element_by_id("result")
                .is_some_and(|node| node.borrow().value.get_attr("data-error").is_some())
        },
        "the fetch rejection to run",
    );
    let result = webview
        .document_info()
        .unwrap()
        .dom
        .get_element_by_id("result")
        .unwrap();
    assert_eq!(
        result.borrow().value.get_attr("data-error"),
        Some("network error")
    );
    assert_eq!(
        webview.document_info().unwrap().base_url.as_str(),
        "https://example.test/index.html"
    );
}

#[test]
fn document_origin_is_exposed_to_page_scripts() {
    let mut webview = WebView::default();
    webview.on_html_fetched(
        r#"
                <div id="result"></div>
                <script>
                    document.getElementById("result").setAttribute(
                        "data-origin",
                        location.origin + ":" + window.origin + ":" + document.origin
                    );
                </script>
            "#
        .to_string(),
        Url::parse("https://example.test/path/index.html").unwrap(),
    );

    pump_until(
        &mut webview,
        |wv| {
            wv.document_info()
                .unwrap()
                .dom
                .get_element_by_id("result")
                .is_some_and(|node| node.borrow().value.get_attr("data-origin").is_some())
        },
        "the origin-handling script to run",
    );
    let result = webview
        .document_info()
        .unwrap()
        .dom
        .get_element_by_id("result")
        .unwrap();
    assert_eq!(
        result.borrow().value.get_attr("data-origin"),
        Some("https://example.test:https://example.test:https://example.test")
    );
}

#[test]
fn internal_document_reports_null_origin() {
    let mut webview = WebView::default();
    webview.on_html_fetched(
        r#"
                <div id="result"></div>
                <script>
                    document.getElementById("result").setAttribute(
                        "data-origin",
                        location.origin + ":" + window.origin + ":" + document.origin
                    );
                </script>
            "#
        .to_string(),
        Url::parse("resource:///devtools/index.html").unwrap(),
    );

    pump_until(
        &mut webview,
        |wv| {
            wv.document_info()
                .unwrap()
                .dom
                .get_element_by_id("result")
                .is_some_and(|node| node.borrow().value.get_attr("data-origin").is_some())
        },
        "the origin-handling script to run",
    );
    let result = webview
        .document_info()
        .unwrap()
        .dom
        .get_element_by_id("result")
        .unwrap();
    assert_eq!(
        result.borrow().value.get_attr("data-origin"),
        Some("null:null:null")
    );
}

#[test]
fn zero_delay_timer_runs_from_webview_tick_and_updates_dom() {
    let mut webview = WebView::default();
    webview.on_html_fetched(
        r##"
                <div id="result"></div>
                <script>
                    setTimeout(function () {
                        document.querySelector("#result").setAttribute("data-timer", "ran");
                    }, 0);
                </script>
            "##
        .to_string(),
        Url::parse("https://example.test/index.html").unwrap(),
    );

    assert!(webview.tick().is_empty());
    assert!(webview.tick().is_empty());
    pump_until(
        &mut webview,
        |wv| {
            wv.document_info()
                .unwrap()
                .dom
                .get_element_by_id("result")
                .is_some_and(|node| node.borrow().value.get_attr("data-timer").is_some())
        },
        "the zero-delay timer callback to run",
    );
    let result = webview
        .document_info()
        .unwrap()
        .dom
        .get_element_by_id("result")
        .unwrap();
    assert_eq!(result.borrow().value.get_attr("data-timer"), Some("ran"));
    assert!(webview.needs_redraw());
}

/// Drives the page until a layout is applied **and** the JS thread holds the
/// measurement snapshot for that same layout.
///
/// The document goes through several layouts while loading (UA-only, then
/// after the author CSS, then after each script commit), so waiting for one
/// result is not enough: the same layout generation must be observed twice
/// with a relayout in between and the JS thread idle.
fn settle_page(webview: &mut WebView, viewport: (f32, f32)) {
    let mut relaid_out = None;
    pump_until(
        webview,
        |wv| {
            // Author CSS and the page scripts run before `ScriptApplied`;
            // earlier layouts reflect partial styling.
            if wv.loader.phase != PagePhase::ScriptApplied {
                relaid_out = None;
                return false;
            }
            if wv.layout.layout_and_info.is_none() || wv.layout.layout_pending {
                relaid_out = None;
                return false;
            }
            if relaid_out != Some(wv.layout.layout_applied_version) {
                wv.relayout(viewport);
                relaid_out = Some(wv.layout.layout_applied_version);
                return false;
            }
            wv.script.is_idle()
        },
        "a settled page (layout plus JS measurement snapshot)",
    );
}

/// Probes until two consecutive settled frames report identical values.
///
/// Every script commit rebuilds the page, and the first committed layout
/// can still predate the author CSS, so a single reading is not stable.
fn settled_probe(webview: &mut WebView, viewport: (f32, f32), tag: &str) -> Vec<String> {
    let mut previous: Option<Vec<String>> = None;
    for round in 0..8 {
        settle_page(webview, viewport);
        let attribute = format!("data-{tag}-{round}");
        run_page_probe(webview, &attribute);
        let values = probe_values(webview, &attribute);
        if previous.as_ref() == Some(&values) {
            return values;
        }
        previous = Some(values);
    }
    panic!("page measurements did not settle for {tag}");
}

/// Runs the page's `__probe(attribute)` helper and waits for the DOM
/// commit that carries its result.
fn run_page_probe(webview: &mut WebView, attribute: &str) {
    assert!(
        webview.script.send(JsTask::RunScript {
            source: format!("__probe(\"{attribute}\")"),
            label: Some("probe".to_string()),
        }),
        "the page runs scripts"
    );
    pump_until(
        webview,
        |wv| {
            wv.document_info()
                .and_then(|info| info.dom.get_element_by_id("result"))
                .is_some_and(|node| node.borrow().value.get_attr(attribute).is_some())
        },
        attribute,
    );
}

/// The `|`-separated values a probe recorded on `#result`.
fn probe_values(webview: &mut WebView, attribute: &str) -> Vec<String> {
    let recorded = webview
        .document_info()
        .expect("a document")
        .dom
        .get_element_by_id("result")
        .expect("the probe result element")
        .borrow()
        .value
        .get_attr(attribute)
        .unwrap_or_else(|| panic!("no {attribute} recorded"))
        .to_string();
    recorded.split('|').map(str::to_string).collect()
}

/// The relayout memo must not lose what `getBoundingClientRect()` and
/// `getComputedStyle()` report: a frame that changed nothing reuses the
/// snapshot the JS runtime already holds, and a frame that only scrolled
/// refreshes geometry while leaving computed styles in place.
#[test]
fn memoized_relayout_keeps_js_geometry_and_computed_styles() {
    let viewport = (800.0, 600.0);
    let mut webview = WebView::default();
    webview.relayout(viewport);
    webview.on_html_fetched(
        r#"<html><head><style>
                    #scroller { height: 100px; overflow: auto }
                    #spacer { height: 400px }
                    #target { width: 200px; height: 50px; background-color: #010203 }
               </style></head>
               <body>
                 <div id="scroller"><div id="spacer"></div><div id="target"></div></div>
                 <div id="result"></div>
                 <script>
                   window.__probe = function (attribute) {
                     var target = document.getElementById("target");
                     var rect = target.getBoundingClientRect();
                     var style = getComputedStyle(target);
                     document.getElementById("result").setAttribute(
                       attribute,
                       [rect.x, rect.y, rect.width, rect.height,
                        style.getPropertyValue("background-color"),
                        style.getPropertyValue("width")].join("|")
                     );
                   };
                 </script>
               </body></html>"#
            .to_string(),
        Url::parse("https://example.test/heavy").unwrap(),
    );
    let first = settled_probe(&mut webview, viewport, "first");
    assert_eq!(first[2], "200", "getBoundingClientRect width");
    assert_eq!(first[3], "50", "getBoundingClientRect height");
    assert_eq!(first[4], "#010203", "getComputedStyle background-color");
    assert_eq!(first[5], "200px", "getComputedStyle width");

    // The probe's own attribute write rebuilds the page, so probe until the
    // values stop moving and use that as the baseline every later frame
    // must reproduce.
    let baseline = settled_probe(&mut webview, viewport, "baseline");
    assert_eq!(
        baseline, first,
        "a layout rebuild that changes no geometry keeps the JS-visible values"
    );

    // A frame where nothing changed reuses both maps: nothing is re-sent,
    // and the JS runtime must still answer from the snapshot it holds.
    settle_page(&mut webview, viewport);
    let layout_version = webview.layout.layout_applied_version;
    let metrics_key = webview.layout.geometry.layout_metrics_key;
    let styles_version = webview.layout.geometry.computed_styles_layout_version;
    assert_eq!(
        styles_version,
        Some(layout_version),
        "the settled page has a computed-style snapshot"
    );
    webview.relayout(viewport);
    assert_eq!(
        webview.layout.layout_applied_version, layout_version,
        "the memo test frame must not rebuild the layout"
    );
    assert_eq!(
        webview.script.pending_tasks(),
        0,
        "an unchanged frame must not re-serialize the layout for JS"
    );
    assert_eq!(webview.layout.geometry.layout_metrics_key, metrics_key);
    assert_eq!(
        webview.layout.geometry.computed_styles_layout_version,
        styles_version
    );
    webview.relayout(viewport);
    run_page_probe(&mut webview, "data-memoized");
    assert_eq!(
        probe_values(&mut webview, "data-memoized"),
        baseline,
        "a memoized relayout must keep every JS-visible value"
    );

    // Scrolling moves the box without rebuilding the layout: only geometry
    // is re-sent, so computed styles must survive untouched while the
    // rectangle follows the new scroll offset.
    settle_page(&mut webview, viewport);
    let scrolled = {
        let (layout, info) = webview.layout_and_info_mut().expect("a layout");
        crate::engine::input::scroll_at(layout, info, viewport, 20.0, 60.0, 0.0, 60.0)
    };
    assert!(scrolled.is_some(), "the test page must scroll");
    let metrics_key = webview.layout.geometry.layout_metrics_key;
    let styles_version = webview.layout.geometry.computed_styles_layout_version;
    webview.relayout(viewport);
    // Scroll offsets move boxes without a new layout: geometry is refreshed
    // for JS, computed styles are left in place (and stay correct).
    assert_ne!(
        webview.layout.geometry.layout_metrics_key, metrics_key,
        "a scroll-only frame must hand JS the new geometry"
    );
    assert_eq!(
        webview.layout.geometry.computed_styles_layout_version, styles_version,
        "a scroll-only frame must not re-serialize computed styles"
    );
    pump_until(
        &mut webview,
        |wv| wv.script.is_idle(),
        "the scrolled geometry snapshot",
    );
    run_page_probe(&mut webview, "data-scrolled");
    let after = probe_values(&mut webview, "data-scrolled");
    assert_eq!(
        after[4..],
        first[4..],
        "computed styles must survive a scroll-only relayout"
    );
    assert_eq!(after[0], first[0], "scroll did not move the box on X");
    assert_eq!(after[2..4], first[2..4], "box size did not change");
    assert_eq!(
        after[1].parse::<f64>().unwrap(),
        first[1].parse::<f64>().unwrap() - 60.0,
        "getBoundingClientRect must follow the scroll offset"
    );
}

#[test]
fn devtools_request_round_trips_through_inspection_and_back() {
    let mut webview = WebView::default();
    webview.on_html_fetched(
        r##"
                <div id="probe"></div>
                <script>
                    __orinium_devtools("getVersion").then(function (json) {
                        const envelope = JSON.parse(json);
                        document.getElementById("probe")
                            .setAttribute("data-ok", envelope.ok ? "yes" : "no");
                    });
                </script>
            "##
        .to_string(),
        Url::parse("https://example.test/index.html").unwrap(),
    );

    let task = pump_for_task(
        &mut webview,
        |task| matches!(task, WebViewTask::DevToolsRequest { .. }),
        "the page's DevTools inspection request",
    );
    let WebViewTask::DevToolsRequest { id, method, params } = task else {
        unreachable!("pump_for_task matched this variant");
    };
    assert_eq!(method, "getVersion");
    assert_eq!(params, "{}");

    let data = webview
        .inspect(&method, &params)
        .expect("inspection answer");
    webview.on_devtools_response(
        id,
        serde_json::json!({ "ok": true, "data": data }).to_string(),
    );

    pump_until(
        &mut webview,
        |wv| {
            wv.document_info()
                .unwrap()
                .dom
                .get_element_by_id("probe")
                .is_some_and(|node| node.borrow().value.get_attr("data-ok").is_some())
        },
        "the resolved promise callback to mark the probe element",
    );
    let probe = webview
        .document_info()
        .unwrap()
        .dom
        .get_element_by_id("probe")
        .unwrap();
    assert_eq!(probe.borrow().value.get_attr("data-ok"), Some("yes"));
}

#[test]
fn split_css_imports_extracts_top_level_imports_only() {
    let css = r#"
            /* keep comments: @import not allowed inside */
            @import url("a.css") screen;
            @import "sub/b.css";
            @media print {
                @import "nested.css";
                .x { content: "@import 'not-real.sass'";  }
            }
            .rule { background: url("img.png"); }
            body { color: red; }
            @import url(c.css);
        "#;

    let (imports, body) = split_css_imports(css);
    assert_eq!(imports, vec!["a.css", "sub/b.css", "c.css"]);

    // The statements (with their terminating `;`) are stripped from the body,
    // while nested and string occurrences are preserved.
    assert!(!body.contains("@import url(\"a.css\")"));
    assert!(!body.contains("@import \"sub/b.css\""));
    assert!(!body.contains("@import url(c.css)"));
    // Nested and string occurrences are preserved.
    assert!(body.contains("@import \"nested.css\""));
    assert!(body.contains("@import 'not-real.sass'"));
    assert!(body.contains("background: url(\"img.png\");"));
    assert!(body.contains("body { color: red; }"));
}

#[test]
fn css_import_url_recognizes_url_and_string_forms() {
    assert_eq!(
        css_import_url("@import url(\"fonts/webfont.woff2\") screen;").as_deref(),
        Some("fonts/webfont.woff2")
    );
    assert_eq!(
        css_import_url("@import 'style.css';").as_deref(),
        Some("style.css")
    );
    assert_eq!(
        css_import_url("@import url(plain.css);").as_deref(),
        Some("plain.css")
    );
    assert_eq!(css_import_url("@import;"), None);
    assert_eq!(css_import_url("@import url();").as_deref(), Some(""));
}

#[test]
fn split_css_imports_ignores_pseudo_import_keywords() {
    let css = "@importurl('x.css'); .foo { color: @import-thing; } @import url(y.css);";
    let (imports, body) = split_css_imports(css);
    assert_eq!(imports, vec!["y.css"]);
    assert!(body.contains("@importurl('x.css')"));
    assert!(body.contains("@import-thing"));
}

#[test]
fn stylesheet_import_deferred_until_import_applies_and_resolves_relative() {
    let mut wv = WebView::new(
        crate::engine::layouter::types::ColorScheme::Light,
        JsPolicy::Disabled,
    );
    let sheet_url = Url::parse("https://example.test/css/main.css").unwrap();

    wv.on_css_fetched_from(
        "@import url(\"../sub/base.css\");body { color: red; }".to_string(),
        &sheet_url,
    );
    // Nothing applied yet: the import is still outstanding.
    assert!(wv.loader.linked_css.is_empty());

    let task = pump_for_task(
        &mut wv,
        |task| {
            matches!(
                task,
                WebViewTask::Fetch {
                    url,
                    kind: FetchKind::CssImport { target },
                } if url.as_str() == "https://example.test/sub/base.css"
                    && target == url
            )
        },
        "the @import to be scheduled",
    );
    let WebViewTask::Fetch {
        url: fetched,
        kind: FetchKind::CssImport { .. },
    } = task
    else {
        unreachable!()
    };
    // The import resolved against the importing sheet's own URL.
    assert_eq!(fetched.as_str(), "https://example.test/sub/base.css");

    wv.on_css_import_fetched(
        "div { font-weight: bold; }\n".to_string(),
        &Url::parse("https://example.test/sub/base.css").unwrap(),
    );

    // The parent sheet now lands in linked_css with its import inlined
    // before its own rules.
    assert_eq!(wv.loader.linked_css.len(), 1);
    assert_eq!(
        wv.loader.linked_css[0],
        "div { font-weight: bold; }\nbody { color: red; }"
    );
}

#[test]
fn duplicate_import_requests_one_fetch_and_settles_without_cycle() {
    let mut wv = WebView::new(
        crate::engine::layouter::types::ColorScheme::Light,
        JsPolicy::Disabled,
    );
    let sheet_a = Url::parse("https://example.test/css/a.css").unwrap();
    let sheet_b = Url::parse("https://example.test/css/b.css").unwrap();

    // A imports B; B imports A back.
    wv.on_css_fetched_from(
        "@import url(\"b.css\");a { color: a; }".to_string(),
        &sheet_a,
    );
    wv.on_css_import_fetched(
        "@import url(\"a.css\");b { color: b; }".to_string(),
        &sheet_b,
    );

    // B's import back to A is a cycle: it contributes nothing, and both
    // sheets settle immediately instead of deadlocking.
    assert_eq!(wv.loader.linked_css.len(), 1);
    assert_eq!(wv.loader.linked_css[0], "b { color: b; }a { color: a; }");

    // Only B is ever requested for fetching; the cycle-back to A schedules
    // nothing new.
    let mut fetched = Vec::new();
    for _ in 0..4 {
        for task in wv.tick() {
            if let WebViewTask::Fetch {
                url,
                kind: FetchKind::CssImport { .. },
            } = task
            {
                fetched.push(url.as_str().to_string());
            }
        }
    }
    assert_eq!(fetched, vec!["https://example.test/css/b.css"]);
    assert!(wv.loader.pending_css_imports.is_empty());
}

#[test]
fn failed_import_does_not_block_the_importing_sheet() {
    let mut wv = WebView::new(
        crate::engine::layouter::types::ColorScheme::Light,
        JsPolicy::Disabled,
    );
    let sheet_url = Url::parse("https://example.test/css/main.css").unwrap();
    wv.on_css_fetched_from(
        "@import url(\"missing.css\");p { margin: 0; }".to_string(),
        &sheet_url,
    );
    assert!(wv.loader.linked_css.is_empty());

    wv.on_css_import_fetch_failed(&Url::parse("https://example.test/css/missing.css").unwrap());
    assert_eq!(wv.loader.linked_css.len(), 1);
    assert_eq!(wv.loader.linked_css[0], "p { margin: 0; }");
}

#[test]
fn shared_import_is_applied_once_across_two_sheets() {
    let mut wv = WebView::new(
        crate::engine::layouter::types::ColorScheme::Light,
        JsPolicy::Disabled,
    );
    let sheet_a = Url::parse("https://example.test/css/a.css").unwrap();
    let sheet_b = Url::parse("https://example.test/css/b.css").unwrap();
    let shared = Url::parse("https://example.test/css/shared.css").unwrap();

    wv.on_css_fetched_from(
        "@import url(\"shared.css\");a { color: a; }".to_string(),
        &sheet_a,
    );
    wv.on_css_fetched_from(
        "@import url(\"shared.css\");b { color: b; }".to_string(),
        &sheet_b,
    );

    let mut import_tasks = Vec::new();
    for _ in 0..4 {
        let tasks = wv.tick();
        for task in tasks {
            if let WebViewTask::Fetch {
                kind: FetchKind::CssImport { .. },
                ..
            } = task
            {
                import_tasks.push(());
            }
        }
    }
    // The shared URL is only requested once, even though two sheets import it.
    assert_eq!(import_tasks.len(), 1, "duplicate import fetch scheduled");

    wv.on_css_import_fetched("s { color: s; }".to_string(), &shared);
    let mut applied = wv.loader.linked_css.clone();
    applied.sort();
    assert_eq!(
        applied,
        vec![
            "s { color: s; }a { color: a; }",
            "s { color: s; }b { color: b; }"
        ]
    );
}

#[test]
fn worker_round_trip_and_terminate() {
    let mut webview = WebView::default();
    webview.on_html_fetched(
        r#"<html><body><div id="result"></div><script>
            var worker = new Worker("worker.js", { name: "echo" });
            worker.onmessage = function (e) {
                var el = document.getElementById("result");
                el.setAttribute("data-echo", String(e.data));
                if (String(e.data).indexOf("pong") === 0) worker.terminate();
            };
            worker.postMessage("ping");
        </script></body></html>"#
            .to_string(),
        Url::parse("https://example.test/page/index.html").unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(8);
    let mut fetched = false;
    loop {
        for task in webview.tick() {
            if let WebViewTask::Fetch {
                url,
                kind:
                    FetchKind::WorkerScript {
                        worker_id,
                        worker_endpoint,
                        name,
                        origin,
                        module,
                        shared_port,
                    },
            } = task
            {
                assert_eq!(url.as_str(), "https://example.test/page/worker.js");
                assert_eq!(name, "echo");
                assert_eq!(origin, "https://example.test");
                assert_ne!(worker_id, worker_endpoint);
                fetched = true;
                let response = crate::browser::core::resource_loader::BrowserResponse {
                    url: url.to_string(),
                    status: crate::platform::network::StatusCode(200),
                    status_text: "OK".to_string(),
                    body: b"self.onmessage = function (e) { postMessage('pong:' + name + ':' + e.data); };"
                        .to_vec(),
                    headers: vec![("content-type".to_string(), "text/javascript".to_string())],
                };
                webview.on_resource_fetched(
                    FetchKind::WorkerScript {
                        worker_id,
                        worker_endpoint,
                        name,
                        origin,
                        module,
                        shared_port,
                    },
                    &response,
                    &url,
                );
            }
        }
        let echoed = webview.document_info().and_then(|info| {
            info.dom.get_element_by_id("result").and_then(|node| {
                node.borrow()
                    .value
                    .get_attr("data-echo")
                    .map(str::to_string)
            })
        });
        if echoed.as_deref() == Some("pong:echo:ping") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "worker round trip did not finish (fetched={fetched})"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(fetched);
    pump_until(
        &mut webview,
        |wv| wv.workers.active_count() == 0,
        "the worker thread to terminate",
    );
}

#[test]
fn worker_script_fetch_failure_fires_error_event() {
    let mut webview = WebView::default();
    webview.on_html_fetched(
        r#"<html><body><div id="result"></div><script>
            var worker = new Worker("missing.js");
            worker.onerror = function (e) {
                document.getElementById("result").setAttribute("data-error", e.message);
            };
        </script></body></html>"#
            .to_string(),
        Url::parse("https://example.test/").unwrap(),
    );
    let fetch_task = pump_for_task(
        &mut webview,
        |task| {
            matches!(
                task,
                WebViewTask::Fetch {
                    kind: FetchKind::WorkerScript { .. },
                    ..
                }
            )
        },
        "the worker script fetch",
    );
    let (url, kind) = match fetch_task {
        WebViewTask::Fetch { url, kind } => (url, kind),
        _ => unreachable!("guarded by pump_for_task"),
    };
    let error = crate::browser::core::resource_loader::BrowserNetworkError::AnyhowError(
        anyhow::anyhow!("network down"),
    );
    webview.on_resource_fetched_failed(kind, &error, &url);
    pump_until(
        &mut webview,
        |wv| {
            wv.document_info()
                .unwrap()
                .dom
                .get_element_by_id("result")
                .is_some_and(|node| {
                    node.borrow()
                        .value
                        .get_attr("data-error")
                        .is_some_and(|message| message.contains("network down"))
                })
        },
        "the worker error event",
    );
    assert_eq!(webview.workers.active_count(), 0);
}

#[test]
fn worker_from_blob_url_and_close() {
    let mut webview = WebView::default();
    let source = "self.onmessage = function (e) { postMessage('reply:' + e.data); close(); };";
    webview.on_html_fetched(
        format!(
            r#"<html><body><div id="result"></div><script>
                var source = "{}";
                var url = URL.createObjectURL(new Blob([source], {{ type: "text/javascript" }}));
                var worker = new Worker(url);
                worker.onmessage = function (e) {{
                    document.getElementById("result").setAttribute("data-reply", String(e.data));
                }};
                worker.postMessage("hi");
            </script></body></html>"#,
            source
        ),
        Url::parse("https://example.test/").unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        for task in webview.tick() {
            if let WebViewTask::Fetch {
                url,
                kind: kind @ FetchKind::WorkerScript { .. },
            } = task
            {
                assert!(
                    url.as_str().starts_with("blob:https://example.test/"),
                    "unexpected worker URL: {url}"
                );
                let response = crate::browser::core::resource_loader::BrowserResponse {
                    url: url.to_string(),
                    status: crate::platform::network::StatusCode(200),
                    status_text: "OK".to_string(),
                    body: source.as_bytes().to_vec(),
                    headers: Vec::new(),
                };
                webview.on_resource_fetched(kind, &response, &url);
            }
        }
        let reply = webview.document_info().and_then(|info| {
            info.dom.get_element_by_id("result").and_then(|node| {
                node.borrow()
                    .value
                    .get_attr("data-reply")
                    .map(str::to_string)
            })
        });
        if reply.is_some() {
            assert_eq!(reply.as_deref(), Some("reply:hi"));
            break;
        }
        assert!(Instant::now() < deadline, "blob worker did not reply");
        std::thread::sleep(Duration::from_millis(2));
    }
    pump_until(
        &mut webview,
        |wv| wv.workers.active_count() == 0,
        "the worker thread to stop after close()",
    );
}

#[test]
fn worker_script_error_fires_error_event() {
    let mut webview = WebView::default();
    webview.on_html_fetched(
        r#"<html><body><div id="result"></div><script>
            var worker = new Worker("boom.js");
            worker.onerror = function (e) {
                document.getElementById("result").setAttribute("data-error", e.message);
                worker.terminate();
            };
        </script></body></html>"#
            .to_string(),
        Url::parse("https://example.test/").unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        for task in webview.tick() {
            if let WebViewTask::Fetch {
                url,
                kind: kind @ FetchKind::WorkerScript { .. },
            } = task
            {
                let response = crate::browser::core::resource_loader::BrowserResponse {
                    url: url.to_string(),
                    status: crate::platform::network::StatusCode(200),
                    status_text: "OK".to_string(),
                    body: b"throw new Error('worker boom');".to_vec(),
                    headers: Vec::new(),
                };
                webview.on_resource_fetched(kind, &response, &url);
            }
        }
        let error = webview.document_info().and_then(|info| {
            info.dom.get_element_by_id("result").and_then(|node| {
                node.borrow()
                    .value
                    .get_attr("data-error")
                    .map(str::to_string)
            })
        });
        if let Some(error) = error {
            assert!(error.contains("worker boom"), "unexpected error: {error}");
            break;
        }
        assert!(Instant::now() < deadline, "worker error event did not fire");
        std::thread::sleep(Duration::from_millis(2));
    }
    pump_until(
        &mut webview,
        |wv| wv.workers.active_count() == 0,
        "the worker thread to terminate",
    );
}

#[test]
fn worker_import_scripts_uses_script_fetcher() {
    let mut webview = WebView::default();
    webview.set_worker_script_fetcher(std::sync::Arc::new(|url: &str| -> Result<String, String> {
        if url == "https://example.test/helper.js" {
            Ok("globalThis.imported = 'yes';".to_string())
        } else {
            Err(format!("unexpected import URL: {url}"))
        }
    }));
    webview.on_html_fetched(
        r#"<html><body><div id="result"></div><script>
            var worker = new Worker("worker.js");
            worker.onmessage = function (e) {
                document.getElementById("result").setAttribute("data-import", String(e.data));
                worker.terminate();
            };
        </script></body></html>"#
            .to_string(),
        Url::parse("https://example.test/").unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        for task in webview.tick() {
            if let WebViewTask::Fetch {
                url,
                kind: kind @ FetchKind::WorkerScript { .. },
            } = task
            {
                let response = crate::browser::core::resource_loader::BrowserResponse {
                    url: url.to_string(),
                    status: crate::platform::network::StatusCode(200),
                    status_text: "OK".to_string(),
                    body: b"importScripts('helper.js'); postMessage('got:' + imported);".to_vec(),
                    headers: Vec::new(),
                };
                webview.on_resource_fetched(kind, &response, &url);
            }
        }
        let imported = webview.document_info().and_then(|info| {
            info.dom.get_element_by_id("result").and_then(|node| {
                node.borrow()
                    .value
                    .get_attr("data-import")
                    .map(str::to_string)
            })
        });
        if let Some(imported) = imported {
            assert_eq!(imported, "got:yes");
            break;
        }
        assert!(Instant::now() < deadline, "importScripts did not finish");
        std::thread::sleep(Duration::from_millis(2));
    }
    pump_until(
        &mut webview,
        |wv| wv.workers.active_count() == 0,
        "the worker thread to terminate",
    );
}

#[test]
fn worker_module_type_imports_and_runs() {
    let mut webview = WebView::default();
    webview.set_worker_script_fetcher(std::sync::Arc::new(|url: &str| -> Result<String, String> {
        if url == "https://example.test/dep.js" {
            Ok("export const value = 'ok';".to_string())
        } else {
            Err(format!("unexpected module URL: {url}"))
        }
    }));
    webview.on_html_fetched(
        r#"<html><body><div id="result"></div><script>
            var worker = new Worker("main.js", { type: "module" });
            worker.onmessage = function (e) {
                document.getElementById("result").setAttribute("data-module", String(e.data));
                worker.terminate();
            };
        </script></body></html>"#
            .to_string(),
        Url::parse("https://example.test/").unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        for task in webview.tick() {
            if let WebViewTask::Fetch {
                url,
                kind: kind @ FetchKind::WorkerScript { .. },
            } = task
            {
                assert!(matches!(kind, FetchKind::WorkerScript { module: true, .. }));
                let response = crate::browser::core::resource_loader::BrowserResponse {
                    url: url.to_string(),
                    status: crate::platform::network::StatusCode(200),
                    status_text: "OK".to_string(),
                    body: b"import { value } from './dep.js';\
                        var blocked = 'none';\
                        try { importScripts('x.js'); } catch (e) { blocked = e.name; }\
                        postMessage('module:' + value + ':' + blocked);"
                        .to_vec(),
                    headers: Vec::new(),
                };
                webview.on_resource_fetched(kind, &response, &url);
            }
        }
        let output = webview.document_info().and_then(|info| {
            info.dom.get_element_by_id("result").and_then(|node| {
                node.borrow()
                    .value
                    .get_attr("data-module")
                    .map(str::to_string)
            })
        });
        if let Some(output) = output {
            assert_eq!(output, "module:ok:TypeError");
            break;
        }
        assert!(Instant::now() < deadline, "module worker did not reply");
        std::thread::sleep(Duration::from_millis(2));
    }
    pump_until(
        &mut webview,
        |wv| wv.workers.active_count() == 0,
        "the module worker thread to terminate",
    );
}

#[test]
fn worker_child_round_trip() {
    let mut webview = WebView::default();
    webview.set_worker_script_fetcher(std::sync::Arc::new(|url: &str| -> Result<String, String> {
        if url == "https://example.test/child.js" {
            Ok("self.onmessage = function (e) { postMessage('child:' + e.data); };".to_string())
        } else {
            Err(format!("unexpected child worker URL: {url}"))
        }
    }));
    webview.on_html_fetched(
        r#"<html><body><div id="result"></div><script>
            var worker = new Worker("parent.js");
            worker.onmessage = function (e) {
                document.getElementById("result").setAttribute("data-child", String(e.data));
                worker.terminate();
            };
        </script></body></html>"#
            .to_string(),
        Url::parse("https://example.test/").unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        for task in webview.tick() {
            if let WebViewTask::Fetch {
                url,
                kind: kind @ FetchKind::WorkerScript { .. },
            } = task
            {
                let response = crate::browser::core::resource_loader::BrowserResponse {
                    url: url.to_string(),
                    status: crate::platform::network::StatusCode(200),
                    status_text: "OK".to_string(),
                    body: b"var child = new Worker('child.js');\
                        child.onmessage = function (e) { postMessage('parent:' + e.data); };\
                        child.postMessage('hi');"
                        .to_vec(),
                    headers: Vec::new(),
                };
                webview.on_resource_fetched(kind, &response, &url);
            }
        }
        let output = webview.document_info().and_then(|info| {
            info.dom.get_element_by_id("result").and_then(|node| {
                node.borrow()
                    .value
                    .get_attr("data-child")
                    .map(str::to_string)
            })
        });
        if let Some(output) = output {
            assert_eq!(output, "parent:child:hi");
            break;
        }
        assert!(Instant::now() < deadline, "child worker did not reply");
        std::thread::sleep(Duration::from_millis(2));
    }
    pump_until(
        &mut webview,
        |wv| wv.workers.active_count() == 0,
        "the parent worker thread to terminate",
    );
}

#[test]
fn worker_module_dynamic_import() {
    let mut webview = WebView::default();
    webview.set_worker_script_fetcher(std::sync::Arc::new(|url: &str| -> Result<String, String> {
        if url == "https://example.test/lazy.js" {
            Ok("export const value = 'lazy';".to_string())
        } else {
            Err(format!("unexpected dynamic module URL: {url}"))
        }
    }));
    webview.on_html_fetched(
        r#"<html><body><div id="result"></div><script>
            var worker = new Worker("main.js", { type: "module" });
            worker.onmessage = function (e) {
                document.getElementById("result").setAttribute("data-dynamic", String(e.data));
                worker.terminate();
            };
        </script></body></html>"#
            .to_string(),
        Url::parse("https://example.test/").unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        for task in webview.tick() {
            if let WebViewTask::Fetch {
                url,
                kind: kind @ FetchKind::WorkerScript { .. },
            } = task
            {
                let response = crate::browser::core::resource_loader::BrowserResponse {
                    url: url.to_string(),
                    status: crate::platform::network::StatusCode(200),
                    status_text: "OK".to_string(),
                    body: b"import('./lazy.js').then(function (m) { postMessage('dynamic:' + m.value); });"
                        .to_vec(),
                    headers: Vec::new(),
                };
                webview.on_resource_fetched(kind, &response, &url);
            }
        }
        let output = webview.document_info().and_then(|info| {
            info.dom.get_element_by_id("result").and_then(|node| {
                node.borrow()
                    .value
                    .get_attr("data-dynamic")
                    .map(str::to_string)
            })
        });
        if let Some(output) = output {
            assert_eq!(output, "dynamic:lazy");
            break;
        }
        assert!(Instant::now() < deadline, "dynamic import did not reply");
        std::thread::sleep(Duration::from_millis(2));
    }
    pump_until(
        &mut webview,
        |wv| wv.workers.active_count() == 0,
        "the module worker thread to terminate",
    );
}

#[test]
fn worker_module_child_round_trip() {
    let mut webview = WebView::default();
    webview.set_worker_script_fetcher(std::sync::Arc::new(|url: &str| -> Result<String, String> {
        if url == "https://example.test/child.js" {
            Ok("self.onmessage = function (e) { postMessage('child:' + e.data); };".to_string())
        } else {
            Err(format!("unexpected child worker URL: {url}"))
        }
    }));
    webview.on_html_fetched(
        r#"<html><body><div id="result"></div><script>
            var worker = new Worker("main.js", { type: "module" });
            worker.onmessage = function (e) {
                document.getElementById("result").setAttribute("data-module-child", String(e.data));
                worker.terminate();
            };
        </script></body></html>"#
            .to_string(),
        Url::parse("https://example.test/").unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        for task in webview.tick() {
            if let WebViewTask::Fetch {
                url,
                kind: kind @ FetchKind::WorkerScript { .. },
            } = task
            {
                let response = crate::browser::core::resource_loader::BrowserResponse {
                    url: url.to_string(),
                    status: crate::platform::network::StatusCode(200),
                    status_text: "OK".to_string(),
                    body: b"var child = new Worker('child.js');\
                        child.onmessage = function (e) { postMessage('mod-child:' + e.data); };\
                        child.postMessage('hi');"
                        .to_vec(),
                    headers: Vec::new(),
                };
                webview.on_resource_fetched(kind, &response, &url);
            }
        }
        let output = webview.document_info().and_then(|info| {
            info.dom.get_element_by_id("result").and_then(|node| {
                node.borrow()
                    .value
                    .get_attr("data-module-child")
                    .map(str::to_string)
            })
        });
        if let Some(output) = output {
            assert_eq!(output, "mod-child:child:hi");
            break;
        }
        assert!(
            Instant::now() < deadline,
            "module child worker did not reply"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
    pump_until(
        &mut webview,
        |wv| wv.workers.active_count() == 0,
        "the module parent worker thread to terminate",
    );
}

#[test]
fn worker_child_error_fires_error_event() {
    let mut webview = WebView::default();
    webview.set_worker_script_fetcher(std::sync::Arc::new(|url: &str| -> Result<String, String> {
        if url == "https://example.test/bad.js" {
            Ok("throw new Error('child boom');".to_string())
        } else {
            Err(format!("unexpected child error URL: {url}"))
        }
    }));
    webview.on_html_fetched(
        r#"<html><body><div id="result"></div><script>
            var worker = new Worker("parent.js");
            worker.onmessage = function (e) {
                document.getElementById("result").setAttribute("data-child-error", String(e.data));
                worker.terminate();
            };
        </script></body></html>"#
            .to_string(),
        Url::parse("https://example.test/").unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        for task in webview.tick() {
            if let WebViewTask::Fetch {
                url,
                kind: kind @ FetchKind::WorkerScript { .. },
            } = task
            {
                let response = crate::browser::core::resource_loader::BrowserResponse {
                    url: url.to_string(),
                    status: crate::platform::network::StatusCode(200),
                    status_text: "OK".to_string(),
                    body: b"var child = new Worker('bad.js');\
                        child.onerror = function (e) { postMessage('child-error:' + e.message); };"
                        .to_vec(),
                    headers: Vec::new(),
                };
                webview.on_resource_fetched(kind, &response, &url);
            }
        }
        let output = webview.document_info().and_then(|info| {
            info.dom.get_element_by_id("result").and_then(|node| {
                node.borrow()
                    .value
                    .get_attr("data-child-error")
                    .map(str::to_string)
            })
        });
        if let Some(output) = output {
            assert!(
                output.contains("child-error:"),
                "unexpected event: {output}"
            );
            assert!(
                output.contains("child boom"),
                "unexpected message: {output}"
            );
            break;
        }
        assert!(Instant::now() < deadline, "child error event did not fire");
        std::thread::sleep(Duration::from_millis(2));
    }
    pump_until(
        &mut webview,
        |wv| wv.workers.active_count() == 0,
        "the parent worker thread to terminate",
    );
}

#[derive(Default)]
struct RecordingSinkState {
    calls: Vec<&'static str>,
    finished: bool,
    current: f32,
    duration: f32,
    seek_positions: Vec<f32>,
}

struct RecordingMediaSink {
    state: Arc<std::sync::Mutex<RecordingSinkState>>,
}

impl crate::engine::bridge::audio::AudioSink for RecordingMediaSink {
    fn preload(&self, _data: &[u8]) -> Result<(), crate::engine::bridge::audio::AudioError> {
        self.state.lock().unwrap().calls.push("preload");
        Ok(())
    }

    fn play(
        &self,
        _source: &str,
        _data: Option<&[u8]>,
    ) -> Result<(), crate::engine::bridge::audio::AudioError> {
        self.state.lock().unwrap().calls.push("play");
        Ok(())
    }

    fn pause(&self) -> Result<(), crate::engine::bridge::audio::AudioError> {
        self.state.lock().unwrap().calls.push("pause");
        Ok(())
    }

    fn resume(&self) -> Result<(), crate::engine::bridge::audio::AudioError> {
        self.state.lock().unwrap().calls.push("resume");
        Ok(())
    }

    fn seek(&self, seconds: f32) -> Result<(), crate::engine::bridge::audio::AudioError> {
        let mut state = self.state.lock().unwrap();
        state.calls.push("seek");
        state.seek_positions.push(seconds);
        let duration = state.duration;
        state.current = if duration > 0.0 {
            seconds.min(duration)
        } else {
            seconds
        };
        Ok(())
    }

    fn current_seconds(&self) -> f32 {
        self.state.lock().unwrap().current
    }

    fn duration_seconds(&self) -> f32 {
        self.state.lock().unwrap().duration
    }

    fn is_finished(&self) -> bool {
        self.state.lock().unwrap().finished
    }
}

struct RecordingMediaSinkFactory {
    state: Arc<std::sync::Mutex<RecordingSinkState>>,
}

impl AudioSinkFactory for RecordingMediaSinkFactory {
    fn create(&self) -> Arc<dyn crate::engine::bridge::audio::AudioSink> {
        Arc::new(RecordingMediaSink {
            state: Arc::clone(&self.state),
        })
    }
}

fn media_attribute(webview: &WebView, name: &str) -> Option<String> {
    webview.document_info().and_then(|info| {
        info.dom
            .get_element_by_id("result")
            .and_then(|node| node.borrow().value.get_attr(name).map(str::to_string))
    })
}

#[test]
fn script_current_time_assignment_seeks_the_audio_component() {
    let state = Arc::new(std::sync::Mutex::new(RecordingSinkState {
        duration: 1.5,
        ..Default::default()
    }));
    let mut webview = WebView::default();
    webview.layout.audio_sinks = Arc::new(RecordingMediaSinkFactory {
        state: Arc::clone(&state),
    });
    webview.on_html_fetched(
        r#"<html><body>
            <audio id="a" src="song.mp3"></audio>
            <div id="result"></div>
            <script>
                var a = document.getElementById("a");
                a.addEventListener("loadedmetadata", function () {
                    a.currentTime = 0.75;
                });
                a.play();
            </script>
        </body></html>"#
            .to_string(),
        Url::parse("https://example.test/").unwrap(),
    );
    pump_until(
        &mut webview,
        |_| state.lock().unwrap().calls.contains(&"play"),
        "script play() to reach the audio component",
    );
    pump_until(
        &mut webview,
        |_| {
            let state = state.lock().unwrap();
            state.seek_positions == vec![0.75] && (state.current - 0.75).abs() < 0.001
        },
        "script currentTime assignment to seek the audio component",
    );
    webview.run_test_script(
        "document.getElementById('result').setAttribute('data-time', String(document.getElementById('a').currentTime));",
        Some("read currentTime"),
    );
    pump_until(
        &mut webview,
        |wv| media_attribute(wv, "data-time").as_deref() == Some("0.75"),
        "the sought position to be visible to the script",
    );
}

#[test]
fn script_media_playback_reaches_the_audio_component_and_syncs_state() {
    let state = Arc::new(std::sync::Mutex::new(RecordingSinkState {
        duration: 1.5,
        ..Default::default()
    }));
    let mut webview = WebView::default();
    webview.layout.audio_sinks = Arc::new(RecordingMediaSinkFactory {
        state: Arc::clone(&state),
    });
    webview.on_html_fetched(
        r#"<html><body>
            <audio id="a" src="song.mp3"></audio>
            <div id="result"></div>
            <script>
                var a = document.getElementById("a");
                a.addEventListener("loadedmetadata", function () {
                    document.getElementById("result").setAttribute("data-meta", String(a.duration));
                });
                a.addEventListener("ended", function () {
                    document.getElementById("result").setAttribute("data-ended", "yes");
                });
                a.play();
            </script>
        </body></html>"#
            .to_string(),
        Url::parse("https://example.test/").unwrap(),
    );
    pump_until(
        &mut webview,
        |_| state.lock().unwrap().calls.contains(&"play"),
        "script play() to reach the audio component",
    );
    pump_until(
        &mut webview,
        |wv| media_attribute(wv, "data-meta").as_deref() == Some("1.5"),
        "loadedmetadata and duration to reach the script",
    );

    {
        let mut state = state.lock().unwrap();
        state.finished = true;
        state.current = state.duration;
    }
    pump_until(
        &mut webview,
        |wv| {
            let _ = wv.needs_redraw();
            media_attribute(wv, "data-ended").as_deref() == Some("yes")
        },
        "the ended event to reach the script",
    );
}
