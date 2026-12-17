// SPDX-License-Identifier: AGPL-3.0-or-later
//! Native Duplicate and Move for the wheel's file actions.
//!
//! The copy, move, staging and safety-budget algorithms are the shared
//! `entropy_desktop::file_ops` code. This module only
//! adds the Tauri frontend plumbing: the selection is validated and captured in
//! Rust, Move asks for its destination with the native folder picker (never a
//! renderer-supplied path), and the work runs on one bounded worker thread whose
//! outcome is reported through the status events.
//!
//! The picker is opened without a parent window and without presenting the
//! wheel or the main window: the dialog owns its own native surface.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, mpsc};

use entropy_core::capabilities::FileManagementAction;
use entropy_desktop::desktop_trigger::paths::validate_local_paths;
use entropy_desktop::file_ops::perform_file_action;
use tauri::{AppHandle, Manager};
#[cfg(not(target_os = "linux"))]
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_dialog::FilePath;

use crate::actions::{status_error, status_info};
use crate::state::AppState;

/// Queued file operations beyond the one running, as before.
const QUEUE_CAPACITY: usize = 16;

/// True while the Move folder picker is open.
static PICKER_ACTIVE: AtomicBool = AtomicBool::new(false);
const MOVE_TITLE: &str = "Choose move destination";

struct FileActionTask {
    app: AppHandle,
    action: FileManagementAction,
    paths: Vec<PathBuf>,
    output_directory: PathBuf,
}

/// The single worker's queue, or why the worker could not be started.
static FILE_ACTION_QUEUE: LazyLock<Result<mpsc::SyncSender<FileActionTask>, String>> =
    LazyLock::new(|| {
        let (sender, receiver) = mpsc::sync_channel::<FileActionTask>(QUEUE_CAPACITY);
        std::thread::Builder::new()
            .name("entropy-file-action-worker".to_string())
            .spawn(move || {
                while let Ok(task) = receiver.recv() {
                    match perform_file_action(task.action, &task.paths, &task.output_directory) {
                        Ok(message) => status_info(&task.app, &message),
                        Err(error) => status_error(&task.app, &error),
                    }
                }
            })
            .map_err(|error| format!("File action worker could not start: {error}"))?;
        Ok(sender)
    });

fn enqueue(task: FileActionTask) -> Result<(), String> {
    let queue = FILE_ACTION_QUEUE.as_ref().map_err(Clone::clone)?;
    queue.try_send(task).map_err(|error| match error {
        mpsc::TrySendError::Full(_) => "Too many active file operations; please wait".to_string(),
        mpsc::TrySendError::Disconnected(_) => "File action worker is unavailable".to_string(),
    })
}

/// Revalidate the selection as one local transaction and capture it.
fn validated(paths: &[PathBuf]) -> Result<Vec<PathBuf>, String> {
    validate_local_paths(paths).map_err(|error| error.to_string())
}

/// Duplicate every selected item beside its original.
///
/// Honors the saved output directory exactly as the settings define it (it must
/// be a real local directory when set). `Err` means nothing was started and the
/// caller reports it; the outcome of started work arrives as a status event.
pub fn duplicate(app: &AppHandle, paths: &[PathBuf]) -> Result<(), String> {
    let paths = validated(paths)?;
    let output_directory = PathBuf::from(app.state::<AppState>().settings().output_directory);
    status_info(app, "Preparing duplicate");
    enqueue(FileActionTask {
        app: app.clone(),
        action: FileManagementAction::Duplicate,
        paths,
        output_directory,
    })
}

/// Ask for a destination folder with the native picker, then move the
/// selection there.
///
/// The selection is validated and captured before the picker opens. Cancelling
/// changes nothing. `Err` means the picker was not opened (invalid selection,
/// or a picker already open) and the caller reports it; every later outcome
/// arrives as a status event.
pub fn start_move(app: &AppHandle, paths: &[PathBuf]) -> Result<(), String> {
    let paths = validated(paths)?;
    let guard = PickerGuard::acquire().inspect_err(|_| present_move_picker(app))?;
    let initial_directory = paths
        .first()
        .and_then(|path| path.parent())
        .map(PathBuf::from);
    let completion = MoveCompletion {
        app: app.clone(),
        paths,
        completed: false,
        _guard: guard,
    };
    status_info(app, MOVE_TITLE);
    pick_move_folder(app, initial_directory, completion)
}

#[cfg(not(target_os = "linux"))]
fn pick_move_folder(
    app: &AppHandle,
    initial_directory: Option<PathBuf>,
    completion: MoveCompletion,
) -> Result<(), String> {
    let mut dialog = app
        .dialog()
        .file()
        .set_title(MOVE_TITLE)
        .set_can_create_directories(true);
    if let Some(directory) = initial_directory {
        dialog = dialog.set_directory(directory);
    }
    dialog.pick_folder(move |folder| completion.finish(folder));
    Ok(())
}

