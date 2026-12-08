//! Typed job requests, options, output specs, status, and validation.
//!
//! This module defines the data structures that describe *what* a job should do.
//! Execution lives in `entropy-engine`; this crate only owns the request values
//! and their validation.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::capabilities::OperationId;

// ---------------------------------------------------------------------------
// JobId
// ---------------------------------------------------------------------------

/// Unique job identifier, generated once per request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct JobId(Uuid);

impl JobId {
    /// Generate a new random job ID.
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }

    /// Return the underlying UUID.
    pub fn as_uuid(&self) -> Uuid {
        self.0
    }
}

impl Default for JobId {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Display for JobId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

// ---------------------------------------------------------------------------
// OutputSpec — where and how to write results
// ---------------------------------------------------------------------------

/// Determines where output files are placed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum OutputLocation {
    /// Place output alongside the source file (sibling directory).
    SameDirectory,
    /// Place output in an explicit directory.
    Directory(PathBuf),
}

/// How to handle filename collisions at the destination.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CollisionPolicy {
    /// Append a numeric suffix: `photo (1).png`.
    AutoRename,
    /// Skip and report the collision as a per-file error.
    Skip,
    /// Fail the entire job.
    Fail,
}

/// Filename template for output files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputNaming {
    /// Optional prefix prepended to the stem: `compressed_photo.png`.
    pub prefix: String,
    /// Optional suffix appended to the stem: `photo_small.png`.
    pub suffix: String,
    /// When `true`, use the new format extension instead of the source
    /// extension (relevant for Convert).
    pub use_new_extension: bool,
}

impl Default for OutputNaming {
    fn default() -> Self {
        Self {
            prefix: String::new(),
            suffix: String::new(),
            use_new_extension: true,
        }
    }
}

/// Full specification of where and how to write job outputs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputSpec {
    pub location: OutputLocation,
    pub collision: CollisionPolicy,
    pub naming: OutputNaming,
}

// ---------------------------------------------------------------------------
// OperationOptions — per-operation typed parameters
// ---------------------------------------------------------------------------

/// Target image/audio/video format for conversion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ConvertFormat {
    Png,
    Jpeg,
    WebP,
    Heic,
    Avif,
    Tiff,
    Bmp,
    Mp4,
    Mov,
    Mkv,
    Webm,
    Avi,
    Wmv,
    Mp3,
    Flac,
    Ogg,
    Wav,
    Opus,
    Aac,
    Aiff,
    Wma,
    Gif,
    Pdf,
    Docx,
    Pages,
    Pptx,
    Xlsx,
    Ods,
    Csv,
    Tsv,
    Epub,
    Txt,
    Md,
    Html,
    Srt,
    Vtt,
    Zip,
    Tar,
    #[serde(alias = "Gzip", alias = "gzip", alias = "tar.gz")]
    TarGz,
}

impl ConvertFormat {
    /// Lowercase name used in output filenames (`png`, `jpg`, `tar_gz`).
    pub fn slug(&self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
            Self::WebP => "webp",
            Self::Heic => "heic",
            Self::Avif => "avif",
            Self::Tiff => "tiff",
            Self::Bmp => "bmp",
            Self::Mp4 => "mp4",
            Self::Mov => "mov",
            Self::Mkv => "mkv",
            Self::Webm => "webm",
            Self::Avi => "avi",
            Self::Wmv => "wmv",
            Self::Mp3 => "mp3",
            Self::Flac => "flac",
            Self::Ogg => "ogg",
            Self::Wav => "wav",
            Self::Opus => "opus",
            Self::Aac => "aac",
            Self::Aiff => "aiff",
            Self::Wma => "wma",
            Self::Gif => "gif",
            Self::Pdf => "pdf",
            Self::Docx => "docx",
            Self::Pages => "pages",
            Self::Pptx => "pptx",
            Self::Xlsx => "xlsx",
            Self::Ods => "ods",
            Self::Csv => "csv",
            Self::Tsv => "tsv",
            Self::Epub => "epub",
            Self::Txt => "txt",
            Self::Md => "md",
            Self::Html => "html",
            Self::Srt => "srt",
            Self::Vtt => "vtt",
            Self::Zip => "zip",
            Self::Tar => "tar",
            Self::TarGz => "tar_gz",
        }
    }

    /// Return true if the format is an audio format.
    pub fn is_audio(&self) -> bool {
        matches!(
            self,
            Self::Mp3
                | Self::Flac
                | Self::Ogg
                | Self::Wav
                | Self::Opus
                | Self::Aac
                | Self::Aiff
                | Self::Wma
        )
    }

    /// Return true if the format is a video or animated media format.
    pub fn is_video(&self) -> bool {
        matches!(
            self,
            Self::Mp4 | Self::Mov | Self::Mkv | Self::Webm | Self::Avi | Self::Wmv | Self::Gif
        )
    }

    /// Return true if the format is an audio or video media format.
    pub fn is_media(&self) -> bool {
        self.is_audio() || self.is_video()
    }

    /// Return true if the format is a static image format.
    pub fn is_image(&self) -> bool {
        matches!(
            self,
            Self::Png
                | Self::Jpeg
                | Self::WebP
                | Self::Heic
                | Self::Avif
                | Self::Tiff
                | Self::Bmp
                | Self::Gif
        )
    }

    /// Return true if the format is an office or text document format.
    pub fn is_document(&self) -> bool {
        matches!(
            self,
            Self::Pdf
                | Self::Docx
                | Self::Pages
                | Self::Pptx
                | Self::Xlsx
                | Self::Ods
                | Self::Csv
                | Self::Tsv
                | Self::Epub
                | Self::Txt
                | Self::Md
                | Self::Html
        )
    }

    /// Return true if the format is a PDF document.
    pub fn is_pdf(&self) -> bool {
        matches!(self, Self::Pdf)
    }

    /// Return true if the format is a spreadsheet format.
    pub fn is_spreadsheet(&self) -> bool {
        matches!(self, Self::Xlsx | Self::Ods | Self::Csv | Self::Tsv)
    }

    /// Return true if the format is a subtitle format.
    pub fn is_subtitle(&self) -> bool {
        matches!(self, Self::Srt | Self::Vtt)
    }

    /// Return true if the format is an archive format.
    pub fn is_archive(&self) -> bool {
        matches!(self, Self::Zip | Self::Tar | Self::TarGz)
    }
}
/// Preset quality/speed/size trade-off for media encoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MediaPreset {
    HighQuality,
    Balanced,
    SmallFile,
    WebOptimized,
    Custom,
}

/// Custom media encoding parameters for bitrate and resolution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct MediaEncodingOptions {
    /// Target video bitrate in kbps.
    pub video_bitrate_kbps: Option<u32>,
    /// Target audio bitrate in kbps.
    pub audio_bitrate_kbps: Option<u32>,
    /// Target frame width in pixels.
    pub width: Option<u32>,
    /// Target frame height in pixels.
    pub height: Option<u32>,
}

impl MediaEncodingOptions {
    /// Create an empty set of encoding options.
    pub fn new() -> Self {
        Self::default()
    }

    /// Return true if no encoding parameters are specified.
    pub fn is_empty(&self) -> bool {
        self.video_bitrate_kbps.is_none()
            && self.audio_bitrate_kbps.is_none()
            && self.width.is_none()
            && self.height.is_none()
    }
}

/// Options for converting media files (audio/video).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaConvertOptions {
    /// Target media format.
    pub format: ConvertFormat,
    /// Preset encoding profile.
    pub preset: MediaPreset,
    /// Custom encoding parameters (required when preset is `MediaPreset::Custom`).
    pub custom: Option<MediaEncodingOptions>,
}

/// Options for compressing media files (audio/video).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaCompressOptions {
    /// Preset encoding profile.
    pub preset: MediaPreset,
    /// Custom encoding parameters (required when preset is `MediaPreset::Custom`).
    pub custom: Option<MediaEncodingOptions>,
}

/// Options for explicitly setting audio bitrate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangeBitrateOptions {
    /// Target bitrate in kbps.
    pub bitrate_kbps: u32,
}

impl ChangeBitrateOptions {
    /// Create new bitrate change options.
    pub fn new(bitrate_kbps: u32) -> Self {
        Self { bitrate_kbps }
    }
}

/// Maximum allowable video bitrate in kbps (1 Gbps).
pub const MAX_VIDEO_BITRATE_KBPS: u32 = 1_000_000;

/// Maximum allowable audio bitrate in kbps (10 Mbps).
pub const MAX_AUDIO_BITRATE_KBPS: u32 = 10_000;

/// Maximum allowable media frame dimension in pixels (16K width/height).
pub const MAX_MEDIA_DIMENSION: u32 = 16_384;

/// Maximum total pages requested by one extraction or explicit split selection.
/// Validate cardinality before any inclusive ranges are expanded.
pub const MAX_SELECTED_PAGES: u64 = 100_000;

