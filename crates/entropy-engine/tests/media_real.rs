// SPDX-License-Identifier: AGPL-3.0-or-later
//! Opt-in smoke test against Entropy's pinned, verified FFmpeg bundle.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use entropy_core::capabilities::OperationId;
use entropy_core::jobs::{
    CollisionPolicy, CompressOptions, CompressionMode, ConvertFormat, JobError, JobId, JobRequest,
    JobStatus, MediaCompressOptions, MediaConvertOptions, MediaPreset, OperationOptions,
    OutputLocation, OutputNaming, OutputSpec, TrimOptions,
};
use entropy_engine::bundle::{EngineBundle, EngineKind, Sha256};
use entropy_engine::media::MediaBackend;
use entropy_engine::scheduler::{Backend, JobContext};
use tempfile::tempdir;
use tokio_util::sync::CancellationToken;

fn context() -> JobContext {
    let (progress, _receiver) = tokio::sync::mpsc::channel(64);
    JobContext::new(CancellationToken::new(), progress)
}

fn output(directory: &Path, suffix: &str) -> OutputSpec {
    OutputSpec {
        location: OutputLocation::Directory(directory.to_path_buf()),
        collision: CollisionPolicy::Fail,
        naming: OutputNaming {
            prefix: String::new(),
            suffix: suffix.to_string(),
            use_new_extension: true,
        },
    }
}

fn assert_completed(result: &entropy_core::jobs::JobResult, ffprobe: &Path) {
    assert_eq!(result.status, JobStatus::Completed, "{:?}", result.errors);
    assert!(!result.outputs.is_empty());
    for path in &result.outputs {
        assert!(path.is_file(), "missing output {}", path.display());
        assert!(path.metadata().unwrap().len() > 0);
        let probe = Command::new(ffprobe)
            .env_clear()
            .args([
                "-v",
                "error",
                "-show_entries",
                "format=duration:stream=codec_name,codec_type",
                "-of",
                "json",
            ])
            .arg(path)
            .output()
            .expect("independent FFprobe validation");
        assert!(
            probe.status.success(),
            "{}",
            String::from_utf8_lossy(&probe.stderr)
        );
        let metadata: serde_json::Value = serde_json::from_slice(&probe.stdout).unwrap();
        assert!(metadata["streams"].as_array().is_some_and(|streams| {
            streams
                .iter()
                .any(|stream| matches!(stream["codec_type"].as_str(), Some("audio" | "video")))
        }));
        // GIF demuxers may not report a format duration; every other
        // container must report a positive one.
        let duration = metadata["format"]["duration"]
            .as_str()
            .and_then(|value| value.parse::<f64>().ok());
        if path.extension().is_some_and(|ext| ext == "gif") {
            assert!(duration.is_none_or(|value| value > 0.0));
        } else {
            assert!(
                duration.is_some_and(|value| value > 0.0),
                "{}",
                path.display()
            );
        }
    }
}

const MP4_FAMILY: &[&str] = &["mov", "mp4", "m4a"];

async fn convert(
    backend: &MediaBackend,
    input: &Path,
    directory: &Path,
    format: ConvertFormat,
    suffix: &str,
) -> entropy_core::jobs::JobResult {
    backend
        .execute(
            JobRequest {
                id: JobId::new(),
                operation: OperationId::Convert,
                inputs: vec![input.to_path_buf()],
                output: output(directory, suffix),
                options: OperationOptions::MediaConvert(MediaConvertOptions {
                    format,
                    preset: MediaPreset::Balanced,
                    custom: None,
                }),
            },
            context(),
        )
        .await
}

