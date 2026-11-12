//! Content-aware file detection.
//!
//! Reads bounded file headers (magic bytes) to determine the true type of a
//! file. Extension is only a fallback when content sniffing is inconclusive.

use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------
// FileKind
// ---------------------------------------------------------------------------

/// Broad category a file belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum FileKind {
    Image,
    Video,
    Audio,
    Pdf,
    Document,
    #[serde(
        alias = "Presentation",
        alias = "slide",
        alias = "presentation",
        alias = "Slides",
        alias = "slides"
    )]
    Slide,
    #[serde(alias = "spreadsheet", alias = "Spreadsheets", alias = "spreadsheets")]
    Spreadsheet,
    #[serde(alias = "subtitle", alias = "Subtitles", alias = "subtitles")]
    Subtitle,
    Archive,
    Directory,
    Unknown,
}

// ---------------------------------------------------------------------------
// DetectedFile
// ---------------------------------------------------------------------------

/// Result of successfully detecting a single filesystem entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetectedFile {
    pub path: PathBuf,
    pub kind: FileKind,
    /// MIME type string, e.g. `"image/png"` or `"application/octet-stream"`.
    pub mime: String,
    /// Byte size (0 for directories).
    pub size: u64,
}

// ---------------------------------------------------------------------------
// DetectionError
// ---------------------------------------------------------------------------

/// Errors that prevent detection of a single path.
#[derive(Debug, thiserror::Error)]
pub enum DetectionError {
    #[error("path does not exist: {}", path.display())]
    NotFound { path: PathBuf },

    #[error("permission denied: {}", path.display())]
    PermissionDenied { path: PathBuf },

    #[error("I/O error reading {}: {source}", path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    #[error("path is not a regular file or directory: {}", path.display())]
    NotFileOrDirectory { path: PathBuf },
}

// ---------------------------------------------------------------------------
// Constants
// ---------------------------------------------------------------------------

/// Maximum bytes read for magic-byte sniffing. The `infer` crate needs at most
/// a few hundred bytes; 8 KiB is generous and bounds memory for adversarial
/// files.
const SNIFF_LIMIT: usize = 8192;

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Detect the kind and MIME type of a single path.
///
/// Directories are returned as `FileKind::Directory` with MIME
/// `"inode/directory"`. Regular files are sniffed by content first; the
/// extension is used as a fallback only when content detection is
/// inconclusive.
pub fn detect_file(path: &Path) -> Result<DetectedFile, DetectionError> {
    let metadata = fs::symlink_metadata(path).map_err(|e| io_to_detection(path, e))?;

    if metadata.is_symlink() {
        // Follow symlinks: get the real metadata.
        let metadata = fs::metadata(path).map_err(|e| io_to_detection(path, e))?;
        return detect_with_metadata(path, &metadata);
    }

    detect_with_metadata(path, &metadata)
}

