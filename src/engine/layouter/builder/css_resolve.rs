use super::args::{ArgResolver, CssGroupCursor, ParseError};
use crate::engine::css::values::{
    CssValue, SeparatedCssValue, SeparatedCssValues, Unit, ValueSeparator,
};
use crate::engine::layouter::types::{GridColumnSizing, TextFlowStyle};
use crate::separated_css_values_pat;
use ui_layout::{
    GridPlacement, GridPlacementEnd, GridRepeat, GridTrack, Length, LengthOrAuto, RoundingStrategy,
};

/// Extract font family names from a `font-family` CSS value.
///
/// Accepts a single keyword/string or a comma-separated list.
pub fn extract_font_families(value: &SeparatedCssValues) -> Vec<String> {
    let mut families = Vec::new();
    for item in value.iter() {
        let name = match item {
            CssValue::Keyword(k) => k.to_string(),
            CssValue::String(s) => s.clone(),
            _ => continue,
        };
        if !name.is_empty() {
            families.push(name);
        }
    }
    families
}

/// Resolve one component value to LengthOrAuto.
pub fn resolve_css_len_auto_value(
    name: &str,
    css_len: &CssValue,
    text_flow_style: &TextFlowStyle,
) -> Option<LengthOrAuto> {
    match css_len {
        CssValue::Keyword(s) if s == "auto" => Some(LengthOrAuto::Auto),
        _ => resolve_css_len(name, css_len, text_flow_style).map(|l| l.into()),
    }
}

/// Resolve a CSS value sequence to LengthOrAuto.
pub fn resolve_css_len_auto(
    name: &str,
    css_len: &SeparatedCssValues,
    text_flow_style: &TextFlowStyle,
) -> Option<LengthOrAuto> {
    match css_len.as_separated_slice() {
        [] => None,
        [item] => resolve_css_len_auto_value(name, &item.value, text_flow_style),
        _ => calc_value_to_length(
            name,
            resolve_calc_values(name, css_len.as_separated_slice(), text_flow_style)?,
        )
        .map(LengthOrAuto::Length),
    }
}

pub fn one_or_two_values(value: &SeparatedCssValues) -> Option<(&CssValue, &CssValue)> {
    match value.as_separated_slice() {
        [item] => Some((&item.value, &item.value)),
        [first, second] => Some((&first.value, &second.value)),
        _ => None,
    }
}

pub fn resolve_font_size_px(length: &Length, inherited_size: f32) -> Option<f32> {
    match length {
        Length::Px(value) => Some(*value),
        Length::Percent(value) => Some(*value * inherited_size / 100.0),
        Length::Clamp { min, val, max } => {
            let minimum = resolve_font_size_px(min, inherited_size)?;
            let maximum = resolve_font_size_px(max, inherited_size)?;
            let preferred = resolve_font_size_px(val, inherited_size).unwrap_or(maximum);
            Some(preferred.clamp(minimum, maximum))
        }
        Length::Min(left, right) => Some(
            resolve_font_size_px(left, inherited_size)?
                .min(resolve_font_size_px(right, inherited_size)?),
        ),
        Length::Max(left, right) => Some(
            resolve_font_size_px(left, inherited_size)?
                .max(resolve_font_size_px(right, inherited_size)?),
        ),
        Length::Add(left, right) => Some(
            resolve_font_size_px(left, inherited_size)?
                + resolve_font_size_px(right, inherited_size)?,
        ),
        Length::Sub(left, right) => Some(
            resolve_font_size_px(left, inherited_size)?
                - resolve_font_size_px(right, inherited_size)?,
        ),
        Length::Mul(value, factor) => Some(resolve_font_size_px(value, inherited_size)? * factor),
        Length::Div(value, factor) if *factor != 0.0 => {
            Some(resolve_font_size_px(value, inherited_size)? / factor)
        }
        Length::Vw(_) | Length::Vh(_) | Length::Div(_, _) => None,
        Length::Round {
            strategy,
            value,
            step,
        } => {
            let value_px = resolve_font_size_px(value.as_ref(), inherited_size)?;
            let step_px = resolve_font_size_px(step.as_ref(), inherited_size)?;
            if step_px == 0.0 {
                None
            } else {
                Some(round_to_step(*strategy, value_px, step_px))
            }
        }
    }
}

/// Snaps `value` to a multiple of `step` following the CSS `round()` definition.
///
/// The two multiples of `abs(step)` that bracket `value` are computed directly
/// rather than rounding `value / step`. The two are not equivalent for a
/// negative step: `nearest` ties resolve to the numerically larger multiple, so
/// `round(15px, -10px)` is `20px` and not the `10px` that rounding the quotient
/// would produce.
///
/// This mirrors `ui_layout`'s own resolution of [`Length::Round`] so that
/// values resolved eagerly (font sizes, gradient stop fractions) stay
/// consistent with values the layout pass resolves later.
pub(super) fn round_to_step(strategy: RoundingStrategy, value: f32, step: f32) -> f32 {
    let magnitude = step.abs();
    let lower = (value / magnitude).floor() * magnitude;

    // A value that is already an exact multiple of the step resolves to itself
    // under every strategy, so `up` and `to-zero` must not nudge it off.
    if value == lower {
        return value;
    }

    let upper = lower + magnitude;
    match strategy {
        RoundingStrategy::Nearest => {
            if value - lower < upper - value {
                lower
            } else {
                upper
            }
        }
        RoundingStrategy::Up => upper,
        RoundingStrategy::Down => lower,
        RoundingStrategy::ToZero => {
            if value > 0.0 {
                lower
            } else {
                upper
            }
        }
    }
}

/// calc() の評価結果。型 (number / length / angle) を保持する。
#[derive(Debug, Clone, PartialEq)]
pub enum CalcValue {
    Number(f32),
    Length(Length),
    /// 角度。正規化済みの度数 (deg) で保持する。
    Angle(f32),
}

