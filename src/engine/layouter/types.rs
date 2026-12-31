//! Layout tree node types. Styles, text, and container definitions.

use std::sync::Arc;

use crate::engine::renderer_model::{AffineTransform, Image};
use crate::engine::svg::{SvgPreserveAspectRatio, SvgShape, SvgTextPath};
use crate::engine::ui::custom_node::CustomNode;

use super::dom_snapshot::NodeId;

/// InfoNode represents a node in the layout tree.
/// It can be either a Container or Text node, each with its own properties and styles.
#[derive(Debug, Clone)]
pub struct InfoNode {
    pub kind: NodeKind,
    pub children: Vec<InfoNode>,
    /// Pre-order DOM snapshot node id this node was built from, when any.
    ///
    /// Lets click hit-testing map a layout node back to its live DOM node via
    /// the snapshot's `dom_refs`.
    pub dom_id: Option<NodeId>,
}

/// Semantic role used by interaction and post-layout processing.
#[derive(Debug, Clone, PartialEq)]
pub enum ContainerRole {
    Normal,
    Link { href: String },
    Table,
    TableRowGroup,
    TableRow,
    TableCell { colspan: usize },
    TableCaption,
}

/// CSS `overflow` scrollability resolved per axis.
///
/// Each flag is `true` when the axis participates in scrolling
/// (`overflow: hidden` / `scroll` / `auto`). Populated from the CSS
/// `overflow` / `overflow-x` / `overflow-y` properties and consumed when
/// routing wheel input and applying scroll offsets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Overflow {
    /// Whether horizontal overflow scrolls.
    pub x: bool,
    /// Whether vertical overflow scrolls.
    pub y: bool,
}

/// Node kind of InfoNode
///
/// - Container: A container node that can hold other nodes and has scrolling capabilities.
/// - Text: A text node that contains text content and styling information.
/// - Custom: A custom node that generates its own draw commands via [`CustomNode::draw`].
#[derive(Debug, Clone)]
#[allow(clippy::large_enum_variant)]
pub enum NodeKind {
    Container {
        scroll_x: bool,
        scroll_y: bool,
        scroll_offset_x: f32,
        scroll_offset_y: f32,
        style: ContainerStyle,
        role: ContainerRole,
    },
    Text {
        /// Full text content.
        text: String,
        style: TextStyle,
        flow_style: TextFlowStyle,
        /// Unique ID linking to [`TextFlowLayouter`] for position data.
        text_id: usize,
    },
    LineBreak,
    Custom {
        node: Arc<dyn CustomNode>,
        scroll_x: bool,
        scroll_y: bool,
        scroll_offset_x: f32,
        scroll_offset_y: f32,
        style: ContainerStyle,
        /// Resolved `ui_layout::Style` for CSS sizing at render time.
        layout_style: ui_layout::Style,
        text_style: TextStyle,
        text_flow_style: TextFlowStyle,
    },
    /// Inline SVG (`<svg viewBox>` + vector fills and textPath runs).
    ///
    /// The vector content is carried directly on the layout node: a transform
    /// maps the `viewBox` rectangle onto the element's content box, vector
    /// shapes are emitted as fills, and `<textPath>` runs are shaped into
    /// glyph outlines during mesh construction.
    Svg {
        /// `viewBox="min-x min-y width height"`.
        view_box: (f32, f32, f32, f32),
        /// `preserveAspectRatio` viewport fitting behavior.
        preserve_aspect_ratio: SvgPreserveAspectRatio,
        /// Subpaths painted in document order.
        shapes: Vec<SvgShape>,
        /// SVG `<textPath>` runs painted in document order after their paths.
        text_paths: Vec<SvgTextPath>,
        scroll_x: bool,
        scroll_y: bool,
        scroll_offset_x: f32,
        scroll_offset_y: f32,
        style: ContainerStyle,
    },
}

impl NodeKind {
    pub fn z_index(&self) -> i32 {
        match self {
            NodeKind::Container { style, .. }
            | NodeKind::Custom { style, .. }
            | NodeKind::Svg { style, .. } => style.z_index.unwrap_or(0),
            _ => 0,
        }
    }

