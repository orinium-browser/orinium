//! Layout geometry and computed-style snapshots handed to the JS runtime.
//!
//! The pure functions at the top read the laid-out tree and the live DOM
//! references and produce the maps consumed by `getBoundingClientRect`,
//! `offsetLeft/Top` and `getComputedStyle`. [`GeometryHub`] owns the snapshot
//! version state and runs the post-layout pipeline: publish geometry, judge
//! observers, then dispatch queued `scroll` events.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::{Rc, Weak};

use ui_layout::{Display, InnerDisplay, LayoutNode, OuterDisplay, Position};

use super::script::ScriptRuntime;
use crate::engine::html::HtmlNodeType;
use crate::engine::js::{JsLayoutMetrics, JsTask};
use crate::engine::layouter::types::{
    BackgroundOffset, BackgroundPositionAxis, Color, ContainerStyle, CursorKeyword, CursorStyle,
    FontStyle, InfoNode, NodeKind, ObjectFit, TextAlign, TextFlowStyle, TextStyle, Visibility,
    WhiteSpace,
};
use crate::engine::renderer_model::{StickyViewport, is_scrollport, sticky_offset};
use crate::engine::tree::TreeNode;

/// Hashes the scroll offsets of every laid-out node.
///
/// Scrolling moves boxes without rebuilding the layout tree, so the offsets are
/// part of the identity of the geometry snapshot handed to the JS runtime.
/// The walk allocates nothing and only reads offsets, so it is far cheaper than
/// the serialization it guards.
pub(super) fn layout_scroll_signature(info: &InfoNode) -> u64 {
    fn mix(hash: &mut u64, value: f32) {
        *hash = (*hash ^ u64::from(value.to_bits())).wrapping_mul(0x0000_0100_0000_01b3);
    }
    fn walk(info: &InfoNode, hash: &mut u64) {
        let (x, y) = info.kind.scroll_offsets();
        mix(hash, x);
        mix(hash, y);
        for child in &info.children {
            walk(child, hash);
        }
    }

    let mut hash = 0xcbf2_9ce4_8422_2325;
    walk(info, &mut hash);
    hash
}

/// Builds the geometry snapshot used by DOM measurement APIs from the same
/// layout boxes and scroll offsets consumed by painting and hit testing.
///
/// Sticky-position paint offsets are applied exactly like the renderer applies
/// them (same scrollport resolution), so `getBoundingClientRect()` agrees with
/// what is drawn.
pub(super) fn collect_js_layout_metrics(
    layout: &LayoutNode,
    info: &InfoNode,
    dom_refs: &[Weak<RefCell<TreeNode<HtmlNodeType>>>],
    js_dom_ids: &HashMap<usize, u64>,
    viewport: (f32, f32),
) -> HashMap<u64, JsLayoutMetrics> {
    let mut metrics = HashMap::new();
    let (scroll_x, scroll_y) = info.kind.scroll_offsets();
    let root_viewport = StickyViewport {
        top_left: (-scroll_x, scroll_y),
        size: viewport,
    };
    let containing = layout
        .layout_box
        .iter()
        .next()
        .map_or((0.0, 0.0), |b| (b.content_box.width, b.content_box.height));
    collect_js_layout_metrics_inner(
        layout,
        info,
        dom_refs,
        js_dom_ids,
        (0.0, 0.0),
        (0.0, 0.0),
        (0.0, 0.0),
        true,
        root_viewport,
        containing,
        viewport,
        &mut metrics,
    );
    metrics
}

