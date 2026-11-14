// SPDX-License-Identifier: AGPL-3.0-or-later
//! Process-isolated HEIF/AVIF adapters. Native codecs never load into the GUI.

use std::collections::HashSet;
use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io::{BufReader, Read};
use std::ops::Range;
use std::path::Path;
use std::time::Duration;

use entropy_core::jobs::{CompressionMode, JobError};
use image::{DynamicImage, ImageDecoder, ImageEncoder, ImageFormat, ImageReader};
use tokio_util::sync::CancellationToken;

use crate::bundle::{EngineBundle, EngineKind};
use crate::image_backend::{MAX_ENCODED_IMAGE_BYTES, checked_image_bytes, image_limits};
use crate::process::{ProcessRunner, ProcessSpec, private_tempdir};

#[derive(Clone, Copy)]
pub enum HeifFormat {
    Heic,
    Avif,
}

#[derive(Clone, Copy)]
pub struct HeifEncoding {
    pub format: HeifFormat,
    pub compression: CompressionMode,
}

fn invalid(message: impl Into<String>) -> JobError {
    JobError::ValidationFailed {
        message: message.into(),
    }
}

fn io_error(error: std::io::Error) -> JobError {
    JobError::EngineFailed {
        message: error.to_string(),
    }
}

fn check_cancelled(token: &CancellationToken) -> Result<(), JobError> {
    if token.is_cancelled() {
        Err(JobError::Cancelled)
    } else {
        Ok(())
    }
}

pub fn is_heif_supported(bundle: &EngineBundle) -> bool {
    bundle.get_path(EngineKind::HeifDecoder).is_some()
        && bundle.get_path(EngineKind::HeifEncoder).is_some()
}

#[derive(Clone, Copy)]
struct BmffBox {
    kind: [u8; 4],
    payload: usize,
    end: usize,
}

// No recursive descent: only root -> meta -> iinf -> infe are needed.
fn boxes(data: &[u8], region: Range<usize>) -> Result<Vec<BmffBox>, JobError> {
    if region.start > region.end || region.end > data.len() {
        return Err(invalid("invalid HEIF box region"));
    }
    let mut result = Vec::new();
    let mut position = region.start;
    while position < region.end {
        if result.len() == 65_536 || region.end - position < 8 {
            return Err(invalid("HEIF box count or header exceeds bounds"));
        }
        let header = &data[position..region.end];
        let size = u32::from_be_bytes(header[..4].try_into().unwrap());
        let (size, header_length) = match size {
            0 => (region.end - position, 8),
            1 if header.len() >= 16 => (
                usize::try_from(u64::from_be_bytes(header[8..16].try_into().unwrap()))
                    .map_err(|_| invalid("HEIF box size exceeds address space"))?,
                16,
            ),
            1 => return Err(invalid("truncated HEIF extended box size")),
            size => (size as usize, 8),
        };
        let end = position
            .checked_add(size)
            .filter(|end| size >= header_length && *end <= region.end)
            .ok_or_else(|| invalid("HEIF box extends beyond its parent"))?;
        result.push(BmffBox {
            kind: header[4..8].try_into().unwrap(),
            payload: position + header_length,
            end,
        });
        position = end;
    }
    Ok(result)
}

fn unique_box(entries: &[BmffBox], kind: &[u8; 4]) -> Result<BmffBox, JobError> {
    let mut matches = entries.iter().filter(|entry| &entry.kind == kind);
    let first = matches
        .next()
        .copied()
        .ok_or_else(|| invalid("missing required HEIF metadata box"))?;
    if matches.next().is_some() {
        return Err(invalid("ambiguous duplicate HEIF metadata box"));
    }
    Ok(first)
}

