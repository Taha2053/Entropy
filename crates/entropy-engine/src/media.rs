//! Media processing backend powered strictly by bundled FFmpeg and FFprobe.
//!
//! Enforces:
//! - Absolute verified executable paths resolved strictly from [`EngineBundle`] (never queries `PATH`)
//! - Direct argument vector execution without shell invocation
//! - Probing media with FFprobe JSON before processing and validating output streams/container/duration
//! - Output staging in hidden sibling files via [`OutputTransaction`] with atomic no-clobber publication
//! - Overwrite flag (`-y`) and progress pipe (`-progress pipe:1`) applied strictly to staging outputs
//! - Responsive cancellation via Unix process groups
//! - Monotonic per-item progress reporting
//! - Deterministic encoding presets for MP4, MKV, WebM, GIF, MP3, WAV, FLAC, OGG, Opus, and AAC

use std::collections::HashMap;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use entropy_core::capabilities::OperationId;
use entropy_core::jobs::{
    ChangeBitrateOptions, CompressionMode, ConvertFormat, ExtractFramesOptions, JobError,
    JobProgress, JobRequest, JobResult, JobStatus, MediaEncodingOptions, MediaPreset,
    OperationOptions, OutputLocation, OutputSpec, ResizeOptions, TrimOptions,
};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::EngineError;
use crate::bundle::{EngineBundle, EngineKind};
use crate::output::{NonEmptyValidator, OutputTransaction};
use crate::process::{ProcessRunner, ProcessSpec};
use crate::scheduler::{Backend, JobContext};

// ---------------------------------------------------------------------------
// FFprobe JSON Schema
// ---------------------------------------------------------------------------

/// Complete JSON output schema produced by `ffprobe -show_format -show_streams -print_format json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct FfprobeOutput {
    #[serde(default)]
    pub streams: Vec<StreamInfo>,
    #[serde(default)]
    pub format: Option<FormatInfo>,
}

/// Metadata for an individual media stream (audio, video, subtitle, etc.).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct StreamInfo {
    #[serde(default)]
    pub index: u32,
    pub codec_name: Option<String>,
    pub codec_type: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub duration: Option<String>,
    pub bit_rate: Option<String>,
    pub nb_frames: Option<String>,
    pub r_frame_rate: Option<String>,
    pub avg_frame_rate: Option<String>,
    pub sample_rate: Option<String>,
    pub channels: Option<u32>,
    pub sample_fmt: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pix_fmt: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color_primaries: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color_transfer: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color_space: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color_range: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disposition: Option<StreamDisposition>,
    pub bits_per_sample: Option<u32>,
    pub bits_per_raw_sample: Option<String>,
    #[serde(default)]
    pub tags: Option<HashMap<String, String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct StreamDisposition {
    #[serde(default)]
    pub attached_pic: u8,
    #[serde(default)]
    pub default: u8,
}

/// Container-level format metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct FormatInfo {
    pub filename: Option<String>,
    pub nb_streams: Option<u32>,
    pub format_name: Option<String>,
    pub format_long_name: Option<String>,
    pub duration: Option<String>,
    pub size: Option<String>,
    pub bit_rate: Option<String>,
    #[serde(default)]
    pub tags: Option<HashMap<String, String>>,
}

impl FfprobeOutput {
    /// Return true if at least one video stream exists.
    pub fn has_video(&self) -> bool {
        self.streams
            .iter()
            .any(|s| s.codec_type.as_deref() == Some("video"))
    }

    /// Return true if at least one audio stream exists.
    pub fn has_audio(&self) -> bool {
        self.streams
            .iter()
            .any(|s| s.codec_type.as_deref() == Some("audio"))
    }

    /// Primary video stream if present.
    pub fn video_stream(&self) -> Option<&StreamInfo> {
        self.streams
            .iter()
            .find(|s| s.codec_type.as_deref() == Some("video"))
    }

    /// Primary audio stream if present.
    pub fn audio_stream(&self) -> Option<&StreamInfo> {
        self.streams
            .iter()
            .find(|s| s.codec_type.as_deref() == Some("audio"))
    }

    /// Total container duration in seconds if available.
    pub fn duration_seconds(&self) -> Option<f64> {
        self.format
            .as_ref()
            .and_then(|f| f.duration.as_deref())
            .and_then(|d| d.parse::<f64>().ok())
            .or_else(|| {
                self.streams
                    .iter()
                    .find_map(|s| s.duration.as_deref().and_then(|d| d.parse::<f64>().ok()))
            })
            .filter(|duration| duration.is_finite() && *duration >= 0.0)
    }

    /// Container format string, e.g. `"mov,mp4,m4a,3gp,3g2,mj2"` or `"matroska,webm"`.
    pub fn container_format(&self) -> Option<&str> {
        self.format.as_ref().and_then(|f| f.format_name.as_deref())
    }
}

/// Lossy audio (MP3, AAC, Opus, Vorbis, WMA) at or below 256 kbps.
fn is_modest_lossy_audio(path: &Path, probe: &FfprobeOutput) -> bool {
    let audio_file = path
        .extension()
        .and_then(|e| e.to_str())
        .and_then(format_from_extension)
        .is_some_and(|f| f.is_audio());
    let lossy = probe.streams.iter().any(|s| {
        s.codec_type.as_deref() == Some("audio")
            && matches!(
                s.codec_name.as_deref(),
                Some("mp3" | "aac" | "opus" | "vorbis" | "wmav1" | "wmav2")
            )
    });
    let bitrate = probe
        .format
        .as_ref()
        .and_then(|f| f.bit_rate.as_deref())
        .and_then(|b| b.parse::<u64>().ok());
    audio_file && lossy && bitrate.is_some_and(|b| b <= 256_000)
}

/// Parse raw probe output bytes into typed [`FfprobeOutput`].
pub fn parse_probe_json(data: &[u8]) -> Result<FfprobeOutput, EngineError> {
    serde_json::from_slice::<FfprobeOutput>(data).map_err(|err| EngineError::ValidationFailed {
        message: format!("failed to parse ffprobe json: {err}"),
    })
}

// ---------------------------------------------------------------------------
// Format and Container Helpers
// ---------------------------------------------------------------------------

/// Standard file extension for a given [`ConvertFormat`].
pub fn format_extension(fmt: ConvertFormat) -> &'static str {
    match fmt {
        ConvertFormat::Png => "png",
        ConvertFormat::Jpeg => "jpg",
        ConvertFormat::WebP => "webp",
        ConvertFormat::Heic => "heic",
        ConvertFormat::Avif => "avif",
        ConvertFormat::Tiff => "tiff",
        ConvertFormat::Bmp => "bmp",
        ConvertFormat::Mp4 => "mp4",
        ConvertFormat::Mov => "mov",
        ConvertFormat::Mkv => "mkv",
        ConvertFormat::Webm => "webm",
        ConvertFormat::Avi => "avi",
        ConvertFormat::Wmv => "wmv",
        ConvertFormat::Mp3 => "mp3",
        ConvertFormat::Flac => "flac",
        ConvertFormat::Ogg => "ogg",
        ConvertFormat::Wav => "wav",
        ConvertFormat::Opus => "opus",
        ConvertFormat::Aac => "m4a",
        ConvertFormat::Aiff => "aiff",
        ConvertFormat::Wma => "wma",
        ConvertFormat::Gif => "gif",
        ConvertFormat::Pdf => "pdf",
        ConvertFormat::Docx => "docx",
        ConvertFormat::Pages => "pages",
        ConvertFormat::Pptx => "pptx",
        ConvertFormat::Xlsx => "xlsx",
        ConvertFormat::Epub => "epub",
        ConvertFormat::Txt => "txt",
        ConvertFormat::Md => "md",
        ConvertFormat::Html => "html",
        ConvertFormat::Ods => "ods",
        ConvertFormat::Csv => "csv",
        ConvertFormat::Tsv => "tsv",
        ConvertFormat::Srt => "srt",
        ConvertFormat::Vtt => "vtt",
        ConvertFormat::Zip => "zip",
        ConvertFormat::Tar => "tar",
        ConvertFormat::TarGz => "tar.gz",
    }
}

/// Infer [`ConvertFormat`] from file extension.
pub fn format_from_extension(ext: &str) -> Option<ConvertFormat> {
    match ext.to_ascii_lowercase().as_str() {
        "mp4" | "m4v" => Some(ConvertFormat::Mp4),
        "mov" | "qt" => Some(ConvertFormat::Mov),
        "mkv" => Some(ConvertFormat::Mkv),
        "webm" => Some(ConvertFormat::Webm),
        "avi" => Some(ConvertFormat::Avi),
        "wmv" => Some(ConvertFormat::Wmv),
        "gif" => Some(ConvertFormat::Gif),
        "mp3" => Some(ConvertFormat::Mp3),
        "wav" => Some(ConvertFormat::Wav),
        "flac" => Some(ConvertFormat::Flac),
        "ogg" => Some(ConvertFormat::Ogg),
        "opus" => Some(ConvertFormat::Opus),
        "aac" | "m4a" => Some(ConvertFormat::Aac),
        "aiff" | "aif" => Some(ConvertFormat::Aiff),
        "wma" => Some(ConvertFormat::Wma),
        "png" => Some(ConvertFormat::Png),
        "jpg" | "jpeg" => Some(ConvertFormat::Jpeg),
        "webp" => Some(ConvertFormat::WebP),
        "heic" | "heif" => Some(ConvertFormat::Heic),
        "avif" => Some(ConvertFormat::Avif),
        "bmp" => Some(ConvertFormat::Bmp),
        "pdf" => Some(ConvertFormat::Pdf),
        "docx" => Some(ConvertFormat::Docx),
        "pages" => Some(ConvertFormat::Pages),
        "pptx" => Some(ConvertFormat::Pptx),
        "xlsx" => Some(ConvertFormat::Xlsx),
        "epub" => Some(ConvertFormat::Epub),
        "txt" => Some(ConvertFormat::Txt),
        "md" => Some(ConvertFormat::Md),
        "ods" | "ots" => Some(ConvertFormat::Ods),
        "csv" => Some(ConvertFormat::Csv),
        "tsv" | "tab" => Some(ConvertFormat::Tsv),
        "srt" => Some(ConvertFormat::Srt),
        "vtt" => Some(ConvertFormat::Vtt),
        "zip" => Some(ConvertFormat::Zip),
        "tar" => Some(ConvertFormat::Tar),
        "tar.gz" | "tgz" => Some(ConvertFormat::TarGz),
        _ => None,
    }
}

/// Determine whether a format is handled by [`MediaBackend`].
pub fn is_media_format(fmt: ConvertFormat) -> bool {
    fmt.is_media() || matches!(fmt, ConvertFormat::Gif)
}

/// Check whether a path has a media extension.
pub fn has_media_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .and_then(format_from_extension)
        .map(is_media_format)
        .unwrap_or(false)
}

/// Check whether the probe format name contains the expected container tokens.
pub fn matches_container(format_name: &str, expected: ConvertFormat) -> bool {
    let lower = format_name.to_ascii_lowercase();
    let tokens: Vec<&str> = lower.split(',').map(|s| s.trim()).collect();
    match expected {
        ConvertFormat::Mp4 => {
            tokens.contains(&"mp4")
                || tokens.contains(&"mov")
                || tokens.contains(&"m4a")
                || tokens.contains(&"3gp")
        }
        ConvertFormat::Mov => {
            tokens.contains(&"mov")
                || tokens.contains(&"mp4")
                || tokens.contains(&"m4a")
                || tokens.contains(&"3gp")
        }
        ConvertFormat::Mkv => tokens.contains(&"matroska"),
        ConvertFormat::Webm => {
            tokens.contains(&"webm")
                || tokens.contains(&"matroska")
                || lower.contains("webm")
                || lower.contains("matroska")
        }
        ConvertFormat::Avi => tokens.contains(&"avi"),
        ConvertFormat::Wmv => tokens.contains(&"asf"),
        ConvertFormat::Gif => tokens.contains(&"gif"),
        ConvertFormat::Mp3 => tokens.contains(&"mp3"),
        ConvertFormat::Wav => tokens.contains(&"wav"),
        ConvertFormat::Flac => tokens.contains(&"flac"),
        ConvertFormat::Ogg => tokens.contains(&"ogg"),
        ConvertFormat::Opus => tokens.contains(&"ogg") || tokens.contains(&"opus"),
        ConvertFormat::Aac => {
            tokens.contains(&"ipod")
                || tokens.contains(&"m4a")
                || tokens.contains(&"mov")
                || tokens.contains(&"mp4")
                || tokens.contains(&"aac")
                || tokens.contains(&"adts")
        }
        ConvertFormat::Aiff => tokens.contains(&"aiff"),
        ConvertFormat::Wma => tokens.contains(&"asf"),
        ConvertFormat::Png => tokens.contains(&"png_pipe") || tokens.contains(&"image2"),
        ConvertFormat::Jpeg => tokens.contains(&"image2") || tokens.contains(&"jpeg_pipe"),
        ConvertFormat::WebP => tokens.contains(&"webp") || tokens.contains(&"image2"),
        _ => true,
    }
}

// ---------------------------------------------------------------------------
// Validation Expectations
// ---------------------------------------------------------------------------

/// Structured validation criteria checked against staged output probe data.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ValidationExpectation {
    pub require_video: bool,
    pub require_audio: bool,
    pub forbid_audio: bool,
    pub expected_format: Option<ConvertFormat>,
    pub min_duration_secs: Option<f64>,
}

