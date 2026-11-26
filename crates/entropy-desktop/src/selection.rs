// SPDX-License-Identifier: AGPL-3.0-or-later
//! Content detection for explicit file selections. The daemon has no file-drop workspace.

use std::path::PathBuf;

use entropy_core::detection::{DetectedFile, DetectionError, detect_paths};

/// Detect the complete selection, never a silently accepted subset.
pub fn detect_selection(paths: &[PathBuf]) -> Result<Vec<DetectedFile>, Vec<DetectionError>> {
    let (files, errors) = detect_paths(paths);
    if errors.is_empty() {
        Ok(files)
    } else {
        Err(errors)
    }
}

/// Detect the complete selection, degrading to an empty selection on failure.
///
/// Trigger entry points must never surface a partial selection; an empty
/// result simply presents no wheel.
pub fn detect_files(paths: &[PathBuf]) -> Vec<DetectedFile> {
    detect_selection(paths).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unreadable_member_rejects_the_whole_selection() {
        let directory = tempfile::tempdir().unwrap();
        let existing = directory.path().join("existing.txt");
        std::fs::write(&existing, b"selected content").unwrap();
        let missing = directory.path().join("missing.txt");
        let errors = detect_selection(&[existing, missing.clone()]).unwrap_err();
        assert_eq!(errors.len(), 1);
        assert!(matches!(&errors[0], DetectionError::NotFound { path } if path == &missing));
    }

    #[test]
    fn detection_preserves_non_unicode_path_bytes() {
        #[cfg(unix)]
        let name = {
            use std::os::unix::ffi::OsStringExt;
            std::ffi::OsString::from_vec(b"selected-\xff.txt".to_vec())
        };
        #[cfg(windows)]
        let name = {
            use std::os::windows::ffi::OsStringExt;
            std::ffi::OsString::from_wide(&[0x73, 0xD800, 0x2E, 0x74])
        };
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(name);
        std::fs::write(&path, b"selected content").unwrap();
        let files = detect_selection(std::slice::from_ref(&path)).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, path);
    }
}
