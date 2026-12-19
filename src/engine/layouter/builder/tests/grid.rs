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