#[allow(clippy::too_many_arguments)]
fn collect_js_layout_metrics_inner(
    layout: &LayoutNode,
    info: &InfoNode,
    dom_refs: &[Weak<RefCell<TreeNode<HtmlNodeType>>>],
    js_dom_ids: &HashMap<usize, u64>,
    parent_content_origin: (f32, f32),
    inherited_scroll: (f32, f32),
    offset_parent_padding_origin: (f32, f32),
    is_root: bool,
    sticky_viewport: StickyViewport,
    containing: (f32, f32),
    viewport_size: (f32, f32),
    metrics: &mut HashMap<u64, JsLayoutMetrics>,
) {
    let is_fixed = layout.style().position.kind == ui_layout::Position::Fixed;
    let effective_scroll = if is_fixed {
        (0.0, 0.0)
    } else {
        inherited_scroll
    };
    let own_scroll = info.kind.scroll_offsets();
    let child_scroll = if is_fixed {
        own_scroll
    } else {
        (
            inherited_scroll.0 + own_scroll.0,
            inherited_scroll.1 + own_scroll.1,
        )
    };

    // Shift sticky boxes so each specified inset stays within the visible area
    // of the nearest scrollport, matching the renderer's paint offset. Fixed
    // boxes are positioned relative to the viewport and never stick.
    let is_sticky = layout.style().position.kind == ui_layout::Position::Sticky;
    let sticky_push = if is_sticky && !is_fixed {
        layout
            .layout_box
            .iter()
            .next()
            .and_then(|bm| {
                bm.sticky_edges
                    .map(|edges| sticky_offset(&edges, &bm.border_box, sticky_viewport, containing))
            })
            .unwrap_or((0.0, 0.0))
    } else {
        (0.0, 0.0)
    };

    let boxes: Vec<_> = layout.layout_box.iter().collect();
    if let Some(first) = boxes.first() {
        let mut page_left = parent_content_origin.0 + first.border_box.x + sticky_push.0;
        let mut page_top = parent_content_origin.1 + first.border_box.y + sticky_push.1;
        let mut page_right = page_left + first.border_box.width;
        let mut page_bottom = page_top + first.border_box.height;
        for model in boxes.iter().skip(1) {
            let left = parent_content_origin.0 + model.border_box.x + sticky_push.0;
            let top = parent_content_origin.1 + model.border_box.y + sticky_push.1;
            page_left = page_left.min(left);
            page_top = page_top.min(top);
            page_right = page_right.max(left + model.border_box.width);
            page_bottom = page_bottom.max(top + model.border_box.height);
        }

        if let Some(node) = info
            .dom_id
            .and_then(|id| dom_refs.get(id as usize))
            .and_then(Weak::upgrade)
        {
            let node_key = Rc::as_ptr(&node) as usize;
            if let Some(dom_id) = js_dom_ids.get(&node_key).copied() {
                // `offsetLeft/Top` are relative to the offsetParent padding edge.
                // The offsetParent is the nearest positioned ancestor, or the
                // root (initial containing block) when none exists. `fixed`
                // elements use the viewport as their reference.
                let (offset_origin_x, offset_origin_y) = if is_fixed {
                    (0.0, 0.0)
                } else {
                    offset_parent_padding_origin
                };
                metrics.insert(
                    dom_id,
                    JsLayoutMetrics {
                        offset_left: (page_left - offset_origin_x) as f64,
                        offset_top: (page_top - offset_origin_y) as f64,
                        offset_width: (page_right - page_left) as f64,
                        offset_height: (page_bottom - page_top) as f64,
                        client_width: first.padding_box.width as f64,
                        client_height: first.padding_box.height as f64,
                        rect_left: (page_left - effective_scroll.0) as f64,
                        rect_top: (page_top - effective_scroll.1) as f64,
                        rect_width: (page_right - page_left) as f64,
                        rect_height: (page_bottom - page_top) as f64,
                    },
                );
            }
        }

        // Sticky viewport state for this subtree, rebased into each child's
        // parent-content space exactly as the renderer does: a node that
        // scrolls its own content (or the root) becomes the scrollport for its
        // descendants; otherwise the inherited visible region shifts by the
        // node's content-box offset.
        let child_viewport = if is_root || is_scrollport(&info.kind) {
            let bm = layout.layout_box.iter().next();
            StickyViewport {
                top_left: bm.as_ref().map_or((0.0, 0.0), |b| {
                    (
                        b.padding_box.x - b.content_box.x - own_scroll.0,
                        b.padding_box.y - b.content_box.y + own_scroll.1,
                    )
                }),
                size: if is_root {
                    viewport_size
                } else {
                    bm.map_or(viewport_size, |b| {
                        (b.padding_box.width, b.padding_box.height)
                    })
                },
            }
        } else {
            let bm = layout.layout_box.iter().next();
            StickyViewport {
                top_left: bm.map_or(sticky_viewport.top_left, |b| {
                    (
                        sticky_viewport.top_left.0 - b.content_box.x,
                        sticky_viewport.top_left.1 - b.content_box.y,
                    )
                }),
                size: sticky_viewport.size,
            }
        };
        let child_containing = layout
            .layout_box
            .iter()
            .next()
            .map_or(containing, |b| (b.content_box.width, b.content_box.height));
        let child_origin = (
            parent_content_origin.0 + first.content_box.x + sticky_push.0,
            parent_content_origin.1 + first.content_box.y + sticky_push.1,
        );
        // Positioned elements (and the root) form the offsetParent for static
        // descendants; their padding edge is the reference for offsetLeft/Top.
        let is_positioned = !matches!(layout.style().position.kind, ui_layout::Position::Static);
        let child_offset_parent_padding_origin = if is_root || is_positioned {
            (
                parent_content_origin.0 + first.padding_box.x + sticky_push.0,
                parent_content_origin.1 + first.padding_box.y + sticky_push.1,
            )
        } else {
            offset_parent_padding_origin
        };
        for (child_layout, child_info) in layout.children.iter().zip(&info.children) {
            if let Some(child_layout) = child_layout.node() {
                collect_js_layout_metrics_inner(
                    child_layout,
                    child_info,
                    dom_refs,
                    js_dom_ids,
                    child_origin,
                    child_scroll,
                    child_offset_parent_padding_origin,
                    false,
                    child_viewport,
                    child_containing,
                    viewport_size,
                    metrics,
                );
            }
        }
    }
}

