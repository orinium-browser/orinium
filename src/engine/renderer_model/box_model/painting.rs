//! Box model stack, text, and canvas background painting.

use super::*;

/// Push all draw commands for a single box model, returning the pop state.
#[allow(clippy::too_many_arguments)]
pub(super) fn push_box_model(
    cmd_buf: &mut Vec<DrawCommand>,
    box_model: &ui_layout::BoxModel,
    style: &crate::engine::layouter::types::ContainerStyle,
    scroll_offset_x: f32,
    scroll_offset_y: f32,
    is_inline: bool,
    clips_overflow: bool,
    draw_bg: bool,
    paint: bool,
    opacity: f32,
    context: BackgroundContext,
) -> BoxPushState {
    let border_box = box_model.border_box;
    let padding_box = box_model.padding_box;
    let content_box = box_model.content_box;

    let dx = content_box.x - border_box.x;
    let dy = content_box.y - border_box.y;

    // Inline containers lay their text out in the parent's coordinate space,
    // and every line span yields its own box model, so no transform may be
    // pushed here: otherwise the accumulated border/content offsets of all
    // line boxes would displace the inline content.
    let border = !is_inline && push_transform(cmd_buf, border_box.x, border_box.y);

    // Apply the element's CSS `transform` about the element's center
    // (CSS `transform-origin` defaults to `50% 50%`). The border translation
    // above moved the origin to the border-box top-left, so we sandwich the
    // transform with a translate to/from the center.
    let transform = !is_inline
        && style
            .transform
            .is_some_and(|t| t != AffineTransform::identity())
        && {
            let origin_x = style
                .transform_origin
                .x
                .resolve_with(Some(border_box.width), 0.0, 0.0)
                .unwrap_or(border_box.width / 2.0);
            let origin_y = style
                .transform_origin
                .y
                .resolve_with(Some(border_box.height), 0.0, 0.0)
                .unwrap_or(border_box.height / 2.0);
            let t = style.transform.expect("checked above");
            let centered = AffineTransform::translate(origin_x, origin_y)
                .then(&t)
                .then(&AffineTransform::translate(-origin_x, -origin_y));
            cmd_buf.push(DrawCommand::PushTransform {
                transform: centered,
            });
            true
        };

    // When no transform is pushed (inline), draw commands must use absolute
    // coordinates; otherwise they are already relative to the border-box
    // origin thanks to the transform above.
    let (ox, oy) = if is_inline {
        (border_box.x, border_box.y)
    } else {
        (0.0, 0.0)
    };

    // Push clip-path clip before drawing borders/backgrounds so the shape
    // clips the entire element (border-box per CSS spec).
    let clip_path_pushed = !is_inline
        && !matches!(style.clip_path, ClipPath::None)
        && border_box.width > 0.0
        && border_box.height > 0.0;

    // A zero-area clip-path (e.g. GitHub's `clip-path: rect(0 0 0 0)` on
    // `.sr-only` elements) hides the element and every descendant.
    let clip_culls = clip_path_pushed
        && clip_path_is_empty(&style.clip_path, border_box.width, border_box.height);

    // Culled subtrees draw nothing; drop the clip-path clip as well (the
    // zero-area rect is pure overhead).
    let clip_path_pushed = clip_path_pushed && !clip_culls;
    if clip_path_pushed {
        let path = clip_path_to_path(&style.clip_path, border_box.width, border_box.height);
        cmd_buf.push(DrawCommand::PushClip {
            path,
            rule: FillRule::NonZero,
        });
    }

    // A `visibility: hidden` element paints neither borders nor backgrounds,
    // but still establishes its transforms/clips so explicitly visible
    // descendants are positioned and clipped correctly.
    if paint && !clip_culls {
        draw_box_shadows(cmd_buf, &border_box, style, ox, oy, opacity);
        draw_border(cmd_buf, &border_box, &padding_box, style, ox, oy, opacity);

        if draw_bg {
            let mut background_context = context;
            background_context.own_scroll = (scroll_offset_x, scroll_offset_y);
            draw_background(
                cmd_buf,
                &border_box,
                &padding_box,
                &content_box,
                style,
                background_context,
                ox,
                oy,
                opacity,
            );
        }
        draw_outline(cmd_buf, &border_box, style, ox, oy, opacity);
    }

    // Everything below is invisible when culling; drop the clip-path and
    // overflow clips (and their pops) instead of emitting empty regions.
    let overflow_clip = !clip_culls
        && !is_inline
        && clips_overflow
        && padding_box.width > 0.0
        && padding_box.height > 0.0;
    if overflow_clip {
        cmd_buf.push(DrawCommand::PushClip {
            path: rect_path(
                padding_box.x - border_box.x,
                padding_box.y - border_box.y,
                padding_box.width,
                padding_box.height,
            ),
            rule: FillRule::NonZero,
        });
    }

    let content = !is_inline && push_transform(cmd_buf, dx, dy);
    let scroll = !is_inline && push_transform(cmd_buf, -scroll_offset_x, -scroll_offset_y);

    BoxPushState {
        border,
        transform,
        clip_path: clip_path_pushed,
        overflow_clip,
        content,
        scroll,
        cull: clip_culls,
    }
}

