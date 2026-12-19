//! CSSの値を表す構造体と列挙型

pub type CssIdent = smol_str::SmolStr;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Unit {
    Px,
    Cm,
    Mm,
    In,
    Pt,
    Pc,

    Em,
    Rem,

    Percent,

    Vw,
    Vh,
    Vmin,
    Vmax,

    Deg,
    Rad,
    Grad,
    Turn,

    S,
    Ms,

    Fr,
    Unknown,
}

/// The separator between CSS values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValueSeparator {
    /// A comma (`,`) separator.
    Comma,
    /// A whitespace separator.
    Space,
    /// No separator.
    None,
}

/// A CSS value paired with its following separator.
#[derive(Debug, Clone, PartialEq)]
pub struct SeparatedCssValue {
    /// The CSS value.
    pub value: CssValue,
    /// The separator following this value.
    pub separator: ValueSeparator,
}

/// A sequence of CSS values with their separators.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SeparatedCssValues(pub Vec<SeparatedCssValue>);

/// Creates a `SeparatedCssValues` from CSS-like value syntax.
///
/// Separators are inferred from the syntax:
/// - Whitespace (or adjacent values): `ValueSeparator::Space`
/// - `,`: `ValueSeparator::Comma`
/// - `/`: `ValueSeparator::None`
///
/// The last value always receives `ValueSeparator::None`.
/// Nested lists can be expressed using brackets.
///
/// > [!NOTE]
/// > You need to "use" these types.
/// > CssValue, SeparatedCssValues, SeparatedCssValue, ValueSeparator
///
/// # Example
/// ```ignore
/// separated_css_values!(
///     Length(8.0, Unit::Px)
///     Keyword("+")
///     List[
///         Number(12.0)
///         Keyword("-")
///         Number(8.0)
///     ]
/// )
/// ```
#[macro_export]
macro_rules! separated_css_values {
    // Parse a nested list.
    (@value List [$($values:tt)*]) => {
        CssValue::List(
            $crate::separated_css_values!($($values)*)
        )
    };

    // Parse a keyword.
    (@value Keyword ($($args:tt)*)) => {
        CssValue::Keyword($($args)*.into())
    };

    // Parse a string.
    (@value String ($($args:tt)*)) => {
        CssValue::String($($args)*.into())
    };

    // Parse a regular CSS value.
    (@value $variant:ident ($($args:tt)*)) => {
        CssValue::$variant($($args)*)
    };

    // Value followed by a comma.
    (@parse $values:ident; $variant:ident $args:tt, $($rest:tt)+) => {{
        $values.push(SeparatedCssValue {
            value: $crate::separated_css_values!(@value $variant $args),
            separator: ValueSeparator::Comma,
        });
        $crate::separated_css_values!(@parse $values; $($rest)+);
    }};

    // Value followed by a slash.
    (@parse $values:ident; $variant:ident $args:tt / $($rest:tt)+) => {{
        $values.push(SeparatedCssValue {
            value: $crate::separated_css_values!(@value $variant $args),
            separator: ValueSeparator::None,
        });
        $crate::separated_css_values!(@parse $values; $($rest)+);
    }};

    // Value followed by another value.
    (@parse $values:ident; $variant:ident $args:tt $($rest:tt)+) => {{
        $values.push(SeparatedCssValue {
            value: $crate::separated_css_values!(@value $variant $args),
            separator: ValueSeparator::Space,
        });
        $crate::separated_css_values!(@parse $values; $($rest)+);
    }};

    // Last value.
    (@parse $values:ident; $variant:ident $args:tt) => {{
        $values.push(SeparatedCssValue {
            value: $crate::separated_css_values!(@value $variant $args),
            separator: ValueSeparator::None,
        });
    }};

    // Empty input.
    (@parse $values:ident;) => {};

    // Public entry point.
    ($($values:tt)*) => {{
        let mut values = Vec::new();
        $crate::separated_css_values!(@parse values; $($values)*);
        SeparatedCssValues::new(values)
    }};
}