/// Serializes each laid-out node's computed CSS values (resolved cascade
/// result plus box geometry) for `getComputedStyle`, keyed by stable
/// JS-facing DOM id.
pub(super) fn collect_js_computed_styles(
    layout: &LayoutNode,
    info: &InfoNode,
    dom_refs: &[Weak<RefCell<TreeNode<HtmlNodeType>>>],
    js_dom_ids: &HashMap<usize, u64>,
) -> HashMap<u64, Vec<(String, String)>> {
    let mut computed = HashMap::new();
    collect_js_computed_styles_inner(layout, info, dom_refs, js_dom_ids, &mut computed);
    computed
}

fn collect_js_computed_styles_inner(
    layout: &LayoutNode,
    info: &InfoNode,
    dom_refs: &[Weak<RefCell<TreeNode<HtmlNodeType>>>],
    js_dom_ids: &HashMap<usize, u64>,
    computed: &mut HashMap<u64, Vec<(String, String)>>,
) {
    if layout.layout_box.is_empty() {
        return;
    }

    if let Some(node) = info
        .dom_id
        .and_then(|id| dom_refs.get(id as usize))
        .and_then(Weak::upgrade)
    {
        let node_key = Rc::as_ptr(&node) as usize;
        if let Some(dom_id) = js_dom_ids.get(&node_key).copied() {
            let declarations = computed_style_declarations(layout, info);
            if !declarations.is_empty() {
                computed.insert(dom_id, declarations);
            }
        }
    }

    for (child_layout, child_info) in layout.children.iter().zip(&info.children) {
        if let Some(child_layout) = child_layout.node() {
            collect_js_computed_styles_inner(
                child_layout,
                child_info,
                dom_refs,
                js_dom_ids,
                computed,
            );
        }
    }
}

/// Computes the `name: value` pair set for one laid-out node, merging the
/// layout-level (`ui_layout::Style`), appearance (`ContainerStyle`) and text
/// style results of the cascade into CSS property strings.
pub(super) fn computed_style_declarations(
    layout: &LayoutNode,
    info: &InfoNode,
) -> Vec<(String, String)> {
    let mut declarations: Vec<(String, String)> = Vec::new();

    let layout_style = &layout.style();
    declarations.push(("display".into(), css_display(layout_style.display)));
    declarations.push(("position".into(), css_position(layout_style.position.kind)));
    if let Some(box_model) = layout.layout_box.iter().next() {
        declarations.push(("width".into(), css_px(box_model.content_box.width)));
        declarations.push(("height".into(), css_px(box_model.content_box.height)));
    }

    match &info.kind {
        NodeKind::Container { style, .. }
        | NodeKind::Custom { style, .. }
        | NodeKind::Svg { style, .. } => {
            push_container_computed(&mut declarations, style);
        }
        _ => {}
    }

    // Text-rendering values live on text nodes and custom elements.
    let text_style = match &info.kind {
        NodeKind::Text {
            style, flow_style, ..
        } => Some((style, flow_style)),
        NodeKind::Custom {
            text_style,
            text_flow_style,
            ..
        } => Some((text_style, text_flow_style)),
        _ => None,
    };
    if let Some((text_style, flow_style)) = text_style {
        push_text_computed(&mut declarations, text_style, flow_style);
    }

    // Overflow flags are the layout's scroll-ability record; they cannot
    // distinguish `hidden` from `scroll`, so report boolean width.
    let overflow_x = container_overflow(&info.kind, true);
    let overflow_y = container_overflow(&info.kind, false);
    declarations.push(("overflow-x".into(), overflow_x));
    declarations.push(("overflow-y".into(), overflow_y));

    declarations
}

