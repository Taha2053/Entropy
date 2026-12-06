// SPDX-License-Identifier: AGPL-3.0-or-later
//! Runtime Wayland drag adapter. GTK objects and drag state stay on the UI thread.

mod layer_shell;
mod overlay;

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use entropy_core::capabilities::{WheelCategory, selection_formats_compatible};
use entropy_core::config::Settings;
use entropy_core::wayland_input::{HelperEvent, OverlayWatchdog, socket_path};
use entropy_desktop::desktop_trigger::daemon::build_modifier_bindings;
use entropy_desktop::desktop_trigger::paths::parse_and_validate_uri_list;
use entropy_desktop::desktop_trigger::state_machine::{ModifierBindings, ModifierSnapshot};
use entropy_desktop::desktop_trigger::wayland_input_client::{
    ClientEvent, InputClientHandle, spawn_client,
};
use entropy_desktop::desktop_trigger::x11::{DesktopSessionType, detect_session_type};
use gtk::glib::{self, SourceId};
use gtk::{gdk, prelude::*};
use tauri::{AppHandle, Manager};
use tauri_plugin_notification::NotificationExt;

use crate::{state::AppState, wheel};
pub(crate) use overlay::Monitor;
use overlay::Overlay;

const RELEASE_GRACE: Duration = Duration::from_millis(300);

thread_local! {
    static SESSION: RefCell<Option<Controller>> = const { RefCell::new(None) };
    static NEXT_ID: Cell<u64> = const { Cell::new(0) };
    static WHEEL_LAYER: Cell<bool> = const { Cell::new(false) };
}

struct Controller {
    id: u64,
    input: InputClientHandle,
    app: AppHandle,
    screen: gdk::Screen,
    monitor_changes: Option<glib::SignalHandlerId>,
    overlays: Rc<[Overlay]>,
    bindings: ModifierBindings,
    modifiers: ModifierSnapshot,
    keyboard: bool,
    pointer: bool,
    connected: bool,
    drag: Option<Drag>,
}

struct Drag {
    id: u64,
    start: Instant,
    watchdog: OverlayWatchdog,
    deadline: Option<SourceId>,
    release: Option<SourceId>,
    dwell: Option<(WheelCategory, SourceId)>,
    point: Option<(i32, i32)>,
    has_files: bool,
}

fn next_id() -> u64 {
    NEXT_ID.with(|next| {
        let id = next.get().wrapping_add(1);
        next.set(id);
        id
    })
}

pub(crate) fn is_session() -> bool {
    detect_session_type() == DesktopSessionType::Wayland
}

pub(crate) fn configure_wheel(window: &gtk::ApplicationWindow) {
    let window = window.upcast_ref::<gtk::Window>();
    overlay::configure_passive(window);
    let layer = layer_shell::initialize(window, c"entropy-wheel");
    WHEEL_LAYER.set(layer);
    if !layer {
        window.set_type_hint(gdk::WindowTypeHint::Utility);
    }
    window.realize();
    window.input_shape_combine_region(Some(&gtk::cairo::Region::create()));
}

pub(crate) fn position_wheel(window: &gtk::ApplicationWindow, monitor: &Monitor) {
    monitor.position(window.upcast_ref(), WHEEL_LAYER.get());
}

