//! TEMPORARY: node-level paint-order trace used by the hit-test audit.
//!
//! The draw commands carry no node identity, so the audit cannot say *which*
//! element painted a pixel from `DrawCommand`s alone. With the trace enabled,
//! [`crate::engine::renderer_model::generate_draw_commands`] records one event
//! per painted node, in paint order, with the node's page-space border box, the
//! page-space clip inherited from its ancestors and the regions where the node
//! paints ink of its own.
//!
//! This module exists only to run `cargo run --example tests hit_test_audit`
//! and must be removed (or folded into a real test) once the audit is done.

use std::cell::{Cell, RefCell};

use crate::engine::layouter::types::{InfoNode, NodeKind};
use crate::engine::renderer_model::geom::Rect;

/// Regions in which a node paints its own ink, in page space and before the
/// ancestor clip is applied.
#[derive(Clone, Copy, Debug, Default)]
pub struct PaintInk {
    /// Background and border paint, which follows the border box.
    pub box_ink: Option<Rect>,
    /// Text, image, SVG or custom-element content, which follows the content
    /// box.
    pub content_ink: Option<Rect>,
}

impl PaintInk {
    pub fn is_empty(&self) -> bool {
        self.box_ink.is_none() && self.content_ink.is_none()
    }
}

/// One painted node, in paint order.
#[derive(Clone, Copy, Debug)]
pub struct PaintEvent {
    pub node: *const InfoNode,
    pub border_box: Rect,
    pub clip: Option<Rect>,
    pub ink: PaintInk,
    pub hidden: bool,
}

thread_local! {
    static ENABLED: Cell<bool> = const { Cell::new(false) };
    static EVENTS: RefCell<Vec<PaintEvent>> = const { RefCell::new(Vec::new()) };
}

pub fn enabled() -> bool {
    ENABLED.with(Cell::get)
}

/// Starts recording. Any previously recorded events are dropped.
pub fn enable() {
    ENABLED.with(|flag| flag.set(true));
    EVENTS.with(|events| events.borrow_mut().clear());
}

pub fn record(event: PaintEvent) {
    if enabled() {
        EVENTS.with(|events| events.borrow_mut().push(event));
    }
}

/// Stops recording and returns the events in paint order.
pub fn take() -> Vec<PaintEvent> {
    ENABLED.with(|flag| flag.set(false));
    EVENTS.with(|events| std::mem::take(&mut *events.borrow_mut()))
}

fn length_is_set(length: &ui_layout::Length) -> bool {
    match length {
        ui_layout::Length::Px(value) => *value > 0.0,
        _ => true,
    }
}

/// Whether the node paints anything of its own (a background, a border, text,
/// SVG shapes or custom content). `visibility: hidden` and `opacity: 0` are
/// handled by the caller, which knows the inherited values.
pub fn own_ink(
    info: &InfoNode,
    style: &ui_layout::Style,
    border_box: Rect,
    content_box: Rect,
) -> PaintInk {
    let mut ink = PaintInk::default();
    match &info.kind {
        NodeKind::Container {
            style: container, ..
        } => {
            let background = container.background.color.is_some_and(|c| c.3 > 0)
                || container
                    .background
                    .layers
                    .iter()
                    .any(|layer| layer.image.is_some());
            let spacing = &style.spacing;
            let border = length_is_set(&spacing.border_top)
                || length_is_set(&spacing.border_right)
                || length_is_set(&spacing.border_bottom)
                || length_is_set(&spacing.border_left);
            if background || border {
                ink.box_ink = Some(border_box);
            }
        }
        NodeKind::Text { text, .. } => {
            if !text.trim().is_empty() {
                ink.content_ink = Some(content_box);
            }
        }
        NodeKind::Svg { shapes, .. } => {
            if !shapes.is_empty() {
                ink.content_ink = Some(content_box);
            }
        }
        NodeKind::Custom { .. } => {
            ink.content_ink = Some(content_box);
        }
        NodeKind::LineBreak => {}
    }
    ink
}