/// Detect every path in the slice, collecting successes and per-path errors.
pub fn detect_paths(paths: &[PathBuf]) -> (Vec<DetectedFile>, Vec<DetectionError>) {
    let mut files = Vec::with_capacity(paths.len());
    let mut errors = Vec::new();
    for p in paths {
        match detect_file(p) {
            Ok(f) => files.push(f),
            Err(e) => errors.push(e),
        }
    }
    (files, errors)
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

fn detect_with_metadata(
    path: &Path,
    metadata: &fs::Metadata,
) -> Result<DetectedFile, DetectionError> {
    if metadata.is_dir() {
        if let Some(ext) = path.extension().and_then(|e| e.to_str())
            && ext.eq_ignore_ascii_case("rtfd")
        {
            return Ok(DetectedFile {
                path: path.to_path_buf(),
                kind: FileKind::Document,
                mime: "application/x-rtfd".to_owned(),
                size: 0,
            });
        }
        return Ok(DetectedFile {
            path: path.to_path_buf(),
            kind: FileKind::Directory,
            mime: "inode/directory".to_owned(),
            size: 0,
        });
    }

    if !metadata.is_file() {
        return Err(DetectionError::NotFileOrDirectory {
            path: path.to_path_buf(),
        });
    }

    let size = metadata.len();

    // Read bounded header.
    let header = read_header(path)?;

    // 1. Content-first detection via magic bytes.
    if is_tiff(&header) {
        return Ok(DetectedFile {
            path: path.to_path_buf(),
            kind: FileKind::Image,
            mime: "image/tiff".to_owned(),
            size,
        });
    }

    if is_svg(&header) {
        return Ok(DetectedFile {
            path: path.to_path_buf(),
            kind: FileKind::Image,
            mime: "image/svg+xml".to_owned(),
            size,
        });
    }

    if is_heic(&header) {
        return Ok(DetectedFile {
            path: path.to_path_buf(),
            kind: FileKind::Image,
            mime: "image/heic".to_owned(),
            size,
        });
    }

    if is_aiff(&header) {
        return Ok(DetectedFile {
            path: path.to_path_buf(),
            kind: FileKind::Audio,
            mime: "audio/x-aiff".to_owned(),
            size,
        });
    }

    if is_wma(&header) {
        return Ok(DetectedFile {
            path: path.to_path_buf(),
            kind: FileKind::Audio,
            mime: "audio/x-ms-wma".to_owned(),
            size,
        });
    }

    if is_avi(&header) {
        return Ok(DetectedFile {
            path: path.to_path_buf(),
            kind: FileKind::Video,
            mime: "video/x-msvideo".to_owned(),
            size,
        });
    }

    if is_rtf(&header) {
        return Ok(DetectedFile {
            path: path.to_path_buf(),
            kind: FileKind::Document,
            mime: "text/rtf".to_owned(),
            size,
        });
    }
    if is_pptx(&header, path) {
        return Ok(DetectedFile {
            path: path.to_path_buf(),
            kind: FileKind::Slide,
            mime: "application/vnd.openxmlformats-officedocument.presentationml.presentation"
                .to_owned(),
            size,
        });
    }

    if is_ppt(&header, path) {
        return Ok(DetectedFile {
            path: path.to_path_buf(),
            kind: FileKind::Slide,
            mime: "application/vnd.ms-powerpoint".to_owned(),
            size,
        });
    }

    if is_docx(&header, path) {
        return Ok(DetectedFile {
            path: path.to_path_buf(),
            kind: FileKind::Document,
            mime: "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
                .to_owned(),
            size,
        });
    }
    if is_xlsx(&header, path) {
        return Ok(DetectedFile {
            path: path.to_path_buf(),
            kind: FileKind::Spreadsheet,
            mime: "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet".to_owned(),
            size,
        });
    }

    if is_ods(&header, path) {
        return Ok(DetectedFile {
            path: path.to_path_buf(),
            kind: FileKind::Spreadsheet,
            mime: "application/vnd.oasis.opendocument.spreadsheet".to_owned(),
            size,
        });
    }

    if is_xls(&header, path) {
        return Ok(DetectedFile {
            path: path.to_path_buf(),
            kind: FileKind::Spreadsheet,
            mime: "application/vnd.ms-excel".to_owned(),
            size,
        });
    }
    if is_vtt(&header, path) {
        return Ok(DetectedFile {
            path: path.to_path_buf(),
            kind: FileKind::Subtitle,
            mime: "text/vtt".to_owned(),
            size,
        });
    }

    if is_srt(&header, path) {
        return Ok(DetectedFile {
            path: path.to_path_buf(),
            kind: FileKind::Subtitle,
            mime: "application/x-subrip".to_owned(),
            size,
        });
    }
    if is_rar(&header, path) {
        return Ok(DetectedFile {
            path: path.to_path_buf(),
            kind: FileKind::Archive,
            mime: "application/vnd.rar".to_owned(),
            size,
        });
    }

    if let Some(inferred) = infer::get(&header) {
        let mime_str = inferred.mime_type();
        let kind = mime_to_kind(mime_str);
        return Ok(DetectedFile {
            path: path.to_path_buf(),
            kind,
            mime: mime_str.to_owned(),
            size,
        });
    }

    // 2. Extension fallback
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        match ext.to_ascii_lowercase().as_str() {
            "textclipping" | "clipping" => {
                return Ok(DetectedFile {
                    path: path.to_path_buf(),
                    kind: FileKind::Document,
                    mime: "application/x-textclipping".to_owned(),
                    size,
                });
            }
            "md" | "markdown" => {
                return Ok(DetectedFile {
                    path: path.to_path_buf(),
                    kind: FileKind::Document,
                    mime: "text/markdown".to_owned(),
                    size,
                });
            }
            "pages" => {
                return Ok(DetectedFile {
                    path: path.to_path_buf(),
                    kind: FileKind::Document,
                    mime: "application/vnd.apple.pages".to_owned(),
                    size,
                });
            }
            "docx" => {
                return Ok(DetectedFile {
                    path: path.to_path_buf(),
                    kind: FileKind::Document,
                    mime: "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
                        .to_owned(),
                    size,
                });
            }
            "epub" => {
                return Ok(DetectedFile {
                    path: path.to_path_buf(),
                    kind: FileKind::Document,
                    mime: "application/epub+zip".to_owned(),
                    size,
                });
            }
            "txt" => {
                return Ok(DetectedFile {
                    path: path.to_path_buf(),
                    kind: FileKind::Document,
                    mime: "text/plain".to_owned(),
                    size,
                });
            }
            "html" | "htm" => {
                return Ok(DetectedFile {
                    path: path.to_path_buf(),
                    kind: FileKind::Document,
                    mime: "text/html".to_owned(),
                    size,
                });
            }
            "rtf" => {
                return Ok(DetectedFile {
                    path: path.to_path_buf(),
                    kind: FileKind::Document,
                    mime: "text/rtf".to_owned(),
                    size,
                });
            }
            "pptx" | "ppsx" | "potx" => {
                return Ok(DetectedFile {
                    path: path.to_path_buf(),
                    kind: FileKind::Slide,
                    mime:
                        "application/vnd.openxmlformats-officedocument.presentationml.presentation"
                            .to_owned(),
                    size,
                });
            }
            "ppt" | "pps" | "pot" => {
                return Ok(DetectedFile {
                    path: path.to_path_buf(),
                    kind: FileKind::Slide,
                    mime: "application/vnd.ms-powerpoint".to_owned(),
                    size,
                });
            }
            "xlsx" | "xlsm" | "xltx" => {
                return Ok(DetectedFile {
                    path: path.to_path_buf(),
                    kind: FileKind::Spreadsheet,
                    mime: "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"
                        .to_owned(),
                    size,
                });
            }
            "ods" | "ots" => {
                return Ok(DetectedFile {
                    path: path.to_path_buf(),
                    kind: FileKind::Spreadsheet,
                    mime: "application/vnd.oasis.opendocument.spreadsheet".to_owned(),
                    size,
                });
            }
            "csv" => {
                return Ok(DetectedFile {
                    path: path.to_path_buf(),
                    kind: FileKind::Spreadsheet,
                    mime: "text/csv".to_owned(),
                    size,
                });
            }
            "tsv" | "tab" => {
                return Ok(DetectedFile {
                    path: path.to_path_buf(),
                    kind: FileKind::Spreadsheet,
                    mime: "text/tab-separated-values".to_owned(),
                    size,
                });
            }
            "xls" | "xlt" => {
                return Ok(DetectedFile {
                    path: path.to_path_buf(),
                    kind: FileKind::Spreadsheet,
                    mime: "application/vnd.ms-excel".to_owned(),
                    size,
                });
            }
            "vtt" => {
                return Ok(DetectedFile {
                    path: path.to_path_buf(),
                    kind: FileKind::Subtitle,
                    mime: "text/vtt".to_owned(),
                    size,
                });
            }
            "srt" => {
                return Ok(DetectedFile {
                    path: path.to_path_buf(),
                    kind: FileKind::Subtitle,
                    mime: "application/x-subrip".to_owned(),
                    size,
                });
            }
            "rar" => {
                return Ok(DetectedFile {
                    path: path.to_path_buf(),
                    kind: FileKind::Archive,
                    mime: "application/vnd.rar".to_owned(),
                    size,
                });
            }
            _ => {}
        }
    }

    if let Some(guessed) = mime_guess::from_path(path).first() {
        let mime_str = guessed.as_ref();
        let kind = mime_to_kind(mime_str);
        return Ok(DetectedFile {
            path: path.to_path_buf(),
            kind,
            mime: mime_str.to_owned(),
            size,
        });
    }

    // 3. Truly unknown.
    Ok(DetectedFile {
        path: path.to_path_buf(),
        kind: FileKind::Unknown,
        mime: "application/octet-stream".to_owned(),
        size,
    })
}

