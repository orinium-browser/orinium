//! Display, visibility, opacity, float, clear, cursor, and overflow.

use super::helpers::*;
use super::*;

pub(super) fn handles(name: &str) -> bool {
    matches!(
        name,
        "all"
            | "display"
            | "z-index"
            | "visibility"
            | "opacity"
            | "float"
            | "clear"
            | "cursor"
            | "overflow"
            | "overflow-x"
            | "overflow-y"
    )
}

pub(super) fn apply(
    name: &str,
    value: &SeparatedCssValues,
    ctx: &mut ApplyContext<'_>,
) -> Option<()> {
    let ApplyContext {
        style: style_ref,
        container_style: container_style_ref,
        text_style: text_style_ref,
        text_flow_style: text_flow_style_ref,
        parent_style: parent_style_ref,
        parent_container_style: parent_container_style_ref,
        parent_text_style: parent_text_style_ref,
        parent_text_flow_style: parent_text_flow_style_ref,
        overflow: overflow_ref,
        ..
    } = ctx;
    let style = &mut **style_ref;
    let container_style = &mut **container_style_ref;
    let text_style = &mut **text_style_ref;
    let text_flow_style = &mut **text_flow_style_ref;
    let parent_style = &**parent_style_ref;
    let parent_container_style = &**parent_container_style_ref;
    let parent_text_style = &**parent_text_style_ref;
    let parent_text_flow_style = &**parent_text_flow_style_ref;
    let overflow = &mut **overflow_ref;
    match (name, value.as_separated_slice()) {
        ("all", separated_css_values_pat![Keyword(keyword)]) => {
            let saved_direction = container_style.direction;
            match keyword.as_str() {
                "initial" | "unset" | "revert" | "revert-layer" => {
                    *style = DEFAULT_STYLE.clone();
                    *container_style = DEFAULT_CONTAINER_STYLE.clone();
                    *text_style = DEFAULT_TEXT_STYLE.clone();
                    *text_flow_style = DEFAULT_TEXT_FLOW_STYLE.clone();
                    overflow.x = false;
                    overflow.y = false;
                }
                "inherit" => {
                    *style = parent_style.clone();
                    *container_style = parent_container_style.clone();
                    *text_style = parent_text_style.clone();
                    *text_flow_style = parent_text_flow_style.clone();
                }
                _ => return None,
            }
            container_style.direction = saved_direction;
            return Some(());
        }

        /* ======================
         * Display
         * ====================== */
        ("display", _) => {
            apply_property!(
                display,
                style,
                parent_style,
                DEFAULT_STYLE,
                value,
                separated_css_values_pat![Keyword(v)],
                Display::parse(v.as_str())?
            );
        }

        ("z-index", _) => {
            apply_property!(
                z_index,
                container_style,
                parent_container_style,
                DEFAULT_CONTAINER_STYLE,
                value,
                match value.as_separated_slice() {
                    separated_css_values_pat![Number(v)]
                        if v.is_finite() && v.fract().abs() < f32::EPSILON =>
                    {
                        Some(*v as i32)
                    }
                    separated_css_values_pat![Keyword(v)] if v.eq_ignore_ascii_case("auto") => {
                        None
                    }
                    _ => return None,
                }
            );
        }

        ("visibility", _) => {
            let f = |v: &SmolStr| match v.to_ascii_lowercase().as_str() {
                "visible" => Some(Visibility::Visible),
                "hidden" => Some(Visibility::Hidden),
                "collapse" => Some(Visibility::Collapse),
                _ => None,
            };

            apply_property!(
                visibility,
                container_style,
                parent_container_style,
                DEFAULT_CONTAINER_STYLE,
                value,
                separated_css_values_pat![Keyword(v)],
                f(v)?
            );
        }

        ("opacity", _) => {
            // Non-inherited. `<number>` (0..=1) or `<percentage>` per CSS Color 4;
            // out-of-range values clamp. The `initial`/`inherit` branches of
            // `apply_property!` restore 1.0 / carry the parent's opacity.
            apply_property!(
                opacity,
                container_style,
                parent_container_style,
                DEFAULT_CONTAINER_STYLE,
                value,
                match value.as_separated_slice() {
                    separated_css_values_pat![Number(v)] => v.clamp(0.0, 1.0),
                    separated_css_values_pat![Length(v, Unit::Percent)] => {
                        (v / 100.0).clamp(0.0, 1.0)
                    }
                    _ => return None,
                }
            );
        }

        ("float", _) => {
            let f = |v: &SmolStr| match v.to_ascii_lowercase().as_str() {
                "left" => Some(CssFloat::Left),
                "right" => Some(CssFloat::Right),
                "none" => Some(CssFloat::None),
                _ => None,
            };

            apply_property!(
                css_float,
                container_style,
                parent_container_style,
                DEFAULT_CONTAINER_STYLE,
                value,
                separated_css_values_pat![Keyword(v)],
                f(v)?
            );
        }

        ("clear", _) => {
            let f = |v: &SmolStr| match v.to_ascii_lowercase().as_str() {
                "left" => Some(CssClear::Left),
                "right" => Some(CssClear::Right),
                "both" => Some(CssClear::Both),
                "none" => Some(CssClear::None),
                _ => None,
            };

            apply_property!(
                css_clear,
                container_style,
                parent_container_style,
                DEFAULT_CONTAINER_STYLE,
                value,
                separated_css_values_pat![Keyword(v)],
                f(v)?
            );
        }

        ("cursor", _) => {
            apply_property!(
                cursor,
                container_style,
                parent_container_style,
                DEFAULT_CONTAINER_STYLE,
                value,
                parse_cursor_value(value, text_flow_style.font_size)
            );
        }

        /* ======================
         * Color / Text
         * ====================== */
        ("overflow", _) => {
            let (x, y) = overflow_flags(value)?;
            overflow.x = x;
            overflow.y = y;
        }
        ("overflow-x", separated_css_values_pat![Keyword(k)]) => {
            overflow.x = overflow_scrollable(k)?;
        }
        ("overflow-y", separated_css_values_pat![Keyword(k)]) => {
            overflow.y = overflow_scrollable(k)?;
        }

        /* ======================
         * Flex
         * ====================== */
        _ => return None,
    }
    Some(())
}
