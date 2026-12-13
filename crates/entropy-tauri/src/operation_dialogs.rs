// SPDX-License-Identifier: AGPL-3.0-or-later
//! Native operation configuration dialog.
//!
//! The `operation` WebView handles per-operation controls and defaults,
//! format selection, page ranges, output naming and collision choices.
//! The operation, the verified files and the settings snapshot stay in
//! Rust; the renderer receives an opaque session id plus form/display metadata
//! (never a path) and submits a typed [`SubmitInput`] that this module turns
//! into the exact core [`JobRequest`].
//!
//! Excluded on purpose (separate surfaces): the single-raster image editor,
//! the metadata editor and the PDF organizer.

use std::path::PathBuf;
use std::sync::{Mutex, mpsc};
use std::time::Duration;

use entropy_core::capabilities::OperationId;
use entropy_core::config::Settings;
use entropy_core::detection::{DetectedFile, FileKind, detect_paths};
use entropy_core::jobs::{
    ArchiveFormat, ChangeBitrateOptions, CollisionPolicy, CompressOptions, CompressionMode,
    ConvertFormat, ConvertOptions, CreateArchiveOptions, CropOptions, ExtractArchiveOptions,
    ExtractFramesOptions, ExtractPagesOptions, JobId, JobRequest, MAX_AUDIO_BITRATE_KBPS,
    MAX_MEDIA_DIMENSION, MAX_SELECTED_PAGES, MAX_VIDEO_BITRATE_KBPS, MediaCompressOptions,
    MediaConvertOptions, MediaEncodingOptions, MediaPreset, OperationOptions, OutputLocation,
    OutputNaming, OutputSpec, PageRange, RenameOptions, ResizeOptions, RotateAngle, RotateOptions,
    SplitOptions, TrimOptions, validate_request,
};
use serde::{Deserialize, Serialize};
use tauri::{
    AppHandle, Manager, State, WebviewUrl, WebviewWindow, WebviewWindowBuilder, WindowEvent,
};
use tokio_util::sync::CancellationToken;

use crate::actions;

/// Window label; the renderer-facing commands only work from this window.
pub const LABEL: &str = "operation";
const URL: &str = "operation.html";
/// A window whose renderer never announces readiness is torn down after this.
const READY_TIMEOUT: Duration = Duration::from_secs(15);

/// Numeric ceilings, kept as explicit server-side bounds.
const SPIN_MAX: u32 = 1_000_000;
const SIZE_MAX: u32 = 100_000;
const ARCHIVE_LEVEL_MAX: u32 = 9;
/// Bounds on free text so a hostile renderer cannot send unbounded strings.
const MAX_PAGE_TEXT_CHARS: usize = 4096;
const MAX_RENAME_PATTERN_CHARS: usize = 255;
/// Display metadata only: names shown in the dialog header.
const MAX_DISPLAY_NAMES: usize = 4;

// ---------------------------------------------------------------------------
// Typed choices
// ---------------------------------------------------------------------------

/// Output format ids; the wire strings are the stable ids.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FormatId {
    Jpeg,
    Png,
    Webp,
    Heic,
    Tiff,
    Avif,
    Bmp,
    Pdf,
    Mp4,
    Mov,
    Mkv,
    Webm,
    Avi,
    Wmv,
    Gif,
    Mp3,
    M4a,
    Wav,
    Flac,
    Ogg,
    Opus,
    Aiff,
    Wma,
    Docx,
    Pages,
    Pptx,
    Xlsx,
    Epub,
    Txt,
    Md,
    Html,
    Ods,
    Csv,
    Tsv,
    Srt,
    Vtt,
    Zip,
    Tar,
    Targz,
}

