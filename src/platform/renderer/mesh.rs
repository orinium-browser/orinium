//! GPU-agnostic geometry layer.
//!
//! Interprets [`DrawCommand`]s into a vertex mesh and text sections without
//! touching `wgpu`, so the whole command → geometry path is unit-testable
//! without a GPU. [`GpuRenderer`](crate::platform::renderer::gpu::GpuRenderer)
//! consumes the produced mesh and uploads it to GPU buffers.

use std::sync::Arc;

use orinium_text::TextLayout;
use smol_str::SmolStr;

use crate::engine::layouter::types::{
    Color, ColorStop, Gradient, GradientKind, GradientSpread, LineHeight, RadialShape,
    RadialSizeKind, TextFlowStyle, TextStyle,
};
use crate::engine::renderer_model::{
    AffineTransform, Brush, DrawCommand, Image, Paint, Path, Rect, TextPathAnchor,
};

/// A single vertex: NDC position plus linear-space color.
#[repr(C)]
#[derive(Copy, Clone, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Vertex {
    pub position: [f32; 3],
    pub color: [f32; 4],
}

/// A positioned, clipped text layout ready for the glyph pipeline.
#[derive(Clone)]
pub struct TextSection {
    pub screen_position: (f32, f32),
    pub clip_origin: (f32, f32),
    pub bounds: (f32, f32),
    pub font_weight: u16,
    pub layout: Arc<TextLayout>,
}

/// A clipped image rectangle ready for the textured GPU pipeline.
#[derive(Clone)]
pub struct ImageSection {
    pub image: Image,
    pub rect: Rect,
    pub uv: Rect,
    pub opacity: f32,
}

/// One draw in command order. The GPU renders [`Mesh::draw_items`] in order so
/// that later commands composite over earlier ones (e.g. text drawn after a
/// shape is no longer forced on top by buffer-type passes).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum DrawItem {
    /// A range of [`Mesh::vertices`] to draw with the shape pipeline.
    Fill {
        vertex_start: u32,
        vertex_count: u32,
    },
    /// An index into [`Mesh::images`].
    Image(usize),
    /// An index into [`Mesh::sections`].
    Text(usize),
}

/// Source of pre-laid-out text, decoupled from the [`MeshBuilder`] so that the
/// geometry layer stays free of font-system / GPU state.
pub trait TextLayoutSource {
    /// Lay out `text` with `style` (already in physical pixel units).
    fn layout_text(
        &mut self,
        text: &str,
        style: &TextStyle,
        flow_style: TextFlowStyle,
    ) -> Option<Arc<TextLayout>>;

    /// Shapes text and places its glyph outlines along the first subpath.
    /// Implementations without outline access can leave textPath unsupported.
    fn outline_text_on_path(
        &mut self,
        _text: &str,
        _style: &TextStyle,
        _flow_style: TextFlowStyle,
        _path: &Path,
        _start_offset: f32,
        _anchor: TextPathAnchor,
    ) -> Option<Path> {
        None
    }
}

/// The result of interpreting a command list: CPU-side vertices and text.
pub struct Mesh {
    pub vertices: Vec<Vertex>,
    pub draw_items: Vec<DrawItem>,
    pub sections: Vec<TextSection>,
    pub images: Vec<ImageSection>,
}

/// An axis-aligned clip region in logical (pre-scale-factor) coordinates.
#[derive(Clone, Copy)]
struct ClipRect {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

/// Builds a [`Mesh`] from [`DrawCommand`]s, reusing allocations across frames.
pub struct MeshBuilder {
    screen_width: f32,
    screen_height: f32,
    scale_factor: f32,
    enable_text_culling: bool,

    mesh: Mesh,

    transform_stack: Vec<AffineTransform>,
    clip_stack: Vec<ClipRect>,

    // Scratch buffers, reused across frames to avoid allocation churn.
    ring_scratch: Vec<Vec<(f32, f32)>>,
    clip_in: Vec<(f32, f32)>,
    clip_out: Vec<(f32, f32)>,
    tri_indices: Vec<[u32; 3]>,
}

impl MeshBuilder {
    /// Creates a builder for a viewport of `screen_width` × `screen_height`
    /// physical pixels at the given scale factor.
    pub fn new(screen_width: f32, screen_height: f32, scale_factor: f32) -> Self {
        Self {
            screen_width,
            screen_height,
            scale_factor,
            enable_text_culling: true,
            mesh: Mesh {
                vertices: Vec::new(),
                draw_items: Vec::new(),
                sections: Vec::new(),
                images: Vec::new(),
            },
            transform_stack: vec![AffineTransform::identity()],
            clip_stack: vec![ClipRect {
                x: 0.0,
                y: 0.0,
                w: screen_width,
                h: screen_height,
            }],
            ring_scratch: Vec::new(),
            clip_in: Vec::new(),
            clip_out: Vec::new(),
            tri_indices: Vec::new(),
        }
    }

