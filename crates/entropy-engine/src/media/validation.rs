use std::path::Path;

use entropy_core::jobs::{CompressionMode, ConvertFormat, MediaPreset, OperationOptions};

use crate::EngineError;

use super::encoding::{compression_preset, compression_video, video_color_tags};
use super::formats::{format_extension, format_from_extension, matches_container};
use super::probe::FfprobeOutput;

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
pub(super) fn validate_output_semantics(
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

/// Determine target extension and expectation criteria for a given operation.
pub(super) fn determine_target_ext_and_expectation(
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

#[cfg(test)]
mod tests;
