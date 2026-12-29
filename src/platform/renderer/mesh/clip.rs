//! Clip region intersection and polygon clipping.

use super::*;

/// Compute the clip region for a `PushClip`, intersecting the transformed
/// bounding box of `path` with the parent clip.
pub(super) fn push_clip(t: &AffineTransform, path: &Path, parent: Option<ClipRect>) -> ClipRect {
    let b = path.bounding_box().unwrap_or(Rect::new(0.0, 0.0, 0.0, 0.0));
    let corners = [
        (b.x, b.y),
        (b.x + b.width, b.y),
        (b.x, b.y + b.height),
        (b.x + b.width, b.y + b.height),
    ];
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for (cx, cy) in corners {
        let (tx, ty) = t.apply(cx, cy);
        min_x = min_x.min(tx);
        min_y = min_y.min(ty);
        max_x = max_x.max(tx);
        max_y = max_y.max(ty);
    }
    let new_clip = ClipRect {
        x: min_x,
        y: min_y,
        w: (max_x - min_x).max(0.0),
        h: (max_y - min_y).max(0.0),
    };

    let Some(parent) = parent else {
        return new_clip;
    };
    let x1 = new_clip.x.max(parent.x);
    let y1 = new_clip.y.max(parent.y);
    let x2 = (new_clip.x + new_clip.w).min(parent.x + parent.w);
    let y2 = (new_clip.y + new_clip.h).min(parent.y + parent.h);
    ClipRect {
        x: x1,
        y: y1,
        w: (x2 - x1).max(0.0),
        h: (y2 - y1).max(0.0),
    }
}

/// Sutherland–Hodgman polygon clipping against one axis-aligned edge of the
/// clip rectangle, appending the result to `out`.
///
/// `edge` selects the clip edge in physical (scaled) coordinates:
/// `0` = left, `1` = right, `2` = top, `3` = bottom.
pub(super) fn clip_against_edge(
    poly: &[(f32, f32)],
    edge: u8,
    clip_l: f32,
    clip_t: f32,
    clip_r: f32,
    clip_b: f32,
    out: &mut Vec<(f32, f32)>,
) {
    if poly.is_empty() {
        return;
    }
    let len = poly.len();
    for i in 0..len {
        let (sx, sy) = poly[i];
        let (ex, ey) = poly[(i + 1) % len];
        let inside = |x: f32, y: f32| -> bool {
            match edge {
                0 => x >= clip_l,
                1 => x <= clip_r,
                2 => y >= clip_t,
                3 => y <= clip_b,
                _ => true,
            }
        };
        let s_in = inside(sx, sy);
        let e_in = inside(ex, ey);

        // Intersection of the segment (s..e) with the selected clip edge.
        let intersect = || -> (f32, f32) {
            match edge {
                0 | 1 => {
                    let x_edge = if edge == 0 { clip_l } else { clip_r };
                    let dx = ex - sx;
                    if dx.abs() < f32::EPSILON {
                        (x_edge, sy)
                    } else {
                        let t = (x_edge - sx) / dx;
                        (x_edge, sy + t * (ey - sy))
                    }
                }
                2 | 3 => {
                    let y_edge = if edge == 2 { clip_t } else { clip_b };
                    let dy = ey - sy;
                    if dy.abs() < f32::EPSILON {
                        (sx, y_edge)
                    } else {
                        let t = (y_edge - sy) / dy;
                        (sx + t * (ex - sx), y_edge)
                    }
                }
                _ => (ex, ey),
            }
        };

        if s_in && e_in {
            out.push((ex, ey));
        } else if s_in && !e_in {
            out.push(intersect());
        } else if !s_in && e_in {
            out.push(intersect());
            out.push((ex, ey));
        }
    }
}

/// Clip `points` (in physical screen coordinates) against an axis-aligned
/// rectangle, ping-ponging between two scratch buffers. The clipped ring ends
/// up in `out`; returns its vertex count (0 if fully clipped away).
pub(super) fn clip_ring_to_rect(
    points: &[(f32, f32)],
    l: f32,
    t: f32,
    r: f32,
    b: f32,
    scratch: &mut Vec<(f32, f32)>,
    out: &mut Vec<(f32, f32)>,
) -> usize {
    if points.len() < 3 {
        return 0;
    }

    out.clear();
    out.extend_from_slice(points);
    for edge in 0..4u8 {
        scratch.clear();
        clip_against_edge(out, edge, l, t, r, b, scratch);
        std::mem::swap(out, scratch);
        if out.len() < 3 {
            return 0;
        }
    }
    out.len()
}
