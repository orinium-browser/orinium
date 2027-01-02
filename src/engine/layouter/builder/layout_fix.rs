use crate::engine::layouter::shift::shift_box;
use crate::engine::layouter::text_layouter::TextFlowLayouter;
use crate::engine::layouter::types::{GridColumnSizing, InfoNode, NodeKind, TextAlign, WhiteSpace};
use ui_layout::{
    AutoSizeBehavior, Display, GridPlacement, GridPlacementEnd, GridRepeat, GridTrack,
    InnerDisplay, LayoutChild, LayoutNode, Length, LengthOrAuto, OuterDisplay,
};

// ---------------------------------------------------------------------------
// orinium internal helpers
// ---------------------------------------------------------------------------

/// Returns `true` when `info` represents a whitespace-only text node that
/// renders as a single collapsible space.
///
/// `white_space` is the computed `white-space` of the element that owns the
/// text. Per CSS, `pre`, `pre-wrap`, and `break-spaces` preserve whitespace
/// and must not be collapsed even at block boundaries.
pub fn is_collapsible_whitespace_info(info: &InfoNode, white_space: WhiteSpace) -> bool {
    // Preserved-whitespace modes keep all whitespace, including at boundaries.
    if !matches!(white_space, WhiteSpace::Normal | WhiteSpace::Nowrap) {
        return false;
    }
    matches!(&info.kind, NodeKind::Text { text, .. } if text.trim().is_empty())
}

/// Returns `true` when `child` is a block-level layout child — i.e. it has
/// `outer: Block` display, or it is a shrink-to-fit `FlowRoot` (an anonymous
/// flex/grid wrapper).
pub fn is_block_layout_child(child: &LayoutChild) -> bool {
    child.node().is_some_and(|node| {
        node.style().display.outer() == Some(OuterDisplay::Block)
            || (node.style().display.inner() == Some(InnerDisplay::FlowRoot)
                && node.style().size.auto_behavior == AutoSizeBehavior::ShrinkToFit)
    })
}

// ---------------------------------------------------------------------------
// ui_layout bug fixes
// ---------------------------------------------------------------------------

/// **Bug fix:** `grid-template-columns`, `width`
///
/// During the intrinsic grid pass `ui_layout` measures block flex containers
/// with their containing width. In a template such as `1fr auto 1fr`, that
/// makes the auto track take the entire grid and leaves both fraction tracks
/// at zero. The first layout still records the flex contents' actual extent in
/// `children_box`, so use that intrinsic width and let a second layout resolve
/// the tracks correctly.
pub fn constrain_auto_grid_track_items(node: &mut LayoutNode) -> bool {
    let mut changed = false;
    for child in &mut node.children {
        if let LayoutChild::Node(child) = child {
            changed |= constrain_auto_grid_track_items(child);
        }
    }

    changed |= shrink_intrinsic_grid(node);
    changed |= stretch_fraction_rows_to_min_height(node);
    changed |= include_constrained_grid_item_height(node);

    if node.style().display.inner() != Some(InnerDisplay::Grid)
        || node.style().grid_template_columns.is_empty()
    {
        return changed;
    }

    let mut item_index = 0usize;
    let grid_template_columns = node.style().grid_template_columns.clone();
    for child in &mut node.children {
        let LayoutChild::Node(child) = child else {
            continue;
        };
        if child.style().display == Display::None || child.style().position.kind.is_out_of_flow() {
            continue;
        }

        let auto_track = grid_template_columns
            .get(item_index)
            .is_some_and(|track| matches!(track, GridTrack::Breadth(LengthOrAuto::Auto)));
        item_index += 1;
        if child.style().aspect_ratio.is_some()
            && matches!(child.children.as_slice(), [LayoutChild::Custom(_)])
        {
            changed |= size_grid_image_row(child);
            continue;
        }
        let self_aligned = child.style().spacing.margin_left == LengthOrAuto::Auto
            || child.style().spacing.margin_right == LengthOrAuto::Auto;
        if (!auto_track && !self_aligned) || child.style().size.width != LengthOrAuto::Auto {
            continue;
        }
        let Some(model) = child.layout_box.iter().next() else {
            continue;
        };
        let intrinsic_width = model.children_box.width.max(0.0);
        if intrinsic_width > 0.0 && intrinsic_width + 0.5 < model.content_box.width {
            child.style_mut().size.width = LengthOrAuto::Length(Length::Px(intrinsic_width));
            changed = true;
        }
    }

    changed
}

/// Single-column intrinsic grids take the largest in-flow contribution.
/// At this point each replaced item has already resolved its own min/max
/// constraints and intrinsic ratio, including dimensions transferred from height.
fn shrink_intrinsic_grid(node: &mut LayoutNode) -> bool {
    let style = node.style();
    if style.display.inner() != Some(InnerDisplay::Grid)
        || style.size.width != LengthOrAuto::Auto
        || style.size.auto_behavior != AutoSizeBehavior::ShrinkToFit
        || style.grid_template_columns.len() > 1
    {
        return false;
    }
    let Some(mut width) = node
        .children
        .iter()
        .filter_map(LayoutChild::node)
        .filter(|child| {
            !child.style().position.kind.is_out_of_flow() && child.style().display != Display::None
        })
        .filter_map(|child| {
            child
                .layout_box
                .iter()
                .next()
                .map(|model| model.border_box.width)
        })
        .reduce(f32::max)
    else {
        return false;
    };
    if style.box_sizing == ui_layout::BoxSizing::BorderBox
        && let Some(model) = node.layout_box.iter().next()
    {
        width += model.border_box.width - model.content_box.width;
    }
    node.style_mut().size.width = LengthOrAuto::Length(Length::Px(width));
    true
}

