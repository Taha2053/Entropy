//! Media processing backend powered strictly by bundled FFmpeg and FFprobe.
//!
//! Enforces:
//! - Absolute verified executable paths resolved strictly from [`EngineBundle`](crate::bundle::EngineBundle) (never queries `PATH`)
//! - Direct argument vector execution without shell invocation
//! - Probing media with FFprobe JSON before processing and validating output streams/container/duration
//! - Output staging in hidden sibling files via [`OutputTransaction`](crate::output::OutputTransaction) with atomic no-clobber publication
//! - Overwrite flag (`-y`) and progress pipe (`-progress pipe:1`) applied strictly to staging outputs
//! - Responsive cancellation via Unix process groups
//! - Monotonic per-item progress reporting
//! - Deterministic encoding presets for MP4, MKV, WebM, GIF, MP3, WAV, FLAC, OGG, Opus, and AAC

mod args;
mod backend;
mod destination;
mod encoding;
mod formats;
mod frames;
mod preview;
mod probe;
#[cfg(test)]
mod test_support;
mod validation;

pub use args::{FfmpegArgContext, build_ffmpeg_args};
pub use backend::MediaBackend;
pub use destination::resolve_destination_path;
pub use formats::{
    format_extension, format_from_extension, has_media_extension, is_media_format,
    matches_container,
};
pub use frames::{DEFAULT_EXTRACTED_FRAMES, MAX_EXTRACTED_BYTES, MAX_EXTRACTED_FRAMES};
pub use preview::{
    MediaPreviewInfo, PREVIEW_FRAME_MAX_BYTES, PREVIEW_FRAME_MAX_EDGE, preview_frame, probe_preview,
};
pub use probe::{FfprobeOutput, FormatInfo, StreamDisposition, StreamInfo, parse_probe_json};
pub use validation::{ValidationExpectation, validate_probe};

const LOCAL_MEDIA_PROTOCOLS: &str = "file,pipe,fd";
