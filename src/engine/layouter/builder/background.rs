use crate::{
    engine::{
        css::values::{
            CssValue, SeparatedCssValue, SeparatedCssValues, Unit, ValueSeparator,
            could_be_css_color, could_be_css_length,
        },
        layouter::resolve_css_color,
    },
    separated_css_values_pat,
};

use super::css_resolve::round_to_step;
use super::resolve_css_len;
use crate::engine::layouter::types::{
    Background, BackgroundAttachment, BackgroundClip, BackgroundDimension, BackgroundImage,
    BackgroundLayer, BackgroundOffset, BackgroundOrigin, BackgroundPosition,
    BackgroundPositionAxis, BackgroundRepeat, BackgroundRepeatAxis, BackgroundSize, Color,
    ColorScheme, ColorStop, Gradient, GradientKind, GradientSpread, RadialShape, RadialSizeKind,
    TextFlowStyle, TextStyle,
};

use ui_layout::Length;

fn background_dimension(value: &CssValue, font_size: f32) -> Option<BackgroundDimension> {
    match value {
        CssValue::Keyword(keyword) if keyword.eq_ignore_ascii_case("auto") => {
            Some(BackgroundDimension::Auto)
        }
        CssValue::Number(value) if *value == 0.0 => Some(BackgroundDimension::Length(0.0)),
        CssValue::Length(value, Unit::Px) => Some(BackgroundDimension::Length(*value)),
        CssValue::Length(value, Unit::Em) => Some(BackgroundDimension::Length(*value * font_size)),
        CssValue::Length(value, Unit::Rem) => Some(BackgroundDimension::Length(*value * 16.0)),
        CssValue::Length(value, Unit::Percent) => {
            Some(BackgroundDimension::Percent(*value / 100.0))
        }
        _ => None,
    }
}

fn parse_background_size_group(
    group: &[SeparatedCssValue],
    font_size: f32,
) -> Option<BackgroundSize> {
    match group {
        [single] => parse_single_background_size(&single.value, font_size),
        [width, height] => {
            let w = background_dimension(&width.value, font_size)?;
            let h = background_dimension(&height.value, font_size)?;
            Some(BackgroundSize::Explicit {
                width: w,
                height: h,
            })
        }
        _ => None,
    }
}

pub fn parse_background_size(
    value: &SeparatedCssValues,
    font_size: f32,
) -> Option<Vec<BackgroundSize>> {
    let mut groups = value.comma_groups().peekable();
    groups.peek()?;
    groups
        .map(|group| parse_background_size_group(group, font_size))
        .collect()
}

fn parse_single_background_size(value: &CssValue, font_size: f32) -> Option<BackgroundSize> {
    match value {
        CssValue::Keyword(keyword) if keyword.eq_ignore_ascii_case("contain") => {
            Some(BackgroundSize::Contain)
        }
        CssValue::Keyword(keyword) if keyword.eq_ignore_ascii_case("cover") => {
            Some(BackgroundSize::Cover)
        }
        CssValue::Keyword(keyword) if keyword.eq_ignore_ascii_case("auto") => {
            Some(BackgroundSize::Auto)
        }
        _ => background_dimension(value, font_size).map(|width| BackgroundSize::Explicit {
            width,
            height: BackgroundDimension::Auto,
        }),
    }
}

fn background_offset(value: &CssValue, font_size: f32) -> Option<BackgroundOffset> {
    if !could_be_css_length(value) {
        return None;
    }
    let flow = TextFlowStyle {
        font_size,
        ..Default::default()
    };
    let length = resolve_css_len("position", value, &flow)?;
    let (fraction, px) = position_terms(&length)?;
    if !fraction.is_finite() || !px.is_finite() {
        return None;
    }
    Some(match (fraction, px) {
        (0.0, _) => BackgroundOffset::Length(px),
        (_, 0.0) => BackgroundOffset::Percent(fraction),
        _ => BackgroundOffset::Calc { fraction, px },
    })
}

/// Preserve percentage and absolute terms separately until image fitting.
fn position_terms(length: &Length) -> Option<(f32, f32)> {
    match length {
        Length::Px(px) => Some((0.0, *px)),
        Length::Percent(p) => Some((*p / 100.0, 0.0)),
        Length::Add(a, b) | Length::Sub(a, b) => {
            let (ap, ax) = position_terms(a)?;
            let (bp, bx) = position_terms(b)?;
            let sign = if matches!(length, Length::Add(..)) {
                1.0
            } else {
                -1.0
            };
            Some((ap + sign * bp, ax + sign * bx))
        }
        Length::Mul(a, n) | Length::Div(a, n) => {
            let (p, x) = position_terms(a)?;
            let factor = if matches!(length, Length::Mul(..)) {
                *n
            } else {
                n.recip()
            };
            Some((factor * p, factor * x))
        }
        _ => None,
    }
}

pub fn parse_background_position(
    value: &SeparatedCssValues,
    font_size: f32,
) -> Option<Vec<BackgroundPosition>> {
    let mut groups = value.comma_groups().peekable();
    groups.peek()?;
    groups
        .map(|group| parse_background_position_group(group, font_size))
        .collect()
}

/// `object-position` uses the generic `<position>` grammar, which does not
/// accept the three-value syntax or a comma-separated list.
pub(super) fn parse_object_position(
    value: &SeparatedCssValues,
    font_size: f32,
) -> Option<BackgroundPosition> {
    if value
        .as_separated_slice()
        .iter()
        .any(|item| item.separator == ValueSeparator::Comma)
    {
        return None;
    }
    parse_generic_position(value.as_separated_slice(), font_size)
}

enum PositionPart {
    Edge {
        horizontal: bool,
        axis: BackgroundPositionAxis,
    },
    Center,
    Offset(BackgroundOffset),
}

fn position_keyword(value: &CssValue) -> Option<&'static str> {
    let CssValue::Keyword(keyword) = value else {
        return None;
    };
    match keyword.to_ascii_lowercase().as_str() {
        "left" => Some("left"),
        "right" => Some("right"),
        "top" => Some("top"),
        "bottom" => Some("bottom"),
        "center" => Some("center"),
        _ => None,
    }
}