/// Validate parsed probe data against structured expectations.
pub fn validate_probe(
    probe: &FfprobeOutput,
    expected: &ValidationExpectation,
) -> Result<(), EngineError> {
    if probe.streams.is_empty() {
        return Err(EngineError::ValidationFailed {
            message: "probe returned zero streams in output".to_string(),
        });
    }

    let mut indexes = std::collections::HashSet::new();
    for stream in &probe.streams {
        let valid = indexes.insert(stream.index)
            && stream
                .codec_name
                .as_deref()
                .is_some_and(|codec| !codec.is_empty() && codec != "unknown")
            && match stream.codec_type.as_deref() {
                Some("video") => {
                    stream.width.is_some_and(|value| value > 0)
                        && stream.height.is_some_and(|value| value > 0)
                }
                Some("audio") => {
                    stream.channels.is_some_and(|value| value > 0)
                        && stream
                            .sample_rate
                            .as_deref()
                            .and_then(|value| value.parse::<u32>().ok())
                            .is_some_and(|value| value > 0)
                }
                Some("subtitle" | "attachment" | "data") => true,
                _ => false,
            };
        if !valid {
            return Err(EngineError::ValidationFailed {
                message: format!("invalid or undecodable output stream {}", stream.index),
            });
        }
    }

    if expected.require_video && !probe.has_video() {
        return Err(EngineError::ValidationFailed {
            message: "expected video stream in output, but none found".to_string(),
        });
    }

    if expected.require_audio && !probe.has_audio() {
        return Err(EngineError::ValidationFailed {
            message: "expected audio stream in output, but none found".to_string(),
        });
    }

    if expected.forbid_audio && probe.has_audio() {
        return Err(EngineError::ValidationFailed {
            message: "output unexpectedly contains an audio stream".to_string(),
        });
    }

    if let Some(expected_fmt) = expected.expected_format {
        if let Some(container) = probe.container_format() {
            if !matches_container(container, expected_fmt) {
                return Err(EngineError::ValidationFailed {
                    message: format!(
                        "container format '{}' does not match expected format {:?}",
                        container, expected_fmt
                    ),
                });
            }
        } else {
            return Err(EngineError::ValidationFailed {
                message: "missing container format in output probe".to_string(),
            });
        }
    }

    if let Some(min_duration) = expected.min_duration_secs {
        if let Some(duration) = probe.duration_seconds() {
            // Allow small 0.05s tolerance for encoder timestamp padding
            if duration + 0.05 < min_duration {
                return Err(EngineError::ValidationFailed {
                    message: format!(
                        "output duration {:.3}s is less than minimum expected {:.3}s",
                        duration, min_duration
                    ),
                });
            }
        } else {
            return Err(EngineError::ValidationFailed {
                message: "output has no measurable duration".to_string(),
            });
        }
    }

    Ok(())
}

/// Reject successful encodes which silently lose streams or ignore requested geometry.
fn validate_output_semantics(
    input: &FfprobeOutput,
    output: &FfprobeOutput,
    options: &OperationOptions,
    target_format: Option<ConvertFormat>,
) -> Result<(), EngineError> {
    let fail = |message: &str| EngineError::ValidationFailed {
        message: message.to_string(),
    };
    if compression_preset(options).is_some()
        && let Some((codec, before)) = compression_video(target_format, input)
    {
        let after = output
            .video_stream()
            .ok_or_else(|| fail("compressed output has no video stream"))?;
        if before.codec_name != after.codec_name
            || codec.pixel_format(after) != codec.pixel_format(before)
            || video_color_tags(before)
                .into_iter()
                .zip(video_color_tags(after))
                .any(|((_, before), (_, after))| before.is_some() && before != after)
        {
            return Err(fail(
                "compression changed the video codec, bit depth, or color signaling",
            ));
        }
    }
    let lossless = matches!(options, OperationOptions::Compress(opts)
        if opts.mode == CompressionMode::Lossless);
    let retained = lossless
        || matches!(
            options,
            OperationOptions::RemoveMetadata
                | OperationOptions::EditMetadata(_)
                | OperationOptions::Resize(_)
                | OperationOptions::Trim(_)
        );
    if retained {
        if input.streams.len() != output.streams.len() {
            return Err(fail(
                "retained-container operation changed the stream count",
            ));
        }
        for (before, after) in input.streams.iter().zip(&output.streams) {
            if before.codec_type != after.codec_type {
                return Err(fail(
                    "retained-container operation changed stream ordering or types",
                ));
            }
            if (lossless
                || matches!(
                    options,
                    OperationOptions::RemoveMetadata | OperationOptions::EditMetadata(_)
                ))
                && (before.codec_name != after.codec_name
                    || before.width != after.width
                    || before.height != after.height
                    || before.channels != after.channels
                    || before.sample_rate != after.sample_rate
                    || before.sample_fmt != after.sample_fmt
                    || before.bits_per_sample != after.bits_per_sample
                    || before.bits_per_raw_sample != after.bits_per_raw_sample)
            {
                return Err(fail(
                    "stream-copy operation changed codec or sample representation",
                ));
            }
        }
    }
    let dimensions = match options {
        OperationOptions::Resize(opts) => Some((opts.width, opts.height)),
        OperationOptions::MediaConvert(opts) if opts.preset == MediaPreset::Custom => {
            opts.custom.as_ref().map(|opts| (opts.width, opts.height))
        }
        OperationOptions::MediaCompress(opts) if opts.preset == MediaPreset::Custom => {
            opts.custom.as_ref().map(|opts| (opts.width, opts.height))
        }
        _ => None,
    };
    if let Some((width, height)) = dimensions {
        for video in output
            .streams
            .iter()
            .filter(|stream| stream.codec_type.as_deref() == Some("video"))
        {
            if width.is_some_and(|width| video.width != Some(width))
                || height.is_some_and(|height| video.height != Some(height))
            {
                return Err(fail(
                    "output video dimensions do not match the requested dimensions",
                ));
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Argv Construction
// ---------------------------------------------------------------------------

/// Request context needed to construct deterministic FFmpeg arguments.
#[derive(Debug, Clone)]
pub struct FfmpegArgContext<'a> {
    pub input_path: &'a Path,
    pub staging_path: &'a Path,
    pub options: &'a OperationOptions,
    pub input_probe: &'a FfprobeOutput,
    pub target_format: Option<ConvertFormat>,
}

const LOCAL_MEDIA_PROTOCOLS: &str = "file,pipe,fd,concat,crypto,data";

/// Frame extraction always has a production-time count and aggregate disk ceiling.
pub const MAX_EXTRACTED_FRAMES: u32 = 256;
pub const DEFAULT_EXTRACTED_FRAMES: u32 = 100;
pub const MAX_EXTRACTED_BYTES: u64 = 512 * 1024 * 1024;

fn frame_limit(options: &ExtractFramesOptions) -> u32 {
    if options.max_frames == 0 {
        DEFAULT_EXTRACTED_FRAMES
    } else {
        options.max_frames.min(MAX_EXTRACTED_FRAMES)
    }
}

/// Construct deterministic argument vector for executing FFmpeg.
///
/// Invariants:
/// - Always begins with `-nostdin` and `-y`
/// - Staging output path is strictly isolated
/// - Progress is piped through `-progress pipe:1`
pub fn build_ffmpeg_args(ctx: &FfmpegArgContext) -> Result<Vec<OsString>, JobError> {
    let mut args: Vec<OsString> = vec![
        OsString::from("-nostdin"),
        OsString::from("-y"),
        // Prevent playlists and manifests from initiating network requests.
        OsString::from("-protocol_whitelist"),
        OsString::from(LOCAL_MEDIA_PROTOCOLS),
        OsString::from("-i"),
        ctx.input_path.as_os_str().to_os_string(),
    ];
    match ctx.options {
        OperationOptions::MediaConvert(opts) => {
            append_media_convert_args(
                &mut args,
                opts.format,
                opts.preset,
                opts.custom.as_ref(),
                ctx.input_probe,
                false,
            )?;
        }
        OperationOptions::MediaCompress(opts) => {
            let target_format = ctx
                .target_format
                .or_else(|| {
                    ctx.input_path
                        .extension()
                        .and_then(|e| e.to_str())
                        .and_then(format_from_extension)
                })
                .ok_or_else(|| JobError::InvalidRequest {
                    message: format!(
                        "cannot determine format for media compression of {}",
                        ctx.input_path.display()
                    ),
                })?;
            append_media_convert_args(
                &mut args,
                target_format,
                opts.preset,
                opts.custom.as_ref(),
                ctx.input_probe,
                true,
            )?;
        }
        OperationOptions::Convert(opts) => {
            if !is_media_format(opts.format) {
                return Err(JobError::UnsupportedOperation {
                    operation: OperationId::Convert,
                    path: ctx.input_path.to_path_buf(),
                });
            }
            let preset = opts
                .quality
                .map_or(MediaPreset::Balanced, preset_for_quality);
            append_media_convert_args(
                &mut args,
                opts.format,
                preset,
                None,
                ctx.input_probe,
                false,
            )?;
        }
        OperationOptions::Compress(opts) => {
            let target_format = ctx
                .target_format
                .or_else(|| {
                    ctx.input_path
                        .extension()
                        .and_then(|e| e.to_str())
                        .and_then(format_from_extension)
                })
                .ok_or_else(|| JobError::InvalidRequest {
                    message: format!(
                        "cannot determine format for media compression of {}",
                        ctx.input_path.display()
                    ),
                })?;

            match opts.mode {
                CompressionMode::Lossless => {
                    append_lossless_compress_args(&mut args, target_format, ctx.input_probe)?;
                }
                CompressionMode::Lossy { quality } => {
                    let preset = preset_for_quality(quality);
                    append_media_convert_args(
                        &mut args,
                        target_format,
                        preset,
                        None,
                        ctx.input_probe,
                        true,
                    )?;
                }
            }
        }
        OperationOptions::Resize(opts) => {
            append_resize_args(&mut args, opts, ctx.input_probe, ctx.input_path)?;
        }
        OperationOptions::Trim(opts) => {
            append_trim_args(&mut args, opts, ctx.input_probe, ctx.input_path)?;
        }
        OperationOptions::ExtractAudio => {
            append_extract_audio_args(&mut args, ctx.input_probe, ctx.input_path)?;
        }
        OperationOptions::ExtractFrames(opts) => {
            append_extract_frames_args(&mut args, opts, ctx.input_probe, ctx.input_path)?;
        }
        OperationOptions::RemoveAudio => {
            append_remove_audio_args(&mut args, ctx.input_probe, ctx.input_path)?;
        }
        OperationOptions::ChangeBitrate(opts) => {
            append_change_bitrate_args(&mut args, opts, ctx.input_probe, ctx.input_path)?;
        }
        OperationOptions::RemoveMetadata => {
            append_remove_metadata_args(&mut args, ctx.input_path);
        }
        OperationOptions::EditMetadata(fields) => {
            append_edit_metadata_args(&mut args, fields);
        }
        OperationOptions::Inspect => {
            return Err(JobError::InvalidRequest {
                message: "Inspect operation does not execute ffmpeg transcoding".to_string(),
            });
        }
        other => {
            return Err(JobError::UnsupportedOperation {
                operation: other.operation_id(),
                path: ctx.input_path.to_path_buf(),
            });
        }
    }
    let output_format = match ctx.options {
        OperationOptions::MediaConvert(options) => Some(options.format),
        OperationOptions::Convert(options) => Some(options.format),
        OperationOptions::ExtractFrames(options) => Some(options.format),
        _ => ctx.target_format.or_else(|| {
            ctx.input_path
                .extension()
                .and_then(|extension| extension.to_str())
                .and_then(format_from_extension)
        }),
    };
    if let Some(muxer) = output_format.and_then(muxer_name) {
        args.push(OsString::from("-f"));
        args.push(OsString::from(muxer));
    }

    // Monotonic progress output pipe
    args.push(OsString::from("-progress"));
    args.push(OsString::from("pipe:1"));

    // Staging path output
    args.push(ctx.staging_path.as_os_str().to_os_string());

    Ok(args)
}

fn muxer_name(format: ConvertFormat) -> Option<&'static str> {
    match format {
        ConvertFormat::Mp4 => Some("mp4"),
        ConvertFormat::Mov => Some("mov"),
        ConvertFormat::Mkv => Some("matroska"),
        ConvertFormat::Webm => Some("webm"),
        ConvertFormat::Avi => Some("avi"),
        ConvertFormat::Wmv => Some("asf"),
        ConvertFormat::Gif => Some("gif"),
        ConvertFormat::Mp3 => Some("mp3"),
        ConvertFormat::Flac => Some("flac"),
        ConvertFormat::Ogg => Some("ogg"),
        ConvertFormat::Wav => Some("wav"),
        ConvertFormat::Opus => Some("opus"),
        ConvertFormat::Aac => Some("ipod"),
        ConvertFormat::Aiff => Some("aiff"),
        ConvertFormat::Wma => Some("asf"),
        ConvertFormat::Png
        | ConvertFormat::Jpeg
        | ConvertFormat::WebP
        | ConvertFormat::Heic
        | ConvertFormat::Avif
        | ConvertFormat::Tiff
        | ConvertFormat::Bmp => Some("image2"),
        ConvertFormat::Pdf
        | ConvertFormat::Docx
        | ConvertFormat::Pages
        | ConvertFormat::Pptx
        | ConvertFormat::Xlsx
        | ConvertFormat::Epub
        | ConvertFormat::Txt
        | ConvertFormat::Md
        | ConvertFormat::Ods
        | ConvertFormat::Csv
        | ConvertFormat::Tsv
        | ConvertFormat::Html
        | ConvertFormat::Srt
        | ConvertFormat::Vtt
        | ConvertFormat::Zip
        | ConvertFormat::Tar
        | ConvertFormat::TarGz => None,
    }
}

fn preset_for_quality(quality: u8) -> MediaPreset {
    match quality {
        85.. => MediaPreset::HighQuality,
        60.. => MediaPreset::Balanced,
        _ => MediaPreset::SmallFile,
    }
}

fn compression_preset(options: &OperationOptions) -> Option<MediaPreset> {
    match options {
        OperationOptions::MediaCompress(opts) => Some(opts.preset),
        OperationOptions::Compress(opts) => match opts.mode {
            CompressionMode::Lossy { quality } => Some(preset_for_quality(quality)),
            CompressionMode::Lossless => None,
        },
        _ => None,
    }
}

#[derive(Clone, Copy)]
enum CompressionVideoCodec {
    H264,
    Hevc,
}

impl CompressionVideoCodec {
    fn encoder(self) -> &'static str {
        match self {
            Self::H264 => "libx264",
            Self::Hevc => "libx265",
        }
    }

    fn pixel_format(self, video: &StreamInfo) -> Option<&'static str> {
        // HEVC usually omits bits_per_raw_sample; software decoders expose
        // the depth in the planar pixel format (e.g. yuv420p10le) instead.
        let format_depth = video
            .pix_fmt
            .as_deref()
            .and_then(|fmt| fmt.strip_suffix("le").or_else(|| fmt.strip_suffix("be")))
            .and_then(|fmt| {
                fmt.rsplit_once('p')
                    .map(|(_, depth)| depth)
                    .or_else(|| fmt.strip_prefix("gray"))
            })
            .and_then(|n| n.parse::<u8>().ok())
            .filter(|&depth| (9..=16).contains(&depth));
        let depth = video
            .bits_per_raw_sample
            .as_deref()
            .and_then(|n| n.parse::<u8>().ok())
            .max(format_depth)
            .unwrap_or(8);
        match depth {
            0..=8 => Some("yuv420p"),
            9..=10 => Some("yuv420p10le"),
            11..=12 if matches!(self, Self::Hevc) => Some("yuv420p12le"),
            _ => None,
        }
    }

    fn rate_control(self, preset: MediaPreset) -> Option<(&'static str, f64)> {
        use MediaPreset::{Balanced, HighQuality, SmallFile, WebOptimized};
        // Bundled FFmpeg, medium, 640x360 @ 24 fps testsrc2 (clean / seeded
        // noise=6), measured video bits/pixel/frame, Light/Balanced/Web/Small:
        // x264 .152/.120/.096/.074 clean, .183/.126/.096/.072 noisy;
        // Main10 x265 HLG .114/.083/.066/.051 clean, .096/.069/.051/.040 noisy.
        // Use roughly half the lower measured rates as conservative skip
        // floors: CRF output size varies with content, not just resolution.
        Some(match (self, preset) {
            (Self::H264, HighQuality) => ("21", 0.075),
            (Self::H264, Balanced) => ("24", 0.055),
            (Self::H264, WebOptimized) => ("26", 0.045),
            (Self::H264, SmallFile) => ("28", 0.035),
            (Self::Hevc, HighQuality) => ("26", 0.050),
            (Self::Hevc, Balanced) => ("29", 0.035),
            (Self::Hevc, WebOptimized) => ("31", 0.025),
            (Self::Hevc, SmallFile) => ("33", 0.020),
            (_, MediaPreset::Custom) => return None,
        })
    }
}