    pub fn set_screen_size(&mut self, width: f32, height: f32) {
        self.screen_width = width;
        self.screen_height = height;
    }

    pub fn set_scale_factor(&mut self, scale_factor: f32) {
        self.scale_factor = scale_factor;
    }

    pub fn set_text_culling(&mut self, enabled: bool) {
        self.enable_text_culling = enabled;
    }

    /// Interprets `commands` and rebuilds the internal mesh. Returns the
    /// freshly built mesh, whose buffers are reused on the next call.
    pub fn build(
        &mut self,
        commands: &[DrawCommand],
        text: &mut Option<&mut dyn TextLayoutSource>,
    ) -> &Mesh {
        self.mesh.vertices.clear();
        self.mesh.draw_items.clear();
        self.mesh.sections.clear();
        self.mesh.images.clear();

        self.transform_stack.clear();
        self.transform_stack.push(AffineTransform::identity());
        self.clip_stack.clear();
        self.clip_stack.push(ClipRect {
            x: 0.0,
            y: 0.0,
            w: self.screen_width,
            h: self.screen_height,
        });

        for command in commands {
            match command {
                DrawCommand::PushTransform { transform } => {
                    let parent = *self.transform_stack.last().unwrap();
                    self.transform_stack.push(parent.then(transform));
                }
                DrawCommand::PopTransform => {
                    if self.transform_stack.len() > 1 {
                        self.transform_stack.pop();
                    }
                }
                DrawCommand::PushClip { path, rule: _ } => {
                    let t = *self.transform_stack.last().unwrap();
                    let parent = self.clip_stack.last().copied();
                    self.clip_stack.push(push_clip(&t, path, parent));
                }
                DrawCommand::PopClip => {
                    if self.clip_stack.len() > 1 {
                        self.clip_stack.pop();
                    }
                }
                DrawCommand::Fill {
                    path,
                    paint,
                    rule: _,
                } => {
                    let t = *self.transform_stack.last().unwrap();
                    let clip = *self.clip_stack.last().unwrap();
                    let vertices_before = self.mesh.vertices.len() as u32;
                    let images_before = self.mesh.images.len();
                    self.emit_fill(&t, &clip, path, paint);
                    if self.mesh.images.len() > images_before {
                        self.mesh.draw_items.push(DrawItem::Image(images_before));
                    } else {
                        let vertex_count = self.mesh.vertices.len() as u32 - vertices_before;
                        if vertex_count > 0 {
                            self.mesh.draw_items.push(DrawItem::Fill {
                                vertex_start: vertices_before,
                                vertex_count,
                            });
                        }
                    }
                }
                DrawCommand::DrawText {
                    x,
                    y,
                    text: tstr,
                    style,
                    flow_style,
                } => {
                    let t = *self.transform_stack.last().unwrap();
                    let clip = *self.clip_stack.last().unwrap();
                    let sections_before = self.mesh.sections.len();
                    self.emit_text(text, *x, *y, tstr, style, flow_style, &t, &clip);
                    for section in sections_before..self.mesh.sections.len() {
                        self.mesh.draw_items.push(DrawItem::Text(section));
                    }
                }
                DrawCommand::DrawTextPath {
                    path,
                    start_offset,
                    anchor,
                    text: text_str,
                    style,
                    flow_style,
                    paint,
                } => {
                    let t = *self.transform_stack.last().unwrap();
                    let clip = *self.clip_stack.last().unwrap();
                    if let Some(source) = text.as_mut()
                        && let Some(glyph_path) = source.outline_text_on_path(
                            text_str,
                            style,
                            *flow_style,
                            path,
                            *start_offset,
                            *anchor,
                        )
                    {
                        let vertices_before = self.mesh.vertices.len() as u32;
                        let images_before = self.mesh.images.len();
                        self.emit_fill(&t, &clip, &glyph_path, paint);
                        if self.mesh.images.len() > images_before {
                            self.mesh.draw_items.push(DrawItem::Image(images_before));
                        } else {
                            let vertex_count = self.mesh.vertices.len() as u32 - vertices_before;
                            if vertex_count > 0 {
                                self.mesh.draw_items.push(DrawItem::Fill {
                                    vertex_start: vertices_before,
                                    vertex_count,
                                });
                            }
                        }
                    }
                }
                DrawCommand::SystemUi { .. } => {
                    // TODO: implement composite/render system UI element
                }
            }
        }

        &self.mesh
    }
}

mod clip;
mod fill;
mod gradient;
#[cfg(test)]
mod tests;
mod text;
mod triangulate;

use self::clip::*;
use self::gradient::*;
use self::triangulate::*;
