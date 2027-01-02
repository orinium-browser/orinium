# GitHub and X Compatibility Checks

We track creating a GitHub Pull Request and reading the X timeline as operations for deciding whether Orinium is usable every day. On live sites, we check fetching public pages while logged out, running JavaScript, updating the DOM, and producing the layout tree. Operations after login are not checked yet.

This document covers only live-site check procedures and results.
For basic development commands, see [DEVELOP.md](./DEVELOP.md).
For how the pipeline works, see [rendering-pipeline.md](./rendering-pipeline.md).
For the drawing layer, see [renderer.md](./renderer.md).

## Reproducible checks

| Command                                                                                  | What it checks                                                                                                                                                                                                                        |
| ---------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `cargo test --locked --test module_script_test`                                          | With a WebView whose network is simulated, checks module dependencies, Import Map, async load order, streams, attribute operations, CSS rule editing, and URL parameter iteration.                                                    |
| `cargo run --locked --example drive -- https://github.com/orinium-browser/orinium/pulls` | Loads external scripts and dependency modules on the public PR list, and records execution errors and DOM updates.                                                                                                                    |
| `cargo run --locked --example drive -- https://x.com/`                                   | Tracks logout-page initialization on the public X top page.                                                                                                                                                                           |
| `cargo test --locked --test site_document_test -- --ignored --nocapture`                 | Accesses [Orinium's public PR list](https://github.com/orinium-browser/orinium/pulls) and [the X top page](https://x.com/) over HTTPS, and checks HTTP status, title, and the initial DOM element count. External scripts do not run. |
| `cargo security-audit --dynamic-only`                                                    | Uses a normal-permission tab and loopback HTTP to check same-origin form submission, cookie updates, cross-origin transfer, Fetch, XMLHttpRequest, and DOM updates.                                                                   |
| `cargo security-audit`                                                                   | Runs the dynamic tests plus browser security regression tests and RustSec dependency matching.                                                                                                                                        |

`drive` does not use a profile and calls network processing directly from the WebView. It sends no requests other than form POST and GET from JavaScript. `skipped-write` is the number of JavaScript requests stopped by this check. `RUST_LOG=ytprobe=info` shows the stopped request method and destination origin. `js-fetch` includes module fetch requests and does not mean successful count. Even when the exit code is 0, check `JS errors` and `Module script failed`, and check that the target elements remain in the DOM.

[The simulated-site test](../../src/browser/core/app/security_scenarios.rs) submits a title and body with Japanese text, receives a 303 response, and moves to a new page. It reads JSON with a relative URL from the transfer destination and checks that the first item is reflected in the DOM. The server uses a new port each time and handles only test values.

## Drawing comparison with Chrome

Pass the same HTML and CSS to both browsers and measure the difference. Remove scripts and external images, and embed stylesheets in the HTML. In Chrome, use light mode, device scale factor 1, and hidden scroll bars, and save only the visible viewport as PNG.

```powershell
cargo run --locked --example css_pixels -- page.html chrome.png target/pixels
```

Orinium disables JavaScript and draws at the same size as the reference PNG. `target/pixels/orinium.png` is the actual output. Red pixels in `target/pixels/diff.png` are pixels where at least one RGB component differs. Standard output shows the difference count and ratio. The exit code is 0 for an exact match and 1 when differences exist. External image fetches are skipped, and their count goes to standard error. Differences also include font and rendering environment differences.

## Check results on December 15, 2026

We fetched public pages while logged out. Usually we set `DRIVE_RUN_SECS=28`; GitHub was checked again at 42 seconds. X headings were read with `DRIVE_EVAL` during startup as well. Results vary with the delivered JavaScript and network conditions.

| Page                  | Observed behavior and remaining issues                                                                                                                                                                                                                                                                                                                                |
| --------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| GitHub public PR list | After React started, the headings and links for [#190](https://github.com/orinium-browser/orinium/pull/190) and [#189](https://github.com/orinium-browser/orinium/pull/189) remained. Inside `react-app` there were 10 links and 12 buttons; we checked 4 times up to 60 seconds after the first measurement. The test tool stopped 1 POST to `collector.github.com`. |
| GitHub PR #190        | Opened the detail URL directly and checked the title, 3 comment bodies, and links to changed files. Exceptions occurred in `relative-time` `format`, iteration processing, and the `pull-requests` module constructor.                                                                                                                                                |
| X top page            | Confirmed the heading "Happening now.", 1 form, and 2 input fields in the DOM. Before and after the PixiByte Symbol fix, the console showed an exception calling `t` on an undefined value. Post display is not confirmed.                                                                                                                                            |

The PR list disappeared because PixiByte returned `Symbol.for("react.strict_mode")` as a string, and React passed it to `document.createElement()` as an element name. To detect recurrence, we added a case to [the WebView test](../../tests/module_script_test.rs) that distinguishes a Symbol imported from another module from an HTML tag name.

### Official WPT excerpt

We ran pages starting with `po-`, `observer-buffered-false`, and `supportedEntryTypes` from the official WPT `performance-timeline/`. 13 of 27 pages succeeded, and 12 Worker pages were skipped. `po-observe.html` and `po-resource.html`, which record image fetches, timed out at 4.4 seconds. All 30 subtests that returned results succeeded.

Registered custom elements can be constructed directly with `new`, and adding them to the DOM does not run their constructor again. Even when a script creates an element with `document.createElement()` and a base class calls `Reflect.construct()`, the engine can initialize the original DOM element. On the official WPT `custom-elements/HTMLElement-constructor.html`, 6 of 12 tests succeeded. Issues remain with checks in derived classes, construction through Proxy, and `.prototype` read order at registration.

All 27 subtests on 9 HTML pages of the official WPT `document.getElementsByName-` succeeded. The 6 XHTML pages were skipped because the runner does not support them. Element.attributes iteration, attribute value updates, and removal are checked by WebView regression tests.

For URLs, these official WPT tests passed. The 4 conditional pages of `url/url-setters.any.html` were skipped because the runner does not support them.

| Page                                       | Successful subtests |
| ------------------------------------------ | ------------------: |
| `url/urlsearchparams-foreach.any.html`     |               8 / 8 |
| `url/urlsearchparams-getall.any.html`      |               2 / 2 |
| `url/url-searchparams.any.html`            |               4 / 4 |
| `url/url-setters-stripping.any.html`       |           320 / 320 |
| `url/url-setters-lone-surrogates.any.html` |               5 / 5 |

`CSSStyleSheet-constructable-cssRules.html` passed the rule-list identity check and failed at style application. `nested-imports.html` did not complete because of a dynamic Python response, and `dom/nodes/attributes.html` did not complete because the runner treats the URL as cross-origin.

## Web Worker support

- Classic workers and module workers (`type: "module"`) are supported. Module workers can load static `import` dependencies and dynamic `import()`.
- Worker URLs support same-origin `http(s)`, `blob:`, and `data:`. A `blob:` URL is checked against its creator origin.
- `importScripts` supports `blob:`, `data:`, and same-origin `http(s)`. Module workers reject `importScripts` with a `TypeError`.
- `postMessage` transferable objects, `terminate()`, `close()` inside a worker, and the `message` field of error events are supported. A worker, including a module worker, can create child workers with `Worker`, and a child worker error reaches the parent Worker object's error event.
- Basic `SharedWorker` is supported. `worker.port` and `onconnect` inside the worker receive one connection port. Sharing the same worker across documents or multiple connections is not supported.
- `ServiceWorker`, `SharedArrayBuffer`, `Atomics`, and cross-origin worker scripts are not supported.
- `fetch` and `XMLHttpRequest` are not available inside workers.
- Worker error events provide `message`. `filename`, `lineno`, `colno`, and `error` are not supported.

## Media element support

- The `<audio>` element and `new Audio(src)` are supported. Playback is controlled with `play()`, `pause()`, and `load()`.
- `paused`, `ended`, `duration`, `currentTime`, `readyState`, `volume`, and `muted` can be read and written. `play()` and `pause()` fire the `play`, `playing`, and `pause` events. Playback completion and length discovery fire the `ended` and `loadedmetadata` events.
- Playback uses the audio output of the rendered `<audio>` component. An element that is not in the document (`new Audio(src)` without insertion) cannot play sound.
- Assigning to `currentTime` moves the playback position. Values past the length are clamped to the length. A position assigned before the source loads is kept and applied by the next `play()`.
- `volume` and `muted` keep only the value scripts read. Actual volume and muting are not supported.
- `load()` resets the state, and the next `play()` loads the source again.
- Events such as `timeupdate`, `seeking`, `seeked`, and `canplay` are not supported. `<video>` playback is not supported. `play()` does not reject its Promise when audio playback fails. It rejects with `NotSupportedError` only when the element has no source.

## Current limits

- HTTP cookies are managed per origin in memory. Automatic cross-origin transfer and restore after restart are not supported. `document.cookie` and the network storage are still separate.
- `document.domain` returns the origin host name. Assigning to this property to relax origin limits is not supported.
- Form POST supports same-origin `application/x-www-form-urlencoded`. File attachment, multipart submission, and validation of all input constraints are not supported.
- External module dependency resolution and evaluation still have unimplemented parts. Public-page checks cannot judge post-login UI, layout, or event handling.
- `ReadableStream` supports normal readers. Byte streams and BYOB readers are not supported. `Intl.Segmenter` uses standard Unicode boundaries and does not segment with language-specific dictionaries.
- `PerformanceObserver` supports `mark` and `measure`. The `resource` entry for image and script fetches is not supported.
- `Document` and `ShadowRoot` each keep an independent `adoptedStyleSheets` array. Sheet rules can be edited. Reflection in drawing and validation after direct array changes are not supported.
- PixiByte treats results of `Symbol()` and `Symbol.for()` as primitives. Built-in keys such as `Symbol.iterator` still use their string representation.
- Fetch applies header exposure limits to same-origin responses too. Integration tests that read custom response headers have the server explicitly allow them with `Access-Control-Expose-Headers`.

## Criteria for practical use

| Operation                   | Result to check                                                                                                                                                          |
| --------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| Read a diff on GitHub       | Open a detail page from the PR list, switch changed files, read the diff, and use Back to return to the list.                                                            |
| Create a draft PR on GitHub | Select base and compare branches in a test repository. Edit the Japanese title and body, and confirm the new PR appears after submission. Reloading does not post twice. |
| Read the X timeline         | After login, read multiple posts. Scrolling loads more, and opening a post detail and returning restores the position.                                                   |
| End a session               | After logout, reloading or navigating history never shows the previous user's private data.                                                                              |

Before checking with a real account, confirm cookie sync, cross-origin isolation, process separation, and TLS verification. Neither the public-page check nor the simulated-site check creates posts or changes accounts.