fn compression_video(
    format: Option<ConvertFormat>,
    probe: &FfprobeOutput,
) -> Option<(CompressionVideoCodec, &StreamInfo)> {
    if !matches!(
        format,
        Some(ConvertFormat::Mp4 | ConvertFormat::Mov | ConvertFormat::Mkv)
    ) {
        return None;
    }
    // Match FFmpeg's automatic selection by default disposition, then area.
    // An attached picture is not the video to be compressed.
    let video = probe
        .streams
        .iter()
        .filter(|s| {
            s.codec_type.as_deref() == Some("video")
                && s.disposition.as_ref().is_none_or(|d| d.attached_pic == 0)
        })
        .max_by_key(|s| {
            (
                s.disposition.as_ref().is_some_and(|d| d.default == 1),
                u64::from(s.width.unwrap_or(0)) * u64::from(s.height.unwrap_or(0)),
                std::cmp::Reverse(s.index),
            )
        })?;
    let codec = match video.codec_name.as_deref()? {
        "h264" => CompressionVideoCodec::H264,
        "hevc" => CompressionVideoCodec::Hevc,
        _ => return None,
    };
    Some((codec, video))
}

fn video_color_tags(video: &StreamInfo) -> [(&'static str, Option<&str>); 4] {
    [
        ("-color_primaries", video.color_primaries.as_deref()),
        ("-color_trc", video.color_transfer.as_deref()),
        ("-colorspace", video.color_space.as_deref()),
        ("-color_range", video.color_range.as_deref()),
    ]
    .map(|(flag, value)| {
        (
            flag,
            value.filter(|&tag| !matches!(tag, "unknown" | "unspecified" | "reserved")),
        )
    })
}

fn default_audio(probe: &FfprobeOutput) -> Option<&StreamInfo> {
    probe
        .streams
        .iter()
        .filter(|s| s.codec_type.as_deref() == Some("audio"))
        .max_by_key(|s| {
            (
                s.disposition.as_ref().is_some_and(|d| d.default == 1),
                s.channels.unwrap_or(0),
                std::cmp::Reverse(s.index),
            )
        })
}

fn preset_audio_kbps(preset: MediaPreset) -> Option<u32> {
    match preset {
        MediaPreset::HighQuality => Some(256),
        MediaPreset::Balanced => Some(192),
        MediaPreset::SmallFile | MediaPreset::WebOptimized => Some(128),
        MediaPreset::Custom => None,
    }
}

fn video_bits_per_pixel(video: &StreamInfo) -> Option<f64> {
    let parse_rate = |rate: &str| {
        let (num, den) = rate.split_once('/')?;
        let num: u32 = num.parse().ok()?;
        let den: u32 = den.parse().ok()?;
        (num > 0 && den > 0).then(|| f64::from(num) / f64::from(den))
    };
    let fps = video
        .avg_frame_rate
        .as_deref()
        .and_then(parse_rate)
        .or_else(|| video.r_frame_rate.as_deref().and_then(parse_rate))?;
    let pixels = f64::from(video.width?) * f64::from(video.height?);
    let bitrate: u64 = video.bit_rate.as_deref()?.parse().ok()?;
    (pixels > 0.0 && bitrate > 0).then(|| bitrate as f64 / (pixels * fps))
}

fn check_video_compression(
    path: &Path,
    probe: &FfprobeOutput,
    options: &OperationOptions,
) -> Result<(), JobError> {
    let format = path
        .extension()
        .and_then(|ext| ext.to_str())
        .and_then(format_from_extension);
    if let Some(preset) = compression_preset(options)
        && let Some((codec, video)) = compression_video(format, probe)
        && let Some((_, floor)) = codec.rate_control(preset)
        && video_bits_per_pixel(video).is_some_and(|bpp| bpp <= floor)
        // Don't skip if re-encoding the selected audio alone could save space,
        // or if its bitrate isn't known.
        && default_audio(probe).is_none_or(|audio| {
            audio
                .bit_rate
                .as_deref()
                .and_then(|rate| rate.parse::<u32>().ok())
                .zip(preset_audio_kbps(preset))
                .is_some_and(|(rate, target)| rate <= target * 1000)
        })
    {
        return Err(JobError::AlreadyCompact {
            path: path.to_path_buf(),
        });
    }
    Ok(())
}

fn append_h26x_args(
    args: &mut Vec<OsString>,
    format: ConvertFormat,
    preset: MediaPreset,
    custom: Option<&MediaEncodingOptions>,
    probe: &FfprobeOutput,
    compress: bool,
) -> Result<(), JobError> {
    let compression = compress
        .then(|| compression_video(Some(format), probe))
        .flatten();
    let (encoder, pixel_format) = if let Some((codec, video)) = compression {
        let pixel_format = codec
            .pixel_format(video)
            .ok_or_else(|| JobError::InvalidRequest {
                message: "bundled video encoder cannot preserve the source bit depth".to_string(),
            })?;
        // Bind the probe data to the encoded stream, even with cover art or
        // more than one video stream in the source.
        args.extend([OsString::from("-map"), format!("0:{}", video.index).into()]);
        if let Some(audio) = default_audio(probe) {
            args.extend([OsString::from("-map"), format!("0:{}", audio.index).into()]);
        }
        for (flag, tag) in video_color_tags(video) {
            if let Some(tag) = tag {
                args.extend([flag, tag].map(OsString::from));
            }
        }
        if matches!(codec, CompressionVideoCodec::Hevc) {
            // Bundled libx265 imports decoded mastering-display and content
            // light metadata from FFmpeg frame side data, for HLG and PQ.
            // No tonemapping filter or fabricated HDR metadata is needed.
            args.extend(["-x265-params", "pools=4"].map(OsString::from));
            if matches!(format, ConvertFormat::Mp4 | ConvertFormat::Mov) {
                args.extend(["-tag:v", "hvc1"].map(OsString::from));
            }
        }
        (codec.encoder(), pixel_format)
    } else {
        ("libx264", "yuv420p")
    };
    args.extend(["-c:v", encoder].map(OsString::from));
    let rate = compression
        .and_then(|(codec, _)| codec.rate_control(preset))
        .map(|(crf, _)| ("medium", crf))
        .or(match preset {
            MediaPreset::HighQuality => Some(("slow", "18")),
            MediaPreset::Balanced => Some(("slow", "23")),
            MediaPreset::SmallFile => Some(("fast", "28")),
            MediaPreset::WebOptimized => Some(("medium", "24")),
            MediaPreset::Custom => None,
        });
    if let Some((speed, crf)) = rate {
        args.extend(["-preset", speed, "-crf", crf].map(OsString::from));
    }
    args.extend(["-pix_fmt", pixel_format].map(OsString::from));
    if preset == MediaPreset::WebOptimized
        && matches!(format, ConvertFormat::Mp4 | ConvertFormat::Mov)
    {
        args.extend(["-movflags", "+faststart"].map(OsString::from));
    }
    if preset == MediaPreset::Custom
        && let Some(c) = custom
    {
        if let Some(bitrate) = c.video_bitrate_kbps {
            args.extend([OsString::from("-b:v"), format!("{bitrate}k").into()]);
        }
        if let Some(scale) = custom_scale(c) {
            args.extend([OsString::from("-vf"), scale.into()]);
        }
    }
    if probe.has_audio() {
        args.extend(["-c:a", "aac"].map(OsString::from));
        let bitrate = if preset == MediaPreset::Custom {
            custom.and_then(|c| c.audio_bitrate_kbps)
        } else {
            preset_audio_kbps(preset)
        };
        if let Some(bitrate) = bitrate {
            args.extend([OsString::from("-b:a"), format!("{bitrate}k").into()]);
        }
    }
    Ok(())
}

fn append_media_convert_args(
    args: &mut Vec<OsString>,
    format: ConvertFormat,
    preset: MediaPreset,
    custom: Option<&MediaEncodingOptions>,
    probe: &FfprobeOutput,
    compress: bool,
) -> Result<(), JobError> {
    if !is_media_format(format) {
        return Err(JobError::InvalidRequest {
            message: format!("target format {:?} is not a supported media format", format),
        });
    }

    // Explicit unsupported combination check: audio-only input cannot produce video output
    if format.is_video() && !probe.has_video() {
        return Err(JobError::InvalidRequest {
            message: format!(
                "cannot convert audio-only input into video container {:?}",
                format
            ),
        });
    }

    if preset == MediaPreset::Custom && custom.is_none_or(|c| c.is_empty()) {
        return Err(JobError::InvalidRequest {
            message: "custom preset requires non-empty MediaEncodingOptions".to_string(),
        });
    }

    match format {
        ConvertFormat::Mp4 | ConvertFormat::Mov | ConvertFormat::Mkv => {
            append_h26x_args(args, format, preset, custom, probe, compress)?;
        }
        ConvertFormat::Webm => {
            args.extend(["-c:v", "libvpx-vp9"].iter().map(OsString::from));
            match preset {
                MediaPreset::HighQuality => {
                    args.extend(
                        ["-crf", "24", "-b:v", "0", "-pix_fmt", "yuv420p"]
                            .iter()
                            .map(OsString::from),
                    );
                    if probe.has_audio() {
                        args.extend(
                            ["-c:a", "libopus", "-b:a", "192k"]
                                .iter()
                                .map(OsString::from),
                        );
                    }
                }
                MediaPreset::Balanced => {
                    args.extend(
                        ["-crf", "32", "-b:v", "0", "-pix_fmt", "yuv420p"]
                            .iter()
                            .map(OsString::from),
                    );
                    if probe.has_audio() {
                        args.extend(
                            ["-c:a", "libopus", "-b:a", "128k"]
                                .iter()
                                .map(OsString::from),
                        );
                    }
                }
                MediaPreset::SmallFile => {
                    args.extend(
                        ["-crf", "40", "-b:v", "0", "-pix_fmt", "yuv420p"]
                            .iter()
                            .map(OsString::from),
                    );
                    if probe.has_audio() {
                        args.extend(
                            ["-c:a", "libopus", "-b:a", "96k"]
                                .iter()
                                .map(OsString::from),
                        );
                    }
                }
                MediaPreset::WebOptimized => {
                    args.extend(
                        ["-crf", "33", "-b:v", "0", "-pix_fmt", "yuv420p"]
                            .iter()
                            .map(OsString::from),
                    );
                    if probe.has_audio() {
                        args.extend(
                            ["-c:a", "libopus", "-b:a", "128k"]
                                .iter()
                                .map(OsString::from),
                        );
                    }
                }
                MediaPreset::Custom => {
                    args.extend(["-pix_fmt", "yuv420p"].iter().map(OsString::from));
                    if let Some(c) = custom {
                        if let Some(vb) = c.video_bitrate_kbps {
                            args.push(OsString::from("-b:v"));
                            args.push(OsString::from(format!("{}k", vb)));
                        } else {
                            args.extend(["-b:v", "0"].iter().map(OsString::from));
                        }
                        if let Some(scale) = custom_scale(c) {
                            args.push(OsString::from("-vf"));
                            args.push(OsString::from(scale));
                        }
                        if probe.has_audio() {
                            args.extend(["-c:a", "libopus"].iter().map(OsString::from));
                            if let Some(ab) = c.audio_bitrate_kbps {
                                args.push(OsString::from("-b:a"));
                                args.push(OsString::from(format!("{}k", ab)));
                            }
                        }
                    }
                }
            }
        }
        ConvertFormat::Avi => {
            args.extend(["-c:v", "mpeg4"].iter().map(OsString::from));
            match preset {
                MediaPreset::HighQuality => {
                    args.extend(
                        ["-q:v", "2", "-pix_fmt", "yuv420p"]
                            .iter()
                            .map(OsString::from),
                    );
                    if probe.has_audio() {
                        args.extend(
                            ["-c:a", "libmp3lame", "-b:a", "256k"]
                                .iter()
                                .map(OsString::from),
                        );
                    }
                }
                MediaPreset::Balanced => {
                    args.extend(
                        ["-q:v", "4", "-pix_fmt", "yuv420p"]
                            .iter()
                            .map(OsString::from),
                    );
                    if probe.has_audio() {
                        args.extend(
                            ["-c:a", "libmp3lame", "-b:a", "192k"]
                                .iter()
                                .map(OsString::from),
                        );
                    }
                }
                MediaPreset::SmallFile => {
                    args.extend(
                        ["-q:v", "7", "-pix_fmt", "yuv420p"]
                            .iter()
                            .map(OsString::from),
                    );
                    if probe.has_audio() {
                        args.extend(
                            ["-c:a", "libmp3lame", "-b:a", "128k"]
                                .iter()
                                .map(OsString::from),
                        );
                    }
                }
                MediaPreset::WebOptimized => {
                    args.extend(
                        ["-q:v", "5", "-pix_fmt", "yuv420p"]
                            .iter()
                            .map(OsString::from),
                    );
                    if probe.has_audio() {
                        args.extend(
                            ["-c:a", "libmp3lame", "-b:a", "128k"]
                                .iter()
                                .map(OsString::from),
                        );
                    }
                }
                MediaPreset::Custom => {
                    args.extend(["-pix_fmt", "yuv420p"].iter().map(OsString::from));
                    if let Some(c) = custom {
                        if let Some(vb) = c.video_bitrate_kbps {
                            args.push(OsString::from("-b:v"));
                            args.push(OsString::from(format!("{}k", vb)));
                        } else {
                            args.extend(["-q:v", "4"].iter().map(OsString::from));
                        }
                        if let Some(scale) = custom_scale(c) {
                            args.push(OsString::from("-vf"));
                            args.push(OsString::from(scale));
                        }
                        if probe.has_audio() {
                            args.extend(["-c:a", "libmp3lame"].iter().map(OsString::from));
                            if let Some(ab) = c.audio_bitrate_kbps {
                                args.push(OsString::from("-b:a"));
                                args.push(OsString::from(format!("{}k", ab)));
                            }
                        }
                    }
                }
            }
        }
        ConvertFormat::Wmv => {
            args.extend(["-c:v", "wmv2"].iter().map(OsString::from));
            match preset {
                MediaPreset::HighQuality => {
                    args.extend(
                        ["-b:v", "2500k", "-pix_fmt", "yuv420p"]
                            .iter()
                            .map(OsString::from),
                    );
                    if probe.has_audio() {
                        args.extend(["-c:a", "wmav2", "-b:a", "192k"].iter().map(OsString::from));
                    }
                }
                MediaPreset::Balanced => {
                    args.extend(
                        ["-b:v", "1500k", "-pix_fmt", "yuv420p"]
                            .iter()
                            .map(OsString::from),
                    );
                    if probe.has_audio() {
                        args.extend(["-c:a", "wmav2", "-b:a", "128k"].iter().map(OsString::from));
                    }
                }
                MediaPreset::SmallFile => {
                    args.extend(
                        ["-b:v", "800k", "-pix_fmt", "yuv420p"]
                            .iter()
                            .map(OsString::from),
                    );
                    if probe.has_audio() {
                        args.extend(["-c:a", "wmav2", "-b:a", "64k"].iter().map(OsString::from));
                    }
                }
                MediaPreset::WebOptimized => {
                    args.extend(
                        ["-b:v", "1000k", "-pix_fmt", "yuv420p"]
                            .iter()
                            .map(OsString::from),
                    );
                    if probe.has_audio() {
                        args.extend(["-c:a", "wmav2", "-b:a", "96k"].iter().map(OsString::from));
                    }
                }
                MediaPreset::Custom => {
                    args.extend(["-pix_fmt", "yuv420p"].iter().map(OsString::from));
                    if let Some(c) = custom {
                        if let Some(vb) = c.video_bitrate_kbps {
                            args.push(OsString::from("-b:v"));
                            args.push(OsString::from(format!("{}k", vb)));
                        } else {
                            args.extend(["-b:v", "1500k"].iter().map(OsString::from));
                        }
                        if let Some(scale) = custom_scale(c) {
                            args.push(OsString::from("-vf"));
                            args.push(OsString::from(scale));
                        }
                        if probe.has_audio() {
                            args.extend(["-c:a", "wmav2"].iter().map(OsString::from));
                            if let Some(ab) = c.audio_bitrate_kbps {
                                args.push(OsString::from("-b:a"));
                                args.push(OsString::from(format!("{}k", ab)));
                            }
                        }
                    }
                }
            }
        }
        ConvertFormat::Gif => {
            args.push(OsString::from("-an"));
            match preset {
                MediaPreset::HighQuality => {
                    args.extend(
                        [
                            "-vf",
                            "fps=20,split[s0][s1];[s0]palettegen=stats_mode=full[p];[s1][p]paletteuse=dither=sierra2_4a",
                        ]
                        .iter()
                        .map(OsString::from),
                    );
                }
                MediaPreset::Balanced => {
                    args.extend(
                        [
                            "-vf",
                            "fps=15,split[s0][s1];[s0]palettegen[p];[s1][p]paletteuse=dither=bayer:bayer_scale=3",
                        ]
                        .iter()
                        .map(OsString::from),
                    );
                }
                MediaPreset::SmallFile => {
                    args.extend(
                        [
                            "-vf",
                            "fps=10,scale=iw*0.75:ih*0.75:flags=lanczos,split[s0][s1];[s0]palettegen[p];[s1][p]paletteuse=dither=bayer:bayer_scale=5",
                        ]
                        .iter()
                        .map(OsString::from),
                    );
                }
                MediaPreset::WebOptimized => {
                    args.extend(
                        [
                            "-vf",
                            "fps=12,split[s0][s1];[s0]palettegen[p];[s1][p]paletteuse=dither=bayer:bayer_scale=3",
                        ]
                        .iter()
                        .map(OsString::from),
                    );
                }
                MediaPreset::Custom => {
                    if let Some(c) = custom {
                        if let Some(scale) = custom_scale(c) {
                            args.push(OsString::from("-vf"));
                            args.push(OsString::from(format!(
                                "fps=15,{},split[s0][s1];[s0]palettegen[p];[s1][p]paletteuse",
                                scale
                            )));
                        } else {
                            args.extend(
                                [
                                    "-vf",
                                    "fps=15,split[s0][s1];[s0]palettegen[p];[s1][p]paletteuse",
                                ]
                                .iter()
                                .map(OsString::from),
                            );
                        }
                    }
                }
            }
        }
        ConvertFormat::Mp3 => {
            args.push(OsString::from("-vn"));
            args.extend(["-c:a", "libmp3lame"].iter().map(OsString::from));
            match preset {
                MediaPreset::HighQuality => {
                    args.extend(["-b:a", "320k"].iter().map(OsString::from));
                }
                MediaPreset::Balanced => {
                    args.extend(["-b:a", "192k"].iter().map(OsString::from));
                }
                MediaPreset::SmallFile | MediaPreset::WebOptimized => {
                    args.extend(["-b:a", "128k"].iter().map(OsString::from));
                }
                MediaPreset::Custom => {
                    if let Some(c) = custom
                        && let Some(ab) = c.audio_bitrate_kbps
                    {
                        args.push(OsString::from("-b:a"));
                        args.push(OsString::from(format!("{}k", ab)));
                    } else {
                        args.extend(["-b:a", "192k"].iter().map(OsString::from));
                    }
                }
            }
        }
        ConvertFormat::Wav => {
            args.push(OsString::from("-vn"));
            args.push(OsString::from("-c:a"));
            args.push(OsString::from(pcm_codec(probe, false)));
        }
        ConvertFormat::Flac => {
            args.push(OsString::from("-vn"));
            args.extend(["-c:a", "flac"].iter().map(OsString::from));
            // FLAC levels only trade encode time for size; output audio is
            // bit-identical, so always use the smallest.
            args.extend(["-compression_level", "12"].iter().map(OsString::from));
        }
        ConvertFormat::Ogg => {
            args.push(OsString::from("-vn"));
            args.extend(["-c:a", "libvorbis"].iter().map(OsString::from));
            match preset {
                MediaPreset::HighQuality => {
                    args.extend(["-q:a", "7"].iter().map(OsString::from));
                }
                MediaPreset::Balanced => {
                    args.extend(["-q:a", "5"].iter().map(OsString::from));
                }
                MediaPreset::SmallFile => {
                    args.extend(["-q:a", "2"].iter().map(OsString::from));
                }
                MediaPreset::WebOptimized => {
                    args.extend(["-q:a", "4"].iter().map(OsString::from));
                }
                MediaPreset::Custom => {
                    if let Some(c) = custom
                        && let Some(ab) = c.audio_bitrate_kbps
                    {
                        args.push(OsString::from("-b:a"));
                        args.push(OsString::from(format!("{}k", ab)));
                    } else {
                        args.extend(["-q:a", "5"].iter().map(OsString::from));
                    }
                }
            }
        }
        ConvertFormat::Opus => {
            args.push(OsString::from("-vn"));
            args.extend(["-c:a", "libopus"].iter().map(OsString::from));
            match preset {
                MediaPreset::HighQuality => {
                    args.extend(["-b:a", "192k"].iter().map(OsString::from));
                }
                MediaPreset::Balanced => {
                    args.extend(["-b:a", "128k"].iter().map(OsString::from));
                }
                MediaPreset::SmallFile => {
                    args.extend(["-b:a", "64k"].iter().map(OsString::from));
                }
                MediaPreset::WebOptimized => {
                    args.extend(["-b:a", "96k"].iter().map(OsString::from));
                }
                MediaPreset::Custom => {
                    if let Some(c) = custom
                        && let Some(ab) = c.audio_bitrate_kbps
                    {
                        args.push(OsString::from("-b:a"));
                        args.push(OsString::from(format!("{}k", ab)));
                    } else {
                        args.extend(["-b:a", "128k"].iter().map(OsString::from));
                    }
                }
            }
        }
        ConvertFormat::Aac => {
            args.push(OsString::from("-vn"));
            args.extend(["-c:a", "aac"].iter().map(OsString::from));
            match preset {
                MediaPreset::HighQuality => {
                    args.extend(["-b:a", "256k"].iter().map(OsString::from));
                }
                MediaPreset::Balanced => {
                    args.extend(["-b:a", "192k"].iter().map(OsString::from));
                }
                MediaPreset::SmallFile | MediaPreset::WebOptimized => {
                    args.extend(["-b:a", "128k"].iter().map(OsString::from));
                }
                MediaPreset::Custom => {
                    if let Some(c) = custom
                        && let Some(ab) = c.audio_bitrate_kbps
                    {
                        args.push(OsString::from("-b:a"));
                        args.push(OsString::from(format!("{}k", ab)));
                    } else {
                        args.extend(["-b:a", "192k"].iter().map(OsString::from));
                    }
                }
            }
        }
        ConvertFormat::Aiff => {
            args.push(OsString::from("-vn"));
            args.push(OsString::from("-c:a"));
            args.push(OsString::from(pcm_codec(probe, true)));
        }
        ConvertFormat::Wma => {
            args.push(OsString::from("-vn"));
            args.extend(["-c:a", "wmav2"].iter().map(OsString::from));
            match preset {
                MediaPreset::HighQuality => {
                    args.extend(["-b:a", "192k"].iter().map(OsString::from));
                }
                MediaPreset::Balanced => {
                    args.extend(["-b:a", "128k"].iter().map(OsString::from));
                }
                MediaPreset::SmallFile | MediaPreset::WebOptimized => {
                    args.extend(["-b:a", "64k"].iter().map(OsString::from));
                }
                MediaPreset::Custom => {
                    if let Some(c) = custom
                        && let Some(ab) = c.audio_bitrate_kbps
                    {
                        args.push(OsString::from("-b:a"));
                        args.push(OsString::from(format!("{}k", ab)));
                    } else {
                        args.extend(["-b:a", "128k"].iter().map(OsString::from));
                    }
                }
            }
        }
        _ => {
            return Err(JobError::InvalidRequest {
                message: format!(
                    "unsupported target format {:?} for media conversion",
                    format
                ),
            });
        }
    }

    Ok(())
}

/// PCM encoder that keeps the precision of a lossless source; lossy sources
/// decode to conventional 16-bit PCM.
fn pcm_codec(probe: &FfprobeOutput, big_endian: bool) -> &'static str {
    let Some(stream) = probe.audio_stream() else {
        return if big_endian { "pcm_s16be" } else { "pcm_s16le" };
    };
    let codec = stream.codec_name.as_deref().unwrap_or("");
    let lossless =
        codec.starts_with("pcm_") || matches!(codec, "flac" | "alac" | "wavpack" | "tta" | "ape");
    let raw_bits = stream
        .bits_per_raw_sample
        .as_deref()
        .and_then(|bits| bits.parse::<u32>().ok())
        .filter(|bits| *bits > 0)
        .or(stream.bits_per_sample.filter(|bits| *bits > 0));
    let float = matches!(
        stream.sample_fmt.as_deref(),
        Some("flt" | "fltp" | "dbl" | "dblp")
    );
    let double = matches!(stream.sample_fmt.as_deref(), Some("dbl" | "dblp"));
    match (lossless, float, double, raw_bits, big_endian) {
        (true, true, true, _, false) => "pcm_f64le",
        (true, true, true, _, true) => "pcm_f64be",
        (true, true, false, _, false) => "pcm_f32le",
        (true, true, false, _, true) => "pcm_f32be",
        (true, false, _, Some(bits), false) if bits > 24 => "pcm_s32le",
        (true, false, _, Some(bits), true) if bits > 24 => "pcm_s32be",
        (true, false, _, Some(bits), false) if bits > 16 => "pcm_s24le",
        (true, false, _, Some(bits), true) if bits > 16 => "pcm_s24be",
        (_, _, _, _, false) => "pcm_s16le",
        (_, _, _, _, true) => "pcm_s16be",
    }
}

