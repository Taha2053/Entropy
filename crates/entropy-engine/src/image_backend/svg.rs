use std::fs;
use std::io::{Cursor, Read};
use std::path::Path;

use entropy_core::jobs::JobError;
use image::{DynamicImage, ImageDecoder, ImageReader, RgbaImage};

use super::decode::checked_image_bytes;

pub(super) fn is_svg_file(path: &Path) -> bool {
    if let Some(ext) = path.extension().and_then(|e| e.to_str())
        && ext.eq_ignore_ascii_case("svg")
    {
        return true;
    }
    if let Ok(mut f) = fs::File::open(path) {
        let mut buf = [0u8; 512];
        if let Ok(n) = f.read(&mut buf) {
            let Ok(s) = std::str::from_utf8(&buf[..n]) else {
                return false;
            };
            let s_trimmed = s.trim_start();
            return s_trimmed.starts_with("<svg") || s_trimmed.contains("<svg");
        }
    }
    false
}

/// Largest decompressed SVGZ document accepted.
const MAX_SVG_TEXT_BYTES: u64 = 64 * 1024 * 1024;

fn gunzip_svg_text(compressed: &[u8]) -> Result<String, JobError> {
    let mut text = Vec::new();
    flate2::read::GzDecoder::new(compressed)
        .take(MAX_SVG_TEXT_BYTES + 1)
        .read_to_end(&mut text)
        .map_err(|error| JobError::EngineFailed {
            message: format!("SVG decompress: {error}"),
        })?;
    if text.len() as u64 > MAX_SVG_TEXT_BYTES {
        return Err(JobError::ValidationFailed {
            message: "compressed SVG expands beyond the size limit".into(),
        });
    }
    String::from_utf8(text).map_err(|error| JobError::EngineFailed {
        message: format!("SVG parse: {error}"),
    })
}

pub(super) fn load_svg_image(path: &Path) -> Result<DynamicImage, JobError> {
    let bytes = fs::read(path).map_err(|error| JobError::EngineFailed {
        message: error.to_string(),
    })?;
    let mut options = resvg::usvg::Options::default();
    options.image_href_resolver.resolve_string = Box::new(|_, _| None);
    // Embedded raster resources are preflighted before resvg can allocate them.
    let default_data = resvg::usvg::ImageHrefResolver::default_data_resolver();
    options.image_href_resolver.resolve_data = Box::new(move |mime, data, options| {
        if mime != "image/svg+xml" {
            let reader = ImageReader::new(Cursor::new(data.as_slice()))
                .with_guessed_format()
                .ok()?;
            let decoder = reader.into_decoder().ok()?;
            let (w, h) = decoder.dimensions();
            checked_image_bytes(w, h, 4).ok()?;
        }
        default_data(mime, data, options)
    });
    let tree = if bytes.starts_with(&[0x1f, 0x8b]) {
        // usvg would gunzip without any output bound; decompress here under
        // a cap and parse the text directly so it is never gunzipped twice.
        let text = gunzip_svg_text(&bytes)?;
        resvg::usvg::Tree::from_str(&text, &options)
    } else {
        resvg::usvg::Tree::from_data(&bytes, &options)
    }
    .map_err(|error| JobError::EngineFailed {
        message: format!("SVG parse: {error}"),
    })?;
    let size = tree.size().to_int_size();
    checked_image_bytes(size.width(), size.height(), 4)?;
    let mut pixmap =
        resvg::tiny_skia::Pixmap::new(size.width(), size.height()).ok_or_else(|| {
            JobError::EngineFailed {
                message: "SVG raster allocation failed".into(),
            }
        })?;
    resvg::render(
        &tree,
        resvg::tiny_skia::Transform::identity(),
        &mut pixmap.as_mut(),
    );
    // tiny-skia stores premultiplied RGBA; image-rs expects straight alpha.
    for pixel in pixmap.data_mut().as_chunks_mut::<4>().0 {
        let alpha = u32::from(pixel[3]);
        for channel in &mut pixel[..3] {
            *channel = (u32::from(*channel) * 255 + alpha / 2)
                .checked_div(alpha)
                .unwrap_or(0)
                .min(255) as u8;
        }
    }
    RgbaImage::from_raw(size.width(), size.height(), pixmap.take())
        .map(DynamicImage::ImageRgba8)
        .ok_or_else(|| JobError::EngineFailed {
            message: "SVG raster buffer mismatch".into(),
        })
}

#[cfg(test)]
mod tests;
