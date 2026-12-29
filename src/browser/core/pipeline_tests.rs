//! Headless regression tests for the page rendering pipeline.
//!
//! These tests pin behaviour that depends on the order of the tick loop, the
//! geometry snapshot sent to JS, and post-layout callbacks such as
//! `IntersectionObserver`.

use super::test_harness::PipelineHarness;
use crate::browser::core::webview::MAX_POST_LAYOUT_PASSES;

const REVEAL_URL: &str = "resource:///test/reveal.html";

const REVEAL_FIXTURE: &str = r#"<!doctype html>
<html>
<head>
<style>
  html, body { margin: 0; padding: 0; }
  header { height: 100vh; }
  .reveal { height: 400px; }
</style>
</head>
<body>
  <header></header>
  <section class="reveal">1</section>
  <section class="reveal">2</section>
  <section class="reveal">3</section>
  <section class="reveal">4</section>
  <section class="reveal">5</section>
  <script>
    var observer = new IntersectionObserver(function (entries) {
      entries.forEach(function (entry) {
        if (entry.isIntersecting) {
          entry.target.classList.add("visible");
          observer.unobserve(entry.target);
        }
      });
    });
    document.querySelectorAll(".reveal").forEach(function (el) {
      observer.observe(el);
    });
  </script>
</body>
</html>"#;

/// Number of elements carrying `class_name` that also have `required_class`.
fn count_with_class(harness: &PipelineHarness, class_name: &str, required_class: &str) -> usize {
    harness
        .elements_by_class(class_name)
        .iter()
        .filter(|node| PipelineHarness::node_has_class(node, required_class))
        .count()
}

#[test]
fn reveal_page_reveals_sections_as_they_scroll_into_view() {
    let mut harness = PipelineHarness::new((800.0, 600.0));
    harness.load_html(REVEAL_URL, REVEAL_FIXTURE);

    assert_eq!(
        harness.elements_by_class("reveal").len(),
        5,
        "reveal.html has five observed sections"
    );
    assert_eq!(
        count_with_class(&harness, "reveal", "visible"),
        0,
        "the 100vh header keeps every section below the viewport at load"
    );
    let initial_top: f64 = harness
        .eval_value("document.querySelectorAll('.reveal')[0].getBoundingClientRect().top")
        .parse()
        .expect("numeric rect top");
    assert!(
        initial_top >= 600.0,
        "first section starts below the viewport: {initial_top}"
    );

    // Scrolling must re-check intersection and update JS geometry.
    assert!(harness.scroll_by(0.0, 700.0), "the document scrolls");
    let revealed = count_with_class(&harness, "reveal", "visible");
    assert!(
        revealed >= 1,
        "scrolling brings the first section into view"
    );
    assert!(revealed < 5, "one scroll step cannot reveal every section");
    let scrolled_top: f64 = harness
        .eval_value("document.querySelectorAll('.reveal')[0].getBoundingClientRect().top")
        .parse()
        .expect("numeric rect top");
    assert!(
        scrolled_top < initial_top - 100.0,
        "getBoundingClientRect follows the scroll: {initial_top} -> {scrolled_top}"
    );

    // Scroll down in steps, as a user would: a single jump to the end can skip
    // sections that never overlap the viewport at a sampled scroll offset.
    let mut steps = 0;
    while count_with_class(&harness, "reveal", "visible") < 5 {
        assert!(
            steps < 20,
            "scrolling through the whole page revealed only {} of 5 sections",
            count_with_class(&harness, "reveal", "visible")
        );
        assert!(harness.scroll_by(0.0, 400.0), "the document scrolls");
        steps += 1;
    }
    for section in harness.elements_by_class("reveal") {
        let borrowed = section.borrow();
        let classes = borrowed
            .value
            .get_attr("class")
            .expect("sections keep their class attribute");
        assert_eq!(
            classes
                .split_whitespace()
                .filter(|token| *token == "visible")
                .count(),
            1,
            "unobserve kept the class from being added twice: {classes}"
        );
    }
}

const OBSERVER_FIXTURE_URL: &str = "https://example.test/observer-reevaluation.html";

const OBSERVER_FIXTURE: &str = r#"<!doctype html>
<html>
<head>
<style>
  html, body { margin: 0; padding: 0; }
  #spacer { height: 1200px; }
  #target { height: 100px; background-color: #204060; }
  #tail { height: 1000px; }
