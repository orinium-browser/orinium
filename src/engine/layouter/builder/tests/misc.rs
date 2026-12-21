use super::*;
use crate::engine::html::parser::ShadowRootMode;
use crate::engine::layouter::types::ColorScheme;
use crate::engine::tree::TreeNode;
use std::borrow::Cow;
use std::rc::Rc;

#[test]
fn inline_flow_ignores_comment_boxes() {
    let (root, _) = layout_and_info_for("<div>#<!-- -->190</div>", "");
    let line = body_layout_children(&root);
    assert_eq!(line.len(), 2, "only the two text nodes form boxes");
    assert!(line.iter().all(|item| item.custom_child().is_some()));
}

#[test]
fn inline_flow_keeps_custom_elements_inline_unless_styled() {
    let (root, _) = layout_and_info_for(
        "<div>opened <x-date>today</x-date><x-panel>details</x-panel></div>",
        "x-panel { display: block }",
    );
    let line = body_layout_children(&root);
    let outer = |index: usize| line[index].node().unwrap().style().display.outer();
    assert_eq!(outer(1), Some(OuterDisplay::Inline));
    assert_eq!(outer(2), Some(OuterDisplay::Block));
}

#[test]
fn inline_flow_around_blocks_does_not_add_empty_lines() {
    let (mut root, _) = layout_and_info_for(
        "<div><x-wrap><div class='item'></div></x-wrap><div>next</div></div>",
        "body { line-height: 20px } .item { height: 12px }",
    );
    ui_layout::LayoutEngine::layout(&mut root, 800.0, 600.0);
    let items = body_layout_children(&root);
    let following = items[1].node().unwrap().layout_box.iter().next().unwrap();
    assert_eq!(following.border_box.y, 12.0);
}

#[test]
fn normalize_whitespace_collapses_css_whitespace_only() {
    let normal = |s| normalize_whitespace(s, WhiteSpace::Normal);
    assert_eq!(normal("a  b\tc\nd"), "a b c d");
    assert_eq!(normal("a\u{a0}b"), "a\u{a0}b");
    assert_eq!(normal("\u{2007}\u{2007}"), "\u{2007}\u{2007}");
    assert_eq!(normal(" a\n\t b "), " a b ");
}

#[test]
fn normalize_whitespace_normalizes_segment_breaks() {
    let normal = |s| normalize_whitespace(s, WhiteSpace::Normal);
    let pre = |s| normalize_whitespace(s, WhiteSpace::Pre);
    assert_eq!(normal("a\r\nb"), "a b");
    assert_eq!(normal("a\rb"), "a b");
    assert_eq!(normal("a\u{c}b"), "a b");
    assert_eq!(pre("a\r\nb"), "a\nb");
    assert_eq!(pre("a\rb"), "a\nb");
    assert_eq!(pre("a\u{c}b"), "a\nb");
}

#[test]
fn normalize_whitespace_pre_line_keeps_trailing_newline() {
    let pre_line = |s| normalize_whitespace(s, WhiteSpace::PreLine);
    assert_eq!(pre_line("a\nb\n"), "a\nb\n");
    assert_eq!(pre_line("a\nb\n\n"), "a\nb\n\n");
    assert_eq!(pre_line("\n"), "\n");
    assert_eq!(pre_line("a  b\nc\n"), "a b\nc\n");
}

#[test]
fn normalize_whitespace_pre_wrap_preserves_newlines() {
    assert_eq!(
        normalize_whitespace("a\nb\n", WhiteSpace::PreWrap),
        "a\nb\n"
    );
    assert_eq!(
        normalize_whitespace("a  b\tc", WhiteSpace::BreakSpaces),
        "a  b\tc"
    );
    assert_eq!(normalize_whitespace("a\n\nb", WhiteSpace::Nowrap), "a b");
}

#[test]
fn normalize_whitespace_borrows_text_that_needs_no_rewrite() {
    // Already-collapsed text is returned without allocating.
    assert!(matches!(
        normalize_whitespace("plain text", WhiteSpace::Normal),
        Cow::Borrowed(_)
    ));
    assert!(matches!(
        normalize_whitespace("a b c", WhiteSpace::Nowrap),
        Cow::Borrowed(_)
    ));
    assert!(matches!(
        normalize_whitespace("a\nb\n", WhiteSpace::PreWrap),
        Cow::Borrowed(_)
    ));
    // A single leading/trailing space survives the original algorithm, so it
    // is not considered a rewrite either.
    assert!(matches!(
        normalize_whitespace(" a b ", WhiteSpace::Normal),
        Cow::Borrowed(_)
    ));
    assert!(matches!(
        normalize_whitespace("", WhiteSpace::Normal),
        Cow::Borrowed(_)
    ));
}

