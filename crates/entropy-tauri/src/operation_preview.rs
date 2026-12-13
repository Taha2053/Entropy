// SPDX-License-Identifier: AGPL-3.0-or-later
//! Read-only previews inside the operation dialog: thumbnails of the selected
//! images for batch Resize/Crop/Rotate, and a duration plus single frames for
//! Trim and Extract Frames.
//!
//! Every command is session-checked against the dialog that owns the files and
//! addresses a file by its position only; paths never reach the renderer.
//! Decodes are bounded (dimensions, bytes, time), serialized (one at a time for
//! the whole app) and cancelled when the dialog closes.

use std::io::Cursor;
use std::path::Path;
use std::sync::{Arc, LazyLock, Mutex};

use entropy_core::capabilities::OperationId;
use entropy_core::detection::FileKind;
use entropy_engine::{EngineBundle, ProcessRunner};
use serde::Serialize;
use tauri::{State, WebviewWindow};
use tokio_util::sync::CancellationToken;

use crate::operation_dialogs::{OperationDialogState, preview_source};

/// Batch previews show at most this many images.
pub const MAX_PREVIEW_IMAGES: usize = 12;
/// Longest edge of an image thumbnail.
const THUMBNAIL_EDGE: u32 = 320;

/// One preview decode or engine run at a time, app-wide.
static PREVIEW_LOCK: Mutex<()> = Mutex::new(());

/// The private bundled engines, opened once.
static RUNNER: LazyLock<Result<Arc<ProcessRunner>, String>> = LazyLock::new(|| {
    entropy_desktop::engine::install_root()
        .and_then(|root| EngineBundle::open(root).map_err(|error| error.to_string()))
        .map(|bundle| Arc::new(ProcessRunner::new(Arc::new(bundle))))
});

fn runner() -> Result<Arc<ProcessRunner>, String> {
    RUNNER.clone()
}

fn serialized<R>(
    cancel: &CancellationToken,
    work: impl FnOnce() -> Result<R, String>,
) -> Result<R, String> {
    let _guard = PREVIEW_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if cancel.is_cancelled() {
        return Err("This operation dialog is no longer active".into());
    }
    work()
}

/// `[true width, true height, thumbnail width, thumbnail height]` as little-endian
/// u32s followed by the PNG thumbnail of the session's `index`-th image.
/// True dimensions are EXIF-oriented, as the operation itself sees them.
#[tauri::command(async)]
pub fn operation_image_preview(
    window: WebviewWindow,
    state: State<'_, OperationDialogState>,
    session: String,
    index: usize,
) -> Result<tauri::ipc::Response, String> {
    if index >= MAX_PREVIEW_IMAGES {
        return Err("Only the first images are previewed".into());
    }
    let (op, file, cancel) = preview_source(&state, &window, &session, index)?;
    if !matches!(
        op,
        OperationId::Resize | OperationId::Crop | OperationId::Rotate
    ) || file.kind != FileKind::Image
    {
        return Err("This operation has no image preview".into());
    }
    serialized(&cancel, || image_thumbnail(&file.path, &cancel)).map(tauri::ipc::Response::new)
}

fn image_thumbnail(path: &Path, cancel: &CancellationToken) -> Result<Vec<u8>, String> {
    // SVG and formats needing external decoders have no in-process preview.
    let image = entropy_engine::image_backend::load_image_with_limits(path, None, cancel)
        .map_err(|error| error.to_string())?;
    let (width, height) = (image.width(), image.height());
    let thumb = image.thumbnail(THUMBNAIL_EDGE, THUMBNAIL_EDGE).to_rgba8();
    let mut bytes = Vec::with_capacity(16 + thumb.len() / 2);
    for value in [width, height, thumb.width(), thumb.height()] {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    let mut png = Cursor::new(bytes);
    png.set_position(16);
    thumb
        .write_to(&mut png, image::ImageFormat::Png)
        .map_err(|error| error.to_string())?;
    Ok(png.into_inner())
}

/// Duration and picture presence of the session's first file.
#[derive(Debug, Serialize)]
pub struct MediaInfo {
    duration_ms: u64,
    has_video: bool,
}

fn media_source(
    state: &OperationDialogState,
    window: &WebviewWindow,
    session: &str,
) -> Result<(entropy_core::detection::DetectedFile, CancellationToken), String> {
    let (op, file, cancel) = preview_source(state, window, session, 0)?;
    let media = matches!(file.kind, FileKind::Video | FileKind::Audio);
    if !matches!(op, OperationId::Trim | OperationId::ExtractFrames) || !media {
        return Err("This operation has no media preview".into());
    }
    Ok((file, cancel))
}

#[tauri::command(async)]
pub fn operation_media_info(
    window: WebviewWindow,
    state: State<'_, OperationDialogState>,
    session: String,
) -> Result<MediaInfo, String> {
    let (file, cancel) = media_source(&state, &window, &session)?;
    let runner = runner()?;
    serialized(&cancel, || {
        entropy_engine::media::probe_preview(&runner, &file.path, &cancel)
            .map(|info| MediaInfo {
                duration_ms: info.duration_ms,
                has_video: info.has_video,
            })
            .map_err(|error| error.to_string())
    })
}

/// One JPEG frame of the session's first file at `time_ms`.
#[tauri::command(async)]
pub fn operation_media_frame(
    window: WebviewWindow,
    state: State<'_, OperationDialogState>,
    session: String,
    time_ms: u64,
) -> Result<tauri::ipc::Response, String> {
    let (file, cancel) = media_source(&state, &window, &session)?;
    if file.kind != FileKind::Video {
        return Err("Audio has no picture to preview".into());
    }
    let runner = runner()?;
    serialized(&cancel, || {
        entropy_engine::media::preview_frame(&runner, &file.path, time_ms, &cancel)
            .map_err(|error| error.to_string())
    })
    .map(tauri::ipc::Response::new)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thumbnail_header_reports_true_and_preview_dimensions() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wide.png");
        image::RgbImage::from_pixel(1000, 500, image::Rgb([10, 20, 30]))
            .save(&path)
            .unwrap();
        let bytes = image_thumbnail(&path, &CancellationToken::new()).unwrap();
        let word = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
        assert_eq!((word(0), word(4)), (1000, 500));
        assert_eq!((word(8), word(12)), (320, 160));
        let thumb =
            image::load_from_memory_with_format(&bytes[16..], image::ImageFormat::Png).unwrap();
        assert_eq!((thumb.width(), thumb.height()), (320, 160));
    }
}