/// Image compression strategy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CompressionMode {
    /// Lossless recompression (e.g. oxipng).
    Lossless,
    /// Lossy with a quality target.
    Lossy {
        /// 1–100 inclusive.
        quality: u8,
    },
}

/// Options for the Convert operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConvertOptions {
    pub format: ConvertFormat,
    /// Optional quality for lossy target formats (1–100).
    pub quality: Option<u8>,
}

/// Options for image/PDF compression.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompressOptions {
    pub mode: CompressionMode,
}

/// Resize dimensions. At least one of width/height must be `Some`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResizeOptions {
    /// Target width in pixels. `None` means auto-scale from height.
    pub width: Option<u32>,
    /// Target height in pixels. `None` means auto-scale from width.
    pub height: Option<u32>,
    /// Preserve aspect ratio.
    pub maintain_aspect: bool,
}

/// Crop region in pixels.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CropOptions {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// Rotation angle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RotateAngle {
    /// 90° clockwise.
    Cw90,
    /// 180°.
    Rotate180,
    /// 90° counter-clockwise (270° clockwise).
    Ccw90,
}

/// Options for rotation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RotateOptions {
    pub angle: RotateAngle,
}

/// Trim region expressed as start/end timestamps in milliseconds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrimOptions {
    /// Start position in milliseconds from the beginning.
    pub start_ms: u64,
    /// End position in milliseconds from the beginning.
    pub end_ms: u64,
}

/// Options for frame extraction from video.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtractFramesOptions {
    /// Extract one frame every N milliseconds.
    pub interval_ms: u64,
    /// Maximum number of frames to extract (0 = unlimited).
    pub max_frames: u32,
    /// Output image format for extracted frames.
    pub format: ConvertFormat,
}

/// Options for splitting a PDF by pages.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SplitOptions {
    /// Page ranges to split at, e.g. `[1..=3, 4..=4, 5..=10]`.
    pub ranges: Vec<PageRange>,
}

/// Inclusive page range (1-based).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageRange {
    /// First page (1-based inclusive).
    pub start: u32,
    /// Last page (1-based inclusive).
    pub end: u32,
}

/// Options for extracting specific pages from a PDF.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtractPagesOptions {
    /// 1-based page numbers to extract.
    pub pages: Vec<u32>,
}

/// Archive format for creation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ArchiveFormat {
    Zip,
    TarGz,
    Tar,
}

impl TryFrom<ConvertFormat> for ArchiveFormat {
    type Error = ();
    fn try_from(fmt: ConvertFormat) -> Result<Self, Self::Error> {
        match fmt {
            ConvertFormat::Zip => Ok(Self::Zip),
            ConvertFormat::Tar => Ok(Self::Tar),
            ConvertFormat::TarGz => Ok(Self::TarGz),
            _ => Err(()),
        }
    }
}

impl From<ArchiveFormat> for ConvertFormat {
    fn from(fmt: ArchiveFormat) -> Self {
        match fmt {
            ArchiveFormat::Zip => Self::Zip,
            ArchiveFormat::Tar => Self::Tar,
            ArchiveFormat::TarGz => Self::TarGz,
        }
    }
}

/// Options for archive creation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateArchiveOptions {
    pub format: ArchiveFormat,
    /// Compression level hint (0–9 for zip/gzip).
    pub compression_level: Option<u8>,
}

/// Options for archive extraction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtractArchiveOptions {
    /// Absolute destination directory.
    pub destination: PathBuf,
}

/// Options for renaming files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RenameOptions {
    /// Pattern for the new name. `{name}` = original stem, `{n}` = sequence number.
    pub pattern: String,
    /// Starting number for `{n}`.
    pub start_number: u32,
}

/// Descriptive metadata to write. `None` keeps the file's current value;
/// `Some("")` removes it; any other value replaces it. Each format maps the
/// fields it supports (EXIF, PDF Info, container tags) and ignores the rest.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MetadataFields {
    pub title: Option<String>,
    /// Artist / Author / Creator.
    pub author: Option<String>,
    /// Description / Comment / Subject.
    pub description: Option<String>,
    pub copyright: Option<String>,
    pub album: Option<String>,
    /// Free-form date, e.g. `2026-11-15`.
    pub date: Option<String>,
}

impl MetadataFields {
    pub const MAX_CHARS: usize = 2000;

    /// All fields in display order.
    pub fn values(&self) -> [&Option<String>; 6] {
        [
            &self.title,
            &self.author,
            &self.description,
            &self.copyright,
            &self.album,
            &self.date,
        ]
    }
}

/// Tagged union of all per-operation option types.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum OperationOptions {
    Convert(ConvertOptions),
    Compress(CompressOptions),
    MediaConvert(MediaConvertOptions),
    MediaCompress(MediaCompressOptions),
    ChangeBitrate(ChangeBitrateOptions),
    Resize(ResizeOptions),
    Crop(CropOptions),
    Rotate(RotateOptions),
    RemoveMetadata,
    EditMetadata(MetadataFields),
    Trim(TrimOptions),
    ExtractAudio,
    ExtractFrames(ExtractFramesOptions),
    RemoveAudio,
    Inspect,
    Merge,
    Split(SplitOptions),
    OrganizePdf,
    ExtractPages(ExtractPagesOptions),
    CreateArchive(CreateArchiveOptions),
    ExtractArchive(ExtractArchiveOptions),
    Rename(RenameOptions),
    FindDuplicates,
}

impl OperationOptions {
    /// Return the `OperationId` this options variant corresponds to.
    pub fn operation_id(&self) -> OperationId {
        match self {
            Self::Convert(_) => OperationId::Convert,
            Self::MediaConvert(_) => OperationId::Convert,
            Self::Compress(_) => OperationId::Compress,
            Self::MediaCompress(_) => OperationId::Compress,
            Self::ChangeBitrate(_) => OperationId::ChangeBitrate,
            Self::Resize(_) => OperationId::Resize,
            Self::Crop(_) => OperationId::Crop,
            Self::Rotate(_) => OperationId::Rotate,
            Self::RemoveMetadata => OperationId::RemoveMetadata,
            Self::EditMetadata(_) => OperationId::EditMetadata,
            Self::Trim(_) => OperationId::Trim,
            Self::ExtractAudio => OperationId::ExtractAudio,
            Self::ExtractFrames(_) => OperationId::ExtractFrames,
            Self::RemoveAudio => OperationId::RemoveAudio,
            Self::Inspect => OperationId::Inspect,
            Self::Merge => OperationId::Merge,
            Self::Split(_) => OperationId::Split,
            Self::OrganizePdf => OperationId::OrganizePdf,
            Self::ExtractPages(_) => OperationId::ExtractPages,
            Self::CreateArchive(_) => OperationId::CreateArchive,
            Self::ExtractArchive(_) => OperationId::ExtractArchive,
            Self::Rename(_) => OperationId::Rename,
            Self::FindDuplicates => OperationId::FindDuplicates,
        }
    }

    /// Canonical output-name suffix `_<action>` appended to the source stem,
    /// so every output reads `<original>_<action>.<ext>`
    /// (e.g. `photo_converted_png.png`, `photo_compressed.jpg`).
    pub fn output_suffix(&self) -> String {
        let action = match self {
            Self::Convert(o) => return format!("_converted_{}", o.format.slug()),
            Self::MediaConvert(o) => return format!("_converted_{}", o.format.slug()),
            Self::ExtractFrames(o) => return format!("_frames_{}", o.format.slug()),
            Self::Compress(_) | Self::MediaCompress(_) => "compressed",
            Self::ChangeBitrate(_) => "bitrate_changed",
            Self::Resize(_) => "resized",
            Self::Crop(_) => "cropped",
            Self::Rotate(_) => "rotated",
            Self::RemoveMetadata => "metadata_removed",
            Self::EditMetadata(_) => "metadata_edited",
            Self::Trim(_) => "trimmed",
            Self::ExtractAudio => "audio_extracted",
            Self::RemoveAudio => "audio_removed",
            Self::Merge => "merged",
            Self::Split(_) => "split",
            Self::OrganizePdf => "organized",
            Self::ExtractPages(_) => "pages_extracted",
            Self::CreateArchive(_) => "archived",
            Self::ExtractArchive(_) => "extracted",
            Self::Inspect | Self::Rename(_) | Self::FindDuplicates => return String::new(),
        };
        format!("_{action}")
    }
}

// ---------------------------------------------------------------------------
// JobRequest
// ---------------------------------------------------------------------------

/// A fully specified, immutable request to perform an operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobRequest {
    pub id: JobId,
    pub operation: OperationId,
    pub inputs: Vec<PathBuf>,
    pub output: OutputSpec,
    pub options: OperationOptions,
}

// ---------------------------------------------------------------------------
// JobStatus / JobProgress / JobError
// ---------------------------------------------------------------------------