/// Grid measures the row before percentage widths can resolve against their
/// columns. Feed the height from the placed image back into track sizing.
/// The content child retains the original auto height across viewport changes.
fn size_grid_image_row(image: &mut LayoutNode) -> bool {
    let [LayoutChild::Custom(content)] = image.children.as_slice() else {
        return false;
    };
    let style = content.style();
    let Some(ratio) = style.aspect_ratio else {
        return false;
    };
    let size = &style.size;
    let depends_on_column = [&size.width, &size.min_width, &size.max_width].into_iter().any(|value| {
        matches!(value, LengthOrAuto::Length(length) if length.resolve_with(None, 0.0, 0.0).is_none())
    });
    if !depends_on_column
        || size.height != LengthOrAuto::Auto
        || size.min_height != LengthOrAuto::Auto
        || size.max_height != LengthOrAuto::Auto
        || style.item_style.align_self == Some(ui_layout::AlignItems::Stretch)
    {
        return false;
    }
    let Some(model) = image.layout_box.iter().next() else {
        return false;
    };
    let mut height = model.content_box.width / ratio.get();
    if style.box_sizing == ui_layout::BoxSizing::BorderBox {
        height += model.border_box.height - model.content_box.height;
    }
    let height = LengthOrAuto::Length(Length::Px(height));
    if image.style().size.height == height {
        return false;
    }
    image.style_mut().size.height = height;
    true
}

/// **Supplement:** constrained grid items, implicit rows
///
/// The grid backend can leave an auto-sized grid shorter than a placed item
/// whose explicit `min-height` exceeds the row's intrinsic contribution. Use
/// the laid-out item extent to grow the auto-sized grid, then let the normal
/// second layout pass recompute downstream positions.
fn include_constrained_grid_item_height(node: &mut LayoutNode) -> bool {
    if node.style().display.inner() != Some(InnerDisplay::Grid)
        || node.style().size.height != LengthOrAuto::Auto
    {
        return false;
    }

    let Some(current_height) = node
        .layout_box
        .iter()
        .next()
        .map(|model| model.border_box.height)
    else {
        return false;
    };
    let required_height = node
        .children
        .iter()
        .filter_map(LayoutChild::node)
        .filter(|child| {
            child.style().display != Display::None
                && !child.style().position.kind.is_out_of_flow()
                && (child.style().size.height != LengthOrAuto::Auto
                    || child.style().size.min_height != LengthOrAuto::Auto
                    || child.style().size.max_height != LengthOrAuto::Auto)
        })
        .filter_map(|child| {
            child
                .layout_box
                .iter()
                .next()
                .map(|model| model.border_box.y + model.border_box.height)
        })
        .fold(current_height, f32::max);

    if required_height > current_height + 0.5 {
        node.style_mut().size.height = LengthOrAuto::Length(Length::Px(required_height));
        true
    } else {
        false
    }
}

/// **Supplement:** `min-height`, fractional grid rows
///
/// `ui_layout` lays out fractional rows using `height`, but does not use a
/// definite `min-height` as the available grid size. Promote the minimum to
/// the same height constraint when the current grid tracks leave unused
/// space. Keeping the original length preserves viewport-relative sizing.
fn stretch_fraction_rows_to_min_height(node: &mut LayoutNode) -> bool {
    if node.style().display.inner() != Some(InnerDisplay::Grid)
        || node.style().size.height != LengthOrAuto::Auto
        || !node
            .style()
            .grid_template_rows
            .iter()
            .any(|track| matches!(track, GridTrack::Flex(factor) if *factor > 0.0))
    {
        return false;
    }

    let LengthOrAuto::Length(min_height) = &node.style().size.min_height else {
        return false;
    };
    let Some(model) = node.layout_box.iter().next() else {
        return false;
    };
    if model.children_box.height + 0.5 >= model.content_box.height {
        return false;
    }

    node.style_mut().size.height = LengthOrAuto::Length(min_height.clone());
    true
}

/// **Supplement:** `grid-template-columns`
///
/// `ui_layout` sizes an implicit `auto` column to its max-content contribution
/// but does not stretch it into the remaining inline space. For a grid with no
/// explicit columns and only auto-placed items, model the single implicit
/// column as `minmax(auto, 1fr)`:
/// it keeps the intrinsic minimum and consumes the available space, as the
/// implicit auto track should with the default `justify-content: normal`.
pub fn stretch_single_implicit_grid_column(node: &mut LayoutNode) {
    for child in &mut node.children {
        if let LayoutChild::Node(child) = child {
            stretch_single_implicit_grid_column(child);
        }
    }

    if node.style().display.inner() != Some(InnerDisplay::Grid)
        || !node.style().grid_template_columns.is_empty()
        || !node.style().grid_template_areas.is_empty()
    {
        return;
    }

    let auto_placed_items_only = node.children.iter().all(|child| {
        child.node().is_none_or(|child| {
            child.style().display == Display::None
                || child.style().position.kind.is_out_of_flow()
                || child.style().grid_column == GridPlacement::default()
        })
    });
    if auto_placed_items_only {
        node.style_mut().grid_template_columns = vec![GridTrack::MinMax(
            Box::new(GridTrack::Breadth(LengthOrAuto::Auto)),
            Box::new(GridTrack::Flex(1.0)),
        )];
    }
}

/// **Bug fix:** `display`, `margin-left`, `margin-right`
///
/// `ui_layout` advances past an inline flow-root using its content width.
/// CSS inline-blocks advance by their margin-box width instead. Adjacent
/// atomic inline boxes end up overlapping their padding or horizontal margins.
pub fn correct_atomic_inline_spacing(node: &mut LayoutNode) {
    correct_atomic_inline_spacing_impl(node, None);
}

/// Like [`correct_atomic_inline_spacing`], but accepts an [`InfoNode`] so that
/// per-child `text-align` information is available during correction.
pub fn correct_atomic_inline_spacing_with_info(node: &mut LayoutNode, info: &InfoNode) {
    correct_atomic_inline_spacing_impl(node, Some(info));
}

