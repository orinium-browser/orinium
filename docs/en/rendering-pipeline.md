# Page Rendering Pipeline

This document explains how Orinium goes from a URL to pixels on the screen, phase by phase.
It covers the current implementation in `src/browser/core/` and `src/engine/`.

## 1. Overall flow

```
URL
 │
 ▼
Tab::navigate  ──►  Fetch HTML (BrowserApp / ResourceLoader)
                         │
                         ▼
                    Parse HTML (PageLoader::load_html)
                         │
              ┌──────────┼──────────┐
              ▼          ▼          ▼
        Resolve CSS   Run JS     Fetch image, audio, iframe
   (Batch / Incremental)(normal / defer / module)
       CSS worker     JS thread    ResourceLoader → decode
              └──────────┼──────────┘
                         ▼
              DOM snapshot (DomSnapshot)
                         │
                         ▼
              Build layout (layout worker)
              CSS cascade → InfoNode + LayoutNode
                         │
                         ▼
              Place, scroll, animate (UI thread)
                         │
                         ▼
              Generate DrawCommand (renderer_model)
                         │
                         ▼
              DrawSink (GPU renderer) → screen
```

Processing does not run from start to finish inside one function.
`Tab::tick()` → `WebView::tick()` runs repeatedly and collects results from work in progress.

## 2. Components and roles

`WebView` is the entry point to the pipeline.
Its state is split into four components.

| Component          | File                   | Role                                                                                       |
| ------------------ | ---------------------- | ------------------------------------------------------------------------------------------ |
| `PageLoader`       | `webview/loader.rs`    | Page-load phase, HTML parsing, CSS application, script progression                         |
| `ResourcePipeline` | `webview/resources.rs` | Organizes fetch requests for images, audio, scripts, iframes, and `fetch()`; keeps results |
| `LayoutEngine`     | `webview/layout.rs`    | Layout requests, applying layout results, placement, scrolling, animations                 |
| `ScriptRuntime`    | `webview/script.rs`    | Communication with the background JS thread, task ordering, DOM sync                       |

`WebView` itself (`webview/mod.rs`) coordinates these components in order.
`webview/fetch.rs` routes fetch results to the handler for each resource kind.

Outside the WebView, these layers run:

- `Tab` (`browser/core/tab.rs`): holds one tab's state and converts `WebView` tasks into `TabTask` values.
- `BrowserUi` (`browser/core/ui/`): manages tabs, input, and chrome (tab bar and so on).
- `BrowserApp` (`browser/core/app.rs`): sends network fetches, delivers results, and requests redraws.
- `BrowserResourceLoader` (`browser/core/resource_loader.rs`): fetches HTTP / HTTPS / `resource:///` / `data:` / `file:`.

## 3. One tick

`Tab::tick()` runs every frame in this order:

1. Call `WebView::tick()`.
2. `WebView::tick()` processes in this order:
   1. Advance the current page-load phase with `PageLoader::tick_page()`.
   2. Collect completed results from the JS thread (`try_apply_js_results`).
   3. Collect script-driven fetch requests into `WebViewTask::Fetch`.
   4. Add CSS `@import` targets and unfetched images to the fetch list.
   5. Collect decoded images and relayout when needed.
   6. Send due timers to the JS thread.
   7. Apply completed layout results (`try_apply_layout_results`).
   8. Send scroll events to the JS thread.
   9. If no layout is pending, release layout-waiting scripts and notify decoded images.
   10. Sync DOM write-backs, such as form edits, to the JS thread.
   11. Sample the current animation values.
   12. Send the `load` event when its conditions are met.
3. Convert each `WebViewTask` into a `TabTask` and return it to `BrowserUi` / `BrowserApp`.
4. Return `NeedsRedraw` when a redraw is needed.

`WebViewTask` has these kinds:

- `AskTabHtml`: requests the first HTML fetch.
- `Fetch { url, kind }`: requests CSS, scripts, images, audio, iframes, modules, `fetch()`, and so on.
- `Navigate { url, post_body }`: requests a page navigation, such as a form submission.
- `DevToolsRequest`: forwards a DevTools inspection request.

## 4. Page load phases

`PageLoader` keeps the page-load progress in `PagePhase`.

