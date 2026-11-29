// SPDX-License-Identifier: AGPL-3.0-or-later
//! Linux backend of the floating shelf: GTK 3 drag source and drop
//! destination on the Tauri window's own toplevel, X11 work area and EWMH
//! pinning.
//!
//! * **Drag out**: WebKit's GTK widget owns the native drag so its input and
//!   drag-end lifecycle stays coherent. Rust supplies revalidated URI data,
//!   never renderer paths, and offers Copy only.
//! * **Drop in**: the toplevel is a Copy-only `text/uri-list` destination.
//!   WebKit's destination is removed so GTK's default handlers, not the page,
//!   choose the action. URIs are decoded to raw path bytes (no lossy UTF-8).
//!   Tauri's own drop event stays a fallback if WebKit re-registers.
//! * **Placement**: monitor ∩ `_NET_WORKAREA`, above/sticky/all desktops via
//!   the same EWMH messages as the GTK shelf.

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;

use entropy_desktop::desktop_trigger::paths::{
    MAX_SELECTION_PAYLOAD_BYTES, MAX_URI_LINE_BYTES, parse_local_file_uri,
};
use entropy_desktop::desktop_trigger::x11::X11Client;
use gtk::gdk;
use gtk::gio::{self, prelude::FileExt as _};
use gtk::glib;
use gtk::prelude::*;
use tauri::{AppHandle, WebviewWindow};

use super::geometry::{Area, intersect_areas};
use super::item::TILE_PX;

const URI_LIST: &str = "text/uri-list";
/// The main thread must answer within this time.
const MAIN_THREAD_TIMEOUT: Duration = Duration::from_secs(5);

