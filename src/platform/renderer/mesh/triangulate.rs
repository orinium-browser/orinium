//! Polygon fill triangulation and color emission.

use super::*;

/// Triangulate `ring` (already clipped to the viewport) with ear clipping and
/// emit its vertices, computing each vertex's color from `color_at` at its
/// physical (scaled) screen position.
pub(super) fn emit_polygon_fill_with_colors(
    vertices: &mut Vec<Vertex>,
    ring: &[(f32, f32)],
    tri_indices: &mut Vec<[u32; 3]>,
    screen_width: f32,
    screen_height: f32,
    mut color_at: impl FnMut(f32, f32) -> [f32; 4],
) {
    if ring.len() < 3 {
        return;
    }

    tri_indices.clear();
    triangulate(ring, tri_indices);

    let ndc = |v: f32, max: f32| (v / max) * 2.0 - 1.0;
    vertices.reserve(tri_indices.len() * 3);
    for &[i0, i1, i2] in tri_indices.iter() {
        let p0 = ring[i0 as usize];
        let p1 = ring[i1 as usize];
        let p2 = ring[i2 as usize];
        vertices.push(Vertex {
            position: [ndc(p0.0, screen_width), -ndc(p0.1, screen_height), 0.0],
            color: color_at(p0.0, p0.1),
        });
        vertices.push(Vertex {
            position: [ndc(p1.0, screen_width), -ndc(p1.1, screen_height), 0.0],
            color: color_at(p1.0, p1.1),
        });
        vertices.push(Vertex {
            position: [ndc(p2.0, screen_width), -ndc(p2.1, screen_height), 0.0],
            color: color_at(p2.0, p2.1),
        });
    }
}

// --------------------------------
// Ear-clipping triangulation
// --------------------------------

pub(super) fn cross(a: (f32, f32), b: (f32, f32), c: (f32, f32)) -> f32 {
    (b.0 - a.0) * (c.1 - a.1) - (b.1 - a.1) * (c.0 - a.0)
}

/// Signed area of a closed ring. Positive winding is counter-clockwise in a
/// y-down coordinate system.
pub(super) fn polygon_area(poly: &[(f32, f32)]) -> f32 {
    let mut area = 0.0;
    for i in 0..poly.len() {
        let (x0, y0) = poly[i];
        let (x1, y1) = poly[(i + 1) % poly.len()];
        area += x0 * y1 - x1 * y0;
    }
    area * 0.5
}

/// Cross-product sign of a point relative to an oriented edge.
pub(super) fn edge_sign(p1: (f32, f32), p2: (f32, f32), p3: (f32, f32)) -> f32 {
    (p1.0 - p3.0) * (p2.1 - p3.1) - (p2.0 - p3.0) * (p1.1 - p3.1)
}

pub(super) fn point_in_triangle(
    p: (f32, f32),
    a: (f32, f32),
    b: (f32, f32),
    c: (f32, f32),
) -> bool {
    let d1 = edge_sign(p, a, b);
    let d2 = edge_sign(p, b, c);
    let d3 = edge_sign(p, c, a);
    let has_neg = d1 < 0.0 || d2 < 0.0 || d3 < 0.0;
    let has_pos = d1 > 0.0 || d2 > 0.0 || d3 > 0.0;
    !(has_neg && has_pos)
}

/// Returns `true` if the vertex `i1` of `poly` is an ear tip: strictly convex
/// and no other vertex lies inside the triangle `(i0, i1, i2)`.
pub(super) fn is_ear(poly: &[(f32, f32)], i0: u32, i1: u32, i2: u32, area_sign: f32) -> bool {
    let a = poly[i0 as usize];
    let b = poly[i1 as usize];
    let c = poly[i2 as usize];

    let cr = cross(a, b, c);
    if cr == 0.0 {
        return false;
    }
    // Normalize winding so that "convex" means the same sign as the ring.
    if area_sign >= 0.0 {
        if cr < 0.0 {
            return false;
        }
    } else if cr > 0.0 {
        return false;
    }

    for (idx, p) in poly.iter().enumerate() {
        if idx == i0 as usize || idx == i1 as usize || idx == i2 as usize {
            continue;
        }
        if point_in_triangle(*p, a, b, c) {
            return false;
        }
    }
    true
}

/// Triangulate a simple (possibly concave, not self-intersecting) ring into a
/// triangle list by iterative ear clipping. Degenerate input falls back to a
/// fan so that callers always make progress.
///
/// Emitted triangle indices always refer to the *top-level* `poly`, because
/// clipping works on a ring of absolute indices rather than on copied slices.
pub(super) fn triangulate(poly: &[(f32, f32)], out: &mut Vec<[u32; 3]>) {
    let n = poly.len();
    if n < 3 {
        return;
    }

    let area_sign = polygon_area(poly);
    let mut ring: Vec<u32> = (0..n as u32).collect();
    let mut count = n;

    let mut guard = 0;
    while count > 3 {
        guard += 1;
        if guard > n * n {
            break;
        }
        let mut clipped = false;
        let mut i = 0;
        while i < count {
            let ip = ring[(i + count - 1) % count];
            let cur = ring[i];
            let ni = ring[(i + 1) % count];
            if is_ear(poly, ip, cur, ni, area_sign) {
                out.push([ip, cur, ni]);
                ring.remove(i);
                count -= 1;
                clipped = true;
                break;
            }
            i += 1;
        }
        if !clipped {
            break;
        }
    }

    if count == 3 {
        out.push([ring[0], ring[1], ring[2]]);
    } else {
        // No ear found (degenerate / collinear input): fall back to a fan
        // over whatever ring remains.
        for i in 1..(count - 1) {
            out.push([ring[0], ring[i], ring[i + 1]]);
        }
    }
}

// --------------------------------
// Gradients
// --------------------------------