/// Pop commands for a single box model (reverse order of pushes).
pub(super) fn pop_box_model(cmd_buf: &mut Vec<DrawCommand>, state: BoxPushState) {
    if state.scroll {
        cmd_buf.push(DrawCommand::PopTransform);
    }
    if state.content {
        cmd_buf.push(DrawCommand::PopTransform);
    }
    if state.overflow_clip {
        cmd_buf.push(DrawCommand::PopClip);
    }
    if state.clip_path {
        cmd_buf.push(DrawCommand::PopClip);
    }
    if state.transform {
        cmd_buf.push(DrawCommand::PopTransform);
    }
    if state.border {
        cmd_buf.push(DrawCommand::PopTransform);
    }
}

/// Draw text spans for a single text node.
///
/// `paint_window` is the visible region in the space the spans are emitted in;
/// lines entirely outside it are skipped. Text is the single most expensive
/// part of command generation (every line clones the text style and its strings),
/// so not emitting the offscreen lines of a long feed matters.
pub(super) fn draw_text(
    cmd_buf: &mut Vec<DrawCommand>,
    style: &TextStyle,
    flow_style: TextFlowStyle,
    text_id: usize,
    offset: (f32, f32),
    opacity: f32,
    paint_window: Option<PaintWindow>,
) {
    if let Some(result) = TextFlowLayouter::get_result(text_id) {
        // Cloning the text style allocates (font families), so it happens once,
        // lazily, only when a line is actually painted: the offscreen text of a
        // long feed must not pay for it.
        let mut painted_style: Option<TextStyle> = None;
        for (i, line_text) in result.line_texts.iter().enumerate() {
            let span = &result.spans[i];
            let x = span.line_pos.0 + offset.0;
            let y = span.line_pos.1 + offset.1;

            // Line height is not recorded on the span, so use a generous box
            // around the glyphs; culling must never drop a visible line.
            if let Some(window) = paint_window
                && !window.intersects(
                    x,
                    y,
                    (span.x_range.end - span.x_range.start).max(1.0),
                    (flow_style.font_size * 2.0).max(1.0),
                )
            {
                continue;
            }

            // Text is composited directly onto the page surface, so
            // multiplying the color alpha by `opacity` is equivalent to a real
            // opacity layer.
            let style = painted_style.get_or_insert_with(|| {
                let mut style = style.clone();
                style.color.3 = (style.color.3 as f32 * opacity).round() as u8;
                style
            });
            cmd_buf.push(DrawCommand::DrawText {
                x,
                y,
                text: line_text.as_str().into(),
                style: style.clone(),
                flow_style,
            });

            let font_size = flow_style.font_size;
            let line_thickness = (font_size * 0.08).max(1.0);
            let line_y_adj = if line_text.is_empty() {
                y
            } else {
                y + font_size
            };
            let (line_y, draw) = match style.text_decoration {
                TextDecoration::None => (0.0, false),
                TextDecoration::Underline => (line_y_adj, true),
                TextDecoration::LineThrough => (y + font_size * 0.5, true),
                TextDecoration::Overline => (y, true),
            };

            if draw {
                cmd_buf.push(DrawCommand::Fill {
                    path: rect_path(
                        x,
                        line_y,
                        span.x_range.end - span.x_range.start,
                        line_thickness,
                    ),
                    rule: FillRule::NonZero,
                    paint: Paint {
                        brush: Brush::Solid(style.text_decoration_color.unwrap_or(style.color)),
                        opacity,
                    },
                });
            }
        }
    }
}

// --------------------------------
// Public entry point
// --------------------------------

