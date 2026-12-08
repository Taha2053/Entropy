use entropy_core::jobs::{CompressOptions, MediaCompressOptions, MediaConvertOptions};

use super::super::LOCAL_MEDIA_PROTOCOLS;
use super::super::args::{FfmpegArgContext, build_ffmpeg_args};
use super::super::probe::parse_probe_json;
use super::super::test_support::make_test_probe;
use super::*;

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
