# Window Loop and Drawing Flow

This document explains the flow from the OS event loop to the screen.
For page loading, CSS, scripts, and layout, see [rendering-pipeline.md](./rendering-pipeline.md).
For GPU drawing internals, see [renderer.md](./renderer.md).

## 1. Startup

```rust
let mut tab = Tab::default();
tab.navigate("resource:///test/test.html".parse()?);

let mut browser = BrowserApp::default();
browser.set_default_ui(BrowserUi::with_tab(tab));
browser.run()?;
```

`BrowserApp::run()` creates `platform::system::App` and starts the `winit` event loop.
`platform::system::App` talks to `BrowserApp` through the `BrowserHost` trait.

```
main
 └─ BrowserApp::run
     └─ platform::system::App::new(Box<dyn BrowserHost>)
         └─ EventLoop::run_app
             └─ App::resumed
                 ├─ GpuRenderer::new(window, font_path)
                 └─ BrowserHost::open_window(window_id, geometry, ...)
```

## 2. Event loop flow

```
OS / winit
  │ WindowEvent
  ▼
platform::system::App::window_event
  └─ BrowserHost::handle_window_event(window_id, event, sink)
       └─ BrowserApp::handle_window_event
            ├─ BrowserUi::handle_window_event
            │    ├─ Handles input, scroll, resize, and IME
            │    └─ Calls BrowserUi::redraw for RedrawRequested
            └─ BrowserApp::tick
                 ├─ Collects network results
                 ├─ Advances all tabs with BrowserUi::tick
                 └─ Sends fetch requests to BrowserResourceLoader
  │ ShellCommand
  ▼
App handles the ShellCommand
  ├─ RequestRedraw -> window.request_redraw()
  ├─ RenameWindowTitle -> window.set_title(...)
  ├─ SetCursorIcon / SetImeAllowed
  ├─ OpenNewWindow -> create_window(...)
  └─ Exit -> closes the window
```

`platform::system::App` handles only `ShellCommand`, which `platform` defines; it does not handle `BrowserCommand`.
This boundary keeps the event loop from knowing `browser` types.

## 3. Redraw triggers

A redraw starts in one of these cases.

- Input or page work returns `BrowserCommand::RequestRedraw`.
- The OS sends `WindowEvent::RedrawRequested`.
- `about_to_wait` receives true from `BrowserHost::poll_window` (animations and audio updates).
- The window is resized or the display scale changes.

## 4. Drawing one frame

```
BrowserUi::redraw(sink)
  └─ BrowserRenderer::redraw(&mut tabs, active_tab, sink)
       ├─ BrowserRenderer::rebuild
       │    ├─ Computes the chrome content rect
       │    ├─ Tab::draw generates page DrawCommand values
       │    ├─ Chrome::draw adds tabs and other chrome
       │    └─ ContextMenu::draw adds the menu
       ├─ DrawSink::upload(commands)
       └─ DrawSink::present()
            └─ GpuRenderer::render() (the default sink)
```

- `Tab::draw` runs placement again if the viewport size changed.
- Page draw commands sit inside a clip and translation, so they do not overlap the chrome.
- `DrawSink::upload` only prepares drawing. `present` shows the frame.
- If `present` fails, the browser logs the error and keeps running.

## 5. Window changes

- `WindowEvent::Resized`: `BrowserUi` updates the draw size, calls `sink.resize`, and redraws.
- `WindowEvent::ScaleFactorChanged`: calls `sink.set_scale_factor`, updates logical pixels, and redraws.
- A new window is created by `App::create_window` from `ShellCommand::OpenNewWindow`.

## 6. Entry points for testing

- To inspect draw commands headlessly, use `examples/tests` commands such as `dump_draw_command` ([DEVELOP.md](./DEVELOP.md)).
- To run the drawing path without a GPU, replace the sink with a test `DrawSink` implementation ([renderer.md](./renderer.md)).
- To check the real event loop and window, start the GUI app.

## 7. Related documents

- [rendering-pipeline.md](./rendering-pipeline.md): page load to draw command generation
- [renderer.md](./renderer.md): GPU renderer and `DrawSink`
- [architecture.md](./architecture.md): layer structure and dependency direction
- [components.md](./components.md): `engine::ui` custom components
- [DEVELOP.md](./DEVELOP.md): development test commands