    pub fn is_container_with_transparent_bg(&self) -> bool {
        matches!(self, NodeKind::Container { style, .. }
        if style.background.color.is_none()
            || style.background.color == Some(Color(0, 0, 0, 0))
            && style.background.layers.iter().all(|layer| {
                matches!(&layer.image, Some(BackgroundImage::Gradient(_)))
                    || matches!(&layer.image, Some(BackgroundImage::Image { image, .. }) if image.is_none())
            }))
    }

    pub fn container_bg(&self) -> Option<&Background> {
        if let NodeKind::Container { style, .. } = self {
            if style.background.color.is_some_and(|c| c.3 > 0) {
                return Some(&style.background);
            }
            Some(&style.background)
        } else {
            None
        }
    }

    pub fn custom_style(&self) -> Option<&ContainerStyle> {
        if let NodeKind::Custom { style, .. } = self {
            Some(style)
        } else {
            None
        }
    }

    /// このノードの `cursor` プロパティ値を返す。
    /// コンテナ・カスタム・SVG ノードは `ContainerStyle.cursor` を持ち、
    /// テキスト・改行ノードはカーソルを持たない。
    pub fn cursor(&self) -> Option<&CursorStyle> {
        match self {
            NodeKind::Container { style, .. }
            | NodeKind::Custom { style, .. }
            | NodeKind::Svg { style, .. } => Some(&style.cursor),
            _ => None,
        }
    }

    pub fn scroll_offsets(&self) -> (f32, f32) {
        match self {
            NodeKind::Container {
                scroll_offset_x,
                scroll_offset_y,
                ..
            }
            | NodeKind::Custom {
                scroll_offset_x,
                scroll_offset_y,
                ..
            }
            | NodeKind::Svg {
                scroll_offset_x,
                scroll_offset_y,
                ..
            } => (*scroll_offset_x, *scroll_offset_y),
            _ => (0.0, 0.0),
        }
    }
}

// =========================
//          Color
// =========================

/// Color scheme used to resolve `light-dark()` values and system colors.
///
/// Mirrors the system preference (`prefers-color-scheme`) and the computed
/// `color-scheme` property of each element.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ColorScheme {
    #[default]
    Light,
    Dark,
}