fn parse_position_part(value: &CssValue, font_size: f32) -> Option<PositionPart> {
    if let Some(keyword) = position_keyword(value) {
        let zero = BackgroundOffset::Zero;
        return Some(match keyword {
            "left" => PositionPart::Edge {
                horizontal: true,
                axis: BackgroundPositionAxis::Start(zero),
            },
            "right" => PositionPart::Edge {
                horizontal: true,
                axis: BackgroundPositionAxis::End(zero),
            },
            "top" => PositionPart::Edge {
                horizontal: false,
                axis: BackgroundPositionAxis::Start(zero),
            },
            "bottom" => PositionPart::Edge {
                horizontal: false,
                axis: BackgroundPositionAxis::End(zero),
            },
            "center" => PositionPart::Center,
            _ => return None,
        });
    }
    Some(PositionPart::Offset(background_offset(value, font_size)?))
}

/// One `background-position` layer: `<bg-position>` allows the 3/4-value
/// edge-and-offset syntax, including `center` covering the other axis.
fn parse_background_position_group(
    items: &[SeparatedCssValue],
    font_size: f32,
) -> Option<BackgroundPosition> {
    match items {
        [] => None,
        [_] | [_, _] => parse_short_position(items, font_size),
        _ => parse_edge_positions(items, font_size, true),
    }
}

/// Generic `<position>` (for `object-position` and gradient `at`): one, two,
/// or four values. The four-value form requires an offset on both edges and
/// does not accept the three-value background-position syntax.
fn parse_generic_position(
    items: &[SeparatedCssValue],
    font_size: f32,
) -> Option<BackgroundPosition> {
    match items {
        [] => None,
        [_] | [_, _] => parse_short_position(items, font_size),
        [_, _, _, _] => parse_edge_positions(items, font_size, false),
        _ => None,
    }
}

fn parse_short_position(items: &[SeparatedCssValue], font_size: f32) -> Option<BackgroundPosition> {
    match items {
        [single] => {
            let (x, y) = match parse_position_part(&single.value, font_size)? {
                PositionPart::Edge {
                    horizontal: true,
                    axis,
                } => (axis, BackgroundPositionAxis::Center),
                PositionPart::Edge {
                    horizontal: false,
                    axis,
                } => (BackgroundPositionAxis::Center, axis),
                PositionPart::Center => (
                    BackgroundPositionAxis::Center,
                    BackgroundPositionAxis::Center,
                ),
                PositionPart::Offset(offset) => (
                    BackgroundPositionAxis::Start(offset),
                    BackgroundPositionAxis::Center,
                ),
            };
            Some(BackgroundPosition { x, y })
        }
        [first, second] => {
            let (x, y) = match (
                parse_position_part(&first.value, font_size)?,
                parse_position_part(&second.value, font_size)?,
            ) {
                (
                    PositionPart::Edge {
                        horizontal: true,
                        axis: x,
                    },
                    PositionPart::Edge {
                        horizontal: false,
                        axis: y,
                    },
                )
                | (
                    PositionPart::Edge {
                        horizontal: false,
                        axis: y,
                    },
                    PositionPart::Edge {
                        horizontal: true,
                        axis: x,
                    },
                ) => (x, y),
                (
                    PositionPart::Edge {
                        horizontal: true,
                        axis: x,
                    },
                    PositionPart::Offset(y),
                ) => (x, BackgroundPositionAxis::Start(y)),
                (
                    PositionPart::Offset(x),
                    PositionPart::Edge {
                        horizontal: false,
                        axis: y,
                    },
                ) => (BackgroundPositionAxis::Start(x), y),
                (PositionPart::Offset(x), PositionPart::Offset(y)) => (
                    BackgroundPositionAxis::Start(x),
                    BackgroundPositionAxis::Start(y),
                ),
                (PositionPart::Center, PositionPart::Offset(y)) => (
                    BackgroundPositionAxis::Center,
                    BackgroundPositionAxis::Start(y),
                ),
                (PositionPart::Offset(x), PositionPart::Center) => (
                    BackgroundPositionAxis::Start(x),
                    BackgroundPositionAxis::Center,
                ),
                (
                    PositionPart::Edge {
                        horizontal: true,
                        axis: x,
                    },
                    PositionPart::Center,
                )
                | (
                    PositionPart::Center,
                    PositionPart::Edge {
                        horizontal: true,
                        axis: x,
                    },
                ) => (x, BackgroundPositionAxis::Center),
                (
                    PositionPart::Edge {
                        horizontal: false,
                        axis: y,
                    },
                    PositionPart::Center,
                )
                | (
                    PositionPart::Center,
                    PositionPart::Edge {
                        horizontal: false,
                        axis: y,
                    },
                ) => (BackgroundPositionAxis::Center, y),
                (PositionPart::Center, PositionPart::Center) => (
                    BackgroundPositionAxis::Center,
                    BackgroundPositionAxis::Center,
                ),
                _ => return None,
            };
            Some(BackgroundPosition { x, y })
        }
        _ => None,
    }
}

