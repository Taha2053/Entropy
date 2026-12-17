// SPDX-License-Identifier: AGPL-3.0-or-later
//! Explicit launch requests, kept separate from the global hold/drag state machines.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use entropy_core::capabilities::WheelCategory;
use entropy_desktop::launch::{LaunchCommand, PendingOverlay, parse_launch_command};
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, State, WebviewWindow};

use crate::instance::{Invocation, Primary, Server};
use crate::state::AppState;

const QUEUED_LAUNCHES: usize = 16;
const FRONTEND_BUDGET: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum MainSection {
    Welcome,
    Settings,
}

enum QueuedOverlay {
    Direct(PendingOverlay),
    #[cfg(windows)]
    Explorer(PendingOverlay),
}

#[derive(Default)]
pub struct LaunchState {
    sender: Mutex<Option<SyncSender<QueuedOverlay>>>,
    server: Mutex<Option<Server>>,
    worker: Mutex<Option<JoinHandle<()>>>,
    section: Mutex<Option<MainSection>>,
    ready: Condvar,
    stopping: AtomicBool,
}

pub fn parse(invocation: &Invocation) -> Result<LaunchCommand, String> {
    let mut command = parse_launch_command(&invocation.args)?;
    if let LaunchCommand::Overlay { paths, .. } | LaunchCommand::Standard { paths } = &mut command {
        for path in paths {
            if path.is_relative() {
                *path = invocation.cwd.join(&*path);
            }
        }
    }
    Ok(command)
}

pub fn start(app: &AppHandle, primary: Primary, command: LaunchCommand) -> Result<(), String> {
    let (sender, receiver) = mpsc::sync_channel(QUEUED_LAUNCHES);
    let state = app.state::<LaunchState>();
    *state.sender.lock().expect("launch sender lock") = Some(sender);
    let handle = app.clone();
    let worker = thread::Builder::new()
        .name("entropy-cli-overlay".into())
        .spawn(move || overlay_worker(handle, receiver))
        .map_err(|error| error.to_string())?;
    *state.worker.lock().expect("launch worker lock") = Some(worker);
    let handle = app.clone();
    let server = match primary.serve(move |invocation| enqueue(&handle, parse(&invocation)?)) {
        Ok(server) => server,
        Err(error) => {
            stop(app);
            return Err(error);
        }
    };
    *state.server.lock().expect("launch server lock") = Some(server);
    enqueue(app, command)
}

fn enqueue(app: &AppHandle, command: LaunchCommand) -> Result<(), String> {
    let state = app.state::<LaunchState>();
    if state.stopping.load(Ordering::Acquire) {
        return Err("Entropy is stopping".into());
    }
    let overlay = match command {
        LaunchCommand::Daemon => return Ok(()),
        LaunchCommand::Standard { paths } if paths.is_empty() => {
            let completed = app
                .state::<AppState>()
                .settings
                .lock()
                .expect("settings lock")
                .onboarding_completed;
            return show_section(
                app,
                if completed {
                    MainSection::Settings
                } else {
                    MainSection::Welcome
                },
            );
        }
        LaunchCommand::Settings => return show_section(app, MainSection::Settings),
        LaunchCommand::Onboarding => return show_section(app, MainSection::Welcome),
        LaunchCommand::InstallServiceMenus => {
            return Err("Service menus must be installed by the invoking process".into());
        }
        LaunchCommand::Overlay { category, paths } => {
            let request = PendingOverlay { category, paths };
            #[cfg(windows)]
            {
                QueuedOverlay::Explorer(request)
            }
            #[cfg(not(windows))]
            {
                QueuedOverlay::Direct(request)
            }
        }
        LaunchCommand::Standard { paths } => QueuedOverlay::Direct(PendingOverlay {
            category: WheelCategory::Conversion,
            paths,
        }),
    };
    send(&state, overlay)
}

/// Queue an explicit standalone wheel for files the native side obtained itself
/// (the picker or a remembered selection). Revalidated by [`prepare_overlay`].
pub(crate) fn queue_overlay(
    app: &AppHandle,
    category: WheelCategory,
    paths: Vec<std::path::PathBuf>,
) -> Result<(), String> {
    let state = app.state::<LaunchState>();
    if state.stopping.load(Ordering::Acquire) {
        return Err("Entropy is stopping".into());
    }
    if paths.is_empty() {
        return Ok(());
    }
    send(
        &state,
        QueuedOverlay::Direct(PendingOverlay { category, paths }),
    )
}

fn send(state: &LaunchState, overlay: QueuedOverlay) -> Result<(), String> {
    state
        .sender
        .lock()
        .expect("launch sender lock")
        .as_ref()
        .ok_or("Entropy launch dispatcher is unavailable")?
        .try_send(overlay)
        .map_err(|error| format!("Cannot queue launch request: {error}"))
}

