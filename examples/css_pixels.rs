//! Compare a self-contained HTML page against a browser screenshot at 1x.
//! Usage: cargo run --example css_pixels -- page.html reference.png output-dir
use std::path::Path;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use image::{Rgb, RgbImage};
use orinium_browser::browser::core::resource_loader::DataURI;
use orinium_browser::browser::core::webview::{FetchKind, JsPolicy, WebView, WebViewTask};
use orinium_browser::engine::{layouter::types::ColorScheme, renderer_model};
use orinium_browser::platform::renderer::gpu::GpuRenderer;
use url::Url;

fn render(path: &Path, width: u32, height: u32) -> Result<RgbImage> {
    let viewport = (width as f32, height as f32);
    let mut view = WebView::new(ColorScheme::Light, JsPolicy::Disabled);
    view.tick();
    view.relayout(viewport);
    let base = Url::from_file_path(path.canonicalize()?)
        .map_err(|_| anyhow::anyhow!("Invalid HTML path"))?;
    view.on_html_fetched(std::fs::read_to_string(path)?, base);
    let start = Instant::now();
    let mut skipped = 0;
    loop {
        for task in view.tick() {
            match task {
                WebViewTask::Fetch {
                    kind: FetchKind::Image { source },
                    url,
                } => {
                    if url.scheme() == "data" {
                        view.on_image_fetched(source, &DataURI::decode(url.as_str())?)?;
                    } else {
                        skipped += 1;
                    }
                }
                _ => bail!("Expected a static page with inline styles and no external requests"),
            }
        }
        view.relayout(viewport);
        if view.is_ready_for_snapshot() {
            break;
        }
        ensure!(
            start.elapsed() < Duration::from_secs(45),
            "Layout did not settle"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
    if skipped != 0 {
        eprintln!("Skipped {skipped} external image requests");
    }
    let (layout, info) = view.layout_and_info().context("No layout")?;
    let mut commands = Vec::new();
    renderer_model::generate_draw_commands(&mut commands, layout, info, viewport);
    let mut renderer = pollster::block_on(GpuRenderer::offscreen(width, height))?;
    let rgba = renderer.snapshot(&commands)?;
    Ok(image::DynamicImage::ImageRgba8(rgba).into_rgb8())
}

fn compare(actual: &RgbImage, reference: &RgbImage) -> Result<(RgbImage, u64)> {
    ensure!(
        actual.dimensions() == reference.dimensions(),
        "Image dimensions differ"
    );
    let mut count = 0;
    let diff = RgbImage::from_fn(actual.width(), actual.height(), |x, y| {
        if actual.get_pixel(x, y) == reference.get_pixel(x, y) {
            Rgb([255, 255, 255])
        } else {
            count += 1;
            Rgb([191, 30, 66])
        }
    });
    Ok((diff, count))
}

fn main() -> Result<ExitCode> {
    env_logger::init();
    let args = std::env::args_os().skip(1).collect::<Vec<_>>();
    let [page, reference, output] = args.as_slice() else {
        bail!("Usage: css_pixels <page.html> <reference.png> <output-dir>");
    };
    let reference = image::open(reference)?.into_rgb8();
    let (width, height) = reference.dimensions();
    let actual = render(Path::new(page), width, height)?;
    let (diff, count) = compare(&actual, &reference)?;
    let output = Path::new(output);
    std::fs::create_dir_all(output)?;
    actual.save(output.join("orinium.png"))?;
    diff.save(output.join("diff.png"))?;
    let total = u64::from(width) * u64::from(height);
    println!(
        "{width}x{height}: {count}/{total} different pixels ({:.3}%)",
        count as f64 * 100.0 / total as f64
    );
    Ok(if count == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

#[test]
fn comparison_counts_pixels_even_if_only_one_channel_differs() {
    let reference = RgbImage::new(2, 1);
    let mut actual = reference.clone();
    assert_eq!(compare(&actual, &reference).unwrap().1, 0);
    actual.put_pixel(1, 0, Rgb([0, 1, 0]));
    assert_eq!(compare(&actual, &reference).unwrap().1, 1);
    assert!(compare(&RgbImage::new(1, 2), &reference).is_err());
}