/// Parse the edge-and-offset syntax. `allow_three_values` is true for
/// `background-position` (offsets and `center` are optional). For generic
/// `<position>`, both horizontal and vertical offsets are required.
fn parse_edge_positions(
    items: &[SeparatedCssValue],
    font_size: f32,
    allow_three_values: bool,
) -> Option<BackgroundPosition> {
    if items.len() > 4 || (!allow_three_values && items.len() != 4) {
        return None;
    }
    let mut x: Option<BackgroundPositionAxis> = None;
    let mut y: Option<BackgroundPositionAxis> = None;
    let mut has_center = false;
    let mut index = 0;
    while index < items.len() {
        let keyword = position_keyword(&items[index].value)?;
        if keyword == "center" {
            if !allow_three_values || has_center {
                return None;
            }
            if items
                .get(index + 1)
                .is_some_and(|next| position_keyword(&next.value).is_none())
            {
                return None;
            }
            has_center = true;
            index += 1;
            continue;
        }
        let offset = match items
            .get(index + 1)
            .filter(|next| position_keyword(&next.value).is_none())
        {
            Some(next) => {
                let offset = background_offset(&next.value, font_size)?;
                index += 2;
                offset
            }
            None if allow_three_values => {
                index += 1;
                BackgroundOffset::Zero
            }
            None => return None,
        };
        let axis = match keyword {
            "left" | "top" => BackgroundPositionAxis::StartFromPositioningArea(offset),
            "right" | "bottom" => BackgroundPositionAxis::End(offset),
            _ => return None,
        };
        if matches!(keyword, "left" | "right") {
            if x.replace(axis).is_some() {
                return None;
            }
        } else if y.replace(axis).is_some() {
            return None;
        }
    }
    if has_center {
        match (x, y) {
            (Some(x), None) => Some(BackgroundPosition {
                x,
                y: BackgroundPositionAxis::Center,
            }),
            (None, Some(y)) => Some(BackgroundPosition {
                x: BackgroundPositionAxis::Center,
                y,
            }),
            _ => None,
        }
    } else {
        Some(BackgroundPosition { x: x?, y: y? })
    }
}

pub fn parse_background_repeat(value: &SeparatedCssValues) -> Option<Vec<BackgroundRepeat>> {
    let mut groups = value.comma_groups().peekable();
    groups.peek()?;
    groups.map(parse_background_repeat_group).collect()
}

fn parse_background_repeat_group(group: &[SeparatedCssValue]) -> Option<BackgroundRepeat> {
    match group {
        [single] => parse_single_background_repeat(&single.value),
        [x, y] => Some(BackgroundRepeat {
            x: parse_background_repeat_axis(&x.value)?,
            y: parse_background_repeat_axis(&y.value)?,
        }),
        _ => None,
    }
}

fn parse_background_repeat_axis(value: &CssValue) -> Option<BackgroundRepeatAxis> {
    let CssValue::Keyword(keyword) = value else {
        return None;
    };
    match keyword.to_ascii_lowercase().as_str() {
        "repeat" => Some(BackgroundRepeatAxis::Repeat),
        "space" => Some(BackgroundRepeatAxis::Space),
        "round" => Some(BackgroundRepeatAxis::Round),
        "no-repeat" => Some(BackgroundRepeatAxis::NoRepeat),
        _ => None,
    }
}

fn parse_single_background_repeat(value: &CssValue) -> Option<BackgroundRepeat> {
    let CssValue::Keyword(keyword) = value else {
        return None;
    };
    match keyword.to_ascii_lowercase().as_str() {
        "repeat-x" => Some(BackgroundRepeat::RepeatX),
        "repeat-y" => Some(BackgroundRepeat::RepeatY),
        _ => {
            let axis = parse_background_repeat_axis(value)?;
            Some(BackgroundRepeat { x: axis, y: axis })
        }
    }
}

fn parse_background_box_keyword(value: &CssValue) -> Option<(BackgroundClip, BackgroundOrigin)> {
    let CssValue::Keyword(keyword) = value else {
        return None;
    };
    match keyword.to_ascii_lowercase().as_str() {
        "border-box" => Some((BackgroundClip::BorderBox, BackgroundOrigin::BorderBox)),
        "padding-box" => Some((BackgroundClip::PaddingBox, BackgroundOrigin::PaddingBox)),
        "content-box" => Some((BackgroundClip::ContentBox, BackgroundOrigin::ContentBox)),
        _ => None,
    }
}

fn parse_single_background_attachment(value: &CssValue) -> Option<BackgroundAttachment> {
    let CssValue::Keyword(keyword) = value else {
        return None;
    };
    match keyword.to_ascii_lowercase().as_str() {
        "scroll" => Some(BackgroundAttachment::Scroll),
        "fixed" => Some(BackgroundAttachment::Fixed),
        "local" => Some(BackgroundAttachment::Local),
        _ => None,
    }
}

fn parse_background_clip_list(
    value: &SeparatedCssValues,
    parse: impl Fn(&CssValue) -> Option<BackgroundClip>,
) -> Option<Vec<BackgroundClip>> {
    let mut groups = value.comma_groups().peekable();
    groups.peek()?;
    groups
        .map(|group| {
            let [item] = group else {
                return None;
            };
            parse(&item.value)
        })
        .collect()
}

fn parse_background_origin_list(
    value: &SeparatedCssValues,
    parse: impl Fn(&CssValue) -> Option<BackgroundOrigin>,
) -> Option<Vec<BackgroundOrigin>> {
    let mut groups = value.comma_groups().peekable();
    groups.peek()?;
    groups
        .map(|group| {
            let [item] = group else {
                return None;
            };
            parse(&item.value)
        })
        .collect()
}

pub fn parse_background_clip(value: &SeparatedCssValues) -> Option<Vec<BackgroundClip>> {
    parse_background_clip_list(value, |value| {
        let CssValue::Keyword(keyword) = value else {
            return None;
        };
        match keyword.to_ascii_lowercase().as_str() {
            "border-box" => Some(BackgroundClip::BorderBox),
            "padding-box" => Some(BackgroundClip::PaddingBox),
            "content-box" => Some(BackgroundClip::ContentBox),
            _ => None,
        }
    })
}

pub fn parse_background_origin(value: &SeparatedCssValues) -> Option<Vec<BackgroundOrigin>> {
    parse_background_origin_list(value, |value| {
        let CssValue::Keyword(keyword) = value else {
            return None;
        };
        match keyword.to_ascii_lowercase().as_str() {
            "border-box" => Some(BackgroundOrigin::BorderBox),
            "padding-box" => Some(BackgroundOrigin::PaddingBox),
            "content-box" => Some(BackgroundOrigin::ContentBox),
            _ => None,
        }
    })
}

