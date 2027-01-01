use super::*;
use crate::engine::renderer_model::{ellipse_path, rect_path, rounded_rect_path};

// A text source stub that never lays out text (geometry-only tests).
struct NoText;

impl TextLayoutSource for NoText {
    fn layout_text(
        &mut self,
        _text: &str,
        _style: &TextStyle,
        _flow_style: TextFlowStyle,
    ) -> Option<Arc<TextLayout>> {
        None
    }
}

// ── triangulate ───────────────────────────────────────────────────

fn area_sum(vertices: &[Vertex]) -> f32 {
    // Reconstruct screen-space triangles and sum their signed areas.
    let mut sum = 0.0f32;
    for tri in vertices.as_chunks::<3>().0 {
        let p0 = (
            (tri[0].position[0] + 1.0) / 2.0,
            -(tri[0].position[1] - 1.0) / 2.0,
        );
        let p1 = (
            (tri[1].position[0] + 1.0) / 2.0,
            -(tri[1].position[1] - 1.0) / 2.0,
        );
        let p2 = (
            (tri[2].position[0] + 1.0) / 2.0,
            -(tri[2].position[1] - 1.0) / 2.0,
        );
        sum += (p1.0 - p0.0) * (p2.1 - p0.1) - (p2.0 - p0.0) * (p1.1 - p0.1);
    }
    sum.abs() * 0.5
}

#[test]
fn test_triangulate_square() {
    let poly = [(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0)];
    let mut out = Vec::new();
    triangulate(&poly, &mut out);
    assert_eq!(out.len(), 2);
    // The two triangles must cover exactly the square.
    let covered = area_sum_tri(&poly, &out);
    assert!((covered - 100.0).abs() < 1e-3, "covered={covered}");
}

fn area_sum_tri(poly: &[(f32, f32)], tris: &[[u32; 3]]) -> f32 {
    let mut sum = 0.0;
    for &[i0, i1, i2] in tris {
        let a = poly[i0 as usize];
        let b = poly[i1 as usize];
        let c = poly[i2 as usize];
        sum += (b.0 - a.0) * (c.1 - a.1) - (c.0 - a.0) * (b.1 - a.1);
    }
    sum.abs() * 0.5
}

#[test]
fn test_triangulate_concave() {
    // Concave "arrowhead" shape; a fan from v0 would spill outside.
    let poly = [
        (0.0, 0.0),
        (10.0, 0.0),
        (10.0, 10.0),
        (5.0, 5.0),
        (0.0, 10.0),
    ];
    let mut out = Vec::new();
    triangulate(&poly, &mut out);
    assert!(!out.is_empty());
    let poly_area = polygon_area(&poly).abs();
    let covered = area_sum_tri(&poly, &out);
    assert!(
        (covered - poly_area).abs() < 1e-3,
        "covered={covered} expected={poly_area}"
    );
}

// ── clip_against_edge / clip_ring_to_rect / emit_polygon_fill_with_colors ──

#[test]
fn test_clip_against_edge_left_keeps_points_inside() {
    let poly = [(10.0, 0.0), (20.0, 0.0), (20.0, 10.0), (10.0, 10.0)];
    let mut clipped = Vec::new();
    clip_against_edge(&poly, 0, 5.0, 0.0, 100.0, 100.0, &mut clipped);
    assert_eq!(clipped.len(), poly.len());
    for (x, _) in &clipped {
        assert!(*x >= 5.0);
    }
}

#[test]
fn test_emit_polygon_fill_with_colors_fully_inside() {
    let mut vertices = Vec::new();
    let points = [(0.0, 0.0), (100.0, 0.0), (100.0, 100.0), (0.0, 100.0)];
    let mut clip_in = Vec::new();
    let mut clip_out = Vec::new();
    let mut tris = Vec::new();
    let count = clip_ring_to_rect(&points, 0.0, 0.0, 200.0, 200.0, &mut clip_in, &mut clip_out);
    assert_eq!(count, 4);
    emit_polygon_fill_with_colors(
        &mut vertices,
        &clip_out[..count],
        &mut tris,
        200.0,
        200.0,
        |_, _| [1.0; 4],
    );
    assert_eq!(vertices.len(), 6);
}

#[test]
fn test_emit_polygon_fill_with_colors_fully_outside() {
    let mut vertices = Vec::new();
    let points = [(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0)];
    let mut clip_in = Vec::new();
    let mut clip_out = Vec::new();
    let mut tris = Vec::new();
    let count = clip_ring_to_rect(&points, 20.0, 20.0, 30.0, 30.0, &mut clip_in, &mut clip_out);
    assert_eq!(count, 0);
    emit_polygon_fill_with_colors(&mut vertices, &clip_out, &mut tris, 200.0, 200.0, |_, _| {
        [1.0; 4]
    });
    assert!(vertices.is_empty());
}

