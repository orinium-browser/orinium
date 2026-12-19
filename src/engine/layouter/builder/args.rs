//! Generic argument sequence decoder primitives.

use std::fmt;

use crate::engine::css::values::{SeparatedCssValue, SeparatedCssValues, ValueSeparator};
use crate::engine::layouter::types::TextFlowStyle;

/// Resolve one comma group into a slot value for a `parse_args!` slot.
///
/// `resolve` peeks at one group without consuming it; whether the group
/// is consumed (and how failures surface) is the slot's cardinality,
/// decided by `munch!`.
pub trait ArgResolver {
    fn resolve(
        name: &str,
        text_flow_style: &TextFlowStyle,
        group: &[SeparatedCssValue],
    ) -> Option<Self>
    where
        Self: Sized;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParseError {
    MissingArgument,
    UnexpectedArgument,
    InvalidValue,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ParseError::MissingArgument => write!(f, "missing argument"),
            ParseError::UnexpectedArgument => write!(f, "unexpected argument"),
            ParseError::InvalidValue => write!(f, "invalid value"),
        }
    }
}

impl std::error::Error for ParseError {}

pub struct CssGroupCursor<'a> {
    remaining: &'a [SeparatedCssValue],
}

impl<'a> CssGroupCursor<'a> {
    pub fn new(args: &'a SeparatedCssValues) -> Self {
        Self {
            remaining: args.as_separated_slice(),
        }
    }

    pub fn peek(&self) -> Option<&'a [SeparatedCssValue]> {
        let remaining: &'a [SeparatedCssValue] = self.remaining;
        if remaining.is_empty() {
            return None;
        }
        let end = remaining
            .iter()
            .position(|item| item.separator == ValueSeparator::Comma)
            .map_or(remaining.len(), |index| index + 1);
        Some(&remaining[..end])
    }

    pub fn next(&mut self) -> Option<&'a [SeparatedCssValue]> {
        let group = self.peek()?;
        let remaining: &'a [SeparatedCssValue] = self.remaining;
        self.remaining = &remaining[group.len()..];
        Some(group)
    }

    pub fn is_empty(&self) -> bool {
        self.remaining.is_empty()
    }

    /// Consume the current group without inspecting it.
    pub fn advance(&mut self) {
        if let Some(group) = self.peek() {
            let remaining: &'a [SeparatedCssValue] = self.remaining;
            self.remaining = &remaining[group.len()..];
        }
    }
}
