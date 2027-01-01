//! Flex, alignment, and gap properties.

use super::*;

pub(super) fn handles(name: &str) -> bool {
    matches!(
        name,
        "flex-direction"
            | "flex-wrap"
            | "flex-flow"
            | "place-items"
            | "justify-items"
            | "justify-content"
            | "align-items"
            | "align-content"
            | "gap"
            | "flex"
            | "flex-grow"
            | "flex-basis"
            | "flex-shrink"
            | "place-self"
            | "align-self"
            | "justify-self"
            | "column-gap"
            | "row-gap"
    )
}

pub(super) fn apply(
    name: &str,
    value: &SeparatedCssValues,
    ctx: &mut ApplyContext<'_>,
) -> Option<()> {
    let ApplyContext {
        style: style_ref,
        text_flow_style: text_flow_style_ref,
        parent_style: parent_style_ref,
        ..
    } = ctx;
    let style = &mut **style_ref;
    let text_flow_style = &mut **text_flow_style_ref;
    let parent_style = &**parent_style_ref;
    match (name, value.as_separated_slice()) {
        ("flex-direction", _) => {
            apply_property!(
                flex_direction,
                style,
                parent_style,
                DEFAULT_STYLE,
                value,
                separated_css_values_pat![Keyword(v)],
                flex_direction_keyword(v)?
            );
        }

        ("flex-wrap", _) => {
            apply_property!(
                flex_wrap,
                style,
                parent_style,
                DEFAULT_STYLE,
                value,
                separated_css_values_pat![Keyword(v)],
                flex_wrap_keyword(v)?
            );
        }

        ("flex-flow", _) => {
            let (direction, wrap) = resolve_flex_flow(value)?;
            style.flex_direction = direction;
            style.flex_wrap = wrap;
        }

        ("place-items", _) => {
            let (align_keyword, justify_keyword) = match value.as_separated_slice() {
                separated_css_values_pat![Keyword(a)] => (a, a),
                separated_css_values_pat![Keyword(a) Keyword(b)] => (a, b),
                _ => return None,
            };
            style.align_items = resolve_align_items(align_keyword)?;
            style.justify_items = resolve_justify_items(justify_keyword)?;
        }

        ("justify-items", _) => {
            apply_property!(
                justify_items,
                style,
                parent_style,
                DEFAULT_STYLE,
                value,
                separated_css_values_pat![Keyword(v)],
                resolve_justify_items(v)?
            );
        }

        ("justify-content", _) => {
            apply_property!(
                justify_content,
                style,
                parent_style,
                DEFAULT_STYLE,
                value,
                separated_css_values_pat![Keyword(v)],
                match v.as_str() {
                    "flex-start" | "start" => JustifyContent::Start,
                    "center" => JustifyContent::Center,
                    "flex-end" | "end" => JustifyContent::End,
                    "space-between" => JustifyContent::SpaceBetween,
                    "space-around" => JustifyContent::SpaceAround,
                    "space-evenly" => JustifyContent::SpaceEvenly,
                    _ => return None,
                }
            );
        }

        ("align-items", _) => {
            apply_property!(
                align_items,
                style,
                parent_style,
                DEFAULT_STYLE,
                value,
                separated_css_values_pat![Keyword(v)],
                resolve_align_items(v)?
            );
        }

        ("align-content", _) => {
            apply_property!(
                align_content,
                style,
                parent_style,
                DEFAULT_STYLE,
                value,
                separated_css_values_pat![Keyword(v)],
                match v.as_str() {
                    "normal" | "stretch" => AlignContent::Stretch,
                    "flex-start" | "start" => AlignContent::Start,
                    "center" => AlignContent::Center,
                    "flex-end" | "end" => AlignContent::End,
                    "space-between" => AlignContent::SpaceBetween,
                    "space-around" => AlignContent::SpaceAround,
                    "space-evenly" => AlignContent::SpaceEvenly,
                    _ => return None,
                }
            );
        }

        ("gap", _) => match value.as_separated_slice() {
            separated_css_values_pat![row column] => {
                style.row_gap = resolve_css_len_auto_value(name, row, text_flow_style)?;
                style.column_gap = resolve_css_len_auto_value(name, column, text_flow_style)?;
            }
            _ if value.len() == 1 => {
                let gap = resolve_css_len_auto(name, value, text_flow_style)?;
                style.row_gap = gap.clone();
                style.column_gap = gap;
            }
            _ => {}
        },

        ("flex", _) => {
            let (grow, shrink, basis) = resolve_flex_shorthand(value, text_flow_style)?;
            style.item_style.flex_grow = grow;
            style.item_style.flex_shrink = shrink;
            style.item_style.flex_basis = basis;
        }

        ("flex-grow", _) => {
            style.item_style.flex_grow = match value.as_separated_slice() {
                separated_css_values_pat![Keyword(k)] if k == "initial" => {
                    DEFAULT_STYLE.item_style.flex_grow
                }
                separated_css_values_pat![Keyword(k)] if k == "inherit" => {
                    parent_style.item_style.flex_grow
                }
                separated_css_values_pat![Keyword(k)] if k == "unset" => {
                    DEFAULT_STYLE.item_style.flex_grow
                }
                separated_css_values_pat![Number(v)] if *v >= 0.0 => *v,
                _ => return None,
            };
        }

        ("flex-basis", _) => {
            style.item_style.flex_basis = match value.as_separated_slice() {
                separated_css_values_pat![Keyword(k)] if k == "initial" => {
                    DEFAULT_STYLE.item_style.flex_basis.clone()
                }
                separated_css_values_pat![Keyword(k)] if k == "inherit" => {
                    parent_style.item_style.flex_basis.clone()
                }
                separated_css_values_pat![Keyword(k)] if k == "unset" => {
                    DEFAULT_STYLE.item_style.flex_basis.clone()
                }
                _ => resolve_css_len_auto(name, value, text_flow_style)?,
            };
        }

        ("flex-shrink", _) => {
            style.item_style.flex_shrink = match value.as_separated_slice() {
                separated_css_values_pat![Keyword(k)] if k == "initial" => {
                    DEFAULT_STYLE.item_style.flex_shrink
                }
                separated_css_values_pat![Keyword(k)] if k == "inherit" => {
                    parent_style.item_style.flex_shrink
                }
                separated_css_values_pat![Keyword(k)] if k == "unset" => {
                    DEFAULT_STYLE.item_style.flex_shrink
                }
                separated_css_values_pat![Number(v)] if *v >= 0.0 => *v,
                _ => return None,
            };
        }

        ("place-self", _) => {
            match value.as_separated_slice() {
                separated_css_values_pat![Keyword(k)] if k == "initial" => {
                    style.item_style.align_self = DEFAULT_STYLE.item_style.align_self;
                    style.item_style.justify_self = DEFAULT_STYLE.item_style.justify_self;
                    return Some(());
                }
                separated_css_values_pat![Keyword(k)] if k == "inherit" => {
                    style.item_style.align_self = parent_style.item_style.align_self;
                    style.item_style.justify_self = parent_style.item_style.justify_self;
                    return Some(());
                }
                separated_css_values_pat![Keyword(k)] if k == "unset" => {
                    style.item_style.align_self = DEFAULT_STYLE.item_style.align_self;
                    style.item_style.justify_self = DEFAULT_STYLE.item_style.justify_self;
                    return Some(());
                }
                _ => {}
            }
            let (align_keyword, justify_keyword) = match value.as_separated_slice() {
                separated_css_values_pat![Keyword(a)] => (a, a),
                separated_css_values_pat![Keyword(a) Keyword(b)] => (a, b),
                _ => return None,
            };
            style.item_style.align_self = Some(resolve_align_items(align_keyword)?);
            style.item_style.justify_self = Some(resolve_justify_items(justify_keyword)?);
        }

        ("align-self", separated_css_values_pat![Keyword(v)]) => {
            style.item_style.align_self = Some(match v.as_str() {
                "stretch" => AlignItems::Stretch,
                "flex-start" | "start" => AlignItems::Start,
                "center" => AlignItems::Center,
                "flex-end" | "end" => AlignItems::End,
                "auto" => return Some(()),
                _ => return None,
            });
        }

        ("justify-self", separated_css_values_pat![Keyword(v)]) => {
            style.item_style.justify_self = Some(match v.as_str() {
                "stretch" => JustifyItems::Stretch,
                "flex-start" | "start" => JustifyItems::Start,
                "center" => JustifyItems::Center,
                "flex-end" | "end" => JustifyItems::End,
                "auto" => return Some(()),
                _ => return None,
            });
        }

        ("column-gap", _) => {
            apply_property!(
                column_gap,
                style,
                parent_style,
                DEFAULT_STYLE,
                value,
                resolve_css_len_auto(name, value, text_flow_style)?
            );
        }

        ("row-gap", _) => {
            apply_property!(
                row_gap,
                style,
                parent_style,
                DEFAULT_STYLE,
                value,
                resolve_css_len_auto(name, value, text_flow_style)?
            );
        }

        /* ======================
         * Grid
         * ====================== */
        _ => return None,
    }
    Some(())
}