/// heif-convert decodes every visible top-level item, not necessarily the primary.
/// Hide other items in the private copy without relocating payloads/references.
fn select_primary_image(data: &mut [u8]) -> Result<(), JobError> {
    let root = boxes(data, 0..data.len())?;
    let meta = unique_box(&root, b"meta")?;
    let header = &data[meta.payload..meta.end];
    if header.len() < 4 || header[0] != 0 {
        return Err(invalid("unsupported HEIF meta box version"));
    }
    let children = boxes(data, meta.payload + 4..meta.end)?;
    // Bound every declared image/tile before the isolated native process can
    // allocate a decoder canvas. Derived grids also carry an ispe property.
    let properties = unique_box(&children, b"iprp")?;
    let properties = boxes(data, properties.payload..properties.end)?;
    let container = unique_box(&properties, b"ipco")?;
    let properties = boxes(data, container.payload..container.end)?;
    let mut spatial_extents = 0;
    let mut declared_bytes = 0u64;
    for property in properties
        .iter()
        .filter(|property| property.kind == *b"ispe")
    {
        let value = &data[property.payload..property.end];
        if value.len() != 12 || value[..4] != [0; 4] {
            return Err(invalid("invalid HEIF spatial extent property"));
        }
        let width = u32::from_be_bytes(value[4..8].try_into().unwrap());
        let height = u32::from_be_bytes(value[8..12].try_into().unwrap());
        declared_bytes = declared_bytes
            .checked_add(checked_image_bytes(width, height, 4)?)
            .filter(|bytes| *bytes <= crate::image_backend::MAX_ALLOC_BYTES)
            .ok_or_else(|| invalid("HEIF aggregate image/tile extents exceed bounds"))?;
        spatial_extents += 1;
    }
    if spatial_extents == 0 {
        return Err(invalid("HEIF has no bounded image spatial extents"));
    }
    let primary = unique_box(&children, b"pitm")?;
    let value = &data[primary.payload..primary.end];
    let primary_id = match value {
        [0, _, _, _, a, b, ..] => u32::from(u16::from_be_bytes([*a, *b])),
        [1, _, _, _, a, b, c, d, ..] => u32::from_be_bytes([*a, *b, *c, *d]),
        _ => return Err(invalid("invalid HEIF primary item box")),
    };
    let info = unique_box(&children, b"iinf")?;
    let value = &data[info.payload..info.end];
    let (count, offset) = match value {
        [0, _, _, _, a, b, ..] => (u32::from(u16::from_be_bytes([*a, *b])), 6),
        [1, _, _, _, a, b, c, d, ..] => (u32::from_be_bytes([*a, *b, *c, *d]), 8),
        _ => return Err(invalid("unsupported HEIF item information version")),
    };
    if count == 0 || count > 65_536 {
        return Err(invalid("HEIF item count exceeds bounds"));
    }
    let entries = boxes(data, info.payload + offset..info.end)?;
    if entries.len() != count as usize {
        return Err(invalid("HEIF item count does not match item information"));
    }
    let mut ids = HashSet::with_capacity(entries.len());
    let mut found_primary = false;
    for entry in entries {
        if entry.kind != *b"infe" {
            return Err(invalid("invalid HEIF item information entry"));
        }
        let value = &data[entry.payload..entry.end];
        let id = match value {
            [2, _, _, _, a, b, ..] => u32::from(u16::from_be_bytes([*a, *b])),
            [3, _, _, _, a, b, c, d, ..] => u32::from_be_bytes([*a, *b, *c, *d]),
            _ => return Err(invalid("unsupported HEIF item entry version")),
        };
        if !ids.insert(id) {
            return Err(invalid("duplicate HEIF item identifier"));
        }
        if id == primary_id {
            if value[3] & 1 != 0 {
                return Err(invalid("HEIF primary image is hidden"));
            }
            found_primary = true;
        } else {
            data[entry.payload + 3] |= 1;
        }
    }
    if !found_primary {
        return Err(invalid("HEIF primary item is absent from the item index"));
    }
    Ok(())
}

fn private_file(path: &Path) -> Result<File, JobError> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path).map_err(io_error)
}

