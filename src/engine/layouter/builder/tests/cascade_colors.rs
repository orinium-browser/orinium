use super::*;

#[test]
fn light_dark_requires_comma_separated_single_colors() {
    let css = ".t { color: light-dark(red, blue); }";
    assert_eq!(
        resolved_color_scheme(css, "color", ColorScheme::Light),
        Color(255, 0, 0, 255)
    );
    assert_eq!(
        resolved_color_scheme(css, "color", ColorScheme::Dark),
        Color(0, 0, 255, 255)
    );
    assert!(rc_opt(".t { color: light-dark(red blue); }").is_none());
    assert!(rc_opt(".t { color: light-dark(red blue, green); }").is_none());
}

#[test]
fn color_mix_requires_comma_separated_color_groups() {
    assert!(rc_opt(".t { color: color-mix(in srgb, red, blue); }").is_some());
    assert!(rc_opt(".t { color: color-mix(in srgb, red 50%, blue); }").is_some());
    assert!(rc_opt(".t { color: color-mix(in srgb red 50% blue); }").is_none());
    assert!(rc_opt(".t { color: color-mix(in srgb, red 50% 20%, blue); }").is_none());
}
