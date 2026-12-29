//! MeshBuilder fill emission.

use super::*;

impl MeshBuilder {
    pub(super) fn emit_fill(
        &mut self,
        t: &AffineTransform,
        clip: &ClipRect,
        path: &Path,
        paint: &Paint,
    ) {
        let sf = self.scale_factor;

        let rings = path.subpaths();
        if rings.is_empty() {
            return;
        }

        // Transform every subpath into physical (scaled) coordinates and
        // compute the combined bounding box for quick rejection.
        self.ring_scratch.clear();
        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        for ring in &rings {
            let mut transformed = Vec::with_capacity(ring.len());
            let mut prev: Option<(f32, f32)> = None;
            for (px, py) in ring {
                let (tx, ty) = t.apply(*px, *py);
                let (sx, sy) = (tx * sf, ty * sf);
                if prev == Some((sx, sy)) {
                    continue;
                }
                prev = Some((sx, sy));
                min_x = min_x.min(sx);
                min_y = min_y.min(sy);
                max_x = max_x.max(sx);
                max_y = max_y.max(sy);
                transformed.push((sx, sy));
            }
            if transformed.len() >= 3 {
                self.ring_scratch.push(transformed);
            }
        }
        if self.ring_scratch.is_empty() {
            return;
        }

        let clip_l = clip.x * sf;
        let clip_t = clip.y * sf;
        let clip_r = (clip.x + clip.w) * sf;
        let clip_b = (clip.y + clip.h) * sf;

        // Quick reject by bounding box.
        if max_x <= clip_l || min_x >= clip_r || max_y <= clip_t || min_y >= clip_b {
            return;
        }

        match &paint.brush {
            Brush::Solid(color) => {
                let mut color_arr = color.to_linear_f32_array();
                color_arr[3] *= paint.opacity;
                for ring in &self.ring_scratch {
                    let count = clip_ring_to_rect(
                        ring,
                        clip_l,
                        clip_t,
                        clip_r,
                        clip_b,
                        &mut self.clip_in,
                        &mut self.clip_out,
                    );
                    if count == 0 {
                        continue;
                    }
                    emit_polygon_fill_with_colors(
                        &mut self.mesh.vertices,
                        &self.clip_out[..count],
                        &mut self.tri_indices,
                        self.screen_width,
                        self.screen_height,
                        |_, _| color_arr,
                    );
                }
            }
            Brush::Gradient(gradient) => {
                let x1 = min_x.max(clip_l);
                let y1 = min_y.max(clip_t);
                let x2 = max_x.min(clip_r);
                let y2 = max_y.min(clip_b);
                if x2 <= x1 || y2 <= y1 {
                    return;
                }

                // The gradient is sampled over the full (unclipped) extent so
                // that clipped regions keep the correct color distribution.
                let logical_corners = [
                    (min_x, min_y),
                    (min_x, max_y),
                    (max_x, min_y),
                    (max_x, max_y),
                ];

                match &gradient.kind {
                    GradientKind::Linear { .. } | GradientKind::SvgLinear { .. } => {
                        // A linear gradient is affine, so sampling it at the
                        // triangulated path's vertices is exact.
                        let (ax, ay, bx, by, denom) =
                            linear_gradient_basis(gradient, &logical_corners);
                        for ring in &self.ring_scratch {
                            let count = clip_ring_to_rect(
                                ring,
                                clip_l,
                                clip_t,
                                clip_r,
                                clip_b,
                                &mut self.clip_in,
                                &mut self.clip_out,
                            );
                            if count == 0 {
                                continue;
                            }
                            emit_polygon_fill_with_colors(
                                &mut self.mesh.vertices,
                                &self.clip_out[..count],
                                &mut self.tri_indices,
                                self.screen_width,
                                self.screen_height,
                                |sx, sy| {
                                    let t = if denom > 0.0 {
                                        ((sx - ax) * bx + (sy - ay) * by) / denom
                                    } else {
                                        0.0
                                    };
                                    let t = spread_t(gradient.spread, t);
                                    let mut c = sample_gradient_stops(&gradient.stops, t)
                                        .to_linear_f32_array();
                                    c[3] *= paint.opacity;
                                    c
                                },
                            );
                        }
                    }
                    GradientKind::Radial { .. } | GradientKind::SvgRadial { .. } => {
                        let (cx, cy, rx, ry) =
                            compute_radial_params(&gradient.kind, &logical_corners);
                        let (svg_cx, svg_cy, svg_rx, svg_ry, svg_fx, svg_fy, svg_fr) =
                            svg_radial_params(&gradient.kind, &logical_corners);
                        // Clip the path against a grid of cells covering the
                        // visible area. Interior grid vertices carry the
                        // gradient's interior colors, while cells clipped to the
                        // path outline preserve the shape's silhouette.
                        let divisions =
                            ((x2 - x1).max(y2 - y1) / 8.0).ceil().clamp(8.0, 64.0) as usize;
                        let step_x = (x2 - x1) / divisions as f32;
                        let step_y = (y2 - y1) / divisions as f32;
                        for gy in 0..divisions {
                            let cell_t = y1 + gy as f32 * step_y;
                            let cell_b = cell_t + step_y;
                            for gx in 0..divisions {
                                let cell_l = x1 + gx as f32 * step_x;
                                let cell_r = cell_l + step_x;
                                for ring in &self.ring_scratch {
                                    let count = clip_ring_to_rect(
                                        ring,
                                        cell_l,
                                        cell_t,
                                        cell_r,
                                        cell_b,
                                        &mut self.clip_in,
                                        &mut self.clip_out,
                                    );
                                    if count == 0 {
                                        continue;
                                    }
                                    emit_polygon_fill_with_colors(
                                        &mut self.mesh.vertices,
                                        &self.clip_out[..count],
                                        &mut self.tri_indices,
                                        self.screen_width,
                                        self.screen_height,
                                        |sx, sy| {
                                            let t = match &gradient.kind {
                                                GradientKind::SvgRadial { .. } => svg_radial_t(
                                                    svg_cx, svg_cy, svg_rx, svg_ry, svg_fx, svg_fy,
                                                    svg_fr, sx, sy,
                                                ),
                                                _ => color_at_point(cx, cy, rx, ry, sx, sy),
                                            };
                                            let t = spread_t(gradient.spread, t);
                                            let mut c = sample_gradient_stops(&gradient.stops, t)
                                                .to_linear_f32_array();
                                            c[3] *= paint.opacity;
                                            c
                                        },
                                    );
                                }
                            }
                        }
                    }
                    GradientKind::Conic { angle, position } => {
                        let (cx, cy) = (
                            min_x + position.0 * (max_x - min_x),
                            min_y + position.1 * (max_y - min_y),
                        );
                        // Like the radial case, sample per grid cell because a
                        // conic gradient is not affine.
                        let divisions =
                            ((x2 - x1).max(y2 - y1) / 8.0).ceil().clamp(8.0, 64.0) as usize;
                        let step_x = (x2 - x1) / divisions as f32;
                        let step_y = (y2 - y1) / divisions as f32;
                        for gy in 0..divisions {
                            let cell_t = y1 + gy as f32 * step_y;
                            let cell_b = cell_t + step_y;
                            for gx in 0..divisions {
                                let cell_l = x1 + gx as f32 * step_x;
                                let cell_r = cell_l + step_x;
                                for ring in &self.ring_scratch {
                                    let count = clip_ring_to_rect(
                                        ring,
                                        cell_l,
                                        cell_t,
                                        cell_r,
                                        cell_b,
                                        &mut self.clip_in,
                                        &mut self.clip_out,
                                    );
                                    if count == 0 {
                                        continue;
                                    }
                                    emit_polygon_fill_with_colors(
                                        &mut self.mesh.vertices,
                                        &self.clip_out[..count],
                                        &mut self.tri_indices,
                                        self.screen_width,
                                        self.screen_height,
                                        |sx, sy| {
                                            // CSS conic angles start at the top
                                            // and increase clockwise (y grows
                                            // downward on screen).
                                            let deg = (sy - cy).atan2(sx - cx).to_degrees();
                                            let t =
                                                ((deg + 90.0 - angle).rem_euclid(360.0)) / 360.0;
                                            let mut c = sample_gradient_stops(&gradient.stops, t)
                                                .to_linear_f32_array();
                                            c[3] *= paint.opacity;
                                            c
                                        },
                                    );
                                }
                            }
                        }
                    }
                }
            }
            Brush::Image(image) => {
                let x1 = min_x.max(clip_l);
                let y1 = min_y.max(clip_t);
                let x2 = max_x.min(clip_r);
                let y2 = max_y.min(clip_b);
                if x2 <= x1 || y2 <= y1 {
                    return;
                }

                let width = max_x - min_x;
                let height = max_y - min_y;
                self.mesh.images.push(ImageSection {
                    image: image.clone(),
                    rect: Rect::new(x1, y1, x2 - x1, y2 - y1),
                    uv: Rect::new(
                        (x1 - min_x) / width,
                        (y1 - min_y) / height,
                        (x2 - x1) / width,
                        (y2 - y1) / height,
                    ),
                    opacity: paint.opacity,
                });
            }
        }
    }
}