/// Current lifecycle state of a job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum JobStatus {
    /// Queued but not yet started.
    Pending,
    /// Actively executing.
    Running,
    /// Completed successfully.
    Completed,
    /// Failed with an error.
    Failed,
    /// Cancelled by the user.
    Cancelled,
}

/// Monotonic progress of a running job.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JobProgress {
    /// Number of input items completed so far.
    pub completed_items: u64,
    /// Total number of input items.
    pub total_items: u64,
    /// Overall fraction in `[0.0, 1.0]`. Must be monotonically non-decreasing.
    pub fraction: f64,
    /// Per-item status message (e.g. current filename).
    pub current_item: Option<String>,
}

impl JobProgress {
    /// Zero progress for a job with `total` input items.
    pub fn zero(total: u64) -> Self {
        Self {
            completed_items: 0,
            total_items: total,
            fraction: 0.0,
            current_item: None,
        }
    }
}

/// Typed error from a failed job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
pub enum JobError {
    #[error("input not found: {}", path.display())]
    InputNotFound { path: PathBuf },

    #[error("permission denied: {}", path.display())]
    PermissionDenied { path: PathBuf },

    #[error("output collision at {}", path.display())]
    OutputCollision { path: PathBuf },

    #[error("unsupported operation {operation:?} for {}", path.display())]
    UnsupportedOperation {
        operation: OperationId,
        path: PathBuf,
    },

    #[error("engine not available for {operation:?}")]
    EngineNotAvailable { operation: OperationId },

    #[error("engine execution failed: {message}")]
    EngineFailed { message: String },

    #[error("output validation failed: {message}")]
    ValidationFailed { message: String },

    #[error("operation cancelled")]
    Cancelled,

    #[error("invalid request: {message}")]
    InvalidRequest { message: String },

    /// Compression could not make the file meaningfully smaller; nothing was
    /// written and the original is already the best version.
    #[error("{} is already well compressed", path.display())]
    AlreadyCompact { path: PathBuf },

    #[error(
        "This PDF is digitally signed; compressing it would invalidate the signature. The original was left unchanged."
    )]
    SignedPdf,

    /// Archive links omitted without following them or creating them on disk.
    #[error("{count} {} skipped", if *count == 1 { "link" } else { "links" })]
    ArchiveLinksSkipped { count: u64 },
}

/// Full outcome of a completed (or failed) job.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JobResult {
    pub id: JobId,
    pub status: JobStatus,
    /// Output file paths produced, if successful.
    pub outputs: Vec<PathBuf>,
    /// Per-file errors or non-fatal notices, if any. `status` determines the outcome.
    pub errors: Vec<JobError>,
    /// Total wall-clock duration in milliseconds.
    pub duration_ms: u64,
    /// Size difference: `output_total_bytes - input_total_bytes`. Negative
    /// means compression. `None` for operations that don't produce sized
    /// output (e.g. Inspect).
    pub size_delta: Option<i64>,
}

// ---------------------------------------------------------------------------
// Validation
// ---------------------------------------------------------------------------

/// Errors detected during request validation (before execution starts).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
pub enum ValidationError {
    #[error("no input files specified")]
    EmptyInputs,

    #[error("operation {0:?} does not match options variant {1:?}")]
    OperationOptionsMismatch(OperationId, OperationId),

    #[error("quality must be 1–100, got {0}")]
    QualityOutOfRange(u8),

    #[error("at least one dimension (width or height) must be specified")]
    ResizeNoDimension,

    #[error("dimension must be > 0")]
    ZeroDimension,

    #[error("crop area must have non-zero width and height")]
    ZeroCropArea,

    #[error("crop coordinates and dimensions overflow the supported range")]
    CropBoundsOverflow,

    #[error("trim start ({start_ms} ms) must be before end ({end_ms} ms)")]
    TrimRangeInvalid { start_ms: u64, end_ms: u64 },

    #[error("frame extraction interval must be > 0")]
    ZeroFrameInterval,

    #[error("page range start ({start}) must be ≤ end ({end})")]
    PageRangeInvalid { start: u32, end: u32 },

    #[error("page list must not be empty")]
    EmptyPageList,

    #[error("page number must be ≥ 1")]
    ZeroPageNumber,

    #[error("page selection exceeds the maximum of {max} pages")]
    PageSelectionTooLarge { max: u64 },

    #[error("compression level must be 0–9, got {0}")]
    CompressionLevelOutOfRange(u8),

    #[error("rename pattern must not be empty")]
    EmptyRenamePattern,

    #[error("extract destination must not be empty")]
    EmptyExtractDestination,

    #[error("extract destination path is relative: {}", .0.display())]
    RelativeExtractDestination(PathBuf),

    #[error("merge requires at least 2 inputs, got {0}")]
    MergeTooFewInputs(usize),

    #[error("input path is not absolute: {}", .0.display())]
    RelativeInputPath(PathBuf),

    #[error("output destination path is relative: {}", .0.display())]
    RelativeOutputPath(PathBuf),

    #[error("output destination directory must not be empty")]
    EmptyOutputDestination,

    #[error("format {0:?} is not a supported media target format")]
    InvalidMediaTargetFormat(ConvertFormat),

    #[error("custom preset requires encoding options")]
    CustomPresetMissingOptions,

    #[error("custom encoding options must specify at least one parameter")]
    EmptyCustomOptions,

    #[error("custom encoding options may only be specified with Custom preset")]
    UnexpectedCustomOptions,

    #[error("bitrate must be > 0 kbps")]
    ZeroBitrate,

    #[error("bitrate {got} kbps exceeds maximum allowed {max} kbps")]
    BitrateExceedsMax { got: u32, max: u32 },

    #[error("dimension {got} exceeds maximum allowed {max}")]
    DimensionExceedsMax { got: u32, max: u32 },

    #[error(
        "metadata needs at least one changed field; values must be plain text up to 2000 characters"
    )]
    InvalidMetadataValue,
}

/// Validate a job request before it is submitted for execution.
///
/// Returns all validation errors found (not just the first).
pub fn validate_request(req: &JobRequest) -> Vec<ValidationError> {
    let mut errs = Vec::new();

    // Must have inputs.
    if req.inputs.is_empty() {
        errs.push(ValidationError::EmptyInputs);
    }

    // Inputs must be absolute paths.
    for p in &req.inputs {
        if !p.is_absolute() {
            errs.push(ValidationError::RelativeInputPath(p.clone()));
        }
    }

    // Operation ↔ options consistency.
    let opts_op = req.options.operation_id();
    if req.operation != opts_op {
        errs.push(ValidationError::OperationOptionsMismatch(
            req.operation,
            opts_op,
        ));
    }

    // Merge requires ≥ 2 inputs.
    if req.operation == OperationId::Merge && req.inputs.len() < 2 {
        errs.push(ValidationError::MergeTooFewInputs(req.inputs.len()));
    }

    // Output destination validation.
    match &req.output.location {
        OutputLocation::SameDirectory => {}
        OutputLocation::Directory(dir) => {
            if dir.as_os_str().is_empty() {
                errs.push(ValidationError::EmptyOutputDestination);
            } else if !dir.is_absolute() {
                errs.push(ValidationError::RelativeOutputPath(dir.clone()));
            }
        }
    }

    // Option-specific validation.
    validate_options(&req.options, &mut errs);

    errs
}

