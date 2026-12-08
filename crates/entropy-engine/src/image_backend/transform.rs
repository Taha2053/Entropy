use std::borrow::Cow;

use entropy_core::jobs::{CropOptions, JobError, ResizeOptions, RotateAngle, RotateOptions};
use fast_image_resize::images::{Image, ImageRef};
use fast_image_resize::{PixelType, Resizer};
use image::{DynamicImage, GrayAlphaImage, GrayImage, RgbImage, RgbaImage};

use super::decode::{MAX_IMAGE_DIMENSION, checked_image_bytes};

pub(super) fn compute_resize_dimensions(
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

pub(super) fn resize_image(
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

pub(super) fn apply_crop(img: &DynamicImage, opts: &CropOptions) -> Result<DynamicImage, JobError> {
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

pub(super) fn apply_rotate(img: &DynamicImage, opts: &RotateOptions) -> DynamicImage {
    match opts.angle {
        RotateAngle::Cw90 => img.rotate90(),
        RotateAngle::Rotate180 => img.rotate180(),
        RotateAngle::Ccw90 => img.rotate270(),
    }
}

#[cfg(test)]
mod tests;
