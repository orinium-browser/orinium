//! Debug probe used by GUI rendering checks.

use super::*;

impl Tab {
    /// Debug probe for the GUI rendering path only.
    ///
    /// Headless `examples/tests` commands never call `Tab::draw`, so whatever
    /// this prints comes from the same code the GUI window paints. Set
    /// `ORINIUM_GUI_DUMP=<seconds>` (default 8) to wait, print one JSON line
    /// with DOM and paint counts, and exit. Unset: no effect.
    pub(super) fn gui_dump_probe(&self, page_commands: &[DrawCommand]) {
        let Ok(value) = std::env::var("ORINIUM_GUI_DUMP") else {
            return;
        };
        let wait = value.parse::<u64>().unwrap_or(8);
        static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        let start = START.get_or_init(std::time::Instant::now);
        if start.elapsed() < std::time::Duration::from_secs(wait) {
            return;
        }
        static REPORTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        if REPORTED.swap(true, std::sync::atomic::Ordering::SeqCst) {
            return;
        }

        let mut elements = 0usize;
        let mut articles = 0usize;
        let mut mains = 0usize;
        let mut article_text = String::new();
        if let Some(info) = self.webview.as_ref().and_then(|wv| wv.document_info()) {
            info.dom.traverse(|node| {
                let borrowed = node.borrow();
                if let HtmlNodeType::Element { tag_name, .. } = &borrowed.value {
                    elements += 1;
                    match tag_name.as_str() {
                        "article" => {
                            articles += 1;
                            article_text = crate::engine::html::DomTree::inner_text(node);
                        }
                        "main" => mains += 1,
                        _ => {}
                    }
                }
            });
        }

        let mut draw_text = 0usize;
        let mut readme_hits = 0usize;
        for command in page_commands {
            if let DrawCommand::DrawText { text, .. } = command {
                draw_text += 1;
                if text.contains("layout engine") || text.contains("ui_layout") {
                    readme_hits += 1;
                }
            }
        }
        let article_text = article_text
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        println!(
            "GUI_DUMP {{\"elements\":{elements},\"articles\":{articles},\"mains\":{mains},\"draw_text\":{draw_text},\"readme_draw_text\":{readme_hits},\"page_commands\":{},\"article_text_len\":{},\"article_head\":{:?}}}",
            page_commands.len(),
            article_text.chars().count(),
            article_text.chars().take(120).collect::<String>(),
        );
        std::process::exit(0);
    }
}
