//! Value parsers shared by CSS property appliers.

use super::*;

pub(super) fn expand_box<T: Clone, F>(
    name: &str,
    value: &SeparatedCssValues,
    text_flow_style: &TextFlowStyle,
    resolve: &impl Fn(&str, &CssValue, &TextFlowStyle) -> Option<T>,
    mut set: F,
) -> Option<()>
where
    F: FnMut(T, T, T, T),
{
    let eval = |item: &SeparatedCssValue| resolve(name, &item.value, text_flow_style);

    match value.as_separated_slice() {
        [a] => {
            let a = eval(a)?;
            set(a.clone(), a.clone(), a.clone(), a);
        }
        [v, h] => {
            let v = eval(v)?;
            let h = eval(h)?;
            set(v.clone(), h.clone(), v.clone(), h);
        }
        [t, h, b] => {
            let t = eval(t)?;
            let h = eval(h)?;
            let b = eval(b)?;
            set(t.clone(), h.clone(), b.clone(), h);
        }
        [t, r, b, l] => {
            let t = eval(t)?;
            let r = eval(r)?;
            let b = eval(b)?;
            let l = eval(l)?;
            set(t, r, b, l);
        }
        _ => return None,
    }

    Some(())
}

/// Split a border-radius value list on the `Keyword("/")` token into
/// its horizontal and vertical components. Without a slash the vertical
/// list is empty (meaning "use the horizontal value").
pub(super) fn split_radius_lists(
    value: &SeparatedCssValues,
) -> (&[SeparatedCssValue], &[SeparatedCssValue]) {
    let items = value.as_separated_slice();
    match items
        .iter()
        .position(|item| matches!(&item.value, CssValue::Keyword(k) if k == "/"))
    {
        Some(index) => (&items[..index], &items[index + 1..]),
        None => (items, &[]),
    }
}

/// Expand a 1/2/3/4-value list to per-corner lengths in CSS order
/// [top-left, top-right, bottom-right, bottom-left].
pub(super) fn expand_radius_axis(
    name: &str,
    values: &[SeparatedCssValue],
    text_flow_style: &TextFlowStyle,
) -> Option<[Length; 4]> {
    let eval = |item: &SeparatedCssValue| resolve_css_len(name, &item.value, text_flow_style);
    match values {
        [a] => {
            let a = eval(a)?;
            Some([a.clone(), a.clone(), a.clone(), a])
        }
        [v, h] => {
            let v = eval(v)?;
            let h = eval(h)?;
            Some([v.clone(), h.clone(), v.clone(), h])
        }
        [t, h, b] => {
            let t = eval(t)?;
            let h = eval(h)?;
            let b = eval(b)?;
            Some([t.clone(), h.clone(), b.clone(), h])
        }
        [t, r, b, l] => {
            let t = eval(t)?;
            let r = eval(r)?;
            let b = eval(b)?;
            let l = eval(l)?;
            Some([t, r, b, l])
        }
        _ => None,
    }
}

/// Parse a `border-radius` shorthand value (1-4 lengths per axis, optional
/// elliptical `/` form) into the four corners.
pub(super) fn parse_border_radius_shorthand(
    name: &str,
    value: &SeparatedCssValues,
    text_flow_style: &TextFlowStyle,
) -> Option<(CornerRadius, CornerRadius, CornerRadius, CornerRadius)> {
    let (horiz, vert) = split_radius_lists(value);
    let h = expand_radius_axis(name, horiz, text_flow_style)?;
    let v = if vert.is_empty() {
        h.clone()
    } else {
        expand_radius_axis(name, vert, text_flow_style)?
    };
    Some((
        CornerRadius {
            x: h[0].clone(),
            y: v[0].clone(),
        },
        CornerRadius {
            x: h[1].clone(),
            y: v[1].clone(),
        },
        CornerRadius {
            x: h[2].clone(),
            y: v[2].clone(),
        },
        CornerRadius {
            x: h[3].clone(),
            y: v[3].clone(),
        },
    ))
}

/// Parse a single-corner radius value: one length, two lengths (`rx ry`)
/// or the elliptical `rx / ry` form.
pub(super) fn parse_corner_radius(
    name: &str,
    value: &SeparatedCssValues,
    text_flow_style: &TextFlowStyle,
) -> Option<CornerRadius> {
    let (horiz, vert) = split_radius_lists(value);
    let x = expand_radius_axis(name, horiz, text_flow_style)?;
    let y = if vert.is_empty() {
        x.clone()
    } else {
        expand_radius_axis(name, vert, text_flow_style)?
    };
    Some(CornerRadius {
        x: x[0].clone(),
        y: y[0].clone(),
    })
}

