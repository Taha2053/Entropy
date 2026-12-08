//! `ImageBackend`: Production image processing backend for Entropy.
//!
//! Handles image operations: `Convert`, `Compress`, `Resize`, `Crop`, `Rotate`,
//! `RemoveMetadata`, and `Inspect` across standard formats:
//! PNG, JPEG, WebP, AVIF, TIFF, and BMP via `image`, `fast_image_resize`, and `oxipng`.
//!
//! # Safety and Invariants
//! - **Original Preservation**: Originals are never overwritten or modified in-place.
//! - **Atomic Staging**: Outputs stage in hidden siblings on the destination filesystem
//!   and are published atomically via `OutputTransaction` with no-clobber guarantees.
//! - **Staged Reopening & Validation**: All staged files are reopened, decoded with limits,
//!   and verified before publication commit.
//! - **Decoded-Pixel Defense**: Strict bounds on image dimensions (max 16,384px) and
//!   maximum pixel count / memory allocation prevent decompression bombs and allocation DoS.
//! - **Off-Thread Execution**: Blocking CPU-bound image work runs on `tokio::task::spawn_blocking`
//!   to avoid stalling the async scheduler.
//! - **Monotonic Progress & Cancellation**: Responsive cancellation between items, monotonic
//!   `JobProgress` reporting.
//! - **No Fake Outputs**: `Inspect` returns diagnostic result metadata without creating dummy files.
use std::borrow::Cow;
use std::ffi::OsString;
use std::fs;
use std::io::{BufReader, BufWriter, Cursor, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use crate::bundle::{EngineBundle, EngineKind};
use crate::process::{ProcessRunner, ProcessSpec};
use tokio_util::sync::CancellationToken;

use entropy_core::capabilities::OperationId;
use entropy_core::detection::{FileKind, detect_file};
use entropy_core::jobs::{
    CollisionPolicy, CompressOptions, CompressionMode, ConvertFormat, CropOptions, JobError,
    JobProgress, JobRequest, JobResult, JobStatus, OperationOptions, OutputLocation, OutputSpec,
    ResizeOptions, RotateAngle, RotateOptions, validate_request,
};
use fast_image_resize::images::{Image, ImageRef};
use fast_image_resize::{PixelType, Resizer};
use image::{
    DynamicImage, GrayAlphaImage, GrayImage, ImageDecoder, ImageEncoder, ImageFormat, ImageReader,
    Limits, RgbImage, RgbaImage,
};
use oxipng::{Options as OxipngOptions, StripChunks as OxipngStripChunks};

use crate::EngineError;
use crate::output::{OutputTransaction, OutputValidator};
use crate::scheduler::{Backend, JobContext};

// ---------------------------------------------------------------------------
// Constants & Defense Bounds
// ---------------------------------------------------------------------------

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

fn check_cancelled(cancellation: &CancellationToken) -> Result<(), JobError> {
    if cancellation.is_cancelled() {
        Err(JobError::Cancelled)
    } else {
        Ok(())
    }
}

fn require_runner(runner: Option<&ProcessRunner>) -> Result<&ProcessRunner, JobError> {
    runner.ok_or_else(|| JobError::EngineFailed {
        message: "this codec requires the verified private engine bundle".into(),
    })
}

// ---------------------------------------------------------------------------
// ImageBackend
// ---------------------------------------------------------------------------

/// Production image processing backend implementing `scheduler::Backend`.
#[derive(Clone, Default)]
pub struct ImageBackend {
    runner: Option<Arc<ProcessRunner>>,
}

impl ImageBackend {
    /// Create a new `ImageBackend`.
    pub fn new() -> Self {
        Self { runner: None }
    }

    /// Create an `ImageBackend` bound to a process runner for private bundled engines.
    pub fn new_with_runner(runner: Arc<ProcessRunner>) -> Self {
        Self {
            runner: Some(runner),
        }
    }

    /// Create an `ImageBackend` bound to a verified engine bundle.
    pub fn with_bundle(bundle: Arc<EngineBundle>) -> Self {
        Self {
            runner: Some(Arc::new(ProcessRunner::new(bundle))),
        }
    }

    /// Access the underlying process runner.
    pub fn runner(&self) -> Option<&ProcessRunner> {
        self.runner.as_deref()
    }

    /// Execute `Inspect` operation without creating output files.
    async fn execute_inspect(
        &self,
        request: JobRequest,
        context: JobContext,
        started_at: Instant,
    ) -> JobResult {
        let runner = self.runner.clone();
        let mut errors: Vec<_> = context
            .run_batch(
                &request.inputs,
                move |input, cancellation| {
                    inspect_single_image(input, runner.as_deref(), cancellation)
                },
                |index, completed, result| {
                    let input = &request.inputs[index];
                    let name = input
                        .file_name()
                        .unwrap_or(input.as_os_str())
                        .to_string_lossy();
                    let description = match result {
                        Ok((w, h, fmt)) => format!("{name}: {w}x{h} {fmt:?}"),
                        Err(_) => format!("{name}: inspection failed"),
                    };
                    context.send_progress(JobProgress {
                        completed_items: completed as u64,
                        total_items: request.inputs.len() as u64,
                        fraction: completed as f64 / request.inputs.len() as f64,
                        current_item: Some(description),
                    });
                    true
                },
            )
            .await
            .into_iter()
            .filter_map(Result::err)
            .collect();

        let duration_ms = started_at.elapsed().as_millis() as u64;
        let status = if context.is_cancelled() {
            if errors.is_empty() {
                errors.push(JobError::Cancelled);
            }
            JobStatus::Cancelled
        } else if errors.len() == request.inputs.len() && !request.inputs.is_empty() {
            JobStatus::Failed
        } else {
            JobStatus::Completed
        };

        JobResult {
            id: request.id,
            status,
            outputs: Vec::new(),
            errors,
            duration_ms,
            size_delta: None,
        }
    }
}

#[async_trait::async_trait]
impl Backend for ImageBackend {
    fn supports(&self, request: &JobRequest) -> bool {
        // Reject if any input is explicitly not an image file (e.g. PDF, media, archive)
        if !request.inputs.is_empty() {
            let all_inputs_are_images = request.inputs.iter().all(|p| is_image_path(p));
            if !all_inputs_are_images {
                return false;
            }
        }

        match (&request.operation, &request.options) {
            (OperationId::Convert, OperationOptions::Convert(opts)) => {
                is_supported_image_format(opts.format)
            }
            (OperationId::Compress, OperationOptions::Compress(_)) => true,
            (OperationId::Resize, OperationOptions::Resize(_)) => true,
            (OperationId::Crop, OperationOptions::Crop(_)) => true,
            (OperationId::Rotate, OperationOptions::Rotate(_)) => true,
            (OperationId::RemoveMetadata, OperationOptions::RemoveMetadata) => true,
            (OperationId::EditMetadata, OperationOptions::EditMetadata(_)) => {
                request.inputs.iter().all(|p| exif_file_type(p).is_some())
            }
            (OperationId::Inspect, OperationOptions::Inspect) => true,
            _ => false,
        }
    }

    async fn execute(&self, request: JobRequest, context: JobContext) -> JobResult {
        let started_at = Instant::now();
        let total_items = request.inputs.len() as u64;

        if total_items == 0 {
            return JobResult {
                id: request.id,
                status: JobStatus::Failed,
                outputs: Vec::new(),
                errors: vec![JobError::InvalidRequest {
                    message: "no input files specified".to_string(),
                }],
                duration_ms: started_at.elapsed().as_millis() as u64,
                size_delta: None,
            };
        }

        // Validate request against core options schema
        let validation_errs = validate_request(&request);
        if !validation_errs.is_empty() {
            let errors: Vec<JobError> = validation_errs
                .into_iter()
                .map(|e| JobError::InvalidRequest {
                    message: e.to_string(),
                })
                .collect();
            return JobResult {
                id: request.id,
                status: JobStatus::Failed,
                outputs: Vec::new(),
                errors,
                duration_ms: started_at.elapsed().as_millis() as u64,
                size_delta: None,
            };
        }

        context.send_progress(JobProgress::zero(total_items));

        if context.is_cancelled() {
            return JobResult {
                id: request.id,
                status: JobStatus::Cancelled,
                outputs: Vec::new(),
                errors: vec![JobError::Cancelled],
                duration_ms: started_at.elapsed().as_millis() as u64,
                size_delta: None,
            };
        }

        // Handle Inspect separately
        if matches!(request.operation, OperationId::Inspect) {
            return self.execute_inspect(request, context, started_at).await;
        }

        let mut outputs = Vec::new();
        let mut errors = Vec::new();

        let runner = self.runner.clone();
        let output = request.output.clone();
        let options = request.options;
        let operation = request.operation;
        let results = context
            .run_batch(
                &request.inputs,
                move |input, cancellation| {
                    process_single_image(
                        input,
                        operation,
                        &options,
                        &output,
                        runner.as_deref(),
                        cancellation,
                    )
                },
                |index, completed, result| {
                    context.report_batch_progress(&request.inputs, index, completed);
                    !(matches!(result, Err(JobError::OutputCollision { .. }))
                        && request.output.collision == CollisionPolicy::Fail)
                },
            )
            .await;
        for result in results {
            match result {
                Ok(path) => outputs.push(path),
                Err(error) => errors.push(error),
            }
        }

        let duration_ms = started_at.elapsed().as_millis() as u64;

        let status = if context.is_cancelled() {
            if errors.is_empty() {
                errors.push(JobError::Cancelled);
            }
            JobStatus::Cancelled
        } else if request.output.collision == CollisionPolicy::Skip {
            let has_hard_errors = errors
                .iter()
                .any(|e| !matches!(e, JobError::OutputCollision { .. }));
            if outputs.is_empty() && has_hard_errors {
                JobStatus::Failed
            } else {
                JobStatus::Completed
            }
        } else if outputs.is_empty() && !errors.is_empty() {
            JobStatus::Failed
        } else {
            JobStatus::Completed
        };
        let size_delta = if status == JobStatus::Cancelled {
            None
        } else {
            let sum_bytes = |paths: &[PathBuf]| {
                paths
                    .iter()
                    .filter_map(|path| fs::metadata(path).ok().map(|info| info.len()))
                    .sum::<u64>() as i64
            };
            Some(sum_bytes(&outputs) - sum_bytes(&request.inputs))
        };

        JobResult {
            id: request.id,
            status,
            outputs,
            errors,
            duration_ms,
            size_delta,
        }
    }
}

// ---------------------------------------------------------------------------
// Processing Pipeline
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageTarget {
    Raster(ImageFormat),
    Heic,
}

fn convert_format_to_image_target(format: ConvertFormat) -> Result<ImageTarget, JobError> {
    match format {
        ConvertFormat::Png => Ok(ImageTarget::Raster(ImageFormat::Png)),
        ConvertFormat::Jpeg => Ok(ImageTarget::Raster(ImageFormat::Jpeg)),
        ConvertFormat::WebP => Ok(ImageTarget::Raster(ImageFormat::WebP)),
        ConvertFormat::Heic => Ok(ImageTarget::Heic),
        ConvertFormat::Avif => Ok(ImageTarget::Raster(ImageFormat::Avif)),
        ConvertFormat::Tiff => Ok(ImageTarget::Raster(ImageFormat::Tiff)),
        ConvertFormat::Bmp => Ok(ImageTarget::Raster(ImageFormat::Bmp)),
        other => Err(JobError::UnsupportedOperation {
            operation: OperationId::Convert,
            path: PathBuf::from(format!("unsupported target format {other:?}")),
        }),
    }
}

/// Container types whose EXIF block can be rewritten without touching pixels.
/// WebP is excluded: the writer produced undecodable lossless WebP in tests.
fn exif_file_type(path: &Path) -> Option<little_exif::filetype::FileExtension> {
    use little_exif::filetype::FileExtension;
    match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "jpg" | "jpeg" => Some(FileExtension::JPEG),
        "png" => Some(FileExtension::PNG {
            as_zTXt_chunk: true,
        }),
        "tif" | "tiff" => Some(FileExtension::TIFF),
        _ => None,
    }
}

/// Current descriptive EXIF values, for prefilling the editor.
pub fn read_image_metadata(path: &Path) -> entropy_core::jobs::MetadataFields {
    use little_exif::exif_tag::ExifTag;
    let mut fields = entropy_core::jobs::MetadataFields::default();
    let Some(kind) = exif_file_type(path) else {
        return fields;
    };
    let Ok(bytes) = fs::read(path) else {
        return fields;
    };
    let Ok(metadata) = little_exif::metadata::Metadata::new_from_vec(&bytes, kind) else {
        return fields;
    };
    let text = |tag: ExifTag| {
        metadata.get_tag(&tag).find_map(|t| match t {
            ExifTag::ImageDescription(s)
            | ExifTag::Artist(s)
            | ExifTag::Copyright(s)
            | ExifTag::DateTimeOriginal(s) => Some(s.trim_end_matches('\0').to_owned()),
            _ => None,
        })
    };
    fields.description = text(ExifTag::ImageDescription(String::new()));
    fields.author = text(ExifTag::Artist(String::new()));
    fields.copyright = text(ExifTag::Copyright(String::new()));
    fields.date = text(ExifTag::DateTimeOriginal(String::new()));
    fields
}