impl FormatId {
    fn convert_format(self) -> ConvertFormat {
        match self {
            Self::Jpeg => ConvertFormat::Jpeg,
            Self::Png => ConvertFormat::Png,
            Self::Webp => ConvertFormat::WebP,
            Self::Heic => ConvertFormat::Heic,
            Self::Tiff => ConvertFormat::Tiff,
            Self::Avif => ConvertFormat::Avif,
            Self::Bmp => ConvertFormat::Bmp,
            Self::Pdf => ConvertFormat::Pdf,
            Self::Mp4 => ConvertFormat::Mp4,
            Self::Mov => ConvertFormat::Mov,
            Self::Mkv => ConvertFormat::Mkv,
            Self::Webm => ConvertFormat::Webm,
            Self::Avi => ConvertFormat::Avi,
            Self::Wmv => ConvertFormat::Wmv,
            Self::Gif => ConvertFormat::Gif,
            Self::Mp3 => ConvertFormat::Mp3,
            Self::M4a => ConvertFormat::Aac,
            Self::Wav => ConvertFormat::Wav,
            Self::Flac => ConvertFormat::Flac,
            Self::Ogg => ConvertFormat::Ogg,
            Self::Opus => ConvertFormat::Opus,
            Self::Aiff => ConvertFormat::Aiff,
            Self::Wma => ConvertFormat::Wma,
            Self::Docx => ConvertFormat::Docx,
            Self::Pages => ConvertFormat::Pages,
            Self::Pptx => ConvertFormat::Pptx,
            Self::Xlsx => ConvertFormat::Xlsx,
            Self::Epub => ConvertFormat::Epub,
            Self::Txt => ConvertFormat::Txt,
            Self::Md => ConvertFormat::Md,
            Self::Html => ConvertFormat::Html,
            Self::Ods => ConvertFormat::Ods,
            Self::Csv => ConvertFormat::Csv,
            Self::Tsv => ConvertFormat::Tsv,
            Self::Srt => ConvertFormat::Srt,
            Self::Vtt => ConvertFormat::Vtt,
            Self::Zip => ConvertFormat::Zip,
            Self::Tar => ConvertFormat::Tar,
            Self::Targz => ConvertFormat::TarGz,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PresetId {
    High,
    Balanced,
    Small,
    Web,
    Custom,
}

impl PresetId {
    fn media_preset(self) -> MediaPreset {
        match self {
            Self::High => MediaPreset::HighQuality,
            Self::Balanced => MediaPreset::Balanced,
            Self::Small => MediaPreset::SmallFile,
            Self::Web => MediaPreset::WebOptimized,
            Self::Custom => MediaPreset::Custom,
        }
    }
}

/// Rotation choices; the wire ids are stable (`"270"` is 90° CCW).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AngleId {
    #[serde(rename = "90")]
    Cw90,
    #[serde(rename = "180")]
    Half,
    #[serde(rename = "270")]
    Ccw90,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CollisionId {
    Rename,
    Skip,
    Fail,
}

impl CollisionId {
    fn policy(self) -> CollisionPolicy {
        match self {
            Self::Rename => CollisionPolicy::AutoRename,
            Self::Skip => CollisionPolicy::Skip,
            Self::Fail => CollisionPolicy::Fail,
        }
    }

    fn from_policy(policy: CollisionPolicy) -> Self {
        match policy {
            CollisionPolicy::Skip => Self::Skip,
            CollisionPolicy::Fail => Self::Fail,
            _ => Self::Rename,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
struct Choice<T> {
    id: T,
    label: &'static str,
}

const fn choice<T>(id: T, label: &'static str) -> Choice<T> {
    Choice { id, label }
}

/// An integer control and its inclusive bounds (enforced again on submit).
#[derive(Debug, Clone, Copy, Serialize)]
struct Num {
    value: u32,
    min: u32,
    max: u32,
}

impl Num {
    const fn new(value: u32, min: u32, max: u32) -> Self {
        Self { value, min, max }
    }

    fn check(self, value: u32, name: &str) -> Result<u32, String> {
        if (self.min..=self.max).contains(&value) {
            Ok(value)
        } else {
            Err(format!(
                "{name} must be between {} and {}",
                self.min, self.max
            ))
        }
    }
}

// ---------------------------------------------------------------------------
// Form specification (Rust -> renderer) and submitted input (renderer -> Rust)
// ---------------------------------------------------------------------------

/// Encoding controls shared by media conversion and compression.
#[derive(Debug, Clone, Serialize)]
struct MediaSpec {
    presets: Vec<Choice<PresetId>>,
    preset: PresetId,
    /// Only video files have a video bitrate control.
    video_kbps: Option<Num>,
    audio_kbps: Num,
}

/// Which controls the dialog shows, with every default. The renderer renders
/// this verbatim; it owns no operation knowledge.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "form", rename_all = "snake_case")]
enum FormSpec {
    Convert {
        formats: Vec<Choice<FormatId>>,
        format: Option<FormatId>,
        lossy: bool,
        quality: Num,
    },
    ConvertMedia {
        formats: Vec<Choice<FormatId>>,
        format: Option<FormatId>,
        #[serde(flatten)]
        media: MediaSpec,
    },
    Compress {
        /// Lossy compression only exists for PDFs and lossy-capable images.
        lossy_available: bool,
        quality: Num,
    },
    CompressMedia {
        #[serde(flatten)]
        media: MediaSpec,
    },
    ChangeBitrate {
        bitrate_kbps: Num,
    },
    Resize {
        width: Num,
        height: Num,
        preserve_aspect: bool,
    },
    Crop {
        x: Num,
        y: Num,
        width: Num,
        height: Num,
    },
    Rotate {
        angles: Vec<Choice<AngleId>>,
        angle: AngleId,
    },
    Trim {
        start_seconds: Num,
        end_seconds: Num,
    },
    ExtractFrames {
        interval_ms: Num,
        max_frames: Num,
        formats: Vec<Choice<FormatId>>,
        format: Option<FormatId>,
    },
    Pages {
        pages: &'static str,
        placeholder: &'static str,
        max_chars: usize,
    },
    CreateArchive {
        formats: Vec<Choice<FormatId>>,
        format: Option<FormatId>,
        level: Num,
    },
    Rename {
        pattern: &'static str,
        max_chars: usize,
        start_number: Num,
    },
    /// No parameters: the dialog only confirms the run.
    Confirm,
}

impl FormSpec {
    fn tag(&self) -> &'static str {
        match self {
            Self::Convert { .. } => "convert",
            Self::ConvertMedia { .. } => "convert_media",
            Self::Compress { .. } => "compress",
            Self::CompressMedia { .. } => "compress_media",
            Self::ChangeBitrate { .. } => "change_bitrate",
            Self::Resize { .. } => "resize",
            Self::Crop { .. } => "crop",
            Self::Rotate { .. } => "rotate",
            Self::Trim { .. } => "trim",
            Self::ExtractFrames { .. } => "extract_frames",
            Self::Pages { .. } => "pages",
            Self::CreateArchive { .. } => "create_archive",
            Self::Rename { .. } => "rename",
            Self::Confirm => "confirm",
        }
    }
}

/// Operation-specific values from the dialog. Variants mirror [`FormSpec`].
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "form", rename_all = "snake_case", deny_unknown_fields)]
pub enum OptionsInput {
    Convert {
        format: FormatId,
        lossy: bool,
        quality: u32,
    },
    ConvertMedia {
        format: FormatId,
        preset: PresetId,
        video_kbps: u32,
        audio_kbps: u32,
    },
    Compress {
        lossy: bool,
        quality: u32,
    },
    CompressMedia {
        preset: PresetId,
        video_kbps: u32,
        audio_kbps: u32,
    },
    ChangeBitrate {
        bitrate_kbps: u32,
    },
    Resize {
        width: u32,
        height: u32,
        preserve_aspect: bool,
    },
    Crop {
        x: u32,
        y: u32,
        width: u32,
        height: u32,
    },
    Rotate {
        angle: AngleId,
    },
    Trim {
        start_seconds: u32,
        end_seconds: u32,
    },
    ExtractFrames {
        interval_ms: u32,
        max_frames: u32,
        format: FormatId,
    },
    Pages {
        pages: String,
    },
    CreateArchive {
        format: FormatId,
        level: u32,
    },
    Rename {
        pattern: String,
        start_number: u32,
    },
    Confirm,
}

impl OptionsInput {
    fn tag(&self) -> &'static str {
        match self {
            Self::Convert { .. } => "convert",
            Self::ConvertMedia { .. } => "convert_media",
            Self::Compress { .. } => "compress",
            Self::CompressMedia { .. } => "compress_media",
            Self::ChangeBitrate { .. } => "change_bitrate",
            Self::Resize { .. } => "resize",
            Self::Crop { .. } => "crop",
            Self::Rotate { .. } => "rotate",
            Self::Trim { .. } => "trim",
            Self::ExtractFrames { .. } => "extract_frames",
            Self::Pages { .. } => "pages",
            Self::CreateArchive { .. } => "create_archive",
            Self::Rename { .. } => "rename",
            Self::Confirm => "confirm",
        }
    }
}

/// Everything the renderer may decide: the operation values and the collision
/// choice. Inputs, output folder and naming are always native.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubmitInput {
    collision: CollisionId,
    options: OptionsInput,
}

// ---------------------------------------------------------------------------
// Format and form construction (defaults preserved verbatim)
// ---------------------------------------------------------------------------

type FormatList = &'static [(FormatId, &'static str)];

