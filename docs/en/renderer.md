# platform::renderer

`platform::renderer` is the layer that draws `Vec<DrawCommand>` on the GPU.
This document describes the GPU backend and the `DrawSink` implementation.
For the window event flow, see [render-process-flow.md](./render-process-flow.md).
For the flow from a page to draw commands, see [rendering-pipeline.md](./rendering-pipeline.md).

## 1. Module layout

| File                    | Role                                                                                        |
| ----------------------- | ------------------------------------------------------------------------------------------- |
| `draw_sink.rs`          | The `DrawSink` trait and `DrawError`, which define the destination for drawing results      |
| `gpu.rs`                | `GpuRenderer`, which uses `wgpu`. The default `DrawSink` implementation                     |
| `mesh.rs`               | `MeshBuilder`, which converts `DrawCommand` values into vertices, text sections, and images |
| `image.rs`              | `ImageRenderer`, which prepares and draws image textures                                    |
| `text/text_renderer.rs` | Text layout, glyph rasterization, and drawing                                               |
| `text/atlas.rs`         | Glyph cache (`GlyphAtlas`)                                                                  |
| `text/global_font.rs`   | Font system and extra font loading                                                          |
| `text_cache.rs`         | Cache for text measurement and layout                                                       |
| `text_measurer.rs`      | `PlatformTextMeasurer`, the implementation of `engine::bridge::text::TextMeasurer`          |
| `shader/*.wgsl`         | WGSL shaders for shapes, text, and images                                                   |

## 2. Startup and initialization

`GpuRenderer` has two startup paths.

- `GpuRenderer::new(window, font_path)`: draws to an OS window. It creates a `wgpu::Surface` from `Arc<Window>`.
- `GpuRenderer::offscreen(width, height)`: draws without a window. The headless `snapshot()` path uses this mode.

Startup initializes the renderer in this order.

1. Create the `wgpu::Instance` and `Surface`.
2. Acquire the GPU adapter, device, and queue.
3. Choose the surface format and size, then configure the surface.
4. Create the main shape pipeline.
5. Create `MeshBuilder`, `ImageRenderer`, and `TextRenderer` when needed.

The `ORINIUM_WGPU_BACKEND` environment variable selects the backend (`gl`, `vulkan`, `metal`, `dx12`, `primary`).
Without it, the renderer chooses a backend for the environment. For example, it prefers GL on WSLg with Wayland.

## 3. The DrawSink contract

The `browser` layer does not know `GpuRenderer` directly.
It passes draw commands through the `DrawSink` trait.

```rust
pub trait DrawSink {
    fn upload(&mut self, commands: &[DrawCommand]);
    fn present(&mut self) -> Result<(), DrawError>;
    fn resize(&mut self, size: (u32, u32));
    fn set_scale_factor(&mut self, scale_factor: f64);
}
```

- `upload` records the commands and prepares the next frame. It does not present.
- `present` draws the recorded commands and shows the result.
- `resize` and `set_scale_factor` report a new drawable size and display scale.
- Failures are reported as `DrawError::Surface` or `DrawError::Rejected`.

Because `upload` and `present` are separate, a sink can record without a window, or draw offscreen.
The default implementation is `GpuRenderer`. `platform::system::App` owns one sink per window.

## 4. From commands to pixels

```
DrawCommand stream
  │  DrawSink::upload
  ▼
GpuRenderer::parse_draw_commands
  ├─ MeshBuilder::build
  │    ├─ Pushes and pops transforms and clips
  │    ├─ Converts Fill into vertices (triangles)
  │    ├─ Converts DrawText into text sections
  │    └─ Converts image fills into image items
  ├─ Updates the vertex buffer
  ├─ ImageRenderer::prepare prepares image textures
  └─ TextRenderer::queue registers text sections
       │
       ▼
DrawSink::present
  └─ GpuRenderer::render
       ├─ Acquires a frame from the surface
       └─ render_view
            ├─ Draws shapes with the main pipeline
            ├─ Draws image items in order
            └─ Draws text sections in order
                 │
                 ▼
             Display
```

`MeshBuilder` also builds a `DrawItem` list.
`DrawItem` preserves the order of shapes, text, and images, and `render_view` draws in that order.

## 5. Shapes and clipping

- Transforms are stacked by `PushTransform` and `PopTransform`.
- Clips are stacked by `PushClip` and `PopClip`.
- A fill path is split into triangles, and a solid or gradient color is put on each vertex.
- Clips are intersected with the screen rectangle, and vertices outside the clip are clipped.
- `DrawCommand::SystemUi` is not drawn currently.

## 6. Text

- `PlatformTextMeasurer` measures text width and height during layout.
- `TextRenderer` caches font selection and shaping for each text section.
- Glyphs are rasterized and uploaded to `GlyphAtlas`.
- Gradient text and text outside the screen are culled when needed.
- `text/global_font.rs` shares the font system.

## 7. Images

- `ImageRenderer` prepares a texture and bind group for each image item.
- `ImageRenderer::prepare` creates and uploads textures.
- `draw_at` draws the matching image item.

## 8. Headless drawing

A renderer created by `GpuRenderer::offscreen` can call `snapshot(commands)`.
`snapshot` draws to an offscreen texture, reads the pixels back, and returns an `RgbaImage`.
The Chrome comparison uses this path. For the steps, see [site-compatibility.md](./site-compatibility.md).

## 9. Related documents

- [render-process-flow.md](./render-process-flow.md): event loop and redraw flow
- [rendering-pipeline.md](./rendering-pipeline.md): page load to draw command generation
- [architecture.md](./architecture.md): layer structure and dependency direction
- [components.md](./components.md): `engine::ui` custom components
