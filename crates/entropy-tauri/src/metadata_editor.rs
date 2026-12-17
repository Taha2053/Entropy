// SPDX-License-Identifier: AGPL-3.0-or-later
//! Native "Edit Metadata" dialog session.
//!
//! Rust owns the selected paths and every
//! decision; the dedicated `metadata` WebView only receives an opaque session
//! id plus display metadata (labels, prefilled values) and returns the edited
//! text of the fields it was shown. There is at most one pending session.
//! Cancelling, closing the window or a successful submit revokes it; a failed
//! submit keeps the session so the form stays intact.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use entropy_core::capabilities::OperationId;
use entropy_core::detection::{DetectedFile, FileKind};
use entropy_core::jobs::{JobId, JobRequest, MetadataFields, OperationOptions};
use serde::{Deserialize, Serialize};
use tauri::{
    AppHandle, Manager, State, WebviewUrl, WebviewWindow, WebviewWindowBuilder, WindowEvent,
};

use crate::actions;
use crate::state::AppState;
use crate::tool_window::{SubmittedJob, WindowGate};

/// Label of the dedicated dialog window.
pub const LABEL: &str = "metadata";
/// Page the dialog window loads (a Vite entry next to `index.html`).
const URL: &str = "metadata.html";

/// Editable descriptive field; the wire name is the lowercase variant name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Field {
    Title,
    Author,
    Description,
    Copyright,
    Album,
    Date,
}

impl Field {
    fn label(self, kind: FileKind) -> &'static str {
        match (self, kind) {
            (Field::Title, _) => "Title",
            (Field::Author, FileKind::Audio | FileKind::Video) => "Artist",
            (Field::Author, _) => "Author",
            (Field::Description, FileKind::Pdf) => "Subject",
            (Field::Description, FileKind::Audio | FileKind::Video) => "Comment",
            (Field::Description, _) => "Description",
            (Field::Copyright, _) => "Copyright",
            (Field::Album, _) => "Album",
            (Field::Date, _) => "Date",
        }
    }

    fn hint(self) -> Option<&'static str> {
        (self == Field::Date).then_some("For example 2026-11-15")
    }

    fn slot(self, fields: &mut MetadataFields) -> &mut Option<String> {
        match self {
            Field::Title => &mut fields.title,
            Field::Author => &mut fields.author,
            Field::Description => &mut fields.description,
            Field::Copyright => &mut fields.copyright,
            Field::Album => &mut fields.album,
            Field::Date => &mut fields.date,
        }
    }
}

/// Fields each file kind can actually store.
fn fields_for(kind: FileKind) -> &'static [Field] {
    match kind {
        FileKind::Image => &[
            Field::Description,
            Field::Author,
            Field::Copyright,
            Field::Date,
        ],
        FileKind::Pdf => &[Field::Title, Field::Author, Field::Description],
        FileKind::Audio => &[
            Field::Title,
            Field::Author,
            Field::Album,
            Field::Date,
            Field::Description,
            Field::Copyright,
        ],
        _ => &[
            Field::Title,
            Field::Author,
            Field::Date,
            Field::Description,
            Field::Copyright,
        ],
    }
}

fn current_values(file: &DetectedFile) -> MetadataFields {
    match file.kind {
        FileKind::Image => entropy_engine::image_backend::read_image_metadata(&file.path),
        FileKind::Pdf => entropy_engine::pdf::read_pdf_metadata(&file.path),
        _ => MetadataFields::default(),
    }
}

/// Whether every file can take metadata edits through one backend.
pub fn supports(files: &[DetectedFile]) -> bool {
    let Some(first) = files.first() else {
        return false;
    };
    files.iter().all(|f| f.kind == first.kind)
        && matches!(
            first.kind,
            FileKind::Image | FileKind::Pdf | FileKind::Audio | FileKind::Video
        )
        && files.iter().all(|f| !is_unsupported_image(&f.path, f.kind))
}

fn is_unsupported_image(path: &Path, kind: FileKind) -> bool {
    kind == FileKind::Image
        && !path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
            matches!(
                e.to_ascii_lowercase().as_str(),
                "jpg" | "jpeg" | "png" | "tif" | "tiff"
            )
        })
}

