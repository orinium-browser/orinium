//! Heavy-page frame benchmarks.
//!
//! Heavy pages such as YouTube are slow in the UI because the per-frame work is
//! proportional to the size of the document. This harness reproduces that shape
//! without the network: it builds a synthetic page with the same structure
//! (masthead, scrolling feed of video cards with nested text) and measures the
//! stages the browser runs for it:
//!
//! * `page_load` — HTML parsing and the full layout build.
//! * `frame` — what every redraw costs once the page is loaded:
//!   `WebView::relayout` (JS layout-metrics / computed-style serialization and
//!   box positioning) followed by `generate_draw_commands`. The `_after_scroll`
//!   cases scroll the feed first, so they measure the work a wheel event
//!   triggers; the `_idle` case repeats a frame with nothing changed.
//!
//! Run with `cargo bench --bench page_bench`.
//!
//! The document size can be changed with `ORINIUM_PAGE_BENCH_CARDS` (number of
//! video cards; 300 is about 5k elements / 8k nodes, the order of magnitude of
//! a loaded YouTube home feed).

use std::hint::black_box;
use std::sync::Arc;
use std::time::{Duration, Instant};

use criterion::{Criterion, criterion_group, criterion_main};
use orinium_browser::browser::core::webview::{JsPolicy, WebView};
use orinium_browser::engine::css::matcher::ElementChain;
use orinium_browser::engine::css::parser::Parser as CssParser;
use orinium_browser::engine::html::parser::Parser as HtmlParser;
use orinium_browser::engine::input::scroll_at;
use orinium_browser::engine::layouter::{
    InheritedCss, build_layout_and_info,
    css_resolver::{CssResolver, ResolvedStyles, StyleOrigin, append_resolved_styles},
    types::{ColorScheme, InfoNode, TextFlowStyle, TextStyle},
};
use orinium_browser::engine::renderer_model::{DrawCommand, generate_draw_commands};
use orinium_browser::platform::audio::default_audio_sink_factory;
use orinium_browser::platform::renderer::text_measurer::PlatformTextMeasurer;

const DEFAULT_CARDS: usize = 300;
const VIEWPORT: (f32, f32) = (1440.0, 900.0);
/// A point inside the page's scrolling feed.
const SCROLL_POINT: (f32, f32) = (500.0, 300.0);