pub(crate) fn start(app: &AppHandle) {
    if !gtk::is_initialized_main_thread() {
        let handle = app.clone();
        let _ = app.run_on_main_thread(move || start(&handle));
        return;
    }
    let Some(runtime_dir) = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from) else {
        debug(format_args!(
            "XDG_RUNTIME_DIR unavailable; input helper disabled"
        ));
        return;
    };
    if !runtime_dir.is_absolute() {
        debug(format_args!(
            "XDG_RUNTIME_DIR is not absolute; input helper disabled"
        ));
        return;
    }
    let Some(display) = gdk::Display::default() else {
        return;
    };
    let settings = app.state::<AppState>().settings();
    let screen = display.default_screen();
    let id = next_id();
    let (input, receiver) = spawn_client(
        socket_path(&runtime_dir),
        settings.drag_distance_threshold_px,
    );
    let monitor_changes = screen.connect_monitors_changed({
        let app = app.clone();
        let display = display.clone();
        move |_| {
            if current(id, |_| ()).is_some() {
                cancel_active("monitor layout changed");
                let overlays = Overlay::create_all(&app, &display).into();
                let retired = current(id, |state| std::mem::replace(&mut state.overlays, overlays));
                drop(retired);
            }
        }
    });
    SESSION.with(|session| {
        *session.borrow_mut() = Some(Controller {
            id,
            input,
            app: app.clone(),
            screen,
            monitor_changes: Some(monitor_changes),
            overlays: Overlay::create_all(app, &display).into(),
            bindings: build_modifier_bindings(&settings),
            modifiers: ModifierSnapshot::NONE,
            keyboard: false,
            pointer: false,
            connected: false,
            drag: None,
        });
    });

    debug(format_args!("waiting for input helper"));
    // Without a session manager (plain Hyprland, sway, ...) graphical-session.target
    // never starts the helper. StartUnit is a no-op when it already runs.
    let _ = std::thread::Builder::new()
        .name("entropy-input-start".into())
        .spawn(|| {
            if let Err(error) = entropy_desktop::platform::start_input_helper_service() {
                eprintln!("[entropy-wayland] {error}");
            }
        });
    glib::timeout_add_local_once(Duration::from_secs(2), move || {
        if current(id, |state| !state.connected) == Some(true) {
            eprintln!("[entropy-wayland] input helper unavailable; waiting for its socket");
        }
    });
    let app = app.clone();
    if let Err(error) = std::thread::Builder::new()
        .name("entropy-wayland-pump".into())
        .spawn(move || {
            while let Ok(event) = receiver.recv() {
                let now = Instant::now();
                let blocked = matches!(event, ClientEvent::Event(HelperEvent::DragStart))
                    && xwayland_fullscreen();
                if app
                    .run_on_main_thread(move || on_event(id, event, now, blocked))
                    .is_err()
                {
                    return;
                }
            }
            let _ = app.run_on_main_thread(move || {
                on_event(id, ClientEvent::Disconnected, Instant::now(), false)
            });
        })
    {
        debug(format_args!("could not start input pump: {error}"));
        let state = SESSION.with(|session| session.borrow_mut().take());
        drop(state);
    }
}

pub(crate) fn stop(app: &AppHandle) {
    if gtk::is_initialized_main_thread() {
        cancel_active("trigger stopped");
        let state = SESSION.with(|session| session.borrow_mut().take());
        drop(state);
    } else {
        let handle = app.clone();
        let _ = app.run_on_main_thread(move || stop(&handle));
    }
}

/// A live client accepts threshold changes without a reconnect. Other settings
/// are read on demand, and the next gesture starts with the new bindings.
pub(crate) fn apply_settings(app: &AppHandle, settings: &Settings) -> bool {
    if !gtk::is_initialized_main_thread() || !settings.drag_trigger_enabled {
        return false;
    }
    let updated = SESSION.with(|session| {
        let mut session = session.borrow_mut();
        let Some(state) = session.as_mut() else {
            return false;
        };
        state
            .input
            .set_threshold(settings.drag_distance_threshold_px);
        state.bindings = build_modifier_bindings(settings);
        true
    });
    if updated {
        cancel_active("settings changed");
    } else {
        start(app);
    }
    true
}

impl Drop for Controller {
    fn drop(&mut self) {
        self.input.stop();
        if let Some(handler) = self.monitor_changes.take() {
            self.screen.disconnect(handler);
        }
    }
}

impl Drop for Drag {
    fn drop(&mut self) {
        if let Some(source) = self.deadline.take() {
            source.remove();
        }
        if let Some(source) = self.release.take() {
            source.remove();
        }
        self.clear_dwell();
    }
}

impl Drag {
    fn clear_dwell(&mut self) {
        if let Some((_, source)) = self.dwell.take() {
            source.remove();
        }
    }
}

fn current<T>(id: u64, f: impl FnOnce(&mut Controller) -> T) -> Option<T> {
    SESSION.with(|session| {
        session
            .borrow_mut()
            .as_mut()
            .filter(|state| state.id == id)
            .map(f)
    })
}

fn for_drag<T>(id: u64, f: impl FnOnce(&mut Controller) -> T) -> Option<T> {
    SESSION.with(|session| {
        session
            .borrow_mut()
            .as_mut()
            .filter(|state| state.drag.as_ref().is_some_and(|drag| drag.id == id))
            .map(f)
    })
}