impl From<dark_light::Mode> for ColorScheme {
    fn from(value: dark_light::Mode) -> Self {
        match value {
            dark_light::Mode::Dark => ColorScheme::Dark,
            dark_light::Mode::Light => ColorScheme::Light,
            dark_light::Mode::Unspecified => ColorScheme::default(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Color(pub u8, pub u8, pub u8, pub u8);

impl Color {
    /// Convert sRGB (0..255) to linear RGB (0..1)
    pub fn to_linear_f32_array(&self) -> [f32; 4] {
        let r = Self::srgb_to_linear(self.0 as f32 / 255.0);
        let g = Self::srgb_to_linear(self.1 as f32 / 255.0);
        let b = Self::srgb_to_linear(self.2 as f32 / 255.0);
        let a = self.3 as f32 / 255.0; // alpha is linear
        [r, g, b, a]
    }

    /// Convert linear RGB (0..1) to sRGB Color (0..255)
    pub fn from_linear_f32_array(rgba: [f32; 4]) -> Self {
        Color(
            (Self::linear_to_srgb(rgba[0]).clamp(0.0, 1.0) * 255.0).round() as u8,
            (Self::linear_to_srgb(rgba[1]).clamp(0.0, 1.0) * 255.0).round() as u8,
            (Self::linear_to_srgb(rgba[2]).clamp(0.0, 1.0) * 255.0).round() as u8,
            (rgba[3].clamp(0.0, 1.0) * 255.0).round() as u8,
        )
    }

    /// Convert sRGB (0..1) to linear RGB (0..1)
    pub fn srgb_to_linear(c: f32) -> f32 {
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    }

    /// Convert linear RGB (0..1) to sRGB (0..1)
    pub fn linear_to_srgb(c: f32) -> f32 {
        if c <= 0.0031308 {
            c * 12.92
        } else {
            1.055 * c.powf(1.0 / 2.4) - 0.055
        }
    }
}

impl Default for Color {
    fn default() -> Self {
        Self(0, 0, 0, 255)
    }
}

impl TryFrom<(u8, u8, u8, f32)> for Color {
    type Error = ();

    fn try_from((r, g, b, a): (u8, u8, u8, f32)) -> Result<Self, Self::Error> {
        if !(0.0..=1.0).contains(&a) {
            return Err(());
        }
        Ok(Color(r, g, b, (a * 255.0).round() as u8))
    }
}

// =========================
//          Cursor
// =========================

/// A custom cursor image with an optional hotspot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomCursor {
    /// Image source URL.
    pub source: String,
    /// Optional hotspot coordinates (x, y) in pixels.
    pub hotspot: Option<(u32, u32)>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CursorKeyword {
    #[default]
    Auto,
    /// Platform default
    Default,
    None,
    Pointer,
    Text,
    Move,
    NotAllowed,
    Wait,
    Crosshair,
    Grab,
    Grabbing,
}

/// A resolved CSS `cursor` value: either a keyword or a list of custom cursor
/// images with an optional fallback keyword. Per CSS, the first loadable image
/// wins; if none load, the fallback keyword is used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CursorStyle {
    Keyword(CursorKeyword),
    Custom {
        images: Vec<CustomCursor>,
        fallback: CursorKeyword,
    },
}

impl Default for CursorStyle {
    fn default() -> Self {
        Self::Keyword(CursorKeyword::Auto)
    }
}

// =========================
//        Background
// =========================

/// A single CSS background image layer: either a gradient or a referenced image.
#[derive(Debug, Clone, PartialEq)]
pub enum BackgroundImage {
    Gradient(Gradient),
    Image {
        source: String,
        image: Option<Image>,
    },
}

/// One background layer: an image/gradient plus its own geometry.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct BackgroundLayer {
    pub image: Option<BackgroundImage>,
    pub position: BackgroundPosition,
    pub size: BackgroundSize,
    pub repeat: BackgroundRepeat,
    pub clip: BackgroundClip,
    pub origin: BackgroundOrigin,
    pub attachment: BackgroundAttachment,
}

/// The whole background for an element: an independent bottom-most color plus
/// zero or more image/gradient layers stacked on top of it.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Background {
    /// Bottom-most background color, painted beneath all image/gradient layers.
    /// `None` means transparent (no color layer).
    pub color: Option<Color>,
    /// Image/gradient layers, stored from bottom to top.
    pub layers: Vec<BackgroundLayer>,
}

/// Repeat behavior for one axis of a background image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackgroundRepeatAxis {
    Repeat,
    Space,
    Round,
    NoRepeat,
}

/// Repeat behavior for both axes of a background image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BackgroundRepeat {
    pub x: BackgroundRepeatAxis,
    pub y: BackgroundRepeatAxis,
}

#[allow(non_upper_case_globals)]
impl BackgroundRepeat {
    pub const Repeat: Self = Self {
        x: BackgroundRepeatAxis::Repeat,
        y: BackgroundRepeatAxis::Repeat,
    };
    pub const RepeatX: Self = Self {
        x: BackgroundRepeatAxis::Repeat,
        y: BackgroundRepeatAxis::NoRepeat,
    };
    pub const RepeatY: Self = Self {
        x: BackgroundRepeatAxis::NoRepeat,
        y: BackgroundRepeatAxis::Repeat,
    };
    pub const NoRepeat: Self = Self {
        x: BackgroundRepeatAxis::NoRepeat,
        y: BackgroundRepeatAxis::NoRepeat,
    };
}

impl Default for BackgroundRepeat {
    fn default() -> Self {
        Self::Repeat
    }
}

/// Box used to clip a background image layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BackgroundClip {
    #[default]
    BorderBox,
    PaddingBox,
    ContentBox,
}

/// Box used to position and size a background image layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BackgroundOrigin {
    BorderBox,
    #[default]
    PaddingBox,
    ContentBox,
}