/// Creates a pattern matching `SeparatedCssValues`.
///
/// Values are matched in order, with an exact length match.
/// Separators are ignored by default.
///
/// Nested lists can be expressed using brackets.
///
/// # Example
/// ```ignore
/// match values.as_slice() {
///     separated_css_values_pat![
///         Length(_, Unit::Px)
///         Keyword("auto")
///     ] => {}
///     _ => {}
/// }
/// ```
#[macro_export]
macro_rules! separated_css_values_pat {
    // Match a nested list.
    (@value List [$($values:tt)*]) => {
        $crate::engine::css::values::CssValue::List(
            $crate::separated_css_values_pat!($($values)*)
        )
    };

    // Match a regular CSS value.
    (@value $variant:ident ($($args:tt)*)) => {
        $crate::engine::css::values::CssValue::$variant($($args)*)
    };

    // Match a value with comma separator.
    (@parse [$($values:pat,)*] ; $variant:ident($($args:tt)*), $($rest:tt)+) => {
        $crate::separated_css_values_pat! {
            @parse [
                $($values,)*
                $crate::engine::css::values::SeparatedCssValue {
                    value: $crate::separated_css_values_pat!(@value $variant ($($args)*)),
                    separator: $crate::engine::css::values::ValueSeparator::Comma,
                },
            ] ; $($rest)+
        }
    };

    // Match a value with any separator.
    (@parse [$($values:pat,)*] ; $variant:ident($($args:tt)*) / $($rest:tt)+) => {
        $crate::separated_css_values_pat! {
            @parse [
                $($values,)*
                $crate::engine::css::values::SeparatedCssValue {
                    value: $crate::separated_css_values_pat!(@value $variant ($($args)*)),
                    separator: $crate::engine::css::values::ValueSeparator::None,
                },
            ] ; $($rest)+
        }
    };

    // Match a value with another separator.
    (@parse [$($values:pat,)*] ; $variant:ident($($args:tt)*) $($rest:tt)+) => {
        $crate::separated_css_values_pat! {
            @parse [
                $($values,)*
                $crate::engine::css::values::SeparatedCssValue {
                    value: $crate::separated_css_values_pat!(@value $variant ($($args)*)),
                    separator: $crate::engine::css::values::ValueSeparator::Space,
                },
            ] ; $($rest)+
        }
    };

    // ===========================

    // Match a value with comma separator.
    (@parse [$($values:pat,)*] ; $variant:ident, $($rest:tt)+) => {
        $crate::separated_css_values_pat! {
            @parse [
                $($values,)*
                $crate::engine::css::values::SeparatedCssValue {
                    value: $variant,
                    separator: $crate::engine::css::values::ValueSeparator::Comma,
                },
            ] ; $($rest)+
        }
    };

    // Match a value with any separator.
    (@parse [$($values:pat,)*] ; $variant:ident / $($rest:tt)+) => {
        $crate::separated_css_values_pat! {
            @parse [
                $($values,)*
                $crate::engine::css::values::SeparatedCssValue {
                    value: $variant,
                    separator: $crate::engine::css::values::ValueSeparator::None,
                },
            ] ; $($rest)+
        }
    };

    // Match the last value.
    (@parse [$($values:pat,)*] ; $variant:ident($($args:tt)*)) => {
        [
            $($values,)*
            $crate::engine::css::values::SeparatedCssValue {
                value: $crate::separated_css_values_pat!(@value $variant ($($args)*)),
                separator: _,
            }
        ]
    };

    // Match the last value.
    (@parse [$($values:pat,)*] ; $variant:ident) => {
        [
            $($values,)*
            $crate::engine::css::values::SeparatedCssValue {
                value: $variant,
                separator: _,
            }
        ]
    };

    // Match a value with another separator.
    (@parse [$($values:pat,)*] ; $variant:ident $($rest:tt)+) => {
        $crate::separated_css_values_pat! {
            @parse [
                $($values,)*
                $crate::engine::css::values::SeparatedCssValue {
                    value: $variant,
                    separator: $crate::engine::css::values::ValueSeparator::Space,
                },
            ] ; $($rest)+
        }
    };

    // Empty input.
    (@parse [$($values:pat,)*] ;) => {
        [$($values,)*]
    };

    // Public entry point.
    ($($values:tt)*) => {
        $crate::separated_css_values_pat!(@parse [] ; $($values)*)
    };
}

impl SeparatedCssValues {
    pub fn as_separated_slice(&self) -> &[SeparatedCssValue] {
        &self.0
    }

    pub fn push(&mut self, value: CssValue, separator: ValueSeparator) {
        self.0.push(SeparatedCssValue { value, separator })
    }

    pub fn new(values: Vec<SeparatedCssValue>) -> Self {
        Self(values)
    }

    pub fn empty() -> Self {
        Self(vec![])
    }

    pub fn single(value: CssValue) -> Self {
        Self(vec![SeparatedCssValue {
            value,
            separator: ValueSeparator::None,
        }])
    }