/// Whether a single `overflow` keyword enables scrolling on an axis.
pub(super) fn overflow_scrollable(keyword: &str) -> Option<bool> {
    match keyword {
        "visible" | "clip" => Some(false),
        "hidden" | "scroll" | "auto" => Some(true),
        _ => None,
    }
}

/// Expand an `overflow` shorthand (1 or 2 keywords) into per-axis flags.
pub(super) fn overflow_flags(value: &SeparatedCssValues) -> Option<(bool, bool)> {
    match value.as_separated_slice() {
        separated_css_values_pat![Keyword(k)] => overflow_scrollable(k).map(|b| (b, b)),
        separated_css_values_pat![Keyword(x) Keyword(y)] => {
            Some((overflow_scrollable(x)?, overflow_scrollable(y)?))
        }
        _ => None,
    }
}

/// Resolve a color token, mapping `currentColor` to the element's
/// computed text color when supplied.
pub(super) fn resolve_color_token(
    name: &str,
    token: &CssValue,
    color_scheme: ColorScheme,
    current_color: Option<Color>,
) -> Option<Color> {
    if !could_be_css_color(token) {
        return None;
    }

    if let CssValue::Keyword(k) = token
        && k.eq_ignore_ascii_case("currentColor")
    {
        return current_color;
    }
    resolve_css_color(name, token, color_scheme)
}

/// Resolve one `outline-style` keyword.
pub(super) fn parse_outline_style(keyword: &str) -> Option<BorderStyle> {
    match keyword.to_ascii_lowercase().as_str() {
        "none" => Some(BorderStyle::None),
        "solid" | "auto" => Some(BorderStyle::Solid),
        "dashed" => Some(BorderStyle::Dashed),
        "dotted" => Some(BorderStyle::Dotted),
        _ => None,
    }
}

/// Parse `transform-origin` (`<position>` with optional ignored z value).
pub(super) fn parse_transform_origin(
    name: &str,
    value: &SeparatedCssValues,
    text_flow_style: &TextFlowStyle,
) -> Option<TransformOrigin> {
    enum Part {
        X(Length),
        Y(Length),
        Center,
        Offset(Length),
    }
    let part = |cv: &CssValue| -> Option<Part> {
        if let CssValue::Keyword(k) = cv {
            match k.to_ascii_lowercase().as_str() {
                "left" => return Some(Part::X(Length::Percent(0.0))),
                "right" => return Some(Part::X(Length::Percent(100.0))),
                "top" => return Some(Part::Y(Length::Percent(0.0))),
                "bottom" => return Some(Part::Y(Length::Percent(100.0))),
                "center" => return Some(Part::Center),
                _ => {}
            }
        }
        let len = resolve_css_len(name, cv, text_flow_style)?;
        Some(Part::Offset(len))
    };
    let axis_x = |p: Part| -> Option<Length> {
        match p {
            Part::X(l) | Part::Offset(l) => Some(l),
            Part::Center => Some(Length::Percent(50.0)),
            Part::Y(_) => None,
        }
    };
    let axis_y = |p: Part| -> Option<Length> {
        match p {
            Part::Y(l) | Part::Offset(l) => Some(l),
            Part::Center => Some(Length::Percent(50.0)),
            Part::X(_) => None,
        }
    };
    let items = value.as_separated_slice();
    if items.is_empty() || items.len() > 3 {
        return None;
    }
    // An optional third value is the z offset, which layout ignores.
    if let Some(third) = items.get(2) {
        part(&third.value)?;
    }
    let (x, y) = match items {
        [only] => match part(&only.value)? {
            Part::Y(y) => (Length::Percent(50.0), y),
            Part::X(x) => (x, Length::Percent(50.0)),
            Part::Center => (Length::Percent(50.0), Length::Percent(50.0)),
            Part::Offset(x) => (x, Length::Percent(50.0)),
        },
        [a, b, ..] => {
            let pa = part(&a.value)?;
            let pb = part(&b.value)?;
            match (&pa, &pb) {
                (Part::Y(_), _) => (axis_x(pb)?, axis_y(pa)?),
                _ => (axis_x(pa)?, axis_y(pb)?),
            }
        }
        _ => return None,
    };
    Some(TransformOrigin { x, y })
}

