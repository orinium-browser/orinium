use std::sync::LazyLock;

use smol_str::SmolStr;

use crate::engine::css::values::{
    CssValue, SeparatedCssValue, SeparatedCssValues, Unit, ValueSeparator, could_be_css_color,
};
use crate::engine::layouter::builder::css_resolve::{parse_grid, parse_grid_template};
use crate::engine::layouter::types::{
    CssAspectRatio, CursorKeyword, CursorStyle, CustomCursor, ObjectFit,
};
use crate::engine::renderer_model::AffineTransform;
use crate::separated_css_values_pat;

use ui_layout::{
    AlignContent, AlignItems, BoxSizing, Display, FlexDirection, FlexWrap, GridPlacement,
    JustifyContent, JustifyItems, Length, LengthOrAuto, OuterDisplay, Position, Style,
};

use super::{
    CalcValue, extract_font_families, length_to_px, one_or_two_values, parse_background_attachment,
    parse_background_clip, parse_background_image, parse_background_origin,
    parse_background_position, parse_background_repeat, parse_background_shorthand,
    parse_background_size, parse_grid_line, parse_grid_line_end, parse_grid_placement,
    parse_grid_template_areas, parse_grid_tracks, parse_grid_tracks_with_sizing,
    resolve_css_calc_value, resolve_css_color, resolve_css_len, resolve_css_len_auto,
    resolve_css_len_auto_value, resolve_font_size_px,
};
use crate::engine::layouter::builder::parse_anchor_spec;
use crate::engine::layouter::types::{
    AnchorInsetSide, Background, BackgroundLayer, BorderRadius, BorderStyle, BoxShadow, ClipPath,
    Color, ColorScheme, ContainerStyle, CornerRadius, CssClear, CssFloat, Direction, FontStyle,
    FontWeight, LineHeight, Overflow, TextAlign, TextDecoration, TextFlowStyle, TextStyle,
    TextTransform, TransformOrigin, VerticalAlign, Visibility, WhiteSpace, WritingMode,
};

macro_rules! apply_property {
    ($field:ident, $target:ident, $parent:ident, $default:expr, $value:expr, $parse:expr) => {
        $target.$field = match $value.as_separated_slice() {
            $crate::separated_css_values_pat![Keyword(v)] if v == "initial" => {
                $default.$field.clone()
            }
            $crate::separated_css_values_pat![Keyword(v)] if v == "inherit" => {
                $parent.$field.clone()
            }
            $crate::separated_css_values_pat![Keyword(v)] if v == "unset" => {
                $default.$field.clone()
            }
            _ => $parse,
        };
    };

    ($field:ident, $target:ident, $parent:ident, $default:expr, $value:expr, $pattern:pat, $parse:expr) => {
        $target.$field = match $value.as_separated_slice() {
            $crate::separated_css_values_pat![Keyword(v)] if v == "initial" => {
                $default.$field.clone()
            }
            $crate::separated_css_values_pat![Keyword(v)] if v == "inherit" => {
                $parent.$field.clone()
            }
            $crate::separated_css_values_pat![Keyword(v)] if v == "unset" => {
                $default.$field.clone()
            }
            $pattern => $parse,
            _ => return None,
        };
    };
}

static DEFAULT_STYLE: LazyLock<Style> = LazyLock::new(Style::default);
static DEFAULT_CONTAINER_STYLE: LazyLock<ContainerStyle> = LazyLock::new(ContainerStyle::default);
static DEFAULT_TEXT_STYLE: LazyLock<TextStyle> = LazyLock::new(TextStyle::default);
static DEFAULT_TEXT_FLOW_STYLE: LazyLock<TextFlowStyle> = LazyLock::new(TextFlowStyle::default);