pub(crate) fn resolve_length_from_unit(
    name: &str,
    v: f32,
    unit: &Unit,
    text_flow_style: &TextFlowStyle,
) -> Option<Length> {
    match unit {
        Unit::Px => Some(Length::Px(v)),
        Unit::Em => Some(Length::Px(text_flow_style.font_size * v)),
        Unit::Rem => Some(Length::Px(16.0 * v)), // Stub
        Unit::Percent => Some(Length::Percent(v)),
        Unit::Vw => Some(Length::Vw(v)),
        Unit::Vh => Some(Length::Vh(v)),

        // CSS 2.2 §6.4: 1px = 1/96in, so physical units map to fixed pixel values.
        Unit::In => Some(Length::Px(v * 96.0)),
        Unit::Cm => Some(Length::Px(v * 96.0 / 2.54)),
        Unit::Mm => Some(Length::Px(v * 96.0 / 25.4)),
        Unit::Pt => Some(Length::Px(v * 96.0 / 72.0)),
        Unit::Pc => Some(Length::Px(v * 96.0 / 6.0)),

        Unit::Vmin => Some(Length::Min(
            Box::new(Length::Vw(v)),
            Box::new(Length::Vh(v)),
        )),
        Unit::Vmax => Some(Length::Max(
            Box::new(Length::Vw(v)),
            Box::new(Length::Vh(v)),
        )),

        Unit::Deg | Unit::Rad | Unit::Grad | Unit::Turn => {
            log::error!(
                target: "Layouter",
                "Unexpected angle unit for `{}` (expected length)",
                name
            );
            None
        }
        Unit::S | Unit::Ms => {
            log::error!(
                target: "Layouter",
                "Unexpected time unit for `{}` (expected length)",
                name
            );
            None
        }
        Unit::Fr => {
            log::error!(
                target: "Layouter",
                "Unexpected fr unit for `{}` (expected length)",
                name
            );
            None
        }
        Unit::Unknown => {
            log::warn!(
                target: "Layouter",
                "Unknown CSS unit for `{}`, treating as unsupported", name
            );
            None
        }
    }
}

fn calc_combine(name: &str, op: &CssValue, left: CalcValue, right: CalcValue) -> Option<CalcValue> {
    match op {
        CssValue::Keyword(o) if o == "+" => match (left, right) {
            (CalcValue::Number(x), CalcValue::Number(y)) => Some(CalcValue::Number(x + y)),
            (CalcValue::Length(x), CalcValue::Length(y)) => {
                Some(CalcValue::Length(Length::Add(Box::new(x), Box::new(y))))
            }
            (CalcValue::Angle(x), CalcValue::Angle(y)) => Some(CalcValue::Angle(x + y)),
            _ => {
                log::error!(
                    target: "Layouter",
                    "Cannot add these operands in calc() for `{}`",
                    name
                );
                None
            }
        },
        CssValue::Keyword(o) if o == "-" => match (left, right) {
            (CalcValue::Number(x), CalcValue::Number(y)) => Some(CalcValue::Number(x - y)),
            (CalcValue::Length(x), CalcValue::Length(y)) => {
                Some(CalcValue::Length(Length::Sub(Box::new(x), Box::new(y))))
            }
            (CalcValue::Angle(x), CalcValue::Angle(y)) => Some(CalcValue::Angle(x - y)),
            _ => {
                log::error!(
                    target: "Layouter",
                    "Cannot subtract these operands in calc() for `{}`",
                    name
                );
                None
            }
        },
        CssValue::Keyword(o) if o == "*" => match (left, right) {
            (CalcValue::Number(x), CalcValue::Number(y)) => Some(CalcValue::Number(x * y)),
            (CalcValue::Number(x), CalcValue::Length(y)) => {
                Some(CalcValue::Length(Length::Mul(Box::new(y), x)))
            }
            (CalcValue::Length(x), CalcValue::Number(y)) => {
                Some(CalcValue::Length(Length::Mul(Box::new(x), y)))
            }
            (CalcValue::Number(x), CalcValue::Angle(y)) => Some(CalcValue::Angle(x * y)),
            (CalcValue::Angle(x), CalcValue::Number(y)) => Some(CalcValue::Angle(x * y)),
            _ => {
                log::error!(
                    target: "Layouter",
                    "Cannot multiply these operands in calc() for `{}`",
                    name
                );
                None
            }
        },
        CssValue::Keyword(o) if o == "/" => match (left, right) {
            (CalcValue::Number(_), CalcValue::Number(0.0))
            | (CalcValue::Length(_), CalcValue::Number(0.0))
            | (CalcValue::Angle(_), CalcValue::Number(0.0)) => {
                log::error!(
                    target: "Layouter",
                    "Division by zero in calc() for `{}`",
                    name
                );
                None
            }
            (CalcValue::Number(x), CalcValue::Number(y)) => Some(CalcValue::Number(x / y)),
            (CalcValue::Length(x), CalcValue::Number(y)) => {
                Some(CalcValue::Length(Length::Div(Box::new(x), y)))
            }
            (CalcValue::Angle(x), CalcValue::Number(y)) => Some(CalcValue::Angle(x / y)),
            _ => {
                log::error!(
                    target: "Layouter",
                    "Cannot divide by this operand in calc() for `{}`",
                    name
                );
                None
            }
        },
        _ => {
            log::error!(target: "Layouter", "Unknown operator in calc() for `{}`: {:?}{:?}{:?}", name, left, op, right);
            None
        }
    }
}

/// Resolve one comma-separated argument group as an arithmetic expression.
fn resolve_arg_group(
    name: &str,
    group: &[SeparatedCssValue],
    text_flow_style: &TextFlowStyle,
) -> Option<CalcValue> {
    match group {
        [item] => resolve_css_calc_value(name, &item.value, text_flow_style),
        _ => resolve_calc_values(name, group, text_flow_style),
    }
}

impl ArgResolver for CalcValue {
    fn resolve(
        name: &str,
        text_flow_style: &TextFlowStyle,
        group: &[SeparatedCssValue],
    ) -> Option<Self> {
        resolve_arg_group(name, group, text_flow_style)
    }
}

impl ArgResolver for RoundingStrategy {
    fn resolve(
        _name: &str,
        _text_flow_style: &TextFlowStyle,
        group: &[SeparatedCssValue],
    ) -> Option<Self> {
        match group {
            separated_css_values_pat![Keyword(keyword)] => parse_rounding_strategy(keyword),
            _ => None,
        }
    }
}

/// 数値オペランド群の型統一結果。
///
/// 全オペランドが `<number>` なら [`OperandMode::Numbers`] に、それ以外は
/// [`OperandMode::Lengths`] に統一される (bare `0` は `<length>` として扱う)。
/// number/length の混在や非0の数値はエラーになる。
enum OperandMode {
    Numbers(Vec<f32>),
    Lengths(Vec<Length>),
}

/// Resolve a list of [`CalcValue`]s into a uniform operand mode, applying the
/// "bare `0` counts as a `<length>`" coercion shared by `min()`/`max()`/
/// `clamp()`/`round()` and logging on any other number/length mismatch.
fn unify_operands(name: &str, fn_name: &str, values: Vec<CalcValue>) -> Option<OperandMode> {
    if values.iter().all(|v| matches!(v, CalcValue::Number(_))) {
        return Some(OperandMode::Numbers(
            values
                .into_iter()
                .map(|v| match v {
                    CalcValue::Number(n) => n,
                    _ => unreachable!(),
                })
                .collect(),
        ));
    }

    let mut lengths = Vec::with_capacity(values.len());
    for value in values {
        match value {
            CalcValue::Length(l) => lengths.push(l),
            // A bare `0` is a valid <length>, as for min()/clamp().
            CalcValue::Number(0.0) => lengths.push(Length::Px(0.0)),
            CalcValue::Number(n) => {
                log::error!(
                    target: "Layouter",
                    "Invalid operand for {fn_name}() in `{}` (expected length): {}",
                    name,
                    n
                );
                return None;
            }
            CalcValue::Angle(deg) => {
                // min()/max()/clamp()/round() only feed length consumers.
                log::error!(
                    target: "Layouter",
                    "Angle operand for {fn_name}() in `{}` is not supported: {}",
                    name,
                    deg
                );
                return None;
            }
        }
    }
    Some(OperandMode::Lengths(lengths))
}

