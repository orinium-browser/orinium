//! Recursive draw-command walk.

use super::*;

/// LayoutNode + InfoNode → DrawCommand
///
/// `viewport` is the visible (window) size of the page area; it establishes the
/// root scrollport that page-level `position: sticky` boxes stick to.
pub fn generate_draw_commands(
    cmd_buf: &mut Vec<DrawCommand>,
    layout: &LayoutNode,
    info: &InfoNode,
    viewport: (f32, f32),
) {
    emit_canvas_background(cmd_buf, info, viewport);
    // The root establishes the page scrollport: in page space the visible
    // region is the viewport itself, and the root's scroll offset is applied as
    // the walk descends into its content.
    let paint_window = Some(PaintWindow {
        x: 0.0,
        y: 0.0,
        width: viewport.0,
        height: viewport.1,
    });
    let (scroll_x, scroll_y) = info.kind.scroll_offsets();
    let root_viewport = StickyViewport {
        top_left: (-scroll_x, scroll_y),
        size: viewport,
    };
    let containing = layout
        .layout_box
        .iter()
        .next()
        .map_or((0.0, 0.0), |b| (b.content_box.width, b.content_box.height));
    let origin = layout
        .layout_box
        .iter()
        .next()
        .map_or((0.0, 0.0), |b| (b.content_box.x, b.content_box.y));
    let mut popups: Vec<(Vec<DrawCommand>, (f32, f32))> = Vec::new();
    generate_draw_commands_inner(
        cmd_buf,
        layout,
        info,
        (0.0, 0.0),
        root_viewport,
        containing,
        origin,
        origin,
        &mut popups,
        1.0,
        true,
        paint_window,
        viewport,
    );
    // Top-layer popups render after every other box, outside all ancestor
    // clips and transforms.
    for (commands, (tx, ty)) in popups {
        if tx != 0.0 || ty != 0.0 {
            cmd_buf.push(DrawCommand::PushTransform {
                transform: AffineTransform::translate(tx, ty),
            });
        }
        cmd_buf.extend(commands);
        if tx != 0.0 || ty != 0.0 {
            cmd_buf.push(DrawCommand::PopTransform);
        }
    }
}

/// Content-box origin of a child layout node in page space, derived from the
/// parent's page-space origin. Children are laid out relative to the parent's
/// content box, so the child's origin is the parent's origin plus the child's
/// content-box offset.
pub(super) fn child_origin(child: &LayoutNode, parent_origin: (f32, f32)) -> (f32, f32) {
    child.layout_box.iter().next().map_or(parent_origin, |b| {
        (
            parent_origin.0 + b.content_box.x,
            parent_origin.1 + b.content_box.y,
        )
    })
}

/// Page-space origin of the transform a child subtree will run under. A
/// block-level container child pushes its own content transform, so its active
/// origin is its own; an inline container child that shares the parent's line
/// space pushes no transform and inherits the enclosing block's active origin.
/// A flow-root inline child (inline-block / blockified float) shares the
/// parent's line space for Y (ui_layout bakes the line position into its box
/// models) but owns its own box space for X, so its children run under its own
/// origin on both axes.
/// Custom elements push a box transform of their own even when laid out inline,
/// so the caller passes `child_origin` directly for those.
pub(super) fn child_transform_origin(
    child: &LayoutNode,
    parent_origin: (f32, f32),
    inherited: (f32, f32),
) -> (f32, f32) {
    if matches!(child.layout_box, ui_layout::LayoutBox::InlineBox(_)) {
        inherited
    } else {
        child_origin(child, parent_origin)
    }
}

