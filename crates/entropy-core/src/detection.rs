//! Content-aware file detection.
//!
//! Reads bounded file headers (magic bytes) to determine the true type of a
//! file. Extension is only a fallback when content sniffing is inconclusive.

use std::fs;
use std::io::{self, Read, Seek, SeekFrom};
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

    if let Some((kind, mime)) = detect_asf(&header) {
        return Ok(DetectedFile {
            path: path.to_path_buf(),
            kind,
            mime: mime.to_owned(),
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
    if let Some((mut kind, mut mime)) = detect_zip_subtype(&header, path) {
        if kind == FileKind::Archive
            && let Some(subtype) = detect_zip_directory(path)?
        {
            (kind, mime) = subtype;
        }
        return Ok(DetectedFile {
            path: path.to_path_buf(),
            kind,
            mime: mime.to_owned(),
            size,
        });
    }

    if is_ppt(&header) {
        return Ok(DetectedFile {
            path: path.to_path_buf(),
            kind: FileKind::Slide,
            mime: "application/vnd.ms-powerpoint".to_owned(),
            size,
        });
    }

    if is_xls(&header) {
        return Ok(DetectedFile {
            path: path.to_path_buf(),
            kind: FileKind::Spreadsheet,
            mime: "application/vnd.ms-excel".to_owned(),
            size,
        });
    }
    if is_vtt(&header) {
        return Ok(DetectedFile {
            path: path.to_path_buf(),
            kind: FileKind::Subtitle,
            mime: "text/vtt".to_owned(),
            size,
        });
    }

    if is_srt(&header) {
        return Ok(DetectedFile {
            path: path.to_path_buf(),
            kind: FileKind::Subtitle,
            mime: "application/x-subrip".to_owned(),
            size,
        });
    }
    if is_rar(&header) {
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

    // An unidentified OLE container is not evidence for any Office subtype.
    if header.starts_with(b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1") {
        return Ok(DetectedFile {
            path: path.to_path_buf(),
            kind: FileKind::Unknown,
            mime: "application/x-ole-storage".to_owned(),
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

/// Inspect bounded ASF header objects, rather than treating ASF as audio.
fn detect_asf(buf: &[u8]) -> Option<(FileKind, &'static str)> {
    const HEADER: &[u8] = b"\x30\x26\xB2\x75\x8E\x66\xCF\x11\xA6\xD9\x00\xAA\x00\x62\xCE\x6C";
    const STREAM: &[u8] = b"\x91\x07\xDC\xB7\xB7\xA9\xCF\x11\x8E\xE6\x00\xC0\x0C\x20\x53\x65";
    const AUDIO: &[u8] = b"\x40\x9E\x69\xF8\x4D\x5B\xCF\x11\xA8\xFD\x00\x80\x5F\x5C\x44\x2B";
    const VIDEO: &[u8] = b"\xC0\xEF\x19\xBC\x4D\x5B\xCF\x11\xA8\xFD\x00\x80\x5F\x5C\x44\x2B";
    if !buf.starts_with(HEADER) {
        return None;
    }
    let unknown = Some((FileKind::Unknown, "application/vnd.ms-asf"));
    if buf.len() < 30 {
        return unknown;
    }
    let Ok(header_size) = usize::try_from(u64::from_le_bytes(buf[16..24].try_into().unwrap()))
    else {
        return unknown;
    };
    let count = u32::from_le_bytes(buf[24..28].try_into().unwrap());
    let mut offset = 30usize;
    let mut audio = false;
    for _ in 0..count {
        let Some(object_header) = buf.get(offset..offset.saturating_add(24)) else {
            return unknown;
        };
        let Ok(size) = usize::try_from(u64::from_le_bytes(
            object_header[16..24].try_into().unwrap(),
        )) else {
            return unknown;
        };
        let Some(end) = offset
            .checked_add(size)
            .filter(|&end| size >= 24 && end <= header_size)
        else {
            return unknown;
        };
        let Some(object) = buf.get(offset..end) else {
            return unknown;
        };
        if &object[..16] == STREAM && size >= 78 {
            if &object[24..40] == VIDEO {
                return Some((FileKind::Video, "video/x-ms-wmv"));
            }
            audio |= &object[24..40] == AUDIO;
        }
        offset = end;
    }
    if audio && offset == header_size {
        Some((FileKind::Audio, "audio/x-ms-wma"))
    } else {
        unknown
    }
}

/// Returns `true` if `buf` starts with AVI RIFF magic bytes.
fn is_avi(buf: &[u8]) -> bool {
    buf.len() >= 12 && buf.starts_with(b"RIFF") && &buf[8..12] == b"AVI "
}

/// Returns `true` if `buf` starts with Rich Text Format magic bytes `{\rtf`.
fn is_rtf(buf: &[u8]) -> bool {
    buf.starts_with(b"{\\rtf")
}

/// Recognize ZIP subtypes only from bounded local-entry names and stored
/// `mimetype` data. An extension cannot override another container subtype.
fn detect_zip_subtype(buf: &[u8], path: &Path) -> Option<(FileKind, &'static str)> {
    if !buf.starts_with(b"PK\x03\x04") && !buf.starts_with(b"PK\x05\x06") {
        return None;
    }
    let mut offset = 0usize;
    let mut subtype = None;
    let mut ambiguous = false;
    let mut legacy_pages = false;
    let mut iwork_document = false;
    let mut pages_metadata = false;
    while let Some(header) = buf.get(offset..offset.saturating_add(30)) {
        if !header.starts_with(b"PK\x03\x04") {
            break;
        }
        let flags = u16::from_le_bytes(header[6..8].try_into().unwrap());
        let method = u16::from_le_bytes(header[8..10].try_into().unwrap());
        let size = u32::from_le_bytes(header[18..22].try_into().unwrap()) as usize;
        let name_length = u16::from_le_bytes(header[26..28].try_into().unwrap()) as usize;
        let extra_length = u16::from_le_bytes(header[28..30].try_into().unwrap()) as usize;
        let name_start = offset + 30;
        let Some(name) = buf.get(name_start..name_start + name_length) else {
            break;
        };
        let data_start = name_start + name_length + extra_length;
        if data_start > buf.len() || flags & 1 != 0 {
            break;
        }
        let detected = if name.starts_with(b"word/") {
            Some((
                FileKind::Document,
                "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
            ))
        } else if name.starts_with(b"ppt/") {
            Some((
                FileKind::Slide,
                "application/vnd.openxmlformats-officedocument.presentationml.presentation",
            ))
        } else if name.starts_with(b"xl/") {
            Some((
                FileKind::Spreadsheet,
                "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
            ))
        } else if name == b"mimetype" && method == 0 {
            match buf.get(data_start..data_start.saturating_add(size)) {
                Some(b"application/vnd.oasis.opendocument.spreadsheet") => Some((
                    FileKind::Spreadsheet,
                    "application/vnd.oasis.opendocument.spreadsheet",
                )),
                Some(b"application/epub+zip") => Some((FileKind::Document, "application/epub+zip")),
                _ => None,
            }
        } else {
            None
        };
        if let Some(detected) = detected {
            ambiguous |= subtype.is_some_and(|previous| previous != detected);
            subtype = Some(detected);
        }
        legacy_pages |= name == b"index.xml" || name == b"index.xml.gz";
        iwork_document |= name == b"Index/Document.iwa";
        pages_metadata |= name == b"Metadata/Properties.plist";
        // With a data descriptor the local size may be absent. Do not scan
        // compressed payload bytes for plausible filenames.
        if flags & 8 != 0 {
            break;
        }
        let Some(next) = data_start
            .checked_add(size)
            .filter(|&next| next <= buf.len())
        else {
            break;
        };
        offset = next;
    }
    if ambiguous {
        return Some((FileKind::Archive, "application/zip"));
    }
    if let Some(subtype) = subtype {
        return Some(subtype);
    }
    let pages_extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("pages"));
    // iWork's internal document name is shared by Pages, Numbers and Keynote;
    // require the Pages hint as well as container evidence in that case.
    if pages_extension && (legacy_pages || (pages_metadata && iwork_document)) {
        return Some((FileKind::Document, "application/vnd.apple.pages"));
    }
    Some((FileKind::Archive, "application/zip"))
}
/// Consult a bounded central directory when a large first ZIP member hides the
/// remaining names from header sniffing. Never decompress a member for detection.
fn detect_zip_directory(path: &Path) -> Result<Option<(FileKind, &'static str)>, DetectionError> {
    let inspect = || -> io::Result<Option<(FileKind, &'static str)>> {
        let mut file = fs::File::open(path)?;
        let length = file.metadata()?.len();
        let tail_length = length.min(65_557) as usize;
        if tail_length < 22 {
            return Ok(None);
        }
        file.seek(SeekFrom::End(-(tail_length as i64)))?;
        let mut tail = vec![0; tail_length];
        file.read_exact(&mut tail)?;
        let Some(end) = (0..=tail.len() - 22).rev().find(|&offset| {
            tail[offset..].starts_with(b"PK\x05\x06")
                && offset
                    + 22
                    + usize::from(u16::from_le_bytes(
                        tail[offset + 20..offset + 22].try_into().unwrap(),
                    ))
                    == tail.len()
        }) else {
            return Ok(None);
        };
        let eocd = &tail[end..end + 22];
        let entries = u16::from_le_bytes(eocd[10..12].try_into().unwrap());
        let size = u32::from_le_bytes(eocd[12..16].try_into().unwrap()) as usize;
        let start = u64::from(u32::from_le_bytes(eocd[16..20].try_into().unwrap()));
        // Bound directory memory/iteration and reject split or ZIP64 metadata.
        if eocd[4..8] != [0; 4]
            || eocd[8..10] != eocd[10..12]
            || entries > 4096
            || size > 256 * 1024
            || start.checked_add(size as u64) != Some(length - tail_length as u64 + end as u64)
        {
            return Ok(None);
        }
        file.seek(SeekFrom::Start(start))?;
        let mut directory = vec![0; size];
        file.read_exact(&mut directory)?;
        let mut offset = 0usize;
        let mut subtype = None;
        let mut legacy_pages = false;
        let mut modern_pages = false;
        let mut metadata = false;
        for _ in 0..entries {
            let Some(header) = directory.get(offset..offset.saturating_add(46)) else {
                return Ok(None);
            };
            if !header.starts_with(b"PK\x01\x02") {
                return Ok(None);
            }
            let name_length = usize::from(u16::from_le_bytes(header[28..30].try_into().unwrap()));
            let extra_length = usize::from(u16::from_le_bytes(header[30..32].try_into().unwrap()));
            let comment_length =
                usize::from(u16::from_le_bytes(header[32..34].try_into().unwrap()));
            let Some(name) = directory.get(offset + 46..offset + 46 + name_length) else {
                return Ok(None);
            };
            let detected = if name.starts_with(b"word/") {
                Some((
                    FileKind::Document,
                    "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
                ))
            } else if name.starts_with(b"ppt/") {
                Some((
                    FileKind::Slide,
                    "application/vnd.openxmlformats-officedocument.presentationml.presentation",
                ))
            } else if name.starts_with(b"xl/") {
                Some((
                    FileKind::Spreadsheet,
                    "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
                ))
            } else {
                None
            };
            if let Some(detected) = detected {
                if subtype.is_some_and(|previous| previous != detected) {
                    return Ok(Some((FileKind::Archive, "application/zip")));
                }
                subtype = Some(detected);
            }
            legacy_pages |= name == b"index.xml" || name == b"index.xml.gz";
            modern_pages |= name == b"Index/Document.iwa";
            metadata |= name == b"Metadata/Properties.plist";
            offset += 46 + name_length + extra_length + comment_length;
            if offset > directory.len() {
                return Ok(None);
            }
        }
        if offset != directory.len() {
            return Ok(None);
        }
        if subtype.is_some() {
            return Ok(subtype);
        }
        if path
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("pages"))
            && (legacy_pages || (modern_pages && metadata))
        {
            return Ok(Some((FileKind::Document, "application/vnd.apple.pages")));
        }
        Ok(None)
    };
    inspect().map_err(|error| io_to_detection(path, error))
}

/// OLE stream-name evidence for a legacy PowerPoint presentation.
fn is_ppt(buf: &[u8]) -> bool {
    buf.starts_with(b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1")
        && buf
            .windows(38)
            .any(|window| window == b"P\0o\0w\0e\0r\0P\0o\0i\0n\0t\0 \0D\0o\0c\0u\0m\0e\0n\0t\0")
}

/// OLE stream-name evidence for a legacy Excel workbook.
fn is_xls(buf: &[u8]) -> bool {
    buf.starts_with(b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1")
        && (buf
            .windows(16)
            .any(|window| window == b"W\0o\0r\0k\0b\0o\0o\0k\0")
            || buf.windows(10).any(|window| window == b"B\0o\0o\0k\0\0\0"))
}

/// Content-only WebVTT signature recognition.
fn is_vtt(buf: &[u8]) -> bool {
    buf.starts_with(b"WEBVTT") || buf.starts_with(b"\xEF\xBB\xBFWEBVTT")
}

/// Content-only SubRip cue recognition.
fn is_srt(buf: &[u8]) -> bool {
    buf.windows(3).any(|window| window == b"-->")
        && (buf.starts_with(b"1\n")
            || buf.starts_with(b"1\r\n")
            || buf.starts_with(b"\xEF\xBB\xBF1"))
}

/// Content-only RAR v4/v5 signature recognition.
fn is_rar(buf: &[u8]) -> bool {
    buf.starts_with(b"Rar!\x1A\x07")
}

/// Map only implemented input MIME types to actionable categories.
/// Unsupported recognized content keeps its MIME but is not actionable.
fn mime_to_kind(mime: &str) -> FileKind {
    match mime {
        "application/pdf" => FileKind::Pdf,
        "image/jpeg" | "image/png" | "image/webp" | "image/avif" | "image/tiff" | "image/bmp"
        | "image/x-ms-bmp" | "image/svg+xml" | "image/heic" | "image/heif" => FileKind::Image,
        // GIF decoding belongs to FFmpeg, not the configured image decoders.
        "image/gif" => FileKind::Video,
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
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
        // Do not advertise extraction for other recognized archive formats.
        "application/zip"
        | "application/x-zip-compressed"
        | "application/gzip"
        | "application/x-gzip"
        | "application/x-tar"
        | "application/vnd.rar"
        | "application/x-rar-compressed"
        | "application/x-rar" => FileKind::Archive,
        "video/mp4" | "video/quicktime" | "video/x-matroska" | "video/webm" | "video/x-msvideo"
        | "video/avi" | "video/msvideo" | "video/x-ms-wmv" | "video/x-ms-asf" | "video/mpeg"
        | "video/ogg" => FileKind::Video,
        "audio/mpeg" | "audio/mp3" | "audio/mp4" | "audio/x-m4a" | "audio/aac" | "audio/x-aac"
        | "audio/flac" | "audio/x-flac" | "audio/ogg" | "audio/opus" | "audio/wav"
        | "audio/x-wav" | "audio/vnd.wave" | "audio/aiff" | "audio/x-aiff" | "audio/x-ms-wma" => {
            FileKind::Audio
        }
        "text/plain"
        | "text/markdown"
        | "text/x-markdown"
        | "text/html"
        | "text/rtf"
        | "application/x-rtfd"
        | "application/x-textclipping" => FileKind::Document,
        _ => FileKind::Unknown,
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
    #[cfg(unix)]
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

    #[cfg(unix)]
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

    #[cfg(unix)]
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
    fn asf_header(streams: &[bool]) -> Vec<u8> {
        let header: &[u8] = b"\x30\x26\xB2\x75\x8E\x66\xCF\x11\xA6\xD9\x00\xAA\x00\x62\xCE\x6C";
        let stream: &[u8] = b"\x91\x07\xDC\xB7\xB7\xA9\xCF\x11\x8E\xE6\x00\xC0\x0C\x20\x53\x65";
        let audio: &[u8] = b"\x40\x9E\x69\xF8\x4D\x5B\xCF\x11\xA8\xFD\x00\x80\x5F\x5C\x44\x2B";
        let video: &[u8] = b"\xC0\xEF\x19\xBC\x4D\x5B\xCF\x11\xA8\xFD\x00\x80\x5F\x5C\x44\x2B";

        let obj_size = 78u64;
        let header_size = 30u64 + (streams.len() as u64) * obj_size;
        let mut buf = Vec::new();
        buf.extend_from_slice(header);
        buf.extend_from_slice(&header_size.to_le_bytes());
        buf.extend_from_slice(&(streams.len() as u32).to_le_bytes());
        buf.extend_from_slice(&[0u8, 0u8]);

        for &is_video in streams {
            buf.extend_from_slice(stream);
            buf.extend_from_slice(&obj_size.to_le_bytes());
            let stream_type = if is_video { video } else { audio };
            buf.extend_from_slice(stream_type);
            buf.resize(buf.len() + 38, 0);
        }
        buf
    }

    #[test]
    fn asf_stream_types_override_misleading_extensions() {
        let dir = TempDir::new().unwrap();
        for (name, streams, expected_kind, expected_mime) in [
            ("audio.wmv", vec![false], FileKind::Audio, "audio/x-ms-wma"),
            ("video.wma", vec![true], FileKind::Video, "video/x-ms-wmv"),
            (
                "both.wma",
                vec![false, true],
                FileKind::Video,
                "video/x-ms-wmv",
            ),
        ] {
            let p = write_file(dir.path(), name, &asf_header(&streams));
            let detected = detect_file(&p).unwrap();
            assert_eq!(detected.kind, expected_kind);
            assert_eq!(detected.mime, expected_mime);
        }
    }

    #[test]
    fn shared_or_truncated_asf_header_is_not_proof_of_audio() {
        let dir = TempDir::new().unwrap();
        let complete = asf_header(&[false, true]);
        for (index, bytes) in [&complete[..16], &complete[..108]].into_iter().enumerate() {
            let p = write_file(dir.path(), &format!("unknown{index}.wma"), bytes);
            let detected = detect_file(&p).unwrap();
            assert_eq!(detected.kind, FileKind::Unknown);
            assert_eq!(detected.mime, "application/vnd.ms-asf");
        }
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

    #[test]
    fn subtitle_and_archive_extensions_never_override_known_content() {
        let dir = TempDir::new().unwrap();
        for extension in ["srt", "vtt", "rar", "pages", "pptx", "xlsx"] {
            let path = write_file(dir.path(), &format!("document.{extension}"), b"%PDF-1.7\n");
            let detected = detect_file(&path).unwrap();
            assert_eq!(detected.kind, FileKind::Pdf, "{extension}");
            assert_eq!(detected.mime, "application/pdf");
        }
    }

    #[test]
    fn recognized_unsupported_inputs_keep_mime_without_actions() {
        let dir = TempDir::new().unwrap();
        // Photoshop signature is recognized by infer but no PSD decoder exists.
        let mut psd = [0u8; 32];
        psd[..6].copy_from_slice(b"8BPS\0\x01");
        let path = write_file(dir.path(), "renamed.png", &psd);
        let detected = detect_file(&path).unwrap();
        assert_eq!(detected.mime, "image/vnd.adobe.photoshop");
        assert_eq!(detected.kind, FileKind::Unknown);
        for mime in [
            "application/msword",
            "image/x-icon",
            "text/css",
            "text/javascript",
            "video/x-unimplemented",
            "audio/x-unimplemented",
        ] {
            assert_eq!(mime_to_kind(mime), FileKind::Unknown, "{mime}");
        }
    }

    /// Build stored ZIP members and their central directory, including CRC32.
    fn stored_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut output = Vec::new();
        let mut central = Vec::new();
        for &(name, data) in entries {
            let mut crc = !0u32;
            for &byte in data {
                crc ^= u32::from(byte);
                for _ in 0..8 {
                    crc = (crc >> 1) ^ (0xedb8_8320 & (0u32.wrapping_sub(crc & 1)));
                }
            }
            let crc = !crc;
            let offset = output.len() as u32;
            let mut header = [0u8; 30];
            header[..4].copy_from_slice(b"PK\x03\x04");
            header[4..6].copy_from_slice(&20u16.to_le_bytes());
            header[14..18].copy_from_slice(&crc.to_le_bytes());
            header[18..22].copy_from_slice(&(data.len() as u32).to_le_bytes());
            header[22..26].copy_from_slice(&(data.len() as u32).to_le_bytes());
            header[26..28].copy_from_slice(&(name.len() as u16).to_le_bytes());
            output.extend_from_slice(&header);
            output.extend_from_slice(name.as_bytes());
            output.extend_from_slice(data);
            let mut header = [0u8; 46];
            header[..4].copy_from_slice(b"PK\x01\x02");
            header[4..6].copy_from_slice(&20u16.to_le_bytes());
            header[6..8].copy_from_slice(&20u16.to_le_bytes());
            header[16..20].copy_from_slice(&crc.to_le_bytes());
            header[20..24].copy_from_slice(&(data.len() as u32).to_le_bytes());
            header[24..28].copy_from_slice(&(data.len() as u32).to_le_bytes());
            header[28..30].copy_from_slice(&(name.len() as u16).to_le_bytes());
            header[42..46].copy_from_slice(&offset.to_le_bytes());
            central.extend_from_slice(&header);
            central.extend_from_slice(name.as_bytes());
        }
        let offset = output.len() as u32;
        output.extend_from_slice(&central);
        let mut end = [0u8; 22];
        end[..4].copy_from_slice(b"PK\x05\x06");
        end[8..10].copy_from_slice(&(entries.len() as u16).to_le_bytes());
        end[10..12].copy_from_slice(&(entries.len() as u16).to_le_bytes());
        end[12..16].copy_from_slice(&(central.len() as u32).to_le_bytes());
        end[16..20].copy_from_slice(&offset.to_le_bytes());
        output.extend_from_slice(&end);
        output
    }

    #[test]
    fn pages_detection_uses_real_container_members_not_renamed_text_zip() {
        let dir = TempDir::new().unwrap();
        let padding = vec![0u8; SNIFF_LIMIT * 2];
        for entries in [
            vec![("index.xml", b"<sl:document/>".as_slice())],
            vec![
                ("preview.jpg", padding.as_slice()),
                ("index.xml.gz", b"gzip"),
            ],
            vec![
                ("preview.jpg", padding.as_slice()),
                ("Index/Document.iwa", b"iwa"),
                ("Metadata/Properties.plist", b"plist"),
            ],
        ] {
            let path = write_file(dir.path(), "real.pages", &stored_zip(&entries));
            let detected = detect_file(&path).unwrap();
            assert_eq!(detected.kind, FileKind::Document);
            assert_eq!(detected.mime, "application/vnd.apple.pages");
        }
        for entries in [
            vec![
                ("Document.txt", b"not a Pages document".as_slice()),
                ("Metadata/Properties.plist", b"plist"),
            ],
            vec![("ordinary.txt", b"text".as_slice())],
        ] {
            let path = write_file(dir.path(), "impostor.pages", &stored_zip(&entries));
            assert_eq!(detect_file(&path).unwrap().kind, FileKind::Archive);
        }
    }

    #[test]
    fn office_container_subtypes_win_over_pages_extension() {
        let dir = TempDir::new().unwrap();
        for (name, kind) in [
            ("word/document.xml", FileKind::Document),
            ("ppt/presentation.xml", FileKind::Slide),
            ("xl/workbook.xml", FileKind::Spreadsheet),
        ] {
            let path = write_file(
                dir.path(),
                "renamed.pages",
                &stored_zip(&[(name, b"<xml/>")]),
            );
            let detected = detect_file(&path).unwrap();
            assert_eq!(detected.kind, kind);
            assert_ne!(detected.mime, "application/vnd.apple.pages");
        }
    }
}
