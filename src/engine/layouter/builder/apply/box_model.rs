//! Box model, margins, borders, padding, sizing, and replaced element fitting.

use super::helpers::*;
use super::*;

pub(super) fn handles(name: &str) -> bool {
    matches!(
        name,
        "box-sizing"
            | "margin"
            | "margin-top"
            | "margin-right"
            | "margin-bottom"
            | "margin-left"
            | "margin-block"
            | "margin-block-start"
            | "margin-block-end"
            | "margin-inline"
            | "margin-inline-start"
            | "margin-inline-end"
            | "border"
            | "border-top"
            | "border-right"
            | "border-bottom"
            | "border-left"
            | "border-radius"
            | "border-top-left-radius"
            | "border-top-right-radius"
            | "border-bottom-right-radius"
            | "border-bottom-left-radius"
            | "border-style"
            | "border-color"
            | "border-top-color"
            | "border-right-color"
            | "border-bottom-color"
            | "border-left-color"
            | "border-width"
            | "border-top-width"
            | "border-right-width"
            | "border-bottom-width"
            | "border-left-width"
            | "padding"
            | "padding-top"
            | "padding-right"
            | "padding-bottom"
            | "padding-left"
            | "padding-block"
            | "padding-block-start"
            | "padding-block-end"
            | "padding-inline"
            | "padding-inline-start"
            | "padding-inline-end"
            | "width"
            | "height"
            | "min-width"
            | "min-height"
            | "max-width"
            | "max-height"
            | "aspect-ratio"
            | "object-fit"
            | "object-position"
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
        text_flow_style: text_flow_style_ref,
        parent_style: parent_style_ref,
        parent_container_style: parent_container_style_ref,
        color_scheme: color_scheme_ref,
        ..
    } = ctx;
    let style = &mut **style_ref;
    let container_style = &mut **container_style_ref;
    let text_flow_style = &mut **text_flow_style_ref;
    let parent_style = &**parent_style_ref;
    let parent_container_style = &**parent_container_style_ref;
    let color_scheme = *color_scheme_ref;
    match (name, value.as_separated_slice()) {
        ("box-sizing", _) => {
            apply_property!(
                box_sizing,
                style,
                parent_style,
                DEFAULT_STYLE,
                value,
                separated_css_values_pat![Keyword(v)],
                match v.as_str() {
                    "content-box" => BoxSizing::ContentBox,
                    "border-box" => BoxSizing::BorderBox,
                    _ => BoxSizing::ContentBox,
                }
            );
        }

        ("margin", _) => {
            expand_box(
                name,
                value,
                text_flow_style,
                &|_, cv, tfs| match cv {
                    CssValue::Keyword(s) if s == "auto" => Some(ui_layout::LengthOrAuto::Auto),
                    _ => resolve_css_len(name, cv, tfs).map(ui_layout::LengthOrAuto::Length),
                },
                |t, r, b, l| {
                    style.spacing.margin_top = t;
                    style.spacing.margin_right = r;
                    style.spacing.margin_bottom = b;
                    style.spacing.margin_left = l;
                },
            )?;
        }
        ("margin-top", _) => {
            style.spacing.margin_top = resolve_css_len_auto(name, value, text_flow_style)?;
        }
        ("margin-right", _) => {
            style.spacing.margin_right = resolve_css_len_auto(name, value, text_flow_style)?;
        }
        ("margin-bottom", _) => {
            style.spacing.margin_bottom = resolve_css_len_auto(name, value, text_flow_style)?;
        }
        ("margin-left", _) => {
            style.spacing.margin_left = resolve_css_len_auto(name, value, text_flow_style)?;
        }
        ("margin-block" | "margin-block-start" | "margin-block-end", _) => {
            let spacing = &mut style.spacing;
            let (start, end) = block_edges(
                container_style.writing_mode,
                [
                    &mut spacing.margin_top,
                    &mut spacing.margin_right,
                    &mut spacing.margin_bottom,
                    &mut spacing.margin_left,
                ],
            );
            match name {
                "margin-block-start" => {
                    *start = resolve_css_len_auto(name, value, text_flow_style)?
                }
                "margin-block-end" => *end = resolve_css_len_auto(name, value, text_flow_style)?,
                _ => {
                    let (a, b) = one_or_two_values(value)?;
                    (*start, *end) = (
                        resolve_css_len_auto_value(name, a, text_flow_style)?,
                        resolve_css_len_auto_value(name, b, text_flow_style)?,
                    );
                }
            }
        }
        ("margin-inline", _) => {
            let values = one_or_two_values(value)?;
            style.spacing.margin_left =
                resolve_css_len_auto_value(name, values.0, text_flow_style)?;
            style.spacing.margin_right =
                resolve_css_len_auto_value(name, values.1, text_flow_style)?;
        }
        ("margin-inline-start", _) => {
            style.spacing.margin_left = resolve_css_len_auto(name, value, text_flow_style)?;
        }
        ("margin-inline-end", _) => {
            style.spacing.margin_right = resolve_css_len_auto(name, value, text_flow_style)?;
        }

        ("border", _) => {
            let (maybe_width, maybe_style, maybe_color) = if matches!(
                value.as_separated_slice(),
                separated_css_values_pat![Keyword(k)]
                    if k.eq_ignore_ascii_case("inset") || k.eq_ignore_ascii_case("initial")
            ) {
                (Some(Length::Px(0.0)), None, None)
            } else {
                parse_border_shorthand(name, value, text_flow_style, color_scheme)?
            };

            if let Some(w) = maybe_width {
                style.spacing.border_top = w.clone();
                style.spacing.border_right = w.clone();
                style.spacing.border_bottom = w.clone();
                style.spacing.border_left = w;
            }

            if let Some(s) = maybe_style {
                container_style.border_style.top = s;
                container_style.border_style.right = s;
                container_style.border_style.bottom = s;
                container_style.border_style.left = s;
            }

            if let Some(c) = maybe_color {
                container_style.border_color.top = c;
                container_style.border_color.right = c;
                container_style.border_color.bottom = c;
                container_style.border_color.left = c;
            }
        }
        ("border-top", _) => {
            let (maybe_width, maybe_style, maybe_color) =
                parse_border_shorthand(name, value, text_flow_style, color_scheme)?;
            if let Some(w) = maybe_width {
                style.spacing.border_top = w;
            }
            if let Some(s) = maybe_style {
                container_style.border_style.top = s;
            }
            if let Some(c) = maybe_color {
                container_style.border_color.top = c;
            }
        }
        ("border-right", _) => {
            let (maybe_width, maybe_style, maybe_color) =
                parse_border_shorthand(name, value, text_flow_style, color_scheme)?;
            if let Some(w) = maybe_width {
                style.spacing.border_right = w;
            }
            if let Some(s) = maybe_style {
                container_style.border_style.right = s;
            }
            if let Some(c) = maybe_color {
                container_style.border_color.right = c;
            }
        }
        ("border-bottom", _) => {
            let (maybe_width, maybe_style, maybe_color) =
                parse_border_shorthand(name, value, text_flow_style, color_scheme)?;
            if let Some(w) = maybe_width {
                style.spacing.border_bottom = w;
            }
            if let Some(s) = maybe_style {
                container_style.border_style.bottom = s;
            }
            if let Some(c) = maybe_color {
                container_style.border_color.bottom = c;
            }
        }
        ("border-left", _) => {
            let (maybe_width, maybe_style, maybe_color) =
                parse_border_shorthand(name, value, text_flow_style, color_scheme)?;
            if let Some(w) = maybe_width {
                style.spacing.border_left = w;
            }
            if let Some(s) = maybe_style {
                container_style.border_style.left = s;
            }
            if let Some(c) = maybe_color {
                container_style.border_color.left = c;
            }
        }

        ("border-radius", _) => {
            let (tl, tr, br, bl) = parse_border_radius_shorthand(name, value, text_flow_style)?;
            container_style.border_radius = BorderRadius {
                top_left: tl,
                top_right: tr,
                bottom_right: br,
                bottom_left: bl,
            };
        }
        ("border-top-left-radius", _) => {
            container_style.border_radius.top_left =
                parse_corner_radius(name, value, text_flow_style)?;
        }
        ("border-top-right-radius", _) => {
            container_style.border_radius.top_right =
                parse_corner_radius(name, value, text_flow_style)?;
        }
        ("border-bottom-right-radius", _) => {
            container_style.border_radius.bottom_right =
                parse_corner_radius(name, value, text_flow_style)?;
        }
        ("border-bottom-left-radius", _) => {
            container_style.border_radius.bottom_left =
                parse_corner_radius(name, value, text_flow_style)?;
        }

        ("border-style", _) => {
            expand_box(
                name,
                value,
                text_flow_style,
                &|_, cv, _| {
                    let style = match cv {
                        CssValue::Keyword(v) => match v.as_str() {
                            "none" => BorderStyle::None,
                            "solid" => BorderStyle::Solid,
                            "dashed" => BorderStyle::Dashed,
                            "dotted" => BorderStyle::Dotted,
                            _ => return None,
                        },
                        _ => return None,
                    };

                    Some(style)
                },
                |t, r, b, l| {
                    container_style.border_style.top = t;
                    container_style.border_style.right = r;
                    container_style.border_style.bottom = b;
                    container_style.border_style.left = l;
                },
            )?;
        }

        ("border-color", _) => {
            expand_box(
                name,
                value,
                text_flow_style,
                &|_, cv, _| resolve_css_color(name, cv, color_scheme),
                |t, r, b, l| {
                    container_style.border_color.top = t;
                    container_style.border_color.right = r;
                    container_style.border_color.bottom = b;
                    container_style.border_color.left = l;
                },
            )?;
        }
        ("border-top-color", _) => {
            container_style.border_color.top =
                resolve_css_color(name, value.try_as_single()?, color_scheme)?;
        }
        ("border-right-color", _) => {
            container_style.border_color.right =
                resolve_css_color(name, value.try_as_single()?, color_scheme)?;
        }
        ("border-bottom-color", _) => {
            container_style.border_color.bottom =
                resolve_css_color(name, value.try_as_single()?, color_scheme)?;
        }
        ("border-left-color", _) => {
            container_style.border_color.left =
                resolve_css_color(name, value.try_as_single()?, color_scheme)?;
        }

        ("border-width", _) => {
            expand_box(
                name,
                value,
                text_flow_style,
                &|_, cv, ts| match cv {
                    CssValue::Keyword(s) => match s.as_str() {
                        "thin" => Some(Length::Px(1.0)),
                        "medium" => Some(Length::Px(3.0)),
                        "thick" => Some(Length::Px(5.0)),
                        _ => resolve_css_len(name, cv, ts),
                    },
                    _ => resolve_css_len(name, cv, ts),
                },
                |t, r, b, l| {
                    style.spacing.border_top = t;
                    style.spacing.border_right = r;
                    style.spacing.border_bottom = b;
                    style.spacing.border_left = l;
                },
            )?;
        }
        ("border-top-width", _) => {
            style.spacing.border_top = match value.as_separated_slice() {
                separated_css_values_pat![Keyword(s)] => match s.as_str() {
                    "thin" => Length::Px(1.0),
                    "medium" => Length::Px(3.0),
                    "thick" => Length::Px(5.0),
                    _ => resolve_css_len(name, value.try_as_single()?, text_flow_style)?,
                },
                _ => resolve_css_len(name, value.try_as_single()?, text_flow_style)?,
            };
        }
        ("border-right-width", _) => {
            style.spacing.border_right = match value.as_separated_slice() {
                separated_css_values_pat![Keyword(s)] => match s.as_str() {
                    "thin" => Length::Px(1.0),
                    "medium" => Length::Px(3.0),
                    "thick" => Length::Px(5.0),
                    _ => resolve_css_len(name, value.try_as_single()?, text_flow_style)?,
                },
                _ => resolve_css_len(name, value.try_as_single()?, text_flow_style)?,
            };
        }
        ("border-bottom-width", _) => {
            style.spacing.border_bottom = match value.as_separated_slice() {
                separated_css_values_pat![Keyword(s)] => match s.as_str() {
                    "thin" => Length::Px(1.0),
                    "medium" => Length::Px(3.0),
                    "thick" => Length::Px(5.0),
                    _ => resolve_css_len(name, value.try_as_single()?, text_flow_style)?,
                },
                _ => resolve_css_len(name, value.try_as_single()?, text_flow_style)?,
            };
        }
        ("border-left-width", _) => {
            style.spacing.border_left = match value.as_separated_slice() {
                separated_css_values_pat![Keyword(s)] => match s.as_str() {
                    "thin" => Length::Px(1.0),
                    "medium" => Length::Px(3.0),
                    "thick" => Length::Px(5.0),
                    _ => resolve_css_len(name, value.try_as_single()?, text_flow_style)?,
                },
                _ => resolve_css_len(name, value.try_as_single()?, text_flow_style)?,
            };
        }

        ("padding", _) => {
            expand_box(
                name,
                value,
                text_flow_style,
                &|_, v, ts| resolve_css_len(name, v, ts),
                |t, r, b, l| {
                    style.spacing.padding_top = t;
                    style.spacing.padding_right = r;
                    style.spacing.padding_bottom = b;
                    style.spacing.padding_left = l;
                },
            )?;
        }
        ("padding-top", _) => {
            style.spacing.padding_top =
                resolve_css_len(name, value.try_as_single()?, text_flow_style)?;
        }
        ("padding-right", _) => {
            style.spacing.padding_right =
                resolve_css_len(name, value.try_as_single()?, text_flow_style)?;
        }
        ("padding-bottom", _) => {
            style.spacing.padding_bottom =
                resolve_css_len(name, value.try_as_single()?, text_flow_style)?;
        }
        ("padding-left", _) => {
            style.spacing.padding_left =
                resolve_css_len(name, value.try_as_single()?, text_flow_style)?;
        }
        ("padding-block" | "padding-block-start" | "padding-block-end", _) => {
            let spacing = &mut style.spacing;
            let (start, end) = block_edges(
                container_style.writing_mode,
                [
                    &mut spacing.padding_top,
                    &mut spacing.padding_right,
                    &mut spacing.padding_bottom,
                    &mut spacing.padding_left,
                ],
            );
            let resolve = |val: &CssValue| resolve_css_len(name, val, text_flow_style);
            match name {
                "padding-block-start" => *start = resolve(value.try_as_single()?)?,
                "padding-block-end" => *end = resolve(value.try_as_single()?)?,
                _ => {
                    let (a, b) = one_or_two_values(value)?;
                    (*start, *end) = (resolve(a)?, resolve(b)?);
                }
            }
        }
        ("padding-inline", _) => {
            let values = one_or_two_values(value)?;
            style.spacing.padding_left = resolve_css_len(name, values.0, text_flow_style)?;
            style.spacing.padding_right = resolve_css_len(name, values.1, text_flow_style)?;
        }
        ("padding-inline-start", _) => {
            style.spacing.padding_left =
                resolve_css_len(name, value.try_as_single()?, text_flow_style)?;
        }
        ("padding-inline-end", _) => {
            style.spacing.padding_right =
                resolve_css_len(name, value.try_as_single()?, text_flow_style)?;
        }

        /* ======================
         * Size
         * ====================== */
        ("width", separated_css_values_pat![Keyword(keyword)]) if keyword == "min-content" => {
            style.size.width = LengthOrAuto::Auto;
            style.size.auto_behavior = ui_layout::AutoSizeBehavior::ShrinkToFit;
        }
        ("width", _) => {
            style.size.width = resolve_css_len_auto(name, value, text_flow_style)?;
        }
        ("height", _) => {
            style.size.height = resolve_css_len_auto(name, value, text_flow_style)?;
        }
        ("min-width", _) => {
            style.size.min_width = resolve_css_len_auto(name, value, text_flow_style)?;
        }
        ("min-height", _) => {
            style.size.min_height = resolve_css_len_auto(name, value, text_flow_style)?;
        }
        ("max-width", _) => {
            style.size.max_width = resolve_css_len_auto(name, value, text_flow_style)?;
        }
        ("max-height", _) => {
            style.size.max_height = resolve_css_len_auto(name, value, text_flow_style)?;
        }
        ("aspect-ratio", _) => {
            apply_property!(
                aspect_ratio,
                container_style,
                parent_container_style,
                DEFAULT_CONTAINER_STYLE,
                value,
                match value.as_separated_slice() {
                    separated_css_values_pat![Keyword(k)] if k.eq_ignore_ascii_case("auto") => None,
                    _ => Some(parse_aspect_ratio(value, text_flow_style)?),
                }
            );
            style.aspect_ratio = container_style
                .aspect_ratio
                .and_then(CssAspectRatio::preferred);
        }
        ("object-fit", _) => {
            apply_property!(
                object_fit,
                container_style,
                parent_container_style,
                DEFAULT_CONTAINER_STYLE,
                value,
                separated_css_values_pat![Keyword(k)],
                match k.to_ascii_lowercase().as_str() {
                    "fill" => ObjectFit::Fill,
                    "contain" => ObjectFit::Contain,
                    "cover" => ObjectFit::Cover,
                    "none" => ObjectFit::None,
                    "scale-down" => ObjectFit::ScaleDown,
                    _ => return None,
                }
            );
        }
        ("object-position", _) => {
            apply_property!(
                object_position,
                container_style,
                parent_container_style,
                DEFAULT_CONTAINER_STYLE,
                value,
                super::super::background::parse_object_position(value, text_flow_style.font_size)?
            );
        }

        /* ======================
         * Position
         * ====================== */
        _ => return None,
    }
    Some(())
}
