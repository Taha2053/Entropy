use entropy_core::jobs::OperationOptions;

use super::super::test_support::make_test_probe;
use super::*;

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
