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
use std::fs;
use std::io::{BufWriter, Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use crate::bundle::{EngineBundle, EngineKind};
use crate::process::ProcessRunner;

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
    DynamicImage, GrayAlphaImage, GrayImage, ImageEncoder, ImageFormat, ImageReader, Limits,
    RgbImage, RgbaImage,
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

    /// Execute `Inspect` operation without creating output files.
    async fn execute_inspect(
        &self,
        request: JobRequest,
        context: JobContext,
        started_at: Instant,
    ) -> JobResult {
        let total_items = request.inputs.len() as u64;
        let mut errors = Vec::new();

        for (idx, input_path) in request.inputs.iter().enumerate() {
            if context.is_cancelled() {
                return JobResult {
                    id: request.id,
                    status: JobStatus::Cancelled,
                    outputs: Vec::new(),
                    errors: if errors.is_empty() {
                        vec![JobError::Cancelled]
                    } else {
                        errors
                    },
                    duration_ms: started_at.elapsed().as_millis() as u64,
                    size_delta: None,
                };
            }

            let input_clone = input_path.clone();
            let res = tokio::task::spawn_blocking(move || inspect_single_image(&input_clone)).await;

            let file_name = input_path
                .file_name()
                .map(|f| f.to_string_lossy().to_string())
                .unwrap_or_else(|| input_path.display().to_string());

            let completed_items = (idx + 1) as u64;
            let fraction = (completed_items as f64 / total_items as f64).clamp(0.0, 1.0);

            match res {
                Ok(Ok((w, h, fmt))) => {
                    context.send_progress(JobProgress {
                        completed_items,
                        total_items,
                        fraction,
                        current_item: Some(format!("{file_name}: {w}x{h} {fmt:?}")),
                    });
                }
                Ok(Err(err)) => {
                    errors.push(err);
                    context.send_progress(JobProgress {
                        completed_items,
                        total_items,
                        fraction,
                        current_item: Some(format!("{file_name}: inspection failed")),
                    });
                }
                Err(join_err) => {
                    errors.push(JobError::EngineFailed {
                        message: format!("inspect task panicked: {join_err}"),
                    });
                }
            }
        }

        let duration_ms = started_at.elapsed().as_millis() as u64;
        let status = if context.is_cancelled() {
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

        for (idx, input_path) in request.inputs.iter().enumerate() {
            if context.is_cancelled() {
                return JobResult {
                    id: request.id,
                    status: JobStatus::Cancelled,
                    outputs,
                    errors: if errors.is_empty() {
                        vec![JobError::Cancelled]
                    } else {
                        errors
                    },
                    duration_ms: started_at.elapsed().as_millis() as u64,
                    size_delta: None,
                };
            }

            let input_clone = input_path.clone();
            let output_spec_clone = request.output.clone();
            let options_clone = request.options.clone();
            let operation = request.operation;
            let runner_clone = self.runner.clone();

            // Run blocking CPU image operations safely on the threadpool
            let res = tokio::task::spawn_blocking(move || {
                process_single_image(
                    &input_clone,
                    operation,
                    &options_clone,
                    &output_spec_clone,
                    runner_clone.as_deref(),
                )
            })
            .await;

            match res {
                Ok(Ok(published_path)) => {
                    outputs.push(published_path);
                }
                Ok(Err(job_err)) => {
                    let should_abort = matches!(&job_err, JobError::OutputCollision { .. })
                        && request.output.collision == CollisionPolicy::Fail;
                    errors.push(job_err);
                    if should_abort {
                        break;
                    }
                }
                Err(join_err) => {
                    errors.push(JobError::EngineFailed {
                        message: format!("blocking task panicked: {join_err}"),
                    });
                }
            }

            let completed_items = (idx + 1) as u64;
            let fraction = (completed_items as f64 / total_items as f64).clamp(0.0, 1.0);
            let item_name = input_path
                .file_name()
                .map(|f| f.to_string_lossy().to_string());
            context.send_progress(JobProgress {
                completed_items,
                total_items,
                fraction,
                current_item: item_name,
            });
        }

        let duration_ms = started_at.elapsed().as_millis() as u64;

        let status = if context.is_cancelled() {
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
        let in_bytes: u64 = request
            .inputs
            .iter()
            .filter_map(|p| fs::metadata(p).ok().map(|m| m.len()))
            .sum();
        let out_bytes: u64 = outputs
            .iter()
            .filter_map(|p| fs::metadata(p).ok().map(|m| m.len()))
            .sum();
        let size_delta = Some(out_bytes as i64 - in_bytes as i64);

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

fn process_single_image(
    input: &Path,
    operation: OperationId,
    options: &OperationOptions,
    output_spec: &OutputSpec,
    runner: Option<&ProcessRunner>,
) -> Result<PathBuf, JobError> {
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
            let input_fmt = detect_input_format(input)?;
            let ext = image_format_extension(input_fmt);
            let q = match opts.mode {
                CompressionMode::Lossless => None,
                CompressionMode::Lossy { quality } => {
                    if quality == 0 || quality > 100 {
                        return Err(JobError::ValidationFailed {
                            message: format!("quality must be 1-100, got {quality}"),
                        });
                    }
                    if !matches!(input_fmt, ImageFormat::Jpeg | ImageFormat::Avif) {
                        return Err(JobError::EngineFailed {
                            message: format!(
                                "lossy compression is only supported for JPEG and AVIF, not {input_fmt:?}"
                            ),
                        });
                    }
                    Some(quality)
                }
            };
            (ImageTarget::Raster(input_fmt), Some(ext), q, false)
        }
        (OperationId::Resize, OperationOptions::Resize(_))
        | (OperationId::Crop, OperationOptions::Crop(_))
        | (OperationId::Rotate, OperationOptions::Rotate(_)) => {
            let input_fmt = detect_input_format(input)?;
            let ext = image_format_extension(input_fmt);
            (ImageTarget::Raster(input_fmt), Some(ext), None, false)
        }
        (OperationId::RemoveMetadata, OperationOptions::RemoveMetadata) => {
            let input_fmt = detect_input_format(input)?;
            let ext = image_format_extension(input_fmt);
            (ImageTarget::Raster(input_fmt), Some(ext), None, true)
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
    if target_format == ImageTarget::Raster(ImageFormat::Png)
        && matches!(
            options,
            OperationOptions::Compress(CompressOptions {
                mode: CompressionMode::Lossless
            })
        )
    {
        // Lossless PNG recompression: optimize directly from input bytes
        let input_bytes = fs::read(input).map_err(|e| JobError::EngineFailed {
            message: format!("failed to read input file: {e}"),
        })?;
        let optimized = optimize_png_data(&input_bytes, false)?;
        fs::write(tx.staging_path(), optimized).map_err(|e| JobError::EngineFailed {
            message: format!("failed to write staged file: {e}"),
        })?;
    } else {
        // Load image under decoded-pixel defense
        let img = load_image_with_limits(input, runner)?;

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

        // Write transformed pixels to hidden sibling staging path
        match target_format {
            ImageTarget::Raster(fmt) => {
                write_image_to_staging(
                    &processed_img,
                    fmt,
                    quality,
                    strip_metadata,
                    tx.staging_path(),
                )?;
            }
            ImageTarget::Heic => {
                let rgba = processed_img.to_rgba8();
                let q = quality.unwrap_or(80).clamp(1, 100);
                crate::heif::encode_heic_file(
                    rgba.as_raw(),
                    rgba.width(),
                    rgba.height(),
                    q,
                    tx.staging_path(),
                )?;
            }
        }
    }

    // 5. Reopen staged output file, validate dimensions/format, and commit transaction
    let validator = ImageValidator {
        expected_target: target_format,
    };
    let published_path = tx.commit(&validator).map_err(JobError::from)?;
    Ok(published_path)
}

// ---------------------------------------------------------------------------
// Image Inspection
// ---------------------------------------------------------------------------

fn parse_avif_dimensions(data: &[u8]) -> Option<(u32, u32)> {
    let ispe_tag = b"ispe";
    let pos = data.windows(4).position(|w| w == ispe_tag)?;
    if data.len() < pos + 16 {
        return None;
    }
    let w_bytes: [u8; 4] = data[pos + 8..pos + 12].try_into().ok()?;
    let h_bytes: [u8; 4] = data[pos + 12..pos + 16].try_into().ok()?;
    let width = u32::from_be_bytes(w_bytes);
    let height = u32::from_be_bytes(h_bytes);
    if width > 0 && height > 0 {
        Some((width, height))
    } else {
        None
    }
}

fn inspect_single_image(path: &Path) -> Result<(u32, u32, ImageFormat), JobError> {
    if !path.exists() {
        return Err(JobError::InputNotFound {
            path: path.to_path_buf(),
        });
    }
    let encoded_bytes = fs::metadata(path)
        .map_err(|error| JobError::EngineFailed {
            message: format!("failed to inspect {}: {error}", path.display()),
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

    let mut reader = ImageReader::open(path).map_err(|e| JobError::EngineFailed {
        message: format!("failed to open {}: {e}", path.display()),
    })?;
    reader = reader
        .with_guessed_format()
        .map_err(|e| JobError::EngineFailed {
            message: format!("failed to detect format of {}: {e}", path.display()),
        })?;

    let format = reader.format().ok_or_else(|| JobError::EngineFailed {
        message: format!("unknown format for {}", path.display()),
    })?;

    if format == ImageFormat::Avif {
        let bytes = fs::read(path).map_err(|e| JobError::EngineFailed {
            message: format!("failed to read AVIF file {}: {e}", path.display()),
        })?;
        let (w, h) = parse_avif_dimensions(&bytes).ok_or_else(|| JobError::EngineFailed {
            message: format!("failed to parse AVIF dimensions for {}", path.display()),
        })?;
        return Ok((w, h, format));
    }

    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_IMAGE_DIMENSION);
    limits.max_image_height = Some(MAX_IMAGE_DIMENSION);
    limits.max_alloc = Some(MAX_ALLOC_BYTES);
    reader.limits(limits);

    let (w, h) = reader
        .into_dimensions()
        .map_err(|e| JobError::EngineFailed {
            message: format!("failed to read dimensions of {}: {e}", path.display()),
        })?;

    if w == 0 || h == 0 {
        return Err(JobError::ValidationFailed {
            message: format!("image {} has zero dimensions: {}x{}", path.display(), w, h),
        });
    }

    Ok((w, h, format))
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
) -> Result<DynamicImage, JobError> {
    if is_svg_file(path) {
        return load_svg_image(path, runner);
    }

    if is_heic_file(path) {
        if let Ok(img) = crate::heif::decode_heic_file(path) {
            return Ok(img);
        }
        if let Some(runner) = runner {
            return load_image_via_ffmpeg(path, runner);
        }
    }

    let mut reader = ImageReader::open(path).map_err(|e| JobError::EngineFailed {
        message: format!("failed to open image {}: {e}", path.display()),
    })?;
    reader = reader
        .with_guessed_format()
        .map_err(|e| JobError::EngineFailed {
            message: format!("failed to identify format of {}: {e}", path.display()),
        })?;

    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_IMAGE_DIMENSION);
    limits.max_image_height = Some(MAX_IMAGE_DIMENSION);
    limits.max_alloc = Some(MAX_ALLOC_BYTES);
    reader.limits(limits);

    let img = reader.decode().map_err(|e| JobError::EngineFailed {
        message: format!("failed to decode image {}: {e}", path.display()),
    })?;

    if img.width() == 0 || img.height() == 0 {
        return Err(JobError::ValidationFailed {
            message: format!(
                "image {} has zero dimensions: {}x{}",
                path.display(),
                img.width(),
                img.height()
            ),
        });
    }

    if (img.width() as u64) * (img.height() as u64) > MAX_DECODED_PIXELS {
        return Err(JobError::ValidationFailed {
            message: format!(
                "image {} exceeds max decoded pixel count of {MAX_DECODED_PIXELS}: {}x{}",
                path.display(),
                img.width(),
                img.height()
            ),
        });
    }

    Ok(img)
}

fn load_svg_image(path: &Path, runner: Option<&ProcessRunner>) -> Result<DynamicImage, JobError> {
    if let Some(runner) = runner {
        load_image_via_ffmpeg(path, runner)
    } else {
        for candidate in [
            "/home/taha/.local/share/entropy/app/usr/engines/ffmpeg",
            "/tmp/entropy-native-engine-stage/ffmpeg",
            "dist-native/io.entropy.Entropy.AppDir/usr/engines/ffmpeg",
        ] {
            if Path::new(candidate).is_file() {
                return load_image_via_ffmpeg_path(path, Path::new(candidate));
            }
        }
        Err(JobError::EngineFailed {
            message: format!(
                "SVG rasterization requires bundled ffmpeg engine (not available for {})",
                path.display()
            ),
        })
    }
}

fn load_image_via_ffmpeg(path: &Path, runner: &ProcessRunner) -> Result<DynamicImage, JobError> {
    let ffmpeg_path =
        runner
            .bundle()
            .path(EngineKind::Ffmpeg)
            .map_err(|e| JobError::EngineFailed {
                message: format!("failed to resolve bundled ffmpeg: {e}"),
            })?;
    load_image_via_ffmpeg_path(path, ffmpeg_path)
}

fn load_image_via_ffmpeg_path(path: &Path, ffmpeg_path: &Path) -> Result<DynamicImage, JobError> {
    let mut cmd = std::process::Command::new(ffmpeg_path);
    cmd.args(["-v", "error", "-i"])
        .arg(path)
        .args(["-f", "image2pipe", "-vcodec", "png", "-"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());

    let output = cmd.output().map_err(|e| JobError::EngineFailed {
        message: format!(
            "failed to execute bundled ffmpeg for {}: {e}",
            path.display()
        ),
    })?;

    if !output.status.success() || output.stdout.is_empty() {
        return Err(JobError::EngineFailed {
            message: format!("ffmpeg image decode failed for {}", path.display()),
        });
    }

    image::load_from_memory(&output.stdout).map_err(|e| JobError::EngineFailed {
        message: format!("failed to decode rasterized image stream: {e}"),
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

    if (target_w as u64) * (target_h as u64) > MAX_DECODED_PIXELS {
        return Err(JobError::ValidationFailed {
            message: format!(
                "resized dimensions {}x{} exceed maximum pixel limit {MAX_DECODED_PIXELS}",
                target_w, target_h
            ),
        });
    }

    Ok((target_w, target_h))
}

type DynamicImageBuilder = fn(u32, u32, Vec<u8>) -> Option<DynamicImage>;
type ResizeSourceBuffer<'a> = (PixelType, Cow<'a, [u8]>, DynamicImageBuilder);

fn resize_image(
    src: &DynamicImage,
    target_w: u32,
    target_h: u32,
) -> Result<DynamicImage, JobError> {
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

fn write_image_to_staging(
    img: &DynamicImage,
    target_format: ImageFormat,
    quality: Option<u8>,
    strip_metadata: bool,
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
            let q = quality.unwrap_or(80).clamp(1, 100);
            let file = fs::File::create(staging_path).map_err(|e| JobError::EngineFailed {
                message: format!("failed to create staging file: {e}"),
            })?;
            let mut writer = BufWriter::new(file);
            let encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut writer, q);
            let rgb_img = DynamicImage::ImageRgb8(img.to_rgb8());
            rgb_img
                .write_with_encoder(encoder)
                .map_err(|e| JobError::EngineFailed {
                    message: format!("JPEG encoding failed: {e}"),
                })?;
            writer.flush().map_err(|e| JobError::EngineFailed {
                message: format!("failed to flush JPEG staging file: {e}"),
            })?;
        }
        ImageFormat::Avif => {
            let q = quality.unwrap_or(80).clamp(1, 100);
            let file = fs::File::create(staging_path).map_err(|e| JobError::EngineFailed {
                message: format!("failed to create staging file: {e}"),
            })?;
            let mut writer = BufWriter::new(file);
            let encoder =
                image::codecs::avif::AvifEncoder::new_with_speed_quality(&mut writer, 4, q);
            let rgba = img.to_rgba8();
            encoder
                .write_image(
                    rgba.as_raw(),
                    rgba.width(),
                    rgba.height(),
                    image::ExtendedColorType::Rgba8,
                )
                .map_err(|e| JobError::EngineFailed {
                    message: format!("AVIF encoding failed: {e}"),
                })?;
            writer.flush().map_err(|e| JobError::EngineFailed {
                message: format!("failed to flush AVIF staging file: {e}"),
            })?;
        }
        ImageFormat::WebP => {
            let file = fs::File::create(staging_path).map_err(|e| JobError::EngineFailed {
                message: format!("failed to create staging file: {e}"),
            })?;
            let mut writer = BufWriter::new(file);
            img.write_to(&mut writer, ImageFormat::WebP)
                .map_err(|e| JobError::EngineFailed {
                    message: format!("WebP encoding failed: {e}"),
                })?;
            writer.flush().map_err(|e| JobError::EngineFailed {
                message: format!("failed to flush WebP staging file: {e}"),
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

fn optimize_png_data(data: &[u8], strip_metadata: bool) -> Result<Vec<u8>, JobError> {
    let mut options = OxipngOptions::from_preset(2);
    if strip_metadata {
        options.strip = OxipngStripChunks::All;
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

struct ImageValidator {
    expected_target: ImageTarget,
}

impl OutputValidator for ImageValidator {
    fn validate(&self, staged_path: &Path) -> Result<(), EngineError> {
        let meta = fs::symlink_metadata(staged_path).map_err(EngineError::Io)?;
        if !meta.file_type().is_file() || meta.len() == 0 {
            return Err(EngineError::ValidationFailed {
                message: format!(
                    "staged output is empty or not a regular file: {}",
                    staged_path.display()
                ),
            });
        }

        match self.expected_target {
            ImageTarget::Heic => {
                let mut f = fs::File::open(staged_path).map_err(EngineError::Io)?;
                let mut header = [0u8; 16];
                let n = f.read(&mut header).map_err(EngineError::Io)?;
                if n < 12 || &header[4..8] != b"ftyp" {
                    return Err(EngineError::ValidationFailed {
                        message: format!(
                            "staged file {} is not a valid HEIC/ISOBMFF container",
                            staged_path.display()
                        ),
                    });
                }
                Ok(())
            }
            ImageTarget::Raster(expected) => {
                let mut reader = ImageReader::open(staged_path)
                    .map_err(|e| EngineError::ValidationFailed {
                        message: format!(
                            "failed to open staged output {}: {}",
                            staged_path.display(),
                            e
                        ),
                    })?
                    .with_guessed_format()
                    .map_err(|e| EngineError::ValidationFailed {
                        message: format!(
                            "failed to detect format of staged output {}: {}",
                            staged_path.display(),
                            e
                        ),
                    })?;

                let mut limits = Limits::default();
                limits.max_image_width = Some(MAX_IMAGE_DIMENSION);
                limits.max_image_height = Some(MAX_IMAGE_DIMENSION);
                limits.max_alloc = Some(MAX_ALLOC_BYTES);
                reader.limits(limits);

                if let Some(detected) = reader.format()
                    && detected != expected
                {
                    return Err(EngineError::ValidationFailed {
                        message: format!(
                            "staged output format mismatch for {}: expected {:?}, detected {:?}",
                            staged_path.display(),
                            expected,
                            detected
                        ),
                    });
                }
                if expected == ImageFormat::Avif || reader.format() == Some(ImageFormat::Avif) {
                    let bytes = fs::read(staged_path).map_err(EngineError::Io)?;
                    let (w, h) = parse_avif_dimensions(&bytes).ok_or_else(|| {
                        EngineError::ValidationFailed {
                            message: format!(
                                "failed to parse AVIF spatial extents for {}",
                                staged_path.display()
                            ),
                        }
                    })?;
                    if w == 0 || h == 0 {
                        return Err(EngineError::ValidationFailed {
                            message: format!("staged AVIF output has zero dimensions: {w}x{h}"),
                        });
                    }
                } else {
                    let decoded = reader.decode().map_err(|e| EngineError::ValidationFailed {
                        message: format!(
                            "failed to decode staged output {}: {}",
                            staged_path.display(),
                            e
                        ),
                    })?;

                    if decoded.width() == 0 || decoded.height() == 0 {
                        return Err(EngineError::ValidationFailed {
                            message: format!(
                                "staged output {} has zero dimensions: {}x{}",
                                staged_path.display(),
                                decoded.width(),
                                decoded.height()
                            ),
                        });
                    }
                }
                Ok(())
            }
        }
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
            (ConvertFormat::Avif, ImageFormat::Avif, "avif"),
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
                "failed converting to {:?}",
                target_fmt
            );
            assert_eq!(result.outputs.len(), 1);
            let out_file = &result.outputs[0];
            assert!(out_file.exists());

            let reader = ImageReader::open(out_file)
                .unwrap()
                .with_guessed_format()
                .unwrap();
            assert_eq!(reader.format(), Some(expected_image_fmt));
            let (w, h) = if expected_image_fmt == ImageFormat::Avif {
                let bytes = fs::read(out_file).unwrap();
                parse_avif_dimensions(&bytes).expect("valid AVIF dimensions")
            } else {
                reader.into_dimensions().unwrap()
            };
            assert_eq!((w, h), (12, 12));
        }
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
        let temp = tempdir().unwrap();
        let input = create_test_image(temp.path(), "compress.jpg", ImageFormat::Jpeg, 16, 16);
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

        assert_eq!(result.status, JobStatus::Completed);
        let out_file = &result.outputs[0];
        assert!(out_file.exists());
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
    async fn test_convert_png_to_heic_and_heic_to_png() {
        if !crate::heif::is_heif_supported() {
            eprintln!("Skipping HEIC test: libheif not available on this platform");
            return;
        }
        let temp = tempdir().unwrap();
        let input_png = create_test_image(temp.path(), "source.png", ImageFormat::Png, 16, 16);
        let out_dir = temp.path().join("out_heic");
        fs::create_dir_all(&out_dir).unwrap();

        let backend = ImageBackend::new();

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
}
