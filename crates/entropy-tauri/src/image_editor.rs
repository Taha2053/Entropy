// SPDX-License-Identifier: AGPL-3.0-or-later
//! Native single-image Crop / Resize / Rotate editor session.
//!
//! Port of the GTK visual editor (`entropy-app/src/image_editor.rs`). Rust
//! owns the selected file and every decision: it decodes the image with the
//! engine's bounded, EXIF-orienting loader, keeps the *true oriented*
//! dimensions, and hands the dedicated `image-editor` WebView only an opaque
//! session id, display metadata and a downscaled RGBA preview (longest edge
//! [`PREVIEW_MAX`]) through a session-checked command. The renderer returns a
//! typed [`EditInput`] in true-image pixels, which is validated here and
//! turned into the same [`OperationOptions`] the GTK editor produced.
//!
//! A preview that cannot be decoded (HEIC/AVIF need external engines) falls
//! back to the numeric operation dialog, exactly like the GTK path. There is
//! at most one pending session; cancel, close or a successful submit revoke
//! it, a failed submit keeps it so the form stays intact.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use entropy_core::capabilities::OperationId;
use entropy_core::detection::{DetectedFile, FileKind, detect_paths};
use entropy_core::jobs::{
    CropOptions, JobId, JobRequest, OperationOptions, ResizeOptions, RotateAngle, RotateOptions,
    validate_request,
};
use serde::{Deserialize, Serialize};
use tauri::{
    AppHandle, Manager, State, WebviewUrl, WebviewWindow, WebviewWindowBuilder, WindowEvent,
};
use tokio_util::sync::CancellationToken;

use crate::actions;
use crate::operation_dialogs;
use crate::state::AppState;

/// Label of the dedicated editor window.
pub const LABEL: &str = "image-editor";
/// Page the editor window loads (a Vite entry next to `index.html`).
const URL: &str = "image-editor.html";
/// A window whose renderer never announces readiness is torn down after this.
const READY_TIMEOUT: Duration = Duration::from_secs(15);
/// Longest preview edge; the full image is never sent to the UI.
const PREVIEW_MAX: u32 = 1400;
/// The GTK resize spin buttons allowed up to four times the original edge.
const RESIZE_MAX_FACTOR: u32 = 4;

/// Which of the three edits the editor performs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Crop,
    Resize,
    Rotate,
}

impl Mode {
    fn from_operation(op: OperationId) -> Option<Self> {
        match op {
            OperationId::Crop => Some(Self::Crop),
            OperationId::Resize => Some(Self::Resize),
            OperationId::Rotate => Some(Self::Rotate),
            _ => None,
        }
    }

    fn operation(self) -> OperationId {
        match self {
            Self::Crop => OperationId::Crop,
            Self::Resize => OperationId::Resize,
            Self::Rotate => OperationId::Rotate,
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::Crop => "Crop",
            Self::Resize => "Resize",
            Self::Rotate => "Rotate",
        }
    }
}

/// The edit the user chose, in true (EXIF-oriented) image pixels. Rust
/// validates it again against the dimensions it decoded itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(tag = "mode", rename_all = "lowercase")]
pub enum EditInput {
    Crop {
        x: u32,
        y: u32,
        width: u32,
        height: u32,
    },
    Resize {
        width: u32,
        height: u32,
    },
    /// Quarter turns clockwise (1-3).
    Rotate {
        turns: u8,
    },
}

impl EditInput {
    fn mode(&self) -> Mode {
        match self {
            Self::Crop { .. } => Mode::Crop,
            Self::Resize { .. } => Mode::Resize,
            Self::Rotate { .. } => Mode::Rotate,
        }
    }
}

/// Decoded preview plus the true oriented dimensions.
struct Loaded {
    width: u32,
    height: u32,
    preview_width: u32,
    preview_height: u32,
    /// Straight (non-premultiplied) RGBA, `preview_width * preview_height * 4`.
    pixels: Arc<Vec<u8>>,
}