/// Read at most [`SNIFF_LIMIT`] bytes from the start of a file.
fn read_header(path: &Path) -> Result<Vec<u8>, DetectionError> {
    let mut file = fs::File::open(path).map_err(|e| io_to_detection(path, e))?;
    let mut buf = vec![0u8; SNIFF_LIMIT];
    let n = file.read(&mut buf).map_err(|e| io_to_detection(path, e))?;
    buf.truncate(n);
    Ok(buf)
}

/// Returns `true` if `buf` starts with the TIFF magic bytes for either
/// little-endian (`II*\0`) or big-endian (`MM\0*`).
fn is_tiff(buf: &[u8]) -> bool {
    buf.starts_with(b"II*\0") || buf.starts_with(b"MM\0*")
}

/// Returns `true` if `buf` represents an SVG document.
fn is_svg(buf: &[u8]) -> bool {
    let Ok(s) = std::str::from_utf8(buf) else {
        return false;
    };
    let s_trimmed = s.trim_start();
    if s_trimmed.starts_with("<svg") {
        return true;
    }
    if s_trimmed.starts_with("<?xml") || s_trimmed.starts_with("<!DOCTYPE") {
        return s_trimmed.contains("<svg");
    }
    false
}

/// Returns `true` if `buf` starts with ISO BMFF HEIC/HEIF brand signatures.
fn is_heic(buf: &[u8]) -> bool {
    if buf.len() < 12 {
        return false;
    }
    if &buf[4..8] != b"ftyp" {
        return false;
    }
    matches!(
        &buf[8..12],
        b"heic" | b"heix" | b"heim" | b"heis" | b"mif1" | b"msf1" | b"heif"
    )
}

/// Returns `true` if `buf` starts with AIFF container magic bytes.
fn is_aiff(buf: &[u8]) -> bool {
    buf.len() >= 12
        && buf.starts_with(b"FORM")
        && (&buf[8..12] == b"AIFF" || &buf[8..12] == b"AIFC")
}

/// Returns `true` if `buf` starts with ASF/WMA GUID header.
fn is_wma(buf: &[u8]) -> bool {
    buf.starts_with(&[
        0x30, 0x26, 0xB2, 0x75, 0x8E, 0x66, 0xCF, 0x11, 0xA6, 0xD9, 0x00, 0xAA, 0x00, 0x62, 0xCE,
        0x6C,
    ])
}

