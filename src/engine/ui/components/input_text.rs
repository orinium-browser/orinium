//! Editable single-line text input with IME composition state.

use std::borrow::Cow;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use smol_str::SmolStr;
use ui_layout::Style;

use crate::engine::bridge::text::{self, GlyphCluster, TextMeasureRequest};
use crate::engine::layouter::types::{Color, TextFlowStyle, TextStyle};
use crate::engine::renderer_model::{Brush, DrawCommand, FillRule, Paint, rect_path};
use crate::engine::ui::components::input_text_types::{
    InputTextEvent, InputTextKey, InputTextState,
};
use crate::engine::ui::custom_node::{ContentSize, CustomNode, PointerEvent};

/// Caret blink interval in milliseconds.
const CARET_BLINK_INTERVAL_MS: u128 = 500;

/// Callback invoked when the text input's value changes.
pub type OnValueChange = dyn Fn(&str) + Send + Sync;

/// Snapshot of the editing state used for undo/redo.
#[derive(Debug, Clone, PartialEq, Eq)]
struct EditSnapshot {
    value: String,
    caret: usize,
    preedit: String,
}

/// The same byte offsets and advances drive painting, hit testing and IME geometry.
struct CaretLayout {
    request: TextMeasureRequest,
    stops: Vec<(usize, f32)>,
    height: f32,
}

impl CaretLayout {
    fn set_style(&mut self, style: &TextStyle, flow_style: &TextFlowStyle, height: f32) {
        self.height = height.max(0.0);
        let attr = &mut self.request.attribute;
        if attr.style != *style || attr.flow_style != *flow_style {
            attr.style.clone_from(style);
            attr.flow_style = *flow_style;
            self.stops.clear();
        }
    }

    fn update(&mut self, measurer: &dyn text::TextMeasurer, value: &str) {
        if self.request.text == value && !self.stops.is_empty() {
            return;
        }
        self.request.text.clear();
        self.request.text.push_str(value);
        self.stops.clear();
        if value.is_empty() {
            self.stops.push((0, 0.0));
            return;
        }
        if let Ok(clusters) = measurer.measure_shaped(&self.request) {
            self.stops = caret_stops(value, clusters);
        }
    }

    fn x_at(&self, offset: usize) -> Option<f32> {
        self.stops
            .binary_search_by_key(&offset, |&(byte, _)| byte)
            .ok()
            .map(|i| self.stops[i].1)
    }

    fn nearest_offset(&self, x: f32) -> Option<usize> {
        self.stops
            .iter()
            .min_by(|a, b| (a.1 - x).abs().total_cmp(&(b.1 - x).abs()))
            .map(|&(byte, _)| byte)
    }

    fn preedit_bounds(&self, state: &InputTextState) -> Option<(f32, f32)> {
        let start = self.x_at(state.caret)?;
        let end = self.x_at(state.caret + state.preedit.len())?;
        Some((start.min(end), (end - start).abs()))
    }
}

/// Map UTF-8 character boundaries to positions in the shaped line. Multiple
/// glyphs can share an offset, and a ligature can span several characters.
fn caret_stops(value: &str, mut glyphs: Vec<GlyphCluster>) -> Vec<(usize, f32)> {
    // The shaper reports visual order. A right-to-left run advances from
    // the opposite edge when traversed in logical (byte offset) order.
    let rtl = glyphs.is_sorted_by(|a, b| a.byte_offset >= b.byte_offset)
        && glyphs.first().is_some_and(|g| g.byte_offset > 0);
    glyphs.sort_by_key(|g| g.byte_offset);
    let mut clusters = glyphs
        .chunk_by(|a, b| a.byte_offset == b.byte_offset)
        .peekable();
    let mut stops = Vec::with_capacity(glyphs.len() + 1);
    let mut x = 0.0;
    while let Some(cluster) = clusters.next() {
        let start = cluster[0].byte_offset;
        let end = clusters
            .peek()
            .map_or(value.len(), |next| next[0].byte_offset);
        let width: f32 = cluster.iter().map(|g| g.width).sum();
        if let Some(span) = value.get(start..end) {
            // Without font-specific ligature caret data, divide its advance
            // by character count, never by UTF-8 byte count.
            let count = span.chars().count() as f32;
            for (i, (offset, _)) in span.char_indices().enumerate() {
                stops.push((start + offset, x + width * i as f32 / count));
            }
        }
        x += width;
    }
    stops.push((value.len(), x));
    if rtl {
        for (_, position) in &mut stops {
            *position = x - *position;
        }
    }
    stops
}

/// An HTML text input rendered by the engine.
pub struct InputTextComponent {
    state: Mutex<InputTextState>,
    placeholder: SmolStr,
    measurer: Arc<dyn text::TextMeasurer>,
    undo_stack: Mutex<Vec<EditSnapshot>>,
    redo_stack: Mutex<Vec<EditSnapshot>>,
    dirty: AtomicBool,
    blink_start: Mutex<Option<Instant>>,
    caret_layout: Mutex<CaretLayout>,
    on_value_change: Option<Arc<OnValueChange>>,
    on_enter: Option<Arc<OnValueChange>>,
    on_copy: Option<Arc<OnValueChange>>,
    on_cut: Option<Arc<OnValueChange>>,
    on_paste: Option<Arc<OnValueChange>>,
}

