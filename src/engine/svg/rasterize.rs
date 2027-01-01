//! Scanline rasterizer: turns parsed `<svg>` XML into straight-alpha RGBA
//! pixels, replacing the previous `resvg`/`tiny-skia` dependency.
//!
//! Coverage is intentionally minimal and matches the SVGs the engine embeds
//! (audio icons, decoded `<img src="*.svg">`): `<svg>`, container `<g>`,
//! `<path d>`, `<rect>`, `<circle>`, `<ellipse>`, `transform` attributes, solid
//! `fill` colors from either a `fill` attribute or a `style=` declaration,
//! `fill-rule`, and `opacity`/`fill-opacity`/`stroke-opacity` (approximated as
//! a per-shape alpha multiplier), plus strokes (via outline expansion). Edges
//! are anti-aliased with 4× vertical supersampling. `stroke` colors are
//! resolved from a `stroke` attribute or a `style=` declaration, with the
//! `stroke-width`/cap/join/miter-limit/dash parameters inherited down
//! containers. Gradients, masks, `<clipPath>`, and text are out of scope.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::num::NonZeroUsize;
use std::rc::Rc;
use std::sync::{Mutex, OnceLock};

use lru::LruCache;

use crate::engine::html::xml::XmlElement;
use crate::engine::layouter::types::{Color, ColorScheme, Gradient};
use crate::engine::renderer_model::{
    AffineTransform, Brush, DrawCommand, FillRule, Paint, Path, rect_path,
};
use crate::engine::svg::{
    ClipPath, PaintState, SvgStroke, ViewBox, element_shape, numeric_presentation_value, parse_len,
    parse_preserve_aspect_ratio, parse_transform, parse_use_ref, parse_view_box, resolve_fill_rule,
    viewbox_transform, with_alpha,
};
use crate::engine::tree::NodeRef;

/// Default largest single viewport edge the rasterizer will allocate, in pixels.
/// Overridable at runtime via [`configure_raster_limits`] to scale with device memory.
pub(crate) const MAX_RASTER_DIMENSION: u32 = 8192;
/// Default largest total pixel count (width × height) the rasterizer will allocate.
/// At 4 bytes per pixel this bounds a single buffer to ~128 MiB.
/// Overridable at runtime via [`configure_raster_limits`].
pub(crate) const MAX_RASTER_PIXELS: u64 = 33_554_432;
/// Maximum element nesting depth walked before bailing out, so a deeply nested
/// SVG cannot overflow the stack.
const MAX_SVG_DEPTH: usize = 128;

/// Number of decoded SVG rasters kept in the in-memory cache.
const SVG_RASTER_CACHE_CAPACITY: usize = 128;

/// Decoded rasters keyed by a hash of the source bytes plus the target size.
/// A cache hit returns previously rasterized pixels without re-decoding or
/// re-scanlining the SVG document.
static SVG_RASTER_CACHE: OnceLock<Mutex<LruCache<u64, RasterResult>>> = OnceLock::new();

fn svg_raster_cache() -> &'static Mutex<LruCache<u64, RasterResult>> {
    SVG_RASTER_CACHE.get_or_init(|| {
        Mutex::new(LruCache::new(
            NonZeroUsize::new(SVG_RASTER_CACHE_CAPACITY).unwrap(),
        ))
    })
}

// FNV-1a 64-bit hash of the SVG source bytes plus the target viewport size,
// used as the raster cache key.
//
// Number of times the real rasterization work ran (cache misses). Test-only
// instrumentation used to assert that cache hits do not re-decode. Kept
// thread-local so parallel tests do not disturb each other's deltas.
#[cfg(test)]
thread_local! {
    static RASTERIZE_CALLS: std::sync::atomic::AtomicU64 =
        const { std::sync::atomic::AtomicU64::new(0) };
}

fn hash_svg_bytes(svg: &[u8], target_size: Option<(u32, u32)>) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    let mut mix = |b: u8| {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    };
    for &b in svg {
        mix(b);
    }
    if let Some((w, size_h)) = target_size {
        for b in w.to_le_bytes() {
            mix(b);
        }
        for b in size_h.to_le_bytes() {
            mix(b);
        }
    }
    h
}

/// Runtime-configurable rasterization limits, defaulting to the compile-time
/// constants above so the host can scale them to device memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RasterLimits {
    pub max_dimension: u32,
    pub max_pixels: u64,
}

impl Default for RasterLimits {
    fn default() -> Self {
        Self {
            max_dimension: MAX_RASTER_DIMENSION,
            max_pixels: MAX_RASTER_PIXELS,
        }
    }
}

static RASTER_LIMITS: OnceLock<Mutex<RasterLimits>> = OnceLock::new();

fn raster_limits_mutex() -> &'static Mutex<RasterLimits> {
    RASTER_LIMITS.get_or_init(|| Mutex::new(RasterLimits::default()))
}

fn raster_limits() -> RasterLimits {
    *raster_limits_mutex().lock().unwrap()
}

/// Reconfigure the rasterization limits, e.g. to scale them to device memory.
#[cfg(test)]
pub(crate) fn configure_raster_limits(limits: RasterLimits) {
    *raster_limits_mutex().lock().unwrap() = limits;
}

/// Scale the rasterization limits to the host's device memory so large
/// viewports cannot exhaust RAM on low-memory devices.
#[cfg(test)]
pub(crate) fn configure_raster_limits_for_device_memory(device_memory_bytes: u64) {
    let limits = if device_memory_bytes >= 8 * 1024 * 1024 * 1024 {
        RasterLimits::default()
    } else if device_memory_bytes >= 4 * 1024 * 1024 * 1024 {
        RasterLimits {
            max_dimension: 4096,
            max_pixels: 16_777_216,
        }
    } else {
        RasterLimits {
            max_dimension: 2048,
            max_pixels: 4_194_304,
        }
    };
    configure_raster_limits(limits);
}

/// Decoded RGBA8 pixels plus the rasterized viewport dimensions.
#[derive(Debug, Clone, PartialEq)]
pub struct RasterResult {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    // The raster viewport alone cannot tell CSS whether the SVG supplied
    // natural dimensions, a ratio only, or neither.
    pub(crate) natural_width: Option<f32>,
    pub(crate) natural_height: Option<f32>,
    pub(crate) natural_ratio: Option<f32>,
}

