//! Contextual capability registry.
//!
//! Given a selection of detected files, this module determines which operations
//! are available. A wheel is offered only for a selection of one format (any
//! number of files with the same detected MIME identity); mixed formats, even
//! within one kind, receive no wheel. Empty selections produce no actions.

use serde::{Deserialize, Serialize};

use crate::detection::{DetectedFile, FileKind};
use crate::jobs::ConvertFormat;

// ---------------------------------------------------------------------------
// OperationId
// ---------------------------------------------------------------------------

/// Uniquely identifies a user-visible operation.
///
/// Only operations with real planned backends are listed. The discriminant
/// values are stable across versions for serialisation and config references.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum OperationId {
    Convert,
    Compress,
    ChangeBitrate,
    Resize,
    Crop,
    Rotate,
    RemoveMetadata,
    EditMetadata,
    Trim,
    ExtractAudio,
    ExtractFrames,
    RemoveAudio,
    Inspect,
    Merge,
    Split,
    OrganizePdf,
    ExtractPages,
    CreateArchive,
    ExtractArchive,
    Rename,
    FindDuplicates,
}

impl OperationId {
    /// All variants in canonical display order.
    pub const ALL: &[OperationId] = &[
        OperationId::Convert,
        OperationId::Compress,
        OperationId::ChangeBitrate,
        OperationId::Resize,
        OperationId::Crop,
        OperationId::Rotate,
        OperationId::RemoveMetadata,
        OperationId::EditMetadata,
        OperationId::Trim,
        OperationId::ExtractAudio,
        OperationId::ExtractFrames,
        OperationId::RemoveAudio,
        OperationId::Inspect,
        OperationId::Merge,
        OperationId::Split,
        OperationId::OrganizePdf,
        OperationId::ExtractPages,
        OperationId::CreateArchive,
        OperationId::ExtractArchive,
        OperationId::Rename,
        OperationId::FindDuplicates,
    ];
}

// ---------------------------------------------------------------------------
// LossClass
// ---------------------------------------------------------------------------

/// Whether an operation can lose information.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum LossClass {
    /// Successful output preserves the operation's content (not byte identity).
    Lossless,
    /// Output may discard content, precision, structure, timing, or metadata.
    Lossy,
    /// Both preserving and destructive modes exist; the chosen options decide.
    Configurable,
}

impl LossClass {
    fn combine(self, other: Self) -> Self {
        match (self, other) {
            (Self::Lossy, _) | (_, Self::Lossy) => Self::Lossy,
            (Self::Configurable, _) | (_, Self::Configurable) => Self::Configurable,
            _ => Self::Lossless,
        }
    }
}

// ---------------------------------------------------------------------------
// Capability
// ---------------------------------------------------------------------------

/// A single action that can be offered to the user for the current selection.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
pub struct Capability {
    pub operation: OperationId,
    /// Human-readable label, e.g. `"Convert"`.
    pub label: &'static str,
    /// Symbolic icon name (Adwaita/freedesktop namespace).
    pub icon: &'static str,
    /// Whether the operation is lossless, lossy, or configurable.
    pub loss: LossClass,
}

// ---------------------------------------------------------------------------
// Three Independent Wheels & Wheel Items
// ---------------------------------------------------------------------------

/// The three primary interaction wheels corresponding to modifier keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum WheelCategory {
    /// Shift + Drag: displays target output formats for conversion.
    Conversion,
    /// Ctrl + Drag: displays processing tools (compression, resize, crop, rotate, trim, organize PDF).
    ProcessingTools,
    /// Alt + Drag: displays file actions (copy, move, duplicate, copy path, inspect, find duplicates).
    FileActions,
}

impl WheelCategory {
    /// Canonical display title for center hub and accessible labels.
    pub fn title(&self) -> &'static str {
        match self {
            Self::Conversion => "CONVERT (Shift)",
            Self::ProcessingTools => "TOOLS (Ctrl)",
            Self::FileActions => "FILE ACTIONS (Alt)",
        }
    }

    /// User-facing modifier hint.
    pub fn shortcut_hint(&self) -> &'static str {
        match self {
            Self::Conversion => "Shift + Drag",
            Self::ProcessingTools => "Ctrl + Drag",
            Self::FileActions => "Alt + Drag",
        }
    }
}

/// Action represented by an item on one of the radial wheels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum WheelAction {
    /// Convert to a specific target format.
    Convert(ConvertFormat),
    /// Execute a core processing operation.
    Tool(OperationId),
    /// Execute a file management action.
    FileAction(FileManagementAction),
    /// Overflow wedge if more than 8 actions.
    More,
}

/// File management actions (Alt + Drag).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum FileManagementAction {
    /// Hand the files to the platform's share facility (a Bluetooth sender on
    /// Linux, the system share sheet on Windows).
    Share,
    /// Send the files directly to a paired phone over Bluetooth (Windows only;
    /// on Linux `Share` already is Bluetooth, so the app never shows this).
    SendBluetooth,
    Float,
    Copy,
    Move,
    CopyPath,
    Terminal,
    Rename,
    Duplicate,
}

/// An individual item / wedge on any of the three radial wheels.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct WheelItem {
    pub action: WheelAction,
    pub label: &'static str,
    pub icon: &'static str,
    pub loss: LossClass,
    pub description: &'static str,
}
// ---------------------------------------------------------------------------
// CapabilityProvider
// ---------------------------------------------------------------------------

/// Trait for querying capabilities supported for a file selection.
pub trait CapabilityProvider: Send + Sync {
    fn capabilities(&self, selection: &[DetectedFile]) -> Vec<Capability>;
}

/// Default capability provider using content-aware common capabilities.
#[derive(Debug, Default, Clone, Copy)]
pub struct DefaultCapabilityProvider;

impl CapabilityProvider for DefaultCapabilityProvider {
    fn capabilities(&self, selection: &[DetectedFile]) -> Vec<Capability> {
        common_capabilities(selection)
    }
}

// ---------------------------------------------------------------------------
// Per-kind capability tables
// ---------------------------------------------------------------------------

fn image_capabilities() -> Vec<Capability> {
    vec![
        Capability {
            operation: OperationId::Convert,
            label: "Convert",
            icon: "document-save-as-symbolic",
            loss: LossClass::Configurable,
        },
        Capability {
            operation: OperationId::Compress,
            label: "Compress",
            icon: "edit-cut-symbolic",
            loss: LossClass::Configurable,
        },
        Capability {
            operation: OperationId::Resize,
            label: "Resize",
            icon: "view-fullscreen-symbolic",
            loss: LossClass::Lossy,
        },
        Capability {
            operation: OperationId::Crop,
            label: "Crop",
            icon: "image-crop-symbolic",
            loss: LossClass::Lossy,
        },
        Capability {
            operation: OperationId::Rotate,
            label: "Rotate",
            icon: "object-rotate-right-symbolic",
            loss: LossClass::Lossy,
        },
        Capability {
            operation: OperationId::RemoveMetadata,
            label: "Remove Metadata",
            icon: "edit-clear-symbolic",
            loss: LossClass::Lossy,
        },
        Capability {
            operation: OperationId::Inspect,
            label: "Inspect",
            icon: "dialog-information-symbolic",
            loss: LossClass::Lossless,
        },
        Capability {
            operation: OperationId::Rename,
            label: "Rename",
            icon: "document-edit-symbolic",
            loss: LossClass::Lossless,
        },
    ]
}

fn video_capabilities() -> Vec<Capability> {
    vec![
        Capability {
            operation: OperationId::Convert,
            label: "Convert",
            icon: "document-save-as-symbolic",
            loss: LossClass::Configurable,
        },
        Capability {
            operation: OperationId::Compress,
            label: "Compress",
            icon: "edit-cut-symbolic",
            loss: LossClass::Configurable,
        },
        Capability {
            operation: OperationId::Trim,
            label: "Trim",
            icon: "media-playlist-consecutive-symbolic",
            loss: LossClass::Lossy,
        },
        Capability {
            operation: OperationId::ExtractAudio,
            label: "Extract Audio",
            icon: "audio-x-generic-symbolic",
            loss: LossClass::Lossy,
        },
        Capability {
            operation: OperationId::ExtractFrames,
            label: "Extract Frames",
            icon: "view-grid-symbolic",
            loss: LossClass::Lossy,
        },
        Capability {
            operation: OperationId::RemoveAudio,
            label: "Remove Audio",
            icon: "audio-volume-muted-symbolic",
            loss: LossClass::Lossy,
        },
        Capability {
            operation: OperationId::Inspect,
            label: "Inspect",
            icon: "dialog-information-symbolic",
            loss: LossClass::Lossless,
        },
        Capability {
            operation: OperationId::Rename,
            label: "Rename",
            icon: "document-edit-symbolic",
            loss: LossClass::Lossless,
        },
    ]
}

fn audio_capabilities() -> Vec<Capability> {
    vec![
        Capability {
            operation: OperationId::Convert,
            label: "Convert",
            icon: "document-save-as-symbolic",
            loss: LossClass::Configurable,
        },
        Capability {
            operation: OperationId::Compress,
            label: "Compress",
            icon: "edit-cut-symbolic",
            loss: LossClass::Configurable,
        },
        Capability {
            operation: OperationId::ChangeBitrate,
            label: "Change Bitrate",
            icon: "audio-volume-high-symbolic",
            loss: LossClass::Lossy,
        },
        Capability {
            operation: OperationId::Trim,
            label: "Trim",
            icon: "media-playlist-consecutive-symbolic",
            loss: LossClass::Lossy,
        },
        Capability {
            operation: OperationId::RemoveMetadata,
            label: "Remove Metadata",
            icon: "edit-clear-symbolic",
            loss: LossClass::Lossy,
        },
        Capability {
            operation: OperationId::Inspect,
            label: "Inspect",
            icon: "dialog-information-symbolic",
            loss: LossClass::Lossless,
        },
        Capability {
            operation: OperationId::Rename,
            label: "Rename",
            icon: "document-edit-symbolic",
            loss: LossClass::Lossless,
        },
    ]
}

