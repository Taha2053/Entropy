use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use entropy_core::jobs::{CollisionPolicy, JobError, OutputLocation, OutputSpec};

use crate::output::OutputTransaction;

/// Check whether a path represents a PDF by extension or bounded content sniffing.
pub(super) fn is_pdf_path(path: &Path) -> bool {
    if let Some(ext) = path.extension().and_then(|e| e.to_str())
        && ext.eq_ignore_ascii_case("pdf")
    {
        return true;
    }

    if let Ok(mut f) = File::open(path) {
        let mut buf = [0u8; 1024];
        if let Ok(n) = f.read(&mut buf) {
            return buf[..n].windows(5).any(|w| w == b"%PDF-");
        }
    }

    false
}

/// Check if two paths refer to the exact same file on disk.
pub(super) fn paths_refer_to_same_file(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}

/// Create an output transaction enforcing early collision detection and source != destination protection.
pub(super) fn create_output_transaction(
    dest: &Path,
    input: &Path,
    collision: CollisionPolicy,
) -> Result<OutputTransaction, JobError> {
    if dest.exists() || paths_refer_to_same_file(dest, input) {
        match collision {
            CollisionPolicy::Fail | CollisionPolicy::Skip => {
                return Err(JobError::OutputCollision {
                    path: dest.to_path_buf(),
                });
            }
            CollisionPolicy::AutoRename => {}
        }
    }

    let is_same = paths_refer_to_same_file(dest, input);
    if is_same && collision == CollisionPolicy::AutoRename {
        OutputTransaction::new(dest, CollisionPolicy::AutoRename).map_err(JobError::from)
    } else {
        OutputTransaction::new_with_source(dest, input, collision).map_err(JobError::from)
    }
}

/// Resolve destination path from `OutputSpec`, avoiding `source == destination` collisions.
pub(super) fn resolve_output_path(
    input: &Path,
    output_spec: &OutputSpec,
    target_ext: Option<&str>,
    custom_stem: Option<&str>,
) -> Result<PathBuf, JobError> {
    let dir = match &output_spec.location {
        OutputLocation::SameDirectory => input
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf(),
        OutputLocation::Directory(dir) => {
            if !dir.is_absolute() {
                return Err(JobError::InvalidRequest {
                    message: format!("output directory must be absolute: {}", dir.display()),
                });
            }
            dir.clone()
        }
    };

    let orig_stem = match custom_stem {
        Some(s) => s.to_string(),
        None => input
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("output")
            .to_string(),
    };

    let new_stem = format!(
        "{}{}{}",
        output_spec.naming.prefix, orig_stem, output_spec.naming.suffix
    );

    let ext = if output_spec.naming.use_new_extension {
        target_ext
            .or_else(|| input.extension().and_then(|s| s.to_str()))
            .unwrap_or("pdf")
    } else {
        input
            .extension()
            .and_then(|s| s.to_str())
            .or(target_ext)
            .unwrap_or("pdf")
    };

    let file_name = format!("{new_stem}.{ext}");
    let candidate = dir.join(&file_name);

    // If destination path exists or refers to input and CollisionPolicy is AutoRename, resolve next suffix early
    if output_spec.collision == CollisionPolicy::AutoRename
        && (candidate.exists() || paths_refer_to_same_file(&candidate, input))
    {
        for i in 1..=10000 {
            let next_name = format!("{new_stem} ({i}).{ext}");
            let next_path = dir.join(next_name);
            if !next_path.exists() && !paths_refer_to_same_file(&next_path, input) {
                return Ok(next_path);
            }
        }
    }

    Ok(candidate)
}

#[cfg(test)]
mod tests;
