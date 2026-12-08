use std::fs;
use std::path::{Path, PathBuf};

use entropy_core::capabilities::OperationId;
use entropy_core::jobs::{CollisionPolicy, JobError, OutputSpec};
use tokio_util::sync::CancellationToken;

use crate::output::OutputTransaction;
use crate::process::ProcessRunner;

use super::check_cancelled;
use super::decode::load_image_with_limits;
use super::format::detect_input_target;
use super::paths::{paths_refer_to_same_file, resolve_destination_path};
use super::svg::is_svg_file;
use super::validator::ImageValidator;

/// Container types whose EXIF block can be rewritten without touching pixels.
/// WebP is excluded: the writer produced undecodable lossless WebP in tests.
pub(super) fn exif_file_type(path: &Path) -> Option<little_exif::filetype::FileExtension> {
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
pub(super) fn edit_image_metadata(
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

pub(super) fn inspect_single_image(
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

#[cfg(test)]
mod tests;
