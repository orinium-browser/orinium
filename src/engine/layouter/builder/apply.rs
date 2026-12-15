use std::sync::LazyLock;

use smol_str::SmolStr;

use crate::engine::css::values::{CssValue, Unit};
use crate::engine::layouter::builder::css_resolve::{parse_grid, parse_grid_template};
use crate::engine::layouter::types::{
    CssAspectRatio, CursorKeyword, CursorStyle, CustomCursor, ObjectFit,
};
use crate::engine::renderer_model::AffineTransform;

use ui_layout::{
    AlignContent, AlignItems, BoxSizing, Display, FlexDirection, FlexWrap, GridPlacement,
    JustifyContent, JustifyItems, Length, LengthOrAuto, OuterDisplay, Position, Style,
};

use super::{
    CalcValue, apply_background_shorthand_geometry, extract_font_families, length_to_px,
    one_or_two_values, parse_background_position, parse_background_repeat,
    parse_background_shorthand, parse_background_size, parse_grid_line, parse_grid_line_end,
    parse_grid_placement, parse_grid_template_areas, parse_grid_tracks, resolve_calc_value,
    resolve_css_color, resolve_css_len, resolve_css_len_auto, resolve_font_size_px,
};
use crate::engine::layouter::builder::parse_anchor_spec;
use crate::engine::layouter::types::{
    AnchorInsetSide, Background, BorderRadius, BorderStyle, ClipPath, Color, ColorScheme,
    ContainerStyle, CornerRadius, CssClear, CssFloat, Direction, FontStyle, FontWeight, LineHeight,
    Overflow, TextAlign, TextDecoration, TextFlowStyle, TextStyle, TextTransform, VerticalAlign,
    Visibility, WhiteSpace, WritingMode,
};

macro_rules! apply_property {
    ($field:ident, $target:ident, $parent:ident, $default:expr, $value:expr, $parse:expr) => {
        $target.$field = if let CssValue::Keyword(v) = $value
            && v == "initial"
        {
            $default.$field.clone()
        } else if let CssValue::Keyword(v) = $value
            && v == "inherit"
        {
            $parent.$field.clone()
        } else if let CssValue::Keyword(v) = $value
            && v == "unset"
        {
            $default.$field.clone()
        } else {
            $parse
        };
    };

    ($field:ident, $target:ident, $parent:ident, $default:expr, $value:expr, $pattern:pat, $parse:expr) => {
        $target.$field = if let CssValue::Keyword(v) = $value
            && v == "initial"
        {
            $default.$field.clone()
        } else if let CssValue::Keyword(v) = $value
            && v == "inherit"
        {
            $parent.$field.clone()
        } else if let CssValue::Keyword(v) = $value
            && v == "unset"
        {
            $default.$field.clone()
        } else if let $pattern = $value {
            $parse
        } else {
            return None;
        };
    };
}

static DEFAULT_STYLE: LazyLock<Style> = LazyLock::new(Style::default);
static DEFAULT_CONTAINER_STYLE: LazyLock<ContainerStyle> = LazyLock::new(ContainerStyle::default);
static DEFAULT_TEXT_STYLE: LazyLock<TextStyle> = LazyLock::new(TextStyle::default);
static DEFAULT_TEXT_FLOW_STYLE: LazyLock<TextFlowStyle> = LazyLock::new(TextFlowStyle::default);

/// Parses the ratio and optional leading or trailing `auto` in `aspect-ratio`.
fn parse_aspect_ratio(value: &CssValue, flow: &TextFlowStyle) -> Option<CssAspectRatio> {
    let values = match value {
        CssValue::List(values) => values.as_slice(),
        value => std::slice::from_ref(value),
    };
    let (auto, ratio) = match values {
        [CssValue::Keyword(key), rest @ ..] if key.eq_ignore_ascii_case("auto") => (true, rest),
        [rest @ .., CssValue::Keyword(key)] if key.eq_ignore_ascii_case("auto") => (true, rest),
        _ => (false, values),
    };
    let number = |v: &CssValue| {
        if !matches!(v, CssValue::Number(_) | CssValue::Function(..)) {
            return None;
        }
        match resolve_calc_value("aspect-ratio", v, flow)? {
            CalcValue::Number(n) if n.is_finite() && n >= 0.0 => Some(n),
            _ => None,
        }
    };
    let (numerator, denominator) = match ratio {
        [w] => (number(w)?, 1.0),
        [w, CssValue::Keyword(slash), h] if slash == "/" => (number(w)?, number(h)?),
        _ => return None,
    };
    Some(CssAspectRatio {
        auto,
        numerator,
        denominator,
    })
}

pub fn blockify_out_of_flow_positioned(style: &mut Style) {
    if style.position.kind.is_out_of_flow()
        && style.display.outer() == Some(OuterDisplay::Inline)
        && let Display::OutsideInner { inner, .. } = style.display
    {
        style.display = Display::OutsideInner {
            outer: OuterDisplay::Block,
            inner,
        };
    }
}

fn resolve_flex_shorthand(
    value: &CssValue,
    text_flow_style: &TextFlowStyle,
) -> Option<(f32, f32, LengthOrAuto)> {
    let zero_basis = LengthOrAuto::Length(Length::Percent(0.0));

    match value {
        CssValue::Keyword(keyword) => match keyword.as_str() {
            "none" => Some((0.0, 0.0, LengthOrAuto::Auto)),
            "auto" => Some((1.0, 1.0, LengthOrAuto::Auto)),
            "initial" => Some((0.0, 1.0, LengthOrAuto::Auto)),
            "unset" => Some((0.0, 1.0, LengthOrAuto::Auto)),
            _ => None,
        },
        CssValue::Number(grow) if *grow >= 0.0 => Some((*grow, 1.0, zero_basis)),
        CssValue::Length(_, _) => Some((
            1.0,
            1.0,
            resolve_css_len_auto("flex", value, text_flow_style)?,
        )),
        CssValue::List(values) => match values.as_slice() {
            [CssValue::Number(grow), CssValue::Number(shrink)]
                if *grow >= 0.0 && *shrink >= 0.0 =>
            {
                Some((*grow, *shrink, zero_basis))
            }
            [CssValue::Number(grow), basis] if *grow >= 0.0 => Some((
                *grow,
                1.0,
                resolve_css_len_auto("flex", basis, text_flow_style)?,
            )),
            [CssValue::Number(grow), CssValue::Number(shrink), basis]
                if *grow >= 0.0 && *shrink >= 0.0 =>
            {
                Some((
                    *grow,
                    *shrink,
                    resolve_css_len_auto("flex", basis, text_flow_style)?,
                ))
            }
            _ => None,
        },
        _ => None,
    }
}

fn flex_direction_keyword(keyword: &str) -> Option<FlexDirection> {
    match keyword {
        "row" => Some(FlexDirection::Row),
        "column" => Some(FlexDirection::Column),
        "row-reverse" => Some(FlexDirection::RowReverse),
        "column-reverse" => Some(FlexDirection::ColumnReverse),
        _ => None,
    }
}

fn flex_wrap_keyword(keyword: &str) -> Option<FlexWrap> {
    match keyword {
        "nowrap" => Some(FlexWrap::NoWrap),
        "wrap" => Some(FlexWrap::Wrap),
        "wrap-reverse" => Some(FlexWrap::WrapReverse),
        _ => None,
    }
}

