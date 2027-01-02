//! Transforms, outlines, clip paths, and shadows.

use super::helpers::*;
use super::*;

pub(super) fn handles(name: &str) -> bool {
    matches!(
        name,
        "clip-path"
            | "transform"
            | "transform-origin"
            | "outline"
            | "outline-width"
            | "outline-style"
            | "outline-color"
            | "outline-offset"
            | "box-shadow"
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
        parent_container_style: parent_container_style_ref,
        color_scheme: color_scheme_ref,
        ..
    } = ctx;
    let style = &mut **style_ref;
    let container_style = &mut **container_style_ref;
    let text_style = &mut **text_style_ref;
    let text_flow_style = &mut **text_flow_style_ref;
    let parent_container_style = &**parent_container_style_ref;
    let color_scheme = *color_scheme_ref;
    match (name, value.as_separated_slice()) {
        ("clip-path", _) => {
            apply_property!(
                clip_path,
                container_style,
                parent_container_style,
                DEFAULT_CONTAINER_STYLE,
                value,
                parse_clip_path(name, value, text_flow_style)?
            );
        }

        ("transform", _) => {
            apply_property!(
                transform,
                container_style,
                parent_container_style,
                DEFAULT_CONTAINER_STYLE,
                value,
                parse_transform(name, value, style, text_flow_style)
            );
        }

        ("transform-origin", _) => {
            apply_property!(
                transform_origin,
                container_style,
                parent_container_style,
                DEFAULT_CONTAINER_STYLE,
                value,
                parse_transform_origin(name, value, text_flow_style)?
            );
        }

        ("outline", _) => {
            if let separated_css_values_pat![Keyword(k)] = value.as_separated_slice() {
                match k.to_ascii_lowercase().as_str() {
                    "inherit" => {
                        container_style.outline_style = parent_container_style.outline_style;
                        container_style.outline_width =
                            parent_container_style.outline_width.clone();
                        container_style.outline_color = parent_container_style.outline_color;
                        container_style.outline_offset =
                            parent_container_style.outline_offset.clone();
                        return Some(());
                    }
                    "initial" | "unset" => {
                        container_style.outline_style = BorderStyle::None;
                        container_style.outline_width =
                            DEFAULT_CONTAINER_STYLE.outline_width.clone();
                        container_style.outline_color = DEFAULT_CONTAINER_STYLE.outline_color;
                        container_style.outline_offset =
                            DEFAULT_CONTAINER_STYLE.outline_offset.clone();
                        return Some(());
                    }
                    _ => {}
                }
            }
            let has_current_color = value.as_separated_slice().iter().any(|item| {
                matches!(&item.value, CssValue::Keyword(k) if k.eq_ignore_ascii_case("currentColor"))
            });
            let (maybe_width, maybe_style, maybe_color) =
                parse_border_shorthand(name, value, text_flow_style, color_scheme)?;
            if let Some(w) = maybe_width {
                container_style.outline_width = w;
            }
            if let Some(s) = maybe_style {
                container_style.outline_style = s;
            }
            if let Some(c) = maybe_color {
                container_style.outline_color = c;
            } else if has_current_color {
                container_style.outline_color = text_style.color;
            }
        }
        ("outline-width", _) => {
            apply_property!(
                outline_width,
                container_style,
                parent_container_style,
                DEFAULT_CONTAINER_STYLE,
                value,
                match value.as_separated_slice() {
                    separated_css_values_pat![Keyword(v)] => match v.as_str() {
                        "thin" => Length::Px(1.0),
                        "medium" => Length::Px(3.0),
                        "thick" => Length::Px(5.0),
                        _ => return None,
                    },
                    _ => resolve_css_len(name, value.try_as_single()?, text_flow_style)?,
                }
            );
        }
        ("outline-style", _) => {
            apply_property!(
                outline_style,
                container_style,
                parent_container_style,
                DEFAULT_CONTAINER_STYLE,
                value,
                separated_css_values_pat![Keyword(v)],
                parse_outline_style(v)?
            );
        }
        ("outline-color", _) => {
            apply_property!(
                outline_color,
                container_style,
                parent_container_style,
                DEFAULT_CONTAINER_STYLE,
                value,
                resolve_color_token(
                    name,
                    value.try_as_single()?,
                    color_scheme,
                    Some(text_style.color)
                )?
            );
        }
        ("outline-offset", _) => {
            apply_property!(
                outline_offset,
                container_style,
                parent_container_style,
                DEFAULT_CONTAINER_STYLE,
                value,
                resolve_css_len(name, value.try_as_single()?, text_flow_style)?
            );
        }
        ("box-shadow", _) => {
            apply_property!(
                box_shadows,
                container_style,
                parent_container_style,
                DEFAULT_CONTAINER_STYLE,
                value,
                if matches!(
                    value.as_separated_slice(),
                    separated_css_values_pat![Keyword(k)] if k.eq_ignore_ascii_case("none")
                ) {
                    Vec::new()
                } else {
                    parse_box_shadows(name, value, text_flow_style, color_scheme, text_style.color)?
                }
            );
        }

        _ => return None,
    }
    Some(())
}
