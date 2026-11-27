// SPDX-License-Identifier: AGPL-3.0-or-later
//! Narrow settings-only catalog and user-initiated native folder selection.

use entropy_core::capabilities::{WheelCategory, WheelItem, configurable_wheel_items};
use entropy_core::detection::FileKind;
use tauri::{Manager, WebviewWindow};
use tauri_plugin_dialog::DialogExt;

/// Operation-specific readiness of global (outside-the-app) triggers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DesktopTriggerStatus {
    #[cfg(unix)]
    X11Available,
    #[cfg(unix)]
    X11AccessibilityUnavailable,
    #[cfg(windows)]
    WindowsAvailable,
    #[cfg(windows)]
    WindowsUnavailable,
    #[cfg(unix)]
    UnsupportedSession,
}

fn require_settings_window(window: &WebviewWindow) -> Result<(), String> {
    if window.label() == "main" {
        Ok(())
    } else {
        Err("settings commands require the main window".into())
    }
}

#[tauri::command]
pub fn configurable_actions(
    window: WebviewWindow,
    kind: FileKind,
    category: WheelCategory,
) -> Result<Vec<WheelItem>, String> {
    require_settings_window(&window)?;
    let mut items = configurable_wheel_items(kind, category);
    items.retain(|item| crate::actions::is_available(item.action));
    Ok(items)
}

#[tauri::command]
pub async fn choose_output_directory(window: WebviewWindow) -> Result<Option<String>, String> {
    require_settings_window(&window)?;
    // Share the shortcut picker slot: while this chooser is pending, shortcuts
    // (Space opens Select files, Escape hides the window) must not act.
    let shortcuts = window.state::<crate::shortcuts::ShortcutState>();
    let Some(_picker) = shortcuts.claim_picker() else {
        return Err("Another file picker is already open".into());
    };
    window
        .dialog()
        .file()
        .set_title("Choose output folder")
        .blocking_pick_folder()
        .map(|chosen| {
            let path = chosen.into_path().map_err(|error| error.to_string())?;
            path.to_str()
                .map(str::to_owned)
                .ok_or_else(|| "Choose a folder whose path is valid UTF-8".to_string())
        })
        .transpose()
}

/// Read-only readiness check for the settings window. On Unix it only checks the
/// session type and connects to the accessibility bus within a bounded deadline;
/// it never resolves selections or inspects a file manager. On Windows it performs
/// a real `GetCursorPos` call and discards the coordinates.
#[tauri::command]
pub async fn desktop_trigger_status(window: WebviewWindow) -> Result<DesktopTriggerStatus, String> {
    require_settings_window(&window)?;
    Ok(probe_desktop_trigger_status().await)
}

#[cfg(unix)]
async fn probe_desktop_trigger_status() -> DesktopTriggerStatus {
    use entropy_desktop::desktop_trigger::atspi::DolphinResolver;
    use entropy_desktop::desktop_trigger::x11::{DesktopSessionType, detect_session_type};

    if detect_session_type() != DesktopSessionType::X11 {
        return DesktopTriggerStatus::UnsupportedSession;
    }
    if DolphinResolver::probe_available_async().await {
        DesktopTriggerStatus::X11Available
    } else {
        DesktopTriggerStatus::X11AccessibilityUnavailable
    }
}

#[cfg(windows)]
async fn probe_desktop_trigger_status() -> DesktopTriggerStatus {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;

    let mut point = POINT::default();
    if unsafe { GetCursorPos(&mut point) }.is_ok() {
        DesktopTriggerStatus::WindowsAvailable
    } else {
        DesktopTriggerStatus::WindowsUnavailable
    }
}