```
Init
 └─ Emits AskTabHtml
     ▼
BeforeHtmlParsing
 └─ HTML arrives; parse and initialize JS
     ▼
HtmlParsed
 ├─ Request the first layout
 ├─ Request external CSS when present
 │    ▼
 │  CssPending (wait for fetch and Incremental results)
 │    ├─ Wait for Batch result ──► CssProcessing
 │    └─ All CSS results are ready ──► CssApplied
 └─ No external CSS ──► CssApplied
     ▼
CssApplied
 ├─ Run normal scripts (inline / external) in order
 ├─ Fetch and wait for defer / module / async in parallel
 └─ Wait for defer / module execution and DOMContentLoaded
     ▼
ScriptApplied
 └─ All script execution and waiting is done
```

### 4.1 HTML arrival and parsing

When `Tab::deliver_fetch` receives HTML, it calls `Tab::on_fetch_succeeded_html`.
`PageLoader::load_html` does the following:

1. Records the scroll target from the URL fragment.
2. Parses HTML into a DOM.
3. Extracts the lists of stylesheets, images, audio, and scripts.
4. When scripts are enabled, creates a DOM snapshot and starts the JS thread.
5. Adds inline CSS to the CSS resolution list.
6. Moves the phase to `HtmlParsed`.

HTML parsing uses `parse_html`. The JavaScript setting changes how `<noscript>` is handled during parsing.

### 4.2 Applying CSS

Each fetched external CSS file goes to `PageLoader::accept_stylesheet`.
This step separates `@import` rules and adds the imported CSS files to the fetch list.
It also registers image URLs in the CSS with `ResourcePipeline`.

```
External CSS arrives
  │
  ▼
accept_stylesheet
  ├─ Register image URLs in the CSS
  ├─ Separate @import
  ├─ When @import exists, fetch targets (Deferred until all arrive)
  └─ Without @import, finalize the body
       │
       ▼
apply_stylesheet
  │
  ├─ css_strategy = Batch
  │    ├─ Add to loaded_css
  │    ├─ Wait for all external CSS
  │    ├─ Send all files to the CSS processor at once
  │    └─ Apply one result ──► CssApplied
  │
  └─ css_strategy = Incremental
       ├─ Send one file at a time to the CSS processor
       ├─ Apply each result with apply_resolved_styles_and_relayout
       └─ All results applied ──► CssApplied
```

There are two application strategies:

- `Batch`: wait for all external CSS, then process it at once.
  The phase moves `CssPending` → `CssProcessing` → `CssApplied`.
- `Incremental`: process each file as it arrives.
  The phase stays `CssPending` and applies results as they arrive.

The CSS processor runs on a background thread.
When a result returns, `LayoutEngine::apply_resolved_styles_and_relayout` adds it to the resolved styles and runs layout again.
Dynamically added `<style>` / `<link>` elements use `CssSink::Dynamic(node_id)`.
They do not use the two strategies. They resolve styles and relayout immediately, then send the `load` event.

### 4.3 Running scripts

When CSS application finishes, `PageLoader::advance_classic_scripts` processes scripts in order.
Each script kind has a different fetch and run timing.

```
advance_classic_scripts
  │
  ├─ Once at the start: begin fetching non-blocking scripts (defer / async / module)
  │
  ├─ Normal script (no attribute)
  │    ├─ inline: send directly to the JS thread, then continue to the next script
  │    └─ external: begin fetch and stop
  │         └─ On arrival, drop if out of order; otherwise run and continue
  │
  ├─ External defer
  │    ├─ Begin fetch early
  │    ├─ On arrival, keep the run task by index
  │    └─ After normal scripts, run in document order
  │
  ├─ module (Defer by default; Async with async attribute)
  │    ├─ Send LoadModule to the JS thread
  │    │    └─ Resolve dependency modules with JsModule fetches
  │    ├─ If Defer, keep the result by index
  │    ├─ If Defer, run after normal scripts in document order
  │    └─ If Async, run as soon as ready without waiting for order
  │
  ├─ async (has async attribute)
  │    ├─ Begin fetch early
  │    └─ Run on arrival without waiting for order
  │
  ├─ import map
  │    └─ Register with the JS thread
  │
  └─ When all pending defer / module work is done
       ├─ Send DOMContentLoaded
       └─ Move to ScriptApplied
```

