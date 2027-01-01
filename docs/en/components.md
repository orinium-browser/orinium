# Component Architecture (`engine::ui`)

## 1. Overview

`engine::ui` handles layout, drawing, and input for HTML replaced elements
(`<button>`, `<img>`, `<input>`, `<select>`, and others).

For ordinary elements, `engine::layouter` creates `InfoNode` / `LayoutNode` values,
and `engine::renderer_model` creates `DrawCommand` values.
Replaced elements implement the `CustomNode` trait and connect to the layout engine
through `CustomNodeBridge`.

For the page-wide flow, see [rendering-pipeline.md](./rendering-pipeline.md).
For the layer structure, see [architecture.md](./architecture.md).

## 2. Module layout

```
src/engine/ui/
├── mod.rs
├── custom_node.rs
└── components/
    ├── mod.rs
    ├── custom_node_bridge.rs
    ├── inline_cache.rs
    ├── registry.rs
    ├── audio.rs
    ├── button.rs
    ├── canvas.rs
    ├── image.rs
    ├── input_checkbox.rs
    ├── input_hidden.rs
    ├── input_radio.rs
    ├── input_range.rs
    ├── input_text.rs
    ├── input_text_types.rs
    └── select.rs
```

`engine::ui/mod.rs` re-exports the main modules.
`engine/layouter/builder/mod.rs` uses `ComponentRegistry::new()` and creates components by tag name.

## 3. Core concepts

### 3.1 The `CustomNode` trait (`custom_node.rs`)

Every component implements this trait.
It requires `Debug + Send + Sync + 'static`.

| Method                                                          | Role                                                                           |
| --------------------------------------------------------------- | ------------------------------------------------------------------------------ |
| `draw_sized(cmd_buf, text_style, text_flow_style, style, size)` | Required. Draws with the resolved content-box size                             |
| `draw(cmd_buf, text_style, text_flow_style)`                    | Fallback. By default, calls `draw_sized` with intrinsic size and default style |
| `popup(text_style, text_flow_style) -> Option<Popup>`           | Returns an open popup, such as select options                                  |
| `intrinsic_size() -> ContentSize`                               | Content-box size when CSS gives no size                                        |
| `preserves_intrinsic_aspect_ratio() -> bool`                    | Whether one dimension sets the other from the intrinsic ratio                  |
| `has_ratio_only() -> bool`                                      | Whether the node has only a ratio and no preferred size (such as SVG)          |
| `accepts_text_input() -> bool`                                  | Whether the node accepts keyboard and IME input                                |
| `set_focused(bool)` / `is_focused()`                            | Focus state                                                                    |
| `handle_text_input(InputTextEvent) -> bool`                     | Handles a text editing event                                                   |
| `is_composing()` / `composition_rect()`                         | IME composition state and the underlined rect                                  |
| `on_popup_pointer_event(PointerEvent) -> bool`                  | Handles pointer events inside the popup                                        |
| `dismiss_popup()`                                               | Closes the popup                                                               |
| `on_pointer_event(PointerEvent) -> bool`                        | Handles normal pointer events                                                  |
| `set_hovered(bool)` / `is_hovered()`                            | Hover state                                                                    |
| `set_checked(bool)`                                             | Sets the checked state from outside                                            |
| `needs_repaint() -> bool`                                       | Whether the visual state changed since the last check (consumes the flag)      |
| `role()` / `label()` / `value()`                                | Accessibility information and current value                                    |
| `is_disabled() -> bool`                                         | Whether the node is disabled                                                   |

Drawing commands use the **content-box coordinate system**. `(0, 0)` is the top-left of the content box.
The parent transform and clip handle positioning.

`draw_sized` is the primary path. It receives the CSS size and resolved style.
`draw` is the fallback when CSS information is not used.

### 3.2 Layout bridge (`custom_node_bridge.rs`)

`CustomNodeBridge` implements `ui_layout::CustomLayouter` and connects `CustomNode` to `ui_layout`.
It keeps the resolved `ui_layout::Style` at build time and returns the following based on `display.outer`.

| `display.outer` | Returned `LayoutBox`              |
| --------------- | --------------------------------- |
| `Block`         | `LayoutBox::BlockBox(BoxModel)`   |
| `Inline`        | `LayoutBox::InlineBox(InlineBox)` |
| `None`          | `LayoutBox::None`                 |

`measure()` works for every display value and is used for flex sizing and auto height.
Layout results are stored as `LayoutChild::Custom(CustomChild)` in the tree.
Drawing and hit testing read them through `LayoutChild::custom_result()`.

### 3.3 Size resolution (`inline_cache.rs`)

`resolve_border_box_size` finds the border-box size from CSS `width` / `height`, `box-sizing`,
`aspect-ratio`, `min` / `max` limits, and the intrinsic size.
It leaves content-box calculation to `ui_layout` and adds padding and border.

