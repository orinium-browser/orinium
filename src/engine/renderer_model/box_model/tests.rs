use super::*;
use crate::engine::layouter::types::{BackgroundLayer, BackgroundRepeat, ContainerRole};
use crate::engine::renderer_model::geom::AffineTransform;
use crate::engine::ui::custom_node::{CustomNode, Popup};
use std::sync::Arc;
use ui_layout::Style;

fn count_balanced(commands: &[DrawCommand]) -> bool {
    let mut transform_depth = 0usize;
    let mut clip_depth = 0usize;
    for cmd in commands {
        match cmd {
            DrawCommand::PushTransform { .. } => transform_depth += 1,
            DrawCommand::PopTransform => transform_depth -= 1,
            DrawCommand::PushClip { .. } => clip_depth += 1,
            DrawCommand::PopClip => clip_depth -= 1,
            _ => {}
        }
    }
    transform_depth == 0 && clip_depth == 0
}

#[test]
fn test_push_pop_transform_balanced() {
    let mut buf = Vec::new();
    assert!(push_transform(&mut buf, 5.0, 5.0));
    assert!(matches!(buf.pop(), Some(DrawCommand::PushTransform { .. })));
    assert!(!push_transform(&mut buf, 0.0, 0.0));
}

#[test]
fn test_radii_resolution_and_clamp() {
    let outer = resolve_outer_radii(&BorderRadius::default(), 100.0, 50.0);
    assert_eq!(outer, [(0.0, 0.0); 4]);
}

#[test]
fn scratch_background_image_geometry_is_resolved() {
    use crate::engine::layouter::types::BackgroundOffset;
    let (width, height) = resolve_background_image_size(
        1200.0,
        600.0,
        800.0,
        400.0,
        BackgroundSize::Explicit {
            width: BackgroundDimension::Length(624.0),
            height: BackgroundDimension::Length(325.0),
        },
    );
    assert_eq!((width, height), (624.0, 325.0));
    assert_eq!(
        resolve_background_axis(
            800.0,
            width,
            BackgroundPositionAxis::End(BackgroundOffset::Zero),
        ),
        176.0
    );
    assert_eq!(
        resolve_background_axis(400.0, height, BackgroundPositionAxis::Center,),
        37.5
    );
}

#[test]
fn background_contain_and_cover_preserve_aspect_ratio() {
    assert_eq!(
        resolve_background_image_size(200.0, 100.0, 300.0, 300.0, BackgroundSize::Contain,),
        (300.0, 150.0)
    );
    assert_eq!(
        resolve_background_image_size(200.0, 100.0, 300.0, 300.0, BackgroundSize::Cover),
        (600.0, 300.0)
    );
}

#[test]
fn background_color_is_painted_below_gradient_layers() {
    use crate::engine::layouter::types::{Gradient, GradientKind, GradientSpread};

    let gradient = Gradient {
        kind: GradientKind::Linear { angle: 0.0 },
        stops: Vec::new(),
        spread: GradientSpread::Pad,
    };
    let style = ContainerStyle {
        background: Background {
            color: Some(Color(255, 0, 0, 255)),
            layers: vec![BackgroundLayer {
                image: Some(crate::engine::layouter::types::BackgroundImage::Gradient(
                    gradient,
                )),
                position: Default::default(),
                size: Default::default(),
                repeat: Default::default(),
                ..Default::default()
            }],
        },
        ..ContainerStyle::default()
    };
    let rect = ui_rect(0.0, 0.0, 100.0, 50.0);
    let mut cmd_buf = Vec::new();
    draw_background(
        &mut cmd_buf,
        &rect,
        &rect,
        &rect,
        &style,
        BackgroundContext::default(),
        0.0,
        0.0,
        1.0,
    );

    let mut brushes = cmd_buf.iter().filter_map(|cmd| match cmd {
        DrawCommand::Fill { paint, .. } => Some(paint.brush.clone()),
        _ => None,
    });
    assert!(matches!(
        brushes.next(),
        Some(Brush::Solid(Color(255, 0, 0, 255)))
    ));
    assert!(matches!(brushes.next(), Some(Brush::Gradient(_))));
}

#[test]
fn background_clip_and_origin_choose_box_rects() {
    use crate::engine::layouter::types::{Gradient, GradientKind, GradientSpread};

    let gradient = Gradient {
        kind: GradientKind::Linear { angle: 0.0 },
        stops: Vec::new(),
        spread: GradientSpread::Pad,
    };
    let style = ContainerStyle {
        background: Background {
            color: None,
            layers: vec![BackgroundLayer {
                image: Some(crate::engine::layouter::types::BackgroundImage::Gradient(
                    gradient,
                )),
                position: Default::default(),
                size: Default::default(),
                repeat: Default::default(),
                clip: BackgroundClip::ContentBox,
                origin: BackgroundOrigin::ContentBox,
                ..Default::default()
            }],
        },
        ..ContainerStyle::default()
    };
    let border = ui_rect(0.0, 0.0, 100.0, 100.0);
    let padding = ui_rect(10.0, 10.0, 80.0, 80.0);
    let content = ui_rect(20.0, 20.0, 60.0, 60.0);
    let mut cmd_buf = Vec::new();
    draw_background(
        &mut cmd_buf,
        &border,
        &padding,
        &content,
        &style,
        BackgroundContext::default(),
        0.0,
        0.0,
        1.0,
    );
    let expected = rounded_rect_path(
        20.0,
        20.0,
        60.0,
        60.0,
        (0.0, 0.0),
        (0.0, 0.0),
        (0.0, 0.0),
        (0.0, 0.0),
    );
    assert!(
        matches!(
            cmd_buf.first(),
            Some(DrawCommand::Fill { path, .. }) if *path == expected
        ),
        "gradient layer is clipped to the content box"
    );
}

#[test]
fn background_space_and_round_tile_positions_cover_the_area() {
    let (space_positions, _) =
        background_tile_positions(0.0, 30.0, 100.0, BackgroundRepeatAxis::Space);
    assert_eq!(space_positions, vec![0.0, 35.0, 70.0]);

    // `space` ignores position only when two or more tiles fit.
    let (space_positions, _) =
        background_tile_positions(12.0, 30.0, 100.0, BackgroundRepeatAxis::Space);
    assert_eq!(space_positions, vec![0.0, 35.0, 70.0]);
    let (single_space, _) =
        background_tile_positions(12.0, 80.0, 100.0, BackgroundRepeatAxis::Space);
    assert_eq!(single_space, vec![12.0]);

    let (round_positions, tile) =
        background_tile_positions(0.0, 30.0, 100.0, BackgroundRepeatAxis::Round);
    assert!((tile - 100.0 / 3.0).abs() < 1e-4);
    assert_eq!(round_positions.len(), 3);

    // `round` starts its tile grid at the resolved background-position.
    let (round_positions, tile) =
        background_tile_positions(5.0, 32.0, 72.0, BackgroundRepeatAxis::Round);
    assert!((tile - 36.0).abs() < 1e-4);
    assert_eq!(round_positions, vec![-31.0, 5.0, 41.0]);
}

