//! Clip-path path construction.

use super::*;

/// Convert a [`ClipPath`] definition into a concrete [`Path`] resolved
/// against the element's border-box dimensions.
pub(super) fn clip_path_to_path(clip: &ClipPath, w: f32, h: f32) -> Path {
    match clip {
        ClipPath::None => rect_path(0.0, 0.0, w, h),
        ClipPath::Circle {
            radius,
            center_x,
            center_y,
        } => {
            let cx = center_x * w;
            let cy = center_y * h;
            // `radius` is a fraction of farthest-side (max(w, h)) per CSS.
            let farthest = w.max(h);
            let r = (radius * farthest).min(farthest);
            ellipse_path(cx, cy, r, r)
        }
        ClipPath::Ellipse {
            rx,
            ry,
            center_x,
            center_y,
        } => {
            let cx = center_x * w;
            let cy = center_y * h;
            ellipse_path(cx, cy, rx * w, ry * h)
        }
        ClipPath::Inset {
            top,
            right,
            bottom,
            left,
        } => {
            let x = left * w;
            let y = top * h;
            let iw = (w - left * w - right * w).max(0.0);
            let ih = (h - top * h - bottom * h).max(0.0);
            rect_path(x, y, iw, ih)
        }
        ClipPath::Polygon { points } => {
            let verts: Vec<(f32, f32)> = points.iter().map(|(px, py)| (px * w, py * h)).collect();
            polygon_path(&verts)
        }
    }
}

/// Whether a [`ClipPath`] resolves to an empty shape against a box of the
/// given border-box size (so the element and every descendant are invisible).
pub(super) fn clip_path_is_empty(clip: &ClipPath, w: f32, h: f32) -> bool {
    match clip {
        ClipPath::None => false,
        ClipPath::Circle { radius, .. } => *radius <= 0.0 || w <= 0.0 || h <= 0.0,
        ClipPath::Ellipse { rx, ry, .. } => *rx <= 0.0 || *ry <= 0.0 || w <= 0.0 || h <= 0.0,
        ClipPath::Inset {
            top,
            right,
            bottom,
            left,
        } => {
            (w - left * w - right * w).max(0.0) <= 0.0 || (h - top * h - bottom * h).max(0.0) <= 0.0
        }
        ClipPath::Polygon { points } => points.len() < 3,
    }
}
