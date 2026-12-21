//! Pending invalidation work for the next rendered frame.
//!
//! Each stage of the rendering pipeline marks what changed; the view reads
//! these flags to decide which work is still owed. Phase 1 carries the paint
//! flag that used to be `WebView::needs_redraw`. Later phases move style,
//! layout and geometry invalidation here as well, so the order of the work is
//! derived from the flags instead of from scattered assignments.

/// Invalidation flags for the current frame.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct FrameDirty {
    paint: bool,
    /// Stylesheet sources changed and resolved styles must be rebuilt. A DOM
    /// mutation alone does not set this flag; it only reruns layout.
    style: bool,
}

impl FrameDirty {
    /// Marks the view as needing a repaint.
    pub(super) fn mark_paint(&mut self) {
        self.paint = true;
    }

    /// Whether a repaint is pending.
    pub(super) fn needs_paint(&self) -> bool {
        self.paint
    }

    /// Clears the paint flag after the frame has been drawn.
    pub(super) fn clear_paint(&mut self) {
        self.paint = false;
    }

    /// Marks resolved styles as stale because a stylesheet source changed.
    pub(super) fn mark_style(&mut self) {
        self.style = true;
    }

    /// Whether stylesheet resolution must run again.
    pub(super) fn needs_style(&self) -> bool {
        self.style
    }

    /// Clears the style flag after stylesheets have been resolved.
    pub(super) fn clear_style(&mut self) {
        self.style = false;
    }

    /// Clears every flag (used when a navigation resets the view).
    pub(super) fn clear(&mut self) {
        self.paint = false;
        self.style = false;
    }
}
