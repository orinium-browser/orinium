//! Background painting and tile geometry.

use super::*;

pub(super) fn background_box_rect(
    rect: &ui_layout::Rect,
    border_box: &ui_layout::Rect,
    ox: f32,
    oy: f32,
) -> (f32, f32, f32, f32) {
    (
        rect.x - border_box.x + ox,
        rect.y - border_box.y + oy,
        rect.width.max(0.0),
        rect.height.max(0.0),
    )
}

pub(super) fn background_box_path(
    border_box: &ui_layout::Rect,
    target: &ui_layout::Rect,
    border_radius: &BorderRadius,
    ox: f32,
    oy: f32,
) -> Path {
    let bw_top = (target.y - border_box.y).max(0.0);
    let bw_bottom = (border_box.y + border_box.height - (target.y + target.height)).max(0.0);
    let bw_left = (target.x - border_box.x).max(0.0);
    let bw_right = (border_box.x + border_box.width - (target.x + target.width)).max(0.0);
    let outer = clamp_radii(
        resolve_outer_radii(border_radius, border_box.width, border_box.height),
        border_box.width,
        border_box.height,
    );
    let inner = clamp_radii(
        inner_radii(outer, bw_left, bw_top, bw_right, bw_bottom),
        target.width.max(0.0),
        target.height.max(0.0),
    );
    let (x, y, width, height) = background_box_rect(target, border_box, ox, oy);
    rounded_rect_path(x, y, width, height, inner[0], inner[1], inner[2], inner[3])
}

pub(super) fn background_box_for_clip<'a>(
    clip: BackgroundClip,
    border_box: &'a ui_layout::Rect,
    padding_box: &'a ui_layout::Rect,
    content_box: &'a ui_layout::Rect,
) -> &'a ui_layout::Rect {
    match clip {
        BackgroundClip::BorderBox => border_box,
        BackgroundClip::PaddingBox => padding_box,
        BackgroundClip::ContentBox => content_box,
    }
}