    pub fn space(values: Vec<CssValue>) -> Self {
        Self::new_with_separator(values, ValueSeparator::Space)
    }

    pub fn comma(values: Vec<CssValue>) -> Self {
        Self::new_with_separator(values, ValueSeparator::Comma)
    }

    pub fn new_with_separator(value: Vec<CssValue>, separator: ValueSeparator) -> Self {
        let mut value = value
            .into_iter()
            .map(|v| SeparatedCssValue {
                value: v,
                separator,
            })
            .collect::<Vec<SeparatedCssValue>>();

        if let Some(v) = value.last_mut() {
            v.separator = ValueSeparator::None
        }

        Self(value)
    }

    pub fn try_as_single(&self) -> Option<&CssValue> {
        if self.len() == 1 { self.first() } else { None }
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn first(&self) -> Option<&CssValue> {
        self.0.first().map(|item| &item.value)
    }

    pub fn last(&self) -> Option<&CssValue> {
        self.0.last().map(|item| &item.value)
    }

    pub fn get(&self, index: usize) -> Option<&CssValue> {
        self.0.get(index).map(|item| &item.value)
    }

    pub fn prefix(&self, index: usize) -> Self {
        let mut items = self.0[0..index].to_vec();
        if let Some(last) = items.last_mut() {
            last.separator = ValueSeparator::None;
        }
        Self(items)
    }

    pub fn suffix(&self, index: usize) -> Self {
        Self(self.0[index..].into())
    }

    pub fn iter(&self) -> impl Iterator<Item = &CssValue> + '_ {
        self.0.iter().map(|item| &item.value)
    }

    pub fn iter_mut(&mut self) -> impl Iterator<Item = &mut CssValue> + '_ {
        self.0.iter_mut().map(|item| &mut item.value)
    }

    pub fn try_map<F>(&self, mut f: F) -> Option<Self>
    where
        F: FnMut(&CssValue) -> Option<CssValue>,
    {
        Some(Self(
            self.0
                .iter()
                .map(|item| {
                    Some(SeparatedCssValue {
                        value: f(&item.value)?,
                        separator: item.separator,
                    })
                })
                .collect::<Option<Vec<_>>>()?,
        ))
    }

    /// Split into groups at `separator`. The separator stays at the end of
    /// the group it terminates.
    pub fn split_by(
        &self,
        separator: ValueSeparator,
    ) -> impl Iterator<Item = &[SeparatedCssValue]> {
        self.0
            .split_inclusive(move |item| item.separator == separator)
    }

    pub fn comma_groups(&self) -> impl Iterator<Item = &[SeparatedCssValue]> {
        self.split_by(ValueSeparator::Comma)
    }
}