fn container_overflow(info: &NodeKind, horizontal: bool) -> String {
    let scrollable = match info {
        NodeKind::Container {
            scroll_x, scroll_y, ..
        }
        | NodeKind::Custom {
            scroll_x, scroll_y, ..
        }
        | NodeKind::Svg {
            scroll_x, scroll_y, ..
        } => {
            if horizontal {
                *scroll_x
            } else {
                *scroll_y
            }
        }
        _ => false,
    };
    if scrollable {
        "auto".to_string()
    } else {
        "visible".to_string()
    }
}

fn push_container_computed(declarations: &mut Vec<(String, String)>, style: &ContainerStyle) {
    let ratio = style.aspect_ratio.map_or_else(
        || "auto".to_owned(),
        |r| {
            let prefix = if r.auto { "auto " } else { "" };
            format!("{prefix}{} / {}", r.numerator, r.denominator)
        },
    );
    declarations.push(("aspect-ratio".into(), ratio));
    let fit = match style.object_fit {
        ObjectFit::Fill => "fill",
        ObjectFit::Contain => "contain",
        ObjectFit::Cover => "cover",
        ObjectFit::None => "none",
        ObjectFit::ScaleDown => "scale-down",
    };
    declarations.push(("object-fit".into(), fit.into()));
    let position = style.object_position;
    declarations.push((
        "object-position".into(),
        format!(
            "{} {}",
            css_object_axis(position.x),
            css_object_axis(position.y)
        ),
    ));
    declarations.push(("opacity".into(), css_opacity(style.opacity)));
    declarations.push(("visibility".into(), css_visibility(style.visibility)));
    declarations.push((
        "z-index".into(),
        style
            .z_index
            .map(|z| z.to_string())
            .unwrap_or_else(|| "auto".to_string()),
    ));
    declarations.push(("cursor".into(), css_cursor(style.cursor.clone())));
    declarations.push(("text-align".into(), css_text_align(style.text_align)));
    if !style.anchor.anchors.is_empty() {
        declarations.push(("anchor-name".into(), style.anchor.anchors.join(", ")));
    }
    if let Some(ref name) = style.anchor.position_anchor {
        declarations.push(("position-anchor".into(), name.clone()));
    }
    if let Some(color) = style.background.color
        && color.3 > 0
    {
        declarations.push(("background-color".into(), css_color(&color)));
    }
}

fn css_object_axis(axis: BackgroundPositionAxis) -> String {
    let (base, sign, offset) = match axis {
        BackgroundPositionAxis::Start(offset)
        | BackgroundPositionAxis::StartFromPositioningArea(offset) => (0.0, 1.0, offset),
        BackgroundPositionAxis::Center => (50.0, 1.0, BackgroundOffset::Zero),
        BackgroundPositionAxis::End(offset) => (100.0, -1.0, offset),
    };
    let (fraction, px) = match offset {
        BackgroundOffset::Zero => (0.0, 0.0),
        BackgroundOffset::Percent(f) => (f, 0.0),
        BackgroundOffset::Length(px) => (0.0, px),
        BackgroundOffset::Calc { fraction, px } => (fraction, px),
    };
    let percent = base + sign * fraction * 100.0;
    let px = sign * px;
    if px == 0.0 {
        format!("{percent}%")
    } else if percent == 0.0 {
        css_px(px)
    } else {
        let op = if px < 0.0 { "-" } else { "+" };
        format!("calc({percent}% {op} {}px)", px.abs())
    }
}

