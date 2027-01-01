use super::*;
use crate::engine::renderer_model::{Brush, DrawCommand, Image, rect_path};

use crate::engine::css::values::ValueSeparator;
use crate::engine::layouter::types::{
    Background, BackgroundAttachment, BackgroundClip, BackgroundDimension, BackgroundImage,
    BackgroundLayer, BackgroundOffset, BackgroundOrigin, BackgroundPosition,
    BackgroundPositionAxis, BackgroundRepeat, BackgroundRepeatAxis, BackgroundSize, Color,
    CursorKeyword, CursorStyle, CustomCursor, Gradient, GradientKind,
};

fn gradient_layer(color1: &str, color2: &str, angle_deg: f32) -> CssValue {
    CssValue::Function(
        "linear-gradient".into(),
        SeparatedCssValues::space(vec![
            CssValue::Length(angle_deg, Unit::Deg),
            CssValue::Color(color1.into()),
            CssValue::Color(color2.into()),
        ]),
    )
}

#[test]
fn parse_multiple_background_layers_are_preserved() {
    let css = declaration_value(
        "background: linear-gradient(45deg, #ff0000, #0000ff), linear-gradient(135deg, #00ff00, #000000);",
    );
    let cs = apply_container_property("background", css);
    assert_eq!(
        cs.background.layers.len(),
        2,
        "expected 2 background layers"
    );
    match &cs.background.layers[0].image {
        Some(BackgroundImage::Gradient(g)) => match &g.kind {
            GradientKind::Linear { angle } => {
                assert!((angle - 45.0).abs() < 1e-4);
            }
            _ => panic!("expected linear gradient"),
        },
        _ => panic!("expected gradient"),
    }
    match &cs.background.layers[1].image {
        Some(BackgroundImage::Gradient(g)) => match &g.kind {
            GradientKind::Linear { angle } => {
                assert!((angle - 135.0).abs() < 1e-4);
            }
            _ => panic!("expected linear gradient"),
        },
        _ => panic!("expected gradient"),
    }
}

#[test]
fn parse_transparent_gradient_stops() {
    let css = declaration_value(
        "background: linear-gradient(45deg, #1b2330 25%, transparent 25%, transparent 75%, #1b2330 75%);",
    );
    let cs = apply_container_property("background", css);
    assert_eq!(cs.background.layers.len(), 1);
    match &cs.background.layers[0].image {
        Some(BackgroundImage::Gradient(g)) => {
            assert_eq!(g.stops.len(), 4);
            // First stop: #1b2330 at 25%
            assert_eq!(
                g.stops[0].color,
                resolve_color(CssValue::Color("1b2330".into()))
            );
            assert_eq!(g.stops[0].position, Some(0.25));
            // Second stop: transparent at 25%
            assert_eq!(g.stops[1].color.3, 0);
            assert_eq!(g.stops[1].position, Some(0.25));
        }
        _ => panic!("expected gradient"),
    }
}

#[test]
fn background_position_applies_per_layer() {
    // First set up layers via background-image, then apply position
    let image_css = declaration_value(
        "background-image: linear-gradient(45deg, red, blue), linear-gradient(135deg, green, black);",
    );
    let pos_css = declaration_value("background-position: 0 0, 8px 8px;");
    let cs = apply_container_declarations(&[
        ("background-image", image_css),
        ("background-position", pos_css),
    ])
    .expect("declarations apply");
    assert_eq!(cs.background.layers.len(), 2);
    match cs.background.layers[0].position.x {
        BackgroundPositionAxis::Start(BackgroundOffset::Length(v)) => v,
        BackgroundPositionAxis::Start(BackgroundOffset::Zero) => 0.0,
        _ => panic!("expected x=0px"),
    };
    match cs.background.layers[1].position.x {
        BackgroundPositionAxis::Start(BackgroundOffset::Length(v)) => assert_eq!(v, 8.0),
        _ => panic!("expected x=8px"),
    }
    match cs.background.layers[1].position.y {
        BackgroundPositionAxis::Start(BackgroundOffset::Length(v)) => assert_eq!(v, 8.0),
        _ => panic!("expected y=8px"),
    }
}

#[test]
fn background_position_edge_with_percentage_uses_start_axis() {
    let image_css = declaration_value("background-image: url(\"a.png\");");
    let pos_css = declaration_value("background-position: left 10%;");
    let cs = apply_container_declarations(&[
        ("background-image", image_css),
        ("background-position", pos_css),
    ])
    .expect("declarations apply");
    assert_eq!(cs.background.layers.len(), 1);
    assert_eq!(
        cs.background.layers[0].position.x,
        BackgroundPositionAxis::Start(BackgroundOffset::Zero)
    );
    match cs.background.layers[0].position.y {
        BackgroundPositionAxis::Start(BackgroundOffset::Percent(p)) => {
            assert!((p - 0.1).abs() < 1e-6)
        }
        _ => panic!("expected y=Start(Percent(0.1))"),
    }
}

