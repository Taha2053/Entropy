use std::ffi::OsString;
use std::io::{Seek, Write};
use std::path::Path;

use entropy_core::jobs::{CompressionMode, JobError, OperationOptions, RotateAngle};
use image::{DynamicImage, ImageDecoder, ImageEncoder, ImageReader};
use tokio_util::sync::CancellationToken;

use crate::bundle::EngineKind;
use crate::process::{ProcessRunner, ProcessSpec};

use super::check_cancelled;
use super::decode::{MAX_ENCODED_IMAGE_BYTES, check_decoder_dimensions, image_limits};

pub(super) fn transform_jpeg(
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

#[cfg(test)]
mod tests;