fn push_text_computed(
    declarations: &mut Vec<(String, String)>,
    style: &TextStyle,
    flow_style: &TextFlowStyle,
) {
    declarations.push(("color".into(), css_color(&style.color)));
    declarations.push(("font-size".into(), css_px(flow_style.font_size)));
    declarations.push(("font-weight".into(), style.font_weight.0.to_string()));
    declarations.push(("font-style".into(), css_font_style(style.font_style)));
    declarations.push(("text-align".into(), css_text_align(flow_style.text_align)));
    declarations.push((
        "white-space".into(),
        css_white_space(flow_style.white_space),
    ));
    if !style.font_families.is_empty() {
        declarations.push(("font-family".into(), style.font_families.join(", ")));
    }
    let line_height = match flow_style.line_height {
        crate::engine::layouter::types::LineHeight::Normal => "normal".to_string(),
        crate::engine::layouter::types::LineHeight::Number(n) => n.to_string(),
        crate::engine::layouter::types::LineHeight::Px(px) => css_px(px),
    };
    declarations.push(("line-height".into(), line_height));
}

fn css_display(display: Display) -> String {
    match display {
        Display::None => "none".to_string(),
        Display::Contents => "contents".to_string(),
        Display::OutsideInner { outer, inner } => match (outer, inner) {
            (OuterDisplay::Block, InnerDisplay::Flex) => "flex".to_string(),
            (OuterDisplay::Inline, InnerDisplay::Flex) => "inline-flex".to_string(),
            (OuterDisplay::Block, InnerDisplay::Grid) => "grid".to_string(),
            (OuterDisplay::Inline, InnerDisplay::Grid) => "inline-grid".to_string(),
            (OuterDisplay::Block, InnerDisplay::FlowRoot) => "flow-root".to_string(),
            (OuterDisplay::Inline, InnerDisplay::FlowRoot) => "inline-block".to_string(),
            (_, InnerDisplay::Flow) => match outer {
                OuterDisplay::Inline => "inline".to_string(),
                OuterDisplay::Block => "block".to_string(),
            },
        },
    }
}

fn css_position(position: Position) -> String {
    match position {
        Position::Static => "static".to_string(),
        Position::Relative => "relative".to_string(),
        Position::Absolute => "absolute".to_string(),
        Position::Fixed => "fixed".to_string(),
        Position::Sticky => "sticky".to_string(),
    }
}

fn css_opacity(opacity: f32) -> String {
    format!("{opacity}")
}

fn css_visibility(visibility: Visibility) -> String {
    match visibility {
        Visibility::Visible => "visible".to_string(),
        Visibility::Hidden => "hidden".to_string(),
        Visibility::Collapse => "collapse".to_string(),
    }
}

fn css_cursor(cursor: CursorStyle) -> String {
    match cursor {
        CursorStyle::Keyword(kw) => match kw {
            CursorKeyword::Auto => "auto".to_string(),
            CursorKeyword::Default => "default".to_string(),
            CursorKeyword::None => "none".to_string(),
            CursorKeyword::Pointer => "pointer".to_string(),
            CursorKeyword::Text => "text".to_string(),
            CursorKeyword::Move => "move".to_string(),
            CursorKeyword::NotAllowed => "not-allowed".to_string(),
            CursorKeyword::Wait => "wait".to_string(),
            CursorKeyword::Crosshair => "crosshair".to_string(),
            CursorKeyword::Grab => "grab".to_string(),
            CursorKeyword::Grabbing => "grabbing".to_string(),
        },
        CursorStyle::Custom { images, .. } => {
            if let Some(img) = images.first() {
                format!("url(\"{}\")", img.source)
            } else {
                "auto".to_string()
            }
        }
    }
}

fn css_text_align(align: TextAlign) -> String {
    match align {
        TextAlign::Left => "left".to_string(),
        TextAlign::Center => "center".to_string(),
        TextAlign::Right => "right".to_string(),
    }
}

fn css_white_space(white_space: WhiteSpace) -> String {
    match white_space {
        WhiteSpace::Normal => "normal".to_string(),
        WhiteSpace::Nowrap => "nowrap".to_string(),
        WhiteSpace::Pre => "pre".to_string(),
        WhiteSpace::PreWrap => "pre-wrap".to_string(),
        WhiteSpace::PreLine => "pre-line".to_string(),
        WhiteSpace::BreakSpaces => "break-spaces".to_string(),
    }
}