/// Independently probe each output: container token must match one of
/// `containers`; `video`/`audio` are `None` (stream kind must be absent) or
/// `Some(prefix)` (a stream whose codec starts with `prefix` must exist).
fn assert_kind(
    result: &entropy_core::jobs::JobResult,
    ffprobe: &Path,
    containers: &[&str],
    video: Option<&str>,
    audio: Option<&str>,
) {
    for path in &result.outputs {
        let probe = Command::new(ffprobe)
            .env_clear()
            .args([
                "-v",
                "error",
                "-show_entries",
                "format=format_name:stream=codec_name,codec_type",
                "-of",
                "json",
            ])
            .arg(path)
            .output()
            .expect("independent FFprobe kind validation");
        assert!(
            probe.status.success(),
            "{}",
            String::from_utf8_lossy(&probe.stderr)
        );
        let metadata: serde_json::Value = serde_json::from_slice(&probe.stdout).unwrap();
        let format_name = metadata["format"]["format_name"].as_str().unwrap();
        assert!(
            format_name
                .split(',')
                .any(|token| containers.contains(&token)),
            "{}: container {format_name} not in {containers:?}",
            path.display()
        );
        let streams = metadata["streams"].as_array().unwrap();
        for (kind, expected) in [("video", video), ("audio", audio)] {
            let codecs: Vec<&str> = streams
                .iter()
                .filter(|stream| stream["codec_type"].as_str() == Some(kind))
                .filter_map(|stream| stream["codec_name"].as_str())
                .collect();
            match expected {
                None => assert!(
                    codecs.is_empty(),
                    "{}: unexpected {kind} stream {codecs:?}",
                    path.display()
                ),
                Some(prefix) => assert!(
                    codecs.iter().any(|codec| codec.starts_with(prefix)),
                    "{}: no {kind} stream starting with {prefix:?}, got {codecs:?}",
                    path.display()
                ),
            }
        }
    }
}

