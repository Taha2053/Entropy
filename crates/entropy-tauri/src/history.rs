// SPDX-License-Identifier: AGPL-3.0-or-later
//! Display-safe job events and native-owned output references. The renderer
//! requests a job ID/output index, never a filesystem path to open.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use entropy_core::jobs::{JobId, JobProgress, JobResult, JobStatus};
use entropy_desktop::processing::Event;
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, WebviewWindow};

use crate::state::AppState;

#[derive(Default)]
struct OutputIndex {
    paths: HashMap<JobId, Vec<PathBuf>>,
    order: VecDeque<JobId>,
}

impl OutputIndex {
    fn trim(&mut self, limit: usize) {
        while self.paths.len() > limit.clamp(1, 100_000) {
            if let Some(id) = self.order.pop_front() {
                self.paths.remove(&id);
            }
        }
    }

    fn remember(&mut self, id: JobId, paths: Vec<PathBuf>, limit: usize) {
        if self.paths.insert(id, paths).is_none() {
            self.order.push_back(id);
        }
        self.trim(limit);
    }

    fn output(&mut self, id: JobId, index: usize, limit: usize) -> Result<PathBuf, String> {
        self.trim(limit);
        self.paths
            .get(&id)
            .and_then(|paths| paths.get(index))
            .cloned()
            .ok_or_else(|| {
                "This output is no longer available in history; refresh the job list".into()
            })
    }
}

#[derive(Default)]
pub struct HistoryState {
    outputs: Mutex<OutputIndex>,
}

#[derive(Serialize)]
struct DisplayedResult {
    id: JobId,
    status: JobStatus,
    outputs: Vec<String>,
    errors: Vec<DisplayedError>,
    duration_ms: u64,
    size_delta: Option<i64>,
}

#[derive(Serialize)]
enum DisplayedError {
    Error { message: String },
}

#[derive(Serialize)]
enum DisplayedEvent {
    Queued(JobId),
    Progress(JobId, JobProgress),
    Finished(DisplayedResult),
    History(Vec<DisplayedResult>),
    Fatal(String),
}

fn display_result(result: JobResult, outputs: &mut OutputIndex, limit: usize) -> DisplayedResult {
    let display = DisplayedResult {
        id: result.id,
        status: result.status,
        outputs: result
            .outputs
            .iter()
            .map(|path| path.display().to_string())
            .collect(),
        errors: result
            .errors
            .into_iter()
            .map(|error| DisplayedError::Error {
                message: error.to_string(),
            })
            .collect(),
        duration_ms: result.duration_ms,
        size_delta: result.size_delta,
    };
    outputs.remember(result.id, result.outputs, limit);
    display
}

fn history_limit(app: &AppHandle) -> usize {
    app.state::<AppState>()
        .settings
        .lock()
        .expect("settings lock")
        .history_limit as usize
}

pub fn publish(app: &AppHandle, event: Event) {
    let displayed = match event {
        Event::Queued(id) => DisplayedEvent::Queued(id),
        Event::Progress(id, progress) => DisplayedEvent::Progress(id, progress),
        Event::Finished(result) => {
            // Completed, failed and cancelled jobs all arrive here.
            crate::tool_window::job_finished(app, result.id);
            let limit = history_limit(app);
            let state = app.state::<HistoryState>();
            let mut outputs = state.outputs.lock().expect("history outputs lock");
            DisplayedEvent::Finished(display_result(result, &mut outputs, limit))
        }
        Event::History(results) => {
            let limit = history_limit(app);
            let state = app.state::<HistoryState>();
            let mut outputs = state.outputs.lock().expect("history outputs lock");
            DisplayedEvent::History(
                results
                    .into_iter()
                    .map(|result| display_result(result, &mut outputs, limit))
                    .collect(),
            )
        }
        Event::Fatal(message) => DisplayedEvent::Fatal(message),
    };
    if let Err(error) = app.emit("processing:event", &displayed) {
        crate::actions::status_error(app, &format!("Could not update job history: {error}"));
    }
}

