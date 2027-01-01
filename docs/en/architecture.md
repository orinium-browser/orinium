# Orinium Browser Architecture

This document explains the layer structure and dependency direction.
Processing flows are split into separate documents by purpose.

| What you want to know                                         | Document                                           |
| ------------------------------------------------------------- | -------------------------------------------------- |
| Page fetch, CSS, scripts, layout, and draw command generation | [rendering-pipeline.md](./rendering-pipeline.md)   |
| Window event loop and redraw                                  | [render-process-flow.md](./render-process-flow.md) |
| GPU renderer and `DrawSink`                                   | [renderer.md](./renderer.md)                       |
| `engine::ui` replaced-element components                      | [components.md](./components.md)                   |
| Development commands and tests                                | [DEVELOP.md](./DEVELOP.md)                         |
| Live-site checks and limits                                   | [site-compatibility.md](./site-compatibility.md)   |

## 1. Overall structure

```
User Input
   │
   ▼
platform::system::App (winit)
   │ BrowserHost
   ▼
browser::core (BrowserApp, BrowserUi, Tab)
   │ FetchRequest
   ▼
platform::network / BrowserResourceLoader
   │ HTML bytes
   ▼
engine::html::parser
   │ DOM Tree
   ▼
engine::layouter (builder, css_resolver)
   │ InfoNode + LayoutNode
   ▼
engine::renderer_model + browser::core::ui::BrowserRenderer
   │ Vec<DrawCommand>
   ▼
platform::renderer::DrawSink (GpuRenderer)
   │ upload / present
   ▼
Window Frame
```

For the detailed order, see [rendering-pipeline.md](./rendering-pipeline.md) and
[render-process-flow.md](./render-process-flow.md).

## 2. Responsibilities of each layer

| Layer                      | Main modules                                                                                | Role                                                                                                          |
| -------------------------- | ------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------- |
| **Application**            | `main.rs`, `examples/tests.rs`                                                              | Entry point, CLI, and process management (`ProcessHandler`).                                                  |
| **browser::core**          | `src/browser/core/` {`app`, `tab`, `command`, `ui/`, `webview/`, `resource_loader`}         | Orchestration layer that integrates the system: app startup, tab management, page processing, UI composition. |
| **engine::html / css**     | `src/engine/html/` and `src/engine/css/`                                                    | Tokenization, parsing, and construction of DOM/CSSOM.                                                         |
| **engine::layouter**       | `src/engine/layouter/` {`builder`, `css_resolver`, `text_layouter`, `types`}                | Layout computation from HTML/CSS; produces InfoNode/LayoutNode trees.                                         |
| **engine::renderer_model** | `src/engine/renderer_model/` {`box_model`, `draw_command`, `geom`, `path`}                  | Logical rendering layer that generates `DrawCommand` values from layout results.                              |
| **engine::bridge**         | `src/engine/bridge/` {`text`, `audio`}                                                      | Port (trait) definitions on the boundary between engine and platform: text measurement and audio playback.    |
| **platform::renderer**     | `src/platform/renderer/` {`gpu`, `glyph/`, `text/`, `image`, `scroll_bar`, `text_measurer`} | GPU abstraction (`wgpu`-based): actual drawing, font and texture management.                                  |
| **platform::network**      | `src/platform/network/`                                                                     | TCP/TLS communication, HTTP handling, cache and cookie management (may run in a separate process).            |
| **platform::system**       | `src/platform/system/` {`app`, `shell`}                                                     | OS window and event loop (`winit`) management. `shell` defines the `BrowserHost` port.                        |
| **platform::io**           | `src/platform/io/`                                                                          | OS-dependent I/O abstractions: files, configuration, and so on.                                               |
| **platform::audio**        | `src/platform/audio/`                                                                       | Audio playback (`cpal` / `symphonia`-based). `PlatformAudioSink` provides the engine implementation.          |

## 3. Simple execution flow

This is the broad flow across layers.
For the detailed steps, see [rendering-pipeline.md](./rendering-pipeline.md).

