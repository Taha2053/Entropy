use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use entropy_core::capabilities::OperationId;
use entropy_core::jobs::{
    ConvertFormat, ExtractFramesOptions, JobError, JobRequest, OutputLocation,
};

use crate::EngineError;
use crate::bundle::EngineKind;
use crate::output::{NonEmptyValidator, OutputTransaction};
use crate::process::{ProcessRunner, ProcessSpec};
use crate::scheduler::JobContext;

use super::args::{FfmpegArgContext, build_ffmpeg_args};
use super::formats::format_extension;
use super::probe::FfprobeOutput;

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

pub(super) fn append_extract_frames_args(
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

pub(super) struct FrameOutputs<'a> {
    pub(super) outputs: &'a mut Vec<PathBuf>,
    pub(super) errors: &'a mut Vec<JobError>,
    pub(super) total_output_bytes: &'a mut u64,
}

pub(super) async fn extract_frames(
    runner: &ProcessRunner,
    input_path: &Path,
    request: &JobRequest,
    frame_opts: &ExtractFramesOptions,
    input_probe: &FfprobeOutput,
    context: &JobContext,
    FrameOutputs {
        outputs,
        errors,
        total_output_bytes,
    }: FrameOutputs<'_>,
) -> Result<(), JobError> {
    if !input_probe.has_video() {
        return Err(JobError::UnsupportedOperation {
            operation: OperationId::ExtractFrames,
            path: input_path.to_path_buf(),
        });
    }

    let parent_dir = match &request.output.location {
        OutputLocation::SameDirectory => input_path.parent().unwrap_or(Path::new(".")),
        OutputLocation::Directory(d) => d.as_path(),
    };

    #[cfg(windows)]
    let private = {
        fs::create_dir_all(parent_dir).map_err(EngineError::Io)?;
        crate::secure_fs::private_tempdir_in(parent_dir, ".entropy-stage-frames-")
            .map_err(EngineError::Io)?
    };
    #[cfg(windows)]
    let stage_dir = private.path().join("frames");
    #[cfg(not(windows))]
    let stage_dir = parent_dir.join(format!(".entropy-stage-frames-{}", uuid::Uuid::new_v4()));
    if let Err(e) = fs::create_dir_all(&stage_dir) {
        return Err(EngineError::Io(e).into());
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
        input_probe,
        target_format: Some(frame_opts.format),
    };

    let ffmpeg_args = match build_ffmpeg_args(&arg_ctx) {
        Ok(a) => a,
        Err(e) => {
            let _ = fs::remove_dir_all(&stage_dir);
            return Err(e);
        }
    };

    // Count and per-file rlimit jointly cap all bytes during production.
    let frame_cap = frame_limit(frame_opts);
    let per_frame_bytes = MAX_EXTRACTED_BYTES / u64::from(frame_cap);
    let spec = ProcessSpec::new(EngineKind::Ffmpeg, ffmpeg_args).output_file_limit(per_frame_bytes);
    let run_result = runner.run(spec, context.cancellation.clone(), None).await;

    match run_result {
        Ok(output) if output.status.success() => {}
        Ok(output) => {
            let _ = fs::remove_dir_all(&stage_dir);
            return Err(EngineError::ProcessFailed {
                status: output.status,
                stderr: output.stderr_string_lossy(),
            }
            .into());
        }
        Err(error) => {
            let _ = fs::remove_dir_all(&stage_dir);
            return Err(error.into());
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
                    message: "extracted frames exceed the operation quota or contain invalid files"
                        .to_string(),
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
            return Err(error.into());
        }
    };
    extracted_paths.sort();

    if extracted_paths.is_empty() {
        let _ = fs::remove_dir_all(&stage_dir);
        return Err(JobError::ValidationFailed {
            message: "no frames were extracted from video".to_string(),
        });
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
                    *total_output_bytes += m.len();
                }
                outputs.push(published);
            }
            Err(e) => {
                errors.push(e.into());
            }
        }
    }

    let _ = fs::remove_dir_all(&stage_dir);
    Ok(())
}

#[cfg(test)]
mod tests;
