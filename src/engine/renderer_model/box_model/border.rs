//! Border, box-shadow, and outline painting.

use super::*;

/// Resolve the four outer corner radii to pixels against the border box.
///
/// Horizontal components resolve against the box width, vertical components
/// against the box height (so `%` works per-axis per CSS).
pub(super) fn resolve_outer_radii(
    radius: &BorderRadius,
    box_w: f32,
    box_h: f32,
) -> [(f32, f32); 4] {
    let resolve = |c: &CornerRadius| -> (f32, f32) {
        (
            c.x.resolve_with(Some(box_w), 0.0, 0.0)
                .unwrap_or(0.0)
                .max(0.0),
            c.y.resolve_with(Some(box_h), 0.0, 0.0)
                .unwrap_or(0.0)
                .max(0.0),
        )
    };
    [
        resolve(&radius.top_left),
        resolve(&radius.top_right),
        resolve(&radius.bottom_right),
        resolve(&radius.bottom_left),
    ]
}

/// Compute the inner (padding-box) corner radii: the outer radii reduced by
/// the two adjacent border widths, per CSS.
pub(super) fn inner_radii(
    outer: [(f32, f32); 4],
    bl: f32,
    bt: f32,
    br: f32,
    bb: f32,
) -> [(f32, f32); 4] {
    [
        (outer[0].0 - bl, outer[0].1 - bt),
        (outer[1].0 - br, outer[1].1 - bt),
        (outer[2].0 - br, outer[2].1 - bb),
        (outer[3].0 - bl, outer[3].1 - bb),
    ]
    .map(|(x, y)| (x.max(0.0), y.max(0.0)))
}

/// Build the closed path of the top border edge, including the top-left and
/// top-right corner caps. Coordinates are relative to the border-box origin.
///
/// `outer`/`inner` are the four corner radii in CSS order; the inner arcs are
/// concentric with the outer arcs.
pub(super) fn top_border_strip(
    w: f32,
    bl: f32,
    bt: f32,
    br: f32,
    outer: [(f32, f32); 4],
    inner: [(f32, f32); 4],
) -> Path {
    let (rtl_x, rtl_y) = outer[0];
    let (rtr_x, rtr_y) = outer[1];
    let (itl_x, itl_y) = inner[0];
    let (itr_x, itr_y) = inner[1];
    let mut path = Path::new();
    path.move_to(0.0, rtl_y);
    append_quarter_ellipse(
        &mut path,
        rtl_x,
        rtl_y,
        rtl_x,
        rtl_y,
        (0.0, rtl_y),
        (rtl_x, 0.0),
    );
    path.line_to(w - rtr_x, 0.0);
    append_quarter_ellipse(
        &mut path,
        w - rtr_x,
        rtr_y,
        rtr_x,
        rtr_y,
        (w - rtr_x, 0.0),
        (w, rtr_y),
    );
    // Draw the top edge line to the start of the inner top‑right corner.
    // Use the right border width (`br`) for the outer edge, then transition to the inner radius.
    path.line_to(w - br, rtr_y);
    // Inner top‑right corner: connect outer edge to inner edge.
    // The start point is at the outer edge (`w - br`, `rtr_y`),
    // and the end point aligns with the inner radius.
    append_quarter_ellipse(
        &mut path,
        w - rtr_x - br,
        rtr_y - bt,
        itr_x,
        itr_y,
        (w - br, rtr_y),
        (w - rtr_x - br, bt),
    );
    path.line_to(itl_x, bt);
    append_quarter_ellipse(
        &mut path,
        rtl_x - bl,
        rtl_y - bt,
        itl_x,
        itl_y,
        (itl_x, bt),
        (bl, rtl_y),
    );
    path.close();
    path
}