fn validate_options(opts: &OperationOptions, errs: &mut Vec<ValidationError>) {
    match opts {
        OperationOptions::Convert(o) => {
            if let Some(q) = o.quality
                && (q == 0 || q > 100)
            {
                errs.push(ValidationError::QualityOutOfRange(q));
            }
        }
        OperationOptions::Compress(o) => {
            if let CompressionMode::Lossy { quality } = o.mode
                && (quality == 0 || quality > 100)
            {
                errs.push(ValidationError::QualityOutOfRange(quality));
            }
        }
        OperationOptions::Resize(o) => {
            if o.width.is_none() && o.height.is_none() {
                errs.push(ValidationError::ResizeNoDimension);
            }
            if o.width == Some(0) || o.height == Some(0) {
                errs.push(ValidationError::ZeroDimension);
            }
            for dimension in [o.width, o.height].into_iter().flatten() {
                if dimension > MAX_MEDIA_DIMENSION {
                    errs.push(ValidationError::DimensionExceedsMax {
                        got: dimension,
                        max: MAX_MEDIA_DIMENSION,
                    });
                }
            }
        }
        OperationOptions::Crop(o) => {
            if o.width == 0 || o.height == 0 {
                errs.push(ValidationError::ZeroCropArea);
            }
            if o.x.checked_add(o.width).is_none() || o.y.checked_add(o.height).is_none() {
                errs.push(ValidationError::CropBoundsOverflow);
            }
        }
        OperationOptions::Trim(o) => {
            if o.start_ms >= o.end_ms {
                errs.push(ValidationError::TrimRangeInvalid {
                    start_ms: o.start_ms,
                    end_ms: o.end_ms,
                });
            }
        }
        OperationOptions::ExtractFrames(o) => {
            if o.interval_ms == 0 {
                errs.push(ValidationError::ZeroFrameInterval);
            }
        }
        OperationOptions::Split(o) => {
            let mut count = 0u64;
            for r in &o.ranges {
                if r.start == 0 || r.end == 0 {
                    errs.push(ValidationError::ZeroPageNumber);
                }
                if r.start > r.end {
                    errs.push(ValidationError::PageRangeInvalid {
                        start: r.start,
                        end: r.end,
                    });
                }
                if r.start > 0 && r.start <= r.end {
                    count = count.saturating_add(u64::from(r.end) - u64::from(r.start) + 1);
                }
            }
            if count > MAX_SELECTED_PAGES || o.ranges.len() as u64 > MAX_SELECTED_PAGES {
                errs.push(ValidationError::PageSelectionTooLarge {
                    max: MAX_SELECTED_PAGES,
                });
            }
        }
        OperationOptions::ExtractPages(o) => {
            if o.pages.is_empty() {
                errs.push(ValidationError::EmptyPageList);
            }
            if o.pages.len() as u64 > MAX_SELECTED_PAGES {
                errs.push(ValidationError::PageSelectionTooLarge {
                    max: MAX_SELECTED_PAGES,
                });
            }
            for &p in &o.pages {
                if p == 0 {
                    errs.push(ValidationError::ZeroPageNumber);
                }
            }
        }
        OperationOptions::CreateArchive(o) => {
            if let Some(level) = o.compression_level
                && level > 9
            {
                errs.push(ValidationError::CompressionLevelOutOfRange(level));
            }
        }
        OperationOptions::ExtractArchive(o) => {
            if o.destination.as_os_str().is_empty() {
                errs.push(ValidationError::EmptyExtractDestination);
            } else if !o.destination.is_absolute() {
                errs.push(ValidationError::RelativeExtractDestination(
                    o.destination.clone(),
                ));
            }
        }
        OperationOptions::Rename(o) => {
            if o.pattern.is_empty() {
                errs.push(ValidationError::EmptyRenamePattern);
            }
        }
        OperationOptions::MediaConvert(o) => {
            if !o.format.is_media() {
                errs.push(ValidationError::InvalidMediaTargetFormat(o.format));
            }
            validate_media_preset_and_custom(o.preset, o.custom.as_ref(), errs);
        }
        OperationOptions::MediaCompress(o) => {
            validate_media_preset_and_custom(o.preset, o.custom.as_ref(), errs);
        }
        OperationOptions::ChangeBitrate(o) => {
            if o.bitrate_kbps == 0 {
                errs.push(ValidationError::ZeroBitrate);
            } else if o.bitrate_kbps > MAX_AUDIO_BITRATE_KBPS {
                errs.push(ValidationError::BitrateExceedsMax {
                    got: o.bitrate_kbps,
                    max: MAX_AUDIO_BITRATE_KBPS,
                });
            }
        }
        OperationOptions::EditMetadata(fields) => {
            for value in fields.values().into_iter().flatten() {
                if value.chars().count() > MetadataFields::MAX_CHARS
                    || value.chars().any(|c| c.is_control() && c != '\n')
                {
                    errs.push(ValidationError::InvalidMetadataValue);
                }
            }
            if fields.values().iter().all(|v| v.is_none()) {
                errs.push(ValidationError::InvalidMetadataValue);
            }
        }
        // No further validation needed for these.
        OperationOptions::Rotate(_)
        | OperationOptions::RemoveMetadata
        | OperationOptions::ExtractAudio
        | OperationOptions::RemoveAudio
        | OperationOptions::Inspect
        | OperationOptions::Merge
        | OperationOptions::OrganizePdf
        | OperationOptions::FindDuplicates => {}
    }
}

fn validate_media_preset_and_custom(
    preset: MediaPreset,
    custom: Option<&MediaEncodingOptions>,
    errs: &mut Vec<ValidationError>,
) {
    match preset {
        MediaPreset::Custom => match custom {
            None => {
                errs.push(ValidationError::CustomPresetMissingOptions);
            }
            Some(opts) => {
                if opts.is_empty() {
                    errs.push(ValidationError::EmptyCustomOptions);
                }
                validate_encoding_options(opts, errs);
            }
        },
        _ => {
            if custom.is_some() {
                errs.push(ValidationError::UnexpectedCustomOptions);
            }
        }
    }
}

fn validate_encoding_options(opts: &MediaEncodingOptions, errs: &mut Vec<ValidationError>) {
    if let Some(vb) = opts.video_bitrate_kbps {
        if vb == 0 {
            errs.push(ValidationError::ZeroBitrate);
        } else if vb > MAX_VIDEO_BITRATE_KBPS {
            errs.push(ValidationError::BitrateExceedsMax {
                got: vb,
                max: MAX_VIDEO_BITRATE_KBPS,
            });
        }
    }
    if let Some(ab) = opts.audio_bitrate_kbps {
        if ab == 0 {
            errs.push(ValidationError::ZeroBitrate);
        } else if ab > MAX_AUDIO_BITRATE_KBPS {
            errs.push(ValidationError::BitrateExceedsMax {
                got: ab,
                max: MAX_AUDIO_BITRATE_KBPS,
            });
        }
    }
    if let Some(w) = opts.width {
        if w == 0 {
            errs.push(ValidationError::ZeroDimension);
        } else if w > MAX_MEDIA_DIMENSION {
            errs.push(ValidationError::DimensionExceedsMax {
                got: w,
                max: MAX_MEDIA_DIMENSION,
            });
        }
    }
    if let Some(h) = opts.height {
        if h == 0 {
            errs.push(ValidationError::ZeroDimension);
        } else if h > MAX_MEDIA_DIMENSION {
            errs.push(ValidationError::DimensionExceedsMax {
                got: h,
                max: MAX_MEDIA_DIMENSION,
            });
        }
    }
}

// ---------------------------------------------------------------------------
// Presets
// ---------------------------------------------------------------------------

/// Common pre-configured option sets.
pub mod presets {
    use super::*;

    /// Lossless PNG recompression.
    pub fn compress_png_lossless() -> OperationOptions {
        OperationOptions::Compress(CompressOptions {
            mode: CompressionMode::Lossless,
        })
    }

    /// Lossy JPEG compression at a given quality.
    pub fn compress_jpeg_lossy(quality: u8) -> OperationOptions {
        OperationOptions::Compress(CompressOptions {
            mode: CompressionMode::Lossy { quality },
        })
    }

    /// Convert to WebP at quality 80.
    pub fn convert_to_webp() -> OperationOptions {
        OperationOptions::Convert(ConvertOptions {
            format: ConvertFormat::WebP,
            quality: Some(80),
        })
    }

    /// Convert to PNG (lossless).
    pub fn convert_to_png() -> OperationOptions {
        OperationOptions::Convert(ConvertOptions {
            format: ConvertFormat::Png,
            quality: None,
        })
    }

    /// Resize to fit within a maximum dimension while maintaining aspect ratio.
    pub fn resize_fit(max_dimension: u32) -> OperationOptions {
        OperationOptions::Resize(ResizeOptions {
            width: Some(max_dimension),
            height: Some(max_dimension),
            maintain_aspect: true,
        })
    }

    /// Extract all audio from video without re-encoding.
    pub fn extract_audio() -> OperationOptions {
        OperationOptions::ExtractAudio
    }

    /// Create a ZIP archive with default compression.
    pub fn create_zip() -> OperationOptions {
        OperationOptions::CreateArchive(CreateArchiveOptions {
            format: ArchiveFormat::Zip,
            compression_level: Some(6),
        })
    }

    /// Extract an archive to a given destination.
    pub fn extract_to(destination: impl AsRef<Path>) -> OperationOptions {
        OperationOptions::ExtractArchive(ExtractArchiveOptions {
            destination: destination.as_ref().to_path_buf(),
        })
    }

    /// Convert media to a target format using a preset.
    pub fn convert_media(format: ConvertFormat, preset: MediaPreset) -> OperationOptions {
        OperationOptions::MediaConvert(MediaConvertOptions {
            format,
            preset,
            custom: None,
        })
    }

    /// Compress media using a preset.
    pub fn compress_media(preset: MediaPreset) -> OperationOptions {
        OperationOptions::MediaCompress(MediaCompressOptions {
            preset,
            custom: None,
        })
    }