#[test]
fn background_attachment_local_and_fixed_shift_drawing() {
    use crate::engine::layouter::types::{BackgroundDimension, BackgroundSize};
    use crate::engine::renderer_model::draw_command::Image;

    let make_style = |attachment| {
        let image = Image::from_rgba(1, 1, vec![255, 0, 0, 255]).unwrap();
        ContainerStyle {
            background: Background {
                color: None,
                layers: vec![BackgroundLayer {
                    image: Some(crate::engine::layouter::types::BackgroundImage::Image {
                        source: "x".into(),
                        image: Some(image),
                    }),
                    position: Default::default(),
                    size: BackgroundSize::Explicit {
                        width: BackgroundDimension::Length(30.0),
                        height: BackgroundDimension::Length(30.0),
                    },
                    repeat: BackgroundRepeat::NoRepeat,
                    attachment,
                    ..Default::default()
                }],
            },
            ..ContainerStyle::default()
        }
    };
    let fill_path = |style: &ContainerStyle, context: BackgroundContext| {
        let rect = ui_rect(0.0, 0.0, 100.0, 100.0);
        let mut commands = Vec::new();
        draw_background(
            &mut commands,
            &rect,
            &rect,
            &rect,
            style,
            context,
            0.0,
            0.0,
            1.0,
        );
        commands
            .iter()
            .find_map(|cmd| match cmd {
                DrawCommand::Fill { path, paint, .. } if matches!(paint.brush, Brush::Image(_)) => {
                    Some(path.clone())
                }
                _ => None,
            })
            .expect("image fill")
    };

    let local_context = BackgroundContext {
        own_scroll: (0.0, 20.0),
        ..Default::default()
    };
    assert_eq!(
        fill_path(&make_style(BackgroundAttachment::Local), local_context),
        rect_path(0.0, -20.0, 30.0, 30.0)
    );

    let fixed_context = BackgroundContext {
        accumulated_scroll: (0.0, 30.0),
        border_page_origin: (40.0, 50.0),
        viewport_size: (200.0, 150.0),
        ..Default::default()
    };
    assert_eq!(
        fill_path(&make_style(BackgroundAttachment::Fixed), fixed_context),
        rect_path(-40.0, -20.0, 30.0, 30.0)
    );
    assert_eq!(
        fill_path(&make_style(BackgroundAttachment::Scroll), fixed_context),
        rect_path(0.0, 0.0, 30.0, 30.0)
    );
}

#[test]
fn background_attachment_uses_generated_scroll_context() {
    use crate::engine::layouter::types::{BackgroundDimension, BackgroundSize};
    use crate::engine::renderer_model::draw_command::Image;

    let mk_box = |x: f32, y: f32, w: f32, h: f32| ui_layout::BoxModel {
        sticky_edges: None,
        border_box: ui_rect(x, y, w, h),
        padding_box: ui_rect(x, y, w, h),
        content_box: ui_rect(x, y, w, h),
        children_box: ui_rect(x, y, w, h),
    };
    for (attachment, child_scroll, expected_y) in [
        (BackgroundAttachment::Fixed, 0.0, 50.0),
        (BackgroundAttachment::Scroll, 0.0, 0.0),
        (BackgroundAttachment::Local, 10.0, -10.0),
    ] {
        let mut root = LayoutNode::new(Style::default());
        root.layout_box = ui_layout::LayoutBox::BlockBox(mk_box(0.0, 0.0, 100.0, 100.0));
        let mut child = LayoutNode::new(Style::default());
        child.layout_box = ui_layout::LayoutBox::BlockBox(mk_box(0.0, 0.0, 100.0, 100.0));
        root.children = vec![LayoutChild::Node(Box::new(child))];

        let image = Image::from_rgba(1, 1, vec![255; 4]).unwrap();
        let style = ContainerStyle {
            background: Background {
                color: None,
                layers: vec![BackgroundLayer {
                    image: Some(crate::engine::layouter::types::BackgroundImage::Image {
                        source: "x".into(),
                        image: Some(image),
                    }),
                    size: BackgroundSize::Explicit {
                        width: BackgroundDimension::Length(30.0),
                        height: BackgroundDimension::Length(30.0),
                    },
                    repeat: BackgroundRepeat::NoRepeat,
                    attachment,
                    ..Default::default()
                }],
            },
            ..ContainerStyle::default()
        };
        let info = mk_info_node(
            NodeKind::Container {
                scroll_x: false,
                scroll_y: true,
                scroll_offset_x: 0.0,
                scroll_offset_y: 50.0,
                style: ContainerStyle::default(),
                role: ContainerRole::Normal,
            },
            vec![mk_info_node(
                NodeKind::Container {
                    scroll_x: false,
                    scroll_y: false,
                    scroll_offset_x: 0.0,
                    scroll_offset_y: child_scroll,
                    style,
                    role: ContainerRole::Normal,
                },
                Vec::new(),
            )],
        );
        let mut commands = Vec::new();
        generate_draw_commands(&mut commands, &root, &info, (100.0, 100.0));
        let fill = commands
            .iter()
            .find_map(|cmd| match cmd {
                DrawCommand::Fill { path, paint, .. } if matches!(paint.brush, Brush::Image(_)) => {
                    Some(path)
                }
                _ => None,
            })
            .expect("image fill");
        assert_eq!(*fill, rect_path(0.0, expected_y, 30.0, 30.0));
    }
}

#[test]
fn background_geometry_uses_the_original_layer_index() {
    use crate::engine::renderer_model::draw_command::Image;
    use crate::engine::renderer_model::path::PathCommand;

    let path_size = |path: &Path| {
        let mut max = (0.0f32, 0.0f32);
        for command in &path.commands {
            match command {
                PathCommand::MoveTo { x, y } | PathCommand::LineTo { x, y } => {
                    max.0 = max.0.max(*x);
                    max.1 = max.1.max(*y);
                }
                _ => {}
            }
        }
        max
    };

    let top = Image::from_rgba(1, 1, vec![0, 0, 0, 0]).expect("top image");
    let bottom = Image::from_rgba(2, 1, vec![0; 8]).expect("bottom image");
    let top_id = top.id();
    let bottom_id = bottom.id();
    let style = ContainerStyle {
        background: Background {
            color: None,
            layers: vec![
                BackgroundLayer {
                    image: Some(crate::engine::layouter::types::BackgroundImage::Image {
                        source: "top".into(),
                        image: Some(top),
                    }),
                    position: Default::default(),
                    size: BackgroundSize::Explicit {
                        width: BackgroundDimension::Length(10.0),
                        height: BackgroundDimension::Length(10.0),
                    },
                    repeat: BackgroundRepeat::NoRepeat,
                    ..Default::default()
                },
                BackgroundLayer {
                    image: Some(crate::engine::layouter::types::BackgroundImage::Image {
                        source: "bottom".into(),
                        image: Some(bottom),
                    }),
                    position: Default::default(),
                    size: BackgroundSize::Explicit {
                        width: BackgroundDimension::Length(20.0),
                        height: BackgroundDimension::Length(20.0),
                    },
                    repeat: BackgroundRepeat::NoRepeat,
                    ..Default::default()
                },
            ],
        },
        ..ContainerStyle::default()
    };
    let rect = ui_rect(0.0, 0.0, 100.0, 100.0);
    let mut cmd_buf = Vec::new();
    draw_background(
        &mut cmd_buf,
        &rect,
        &rect,
        &rect,
        &style,
        BackgroundContext::default(),
        0.0,
        0.0,
        1.0,
    );

    let fills: Vec<(u64, (f32, f32))> = cmd_buf
        .iter()
        .filter_map(|cmd| match cmd {
            DrawCommand::Fill {
                path,
                paint:
                    Paint {
                        brush: Brush::Image(image),
                        ..
                    },
                ..
            } => Some((image.id(), path_size(path))),
            _ => None,
        })
        .collect();
    assert_eq!(
        fills,
        vec![(bottom_id, (20.0, 20.0)), (top_id, (10.0, 10.0))]
    );
}