/// Scroll attachment of a background image layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BackgroundAttachment {
    #[default]
    Scroll,
    Fixed,
    Local,
}

/// A component of `background-size`.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum BackgroundDimension {
    #[default]
    Auto,
    Length(f32),
    Percent(f32),
}

/// The resolved syntax of `background-size`.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum BackgroundSize {
    #[default]
    Auto,
    Contain,
    Cover,
    Explicit {
        width: BackgroundDimension,
        height: BackgroundDimension,
    },
}

/// A specified CSS ratio, retained separately from an image's natural ratio.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CssAspectRatio {
    /// With `auto <ratio>`, a decoded image prefers its natural ratio.
    pub auto: bool,
    pub numerator: f32,
    pub denominator: f32,
}

impl CssAspectRatio {
    /// Zero in either component makes the preferred ratio behave as auto.
    pub(crate) fn preferred(self) -> Option<ui_layout::AspectRatio> {
        let ratio = self.numerator / self.denominator;
        (ratio.is_finite() && ratio > 0.0).then(|| ui_layout::AspectRatio::new(ratio))
    }
}

/// How a replaced element fits its content into the CSS content box.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ObjectFit {
    #[default]
    Fill,
    Contain,
    Cover,
    None,
    ScaleDown,
}

impl ObjectFit {
    /// Computes the painted size without changing the element's layout box.
    pub(crate) fn fitted_size(self, natural: (f32, f32), area: (f32, f32)) -> (f32, f32) {
        let (w, h) = natural;
        if w <= 0.0 || h <= 0.0 || area.0 <= 0.0 || area.1 <= 0.0 {
            return (0.0, 0.0);
        }
        let scale = match self {
            Self::Fill => return area,
            Self::None => return natural,
            Self::Contain => (area.0 / w).min(area.1 / h),
            Self::Cover => (area.0 / w).max(area.1 / h),
            Self::ScaleDown => (area.0 / w).min(area.1 / h).min(1.0),
        };
        (w * scale, h * scale)
    }
}

/// An offset following an edge keyword in a CSS position.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum BackgroundOffset {
    #[default]
    Zero,
    Length(f32),
    Percent(f32),
    /// A linear `calc()` expression, evaluated once the available space is known.
    Calc {
        fraction: f32,
        px: f32,
    },
}

/// One horizontal or vertical component of a CSS position.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BackgroundPositionAxis {
    Start(BackgroundOffset),
    /// An offset measured from the start edge, as produced by `left`/`top`
    /// keywords with an explicit offset (e.g. `left 10%`). Percentages and
    /// calc expressions resolve against the positioning area (`offset_basis`),
    /// not against `available` (area minus image).
    StartFromPositioningArea(BackgroundOffset),
    Center,
    End(BackgroundOffset),
}

impl Default for BackgroundPositionAxis {
    fn default() -> Self {
        Self::START
    }
}

impl BackgroundPositionAxis {
    pub const START: Self = Self::Start(BackgroundOffset::Zero);
    pub const END: Self = Self::End(BackgroundOffset::Zero);

