use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use entropy_core::capabilities::OperationId;
use entropy_core::detection::{FileKind, detect_file};
use entropy_core::jobs::{ConvertFormat, JobError};
use image::{ImageFormat, ImageReader};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageTarget {
    Raster(ImageFormat),
    Heic,
}

pub(super) fn convert_format_to_image_target(
    format: ConvertFormat,
) -> Result<ImageTarget, JobError> {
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

pub(super) fn is_supported_image_format(format: ConvertFormat) -> bool {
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

pub(super) fn is_image_path(path: &Path) -> bool {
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

pub(super) fn convert_format_extension(format: ConvertFormat) -> &'static str {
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

pub(super) fn detect_input_target(path: &Path) -> Result<ImageTarget, JobError> {
    if is_heic_file(path) {
        return Ok(ImageTarget::Heic);
    }
    detect_input_format(path).map(ImageTarget::Raster)
}

pub(super) fn image_target_extension(target: ImageTarget) -> &'static str {
    match target {
        ImageTarget::Heic => "heic",
        ImageTarget::Raster(format) => image_format_extension(format),
    }
}

pub(super) fn detect_input_format(path: &Path) -> Result<ImageFormat, JobError> {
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

pub(super) fn is_heic_file(path: &Path) -> bool {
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