impl std::ops::Index<usize> for SeparatedCssValues {
    type Output = CssValue;
    fn index(&self, index: usize) -> &Self::Output {
        &self.0[index].value
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum CssValue {
    Keyword(CssIdent), // e.g. auto, none
    Length(f32, Unit), // e.g. 10px
    Number(f32),       // e.g. 1.5
    String(String),    // e.g. "http"
    Color(String),     // e.g. #fff, #1f1f11
    /// e.g. `rgb(255,0,0)`.
    Function(String, SeparatedCssValues),
    List(SeparatedCssValues), // e.g. 100px auto
}

impl CssValue {
    /// Colorの文字列からRGBAタプルを返す
    pub fn to_rgba_tuple(&self) -> Option<(u8, u8, u8, u8)> {
        match self {
            CssValue::Color(s) => parse_color(&format!("#{}", s)),
            _ => None,
        }
    }
}

/// CSS color functions supported by `resolve_css_color`.
pub const CSS_COLOR_FUNCTIONS: &[&str] = &[
    "rgb",
    "rgba",
    "hsl",
    "hsla",
    "hwb",
    "lab",
    "light-dark",
    "color-mix",
];

/// Whether `name` is a supported CSS color function (case-insensitive).
pub fn is_css_color_function(name: &str) -> bool {
    CSS_COLOR_FUNCTIONS
        .iter()
        .any(|function| name.eq_ignore_ascii_case(function))
}

/// Whether a `CssValue` could possibly resolve to a `<color>`.
///
/// Keywords are included because CSS named colors are keywords. Used to
/// avoid calling the color resolver (and logging errors) on values that
/// cannot be colors, such as numbers or transform functions.
pub fn could_be_css_color(value: &CssValue) -> bool {
    match value {
        CssValue::Color(_) => true,
        CssValue::Keyword(_) => true,
        CssValue::Function(name, _) => is_css_color_function(name),
        _ => false,
    }
}

/// CSS length units supported by `resolve_length`.
pub const CSS_LENGTH_UNITS: &[Unit] = &[
    Unit::Px,
    Unit::Cm,
    Unit::Mm,
    Unit::In,
    Unit::Pt,
    Unit::Pc,
    Unit::Em,
    Unit::Rem,
    Unit::Percent,
    Unit::Vw,
    Unit::Vh,
    Unit::Vmin,
    Unit::Vmax,
];

/// Whether `unit` is a supported CSS length unit.
pub fn is_css_length_unit(unit: Unit) -> bool {
    CSS_LENGTH_UNITS.contains(&unit)
}

/// CSS math functions that can resolve to a `<length>`.
pub const CSS_LENGTH_FUNCTIONS: &[&str] = &[
    "calc", "min", "max", "clamp", "round", "abs", "mod", "rem", "hypot",
];

/// Whether `name` is a supported CSS length function (case-insensitive).
pub fn is_css_length_function(name: &str) -> bool {
    CSS_LENGTH_FUNCTIONS
        .iter()
        .any(|function| name.eq_ignore_ascii_case(function))
}

/// Whether a `CssValue` could possibly resolve to a `<length>`.
///
/// Includes length units, unitless zero, and math functions that can yield
/// a length. Used to avoid calling the length resolver on unrelated values.
pub fn could_be_css_length(value: &CssValue) -> bool {
    match value {
        CssValue::Length(_, unit) => is_css_length_unit(*unit),
        CssValue::Number(0.0) => true,
        CssValue::Function(name, _) => is_css_length_function(name),
        _ => false,
    }
}

impl Unit {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Unit::Px => "px",
            Unit::Cm => "cm",
            Unit::Mm => "mm",
            Unit::In => "in",
            Unit::Pt => "pt",
            Unit::Pc => "pc",

            Unit::Em => "em",
            Unit::Rem => "rem",

            Unit::Percent => "%",

            Unit::Vw => "vw",
            Unit::Vh => "vh",
            Unit::Vmin => "vmin",
            Unit::Vmax => "vmax",

            Unit::Deg => "deg",
            Unit::Rad => "rad",
            Unit::Grad => "grad",
            Unit::Turn => "turn",

            Unit::S => "s",
            Unit::Ms => "ms",

            Unit::Fr => "fr",
            Unit::Unknown => "unknown",
        }
    }
}

/// Renders values back to their CSS source text, e.g. `10px`, `rgb(1, 2, 3)`
/// or `100px auto`. Used by the DevTools style panels.
impl std::fmt::Display for CssValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CssValue::Keyword(keyword) => f.write_str(keyword),
            CssValue::Length(value, unit) => write!(f, "{value}{}", unit.as_str()),
            CssValue::Number(value) => write!(f, "{value}"),
            CssValue::String(value) => write!(f, "\"{value}\""),
            CssValue::Color(value) => write!(f, "#{value}"),
            CssValue::Function(name, arguments) => {
                // Colour functions serialize with commas regardless of the
                // source syntax: `rgb(1 2 3)` and `rgb(1, 2, 3)` both read back
                // as `rgb(1, 2, 3)`, matching CSSOM computed values.
                let is_color_function = matches!(name.as_str(), "rgb" | "rgba" | "hsl" | "hsla");
                let arguments = if is_color_function {
                    arguments
                        .iter()
                        .map(CssValue::to_string)
                        .collect::<Vec<_>>()
                        .join(", ")
                } else {
                    arguments.to_string()
                };
                write!(f, "{name}({arguments})")
            }
            CssValue::List(values) => write!(f, "{values}"),
        }
    }
}

impl std::fmt::Display for SeparatedCssValues {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for item in &self.0 {
            write!(f, "{}", item.value)?;
            match item.separator {
                ValueSeparator::Comma => f.write_str(", ")?,
                ValueSeparator::Space => f.write_str(" ")?,
                ValueSeparator::None => {}
            }
        }
        Ok(())
    }
}