/// Returns `true` if `buf` starts with AVI RIFF magic bytes.
fn is_avi(buf: &[u8]) -> bool {
    buf.len() >= 12 && buf.starts_with(b"RIFF") && &buf[8..12] == b"AVI "
}

/// Returns `true` if `buf` starts with Rich Text Format magic bytes `{\rtf`.
fn is_rtf(buf: &[u8]) -> bool {
    buf.starts_with(b"{\\rtf")
}

/// Returns `true` if `buf` starts with PKZip and indicates a PPTX presentation.
fn is_pptx(buf: &[u8], path: &Path) -> bool {
    if !buf.starts_with(&[0x50, 0x4B, 0x03, 0x04]) {
        return false;
    }
    if buf.windows(4).any(|w| w == b"ppt/") {
        return true;
    }
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
        e.eq_ignore_ascii_case("pptx")
            || e.eq_ignore_ascii_case("ppsx")
            || e.eq_ignore_ascii_case("potx")
    })
}

/// Returns `true` if `buf` starts with OLE2 Compound Document and indicates a PPT presentation.
fn is_ppt(buf: &[u8], path: &Path) -> bool {
    if !buf.starts_with(&[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1]) {
        return false;
    }
    let has_ppt_marker = buf
        .windows(10)
        .any(|w| w == [b'P', 0, b'o', 0, b'w', 0, b'e', 0, b'r', 0]);
    if has_ppt_marker {
        return true;
    }
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
        e.eq_ignore_ascii_case("ppt")
            || e.eq_ignore_ascii_case("pps")
            || e.eq_ignore_ascii_case("pot")
    })
}

/// Returns `true` if `buf` starts with PKZip and indicates a DOCX document.
fn is_docx(buf: &[u8], path: &Path) -> bool {
    if !buf.starts_with(&[0x50, 0x4B, 0x03, 0x04]) {
        return false;
    }
    if buf.windows(5).any(|w| w == b"word/") {
        return true;
    }
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("docx"))
}

/// Returns `true` if `buf` starts with PKZip and indicates an XLSX spreadsheet.
fn is_xlsx(buf: &[u8], path: &Path) -> bool {
    if !buf.starts_with(&[0x50, 0x4B, 0x03, 0x04]) {
        return false;
    }
    if buf.windows(3).any(|w| w == b"xl/") {
        return true;
    }
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
        e.eq_ignore_ascii_case("xlsx")
            || e.eq_ignore_ascii_case("xlsm")
            || e.eq_ignore_ascii_case("xltx")
    })
}

/// Returns `true` if `buf` starts with PKZip and indicates an ODS spreadsheet.
fn is_ods(buf: &[u8], path: &Path) -> bool {
    if !buf.starts_with(&[0x50, 0x4B, 0x03, 0x04]) {
        return false;
    }
    if buf.windows(25).any(|w| w == b"opendocument.spreadsheet") {
        return true;
    }
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("ods") || e.eq_ignore_ascii_case("ots"))
}

/// Returns `true` if `buf` starts with OLE2 Compound Document and indicates an XLS spreadsheet.
fn is_xls(buf: &[u8], path: &Path) -> bool {
    if !buf.starts_with(&[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1]) {
        return false;
    }
    let has_book_marker = buf.windows(8).any(|w| {
        w == [b'W', 0, b'o', 0, b'r', 0, b'k', 0] || w == [b'B', 0, b'o', 0, b'o', 0, b'k', 0]
    });
    if has_book_marker {
        return true;
    }
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("xls") || e.eq_ignore_ascii_case("xlt"))
}

/// Returns `true` if `buf` starts with WebVTT signature or path is a .vtt file.
fn is_vtt(buf: &[u8], path: &Path) -> bool {
    if buf.starts_with(b"WEBVTT") || buf.starts_with(b"\xEF\xBB\xBFWEBVTT") {
        return true;
    }
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("vtt"))
}

/// Returns `true` if `buf` contains SubRip cues (`-->`) or path is an .srt file.
fn is_srt(buf: &[u8], path: &Path) -> bool {
    let has_arrow = buf.windows(3).any(|w| w == b"-->");
    if has_arrow
        && (buf.starts_with(b"1\n")
            || buf.starts_with(b"1\r\n")
            || buf.starts_with(b"\xEF\xBB\xBF1"))
    {
        return true;
    }
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("srt"))
}

/// Returns `true` if `buf` starts with RAR magic bytes (v4 or v5) or path is a .rar file.
fn is_rar(buf: &[u8], path: &Path) -> bool {
    if buf.starts_with(b"Rar!\x1A\x07") {
        return true;
    }
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("rar"))
}