/// Parses SVG bytes and rasterizes them to straight-alpha RGBA pixels.
///
/// `target_size` fixes the output viewport. When `None`, the SVG's intrinsic
/// `width`/`height` (falling back to `viewBox`, then 300×150) determine the
/// output size, matching `resvg`'s sizing behavior.
pub fn rasterize_from_bytes(
    svg: &[u8],
    target_size: Option<(u32, u32)>,
) -> Result<RasterResult, String> {
    let key = hash_svg_bytes(svg, target_size);
    {
        let mut cache = svg_raster_cache().lock().unwrap();
        if let Some(cached) = cache.get(&key) {
            return Ok(cached.clone());
        }
    }
    let markup =
        std::str::from_utf8(svg).map_err(|error| format!("SVG is not valid UTF-8: {error}"))?;
    let result = rasterize(markup, target_size)?;
    svg_raster_cache().lock().unwrap().put(key, result.clone());
    Ok(result)
}

/// Rasterizes an SVG document string into a viewport-sized RGBA buffer.
pub fn rasterize(markup: &str, target: Option<(u32, u32)>) -> Result<RasterResult, String> {
    #[cfg(test)]
    RASTERIZE_CALLS.with(|c| c.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
    let tree = crate::engine::html::xml::parse(markup)?;
    let root = tree.root.borrow();
    let root_el = &root.value;
    if root_el.name != "svg" {
        return Err(format!(
            "not an SVG document (root element is <{}>)",
            root_el.name
        ));
    }

    let view_box = root_el.attr("viewBox").map(parse_view_box);
    let preserve = root_el
        .attr("preserveAspectRatio")
        .map(parse_preserve_aspect_ratio)
        .unwrap_or_default();
    let natural_length = |name| {
        root_el
            .attr(name)
            .filter(|s| !s.trim().ends_with('%'))
            .and_then(parse_len)
            .filter(|v| v.is_finite() && *v > 0.0)
    };
    let natural_width = natural_length("width");
    let natural_height = natural_length("height");
    let natural_ratio = natural_width
        .zip(natural_height)
        .map(|(w, h)| w / h)
        .or_else(|| {
            view_box
                .filter(|&(_, _, w, h)| w > 0.0 && h > 0.0)
                .map(|(_, _, w, h)| w / h)
        })
        .filter(|r| r.is_finite() && *r > 0.0);
    let (vw, vh) = match target {
        Some((w, h)) => (w as f32, h as f32),
        None => (
            viewport_len(root_el, "width", view_box, 300.0),
            viewport_len(root_el, "height", view_box, 150.0),
        ),
    };
    if !vw.is_finite() || !vh.is_finite() {
        return Err("SVG viewport size is not finite".to_string());
    }
    let limits = raster_limits();
    let width = vw.clamp(1.0, limits.max_dimension as f32) as u32;
    let height = vh.clamp(1.0, limits.max_dimension as f32) as u32;
    if u64::from(width) * u64::from(height) > limits.max_pixels {
        return Err(format!(
            "SVG viewport {width}x{height} exceeds the rasterization limit"
        ));
    }
    let buffer_len = (width as usize)
        .checked_mul(height as usize)
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| "SVG viewport buffer size overflowed".to_string())?;

    let base = viewbox_transform(view_box.unwrap_or((0.0, 0.0, 0.0, 0.0)), vw, vh, preserve);
    let gradients = HashMap::new();
    let mut id_map: HashMap<String, NodeRef<XmlElement>> = HashMap::new();
    collect_tree_id_map(&tree.root, &mut id_map);
    let mut clip_paths: HashMap<String, ClipPath> = HashMap::new();
    collect_tree_clip_paths(&tree.root, &mut clip_paths);
    let mut rgba = vec![0u8; buffer_len];
    let mut use_stack: Vec<usize> = Vec::new();
    for child in root.children() {
        process_element(
            child,
            base,
            1.0,
            PaintState::new(),
            &gradients,
            &id_map,
            &clip_paths,
            &mut use_stack,
            width,
            height,
            &mut rgba,
            0,
        )?;
    }
    Ok(RasterResult {
        width,
        height,
        rgba,
        natural_width,
        natural_height,
        natural_ratio,
    })
}

/// Converts a standalone SVG document into [`DrawCommand::Fill`] commands that
/// the existing wgpu `DrawCommand::Fill` pipeline can render directly, instead
/// of software-rasterizing to pixels (`rasterize`). Paths are expressed in
/// viewport pixel space (the same space `rasterize` fills into), so no extra
/// viewBox transform is needed: the caller positions the resulting commands at
/// the SVG's content box.
///
/// Only solid fills and strokes are emitted, matching the standalone rasterizer
/// scope (gradients fall back to their last stop's color, `<clipPath>` is not
/// emitted as a clip command). Gradients and clip paths are intentionally
/// out of scope for this conversion, mirroring `rasterize`.
pub fn svg_to_draw_commands(
    markup: &str,
    target: Option<(u32, u32)>,
) -> Result<Vec<DrawCommand>, String> {
    let tree = crate::engine::html::xml::parse(markup)?;
    let root = tree.root.borrow();
    let root_el = &root.value;
    if root_el.name != "svg" {
        return Err(format!(
            "not an SVG document (root element is <{}>)",
            root_el.name
        ));
    }

    let view_box = root_el.attr("viewBox").map(parse_view_box);
    let preserve = root_el
        .attr("preserveAspectRatio")
        .map(parse_preserve_aspect_ratio)
        .unwrap_or_default();
    let (vw, vh) = match target {
        Some((w, h)) => (w as f32, h as f32),
        None => (
            viewport_len(root_el, "width", view_box, 300.0),
            viewport_len(root_el, "height", view_box, 150.0),
        ),
    };
    if !vw.is_finite() || !vh.is_finite() {
        return Err("SVG viewport size is not finite".to_string());
    }
    let limits = raster_limits();
    let width = vw.clamp(1.0, limits.max_dimension as f32) as u32;
    let height = vh.clamp(1.0, limits.max_dimension as f32) as u32;
    if u64::from(width) * u64::from(height) > limits.max_pixels {
        return Err(format!(
            "SVG viewport {width}x{height} exceeds the rasterization limit"
        ));
    }

    let base = viewbox_transform(view_box.unwrap_or((0.0, 0.0, 0.0, 0.0)), vw, vh, preserve);
    let gradients = HashMap::new();
    let mut id_map: HashMap<String, NodeRef<XmlElement>> = HashMap::new();
    collect_tree_id_map(&tree.root, &mut id_map);
    let mut clip_paths: HashMap<String, ClipPath> = HashMap::new();
    collect_tree_clip_paths(&tree.root, &mut clip_paths);
    let mut commands: Vec<DrawCommand> = Vec::new();
    commands.push(DrawCommand::PushClip {
        path: rect_path(0.0, 0.0, vw, vh),
        rule: FillRule::NonZero,
    });
    let mut use_stack: Vec<usize> = Vec::new();
    for child in tree.root.borrow().children() {
        process_element_to_commands(
            child,
            base,
            1.0,
            PaintState::new(),
            &gradients,
            &id_map,
            &clip_paths,
            &mut use_stack,
            &mut commands,
            0,
        )?;
    }
    commands.push(DrawCommand::PopClip);
    Ok(commands)
}