/// Bridge a [`ParseError`] from `parse_args!` to the CSS-layer error log.
///
/// Only arity failures are reported; resolver/operand failures are silent.
fn report_parse_error(err: &ParseError, fn_name: &str, name: &str) {
    match err {
        ParseError::MissingArgument => log::error!(
            target: "Layouter",
            "Not enough arguments for {}() in `{}`",
            fn_name,
            name
        ),
        ParseError::UnexpectedArgument => log::error!(
            target: "Layouter",
            "Too many arguments for {}() in `{}`",
            fn_name,
            name
        ),
        _ => {}
    }
}

/// CssValue を number / length の型情報付きで評価する。
pub fn resolve_css_calc_value(
    name: &str,
    value: &CssValue,
    text_flow_style: &TextFlowStyle,
) -> Option<CalcValue> {
    match value {
        CssValue::List(v) => resolve_arg_group(name, v.as_separated_slice(), text_flow_style),
        CssValue::Length(v, unit) => match unit {
            // Angle units carry their own dimension; normalise to degrees.
            Unit::Deg => Some(CalcValue::Angle(*v)),
            Unit::Rad => Some(CalcValue::Angle(v.to_degrees())),
            Unit::Grad => Some(CalcValue::Angle(*v * 0.9)),
            Unit::Turn => Some(CalcValue::Angle(*v * 360.0)),
            unit => resolve_length_from_unit(name, *v, unit, text_flow_style).map(CalcValue::Length),
        },
        CssValue::Number(n) => Some(CalcValue::Number(*n)),
        // Named constants inside calc()-style expressions (CSS Values 4 §10.1).
        CssValue::Keyword(k) if k.eq_ignore_ascii_case("pi") => {
            Some(CalcValue::Number(std::f32::consts::PI))
        }
        CssValue::Keyword(k) if k.eq_ignore_ascii_case("e") => {
            Some(CalcValue::Number(std::f32::consts::E))
        }
        CssValue::Function(fn_name, args) if fn_name == "calc" => parse_args! {
            (name, args, text_flow_style)
            { expr: CalcValue }
            => { Some(expr) }
        }
        .inspect_err(|e| report_parse_error(e, fn_name, name))
        .ok(),
        CssValue::Function(fn_name, args) if (fn_name == "min" || fn_name == "max") => {
            parse_args! {
                (name, args, text_flow_style, fn_name)
                {
                    groups: Vec<CalcValue>
                }
                => {
                    match unify_operands(name, fn_name, groups)
                        .ok_or(ParseError::InvalidValue)?
                    {
                        OperandMode::Numbers(groups) => groups
                            .into_iter()
                            .reduce(if fn_name == "min" { f32::min } else { f32::max })
                            .map(CalcValue::Number),
                        // Fold right so the last operand becomes the innermost
                        // argument: min(a, b, c) => Min(a, Min(b, c)).
                        OperandMode::Lengths(groups) => groups
                            .into_iter()
                            .rev()
                            .reduce(|acc, arg| {
                                if fn_name == "min" {
                                    Length::Min(Box::new(arg), Box::new(acc))
                                } else {
                                    Length::Max(Box::new(arg), Box::new(acc))
                                }
                            })
                            .map(CalcValue::Length),
                    }
                }
            }
            .inspect_err(|e| report_parse_error(e, fn_name, name))
            .ok()
        }
        CssValue::Function(fn_name, args) if fn_name == "clamp" => parse_args! {
            (name, args, text_flow_style, fn_name)
            {
                min: CalcValue, value: CalcValue, max: CalcValue
            }
            => {
                match unify_operands(name, fn_name, vec![min, value, max])
                    .ok_or(ParseError::InvalidValue)?
                {
                    OperandMode::Numbers(values) => {
                        let [min, value, max]: [f32; 3] = values
                            .try_into()
                            .map_err(|_| ParseError::InvalidValue)?;
                        Some(CalcValue::Number(value.clamp(min, max)))
                    }
                    OperandMode::Lengths(values) => {
                        let [min, value, max]: [Length; 3] = values
                            .try_into()
                            .map_err(|_| ParseError::InvalidValue)?;
                        Some(CalcValue::Length(Length::Clamp {
                            min: Box::new(min),
                            val: Box::new(value),
                            max: Box::new(max),
                        }))
                    }
                }
            }
        }
        .inspect_err(|e| report_parse_error(e, fn_name, name))
        .ok(),
        CssValue::Function(fn_name, args) if fn_name == "round" => parse_args! {
            (name, args, text_flow_style, fn_name)
            {
                strategy: Option<RoundingStrategy>,
                value: CalcValue,
                step: CalcValue = CalcValue::Number(1.0)
            }
            => {
                let strategy = strategy.unwrap_or(RoundingStrategy::Nearest);
                match unify_operands(name, fn_name, vec![value, step])
                    .ok_or(ParseError::InvalidValue)?
                {
                    OperandMode::Numbers(values) => {
                        let [value, step]: [f32; 2] = values
                            .try_into()
                            .map_err(|_| ParseError::InvalidValue)?;
                        if step == 0.0 {
                            log::error!(
                                target: "Layouter",
                                "Zero step in round() for `{}`",
                                name
                            );
                            None
                        } else {
                            Some(CalcValue::Number(round_to_step(strategy, value, step)))
                        }
                    }
                    OperandMode::Lengths(values) => {
                        let [value, step]: [Length; 2] = values
                            .try_into()
                            .map_err(|_| ParseError::InvalidValue)?;
                        round_length(name, strategy, value, step)
                    }
                }
            }
        }
        .inspect_err(|e| report_parse_error(e, fn_name, name))
        .ok(),
        // CSS Values 4 §10.5–10.9: the mathematical functions.
        CssValue::Function(fn_name, args)
            if matches!(
                fn_name.as_str(),
                "sin" | "cos"
                    | "tan"
                    | "asin"
                    | "acos"
                    | "atan"
                    | "sqrt"
                    | "exp"
                    | "abs"
                    | "sign"
            ) => parse_args! {
                (name, args, text_flow_style, fn_name)
                {
                    x: CalcValue
                }
                => {
                    let value = if fn_name == "abs" {
                        // abs() preserves its input's type.
                        match &x {
                            CalcValue::Number(n) => CalcValue::Number(n.abs()),
                            CalcValue::Angle(deg) => CalcValue::Angle(deg.abs()),
                            CalcValue::Length(length) => {
                                let Some(px) = const_length_px(length) else {
                                    log::error!(
                                        target: "Layouter",
                                        "Unsupported length operand for {fn_name}() in `{}`",
                                        name
                                    );
                                    return Err(ParseError::InvalidValue);
                                };
                                CalcValue::Length(Length::Px(px.abs()))
                            }
                        }
                    } else if fn_name == "sign" {
                        // sign() always yields a unitless number.
                        let scalar = match &x {
                            CalcValue::Number(n) => *n,
                            CalcValue::Angle(deg) => *deg,
                            CalcValue::Length(length) => {
                                let Some(px) = const_length_px(length) else {
                                    log::error!(
                                        target: "Layouter",
                                        "Unsupported length operand for {fn_name}() in `{}`",
                                        name
                                    );
                                    return Err(ParseError::InvalidValue);
                                };
                                px
                            }
                        };
                        CalcValue::Number(if scalar > 0.0 {
                            1.0
                        } else if scalar < 0.0 {
                            -1.0
                        } else {
                            scalar
                        })
                    } else if fn_name == "sqrt" || fn_name == "exp" {
                        let CalcValue::Number(n) = &x else {
                            log::error!(
                                target: "Layouter",
                                "Invalid operand for {fn_name}() in `{}` (expected number)",
                                name
                            );
                            return Err(ParseError::InvalidValue);
                        };
                        CalcValue::Number(if fn_name == "sqrt" { n.sqrt() } else { n.exp() })
                    } else if fn_name == "asin" || fn_name == "acos" || fn_name == "atan" {
                        // The arc functions return an angle (degrees).
                        let CalcValue::Number(n) = &x else {
                            log::error!(
                                target: "Layouter",
                                "Invalid operand for {fn_name}() in `{}` (expected number)",
                                name
                            );
                            return Err(ParseError::InvalidValue);
                        };
                        CalcValue::Angle(match fn_name {
                            "asin" => n.asin().to_degrees(),
                            "acos" => n.acos().to_degrees(),
                            _ => n.atan().to_degrees(),
                        })
                    } else {
                        // sin()/cos()/tan() accept an angle or a number of radians.
                        let radians = match &x {
                            CalcValue::Number(n) => *n,
                            CalcValue::Angle(deg) => deg.to_radians(),
                            CalcValue::Length(_) => {
                                log::error!(
                                    target: "Layouter",
                                    "Invalid operand for {fn_name}() in `{}` (expected angle or number)",
                                    name
                                );
                                return Err(ParseError::InvalidValue);
                            }
                        };
                        CalcValue::Number(match fn_name {
                            "sin" => radians.sin(),
                            "cos" => radians.cos(),
                            _ => radians.tan(),
                        })
                    };
                    // CSS Values 4 §10.1: a NaN or infinite result is invalid.
                    let scalar = match &value {
                        CalcValue::Number(n) => *n,
                        CalcValue::Angle(deg) => *deg,
                        CalcValue::Length(Length::Px(v)) => *v,
                        CalcValue::Length(_) => return Err(ParseError::InvalidValue),
                    };
                    if !scalar.is_finite() {
                        log::error!(
                            target: "Layouter",
                            "Non-finite result for {fn_name}() in `{}`",
                            name
                        );
                        return Err(ParseError::InvalidValue);
                    }
                    Some(value)
                }
            }
            .inspect_err(|e| report_parse_error(e, fn_name, name))
            .ok(),
        CssValue::Function(fn_name, args)
            if matches!(fn_name.as_str(), "atan2" | "pow" | "mod" | "rem") => parse_args! {
                (name, args, text_flow_style, fn_name)
                {
                    a: CalcValue, b: CalcValue
                }
                => {
                    // CSS Values 4 §10.7: mod() takes the sign of the divisor,
                    // rem() the sign of the dividend; a zero divisor is NaN.
                    let remainder = |x: f32, y: f32| {
                        if fn_name == "mod" {
                            x - y * (x / y).floor()
                        } else {
                            x % y
                        }
                    };
                    let value = match fn_name {
                        "pow" => {
                            let (CalcValue::Number(base), CalcValue::Number(exp)) = (&a, &b) else {
                                log::error!(
                                    target: "Layouter",
                                    "Invalid operand for pow() in `{}` (expected numbers)",
                                    name
                                );
                                return Err(ParseError::InvalidValue);
                            };
                            CalcValue::Number(base.powf(*exp))
                        }
                        "atan2" => match (&a, &b) {
                            (CalcValue::Number(y), CalcValue::Number(x)) => {
                                CalcValue::Angle(y.atan2(*x).to_degrees())
                            }
                            (CalcValue::Angle(y), CalcValue::Angle(x)) => {
                                CalcValue::Angle(y.atan2(*x).to_degrees())
                            }
                            (CalcValue::Length(y), CalcValue::Length(x)) => {
                                let (Some(y), Some(x)) =
                                    (const_length_px(y), const_length_px(x))
                                else {
                                    log::error!(
                                        target: "Layouter",
                                        "Unsupported length operand for atan2() in `{}`",
                                        name
                                    );
                                    return Err(ParseError::InvalidValue);
                                };
                                CalcValue::Angle(y.atan2(x).to_degrees())
                            }
                            _ => {
                                log::error!(
                                    target: "Layouter",
                                    "Mismatched operands for atan2() in `{}`",
                                    name
                                );
                                return Err(ParseError::InvalidValue);
                            }
                        },
                        // mod()/rem() keep their operands' type.
                        _ => match (&a, &b) {
                            (CalcValue::Number(x), CalcValue::Number(y)) => {
                                CalcValue::Number(remainder(*x, *y))
                            }
                            (CalcValue::Angle(x), CalcValue::Angle(y)) => {
                                CalcValue::Angle(remainder(*x, *y))
                            }
                            (CalcValue::Length(x), CalcValue::Length(y)) => {
                                let (Some(x), Some(y)) =
                                    (const_length_px(x), const_length_px(y))
                                else {
                                    log::error!(
                                        target: "Layouter",
                                        "Unsupported length operand for {fn_name}() in `{}`",
                                        name
                                    );
                                    return Err(ParseError::InvalidValue);
                                };
                                CalcValue::Length(Length::Px(remainder(x, y)))
                            }
                            _ => {
                                log::error!(
                                    target: "Layouter",
                                    "Mismatched operands for {fn_name}() in `{}`",
                                    name
                                );
                                return Err(ParseError::InvalidValue);
                            }
                        },
                    };
                    let scalar = match &value {
                        CalcValue::Number(n) => *n,
                        CalcValue::Angle(deg) => *deg,
                        CalcValue::Length(Length::Px(v)) => *v,
                        CalcValue::Length(_) => return Err(ParseError::InvalidValue),
                    };
                    if !scalar.is_finite() {
                        log::error!(
                            target: "Layouter",
                            "Non-finite result for {fn_name}() in `{}`",
                            name
                        );
                        return Err(ParseError::InvalidValue);
                    }
                    Some(value)
                }
            }
            .inspect_err(|e| report_parse_error(e, fn_name, name))
            .ok(),
        CssValue::Function(fn_name, args) if fn_name == "hypot" => parse_args! {
            (name, args, text_flow_style)
            {
                values: Vec<CalcValue>
            }
            => {
                // CSS Values 4 §10.4: every operand shares one type and the
                // result keeps it.
                let Some(first) = values.first() else {
                    return Err(ParseError::InvalidValue);
                };
                let mut sum = 0.0f32;
                for operand in &values {
                    let scalar = match (first, operand) {
                        (CalcValue::Number(_), CalcValue::Number(n)) => *n,
                        (CalcValue::Angle(_), CalcValue::Angle(deg)) => *deg,
                        (CalcValue::Length(_), CalcValue::Length(length)) => {
                            let Some(px) = const_length_px(length) else {
                                log::error!(
                                    target: "Layouter",
                                    "Unsupported length operand for hypot() in `{}`",
                                    name
                                );
                                return Err(ParseError::InvalidValue);
                            };
                            px
                        }
                        _ => {
                            log::error!(
                                target: "Layouter",
                                "Mismatched operands for hypot() in `{}`",
                                name
                            );
                            return Err(ParseError::InvalidValue);
                        }
                    };
                    sum += scalar * scalar;
                }
                let hypot = sum.sqrt();
                if !hypot.is_finite() {
                    log::error!(
                        target: "Layouter",
                        "Non-finite result for hypot() in `{}`",
                        name
                    );
                    return Err(ParseError::InvalidValue);
                }
                Some(match first {
                    CalcValue::Number(_) => CalcValue::Number(hypot),
                    CalcValue::Angle(_) => CalcValue::Angle(hypot),
                    CalcValue::Length(_) => CalcValue::Length(Length::Px(hypot)),
                })
            }
        }
        .inspect_err(|e| report_parse_error(e, fn_name, name))
        .ok(),
        CssValue::Function(fn_name, args) if fn_name == "log" => parse_args! {
            (name, args, text_flow_style, fn_name)
            {
                value: CalcValue,
                base: CalcValue = CalcValue::Number(std::f32::consts::E)
            }
            => {
                let (CalcValue::Number(value), CalcValue::Number(base)) = (value, base) else {
                    log::error!(
                        target: "Layouter",
                        "Invalid operand for {fn_name}() in `{}` (expected numbers)",
                        name
                    );
                    return Err(ParseError::InvalidValue);
                };
                // Omitting the base takes the natural logarithm.
                let result = if base == std::f32::consts::E {
                    value.ln()
                } else {
                    value.ln() / base.ln()
                };
                if !result.is_finite() {
                    log::error!(
                        target: "Layouter",
                        "Non-finite result for {fn_name}() in `{}`",
                        name
                    );
                    return Err(ParseError::InvalidValue);
                }
                Some(CalcValue::Number(result))
            }
        }
        .inspect_err(|e| report_parse_error(e, fn_name, name))
        .ok(),
        _ => {
            log::error!(
                target: "Layouter",
                "Invalid lenth value for `{}`: {:?}",
                name,
                value
            );
            None
        }
    }
}