#[test]
fn normalize_whitespace_owns_text_that_needs_a_rewrite() {
    assert!(matches!(
        normalize_whitespace("a  b", WhiteSpace::Normal),
        Cow::Owned(_)
    ));
    assert!(matches!(
        normalize_whitespace("a\tb", WhiteSpace::Normal),
        Cow::Owned(_)
    ));
    assert!(matches!(
        normalize_whitespace("a\r\nb", WhiteSpace::Normal),
        Cow::Owned(_)
    ));
    assert!(matches!(
        normalize_whitespace("a\r\nb", WhiteSpace::Pre),
        Cow::Owned(_)
    ));
    assert!(matches!(
        normalize_whitespace("a\nb\n", WhiteSpace::PreLine),
        Cow::Owned(_)
    ));
}

#[test]
fn normalize_whitespace_fast_path_matches_the_full_pass() {
    let samples = [
        "",
        " ",
        "  ",
        "a",
        "a b",
        " a b ",
        "a  b",
        "a\tb",
        "a\nb",
        "a\r\nb",
        "a\rb",
        "a\x0cb",
        "a\n\nb",
        "a \t\n b",
        "\n",
        "\r\n",
        "a\u{a0}b",
        "a\u{2007}b",
        "a b\nc d",
    ];
    let modes = [
        WhiteSpace::Normal,
        WhiteSpace::Nowrap,
        WhiteSpace::Pre,
        WhiteSpace::PreWrap,
        WhiteSpace::PreLine,
        WhiteSpace::BreakSpaces,
    ];
    for &mode in &modes {
        for sample in samples {
            let optimized = normalize_whitespace(sample, mode);
            let reference = reference_normalize_whitespace(sample, mode);
            assert_eq!(
                optimized, reference,
                "mismatch for {sample:?} under {mode:?}"
            );
        }
    }
}

/// The pre-optimization implementation, kept as the oracle for the fast path.
fn reference_normalize_whitespace(text: &str, white_space: WhiteSpace) -> String {
    let text = text.replace("\r\n", "\n");
    let text = text.replace(['\r', '\x0c'], "\n");

    let mut result = String::new();
    let mut prev_was_space = false;

    for c in text.chars() {
        match white_space {
            WhiteSpace::Normal | WhiteSpace::Nowrap => {
                if c == ' ' || c == '\t' || c == '\n' || c == '\r' || c == '\x0c' {
                    if !prev_was_space {
                        result.push(' ');
                    }
                    prev_was_space = true;
                } else {
                    result.push(c);
                    prev_was_space = false;
                }
            }
            WhiteSpace::Pre | WhiteSpace::PreWrap | WhiteSpace::BreakSpaces => {
                result.push(c);
                prev_was_space = false;
            }
            WhiteSpace::PreLine => {
                if c == '\n' {
                    result.push('\n');
                    prev_was_space = false;
                } else if c == ' ' || c == '\t' || c == '\r' || c == '\x0c' {
                    if !prev_was_space {
                        result.push(' ');
                    }
                    prev_was_space = true;
                } else {
                    result.push(c);
                    prev_was_space = false;
                }
            }
        }
    }

    result
}

#[test]
fn is_collapsible_whitespace_info_preserves_pre_modes() {
    use crate::engine::layouter::types::{InfoNode, NodeKind, TextFlowStyle};

    let text_info = |white_space: WhiteSpace| InfoNode {
        kind: NodeKind::Text {
            text: "  \n  ".to_string(),
            style: Default::default(),
            flow_style: TextFlowStyle {
                white_space,
                ..Default::default()
            },
            text_id: 0,
        },
        children: Vec::new(),
        dom_id: None,
    };

    // Normal and Nowrap collapse whitespace-only text.
    assert!(is_collapsible_whitespace_info(
        &text_info(WhiteSpace::Normal),
        WhiteSpace::Normal
    ));
    assert!(is_collapsible_whitespace_info(
        &text_info(WhiteSpace::Nowrap),
        WhiteSpace::Nowrap
    ));

    // Preserved-whitespace modes keep whitespace even when it is whitespace-only.
    assert!(!is_collapsible_whitespace_info(
        &text_info(WhiteSpace::Pre),
        WhiteSpace::Pre
    ));
    assert!(!is_collapsible_whitespace_info(
        &text_info(WhiteSpace::PreWrap),
        WhiteSpace::PreWrap
    ));
    assert!(!is_collapsible_whitespace_info(
        &text_info(WhiteSpace::BreakSpaces),
        WhiteSpace::BreakSpaces
    ));
    // PreLine also preserves whitespace (segment breaks are preserved).
    assert!(!is_collapsible_whitespace_info(
        &text_info(WhiteSpace::PreLine),
        WhiteSpace::PreLine
    ));
}