/// Walks one element and appends [`DrawCommand::Fill`] instructions for any
/// shape it describes, mirroring [`process_element`] but emitting GPU draw
/// commands instead of software-rasterizing into a pixel buffer.
#[allow(clippy::too_many_arguments)]
fn process_element_to_commands(
    node: &NodeRef<XmlElement>,
    inherited: AffineTransform,
    opacity: f32,
    mut paint: PaintState,
    gradients: &HashMap<String, Gradient>,
    id_map: &HashMap<String, NodeRef<XmlElement>>,
    _clip_paths: &HashMap<String, ClipPath>,
    use_stack: &mut Vec<usize>,
    commands: &mut Vec<DrawCommand>,
    depth: usize,
) -> Result<(), String> {
    if depth > MAX_SVG_DEPTH {
        return Err(format!("SVG nesting exceeds {MAX_SVG_DEPTH} levels"));
    }
    let el = node.borrow();
    let name = el.value.name.clone();
    let eff = match el.value.attr("transform") {
        Some(value) => inherited.then(&parse_transform(value).map_err(|e| format!("{name}: {e}"))?),
        None => inherited,
    };
    let element_opacity = numeric_presentation_value(&el.value, "opacity").unwrap_or(1.0);
    let opacity = opacity * element_opacity.clamp(0.0, 1.0);
    paint.apply(&el.value, ColorScheme::Light, Color::default(), gradients);
    drop(el);

    match name.as_str() {
        "g" | "a" | "svg" | "symbol" => {
            for child in node.borrow().children() {
                process_element_to_commands(
                    child,
                    eff,
                    opacity,
                    paint.clone(),
                    gradients,
                    id_map,
                    _clip_paths,
                    use_stack,
                    commands,
                    depth + 1,
                )?;
            }
        }
        "use" => {
            let href = {
                let b = node.borrow();
                b.value
                    .attr("href")
                    .or_else(|| b.value.attr("xlink:href"))
                    .map(str::to_owned)
            };
            let target_node = href
                .as_deref()
                .and_then(parse_use_ref)
                .and_then(|frag| id_map.get(&frag).cloned());
            if let Some(target) = target_node {
                let target_ptr = Rc::as_ptr(&target) as usize;
                if !use_stack.contains(&target_ptr) {
                    let (x, y) = {
                        let b = target.borrow();
                        (
                            b.value.attr("x").and_then(parse_len).unwrap_or(0.0),
                            b.value.attr("y").and_then(parse_len).unwrap_or(0.0),
                        )
                    };
                    let use_transform = eff.then(&AffineTransform::translate(x, y));
                    use_stack.push(target_ptr);
                    process_element_to_commands(
                        &target,
                        use_transform,
                        opacity,
                        paint.clone(),
                        gradients,
                        id_map,
                        _clip_paths,
                        use_stack,
                        commands,
                        depth + 1,
                    )?;
                    use_stack.pop();
                }
            }
        }
        "path" | "rect" | "circle" | "ellipse" | "polygon" | "polyline" | "line" => {
            let el = node.borrow();
            let Some(path) = element_shape(&el.value) else {
                return Ok(());
            };
            if path.commands().is_empty() {
                return Ok(());
            }
            let fill = solid_fallback_paint(&paint, opacity);
            let stroke = paint.stroke.clone().map(|mut stroke| {
                // The standalone rasterizer only paints solid strokes.
                stroke.gradient = None;
                stroke.color = with_alpha(stroke.color, opacity * paint.stroke_opacity);
                stroke
            });
            let transformed = crate::engine::renderer_model::transform_path(&path, &eff);
            commands.push(DrawCommand::Fill {
                path: transformed.clone(),
                paint: Paint {
                    brush: Brush::Solid(fill),
                    opacity: 1.0,
                },
                rule: paint.rule,
            });
            if let Some(stroke) = stroke {
                let outline =
                    crate::engine::renderer_model::stroke_path(&transformed, &stroke.to_stroke());
                commands.push(DrawCommand::Fill {
                    path: outline,
                    paint: Paint {
                        brush: Brush::Solid(stroke.color),
                        opacity: 1.0,
                    },
                    rule: FillRule::NonZero,
                });
            }
        }
        _ => {}
    }
    Ok(())
}

/// Rasterizes multiple SVG documents in parallel (one thread per document),
/// returning results in input order. Used for batch decoding of several SVG
/// assets (e.g. a batch of `<img src="*.svg">` or audio icons).
#[allow(dead_code, clippy::type_complexity)]
pub fn rasterize_many(
    inputs: Vec<(Vec<u8>, Option<(u32, u32)>)>,
) -> Vec<Result<RasterResult, String>> {
    std::thread::scope(|s| {
        inputs
            .into_iter()
            .map(|(svg, target)| s.spawn(move || rasterize_from_bytes(&svg, target)))
            .map(|h| h.join().unwrap())
            .collect()
    })
}

/// Builds a map of `id` attribute values to node refs for all elements under
/// `root`, so `<use href="#id">` can resolve its target in the standalone
/// rasterizer (which walks `Tree<XmlElement>` rather than `DomSnapshot`).
fn collect_tree_id_map(root: &NodeRef<XmlElement>, out: &mut HashMap<String, NodeRef<XmlElement>>) {
    let el = root.borrow();
    if let Some(id_value) = el.value.attr("id")
        && !id_value.is_empty()
    {
        out.entry(id_value.to_owned()).or_insert(Rc::clone(root));
    }
    drop(el);
    for child in root.borrow().children() {
        collect_tree_id_map(child, out);
    }
}

/// Collects `<clipPath>` definitions under `root` into `out`, keyed by their
/// `id` attribute. All shape descendants of a `<clipPath>` are combined into a
/// single path (transformed by the clipPath element's `transform` attribute).
fn collect_tree_clip_paths(root: &NodeRef<XmlElement>, out: &mut HashMap<String, ClipPath>) {
    let el = root.borrow();
    if el.value.name == "clipPath"
        && let Some(clip_id) = el.value.attr("id").filter(|id| !id.is_empty())
    {
        let transform = match el.value.attr("transform") {
            Some(value) => parse_transform(value).unwrap_or(AffineTransform::identity()),
            None => AffineTransform::identity(),
        };
        let rule = resolve_fill_rule(&el.value);
        let mut path = Path::new();
        collect_tree_clip_path_shapes(root, &transform, &mut path);
        if !path.commands().is_empty() {
            out.entry(clip_id.to_owned())
                .or_insert(ClipPath { path, rule });
        }
    }
    drop(el);
    for child in root.borrow().children() {
        collect_tree_clip_paths(child, out);
    }
}

