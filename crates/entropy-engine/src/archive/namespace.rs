use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Component, Path, PathBuf};

use unicode_normalization::UnicodeNormalization;

use super::limits::METADATA_LIMIT;
use super::{ArchiveError, ArchiveLimits};

/// Sanitizes an archive entry path, enforcing strict relativity, NFC normalization,
/// and rejecting path traversal, Windows drive prefixes, colons, backslashes, NUL,
/// and Windows reserved device names.
pub fn validate_entry_path(raw: &str) -> Result<PathBuf, ArchiveError> {
    // 1. NFC Unicode normalization
    let normalized: String = raw.nfc().collect();
    if normalized.is_empty() {
        return Err(ArchiveError::PathTraversal(PathBuf::from(raw)));
    }

    // 2. Reject NUL byte
    if normalized.contains('\0') {
        return Err(ArchiveError::Security("NUL byte in path".to_string()));
    }

    // 3. Reject Windows backslash separator
    if normalized.contains('\\') {
        return Err(ArchiveError::Security(
            "Windows backslash separator in path".to_string(),
        ));
    }

    // 4. Reject colon (Windows drive prefix or NTFS Alternate Data Streams)
    if normalized.contains(':') {
        return Err(ArchiveError::Security(
            "Colon character in path (Windows drive prefix or stream)".to_string(),
        ));
    }

    let p = Path::new(&normalized);

    // 5. Reject absolute paths
    if p.is_absolute() || normalized.starts_with('/') {
        return Err(ArchiveError::PathTraversal(p.to_path_buf()));
    }

    // 6. Inspect each component
    let mut clean = PathBuf::new();
    for comp in p.components() {
        match comp {
            Component::Normal(c) => {
                let name = c.to_string_lossy();
                // Check for Windows reserved device names
                if is_windows_reserved_device(&name) {
                    return Err(ArchiveError::Security(format!(
                        "Windows reserved device name: {name}"
                    )));
                }
                clean.push(c);
            }
            Component::CurDir => continue,
            Component::ParentDir => {
                return Err(ArchiveError::PathTraversal(p.to_path_buf()));
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(ArchiveError::PathTraversal(p.to_path_buf()));
            }
        }
    }

    if clean.as_os_str().is_empty() {
        return Err(ArchiveError::PathTraversal(p.to_path_buf()));
    }

    Ok(clean)
}

/// Checks if a filename (or stem) matches a Windows reserved device name.
fn is_windows_reserved_device(name: &str) -> bool {
    let stem = if let Some(idx) = name.find('.') {
        &name[..idx]
    } else {
        name
    };

    let reserved = [
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
        "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];

    reserved.iter().any(|&r| stem.eq_ignore_ascii_case(r))
}

/// Verifies that no directory ancestor between `staging_root` and `rel_path` is a symlink
/// (or a non-directory). Directory entries also check `rel_path` itself.
fn verify_no_parent_symlinks(
    staging_root: &Path,
    rel_path: &Path,
    include_self: bool,
) -> Result<(), ArchiveError> {
    let mut current = staging_root.to_path_buf();
    let checked = if include_self {
        Some(rel_path)
    } else {
        rel_path.parent()
    };
    if let Some(parent) = checked {
        for comp in parent.components() {
            if let Component::Normal(c) = comp {
                current.push(c);
                // `exists()` follows links and would miss a dangling symlink.
                let meta = match fs::symlink_metadata(&current) {
                    Ok(meta) => meta,
                    Err(error) if error.kind() == io::ErrorKind::NotFound => break,
                    Err(error) => return Err(ArchiveError::Io(error)),
                };
                if meta.file_type().is_symlink() {
                    return Err(ArchiveError::Security(format!(
                        "Parent symlink traversal detected at {}",
                        current.display()
                    )));
                }
                if !meta.file_type().is_dir() {
                    return Err(ArchiveError::Security(format!(
                        "Parent path component is not a directory: {}",
                        current.display()
                    )));
                }
            }
        }
    }
    Ok(())
}

/// Create the parent directories of an extracted member and the member file itself,
/// refusing symlinked ancestors and never following a symlink at the final component.
pub(super) fn create_extracted_file(
    staging_root: &Path,
    rel_path: &Path,
) -> Result<File, ArchiveError> {
    verify_no_parent_symlinks(staging_root, rel_path, false)?;
    let target = staging_root.join(rel_path);
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    // Re-check after creation so nothing raced a symlink into the staging tree.
    verify_no_parent_symlinks(staging_root, rel_path, false)?;
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
    }
    Ok(options.open(target)?)
}

/// Create an extracted directory member, refusing symlinked ancestors or targets.
pub(super) fn create_extracted_dir(
    staging_root: &Path,
    rel_path: &Path,
) -> Result<(), ArchiveError> {
    verify_no_parent_symlinks(staging_root, rel_path, true)?;
    fs::create_dir_all(staging_root.join(rel_path))?;
    verify_no_parent_symlinks(staging_root, rel_path, true)
}

#[derive(Default)]
pub(super) struct Namespace {
    // (directory, explicitly present). Implicit ancestors consume the same quota.
    paths: HashMap<PathBuf, (bool, bool)>,
    name_bytes: u64,
}
impl Namespace {
    pub(super) fn insert(
        &mut self,
        raw: &str,
        directory: bool,
        limits: &ArchiveLimits,
    ) -> Result<PathBuf, ArchiveError> {
        if raw.len() > 4096 {
            return Err(ArchiveError::QuotaExceeded(
                "archive path exceeds 4096 bytes".into(),
            ));
        }
        let path = validate_entry_path(raw)?;
        if path.components().count() > 128 {
            return Err(ArchiveError::QuotaExceeded(
                "archive path exceeds 128 components".into(),
            ));
        }
        let mut ancestors: Vec<_> = path
            .ancestors()
            .skip(1)
            .filter(|p| !p.as_os_str().is_empty())
            .collect();
        ancestors.reverse();
        for ancestor in ancestors {
            self.add(ancestor, true, false, limits)?;
        }
        self.add(&path, directory, true, limits)?;
        Ok(path)
    }
    fn add(
        &mut self,
        path: &Path,
        directory: bool,
        explicit: bool,
        limits: &ArchiveLimits,
    ) -> Result<(), ArchiveError> {
        if let Some((old_directory, old_explicit)) = self.paths.get_mut(path) {
            if !*old_directory || !directory || (explicit && *old_explicit) {
                return Err(ArchiveError::DuplicateEntry(path.to_path_buf()));
            }
            *old_explicit |= explicit;
            return Ok(());
        }
        if self.paths.len() as u64 >= limits.max_files {
            return Err(ArchiveError::QuotaExceeded(
                "archive namespace exceeds entry limit".into(),
            ));
        }
        self.name_bytes = self
            .name_bytes
            .saturating_add(path.as_os_str().len() as u64);
        if self.name_bytes > METADATA_LIMIT {
            return Err(ArchiveError::QuotaExceeded(
                "archive namespace exceeds memory budget".into(),
            ));
        }
        self.paths.insert(path.to_path_buf(), (directory, explicit));
        Ok(())
    }
}