#[tokio::test]
#[ignore = "requires ENTROPY_MEDIA_TEST_BUNDLE pointing to a verified pinned bundle"]
async fn real_ffmpeg_video_audio_and_trim_outputs_validate() {
    let root = PathBuf::from(
        std::env::var_os("ENTROPY_MEDIA_TEST_BUNDLE")
            .expect("set ENTROPY_MEDIA_TEST_BUNDLE to the absolute bundle root"),
    );
    let bundle = Arc::new(EngineBundle::open(&root).expect("open verified engine bundle"));
    let ffmpeg = bundle.path(EngineKind::Ffmpeg).unwrap();
    let ffprobe = bundle.path(EngineKind::Ffprobe).unwrap().to_path_buf();
    let temp = tempdir().unwrap();
    let source = temp.path().join("source.mp4");

    let generated = Command::new(ffmpeg)
        .env_clear()
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc=size=160x90:rate=10",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000",
            "-t",
            "1",
            "-c:v",
            "mpeg4",
            "-c:a",
            "aac",
            "-y",
        ])
        .arg(&source)
        .status()
        .unwrap();
    assert!(generated.success());
    let original_hash = blake3::hash(&std::fs::read(&source).unwrap());

    let backend = MediaBackend::with_bundle(Arc::clone(&bundle));
    let converted = backend
        .execute(
            JobRequest {
                id: JobId::new(),
                operation: OperationId::Convert,
                inputs: vec![source.clone()],
                output: output(temp.path(), "_web"),
                options: OperationOptions::MediaConvert(MediaConvertOptions {
                    format: ConvertFormat::Webm,
                    preset: MediaPreset::Balanced,
                    custom: None,
                }),
            },
            context(),
        )
        .await;
    assert_completed(&converted, &ffprobe);
    assert_kind(
        &converted,
        &ffprobe,
        &["matroska", "webm"],
        Some("vp9"),
        Some("opus"),
    );

    let audio = backend
        .execute(
            JobRequest {
                id: JobId::new(),
                operation: OperationId::Convert,
                inputs: vec![source.clone()],
                output: output(temp.path(), "_audio"),
                options: OperationOptions::MediaConvert(MediaConvertOptions {
                    format: ConvertFormat::Opus,
                    preset: MediaPreset::Balanced,
                    custom: None,
                }),
            },
            context(),
        )
        .await;
    assert_completed(&audio, &ffprobe);
    assert_kind(&audio, &ffprobe, &["ogg"], None, Some("opus"));

    let aiff = backend
        .execute(
            JobRequest {
                id: JobId::new(),
                operation: OperationId::Convert,
                inputs: vec![source.clone()],
                output: output(temp.path(), "_aiff"),
                options: OperationOptions::MediaConvert(MediaConvertOptions {
                    format: ConvertFormat::Aiff,
                    preset: MediaPreset::Balanced,
                    custom: None,
                }),
            },
            context(),
        )
        .await;
    assert_completed(&aiff, &ffprobe);
    assert_kind(&aiff, &ffprobe, &["aiff"], None, Some("pcm_"));

    let wma = backend
        .execute(
            JobRequest {
                id: JobId::new(),
                operation: OperationId::Convert,
                inputs: vec![source.clone()],
                output: output(temp.path(), "_wma"),
                options: OperationOptions::MediaConvert(MediaConvertOptions {
                    format: ConvertFormat::Wma,
                    preset: MediaPreset::Balanced,
                    custom: None,
                }),
            },
            context(),
        )
        .await;
    assert_completed(&wma, &ffprobe);
    assert_kind(&wma, &ffprobe, &["asf"], None, Some("wmav2"));

    let m4a = backend
        .execute(
            JobRequest {
                id: JobId::new(),
                operation: OperationId::Convert,
                inputs: vec![source.clone()],
                output: output(temp.path(), "_m4a"),
                options: OperationOptions::MediaConvert(MediaConvertOptions {
                    format: ConvertFormat::Aac,
                    preset: MediaPreset::Balanced,
                    custom: None,
                }),
            },
            context(),
        )
        .await;
    assert_completed(&m4a, &ffprobe);
    assert_kind(&m4a, &ffprobe, MP4_FAMILY, None, Some("aac"));

    let mov = backend
        .execute(
            JobRequest {
                id: JobId::new(),
                operation: OperationId::Convert,
                inputs: vec![source.clone()],
                output: output(temp.path(), "_mov"),
                options: OperationOptions::MediaConvert(MediaConvertOptions {
                    format: ConvertFormat::Mov,
                    preset: MediaPreset::Balanced,
                    custom: None,
                }),
            },
            context(),
        )
        .await;
    assert_completed(&mov, &ffprobe);
    assert_kind(&mov, &ffprobe, MP4_FAMILY, Some("h264"), Some("aac"));

    let avi = backend
        .execute(
            JobRequest {
                id: JobId::new(),
                operation: OperationId::Convert,
                inputs: vec![source.clone()],
                output: output(temp.path(), "_avi"),
                options: OperationOptions::MediaConvert(MediaConvertOptions {
                    format: ConvertFormat::Avi,
                    preset: MediaPreset::Balanced,
                    custom: None,
                }),
            },
            context(),
        )
        .await;
    assert_completed(&avi, &ffprobe);
    assert_kind(&avi, &ffprobe, &["avi"], Some("mpeg4"), Some("mp3"));

    let wmv = backend
        .execute(
            JobRequest {
                id: JobId::new(),
                operation: OperationId::Convert,
                inputs: vec![source.clone()],
                output: output(temp.path(), "_wmv"),
                options: OperationOptions::MediaConvert(MediaConvertOptions {
                    format: ConvertFormat::Wmv,
                    preset: MediaPreset::Balanced,
                    custom: None,
                }),
            },
            context(),
        )
        .await;
    assert_completed(&wmv, &ffprobe);
    assert_kind(&wmv, &ffprobe, &["asf"], Some("wmv2"), Some("wmav2"));
    let trimmed = backend
        .execute(
            JobRequest {
                id: JobId::new(),
                operation: OperationId::Trim,
                inputs: vec![source.clone()],
                output: output(temp.path(), "_trim"),
                options: OperationOptions::Trim(TrimOptions {
                    start_ms: 100,
                    end_ms: 700,
                }),
            },
            context(),
        )
        .await;
    assert_completed(&trimmed, &ffprobe);
    assert_kind(&trimmed, &ffprobe, MP4_FAMILY, Some(""), Some(""));

    // Remaining video targets from the same MP4 source.
    for (format, suffix, containers, video, audio) in [
        (
            ConvertFormat::Mp4,
            "_mp4",
            MP4_FAMILY,
            Some("h264"),
            Some("aac"),
        ),
        (
            ConvertFormat::Mkv,
            "_mkv",
            &["matroska"][..],
            Some("h264"),
            Some("aac"),
        ),
        // GIF is silent and video-only; the audio stream must be dropped.
        (ConvertFormat::Gif, "_gif", &["gif"][..], Some("gif"), None),
        // MP3 extraction from a video source must drop the video stream.
        (ConvertFormat::Mp3, "_mp3", &["mp3"][..], None, Some("mp3")),
    ] {
        let result = convert(&backend, &source, temp.path(), format, suffix).await;
        assert_completed(&result, &ffprobe);
        assert_kind(&result, &ffprobe, containers, video, audio);
    }

    // Tiny audio-only source generated independently of the engine.
    let audio_source = temp.path().join("audio_src.wav");
    let generated = Command::new(ffmpeg)
        .env_clear()
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=330:sample_rate=44100",
            "-t",
            "1",
            "-c:a",
            "pcm_s16le",
            "-y",
        ])
        .arg(&audio_source)
        .status()
        .unwrap();
    assert!(generated.success());
    let audio_hash = blake3::hash(&std::fs::read(&audio_source).unwrap());
    for (format, suffix, containers, codec) in [
        (ConvertFormat::Mp3, "_mp3", &["mp3"][..], "mp3"),
        (ConvertFormat::Wav, "_wav", &["wav"][..], "pcm_"),
        (ConvertFormat::Flac, "_flac", &["flac"][..], "flac"),
        (ConvertFormat::Ogg, "_ogg", &["ogg"][..], "vorbis"),
        (ConvertFormat::Aac, "_aac", MP4_FAMILY, "aac"),
    ] {
        let result = convert(&backend, &audio_source, temp.path(), format, suffix).await;
        assert_completed(&result, &ffprobe);
        assert_kind(&result, &ffprobe, containers, None, Some(codec));
    }
    assert_eq!(
        blake3::hash(&std::fs::read(&audio_source).unwrap()),
        audio_hash
    );
    assert_eq!(
        blake3::hash(&std::fs::read(&source).unwrap()),
        original_hash
    );
}