impl std::fmt::Debug for InputTextComponent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InputTextComponent")
            .field("state", &self.state.lock().unwrap())
            .field("placeholder", &self.placeholder)
            .finish_non_exhaustive()
    }
}

impl InputTextComponent {
    /// Creates a text input with an initial value and placeholder.
    pub fn new(
        value: impl Into<String>,
        placeholder: impl Into<SmolStr>,
        measurer: Arc<dyn text::TextMeasurer>,
    ) -> Self {
        let value = value.into();
        let caret = value.len();
        Self {
            state: Mutex::new(InputTextState {
                value,
                preedit: String::new(),
                caret,
                focused: false,
                selection_start: None,
                selection_end: None,
            }),
            placeholder: placeholder.into(),
            measurer,
            undo_stack: Mutex::new(Vec::new()),
            redo_stack: Mutex::new(Vec::new()),
            dirty: AtomicBool::new(true),
            blink_start: Mutex::new(None),
            caret_layout: Mutex::new(CaretLayout {
                request: TextMeasureRequest {
                    text: String::new(),
                    attribute: text::TextAttribute {
                        style: TextStyle::default(),
                        flow_style: TextFlowStyle::default(),
                    },
                },
                stops: Vec::new(),
                height: 28.0,
            }),
            on_value_change: None,
            on_enter: None,
            on_copy: None,
            on_cut: None,
            on_paste: None,
        }
    }

    /// Creates a text input with a value change callback for DOM sync.
    pub fn with_on_change(
        value: impl Into<String>,
        placeholder: impl Into<SmolStr>,
        measurer: Arc<dyn text::TextMeasurer>,
        on_value_change: Arc<OnValueChange>,
    ) -> Self {
        let mut input = Self::new(value, placeholder, measurer);
        input.on_value_change = Some(on_value_change);
        input
    }

    /// Creates a text input that navigates when the user presses Enter.
    pub fn with_on_enter(
        value: impl Into<String>,
        placeholder: impl Into<SmolStr>,
        measurer: Arc<dyn text::TextMeasurer>,
        on_enter: Arc<OnValueChange>,
    ) -> Self {
        let mut input = Self::new(value, placeholder, measurer);
        input.on_enter = Some(on_enter);
        input
    }

    /// Sets the Enter-key callback on an already-constructed input.
    ///
    /// Used by the component registry when an input sits inside a `<form>`:
    /// pressing Enter submits the form instead of editing the value.
    pub fn set_on_enter(&mut self, on_enter: Arc<OnValueChange>) {
        self.on_enter = Some(on_enter);
    }

    /// Sets the paste callback on an already-constructed input.
    ///
    /// The callback receives the text read from the system clipboard and is
    /// invoked before the pasted text is inserted into the field.
    pub fn set_on_paste(&mut self, on_paste: Arc<OnValueChange>) {
        self.on_paste = Some(on_paste);
    }

    /// Replaces the current value and moves the caret to the end.
    ///
    /// Used to sync the URL bar with the active tab after navigation.
    pub fn set_value(&self, value: impl Into<String>) {
        let value = value.into();
        let mut state = self.state.lock().unwrap();
        state.value = value;
        state.caret = state.value.len();
        state.preedit.clear();
        state.selection_start = None;
        state.selection_end = None;
        self.dirty.store(true, Ordering::Relaxed);
    }

    /// Returns a copy of the current editing state.
    pub fn state(&self) -> InputTextState {
        self.state.lock().unwrap().clone()
    }

    fn previous_boundary(value: &str, caret: usize) -> usize {
        value[..caret]
            .char_indices()
            .next_back()
            .map_or(0, |(index, _)| index)
    }

    fn next_boundary(value: &str, caret: usize) -> usize {
        value[caret..]
            .char_indices()
            .nth(1)
            .map_or(value.len(), |(offset, _)| caret + offset)
    }

    /// Clamp `caret` to a valid UTF-8 character boundary within `[0, value.len()]`.
    ///
    /// If `caret` is beyond the string length it is clamped to `value.len()`.
    /// If `caret` falls inside a multi-byte character it is moved to the
    /// preceding character boundary. Returns `0` for an empty string.
    fn clamp_caret(value: &str, caret: usize) -> usize {
        let len = value.len();
        if caret >= len {
            return len;
        }
        let mut last_boundary = 0;
        for (i, _) in value.char_indices() {
            if i > caret {
                break;
            }
            last_boundary = i;
        }
        last_boundary
    }