#[test]
fn is_collapsible_whitespace_info_non_text_is_not_collapsible() {
    use crate::engine::layouter::types::{InfoNode, NodeKind, WhiteSpace};

    let container_info = InfoNode {
        kind: NodeKind::Container {
            scroll_x: false,
            scroll_y: false,
            scroll_offset_x: 0.0,
            scroll_offset_y: 0.0,
            style: Default::default(),
            role: ContainerRole::Normal,
        },
        children: Vec::new(),
        dom_id: None,
    };

    assert!(!is_collapsible_whitespace_info(
        &container_info,
        WhiteSpace::Normal
    ));
    assert!(!is_collapsible_whitespace_info(
        &container_info,
        WhiteSpace::Pre
    ));
}

#[test]
fn shadow_dom_slot_projection_does_not_panic() {
    use crate::engine::tree::TreeNode as _;

    // Build: <html><body><div id="host"></div></body></html> with shadow root + slot
    let html = TreeNode::new(HtmlNodeType::Document);
    let body = TreeNode::new(HtmlNodeType::Element {
        tag_name: "body".to_string(),
        attributes: Vec::new(),
    });
    let host = TreeNode::new(HtmlNodeType::Element {
        tag_name: "div".to_string(),
        attributes: vec![crate::engine::html::parser::OwnedAttribute {
            name: "id".to_string(),
            value: "host".to_string(),
        }],
    });
    TreeNode::add_child(&html, Rc::clone(&body));
    TreeNode::add_child(&body, Rc::clone(&host));

    // Light DOM child assigned to slot
    let light_div = TreeNode::new(HtmlNodeType::Element {
        tag_name: "div".to_string(),
        attributes: vec![crate::engine::html::parser::OwnedAttribute {
            name: "slot".to_string(),
            value: "items".to_string(),
        }],
    });
    TreeNode::add_child(&host, Rc::clone(&light_div));

    // Shadow root attached to host
    let shadow_root = TreeNode::new(HtmlNodeType::ShadowRoot {
        mode: ShadowRootMode::Open,
        id: 1,
    });
    TreeNode::add_child(&host, Rc::clone(&shadow_root));

    // <slot name="items"> inside shadow tree
    let slot = TreeNode::new(HtmlNodeType::Element {
        tag_name: "slot".to_string(),
        attributes: vec![crate::engine::html::parser::OwnedAttribute {
            name: "name".to_string(),
            value: "items".to_string(),
        }],
    });
    TreeNode::add_child(&shadow_root, Rc::clone(&slot));

    // Fallback content inside slot
    let fallback_div = TreeNode::new(HtmlNodeType::Element {
        tag_name: "div".to_string(),
        attributes: Vec::new(),
    });
    TreeNode::add_child(&slot, Rc::clone(&fallback_div));

    let dom = crate::engine::html::DomTree::from_root(Rc::clone(&html));
    let resolved = crate::engine::layouter::css_resolver::ResolvedStyles::default();
    let (_layout, _info) = build_layout_and_info(
        &dom.root,
        &resolved,
        Arc::new(FallbackTextMeasurer),
        Arc::new(crate::engine::bridge::audio::NullAudioSinkFactory),
        crate::engine::layouter::builder::InheritedCss::default(),
        crate::engine::css::matcher::ElementChain::default(),
        ColorScheme::Light,
        crate::engine::html::ScriptingMode::default(),
        (0.0, 0.0),
    );
    // If we reach here without panicking, the test passes.
}

#[test]
fn whitespace_around_inert_templates_does_not_give_an_empty_block_height() {
    let html = "<div>\n  <template><p>unused</p></template>\n</div>";
    let (_, info) = layout_and_info_for(html, "div { display:block }");
    assert_eq!(count_whitespace_text_info(&info), 0);
    let (_, pre) = layout_and_info_for(html, "div { display:block; white-space:pre }");
    assert!(count_whitespace_text_info(&pre) > 0);
    let (_, inline) = layout_and_info_for("a<span> </span>b", "span { display:inline }");
    assert_eq!(count_whitespace_text_info(&inline), 1);
}