#[test]
fn test_emit_polygon_fill_with_colors_partially_inside() {
    let mut vertices = Vec::new();
    let points = [(0.0, 0.0), (50.0, 0.0), (50.0, 50.0), (0.0, 50.0)];
    let mut clip_in = Vec::new();
    let mut clip_out = Vec::new();
    let mut tris = Vec::new();
    let count = clip_ring_to_rect(&points, 10.0, 10.0, 40.0, 40.0, &mut clip_in, &mut clip_out);
    assert!(count >= 4);
    emit_polygon_fill_with_colors(
        &mut vertices,
        &clip_out[..count],
        &mut tris,
        100.0,
        100.0,
        |_, _| [1.0; 4],
    );
    assert!(!vertices.is_empty());
    assert_eq!(vertices.len() % 3, 0);
    for v in &vertices {
        let sx = (v.position[0] + 1.0) / 2.0 * 100.0;
        let sy = -(v.position[1] - 1.0) / 2.0 * 100.0;
        assert!((10.0 - 1e-3..=40.0 + 1e-3).contains(&sx), "sx={sx}");
        assert!((10.0 - 1e-3..=40.0 + 1e-3).contains(&sy), "sy={sy}");
    }
}

// ── ellipse_rx_for_corner ─────────────────────────────────────────

#[test]
fn test_ellipse_rx_for_corner_centered() {
    let rx = ellipse_rx_for_corner(100.0, 50.0, 200.0, 100.0);
    let expected = (20000.0f32).sqrt();
    assert!(
        (rx - expected).abs() < 0.01,
        "rx={} expected={}",
        rx,
        expected
    );
}

#[test]
fn test_ellipse_rx_for_corner_square() {
    let rx = ellipse_rx_for_corner(100.0, 100.0, 100.0, 100.0);
    let expected = (20000.0f32).sqrt();
    assert!(
        (rx - expected).abs() < 0.01,
        "rx={} expected={}",
        rx,
        expected
    );
}

#[test]
fn test_ellipse_rx_for_corner_zero_box() {
    assert_eq!(ellipse_rx_for_corner(50.0, 30.0, 100.0, 0.0), 50.0);
    assert_eq!(ellipse_rx_for_corner(50.0, 30.0, 0.0, 100.0), 50.0);
}

// ── color_at_point ────────────────────────────────────────────────

#[test]
fn test_color_at_point_center() {
    let d = color_at_point(100.0, 100.0, 50.0, 50.0, 100.0, 100.0);
    assert!((d - 0.0).abs() < 1e-6, "d={}", d);
}

#[test]
fn test_color_at_point_on_edge() {
    let d = color_at_point(100.0, 100.0, 50.0, 50.0, 150.0, 100.0);
    assert!((d - 1.0).abs() < 1e-6, "d={}", d);
}

#[test]
fn test_color_at_point_outside() {
    let d = color_at_point(100.0, 100.0, 50.0, 50.0, 200.0, 200.0);
    assert!((d - 1.0).abs() < 1e-6, "d={}", d);
}

#[test]
fn test_color_at_point_ellipse() {
    let d = color_at_point(0.0, 0.0, 100.0, 50.0, 50.0, 25.0);
    assert!((d - (0.5f32).sqrt()).abs() < 1e-6, "d={}", d);
}

// ── compute_radial_params ─────────────────────────────────────────

fn make_radial(shape: RadialShape, size: RadialSizeKind, position: (f32, f32)) -> GradientKind {
    GradientKind::Radial {
        shape,
        size,
        position,
    }
}

fn corners_from_rect(x: f32, y: f32, w: f32, h: f32) -> [(f32, f32); 4] {
    [(x, y), (x, y + h), (x + w, y), (x + w, y + h)]
}

#[test]
fn test_radial_circle_closest_side_centered() {
    let kind = make_radial(RadialShape::Circle, RadialSizeKind::ClosestSide, (0.5, 0.5));
    let (_cx, _cy, rx, ry) =
        compute_radial_params(&kind, &corners_from_rect(0.0, 0.0, 200.0, 100.0));
    assert!((rx - 50.0).abs() < 0.01, "rx={}", rx);
    assert!((ry - 50.0).abs() < 0.01, "ry={}", ry);
}

#[test]
fn test_radial_circle_farthest_corner_centered() {
    let kind = make_radial(
        RadialShape::Circle,
        RadialSizeKind::FarthestCorner,
        (0.5, 0.5),
    );
    let (_cx, _cy, rx, ry) =
        compute_radial_params(&kind, &corners_from_rect(0.0, 0.0, 200.0, 100.0));
    let expected = (100.0f32 * 100.0 + 50.0 * 50.0).sqrt();
    assert!(
        (rx - expected).abs() < 0.01,
        "rx={} expected={}",
        rx,
        expected
    );
    assert!((ry - expected).abs() < 0.01, "ry={}", ry);
}

#[test]
fn test_radial_ellipse_closest_side_centered() {
    let kind = make_radial(
        RadialShape::Ellipse,
        RadialSizeKind::ClosestSide,
        (0.5, 0.5),
    );
    let (_cx, _cy, rx, ry) =
        compute_radial_params(&kind, &corners_from_rect(0.0, 0.0, 200.0, 100.0));
    assert!((rx - 100.0).abs() < 0.01, "rx={}", rx);
    assert!((ry - 50.0).abs() < 0.01, "ry={}", ry);
}