/// Recursively collects all shape descendants under `root` into `path`,
/// applying `transform` to each shape's geometry.
fn collect_tree_clip_path_shapes(
    root: &NodeRef<XmlElement>,
    transform: &AffineTransform,
    path: &mut Path,
) {
    let el = root.borrow();
    if let Some(shape_path) = element_shape(&el.value) {
        let transformed = crate::engine::renderer_model::transform_path(&shape_path, transform);
        for subpath in transformed.subpaths() {
            if let Some(&first) = subpath.first() {
                path.move_to(first.0, first.1);
                for &(x, y) in &subpath[1..] {
                    path.line_to(x, y);
                }
                path.close();
            }
        }
    }
    drop(el);
    for child in root.borrow().children() {
        collect_tree_clip_path_shapes(child, transform, path);
    }
}

/// Resolves the intrinsic viewport size of an `<svg>`: the `width`/`height`
/// attributes when present (clamped to at least 1px), otherwise the matching
/// `viewBox` edge, otherwise `fallback`.
fn viewport_len(el: &XmlElement, attr: &str, view_box: Option<ViewBox>, fallback: f32) -> f32 {
    if let Some(value) = el.attr(attr).and_then(parse_len) {
        return value.max(1.0).ceil();
    }
    match view_box {
        Some((_, _, w, _)) if attr == "width" => w.max(1.0).ceil(),
        Some((_, _, _, h)) if attr == "height" => h.max(1.0).ceil(),
        _ => fallback.max(1.0).ceil(),
    }
}

/// Walks one element, composing its `transform` into the inherited transform
/// and rasterizing any shape elements it describes.
///
/// `opacity` is the product of the `opacity` presentation values of this hook
/// and its ancestors. Shapes apply it (plus their own `fill-opacity` /
/// `stroke-opacity`) to the alpha. Group opacity is approximated by
/// multiplying the alpha of every descendant shape rather than compositing the
/// group as a single layer. `paint` carries the inherited `fill`/`stroke`
/// state that containers set for their descendants, mirroring the inline
/// `collect_svg` walk.
#[allow(clippy::too_many_arguments)]
fn process_element(
    node: &NodeRef<XmlElement>,
    inherited: AffineTransform,
    opacity: f32,
    mut paint: PaintState,
    gradients: &HashMap<String, Gradient>,
    id_map: &HashMap<String, NodeRef<XmlElement>>,
    clip_paths: &HashMap<String, ClipPath>,
    use_stack: &mut Vec<usize>,
    width: u32,
    height: u32,
    rgba: &mut [u8],
    depth: usize,
) -> Result<(), String> {
    if depth > MAX_SVG_DEPTH {
        return Err(format!("SVG nesting exceeds {MAX_SVG_DEPTH} levels"));
    }
    let el = node.borrow();
    let name = el.value.name.clone();
    let eff = match el.value.attr("transform") {
        Some(value) => inherited.then(&parse_transform(value).map_err(|e| format!("{name}: {e}"))?),
        None => inherited,
    };
    let element_opacity = numeric_presentation_value(&el.value, "opacity").unwrap_or(1.0);
    let opacity = opacity * element_opacity.clamp(0.0, 1.0);
    paint.apply(&el.value, ColorScheme::Light, Color::default(), gradients);

    match name.as_str() {
        "g" | "a" | "svg" | "symbol" => {
            for child in el.children() {
                process_element(
                    child,
                    eff,
                    opacity,
                    paint.clone(),
                    gradients,
                    id_map,
                    clip_paths,
                    use_stack,
                    width,
                    height,
                    rgba,
                    depth + 1,
                )?;
            }
        }
        "use" => {
            // `<use href="#id">` clones the referenced element's content at the
            // use element's position, with x/y translating the content.
            let href = el
                .value
                .attr("href")
                .or_else(|| el.value.attr("xlink:href"));
            let target_node = href
                .and_then(parse_use_ref)
                .and_then(|frag| id_map.get(&frag).cloned());
            if let Some(target) = target_node {
                let target_ptr = Rc::as_ptr(&target) as usize;
                if !use_stack.contains(&target_ptr) {
                    let x = el.value.attr("x").and_then(parse_len).unwrap_or(0.0);
                    let y = el.value.attr("y").and_then(parse_len).unwrap_or(0.0);
                    let use_transform = eff.then(&AffineTransform::translate(x, y));
                    use_stack.push(target_ptr);
                    process_element(
                        &target,
                        use_transform,
                        opacity,
                        paint.clone(),
                        gradients,
                        id_map,
                        clip_paths,
                        use_stack,
                        width,
                        height,
                        rgba,
                        depth + 1,
                    )?;
                    use_stack.pop();
                }
            }
        }
        "path" | "rect" | "circle" | "ellipse" | "polygon" | "polyline" | "line" => {
            let Some(path) = element_shape(&el.value) else {
                return Ok(());
            };
            if path.commands().is_empty() {
                return Ok(());
            }
            let fill = solid_fallback_paint(&paint, opacity);
            let stroke = paint.stroke.clone().map(|mut stroke| {
                if stroke.gradient.is_some() {
                    // The standalone rasterizer only paints solid strokes.
                    stroke.gradient = None;
                    stroke.color = with_alpha(stroke.color, opacity * paint.stroke_opacity);
                } else {
                    stroke.color = with_alpha(stroke.color, opacity * paint.stroke_opacity);
                }
                stroke
            });
            let clip_mask = el
                .value
                .attr("clip-path")
                .and_then(parse_use_ref)
                .and_then(|frag| clip_paths.get(&frag))
                .map(|clip| {
                    let mut buf = vec![0u8; (width as usize) * (height as usize) * 4];
                    let transformed =
                        crate::engine::renderer_model::transform_path(&clip.path, &eff);
                    fill_path_into(
                        &mut buf,
                        width,
                        height,
                        &transformed,
                        Color(255, 255, 255, 255),
                        clip.rule,
                        None,
                    );
                    buf
                });
            render_shape(
                &path,
                eff,
                fill,
                paint.rule,
                stroke.as_ref(),
                clip_mask.as_deref(),
                width,
                height,
                rgba,
            );
        }
        _ => {}
    }
    Ok(())
}

/// The standalone rasterizer renders gradients out of scope; a gradient paint
/// falls back to its last stop's color so referenced shapes stay visible.
fn solid_fallback_paint(paint: &PaintState, opacity: f32) -> Color {
    if let Some(fill) = paint.fill {
        return with_alpha(fill, opacity * paint.fill_opacity);
    }
    if let Some(gradient) = &paint.fill_gradient
        && let Some(last) = gradient.stops.last()
    {
        return with_alpha(last.color, opacity * paint.fill_opacity);
    }
    Color(0, 0, 0, 255)
}

