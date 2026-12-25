use super::*;

#[test]
fn pre_preserves_newlines_between_spans() {
    let html = r#"<pre><span>a</span>
<span>b</span></pre>"#;
    let (mut layout, _info) = layout_and_info_for(html, "pre { white-space: pre; }");
    ui_layout::LayoutEngine::layout(&mut layout, 800.0, 600.0);
    let h = layout.layout_box.height_box();
    // Two lines should be taller than a single line.
    assert!(h > 25.0, "pre height {} should reflect two lines", h);
}

#[test]
fn pre_preserves_consecutive_spaces() {
    let html = r#"<pre>a  b</pre>"#;
    let text = text_content(&layout_for(html, "pre { white-space: pre; }"));
    assert!(
        text.contains("  "),
        "consecutive spaces preserved: {:?}",
        text
    );
}