fn custom_scale(options: &MediaEncodingOptions) -> Option<String> {
    match (options.width, options.height) {
        (Some(width), Some(height)) => Some(format!("scale={width}:{height}")),
        (Some(width), None) => Some(format!("scale={width}:-2")),
        (None, Some(height)) => Some(format!("scale=-2:{height}")),
        (None, None) => None,
    }
}

fn append_lossless_compress_args(
    args: &mut Vec<OsString>,
    _format: ConvertFormat,
    _probe: &FfprobeOutput,
) -> Result<(), JobError> {
    // A retained container can copy every stream without changing sample precision,
    // color representation, subtitles, attachments, or ancillary data. If a muxer
    // cannot represent one of those streams, FFmpeg must fail rather than drop it.
    args.extend(["-map", "0", "-c", "copy"].iter().map(OsString::from));
    Ok(())
}

fn append_resize_args(
    args: &mut Vec<OsString>,
    opts: &ResizeOptions,
    probe: &FfprobeOutput,
    path: &Path,
) -> Result<(), JobError> {
    if !probe.has_video() {
        return Err(JobError::UnsupportedOperation {
            operation: OperationId::Resize,
            path: path.to_path_buf(),
        });
    }

    let filter_str = match (opts.width, opts.height, opts.maintain_aspect) {
        (Some(w), Some(h), true) => {
            format!(
                "scale={}:{}:force_original_aspect_ratio=decrease,pad={}:{}:(ow-iw)/2:(oh-ih)/2",
                w, h, w, h
            )
        }
        (Some(w), Some(h), false) => format!("scale={}:{}", w, h),
        (Some(w), None, _) => format!("scale={}:-2", w),
        (None, Some(h), _) => format!("scale=-2:{}", h),
        (None, None, _) => {
            return Err(JobError::InvalidRequest {
                message: "resize options require width or height".to_string(),
            });
        }
    };

    append_retained_container_encoders(args, probe, path)?;
    args.extend(["-vf", &filter_str].iter().map(OsString::from));
    if probe.has_audio() {
        args.extend(["-c:a", "copy"].iter().map(OsString::from));
    }

    Ok(())
}

fn append_trim_args(
    args: &mut Vec<OsString>,
    opts: &TrimOptions,
    probe: &FfprobeOutput,
    path: &Path,
) -> Result<(), JobError> {
    if opts.start_ms >= opts.end_ms {
        return Err(JobError::InvalidRequest {
            message: format!(
                "trim start_ms ({}) must be strictly less than end_ms ({})",
                opts.start_ms, opts.end_ms
            ),
        });
    }

    let start_sec = opts.start_ms as f64 / 1000.0;
    let end_sec = opts.end_ms as f64 / 1000.0;

    if let Some(dur) = probe.duration_seconds()
        && start_sec >= dur
    {
        return Err(JobError::InvalidRequest {
            message: format!(
                "trim start time {:.3}s exceeds media duration {:.3}s for {}",
                start_sec,
                dur,
                path.display()
            ),
        });
    }

    // Precise decoding seek: place -ss and -to after -i
    args.push(OsString::from("-ss"));
    args.push(OsString::from(format!("{:.3}", start_sec)));
    args.push(OsString::from("-to"));
    args.push(OsString::from(format!("{:.3}", end_sec)));

    append_retained_container_encoders(args, probe, path)?;

    Ok(())
}

