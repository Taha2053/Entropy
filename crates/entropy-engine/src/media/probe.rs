use std::collections::HashMap;
use std::ffi::OsString;
use std::path::Path;

use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::EngineError;
use crate::bundle::EngineKind;
use crate::process::ProcessSpec;

use super::LOCAL_MEDIA_PROTOCOLS;
use super::backend::MediaBackend;

/// Complete JSON output schema produced by `ffprobe -show_format -show_streams -print_format json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct FfprobeOutput {
    #[serde(default)]
    pub streams: Vec<StreamInfo>,
    #[serde(default)]
    pub format: Option<FormatInfo>,
}

/// Metadata for an individual media stream (audio, video, subtitle, etc.).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct StreamInfo {
    #[serde(default)]
    pub index: u32,
    pub codec_name: Option<String>,
    pub codec_type: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub duration: Option<String>,
    pub bit_rate: Option<String>,
    pub nb_frames: Option<String>,
    pub r_frame_rate: Option<String>,
    pub avg_frame_rate: Option<String>,
    pub sample_rate: Option<String>,
    pub channels: Option<u32>,
    pub sample_fmt: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pix_fmt: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color_primaries: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color_transfer: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color_space: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color_range: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disposition: Option<StreamDisposition>,
    pub bits_per_sample: Option<u32>,
    pub bits_per_raw_sample: Option<String>,
    #[serde(default)]
    pub tags: Option<HashMap<String, String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct StreamDisposition {
    #[serde(default)]
    pub attached_pic: u8,
    #[serde(default)]
    pub default: u8,
}

/// Container-level format metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct FormatInfo {
    pub filename: Option<String>,
    pub nb_streams: Option<u32>,
    pub format_name: Option<String>,
    pub format_long_name: Option<String>,
    pub duration: Option<String>,
    pub size: Option<String>,
    pub bit_rate: Option<String>,
    #[serde(default)]
    pub tags: Option<HashMap<String, String>>,
}

impl FfprobeOutput {
    /// Return true if at least one video stream exists.
    pub fn has_video(&self) -> bool {
        self.streams
            .iter()
            .any(|s| s.codec_type.as_deref() == Some("video"))
    }

    /// Return true if at least one audio stream exists.
    pub fn has_audio(&self) -> bool {
        self.streams
            .iter()
            .any(|s| s.codec_type.as_deref() == Some("audio"))
    }

    /// Primary video stream if present.
    pub fn video_stream(&self) -> Option<&StreamInfo> {
        self.streams
            .iter()
            .find(|s| s.codec_type.as_deref() == Some("video"))
    }

    /// Primary audio stream if present.
    pub fn audio_stream(&self) -> Option<&StreamInfo> {
        self.streams
            .iter()
            .find(|s| s.codec_type.as_deref() == Some("audio"))
    }

    /// Total container duration in seconds if available.
    pub fn duration_seconds(&self) -> Option<f64> {
        self.format
            .as_ref()
            .and_then(|f| f.duration.as_deref())
            .and_then(|d| d.parse::<f64>().ok())
            .or_else(|| {
                self.streams
                    .iter()
                    .find_map(|s| s.duration.as_deref().and_then(|d| d.parse::<f64>().ok()))
            })
            .filter(|duration| duration.is_finite() && *duration >= 0.0)
    }

    /// Container format string, e.g. `"mov,mp4,m4a,3gp,3g2,mj2"` or `"matroska,webm"`.
    pub fn container_format(&self) -> Option<&str> {
        self.format.as_ref().and_then(|f| f.format_name.as_deref())
    }

    /// True when FFmpeg chose a demuxer that opens other files or URLs named
    /// inside the input (concat lists, HLS/DASH playlists, IMF, SDP). Such an
    /// input is not a single media file; converting it would read whatever it
    /// references.
    pub fn uses_reference_demuxer(&self) -> bool {
        const REFERENCE_DEMUXERS: [&str; 6] =
            ["concat", "hls", "dash", "imf", "sdp", "webm_dash_manifest"];
        self.container_format().is_some_and(|names| {
            names
                .split(',')
                .any(|name| REFERENCE_DEMUXERS.contains(&name.trim()))
        })
    }
}

/// Parse raw probe output bytes into typed [`FfprobeOutput`].
pub fn parse_probe_json(data: &[u8]) -> Result<FfprobeOutput, EngineError> {
    serde_json::from_slice::<FfprobeOutput>(data).map_err(|err| EngineError::ValidationFailed {
        message: format!("failed to parse ffprobe json: {err}"),
    })
}

/// The one FFprobe invocation used for every media inspection.
pub(super) fn probe_spec(path: &Path) -> ProcessSpec {
    ProcessSpec::new(
        EngineKind::Ffprobe,
        [
            OsString::from("-v"),
            OsString::from("quiet"),
            OsString::from("-protocol_whitelist"),
            OsString::from(LOCAL_MEDIA_PROTOCOLS),
            OsString::from("-print_format"),
            OsString::from("json"),
            OsString::from("-show_format"),
            OsString::from("-show_streams"),
            path.as_os_str().to_os_string(),
        ],
    )
}

/// Turn a finished FFprobe run into typed output.
pub(super) fn probe_result(output: crate::ProcessOutput) -> Result<FfprobeOutput, EngineError> {
    if !output.status.success() {
        return Err(EngineError::ProcessFailed {
            status: output.status,
            stderr: output.stderr_string_lossy(),
        });
    }
    parse_probe_json(&output.stdout)
}

impl MediaBackend {
    /// Run FFprobe on a media file to inspect its streams and container metadata.
    pub async fn probe(
        &self,
        path: &Path,
        cancellation: &CancellationToken,
    ) -> Result<FfprobeOutput, EngineError> {
        let output = self
            .runner()
            .run(probe_spec(path), cancellation.clone(), None)
            .await?;
        probe_result(output)
    }
}

#[cfg(test)]
mod tests;