fn on_event(id: u64, event: ClientEvent, now: Instant, blocked: bool) {
    match event {
        ClientEvent::Connected => {
            if current(id, |state| state.connected = true).is_some() {
                debug(format_args!("input helper connected"));
            }
        }
        ClientEvent::Disconnected => {
            let drag = current(id, |state| {
                if state.connected {
                    debug(format_args!(
                        "input helper disconnected; waiting to reconnect"
                    ));
                }
                state.connected = false;
                state.keyboard = false;
                state.pointer = false;
                state.modifiers = ModifierSnapshot::NONE;
                state.drag.as_ref().map(|drag| drag.id)
            })
            .flatten();
            if let Some(drag) = drag {
                cancel_drag(drag, "input helper disconnected");
            }
        }
        ClientEvent::Event(HelperEvent::Hello { .. }) => {}
        ClientEvent::Event(HelperEvent::Capabilities { keyboard, pointer }) => {
            let change = current(id, |state| {
                state.keyboard = keyboard;
                state.pointer = pointer;
                if keyboard && let Some(drag) = &mut state.drag {
                    drag.clear_dwell();
                }
                (state.app.clone(), state.drag.as_ref().map(|drag| drag.id))
            });
            if let Some((app, drag)) = change {
                if !keyboard {
                    show_keys_notice(&app);
                }
                if let Some(drag) = drag {
                    if pointer {
                        tabs_changed(&app);
                    } else {
                        cancel_drag(drag, "input helper lost pointer access");
                    }
                }
            }
        }
        ClientEvent::Event(HelperEvent::Modifiers(mods)) => {
            let changed = current(id, |state| {
                state.modifiers = ModifierSnapshot {
                    shift: mods.shift,
                    ctrl: mods.control,
                    alt: mods.alt,
                };
                let drag = state.drag.as_mut()?;
                drag.watchdog.touch(Instant::now());
                if !drag.has_files || drag.release.is_some() || !state.keyboard {
                    return None;
                }
                let category = state.modifiers.resolve_category(&state.bindings)?;
                enabled(&state.app.state::<AppState>().settings(), category)
                    .then(|| (state.app.clone(), category))
            })
            .flatten();
            if let Some((app, category)) = changed {
                wheel::switch_category(&app, category);
            }
        }
        ClientEvent::Event(HelperEvent::DragStart) if !blocked => begin(id, now),
        ClientEvent::Event(HelperEvent::DragStart) => {
            debug(format_args!("drag blocked by fullscreen XWayland window"))
        }
        ClientEvent::Event(HelperEvent::Release) => release(id),
    }
}

fn begin(id: u64, start: Instant) {
    let previous_drag = current(id, |state| state.drag.as_ref().map(|drag| drag.id)).flatten();
    if let Some(drag) = previous_drag {
        cancel_drag(drag, "new gesture");
    }
    let overlays = current(id, |state| {
        if !state.pointer || state.overlays.is_empty() || state.app.state::<AppState>().is_paused()
        {
            return None;
        }
        let id = next_id();
        let mut watchdog = OverlayWatchdog::new();
        watchdog.arm(start);
        let deadline = watchdog.next_deadline().map(|at| schedule_watchdog(id, at));
        state.drag = Some(Drag {
            id,
            start,
            watchdog,
            deadline,
            release: None,
            dwell: None,
            point: None,
            has_files: false,
        });
        Some(Rc::clone(&state.overlays))
    })
    .flatten();
    if let Some(overlays) = overlays {
        for overlay in overlays.iter() {
            overlay.show();
        }
        debug(format_args!(
            "overlays shown ({} ms after DragStart)",
            start.elapsed().as_millis()
        ));
    }
}

fn schedule_watchdog(id: u64, at: Instant) -> SourceId {
    glib::timeout_add_local_once(at.saturating_duration_since(Instant::now()), move || {
        let expired = for_drag(id, |state| {
            let drag = state.drag.as_mut().expect("current drag");
            drag.deadline.take();
            if drag.watchdog.expired(Instant::now()) {
                true
            } else {
                drag.deadline = drag
                    .watchdog
                    .next_deadline()
                    .map(|at| schedule_watchdog(id, at));
                false
            }
        });
        if expired == Some(true) {
            cancel_drag(id, "watchdog expired");
        }
    })
}

fn release(id: u64) {
    let cancel = current(id, |state| {
        let drag = state.drag.as_mut()?;
        let id = drag.id;
        if !drag.has_files {
            return Some(id);
        }
        drag.clear_dwell();
        if drag.release.is_none() {
            drag.release = Some(glib::timeout_add_local_once(RELEASE_GRACE, move || {
                for_drag(id, |state| {
                    state.drag.as_mut().expect("current drag").release.take()
                });
                cancel_drag(id, "release grace expired");
            }));
        }
        None
    })
    .flatten();
    if let Some(drag) = cancel {
        cancel_drag(drag, "released before file preview");
    }
}