    /// Change audio bitrate explicitly.
    pub fn change_bitrate(bitrate_kbps: u32) -> OperationOptions {
        OperationOptions::ChangeBitrate(ChangeBitrateOptions { bitrate_kbps })
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_output() -> OutputSpec {
        OutputSpec {
            location: OutputLocation::SameDirectory,
            collision: CollisionPolicy::AutoRename,
            naming: OutputNaming::default(),
        }
    }

    fn valid_request(op: OperationId, opts: OperationOptions) -> JobRequest {
        JobRequest {
            id: JobId::new(),
            operation: op,
            inputs: vec![PathBuf::from("/home/user/photo.png")],
            output: sample_output(),
            options: opts,
        }
    }

    // --- JobId ---------------------------------------------------------------

    #[test]
    fn job_ids_are_unique() {
        let a = JobId::new();
        let b = JobId::new();
        assert_ne!(a, b);
    }

    #[test]
    fn job_id_display() {
        let id = JobId::new();
        let s = id.to_string();
        assert!(!s.is_empty());
        assert!(s.contains('-')); // UUID format
    }

    #[test]
    fn job_id_serde_round_trip() {
        let id = JobId::new();
        let json = serde_json::to_string(&id).unwrap();
        let back: JobId = serde_json::from_str(&json).unwrap();
        assert_eq!(id, back);
    }

    // --- Valid requests pass -------------------------------------------------

    #[test]
    fn valid_convert_request() {
        let req = valid_request(
            OperationId::Convert,
            OperationOptions::Convert(ConvertOptions {
                format: ConvertFormat::WebP,
                quality: Some(80),
            }),
        );
        assert!(validate_request(&req).is_empty());
    }

    #[test]
    fn valid_compress_lossless() {
        let req = valid_request(OperationId::Compress, presets::compress_png_lossless());
        assert!(validate_request(&req).is_empty());
    }

    #[test]
    fn valid_resize_width_only() {
        let req = valid_request(
            OperationId::Resize,
            OperationOptions::Resize(ResizeOptions {
                width: Some(800),
                height: None,
                maintain_aspect: true,
            }),
        );
        assert!(validate_request(&req).is_empty());
    }

    #[test]
    fn valid_crop() {
        let req = valid_request(
            OperationId::Crop,
            OperationOptions::Crop(CropOptions {
                x: 10,
                y: 20,
                width: 100,
                height: 200,
            }),
        );
        assert!(validate_request(&req).is_empty());
    }

    #[test]
    fn valid_trim() {
        let req = valid_request(
            OperationId::Trim,
            OperationOptions::Trim(TrimOptions {
                start_ms: 1000,
                end_ms: 5000,
            }),
        );
        assert!(validate_request(&req).is_empty());
    }

    #[test]
    fn valid_extract_frames() {
        let req = valid_request(
            OperationId::ExtractFrames,
            OperationOptions::ExtractFrames(ExtractFramesOptions {
                interval_ms: 1000,
                max_frames: 10,
                format: ConvertFormat::Png,
            }),
        );
        assert!(validate_request(&req).is_empty());
    }

    #[test]
    fn valid_split() {
        let req = valid_request(
            OperationId::Split,
            OperationOptions::Split(SplitOptions {
                ranges: vec![
                    PageRange { start: 1, end: 3 },
                    PageRange { start: 4, end: 6 },
                ],
            }),
        );
        assert!(validate_request(&req).is_empty());
    }

    #[test]
    fn valid_extract_pages() {
        let req = valid_request(
            OperationId::ExtractPages,
            OperationOptions::ExtractPages(ExtractPagesOptions {
                pages: vec![1, 3, 5],
            }),
        );
        assert!(validate_request(&req).is_empty());
    }

    #[test]
    fn valid_create_archive() {
        let req = valid_request(OperationId::CreateArchive, presets::create_zip());
        assert!(validate_request(&req).is_empty());
    }

    #[test]
    fn valid_extract_archive() {
        let req = valid_request(OperationId::ExtractArchive, presets::extract_to("/tmp/out"));
        assert!(validate_request(&req).is_empty());
    }

    #[test]
    fn valid_rename() {
        let req = valid_request(
            OperationId::Rename,
            OperationOptions::Rename(RenameOptions {
                pattern: "{name}_copy".to_owned(),
                start_number: 1,
            }),
        );
        assert!(validate_request(&req).is_empty());
    }

    #[test]
    fn valid_unit_operations() {
        for (op, opts) in [
            (
                OperationId::RemoveMetadata,
                OperationOptions::RemoveMetadata,
            ),
            (OperationId::ExtractAudio, OperationOptions::ExtractAudio),
            (OperationId::RemoveAudio, OperationOptions::RemoveAudio),
            (OperationId::Inspect, OperationOptions::Inspect),
            (OperationId::OrganizePdf, OperationOptions::OrganizePdf),
            (
                OperationId::FindDuplicates,
                OperationOptions::FindDuplicates,
            ),
        ] {
            let req = valid_request(op, opts);
            assert!(validate_request(&req).is_empty(), "failed for {op:?}");
        }
    }

    // --- Validation failures -------------------------------------------------

    #[test]
    fn empty_inputs_rejected() {
        let mut req = valid_request(OperationId::Inspect, OperationOptions::Inspect);
        req.inputs.clear();
        let errs = validate_request(&req);
        assert!(
            errs.iter()
                .any(|e| matches!(e, ValidationError::EmptyInputs))
        );
    }

    #[test]
    fn relative_input_path_rejected() {
        let mut req = valid_request(OperationId::Inspect, OperationOptions::Inspect);
        req.inputs = vec![PathBuf::from("relative/path.png")];
        let errs = validate_request(&req);
        assert!(
            errs.iter()
                .any(|e| matches!(e, ValidationError::RelativeInputPath(_)))
        );
    }

    #[test]
    fn relative_output_path_rejected() {
        let mut req = valid_request(OperationId::Inspect, OperationOptions::Inspect);
        req.output.location = OutputLocation::Directory(PathBuf::from("relative/output"));
        let errs = validate_request(&req);
        assert!(
            errs.iter()
                .any(|e| matches!(e, ValidationError::RelativeOutputPath(_)))
        );
    }

    #[test]
    fn empty_output_path_rejected() {
        let mut req = valid_request(OperationId::Inspect, OperationOptions::Inspect);
        req.output.location = OutputLocation::Directory(PathBuf::from(""));
        let errs = validate_request(&req);
        assert!(
            errs.iter()
                .any(|e| matches!(e, ValidationError::EmptyOutputDestination))
        );
    }

    #[test]
    fn operation_options_mismatch() {
        let req = valid_request(OperationId::Convert, OperationOptions::Inspect);
        let errs = validate_request(&req);
        assert!(errs.iter().any(|e| matches!(
            e,
            ValidationError::OperationOptionsMismatch(OperationId::Convert, OperationId::Inspect)
        )));
    }

    #[test]
    fn quality_zero_rejected() {
        let req = valid_request(
            OperationId::Convert,
            OperationOptions::Convert(ConvertOptions {
                format: ConvertFormat::Jpeg,
                quality: Some(0),
            }),
        );
        let errs = validate_request(&req);
        assert!(
            errs.iter()
                .any(|e| matches!(e, ValidationError::QualityOutOfRange(0)))
        );
    }

    #[test]
    fn quality_over_100_rejected() {
        let req = valid_request(
            OperationId::Compress,
            OperationOptions::Compress(CompressOptions {
                mode: CompressionMode::Lossy { quality: 101 },
            }),
        );
        let errs = validate_request(&req);
        assert!(
            errs.iter()
                .any(|e| matches!(e, ValidationError::QualityOutOfRange(101)))
        );
    }

    #[test]
    fn resize_no_dimension_rejected() {
        let req = valid_request(
            OperationId::Resize,
            OperationOptions::Resize(ResizeOptions {
                width: None,
                height: None,
                maintain_aspect: true,
            }),
        );
        let errs = validate_request(&req);
        assert!(
            errs.iter()
                .any(|e| matches!(e, ValidationError::ResizeNoDimension))
        );
    }

    #[test]
    fn resize_zero_dimension_rejected() {
        let req = valid_request(
            OperationId::Resize,
            OperationOptions::Resize(ResizeOptions {
                width: Some(0),
                height: Some(600),
                maintain_aspect: true,
            }),
        );
        let errs = validate_request(&req);
        assert!(
            errs.iter()
                .any(|e| matches!(e, ValidationError::ZeroDimension))
        );
    }

    #[test]
    fn crop_zero_area_rejected() {
        let req = valid_request(
            OperationId::Crop,
            OperationOptions::Crop(CropOptions {
                x: 0,
                y: 0,
                width: 100,
                height: 0,
            }),
        );
        let errs = validate_request(&req);
        assert!(
            errs.iter()
                .any(|e| matches!(e, ValidationError::ZeroCropArea))
        );
    }

    #[test]
    fn trim_range_invalid() {
        let req = valid_request(
            OperationId::Trim,
            OperationOptions::Trim(TrimOptions {
                start_ms: 5000,
                end_ms: 1000,
            }),
        );
        let errs = validate_request(&req);
        assert!(
            errs.iter()
                .any(|e| matches!(e, ValidationError::TrimRangeInvalid { .. }))
        );
    }

    #[test]
    fn trim_equal_start_end_invalid() {
        let req = valid_request(
            OperationId::Trim,
            OperationOptions::Trim(TrimOptions {
                start_ms: 3000,
                end_ms: 3000,
            }),
        );
        let errs = validate_request(&req);
        assert!(
            errs.iter()
                .any(|e| matches!(e, ValidationError::TrimRangeInvalid { .. }))
        );
    }

    #[test]
    fn zero_frame_interval_rejected() {
        let req = valid_request(
            OperationId::ExtractFrames,
            OperationOptions::ExtractFrames(ExtractFramesOptions {
                interval_ms: 0,
                max_frames: 10,
                format: ConvertFormat::Png,
            }),
        );
        let errs = validate_request(&req);
        assert!(
            errs.iter()
                .any(|e| matches!(e, ValidationError::ZeroFrameInterval))
        );
    }

    #[test]
    fn page_range_invalid() {
        let req = valid_request(
            OperationId::Split,
            OperationOptions::Split(SplitOptions {
                ranges: vec![PageRange { start: 5, end: 2 }],
            }),
        );
        let errs = validate_request(&req);
        assert!(
            errs.iter()
                .any(|e| matches!(e, ValidationError::PageRangeInvalid { .. }))
        );
    }

    #[test]
    fn zero_page_number_rejected() {
        let req = valid_request(
            OperationId::ExtractPages,
            OperationOptions::ExtractPages(ExtractPagesOptions {
                pages: vec![0, 1, 2],
            }),
        );
        let errs = validate_request(&req);
        assert!(
            errs.iter()
                .any(|e| matches!(e, ValidationError::ZeroPageNumber))
        );
    }

    #[test]
    fn empty_page_list_rejected() {
        let req = valid_request(
            OperationId::ExtractPages,
            OperationOptions::ExtractPages(ExtractPagesOptions { pages: vec![] }),
        );
        let errs = validate_request(&req);
        assert!(
            errs.iter()
                .any(|e| matches!(e, ValidationError::EmptyPageList))
        );
    }

    #[test]
    fn compression_level_out_of_range() {
        let req = valid_request(
            OperationId::CreateArchive,
            OperationOptions::CreateArchive(CreateArchiveOptions {
                format: ArchiveFormat::Zip,
                compression_level: Some(15),
            }),
        );
        let errs = validate_request(&req);
        assert!(
            errs.iter()
                .any(|e| matches!(e, ValidationError::CompressionLevelOutOfRange(15)))
        );
    }

    #[test]
    fn empty_rename_pattern_rejected() {
        let req = valid_request(
            OperationId::Rename,
            OperationOptions::Rename(RenameOptions {
                pattern: String::new(),
                start_number: 1,
            }),
        );
        let errs = validate_request(&req);
        assert!(
            errs.iter()
                .any(|e| matches!(e, ValidationError::EmptyRenamePattern))
        );
    }

    #[test]
    fn empty_extract_destination_rejected() {
        let req = valid_request(
            OperationId::ExtractArchive,
            OperationOptions::ExtractArchive(ExtractArchiveOptions {
                destination: PathBuf::from(""),
            }),
        );
        let errs = validate_request(&req);
        assert!(
            errs.iter()
                .any(|e| matches!(e, ValidationError::EmptyExtractDestination))
        );
    }

    #[test]
    fn relative_extract_destinations_are_rejected() {
        for destination in [".", "out", "../out"] {
            let request = valid_request(
                OperationId::ExtractArchive,
                presets::extract_to(destination),
            );
            assert!(validate_request(&request).contains(
                &ValidationError::RelativeExtractDestination(PathBuf::from(destination))
            ));
        }
    }

    #[test]
    fn merge_too_few_inputs() {
        let req = valid_request(OperationId::Merge, OperationOptions::Merge);
        // Only 1 input, merge needs ≥ 2.
        let errs = validate_request(&req);
        assert!(
            errs.iter()
                .any(|e| matches!(e, ValidationError::MergeTooFewInputs(1)))
        );
    }

    #[test]
    fn merge_with_two_inputs_ok() {
        let mut req = valid_request(OperationId::Merge, OperationOptions::Merge);
        req.inputs.push(PathBuf::from("/home/user/doc2.pdf"));
        assert!(validate_request(&req).is_empty());
    }

    // --- Multiple errors collected at once -----------------------------------

    #[test]
    fn multiple_errors_collected() {
        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::Resize,
            inputs: vec![], // empty!
            output: sample_output(),
            options: OperationOptions::Resize(ResizeOptions {
                width: None,
                height: None,
                maintain_aspect: true,
            }),
        };
        let errs = validate_request(&req);
        assert!(errs.len() >= 2, "expected ≥2 errors, got {errs:?}");
        assert!(
            errs.iter()
                .any(|e| matches!(e, ValidationError::EmptyInputs))
        );
        assert!(
            errs.iter()
                .any(|e| matches!(e, ValidationError::ResizeNoDimension))
        );
    }