fn resolve_flex_flow(value: &CssValue) -> Option<(FlexDirection, FlexWrap)> {
    let values = match value {
        CssValue::Keyword(keyword) if keyword == "initial" => {
            return Some((FlexDirection::Row, FlexWrap::NoWrap));
        }
        CssValue::Keyword(_) => std::slice::from_ref(value),
        CssValue::List(values) if (1..=2).contains(&values.len()) => values.as_slice(),
        _ => return None,
    };
    let mut direction = None;
    let mut wrap = None;
    for value in values {
        let CssValue::Keyword(keyword) = value else {
            return None;
        };
        if let Some(parsed) = flex_direction_keyword(keyword) {
            if direction.replace(parsed).is_some() {
                return None;
            }
        } else {
            let parsed = flex_wrap_keyword(keyword)?;
            if wrap.replace(parsed).is_some() {
                return None;
            }
        }
    }

    Some((
        direction.unwrap_or(FlexDirection::Row),
        wrap.unwrap_or(FlexWrap::NoWrap),
    ))
}

fn resolve_justify_items(keyword: &str) -> Option<JustifyItems> {
    match keyword {
        "stretch" => Some(JustifyItems::Stretch),
        "flex-start" | "start" => Some(JustifyItems::Start),
        "center" => Some(JustifyItems::Center),
        "flex-end" | "end" => Some(JustifyItems::End),
        _ => None,
    }
}

fn resolve_align_items(keyword: &str) -> Option<AlignItems> {
    match keyword {
        "stretch" => Some(AlignItems::Stretch),
        "flex-start" | "start" => Some(AlignItems::Start),
        "center" => Some(AlignItems::Center),
        "flex-end" | "end" => Some(AlignItems::End),
        _ => None,
    }
}

/// Convert an angle-valued `CssValue` to radians.
fn transform_angle_radians(value: &CssValue) -> Option<f32> {
    match value {
        CssValue::Length(v, Unit::Deg) => Some(v.to_radians()),
        CssValue::Length(v, Unit::Rad) => Some(*v),
        CssValue::Length(v, Unit::Grad) => Some(v * std::f32::consts::PI / 200.0),
        CssValue::Length(v, Unit::Turn) => Some(v * 2.0 * std::f32::consts::PI),
        CssValue::Number(n) => Some(n.to_radians()),
        _ => None,
    }
}

/// Resolve a length-ish transform argument to pixels, falling back to the raw
/// value for unitless numbers.
///
/// `element_size` is the element's resolved (width, height) in pixels when
/// known. Per CSS Transforms, `translate` percentages resolve against the
/// element's own box dimensions on the appropriate axis, not against font-size.
/// When `element_size` is `None`, fall back to `font_size` for compatibility.
fn transform_length_px(
    name: &str,
    value: &CssValue,
    text_flow_style: &TextFlowStyle,
    element_size: Option<(f32, f32)>,
    is_x: bool,
) -> Option<f32> {
    match value {
        CssValue::Number(n) => Some(*n),
        _ => {
            let len = resolve_css_len(name, std::slice::from_ref(value), text_flow_style)?;
            match len {
                Length::Px(v) => Some(v),
                Length::Percent(p) => {
                    let base = if is_x {
                        element_size
                            .map(|(w, _)| w)
                            .unwrap_or(text_flow_style.font_size)
                    } else {
                        element_size
                            .map(|(_, h)| h)
                            .unwrap_or(text_flow_style.font_size)
                    };
                    Some(base * p / 100.0)
                }
                _ => Some(length_to_px(&len, text_flow_style.font_size)),
            }
        }
    }
}

/// Flatten the comma-separated argument groups of a transform function into a
/// single component list, e.g. `scale(1.5, 2)` and `scale(1.5 2)` both yield
/// `[Number(1.5), Number(2)]`.
fn flatten_function_args(args: &[Vec<CssValue>]) -> Vec<&CssValue> {
    args.iter().flatten().collect()
}

/// Parse a single CSS `transform()` function into an [`AffineTransform`].
///
/// CSS composes transform functions left-to-right (the first listed function is
/// applied first), so callers compose results with
/// `accumulated.then(&next)`.
///
/// `style` provides the element's resolved width/height so that `translate`
/// percentages can resolve against the element's own box dimensions per CSS
/// Transforms.
fn parse_transform_function(
    name: &str,
    func: &CssValue,
    style: &Style,
    text_flow_style: &TextFlowStyle,
) -> Option<AffineTransform> {
    let CssValue::Function(fn_name, args) = func else {
        return None;
    };
    let flat = flatten_function_args(args);

    let element_width = match style.size.width {
        LengthOrAuto::Length(Length::Px(v)) => Some(v),
        _ => None,
    };
    let element_height = match style.size.height {
        LengthOrAuto::Length(Length::Px(v)) => Some(v),
        _ => None,
    };
    let element_size = match (element_width, element_height) {
        (Some(w), Some(h)) => Some((w, h)),
        _ => None,
    };

    match fn_name.to_ascii_lowercase().as_str() {
        "none" => Some(AffineTransform::identity()),

        "rotate" => {
            let angle = transform_angle_radians(flat.first()?)?;
            Some(AffineTransform::rotate(angle))
        }

        "scale" => {
            let sx = transform_length_px(name, flat.first()?, text_flow_style, element_size, true)?;
            let sy = flat
                .get(1)
                .and_then(|v| transform_length_px(name, v, text_flow_style, element_size, true))
                .unwrap_or(sx);
            Some(AffineTransform::scale(sx, sy))
        }

        "translate" => {
            let tx = transform_length_px(name, flat.first()?, text_flow_style, element_size, true)?;
            let ty = flat
                .get(1)
                .and_then(|v| transform_length_px(name, v, text_flow_style, element_size, false))
                .unwrap_or(0.0);
            Some(AffineTransform::translate(tx, ty))
        }

        "translatex" => {
            let tx = transform_length_px(name, flat.first()?, text_flow_style, element_size, true)?;
            Some(AffineTransform::translate(tx, 0.0))
        }

        "translatey" => {
            let ty =
                transform_length_px(name, flat.first()?, text_flow_style, element_size, false)?;
            Some(AffineTransform::translate(0.0, ty))
        }

        _ => None,
    }
}

/// Parse the full `transform` property value into a single composed
/// [`AffineTransform`]. Returns `None` for `none` (identity, no transform) or
/// when the value cannot be parsed.
fn parse_transform(
    name: &str,
    value: &CssValue,
    style: &Style,
    text_flow_style: &TextFlowStyle,
) -> Option<AffineTransform> {
    match value {
        CssValue::Keyword(k) if k.eq_ignore_ascii_case("none") => None,

        CssValue::List(funcs) => {
            let mut accumulated = AffineTransform::identity();
            for func in funcs {
                let t = parse_transform_function(name, func, style, text_flow_style)?;
                accumulated = accumulated.then(&t);
            }
            (!accumulated.eq(&AffineTransform::identity())).then_some(accumulated)
        }
        CssValue::Function(..) => {
            let t = parse_transform_function(name, value, style, text_flow_style)?;
            (!t.eq(&AffineTransform::identity())).then_some(t)
        }
        _ => None,
    }
}

/// Apply `background-color` without touching image/gradient layers. The
/// solid color is stored as the independent bottom color of `Background`.
fn set_background_color(container_style: &mut ContainerStyle, color: Color) {
    container_style.background.color = Some(color);
}