fn css_font_style(font_style: FontStyle) -> String {
    match font_style {
        FontStyle::Normal => "normal".to_string(),
        FontStyle::Italic => "italic".to_string(),
        FontStyle::Oblique => "oblique".to_string(),
    }
}

fn css_color(color: &Color) -> String {
    if color.3 == 255 {
        format!("#{:02x}{:02x}{:02x}", color.0, color.1, color.2)
    } else {
        format!("rgba({}, {}, {}, {})", color.0, color.1, color.2, color.3)
    }
}

fn css_px(value: f32) -> String {
    format!("{value}px")
}

/// Maximum number of automatic post-layout hook cycles for one external
/// input.
///
/// A page whose observers or scroll handlers keep changing the DOM would
/// otherwise rebuild layout forever. Once the budget is spent the pipeline
/// stops publishing geometry until the next external input resets it.
pub(crate) const MAX_POST_LAYOUT_PASSES: usize = 8;

/// Owns the geometry snapshot the JS runtime already holds and the post-layout
/// pipeline state.
///
/// The pipeline always runs in this order:
/// 1. publish layout metrics and computed styles (`SetLayoutMetrics`, which
///    also judges `IntersectionObserver` on the JS thread),
/// 2. dispatch queued `scroll` events so handlers read the fresh geometry.
#[derive(Debug)]
pub(super) struct GeometryHub {
    /// `(layout generation, viewport bits, scroll signature)` of the geometry
    /// the JS runtime already holds for `getBoundingClientRect` and friends.
    pub(super) layout_metrics_key: Option<(u64, (u32, u32), u64)>,
    /// Layout generation whose computed styles the JS runtime already holds.
    pub(super) computed_styles_layout_version: Option<u64>,
    /// Snapshot node ids that scrolled and await a `scroll` event. Events wait
    /// until the updated geometry has been published.
    pending_scroll_events: Vec<u32>,
    /// Versions of `SetLayoutMetrics` and `Scroll` tasks sent to the JS thread.
    /// A DOM snapshot returned by one of these tasks came from a post-layout
    /// hook (normally an `IntersectionObserver` callback or scroll handler).
    post_layout_tasks: HashSet<u64>,
    /// Versions of `SetLayoutMetrics` tasks still in flight. Queued scroll
    /// events wait for these so handlers never read superseded geometry.
    pending_publish_tasks: HashSet<u64>,
    /// A committed DOM change has requested layout and its result has not been
    /// applied yet. Scroll events also wait for this relayout to be published.
    pending_dom_relayout: bool,
    /// Remaining automatic hook cycles for the current external input.
    post_layout_budget: usize,
}

impl Default for GeometryHub {
    fn default() -> Self {
        Self {
            layout_metrics_key: None,
            computed_styles_layout_version: None,
            pending_scroll_events: Vec::new(),
            post_layout_tasks: HashSet::new(),
            pending_publish_tasks: HashSet::new(),
            pending_dom_relayout: false,
            post_layout_budget: MAX_POST_LAYOUT_PASSES,
        }
    }
}

impl GeometryHub {
    /// Clears all snapshot state (navigation or a fresh JS runtime).
    pub(super) fn reset(&mut self) {
        self.layout_metrics_key = None;
        self.computed_styles_layout_version = None;
        self.pending_scroll_events.clear();
        self.post_layout_tasks.clear();
        self.pending_publish_tasks.clear();
        self.pending_dom_relayout = false;
        self.post_layout_budget = MAX_POST_LAYOUT_PASSES;
    }

    /// Resets the automatic re-pass budget. Call for new external input such
    /// as a user scroll, a viewport resize, or a DOM-changing task result.
    pub(super) fn reset_budget(&mut self) {
        self.post_layout_budget = MAX_POST_LAYOUT_PASSES;
    }

    /// Queues a `scroll` event for the scrollable snapshot node `dom_id`.
    /// The event stays here until the post-layout pipeline dispatches it.
    pub(super) fn queue_scroll_event(&mut self, dom_id: u32) {
        self.pending_scroll_events.push(dom_id);
    }

    pub(super) fn has_pending_scroll_events(&self) -> bool {
        !self.pending_scroll_events.is_empty()
    }