/// Rewrite only the EXIF block: description (title falls back to it),
/// artist, copyright and original date. Pixel data is copied byte-for-byte.
fn edit_image_metadata(
    input: &Path,
    fields: &entropy_core::jobs::MetadataFields,
    output_spec: &OutputSpec,
    runner: Option<&ProcessRunner>,
    cancellation: &CancellationToken,
) -> Result<PathBuf, JobError> {
    use little_exif::exif_tag::ExifTag;
    let kind = exif_file_type(input).ok_or_else(|| JobError::UnsupportedOperation {
        operation: OperationId::EditMetadata,
        path: input.to_path_buf(),
    })?;
    let target = detect_input_target(input)?;
    let failed = |e: std::io::Error| JobError::EngineFailed {
        message: format!("metadata update failed: {e}"),
    };
    let mut bytes = fs::read(input).map_err(failed)?;
    let mut metadata = little_exif::metadata::Metadata::new_from_vec(&bytes, kind)
        .unwrap_or_else(|_| little_exif::metadata::Metadata::new());
    let description = fields.description.as_ref().or(fields.title.as_ref());
    let date = fields.date.as_ref().map(|d| {
        // EXIF dates are "YYYY:MM:DD HH:MM:SS"; accept "YYYY-MM-DD[ HH:MM[:SS]]".
        let d = d.trim().replace('-', ":").replace('T', " ");
        match d.len() {
            10 => format!("{d} 00:00:00"),
            16 => format!("{d}:00"),
            _ => d,
        }
    });
    for (value, tag) in [
        (description, ExifTag::ImageDescription(String::new())),
        (fields.author.as_ref(), ExifTag::Artist(String::new())),
        (fields.copyright.as_ref(), ExifTag::Copyright(String::new())),
        (date.as_ref(), ExifTag::DateTimeOriginal(String::new())),
    ] {
        let Some(value) = value else { continue };
        metadata.remove_tag(tag.clone());
        if !value.is_empty() {
            metadata.set_tag(match tag {
                ExifTag::ImageDescription(_) => ExifTag::ImageDescription(value.clone()),
                ExifTag::Artist(_) => ExifTag::Artist(value.clone()),
                ExifTag::Copyright(_) => ExifTag::Copyright(value.clone()),
                _ => ExifTag::DateTimeOriginal(value.clone()),
            });
        }
    }
    check_cancelled(cancellation)?;
    metadata.write_to_vec(&mut bytes, kind).map_err(failed)?;

    let dest = resolve_destination_path(input, output_spec, None)?;
    let mut tx = if paths_refer_to_same_file(&dest, input)
        && output_spec.collision == CollisionPolicy::AutoRename
    {
        OutputTransaction::new(&dest, CollisionPolicy::AutoRename)
    } else {
        OutputTransaction::new_with_source(&dest, input, output_spec.collision)
    }
    .map_err(JobError::from)?;
    fs::write(tx.staging_path(), &bytes).map_err(failed)?;
    let validator = ImageValidator {
        expected_target: target,
        runner,
        cancellation,
    };
    tx.commit_cancellable(&validator, cancellation)
        .map_err(JobError::from)
}

fn heif_recompression_quality(quality: u8) -> u8 {
    // HEVC/AV1 camera images already use efficient quantization. On libheif's
    // scale Light/Balanced/Strong use 60/53/43 instead of JPEG's 90/80/65.
    (u16::from(quality) * 2 / 3).max(1) as u8
}

fn process_single_image(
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

fn transform_jpeg(
    input: &Path,
    dest: &Path,
    options: &OperationOptions,
    runner: &ProcessRunner,
    cancellation: &CancellationToken,
) -> Result<bool, JobError> {
    check_cancelled(cancellation)?;
    let mut args = Vec::new();
    match options {
        OperationOptions::Rotate(rotate_opts) => {
            let angle_str = match rotate_opts.angle {
                RotateAngle::Cw90 => "90",
                RotateAngle::Rotate180 => "180",
                RotateAngle::Ccw90 => "270",
            };
            args.push(OsString::from("-copy"));
            args.push(OsString::from("all"));
            args.push(OsString::from("-perfect"));
            args.push(OsString::from("-rotate"));
            args.push(OsString::from(angle_str));
        }
        OperationOptions::Crop(crop_opts) => {
            let crop_arg = format!(
                "{}x{}+{}+{}",
                crop_opts.width, crop_opts.height, crop_opts.x, crop_opts.y
            );
            args.push(OsString::from("-copy"));
            args.push(OsString::from("all"));
            args.push(OsString::from("-crop"));
            args.push(OsString::from(crop_arg));
        }
        OperationOptions::RemoveMetadata => {
            args.push(OsString::from("-copy"));
            args.push(OsString::from("none"));
            // Dropping EXIF also drops orientation; bake it into the
            // coefficients losslessly so the displayed image is unchanged.
            let orientation = ImageReader::open(input)
                .and_then(|reader| reader.with_guessed_format())
                .map_err(|error| JobError::EngineFailed {
                    message: format!("image open: {error}"),
                })
                .and_then(|mut reader| {
                    reader.limits(image_limits());
                    let mut decoder =
                        reader
                            .into_decoder()
                            .map_err(|error| JobError::EngineFailed {
                                message: format!("image decoder: {error}"),
                            })?;
                    decoder
                        .orientation()
                        .map_err(|error| JobError::EngineFailed {
                            message: format!("image orientation: {error}"),
                        })
                })?;
            use image::metadata::Orientation;
            let transform: &[&str] = match orientation {
                Orientation::NoTransforms => &[],
                Orientation::Rotate90 => &["-rotate", "90"],
                Orientation::Rotate180 => &["-rotate", "180"],
                Orientation::Rotate270 => &["-rotate", "270"],
                Orientation::FlipHorizontal => &["-flip", "horizontal"],
                Orientation::FlipVertical => &["-flip", "vertical"],
                Orientation::Rotate90FlipH => &["-transpose"],
                Orientation::Rotate270FlipH => &["-transverse"],
            };
            if !transform.is_empty() {
                args.push(OsString::from("-perfect"));
                args.extend(transform.iter().map(OsString::from));
            }
        }
        OperationOptions::Compress(compress_opts) => {
            args.push(OsString::from("-copy"));
            args.push(OsString::from("all"));
            if matches!(compress_opts.mode, CompressionMode::Lossless) {
                args.push(OsString::from("-optimize"));
            }
        }
        _ => {
            args.push(OsString::from("-copy"));
            args.push(OsString::from("all"));
        }
    }

    args.push(OsString::from("-outfile"));
    args.push(dest.as_os_str().to_os_string());
    args.push(input.as_os_str().to_os_string());

    let perfect_rotate = args.iter().any(|arg| arg == "-perfect");
    let spec =
        ProcessSpec::new(EngineKind::Jpegtran, args).output_file_limit(MAX_ENCODED_IMAGE_BYTES);
    let result = runner.run_blocking(spec, cancellation.clone(), None);
    check_cancelled(cancellation)?;
    match result {
        Ok(_) => Ok(true),
        // -perfect fails only when edge blocks are partial iMCUs; the caller
        // then rotates decoded pixels so no edge pixel is dropped.
        Err(_) if perfect_rotate => Ok(false),
        Err(error) => Err(JobError::from(error)),
    }
}

struct WebpDecoder(*mut libwebp_sys::WebPAnimDecoder);

impl Drop for WebpDecoder {
    fn drop(&mut self) {
        unsafe { libwebp_sys::WebPAnimDecoderDelete(self.0) };
    }
}

struct WebpMux(*mut libwebp_sys::WebPMux);

impl Drop for WebpMux {
    fn drop(&mut self) {
        unsafe { libwebp_sys::WebPMuxDelete(self.0) };
    }
}

struct WebpPicture(libwebp_sys::WebPPicture);

impl Drop for WebpPicture {
    fn drop(&mut self) {
        unsafe { libwebp_sys::WebPPictureFree(&mut self.0) };
    }
}

struct WebpData(libwebp_sys::WebPData);

impl Drop for WebpData {
    fn drop(&mut self) {
        unsafe { libwebp_sys::WebPFree(self.0.bytes.cast_mut().cast()) };
    }
}

fn invalid_webp(message: &str) -> JobError {
    JobError::ValidationFailed {
        message: message.into(),
    }
}

struct WebpLayout<'a> {
    width: u32,
    height: u32,
    durations: Vec<i32>,
    animation: Option<libwebp_sys::WebPMuxAnimParams>,
    metadata: Vec<([u8; 4], &'a [u8])>,
}

fn webp_features(data: &[u8]) -> Result<(u32, u32), JobError> {
    let mut features = unsafe { std::mem::zeroed::<libwebp_sys::WebPBitstreamFeatures>() };
    // Header parsing only: unlike WebPAnimDecoderNew this allocates no canvas.
    if unsafe {
        libwebp_sys::WebPGetFeaturesInternal(
            data.as_ptr(),
            data.len(),
            &mut features,
            libwebp_sys::WEBP_DECODER_ABI_VERSION as i32,
        )
    } != libwebp_sys::VP8StatusCode::VP8_STATUS_OK
    {
        return Err(invalid_webp("invalid WebP bitstream header"));
    }
    let width = u32::try_from(features.width).map_err(|_| invalid_webp("invalid WebP width"))?;
    let height = u32::try_from(features.height).map_err(|_| invalid_webp("invalid WebP height"))?;
    checked_image_bytes(width, height, 4)?;
    Ok((width, height))
}

fn webp_layout(data: &[u8]) -> Result<WebpLayout<'_>, JobError> {
    if data.len() < 12
        || data.len() as u64 > MAX_ENCODED_IMAGE_BYTES
        || &data[..4] != b"RIFF"
        || &data[8..12] != b"WEBP"
        || u64::from(u32::from_le_bytes(data[4..8].try_into().unwrap())) + 8 != data.len() as u64
    {
        return Err(invalid_webp("invalid or oversized WebP container"));
    }
    let (width, height) = webp_features(data)?;
    let mut layout = WebpLayout {
        width,
        height,
        durations: Vec::new(),
        animation: None,
        metadata: Vec::new(),
    };
    let mut offset = 12usize;
    let mut chunks = 0;
    let mut total_duration = 0i32;
    while offset < data.len() {
        chunks += 1;
        if chunks > 65_536 || data.len() - offset < 8 {
            return Err(invalid_webp("WebP chunk count/header exceeds bounds"));
        }
        let id: [u8; 4] = data[offset..offset + 4].try_into().unwrap();
        let size = u32::from_le_bytes(data[offset + 4..offset + 8].try_into().unwrap()) as usize;
        let start = offset + 8;
        let end = start
            .checked_add(size)
            .filter(|end| *end <= data.len())
            .ok_or_else(|| invalid_webp("truncated WebP chunk"))?;
        let chunk = &data[start..end];
        match &id {
            b"ANIM" => {
                if chunk.len() != 6 || layout.animation.is_some() {
                    return Err(invalid_webp(
                        "invalid or duplicate WebP animation parameters",
                    ));
                }
                layout.animation = Some(libwebp_sys::WebPMuxAnimParams {
                    bgcolor: u32::from_le_bytes(chunk[..4].try_into().unwrap()),
                    loop_count: i32::from(u16::from_le_bytes(chunk[4..6].try_into().unwrap())),
                });
            }
            b"ANMF" => {
                if chunk.len() < 16
                    || layout.animation.is_none()
                    || layout.durations.len() == 10_000
                {
                    return Err(invalid_webp("invalid WebP animation frame/count"));
                }
                let uint24 = |bytes: &[u8]| u32::from_le_bytes([bytes[0], bytes[1], bytes[2], 0]);
                let x = uint24(&chunk[..3]) * 2;
                let y = uint24(&chunk[3..6]) * 2;
                let w = uint24(&chunk[6..9]) + 1;
                let h = uint24(&chunk[9..12]) + 1;
                if x.checked_add(w).is_none_or(|end| end > width)
                    || y.checked_add(h).is_none_or(|end| end > height)
                    || webp_features(&chunk[16..])? != (w, h)
                {
                    return Err(invalid_webp(
                        "WebP frame exceeds canvas or bitstream dimensions",
                    ));
                }
                let duration = uint24(&chunk[12..15]) as i32;
                total_duration = total_duration
                    .checked_add(duration)
                    .ok_or_else(|| invalid_webp("WebP duration exceeds timestamp bounds"))?;
                layout.durations.push(duration);
                let frames = layout.durations.len() as u64;
                if u64::from(width) * u64::from(height) * frames > MAX_DECODED_PIXELS
                    || checked_image_bytes(width, height, 4)? * frames > MAX_ALLOC_BYTES
                {
                    return Err(invalid_webp(
                        "WebP aggregate decoded frames exceed safety bounds",
                    ));
                }
            }
            b"ICCP" | b"EXIF" | b"XMP " => {
                if layout.metadata.iter().any(|(existing, _)| existing == &id) {
                    return Err(invalid_webp("duplicate WebP metadata chunk"));
                }
                layout.metadata.push((id, chunk));
            }
            _ => {}
        }
        offset = end
            .checked_add(size & 1)
            .filter(|end| *end <= data.len())
            .ok_or_else(|| invalid_webp("missing WebP chunk padding"))?;
    }
    if layout.animation.is_some() != !layout.durations.is_empty() {
        return Err(invalid_webp("WebP animation parameters/frame mismatch"));
    }
    Ok(layout)
}

