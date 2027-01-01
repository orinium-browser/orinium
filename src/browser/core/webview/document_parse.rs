//! HTML document parsing and extraction of page resources.

use super::*;
use crate::engine::url::resolve_url;

/// ParsedDocument holds the result of parsing an HTML document.
/// It includes the document URL, base URL, DOM tree, title, style links, and inline styles.
///
/// - document_url: The URL of the document.
/// - base_url: The base URL for resolving relative URLs.
/// - dom: The DOM tree of the document.
/// - title: The title of the document.
/// - style_links: A list of URLs for linked stylesheets.
/// - inline_styles: A list of inline CSS styles.
/// - scripts: A list of inline script sources.
pub(super) struct ParsedDocument {
    pub(super) document_url: Url,
    pub(super) base_url: Url,
    pub(super) dom: Rc<DomTree>,
    pub(super) title: String,
    pub(super) style_links: Vec<Url>,
    pub(super) inline_styles: Vec<String>,
    pub(super) image_sources: Vec<(String, Url)>,
    pub(super) audio_sources: Vec<(String, Url)>,
    pub(super) scripts: Vec<ClassicScript>,
    pub(super) script_elements: Vec<usize>,
}

pub(super) fn parse_html(
    html: &str,
    document_url: Url,
    scripting_mode: ScriptingMode,
) -> ParsedDocument {
    let mut parser = HtmlParser::new(html).with_scripting_mode(scripting_mode);
    let dom = Rc::new(parser.parse());
    let base_url = extract_base_url(&dom, &document_url);
    let (scripts, script_elements) = extract_scripts(&dom, &base_url);

    ParsedDocument {
        document_url,
        base_url: base_url.clone(),
        style_links: extract_style_links(&dom, &base_url),
        inline_styles: dom.collect_text_by_tag("style"),
        image_sources: extract_image_sources(&dom, &base_url),
        audio_sources: extract_audio_sources(&dom, &base_url),
        scripts,
        script_elements,
        title: extract_title(&dom),
        dom,
    }
}

fn extract_base_url(dom: &DomTree, document_url: &Url) -> Url {
    dom.find_all(|n| n.tag_name() == Some("base"))
        .iter()
        .filter_map(|node_ref| {
            let html_node = &node_ref.borrow().value;
            let href = html_node.get_attr("href")?;
            document_url.join(href).ok()
        })
        .next()
        .unwrap_or_else(|| document_url.clone())
}

fn extract_title(dom: &DomTree) -> String {
    dom.collect_text_by_tag("title")
        .first()
        .cloned()
        .unwrap_or_default()
}

fn extract_style_links(dom: &DomTree, base_url: &Url) -> Vec<Url> {
    let mut style_links = Vec::new();
    for node in dom.find_all(|n| n.tag_name() == Some("link")) {
        let (rel, href) = {
            let node_ref = node.borrow();
            let html_node = &node_ref.value;
            (
                html_node.get_attr("rel").map(str::to_string),
                html_node.get_attr("href").map(str::to_string),
            )
        };
        if let (Some(rel), Some(href)) = (rel, href)
            && rel
                .split_ascii_whitespace()
                .any(|token| token.eq_ignore_ascii_case("stylesheet"))
            && let Ok(css_url) = resolve_url(base_url, &href)
        {
            style_links.push(css_url);
        }
    }
    style_links
}

fn extract_scripts(dom: &DomTree, base_url: &Url) -> (Vec<ClassicScript>, Vec<usize>) {
    dom.collect_script_descriptors()
        .into_iter()
        .filter_map(|item| {
            let execution = item.script.execution;
            let script = match (item.kind, item.script.source) {
                (ScriptKind::Module, source) => ClassicScript::Module { source, execution },
                (ScriptKind::ImportMap, ClassicScriptSource::Inline(source)) => {
                    ClassicScript::ImportMap(source)
                }
                (ScriptKind::ImportMap, _) => return None,
                (ScriptKind::Classic, ClassicScriptSource::Inline(source)) => {
                    ClassicScript::Inline(source)
                }
                (ScriptKind::Classic, ClassicScriptSource::External(source)) => {
                    ClassicScript::External {
                        url: resolve_url(base_url, &source).ok()?,
                        execution,
                    }
                }
            };
            Some((script, Rc::as_ptr(&item.element) as usize))
        })
        .unzip()
}

fn extract_image_sources(dom: &DomTree, base_url: &Url) -> Vec<(String, Url)> {
    dom.get_elements_by_tag_name("img")
        .into_iter()
        .filter_map(|node| {
            let source = node.borrow().value.get_attr("src")?.to_string();
            let url = resolve_url(base_url, &source).ok()?;
            Some((source, url))
        })
        .collect()
}

fn extract_audio_sources(dom: &DomTree, base_url: &Url) -> Vec<(String, Url)> {
    dom.get_elements_by_tag_name("audio")
        .into_iter()
        .filter_map(|node| {
            let source = {
                let audio = node.borrow();
                audio.value.get_attr("src").map(str::to_string).or_else(|| {
                    audio.children().iter().find_map(|child| {
                        let child = child.borrow();
                        (child.value.tag_name() == Some("source"))
                            .then(|| child.value.get_attr("src").map(str::to_string))
                            .flatten()
                    })
                })
            }?;
            let url = resolve_url(base_url, &source).ok()?;
            Some((source, url))
        })
        .collect()
}