#[test]
fn block_spacing_uses_both_sides_and_respects_longhand_order() {
    let (layout, _) = layout_and_info_for(
        "<div>x</div><p>after</p>",
        "div { padding:12px; padding-block:0; margin-block:5px 8px; margin-block-end:9px }",
    );
    let spacing = &body_layout_children(&layout)
        .iter()
        .find_map(|child| child.node())
        .expect("div")
        .style()
        .spacing;
    assert_eq!(spacing.padding_top, Length::Px(0.0));
    assert_eq!(spacing.padding_bottom, Length::Px(0.0));
    assert_eq!(spacing.padding_left, Length::Px(12.0));
    assert_eq!(spacing.margin_top, LengthOrAuto::Length(Length::Px(5.0)));
    assert_eq!(spacing.margin_bottom, LengthOrAuto::Length(Length::Px(9.0)));
}

#[test]
fn block_spacing_follows_vertical_writing_mode_even_when_declared_last() {
    let (layout, _) = layout_and_info_for(
        "<div>x</div><p>after</p>",
        "div { padding-block:1px 2px; padding-block-start:3px; margin-block:auto 4px; writing-mode:vertical-rl }",
    );
    let spacing = &body_layout_children(&layout)
        .iter()
        .find_map(|child| child.node())
        .expect("div")
        .style()
        .spacing;
    assert_eq!(spacing.padding_right, Length::Px(3.0));
    assert_eq!(spacing.padding_left, Length::Px(2.0));
    assert_eq!(spacing.margin_right, LengthOrAuto::Auto);
    assert_eq!(spacing.margin_left, LengthOrAuto::Length(Length::Px(4.0)));
}

#[test]
fn em_margin_uses_the_elements_own_font_size() {
    // `em` lengths resolve against the element's own `font-size` (CSS 2.1
    // §4.3.2) even when `font-size` comes later in the same block.
    let (layout, _) = layout_and_info_for(
        "<div id=\"a\">x</div><div id=\"b\">y</div>",
        "body { margin: 0 } div { width: 100px; margin-left: .5em; font-size: 10px }",
    );

    let child = body_layout_children(&layout)
        .iter()
        .find_map(|child| child.node())
        .expect("block child");
    assert_eq!(
        child.style().spacing.margin_left,
        LengthOrAuto::Length(Length::Px(5.0)),
        "0.5em of the element's own 10px font, not the parent's 16px"
    );
}

#[test]
fn img_keeps_its_aspect_ratio_in_inline_layout() {
    let mut images = std::collections::HashMap::new();
    let image = crate::engine::renderer_model::Image::from_rgba(200, 100, vec![255; 200 * 100 * 4])
        .expect("image");
    images.insert("x.png".to_string(), image);

    let (mut layout, _) = layout_and_info_with_images(
        "<div><img src=\"x.png\" style=\"width:100px\"></div><div><img src=\"x.png\"></div>",
        "body { margin: 0 }",
        &images,
    );
    ui_layout::LayoutEngine::layout(&mut layout, 800.0, 600.0);

    let children = body_layout_children(&layout);
    let sized = children[0]
        .node()
        .and_then(|div| div.children.iter().find_map(|child| child.node()))
        .expect("img");
    assert_eq!(sized.layout_box.width_box(), 100.0);
    assert_eq!(sized.layout_box.height_box(), 50.0);

    let auto = children[1]
        .node()
        .and_then(|div| div.children.iter().find_map(|child| child.node()))
        .expect("img");
    assert_eq!(auto.layout_box.width_box(), 200.0);
    assert_eq!(auto.layout_box.height_box(), 100.0);
}

#[test]
fn img_uses_the_final_content_box_for_its_intrinsic_ratio() {
    let image = crate::engine::renderer_model::Image::from_rgba(200, 100, vec![255; 200 * 100 * 4])
        .unwrap();
    let images = std::collections::HashMap::from([("x.png".to_string(), image)]);
    let cases = [
        ("width:120px", "max-width:50%", (60.0, 30.0)),
        ("width:400px", "min-width:75%", (300.0, 150.0)),
        ("height:120px", "max-height:50%", (120.0, 60.0)),
        ("", "height:120px;max-height:60px", (120.0, 60.0)),
        ("height:80px", "height:50%", (80.0, 40.0)),
        ("width:400px", "width:50%;max-width:50%", (200.0, 100.0)),
        (
            "",
            "width:100px;padding:10px;box-sizing:border-box",
            (80.0, 40.0),
        ),
        (
            "",
            "max-width:60px;padding:10px;box-sizing:border-box",
            (40.0, 20.0),
        ),
        (
            "display:flex;width:120px;align-items:start",
            "width:200px;min-width:0",
            (120.0, 60.0),
        ),
        (
            "display:flex;width:400px;align-items:start",
            "flex-grow:1",
            (400.0, 200.0),
        ),
        (
            "display:grid;grid-template-columns:100px",
            "width:100%",
            (100.0, 50.0),
        ),
        (
            "display:grid;grid-template-columns:300px",
            "height:50px",
            (100.0, 50.0),
        ),
        // Two explicit dimensions take precedence over the natural ratio.
        ("", "width:120px;height:45px", (120.0, 45.0)),
    ];
    for display in ["inline-block", "block"] {
        for (parent, style, expected) in cases {
            let (mut layout, _) = layout_and_info_with_images(
                r#"<div><img src="x.png"></div><p>end</p>"#,
                &format!("div {{ {parent} }} img {{ display:{display}; {style} }}"),
                &images,
            );
            ui_layout::LayoutEngine::layout(&mut layout, 800.0, 600.0);
            let div = body_layout_children(&layout)[0].node().expect("div");
            let img = div.children[0].node().expect("img");
            let content = img.layout_box.iter().next().unwrap().content_box;
            assert_eq!(content.size(), expected, "{parent} / {display} / {style}");
        }
    }
}