struct WebpWriter<'a> {
    bytes: Vec<u8>,
    limit: usize,
    cancellation: &'a CancellationToken,
}

// libwebp calls these synchronously while WebpWriter and the token are alive.
// No callback may unwind through C; allocation failure is returned to the codec.
unsafe extern "C" fn write_webp_bytes(
    data: *const u8,
    size: usize,
    picture: *const libwebp_sys::WebPPicture,
) -> i32 {
    let writer = unsafe { &mut *((*picture).custom_ptr.cast::<WebpWriter<'_>>()) };
    if writer.cancellation.is_cancelled()
        || writer
            .bytes
            .len()
            .checked_add(size)
            .is_none_or(|end| end > writer.limit)
        || writer.bytes.try_reserve(size).is_err()
    {
        return 0;
    }
    if size != 0 {
        writer
            .bytes
            .extend_from_slice(unsafe { std::slice::from_raw_parts(data, size) });
    }
    1
}

unsafe extern "C" fn webp_progress(_percent: i32, picture: *const libwebp_sys::WebPPicture) -> i32 {
    let token = unsafe { &*((*picture).user_data.cast::<CancellationToken>()) };
    i32::from(!token.is_cancelled())
}

fn encode_webp_frame(
    rgba: *const u8,
    width: u32,
    height: u32,
    quality: Option<u8>,
    limit: usize,
    cancellation: &CancellationToken,
) -> Result<Vec<u8>, JobError> {
    check_cancelled(cancellation)?;
    checked_image_bytes(width, height, 4)?;
    let mut config = unsafe { std::mem::zeroed::<libwebp_sys::WebPConfig>() };
    if unsafe {
        libwebp_sys::WebPConfigInitInternal(
            &mut config,
            libwebp_sys::WebPPreset::WEBP_PRESET_DEFAULT,
            f32::from(quality.unwrap_or(75)),
            libwebp_sys::WEBP_ENCODER_ABI_VERSION as i32,
        )
    } == 0
    {
        return Err(invalid_webp("WebP encoder ABI initialization failed"));
    }
    config.lossless = i32::from(quality.is_none());
    // Do not discard RGB under fully transparent pixels, even in lossless mode.
    config.exact = 1;
    config.alpha_quality = 100;
    if unsafe { libwebp_sys::WebPValidateConfig(&config) } == 0 {
        return Err(invalid_webp("invalid WebP encoding quality/configuration"));
    }
    let mut pic = unsafe { std::mem::zeroed::<libwebp_sys::WebPPicture>() };
    if unsafe {
        libwebp_sys::WebPPictureInitInternal(&mut pic, libwebp_sys::WEBP_ENCODER_ABI_VERSION as i32)
    } == 0
    {
        return Err(invalid_webp("WebP picture ABI initialization failed"));
    }
    let mut pic = WebpPicture(pic);
    pic.0.width = width as i32;
    pic.0.height = height as i32;
    // Import directly to ARGB: the default YUV420 import destroys lossless RGB.
    pic.0.use_argb = 1;
    let mut writer = WebpWriter {
        bytes: Vec::new(),
        limit,
        cancellation,
    };
    pic.0.writer = Some(write_webp_bytes);
    pic.0.custom_ptr = std::ptr::from_mut(&mut writer).cast();
    pic.0.progress_hook = Some(webp_progress);
    pic.0.user_data = std::ptr::from_ref(cancellation).cast_mut().cast();
    if unsafe { libwebp_sys::WebPPictureImportRGBA(&mut pic.0, rgba, width as i32 * 4) } == 0 {
        return Err(invalid_webp("failed to import WebP RGBA pixels"));
    }
    let encoded = unsafe { libwebp_sys::WebPEncode(&config, &mut pic.0) };
    check_cancelled(cancellation)?;
    if encoded == 0 {
        return Err(JobError::EngineFailed {
            message: format!("WebP frame encoding failed: {:?}", pic.0.error_code),
        });
    }
    Ok(writer.bytes)
}

fn mux_ok(result: libwebp_sys::WebPMuxError) -> Result<(), JobError> {
    if result == libwebp_sys::WebPMuxError::WEBP_MUX_OK {
        Ok(())
    } else {
        Err(JobError::EngineFailed {
            message: format!("WebP mux failed: {result:?}"),
        })
    }
}

fn recompress_webp(
    input: &Path,
    dest: &Path,
    quality: Option<u8>,
    strip_metadata: bool,
    cancellation: &CancellationToken,
) -> Result<(), JobError> {
    check_cancelled(cancellation)?;
    // Bound the read itself, not only a metadata check before a racing fs::read.
    let mut data = Vec::new();
    fs::File::open(input)
        .and_then(|file| {
            file.take(MAX_ENCODED_IMAGE_BYTES + 1)
                .read_to_end(&mut data)
        })
        .map_err(|error| JobError::EngineFailed {
            message: error.to_string(),
        })?;
    let layout = webp_layout(&data)?;
    check_cancelled(cancellation)?;
    let source = libwebp_sys::WebPData {
        bytes: data.as_ptr(),
        size: data.len(),
    };
    let mut options = unsafe { std::mem::zeroed::<libwebp_sys::WebPAnimDecoderOptions>() };
    if unsafe {
        libwebp_sys::WebPAnimDecoderOptionsInitInternal(
            &mut options,
            libwebp_sys::WEBP_DEMUX_ABI_VERSION as i32,
        )
    } == 0
    {
        return Err(invalid_webp("WebP decoder ABI initialization failed"));
    }
    options.color_mode = libwebp_sys::WEBP_CSP_MODE::MODE_RGBA;
    let decoder = unsafe {
        libwebp_sys::WebPAnimDecoderNewInternal(
            &source,
            &options,
            libwebp_sys::WEBP_DEMUX_ABI_VERSION as i32,
        )
    };
    if decoder.is_null() {
        return Err(invalid_webp("failed to create WebP animation decoder"));
    }
    let decoder = WebpDecoder(decoder);
    let mut info = unsafe { std::mem::zeroed::<libwebp_sys::WebPAnimInfo>() };
    let frame_count = layout.durations.len().max(1);
    if unsafe { libwebp_sys::WebPAnimDecoderGetInfo(decoder.0, &mut info) } == 0
        || (info.canvas_width, info.canvas_height) != (layout.width, layout.height)
        || info.frame_count as usize != frame_count
    {
        return Err(invalid_webp(
            "WebP decoded canvas/frame count differs from preflight",
        ));
    }
    let mux = unsafe { libwebp_sys::WebPNewInternal(libwebp_sys::WEBP_MUX_ABI_VERSION as i32) };
    if mux.is_null() {
        return Err(invalid_webp("failed to allocate WebP mux"));
    }
    let mux = WebpMux(mux);
    mux_ok(unsafe {
        libwebp_sys::WebPMuxSetCanvasSize(mux.0, layout.width as i32, layout.height as i32)
    })?;
    if let Some(animation) = &layout.animation {
        mux_ok(unsafe { libwebp_sys::WebPMuxSetAnimationParams(mux.0, animation) })?;
    }
    let mut encoded_bytes = 0usize;
    if !strip_metadata {
        for (id, chunk) in &layout.metadata {
            let chunk_data = libwebp_sys::WebPData {
                bytes: chunk.as_ptr(),
                size: chunk.len(),
            };
            mux_ok(unsafe {
                libwebp_sys::WebPMuxSetChunk(mux.0, id.as_ptr().cast(), &chunk_data, 1)
            })?;
            encoded_bytes += chunk.len();
        }
    }
    let mut previous_end = 0i32;
    for frame in 0..frame_count {
        check_cancelled(cancellation)?;
        let mut rgba = std::ptr::null_mut();
        let mut end = 0;
        if unsafe { libwebp_sys::WebPAnimDecoderHasMoreFrames(decoder.0) } == 0
            || unsafe { libwebp_sys::WebPAnimDecoderGetNext(decoder.0, &mut rgba, &mut end) } == 0
            || rgba.is_null()
        {
            return Err(invalid_webp("WebP source frame decoding failed"));
        }
        if let Some(duration) = layout.durations.get(frame)
            && end.checked_sub(previous_end) != Some(*duration)
        {
            return Err(invalid_webp(
                "WebP decoded frame timing differs from source",
            ));
        }
        // Reserve container overhead before encoding, and bound every write.
        encoded_bytes = encoded_bytes
            .checked_add(32)
            .filter(|bytes| *bytes <= MAX_ENCODED_IMAGE_BYTES as usize - 64)
            .ok_or_else(|| invalid_webp("WebP encoded animation exceeds size limit"))?;
        let encoded = encode_webp_frame(
            rgba,
            layout.width,
            layout.height,
            quality,
            MAX_ENCODED_IMAGE_BYTES as usize - 64 - encoded_bytes,
            cancellation,
        )?;
        encoded_bytes += encoded.len();
        let bitstream = libwebp_sys::WebPData {
            bytes: encoded.as_ptr(),
            size: encoded.len(),
        };
        if layout.animation.is_some() {
            // Mux full composited frames explicitly. WebPAnimEncoder may merge
            // identical frames or drop zero-duration frames; that is not an
            // exact sequence-preserving recompression. Duration is end-start,
            // with the first frame starting at zero and the actual final end.
            let frame_info = libwebp_sys::WebPMuxFrameInfo {
                bitstream,
                x_offset: 0,
                y_offset: 0,
                duration: end - previous_end,
                id: libwebp_sys::WebPChunkId::WEBP_CHUNK_ANMF,
                dispose_method: libwebp_sys::WebPMuxAnimDispose::WEBP_MUX_DISPOSE_NONE,
                blend_method: libwebp_sys::WebPMuxAnimBlend::WEBP_MUX_NO_BLEND,
                pad: [0],
            };
            mux_ok(unsafe { libwebp_sys::WebPMuxPushFrame(mux.0, &frame_info, 1) })?;
        } else {
            mux_ok(unsafe { libwebp_sys::WebPMuxSetImage(mux.0, &bitstream, 1) })?;
        }
        previous_end = end;
    }
    if unsafe { libwebp_sys::WebPAnimDecoderHasMoreFrames(decoder.0) } != 0 {
        return Err(invalid_webp(
            "WebP decoder produced unexpected extra frames",
        ));
    }
    check_cancelled(cancellation)?;
    let mut assembled = WebpData(libwebp_sys::WebPData {
        bytes: std::ptr::null(),
        size: 0,
    });
    mux_ok(unsafe { libwebp_sys::WebPMuxAssemble(mux.0, &mut assembled.0) })?;
    if assembled.0.bytes.is_null()
        || assembled.0.size == 0
        || assembled.0.size as u64 > MAX_ENCODED_IMAGE_BYTES
    {
        return Err(invalid_webp("invalid WebP mux output size"));
    }
    check_cancelled(cancellation)?;
    let bytes = unsafe { std::slice::from_raw_parts(assembled.0.bytes, assembled.0.size) };
    fs::write(dest, bytes).map_err(|error| JobError::EngineFailed {
        message: format!("failed to write recompressed WebP: {error}"),
    })?;
    check_cancelled(cancellation)
}

// ---------------------------------------------------------------------------
// Image Inspection
// ---------------------------------------------------------------------------

fn inspect_single_image(
    path: &Path,
    runner: Option<&ProcessRunner>,
    cancellation: &CancellationToken,
) -> Result<(u32, u32, String), JobError> {
    let img = load_image_with_limits(path, runner, cancellation)?;
    let format = if is_svg_file(path) {
        "SVG".into()
    } else {
        format!("{:?}", detect_input_target(path)?)
    };
    Ok((img.width(), img.height(), format))
}

// ---------------------------------------------------------------------------
// Image Decoded-Pixel Defense & Loading
// ---------------------------------------------------------------------------

fn is_svg_file(path: &Path) -> bool {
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

fn is_heic_file(path: &Path) -> bool {
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        let ext_lower = ext.to_ascii_lowercase();
        if ext_lower == "heic" || ext_lower == "heif" {
            return true;
        }
    }
    if let Ok(mut f) = fs::File::open(path) {
        let mut buf = [0u8; 16];
        if let Ok(n) = f.read(&mut buf)
            && n >= 12
            && &buf[4..8] == b"ftyp"
        {
            return matches!(
                &buf[8..12],
                b"heic" | b"heix" | b"heim" | b"heis" | b"mif1" | b"msf1" | b"heif"
            );
        }
    }
    false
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

fn checked_decoder<R: std::io::BufRead + Seek + 'static>(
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

fn check_decoder_dimensions(decoder: &impl ImageDecoder) -> Result<(), JobError> {
    let (width, height) = decoder.dimensions();
    checked_image_bytes(
        width,
        height,
        u64::from(decoder.color_type().bytes_per_pixel()).max(4),
    )?;
    Ok(())
}

fn load_svg_image(path: &Path) -> Result<DynamicImage, JobError> {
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
    let tree =
        resvg::usvg::Tree::from_data(&bytes, &options).map_err(|error| JobError::EngineFailed {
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

// ---------------------------------------------------------------------------
// Image Transformations
// ---------------------------------------------------------------------------

fn compute_resize_dimensions(
    orig_w: u32,
    orig_h: u32,
    opts: &ResizeOptions,
) -> Result<(u32, u32), JobError> {
    if opts.width.is_none() && opts.height.is_none() {
        return Err(JobError::ValidationFailed {
            message: "at least one dimension (width or height) must be specified for resize"
                .to_string(),
        });
    }

    if let Some(w) = opts.width {
        if w == 0 {
            return Err(JobError::ValidationFailed {
                message: "target width must be greater than zero".to_string(),
            });
        }
        if w > MAX_IMAGE_DIMENSION {
            return Err(JobError::ValidationFailed {
                message: format!("target width {w} exceeds maximum limit {MAX_IMAGE_DIMENSION}"),
            });
        }
    }

    if let Some(h) = opts.height {
        if h == 0 {
            return Err(JobError::ValidationFailed {
                message: "target height must be greater than zero".to_string(),
            });
        }
        if h > MAX_IMAGE_DIMENSION {
            return Err(JobError::ValidationFailed {
                message: format!("target height {h} exceeds maximum limit {MAX_IMAGE_DIMENSION}"),
            });
        }
    }

    let (target_w, target_h) = match (opts.width, opts.height, opts.maintain_aspect) {
        (Some(w), Some(h), false) => (w, h),
        (Some(w), Some(h), true) => {
            let scale_w = w as f64 / orig_w as f64;
            let scale_h = h as f64 / orig_h as f64;
            let scale = scale_w.min(scale_h);
            let tw = ((orig_w as f64 * scale).round() as u32).max(1);
            let th = ((orig_h as f64 * scale).round() as u32).max(1);
            (tw, th)
        }
        (Some(w), None, true) => {
            let scale = w as f64 / orig_w as f64;
            let th = ((orig_h as f64 * scale).round() as u32).max(1);
            (w, th)
        }
        (Some(w), None, false) => (w, orig_h),
        (None, Some(h), true) => {
            let scale = h as f64 / orig_h as f64;
            let tw = ((orig_w as f64 * scale).round() as u32).max(1);
            (tw, h)
        }
        (None, Some(h), false) => (orig_w, h),
        (None, None, _) => unreachable!(),
    };

    checked_image_bytes(target_w, target_h, 4)?;

    Ok((target_w, target_h))
}

type DynamicImageBuilder = fn(u32, u32, Vec<u8>) -> Option<DynamicImage>;
type ResizeSourceBuffer<'a> = (PixelType, Cow<'a, [u8]>, DynamicImageBuilder);

fn resize_image(
    src: &DynamicImage,
    target_w: u32,
    target_h: u32,
) -> Result<DynamicImage, JobError> {
    checked_image_bytes(
        target_w,
        target_h,
        u64::from(src.color().bytes_per_pixel()).max(4),
    )?;
    if src.width() == target_w && src.height() == target_h {
        return Ok(src.clone());
    }

    let (pixel_type, src_bytes, make_dynamic): ResizeSourceBuffer<'_> = match src {
        DynamicImage::ImageRgba8(img) => {
            (PixelType::U8x4, Cow::Borrowed(img.as_raw()), |w, h, raw| {
                RgbaImage::from_raw(w, h, raw).map(DynamicImage::ImageRgba8)
            })
        }
        DynamicImage::ImageRgb8(img) => {
            (PixelType::U8x3, Cow::Borrowed(img.as_raw()), |w, h, raw| {
                RgbImage::from_raw(w, h, raw).map(DynamicImage::ImageRgb8)
            })
        }
        DynamicImage::ImageLuma8(img) => {
            (PixelType::U8, Cow::Borrowed(img.as_raw()), |w, h, raw| {
                GrayImage::from_raw(w, h, raw).map(DynamicImage::ImageLuma8)
            })
        }
        DynamicImage::ImageLumaA8(img) => {
            (PixelType::U8x2, Cow::Borrowed(img.as_raw()), |w, h, raw| {
                GrayAlphaImage::from_raw(w, h, raw).map(DynamicImage::ImageLumaA8)
            })
        }
        _ => {
            let rgba = src.to_rgba8();
            (PixelType::U8x4, Cow::Owned(rgba.into_raw()), |w, h, raw| {
                RgbaImage::from_raw(w, h, raw).map(DynamicImage::ImageRgba8)
            })
        }
    };

    let src_ref =
        ImageRef::new(src.width(), src.height(), &src_bytes, pixel_type).map_err(|e| {
            JobError::EngineFailed {
                message: format!("failed to create source image buffer: {e:?}"),
            }
        })?;

    let mut dst = Image::new(target_w, target_h, pixel_type);

    let mut resizer = Resizer::new();
    resizer
        .resize(&src_ref, &mut dst, None)
        .map_err(|e| JobError::EngineFailed {
            message: format!("image resize failed: {e}"),
        })?;

    let dst_raw = dst.into_vec();
    make_dynamic(target_w, target_h, dst_raw).ok_or_else(|| JobError::EngineFailed {
        message: "failed to construct destination dynamic image from buffer".to_string(),
    })
}

fn apply_crop(img: &DynamicImage, opts: &CropOptions) -> Result<DynamicImage, JobError> {
    if opts.width == 0 || opts.height == 0 {
        return Err(JobError::ValidationFailed {
            message: "crop width and height must be greater than zero".to_string(),
        });
    }

    let end_x = opts
        .x
        .checked_add(opts.width)
        .ok_or_else(|| JobError::ValidationFailed {
            message: "crop x + width overflowed u32".to_string(),
        })?;
    let end_y = opts
        .y
        .checked_add(opts.height)
        .ok_or_else(|| JobError::ValidationFailed {
            message: "crop y + height overflowed u32".to_string(),
        })?;

    if end_x > img.width() || end_y > img.height() {
        return Err(JobError::ValidationFailed {
            message: format!(
                "crop region (x={}, y={}, w={}, h={}) extends beyond image dimensions ({}x{})",
                opts.x,
                opts.y,
                opts.width,
                opts.height,
                img.width(),
                img.height()
            ),
        });
    }

    Ok(img.crop_imm(opts.x, opts.y, opts.width, opts.height))
}

fn apply_rotate(img: &DynamicImage, opts: &RotateOptions) -> DynamicImage {
    match opts.angle {
        RotateAngle::Cw90 => img.rotate90(),
        RotateAngle::Rotate180 => img.rotate180(),
        RotateAngle::Ccw90 => img.rotate270(),
    }
}

// ---------------------------------------------------------------------------
// Image Encoding & Staging Output
// ---------------------------------------------------------------------------

#[derive(Default)]
pub(crate) struct JpegMetadata {
    icc: Option<Vec<u8>>,
    exif: Option<Vec<u8>>,
}

pub(crate) fn decode_jpeg_with_metadata<R: std::io::BufRead + Seek>(
    source: R,
) -> Result<(DynamicImage, JpegMetadata), JobError> {
    use image::metadata::Orientation;

    let mut decoder = image::codecs::jpeg::JpegDecoder::new(source).map_err(jpeg_error)?;
    decoder.set_limits(image_limits()).map_err(jpeg_error)?;
    check_decoder_dimensions(&decoder)?;
    let icc = decoder.icc_profile().map_err(jpeg_error)?;
    let mut exif = decoder.exif_metadata().map_err(jpeg_error)?;
    let mut orientation = Orientation::NoTransforms;
    if let Some(exif) = &mut exif {
        orientation = Orientation::remove_from_exif_chunk(exif).unwrap_or(orientation);
        drop_exif_thumbnail(exif);
    }
    let mut img = DynamicImage::from_decoder(decoder).map_err(jpeg_error)?;
    img.apply_orientation(orientation);
    Ok((img, JpegMetadata { icc, exif }))
}

fn drop_exif_thumbnail(exif: &mut Vec<u8>) {
    // IFD0's next-IFD link points to the thumbnail. Edit the bounded APP1
    // payload in place: reserializing EXIF can invalidate opaque MakerNotes,
    // and little_exif allocates against untrusted length fields when decoding.
    fn detach(exif: &mut Vec<u8>) -> Option<()> {
        let little_endian = match exif.get(..4)? {
            b"II\x2a\x00" => true,
            b"MM\x00\x2a" => false,
            _ => return None,
        };
        let short = |bytes: &[u8]| {
            let array = [bytes[0], bytes[1]];
            if little_endian {
                u16::from_le_bytes(array)
            } else {
                u16::from_be_bytes(array)
            }
        };
        let long = |bytes: &[u8]| {
            let array = [bytes[0], bytes[1], bytes[2], bytes[3]];
            if little_endian {
                u32::from_le_bytes(array)
            } else {
                u32::from_be_bytes(array)
            }
        };
        let entries = |data: &[u8], offset: usize| {
            let count = short(data.get(offset..)?.get(..2)?) as usize;
            let start = offset + 2;
            data.get(start..start + 12 * count)?;
            Some(start..start + 12 * count)
        };
        let next = entries(exif, long(exif.get(4..8)?) as usize)?.end;
        let link = exif.get_mut(next..)?.get_mut(..4)?;
        let thumbnail = long(link) as usize;
        link.fill(0);
        if thumbnail < next + 4 {
            return None;
        }
        let ifd = entries(exif, thumbnail)?;
        let (mut offset, mut length) = (None, None);
        for tag in exif[ifd.clone()].as_chunks::<12>().0 {
            if short(&tag[2..4]) == 4 && long(&tag[4..8]) == 1 {
                match short(tag) {
                    0x0201 => offset = Some(long(&tag[8..12]) as usize),
                    0x0202 => length = Some(long(&tag[8..12]) as usize),
                    _ => {}
                }
            }
        }
        // Remove the JPEG thumbnail bytes too, not just their reference.
        let start = offset?;
        let len = length?;
        if start >= ifd.end + 4 && exif.get(start..)?.get(..len)?.starts_with(b"\xff\xd8") {
            if start + len == exif.len() {
                exif.truncate(start);
            } else {
                exif[start..start + len].fill(0);
            }
        }
        Some(())
    }
    detach(exif);
}

fn jpeg_error(error: impl std::fmt::Display) -> JobError {
    JobError::EngineFailed {
        message: format!("JPEG processing failed: {error}"),
    }
}

pub(crate) fn encode_jpeg(
    writer: impl Write,
    img: &DynamicImage,
    quality: u8,
    metadata: JpegMetadata,
) -> Result<(), JobError> {
    let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(writer, quality);
    if let Some(icc) = metadata.icc {
        encoder.set_icc_profile(icc).map_err(jpeg_error)?;
    }
    if let Some(exif) = metadata.exif {
        encoder.set_exif_metadata(exif).map_err(jpeg_error)?;
    }
    match img.color() {
        image::ColorType::L8 | image::ColorType::Rgb8 => encoder
            .encode(
                img.as_bytes(),
                img.width(),
                img.height(),
                img.color().into(),
            )
            .map_err(jpeg_error),
        _ => img.write_with_encoder(encoder).map_err(jpeg_error),
    }
}

fn recompress_tiff(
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

fn write_image_to_staging(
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

/// Lossless PNG optimization. `compress` spends more effort and drops
/// rendering-irrelevant chunks (colour-relevant chunks such as ICC are kept).
fn optimize_png_data(data: &[u8], strip_metadata: bool) -> Result<Vec<u8>, JobError> {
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

// ---------------------------------------------------------------------------
// Path & Format Resolution Helpers
// ---------------------------------------------------------------------------

fn split_stem_and_ext(file_name: &str) -> (&str, Option<&str>) {
    match file_name.rfind('.') {
        Some(idx) if idx > 0 => (&file_name[..idx], Some(&file_name[idx + 1..])),
        _ => (file_name, None),
    }
}

fn resolve_destination_path(
    input: &Path,
    output_spec: &OutputSpec,
    new_extension: Option<&str>,
) -> Result<PathBuf, JobError> {
    let parent = match &output_spec.location {
        OutputLocation::SameDirectory => input
            .parent()
            .ok_or_else(|| JobError::InvalidRequest {
                message: format!("input path has no parent directory: {}", input.display()),
            })?
            .to_path_buf(),
        OutputLocation::Directory(dir) => dir.clone(),
    };

    let orig_file_name =
        input
            .file_name()
            .and_then(|f| f.to_str())
            .ok_or_else(|| JobError::InvalidRequest {
                message: format!("invalid input filename: {}", input.display()),
            })?;

    let (stem, orig_ext) = split_stem_and_ext(orig_file_name);
    let new_stem = format!(
        "{}{}{}",
        output_spec.naming.prefix, stem, output_spec.naming.suffix
    );

    let ext = if output_spec.naming.use_new_extension {
        new_extension.or(orig_ext)
    } else {
        orig_ext.or(new_extension)
    };

    let filename = match ext {
        Some(e) if !e.is_empty() => format!("{}.{}", new_stem, e),
        _ => new_stem,
    };

    Ok(parent.join(filename))
}

fn paths_refer_to_same_file(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}

fn is_supported_image_format(format: ConvertFormat) -> bool {
    matches!(
        format,
        ConvertFormat::Png
            | ConvertFormat::Jpeg
            | ConvertFormat::WebP
            | ConvertFormat::Heic
            | ConvertFormat::Avif
            | ConvertFormat::Tiff
            | ConvertFormat::Bmp
    )
}

fn is_image_path(path: &Path) -> bool {
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        let ext_lower = ext.to_ascii_lowercase();
        if matches!(
            ext_lower.as_str(),
            "png"
                | "jpg"
                | "jpeg"
                | "webp"
                | "avif"
                | "tiff"
                | "tif"
                | "bmp"
                | "heic"
                | "heif"
                | "svg"
        ) {
            return true;
        }
        if matches!(
            ext_lower.as_str(),
            "pdf"
                | "mp4"
                | "mov"
                | "qt"
                | "mkv"
                | "webm"
                | "avi"
                | "wmv"
                | "mp3"
                | "flac"
                | "ogg"
                | "wav"
                | "opus"
                | "aac"
                | "zip"
                | "tar"
                | "gz"
        ) {
            return false;
        }
    }

    if path.exists()
        && let Ok(det) = detect_file(path)
    {
        return det.kind == FileKind::Image;
    }

    false
}

fn convert_format_extension(format: ConvertFormat) -> &'static str {
    match format {
        ConvertFormat::Png => "png",
        ConvertFormat::Jpeg => "jpg",
        ConvertFormat::WebP => "webp",
        ConvertFormat::Heic => "heic",
        ConvertFormat::Avif => "avif",
        ConvertFormat::Tiff => "tiff",
        ConvertFormat::Bmp => "bmp",
        _ => "bin",
    }
}

fn detect_input_target(path: &Path) -> Result<ImageTarget, JobError> {
    if is_heic_file(path) {
        return Ok(ImageTarget::Heic);
    }
    detect_input_format(path).map(ImageTarget::Raster)
}

fn image_target_extension(target: ImageTarget) -> &'static str {
    match target {
        ImageTarget::Heic => "heic",
        ImageTarget::Raster(format) => image_format_extension(format),
    }
}

fn detect_input_format(path: &Path) -> Result<ImageFormat, JobError> {
    if let Ok(reader) = ImageReader::open(path)
        && let Ok(guessed) = reader.with_guessed_format()
        && let Some(fmt) = guessed.format()
    {
        return Ok(fmt);
    }

    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        match ext.to_ascii_lowercase().as_str() {
            "png" => return Ok(ImageFormat::Png),
            "jpg" | "jpeg" => return Ok(ImageFormat::Jpeg),
            "webp" => return Ok(ImageFormat::WebP),
            "avif" => return Ok(ImageFormat::Avif),
            "tif" | "tiff" => return Ok(ImageFormat::Tiff),
            "bmp" => return Ok(ImageFormat::Bmp),
            _ => {}
        }
    }

    Err(JobError::EngineFailed {
        message: format!("unable to determine image format for {}", path.display()),
    })
}

fn image_format_extension(format: ImageFormat) -> &'static str {
    match format {
        ImageFormat::Png => "png",
        ImageFormat::Jpeg => "jpg",
        ImageFormat::WebP => "webp",
        ImageFormat::Avif => "avif",
        ImageFormat::Tiff => "tiff",
        ImageFormat::Bmp => "bmp",
        _ => "bin",
    }
}

// ---------------------------------------------------------------------------
// Image Validator (Reopen Staged Output)
// ---------------------------------------------------------------------------

struct ImageValidator<'a> {
    expected_target: ImageTarget,
    runner: Option<&'a ProcessRunner>,
    cancellation: &'a CancellationToken,
}

impl OutputValidator for ImageValidator<'_> {
    fn validate(&self, staged_path: &Path) -> Result<(), EngineError> {
        let validate = || -> Result<(), JobError> {
            check_cancelled(self.cancellation)?;
            if detect_input_target(staged_path)? != self.expected_target {
                return Err(JobError::ValidationFailed {
                    message: "staged raster format mismatch".into(),
                });
            }
            let img = load_image_with_limits(staged_path, self.runner, self.cancellation)?;
            checked_image_bytes(
                img.width(),
                img.height(),
                u64::from(img.color().bytes_per_pixel()).max(4),
            )?;
            check_cancelled(self.cancellation)
        };
        validate().map_err(|error| match error {
            JobError::Cancelled => EngineError::ProcessCancelled,
            error => EngineError::ValidationFailed {
                message: format!("{error:?}"),
            },
        })
    }
}