thread_local! {
    /// URIs offered by the drag in progress (GTK main thread only).
    static OFFER: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

fn uri_target() -> gtk::TargetEntry {
    gtk::TargetEntry::new(URI_LIST, gtk::TargetFlags::empty(), 0)
}

/// Run `work` on the GTK main thread and wait for its result.
fn on_main_thread<T: Send + 'static>(
    app: &AppHandle,
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, String> {
    let (tx, rx) = mpsc::sync_channel(1);
    app.run_on_main_thread(move || {
        let _ = tx.send(work());
    })
    .map_err(|error| error.to_string())?;
    rx.recv_timeout(MAIN_THREAD_TIMEOUT)
        .map_err(|_| "The desktop did not respond".to_string())
}

/// Configure the freshly built (still hidden) window. Returns whether edge
/// pinning is available, which it is only on an X11 display.
pub fn prepare(app: &AppHandle, window: &WebviewWindow) -> Result<bool, String> {
    let (handle, target) = (app.clone(), window.clone());
    on_main_thread(app, move || prepare_native(&handle, &target))?
}

fn prepare_native(app: &AppHandle, window: &WebviewWindow) -> Result<bool, String> {
    let native = window.gtk_window().map_err(|error| error.to_string())?;
    // A utility window that is never focused when it maps.
    native.set_type_hint(gdk::WindowTypeHint::Utility);
    native.set_focus_on_map(false);
    wire_drag_source(app, &native)?;
    wire_drop_destination(app, &native);
    Ok(is_x11(&native))
}

fn is_x11(native: &gtk::ApplicationWindow) -> bool {
    native.display().type_().name() == "GdkX11Display"
}

// ── Drag out ───────────────────────────────────────────────

fn wire_drag_source(app: &AppHandle, native: &gtk::ApplicationWindow) -> Result<(), String> {
    let source = find_webview(native.upcast_ref()).ok_or("The shelf WebView is unavailable")?;
    source.connect_drag_data_get(|widget, _, data, _, _| {
        OFFER.with(|offer| {
            let offer = offer.borrow();
            if !offer.is_empty() {
                let uris: Vec<&str> = offer.iter().map(String::as_str).collect();
                data.set_uris(&uris);
                // This native drag owns its payload; WebKit has no DOM drag
                // data object and must not replace the validated URI list.
                widget.stop_signal_emission_by_name("drag-data-get");
            }
        });
    });
    let handle = app.clone();
    source.connect_drag_end(move |widget, context| {
        OFFER.with(|offer| offer.borrow_mut().clear());
        super::drag_finished(&handle);
        let (widget, device) = (widget.clone(), context.device());
        glib::idle_add_local_once(move || release_webview_press(&widget, &device));
    });
    Ok(())
}

/// GTK consumes the physical release during its native drag loop. WebKit did
/// receive the original press, so terminate that local press after GTK releases
/// its grab. The point is outside the page to cancel, never activate, a control.
fn release_webview_press(widget: &gtk::Widget, device: &gdk::Device) {
    use glib::translate::{FromGlibPtrFull, ToGlibPtr, ToGlibPtrMut};
    let Some(window) = widget.window() else {
        return;
    };
    // SAFETY: the allocated event has the ButtonRelease union variant. Its
    // window reference is transferred to the event and freed with it. Dispatch
    // is confined to this WebView on GTK's main thread, not the global pointer.
    unsafe {
        let mut release: gdk::Event =
            FromGlibPtrFull::from_glib_full(gdk::ffi::gdk_event_new(gdk::ffi::GDK_BUTTON_RELEASE));
        release.set_device(Some(device));
        let pointer: *mut gdk::ffi::GdkEvent = release.to_glib_none_mut().0;
        let button = &mut (*pointer).button;
        button.window = window.to_glib_full();
        button.send_event = 1;
        button.time = gtk::current_event_time();
        button.button = 1;
        button.x = -1.0;
        button.y = -1.0;
        let _ = widget.event(&release);
    }
}

/// `file://` URIs of the paths, bounded like the clipboard payload. GIO
/// percent-encodes raw path bytes, so non-UTF-8 names survive.
fn uris_for(paths: &[PathBuf]) -> Result<Vec<String>, String> {
    let mut uris = Vec::with_capacity(paths.len());
    let mut payload = 0;
    for path in paths {
        let uri = gio::File::for_path(path).uri();
        if uri.len() > MAX_URI_LINE_BYTES {
            return Err("A shelf path is too long to drag".into());
        }
        payload += uri.len() + 2;
        if payload > MAX_SELECTION_PAYLOAD_BYTES {
            return Err("The shelf is too large to drag at once".into());
        }
        uris.push(uri.to_string());
    }
    Ok(uris)
}

/// Start a Copy-only GTK drag of `paths` under the pointer.
pub fn begin_drag(
    app: &AppHandle,
    window: &WebviewWindow,
    paths: Vec<PathBuf>,
) -> Result<(), String> {
    let uris = uris_for(&paths)?;
    let (handle, target) = (app.clone(), window.clone());
    on_main_thread(app, move || begin_native(&handle, &target, uris))?
}

fn begin_native(app: &AppHandle, window: &WebviewWindow, uris: Vec<String>) -> Result<(), String> {
    let native = window.gtk_window().map_err(|error| error.to_string())?;
    let source = find_webview(native.upcast_ref()).ok_or("The shelf WebView is unavailable")?;
    let targets = gtk::TargetList::new(&[uri_target()]);
    OFFER.with(|offer| *offer.borrow_mut() = uris);
    // Button 1 and no event: GTK starts from the current pointer position.
    let context =
        source.drag_begin_with_coordinates(&targets, gdk::DragAction::COPY, 1, None, -1, -1);
    match context {
        Some(context) => {
            set_icon(app, &context);
            Ok(())
        }
        None => {
            OFFER.with(|offer| offer.borrow_mut().clear());
            Err(
                "The system could not start the drag; press and hold the mouse button on a row"
                    .into(),
            )
        }
    }
}

/// The application icon under the pointer; GTK's default icon if it cannot be built.
fn set_icon(app: &AppHandle, context: &gdk::DragContext) {
    let edge = TILE_PX as i32;
    if let Some(icon) = app.default_window_icon() {
        let (width, height) = (icon.width() as i32, icon.height() as i32);
        let bytes = glib::Bytes::from(icon.rgba());
        let pixbuf = gtk::gdk_pixbuf::Pixbuf::from_bytes(
            &bytes,
            gtk::gdk_pixbuf::Colorspace::Rgb,
            true,
            8,
            width,
            height,
            width * 4,
        );
        if let Some(scaled) = pixbuf.scale_simple(edge, edge, gtk::gdk_pixbuf::InterpType::Bilinear)
        {
            context.drag_set_icon_pixbuf(&scaled, edge / 2, edge / 2);
            return;
        }
    }
    context.drag_set_icon_default();
}

// ── Drop in ────────────────────────────────────────────────

fn wire_drop_destination(app: &AppHandle, native: &gtk::ApplicationWindow) {
    remove_webkit_destination(native);
    native.drag_dest_set(
        gtk::DestDefaults::MOTION | gtk::DestDefaults::DROP,
        &[uri_target()],
        gdk::DragAction::COPY,
    );
    let handle = app.clone();
    native.connect_drag_motion(move |_, context, _, _, _| {
        if context
            .list_targets()
            .iter()
            .any(|atom| atom.name() == URI_LIST)
        {
            super::set_hover(&handle, true);
        }
        // Not handled: GTK's default handler picks Copy or refuses.
        false
    });
    let handle = app.clone();
    native.connect_drag_leave(move |_, _, _| super::set_hover(&handle, false));
    let handle = app.clone();
    native.connect_drag_data_received(move |_, _, _, _, data, _, _| {
        super::set_hover(&handle, false);
        receive(&handle, data);
    });
}

/// Without this, WebKit (the deepest destination) takes every drop and lets
/// the page decide the action.
fn remove_webkit_destination(native: &gtk::ApplicationWindow) {
    if let Some(view) = find_webview(native.upcast_ref()) {
        view.drag_dest_unset();
    }
}

fn find_webview(widget: &gtk::Widget) -> Option<gtk::Widget> {
    if widget.type_().name() == "WebKitWebView" {
        return Some(widget.clone());
    }
    widget
        .downcast_ref::<gtk::Container>()?
        .children()
        .iter()
        .find_map(find_webview)
}

/// Decode the dropped `text/uri-list` to raw paths and merge it.
fn receive(app: &AppHandle, data: &gtk::SelectionData) {
    let uris = data.uris();
    if uris.is_empty() {
        return;
    }
    let paths: Option<Vec<PathBuf>> = uris
        .iter()
        .map(|uri| parse_local_file_uri(uri.as_str()))
        .collect();
    match paths {
        Some(paths) => {
            super::accept_drop(app, paths);
        }
        None => super::notice(
            app,
            "Only local files and folders can be added to the shelf",
        ),
    }
}

// ── Placement ──────────────────────────────────────────────

/// Area the shelf may occupy around `point`: the monitor containing it minus
/// the panels the window manager reserves.
pub fn work_area(window: &WebviewWindow, point: (i32, i32)) -> Option<Area> {
    let monitor = window
        .monitor_from_point(f64::from(point.0), f64::from(point.1))
        .ok()
        .flatten()
        .map(|monitor| {
            let position = monitor.position();
            let size = monitor.size();
            (
                position.x,
                position.y,
                position
                    .x
                    .saturating_add(i32::try_from(size.width).unwrap_or(i32::MAX)),
                position
                    .y
                    .saturating_add(i32::try_from(size.height).unwrap_or(i32::MAX)),
            )
        });
    let work = X11Client::connect()
        .ok()
        .and_then(|client| client.work_area());
    match (monitor, work) {
        (Some(monitor), Some(work)) => Some(intersect_areas(monitor, work).unwrap_or(monitor)),
        (monitor, work) => monitor.or(work),
    }
}

/// Keep the mapped shelf above every other window, on every desktop, out of
/// the taskbar and pager, raised but never activated (EWMH client messages:
/// a mapped window ignores state properties).
pub fn pin_utility(app: &AppHandle, window: &WebviewWindow) {
    let target = window.clone();
    let xid = on_main_thread(app, move || {
        let native = target.gtk_window().ok()?;
        // WebKit may have registered its drop destination again while mapping.
        remove_webkit_destination(&native);
        x11_window_id(&native)
    })
    .ok()
    .flatten();
    let Some(xid) = xid else {
        return;
    };
    if let Err(error) = X11Client::connect().and_then(|client| client.pin_utility_window(xid)) {
        eprintln!("[shelf] could not pin the shelf window: {error}");
    }
}

fn x11_window_id(native: &gtk::ApplicationWindow) -> Option<u32> {
    use gtk::glib::translate::ToGlibPtr;
    let surface = native.window()?;
    if surface.display().type_().name() != "GdkX11Display" {
        return None;
    }
    let pointer: *mut gdk::ffi::GdkWindow = surface.to_glib_none().0;
    // SAFETY: a realized GdkWindow on the GTK main thread whose display was
    // checked above to be the X11 backend.
    let xid = unsafe { gdk_x11_sys::gdk_x11_window_get_xid(pointer.cast()) };
    u32::try_from(xid).ok()
}