/// Fills `path` (expressed in viewBox coordinates by `eff`) into `rgba`,
/// honoring `rule`, then paints the resolved stroke outline on top the same
/// way the inline pipeline does: expand the outline in the already-transformed
/// space and fill it with the nonzero rule.
///
/// `clip` is an optional alpha mask (width × height bytes) produced by
/// rasterizing a `<clipPath>`; both the fill and stroke are masked by it.
#[allow(clippy::too_many_arguments)]
fn render_shape(
    path: &Path,
    eff: AffineTransform,
    fill: Color,
    rule: FillRule,
    stroke: Option<&SvgStroke>,
    clip: Option<&[u8]>,
    width: u32,
    height: u32,
    rgba: &mut [u8],
) {
    let transformed = crate::engine::renderer_model::transform_path(path, &eff);
    fill_path_into(rgba, width, height, &transformed, fill, rule, clip);
    if let Some(stroke) = stroke {
        let outline = crate::engine::renderer_model::stroke_path(&transformed, &stroke.to_stroke());
        fill_path_into(
            rgba,
            width,
            height,
            &outline,
            stroke.color,
            FillRule::NonZero,
            clip,
        );
    }
}

/// Number of sub-scanlines sampled per output row for anti-aliasing.
const AA_SUBSAMPLES: u32 = 4;

/// Fills `path` (already in viewport pixel coordinates) into `rgba`, honoring
/// `rule`.
///
/// Each output row is sampled at [`AA_SUBSAMPLES`] sub-scanlines and the
/// covered pixel columns are tallied, so boundary pixels blend into fractional
/// alpha instead of a hard on/off edge. Fully interior pixels keep their exact
/// fill alpha.
///
/// When `clip` is `Some`, it points to a `width * height` alpha mask produced
/// by rasterizing a `<clipPath>`. Each output pixel's alpha is multiplied by
/// the corresponding mask value, effectively clipping the fill to the clip
/// region.
pub(crate) fn fill_path_into(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    path: &Path,
    fill: Color,
    rule: FillRule,
    clip: Option<&[u8]>,
) {
    if fill.3 == 0 || width == 0 || height == 0 {
        return;
    }
    let height_i = height as i64;

    let rings: Vec<Vec<(f32, f32)>> = path
        .subpaths()
        .into_iter()
        .filter(|ring| ring.len() >= 3)
        .collect();
    if rings.is_empty() {
        return;
    }

    let mut min_y = f32::INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for ring in &rings {
        for &(_, y) in ring {
            min_y = min_y.min(y);
            max_y = max_y.max(y);
        }
    }

    let row_start = min_y.max(0.0).floor() as i64;
    let row_end = (max_y.min(height as f32).ceil() as i64).clamp(0, height_i);

    for row in row_start..row_end {
        let row_offset = (row as usize) * (width as usize);
        let mut coverage = vec![0u16; width as usize];
        for sub in 0..AA_SUBSAMPLES {
            let yc = (row as f32) + (sub as f32 + 0.5) / AA_SUBSAMPLES as f32;
            for (prev_x, x) in inside_spans(&rings, yc, rule) {
                mark_columns(&mut coverage, prev_x, x);
            }
        }
        for (column, hits) in coverage.iter().enumerate() {
            if *hits == 0 {
                continue;
            }
            let covers = *hits as f32 / AA_SUBSAMPLES as f32;
            let mut alpha = (fill.3 as f32 * covers).round() as u8;
            if let Some(clip_mask) = clip {
                let clip_alpha = clip_mask[(row_offset + column) * 4 + 3] as f32 / 255.0;
                alpha = (alpha as f32 * clip_alpha).round() as u8;
            }
            blend_pixel(
                rgba,
                row_offset + column,
                Color(fill.0, fill.1, fill.2, alpha),
            );
        }
    }
}

/// Returns the scanline spans of `rings` at `yc` that are inside the shape per
/// `rule`, as `(prev_x, x)` intervals (half-open along y and x).
fn inside_spans(
    rings: &[Vec<(f32, f32)>],
    yc: f32,
    rule: FillRule,
) -> impl Iterator<Item = (f32, f32)> + '_ {
    let mut edges: Vec<(f32, f32)> = Vec::new();
    for ring in rings {
        let last = ring.len() - 1;
        for i in 0..ring.len() {
            let (x0, y0) = ring[i];
            let (x1, y1) = ring[if i == last { 0 } else { i + 1 }];
            let (lo, hi) = if y0 < y1 { (y0, y1) } else { (y1, y0) };
            // Half-open along y so each edge crosses exactly once per
            // scanline, and horizontal edges never cross.
            if yc < lo || yc >= hi {
                continue;
            }
            let t = (yc - y0) / (y1 - y0);
            let x = x0 + t * (x1 - x0);
            let direction = if y1 > y0 { 1.0 } else { -1.0 };
            edges.push((x, direction));
        }
    }
    edges.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(Ordering::Equal));

    Spans {
        edges,
        rule,
        prev_x: f32::NEG_INFINITY,
        winding: 0.0,
        parity: false,
    }
}

/// Lazily yields the inside intervals of the sorted edge list, carrying the
/// winding count (non-zero rule) or parity (even-odd rule) across the whole
/// edge list so overlapping rings accumulate correctly.
struct Spans {
    edges: Vec<(f32, f32)>,
    rule: FillRule,
    prev_x: f32,
    winding: f32,
    parity: bool,
}

impl Iterator for Spans {
    type Item = (f32, f32);

    fn next(&mut self) -> Option<(f32, f32)> {
        while let Some((x, direction)) = self.edges.first().copied() {
            self.edges.remove(0);
            let span = match self.rule {
                FillRule::NonZero => {
                    let span = if self.winding != 0.0 && x > self.prev_x {
                        Some((self.prev_x, x))
                    } else {
                        None
                    };
                    self.winding += direction;
                    span
                }
                FillRule::EvenOdd => {
                    let span = if self.parity && x > self.prev_x {
                        Some((self.prev_x, x))
                    } else {
                        None
                    };
                    self.parity = !self.parity;
                    span
                }
            };
            self.prev_x = x;
            if let Some(span) = span {
                return Some(span);
            }
        }
        None
    }
}

/// Ticks the pixel columns whose centers land inside the scanline span
/// `(prev_x, x)` in the supersample coverage tally.
fn mark_columns(coverage: &mut [u16], prev_x: f32, x: f32) {
    let width = coverage.len() as i64;
    let c0 = (((prev_x - 0.5).ceil().max(0.0)) as i64).min(width);
    let c1 = ((x - 0.5).ceil().max(0.0) as i64).min(width);
    for c in c0.max(0)..c1 {
        coverage[c as usize] += 1;
    }
}