/// Paints the canvas background (CSS Backgrounds 3 §2.11.1): the root
/// element's background is propagated to the canvas and covers the entire
/// viewport, even when the root box is shorter than the viewport. The info
/// root is the document node, so when it is transparent the background of its
/// first element child (html) is propagated instead. Only solid colors are
/// propagated; the element still paints gradient/image backgrounds on its own
/// box.
pub(super) fn emit_canvas_background(
    cmd_buf: &mut Vec<DrawCommand>,
    info: &InfoNode,
    viewport: (f32, f32),
) {
    /// Check if a background has any visible content (non-transparent color
    /// or any image/gradient layers).
    fn has_visible_background(bg: &Background) -> bool {
        bg.color.is_some_and(|c| c.3 > 0) || !bg.layers.is_empty()
    }

    /// Resolve the canvas background per CSS 2.1 §14.2 / CSS Backgrounds 3:
    /// if the root element (html) has no visible background, the canvas
    /// background is the first body child's background.
    fn resolve_canvas_background(info: &InfoNode) -> Option<&Background> {
        // Find the html element: first Container child with tag "html".
        let html = info.children.iter().find(|child| {
            if let NodeKind::Container { style, .. } = &child.kind {
                style.tag.as_deref() == Some("html")
            } else {
                false
            }
        });

        match html {
            Some(html_info) => {
                let html_bg = html_info.kind.container_bg();
                if html_bg.is_some_and(has_visible_background) {
                    html_bg
                } else {
                    // Fall back to the first body child's background.
                    html_info.children.iter().find_map(|child| {
                        if let NodeKind::Container { style, .. } = &child.kind {
                            (style.tag.as_deref() == Some("body"))
                                .then_some(child.kind.container_bg())
                                .flatten()
                        } else {
                            None
                        }
                    })
                }
            }
            None => {
                // No html element found; fall back to the first visible
                // background color in the tree (root, then children).
                let solid_color = |bg: Option<&Background>| match bg {
                    Some(bg) if bg.color.is_some_and(|c| c.3 > 0) => Some(bg.color.unwrap()),
                    _ => None,
                };
                let child_bg = || {
                    info.children
                        .iter()
                        .find_map(|child| solid_color(child.kind.container_bg()))
                };
                solid_color(info.kind.container_bg())
                    .or_else(child_bg)
                    .and_then(|_| {
                        // Return a reference to the first background with visible color.
                        info.kind
                            .container_bg()
                            .filter(|bg| has_visible_background(bg))
                            .or_else(|| {
                                info.children.iter().find_map(|child| {
                                    child
                                        .kind
                                        .container_bg()
                                        .filter(|bg| has_visible_background(bg))
                                })
                            })
                    })
            }
        }
    }

    let background = resolve_canvas_background(info);
    let Some(bg) = background else {
        // Fall back to the previous behavior: first solid color found in the
        // tree (root, then children).
        let solid_color = |bg: Option<&Background>| match bg {
            Some(bg) if bg.color.is_some_and(|c| c.3 > 0) => Some(bg.color.unwrap()),
            _ => None,
        };
        let child_bg = || {
            info.children
                .iter()
                .find_map(|child| solid_color(child.kind.container_bg()))
        };
        let background = solid_color(info.kind.container_bg()).or_else(child_bg);
        let Some(color) = background else {
            return;
        };
        cmd_buf.push(DrawCommand::Fill {
            path: rect_path(0.0, 0.0, viewport.0, viewport.1),
            rule: FillRule::NonZero,
            paint: Paint {
                brush: Brush::Solid(color),
                opacity: 1.0,
            },
        });
        return;
    };

    // Paint solid color first (bottom-most layer).
    if let Some(color) = bg.color.filter(|c| c.3 > 0) {
        cmd_buf.push(DrawCommand::Fill {
            path: rect_path(0.0, 0.0, viewport.0, viewport.1),
            rule: FillRule::NonZero,
            paint: Paint {
                brush: Brush::Solid(color),
                opacity: 1.0,
            },
        });
    }

    // Paint image/gradient layers bottom-to-top, each covering the viewport.
    for layer in bg.layers.iter().rev() {
        match &layer.image {
            Some(BackgroundImage::Gradient(g)) => {
                cmd_buf.push(DrawCommand::Fill {
                    path: rect_path(0.0, 0.0, viewport.0, viewport.1),
                    rule: FillRule::NonZero,
                    paint: Paint {
                        brush: Brush::Gradient(g.clone()),
                        opacity: 1.0,
                    },
                });
            }
            Some(BackgroundImage::Image {
                image: Some(image), ..
            }) => {
                cmd_buf.push(DrawCommand::Fill {
                    path: rect_path(0.0, 0.0, viewport.0, viewport.1),
                    rule: FillRule::NonZero,
                    paint: Paint {
                        brush: Brush::Image(image.clone()),
                        opacity: 1.0,
                    },
                });
            }
            Some(BackgroundImage::Image { image: None, .. }) => {}
            None => {}
        }
    }
}
