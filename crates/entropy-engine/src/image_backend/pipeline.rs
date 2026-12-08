use std::fs;
use std::io::BufReader;
use std::path::{Path, PathBuf};

use entropy_core::capabilities::OperationId;
use entropy_core::jobs::{
    CollisionPolicy, CompressOptions, CompressionMode, JobError, OperationOptions, OutputSpec,
};
use image::ImageFormat;
use tokio_util::sync::CancellationToken;

use crate::EngineError;
use crate::output::OutputTransaction;
use crate::process::ProcessRunner;

use super::decode::{MAX_ENCODED_IMAGE_BYTES, load_image_with_limits};
use super::encode::write_image_to_staging;
use super::format::{
    ImageTarget, convert_format_extension, convert_format_to_image_target, detect_input_target,
    image_target_extension,
};
use super::jpeg::{decode_jpeg_with_metadata, transform_jpeg};
use super::metadata::edit_image_metadata;
use super::paths::{paths_refer_to_same_file, resolve_destination_path};
use super::png::optimize_png_with;
use super::tiff::recompress_tiff;
use super::transform::{apply_crop, apply_rotate, compute_resize_dimensions, resize_image};
use super::validator::ImageValidator;
use super::webp::recompress_webp;
use super::{check_cancelled, require_runner};

fn heif_recompression_quality(quality: u8) -> u8 {
    // HEVC/AV1 camera images already use efficient quantization. On libheif's
    // scale Light/Balanced/Strong use 60/53/43 instead of JPEG's 90/80/65.
    (u16::from(quality) * 2 / 3).max(1) as u8
}