/// The one pending editor. The path never leaves Rust.
struct Session {
    id: String,
    mode: Mode,
    file: DetectedFile,
    loaded: Option<Loaded>,
    /// The renderer rendered the editor and the window was revealed.
    ready: bool,
    /// A submit is in flight; a second one is rejected.
    submitting: bool,
    /// Dropping this sender wakes the readiness watchdog immediately.
    ready_cancel: Option<mpsc::Sender<()>>,
    /// Stops a still-running decode when the session is revoked.
    cancel: CancellationToken,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

/// Native managed state: at most one pending image-editor session.
#[derive(Default)]
pub struct ImageEditorState {
    session: Mutex<Option<Session>>,
}

impl ImageEditorState {
    /// Drop the session only if it is still `id`.
    pub(crate) fn revoke(&self, id: &str) {
        let mut session = self.session.lock().expect("image editor session lock");
        if session.as_ref().is_some_and(|s| s.id == id) {
            *session = None;
        }
    }

    fn is_pending(&self, id: &str) -> bool {
        self.session
            .lock()
            .expect("image editor session lock")
            .as_ref()
            .is_some_and(|session| session.id == id)
    }
}

/// Display metadata for the editor; never contains a path.
#[derive(Debug, Clone, Serialize)]
pub struct ImagePayload {
    session: String,
    mode: Mode,
    title: &'static str,
    /// True oriented image size: what crop/resize numbers refer to.
    width: u32,
    height: u32,
    /// Size of the RGBA buffer returned by `image_editor_preview`.
    preview_width: u32,
    preview_height: u32,
}

/// Whether this selection is one raster image the visual editor can show.
/// Everything else (several files, SVG, non-images) uses the numeric dialog.
pub fn supports(paths: &[PathBuf], detected: &[DetectedFile], op: OperationId) -> bool {
    Mode::from_operation(op).is_some()
        && matches!(
            (paths, detected),
            ([path], [file])
                if path == &file.path
                    && file.kind == FileKind::Image
                    && file.mime != "image/svg+xml"
        )
}

/// Decode `path` for preview. Fails for formats needing external engines
/// (HEIC/AVIF); callers then fall back to the numeric dialog.
fn load_preview(path: &Path, cancel: &CancellationToken) -> Result<Loaded, String> {
    let image = entropy_engine::image_backend::load_image_with_limits(path, None, cancel)
        .map_err(|error| error.to_string())?;
    let (width, height) = (image.width(), image.height());
    let thumb = if width.max(height) > PREVIEW_MAX {
        image.thumbnail(PREVIEW_MAX, PREVIEW_MAX)
    } else {
        image
    }
    .to_rgba8();
    let (preview_width, preview_height) = thumb.dimensions();
    Ok(Loaded {
        width,
        height,
        preview_width,
        preview_height,
        pixels: Arc::new(thumb.into_raw()),
    })
}

/// Open the visual editor for one raster image.
///
/// Returns an error if the selection is not exactly one decodable-format
/// raster image (use [`supports`] to route to the numeric dialog) or an
/// editor is already pending. Decoding and window construction run on a
/// worker; if the preview cannot be decoded the numeric operation dialog
/// opens instead (so `Ok` means "an editor surface is on its way"). Failures
/// after this point are reported through the status channel.
pub fn open(
    app: &AppHandle,
    paths: &[PathBuf],
    detected: &[DetectedFile],
    op: OperationId,
) -> Result<(), String> {
    if !supports(paths, detected, op) {
        return Err("The image editor needs exactly one raster image".into());
    }
    entropy_desktop::desktop_trigger::paths::validate_local_paths(paths)
        .map_err(|error| error.to_string())?;
    let mode = Mode::from_operation(op).expect("supports() checked the operation");
    let file = detected[0].clone();

    let state = app.state::<ImageEditorState>();
    let id = JobId::new().as_uuid().to_string();
    let cancel = CancellationToken::new();
    {
        let mut session = state.session.lock().expect("image editor session lock");
        if let Some(current) = session.as_ref() {
            let ready = current.ready;
            drop(session);
            if ready && let Some(window) = app.get_webview_window(LABEL) {
                let _ = crate::native_window::present(&window);
            }
            return Err("Finish or cancel the open image editor first".into());
        }
        if app.get_webview_window(LABEL).is_some() {
            return Err("The image editor is still closing; try again".into());
        }
        *session = Some(Session {
            id: id.clone(),
            mode,
            file: file.clone(),
            loaded: None,
            ready: false,
            submitting: false,
            ready_cancel: None,
            cancel: cancel.clone(),
        });
    }

    // Decoding and WebView construction both happen on a worker: WebView2
    // creation inside an event callback can deadlock.
    let handle = app.clone();
    let worker_id = id.clone();
    let started = std::thread::Builder::new()
        .name("entropy-image-editor-window".into())
        .spawn(move || prepare(&handle, &worker_id, mode, &file, &cancel));
    if let Err(error) = started {
        state.revoke(&id);
        return Err(format!("Could not open the image editor: {error}"));
    }
    Ok(())
}

/// Worker: decode, then build the window, or fall back to the numeric dialog.
fn prepare(app: &AppHandle, id: &str, mode: Mode, file: &DetectedFile, cancel: &CancellationToken) {
    let state = app.state::<ImageEditorState>();
    let loaded = match load_preview(&file.path, cancel) {
        Ok(loaded) => loaded,
        Err(_) => {
            // Revoked while decoding: nothing to show.
            if !state.is_pending(id) {
                return;
            }
            state.revoke(id);
            let settings = app.state::<AppState>().settings();
            if let Err(error) = operation_dialogs::open(
                app,
                mode.operation(),
                std::slice::from_ref(file),
                &settings,
            ) {
                actions::status_error(app, &error);
            }
            return;
        }
    };
    {
        let mut session = state.session.lock().expect("image editor session lock");
        match session.as_mut() {
            Some(session) if session.id == id => session.loaded = Some(loaded),
            _ => return,
        }
    }
    if let Err(error) = build_window(app, id, mode) {
        state.revoke(id);
        actions::status_error(
            app,
            &format!("Could not open the {} editor: {error}", mode.title()),
        );
    }
}

fn build_window(app: &AppHandle, id: &str, mode: Mode) -> Result<(), String> {
    let window = WebviewWindowBuilder::new(app, LABEL, WebviewUrl::App(URL.into()))
        .title(mode.title())
        .inner_size(760.0, 620.0)
        .min_inner_size(600.0, 560.0)
        .decorations(false)
        .transparent(true)
        .shadow(true)
        .minimizable(false)
        .maximizable(false)
        .center()
        .visible(false)
        .build()
        .inspect(crate::native_window::initialize_material)
        .map_err(|error| error.to_string())?;

    // Native close, Escape-driven close and destruction all revoke the session.
    let (handle, window_session) = (app.clone(), id.to_owned());
    window.on_window_event(move |event| {
        if matches!(
            event,
            WindowEvent::CloseRequested { .. } | WindowEvent::Destroyed
        ) {
            handle.state::<ImageEditorState>().revoke(&window_session);
        }
    });

    // Revoked while the window was being created.
    if !app.state::<ImageEditorState>().is_pending(id) {
        let _ = window.destroy();
        return Ok(());
    }

    // Cancel the one readiness wait as soon as this session is ready or closed.
    let (cancel, cancelled) = mpsc::channel();
    {
        let state = app.state::<ImageEditorState>();
        let mut current = state.session.lock().expect("image editor session lock");
        let Some(current) = current.as_mut().filter(|s| s.id == id && !s.ready) else {
            return Ok(());
        };
        current.ready_cancel = Some(cancel);
    }
    let (handle, watched) = (app.clone(), id.to_owned());
    std::thread::Builder::new()
        .name("entropy-image-editor-watchdog".into())
        .spawn(move || {
            if cancelled.recv_timeout(READY_TIMEOUT) != Err(mpsc::RecvTimeoutError::Timeout) {
                return;
            }
            let window = handle.get_webview_window(LABEL);
            let state = handle.state::<ImageEditorState>();
            let mut current = state.session.lock().expect("image editor session lock");
            if current
                .as_ref()
                .is_some_and(|s| s.id == watched && !s.ready)
            {
                *current = None;
                drop(current);
                if let Some(window) = window {
                    let _ = window.destroy();
                }
                actions::status_error(&handle, "The image editor did not load");
            }
        })
        .map_err(|error| {
            let _ = window.destroy();
            format!("Could not watch the image editor: {error}")
        })?;
    Ok(())
}

fn require_window(window: &WebviewWindow) -> Result<(), String> {
    if window.label() == LABEL {
        Ok(())
    } else {
        Err("Image editor commands require the image editor window".into())
    }
}

/// Run `f` on the pending session if the caller window and session id match.
fn with_session<R>(
    state: &ImageEditorState,
    window: &WebviewWindow,
    id: &str,
    f: impl FnOnce(&mut Session) -> Result<R, String>,
) -> Result<R, String> {
    require_window(window)?;
    let mut session = state.session.lock().expect("image editor session lock");
    match session.as_mut() {
        Some(session) if session.id == id => f(session),
        _ => Err("This image editor is no longer active".into()),
    }
}

// ---------------------------------------------------------------------------
// Edit validation
// ---------------------------------------------------------------------------

/// Turn the renderer's edit into typed options. Mirrors the GTK apply rules:
/// a no-op edit is rejected, everything else must fit the true image.
fn build_options(
    mode: Mode,
    (width, height): (u32, u32),
    input: &EditInput,
) -> Result<OperationOptions, String> {
    if input.mode() != mode {
        return Err("The edit does not match this editor".into());
    }
    match *input {
        EditInput::Crop {
            x,
            y,
            width: w,
            height: h,
        } => {
            let fits = w >= 1
                && h >= 1
                && u64::from(x) + u64::from(w) <= u64::from(width)
                && u64::from(y) + u64::from(h) <= u64::from(height);
            if !fits {
                return Err("The crop box must stay inside the image".into());
            }
            if w == width && h == height {
                return Err("The crop box covers the whole image".into());
            }
            Ok(OperationOptions::Crop(CropOptions {
                x,
                y,
                width: w,
                height: h,
            }))
        }
        EditInput::Resize {
            width: w,
            height: h,
        } => {
            let max_w = width.saturating_mul(RESIZE_MAX_FACTOR);
            let max_h = height.saturating_mul(RESIZE_MAX_FACTOR);
            if !(1..=max_w).contains(&w) || !(1..=max_h).contains(&h) {
                return Err(format!(
                    "Width must be 1-{max_w} and height 1-{max_h} pixels"
                ));
            }
            if w == width && h == height {
                return Err("The size is unchanged".into());
            }
            Ok(OperationOptions::Resize(ResizeOptions {
                width: Some(w),
                height: Some(h),
                maintain_aspect: false,
            }))
        }
        EditInput::Rotate { turns } => {
            let angle = match turns {
                1 => RotateAngle::Cw90,
                2 => RotateAngle::Rotate180,
                3 => RotateAngle::Ccw90,
                0 => return Err("Rotate the image first".into()),
                _ => return Err("Rotation must be 1-3 quarter turns".into()),
            };
            Ok(OperationOptions::Rotate(RotateOptions { angle }))
        }
    }
}

/// Revalidate the local file and the detected kind, MIME and byte length.
fn original_unchanged(file: &DetectedFile) -> Result<(), String> {
    let paths = [file.path.clone()];
    entropy_desktop::desktop_trigger::paths::validate_local_paths(&paths)
        .map_err(|error| error.to_string())?;
    let (current, errors) = detect_paths(&paths);
    let unchanged = errors.is_empty()
        && matches!(
            current.as_slice(),
            [now] if now.path == file.path
                && now.kind == file.kind
                && now.mime == file.mime
                && now.size == file.size
        );
    if unchanged {
        Ok(())
    } else {
        Err("The image changed or is no longer readable; select it again".into())
    }
}

// ---------------------------------------------------------------------------
// Commands (image-editor window only)
// ---------------------------------------------------------------------------

/// Display metadata and the opaque session id for the editor that just loaded.
/// Safe to call again after a reload.
#[tauri::command]
pub fn image_editor_payload(
    window: WebviewWindow,
    state: State<'_, ImageEditorState>,
) -> Result<ImagePayload, String> {
    require_window(&window)?;
    let session = state.session.lock().expect("image editor session lock");
    let session = session.as_ref().ok_or("No image editor is active")?;
    let loaded = session
        .loaded
        .as_ref()
        .ok_or("The image preview is not ready")?;
    Ok(ImagePayload {
        session: session.id.clone(),
        mode: session.mode,
        title: session.mode.title(),
        width: loaded.width,
        height: loaded.height,
        preview_width: loaded.preview_width,
        preview_height: loaded.preview_height,
    })
}

/// The bounded RGBA preview (`preview_width * preview_height * 4` bytes of
/// straight alpha) of the session's own image. No path is ever exposed.
#[tauri::command(async)]
pub fn image_editor_preview(
    window: WebviewWindow,
    state: State<'_, ImageEditorState>,
    session: String,
) -> Result<tauri::ipc::Response, String> {
    let pixels = with_session(&state, &window, &session, |current| {
        current
            .loaded
            .as_ref()
            .map(|loaded| Arc::clone(&loaded.pixels))
            .ok_or_else(|| "The image preview is not ready".to_string())
    })?;
    Ok(tauri::ipc::Response::new(pixels.as_ref().clone()))
}

/// The renderer drew the themed editor: reveal the window.
#[tauri::command]
pub fn image_editor_ready(
    window: WebviewWindow,
    state: State<'_, ImageEditorState>,
    session: String,
) -> Result<(), String> {
    with_session(&state, &window, &session, |session| {
        session.ready = true;
        session.ready_cancel = None;
        Ok(())
    })?;
    crate::native_window::present(&window)
}

/// Revoke the session and close the window without submitting.
#[tauri::command]
pub fn image_editor_cancel(
    window: WebviewWindow,
    state: State<'_, ImageEditorState>,
    session: String,
) -> Result<(), String> {
    with_session(&state, &window, &session, |_| Ok(()))?;
    state.revoke(&session);
    let _ = window.close();
    Ok(())
}

/// Validate the edit, build the exact core request with the *current* output
/// settings and queue it. Any error (stale file, validation, queue
/// rejection) leaves the session and form intact so the user can retry.
#[tauri::command(async)]
pub fn image_editor_submit(
    app: AppHandle,
    window: WebviewWindow,
    state: State<'_, ImageEditorState>,
    session: String,
    input: EditInput,
) -> Result<(), String> {
    let (mode, file, dims) = with_session(&state, &window, &session, |current| {
        if !current.ready {
            return Err("The image editor is not ready".into());
        }
        if current.submitting {
            return Err("The edit is already being submitted".into());
        }
        let loaded = current
            .loaded
            .as_ref()
            .ok_or("The image preview is not ready")?;
        let dims = (loaded.width, loaded.height);
        current.submitting = true;
        Ok((current.mode, current.file.clone(), dims))
    })?;

    let result: Result<(), String> = (|| {
        original_unchanged(&file)?;
        let options = build_options(mode, dims, &input)?;
        let settings = app.state::<AppState>().settings();
        let request = JobRequest {
            id: JobId::new(),
            operation: mode.operation(),
            inputs: vec![file.path.clone()],
            output: actions::output_spec(&settings, &options, false),
            options,
        };
        let errors = validate_request(&request);
        if !errors.is_empty() {
            return Err(errors
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("\n"));
        }
        // Queue and revoke under one lock so a concurrent cancel cannot slip between.
        let mut current = state.session.lock().expect("image editor session lock");
        if !current.as_ref().is_some_and(|s| s.id == session) {
            return Err("This image editor is no longer active".to_string());
        }
        actions::submit_request(&app, request)?;
        *current = None;
        Ok(())
    })();

    match result {
        Ok(()) => {
            let _ = window.close();
            Ok(())
        }
        Err(error) => {
            let mut current = state.session.lock().expect("image editor session lock");
            if let Some(current) = current.as_mut().filter(|s| s.id == session) {
                current.submitting = false;
            }
            Err(error)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIMS: (u32, u32) = (200, 100);

    fn crop(x: u32, y: u32, width: u32, height: u32) -> EditInput {
        EditInput::Crop {
            x,
            y,
            width,
            height,
        }
    }

    #[test]
    fn crop_must_fit_the_oriented_image() {
        assert_eq!(
            build_options(Mode::Crop, DIMS, &crop(10, 20, 150, 80)).unwrap(),
            OperationOptions::Crop(CropOptions {
                x: 10,
                y: 20,
                width: 150,
                height: 80,
            })
        );
        assert!(build_options(Mode::Crop, DIMS, &crop(60, 0, 150, 50)).is_err());
        assert!(build_options(Mode::Crop, DIMS, &crop(0, 60, 50, 50)).is_err());
        assert!(build_options(Mode::Crop, DIMS, &crop(0, 0, 0, 50)).is_err());
        assert!(build_options(Mode::Crop, DIMS, &crop(u32::MAX, 0, 1, 1)).is_err());
        // The full image is a no-op, like GTK's disabled apply.
        assert!(build_options(Mode::Crop, DIMS, &crop(0, 0, 200, 100)).is_err());
    }

    #[test]
    fn resize_is_bounded_and_never_a_noop() {
        let resize = |width, height| EditInput::Resize { width, height };
        assert_eq!(
            build_options(Mode::Resize, DIMS, &resize(800, 400)).unwrap(),
            OperationOptions::Resize(ResizeOptions {
                width: Some(800),
                height: Some(400),
                maintain_aspect: false,
            })
        );
        assert!(build_options(Mode::Resize, DIMS, &resize(801, 400)).is_err());
        assert!(build_options(Mode::Resize, DIMS, &resize(0, 50)).is_err());
        assert!(build_options(Mode::Resize, DIMS, &resize(200, 100)).is_err());
    }

    #[test]
    fn rotate_maps_quarter_turns_clockwise() {
        let rotate = |turns| build_options(Mode::Rotate, DIMS, &EditInput::Rotate { turns });
        assert_eq!(
            rotate(1).unwrap(),
            OperationOptions::Rotate(RotateOptions {
                angle: RotateAngle::Cw90
            })
        );
        assert_eq!(
            rotate(2).unwrap(),
            OperationOptions::Rotate(RotateOptions {
                angle: RotateAngle::Rotate180
            })
        );
        assert_eq!(
            rotate(3).unwrap(),
            OperationOptions::Rotate(RotateOptions {
                angle: RotateAngle::Ccw90
            })
        );
        assert!(rotate(0).is_err());
        assert!(rotate(4).is_err());
    }

    #[test]
    fn edit_must_match_the_editor_mode() {
        assert!(build_options(Mode::Rotate, DIMS, &crop(0, 0, 10, 10)).is_err());
    }

    #[test]
    fn only_one_raster_image_uses_the_visual_editor() {
        let file = |kind, mime: &str| DetectedFile {
            path: PathBuf::from("/tmp/a.png"),
            kind,
            mime: mime.into(),
            size: 1,
        };
        let paths = [PathBuf::from("/tmp/a.png")];
        let png = [file(FileKind::Image, "image/png")];
        assert!(supports(&paths, &png, OperationId::Crop));
        assert!(!supports(&paths, &png, OperationId::Compress));
        assert!(!supports(
            &paths,
            &[file(FileKind::Image, "image/svg+xml")],
            OperationId::Crop
        ));
        assert!(!supports(
            &paths,
            &[file(FileKind::Video, "video/mp4")],
            OperationId::Crop
        ));
        let two = [paths[0].clone(), paths[0].clone()];
        assert!(!supports(
            &two,
            &[png[0].clone(), png[0].clone()],
            OperationId::Crop
        ));
    }
}