#[test]
fn test_radial_ellipse_farthest_side_centered() {
    let kind = make_radial(
        RadialShape::Ellipse,
        RadialSizeKind::FarthestSide,
        (0.5, 0.5),
    );
    let (_cx, _cy, rx, ry) =
        compute_radial_params(&kind, &corners_from_rect(0.0, 0.0, 200.0, 100.0));
    assert!((rx - 100.0).abs() < 0.01, "rx={}", rx);
    assert!((ry - 50.0).abs() < 0.01, "ry={}", ry);
}

#[test]
fn test_radial_ellipse_closest_corner_centered() {
    let kind = make_radial(
        RadialShape::Ellipse,
        RadialSizeKind::ClosestCorner,
        (0.5, 0.5),
    );
    let (_cx, _cy, rx, ry) =
        compute_radial_params(&kind, &corners_from_rect(0.0, 0.0, 200.0, 100.0));
    let expected_rx = (20000.0f32).sqrt();
    let expected_ry = expected_rx * 100.0 / 200.0;
    assert!(
        (rx - expected_rx).abs() < 0.01,
        "rx={} expected={}",
        rx,
        expected_rx
    );
    assert!(
        (ry - expected_ry).abs() < 0.01,
        "ry={} expected={}",
        ry,
        expected_ry
    );
}

#[test]
fn test_radial_ellipse_farthest_corner_centered() {
    let kind = make_radial(
        RadialShape::Ellipse,
        RadialSizeKind::FarthestCorner,
        (0.5, 0.5),
    );
    let (_cx, _cy, rx, ry) =
        compute_radial_params(&kind, &corners_from_rect(0.0, 0.0, 200.0, 100.0));
    let expected_rx = (20000.0f32).sqrt();
    let expected_ry = expected_rx * 100.0 / 200.0;
    assert!(
        (rx - expected_rx).abs() < 0.01,
        "rx={} expected={}",
        rx,
        expected_rx
    );
    assert!(
        (ry - expected_ry).abs() < 0.01,
        "ry={} expected={}",
        ry,
        expected_ry
    );
}

#[test]
fn test_radial_ellipse_closest_corner_offset() {
    let kind = make_radial(
        RadialShape::Ellipse,
        RadialSizeKind::ClosestCorner,
        (0.2, 0.3),
    );
    let (_cx, _cy, rx, ry) =
        compute_radial_params(&kind, &corners_from_rect(0.0, 0.0, 200.0, 100.0));
    let expected_rx = (5200.0f32).sqrt();
    let expected_ry = expected_rx * 100.0 / 200.0;
    assert!(
        (rx - expected_rx).abs() < 0.1,
        "rx={} expected={}",
        rx,
        expected_rx
    );
    assert!(
        (ry - expected_ry).abs() < 0.1,
        "ry={} expected={}",
        ry,
        expected_ry
    );
}

#[test]
fn test_radial_ellipse_farthest_corner_offset() {
    let kind = make_radial(
        RadialShape::Ellipse,
        RadialSizeKind::FarthestCorner,
        (0.2, 0.3),
    );
    let (_cx, _cy, rx, ry) =
        compute_radial_params(&kind, &corners_from_rect(0.0, 0.0, 200.0, 100.0));
    let expected_rx = (45200.0f32).sqrt();
    let expected_ry = expected_rx * 100.0 / 200.0;
    assert!(
        (rx - expected_rx).abs() < 0.1,
        "rx={} expected={}",
        rx,
        expected_rx
    );
    assert!(
        (ry - expected_ry).abs() < 0.1,
        "ry={} expected={}",
        ry,
        expected_ry
    );
}

#[test]
fn test_radial_ellipse_explicit_percentage_resolves_against_box_axes() {
    // 30% of width (200) and 50% of height (100) => rx=60, ry=50.
    let kind = make_radial(
        RadialShape::Ellipse,
        RadialSizeKind::Explicit { rx: 0.3, ry: 0.5 },
        (0.5, 0.5),
    );
    let (_cx, _cy, rx, ry) =
        compute_radial_params(&kind, &corners_from_rect(0.0, 0.0, 200.0, 100.0));
    assert!((rx - 60.0).abs() < 0.01, "rx={}", rx);
    assert!((ry - 50.0).abs() < 0.01, "ry={}", ry);
}

// ── sample_gradient_stops / lerp_color ────────────────────────────

#[test]
fn test_lerp_color_srgb_vs_linear() {
    let red = Color(255, 0, 0, 255);
    let blue = Color(0, 0, 255, 255);
    let mixed = lerp_color(red, blue, 0.5);
    assert!(
        mixed.0 > 128,
        "R should be >128 in linear lerp, got {}",
        mixed.0
    );
    assert!(
        mixed.2 > 128,
        "B should be >128 in linear lerp, got {}",
        mixed.2
    );
}

