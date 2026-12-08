use std::ffi::OsString;
use std::path::Path;

use entropy_core::jobs::{
    CompressionMode, ConvertFormat, JobError, MediaEncodingOptions, MediaPreset, OperationOptions,
};

use super::formats::{format_from_extension, is_media_format};
use super::probe::{FfprobeOutput, StreamInfo};

/// Lossy audio (MP3, AAC, Opus, Vorbis, WMA) at or below 256 kbps.
pub(super) fn is_modest_lossy_audio(path: &Path, probe: &FfprobeOutput) -> bool {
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

pub(super) fn preset_for_quality(quality: u8) -> MediaPreset {
    match quality {
        85.. => MediaPreset::HighQuality,
        60.. => MediaPreset::Balanced,
        _ => MediaPreset::SmallFile,
    }
}

pub(super) fn compression_preset(options: &OperationOptions) -> Option<MediaPreset> {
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
pub(super) enum CompressionVideoCodec {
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

    pub(super) fn pixel_format(self, video: &StreamInfo) -> Option<&'static str> {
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

pub(super) fn compression_video(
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

pub(super) fn video_color_tags(video: &StreamInfo) -> [(&'static str, Option<&str>); 4] {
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

pub(super) fn check_video_compression(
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

pub(super) fn append_media_convert_args(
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

pub(super) fn append_lossless_compress_args(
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

#[cfg(test)]
mod tests;