fn append_retained_container_encoders(
    args: &mut Vec<OsString>,
    probe: &FfprobeOutput,
    path: &Path,
) -> Result<(), JobError> {
    let format = path
        .extension()
        .and_then(|value| value.to_str())
        .and_then(format_from_extension)
        .ok_or_else(|| JobError::InvalidRequest {
            message: format!(
                "cannot determine retained media container for {}",
                path.display()
            ),
        })?;
    args.extend(["-map", "0", "-c", "copy"].iter().map(OsString::from));
    append_media_convert_args(args, format, MediaPreset::Balanced, None, probe, false)
}

fn append_extract_audio_args(
    args: &mut Vec<OsString>,
    probe: &FfprobeOutput,
    path: &Path,
) -> Result<(), JobError> {
    if !probe.has_audio() {
        return Err(JobError::UnsupportedOperation {
            operation: OperationId::ExtractAudio,
            path: path.to_path_buf(),
        });
    }

    args.push(OsString::from("-vn"));

    // Check codec of first audio stream
    let codec = probe
        .audio_stream()
        .and_then(|s| s.codec_name.as_deref())
        .unwrap_or("");

    match codec {
        "aac" | "mp3" | "opus" | "vorbis" | "flac" => {
            args.extend(["-c:a", "copy"].iter().map(OsString::from));
        }
        _ => {
            args.extend(
                ["-c:a", "libmp3lame", "-b:a", "192k"]
                    .iter()
                    .map(OsString::from),
            );
        }
    }

    Ok(())
}

fn append_extract_frames_args(
    args: &mut Vec<OsString>,
    opts: &ExtractFramesOptions,
    probe: &FfprobeOutput,
    path: &Path,
) -> Result<(), JobError> {
    if !probe.has_video() {
        return Err(JobError::UnsupportedOperation {
            operation: OperationId::ExtractFrames,
            path: path.to_path_buf(),
        });
    }

    if !opts.format.is_image() {
        return Err(JobError::InvalidRequest {
            message: format!(
                "extract frames target {:?} is not an image format",
                opts.format
            ),
        });
    }

    if opts.interval_ms > 0 {
        let fps = 1000.0 / opts.interval_ms as f64;
        args.push(OsString::from("-vf"));
        args.push(OsString::from(format!("fps={:.4}", fps)));
    }

    args.extend(["-map", "0:v:0", "-frames:v"].iter().map(OsString::from));
    args.push(OsString::from(frame_limit(opts).to_string()));

    // FFmpeg's default WebP encoder is the animated one, which collapses every
    // extracted frame into a single animated file. Frames must be stills.
    if opts.format == ConvertFormat::WebP {
        args.extend(
            ["-c:v", "libwebp", "-f", "image2"]
                .iter()
                .map(OsString::from),
        );
    }

    args.push(OsString::from("-an"));
    Ok(())
}

fn append_remove_audio_args(
    args: &mut Vec<OsString>,
    probe: &FfprobeOutput,
    path: &Path,
) -> Result<(), JobError> {
    if !probe.has_video() {
        return Err(JobError::UnsupportedOperation {
            operation: OperationId::RemoveAudio,
            path: path.to_path_buf(),
        });
    }

    args.extend(
        ["-map", "0", "-map", "-0:a", "-c", "copy", "-an"]
            .iter()
            .map(OsString::from),
    );
    Ok(())
}

fn append_change_bitrate_args(
    args: &mut Vec<OsString>,
    opts: &ChangeBitrateOptions,
    probe: &FfprobeOutput,
    path: &Path,
) -> Result<(), JobError> {
    if !probe.has_audio() {
        return Err(JobError::UnsupportedOperation {
            operation: OperationId::ChangeBitrate,
            path: path.to_path_buf(),
        });
    }

    if opts.bitrate_kbps == 0 || opts.bitrate_kbps > entropy_core::jobs::MAX_AUDIO_BITRATE_KBPS {
        return Err(JobError::InvalidRequest {
            message: format!("invalid audio bitrate {} kbps", opts.bitrate_kbps),
        });
    }

    if probe.has_video() {
        args.extend(["-c:v", "copy"].iter().map(OsString::from));
    } else {
        args.push(OsString::from("-vn"));
    }

    args.push(OsString::from("-b:a"));
    args.push(OsString::from(format!("{}k", opts.bitrate_kbps)));

    Ok(())
}

fn append_remove_metadata_args(args: &mut Vec<OsString>, _path: &Path) {
    args.extend(
        [
            "-map",
            "0",
            "-map_metadata",
            "-1",
            "-c",
            "copy",
            "-fflags",
            "+bitexact",
            "-flags:v",
            "+bitexact",
            "-flags:a",
            "+bitexact",
        ]
        .iter()
        .map(OsString::from),
    );
}

/// Stream-copy everything and rewrite only the requested container tags.
/// `Some("")` clears a tag (ffmpeg drops empty `-metadata` values).
fn append_edit_metadata_args(
    args: &mut Vec<OsString>,
    fields: &entropy_core::jobs::MetadataFields,
) {
    args.extend(
        ["-map", "0", "-map_metadata", "0", "-c", "copy"]
            .iter()
            .map(OsString::from),
    );
    for (key, value) in [
        ("title", &fields.title),
        ("artist", &fields.author),
        ("comment", &fields.description),
        ("copyright", &fields.copyright),
        ("album", &fields.album),
        ("date", &fields.date),
    ] {
        if let Some(value) = value {
            args.push(OsString::from("-metadata"));
            args.push(OsString::from(format!("{key}={value}")));
        }
    }
}

// ---------------------------------------------------------------------------
// Path Resolution
// ---------------------------------------------------------------------------

/// Determine the target destination path adhering to [`OutputSpec`].
pub fn resolve_destination_path(
    input: &Path,
    output_spec: &OutputSpec,
    target_ext: Option<&str>,
) -> Result<PathBuf, EngineError> {
    let parent = match &output_spec.location {
        OutputLocation::SameDirectory => {
            input
                .parent()
                .ok_or_else(|| EngineError::InvalidOutputDestination {
                    reason: format!("input has no parent directory: {}", input.display()),
                })?
        }
        OutputLocation::Directory(dir) => dir.as_path(),
    };

    let stem = input.file_stem().and_then(|s| s.to_str()).ok_or_else(|| {
        EngineError::InvalidOutputDestination {
            reason: format!("input has no valid filename stem: {}", input.display()),
        }
    })?;

    let ext = if output_spec.naming.use_new_extension {
        target_ext.or_else(|| input.extension().and_then(|e| e.to_str()))
    } else {
        input.extension().and_then(|e| e.to_str()).or(target_ext)
    };

    let filename = match ext {
        Some(e) if !e.is_empty() => format!(
            "{}{}{}.{}",
            output_spec.naming.prefix, stem, output_spec.naming.suffix, e
        ),
        _ => format!(
            "{}{}{}",
            output_spec.naming.prefix, stem, output_spec.naming.suffix
        ),
    };

    Ok(parent.join(filename))
}

// ---------------------------------------------------------------------------
// MediaBackend
// ---------------------------------------------------------------------------

/// Execution backend for video, audio, and animated media operations.
pub struct MediaBackend {
    runner: Arc<ProcessRunner>,
}

impl MediaBackend {
    /// Create a new media backend bound to the provided [`ProcessRunner`].
    pub fn new(runner: Arc<ProcessRunner>) -> Self {
        Self { runner }
    }

    /// Create a new media backend wrapping an [`EngineBundle`].
    pub fn with_bundle(bundle: Arc<EngineBundle>) -> Self {
        Self {
            runner: Arc::new(ProcessRunner::new(bundle)),
        }
    }

    /// Access the underlying process runner.
    pub fn runner(&self) -> &ProcessRunner {
        &self.runner
    }

    /// Run FFprobe on a media file to inspect its streams and container metadata.
    pub async fn probe(
        &self,
        path: &Path,
        cancellation: &CancellationToken,
    ) -> Result<FfprobeOutput, EngineError> {
        let spec = ProcessSpec::new(
            EngineKind::Ffprobe,
            [
                OsString::from("-v"),
                OsString::from("quiet"),
                OsString::from("-protocol_whitelist"),
                OsString::from(LOCAL_MEDIA_PROTOCOLS),
                OsString::from("-print_format"),
                OsString::from("json"),
                OsString::from("-show_format"),
                OsString::from("-show_streams"),
                path.as_os_str().to_os_string(),
            ],
        );

        let output = self.runner.run(spec, cancellation.clone(), None).await?;
        if !output.status.success() {
            return Err(EngineError::ProcessFailed {
                status: output.status,
                stderr: output.stderr_string_lossy(),
            });
        }

        parse_probe_json(&output.stdout)
    }

    /// Determine target extension and expectation criteria for a given operation.
    fn determine_target_ext_and_expectation(
        &self,
        options: &OperationOptions,
        input_probe: &FfprobeOutput,
        input_path: &Path,
    ) -> (Option<&'static str>, ValidationExpectation) {
        match options {
            OperationOptions::MediaConvert(opts) => {
                let ext = format_extension(opts.format);
                let expectation = ValidationExpectation {
                    require_video: opts.format.is_video(),
                    require_audio: opts.format.is_audio()
                        || (opts.format.is_video()
                            && input_probe.has_audio()
                            && opts.format != ConvertFormat::Gif),
                    forbid_audio: opts.format == ConvertFormat::Gif,
                    expected_format: Some(opts.format),
                    min_duration_secs: input_probe.duration_seconds(),
                };
                (Some(ext), expectation)
            }
            OperationOptions::MediaCompress(_) => {
                let fmt = input_path
                    .extension()
                    .and_then(|e| e.to_str())
                    .and_then(format_from_extension)
                    .unwrap_or(ConvertFormat::Mp4);
                let ext = format_extension(fmt);
                let expectation = ValidationExpectation {
                    require_video: fmt.is_video(),
                    require_audio: fmt.is_audio() || (fmt.is_video() && input_probe.has_audio()),
                    forbid_audio: false,
                    expected_format: Some(fmt),
                    min_duration_secs: input_probe.duration_seconds(),
                };
                (Some(ext), expectation)
            }
            OperationOptions::Convert(opts) => {
                let ext = format_extension(opts.format);
                let expectation = ValidationExpectation {
                    require_video: opts.format.is_video(),
                    require_audio: opts.format.is_audio()
                        || (opts.format.is_video()
                            && input_probe.has_audio()
                            && opts.format != ConvertFormat::Gif),
                    forbid_audio: opts.format == ConvertFormat::Gif,
                    expected_format: Some(opts.format),
                    min_duration_secs: input_probe.duration_seconds(),
                };
                (Some(ext), expectation)
            }
            OperationOptions::Compress(_) => {
                let fmt = input_path
                    .extension()
                    .and_then(|e| e.to_str())
                    .and_then(format_from_extension);
                let expectation = ValidationExpectation {
                    require_video: input_probe.has_video(),
                    require_audio: input_probe.has_audio(),
                    forbid_audio: false,
                    expected_format: fmt,
                    min_duration_secs: input_probe.duration_seconds(),
                };
                (fmt.map(format_extension), expectation)
            }
            OperationOptions::Resize(_) => {
                let fmt = input_path
                    .extension()
                    .and_then(|e| e.to_str())
                    .and_then(format_from_extension);
                let expectation = ValidationExpectation {
                    require_video: true,
                    require_audio: input_probe.has_audio(),
                    forbid_audio: false,
                    expected_format: fmt,
                    min_duration_secs: input_probe.duration_seconds(),
                };
                (fmt.map(format_extension), expectation)
            }
            OperationOptions::Trim(opts) => {
                let fmt = input_path
                    .extension()
                    .and_then(|e| e.to_str())
                    .and_then(format_from_extension);
                let duration = (opts.end_ms - opts.start_ms) as f64 / 1000.0;
                let expectation = ValidationExpectation {
                    require_video: input_probe.has_video(),
                    require_audio: input_probe.has_audio(),
                    forbid_audio: false,
                    expected_format: fmt,
                    min_duration_secs: Some(duration),
                };
                (fmt.map(format_extension), expectation)
            }
            OperationOptions::ExtractAudio => {
                let audio_codec = input_probe
                    .audio_stream()
                    .and_then(|s| s.codec_name.as_deref())
                    .unwrap_or("mp3");
                let (ext, fmt) = match audio_codec {
                    "aac" => ("m4a", ConvertFormat::Aac),
                    "opus" => ("opus", ConvertFormat::Opus),
                    "vorbis" => ("ogg", ConvertFormat::Ogg),
                    "flac" => ("flac", ConvertFormat::Flac),
                    _ => ("mp3", ConvertFormat::Mp3),
                };
                let expectation = ValidationExpectation {
                    require_video: false,
                    require_audio: true,
                    forbid_audio: false,
                    expected_format: Some(fmt),
                    min_duration_secs: input_probe.duration_seconds(),
                };
                (Some(ext), expectation)
            }
            OperationOptions::RemoveAudio => {
                let fmt = input_path
                    .extension()
                    .and_then(|e| e.to_str())
                    .and_then(format_from_extension);
                let expectation = ValidationExpectation {
                    require_video: true,
                    require_audio: false,
                    forbid_audio: true,
                    expected_format: fmt,
                    min_duration_secs: input_probe.duration_seconds(),
                };
                (fmt.map(format_extension), expectation)
            }
            OperationOptions::ChangeBitrate(_) => {
                let fmt = input_path
                    .extension()
                    .and_then(|e| e.to_str())
                    .and_then(format_from_extension);
                let expectation = ValidationExpectation {
                    require_video: input_probe.has_video(),
                    require_audio: true,
                    forbid_audio: false,
                    expected_format: fmt,
                    min_duration_secs: input_probe.duration_seconds(),
                };
                (fmt.map(format_extension), expectation)
            }
            OperationOptions::RemoveMetadata | OperationOptions::EditMetadata(_) => {
                let fmt = input_path
                    .extension()
                    .and_then(|e| e.to_str())
                    .and_then(format_from_extension);
                let expectation = ValidationExpectation {
                    require_video: input_probe.has_video(),
                    require_audio: input_probe.has_audio(),
                    forbid_audio: false,
                    expected_format: fmt,
                    min_duration_secs: input_probe.duration_seconds(),
                };
                (fmt.map(format_extension), expectation)
            }
            _ => (None, ValidationExpectation::default()),
        }
    }
}

