use super::*;
use ui_layout::GridRepeat;

#[test]
fn grid_minmax_requires_comma_separated_bounds() {
    let style = apply_layout_declarations(&[(
        "grid-template-columns",
        declaration_value("grid-template-columns: minmax(10px, 20px);"),
    )])
    .expect("valid minmax should parse");
    assert_eq!(style.grid_template_columns.len(), 1);
    assert!(matches!(
        &style.grid_template_columns[0],
        GridTrack::MinMax(..)
    ));

    assert!(
        apply_layout_declarations(&[(
            "grid-template-columns",
            declaration_value("grid-template-columns: minmax(10px 20px);"),
        )])
        .is_none(),
        "minmax without a comma must be rejected"
    );
}

#[test]
fn grid_repeat_requires_comma_before_pattern() {
    let style = apply_layout_declarations(&[(
        "grid-template-columns",
        declaration_value("grid-template-columns: repeat(2, 10px 20px);"),
    )])
    .expect("valid repeat should parse");
    assert_eq!(style.grid_template_columns.len(), 1);
    match &style.grid_template_columns[0] {
        GridTrack::Repeat(GridRepeat::Count(2), pattern) => assert_eq!(pattern.len(), 2),
        _ => panic!("expected repeat track"),
    }

    for css in [
        "grid-template-columns: repeat(2 10px);",
        "grid-template-columns: repeat(2, 10px, 20px);",
    ] {
        assert!(
            apply_layout_declarations(&[("grid-template-columns", declaration_value(css))])
                .is_none(),
            "invalid repeat should be rejected: {css}"
        );
    }
}

#[test]
fn grid_content_sized_columns_use_track_content_widths() {
    let (mut layout, _) = layout_and_info_for(
        r#"<div class="g"><div class="a">aa aa</div><div class="b">bbbb</div><div class="c">cc cc</div></div>"#,
        "body { margin: 0 } .g { display: grid; grid-template-columns: min-content max-content fit-content(20px); width: 300px; font-size: 10px }",
    );
    ui_layout::LayoutEngine::layout(&mut layout, 800.0, 600.0);
    let grid = grid_layout(&layout).expect("grid");
    let widths: Vec<f32> = grid
        .children
        .iter()
        .map(|child| child.node().expect("item").layout_box.width_box())
        .collect();
    assert_eq!(widths, vec![12.0, 24.0, 20.0]);
}

#[test]
fn grid_minmax_max_content_resolves_from_track_content() {
    let (mut layout, _) = layout_and_info_for(
        r#"<div class="g"><div class="a">bbbb</div></div>"#,
        "body { margin: 0 } .g { display: grid; grid-template-columns: minmax(0, max-content); font-size: 10px }",
    );
    ui_layout::LayoutEngine::layout(&mut layout, 800.0, 600.0);
    let grid = grid_layout(&layout).expect("grid");
    let item = grid.children[0].node().expect("item");
    assert_eq!(item.layout_box.width_box(), 24.0);
}

#[test]
fn grid_fixed_and_fr_columns_keep_existing_sizing() {
    let (mut layout, _) = layout_and_info_for(
        r#"<div class="g"><div class="a">a</div><div class="b">b</div></div>"#,
        "body { margin: 0 } .g { display: grid; grid-template-columns: 20px 1fr; width: 300px; font-size: 10px }",
    );
    ui_layout::LayoutEngine::layout(&mut layout, 800.0, 600.0);
    let grid = grid_layout(&layout).expect("grid");
    let widths: Vec<f32> = grid
        .children
        .iter()
        .map(|child| child.node().expect("item").layout_box.width_box())
        .collect();
    assert_eq!(widths, vec![20.0, 280.0]);
}

fn grid_layout(node: &LayoutNode) -> Option<&LayoutNode> {
    if node.style().display.inner() == Some(InnerDisplay::Grid) {
        return Some(node);
    }
    node.children
        .iter()
        .find_map(|child| child.node().and_then(grid_layout))
}