/// The one pending editor. Paths never leave Rust.
struct Session {
    id: String,
    paths: Vec<PathBuf>,
    kind: FileKind,
    heading: String,
    many: bool,
    /// Prefilled value per displayed field (empty for batches).
    originals: Vec<(Field, String)>,
    /// The renderer loaded its payload and showed the window.
    ready: bool,
    /// A submit is in flight; a second one is rejected.
    submitting: bool,
}

/// Native managed state: at most one pending metadata session.
#[derive(Default)]
pub struct MetadataEditorState {
    session: Mutex<Option<Session>>,
    window: WindowGate,
    pub(crate) job: SubmittedJob,
}

impl MetadataEditorState {
    /// Drop the session only if it is still `id`.
    fn revoke(&self, id: &str) {
        let mut session = self.session.lock().expect("metadata session lock");
        if session.as_ref().is_some_and(|s| s.id == id) {
            *session = None;
        }
    }
}

/// One displayed field.
#[derive(Debug, Clone, Serialize)]
pub struct FieldView {
    key: Field,
    label: &'static str,
    value: String,
    hint: Option<&'static str>,
}

/// Display metadata for the form; never contains a path.
#[derive(Debug, Clone, Serialize)]
pub struct MetadataPayload {
    session: String,
    heading: String,
    description: &'static str,
    many: bool,
    max_chars: usize,
    fields: Vec<FieldView>,
}

/// One edited field returned by the form.
#[derive(Debug, Clone, Deserialize)]
pub struct FieldInput {
    key: Field,
    value: String,
}

/// Changed fields only: unchanged stay `None`, a changed empty value is
/// `Some("")` (removes the tag), a changed non-empty value sets it. A batch
/// never clears values.
fn collect_changes(
    originals: &[(Field, String)],
    many: bool,
    inputs: &[FieldInput],
) -> Result<MetadataFields, String> {
    if inputs.len() > originals.len() {
        return Err("Unexpected metadata fields".into());
    }
    let mut fields = MetadataFields::default();
    let mut seen: Vec<Field> = Vec::with_capacity(inputs.len());
    for input in inputs {
        let Some((_, original)) = originals.iter().find(|(field, _)| *field == input.key) else {
            return Err("Unexpected metadata field".into());
        };
        if seen.contains(&input.key) {
            return Err("Duplicate metadata field".into());
        }
        seen.push(input.key);
        let text = input.value.trim();
        if text.chars().count() > MetadataFields::MAX_CHARS {
            return Err(format!(
                "Values can be at most {} characters",
                MetadataFields::MAX_CHARS
            ));
        }
        if text != original && !(many && text.is_empty()) {
            *input.key.slot(&mut fields) = Some(text.to_owned());
        }
    }
    if fields.values().iter().all(|value| value.is_none()) {
        return Err("Change at least one field before saving".into());
    }
    Ok(fields)
}

/// Open the editor for a complete, validated selection. Returns an error if
/// the selection is unsupported or metadata is being saved; window
/// construction failures are reported through the status channel.
pub fn open(app: &AppHandle, paths: &[PathBuf], detected: &[DetectedFile]) -> Result<(), String> {
    if paths.is_empty() || detected.len() != paths.len() || !supports(detected) {
        return Err("Edit metadata is not available for this selection".into());
    }
    entropy_desktop::desktop_trigger::paths::validate_local_paths(paths)
        .map_err(|error| error.to_string())?;
    if paths
        .iter()
        .zip(detected)
        .any(|(path, file)| path != &file.path)
    {
        return Err("The detected metadata selection no longer matches its files".into());
    }
    let state = app.state::<MetadataEditorState>();
    let id = JobId::new().as_uuid().to_string();
    let many = detected.len() > 1;
    state.job.replace(
        app,
        LABEL,
        &state.session,
        |current| current.submitting.then_some("Edit Metadata"),
        || Session {
            id: id.clone(),
            paths: paths.to_vec(),
            kind: detected[0].kind,
            heading: match detected {
                [file] => file
                    .path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                many => format!("{} files", many.len()),
            },
            many,
            originals: Vec::new(),
            ready: false,
            submitting: false,
        },
    )?;

    // Reading current values and constructing the WebView both happen on a
    // worker: WebView2 creation inside an event callback can deadlock.
    let first = detected[0].clone();
    let handle = app.clone();
    let worker_id = id.clone();
    let started = std::thread::Builder::new()
        .name("entropy-metadata-window".into())
        .spawn(move || {
            let state = handle.state::<MetadataEditorState>();
            if let Err(error) = state.window.build(
                &handle,
                LABEL,
                &worker_id,
                || {
                    state
                        .session
                        .lock()
                        .expect("metadata session lock")
                        .as_ref()
                        .is_some_and(|s| s.id == worker_id)
                },
                || build_window(&handle, &worker_id, &first, many),
            ) {
                state.revoke(&worker_id);
                actions::status_error(
                    &handle,
                    &format!("Could not open the metadata editor: {error}"),
                );
            }
        });
    if let Err(error) = started {
        state.revoke(&id);
        return Err(format!("Could not open the metadata editor: {error}"));
    }
    Ok(())
}