    fn handle_key(state: &mut InputTextState, key: InputTextKey) {
        // If a selection is active, Backspace/Delete removes the selected range
        // instead of a single character.
        if let (Some(start), Some(end)) = (state.selection_start, state.selection_end) {
            match key {
                InputTextKey::Backspace | InputTextKey::Delete => {
                    let start = Self::clamp_caret(&state.value, start);
                    let end = Self::clamp_caret(&state.value, end);
                    if end > start {
                        state.value.replace_range(start..end, "");
                    }
                    state.selection_start = None;
                    state.selection_end = None;
                    state.caret = Self::clamp_caret(&state.value, start);
                    return;
                }
                _ => {}
            }
        }

        match key {
            InputTextKey::Backspace if state.caret > 0 => {
                let previous = Self::previous_boundary(&state.value, state.caret);
                state.value.replace_range(previous..state.caret, "");
                state.caret = Self::clamp_caret(&state.value, previous);
            }
            InputTextKey::Delete if state.caret < state.value.len() => {
                let next = Self::next_boundary(&state.value, state.caret);
                state.value.replace_range(state.caret..next, "");
                state.caret = Self::clamp_caret(&state.value, state.caret);
            }
            InputTextKey::Left => {
                state.caret = Self::clamp_caret(
                    &state.value,
                    Self::previous_boundary(&state.value, state.caret),
                );
            }
            InputTextKey::Right => {
                state.caret =
                    Self::clamp_caret(&state.value, Self::next_boundary(&state.value, state.caret));
            }
            InputTextKey::Home => state.caret = 0,
            InputTextKey::End => state.caret = state.value.len(),
            InputTextKey::Backspace | InputTextKey::Delete => {}
        }
        state.caret = Self::clamp_caret(&state.value, state.caret);
    }

    fn snapshot(&self) -> EditSnapshot {
        let state = self.state.lock().unwrap();
        EditSnapshot {
            value: state.value.clone(),
            caret: state.caret,
            preedit: state.preedit.clone(),
        }
    }

    fn push_undo(&self, snapshot: EditSnapshot) {
        self.undo_stack.lock().unwrap().push(snapshot);
        self.redo_stack.lock().unwrap().clear();
    }

    fn undo(&self) {
        let Some(snapshot) = self.undo_stack.lock().unwrap().pop() else {
            return;
        };
        self.redo_stack.lock().unwrap().push(self.snapshot());
        let mut state = self.state.lock().unwrap();
        state.value = snapshot.value;
        state.caret = Self::clamp_caret(&state.value, snapshot.caret);
        state.preedit = snapshot.preedit;
        self.dirty.store(true, Ordering::Relaxed);
    }

    fn redo(&self) {
        let Some(snapshot) = self.redo_stack.lock().unwrap().pop() else {
            return;
        };
        self.undo_stack.lock().unwrap().push(self.snapshot());
        let mut state = self.state.lock().unwrap();
        state.value = snapshot.value;
        state.caret = Self::clamp_caret(&state.value, snapshot.caret);
        state.preedit = snapshot.preedit;
        self.dirty.store(true, Ordering::Relaxed);
    }
}

impl CustomNode for InputTextComponent {
    fn draw_sized(
        &self,
        cmd_buf: &mut Vec<DrawCommand>,
        text_style: &TextStyle,
        text_flow_style: &TextFlowStyle,
        _style: &Style,
        size: ContentSize,
    ) {
        let state = self.state.lock().unwrap();
        let value = display_value(&state);
        let mut layout = self.caret_layout.lock().unwrap();
        layout.set_style(text_style, text_flow_style, size.height);

        let composing = !state.preedit.is_empty();
        let show_caret = state.focused && {
            let mut start = self.blink_start.lock().unwrap();
            let elapsed = start.get_or_insert_with(Instant::now).elapsed().as_millis();
            elapsed % (2 * CARET_BLINK_INTERVAL_MS) < CARET_BLINK_INTERVAL_MS
        };
        if show_caret || composing {
            layout.update(&*self.measurer, &value);
            let paint = Paint {
                brush: Brush::Solid(text_style.color),
                opacity: 1.0,
            };
            if composing && let Some((x, width)) = layout.preedit_bounds(&state) {
                cmd_buf.push(DrawCommand::Fill {
                    path: rect_path(x, (layout.height - 1.0).max(0.0), width, 1.0),
                    rule: FillRule::NonZero,
                    paint: paint.clone(),
                });
            }
            if show_caret && let Some(x) = layout.x_at(state.caret + state.preedit.len()) {
                cmd_buf.push(DrawCommand::Fill {
                    path: rect_path(x, 0.0, 1.0, layout.height),
                    rule: FillRule::NonZero,
                    paint,
                });
            }
        }

        let mut style = text_style.clone();
        let text = if value.is_empty() {
            style.color = Color(128, 128, 128, 255);
            self.placeholder.as_str()
        } else {
            &value
        };
        cmd_buf.push(DrawCommand::DrawText {
            text: text.into(),
            x: 0.0,
            y: ((size.height - text_flow_style.font_size) * 0.5).max(0.0),
            style,
            flow_style: *text_flow_style,
        });
    }

    fn intrinsic_size(&self) -> ContentSize {
        ContentSize {
            width: 200.0,
            height: 28.0,
        }
    }

    fn accepts_text_input(&self) -> bool {
        true
    }