/// Parse a comma-separated `box-shadow` list.
pub(super) fn parse_box_shadows(
    name: &str,
    value: &SeparatedCssValues,
    text_flow_style: &TextFlowStyle,
    color_scheme: ColorScheme,
    current_color: Color,
) -> Option<Vec<BoxShadow>> {
    let mut groups: Vec<Vec<&CssValue>> = Vec::new();
    let mut current: Vec<&CssValue> = Vec::new();
    for item in value.as_separated_slice() {
        current.push(&item.value);
        if item.separator == ValueSeparator::Comma {
            groups.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        groups.push(current);
    }
    if groups.is_empty() {
        return None;
    }
    let mut shadows = Vec::with_capacity(groups.len());
    for group in groups {
        let mut inset = false;
        let mut color: Option<Color> = None;
        let mut lengths: Vec<Length> = Vec::new();
        for cv in group {
            if let CssValue::Keyword(k) = cv
                && k.eq_ignore_ascii_case("inset")
                && !inset
            {
                inset = true;
                continue;
            }
            if color.is_none()
                && let Some(c) = resolve_color_token(name, cv, color_scheme, Some(current_color))
            {
                color = Some(c);
                continue;
            }
            if lengths.len() < 4
                && let Some(l) = resolve_css_len(name, cv, text_flow_style)
            {
                lengths.push(l);
                continue;
            }
            return None;
        }
        if !(2..=4).contains(&lengths.len()) {
            return None;
        }
        let zero = Length::Px(0.0);
        shadows.push(BoxShadow {
            offset_x: lengths[0].clone(),
            offset_y: lengths[1].clone(),
            blur: lengths.get(2).cloned().unwrap_or_else(|| zero.clone()),
            spread: lengths.get(3).cloned().unwrap_or(zero),
            color: color.unwrap_or(current_color),
            inset,
        });
    }
    Some(shadows)
}

pub(super) fn parse_border_shorthand(
    name: &str,
    value: &SeparatedCssValues,
    text_flow_style: &TextFlowStyle,
    color_scheme: ColorScheme,
) -> Option<(Option<Length>, Option<BorderStyle>, Option<Color>)> {
    let mut width: Option<Length> = None;
    let mut style_v: Option<BorderStyle> = None;
    let mut color_v: Option<Color> = None;

    for token in value.iter() {
        // try as length (numeric lengths)
        if width.is_none()
            && let Some(l) = resolve_css_len(name, token, text_flow_style)
        {
            width = Some(l);
            continue;
        }

        // try as width keyword (thin/medium/thick). Check keywords before style keywords.
        if width.is_none()
            && let CssValue::Keyword(s) = token
        {
            match s.as_str().to_ascii_lowercase().as_str() {
                "thin" => {
                    width = Some(Length::Px(1.0));
                    continue;
                }
                "medium" => {
                    width = Some(Length::Px(3.0));
                    continue;
                }
                "midium" => {
                    width = Some(Length::Px(3.0));
                    continue;
                } // common misspelling
                "thick" => {
                    width = Some(Length::Px(5.0));
                    continue;
                }
                _ => {}
            }
        }

        // try as style keyword
        if style_v.is_none()
            && let CssValue::Keyword(s) = token
        {
            let s_lower = s.as_str();
            let parsed = match s_lower {
                "none" => Some(BorderStyle::None),
                "solid" => Some(BorderStyle::Solid),
                "dashed" => Some(BorderStyle::Dashed),
                "dotted" => Some(BorderStyle::Dotted),
                "inset" | "outset" | "groove" | "ridge" | "double" | "hidden" => {
                    // stub
                    style_v = Some(BorderStyle::Solid);
                    continue;
                }
                _ => None,
            };

            if let Some(p) = parsed {
                style_v = Some(p);
                continue;
            }
        }

        // try as color
        if color_v.is_none()
            && let Some(c) = resolve_css_color(name, token, color_scheme)
        {
            color_v = Some(c);
            continue;
        }

        // unknown token: ignore
    }

    Some((width, style_v, color_v))
}

pub(super) fn parse_clip_path(
    name: &str,
    value: &SeparatedCssValues,
    text_flow_style: &TextFlowStyle,
) -> Option<ClipPath> {
    match value.as_separated_slice() {
        separated_css_values_pat![Keyword(kw)] if kw.eq_ignore_ascii_case("none") => {
            Some(ClipPath::None)
        }

        separated_css_values_pat![Function(func, args)] if func.eq_ignore_ascii_case("circle") => {
            let mut radius = 0.5f32; // default: closest-side
            let mut center_x = 0.5f32;
            let mut center_y = 0.5f32;
            let mut after_at = false;

            for arg in args.iter() {
                match arg {
                    CssValue::Keyword(k) if k.eq_ignore_ascii_case("at") => {
                        after_at = true;
                    }
                    CssValue::Keyword(k) if k.eq_ignore_ascii_case("closest-side") => {
                        if !after_at {
                            radius = 0.5;
                        }
                    }
                    CssValue::Keyword(k) if k.eq_ignore_ascii_case("farthest-side") => {
                        if !after_at {
                            radius = 1.0;
                        }
                    }
                    CssValue::Keyword(k) if k.eq_ignore_ascii_case("farthest-corner") => {
                        if !after_at {
                            radius = std::f32::consts::SQRT_2;
                        }
                    }
                    CssValue::Length(v, unit) => {
                        let pct = match unit {
                            Unit::Percent => v / 100.0,
                            _ => resolve_css_len(name, arg, text_flow_style)
                                .map(|l| length_to_px(&l, text_flow_style.font_size) / 100.0)
                                .unwrap_or(0.0),
                        };
                        if after_at {
                            // Two position values: x y
                            if center_x != 0.5 {
                                // already have x, this is y
                                center_y = pct;
                            } else {
                                center_x = pct;
                            }
                        } else {
                            radius = pct;
                        }
                    }
                    CssValue::Number(n) => {
                        if after_at {
                            if center_x != 0.5 {
                                center_y = *n;
                            } else {
                                center_x = *n;
                            }
                        } else {
                            radius = *n;
                        }
                    }
                    _ => {}
                }
            }
            Some(ClipPath::Circle {
                radius: radius.clamp(0.0, 1.0),
                center_x: center_x.clamp(0.0, 1.0),
                center_y: center_y.clamp(0.0, 1.0),
            })
        }

        separated_css_values_pat![Function(func, args)] if func.eq_ignore_ascii_case("ellipse") => {
            let mut rx = 0.5f32;
            let mut ry = 0.5f32;
            let mut center_x = 0.5f32;
            let mut center_y = 0.5f32;
            let mut after_at = false;
            let mut got_ry = false;

            for arg in args.iter() {
                match arg {
                    CssValue::Keyword(k) if k.eq_ignore_ascii_case("at") => {
                        after_at = true;
                    }
                    CssValue::Keyword(k)
                        if k.eq_ignore_ascii_case("closest-side")
                            || k.eq_ignore_ascii_case("farthest-side")
                            || k.eq_ignore_ascii_case("farthest-corner") =>
                    {
                        // keyword sizes: use defaults
                    }
                    CssValue::Length(v, unit) => {
                        let pct = match unit {
                            Unit::Percent => v / 100.0,
                            _ => resolve_css_len(name, arg, text_flow_style)
                                .map(|l| length_to_px(&l, text_flow_style.font_size) / 100.0)
                                .unwrap_or(0.0),
                        };
                        if after_at {
                            if center_x != 0.5 {
                                center_y = pct;
                            } else {
                                center_x = pct;
                            }
                        } else if !got_ry {
                            rx = pct;
                            got_ry = true;
                        } else {
                            ry = pct;
                        }
                    }
                    CssValue::Number(n) => {
                        if after_at {
                            if center_x != 0.5 {
                                center_y = *n;
                            } else {
                                center_x = *n;
                            }
                        } else if !got_ry {
                            rx = *n;
                            got_ry = true;
                        } else {
                            ry = *n;
                        }
                    }
                    _ => {}
                }
            }
            Some(ClipPath::Ellipse {
                rx: rx.clamp(0.0, 1.0),
                ry: ry.clamp(0.0, 1.0),
                center_x: center_x.clamp(0.0, 1.0),
                center_y: center_y.clamp(0.0, 1.0),
            })
        }

        separated_css_values_pat![Function(func, args)] if func.eq_ignore_ascii_case("inset") => {
            let mut top = 0.0f32;
            let mut right = 0.0f32;
            let mut bottom = 0.0f32;
            let mut left = 0.0f32;
            let mut idx = 0;

            for arg in args.iter() {
                if let CssValue::Keyword(k) = arg
                    && k.eq_ignore_ascii_case("round")
                {
                    break; // round keywords / border-radius not yet supported
                }
                let pct = match arg {
                    CssValue::Length(v, Unit::Percent) => v / 100.0,
                    CssValue::Length(v, _) => resolve_css_len(name, arg, text_flow_style)
                        .map(|l| length_to_px(&l, text_flow_style.font_size) / 100.0)
                        .unwrap_or(*v / 100.0),
                    CssValue::Number(n) => *n,
                    _ => continue,
                };
                match idx {
                    0 => {
                        top = pct;
                        right = pct;
                        bottom = pct;
                        left = pct;
                    }
                    1 => {
                        right = pct;
                        left = pct;
                    }
                    2 => bottom = pct,
                    3 => left = pct,
                    _ => {}
                }
                idx += 1;
            }
            Some(ClipPath::Inset {
                top: top.clamp(0.0, 1.0),
                right: right.clamp(0.0, 1.0),
                bottom: bottom.clamp(0.0, 1.0),
                left: left.clamp(0.0, 1.0),
            })
        }

        // Legacy `rect(<top> <right> <bottom> <left>)` shorthand, still used
        // by GitHub's `.sr-only` utilities (`clip-path: rect(0 0 0 0)`).
        //
        // Unlike `inset()`, the four numbers are offsets from the box's
        // top-left corner: the clip rectangle spans x ∈ [left, right) and
        // y ∈ [top, bottom). `rect(0 0 0 0)` is therefore a zero-area
        // rectangle (unlike `inset(0 0 0 0)`, which covers the whole box).
        separated_css_values_pat![Function(func, args)] if func.eq_ignore_ascii_case("rect") => {
            let mut top = 0.0f32;
            let mut right = 0.0f32;
            let mut bottom = 0.0f32;
            let mut left = 0.0f32;
            let mut idx = 0;

            for arg in args.iter() {
                let pct = match arg {
                    CssValue::Length(v, Unit::Percent) => v / 100.0,
                    CssValue::Length(v, _) => resolve_css_len(name, arg, text_flow_style)
                        .map(|l| length_to_px(&l, text_flow_style.font_size) / 100.0)
                        .unwrap_or(*v / 100.0),
                    CssValue::Number(n) => *n,
                    _ => continue,
                };
                match idx {
                    0 => top = pct,
                    1 => right = pct,
                    2 => bottom = pct,
                    3 => left = pct,
                    _ => {}
                }
                idx += 1;
            }
            Some(ClipPath::Inset {
                top: top.clamp(0.0, 1.0),
                left: left.clamp(0.0, 1.0),
                right: (1.0 - right).clamp(0.0, 1.0),
                bottom: (1.0 - bottom).clamp(0.0, 1.0),
            })
        }

        separated_css_values_pat![Function(func, args)] if func.eq_ignore_ascii_case("polygon") => {
            let mut points = Vec::new();
            let mut x_opt: Option<f32> = None;
            for arg in args.iter() {
                match arg {
                    CssValue::Length(v, Unit::Percent) => {
                        let pct = v / 100.0;
                        if let Some(x) = x_opt.take() {
                            points.push((x, pct));
                        } else {
                            x_opt = Some(pct);
                        }
                    }
                    CssValue::Length(v, _) => {
                        let pct = resolve_css_len(name, arg, text_flow_style)
                            .map(|l| length_to_px(&l, text_flow_style.font_size) / 100.0)
                            .unwrap_or(*v / 100.0);
                        if let Some(x) = x_opt.take() {
                            points.push((x, pct));
                        } else {
                            x_opt = Some(pct);
                        }
                    }
                    CssValue::Number(n) => {
                        if let Some(x) = x_opt.take() {
                            points.push((x, *n));
                        } else {
                            x_opt = Some(*n);
                        }
                    }
                    CssValue::Keyword(k)
                        if k.eq_ignore_ascii_case("fill")
                            || k.eq_ignore_ascii_case("stroke")
                            || k.eq_ignore_ascii_case("evenodd") =>
                    {
                        // fill-rule keywords: ignore
                    }
                    _ => {}
                }
            }
            if points.is_empty() {
                None
            } else {
                Some(ClipPath::Polygon { points })
            }
        }

        _ => None,
    }
}
