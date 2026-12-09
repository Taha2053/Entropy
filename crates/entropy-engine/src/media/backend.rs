use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use entropy_core::jobs::{
    JobError, JobProgress, JobRequest, JobResult, JobStatus, OperationOptions,
};

use crate::EngineError;
use crate::bundle::{EngineBundle, EngineKind};
use crate::output::{NonEmptyValidator, OutputTransaction};
use crate::process::{ProcessRunner, ProcessSpec};
use crate::scheduler::{Backend, JobContext};

use super::args::{FfmpegArgContext, build_ffmpeg_args};
use super::destination::resolve_destination_path;
use super::encoding::{check_video_compression, is_modest_lossy_audio};
use super::formats::{format_from_extension, has_media_extension, is_media_format};
use super::frames::{FrameOutputs, extract_frames};
use super::validation::{
    determine_target_ext_and_expectation, validate_output_semantics, validate_probe,
};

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
            if input_probe.uses_reference_demuxer() {
                errors.push(
                    EngineError::ValidationFailed {
                        message: format!(
                            "{} is a playlist or reference list, not a media file",
                            input_path.display()
                        ),
                    }
                    .into(),
                );
                continue;
            }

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
                if let Err(error) = extract_frames(
                    &self.runner,
                    input_path,
                    &request,
                    frame_opts,
                    &input_probe,
                    &context,
                    FrameOutputs {
                        outputs: &mut outputs,
                        errors: &mut errors,
                        total_output_bytes: &mut total_output_bytes,
                    },
                )
                .await
                {
                    errors.push(error);
                    continue;
                }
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
            let (target_ext, expectation) =
                determine_target_ext_and_expectation(&request.options, &input_probe, input_path);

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
