use std::fs;
use std::io::Seek;
use std::path::Path;

use entropy_core::jobs::JobError;
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits};
use tokio_util::sync::CancellationToken;

use crate::process::ProcessRunner;

use super::format::{detect_input_format, is_heic_file};
use super::svg::{is_svg_file, load_svg_image};
use super::{check_cancelled, require_runner};

/// Maximum allowed single dimension (width or height) in pixels.
pub const MAX_IMAGE_DIMENSION: u32 = 16_384;

/// Maximum allowable total decoded pixel count (16K x 16K = 268,435,456 px).
pub const MAX_DECODED_PIXELS: u64 = (MAX_IMAGE_DIMENSION as u64) * (MAX_IMAGE_DIMENSION as u64);

/// Maximum memory allocation allowed for a single image decode (512 MiB).
pub const MAX_ALLOC_BYTES: u64 = 512 * 1024 * 1024;

/// Maximum encoded input accepted by whole-file codec paths (512 MiB).
pub const MAX_ENCODED_IMAGE_BYTES: u64 = 512 * 1024 * 1024;

pub(crate) fn checked_image_bytes(
    width: u32,
    height: u32,
    bytes_per_pixel: u64,
) -> Result<u64, JobError> {
    let bytes = u64::from(width)
        .checked_mul(u64::from(height))
        .and_then(|pixels| pixels.checked_mul(bytes_per_pixel));
    if width == 0
        || height == 0
        || width > MAX_IMAGE_DIMENSION
        || height > MAX_IMAGE_DIMENSION
        || bytes.is_none_or(|bytes| bytes > MAX_ALLOC_BYTES)
    {
        return Err(JobError::ValidationFailed {
            message: format!("image dimensions/allocation exceed safety bounds: {width}x{height}"),
        });
    }
    Ok(bytes.unwrap())
}

pub fn load_image_with_limits(
    path: &Path,
    runner: Option<&ProcessRunner>,
    cancellation: &CancellationToken,
) -> Result<DynamicImage, JobError> {
    check_cancelled(cancellation)?;
    let encoded_bytes = fs::metadata(path)
        .map_err(|error| JobError::EngineFailed {
            message: error.to_string(),
        })?
        .len();
    if encoded_bytes > MAX_ENCODED_IMAGE_BYTES {
        return Err(JobError::ValidationFailed {
            message: "encoded image exceeds safety limit".into(),
        });
    }
    if is_svg_file(path) {
        return load_svg_image(path);
    }
    if is_heic_file(path) || detect_input_format(path).ok() == Some(ImageFormat::Avif) {
        return crate::heif::decode_heic_file(require_runner(runner)?, path, cancellation);
    }
    let reader = ImageReader::open(path)
        .and_then(|reader| reader.with_guessed_format())
        .map_err(|error| JobError::EngineFailed {
            message: format!("image open: {error}"),
        })?;
    let image = decode_oriented(reader)?;
    check_cancelled(cancellation)?;
    Ok(image)
}

pub(crate) fn image_limits() -> Limits {
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_IMAGE_DIMENSION);
    limits.max_image_height = Some(MAX_IMAGE_DIMENSION);
    limits.max_alloc = Some(MAX_ALLOC_BYTES);
    limits
}

fn decode_oriented<R: std::io::BufRead + Seek + 'static>(
    reader: ImageReader<R>,
) -> Result<DynamicImage, JobError> {
    let mut decoder = checked_decoder(reader)?;
    let orientation = decoder
        .orientation()
        .map_err(|error| JobError::EngineFailed {
            message: format!("image orientation: {error}"),
        })?;
    let mut img = DynamicImage::from_decoder(decoder).map_err(|error| JobError::EngineFailed {
        message: format!("image decode: {error}"),
    })?;
    img.apply_orientation(orientation);
    Ok(img)
}

pub(super) fn checked_decoder<R: std::io::BufRead + Seek + 'static>(
    mut reader: ImageReader<R>,
) -> Result<impl ImageDecoder + use<R>, JobError> {
    reader.limits(image_limits());
    let decoder = reader
        .into_decoder()
        .map_err(|error| JobError::EngineFailed {
            message: format!("image decoder: {error}"),
        })?;
    check_decoder_dimensions(&decoder)?;
    Ok(decoder)
}

pub(super) fn check_decoder_dimensions(decoder: &impl ImageDecoder) -> Result<(), JobError> {
    let (width, height) = decoder.dimensions();
    checked_image_bytes(
        width,
        height,
        u64::from(decoder.color_type().bytes_per_pixel()).max(4),
    )?;
    Ok(())
}
