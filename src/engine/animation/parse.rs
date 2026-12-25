//! Parsing helpers for CSS transition/animation values.

use crate::engine::animation::types::{
    AnimationDirection, AnimationFillMode, AnimationPlayState, AnimationSpec, Easing,
    IterationCount, StepPosition, TimeMs, TransitionSpec,
};
use crate::engine::css::values::{CssValue, SeparatedCssValue, SeparatedCssValues, Unit};

/// CSS ファンクションの引数リストから、順番に指定された型の値を取り出すヘルパー。
/// 各引数は `CssValue` のバリアントにマッチし、不一致の場合は `None` を返す。
fn take_number<'a, I: Iterator<Item = &'a CssValue>>(iter: &mut I) -> Option<f32> {
    match iter.next() {
        Some(CssValue::Number(n)) => Some(*n),
        _ => None,
    }
}

#[allow(dead_code)]
fn take_keyword<'a, I: Iterator<Item = &'a CssValue>>(iter: &mut I) -> Option<String> {
    match iter.next() {
        Some(CssValue::Keyword(k)) => Some(k.to_ascii_lowercase()),
        _ => None,
    }
}

pub fn parse_time_ms(value: &CssValue) -> Option<TimeMs> {
    match value {
        CssValue::Length(v, Unit::S) => Some((*v as f64) * 1000.0),
        CssValue::Length(v, Unit::Ms) => Some(*v as f64),
        CssValue::Number(v) if *v == 0.0 => Some(0.0),
        _ => None,
    }
}

pub fn parse_easing(value: &CssValue) -> Option<Easing> {
    match value {
        CssValue::Keyword(k) => match k.to_ascii_lowercase().as_str() {
            "linear" => Some(Easing::Linear),
            "ease" => Some(Easing::Ease),
            "ease-in" => Some(Easing::EaseIn),
            "ease-out" => Some(Easing::EaseOut),
            "ease-in-out" => Some(Easing::EaseInOut),
            "step-start" => Some(Easing::Steps(1, StepPosition::JumpStart)),
            "step-end" => Some(Easing::Steps(1, StepPosition::JumpEnd)),
            _ => None,
        },
        CssValue::Function(name, args) if name.eq_ignore_ascii_case("cubic-bezier") => {
            let mut iter = args.iter();
            Some(Easing::CubicBezier(
                take_number(&mut iter)?,
                take_number(&mut iter)?,
                take_number(&mut iter)?,
                take_number(&mut iter)?,
            ))
        }
        CssValue::Function(name, args) if name.eq_ignore_ascii_case("steps") => {
            let mut count: Option<u32> = None;
            let mut pos = StepPosition::JumpEnd;
            for arg in args.iter() {
                match arg {
                    CssValue::Number(n) if *n >= 0.0 => count = Some(*n as u32),
                    CssValue::Keyword(k) => {
                        pos = match k.to_ascii_lowercase().as_str() {
                            "jump-start" | "start" => StepPosition::JumpStart,
                            "jump-end" | "end" => StepPosition::JumpEnd,
                            "jump-none" => StepPosition::JumpNone,
                            "jump-both" => StepPosition::JumpBoth,
                            _ => pos,
                        };
                    }
                    _ => {}
                }
            }
            Some(Easing::Steps(count.unwrap_or(1).max(1), pos))
        }
        _ => None,
    }
}

fn parse_comma_list<T>(
    value: &SeparatedCssValues,
    parse: impl Fn(&CssValue) -> Option<T>,
    default: impl Fn() -> T,
) -> Vec<T> {
    let empty: &[SeparatedCssValue] = &[];
    value
        .comma_groups()
        .chain(value.is_empty().then_some(empty))
        .map(|group| {
            group
                .iter()
                .find_map(|item| parse(&item.value))
                .unwrap_or_else(&default)
        })
        .collect()
}

pub fn parse_transition_property_list(value: &SeparatedCssValues) -> Vec<String> {
    parse_comma_list(
        value,
        |v| match v {
            CssValue::Keyword(k) => Some(k.to_string()),
            CssValue::String(s) => Some(s.clone()),
            _ => None,
        },
        || "all".to_string(),
    )
}

pub fn parse_time_list(value: &SeparatedCssValues) -> Vec<TimeMs> {
    parse_comma_list(value, parse_time_ms, || 0.0)
}

pub fn parse_easing_list(value: &SeparatedCssValues) -> Vec<Easing> {
    parse_comma_list(value, parse_easing, || Easing::Ease)
}

pub fn parse_iteration_count(value: &CssValue) -> Option<IterationCount> {
    match value {
        CssValue::Keyword(k) if k.eq_ignore_ascii_case("infinite") => {
            Some(IterationCount::Infinite)
        }
        CssValue::Number(n) if *n >= 0.0 => Some(IterationCount::Finite(*n)),
        _ => None,
    }
}

