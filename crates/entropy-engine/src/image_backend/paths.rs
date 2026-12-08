use std::path::{Path, PathBuf};

use entropy_core::jobs::{JobError, OutputLocation, OutputSpec};

fn split_stem_and_ext(file_name: &str) -> (&str, Option<&str>) {
    match file_name.rfind('.') {
        Some(idx) if idx > 0 => (&file_name[..idx], Some(&file_name[idx + 1..])),
        _ => (file_name, None),
    }
}

pub(super) fn resolve_destination_path(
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

pub(super) fn paths_refer_to_same_file(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}