    fn set_focused(&self, focused: bool) {
        let mut state = self.state.lock().unwrap();
        state.focused = focused;
        self.dirty.store(true, Ordering::Relaxed);
        if focused {
            *self.blink_start.lock().unwrap() = None;
        } else {
            state.preedit.clear();
        }
    }

    fn is_focused(&self) -> bool {
        self.state.lock().unwrap().focused
    }

    fn on_pointer_event(&self, event: PointerEvent) -> bool {
        let PointerEvent::Down { x, .. } = event else {
            return false;
        };
        let mut state = self.state.lock().unwrap();
        // The IME owns the insertion point until composition finishes.
        if !state.preedit.is_empty() {
            return false;
        }
        let mut layout = self.caret_layout.lock().unwrap();
        layout.update(&*self.measurer, &state.value);
        let Some(offset) = layout.nearest_offset(x) else {
            return false;
        };
        state.caret = offset;
        state.selection_start = None;
        state.selection_end = None;
        *self.blink_start.lock().unwrap() = None;
        self.dirty.store(true, Ordering::Relaxed);
        true
    }

    fn handle_text_input(&self, event: InputTextEvent) -> bool {
        *self.blink_start.lock().unwrap() = None;
        match event {
            InputTextEvent::Insert(text)
            | InputTextEvent::Commit(text) => {
                let text: String = text
                    .chars()
                    .filter(|character| !character.is_control())
                    .collect();
                if text.is_empty() {
                    return true;
                }
                self.push_undo(self.snapshot());
                let mut state = self.state.lock().unwrap();
                // If a selection is active, replace it with the inserted text.
                if let (Some(start), Some(end)) = (state.selection_start, state.selection_end) {
                    let start = Self::clamp_caret(&state.value, start);
                    let end = Self::clamp_caret(&state.value, end);
                    if end > start {
                        state.value.replace_range(start..end, "");
                        state.selection_start = None;
                        state.selection_end = None;
                        state.caret = Self::clamp_caret(&state.value, start);
                    }
                }
                let caret = Self::clamp_caret(&state.value, state.caret);
                state.value.insert_str(caret, &text);
                state.caret = Self::clamp_caret(&state.value, caret + text.len());
                state.preedit.clear();
                let value = state.value.clone();
                drop(state);
                self.dirty.store(true, Ordering::Relaxed);
                if let Some(ref cb) = self.on_value_change {
                    cb(&value);
                }
            }
            InputTextEvent::Paste(text) => {
                let text: String = text
                    .chars()
                    .filter(|character| !character.is_control())
                    .collect();
                if text.is_empty() {
                    return true;
                }
                if let Some(ref cb) = self.on_paste {
                    cb(&text);
                }
                self.push_undo(self.snapshot());
                let mut state = self.state.lock().unwrap();
                // If a selection is active, replace it with the pasted text.
                if let (Some(start), Some(end)) = (state.selection_start, state.selection_end) {
                    let start = Self::clamp_caret(&state.value, start);
                    let end = Self::clamp_caret(&state.value, end);
                    if end > start {
                        state.value.replace_range(start..end, "");
                        state.selection_start = None;
                        state.selection_end = None;
                        state.caret = Self::clamp_caret(&state.value, start);
                    }
                }
                let caret = Self::clamp_caret(&state.value, state.caret);
                state.value.insert_str(caret, &text);
                state.caret = Self::clamp_caret(&state.value, caret + text.len());
                state.preedit.clear();
                let value = state.value.clone();
                drop(state);
                self.dirty.store(true, Ordering::Relaxed);
                if let Some(ref cb) = self.on_value_change {
                    cb(&value);
                }
            }
            InputTextEvent::Preedit(text) => {
                let mut state = self.state.lock().unwrap();
                if state.preedit != text {
                    state.preedit = text;
                    self.dirty.store(true, Ordering::Relaxed);
                }
            }
            InputTextEvent::Key(key) => {
                let changed = matches!(key, InputTextKey::Backspace | InputTextKey::Delete);
                if changed {
                    self.push_undo(self.snapshot());
                }
                let mut state = self.state.lock().unwrap();
                state.preedit.clear();
                Self::handle_key(&mut state, key);
                let value = state.value.clone();
                drop(state);
                self.dirty.store(true, Ordering::Relaxed);
                if changed && let Some(ref cb) = self.on_value_change {
                    cb(&value);
                }
            }
            InputTextEvent::Enter => {
                let mut state = self.state.lock().unwrap();
                if !state.preedit.is_empty() {
                    state.preedit.clear();
                    self.dirty.store(true, Ordering::Relaxed);
                }
                let value = state.value.clone();
                drop(state);
                if let Some(ref cb) = self.on_enter {
                    cb(&value);
                }
            }
            InputTextEvent::Undo => {
                self.undo();
            }
            InputTextEvent::Redo => {
                self.redo();
            }
            InputTextEvent::CancelComposition => {
                let mut state = self.state.lock().unwrap();
                if !state.preedit.is_empty() {
                    state.preedit.clear();
                    self.dirty.store(true, Ordering::Relaxed);
                }
            }
            InputTextEvent::Select { start, end } => {
                let mut state = self.state.lock().unwrap();
                let len = state.value.len();
                let start = start.map(|s| Self::clamp_caret(&state.value, s));
                let end = end.map(|e| Self::clamp_caret(&state.value, e));
                match (start, end) {
                    (Some(s), Some(e)) if s <= e => {
                        state.selection_start = Some(s);
                        state.selection_end = Some(e);
                        state.caret = Self::clamp_caret(&state.value, e);
                    }
                    (Some(s), None) => {
                        state.selection_start = Some(s);
                        state.selection_end = Some(len);
                        state.caret = Self::clamp_caret(&state.value, len);
                    }
                    (None, Some(e)) => {
                        state.selection_start = Some(0);
                        state.selection_end = Some(e);
                        state.caret = Self::clamp_caret(&state.value, e);
                    }
                    _ => {
                        // Both None or invalid: clear selection.
                        state.selection_start = None;
                        state.selection_end = None;
                    }
                }
                self.dirty.store(true, Ordering::Relaxed);
            }
            InputTextEvent::Copy => {
                let state = self.state.lock().unwrap();
                if let (Some(start), Some(end)) = (state.selection_start, state.selection_end) {
                    let start = Self::clamp_caret(&state.value, start);
                    let end = Self::clamp_caret(&state.value, end);
                    if end > start
                        && let Some(ref cb) = self.on_copy
                    {
                        cb(&state.value[start..end]);
                    }
                }
            }
            InputTextEvent::Cut => {
                self.push_undo(self.snapshot());
                let mut state = self.state.lock().unwrap();
                if let (Some(start), Some(end)) = (state.selection_start, state.selection_end) {
                    let start = Self::clamp_caret(&state.value, start);
                    let end = Self::clamp_caret(&state.value, end);
                    if end > start {
                        let selected = state.value[start..end].to_string();
                        state.value.replace_range(start..end, "");
                        state.selection_start = None;
                        state.selection_end = None;
                        state.caret = Self::clamp_caret(&state.value, start);
                        self.dirty.store(true, Ordering::Relaxed);
                        if let Some(ref cb) = self.on_copy {
                            cb(&selected);
                        }
                        if let Some(ref cb) = self.on_cut {
                            cb(&selected);
                        }
                        return true;
                    }
                }
                state.selection_start = None;
                state.selection_end = None;
                self.dirty.store(true, Ordering::Relaxed);
            }
            InputTextEvent::SelectAll => {
                let mut state = self.state.lock().unwrap();
                let len = state.value.len();
                if len > 0 {
                    state.selection_start = Some(0);
                    state.selection_end = Some(len);
                    state.caret = len;
                } else {
                    state.selection_start = None;
                    state.selection_end = None;
                    state.caret = 0;
                }
                self.dirty.store(true, Ordering::Relaxed);
            }
        }
        true
    }

