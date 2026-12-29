//! Generation of [`DrawCommand`]s from the layout tree (box models, borders,
//! backgrounds and text).

use ui_layout::{
    BoxModel, EdgeOption, InnerDisplay, LayoutChild, LayoutNode, OuterDisplay, Position, Rect,
};

use crate::engine::layouter::text_layouter::TextFlowLayouter;
use crate::engine::layouter::types::{
    Background, BackgroundAttachment, BackgroundClip, BackgroundDimension, BackgroundImage,
    BackgroundOrigin, BackgroundPositionAxis, BackgroundRepeatAxis, BackgroundSize, BorderRadius,
    BorderStyle, ClipPath, Color, ContainerStyle, CornerRadius, InfoNode, NodeKind, ObjectFit,
    TextDecoration, TextFlowStyle, TextStyle, Visibility,
};
use crate::engine::renderer_model::draw_command::{Brush, DrawCommand, FillRule, Paint};
use crate::engine::renderer_model::geom::AffineTransform;
use crate::engine::renderer_model::paint_trace::{self as trace, PaintEvent, PaintInk};
use crate::engine::renderer_model::path::{
    Path, Stroke, StrokeCap, StrokeJoin, append_quarter_ellipse, clamp_radii, ellipse_path,
    offset_path, polygon_path, rect_path, rounded_rect_path, stroke_path,
};
use crate::engine::svg::emit_commands;
use crate::engine::ui::ContentSize;

mod background;
mod border;
mod clip;
mod painting;
#[cfg(test)]
mod tests;
mod walk;

use self::background::*;
use self::border::*;
use self::clip::*;
use self::painting::*;

/// Per-box-model push state for balanced pop generation.
#[derive(Default, Clone, Copy)]
struct BoxPushState {
    border: bool,
    /// Whether the element's CSS `transform` was pushed.
    transform: bool,
    clip_path: bool,
    overflow_clip: bool,
    content: bool,
    scroll: bool,
    /// The pushed clip-path resolves to an empty (zero-area) region, so nothing
    /// in the subtree is visible and its painting can be skipped entirely.
    cull: bool,
}
/// Push states of one node's box models.
///
/// Block boxes have exactly one box model, so the common case is kept inline;
/// only inline containers (one box model per line box) spill into a `Vec`. This
/// keeps command generation allocation-free per visited node, which dominates
/// the traversal once offscreen painting is culled.
#[derive(Default)]
struct BoxStates {
    first: Option<BoxPushState>,
    rest: Vec<BoxPushState>,
}
impl BoxStates {
    fn push(&mut self, state: BoxPushState) {
        if self.first.is_none() {
            self.first = Some(state);
        } else {
            self.rest.push(state);
        }
    }

    fn iter(&self) -> impl DoubleEndedIterator<Item = &BoxPushState> {
        self.first.iter().chain(self.rest.iter())
    }
}

// --------------------------------
// Helpers
// --------------------------------
fn push_transform(cmd_buf: &mut Vec<DrawCommand>, dx: f32, dy: f32) -> bool {
    if dx != 0.0 || dy != 0.0 {
        cmd_buf.push(DrawCommand::PushTransform {
            transform: AffineTransform::translate(dx, dy),
        });
        true
    } else {
        false
    }
}
/// Visible region that emitted draw commands must intersect to be seen,
/// expressed in the same coordinate space as those commands.
///
/// Culling is what keeps scrolling a long feed cheap: the laid-out boxes of
/// offscreen cards are still traversed (cheap), but they emit no paths, text or
/// style clones (the expensive part). `None` disables culling for the subtree,
/// because transformed, fixed and sticky boxes can paint away from their
/// laid-out position.
#[derive(Clone, Copy)]
struct PaintWindow {
    x: f32,
    y: f32,
    width: f32,
    height: f32,
}
impl PaintWindow {
    fn translated(self, dx: f32, dy: f32) -> Self {
        Self {
            x: self.x + dx,
            y: self.y + dy,
            ..self
        }
    }

    /// Clips this window to a rectangle given in the current space.
    fn intersected(self, x: f32, y: f32, width: f32, height: f32) -> Self {
        let left = self.x.max(x);
        let top = self.y.max(y);
        let right = (self.x + self.width).min(x + width);
        let bottom = (self.y + self.height).min(y + height);
        Self {
            x: left,
            y: top,
            width: (right - left).max(0.0),
            height: (bottom - top).max(0.0),
        }
    }