const IMAGE_FORMATS: FormatList = &[
    (FormatId::Jpeg, "JPG"),
    (FormatId::Png, "PNG"),
    (FormatId::Webp, "WebP"),
    (FormatId::Heic, "HEIC"),
    (FormatId::Tiff, "TIFF"),
    (FormatId::Avif, "AVIF"),
    (FormatId::Bmp, "BMP"),
    (FormatId::Pdf, "PDF"),
];
const VIDEO_FORMATS: FormatList = &[
    (FormatId::Mp4, "MP4"),
    (FormatId::Mov, "QuickTime MOV"),
    (FormatId::Mkv, "Matroska"),
    (FormatId::Webm, "WebM"),
    (FormatId::Avi, "AVI"),
    (FormatId::Wmv, "WMV"),
    (FormatId::Gif, "GIF"),
    (FormatId::Mp3, "Extract MP3"),
];
const AUDIO_FORMATS: FormatList = &[
    (FormatId::Mp3, "MP3"),
    (FormatId::M4a, "M4A"),
    (FormatId::Wav, "WAV"),
    (FormatId::Flac, "FLAC"),
    (FormatId::Ogg, "OGG"),
    (FormatId::Opus, "Opus"),
    (FormatId::Aiff, "AIFF"),
    (FormatId::Wma, "WMA"),
];
const PDF_FORMATS: FormatList = &[
    (FormatId::Docx, "Microsoft Word (DOCX)"),
    (FormatId::Pages, "Apple Pages (PAGES)"),
    (FormatId::Pptx, "PowerPoint (PPTX)"),
    (FormatId::Xlsx, "Excel (XLSX)"),
    (FormatId::Jpeg, "JPG (300 DPI)"),
    (FormatId::Png, "PNG (300 DPI)"),
    (FormatId::Epub, "EPUB eBook"),
    (FormatId::Txt, "Plain Text (TXT)"),
    (FormatId::Md, "Markdown (MD)"),
];
const DOCUMENT_FORMATS: FormatList = &[
    (FormatId::Docx, "Microsoft Word (DOCX)"),
    (FormatId::Pages, "Apple Pages (PAGES)"),
    (FormatId::Md, "Markdown (MD)"),
    (FormatId::Txt, "Plain Text (TXT)"),
    (FormatId::Epub, "EPUB eBook"),
    (FormatId::Html, "HTML Document"),
    (FormatId::Pdf, "PDF Document"),
];
const SLIDE_FORMATS: FormatList = &[
    (FormatId::Pdf, "PDF Document"),
    (FormatId::Jpeg, "JPG"),
    (FormatId::Png, "PNG"),
];
const SPREADSHEET_FORMATS: FormatList = &[
    (FormatId::Xlsx, "Microsoft Excel (XLSX)"),
    (FormatId::Ods, "OpenDocument Spreadsheet (ODS)"),
    (FormatId::Csv, "Comma-Separated Values (CSV)"),
    (FormatId::Tsv, "Tab-Separated Values (TSV)"),
    (FormatId::Pdf, "PDF Document"),
];
const SUBTITLE_FORMATS: FormatList = &[
    (FormatId::Srt, "SubRip Subtitle (SRT)"),
    (FormatId::Vtt, "WebVTT Subtitle (VTT)"),
    (FormatId::Txt, "Plain Text Transcript (TXT)"),
];
const ARCHIVE_FORMATS: FormatList = &[
    (FormatId::Zip, "ZIP Archive (.zip)"),
    (FormatId::Tar, "TAR Archive (.tar)"),
    (FormatId::Targz, "GZIP Tarball (.tar.gz)"),
];

/// Output formats and the preselected one per input kind (see the format tables).
fn formats_for(kind: FileKind) -> (Vec<Choice<FormatId>>, Option<FormatId>) {
    let (list, default): (FormatList, FormatId) = match kind {
        FileKind::Image => (IMAGE_FORMATS, FormatId::Webp),
        FileKind::Video => (VIDEO_FORMATS, FormatId::Mp4),
        FileKind::Audio => (AUDIO_FORMATS, FormatId::Mp3),
        FileKind::Pdf => (PDF_FORMATS, FormatId::Docx),
        FileKind::Document => (DOCUMENT_FORMATS, FormatId::Docx),
        FileKind::Slide => (SLIDE_FORMATS, FormatId::Pdf),
        FileKind::Spreadsheet => (SPREADSHEET_FORMATS, FormatId::Xlsx),
        FileKind::Subtitle => (SUBTITLE_FORMATS, FormatId::Srt),
        FileKind::Archive => (ARCHIVE_FORMATS, FormatId::Zip),
        // The list is empty here: Run reports "Choose an output format".
        FileKind::Directory | FileKind::Unknown => return (Vec::new(), None),
    };
    (
        list.iter().map(|&(id, label)| choice(id, label)).collect(),
        Some(default),
    )
}

fn media_spec(kind: FileKind) -> MediaSpec {
    MediaSpec {
        presets: vec![
            choice(PresetId::High, "High quality"),
            choice(PresetId::Balanced, "Balanced"),
            choice(PresetId::Small, "Small file"),
            choice(PresetId::Web, "Web optimized"),
            choice(PresetId::Custom, "Custom bitrate"),
        ],
        preset: PresetId::Balanced,
        video_kbps: (kind == FileKind::Video).then(|| Num::new(4000, 0, MAX_VIDEO_BITRATE_KBPS)),
        audio_kbps: Num::new(192, 0, MAX_AUDIO_BITRATE_KBPS),
    }
}

fn selection_supports_lossy(files: &[DetectedFile]) -> bool {
    !files.is_empty()
        && files.iter().all(|file| {
            file.kind == FileKind::Pdf
                || (file.kind == FileKind::Image
                    && matches!(
                        file.mime.as_str(),
                        "image/jpeg" | "image/webp" | "image/avif" | "image/heic" | "image/heif"
                    ))
        })
}