```mermaid
sequenceDiagram
    participant Shell as platform::system::App
    participant UI as browser::core (Tab/WebView)
    participant Net as platform::network
    participant Engine as engine (html/css/JS/layouter)
    participant Draw as engine::renderer_model + BrowserRenderer
    participant Sink as platform::renderer::DrawSink

    Shell->>UI: WindowEvent
    UI->>Net: FetchRequest
    Net-->>UI: HTML / subresources
    UI->>Engine: DOM, CSS, scripts, layout task
    Engine-->>UI: InfoNode + LayoutNode
    UI->>Draw: Layout result
    Draw-->>UI: Vec<DrawCommand>
    UI->>Sink: upload / present
    Sink-->>Shell: Show in window
```

For window events and redraw details, see [render-process-flow.md](./render-process-flow.md).
For GPU work, see [renderer.md](./renderer.md).

## 4. Dependency direction and inversion

Dependencies point inward, toward the domain core:

```
browser  →  platform  →  engine
   └──────────────────→  engine
```

- `engine` is the innermost layer (the domain core). It depends only on
  external crates and Rust std, and never performs I/O.
- `platform` (adapters) may reference `engine`: it implements the engine-declared
  ports and consumes engine data types.
- `browser` (orchestration) may reference both `platform` and `engine`.
- No layer may reference an outer layer; in particular `engine` must never
  reference `platform`, and `platform` must never reference `browser`.
- Cyclic dependencies are forbidden.

> [!NOTE]
> The `engine` layer must not reference the `platform` layer.
> The `platform` layer must not reference the `browser` layer either.

### Dependency direction diagram

```
┌─────────────────────┐
│ browser::core       │
│ (app, tab, command) │
└──────┬───────┬──────┘
       │       │
       ▼       │
┌──────────────┴──────┐
│ platform            │
│ (renderer, network, │
│  system, io, audio) │
└──────────┬──────────┘
           ▼
┌─────────────────────┐
│ engine              │
│ (html, css, layouter,│
│  renderer_model     │
│  tree, input, ui,   │
│  bridge)            │
└─────────────────────┘
```

- Arrows indicate dependency direction (who depends on whom).
- Outer layers point inward; the core depends on nothing inside the crate.
- `engine` does NOT depend on `platform`; it only depends on external crates and Rust std.
- `platform` DOES depend on `engine` (port implementations and shared data types).

### Pass only lower-layer-owned types across boundaries

When a higher layer passes something to a lower layer, the type must be owned by the lower layer.
Otherwise the lower layer learns the internal structure of the higher layer, and the dependency reverses.

Define boundaries as ports (traits). Lower layers implement them, and higher layers inject them.

| Port                                                    | Defined by | Implemented by           | Injected by                    |
| ------------------------------------------------------- | ---------- | ------------------------ | ------------------------------ |
| `engine::bridge::text::TextMeasurer`                    | engine     | platform                 | browser                        |
| `engine::bridge::audio::AudioSink` / `AudioSinkFactory` | engine     | platform                 | browser (via `LayoutTask`)     |
| `platform::system::shell::BrowserHost`                  | platform   | browser                  | browser (`App::new`)           |
| `platform::renderer::draw_sink::DrawSink`               | platform   | platform (`GpuRenderer`) | platform (`WindowState::sink`) |

`platform::system::App` does **not** own `BrowserApp`. It owns `Box<dyn BrowserHost>`.
It does not receive `BrowserUi` as window content. It receives only window geometry (`WindowGeometry`).

### Drawing passes only through `DrawSink`

The browser layer only generates `DrawCommand` values. **The sink draws them.**
The browser layer passes `&mut dyn DrawSink`, not `&mut GpuRenderer` through the call chain.
This way the browser layer does not assume that drawing happens on a `wgpu` surface.
Changing `WindowState::sink` switches to an offscreen, remote, or recording sink.

`upload` (record and upload) and `present` (draw and show) are separate
so a sink can record without presenting.

### Mechanical check

`scripts/check_layering.sh` checks these rules, and CI runs it.
It exits with a non-zero status when it finds a forbidden reference, including in doc comments.

## 5. Related documents

- [rendering-pipeline.md](./rendering-pipeline.md): page load to draw command generation
- [render-process-flow.md](./render-process-flow.md): event loop and redraw
- [renderer.md](./renderer.md): GPU renderer and `DrawSink`
- [components.md](./components.md): `engine::ui` custom components
- [DEVELOP.md](./DEVELOP.md): development commands
- [site-compatibility.md](./site-compatibility.md): live-site check status

<!--
Events propagate from higher layers to lower layers. Lower layers never reference higher layers.
Use Callback / Channel when data must flow back.
-->