/// Core implementation of atomic-inline spacing correction. When `info` is
/// supplied, `text-align` from the container is respected for the first item on
/// each line.
fn correct_atomic_inline_spacing_impl(node: &mut LayoutNode, info: Option<&InfoNode>) {
    let containing_rect = node.layout_box.iter().next().map(|model| model.content_box);
    let containing_width = containing_rect.map(|rect| rect.width);
    let text_align = info
        .and_then(|info| match &info.kind {
            NodeKind::Container { style, .. } => Some(style.text_align),
            _ => None,
        })
        .unwrap_or_default();
    let wraps_inline_content = matches!(
        node.style().display.inner(),
        Some(InnerDisplay::Flow | InnerDisplay::FlowRoot)
    );
    let mut previous: Option<(f32, f32)> = None;
    let mut line_y: Option<f32> = None;
    let mut line_bottom = 0.0;
    let mut line_margin_bottom = 0.0;

    for (child_index, child) in node.children.iter_mut().enumerate() {
        // Recurse into nested nodes. Custom children have no nested layout node.
        let child_info = info.and_then(|info| info.children.get(child_index));

        // Determine the child's rect and whether it is an inline box.
        let (
            rect,
            is_atomic_inline,
            is_block,
            margin_left,
            margin_right,
            margin_top,
            margin_bottom,
        ) = match child {
            ui_layout::LayoutChild::Node(node_child) => {
                correct_atomic_inline_spacing_impl(node_child, child_info);
                let Some(model) = node_child.layout_box.iter().next() else {
                    continue;
                };
                let rect = model.border_box;
                let atomic = node_child.style().display.outer() == Some(OuterDisplay::Inline)
                    && node_child.style().display.inner() != Some(InnerDisplay::Flow);
                let block = matches!(node_child.layout_box, ui_layout::LayoutBox::BlockBox(_));
                let ml = fixed_nonnegative_px(&node_child.style().spacing.margin_left);
                let mr = fixed_nonnegative_px(&node_child.style().spacing.margin_right);
                let mt = fixed_nonnegative_px(&node_child.style().spacing.margin_top);
                let mb = fixed_nonnegative_px(&node_child.style().spacing.margin_bottom);
                (rect, atomic, block, ml, mr, mt, mb)
            }
            ui_layout::LayoutChild::Custom(custom) => {
                let Some(result) = custom.result() else {
                    continue;
                };
                let rect = result.box_model.border_box;
                let atomic = custom.style().display.outer() == Some(OuterDisplay::Inline)
                    && custom.style().display.inner() != Some(InnerDisplay::Flow);
                // Custom objects are never block boxes here.
                let ml = fixed_nonnegative_px(&custom.style().spacing.margin_left);
                let mr = fixed_nonnegative_px(&custom.style().spacing.margin_right);
                let mt = fixed_nonnegative_px(&custom.style().spacing.margin_top);
                let mb = fixed_nonnegative_px(&custom.style().spacing.margin_bottom);
                (rect, atomic, false, ml, mr, mt, mb)
            }
            _ => continue,
        };

        let is_inline = !is_block;

        if is_block {
            previous = None;
            line_y = None;
            continue;
        }

        if !is_inline {
            continue;
        }

        if line_y.is_none_or(|y| (y - rect.y).abs() >= 0.5) {
            previous = None;
            line_y = Some(rect.y);
            line_bottom = rect.bottom();
            line_margin_bottom = margin_bottom;
        }

        // Only atomic inlines are shifted; track every inline for spacing.
        if is_atomic_inline {
            let line_origin_x = || {
                let margin_width = margin_left + rect.width + margin_right;
                let aligned_x = containing_rect.map_or(rect.x, |containing| {
                    let free_space = (containing.width - margin_width).max(0.0);
                    match text_align {
                        TextAlign::Left => 0.0,
                        TextAlign::Center => free_space / 2.0,
                        TextAlign::Right => free_space,
                    }
                });
                aligned_x + margin_left
            };

            let mut desired_x = match previous {
                Some((right, previous_margin_right)) => right + previous_margin_right + margin_left,
                None => line_origin_x(),
            };
            let mut desired_y = rect.y;
            let exceeds_line = previous.is_some()
                && wraps_inline_content
                && containing_width
                    .is_some_and(|width| desired_x + rect.width + margin_right > width + 0.5);
            if exceeds_line {
                desired_x = line_origin_x();
                desired_y = line_bottom + line_margin_bottom + margin_top;
                line_bottom = desired_y + rect.height;
                line_margin_bottom = margin_bottom;
            }

            // Apply shift to the node/custom layout box.
            match child {
                ui_layout::LayoutChild::Node(node_child) => {
                    let shift_x = desired_x - rect.x;
                    if shift_x.abs() >= 0.01 {
                        shift_box(&mut node_child.layout_box, shift_x, 0.0);
                    }
                    let shift_y = desired_y - rect.y;
                    if shift_y.abs() >= 0.01 {
                        shift_box(&mut node_child.layout_box, 0.0, shift_y);
                    }
                }
                ui_layout::LayoutChild::Custom(custom) => {
                    if let Some(result) = custom.result_mut() {
                        let shift_x = desired_x - result.box_model.border_box.x;
                        let shift_y = desired_y - result.box_model.border_box.y;
                        result.box_model.border_box.x += shift_x;
                        result.box_model.border_box.y += shift_y;
                        result.box_model.padding_box.x += shift_x;
                        result.box_model.padding_box.y += shift_y;
                        result.box_model.content_box.x += shift_x;
                        result.box_model.content_box.y += shift_y;
                    }
                }
                _ => {}
            }

            line_bottom = line_bottom.max(desired_y + rect.height);
            line_margin_bottom = line_margin_bottom.max(margin_bottom);
            previous = Some((desired_x + rect.width, margin_right));
        } else {
            // Non-atomic inline: do not shift, but advance the cursor.
            previous = Some((rect.x + rect.width, margin_right));
            line_bottom = line_bottom.max(rect.bottom());
            line_margin_bottom = line_margin_bottom.max(margin_bottom);
        }
    }

    expand_auto_inline_width_to_children(node);
    correct_single_row_grid_inline_alignment(node);
}

