//! Draw command model: the rendering instructions produced from layout.
//!
//! The geometry primitives live in [`crate::engine::renderer_model::geom`],
//! paths in [`crate::engine::renderer_model::path`], and the layout → command
//! generation in [`crate::engine::renderer_model::box_model`].

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result};
use smol_str::SmolStr;

use crate::engine::layouter::types::{Color, Gradient, TextFlowStyle, TextStyle};
use crate::engine::renderer_model::geom::{AffineTransform, Rect};
use crate::engine::renderer_model::path::Path;

/// Fill rule for path filling.
///
/// The GPU rasterizer currently only uses this to select the winding mode of
/// the ear-clipping triangulation; a fully correct stencil-based fill for
/// arbitrary self-intersecting paths is not implemented.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FillRule {
    NonZero,
    EvenOdd,
}

/// A fill source: a solid color or a gradient.
#[derive(Debug, Clone, PartialEq)]
pub enum Brush {
    Solid(Color),
    Gradient(Gradient),
    /// A decoded RGBA image sampled across the fill path's bounds.
    Image(Image),
}

/// Decoded image pixels shared between the engine and platform renderer.
#[derive(Debug, Clone, PartialEq)]
pub struct Image {
    id: u64,
    width: u32,
    height: u32,
    rgba: Arc<[u8]>,
    pub(crate) natural_size: (f32, f32),
    pub(crate) has_natural_ratio: bool,
    pub(crate) ratio_only: bool,
}

impl Image {
    /// Decodes encoded image bytes into RGBA8 pixels.
    ///
    /// Returns an error when the bytes are not a supported image format.
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if let Ok(decoded) = image::load_from_memory(bytes) {
            let rgba = decoded.to_rgba8();
            let (width, height) = rgba.dimensions();
            return Self::from_rgba(width, height, rgba.into_raw());
        }

        Self::decode_svg(bytes).context("failed to decode image")
    }

    fn decode_svg(bytes: &[u8]) -> Result<Self> {
        let raster = crate::engine::svg::rasterize_from_bytes(bytes, None)
            .map_err(|error| anyhow::anyhow!("invalid SVG image: {error}"))?;
        let mut image = Self::from_rgba(raster.width, raster.height, raster.rgba)?;
        let (width, height, ratio) = (
            raster.natural_width,
            raster.natural_height,
            raster.natural_ratio,
        );
        image.has_natural_ratio = ratio.is_some();
        image.ratio_only = width.is_none() && height.is_none() && ratio.is_some();
        image.natural_size = match (width, height, ratio) {
            (Some(w), None, Some(r)) => (w, w / r),
            (None, Some(h), Some(r)) => (h * r, h),
            // Use the default object size when no concrete size was specified.
            (None, None, Some(r)) => ((150.0 * r).min(300.0), (300.0 / r).min(150.0)),
            _ => (width.unwrap_or(300.0), height.unwrap_or(150.0)),
        };
        Ok(image)
    }

    /// Creates an image from decoded RGBA8 pixels.
    ///
    /// Returns an error when the byte length does not match the dimensions.
    pub fn from_rgba(width: u32, height: u32, rgba: Vec<u8>) -> Result<Self> {
        static NEXT_IMAGE_ID: AtomicU64 = AtomicU64::new(1);

        let expected_len = (width as usize)
            .checked_mul(height as usize)
            .and_then(|pixels| pixels.checked_mul(4))
            .context("image dimensions exceed addressable memory")?;
        if rgba.len() != expected_len {
            anyhow::bail!(
                "invalid RGBA byte length: expected {expected_len}, got {}",
                rgba.len()
            );
        }
        Ok(Self {
            id: NEXT_IMAGE_ID.fetch_add(1, Ordering::Relaxed),
            width,
            height,
            rgba: Arc::from(rgba),
            natural_size: (width as f32, height as f32),
            has_natural_ratio: true,
            ratio_only: false,
        })
    }

    /// Returns the renderer-unique image identifier.
    pub fn id(&self) -> u64 {
        self.id
    }

    /// Returns the decoded image width in pixels.
    pub fn width(&self) -> u32 {
        self.width
    }

    /// Returns the decoded image height in pixels.
    pub fn height(&self) -> u32 {
        self.height
    }

    /// Returns the decoded RGBA8 pixel bytes.
    pub fn rgba(&self) -> &[u8] {
        &self.rgba
    }
}

