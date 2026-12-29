//! Font and text properties.

use super::*;

pub(super) fn handles(name: &str) -> bool {
    matches!(
        name,
        "font-size"
            | "line-height"
            | "font-weight"
            | "font-style"
            | "font-family"
            | "font"
            | "text-decoration"
            | "text-decoration-color"
            | "vertical-align"
            | "text-transform"
            | "text-align"
            | "white-space"
            | "content"
            | "counter-reset"
            | "counter-increment"
    )
}

pub(super) fn apply(
    name: &str,
    value: &SeparatedCssValues,
    ctx: &mut ApplyContext<'_>,
) -> Option<()> {
    let ApplyContext {
        text_style: text_style_ref,
        text_flow_style: text_flow_style_ref,
        parent_text_style: parent_text_style_ref,
        parent_text_flow_style: parent_text_flow_style_ref,
        color_scheme: color_scheme_ref,
        ..
    } = ctx;
    let text_style = &mut **text_style_ref;
    let text_flow_style = &mut **text_flow_style_ref;
    let parent_text_style = &**parent_text_style_ref;
    let parent_text_flow_style = &**parent_text_flow_style_ref;
    let color_scheme = *color_scheme_ref;
    match (name, value.as_separated_slice()) {
        ("font-size", _) => {
            apply_property!(
                font_size,
                text_flow_style,
                parent_text_flow_style,
                DEFAULT_TEXT_FLOW_STYLE,
                value,
                {
                    let px = match value.as_separated_slice() {
                        separated_css_values_pat![Keyword(k)] => {
                            match k.to_ascii_lowercase().as_str() {
                                // CSS 2.1 §15.7 absolute sizes, keyed to a 16px medium.
                                "xx-small" => Some(9.0),
                                "x-small" => Some(10.0),
                                "small" => Some(13.0),
                                "medium" => Some(16.0),
                                "large" => Some(18.0),
                                "x-large" => Some(24.0),
                                "xx-large" => Some(32.0),
                                // Relative to the inherited size.
                                "smaller" => Some(text_flow_style.font_size * 5.0 / 6.0),
                                "larger" => Some(text_flow_style.font_size * 6.0 / 5.0),
                                _ => None,
                            }
                        }
                        _ => {
                            let single = value.try_as_single()?;
                            let len = resolve_css_len(name, single, text_flow_style)?;
                            Some(resolve_font_size_px(&len, text_flow_style.font_size)?)
                        }
                    }?;
                    px
                }
            );
        }

        ("line-height", _) => {
            let f = |v: &CssValue| match v {
                CssValue::Number(factor) => Some(LineHeight::Number(*factor)),
                CssValue::Keyword(v) if v.eq_ignore_ascii_case("normal") => {
                    Some(LineHeight::Normal)
                }
                _ => match resolve_css_calc_value(name, v, text_flow_style) {
                    Some(CalcValue::Number(factor)) => Some(LineHeight::Number(factor)),
                    Some(CalcValue::Length(len)) => Some(LineHeight::Px(length_to_px(
                        &len,
                        text_flow_style.font_size,
                    ))),
                    Some(CalcValue::Angle(_)) | None => None,
                },
            };

            apply_property!(
                line_height,
                text_flow_style,
                parent_text_flow_style,
                DEFAULT_TEXT_FLOW_STYLE,
                value,
                f(value.try_as_single()?)?
            );
        }

        ("font-weight", separated_css_values_pat![Keyword(v)]) => {
            text_style.font_weight = match v.as_str() {
                "normal" => FontWeight::NORMAL,
                "bold" => FontWeight::BOLD,
                _ => text_style.font_weight,
            };
        }
        ("font-weight", separated_css_values_pat![Number(v)]) => {
            text_style.font_weight = FontWeight(*v as u16);
        }

        ("font-style", _) => {
            apply_property!(
                font_style,
                text_style,
                parent_text_style,
                DEFAULT_TEXT_STYLE,
                value,
                separated_css_values_pat![Keyword(v)],
                match v.as_str() {
                    "normal" => FontStyle::Normal,
                    "italic" => FontStyle::Italic,
                    "oblique" => FontStyle::Oblique,
                    _ => text_style.font_style,
                }
            );
        }

        ("font-family", _) => {
            apply_property!(
                font_families,
                text_style,
                parent_text_style,
                DEFAULT_TEXT_STYLE,
                value,
                extract_font_families(value)
            );
        }

        ("font", _) => {
            // CSS `font` shorthand:
            // [ [ <'font-style'> || <'font-variant'> || <'font-weight'> ] font-size [/ line-height]? font-family ]
            match value.as_separated_slice() {
                separated_css_values_pat![Keyword(kw)] if kw.eq_ignore_ascii_case("inherit") => {
                    text_style.font_style = parent_text_style.font_style;
                    text_style.font_weight = parent_text_style.font_weight;
                    text_style
                        .font_families
                        .clone_from(&parent_text_style.font_families);
                    text_flow_style.font_size = parent_text_flow_style.font_size;
                    text_flow_style.line_height = parent_text_flow_style.line_height;
                    return Some(());
                }
                separated_css_values_pat![Keyword(kw)] if kw.eq_ignore_ascii_case("initial") => {
                    text_style.font_style = DEFAULT_TEXT_STYLE.font_style;
                    text_style.font_weight = DEFAULT_TEXT_STYLE.font_weight;
                    text_style
                        .font_families
                        .clone_from(&DEFAULT_TEXT_STYLE.font_families);
                    text_flow_style.font_size = DEFAULT_TEXT_FLOW_STYLE.font_size;
                    text_flow_style.line_height = DEFAULT_TEXT_FLOW_STYLE.line_height;
                    return Some(());
                }
                _ => {}
            }

            let values = value.as_separated_slice();
            if values.is_empty() {
                return None;
            }

            // font-size (first <length>) is required.
            let font_size_idx = values
                .iter()
                .position(|item| matches!(&item.value, CssValue::Length(_, _)))?;

            // Resolve font-size.
            let len = resolve_css_len(name, &values[font_size_idx].value, text_flow_style)?;
            let px = resolve_font_size_px(&len, text_flow_style.font_size)?;
            text_flow_style.font_size = px;

            // Everything before font-size is font-style / font-weight keywords.
            for item in &values[..font_size_idx] {
                match &item.value {
                    CssValue::Keyword(kw) => match kw.as_str() {
                        "italic" => text_style.font_style = FontStyle::Italic,
                        "oblique" => text_style.font_style = FontStyle::Oblique,
                        "normal" => text_style.font_style = FontStyle::Normal,
                        "bold" => text_style.font_weight = FontWeight::BOLD,
                        "bolder" | "lighter" | "small-caps" => {} // simplified: skip
                        s if s.len() <= 3 && s.bytes().all(|b| b.is_ascii_digit()) => {
                            if let Ok(w) = s.parse::<u16>()
                                && (100..=900).contains(&w)
                            {
                                text_style.font_weight = FontWeight(w);
                            }
                        }
                        _ => {}
                    },
                    CssValue::Number(n)
                        if *n >= 100.0 && *n <= 900.0 && n.fract().abs() < f32::EPSILON =>
                    {
                        text_style.font_weight = FontWeight(*n as u16);
                    }
                    _ => {}
                }
            }

            // After font-size: optional `/` line-height, then font-family.
            let after = &values[font_size_idx + 1..];
            let family_start = if after
                .first()
                .is_some_and(|item| matches!(&item.value, CssValue::Keyword(k) if k == "/"))
            {
                if after.len() > 1 {
                    match resolve_css_calc_value(name, &after[1].value, text_flow_style) {
                        Some(CalcValue::Number(factor)) => {
                            text_flow_style.line_height = LineHeight::Number(factor);
                        }
                        Some(CalcValue::Length(lh_len)) => {
                            text_flow_style.line_height =
                                LineHeight::Px(length_to_px(&lh_len, text_flow_style.font_size));
                        }
                        Some(CalcValue::Angle(_)) | None => {}
                    }
                    2 // skip `/` and line-height value
                } else {
                    1 // skip bare `/`
                }
            } else {
                0
            };

            // Rest is font-family.
            let family_values = &values[font_size_idx + 1 + family_start..];
            if !family_values.is_empty() {
                let mut families = Vec::new();
                for item in family_values {
                    match &item.value {
                        CssValue::Keyword(k) if !k.is_empty() => families.push(k.to_string()),
                        CssValue::String(s) if !s.is_empty() => families.push(s.clone()),
                        _ => {}
                    }
                }
                if !families.is_empty() {
                    text_style.font_families = families;
                }
            }

            return Some(());
        }

        ("text-decoration", _) => {
            for item in value.iter() {
                match item {
                    CssValue::Keyword(k) => match k.as_str() {
                        "none" => text_style.text_decoration = TextDecoration::None,
                        "underline" => text_style.text_decoration = TextDecoration::Underline,
                        "line-through" => text_style.text_decoration = TextDecoration::LineThrough,
                        "overline" => text_style.text_decoration = TextDecoration::Overline,
                        _ => {}
                    },
                    _ => {
                        if let Some(c) = resolve_css_color(name, item, color_scheme) {
                            text_style.text_decoration_color = Some(c);
                        }
                    }
                }
            }
        }

        ("text-decoration-color", _) => {
            apply_property!(
                text_decoration_color,
                text_style,
                parent_text_style,
                DEFAULT_TEXT_STYLE,
                value,
                resolve_css_color(name, value.try_as_single()?, color_scheme).map(Some)?
            );
        }

        ("vertical-align", _) => {
            apply_property!(
                vertical_align,
                text_flow_style,
                parent_text_flow_style,
                DEFAULT_TEXT_FLOW_STYLE,
                value,
                separated_css_values_pat![Keyword(v)],
                match v.as_str() {
                    "sub" => VerticalAlign::Sub,
                    "super" | "sup" => VerticalAlign::Super,
                    _ => text_flow_style.vertical_align,
                }
            );
        }

        ("text-transform", _) => {
            apply_property!(
                text_transform,
                text_style,
                parent_text_style,
                DEFAULT_TEXT_STYLE,
                value,
                separated_css_values_pat![Keyword(v)],
                match v.as_str() {
                    "none" => TextTransform::None,
                    "uppercase" => TextTransform::Uppercase,
                    "lowercase" => TextTransform::Lowercase,
                    _ => TextTransform::None,
                }
            );
        }

        ("text-align", _) => {
            apply_property!(
                text_align,
                text_flow_style,
                parent_text_flow_style,
                DEFAULT_TEXT_FLOW_STYLE,
                value,
                separated_css_values_pat![Keyword(v)],
                match v.as_str() {
                    "left" => TextAlign::Left,
                    "center" => TextAlign::Center,
                    "right" => TextAlign::Right,
                    _ => return None,
                }
            );
        }

        ("white-space", _) => {
            apply_property!(
                white_space,
                text_flow_style,
                parent_text_flow_style,
                DEFAULT_TEXT_FLOW_STYLE,
                value,
                separated_css_values_pat![Keyword(v)],
                match v.as_str() {
                    "normal" => WhiteSpace::Normal,
                    "nowrap" => WhiteSpace::Nowrap,
                    "pre" => WhiteSpace::Pre,
                    "pre-wrap" => WhiteSpace::PreWrap,
                    "pre-line" => WhiteSpace::PreLine,
                    "break-spaces" => WhiteSpace::BreakSpaces,
                    _ => text_flow_style.white_space,
                }
            );
        }

        /* ======================
         * Box Model
         * ====================== */
        ("content", _) => {}

        // `counter-reset` and `counter-increment` are handled in the layout
        // builder's enter phase (counter state threading), not here.
        ("counter-reset", _) => {}
        ("counter-increment", _) => {}

        _ => return None,
    }
    Some(())
}