fn pdf_capabilities() -> Vec<Capability> {
    vec![
        Capability {
            operation: OperationId::Convert,
            label: "Convert",
            icon: "document-save-as-symbolic",
            loss: LossClass::Lossy,
        },
        Capability {
            operation: OperationId::Rotate,
            label: "Rotate Pages",
            icon: "object-rotate-right-symbolic",
            loss: LossClass::Lossless,
        },
        Capability {
            operation: OperationId::Compress,
            label: "Compress",
            icon: "edit-cut-symbolic",
            loss: LossClass::Configurable,
        },
        Capability {
            operation: OperationId::Merge,
            label: "Merge",
            icon: "object-group-symbolic",
            loss: LossClass::Lossless,
        },
        Capability {
            operation: OperationId::Split,
            label: "Split",
            icon: "edit-cut-symbolic",
            loss: LossClass::Lossless,
        },
        Capability {
            operation: OperationId::OrganizePdf,
            label: "Organize Pages",
            icon: "view-list-symbolic",
            loss: LossClass::Lossless,
        },
        Capability {
            operation: OperationId::ExtractPages,
            label: "Extract Pages",
            icon: "document-page-setup-symbolic",
            loss: LossClass::Lossless,
        },
        Capability {
            operation: OperationId::RemoveMetadata,
            label: "Remove Metadata",
            icon: "edit-clear-symbolic",
            loss: LossClass::Lossy,
        },
        Capability {
            operation: OperationId::Inspect,
            label: "Inspect",
            icon: "dialog-information-symbolic",
            loss: LossClass::Lossless,
        },
        Capability {
            operation: OperationId::Rename,
            label: "Rename",
            icon: "document-edit-symbolic",
            loss: LossClass::Lossless,
        },
    ]
}
fn document_capabilities() -> Vec<Capability> {
    vec![
        Capability {
            operation: OperationId::Convert,
            label: "Convert",
            icon: "document-save-as-symbolic",
            loss: LossClass::Lossy,
        },
        Capability {
            operation: OperationId::Inspect,
            label: "Inspect",
            icon: "dialog-information-symbolic",
            loss: LossClass::Lossless,
        },
        Capability {
            operation: OperationId::Rename,
            label: "Rename",
            icon: "document-edit-symbolic",
            loss: LossClass::Lossless,
        },
    ]
}

fn slide_capabilities() -> Vec<Capability> {
    vec![
        Capability {
            operation: OperationId::Convert,
            label: "Convert",
            icon: "document-save-as-symbolic",
            loss: LossClass::Lossy,
        },
        Capability {
            operation: OperationId::Inspect,
            label: "Inspect",
            icon: "dialog-information-symbolic",
            loss: LossClass::Lossless,
        },
        Capability {
            operation: OperationId::Rename,
            label: "Rename",
            icon: "document-edit-symbolic",
            loss: LossClass::Lossless,
        },
    ]
}

fn spreadsheet_capabilities() -> Vec<Capability> {
    vec![
        Capability {
            operation: OperationId::Convert,
            label: "Convert",
            icon: "document-save-as-symbolic",
            loss: LossClass::Lossy,
        },
        Capability {
            operation: OperationId::Inspect,
            label: "Inspect",
            icon: "dialog-information-symbolic",
            loss: LossClass::Lossless,
        },
        Capability {
            operation: OperationId::Rename,
            label: "Rename",
            icon: "document-edit-symbolic",
            loss: LossClass::Lossless,
        },
    ]
}

fn subtitle_capabilities() -> Vec<Capability> {
    vec![
        Capability {
            operation: OperationId::Convert,
            label: "Convert",
            icon: "document-save-as-symbolic",
            loss: LossClass::Lossy,
        },
        Capability {
            operation: OperationId::Inspect,
            label: "Inspect",
            icon: "dialog-information-symbolic",
            loss: LossClass::Lossless,
        },
        Capability {
            operation: OperationId::Rename,
            label: "Rename",
            icon: "document-edit-symbolic",
            loss: LossClass::Lossless,
        },
    ]
}

fn archive_capabilities() -> Vec<Capability> {
    vec![
        Capability {
            operation: OperationId::Convert,
            label: "Convert",
            icon: "document-save-as-symbolic",
            loss: LossClass::Lossless,
        },
        Capability {
            operation: OperationId::ExtractArchive,
            label: "Extract",
            icon: "package-x-generic-symbolic",
            loss: LossClass::Lossless,
        },
        Capability {
            operation: OperationId::Inspect,
            label: "Inspect",
            icon: "dialog-information-symbolic",
            loss: LossClass::Lossless,
        },
        Capability {
            operation: OperationId::Rename,
            label: "Rename",
            icon: "document-edit-symbolic",
            loss: LossClass::Lossless,
        },
    ]
}

fn directory_capabilities() -> Vec<Capability> {
    vec![
        Capability {
            operation: OperationId::CreateArchive,
            label: "Create Archive",
            icon: "package-x-generic-symbolic",
            loss: LossClass::Lossless,
        },
        Capability {
            operation: OperationId::FindDuplicates,
            label: "Find Duplicates",
            icon: "edit-find-symbolic",
            loss: LossClass::Lossless,
        },
        Capability {
            operation: OperationId::Rename,
            label: "Rename",
            icon: "document-edit-symbolic",
            loss: LossClass::Lossless,
        },
    ]
}

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Return the full set of capabilities for a single detected file.
pub fn capabilities_for_file(file: &DetectedFile) -> Vec<Capability> {
    let mut capabilities = match file.kind {
        FileKind::Image => image_capabilities(),
        FileKind::Video => video_capabilities(),
        FileKind::Audio => audio_capabilities(),
        FileKind::Pdf => pdf_capabilities(),
        FileKind::Document => document_capabilities(),
        FileKind::Slide => slide_capabilities(),
        FileKind::Spreadsheet => spreadsheet_capabilities(),
        FileKind::Subtitle => subtitle_capabilities(),
        FileKind::Archive => archive_capabilities(),
        FileKind::Directory => directory_capabilities(),
        FileKind::Unknown => Vec::new(),
    };
    if file.kind == FileKind::Image && file.mime == "image/svg+xml" {
        // SVG is input-only: no SVG writer exists, so only conversions apply.
        capabilities.retain(|cap| {
            matches!(
                cap.operation,
                OperationId::Convert | OperationId::Inspect | OperationId::Rename
            )
        });
    }
    if file.kind == FileKind::Image && canonical_mime(&file.mime) == "image/bmp" {
        capabilities.retain(|cap| cap.operation != OperationId::Compress);
    }
    if file.kind == FileKind::Image
        && file.mime == "image/jpeg"
        && let Some(rotate) = capabilities
            .iter_mut()
            .find(|cap| cap.operation == OperationId::Rotate)
    {
        rotate.loss = LossClass::Lossless;
    }
    capabilities
}

/// Compute the exact intersection of capabilities across all selected files.
///
/// This is the set of operations available to the user when multiple files are
/// selected. An empty selection returns an empty list. If all files share a
/// capability (matched by `OperationId`), it appears in the result.
pub fn common_capabilities(files: &[DetectedFile]) -> Vec<Capability> {
    if files.is_empty() {
        return Vec::new();
    }

    // Start with the first file's capabilities.
    let mut common = capabilities_for_file(&files[0]);

    for file in &files[1..] {
        let other = capabilities_for_file(file);
        // Retain only those operations also present in `other`.
        common.retain_mut(|cap| {
            if let Some(matching) = other.iter().find(|other| other.operation == cap.operation) {
                cap.loss = cap.loss.combine(matching.loss);
                true
            } else {
                false
            }
        });
    }

    common
}

// ---------------------------------------------------------------------------
// Selection format compatibility
// ---------------------------------------------------------------------------

/// MIME types that name no concrete format. A file detected as one of these
/// can never be proven to match another file, so multi-file selections fail
/// closed.
const GENERIC_MIMES: &[&str] = &["", "application/octet-stream", "application/x-ole-storage"];

/// Alias MIME type → canonical MIME type for the same format.
const MIME_ALIASES: &[(&str, &str)] = &[
    ("image/jpg", "image/jpeg"),
    ("image/pjpeg", "image/jpeg"),
    ("image/tif", "image/tiff"),
    ("image/x-tiff", "image/tiff"),
    ("image/x-ms-bmp", "image/bmp"),
    ("image/x-bmp", "image/bmp"),
    ("image/heif", "image/heic"),
    ("audio/mp3", "audio/mpeg"),
    ("audio/mpeg3", "audio/mpeg"),
    ("audio/x-mpeg", "audio/mpeg"),
    ("audio/x-wav", "audio/wav"),
    ("audio/wave", "audio/wav"),
    ("audio/vnd.wave", "audio/wav"),
    ("audio/x-flac", "audio/flac"),
    ("audio/aiff", "audio/x-aiff"),
    ("audio/x-m4a", "audio/mp4"),
    ("audio/x-aac", "audio/aac"),
    ("video/avi", "video/x-msvideo"),
    ("video/msvideo", "video/x-msvideo"),
    ("application/x-zip-compressed", "application/zip"),
    ("application/x-gzip", "application/gzip"),
    ("application/x-rar-compressed", "application/vnd.rar"),
    ("application/x-rar", "application/vnd.rar"),
    ("text/x-subrip", "application/x-subrip"),
    ("application/x-srt", "application/x-subrip"),
    ("text/srt", "application/x-subrip"),
    ("application/rtf", "text/rtf"),
    ("application/x-rtf", "text/rtf"),
    ("text/x-markdown", "text/markdown"),
    ("application/powerpoint", "application/vnd.ms-powerpoint"),
    (
        "application/x-mspowerpoint",
        "application/vnd.ms-powerpoint",
    ),
    ("application/msexcel", "application/vnd.ms-excel"),
    ("application/x-msexcel", "application/vnd.ms-excel"),
    (
        "application/x-vnd.oasis.opendocument.spreadsheet",
        "application/vnd.oasis.opendocument.spreadsheet",
    ),
];

/// MIME type without parameters, folded onto its canonical alias.
fn canonical_mime(mime: &str) -> &str {
    let base = mime.split(';').next().unwrap_or(mime).trim();
    MIME_ALIASES
        .iter()
        .find(|(alias, _)| base.eq_ignore_ascii_case(alias))
        .map_or(base, |(_, canonical)| *canonical)
}

/// Extension of a plain-text file. `text/plain` is the one MIME type shared
/// by unrelated text formats, so only there the extension disambiguates.
fn plain_text_extension(path: &std::path::Path) -> Option<&str> {
    let extension = path.extension()?.to_str()?;
    Some(if extension.eq_ignore_ascii_case("text") {
        "txt"
    } else {
        extension
    })
}

/// Whether a MIME type names no concrete format.
fn is_generic_mime(mime: &str) -> bool {
    GENERIC_MIMES
        .iter()
        .any(|generic| mime.eq_ignore_ascii_case(generic))
}