/// Preserve the line names from `grid-template-columns` alongside the track
/// list. The layout backend stores track sizes, but does not carry CSS line
/// names through to placement.
fn named_grid_lines(value: &CssValue) -> Vec<(String, Vec<usize>)> {
    let values: Vec<&CssValue> = match value {
        CssValue::List(values) => values.iter().collect(),
        value => vec![value],
    };
    let mut lines: Vec<(String, Vec<usize>)> = Vec::new();
    let mut line = 1usize;
    let mut in_names = false;

    for value in values {
        match value {
            CssValue::Keyword(token) if token == "[" => in_names = true,
            CssValue::Keyword(token) if token == "]" => in_names = false,
            CssValue::Keyword(name) if in_names => {
                if let Some((_, positions)) = lines.iter_mut().find(|(key, _)| key == name) {
                    positions.push(line);
                } else {
                    lines.push((name.to_string(), vec![line]));
                }
            }
            CssValue::Separator => {}
            CssValue::Keyword(token) if token == "/" => {}
            _ => line += 1,
        }
    }
    lines
}

/// The font declaration a block may apply before the rest of it.
///
/// `em` lengths resolve against the element's own `font-size` (CSS 2.1
/// §4.3.2), wherever the declaration that sets it sits in the block, so that
/// declaration moves first. Hoisting it past another declaration of the same
/// property would flip their precedence, so it only happens when neither
/// `font-size` nor `line-height` — the two properties that decide `em` and
/// line box heights, and that the `font` shorthand sets — precedes it.
pub fn hoisted_font_declaration<'a>(
    declarations: impl Iterator<Item = (&'a str, usize)>,
) -> Option<String> {
    let orders: Vec<(&str, usize)> = declarations
        .filter(|(name, _)| matches!(*name, "font" | "font-size" | "line-height"))
        .collect();
    let order_of = |name: &str| {
        orders
            .iter()
            .find(|(other, _)| *other == name)
            .map(|(_, order)| *order)
    };

    let font = order_of("font");
    let font_size = order_of("font-size");
    let line_height = order_of("line-height");

    if font.is_some_and(|font| {
        [font_size, line_height]
            .iter()
            .flatten()
            .all(|other| *other > font)
    }) {
        return Some("font".to_string());
    }
    match font_size {
        Some(size) if font.is_none_or(|font| font > size) => Some("font-size".to_string()),
        _ => None,
    }
}

/// Resolve writing mode before logical sides, then the hoisted font and
/// the remaining declarations in source order.
pub fn declaration_apply_key(name: &str, order: usize, hoisted: Option<&str>) -> (u8, usize) {
    let priority = if name == "writing-mode" {
        0
    } else if hoisted == Some(name) {
        1
    } else {
        2
    };
    (priority, order)
}

fn block_edges<T>(mode: WritingMode, [top, right, bottom, left]: [T; 4]) -> (T, T) {
    match mode {
        WritingMode::HorizontalTb => (top, bottom),
        WritingMode::VerticalRl => (right, left),
        WritingMode::VerticalLr => (left, right),
    }
}