fn ui_rect(x: f32, y: f32, w: f32, h: f32) -> ui_layout::Rect {
    ui_layout::Rect {
        x,
        y,
        width: w,
        height: h,
    }
}

#[derive(Debug)]
struct DrawingNode;

impl CustomNode for DrawingNode {
    fn draw_sized(
        &self,
        cmd_buf: &mut Vec<DrawCommand>,
        _text_style: &TextStyle,
        _text_flow_style: &TextFlowStyle,
        _style: &Style,
        size: ContentSize,
    ) {
        cmd_buf.push(DrawCommand::Fill {
            path: rect_path(0.0, 0.0, size.width, size.height),
            rule: FillRule::NonZero,
            paint: Paint {
                brush: Brush::Solid(Color(255, 0, 0, 255)),
                opacity: 1.0,
            },
        });
    }

    fn intrinsic_size(&self) -> ContentSize {
        ContentSize {
            width: 10.0,
            height: 10.0,
        }
    }
}

#[test]
fn inline_custom_content_uses_its_flow_root_position_once() {
    let mut root = LayoutNode::new(Style::default());
    root.layout_box = ui_layout::LayoutBox::BlockBox(ui_layout::BoxModel {
        sticky_edges: None,
        border_box: ui_rect(0.0, 0.0, 200.0, 200.0),
        padding_box: ui_rect(0.0, 0.0, 200.0, 200.0),
        content_box: ui_rect(0.0, 0.0, 200.0, 200.0),
        children_box: ui_rect(0.0, 0.0, 200.0, 200.0),
    });

    let inline_style = Style {
        display: ui_layout::Display::parse("inline-block").unwrap(),
        ..Style::default()
    };
    let mut custom = LayoutNode::new(inline_style.clone());
    custom.layout_box = ui_layout::LayoutBox::InlineBox(ui_layout::InlineBox {
        box_model: ui_layout::BoxModel {
            sticky_edges: None,
            border_box: ui_rect(3.0, 10.0, 20.0, 20.0),
            padding_box: ui_rect(4.0, 11.0, 18.0, 18.0),
            content_box: ui_rect(8.0, 15.0, 10.0, 10.0),
            children_box: ui_rect(8.0, 15.0, 10.0, 10.0),
        },
        line_spans: vec![ui_layout::LineSpan {
            x_range: 0.0..10.0,
            line_pos: (3.0, 10.0),
            line_index: 0,
        }],
    });
    root.children = vec![LayoutChild::Node(Box::new(custom))];

    let root_info = mk_info_node(
        NodeKind::Container {
            scroll_x: false,
            scroll_y: false,
            scroll_offset_x: 0.0,
            scroll_offset_y: 0.0,
            style: ContainerStyle::default(),
            role: ContainerRole::Normal,
        },
        vec![mk_info_node(
            NodeKind::Custom {
                node: Arc::new(DrawingNode),
                scroll_x: false,
                scroll_y: false,
                scroll_offset_x: 0.0,
                scroll_offset_y: 0.0,
                style: ContainerStyle::default(),
                layout_style: inline_style,
                text_style: TextStyle::default(),
                text_flow_style: TextFlowStyle::default(),
            },
            Vec::new(),
        )],
    );

    let mut commands = Vec::new();
    generate_draw_commands(&mut commands, &root, &root_info, (200.0, 200.0));
    assert!(count_balanced(&commands));

    let mut translations = Vec::new();
    for command in commands {
        match command {
            DrawCommand::PushTransform { transform } => {
                translations.push(transform.apply(0.0, 0.0));
            }
            DrawCommand::Fill { paint, .. } => {
                if !matches!(paint.brush, Brush::Solid(Color(255, 0, 0, 255))) {
                    translations.clear();
                    continue;
                }
                assert_eq!(translations, [(3.0, 10.0), (5.0, 5.0)]);
                assert_eq!(
                    translations
                        .iter()
                        .fold((0.0, 0.0), |(x, y), (dx, dy)| { (x + dx, y + dy) }),
                    (8.0, 15.0)
                );
                return;
            }
            _ => {}
        }
    }
    panic!("custom content fill was not emitted");
}

#[test]
fn test_single_box_model_is_balanced() {
    let box_model = ui_layout::BoxModel {
        sticky_edges: None,
        border_box: ui_rect(10.0, 20.0, 120.0, 60.0),
        padding_box: ui_rect(12.0, 22.0, 116.0, 56.0),
        content_box: ui_rect(12.0, 22.0, 116.0, 56.0),
        children_box: ui_rect(12.0, 22.0, 116.0, 56.0),
    };
    let style = ContainerStyle::default();
    let mut buf = Vec::new();
    let state = push_box_model(
        &mut buf,
        &box_model,
        &style,
        0.0,
        0.0,
        false,
        true,
        true,
        true,
        1.0,
        BackgroundContext::default(),
    );
    // Scroll/content transforms are no-ops here (zero offsets); border
    // transform + clip + content are pushed while the box is open.
    assert!(buf.len() >= 2);
    // Opening pushes are not yet balanced: a clip and transforms are pending.
    assert!(!count_balanced(&buf));
    pop_box_model(&mut buf, state);
    assert!(count_balanced(&buf));
}

#[test]
fn transform_origin_is_element_center() {
    let box_model = ui_layout::BoxModel {
        sticky_edges: None,
        border_box: ui_rect(10.0, 20.0, 100.0, 50.0),
        padding_box: ui_rect(12.0, 22.0, 96.0, 46.0),
        content_box: ui_rect(12.0, 22.0, 96.0, 46.0),
        children_box: ui_rect(12.0, 22.0, 96.0, 46.0),
    };
    let style = ContainerStyle {
        transform: Some(AffineTransform::rotate(std::f32::consts::FRAC_PI_2)),
        ..Default::default()
    };
    let mut buf = Vec::new();
    let state = push_box_model(
        &mut buf,
        &box_model,
        &style,
        0.0,
        0.0,
        false,
        true,
        true,
        true,
        1.0,
        BackgroundContext::default(),
    );
    pop_box_model(&mut buf, state);

    // Commands: [border translate(10,20), centered transform, content translate(..)].
    let transforms: Vec<&AffineTransform> = buf
        .iter()
        .filter_map(|cmd| match cmd {
            DrawCommand::PushTransform { transform } => Some(transform),
            _ => None,
        })
        .collect();
    assert!(transforms.len() >= 2);
    let centered = transforms[1];

    // Expected: translate(50, 25) * rotate(90deg) * translate(-50, -25).
    let expected = AffineTransform::translate(50.0, 25.0)
        .then(&AffineTransform::rotate(std::f32::consts::FRAC_PI_2))
        .then(&AffineTransform::translate(-50.0, -25.0));
    assert!((centered.m11 - expected.m11).abs() < 1e-5);
    assert!((centered.m12 - expected.m12).abs() < 1e-5);
    assert!((centered.m21 - expected.m21).abs() < 1e-5);
    assert!((centered.m22 - expected.m22).abs() < 1e-5);
    assert!((centered.dx - expected.dx).abs() < 1e-5);
    assert!((centered.dy - expected.dy).abs() < 1e-5);

    // The element's center (local (50, 25)) must stay fixed under rotation.
    let (cx, cy) = centered.apply(50.0, 25.0);
    assert!((cx - 50.0).abs() < 1e-5, "center x = {cx}");
    assert!((cy - 25.0).abs() < 1e-5, "center y = {cy}");
}