fn probe_video(ffprobe: &Path, path: &Path) -> serde_json::Value {
    let probe = Command::new(ffprobe)
        .env_clear()
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-read_intervals",
            "%+#1",
            "-show_streams",
            "-show_frames",
            "-of",
            "json",
        ])
        .arg(path)
        .output()
        .unwrap();
    assert!(
        probe.status.success(),
        "{}",
        String::from_utf8_lossy(&probe.stderr)
    );
    serde_json::from_slice(&probe.stdout).unwrap()
}

#[tokio::test]
#[ignore = "requires ENTROPY_MEDIA_TEST_BUNDLE pointing to a verified pinned bundle"]
async fn real_ffmpeg_video_compression_keeps_avc_and_hdr_hevc() {
    let root = PathBuf::from(
        std::env::var_os("ENTROPY_MEDIA_TEST_BUNDLE")
            .expect("set ENTROPY_MEDIA_TEST_BUNDLE to the absolute bundle root"),
    );
    let bundle = Arc::new(EngineBundle::open(&root).expect("open verified engine bundle"));
    let ffmpeg = bundle.path(EngineKind::Ffmpeg).unwrap();
    let ffprobe = bundle.path(EngineKind::Ffprobe).unwrap();
    let backend = MediaBackend::with_bundle(Arc::clone(&bundle));
    let temp = tempdir().unwrap();
    let light = || {
        OperationOptions::MediaCompress(MediaCompressOptions {
            preset: MediaPreset::HighQuality,
            custom: None,
        })
    };

    for (name, encoder, codec, pixel, transfer, primaries, space, options) in [
        (
            "hlg.mov",
            "libx265",
            "hevc",
            "yuv420p10le",
            "arib-std-b67",
            "bt2020",
            "bt2020nc",
            light(),
        ),
        (
            "pq.mp4",
            "libx265",
            "hevc",
            "yuv420p10le",
            "smpte2084",
            "bt2020",
            "bt2020nc",
            light(),
        ),
        (
            "camera.mp4",
            "libx264",
            "h264",
            "yuv420p",
            "bt709",
            "bt709",
            "bt709",
            OperationOptions::Compress(CompressOptions {
                mode: CompressionMode::Lossy { quality: 90 },
            }),
        ),
    ] {
        let source = temp.path().join(name);
        let pattern = format!(
            "testsrc2=size=640x360:rate=24,format={pixel},setparams=range=tv:color_primaries={primaries}:color_trc={transfer}:colorspace={space}"
        );
        let mut generate = Command::new(ffmpeg);
        generate.env_clear().args([
            "-nostdin",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            pattern.as_str(),
            "-t",
            "1",
            "-c:v",
            encoder,
            "-preset",
            "medium",
            "-crf",
            "8",
            "-pix_fmt",
            pixel,
        ]);
        if codec == "hevc" {
            let params = if transfer == "smpte2084" {
                "pools=4:master-display=G(13250,34500)B(7500,3000)R(34000,16000)WP(15635,16450)L(10000000,50):max-cll=1000,400"
            } else {
                "pools=4"
            };
            generate.args(["-x265-params", params, "-tag:v", "hvc1"]);
        }
        let generated = generate.arg(&source).output().unwrap();
        assert!(
            generated.status.success(),
            "{}",
            String::from_utf8_lossy(&generated.stderr)
        );
        let source_bytes = std::fs::metadata(&source).unwrap().len();
        let source_hash = Sha256::digest_hex(&std::fs::read(&source).unwrap());
        let before = probe_video(ffprobe, &source);
        let before_stream = &before["streams"][0];
        assert_eq!(before_stream["codec_name"], codec);
        assert_eq!(before_stream["pix_fmt"], pixel);
        assert_eq!(before_stream["color_transfer"], transfer);
        if codec == "h264" {
            let bitrate: u64 = before_stream["bit_rate"].as_str().unwrap().parse().unwrap();
            assert!(bitrate as f64 / (640.0 * 360.0 * 24.0) > 0.2);
        }

        let result = backend
            .execute(
                JobRequest {
                    id: JobId::new(),
                    operation: OperationId::Compress,
                    inputs: vec![source.clone()],
                    output: output(temp.path(), "_compressed"),
                    options,
                },
                context(),
            )
            .await;
        assert_eq!(
            result.status,
            JobStatus::Completed,
            "{name}: {:?}",
            result.errors
        );
        let [published] = result.outputs.as_slice() else {
            panic!("{name}: expected one compressed file");
        };
        let compressed_bytes = std::fs::metadata(published).unwrap().len();
        assert!(compressed_bytes < source_bytes);

        let after = probe_video(ffprobe, published);
        let stream = &after["streams"][0];
        for key in [
            "codec_name",
            "pix_fmt",
            "color_primaries",
            "color_transfer",
            "color_space",
        ] {
            assert_eq!(stream[key], before_stream[key], "{name}: {key}");
        }
        if codec == "hevc" {
            assert_eq!(stream["codec_tag_string"], "hvc1");
        }
        if transfer == "smpte2084" {
            for kind in ["Mastering display metadata", "Content light level metadata"] {
                let frame_metadata = |probe: &serde_json::Value| {
                    probe["frames"][0]["side_data_list"]
                        .as_array()
                        .and_then(|list| list.iter().find(|data| data["side_data_type"] == kind))
                        .cloned()
                };
                let original = frame_metadata(&before).expect("PQ source has HDR metadata");
                assert_eq!(frame_metadata(&after), Some(original), "{name}: {kind}");
            }
        }
        assert_eq!(
            Sha256::digest_hex(&std::fs::read(&source).unwrap()),
            source_hash
        );
        println!(
            "{name} | {source_bytes} B | {compressed_bytes} B | {} ms | SHA-256 unchanged",
            result.duration_ms
        );
    }

    let compact = temp.path().join("compact.mp4");
    let generated = Command::new(ffmpeg)
        .env_clear()
        .args([
            "-nostdin",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=size=640x360:rate=24",
            "-t",
            "1",
            "-c:v",
            "libx264",
        ])
        .arg(&compact)
        .output()
        .unwrap();
    assert!(
        generated.status.success(),
        "{}",
        String::from_utf8_lossy(&generated.stderr)
    );
    let result = backend
        .execute(
            JobRequest {
                id: JobId::new(),
                operation: OperationId::Compress,
                inputs: vec![compact.clone()],
                output: output(temp.path(), "_compressed"),
                options: light(),
            },
            context(),
        )
        .await;
    assert!(result.outputs.is_empty());
    assert!(matches!(
        result.errors.as_slice(),
        [JobError::AlreadyCompact { path }] if path == &compact
    ));
    println!(
        "compact.mp4 | no output | {} ms | AlreadyCompact",
        result.duration_ms
    );
}