pub(crate) fn cancel_active(reason: &'static str) {
    let id = SESSION.with(|session| session.borrow().as_ref()?.drag.as_ref().map(|drag| drag.id));
    if let Some(id) = id {
        cancel_drag(id, reason);
    }
}

fn cancel_drag(id: u64, reason: &str) {
    if let Some((app, overlays)) = for_drag(id, |state| {
        state.drag.take();
        (state.app.clone(), Rc::clone(&state.overlays))
    }) {
        for overlay in overlays.iter() {
            overlay.hide();
        }
        wheel::cancel_wayland_drag(&app);
        debug(format_args!("overlays hidden ({reason})"));
    }
}

fn active_drag(app: &AppHandle) -> Option<u64> {
    let id = SESSION.with(|session| Some(session.borrow().as_ref()?.drag.as_ref()?.id))?;
    if app.state::<AppState>().is_paused() {
        cancel_drag(id, "triggers paused");
        return None;
    }
    Some(id)
}

fn motion(app: &AppHandle, id: u64, point: (i32, i32)) {
    let has_files = for_drag(id, |state| {
        let drag = state.drag.as_mut().expect("current drag");
        drag.point = Some(point);
        drag.watchdog.touch(Instant::now());
        drag.has_files
    });
    if has_files == Some(true) {
        if wheel::wayland_pointer_outside(app, point) {
            cancel_drag(id, "pointer left wheel");
            return;
        }
        wheel::update_pointer(app, point.0, point.1);
        tabs_changed(app);
    }
}

fn leave(app: &AppHandle, id: u64) {
    for_drag(id, |state| {
        state.drag.as_mut().expect("current drag").point = None
    });
    tabs_changed(app);
}

fn local_paths(bytes: Option<&[u8]>) -> Option<Vec<PathBuf>> {
    let text = std::str::from_utf8(bytes?).ok()?;
    parse_and_validate_uri_list(text).ok()
}

fn preview(app: &AppHandle, id: u64, monitor: &Monitor, point: (i32, i32), bytes: Option<&[u8]>) {
    let Some((start, requested, has_files)) = for_drag(id, |state| {
        let drag = state.drag.as_ref().expect("current drag");
        let requested = state
            .keyboard
            .then(|| state.modifiers.resolve_category(&state.bindings))
            .flatten();
        (drag.start, requested, drag.has_files)
    }) else {
        return;
    };
    // The first monitor owns the anchor for the entire drag. A new offer on
    // another output must still match the first offer's paths at final drop.
    if has_files {
        return;
    }
    let Some(paths) = local_paths(bytes) else {
        cancel_drag(id, "invalid file offer");
        return;
    };
    let detected = entropy_desktop::selection::detect_files(&paths);
    debug(format_args!("drag preview: {} files", paths.len()));
    if !selection_formats_compatible(&detected) || detected.len() != paths.len() {
        cancel_drag(id, "incompatible file offer");
        return;
    }
    let category = requested.unwrap_or(WheelCategory::Conversion);
    if !wheel::begin_wayland_drag(app, point, category, monitor) {
        cancel_drag(id, "wheel unavailable");
        return;
    }
    wheel::set_drag_paths(app, paths, detected);
    let shown = wheel::wayland_drag_shown(app);
    for_drag(id, |state| {
        state.drag.as_mut().expect("current drag").has_files = shown
    });
    if shown {
        debug(format_args!(
            "wheel shown ({} ms after DragStart)",
            start.elapsed().as_millis()
        ));
    } else {
        cancel_drag(id, "wheel unavailable");
    }
}

fn ready_to_drop(app: &AppHandle, id: u64) -> bool {
    !app.state::<AppState>().is_paused()
        && for_drag(id, |state| {
            state.drag.as_ref().expect("current drag").has_files
        }) == Some(true)
        && wheel::wayland_drag_shown(app)
}

fn drop_files(app: &AppHandle, id: u64, point: (i32, i32), bytes: Option<&[u8]>) -> bool {
    if !ready_to_drop(app, id) {
        return false;
    }
    local_paths(bytes).is_some_and(|paths| wheel::drop_paths(app, point.0, point.1, &paths))
}