#[test]
fn invalid_background_declarations_keep_existing_layers() {
    let mut container_style = ContainerStyle::default();
    for (name, declaration) in [
        (
            "background-image",
            "background-image: linear-gradient(45deg, red, blue), linear-gradient(135deg, green, black);",
        ),
        ("background-repeat", "background-repeat: no-repeat, repeat;"),
        ("background-size", "background-size: 10px 20px, 30px 40px;"),
        (
            "background-position",
            "background-position: 25px 35px, 10px 15px;",
        ),
    ] {
        let css = declaration_value(declaration);
        assert!(
            apply_container_declaration_in_place(&mut container_style, name, &css).is_some(),
            "valid declaration should apply: {declaration}"
        );
    }
    let before = container_style.background.clone();
    assert_eq!(before.layers.len(), 2);

    for (name, declaration) in [
        (
            "background-position",
            "background-position: 25px 35px, invalid;",
        ),
        (
            "background-position",
            "background-position: invalid, 25px 35px;",
        ),
        ("background-position", "background-position: 1px 2px 3px;"),
        (
            "background-repeat",
            "background-repeat: no-repeat, invalid;",
        ),
        ("background-size", "background-size: 10px 10px, invalid;"),
        ("background-size", "background-size: 10px 20px 30px;"),
        ("background", "background: url(\"a.png\") unknown;"),
        ("background", "background: url(\"a.png\") 1px 2px 3px;"),
        ("background", "background: url(\"a.png\") / 10px 20px 30px;"),
        (
            "background",
            "background: url(\"a.png\") repeat / cover / 10px;",
        ),
        ("background", "background: url(\"a.png\") / no-repeat;"),
        ("background", "background: url(\"a.png\") / cover left;"),
        (
            "background",
            "background: url(\"a.png\") 10px no-repeat 20px;",
        ),
        (
            "background-image",
            "background-image: url(\"a.png\") repeat;",
        ),
        (
            "background-image",
            "background-image: url(\"a.png\") / cover;",
        ),
        ("background-image", "background-image: red;"),
        ("background-image", "background-image: none, 10px;"),
        ("background", "background: url(\"a.png\") url(\"b.png\");"),
        (
            "background",
            "background: linear-gradient(red, blue) url(\"a.png\");",
        ),
        ("background", "background: red blue;"),
        ("background", "background: red url(\"a.png\") blue;"),
        ("background", "background: red, linear-gradient(red, blue);"),
        (
            "background",
            "background: #fff url(\"a.png\"), url(\"b.png\");",
        ),
    ] {
        let css = declaration_value(declaration);
        assert!(
            apply_container_declaration_in_place(&mut container_style, name, &css).is_none(),
            "invalid declaration should be ignored: {declaration}"
        );
        assert_eq!(
            container_style.background, before,
            "existing layers should stay unchanged after: {declaration}"
        );
    }
}

#[test]
fn background_lists_repeat_across_layers() {
    let image_css = declaration_value(
        "background-image: linear-gradient(0deg, red, blue), linear-gradient(90deg, red, blue), linear-gradient(180deg, red, blue);",
    );
    let cs = apply_container_declarations(&[
        ("background-image", image_css),
        (
            "background-repeat",
            declaration_value("background-repeat: no-repeat, repeat;"),
        ),
        (
            "background-size",
            declaration_value("background-size: 10px, 20px;"),
        ),
        (
            "background-position",
            declaration_value("background-position: 10px, 20px;"),
        ),
    ])
    .expect("declarations apply");
    assert_eq!(cs.background.layers.len(), 3);
    assert_eq!(cs.background.layers[0].repeat, BackgroundRepeat::NoRepeat);
    assert_eq!(cs.background.layers[1].repeat, BackgroundRepeat::Repeat);
    assert_eq!(cs.background.layers[2].repeat, BackgroundRepeat::NoRepeat);
    for (layer, expected_x) in cs.background.layers.iter().zip([10.0, 20.0, 10.0]) {
        assert_eq!(
            layer.position.x,
            BackgroundPositionAxis::Start(BackgroundOffset::Length(expected_x))
        );
        match layer.size {
            BackgroundSize::Explicit {
                width: BackgroundDimension::Length(w),
                height: BackgroundDimension::Auto,
            } => assert_eq!(w, expected_x),
            _ => panic!("expected explicit size for layer"),
        }
    }
}

#[test]
fn background_repeat_supports_space_and_round_axes() {
    let css = declaration_value(
        r#"background: url("a.png") 5px 7px space round, url("b.png") no-repeat space;"#,
    );
    let cs = apply_container_property("background", css);
    assert_eq!(cs.background.layers.len(), 2);
    assert_eq!(
        cs.background.layers[0].repeat.x,
        BackgroundRepeatAxis::Space
    );
    assert_eq!(
        cs.background.layers[0].repeat.y,
        BackgroundRepeatAxis::Round
    );
    assert_eq!(
        cs.background.layers[0].position.x,
        BackgroundPositionAxis::Start(BackgroundOffset::Length(5.0))
    );
    assert_eq!(
        cs.background.layers[0].position.y,
        BackgroundPositionAxis::Start(BackgroundOffset::Length(7.0))
    );
    assert_eq!(
        cs.background.layers[1].repeat.x,
        BackgroundRepeatAxis::NoRepeat
    );
    assert_eq!(
        cs.background.layers[1].repeat.y,
        BackgroundRepeatAxis::Space
    );
}