/// Map a MIME type string to a [`FileKind`].
fn mime_to_kind(mime: &str) -> FileKind {
    // Primary type is the part before the slash.
    let primary = mime.split('/').next().unwrap_or("");
    match primary {
        "image" => FileKind::Image,
        "video" => FileKind::Video,
        "audio" => FileKind::Audio,
        "text" => FileKind::Document,
        _ => {
            // Specific subtypes that don't follow the primary-type convention.
            match mime {
                "application/pdf" => FileKind::Pdf,
                "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
                | "application/msword"
                | "application/epub+zip"
                | "application/rtf"
                | "application/x-rtf"
                | "application/vnd.apple.pages" => FileKind::Document,
                "application/vnd.openxmlformats-officedocument.presentationml.presentation"
                | "application/vnd.openxmlformats-officedocument.presentationml.slideshow"
                | "application/vnd.ms-powerpoint"
                | "application/powerpoint"
                | "application/x-mspowerpoint" => FileKind::Slide,
                "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"
                | "application/vnd.openxmlformats-officedocument.spreadsheetml.template"
                | "application/vnd.ms-excel.sheet.macroEnabled.12"
                | "application/vnd.oasis.opendocument.spreadsheet"
                | "application/x-vnd.oasis.opendocument.spreadsheet"
                | "application/vnd.ms-excel"
                | "application/msexcel"
                | "application/x-msexcel"
                | "text/csv"
                | "text/tab-separated-values" => FileKind::Spreadsheet,
                "text/vtt"
                | "application/x-subrip"
                | "text/x-subrip"
                | "application/x-srt"
                | "text/srt" => FileKind::Subtitle,
                // The bundled archive backend supports ZIP, TAR, and gzip/TAR.GZ.
                // Other archive MIME types stay unknown so the wheel never
                // advertises an extraction operation that cannot execute.
                "application/zip"
                | "application/x-zip-compressed"
                | "application/gzip"
                | "application/x-gzip"
                | "application/x-tar"
                | "application/vnd.rar"
                | "application/x-rar-compressed"
                | "application/x-rar" => FileKind::Archive,
                _ => FileKind::Unknown,
            }
        }
    }
}