/// A page shaped like a video site's feed: fixed chrome plus a card grid whose
/// depth and text volume match a real feed card.
fn heavy_page(cards: usize) -> String {
    let mut html = String::with_capacity(cards * 800 + 4096);
    html.push_str(
        r#"<!doctype html>
<html><head><title>Heavy page benchmark</title>
<style>
* { margin: 0; padding: 0 }
body { color: #0f0f0f; background-color: #ffffff; font-size: 14px }
.masthead { display: block; height: 56px; background-color: #ffffff }
.masthead .logo { display: inline-block; font-size: 20px; font-weight: 700 }
.masthead .search-box { display: inline-block; width: 520px; height: 32px }
.masthead .avatar { display: inline-block; width: 32px; height: 32px; background-color: #dddddd }
.content { display: block; width: 1120px; height: 600px; overflow: auto }
.chips { display: block; height: 56px }
.chip { display: inline-block; height: 32px; background-color: #f2f2f2; font-size: 14px }
.grid { display: block }
.card { display: block; margin-bottom: 16px }
.card .thumb { display: block; width: 360px; height: 202px; background-color: #eeeeee }
.card .duration { display: inline-block; font-size: 12px; color: #ffffff }
.card .meta { display: block }
.card .avatar-small { display: inline-block; width: 36px; height: 36px }
.card .text { display: inline-block; width: 320px }
.card-title { display: block; font-size: 16px; font-weight: 600 }
.byline { display: block; font-size: 12px; color: #606060 }
.desc { display: block; font-size: 12px; color: #606060 }
.sidebar { display: block; width: 240px; background-color: #f9f9f9 }
.nav-item { display: block; height: 40px; font-size: 14px }
</style></head><body><div class="app">
<header class="masthead"><span class="logo">Orinium</span><input class="search-box"><span class="avatar"></span></header>
<main class="content"><div class="chips">"#,
    );

    for chip in [
        "All", "Music", "Gaming", "Live", "News", "Sports", "Learning", "Podcasts",
    ] {
        html.push_str("<span class=\"chip\">");
        html.push_str(chip);
        html.push_str("</span>");
    }
    html.push_str("</div><div class=\"grid\">");

    for card in 0..cards {
        html.push_str("<div class=\"card\" id=\"card-");
        html.push_str(&card.to_string());
        html.push_str(
            "\"><div class=\"thumb\"><span class=\"duration\">12:34</span></div>\
             <div class=\"meta\"><span class=\"avatar-small\"></span>\
             <div class=\"text\"><h3 class=\"card-title\">",
        );
        html.push_str("Video title number ");
        html.push_str(&card.to_string());
        html.push_str(" with a long descriptive title");
        html.push_str("</h3><div class=\"byline\"><span class=\"channel\">Channel ");
        html.push_str(&card.to_string());
        html.push_str("</span><span class=\"stats\">1.2M views</span></div>");
        html.push_str(
            "<p class=\"desc\">A short description of the video, two lines of text that wraps inside the card.</p>",
        );
        html.push_str("</div></div></div>");
    }

    html.push_str("</div></main><aside class=\"sidebar\"><ul>");
    for item in [
        "Home",
        "Shorts",
        "Subscriptions",
        "Library",
        "History",
        "Your videos",
        "Watch later",
        "Liked videos",
    ] {
        html.push_str("<li class=\"nav-item\">");
        html.push_str(item);
        html.push_str("</li>");
    }
    html.push_str("</ul></aside></div></body></html>");
    html
}

fn cards() -> usize {
    std::env::var("ORINIUM_PAGE_BENCH_CARDS")
        .ok()
        .and_then(|value| value.parse().ok())
        .filter(|cards| *cards > 0)
        .unwrap_or(DEFAULT_CARDS)
}

fn measurer() -> Arc<dyn orinium_browser::engine::bridge::text::TextMeasurer> {
    Arc::new(PlatformTextMeasurer::new().expect("a system font is required"))
}

/// Loads `html` into a `WebView` with no network and drives it until the first
/// layout is applied, so the benchmark measures the settled frame path.
fn loaded_webview(html: &str, js_policy: JsPolicy) -> WebView {
    let mut wv = WebView::new(ColorScheme::default(), js_policy);
    wv.relayout(VIEWPORT);
    wv.on_html_fetched(
        html.to_string(),
        "https://page.bench/heavy".parse().unwrap(),
    );

    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        wv.tick();
        if wv.layout_and_info().is_some() && wv.needs_redraw() {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the heavy page did not finish its first layout"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    // Let a second layout land if one is already in flight; the frame path is
    // the same either way.
    for _ in 0..8 {
        wv.tick();
        std::thread::sleep(Duration::from_millis(1));
    }
    wv.relayout(VIEWPORT);
    wv.clear_redraw_flag();
    wv
}

/// Scrolls the feed by one notch, alternating direction so every iteration is a
/// real scroll step instead of hitting the end of the scroller.
fn scroll_notch(wv: &mut WebView, down: bool) {
    let (layout, info) = wv.layout_and_info_mut().expect("page is laid out");
    let dy = if down { 120.0 } else { -120.0 };
    scroll_at(
        layout,
        info,
        VIEWPORT,
        SCROLL_POINT.0,
        SCROLL_POINT.1,
        0.0,
        dy,
    );
}

fn tune(group: &mut criterion::BenchmarkGroup<criterion::measurement::WallTime>) {
    group
        .sample_size(10)
        .measurement_time(Duration::from_secs(4))
        .warm_up_time(Duration::from_secs(1));
}

/// Page load: parse and the first full layout build.
fn bench_page_load(c: &mut Criterion) {
    let html = heavy_page(cards());
    let mut group = c.benchmark_group("page_load");
    tune(&mut group);

    group.bench_function("parse_html", |b| {
        b.iter(|| {
            let mut parser = HtmlParser::new(black_box(&html));
            black_box(parser.parse())
        });
    });

    let mut styles = ResolvedStyles::default();
    let ua_css = include_str!("../resource/user-agent.css");
    let ua_sheet = CssParser::new(ua_css).parse().expect("UA CSS parses");
    append_resolved_styles(
        &mut styles,
        CssResolver::resolve_with_origin(&ua_sheet, StyleOrigin::UserAgent),
    );
    let dom = HtmlParser::new(&html).parse();
    for css in dom.collect_text_by_tag("style") {
        if let Ok(sheet) = CssParser::new(&css).parse() {
            append_resolved_styles(&mut styles, CssResolver::resolve(&sheet));
        }
    }

    group.bench_function("layout_build", |b| {
        let measurer = measurer();
        b.iter(|| {
            black_box(build_layout_and_info(
                black_box(&dom.root),
                &styles,
                Arc::clone(&measurer),
                default_audio_sink_factory(),
                InheritedCss {
                    text_style: TextStyle::default(),
                    text_flow_style: TextFlowStyle {
                        font_size: 16.0,
                        ..Default::default()
                    },
                    ..Default::default()
                },
                ElementChain::default(),
                ColorScheme::default(),
                orinium_browser::engine::html::ScriptingMode::Enabled,
                VIEWPORT,
            ))
        });
    });

    group.finish();
}

/// The redraw path of a loaded page.
fn bench_frame(c: &mut Criterion) {
    let html = heavy_page(cards());
    let probe = loaded_webview(&html, JsPolicy::Enabled);
    let nodes = {
        let (_, info) = probe
            .layout_and_info()
            .expect("the benchmark page must be laid out");
        info_node_count(info)
    };
    let scrollable = {
        let mut wv = loaded_webview(&html, JsPolicy::Enabled);
        let (layout, info) = wv.layout_and_info_mut().unwrap();
        let scrolled = scroll_at(
            layout,
            info,
            VIEWPORT,
            SCROLL_POINT.0,
            SCROLL_POINT.1,
            0.0,
            240.0,
        );
        scrolled.is_some()
    };
    assert!(
        scrollable,
        "the benchmark page must contain a scrollable region"
    );
    let commands = {
        let (layout, info) = probe.layout_and_info().unwrap();
        let mut buf: Vec<DrawCommand> = Vec::new();
        generate_draw_commands(&mut buf, layout, info, VIEWPORT);
        buf.len()
    };
    eprintln!(
        "page: {} cards, {} laid-out nodes, {} draw commands",
        cards(),
        nodes,
        commands
    );

    let mut group = c.benchmark_group("frame");
    tune(&mut group);

    // Nothing changed since the last frame: this is the cost of a frame that
    // only repaints (hover, caret, animation tick that did not rebuild layout).
    group.bench_function("relayout_idle", |b| {
        let mut wv = loaded_webview(&html, JsPolicy::Enabled);
        b.iter(|| {
            black_box(wv.relayout(black_box(VIEWPORT)));
        });
    });

    // A wheel notch: geometry moves without a layout rebuild.
    group.bench_function("relayout_after_scroll", |b| {
        let mut wv = loaded_webview(&html, JsPolicy::Enabled);
        let mut down = true;
        b.iter(|| {
            scroll_notch(&mut wv, down);
            down = !down;
            black_box(wv.relayout(black_box(VIEWPORT)));
        });
    });

    group.bench_function("draw_commands", |b| {
        let wv = loaded_webview(&html, JsPolicy::Enabled);
        let (layout, info) = wv.layout_and_info().unwrap();
        let mut buf: Vec<DrawCommand> = Vec::new();
        b.iter(|| {
            buf.clear();
            generate_draw_commands(black_box(&mut buf), layout, info, VIEWPORT);
            black_box(buf.len())
        });
    });

    group.bench_function("redraw_after_scroll", |b| {
        let mut wv = loaded_webview(&html, JsPolicy::Enabled);
        let mut buf: Vec<DrawCommand> = Vec::new();
        let mut down = true;
        b.iter(|| {
            scroll_notch(&mut wv, down);
            down = !down;
            wv.relayout(black_box(VIEWPORT));
            buf.clear();
            let (layout, info) = wv.layout_and_info().unwrap();
            generate_draw_commands(black_box(&mut buf), layout, info, VIEWPORT);
            black_box(buf.len())
        });
    });

    group.finish();
}

fn info_node_count(info: &InfoNode) -> usize {
    1 + info.children.iter().map(info_node_count).sum::<usize>()
}

criterion_group!(benches, bench_page_load, bench_frame);
criterion_main!(benches);
