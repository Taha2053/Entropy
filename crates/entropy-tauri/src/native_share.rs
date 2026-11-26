// SPDX-License-Identifier: AGPL-3.0-or-later
//! Native Share and Send via Bluetooth for the wheel's file actions.
//!
//! The transport lives in `entropy_desktop::share` (shared with the GTK
//! frontend). This module supplies the Tauri side of its host interface (main
//! thread dispatch and the share sheet's owner window), keeps the frontend
//! informed through `status:info` / `status:error`, and never exposes paths.
//!
//! * Ubuntu: Share opens the BlueDevil or GNOME Bluetooth picker with a
//!   private validated copy of the selection; folders are sent as a ZIP.
//! * Windows: Share opens the system share sheet; Send via Bluetooth shows the
//!   native device picker and pushes the files over RFCOMM/OBEX.

use std::path::PathBuf;
use std::sync::Arc;

use entropy_core::capabilities::FileManagementAction;
use entropy_desktop::share::{self, ShareHost};
use tauri::AppHandle;

use crate::actions::{status_error, status_info};

/// Whether `action` is a sharing action this platform implements.
pub(crate) fn available(action: FileManagementAction) -> bool {
    match action {
        FileManagementAction::Share => share::share_available(),
        FileManagementAction::SendBluetooth => share::bluetooth_send_available(),
        _ => false,
    }
}

/// Starts Share or Send via Bluetooth for `paths`. Setup failures that can be
/// known immediately are returned; progress and the outcome follow through the
/// status events. On Windows the call hops to the main thread first, so every
/// failure is reported through `status:error` instead.
pub(crate) fn start(
    app: &AppHandle,
    action: FileManagementAction,
    paths: &[PathBuf],
) -> Result<(), String> {
    if !available(action) {
        return Err(match action {
            FileManagementAction::Share => {
                "Bluetooth sharing needs BlueDevil (KDE) or GNOME Bluetooth".to_string()
            }
            _ => "This sharing action is not available on this platform".to_string(),
        });
    }
    #[cfg(windows)]
    {
        let handle = app.clone();
        let paths = paths.to_vec();
        app.run_on_main_thread(move || {
            if let Err(error) = launch(&handle, action, &paths) {
                status_error(&handle, &error);
            }
        })
        .map_err(|error| format!("Could not reach the main thread: {error}"))
    }
    #[cfg(not(windows))]
    launch(app, action, paths)
}

/// Stops running shares and deletes any private ZIP staging (application exit).
pub(crate) fn shutdown() {
    share::shutdown();
}

fn launch(app: &AppHandle, action: FileManagementAction, paths: &[PathBuf]) -> Result<(), String> {
    match action {
        FileManagementAction::Share => launch_share(app, paths),
        FileManagementAction::SendBluetooth => launch_bluetooth(app, paths),
        _ => Err("This sharing action is not available on this platform".into()),
    }
}

fn host(app: &AppHandle) -> Arc<TauriShareHost> {
    Arc::new(TauriShareHost(app.clone()))
}

struct TauriShareHost(AppHandle);

impl ShareHost for TauriShareHost {
    fn run_on_ui_thread(&self, task: Box<dyn FnOnce() + Send>) {
        if let Err(error) = self.0.run_on_main_thread(task) {
            eprintln!("Entropy: could not schedule a share task on the main thread: {error}");
        }
    }

    fn owner_window(&self) -> Option<isize> {
        #[cfg(windows)]
        {
            use tauri::Manager as _;
            // Focused window first, then any visible one, then any realized one.
            let windows = self.0.webview_windows();
            let mut ordered: Vec<_> = windows.values().collect();
            ordered.sort_by_key(|window| {
                if window.is_focused().unwrap_or(false) {
                    0
                } else if window.is_visible().unwrap_or(false) {
                    1
                } else {
                    2
                }
            });
            ordered
                .into_iter()
                .find_map(|window| window.hwnd().ok().map(|hwnd| hwnd.0 as isize))
        }
        #[cfg(not(windows))]
        {
            None
        }
    }
}