    // --- Serde round-trip for job request ------------------------------------

    #[test]
    fn job_request_serde_round_trip() {
        let req = valid_request(
            OperationId::Convert,
            OperationOptions::Convert(ConvertOptions {
                format: ConvertFormat::WebP,
                quality: Some(90),
            }),
        );
        let json = serde_json::to_string(&req).unwrap();
        let back: JobRequest = serde_json::from_str(&json).unwrap();
        assert_eq!(req, back);
    }

    // --- Serde round-trip for job result -------------------------------------

    #[test]
    fn job_result_serde_round_trip() {
        let result = JobResult {
            id: JobId::new(),
            status: JobStatus::Completed,
            outputs: vec![PathBuf::from("/tmp/out.webp")],
            errors: vec![],
            duration_ms: 1234,
            size_delta: Some(-4096),
        };
        let json = serde_json::to_string(&result).unwrap();
        let back: JobResult = serde_json::from_str(&json).unwrap();
        assert_eq!(result, back);
    }

    // --- Operation options identity mapping -----------------------------------

    #[test]
    fn operation_id_matches_options() {
        let cases: Vec<(OperationId, OperationOptions)> = vec![
            (
                OperationId::Convert,
                OperationOptions::Convert(ConvertOptions {
                    format: ConvertFormat::Png,
                    quality: None,
                }),
            ),
            (OperationId::Compress, presets::compress_png_lossless()),
            (
                OperationId::Resize,
                OperationOptions::Resize(ResizeOptions {
                    width: Some(100),
                    height: None,
                    maintain_aspect: true,
                }),
            ),
            (
                OperationId::Crop,
                OperationOptions::Crop(CropOptions {
                    x: 0,
                    y: 0,
                    width: 50,
                    height: 50,
                }),
            ),
            (
                OperationId::Rotate,
                OperationOptions::Rotate(RotateOptions {
                    angle: RotateAngle::Cw90,
                }),
            ),
            (
                OperationId::RemoveMetadata,
                OperationOptions::RemoveMetadata,
            ),
            (
                OperationId::Trim,
                OperationOptions::Trim(TrimOptions {
                    start_ms: 0,
                    end_ms: 100,
                }),
            ),
            (OperationId::ExtractAudio, OperationOptions::ExtractAudio),
            (
                OperationId::ExtractFrames,
                OperationOptions::ExtractFrames(ExtractFramesOptions {
                    interval_ms: 100,
                    max_frames: 0,
                    format: ConvertFormat::Png,
                }),
            ),
            (OperationId::RemoveAudio, OperationOptions::RemoveAudio),
            (OperationId::Inspect, OperationOptions::Inspect),
            (OperationId::Merge, OperationOptions::Merge),
            (
                OperationId::Split,
                OperationOptions::Split(SplitOptions {
                    ranges: vec![PageRange { start: 1, end: 1 }],
                }),
            ),
            (OperationId::OrganizePdf, OperationOptions::OrganizePdf),
            (
                OperationId::ExtractPages,
                OperationOptions::ExtractPages(ExtractPagesOptions { pages: vec![1] }),
            ),
            (OperationId::CreateArchive, presets::create_zip()),
            (OperationId::ExtractArchive, presets::extract_to("/tmp")),
            (
                OperationId::Rename,
                OperationOptions::Rename(RenameOptions {
                    pattern: "{name}".to_owned(),
                    start_number: 1,
                }),
            ),
            (
                OperationId::FindDuplicates,
                OperationOptions::FindDuplicates,
            ),
            (
                OperationId::Convert,
                OperationOptions::MediaConvert(MediaConvertOptions {
                    format: ConvertFormat::Mp4,
                    preset: MediaPreset::HighQuality,
                    custom: None,
                }),
            ),
            (
                OperationId::Compress,
                OperationOptions::MediaCompress(MediaCompressOptions {
                    preset: MediaPreset::Balanced,
                    custom: None,
                }),
            ),
            (
                OperationId::ChangeBitrate,
                OperationOptions::ChangeBitrate(ChangeBitrateOptions { bitrate_kbps: 192 }),
            ),
        ];
        for (expected, opts) in cases {
            assert_eq!(expected, opts.operation_id(), "mismatch for {expected:?}");
        }
    }

