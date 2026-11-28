// SPDX-License-Identifier: AGPL-3.0-or-later
//! Present a settings/dialog window after an explicit user action.
//!
//! Global modifier observation does not deliver a GDK input event to Entropy.
//! A normal application activation can be refused by X11 focus-stealing policy
//! even with a current timestamp. Explicit user requests use the EWMH pager
//! activation source; background events and the passive hold/drag wheel never
//! call this. The wheel calls it only for an explicit standalone launch.

#[cfg(target_os = "linux")]
use tauri::Manager;
use tauri::WebviewWindow;

#[cfg(windows)]
#[path = "snap_layout.rs"]
mod snap_layout;

enum Material {
    #[cfg(windows)]
    Mica,
    None,
}

#[cfg(windows)]
fn apply_material(window: &WebviewWindow) -> Material {
    if window_vibrancy::apply_mica(window, None).is_ok() {
        Material::Mica
    } else {
        Material::None
    }
}

#[cfg(not(windows))]
fn apply_material(_window: &WebviewWindow) -> Material {
    // On Linux, Tao selects the RGBA visual before realization for
    // transparent windows. WebKit paints the slab; no native effect is needed.
    Material::None
}

pub(crate) fn initialize_material(window: &WebviewWindow) {
    apply_material(window);
}

#[tauri::command]
pub(crate) fn window_material(window: WebviewWindow) -> &'static str {
    let material = match window.label() {
        "main" | "metadata" | "operation" | "image-editor" | "pdf-organizer" | "shelf" => {
            // A fast webview can invoke this before its builder's worker
            // resumes. Reapply to get the actual result in either order.
            apply_material(&window)
        }
        _ => Material::None,
    };
    match material {
        #[cfg(windows)]
        Material::Mica => "mica",
        Material::None => "none",
    }
}

/// Report the custom maximize button's logical rectangle within its webview.
#[tauri::command]
pub(crate) fn titlebar_maximize_rect(
    window: WebviewWindow,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
) -> Result<(), String> {
    #[cfg(windows)]
    {
        snap_layout::set_rect(window, [x, y, width, height])
    }
    #[cfg(not(windows))]
    {
        let _ = (window, x, y, width, height);
        Ok(())
    }
}

pub fn present(window: &WebviewWindow) -> Result<(), String> {
    window.show().map_err(|error| error.to_string())?;
    window.unminimize().map_err(|error| error.to_string())?;
    #[cfg(target_os = "linux")]
    {
        let handle = window.clone();
        window
            .run_on_main_thread(move || {
                if let Err(error) = present_gtk(&handle) {
                    crate::actions::status_error(handle.app_handle(), &error);
                }
            })
            .map_err(|error| error.to_string())
    }
    #[cfg(windows)]
    {
        window.set_focus().map_err(|error| error.to_string())
    }
}

#[cfg(target_os = "linux")]
fn present_gtk(window: &WebviewWindow) -> Result<(), String> {
    use gtk::glib::Cast as _;
    let native = window.gtk_window().map_err(|error| error.to_string())?;
    present_native(native.upcast_ref())
}

/// Present an explicitly requested native dialog on the GTK main thread.
#[cfg(target_os = "linux")]
pub(crate) fn present_native(native: &gtk::Window) -> Result<(), String> {
    use gtk::glib::translate::ToGlibPtr;
    use gtk::prelude::*;
    // Tauri's show message can still be queued while this main-thread closure
    // runs. Realize synchronously before requesting the X11 timestamp.
    native.realize();
    let surface = native.window().ok_or("The native window is not realized")?;
    if surface.display().type_().name() == "GdkX11Display" {
        // get_server_time waits for PropertyNotify; retain all existing masks.
        surface.set_events(surface.events() | gtk::gdk::EventMask::PROPERTY_CHANGE_MASK);
        let pointer: *mut gtk::gdk::ffi::GdkWindow = surface.to_glib_none().0;
        // SAFETY: this is a realized GdkWindow on the GTK main thread, and its
        // display was checked above to be the X11 backend.
        let (timestamp, xid) = unsafe {
            (
                gdk_x11_sys::gdk_x11_get_server_time(pointer.cast()),
                gdk_x11_sys::gdk_x11_window_get_xid(pointer.cast()),
            )
        };
        let xid = u32::try_from(xid).map_err(|_| "The native window ID is out of range")?;
        native.present_with_time(timestamp);
        // Ensure MapRequest precedes activation on the WM's event queue.
        surface.display().sync();
        activate_x11(xid, timestamp).map_err(|error| error.to_string())?;
    } else {
        native.present();
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn activate_x11(
    window: u32,
    timestamp: u32,
) -> Result<(), entropy_desktop::desktop_trigger::x11::X11Error> {
    use x11rb::connection::Connection as _;
    use x11rb::protocol::xproto::{ClientMessageEvent, ConnectionExt as _, EventMask};

    let (connection, screen) = x11rb::connect(None)?;
    let root = connection.setup().roots[screen].root;
    let atom = connection
        .intern_atom(false, b"_NET_ACTIVE_WINDOW")?
        .reply()?
        .atom;
    // EWMH source 2 denotes a direct user activation (as opposed to a
    // background application's request). Do not use this for wheel shows.
    let event = ClientMessageEvent::new(32, window, atom, [2, timestamp, 0, 0, 0]);
    connection
        .send_event(
            false,
            root,
            EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
            event,
        )?
        .check()?;
    connection.flush()?;
    Ok(())
}