    fn intersects(self, x: f32, y: f32, width: f32, height: f32) -> bool {
        x < self.x + self.width
            && self.x < x + width
            && y < self.y + self.height
            && self.y < y + height
    }
}
/// Whether a border box lies at least partly inside the culling window.
///
/// An inline element owns one box per line box, so this is decided per box
/// model: a wrapped inline can have its first line offscreen and a later one
/// visible.
fn box_in_window(paint_window: Option<PaintWindow>, rect: &ui_layout::Rect) -> bool {
    match paint_window {
        Some(window) => window.intersects(rect.x, rect.y, rect.width, rect.height),
        None => true,
    }
}
/// State of the nearest scrollport, used to resolve `position: sticky` offsets.
///
/// All coordinates are expressed in the current node's parent-content space
/// (the same space its `border_box` coordinates live in).
#[derive(Default, Clone, Copy)]
pub struct StickyViewport {
    /// Top-left corner of the scrollport's visible region, scroll offset already
    /// applied. The renderer's scroll transform is `translate(scroll_x,
    /// -scroll_y)`, so in the scrollport's content space this is
    /// `(padding.left - scroll_x, padding.top + scroll_y)`; the value is rebased
    /// into each descendant's content space.
    pub top_left: (f32, f32),
    /// Visible (padding-box) size of the nearest scrollport.
    pub size: (f32, f32),
}
/// Whether the node scrolls its own content and thus establishes a scrollport
/// for its subtree. The document root always does, because the UI layer scrolls
/// it directly without necessarily setting its scroll flags.
pub fn is_scrollport(kind: &NodeKind) -> bool {
    match kind {
        NodeKind::Container {
            scroll_x, scroll_y, ..
        }
        | NodeKind::Custom {
            scroll_x, scroll_y, ..
        }
        | NodeKind::Svg {
            scroll_x, scroll_y, ..
        } => *scroll_x || *scroll_y,
        _ => false,
    }
}
/// Compute the sticky translate for a box relative to its nearest scrollport.
///
/// `box_rect` is the sticky box's border box (its natural position, in
/// parent-content space) and `containing` is the parent content-box size — the
/// containing block the box may not leave. Per CSS-POSITION-3 §3.4 the box is
/// shifted inward just enough to keep each specified edge inside the
/// scrollport's "sticky view rectangle" (the visible region, whose top-left is
/// `viewport.top_left`), while staying within the containing block.
pub fn sticky_offset(
    edges: &EdgeOption,
    box_rect: &Rect,
    viewport: StickyViewport,
    containing: (f32, f32),
) -> (f32, f32) {
    let x = box_rect.x;
    let y = box_rect.y;
    let w = box_rect.width;
    let h = box_rect.height;

    let mut dy: f32 = 0.0;
    let port_top = viewport.top_left.1;
    let port_bottom = viewport.top_left.1 + viewport.size.1;
    if let Some(top) = edges.top {
        dy = dy.max((port_top + top) - y);
    }
    if let Some(bottom) = edges.bottom {
        // CSS-POSITION-3 §3.4: when the sticky view rectangle is shorter than
        // the box, the end-edge inset is ignored and the box sticks to its
        // start edge instead.
        let has_room = match edges.top {
            Some(top) => (port_bottom - bottom) - (port_top + top) >= h,
            None => true,
        };
        if has_room {
            dy = dy.min((port_bottom - bottom) - (y + h));
        }
    }
    // Containing-block constraint (parent content box). The bounds are
    // zero-clamped so an already-overflowing box is never forced to move
    // (matching Chromium/Firefox "clamp sticky offset bounds by zero").
    let dy_lo = (-y).min(0.0);
    let dy_hi = (containing.1 - y - h).max(0.0);
    dy = dy.max(dy_lo).min(dy_hi);

    let mut dx: f32 = 0.0;
    let port_left = viewport.top_left.0;
    let port_right = viewport.top_left.0 + viewport.size.0;
    if let Some(left) = edges.left {
        dx = dx.max((port_left + left) - x);
    }
    if let Some(right) = edges.right {
        let has_room = match edges.left {
            Some(left) => (port_right - right) - (port_left + left) >= w,
            None => true,
        };
        if has_room {
            dx = dx.min((port_right - right) - (x + w));
        }
    }
    let dx_lo = (-x).min(0.0);
    let dx_hi = (containing.0 - x - w).max(0.0);
    dx = dx.max(dx_lo).min(dx_hi);

    (dx, dy)
}

pub use self::walk::generate_draw_commands;