#[test]
fn visible_overflow_does_not_clip_block_contents() {
    let box_model = ui_layout::BoxModel {
        sticky_edges: None,
        border_box: ui_rect(0.0, 0.0, 100.0, 50.0),
        padding_box: ui_rect(0.0, 0.0, 100.0, 50.0),
        content_box: ui_rect(0.0, 0.0, 100.0, 50.0),
        children_box: ui_rect(0.0, 0.0, 120.0, 60.0),
    };
    let mut commands = Vec::new();
    let state = push_box_model(
        &mut commands,
        &box_model,
        &ContainerStyle::default(),
        0.0,
        0.0,
        false,
        false,
        true,
        true,
        1.0,
        BackgroundContext::default(),
    );
    assert!(
        !commands
            .iter()
            .any(|command| matches!(command, DrawCommand::PushClip { .. }))
    );
    pop_box_model(&mut commands, state);
    assert!(count_balanced(&commands));
}

#[test]
fn test_nested_box_models_balanced() {
    let mk_box = |x: f32, y: f32, w: f32, h: f32| ui_layout::BoxModel {
        sticky_edges: None,
        border_box: ui_rect(x, y, w, h),
        padding_box: ui_rect(x + 2.0, y + 2.0, w - 4.0, h - 4.0),
        content_box: ui_rect(x + 2.0, y + 2.0, w - 4.0, h - 4.0),
        children_box: ui_rect(x + 2.0, y + 2.0, w - 4.0, h - 4.0),
    };
    let style = ContainerStyle::default();
    let mut buf = Vec::new();
    let outer = push_box_model(
        &mut buf,
        &mk_box(0.0, 0.0, 100.0, 100.0),
        &style,
        3.0,
        4.0,
        false,
        true,
        true,
        true,
        1.0,
        BackgroundContext::default(),
    );
    let inner = push_box_model(
        &mut buf,
        &mk_box(10.0, 10.0, 50.0, 50.0),
        &style,
        0.0,
        0.0,
        false,
        true,
        true,
        true,
        1.0,
        BackgroundContext::default(),
    );
    // Sanity: inner push generated commands (border + background + clip).
    assert!(!buf.is_empty());
    pop_box_model(&mut buf, inner);
    pop_box_model(&mut buf, outer);
    assert!(count_balanced(&buf));
}

#[test]
fn test_affine_transform_reexport() {
    let t = AffineTransform::translate(1.0, 2.0);
    assert_eq!(t.apply(0.0, 0.0), (1.0, 2.0));
}

/// Build an InfoNode subtree matching `generate_draw_commands`' expectation:
/// `kind` (with `style`), `children` (each with `kind`).
fn mk_info_node(kind: NodeKind, children: Vec<InfoNode>) -> InfoNode {
    InfoNode {
        kind,
        children,
        dom_id: None,
    }
}

fn hidden_container_info(children: Vec<InfoNode>) -> InfoNode {
    let style = ContainerStyle {
        visibility: Visibility::Hidden,
        ..ContainerStyle::default()
    };
    mk_info_node(
        NodeKind::Container {
            scroll_x: false,
            scroll_y: false,
            scroll_offset_x: 0.0,
            scroll_offset_y: 0.0,
            style,
            role: ContainerRole::Normal,
        },
        children,
    )
}

fn visible_container_info(children: Vec<InfoNode>) -> InfoNode {
    let style = ContainerStyle {
        background: Background {
            color: Some(Color(255, 0, 0, 255)),
            layers: Vec::new(),
        },
        ..ContainerStyle::default()
    };
    mk_info_node(
        NodeKind::Container {
            scroll_x: false,
            scroll_y: false,
            scroll_offset_x: 0.0,
            scroll_offset_y: 0.0,
            style,
            role: ContainerRole::Normal,
        },
        children,
    )
}

/// A `visibility: hidden` ancestor must NOT prune explicitly visible
/// descendants: the hidden box paints nothing itself, but its visible
/// children still emit draw commands (CSS `visibility` is per-element,
/// unlike `display: none`). This is what Reddit's FOUC-guard CSS relies
/// on (`:not(:defined) { visibility: hidden }` plus explicit
/// `visibility: visible` on descendants).
#[test]
fn hidden_ancestor_does_not_prune_visible_descendants() {
    let ui_rect = |x: f32, y: f32, w: f32, h: f32| ui_layout::Rect {
        x,
        y,
        width: w,
        height: h,
    };
    let mk_box = |x: f32, y: f32, w: f32, h: f32| ui_layout::BoxModel {
        sticky_edges: None,
        border_box: ui_rect(x, y, w, h),
        padding_box: ui_rect(x, y, w, h),
        content_box: ui_rect(x, y, w, h),
        children_box: ui_rect(x, y, w, h),
    };

    // hidden ancestor (with a background) → visible child (with a background)
    let mut hidden_root = LayoutNode::new(Style::default());
    hidden_root.layout_box = ui_layout::LayoutBox::BlockBox(mk_box(0.0, 0.0, 100.0, 100.0));
    let mut visible_child = LayoutNode::new(Style::default());
    visible_child.layout_box = ui_layout::LayoutBox::BlockBox(mk_box(0.0, 0.0, 50.0, 50.0));
    hidden_root.children = vec![LayoutChild::Node(Box::new(visible_child))];

    let hidden_info = hidden_container_info(vec![visible_container_info(Vec::new())]);

    let mut commands = Vec::new();
    generate_draw_commands(&mut commands, &hidden_root, &hidden_info, (100.0, 100.0));

    // The visible descendant still generates commands.
    assert!(
        !commands.is_empty(),
        "visible descendants of a hidden ancestor must still draw"
    );
    assert!(count_balanced(&commands));
}

/// A fully hidden subtree (every node computed hidden) paints nothing:
/// no backgrounds, borders, or text.
#[test]
fn fully_hidden_subtree_paints_nothing() {
    let ui_rect = |x: f32, y: f32, w: f32, h: f32| ui_layout::Rect {
        x,
        y,
        width: w,
        height: h,
    };
    let mk_box = |x: f32, y: f32, w: f32, h: f32| ui_layout::BoxModel {
        sticky_edges: None,
        border_box: ui_rect(x, y, w, h),
        padding_box: ui_rect(x, y, w, h),
        content_box: ui_rect(x, y, w, h),
        children_box: ui_rect(x, y, w, h),
    };

    let mut hidden_root = LayoutNode::new(Style::default());
    hidden_root.layout_box = ui_layout::LayoutBox::BlockBox(mk_box(0.0, 0.0, 100.0, 100.0));
    let mut hidden_child = LayoutNode::new(Style::default());
    hidden_child.layout_box = ui_layout::LayoutBox::BlockBox(mk_box(0.0, 0.0, 50.0, 50.0));
    hidden_root.children = vec![LayoutChild::Node(Box::new(hidden_child))];

    let hidden_info = hidden_container_info(vec![hidden_container_info(Vec::new())]);

    let mut commands = Vec::new();
    generate_draw_commands(&mut commands, &hidden_root, &hidden_info, (100.0, 100.0));

    assert!(
        commands.is_empty(),
        "a fully hidden subtree must not paint, got {commands:?}"
    );
}

