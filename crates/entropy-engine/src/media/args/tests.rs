use super::super::test_support::make_test_probe;
use super::*;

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
