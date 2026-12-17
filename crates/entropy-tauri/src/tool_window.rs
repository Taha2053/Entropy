// SPDX-License-Identifier: AGPL-3.0-or-later
//! A tool has one native window label. Only workers wait for that label; the
//! event loop must stay free to destroy the old window and create the new one.

use std::sync::{Mutex, mpsc};
use std::time::Duration;

use entropy_core::jobs::{JobId, JobRequest};
use tauri::{AppHandle, Listener, Manager};

use crate::{actions, image_editor, metadata_editor, operation_dialogs, state::AppState};

#[derive(Default)]
pub(crate) struct WindowGate {
    building: Mutex<()>,
    renderer: Mutex<String>,
}

impl WindowGate {
    /// Don't let the retiring renderer fetch its replacement's session ID.
    pub fn owns(&self, id: &str) -> bool {
        *self.renderer.lock().expect("tool renderer lock") == id
    }

    pub fn build(
        &self,
        app: &AppHandle,
        label: &str,
        id: &str,
        current: impl Fn() -> bool,
        build: impl FnOnce() -> Result<(), String>,
    ) -> Result<(), String> {
        let _guard = self.building.lock().expect("tool window lock");
        if !current() {
            return Ok(());
        }
        if let Some(old) = app.get_webview_window(label) {
            let (done, destroyed) = mpsc::channel();
            // Register with Tauri, not the native dispatcher: during a normal
            // close the OS window may already be gone while Tauri still owns
            // the label. Tauri emits this event after releasing the label.
            let listener = old.once("tauri://destroyed", move |_| {
                let _ = done.send(());
            });
            if app.get_webview_window(label).is_some() {
                old.destroy().map_err(|error| error.to_string())?;
                if destroyed.recv_timeout(Duration::from_secs(15)).is_err()
                    && app.get_webview_window(label).is_some()
                {
                    old.unlisten(listener);
                    return Err("The previous window did not close".into());
                }
            } else {
                old.unlisten(listener);
            }
        }
        if !current() {
            return Ok(());
        }
        id.clone_into(&mut self.renderer.lock().expect("tool renderer lock"));
        build()
    }
}

/// An accepted job outlives its dialog. Keep its guard independently of the
/// previews and renderer, which are revoked immediately on successful submit.
#[derive(Default)]
pub(crate) struct SubmittedJob(Mutex<Option<(JobId, &'static str)>>);

impl SubmittedJob {
    pub fn replace<S>(
        &self,
        app: &AppHandle,
        label: &str,
        slot: &Mutex<Option<S>>,
        submitting: impl FnOnce(&S) -> Option<&'static str>,
        create: impl FnOnce() -> S,
    ) -> Result<(), String> {
        let mut slot = slot.lock().expect("tool session lock");
        let mut job = self.0.lock().expect("submitted job lock");
        // A worker that stopped during initialization cannot send Finished.
        if job.is_some()
            && !app
                .state::<AppState>()
                .processing
                .lock()
                .expect("processing lock")
                .as_ref()
                .is_some_and(|service| service.is_running())
        {
            *job = None;
        }
        let result = replace_session(&mut slot, job.map(|(_, name)| name), submitting, create);
        drop(job);
        drop(slot);
        if result.is_err() {
            focus(app, label);
        }
        result
    }

    /// Hold the guard through admission so even an immediate failure or
    /// cancellation cannot be delivered before the ID is recorded.
    pub fn submit(
        &self,
        app: &AppHandle,
        request: JobRequest,
        name: &'static str,
    ) -> Result<(), String> {
        let mut job = self.0.lock().expect("submitted job lock");
        let id = request.id;
        actions::submit_request(app, request)?;
        *job = Some((id, name));
        Ok(())
    }

    fn finish(&self, id: JobId) {
        let mut job = self.0.lock().expect("submitted job lock");
        if job.is_some_and(|(pending, _)| pending == id) {
            *job = None;
        }
    }
}

pub(crate) fn job_finished(app: &AppHandle, id: JobId) {
    app.state::<operation_dialogs::OperationDialogState>()
        .job
        .finish(id);
    app.state::<image_editor::ImageEditorState>().job.finish(id);
    app.state::<metadata_editor::MetadataEditorState>()
        .job
        .finish(id);
}

pub(crate) fn focus(app: &AppHandle, label: &str) {
    if let Some(window) = app.get_webview_window(label) {
        let _ = crate::native_window::present(&window);
    }
}

fn replace_session<S>(
    slot: &mut Option<S>,
    submitted: Option<&str>,
    submitting: impl FnOnce(&S) -> Option<&'static str>,
    create: impl FnOnce() -> S,
) -> Result<(), String> {
    if let Some(name) = submitted.or_else(|| slot.as_ref().and_then(submitting)) {
        return Err(format!(
            "{name} is still running. Wait for it to finish before opening another file."
        ));
    }
    *slot = Some(create());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio_util::sync::CancellationToken;

    #[test]
    fn opening_replaces_the_preview_but_not_an_apply_in_progress() {
        let first = CancellationToken::new();
        let next = CancellationToken::new();
        let mut session = None;
        replace_session(&mut session, None, |_| None, || first.clone().drop_guard()).unwrap();
        assert!(!first.is_cancelled());
        replace_session(&mut session, None, |_| None, || next.clone().drop_guard()).unwrap();
        assert!(first.is_cancelled());
        let error = replace_session(
            &mut session,
            None,
            |_| Some("Crop"),
            || panic!("replaced a write"),
        )
        .unwrap_err();
        assert!(error.contains("Crop"));
        assert!(!next.is_cancelled());
    }

    #[test]
    fn submitted_job_blocks_reopening_until_its_own_terminal_event() {
        let id = JobId::new();
        let job = SubmittedJob(Mutex::new(Some((id, "Edit Metadata"))));
        let open = || {
            let mut slot = None;
            let name = job.0.lock().unwrap().map(|(_, name)| name);
            replace_session(&mut slot, name, |_| None, || "next")?;
            Ok::<_, String>(slot)
        };
        job.finish(JobId::new());
        assert!(open().unwrap_err().contains("Edit Metadata"));
        job.finish(id);
        assert_eq!(open().unwrap(), Some("next"));
    }
}