/// Parse a `<rounding-strategy>` keyword (ASCII case-insensitive) from
/// `round()`. `line-width` and other keywords are not supported.
fn parse_rounding_strategy(keyword: &str) -> Option<RoundingStrategy> {
    if keyword.eq_ignore_ascii_case("nearest") {
        Some(RoundingStrategy::Nearest)
    } else if keyword.eq_ignore_ascii_case("up") {
        Some(RoundingStrategy::Up)
    } else if keyword.eq_ignore_ascii_case("down") {
        Some(RoundingStrategy::Down)
    } else if keyword.eq_ignore_ascii_case("to-zero") {
        Some(RoundingStrategy::ToZero)
    } else {
        None
    }
}

/// Build a [`Length::Round`], rejecting a step that is already known to be
/// zero. Steps that only evaluate to zero after resolution (e.g. inside a
/// `calc()`) are rejected by the consumers of the resolved length instead.
fn round_length(
    name: &str,
    strategy: RoundingStrategy,
    value: Length,
    step: Length,
) -> Option<CalcValue> {
    if matches!(step, Length::Px(0.0) | Length::Percent(0.0)) {
        log::error!(
            target: "Layouter",
            "Zero step in round() for `{}`",
            name
        );
        return None;
    }
    Some(CalcValue::Length(Length::Round {
        strategy,
        value: Box::new(value),
        step: Box::new(step),
    }))
}