fn enabled(settings: &Settings, category: WheelCategory) -> bool {
    match category {
        WheelCategory::Conversion => settings.conversion_enabled,
        WheelCategory::ProcessingTools => settings.tools_enabled,
        WheelCategory::FileActions => settings.actions_enabled,
    }
}

pub(crate) fn tabs_changed(app: &AppHandle) {
    if !gtk::is_initialized_main_thread() {
        let handle = app.clone();
        let _ = app.run_on_main_thread(move || tabs_changed(&handle));
        return;
    }
    SESSION.with(|session| {
        let mut session = session.borrow_mut();
        let Some(state) = session.as_mut() else {
            return;
        };
        let Some(drag) = state.drag.as_mut() else {
            return;
        };
        let category = if state.keyboard || drag.release.is_some() {
            None
        } else {
            drag.point
                .and_then(|point| wheel::wayland_tab_at(app, point))
        };
        if category == drag.dwell.as_ref().map(|(category, _)| *category) {
            return;
        }
        drag.clear_dwell();
        let Some(category) = category else { return };
        let delay = app.state::<AppState>().settings().drag_hover_delay_ms;
        let id = drag.id;
        let source =
            glib::timeout_add_local_once(Duration::from_millis(u64::from(delay)), move || {
                let app = for_drag(id, |state| {
                    let drag = state.drag.as_mut().expect("current drag");
                    drag.dwell.take();
                    (!state.keyboard && drag.release.is_none()).then(|| state.app.clone())
                })
                .flatten();
                if let Some(app) = app
                    && active_drag(&app) == Some(id)
                    && enabled(&app.state::<AppState>().settings(), category)
                {
                    wheel::switch_category(&app, category);
                }
            });
        drag.dwell = Some((category, source));
    });
}

fn show_keys_notice(app: &AppHandle) {
    static NOTICED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if NOTICED.swap(true, std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    let state_dir = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|home| Path::new(&home).join(".local/state")));
    let marker = state_dir.map(|dir| dir.join("entropy/wayland-keys-notice"));
    if marker.as_ref().is_some_and(|path| path.exists()) {
        return;
    }
    let message = entropy_desktop::notification::NotificationMessage {
        title: "Entropy cannot read Wayland modifiers",
        body: "Use the wheel tabs to switch categories during a drag. Reinstall Entropy to restore its input udev rule, then log out and back in to use modifier keys.".into(),
    };
    if app
        .notification()
        .builder()
        .title(message.title)
        .body(message.body)
        .show()
        .is_ok()
        && let Some(marker) = marker
        && let Some(parent) = marker.parent()
        && std::fs::create_dir_all(parent).is_ok()
    {
        let _ = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(marker);
    }
}

/// XWayland only: core Wayland does not expose foreign toplevel focus or
/// fullscreen state, so native Wayland fullscreen windows cannot be detected.
fn xwayland_fullscreen() -> bool {
    fn query() -> Option<bool> {
        use x11rb::connection::Connection;
        use x11rb::protocol::xproto::{AtomEnum, ConnectionExt};

        let (conn, screen) = x11rb::connect(None).ok()?;
        let root = conn.setup().roots.get(screen)?.root;
        let active = conn
            .intern_atom(true, b"_NET_ACTIVE_WINDOW")
            .ok()?
            .reply()
            .ok()?
            .atom;
        let state = conn
            .intern_atom(true, b"_NET_WM_STATE")
            .ok()?
            .reply()
            .ok()?
            .atom;
        let fullscreen = conn
            .intern_atom(true, b"_NET_WM_STATE_FULLSCREEN")
            .ok()?
            .reply()
            .ok()?
            .atom;
        if active == 0 || state == 0 || fullscreen == 0 {
            return None;
        }
        let active = conn
            .get_property(false, root, active, AtomEnum::WINDOW, 0, 1)
            .ok()?
            .reply()
            .ok()?;
        let window = active.value32()?.next().filter(|window| *window != 0)?;
        let flags = conn
            .get_property(false, window, state, AtomEnum::ATOM, 0, 64)
            .ok()?
            .reply()
            .ok()?;
        Some(flags.value32()?.any(|atom| atom == fullscreen))
    }
    query() == Some(true)
}

fn debug(message: std::fmt::Arguments<'_>) {
    static DEBUG: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| {
        std::env::var_os("ENTROPY_WAYLAND_DEBUG").is_some_and(|value| value == "1")
    });
    if *DEBUG {
        eprintln!("[entropy-wayland] {message}");
    }
}