/// **Supplement:** `width`
///
/// `ui_layout` does not handle `width: auto` for inline containers wrapping
/// block children. Grow the inline container's width to accommodate the
/// widest child's margin box.
fn expand_auto_inline_width_to_children(node: &mut LayoutNode) {
    if node.style().display.outer() != Some(OuterDisplay::Inline)
        || node.style().size.width != LengthOrAuto::Auto
    {
        return;
    }
    // Use the margin-box width of the widest child.
    let required_width = node
        .children
        .iter()
        .filter_map(LayoutChild::node)
        .filter_map(|child| {
            child.layout_box.iter().next().map(|model| {
                model.border_box.right() + fixed_nonnegative_px(&child.style().spacing.margin_right)
            })
        })
        .fold(0.0, f32::max);
    if required_width <= 0.0 {
        return;
    }
    if let Some(model) = node.layout_box.iter().next() {
        let extra = required_width - model.content_box.width;
        if extra > 0.0 {
            match &mut node.layout_box {
                ui_layout::LayoutBox::BlockBox(model) => {
                    model.content_box.width += extra;
                    model.padding_box.width += extra;
                    model.border_box.width += extra;
                    model.children_box.width = model.children_box.width.max(required_width);
                }
                ui_layout::LayoutBox::InlineBox(inline) => {
                    inline.box_model.content_box.width += extra;
                    inline.box_model.padding_box.width += extra;
                    inline.box_model.border_box.width += extra;
                    inline.box_model.children_box.width =
                        inline.box_model.children_box.width.max(required_width);
                    if let Some(last) = inline.line_spans.last_mut() {
                        last.x_range.end += extra;
                    }
                }
                ui_layout::LayoutBox::None => {}
            }
        }
    }
}

// ---------------------------------------------------------------------------
// ui_layout feature supplements
// ---------------------------------------------------------------------------

/// **Supplement:** custom flex item `layout` method
///
/// `ui_layout` measures and positions direct custom flex items but does not
/// call their `layout` method. Render-time text-flow lookup therefore finds no
/// spans for text directly inside an `inline-flex` element. Walk the tree and
/// invoke `layout` for any custom flex item whose result is missing.
pub fn refresh_missing_text_layout_results(
    layout: &mut LayoutNode,
    info: &InfoNode,
    viewport: (f32, f32),
) {
    let containing = layout
        .layout_box
        .iter()
        .next()
        .map(|model| (model.content_box.width, model.content_box.height))
        .unwrap_or(viewport);

    for (layout_child, info_child) in layout.children.iter_mut().zip(&info.children) {
        match (layout_child, &info_child.kind) {
            (LayoutChild::Node(child), _) => {
                refresh_missing_text_layout_results(child, info_child, viewport);
            }
            (LayoutChild::Custom(custom), NodeKind::Text { text_id, .. })
                if TextFlowLayouter::get_result(*text_id).is_none() =>
            {
                let Some(box_model) = custom.result().map(|result| result.box_model.clone()) else {
                    continue;
                };
                let line_height = custom
                    .style()
                    .line_height
                    .resolve_with(Some(containing.0), viewport.0, viewport.1)
                    .unwrap_or(box_model.border_box.height);
                let _ = custom.layouter_mut().layout(&ui_layout::LayoutContext {
                    containing_block_width: Some(containing.0),
                    containing_block_height: Some(containing.1),
                    start_pos: (box_model.border_box.x, box_model.border_box.y),
                    available_inline_size: box_model.border_box.width.max(1.0),
                    float_space: None,
                    line_height,
                    viewport_width: viewport.0,
                    viewport_height: viewport.1,
                });
            }
            _ => {}
        }
    }
}

/// **Supplement:** `margin-left`, `margin-right`, `column-gap`
///
/// `ui_layout` does not implement `margin-inline: auto` for grid items. When
/// grid items land in a single implicit column, resolve auto left/right
/// margins against that column so items are horizontally centered or
/// right-aligned.
fn correct_single_row_grid_inline_alignment(node: &mut LayoutNode) {
    if node.style().display.inner() != Some(InnerDisplay::Grid) {
        return;
    }
    let Some(content_box) = node.layout_box.iter().next().map(|model| model.content_box) else {
        return;
    };
    let column_gap = fixed_nonnegative_px(&node.style().column_gap);
    let item_indices: Vec<usize> = node
        .children
        .iter()
        .enumerate()
        .filter_map(|(index, child)| {
            child.node().and_then(|child| {
                (child.style().display != Display::None
                    && !child.style().position.kind.is_out_of_flow())
                .then_some(index)
            })
        })
        .collect();
    let one_column = node.style().grid_template_columns.len() == 1
        && item_indices.iter().all(|index| {
            node.children[*index]
                .node()
                .is_some_and(|child| child.style().grid_column == GridPlacement::default())
        });
    if one_column {
        for index in item_indices {
            let child = node.children[index].node_mut().expect("grid item");
            let left_auto = child.style().spacing.margin_left == LengthOrAuto::Auto;
            let right_auto = child.style().spacing.margin_right == LengthOrAuto::Auto;
            if !left_auto && !right_auto {
                continue;
            }
            let Some(model) = child.layout_box.iter().next() else {
                continue;
            };
            let free_space = (content_box.width - model.border_box.width).max(0.0);
            let offset = match (left_auto, right_auto) {
                (true, true) => free_space / 2.0,
                (true, false) => free_space,
                _ => 0.0,
            };
            shift_box(&mut child.layout_box, offset, 0.0);
        }
        return;
    }

    if item_indices.len() > node.style().grid_template_columns.len() {
        return;
    }
    // Only correct auto-margin alignment when every declared column has an
    // item. Otherwise trailing empty tracks would be folded into the free
    // space and shift an item out of its own track (e.g. a centered `main`
    // drifting right on pages without a third column's content).
    if item_indices.len() != node.style().grid_template_columns.len() {
        return;
    }

    for (position, index) in item_indices.iter().copied().enumerate() {
        let next_x = item_indices
            .get(position + 1)
            .and_then(|next| node.children[*next].node())
            .and_then(|next| next.layout_box.iter().next())
            .map(|model| model.border_box.x - column_gap)
            .unwrap_or(content_box.width);
        let child = node.children[index].node_mut().expect("grid item");
        let left_auto = child.style().spacing.margin_left == LengthOrAuto::Auto;
        let right_auto = child.style().spacing.margin_right == LengthOrAuto::Auto;
        if !left_auto && !right_auto {
            continue;
        }
        let Some(model) = child.layout_box.iter().next() else {
            continue;
        };
        let track_start = model.border_box.x;
        let free_space = (next_x - track_start - model.border_box.width).max(0.0);
        let offset = match (left_auto, right_auto) {
            (true, true) => free_space / 2.0,
            (true, false) => free_space,
            _ => 0.0,
        };
        shift_box(&mut child.layout_box, offset, 0.0);
    }
}

