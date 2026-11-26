// SPDX-License-Identifier: AGPL-3.0-or-later
//! Narrow settings-only catalog and user-initiated native folder selection.

use entropy_core::capabilities::{WheelCategory, WheelItem, configurable_wheel_items};
use entropy_core::detection::FileKind;
use tauri::WebviewWindow;
use tauri_plugin_dialog::DialogExt;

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