/// Fully evaluate a length tree to pixels for the type-preserving math
/// functions (`abs()`, `mod()`, `hypot()`, `atan2()`, `sign()`).
///
/// Percentages and viewport units depend on context that is not known
/// here and yield `None`; so does a `div` by a step that is already zero.
fn const_length_px(length: &Length) -> Option<f32> {
    Some(match length {
        Length::Px(v) => *v,
        Length::Percent(_) | Length::Vw(_) | Length::Vh(_) => return None,
        Length::Add(a, b) => const_length_px(a)? + const_length_px(b)?,
        Length::Sub(a, b) => const_length_px(a)? - const_length_px(b)?,
        Length::Mul(a, factor) => const_length_px(a)? * factor,
        Length::Div(a, factor) => {
            if *factor == 0.0 {
                return None;
            }
            const_length_px(a)? / factor
        }
        Length::Min(a, b) => const_length_px(a)?.min(const_length_px(b)?),
        Length::Max(a, b) => const_length_px(a)?.max(const_length_px(b)?),
        Length::Clamp { min, val, max } => {
            const_length_px(val)?.clamp(const_length_px(min)?, const_length_px(max)?)
        }
        Length::Round {
            strategy,
            value,
            step,
        } => round_to_step(*strategy, const_length_px(value)?, const_length_px(step)?),
    })
}

/// Resolve a CSS component value to a Length.
///
/// Supports:
/// - A single primitive (`10px`)
/// - A single length-valued function (`calc(...)`, `min(...)`, ...)
/// - A flat arithmetic expression (`List(a, +, b)`)
///
/// Arithmetic expressions use the same type-checked rules as `calc()`.
pub fn resolve_css_len(
    name: &str,
    component: &CssValue,
    text_flow_style: &TextFlowStyle,
) -> Option<Length> {
    match component {
        CssValue::Length(v, unit) => resolve_length_from_unit(name, *v, unit, text_flow_style),
        CssValue::Number(0.0) => Some(Length::Px(0.0)),
        CssValue::Function(_, _) => calc_value_to_length(
            name,
            resolve_css_calc_value(name, component, text_flow_style)?,
        ),
        _ => None,
    }
}