pub(super) fn background_box_for_origin<'a>(
    origin: BackgroundOrigin,
    border_box: &'a ui_layout::Rect,
    padding_box: &'a ui_layout::Rect,
    content_box: &'a ui_layout::Rect,
) -> &'a ui_layout::Rect {
    match origin {
        BackgroundOrigin::BorderBox => border_box,
        BackgroundOrigin::PaddingBox => padding_box,
        BackgroundOrigin::ContentBox => content_box,
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct BackgroundContext {
    pub(super) accumulated_scroll: (f32, f32),
    pub(super) border_page_origin: (f32, f32),
    pub(super) viewport_size: (f32, f32),
    pub(super) own_scroll: (f32, f32),
    pub(super) is_fixed_position: bool,
}

/// Draw the background layers using each layer's origin, clip, repeat, size,
/// position, and attachment. Coordinates are relative to the border-box origin
/// when `ox`/`oy` are zero; otherwise they are added for inline boxes.
pub(super) fn draw_background(
    cmd_buf: &mut Vec<DrawCommand>,
    border_box: &ui_layout::Rect,
    padding_box: &ui_layout::Rect,
    content_box: &ui_layout::Rect,
    style: &ContainerStyle,
    context: BackgroundContext,
    ox: f32,
    oy: f32,
    opacity: f32,
) {
    // CSS paints the background color beneath every layer, clipped by the
    // final layer's background-clip box (border-box by default).
    let color_clip = style
        .background
        .layers
        .last()
        .map_or(BackgroundClip::BorderBox, |layer| layer.clip);
    let color_target = background_box_for_clip(color_clip, border_box, padding_box, content_box);
    let color_path = background_box_path(border_box, color_target, &style.border_radius, ox, oy);
    if let Some(color) = style.background.color
        && color.3 > 0
    {
        cmd_buf.push(DrawCommand::Fill {
            path: color_path,
            rule: FillRule::NonZero,
            paint: Paint {
                brush: Brush::Solid(color),
                opacity,
            },
        });
    }

    // Image/gradient layers are stored bottom-to-top; paint top-to-bottom.
    for layer in style.background.layers.iter().rev() {
        let clip_target = background_box_for_clip(layer.clip, border_box, padding_box, content_box);
        let clip_path = background_box_path(border_box, clip_target, &style.border_radius, ox, oy);
        let origin_target =
            background_box_for_origin(layer.origin, border_box, padding_box, content_box);
        let (origin_x, origin_y, origin_width, origin_height) =
            background_box_rect(origin_target, border_box, ox, oy);

        // `local` moves with the element's own scrolled content. `fixed` is
        // anchored to the viewport and cancels ancestor scroll, including the
        // viewport scroll of the root scroll container.
        let fixed_scroll = if context.is_fixed_position {
            (0.0, 0.0)
        } else {
            context.accumulated_scroll
        };
        let fixed_origin_x = fixed_scroll.0 - context.border_page_origin.0 + ox;
        let fixed_origin_y = fixed_scroll.1 - context.border_page_origin.1 + oy;
        let (area_width, area_height, origin_x, origin_y) = match layer.attachment {
            BackgroundAttachment::Fixed => (
                context.viewport_size.0,
                context.viewport_size.1,
                fixed_origin_x,
                fixed_origin_y,
            ),
            BackgroundAttachment::Local | BackgroundAttachment::Scroll => {
                (origin_width, origin_height, origin_x, origin_y)
            }
        };
        let local_scroll = if matches!(layer.attachment, BackgroundAttachment::Local) {
            context.own_scroll
        } else {
            (0.0, 0.0)
        };

        match &layer.image {
            Some(BackgroundImage::Gradient(g)) => {
                let gradient_path = match layer.attachment {
                    BackgroundAttachment::Fixed => rect_path(
                        fixed_origin_x,
                        fixed_origin_y,
                        context.viewport_size.0,
                        context.viewport_size.1,
                    ),
                    BackgroundAttachment::Local => {
                        offset_path(&clip_path, -context.own_scroll.0, -context.own_scroll.1)
                    }
                    BackgroundAttachment::Scroll => clip_path.clone(),
                };
                if matches!(layer.attachment, BackgroundAttachment::Scroll) {
                    cmd_buf.push(DrawCommand::Fill {
                        path: gradient_path,
                        rule: FillRule::NonZero,
                        paint: Paint {
                            brush: Brush::Gradient(g.clone()),
                            opacity,
                        },
                    });
                } else {
                    cmd_buf.push(DrawCommand::PushClip {
                        path: clip_path.clone(),
                        rule: FillRule::NonZero,
                    });
                    cmd_buf.push(DrawCommand::Fill {
                        path: gradient_path,
                        rule: FillRule::NonZero,
                        paint: Paint {
                            brush: Brush::Gradient(g.clone()),
                            opacity,
                        },
                    });
                    cmd_buf.push(DrawCommand::PopClip);
                }
            }
            Some(BackgroundImage::Image {
                source: _,
                image: Some(image),
            }) => {
                let (image_width, image_height) = resolve_background_image_size(
                    image.width() as f32,
                    image.height() as f32,
                    area_width,
                    area_height,
                    layer.size,
                );
                if image_width > 0.0 && image_height > 0.0 {
                    let image_x =
                        resolve_background_axis(area_width, image_width, layer.position.x)
                            - local_scroll.0;
                    let image_y =
                        resolve_background_axis(area_height, image_height, layer.position.y)
                            - local_scroll.1;
                    let (xs, tile_width) =
                        background_tile_positions(image_x, image_width, area_width, layer.repeat.x);
                    let (ys, tile_height) = background_tile_positions(
                        image_y,
                        image_height,
                        area_height,
                        layer.repeat.y,
                    );
                    cmd_buf.push(DrawCommand::PushClip {
                        path: clip_path,
                        rule: FillRule::NonZero,
                    });
                    for tile_y in ys {
                        for tile_x in &xs {
                            cmd_buf.push(DrawCommand::Fill {
                                path: rect_path(
                                    origin_x + *tile_x,
                                    origin_y + tile_y,
                                    tile_width,
                                    tile_height,
                                ),
                                rule: FillRule::NonZero,
                                paint: Paint {
                                    brush: Brush::Image(image.clone()),
                                    opacity,
                                },
                            });
                        }
                    }
                    cmd_buf.push(DrawCommand::PopClip);
                }
            }
            Some(BackgroundImage::Image { image: None, .. }) => {}
            None => {}
        }
    }
}

pub(super) fn resolve_background_dimension(
    dimension: BackgroundDimension,
    area: f32,
) -> Option<f32> {
    match dimension {
        BackgroundDimension::Auto => None,
        BackgroundDimension::Length(value) => Some(value.max(0.0)),
        BackgroundDimension::Percent(value) => Some((area * value).max(0.0)),
    }
}

pub(super) fn resolve_background_image_size(
    intrinsic_width: f32,
    intrinsic_height: f32,
    area_width: f32,
    area_height: f32,
    size: BackgroundSize,
) -> (f32, f32) {
    if intrinsic_width <= 0.0 || intrinsic_height <= 0.0 {
        return (0.0, 0.0);
    }
    let ratio = intrinsic_width / intrinsic_height;
    match size {
        BackgroundSize::Auto => (intrinsic_width, intrinsic_height),
        BackgroundSize::Contain | BackgroundSize::Cover => {
            let fit = if size == BackgroundSize::Contain {
                ObjectFit::Contain
            } else {
                ObjectFit::Cover
            };
            fit.fitted_size(
                (intrinsic_width, intrinsic_height),
                (area_width, area_height),
            )
        }
        BackgroundSize::Explicit { width, height } => {
            let width = resolve_background_dimension(width, area_width);
            let height = resolve_background_dimension(height, area_height);
            match (width, height) {
                (Some(width), Some(height)) => (width, height),
                (Some(width), None) => (width, width / ratio),
                (None, Some(height)) => (height * ratio, height),
                (None, None) => (intrinsic_width, intrinsic_height),
            }
        }
    }
}

pub(super) fn resolve_background_axis(
    area: f32,
    image: f32,
    position: BackgroundPositionAxis,
) -> f32 {
    position.resolve(area - image, area)
}

pub(super) fn repeated_tile_positions(base: f32, tile: f32, area: f32) -> Vec<f32> {
    let mut start = base;
    while start > 0.0 {
        start -= tile;
    }
    while start + tile <= 0.0 {
        start += tile;
    }
    let mut positions = Vec::new();
    let mut position = start;
    while position < area && positions.len() < 512 {
        positions.push(position);
        position += tile;
    }
    positions
}

/// Return tile offsets and the tile extent for one axis. `round` changes the
/// tile extent so a whole number of tiles fills the area; `space` keeps the
/// tile extent and distributes the remaining space between tiles.
pub(super) fn background_tile_positions(
    base: f32,
    tile: f32,
    area: f32,
    repeat: BackgroundRepeatAxis,
) -> (Vec<f32>, f32) {
    if tile <= 0.0 || area <= 0.0 {
        return (vec![base], tile);
    }
    match repeat {
        BackgroundRepeatAxis::NoRepeat => (vec![base], tile),
        BackgroundRepeatAxis::Repeat => (repeated_tile_positions(base, tile, area), tile),
        BackgroundRepeatAxis::Space => {
            let count = (area / tile).floor().max(1.0) as usize;
            if count <= 1 {
                return (vec![base], tile);
            }
            let gap = (area - count as f32 * tile) / (count as f32 - 1.0);
            let positions = (0..count)
                .map(|index| index as f32 * (tile + gap))
                .collect();
            (positions, tile)
        }
        BackgroundRepeatAxis::Round => {
            let count = (area / tile).round().max(1.0) as usize;
            let rounded_tile = area / count as f32;
            (
                repeated_tile_positions(base, rounded_tile, area),
                rounded_tile,
            )
        }
    }
}