// ---------------------------------------------------------------------------
// Grid content-based column sizing
// ---------------------------------------------------------------------------

/// Resolve `min-content`, `max-content`, and `fit-content()` column tracks
/// after the layout tree is built. The measured content widths replace those
/// tracks with concrete pixel lengths before the first layout pass. Fixed,
/// `fr`, and `auto` tracks are left unchanged.
pub fn resolve_grid_content_tracks(
    layout: &mut LayoutNode,
    info: &mut InfoNode,
    viewport: (f32, f32),
) {
    let (viewport_width, viewport_height) = viewport;
    let mut info_children = info.children.iter_mut();
    for child in &mut layout.children {
        let child_info = info_children.next();
        if let LayoutChild::Node(child) = child
            && let Some(child_info) = child_info
        {
            resolve_grid_content_tracks(child, child_info, viewport);
        }
    }

    let sizing = match &info.kind {
        NodeKind::Container { style, .. } => style.grid_column_sizing.clone(),
        _ => return,
    };
    if sizing.is_empty()
        || !sizing.iter().any(has_content_sizing)
        || layout.style().grid_template_columns.is_empty()
    {
        return;
    }
    let columns = layout.style().grid_template_columns.clone();
    if columns.len() != sizing.len() {
        return;
    }
    let expanded = expand_content_columns(&columns, &sizing);
    let expanded_tracks: Vec<GridTrack> = expanded.iter().map(|(t, _)| t.clone()).collect();
    let expanded_sizing: Vec<GridColumnSizing> = expanded.iter().map(|(_, s)| s.clone()).collect();
    let area_columns = layout
        .style()
        .grid_template_areas
        .iter()
        .map(Vec::len)
        .max()
        .unwrap_or(0);
    let expanded_track_count = expanded_tracks
        .iter()
        .map(|track| match track {
            GridTrack::Repeat(_, pattern) => pattern.len().max(1),
            _ => 1,
        })
        .sum::<usize>();
    let track_count = expanded_track_count.max(area_columns).max(1);
    let items =
        collect_grid_content_items(layout, info, viewport_width, viewport_height, track_count);
    let mut column_mins = vec![0.0_f32; track_count];
    let mut column_maxs = vec![0.0_f32; track_count];
    for item in &items {
        let span = item.column_span.min(track_count - item.column).max(1);
        let min_share = item.min_width / span as f32;
        let max_share = item.max_width / span as f32;
        for column in item.column..item.column + span {
            column_mins[column] = column_mins[column].max(min_share);
            column_maxs[column] = column_maxs[column].max(max_share);
        }
    }
    let available = layout
        .style()
        .size
        .width
        .resolve_with(None, viewport_width, viewport_height)
        .unwrap_or(viewport_width);
    let resolved = resolve_column_sizing(
        &expanded_tracks,
        &expanded_sizing,
        &column_mins,
        &column_maxs,
        available,
        viewport_width,
        viewport_height,
    );
    layout.style_mut().grid_template_columns = resolved;
}

fn has_content_sizing(sizing: &GridColumnSizing) -> bool {
    match sizing {
        GridColumnSizing::Normal => false,
        GridColumnSizing::MinContent
        | GridColumnSizing::MaxContent
        | GridColumnSizing::FitContent(_) => true,
        GridColumnSizing::MinMax(min, max) => has_content_sizing(min) || has_content_sizing(max),
        GridColumnSizing::Repeat(_, pattern) => pattern.iter().any(has_content_sizing),
    }
}

fn expand_content_columns(
    tracks: &[GridTrack],
    sizing: &[GridColumnSizing],
) -> Vec<(GridTrack, GridColumnSizing)> {
    let mut result = Vec::new();
    for (track, kind) in tracks.iter().zip(sizing) {
        if let (
            GridTrack::Repeat(GridRepeat::Count(count), pattern_tracks),
            GridColumnSizing::Repeat(_, pattern_sizing),
        ) = (track, kind)
        {
            for _ in 0..*count {
                for (pattern_track, pattern_kind) in pattern_tracks.iter().zip(pattern_sizing) {
                    result.push((pattern_track.clone(), pattern_kind.clone()));
                }
            }
        } else {
            result.push((track.clone(), kind.clone()));
        }
    }
    result
}

struct GridContentItem {
    column: usize,
    column_span: usize,
    min_width: f32,
    max_width: f32,
}

