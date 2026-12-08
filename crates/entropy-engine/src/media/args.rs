use std::ffi::OsString;
use std::path::Path;

use entropy_core::capabilities::OperationId;
use entropy_core::jobs::{
    ChangeBitrateOptions, CompressionMode, ConvertFormat, JobError, MediaPreset, OperationOptions,
    ResizeOptions, TrimOptions,
};

use super::LOCAL_MEDIA_PROTOCOLS;
use super::encoding::{
    append_lossless_compress_args, append_media_convert_args, preset_for_quality,
};
use super::formats::{format_from_extension, is_media_format, muxer_name};
use super::frames::append_extract_frames_args;
use super::probe::FfprobeOutput;

/// Request context needed to construct deterministic FFmpeg arguments.
#[derive(Debug, Clone)]
pub struct FfmpegArgContext<'a> {
    pub input_path: &'a Path,
    pub staging_path: &'a Path,
    pub options: &'a OperationOptions,
    pub input_probe: &'a FfprobeOutput,
    pub target_format: Option<ConvertFormat>,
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

#[cfg(test)]
mod tests;
