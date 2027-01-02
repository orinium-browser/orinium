//! Positioning, anchors, direction, writing mode, and insets.

use super::*;

pub(super) fn handles(name: &str) -> bool {
    matches!(
        name,
        "position"
            | "anchor-name"
            | "position-anchor"
            | "anchor-scope"
            | "direction"
            | "writing-mode"
            | "top"
            | "right"
            | "bottom"
            | "left"
            | "inset"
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
        parent_container_style: parent_container_style_ref,
        ..
    } = ctx;
    let style = &mut **style_ref;
    let container_style = &mut **container_style_ref;
    let text_flow_style = &mut **text_flow_style_ref;
    let parent_container_style = &**parent_container_style_ref;
    match (name, value.as_separated_slice()) {
        ("position", _) => {
            style.position.kind = match value.as_separated_slice() {
                separated_css_values_pat![Keyword(v)] => match v.to_ascii_lowercase().as_str() {
                    "static" => Position::Static,
                    "relative" => Position::Relative,
                    "absolute" => Position::Absolute,
                    "fixed" => Position::Fixed,
                    "sticky" => Position::Sticky,
                    _ => return None,
                },
                _ => return None,
            };
        }
        ("anchor-name", _) => {
            container_style.anchor.anchors.clear();
            if value.len() == 1 {
                let separated_css_values_pat![Keyword(k)] = value.as_separated_slice() else {
                    return None;
                };
                if !k.eq_ignore_ascii_case("none") {
                    if k.starts_with("--") {
                        container_style.anchor.anchors.push(k.to_string());
                    } else {
                        return None;
                    }
                }
            } else {
                for item in value.iter() {
                    if let CssValue::Keyword(k) = item {
                        if k.eq_ignore_ascii_case("none") {
                            continue;
                        }
                        if k.starts_with("--") {
                            container_style.anchor.anchors.push(k.to_string());
                        }
                    }
                }
            }
        }
        ("position-anchor", _) => match value.as_separated_slice() {
            separated_css_values_pat![Keyword(k)] if k.eq_ignore_ascii_case("auto") => {
                container_style.anchor.position_anchor = None;
            }
            separated_css_values_pat![Keyword(k)] if k.eq_ignore_ascii_case("none") => {
                container_style.anchor.position_anchor = None;
            }
            separated_css_values_pat![Keyword(k)] if k.starts_with("--") => {
                container_style.anchor.position_anchor = Some(k.to_string());
            }
            _ => return None,
        },
        ("anchor-scope", _) => match value.as_separated_slice() {
            separated_css_values_pat![Keyword(k)] if k.eq_ignore_ascii_case("none") => {
                container_style.anchor.anchor_scope = None;
            }
            separated_css_values_pat![Keyword(k)] if k.starts_with("--") => {
                container_style.anchor.anchor_scope = Some(k.to_string());
            }
            _ => return None,
        },
        ("direction", _) => {
            apply_property!(
                direction,
                container_style,
                parent_container_style,
                DEFAULT_CONTAINER_STYLE,
                value,
                separated_css_values_pat![Keyword(v)],
                match v.as_str() {
                    "ltr" => Direction::Ltr,
                    "rtl" => Direction::Rtl,
                    _ => return None,
                }
            );
        }
        ("writing-mode", _) => {
            apply_property!(
                writing_mode,
                container_style,
                parent_container_style,
                DEFAULT_CONTAINER_STYLE,
                value,
                separated_css_values_pat![Keyword(v)],
                match v.as_str() {
                    "horizontal-tb" => WritingMode::HorizontalTb,
                    "vertical-rl" => WritingMode::VerticalRl,
                    "vertical-lr" => WritingMode::VerticalLr,
                    _ => return None,
                }
            );
        }
        ("top", _) => {
            // Check for anchor()
            if let Some(single) = value.try_as_single()
                && let Some(spec) = parse_anchor_spec(single)
            {
                container_style.anchor.top = Some(spec.clone());
                style.position.top = spec.fallback.unwrap_or(ui_layout::LengthOrAuto::Auto);
                return Some(());
            }
            style.position.top = resolve_css_len_auto(name, value, text_flow_style)?;
        }
        ("right", _) => {
            if let Some(single) = value.try_as_single()
                && let Some(spec) = parse_anchor_spec(single)
            {
                container_style.anchor.right = Some(spec.clone());
                style.position.right = spec.fallback.unwrap_or(ui_layout::LengthOrAuto::Auto);
                return Some(());
            }
            style.position.right = resolve_css_len_auto(name, value, text_flow_style)?;
        }
        ("bottom", _) => {
            if let Some(single) = value.try_as_single()
                && let Some(spec) = parse_anchor_spec(single)
            {
                container_style.anchor.bottom = Some(spec.clone());
                style.position.bottom = spec.fallback.unwrap_or(ui_layout::LengthOrAuto::Auto);
                return Some(());
            }
            style.position.bottom = resolve_css_len_auto(name, value, text_flow_style)?;
        }
        ("left", _) => {
            if let Some(single) = value.try_as_single()
                && let Some(spec) = parse_anchor_spec(single)
            {
                container_style.anchor.left = Some(spec.clone());
                style.position.left = spec.fallback.unwrap_or(ui_layout::LengthOrAuto::Auto);
                return Some(());
            }
            style.position.left = resolve_css_len_auto(name, value, text_flow_style)?;
        }
        ("inset", _) => {
            let items = value.as_separated_slice();
            let (tv, rv, bv, lv): (&CssValue, &CssValue, &CssValue, &CssValue) = match items {
                [a] => {
                    let v = &a.value;
                    (v, v, v, v)
                }
                [vert, horiz] => {
                    let v = &vert.value;
                    let h = &horiz.value;
                    (v, h, v, h)
                }
                [t, h, b] => {
                    let t = &t.value;
                    let h = &h.value;
                    let b = &b.value;
                    (t, h, b, h)
                }
                [t, r, b, l] => (&t.value, &r.value, &b.value, &l.value),
                _ => return None,
            };
            for (side, cv) in [
                (AnchorInsetSide::Top, tv),
                (AnchorInsetSide::Right, rv),
                (AnchorInsetSide::Bottom, bv),
                (AnchorInsetSide::Left, lv),
            ] {
                if let CssValue::Function(nf, _) = cv
                    && nf.eq_ignore_ascii_case("anchor")
                    && let Some(spec) = parse_anchor_spec(cv)
                {
                    *container_style.anchor.inset_mut(side) = Some(spec.clone());
                    let fallback = spec.fallback.unwrap_or(ui_layout::LengthOrAuto::Auto);
                    match side {
                        AnchorInsetSide::Top => style.position.top = fallback,
                        AnchorInsetSide::Right => style.position.right = fallback,
                        AnchorInsetSide::Bottom => style.position.bottom = fallback,
                        AnchorInsetSide::Left => style.position.left = fallback,
                    }
                    continue;
                }
                let resolved = match cv {
                    CssValue::Keyword(s) if s.eq_ignore_ascii_case("auto") => {
                        ui_layout::LengthOrAuto::Auto
                    }
                    _ => {
                        ui_layout::LengthOrAuto::Length(resolve_css_len(name, cv, text_flow_style)?)
                    }
                };
                match side {
                    AnchorInsetSide::Top => style.position.top = resolved,
                    AnchorInsetSide::Right => style.position.right = resolved,
                    AnchorInsetSide::Bottom => style.position.bottom = resolved,
                    AnchorInsetSide::Left => style.position.left = resolved,
                }
            }
        }

        /* ======================
         * Overflow
         * ====================== */
        _ => return None,
    }
    Some(())
}