pub(super) fn process_single_image(
    input: &Path,
    operation: OperationId,
    options: &OperationOptions,
    output_spec: &OutputSpec,
    runner: Option<&ProcessRunner>,
    cancellation: &CancellationToken,
) -> Result<PathBuf, JobError> {
    check_cancelled(cancellation)?;
    if !input.exists() {
        return Err(JobError::InputNotFound {
            path: input.to_path_buf(),
        });
    }
    let encoded_bytes = fs::metadata(input)
        .map_err(|error| JobError::EngineFailed {
            message: format!("failed to inspect input file: {error}"),
        })?
        .len();
    if encoded_bytes > MAX_ENCODED_IMAGE_BYTES {
        return Err(JobError::InvalidRequest {
            message: format!(
                "encoded image exceeds the {} MiB safety limit",
                MAX_ENCODED_IMAGE_BYTES / (1024 * 1024)
            ),
        });
    }
    if let OperationOptions::EditMetadata(fields) = options {
        return edit_image_metadata(input, fields, output_spec, runner, cancellation);
    }

    // 1. Determine target format, extension, quality, and metadata stripping
    let (target_format, target_ext, quality, strip_metadata) = match (operation, options) {
        (OperationId::Convert, OperationOptions::Convert(opts)) => {
            let fmt = convert_format_to_image_target(opts.format)?;
            let ext = convert_format_extension(opts.format);
            if let Some(q) = opts.quality
                && (q == 0 || q > 100)
            {
                return Err(JobError::ValidationFailed {
                    message: format!("quality must be 1-100, got {q}"),
                });
            }
            (fmt, Some(ext), opts.quality, false)
        }
        (OperationId::Compress, OperationOptions::Compress(opts)) => {
            let input_fmt = detect_input_target(input)?;
            let ext = image_target_extension(input_fmt);
            let q = match opts.mode {
                // Losslessly storing an already lossy HEIF image won't shrink it.
                CompressionMode::Lossless
                    if matches!(
                        input_fmt,
                        ImageTarget::Heic | ImageTarget::Raster(ImageFormat::Avif)
                    ) =>
                {
                    return Err(JobError::AlreadyCompact {
                        path: input.to_path_buf(),
                    });
                }
                CompressionMode::Lossless => None,
                CompressionMode::Lossy { quality } => {
                    if quality == 0 || quality > 100 {
                        return Err(JobError::ValidationFailed {
                            message: format!("quality must be 1-100, got {quality}"),
                        });
                    }
                    match input_fmt {
                        ImageTarget::Heic | ImageTarget::Raster(ImageFormat::Avif) => {
                            Some(heif_recompression_quality(quality))
                        }
                        ImageTarget::Raster(ImageFormat::Jpeg | ImageFormat::WebP) => Some(quality),
                        _ => None,
                    }
                }
            };
            (input_fmt, Some(ext), q, false)
        }
        (OperationId::Resize, OperationOptions::Resize(_))
        | (OperationId::Crop, OperationOptions::Crop(_))
        | (OperationId::Rotate, OperationOptions::Rotate(_)) => {
            let input_fmt = detect_input_target(input)?;
            let ext = image_target_extension(input_fmt);
            (input_fmt, Some(ext), None, false)
        }
        (OperationId::RemoveMetadata, OperationOptions::RemoveMetadata) => {
            let input_fmt = detect_input_target(input)?;
            let ext = image_target_extension(input_fmt);
            (input_fmt, Some(ext), None, true)
        }
        _ => {
            return Err(JobError::EngineFailed {
                message: format!("unsupported operation {:?} for image backend", operation),
            });
        }
    };

    // 2. Resolve target destination path
    let dest = resolve_destination_path(input, output_spec, target_ext)?;

    // 3. Setup output transaction with collision and source protection
    let is_same = paths_refer_to_same_file(&dest, input);
    let mut tx = if is_same && output_spec.collision == CollisionPolicy::AutoRename {
        OutputTransaction::new(&dest, CollisionPolicy::AutoRename)
    } else {
        OutputTransaction::new_with_source(&dest, input, output_spec.collision)
    }
    .map_err(JobError::from)?;

    // 4. Staged processing
    check_cancelled(cancellation)?;
    let lossless = matches!(
        options,
        OperationOptions::Compress(CompressOptions {
            mode: CompressionMode::Lossless
        })
    );
    let jpeg_coefficient_path = target_format == ImageTarget::Raster(ImageFormat::Jpeg)
        && (lossless || matches!(operation, OperationId::Rotate | OperationId::RemoveMetadata));
    // Coefficients and EXIF orientation are retained together. When a rotation
    // cannot be perfect (partial edge MCUs), fall back to a high-quality pixel
    // rotation below instead of trimming or misplacing edge pixels.
    let jpeg_transformed = jpeg_coefficient_path && {
        load_image_with_limits(input, runner, cancellation)?;
        transform_jpeg(
            input,
            tx.staging_path(),
            options,
            require_runner(runner)?,
            cancellation,
        )?
    };
    let jpeg_rotate_fallback = jpeg_coefficient_path && !jpeg_transformed;
    if jpeg_rotate_fallback {
        let _ = fs::remove_file(tx.staging_path());
    }
    let quality = if jpeg_rotate_fallback {
        Some(95)
    } else {
        quality
    };
    if jpeg_transformed {
    } else if target_format == ImageTarget::Raster(ImageFormat::WebP)
        && matches!(
            operation,
            OperationId::Compress | OperationId::RemoveMetadata
        )
    {
        recompress_webp(
            input,
            tx.staging_path(),
            quality,
            strip_metadata,
            cancellation,
        )?;
    } else if target_format == ImageTarget::Raster(ImageFormat::Png)
        && operation == OperationId::Compress
    {
        // Lossless PNG recompression: optimize directly from input bytes
        let input_bytes = fs::read(input).map_err(|e| JobError::EngineFailed {
            message: format!("failed to read input file: {e}"),
        })?;
        let optimized = optimize_png_with(&input_bytes, false, true)?;
        fs::write(tx.staging_path(), optimized).map_err(|e| JobError::EngineFailed {
            message: format!("failed to write staged file: {e}"),
        })?;
    } else if target_format == ImageTarget::Raster(ImageFormat::Tiff)
        && operation == OperationId::Compress
    {
        recompress_tiff(input, tx.staging_path(), cancellation)?;
    } else {
        let (img, jpeg_metadata) = if target_format == ImageTarget::Raster(ImageFormat::Jpeg)
            && operation == OperationId::Compress
        {
            let source = BufReader::new(fs::File::open(input).map_err(EngineError::Io)?);
            let (img, metadata) = decode_jpeg_with_metadata(source)?;
            (img, Some(metadata))
        } else {
            (load_image_with_limits(input, runner, cancellation)?, None)
        };
        check_cancelled(cancellation)?;

        // Execute operation transform
        let processed_img = match (operation, options) {
            (OperationId::Convert, _) => img,
            (OperationId::Compress, _) => img,
            (OperationId::Resize, OperationOptions::Resize(resize_opts)) => {
                let (tw, th) = compute_resize_dimensions(img.width(), img.height(), resize_opts)?;
                resize_image(&img, tw, th)?
            }
            (OperationId::Crop, OperationOptions::Crop(crop_opts)) => apply_crop(&img, crop_opts)?,
            (OperationId::Rotate, OperationOptions::Rotate(rotate_opts)) => {
                apply_rotate(&img, rotate_opts)
            }
            (OperationId::RemoveMetadata, _) => img,
            _ => unreachable!(),
        };
        check_cancelled(cancellation)?;

        // Write transformed pixels to hidden sibling staging path
        match target_format {
            ImageTarget::Raster(fmt) => {
                if fmt == ImageFormat::Avif {
                    let rgba = processed_img.to_rgba8();
                    crate::heif::encode_heic_file(
                        require_runner(runner)?,
                        crate::heif::HeifEncoding {
                            format: crate::heif::HeifFormat::Avif,
                            compression: if quality.is_none() && operation != OperationId::Convert {
                                CompressionMode::Lossless
                            } else {
                                CompressionMode::Lossy {
                                    quality: quality.unwrap_or(80),
                                }
                            },
                        },
                        rgba.as_raw(),
                        rgba.width(),
                        rgba.height(),
                        tx.staging_path(),
                        cancellation,
                    )?;
                } else {
                    write_image_to_staging(
                        &processed_img,
                        fmt,
                        quality,
                        strip_metadata,
                        jpeg_metadata,
                        tx.staging_path(),
                    )?;
                }
            }
            ImageTarget::Heic => {
                let rgba = processed_img.to_rgba8();
                let q = quality.unwrap_or(80).clamp(1, 100);
                crate::heif::encode_heic_file(
                    require_runner(runner)?,
                    crate::heif::HeifEncoding {
                        format: crate::heif::HeifFormat::Heic,
                        compression: if quality.is_none() && operation != OperationId::Convert {
                            CompressionMode::Lossless
                        } else {
                            CompressionMode::Lossy { quality: q }
                        },
                    },
                    rgba.as_raw(),
                    rgba.width(),
                    rgba.height(),
                    tx.staging_path(),
                    cancellation,
                )?;
            }
        }
    }

    // 5. Reopen staged output file, validate dimensions/format, and commit transaction
    check_cancelled(cancellation)?;
    let validator = ImageValidator {
        expected_target: target_format,
        runner,
        cancellation,
    };
    check_cancelled(cancellation)?;
    let published_path = if operation == OperationId::Compress {
        tx.commit_cancellable(
            &crate::output::ShrinkValidator {
                inner: &validator,
                source: input,
            },
            cancellation,
        )
    } else {
        tx.commit_cancellable(&validator, cancellation)
    }
    .map_err(JobError::from)?;
    Ok(published_path)
}

#[cfg(test)]
mod tests;