/// Parses the ratio and optional leading or trailing `auto` in `aspect-ratio`.
fn parse_aspect_ratio(value: &SeparatedCssValues, flow: &TextFlowStyle) -> Option<CssAspectRatio> {
    let (auto, ratio) = if matches!(
        value.first(),
        Some(CssValue::Keyword(key)) if key.eq_ignore_ascii_case("auto")
    ) {
        (true, value.suffix(1))
    } else if matches!(
        value.last(),
        Some(CssValue::Keyword(key)) if key.eq_ignore_ascii_case("auto")
    ) {
        (true, value.prefix(value.len() - 1))
    } else {
        (false, value.clone())
    };

    let number = |v: &CssValue| {
        if !matches!(v, CssValue::Number(_) | CssValue::Function(..)) {
            return None;
        }
        match resolve_css_calc_value("aspect-ratio", v, flow)? {
            CalcValue::Number(n) if n.is_finite() && n >= 0.0 => Some(n),
            _ => None,
        }
    };
    let (numerator, denominator) = match ratio.as_separated_slice() {
        [w] => (number(&w.value)?, 1.0),
        [w, slash, h]
            if matches!(&slash.value, CssValue::Keyword(keyword) if keyword == "/")
                && slash.separator != ValueSeparator::Comma =>
        {
            (number(&w.value)?, number(&h.value)?)
        }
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
    value: &SeparatedCssValues,
    text_flow_style: &TextFlowStyle,
) -> Option<(f32, f32, LengthOrAuto)> {
    let zero_basis = LengthOrAuto::Length(Length::Percent(0.0));

    if let Some(value) = value.try_as_single() {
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
                resolve_css_len_auto_value("flex", value, text_flow_style)?,
            )),
            _ => None,
        }
    } else {
        match value.as_separated_slice() {
            separated_css_values_pat![Number(grow) Number(shrink)]
                if *grow >= 0.0 && *shrink >= 0.0 =>
            {
                Some((*grow, *shrink, zero_basis))
            }

            separated_css_values_pat![Number(grow) basis] if *grow >= 0.0 => Some((
                *grow,
                1.0,
                resolve_css_len_auto_value("flex", basis, text_flow_style)?,
            )),

            separated_css_values_pat![Number(grow) Number(shrink) basis]
                if *grow >= 0.0 && *shrink >= 0.0 =>
            {
                Some((
                    *grow,
                    *shrink,
                    resolve_css_len_auto_value("flex", basis, text_flow_style)?,
                ))
            }
            _ => None,
        }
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

/// ToDo: Supports the `[ wrap | wrap-reverse ] || balance` <flex-wrap> syntax.
fn resolve_flex_flow(value: &SeparatedCssValues) -> Option<(FlexDirection, FlexWrap)> {
    let values = match value.try_as_single() {
        Some(CssValue::Keyword(keyword)) if keyword == "initial" => {
            return Some((FlexDirection::Row, FlexWrap::NoWrap));
        }
        _ if (1..=2).contains(&value.len()) => value.as_separated_slice(),
        _ => return None,
    };
    let mut direction = None;
    let mut wrap = None;
    for item in values {
        let CssValue::Keyword(keyword) = &item.value else {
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
            let len = resolve_css_len(name, value, text_flow_style)?;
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
            let angle = transform_angle_radians(args.first()?)?;
            Some(AffineTransform::rotate(angle))
        }

        "scale" => {
            let sx = transform_length_px(name, args.first()?, text_flow_style, element_size, true)?;
            let sy = args
                .get(1)
                .and_then(|v| transform_length_px(name, v, text_flow_style, element_size, true))
                .unwrap_or(sx);
            Some(AffineTransform::scale(sx, sy))
        }

        "translate" => {
            let tx = transform_length_px(name, args.first()?, text_flow_style, element_size, true)?;
            let ty = args
                .get(1)
                .and_then(|v| transform_length_px(name, v, text_flow_style, element_size, false))
                .unwrap_or(0.0);
            Some(AffineTransform::translate(tx, ty))
        }

        "translatex" => {
            let tx = transform_length_px(name, args.first()?, text_flow_style, element_size, true)?;
            Some(AffineTransform::translate(tx, 0.0))
        }

        "translatey" => {
            let ty =
                transform_length_px(name, args.first()?, text_flow_style, element_size, false)?;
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
    value: &SeparatedCssValues,
    style: &Style,
    text_flow_style: &TextFlowStyle,
) -> Option<AffineTransform> {
    if matches!(
        value.as_separated_slice(),
        separated_css_values_pat![Keyword(k)] if k.eq_ignore_ascii_case("none")
    ) {
        return None;
    }
    let mut accumulated = AffineTransform::identity();
    for func in value.iter() {
        let t = parse_transform_function(name, func, style, text_flow_style)?;
        accumulated = accumulated.then(&t);
    }
    (!accumulated.eq(&AffineTransform::identity())).then_some(accumulated)
}

/// Apply `background-color` without touching image/gradient layers. The
/// solid color is stored as the independent bottom color of `Background`.
fn set_background_color(container_style: &mut ContainerStyle, color: Color) {
    container_style.background.color = Some(color);
}

/// Preserve the line names from `grid-template-columns` alongside the track
/// list. The layout backend stores track sizes, but does not carry CSS line
/// names through to placement.
fn named_grid_lines(value: &SeparatedCssValues) -> Vec<(String, Vec<usize>)> {
    let mut lines: Vec<(String, Vec<usize>)> = Vec::new();
    let mut line = 1usize;
    let mut in_names = false;

    for value in value.iter() {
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
/// Apply a comma-separated list to background layers, repeating values when
/// the list is shorter than the layer count.
fn repeat_over_layers<T: Copy>(
    values: &[T],
    layers: &mut [BackgroundLayer],
    mut apply: impl FnMut(&mut BackgroundLayer, T),
) {
    if values.is_empty() {
        return;
    }
    for (i, layer) in layers.iter_mut().enumerate() {
        apply(layer, values[i % values.len()]);
    }
}

struct ApplyContext<'a> {
    style: &'a mut Style,
    container_style: &'a mut ContainerStyle,
    text_style: &'a mut TextStyle,
    text_flow_style: &'a mut TextFlowStyle,
    parent_style: &'a Style,
    parent_container_style: &'a ContainerStyle,
    parent_text_style: &'a TextStyle,
    parent_text_flow_style: &'a TextFlowStyle,
    overflow: &'a mut Overflow,
    color_scheme: ColorScheme,
}

mod background;
mod box_model;
mod display;
mod effects;
mod flex;
mod grid;
mod helpers;
mod position;
mod text;

pub fn apply_declaration(
    name: &str,
    value: &SeparatedCssValues,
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
    let mut ctx = ApplyContext {
        style,
        container_style,
        text_style,
        text_flow_style,
        parent_style,
        parent_container_style,
        parent_text_style,
        parent_text_flow_style,
        overflow,
        color_scheme,
    };
    if display::handles(name) {
        return display::apply(name, value, &mut ctx);
    }
    if background::handles(name) {
        return background::apply(name, value, &mut ctx);
    }
    if text::handles(name) {
        return text::apply(name, value, &mut ctx);
    }
    if box_model::handles(name) {
        return box_model::apply(name, value, &mut ctx);
    }
    if effects::handles(name) {
        return effects::apply(name, value, &mut ctx);
    }
    if position::handles(name) {
        return position::apply(name, value, &mut ctx);
    }
    if flex::handles(name) {
        return flex::apply(name, value, &mut ctx);
    }
    if grid::handles(name) {
        return grid::apply(name, value, &mut ctx);
    }

    #[cfg(feature = "css_unknown_prop")]
    {
        // Skip vendor prefixes
        if !name.starts_with('-') {
            log::debug!(target: "css_unknown_prop","Ignoring unknown CSS property for: {name}, {value:?}");
        }
    }
    None
}

/// Parse a CSS `cursor` value into a [`CursorStyle`].
///
/// Supports:
/// - Keywords: `auto`, `default`, `none`, `pointer`, `text`, `move`,
///   `not-allowed`, `wait`, `crosshair`, `grab`, `grabbing`
/// - Custom images: `url("cursor.png")`, `url("cursor.png") 8 8`
/// - Fallback chains: `url("a.png"), url("b.png") 4 4, auto`
fn parse_cursor_value(value: &SeparatedCssValues, _font_size: f32) -> CursorStyle {
    let mut images: Vec<CustomCursor> = Vec::new();
    let mut fallback: Option<CursorKeyword> = None;
    let items = value.as_separated_slice();
    let mut index = 0;

    while index < items.len() {
        let item = &items[index];
        match &item.value {
            CssValue::Function(fn_name, args) if fn_name.eq_ignore_ascii_case("url") => {
                let source = args.first().and_then(|v| match v {
                    CssValue::String(s) => Some(s.clone()),
                    CssValue::Keyword(s) => Some(s.to_string()),
                    _ => None,
                });
                if let Some(src) = source {
                    // Hotspots are the two numbers that follow the url() value,
                    // before the next comma-separated cursor.
                    let mut coords = [0_u32; 2];
                    let mut count = 0;
                    let mut next = index + 1;
                    while count < 2
                        && next < items.len()
                        && items[next - 1].separator != ValueSeparator::Comma
                    {
                        let CssValue::Number(n) = items[next].value else {
                            break;
                        };
                        coords[count] = n as u32;
                        count += 1;
                        next += 1;
                    }
                    let hotspot = (count == 2).then(|| (coords[0], coords[1]));
                    images.push(CustomCursor {
                        source: src,
                        hotspot,
                    });
                    index = next;
                    continue;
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
        index += 1;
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