/// Build the closed path of the bottom border edge, including the bottom-left
/// and bottom-right corner caps.
pub(super) fn bottom_border_strip(
    w: f32,
    h: f32,
    bl: f32,
    bb: f32,
    br: f32,
    outer: [(f32, f32); 4],
    inner: [(f32, f32); 4],
) -> Path {
    let (rbl_x, rbl_y) = outer[3];
    let (rbr_x, rbr_y) = outer[2];
    let (ibl_x, ibl_y) = inner[3];
    let (ibr_x, ibr_y) = inner[2];
    let mut path = Path::new();
    path.move_to(w, h - rbr_y);
    append_quarter_ellipse(
        &mut path,
        w - rbr_x,
        h - rbr_y,
        rbr_x,
        rbr_y,
        (w, h - rbr_y),
        (w - rbr_x, h),
    );
    path.line_to(rbl_x, h);
    append_quarter_ellipse(
        &mut path,
        rbl_x,
        h - rbl_y,
        rbl_x,
        rbl_y,
        (rbl_x, h),
        (0.0, h - rbl_y),
    );
    path.line_to(bl, h - rbl_y);
    append_quarter_ellipse(
        &mut path,
        rbl_x,
        h - rbl_y,
        ibl_x,
        ibl_y,
        (bl, h - rbl_y),
        (rbl_x, h - bb),
    );
    path.line_to(w - rbr_x, h - bb);
    append_quarter_ellipse(
        &mut path,
        w - rbr_x,
        h - rbr_y,
        ibr_x,
        ibr_y,
        (w - rbr_x, h - bb),
        (w - br, h - rbr_y),
    );
    path.close();
    path
}

/// Draw the four border edges inside the current coordinate system.
/// Coordinates are relative to the border-box origin when `ox`/`oy` are zero
/// (the transform case); otherwise they are added to place the border in
/// absolute space (the inline case, where no transform is pushed).
pub(super) fn draw_border(
    cmd_buf: &mut Vec<DrawCommand>,
    border_box: &ui_layout::Rect,
    padding_box: &ui_layout::Rect,
    style: &ContainerStyle,
    ox: f32,
    oy: f32,
    opacity: f32,
) {
    let bw_top = (padding_box.y - border_box.y).max(0.0);
    let bw_bottom =
        (border_box.y + border_box.height - (padding_box.y + padding_box.height)).max(0.0);
    let bw_left = (padding_box.x - border_box.x).max(0.0);
    let bw_right = (border_box.x + border_box.width - (padding_box.x + padding_box.width)).max(0.0);

    let w = border_box.width;
    let h = border_box.height;
    let mut outer = resolve_outer_radii(&style.border_radius, w, h);
    outer = clamp_radii(outer, w, h);
    let mut inner = inner_radii(outer, bw_left, bw_top, bw_right, bw_bottom);
    inner = clamp_radii(
        inner,
        padding_box.width.max(0.0),
        padding_box.height.max(0.0),
    );

    let bc = &style.border_color;
    let bs = &style.border_style;
    let push_fill = |cmd_buf: &mut Vec<DrawCommand>, path: Path, color: Color| {
        cmd_buf.push(DrawCommand::Fill {
            path,
            rule: FillRule::NonZero,
            paint: Paint {
                brush: Brush::Solid(color),
                opacity,
            },
        });
    };

    let has_radius = outer.iter().any(|(rx, ry)| *rx > 0.0 || *ry > 0.0);
    if !has_radius {
        if bw_top > 0.0 && bs.top != crate::engine::layouter::types::BorderStyle::None {
            push_fill(cmd_buf, rect_path(ox, oy, w, bw_top), bc.top);
        }
        if bw_bottom > 0.0 && bs.bottom != crate::engine::layouter::types::BorderStyle::None {
            push_fill(
                cmd_buf,
                rect_path(ox, oy + h - bw_bottom, w, bw_bottom),
                bc.bottom,
            );
        }
        if bw_left > 0.0 && bs.left != crate::engine::layouter::types::BorderStyle::None {
            push_fill(
                cmd_buf,
                rect_path(ox, oy + bw_top, bw_left, h - bw_top - bw_bottom),
                bc.left,
            );
        }
        if bw_right > 0.0 && bs.right != crate::engine::layouter::types::BorderStyle::None {
            push_fill(
                cmd_buf,
                rect_path(
                    ox + w - bw_right,
                    oy + bw_top,
                    bw_right,
                    h - bw_top - bw_bottom,
                ),
                bc.right,
            );
        }
        return;
    }

    if bw_top > 0.0 && bs.top != crate::engine::layouter::types::BorderStyle::None {
        push_fill(
            cmd_buf,
            offset_path(
                &top_border_strip(w, bw_left, bw_top, bw_right, outer, inner),
                ox,
                oy,
            ),
            bc.top,
        );
    }
    if bw_bottom > 0.0 && bs.bottom != crate::engine::layouter::types::BorderStyle::None {
        push_fill(
            cmd_buf,
            offset_path(
                &bottom_border_strip(w, h, bw_left, bw_bottom, bw_right, outer, inner),
                ox,
                oy,
            ),
            bc.bottom,
        );
    }
    if bw_left > 0.0 && bs.left != crate::engine::layouter::types::BorderStyle::None {
        push_fill(
            cmd_buf,
            rect_path(ox, oy + outer[0].1, bw_left, h - outer[0].1 - outer[3].1),
            bc.left,
        );
    }
    if bw_right > 0.0 && bs.right != crate::engine::layouter::types::BorderStyle::None {
        push_fill(
            cmd_buf,
            rect_path(
                ox + w - bw_right,
                oy + outer[1].1,
                bw_right,
                h - outer[1].1 - outer[2].1,
            ),
            bc.right,
        );
    }
}

