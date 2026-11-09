// SPDX-License-Identifier: AGPL-3.0-or-later
//! Opt-in smoke test against Entropy's pinned, verified FFmpeg bundle.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use entropy_core::capabilities::OperationId;
use entropy_core::jobs::{
    CollisionPolicy, ConvertFormat, JobId, JobRequest, JobStatus, MediaConvertOptions, MediaPreset,
    OperationOptions, OutputLocation, OutputNaming, OutputSpec, TrimOptions,
};
use entropy_engine::bundle::{EngineBundle, EngineKind};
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

fn assert_completed(result: &entropy_core::jobs::JobResult) {
    assert_eq!(result.status, JobStatus::Completed, "{:?}", result.errors);
    assert!(!result.outputs.is_empty());
    for path in &result.outputs {
        assert!(path.is_file(), "missing output {}", path.display());
        assert!(path.metadata().unwrap().len() > 0);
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

    let backend = MediaBackend::with_bundle(bundle);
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
    assert_completed(&converted);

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
    assert_completed(&audio);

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
    assert_completed(&aiff);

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
    assert_completed(&wma);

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
    assert_completed(&m4a);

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
    assert_completed(&mov);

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
    assert_completed(&avi);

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
    assert_completed(&wmv);
    let trimmed = backend
        .execute(
            JobRequest {
                id: JobId::new(),
                operation: OperationId::Trim,
                inputs: vec![source],
                output: output(temp.path(), "_trim"),
                options: OperationOptions::Trim(TrimOptions {
                    start_ms: 100,
                    end_ms: 700,
                }),
            },
            context(),
        )
        .await;
    assert_completed(&trimmed);
}