pub fn parse_background_attachment(
    value: &SeparatedCssValues,
) -> Option<Vec<BackgroundAttachment>> {
    let mut groups = value.comma_groups().peekable();
    groups.peek()?;
    groups
        .map(|group| {
            let [item] = group else {
                return None;
            };
            parse_single_background_attachment(&item.value)
        })
        .collect()
}

fn is_background_size_token(value: &CssValue, font_size: f32) -> bool {
    background_dimension(value, font_size).is_some()
        || matches!(
            value,
            CssValue::Keyword(keyword)
                if matches!(
                    keyword.to_ascii_lowercase().as_str(),
                    "contain" | "cover" | "auto"
                )
        )
}

fn is_background_position_token(value: &CssValue, font_size: f32) -> bool {
    background_offset(value, font_size).is_some()
        || matches!(
            value,
            CssValue::Keyword(keyword)
                if matches!(
                    keyword.to_ascii_lowercase().as_str(),
                    "left" | "right" | "top" | "bottom" | "center"
                )
        )
}

#[derive(Default, Clone, Copy)]
struct BackgroundGeometry {
    repeat: Option<BackgroundRepeat>,
    size: Option<BackgroundSize>,
    position: Option<BackgroundPosition>,
    clip: Option<BackgroundClip>,
    origin: Option<BackgroundOrigin>,
    attachment: Option<BackgroundAttachment>,
}

fn matched_items_adjacent(
    items: &[SeparatedCssValue],
    matches: impl Fn(&CssValue) -> bool,
) -> Option<Vec<SeparatedCssValue>> {
    let mut matched = Vec::new();
    let mut first = None;
    let mut last = None;
    for (index, item) in items.iter().enumerate() {
        if matches(&item.value) {
            first.get_or_insert(index);
            last = Some(index);
            matched.push(item.clone());
        }
    }
    if let (Some(first), Some(last)) = (first, last)
        && last - first + 1 != matched.len()
    {
        return None;
    }
    Some(matched)
}

fn parse_background_geometry_group(
    group: &[SeparatedCssValue],
    font_size: f32,
) -> Option<BackgroundGeometry> {
    let mut slash = None;
    for (index, item) in group.iter().enumerate() {
        if matches!(&item.value, CssValue::Keyword(keyword) if keyword == "/") {
            if slash.is_some() {
                return None;
            }
            slash = Some(index);
        }
    }

    let before = match slash {
        Some(index) => &group[..index],
        None => group,
    };
    // Size-only tokens such as `cover` are valid only after `/`.
    if before.iter().any(|item| {
        !is_background_position_token(&item.value, font_size)
            && is_background_size_token(&item.value, font_size)
    }) {
        return None;
    }
    let pos_items = matched_items_adjacent(before, |value| {
        is_background_position_token(value, font_size)
    })?;
    let position = if pos_items.is_empty() {
        None
    } else {
        Some(parse_background_position_group(&pos_items, font_size)?)
    };

    let repeat_items = matched_items_adjacent(group, |value| {
        parse_single_background_repeat(value).is_some()
    })?;
    let repeat = if repeat_items.is_empty() {
        None
    } else {
        Some(parse_background_repeat_group(&repeat_items)?)
    };

    let size = if let Some(index) = slash {
        let after = &group[index + 1..];
        let consumed = after
            .iter()
            .take_while(|item| is_background_size_token(&item.value, font_size))
            .count();
        if consumed == 0 {
            return None;
        }
        let size = parse_background_size_group(&after[..consumed], font_size)?;
        let has_extra_geometry = after[consumed..].iter().any(|item| {
            is_background_position_token(&item.value, font_size)
                || is_background_size_token(&item.value, font_size)
        });
        if has_extra_geometry {
            return None;
        }
        Some(size)
    } else {
        None
    };

    let mut attachment = None;
    let mut boxes = Vec::new();
    for item in group {
        if let Some(parsed) = parse_single_background_attachment(&item.value) {
            if attachment.replace(parsed).is_some() {
                return None;
            }
        } else if let Some(parsed) = parse_background_box_keyword(&item.value) {
            if boxes.len() == 2 {
                return None;
            }
            boxes.push(parsed);
        }
    }
    let (clip, origin) = match boxes.as_slice() {
        [] => (None, None),
        [(clip, origin)] => (Some(*clip), Some(*origin)),
        [(_, origin), (clip, _)] => (Some(*clip), Some(*origin)),
        _ => return None,
    };

    Some(BackgroundGeometry {
        repeat,
        size,
        position,
        clip,
        origin,
        attachment,
    })
}

fn apply_background_geometry(layer: &mut BackgroundLayer, geometry: BackgroundGeometry) {
    if let Some(repeat) = geometry.repeat {
        layer.repeat = repeat;
    }
    if let Some(size) = geometry.size {
        layer.size = size;
    }
    if let Some(position) = geometry.position {
        layer.position = position;
    }
    if let Some(clip) = geometry.clip {
        layer.clip = clip;
    }
    if let Some(origin) = geometry.origin {
        layer.origin = origin;
    }
    if let Some(attachment) = geometry.attachment {
        layer.attachment = attachment;
    }
}

pub fn parse_background_shorthand(
    name: &str,
    value: &SeparatedCssValues,
    text_style: &TextStyle,
    text_flow_style: &TextFlowStyle,
    color_scheme: ColorScheme,
) -> Option<Background> {
    let groups: Vec<_> = value.comma_groups().collect();
    if groups.is_empty() || groups.iter().any(|group| group.is_empty()) {
        return None;
    }
    let last_group = groups.len() - 1;
    let mut color: Option<Color> = None;
    let mut layers = Vec::new();

    for (group_index, group) in groups.iter().copied().enumerate() {
        let (group_color, group_layer) = parse_background_shorthand_group(
            name,
            group,
            text_style,
            text_flow_style,
            color_scheme,
        )?;
        if let Some(group_color) = group_color {
            // The color belongs only to the final layer and can appear once.
            if group_index != last_group || color.is_some() {
                return None;
            }
            color = Some(group_color);
        }
        if let Some(layer) = group_layer {
            layers.push(layer);
        }
    }
    Some(Background { color, layers })
}