/// Convert a resolved `CalcValue` into a `Length`, rejecting bare numbers.
fn calc_value_to_length(name: &str, value: CalcValue) -> Option<Length> {
    match value {
        CalcValue::Length(l) => Some(l),
        CalcValue::Number(0.0) => Some(Length::Px(0.0)),
        CalcValue::Angle(deg) => {
            log::error!(
                target: "Layouter",
                "calc() resolved to an angle ({}deg) for `{}` (expected length)",
                deg,
                name
            );
            None
        }
        CalcValue::Number(n) => {
            log::error!(
                target: "Layouter",
                "calc() resolved to a number ({}) for `{}` (expected length)",
                n,
                name
            );
            None
        }
    }
}

/// Resolve a sequence of `[value, operator, value, ...]` into a `CalcValue`,
/// applying the same type-checked arithmetic as `calc()`.
fn resolve_calc_values(
    name: &str,
    components: &[SeparatedCssValue],
    text_flow_style: &TextFlowStyle,
) -> Option<CalcValue> {
    fn resolve_product<'a>(
        name: &str,
        iter: &mut std::iter::Peekable<impl Iterator<Item = &'a CssValue>>,
        text_flow_style: &TextFlowStyle,
    ) -> Option<CalcValue> {
        let first = iter.next()?;
        let mut result = resolve_css_calc_value(name, first, text_flow_style)?;

        loop {
            let op = match iter.peek() {
                Some(CssValue::Keyword(value)) if value == "*" || value == "/" => iter.next()?,
                _ => break,
            };

            let value = iter.next()?;
            let rhs = resolve_css_calc_value(name, value, text_flow_style)?;

            result = calc_combine(name, op, result, rhs)?;
        }

        Some(result)
    }

    let mut iter = components.iter().map(|item| &item.value).peekable();
    let mut result = resolve_product(name, &mut iter, text_flow_style)?;

    loop {
        let op = match iter.peek() {
            Some(CssValue::Keyword(value)) if value == "+" || value == "-" => iter.next()?,
            _ => break,
        };

        let rhs = resolve_product(name, &mut iter, text_flow_style)?;
        result = calc_combine(name, op, result, rhs)?;
    }

    Some(result)
}

// ================= Grid =================

pub fn parse_grid_tracks(
    name: &str,
    value: &SeparatedCssValues,
    text_flow_style: &TextFlowStyle,
) -> Option<Vec<GridTrack>> {
    parse_grid_tracks_with_sizing(name, value, text_flow_style).map(|(tracks, _)| tracks)
}

/// Parse a column track list and keep the content-based sizing metadata for
/// resolution after the layout tree is built.
pub fn parse_grid_tracks_with_sizing(
    name: &str,
    value: &SeparatedCssValues,
    text_flow_style: &TextFlowStyle,
) -> Option<(Vec<GridTrack>, Vec<GridColumnSizing>)> {
    if matches!(
        value.as_separated_slice(),
        separated_css_values_pat![Keyword(keyword)] if keyword == "none"
    ) {
        return Some((Vec::new(), Vec::new()));
    }

    let value = without_grid_line_names(value)?;
    parse_grid_track_list_with_sizing(name, &value, text_flow_style)
}

fn parse_grid_track_list_with_sizing(
    name: &str,
    value: &SeparatedCssValues,
    text_flow_style: &TextFlowStyle,
) -> Option<(Vec<GridTrack>, Vec<GridColumnSizing>)> {
    parse_grid_track_items_with_sizing(name, value.as_separated_slice(), text_flow_style)
}

fn parse_grid_track_list(
    name: &str,
    value: &SeparatedCssValues,
    text_flow_style: &TextFlowStyle,
) -> Option<Vec<GridTrack>> {
    parse_grid_track_items(name, value.as_separated_slice(), text_flow_style)
}

fn parse_grid_track_items(
    name: &str,
    items: &[SeparatedCssValue],
    text_flow_style: &TextFlowStyle,
) -> Option<Vec<GridTrack>> {
    items
        .iter()
        .map(|item| parse_grid_track(name, &item.value, text_flow_style))
        .collect()
}

fn parse_grid_track_items_with_sizing(
    name: &str,
    items: &[SeparatedCssValue],
    text_flow_style: &TextFlowStyle,
) -> Option<(Vec<GridTrack>, Vec<GridColumnSizing>)> {
    let mut tracks = Vec::with_capacity(items.len());
    let mut sizing = Vec::with_capacity(items.len());
    for item in items {
        let (track, kind) = parse_grid_track_with_sizing(name, &item.value, text_flow_style)?;
        tracks.push(track);
        sizing.push(kind);
    }
    Some((tracks, sizing))
}

pub fn parse_grid_placement(value: &SeparatedCssValues) -> Option<GridPlacement> {
    let values = value.as_separated_slice();
    if matches!(
        values,
        separated_css_values_pat![Keyword(keyword)] if keyword == "auto"
    ) {
        return Some(GridPlacement::default());
    }

    let slash = values
        .iter()
        .position(|item| matches!(&item.value, CssValue::Keyword(keyword) if keyword == "/"));
    let (start_values, end_values): (&[SeparatedCssValue], &[SeparatedCssValue]) = slash
        .map_or((values, &[][..]), |slash| {
            (&values[..slash], &values[slash + 1..])
        });
    let start = parse_positive_grid_line(start_values);
    if end_values.is_empty() {
        let span = parse_span(start_values).unwrap_or(1);
        return Some(GridPlacement {
            start,
            end: GridPlacementEnd::Span(span),
        });
    }
    if let Some(span) = parse_span(end_values) {
        return Some(GridPlacement {
            start,
            end: GridPlacementEnd::Span(span),
        });
    }
    if matches!(
        end_values,
        separated_css_values_pat![Number(end)] if *end < 0.0
    ) {
        let separated_css_values_pat![Number(end)] = end_values else {
            unreachable!();
        };
        if end.fract().abs() >= f32::EPSILON {
            return None;
        }

        return Some(GridPlacement {
            start,
            end: GridPlacementEnd::NegativeLine((-*end) as usize),
        });
    }
    let end = parse_positive_grid_line(end_values)?;
    let start = start?;
    (end > start).then_some(GridPlacement {
        start: Some(start),
        end: GridPlacementEnd::Line(end),
    })
}

fn parse_positive_grid_line(values: &[SeparatedCssValue]) -> Option<usize> {
    let separated_css_values_pat![Number(line)] = values else {
        return None;
    };
    (*line >= 1.0 && line.fract().abs() < f32::EPSILON).then_some(*line as usize)
}

fn parse_span(values: &[SeparatedCssValue]) -> Option<usize> {
    let separated_css_values_pat![Keyword(keyword) Number(span)] = values else {
        return None;
    };
    (keyword == "span" && *span >= 1.0 && span.fract().abs() < f32::EPSILON)
        .then_some(*span as usize)
}

