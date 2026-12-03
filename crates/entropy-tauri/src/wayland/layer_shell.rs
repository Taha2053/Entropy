// SPDX-License-Identifier: AGPL-3.0-or-later
//! Optional GTK3 layer-shell integration. The normal GTK toplevel is the fallback.

use std::ffi::{c_char, c_int};
use std::sync::LazyLock;

use gtk::gdk;
use gtk::glib::translate::ToGlibPtr;
use gtk::prelude::*;
use libloading::Library;

type WindowFn = unsafe extern "C" fn(*mut gtk::ffi::GtkWindow);
type WindowIntFn = unsafe extern "C" fn(*mut gtk::ffi::GtkWindow, c_int);

struct LayerShell {
    // Keep every resolved function pointer valid, including GTK callbacks.
    _library: Library,
    is_supported: unsafe extern "C" fn() -> c_int,
    init: WindowFn,
    set_layer: WindowIntFn,
    set_keyboard_mode: WindowIntFn,
    set_exclusive_zone: WindowIntFn,
    set_monitor: unsafe extern "C" fn(*mut gtk::ffi::GtkWindow, *mut gdk::ffi::GdkMonitor),
    set_namespace: unsafe extern "C" fn(*mut gtk::ffi::GtkWindow, *const c_char),
    set_anchor: unsafe extern "C" fn(*mut gtk::ffi::GtkWindow, c_int, c_int),
}

impl LayerShell {
    fn load() -> Option<Self> {
        // SAFETY: This is the system GTK3 layer-shell SONAME. Each signature
        // below matches gtk-layer-shell.h, and the library remains loaded.
        unsafe {
            let library = Library::new("libgtk-layer-shell.so.0").ok()?;
            Some(Self {
                is_supported: *library.get(b"gtk_layer_is_supported\0").ok()?,
                init: *library.get(b"gtk_layer_init_for_window\0").ok()?,
                set_layer: *library.get(b"gtk_layer_set_layer\0").ok()?,
                set_keyboard_mode: *library.get(b"gtk_layer_set_keyboard_mode\0").ok()?,
                set_exclusive_zone: *library.get(b"gtk_layer_set_exclusive_zone\0").ok()?,
                set_monitor: *library.get(b"gtk_layer_set_monitor\0").ok()?,
                set_namespace: *library.get(b"gtk_layer_set_namespace\0").ok()?,
                set_anchor: *library.get(b"gtk_layer_set_anchor\0").ok()?,
                _library: library,
            })
        }
    }
}

fn api() -> Option<&'static LayerShell> {
    static API: LazyLock<Option<LayerShell>> = LazyLock::new(LayerShell::load);
    API.as_ref()
}

/// Set a surface's role before GTK realizes it. The caller owns the GTK thread.
pub(super) fn initialize(window: &gtk::Window, namespace: &std::ffi::CStr) -> bool {
    let Some(api) = api() else { return false };
    if window.is_realized() {
        return false;
    }
    // SAFETY: GTK is initialized and this is an unrealized GtkWindow on its
    // own thread. GTK copies the NUL-terminated namespace. Enum values match
    // GtkLayerShellLayer::OVERLAY and GtkLayerShellKeyboardMode::NONE.
    unsafe {
        if (api.is_supported)() == 0 {
            return false;
        }
        let window = window.to_glib_none().0;
        (api.init)(window);
        (api.set_namespace)(window, namespace.as_ptr());
        (api.set_layer)(window, 3);
        (api.set_keyboard_mode)(window, 0);
        (api.set_exclusive_zone)(window, -1);
        for edge in 0..4 {
            (api.set_anchor)(window, edge, 1);
        }
    }
    true
}

/// Select the monitor of a surface successfully initialized as layer-shell.
pub(super) fn set_monitor(window: &gtk::Window, monitor: &gdk::Monitor) {
    if let Some(api) = api() {
        // SAFETY: Both GTK objects are live on the GTK thread, and the caller
        // only uses this for a layer-shell window initialized above.
        unsafe { (api.set_monitor)(window.to_glib_none().0, monitor.to_glib_none().0) }
    }
}