/// Collect the sequence of scroll-related transforms in `commands` as
/// `(translate_x, translate_y)` tuples, in order.
fn scroll_translates(commands: &[DrawCommand]) -> Vec<(f32, f32)> {
    let mut tx: Vec<f32> = Vec::new();
    let mut ty: Vec<f32> = Vec::new();
    let mut out = Vec::new();
    for cmd in commands {
        match cmd {
            DrawCommand::PushTransform { transform } => {
                tx.push(transform.apply(0.0, 0.0).0);
                ty.push(transform.apply(0.0, 0.0).1);
                out.push((transform.apply(0.0, 0.0).0, transform.apply(0.0, 0.0).1));
            }
            DrawCommand::PopTransform => {
                if let (Some(x), Some(y)) = (tx.pop(), ty.pop()) {
                    out.push((-x, -y));
                }
            }
            _ => {}
        }
    }
    out
}

#[test]
fn fixed_node_cancels_inherited_scroll_offset() {
    let ui_rect = |x: f32, y: f32, w: f32, h: f32| ui_layout::Rect {
        x,
        y,
        width: w,
        height: h,
    };
    let mk_box = |x: f32, y: f32, w: f32, h: f32| ui_layout::BoxModel {
        sticky_edges: None,
        border_box: ui_rect(x, y, w, h),
        padding_box: ui_rect(x, y, w, h),
        content_box: ui_rect(x, y, w, h),
        children_box: ui_rect(x, y, w, h),
    };

    // A scrollable ancestor (scrolled by 50px) containing a fixed child.
    let scroller_style = Style::default();
    let mut scroller = LayoutNode::new(scroller_style);
    scroller.layout_box = ui_layout::LayoutBox::BlockBox(mk_box(0.0, 0.0, 100.0, 100.0));

    let mut fixed_style = Style::default();
    fixed_style.position.kind = Position::Fixed;
    let fixed = LayoutNode::new(fixed_style);
    scroller.children = vec![LayoutChild::Node(Box::new(fixed))];

    let scroller_info = mk_info_node(
        NodeKind::Container {
            scroll_x: true,
            scroll_y: true,
            scroll_offset_x: 0.0,
            scroll_offset_y: 50.0,
            style: ContainerStyle::default(),
            role: ContainerRole::Normal,
        },
        vec![mk_info_node(
            NodeKind::Container {
                scroll_x: false,
                scroll_y: false,
                scroll_offset_x: 0.0,
                scroll_offset_y: 0.0,
                style: ContainerStyle::default(),
                role: ContainerRole::Normal,
            },
            Vec::new(),
        )],
    );

    let mut commands = Vec::new();
    generate_draw_commands(&mut commands, &scroller, &scroller_info, (100.0, 100.0));
    assert!(count_balanced(&commands));

    // The fixed child must push a transform cancelling the ancestor's
    // 50px scroll: `(-0, +50)` cancels the inherited `(0, -50)`.
    let translates = scroll_translates(&commands);
    assert!(
        translates.contains(&(0.0, 50.0)),
        "expected a scroll-cancelling transform, got {translates:?}"
    );
}

#[test]
fn positive_z_index_child_paints_after_later_normal_sibling() {
    let box_model = |x: f32| ui_layout::BoxModel {
        sticky_edges: None,
        border_box: ui_rect(x, 0.0, 50.0, 50.0),
        padding_box: ui_rect(x, 0.0, 50.0, 50.0),
        content_box: ui_rect(x, 0.0, 50.0, 50.0),
        children_box: ui_rect(x, 0.0, 50.0, 50.0),
    };
    let mut root = LayoutNode::new(Style::default());
    root.layout_box = ui_layout::LayoutBox::BlockBox(box_model(0.0));
    let mut front = LayoutNode::new(Style::default());
    front.layout_box = ui_layout::LayoutBox::BlockBox(box_model(0.0));
    let mut normal = LayoutNode::new(Style::default());
    normal.layout_box = ui_layout::LayoutBox::BlockBox(box_model(0.0));
    root.children = vec![
        LayoutChild::Node(Box::new(front)),
        LayoutChild::Node(Box::new(normal)),
    ];

    let child_info = |color, z_index| {
        mk_info_node(
            NodeKind::Container {
                scroll_x: false,
                scroll_y: false,
                scroll_offset_x: 0.0,
                scroll_offset_y: 0.0,
                style: ContainerStyle {
                    background: Background {
                        color: Some(color),
                        layers: Vec::new(),
                    },
                    z_index,
                    ..ContainerStyle::default()
                },
                role: ContainerRole::Normal,
            },
            Vec::new(),
        )
    };
    let root_info = mk_info_node(
        NodeKind::Container {
            scroll_x: false,
            scroll_y: false,
            scroll_offset_x: 0.0,
            scroll_offset_y: 0.0,
            style: ContainerStyle::default(),
            role: ContainerRole::Normal,
        },
        vec![
            child_info(Color(255, 0, 0, 255), Some(10)),
            child_info(Color(0, 0, 255, 255), None),
        ],
    );

    let mut commands = Vec::new();
    generate_draw_commands(&mut commands, &root, &root_info, (100.0, 100.0));
    let colors: Vec<_> = commands
        .iter()
        .filter_map(|command| match command {
            DrawCommand::Fill {
                paint:
                    Paint {
                        brush: Brush::Solid(color),
                        ..
                    },
                ..
            } => Some(*color),
            _ => None,
        })
        .collect();
    assert_eq!(
        colors,
        vec![
            Color(255, 0, 0, 255),
            Color(0, 0, 255, 255),
            Color(255, 0, 0, 255)
        ]
    );
    assert!(count_balanced(&commands));
}

fn sticky_viewport(scroll: (f32, f32)) -> StickyViewport {
    StickyViewport {
        top_left: (-scroll.0, scroll.1),
        size: (800.0, 500.0),
    }
}

fn sticky_edges(top: Option<f32>, bottom: Option<f32>) -> EdgeOption {
    EdgeOption {
        left: None,
        top,
        right: None,
        bottom,
    }
}

#[test]
fn test_sticky_offset_top_sticks_to_viewport_top() {
    // Natural y=600, viewport scrolled 600px: the box's top edge is pinned
    // at the viewport top + 10.
    let (dx, dy) = sticky_offset(
        &sticky_edges(Some(10.0), None),
        &ui_rect(0.0, 600.0, 100.0, 50.0),
        sticky_viewport((0.0, 600.0)),
        (800.0, 2000.0),
    );
    assert_eq!((dx, dy), (0.0, 10.0));
}