fn show_section(app: &AppHandle, section: MainSection) -> Result<(), String> {
    *app.state::<LaunchState>()
        .section
        .lock()
        .expect("main section lock") = Some(section);
    let handle = app.clone();
    app.run_on_main_thread(move || {
        if handle
            .state::<LaunchState>()
            .stopping
            .load(Ordering::Acquire)
        {
            return;
        }
        crate::show_main(&handle);
        if let Some(window) = handle.get_webview_window("main") {
            let _ = window.emit("main:navigate", ());
        }
    })
    .map_err(|error| error.to_string())
}

#[tauri::command]
pub fn requested_main_section(
    window: WebviewWindow,
    state: State<'_, LaunchState>,
) -> Result<Option<MainSection>, String> {
    if window.label() != "main" {
        return Err("navigation requires the main window".into());
    }
    Ok(*state.section.lock().expect("main section lock"))
}

pub fn wheel_ready(app: &AppHandle) {
    app.state::<LaunchState>().ready.notify_all();
}

fn overlay_worker(app: AppHandle, receiver: Receiver<QueuedOverlay>) {
    let mut lookahead = None;
    while let Some(first) = lookahead.take().or_else(|| receiver.recv().ok()) {
        #[cfg(not(windows))]
        let QueuedOverlay::Direct(request) = first;
        #[cfg(windows)]
        let request = {
            use entropy_desktop::launch::OverlayCoalescer;
            match first {
                QueuedOverlay::Direct(request) => request,
                QueuedOverlay::Explorer(first) => {
                    let mut batch = OverlayCoalescer::default();
                    batch.push(first.category, first.paths);
                    loop {
                        match receiver.recv_timeout(Duration::from_millis(250)) {
                            Ok(QueuedOverlay::Explorer(next)) => {
                                if let Some(flushed) = batch.push(next.category, next.paths) {
                                    lookahead = batch.take().map(QueuedOverlay::Explorer);
                                    break flushed;
                                }
                            }
                            Ok(direct @ QueuedOverlay::Direct(_)) => {
                                lookahead = Some(direct);
                                break batch.take().expect("pending Explorer overlay");
                            }
                            Err(_) => break batch.take().expect("pending Explorer overlay"),
                        }
                    }
                }
            }
        };
        if app.state::<LaunchState>().stopping.load(Ordering::Acquire) {
            break;
        }
        if let Err(error) = prepare_overlay(&app, request)
            && !app.state::<LaunchState>().stopping.load(Ordering::Acquire)
        {
            crate::show_error_dialog(&app, "Could not open the Entropy wheel", &error);
        }
    }
}

fn prepare_overlay(app: &AppHandle, request: PendingOverlay) -> Result<(), String> {
    let detected =
        entropy_desktop::selection::detect_selection(&request.paths).map_err(|errors| {
            errors
                .first()
                .map(ToString::to_string)
                .unwrap_or_else(|| "Cannot read the selected files".into())
        })?;
    crate::shortcuts::remember_selection(app, request.category, &request.paths);
    let startup = app.state::<LaunchState>();
    let state = app.state::<AppState>();
    let wheel = state.wheel.lock().expect("wheel lock");
    let (wheel, _) = startup
        .ready
        .wait_timeout_while(wheel, FRONTEND_BUDGET, |wheel| {
            !wheel.frontend_ready && !startup.stopping.load(Ordering::Acquire)
        })
        .map_err(|_| "wheel readiness lock failed")?;
    if startup.stopping.load(Ordering::Acquire) {
        return Ok(());
    }
    if !wheel.frontend_ready {
        return Err("The wheel frontend did not become ready".into());
    }
    drop(wheel);
    let handle = app.clone();
    app.run_on_main_thread(move || {
        if handle
            .state::<LaunchState>()
            .stopping
            .load(Ordering::Acquire)
        {
            return;
        }
        let result = crate::cursor::position().and_then(|(x, y)| {
            crate::wheel::show_standalone_at(
                &handle,
                x,
                y,
                request.category,
                request.paths,
                detected,
            )
        });
        if let Err(error) = result {
            crate::show_error_dialog(&handle, "Could not open the Entropy wheel", &error);
        }
    })
    .map_err(|error| error.to_string())
}

pub fn stop(app: &AppHandle) {
    let Some(state) = app.try_state::<LaunchState>() else {
        return;
    };
    state.stopping.store(true, Ordering::Release);
    state.ready.notify_all();
    drop(state.server.lock().expect("launch server lock").take());
    drop(state.sender.lock().expect("launch sender lock").take());
    if let Some(worker) = state.worker.lock().expect("launch worker lock").take() {
        // Detection only reads inputs. Do not block application exit on a stuck
        // filesystem; the stop flag prevents a late result opening a window.
        if worker.is_finished() {
            let _ = worker.join();
        }
    }
}