- A normal external script requests a fetch and blocks later scripts until it arrives.
- `defer` / `module` scripts begin fetching early and run in document order after normal scripts.
- A `module` is normally treated as `Defer` and fetches dependencies with `FetchKind::JsModule`.
  A module with `async` is treated as `Async`.
- An `async` script runs on arrival without waiting for run order.
- An inline script goes directly to the JS thread.
- An import map is registered with the JS thread as module resolution configuration.
- `ResourcePipeline::schedule_dynamic_scripts` manages fetch and run for dynamically added scripts.

JS runs on a separate thread and exchanges commands and results with the UI thread through channels.
When JS changes the DOM, the result carries a DOM snapshot back.
The UI thread receives it, checks the DOM version and inline style changes, and decides whether to relayout.

## 5. Fetch and delivery

Fetch requests go through this path:

```
WebView::tick
  └─ WebViewTask::Fetch
       └─ Tab::tick → TabTask::Fetch
            └─ BrowserUi::tick
                 └─ BrowserApp::tick → BrowserResourceLoader
                      │
                      ▼
               Network / local loading
                      │
                      ▼
BrowserApp::handle_network_messages
  └─ BrowserUi::deliver_fetch
       └─ Tab::deliver_fetch
            ├─ HTML / FormPost / JavaScript: handled by Tab
            └─ Others: routed by WebView::on_resource_fetched(_failed)
```

`Tab::deliver_fetch` checks the fetch generation.
If an old page's fetch result arrives after navigation, the result is dropped.

`FetchKind` has these main kinds:

| Kind                                          | Main handler                                                      |
| --------------------------------------------- | ----------------------------------------------------------------- |
| `Html`, `FormPost`                            | HTML parsing and page-load resumption                             |
| `Css`                                         | External CSS application and `@import` resolution                 |
| `CssImport`                                   | Application of an `@import` CSS file                              |
| `Script`, `JsModule`                          | Script execution or module resolution                             |
| `DynamicScript`, `DynamicCss`, `DynamicImage` | Loading elements added by JS                                      |
| `Image`                                       | Sent to the image decoder; relayout after completion              |
| `Audio`                                       | Stored as audio data                                              |
| `Iframe`                                      | Creates a separate iframe document and passes it to JS and layout |
| `JavaScript`                                  | `fetch()` response; returned to the JS thread after CORS check    |

Image decoding runs in the background.
When decoding finishes, `ResourcePipeline::try_apply_decoded_images` collects it and updates layout.

## 6. Layout

Layout has two main stages.

### 6.1 Building the tree in the background

`LayoutEngine::update_layout` creates a DOM snapshot and passes it to `LayoutProcessor`.

1. If the DOM has not changed, reuse the cached `DomSnapshot`.
2. Put media environment (viewport, color scheme), resolved styles, images, audio, interaction state, and so on into a `LayoutTask`.
3. The layout worker runs the CSS cascade, text measurement, table layout, and so on, and creates `InfoNode` and `LayoutNode`.
4. When a new task arrives, the worker skips older task work and processes only the newest task.
5. The result returns to the UI thread with a version number.

`LayoutProcessor` caches the CSS rule set and selector match results on the worker side.
It reuses them while the style version and DOM version are unchanged.

### 6.2 Placement and finishing on the UI thread

When `try_apply_layout_results` receives a new result, it does the following:

1. Carries scroll offsets over from the old layout.
2. Keeps `InfoNode` and `LayoutNode`.
3. Advances `GeometryHub` and the redraw flag.
4. Runs placement (`position_layout_if_needed`).
5. Corrects grid, inline, table, text, and anchor placement.
6. Sends geometry to the JS thread (`JsLayoutMetrics`).

Scrolling, window resizing, color scheme changes, and hover / click state changes also trigger relayout.

## 7. Drawing

When a redraw is needed, `BrowserRenderer::rebuild` runs.

1. Call `Tab::draw` for the active tab.
2. `Tab::draw` runs placement again for the viewport size when needed.
3. `renderer_model::generate_draw_commands` creates `Vec<DrawCommand>` from `LayoutNode` and `InfoNode`.
4. Add chrome and context menu commands before and after the page.
5. Pass the commands to `DrawSink::upload` and show them with `DrawSink::present`.