pub fn clear(app: &AppHandle) {
    *app.state::<HistoryState>()
        .outputs
        .lock()
        .expect("history outputs lock") = OutputIndex::default();
}

#[tauri::command]
pub async fn open_job_output(window: WebviewWindow, id: JobId, index: usize) -> Result<(), String> {
    if window.label() != "main" {
        return Err("history output commands require the main window".into());
    }
    let app = window.app_handle();
    let limit = history_limit(app);
    let path = app
        .state::<HistoryState>()
        .outputs
        .lock()
        .expect("history outputs lock")
        .output(id, index, limit)?;
    let path = tauri::async_runtime::spawn_blocking(move || {
        entropy_desktop::desktop_trigger::paths::validate_local_paths(&[path])
            .map(|mut paths| paths.remove(0))
            .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())??;
    let (sender, mut receiver) = tauri::async_runtime::channel(1);
    window
        .run_on_main_thread(move || {
            let result = open_path(&path);
            let _ = sender.try_send(result);
        })
        .map_err(|error| error.to_string())?;
    receiver.recv().await.ok_or("The output opener stopped")?
}

#[cfg(target_os = "linux")]
fn open_path(path: &Path) -> Result<(), String> {
    use gtk::gio::{self, prelude::FileExt};
    gio::AppInfo::launch_default_for_uri(
        &gio::File::for_path(path).uri(),
        None::<&gio::AppLaunchContext>,
    )
    .map_err(|error| format!("Could not open output: {error}"))
}

#[cfg(windows)]
fn open_path(path: &Path) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use windows::core::{PCWSTR, w};
    let path: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: the validated native path is NUL-terminated and remains live for
    // ShellExecuteW. This opens the OS file association, not a command shell.
    let result = unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(path.as_ptr()),
            None,
            None,
            SW_SHOWNORMAL,
        )
    };
    if result.0 as isize <= 32 {
        Err(format!(
            "Could not open output (Windows error {})",
            result.0 as isize
        ))
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expired_or_invalid_references_never_select_another_output() {
        let first = JobId::new();
        let second = JobId::new();
        let mut outputs = OutputIndex::default();
        outputs.remember(first, vec![PathBuf::from("/outputs/first")], 1);
        outputs.remember(second, vec![PathBuf::from("/outputs/second")], 1);
        assert!(outputs.output(first, 0, 1).is_err());
        assert!(outputs.output(second, usize::MAX, 1).is_err());
        assert_eq!(
            outputs.output(second, 0, 1).unwrap(),
            Path::new("/outputs/second")
        );
    }

    #[cfg(unix)]
    #[test]
    fn lossy_display_names_do_not_alias_native_output_references() {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;
        let raw = PathBuf::from(OsString::from_vec(b"/outputs/file-\xff.png".to_vec()));
        let lookalike = PathBuf::from("/outputs/file-\u{fffd}.png");
        assert_eq!(raw.display().to_string(), lookalike.display().to_string());
        let id = JobId::new();
        let mut outputs = OutputIndex::default();
        let displayed = display_result(
            JobResult {
                id,
                status: JobStatus::Completed,
                outputs: vec![raw.clone(), lookalike.clone()],
                errors: vec![],
                duration_ms: 0,
                size_delta: None,
            },
            &mut outputs,
            4,
        );
        let delivered: serde_json::Value =
            serde_json::from_slice(&serde_json::to_vec(&displayed).unwrap()).unwrap();
        assert_eq!(delivered["outputs"][0], delivered["outputs"][1]);
        assert_ne!(outputs.output(id, 0, 4).unwrap(), lookalike);
        assert_eq!(outputs.output(id, 0, 4).unwrap(), raw);
        assert_eq!(outputs.output(id, 1, 4).unwrap(), lookalike);
    }
}
