// SPDX-License-Identifier: AGPL-3.0-or-later
//! Tauri adapter for the toolkit-free desktop trigger daemon.
//!
//! The daemon owns detection and state transitions on its own thread. This
//! module forwards each command to the main thread, where windows live.

use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::thread;

use entropy_core::config::Settings;
use tauri::{AppHandle, Manager};

use crate::state::AppState;
use crate::wheel;
#[cfg(unix)]
use entropy_desktop::desktop_trigger::daemon::DaemonUiResponse;
use entropy_desktop::desktop_trigger::daemon::{DaemonUiMessage, PausedFn};

/// Start (or restart) the native trigger daemon.
pub fn start(app: &AppHandle) {
    stop(app);
    let settings = app.state::<AppState>().settings();
    if !settings.select_hold_enabled && !settings.drag_trigger_enabled {
        return;
    }
    #[cfg(target_os = "linux")]
    if crate::wayland::is_session() {
        if settings.drag_trigger_enabled {
            crate::wayland::start(app);
        }
        return;
    }

    let paused: PausedFn = {
        let handle = app.clone();
        Arc::new(move || handle.state::<AppState>().is_paused())
    };

    #[cfg(unix)]
    let started = {
        let scale = app
            .primary_monitor()
            .ok()
            .flatten()
            .map_or(1.0, |monitor| monitor.scale_factor())
            .round()
            .max(1.0) as u32;
        let target = settings.wheel_size.saturating_mul(scale);
        entropy_desktop::desktop_trigger::daemon::start_trigger_daemon(settings, target, paused)
    };
    #[cfg(windows)]
    let started = entropy_desktop::desktop_trigger::daemon::start_trigger_daemon(settings, paused);

    let Some((handle, receiver)) = started else {
        return;
    };
    {
        let state = app.state::<AppState>();
        *state.trigger.lock().expect("trigger lock") = Some(handle);
    }
    pump(app.clone(), receiver);
}

/// Stop the daemon and join its thread.
pub fn stop(app: &AppHandle) {
    #[cfg(target_os = "linux")]
    if crate::wayland::is_session() {
        crate::wayland::stop(app);
    }
    let state = app.state::<AppState>();
    let handle = state.trigger.lock().expect("trigger lock").take();
    if let Some(mut handle) = handle {
        handle.stop();
    }
}

/// Run `f` on the main thread for every daemon message.
fn pump(app: AppHandle, receiver: Receiver<DaemonUiMessage>) {
    thread::Builder::new()
        .name("entropy-tauri-trigger-pump".to_string())
        .spawn(move || {
            while let Ok(message) = receiver.recv() {
                let handle = app.clone();
                let _ = app.run_on_main_thread(move || handle_message(&handle, message));
            }
        })
        .ok();
}

fn handle_message(app: &AppHandle, message: DaemonUiMessage) {
    match message {
        DaemonUiMessage::PausedGesture => {
            app.state::<AppState>().blocks_gesture(app);
        }
        // Pause may have changed while the daemon was resolving a selection.
        DaemonUiMessage::ShowOverlay { .. } | DaemonUiMessage::BeginDrag { .. }
            if app.state::<AppState>().blocks_gesture(app) => {}
        DaemonUiMessage::ShowOverlay {
            root_x,
            root_y,
            category,
            paths,
            detected,
        } => wheel::show_at(app, root_x, root_y, category, paths, detected),
        DaemonUiMessage::BeginDrag {
            root_x,
            root_y,
            category,
        } => wheel::begin_drag_at(app, root_x, root_y, category),
        DaemonUiMessage::SetDragPaths { paths, detected } => {
            wheel::set_drag_paths(app, paths, detected)
        }
        DaemonUiMessage::UpdatePointer { root_x, root_y } => {
            wheel::update_pointer(app, root_x, root_y)
        }
        DaemonUiMessage::ChangeCategory { category } => wheel::switch_category(app, category),
        DaemonUiMessage::ReleaseModifier { root_x, root_y } => {
            let _ = wheel::release(app, root_x, root_y);
        }
        DaemonUiMessage::CancelOverlay => wheel::hide(app),
        #[cfg(unix)]
        DaemonUiMessage::CheckDropAction {
            root_x,
            root_y,
            request_id,
            response_tx,
        } => {
            wheel::update_pointer(app, root_x, root_y);
            let ready = {
                let state = app.state::<AppState>();
                let state = state.wheel.lock().expect("wheel lock");
                state.drag_active && state.paths_ready && !state.entries.is_empty()
            };
            let _ = response_tx.send(DaemonUiResponse::ActionReady { request_id, ready });
        }
        #[cfg(unix)]
        DaemonUiMessage::DroppedPaths {
            paths,
            root_x,
            root_y,
            transaction_id,
            permit,
            response_tx,
        } => {
            let success = permit.try_claim() && wheel::drop_paths(app, root_x, root_y, &paths);
            let _ = response_tx.send(DaemonUiResponse::DropAccepted {
                transaction_id,
                success,
            });
        }
        #[cfg(windows)]
        DaemonUiMessage::CancelPendingDrag => wheel::cancel_pending_drag(app),
    }
}

/// Apply new settings: resize the wheel window and restart the trigger daemon.
pub fn apply_settings(app: &AppHandle, settings: &Settings) {
    if let Some(window) = app.get_webview_window("wheel") {
        let (width, height) = wheel::configured_size(settings);
        let _ = window.set_size(tauri::PhysicalSize::new(width, height));
    }
    {
        let state = app.state::<AppState>();
        state.set_paused(app, settings.triggers_paused);
        if let Some(service) = state.processing.lock().expect("processing lock").as_ref() {
            let _ = service.set_concurrency(settings.concurrency.clamp(1, 64) as usize);
        }
    }
    #[cfg(target_os = "linux")]
    if crate::wayland::is_session() && crate::wayland::apply_settings(app, settings) {
        return;
    }
    start(app);
}