/// Sources a straight-alpha color over `rgba[idx]` (the destination) using the
/// standard "over" compositing operator.
fn blend_pixel(rgba: &mut [u8], index: usize, src: Color) {
    let idx = index * 4;
    let sa = src.3 as f32 / 255.0;
    let da = rgba[idx + 3] as f32 / 255.0;
    let out_alpha = sa + da * (1.0 - sa);
    if out_alpha <= 0.0 {
        return;
    }
    let rgba_f32 = [
        src.0 as f32 / 255.0,
        src.1 as f32 / 255.0,
        src.2 as f32 / 255.0,
    ];
    for channel in 0..3 {
        let s = rgba_f32[channel];
        let d = rgba[idx + channel] as f32 / 255.0;
        let composited = (s * sa + d * da * (1.0 - sa)) / out_alpha;
        rgba[idx + channel] = (composited * 255.0).round() as u8;
    }
    rgba[idx + 3] = (out_alpha * 255.0).round() as u8;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rasterizes_fill_attribute_rectangle() {
        let result = rasterize(
            r##"<svg width="4" height="3"><rect x="0" y="0" width="4" height="3" fill="#ff0000"/></svg>"##,
            None,
        )
        .expect("rasterizes");
        assert_eq!((result.width, result.height), (4, 3));
        // Every pixel is solid red.
        assert!(
            result
                .rgba
                .as_chunks::<4>()
                .0
                .iter()
                .all(|p| *p == [255, 0, 0, 255])
        );
    }

    #[test]
    fn rasterizes_style_fill_with_transform_and_viewbox() {
        // A triangle in viewBox space, offset by the group's translate(2,2):
        // points land at (4,10), (20,7), (4,4).
        let result = rasterize(
            r##"<svg width="20" height="10" viewBox="0 0 20 10">
                <g transform="translate(2, 2)">
                  <path d="M 2 8 L 18 5 L 2 2 Z" style="fill:#00ff00"/>
                </g>
               </svg>"##,
            None,
        )
        .expect("rasterizes");
        assert_eq!((result.width, result.height), (20, 10));
        // The triangle is offset by translate(2,2): points land at
        // (4,10), (20,7), (4,4). Pixel (10,5) sits on the slanted right edge,
        // so anti-aliasing gives it partial coverage (191/255) rather than a
        // hard step; (5,5) is fully interior.
        let edge = result.rgba[(5 * 20 + 10) * 4..(5 * 20 + 10) * 4 + 4].to_vec();
        assert_eq!(edge, [0, 255, 0, 191]);
        let interior = result.rgba[(5 * 20 + 5) * 4..(5 * 20 + 5) * 4 + 4].to_vec();
        assert_eq!(interior, [0, 255, 0, 255]);
        assert_eq!(&result.rgba[0..4], &[0, 0, 0, 0]);
    }

    #[test]
    fn viewbox_meet_centers_letterboxed_content() {
        // viewBox 10x10 in a 20x10 viewport scales to fit and centers,
        // leaving the left and right 5px empty.
        let result = rasterize(
            r##"<svg width="20" height="10" viewBox="0 0 10 10"><rect x="0" y="0" width="10" height="10" fill="#ff0000"/></svg>"##,
            None,
        )
        .expect("rasterizes");
        assert_eq!(&result.rgba[0..4], &[0, 0, 0, 0]);
        assert_eq!(&result.rgba[40..44], &[255, 0, 0, 255]);
    }

    #[test]
    fn preserves_transparent_regions_outside_shapes() {
        let result = rasterize(
            r##"<svg width="3" height="3"><rect x="1" y="1" width="1" height="1" fill="#ffffff"/></svg>"##,
            None,
        )
        .expect("rasterizes");
        assert_eq!(&result.rgba[0..4], &[0, 0, 0, 0]);
        assert_eq!(&result.rgba[16..20], &[255, 255, 255, 255]);
    }

    #[test]
    fn non_svg_root_is_rejected() {
        assert!(rasterize("<html></html>", None).is_err());
        assert!(rasterize("<svg", None).is_err());
    }

    #[test]
    fn huge_intrinsic_viewport_is_clamped_or_rejected() {
        // A scientific-notation edge parses to `inf`; reject rather than
        // overflow the buffer size.
        assert!(rasterize(r#"<svg width="1e300" height="10"></svg>"#, None).is_err());

        // A finite but enormous viewport must not attempt a multi-gigabyte
        // allocation; it is either clamped within limits or rejected.
        if let Ok(result) = rasterize(r#"<svg width="100000" height="100000"></svg>"#, None) {
            assert!(result.width <= MAX_RASTER_DIMENSION);
            assert!(result.height <= MAX_RASTER_DIMENSION);
            assert!(u64::from(result.width) * u64::from(result.height) <= MAX_RASTER_PIXELS);
        }
    }
    #[test]
    fn deeply_nested_elements_are_rejected() {
        let mut svg = String::from("<svg width=\"10\" height=\"10\">");
        for _ in 0..(MAX_SVG_DEPTH + 8) {
            svg.push_str("<g>");
        }
        for _ in 0..(MAX_SVG_DEPTH + 8) {
            svg.push_str("</g>");
        }
        svg.push_str("</svg>");
        assert!(rasterize(&svg, None).is_err());
    }

    #[test]
    fn rectangle_bounds_are_axis_aligned_after_scale() {
        let result = rasterize(
            r##"<svg width="10" height="10"><rect x="2" y="1" width="3" height="2" fill="#0000ff"/></svg>"##,
            None,
        )
        .expect("rasterizes");
        let px = |x: usize, y: usize| &result.rgba[(y * 10 + x) * 4..(y * 10 + x) * 4 + 4];
        // Inside the rect: blue.
        assert_eq!(px(2, 1), &[0, 0, 255, 255]);
        // Outside: transparent.
        assert_eq!(px(1, 1), &[0, 0, 0, 0]);
        assert_eq!(px(5, 1), &[0, 0, 0, 0]);
        assert_eq!(px(2, 0), &[0, 0, 0, 0]);
    }

    #[test]
    fn even_odd_rule_punches_a_hole_between_overlapping_rings() {
        // One path, two overlapping square subpaths. Nonzero winding keeps the
        // overlap (winding 2) filled; even-odd leaves it empty.
        let rings = r##"<svg width="10" height="10">
            <path d="M1 1 L7 1 L7 7 L1 7 Z M3 3 L9 3 L9 9 L3 9 Z" fill="#ff0000"/>
        </svg>"##;
        let even_odd = rasterize(
            r##"<svg width="10" height="10">
                <path d="M1 1 L7 1 L7 7 L1 7 Z M3 3 L9 3 L9 9 L3 9 Z" fill="#ff0000" fill-rule="evenodd"/>
            </svg>"##,
            None,
        )
        .expect("rasterizes even-odd");
        let nonzero = rasterize(rings, None).expect("rasterizes nonzero");
        fn px(r: &RasterResult, x: usize, y: usize) -> &[u8] {
            &r.rgba[(y * 10 + x) * 4..(y * 10 + x) * 4 + 4]
        }
        // Overlap region (5,5): hole in even-odd, filled in nonzero.
        assert_eq!(px(&even_odd, 5, 5), &[0, 0, 0, 0]);
        assert_eq!(px(&nonzero, 5, 5), &[255, 0, 0, 255]);
        // Region inside exactly one ring (2,2): filled in both modes.
        assert_eq!(px(&even_odd, 2, 2), &[255, 0, 0, 255]);
        assert_eq!(px(&nonzero, 2, 2), &[255, 0, 0, 255]);
    }

    #[test]
    fn anti_aliases_pixels_straddling_a_horizontal_edge() {
        // A rectangle from y=0.5 to y=2.5 in a 3-row canvas: rows 0 and 2 are
        // half covered (2 of 4 sub-scanlines), row 1 is fully covered.
        let result = rasterize(
            r##"<svg width="2" height="3"><rect x="0" y="0.5" width="2" height="2" fill="#ff0000"/></svg>"##,
            None,
        )
        .expect("rasterizes");
        let px = |row: usize| result.rgba[row * 8..row * 8 + 4].to_vec();
        assert_eq!(px(0), [255, 0, 0, 128]);
        assert_eq!(px(1), [255, 0, 0, 255]);
        assert_eq!(px(2), [255, 0, 0, 128]);
    }

    #[test]
    fn opacity_attribute_multiplies_fill_alpha() {
        let result = rasterize(
            r##"<svg width="2" height="2"><rect x="0" y="0" width="2" height="2" fill="#ff0000" opacity="0.5"/></svg>"##,
            None,
        )
        .expect("rasterizes");
        assert_eq!(&result.rgba[0..4], &[255, 0, 0, 128]);
    }

    #[test]
    fn group_opacity_inherits_into_children() {
        let result = rasterize(
            r##"<svg width="2" height="2"><g opacity="0.5"><rect x="0" y="0" width="2" height="2" fill="#ff0000"/></g></svg>"##,
            None,
        )
        .expect("rasterizes");
        assert_eq!(&result.rgba[0..4], &[255, 0, 0, 128]);
    }

    #[test]
    fn fill_opacity_compounds_with_element_opacity() {
        let result = rasterize(
            r##"<svg width="2" height="2"><rect x="0" y="0" width="2" height="2" fill="#ff0000" opacity="0.5" fill-opacity="0.5"/></svg>"##,
            None,
        )
        .expect("rasterizes");
        // 0.5 * 0.5 * 255 = 63.75 → 64.
        assert_eq!(&result.rgba[0..4], &[255, 0, 0, 64]);
    }

    #[test]
    fn current_color_falls_back_to_black_for_standalone_documents() {
        let result = rasterize(
            r##"<svg width="2" height="2"><rect x="0" y="0" width="2" height="2" fill="currentColor"/></svg>"##,
            None,
        )
        .expect("rasterizes");
        assert_eq!(&result.rgba[0..4], &[0, 0, 0, 255]);
    }

    #[test]
    fn stroke_width_zero_and_stroke_none_suppress_the_line() {
        // `stroke-width:0` and `stroke:none` (the audio icon cases) must leave
        // the canvas untouched even when a fill paint exists.
        let width_zero = rasterize(
            r##"<svg width="3" height="3"><path d="M0 1.5 L3 1.5" stroke="#ff0000" stroke-width="0"/></svg>"##,
            None,
        )
        .expect("rasterizes");
        assert!(width_zero.rgba.chunks(4).all(|p| p[3] == 0));
        let none = rasterize(
            r##"<svg width="3" height="3"><path d="M0 1.5 L3 1.5" stroke="none" stroke-width="2"/></svg>"##,
            None,
        )
        .expect("rasterizes");
        assert!(none.rgba.chunks(4).all(|p| p[3] == 0));
        let no_declaration = rasterize(
            r##"<svg width="3" height="3"><path d="M0 1.5 L3 1.5"/></svg>"##,
            None,
        )
        .expect("rasterizes");
        assert!(no_declaration.rgba.chunks(4).all(|p| p[3] == 0));
    }

    #[test]
    fn stroke_rasterizes_as_an_antialiased_band_around_the_line() {
        let result = rasterize(
            r##"<svg width="6" height="4"><path d="M0 1.5 L6 1.5" stroke="#ff0000" stroke-width="2" fill="none"/></svg>"##,
            None,
        )
        .expect("rasterizes");
        let px = |x: usize, y: usize| &result.rgba[(y * 6 + x) * 4..(y * 6 + x) * 4 + 4];
        // Band spans y in [0.5, 2.5]: center row full, neighbors halves, the
        // adjacent row empty (same AA profile as a filled rectangle).
        assert_eq!(px(2, 1), &[255, 0, 0, 255]);
        assert_eq!(px(2, 0), &[255, 0, 0, 128]);
        assert_eq!(px(2, 2), &[255, 0, 0, 128]);
        assert_eq!(px(2, 3), &[0, 0, 0, 0]);
        // Butt caps stop at the endpoint; nothing fills the corner cells.
        assert_eq!(px(0, 3), &[0, 0, 0, 0]);
    }

    #[test]
    fn round_cap_bulges_past_the_endpoint_where_butt_does_not() {
        let round = rasterize(
            r##"<svg width="8" height="5"><path d="M0.5 2.5 L3.5 2.5" stroke="#ff0000" stroke-width="4" stroke-linecap="round" fill="none"/></svg>"##,
            None,
        )
        .expect("rasterizes round");
        let butt = rasterize(
            r##"<svg width="8" height="5"><path d="M0.5 2.5 L3.5 2.5" stroke="#ff0000" stroke-width="4" fill="none"/></svg>"##,
            None,
        )
        .expect("rasterizes butt");
        fn px_at(rgba: &[u8], width: usize, x: usize, y: usize) -> &[u8] {
            &rgba[(y * width + x) * 4..(y * width + x) * 4 + 4]
        }

        // Right of the end at x=3.5, the radius-2 cap circle reaches column 4
        // only for the round cap.
        assert_eq!(px_at(&round.rgba, 8, 4, 2), &[255, 0, 0, 255]);
        assert_eq!(px_at(&butt.rgba, 8, 4, 2), &[0, 0, 0, 0]);
        // Two widths further out no cap reaches.
        assert_eq!(px_at(&round.rgba, 8, 6, 2), &[0, 0, 0, 0]);
    }

    #[test]
    fn dasharray_splits_the_stroke_into_on_and_off_phases() {
        let result = rasterize(
            r##"<svg width="8" height="3"><path d="M0 1.5 L8 1.5" stroke="#ff0000" stroke-width="2" stroke-dasharray="3 3" fill="none"/></svg>"##,
            None,
        )
        .expect("rasterizes");
        let px = |x: usize, y: usize| &result.rgba[(y * 8 + x) * 4..(y * 8 + x) * 4 + 4];
        assert_eq!(px(1, 1), &[255, 0, 0, 255]);
        assert_eq!(px(4, 1), &[0, 0, 0, 0]);
        assert_eq!(px(6, 1), &[255, 0, 0, 255]);
    }

    #[test]
    fn stroke_parameters_inherit_through_a_group() {
        let result = rasterize(
            r##"<svg width="4" height="3"><g stroke="#00ff00" stroke-width="2"><path d="M0 1.5 L4 1.5" fill="none"/></g></svg>"##,
            None,
        )
        .expect("rasterizes");
        let px = |x: usize, y: usize| &result.rgba[(y * 4 + x) * 4..(y * 4 + x) * 4 + 4];
        assert_eq!(px(1, 1), &[0, 255, 0, 255]);
        assert_eq!(px(1, 0), &[0, 255, 0, 128]);
    }

    #[test]
    fn parse_len_handles_units_and_exponents() {
        assert_eq!(parse_len("10px"), Some(10.0));
        assert_eq!(parse_len(" 1.5e1em "), Some(15.0));
        assert_eq!(parse_len("-2e1"), Some(-20.0));
        assert_eq!(parse_len("100%"), Some(100.0));
        assert_eq!(parse_len("nope"), None);
    }

    #[test]
    fn raster_cache_hit_returns_cached_pixels_without_redecoding() {
        let svg =
            br##"<svg width="4" height="3"><rect width="4" height="3" fill="#ff0000"/></svg>"##;
        let before = RASTERIZE_CALLS.with(|c| c.load(std::sync::atomic::Ordering::Relaxed));
        let first = super::rasterize_from_bytes(svg, None).expect("rasterizes");
        let after_miss = RASTERIZE_CALLS.with(|c| c.load(std::sync::atomic::Ordering::Relaxed));
        let second = super::rasterize_from_bytes(svg, None).expect("rasterizes");
        let after_hit = RASTERIZE_CALLS.with(|c| c.load(std::sync::atomic::Ordering::Relaxed));
        assert_eq!(first, second);
        // The first call decodes; the cache hit must not decode again.
        assert_eq!(after_miss - before, 1);
        assert_eq!(after_hit - after_miss, 0);
        // A different target size is a different cache key and decodes again.
        let targeted = super::rasterize_from_bytes(svg, Some((8, 6))).expect("rasterizes");
        assert_eq!((targeted.width, targeted.height), (8, 6));
        let after_retarget = RASTERIZE_CALLS.with(|c| c.load(std::sync::atomic::Ordering::Relaxed));
        assert_eq!(after_retarget - after_hit, 1);
    }

    #[test]
    fn raster_limits_round_trip_and_device_memory_scaling() {
        let default = super::raster_limits();
        // Explicit limits are visible immediately on this thread.
        super::configure_raster_limits(super::RasterLimits {
            max_dimension: 100,
            max_pixels: 50,
        });
        assert_eq!(super::raster_limits().max_dimension, 100);
        assert_eq!(super::raster_limits().max_pixels, 50);
        // Low device memory reduces limits below the defaults.
        super::configure_raster_limits_for_device_memory(2 * 1024 * 1024 * 1024);
        let low = super::raster_limits();
        assert!(low.max_dimension <= default.max_dimension);
        assert!(low.max_pixels <= default.max_pixels);
        // Restore defaults.
        super::configure_raster_limits(default);
        assert_eq!(super::raster_limits(), default);
    }

    #[test]
    fn svg_to_draw_commands_emits_fill_commands() {
        let svg = br##"<svg width="4" height="3" viewBox="0 0 4 3"><rect width="4" height="3" fill="#ff0000"/></svg>"##;
        let markup = std::str::from_utf8(svg).unwrap();
        let commands = super::svg_to_draw_commands(markup, None).expect("converts");
        assert!(!commands.is_empty());
        // Every command produced for a solid rect is a GPU Fill.
        assert!(
            commands
                .iter()
                .all(|cmd| matches!(cmd, DrawCommand::Fill { .. }))
        );
        // The first fill path must be non-empty viewport-space geometry.
        let first_fill = match &commands[0] {
            DrawCommand::Fill { path, .. } => path.clone(),
            _ => panic!("expected Fill"),
        };
        assert!(!first_fill.commands().is_empty());
    }

    #[test]
    fn svg_to_draw_commands_handles_stroke() {
        let svg =
            br##"<svg width="4" height="4" viewBox="0 0 4 4"><rect width="4" height="4" fill="#000000" stroke="#ff0000" stroke-width="1"/></svg>"##;
        let markup = std::str::from_utf8(svg).unwrap();
        let commands = super::svg_to_draw_commands(markup, None).expect("converts");
        // A rect with fill + stroke emits two GPU Fills: one for the fill, one for the outline.
        assert_eq!(commands.len(), 2);
        assert!(
            commands
                .iter()
                .all(|cmd| matches!(cmd, DrawCommand::Fill { .. }))
        );
    }

    #[test]
    fn rasterize_many_matches_sequential() {
        let svg1 =
            br##"<svg width="2" height="2"><rect width="2" height="2" fill="#ff0000"/></svg>"##;
        let svg2 =
            br##"<svg width="3" height="3"><rect width="3" height="3" fill="#00ff00"/></svg>"##;
        let inputs = vec![(svg1.to_vec(), None), (svg2.to_vec(), None)];
        let parallel = super::rasterize_many(inputs);
        let sequential: Vec<_> = [(svg1.to_vec(), None), (svg2.to_vec(), None)]
            .into_iter()
            .map(|(svg, target)| super::rasterize_from_bytes(&svg, target))
            .collect();
        assert_eq!(parallel.len(), 2);
        for (p, s) in parallel.iter().zip(sequential.iter()) {
            assert_eq!(p.is_ok(), s.is_ok());
            if let (Ok(a), Ok(b)) = (p, s) {
                assert_eq!(a, b);
            }
        }
    }
}