#[test]
fn min_content_grid_uses_the_constrained_image_contribution() {
    let image =
        crate::engine::renderer_model::Image::from_rgba(100, 50, vec![255; 100 * 50 * 4]).unwrap();
    let images = std::collections::HashMap::from([("x.png".to_string(), image)]);
    let (mut layout, _) = layout_and_info_with_images(
        r#"<div><img src="x.png"></div><p>end</p>"#,
        "div { display:grid; width:min-content; border:5px solid red } img { min-height:70px }",
        &images,
    );
    for _ in 0..3 {
        ui_layout::LayoutEngine::layout(&mut layout, 800.0, 600.0);
        if !constrain_auto_grid_track_items(&mut layout) {
            break;
        }
    }
    let grid = body_layout_children(&layout)[0].node().unwrap();
    assert_eq!(grid.layout_box.width_box(), 150.0);
}

#[test]
fn img_resizes_its_auto_grid_row_when_the_column_width_changes() {
    let image = crate::engine::renderer_model::Image::from_rgba(200, 100, vec![255; 200 * 100 * 4])
        .unwrap();
    let images = std::collections::HashMap::from([("x.png".to_string(), image)]);
    let (mut layout, _) = layout_and_info_with_images(
        r#"<div><img src="x.png"></div><p>end</p>"#,
        "body { margin:0 } div { display:grid; grid-template-columns:50% } img { width:100%; height:auto }",
        &images,
    );
    for width in [600.0, 200.0, 800.0] {
        for _ in 0..3 {
            ui_layout::LayoutEngine::layout(&mut layout, width, 600.0);
            if !constrain_auto_grid_track_items(&mut layout) {
                break;
            }
        }
        let grid = body_layout_children(&layout)[0].node().expect("div");
        let img = grid.children[0].node().expect("img");
        assert_eq!(img.layout_box.width_box(), width / 2.0);
        assert_eq!(img.layout_box.height_box(), width / 4.0);
        assert_eq!(grid.layout_box.height_box(), width / 4.0);
    }
}

#[test]
fn img_derives_the_auto_axis_from_the_definite_one() {
    let mut images = std::collections::HashMap::new();
    let image = crate::engine::renderer_model::Image::from_rgba(200, 100, vec![255; 200 * 100 * 4])
        .expect("image");
    images.insert("x.png".to_string(), image);
    let small = crate::engine::renderer_model::Image::from_rgba(40, 20, vec![255; 40 * 20 * 4])
        .expect("image");
    images.insert("s.png".to_string(), small);

    let cases = [
        (
            "100px",
            "<img src=\"x.png\" style=\"width:100%\">",
            (100.0, 50.0),
        ),
        (
            "100px",
            "<img src=\"x.png\" style=\"height:50px\">",
            (100.0, 50.0),
        ),
        (
            "100px",
            "<img src=\"x.png\" style=\"width:100px;padding:10px\">",
            (120.0, 70.0),
        ),
        // A `max-width` alone does not stretch an image that already fits.
        (
            "400px",
            "<img src=\"x.png\" style=\"max-width:100%\">",
            (200.0, 100.0),
        ),
        // A clamped width re-derives the height from the ratio (CSS 2.1 §10.4).
        (
            "100px",
            "<img src=\"x.png\" style=\"max-width:50px\">",
            (50.0, 25.0),
        ),
        (
            "400px",
            "<img src=\"x.png\" style=\"width:60%\">",
            (240.0, 120.0),
        ),
        // The element's box is its content box; the line strut must not
        // stretch an image that is shorter than the line.
        (
            "400px",
            "<img src=\"s.png\" style=\"width:16px\">",
            (16.0, 8.0),
        ),
        ("400px", "<img src=\"s.png\">", (40.0, 20.0)),
    ];

    for (width, markup, expected) in cases {
        let (mut layout, _) = layout_and_info_with_images(
            &format!("<div style=\"width:{width}\">{markup}</div><div><img src=\"x.png\"></div>"),
            "body { margin: 0 }",
            &images,
        );
        ui_layout::LayoutEngine::layout(&mut layout, 800.0, 600.0);
        let img = body_layout_children(&layout)[0]
            .node()
            .and_then(|div| div.children.iter().find_map(|child| child.node()))
            .expect("img");
        assert_eq!(
            (img.layout_box.width_box(), img.layout_box.height_box()),
            expected,
            "{markup}"
        );
    }
}

