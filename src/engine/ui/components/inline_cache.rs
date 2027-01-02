//! CSS size resolution helpers shared by the layout bridges.

use ui_layout::Style;

use crate::engine::ui::custom_node::{ContentSize, CustomNode};

/// Horizontal padding + border (content-box → border-box delta).
fn horizontal_padding_border(style: &Style) -> f32 {
    let pl = style
        .spacing
        .padding_left
        .resolve_with(None, 0.0, 0.0)
        .unwrap_or(0.0);
    let pr = style
        .spacing
        .padding_right
        .resolve_with(None, 0.0, 0.0)
        .unwrap_or(0.0);
    let bl = style
        .spacing
        .border_left
        .resolve_with(None, 0.0, 0.0)
        .unwrap_or(0.0);
    let br = style
        .spacing
        .border_right
        .resolve_with(None, 0.0, 0.0)
        .unwrap_or(0.0);
    pl + pr + bl + br
}

/// Vertical padding + border (content-box → border-box delta).
fn vertical_padding_border(style: &Style) -> f32 {
    let pt = style
        .spacing
        .padding_top
        .resolve_with(None, 0.0, 0.0)
        .unwrap_or(0.0);
    let pb = style
        .spacing
        .padding_bottom
        .resolve_with(None, 0.0, 0.0)
        .unwrap_or(0.0);
    let bt = style
        .spacing
        .border_top
        .resolve_with(None, 0.0, 0.0)
        .unwrap_or(0.0);
    let bb = style
        .spacing
        .border_bottom
        .resolve_with(None, 0.0, 0.0)
        .unwrap_or(0.0);
    pt + pb + bt + bb
}