fn form_for(op: OperationId, files: &[DetectedFile]) -> Result<FormSpec, String> {
    let kind = files.first().ok_or("Select at least one file")?.kind;
    let media = matches!(kind, FileKind::Video | FileKind::Audio);
    Ok(match op {
        OperationId::Convert => {
            let (formats, format) = formats_for(kind);
            if media {
                FormSpec::ConvertMedia {
                    formats,
                    format,
                    media: media_spec(kind),
                }
            } else {
                FormSpec::Convert {
                    formats,
                    format,
                    lossy: false,
                    quality: Num::new(85, 1, 100),
                }
            }
        }
        OperationId::Compress => {
            if media {
                FormSpec::CompressMedia {
                    media: media_spec(kind),
                }
            } else {
                FormSpec::Compress {
                    lossy_available: selection_supports_lossy(files),
                    quality: Num::new(85, 1, 100),
                }
            }
        }
        OperationId::ChangeBitrate => FormSpec::ChangeBitrate {
            bitrate_kbps: Num::new(192, 1, MAX_AUDIO_BITRATE_KBPS),
        },
        OperationId::Resize => FormSpec::Resize {
            width: Num::new(1280, 0, MAX_MEDIA_DIMENSION),
            height: Num::new(0, 0, MAX_MEDIA_DIMENSION),
            preserve_aspect: false,
        },
        OperationId::Crop => FormSpec::Crop {
            x: Num::new(0, 0, SPIN_MAX),
            y: Num::new(0, 0, SPIN_MAX),
            width: Num::new(512, 1, SIZE_MAX),
            height: Num::new(512, 1, SIZE_MAX),
        },
        OperationId::Rotate => FormSpec::Rotate {
            angles: vec![
                choice(AngleId::Cw90, "90° clockwise"),
                choice(AngleId::Half, "180°"),
                choice(AngleId::Ccw90, "90° counter-clockwise"),
            ],
            angle: AngleId::Cw90,
        },
        OperationId::Trim => FormSpec::Trim {
            start_seconds: Num::new(0, 0, SPIN_MAX),
            end_seconds: Num::new(10, 1, SPIN_MAX),
        },
        OperationId::ExtractFrames => FormSpec::ExtractFrames {
            interval_ms: Num::new(1000, 1, SPIN_MAX),
            max_frames: Num::new(0, 0, SPIN_MAX),
            formats: vec![choice(FormatId::Png, "PNG"), choice(FormatId::Jpeg, "JPEG")],
            format: Some(FormatId::Png),
        },
        OperationId::Split | OperationId::ExtractPages => FormSpec::Pages {
            pages: "1",
            placeholder: "1-3, 5, 8-10",
            max_chars: MAX_PAGE_TEXT_CHARS,
        },
        OperationId::CreateArchive => FormSpec::CreateArchive {
            formats: vec![
                choice(FormatId::Zip, "ZIP"),
                choice(FormatId::Targz, "TAR.GZ"),
                choice(FormatId::Tar, "TAR"),
            ],
            format: Some(FormatId::Zip),
            level: Num::new(6, 0, ARCHIVE_LEVEL_MAX),
        },
        OperationId::Rename => FormSpec::Rename {
            pattern: "{name}_renamed",
            max_chars: MAX_RENAME_PATTERN_CHARS,
            start_number: Num::new(1, 0, SPIN_MAX),
        },
        OperationId::RemoveMetadata
        | OperationId::ExtractAudio
        | OperationId::RemoveAudio
        | OperationId::Inspect
        | OperationId::Merge
        | OperationId::ExtractArchive
        | OperationId::FindDuplicates => FormSpec::Confirm,
        OperationId::EditMetadata => return Err("Edit Metadata opens its own editor".into()),
        OperationId::OrganizePdf => {
            return Err("Organize PDF opens in the organizer workspace".into());
        }
    })
}

fn operation_label(op: OperationId) -> &'static str {
    match op {
        OperationId::Convert => "Convert",
        OperationId::Compress => "Compress",
        OperationId::ChangeBitrate => "Change Bitrate",
        OperationId::Resize => "Resize",
        OperationId::Crop => "Crop",
        OperationId::Rotate => "Rotate",
        OperationId::RemoveMetadata => "Remove Metadata",
        OperationId::EditMetadata => "Edit Metadata",
        OperationId::Trim => "Trim",
        OperationId::ExtractAudio => "Extract Audio",
        OperationId::ExtractFrames => "Extract Frames",
        OperationId::RemoveAudio => "Remove Audio",
        OperationId::Inspect => "Inspect",
        OperationId::Merge => "Merge",
        OperationId::Split => "Split",
        OperationId::OrganizePdf => "Organize PDF",
        OperationId::ExtractPages => "Extract Pages",
        OperationId::CreateArchive => "Create Archive",
        OperationId::ExtractArchive => "Extract Archive",
        OperationId::Rename => "Rename",
        OperationId::FindDuplicates => "Find Duplicates",
    }
}

// ---------------------------------------------------------------------------
// Request construction
// ---------------------------------------------------------------------------

/// Parse `"1-3, 5, 8-10"` into ascending 1-based ranges.
fn parse_page_ranges(value: &str) -> Result<Vec<PageRange>, String> {
    if value.chars().count() > MAX_PAGE_TEXT_CHARS {
        return Err(format!(
            "Page selection must be at most {MAX_PAGE_TEXT_CHARS} characters"
        ));
    }
    let mut ranges = Vec::new();
    for part in value.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let (start, end) = match part.split_once('-') {
            Some((a, b)) => (a.trim().parse::<u32>(), b.trim().parse::<u32>()),
            None => {
                let page = part.parse::<u32>();
                (page.clone(), page)
            }
        };
        let (start, end) = (
            start.map_err(|_| "Invalid page range")?,
            end.map_err(|_| "Invalid page range")?,
        );
        if start == 0 || end < start {
            return Err("Page ranges must be 1-based and ascending".into());
        }
        ranges.push(PageRange { start, end });
    }
    if ranges.is_empty() {
        Err("Enter at least one page or range".into())
    } else {
        Ok(ranges)
    }
}

/// Expand ranges into a page list, rejecting oversized selections before
/// allocating anything.
fn expand_page_ranges(value: &str) -> Result<Vec<u32>, String> {
    let ranges = parse_page_ranges(value)?;
    let count = ranges
        .iter()
        .try_fold(0u64, |total, range| {
            total.checked_add(u64::from(range.end) - u64::from(range.start) + 1)
        })
        .ok_or("Page selection is too large")?;
    if count > MAX_SELECTED_PAGES {
        return Err(format!("Select at most {MAX_SELECTED_PAGES} pages"));
    }
    let mut pages = Vec::with_capacity(count as usize);
    for range in ranges {
        pages.extend(range.start..=range.end);
    }
    Ok(pages)
}

fn pick_format(formats: &[Choice<FormatId>], id: FormatId) -> Result<FormatId, String> {
    if formats.iter().any(|candidate| candidate.id == id) {
        Ok(id)
    } else {
        Err("Choose an output format".into())
    }
}

/// Custom bitrates; zero means unset, and audio files have no video bitrate.
fn custom_bitrates(
    media: &MediaSpec,
    video: u32,
    audio: u32,
) -> Result<MediaEncodingOptions, String> {
    let video = match media.video_kbps {
        Some(spec) => Some(spec.check(video, "Video bitrate")?).filter(|&kbps| kbps > 0),
        None => None,
    };
    let audio = media.audio_kbps.check(audio, "Audio bitrate")?;
    Ok(MediaEncodingOptions {
        video_bitrate_kbps: video,
        audio_bitrate_kbps: (audio > 0).then_some(audio),
        width: None,
        height: None,
    })
}

