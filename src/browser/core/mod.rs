//! Browser core: application lifecycle, tab management, and engine integration.
//!
//! This module contains the core glue between the browser engine (`engine`)
//! and the platform (`platform`). It exposes the high-level application
//! entrypoint [`BrowserApp`], the [`Tab`] abstraction, and command primitives.
//!
//! Processing flow (high-level)
//! - Resource acquisition: `resource_loader` / platform network → HTML/CSS input
//! - Parsing: HTML tokenizer/parser → DOM
//! - Style resolution: CSS parser + cascade → computed style
//! - Layout: layout builder produces layout tree
//! - Render model: generate draw commands from layout tree
//! - Platform render: platform renderer consumes draw commands and composites output
//!
//! Quick example (for contributors)
//! ```no_run
//! use orinium_browser::browser::{BrowserApp, BrowserUi, Tab};
//!
//! // Navigate the tab to a resource or URL (error handling elided)
//! let mut tab = Tab::default();
//! tab.navigate("resource:///test/test.html".parse().unwrap());
//!
//! // Create browser with the pre-configured tab and run it
//! let mut browser = BrowserApp::default();
//! browser.set_default_ui(BrowserUi::with_tab(tab));
//! browser.run().unwrap();
//! ```
//!
//! Contributor notes
//! - Prefer small, focused commits that add tests for new behavior.
//! - Read module-level docs in `engine` (parser / layouter) and `platform`
//!   (network / renderer) before changing cross-cutting logic.
//! - Typical edit cycle: add unit tests → implement change in `engine` → verify
//!   draw-command output → ensure platform paints correctly.
//!
//! See submodules for specifics and examples.

mod app;
mod command;
#[cfg(test)]
mod pipeline_tests;
pub mod resource_loader;
pub mod tab;
#[cfg(test)]
pub(crate) mod test_harness;
pub mod ui;
pub mod webview;

pub use app::BrowserApp;
pub use command::BrowserCommand;
pub use tab::Tab;
pub use ui::{
    BasicChrome, BasicContextMenu, BrowserRenderer, BrowserUi, Chrome, ChromeAction,
    ChromeEventResult, ClickContext, ContextMenu, MenuEventResult, MenuItem, RenderState,
};

/// Converts `%XX` sequences into their byte values. Invalid `%` sequences are
/// kept as-is.
pub(crate) fn percent_decode_bytes(input: &str) -> Vec<u8> {
    fn hex_value(b: u8) -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    }
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_value(bytes[i + 1]), hex_value(bytes[i + 2]))
        {
            out.push(hi * 16 + lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    out
}