pub fn parse_iteration_count_list(value: &SeparatedCssValues) -> Vec<IterationCount> {
    parse_comma_list(value, parse_iteration_count, || IterationCount::Finite(1.0))
}

pub fn parse_direction(value: &CssValue) -> Option<AnimationDirection> {
    match value {
        CssValue::Keyword(k) => match k.to_ascii_lowercase().as_str() {
            "normal" => Some(AnimationDirection::Normal),
            "reverse" => Some(AnimationDirection::Reverse),
            "alternate" => Some(AnimationDirection::Alternate),
            "alternate-reverse" => Some(AnimationDirection::AlternateReverse),
            _ => None,
        },
        _ => None,
    }
}

pub fn parse_direction_list(value: &SeparatedCssValues) -> Vec<AnimationDirection> {
    parse_comma_list(value, parse_direction, || AnimationDirection::Normal)
}

pub fn parse_fill_mode(value: &CssValue) -> Option<AnimationFillMode> {
    match value {
        CssValue::Keyword(k) => match k.to_ascii_lowercase().as_str() {
            "none" => Some(AnimationFillMode::None),
            "forwards" => Some(AnimationFillMode::Forwards),
            "backwards" => Some(AnimationFillMode::Backwards),
            "both" => Some(AnimationFillMode::Both),
            _ => None,
        },
        _ => None,
    }
}

pub fn parse_fill_mode_list(value: &SeparatedCssValues) -> Vec<AnimationFillMode> {
    parse_comma_list(value, parse_fill_mode, || AnimationFillMode::None)
}

pub fn parse_play_state(value: &CssValue) -> Option<AnimationPlayState> {
    match value {
        CssValue::Keyword(k) => match k.to_ascii_lowercase().as_str() {
            "running" => Some(AnimationPlayState::Running),
            "paused" => Some(AnimationPlayState::Paused),
            _ => None,
        },
        _ => None,
    }
}

pub fn parse_play_state_list(value: &SeparatedCssValues) -> Vec<AnimationPlayState> {
    parse_comma_list(value, parse_play_state, || AnimationPlayState::Running)
}

pub fn parse_animation_name_list(value: &SeparatedCssValues) -> Vec<String> {
    parse_comma_list(
        value,
        |v| match v {
            CssValue::Keyword(k) => Some(k.to_string()),
            CssValue::String(s) => Some(s.clone()),
            _ => None,
        },
        || "none".to_string(),
    )
}

fn list_nth<T: Clone>(list: &[T], i: usize, default: T) -> T {
    if list.is_empty() {
        default
    } else {
        list.get(i % list.len()).cloned().unwrap_or(default)
    }
}

fn value_list<T>(
    value: &Option<SeparatedCssValues>,
    parse: impl Fn(&SeparatedCssValues) -> Vec<T>,
    default: impl Fn() -> Vec<T>,
) -> Vec<T> {
    value
        .as_ref()
        .map(|value| parse(value))
        .unwrap_or_else(default)
}

/// Build transition specs from resolved longhand/shorthand declaration values.
/// Callers should pass the winning values for each transition-* property.
#[derive(Debug, Clone, Default)]
pub struct TransitionInputs {
    pub property: Option<SeparatedCssValues>,
    pub duration: Option<SeparatedCssValues>,
    pub delay: Option<SeparatedCssValues>,
    pub timing_function: Option<SeparatedCssValues>,
}

pub fn build_transition_specs(input: &TransitionInputs) -> Vec<TransitionSpec> {
    let properties = value_list(&input.property, parse_transition_property_list, || {
        vec!["all".to_string()]
    });
    let durations = value_list(&input.duration, parse_time_list, || vec![0.0]);
    let delays = value_list(&input.delay, parse_time_list, || vec![0.0]);
    let easings = value_list(&input.timing_function, parse_easing_list, || {
        vec![Easing::Ease]
    });

    let count = properties.len().max(1);
    (0..count)
        .map(|i| TransitionSpec {
            property: list_nth(&properties, i, "all".to_string()),
            duration_ms: list_nth(&durations, i, 0.0),
            delay_ms: list_nth(&delays, i, 0.0),
            easing: list_nth(&easings, i, Easing::Ease),
        })
        .collect()
}

/// Build animation specs from resolved animation-* declaration values.
#[derive(Debug, Clone, Default)]
pub struct AnimationInputs {
    pub name: Option<SeparatedCssValues>,
    pub duration: Option<SeparatedCssValues>,
    pub delay: Option<SeparatedCssValues>,
    pub timing_function: Option<SeparatedCssValues>,
    pub iteration_count: Option<SeparatedCssValues>,
    pub direction: Option<SeparatedCssValues>,
    pub fill_mode: Option<SeparatedCssValues>,
    pub play_state: Option<SeparatedCssValues>,
}

