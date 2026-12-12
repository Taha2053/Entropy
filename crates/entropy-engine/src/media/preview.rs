//! Read-only previews for tool windows: media duration and single downscaled
//! frames, produced by the bundled FFprobe/FFmpeg under the same process policy
//! as jobs. Nothing is written to disk; frames come back as bounded JPEG bytes.

use std::ffi::OsString;
use std::path::Path;
use std::time::Duration;

use tokio_util::sync::CancellationToken;

use crate::EngineError;
use crate::bundle::EngineKind;
use crate::process::{ProcessRunner, ProcessSpec};

use super::LOCAL_MEDIA_PROTOCOLS;
use super::probe::{probe_result, probe_spec};

/// Longest edge of a preview frame.
pub const PREVIEW_FRAME_MAX_EDGE: u32 = 640;
/// A preview frame is a small JPEG; anything larger is rejected.
pub const PREVIEW_FRAME_MAX_BYTES: usize = 2 * 1024 * 1024;
const PROBE_TIMEOUT: Duration = Duration::from_secs(20);
const FRAME_TIMEOUT: Duration = Duration::from_secs(20);

/// What a trim timeline or frame preview needs to know about a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MediaPreviewInfo {
    /// Container duration in milliseconds.
    pub duration_ms: u64,
    pub has_video: bool,
}

/// Probe `path` for its duration and whether it has a picture to preview.
///
/// Playlists and reference lists are rejected exactly as jobs reject them.
pub fn probe_preview(
    runner: &ProcessRunner,
    path: &Path,
    cancel: &CancellationToken,
) -> Result<MediaPreviewInfo, EngineError> {
    let spec = probe_spec(path).wall_timeout(PROBE_TIMEOUT);
    let probe = probe_result(runner.run_blocking(spec, cancel.clone(), None)?)?;
    if probe.uses_reference_demuxer() {
        return Err(EngineError::ValidationFailed {
            message: "this file is a playlist or reference list, not a media file".into(),
        });
    }
    let seconds = probe
        .duration_seconds()
        .filter(|seconds| *seconds > 0.0)
        .ok_or_else(|| EngineError::ValidationFailed {
            message: "the media duration is unknown".into(),
        })?;
    Ok(MediaPreviewInfo {
        // Saturating float-to-int cast: absurd durations clamp instead of wrapping.
        duration_ms: (seconds * 1000.0).round() as u64,
        has_video: probe.has_video(),
    })
}

/// FFmpeg arguments for one downscaled JPEG frame at `time_ms`, written to stdout.
fn frame_args(path: &Path, time_ms: u64) -> Vec<OsString> {
    let edge = PREVIEW_FRAME_MAX_EDGE;
    vec![
        "-nostdin".into(),
        "-v".into(),
        "error".into(),
        "-protocol_whitelist".into(),
        LOCAL_MEDIA_PROTOCOLS.into(),
        // Input seeking jumps to the nearest keyframe before decoding: fast on long files.
        "-ss".into(),
        format!("{}.{:03}", time_ms / 1000, time_ms % 1000).into(),
        "-i".into(),
        path.as_os_str().to_os_string(),
        "-map".into(),
        "0:v:0".into(),
        "-frames:v".into(),
        "1".into(),
        "-vf".into(),
        format!(
            "scale=w={edge}:h={edge}:force_original_aspect_ratio=decrease:force_divisible_by=2"
        )
        .into(),
        "-an".into(),
        "-sn".into(),
        "-c:v".into(),
        "mjpeg".into(),
        "-q:v".into(),
        "5".into(),
        "-f".into(),
        "image2pipe".into(),
        "pipe:1".into(),
    ]
}

/// Decode one frame at `time_ms` (clamped by FFmpeg to the stream) as a JPEG of at most
/// [`PREVIEW_FRAME_MAX_EDGE`] pixels on its longest edge.
pub fn preview_frame(
    runner: &ProcessRunner,
    path: &Path,
    time_ms: u64,
    cancel: &CancellationToken,
) -> Result<Vec<u8>, EngineError> {
    let spec = ProcessSpec::new(EngineKind::Ffmpeg, frame_args(path, time_ms))
        .wall_timeout(FRAME_TIMEOUT)
        .output_file_limit(0);
    let output = runner.run_blocking(spec, cancel.clone(), None)?;
    if !output.status.success() {
        return Err(EngineError::ProcessFailed {
            status: output.status,
            stderr: output.stderr_string_lossy(),
        });
    }
    let jpeg = output.stdout;
    let complete =
        jpeg.len() > 4 && jpeg.starts_with(&[0xFF, 0xD8]) && jpeg.ends_with(&[0xFF, 0xD9]);
    if !complete || jpeg.len() > PREVIEW_FRAME_MAX_BYTES {
        return Err(EngineError::ValidationFailed {
            message: "the preview frame could not be decoded".into(),
        });
    }
    Ok(jpeg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_args_seek_before_input_and_stay_local() {
        let args = frame_args(Path::new("/media/clip.mp4"), 61_005);
        let text: Vec<_> = args.iter().map(|arg| arg.to_string_lossy()).collect();
        let seek = text.iter().position(|arg| arg == "-ss").unwrap();
        let input = text.iter().position(|arg| arg == "-i").unwrap();
        assert!(seek < input, "input seeking must precede -i");
        assert_eq!(text[seek + 1], "61.005");
        assert_eq!(text[input + 1], "/media/clip.mp4");
        let whitelist = text
            .iter()
            .position(|arg| arg == "-protocol_whitelist")
            .unwrap();
        assert_eq!(text[whitelist + 1], LOCAL_MEDIA_PROTOCOLS);
        assert_eq!(text.last().unwrap(), "pipe:1");
        assert!(
            !text.iter().any(|arg| arg == "-y"),
            "a preview never writes a file"
        );
    }
}
