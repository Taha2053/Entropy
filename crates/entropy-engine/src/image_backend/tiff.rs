use std::fs;
use std::io::{BufReader, BufWriter, Seek, Write};
use std::path::Path;

use entropy_core::capabilities::OperationId;
use entropy_core::jobs::JobError;
use image::{DynamicImage, ImageFormat, ImageReader};
use tokio_util::sync::CancellationToken;

use crate::EngineError;

use super::check_cancelled;
use super::decode::checked_decoder;

pub(super) fn recompress_tiff(
    input: &Path,
    staging: &Path,
    cancellation: &CancellationToken,
) -> Result<(), JobError> {
    use tiff::encoder::{Compression, DeflateLevel, Predictor, TiffEncoder, colortype::*};
    use tiff::tags::{ExtraSamples, Tag};

    let tiff_error = |error: tiff::TiffError| JobError::EngineFailed {
        message: format!("TIFF recompression: {error}"),
    };
    let mut reader = BufReader::new(fs::File::open(input).map_err(EngineError::Io)?);
    let (orientation, icc, alpha) = {
        let mut decoder = tiff::decoder::Decoder::new(&mut reader).map_err(tiff_error)?;
        let extra = decoder
            .find_tag_unsigned_vec::<u16>(Tag::ExtraSamples)
            .map_err(tiff_error)?
            .unwrap_or_default();
        let alpha = match extra.as_slice() {
            [sample] => ExtraSamples::from_u16(*sample)
                .filter(|sample| *sample != ExtraSamples::Unspecified),
            _ => None,
        };
        if decoder.more_images()
            || matches!(
                decoder.colortype().map_err(tiff_error)?,
                tiff::ColorType::CMYK(_) | tiff::ColorType::CMYKA(_)
            )
            || (!extra.is_empty() && alpha.is_none())
        {
            return Err(JobError::UnsupportedOperation {
                operation: OperationId::Compress,
                path: input.to_path_buf(),
            });
        }
        (
            decoder
                .find_tag_unsigned::<u16>(Tag::Orientation)
                .map_err(tiff_error)?,
            decoder.get_tag_u8_vec(Tag::IccProfile).ok(),
            alpha,
        )
    };
    reader.rewind().map_err(EngineError::Io)?;
    let decoder = checked_decoder(ImageReader::with_format(reader, ImageFormat::Tiff))?;
    let img = DynamicImage::from_decoder(decoder).map_err(|error| JobError::EngineFailed {
        message: format!("TIFF decode: {error}"),
    })?;
    check_cancelled(cancellation)?;

    let mut writer = BufWriter::new(fs::File::create(staging).map_err(EngineError::Io)?);
    let predictor = if matches!(
        img,
        DynamicImage::ImageRgb32F(_)
            | DynamicImage::ImageRgba32F(_)
            | DynamicImage::ImageLumaA8(_)
            | DynamicImage::ImageLumaA16(_)
    ) {
        Predictor::None
    } else {
        Predictor::Horizontal
    };
    let mut encoder = TiffEncoder::new(&mut writer)
        .map_err(tiff_error)?
        .with_compression(Compression::Deflate(DeflateLevel::Balanced))
        .with_predictor(predictor);
    macro_rules! encode {
        ($color:ty, $pixels:expr, $gray_alpha:expr) => {{
            let mut image = encoder
                .new_image::<$color>($pixels.width(), $pixels.height())
                .map_err(tiff_error)?;
            if $gray_alpha {
                image
                    .extra_samples(&[alpha.unwrap_or(ExtraSamples::UnassociatedAlpha)])
                    .map_err(tiff_error)?;
            }
            let directory = image.encoder();
            if let Some(orientation) = orientation {
                directory
                    .write_tag(Tag::Orientation, orientation)
                    .map_err(tiff_error)?;
            }
            if let Some(profile) = &icc {
                directory
                    .write_tag(Tag::IccProfile, profile.as_slice())
                    .map_err(tiff_error)?;
            }
            if !$gray_alpha && let Some(alpha) = alpha {
                directory
                    .write_tag(Tag::ExtraSamples, std::slice::from_ref(&alpha.to_u16()))
                    .map_err(tiff_error)?;
            }
            image.write_data($pixels.as_raw()).map_err(tiff_error)?;
        }};
    }
    match img {
        DynamicImage::ImageLuma8(pixels) => encode!(Gray8, pixels, false),
        DynamicImage::ImageLuma16(pixels) => encode!(Gray16, pixels, false),
        DynamicImage::ImageLumaA8(pixels) => encode!(Gray8, pixels, true),
        DynamicImage::ImageLumaA16(pixels) => encode!(Gray16, pixels, true),
        DynamicImage::ImageRgb8(pixels) => encode!(RGB8, pixels, false),
        DynamicImage::ImageRgb16(pixels) => encode!(RGB16, pixels, false),
        DynamicImage::ImageRgb32F(pixels) => encode!(RGB32Float, pixels, false),
        DynamicImage::ImageRgba8(pixels) => encode!(RGBA8, pixels, false),
        DynamicImage::ImageRgba16(pixels) => encode!(RGBA16, pixels, false),
        DynamicImage::ImageRgba32F(pixels) => encode!(RGBA32Float, pixels, false),
        _ => {
            return Err(JobError::UnsupportedOperation {
                operation: OperationId::Compress,
                path: input.to_path_buf(),
            });
        }
    }
    writer.flush().map_err(EngineError::Io)?;
    Ok(())
}

#[cfg(test)]
mod tests;