#[test]
fn font_shorthand_keeps_its_source_order_against_line_height() {
    // `font` also sets `line-height`, and a later declaration of the same
    // property wins in the cascade. Moving `font` to the front of the block
    // (to make `em` lengths resolve early) must not flip this.
    let (mut layout, _) = layout_and_info_for(
        "<p>x</p><p>y</p>",
        "body { margin: 0 } p { margin: 0; line-height: 3; font: 20px/1.25 sans-serif }",
    );
    ui_layout::LayoutEngine::layout(&mut layout, 800.0, 600.0);

    let paragraph = body_layout_children(&layout)
        .iter()
        .find_map(|child| child.node())
        .expect("paragraph");
    assert_eq!(
        paragraph.layout_box.height_box(),
        25.0,
        "the `font` shorthand's `20px/1.25` wins over the earlier `line-height: 3`"
    );
}

#[test]
fn em_lengths_after_a_font_shorthand_use_its_font_size() {
    // `font: 20px/1.5 ...` also sets `font-size`, so the `1em` padding resolves
    // to 20px even when the declaration block is applied in source order.
    let (mut layout, _) = layout_and_info_for(
        "<p>x</p><div id=\"d\">y</div>",
        "body { margin: 0 } p { margin: 0 } \
         div#d { padding-top: 1em; font: 20px/1.5 sans-serif }",
    );
    ui_layout::LayoutEngine::layout(&mut layout, 800.0, 600.0);

    let div = body_layout_children(&layout)
        .iter()
        .filter_map(|child| child.node())
        .next_back()
        .expect("div");
    assert_eq!(
        div.layout_box.height_box(),
        50.0,
        "`1em` of the 20px font plus the 30px line"
    );
}

#[test]
fn display_contents_promotes_children_into_parent() {
    let (layout, info) = layout_and_info_for(
        "<div class=\"wrap\"><header>h</header><main>m</main><footer>f</footer></div>",
        "body { display: flex; flex-direction: column; margin: 0 } .wrap { display: contents } header { height: 10px } main { height: 20px } footer { height: 30px }",
    );

    let children = body_layout_children(&layout);
    // The `display: contents` wrapper must not leave a box of its own: its
    // children are promoted into the body's formatting context.
    assert_eq!(children.len(), 3, "wrap's children promoted");

    // The info tree mirrors the promoted layout tree: every promoted child
    // has a matching info node somewhere under the body.
    fn count_containers(n: &InfoNode) -> usize {
        let here = matches!(n.kind, NodeKind::Container { .. }) as usize;
        here + n.children.iter().map(count_containers).sum::<usize>()
    }
    // Root is <html>; its body child is the real document body.
    let promoted = count_containers(&info);
    assert!(promoted >= 4, "promoted children present in info tree");
}

#[test]
fn grid_auto_margin_does_not_fold_trailing_empty_track_into_free_space() {
    let (mut layout, info) = layout_and_info_for(
        r#"<div class="grid"><div class="side">s</div><div class="main">m</div></div>"#,
        "body { margin: 0 } .grid { display: grid; grid-template-columns: 100px 1fr 100px; width: 800px } .main { margin: 0 auto; width: 100% }",
    );
    ui_layout::LayoutEngine::layout(&mut layout, 800.0, 600.0);
    fn dump(n: &ui_layout::LayoutNode, depth: usize) {
        let w = n
            .layout_box
            .iter()
            .next()
            .map(|b| b.border_box.width)
            .unwrap_or(0.0);
        let x = n
            .layout_box
            .iter()
            .next()
            .map(|b| b.border_box.x)
            .unwrap_or(0.0);
        eprintln!(
            "{:indent$}Node w={:.1} x={:.1} children={}",
            "",
            w,
            x,
            n.children.len(),
            indent = depth * 2
        );
        for c in &n.children {
            if let Some(child) = c.node() {
                dump(child, depth + 1);
            } else {
                eprintln!("{:indent$}Custom", "", indent = (depth + 1) * 2);
            }
        }
    }
    dump(&layout, 0);
    correct_atomic_inline_spacing_with_info(&mut layout, &info);
    let items = body_layout_children(&layout);
    let main = items
        .iter()
        .filter_map(|child| child.node())
        .find(|node| node.layout_box.width_box() >= 500.0)
        .expect("main");
    assert_eq!(
        main.layout_box.iter().next().unwrap().border_box.x,
        100.0,
        "main must stay in its own track instead of drifting into the trailing empty track"
    );
}