#[test]
fn test_sample_gradient_single_stop() {
    let stops = vec![ColorStop {
        color: Color(255, 0, 0, 255),
        position: None,
    }];
    let c = sample_gradient_stops(&stops, 0.5);
    assert_eq!(c, Color(255, 0, 0, 255));
}

#[test]
fn test_sample_gradient_two_stops() {
    let stops = vec![
        ColorStop {
            color: Color(255, 0, 0, 255),
            position: None,
        },
        ColorStop {
            color: Color(0, 0, 255, 255),
            position: None,
        },
    ];
    let c0 = sample_gradient_stops(&stops, 0.0);
    assert_eq!(c0, Color(255, 0, 0, 255));
    let c1 = sample_gradient_stops(&stops, 1.0);
    assert_eq!(c1, Color(0, 0, 255, 255));
    let mid = sample_gradient_stops(&stops, 0.5);
    assert!(mid.0 > 0 && mid.0 < 255);
    assert!(mid.2 > 0 && mid.2 < 255);
}

// ── compute_gradient_corner_colors_extent ─────────────────────────

#[test]
fn test_linear_gradient_extent_clipped() {
    let gradient = Gradient {
        spread: GradientSpread::default(),
        kind: GradientKind::Linear { angle: 90.0 },
        stops: vec![
            ColorStop {
                color: Color(255, 0, 0, 255),
                position: None,
            },
            ColorStop {
                color: Color(0, 0, 255, 255),
                position: None,
            },
        ],
    };
    let full = [(0.0, 0.0), (0.0, 100.0), (200.0, 0.0), (200.0, 100.0)];
    let visible = [(120.0, 0.0), (120.0, 100.0), (200.0, 0.0), (200.0, 100.0)];

    let colors = compute_gradient_corner_colors_extent(&gradient, &full, &visible);
    for (i, c) in colors.iter().enumerate() {
        assert!(
            c.2 > c.0,
            "Corner {} should be more blue (got r={}, b={})",
            i,
            c.0,
            c.2
        );
    }
    assert!(colors[0].0 > colors[2].0, "TL should have more red than TR");
}

#[test]
fn test_linear_gradient_extent_unclipped() {
    let gradient = Gradient {
        spread: GradientSpread::default(),
        kind: GradientKind::Linear { angle: 90.0 },
        stops: vec![
            ColorStop {
                color: Color(255, 0, 0, 255),
                position: None,
            },
            ColorStop {
                color: Color(0, 0, 255, 255),
                position: None,
            },
        ],
    };
    let corners = [(0.0, 0.0), (0.0, 100.0), (200.0, 0.0), (200.0, 100.0)];
    let colors = compute_gradient_corner_colors_extent(&gradient, &corners, &corners);
    assert_eq!(colors[0], Color(255, 0, 0, 255));
    assert_eq!(colors[1], Color(255, 0, 0, 255));
    assert_eq!(colors[2], Color(0, 0, 255, 255));
    assert_eq!(colors[3], Color(0, 0, 255, 255));
}

// ── MeshBuilder end-to-end ────────────────────────────────────────

fn solid_fill(path: Path, color: Color) -> DrawCommand {
    DrawCommand::Fill {
        path,
        paint: Paint {
            brush: Brush::Solid(color),
            opacity: 1.0,
        },
        rule: crate::engine::renderer_model::FillRule::NonZero,
    }
}

fn gradient_fill(path: Path, gradient: Gradient) -> DrawCommand {
    DrawCommand::Fill {
        path,
        paint: Paint {
            brush: Brush::Gradient(gradient),
            opacity: 1.0,
        },
        rule: crate::engine::renderer_model::FillRule::NonZero,
    }
}

#[test]
fn test_image_fill_preserves_uv_when_clipped() {
    let mut builder = MeshBuilder::new(100.0, 100.0, 1.0);
    let mut text: Option<&mut dyn TextLayoutSource> = Some(&mut NoText);
    let image = Image::from_rgba(2, 2, vec![255; 16]).unwrap();
    let commands = [
        DrawCommand::PushClip {
            path: rect_path(25.0, 25.0, 50.0, 50.0),
            rule: crate::engine::renderer_model::FillRule::NonZero,
        },
        DrawCommand::Fill {
            path: rect_path(0.0, 0.0, 100.0, 100.0),
            paint: Paint {
                brush: Brush::Image(image),
                opacity: 0.5,
            },
            rule: crate::engine::renderer_model::FillRule::NonZero,
        },
        DrawCommand::PopClip,
    ];

    let mesh = builder.build(&commands, &mut text);
    assert_eq!(mesh.images.len(), 1);
    let section = &mesh.images[0];
    assert_eq!(section.rect.x, 25.0);
    assert_eq!(section.rect.y, 25.0);
    assert_eq!(section.rect.width, 50.0);
    assert_eq!(section.rect.height, 50.0);
    assert_eq!(section.uv.x, 0.25);
    assert_eq!(section.uv.y, 0.25);
    assert_eq!(section.uv.width, 0.5);
    assert_eq!(section.uv.height, 0.5);
    assert_eq!(section.opacity, 0.5);
}