### 3.4 `NodeKind::Custom` (`layouter/types.rs`)

Replaced elements appear in the layout tree as follows.

```rust
NodeKind::Custom {
    node: Arc<dyn CustomNode>,
    scroll_x: bool,
    scroll_y: bool,
    scroll_offset_x: f32,
    scroll_offset_y: f32,
    style: ContainerStyle,
    layout_style: ui_layout::Style,
    text_style: TextStyle,
    text_flow_style: TextFlowStyle,
}
```

## 4. Build to draw

```
HTML DOM
  │ builder/mod.rs matches tags with ComponentRegistry
  ▼
Component creation (Arc<dyn CustomNode>)
  │ CustomNodeBridge::new / new_content
  ▼
LayoutNode + InfoNode (NodeKind::Custom)
  │ ui_layout::LayoutEngine::layout
  ▼
Placement result (LayoutBox + CustomChild)
  │ renderer_model::box_model::generate_draw_commands
  ├─ Block: draw_sized(cmd_buf, text_style, text_flow_style, layout_style, size)
  ├─ Inline: take the size from custom_result() box and span, then call draw_sized
  └─ Open popup: draw on top of page content
  ▼
Vec<DrawCommand> → platform::renderer
```

## 5. Input flow (`engine::input`)

`hit_test()` finds the hit path from `LayoutNode` and `InfoNode`.
If the target is `NodeKind::Custom`, pointer, keyboard, and IME events go to `CustomNode`.

```
Keyboard / IME / pointer
  ▼ engine::input
  ▼ hit_test → NodeKind::Custom
  ├─ focus_text_input → set_focused
  ├─ dispatch_text_input → handle_text_input
  ├─ dispatch_pointer → on_pointer_event
  └─ Popup open → on_popup_pointer_event / dismiss_popup
  ▼ Component state update
```

`InputTextEvent` and `PointerEvent` are platform-independent values.
`engine` does not reference `platform`.

## 6. Component list

`ComponentRegistry::new()` registers the tags `audio`, `button`, `canvas`, `img`, `input`, and `select`.
For `input`, the registry selects an implementation from the `type` attribute.

| Component                | File                | Main use                                           |
| ------------------------ | ------------------- | -------------------------------------------------- |
| `AudioComponent`         | `audio.rs`          | `<audio>` playback state and controls              |
| `ButtonComponent`        | `button.rs`         | `<button>`, `<input type="button\|submit\|reset">` |
| `CanvasComponent`        | `canvas.rs`         | `<canvas>` 2D drawing content                      |
| `ImageComponent`         | `image.rs`          | `<img>`; shows alt text when no image exists       |
| `InputTextComponent`     | `input_text.rs`     | Text input, IME, caret, and form submission        |
| `InputCheckboxComponent` | `input_checkbox.rs` | `<input type="checkbox">`                          |
| `InputRadioComponent`    | `input_radio.rs`    | `<input type="radio">`                             |
| `InputRangeComponent`    | `input_range.rs`    | `<input type="range">`                             |
| `InputHiddenComponent`   | `input_hidden.rs`   | `<input type="hidden">`; not drawn                 |
| `SelectComponent`        | `select.rs`         | `<select>` and the option popup                    |

Key properties:

- `ButtonComponent`: tracks hover and press state and requests repaint with `needs_repaint`.
- `ImageComponent`: has an intrinsic size and ratio and passes CSS limits to size resolution.
- `InputTextComponent`: manages value, caret, preedit, and undo/redo in `InputTextState`.
  An edit callback sends changes back to the DOM.
- `SelectComponent`: returns the open option list as `Popup`. The input layer handles hit testing and outside clicks.

## 7. Adding a new component

1. Add a struct that implements `CustomNode` under `components/`.
2. Add a module declaration in `components/mod.rs`.
3. Register a factory in `ComponentRegistry::new()` in `registry.rs`.
   The factory handles both the tag list and creation, so `builder/mod.rs` needs no change.
4. Take attributes, measurer, images, and write-back callbacks from `CustomNodeContext` when needed.
5. `NodeKind::Custom` already has shared drawing and input handling, so usually no further change is needed.

## 8. Design notes

- A component draws only its own content box. The parent transform handles position.
- `CustomNode` must implement `Send + Sync`.
- `engine` does not reference `platform`. Input and measurement use traits and value types.
- `ui_layout` is a git dependency pinned by revision. Do not update it casually.

## 9. Related documents

- [rendering-pipeline.md](./rendering-pipeline.md): page load to draw command generation
- [architecture.md](./architecture.md): layer structure and dependency direction
- [renderer.md](./renderer.md): the layer that draws `DrawCommand` on the GPU
- [render-process-flow.md](./render-process-flow.md): event loop and redraw
