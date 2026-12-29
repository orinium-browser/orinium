//! Background and color properties.

use super::*;

pub(super) fn handles(name: &str) -> bool {
    matches!(
        name,
        "background-color"
            | "background"
            | "background-image"
            | "background-repeat"
            | "background-size"
            | "background-position"
            | "background-clip"
            | "background-origin"
            | "background-attachment"
            | "color"
            | "color-scheme"
    )
}

pub(super) fn apply(
    name: &str,
    value: &SeparatedCssValues,
    ctx: &mut ApplyContext<'_>,
) -> Option<()> {
    let ApplyContext {
        container_style: container_style_ref,
        text_style: text_style_ref,
        text_flow_style: text_flow_style_ref,
        parent_container_style: parent_container_style_ref,
        parent_text_style: parent_text_style_ref,
        color_scheme: color_scheme_ref,
        ..
    } = ctx;
    let container_style = &mut **container_style_ref;
    let text_style = &mut **text_style_ref;
    let text_flow_style = &mut **text_flow_style_ref;
    let parent_container_style = &**parent_container_style_ref;
    let parent_text_style = &**parent_text_style_ref;
    let color_scheme = *color_scheme_ref;
    match (name, value.as_separated_slice()) {
        ("background-color", _) => {
            let color = match value.as_separated_slice() {
                separated_css_values_pat![Keyword(kw)] if kw.eq_ignore_ascii_case("inherit") => {
                    text_style.color
                }
                separated_css_values_pat![Keyword(kw)]
                    if kw.eq_ignore_ascii_case("currentColor") =>
                {
                    text_style.color
                }
                separated_css_values_pat![Keyword(kw)]
                    if kw.eq_ignore_ascii_case("initial") || kw.eq_ignore_ascii_case("unset") =>
                {
                    Color(0, 0, 0, 0)
                }
                _ => resolve_css_color(name, value.try_as_single()?, color_scheme)?,
            };
            set_background_color(container_style, color);
        }

        ("background", _) => {
            apply_property!(
                background,
                container_style,
                parent_container_style,
                DEFAULT_CONTAINER_STYLE,
                value,
                parse_background_shorthand(name, value, text_style, text_flow_style, color_scheme)?
            );
        }

        ("background-image", _) => {
            let existing_color = container_style.background.color;
            let layers = match value.as_separated_slice() {
                separated_css_values_pat![Keyword(v)] if v == "initial" || v == "unset" => {
                    Vec::new()
                }
                separated_css_values_pat![Keyword(v)] if v == "inherit" => {
                    parent_container_style.background.layers.clone()
                }
                _ => {
                    parse_background_image(name, value, text_style, text_flow_style, color_scheme)?
                }
            };
            container_style.background = Background {
                color: existing_color,
                layers,
            };
        }

        ("background-repeat", _) => {
            let repeats = parse_background_repeat(value)?;
            repeat_over_layers(
                &repeats,
                &mut container_style.background.layers,
                |layer, repeat| layer.repeat = repeat,
            );
        }

        ("background-size", _) => {
            let sizes = parse_background_size(value, text_flow_style.font_size)?;
            repeat_over_layers(
                &sizes,
                &mut container_style.background.layers,
                |layer, size| layer.size = size,
            );
        }

        ("background-position", _) => {
            let positions = parse_background_position(value, text_flow_style.font_size)?;
            repeat_over_layers(
                &positions,
                &mut container_style.background.layers,
                |layer, position| layer.position = position,
            );
        }

        ("background-clip", _) => {
            let clips = parse_background_clip(value)?;
            repeat_over_layers(
                &clips,
                &mut container_style.background.layers,
                |layer, clip| layer.clip = clip,
            );
        }

        ("background-origin", _) => {
            let origins = parse_background_origin(value)?;
            repeat_over_layers(
                &origins,
                &mut container_style.background.layers,
                |layer, origin| layer.origin = origin,
            );
        }

        ("background-attachment", _) => {
            let attachments = parse_background_attachment(value)?;
            repeat_over_layers(
                &attachments,
                &mut container_style.background.layers,
                |layer, attachment| layer.attachment = attachment,
            );
        }

        ("color", _) => {
            apply_property!(
                color,
                text_style,
                parent_text_style,
                DEFAULT_TEXT_STYLE,
                value,
                resolve_css_color(name, value.try_as_single()?, color_scheme)?
            );
        }

        // `color-scheme` is resolved separately above.
        ("color-scheme", _) => {}

        _ => return None,
    }
    Some(())
}