#[cfg(target_os = "linux")]
fn pick_move_folder(
    app: &AppHandle,
    initial_directory: Option<PathBuf>,
    completion: MoveCompletion,
) -> Result<(), String> {
    let app_handle = app.clone();
    app.run_on_main_thread(move || {
        use gtk::prelude::*;
        use std::cell::RefCell;
        use std::rc::Rc;

        // A system folder chooser, not a new WebView or a visible wheel owner.
        // Holding a modifier does not give GDK an activation timestamp; present
        // this exact dialog using the same explicit-user activation as settings.
        let dialog = gtk::FileChooserDialog::with_buttons(
            Some(MOVE_TITLE),
            None::<&gtk::Window>,
            gtk::FileChooserAction::SelectFolder,
            &[
                ("_Cancel", gtk::ResponseType::Cancel),
                ("_Move", gtk::ResponseType::Accept),
            ],
        );
        dialog.set_local_only(true);
        dialog.set_create_folders(true);
        dialog.set_default_response(gtk::ResponseType::Accept);
        if let Some(directory) = initial_directory {
            dialog.set_current_folder(directory);
        }
        let pending = Rc::new(RefCell::new(Some(completion)));
        let response_pending = pending.clone();
        dialog.connect_response(move |dialog, response| {
            let completion = response_pending.borrow_mut().take();
            let Some(completion) = completion else { return };
            let selected = if response == gtk::ResponseType::Accept {
                dialog.filename().map(FilePath::Path)
            } else {
                None
            };
            // SAFETY: this chooser is owned on the GTK main thread. Its selected
            // path is captured; no child-widget references survive destruction.
            unsafe { dialog.destroy() };
            completion.finish(selected);
        });
        dialog.connect_destroy(move |_| {
            pending.borrow_mut().take();
        });
        dialog.show_all();
        if let Err(error) = crate::native_window::present_native(dialog.upcast_ref()) {
            crate::actions::status_error(&app_handle, &error);
            dialog.response(gtk::ResponseType::Cancel);
        }
    })
    .map_err(|error| error.to_string())
}

#[cfg(target_os = "linux")]
fn present_move_picker(app: &AppHandle) {
    let _ = app.run_on_main_thread(|| {
        use gtk::prelude::*;
        if let Some(dialog) = gtk::Window::list_toplevels()
            .into_iter()
            .filter_map(|window| window.downcast::<gtk::FileChooserDialog>().ok())
            .find(|dialog| dialog.title().as_deref() == Some(MOVE_TITLE))
        {
            let _ = crate::native_window::present_native(dialog.upcast_ref());
        }
    });
}

#[cfg(windows)]
fn present_move_picker(_: &AppHandle) {
    use windows::Win32::UI::WindowsAndMessaging::{
        FindWindowExW, GetWindowThreadProcessId, IsIconic, SW_RESTORE, SetForegroundWindow,
        ShowWindowAsync,
    };
    use windows::core::{HSTRING, w};

    // The plugin owns the IFileDialog, not a Tauri label. Only activate our
    // own common dialog, never an unrelated window with the same caption.
    let title = HSTRING::from(MOVE_TITLE);
    let mut after = None;
    // SAFETY: FindWindowExW returns borrowed HWNDs. No handle is retained;
    // the title and PID storage remain live for their respective calls.
    unsafe {
        while let Ok(hwnd) = FindWindowExW(None, after, w!("#32770"), &title) {
            let mut pid = 0;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid == std::process::id() {
                if IsIconic(hwnd).as_bool() {
                    let _ = ShowWindowAsync(hwnd, SW_RESTORE);
                }
                let _ = SetForegroundWindow(hwnd);
                break;
            }
            after = Some(hwnd);
        }
    }
}

/// Holds the single-flight picker slot; released on every exit path.
struct PickerGuard;

impl PickerGuard {
    fn acquire() -> Result<Self, String> {
        PICKER_ACTIVE
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map(|_| Self)
            .map_err(|_| "Move is waiting for a destination. Choose a folder or cancel the open picker first.".to_string())
    }
}

impl Drop for PickerGuard {
    fn drop(&mut self) {
        PICKER_ACTIVE.store(false, Ordering::Release);
    }
}

/// The picker callback. If the plugin drops it without calling it (the dialog
/// could not be scheduled), dropping reports the failure instead of leaving the
/// user without any outcome; the guard is released either way.
struct MoveCompletion {
    app: AppHandle,
    paths: Vec<PathBuf>,
    completed: bool,
    _guard: PickerGuard,
}

impl MoveCompletion {
    fn finish(mut self, folder: Option<FilePath>) {
        self.completed = true;
        let Some(folder) = folder else {
            status_info(&self.app, "Move cancelled");
            return;
        };
        let destination = match local_destination(folder) {
            Ok(destination) => destination,
            Err(error) => {
                status_error(&self.app, &error);
                return;
            }
        };
        let task = FileActionTask {
            app: self.app.clone(),
            action: FileManagementAction::Move,
            paths: std::mem::take(&mut self.paths),
            output_directory: destination,
        };
        if let Err(error) = enqueue(task) {
            status_error(&self.app, &error);
        }
    }
}

impl Drop for MoveCompletion {
    fn drop(&mut self) {
        if !self.completed {
            status_error(&self.app, "Could not open the move destination picker");
        }
    }
}

/// The picked folder as an absolute local path with its native bytes intact.
fn local_destination(folder: FilePath) -> Result<PathBuf, String> {
    let not_local = || {
        "The selected folder is not a local path; move only supports local directories".to_string()
    };
    let destination = folder.into_path().map_err(|_| not_local())?;
    if destination.as_os_str().is_empty() || !destination.is_absolute() {
        return Err(not_local());
    }
    Ok(destination)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picker_slot_is_single_flight_and_released_on_drop() {
        let first = PickerGuard::acquire().expect("free slot");
        assert!(PickerGuard::acquire().is_err());
        drop(first);
        drop(PickerGuard::acquire().expect("slot released"));
    }

    #[test]
    fn picked_destination_must_be_an_absolute_local_path() {
        let absolute = std::env::temp_dir();
        assert_eq!(
            local_destination(FilePath::from(absolute.clone())).unwrap(),
            absolute
        );
        assert!(local_destination(FilePath::from(PathBuf::from("relative/dir"))).is_err());
        assert!(local_destination(FilePath::from(PathBuf::new())).is_err());
    }
}
