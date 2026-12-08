use std::path::{Path, PathBuf};

use entropy_core::jobs::{OutputLocation, OutputSpec};

use crate::EngineError;

/// Determine the target destination path adhering to [`OutputSpec`].
pub fn resolve_destination_path(
    input: &Path,
    output_spec: &OutputSpec,
    target_ext: Option<&str>,
) -> Result<PathBuf, EngineError> {
    let parent = match &output_spec.location {
        OutputLocation::SameDirectory => {
            input
                .parent()
                .ok_or_else(|| EngineError::InvalidOutputDestination {
                    reason: format!("input has no parent directory: {}", input.display()),
                })?
        }
        OutputLocation::Directory(dir) => dir.as_path(),
    };

    let stem = input.file_stem().and_then(|s| s.to_str()).ok_or_else(|| {
        EngineError::InvalidOutputDestination {
            reason: format!("input has no valid filename stem: {}", input.display()),
        }
    })?;

    let ext = if output_spec.naming.use_new_extension {
        target_ext.or_else(|| input.extension().and_then(|e| e.to_str()))
    } else {
        input.extension().and_then(|e| e.to_str()).or(target_ext)
    };

    let filename = match ext {
        Some(e) if !e.is_empty() => format!(
            "{}{}{}.{}",
            output_spec.naming.prefix, stem, output_spec.naming.suffix, e
        ),
        _ => format!(
            "{}{}{}",
            output_spec.naming.prefix, stem, output_spec.naming.suffix
        ),
    };

    Ok(parent.join(filename))
}

#[cfg(test)]
mod tests;