#[allow(clippy::too_many_arguments)]
pub fn apply_declaration(
    name: &str,
    value: &CssValue,
    style: &mut Style,
    container_style: &mut ContainerStyle,
    text_style: &mut TextStyle,
    text_flow_style: &mut TextFlowStyle,
    parent_style: &Style,
    parent_container_style: &ContainerStyle,
    parent_text_style: &TextStyle,
    parent_text_flow_style: &TextFlowStyle,
    overflow: &mut Overflow,
    color_scheme: ColorScheme,
) -> Option<()> {
    fn expand_box<T: Clone, F>(
        name: &str,
        value: &CssValue,
        text_flow_style: &TextFlowStyle,
        resolve: &impl Fn(&str, &CssValue, &TextFlowStyle) -> Option<T>,
        mut set: F,
    ) -> Option<()>
    where
        F: FnMut(T, T, T, T),
    {
        let resolve = |v: &CssValue| -> Option<T> { resolve(name, v, text_flow_style) };

        match value {
            CssValue::List(values) => {
                let vals: Vec<T> = values.iter().map(resolve).collect::<Option<_>>()?;

                match vals.as_slice() {
                    [a] => set(a.clone(), a.clone(), a.clone(), a.clone()),
                    [v, h] => set(v.clone(), h.clone(), v.clone(), h.clone()),
                    [t, h, b] => set(t.clone(), h.clone(), b.clone(), h.clone()),
                    [t, r, b, l] => set(t.clone(), r.clone(), b.clone(), l.clone()),
                    _ => return None,
                }
            }

            _ => {
                let v = resolve(value)?;
                set(v.clone(), v.clone(), v.clone(), v);
            }
        }

        Some(())
    }

    /// Split a border-radius value list on the `Keyword("/")` separator into
    /// its horizontal and vertical components. Without a slash the vertical
    /// list is empty (meaning "use the horizontal value").
    fn split_radius_lists<'a>(value: &'a CssValue) -> (Vec<&'a CssValue>, Vec<&'a CssValue>) {
        match value {
            CssValue::List(vals) => {
                let mut horiz: Vec<&'a CssValue> = Vec::new();
                let mut vert: Vec<&'a CssValue> = Vec::new();
                let mut after_slash = false;
                for v in vals {
                    if let CssValue::Keyword(k) = v
                        && k == "/"
                    {
                        after_slash = true;
                        continue;
                    }
                    if after_slash {
                        vert.push(v);
                    } else {
                        horiz.push(v);
                    }
                }
                (horiz, vert)
            }
            _ => (vec![value], Vec::new()),
        }
    }

    /// Expand a 1/2/3/4-value list to per-corner lengths in CSS order
    /// [top-left, top-right, bottom-right, bottom-left].
    fn expand_radius_axis(
        name: &str,
        values: &[&CssValue],
        text_flow_style: &TextFlowStyle,
    ) -> Option<[Length; 4]> {
        let vals: Vec<Length> = values
            .iter()
            .map(|v| resolve_css_len(name, std::slice::from_ref(v), text_flow_style))
            .collect::<Option<_>>()?;
        match vals.as_slice() {
            [a] => Some([a.clone(), a.clone(), a.clone(), a.clone()]),
            [v, h] => Some([v.clone(), h.clone(), v.clone(), h.clone()]),
            [t, h, b] => Some([t.clone(), h.clone(), b.clone(), h.clone()]),
            [t, r, b, l] => Some([t.clone(), r.clone(), b.clone(), l.clone()]),
            _ => None,
        }
    }

    /// Parse a `border-radius` shorthand value (1-4 lengths per axis, optional
    /// elliptical `/` form) into the four corners.
    fn parse_border_radius_shorthand(
        name: &str,
        value: &CssValue,
        text_flow_style: &TextFlowStyle,
    ) -> Option<(CornerRadius, CornerRadius, CornerRadius, CornerRadius)> {
        let (horiz, vert) = split_radius_lists(value);
        let h = expand_radius_axis(name, &horiz, text_flow_style)?;
        let v = if vert.is_empty() {
            h.clone()
        } else {
            expand_radius_axis(name, &vert, text_flow_style)?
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
    fn parse_corner_radius(
        name: &str,
        value: &CssValue,
        text_flow_style: &TextFlowStyle,
    ) -> Option<CornerRadius> {
        let (horiz, vert) = split_radius_lists(value);
        let x = expand_radius_axis(name, &horiz, text_flow_style)?;
        let y = if vert.is_empty() {
            x.clone()
        } else {
            expand_radius_axis(name, &vert, text_flow_style)?
        };
        Some(CornerRadius {
            x: x[0].clone(),
            y: y[0].clone(),
        })
    }

    /// Whether a single `overflow` keyword enables scrolling on an axis.
    fn overflow_scrollable(keyword: &str) -> Option<bool> {
        match keyword {
            "visible" | "clip" => Some(false),
            "hidden" | "scroll" | "auto" => Some(true),
            _ => None,
        }
    }

    /// Expand an `overflow` shorthand (1 or 2 keywords) into per-axis flags.
    fn overflow_flags(value: &CssValue) -> Option<(bool, bool)> {
        match value {
            CssValue::Keyword(k) => overflow_scrollable(k).map(|b| (b, b)),
            CssValue::List(l) => {
                let x = match l.first()? {
                    CssValue::Keyword(k) => overflow_scrollable(k)?,
                    _ => return None,
                };
                let y = match l.get(1) {
                    Some(CssValue::Keyword(k)) => overflow_scrollable(k)?,
                    Some(_) => return None,
                    None => x,
                };
                Some((x, y))
            }
            _ => None,
        }
    }

    fn parse_border_shorthand(
        name: &str,
        value: &CssValue,
        text_flow_style: &TextFlowStyle,
        color_scheme: ColorScheme,
    ) -> Option<(Option<Length>, Option<BorderStyle>, Option<Color>)> {
        let mut width: Option<Length> = None;
        let mut style_v: Option<BorderStyle> = None;
        let mut color_v: Option<Color> = None;

        let items: Vec<&CssValue> = match value {
            CssValue::List(values) => values.iter().collect(),
            _ => vec![value],
        };

        for v in items {
            let token = v;

            // try as length (numeric lengths)
            if width.is_none()
                && let Some(l) = resolve_css_len(name, std::slice::from_ref(token), text_flow_style)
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

    fn parse_clip_path(
        name: &str,
        value: &CssValue,
        text_flow_style: &TextFlowStyle,
    ) -> Option<ClipPath> {
        match value {
            CssValue::Keyword(kw) if kw.eq_ignore_ascii_case("none") => Some(ClipPath::None),

            CssValue::Function(func, args) if func.eq_ignore_ascii_case("circle") => {
                let mut radius = 0.5f32; // default: closest-side
                let mut center_x = 0.5f32;
                let mut center_y = 0.5f32;
                let mut after_at = false;

                for arg in args.iter().flatten() {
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
                                _ => resolve_css_len(
                                    name,
                                    std::slice::from_ref(arg),
                                    text_flow_style,
                                )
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

            CssValue::Function(func, args) if func.eq_ignore_ascii_case("ellipse") => {
                let mut rx = 0.5f32;
                let mut ry = 0.5f32;
                let mut center_x = 0.5f32;
                let mut center_y = 0.5f32;
                let mut after_at = false;
                let mut got_ry = false;

                for arg in args.iter().flatten() {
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
                                _ => resolve_css_len(
                                    name,
                                    std::slice::from_ref(arg),
                                    text_flow_style,
                                )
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

            CssValue::Function(func, args) if func.eq_ignore_ascii_case("inset") => {
                let mut top = 0.0f32;
                let mut right = 0.0f32;
                let mut bottom = 0.0f32;
                let mut left = 0.0f32;
                let mut idx = 0;

                for arg in args.iter().flatten() {
                    if let CssValue::Keyword(k) = arg
                        && k.eq_ignore_ascii_case("round")
                    {
                        break; // round keywords / border-radius not yet supported
                    }
                    let pct = match arg {
                        CssValue::Length(v, Unit::Percent) => v / 100.0,
                        CssValue::Length(v, _) => {
                            resolve_css_len(name, std::slice::from_ref(arg), text_flow_style)
                                .map(|l| length_to_px(&l, text_flow_style.font_size) / 100.0)
                                .unwrap_or(*v / 100.0)
                        }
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
            CssValue::Function(func, args) if func.eq_ignore_ascii_case("rect") => {
                let mut top = 0.0f32;
                let mut right = 0.0f32;
                let mut bottom = 0.0f32;
                let mut left = 0.0f32;
                let mut idx = 0;

                for arg in args.iter().flatten() {
                    let pct = match arg {
                        CssValue::Length(v, Unit::Percent) => v / 100.0,
                        CssValue::Length(v, _) => {
                            resolve_css_len(name, std::slice::from_ref(arg), text_flow_style)
                                .map(|l| length_to_px(&l, text_flow_style.font_size) / 100.0)
                                .unwrap_or(*v / 100.0)
                        }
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

            CssValue::Function(func, args) if func.eq_ignore_ascii_case("polygon") => {
                let mut points = Vec::new();
                let mut x_opt: Option<f32> = None;
                for arg in args.iter().flatten() {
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
                            let pct =
                                resolve_css_len(name, std::slice::from_ref(arg), text_flow_style)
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

    match (name, value) {
        ("all", v) => {
            let keyword = match v {
                CssValue::Keyword(k) => k.as_str(),
                _ => return None,
            };
            let saved_direction = container_style.direction;
            match keyword {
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
                CssValue::Keyword(v),
                Display::parse(v.as_str())?
            );
        }

        ("z-index", _) => {
            let f = |v: &CssValue| match v {
                CssValue::Number(v) => {
                    if v.is_finite() && v.fract().abs() < f32::EPSILON {
                        Some(Some(*v as i32))
                    } else {
                        None
                    }
                }
                CssValue::Keyword(v) if v.eq_ignore_ascii_case("auto") => Some(None),
                _ => None,
            };

            apply_property!(
                z_index,
                container_style,
                parent_container_style,
                DEFAULT_CONTAINER_STYLE,
                value,
                f(value)?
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
                CssValue::Keyword(v),
                f(v)?
            );
        }

        ("opacity", _) => {
            // Non-inherited. `<number>` (0..=1) or `<percentage>` per CSS Color 4;
            // out-of-range values clamp. The `initial`/`inherit` branches of
            // `apply_property!` restore 1.0 / carry the parent's opacity.
            let f = |v: &CssValue| match v {
                CssValue::Number(value) => Some(value.clamp(0.0, 1.0)),
                CssValue::Length(value, Unit::Percent) => Some((value / 100.0).clamp(0.0, 1.0)),
                _ => None,
            };

            apply_property!(
                opacity,
                container_style,
                parent_container_style,
                DEFAULT_CONTAINER_STYLE,
                value,
                f(value)?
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
                CssValue::Keyword(v),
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
                CssValue::Keyword(v),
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
        ("background-color", _) => {
            let color = match value {
                CssValue::Keyword(kw) if kw.eq_ignore_ascii_case("inherit") => text_style.color,
                CssValue::Keyword(kw) if kw.eq_ignore_ascii_case("currentColor") => {
                    text_style.color
                }
                CssValue::Keyword(kw)
                    if kw.eq_ignore_ascii_case("initial") || kw.eq_ignore_ascii_case("unset") =>
                {
                    Color(0, 0, 0, 0)
                }
                _ => resolve_css_color(name, value, color_scheme)?,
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
                parse_background_shorthand(name, value, text_style, text_flow_style, color_scheme)
            );
            apply_background_shorthand_geometry(value, text_flow_style.font_size, container_style);
        }

        ("background-image", _) => {
            let existing_color = container_style.background.color;
            let parsed =
                parse_background_shorthand(name, value, text_style, text_flow_style, color_scheme);
            if !parsed.layers.is_empty() {
                container_style.background = Background {
                    color: existing_color,
                    layers: parsed.layers,
                };
            }
        }

        ("background-repeat", _) => {
            let repeats = parse_background_repeat(value);
            if repeats.len() == 1 {
                let r = repeats[0];
                for layer in &mut container_style.background.layers {
                    layer.repeat = r;
                }
            } else {
                for (i, layer) in container_style.background.layers.iter_mut().enumerate() {
                    layer.repeat = repeats.get(i).copied().unwrap_or_default();
                }
            }
        }

        ("background-size", _) => {
            let sizes = parse_background_size(value, text_flow_style.font_size);
            if sizes.len() == 1 {
                let s = sizes[0];
                for layer in &mut container_style.background.layers {
                    layer.size = s;
                }
            } else {
                for (i, layer) in container_style.background.layers.iter_mut().enumerate() {
                    layer.size = sizes.get(i).copied().unwrap_or_default();
                }
            }
        }

        ("background-position", _) => {
            let positions = parse_background_position(value, text_flow_style.font_size);
            if positions.len() == 1 {
                let p = positions[0];
                for layer in &mut container_style.background.layers {
                    layer.position = p;
                }
            } else {
                for (i, layer) in container_style.background.layers.iter_mut().enumerate() {
                    layer.position = positions.get(i).copied().unwrap_or_default();
                }
            }
        }

        ("color", _) => {
            apply_property!(
                color,
                text_style,
                parent_text_style,
                DEFAULT_TEXT_STYLE,
                value,
                resolve_css_color(name, value, color_scheme)?
            );
        }

        // `color-scheme` is resolved separately above.
        ("color-scheme", _) => {}

        ("font-size", _) => {
            apply_property!(
                font_size,
                text_flow_style,
                parent_text_flow_style,
                DEFAULT_TEXT_FLOW_STYLE,
                value,
                {
                    let px = match value {
                        CssValue::Keyword(k) => match k.to_ascii_lowercase().as_str() {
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
                        },
                        _ => {
                            let len = resolve_css_len(
                                name,
                                std::slice::from_ref(value),
                                text_flow_style,
                            )?;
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
                _ => match resolve_calc_value(name, v, text_flow_style) {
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
                f(value)?
            );
        }

        ("font-weight", CssValue::Keyword(v)) => {
            text_style.font_weight = match v.as_str() {
                "normal" => FontWeight::NORMAL,
                "bold" => FontWeight::BOLD,
                _ => text_style.font_weight,
            };
        }
        ("font-weight", CssValue::Number(v)) => {
            text_style.font_weight = FontWeight(*v as u16);
        }

        ("font-style", _) => {
            apply_property!(
                font_style,
                text_style,
                parent_text_style,
                DEFAULT_TEXT_STYLE,
                value,
                CssValue::Keyword(v),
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

        ("font", v) => {
            // CSS `font` shorthand:
            // [ [ <'font-style'> || <'font-variant'> || <'font-weight'> ] font-size [/ line-height]? font-family ]
            let values: Vec<&CssValue> = match v {
                CssValue::List(list) => list.iter().collect(),
                CssValue::Keyword(kw) if kw.eq_ignore_ascii_case("inherit") => {
                    text_style.font_style = parent_text_style.font_style;
                    text_style.font_weight = parent_text_style.font_weight;
                    text_style
                        .font_families
                        .clone_from(&parent_text_style.font_families);
                    text_flow_style.font_size = parent_text_flow_style.font_size;
                    text_flow_style.line_height = parent_text_flow_style.line_height;
                    return Some(());
                }
                CssValue::Keyword(kw) if kw.eq_ignore_ascii_case("initial") => {
                    text_style.font_style = DEFAULT_TEXT_STYLE.font_style;
                    text_style.font_weight = DEFAULT_TEXT_STYLE.font_weight;
                    text_style
                        .font_families
                        .clone_from(&DEFAULT_TEXT_STYLE.font_families);
                    text_flow_style.font_size = DEFAULT_TEXT_FLOW_STYLE.font_size;
                    text_flow_style.line_height = DEFAULT_TEXT_FLOW_STYLE.line_height;
                    return Some(());
                }
                _ => return None,
            };

            if values.is_empty() {
                return None;
            }

            // font-size (first <length>) is required.
            let font_size_idx = values
                .iter()
                .position(|v| matches!(v, CssValue::Length(_, _)))?;

            // Resolve font-size.
            let len = resolve_css_len(
                name,
                std::slice::from_ref(values[font_size_idx]),
                text_flow_style,
            )?;
            let px = resolve_font_size_px(&len, text_flow_style.font_size)?;
            text_flow_style.font_size = px;

            // Everything before font-size is font-style / font-weight keywords.
            for v in &values[..font_size_idx] {
                if let CssValue::Keyword(kw) = v {
                    match kw.as_str() {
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
                    }
                } else if let CssValue::Number(n) = v
                    && *n >= 100.0
                    && *n <= 900.0
                    && n.fract().abs() < f32::EPSILON
                {
                    text_style.font_weight = FontWeight(*n as u16);
                }
            }

            // After font-size: optional `/` line-height, then font-family.
            let after = &values[font_size_idx + 1..];
            let family_start = if after
                .first()
                .is_some_and(|v| matches!(v, CssValue::Keyword(k) if k == "/"))
            {
                if after.len() > 1 {
                    match resolve_calc_value(name, after[1], text_flow_style) {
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
                let families: Vec<String> = family_values
                    .iter()
                    .filter_map(|v| match v {
                        CssValue::Keyword(k) if !k.is_empty() => Some(k.to_string()),
                        CssValue::String(s) if !s.is_empty() => Some(s.clone()),
                        _ => None,
                    })
                    .collect();
                if !families.is_empty() {
                    text_style.font_families = families;
                }
            }

            return Some(());
        }

        ("text-decoration", v) => {
            let items: Vec<&CssValue> = match v {
                CssValue::List(list) => list.iter().collect(),
                _ => vec![v],
            };
            for item in items {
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
                resolve_css_color(name, value, color_scheme).map(Some)?
            );
        }

        ("vertical-align", _) => {
            apply_property!(
                vertical_align,
                text_flow_style,
                parent_text_flow_style,
                DEFAULT_TEXT_FLOW_STYLE,
                value,
                CssValue::Keyword(v),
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
                CssValue::Keyword(v),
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
                CssValue::Keyword(v),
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
                CssValue::Keyword(v),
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
        ("box-sizing", _) => {
            apply_property!(
                box_sizing,
                style,
                parent_style,
                DEFAULT_STYLE,
                value,
                CssValue::Keyword(v),
                match v.as_str() {
                    "content-box" => BoxSizing::ContentBox,
                    "border-box" => BoxSizing::BorderBox,
                    _ => BoxSizing::ContentBox,
                }
            );
        }

        ("margin", v) => {
            expand_box(
                name,
                v,
                text_flow_style,
                &|_, cv, tfs| match cv {
                    CssValue::Keyword(s) if s == "auto" => Some(ui_layout::LengthOrAuto::Auto),
                    _ => resolve_css_len(name, std::slice::from_ref(cv), tfs)
                        .map(ui_layout::LengthOrAuto::Length),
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
                        resolve_css_len_auto(name, a, text_flow_style)?,
                        resolve_css_len_auto(name, b, text_flow_style)?,
                    );
                }
            }
        }
        ("margin-inline", _) => {
            let values = one_or_two_values(value)?;
            style.spacing.margin_left = resolve_css_len_auto(name, values.0, text_flow_style)?;
            style.spacing.margin_right = resolve_css_len_auto(name, values.1, text_flow_style)?;
        }
        ("margin-inline-start", _) => {
            style.spacing.margin_left = resolve_css_len_auto(name, value, text_flow_style)?;
        }
        ("margin-inline-end", _) => {
            style.spacing.margin_right = resolve_css_len_auto(name, value, text_flow_style)?;
        }

        ("border", v) => {
            let (maybe_width, maybe_style, maybe_color) = if let CssValue::Keyword(k) = v
                && (k.eq_ignore_ascii_case("inset") || k.eq_ignore_ascii_case("initial"))
            {
                (Some(Length::Px(0.0)), None, None)
            } else {
                parse_border_shorthand(name, v, text_flow_style, color_scheme)?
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

        ("border-radius", v) => {
            let (tl, tr, br, bl) = parse_border_radius_shorthand(name, v, text_flow_style)?;
            container_style.border_radius = BorderRadius {
                top_left: tl,
                top_right: tr,
                bottom_right: br,
                bottom_left: bl,
            };
        }
        ("border-top-left-radius", v) => {
            container_style.border_radius.top_left = parse_corner_radius(name, v, text_flow_style)?;
        }
        ("border-top-right-radius", v) => {
            container_style.border_radius.top_right =
                parse_corner_radius(name, v, text_flow_style)?;
        }
        ("border-bottom-right-radius", v) => {
            container_style.border_radius.bottom_right =
                parse_corner_radius(name, v, text_flow_style)?;
        }
        ("border-bottom-left-radius", v) => {
            container_style.border_radius.bottom_left =
                parse_corner_radius(name, v, text_flow_style)?;
        }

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

        ("border-style", v) => {
            expand_box(
                name,
                v,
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

        ("border-color", v) => {
            expand_box(
                name,
                v,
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
            container_style.border_color.top = resolve_css_color(name, value, color_scheme)?;
        }
        ("border-right-color", _) => {
            container_style.border_color.right = resolve_css_color(name, value, color_scheme)?;
        }
        ("border-bottom-color", _) => {
            container_style.border_color.bottom = resolve_css_color(name, value, color_scheme)?;
        }
        ("border-left-color", _) => {
            container_style.border_color.left = resolve_css_color(name, value, color_scheme)?;
        }

        ("border-width", v) => {
            expand_box(
                name,
                v,
                text_flow_style,
                &|_, cv, ts| match cv {
                    CssValue::Keyword(s) => match s.as_str() {
                        "thin" => Some(Length::Px(1.0)),
                        "medium" => Some(Length::Px(3.0)),
                        "thick" => Some(Length::Px(5.0)),
                        _ => resolve_css_len(name, std::slice::from_ref(cv), ts),
                    },
                    _ => resolve_css_len(name, std::slice::from_ref(cv), ts),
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
            style.spacing.border_top = match value {
                CssValue::Keyword(s) => match s.as_str() {
                    "thin" => Length::Px(1.0),
                    "medium" => Length::Px(3.0),
                    "thick" => Length::Px(5.0),
                    _ => resolve_css_len(name, std::slice::from_ref(value), text_flow_style)?,
                },
                _ => resolve_css_len(name, std::slice::from_ref(value), text_flow_style)?,
            };
        }
        ("border-right-width", _) => {
            style.spacing.border_right = match value {
                CssValue::Keyword(s) => match s.as_str() {
                    "thin" => Length::Px(1.0),
                    "medium" => Length::Px(3.0),
                    "thick" => Length::Px(5.0),
                    _ => resolve_css_len(name, std::slice::from_ref(value), text_flow_style)?,
                },
                _ => resolve_css_len(name, std::slice::from_ref(value), text_flow_style)?,
            };
        }
        ("border-bottom-width", _) => {
            style.spacing.border_bottom = match value {
                CssValue::Keyword(s) => match s.as_str() {
                    "thin" => Length::Px(1.0),
                    "medium" => Length::Px(3.0),
                    "thick" => Length::Px(5.0),
                    _ => resolve_css_len(name, std::slice::from_ref(value), text_flow_style)?,
                },
                _ => resolve_css_len(name, std::slice::from_ref(value), text_flow_style)?,
            };
        }
        ("border-left-width", _) => {
            style.spacing.border_left = match value {
                CssValue::Keyword(s) => match s.as_str() {
                    "thin" => Length::Px(1.0),
                    "medium" => Length::Px(3.0),
                    "thick" => Length::Px(5.0),
                    _ => resolve_css_len(name, std::slice::from_ref(value), text_flow_style)?,
                },
                _ => resolve_css_len(name, std::slice::from_ref(value), text_flow_style)?,
            };
        }

        ("padding", v) => {
            expand_box(
                name,
                v,
                text_flow_style,
                &|_, v, ts| resolve_css_len(name, std::slice::from_ref(v), ts),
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
                resolve_css_len(name, std::slice::from_ref(value), text_flow_style)?;
        }
        ("padding-right", _) => {
            style.spacing.padding_right =
                resolve_css_len(name, std::slice::from_ref(value), text_flow_style)?;
        }
        ("padding-bottom", _) => {
            style.spacing.padding_bottom =
                resolve_css_len(name, std::slice::from_ref(value), text_flow_style)?;
        }
        ("padding-left", _) => {
            style.spacing.padding_left =
                resolve_css_len(name, std::slice::from_ref(value), text_flow_style)?;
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
            let resolve =
                |val: &CssValue| resolve_css_len(name, std::slice::from_ref(val), text_flow_style);
            match name {
                "padding-block-start" => *start = resolve(value)?,
                "padding-block-end" => *end = resolve(value)?,
                _ => {
                    let (a, b) = one_or_two_values(value)?;
                    (*start, *end) = (resolve(a)?, resolve(b)?);
                }
            }
        }
        ("padding-inline", _) => {
            let values = one_or_two_values(value)?;
            style.spacing.padding_left =
                resolve_css_len(name, std::slice::from_ref(values.0), text_flow_style)?;
            style.spacing.padding_right =
                resolve_css_len(name, std::slice::from_ref(values.1), text_flow_style)?;
        }
        ("padding-inline-start", _) => {
            style.spacing.padding_left =
                resolve_css_len(name, std::slice::from_ref(value), text_flow_style)?;
        }
        ("padding-inline-end", _) => {
            style.spacing.padding_right =
                resolve_css_len(name, std::slice::from_ref(value), text_flow_style)?;
        }

        /* ======================
         * Size
         * ====================== */
        ("width", CssValue::Keyword(keyword)) if keyword == "min-content" => {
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
                match value {
                    CssValue::Keyword(k) if k.eq_ignore_ascii_case("auto") => None,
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
                CssValue::Keyword(k),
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
                super::background::parse_object_position(value, text_flow_style.font_size)?
            );
        }

        /* ======================
         * Position
         * ====================== */
        ("position", _) => {
            style.position.kind = match value {
                CssValue::Keyword(v) => match v.to_ascii_lowercase().as_str() {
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
            match value {
                CssValue::Keyword(k) if k.eq_ignore_ascii_case("none") => {}
                CssValue::List(list) => {
                    for v in list {
                        if let CssValue::Keyword(k) = v {
                            if k.eq_ignore_ascii_case("none") {
                                continue;
                            }
                            if k.starts_with("--") {
                                container_style.anchor.anchors.push(k.to_string());
                            }
                        }
                    }
                }
                CssValue::Keyword(k) if k.starts_with("--") => {
                    container_style.anchor.anchors.push(k.to_string());
                }
                _ => return None,
            }
        }
        ("position-anchor", _) => match value {
            CssValue::Keyword(k) if k.eq_ignore_ascii_case("auto") => {
                container_style.anchor.position_anchor = None;
            }
            CssValue::Keyword(k) if k.eq_ignore_ascii_case("none") => {
                container_style.anchor.position_anchor = None;
            }
            CssValue::Keyword(k) if k.starts_with("--") => {
                container_style.anchor.position_anchor = Some(k.to_string());
            }
            _ => return None,
        },
        ("anchor-scope", _) => match value {
            CssValue::Keyword(k) if k.eq_ignore_ascii_case("none") => {
                container_style.anchor.anchor_scope = None;
            }
            CssValue::Keyword(k) if k.starts_with("--") => {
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
                CssValue::Keyword(v),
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
                CssValue::Keyword(v),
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
            if let CssValue::Function(name_fn, _) = value
                && name_fn.eq_ignore_ascii_case("anchor")
                && let Some(spec) = parse_anchor_spec(value)
            {
                container_style.anchor.top = Some(spec.clone());
                style.position.top = spec.fallback.unwrap_or(ui_layout::LengthOrAuto::Auto);
                return Some(());
            }
            style.position.top = resolve_css_len_auto(name, value, text_flow_style)?;
        }
        ("right", _) => {
            if let CssValue::Function(name_fn, _) = value
                && name_fn.eq_ignore_ascii_case("anchor")
                && let Some(spec) = parse_anchor_spec(value)
            {
                container_style.anchor.right = Some(spec.clone());
                style.position.right = spec.fallback.unwrap_or(ui_layout::LengthOrAuto::Auto);
                return Some(());
            }
            style.position.right = resolve_css_len_auto(name, value, text_flow_style)?;
        }
        ("bottom", _) => {
            if let CssValue::Function(name_fn, _) = value
                && name_fn.eq_ignore_ascii_case("anchor")
                && let Some(spec) = parse_anchor_spec(value)
            {
                container_style.anchor.bottom = Some(spec.clone());
                style.position.bottom = spec.fallback.unwrap_or(ui_layout::LengthOrAuto::Auto);
                return Some(());
            }
            style.position.bottom = resolve_css_len_auto(name, value, text_flow_style)?;
        }
        ("left", _) => {
            if let CssValue::Function(name_fn, _) = value
                && name_fn.eq_ignore_ascii_case("anchor")
                && let Some(spec) = parse_anchor_spec(value)
            {
                container_style.anchor.left = Some(spec.clone());
                style.position.left = spec.fallback.unwrap_or(ui_layout::LengthOrAuto::Auto);
                return Some(());
            }
            style.position.left = resolve_css_len_auto(name, value, text_flow_style)?;
        }
        ("inset", v) => {
            let (tv, rv, bv, lv): (&CssValue, &CssValue, &CssValue, &CssValue) = match v {
                CssValue::List(values) => match values.as_slice() {
                    [a] => (a, a, a, a),
                    [vert, horiz] => (vert, horiz, vert, horiz),
                    [t, h, b] => (t, h, b, h),
                    [t, r, b, l] => (t, r, b, l),
                    _ => return None,
                },
                _ => (v, v, v, v),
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
                    _ => ui_layout::LengthOrAuto::Length(resolve_css_len(
                        name,
                        std::slice::from_ref(cv),
                        text_flow_style,
                    )?),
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
        ("overflow", _) => {
            let (x, y) = overflow_flags(value)?;
            overflow.x = x;
            overflow.y = y;
        }
        ("overflow-x", CssValue::Keyword(k)) => {
            overflow.x = overflow_scrollable(k)?;
        }
        ("overflow-y", CssValue::Keyword(k)) => {
            overflow.y = overflow_scrollable(k)?;
        }

        /* ======================
         * Flex
         * ====================== */
        ("flex-direction", _) => {
            apply_property!(
                flex_direction,
                style,
                parent_style,
                DEFAULT_STYLE,
                value,
                CssValue::Keyword(v),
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
                CssValue::Keyword(v),
                flex_wrap_keyword(v)?
            );
        }

        ("flex-flow", _) => {
            let (direction, wrap) = resolve_flex_flow(value)?;
            style.flex_direction = direction;
            style.flex_wrap = wrap;
        }

        ("place-items", value) => {
            let values = match value {
                CssValue::Keyword(_) => std::slice::from_ref(value),
                CssValue::List(values) if (1..=2).contains(&values.len()) => values.as_slice(),
                _ => return None,
            };

            let align_items = match &values[0] {
                CssValue::Keyword(v) => resolve_align_items(v)?,
                _ => return None,
            };

            let justify_items = match values.get(1).unwrap_or(&values[0]) {
                CssValue::Keyword(v) => resolve_justify_items(v)?,
                _ => return None,
            };

            style.align_items = align_items;
            style.justify_items = justify_items;
        }

        ("justify-items", _) => {
            apply_property!(
                justify_items,
                style,
                parent_style,
                DEFAULT_STYLE,
                value,
                CssValue::Keyword(v),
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
                CssValue::Keyword(v),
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
                CssValue::Keyword(v),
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
                CssValue::Keyword(v),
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

        ("gap", _) => match value {
            CssValue::List(l) if l.len() == 2 => {
                let mut l = l.iter();
                let gap = resolve_css_len_auto(name, l.next()?, text_flow_style)?;
                style.row_gap = gap;
                let gap = resolve_css_len_auto(name, l.next()?, text_flow_style)?;
                style.column_gap = gap;
            }
            CssValue::Length(_, _) => {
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

        ("flex-grow", value) => {
            style.item_style.flex_grow = match value {
                CssValue::Keyword(k) if k == "initial" => DEFAULT_STYLE.item_style.flex_grow,
                CssValue::Keyword(k) if k == "inherit" => parent_style.item_style.flex_grow,
                CssValue::Keyword(k) if k == "unset" => DEFAULT_STYLE.item_style.flex_grow,
                CssValue::Number(v) if *v >= 0.0 => *v,
                _ => return None,
            };
        }

        ("flex-basis", value) => {
            style.item_style.flex_basis = match value {
                CssValue::Keyword(k) if k == "initial" => {
                    DEFAULT_STYLE.item_style.flex_basis.clone()
                }
                CssValue::Keyword(k) if k == "inherit" => {
                    parent_style.item_style.flex_basis.clone()
                }
                CssValue::Keyword(k) if k == "unset" => DEFAULT_STYLE.item_style.flex_basis.clone(),
                _ => resolve_css_len_auto(name, value, text_flow_style)?,
            };
        }

        ("flex-shrink", value) => {
            style.item_style.flex_shrink = match value {
                CssValue::Keyword(k) if k == "initial" => DEFAULT_STYLE.item_style.flex_shrink,
                CssValue::Keyword(k) if k == "inherit" => parent_style.item_style.flex_shrink,
                CssValue::Keyword(k) if k == "unset" => DEFAULT_STYLE.item_style.flex_shrink,
                CssValue::Number(v) if *v >= 0.0 => *v,
                _ => return None,
            };
        }

        ("place-self", value) => {
            match value {
                CssValue::Keyword(k) if k == "initial" => {
                    style.item_style.align_self = DEFAULT_STYLE.item_style.align_self;
                    style.item_style.justify_self = DEFAULT_STYLE.item_style.justify_self;
                }
                CssValue::Keyword(k) if k == "inherit" => {
                    style.item_style.align_self = parent_style.item_style.align_self;
                    style.item_style.justify_self = parent_style.item_style.justify_self;
                }
                CssValue::Keyword(k) if k == "unset" => {
                    style.item_style.align_self = DEFAULT_STYLE.item_style.align_self;
                    style.item_style.justify_self = DEFAULT_STYLE.item_style.justify_self;
                }
                _ => {}
            }
            let values = match value {
                CssValue::Keyword(_) => std::slice::from_ref(value),
                CssValue::List(values) if (1..=2).contains(&values.len()) => values.as_slice(),
                _ => return None,
            };

            let align_items = match &values[0] {
                CssValue::Keyword(v) => resolve_align_items(v)?,
                _ => return None,
            };

            let justify_items = match values.get(1).unwrap_or(&values[0]) {
                CssValue::Keyword(v) => resolve_justify_items(v)?,
                _ => return None,
            };

            style.item_style.align_self = Some(align_items);
            style.item_style.justify_self = Some(justify_items);
        }

        ("align-self", CssValue::Keyword(v)) => {
            style.item_style.align_self = Some(match v.as_str() {
                "stretch" => AlignItems::Stretch,
                "flex-start" | "start" => AlignItems::Start,
                "center" => AlignItems::Center,
                "flex-end" | "end" => AlignItems::End,
                "auto" => return Some(()),
                _ => return None,
            });
        }

        ("justify-self", CssValue::Keyword(v)) => {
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
        ("grid-template-columns", _) => {
            style.grid_template_columns = parse_grid_tracks(name, value, text_flow_style)?;
            container_style.grid_column_lines = named_grid_lines(value);
        }

        ("grid-template-rows", _) => {
            style.grid_template_rows = parse_grid_tracks(name, value, text_flow_style)?;
        }

        ("grid-template", _) => {
            // A shorthand resets every longhand it covers, so the areas are
            // overwritten even when the value names none.
            let template = parse_grid_template(value, text_flow_style)?;

            style.grid_template_rows = template.rows;
            style.grid_template_columns = template.columns;
            style.grid_template_areas = template.areas;
        }

        ("grid", _) => {
            // A shorthand resets every longhand it covers.
            let template = parse_grid(value, text_flow_style)?;

            style.grid_template_rows = template.rows;
            style.grid_template_columns = template.columns;
            style.grid_template_areas = template.areas;
        }

        ("grid-template-areas", _) => {
            style.grid_template_areas = parse_grid_template_areas(value)?;
        }

        ("grid-area", CssValue::Keyword(area)) => {
            style.grid_area = Some(area.to_string());
        }

        ("grid-column", _) => {
            if let CssValue::Keyword(area) = value
                && area != "auto"
            {
                style.grid_column = GridPlacement::default();
                container_style.grid_column_start_name = Some(format!("{area}-start"));
                container_style.grid_column_end_name = Some(format!("{area}-end"));
            } else {
                let placement = parse_grid_placement(value)?;
                style.grid_column = placement;
                container_style.grid_column_start_name = None;
                container_style.grid_column_end_name = None;
            }
        }

        ("grid-row", _) => {
            style.grid_row = parse_grid_placement(value)?;
        }

        ("grid-column-start", _) => {
            if let Some(line) = parse_grid_line(value) {
                style.grid_column.start = Some(line);
                container_style.grid_column_start_name = None;
            } else if let CssValue::Keyword(name) = value {
                container_style.grid_column_start_name = Some(name.to_string());
            } else {
                return None;
            }
        }

        ("grid-column-end", _) => {
            if let Some(line) = parse_grid_line_end(value) {
                style.grid_column.end = line;
                container_style.grid_column_end_name = None;
            } else if let CssValue::Keyword(name) = value {
                container_style.grid_column_end_name = Some(name.to_string());
            } else {
                return None;
            }
        }

        ("grid-row-start", _) => {
            style.grid_row.start = Some(parse_grid_line(value)?);
        }

        ("grid-row-end", _) => {
            style.grid_row.end = parse_grid_line_end(value)?;
        }

        // `content` applies only to ::before / ::after pseudo-elements and is
        // resolved separately in build_pseudo_slot; on regular elements it is
        // accepted but has no visual effect.
        ("content", _) => {}

        // `counter-reset` and `counter-increment` are handled in the layout
        // builder's enter phase (counter state threading), not here.
        ("counter-reset", _) => {}
        ("counter-increment", _) => {}

        _ => {
            #[cfg(feature = "css_unknown_prop")]
            {
                // Skip vendor prefixes
                if !name.starts_with('-') {
                    log::debug!(target: "css_unknown_prop","Ignoring unknown CSS property for: {name}, {value:?}");
                }
            }
            return None;
        }
    }
    Some(())
}

/// Parse a CSS `cursor` value into a [`CursorStyle`].
///
/// Supports:
/// - Keywords: `auto`, `default`, `none`, `pointer`, `text`, `move`,
///   `not-allowed`, `wait`, `crosshair`, `grab`, `grabbing`
/// - Custom images: `url("cursor.png")`, `url("cursor.png") 8 8`
/// - Fallback chains: `url("a.png"), url("b.png") 4 4, auto`
fn parse_cursor_value(value: &CssValue, _font_size: f32) -> CursorStyle {
    // Collect comma-separated items.
    let items: Vec<&CssValue> = match value {
        CssValue::List(items) => items.iter().collect(),
        _ => vec![value],
    };

    let mut images: Vec<CustomCursor> = Vec::new();
    let mut fallback: Option<CursorKeyword> = None;

    for item in items {
        match item {
            CssValue::Function(fn_name, args) if fn_name.eq_ignore_ascii_case("url") => {
                let source = args.iter().flatten().find_map(|v| match v {
                    CssValue::String(s) => Some(s.clone()),
                    CssValue::Keyword(s) => Some(s.to_string()),
                    _ => None,
                });
                if let Some(src) = source {
                    // Look for hotspot coordinates: two numbers after the url args.
                    let hotspot = parse_cursor_hotspot(args);
                    images.push(CustomCursor {
                        source: src,
                        hotspot,
                    });
                }
            }
            CssValue::Keyword(kw) => {
                // A keyword can only be the final fallback.
                if images.is_empty() && fallback.is_none() {
                    return CursorStyle::Keyword(CursorKeyword::from_keyword(kw));
                }
                fallback = Some(CursorKeyword::from_keyword(kw));
            }
            _ => {}
        }
    }

    if images.is_empty() {
        CursorStyle::Keyword(fallback.unwrap_or(CursorKeyword::Auto))
    } else {
        CursorStyle::Custom {
            images,
            fallback: fallback.unwrap_or(CursorKeyword::Auto),
        }
    }
}

/// Parse optional hotspot coordinates from `url()` args.
///
/// CSS allows `url("cursor.png") 8 8` where the two numbers are the
/// hotspot x and y. Looks for two `Number` values among the args.
fn parse_cursor_hotspot(args: &[Vec<CssValue>]) -> Option<(u32, u32)> {
    let mut nums: Vec<u32> = Vec::new();
    for group in args {
        for item in group {
            if let CssValue::Number(n) = item {
                nums.push(*n as u32);
            }
        }
    }
    if nums.len() >= 2 {
        Some((nums[0], nums[1]))
    } else {
        None
    }
}

/// Convert a CSS keyword string to a [`CursorKeyword`].
impl CursorKeyword {
    fn from_keyword(kw: &SmolStr) -> CursorKeyword {
        match kw.as_str() {
            "auto" => CursorKeyword::Auto,
            "default" => CursorKeyword::Default,
            "none" => CursorKeyword::None,
            "pointer" => CursorKeyword::Pointer,
            "text" => CursorKeyword::Text,
            "move" => CursorKeyword::Move,
            "not-allowed" => CursorKeyword::NotAllowed,
            "wait" => CursorKeyword::Wait,
            "crosshair" => CursorKeyword::Crosshair,
            "grab" => CursorKeyword::Grab,
            "grabbing" => CursorKeyword::Grabbing,
            _ => CursorKeyword::Auto,
        }
    }
}