fn collect_grid_content_items(
    node: &LayoutNode,
    info: &InfoNode,
    viewport_width: f32,
    viewport_height: f32,
    track_count: usize,
) -> Vec<GridContentItem> {
    let mut placements: Vec<(GridPlacement, GridPlacement, f32, f32)> = Vec::new();
    for (index, child) in node.children.iter().enumerate() {
        let child_info = info.children.get(index);
        match child {
            LayoutChild::Node(child) => {
                let style = child.style();
                if style.display == Display::None || style.position.kind.is_out_of_flow() {
                    continue;
                }
                let widths =
                    intrinsic_node_width(child, child_info, viewport_width, viewport_height, None);
                let margin_left = style
                    .spacing
                    .margin_left
                    .resolve_with(None, viewport_width, viewport_height)
                    .unwrap_or(0.0)
                    .max(0.0);
                let margin_right = style
                    .spacing
                    .margin_right
                    .resolve_with(None, viewport_width, viewport_height)
                    .unwrap_or(0.0)
                    .max(0.0);
                let margins = margin_left + margin_right;
                placements.push((
                    style.grid_column,
                    style.grid_row,
                    widths.0 + margins,
                    widths.1 + margins,
                ));
            }
            LayoutChild::Custom(custom) => {
                let style = custom.style();
                if style.display == Display::None || style.position.kind.is_out_of_flow() {
                    continue;
                }
                let measured = custom.layouter().measure(&ui_layout::LayoutContext {
                    viewport_width,
                    viewport_height,
                    ..Default::default()
                });
                let max_width = measured.width.max(0.0);
                let min_width = child_info
                    .and_then(|info| match &info.kind {
                        NodeKind::Text { text_id, .. } => {
                            TextFlowLayouter::intrinsic_widths(*text_id).map(|(min, _)| min)
                        }
                        _ => None,
                    })
                    .unwrap_or(max_width);
                placements.push((style.grid_column, style.grid_row, min_width, max_width));
            }
            LayoutChild::Fragment(_) => {}
        }
    }

    let column_count = track_count.max(1);
    let mut occupied = vec![false; column_count];
    let mut cursor = 0usize;
    let mut items = Vec::with_capacity(placements.len());
    for (column, row, min_width, max_width) in placements {
        let column_span = grid_placement_span(column, column_count).min(column_count);
        let row_span = grid_placement_span(row, 1);
        let explicit_column = column.start.map(|line| line.saturating_sub(1));
        let explicit_row = row.start.map(|line| line.saturating_sub(1));
        let (placed_row, placed_column) = if let (Some(row), Some(column)) =
            (explicit_row, explicit_column)
        {
            (row, column.min(column_count.saturating_sub(column_span)))
        } else {
            let mut candidate = explicit_row
                .map(|row| row * column_count)
                .or_else(|| {
                    explicit_column.map(|column| cursor / column_count * column_count + column)
                })
                .unwrap_or(cursor);
            loop {
                let candidate_row = candidate / column_count;
                let candidate_column = explicit_column.unwrap_or(candidate % column_count);
                let row_matches = explicit_row.is_none_or(|row| row == candidate_row);
                let cell_free = (0..row_span).all(|dr| {
                    let base = (candidate_row + dr) * column_count;
                    (candidate_column..candidate_column + column_span)
                        .all(|col| !occupied.get(base + col).copied().unwrap_or(false))
                });
                if row_matches && candidate_column + column_span <= column_count && cell_free {
                    break (candidate_row, candidate_column);
                }
                candidate = if explicit_column.is_some() {
                    (candidate_row + 1) * column_count + explicit_column.unwrap_or(0)
                } else {
                    candidate + 1
                };
                if explicit_row.is_some() && candidate / column_count > explicit_row.unwrap_or(0) {
                    break (
                        explicit_row.unwrap_or(0),
                        explicit_column
                            .unwrap_or(0)
                            .min(column_count.saturating_sub(column_span)),
                    );
                }
            }
        };
        if occupied.len() < (placed_row + row_span) * column_count {
            occupied.resize((placed_row + row_span) * column_count, false);
        }
        for row in placed_row..placed_row + row_span {
            let base = row * column_count;
            for column in placed_column..placed_column + column_span {
                occupied[base + column] = true;
            }
        }
        cursor = cursor.max(placed_row * column_count + placed_column + column_span);
        items.push(GridContentItem {
            column: placed_column,
            column_span,
            min_width,
            max_width,
        });
    }
    items
}

fn grid_placement_span(placement: GridPlacement, line_count: usize) -> usize {
    match (placement.start, placement.end) {
        (_, GridPlacementEnd::Span(span)) => span.max(1),
        (Some(start), GridPlacementEnd::Line(line)) => line.saturating_sub(start).max(1),
        (Some(start), GridPlacementEnd::NegativeLine(n)) => {
            let last = line_count.saturating_add(1);
            let end = last.saturating_sub(n.max(1).saturating_sub(1)).max(1);
            end.saturating_sub(start).max(1)
        }
        (None, _) => 1,
    }
}

fn resolve_column_sizing(
    tracks: &[GridTrack],
    sizing: &[GridColumnSizing],
    column_mins: &[f32],
    column_maxs: &[f32],
    available: f32,
    viewport_width: f32,
    viewport_height: f32,
) -> Vec<GridTrack> {
    let mut result = Vec::with_capacity(tracks.len());
    let mut column = 0usize;
    for (index, (track, kind)) in tracks.iter().zip(sizing).enumerate() {
        let min_width = column_mins.get(column).copied().unwrap_or(0.0);
        let max_width = column_maxs.get(column).copied().unwrap_or(0.0);
        let resolved = match (track, kind) {
            (GridTrack::Breadth(_), GridColumnSizing::MinContent) => fixed_track(min_width),
            (GridTrack::Breadth(_), GridColumnSizing::MaxContent) => fixed_track(max_width),
            (GridTrack::Breadth(_), GridColumnSizing::FitContent(limit)) => {
                fixed_track(fit_content_width(
                    min_width,
                    max_width,
                    limit,
                    available,
                    viewport_width,
                    viewport_height,
                ))
            }
            (
                GridTrack::MinMax(min_track, max_track),
                GridColumnSizing::MinMax(min_kind, max_kind),
            ) => {
                let resolved_min = resolve_minmax_bound(
                    min_track,
                    min_kind,
                    min_width,
                    max_width,
                    available,
                    viewport_width,
                    viewport_height,
                );
                let resolved_max = resolve_minmax_bound(
                    max_track,
                    max_kind,
                    min_width,
                    max_width,
                    available,
                    viewport_width,
                    viewport_height,
                );
                GridTrack::MinMax(Box::new(resolved_min), Box::new(resolved_max))
            }
            (GridTrack::Repeat(repeat, pattern), GridColumnSizing::Repeat(_, pattern_sizing)) => {
                let mut pattern_tracks = Vec::with_capacity(pattern.len());
                for (pattern_index, (pattern_track, pattern_kind)) in
                    pattern.iter().zip(pattern_sizing).enumerate()
                {
                    let min_width = column_mins
                        .get(column + pattern_index)
                        .copied()
                        .unwrap_or(0.0);
                    let max_width = column_maxs
                        .get(column + pattern_index)
                        .copied()
                        .unwrap_or(0.0);
                    let resolved_kind = match pattern_kind {
                        GridColumnSizing::MinContent => fixed_track(min_width),
                        GridColumnSizing::MaxContent => fixed_track(max_width),
                        GridColumnSizing::FitContent(limit) => fixed_track(fit_content_width(
                            min_width,
                            max_width,
                            limit,
                            available,
                            viewport_width,
                            viewport_height,
                        )),
                        GridColumnSizing::MinMax(min_kind, max_kind) => match pattern_track {
                            GridTrack::MinMax(min_track, max_track) => GridTrack::MinMax(
                                Box::new(resolve_minmax_bound(
                                    min_track,
                                    min_kind,
                                    min_width,
                                    max_width,
                                    available,
                                    viewport_width,
                                    viewport_height,
                                )),
                                Box::new(resolve_minmax_bound(
                                    max_track,
                                    max_kind,
                                    min_width,
                                    max_width,
                                    available,
                                    viewport_width,
                                    viewport_height,
                                )),
                            ),
                            _ => pattern_track.clone(),
                        },
                        _ => pattern_track.clone(),
                    };
                    pattern_tracks.push(resolved_kind);
                }
                column = column.saturating_add(pattern.len().saturating_sub(1));
                GridTrack::Repeat(*repeat, pattern_tracks)
            }
            _ => track.clone(),
        };
        column = column.saturating_add(1).max(index + 1);
        result.push(resolved);
    }
    result
}

