//! Linear and radial gradient evaluation.

use super::*;

/// Affine sampling basis for a linear gradient: given a vertex `(sx, sy)`, the
/// gradient parameter is `t = ((sx - ax) * bx + (sy - ay) * by) / denom`.
///
/// For CSS gradients this reproduces the extent-normalized projection; for SVG
/// gradients the basis is the explicit `(x1, y1) -> (x2, y2)` line, with
/// `objectBoundingBox` fractions resolved against the painted shape's bbox.
///
/// Returns `denom = 0` for degenerate gradients (zero length or zero extent).
pub(super) fn linear_gradient_basis(
    gradient: &Gradient,
    corners: &[(f32, f32); 4],
) -> (f32, f32, f32, f32, f32) {
    let (min_x, min_y) = (corners[0].0, corners[0].1);
    let w = corners[2].0 - corners[0].0;
    let h = corners[1].1 - corners[0].1;
    match &gradient.kind {
        GradientKind::Linear { angle } => {
            let rad = angle.to_radians();
            let (dir_x, dir_y) = (rad.sin(), -rad.cos());
            let mut min_p = f32::INFINITY;
            let mut max_p = f32::NEG_INFINITY;
            for (cx, cy) in corners {
                let p = cx * dir_x + cy * dir_y;
                min_p = min_p.min(p);
                max_p = max_p.max(p);
            }
            let range = max_p - min_p;
            if range > 0.0 {
                // `a` lies on the projection axis so that dot(p - a, dir) is the
                // signed projection; dividing by `range` normalizes to [0, 1].
                (
                    dir_x * min_p,
                    dir_y * min_p,
                    dir_x / range,
                    dir_y / range,
                    1.0,
                )
            } else {
                (0.0, 0.0, 0.0, 0.0, 0.0)
            }
        }
        GradientKind::SvgLinear {
            x1,
            y1,
            x2,
            y2,
            user_space,
        } => {
            let (ax, ay) = if *user_space {
                (*x1, *y1)
            } else {
                (min_x + x1 * w, min_y + y1 * h)
            };
            let (bx, by) = if *user_space {
                (x2 - x1, y2 - y1)
            } else {
                ((x2 - x1) * w, (y2 - y1) * h)
            };
            let denom = bx * bx + by * by;
            (ax, ay, bx, by, denom)
        }
        _ => (0.0, 0.0, 0.0, 0.0, 0.0),
    }
}

/// Apply a gradient's spread method to a raw parameter, producing a value in
/// `[0, 1)` (or exactly `1.0` for the upper Pad edge).
pub(super) fn spread_t(spread: GradientSpread, t: f32) -> f32 {
    match spread {
        GradientSpread::Pad => t.clamp(0.0, 1.0),
        GradientSpread::Repeat => t - t.floor(),
        GradientSpread::Reflect => {
            let n = t.floor();
            let frac = t - n;
            if (n as i64).rem_euclid(2) == 0 {
                frac
            } else {
                1.0 - frac
            }
        }
    }
}