pub fn build_animation_specs(input: &AnimationInputs) -> Vec<AnimationSpec> {
    let names = value_list(&input.name, parse_animation_name_list, || {
        vec!["none".to_string()]
    });
    let durations = value_list(&input.duration, parse_time_list, || vec![0.0]);
    let delays = value_list(&input.delay, parse_time_list, || vec![0.0]);
    let easings = value_list(&input.timing_function, parse_easing_list, || {
        vec![Easing::Ease]
    });
    let iterations = value_list(&input.iteration_count, parse_iteration_count_list, || {
        vec![IterationCount::Finite(1.0)]
    });
    let directions = value_list(&input.direction, parse_direction_list, || {
        vec![AnimationDirection::Normal]
    });
    let fills = value_list(&input.fill_mode, parse_fill_mode_list, || {
        vec![AnimationFillMode::None]
    });
    let states = value_list(&input.play_state, parse_play_state_list, || {
        vec![AnimationPlayState::Running]
    });

    let count = names.len().max(1);
    (0..count)
        .map(|i| AnimationSpec {
            name: list_nth(&names, i, "none".to_string()),
            duration_ms: list_nth(&durations, i, 0.0),
            delay_ms: list_nth(&delays, i, 0.0),
            easing: list_nth(&easings, i, Easing::Ease),
            iteration_count: list_nth(&iterations, i, IterationCount::Finite(1.0)),
            direction: list_nth(&directions, i, AnimationDirection::Normal),
            fill_mode: list_nth(&fills, i, AnimationFillMode::None),
            play_state: list_nth(&states, i, AnimationPlayState::Running),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use crate::engine::css::values::SeparatedCssValues;

    use super::*;

    #[test]
    fn parse_easing_step_start() {
        let v = CssValue::Keyword("step-start".into());
        assert_eq!(
            parse_easing(&v),
            Some(Easing::Steps(1, StepPosition::JumpStart))
        );
    }

    #[test]
    fn parse_easing_step_end() {
        let v = CssValue::Keyword("step-end".into());
        assert_eq!(
            parse_easing(&v),
            Some(Easing::Steps(1, StepPosition::JumpEnd))
        );
    }

    #[test]
    fn parse_easing_steps_jump_end() {
        let v = CssValue::Function(
            "steps".into(),
            SeparatedCssValues::space(vec![
                CssValue::Number(4.0),
                CssValue::Keyword("jump-end".into()),
            ]),
        );
        assert_eq!(
            parse_easing(&v),
            Some(Easing::Steps(4, StepPosition::JumpEnd))
        );
    }

    #[test]
    fn parse_easing_steps_jump_start() {
        let v = CssValue::Function(
            "steps".into(),
            SeparatedCssValues::space(vec![
                CssValue::Number(3.0),
                CssValue::Keyword("jump-start".into()),
            ]),
        );
        assert_eq!(
            parse_easing(&v),
            Some(Easing::Steps(3, StepPosition::JumpStart))
        );
    }

    #[test]
    fn parse_easing_steps_jump_none() {
        let v = CssValue::Function(
            "steps".into(),
            SeparatedCssValues::space(vec![
                CssValue::Number(5.0),
                CssValue::Keyword("jump-none".into()),
            ]),
        );
        assert_eq!(
            parse_easing(&v),
            Some(Easing::Steps(5, StepPosition::JumpNone))
        );
    }

    #[test]
    fn parse_easing_steps_jump_both() {
        let v = CssValue::Function(
            "steps".into(),
            SeparatedCssValues::space(vec![
                CssValue::Number(2.0),
                CssValue::Keyword("jump-both".into()),
            ]),
        );
        assert_eq!(
            parse_easing(&v),
            Some(Easing::Steps(2, StepPosition::JumpBoth))
        );
    }

    #[test]
    fn parse_easing_steps_defaults_to_jump_end() {
        let v = CssValue::Function(
            "steps".into(),
            SeparatedCssValues::single(CssValue::Number(3.0)),
        );
        assert_eq!(
            parse_easing(&v),
            Some(Easing::Steps(3, StepPosition::JumpEnd))
        );
    }

    #[test]
    fn parse_easing_steps_clamp_zero_to_one() {
        let v = CssValue::Function(
            "steps".into(),
            SeparatedCssValues::single(CssValue::Number(0.0)),
        );
        assert_eq!(
            parse_easing(&v),
            Some(Easing::Steps(1, StepPosition::JumpEnd))
        );
    }
}
