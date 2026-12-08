use std::fs;
use std::io::{BufWriter, Cursor, Write};
use std::path::Path;

use entropy_core::jobs::JobError;
use image::{DynamicImage, ImageFormat};

use crate::EngineError;

use super::JpegMetadata;
use super::jpeg::encode_jpeg;
use super::png::optimize_png_data;

pub(super) fn write_image_to_staging(
    img: &DynamicImage,
    target_format: ImageFormat,
    quality: Option<u8>,
    strip_metadata: bool,
    jpeg_metadata: Option<JpegMetadata>,
    staging_path: &Path,
) -> Result<(), JobError> {
    match target_format {
        ImageFormat::Png => {
            let mut cursor = Cursor::new(Vec::new());
            img.write_to(&mut cursor, ImageFormat::Png)
                .map_err(|e| JobError::EngineFailed {
                    message: format!("PNG encoding failed: {e}"),
                })?;
            let raw_bytes = cursor.into_inner();
            let optimized = optimize_png_data(&raw_bytes, strip_metadata)?;
            fs::write(staging_path, optimized).map_err(|e| JobError::EngineFailed {
                message: format!("failed to write staged PNG: {e}"),
            })?;
        }
        ImageFormat::Jpeg => {
            let file = fs::File::create(staging_path).map_err(EngineError::Io)?;
            let mut writer = BufWriter::new(file);
            if let Some(metadata) = jpeg_metadata {
                encode_jpeg(&mut writer, img, quality.unwrap_or(80), metadata)?;
            } else if img.as_rgb8().is_some() {
                encode_jpeg(
                    &mut writer,
                    img,
                    quality.unwrap_or(80),
                    JpegMetadata::default(),
                )?;
            } else {
                // Non-compression operations have historically encoded RGB JPEGs.
                encode_jpeg(
                    &mut writer,
                    &img.to_rgb8().into(),
                    quality.unwrap_or(80),
                    JpegMetadata::default(),
                )?;
            }
            writer.flush().map_err(EngineError::Io)?;
        }
        ImageFormat::WebP => {
            let rgba = img.to_rgba8();
            let encoder = webp::Encoder::from_rgba(rgba.as_raw(), rgba.width(), rgba.height());
            let encoded = match quality {
                Some(q) => encoder.encode(f32::from(q)),
                None => encoder.encode_lossless(),
            };
            fs::write(staging_path, &*encoded).map_err(|error| JobError::EngineFailed {
                message: format!("WebP write: {error}"),
            })?;
        }
        ImageFormat::Tiff => {
            let file = fs::File::create(staging_path).map_err(|e| JobError::EngineFailed {
                message: format!("failed to create staging file: {e}"),
            })?;
            let mut writer = BufWriter::new(file);
            img.write_to(&mut writer, ImageFormat::Tiff)
                .map_err(|e| JobError::EngineFailed {
                    message: format!("TIFF encoding failed: {e}"),
                })?;
            writer.flush().map_err(|e| JobError::EngineFailed {
                message: format!("failed to flush TIFF staging file: {e}"),
            })?;
        }
        ImageFormat::Bmp => {
            let file = fs::File::create(staging_path).map_err(|e| JobError::EngineFailed {
                message: format!("failed to create staging file: {e}"),
            })?;
            let mut writer = BufWriter::new(file);
            img.write_to(&mut writer, ImageFormat::Bmp)
                .map_err(|e| JobError::EngineFailed {
                    message: format!("BMP encoding failed: {e}"),
                })?;
            writer.flush().map_err(|e| JobError::EngineFailed {
                message: format!("failed to flush BMP staging file: {e}"),
            })?;
        }
        other => {
            return Err(JobError::EngineFailed {
                message: format!("unsupported image format for writing: {other:?}"),
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