fn resolve_minmax_bound(
    original: &GridTrack,
    kind: &GridColumnSizing,
    min_width: f32,
    max_width: f32,
    available: f32,
    viewport_width: f32,
    viewport_height: f32,
) -> GridTrack {
    match kind {
        GridColumnSizing::MinContent => fixed_track(min_width),
        GridColumnSizing::MaxContent => fixed_track(max_width),
        GridColumnSizing::FitContent(limit) => fixed_track(fit_content_width(
            min_width,
            max_width,
            limit,
            available,
            viewport_width,
            viewport_height,
        )),
        _ => original.clone(),
    }
}

fn fixed_track(width: f32) -> GridTrack {
    GridTrack::Breadth(LengthOrAuto::Length(Length::Px(width.max(0.0))))
}

fn fit_content_width(
    min_width: f32,
    max_width: f32,
    limit: &LengthOrAuto,
    available: f32,
    viewport_width: f32,
    viewport_height: f32,
) -> f32 {
    let limit = limit
        .resolve_with(Some(available), viewport_width, viewport_height)
        .unwrap_or(max_width)
        .max(0.0);
    min_width.max(max_width.min(limit))
}

fn intrinsic_node_width(
    node: &LayoutNode,
    info: Option<&InfoNode>,
    viewport_width: f32,
    viewport_height: f32,
    containing: Option<f32>,
) -> (f32, f32) {
    let style = node.style();
    if style.display == Display::None {
        return (0.0, 0.0);
    }
    let padding_left = style
        .spacing
        .padding_left
        .resolve_with(containing, viewport_width, viewport_height)
        .unwrap_or(0.0)
        .max(0.0);
    let padding_right = style
        .spacing
        .padding_right
        .resolve_with(containing, viewport_width, viewport_height)
        .unwrap_or(0.0)
        .max(0.0);
    let border_left = style
        .spacing
        .border_left
        .resolve_with(containing, viewport_width, viewport_height)
        .unwrap_or(0.0)
        .max(0.0);
    let border_right = style
        .spacing
        .border_right
        .resolve_with(containing, viewport_width, viewport_height)
        .unwrap_or(0.0)
        .max(0.0);
    let pb_w = padding_left + padding_right + border_left + border_right;
    let mut content =
        match style
            .size
            .width
            .resolve_with(containing, viewport_width, viewport_height)
        {
            Some(width) => {
                let content_width = match style.box_sizing {
                    ui_layout::BoxSizing::BorderBox => (width - pb_w).max(0.0),
                    ui_layout::BoxSizing::ContentBox => width.max(0.0),
                };
                (content_width, content_width)
            }
            None => match style.display.inner() {
                Some(InnerDisplay::Flow | InnerDisplay::FlowRoot) => {
                    intrinsic_flow_width(node, info, viewport_width, viewport_height, containing)
                }
                Some(InnerDisplay::Flex) => {
                    intrinsic_flex_width(node, info, viewport_width, viewport_height, containing)
                }
                Some(InnerDisplay::Grid) => {
                    intrinsic_grid_width(node, info, viewport_width, viewport_height, containing)
                }
                None => (0.0, 0.0),
            },
        };
    let constraint = |length_or_auto: &LengthOrAuto| -> Option<f32> {
        let value = length_or_auto.resolve_with(containing, viewport_width, viewport_height)?;
        Some(match style.box_sizing {
            ui_layout::BoxSizing::BorderBox => (value - pb_w).max(0.0),
            ui_layout::BoxSizing::ContentBox => value.max(0.0),
        })
    };
    if let Some(min_width) = constraint(&style.size.min_width) {
        content.0 = content.0.max(min_width);
    }
    if let Some(max_width) = constraint(&style.size.max_width) {
        content.0 = content.0.min(max_width);
        content.1 = content.1.min(max_width);
    }
    content.1 = content.1.max(content.0).max(0.0);
    (content.0 + pb_w, content.1 + pb_w)
}

