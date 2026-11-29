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

    const PNG: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52,
    ];
    const JPEG: &[u8] = &[0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, 0x4A, 0x46, 0x49, 0x46];

    fn wheel_items(files: &[DetectedFile]) -> Vec<usize> {
        use entropy_core::capabilities::{WheelCategory, wheel_items_for_category};
        [
            WheelCategory::Conversion,
            WheelCategory::ProcessingTools,
            WheelCategory::FileActions,
        ]
        .map(|category| wheel_items_for_category(category, files, &[]).len())
        .to_vec()
    }

    #[test]
    fn png_and_jpeg_selection_gets_no_wheel_but_a_misnamed_png_pair_does() {
        let directory = tempfile::tempdir().unwrap();
        let write = |name: &str, bytes: &[u8]| {
            let path = directory.path().join(name);
            std::fs::write(&path, bytes).unwrap();
            path
        };
        let png = write("photo.png", PNG);
        let jpeg = write("photo.jpg", JPEG);
        let png_named_jpg = write("misnamed.jpg", PNG);

        let mixed = detect_files(&[png.clone(), jpeg.clone()]);
        assert_eq!(mixed.len(), 2);
        assert_eq!(wheel_items(&mixed), vec![0, 0, 0]);
        let reversed = detect_files(&[jpeg, png.clone()]);
        assert_eq!(wheel_items(&reversed), vec![0, 0, 0]);

        let same = detect_files(&[png.clone(), png_named_jpg]);
        assert_eq!(same.len(), 2);
        let single = detect_files(&[png]);
        assert!(wheel_items(&single).iter().all(|count| *count > 0));
        assert_eq!(wheel_items(&same), wheel_items(&single));
    }
}