/// Resolve an SVG radial gradient's geometry against the painted shape's bbox.
/// Returns `(cx, cy, rx, ry, fx, fy, fr)` in the mesh's canvas coordinates.
pub(super) fn svg_radial_params(
    kind: &GradientKind,
    corners: &[(f32, f32); 4],
) -> (f32, f32, f32, f32, f32, f32, f32) {
    let GradientKind::SvgRadial {
        cx,
        cy,
        r,
        fx,
        fy,
        fr,
        user_space,
    } = kind
    else {
        return (0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
    };
    if *user_space {
        (*cx, *cy, *r, *r, *fx, *fy, *fr)
    } else {
        let (min_x, min_y) = (corners[0].0, corners[0].1);
        let w = corners[2].0 - corners[0].0;
        let h = corners[1].1 - corners[0].1;
        let scale = w.max(h);
        (
            min_x + cx * w,
            min_y + cy * h,
            r * w,
            r * h,
            min_x + fx * w,
            min_y + fy * h,
            fr * scale,
        )
    }
}

/// Gradient parameter `t` for an SVG radial gradient at a mesh point.
///
/// Concentric gradients use the exact ellipse-normalized distance. Focal
/// offsets are approximated over a circle: `t` interpolates the ray from the
/// focal point between the focal circle (radius `fr`) and the outer ring.
#[allow(clippy::too_many_arguments)]
pub(super) fn svg_radial_t(
    cx: f32,
    cy: f32,
    rx: f32,
    ry: f32,
    fx: f32,
    fy: f32,
    fr: f32,
    sx: f32,
    sy: f32,
) -> f32 {
    if rx <= 0.0 || ry <= 0.0 {
        return 0.0;
    }
    if (fx - cx).abs() <= f32::EPSILON && (fy - cy).abs() <= f32::EPSILON {
        let t = ((sx - cx) / rx).powi(2) + ((sy - cy) / ry).powi(2);
        return t.max(0.0).sqrt();
    }
    let dx = sx - fx;
    let dy = sy - fy;
    let d = (dx * dx + dy * dy).sqrt();
    if d <= f32::EPSILON {
        return 0.0;
    }
    let ux = dx / d;
    let uy = dy / d;
    let fdx = cx - fx;
    let fdy = cy - fy;
    let b = ux * fdx + uy * fdy;
    let disc = b * b + rx * rx - (fdx * fdx + fdy * fdy);
    if disc < 0.0 {
        return 0.0;
    }
    let l = b + disc.sqrt();
    if l <= fr {
        return 0.0;
    }
    ((d - fr) / (l - fr)).max(0.0)
}

/// Compute the 4 corner colors for a linear gradient rectangle.
///
/// `extent_corners` define the full gradient extent (min/max projection).
/// `sample_corners` are the actual corners to compute colors for (usually the clipped rect).
/// corners layout: [TL, BL, TR, BR] in physical (pre-NDC) screen coordinates.
#[cfg(test)]
pub(super) fn compute_gradient_corner_colors_extent(
    gradient: &Gradient,
    extent_corners: &[(f32, f32); 4],
    sample_corners: &[(f32, f32); 4],
) -> [Color; 4] {
    let GradientKind::Linear { angle } = &gradient.kind else {
        return [Color(0, 0, 0, 0); 4];
    };
    let rad = angle.to_radians();
    let dir_x = rad.sin();
    let dir_y = -rad.cos();

    // Compute gradient extent from the full (unclipped) rectangle
    let extent_projs: Vec<f32> = extent_corners
        .iter()
        .map(|(cx, cy)| cx * dir_x + cy * dir_y)
        .collect();
    let min_p = extent_projs.iter().cloned().fold(f32::INFINITY, f32::min);
    let max_p = extent_projs
        .iter()
        .cloned()
        .fold(f32::NEG_INFINITY, f32::max);
    let range = max_p - min_p;

    // Sample the gradient at each of the visible (clipped) corners
    let mut colors = [Color(0, 0, 0, 0); 4];
    for (i, (cx, cy)) in sample_corners.iter().enumerate() {
        let p = cx * dir_x + cy * dir_y;
        let t = if range > 0.0 {
            (p - min_p) / range
        } else {
            0.0
        };
        colors[i] = sample_gradient_stops(&gradient.stops, t);
    }
    colors
}

/// Returns the required ellipse radius `rx` (in the x direction) such that
/// an ellipse centered with aspect ratio `w/h` passes through a point at
/// offset `(dx, dy)` from its center.
///
/// The derivation:
///   (dx/rx)² + (dy/ry)² = 1   and   ry = rx * h/w
///   ⇒  rx² = dx² + dy² * w²/h²
pub(super) fn ellipse_rx_for_corner(dx: f32, dy: f32, w: f32, h: f32) -> f32 {
    if h <= 0.0 || w <= 0.0 {
        return dx;
    }
    (dx * dx + dy * dy * (w / h) * (w / h)).sqrt()
}

pub(super) fn compute_radial_params(
    kind: &GradientKind,
    corners: &[(f32, f32); 4],
) -> (f32, f32, f32, f32) {
    let GradientKind::Radial {
        shape,
        size,
        position,
    } = kind
    else {
        return (0.0, 0.0, 1.0, 1.0);
    };

    let min_x = corners.iter().map(|c| c.0).fold(f32::INFINITY, f32::min);
    let max_x = corners
        .iter()
        .map(|c| c.0)
        .fold(f32::NEG_INFINITY, f32::max);
    let min_y = corners.iter().map(|c| c.1).fold(f32::INFINITY, f32::min);
    let max_y = corners
        .iter()
        .map(|c| c.1)
        .fold(f32::NEG_INFINITY, f32::max);
    let w = max_x - min_x;
    let h = max_y - min_y;
    let cx = min_x + w * position.0;
    let cy = min_y + h * position.1;

    log::trace!(
        "compute_radial_params: corners=[({:.1},{:.1}),({:.1},{:.1}),({:.1},{:.1}),({:.1},{:.1})] \
         box=({:.1},{:.1}) center=({:.1},{:.1}) shape={:?} size={:?}",
        corners[0].0,
        corners[0].1,
        corners[1].0,
        corners[1].1,
        corners[2].0,
        corners[2].1,
        corners[3].0,
        corners[3].1,
        w,
        h,
        cx,
        cy,
        shape,
        size,
    );

    let (rx, ry) = match (shape, size) {
        (RadialShape::Circle, RadialSizeKind::ClosestSide) => {
            let d = (cx - min_x)
                .min(max_x - cx)
                .min((cy - min_y).min(max_y - cy));
            (d, d)
        }
        (RadialShape::Circle, RadialSizeKind::FarthestSide) => {
            let d = (cx - min_x)
                .max(max_x - cx)
                .max((cy - min_y).max(max_y - cy));
            (d, d)
        }
        (RadialShape::Circle, RadialSizeKind::ClosestCorner) => {
            let d = corners
                .iter()
                .map(|(px, py)| ((px - cx).powi(2) + (py - cy).powi(2)).sqrt())
                .fold(f32::INFINITY, f32::min);
            (d, d)
        }
        (RadialShape::Circle, RadialSizeKind::FarthestCorner) => {
            let d = corners
                .iter()
                .map(|(px, py)| ((px - cx).powi(2) + (py - cy).powi(2)).sqrt())
                .fold(0.0f32, f32::max);
            (d, d)
        }
        (RadialShape::Ellipse, RadialSizeKind::ClosestSide) => {
            let rx = (cx - min_x).min(max_x - cx);
            let ry = (cy - min_y).min(max_y - cy);
            (rx, ry)
        }
        (RadialShape::Ellipse, RadialSizeKind::FarthestSide) => {
            let rx = (cx - min_x).max(max_x - cx);
            let ry = (cy - min_y).max(max_y - cy);
            (rx, ry)
        }
        (RadialShape::Ellipse, RadialSizeKind::ClosestCorner) => {
            let mut best_rx = f32::INFINITY;
            let mut best_ry = f32::INFINITY;
            for (px, py) in corners.iter() {
                let dx = (px - cx).abs();
                let dy = (py - cy).abs();
                let rx = ellipse_rx_for_corner(dx, dy, w, h);
                let ry = rx * h / w;
                if rx < best_rx {
                    best_rx = rx;
                    best_ry = ry;
                }
            }
            (best_rx, best_ry)
        }
        (RadialShape::Ellipse, RadialSizeKind::FarthestCorner) => {
            let mut best_rx = 0.0f32;
            let mut best_ry = 0.0f32;
            for (px, py) in corners.iter() {
                let dx = (px - cx).abs();
                let dy = (py - cy).abs();
                let rx = ellipse_rx_for_corner(dx, dy, w, h);
                let ry = rx * h / w;
                if rx > best_rx {
                    best_rx = rx;
                    best_ry = ry;
                }
            }
            (best_rx, best_ry)
        }
        (_, RadialSizeKind::Explicit { rx, ry }) => (rx * w, ry * h),
    };

    let rx = rx.max(0.001);
    let ry = ry.max(0.001);

    log::trace!(
        "compute_radial_params: result cx={:.1} cy={:.1} rx={:.1} ry={:.1}",
        cx,
        cy,
        rx,
        ry,
    );

    (cx, cy, rx, ry)
}

pub(super) fn color_at_point(cx: f32, cy: f32, rx: f32, ry: f32, px: f32, py: f32) -> f32 {
    let dx = px - cx;
    let dy = py - cy;
    ((dx / rx).powi(2) + (dy / ry).powi(2))
        .sqrt()
        .clamp(0.0, 1.0)
}

/// Sample a gradient's color stops at normalized position `t` (0.0–1.0).
pub(super) fn sample_gradient_stops(stops: &[ColorStop], t: f32) -> Color {
    if stops.is_empty() {
        return Color(0, 0, 0, 0);
    }
    if stops.len() == 1 {
        return stops[0].color;
    }

    let t = t.clamp(0.0, 1.0);
    let last = stops.len() - 1;

    for i in 0..last {
        let pos_i = stops[i]
            .position
            .unwrap_or(if i == 0 { 0.0 } else { i as f32 / last as f32 });
        let pos_j = stops[i + 1].position.unwrap_or(if i + 1 == last {
            1.0
        } else {
            (i + 1) as f32 / last as f32
        });

        if t >= pos_i && t <= pos_j {
            let local = if pos_j > pos_i {
                (t - pos_i) / (pos_j - pos_i)
            } else {
                0.0
            };
            return lerp_color(stops[i].color, stops[i + 1].color, local);
        }
    }

    if t <= stops[0].position.unwrap_or(0.0) {
        return stops[0].color;
    }
    stops[last].color
}

pub(super) fn lerp_color(a: Color, b: Color, t: f32) -> Color {
    // Interpolate in linear RGB space for correct color mixing
    let al = a.to_linear_f32_array();
    let bl = b.to_linear_f32_array();
    Color::from_linear_f32_array([
        al[0] + (bl[0] - al[0]) * t,
        al[1] + (bl[1] - al[1]) * t,
        al[2] + (bl[2] - al[2]) * t,
        al[3] + (bl[3] - al[3]) * t,
    ])
}