fn parse_background_shorthand_group(
    name: &str,
    group: &[SeparatedCssValue],
    text_style: &TextStyle,
    text_flow_style: &TextFlowStyle,
    color_scheme: ColorScheme,
) -> Option<(Option<Color>, Option<BackgroundLayer>)> {
    let geometry = parse_background_geometry_group(group, text_flow_style.font_size)?;
    let mut color = None;
    let mut image = None;
    for item in group {
        // Geometry tokens have already been validated for this group. Skip
        // them so tokens such as `0` are never parsed as colors.
        if is_background_shorthand_token(&item.value, text_flow_style.font_size) {
            continue;
        }
        let layer = parse_background_layer(
            name,
            std::slice::from_ref(item),
            text_style,
            text_flow_style,
            color_scheme,
        )?;
        match layer {
            ParsedLayer::Color(c) => {
                if color.replace(c).is_some() {
                    return None;
                }
            }
            ParsedLayer::Image(mut layer) => {
                if image.is_some() {
                    return None;
                }
                apply_background_geometry(&mut layer, geometry);
                image = Some(layer);
            }
        }
    }
    Some((color, image))
}

pub fn parse_background_image(
    name: &str,
    value: &SeparatedCssValues,
    text_style: &TextStyle,
    text_flow_style: &TextFlowStyle,
    color_scheme: ColorScheme,
) -> Option<Vec<BackgroundLayer>> {
    let mut groups = value.comma_groups().peekable();
    groups.peek()?;
    let mut layers = Vec::new();
    for group in groups {
        if group.len() != 1 {
            return None;
        }
        match parse_background_layer(name, group, text_style, text_flow_style, color_scheme)? {
            ParsedLayer::Image(layer) => layers.push(layer),
            ParsedLayer::Color(_) => return None,
        }
    }
    if layers.iter().all(|layer| layer.image.is_none()) {
        layers.clear();
    }
    Some(layers)
}

fn is_background_geometry_token(value: &CssValue, font_size: f32) -> bool {
    is_background_position_token(value, font_size)
        || is_background_size_token(value, font_size)
        || parse_single_background_repeat(value).is_some()
        || matches!(value, CssValue::Keyword(keyword) if keyword == "/")
}

fn is_background_shorthand_token(value: &CssValue, font_size: f32) -> bool {
    is_background_geometry_token(value, font_size)
        || matches!(
            value,
            CssValue::Keyword(keyword)
                if matches!(
                    keyword.to_ascii_lowercase().as_str(),
                    "scroll" | "fixed" | "local" | "border-box" | "padding-box" | "content-box"
                )
        )
}

/// Result of parsing a single shorthand item: either a background color or an image layer.
enum ParsedLayer {
    Color(Color),
    Image(BackgroundLayer),
}

fn parse_background_layer(
    name: &str,
    v: &[SeparatedCssValue],
    text_style: &TextStyle,
    text_flow_style: &TextFlowStyle,
    color_scheme: ColorScheme,
) -> Option<ParsedLayer> {
    match v {
        // Inherit and currentColor.
        separated_css_values_pat![Keyword(keyword)]
            if keyword.eq_ignore_ascii_case("inherit")
                || keyword.eq_ignore_ascii_case("currentColor") =>
        {
            Some(ParsedLayer::Color(text_style.color))
        }

        // `none` is an image layer without an image.
        separated_css_values_pat![Keyword(keyword)] if keyword.eq_ignore_ascii_case("none") => {
            Some(ParsedLayer::Image(BackgroundLayer::default()))
        }

        // Transparent values.
        separated_css_values_pat![Keyword(keyword)]
            if ["initial", "unset"]
                .iter()
                .any(|value| keyword.eq_ignore_ascii_case(value)) =>
        {
            Some(ParsedLayer::Color(Color(0, 0, 0, 0)))
        }

        separated_css_values_pat![Number(0.0)] => Some(ParsedLayer::Color(Color(0, 0, 0, 0))),

        // Gradients.
        separated_css_values_pat![Function(fn_name, args)]
            if matches!(
                fn_name.as_str(),
                "linear-gradient"
                    | "repeating-linear-gradient"
                    | "radial-gradient"
                    | "repeating-radial-gradient"
                    | "conic-gradient"
                    | "repeating-conic-gradient"
            ) =>
        {
            Some(ParsedLayer::Image(BackgroundLayer {
                image: Some(BackgroundImage::Gradient(parse_gradient(
                    fn_name,
                    args,
                    text_style,
                    text_flow_style,
                    color_scheme,
                )?)),
                position: Default::default(),
                size: Default::default(),
                repeat: Default::default(),
                ..Default::default()
            }))
        }

        // URL images.
        separated_css_values_pat![Function(fn_name, args)]
            if fn_name.eq_ignore_ascii_case("url") =>
        {
            let source = args.iter().find_map(|value| match value {
                CssValue::String(source) => Some(source.clone()),
                CssValue::Keyword(source) => Some(source.to_string()),
                _ => None,
            })?;

            Some(ParsedLayer::Image(BackgroundLayer {
                image: Some(BackgroundImage::Image {
                    source,
                    image: None,
                }),
                position: Default::default(),
                size: Default::default(),
                repeat: Default::default(),
                ..Default::default()
            }))
        }

        // Color keywords.
        separated_css_values_pat![Keyword(keyword)]
            if !matches!(
                keyword.to_ascii_lowercase().as_str(),
                "none"
                    | "repeat"
                    | "repeat-x"
                    | "repeat-y"
                    | "no-repeat"
                    | "space"
                    | "round"
                    | "scroll"
                    | "fixed"
                    | "local"
                    | "left"
                    | "right"
                    | "top"
                    | "bottom"
                    | "center"
                    | "cover"
                    | "contain"
                    | "auto"
                    | "border-box"
                    | "padding-box"
                    | "content-box"
                    | "/"
            ) =>
        {
            resolve_css_color(name, &v[0].value, color_scheme).map(ParsedLayer::Color)
        }

        _ if v.len() == 1 && could_be_css_color(&v[0].value) => {
            resolve_css_color(name, &v[0].value, color_scheme).map(ParsedLayer::Color)
        }

        _ => None,
    }
}