#[test]
fn test_draw_items_preserve_command_order() {
    // Regression: the GPU used to split geometry into shape/image/text
    // passes, always compositing text on top. `draw_items` must record the
    // command order so a single pass can respect interleaving.
    let mut builder = MeshBuilder::new(100.0, 100.0, 1.0);
    let mut text: Option<&mut dyn TextLayoutSource> = Some(&mut NoText);
    let image = Image::from_rgba(2, 2, vec![255; 16]).unwrap();
    let commands = [
        solid_fill(rect_path(0.0, 0.0, 50.0, 50.0), Color(255, 0, 0, 255)),
        solid_fill(rect_path(0.0, 0.0, 25.0, 25.0), Color(0, 255, 0, 255)),
        DrawCommand::Fill {
            path: rect_path(0.0, 0.0, 100.0, 100.0),
            paint: Paint {
                brush: Brush::Image(image),
                opacity: 1.0,
            },
            rule: crate::engine::renderer_model::FillRule::NonZero,
        },
        DrawCommand::DrawText {
            x: 0.0,
            y: 0.0,
            text: "hello".into(),
            style: TextStyle::default(),
            flow_style: TextFlowStyle {
                font_size: 12.0,
                ..TextFlowStyle::default()
            },
        },
    ];

    let mesh = builder.build(&commands, &mut text);

    // NoText never lays out text, so the DrawText command contributes no
    // section and must not appear in the items.
    assert_eq!(mesh.sections.len(), 0);
    assert_eq!(mesh.images.len(), 1);
    assert_eq!(mesh.draw_items.len(), 3);

    let mut vertices_seen = 0u32;
    match mesh.draw_items[0] {
        DrawItem::Fill {
            vertex_start,
            vertex_count,
        } => {
            assert_eq!(vertex_start, 0);
            vertices_seen += vertex_count;
        }
        ref other => panic!("expected Fill, got {other:?}"),
    }
    match mesh.draw_items[1] {
        DrawItem::Fill {
            vertex_start,
            vertex_count,
        } => {
            assert_eq!(vertex_start, vertices_seen);
            vertices_seen += vertex_count;
        }
        ref other => panic!("expected Fill, got {other:?}"),
    }
    assert_eq!(mesh.draw_items[2], DrawItem::Image(0));
    assert_eq!(vertices_seen as usize, mesh.vertices.len());

    // The same geometry must be covered exactly once: the item vertex
    // ranges partition the vertex buffer.
    let covered: usize = mesh
        .draw_items
        .iter()
        .filter_map(|item| match item {
            DrawItem::Fill { vertex_count, .. } => Some(*vertex_count as usize),
            _ => None,
        })
        .sum();
    assert_eq!(covered, mesh.vertices.len());
}

#[test]
fn test_gradient_fill_respects_circle_shape() {
    // Regression: gradient fills used to rasterize the path's bounding
    // box, turning a circle into a square. No emitted vertex may lie
    // outside the circle.
    let mut builder = MeshBuilder::new(800.0, 600.0, 1.0);
    let mut text: Option<&mut dyn TextLayoutSource> = Some(&mut NoText);
    let gradient = Gradient {
        spread: GradientSpread::default(),
        kind: GradientKind::Radial {
            shape: RadialShape::Circle,
            size: RadialSizeKind::FarthestCorner,
            position: (0.5, 0.5),
        },
        stops: vec![
            ColorStop {
                color: Color(255, 255, 0, 255),
                position: Some(0.0),
            },
            ColorStop {
                color: Color(0, 255, 0, 255),
                position: Some(1.0),
            },
        ],
    };
    builder.build(
        &[gradient_fill(
            ellipse_path(200.0, 200.0, 100.0, 100.0),
            gradient,
        )],
        &mut text,
    );
    assert!(!builder.mesh.vertices.is_empty());
    // The cubic Bézier circle approximation deviates from the ideal circle
    // by a fraction of a pixel, so allow a small margin. The old
    // bounding-box behavior would emit corners at radius ~141px, far
    // beyond this tolerance.
    let max_r = 100.0 + 2.0;
    for v in builder.mesh.vertices {
        let sx = (v.position[0] + 1.0) / 2.0 * 800.0;
        let sy = -(v.position[1] - 1.0) / 2.0 * 600.0;
        let d2 = (sx - 200.0).powi(2) + (sy - 200.0).powi(2);
        assert!(d2 <= max_r * max_r, "vertex ({sx},{sy}) outside circle");
    }
}