fn parse_grid_track(
    name: &str,
    value: &CssValue,
    text_flow_style: &TextFlowStyle,
) -> Option<GridTrack> {
    parse_grid_track_with_sizing(name, value, text_flow_style).map(|(track, _)| track)
}

fn parse_grid_track_with_sizing(
    name: &str,
    value: &CssValue,
    text_flow_style: &TextFlowStyle,
) -> Option<(GridTrack, GridColumnSizing)> {
    match value {
        CssValue::Keyword(keyword) if keyword == "auto" => Some((
            GridTrack::Breadth(LengthOrAuto::Auto),
            GridColumnSizing::Normal,
        )),
        CssValue::Keyword(keyword) if keyword == "min-content" => Some((
            GridTrack::Breadth(LengthOrAuto::Auto),
            GridColumnSizing::MinContent,
        )),
        CssValue::Keyword(keyword) if keyword == "max-content" => Some((
            GridTrack::Breadth(LengthOrAuto::Auto),
            GridColumnSizing::MaxContent,
        )),
        CssValue::Function(function, args) if function == "fit-content" => {
            let separated_css_values_pat![limit] = args.as_separated_slice() else {
                return None;
            };
            let limit = resolve_css_len(name, limit, text_flow_style)?;
            Some((
                GridTrack::Breadth(LengthOrAuto::Auto),
                GridColumnSizing::FitContent(LengthOrAuto::Length(limit)),
            ))
        }
        CssValue::Length(factor, Unit::Fr) if *factor >= 0.0 => {
            Some((GridTrack::Flex(*factor), GridColumnSizing::Normal))
        }
        CssValue::Function(function, args) if function == "minmax" => {
            let separated_css_values_pat![minimum, maximum] = args.as_separated_slice() else {
                return None;
            };
            let (min_track, min_sizing) =
                parse_grid_track_with_sizing(name, minimum, text_flow_style)?;
            let (max_track, max_sizing) =
                parse_grid_track_with_sizing(name, maximum, text_flow_style)?;
            Some((
                GridTrack::MinMax(Box::new(min_track), Box::new(max_track)),
                GridColumnSizing::MinMax(Box::new(min_sizing), Box::new(max_sizing)),
            ))
        }
        CssValue::Function(function, args) if function == "repeat" => {
            let mut groups = args.comma_groups();
            let (Some(repeat_group), Some(pattern_group), None) =
                (groups.next(), groups.next(), groups.next())
            else {
                return None;
            };
            let [repeat] = repeat_group else {
                return None;
            };
            let repeat = match &repeat.value {
                CssValue::Number(count) if *count >= 1.0 && count.fract().abs() < f32::EPSILON => {
                    GridRepeat::Count(*count as usize)
                }
                CssValue::Keyword(keyword) if keyword == "auto-fit" => GridRepeat::AutoFit,
                CssValue::Keyword(keyword) if keyword == "auto-fill" => GridRepeat::AutoFill,
                _ => return None,
            };
            let (pattern, pattern_sizing) =
                parse_grid_track_items_with_sizing(name, pattern_group, text_flow_style)?;
            (!pattern.is_empty()).then_some((
                GridTrack::Repeat(repeat, pattern),
                GridColumnSizing::Repeat(repeat, pattern_sizing),
            ))
        }
        _ => resolve_css_len(name, value, text_flow_style).map(|length| {
            (
                GridTrack::Breadth(LengthOrAuto::Length(length)),
                GridColumnSizing::Normal,
            )
        }),
    }
}

/// The three longhands a `grid-template` shorthand declaration covers.
pub struct GridTemplate {
    pub rows: Vec<GridTrack>,
    pub columns: Vec<GridTrack>,
    pub column_sizing: Vec<GridColumnSizing>,
    pub areas: Vec<Vec<String>>,
}

/// Parse the `grid-template` shorthand (CSS Grid Layout 1 §7.4):
///
/// ```text
/// none
///  | <'grid-template-rows'> / <'grid-template-columns'>
///  | [ <line-names>? <string> <track-size>? <line-names>? ]+
///      [ / <explicit-track-list> ]?
/// ```
///
/// In the third form the area strings and the row sizes that follow them are
/// interleaved, so the tokens before the `/` are not a plain track list.
///
/// All three longhands are always set, since a shorthand resets every longhand
/// it covers.
pub fn parse_grid_template(
    value: &SeparatedCssValues,
    text_flow_style: &TextFlowStyle,
) -> Option<GridTemplate> {
    if matches!(
        value.as_separated_slice(),
        separated_css_values_pat![Keyword(keyword)] if keyword == "none"
    ) {
        return Some(GridTemplate {
            rows: Vec::new(),
            columns: Vec::new(),
            column_sizing: Vec::new(),
            areas: Vec::new(),
        });
    }

    let (rows_vals, columns_vals) = split_grid_template_parts(value)?;

    // Area strings only appear in the third form.
    if rows_vals
        .iter()
        .any(|value| matches!(value, CssValue::String(_)))
    {
        let (rows, areas) = parse_grid_template_row_areas(&rows_vals, text_flow_style)?;
        // Omitting `/ <explicit-track-list>` leaves grid-template-columns none.
        let (columns, column_sizing) = match columns_vals {
            Some(vals) => {
                parse_grid_track_list_with_sizing("grid-template-columns", &vals, text_flow_style)?
            }
            None => (Vec::new(), Vec::new()),
        };
        return Some(GridTemplate {
            rows,
            columns,
            column_sizing,
            areas,
        });
    }

    // Without a `/` a bare track list matches none of the grammar's forms.
    let rows = parse_grid_track_list("grid-template-rows", &rows_vals, text_flow_style)?;
    let (columns, column_sizing) = parse_grid_track_list_with_sizing(
        "grid-template-columns",
        &columns_vals?,
        text_flow_style,
    )?;

    // `<rows> / <columns>` sets grid-template-areas to none.
    Some(GridTemplate {
        rows,
        columns,
        column_sizing,
        areas: Vec::new(),
    })
}

/// Parse the `grid` shorthand (CSS Grid Layout 1 §7.2):
///
/// ```text
/// <'grid-template-rows'> / [ <'grid-template-columns'> ]?
/// ```
///
/// A shorthand resets every longhand it covers, so `grid-template-areas` is
/// always emptied by this form.
pub fn parse_grid(
    value: &SeparatedCssValues,
    text_flow_style: &TextFlowStyle,
) -> Option<GridTemplate> {
    let (rows_vals, columns_vals) = split_grid_template_parts(value)?;
    let rows = parse_grid_track_list("grid-template-rows", &rows_vals, text_flow_style)?;
    let (columns, column_sizing) = match columns_vals {
        Some(vals) => {
            parse_grid_track_list_with_sizing("grid-template-columns", &vals, text_flow_style)?
        }
        None => (Vec::new(), Vec::new()),
    };

    Some(GridTemplate {
        rows,
        columns,
        column_sizing,
        areas: Vec::new(),
    })
}