pub fn parse_gradient(
    fn_name: &str,
    args: &SeparatedCssValues,
    text_style: &TextStyle,
    text_flow_style: &TextFlowStyle,
    color_scheme: ColorScheme,
) -> Option<Gradient> {
    match fn_name {
        "linear-gradient" | "repeating-linear-gradient" => parse_linear_gradient(
            args.comma_groups(),
            text_style,
            text_flow_style,
            color_scheme,
        ),
        "radial-gradient" | "repeating-radial-gradient" => parse_radial_gradient(
            args.comma_groups(),
            text_style,
            text_flow_style,
            color_scheme,
        ),
        "conic-gradient" | "repeating-conic-gradient" => parse_conic_gradient(
            args.comma_groups(),
            text_style,
            text_flow_style,
            color_scheme,
        ),
        _ => None,
    }
}

fn parse_linear_gradient<'a>(
    args: impl Iterator<Item = &'a [SeparatedCssValue]>,
    text_style: &TextStyle,
    text_flow_style: &TextFlowStyle,
    color_scheme: ColorScheme,
) -> Option<Gradient> {
    let mut args = args.peekable();
    // Optional leading direction group: `<angle>` or `to <side-or-corner>`,
    // taken only when it makes up the whole group; otherwise it is a stop.
    let direction = args.peek().and_then(|&group| {
        let (consumed, angle) = parse_linear_direction(group);
        match angle {
            Some(angle) if consumed == group.len() => Some(angle),
            _ => None,
        }
    });
    if direction.is_some() {
        args.next();
    }

    let stops = parse_color_stops(args, text_style, text_flow_style, color_scheme)?;
    Some(Gradient {
        kind: GradientKind::Linear {
            angle: direction.unwrap_or(180.0),
        },
        stops,
        spread: GradientSpread::default(),
    })
}

/// Parse the leading `<angle>` / `to <side-or-corner>` of a linear gradient.
///
/// Returns `(consumed, angle_in_degrees)` where `angle` is `None` when no
/// direction is present (the caller should default to `180deg`). Only the
/// prelude portion is consumed; color stops must follow.
fn parse_linear_direction(args: &[SeparatedCssValue]) -> (usize, Option<f32>) {
    let items = args;
    let Some(first) = items.first().map(|item| &item.value) else {
        return (0, None);
    };

    // <angle>
    if let CssValue::Length(v, Unit::Deg) = first {
        return (1, Some(*v));
    }

    // "to" <side-or-corner>
    let CssValue::Keyword(k) = first else {
        return (0, None);
    };
    if !k.eq_ignore_ascii_case("to") {
        return (0, None);
    }

    // Consume the following side keywords (case-insensitive), up to two.
    let mut sides: Vec<&'static str> = Vec::new();
    let mut idx = 1;
    while idx < items.len() && sides.len() < 2 {
        let CssValue::Keyword(k) = &items[idx].value else {
            break;
        };
        let side = match k.to_ascii_lowercase().as_str() {
            "top" => "top",
            "bottom" => "bottom",
            "left" => "left",
            "right" => "right",
            _ => break,
        };
        sides.push(side);
        idx += 1;
    }

    if sides.is_empty() {
        return (0, None);
    }
    // The angle exists only for the valid side/corner combinations.
    let angle = match sides.as_slice() {
        ["top"] => Some(0.0),
        ["top", "left"] | ["left", "top"] => Some(315.0),
        ["top", "right"] | ["right", "top"] => Some(45.0),
        ["bottom"] => Some(180.0),
        ["bottom", "left"] | ["left", "bottom"] => Some(225.0),
        ["bottom", "right"] | ["right", "bottom"] => Some(135.0),
        ["left"] => Some(270.0),
        ["right"] => Some(90.0),
        _ => None,
    };
    // When two side keywords appear they must be opposite axes (a corner);
    // unknown / contradictory pairs (e.g. `to top bottom`) are rejected.
    if angle.is_none() {
        return (0, None);
    }
    (idx, angle)
}

/// Parse an explicit radial size given as `<length-percentage>` values.
///
/// Returns `(consumed, size, inferred_shape)`.
///
/// An `<ellipse>` takes two values whose percentages resolve against the box's
/// width and height respectively; a `<circle>` takes a single `<length>`. A lone
/// percentage is ambiguous (no axis to resolve against) and therefore invalid.
/// Only the two-percentage (ellipse) form is representable here; mixed lengths
/// and single-length circle radii yield `None` and reject the gradient.
fn parse_explicit_radial_size(
    args: &[SeparatedCssValue],
) -> Option<(usize, RadialSizeKind, Option<RadialShape>)> {
    let items = args;
    let (CssValue::Length(rx, Unit::Percent), CssValue::Length(ry, Unit::Percent)) =
        (&items.first()?.value, &items.get(1)?.value)
    else {
        return None;
    };
    if *rx < 0.0 || *ry < 0.0 {
        return None;
    }
    Some((
        2,
        RadialSizeKind::Explicit {
            rx: *rx / 100.0,
            ry: *ry / 100.0,
        },
        Some(RadialShape::Ellipse),
    ))
}