#[test]
fn test_sticky_offset_bottom_pushes_up() {
    // Natural bottom (1000) is below the viewport bottom minus the inset
    // (490): the box is pulled up by 510.
    let (dx, dy) = sticky_offset(
        &sticky_edges(None, Some(10.0)),
        &ui_rect(0.0, 900.0, 100.0, 100.0),
        sticky_viewport((0.0, 0.0)),
        (800.0, 2000.0),
    );
    assert_eq!((dx, dy), (0.0, -510.0));
}

#[test]
fn test_sticky_offset_no_movement_when_in_view() {
    let (dx, dy) = sticky_offset(
        &sticky_edges(Some(10.0), None),
        &ui_rect(0.0, 50.0, 100.0, 50.0),
        sticky_viewport((0.0, 0.0)),
        (800.0, 2000.0),
    );
    assert_eq!((dx, dy), (0.0, 0.0));
}

#[test]
fn test_sticky_offset_containing_block_hi_clamp() {
    // A box taller than the visible area near the container end must not
    // be pushed past the containing block bottom (natural bottom is
    // already at 1300, the container end).
    let (dx, dy) = sticky_offset(
        &sticky_edges(Some(10.0), None),
        &ui_rect(0.0, 900.0, 100.0, 400.0),
        sticky_viewport((0.0, 900.0)),
        (800.0, 1300.0),
    );
    assert_eq!((dx, dy), (0.0, 0.0));
}

#[test]
fn test_sticky_offset_inset_fit_ignores_end_edge_without_room() {
    // Both insets set but the sticky view rectangle is shorter than the
    // box: the bottom inset is ignored, the box sticks to its top edge.
    let (dx, dy) = sticky_offset(
        &sticky_edges(Some(10.0), Some(10.0)),
        &ui_rect(0.0, 100.0, 100.0, 500.0),
        sticky_viewport((0.0, 0.0)),
        (800.0, 2000.0),
    );
    assert_eq!((dx, dy), (0.0, 0.0));
}

#[test]
fn test_sticky_offset_horizontal_right_pushes_left() {
    // Box spans [850, 950], off-screen right of the 800-wide viewport; a
    // right inset of 10 pulls it left so its right edge sits at 790.
    let edges = EdgeOption {
        left: None,
        top: None,
        right: Some(10.0),
        bottom: None,
    };
    let (dx, dy) = sticky_offset(
        &edges,
        &ui_rect(850.0, 0.0, 100.0, 50.0),
        sticky_viewport((0.0, 0.0)),
        (2000.0, 2000.0),
    );
    assert_eq!((dx, dy), (-160.0, 0.0));
}

#[test]
fn sticky_node_pushes_sticky_offset_transform() {
    // Root acts as the page scrollport (scrolled 600px). A sticky child at
    // natural y=600 with top:10 must push a translate(0, 10).
    let ui_rect = |x: f32, y: f32, w: f32, h: f32| ui_layout::Rect {
        x,
        y,
        width: w,
        height: h,
    };
    let mk_box = |x: f32, y: f32, w: f32, h: f32| ui_layout::BoxModel {
        sticky_edges: None,
        border_box: ui_rect(x, y, w, h),
        padding_box: ui_rect(x, y, w, h),
        content_box: ui_rect(x, y, w, h),
        children_box: ui_rect(x, y, w, h),
    };

    let root_style = Style::default();
    let mut root = LayoutNode::new(root_style);
    root.layout_box = ui_layout::LayoutBox::BlockBox(mk_box(0.0, 0.0, 800.0, 2000.0));

    let mut sticky_style = Style::default();
    sticky_style.position.kind = Position::Sticky;
    let mut sticky = LayoutNode::new(sticky_style);
    let mut sticky_bm = mk_box(0.0, 600.0, 800.0, 100.0);
    sticky_bm.sticky_edges = Some(sticky_edges(Some(10.0), None));
    sticky.layout_box = ui_layout::LayoutBox::BlockBox(sticky_bm);
    root.children = vec![LayoutChild::Node(Box::new(sticky))];

    let root_info = mk_info_node(
        NodeKind::Container {
            scroll_x: false,
            scroll_y: false,
            scroll_offset_x: 0.0,
            scroll_offset_y: 600.0,
            style: ContainerStyle::default(),
            role: ContainerRole::Normal,
        },
        vec![mk_info_node(
            NodeKind::Container {
                scroll_x: false,
                scroll_y: false,
                scroll_offset_x: 0.0,
                scroll_offset_y: 0.0,
                style: ContainerStyle::default(),
                role: ContainerRole::Normal,
            },
            Vec::new(),
        )],
    );

    let mut commands = Vec::new();
    generate_draw_commands(&mut commands, &root, &root_info, (800.0, 500.0));
    assert!(count_balanced(&commands));

    let translates = scroll_translates(&commands);
    assert!(
        translates.contains(&(0.0, 10.0)),
        "expected a sticky top offset, got {translates:?}"
    );
}

#[test]
fn sticky_node_bottom_pushes_up() {
    // Same setup but bottom:10, unscrolled, natural y=900: pulled up by 510.
    let ui_rect = |x: f32, y: f32, w: f32, h: f32| ui_layout::Rect {
        x,
        y,
        width: w,
        height: h,
    };
    let mk_box = |x: f32, y: f32, w: f32, h: f32| ui_layout::BoxModel {
        sticky_edges: None,
        border_box: ui_rect(x, y, w, h),
        padding_box: ui_rect(x, y, w, h),
        content_box: ui_rect(x, y, w, h),
        children_box: ui_rect(x, y, w, h),
    };

    let root_style = Style::default();
    let mut root = LayoutNode::new(root_style);
    root.layout_box = ui_layout::LayoutBox::BlockBox(mk_box(0.0, 0.0, 800.0, 2000.0));

    let mut sticky_style = Style::default();
    sticky_style.position.kind = Position::Sticky;
    let mut sticky = LayoutNode::new(sticky_style);
    let mut sticky_bm = mk_box(0.0, 900.0, 800.0, 100.0);
    sticky_bm.sticky_edges = Some(sticky_edges(None, Some(10.0)));
    sticky.layout_box = ui_layout::LayoutBox::BlockBox(sticky_bm);
    root.children = vec![LayoutChild::Node(Box::new(sticky))];

    let root_info = mk_info_node(
        NodeKind::Container {
            scroll_x: false,
            scroll_y: false,
            scroll_offset_x: 0.0,
            scroll_offset_y: 0.0,
            style: ContainerStyle::default(),
            role: ContainerRole::Normal,
        },
        vec![mk_info_node(
            NodeKind::Container {
                scroll_x: false,
                scroll_y: false,
                scroll_offset_x: 0.0,
                scroll_offset_y: 0.0,
                style: ContainerStyle::default(),
                role: ContainerRole::Normal,
            },
            Vec::new(),
        )],
    );

    let mut commands = Vec::new();
    generate_draw_commands(&mut commands, &root, &root_info, (800.0, 500.0));
    assert!(count_balanced(&commands));

    let translates = scroll_translates(&commands);
    assert!(
        translates.contains(&(0.0, -510.0)),
        "expected a sticky bottom offset, got {translates:?}"
    );
}