/// Preset plus its custom bitrates, only present for the custom preset.
fn media_preset(
    media: &MediaSpec,
    preset: PresetId,
    video: u32,
    audio: u32,
) -> Result<(MediaPreset, Option<MediaEncodingOptions>), String> {
    let custom = if preset == PresetId::Custom {
        Some(custom_bitrates(media, video, audio)?)
    } else {
        None
    };
    Ok((preset.media_preset(), custom))
}

fn positive(spec: Num, value: u32, name: &str) -> Result<u32, String> {
    if value == 0 {
        return Err(format!("{name} must be greater than zero"));
    }
    spec.check(value, name)
}

fn build_options(
    op: OperationId,
    files: &[DetectedFile],
    form: &FormSpec,
    input: &OptionsInput,
) -> Result<OperationOptions, String> {
    if form.tag() != input.tag() {
        return Err("The submitted form does not match this operation".into());
    }
    let first = files.first().ok_or("Select at least one file")?;
    Ok(match (form, input) {
        (
            FormSpec::Convert {
                formats, quality, ..
            },
            OptionsInput::Convert {
                format,
                lossy,
                quality: value,
            },
        ) => OperationOptions::Convert(ConvertOptions {
            format: pick_format(formats, *format)?.convert_format(),
            quality: if *lossy {
                Some(quality.check(*value, "Quality")? as u8)
            } else {
                None
            },
        }),
        (
            FormSpec::ConvertMedia { formats, media, .. },
            OptionsInput::ConvertMedia {
                format,
                preset,
                video_kbps,
                audio_kbps,
            },
        ) => {
            let (preset, custom) = media_preset(media, *preset, *video_kbps, *audio_kbps)?;
            OperationOptions::MediaConvert(MediaConvertOptions {
                format: pick_format(formats, *format)?.convert_format(),
                preset,
                custom,
            })
        }
        (
            FormSpec::Compress {
                lossy_available,
                quality,
            },
            OptionsInput::Compress {
                lossy,
                quality: value,
            },
        ) => OperationOptions::Compress(CompressOptions {
            mode: if *lossy {
                if !lossy_available {
                    return Err("Lossy compression is not available for this selection".into());
                }
                CompressionMode::Lossy {
                    quality: quality.check(*value, "Lossy quality")? as u8,
                }
            } else {
                CompressionMode::Lossless
            },
        }),
        (
            FormSpec::CompressMedia { media },
            OptionsInput::CompressMedia {
                preset,
                video_kbps,
                audio_kbps,
            },
        ) => {
            let (preset, custom) = media_preset(media, *preset, *video_kbps, *audio_kbps)?;
            OperationOptions::MediaCompress(MediaCompressOptions { preset, custom })
        }
        (
            FormSpec::ChangeBitrate { bitrate_kbps },
            OptionsInput::ChangeBitrate {
                bitrate_kbps: value,
            },
        ) => OperationOptions::ChangeBitrate(ChangeBitrateOptions::new(positive(
            *bitrate_kbps,
            *value,
            "Bitrate",
        )?)),
        (
            FormSpec::Resize { width, height, .. },
            OptionsInput::Resize {
                width: w,
                height: h,
                preserve_aspect,
            },
        ) => {
            let (w, h) = (width.check(*w, "Width")?, height.check(*h, "Height")?);
            OperationOptions::Resize(ResizeOptions {
                width: (w > 0).then_some(w),
                height: (h > 0).then_some(h),
                maintain_aspect: *preserve_aspect,
            })
        }
        (
            FormSpec::Crop {
                x,
                y,
                width,
                height,
            },
            OptionsInput::Crop {
                x: ix,
                y: iy,
                width: iw,
                height: ih,
            },
        ) => OperationOptions::Crop(CropOptions {
            x: x.check(*ix, "X")?,
            y: y.check(*iy, "Y")?,
            width: positive(*width, *iw, "Crop width")?,
            height: positive(*height, *ih, "Crop height")?,
        }),
        (FormSpec::Rotate { .. }, OptionsInput::Rotate { angle }) => {
            OperationOptions::Rotate(RotateOptions {
                angle: match angle {
                    AngleId::Cw90 => RotateAngle::Cw90,
                    AngleId::Half => RotateAngle::Rotate180,
                    AngleId::Ccw90 => RotateAngle::Ccw90,
                },
            })
        }
        (
            FormSpec::Trim {
                start_seconds,
                end_seconds,
            },
            OptionsInput::Trim {
                start_seconds: start,
                end_seconds: end,
            },
        ) => OperationOptions::Trim(TrimOptions {
            start_ms: u64::from(start_seconds.check(*start, "Start time")?) * 1000,
            end_ms: u64::from(positive(*end_seconds, *end, "End time")?) * 1000,
        }),
        (
            FormSpec::ExtractFrames {
                interval_ms,
                max_frames,
                formats,
                ..
            },
            OptionsInput::ExtractFrames {
                interval_ms: interval,
                max_frames: max,
                format,
            },
        ) => OperationOptions::ExtractFrames(ExtractFramesOptions {
            interval_ms: u64::from(positive(*interval_ms, *interval, "Interval")?),
            max_frames: max_frames.check(*max, "Maximum frames")?,
            format: pick_format(formats, *format)?.convert_format(),
        }),
        (FormSpec::Pages { .. }, OptionsInput::Pages { pages }) => match op {
            OperationId::Split => OperationOptions::Split(SplitOptions {
                ranges: parse_page_ranges(pages)?,
            }),
            OperationId::ExtractPages => OperationOptions::ExtractPages(ExtractPagesOptions {
                pages: expand_page_ranges(pages)?,
            }),
            _ => return Err("The submitted form does not match this operation".into()),
        },
        (
            FormSpec::CreateArchive { formats, level, .. },
            OptionsInput::CreateArchive {
                format,
                level: value,
            },
        ) => OperationOptions::CreateArchive(CreateArchiveOptions {
            format: match pick_format(formats, *format)? {
                FormatId::Tar => ArchiveFormat::Tar,
                FormatId::Targz => ArchiveFormat::TarGz,
                _ => ArchiveFormat::Zip,
            },
            compression_level: Some(level.check(*value, "Compression level")? as u8),
        }),
        (
            FormSpec::Rename {
                max_chars,
                start_number,
                ..
            },
            OptionsInput::Rename {
                pattern,
                start_number: start,
            },
        ) => {
            if pattern.chars().count() > *max_chars {
                return Err(format!("Pattern must be at most {max_chars} characters"));
            }
            OperationOptions::Rename(RenameOptions {
                pattern: pattern.clone(),
                start_number: start_number.check(*start, "Start number")?,
            })
        }
        (FormSpec::Confirm, OptionsInput::Confirm) => match op {
            OperationId::RemoveMetadata => OperationOptions::RemoveMetadata,
            OperationId::ExtractAudio => OperationOptions::ExtractAudio,
            OperationId::RemoveAudio => OperationOptions::RemoveAudio,
            OperationId::Inspect => OperationOptions::Inspect,
            OperationId::Merge => OperationOptions::Merge,
            OperationId::FindDuplicates => OperationOptions::FindDuplicates,
            OperationId::ExtractArchive => {
                let parent = first.path.parent().ok_or("Input has no parent directory")?;
                let stem = first
                    .path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .ok_or("Input has no valid name")?;
                OperationOptions::ExtractArchive(ExtractArchiveOptions {
                    destination: parent.join(format!("{stem}-extracted")),
                })
            }
            _ => return Err("The submitted form does not match this operation".into()),
        },
        _ => return Err("The submitted form does not match this operation".into()),
    })
}