fn launch_share(app: &AppHandle, paths: &[PathBuf]) -> Result<(), String> {
    let receiver = share::share(paths, host(app))?;
    status_info(
        app,
        if cfg!(windows) {
            "Preparing share; folders are sent as ZIP"
        } else {
            "Preparing Bluetooth share; folders are sent as ZIP"
        },
    );
    let app = app.clone();
    std::thread::Builder::new()
        .name("entropy-share-status".into())
        .spawn(move || match receiver.recv() {
            Ok(Ok(())) => status_info(
                &app,
                if cfg!(windows) {
                    "Share sheet opened"
                } else {
                    "Bluetooth recipient picker finished"
                },
            ),
            Ok(Err(error)) => status_error(&app, &error),
            Err(_) => status_error(
                &app,
                if cfg!(windows) {
                    "Share worker stopped"
                } else {
                    "Bluetooth share worker stopped"
                },
            ),
        })
        .map(drop)
        .map_err(|error| format!("Could not follow the share: {error}"))
}

#[cfg(not(windows))]
fn launch_bluetooth(_app: &AppHandle, _paths: &[PathBuf]) -> Result<(), String> {
    Err("Send via Bluetooth is not available on this platform".into())
}

#[cfg(windows)]
fn launch_bluetooth(app: &AppHandle, paths: &[PathBuf]) -> Result<(), String> {
    use std::time::{Duration, Instant};

    use entropy_desktop::share::BluetoothEvent;
    use tauri::Manager as _;
    use tauri_plugin_notification::NotificationExt as _;

    /// Status updates between 0% and 100% are spaced out; the worker reports
    /// every percent point.
    const PROGRESS_INTERVAL: Duration = Duration::from_millis(250);

    let receiver = share::send_bluetooth(paths, host(app))?;
    status_info(app, "Choose a phone to send to");
    let app = app.clone();
    std::thread::Builder::new()
        .name("entropy-bluetooth-status".into())
        .spawn(move || {
            let mut last_progress: Option<Instant> = None;
            loop {
                match receiver.recv() {
                    Ok(BluetoothEvent::Connecting { device }) => {
                        status_info(&app, &format!("Connecting to {device}"));
                    }
                    Ok(BluetoothEvent::Progress {
                        device,
                        file,
                        file_index,
                        file_count,
                        percent,
                    }) => {
                        if percent == 100
                            || last_progress.is_none_or(|at| at.elapsed() >= PROGRESS_INTERVAL)
                        {
                            last_progress = Some(Instant::now());
                            status_info(
                                &app,
                                &if file_count > 1 {
                                    format!(
                                        "Sending {file} ({} of {file_count}) to {device}: {percent}%",
                                        file_index + 1
                                    )
                                } else {
                                    format!("Sending {file} to {device}: {percent}%")
                                },
                            );
                        }
                    }
                    Ok(BluetoothEvent::Dismissed) => {
                        status_info(&app, "Bluetooth send cancelled");
                        return;
                    }
                    Ok(BluetoothEvent::Finished(Ok(summary))) => {
                        status_info(&app, &summary);
                        let enabled = app
                            .state::<crate::state::AppState>()
                            .settings
                            .lock()
                            .expect("settings lock")
                            .notifications_enabled;
                        if enabled
                            && let Err(error) = app
                                .notification()
                                .builder()
                                .title("Sent over Bluetooth")
                                .body(&summary)
                                .show()
                        {
                            status_error(&app, &format!("notification failed: {error}"));
                        }
                        return;
                    }
                    Ok(BluetoothEvent::Finished(Err(error))) => {
                        status_error(&app, &error);
                        return;
                    }
                    Err(_) => {
                        status_error(&app, "Bluetooth send worker stopped");
                        return;
                    }
                }
            }
        })
        .map(drop)
        .map_err(|error| format!("Could not follow the Bluetooth transfer: {error}"))
}
