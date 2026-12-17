// SPDX-License-Identifier: AGPL-3.0-or-later
//! Native job-result notifications (D-Bus on Linux, toast on Windows),
//! delivered from the backend only through `tauri-plugin-notification`.

use entropy_core::jobs::JobResult;
use entropy_desktop::notification::notification_for_result;
use tauri::{AppHandle, Runtime};
use tauri_plugin_notification::NotificationExt;

/// Show the notification for a finished job. Pending/running results are
/// ignored. The caller checks the user's `notifications_enabled` setting.
pub fn notify_result<R: Runtime>(app: &AppHandle<R>, result: &JobResult) -> Result<(), String> {
    match notification_for_result(result) {
        Some(message) => show(app, message.title, &message.body),
        None => Ok(()),
    }
}

/// Action errors are essential daemon feedback, independent of job preferences.
pub fn notify_error<R: Runtime>(app: &AppHandle<R>, message: &str) -> Result<(), String> {
    show(app, "Entropy action failed", message)
}

pub(crate) fn show<R: Runtime>(app: &AppHandle<R>, title: &str, body: &str) -> Result<(), String> {
    app.notification()
        .builder()
        .title(title)
        .body(body)
        .show()
        .map_err(|error| format!("notification failed: {error}"))
}