    /// Resolve a position against the space left after sizing the image.
    /// A percentage edge offset can use a separate positioning area.
    pub(crate) fn resolve(self, available: f32, offset_basis: f32) -> f32 {
        let distance = |offset, basis| match offset {
            BackgroundOffset::Zero => 0.0,
            BackgroundOffset::Length(px) => px,
            BackgroundOffset::Percent(fraction) => basis * fraction,
            BackgroundOffset::Calc { fraction, px } => basis * fraction + px,
        };
        match self {
            Self::Start(offset) => distance(offset, available),
            Self::StartFromPositioningArea(offset) => distance(offset, offset_basis),
            Self::Center => available * 0.5,
            Self::End(offset) => available - distance(offset, offset_basis),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct BackgroundPosition {
    pub x: BackgroundPositionAxis,
    pub y: BackgroundPositionAxis,
}

impl BackgroundPosition {
    /// The initial value of `object-position` (50% 50%).
    pub const CENTER: Self = Self {
        x: BackgroundPositionAxis::Center,
        y: BackgroundPositionAxis::Center,
    };
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum Visibility {
    #[default]
    Visible,
    Hidden,
    Collapse,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CssFloat {
    #[default]
    None,
    Left,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CssClear {
    #[default]
    None,
    Left,
    Right,
    Both,
}

/// CSS gradient definition.
#[derive(Debug, Clone, PartialEq)]
pub struct Gradient {
    pub kind: GradientKind,
    pub stops: Vec<ColorStop>,
    /// How color stops are projected beyond the first/last offset.
    pub spread: GradientSpread,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GradientSpread {
    /// Colors clamp to the first/last stop (`spreadMethod: pad`).
    #[default]
    Pad,
    /// The gradient repeats in both directions.
    Repeat,
    /// The gradient repeats mirrored.
    Reflect,
}

#[derive(Debug, Clone, PartialEq)]
pub enum GradientKind {
    Linear {
        angle: f32,
    },
    Radial {
        shape: RadialShape,
        size: RadialSizeKind,
        position: (f32, f32),
    },
    Conic {
        /// Start angle in degrees (default 0).
        angle: f32,
        /// Center position as normalized (0..1) coordinates (default 0.5, 0.5).
        position: (f32, f32),
    },
    /// An SVG `<linearGradient>` paint server. In `objectBoundingBox` units the
    /// coordinates are fractions of the painted shape's bounding box; in
    /// `userSpaceOnUse` units they are absolute in the element's user space
    /// (the viewBox space of the inline `<svg>`).
    SvgLinear {
        x1: f32,
        y1: f32,
        x2: f32,
        y2: f32,
        user_space: bool,
    },
    /// An SVG `<radialGradient>` paint server, with optional focal point
    /// `(fx, fy)` and focal radius `fr`. Coordinates follow the same unit
    /// convention as [`GradientKind::SvgLinear`] (the radius scales with the
    /// larger of width/height for `objectBoundingBox`).
    SvgRadial {
        cx: f32,
        cy: f32,
        r: f32,
        fx: f32,
        fy: f32,
        fr: f32,
        user_space: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RadialShape {
    Circle,
    Ellipse,
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum RadialSizeKind {
    ClosestSide,
    FarthestSide,
    ClosestCorner,
    #[default]
    FarthestCorner,
    /// Explicit elliptical size given as `<length-percentage>{2}`. `rx`/`ry`
    /// are fractions of the gradient box's width/height respectively
    /// (an `<ellipse>` percentages resolve against the matching axis).
    Explicit {
        rx: f32,
        ry: f32,
    },
}

/// A single color stop in a gradient.
#[derive(Debug, Clone, PartialEq)]
pub struct ColorStop {
    pub color: Color,
    /// Normalized position (0.0–1.0). None means the position is auto-distributed.
    pub position: Option<f32>,
}

// =========================
//        Cantainer
// =========================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BorderStyle {
    #[default]
    None,
    Solid,
    Dashed,
    Dotted,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BorderColor {
    pub top: Color,
    pub right: Color,
    pub bottom: Color,
    pub left: Color,
}

impl Default for BorderColor {
    fn default() -> Self {
        let c = Color(0, 0, 0, 255);
        Self {
            top: c,
            right: c,
            bottom: c,
            left: c,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct BorderStyles {
    pub top: BorderStyle,
    pub right: BorderStyle,
    pub bottom: BorderStyle,
    pub left: BorderStyle,
}

/// Border radius of a single corner.
///
/// `x` is resolved against the border-box width and `y` against the border-box
/// height (so percentages resolve per-axis per CSS).
#[derive(Debug, Clone, PartialEq)]
pub struct CornerRadius {
    pub x: ui_layout::Length,
    pub y: ui_layout::Length,
}

impl Default for CornerRadius {
    fn default() -> Self {
        Self {
            x: ui_layout::Length::Px(0.0),
            y: ui_layout::Length::Px(0.0),
        }
    }
}

/// Rounded-corner radii of a box. Values are ordered top-left, top-right,
/// bottom-right, bottom-left (matching CSS clockwise order).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct BorderRadius {
    pub top_left: CornerRadius,
    pub top_right: CornerRadius,
    pub bottom_right: CornerRadius,
    pub bottom_left: CornerRadius,
}

/// CSS `clip-path` shape, stored as normalized (0.0–1.0) percentages.
///
/// The renderer resolves these against the element's border-box dimensions
/// to produce a [`crate::engine::renderer_model::Path`] for `PushClip`.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum ClipPath {
    #[default]
    None,
    Circle {
        /// Radius as a fraction of the farthest-side distance.
        radius: f32,
        /// Center X (0.0–1.0, default 0.5).
        center_x: f32,
        /// Center Y (0.0–1.0, default 0.5).
        center_y: f32,
    },
    Ellipse {
        /// Horizontal radius as fraction of box width.
        rx: f32,
        /// Vertical radius as fraction of box height.
        ry: f32,
        center_x: f32,
        center_y: f32,
    },
    Inset {
        top: f32,
        right: f32,
        bottom: f32,
        left: f32,
    },
    Polygon {
        points: Vec<(f32, f32)>,
    },
}

/// Inset side an [`AnchorSpec`] was declared on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnchorInsetSide {
    Top,
    Right,
    Bottom,
    Left,
}

/// Resolved side of an anchor box referenced by `anchor()`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AnchorSide {
    Top,
    Right,
    Bottom,
    Left,
    Center,
    Start,
    End,
    SelfStart,
    SelfEnd,
    /// Same side as the inset property (inside).
    Inside,
    /// Opposite side of the inset property (outside).
    Outside,
    /// `<percentage>` along the relevant axis.
    Percent(f32),
}

/// A parsed `<anchor()>` function used as the value of an inset property.
#[derive(Debug, Clone, PartialEq)]
pub struct AnchorSpec {
    /// Explicit `<dashed-ident>` anchor element, if any.
    pub element: Option<String>,
    pub side: AnchorSide,
    /// Fallback `<length-percentage>` used when the anchor is missing.
    pub fallback: Option<ui_layout::LengthOrAuto>,
}

/// Inline text direction (`direction`), used to resolve logical anchor sides.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Direction {
    #[default]
    Ltr,
    Rtl,
}

/// Writing mode (`writing-mode`), used to resolve logical anchor sides.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WritingMode {
    #[default]
    HorizontalTb,
    VerticalRl,
    VerticalLr,
}

/// CSS Anchor Positioning state for a container.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AnchorStyle {
    /// `anchor-name` — names this element can be referenced by.
    pub anchors: Vec<String>,
    /// `position-anchor` — the default anchor this element positions against.
    pub position_anchor: Option<String>,
    /// `anchor-scope` — limits anchor name lookup scope.
    pub anchor_scope: Option<String>,
    pub top: Option<AnchorSpec>,
    pub right: Option<AnchorSpec>,
    pub bottom: Option<AnchorSpec>,
    pub left: Option<AnchorSpec>,
}

impl AnchorStyle {
    pub fn inset_mut(&mut self, side: AnchorInsetSide) -> &mut Option<AnchorSpec> {
        match side {
            AnchorInsetSide::Top => &mut self.top,
            AnchorInsetSide::Right => &mut self.right,
            AnchorInsetSide::Bottom => &mut self.bottom,
            AnchorInsetSide::Left => &mut self.left,
        }
    }

    pub fn inset(&self, side: AnchorInsetSide) -> Option<&AnchorSpec> {
        match side {
            AnchorInsetSide::Top => self.top.as_ref(),
            AnchorInsetSide::Right => self.right.as_ref(),
            AnchorInsetSide::Bottom => self.bottom.as_ref(),
            AnchorInsetSide::Left => self.left.as_ref(),
        }
    }
}

/// CSS `transform-origin` position within the element's border box.
///
/// Percentages resolve against the border-box width/height.
#[derive(Debug, Clone, PartialEq)]
pub struct TransformOrigin {
    pub x: ui_layout::Length,
    pub y: ui_layout::Length,
}

impl Default for TransformOrigin {
    fn default() -> Self {
        Self {
            x: ui_layout::Length::Percent(50.0),
            y: ui_layout::Length::Percent(50.0),
        }
    }
}

/// One CSS `box-shadow` layer.
#[derive(Debug, Clone, PartialEq)]
pub struct BoxShadow {
    pub offset_x: ui_layout::Length,
    pub offset_y: ui_layout::Length,
    pub blur: ui_layout::Length,
    pub spread: ui_layout::Length,
    pub color: Color,
    pub inset: bool,
}

/// Content-based sizing for one grid column track.
#[derive(Debug, Clone, PartialEq)]
pub enum GridColumnSizing {
    Normal,
    MinContent,
    MaxContent,
    FitContent(ui_layout::LengthOrAuto),
    MinMax(Box<GridColumnSizing>, Box<GridColumnSizing>),
    Repeat(ui_layout::GridRepeat, Vec<GridColumnSizing>),
}

impl Default for GridColumnSizing {
    fn default() -> Self {
        Self::Normal
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ContainerStyle {
    pub cursor: CursorStyle,
    /// The declared ratio before a replaced element's intrinsic size is known.
    pub aspect_ratio: Option<CssAspectRatio>,
    pub object_fit: ObjectFit,
    pub object_position: BackgroundPosition,

    /// The whole background: independent bottom-most color plus image/gradient layers.
    pub background: Background,
    /// Integer stacking level. `None` represents CSS `auto`.
    pub z_index: Option<i32>,
    pub visibility: Visibility,
    /// CSS `opacity` in `[0, 1]`. Applied multiplicatively down the paint tree
    /// (an ancestor's opacity scales every descendant).
    pub opacity: f32,
    pub css_float: CssFloat,
    pub css_clear: CssClear,
    pub border_color: BorderColor,
    pub border_style: BorderStyles,
    pub border_radius: BorderRadius,
    /// Inherited inline content alignment for atomic inline descendants.
    pub text_align: TextAlign,
    /// CSS `clip-path` applied to the element's border box.
    pub clip_path: ClipPath,
    /// CSS `direction` (inherited). Resolves logical anchor sides.
    pub direction: Direction,
    /// CSS `writing-mode` (inherited). Resolves logical anchor sides.
    pub writing_mode: WritingMode,
    /// CSS Anchor Positioning declarations.
    pub anchor: AnchorStyle,
    /// CSS `transform` applied to the element's border box.
    pub transform: Option<AffineTransform>,
    /// CSS `transform-origin` (default `50% 50%`).
    pub transform_origin: TransformOrigin,
    /// CSS `outline-style` (default `none`).
    pub outline_style: BorderStyle,
    /// CSS `outline-width` (default `medium`, 3px).
    pub outline_width: ui_layout::Length,
    /// CSS `outline-color` (default black; `currentColor` resolves at parse time).
    pub outline_color: Color,
    /// CSS `outline-offset` (default 0).
    pub outline_offset: ui_layout::Length,
    /// CSS `box-shadow` layers, first listed = topmost.
    pub box_shadows: Vec<BoxShadow>,
    /// HTML tag name (e.g. "html", "body", "div"), used for canvas background
    /// inheritance (root element → body) and other tag-specific behaviors.
    pub tag: Option<String>,
    /// Named CSS grid column lines and the explicit line indices they denote.
    pub grid_column_lines: Vec<(String, Vec<usize>)>,
    /// Content-based sizing resolved after the layout tree is built.
    pub grid_column_sizing: Vec<GridColumnSizing>,
    /// Named grid-column placement retained until the parent grid is known.
    pub grid_column_start_name: Option<String>,
    pub grid_column_end_name: Option<String>,
}

impl Default for ContainerStyle {
    fn default() -> Self {
        Self {
            cursor: Default::default(),
            aspect_ratio: None,
            object_fit: ObjectFit::Fill,
            object_position: BackgroundPosition::CENTER,
            background: Default::default(),
            z_index: Default::default(),
            visibility: Default::default(),
            opacity: 1.0,
            css_float: Default::default(),
            css_clear: Default::default(),
            border_color: Default::default(),
            border_style: Default::default(),
            border_radius: Default::default(),
            text_align: Default::default(),
            clip_path: Default::default(),
            direction: Default::default(),
            writing_mode: Default::default(),
            anchor: Default::default(),
            transform: None,
            transform_origin: Default::default(),
            outline_style: BorderStyle::None,
            outline_width: ui_layout::Length::Px(3.0),
            outline_color: Color(0, 0, 0, 255),
            outline_offset: ui_layout::Length::Px(0.0),
            box_shadows: Vec::new(),
            tag: None,
            grid_column_lines: Vec::new(),
            grid_column_sizing: Vec::new(),
            grid_column_start_name: None,
            grid_column_end_name: None,
        }
    }
}

// =========================
//           Text
// =========================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TextDecoration {
    #[default]
    None,
    Underline,
    LineThrough,
    Overline,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TextTransform {
    #[default]
    None,
    Uppercase,
    Lowercase,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub enum FontStyle {
    #[default]
    Normal,
    Italic,
    Oblique,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FontWeight(pub u16);

impl FontWeight {
    pub const THIN: Self = Self(100);
    pub const NORMAL: Self = Self(400);
    pub const BOLD: Self = Self(700);
    pub const BLACK: Self = Self(900);
}

impl Default for FontWeight {
    fn default() -> Self {
        Self::NORMAL
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct TextStyle {
    pub text_decoration: TextDecoration,
    pub text_transform: TextTransform,
    pub font_style: FontStyle,
    pub font_weight: FontWeight,
    pub color: Color,
    /// Override color for text-decoration lines.
    /// `None` means use `color` (currentColor).
    pub text_decoration_color: Option<Color>,
    /// Ordered list of font family names (CSS `font-family`).
    /// The first available font is used as primary; glyphs missing from it
    /// fall back to subsequent families. Generic families (e.g. "sans-serif")
    /// are resolved by the text engine.
    pub font_families: Vec<String>,
}

impl Default for TextStyle {
    fn default() -> Self {
        Self {
            text_decoration: TextDecoration::default(),
            text_transform: TextTransform::default(),
            font_style: FontStyle::default(),
            font_weight: FontWeight::default(),
            color: Color::default(),
            text_decoration_color: None,
            font_families: vec!["sans-serif".to_string()],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TextAlign {
    #[default]
    Left,
    Center,
    Right,
}

/// Line-height representation that preserves raw values for inheritance.
///
/// - `Normal` — keyword `normal`, resolved per element's font_size
/// - `Number(f)` — unitless factor (e.g. 1.5), re-resolved per child's font_size
/// - `Px(px)` — absolute pixel value (from `<length>`, `<percentage>`, `calc()`)
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub enum LineHeight {
    #[default]
    Normal,
    Number(f32),
    Px(f32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VerticalAlign {
    #[default]
    Baseline,
    Sub,
    Super,
    Top,
    Bottom,
    Middle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WhiteSpace {
    #[default]
    Normal,
    Nowrap,
    Pre,
    PreWrap,
    PreLine,
    BreakSpaces,
}

#[derive(Debug, Copy, Clone, PartialEq)]
pub struct TextFlowStyle {
    pub font_size: f32,
    pub text_align: TextAlign,
    pub line_height: LineHeight,
    pub vertical_align: VerticalAlign,
    pub white_space: WhiteSpace,
}

impl Default for TextFlowStyle {
    fn default() -> Self {
        Self {
            font_size: 16.0,
            text_align: Default::default(),
            line_height: Default::default(),
            vertical_align: Default::default(),
            white_space: Default::default(),
        }
    }
}

/// Pointer interaction state passed into layout/style resolution.
///
/// Paths are stored root-to-target and may contain duplicate-free DOM
/// snapshot node ids for the hit target and its ancestors.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InteractionState {
    pub hovered_path: Vec<NodeId>,
    pub active_path: Vec<NodeId>,
}