#[async_trait::async_trait]
impl Backend for MediaBackend {
    fn supports(&self, request: &JobRequest) -> bool {
        match &request.options {
            OperationOptions::MediaConvert(opts) => is_media_format(opts.format),
            OperationOptions::MediaCompress(_) => true,
            OperationOptions::Convert(opts) => {
                is_media_format(opts.format)
                    || request.inputs.iter().any(|p| has_media_extension(p))
            }
            OperationOptions::Compress(_) => request.inputs.iter().any(|p| has_media_extension(p)),
            OperationOptions::Resize(_) => request.inputs.iter().any(|p| has_media_extension(p)),
            OperationOptions::Trim(_) => true,
            OperationOptions::ExtractAudio => true,
            OperationOptions::ExtractFrames(_) => true,
            OperationOptions::RemoveAudio => true,
            OperationOptions::ChangeBitrate(_) => true,
            OperationOptions::Inspect => request.inputs.iter().any(|p| has_media_extension(p)),
            OperationOptions::RemoveMetadata | OperationOptions::EditMetadata(_) => {
                request.inputs.iter().any(|p| has_media_extension(p))
            }
            _ => false,
        }
    }

    async fn execute(&self, request: JobRequest, context: JobContext) -> JobResult {
        let start_time = Instant::now();
        let total_inputs = request.inputs.len() as u64;

        if context.is_cancelled() {
            return JobResult {
                id: request.id,
                status: JobStatus::Cancelled,
                outputs: Vec::new(),
                errors: vec![JobError::Cancelled],
                duration_ms: start_time.elapsed().as_millis() as u64,
                size_delta: None,
            };
        }

        let mut outputs: Vec<PathBuf> = Vec::new();
        let mut errors: Vec<JobError> = Vec::new();
        let mut total_input_bytes: u64 = 0;
        let mut total_output_bytes: u64 = 0;
        let mut last_progress_fraction: f64 = 0.0;

        for (idx, input_path) in request.inputs.iter().enumerate() {
            if context.is_cancelled() {
                errors.push(JobError::Cancelled);
                break;
            }

            // Verify input file exists
            let input_meta = match fs::metadata(input_path) {
                Ok(m) => m,
                Err(_) => {
                    errors.push(JobError::InputNotFound {
                        path: input_path.to_path_buf(),
                    });
                    continue;
                }
            };
            total_input_bytes += input_meta.len();

            // 1. Probe input first using FFprobe JSON
            let input_probe = match self.probe(input_path, &context.cancellation).await {
                Ok(p) => p,
                Err(e) => {
                    errors.push(e.into());
                    continue;
                }
            };

            // Re-encoding lossy audio that is already at a typical bitrate only
            // stacks generation loss for a few percent; keep the original.
            if matches!(request.options, OperationOptions::MediaCompress(_))
                && is_modest_lossy_audio(input_path, &input_probe)
            {
                errors.push(JobError::AlreadyCompact {
                    path: input_path.clone(),
                });
                continue;
            }
            if let Err(error) = check_video_compression(input_path, &input_probe, &request.options)
            {
                errors.push(error);
                continue;
            }

            // 2. Inspect special operation branch
            if matches!(request.options, OperationOptions::Inspect) {
                let dest_path =
                    match resolve_destination_path(input_path, &request.output, Some("json")) {
                        Ok(p) => p,
                        Err(e) => {
                            errors.push(e.into());
                            continue;
                        }
                    };

                let mut tx = match OutputTransaction::new_with_source(
                    &dest_path,
                    input_path,
                    request.output.collision,
                ) {
                    Ok(t) => t,
                    Err(e) => {
                        errors.push(e.into());
                        continue;
                    }
                };

                let pretty_json = match serde_json::to_vec_pretty(&input_probe) {
                    Ok(j) => j,
                    Err(e) => {
                        errors.push(JobError::EngineFailed {
                            message: format!("failed to serialize probe json: {e}"),
                        });
                        continue;
                    }
                };

                if let Err(e) = fs::write(tx.staging_path(), &pretty_json) {
                    errors.push(EngineError::Io(e).into());
                    continue;
                }

                match tx.commit(&NonEmptyValidator) {
                    Ok(published) => {
                        outputs.push(published);
                        let fraction = ((idx + 1) as f64 / total_inputs as f64).clamp(0.0, 1.0);
                        last_progress_fraction = last_progress_fraction.max(fraction);
                        context.send_progress(JobProgress {
                            completed_items: (idx + 1) as u64,
                            total_items: total_inputs,
                            fraction: last_progress_fraction,
                            current_item: input_path
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned()),
                        });
                    }
                    Err(e) => {
                        errors.push(e.into());
                    }
                }
                continue;
            }

            // 3. ExtractFrames special handling (multi-file output staging)
            if let OperationOptions::ExtractFrames(frame_opts) = &request.options {
                if !input_probe.has_video() {
                    errors.push(JobError::UnsupportedOperation {
                        operation: OperationId::ExtractFrames,
                        path: input_path.to_path_buf(),
                    });
                    continue;
                }

                let parent_dir = match &request.output.location {
                    OutputLocation::SameDirectory => input_path.parent().unwrap_or(Path::new(".")),
                    OutputLocation::Directory(d) => d.as_path(),
                };

                let stage_dir =
                    parent_dir.join(format!(".entropy-stage-frames-{}", uuid::Uuid::new_v4()));
                if let Err(e) = fs::create_dir_all(&stage_dir) {
                    errors.push(EngineError::Io(e).into());
                    continue;
                }

                let frame_ext = format_extension(frame_opts.format);
                let stem = input_path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("frame");
                let pattern = stage_dir.join(format!(
                    "{}{}{}_%04d.{}",
                    request.output.naming.prefix, stem, request.output.naming.suffix, frame_ext
                ));

                let arg_ctx = FfmpegArgContext {
                    input_path,
                    staging_path: &pattern,
                    options: &request.options,
                    input_probe: &input_probe,
                    target_format: Some(frame_opts.format),
                };

                let ffmpeg_args = match build_ffmpeg_args(&arg_ctx) {
                    Ok(a) => a,
                    Err(e) => {
                        let _ = fs::remove_dir_all(&stage_dir);
                        errors.push(e);
                        continue;
                    }
                };

                // Count and per-file rlimit jointly cap all bytes during production.
                let frame_cap = frame_limit(frame_opts);
                let per_frame_bytes = MAX_EXTRACTED_BYTES / u64::from(frame_cap);
                let spec = ProcessSpec::new(EngineKind::Ffmpeg, ffmpeg_args)
                    .output_file_limit(per_frame_bytes);
                let run_result = self
                    .runner
                    .run(spec, context.cancellation.clone(), None)
                    .await;

                match run_result {
                    Ok(output) if output.status.success() => {}
                    Ok(output) => {
                        let _ = fs::remove_dir_all(&stage_dir);
                        errors.push(
                            EngineError::ProcessFailed {
                                status: output.status,
                                stderr: output.stderr_string_lossy(),
                            }
                            .into(),
                        );
                        continue;
                    }
                    Err(error) => {
                        let _ = fs::remove_dir_all(&stage_dir);
                        errors.push(error.into());
                        continue;
                    }
                }

                // Recheck the bounded result set before publishing any frame.
                let extracted = (|| -> Result<Vec<PathBuf>, EngineError> {
                    let mut paths = Vec::new();
                    let mut total_bytes = 0u64;
                    for entry in fs::read_dir(&stage_dir)? {
                        let path = entry?.path();
                        let metadata = fs::symlink_metadata(&path)?;
                        total_bytes = total_bytes.checked_add(metadata.len()).ok_or_else(|| {
                            EngineError::ValidationFailed {
                                message: "extracted frame byte count overflow".to_string(),
                            }
                        })?;
                        if !metadata.is_file()
                            || metadata.len() == 0
                            || metadata.len() > per_frame_bytes
                            || total_bytes > MAX_EXTRACTED_BYTES
                            || paths.len() >= frame_cap as usize
                        {
                            return Err(EngineError::ValidationFailed {
                                message: "extracted frames exceed the operation quota or contain invalid files".to_string(),
                            });
                        }
                        paths.push(path);
                    }
                    Ok(paths)
                })();
                let mut extracted_paths = match extracted {
                    Ok(paths) => paths,
                    Err(error) => {
                        let _ = fs::remove_dir_all(&stage_dir);
                        errors.push(error.into());
                        continue;
                    }
                };
                extracted_paths.sort();

                if extracted_paths.is_empty() {
                    let _ = fs::remove_dir_all(&stage_dir);
                    errors.push(JobError::ValidationFailed {
                        message: "no frames were extracted from video".to_string(),
                    });
                    continue;
                }

                for frame_path in &extracted_paths {
                    if context.is_cancelled() {
                        errors.push(JobError::Cancelled);
                        break;
                    }
                    let file_name = frame_path.file_name().unwrap();
                    let final_dest = parent_dir.join(file_name);
                    let mut tx = match OutputTransaction::new_with_source(
                        &final_dest,
                        input_path,
                        request.output.collision,
                    ) {
                        Ok(t) => t,
                        Err(e) => {
                            errors.push(e.into());
                            continue;
                        }
                    };

                    // Move frame from stage_dir to tx.staging_path()
                    if let Err(e) = fs::rename(frame_path, tx.staging_path()) {
                        errors.push(EngineError::Io(e).into());
                        continue;
                    }

                    if context.is_cancelled() {
                        errors.push(JobError::Cancelled);
                        break;
                    }
                    match tx.commit(&NonEmptyValidator) {
                        Ok(published) => {
                            if let Ok(m) = fs::metadata(&published) {
                                total_output_bytes += m.len();
                            }
                            outputs.push(published);
                        }
                        Err(e) => {
                            errors.push(e.into());
                        }
                    }
                }

                let _ = fs::remove_dir_all(&stage_dir);
                let fraction = ((idx + 1) as f64 / total_inputs as f64).clamp(0.0, 1.0);
                last_progress_fraction = last_progress_fraction.max(fraction);
                context.send_progress(JobProgress {
                    completed_items: (idx + 1) as u64,
                    total_items: total_inputs,
                    fraction: last_progress_fraction,
                    current_item: input_path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned()),
                });
                continue;
            }

            // 4. Standard single-output operations
            let (target_ext, expectation) = self.determine_target_ext_and_expectation(
                &request.options,
                &input_probe,
                input_path,
            );

            let dest_path = match resolve_destination_path(input_path, &request.output, target_ext)
            {
                Ok(p) => p,
                Err(e) => {
                    errors.push(e.into());
                    continue;
                }
            };

            let mut tx = match OutputTransaction::new_with_source(
                &dest_path,
                input_path,
                request.output.collision,
            ) {
                Ok(t) => t,
                Err(e) => {
                    errors.push(e.into());
                    continue;
                }
            };

            let target_format = target_ext.and_then(format_from_extension);
            let arg_ctx = FfmpegArgContext {
                input_path,
                staging_path: tx.staging_path(),
                options: &request.options,
                input_probe: &input_probe,
                target_format,
            };

            let ffmpeg_args = match build_ffmpeg_args(&arg_ctx) {
                Ok(a) => a,
                Err(e) => {
                    errors.push(e);
                    continue;
                }
            };

            let spec = ProcessSpec::new(EngineKind::Ffmpeg, ffmpeg_args);

