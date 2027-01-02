//! MeshBuilder text emission.

use super::*;

impl MeshBuilder {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn emit_text(
        &mut self,
        text: &mut Option<&mut dyn TextLayoutSource>,
        x: f32,
        y: f32,
        text_str: &SmolStr,
        style: &TextStyle,
        flow_style: &TextFlowStyle,
        t: &AffineTransform,
        clip: &ClipRect,
    ) {
        let sf = self.scale_factor;
        let (tdx, tdy) = (t.dx, t.dy);
        let tw = clip.w;
        let th = clip.h;
        let font_size = flow_style.font_size;

        // Line pitch in logical pixels, matching the text renderer's
        // line-height resolution (`text.rs::create_buffer_for_text_inner`).
        let line_height_ratio = match flow_style.line_height {
            LineHeight::Normal => 1.2,
            LineHeight::Number(n) => n.max(0.0),
            LineHeight::Px(px) => px / font_size.max(1e-3),
        };
        let pitch = font_size * line_height_ratio;
        // Margin so glyph ink that spills past the em box (ascenders,
        // descenders) is never culled while still partially visible.
        let line_cull_h = pitch * 1.2;

        let clip_l = clip.x * sf;
        let clip_t = clip.y * sf;
        let clip_r = (clip.x + clip.w) * sf;
        let clip_b = (clip.y + clip.h) * sf;

        // Culling is done per line: split the input text up front so that a
        // mostly off-screen blob only lays out the lines intersecting the
        // clip, and a tall/long text no longer disappears mid-scroll when the
        // whole-block estimate (previously the clip size) would reject it.
        let sx1 = (x + tdx) * sf;
        let Some(tr) = text.as_mut() else {
            return;
        };
        for (line_index, line) in text_str.split('\n').enumerate() {
            let sy1 = (y + line_index as f32 * pitch + tdy) * sf;
            let sy2 = sy1 + line_cull_h * sf;

            if self.enable_text_culling {
                let est_w = (font_size * sf) * (line.len().max(1) as f32) * 0.5;
                if sy2 <= clip_t || sy1 >= clip_b || sx1 + est_w <= clip_l || sx1 >= clip_r {
                    continue;
                }
            }

            if line.is_empty() {
                continue;
            }

            let mut scaled = *flow_style;
            scaled.font_size = ((font_size * sf) * 64.0).round() / 64.0;
            let Some(layout) = tr.layout_text(line, style, scaled) else {
                return;
            };

            self.mesh.sections.push(TextSection {
                screen_position: (sx1, sy1),
                clip_origin: (clip.x * sf, clip.y * sf),
                bounds: (tw * sf, th * sf),
                font_weight: style.font_weight.0,
                layout,
            });
        }
    }
}