    // --- Presets produce valid requests ---------------------------------------

    #[test]
    fn presets_valid() {
        let cases = vec![
            (OperationId::Compress, presets::compress_png_lossless()),
            (OperationId::Compress, presets::compress_jpeg_lossy(75)),
            (OperationId::Convert, presets::convert_to_webp()),
            (OperationId::Convert, presets::convert_to_png()),
            (OperationId::Resize, presets::resize_fit(1920)),
            (OperationId::ExtractAudio, presets::extract_audio()),
            (OperationId::CreateArchive, presets::create_zip()),
            (OperationId::ExtractArchive, presets::extract_to("/tmp/out")),
            (
                OperationId::Convert,
                presets::convert_media(ConvertFormat::Mp4, MediaPreset::Balanced),
            ),
            (
                OperationId::Compress,
                presets::compress_media(MediaPreset::SmallFile),
            ),
            (OperationId::ChangeBitrate, presets::change_bitrate(256)),
        ];
        for (op, opts) in cases {
            let req = valid_request(op, opts);
            let errs = validate_request(&req);
            assert!(errs.is_empty(), "preset for {op:?} failed: {errs:?}");
        }
    }

    // --- OutputSpec serde round-trip ------------------------------------------

    #[test]
    fn output_spec_serde() {
        let spec = OutputSpec {
            location: OutputLocation::Directory(PathBuf::from("/tmp/converted")),
            collision: CollisionPolicy::Skip,
            naming: OutputNaming {
                prefix: "out_".to_owned(),
                suffix: "_v2".to_owned(),
                use_new_extension: false,
            },
        };
        let json = serde_json::to_string(&spec).unwrap();
        let back: OutputSpec = serde_json::from_str(&json).unwrap();
        assert_eq!(spec, back);
    }

    // --- JobProgress ---------------------------------------------------------

    #[test]
    fn job_progress_zero() {
        let p = JobProgress::zero(10);
        assert_eq!(p.completed_items, 0);
        assert_eq!(p.total_items, 10);
        assert_eq!(p.fraction, 0.0);
        assert!(p.current_item.is_none());
    }

    // --- ValidationError Display ---------------------------------------------

    #[test]
    fn validation_error_display() {
        let e = ValidationError::QualityOutOfRange(150);
        let s = e.to_string();
        assert!(s.contains("150"));
    }

    // --- Zero-page split range -----------------------------------------------

    #[test]
    fn zero_page_in_split_range_rejected() {
        let req = valid_request(
            OperationId::Split,
            OperationOptions::Split(SplitOptions {
                ranges: vec![PageRange { start: 0, end: 3 }],
            }),
        );
        let errs = validate_request(&req);
        assert!(
            errs.iter()
                .any(|e| matches!(e, ValidationError::ZeroPageNumber))
        );
    }

    // --- Media Presets and Target Formats ------------------------------------

    #[test]
    fn all_media_targets_representable() {
        let media_formats = [
            ConvertFormat::Mp3,
            ConvertFormat::Wav,
            ConvertFormat::Flac,
            ConvertFormat::Ogg,
            ConvertFormat::Opus,
            ConvertFormat::Aac,
            ConvertFormat::Mp4,
            ConvertFormat::Mkv,
            ConvertFormat::Webm,
            ConvertFormat::Gif,
        ];

        for fmt in media_formats {
            assert!(fmt.is_media(), "{fmt:?} should be classified as media");
            let req = valid_request(
                OperationId::Convert,
                OperationOptions::MediaConvert(MediaConvertOptions {
                    format: fmt,
                    preset: MediaPreset::Balanced,
                    custom: None,
                }),
            );
            let errs = validate_request(&req);
            assert!(
                errs.is_empty(),
                "format {fmt:?} should be valid media convert target, got: {errs:?}"
            );
        }
    }

    #[test]
    fn all_media_presets_representable() {
        let presets = [
            MediaPreset::HighQuality,
            MediaPreset::Balanced,
            MediaPreset::SmallFile,
            MediaPreset::WebOptimized,
        ];

        for preset in presets {
            let req = valid_request(
                OperationId::Compress,
                OperationOptions::MediaCompress(MediaCompressOptions {
                    preset,
                    custom: None,
                }),
            );
            let errs = validate_request(&req);
            assert!(
                errs.is_empty(),
                "preset {preset:?} should produce valid compress request, got: {errs:?}"
            );
        }
    }

    #[test]
    fn non_media_target_in_media_convert_rejected() {
        let non_media = [
            ConvertFormat::Png,
            ConvertFormat::Jpeg,
            ConvertFormat::WebP,
            ConvertFormat::Avif,
            ConvertFormat::Tiff,
            ConvertFormat::Bmp,
            ConvertFormat::Pdf,
        ];

        for fmt in non_media {
            assert!(!fmt.is_media(), "{fmt:?} should not be classified as media");
            let req = valid_request(
                OperationId::Convert,
                OperationOptions::MediaConvert(MediaConvertOptions {
                    format: fmt,
                    preset: MediaPreset::Balanced,
                    custom: None,
                }),
            );
            let errs = validate_request(&req);
            assert!(
                errs.iter().any(
                    |e| matches!(e, ValidationError::InvalidMediaTargetFormat(f) if *f == fmt)
                ),
                "expected InvalidMediaTargetFormat for {fmt:?}, got: {errs:?}"
            );
        }
    }

    #[test]
    fn custom_preset_requires_options() {
        let req = valid_request(
            OperationId::Convert,
            OperationOptions::MediaConvert(MediaConvertOptions {
                format: ConvertFormat::Mp4,
                preset: MediaPreset::Custom,
                custom: None,
            }),
        );
        let errs = validate_request(&req);
        assert!(
            errs.iter()
                .any(|e| matches!(e, ValidationError::CustomPresetMissingOptions)),
            "expected CustomPresetMissingOptions, got: {errs:?}"
        );
    }

    #[test]
    fn custom_preset_with_empty_options_rejected() {
        let req = valid_request(
            OperationId::Convert,
            OperationOptions::MediaConvert(MediaConvertOptions {
                format: ConvertFormat::Mp4,
                preset: MediaPreset::Custom,
                custom: Some(MediaEncodingOptions::default()),
            }),
        );
        let errs = validate_request(&req);
        assert!(
            errs.iter()
                .any(|e| matches!(e, ValidationError::EmptyCustomOptions)),
            "expected EmptyCustomOptions, got: {errs:?}"
        );
    }

    #[test]
    fn non_custom_preset_with_custom_options_rejected() {
        let req = valid_request(
            OperationId::Compress,
            OperationOptions::MediaCompress(MediaCompressOptions {
                preset: MediaPreset::HighQuality,
                custom: Some(MediaEncodingOptions {
                    video_bitrate_kbps: Some(2500),
                    ..Default::default()
                }),
            }),
        );
        let errs = validate_request(&req);
        assert!(
            errs.iter()
                .any(|e| matches!(e, ValidationError::UnexpectedCustomOptions)),
            "expected UnexpectedCustomOptions, got: {errs:?}"
        );
    }

    #[test]
    fn custom_preset_with_valid_options_accepted() {
        let req = valid_request(
            OperationId::Convert,
            OperationOptions::MediaConvert(MediaConvertOptions {
                format: ConvertFormat::Mp4,
                preset: MediaPreset::Custom,
                custom: Some(MediaEncodingOptions {
                    video_bitrate_kbps: Some(4000),
                    audio_bitrate_kbps: Some(192),
                    width: Some(1920),
                    height: Some(1080),
                }),
            }),
        );
        let errs = validate_request(&req);
        assert!(errs.is_empty(), "expected valid request, got: {errs:?}");
    }

    #[test]
    fn zero_bitrate_rejected() {
        // Zero video bitrate
        let req_video = valid_request(
            OperationId::Convert,
            OperationOptions::MediaConvert(MediaConvertOptions {
                format: ConvertFormat::Mp4,
                preset: MediaPreset::Custom,
                custom: Some(MediaEncodingOptions {
                    video_bitrate_kbps: Some(0),
                    ..Default::default()
                }),
            }),
        );
        let errs_video = validate_request(&req_video);
        assert!(
            errs_video
                .iter()
                .any(|e| matches!(e, ValidationError::ZeroBitrate)),
            "expected ZeroBitrate for video, got: {errs_video:?}"
        );

        // Zero audio bitrate
        let req_audio = valid_request(
            OperationId::Convert,
            OperationOptions::MediaConvert(MediaConvertOptions {
                format: ConvertFormat::Mp3,
                preset: MediaPreset::Custom,
                custom: Some(MediaEncodingOptions {
                    audio_bitrate_kbps: Some(0),
                    ..Default::default()
                }),
            }),
        );
        let errs_audio = validate_request(&req_audio);
        assert!(
            errs_audio
                .iter()
                .any(|e| matches!(e, ValidationError::ZeroBitrate)),
            "expected ZeroBitrate for audio, got: {errs_audio:?}"
        );
    }