/// An image source that can participate in layout as a replaced element.
///
/// `Image` is the software-rasterized pixel buffer (existing path).
/// `Svg` holds the GPU-path [`DrawCommand::Fill`] instructions produced by
/// [`crate::engine::svg::svg_to_draw_commands`] so SVG documents render
/// through the wgpu pipeline without a pixel buffer.
#[derive(Debug, Clone, PartialEq)]
pub enum ImageElement {
    Image(Image),
    Svg(Vec<DrawCommand>),
}

impl ImageElement {
    /// Returns the intrinsic width, or `None` when unavailable (e.g. SVG whose
    /// command list does not carry an explicit viewport size).
    pub fn width(&self) -> Option<f32> {
        match self {
            ImageElement::Image(image) => Some(image.width() as f32),
            ImageElement::Svg(_) => None,
        }
    }

    /// Returns the intrinsic height, or `None` when unavailable.
    pub fn height(&self) -> Option<f32> {
        match self {
            ImageElement::Image(image) => Some(image.height() as f32),
            ImageElement::Svg(_) => None,
        }
    }
}

/// How a path is painted: the brush plus an opacity multiplier.
#[derive(Debug, Clone, PartialEq)]
pub struct Paint {
    pub brush: Brush,
    pub opacity: f32,
}

/// A drawing instruction for the GPU renderer.
#[derive(Debug, Clone, PartialEq)]
pub enum DrawCommand {
    /// Fill a path.
    ///
    /// The `opacity` is applied to solid color fills.
    Fill {
        path: Path,
        paint: Paint,
        rule: FillRule,
    },
    /// Draw a text run at `(x, y)`.
    DrawText {
        x: f32,
        y: f32,
        text: SmolStr,
        style: TextStyle,
        flow_style: TextFlowStyle,
    },
    /// Draw SVG text along a referenced path. Glyph outlines are generated by
    /// the active text renderer so shaping and font fallback match normal text.
    DrawTextPath {
        path: Path,
        start_offset: f32,
        anchor: TextPathAnchor,
        text: SmolStr,
        style: TextStyle,
        flow_style: TextFlowStyle,
        paint: Paint,
    },
    /// Push a clip region given by a path.
    ///
    /// Non-rectangular paths are approximated by their bounding box.
    PushClip {
        path: Path,
        rule: FillRule,
    },
    PopClip,
    /// Push a coordinate transform.
    PushTransform {
        transform: AffineTransform,
    },
    PopTransform,

    /// Delegate rendering to a platform-native system UI element.
    ///
    /// The renderer composites or renders the element identified by
    /// [`SystemUiKind`] at the given rectangle within the current
    /// coordinate space.
    SystemUi {
        kind: SystemUiKind,
        rect: Rect,
    },
}

/// Horizontal anchoring for SVG text on a path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextPathAnchor {
    Start,
    Middle,
    End,
}

/// Discriminator for [`DrawCommand::SystemUi`].
/// Stub
#[derive(Debug, Clone, PartialEq)]
pub enum SystemUiKind {
    /// Composite an external surface (WebView, iframe, …).
    WebView { surface_id: usize },
    /// Render a platform-native input widget.
    Input {
        value: SmolStr,
        placeholder: SmolStr,
    },
}

#[cfg(test)]
mod image_tests {
    use super::Image;

    #[test]
    fn svg_natural_size_is_independent_of_raster_resolution() {
        let decode = |svg: &str| Image::decode(svg.as_bytes()).unwrap();
        let no_size = decode("<svg></svg>");
        assert!(!no_size.has_natural_ratio);
        assert_eq!(no_size.natural_size, (300.0, 150.0));
        let ratio = decode("<svg viewBox='0 0 100 10'></svg>");
        assert!(ratio.ratio_only);
        let height = decode("<svg height='20px' viewBox='0 0 100 10'></svg>");
        assert_eq!(height.natural_size, (200.0, 20.0));
        assert!(!height.ratio_only);
    }

    #[test]
    fn image_decode_rasterizes_svg_assets() {
        let image = Image::decode(
            br##"<svg xmlns="http://www.w3.org/2000/svg" width="12" height="8">
                <rect width="12" height="8" fill="#ff0000"/>
            </svg>"##,
        )
        .expect("SVG decodes");
        assert_eq!(image.width(), 12);
        assert_eq!(image.height(), 8);
        assert_eq!(&image.rgba()[0..4], &[255, 0, 0, 255]);
    }
}