/// Whether two detected files are in the same format: same kind and same
/// canonical content MIME (not the file extension, except for generic
/// `text/plain`). A generic MIME never matches, not even itself.
fn same_format(a: &DetectedFile, b: &DetectedFile) -> bool {
    if a.kind != b.kind {
        return false;
    }
    let (a_mime, b_mime) = (canonical_mime(&a.mime), canonical_mime(&b.mime));
    if is_generic_mime(a_mime) || is_generic_mime(b_mime) || !a_mime.eq_ignore_ascii_case(b_mime) {
        return false;
    }
    if !a_mime.eq_ignore_ascii_case("text/plain") {
        return true;
    }
    match (plain_text_extension(&a.path), plain_text_extension(&b.path)) {
        (None, None) => true,
        (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
        _ => false,
    }
}

/// Whether every file in the selection has one format, so a wheel may be
/// offered. Zero or one file is always compatible (a lone file of unknown
/// format keeps its file actions); two or more files need a provable common
/// format, so an undetermined format fails closed.
pub fn selection_formats_compatible(files: &[DetectedFile]) -> bool {
    match files {
        [] | [_] => true,
        [first, rest @ ..] => rest.iter().all(|file| same_format(first, file)),
    }
}

// ---------------------------------------------------------------------------
// Three Independent Wheels Contextual Capability Generators
// ---------------------------------------------------------------------------

/// Generate contextual items for the Conversion Wheel (Shift + Drag).
/// Displays target output formats supported for the dragged files.
pub(crate) fn conversion_wheel_items(files: &[DetectedFile]) -> Vec<WheelItem> {
    if files.is_empty() {
        return Vec::new();
    }
    if files.len() > 1 {
        let mut common = conversion_wheel_items(&files[..1]);
        for file in &files[1..] {
            let other = conversion_wheel_items(std::slice::from_ref(file));
            common.retain_mut(|item| {
                if let Some(matching) = other.iter().find(|other| other.action == item.action) {
                    item.loss = item.loss.combine(matching.loss);
                    true
                } else {
                    false
                }
            });
        }
        return common;
    }

    let mut items = match files[0].kind {
        FileKind::Image => vec![
            WheelItem {
                action: WheelAction::Convert(ConvertFormat::WebP),
                label: "WebP",
                icon: "image-x-generic-symbolic",
                loss: LossClass::Configurable,
                description: "Convert to WebP image",
            },
            WheelItem {
                action: WheelAction::Convert(ConvertFormat::Jpeg),
                label: "JPG",
                icon: "image-x-generic-symbolic",
                loss: LossClass::Lossy,
                description: "Convert to standard JPEG",
            },
            WheelItem {
                action: WheelAction::Convert(ConvertFormat::Png),
                label: "PNG",
                icon: "image-x-generic-symbolic",
                loss: LossClass::Lossless,
                description: "Convert to lossless PNG",
            },
            WheelItem {
                action: WheelAction::Convert(ConvertFormat::Heic),
                label: "HEIC",
                icon: "image-x-generic-symbolic",
                loss: LossClass::Lossy,
                description: "Convert to high-efficiency HEIC",
            },
            WheelItem {
                action: WheelAction::Convert(ConvertFormat::Tiff),
                label: "TIFF",
                icon: "image-x-generic-symbolic",
                loss: LossClass::Lossless,
                description: "Convert to uncompressed TIFF",
            },
            WheelItem {
                action: WheelAction::Convert(ConvertFormat::Avif),
                label: "AVIF",
                icon: "image-x-generic-symbolic",
                loss: LossClass::Lossy,
                description: "Convert to modern AVIF",
            },
            WheelItem {
                action: WheelAction::Convert(ConvertFormat::Bmp),
                label: "BMP",
                icon: "image-x-generic-symbolic",
                loss: LossClass::Lossless,
                description: "Convert to bitmap BMP",
            },
            WheelItem {
                action: WheelAction::Convert(ConvertFormat::Pdf),
                label: "PDF",
                icon: "x-office-document-symbolic",
                loss: LossClass::Lossless,
                description: "Export image(s) to PDF document",
            },
        ],
        FileKind::Video => vec![
            WheelItem {
                action: WheelAction::Convert(ConvertFormat::Mp4),
                label: "MP4",
                icon: "video-x-generic-symbolic",
                loss: LossClass::Configurable,
                description: "Convert to MP4 (H.264/AAC)",
            },
            WheelItem {
                action: WheelAction::Convert(ConvertFormat::Mov),
                label: "MOV",
                icon: "video-x-generic-symbolic",
                loss: LossClass::Configurable,
                description: "Convert to QuickTime MOV",
            },
            WheelItem {
                action: WheelAction::Convert(ConvertFormat::Mkv),
                label: "MKV",
                icon: "video-x-generic-symbolic",
                loss: LossClass::Configurable,
                description: "Convert to Matroska MKV",
            },
            WheelItem {
                action: WheelAction::Convert(ConvertFormat::Webm),
                label: "WebM",
                icon: "video-x-generic-symbolic",
                loss: LossClass::Configurable,
                description: "Convert to WebM (VP9/Opus)",
            },
            WheelItem {
                action: WheelAction::Convert(ConvertFormat::Avi),
                label: "AVI",
                icon: "video-x-generic-symbolic",
                loss: LossClass::Configurable,
                description: "Convert to AVI (MPEG-4/MP3)",
            },
            WheelItem {
                action: WheelAction::Convert(ConvertFormat::Wmv),
                label: "WMV",
                icon: "video-x-generic-symbolic",
                loss: LossClass::Lossy,
                description: "Convert to Windows Media Video",
            },
            WheelItem {
                action: WheelAction::Convert(ConvertFormat::Gif),
                label: "GIF",
                icon: "image-x-generic-symbolic",
                loss: LossClass::Lossy,
                description: "Convert to animated GIF",
            },
            WheelItem {
                action: WheelAction::Convert(ConvertFormat::Mp3),
                label: "MP3",
                icon: "audio-x-generic-symbolic",
                loss: LossClass::Lossy,
                description: "Export audio stream to MP3",
            },
        ],
        FileKind::Audio => vec![
            WheelItem {
                action: WheelAction::Convert(ConvertFormat::Mp3),
                label: "MP3",
                icon: "audio-x-generic-symbolic",
                loss: LossClass::Lossy,
                description: "Convert to MP3 audio",
            },
            WheelItem {
                action: WheelAction::Convert(ConvertFormat::Aac),
                label: "M4A",
                icon: "audio-x-generic-symbolic",
                loss: LossClass::Lossy,
                description: "Convert to M4A (AAC) audio",
            },
            WheelItem {
                action: WheelAction::Convert(ConvertFormat::Wav),
                label: "WAV",
                icon: "audio-x-generic-symbolic",
                loss: LossClass::Lossless,
                description: "Convert to uncompressed WAV",
            },
            WheelItem {
                action: WheelAction::Convert(ConvertFormat::Flac),
                label: "FLAC",
                icon: "audio-x-generic-symbolic",
                loss: LossClass::Lossless,
                description: "Convert to lossless FLAC",
            },
            WheelItem {
                action: WheelAction::Convert(ConvertFormat::Ogg),
                label: "OGG",
                icon: "audio-x-generic-symbolic",
                loss: LossClass::Lossy,
                description: "Convert to OGG Vorbis",
            },
            WheelItem {
                action: WheelAction::Convert(ConvertFormat::Opus),
                label: "Opus",
                icon: "audio-x-generic-symbolic",
                loss: LossClass::Lossy,
                description: "Convert to high-efficiency Opus",
            },
            WheelItem {
                action: WheelAction::Convert(ConvertFormat::Aiff),
                label: "AIFF",
                icon: "audio-x-generic-symbolic",
                loss: LossClass::Lossless,
                description: "Convert to uncompressed AIFF",
            },
            WheelItem {
                action: WheelAction::Convert(ConvertFormat::Wma),
                label: "WMA",
                icon: "audio-x-generic-symbolic",
                loss: LossClass::Lossy,
                description: "Convert to Windows Media Audio",
            },
        ],
        FileKind::Pdf => vec![
            WheelItem {
                action: WheelAction::Convert(ConvertFormat::Docx),
                label: "DOCX",
                icon: "x-office-document-symbolic",
                loss: LossClass::Lossless,
                description: "Convert to Microsoft Word document",
            },
            WheelItem {
                action: WheelAction::Convert(ConvertFormat::Pages),
                label: "PAGES",
                icon: "x-office-document-symbolic",
                loss: LossClass::Lossless,
                description: "Convert to Apple Pages document",
            },
            WheelItem {
                action: WheelAction::Convert(ConvertFormat::Pptx),
                label: "PPTX",
                icon: "x-office-document-symbolic",
                loss: LossClass::Lossless,
                description: "Convert to PowerPoint presentation",
            },
            WheelItem {
                action: WheelAction::Convert(ConvertFormat::Xlsx),
                label: "XLSX",
                icon: "x-office-document-symbolic",
                loss: LossClass::Lossless,
                description: "Convert to Excel spreadsheet",
            },
            WheelItem {
                action: WheelAction::Convert(ConvertFormat::Jpeg),
                label: "JPG",
                icon: "image-x-generic-symbolic",
                loss: LossClass::Lossy,
                description: "Render all pages to JPEG (300 DPI)",
            },
            WheelItem {
                action: WheelAction::Convert(ConvertFormat::Png),
                label: "PNG",
                icon: "image-x-generic-symbolic",
                loss: LossClass::Lossless,
                description: "Render all pages to PNG (300 DPI)",
            },
            WheelItem {
                action: WheelAction::Convert(ConvertFormat::Epub),
                label: "EPUB",
                icon: "x-office-document-symbolic",
                loss: LossClass::Lossless,
                description: "Convert to EPUB eBook",
            },
            WheelItem {
                action: WheelAction::Convert(ConvertFormat::Txt),
                label: "TXT",
                icon: "x-office-document-symbolic",
                loss: LossClass::Lossless,
                description: "Extract plain text from all pages",
            },
            WheelItem {
                action: WheelAction::Convert(ConvertFormat::Md),
                label: "MD",
                icon: "x-office-document-symbolic",
                loss: LossClass::Lossless,
                description: "Extract Markdown text from all pages",
            },
        ],
        FileKind::Document => vec![
            WheelItem {
                action: WheelAction::Convert(ConvertFormat::Docx),
                label: "DOCX",
                icon: "x-office-document-symbolic",
                loss: LossClass::Lossless,
                description: "Convert to Microsoft Word document",
            },
            WheelItem {
                action: WheelAction::Convert(ConvertFormat::Pages),
                label: "PAGES",
                icon: "x-office-document-symbolic",
                loss: LossClass::Lossless,
                description: "Convert to Apple Pages document",
            },
            WheelItem {
                action: WheelAction::Convert(ConvertFormat::Md),
                label: "Markdown",
                icon: "x-office-document-symbolic",
                loss: LossClass::Lossless,
                description: "Convert to Markdown document",
            },
            WheelItem {
                action: WheelAction::Convert(ConvertFormat::Txt),
                label: "TXT",
                icon: "x-office-document-symbolic",
                loss: LossClass::Lossless,
                description: "Convert to plain text document",
            },
            WheelItem {
                action: WheelAction::Convert(ConvertFormat::Epub),
                label: "EPUB",
                icon: "x-office-document-symbolic",
                loss: LossClass::Lossless,
                description: "Convert to EPUB eBook",
            },
            WheelItem {
                action: WheelAction::Convert(ConvertFormat::Html),
                label: "HTML",
                icon: "x-office-document-symbolic",
                loss: LossClass::Lossless,
                description: "Export to HTML document",
            },
            WheelItem {
                action: WheelAction::Convert(ConvertFormat::Pdf),
                label: "PDF",
                icon: "x-office-document-symbolic",
                loss: LossClass::Lossless,
                description: "Export document to PDF",
            },
        ],
        FileKind::Slide => vec![
            WheelItem {
                action: WheelAction::Convert(ConvertFormat::Pdf),
                label: "PDF",
                icon: "x-office-document-symbolic",
                loss: LossClass::Lossless,
                description: "Export presentation to PDF document",
            },
            WheelItem {
                action: WheelAction::Convert(ConvertFormat::Jpeg),
                label: "JPG",
                icon: "image-x-generic-symbolic",
                loss: LossClass::Lossy,
                description: "Render slides to high-quality JPG images",
            },
            WheelItem {
                action: WheelAction::Convert(ConvertFormat::Png),
                label: "PNG",
                icon: "image-x-generic-symbolic",
                loss: LossClass::Lossless,
                description: "Render slides to lossless PNG images",
            },
        ],
        FileKind::Spreadsheet => vec![
            WheelItem {
                action: WheelAction::Convert(ConvertFormat::Xlsx),
                label: "XLSX",
                icon: "x-office-spreadsheet-symbolic",
                loss: LossClass::Lossless,
                description: "Convert to Microsoft Excel spreadsheet",
            },
            WheelItem {
                action: WheelAction::Convert(ConvertFormat::Ods),
                label: "ODS",
                icon: "x-office-spreadsheet-symbolic",
                loss: LossClass::Lossless,
                description: "Convert to OpenDocument spreadsheet",
            },
            WheelItem {
                action: WheelAction::Convert(ConvertFormat::Csv),
                label: "CSV",
                icon: "x-office-spreadsheet-symbolic",
                loss: LossClass::Lossless,
                description: "Export to Comma-Separated Values",
            },
            WheelItem {
                action: WheelAction::Convert(ConvertFormat::Tsv),
                label: "TSV",
                icon: "x-office-spreadsheet-symbolic",
                loss: LossClass::Lossless,
                description: "Export to Tab-Separated Values",
            },
            WheelItem {
                action: WheelAction::Convert(ConvertFormat::Pdf),
                label: "PDF",
                icon: "x-office-document-symbolic",
                loss: LossClass::Lossless,
                description: "Export spreadsheet to PDF document",
            },
        ],
        FileKind::Subtitle => vec![
            WheelItem {
                action: WheelAction::Convert(ConvertFormat::Srt),
                label: "SRT",
                icon: "x-office-document-symbolic",
                loss: LossClass::Lossless,
                description: "Convert to SubRip subtitle format",
            },
            WheelItem {
                action: WheelAction::Convert(ConvertFormat::Vtt),
                label: "VTT",
                icon: "x-office-document-symbolic",
                loss: LossClass::Lossless,
                description: "Convert to WebVTT subtitle format",
            },
            WheelItem {
                action: WheelAction::Convert(ConvertFormat::Txt),
                label: "TXT",
                icon: "x-office-document-symbolic",
                loss: LossClass::Lossless,
                description: "Export subtitle transcript to plain text",
            },
        ],
        FileKind::Archive => vec![
            WheelItem {
                action: WheelAction::Convert(ConvertFormat::Zip),
                label: "ZIP",
                icon: "package-x-generic-symbolic",
                loss: LossClass::Lossless,
                description: "Convert archive to ZIP",
            },
            WheelItem {
                action: WheelAction::Convert(ConvertFormat::Tar),
                label: "TAR",
                icon: "package-x-generic-symbolic",
                loss: LossClass::Lossless,
                description: "Convert archive to TAR",
            },
            WheelItem {
                action: WheelAction::Convert(ConvertFormat::TarGz),
                label: "GZIP",
                icon: "package-x-generic-symbolic",
                loss: LossClass::Lossless,
                description: "Convert archive to GZIP (TAR.GZ)",
            },
        ],
        _ => Vec::new(),
    };
    for item in &mut items {
        if let WheelAction::Convert(format) = item.action {
            item.loss = conversion_loss(&files[0], format, item.loss);
        }
    }
    items
}

/// A lossless target codec alone does not make a conversion lossless: the
/// source may contain animation, vectors, high-depth pixels, layout or styling
/// that the selected backend does not preserve.
fn conversion_loss(
    file: &DetectedFile,
    format: ConvertFormat,
    target_loss: LossClass,
) -> LossClass {
    match file.kind {
        FileKind::Pdf
        | FileKind::Document
        | FileKind::Slide
        | FileKind::Spreadsheet
        | FileKind::Subtitle
        | FileKind::Video
        | FileKind::Audio => LossClass::Lossy,
        FileKind::Image => match format {
            ConvertFormat::Png | ConvertFormat::Tiff | ConvertFormat::Bmp | ConvertFormat::Pdf
                if matches!(
                    file.mime.as_str(),
                    "image/jpeg" | "image/bmp" | "image/x-ms-bmp"
                ) =>
            {
                LossClass::Lossless
            }
            ConvertFormat::WebP
                if matches!(
                    file.mime.as_str(),
                    "image/jpeg" | "image/bmp" | "image/x-ms-bmp"
                ) =>
            {
                LossClass::Configurable
            }
            _ => LossClass::Lossy,
        },
        _ => target_loss,
    }
}

/// ZIP-based office formats whose parts can be repacked without changing
/// content.
fn is_zip_office_mime(mime: &str) -> bool {
    matches!(
        mime,
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
            | "application/vnd.openxmlformats-officedocument.presentationml.presentation"
            | "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"
            | "application/vnd.oasis.opendocument.spreadsheet"
            | "application/vnd.oasis.opendocument.text"
            | "application/vnd.oasis.opendocument.presentation"
            | "application/epub+zip"
    )
}

/// Generate contextual items for the Processing Tools Wheel (Ctrl + Drag).
/// Displays operations such as compression, resizing, cropping, trimming, and PDF organization.
pub(crate) fn processing_tools_wheel_items(files: &[DetectedFile]) -> Vec<WheelItem> {
    if files.is_empty() {
        return Vec::new();
    }
    if files.len() > 1 {
        let mut common = processing_tools_wheel_items(&files[..1]);
        for file in &files[1..] {
            let other = processing_tools_wheel_items(std::slice::from_ref(file));
            common.retain_mut(|item| {
                if let Some(matching) = other.iter().find(|other| other.action == item.action) {
                    item.loss = item.loss.combine(matching.loss);
                    true
                } else {
                    false
                }
            });
        }
        // Merge is meaningful only for a homogeneous PDF selection.
        if files.iter().all(|file| file.kind == FileKind::Pdf) {
            common.insert(
                1,
                WheelItem {
                    action: WheelAction::Tool(OperationId::Merge),
                    label: "Merge",
                    icon: "list-add-symbolic",
                    loss: LossClass::Lossless,
                    description: "Combine PDFs into a single file",
                },
            );
        }
        return common;
    }

    let mut items = match files[0].kind {
        FileKind::Image if files[0].mime == "image/svg+xml" => Vec::new(),
        FileKind::Image => vec![
            WheelItem {
                action: WheelAction::Tool(OperationId::Compress),
                label: "Compress",
                icon: "view-dual-symbolic",
                loss: LossClass::Configurable,
                description: "Lossless optimization or lossy compression",
            },
            WheelItem {
                action: WheelAction::Tool(OperationId::Resize),
                label: "Resize",
                icon: "view-fullscreen-symbolic",
                loss: LossClass::Configurable,
                description: "Resize image dimensions",
            },
            WheelItem {
                action: WheelAction::Tool(OperationId::Crop),
                label: "Crop",
                icon: "edit-cut-symbolic",
                loss: LossClass::Lossy,
                description: "Crop image area",
            },
            WheelItem {
                action: WheelAction::Tool(OperationId::Rotate),
                label: "Rotate",
                icon: "object-rotate-right-symbolic",
                loss: LossClass::Lossless,
                description: "Rotate 90 degrees clockwise",
            },
            WheelItem {
                action: WheelAction::Tool(OperationId::RemoveMetadata),
                label: "Strip Metadata",
                icon: "edit-clear-symbolic",
                loss: LossClass::Lossless,
                description: "Scrub EXIF and metadata",
            },
        ],
        FileKind::Video => vec![
            WheelItem {
                action: WheelAction::Tool(OperationId::Compress),
                label: "Compress",
                icon: "view-dual-symbolic",
                loss: LossClass::Lossy,
                description: "Compress video stream",
            },
            WheelItem {
                action: WheelAction::Tool(OperationId::Trim),
                label: "Trim",
                icon: "edit-cut-symbolic",
                loss: LossClass::Lossy,
                description: "Trim video duration",
            },
            WheelItem {
                action: WheelAction::Tool(OperationId::ExtractAudio),
                label: "Extract Audio",
                icon: "audio-x-generic-symbolic",
                loss: LossClass::Configurable,
                description: "Extract audio soundtrack",
            },
            WheelItem {
                action: WheelAction::Tool(OperationId::RemoveAudio),
                label: "Mute Audio",
                icon: "audio-volume-muted-symbolic",
                loss: LossClass::Lossless,
                description: "Remove audio stream from video",
            },
            WheelItem {
                action: WheelAction::Tool(OperationId::ExtractFrames),
                label: "Extract Frames",
                icon: "camera-photo-symbolic",
                loss: LossClass::Lossy,
                description: "Extract still frames",
            },
        ],
        FileKind::Audio => vec![
            WheelItem {
                action: WheelAction::Tool(OperationId::Compress),
                label: "Compress",
                icon: "view-dual-symbolic",
                loss: LossClass::Lossy,
                description: "Compress audio bitrate",
            },
            WheelItem {
                action: WheelAction::Tool(OperationId::Trim),
                label: "Trim",
                icon: "edit-cut-symbolic",
                loss: LossClass::Lossy,
                description: "Trim audio clip",
            },
            WheelItem {
                action: WheelAction::Tool(OperationId::ChangeBitrate),
                label: "Bitrate",
                icon: "audio-volume-high-symbolic",
                loss: LossClass::Configurable,
                description: "Adjust audio bitrate",
            },
            WheelItem {
                action: WheelAction::Tool(OperationId::RemoveMetadata),
                label: "Strip Metadata",
                icon: "edit-clear-symbolic",
                loss: LossClass::Lossless,
                description: "Scrub ID3 and audio tags",
            },
        ],
        FileKind::Pdf => {
            let mut items = vec![
                WheelItem {
                    action: WheelAction::Tool(OperationId::OrganizePdf),
                    label: "Organize PDF",
                    icon: "view-paged-symbolic",
                    loss: LossClass::Lossless,
                    description: "Visual page organizer workspace",
                },
                WheelItem {
                    action: WheelAction::Tool(OperationId::Compress),
                    label: "Compress",
                    icon: "view-dual-symbolic",
                    loss: LossClass::Configurable,
                    description: "Shrink images inside the PDF; text stays sharp",
                },
                WheelItem {
                    action: WheelAction::Tool(OperationId::Rotate),
                    label: "Rotate Pages",
                    icon: "object-rotate-right-symbolic",
                    loss: LossClass::Lossless,
                    description: "Rotate document pages",
                },
                WheelItem {
                    action: WheelAction::Tool(OperationId::Split),
                    label: "Split",
                    icon: "edit-cut-symbolic",
                    loss: LossClass::Lossless,
                    description: "Split PDF into pages or ranges",
                },
            ];
            if files.len() >= 2 {
                items.insert(
                    1,
                    WheelItem {
                        action: WheelAction::Tool(OperationId::Merge),
                        label: "Merge",
                        icon: "list-add-symbolic",
                        loss: LossClass::Lossless,
                        description: "Combine PDFs into a single file",
                    },
                );
            }
            items
        }
        FileKind::Document | FileKind::Slide | FileKind::Spreadsheet => {
            let mut items = Vec::new();
            if is_zip_office_mime(&files[0].mime) {
                items.push(WheelItem {
                    action: WheelAction::Tool(OperationId::Compress),
                    label: "Compress",
                    icon: "view-dual-symbolic",
                    loss: LossClass::Configurable,
                    description: "Shrink embedded images and repack the document",
                });
            }
            items.push(WheelItem {
                action: WheelAction::Tool(OperationId::Inspect),
                label: "Inspect",
                icon: "dialog-information-symbolic",
                loss: LossClass::Lossless,
                description: match files[0].kind {
                    FileKind::Slide => "Inspect presentation slides and metadata",
                    FileKind::Spreadsheet => "Inspect spreadsheet structure and sheets",
                    _ => "Inspect document metadata and structure",
                },
            });
            items
        }
        FileKind::Subtitle => vec![WheelItem {
            action: WheelAction::Tool(OperationId::Inspect),
            label: "Inspect",
            icon: "dialog-information-symbolic",
            loss: LossClass::Lossless,
            description: "Inspect subtitle cues and timing",
        }],
        FileKind::Archive => vec![
            WheelItem {
                action: WheelAction::Tool(OperationId::ExtractArchive),
                label: "Extract",
                icon: "package-x-generic-symbolic",
                loss: LossClass::Lossless,
                description: "Extract archive safely",
            },
            WheelItem {
                action: WheelAction::Tool(OperationId::Inspect),
                label: "Inspect",
                icon: "dialog-information-symbolic",
                loss: LossClass::Lossless,
                description: "Inspect archive contents",
            },
        ],
        FileKind::Directory => vec![WheelItem {
            action: WheelAction::Tool(OperationId::CreateArchive),
            label: "Create Archive",
            icon: "package-x-generic-symbolic",
            loss: LossClass::Lossless,
            description: "Compress folder into archive",
        }],
        FileKind::Unknown => Vec::new(),
    };
    // Descriptive metadata is editable where the container can carry it.
    let editable = match files[0].kind {
        FileKind::Image => matches!(
            files[0].mime.as_str(),
            "image/jpeg" | "image/png" | "image/tiff"
        ),
        FileKind::Video | FileKind::Audio | FileKind::Pdf => true,
        _ => false,
    };
    if editable {
        let at = items
            .iter()
            .position(|i| i.action == WheelAction::Tool(OperationId::RemoveMetadata))
            .map_or(items.len(), |p| p + 1);
        items.insert(
            at,
            WheelItem {
                action: WheelAction::Tool(OperationId::EditMetadata),
                label: "Edit Metadata",
                icon: "document-properties-symbolic",
                loss: LossClass::Lossless,
                description: "Edit title, author, description and other tags",
            },
        );
    }
    let capabilities = capabilities_for_file(&files[0]);
    if files[0].kind == FileKind::Image
        && !capabilities
            .iter()
            .any(|cap| cap.operation == OperationId::Compress)
    {
        items.retain(|item| item.action != WheelAction::Tool(OperationId::Compress));
    }
    for item in &mut items {
        if let WheelAction::Tool(operation) = item.action
            && let Some(capability) = capabilities.iter().find(|cap| cap.operation == operation)
        {
            item.loss = capability.loss;
        }
    }
    items
}

/// Generate contextual items for the File Actions Wheel (Alt + Drag).
/// Displays operations such as copying, moving, duplicating, copying paths, and other file-management actions.
pub(crate) fn file_actions_wheel_items(_files: &[DetectedFile]) -> Vec<WheelItem> {
    vec![
        WheelItem {
            action: WheelAction::FileAction(FileManagementAction::Share),
            label: "Share",
            icon: "document-send-symbolic",
            loss: LossClass::Lossless,
            description: "Share files with another device",
        },
        WheelItem {
            action: WheelAction::FileAction(FileManagementAction::SendBluetooth),
            label: "Send via Bluetooth",
            icon: "document-send-symbolic",
            loss: LossClass::Lossless,
            description: "Choose a paired phone and send files over Bluetooth",
        },
        WheelItem {
            action: WheelAction::FileAction(FileManagementAction::Float),
            label: "Float Shelf",
            icon: "view-restore-symbolic",
            loss: LossClass::Lossless,
            description: "Keep files in a floating shelf window",
        },
        WheelItem {
            action: WheelAction::FileAction(FileManagementAction::Copy),
            label: "Copy",
            icon: "edit-copy-symbolic",
            loss: LossClass::Lossless,
            description: "Copy files to clipboard ready to paste",
        },
        WheelItem {
            action: WheelAction::FileAction(FileManagementAction::Move),
            label: "Move",
            icon: "edit-cut-symbolic",
            loss: LossClass::Lossless,
            description: "Choose destination and move files there",
        },
        WheelItem {
            action: WheelAction::FileAction(FileManagementAction::CopyPath),
            label: "Copy Path",
            icon: "edit-paste-symbolic",
            loss: LossClass::Lossless,
            description: "Copy file paths to clipboard (one per line)",
        },
        WheelItem {
            action: WheelAction::FileAction(FileManagementAction::Terminal),
            label: "Terminal",
            icon: "utilities-terminal-symbolic",
            loss: LossClass::Lossless,
            description: "Open containing folder in Terminal",
        },
        WheelItem {
            action: WheelAction::FileAction(FileManagementAction::Rename),
            label: "Rename",
            icon: "document-edit-symbolic",
            loss: LossClass::Lossless,
            description: "Batch rename or normalize filename",
        },
        WheelItem {
            action: WheelAction::FileAction(FileManagementAction::Duplicate),
            label: "Duplicate",
            icon: "document-new-symbolic",
            loss: LossClass::Lossless,
            description: "Create a duplicate beside the original",
        },
    ]
}

/// A wheel action the user chose to hide for one file kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct HiddenWheelAction {
    pub kind: FileKind,
    pub action: WheelAction,
}