#[test]
fn inline_atomic_element_advances_past_preceding_text() {
    let (mut layout, info) = layout_and_info_for(
        r#"<p><a><code>all</code></a> <span class="badge">Implemented</span></p>"#,
        "body { margin: 0 } a, code { display: inline } .badge { display: inline-block; padding: 0.05rem 0.45rem; border: 1px solid black; font-size: 0.75rem }",
    );
    ui_layout::LayoutEngine::layout(&mut layout, 800.0, 600.0);
    correct_atomic_inline_spacing_with_info(&mut layout, &info);

    fn find_badge(n: &ui_layout::LayoutNode) -> Option<&ui_layout::LayoutNode> {
        for c in &n.children {
            if let Some(child) = c.node() {
                if let Some(b) = child.layout_box.iter().next() {
                    if b.border_box.width > 50.0 && b.border_box.width < 100.0 {
                        return Some(child);
                    }
                }
                if let Some(found) = find_badge(child) {
                    return Some(found);
                }
            }
        }
        None
    }
    let badge = find_badge(&layout).expect("badge");
    let x = badge.layout_box.iter().next().unwrap().border_box.x;
    assert!(
        x > 5.0,
        "inline atomic element must start after preceding text, got x={x}"
    );
}

#[test]
fn viewport_vmin_vmax_resolve_width_and_height_in_calc() {
    let (mut layout, _) = layout_and_info_for(
        r#"<div class="a"></div><div class="b"></div><div class="c"></div><div class="d"></div>"#,
        "body { margin: 0 } .a { width: 10vmin; height: 10vmax } .b { width: 10vmax } .c { width: calc(10vmin + 5px) } .d { width: calc(10vmax - 5px) }",
    );
    ui_layout::LayoutEngine::layout(&mut layout, 800.0, 600.0);
    let children = body_layout_children(&layout);
    let widths: Vec<f32> = children
        .iter()
        .filter_map(|child| child.node())
        .map(|child| child.layout_box.width_box())
        .collect();
    let heights: Vec<f32> = children
        .iter()
        .filter_map(|child| child.node())
        .map(|child| child.layout_box.height_box())
        .collect();
    assert_eq!(widths, vec![60.0, 80.0, 65.0, 75.0]);
    assert_eq!(heights[0], 80.0);
}

#[test]
fn outline_shorthand_and_longhands_parse() {
    let cs = apply_container_declarations(&[
        (
            "outline",
            declaration_value("outline: 2px dashed rgb(255, 0, 0)"),
        ),
        ("outline-offset", declaration_value("outline-offset: 4px")),
    ])
    .expect("outline declarations must apply");
    assert_eq!(
        cs.outline_style,
        crate::engine::layouter::types::BorderStyle::Dashed
    );
    assert_eq!(cs.outline_width, ui_layout::Length::Px(2.0));
    assert_eq!(cs.outline_color, Color(255, 0, 0, 255));
    assert_eq!(cs.outline_offset, ui_layout::Length::Px(4.0));

    let cs = apply_container_declarations(&[
        ("outline", declaration_value("outline: none")),
        ("outline-style", declaration_value("outline-style: auto")),
        ("outline-width", declaration_value("outline-width: thick")),
    ])
    .expect("outline longhands must apply");
    assert_eq!(
        cs.outline_style,
        crate::engine::layouter::types::BorderStyle::Solid
    );
    assert_eq!(cs.outline_width, ui_layout::Length::Px(5.0));
}