    fn is_composing(&self) -> bool {
        !self.state.lock().unwrap().preedit.is_empty()
    }

    fn needs_repaint(&self) -> bool {
        // When focused, always request repaint so the caret blink animation
        // continues. When unfocused, only repaint on explicit dirtiness.
        if self.is_focused() {
            return true;
        }
        self.dirty.swap(false, Ordering::Relaxed)
    }

    fn composition_rect(&self) -> Option<(f32, f32, f32, f32)> {
        let state = self.state.lock().unwrap();
        if state.preedit.is_empty() {
            return None;
        }
        let mut layout = self.caret_layout.lock().unwrap();
        layout.update(&*self.measurer, &display_value(&state));
        let (x, width) = layout.preedit_bounds(&state)?;
        Some((x, 0.0, width, layout.height))
    }

    fn role(&self) -> Option<&'static str> {
        Some("textbox")
    }

    fn label(&self) -> Option<String> {
        (!self.placeholder.is_empty()).then(|| self.placeholder.to_string())
    }

    fn value(&self) -> Option<String> {
        Some(self.state.lock().unwrap().value.clone())
    }
}

/// Insert the preedit without making the placeholder part of the editable text.
fn display_value(state: &InputTextState) -> Cow<'_, str> {
    if state.preedit.is_empty() {
        return Cow::Borrowed(&state.value);
    }
    let mut value = state.value.clone();
    value.insert_str(state.caret, &state.preedit);
    Cow::Owned(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::engine::bridge::text::FallbackTextMeasurer;
    use crate::engine::renderer_model::Rect;

    fn make_component(value: &str, placeholder: &str) -> InputTextComponent {
        InputTextComponent::new(value, placeholder, Arc::new(FallbackTextMeasurer))
    }

    // At 10px the fallback measurer advances 6px per character, regardless
    // of the character's UTF-8 length.
    fn decorations(input: &InputTextComponent) -> Vec<Rect> {
        let mut commands = Vec::new();
        input.draw(
            &mut commands,
            &TextStyle::default(),
            &TextFlowStyle {
                font_size: 10.0,
                ..Default::default()
            },
        );
        commands
            .iter()
            .filter_map(|cmd| match cmd {
                DrawCommand::Fill { path, .. } => path.bounding_box(),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn caret_stops_use_cluster_advances_and_split_ligatures() {
        let glyph = |byte_offset, width| GlyphCluster {
            byte_offset,
            width,
            break_allowed: false,
        };
        // The first two glyphs share a cluster, then "fi" is one ligature.
        assert_eq!(
            caret_stops(
                "日fi!",
                vec![glyph(0, 9.0), glyph(0, 3.0), glyph(3, 10.0), glyph(5, 4.0)]
            ),
            [(0, 0.0), (3, 12.0), (4, 17.0), (5, 22.0), (6, 26.0)]
        );
        assert_eq!(
            caret_stops("אב", vec![glyph(2, 7.0), glyph(0, 9.0)]),
            [(0, 16.0), (2, 7.0), (4, 0.0)]
        );
    }

    #[test]
    fn arrow_keys_draw_the_caret_between_characters() {
        let input = make_component("a日b", "");
        input.set_focused(true);
        for (key, x) in [
            (InputTextKey::Left, 12.0),
            (InputTextKey::Left, 6.0),
            (InputTextKey::Home, 0.0),
            (InputTextKey::Right, 6.0),
            (InputTextKey::End, 18.0),
        ] {
            input.handle_text_input(InputTextEvent::Key(key));
            assert_eq!(decorations(&input), [Rect::new(x, 0.0, 1.0, 28.0)]);
        }
    }

    #[test]
    fn click_places_caret_at_nearest_character_and_clears_selection() {
        let input = make_component("a日b", "");
        decorations(&input);
        input.handle_text_input(InputTextEvent::SelectAll);
        for (x, offset) in [(-1.0, 0), (8.0, 1), (40.0, 5), (10.0, 4)] {
            input.on_pointer_event(PointerEvent::Down { x, y: 5.0 });
            assert_eq!(input.state().caret, offset);
        }
        input.handle_text_input(InputTextEvent::Insert("!".into()));
        assert_eq!(input.state().value, "a日!b");
    }

    #[test]
    fn preedit_in_the_middle_uses_the_drawn_text_metrics() {
        let input = make_component("ab", "");
        input.set_focused(true);
        input.handle_text_input(InputTextEvent::Key(InputTextKey::Left));
        input.handle_text_input(InputTextEvent::Preedit("日本".into()));
        assert_eq!(
            decorations(&input),
            [
                Rect::new(6.0, 27.0, 12.0, 1.0),
                Rect::new(18.0, 0.0, 1.0, 28.0),
            ]
        );
        assert_eq!(input.composition_rect(), Some((6.0, 0.0, 12.0, 28.0)));
    }

    #[test]
    fn preedit_is_replaced_by_ime_commit() {
        let input = make_component("abc", "");
        input.handle_text_input(InputTextEvent::Preedit("にほ".into()));
        assert_eq!(input.state().preedit, "にほ");

        input.handle_text_input(InputTextEvent::Commit("日本".into()));
        let state = input.state();
        assert_eq!(state.value, "abc日本");
        assert!(state.preedit.is_empty());
    }

    #[test]
    fn editing_uses_utf8_character_boundaries() {
        let input = make_component("a日b", "");
        input.handle_text_input(InputTextEvent::Key(InputTextKey::Left));
        input.handle_text_input(InputTextEvent::Key(InputTextKey::Backspace));
        assert_eq!(input.state().value, "ab");
    }

    #[test]
    fn undo_redo_restores_value_and_caret() {
        let input = make_component("", "");
        input.handle_text_input(InputTextEvent::Insert("abc".into()));
        assert_eq!(input.state().value, "abc");

        input.handle_text_input(InputTextEvent::Undo);
        assert_eq!(input.state().value, "");

        input.handle_text_input(InputTextEvent::Redo);
        assert_eq!(input.state().value, "abc");
    }

    #[test]
    fn paste_inserts_at_caret() {
        let input = make_component("ab", "");
        input.handle_text_input(InputTextEvent::Key(InputTextKey::Left));
        input.handle_text_input(InputTextEvent::Paste("XY".into()));
        assert_eq!(input.state().value, "aXYb");
    }

    #[test]
    fn enter_keeps_value_and_clears_preedit() {
        let input = make_component("abc", "");
        input.handle_text_input(InputTextEvent::Preedit("にほ".into()));
        input.handle_text_input(InputTextEvent::Enter);
        let state = input.state();
        assert_eq!(state.value, "abc");
        assert!(state.preedit.is_empty());
    }

    #[test]
    fn role_and_value_for_accessibility() {
        let input = make_component("hello", "Name");
        assert_eq!(input.role(), Some("textbox"));
        assert_eq!(input.label(), Some("Name".to_string()));
        assert_eq!(input.value(), Some("hello".to_string()));
    }

    #[test]
    fn on_value_change_callback_fires() {
        use std::sync::{Arc, Mutex};
        let received: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let received_clone = Arc::clone(&received);
        let cb: Arc<OnValueChange> = Arc::new(move |v: &str| {
            received_clone.lock().unwrap().push(v.to_string());
        });
        let input = InputTextComponent::with_on_change("", "", Arc::new(FallbackTextMeasurer), cb);

        input.handle_text_input(InputTextEvent::Insert("hello".into()));
        assert_eq!(*received.lock().unwrap(), vec!["hello"]);

        input.handle_text_input(InputTextEvent::Insert(" world".into()));
        assert_eq!(*received.lock().unwrap(), vec!["hello", "hello world"]);
    }

    #[test]
    fn on_enter_callback_fires_with_current_value() {
        use std::sync::{Arc, Mutex};
        let received: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let received_clone = Arc::clone(&received);
        let cb: Arc<OnValueChange> = Arc::new(move |v: &str| {
            received_clone.lock().unwrap().push(v.to_string());
        });
        let input = InputTextComponent::with_on_enter("", "", Arc::new(FallbackTextMeasurer), cb);

        input.handle_text_input(InputTextEvent::Insert("https://example.com".into()));
        input.handle_text_input(InputTextEvent::Enter);
        assert_eq!(*received.lock().unwrap(), vec!["https://example.com"]);
    }

    #[test]
    fn set_value_updates_value_and_caret() {
        let input = make_component("old", "");
        input.set_value("new value");
        let state = input.state();
        assert_eq!(state.value, "new value");
        assert_eq!(state.caret, "new value".len());
        assert!(input.needs_repaint());
    }

    #[test]
    fn caret_clamped_after_backspace_at_start() {
        let input = make_component("abc", "");
        input.handle_text_input(InputTextEvent::Key(InputTextKey::Backspace));
        input.handle_text_input(InputTextEvent::Key(InputTextKey::Backspace));
        input.handle_text_input(InputTextEvent::Key(InputTextKey::Backspace));
        let state = input.state();
        assert_eq!(state.value, "");
        assert_eq!(state.caret, 0);
    }

    #[test]
    fn caret_clamped_after_delete_at_end() {
        let input = make_component("abc", "");
        // Delete at end does nothing (nothing after caret)
        input.handle_text_input(InputTextEvent::Key(InputTextKey::Delete));
        let state = input.state();
        assert_eq!(state.value, "abc");
        assert_eq!(state.caret, 3);

        // Move left, then delete removes characters
        input.handle_text_input(InputTextEvent::Key(InputTextKey::Left));
        input.handle_text_input(InputTextEvent::Key(InputTextKey::Delete));
        input.handle_text_input(InputTextEvent::Key(InputTextKey::Left));
        input.handle_text_input(InputTextEvent::Key(InputTextKey::Delete));
        input.handle_text_input(InputTextEvent::Key(InputTextKey::Left));
        input.handle_text_input(InputTextEvent::Key(InputTextKey::Delete));
        let state = input.state();
        assert_eq!(state.value, "");
        assert_eq!(state.caret, 0);
    }

    #[test]
    fn caret_clamped_after_set_value_shortens_text() {
        let input = make_component("hello world", "");
        input.set_value("hi");
        let state = input.state();
        assert_eq!(state.value, "hi");
        assert_eq!(state.caret, 2);
    }

    #[test]
    fn caret_clamped_after_undo_from_stale_snapshot() {
        let input = make_component("abc", "");
        input.handle_text_input(InputTextEvent::Insert("日".into()));
        assert_eq!(input.state().value, "abc日");
        assert_eq!(input.state().caret, 6);

        // Undo should restore "abc" with caret clamped to 3
        input.handle_text_input(InputTextEvent::Undo);
        let state = input.state();
        assert_eq!(state.value, "abc");
        assert_eq!(state.caret, 3);
    }

    #[test]
    fn caret_clamped_after_redo_from_stale_snapshot() {
        let input = make_component("abc", "");
        input.handle_text_input(InputTextEvent::Insert("日".into()));
        input.handle_text_input(InputTextEvent::Undo);
        let state = input.state();
        assert_eq!(state.value, "abc");
        assert_eq!(state.caret, 3);

        // Redo should restore "abc日" with caret at 6
        input.handle_text_input(InputTextEvent::Redo);
        let state = input.state();
        assert_eq!(state.value, "abc日");
        assert_eq!(state.caret, 6);
    }

    #[test]
    fn caret_stays_at_utf8_boundary_with_multibyte_chars() {
        let input = make_component("a日b", "");
        // Move caret left from end (6) to before 'b' (4)
        input.handle_text_input(InputTextEvent::Key(InputTextKey::Left));
        assert_eq!(input.state().caret, 4);
        // Move left again to before '日' (1)
        input.handle_text_input(InputTextEvent::Key(InputTextKey::Left));
        assert_eq!(input.state().caret, 1);
        // Move left again to before 'a' (0)
        input.handle_text_input(InputTextEvent::Key(InputTextKey::Left));
        assert_eq!(input.state().caret, 0);
        // Move right to before '日' (1)
        input.handle_text_input(InputTextEvent::Key(InputTextKey::Right));
        assert_eq!(input.state().caret, 1);
        // Move right to before 'b' (4)
        input.handle_text_input(InputTextEvent::Key(InputTextKey::Right));
        assert_eq!(input.state().caret, 4);
        // Move right to end (5)
        input.handle_text_input(InputTextEvent::Key(InputTextKey::Right));
        assert_eq!(input.state().caret, 5);
    }

    #[test]
    fn select_all_selects_entire_text() {
        let input = make_component("abc", "");
        input.handle_text_input(InputTextEvent::SelectAll);
        let state = input.state();
        assert_eq!(state.selection_start, Some(0));
        assert_eq!(state.selection_end, Some(3));
        assert_eq!(state.caret, 3);
    }

    #[test]
    fn select_all_on_empty_clears_selection() {
        let input = make_component("", "");
        input.handle_text_input(InputTextEvent::SelectAll);
        let state = input.state();
        assert_eq!(state.selection_start, None);
        assert_eq!(state.selection_end, None);
        assert_eq!(state.caret, 0);
    }

    #[test]
    fn select_none_clears_selection() {
        let input = make_component("abc", "");
        input.handle_text_input(InputTextEvent::SelectAll);
        assert!(input.state().selection_start.is_some());
        input.handle_text_input(InputTextEvent::Select {
            start: None,
            end: None,
        });
        let state = input.state();
        assert_eq!(state.selection_start, None);
        assert_eq!(state.selection_end, None);
    }

    #[test]
    fn typing_with_selection_replaces_selection() {
        let input = make_component("abc", "");
        input.handle_text_input(InputTextEvent::SelectAll);
        input.handle_text_input(InputTextEvent::Insert("X".into()));
        let state = input.state();
        assert_eq!(state.value, "X");
        assert_eq!(state.caret, 1);
        assert_eq!(state.selection_start, None);
        assert_eq!(state.selection_end, None);
    }

    #[test]
    fn backspace_with_selection_deletes_selection() {
        let input = make_component("abc", "");
        input.handle_text_input(InputTextEvent::SelectAll);
        input.handle_text_input(InputTextEvent::Key(InputTextKey::Backspace));
        let state = input.state();
        assert_eq!(state.value, "");
        assert_eq!(state.caret, 0);
        assert_eq!(state.selection_start, None);
        assert_eq!(state.selection_end, None);
    }

    #[test]
    fn delete_with_selection_deletes_selection() {
        let input = make_component("abc", "");
        input.handle_text_input(InputTextEvent::SelectAll);
        input.handle_text_input(InputTextEvent::Key(InputTextKey::Delete));
        let state = input.state();
        assert_eq!(state.value, "");
        assert_eq!(state.caret, 0);
        assert_eq!(state.selection_start, None);
        assert_eq!(state.selection_end, None);
    }

    #[test]
    fn copy_fires_callback_with_selected_text() {
        use std::sync::{Arc, Mutex};
        let received: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let received_clone = Arc::clone(&received);
        let cb: Arc<OnValueChange> = Arc::new(move |v: &str| {
            received_clone.lock().unwrap().push(v.to_string());
        });
        let mut input = make_component("abc", "");
        input.on_copy = Some(cb);
        input.handle_text_input(InputTextEvent::SelectAll);
        input.handle_text_input(InputTextEvent::Copy);
        assert_eq!(*received.lock().unwrap(), vec!["abc"]);
    }

    #[test]
    fn cut_fires_callbacks_and_removes_selection() {
        use std::sync::{Arc, Mutex};
        let received: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let received_clone = Arc::clone(&received);
        let cb: Arc<OnValueChange> = Arc::new(move |v: &str| {
            received_clone.lock().unwrap().push(v.to_string());
        });
        let mut input = make_component("abc", "");
        input.on_copy = Some(Arc::clone(&cb));
        input.on_cut = Some(cb);
        input.handle_text_input(InputTextEvent::SelectAll);
        input.handle_text_input(InputTextEvent::Cut);
        assert_eq!(*received.lock().unwrap(), vec!["abc", "abc"]);
        let state = input.state();
        assert_eq!(state.value, "");
        assert_eq!(state.caret, 0);
        assert_eq!(state.selection_start, None);
        assert_eq!(state.selection_end, None);
    }

    #[test]
    fn set_value_clears_selection() {
        let input = make_component("abc", "");
        input.handle_text_input(InputTextEvent::SelectAll);
        assert!(input.state().selection_start.is_some());
        input.set_value("xyz");
        let state = input.state();
        assert_eq!(state.value, "xyz");
        assert_eq!(state.caret, 3);
        assert_eq!(state.selection_start, None);
        assert_eq!(state.selection_end, None);
    }

    #[test]
    fn partial_selection_insert_replaces_range() {
        let input = make_component("hello", "");
        input.handle_text_input(InputTextEvent::Select {
            start: Some(1),
            end: Some(4),
        });
        input.handle_text_input(InputTextEvent::Insert("X".into()));
        let state = input.state();
        assert_eq!(state.value, "hXo");
        assert_eq!(state.caret, 2);
        assert_eq!(state.selection_start, None);
        assert_eq!(state.selection_end, None);
    }
}
