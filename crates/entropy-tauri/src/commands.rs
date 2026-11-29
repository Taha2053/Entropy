// SPDX-License-Identifier: AGPL-3.0-or-later
//! Tauri commands: the only surface the web frontend uses to reach the core.

use entropy_core::capabilities::WheelCategory;
use entropy_core::config::Settings;
use entropy_core::jobs::JobId;
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, State, WebviewWindow};

use crate::state::AppState;
use crate::{trigger, wheel};

/// Startup snapshot for the main window.
#[derive(Debug, Clone, Serialize)]
pub struct AppInfo {
    pub version: String,
    pub engine_ready: bool,
    pub engine_error: Option<String>,
    pub paused: bool,
    pub platform: &'static str,
    pub wheel_size: u32,
}

#[tauri::command]
pub fn app_info(state: State<'_, AppState>) -> AppInfo {
    let engine_error = state
        .engine_error
        .lock()
        .expect("engine error lock")
        .clone();
    AppInfo {
        version: env!("CARGO_PKG_VERSION").to_string(),
        engine_ready: engine_error.is_none()
            && state
                .processing
                .lock()
                .expect("processing lock")
                .as_ref()
                .is_some_and(|service| !service.is_initializing() && service.is_running()),
        engine_error,
        paused: state.is_paused(),
        platform: std::env::consts::OS,
        wheel_size: state.settings().wheel_size,
    }
}
#[tauri::command]
pub fn default_settings() -> Settings {
    Settings::default()
}

#[tauri::command]
pub fn get_settings(state: State<'_, AppState>) -> Settings {
    state.settings()
}

#[tauri::command]
pub fn save_settings(
    app: AppHandle,
    window: tauri::WebviewWindow,
    settings: Settings,
) -> Result<(), String> {
    if window.label() != "main" {
        return Err("settings may only be saved from the main window".into());
    }
    let startup_changed = {
        let state = app.state::<AppState>();
        // Shortcut edits must pass the GTK settings window's checks. A save that
        // leaves the stored shortcuts untouched is never blocked by them.
        if state.settings.lock().expect("settings lock").shortcuts != settings.shortcuts {
            crate::shortcuts::validate(&settings.shortcuts)?;
        }
        let startup_changed = state
            .settings
            .lock()
            .expect("settings lock")
            .autostart_enabled
            != settings.autostart_enabled;
        state
            .config
            .save(&settings)
            .map_err(|error| error.to_string())?;
        *state.settings.lock().expect("settings lock") = settings.clone();
        startup_changed
    };
    // As in GTK, the settings save commits even if the OS integration fails.
    // Do not rewrite an existing installed launcher's entry on unrelated saves.
    let startup_result = if startup_changed {
        entropy_desktop::platform::set_autostart_enabled(settings.autostart_enabled)
    } else {
        Ok(())
    };
    trigger::apply_settings(&app, &settings);
    let _ = app.emit("settings:changed", settings);
    startup_result.map_err(|error| {
        format!("Settings were saved, but launch at login could not be updated: {error}")
    })
}

#[tauri::command]
pub fn hide_wheel(app: AppHandle) {
    wheel::dismiss(&app);
}

#[tauri::command]
pub fn change_wheel_category(
    window: tauri::WebviewWindow,
    category: WheelCategory,
) -> Result<(), String> {
    if window.label() != "wheel" {
        return Err("category changes require the wheel window".into());
    }
    let settings = window.state::<AppState>().settings();
    let enabled = match category {
        WheelCategory::Conversion => settings.conversion_enabled,
        WheelCategory::ProcessingTools => settings.tools_enabled,
        WheelCategory::FileActions => settings.actions_enabled,
    };
    if !enabled {
        return Err("this wheel category is disabled".into());
    }
    wheel::switch_category(window.app_handle(), category);
    Ok(())
}

#[tauri::command]
pub fn set_triggers_paused(app: AppHandle, paused: bool) {
    {
        let state = app.state::<AppState>();
        state
            .triggers_paused
            .store(paused, std::sync::atomic::Ordering::Relaxed);
        let mut settings = state.settings();
        settings.triggers_paused = paused;
        let _ = state.config.save(&settings);
        *state.settings.lock().expect("settings lock") = settings;
    }
    let _ = app.emit("triggers:paused", paused);
}

#[tauri::command]
pub fn cancel_job(state: State<'_, AppState>, id: JobId) -> Result<(), String> {
    let service = state.processing.lock().expect("processing lock").clone();
    match service {
        Some(service) => service.cancel(id).map_err(|error| error.to_string()),
        None => Err("processing is unavailable".to_string()),
    }
}

#[tauri::command]
pub fn cancel_all_jobs(state: State<'_, AppState>) -> Result<(), String> {
    let service = state.processing.lock().expect("processing lock").clone();
    match service {
        Some(service) => service.cancel_all().map_err(|error| error.to_string()),
        None => Err("processing is unavailable".to_string()),
    }
}

#[tauri::command]
pub fn job_history(state: State<'_, AppState>) -> Result<(), String> {
    let service = state.processing.lock().expect("processing lock").clone();
    match service {
        Some(service) => service.request_history().map_err(|error| error.to_string()),
        None => Err("processing is unavailable".to_string()),
    }
}

#[tauri::command]
pub fn clear_history(window: WebviewWindow, state: State<'_, AppState>) -> Result<(), String> {
    if window.label() != "main" {
        return Err("history commands require the main window".into());
    }
    let service = state.processing.lock().expect("processing lock").clone();
    match service {
        Some(service) => {
            service.clear_history().map_err(|error| error.to_string())?;
            crate::history::clear(window.app_handle());
            Ok(())
        }
        None => Err("processing is unavailable".to_string()),
    }
}