fn build_window(app: &AppHandle, id: &str, first: &DetectedFile, many: bool) -> Result<(), String> {
    let kind = first.kind;
    let mut current = if many {
        MetadataFields::default()
    } else {
        current_values(first)
    };
    let originals: Vec<(Field, String)> = fields_for(kind)
        .iter()
        .map(|&field| (field, field.slot(&mut current).clone().unwrap_or_default()))
        .collect();
    {
        let state = app.state::<MetadataEditorState>();
        let mut session = state.session.lock().expect("metadata session lock");
        match session.as_mut() {
            Some(session) if session.id == id => session.originals = originals,
            // Cancelled before the window existed.
            _ => return Ok(()),
        }
    }

    let window = WebviewWindowBuilder::new(app, LABEL, WebviewUrl::App(URL.into()))
        .title("Edit Metadata")
        .inner_size(480.0, 560.0)
        .min_inner_size(400.0, 360.0)
        .decorations(false)
        .transparent(true)
        .shadow(true)
        .minimizable(false)
        .maximizable(false)
        .center()
        .visible(false)
        .build()
        .map_err(|error| error.to_string())?;

    let (handle, window_session) = (app.clone(), id.to_owned());
    window.on_window_event(move |event| {
        if matches!(event, WindowEvent::Destroyed) {
            handle
                .state::<MetadataEditorState>()
                .revoke(&window_session);
        }
    });
    // Revoked while the window was being created.
    let still_pending = app
        .state::<MetadataEditorState>()
        .session
        .lock()
        .expect("metadata session lock")
        .as_ref()
        .is_some_and(|session| session.id == id);
    if !still_pending {
        let _ = window.destroy();
    }
    Ok(())
}

fn require_window(window: &WebviewWindow) -> Result<(), String> {
    if window.label() == LABEL {
        Ok(())
    } else {
        Err("Metadata commands require the metadata window".into())
    }
}

/// Run `f` on the pending session if the caller window and session id match.
fn with_session<R>(
    state: &MetadataEditorState,
    window: &WebviewWindow,
    id: &str,
    f: impl FnOnce(&mut Session) -> Result<R, String>,
) -> Result<R, String> {
    require_window(window)?;
    let mut session = state.session.lock().expect("metadata session lock");
    match session.as_mut() {
        Some(session) if session.id == id => f(session),
        _ => Err("This metadata editor is no longer active".into()),
    }
}

/// Form contents and the opaque session id for the dialog that just loaded.
#[tauri::command]
pub fn metadata_payload(
    window: WebviewWindow,
    state: State<'_, MetadataEditorState>,
) -> Result<MetadataPayload, String> {
    require_window(&window)?;
    let session = state.session.lock().expect("metadata session lock");
    let session = session
        .as_ref()
        .filter(|session| state.window.owns(&session.id) && !session.originals.is_empty())
        .ok_or("No metadata editor is active")?;
    Ok(MetadataPayload {
        session: session.id.clone(),
        heading: session.heading.clone(),
        description: if session.many {
            "Filled fields are written to every selected file; empty ones are left unchanged."
        } else {
            "Change any field. Clearing a field removes it from the file."
        },
        many: session.many,
        max_chars: MetadataFields::MAX_CHARS,
        fields: session
            .originals
            .iter()
            .map(|(field, value)| FieldView {
                key: *field,
                label: field.label(session.kind),
                value: value.clone(),
                hint: field.hint(),
            })
            .collect(),
    })
}