#[test]
#[ignore = "requires ENTROPY_MEDIA_TEST_BUNDLE pointing to a verified pinned bundle"]
fn real_ffmpeg_preview_reports_duration_and_decodes_bounded_frames() {
    let root = PathBuf::from(
        std::env::var_os("ENTROPY_MEDIA_TEST_BUNDLE")
            .expect("set ENTROPY_MEDIA_TEST_BUNDLE to the absolute bundle root"),
    );
    let bundle = Arc::new(EngineBundle::open(&root).expect("open verified engine bundle"));
    let ffmpeg = bundle.path(EngineKind::Ffmpeg).unwrap().to_path_buf();
    let runner = entropy_engine::ProcessRunner::new(Arc::clone(&bundle));
    let temp = tempdir().unwrap();
    let video = temp.path().join("wide.mp4");
    let audio = temp.path().join("tone.mp3");
    for (args, path) in [
        (
            &[
                "-f",
                "lavfi",
                "-i",
                "testsrc=size=1920x1080:rate=10:duration=4",
                "-c:v",
                "mpeg4",
            ][..],
            &video,
        ),
        (
            &[
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=3",
                "-c:a",
                "libmp3lame",
            ][..],
            &audio,
        ),
    ] {
        let status = Command::new(&ffmpeg)
            .env_clear()
            .args(["-hide_banner", "-loglevel", "error", "-y"])
            .args(args)
            .arg(path)
            .status()
            .unwrap();
        assert!(status.success());
    }
    let source = std::fs::read(&video).unwrap();
    let cancel = CancellationToken::new();

    let info = entropy_engine::media::probe_preview(&runner, &video, &cancel).unwrap();
    assert!(info.has_video);
    assert!((3_800..=4_200).contains(&info.duration_ms), "{info:?}");
    let sound = entropy_engine::media::probe_preview(&runner, &audio, &cancel).unwrap();
    assert!(!sound.has_video);
    assert!((2_800..=3_200).contains(&sound.duration_ms), "{sound:?}");

    for time_ms in [0, 1_500, info.duration_ms - 100] {
        let jpeg = entropy_engine::media::preview_frame(&runner, &video, time_ms, &cancel).unwrap();
        let frame = image::load_from_memory_with_format(&jpeg, image::ImageFormat::Jpeg).unwrap();
        assert_eq!(
            (frame.width(), frame.height()),
            (
                entropy_engine::media::PREVIEW_FRAME_MAX_EDGE,
                entropy_engine::media::PREVIEW_FRAME_MAX_EDGE * 9 / 16
            )
        );
    }
    assert!(entropy_engine::media::preview_frame(&runner, &audio, 0, &cancel).is_err());
    assert_eq!(
        std::fs::read(&video).unwrap(),
        source,
        "the source must be untouched"
    );
    assert_eq!(
        std::fs::read_dir(temp.path()).unwrap().count(),
        2,
        "a preview writes no files"
    );
}