    #[test]
    fn excessive_bitrate_rejected() {
        // Video bitrate exceeds max
        let req_video = valid_request(
            OperationId::Convert,
            OperationOptions::MediaConvert(MediaConvertOptions {
                format: ConvertFormat::Mp4,
                preset: MediaPreset::Custom,
                custom: Some(MediaEncodingOptions {
                    video_bitrate_kbps: Some(MAX_VIDEO_BITRATE_KBPS + 1),
                    ..Default::default()
                }),
            }),
        );
        let errs_video = validate_request(&req_video);
        assert!(
            errs_video
                .iter()
                .any(|e| matches!(e, ValidationError::BitrateExceedsMax { .. })),
            "expected BitrateExceedsMax for video, got: {errs_video:?}"
        );

        // Audio bitrate exceeds max
        let req_audio = valid_request(
            OperationId::Convert,
            OperationOptions::MediaConvert(MediaConvertOptions {
                format: ConvertFormat::Mp3,
                preset: MediaPreset::Custom,
                custom: Some(MediaEncodingOptions {
                    audio_bitrate_kbps: Some(MAX_AUDIO_BITRATE_KBPS + 1),
                    ..Default::default()
                }),
            }),
        );
        let errs_audio = validate_request(&req_audio);
        assert!(
            errs_audio
                .iter()
                .any(|e| matches!(e, ValidationError::BitrateExceedsMax { .. })),
            "expected BitrateExceedsMax for audio, got: {errs_audio:?}"
        );
    }

    #[test]
    fn media_dimension_validation() {
        // Zero width
        let req_zero_w = valid_request(
            OperationId::Convert,
            OperationOptions::MediaConvert(MediaConvertOptions {
                format: ConvertFormat::Mp4,
                preset: MediaPreset::Custom,
                custom: Some(MediaEncodingOptions {
                    width: Some(0),
                    ..Default::default()
                }),
            }),
        );
        assert!(
            validate_request(&req_zero_w)
                .iter()
                .any(|e| matches!(e, ValidationError::ZeroDimension))
        );

        // Zero height
        let req_zero_h = valid_request(
            OperationId::Convert,
            OperationOptions::MediaConvert(MediaConvertOptions {
                format: ConvertFormat::Mp4,
                preset: MediaPreset::Custom,
                custom: Some(MediaEncodingOptions {
                    height: Some(0),
                    ..Default::default()
                }),
            }),
        );
        assert!(
            validate_request(&req_zero_h)
                .iter()
                .any(|e| matches!(e, ValidationError::ZeroDimension))
        );

        // Excessive width
        let req_excess_w = valid_request(
            OperationId::Convert,
            OperationOptions::MediaConvert(MediaConvertOptions {
                format: ConvertFormat::Mp4,
                preset: MediaPreset::Custom,
                custom: Some(MediaEncodingOptions {
                    width: Some(MAX_MEDIA_DIMENSION + 1),
                    ..Default::default()
                }),
            }),
        );
        assert!(
            validate_request(&req_excess_w)
                .iter()
                .any(|e| matches!(e, ValidationError::DimensionExceedsMax { .. }))
        );

        // Excessive height
        let req_excess_h = valid_request(
            OperationId::Convert,
            OperationOptions::MediaConvert(MediaConvertOptions {
                format: ConvertFormat::Mp4,
                preset: MediaPreset::Custom,
                custom: Some(MediaEncodingOptions {
                    height: Some(MAX_MEDIA_DIMENSION + 1),
                    ..Default::default()
                }),
            }),
        );
        assert!(
            validate_request(&req_excess_h)
                .iter()
                .any(|e| matches!(e, ValidationError::DimensionExceedsMax { .. }))
        );
    }

    #[test]
    fn change_bitrate_explicit_validation() {
        // Valid bitrate
        let req_ok = valid_request(
            OperationId::ChangeBitrate,
            OperationOptions::ChangeBitrate(ChangeBitrateOptions::new(192)),
        );
        assert!(validate_request(&req_ok).is_empty());

        // Zero bitrate fails
        let req_zero = valid_request(
            OperationId::ChangeBitrate,
            OperationOptions::ChangeBitrate(ChangeBitrateOptions::new(0)),
        );
        assert!(
            validate_request(&req_zero)
                .iter()
                .any(|e| matches!(e, ValidationError::ZeroBitrate))
        );

        // Excessive bitrate fails
        let req_excess = valid_request(
            OperationId::ChangeBitrate,
            OperationOptions::ChangeBitrate(ChangeBitrateOptions::new(MAX_AUDIO_BITRATE_KBPS + 1)),
        );
        assert!(
            validate_request(&req_excess)
                .iter()
                .any(|e| matches!(e, ValidationError::BitrateExceedsMax { .. }))
        );

        // Operation mismatch fails
        let req_mismatch = valid_request(
            OperationId::Convert,
            OperationOptions::ChangeBitrate(ChangeBitrateOptions::new(192)),
        );
        assert!(
            validate_request(&req_mismatch)
                .iter()
                .any(|e| matches!(e, ValidationError::OperationOptionsMismatch(..)))
        );
    }

    #[test]
    fn media_serde_round_trip() {
        // MediaConvertOptions
        let convert_req = valid_request(
            OperationId::Convert,
            OperationOptions::MediaConvert(MediaConvertOptions {
                format: ConvertFormat::Opus,
                preset: MediaPreset::Custom,
                custom: Some(MediaEncodingOptions {
                    audio_bitrate_kbps: Some(128),
                    video_bitrate_kbps: None,
                    width: None,
                    height: None,
                }),
            }),
        );
        let json = serde_json::to_string(&convert_req).unwrap();
        let back: JobRequest = serde_json::from_str(&json).unwrap();
        assert_eq!(convert_req, back);

        // MediaCompressOptions
        let compress_req = valid_request(
            OperationId::Compress,
            OperationOptions::MediaCompress(MediaCompressOptions {
                preset: MediaPreset::WebOptimized,
                custom: None,
            }),
        );
        let json_comp = serde_json::to_string(&compress_req).unwrap();
        let back_comp: JobRequest = serde_json::from_str(&json_comp).unwrap();
        assert_eq!(compress_req, back_comp);

        // ChangeBitrateOptions
        let bitrate_req = valid_request(
            OperationId::ChangeBitrate,
            OperationOptions::ChangeBitrate(ChangeBitrateOptions::new(320)),
        );
        let json_br = serde_json::to_string(&bitrate_req).unwrap();
        let back_br: JobRequest = serde_json::from_str(&json_br).unwrap();
        assert_eq!(bitrate_req, back_br);
    }

    #[test]
    fn existing_image_convert_and_compress_preserved() {
        // ConvertOptions
        let img_convert = valid_request(
            OperationId::Convert,
            OperationOptions::Convert(ConvertOptions {
                format: ConvertFormat::WebP,
                quality: Some(85),
            }),
        );
        assert!(validate_request(&img_convert).is_empty());
        let json = serde_json::to_string(&img_convert).unwrap();
        let back: JobRequest = serde_json::from_str(&json).unwrap();
        assert_eq!(img_convert, back);

        // CompressOptions lossless
        let img_compress_ll = valid_request(
            OperationId::Compress,
            OperationOptions::Compress(CompressOptions {
                mode: CompressionMode::Lossless,
            }),
        );
        assert!(validate_request(&img_compress_ll).is_empty());

        // CompressOptions lossy
        let img_compress_lossy = valid_request(
            OperationId::Compress,
            OperationOptions::Compress(CompressOptions {
                mode: CompressionMode::Lossy { quality: 80 },
            }),
        );
        assert!(validate_request(&img_compress_lossy).is_empty());
    }

    #[test]
    fn outputs_are_named_original_underscore_action() {
        let convert = OperationOptions::Convert(ConvertOptions {
            format: ConvertFormat::Jpeg,
            quality: Some(85),
        });
        assert_eq!(convert.output_suffix(), "_converted_jpg");
        let media = OperationOptions::MediaConvert(MediaConvertOptions {
            format: ConvertFormat::TarGz,
            preset: MediaPreset::Balanced,
            custom: None,
        });
        assert_eq!(media.output_suffix(), "_converted_tar_gz");
        assert_eq!(
            OperationOptions::Compress(CompressOptions {
                mode: CompressionMode::Lossless,
            })
            .output_suffix(),
            "_compressed"
        );
        assert_eq!(
            OperationOptions::RemoveMetadata.output_suffix(),
            "_metadata_removed"
        );
        assert_eq!(OperationOptions::Merge.output_suffix(), "_merged");
        // Non-producing operations add nothing.
        assert_eq!(OperationOptions::Inspect.output_suffix(), "");
    }
}