pub(super) fn resolve_box_length(len: &ui_layout::Length, base: f32) -> f32 {
    len.resolve_with(Some(base), 0.0, 0.0).unwrap_or(0.0)
}

/// Draw `box-shadow` layers behind the border box. Blur is approximated by
/// stacking concentric rounded rectangles with fractional alpha.
pub(super) fn draw_box_shadows(
    cmd_buf: &mut Vec<DrawCommand>,
    border_box: &ui_layout::Rect,
    style: &ContainerStyle,
    ox: f32,
    oy: f32,
    opacity: f32,
) {
    if style.box_shadows.is_empty() {
        return;
    }
    let w = border_box.width;
    let h = border_box.height;
    if w <= 0.0 && h <= 0.0 {
        return;
    }
    let outer = resolve_outer_radii(&style.border_radius, w, h);
    for shadow in style.box_shadows.iter().rev() {
        if shadow.color.3 == 0 {
            continue;
        }
        let dx = resolve_box_length(&shadow.offset_x, w);
        let dy = resolve_box_length(&shadow.offset_y, h);
        let blur = resolve_box_length(&shadow.blur, w).max(0.0);
        let spread = resolve_box_length(&shadow.spread, w);
        if shadow.inset {
            draw_inset_shadow(
                cmd_buf, border_box, &outer, shadow, dx, dy, blur, spread, ox, oy, opacity,
            );
            continue;
        }
        let layers: usize = if blur > 0.0 { 6 } else { 1 };
        for i in 0..layers {
            // Paint the largest/faintest layer first, the spread core last.
            let t = if layers == 1 {
                0.0
            } else {
                (layers - 1 - i) as f32 / (layers - 1) as f32
            };
            let expand = spread + blur * t;
            let sw = w + 2.0 * expand;
            let sh = h + 2.0 * expand;
            if sw <= 0.0 || sh <= 0.0 {
                continue;
            }
            let radii = outer.map(|(rx, ry)| ((rx + expand).max(0.0), (ry + expand).max(0.0)));
            let path = rounded_rect_path(
                ox + dx - expand,
                oy + dy - expand,
                sw,
                sh,
                radii[0],
                radii[1],
                radii[2],
                radii[3],
            );
            let alpha = (shadow.color.3 as f32 / layers as f32).round() as u8;
            if alpha == 0 {
                continue;
            }
            let color = Color(shadow.color.0, shadow.color.1, shadow.color.2, alpha);
            cmd_buf.push(DrawCommand::Fill {
                path,
                rule: FillRule::NonZero,
                paint: Paint {
                    brush: Brush::Solid(color),
                    opacity,
                },
            });
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw_inset_shadow(
    cmd_buf: &mut Vec<DrawCommand>,
    border_box: &ui_layout::Rect,
    outer: &[(f32, f32); 4],
    shadow: &crate::engine::layouter::types::BoxShadow,
    dx: f32,
    dy: f32,
    blur: f32,
    spread: f32,
    ox: f32,
    oy: f32,
    opacity: f32,
) {
    let w = border_box.width;
    let h = border_box.height;
    let ring = spread.max(0.0) + blur;
    if ring <= 0.0 {
        return;
    }
    let inset = ring * 0.5;
    let sw = w - ring;
    let sh = h - ring;
    if sw <= 0.0 || sh <= 0.0 {
        return;
    }
    let clip = rounded_rect_path(ox, oy, w, h, outer[0], outer[1], outer[2], outer[3]);
    let radii = outer.map(|(rx, ry)| ((rx - inset).max(0.0), (ry - inset).max(0.0)));
    let rect = rounded_rect_path(
        ox + dx + inset,
        oy + dy + inset,
        sw,
        sh,
        radii[0],
        radii[1],
        radii[2],
        radii[3],
    );
    let path = stroke_path(&rect, &Stroke::new(ring));
    cmd_buf.push(DrawCommand::PushClip {
        path: clip,
        rule: FillRule::NonZero,
    });
    cmd_buf.push(DrawCommand::Fill {
        path,
        rule: FillRule::NonZero,
        paint: Paint {
            brush: Brush::Solid(shadow.color),
            opacity,
        },
    });
    cmd_buf.push(DrawCommand::PopClip);
}

/// Draw the element's CSS `outline` around the border box, offset outward by
/// `outline-offset` and following the border radius.
pub(super) fn draw_outline(
    cmd_buf: &mut Vec<DrawCommand>,
    border_box: &ui_layout::Rect,
    style: &ContainerStyle,
    ox: f32,
    oy: f32,
    opacity: f32,
) {
    if style.outline_style == BorderStyle::None {
        return;
    }
    let width = resolve_box_length(&style.outline_width, border_box.width);
    if width <= 0.0 || style.outline_color.3 == 0 {
        return;
    }
    let offset = resolve_box_length(&style.outline_offset, border_box.width);
    let w = border_box.width;
    let h = border_box.height;
    let outer = resolve_outer_radii(&style.border_radius, w, h);
    let grow = offset + width * 0.5;
    let pw = w + 2.0 * grow;
    let ph = h + 2.0 * grow;
    if pw <= 0.0 || ph <= 0.0 {
        return;
    }
    let radii = outer.map(|(rx, ry)| ((rx + grow).max(0.0), (ry + grow).max(0.0)));
    let rect = rounded_rect_path(
        ox - grow,
        oy - grow,
        pw,
        ph,
        radii[0],
        radii[1],
        radii[2],
        radii[3],
    );
    let mut stroke = Stroke::new(width);
    stroke.join = StrokeJoin::Round;
    match style.outline_style {
        BorderStyle::Dashed => stroke.dash = Some(vec![width * 3.0, width]),
        BorderStyle::Dotted => {
            stroke.dash = Some(vec![width, width]);
            stroke.cap = StrokeCap::Round;
        }
        _ => {}
    }
    let path = stroke_path(&rect, &stroke);
    cmd_buf.push(DrawCommand::Fill {
        path,
        rule: FillRule::NonZero,
        paint: Paint {
            brush: Brush::Solid(style.outline_color),
            opacity,
        },
    });
}
