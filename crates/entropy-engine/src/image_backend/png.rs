use std::io::Cursor;

use entropy_core::jobs::JobError;
use image::ImageDecoder;
use oxipng::{Options as OxipngOptions, StripChunks as OxipngStripChunks};

use super::decode::{checked_image_bytes, image_limits};

/// Lossless PNG optimization. `compress` spends more effort and drops
/// rendering-irrelevant chunks (colour-relevant chunks such as ICC are kept).
pub(super) fn optimize_png_data(data: &[u8], strip_metadata: bool) -> Result<Vec<u8>, JobError> {
    optimize_png_with(data, strip_metadata, false)
}

pub(crate) fn optimize_png_with(
    data: &[u8],
    strip_metadata: bool,
    compress: bool,
) -> Result<Vec<u8>, JobError> {
    let decoder = image::codecs::png::PngDecoder::with_limits(Cursor::new(data), image_limits())
        .map_err(|error| JobError::ValidationFailed {
            message: format!("PNG preflight: {error}"),
        })?;
    let (width, height) = decoder.dimensions();
    // oxipng may retain both 16-bit filtered scanlines and decoded pixels.
    checked_image_bytes(width, height, 16)?;
    let mut options = OxipngOptions::from_preset(if compress { 4 } else { 2 });
    if strip_metadata {
        options.strip = OxipngStripChunks::All;
    } else if compress {
        options.strip = OxipngStripChunks::Safe;
    }
    oxipng::optimize_from_memory(data, &options).map_err(|e| JobError::EngineFailed {
        message: format!("oxipng optimization failed: {e}"),
    })
}

#[cfg(test)]
mod tests;