/// Output location from settings, the user's collision choice, and the
/// `<original>_<action>` suffix; shared by every dialog.
fn build_request(
    op: OperationId,
    files: &[DetectedFile],
    settings: &Settings,
    form: &FormSpec,
    input: &SubmitInput,
) -> Result<JobRequest, String> {
    let options = build_options(op, files, form, &input.options)?;
    let defaults = actions::output_spec(
        settings,
        &OperationOptions::Inspect,
        op == OperationId::Convert,
    );
    let request = JobRequest {
        id: JobId::new(),
        operation: op,
        inputs: files.iter().map(|file| file.path.clone()).collect(),
        output: OutputSpec {
            location: defaults.location,
            collision: input.collision.policy(),
            naming: OutputNaming {
                prefix: String::new(),
                suffix: options.output_suffix(),
                use_new_extension: true,
            },
        },
        options,
    };
    let errors = validate_request(&request);
    if errors.is_empty() {
        Ok(request)
    } else {
        Err(errors
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n"))
    }
}

/// The files must still be exactly what was selected when the dialog opened.
fn originals_unchanged(files: &[DetectedFile]) -> Result<(), String> {
    let paths: Vec<PathBuf> = files.iter().map(|file| file.path.clone()).collect();
    entropy_desktop::desktop_trigger::paths::validate_local_paths(&paths)
        .map_err(|error| error.to_string())?;
    let (current, errors) = detect_paths(&paths);
    let unchanged = errors.is_empty()
        && current.len() == files.len()
        && current.iter().zip(files).all(|(now, then)| {
            now.path == then.path && now.kind == then.kind && now.mime == then.mime
        });
    if unchanged {
        Ok(())
    } else {
        Err("The selected files changed or are no longer readable; select them again".into())
    }
}

// ---------------------------------------------------------------------------
// Session state and window lifecycle
// ---------------------------------------------------------------------------

struct Session {
    id: String,
    op: OperationId,
    files: Vec<DetectedFile>,
    settings: Settings,
    form: FormSpec,
    /// The renderer rendered the form and the window was revealed.
    ready: bool,
    /// A submit is in flight; a second one is rejected.
    submitting: bool,
    /// Dropping this sender wakes the readiness watchdog immediately.
    ready_cancel: Option<mpsc::Sender<()>>,
    /// Stops preview decodes when the dialog closes.
    preview_cancel: CancellationToken,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.preview_cancel.cancel();
    }
}

/// Native managed state: at most one pending operation dialog.
#[derive(Default)]
pub struct OperationDialogState {
    session: Mutex<Option<Session>>,
}

impl OperationDialogState {
    /// Drop the session only if it is still `id`.
    fn revoke(&self, id: &str) {
        let mut session = self.session.lock().expect("operation session lock");
        if session.as_ref().is_some_and(|s| s.id == id) {
            *session = None;
        }
    }
}

/// Display metadata; input paths stay native, output folder is display-only.
#[derive(Serialize)]
pub struct OperationPayload {
    session: String,
    operation: OperationId,
    label: &'static str,
    file_count: usize,
    /// First few file names, for the header.
    file_names: Vec<String>,
    /// Configured output folder; `None` saves beside each original.
    output_folder: Option<String>,
    /// The settings' collision default.
    collision: CollisionId,
    form: FormSpec,
}

/// Open the dialog for a complete, verified selection.
///
/// Returns an error when the operation has its own surface (`EditMetadata`,
/// `OrganizePdf`), the selection is empty, or a dialog is already pending
/// (the existing one is focused and its files are never replaced). Window
/// construction failures are reported through the status channel.
pub fn open(
    app: &AppHandle,
    op: OperationId,
    files: &[DetectedFile],
    settings: &Settings,
) -> Result<(), String> {
    if files.is_empty() {
        return Err("Select at least one file".into());
    }
    let form = form_for(op, files)?;
    let state = app.state::<OperationDialogState>();
    let id = JobId::new().as_uuid().to_string();
    {
        let mut session = state.session.lock().expect("operation session lock");
        if session.is_some() {
            drop(session);
            if let Some(window) = app.get_webview_window(LABEL) {
                let _ = window.set_focus();
            }
            return Err("Finish or cancel the open operation dialog first".into());
        }
        if app.get_webview_window(LABEL).is_some() {
            return Err("The operation dialog is still closing; try again".into());
        }
        *session = Some(Session {
            id: id.clone(),
            op,
            files: files.to_vec(),
            settings: settings.clone(),
            form,
            ready: false,
            ready_cancel: None,
            submitting: false,
            preview_cancel: CancellationToken::new(),
        });
    }

    // WebView2 creation inside an event callback can deadlock; build on a worker.
    let handle = app.clone();
    let worker_id = id.clone();
    let started = std::thread::Builder::new()
        .name("entropy-operation-window".into())
        .spawn(move || {
            if let Err(error) = build_window(&handle, &worker_id, op) {
                handle.state::<OperationDialogState>().revoke(&worker_id);
                actions::status_error(
                    &handle,
                    &format!("Could not open the {} dialog: {error}", operation_label(op)),
                );
            }
        });
    if let Err(error) = started {
        state.revoke(&id);
        return Err(format!("Could not open the operation dialog: {error}"));
    }
    Ok(())
}