#[test]
fn test_gradient_fill_respects_rounded_rect() {
    // Regression: a linear gradient on a rounded square used to render the
    // full bounding box, filling the rounded corner cut-outs.
    let mut builder = MeshBuilder::new(800.0, 600.0, 1.0);
    let mut text: Option<&mut dyn TextLayoutSource> = Some(&mut NoText);
    let gradient = Gradient {
        spread: GradientSpread::default(),
        kind: GradientKind::Linear { angle: 90.0 },
        stops: vec![
            ColorStop {
                color: Color(255, 0, 0, 255),
                position: Some(0.0),
            },
            ColorStop {
                color: Color(0, 0, 255, 255),
                position: Some(1.0),
            },
        ],
    };
    builder.build(
        &[gradient_fill(
            rounded_rect_path(
                100.0,
                100.0,
                200.0,
                200.0,
                (50.0, 50.0),
                (50.0, 50.0),
                (50.0, 50.0),
                (50.0, 50.0),
            ),
            gradient,
        )],
        &mut text,
    );
    assert!(!builder.mesh.vertices.is_empty());
    for v in builder.mesh.vertices {
        let sx = (v.position[0] + 1.0) / 2.0 * 800.0;
        let sy = -(v.position[1] - 1.0) / 2.0 * 600.0;
        assert!(
            (100.0 - 1e-3..=300.0 + 1e-3).contains(&sx)
                && (100.0 - 1e-3..=300.0 + 1e-3).contains(&sy),
            "vertex ({sx},{sy}) outside rounded rect bounds"
        );
        // The four corner cut-outs (quarter arcs of radius 50 around the
        // corner centers) must stay empty.
        let corners = [
            (150.0, 150.0, -1.0, -1.0),
            (250.0, 150.0, 1.0, -1.0),
            (250.0, 250.0, 1.0, 1.0),
            (150.0, 250.0, -1.0, 1.0),
        ];
        for (cx, cy, sxg, syg) in corners {
            let dx = (sx - cx) * sxg;
            let dy = (sy - cy) * syg;
            if dx > 0.0 && dy > 0.0 {
                let d2 = dx * dx + dy * dy;
                let slack = 50.0 + 0.5;
                assert!(
                    d2 <= slack * slack,
                    "vertex ({sx},{sy}) lies in corner cut-out near ({cx},{cy})"
                );
            }
        }
    }
}

#[test]
fn test_gradient_linear_edge_colors() {
    // A 90° linear gradient goes left→right; the rect's left and right
    // edges must carry the first and last stop colors.
    let mut builder = MeshBuilder::new(400.0, 200.0, 1.0);
    let mut text: Option<&mut dyn TextLayoutSource> = Some(&mut NoText);
    let gradient = Gradient {
        spread: GradientSpread::default(),
        kind: GradientKind::Linear { angle: 90.0 },
        stops: vec![
            ColorStop {
                color: Color(255, 0, 0, 255),
                position: Some(0.0),
            },
            ColorStop {
                color: Color(0, 0, 255, 255),
                position: Some(1.0),
            },
        ],
    };
    builder.build(
        &[gradient_fill(rect_path(0.0, 0.0, 200.0, 100.0), gradient)],
        &mut text,
    );
    assert!(!builder.mesh.vertices.is_empty());
    let mut saw_left = false;
    let mut saw_right = false;
    for v in builder.mesh.vertices {
        let sx = (v.position[0] + 1.0) / 2.0 * 400.0;
        if sx < 0.5 {
            saw_left = true;
            assert!(v.color[0] > 0.8, "left edge not red: {:?}", v.color);
            assert!(v.color[2] < 0.2, "left edge has blue: {:?}", v.color);
        }
        if sx > 199.5 {
            saw_right = true;
            assert!(v.color[0] < 0.2, "right edge has red: {:?}", v.color);
            assert!(v.color[2] > 0.8, "right edge not blue: {:?}", v.color);
        }
    }
    assert!(saw_left && saw_right, "expected vertices at both edges");
}

#[test]
fn test_spread_t_pad_repeat_reflect() {
    assert_eq!(spread_t(GradientSpread::Pad, -1.0), 0.0);
    assert_eq!(spread_t(GradientSpread::Pad, 0.5), 0.5);
    assert_eq!(spread_t(GradientSpread::Pad, 1.5), 1.0);
    assert!((spread_t(GradientSpread::Repeat, 1.75) - 0.75).abs() < 1e-6);
    assert!((spread_t(GradientSpread::Repeat, -0.25) - 0.75).abs() < 1e-6);
    assert!((spread_t(GradientSpread::Reflect, 1.25) - 0.75).abs() < 1e-6);
    assert!((spread_t(GradientSpread::Reflect, 1.75) - 0.25).abs() < 1e-6);
    assert!((spread_t(GradientSpread::Reflect, 2.25) - 0.25).abs() < 1e-6);
}