</style>
</head>
<body>
  <div id="spacer"></div>
  <div id="target"></div>
  <div id="result"></div>
  <div id="tail"></div>
  <script>
    var target = document.getElementById("target");
    var result = document.getElementById("result");
    window.__events = [];
    function record(value) {
      window.__events.push(value);
      result.setAttribute("data-events", window.__events.join(","));
    }
    var observer = new IntersectionObserver(function (entries) {
      entries.forEach(function (entry) {
        if (entry.isIntersecting) {
          target.classList.add("seen");
          record("in:" + Math.round(entry.intersectionRatio * 100));
        } else {
          record("out");
        }
      });
    }, { threshold: 0.5 });
    observer.observe(target);
  </script>
</body>
</html>"#;

fn target_rect_top(harness: &mut PipelineHarness) -> f64 {
    harness
        .eval_value("document.getElementById('target').getBoundingClientRect().top")
        .parse()
        .expect("numeric rect top")
}

#[test]
fn intersection_observer_reevaluates_after_scroll_and_layout_changes() {
    let mut harness = PipelineHarness::new((400.0, 300.0));
    harness.load_html(OBSERVER_FIXTURE_URL, OBSERVER_FIXTURE);

    assert_eq!(
        harness.attr_by_id("result", "data-events").as_deref(),
        Some("out"),
        "the initial observation reports a target below the viewport"
    );
    let initial_top = target_rect_top(&mut harness);
    assert!(
        (initial_top - 1200.0).abs() < 0.5,
        "target starts below the viewport: {initial_top}"
    );

    // A scroll changes geometry only: the observer must re-run and cross the
    // 0.5 threshold when half of the target enters the viewport.
    assert!(harness.scroll_by(0.0, 950.0), "the document scrolls");
    let scrolled_top = target_rect_top(&mut harness);
    assert!(
        (scrolled_top - 250.0).abs() < 0.5,
        "getBoundingClientRect follows the scroll: {scrolled_top}"
    );
    assert_eq!(
        harness.attr_by_id("result", "data-events").as_deref(),
        Some("out,in:50"),
        "scrolling into the threshold fires the observer"
    );

    // A layout change with no scroll must also re-run the intersection test.
    harness.eval("document.getElementById('spacer').style.height = '3000px';");
    let moved_top = target_rect_top(&mut harness);
    assert!(
        (moved_top - 2050.0).abs() < 0.5,
        "the layout change moved the target: {moved_top}"
    );
    assert_eq!(
        harness.attr_by_id("result", "data-events").as_deref(),
        Some("out,in:50,out"),
        "the target leaving the viewport after a layout change is reported"
    );

    // Scrolling it back in must be reported again.
    assert!(harness.scroll_by(0.0, 2000.0), "the document scrolls");
    let final_top = target_rect_top(&mut harness);
    assert!(
        (final_top - 50.0).abs() < 0.5,
        "target is fully in view after the scroll: {final_top}"
    );
    assert_eq!(
        harness.attr_by_id("result", "data-events").as_deref(),
        Some("out,in:50,out,in:100"),
        "the observer reports the target entering the viewport again"
    );
}

const ORDER_FIXTURE_URL: &str = "https://example.test/post-layout-order.html";

const ORDER_FIXTURE: &str = r#"<!doctype html>
<html>
<head>
<style>
  html, body { margin: 0; padding: 0; }
  #scroller { width: 400px; height: 300px; overflow: auto; }
  #spacer { height: 1200px; }
  #target { height: 100px; background-color: #204060; }
</style>
</head>
<body>
  <div id="scroller">
    <div id="spacer"></div>
    <div id="target"></div>
  </div>
  <div id="result"></div>
  <script>
    var scroller = document.getElementById("scroller");
    var target = document.getElementById("target");
    var result = document.getElementById("result");
    var log = [];
    function record(value) {
      log.push(value);
      result.setAttribute("data-log", log.join(","));
    }
    var observer = new IntersectionObserver(function (entries) {
      entries.forEach(function (entry) {
        if (entry.isIntersecting) {
          target.classList.add("seen");
          target.style.width = "120px";
          record("io:in:" + Math.round(entry.intersectionRatio * 100));
        } else {
          record("io:out");
        }
      });
    }, { threshold: 0.5 });
    scroller.addEventListener("scroll", function () {
      var rect = target.getBoundingClientRect();
      record("scroll:" + Math.round(rect.top) + ":" + target.classList.contains("seen") + ":" + Math.round(rect.width));
    });
    observer.observe(target);
  </script>
</body>
</html>"#;

#[test]
fn post_layout_order_is_geometry_then_observer_then_scroll() {
    let mut harness = PipelineHarness::new((400.0, 300.0));
    harness.load_html(ORDER_FIXTURE_URL, ORDER_FIXTURE);
    assert_eq!(
        harness.attr_by_id("result", "data-log").as_deref(),
        Some("io:out"),
        "the initial observation reports a target outside the viewport"
    );

    assert!(harness.scroll_by(0.0, 950.0), "the scroller scrolls");
    assert_eq!(
        harness.attr_by_id("result", "data-log").as_deref(),
        Some("io:out,io:in:50,scroll:250:true:120"),
        "geometry reaches JS first, then observers run, then the scroll handler sees both and the observer's resized target"
    );
}