/// Split a `grid-template`/`grid` value at `/` and drop named grid lines.
fn split_grid_template_parts(
    value: &SeparatedCssValues,
) -> Option<(SeparatedCssValues, Option<SeparatedCssValues>)> {
    let slash = value
        .as_separated_slice()
        .iter()
        .position(|item| matches!(&item.value, CssValue::Keyword(keyword) if keyword == "/"));
    let rows = match slash {
        Some(slash) => value.prefix(slash),
        None => value.clone(),
    };
    // Named grid lines are not modelled by `Style`, so drop them up front
    // rather than mistake them for track sizes.
    let rows = without_grid_line_names(&rows)?;
    let columns = match slash {
        Some(slash) => Some(without_grid_line_names(&value.suffix(slash + 1))?),
        None => None,
    };
    Some((rows, columns))
}

/// Parse `[ <line-names>? <string> <track-size>? <line-names>? ]+` into the
/// `grid-template-rows` tracks and the `grid-template-areas` rows. A string
/// with no `<track-size>` after it sizes its row `auto`.
fn parse_grid_template_row_areas(
    values: &SeparatedCssValues,
    text_flow_style: &TextFlowStyle,
) -> Option<(Vec<GridTrack>, Vec<Vec<String>>)> {
    let items = values.as_separated_slice();
    let mut rows = Vec::new();
    let mut strings = Vec::new();
    let mut index = 0;
    while let Some(item) = items.get(index) {
        // Each group starts with an area string.
        let CssValue::String(string) = &item.value else {
            return None;
        };
        strings.push(string.as_str());
        match items.get(index + 1) {
            Some(next) if !matches!(next.value, CssValue::String(_)) => {
                rows.push(parse_grid_track(
                    "grid-template-rows",
                    &next.value,
                    text_flow_style,
                )?);
                index += 2;
            }
            _ => {
                rows.push(GridTrack::default());
                index += 1;
            }
        }
    }
    Some((rows, resolve_grid_template_area_rows(&strings)?))
}

/// Drop `[ <custom-ident>* ]` groups from a value sequence. `None` means a
/// group was left unterminated.
fn without_grid_line_names(values: &SeparatedCssValues) -> Option<SeparatedCssValues> {
    let items = values.as_separated_slice();
    let mut kept = SeparatedCssValues::empty();
    let mut index = 0;
    while index < items.len() {
        index = skip_grid_line_names(items, index)?;
        if let Some(item) = items.get(index) {
            kept.push(item.value.clone(), item.separator);
            index += 1;
        }
    }
    let mut normalized = kept.0;
    if let Some(last) = normalized.last_mut() {
        last.separator = ValueSeparator::None;
    }
    Some(SeparatedCssValues::new(normalized))
}

/// A `[ <custom-ident>* ]` group is tokenized as separate `[`, ident and `]`
/// keywords. Returns the index just past the group starting at `index`, or
/// `index` itself when no group starts there.
fn skip_grid_line_names(values: &[SeparatedCssValue], index: usize) -> Option<usize> {
    if !matches!(
        values.get(index),
        Some(item) if matches!(&item.value, CssValue::Keyword(keyword) if keyword == "[")
    ) {
        return Some(index);
    }
    let mut index = index + 1;
    while !matches!(
        values.get(index),
        Some(item) if matches!(&item.value, CssValue::Keyword(keyword) if keyword == "]")
    ) {
        if !matches!(
            values.get(index),
            Some(item) if matches!(&item.value, CssValue::Keyword(_))
        ) {
            return None;
        }
        index += 1;
    }
    Some(index + 1)
}

pub fn parse_grid_template_areas(value: &SeparatedCssValues) -> Option<Vec<Vec<String>>> {
    let items = value.as_separated_slice();
    match items {
        separated_css_values_pat![Keyword(keyword)] if keyword == "none" => return Some(Vec::new()),
        separated_css_values_pat![String(row)] => {
            return resolve_grid_template_area_rows(&[row.as_str()]);
        }
        _ => {}
    }
    let mut rows = Vec::with_capacity(items.len());
    for item in items {
        let CssValue::String(row) = &item.value else {
            return None;
        };
        rows.push(row.as_str());
    }
    resolve_grid_template_area_rows(&rows)
}

/// Split one template string per row into area names, rejecting rows of
/// differing widths and names that do not form a rectangle.
fn resolve_grid_template_area_rows(rows: &[&str]) -> Option<Vec<Vec<String>>> {
    let areas: Vec<Vec<String>> = rows
        .iter()
        .map(|row| {
            row.split_whitespace()
                .map(|name| {
                    if name.chars().all(|character| character == '.') {
                        ".".to_string()
                    } else {
                        name.to_string()
                    }
                })
                .collect()
        })
        .collect();
    let width = areas.first()?.len();
    if width == 0 || areas.iter().any(|row| row.len() != width) {
        return None;
    }
    for name in areas.iter().flatten().filter(|name| name.as_str() != ".") {
        let cells: Vec<_> = areas
            .iter()
            .enumerate()
            .flat_map(|(row, areas)| {
                areas
                    .iter()
                    .enumerate()
                    .filter(|(_, area)| *area == name)
                    .map(move |(column, _)| (row, column))
            })
            .collect();
        let min_row = cells.iter().map(|(row, _)| *row).min()?;
        let max_row = cells.iter().map(|(row, _)| *row).max()?;
        let min_column = cells.iter().map(|(_, column)| *column).min()?;
        let max_column = cells.iter().map(|(_, column)| *column).max()?;
        if (min_row..=max_row)
            .any(|row| (min_column..=max_column).any(|column| areas[row][column] != *name))
        {
            return None;
        }
    }
    Some(areas)
}

pub fn parse_grid_line(value: &SeparatedCssValues) -> Option<usize> {
    let separated_css_values_pat![Number(n)] = value.as_separated_slice() else {
        return None;
    };
    (*n >= 1.0 && n.fract() == 0.0).then_some(*n as usize)
}

pub fn parse_grid_line_end(value: &SeparatedCssValues) -> Option<GridPlacementEnd> {
    let items = value.as_separated_slice();
    if let Some(span) = parse_span(items) {
        return Some(GridPlacementEnd::Span(span));
    }
    let separated_css_values_pat![Number(n)] = items else {
        return None;
    };
    resolve_grid_line_end_number(*n)
}

fn resolve_grid_line_end_number(n: f32) -> Option<GridPlacementEnd> {
    if n.fract().abs() >= f32::EPSILON {
        return None;
    }

    match n {
        n if n >= 1.0 => Some(GridPlacementEnd::Line(n as usize)),
        n if n <= -1.0 => Some(GridPlacementEnd::NegativeLine(-n as usize)),
        _ => None,
    }
}