// ---------------------------------------------------------------------------
// Unit & Integration Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use entropy_core::jobs::{ConvertOptions, JobId, OutputNaming};
    use tempfile::tempdir;
    use tokio_util::sync::CancellationToken;

    fn make_test_context() -> (JobContext, tokio::sync::mpsc::Receiver<JobProgress>) {
        let (tx, rx) = tokio::sync::mpsc::channel(64);
        (JobContext::new(CancellationToken::new(), tx), rx)
    }

    fn create_test_image(
        dir: &Path,
        name: &str,
        format: ImageFormat,
        width: u32,
        height: u32,
    ) -> PathBuf {
        let path = dir.join(name);
        let mut img = RgbaImage::new(width, height);
        for (x, y, pixel) in img.enumerate_pixels_mut() {
            let r = ((x * 255) / width.max(1)) as u8;
            let g = ((y * 255) / height.max(1)) as u8;
            let b = 128u8;
            *pixel = image::Rgba([r, g, b, 255]);
        }
        let dyn_img = DynamicImage::ImageRgba8(img);
        let file = fs::File::create(&path).unwrap();
        let mut writer = BufWriter::new(file);
        dyn_img.write_to(&mut writer, format).unwrap();
        writer.flush().unwrap();
        path
    }

    fn create_metadata_jpeg(path: &Path) -> (Vec<u8>, Vec<u8>) {
        use little_exif::{exif_tag::ExifTag, ifd::ExifTagGroup, metadata::Metadata};
        let image = RgbImage::from_fn(192, 128, |x, y| {
            let seed = (x + 192 * y).wrapping_mul(0x9e3779b9);
            image::Rgb([(seed >> 9) as u8, (seed >> 17) as u8, (seed >> 24) as u8])
        });
        let mut thumbnail = Vec::new();
        encode_jpeg(
            &mut thumbnail,
            &RgbImage::from_pixel(8, 8, image::Rgb([180, 99, 23])).into(),
            85,
            JpegMetadata::default(),
        )
        .unwrap();
        let mut metadata = Metadata::new();
        metadata.set_tag(ExifTag::Make("Test Camera".to_owned()));
        metadata.set_tag(ExifTag::DateTimeOriginal("2025:02:03 04:05:06".to_owned()));
        metadata.set_tag(ExifTag::Orientation(vec![6]));
        metadata.set_tag(ExifTag::GPSLatitudeRef("N".to_owned()));
        let ifd = metadata.get_ifd_mut(ExifTagGroup::GENERIC, 1);
        ifd.set_tag(ExifTag::ThumbnailLength(vec![thumbnail.len() as u32]));
        ifd.set_tag(ExifTag::ThumbnailOffset(Vec::new(), thumbnail.clone()));
        let exif = metadata.encode().unwrap();
        assert!(
            exif.windows(thumbnail.len())
                .any(|bytes| bytes == thumbnail)
        );
        let icc = b"test RGB ICC profile payload".to_vec();
        encode_jpeg(
            fs::File::create(path).unwrap(),
            &image.into(),
            98,
            JpegMetadata {
                icc: Some(icc.clone()),
                exif: Some(exif),
            },
        )
        .unwrap();
        (icc, thumbnail)
    }

    #[tokio::test]
    async fn test_convert_format_png_to_jpeg_and_dimensions() {
        let temp = tempdir().unwrap();
        let input = create_test_image(temp.path(), "test.png", ImageFormat::Png, 16, 16);
        let out_dir = temp.path().join("out");
        fs::create_dir_all(&out_dir).unwrap();

        let initial_hash = blake3::hash(&fs::read(&input).unwrap());

        let backend = ImageBackend::new();
        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::Convert,
            inputs: vec![input.clone()],
            output: OutputSpec {
                location: OutputLocation::Directory(out_dir.clone()),
                collision: CollisionPolicy::Fail,
                naming: OutputNaming::default(),
            },
            options: OperationOptions::Convert(ConvertOptions {
                format: ConvertFormat::Jpeg,
                quality: Some(85),
            }),
        };

        assert!(backend.supports(&req));
        let (ctx, _rx) = make_test_context();
        let result = backend.execute(req, ctx).await;

        assert_eq!(result.status, JobStatus::Completed);
        assert_eq!(result.outputs.len(), 1);
        let out_file = &result.outputs[0];
        assert_eq!(out_file, &out_dir.join("test.jpg"));
        assert!(out_file.exists());

        // Validate decoded image dimensions and format
        let decoded = ImageReader::open(out_file)
            .unwrap()
            .with_guessed_format()
            .unwrap();
        assert_eq!(decoded.format(), Some(ImageFormat::Jpeg));
        let (w, h) = decoded.into_dimensions().unwrap();
        assert_eq!((w, h), (16, 16));

        // Invariant: original is untouched
        let post_hash = blake3::hash(&fs::read(&input).unwrap());
        assert_eq!(initial_hash, post_hash);
    }

    #[tokio::test]
    async fn test_convert_all_supported_formats() {
        let temp = tempdir().unwrap();
        let input = create_test_image(temp.path(), "source.png", ImageFormat::Png, 12, 12);
        let backend = ImageBackend::new();

        let formats = [
            (ConvertFormat::Png, ImageFormat::Png, "png"),
            (ConvertFormat::Jpeg, ImageFormat::Jpeg, "jpg"),
            (ConvertFormat::WebP, ImageFormat::WebP, "webp"),
            (ConvertFormat::Tiff, ImageFormat::Tiff, "tiff"),
            (ConvertFormat::Bmp, ImageFormat::Bmp, "bmp"),
        ];

        for (target_fmt, expected_image_fmt, expected_ext) in formats {
            let out_dir = temp.path().join(format!("out_{expected_ext}"));
            fs::create_dir_all(&out_dir).unwrap();

            let req = JobRequest {
                id: JobId::new(),
                operation: OperationId::Convert,
                inputs: vec![input.clone()],
                output: OutputSpec {
                    location: OutputLocation::Directory(out_dir),
                    collision: CollisionPolicy::Fail,
                    naming: OutputNaming::default(),
                },
                options: OperationOptions::Convert(ConvertOptions {
                    format: target_fmt,
                    quality: Some(80),
                }),
            };

            assert!(backend.supports(&req));
            let (ctx, _rx) = make_test_context();
            let result = backend.execute(req, ctx).await;

            assert_eq!(
                result.status,
                JobStatus::Completed,
                "failed converting to {:?}: {:?}",
                target_fmt,
                result.errors
            );
            assert_eq!(result.outputs.len(), 1);
            let out_file = &result.outputs[0];
            assert!(out_file.exists());

            let reader = ImageReader::open(out_file)
                .unwrap()
                .with_guessed_format()
                .unwrap();
            assert_eq!(reader.format(), Some(expected_image_fmt));
            let (w, h) = reader.into_dimensions().unwrap();
            assert_eq!((w, h), (12, 12));
        }
    }

    #[tokio::test]
    async fn test_convert_to_avif_without_bundle_fails_with_engine_error() {
        let temp = tempdir().unwrap();
        let input = create_test_image(temp.path(), "source.png", ImageFormat::Png, 12, 12);
        let out_dir = temp.path().join("out_avif");
        fs::create_dir_all(&out_dir).unwrap();
        let backend = ImageBackend::new();
        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::Convert,
            inputs: vec![input],
            output: OutputSpec {
                location: OutputLocation::Directory(out_dir),
                collision: CollisionPolicy::Fail,
                naming: OutputNaming::default(),
            },
            options: OperationOptions::Convert(ConvertOptions {
                format: ConvertFormat::Avif,
                quality: Some(80),
            }),
        };
        assert!(backend.supports(&req));
        let (ctx, _rx) = make_test_context();
        let result = backend.execute(req, ctx).await;
        assert_eq!(result.status, JobStatus::Failed);
        assert!(result.outputs.is_empty());
        assert!(
            result
                .errors
                .iter()
                .any(|e| matches!(e, JobError::EngineFailed { .. })),
            "expected EngineFailed, got {:?}",
            result.errors
        );
    }

    #[tokio::test]
    async fn test_resize_preserving_aspect() {
        let temp = tempdir().unwrap();
        let input = create_test_image(temp.path(), "aspect.png", ImageFormat::Png, 20, 10);
        let out_dir = temp.path().join("out_resize");
        fs::create_dir_all(&out_dir).unwrap();

        let backend = ImageBackend::new();
        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::Resize,
            inputs: vec![input.clone()],
            output: OutputSpec {
                location: OutputLocation::Directory(out_dir),
                collision: CollisionPolicy::Fail,
                naming: OutputNaming::default(),
            },
            options: OperationOptions::Resize(ResizeOptions {
                width: Some(10),
                height: None,
                maintain_aspect: true,
            }),
        };

        assert!(backend.supports(&req));
        let (ctx, _rx) = make_test_context();
        let result = backend.execute(req, ctx).await;

        assert_eq!(result.status, JobStatus::Completed);
        let out_file = &result.outputs[0];

        let reader = ImageReader::open(out_file)
            .unwrap()
            .with_guessed_format()
            .unwrap();
        let (w, h) = reader.into_dimensions().unwrap();
        assert_eq!((w, h), (10, 5));
    }

    #[tokio::test]
    async fn test_resize_explicit_dimensions_no_aspect() {
        let temp = tempdir().unwrap();
        let input = create_test_image(temp.path(), "no_aspect.png", ImageFormat::Png, 20, 10);
        let out_dir = temp.path().join("out_no_aspect");
        fs::create_dir_all(&out_dir).unwrap();

        let backend = ImageBackend::new();
        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::Resize,
            inputs: vec![input.clone()],
            output: OutputSpec {
                location: OutputLocation::Directory(out_dir),
                collision: CollisionPolicy::Fail,
                naming: OutputNaming::default(),
            },
            options: OperationOptions::Resize(ResizeOptions {
                width: Some(30),
                height: Some(15),
                maintain_aspect: false,
            }),
        };

        let (ctx, _rx) = make_test_context();
        let result = backend.execute(req, ctx).await;

        assert_eq!(result.status, JobStatus::Completed);
        let out_file = &result.outputs[0];
        let reader = ImageReader::open(out_file)
            .unwrap()
            .with_guessed_format()
            .unwrap();
        let (w, h) = reader.into_dimensions().unwrap();
        assert_eq!((w, h), (30, 15));
    }

    #[tokio::test]
    async fn test_crop_region_pixels() {
        let temp = tempdir().unwrap();
        let input_path = temp.path().join("crop_src.png");

        // Construct 16x16 image: Top-left 8x8 is pure red, rest is pure blue
        let mut img = RgbaImage::new(16, 16);
        for (x, y, pixel) in img.enumerate_pixels_mut() {
            if x < 8 && y < 8 {
                *pixel = image::Rgba([255, 0, 0, 255]);
            } else {
                *pixel = image::Rgba([0, 0, 255, 255]);
            }
        }
        DynamicImage::ImageRgba8(img)
            .save_with_format(&input_path, ImageFormat::Png)
            .unwrap();

        let out_dir = temp.path().join("out_crop");
        fs::create_dir_all(&out_dir).unwrap();

        let backend = ImageBackend::new();
        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::Crop,
            inputs: vec![input_path.clone()],
            output: OutputSpec {
                location: OutputLocation::Directory(out_dir),
                collision: CollisionPolicy::Fail,
                naming: OutputNaming::default(),
            },
            options: OperationOptions::Crop(CropOptions {
                x: 0,
                y: 0,
                width: 8,
                height: 8,
            }),
        };

        let (ctx, _rx) = make_test_context();
        let result = backend.execute(req, ctx).await;

        assert_eq!(result.status, JobStatus::Completed);
        let out_file = &result.outputs[0];
        let decoded = image::open(out_file).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (8, 8));

        // Verify every pixel in cropped region is pure red
        let rgba = decoded.to_rgba8();
        for (_, _, pixel) in rgba.enumerate_pixels() {
            assert_eq!(*pixel, image::Rgba([255, 0, 0, 255]));
        }
    }

    #[tokio::test]
    async fn test_crop_out_of_bounds_rejected() {
        let temp = tempdir().unwrap();
        let input = create_test_image(temp.path(), "crop_bounds.png", ImageFormat::Png, 16, 16);
        let out_dir = temp.path().join("out_crop_err");
        fs::create_dir_all(&out_dir).unwrap();

        let backend = ImageBackend::new();
        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::Crop,
            inputs: vec![input.clone()],
            output: OutputSpec {
                location: OutputLocation::Directory(out_dir),
                collision: CollisionPolicy::Fail,
                naming: OutputNaming::default(),
            },
            options: OperationOptions::Crop(CropOptions {
                x: 10,
                y: 10,
                width: 10,
                height: 10, // 10+10 = 20 > 16
            }),
        };

        let (ctx, _rx) = make_test_context();
        let result = backend.execute(req, ctx).await;

        assert_eq!(result.status, JobStatus::Failed);
        assert!(result.outputs.is_empty());
        assert!(!result.errors.is_empty());
    }

    #[tokio::test]
    async fn test_rotate_angles() {
        let temp = tempdir().unwrap();
        let input = create_test_image(temp.path(), "rot.png", ImageFormat::Png, 20, 10);
        let backend = ImageBackend::new();

        let angles = [
            (RotateAngle::Cw90, (10, 20)),
            (RotateAngle::Rotate180, (20, 10)),
            (RotateAngle::Ccw90, (10, 20)),
        ];

        for (angle, expected_dims) in angles {
            let out_dir = temp.path().join(format!("out_{angle:?}"));
            fs::create_dir_all(&out_dir).unwrap();

            let req = JobRequest {
                id: JobId::new(),
                operation: OperationId::Rotate,
                inputs: vec![input.clone()],
                output: OutputSpec {
                    location: OutputLocation::Directory(out_dir),
                    collision: CollisionPolicy::Fail,
                    naming: OutputNaming::default(),
                },
                options: OperationOptions::Rotate(RotateOptions { angle }),
            };

            let (ctx, _rx) = make_test_context();
            let result = backend.execute(req, ctx).await;

            assert_eq!(result.status, JobStatus::Completed);
            let out_file = &result.outputs[0];
            let reader = ImageReader::open(out_file)
                .unwrap()
                .with_guessed_format()
                .unwrap();
            let dims = reader.into_dimensions().unwrap();
            assert_eq!(dims, expected_dims);
        }
    }

    #[tokio::test]
    async fn test_compress_lossless_png() {
        let temp = tempdir().unwrap();
        let input = create_test_image(temp.path(), "compress.png", ImageFormat::Png, 16, 16);
        let out_dir = temp.path().join("out_compress");
        fs::create_dir_all(&out_dir).unwrap();

        let backend = ImageBackend::new();
        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::Compress,
            inputs: vec![input.clone()],
            output: OutputSpec {
                location: OutputLocation::Directory(out_dir),
                collision: CollisionPolicy::Fail,
                naming: OutputNaming::default(),
            },
            options: OperationOptions::Compress(CompressOptions {
                mode: CompressionMode::Lossless,
            }),
        };

        let (ctx, _rx) = make_test_context();
        let result = backend.execute(req, ctx).await;

        assert_eq!(result.status, JobStatus::Completed);
        let out_file = &result.outputs[0];
        let original_img = image::open(&input).unwrap().to_rgba8();
        let compressed_img = image::open(out_file).unwrap().to_rgba8();

        assert_eq!(original_img.dimensions(), compressed_img.dimensions());
        assert_eq!(original_img.into_raw(), compressed_img.into_raw());
    }

    #[tokio::test]
    async fn test_compress_lossy_jpeg() {
        use little_exif::{exif_tag::ExifTag, metadata::Metadata};
        let temp = tempdir().unwrap();
        let input = temp.path().join("compress.jpg");
        let (icc, thumbnail) = create_metadata_jpeg(&input);
        let original = fs::read(&input).unwrap();
        let source_hash = blake3::hash(&original);
        let out_dir = temp.path().join("out_compress_jpg");
        fs::create_dir_all(&out_dir).unwrap();

        let backend = ImageBackend::new();
        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::Compress,
            inputs: vec![input.clone()],
            output: OutputSpec {
                location: OutputLocation::Directory(out_dir),
                collision: CollisionPolicy::Fail,
                naming: OutputNaming::default(),
            },
            options: OperationOptions::Compress(CompressOptions {
                mode: CompressionMode::Lossy { quality: 50 },
            }),
        };

        let (ctx, _rx) = make_test_context();
        let result = backend.execute(req, ctx).await;

        assert_eq!(result.status, JobStatus::Completed, "{:?}", result.errors);
        let out_file = &result.outputs[0];
        assert!(fs::metadata(out_file).unwrap().len() < original.len() as u64);
        let mut decoder = ImageReader::open(out_file).unwrap().into_decoder().unwrap();
        assert_eq!(decoder.dimensions(), (128, 192));
        assert_eq!(decoder.icc_profile().unwrap(), Some(icc));
        let exif = decoder.exif_metadata().unwrap().unwrap();
        assert!(
            !exif
                .windows(thumbnail.len())
                .any(|bytes| bytes == thumbnail)
        );
        let metadata =
            Metadata::new_from_vec(&exif, little_exif::filetype::FileExtension::TIFF).unwrap();
        for tag in [
            ExifTag::Orientation(vec![1]),
            ExifTag::DateTimeOriginal("2025:02:03 04:05:06".to_owned()),
            ExifTag::Make("Test Camera".to_owned()),
            ExifTag::GPSLatitudeRef("N".to_owned()),
        ] {
            assert_eq!(metadata.get_tag(&tag).next(), Some(&tag));
        }
        assert_eq!(metadata.get_max_generic_ifd_number(), 0);
        assert_eq!(blake3::hash(&fs::read(input).unwrap()), source_hash);
    }

    #[tokio::test]
    #[ignore = "requires ENTROPY_IMAGE_TEST_BUNDLE pointing to a verified bundle with jpegtran"]
    async fn test_remove_metadata_jpeg_strips_exif_and_icc() {
        let root = std::env::var_os("ENTROPY_IMAGE_TEST_BUNDLE").unwrap();
        let bundle = EngineBundle::from_install_root(root).unwrap();
        let backend = ImageBackend::with_bundle(Arc::new(bundle));
        let temp = tempdir().unwrap();
        let input = temp.path().join("original.jpg");
        create_metadata_jpeg(&input);
        let source_hash = blake3::hash(&fs::read(&input).unwrap());
        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::RemoveMetadata,
            inputs: vec![input.clone()],
            output: OutputSpec {
                location: OutputLocation::SameDirectory,
                collision: CollisionPolicy::Fail,
                naming: OutputNaming {
                    suffix: "_stripped".into(),
                    ..OutputNaming::default()
                },
            },
            options: OperationOptions::RemoveMetadata,
        };
        let result = backend.execute(req, make_test_context().0).await;
        assert_eq!(result.status, JobStatus::Completed, "{:?}", result.errors);
        let mut decoder = ImageReader::open(&result.outputs[0])
            .unwrap()
            .into_decoder()
            .unwrap();
        assert_eq!(decoder.dimensions(), (128, 192));
        assert!(decoder.exif_metadata().unwrap().is_none());
        assert!(decoder.icc_profile().unwrap().is_none());
        assert_eq!(blake3::hash(&fs::read(input).unwrap()), source_hash);
    }

    #[test]
    fn test_compress_tiff_preserves_16_bit_pixels_and_source() {
        let temp = tempdir().unwrap();
        let input = temp.path().join("large.tiff");
        let pixels: image::ImageBuffer<image::Luma<u16>, Vec<u16>> =
            image::ImageBuffer::from_fn(192, 128, |x, y| image::Luma([(100 * x + 7 * y) as u16]));
        pixels.save(&input).unwrap();
        let source = fs::read(&input).unwrap();
        let output = process_single_image(
            &input,
            OperationId::Compress,
            &OperationOptions::Compress(CompressOptions {
                mode: CompressionMode::Lossless,
            }),
            &OutputSpec {
                location: OutputLocation::SameDirectory,
                collision: CollisionPolicy::Fail,
                naming: OutputNaming {
                    suffix: "_compressed".into(),
                    ..OutputNaming::default()
                },
            },
            None,
            &CancellationToken::new(),
        )
        .unwrap();
        assert!(fs::metadata(&output).unwrap().len() < source.len() as u64);
        assert_eq!(image::open(output).unwrap().into_luma16(), pixels);
        assert_eq!(
            blake3::hash(&fs::read(input).unwrap()),
            blake3::hash(&source)
        );
    }

    #[test]
    fn test_heif_compression_presets_use_codec_quality_scale() {
        assert_eq!([90, 80, 65].map(heif_recompression_quality), [60, 53, 43]);
        assert_eq!(heif_recompression_quality(1), 1);
    }

    #[tokio::test]
    async fn test_remove_metadata() {
        let temp = tempdir().unwrap();
        let input = create_test_image(temp.path(), "meta.png", ImageFormat::Png, 16, 16);
        let out_dir = temp.path().join("out_meta");
        fs::create_dir_all(&out_dir).unwrap();

        let backend = ImageBackend::new();
        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::RemoveMetadata,
            inputs: vec![input.clone()],
            output: OutputSpec {
                location: OutputLocation::Directory(out_dir),
                collision: CollisionPolicy::Fail,
                naming: OutputNaming::default(),
            },
            options: OperationOptions::RemoveMetadata,
        };

        let (ctx, _rx) = make_test_context();
        let result = backend.execute(req, ctx).await;

        assert_eq!(result.status, JobStatus::Completed);
        let out_file = &result.outputs[0];
        let original_img = image::open(&input).unwrap().to_rgba8();
        let stripped_img = image::open(out_file).unwrap().to_rgba8();

        assert_eq!(original_img.dimensions(), stripped_img.dimensions());
        assert_eq!(original_img.into_raw(), stripped_img.into_raw());
    }

    #[tokio::test]
    async fn test_inspect_success_and_failure() {
        let temp = tempdir().unwrap();
        let valid_img = create_test_image(temp.path(), "inspect.png", ImageFormat::Png, 24, 18);
        let invalid_file = temp.path().join("corrupt.png");
        fs::write(&invalid_file, b"not a real image payload").unwrap();

        let backend = ImageBackend::new();

        // 1. Valid inspect
        let req_valid = JobRequest {
            id: JobId::new(),
            operation: OperationId::Inspect,
            inputs: vec![valid_img.clone()],
            output: OutputSpec {
                location: OutputLocation::SameDirectory,
                collision: CollisionPolicy::AutoRename,
                naming: OutputNaming::default(),
            },
            options: OperationOptions::Inspect,
        };

        assert!(backend.supports(&req_valid));
        let (ctx, mut rx) = make_test_context();
        let result = backend.execute(req_valid, ctx).await;

        assert_eq!(result.status, JobStatus::Completed);
        assert!(result.outputs.is_empty(), "Inspect must produce no outputs");
        assert!(result.errors.is_empty());
        assert_eq!(result.size_delta, None);

        // Progress message verified
        let mut found_inspection_msg = false;
        while let Ok(prog) = rx.try_recv() {
            if let Some(msg) = prog.current_item
                && msg.contains("24x18")
                && msg.contains("Png")
            {
                found_inspection_msg = true;
            }
        }
        assert!(found_inspection_msg);

        // 2. Corrupt inspect
        let req_corrupt = JobRequest {
            id: JobId::new(),
            operation: OperationId::Inspect,
            inputs: vec![invalid_file.clone()],
            output: OutputSpec {
                location: OutputLocation::SameDirectory,
                collision: CollisionPolicy::AutoRename,
                naming: OutputNaming::default(),
            },
            options: OperationOptions::Inspect,
        };

        let (ctx, _rx) = make_test_context();
        let result = backend.execute(req_corrupt, ctx).await;
        assert_eq!(result.status, JobStatus::Failed);
        assert_eq!(result.errors.len(), 1);
        assert!(result.outputs.is_empty());
    }

    #[tokio::test]
    async fn test_collision_auto_rename() {
        let temp = tempdir().unwrap();
        let input = create_test_image(temp.path(), "photo.png", ImageFormat::Png, 10, 10);
        let out_dir = temp.path().join("out_col");
        fs::create_dir_all(&out_dir).unwrap();

        // Pre-create existing output file
        let existing = out_dir.join("photo.png");
        fs::write(&existing, b"pre-existing content").unwrap();

        let backend = ImageBackend::new();
        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::Convert,
            inputs: vec![input.clone()],
            output: OutputSpec {
                location: OutputLocation::Directory(out_dir.clone()),
                collision: CollisionPolicy::AutoRename,
                naming: OutputNaming::default(),
            },
            options: OperationOptions::Convert(ConvertOptions {
                format: ConvertFormat::Png,
                quality: None,
            }),
        };

        let (ctx, _rx) = make_test_context();
        let result = backend.execute(req, ctx).await;

        assert_eq!(result.status, JobStatus::Completed);
        assert_eq!(result.outputs.len(), 1);
        let published = &result.outputs[0];
        let expected = out_dir.join("photo (1).png");
        assert_eq!(published, &expected);
        assert!(published.exists());

        // Existing file and source file remain intact
        assert_eq!(fs::read(&existing).unwrap(), b"pre-existing content");
    }

    #[tokio::test]
    async fn test_collision_fail() {
        let temp = tempdir().unwrap();
        let input = create_test_image(temp.path(), "photo.png", ImageFormat::Png, 10, 10);
        let out_dir = temp.path().join("out_col_fail");
        fs::create_dir_all(&out_dir).unwrap();

        let existing = out_dir.join("photo.png");
        fs::write(&existing, b"pre-existing content").unwrap();

        let backend = ImageBackend::new();
        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::Convert,
            inputs: vec![input.clone()],
            output: OutputSpec {
                location: OutputLocation::Directory(out_dir),
                collision: CollisionPolicy::Fail,
                naming: OutputNaming::default(),
            },
            options: OperationOptions::Convert(ConvertOptions {
                format: ConvertFormat::Png,
                quality: None,
            }),
        };

        let (ctx, _rx) = make_test_context();
        let result = backend.execute(req, ctx).await;

        assert_eq!(result.status, JobStatus::Failed);
        assert!(result.outputs.is_empty());
        assert!(matches!(result.errors[0], JobError::OutputCollision { .. }));
        assert_eq!(fs::read(&existing).unwrap(), b"pre-existing content");
    }

    #[tokio::test]
    async fn test_collision_skip() {
        let temp = tempdir().unwrap();
        let input = create_test_image(temp.path(), "photo.png", ImageFormat::Png, 10, 10);
        let out_dir = temp.path().join("out_col_skip");
        fs::create_dir_all(&out_dir).unwrap();

        let existing = out_dir.join("photo.png");
        fs::write(&existing, b"pre-existing content").unwrap();

        let backend = ImageBackend::new();
        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::Convert,
            inputs: vec![input.clone()],
            output: OutputSpec {
                location: OutputLocation::Directory(out_dir),
                collision: CollisionPolicy::Skip,
                naming: OutputNaming::default(),
            },
            options: OperationOptions::Convert(ConvertOptions {
                format: ConvertFormat::Png,
                quality: None,
            }),
        };

        let (ctx, _rx) = make_test_context();
        let result = backend.execute(req, ctx).await;

        assert_eq!(result.status, JobStatus::Completed);
        assert!(result.outputs.is_empty());
        assert_eq!(result.errors.len(), 1);
        assert!(matches!(result.errors[0], JobError::OutputCollision { .. }));
        assert_eq!(fs::read(&existing).unwrap(), b"pre-existing content");
    }

    #[tokio::test]
    async fn test_batch_reports_outputs_in_input_order_and_monotonic_progress() {
        let temp = tempdir().unwrap();
        let out_dir = temp.path().join("out");
        fs::create_dir(&out_dir).unwrap();
        let inputs = vec![
            create_test_image(temp.path(), "z.png", ImageFormat::Png, 512, 512),
            create_test_image(temp.path(), "a.png", ImageFormat::Png, 12, 12),
            create_test_image(temp.path(), "m.png", ImageFormat::Png, 32, 24),
        ];
        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::Convert,
            inputs,
            output: OutputSpec {
                location: OutputLocation::Directory(out_dir.clone()),
                collision: CollisionPolicy::Fail,
                naming: OutputNaming {
                    use_new_extension: true,
                    ..OutputNaming::default()
                },
            },
            options: OperationOptions::Convert(ConvertOptions {
                format: ConvertFormat::Jpeg,
                quality: None,
            }),
        };
        let (ctx, mut progress) = make_test_context();
        let result = ImageBackend::new().execute(req, ctx).await;
        assert_eq!(result.status, JobStatus::Completed, "{:?}", result.errors);
        assert_eq!(
            result.outputs,
            ["z.jpg", "a.jpg", "m.jpg"].map(|name| out_dir.join(name))
        );
        let counts = std::iter::from_fn(|| progress.try_recv().ok())
            .map(|update| update.completed_items)
            .collect::<Vec<_>>();
        assert_eq!(counts, [0, 1, 2, 3]);
    }

    #[tokio::test]
    async fn test_cancellation() {
        let temp = tempdir().unwrap();
        let mut inputs = Vec::new();
        for i in 0..5 {
            inputs.push(create_test_image(
                temp.path(),
                &format!("batch_{i}.png"),
                ImageFormat::Png,
                10,
                10,
            ));
        }

        let out_dir = temp.path().join("out_cancel");
        fs::create_dir_all(&out_dir).unwrap();

        let backend = ImageBackend::new();
        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::Convert,
            inputs,
            output: OutputSpec {
                location: OutputLocation::Directory(out_dir),
                collision: CollisionPolicy::Fail,
                naming: OutputNaming::default(),
            },
            options: OperationOptions::Convert(ConvertOptions {
                format: ConvertFormat::Jpeg,
                quality: None,
            }),
        };

        let token = CancellationToken::new();
        token.cancel(); // Cancel immediately

        let (tx, _rx) = tokio::sync::mpsc::channel(64);
        let ctx = JobContext::new(token, tx);
        let result = backend.execute(req, ctx).await;

        assert_eq!(result.status, JobStatus::Cancelled);
        assert!(
            result
                .errors
                .iter()
                .any(|e| matches!(e, JobError::Cancelled))
        );
    }

    #[tokio::test]
    async fn test_decoded_pixel_defense() {
        let temp = tempdir().unwrap();
        let input = create_test_image(temp.path(), "defense.png", ImageFormat::Png, 10, 10);
        let out_dir = temp.path().join("out_defense");
        fs::create_dir_all(&out_dir).unwrap();

        let backend = ImageBackend::new();
        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::Resize,
            inputs: vec![input.clone()],
            output: OutputSpec {
                location: OutputLocation::Directory(out_dir),
                collision: CollisionPolicy::Fail,
                naming: OutputNaming::default(),
            },
            options: OperationOptions::Resize(ResizeOptions {
                width: Some(100_000), // Exceeds MAX_IMAGE_DIMENSION (16,384)
                height: Some(100_000),
                maintain_aspect: false,
            }),
        };

        let (ctx, _rx) = make_test_context();
        let result = backend.execute(req, ctx).await;

        assert_eq!(result.status, JobStatus::Failed);
        assert!(result.outputs.is_empty());
    }

    #[tokio::test]
    async fn test_originals_unchanged() {
        let temp = tempdir().unwrap();
        let input = create_test_image(temp.path(), "pristine.png", ImageFormat::Png, 16, 16);
        let original_bytes = fs::read(&input).unwrap();
        let initial_hash = blake3::hash(&original_bytes);

        let out_dir = temp.path().join("out_pristine");
        fs::create_dir_all(&out_dir).unwrap();

        let backend = ImageBackend::new();

        // 1. Convert
        let req_convert = JobRequest {
            id: JobId::new(),
            operation: OperationId::Convert,
            inputs: vec![input.clone()],
            output: OutputSpec {
                location: OutputLocation::Directory(out_dir.clone()),
                collision: CollisionPolicy::AutoRename,
                naming: OutputNaming::default(),
            },
            options: OperationOptions::Convert(ConvertOptions {
                format: ConvertFormat::Jpeg,
                quality: None,
            }),
        };
        let (ctx, _rx) = make_test_context();
        let _ = backend.execute(req_convert, ctx).await;
        assert_eq!(initial_hash, blake3::hash(&fs::read(&input).unwrap()));

        // 2. Resize
        let req_resize = JobRequest {
            id: JobId::new(),
            operation: OperationId::Resize,
            inputs: vec![input.clone()],
            output: OutputSpec {
                location: OutputLocation::Directory(out_dir.clone()),
                collision: CollisionPolicy::AutoRename,
                naming: OutputNaming::default(),
            },
            options: OperationOptions::Resize(ResizeOptions {
                width: Some(8),
                height: Some(8),
                maintain_aspect: false,
            }),
        };
        let (ctx, _rx) = make_test_context();
        let _ = backend.execute(req_resize, ctx).await;
        assert_eq!(initial_hash, blake3::hash(&fs::read(&input).unwrap()));

        // 3. Crop
        let req_crop = JobRequest {
            id: JobId::new(),
            operation: OperationId::Crop,
            inputs: vec![input.clone()],
            output: OutputSpec {
                location: OutputLocation::Directory(out_dir.clone()),
                collision: CollisionPolicy::AutoRename,
                naming: OutputNaming::default(),
            },
            options: OperationOptions::Crop(CropOptions {
                x: 0,
                y: 0,
                width: 8,
                height: 8,
            }),
        };
        let (ctx, _rx) = make_test_context();
        let _ = backend.execute(req_crop, ctx).await;
        assert_eq!(initial_hash, blake3::hash(&fs::read(&input).unwrap()));

        // 4. Rotate
        let req_rot = JobRequest {
            id: JobId::new(),
            operation: OperationId::Rotate,
            inputs: vec![input.clone()],
            output: OutputSpec {
                location: OutputLocation::Directory(out_dir.clone()),
                collision: CollisionPolicy::AutoRename,
                naming: OutputNaming::default(),
            },
            options: OperationOptions::Rotate(RotateOptions {
                angle: RotateAngle::Cw90,
            }),
        };
        let (ctx, _rx) = make_test_context();
        let _ = backend.execute(req_rot, ctx).await;
        assert_eq!(initial_hash, blake3::hash(&fs::read(&input).unwrap()));

        // 5. Compress
        let req_comp = JobRequest {
            id: JobId::new(),
            operation: OperationId::Compress,
            inputs: vec![input.clone()],
            output: OutputSpec {
                location: OutputLocation::Directory(out_dir.clone()),
                collision: CollisionPolicy::AutoRename,
                naming: OutputNaming::default(),
            },
            options: OperationOptions::Compress(CompressOptions {
                mode: CompressionMode::Lossless,
            }),
        };
        let (ctx, _rx) = make_test_context();
        let _ = backend.execute(req_comp, ctx).await;
        assert_eq!(initial_hash, blake3::hash(&fs::read(&input).unwrap()));

        // 6. RemoveMetadata
        let req_meta = JobRequest {
            id: JobId::new(),
            operation: OperationId::RemoveMetadata,
            inputs: vec![input.clone()],
            output: OutputSpec {
                location: OutputLocation::Directory(out_dir),
                collision: CollisionPolicy::AutoRename,
                naming: OutputNaming::default(),
            },
            options: OperationOptions::RemoveMetadata,
        };
        let (ctx, _rx) = make_test_context();
        let _ = backend.execute(req_meta, ctx).await;
        assert_eq!(initial_hash, blake3::hash(&fs::read(&input).unwrap()));
    }

    #[tokio::test]
    #[ignore = "requires ENTROPY_IMAGE_TEST_BUNDLE pointing to a verified private bundle with heif-enc/heif-dec"]
    async fn test_convert_png_to_heic_and_heic_to_png() {
        let root = std::env::var_os("ENTROPY_IMAGE_TEST_BUNDLE")
            .expect("set ENTROPY_IMAGE_TEST_BUNDLE to the absolute verified bundle root");
        let bundle = EngineBundle::open(root).expect("open verified engine bundle");
        assert!(
            crate::heif::is_heif_supported(&bundle),
            "bundle must provide verified heif-enc and heif-dec"
        );
        let backend = ImageBackend::with_bundle(Arc::new(bundle));
        let temp = tempdir().unwrap();
        let input_png = create_test_image(temp.path(), "source.png", ImageFormat::Png, 16, 16);
        let out_dir = temp.path().join("out_heic");
        fs::create_dir_all(&out_dir).unwrap();

        // 1. PNG -> HEIC
        let req_heic = JobRequest {
            id: JobId::new(),
            operation: OperationId::Convert,
            inputs: vec![input_png.clone()],
            output: OutputSpec {
                location: OutputLocation::Directory(out_dir.clone()),
                collision: CollisionPolicy::Fail,
                naming: OutputNaming::default(),
            },
            options: OperationOptions::Convert(ConvertOptions {
                format: ConvertFormat::Heic,
                quality: Some(85),
            }),
        };

        assert!(backend.supports(&req_heic));
        let (ctx1, _rx1) = make_test_context();
        let res1 = backend.execute(req_heic, ctx1).await;
        assert_eq!(res1.status, JobStatus::Completed);
        assert_eq!(res1.outputs.len(), 1);
        let heic_file = &res1.outputs[0];
        assert!(heic_file.exists());
        assert!(heic_file.to_string_lossy().ends_with(".heic"));

        // Check magic bytes
        let bytes = fs::read(heic_file).unwrap();
        assert!(bytes.len() >= 12);
        assert_eq!(&bytes[4..8], b"ftyp");

        // 2. HEIC -> PNG
        let out_png_dir = temp.path().join("out_png_from_heic");
        fs::create_dir_all(&out_png_dir).unwrap();

        let req_png = JobRequest {
            id: JobId::new(),
            operation: OperationId::Convert,
            inputs: vec![heic_file.clone()],
            output: OutputSpec {
                location: OutputLocation::Directory(out_png_dir),
                collision: CollisionPolicy::Fail,
                naming: OutputNaming::default(),
            },
            options: OperationOptions::Convert(ConvertOptions {
                format: ConvertFormat::Png,
                quality: None,
            }),
        };

        assert!(backend.supports(&req_png));
        let (ctx2, _rx2) = make_test_context();
        let res2 = backend.execute(req_png, ctx2).await;
        assert_eq!(res2.status, JobStatus::Completed);
        assert_eq!(res2.outputs.len(), 1);
        let png_file = &res2.outputs[0];
        assert!(png_file.exists());

        let reader = ImageReader::open(png_file)
            .unwrap()
            .with_guessed_format()
            .unwrap();
        assert_eq!(reader.format(), Some(ImageFormat::Png));
        let (w, h) = reader.into_dimensions().unwrap();
        assert_eq!((w, h), (16, 16));

        // 3. PNG -> AVIF via bundled heif-enc
        let out_avif_dir = temp.path().join("out_avif");
        fs::create_dir_all(&out_avif_dir).unwrap();
        let req_avif = JobRequest {
            id: JobId::new(),
            operation: OperationId::Convert,
            inputs: vec![input_png.clone()],
            output: OutputSpec {
                location: OutputLocation::Directory(out_avif_dir),
                collision: CollisionPolicy::Fail,
                naming: OutputNaming::default(),
            },
            options: OperationOptions::Convert(ConvertOptions {
                format: ConvertFormat::Avif,
                quality: Some(80),
            }),
        };
        assert!(backend.supports(&req_avif));
        let (ctx3, _rx3) = make_test_context();
        let res3 = backend.execute(req_avif, ctx3).await;
        assert_eq!(res3.status, JobStatus::Completed, "{:?}", res3.errors);
        assert_eq!(res3.outputs.len(), 1);
        let avif_file = &res3.outputs[0];
        assert!(avif_file.to_string_lossy().ends_with(".avif"));
        let bytes = fs::read(avif_file).unwrap();
        assert!(bytes.len() >= 12);
        assert_eq!(&bytes[4..8], b"ftyp");
        assert_eq!(&bytes[8..12], b"avif");
    }

    #[tokio::test]
    async fn test_convert_svg_input_to_raster_formats() {
        let temp = tempdir().unwrap();
        let svg_path = temp.path().join("test_logo.svg");
        let svg_content = r##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64" viewBox="0 0 64 64">
            <rect width="64" height="64" fill="#3157D5"/>
            <circle cx="32" cy="32" r="20" fill="#ffffff"/>
        </svg>"##;
        fs::write(&svg_path, svg_content).unwrap();

        let backend = ImageBackend::new();

        for (target_fmt, expected_fmt, ext) in [
            (ConvertFormat::Png, ImageFormat::Png, "png"),
            (ConvertFormat::Jpeg, ImageFormat::Jpeg, "jpg"),
            (ConvertFormat::WebP, ImageFormat::WebP, "webp"),
            (ConvertFormat::Bmp, ImageFormat::Bmp, "bmp"),
            (ConvertFormat::Tiff, ImageFormat::Tiff, "tiff"),
        ] {
            let out_dir = temp.path().join(format!("out_svg_{ext}"));
            fs::create_dir_all(&out_dir).unwrap();

            let req = JobRequest {
                id: JobId::new(),
                operation: OperationId::Convert,
                inputs: vec![svg_path.clone()],
                output: OutputSpec {
                    location: OutputLocation::Directory(out_dir),
                    collision: CollisionPolicy::Fail,
                    naming: OutputNaming::default(),
                },
                options: OperationOptions::Convert(ConvertOptions {
                    format: target_fmt,
                    quality: Some(80),
                }),
            };

            assert!(backend.supports(&req));
            let (ctx, _rx) = make_test_context();
            let res = backend.execute(req, ctx).await;
            assert_eq!(
                res.status,
                JobStatus::Completed,
                "Failed converting SVG to {ext}"
            );
            assert_eq!(res.outputs.len(), 1);
            let out_file = &res.outputs[0];
            assert!(out_file.exists());

            let reader = ImageReader::open(out_file)
                .unwrap()
                .with_guessed_format()
                .unwrap();
            assert_eq!(reader.format(), Some(expected_fmt));
        }
    }

    #[test]
    fn edit_metadata_writes_tags_and_keeps_pixels() {
        let dir = tempfile::tempdir().unwrap();
        for ext in ["jpg", "png", "tiff"] {
            let input = dir.path().join(format!("photo.{ext}"));
            let img =
                image::RgbImage::from_fn(40, 30, |x, y| image::Rgb([x as u8 * 6, y as u8 * 8, 90]));
            img.save(&input).unwrap();
            let before = fs::read(&input).unwrap();
            let original_pixels = image::open(&input).unwrap().to_rgb8();
            let fields = entropy_core::jobs::MetadataFields {
                description: Some("Lake at dawn".into()),
                author: Some("Taha".into()),
                copyright: Some("CC BY 4.0".into()),
                date: Some("2026-11-15".into()),
                ..Default::default()
            };
            let options = OperationOptions::EditMetadata(fields.clone());
            let spec = OutputSpec {
                location: OutputLocation::Directory(dir.path().to_path_buf()),
                collision: CollisionPolicy::Fail,
                naming: OutputNaming {
                    prefix: String::new(),
                    suffix: options.output_suffix(),
                    use_new_extension: false,
                },
            };
            let out = edit_image_metadata(&input, &fields, &spec, None, &CancellationToken::new())
                .unwrap();
            assert_eq!(
                out.file_name().unwrap().to_str().unwrap(),
                format!("photo_metadata_edited.{ext}")
            );
            let read = read_image_metadata(&out);
            assert_eq!(read.description.as_deref(), Some("Lake at dawn"), "{ext}");
            assert_eq!(read.author.as_deref(), Some("Taha"), "{ext}");
            assert_eq!(read.copyright.as_deref(), Some("CC BY 4.0"), "{ext}");
            assert_eq!(read.date.as_deref(), Some("2026:11:15 00:00:00"), "{ext}");
            assert_eq!(
                image::open(&out).unwrap().to_rgb8(),
                original_pixels,
                "{ext} pixels"
            );
            assert_eq!(fs::read(&input).unwrap(), before, "{ext} source untouched");
        }
    }
}