/// A custom node that reports an open popup with a single fill command.
#[derive(Debug)]
struct PopupNode {
    open: bool,
    box_height: f32,
    popup_height: f32,
}

impl CustomNode for PopupNode {
    fn draw_sized(
        &self,
        _cmd_buf: &mut Vec<DrawCommand>,
        _text_style: &TextStyle,
        _text_flow_style: &TextFlowStyle,
        _style: &Style,
        _size: ContentSize,
    ) {
    }

    fn intrinsic_size(&self) -> ContentSize {
        ContentSize {
            width: 120.0,
            height: self.box_height,
        }
    }

    fn popup(&self, _text_style: &TextStyle, _text_flow_style: &TextFlowStyle) -> Option<Popup> {
        self.open.then(|| Popup {
            rect: crate::engine::renderer_model::Rect {
                x: 0.0,
                y: self.box_height,
                width: 120.0,
                height: self.popup_height,
            },
            commands: vec![DrawCommand::Fill {
                path: rect_path(0.0, self.box_height, 120.0, self.popup_height),
                rule: FillRule::NonZero,
                paint: Paint {
                    brush: Brush::Solid(Color(255, 0, 0, 255)),
                    opacity: 1.0,
                },
            }],
        })
    }
}

#[test]
fn popup_is_emitted_as_top_layer_at_node_position() {
    // A select-like node with an open popup nested inside a scrollable
    // container: node content origin (10+5, 20+0) = (15, 20), inherited
    // scroll offset 50 → popup translate (15, 20-50) = (15, -30).
    let node: Arc<dyn CustomNode> = Arc::new(PopupNode {
        open: true,
        box_height: 28.0,
        popup_height: 84.0,
    });

    let mk_box = |x: f32, y: f32, w: f32, h: f32| ui_layout::BoxModel {
        sticky_edges: None,
        border_box: ui_rect(x, y, w, h),
        padding_box: ui_rect(x, y, w, h),
        content_box: ui_rect(x, y, w, h),
        children_box: ui_rect(x, y, w, h),
    };

    let mut root = LayoutNode::new(Style::default());
    root.layout_box = ui_layout::LayoutBox::BlockBox(mk_box(0.0, 0.0, 200.0, 200.0));

    let mut scroller = LayoutNode::new(Style::default());
    scroller.layout_box = ui_layout::LayoutBox::BlockBox(mk_box(10.0, 20.0, 160.0, 100.0));

    let mut custom = LayoutNode::new(Style::default());
    custom.layout_box = ui_layout::LayoutBox::BlockBox(mk_box(5.0, 0.0, 120.0, 28.0));
    scroller.children = vec![LayoutChild::Node(Box::new(custom))];
    root.children = vec![LayoutChild::Node(Box::new(scroller))];

    let root_info = mk_info_node(
        NodeKind::Container {
            scroll_x: false,
            scroll_y: false,
            scroll_offset_x: 0.0,
            scroll_offset_y: 0.0,
            style: ContainerStyle::default(),
            role: ContainerRole::Normal,
        },
        vec![mk_info_node(
            NodeKind::Container {
                scroll_x: false,
                scroll_y: true,
                scroll_offset_x: 0.0,
                scroll_offset_y: 50.0,
                style: ContainerStyle::default(),
                role: ContainerRole::Normal,
            },
            vec![mk_info_node(
                NodeKind::Custom {
                    node,
                    scroll_x: false,
                    scroll_y: false,
                    scroll_offset_x: 0.0,
                    scroll_offset_y: 0.0,
                    style: ContainerStyle::default(),
                    layout_style: Style::default(),
                    text_style: TextStyle::default(),
                    text_flow_style: TextFlowStyle::default(),
                },
                Vec::new(),
            )],
        )],
    );

    let mut commands = Vec::new();
    generate_draw_commands(&mut commands, &root, &root_info, (200.0, 200.0));
    assert!(count_balanced(&commands));

    // The default styles paint nothing, so the only fill in the buffer is
    // the popup, emitted after every clip/transform.
    let fills = commands
        .iter()
        .filter(|cmd| matches!(cmd, DrawCommand::Fill { .. }))
        .count();
    assert_eq!(fills, 1, "popup must be the only painted box");

    match &commands[commands.len() - 3..] {
        [
            DrawCommand::PushTransform { transform },
            DrawCommand::Fill { .. },
            DrawCommand::PopTransform,
        ] => {
            assert_eq!(transform.apply(0.0, 0.0), (15.0, -30.0));
        }
        _ => panic!("expected trailing popup PushTransform/Fill/PopTransform"),
    }
}

#[test]
fn closed_popup_is_not_emitted() {
    let node: Arc<dyn CustomNode> = Arc::new(PopupNode {
        open: false,
        box_height: 28.0,
        popup_height: 84.0,
    });

    let mk_box = |x: f32, y: f32, w: f32, h: f32| ui_layout::BoxModel {
        sticky_edges: None,
        border_box: ui_rect(x, y, w, h),
        padding_box: ui_rect(x, y, w, h),
        content_box: ui_rect(x, y, w, h),
        children_box: ui_rect(x, y, w, h),
    };

    let mut root = LayoutNode::new(Style::default());
    root.layout_box = ui_layout::LayoutBox::BlockBox(mk_box(0.0, 0.0, 200.0, 200.0));
    let mut custom = LayoutNode::new(Style::default());
    custom.layout_box = ui_layout::LayoutBox::BlockBox(mk_box(0.0, 0.0, 120.0, 28.0));
    root.children = vec![LayoutChild::Node(Box::new(custom))];

    let root_info = mk_info_node(
        NodeKind::Container {
            scroll_x: false,
            scroll_y: false,
            scroll_offset_x: 0.0,
            scroll_offset_y: 0.0,
            style: ContainerStyle::default(),
            role: ContainerRole::Normal,
        },
        vec![mk_info_node(
            NodeKind::Custom {
                node,
                scroll_x: false,
                scroll_y: false,
                scroll_offset_x: 0.0,
                scroll_offset_y: 0.0,
                style: ContainerStyle::default(),
                layout_style: Style::default(),
                text_style: TextStyle::default(),
                text_flow_style: TextFlowStyle::default(),
            },
            Vec::new(),
        )],
    );

    let mut commands = Vec::new();
    generate_draw_commands(&mut commands, &root, &root_info, (200.0, 200.0));
    assert!(count_balanced(&commands));
    assert_eq!(
        commands
            .iter()
            .filter(|cmd| matches!(cmd, DrawCommand::Fill { .. }))
            .count(),
        0
    );
}