#[test]
fn outline_draws_outside_border_box_with_offset() {
    let (mut layout, info) = layout_and_info_for(
        r#"<div class="box"></div>"#,
        "body { margin: 0 } .box { width: 100px; height: 50px; outline: 2px solid rgb(255, 0, 0); outline-offset: 4px } ",
    );
    ui_layout::LayoutEngine::layout(&mut layout, 800.0, 600.0);
    let mut commands = Vec::new();
    generate_draw_commands(&mut commands, &layout, &info, (800.0, 600.0));
    let outline = commands
        .iter()
        .find_map(|cmd| match cmd {
            crate::engine::renderer_model::DrawCommand::Fill { path, paint, .. }
                if matches!(
                    paint.brush,
                    crate::engine::renderer_model::Brush::Solid(c) if c == Color(255, 0, 0, 255)
                ) =>
            {
                Some(path)
            }
            _ => None,
        })
        .expect("outline fill must be emitted");
    let bb = outline.bounding_box().expect("outline path has bounds");
    // Outline band spans from 4px to 6px outside the 100x50 border box.
    assert!((bb.x + 6.0).abs() < 0.1, "bb.x = {}", bb.x);
    assert!((bb.y + 6.0).abs() < 0.1, "bb.y = {}", bb.y);
    assert!((bb.width - 112.0).abs() < 0.1, "bb.width = {}", bb.width);
    assert!((bb.height - 62.0).abs() < 0.1, "bb.height = {}", bb.height);
}

#[test]
fn box_shadow_parses_layers_and_none() {
    let cs = apply_container_declarations(&[(
        "box-shadow",
        declaration_value(
            "box-shadow: 0 2px 4px 1px rgb(0, 0, 0), inset 1px 2px rgba(255, 0, 0, 0.5)",
        ),
    )])
    .expect("box-shadow must apply");
    assert_eq!(cs.box_shadows.len(), 2);
    let outer = &cs.box_shadows[0];
    assert!(!outer.inset);
    assert_eq!(outer.offset_x, ui_layout::Length::Px(0.0));
    assert_eq!(outer.offset_y, ui_layout::Length::Px(2.0));
    assert_eq!(outer.blur, ui_layout::Length::Px(4.0));
    assert_eq!(outer.spread, ui_layout::Length::Px(1.0));
    assert_eq!(outer.color, Color(0, 0, 0, 255));
    let inset = &cs.box_shadows[1];
    assert!(inset.inset);
    assert_eq!(inset.blur, ui_layout::Length::Px(0.0));
    assert_eq!(inset.color, Color(255, 0, 0, 128));

    let cs = apply_container_declarations(&[("box-shadow", declaration_value("box-shadow: none"))])
        .expect("box-shadow none must apply");
    assert!(cs.box_shadows.is_empty());
}

#[test]
fn box_shadow_draws_offset_spread_and_blur_layers() {
    let (mut layout, info) = layout_and_info_for(
        r#"<div class="box"></div>"#,
        "body { margin: 0 } .box { width: 100px; height: 50px; box-shadow: 5px 6px 0 2px rgb(255, 0, 0) } ",
    );
    ui_layout::LayoutEngine::layout(&mut layout, 800.0, 600.0);
    let mut commands = Vec::new();
    generate_draw_commands(&mut commands, &layout, &info, (800.0, 600.0));
    let shadow = commands
        .iter()
        .find_map(|cmd| match cmd {
            crate::engine::renderer_model::DrawCommand::Fill { path, paint, .. }
                if matches!(
                    paint.brush,
                    crate::engine::renderer_model::Brush::Solid(Color(255, 0, 0, 255))
                ) =>
            {
                Some(path)
            }
            _ => None,
        })
        .expect("box-shadow fill must be emitted");
    let bb = shadow.bounding_box().expect("shadow path has bounds");
    assert!((bb.x - 3.0).abs() < 0.1, "bb.x = {}", bb.x);
    assert!((bb.y - 4.0).abs() < 0.1, "bb.y = {}", bb.y);
    assert!((bb.width - 104.0).abs() < 0.1, "bb.width = {}", bb.width);
    assert!((bb.height - 54.0).abs() < 0.1, "bb.height = {}", bb.height);

    // A blur uses stacked translucent layers instead of one hard shadow.
    let (mut layout, info) = layout_and_info_for(
        r#"<div class="box"></div>"#,
        "body { margin: 0 } .box { width: 100px; height: 50px; box-shadow: 0 0 8px rgb(0, 0, 0) } ",
    );
    ui_layout::LayoutEngine::layout(&mut layout, 800.0, 600.0);
    let mut commands = Vec::new();
    generate_draw_commands(&mut commands, &layout, &info, (800.0, 600.0));
    let blur_fills = commands
        .iter()
        .filter(|cmd| {
            matches!(
                cmd,
                crate::engine::renderer_model::DrawCommand::Fill { paint, .. }
                    if matches!(
                        paint.brush,
                        crate::engine::renderer_model::Brush::Solid(Color(0, 0, 0, a)) if a == 43
                    )
            )
        })
        .count();
    assert_eq!(blur_fills, 6);
}
