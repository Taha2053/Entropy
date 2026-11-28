// SPDX-License-Identifier: AGPL-3.0-or-later
//! Display metadata and bounded thumbnails for shelf rows.
//!
//! Everything here is display-only. The renderer receives names, details and
//! an icon name; the absolute path never leaves the native shelf.

use std::path::Path;

use entropy_core::wheel::format_file_size;
use entropy_desktop::desktop_trigger::paths::validate_local_paths;
use serde::Serialize;

/// Thumbnail edge in logical pixels (the row tile).
pub const TILE_PX: u32 = 40;
/// Thumbnails decode at most this many encoded bytes; larger images keep
/// their format icon so a shelf of huge photos stays responsive.
const MAX_THUMBNAIL_SOURCE_BYTES: u64 = 32 * 1024 * 1024;

/// Bundled format icons (`entropy-format-<name>-symbolic`).
const FORMAT_ICONS: &[&str] = &[
    "aac", "aiff", "avi", "avif", "bmp", "csv", "docx", "epub", "flac", "gif", "heic", "html",
    "jpeg", "m4a", "md", "mkv", "mov", "mp3", "mp4", "ods", "ogg", "opus", "pages", "pdf", "png",
    "pptx", "srt", "tar", "targz", "tiff", "tsv", "txt", "vtt", "wav", "webm", "webp", "wma",
    "wmv", "xlsx", "zip",
];

/// What a row shows. Built once when the item joins the shelf.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Display {
    pub name: String,
    /// Full path as text, for the row tooltip only (lossy for non-UTF-8 names).
    pub tooltip: String,
    pub detail: String,
    pub icon: String,
    pub is_dir: bool,
    /// Whether the renderer may request a decoded thumbnail.
    pub thumbnail: bool,
}

impl Display {
    pub fn of(path: &Path) -> Self {
        let is_dir = std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir());
        Self {
            name: path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.display().to_string()),
            tooltip: path.display().to_string(),
            detail: detail(path),
            icon: icon_name(path, is_dir),
            is_dir,
            thumbnail: !is_dir && is_thumbnail_candidate(path),
        }
    }
}

/// Lowercased extension folded onto a bundled format icon name, if one exists.
fn icon_extension(path: &Path) -> Option<String> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    let name = match ext.as_str() {
        "jpg" | "jfif" => "jpeg",
        "tif" => "tiff",
        "tgz" | "gz" => "targz",
        "ppt" | "pps" | "ppsx" | "odp" | "key" => "pptx",
        "doc" | "odt" | "rtf" | "rtfd" => "docx",
        "xls" => "xlsx",
        "htm" => "html",
        "markdown" => "md",
        "aif" => "aiff",
        "heif" => "heic",
        other => other,
    };
    FORMAT_ICONS.contains(&name).then(|| name.to_owned())
}

fn icon_name(path: &Path, is_dir: bool) -> String {
    if is_dir {
        return "entropy-folder-symbolic".to_owned();
    }
    match icon_extension(path) {
        Some(ext) => format!("entropy-format-{ext}-symbolic"),
        None => "entropy-file-symbolic".to_owned(),
    }
}

/// "PNG · 1.2 MB", "Folder", or just the size for extensionless files.
fn detail(path: &Path) -> String {
    let Ok(metadata) = std::fs::symlink_metadata(path) else {
        return "Unavailable".to_owned();
    };
    if metadata.is_dir() {
        return "Folder".to_owned();
    }
    let size = format_file_size(metadata.len());
    let size = if size.is_empty() {
        "Empty".to_owned()
    } else {
        size
    };
    match path.extension().and_then(|e| e.to_str()) {
        Some(ext) if !ext.is_empty() => format!("{} · {size}", ext.to_ascii_uppercase()),
        _ => size,
    }
}

fn is_thumbnail_candidate(path: &Path) -> bool {
    matches!(
        icon_extension(path).as_deref(),
        Some("png" | "jpeg" | "webp" | "gif" | "bmp" | "tiff")
    )
}

/// Bounded decode to an RGBA thumbnail no larger than `edge` on either side,
/// serialized as `width: u32 LE, height: u32 LE, RGBA bytes`. `None` keeps the
/// format icon.
///
/// The path is revalidated first: a cached shelf entry or wheel selection may
/// have changed since it was chosen.
pub fn decode_thumbnail(path: &Path, edge: u32) -> Option<Vec<u8>> {
    let validated = validate_local_paths(&[path.to_path_buf()]).ok()?;
    let path = validated.first()?;
    let metadata = std::fs::symlink_metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() > MAX_THUMBNAIL_SOURCE_BYTES {
        return None;
    }
    let mut reader = image::ImageReader::open(path)
        .ok()?
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(16_384);
    limits.max_image_height = Some(16_384);
    limits.max_alloc = Some(512 * 1024 * 1024);
    reader.limits(limits);
    let thumbnail = reader.decode().ok()?.thumbnail(edge, edge);
    let rgba = thumbnail.to_rgba8();
    let mut bytes = Vec::with_capacity(8 + rgba.as_raw().len());
    bytes.extend_from_slice(&rgba.width().to_le_bytes());
    bytes.extend_from_slice(&rgba.height().to_le_bytes());
    bytes.extend_from_slice(rgba.as_raw());
    Some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn extensions_fold_onto_bundled_icons() {
        assert_eq!(
            icon_name(&PathBuf::from("/a/photo.JPG"), false),
            "entropy-format-jpeg-symbolic"
        );
        assert_eq!(
            icon_name(&PathBuf::from("/a/x.tgz"), false),
            "entropy-format-targz-symbolic"
        );
        assert_eq!(
            icon_name(&PathBuf::from("/a/x.unknown"), false),
            "entropy-file-symbolic"
        );
        assert_eq!(
            icon_name(&PathBuf::from("/a/x"), false),
            "entropy-file-symbolic"
        );
        assert_eq!(
            icon_name(&PathBuf::from("/a/dir.png"), true),
            "entropy-folder-symbolic"
        );
    }

    #[test]
    fn only_raster_images_are_thumbnail_candidates() {
        assert!(is_thumbnail_candidate(Path::new("/a/x.png")));
        assert!(is_thumbnail_candidate(Path::new("/a/x.jpg")));
        assert!(!is_thumbnail_candidate(Path::new("/a/x.pdf")));
        assert!(!is_thumbnail_candidate(Path::new("/a/x.avif")));
    }

    #[test]
    fn detail_reports_folder_size_and_missing_files() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("note.txt");
        std::fs::write(&file, b"hello").unwrap();
        assert_eq!(detail(&file), "TXT · 5 B");
        assert_eq!(detail(dir.path()), "Folder");
        assert_eq!(detail(&dir.path().join("gone")), "Unavailable");
        let empty = dir.path().join("empty");
        std::fs::write(&empty, b"").unwrap();
        assert_eq!(detail(&empty), "Empty");
    }

    #[test]
    fn thumbnail_is_bounded_rgba_with_header() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("big.png");
        image::RgbaImage::from_pixel(400, 200, image::Rgba([10, 20, 30, 255]))
            .save(&path)
            .unwrap();
        let bytes = decode_thumbnail(&path, TILE_PX * 2).expect("decodes");
        let width = u32::from_le_bytes(bytes[0..4].try_into().unwrap());
        let height = u32::from_le_bytes(bytes[4..8].try_into().unwrap());
        assert_eq!((width, height), (TILE_PX * 2, TILE_PX));
        assert_eq!(bytes.len(), 8 + (width * height * 4) as usize);
    }
}