/// The renderer rendered the form: reveal the window.
#[tauri::command]
pub fn metadata_ready(
    window: WebviewWindow,
    state: State<'_, MetadataEditorState>,
    session: String,
) -> Result<(), String> {
    with_session(&state, &window, &session, |session| {
        session.ready = true;
        Ok(())
    })?;
    crate::native_window::present(&window)
}

/// Revoke the session and close the window without submitting.
#[tauri::command]
pub fn metadata_cancel(
    window: WebviewWindow,
    state: State<'_, MetadataEditorState>,
    session: String,
) -> Result<(), String> {
    with_session(&state, &window, &session, |_| Ok(()))?;
    state.revoke(&session);
    let _ = window.close();
    Ok(())
}

/// Build the exact `EditMetadata` request from the changed fields and queue it.
/// Any error leaves the session and form intact.
#[tauri::command]
pub fn metadata_submit(
    app: AppHandle,
    window: WebviewWindow,
    state: State<'_, MetadataEditorState>,
    session: String,
    fields: Vec<FieldInput>,
) -> Result<(), String> {
    let request = with_session(&state, &window, &session, |current| {
        if !current.ready {
            return Err("The metadata editor is not ready".into());
        }
        if current.submitting {
            return Err("The metadata edit is already being submitted".into());
        }
        entropy_desktop::desktop_trigger::paths::validate_local_paths(&current.paths)
            .map_err(|error| error.to_string())?;
        let metadata = collect_changes(&current.originals, current.many, &fields)?;
        let options = OperationOptions::EditMetadata(metadata);
        let settings = app.state::<AppState>().settings();
        let request = JobRequest {
            id: JobId::new(),
            operation: OperationId::EditMetadata,
            inputs: current.paths.clone(),
            output: actions::output_spec(&settings, &options, false),
            options,
        };
        current.submitting = true;
        Ok(request)
    })?;

    // As in the other editors, a cancellation before admission must not
    // submit work after the session has been replaced.
    let mut slot = state.session.lock().expect("metadata session lock");
    let current = slot
        .as_mut()
        .filter(|s| s.id == session)
        .ok_or("This metadata editor is no longer active")?;
    if let Err(error) = state.job.submit(&app, request, "Edit Metadata") {
        current.submitting = false;
        return Err(error);
    }
    *slot = None;
    drop(slot);
    let _ = window.close();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn originals() -> Vec<(Field, String)> {
        vec![
            (Field::Description, "A photo".into()),
            (Field::Author, "Ada".into()),
            (Field::Date, String::new()),
        ]
    }

    fn input(key: Field, value: &str) -> FieldInput {
        FieldInput {
            key,
            value: value.into(),
        }
    }

    #[test]
    fn single_file_sends_only_changed_fields_and_clears_emptied_ones() {
        let fields = collect_changes(
            &originals(),
            false,
            &[
                input(Field::Description, "A photo"),
                input(Field::Author, "  "),
                input(Field::Date, " 2026-11-15 "),
            ],
        )
        .unwrap();
        assert_eq!(fields.description, None);
        assert_eq!(fields.author, Some(String::new()));
        assert_eq!(fields.date.as_deref(), Some("2026-11-15"));
        assert_eq!(fields.copyright, None);
    }

    #[test]
    fn batch_never_clears_and_requires_a_change() {
        let batch = vec![
            (Field::Title, String::new()),
            (Field::Author, String::new()),
        ];
        let fields = collect_changes(
            &batch,
            true,
            &[input(Field::Title, ""), input(Field::Author, "Grace")],
        )
        .unwrap();
        assert_eq!(fields.title, None);
        assert_eq!(fields.author.as_deref(), Some("Grace"));
        assert!(collect_changes(&batch, true, &[input(Field::Title, " ")]).is_err());
        assert!(collect_changes(&originals(), false, &[]).is_err());
    }

    #[test]
    fn rejects_foreign_duplicate_and_oversized_fields() {
        assert!(collect_changes(&originals(), false, &[input(Field::Album, "x")]).is_err());
        assert!(
            collect_changes(
                &originals(),
                false,
                &[input(Field::Author, "a"), input(Field::Author, "b")]
            )
            .is_err()
        );
        let long = "x".repeat(MetadataFields::MAX_CHARS + 1);
        assert!(collect_changes(&originals(), false, &[input(Field::Author, &long)]).is_err());
    }
}