/// Recursive draw-command generation.
///
/// `accumulated_scroll` is the sum of the scroll offsets of every scrollable
/// ancestor, expressed in content space (`(x, y)`), i.e. the displacement the
/// current subtree inherits from ancestor scrolling. A `position: fixed` box
/// is positioned relative to the viewport, so the inherited displacement is
/// cancelled by pushing the inverse transform before its own box models and
/// resetting the accumulated scroll for its descendants.
///
/// `viewport` is the nearest scrollport as seen from this node's parent-content
/// space (used to resolve `position: sticky`), `containing` is this node's
/// parent content-box size (the containing block sticky boxes must stay in),
/// `origin` is this node's content-box origin in page space (unscrolled), and
/// `is_root` marks the document root, which always establishes the page
/// scrollport.
///
/// Open popups owned by custom nodes are collected (with the page-space
/// translation of their content-box origin) instead of being drawn inline, so
/// the caller can emit them above all page content.
///
/// `paint_window` is the visible region in this node's parent-content space;
/// boxes entirely outside it are not painted (see [`PaintWindow`]).
#[allow(clippy::too_many_arguments)]
pub(super) fn generate_draw_commands_inner(
    cmd_buf: &mut Vec<DrawCommand>,
    layout: &LayoutNode,
    info: &InfoNode,
    accumulated_scroll: (f32, f32),
    viewport: StickyViewport,
    containing: (f32, f32),
    origin: (f32, f32),
    transform_origin: (f32, f32),
    popups: &mut Vec<(Vec<DrawCommand>, (f32, f32))>,
    opacity: f32,
    is_root: bool,
    paint_window: Option<PaintWindow>,
    viewport_size: (f32, f32),
) {
    // CSS `visibility` semantics: a hidden element paints nothing of its own
    // (box, borders, backgrounds, text) but still participates in layout, and
    // descendants with an explicit `visibility: visible` computed style DO
    // paint (computed visibility is already resolved per node by the style
    // builder, so a hidden ancestor does not force hidden descendants here).
    // Therefore the subtree must still be traversed; only this node's own
    // painting is suppressed.
    let self_hidden = matches!(
        &info.kind,
        NodeKind::Container { style, .. }
            | NodeKind::Custom { style, .. }
            | NodeKind::Svg { style, .. }
            if matches!(style.visibility, Visibility::Hidden | Visibility::Collapse)
    );

    // CSS `opacity` multiplies down the tree: an element with `opacity: 0.5`
    // renders itself and every descendant at half strength. `opacity` is the
    // product of all ancestors' opacities; `effective_opacity` folds this
    // node's own opacity in for its box, borders, backgrounds, text and SVG
    // content, and is passed to children as their inherited multiplier.
    let effective_opacity = {
        let own = match &info.kind {
            NodeKind::Container { style, .. }
            | NodeKind::Custom { style, .. }
            | NodeKind::Svg { style, .. } => style.opacity,
            _ => 1.0,
        };
        opacity * own
    };

    let mut box_states = BoxStates::default();

    let is_fixed = layout.style().position.kind == Position::Fixed;
    let is_sticky = layout.style().position.kind == Position::Sticky;
    let is_inline = matches!(layout.layout_box, ui_layout::LayoutBox::InlineBox(_));

    // Fixed, sticky and transformed boxes can paint away from their laid-out
    // position (and so can their descendants), so culling stops at them.
    let has_transform = match &info.kind {
        NodeKind::Container { style, .. }
        | NodeKind::Custom { style, .. }
        | NodeKind::Svg { style, .. } => style
            .transform
            .is_some_and(|transform| transform != AffineTransform::identity()),
        _ => false,
    };
    let paint_window = if is_fixed || is_sticky || has_transform {
        None
    } else {
        paint_window
    };

    // The box itself, in the space the enclosing content box established.
    // Boxes entirely outside the window emit nothing.
    let own_border_box = layout
        .layout_box
        .iter()
        .next()
        .map(|model| model.border_box);
    let box_visible = own_border_box
        .map(|rect| box_in_window(paint_window, &rect))
        .unwrap_or(true);

    record_own_paint_event(
        info,
        layout,
        origin,
        paint_window,
        self_hidden,
        box_visible,
        effective_opacity,
    );

    // Inline containers that establish their own inline formatting context
    // (display: inline-block, or a blockified float) nest their descendants in
    // their own content coordinate space. ui_layout lays those descendants out
    // relative to this box's content box on the X axis, but on the Y axis it
    // bakes this box's own line position into them (an inline box shares the
    // parent's line space). The content can therefore be translated by the
    // box's X offset only; Y is already carried by the styled coordinates and
    // must not be offset again. Plain inline boxes never translate.
    let establishes_inline_box_space = is_inline
        && layout.style().display.outer() == Some(OuterDisplay::Inline)
        && layout.style().display.inner() == Some(InnerDisplay::FlowRoot);

    let flow_root_inline_dx = if establishes_inline_box_space {
        origin.0 - transform_origin.0
    } else {
        0.0
    };

    // Cancel the inherited scroll displacement for fixed-position boxes.
    let cancel_scroll = is_fixed && (accumulated_scroll.0 != 0.0 || accumulated_scroll.1 != 0.0);
    if cancel_scroll {
        cmd_buf.push(DrawCommand::PushTransform {
            transform: AffineTransform::translate(accumulated_scroll.0, accumulated_scroll.1),
        });
    }

    let background_context = BackgroundContext {
        accumulated_scroll,
        border_page_origin: layout.layout_box.iter().next().map_or(origin, |b| {
            (
                origin.0 + b.border_box.x - b.content_box.x,
                origin.1 + b.border_box.y - b.content_box.y,
            )
        }),
        viewport_size,
        own_scroll: (0.0, 0.0),
        is_fixed_position: is_fixed,
    };

    let sticky_pushed =
        apply_sticky_offset(cmd_buf, layout, is_sticky, is_fixed, viewport, containing);

    match &info.kind {
        NodeKind::Text { .. } | NodeKind::LineBreak => unreachable!(),

        NodeKind::Container {
            scroll_x,
            scroll_y,
            scroll_offset_x,
            scroll_offset_y,
            style,
            ..
        } => {
            for box_model in &layout.layout_box {
                box_states.push(push_box_model(
                    cmd_buf,
                    &box_model,
                    style,
                    *scroll_offset_x,
                    *scroll_offset_y,
                    is_inline,
                    *scroll_x || *scroll_y,
                    true,
                    !self_hidden && box_in_window(paint_window, &box_model.border_box),
                    effective_opacity,
                    background_context,
                ));
            }
        }

        // An inline SVG paints its viewBox-space subpaths into the content
        // box right after the box is established, à la `emit_canvas_background`.
        NodeKind::Svg {
            view_box,
            preserve_aspect_ratio,
            shapes,
            text_paths,
            scroll_x,
            scroll_y,
            scroll_offset_x,
            scroll_offset_y,
            style,
            ..
        } => {
            for box_model in &layout.layout_box {
                box_states.push(push_box_model(
                    cmd_buf,
                    &box_model,
                    style,
                    *scroll_offset_x,
                    *scroll_offset_y,
                    is_inline,
                    *scroll_x || *scroll_y,
                    true,
                    !self_hidden && box_in_window(paint_window, &box_model.border_box),
                    effective_opacity,
                    background_context,
                ));
            }

            // The vector content belongs to the element itself (like its borders
            // and background), so a hidden node paints nothing.
            if !self_hidden
                && box_visible
                && let Some(bm) = layout.layout_box.iter().next()
            {
                crate::engine::svg::emit_commands_with_aspect_ratio(
                    cmd_buf,
                    (
                        bm.content_box.x,
                        bm.content_box.y,
                        bm.content_box.width,
                        bm.content_box.height,
                    ),
                    is_inline,
                    *view_box,
                    *preserve_aspect_ratio,
                    shapes,
                    effective_opacity,
                );
                crate::engine::svg::emit_text_path_commands(
                    cmd_buf,
                    (
                        bm.content_box.x,
                        bm.content_box.y,
                        bm.content_box.width,
                        bm.content_box.height,
                    ),
                    is_inline,
                    *view_box,
                    *preserve_aspect_ratio,
                    text_paths,
                    effective_opacity,
                );
            }
        }

        NodeKind::Custom {
            scroll_x,
            scroll_y,
            scroll_offset_x,
            scroll_offset_y,
            style,
            layout_style,
            node,
            text_style,
            text_flow_style,
            ..
        } => 'custom: {
            for box_model in &layout.layout_box {
                box_states.push(push_box_model(
                    cmd_buf,
                    &box_model,
                    style,
                    *scroll_offset_x,
                    *scroll_offset_y,
                    false,
                    *scroll_x || *scroll_y,
                    true,
                    !self_hidden && box_in_window(paint_window, &box_model.border_box),
                    effective_opacity,
                    background_context,
                ));
            }

            // `display: none` / `display: contents` custom elements have no
            // laid-out box (`LayoutBox::None`); render nothing rather than
            // falling back to the component's intrinsic size.
            let base_box = match &layout.layout_box {
                ui_layout::LayoutBox::BlockBox(bm) => Some(bm.clone()),
                ui_layout::LayoutBox::InlineBox(ib) => Some(ib.box_model.clone()),
                _ => None,
            };
            let Some(size) = base_box.as_ref().map(|bm| ContentSize {
                width: bm.content_box.width,
                height: bm.content_box.height,
            }) else {
                break 'custom;
            };
            let culled = box_states.iter().any(|s| s.cull);
            if !self_hidden && !culled && box_visible {
                node.draw_sized(cmd_buf, text_style, text_flow_style, layout_style, size);
            }
            // Collect open popups so they render above every other box,
            // outside all ancestor clips and transforms.
            if let Some(popup) = node.popup(text_style, text_flow_style) {
                let own_scroll = info.kind.scroll_offsets();
                // Fixed boxes are positioned relative to the viewport, so the
                // inherited scroll displacement does not move their popup.
                let inherited_scroll = if is_fixed {
                    (0.0, 0.0)
                } else {
                    accumulated_scroll
                };
                let (mut tx, mut ty) = (
                    origin.0 - inherited_scroll.0 - own_scroll.0,
                    origin.1 - inherited_scroll.1 - own_scroll.1,
                );
                // Sticky boxes shift their whole subtree (and thus their
                // popup) by the sticky offset.
                if is_sticky
                    && !is_fixed
                    && let Some(bm) = layout.layout_box.iter().next()
                    && let Some(edges) = bm.sticky_edges
                {
                    let (dx, dy) = sticky_offset(&edges, &bm.border_box, viewport, containing);
                    tx += dx;
                    ty += dy;
                }
                popups.push((popup.commands, (tx, ty)));
            }
        }
    }

    // A zero-area clip-path anywhere in this node's box stack hides the whole
    // subtree: skip painting it (transforms/clips stay balanced).
    let subtree_culled = box_states.iter().any(|s| s.cull);

    let (own_scroll, child_scroll, child_viewport, child_containing) = child_scroll_state(
        layout,
        info,
        accumulated_scroll,
        is_fixed,
        is_root,
        viewport,
        containing,
    );

    // A flow-root inline box (inline-block / blockified float) translates its
    // content by its own X offset within the active transform space; the Y
    // bake from ui_layout's line-space layout is left untouched.
    let flow_root_inline_pushed =
        flow_root_inline_dx != 0.0 && push_transform(cmd_buf, flow_root_inline_dx, 0.0);

    // Rebase the visible window into this node's content space, where its
    // children's boxes live: past the border-box transform, the overflow clip
    // it may establish, the content-box transform, and this node's own scroll
    // offset. A flow-root inline box additionally translates its content on X.
    let child_paint_window = match (paint_window, own_border_box) {
        (Some(window), Some(box_rect)) => {
            let mut window = window;
            if !is_inline {
                window = window.translated(-box_rect.x, -box_rect.y);
                if box_states.iter().any(|state| state.overflow_clip)
                    && let Some(model) = layout.layout_box.iter().next()
                {
                    window = window.intersected(
                        model.padding_box.x - model.border_box.x,
                        model.padding_box.y - model.border_box.y,
                        model.padding_box.width,
                        model.padding_box.height,
                    );
                }
                if let Some(model) = layout.layout_box.iter().next() {
                    window = window.translated(
                        -(model.content_box.x - model.border_box.x),
                        -(model.content_box.y - model.border_box.y),
                    );
                }
                window = window.translated(own_scroll.0, own_scroll.1);
            }
            if flow_root_inline_dx != 0.0 {
                window = window.translated(-flow_root_inline_dx, 0.0);
            }
            Some(window)
        }
        _ => paint_window,
    };

    let mut layout_iter = layout.children.iter();
    let mut positive_stacking_children: Vec<(i32, usize, Vec<DrawCommand>)> = Vec::new();

    for (child_order, child_info) in info.children.iter().enumerate() {
        match &child_info.kind {
            NodeKind::Text {
                text_id,
                style,
                flow_style,
                ..
            } => {
                paint_text_child(
                    cmd_buf,
                    child_info,
                    layout,
                    child_order,
                    style,
                    flow_style,
                    *text_id,
                    origin,
                    self_hidden,
                    subtree_culled,
                    effective_opacity,
                    child_paint_window,
                );
                layout_iter.next();
            }
            NodeKind::LineBreak => {
                layout_iter.next();
            }
            NodeKind::Container { .. } | NodeKind::Svg { .. } => {
                if subtree_culled {
                    layout_iter.next();
                    continue;
                }
                if let Some(LayoutChild::Node(node)) = layout_iter.next()
                    && let Some(entry) = paint_node_child(
                        cmd_buf,
                        child_info,
                        node,
                        origin,
                        transform_origin,
                        establishes_inline_box_space,
                        child_scroll,
                        child_viewport,
                        child_containing,
                        popups,
                        effective_opacity,
                        child_paint_window,
                        viewport_size,
                        child_order,
                    )
                {
                    positive_stacking_children.push(entry);
                }
            }
            NodeKind::Custom {
                node,
                text_style,
                text_flow_style,
                style,
                layout_style,
                ..
            } => {
                if subtree_culled {
                    layout_iter.next();
                    continue;
                }
                match layout_iter.next() {
                    // Block custom element: recurse into the child layout node.
                    Some(LayoutChild::Node(node_layout)) => {
                        let child_origin = child_origin(node_layout, origin);
                        // Custom elements always push a box transform of their
                        // own, even when laid out as inline boxes.
                        generate_draw_commands_inner(
                            cmd_buf,
                            node_layout,
                            child_info,
                            child_scroll,
                            child_viewport,
                            child_containing,
                            child_origin,
                            child_origin,
                            popups,
                            effective_opacity,
                            false,
                            child_paint_window,
                            viewport_size,
                        );
                    }
                    // Inline custom element: consume the Object and draw it
                    // from the layout result stored on the tree child.
                    Some(LayoutChild::Custom(custom_child)) => {
                        if let Some(result) = custom_child.result() {
                            let bm = &result.box_model;
                            let rect = BoxModel {
                                sticky_edges: bm.sticky_edges,
                                border_box: bm.border_box,
                                padding_box: bm.padding_box,
                                content_box: bm.content_box,
                                children_box: bm.children_box,
                            };
                            let size = layout
                                .layout_box
                                .iter()
                                .next()
                                .map(|box_model| ContentSize {
                                    width: box_model.content_box.width,
                                    height: box_model.content_box.height,
                                })
                                .unwrap_or(ContentSize {
                                    width: rect.content_box.width,
                                    height: rect.content_box.height,
                                });
                            // The parent custom element owns CSS box painting;
                            // this bridge box only positions its intrinsic content.
                            let state = push_box_model(
                                cmd_buf,
                                &rect,
                                style,
                                0.0,
                                0.0,
                                false,
                                false,
                                false,
                                false,
                                effective_opacity,
                                BackgroundContext::default(),
                            );
                            node.draw_sized(
                                cmd_buf,
                                text_style,
                                text_flow_style,
                                layout_style,
                                size,
                            );
                            pop_box_model(cmd_buf, state);
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    positive_stacking_children.sort_by_key(|(z_index, child_order, _)| (*z_index, *child_order));
    for (_, _, commands) in positive_stacking_children {
        cmd_buf.extend(commands);
    }

    if matches!(
        info.kind,
        NodeKind::Container { .. } | NodeKind::Custom { .. } | NodeKind::Svg { .. }
    ) {
        for state in box_states.iter().rev() {
            pop_box_model(cmd_buf, *state);
        }
    }

    if sticky_pushed {
        cmd_buf.push(DrawCommand::PopTransform);
    }

    if cancel_scroll {
        cmd_buf.push(DrawCommand::PopTransform);
    }

    if flow_root_inline_pushed {
        cmd_buf.push(DrawCommand::PopTransform);
    }
}

/// Record the hit-test audit event for this node when tracing is enabled.
fn record_own_paint_event(
    info: &InfoNode,
    layout: &LayoutNode,
    origin: (f32, f32),
    paint_window: Option<PaintWindow>,
    self_hidden: bool,
    box_visible: bool,
    effective_opacity: f32,
) {
    // TEMPORARY hit-test audit hook: record this node's paint-order position,
    // page-space geometry, inherited clip and where it paints ink. The page
    // space here is unscrolled from the root, matching `origin`.
    if trace::enabled()
        && let Some(bm) = layout.layout_box.iter().next()
    {
        let border_box = crate::engine::renderer_model::geom::Rect {
            x: origin.0 + (bm.border_box.x - bm.content_box.x),
            y: origin.1 + (bm.border_box.y - bm.content_box.y),
            width: bm.border_box.width,
            height: bm.border_box.height,
        };
        let content_box = crate::engine::renderer_model::geom::Rect {
            x: origin.0,
            y: origin.1,
            width: bm.content_box.width,
            height: bm.content_box.height,
        };
        let parent_origin = (origin.0 - bm.content_box.x, origin.1 - bm.content_box.y);
        let clip = paint_window.map(|window| crate::engine::renderer_model::geom::Rect {
            x: parent_origin.0 + window.x,
            y: parent_origin.1 + window.y,
            width: window.width,
            height: window.height,
        });
        let hidden = self_hidden || !box_visible || effective_opacity <= 0.0;
        let ink = if hidden {
            PaintInk::default()
        } else {
            trace::own_ink(info, layout.style(), border_box, content_box)
        };
        trace::record(PaintEvent {
            node: info as *const InfoNode,
            border_box,
            clip,
            ink,
            hidden,
        });
    }
}

/// Record the trace event and draw one text child of a node.
#[allow(clippy::too_many_arguments)]
fn paint_text_child(
    cmd_buf: &mut Vec<DrawCommand>,
    child_info: &InfoNode,
    layout: &LayoutNode,
    child_order: usize,
    style: &TextStyle,
    flow_style: &TextFlowStyle,
    text_id: usize,
    origin: (f32, f32),
    self_hidden: bool,
    subtree_culled: bool,
    effective_opacity: f32,
    child_paint_window: Option<PaintWindow>,
) {
    // TEMPORARY hit-test audit hook: record this text child's
    // own paint event. The text's page-space geometry comes from
    // the layout engine's written-back custom-object result for
    // this child (spans and box model), which is the same geometry
    // `draw_text` paints from. The thread-local text cache is not
    // used here: `TextFlowLayouter::Drop` removes its entry when
    // the layouter is dropped, and dropped/rebuilt layouters make
    // the cache unreliable for audit purposes.
    if trace::enabled() {
        // The corresponding layout child is already consumed by
        // matching branches below for container/custom children.
        // For text children the parallel layout iterator is
        // advanced once at the end of this arm; peek by index
        // instead: `layout_iter` is positioned at this child.
        let layout_child = layout.children.get(child_order);
        let spans: Vec<ui_layout::LineSpan> = match layout_child {
            Some(ui_layout::LayoutChild::Custom(custom)) => custom
                .result()
                .map(|r| {
                    if r.spans.is_empty() {
                        vec![ui_layout::LineSpan {
                            x_range: r.box_model.border_box.x
                                ..r.box_model.border_box.x + r.box_model.border_box.width,
                            line_pos: (r.box_model.border_box.x, r.box_model.border_box.y),
                            line_index: 0,
                        }]
                    } else {
                        r.spans.clone()
                    }
                })
                .unwrap_or_default(),
            Some(ui_layout::LayoutChild::Node(_node)) => layout
                .layout_box
                .iter()
                .next()
                .map(|bm| {
                    vec![ui_layout::LineSpan {
                        x_range: bm.content_box.x..bm.content_box.x + bm.content_box.width,
                        line_pos: (bm.content_box.x, bm.content_box.y),
                        line_index: 0,
                    }]
                })
                .unwrap_or_default(),
            _ => Vec::new(),
        };
        if !spans.is_empty() {
            let line_height = match flow_style.line_height {
                crate::engine::layouter::types::LineHeight::Number(factor) => {
                    flow_style.font_size * factor
                }
                crate::engine::layouter::types::LineHeight::Normal => flow_style.font_size * 1.2,
                crate::engine::layouter::types::LineHeight::Px(px) => px,
            }
            .max(1.0);
            let span_rect =
                |span: &ui_layout::LineSpan| crate::engine::renderer_model::geom::Rect {
                    x: span.line_pos.0,
                    y: span.line_pos.1,
                    width: (span.x_range.end - span.x_range.start).max(0.0),
                    height: line_height,
                };
            let first = span_rect(&spans[0]);
            let mut x0 = first.x;
            let mut y0 = first.y;
            let mut x1 = first.x + first.width;
            let mut y1 = first.y + first.height;
            for span in &spans[1..] {
                let r = span_rect(span);
                x0 = x0.min(r.x);
                y0 = y0.min(r.y);
                x1 = x1.max(r.x + r.width);
                y1 = y1.max(r.y + r.height);
            }
            let text_border_box = crate::engine::renderer_model::geom::Rect {
                x: origin.0 + x0,
                y: origin.1 + y0,
                width: (x1 - x0).max(0.0),
                height: (y1 - y0).max(0.0),
            };
            let clip = child_paint_window.map(|window| crate::engine::renderer_model::geom::Rect {
                x: origin.0 + window.x,
                y: origin.1 + window.y,
                width: window.width,
                height: window.height,
            });
            let hidden = self_hidden || subtree_culled || effective_opacity <= 0.0;
            let ink = if hidden {
                PaintInk::default()
            } else {
                trace::own_ink(
                    child_info,
                    &ui_layout::Style::default(),
                    text_border_box,
                    text_border_box,
                )
            };
            trace::record(PaintEvent {
                node: child_info as *const InfoNode,
                border_box: text_border_box,
                clip,
                ink,
                hidden,
            });
        }
    }
    // Text belongs to its parent box, so a hidden parent hides it.
    if !self_hidden && !subtree_culled {
        // Content is always drawn relative to the established box
        // space: block and flow-root inline frames push their own
        // transform, and plain inline text lives in the nearest
        // enclosing block's line space.
        draw_text(
            cmd_buf,
            style,
            *flow_style,
            text_id,
            (0.0, 0.0),
            effective_opacity,
            child_paint_window,
        );
    }
}

/// Recursively paint a container or SVG child, returning a deferred positive
/// stacking entry when the child has a positive `z-index`.
#[allow(clippy::too_many_arguments)]
fn paint_node_child(
    cmd_buf: &mut Vec<DrawCommand>,
    child_info: &InfoNode,
    node: &LayoutNode,
    origin: (f32, f32),
    transform_origin: (f32, f32),
    establishes_inline_box_space: bool,
    child_scroll: (f32, f32),
    child_viewport: StickyViewport,
    child_containing: (f32, f32),
    popups: &mut Vec<(Vec<DrawCommand>, (f32, f32))>,
    effective_opacity: f32,
    child_paint_window: Option<PaintWindow>,
    viewport_size: (f32, f32),
    child_order: usize,
) -> Option<(i32, usize, Vec<DrawCommand>)> {
    let child_origin = child_origin(node, origin);
    // A plain inline frame pushes no transform of its own, so
    // its box children inherit the enclosing block's active
    // origin; a flow-root inline (or block) frame establishes
    // its own box space, so inlines it contains are relative
    // to its own content origin.
    let inherited = if establishes_inline_box_space {
        origin
    } else {
        transform_origin
    };
    let child_transform_origin = child_transform_origin(node, origin, inherited);
    let z_index = child_info.kind.z_index();
    // The paint walk retains the parent's clip, scroll and
    // stacking state. Grow only when nearing the stack limit.
    let mut child_commands = Vec::new();
    let target = if z_index > 0 {
        &mut child_commands
    } else {
        &mut *cmd_buf
    };
    stacker::maybe_grow(128 * 1024, 2 * 1024 * 1024, || {
        generate_draw_commands_inner(
            target,
            node,
            child_info,
            child_scroll,
            child_viewport,
            child_containing,
            child_origin,
            child_transform_origin,
            popups,
            effective_opacity,
            false,
            child_paint_window,
            viewport_size,
        );
    });
    if z_index > 0 {
        Some((z_index, child_order, child_commands))
    } else {
        None
    }
}

/// Apply the sticky-position offset transform for a sticky box, returning
/// whether a transform was pushed.
fn apply_sticky_offset(
    cmd_buf: &mut Vec<DrawCommand>,
    layout: &LayoutNode,
    is_sticky: bool,
    is_fixed: bool,
    viewport: StickyViewport,
    containing: (f32, f32),
) -> bool {
    // Shift sticky boxes so each specified inset stays within the visible area
    // of the nearest scrollport. Fixed boxes are positioned relative to the
    // viewport, so sticky offsets never apply to them.
    let sticky_pushed = if is_sticky && !is_fixed {
        match layout.layout_box.iter().next() {
            Some(bm) => {
                let (dx, dy) = bm
                    .sticky_edges
                    .map(|edges| sticky_offset(&edges, &bm.border_box, viewport, containing))
                    .unwrap_or((0.0, 0.0));
                push_transform(cmd_buf, dx, dy)
            }
            None => false,
        }
    } else {
        false
    };
    sticky_pushed
}

/// Compute scroll offsets and the scrollport state passed down to children.
#[allow(clippy::too_many_arguments)]
fn child_scroll_state(
    layout: &LayoutNode,
    info: &InfoNode,
    accumulated_scroll: (f32, f32),
    is_fixed: bool,
    is_root: bool,
    viewport: StickyViewport,
    containing: (f32, f32),
) -> ((f32, f32), (f32, f32), StickyViewport, (f32, f32)) {
    // Scroll offsets of this node itself; they scroll the node's own content.
    let own_scroll = info.kind.scroll_offsets();
    // A fixed box resets the inherited displacement (already cancelled above),
    // so its descendants only inherit its own scroll offset.
    let child_scroll = if is_fixed {
        own_scroll
    } else {
        (
            accumulated_scroll.0 + own_scroll.0,
            accumulated_scroll.1 + own_scroll.1,
        )
    };

    // Sticky viewport state for this node's subtree, rebased into each child's
    // parent-content space. A node that scrolls its own content (or the root,
    // which the UI layer scrolls directly) becomes the scrollport for its
    // descendants; otherwise the inherited visible region is shifted by the
    // node's content-box offset.
    let child_viewport = if is_root || is_scrollport(&info.kind) {
        let bm = layout.layout_box.iter().next();
        let (scroll_x, scroll_y) = own_scroll;
        StickyViewport {
            top_left: bm.as_ref().map_or((0.0, 0.0), |b| {
                (
                    b.padding_box.x - b.content_box.x - scroll_x,
                    b.padding_box.y - b.content_box.y + scroll_y,
                )
            }),
            size: if is_root {
                viewport.size
            } else {
                bm.map_or(viewport.size, |b| {
                    (b.padding_box.width, b.padding_box.height)
                })
            },
        }
    } else {
        let bm = layout.layout_box.iter().next();
        StickyViewport {
            top_left: bm.map_or(viewport.top_left, |b| {
                (
                    viewport.top_left.0 - b.content_box.x,
                    viewport.top_left.1 - b.content_box.y,
                )
            }),
            size: viewport.size,
        }
    };
    let child_containing = layout
        .layout_box
        .iter()
        .next()
        .map_or(containing, |b| (b.content_box.width, b.content_box.height));

    (own_scroll, child_scroll, child_viewport, child_containing)
}