/// The radial-gradient prelude — `[<ending-shape> || <size>]? [at <position>]?` —
/// as a single comma group. `None` means the group is not (fully) a prelude,
/// in which case the caller treats it as a color stop.
fn parse_radial_prelude(
    group: &[SeparatedCssValue],
    font_size: f32,
) -> Option<(RadialShape, RadialSizeKind, (f32, f32))> {
    let items = group;
    let mut shape = RadialShape::Ellipse;
    let mut size = RadialSizeKind::default();
    let mut position = (0.5, 0.5);
    let mut shape_seen = false;
    let mut size_seen = false;
    let mut idx = 0;

    // Consume the shape and size (in any order, case-insensitively) before a
    // possible "at <position>" clause. At most one shape and one size are valid;
    // duplicates are rejected.
    while idx < items.len() {
        // Explicit size (`<length-percentage>`): the size may precede the shape
        // keyword (e.g. `30% 50% ellipse`), so consume it here too.
        if matches!(
            &items[idx].value,
            CssValue::Length(_, Unit::Percent | Unit::Px)
        ) {
            if size_seen {
                return None;
            }
            let (consumed, parsed_size, inferred_shape) =
                parse_explicit_radial_size(&items[idx..])?;
            size = parsed_size;
            size_seen = true;
            if let Some(shape_hint) = inferred_shape {
                if shape_seen && shape != shape_hint {
                    return None;
                }
                // Do not mark `shape_seen`: an explicit size carries its own
                // inferred shape, and a redundant matching shape keyword may
                // still follow (e.g. `30% 50% ellipse`).
                if !shape_seen {
                    shape = shape_hint;
                }
            }
            idx += consumed;
            continue;
        }
        let CssValue::Keyword(k) = &items[idx].value else {
            break;
        };
        match k.to_ascii_lowercase().as_str() {
            "circle" => {
                if shape_seen || (size_seen && matches!(size, RadialSizeKind::Explicit { .. })) {
                    return None;
                }
                shape = RadialShape::Circle;
                shape_seen = true;
                idx += 1;
            }
            "ellipse" => {
                if shape_seen {
                    return None;
                }
                shape = RadialShape::Ellipse;
                shape_seen = true;
                idx += 1;
            }
            "closest-side" => {
                if size_seen {
                    return None;
                }
                size = RadialSizeKind::ClosestSide;
                size_seen = true;
                idx += 1;
            }
            "farthest-side" => {
                if size_seen {
                    return None;
                }
                size = RadialSizeKind::FarthestSide;
                size_seen = true;
                idx += 1;
            }
            "closest-corner" => {
                if size_seen {
                    return None;
                }
                size = RadialSizeKind::ClosestCorner;
                size_seen = true;
                idx += 1;
            }
            "farthest-corner" => {
                if size_seen {
                    return None;
                }
                size = RadialSizeKind::FarthestCorner;
                size_seen = true;
                idx += 1;
            }
            _ => break,
        }
    }

    // Optional "at <position>".
    if idx < items.len()
        && let CssValue::Keyword(k) = &items[idx].value
        && k.eq_ignore_ascii_case("at")
    {
        let (consumed, parsed) = parse_gradient_position(&items[idx + 1..], font_size)?;
        if consumed == 0 {
            return None;
        }
        position = parsed;
        idx += 1 + consumed;
    }

    // A group is a prelude only when it starts with (and is fully consumed
    // by) shape/size/`at` clauses; anything else is a color stop.
    if idx == 0 || idx != items.len() {
        return None;
    }
    Some((shape, size, position))
}

fn parse_radial_gradient<'a>(
    args: impl Iterator<Item = &'a [SeparatedCssValue]>,
    text_style: &TextStyle,
    text_flow_style: &TextFlowStyle,
    color_scheme: ColorScheme,
) -> Option<Gradient> {
    let mut args = args.peekable();
    let prelude = args
        .peek()
        .and_then(|&group| parse_radial_prelude(group, text_flow_style.font_size));
    if prelude.is_some() {
        args.next();
    }
    let (shape, size, position) =
        prelude.unwrap_or_else(|| (RadialShape::Ellipse, RadialSizeKind::default(), (0.5, 0.5)));

    let stops = parse_color_stops(args, text_style, text_flow_style, color_scheme)?;
    Some(Gradient {
        kind: GradientKind::Radial {
            shape,
            size,
            position,
        },
        stops,
        spread: GradientSpread::default(),
    })
}

/// Parse a generic `<position>` (as used by radial/conic `at`) into
/// normalized `(x, y)` fractions. Returns `(consumed, (x, y))`; lengths and
/// other values that need the gradient box are not representable and yield
/// `None`.
fn parse_gradient_position(
    args: &[SeparatedCssValue],
    font_size: f32,
) -> Option<(usize, (f32, f32))> {
    let items = args;
    if items.is_empty() {
        return None;
    }
    let position = parse_generic_position(args, font_size)?;
    Some((
        items.len(),
        (
            gradient_position_axis(position.x)?,
            gradient_position_axis(position.y)?,
        ),
    ))
}

fn gradient_position_axis(axis: BackgroundPositionAxis) -> Option<f32> {
    let (base, sign, offset) = match axis {
        BackgroundPositionAxis::Start(offset)
        | BackgroundPositionAxis::StartFromPositioningArea(offset) => (0.0, 1.0, offset),
        BackgroundPositionAxis::Center => return Some(0.5),
        BackgroundPositionAxis::End(offset) => (1.0, -1.0, offset),
    };
    let fraction = match offset {
        BackgroundOffset::Zero => 0.0,
        BackgroundOffset::Length(px) if px == 0.0 => 0.0,
        BackgroundOffset::Percent(fraction) => fraction,
        BackgroundOffset::Calc { fraction, px } if px == 0.0 => fraction,
        _ => return None,
    };
    Some(base + sign * fraction)
}