    /// True when queued scroll events can be delivered without exposing stale
    /// or mid-update geometry to their handlers.
    pub(super) fn can_dispatch_scroll_events(&self) -> bool {
        !self.pending_scroll_events.is_empty()
            && self.pending_publish_tasks.is_empty()
            && !self.pending_dom_relayout
    }

    /// Records that a DOM snapshot was committed and a fresh layout requested.
    pub(super) fn note_dom_commit(&mut self) {
        self.pending_dom_relayout = true;
    }

    /// Records that the layout requested after a DOM commit was applied.
    pub(super) fn finish_dom_relayout(&mut self) {
        self.pending_dom_relayout = false;
    }

    /// Publishes the current layout geometry and computed styles to the JS
    /// runtime when either changed since the last publish.
    ///
    /// The JS task applies the snapshot and, while the re-pass budget remains,
    /// judges intersection observers before the runtime settles their
    /// callbacks. Once the budget is spent the final snapshot is still sent,
    /// with observer evaluation disabled, so JS measurements stay current.
    /// Returns the task version when a `SetLayoutMetrics` task was sent.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn publish(
        &mut self,
        layout: &LayoutNode,
        info: &InfoNode,
        dom_refs: &[Weak<RefCell<TreeNode<HtmlNodeType>>>],
        viewport: (f32, f32),
        layout_version: u64,
        script: &mut ScriptRuntime,
    ) -> Option<u64> {
        if !script.has_runtime() {
            return None;
        }
        // Serializing every laid-out node for `getBoundingClientRect` and
        // `getComputedStyle` costs time proportional to the document size — on
        // a heavy page it dominates the frame — and only a scripted page can
        // observe the result. Send only the half that actually changed.
        let metrics_key = (
            layout_version,
            (viewport.0.to_bits(), viewport.1.to_bits()),
            layout_scroll_signature(info),
        );
        let metrics_stale = self.layout_metrics_key != Some(metrics_key);
        let styles_stale = self.computed_styles_layout_version != Some(layout_version);
        if !metrics_stale && !styles_stale {
            return None;
        }

        let (layout_metrics, computed_styles) = {
            let js_dom_ids = script.dom_ids();
            let layout_metrics = metrics_stale
                .then(|| collect_js_layout_metrics(layout, info, dom_refs, js_dom_ids, viewport));
            let computed_styles = styles_stale
                .then(|| collect_js_computed_styles(layout, info, dom_refs, js_dom_ids));
            (layout_metrics, computed_styles)
        };
        let evaluate_observers = self.post_layout_budget > 0;
        let version = script.send_versioned(JsTask::SetLayoutMetrics {
            metrics: layout_metrics,
            computed_styles,
            evaluate_observers,
        })?;
        self.post_layout_tasks.insert(version);
        self.pending_publish_tasks.insert(version);
        if metrics_stale {
            self.layout_metrics_key = Some(metrics_key);
        }
        if styles_stale {
            self.computed_styles_layout_version = Some(layout_version);
        }
        Some(version)
    }

    /// Sends queued `scroll` events after the geometry publish, preserving
    /// their order. Returns how many events were sent.
    pub(super) fn dispatch_scroll_events(
        &mut self,
        dom_refs: &[Weak<RefCell<TreeNode<HtmlNodeType>>>],
        script: &mut ScriptRuntime,
    ) -> usize {
        let events = std::mem::take(&mut self.pending_scroll_events);
        let mut sent = 0;
        for dom_id in events {
            let Some(js_dom_id) = script.js_dom_id_for_snapshot(dom_refs, dom_id) else {
                continue;
            };
            let Some(version) = script.send_versioned(JsTask::Scroll { dom_id: js_dom_id }) else {
                continue;
            };
            self.post_layout_tasks.insert(version);
            sent += 1;
        }
        sent
    }

    /// Records that the JS task result with `version` was applied. Returns
    /// whether it belonged to a post-layout publish or scroll event.
    pub(super) fn finish_task(&mut self, version: u64) -> bool {
        self.pending_publish_tasks.remove(&version);
        self.post_layout_tasks.remove(&version)
    }

    /// Spends one automatic re-pass after a post-layout hook changed the DOM.
    pub(super) fn consume_post_layout_budget(&mut self) {
        self.post_layout_budget = self.post_layout_budget.saturating_sub(1);
    }
}