fn build_window(app: &AppHandle, id: &str, op: OperationId) -> Result<(), String> {
    // Operations with a visual preview get room for thumbnails or a timeline.
    let previewed = matches!(
        op,
        OperationId::Resize
            | OperationId::Crop
            | OperationId::Rotate
            | OperationId::Trim
            | OperationId::ExtractFrames
    );
    let (width, height) = if previewed {
        (600.0, 760.0)
    } else {
        (480.0, 620.0)
    };
    let window = WebviewWindowBuilder::new(app, LABEL, WebviewUrl::App(URL.into()))
        .title(operation_label(op))
        .inner_size(width, height)
        .min_inner_size(400.0, 420.0)
        .decorations(false)
        .transparent(true)
        .shadow(true)
        .minimizable(false)
        .maximizable(false)
        .center()
        .visible(false)
        .build()
        .map_err(|error| error.to_string())?;

    // Native close, Escape-driven close and destruction all revoke the session.
    let (handle, window_session) = (app.clone(), id.to_owned());
    window.on_window_event(move |event| {
        if matches!(
            event,
            WindowEvent::CloseRequested { .. } | WindowEvent::Destroyed
        ) {
            handle
                .state::<OperationDialogState>()
                .revoke(&window_session);
        }
    });

    // Revoked while the window was being created.
    if !is_pending(app, id) {
        let _ = window.destroy();
        return Ok(());
    }

    // Cancel the one readiness wait as soon as this session is ready or closed.
    let (cancel, cancelled) = mpsc::channel();
    {
        let state = app.state::<OperationDialogState>();
        let mut current = state.session.lock().expect("operation session lock");
        let Some(current) = current.as_mut().filter(|s| s.id == id && !s.ready) else {
            return Ok(());
        };
        current.ready_cancel = Some(cancel);
    }
    let (handle, watched) = (app.clone(), id.to_owned());
    std::thread::Builder::new()
        .name("entropy-operation-watchdog".into())
        .spawn(move || {
            if cancelled.recv_timeout(READY_TIMEOUT) != Err(mpsc::RecvTimeoutError::Timeout) {
                return;
            }
            let window = handle.get_webview_window(LABEL);
            let state = handle.state::<OperationDialogState>();
            let mut current = state.session.lock().expect("operation session lock");
            if current
                .as_ref()
                .is_some_and(|s| s.id == watched && !s.ready)
            {
                *current = None;
                drop(current);
                if let Some(window) = window {
                    let _ = window.destroy();
                }
                actions::status_error(&handle, "The operation dialog did not load");
            }
        })
        .map_err(|error| {
            let _ = window.destroy();
            format!("Could not watch the operation dialog: {error}")
        })?;
    Ok(())
}

fn is_pending(app: &AppHandle, id: &str) -> bool {
    app.state::<OperationDialogState>()
        .session
        .lock()
        .expect("operation session lock")
        .as_ref()
        .is_some_and(|session| session.id == id)
}

fn require_window(window: &WebviewWindow) -> Result<(), String> {
    if window.label() == LABEL {
        Ok(())
    } else {
        Err("Operation commands require the operation window".into())
    }
}

/// Run `f` on the pending session if the caller window and session id match.
fn with_session<R>(
    state: &OperationDialogState,
    window: &WebviewWindow,
    id: &str,
    f: impl FnOnce(&mut Session) -> Result<R, String>,
) -> Result<R, String> {
    require_window(window)?;
    let mut session = state.session.lock().expect("operation session lock");
    match session.as_mut() {
        Some(session) if session.id == id => f(session),
        _ => Err("This operation dialog is no longer active".into()),
    }
}

/// The pending session's operation, its `index`-th file and the preview
/// cancellation, for read-only previews. The path never reaches the renderer.
pub(crate) fn preview_source(
    state: &OperationDialogState,
    window: &WebviewWindow,
    id: &str,
    index: usize,
) -> Result<(OperationId, DetectedFile, CancellationToken), String> {
    with_session(state, window, id, |session| {
        let file = session
            .files
            .get(index)
            .ok_or("No file to preview at this position")?;
        Ok((session.op, file.clone(), session.preview_cancel.clone()))
    })
}

// ---------------------------------------------------------------------------
// Commands (operation window only)
// ---------------------------------------------------------------------------

/// Form specification, display metadata and the opaque session id for the
/// dialog that just loaded. Safe to call again after a reload.
#[tauri::command]
pub fn operation_payload(
    window: WebviewWindow,
    state: State<'_, OperationDialogState>,
) -> Result<OperationPayload, String> {
    require_window(&window)?;
    let session = state.session.lock().expect("operation session lock");
    let session = session.as_ref().ok_or("No operation dialog is active")?;
    let defaults = actions::output_spec(
        &session.settings,
        &OperationOptions::Inspect,
        session.op == OperationId::Convert,
    );
    Ok(OperationPayload {
        session: session.id.clone(),
        operation: session.op,
        label: operation_label(session.op),
        file_count: session.files.len(),
        file_names: session
            .files
            .iter()
            .take(MAX_DISPLAY_NAMES)
            .map(|file| {
                file.path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| file.path.display().to_string())
            })
            .collect(),
        output_folder: match &defaults.location {
            OutputLocation::SameDirectory => None,
            OutputLocation::Directory(dir) => Some(dir.display().to_string()),
        },
        collision: CollisionId::from_policy(defaults.collision),
        form: session.form.clone(),
    })
}

/// The renderer rendered the themed form: reveal the window.
#[tauri::command]
pub fn operation_ready(
    window: WebviewWindow,
    state: State<'_, OperationDialogState>,
    session: String,
) -> Result<(), String> {
    with_session(&state, &window, &session, |session| {
        session.ready = true;
        session.ready_cancel = None;
        Ok(())
    })?;
    crate::native_window::present(&window)
}

/// Revoke the session and close the window without submitting.
#[tauri::command]
pub fn operation_cancel(
    window: WebviewWindow,
    state: State<'_, OperationDialogState>,
    session: String,
) -> Result<(), String> {
    with_session(&state, &window, &session, |_| Ok(()))?;
    state.revoke(&session);
    let _ = window.close();
    Ok(())
}