#[test]
fn canvas_background_inherits_from_body_when_html_has_none() {
    // html has no background, body has red → canvas paints red.
    let body_info = mk_info_node(
        NodeKind::Container {
            scroll_x: false,
            scroll_y: false,
            scroll_offset_x: 0.0,
            scroll_offset_y: 0.0,
            style: ContainerStyle {
                background: Background {
                    color: Some(Color(255, 0, 0, 255)),
                    layers: Vec::new(),
                },
                tag: Some("body".to_string()),
                ..ContainerStyle::default()
            },
            role: ContainerRole::Normal,
        },
        Vec::new(),
    );
    let html_info = mk_info_node(
        NodeKind::Container {
            scroll_x: false,
            scroll_y: false,
            scroll_offset_x: 0.0,
            scroll_offset_y: 0.0,
            style: ContainerStyle {
                background: Background::default(),
                tag: Some("html".to_string()),
                ..ContainerStyle::default()
            },
            role: ContainerRole::Normal,
        },
        vec![body_info],
    );
    let root_info = mk_info_node(
        NodeKind::Container {
            scroll_x: false,
            scroll_y: false,
            scroll_offset_x: 0.0,
            scroll_offset_y: 0.0,
            style: ContainerStyle::default(),
            role: ContainerRole::Normal,
        },
        vec![html_info],
    );

    let mut commands = Vec::new();
    generate_draw_commands(
        &mut commands,
        &LayoutNode::new(Style::default()),
        &root_info,
        (100.0, 100.0),
    );

    let fills: Vec<_> = commands
        .iter()
        .filter_map(|cmd| match cmd {
            DrawCommand::Fill {
                paint:
                    Paint {
                        brush: Brush::Solid(color),
                        ..
                    },
                ..
            } => Some(*color),
            _ => None,
        })
        .collect();

    // Canvas paints body's red, then html paints (none), then body paints red again.
    assert!(
        fills.contains(&Color(255, 0, 0, 255)),
        "canvas should paint body's red background, got {fills:?}"
    );
}

#[test]
fn canvas_background_uses_html_when_both_specified() {
    // html has green, body has red → canvas paints html's green (html wins).
    let body_info = mk_info_node(
        NodeKind::Container {
            scroll_x: false,
            scroll_y: false,
            scroll_offset_x: 0.0,
            scroll_offset_y: 0.0,
            style: ContainerStyle {
                background: Background {
                    color: Some(Color(255, 0, 0, 255)),
                    layers: Vec::new(),
                },
                tag: Some("body".to_string()),
                ..ContainerStyle::default()
            },
            role: ContainerRole::Normal,
        },
        Vec::new(),
    );
    let html_info = mk_info_node(
        NodeKind::Container {
            scroll_x: false,
            scroll_y: false,
            scroll_offset_x: 0.0,
            scroll_offset_y: 0.0,
            style: ContainerStyle {
                background: Background {
                    color: Some(Color(0, 255, 0, 255)),
                    layers: Vec::new(),
                },
                tag: Some("html".to_string()),
                ..ContainerStyle::default()
            },
            role: ContainerRole::Normal,
        },
        vec![body_info],
    );
    let root_info = mk_info_node(
        NodeKind::Container {
            scroll_x: false,
            scroll_y: false,
            scroll_offset_x: 0.0,
            scroll_offset_y: 0.0,
            style: ContainerStyle::default(),
            role: ContainerRole::Normal,
        },
        vec![html_info],
    );

    let mut commands = Vec::new();
    generate_draw_commands(
        &mut commands,
        &LayoutNode::new(Style::default()),
        &root_info,
        (100.0, 100.0),
    );

    let fills: Vec<_> = commands
        .iter()
        .filter_map(|cmd| match cmd {
            DrawCommand::Fill {
                paint:
                    Paint {
                        brush: Brush::Solid(color),
                        ..
                    },
                ..
            } => Some(*color),
            _ => None,
        })
        .collect();

    assert!(
        fills.contains(&Color(0, 255, 0, 255)),
        "canvas should paint html's green background, got {fills:?}"
    );
    assert!(
        fills[0] == Color(0, 255, 0, 255),
        "first canvas fill should be html's green background"
    );
}

#[test]
fn canvas_background_transparent_when_neither_html_nor_body_has_background() {
    let body_info = mk_info_node(
        NodeKind::Container {
            scroll_x: false,
            scroll_y: false,
            scroll_offset_x: 0.0,
            scroll_offset_y: 0.0,
            style: ContainerStyle {
                tag: Some("body".to_string()),
                ..ContainerStyle::default()
            },
            role: ContainerRole::Normal,
        },
        Vec::new(),
    );
    let html_info = mk_info_node(
        NodeKind::Container {
            scroll_x: false,
            scroll_y: false,
            scroll_offset_x: 0.0,
            scroll_offset_y: 0.0,
            style: ContainerStyle {
                tag: Some("html".to_string()),
                ..ContainerStyle::default()
            },
            role: ContainerRole::Normal,
        },
        vec![body_info],
    );
    let root_info = mk_info_node(
        NodeKind::Container {
            scroll_x: false,
            scroll_y: false,
            scroll_offset_x: 0.0,
            scroll_offset_y: 0.0,
            style: ContainerStyle::default(),
            role: ContainerRole::Normal,
        },
        vec![html_info],
    );

    let mut commands = Vec::new();
    generate_draw_commands(
        &mut commands,
        &LayoutNode::new(Style::default()),
        &root_info,
        (100.0, 100.0),
    );

    let fill_count = commands
        .iter()
        .filter(|cmd| matches!(cmd, DrawCommand::Fill { .. }))
        .count();
    assert_eq!(
        fill_count, 0,
        "no canvas background fill when neither html nor body has background"
    );
}

#[test]
fn canvas_background_inherits_body_gradient_when_html_has_none() {
    use crate::engine::layouter::types::{Gradient, GradientKind, GradientSpread};

    let gradient = Gradient {
        kind: GradientKind::Linear { angle: 0.0 },
        stops: Vec::new(),
        spread: GradientSpread::Pad,
    };
    let body_info = mk_info_node(
        NodeKind::Container {
            scroll_x: false,
            scroll_y: false,
            scroll_offset_x: 0.0,
            scroll_offset_y: 0.0,
            style: ContainerStyle {
                background: Background {
                    color: None,
                    layers: vec![crate::engine::layouter::types::BackgroundLayer {
                        image: Some(crate::engine::layouter::types::BackgroundImage::Gradient(
                            gradient,
                        )),
                        position: Default::default(),
                        size: Default::default(),
                        repeat: Default::default(),
                        ..Default::default()
                    }],
                },
                tag: Some("body".to_string()),
                ..ContainerStyle::default()
            },
            role: ContainerRole::Normal,
        },
        Vec::new(),
    );
    let html_info = mk_info_node(
        NodeKind::Container {
            scroll_x: false,
            scroll_y: false,
            scroll_offset_x: 0.0,
            scroll_offset_y: 0.0,
            style: ContainerStyle {
                background: Background::default(),
                tag: Some("html".to_string()),
                ..ContainerStyle::default()
            },
            role: ContainerRole::Normal,
        },
        vec![body_info],
    );
    let root_info = mk_info_node(
        NodeKind::Container {
            scroll_x: false,
            scroll_y: false,
            scroll_offset_x: 0.0,
            scroll_offset_y: 0.0,
            style: ContainerStyle::default(),
            role: ContainerRole::Normal,
        },
        vec![html_info],
    );

    let mut commands = Vec::new();
    generate_draw_commands(
        &mut commands,
        &LayoutNode::new(Style::default()),
        &root_info,
        (100.0, 100.0),
    );

    let gradient_count = commands
        .iter()
        .filter(|cmd| {
            matches!(
                cmd,
                DrawCommand::Fill {
                    paint: Paint {
                        brush: Brush::Gradient(_),
                        ..
                    },
                    ..
                }
            )
        })
        .count();

    assert!(
        gradient_count > 0,
        "canvas should paint body's gradient layer"
    );
}