/// Convert an [`io::Error`] into a [`DetectionError`], distinguishing
/// not-found and permission errors.
fn io_to_detection(path: &Path, e: io::Error) -> DetectionError {
    match e.kind() {
        io::ErrorKind::NotFound => DetectionError::NotFound {
            path: path.to_path_buf(),
        },
        io::ErrorKind::PermissionDenied => DetectionError::PermissionDenied {
            path: path.to_path_buf(),
        },
        _ => DetectionError::Io {
            path: path.to_path_buf(),
            source: e,
        },
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::symlink;
    use tempfile::TempDir;

    /// Helper: write raw bytes into a file inside `dir`.
    fn write_file(dir: &Path, name: &str, contents: &[u8]) -> PathBuf {
        let p = dir.join(name);
        fs::write(&p, contents).unwrap();
        p
    }

    #[test]
    fn unsupported_archive_mimes_are_not_actionable() {
        for mime in [
            "application/x-bzip2",
            "application/x-xz",
            "application/x-7z-compressed",
            "application/x-compress",
            "application/zstd",
            "application/x-zstd",
        ] {
            assert_eq!(mime_to_kind(mime), FileKind::Unknown, "{mime}");
        }
        for mime in [
            "application/zip",
            "application/x-tar",
            "application/gzip",
            "application/vnd.rar",
            "application/x-rar-compressed",
        ] {
            assert_eq!(mime_to_kind(mime), FileKind::Archive, "{mime}");
        }
    }
    // --- PNG -----------------------------------------------------------------

    #[test]
    fn detect_png_by_content() {
        let dir = TempDir::new().unwrap();
        // Valid PNG header, but use a misleading `.txt` extension.
        let png_header: &[u8] = &[
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, // PNG signature
            0x00, 0x00, 0x00, 0x0D, // IHDR length
            0x49, 0x48, 0x44, 0x52, // IHDR
        ];
        let p = write_file(dir.path(), "photo.txt", png_header);
        let det = detect_file(&p).unwrap();
        assert_eq!(det.kind, FileKind::Image);
        assert_eq!(det.mime, "image/png");
    }

    // --- JPEG ----------------------------------------------------------------

    #[test]
    fn detect_jpeg_by_content() {
        let dir = TempDir::new().unwrap();
        // JPEG magic: FF D8 FF
        let jpeg_header: &[u8] = &[0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, 0x4A, 0x46, 0x49, 0x46];
        let p = write_file(dir.path(), "image.bmp", jpeg_header);
        let det = detect_file(&p).unwrap();
        assert_eq!(det.kind, FileKind::Image);
        assert!(det.mime.starts_with("image/jpeg"), "got: {}", det.mime);
    }

    // --- WebP ----------------------------------------------------------------

    #[test]
    fn detect_webp_by_content() {
        let dir = TempDir::new().unwrap();
        // RIFF....WEBP
        let webp_header: &[u8] = &[
            0x52, 0x49, 0x46, 0x46, // RIFF
            0x00, 0x00, 0x00, 0x00, // size placeholder
            0x57, 0x45, 0x42, 0x50, // WEBP
        ];
        let p = write_file(dir.path(), "file.xyz", webp_header);
        let det = detect_file(&p).unwrap();
        assert_eq!(det.kind, FileKind::Image);
        assert_eq!(det.mime, "image/webp");
    }

    // --- TIFF ----------------------------------------------------------------

    #[test]
    fn detect_tiff_by_content() {
        let dir = TempDir::new().unwrap();
        // Little-endian TIFF: II 42 00
        let tiff_header: &[u8] = &[0x49, 0x49, 0x2A, 0x00, 0x08, 0x00, 0x00, 0x00];
        let p = write_file(dir.path(), "raw.bin", tiff_header);
        let det = detect_file(&p).unwrap();
        assert_eq!(det.kind, FileKind::Image);
        assert_eq!(det.mime, "image/tiff");
    }

    #[test]
    fn detect_tiff_minimal_little_endian() {
        let dir = TempDir::new().unwrap();
        // Minimal 4-byte little-endian TIFF magic: II*\0
        let p = write_file(dir.path(), "minimal_le.bin", b"II*\0");
        let det = detect_file(&p).unwrap();
        assert_eq!(det.kind, FileKind::Image);
        assert_eq!(det.mime, "image/tiff");
    }

    #[test]
    fn detect_tiff_minimal_big_endian() {
        let dir = TempDir::new().unwrap();
        // Minimal 4-byte big-endian TIFF magic: MM\0*
        let p = write_file(dir.path(), "minimal_be.txt", b"MM\0*");
        let det = detect_file(&p).unwrap();
        assert_eq!(det.kind, FileKind::Image);
        assert_eq!(det.mime, "image/tiff");
    }

    #[test]
    fn detect_tiff_big_endian_by_content() {
        let dir = TempDir::new().unwrap();
        // Big-endian TIFF: MM 00 42 with 8-byte header
        let tiff_header: &[u8] = &[0x4D, 0x4D, 0x00, 0x2A, 0x00, 0x00, 0x00, 0x08];
        let p = write_file(dir.path(), "photo.xyz", tiff_header);
        let det = detect_file(&p).unwrap();
        assert_eq!(det.kind, FileKind::Image);
        assert_eq!(det.mime, "image/tiff");
    }

    #[test]
    fn detect_tiff_mismatched_extension() {
        let dir = TempDir::new().unwrap();
        // TIFF content in files with misleading extensions
        let p_le = write_file(
            dir.path(),
            "document.pdf",
            b"II*\0\x08\x00\x00\x00extra data",
        );
        let det_le = detect_file(&p_le).unwrap();
        assert_eq!(det_le.kind, FileKind::Image);
        assert_eq!(det_le.mime, "image/tiff");

        let p_be = write_file(dir.path(), "song.mp3", b"MM\0*\x00\x00\x00\x08extra data");
        let det_be = detect_file(&p_be).unwrap();
        assert_eq!(det_be.kind, FileKind::Image);
        assert_eq!(det_be.mime, "image/tiff");
    }

    #[test]
    fn tiff_extension_does_not_override_known_content() {
        let dir = TempDir::new().unwrap();
        // PNG header with .tiff extension must classify as PNG by content
        let png_header: &[u8] = &[
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
            0x44, 0x52,
        ];
        let p = write_file(dir.path(), "fake.tiff", png_header);
        let det = detect_file(&p).unwrap();
        assert_eq!(det.kind, FileKind::Image);
        assert_eq!(det.mime, "image/png");
    }

    // --- PDF -----------------------------------------------------------------

    #[test]
    fn detect_pdf_by_content() {
        let dir = TempDir::new().unwrap();
        let p = write_file(dir.path(), "document.jpg", b"%PDF-1.7\n");
        let det = detect_file(&p).unwrap();
        assert_eq!(det.kind, FileKind::Pdf);
        assert_eq!(det.mime, "application/pdf");
    }

    // --- ZIP -----------------------------------------------------------------

    #[test]
    fn detect_zip_by_content() {
        let dir = TempDir::new().unwrap();
        // PK\x03\x04
        let zip_header: &[u8] = &[0x50, 0x4B, 0x03, 0x04, 0x14, 0x00, 0x00, 0x00];
        let p = write_file(dir.path(), "archive.png", zip_header);
        let det = detect_file(&p).unwrap();
        assert_eq!(det.kind, FileKind::Archive);
        assert!(
            det.mime.contains("zip"),
            "expected zip mime, got: {}",
            det.mime
        );
    }

    // --- GZIP ----------------------------------------------------------------

    #[test]
    fn detect_gzip_by_content() {
        let dir = TempDir::new().unwrap();
        // Gzip magic: 1F 8B
        let gz_header: &[u8] = &[0x1F, 0x8B, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00];
        let p = write_file(dir.path(), "data.csv", gz_header);
        let det = detect_file(&p).unwrap();
        assert_eq!(det.kind, FileKind::Archive);
        assert!(
            det.mime.contains("gzip") || det.mime.contains("gz"),
            "expected gzip mime, got: {}",
            det.mime
        );
    }
    // --- TAR -----------------------------------------------------------------

    #[test]
    fn detect_tar_by_content() {
        let dir = TempDir::new().unwrap();
        // POSIX tar ustar magic at offset 257: "ustar\0" or "ustar  \0"
        let mut tar_header = vec![0u8; 512];
        tar_header[257..263].copy_from_slice(b"ustar\0");
        let p = write_file(dir.path(), "archive.bin", &tar_header);
        let det = detect_file(&p).unwrap();
        assert_eq!(det.kind, FileKind::Archive);
        assert!(
            det.mime.contains("tar"),
            "expected tar mime, got: {}",
            det.mime
        );
    }

    // --- Audio by content (FLAC) ---------------------------------------------

    #[test]
    fn detect_audio_by_content_flac() {
        let dir = TempDir::new().unwrap();
        // FLAC magic: "fLaC"
        let flac_header: &[u8] = b"fLaC\x00\x00\x00\x22";
        let p = write_file(dir.path(), "sound.xyz", flac_header);
        let det = detect_file(&p).unwrap();
        assert_eq!(det.kind, FileKind::Audio);
        assert!(
            det.mime.starts_with("audio/"),
            "expected audio mime, got: {}",
            det.mime
        );
    }

    // --- Directory -----------------------------------------------------------

    #[test]
    fn detect_directory() {
        let dir = TempDir::new().unwrap();
        let sub = dir.path().join("subdir");
        fs::create_dir(&sub).unwrap();
        let det = detect_file(&sub).unwrap();
        assert_eq!(det.kind, FileKind::Directory);
        assert_eq!(det.mime, "inode/directory");
        assert_eq!(det.size, 0);
    }

    // --- Unknown content → extension fallback --------------------------------

    #[test]
    fn fallback_to_extension_when_magic_unknown() {
        let dir = TempDir::new().unwrap();
        // Random bytes, not a valid magic header, but the extension is `.mp3`.
        let p = write_file(dir.path(), "track.mp3", &[0x00, 0x01, 0x02, 0x03]);
        let det = detect_file(&p).unwrap();
        // mime_guess knows mp3 → audio/mpeg.
        assert_eq!(det.kind, FileKind::Audio);
        assert_eq!(det.mime, "audio/mpeg");
    }

    // --- Truly unknown -------------------------------------------------------

    #[test]
    fn fully_unknown_file() {
        let dir = TempDir::new().unwrap();
        let p = write_file(dir.path(), "blob.xyzzy", &[0x01, 0x02, 0x03, 0x04]);
        let det = detect_file(&p).unwrap();
        assert_eq!(det.kind, FileKind::Unknown);
        assert_eq!(det.mime, "application/octet-stream");
    }

    // --- Mismatched extension follows content --------------------------------

    #[test]
    fn mismatched_extension_follows_content() {
        let dir = TempDir::new().unwrap();
        // File named .mp3 but content is a PNG.
        let png_header: &[u8] = &[
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
            0x44, 0x52,
        ];
        let p = write_file(dir.path(), "song.mp3", png_header);
        let det = detect_file(&p).unwrap();
        assert_eq!(det.kind, FileKind::Image);
        assert_eq!(det.mime, "image/png");
    }

    // --- Non-existent path ---------------------------------------------------

    #[test]
    fn nonexistent_path_is_error() {
        let err = detect_file(Path::new("/nonexistent/path/file.txt")).unwrap_err();
        assert!(matches!(err, DetectionError::NotFound { .. }));
    }

    // --- Not a regular file (symlink to missing, FIFO, etc.) -----------------

    #[test]
    fn dangling_symlink_is_not_found() {
        let dir = TempDir::new().unwrap();
        let link = dir.path().join("dangling");
        symlink("/nonexistent/target", &link).unwrap();
        let err = detect_file(&link).unwrap_err();
        assert!(matches!(err, DetectionError::NotFound { .. }));
    }

    // --- detect_paths --------------------------------------------------------

    #[test]
    fn detect_paths_collects_successes_and_errors() {
        let dir = TempDir::new().unwrap();
        let good = write_file(dir.path(), "ok.txt", b"hello world");
        let bad = dir.path().join("missing.txt");
        let (files, errors) = detect_paths(&[good, bad]);
        assert_eq!(files.len(), 1);
        assert_eq!(errors.len(), 1);
    }

    // --- Empty file ----------------------------------------------------------

    #[test]
    fn empty_file_detected_as_unknown_or_by_extension() {
        let dir = TempDir::new().unwrap();
        // Empty file with no useful extension.
        let p = write_file(dir.path(), "empty.xyzzy", &[]);
        let det = detect_file(&p).unwrap();
        // No magic, no known extension → unknown.
        assert_eq!(det.kind, FileKind::Unknown);
        assert_eq!(det.size, 0);
    }

    // --- Video by extension fallback -----------------------------------------

    #[test]
    fn video_extension_fallback() {
        let dir = TempDir::new().unwrap();
        // Random bytes with .mp4 extension; infer may or may not recognize the
        // magic. With no valid ftyp box the content detection fails, so
        // extension fallback kicks in.
        let p = write_file(dir.path(), "clip.mp4", &[0x00; 16]);
        let det = detect_file(&p).unwrap();
        assert_eq!(det.kind, FileKind::Video);
    }

    // --- AVIF detection by content -------------------------------------------

    #[test]
    fn detect_avif_by_content() {
        let dir = TempDir::new().unwrap();
        // AVIF is an ISOBMFF container with ftyp "avif".
        let mut avif_header = vec![0u8; 32];
        // ftyp box: size(12) + "ftyp" + "avif"
        avif_header[0..4].copy_from_slice(&[0x00, 0x00, 0x00, 0x20]); // box size 32
        avif_header[4..8].copy_from_slice(b"ftyp");
        avif_header[8..12].copy_from_slice(b"avif");
        let p = write_file(dir.path(), "photo.xyz", &avif_header);
        let det = detect_file(&p).unwrap();
        assert_eq!(
            det.kind,
            FileKind::Image,
            "AVIF should be Image, got {:?}",
            det.kind
        );
    }

    // --- BMP -----------------------------------------------------------------

    #[test]
    fn detect_bmp_by_content() {
        let dir = TempDir::new().unwrap();
        // BMP magic: "BM"
        let mut bmp_header = vec![0u8; 54];
        bmp_header[0] = b'B';
        bmp_header[1] = b'M';
        let p = write_file(dir.path(), "picture.doc", &bmp_header);
        let det = detect_file(&p).unwrap();
        assert_eq!(det.kind, FileKind::Image);
        assert!(
            det.mime.contains("bmp"),
            "expected bmp mime, got: {}",
            det.mime
        );
    }

    // --- Symlink to valid file follows content -------------------------------

    #[test]
    fn symlink_follows_target_content() {
        let dir = TempDir::new().unwrap();
        let target = write_file(
            dir.path(),
            "real.png",
            &[
                0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
                0x44, 0x52,
            ],
        );
        let link = dir.path().join("link.jpg");
        symlink(&target, &link).unwrap();
        let det = detect_file(&link).unwrap();
        assert_eq!(det.kind, FileKind::Image);
        assert_eq!(det.mime, "image/png");
    }
    #[test]
    fn detect_svg_by_content() {
        let dir = TempDir::new().unwrap();
        let p1 = write_file(
            dir.path(),
            "graphic.dat",
            b"<svg xmlns=\"http://www.w3.org/2000/svg\"><circle r=\"10\"/></svg>",
        );
        let det1 = detect_file(&p1).unwrap();
        assert_eq!(det1.kind, FileKind::Image);
        assert_eq!(det1.mime, "image/svg+xml");

        let p2 = write_file(
            dir.path(),
            "xml_graphic.dat",
            b"<?xml version=\"1.0\"?>\n<svg viewBox=\"0 0 100 100\"></svg>",
        );
        let det2 = detect_file(&p2).unwrap();
        assert_eq!(det2.kind, FileKind::Image);
        assert_eq!(det2.mime, "image/svg+xml");
    }

    #[test]
    fn detect_heic_by_content() {
        let dir = TempDir::new().unwrap();
        let mut heic_bytes = vec![0u8; 16];
        heic_bytes[4..8].copy_from_slice(b"ftyp");
        heic_bytes[8..12].copy_from_slice(b"heic");
        let p = write_file(dir.path(), "photo.bin", &heic_bytes);
        let det = detect_file(&p).unwrap();
        assert_eq!(det.kind, FileKind::Image);
        assert_eq!(det.mime, "image/heic");
    }
    #[test]
    fn detect_aiff_by_content() {
        let dir = TempDir::new().unwrap();
        let mut aiff_bytes = vec![0u8; 16];
        aiff_bytes[0..4].copy_from_slice(b"FORM");
        aiff_bytes[8..12].copy_from_slice(b"AIFF");
        let p = write_file(dir.path(), "track.bin", &aiff_bytes);
        let det = detect_file(&p).unwrap();
        assert_eq!(det.kind, FileKind::Audio);
        assert_eq!(det.mime, "audio/x-aiff");
    }

    #[test]
    fn detect_wma_by_content() {
        let dir = TempDir::new().unwrap();
        let mut asf_bytes = vec![0u8; 32];
        asf_bytes[0..16].copy_from_slice(&[
            0x30, 0x26, 0xB2, 0x75, 0x8E, 0x66, 0xCF, 0x11, 0xA6, 0xD9, 0x00, 0xAA, 0x00, 0x62,
            0xCE, 0x6C,
        ]);
        let p = write_file(dir.path(), "song.dat", &asf_bytes);
        let det = detect_file(&p).unwrap();
        assert_eq!(det.kind, FileKind::Audio);
        assert_eq!(det.mime, "audio/x-ms-wma");
    }

    #[test]
    fn detect_avi_by_content() {
        let dir = TempDir::new().unwrap();
        let mut avi_bytes = vec![0u8; 16];
        avi_bytes[0..4].copy_from_slice(b"RIFF");
        avi_bytes[8..12].copy_from_slice(b"AVI ");
        let p = write_file(dir.path(), "clip.bin", &avi_bytes);
        let det = detect_file(&p).unwrap();
        assert_eq!(det.kind, FileKind::Video);
        assert_eq!(det.mime, "video/x-msvideo");
    }
}