const FEEDBACK_FIXTURE_URL: &str = "https://example.test/observer-feedback.html";

const FEEDBACK_FIXTURE: &str = r#"<!doctype html>
<html>
<head>
<style>
  html, body { margin: 0; padding: 0; }
  #spacer { height: 1200px; }
  #target { height: 100px; background-color: #204060; }
</style>
</head>
<body>
  <div id="spacer"></div>
  <div id="target"></div>
  <div id="result" data-count="0"></div>
  <script>
    var target = document.getElementById("target");
    var result = document.getElementById("result");
    var count = 0;
    var observer = new IntersectionObserver(function (entries) {
      entries.forEach(function (entry) {
        if (!entry.isIntersecting) { return; }
        count += 1;
        result.setAttribute("data-count", String(count));
        // Alternate the height so every publish crosses the 0.5 threshold
        // again, making the observer feed its own relayout.
        target.style.height = (count % 2 === 1) ? "300px" : "100px";
      });
    }, { threshold: 0.5 });
    observer.observe(target);
  </script>
</body>
</html>"#;

#[test]
fn post_layout_repasses_are_bounded_when_hooks_keep_changing_the_dom() {
    let mut harness = PipelineHarness::new((400.0, 300.0));
    harness.load_html(FEEDBACK_FIXTURE_URL, FEEDBACK_FIXTURE);
    assert_eq!(
        harness.attr_by_id("result", "data-count").as_deref(),
        Some("0"),
        "the target is below the viewport before scrolling"
    );

    // The observer keeps resizing the target on every geometry publish. The
    // pipeline must settle at the pass limit instead of looping forever.
    assert!(harness.scroll_by(0.0, 950.0), "the document scrolls");
    assert_eq!(
        harness.attr_by_id("result", "data-count").as_deref(),
        Some(MAX_POST_LAYOUT_PASSES.to_string().as_str()),
        "observer-driven re-passes stop at the configured limit"
    );
}

const STYLE_INVALIDATION_FIXTURE_URL: &str = "https://example.test/style-invalidation.html";

const STYLE_INVALIDATION_FIXTURE: &str = r#"<!doctype html>
<html>
<head>
<style>
  #target { width: 100px; height: 50px; background-color: #010203; }
  #target.wide { width: 250px; background-color: #102030; }
</style>
</head>
<body>
  <div id="target"></div>
</body>
</html>"#;

fn computed_value(harness: &mut PipelineHarness, property: &str) -> String {
    harness.eval_value(&format!(
        "getComputedStyle(document.getElementById('target')).getPropertyValue('{property}')"
    ))
}

#[test]
fn js_dom_changes_reuse_resolved_styles_and_only_style_changes_reresolve() {
    let mut harness = PipelineHarness::new((400.0, 300.0));
    harness.load_html(STYLE_INVALIDATION_FIXTURE_URL, STYLE_INVALIDATION_FIXTURE);
    let initial_styles_version = harness.style_resolution_version();
    assert_eq!(computed_value(&mut harness, "width"), "100px");

    // A class change is a DOM change: layout must pick up the cached rule
    // without resolving every stylesheet again.
    harness.eval("document.getElementById('target').className = 'wide';");
    assert_eq!(computed_value(&mut harness, "width"), "250px");
    assert_eq!(computed_value(&mut harness, "background-color"), "#102030");
    assert_eq!(
        harness.style_resolution_version(),
        initial_styles_version,
        "a JS DOM change must not re-resolve stylesheets"
    );

    // Inline style mutations also reuse resolved stylesheets.
    harness.eval("document.getElementById('target').style.width = '180px';");
    assert_eq!(computed_value(&mut harness, "width"), "180px");
    assert_eq!(harness.style_resolution_version(), initial_styles_version);

    // Adding a `<style>` element changes a stylesheet source, so resolved
    // styles are rebuilt and the new rule takes effect.
    harness.eval(
        "var sheet = document.createElement('style');\
         sheet.textContent = '#target { height: 70px; }';\
         document.head.appendChild(sheet);",
    );
    assert_eq!(computed_value(&mut harness, "height"), "70px");
    assert_eq!(computed_value(&mut harness, "width"), "180px");
    assert!(
        harness.style_resolution_version() > initial_styles_version,
        "a stylesheet source change must resolve styles again"
    );
}