/// Return the wheel items for the given category and selection, minus any
/// action the user hid for a file kind present in the selection.
///
/// A selection of more than one format yields no items in every category:
/// this is the single boundary through which all frontends obtain wheel items.
pub fn wheel_items_for_category(
    category: WheelCategory,
    files: &[DetectedFile],
    hidden: &[HiddenWheelAction],
) -> Vec<WheelItem> {
    if !selection_formats_compatible(files) {
        return Vec::new();
    }
    let mut items = match category {
        WheelCategory::Conversion => conversion_wheel_items(files),
        WheelCategory::ProcessingTools => processing_tools_wheel_items(files),
        WheelCategory::FileActions => file_actions_wheel_items(files),
    };
    items.retain(|item| {
        !hidden
            .iter()
            .any(|h| h.action == item.action && files.iter().any(|f| f.kind == h.kind))
    });
    items
}

/// Every wheel item a file kind can offer in `category`, for configuring
/// which actions are shown. Uses representative MIME types for the kind.
pub fn configurable_wheel_items(kind: FileKind, category: WheelCategory) -> Vec<WheelItem> {
    let mimes: &[&str] = match kind {
        FileKind::Image => &["image/png", "image/jpeg"],
        FileKind::Video => &["video/mp4", "video/webm"],
        FileKind::Audio => &["audio/mpeg", "audio/flac"],
        FileKind::Pdf => &["application/pdf"],
        FileKind::Document => &[
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
            "text/plain",
        ],
        FileKind::Slide => {
            &["application/vnd.openxmlformats-officedocument.presentationml.presentation"]
        }
        FileKind::Spreadsheet => &[
            "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
            "text/csv",
        ],
        FileKind::Subtitle => &["application/x-subrip", "text/vtt"],
        FileKind::Archive => &["application/zip", "application/gzip"],
        FileKind::Directory => &["inode/directory"],
        FileKind::Unknown => &[],
    };
    let mut items: Vec<WheelItem> = Vec::new();
    for mime in mimes {
        let file = DetectedFile {
            path: std::path::PathBuf::new(),
            kind,
            mime: (*mime).to_owned(),
            size: 0,
        };
        for item in wheel_items_for_category(category, std::slice::from_ref(&file), &[]) {
            if !items.iter().any(|i| i.action == item.action) {
                items.push(item);
            }
        }
    }
    items
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::detection::{DetectedFile, FileKind};
    use std::path::PathBuf;

    fn make_file(kind: FileKind) -> DetectedFile {
        DetectedFile {
            path: PathBuf::from(match kind {
                FileKind::Image => "photo.png",
                FileKind::Video => "clip.mp4",
                FileKind::Audio => "track.mp3",
                FileKind::Pdf => "doc.pdf",
                FileKind::Document => "doc.docx",
                FileKind::Slide => "presentation.pptx",
                FileKind::Spreadsheet => "sheet.xlsx",
                FileKind::Subtitle => "caption.srt",
                FileKind::Archive => "bundle.zip",
                FileKind::Directory => "folder",
                FileKind::Unknown => "blob.xyz",
            }),
            kind,
            mime: "test/test".to_owned(),
            size: 1024,
        }
    }

    // --- Single-file capabilities -------------------------------------------

    #[test]
    fn image_has_convert_compress_resize() {
        let caps = capabilities_for_file(&make_file(FileKind::Image));
        let ops: Vec<_> = caps.iter().map(|c| c.operation).collect();
        assert!(ops.contains(&OperationId::Convert));
        assert!(ops.contains(&OperationId::Compress));
        assert!(ops.contains(&OperationId::Resize));
        assert!(ops.contains(&OperationId::Crop));
        assert!(ops.contains(&OperationId::Rotate));
        assert!(ops.contains(&OperationId::RemoveMetadata));
        assert!(ops.contains(&OperationId::Inspect));
        assert!(ops.contains(&OperationId::Rename));
        // Video-only ops must not appear.
        assert!(!ops.contains(&OperationId::Trim));
        assert!(!ops.contains(&OperationId::ExtractAudio));
    }

    #[test]
    fn bmp_omits_compress_but_keeps_image_tools() {
        let mut file = make_file(FileKind::Image);
        file.path.set_extension("bmp");
        for mime in ["image/bmp", "image/x-ms-bmp", "image/x-bmp"] {
            file.mime = mime.to_owned();
            let items = wheel_items_for_category(
                WheelCategory::ProcessingTools,
                std::slice::from_ref(&file),
                &[],
            );
            assert!(
                !items
                    .iter()
                    .any(|item| item.action == WheelAction::Tool(OperationId::Compress))
            );
            assert!(
                items
                    .iter()
                    .any(|item| item.action == WheelAction::Tool(OperationId::Resize))
            );
            assert!(
                !capabilities_for_file(&file)
                    .iter()
                    .any(|cap| cap.operation == OperationId::Compress)
            );
        }
    }

    #[test]
    fn video_has_trim_and_extract_audio() {
        let caps = capabilities_for_file(&make_file(FileKind::Video));
        let ops: Vec<_> = caps.iter().map(|c| c.operation).collect();
        assert!(ops.contains(&OperationId::Trim));
        assert!(ops.contains(&OperationId::ExtractAudio));
        assert!(ops.contains(&OperationId::ExtractFrames));
        assert!(ops.contains(&OperationId::RemoveAudio));
        // Image-only ops must not appear.
        assert!(!ops.contains(&OperationId::Crop));
        assert!(!ops.contains(&OperationId::Resize));
    }

    #[test]
    fn audio_capabilities_correct() {
        let caps = capabilities_for_file(&make_file(FileKind::Audio));
        let ops: Vec<_> = caps.iter().map(|c| c.operation).collect();
        assert!(ops.contains(&OperationId::Convert));
        assert!(ops.contains(&OperationId::Compress));
        assert!(ops.contains(&OperationId::ChangeBitrate));
        assert!(ops.contains(&OperationId::Trim));
        assert!(ops.contains(&OperationId::RemoveMetadata));
        assert!(!ops.contains(&OperationId::Resize));
        assert!(!ops.contains(&OperationId::ExtractAudio));
    }

    #[test]
    fn pdf_capabilities_correct() {
        let caps = capabilities_for_file(&make_file(FileKind::Pdf));
        let ops: Vec<_> = caps.iter().map(|c| c.operation).collect();
        assert!(ops.contains(&OperationId::Merge));
        assert!(ops.contains(&OperationId::Split));
        assert!(ops.contains(&OperationId::OrganizePdf));
        assert!(ops.contains(&OperationId::ExtractPages));
        assert!(ops.contains(&OperationId::Convert));
        assert!(ops.contains(&OperationId::Rotate));
    }

    #[test]
    fn archive_capabilities_correct() {
        let caps = capabilities_for_file(&make_file(FileKind::Archive));
        let ops: Vec<_> = caps.iter().map(|c| c.operation).collect();
        assert!(ops.contains(&OperationId::ExtractArchive));
        assert!(ops.contains(&OperationId::Inspect));
        assert!(!ops.contains(&OperationId::Compress));
    }

    #[test]
    fn directory_capabilities_correct() {
        let caps = capabilities_for_file(&make_file(FileKind::Directory));
        let ops: Vec<_> = caps.iter().map(|c| c.operation).collect();
        assert!(ops.contains(&OperationId::CreateArchive));
        assert!(ops.contains(&OperationId::FindDuplicates));
        assert!(ops.contains(&OperationId::Rename));
    }

    #[test]
    fn unknown_has_no_capabilities() {
        let caps = capabilities_for_file(&make_file(FileKind::Unknown));
        assert!(caps.is_empty());
    }

    // --- Intersection (common_capabilities) ---------------------------------

    #[test]
    fn empty_selection_returns_empty() {
        let caps = common_capabilities(&[]);
        assert!(caps.is_empty());
    }

    #[test]
    fn single_file_selection_returns_full_set() {
        let file = make_file(FileKind::Image);
        let single = capabilities_for_file(&file);
        let common = common_capabilities(&[file]);
        assert_eq!(
            single.iter().map(|c| c.operation).collect::<Vec<_>>(),
            common.iter().map(|c| c.operation).collect::<Vec<_>>(),
        );
    }

    #[test]
    fn two_images_keep_all_image_ops() {
        let a = make_file(FileKind::Image);
        let b = make_file(FileKind::Image);
        let common = common_capabilities(&[a, b]);
        let image_caps = image_capabilities();
        assert_eq!(common.len(), image_caps.len());
    }

    #[test]
    fn image_and_video_intersection() {
        let img = make_file(FileKind::Image);
        let vid = make_file(FileKind::Video);
        let common = common_capabilities(&[img, vid]);
        let ops: Vec<_> = common.iter().map(|c| c.operation).collect();
        // Both have Convert, Compress, Inspect, Rename.
        assert!(ops.contains(&OperationId::Convert));
        assert!(ops.contains(&OperationId::Compress));
        assert!(ops.contains(&OperationId::Inspect));
        assert!(ops.contains(&OperationId::Rename));
        // Image-only Resize and Video-only Trim should not survive.
        assert!(!ops.contains(&OperationId::Resize));
        assert!(!ops.contains(&OperationId::Trim));
    }

    #[test]
    fn image_and_unknown_gives_empty() {
        let img = make_file(FileKind::Image);
        let unk = make_file(FileKind::Unknown);
        let common = common_capabilities(&[img, unk]);
        assert!(common.is_empty());
    }

    #[test]
    fn mixed_three_way_intersection() {
        let img = make_file(FileKind::Image);
        let vid = make_file(FileKind::Video);
        let aud = make_file(FileKind::Audio);
        let common = common_capabilities(&[img, vid, aud]);
        let ops: Vec<_> = common.iter().map(|c| c.operation).collect();
        // All three share Convert, Inspect, Rename.
        assert!(ops.contains(&OperationId::Convert));
        assert!(ops.contains(&OperationId::Inspect));
        assert!(ops.contains(&OperationId::Rename));
        // Compress is on all three.
        assert!(ops.contains(&OperationId::Compress));
        // RemoveMetadata is on Image and Audio but NOT Video.
        assert!(!ops.contains(&OperationId::RemoveMetadata));
        // ChangeBitrate is Audio only.
        assert!(!ops.contains(&OperationId::ChangeBitrate));
    }

    #[test]
    fn audio_and_video_intersection() {
        let aud = make_file(FileKind::Audio);
        let vid = make_file(FileKind::Video);
        let common = common_capabilities(&[aud, vid]);
        let ops: Vec<_> = common.iter().map(|c| c.operation).collect();
        assert!(ops.contains(&OperationId::Convert));
        assert!(ops.contains(&OperationId::Compress));
        assert!(ops.contains(&OperationId::Trim));
        assert!(ops.contains(&OperationId::Inspect));
        assert!(ops.contains(&OperationId::Rename));
        assert!(!ops.contains(&OperationId::ChangeBitrate));
        assert!(!ops.contains(&OperationId::RemoveMetadata));
        assert!(!ops.contains(&OperationId::ExtractAudio));
        assert!(!ops.contains(&OperationId::ExtractFrames));
        assert!(!ops.contains(&OperationId::RemoveAudio));
    }

    #[test]
    fn multiple_audio_files_retain_change_bitrate() {
        let aud1 = make_file(FileKind::Audio);
        let aud2 = make_file(FileKind::Audio);
        let common = common_capabilities(&[aud1, aud2]);
        let ops: Vec<_> = common.iter().map(|c| c.operation).collect();
        assert!(ops.contains(&OperationId::ChangeBitrate));
        assert!(ops.contains(&OperationId::Convert));
        assert!(ops.contains(&OperationId::Compress));
        assert!(ops.contains(&OperationId::Trim));
        assert!(ops.contains(&OperationId::RemoveMetadata));
    }

    #[test]
    fn pdf_and_archive_intersection() {
        let pdf = make_file(FileKind::Pdf);
        let zip = make_file(FileKind::Archive);
        let common = common_capabilities(&[pdf, zip]);
        let ops: Vec<_> = common.iter().map(|c| c.operation).collect();
        // Both share Inspect and Rename only.
        assert!(ops.contains(&OperationId::Inspect));
        assert!(ops.contains(&OperationId::Rename));
        assert!(!ops.contains(&OperationId::Merge));
        assert!(!ops.contains(&OperationId::ExtractArchive));
    }

    // --- Labels and icons are stable ----------------------------------------

    #[test]
    fn labels_not_empty() {
        for kind in [
            FileKind::Image,
            FileKind::Video,
            FileKind::Audio,
            FileKind::Pdf,
            FileKind::Archive,
            FileKind::Directory,
        ] {
            for cap in capabilities_for_file(&make_file(kind)) {
                assert!(!cap.label.is_empty(), "{:?} has empty label", cap.operation);
                assert!(!cap.icon.is_empty(), "{:?} has empty icon", cap.operation);
            }
        }
    }

    // --- Loss class is explicit for all capabilities ------------------------

    #[test]
    fn all_caps_have_explicit_loss() {
        for kind in [
            FileKind::Image,
            FileKind::Video,
            FileKind::Audio,
            FileKind::Pdf,
            FileKind::Archive,
            FileKind::Directory,
        ] {
            for cap in capabilities_for_file(&make_file(kind)) {
                // This just ensures no Default-constructed LossClass sneaks in.
                match cap.loss {
                    LossClass::Lossless | LossClass::Lossy | LossClass::Configurable => {}
                }
            }
        }
    }

    // --- OperationId serialisation round-trip --------------------------------

    #[test]
    fn operation_id_serde_round_trip() {
        for &op in OperationId::ALL {
            let json = serde_json::to_string(&op).unwrap();
            let back: OperationId = serde_json::from_str(&json).unwrap();
            assert_eq!(op, back);
        }
    }

    // --- Capability serialization ------------------------------------------

    #[test]
    fn capability_serializes_for_ui_transport() {
        let cap = Capability {
            operation: OperationId::Convert,
            label: "Convert",
            icon: "document-save-as-symbolic",
            loss: LossClass::Configurable,
        };
        let json = serde_json::to_string(&cap).unwrap();
        assert!(json.contains("\"label\":\"Convert\""));
        assert!(json.contains("\"operation\":\"Convert\""));
    }

    // --- CapabilityProvider trait test --------------------------------------

    #[test]
    fn default_capability_provider_matches_common_capabilities() {
        let provider = DefaultCapabilityProvider;
        let img = make_file(FileKind::Image);
        let vid = make_file(FileKind::Video);
        let selection = [img, vid];
        assert_eq!(
            provider.capabilities(&selection),
            common_capabilities(&selection)
        );
    }
    // --- Three Independent Wheels Tests -------------------------------------

    #[test]
    fn test_conversion_wheel_items_contextual() {
        let img = make_file(FileKind::Image);
        let items = conversion_wheel_items(&[img]);
        assert!(!items.is_empty());
        assert!(items.iter().any(|i| i.label == "JPG"));
        assert!(items.iter().any(|i| i.label == "PNG"));
        assert!(items.iter().any(|i| i.label == "WebP"));
        assert!(items.iter().any(|i| i.label == "HEIC"));
        assert!(items.iter().any(|i| i.label == "TIFF"));
        assert!(items.iter().any(|i| i.label == "AVIF"));
        assert!(items.iter().any(|i| i.label == "BMP"));
        assert!(items.iter().any(|i| i.label == "PDF"));

        let vid = make_file(FileKind::Video);
        let vid_items = conversion_wheel_items(&[vid]);
        assert_eq!(vid_items.len(), 8);
        assert!(vid_items.iter().any(|i| i.label == "MP4"));
        assert!(vid_items.iter().any(|i| i.label == "MOV"));
        assert!(vid_items.iter().any(|i| i.label == "MKV"));
        assert!(vid_items.iter().any(|i| i.label == "WebM"));
        assert!(vid_items.iter().any(|i| i.label == "AVI"));
        assert!(vid_items.iter().any(|i| i.label == "WMV"));
        assert!(vid_items.iter().any(|i| i.label == "GIF"));
        assert!(vid_items.iter().any(|i| i.label == "MP3"));

        let aud = make_file(FileKind::Audio);
        let aud_items = conversion_wheel_items(&[aud]);
        assert_eq!(aud_items.len(), 8);
        assert!(aud_items.iter().any(|i| i.label == "MP3"));
        assert!(aud_items.iter().any(|i| i.label == "M4A"));
        assert!(aud_items.iter().any(|i| i.label == "WAV"));
        assert!(aud_items.iter().any(|i| i.label == "FLAC"));
        assert!(aud_items.iter().any(|i| i.label == "OGG"));
        assert!(aud_items.iter().any(|i| i.label == "Opus"));
        assert!(aud_items.iter().any(|i| i.label == "AIFF"));
        assert!(aud_items.iter().any(|i| i.label == "WMA"));
        let pdf = make_file(FileKind::Pdf);
        let pdf_items = conversion_wheel_items(&[pdf]);
        assert_eq!(pdf_items.len(), 9);
        assert!(pdf_items.iter().any(|i| i.label == "DOCX"));
        assert!(pdf_items.iter().any(|i| i.label == "PAGES"));
        assert!(pdf_items.iter().any(|i| i.label == "PPTX"));
        assert!(pdf_items.iter().any(|i| i.label == "XLSX"));
        assert!(pdf_items.iter().any(|i| i.label == "JPG"));
        assert!(pdf_items.iter().any(|i| i.label == "PNG"));
        assert!(pdf_items.iter().any(|i| i.label == "EPUB"));
        assert!(pdf_items.iter().any(|i| i.label == "TXT"));
        assert!(pdf_items.iter().any(|i| i.label == "MD"));
        let doc = make_file(FileKind::Document);
        let doc_items = conversion_wheel_items(&[doc]);
        assert_eq!(doc_items.len(), 7);
        assert!(doc_items.iter().any(|i| i.label == "DOCX"));
        assert!(doc_items.iter().any(|i| i.label == "PAGES"));
        assert!(doc_items.iter().any(|i| i.label == "Markdown"));
        assert!(doc_items.iter().any(|i| i.label == "TXT"));
        assert!(doc_items.iter().any(|i| i.label == "EPUB"));
        assert!(doc_items.iter().any(|i| i.label == "HTML"));
        assert!(doc_items.iter().any(|i| i.label == "PDF"));
        // No operation can execute without an input selection.
        assert!(conversion_wheel_items(&[]).is_empty());
        assert!(processing_tools_wheel_items(&[]).is_empty());
    }

    #[test]
    fn test_processing_tools_wheel_items_contextual() {
        let img = make_file(FileKind::Image);
        let items = processing_tools_wheel_items(&[img]);
        assert!(items.iter().any(|i| i.label == "Compress"));
        assert!(items.iter().any(|i| i.label == "Resize"));
        assert!(items.iter().any(|i| i.label == "Crop"));
        assert!(items.iter().any(|i| i.label == "Rotate"));
        assert!(items.iter().any(|i| i.label == "Strip Metadata"));

        let vid = make_file(FileKind::Video);
        let vid_items = processing_tools_wheel_items(&[vid]);
        assert!(vid_items.iter().any(|i| i.label == "Trim"));
        assert!(vid_items.iter().any(|i| i.label == "Extract Audio"));
        assert!(vid_items.iter().any(|i| i.label == "Mute Audio"));

        let pdf = make_file(FileKind::Pdf);
        let pdf_items = processing_tools_wheel_items(std::slice::from_ref(&pdf));
        assert!(pdf_items.iter().any(|i| i.label == "Organize PDF"));
        assert!(pdf_items.iter().any(|i| i.label == "Compress"));
        assert!(pdf_items.iter().any(|i| i.label == "Split"));

        // When multiple PDFs selected, Merge is included
        let pdf2 = make_file(FileKind::Pdf);
        let multi_pdf = processing_tools_wheel_items(&[pdf, pdf2]);
        assert!(multi_pdf.iter().any(|i| i.label == "Merge"));
    }

    #[test]
    fn test_file_actions_wheel_items() {
        let items = file_actions_wheel_items(&[]);
        assert!(items.iter().any(|i| i.label == "Copy"));
        assert!(items.iter().any(|i| i.label == "Move"));
        assert!(items.iter().any(|i| i.label == "Duplicate"));
        assert!(items.iter().any(|i| i.label == "Copy Path"));
        assert!(!items.iter().any(|i| i.label == "Inspect"));
        assert!(!items.iter().any(|i| i.label == "Find Duplicates"));
        assert!(items.iter().any(|i| i.label == "Rename"));
        for action in [
            FileManagementAction::Share,
            FileManagementAction::SendBluetooth,
        ] {
            assert_eq!(
                items
                    .iter()
                    .filter(|i| i.action == WheelAction::FileAction(action))
                    .count(),
                1,
                "{action:?} appears exactly once"
            );
        }
    }

    #[test]
    fn test_wheel_items_for_category_dispatch() {
        let img = make_file(FileKind::Image);
        let img = std::slice::from_ref(&img);
        let conv = wheel_items_for_category(WheelCategory::Conversion, img, &[]);
        let tools = wheel_items_for_category(WheelCategory::ProcessingTools, img, &[]);
        let actions = wheel_items_for_category(WheelCategory::FileActions, img, &[]);

        assert_ne!(conv, tools);
        assert_ne!(tools, actions);
        assert_eq!(WheelCategory::Conversion.title(), "CONVERT (Shift)");
        assert_eq!(WheelCategory::ProcessingTools.title(), "TOOLS (Ctrl)");
        assert_eq!(WheelCategory::FileActions.title(), "FILE ACTIONS (Alt)");
    }

    #[test]
    fn hidden_actions_apply_to_their_kind_and_mixed_formats_get_no_wheel() {
        let copy = WheelAction::FileAction(FileManagementAction::Copy);
        let hidden = [HiddenWheelAction {
            kind: FileKind::Image,
            action: copy,
        }];
        let img = make_file(FileKind::Image);
        let pdf = make_file(FileKind::Pdf);
        let has_copy = |files: &[DetectedFile]| {
            wheel_items_for_category(WheelCategory::FileActions, files, &hidden)
                .iter()
                .any(|i| i.action == copy)
        };
        assert!(!has_copy(std::slice::from_ref(&img)));
        assert!(has_copy(std::slice::from_ref(&pdf)));
        assert!(!has_copy(&[img.clone(), img]), "hidden for the image kind");
        assert!(has_copy(&[pdf.clone(), pdf]));
    }

    fn detected(kind: FileKind, name: &str, mime: &str) -> DetectedFile {
        DetectedFile {
            path: PathBuf::from(name),
            kind,
            mime: mime.to_owned(),
            size: 1024,
        }
    }

    const CATEGORIES: [WheelCategory; 3] = [
        WheelCategory::Conversion,
        WheelCategory::ProcessingTools,
        WheelCategory::FileActions,
    ];

    fn assert_no_wheel(files: &[DetectedFile]) {
        assert!(!selection_formats_compatible(files), "{files:?}");
        for category in CATEGORIES {
            assert!(
                wheel_items_for_category(category, files, &[]).is_empty(),
                "{category:?} offered items for {files:?}"
            );
        }
    }

    #[test]
    fn different_formats_get_no_wheel_in_any_category_in_both_orders() {
        let png = detected(FileKind::Image, "a.png", "image/png");
        let jpeg = detected(FileKind::Image, "b.jpg", "image/jpeg");
        let pdf = detected(FileKind::Pdf, "c.pdf", "application/pdf");
        let mp4 = detected(FileKind::Video, "d.mp4", "video/mp4");
        let webm = detected(FileKind::Video, "e.webm", "video/webm");
        let wav = detected(FileKind::Audio, "f.wav", "audio/wav");
        let mp3 = detected(FileKind::Audio, "g.mp3", "audio/mpeg");
        for (a, b) in [
            (&png, &jpeg),
            (&mp4, &webm),
            (&mp4, &wav),
            (&wav, &mp3),
            (&png, &pdf),
            (&png, &mp4),
        ] {
            assert_no_wheel(&[a.clone(), b.clone()]);
            assert_no_wheel(&[b.clone(), a.clone()]);
        }
        // One odd file among otherwise identical ones also blocks the wheel.
        assert_no_wheel(&[png.clone(), png.clone(), jpeg]);
        assert_no_wheel(&[make_file(FileKind::Image), make_file(FileKind::Audio)]);
        assert_no_wheel(&[make_file(FileKind::Pdf), make_file(FileKind::Unknown)]);
    }

    #[test]
    fn several_files_of_one_format_keep_the_single_file_items_and_order() {
        for (kind, mime) in [
            (FileKind::Image, "image/png"),
            (FileKind::Image, "image/jpeg"),
            (FileKind::Video, "video/mp4"),
            (FileKind::Audio, "audio/wav"),
            (FileKind::Pdf, "application/pdf"),
            (FileKind::Archive, "application/zip"),
            (FileKind::Directory, "inode/directory"),
        ] {
            let one = detected(kind, "one", mime);
            let many = [one.clone(), detected(kind, "two", mime), one.clone()];
            assert!(selection_formats_compatible(&many), "{mime}");
            for category in CATEGORIES {
                let single = wheel_items_for_category(category, std::slice::from_ref(&one), &[]);
                let multi = wheel_items_for_category(category, &many, &[]);
                if category == WheelCategory::FileActions || kind == FileKind::Image {
                    assert!(!single.is_empty(), "{mime} {category:?}");
                }
                // The only batch-only action is Merge, offered for several PDFs
                // right after the first Tools item.
                let mut expected: Vec<_> = single.iter().map(|i| i.action).collect();
                if kind == FileKind::Pdf && category == WheelCategory::ProcessingTools {
                    expected.insert(1, WheelAction::Tool(OperationId::Merge));
                }
                assert_eq!(
                    expected,
                    multi.iter().map(|i| i.action).collect::<Vec<_>>(),
                    "{mime} {category:?}"
                );
            }
        }
    }

    #[test]
    fn format_aliases_are_one_format() {
        for (a, b) in [
            ("image/jpeg", "image/jpg"),
            ("image/jpeg", "image/pjpeg"),
            ("image/tiff", "image/tif"),
            ("image/tiff", "image/x-tiff"),
            ("image/bmp", "image/x-ms-bmp"),
            ("image/heic", "image/heif"),
            ("audio/mpeg", "audio/mp3"),
            ("audio/wav", "audio/x-wav"),
            ("video/x-msvideo", "video/avi"),
            ("application/gzip", "application/x-gzip"),
            ("image/jpeg", "IMAGE/JPEG; charset=binary"),
        ] {
            let kind = if a.starts_with("audio") {
                FileKind::Audio
            } else if a.starts_with("video") {
                FileKind::Video
            } else if a.starts_with("application") {
                FileKind::Archive
            } else {
                FileKind::Image
            };
            let files = [detected(kind, "first", a), detected(kind, "second", b)];
            assert!(selection_formats_compatible(&files), "{a} vs {b}");
            assert!(selection_formats_compatible(&[
                files[1].clone(),
                files[0].clone()
            ]));
            assert!(
                !wheel_items_for_category(WheelCategory::Conversion, &files, &[]).is_empty(),
                "{a} vs {b}"
            );
        }
    }

    #[test]
    fn content_mime_decides_not_the_extension() {
        // PNG bytes named like a JPEG next to a real JPEG: different formats.
        let png_named_jpg = detected(FileKind::Image, "photo.jpg", "image/png");
        let jpeg = detected(FileKind::Image, "real.jpg", "image/jpeg");
        assert_no_wheel(&[png_named_jpg.clone(), jpeg]);
        // PNG bytes under two different extensions: one format.
        let png = detected(FileKind::Image, "plain.png", "image/png");
        assert!(selection_formats_compatible(&[png_named_jpg, png]));
    }

    #[test]
    fn undetermined_format_fails_closed_but_a_lone_file_keeps_file_actions() {
        let blob = detected(FileKind::Unknown, "a.bin", "application/octet-stream");
        let ole = detected(FileKind::Unknown, "b.dat", "application/x-ole-storage");
        let empty_mime = detected(FileKind::Unknown, "c", "");
        assert_no_wheel(&[blob.clone(), blob.clone()]);
        assert_no_wheel(&[ole.clone(), ole]);
        assert_no_wheel(&[empty_mime.clone(), empty_mime]);
        assert_no_wheel(&[blob.clone(), make_file(FileKind::Image)]);
        assert!(
            !wheel_items_for_category(WheelCategory::FileActions, std::slice::from_ref(&blob), &[])
                .is_empty()
        );
        // A concrete but unsupported MIME shared by every file is one format.
        let psd = detected(FileKind::Unknown, "x.psd", "image/vnd.adobe.photoshop");
        assert!(selection_formats_compatible(&[psd.clone(), psd]));
    }

    #[test]
    fn distinct_office_formats_are_not_aliases() {
        const PPTX: &str =
            "application/vnd.openxmlformats-officedocument.presentationml.presentation";
        const PPSX: &str = "application/vnd.openxmlformats-officedocument.presentationml.slideshow";
        const XLSX: &str = "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet";
        const XLTX: &str = "application/vnd.openxmlformats-officedocument.spreadsheetml.template";
        const XLSM: &str = "application/vnd.ms-excel.sheet.macroEnabled.12";
        let slides = |name: &str, mime: &str| detected(FileKind::Slide, name, mime);
        let sheets = |name: &str, mime: &str| detected(FileKind::Spreadsheet, name, mime);
        let (a, b) = (slides("a.pptx", PPTX), slides("b.ppsx", PPSX));
        assert_no_wheel(&[a.clone(), b.clone()]);
        assert_no_wheel(&[b, a]);
        for (a, b) in [
            (sheets("a.xlsx", XLSX), sheets("b.xltx", XLTX)),
            (sheets("a.xlsx", XLSX), sheets("c.xlsm", XLSM)),
            (sheets("b.xltx", XLTX), sheets("c.xlsm", XLSM)),
        ] {
            assert_no_wheel(&[a.clone(), b.clone()]);
            assert_no_wheel(&[b, a]);
        }
        // Identical formats still match.
        assert!(selection_formats_compatible(&[
            slides("a.pptx", PPTX),
            slides("b.pptx", PPTX)
        ]));
        assert!(selection_formats_compatible(&[
            sheets("a.xlsx", XLSX),
            sheets("b.xlsx", XLSX)
        ]));
    }

    #[test]
    fn folders_match_only_folders_and_plain_text_needs_one_extension() {
        let dir = detected(FileKind::Directory, "a", "inode/directory");
        let other_dir = detected(FileKind::Directory, "b", "inode/directory");
        let file = detected(FileKind::Document, "c.txt", "text/plain");
        assert!(selection_formats_compatible(&[dir.clone(), other_dir]));
        assert_no_wheel(&[dir, file.clone()]);
        let text = detected(FileKind::Document, "d.TEXT", "text/plain");
        let log = detected(FileKind::Document, "e.log", "text/plain");
        let bare = detected(FileKind::Document, "README", "text/plain");
        assert!(selection_formats_compatible(&[file.clone(), text]));
        assert_no_wheel(&[file.clone(), log]);
        assert_no_wheel(&[file, bare]);
    }

    #[test]
    fn configurable_items_cover_every_kind_with_actions() {
        let png = WheelAction::Convert(ConvertFormat::Png);
        let jpg = WheelAction::Convert(ConvertFormat::Jpeg);
        let image = configurable_wheel_items(FileKind::Image, WheelCategory::Conversion);
        assert!(image.iter().any(|i| i.action == png));
        assert!(image.iter().any(|i| i.action == jpg));
        assert!(!configurable_wheel_items(FileKind::Pdf, WheelCategory::FileActions).is_empty());
    }

    #[test]
    fn conversion_inventory_preserves_every_agreed_target() {
        for (kind, expected) in [
            (
                FileKind::Slide,
                vec![ConvertFormat::Pdf, ConvertFormat::Jpeg, ConvertFormat::Png],
            ),
            (
                FileKind::Spreadsheet,
                vec![
                    ConvertFormat::Xlsx,
                    ConvertFormat::Ods,
                    ConvertFormat::Csv,
                    ConvertFormat::Tsv,
                    ConvertFormat::Pdf,
                ],
            ),
            (
                FileKind::Subtitle,
                vec![ConvertFormat::Srt, ConvertFormat::Vtt, ConvertFormat::Txt],
            ),
            (
                FileKind::Archive,
                vec![ConvertFormat::Zip, ConvertFormat::Tar, ConvertFormat::TarGz],
            ),
        ] {
            let actual: Vec<_> = conversion_wheel_items(&[make_file(kind)])
                .into_iter()
                .filter_map(|item| match item.action {
                    WheelAction::Convert(format) => Some(format),
                    _ => None,
                })
                .collect();
            assert_eq!(actual, expected, "{kind:?}");
        }
    }

    #[test]
    fn content_loss_and_selection_loss_do_not_depend_on_first_file() {
        let pdf_items = conversion_wheel_items(&[make_file(FileKind::Pdf)]);
        assert!(pdf_items.iter().all(|item| item.loss == LossClass::Lossy));
        let mut jpeg = make_file(FileKind::Image);
        jpeg.mime = "image/jpeg".into();
        let mut svg = make_file(FileKind::Image);
        svg.mime = "image/svg+xml".into();
        let jpeg_rotate = capabilities_for_file(&jpeg)
            .into_iter()
            .find(|cap| cap.operation == OperationId::Rotate)
            .unwrap();
        assert_eq!(jpeg_rotate.loss, LossClass::Lossless);
        assert!(
            conversion_wheel_items(std::slice::from_ref(&svg))
                .iter()
                .all(|item| item.loss == LossClass::Lossy)
        );
        let mut webp = make_file(FileKind::Image);
        webp.mime = "image/webp".into();
        for files in [[jpeg.clone(), webp.clone()], [webp, jpeg.clone()]] {
            let rotate = common_capabilities(&files)
                .into_iter()
                .find(|cap| cap.operation == OperationId::Rotate)
                .unwrap();
            assert_eq!(rotate.loss, LossClass::Lossy);
        }
        let wheel_rotate =
            wheel_items_for_category(WheelCategory::ProcessingTools, &[jpeg.clone(), jpeg], &[])
                .into_iter()
                .find(|item| item.action == WheelAction::Tool(OperationId::Rotate))
                .unwrap();
        assert_eq!(wheel_rotate.loss, LossClass::Lossless);
    }

    #[test]
    fn svg_is_input_only_with_conversions_but_no_tools() {
        let mut svg = make_file(FileKind::Image);
        svg.mime = "image/svg+xml".into();
        let ops: Vec<_> = capabilities_for_file(&svg)
            .into_iter()
            .map(|cap| cap.operation)
            .collect();
        for tool in [
            OperationId::Compress,
            OperationId::Resize,
            OperationId::Crop,
            OperationId::Rotate,
            OperationId::RemoveMetadata,
        ] {
            assert!(!ops.contains(&tool), "{tool:?} offered for SVG");
        }
        assert!(ops.contains(&OperationId::Convert));
        assert!(processing_tools_wheel_items(std::slice::from_ref(&svg)).is_empty());
        let targets: Vec<_> = conversion_wheel_items(std::slice::from_ref(&svg))
            .into_iter()
            .map(|item| item.action)
            .collect();
        for format in [
            ConvertFormat::Png,
            ConvertFormat::Jpeg,
            ConvertFormat::WebP,
            ConvertFormat::Heic,
            ConvertFormat::Avif,
            ConvertFormat::Tiff,
            ConvertFormat::Bmp,
            ConvertFormat::Pdf,
        ] {
            assert!(targets.contains(&WheelAction::Convert(format)));
        }
    }
}