`DrawCommand` is an abstract drawing instruction such as rectangles, text, images, paths, clips, and transforms.
The `browser` layer does not know the GPU implementation.
The `platform::renderer` `DrawSink` implementation performs the actual drawing.

## 8. Input and DOM write-back

Mouse, keyboard, and scroll input goes from `BrowserUi` to `Tab` and `WebView`.

- Hit testing finds the target DOM node for clicks and pointer movement.
- If a target exists, update hover / active state and relayout when needed.
- If a JS event handler exists, send `Click` or an element event with the DOM id to the JS thread.
- DOM changes from the UI, such as form value changes, go to the JS thread through the write-back queue (`UpdateDom`).
- JS changes return as a DOM snapshot and update the UI-side DOM.

Scroll offset changes go to the JS thread as `scroll` events.
A URL fragment move applies to the scroll position after layout completes.
`AnimationRuntime` computes current animation values and passes them to layout as overrides.

## 9. Navigation and cleanup

When `Tab::navigate` or `WebView::load_url` runs, the current page state is discarded.

- `PageLoader::reset_for_navigation`: resets phase, DOM, CSS, and script list.
- `ResourcePipeline::reset_for_navigation`: clears pending fetch lists.
- `LayoutEngine::reset`: resets layout results, caches, scroll offsets, and so on.
- `ScriptRuntime::teardown`: stops the JS thread.
- The tab advances its generation number so old fetch results are ignored.

A script-driven navigation, such as a form submission, returns as `WebViewTask::Navigate` to `Tab` and starts the new page load with the same steps.

## 10. Debug and measurement entry points

- `WebView::is_ready_for_snapshot`: checks whether scripts, fetches, image decoding, and layout are all settled. Tests use it for waiting.
- `WebView::inspect` / `Tab::inspect`: lets DevTools inspect the DOM, layout, styles, and so on.
- `WebView::set_js_tracing`: collects JS execution traces.
- `PageLoader` and `LayoutEngine` record HTML parse, DOM snapshot, style resolution, and other times with `perf_scope!` / `profile_log!`.
- The `examples/tests` development harness checks DOM parsing, layout, and drawing headlessly.

## 11. Related files

For layer structure and dependency direction, see [architecture.md](./architecture.md).
For GPU drawing details, see [renderer.md](./renderer.md).
For replaced-element components, see [components.md](./components.md).
For development commands, see [DEVELOP.md](./DEVELOP.md).

| File                                     | Content                                                                  |
| ---------------------------------------- | ------------------------------------------------------------------------ |
| `src/browser/core/webview/mod.rs`        | `WebView`, `WebViewTask`, `FetchKind`, `PagePhase`, tick processing      |
| `src/browser/core/webview/loader.rs`     | `PageLoader`, HTML parsing, CSS / script progression, CSS import parsing |
| `src/browser/core/webview/resources.rs`  | `ResourcePipeline`, organizing fetch requests, pending image decodes     |
| `src/browser/core/webview/layout.rs`     | `LayoutEngine`, snapshot cache, placement, scrolling, animations         |
| `src/browser/core/webview/script.rs`     | `ScriptRuntime`, send and receive with the JS thread                     |
| `src/browser/core/webview/fetch.rs`      | Routing fetch results                                                    |
| `src/browser/core/tab.rs`                | `Tab`, `TabTask`, receiving and delivering fetch results                 |
| `src/browser/core/ui/mod.rs`             | `BrowserUi`, input handling, collecting fetch tasks                      |
| `src/browser/core/ui/renderer.rs`        | Drawing chrome and pages, sending to `DrawSink`                          |
| `src/browser/core/app.rs`                | Sending network requests and delivering results                          |
| `src/engine/layouter/processor.rs`       | Layout worker                                                            |
| `src/engine/renderer_model/box_model.rs` | `DrawCommand` generation                                                 |
| `src/engine/js/processor.rs`             | JS thread task processing                                                |

## 12. Related documents

- [architecture.md](./architecture.md): layer structure and dependency direction
- [render-process-flow.md](./render-process-flow.md): window event loop and redraw
- [renderer.md](./renderer.md): GPU renderer and `DrawSink`
- [components.md](./components.md): `engine::ui` custom components
- [DEVELOP.md](./DEVELOP.md): development commands and tests
- [site-compatibility.md](./site-compatibility.md): live-site checks and limits