fn parse_color_stops<'a>(
    args: impl Iterator<Item = &'a [SeparatedCssValue]>,
    text_style: &TextStyle,
    text_flow_style: &TextFlowStyle,
    color_scheme: ColorScheme,
) -> Option<Vec<ColorStop>> {
    let mut stops = Vec::new();

    for group in args {
        let items = group;
        let (first, rest) = items.split_first()?;
        let color = match &first.value {
            CssValue::Keyword(kw) if kw.eq_ignore_ascii_case("currentColor") => text_style.color,
            _ => resolve_css_color("gradient", &first.value, color_scheme)?,
        };

        // Consume up to two position lengths (a double-position stop is
        // equivalent to two stops at the same color).
        let mut positions: Vec<f32> = Vec::new();
        for item in rest {
            if positions.len() == 2 {
                return None;
            }
            let value = &item.value;
            // Absolute lengths (px/vw/vh/…) cannot be resolved without the
            // gradient box; they are dropped here and treated as auto stops.
            if matches!(
                value,
                CssValue::Length(
                    _,
                    Unit::Px | Unit::Em | Unit::Rem | Unit::Vw | Unit::Vh | Unit::Vmin | Unit::Vmax
                )
            ) {
                continue;
            }
            // Math functions (including round()) resolve through the shared
            // length resolver below; anything unresolvable (absolute lengths,
            // unsupported functions, zero steps) is not a position, so the
            // gradient is rejected.
            let position = resolve_gradient_position(value, text_flow_style)?;
            positions.push(position.clamp(0.0, 1.0));
        }

        if positions.is_empty() {
            stops.push(ColorStop {
                color,
                position: None,
            });
        } else {
            for p in positions {
                stops.push(ColorStop {
                    color,
                    position: Some(p),
                });
            }
        }
    }

    // A gradient must define at least two color stops per the CSS spec.
    if stops.len() < 2 {
        return None;
    }
    Some(stops)
}

/// The conic-gradient prelude — `from <angle>? && at <position>?` — as a
/// single comma group. `None` means the group is not (fully) a prelude, in
/// which case the caller treats it as a color stop.
fn parse_conic_prelude(group: &[SeparatedCssValue], font_size: f32) -> Option<(f32, (f32, f32))> {
    let items = group;
    let mut angle = 0.0;
    let mut position = (0.5, 0.5);
    let mut idx = 0;

    // Optional `from <angle>`
    if let Some(CssValue::Keyword(k)) = items.get(idx).map(|item| &item.value)
        && k.eq_ignore_ascii_case("from")
    {
        match items.get(idx + 1).map(|item| &item.value) {
            Some(CssValue::Length(v, Unit::Deg)) => {
                angle = *v;
                idx += 2;
            }
            _ => return None,
        }
    }

    // Optional `at <position>`
    if let Some(CssValue::Keyword(k)) = items.get(idx).map(|item| &item.value)
        && k.eq_ignore_ascii_case("at")
    {
        let (consumed, parsed) = parse_gradient_position(&items[idx + 1..], font_size)?;
        if consumed == 0 {
            return None;
        }
        position = parsed;
        idx += 1 + consumed;
    }

    // A group is a prelude only when it starts with (and is fully consumed
    // by) a `from`/`at` clause; anything else is a color stop.
    if idx == 0 || idx != items.len() {
        return None;
    }
    Some((angle, position))
}

fn parse_conic_gradient<'a>(
    args: impl Iterator<Item = &'a [SeparatedCssValue]>,
    text_style: &TextStyle,
    text_flow_style: &TextFlowStyle,
    color_scheme: ColorScheme,
) -> Option<Gradient> {
    let mut args = args.peekable();
    let prelude = args
        .peek()
        .and_then(|&group| parse_conic_prelude(group, text_flow_style.font_size));
    if prelude.is_some() {
        args.next();
    }
    let (angle, position) = prelude.unwrap_or((0.0, (0.5, 0.5)));

    let stops = parse_color_stops(args, text_style, text_flow_style, color_scheme)?;
    Some(Gradient {
        kind: GradientKind::Conic { angle, position },
        stops,
        spread: GradientSpread::default(),
    })
}

/// Resolve a gradient stop position into a normalized fraction of the
/// gradient length (100% == 1.0). `None` means the value is not resolvable
/// at this stage and should be treated as an auto position.
fn resolve_gradient_position(value: &CssValue, text_flow_style: &TextFlowStyle) -> Option<f32> {
    match value {
        CssValue::Length(v, Unit::Percent) => Some(*v / 100.0),
        CssValue::Length(v, Unit::Deg) => Some(*v / 360.0),
        CssValue::Number(0.0) => Some(0.0),
        // Math functions reduce to a Length via the shared resolver, then to a
        // gradient fraction.
        CssValue::Function(_, _) if could_be_css_length(value) => {
            let length = resolve_css_len("gradient", value, text_flow_style)?;
            length_to_fraction(&length)
        }
        _ => None,
    }
}

/// Convert a resolved [`Length`] into a normalized gradient fraction. Percent
/// values are relative to the gradient length (100% == 1.0). Absolute lengths
/// (px/vw/vh) cannot be resolved without the gradient box and yield `None`.
fn length_to_fraction(length: &Length) -> Option<f32> {
    match length {
        Length::Percent(v) => Some(*v / 100.0),
        Length::Add(a, b) => Some(length_to_fraction(a)? + length_to_fraction(b)?),
        Length::Sub(a, b) => Some(length_to_fraction(a)? - length_to_fraction(b)?),
        Length::Mul(a, factor) => Some(length_to_fraction(a)? * factor),
        Length::Div(a, factor) => {
            if *factor == 0.0 {
                None
            } else {
                Some(length_to_fraction(a)? / factor)
            }
        }
        Length::Min(a, b) => Some(length_to_fraction(a)?.min(length_to_fraction(b)?)),
        Length::Max(a, b) => Some(length_to_fraction(a)?.max(length_to_fraction(b)?)),
        Length::Clamp { min, val, max } => {
            Some(length_to_fraction(val)?.clamp(length_to_fraction(min)?, length_to_fraction(max)?))
        }
        Length::Px(_) | Length::Vw(_) | Length::Vh(_) => None,
        // `round()` of percentage-valued stops resolves in the normalized
        // fraction space (100% == 1.0) used throughout this function.
        Length::Round {
            strategy,
            value,
            step,
        } => {
            let value = length_to_fraction(value.as_ref())?;
            let step = length_to_fraction(step.as_ref())?;
            if step == 0.0 {
                None
            } else {
                Some(round_to_step(*strategy, value, step))
            }
        }
    }
}
