# Developer Documentation

This page lists development commands and the entry points to each document.
To understand the page flow, start with [rendering-pipeline.md](./rendering-pipeline.md).

## Document list

| Document                                           | Content                                                   |
| -------------------------------------------------- | --------------------------------------------------------- |
| [architecture.md](./architecture.md)               | Layer structure, dependency direction, and boundary ports |
| [rendering-pipeline.md](./rendering-pipeline.md)   | Page fetch through layout to draw command generation      |
| [render-process-flow.md](./render-process-flow.md) | Window event loop and redraw                              |
| [renderer.md](./renderer.md)                       | `platform::renderer` and `DrawSink`                       |
| [components.md](./components.md)                   | `engine::ui` replaced-element components                  |
| [site-compatibility.md](./site-compatibility.md)   | Live-site checks and current limits                       |

## Development test tool (Examples)

`examples/tests.rs` is a development tool for checking major components one by one.
Always check the command list with:

```bash
cargo run --example tests help
```

It also shows details for one command:

```bash
cargo run --example tests help dump_layoutnode
```

### Main commands

| Command                                             | Description                                                         |
| --------------------------------------------------- | ------------------------------------------------------------------- |
| `help [COMMAND]`                                    | Show the command list or help for one command                       |
| `fetch_url <URL>`                                   | Fetch a URL and print status, headers, and body                     |
| `send_request <URL>`                                | Send an HTTP/HTTPS request without redirect handling                |
| `parse_dom <URL> [..]`                              | Fetch HTML and print the DOM tree                                   |
| `parse_cssom <URL>`                                 | Fetch CSS and print the CSSOM                                       |
| `parse_js <URL_OR_PATH>`                            | Print the JavaScript parse result                                   |
| `dump_domnode <URL>`                                | Fetch HTML and print the DOM after inline scripts run               |
| `dump_infonode <URL>`                               | Build and print InfoNode from HTML and CSS                          |
| `dump_layoutnode <URL> [WIDTH HEIGHT]`              | Run layout and print the LayoutNode tree                            |
| `dump_layout_geometry <URL> [WIDTH HEIGHT]`         | Print boxes, inline spans, and line paint positions                 |
| `dump_draw_command <URL> [WIDTH HEIGHT]`            | Generate and print DrawCommand values                               |
| `dump_relative_draw_tree <URL> [WIDTH HEIGHT]`      | Print the draw tree with transforms composed (relative coordinates) |
| `dump_absolute_draw_positions <URL> [WIDTH HEIGHT]` | Print the draw tree with transforms composed (absolute coordinates) |
| `run_layout <URL>`                                  | Run layout from HTML and CSS                                        |
| `hit_test_audit <URL> [WIDTH HEIGHT [GRID]]`        | Compare paint results with hit-test answers                         |
| `bench_layout_cache <URL> [WIDTH HEIGHT]`           | Measure selector match cache reuse                                  |
| `webcompat <URL>`                                   | Diagnose the load state of a live site                              |

### Examples

```bash
# Parse the DOM
cargo run --example tests parse_dom https://example.com

# Inspect layout
cargo run --example tests dump_layoutnode https://example.com

# Inspect draw commands
cargo run --example tests dump_draw_command https://example.com
```

For live-site checks and the Chrome drawing comparison, see [site-compatibility.md](./site-compatibility.md).

## Tests

```bash
# Library tests
cargo test --lib

# Integration tests
cargo test
```

`tests/network_https_test.rs` uses the live network, so it is not run by default.