fn intrinsic_flow_width(
    node: &LayoutNode,
    info: Option<&InfoNode>,
    viewport_width: f32,
    viewport_height: f32,
    containing: Option<f32>,
) -> (f32, f32) {
    let mut min = 0.0_f32;
    let mut max = 0.0_f32;
    let mut line_min = 0.0_f32;
    let mut line_max = 0.0_f32;
    let mut has_line = false;
    let flush = |min: &mut f32,
                 max: &mut f32,
                 line_min: &mut f32,
                 line_max: &mut f32,
                 has_line: &mut bool| {
        if *has_line {
            *min = min.max(*line_min);
            *max = max.max(*line_max);
            *line_min = 0.0;
            *line_max = 0.0;
            *has_line = false;
        }
    };
    for (index, child) in node.children.iter().enumerate() {
        let child_info = info.and_then(|info| info.children.get(index));
        match child {
            LayoutChild::Fragment(fragment) => {
                if fragment.node.is_line_break() {
                    flush(
                        &mut min,
                        &mut max,
                        &mut line_min,
                        &mut line_max,
                        &mut has_line,
                    );
                } else {
                    let width = fragment.node.width().max(0.0);
                    line_max += width;
                    line_min = line_min.max(width);
                    has_line = true;
                }
            }
            LayoutChild::Node(child) => {
                let style = child.style();
                if style.display == Display::None || style.position.kind.is_out_of_flow() {
                    continue;
                }
                let widths = intrinsic_node_width(
                    child,
                    child_info,
                    viewport_width,
                    viewport_height,
                    containing,
                );
                let margins = style
                    .spacing
                    .margin_left
                    .resolve_with(containing, viewport_width, viewport_height)
                    .unwrap_or(0.0)
                    .max(0.0)
                    + style
                        .spacing
                        .margin_right
                        .resolve_with(containing, viewport_width, viewport_height)
                        .unwrap_or(0.0)
                        .max(0.0);
                let outer_min = widths.0 + margins;
                let outer_max = widths.1 + margins;
                if style.display.outer() == Some(OuterDisplay::Inline) {
                    line_max += outer_max;
                    line_min = line_min.max(outer_min);
                    has_line = true;
                } else {
                    flush(
                        &mut min,
                        &mut max,
                        &mut line_min,
                        &mut line_max,
                        &mut has_line,
                    );
                    min = min.max(outer_min);
                    max = max.max(outer_max);
                }
            }
            LayoutChild::Custom(custom) => {
                let style = custom.style();
                if style.display == Display::None || style.position.kind.is_out_of_flow() {
                    continue;
                }
                let (inner_min, inner_max) =
                    custom_intrinsic_width(custom, child_info, viewport_width, viewport_height);
                if style.display.outer() == Some(OuterDisplay::Inline) {
                    line_max += inner_max;
                    line_min = line_min.max(inner_min);
                    has_line = true;
                } else {
                    flush(
                        &mut min,
                        &mut max,
                        &mut line_min,
                        &mut line_max,
                        &mut has_line,
                    );
                    min = min.max(inner_min);
                    max = max.max(inner_max);
                }
            }
        }
    }
    flush(
        &mut min,
        &mut max,
        &mut line_min,
        &mut line_max,
        &mut has_line,
    );
    (min, max)
}

fn intrinsic_flex_width(
    node: &LayoutNode,
    info: Option<&InfoNode>,
    viewport_width: f32,
    viewport_height: f32,
    containing: Option<f32>,
) -> (f32, f32) {
    let is_row = matches!(
        node.style().flex_direction,
        ui_layout::FlexDirection::Row | ui_layout::FlexDirection::RowReverse
    );
    let gap = if is_row {
        node.style().column_gap.clone()
    } else {
        node.style().row_gap.clone()
    }
    .resolve_with(containing, viewport_width, viewport_height)
    .unwrap_or(0.0)
    .max(0.0);
    let mut min = 0.0_f32;
    let mut max = 0.0_f32;
    let mut count = 0usize;
    for (index, child) in node.children.iter().enumerate() {
        let child_info = info.and_then(|info| info.children.get(index));
        let width = match child {
            LayoutChild::Node(child) => {
                let style = child.style();
                if style.display == Display::None || style.position.kind.is_out_of_flow() {
                    continue;
                }
                let widths = intrinsic_node_width(
                    child,
                    child_info,
                    viewport_width,
                    viewport_height,
                    containing,
                );
                let margins = style
                    .spacing
                    .margin_left
                    .resolve_with(containing, viewport_width, viewport_height)
                    .unwrap_or(0.0)
                    .max(0.0)
                    + style
                        .spacing
                        .margin_right
                        .resolve_with(containing, viewport_width, viewport_height)
                        .unwrap_or(0.0)
                        .max(0.0);
                widths.1 + margins
            }
            LayoutChild::Custom(custom) => {
                let style = custom.style();
                if style.display == Display::None || style.position.kind.is_out_of_flow() {
                    continue;
                }
                custom_intrinsic_width(custom, child_info, viewport_width, viewport_height).1
            }
            LayoutChild::Fragment(fragment) => fragment.node.width().max(0.0),
        };
        if is_row {
            max += width;
            min = min.max(width);
            count += 1;
        } else {
            min = min.max(width);
            max = max.max(width);
        }
    }
    if is_row && count > 1 {
        max += gap * (count - 1) as f32;
    }
    (min, max)
}

fn intrinsic_grid_width(
    node: &LayoutNode,
    info: Option<&InfoNode>,
    viewport_width: f32,
    viewport_height: f32,
    containing: Option<f32>,
) -> (f32, f32) {
    let mut min = 0.0_f32;
    let mut max = 0.0_f32;
    for (index, child) in node.children.iter().enumerate() {
        let child_info = info.and_then(|info| info.children.get(index));
        let width = match child {
            LayoutChild::Node(child) => {
                let style = child.style();
                if style.display == Display::None || style.position.kind.is_out_of_flow() {
                    continue;
                }
                intrinsic_node_width(
                    child,
                    child_info,
                    viewport_width,
                    viewport_height,
                    containing,
                )
                .1
            }
            LayoutChild::Custom(custom) => {
                let style = custom.style();
                if style.display == Display::None || style.position.kind.is_out_of_flow() {
                    continue;
                }
                custom_intrinsic_width(custom, child_info, viewport_width, viewport_height).1
            }
            LayoutChild::Fragment(fragment) => fragment.node.width().max(0.0),
        };
        min = min.max(width);
        max = max.max(width);
    }
    (min, max)
}

fn custom_intrinsic_width(
    custom: &ui_layout::CustomChild,
    info: Option<&InfoNode>,
    viewport_width: f32,
    viewport_height: f32,
) -> (f32, f32) {
    let measured = custom.layouter().measure(&ui_layout::LayoutContext {
        viewport_width,
        viewport_height,
        ..Default::default()
    });
    let max = measured.width.max(0.0);
    let min = info
        .and_then(|info| match &info.kind {
            NodeKind::Text { text_id, .. } => {
                TextFlowLayouter::intrinsic_widths(*text_id).map(|(min, _)| min)
            }
            _ => None,
        })
        .unwrap_or(max);
    (min.min(max), max)
}

// ---------------------------------------------------------------------------
// utilities
// ---------------------------------------------------------------------------

/// Extract a non-negative pixel value from a `LengthOrAuto`, returning `0.0`
/// for `Auto` or non-pixel lengths.
fn fixed_nonnegative_px(value: &LengthOrAuto) -> f32 {
    match value {
        LengthOrAuto::Length(Length::Px(value)) => value.max(0.0),
        _ => 0.0,
    }
}