#[test]
fn test_svg_linear_object_bounding_box_edge_colors() {
    // An SVG linear gradient in objectBoundingBox units: x2=1 spans the
    // full shape, so the rect's left edge is the first stop (red) and the
    // right edge is the last stop (blue).
    let mut builder = MeshBuilder::new(400.0, 200.0, 1.0);
    let mut text: Option<&mut dyn TextLayoutSource> = Some(&mut NoText);
    let gradient = Gradient {
        spread: GradientSpread::default(),
        kind: GradientKind::SvgLinear {
            x1: 0.0,
            y1: 0.5,
            x2: 1.0,
            y2: 0.5,
            user_space: false,
        },
        stops: vec![
            ColorStop {
                color: Color(255, 0, 0, 255),
                position: Some(0.0),
            },
            ColorStop {
                color: Color(0, 0, 255, 255),
                position: Some(1.0),
            },
        ],
    };
    builder.build(
        &[gradient_fill(rect_path(0.0, 0.0, 200.0, 100.0), gradient)],
        &mut text,
    );
    assert!(!builder.mesh.vertices.is_empty());
    let mut saw_left = false;
    let mut saw_right = false;
    for v in builder.mesh.vertices {
        let sx = (v.position[0] + 1.0) / 2.0 * 400.0;
        if sx < 0.5 {
            saw_left = true;
            assert!(v.color[0] > 0.8, "left edge not red: {:?}", v.color);
            assert!(v.color[2] < 0.2, "left edge has blue: {:?}", v.color);
        }
        if sx > 199.5 {
            saw_right = true;
            assert!(v.color[0] < 0.2, "right edge has red: {:?}", v.color);
            assert!(v.color[2] > 0.8, "right edge not blue: {:?}", v.color);
        }
    }
    assert!(saw_left && saw_right, "expected vertices at both edges");
}

#[test]
fn test_svg_linear_spread_repeat_cycles_through_stops() {
    // x2 = 0.5 makes the gradient line span only the left half of an
    // objectBoundingBox; spread Repeat then replays the same ramp across
    // the right half, so x=100 and x=200 both land on the first stop.
    let mut builder = MeshBuilder::new(400.0, 200.0, 1.0);
    let mut text: Option<&mut dyn TextLayoutSource> = Some(&mut NoText);
    let gradient = Gradient {
        spread: GradientSpread::Repeat,
        kind: GradientKind::SvgLinear {
            x1: 0.0,
            y1: 0.5,
            x2: 0.5,
            y2: 0.5,
            user_space: false,
        },
        stops: vec![
            ColorStop {
                color: Color(255, 0, 0, 255),
                position: Some(0.0),
            },
            ColorStop {
                color: Color(0, 0, 255, 255),
                position: Some(1.0),
            },
        ],
    };
    builder.build(
        &[gradient_fill(rect_path(0.0, 0.0, 200.0, 100.0), gradient)],
        &mut text,
    );
    assert!(!builder.mesh.vertices.is_empty());
    let mut saw_left = false;
    let mut saw_right = false;
    for v in builder.mesh.vertices {
        let sx = (v.position[0] + 1.0) / 2.0 * 400.0;
        if sx < 0.5 {
            saw_left = true;
            assert!(v.color[0] > 0.8, "x=0 not red: {:?}", v.color);
        }
        if sx > 199.5 {
            saw_right = true;
            assert!(v.color[0] > 0.8, "x=200 not cycled to red: {:?}", v.color);
            assert!(v.color[2] < 0.2, "x=200 leaked blue: {:?}", v.color);
        }
    }
    assert!(saw_left && saw_right, "expected vertices at both edges");
}

#[test]
fn test_svg_radial_object_bounding_box_center_and_edge() {
    // A full-radius concentric SvgRadial in objectBoundingBox units: the
    // center carries the first stop (red) and the corners the last (blue).
    let mut builder = MeshBuilder::new(400.0, 200.0, 1.0);
    let mut text: Option<&mut dyn TextLayoutSource> = Some(&mut NoText);
    let gradient = Gradient {
        spread: GradientSpread::default(),
        kind: GradientKind::SvgRadial {
            cx: 0.5,
            cy: 0.5,
            r: 0.5,
            fx: 0.5,
            fy: 0.5,
            fr: 0.0,
            user_space: false,
        },
        stops: vec![
            ColorStop {
                color: Color(255, 0, 0, 255),
                position: Some(0.0),
            },
            ColorStop {
                color: Color(0, 0, 255, 255),
                position: Some(1.0),
            },
        ],
    };
    builder.build(
        &[gradient_fill(rect_path(0.0, 0.0, 200.0, 100.0), gradient)],
        &mut text,
    );
    assert!(!builder.mesh.vertices.is_empty());
    let mut saw_center = false;
    for v in builder.mesh.vertices {
        let sx = (v.position[0] + 1.0) / 2.0 * 400.0;
        let sy = -(v.position[1] - 1.0) / 2.0 * 200.0;
        let dx = sx - 100.0;
        let dy = sy - 50.0;
        // Grid-cell vertices nearest the center (the 8×4px cell grid does
        // not land exactly on it) still stay close to the first stop.
        if dx * dx + dy * dy < 25.0 {
            saw_center = true;
            assert!(v.color[0] > 0.5, "near center not red-ish: {:?}", v.color);
        }
    }
    assert!(saw_center, "expected a center vertex");
}

#[test]
fn test_builder_fills_rect() {
    let mut builder = MeshBuilder::new(800.0, 600.0, 1.0);
    let mut text: Option<&mut dyn TextLayoutSource> = Some(&mut NoText);
    builder.build(
        &[solid_fill(
            rect_path(0.0, 0.0, 100.0, 100.0),
            Color(255, 0, 0, 255),
        )],
        &mut text,
    );
    assert_eq!(builder.mesh.vertices.len(), 6);
    // All vertices within the rect bounds in screen space.
    for v in builder.mesh.vertices {
        let sx = (v.position[0] + 1.0) / 2.0 * 800.0;
        let sy = -(v.position[1] - 1.0) / 2.0 * 600.0;
        assert!((0.0 - 1e-3..=100.0 + 1e-3).contains(&sx), "sx={sx}");
        assert!((0.0 - 1e-3..=100.0 + 1e-3).contains(&sy), "sy={sy}");
    }
}