pub fn decode_heic_file(
    runner: &ProcessRunner,
    path: &Path,
    cancellation: &CancellationToken,
) -> Result<DynamicImage, JobError> {
    check_cancelled(cancellation)?;
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let mut file = options.open(path).map_err(io_error)?;
    let metadata = file.metadata().map_err(io_error)?;
    if !metadata.is_file() || metadata.len() > MAX_ENCODED_IMAGE_BYTES {
        return Err(invalid(
            "HEIF input must be a regular file within the encoded size limit",
        ));
    }
    let mut data = Vec::new();
    (&mut file)
        .take(MAX_ENCODED_IMAGE_BYTES + 1)
        .read_to_end(&mut data)
        .map_err(io_error)?;
    if data.len() as u64 != metadata.len()
        || data.len() as u64 > MAX_ENCODED_IMAGE_BYTES
        || file.metadata().map_err(io_error)?.modified().ok() != metadata.modified().ok()
    {
        return Err(invalid("HEIF input changed during staging"));
    }
    check_cancelled(cancellation)?;
    select_primary_image(&mut data)?;
    let temp = private_tempdir("entropy-heif-").map_err(io_error)?;
    let input = temp.path().join("input.heif");
    {
        use std::io::Write;
        private_file(&input)?.write_all(&data).map_err(io_error)?;
    }
    drop(data);
    let png = temp.path().join("primary.png");
    let spec = ProcessSpec::new(
        EngineKind::HeifDecoder,
        [
            OsString::from("--quiet"),
            OsString::from("--strict"),
            input.into_os_string(),
            png.as_os_str().to_owned(),
        ],
    )
    .wall_timeout(Duration::from_secs(90))
    .output_file_limit(MAX_ENCODED_IMAGE_BYTES);
    runner
        .run_blocking(spec, cancellation.clone(), None)
        .map_err(JobError::from)?;
    check_cancelled(cancellation)?;
    // Exactly one known output. Never guess among a collection's PNG files.
    let file = File::open(&png).map_err(io_error)?;
    let metadata = file.metadata().map_err(io_error)?;
    if !metadata.is_file() || metadata.len() > MAX_ENCODED_IMAGE_BYTES {
        return Err(invalid("HEIF interchange PNG exceeds encoded bounds"));
    }
    let mut reader = ImageReader::with_format(BufReader::new(file), ImageFormat::Png);
    reader.limits(image_limits());
    let decoder = reader
        .into_decoder()
        .map_err(|error| invalid(error.to_string()))?;
    let (width, height) = decoder.dimensions();
    checked_image_bytes(
        width,
        height,
        u64::from(decoder.color_type().bytes_per_pixel()).max(4),
    )?;
    let image = DynamicImage::from_decoder(decoder).map_err(|error| invalid(error.to_string()))?;
    check_cancelled(cancellation)?;
    // heif-convert already applies HEIF transformations; do not apply EXIF twice.
    Ok(image)
}

pub fn encode_heic_file(
    runner: &ProcessRunner,
    encoding: HeifEncoding,
    rgba: &[u8],
    width: u32,
    height: u32,
    destination: &Path,
    cancellation: &CancellationToken,
) -> Result<(), JobError> {
    check_cancelled(cancellation)?;
    if rgba.len() as u64 != checked_image_bytes(width, height, 4)? {
        return Err(invalid("HEIF RGBA buffer size mismatch"));
    }
    let temp = private_tempdir("entropy-heif-").map_err(io_error)?;
    let png = temp.path().join("input.png");
    image::codecs::png::PngEncoder::new(private_file(&png)?)
        .write_image(rgba, width, height, image::ExtendedColorType::Rgba8)
        .map_err(|error| invalid(error.to_string()))?;
    check_cancelled(cancellation)?;
    // Pin the reviewed plugin and its documented threading parameters. The
    // x265 passthrough prefix is documented by heif-enc 1.17.6; AOM exposes
    // "threads" and "lossless-alpha" as libheif encoder parameters.
    let mut args: Vec<OsString> = match encoding.format {
        HeifFormat::Avif => [
            "-A",
            "-e",
            "aom",
            "-p",
            "threads=2",
            "-p",
            "lossless-alpha=true",
        ]
        .into_iter()
        .map(OsString::from)
        .collect(),
        HeifFormat::Heic => [
            "-e",
            "x265",
            "-p",
            "x265:pools=2",
            "-p",
            "x265:frame-threads=1",
        ]
        .into_iter()
        .map(OsString::from)
        .collect(),
    };
    match encoding.compression {
        CompressionMode::Lossless => args.extend([
            OsString::from("-L"),
            OsString::from("-p"),
            OsString::from("chroma=444"),
            OsString::from("--matrix_coefficients=0"),
        ]),
        CompressionMode::Lossy { quality } if (1..=100).contains(&quality) => {
            args.extend([OsString::from("-q"), OsString::from(quality.to_string())]);
        }
        CompressionMode::Lossy { .. } => {
            return Err(invalid("HEIF quality must be between 1 and 100"));
        }
    }
    args.extend([
        OsString::from("-o"),
        destination.as_os_str().to_owned(),
        png.into_os_string(),
    ]);
    let spec = ProcessSpec::new(EngineKind::HeifEncoder, args)
        .wall_timeout(Duration::from_secs(90))
        .output_file_limit(MAX_ENCODED_IMAGE_BYTES);
    runner
        .run_blocking(spec, cancellation.clone(), None)
        .map_err(JobError::from)?;
    check_cancelled(cancellation)
}