/// 簡易カラー文字列パーサ
fn parse_color(s: &str) -> Option<(u8, u8, u8, u8)> {
    let s = s.trim();
    if let Some(hex) = s.strip_prefix('#') {
        match hex.len() {
            3 => {
                // #RGB
                let r = u8::from_str_radix(&hex[0..1].repeat(2), 16).ok()?;
                let g = u8::from_str_radix(&hex[1..2].repeat(2), 16).ok()?;
                let b = u8::from_str_radix(&hex[2..3].repeat(2), 16).ok()?;
                Some((r, g, b, 255))
            }
            4 => {
                // #RGBA
                let r = u8::from_str_radix(&hex[0..1].repeat(2), 16).ok()?;
                let g = u8::from_str_radix(&hex[1..2].repeat(2), 16).ok()?;
                let b = u8::from_str_radix(&hex[2..3].repeat(2), 16).ok()?;
                let a = u8::from_str_radix(&hex[3..4].repeat(2), 16).ok()?;
                Some((r, g, b, a))
            }
            6 => {
                // #RRGGBB
                let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
                let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
                let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
                Some((r, g, b, 255))
            }
            8 => {
                // #RRGGBBAA
                let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
                let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
                let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
                let a = u8::from_str_radix(&hex[6..8], 16).ok()?;
                Some((r, g, b, a))
            }
            _ => None,
        }
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_invalid_returns_none() {
        // Wrong length
        assert_eq!(CssValue::Color("".into()).to_rgba_tuple(), None);
        assert_eq!(CssValue::Color("a".into()).to_rgba_tuple(), None);
        assert_eq!(CssValue::Color("aa".into()).to_rgba_tuple(), None);
        assert_eq!(CssValue::Color("aaaaa".into()).to_rgba_tuple(), None);
        assert_eq!(CssValue::Color("aaaaaaa".into()).to_rgba_tuple(), None);
        assert_eq!(CssValue::Color("aaaaaaaaa".into()).to_rgba_tuple(), None);
        // Non-hex characters (parse_color uses from_str_radix with base 16)
        assert_eq!(CssValue::Color("zzz".into()).to_rgba_tuple(), None);
        assert_eq!(CssValue::Color("gggggg".into()).to_rgba_tuple(), None);
    }

    #[test]
    fn to_rgba_tuple_non_color_returns_none() {
        assert_eq!(CssValue::Keyword("red".into()).to_rgba_tuple(), None);
        assert_eq!(CssValue::Length(10.0, Unit::Px).to_rgba_tuple(), None);
        assert_eq!(CssValue::Number(1.0).to_rgba_tuple(), None);
        assert_eq!(CssValue::String("#fff".into()).to_rgba_tuple(), None);
        assert_eq!(
            CssValue::Function("rgb".into(), SeparatedCssValues::default()).to_rgba_tuple(),
            None
        );
    }

    #[test]
    fn prefix_clears_trailing_separator() {
        let values = SeparatedCssValues::new_with_separator(
            vec![
                CssValue::Length(4.0, Unit::Px),
                CssValue::Length(8.0, Unit::Px),
                CssValue::Keyword("important".into()),
            ],
            ValueSeparator::Space,
        );
        let prefix = values.prefix(2);
        assert_eq!(prefix.as_separated_slice().len(), 2);
        assert_eq!(
            prefix.as_separated_slice()[0].separator,
            ValueSeparator::Space
        );
        assert_eq!(
            prefix.as_separated_slice()[1].separator,
            ValueSeparator::None
        );
        assert_eq!(prefix.to_string(), "4px 8px");
    }

    #[test]
    fn display_renders_css_source_text() {
        assert_eq!(CssValue::Length(10.0, Unit::Px).to_string(), "10px");
        assert_eq!(CssValue::Length(1.5, Unit::Percent).to_string(), "1.5%");
        assert_eq!(CssValue::Number(0.75).to_string(), "0.75");
        assert_eq!(CssValue::Keyword("auto".into()).to_string(), "auto");
        assert_eq!(CssValue::Color("fff".into()).to_string(), "#fff");
        assert_eq!(CssValue::String("a b".into()).to_string(), "\"a b\"");
        assert_eq!(
            CssValue::Function(
                "rgb".into(),
                SeparatedCssValues::new_with_separator(
                    vec![
                        CssValue::Number(255.0),
                        CssValue::Number(0.0),
                        CssValue::Number(0.0),
                    ],
                    crate::engine::css::values::ValueSeparator::Comma,
                )
            )
            .to_string(),
            "rgb(255, 0, 0)"
        );
        assert_eq!(
            CssValue::List(SeparatedCssValues::new_with_separator(
                vec![
                    CssValue::Length(100.0, Unit::Px),
                    CssValue::Keyword("auto".into())
                ],
                crate::engine::css::values::ValueSeparator::Space,
            ))
            .to_string(),
            "100px auto"
        );
    }
}