/// Build the exact core request from the typed input and queue it. Any error
/// (stale files, validation, queue rejection) leaves the session and form
/// intact so the user can correct and retry.
#[tauri::command(async)]
pub fn operation_submit(
    app: AppHandle,
    window: WebviewWindow,
    state: State<'_, OperationDialogState>,
    session: String,
    input: SubmitInput,
) -> Result<(), String> {
    let (op, files, settings, form) = with_session(&state, &window, &session, |current| {
        if !current.ready {
            return Err("The operation dialog is not ready".into());
        }
        if current.submitting {
            return Err("The operation is already being submitted".into());
        }
        current.submitting = true;
        Ok((
            current.op,
            current.files.clone(),
            current.settings.clone(),
            current.form.clone(),
        ))
    })?;

    let result: Result<(), String> = (|| {
        originals_unchanged(&files)?;
        let request = build_request(op, &files, &settings, &form, &input)?;
        // Queue and revoke under one lock so a concurrent cancel cannot slip between.
        let mut current = state.session.lock().expect("operation session lock");
        if !current.as_ref().is_some_and(|s| s.id == session) {
            return Err("This operation dialog is no longer active".to_string());
        }
        actions::submit_request(&app, request)?;
        *current = None;
        Ok(())
    })();

    match result {
        Ok(()) => {
            let _ = window.close();
            Ok(())
        }
        Err(error) => {
            let mut current = state.session.lock().expect("operation session lock");
            if let Some(current) = current.as_mut().filter(|s| s.id == session) {
                current.submitting = false;
            }
            Err(error)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(kind: FileKind, mime: &str) -> DetectedFile {
        DetectedFile {
            path: std::env::temp_dir().join("entropy-op").join("input.bin"),
            kind,
            mime: mime.into(),
            size: 1,
        }
    }

    fn submit(options: OptionsInput) -> SubmitInput {
        SubmitInput {
            collision: CollisionId::Rename,
            options,
        }
    }

    fn request(
        op: OperationId,
        files: &[DetectedFile],
        options: OptionsInput,
    ) -> Result<JobRequest, String> {
        let form = form_for(op, files)?;
        build_request(op, files, &Settings::default(), &form, &submit(options))
    }

    #[test]
    fn page_ranges_follow_gtk_rules() {
        let ranges = parse_page_ranges(" 1-3, 5 ,8 - 10,, ").unwrap();
        assert_eq!(
            ranges,
            vec![
                PageRange { start: 1, end: 3 },
                PageRange { start: 5, end: 5 },
                PageRange { start: 8, end: 10 },
            ]
        );
        for bad in ["", " , ", "0", "3-1", "a", "1-2-3", "-4", "4294967296"] {
            assert!(parse_page_ranges(bad).is_err(), "{bad:?} must be rejected");
        }
    }

    #[test]
    fn page_selection_is_bounded_before_expansion() {
        assert_eq!(expand_page_ranges("2-4,9").unwrap(), vec![2, 3, 4, 9]);
        // Whole u32 span: must fail on the count, never allocate it.
        assert!(expand_page_ranges("1-4294967295").is_err());
        assert!(expand_page_ranges(&format!("1-{}", MAX_SELECTED_PAGES + 1)).is_err());
        assert_eq!(
            expand_page_ranges(&format!("1-{MAX_SELECTED_PAGES}"))
                .unwrap()
                .len() as u64,
            MAX_SELECTED_PAGES
        );
        assert!(parse_page_ranges(&"1,".repeat(MAX_PAGE_TEXT_CHARS)).is_err());
    }

    #[test]
    fn custom_bitrates_are_bounded_and_audio_ignores_video() {
        let audio = [file(FileKind::Audio, "audio/mpeg")];
        let built = request(
            OperationId::Compress,
            &audio,
            OptionsInput::CompressMedia {
                preset: PresetId::Custom,
                // The video value is stale form state for an audio file.
                video_kbps: 4000,
                audio_kbps: 128,
            },
        )
        .unwrap();
        let OperationOptions::MediaCompress(options) = built.options else {
            panic!("expected media compression");
        };
        assert_eq!(
            options.custom,
            Some(MediaEncodingOptions {
                video_bitrate_kbps: None,
                audio_bitrate_kbps: Some(128),
                width: None,
                height: None,
            })
        );

        let too_high = request(
            OperationId::Compress,
            &audio,
            OptionsInput::CompressMedia {
                preset: PresetId::Custom,
                video_kbps: 0,
                audio_kbps: MAX_AUDIO_BITRATE_KBPS + 1,
            },
        );
        assert!(too_high.is_err());

        // Both zero leaves the custom preset empty: the core rejects it.
        let empty = request(
            OperationId::Compress,
            &audio,
            OptionsInput::CompressMedia {
                preset: PresetId::Custom,
                video_kbps: 0,
                audio_kbps: 0,
            },
        );
        assert!(empty.is_err());

        // Non-custom presets ignore whatever the bitrate fields hold.
        let balanced = request(
            OperationId::Compress,
            &audio,
            OptionsInput::CompressMedia {
                preset: PresetId::Balanced,
                video_kbps: u32::MAX,
                audio_kbps: u32::MAX,
            },
        )
        .unwrap();
        assert!(matches!(
            balanced.options,
            OperationOptions::MediaCompress(MediaCompressOptions { custom: None, .. })
        ));
    }

    #[test]
    fn submitted_values_must_belong_to_the_opened_form() {
        let image = [file(FileKind::Image, "image/png")];
        // MP4 is not offered for images.
        assert!(
            request(
                OperationId::Convert,
                &image,
                OptionsInput::Convert {
                    format: FormatId::Mp4,
                    lossy: false,
                    quality: 85,
                },
            )
            .is_err()
        );
        // A media form cannot be submitted for an image selection.
        assert!(
            request(
                OperationId::Convert,
                &image,
                OptionsInput::ConvertMedia {
                    format: FormatId::Mp4,
                    preset: PresetId::Balanced,
                    video_kbps: 4000,
                    audio_kbps: 192,
                },
            )
            .is_err()
        );
        // PNG images are not lossy-compressible, so the checkbox does not exist.
        assert!(
            request(
                OperationId::Compress,
                &image,
                OptionsInput::Compress {
                    lossy: true,
                    quality: 85,
                },
            )
            .is_err()
        );
        let jpeg = [file(FileKind::Image, "image/jpeg")];
        assert!(
            request(
                OperationId::Compress,
                &jpeg,
                OptionsInput::Compress {
                    lossy: true,
                    quality: 85,
                },
            )
            .is_ok()
        );
    }

    #[test]
    fn extract_archive_destination_and_output_policy_match_gtk() {
        let base = std::env::temp_dir().join("entropy-op");
        let mut archive = file(FileKind::Archive, "application/zip");
        archive.path = base.join("books.zip");
        let built = request(
            OperationId::ExtractArchive,
            &[archive],
            OptionsInput::Confirm,
        )
        .unwrap();
        let OperationOptions::ExtractArchive(options) = &built.options else {
            panic!("expected extract archive");
        };
        assert_eq!(options.destination, base.join("books-extracted"));
        assert_eq!(built.output.naming.suffix, "_extracted");
        assert!(built.output.naming.use_new_extension);
        assert_eq!(built.output.collision, CollisionPolicy::AutoRename);
    }

    #[test]
    fn unsupported_operations_have_their_own_surface() {
        let pdf = [file(FileKind::Pdf, "application/pdf")];
        assert!(form_for(OperationId::OrganizePdf, &pdf).is_err());
        assert!(form_for(OperationId::EditMetadata, &pdf).is_err());
    }
}