/// Resolve the **border-box** size of a custom node from its CSS style and the
/// layout context's containing block / viewport.
///
/// Shared by the block and inline layout bridges so CSS `width` / `height`
/// resolution, box sizing, min/max and aspect-ratio handling live in a single
/// place.
///
/// The content-box resolution itself is delegated to ui_layout's
/// [`ui_layout::resolve_custom_box_size`] with the preferred CSS ratio or
/// the node's intrinsic ratio when the element is auto-sized.
pub(crate) fn resolve_border_box_size(
    node: &dyn CustomNode,
    style: &Style,
    containing_width: Option<f32>,
    containing_height: Option<f32>,
    viewport_width: f32,
    viewport_height: f32,
) -> ContentSize {
    let intrinsic = node.intrinsic_size();
    let aspect_ratio = if let Some(ratio) = style.aspect_ratio {
        Some(ratio.get())
    } else if node.preserves_intrinsic_aspect_ratio() {
        intrinsic.aspect_ratio()
    } else {
        None
    };

    // ui_layout projects both axes onto a single height interval. CSS 2.1
    // §10.4 allows that interval to be empty: a minimum wins over a maximum
    // on the same axis, and opposing axis constraints can break the ratio.
    let resolve = |length: &ui_layout::LengthOrAuto, basis| {
        length.resolve_with(basis, viewport_width, viewport_height)
    };
    let size = &style.size;
    let mut conflicting_size = None;
    if let Some(ratio) = aspect_ratio.filter(|r| r.is_finite() && *r > 0.0)
        && (resolve(&size.width, containing_width).is_none()
            || resolve(&size.height, containing_height).is_none())
    {
        let min_w = resolve(&size.min_width, containing_width).unwrap_or(0.0);
        let min_h = resolve(&size.min_height, containing_height).unwrap_or(0.0);
        let max_w = resolve(&size.max_width, containing_width).unwrap_or(f32::INFINITY);
        let max_h = resolve(&size.max_height, containing_height).unwrap_or(f32::INFINITY);
        let lower = min_h.max(min_w / ratio).max(0.0);
        if lower > max_h.min(max_w / ratio) {
            conflicting_size = Some((
                (lower * ratio).min(max_w).max(min_w),
                lower.min(max_h).max(min_h),
            ));
        }
    }
    let (content_width, content_height) = conflicting_size.unwrap_or_else(|| {
        ui_layout::resolve_custom_box_size(
            style,
            intrinsic.width,
            intrinsic.height,
            aspect_ratio,
            containing_width,
            containing_height,
            viewport_width,
            viewport_height,
        )
    });

    ContentSize {
        width: content_width + horizontal_padding_border(style),
        height: content_height + vertical_padding_border(style),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::engine::layouter::types::{TextFlowStyle, TextStyle};
    use crate::engine::renderer_model::DrawCommand;
    use ui_layout::{BoxSizing, Length, LengthOrAuto};

    #[derive(Debug)]
    struct TestNode {
        width: f32,
        height: f32,
        aspect: bool,
    }

    impl CustomNode for TestNode {
        fn draw_sized(
            &self,
            _cmd_buf: &mut Vec<DrawCommand>,
            _text_style: &TextStyle,
            _text_flow_style: &TextFlowStyle,
            _style: &Style,
            _size: ContentSize,
        ) {
        }

        fn intrinsic_size(&self) -> ContentSize {
            ContentSize {
                width: self.width,
                height: self.height,
            }
        }

        fn preserves_intrinsic_aspect_ratio(&self) -> bool {
            self.aspect
        }
    }

    fn resolve(node: &dyn CustomNode, style: &Style) -> ContentSize {
        resolve_border_box_size(node, style, None, None, 0.0, 0.0)
    }

    #[test]
    fn auto_sizes_use_intrinsic() {
        let node = TestNode {
            width: 200.0,
            height: 100.0,
            aspect: true,
        };
        let style = Style::default();
        assert_eq!(
            resolve(&node, &style),
            ContentSize {
                width: 200.0,
                height: 100.0
            }
        );
    }

    #[test]
    fn explicit_size_overrides_intrinsic() {
        let node = TestNode {
            width: 200.0,
            height: 100.0,
            aspect: false,
        };
        let style = Style {
            size: ui_layout::SizeStyle {
                width: LengthOrAuto::Length(Length::Px(50.0)),
                height: LengthOrAuto::Length(Length::Px(40.0)),
                ..Default::default()
            },
            ..Default::default()
        };
        assert_eq!(
            resolve(&node, &style),
            ContentSize {
                width: 50.0,
                height: 40.0
            }
        );
    }

    #[test]
    fn aspect_ratio_preserved_when_height_auto() {
        let node = TestNode {
            width: 200.0,
            height: 100.0,
            aspect: true,
        };
        let style = Style {
            size: ui_layout::SizeStyle {
                width: LengthOrAuto::Length(Length::Px(100.0)),
                ..Default::default()
            },
            ..Default::default()
        };
        assert_eq!(
            resolve(&node, &style),
            ContentSize {
                width: 100.0,
                height: 50.0
            }
        );
    }

    #[test]
    fn aspect_ratio_preserved_when_width_auto() {
        let node = TestNode {
            width: 200.0,
            height: 100.0,
            aspect: true,
        };
        let style = Style {
            size: ui_layout::SizeStyle {
                height: LengthOrAuto::Length(Length::Px(50.0)),
                ..Default::default()
            },
            ..Default::default()
        };
        assert_eq!(
            resolve(&node, &style),
            ContentSize {
                width: 100.0,
                height: 50.0
            }
        );
    }

    #[test]
    fn content_box_adds_padding_border() {
        let node = TestNode {
            width: 200.0,
            height: 100.0,
            aspect: false,
        };
        let style = Style {
            size: ui_layout::SizeStyle {
                width: LengthOrAuto::Length(Length::Px(100.0)),
                height: LengthOrAuto::Length(Length::Px(50.0)),
                ..Default::default()
            },
            spacing: ui_layout::Spacing {
                padding_left: Length::Px(5.0),
                padding_right: Length::Px(5.0),
                border_top: Length::Px(2.0),
                border_bottom: Length::Px(2.0),
                ..Default::default()
            },
            ..Default::default()
        };
        assert_eq!(
            resolve(&node, &style),
            ContentSize {
                width: 110.0,
                height: 54.0
            }
        );
    }

    #[test]
    fn border_box_subtracts_padding_border() {
        let node = TestNode {
            width: 200.0,
            height: 100.0,
            aspect: false,
        };
        let style = Style {
            box_sizing: BoxSizing::BorderBox,
            size: ui_layout::SizeStyle {
                width: LengthOrAuto::Length(Length::Px(120.0)),
                height: LengthOrAuto::Length(Length::Px(60.0)),
                ..Default::default()
            },
            spacing: ui_layout::Spacing {
                padding_left: Length::Px(5.0),
                padding_right: Length::Px(5.0),
                border_top: Length::Px(2.0),
                border_bottom: Length::Px(2.0),
                ..Default::default()
            },
            ..Default::default()
        };
        assert_eq!(
            resolve(&node, &style),
            ContentSize {
                width: 120.0,
                height: 60.0
            }
        );
    }

    #[test]
    fn incompatible_ratio_constraints_respect_both_axes() {
        let node = TestNode {
            width: 200.0,
            height: 100.0,
            aspect: true,
        };
        let px = |v| LengthOrAuto::Length(Length::Px(v));
        let mut style = Style::default();
        style.size.min_height = px(30.0);
        style.size.max_width = px(20.0);
        assert_eq!(
            resolve(&node, &style),
            ContentSize {
                width: 20.0,
                height: 30.0
            }
        );

        style.size = ui_layout::SizeStyle {
            min_width: px(120.0),
            max_height: px(10.0),
            ..Default::default()
        };
        assert_eq!(
            resolve(&node, &style),
            ContentSize {
                width: 120.0,
                height: 10.0
            }
        );

        style.size = ui_layout::SizeStyle {
            min_width: px(120.0),
            max_width: px(90.0),
            ..Default::default()
        };
        assert_eq!(
            resolve(&node, &style),
            ContentSize {
                width: 120.0,
                height: 60.0
            }
        );
    }

    #[test]
    fn min_width_constraint_applied() {
        let node = TestNode {
            width: 200.0,
            height: 100.0,
            aspect: false,
        };
        let style = Style {
            size: ui_layout::SizeStyle {
                width: LengthOrAuto::Length(Length::Px(50.0)),
                height: LengthOrAuto::Length(Length::Px(50.0)),
                min_width: LengthOrAuto::Length(Length::Px(80.0)),
                max_width: LengthOrAuto::Length(Length::Px(90.0)),
                ..Default::default()
            },
            ..Default::default()
        };
        assert_eq!(
            resolve(&node, &style),
            ContentSize {
                width: 80.0,
                height: 50.0
            }
        );

        let style = Style {
            size: ui_layout::SizeStyle {
                width: LengthOrAuto::Length(Length::Px(95.0)),
                min_width: LengthOrAuto::Length(Length::Px(80.0)),
                max_width: LengthOrAuto::Length(Length::Px(90.0)),
                ..Default::default()
            },
            ..Default::default()
        };
        assert_eq!(
            resolve(&node, &style),
            ContentSize {
                width: 90.0,
                height: 100.0
            }
        );
    }
}