            // Channel bridge to guarantee monotonic non-decreasing overall progress
            let (progress_tx, mut progress_rx) = tokio::sync::mpsc::channel::<JobProgress>(64);
            let context_progress = context.progress.clone();
            let file_name_str = input_path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned());

            let progress_bridge = tokio::spawn(async move {
                let mut local_max = 0.0;
                while let Some(prog) = progress_rx.recv().await {
                    let overall =
                        ((idx as f64 + prog.fraction) / total_inputs as f64).clamp(0.0, 1.0);
                    if overall >= local_max {
                        local_max = overall;
                        let _ = context_progress.try_send(JobProgress {
                            completed_items: idx as u64,
                            total_items: total_inputs,
                            fraction: overall,
                            current_item: file_name_str.clone(),
                        });
                    }
                }
            });

            let run_result = self
                .runner
                .run(spec, context.cancellation.clone(), Some(progress_tx))
                .await;

            let _ = progress_bridge.await;

            match run_result {
                Ok(output) if output.status.success() => {}
                Ok(output) => {
                    errors.push(
                        EngineError::ProcessFailed {
                            status: output.status,
                            stderr: output.stderr_string_lossy(),
                        }
                        .into(),
                    );
                    continue;
                }
                Err(error) => {
                    errors.push(error.into());
                    continue;
                }
            }

            // 5. Staged output validation: non-empty, streams, container, duration
            let staging_meta = match fs::symlink_metadata(tx.staging_path()) {
                Ok(m) => m,
                Err(e) => {
                    errors.push(EngineError::Io(e).into());
                    continue;
                }
            };

            if !staging_meta.file_type().is_file() || staging_meta.len() == 0 {
                errors.push(JobError::ValidationFailed {
                    message: format!(
                        "staging output is empty or not a regular file: {}",
                        tx.staging_path().display()
                    ),
                });
                continue;
            }

            let staged_probe = match self.probe(tx.staging_path(), &context.cancellation).await {
                Ok(p) => p,
                Err(e) => {
                    errors.push(e.into());
                    continue;
                }
            };

            if let Err(e) = validate_probe(&staged_probe, &expectation) {
                errors.push(e.into());
                continue;
            }
            if let Err(error) = validate_output_semantics(
                &input_probe,
                &staged_probe,
                &request.options,
                target_format,
            ) {
                errors.push(error.into());
                continue;
            }
            if context.is_cancelled() {
                errors.push(JobError::Cancelled);
                break;
            }

            // 6. Commit transaction with no-clobber and collision handling.
            // Compression must actually shrink the file.
            let shrinks = matches!(
                request.options,
                OperationOptions::Compress(_) | OperationOptions::MediaCompress(_)
            );
            let committed = if shrinks {
                tx.commit(&crate::output::ShrinkValidator {
                    inner: &NonEmptyValidator,
                    source: input_path,
                })
            } else {
                tx.commit(&NonEmptyValidator)
            };
            match committed {
                Ok(published) => {
                    if let Ok(m) = fs::metadata(&published) {
                        total_output_bytes += m.len();
                    }
                    outputs.push(published);
                    let fraction = ((idx + 1) as f64 / total_inputs as f64).clamp(0.0, 1.0);
                    last_progress_fraction = last_progress_fraction.max(fraction);
                    context.send_progress(JobProgress {
                        completed_items: (idx + 1) as u64,
                        total_items: total_inputs,
                        fraction: last_progress_fraction,
                        current_item: input_path
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned()),
                    });
                }
                Err(e) => {
                    errors.push(e.into());
                }
            }
        }

        let elapsed = start_time.elapsed().as_millis() as u64;

        if context.is_cancelled() {
            JobResult {
                id: request.id,
                status: JobStatus::Cancelled,
                outputs,
                errors: if errors.is_empty() {
                    vec![JobError::Cancelled]
                } else {
                    errors
                },
                duration_ms: elapsed,
                size_delta: None,
            }
        } else if outputs.is_empty() && !errors.is_empty() {
            JobResult {
                id: request.id,
                status: JobStatus::Failed,
                outputs: Vec::new(),
                errors,
                duration_ms: elapsed,
                size_delta: None,
            }
        } else {
            let size_delta = if matches!(request.options, OperationOptions::Inspect) {
                None
            } else {
                Some(total_output_bytes as i64 - total_input_bytes as i64)
            };

            JobResult {
                id: request.id,
                status: JobStatus::Completed,
                outputs,
                errors,
                duration_ms: elapsed,
                size_delta,
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Unit Tests (no host tools required)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use entropy_core::jobs::{
        CollisionPolicy, CompressOptions, MediaCompressOptions, MediaConvertOptions, OutputNaming,
    };

    #[test]
    fn video_compression_keeps_the_codec_depth_and_hdr_signaling() {
        let probe = parse_probe_json(
            br#"{"streams":[
                {"index":0,"codec_type":"video","codec_name":"mjpeg","width":4500,"height":4500,
                 "disposition":{"attached_pic":1}},
                {"index":1,"codec_type":"video","codec_name":"hevc","width":3840,"height":2160,
                 "pix_fmt":"yuv420p10le","color_primaries":"bt2020",
                 "color_transfer":"arib-std-b67","color_space":"bt2020nc","color_range":"tv"}
            ]}"#,
        )
        .unwrap();
        let options = OperationOptions::MediaCompress(MediaCompressOptions {
            preset: MediaPreset::HighQuality,
            custom: None,
        });
        let ctx = FfmpegArgContext {
            input_path: Path::new("phone.mov"),
            staging_path: Path::new("stage.mov"),
            options: &options,
            input_probe: &probe,
            target_format: Some(ConvertFormat::Mov),
        };
        let args = build_ffmpeg_args(&ctx).unwrap();
        for (flag, value) in [
            ("-map", "0:1"),
            ("-c:v", "libx265"),
            ("-pix_fmt", "yuv420p10le"),
            ("-tag:v", "hvc1"),
            ("-color_primaries", "bt2020"),
            ("-color_trc", "arib-std-b67"),
            ("-colorspace", "bt2020nc"),
            ("-color_range", "tv"),
            ("-crf", "26"),
        ] {
            assert!(
                args.windows(2).any(|pair| pair == [flag, value]),
                "{args:?}"
            );
        }
        assert!(!args.iter().any(|arg| arg == "-vf"));

        let convert = OperationOptions::MediaConvert(MediaConvertOptions {
            format: ConvertFormat::Mov,
            preset: MediaPreset::HighQuality,
            custom: None,
        });
        let args = build_ffmpeg_args(&FfmpegArgContext {
            options: &convert,
            ..ctx
        })
        .unwrap();
        assert!(args.windows(2).any(|pair| pair == ["-c:v", "libx264"]));
        assert!(args.windows(2).any(|pair| pair == ["-pix_fmt", "yuv420p"]));
        assert!(args.windows(2).any(|pair| pair == ["-crf", "18"]));
    }

    #[test]
    fn generic_video_compression_keeps_avc_in_either_bit_depth() {
        let options = OperationOptions::Compress(CompressOptions {
            mode: CompressionMode::Lossy { quality: 90 },
        });
        for pixel_format in ["yuv420p", "yuv420p10le"] {
            let mut probe = make_test_probe(true, false, "mp4", Some(1.0));
            probe.streams[0].pix_fmt = Some(pixel_format.into());
            let args = build_ffmpeg_args(&FfmpegArgContext {
                input_path: Path::new("camera.mp4"),
                staging_path: Path::new("stage.mp4"),
                options: &options,
                input_probe: &probe,
                target_format: Some(ConvertFormat::Mp4),
            })
            .unwrap();
            assert!(args.windows(2).any(|pair| pair == ["-c:v", "libx264"]));
            assert!(
                args.windows(2)
                    .any(|pair| pair == ["-pix_fmt", pixel_format])
            );
            assert!(args.windows(2).any(|pair| pair == ["-crf", "21"]));
        }
    }

    #[test]
    fn video_compression_preflight_skips_only_compact_source_rates() {
        let path = Path::new("camera.mp4");
        let mut probe = make_test_probe(true, false, "mp4", Some(1.0));
        probe.streams[0].avg_frame_rate = Some("30000/1001".into());
        let media = |preset| {
            OperationOptions::MediaCompress(MediaCompressOptions {
                preset,
                custom: None,
            })
        };
        let light = media(MediaPreset::HighQuality);
        let generic = OperationOptions::Compress(CompressOptions {
            mode: CompressionMode::Lossy { quality: 90 },
        });
        // 0.064 bpp: too compact for AVC Light, but not AVC Balanced or HEVC Light.
        probe.streams[0].bit_rate = Some("4000000".into());
        for options in [&light, &generic] {
            assert!(matches!(
                check_video_compression(path, &probe, options),
                Err(JobError::AlreadyCompact { path: skipped }) if skipped == path
            ));
        }
        assert!(check_video_compression(path, &probe, &media(MediaPreset::Balanced)).is_ok());
        probe.streams[0].codec_name = Some("hevc".into());
        assert!(check_video_compression(path, &probe, &light).is_ok());

        probe.streams[0].codec_name = Some("h264".into());
        probe.streams[0].bit_rate = Some("13000000".into()); // Camera footage, 0.209 bpp.
        assert!(check_video_compression(path, &probe, &light).is_ok());
        probe.streams[0].bit_rate = None; // Unknown; encode and let ShrinkValidator decide.
        assert!(check_video_compression(path, &probe, &light).is_ok());
    }

    fn make_test_probe(
        has_v: bool,
        has_a: bool,
        container: &str,
        duration_sec: Option<f64>,
    ) -> FfprobeOutput {
        let mut streams = Vec::new();
        if has_v {
            streams.push(StreamInfo {
                index: 0,
                codec_name: Some("h264".to_string()),
                codec_type: Some("video".to_string()),
                width: Some(1920),
                height: Some(1080),
                duration: duration_sec.map(|d| d.to_string()),
                ..Default::default()
            });
        }
        if has_a {
            streams.push(StreamInfo {
                index: if has_v { 1 } else { 0 },
                codec_name: Some("aac".to_string()),
                codec_type: Some("audio".to_string()),
                duration: duration_sec.map(|d| d.to_string()),
                channels: Some(2),
                sample_rate: Some("48000".to_string()),
                ..Default::default()
            });
        }

        let format = Some(FormatInfo {
            format_name: Some(container.to_string()),
            duration: duration_sec.map(|d| d.to_string()),
            ..Default::default()
        });

        FfprobeOutput { streams, format }
    }

    #[test]
    fn test_parse_probe_json() {
        let json_data = br#"{
            "streams": [
                {
                    "index": 0,
                    "codec_name": "h264",
                    "codec_type": "video",
                    "width": 1280,
                    "height": 720,
                    "duration": "10.500"
                },
                {
                    "index": 1,
                    "codec_name": "aac",
                    "codec_type": "audio",
                    "duration": "10.500"
                }
            ],
            "format": {
                "format_name": "mov,mp4,m4a,3gp,3g2,mj2",
                "duration": "10.500"
            }
        }"#;

        let probe = parse_probe_json(json_data).expect("valid probe json");
        assert!(probe.has_video());
        assert!(probe.has_audio());
        assert_eq!(probe.duration_seconds(), Some(10.5));
        assert_eq!(probe.container_format(), Some("mov,mp4,m4a,3gp,3g2,mj2"));
    }

    #[test]
    fn test_validate_probe_stream_expectations() {
        let probe_av = make_test_probe(true, true, "mp4", Some(5.0));
        let probe_v_only = make_test_probe(true, false, "mp4", Some(5.0));
        let probe_a_only = make_test_probe(false, true, "mp3", Some(5.0));

        // Expect both video and audio
        let exp_av = ValidationExpectation {
            require_video: true,
            require_audio: true,
            ..Default::default()
        };
        assert!(validate_probe(&probe_av, &exp_av).is_ok());
        assert!(validate_probe(&probe_v_only, &exp_av).is_err());
        assert!(validate_probe(&probe_a_only, &exp_av).is_err());

        // Forbid audio (e.g. RemoveAudio or GIF)
        let exp_no_audio = ValidationExpectation {
            require_video: true,
            forbid_audio: true,
            ..Default::default()
        };
        assert!(validate_probe(&probe_v_only, &exp_no_audio).is_ok());
        assert!(validate_probe(&probe_av, &exp_no_audio).is_err());

        // Duration minimum requirement
        let exp_duration = ValidationExpectation {
            min_duration_secs: Some(4.0),
            ..Default::default()
        };
        assert!(validate_probe(&probe_av, &exp_duration).is_ok());

        let exp_duration_fail = ValidationExpectation {
            min_duration_secs: Some(10.0),
            ..Default::default()
        };
        assert!(validate_probe(&probe_av, &exp_duration_fail).is_err());
    }

    #[test]
    fn test_matches_container_formats() {
        assert!(matches_container(
            "mov,mp4,m4a,3gp,3g2,mj2",
            ConvertFormat::Mp4
        ));
        assert!(matches_container("matroska,webm", ConvertFormat::Mkv));
        assert!(matches_container("matroska,webm", ConvertFormat::Webm));
        assert!(matches_container("mp3", ConvertFormat::Mp3));
        assert!(matches_container("wav", ConvertFormat::Wav));
        assert!(matches_container("flac", ConvertFormat::Flac));
        assert!(matches_container("ogg", ConvertFormat::Ogg));
        assert!(matches_container("opus", ConvertFormat::Opus));
        assert!(matches_container("ipod", ConvertFormat::Aac));
        assert!(matches_container("aiff", ConvertFormat::Aiff));
        assert!(matches_container("asf", ConvertFormat::Wma));
        assert!(matches_container(
            "mov,mp4,m4a,3gp,3g2,mj2",
            ConvertFormat::Mov
        ));
        assert!(matches_container("avi", ConvertFormat::Avi));
        assert!(matches_container("asf", ConvertFormat::Wmv));
        assert!(matches_container("gif", ConvertFormat::Gif));
    }

    #[test]
    fn test_build_ffmpeg_args_avi_and_wmv() {
        let input = Path::new("/test/video.mp4");
        let stage_avi = Path::new("/test/.stage.avi");
        let stage_wmv = Path::new("/test/.stage.wmv");
        let probe = make_test_probe(true, true, "mp4", Some(10.0));

        let ctx_avi = FfmpegArgContext {
            input_path: input,
            staging_path: stage_avi,
            options: &OperationOptions::MediaConvert(MediaConvertOptions {
                format: ConvertFormat::Avi,
                preset: MediaPreset::Balanced,
                custom: None,
            }),
            input_probe: &probe,
            target_format: Some(ConvertFormat::Avi),
        };
        let args_avi = build_ffmpeg_args(&ctx_avi).expect("avi args build ok");
        assert!(args_avi.contains(&OsString::from("mpeg4")));
        assert!(args_avi.contains(&OsString::from("libmp3lame")));

        let ctx_wmv = FfmpegArgContext {
            input_path: input,
            staging_path: stage_wmv,
            options: &OperationOptions::MediaConvert(MediaConvertOptions {
                format: ConvertFormat::Wmv,
                preset: MediaPreset::Balanced,
                custom: None,
            }),
            input_probe: &probe,
            target_format: Some(ConvertFormat::Wmv),
        };
        let args_wmv = build_ffmpeg_args(&ctx_wmv).expect("wmv args build ok");
        assert!(args_wmv.contains(&OsString::from("wmv2")));
        assert!(args_wmv.contains(&OsString::from("wmav2")));
    }

    #[test]
    fn test_build_ffmpeg_args_mp4_presets() {
        let input = Path::new("/test/video.mkv");
        let stage = Path::new("/test/.stage.mp4");
        let probe = make_test_probe(true, true, "matroska", Some(12.0));

        let presets = [
            (MediaPreset::HighQuality, "crf", "18"),
            (MediaPreset::Balanced, "crf", "23"),
            (MediaPreset::SmallFile, "crf", "28"),
            (MediaPreset::WebOptimized, "crf", "24"),
        ];

        for (preset, flag, val) in presets {
            let opts = OperationOptions::MediaConvert(MediaConvertOptions {
                format: ConvertFormat::Mp4,
                preset,
                custom: None,
            });

            let ctx = FfmpegArgContext {
                input_path: input,
                staging_path: stage,
                options: &opts,
                input_probe: &probe,
                target_format: Some(ConvertFormat::Mp4),
            };

            let args = build_ffmpeg_args(&ctx).expect("args build ok");
            assert_eq!(args[0], "-nostdin");
            assert_eq!(args[1], "-y");
            assert_eq!(args[2], "-protocol_whitelist");
            assert_eq!(args[3], LOCAL_MEDIA_PROTOCOLS);
            assert_eq!(args[4], "-i");
            assert_eq!(args[5], input.as_os_str());
            assert!(args.contains(&OsString::from("-c:v")));
            assert!(args.contains(&OsString::from("libx264")));
            assert!(args.contains(&OsString::from(format!("-{}", flag))));
            assert!(args.contains(&OsString::from(val)));
            assert!(args.contains(&OsString::from("-progress")));
            assert_eq!(args.last().unwrap(), stage.as_os_str());
        }
    }

    #[test]
    fn test_build_ffmpeg_args_webm_presets() {
        let input = Path::new("/test/video.mp4");
        let stage = Path::new("/test/.stage.webm");
        let probe = make_test_probe(true, true, "mp4", Some(10.0));

        let opts = OperationOptions::MediaConvert(MediaConvertOptions {
            format: ConvertFormat::Webm,
            preset: MediaPreset::Balanced,
            custom: None,
        });

        let ctx = FfmpegArgContext {
            input_path: input,
            staging_path: stage,
            options: &opts,
            input_probe: &probe,
            target_format: Some(ConvertFormat::Webm),
        };

        let args = build_ffmpeg_args(&ctx).expect("webm args build ok");
        assert!(args.contains(&OsString::from("libvpx-vp9")));
        assert!(args.contains(&OsString::from("libopus")));
        assert!(args.contains(&OsString::from("32")));
    }

    #[test]
    fn test_build_ffmpeg_args_gif() {
        let input = Path::new("/test/video.mp4");
        let stage = Path::new("/test/.stage.gif");
        let probe = make_test_probe(true, true, "mp4", Some(5.0));

        let opts = OperationOptions::MediaConvert(MediaConvertOptions {
            format: ConvertFormat::Gif,
            preset: MediaPreset::Balanced,
            custom: None,
        });

        let ctx = FfmpegArgContext {
            input_path: input,
            staging_path: stage,
            options: &opts,
            input_probe: &probe,
            target_format: Some(ConvertFormat::Gif),
        };

        let args = build_ffmpeg_args(&ctx).expect("gif args build ok");
        assert!(args.contains(&OsString::from("-an")));
        assert!(args.contains(&OsString::from("-vf")));
    }

    #[test]
    fn test_build_ffmpeg_args_audio_formats() {
        let input = Path::new("/test/audio.wav");
        let stage = Path::new("/test/.stage.mp3");
        let probe = make_test_probe(false, true, "wav", Some(60.0));

        let formats = [
            (ConvertFormat::Mp3, "libmp3lame"),
            (ConvertFormat::Flac, "flac"),
            (ConvertFormat::Wav, "pcm_s16le"),
            (ConvertFormat::Ogg, "libvorbis"),
            (ConvertFormat::Opus, "libopus"),
            (ConvertFormat::Aac, "aac"),
            (ConvertFormat::Aiff, "pcm_s16be"),
            (ConvertFormat::Wma, "wmav2"),
        ];
        for (fmt, codec) in formats {
            let opts = OperationOptions::MediaConvert(MediaConvertOptions {
                format: fmt,
                preset: MediaPreset::Balanced,
                custom: None,
            });

            let ctx = FfmpegArgContext {
                input_path: input,
                staging_path: stage,
                options: &opts,
                input_probe: &probe,
                target_format: Some(fmt),
            };

            let args = build_ffmpeg_args(&ctx).expect("audio args build ok");
            assert!(args.contains(&OsString::from("-vn")));
            assert!(args.contains(&OsString::from(codec)));
        }
    }

    #[test]
    fn pcm_targets_preserve_lossless_source_precision() {
        let audio = |codec: &str, fmt: &str, raw: Option<&str>, bits: Option<u32>| FfprobeOutput {
            streams: vec![StreamInfo {
                codec_name: Some(codec.into()),
                codec_type: Some("audio".into()),
                sample_fmt: Some(fmt.into()),
                bits_per_raw_sample: raw.map(Into::into),
                bits_per_sample: bits,
                ..Default::default()
            }],
            format: None,
        };
        let cases = [
            (
                audio("pcm_s24le", "s32", None, Some(24)),
                "pcm_s24le",
                "pcm_s24be",
            ),
            (
                audio("flac", "s32", Some("24"), Some(0)),
                "pcm_s24le",
                "pcm_s24be",
            ),
            (
                audio("pcm_s32le", "s32", None, Some(32)),
                "pcm_s32le",
                "pcm_s32be",
            ),
            (
                audio("pcm_f32le", "flt", None, Some(32)),
                "pcm_f32le",
                "pcm_f32be",
            ),
            (
                audio("pcm_s16le", "s16", None, Some(16)),
                "pcm_s16le",
                "pcm_s16be",
            ),
            (
                audio("aac", "fltp", None, Some(0)),
                "pcm_s16le",
                "pcm_s16be",
            ),
        ];
        for (probe, wav, aiff) in cases {
            assert_eq!(pcm_codec(&probe, false), wav);
            assert_eq!(pcm_codec(&probe, true), aiff);
        }
    }

    #[test]
    fn test_unsupported_audio_to_video_conversion() {
        let input = Path::new("/test/audio.mp3");
        let stage = Path::new("/test/.stage.mp4");
        let probe = make_test_probe(false, true, "mp3", Some(30.0));

        let opts = OperationOptions::MediaConvert(MediaConvertOptions {
            format: ConvertFormat::Mp4,
            preset: MediaPreset::Balanced,
            custom: None,
        });

        let ctx = FfmpegArgContext {
            input_path: input,
            staging_path: stage,
            options: &opts,
            input_probe: &probe,
            target_format: Some(ConvertFormat::Mp4),
        };

        let err = build_ffmpeg_args(&ctx).expect_err("should reject audio to video");
        assert!(matches!(err, JobError::InvalidRequest { .. }));
    }

    #[test]
    fn test_build_ffmpeg_args_resize() {
        let input = Path::new("/test/video.mp4");
        let stage = Path::new("/test/.stage.mp4");
        let probe = make_test_probe(true, true, "mp4", Some(10.0));

        let opts = OperationOptions::Resize(ResizeOptions {
            width: Some(1280),
            height: Some(720),
            maintain_aspect: true,
        });

        let ctx = FfmpegArgContext {
            input_path: input,
            staging_path: stage,
            options: &opts,
            input_probe: &probe,
            target_format: Some(ConvertFormat::Mp4),
        };

        let args = build_ffmpeg_args(&ctx).expect("resize args build ok");
        assert!(args.contains(&OsString::from("-vf")));
        let vf_idx = args.iter().position(|a| a == "-vf").unwrap();
        let filter_val = args[vf_idx + 1].to_str().unwrap();
        assert!(filter_val.contains("scale=1280:720"));
    }

    #[test]
    fn test_build_ffmpeg_args_trim() {
        let input = Path::new("/test/video.mp4");
        let stage = Path::new("/test/.stage.mp4");
        let probe = make_test_probe(true, true, "mp4", Some(30.0));

        let opts = OperationOptions::Trim(TrimOptions {
            start_ms: 5000,
            end_ms: 15000,
        });

        let ctx = FfmpegArgContext {
            input_path: input,
            staging_path: stage,
            options: &opts,
            input_probe: &probe,
            target_format: Some(ConvertFormat::Mp4),
        };

        let args = build_ffmpeg_args(&ctx).expect("trim args build ok");
        assert!(args.contains(&OsString::from("-ss")));
        assert!(args.contains(&OsString::from("5.000")));
        assert!(args.contains(&OsString::from("-to")));
        assert!(args.contains(&OsString::from("15.000")));
    }

    #[test]
    fn test_trim_invalid_timestamps() {
        let input = Path::new("/test/video.mp4");
        let stage = Path::new("/test/.stage.mp4");
        let probe = make_test_probe(true, true, "mp4", Some(30.0));

        let opts = OperationOptions::Trim(TrimOptions {
            start_ms: 15000,
            end_ms: 5000, // start >= end
        });

        let ctx = FfmpegArgContext {
            input_path: input,
            staging_path: stage,
            options: &opts,
            input_probe: &probe,
            target_format: Some(ConvertFormat::Mp4),
        };

        assert!(build_ffmpeg_args(&ctx).is_err());
    }

    #[test]
    fn test_build_ffmpeg_args_remove_audio() {
        let input = Path::new("/test/video.mp4");
        let stage = Path::new("/test/.stage.mp4");
        let probe = make_test_probe(true, true, "mp4", Some(10.0));

        let opts = OperationOptions::RemoveAudio;
        let ctx = FfmpegArgContext {
            input_path: input,
            staging_path: stage,
            options: &opts,
            input_probe: &probe,
            target_format: Some(ConvertFormat::Mp4),
        };

        let args = build_ffmpeg_args(&ctx).expect("remove audio ok");
        assert!(args.contains(&OsString::from("-an")));
        assert!(args.contains(&OsString::from("copy")));
    }

    #[test]
    fn test_build_ffmpeg_args_change_bitrate() {
        let input = Path::new("/test/audio.mp3");
        let stage = Path::new("/test/.stage.mp3");
        let probe = make_test_probe(false, true, "mp3", Some(10.0));

        let opts = OperationOptions::ChangeBitrate(ChangeBitrateOptions { bitrate_kbps: 256 });

        let ctx = FfmpegArgContext {
            input_path: input,
            staging_path: stage,
            options: &opts,
            input_probe: &probe,
            target_format: Some(ConvertFormat::Mp3),
        };

        let args = build_ffmpeg_args(&ctx).expect("change bitrate ok");
        assert!(args.contains(&OsString::from("-b:a")));
        assert!(args.contains(&OsString::from("256k")));
    }

    #[test]
    fn test_build_ffmpeg_args_remove_metadata() {
        let input = Path::new("/test/video.mp4");
        let stage = Path::new("/test/.stage.mp4");
        let probe = make_test_probe(true, true, "mp4", Some(10.0));

        let opts = OperationOptions::RemoveMetadata;
        let ctx = FfmpegArgContext {
            input_path: input,
            staging_path: stage,
            options: &opts,
            input_probe: &probe,
            target_format: Some(ConvertFormat::Mp4),
        };

        let args = build_ffmpeg_args(&ctx).expect("remove metadata ok");
        assert!(args.contains(&OsString::from("-map_metadata")));
        assert!(args.contains(&OsString::from("-1")));
        assert!(args.contains(&OsString::from("+bitexact")));
    }

    #[test]
    fn test_resolve_destination_path() {
        let input = Path::new("/dir/source.mp4");
        let spec = OutputSpec {
            location: OutputLocation::SameDirectory,
            collision: CollisionPolicy::Fail,
            naming: OutputNaming {
                prefix: "pre_".to_string(),
                suffix: "_post".to_string(),
                use_new_extension: true,
            },
        };

        let dest = resolve_destination_path(input, &spec, Some("webm")).unwrap();
        assert_eq!(dest, PathBuf::from("/dir/pre_source_post.webm"));

        let spec_keep_ext = OutputSpec {
            location: OutputLocation::Directory(PathBuf::from("/out")),
            collision: CollisionPolicy::AutoRename,
            naming: OutputNaming {
                prefix: "".to_string(),
                suffix: "_small".to_string(),
                use_new_extension: false,
            },
        };
        let dest2 = resolve_destination_path(input, &spec_keep_ext, Some("mkv")).unwrap();
        assert_eq!(dest2, PathBuf::from("/out/source_small.mp4"));
    }

    #[test]
    fn test_extract_audio_args() {
        let input = Path::new("/test/video.mp4");
        let stage = Path::new("/test/.stage.m4a");
        let probe_with_aac = make_test_probe(true, true, "mp4", Some(10.0));

        let opts = OperationOptions::ExtractAudio;
        let ctx = FfmpegArgContext {
            input_path: input,
            staging_path: stage,
            options: &opts,
            input_probe: &probe_with_aac,
            target_format: Some(ConvertFormat::Aac),
        };

        let args = build_ffmpeg_args(&ctx).expect("extract audio ok");
        assert!(args.contains(&OsString::from("-vn")));
        assert!(args.contains(&OsString::from("copy")));

        // Fails when no audio in video
        let probe_no_audio = make_test_probe(true, false, "mp4", Some(10.0));
        let ctx_no_audio = FfmpegArgContext {
            input_path: input,
            staging_path: stage,
            options: &opts,
            input_probe: &probe_no_audio,
            target_format: Some(ConvertFormat::Aac),
        };
        assert!(build_ffmpeg_args(&ctx_no_audio).is_err());
    }

    #[test]
    fn extract_frames_rejects_audio_only_input() {
        let input = Path::new("/test/audio.mp3");
        let stage = Path::new("/test/stage_%04d.png");

        let opts = OperationOptions::ExtractFrames(ExtractFramesOptions {
            interval_ms: 500, // 2 fps
            max_frames: 20,
            format: ConvertFormat::Png,
        });

        let probe_audio_only = make_test_probe(false, true, "mp3", Some(10.0));
        let ctx_audio = FfmpegArgContext {
            input_path: input,
            staging_path: stage,
            options: &opts,
            input_probe: &probe_audio_only,
            target_format: Some(ConvertFormat::Png),
        };
        assert!(build_ffmpeg_args(&ctx_audio).is_err());
    }

    #[test]
    fn test_custom_preset_args() {
        let input = Path::new("/test/video.mp4");
        let stage = Path::new("/test/.stage.mp4");
        let probe = make_test_probe(true, true, "mp4", Some(10.0));

        let custom = MediaEncodingOptions {
            video_bitrate_kbps: Some(2500),
            audio_bitrate_kbps: Some(192),
            width: Some(1280),
            height: Some(720),
        };

        let opts = OperationOptions::MediaConvert(MediaConvertOptions {
            format: ConvertFormat::Mp4,
            preset: MediaPreset::Custom,
            custom: Some(custom),
        });

        let ctx = FfmpegArgContext {
            input_path: input,
            staging_path: stage,
            options: &opts,
            input_probe: &probe,
            target_format: Some(ConvertFormat::Mp4),
        };

        let args = build_ffmpeg_args(&ctx).expect("custom args ok");
        assert!(args.contains(&OsString::from("-b:v")));
        assert!(args.contains(&OsString::from("2500k")));
        assert!(args.contains(&OsString::from("-b:a")));
        assert!(args.contains(&OsString::from("192k")));
        assert!(args.contains(&OsString::from("scale=1280:720")));
    }

    #[test]
    fn test_empty_custom_preset_rejected() {
        let input = Path::new("/test/video.mp4");
        let stage = Path::new("/test/.stage.mp4");
        let probe = make_test_probe(true, true, "mp4", Some(10.0));

        let opts = OperationOptions::MediaConvert(MediaConvertOptions {
            format: ConvertFormat::Mp4,
            preset: MediaPreset::Custom,
            custom: None,
        });

        let ctx = FfmpegArgContext {
            input_path: input,
            staging_path: stage,
            options: &opts,
            input_probe: &probe,
            target_format: Some(ConvertFormat::Mp4),
        };

        assert!(build_ffmpeg_args(&ctx).is_err());
    }

    #[test]
    fn test_remove_audio_on_audio_only_rejected() {
        let input = Path::new("/test/audio.mp3");
        let stage = Path::new("/test/.stage.mp3");
        let probe = make_test_probe(false, true, "mp3", Some(10.0));

        let opts = OperationOptions::RemoveAudio;
        let ctx = FfmpegArgContext {
            input_path: input,
            staging_path: stage,
            options: &opts,
            input_probe: &probe,
            target_format: Some(ConvertFormat::Mp3),
        };

        assert!(build_ffmpeg_args(&ctx).is_err());
    }

    #[test]
    fn test_change_bitrate_zero_rejected() {
        let input = Path::new("/test/audio.mp3");
        let stage = Path::new("/test/.stage.mp3");
        let probe = make_test_probe(false, true, "mp3", Some(10.0));

        let opts = OperationOptions::ChangeBitrate(ChangeBitrateOptions { bitrate_kbps: 0 });
        let ctx = FfmpegArgContext {
            input_path: input,
            staging_path: stage,
            options: &opts,
            input_probe: &probe,
            target_format: Some(ConvertFormat::Mp3),
        };

        assert!(build_ffmpeg_args(&ctx).is_err());
    }
}