#[test]
fn background_clip_origin_and_attachment_parse() {
    let css = declaration_value(r#"background: url("a.png") padding-box content-box fixed;"#);
    let cs = apply_container_property("background", css);
    let layer = &cs.background.layers[0];
    assert_eq!(layer.origin, BackgroundOrigin::PaddingBox);
    assert_eq!(layer.clip, BackgroundClip::ContentBox);
    assert_eq!(layer.attachment, BackgroundAttachment::Fixed);

    let cs = apply_container_declarations(&[
        (
            "background-image",
            declaration_value(r#"background-image: url("a.png"), url("b.png");"#),
        ),
        (
            "background-origin",
            declaration_value("background-origin: content-box;"),
        ),
        (
            "background-clip",
            declaration_value("background-clip: padding-box, content-box;"),
        ),
        (
            "background-attachment",
            declaration_value("background-attachment: local, fixed;"),
        ),
    ])
    .expect("declarations apply");
    assert_eq!(cs.background.layers.len(), 2);
    assert_eq!(cs.background.layers[0].origin, BackgroundOrigin::ContentBox);
    assert_eq!(cs.background.layers[1].origin, BackgroundOrigin::ContentBox);
    assert_eq!(cs.background.layers[0].clip, BackgroundClip::PaddingBox);
    assert_eq!(cs.background.layers[1].clip, BackgroundClip::ContentBox);
    assert_eq!(
        cs.background.layers[0].attachment,
        BackgroundAttachment::Local
    );
    assert_eq!(
        cs.background.layers[1].attachment,
        BackgroundAttachment::Fixed
    );
}

#[test]
fn background_shorthand_applies_validated_geometry() {
    let css = declaration_value(
        r#"background: url("a.png") no-repeat left top / 10px 20px, url("b.png") repeat center / cover;"#,
    );
    let cs = apply_container_property("background", css);
    assert_eq!(cs.background.layers.len(), 2);
    assert_eq!(cs.background.layers[0].repeat, BackgroundRepeat::NoRepeat);
    assert_eq!(cs.background.layers[1].repeat, BackgroundRepeat::Repeat);
    match cs.background.layers[0].size {
        BackgroundSize::Explicit {
            width: BackgroundDimension::Length(w),
            height: BackgroundDimension::Length(h),
        } => {
            assert_eq!(w, 10.0);
            assert_eq!(h, 20.0);
        }
        _ => panic!("expected 10px 20px for first layer size"),
    }
    assert_eq!(cs.background.layers[1].size, BackgroundSize::Cover);
    assert_eq!(
        cs.background.layers[0].position.x,
        BackgroundPositionAxis::Start(BackgroundOffset::Zero)
    );
    assert_eq!(
        cs.background.layers[0].position.y,
        BackgroundPositionAxis::Start(BackgroundOffset::Zero)
    );
    assert_eq!(cs.background.layers[1].position, BackgroundPosition::CENTER);
}

#[test]
fn background_shorthand_zero_position_is_geometry() {
    for (declaration, expected_y) in [
        (
            r#"background: url("a.png") 0 0;"#,
            BackgroundOffset::Length(0.0),
        ),
        (
            r#"background: url("a.png") 0 10px;"#,
            BackgroundOffset::Length(10.0),
        ),
    ] {
        let css = declaration_value(declaration);
        let cs = apply_container_property("background", css);
        assert_eq!(cs.background.color, None, "{declaration}");
        assert_eq!(cs.background.layers.len(), 1, "{declaration}");
        assert_eq!(
            cs.background.layers[0].position,
            BackgroundPosition {
                x: BackgroundPositionAxis::Start(BackgroundOffset::Length(0.0)),
                y: BackgroundPositionAxis::Start(expected_y),
            },
            "{declaration}"
        );
    }
}

#[test]
fn background_shorthand_none_layer_preserves_geometry_alignment() {
    let css = declaration_value(r#"background: none, url("b.png") 10px 20px;"#);
    let cs = apply_container_property("background", css);
    assert_eq!(cs.background.layers.len(), 2);
    assert!(cs.background.layers[0].image.is_none());
    assert_eq!(
        cs.background.layers[1].position.x,
        BackgroundPositionAxis::Start(BackgroundOffset::Length(10.0))
    );
    assert_eq!(
        cs.background.layers[1].position.y,
        BackgroundPositionAxis::Start(BackgroundOffset::Length(20.0))
    );
}

#[test]
fn background_image_accepts_only_image_layers() {
    let mut container_style = ContainerStyle::default();
    let color = declaration_value("background-color: #00ff00;");
    assert!(
        apply_container_declaration_in_place(&mut container_style, "background-color", &color)
            .is_some()
    );
    let images = declaration_value(r#"background-image: url("a.png"), none;"#);
    assert!(
        apply_container_declaration_in_place(&mut container_style, "background-image", &images)
            .is_some()
    );
    assert_eq!(container_style.background.layers.len(), 2);
    assert!(matches!(
        &container_style.background.layers[0].image,
        Some(BackgroundImage::Image { source, .. }) if source == "a.png"
    ));
    assert!(container_style.background.layers[1].image.is_none());
    assert_eq!(
        container_style.background.color,
        Some(Color(0, 255, 0, 255))
    );

    let none = declaration_value("background-image: none;");
    assert!(
        apply_container_declaration_in_place(&mut container_style, "background-image", &none)
            .is_some()
    );
    assert!(container_style.background.layers.is_empty());
    assert_eq!(
        container_style.background.color,
        Some(Color(0, 255, 0, 255))
    );
}

#[test]
fn background_shorthand_rejects_unknown_tokens() {
    let css = declaration_value("background: url(\"a.png\") unknown;");
    assert!(
        apply_container_declarations(&[("background", css)]).is_none(),
        "unknown shorthand token should reject the declaration"
    );
}

#[test]
fn background_size_single_value_replicated_to_all_layers() {
    let image_css = declaration_value(
        "background-image: linear-gradient(45deg, red, blue), linear-gradient(135deg, green, black);",
    );
    let size_css = declaration_value("background-size: 16px 16px;");
    let cs = apply_container_declarations(&[
        ("background-image", image_css),
        ("background-size", size_css),
    ])
    .expect("declarations apply");
    assert_eq!(cs.background.layers.len(), 2);
    for layer in &cs.background.layers {
        match layer.size {
            BackgroundSize::Explicit {
                width: BackgroundDimension::Length(w),
                height: BackgroundDimension::Length(h),
            } => {
                assert_eq!(w, 16.0);
                assert_eq!(h, 16.0);
            }
            _ => panic!("expected explicit 16px 16px"),
        }
    }
}

#[test]
fn background_size_multiple_values_per_layer() {
    // `16px, cover` → 2 items, not both dimensions → 2 separate layer sizes
    let image_css = declaration_value(
        "background-image: linear-gradient(45deg, red, blue), linear-gradient(135deg, green, black);",
    );
    let size_css = declaration_value("background-size: 16px, cover;");
    let cs = apply_container_declarations(&[
        ("background-image", image_css),
        ("background-size", size_css),
    ])
    .expect("declarations apply");
    assert_eq!(cs.background.layers.len(), 2);
    match cs.background.layers[0].size {
        BackgroundSize::Explicit {
            width: BackgroundDimension::Length(w),
            height: BackgroundDimension::Auto,
        } => {
            assert_eq!(w, 16.0);
        }
        _ => panic!("expected explicit 16px auto"),
    }
    assert_eq!(cs.background.layers[1].size, BackgroundSize::Cover);
}

#[test]
fn background_repeat_per_layer() {
    let image_css = declaration_value(
        "background-image: linear-gradient(45deg, red, blue), linear-gradient(135deg, green, black);",
    );
    let repeat_css = declaration_value("background-repeat: repeat, no-repeat;");
    let cs = apply_container_declarations(&[
        ("background-image", image_css),
        ("background-repeat", repeat_css),
    ])
    .expect("declarations apply");
    assert_eq!(cs.background.layers.len(), 2);
    assert_eq!(cs.background.layers[0].repeat, BackgroundRepeat::Repeat);
    assert_eq!(cs.background.layers[1].repeat, BackgroundRepeat::NoRepeat);
}

#[test]
fn background_color_only_replaces_solid_layers() {
    let css = declaration_value("background-color: #ff0000;");
    let cs = apply_container_property("background-color", css);
    assert_eq!(
        cs.background.color,
        Some(Color(255, 0, 0, 255)),
        "expected solid red color"
    );
    assert!(cs.background.layers.is_empty());
}

#[test]
fn background_color_preserves_gradient_layers() {
    let image = declaration_value(
        "background-image: linear-gradient(45deg, red, blue), linear-gradient(135deg, green, black);",
    );
    let color = declaration_value("background-color: #ff0000;");
    let cs =
        apply_container_declarations(&[("background-image", image), ("background-color", color)])
            .expect("declarations apply");
    assert_eq!(cs.background.layers.len(), 2);
    assert_eq!(
        cs.background.color,
        Some(Color(255, 0, 0, 255)),
        "color should be independent bottom color"
    );
}

#[test]
fn background_image_preserves_existing_color_layer() {
    let color = declaration_value("background-color: #00ff00;");
    let image = declaration_value("background-image: url(\"pixel.png\");");
    let cs =
        apply_container_declarations(&[("background-color", color), ("background-image", image)])
            .expect("declarations apply");
    assert_eq!(cs.background.layers.len(), 1);
    assert_eq!(
        cs.background.color,
        Some(Color(0, 255, 0, 255)),
        "existing color should be preserved"
    );
}

#[test]
fn full_checkerboard_css_parses_as_two_layers() {
    let css = declaration_value(
        "background: linear-gradient(45deg, #1b2330 25%, transparent 25%, transparent 75%, #1b2330 75%), linear-gradient(45deg, #1b2330 25%, transparent 25%, transparent 75%, #1b2330 75%);",
    );
    let cs = apply_container_property("background", css);
    assert_eq!(
        cs.background.layers.len(),
        2,
        "checkerboard should have 2 layers"
    );
    for layer in &cs.background.layers {
        match &layer.image {
            Some(BackgroundImage::Gradient(g)) => {
                assert_eq!(g.stops.len(), 4);
            }
            _ => panic!("expected gradient"),
        }
    }

    let pos_css = declaration_value("background-position: 0 0, 8px 8px;");
    let pos_cs = apply_container_property("background-position", pos_css);
    assert_eq!(pos_cs.background.layers.len(), 0);
    // Note: background-position alone doesn't create layers; it needs existing layers to apply to.
    // This test verifies no panic and no spurious layers created.
}

#[test]
fn background_image_layers_with_transparent_stops() {
    let css = declaration_value(
        "background-image: linear-gradient(45deg, red 25%, transparent 25%), linear-gradient(135deg, blue 50%, transparent 50%);",
    );
    let cs = apply_container_property("background-image", css);
    assert_eq!(cs.background.layers.len(), 2);
    match &cs.background.layers[0].image {
        Some(BackgroundImage::Gradient(g)) => {
            assert_eq!(g.stops.len(), 2);
        }
        _ => panic!("expected gradient"),
    }
    match &cs.background.layers[1].image {
        Some(BackgroundImage::Gradient(g)) => {
            assert_eq!(g.stops.len(), 2);
        }
        _ => panic!("expected gradient"),
    }
}

#[test]
fn default_container_style_has_empty_background() {
    let cs = ContainerStyle::default();
    assert_eq!(cs.background.color, None);
    assert!(cs.background.layers.is_empty());
}

#[test]
fn background_shorthand_color_and_image_one_layer() {
    // `background: #fff url("pixel.png")` → color is bottom color, image is one layer
    let css = declaration_value(r#"background: #fff url("pixel.png");"#);
    let cs = apply_container_property("background", css);
    assert_eq!(
        cs.background.color,
        Some(Color(255, 255, 255, 255)),
        "color should be bottom color"
    );
    assert_eq!(cs.background.layers.len(), 1);
    match &cs.background.layers[0].image {
        Some(crate::engine::layouter::types::BackgroundImage::Image { source, .. }) => {
            assert_eq!(source, "pixel.png");
        }
        _ => panic!("expected image layer"),
    }
}

#[test]
fn background_shorthand_color_after_image() {
    // `background: url("pixel.png") #fff` → color still bottom color
    let css = declaration_value(r#"background: url("pixel.png") #fff;"#);
    let cs = apply_container_property("background", css);
    assert_eq!(
        cs.background.color,
        Some(Color(255, 255, 255, 255)),
        "color should be bottom color regardless of order"
    );
    assert_eq!(cs.background.layers.len(), 1);
}

#[test]
fn background_shorthand_per_layer_repeat() {
    // `url("a.png") no-repeat, url("b.png") repeat` → two layers with different repeat
    let css = declaration_value(r#"background: url("a.png") no-repeat, url("b.png") repeat;"#);
    let cs = apply_container_property("background", css);
    assert_eq!(cs.background.layers.len(), 2);
    assert_eq!(cs.background.layers[0].repeat, BackgroundRepeat::NoRepeat);
    assert_eq!(cs.background.layers[1].repeat, BackgroundRepeat::Repeat);
}

#[test]
fn css_parser_preserves_comma_in_shorthand_value() {
    use crate::engine::css::parser::{CssNodeType, Parser as CssParser};
    use crate::engine::css::values::CssValue;

    // `url("a.png") no-repeat, url("b.png") repeat` → the quoted url() ends at
    // its own `)` and the top-level comma splits the two layers.
    let sheet =
        CssParser::new(".t { background: url(\"a.png\") no-repeat, url(\"b.png\") repeat; }")
            .parse()
            .unwrap();
    let node = sheet.children()[0].children()[0].node();
    let CssNodeType::Declaration { value, .. } = node else {
        panic!("expected a declaration");
    };
    let groups: Vec<_> = value.comma_groups().collect();
    assert_eq!(groups.len(), 2);
    fn url_source(value: &CssValue) -> Option<&str> {
        match value {
            CssValue::Function(name, args) if name.eq_ignore_ascii_case("url") => {
                match args.as_separated_slice() {
                    [item] => match &item.value {
                        CssValue::String(s) => Some(s),
                        _ => None,
                    },
                    _ => None,
                }
            }
            _ => None,
        }
    }
    assert_eq!(url_source(&groups[0][0].value), Some("a.png"));
    assert!(matches!(&groups[0][1].value, CssValue::Keyword(k) if k == "no-repeat"));
    assert_eq!(url_source(&groups[1][0].value), Some("b.png"));
    assert!(matches!(&groups[1][1].value, CssValue::Keyword(k) if k == "repeat"));
}

#[test]
fn css_parser_preserves_comma_separated_groups() {
    use crate::engine::css::parser::{CssNodeType, Parser as CssParser};
    use crate::engine::css::values::CssValue;

    // `10px, 20px, 30px` → List with two Separators
    let sheet = CssParser::new(".t { background-size: 10px, 20px, 30px; }")
        .parse()
        .unwrap();
    let node = sheet.children()[0].children()[0].node();
    let CssNodeType::Declaration { value, .. } = node else {
        panic!("expected a declaration");
    };
    // Expect: Length(10px), Length(20px), Length(30px) with comma separators.
    let items = value.as_separated_slice();
    assert_eq!(items.len(), 3);
    assert!(matches!(items[0].value, CssValue::Length(10.0, Unit::Px)));
    assert_eq!(items[0].separator, ValueSeparator::Comma);
    assert!(matches!(items[1].value, CssValue::Length(20.0, Unit::Px)));
    assert_eq!(items[1].separator, ValueSeparator::Comma);
    assert!(matches!(items[2].value, CssValue::Length(30.0, Unit::Px)));
    assert_eq!(items[2].separator, ValueSeparator::None);
}

#[test]
fn background_multi_layer_differing_sizes() {
    // `background-image: url("a.png"), url("b.png"); background-size: 10px 10px, 20px 20px;`
    let image_css = declaration_value(r#"background-image: url("a.png"), url("b.png");"#);
    let size_css = declaration_value("background-size: 10px 10px, 20px 20px;");
    let cs = apply_container_declarations(&[
        ("background-image", image_css),
        ("background-size", size_css),
    ])
    .expect("declarations apply");
    assert_eq!(cs.background.layers.len(), 2);
    match cs.background.layers[0].size {
        crate::engine::layouter::types::BackgroundSize::Explicit {
            width: crate::engine::layouter::types::BackgroundDimension::Length(w),
            height: crate::engine::layouter::types::BackgroundDimension::Length(h),
        } => {
            assert_eq!(w, 10.0);
            assert_eq!(h, 10.0);
        }
        _ => panic!("expected 10px 10px for first layer"),
    }
    match cs.background.layers[1].size {
        crate::engine::layouter::types::BackgroundSize::Explicit {
            width: crate::engine::layouter::types::BackgroundDimension::Length(w),
            height: crate::engine::layouter::types::BackgroundDimension::Length(h),
        } => {
            assert_eq!(w, 20.0);
            assert_eq!(h, 20.0);
        }
        _ => panic!("expected 20px 20px for second layer"),
    }
}

#[test]
fn background_multi_layer_differing_positions() {
    // `background-image: url("a.png"), url("b.png"); background-position: 0 0, 10px 10px;`
    let image_css = declaration_value(r#"background-image: url("a.png"), url("b.png");"#);
    let pos_css = declaration_value("background-position: 0 0, 10px 10px;");
    let cs = apply_container_declarations(&[
        ("background-image", image_css),
        ("background-position", pos_css),
    ])
    .expect("declarations apply");
    assert_eq!(cs.background.layers.len(), 2);
    match cs.background.layers[0].position.x {
        crate::engine::layouter::types::BackgroundPositionAxis::Start(
            crate::engine::layouter::types::BackgroundOffset::Length(v),
        ) => assert_eq!(v, 0.0),
        _ => panic!("expected x=0px for first layer"),
    }
    match cs.background.layers[1].position.x {
        crate::engine::layouter::types::BackgroundPositionAxis::Start(
            crate::engine::layouter::types::BackgroundOffset::Length(v),
        ) => assert_eq!(v, 10.0),
        _ => panic!("expected x=10px for second layer"),
    }
}

#[test]
fn background_multi_layer_differing_repeats() {
    // `background-image: url("a.png"), url("b.png"); background-repeat: no-repeat, repeat;`
    let image_css = declaration_value(r#"background-image: url("a.png"), url("b.png");"#);
    let repeat_css = declaration_value("background-repeat: no-repeat, repeat;");
    let cs = apply_container_declarations(&[
        ("background-image", image_css),
        ("background-repeat", repeat_css),
    ])
    .expect("declarations apply");
    assert_eq!(cs.background.layers.len(), 2);
    assert_eq!(cs.background.layers[0].repeat, BackgroundRepeat::NoRepeat);
    assert_eq!(cs.background.layers[1].repeat, BackgroundRepeat::Repeat);
}

#[test]
fn background_shorthand_multi_layer_full() {
    // `background: url("a.png") no-repeat / 10px 10px, url("b.png") repeat / cover`
    let css = declaration_value(
        r#"background: url("a.png") no-repeat / 10px 10px, url("b.png") repeat / cover;"#,
    );
    let cs = apply_container_property("background", css);
    assert_eq!(cs.background.layers.len(), 2);
    assert_eq!(cs.background.layers[0].repeat, BackgroundRepeat::NoRepeat);
    assert_eq!(cs.background.layers[1].repeat, BackgroundRepeat::Repeat);
    match cs.background.layers[0].size {
        crate::engine::layouter::types::BackgroundSize::Explicit {
            width: crate::engine::layouter::types::BackgroundDimension::Length(w),
            height: crate::engine::layouter::types::BackgroundDimension::Length(h),
        } => {
            assert_eq!(w, 10.0);
            assert_eq!(h, 10.0);
        }
        _ => panic!("expected 10px 10px for first layer size"),
    }
    match cs.background.layers[1].size {
        crate::engine::layouter::types::BackgroundSize::Cover => {}
        _ => panic!("expected cover for second layer size"),
    }
}

#[test]
fn cursor_keyword_auto() {
    let css = declaration_value("cursor: auto;");
    let cs = apply_container_property("cursor", css);
    assert_eq!(cs.cursor, CursorStyle::Keyword(CursorKeyword::Auto));
}

#[test]
fn cursor_keyword_pointer() {
    let css = declaration_value("cursor: pointer;");
    let cs = apply_container_property("cursor", css);
    assert_eq!(cs.cursor, CursorStyle::Keyword(CursorKeyword::Pointer));
}

#[test]
fn cursor_keyword_text() {
    let css = declaration_value("cursor: text;");
    let cs = apply_container_property("cursor", css);
    assert_eq!(cs.cursor, CursorStyle::Keyword(CursorKeyword::Text));
}

#[test]
fn cursor_keyword_none() {
    let css = declaration_value("cursor: none;");
    let cs = apply_container_property("cursor", css);
    assert_eq!(cs.cursor, CursorStyle::Keyword(CursorKeyword::None));
}

#[test]
fn cursor_keyword_move() {
    let css = declaration_value("cursor: move;");
    let cs = apply_container_property("cursor", css);
    assert_eq!(cs.cursor, CursorStyle::Keyword(CursorKeyword::Move));
}

#[test]
fn cursor_keyword_not_allowed() {
    let css = declaration_value("cursor: not-allowed;");
    let cs = apply_container_property("cursor", css);
    assert_eq!(cs.cursor, CursorStyle::Keyword(CursorKeyword::NotAllowed));
}

#[test]
fn cursor_keyword_wait() {
    let css = declaration_value("cursor: wait;");
    let cs = apply_container_property("cursor", css);
    assert_eq!(cs.cursor, CursorStyle::Keyword(CursorKeyword::Wait));
}

#[test]
fn cursor_keyword_crosshair() {
    let css = declaration_value("cursor: crosshair;");
    let cs = apply_container_property("cursor", css);
    assert_eq!(cs.cursor, CursorStyle::Keyword(CursorKeyword::Crosshair));
}

#[test]
fn cursor_keyword_grab() {
    let css = declaration_value("cursor: grab;");
    let cs = apply_container_property("cursor", css);
    assert_eq!(cs.cursor, CursorStyle::Keyword(CursorKeyword::Grab));
}

#[test]
fn cursor_keyword_grabbing() {
    let css = declaration_value("cursor: grabbing;");
    let cs = apply_container_property("cursor", css);
    assert_eq!(cs.cursor, CursorStyle::Keyword(CursorKeyword::Grabbing));
}

#[test]
fn cursor_custom_url() {
    let css = declaration_value(r#"cursor: url("cursor.png");"#);
    let cs = apply_container_property("cursor", css);
    assert_eq!(
        cs.cursor,
        CursorStyle::Custom {
            images: vec![CustomCursor {
                source: "cursor.png".to_string(),
                hotspot: None,
            }],
            fallback: CursorKeyword::Auto,
        }
    );
}

#[test]
fn cursor_custom_url_with_hotspot() {
    let css = declaration_value(r#"cursor: url("cursor.png") 8 8;"#);
    let cs = apply_container_property("cursor", css);
    assert_eq!(
        cs.cursor,
        CursorStyle::Custom {
            images: vec![CustomCursor {
                source: "cursor.png".to_string(),
                hotspot: Some((8, 8)),
            }],
            fallback: CursorKeyword::Auto,
        }
    );
}

#[test]
fn cursor_custom_url_with_fallback() {
    let css = declaration_value(r#"cursor: url("cursor.png"), pointer;"#);
    let cs = apply_container_property("cursor", css);
    assert_eq!(
        cs.cursor,
        CursorStyle::Custom {
            images: vec![CustomCursor {
                source: "cursor.png".to_string(),
                hotspot: None,
            }],
            fallback: CursorKeyword::Pointer,
        }
    );
}

#[test]
fn cursor_custom_url_with_hotspot_and_fallback() {
    let css = declaration_value(r#"cursor: url("cursor.png") 8 8, pointer;"#);
    let cs = apply_container_property("cursor", css);
    assert_eq!(
        cs.cursor,
        CursorStyle::Custom {
            images: vec![CustomCursor {
                source: "cursor.png".to_string(),
                hotspot: Some((8, 8)),
            }],
            fallback: CursorKeyword::Pointer,
        }
    );
}

#[test]
fn cursor_unknown_keyword_falls_back_to_auto() {
    let css = declaration_value("cursor: unknown-value;");
    let cs = apply_container_property("cursor", css);
    assert_eq!(cs.cursor, CursorStyle::Keyword(CursorKeyword::Auto));
}

#[test]
fn css_aspect_ratio_derives_only_an_auto_dimension() {
    let (mut layout, _) = layout_and_info_for(
        r#"<div style="width:160px;aspect-ratio:16/9"></div>
           <div style="height:60px;aspect-ratio:1.5"></div>
           <div style="width:80px;height:50px;aspect-ratio:1"></div>
           <div style="width:120px;aspect-ratio:auto 3 / 2"></div>"#,
        "body { margin:0 }",
    );
    ui_layout::LayoutEngine::layout(&mut layout, 800.0, 600.0);
    let sizes: Vec<_> = body_layout_children(&layout)
        .iter()
        .filter_map(LayoutChild::node)
        .map(|n| (n.layout_box.width_box(), n.layout_box.height_box()))
        .collect();
    assert_eq!(
        sizes,
        [(160.0, 90.0), (90.0, 60.0), (80.0, 50.0), (120.0, 80.0)]
    );
}

#[test]
fn img_prefers_a_declared_ratio_unless_auto_selects_the_decoded_image() {
    let image = Image::from_rgba(200, 100, vec![255; 200 * 100 * 4]).unwrap();
    let images = HashMap::from([("x.png".to_string(), image)]);
    for (src, style, expected) in [
        ("x.png", "width:120px;aspect-ratio:1", (120.0, 120.0)),
        ("x.png", "height:90px;aspect-ratio:4 / 3", (120.0, 90.0)),
        ("x.png", "aspect-ratio:4 / 3", (200.0, 150.0)),
        ("x.png", "width:120px;aspect-ratio:auto 1", (120.0, 60.0)),
        (
            "x.png",
            "width:120px;aspect-ratio:1 / 1 auto",
            (120.0, 60.0),
        ),
        ("x.png", "width:120px;aspect-ratio:0/1", (120.0, 60.0)),
        (
            "missing.png",
            "width:120px;aspect-ratio:auto 1",
            (120.0, 120.0),
        ),
    ] {
        let (mut layout, _) = layout_and_info_with_images(
            &format!(r#"<img src="{src}" style="{style}"><p>end</p>"#),
            "img { display: inline-block }",
            &images,
        );
        ui_layout::LayoutEngine::layout(&mut layout, 800.0, 600.0);
        let img = body_layout_children(&layout)[0].node().unwrap();
        assert_eq!(
            (img.layout_box.width_box(), img.layout_box.height_box()),
            expected,
            "{src} {style}"
        );
    }
}

#[test]
fn object_fit_and_position_affect_paint_without_resizing_the_image_box() {
    let image = Image::from_rgba(80, 40, vec![255; 80 * 40 * 4]).unwrap();
    let images = HashMap::from([("x.png".to_string(), image)]);
    for (style, expected, clip) in [
        ("", rect_path(0.0, 0.0, 100.0, 100.0), false),
        (
            "object-fit:contain",
            rect_path(0.0, 25.0, 100.0, 50.0),
            false,
        ),
        (
            "object-fit:contain;object-position:bottom",
            rect_path(0.0, 50.0, 100.0, 50.0),
            false,
        ),
        (
            "object-fit:cover",
            rect_path(-50.0, 0.0, 200.0, 100.0),
            true,
        ),
        (
            "object-fit:cover;object-position:75% 0",
            rect_path(-75.0, 0.0, 200.0, 100.0),
            true,
        ),
        (
            "object-fit:none;object-position:bottom 5px right 2px",
            rect_path(18.0, 55.0, 80.0, 40.0),
            false,
        ),
        (
            "object-fit:none;object-position:calc(100% - 2px) 50%",
            rect_path(18.0, 30.0, 80.0, 40.0),
            false,
        ),
        (
            "object-fit:scale-down",
            rect_path(10.0, 30.0, 80.0, 40.0),
            false,
        ),
        (
            "object-fit:fill;object-position:10px -5px",
            rect_path(10.0, -5.0, 100.0, 100.0),
            true,
        ),
    ] {
        let (mut layout, info) = layout_and_info_with_images(
            r#"<img src="x.png"><p>end</p>"#,
            &format!("img {{ display:inline-block; width:100px; aspect-ratio:1; {style} }}"),
            &images,
        );
        ui_layout::LayoutEngine::layout(&mut layout, 800.0, 600.0);
        let img = body_layout_children(&layout)[0].node().unwrap();
        assert_eq!(
            (img.layout_box.width_box(), img.layout_box.height_box()),
            (100.0, 100.0),
            "{style}"
        );
        let mut commands = Vec::new();
        generate_draw_commands(&mut commands, &layout, &info, (800.0, 600.0));
        let (i, path) = commands
            .iter()
            .enumerate()
            .find_map(|(i, cmd)| match cmd {
                DrawCommand::Fill { path, paint, .. } if matches!(paint.brush, Brush::Image(_)) => {
                    Some((i, path))
                }
                _ => None,
            })
            .expect("image fill");
        assert_eq!(path, &expected, "{style}");
        if clip {
            assert!(
                matches!(&commands[i-1], DrawCommand::PushClip { path, .. } if *path == rect_path(0.0,0.0,100.0,100.0)),
                "{style}"
            );
            assert!(matches!(commands[i + 1], DrawCommand::PopClip), "{style}");
        }
    }
}