#[test]
fn test_builder_transform_translates_geometry() {
    let mut builder = MeshBuilder::new(800.0, 600.0, 1.0);
    let mut text: Option<&mut dyn TextLayoutSource> = Some(&mut NoText);
    builder.build(
        &[
            DrawCommand::PushTransform {
                transform: AffineTransform::translate(50.0, 30.0),
            },
            solid_fill(rect_path(0.0, 0.0, 10.0, 10.0), Color(255, 0, 0, 255)),
            DrawCommand::PopTransform,
        ],
        &mut text,
    );
    assert_eq!(builder.mesh.vertices.len(), 6);
    for v in builder.mesh.vertices {
        let sx = (v.position[0] + 1.0) / 2.0 * 800.0;
        let sy = -(v.position[1] - 1.0) / 2.0 * 600.0;
        assert!((50.0..=60.0).contains(&sx), "sx={sx}");
        assert!((30.0..=40.0).contains(&sy), "sy={sy}");
    }
}

#[test]
fn test_builder_clip_intersects_geometry() {
    let mut builder = MeshBuilder::new(800.0, 600.0, 1.0);
    let mut text: Option<&mut dyn TextLayoutSource> = Some(&mut NoText);
    builder.build(
        &[
            DrawCommand::PushClip {
                path: rect_path(10.0, 10.0, 40.0, 40.0),
                rule: crate::engine::renderer_model::FillRule::NonZero,
            },
            solid_fill(rect_path(0.0, 0.0, 100.0, 100.0), Color(255, 0, 0, 255)),
            DrawCommand::PopClip,
        ],
        &mut text,
    );
    assert!(!builder.mesh.vertices.is_empty());
    for v in builder.mesh.vertices {
        let sx = (v.position[0] + 1.0) / 2.0 * 800.0;
        let sy = -(v.position[1] - 1.0) / 2.0 * 600.0;
        assert!((10.0 - 1e-3..=50.0 + 1e-3).contains(&sx), "sx={sx}");
        assert!((10.0 - 1e-3..=50.0 + 1e-3).contains(&sy), "sy={sy}");
    }
}

#[test]
fn test_builder_culls_offscreen_fill() {
    let mut builder = MeshBuilder::new(800.0, 600.0, 1.0);
    let mut text: Option<&mut dyn TextLayoutSource> = Some(&mut NoText);
    builder.build(
        &[solid_fill(
            rect_path(1000.0, 1000.0, 100.0, 100.0),
            Color(255, 0, 0, 255),
        )],
        &mut text,
    );
    assert!(builder.mesh.vertices.is_empty());
}

#[test]
fn test_builder_concave_path_area() {
    // Concave path: total emitted area must match the path's area.
    let mut builder = MeshBuilder::new(800.0, 600.0, 1.0);
    let mut text: Option<&mut dyn TextLayoutSource> = Some(&mut NoText);
    let mut path = Path::new();
    path.move_to(100.0, 100.0);
    path.line_to(200.0, 100.0);
    path.line_to(200.0, 200.0);
    path.line_to(150.0, 150.0);
    path.line_to(100.0, 200.0);
    path.close();
    builder.build(&[solid_fill(path, Color(255, 0, 0, 255))], &mut text);
    assert!(!builder.mesh.vertices.is_empty());
    assert_eq!(builder.mesh.vertices.len() % 3, 0);
    // Concave "arrowhead": area = 100*100 - 2*(50*50/2) = 7500 physical px,
    // but `area_sum` works in normalized NDC space, so compare against
    // 7500 / (800 * 600).
    let covered = area_sum(&builder.mesh.vertices) * (800.0 * 600.0);
    assert!(
        (covered - 7500.0).abs() < 1.0,
        "covered={covered} expected=7500"
    );
}

#[test]
fn test_builder_scale_factor() {
    let mut builder = MeshBuilder::new(1600.0, 1200.0, 2.0);
    let mut text: Option<&mut dyn TextLayoutSource> = Some(&mut NoText);
    builder.build(
        &[solid_fill(
            rect_path(0.0, 0.0, 50.0, 50.0),
            Color(255, 0, 0, 255),
        )],
        &mut text,
    );
    assert_eq!(builder.mesh.vertices.len(), 6);
    for v in builder.mesh.vertices {
        let sx = (v.position[0] + 1.0) / 2.0 * 1600.0;
        let sy = -(v.position[1] - 1.0) / 2.0 * 1200.0;
        assert!((0.0 - 1e-3..=100.0 + 1e-3).contains(&sx), "sx={sx}");
        assert!((0.0 - 1e-3..=100.0 + 1e-3).contains(&sy), "sy={sy}");
    }
}
