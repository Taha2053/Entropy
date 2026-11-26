// SPDX-License-Identifier: AGPL-3.0-or-later
//! Platform-neutral native window placement for the radial overlay and the shelf.
//!
//! The overlay and shelf never talk to X11 or Win32 directly; they call these
//! functions, which are implemented over x11rb on Linux and over the Win32 API
//! (through the HWND behind the GDK surface) on Windows.
//!
//! All coordinates are physical screen pixels (X11 root / Windows virtual
//! screen). Placement failures are reported (`false`, `None`, `Err`) so callers
//! can fail closed instead of pretending a window moved.

/// Screen edge a window can be pinned to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScreenEdge {
    Left,
    Right,
}

/// Physical geometry `(x, y, width, height)` of a native window.
pub type PhysicalGeometry = (i32, i32, u32, u32);

#[cfg(unix)]
pub use unix_impl::*;
#[cfg(windows)]
pub use windows_impl::*;

// ── Pure geometry shared by the Windows backend and the tests ──────────────

/// Physical geometry placing a window of `logical_size` so the logical point
/// `center` inside it lands on the physical `anchor`, for a possibly
/// fractional surface `scale` (Windows DPI scaling is not always integral).
#[cfg(any(windows, test))]
fn scaled_geometry(
    anchor: (i32, i32),
    logical_size: (i32, i32),
    center: (f64, f64),
    scale: f64,
) -> PhysicalGeometry {
    let scale = if scale.is_finite() {
        scale.max(1.0)
    } else {
        1.0
    };
    (
        anchor.0.saturating_sub((center.0 * scale).round() as i32),
        anchor.1.saturating_sub((center.1 * scale).round() as i32),
        (f64::from(logical_size.0.max(1)) * scale).round() as u32,
        (f64::from(logical_size.1.max(1)) * scale).round() as u32,
    )
}

/// Physical screen point to logical widget-local coordinates, given the
/// window's actual physical client origin and the widget's logical offset.
#[cfg(any(windows, test))]
fn scaled_root_to_local(
    point: (i32, i32),
    origin: (i32, i32),
    scale: f64,
    widget_offset: (f64, f64),
) -> (f64, f64) {
    let scale = if scale.is_finite() {
        scale.max(1.0)
    } else {
        1.0
    };
    (
        (f64::from(point.0) - f64::from(origin.0)) / scale - widget_offset.0,
        (f64::from(point.1) - f64::from(origin.1)) / scale - widget_offset.1,
    )
}

/// Shift `(x, y)` of a `w`x`h` rectangle so it lies inside `area`
/// (`left, top, right, bottom`); a rectangle larger than the area is aligned to
/// the area's top-left corner.
#[cfg(any(windows, unix))]
fn clamp_into_area(
    (x, y, w, h): PhysicalGeometry,
    (left, top, right, bottom): (i32, i32, i32, i32),
) -> (i32, i32) {
    let max_x = right
        .saturating_sub(w.min(i32::MAX as u32) as i32)
        .max(left);
    let max_y = bottom
        .saturating_sub(h.min(i32::MAX as u32) as i32)
        .max(top);
    (x.clamp(left, max_x), y.clamp(top, max_y))
}

/// Overlap of two `(left, top, right, bottom)` areas, if they intersect.
#[cfg(unix)]
fn intersect_areas(
    (left_a, top_a, right_a, bottom_a): (i32, i32, i32, i32),
    (left_b, top_b, right_b, bottom_b): (i32, i32, i32, i32),
) -> Option<(i32, i32, i32, i32)> {
    let area = (
        left_a.max(left_b),
        top_a.max(top_b),
        right_a.min(right_b),
        bottom_a.min(bottom_b),
    );
    (area.0 < area.2 && area.1 < area.3).then_some(area)
}

/// Native window origin that centres the `visible` shelf (physical size,
/// excluding the client-side `inset` shadow) on `anchor`, kept inside `area`.
#[cfg(unix)]
fn shelf_origin(
    anchor: (i32, i32),
    visible: (i32, i32),
    inset: (i32, i32),
    area: (i32, i32, i32, i32),
) -> (i32, i32) {
    let (x, y) = clamp_into_area(
        (
            anchor.0 - visible.0 / 2,
            anchor.1 - visible.1 / 2,
            visible.0.max(1) as u32,
            visible.1.max(1) as u32,
        ),
        area,
    );
    (x - inset.0, y - inset.1)
}

/// Window origin pinning a `size` window to `edge` of `area`, vertically
/// centred. `inset` is the invisible margin (CSD shadow) between the native
/// window edge and the visible edge on each horizontal side.
#[cfg(any(windows, test))]
fn edge_pinned_origin(
    edge: ScreenEdge,
    (left, top, right, bottom): (i32, i32, i32, i32),
    (w, h): (i32, i32),
    inset: i32,
) -> (i32, i32) {
    let x = match edge {
        ScreenEdge::Left => left - inset,
        ScreenEdge::Right => right - w + inset,
    };
    let y = top + ((bottom - top) - h).max(0) / 2;
    (x, y)
}

// ── Linux / X11 ────────────────────────────────────────────────────────────

#[cfg(unix)]
mod unix_impl {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;
    use std::time::Duration;

    use gtk::prelude::*;
    use gtk::{gdk, glib};
    use x11rb::connection::Connection as _;

    use super::{PhysicalGeometry, ScreenEdge};
    use crate::desktop_trigger::state_machine::Point;
    use crate::desktop_trigger::trigger::{overlay_physical_geometry, root_to_widget_local};
    use crate::desktop_trigger::x11::{DesktopSessionType, X11Client, detect_session_type};

    /// Whether global (system-wide) pointer/modifier triggers can run here.
    // Shared platform API: Linux daemon checks the session type directly.
    #[allow(dead_code)]
    pub fn global_triggers_available() -> bool {
        detect_session_type() == DesktopSessionType::X11
    }

    /// Current pointer position in physical root pixels.
    // Shared platform API: the Windows trigger calls it; Linux triggers poll X11 directly.
    #[allow(dead_code)]
    pub fn pointer_position() -> Option<(i32, i32)> {
        let snapshot = X11Client::connect().ok()?.poll_snapshot().ok()?;
        Some((i32::from(snapshot.root_x), i32::from(snapshot.root_y)))
    }

    /// Physical geometry placing `window` so `center` (logical, window-local)
    /// lands on the physical `anchor`.
    pub fn overlay_geometry(
        window: &impl IsA<gtk::Window>,
        anchor: (i32, i32),
        logical_size: (i32, i32),
        center: (f64, f64),
    ) -> PhysicalGeometry {
        overlay_physical_geometry(
            Point::new(anchor.0, anchor.1),
            logical_size,
            center,
            f64::from(window.as_ref().scale_factor()),
        )
    }

    /// Physical root point to logical widget-local coordinates.
    pub fn root_to_local(
        window: &impl IsA<gtk::Window>,
        point: (i32, i32),
        origin: (i32, i32),
        widget_offset: (f64, f64),
    ) -> (f64, f64) {
        root_to_widget_local(
            Point::new(point.0, point.1),
            Point::new(origin.0, origin.1),
            f64::from(window.as_ref().scale_factor()),
            widget_offset,
        )
    }

    struct OverlayState {
        client: RefCell<Option<X11Client>>,
        xid: Cell<Option<u32>>,
    }

    /// Native window behind the daemon's single overlay surface.
    #[derive(Clone)]
    pub struct OverlayWindow {
        state: Rc<OverlayState>,
    }

    impl OverlayWindow {
        pub fn new(_window: &impl IsA<gtk::Window>) -> Self {
            Self {
                state: Rc::new(OverlayState {
                    client: RefCell::new(X11Client::connect().ok()),
                    xid: Cell::new(None),
                }),
            }
        }

        /// Place the window now and again once the window manager has mapped
        /// it. `title` must uniquely identify this process's overlay window.
        pub fn place(&self, title: &'static str, geometry: PhysicalGeometry, anchor: (i32, i32)) {
            let (x, y, w, h) = geometry;
            {
                let mut client_opt = self.state.client.borrow_mut();
                if client_opt.is_none() {
                    *client_opt = X11Client::connect().ok();
                }
                if let Some(client) = client_opt.as_ref()
                    && let Ok(Some(xid)) =
                        client.find_window_by_pid_and_title(Some(std::process::id()), title)
                {
                    self.state.xid.set(Some(xid));
                    let _ = client.configure_overlay_window_properties(xid);
                    let _ = client.configure_window_position_and_size(xid, x, y, w, h);
                }
            }

            let state = self.state.clone();
            glib::timeout_add_local_once(Duration::from_millis(1), move || {
                let Ok(client) = X11Client::connect() else {
                    return;
                };
                let Ok(Some(xid)) =
                    client.find_window_by_pid_and_title(Some(std::process::id()), title)
                else {
                    return;
                };
                state.xid.set(Some(xid));
                let _ = client.configure_overlay_window_properties(xid);
                let _ = client.configure_window_position_and_size(xid, x, y, w, h);
                eprintln!("[drag] visual-mapped anchor={},{}", anchor.0, anchor.1);
            });
        }

        /// Actual physical root origin of the placed window, if it can be queried.
        pub fn origin(&self) -> Option<(i32, i32)> {
            let client = self.state.client.borrow();
            let xid = self.state.xid.get()?;
            let origin = client.as_ref()?.window_root_origin(xid).ok()?;
            Some((origin.x, origin.y))
        }

        /// X11 window id of the placed overlay (isolated-X11 smoke tests).
        #[cfg(test)]
        pub fn xid(&self) -> Option<u32> {
            self.state.xid.get()
        }
    }

    /// Centre a standalone wheel window on the pointer once its X11 window maps.
    ///
    /// Windows already carrying `title` (the daemon session) are excluded so only
    /// the newly mapped standalone window is moved. Call before presenting.
    pub fn center_standalone_on_pointer(
        window: &impl IsA<gtk::Window>,
        title: &'static str,
        logical_size: (i32, i32),
        center: (f64, f64),
    ) {
        let Ok(client) = X11Client::connect() else {
            return;
        };
        let pid = std::process::id();
        let existing = client
            .find_windows_by_pid_and_title(pid, title)
            .unwrap_or_default();
        let Ok(pointer) = client.poll_snapshot() else {
            return;
        };
        let anchor = (i32::from(pointer.root_x), i32::from(pointer.root_y));
        window.as_ref().connect_map(move |window| {
            let Ok(windows) = client.find_windows_by_pid_and_title(pid, title) else {
                return;
            };
            let (x, y, pw, ph) = overlay_geometry(window, anchor, logical_size, center);
            if let Some(xid) = windows.into_iter().find(|xid| !existing.contains(xid)) {
                let _ = client.configure_window_position_and_size(xid, x, y, pw, ph);
            }
        });
    }

    // ── Shelf ──────────────────────────────────────────────────────────────

    /// Detect whether the current session is X11 (`GdkX11Display`).
    fn is_x11_session() -> bool {
        gdk::Display::default()
            .map(|d| d.type_().name() == "GdkX11Display")
            .unwrap_or(false)
    }

    /// Whether the shelf can be pinned to a screen edge (X11 only; Wayland
    /// compositors do not expose absolute window positioning to clients).
    pub fn shelf_edge_pin_available() -> bool {
        is_x11_session()
    }

    /// Position the shelf at an X11 screen edge, reporting unavailable placement.
    pub fn apply_shelf_edge(
        window: &impl IsA<gtk::Window>,
        title: &str,
        edge: ScreenEdge,
        min_size: (i32, i32),
    ) -> Result<(), String> {
        if !is_x11_session() {
            return Err("Edge placement requires X11".into());
        }
        let x11 = X11Client::connect().map_err(|e| e.to_string())?;

        // Find the shelf window by PID + title.
        let xid = x11
            .find_window_by_pid_and_title(Some(std::process::id()), title)
            .map_err(|e| e.to_string())?
            .ok_or("Shelf window is not mapped")?;

        // Read root (screen) geometry for the screen the connection was opened on.
        let screen = x11.connection().setup().roots.get(x11.screen_num());
        let screen = screen.ok_or("X11 screen is unavailable")?;
        let screen_w = screen.width_in_pixels as i32;
        let screen_h = screen.height_in_pixels as i32;

        let window = window.as_ref();
        let win_w = window.width().max(min_size.0) as u32;
        let win_h = window.height().max(min_size.1) as u32;

        let x = match edge {
            ScreenEdge::Left => 0,
            ScreenEdge::Right => (screen_w - win_w as i32).max(0),
        };
        let y = (screen_h as u32).saturating_sub(win_h) / 2;

        x11.configure_window_position_and_size(xid, x, y as i32, win_w, win_h)
            .map_err(|e| e.to_string())
    }

    /// Rect `(left, top, right, bottom)` in physical pixels of the monitor
    /// containing `point`.
    fn monitor_rect_at(point: (i32, i32)) -> Option<(i32, i32, i32, i32)> {
        let monitors = gdk::Display::default()?.monitors();
        (0..monitors.n_items())
            .filter_map(|index| monitors.item(index)?.downcast::<gdk::Monitor>().ok())
            .find_map(|monitor| {
                let scale = monitor.scale_factor().max(1);
                let geometry = monitor.geometry();
                let rect = (
                    geometry.x() * scale,
                    geometry.y() * scale,
                    (geometry.x() + geometry.width()) * scale,
                    (geometry.y() + geometry.height()) * scale,
                );
                (point.0 >= rect.0 && point.0 < rect.2 && point.1 >= rect.1 && point.1 < rect.3)
                    .then_some(rect)
            })
    }

    /// Area the shelf may occupy around `anchor`: the pointer's monitor minus
    /// the panels the window manager reserves.
    fn shelf_area(client: &X11Client, anchor: (i32, i32)) -> Option<(i32, i32, i32, i32)> {
        match (monitor_rect_at(anchor), client.work_area()) {
            (Some(monitor), Some(work)) => {
                Some(super::intersect_areas(monitor, work).unwrap_or(monitor))
            }
            (monitor, work) => monitor.or(work),
        }
    }

    /// Pin the mapped shelf above other windows on every desktop and, when
    /// `anchor` is given, centre it there inside the monitor work area. Errs
    /// until the window manager has listed and sized the window.
    fn pin_shelf(
        client: &X11Client,
        window: &gtk::Window,
        title: &str,
        anchor: Option<(i32, i32)>,
    ) -> Result<(), String> {
        let xid = client
            .find_window_by_pid_and_title(Some(std::process::id()), title)
            .map_err(|e| e.to_string())?
            .ok_or("Shelf window is not mapped yet")?;
        client.pin_utility_window(xid).map_err(|e| e.to_string())?;
        let Some(anchor) = anchor else {
            return Ok(());
        };
        let scale = window.scale_factor().max(1);
        let visible = (window.width() * scale, window.height() * scale);
        if visible.0 <= 0 || visible.1 <= 0 {
            return Err("Shelf window has no size yet".into());
        }
        let Some(area) = shelf_area(client, anchor) else {
            return Ok(());
        };
        // The client-side shadow surrounds the visible shelf.
        let (shadow_x, shadow_y) = window.surface_transform();
        let inset = (
            (shadow_x * f64::from(scale)).round() as i32,
            (shadow_y * f64::from(scale)).round() as i32,
        );
        let (x, y) = super::shelf_origin(anchor, visible, inset, area);
        client.move_window(xid, x, y).map_err(|e| e.to_string())
    }

    /// Retry [`pin_shelf`] until the window manager lists the window (a few
    /// milliseconds after the map) or two seconds have passed.
    fn settle_shelf(window: &gtk::Window, title: &'static str, anchor: Option<(i32, i32)>) {
        let Ok(client) = X11Client::connect() else {
            return;
        };
        let window = window.downgrade();
        let attempts = Cell::new(0_u32);
        glib::timeout_add_local(Duration::from_millis(20), move || {
            let Some(window) = window.upgrade() else {
                return glib::ControlFlow::Break;
            };
            match pin_shelf(&client, &window, title, anchor) {
                Ok(()) => glib::ControlFlow::Break,
                Err(error) => {
                    attempts.set(attempts.get() + 1);
                    if attempts.get() < 100 {
                        return glib::ControlFlow::Continue;
                    }
                    eprintln!("[shelf] could not pin the shelf window: {error}");
                    glib::ControlFlow::Break
                }
            }
        });
    }

    /// Make `window` a utility window: above main windows on every desktop,
    /// no taskbar/pager entry, centred on the physical `anchor` the first
    /// time it maps. GTK 4 exposes neither a type hint nor placement, so on X11
    /// this runs through EWMH once the window is mapped; on Wayland the
    /// compositor decides stacking and placement.
    pub fn mark_shelf_window(
        window: &impl IsA<gtk::Window>,
        title: &'static str,
        anchor: Option<(i32, i32)>,
    ) {
        if !is_x11_session() {
            return;
        }
        let anchor = Cell::new(anchor);
        window
            .as_ref()
            .connect_map(move |window| settle_shelf(window, title, anchor.take()));
    }

    /// Raise an already existing shelf above everything again without moving it.
    pub fn raise_shelf(window: &impl IsA<gtk::Window>, title: &'static str) {
        if is_x11_session() {
            settle_shelf(window.as_ref(), title, None);
        }
    }
}

// ── Windows / Win32 ────────────────────────────────────────────────────────

#[cfg(windows)]
mod windows_impl {
    use std::ffi::c_void;
    use std::time::Duration;

    use gtk::glib;
    use gtk::prelude::*;
    use windows::Win32::Foundation::{HWND, POINT, RECT};
    use windows::Win32::Graphics::Gdi::{
        ClientToScreen, GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
        MonitorFromWindow,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GWL_EXSTYLE, GetClientRect, GetCursorPos, GetWindowLongPtrW, GetWindowRect, HWND_TOPMOST,
        SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SetWindowLongPtrW,
        SetWindowPos, WS_EX_APPWINDOW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    };

    use super::{
        PhysicalGeometry, ScreenEdge, clamp_into_area, edge_pinned_origin, scaled_geometry,
        scaled_root_to_local,
    };

    type Win32Result<T> = windows::core::Result<T>;

    /// Global triggers are always supported on Windows.
    pub fn global_triggers_available() -> bool {
        true
    }

    /// Current pointer position in physical screen pixels.
    pub fn pointer_position() -> Option<(i32, i32)> {
        let mut point = POINT::default();
        unsafe { GetCursorPos(&mut point) }.ok()?;
        Some((point.x, point.y))
    }

    /// Native window handle behind the GDK surface of a realised GTK window.
    fn hwnd_of(window: &gtk::Window) -> Option<HWND> {
        let surface = window.surface()?;
        let win32 = surface.downcast_ref::<gdk4_win32::Win32Surface>()?;
        let raw: *mut c_void = win32.handle().0;
        (!raw.is_null()).then_some(HWND(raw))
    }

    /// Effective physical-pixels-per-logical-pixel of the window's surface.
    fn surface_scale(window: &gtk::Window) -> f64 {
        window
            .surface()
            .map(|surface| surface.scale())
            .filter(|scale| scale.is_finite() && *scale >= 1.0)
            .unwrap_or_else(|| f64::from(window.scale_factor().max(1)))
    }

    /// Physical geometry placing `window` so `center` (logical, window-local)
    /// lands on the physical `anchor`.
    pub fn overlay_geometry(
        window: &impl IsA<gtk::Window>,
        anchor: (i32, i32),
        logical_size: (i32, i32),
        center: (f64, f64),
    ) -> PhysicalGeometry {
        scaled_geometry(anchor, logical_size, center, surface_scale(window.as_ref()))
    }

    /// Physical screen point to logical widget-local coordinates.
    pub fn root_to_local(
        window: &impl IsA<gtk::Window>,
        point: (i32, i32),
        origin: (i32, i32),
        widget_offset: (f64, f64),
    ) -> (f64, f64) {
        scaled_root_to_local(point, origin, surface_scale(window.as_ref()), widget_offset)
    }

    /// Give the window the extended styles of a tool-like overlay: no taskbar
    /// button, always on top and, when `activates` is false, never activated by
    /// the system (so it cannot steal focus from the file manager).
    fn apply_overlay_styles(hwnd: HWND, activates: bool) -> Win32Result<()> {
        unsafe {
            let current = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            let mut wanted = (current | (WS_EX_TOOLWINDOW.0 | WS_EX_TOPMOST.0) as isize)
                & !(WS_EX_APPWINDOW.0 as isize);
            if !activates {
                wanted |= WS_EX_NOACTIVATE.0 as isize;
            }
            if wanted == current {
                return Ok(());
            }
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, wanted);
            SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            )
        }
    }

    /// Apply `apply_overlay_styles` as soon as the window's native handle
    /// exists (before it is first shown, so the style is in force at show time)
    /// and again whenever GTK recreates the native window.
    fn style_on_realize(window: &gtk::Window, activates: bool) {
        let apply = move |window: &gtk::Window| {
            if let Some(hwnd) = hwnd_of(window)
                && let Err(error) = apply_overlay_styles(hwnd, activates)
            {
                eprintln!("[window] overlay styles were not applied: {error}");
            }
        };
        if window.is_realized() {
            apply(window);
        }
        window.connect_realize(apply);
    }

    /// Work area `(left, top, right, bottom)` of the monitor nearest `point`.
    fn work_area_near(point: (i32, i32)) -> Option<(i32, i32, i32, i32)> {
        let monitor = unsafe {
            MonitorFromPoint(
                POINT {
                    x: point.0,
                    y: point.1,
                },
                MONITOR_DEFAULTTONEAREST,
            )
        };
        work_area_of(monitor)
    }

    fn work_area_of(
        monitor: windows::Win32::Graphics::Gdi::HMONITOR,
    ) -> Option<(i32, i32, i32, i32)> {
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        unsafe { GetMonitorInfoW(monitor, &mut info) }
            .as_bool()
            .then_some((
                info.rcWork.left,
                info.rcWork.top,
                info.rcWork.right,
                info.rcWork.bottom,
            ))
    }

    /// Window rectangle, client origin and client size in physical pixels.
    fn window_metrics(hwnd: HWND) -> Win32Result<(RECT, POINT, RECT)> {
        let mut outer = RECT::default();
        let mut client = RECT::default();
        let mut origin = POINT::default();
        unsafe {
            GetWindowRect(hwnd, &mut outer)?;
            GetClientRect(hwnd, &mut client)?;
            if !ClientToScreen(hwnd, &mut origin).as_bool() {
                return Err(windows::core::Error::from_thread());
            }
        }
        Ok((outer, origin, client))
    }

    /// Place the window so its client area is `geometry` (clamped into the
    /// work area of the monitor nearest `anchor`), topmost and without
    /// activating it.
    fn place_hwnd(hwnd: HWND, geometry: PhysicalGeometry, anchor: (i32, i32)) -> Win32Result<()> {
        let (_, _, w, h) = geometry;
        let (x, y) = match work_area_near(anchor) {
            Some(area) => clamp_into_area(geometry, area),
            None => (geometry.0, geometry.1),
        };
        // Window frame (zero for borderless popups) around the client area.
        let (outer, origin, client) = window_metrics(hwnd)?;
        let frame_x = origin.x - outer.left;
        let frame_y = origin.y - outer.top;
        let extra_w = (outer.right - outer.left) - client.right;
        let extra_h = (outer.bottom - outer.top) - client.bottom;
        unsafe {
            SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                x - frame_x,
                y - frame_y,
                w as i32 + extra_w,
                h as i32 + extra_h,
                SWP_NOACTIVATE,
            )
        }
    }

    /// Native window behind the daemon's single overlay surface.
    #[derive(Clone)]
    pub struct OverlayWindow {
        window: glib::WeakRef<gtk::Window>,
    }

    impl OverlayWindow {
        /// Track `window` and make it a never-activating, topmost tool window
        /// without a taskbar button.
        pub fn new(window: &impl IsA<gtk::Window>) -> Self {
            let window = window.as_ref();
            style_on_realize(window, false);
            Self {
                window: window.downgrade(),
            }
        }

        fn hwnd(&self) -> Option<HWND> {
            hwnd_of(&self.window.upgrade()?)
        }

        /// Place the window now and again right after GDK has finished mapping
        /// it. `title` is unused: the HWND comes from the GDK surface.
        pub fn place(&self, _title: &'static str, geometry: PhysicalGeometry, anchor: (i32, i32)) {
            let apply = {
                let this = self.clone();
                move || -> bool {
                    let Some(hwnd) = this.hwnd() else {
                        return false;
                    };
                    match place_hwnd(hwnd, geometry, anchor) {
                        Ok(()) => true,
                        Err(error) => {
                            eprintln!("[window] overlay placement failed: {error}");
                            false
                        }
                    }
                }
            };
            apply();
            glib::timeout_add_local_once(Duration::from_millis(1), move || {
                if apply() {
                    eprintln!("[drag] visual-mapped anchor={},{}", anchor.0, anchor.1);
                }
            });
        }

        /// Actual physical screen origin of the window's client area.
        pub fn origin(&self) -> Option<(i32, i32)> {
            let hwnd = self.hwnd()?;
            let mut origin = POINT::default();
            unsafe { ClientToScreen(hwnd, &mut origin) }
                .as_bool()
                .then_some((origin.x, origin.y))
        }
    }

    /// Centre a standalone wheel window on the pointer once it maps.
    ///
    /// The standalone window takes keyboard focus (Escape / category keys), so it
    /// is a normal activating window, but still topmost without a taskbar button.
    /// Call before presenting.
    pub fn center_standalone_on_pointer(
        window: &impl IsA<gtk::Window>,
        _title: &'static str,
        logical_size: (i32, i32),
        center: (f64, f64),
    ) {
        let window = window.as_ref();
        style_on_realize(window, true);
        let Some(anchor) = pointer_position() else {
            return;
        };
        window.connect_map(move |window| {
            let geometry = overlay_geometry(window, anchor, logical_size, center);
            let weak = window.downgrade();
            let apply = move || {
                if let Some(window) = weak.upgrade()
                    && let Some(hwnd) = hwnd_of(&window)
                    && let Err(error) = place_hwnd(hwnd, geometry, anchor)
                {
                    eprintln!("[window] overlay placement failed: {error}");
                }
            };
            apply();
            glib::timeout_add_local_once(Duration::from_millis(1), apply);
        });
    }

    // ── Shelf ──────────────────────────────────────────────────────────────

    /// The shelf can be pinned to a screen edge on Windows.
    pub fn shelf_edge_pin_available() -> bool {
        true
    }

    /// Pin the shelf to the left/right edge of the work area of the monitor it
    /// is on, vertically centred, keeping its current size.
    pub fn apply_shelf_edge(
        window: &impl IsA<gtk::Window>,
        _title: &str,
        edge: ScreenEdge,
        _min_size: (i32, i32),
    ) -> Result<(), String> {
        let window = window.as_ref();
        let hwnd = hwnd_of(window).ok_or("Shelf window is not mapped")?;
        let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
        let area = work_area_of(monitor).ok_or("Monitor work area is unavailable")?;
        let mut outer = RECT::default();
        unsafe { GetWindowRect(hwnd, &mut outer) }.map_err(|e| e.to_string())?;
        // CSD shadow: the visible edge sits `surface_transform` inside the
        // native window; assume it is symmetric on the right side.
        let inset = (window.surface_transform().0 * surface_scale(window)).round() as i32;
        let (x, y) = edge_pinned_origin(
            edge,
            area,
            (outer.right - outer.left, outer.bottom - outer.top),
            inset.max(0),
        );
        unsafe {
            SetWindowPos(
                hwnd,
                None,
                x,
                y,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            )
        }
        .map_err(|e| e.to_string())
    }

    /// Make `window` a utility window: above main windows with no taskbar
    /// button. The shelf is a drag source and drop target, so it stays
    /// activatable.
    pub fn mark_shelf_window(
        window: &impl IsA<gtk::Window>,
        _title: &'static str,
        _anchor: Option<(i32, i32)>,
    ) {
        style_on_realize(window.as_ref(), true);
    }

    /// Windows raises the shelf through `present()`; nothing more is needed.
    pub fn raise_shelf(_window: &impl IsA<gtk::Window>, _title: &'static str) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn integer_scale_geometry_matches_x11_rule() {
        // Same numbers as `trigger::overlay_physical_geometry` at scale 2.
        assert_eq!(
            scaled_geometry((1000, 800), (320, 420), (160.0, 200.0), 2.0),
            (680, 400, 640, 840)
        );
        assert_eq!(
            scaled_geometry((1000, 800), (320, 420), (160.0, 200.0), 1.0),
            (840, 600, 320, 420)
        );
    }

    #[test]
    fn fractional_scale_places_center_on_anchor() {
        let anchor = (1500, 900);
        let (x, y, w, h) = scaled_geometry(anchor, (320, 420), (160.0, 200.0), 1.5);
        assert_eq!((w, h), (480, 630));
        assert_eq!((x, y), (1500 - 240, 900 - 300));
        let local = scaled_root_to_local(anchor, (x, y), 1.5, (0.0, 0.0));
        assert!((local.0 - 160.0).abs() < 0.01 && (local.1 - 200.0).abs() < 0.01);
    }

    #[test]
    fn invalid_scale_falls_back_to_one() {
        assert_eq!(
            scaled_geometry((10, 10), (4, 4), (2.0, 2.0), f64::NAN),
            (8, 8, 4, 4)
        );
        assert_eq!(
            scaled_root_to_local((10, 10), (0, 0), 0.0, (1.0, 1.0)),
            (9.0, 9.0)
        );
    }

    #[test]
    fn clamp_keeps_window_inside_work_area() {
        let area = (0, 0, 1920, 1040);
        assert_eq!(clamp_into_area((-50, -20, 300, 400), area), (0, 0));
        assert_eq!(clamp_into_area((1800, 900, 300, 400), area), (1620, 640));
        assert_eq!(clamp_into_area((100, 100, 300, 400), area), (100, 100));
        // Larger than the area: aligned to its top-left corner.
        assert_eq!(clamp_into_area((500, 500, 3000, 2000), area), (0, 0));
        // Secondary monitor with negative coordinates.
        let left_monitor = (-1280, 0, 0, 1024);
        assert_eq!(
            clamp_into_area((-1300, 10, 200, 200), left_monitor),
            (-1280, 10)
        );
    }

    #[test]
    fn edge_pin_origin_centers_vertically_and_respects_inset() {
        let area = (0, 40, 1920, 1080);
        assert_eq!(
            edge_pinned_origin(ScreenEdge::Left, area, (320, 600), 0),
            (0, 260)
        );
        assert_eq!(
            edge_pinned_origin(ScreenEdge::Right, area, (320, 600), 0),
            (1600, 260)
        );
        assert_eq!(
            edge_pinned_origin(ScreenEdge::Left, area, (340, 600), 10),
            (-10, 260)
        );
        assert_eq!(
            edge_pinned_origin(ScreenEdge::Right, area, (340, 600), 10),
            (1590, 260)
        );
        // Taller than the work area: pinned to its top.
        assert_eq!(
            edge_pinned_origin(ScreenEdge::Left, area, (320, 2000), 0),
            (0, 40)
        );
    }
}

#[cfg(all(test, unix))]
mod shelf_geometry_tests {
    use super::*;

    #[test]
    fn shelf_is_centred_on_the_pointer_inside_the_work_area() {
        let area = (0, 40, 1920, 1080);
        // Visible 320x200 shelf centred on the pointer; the 61/55 px
        // client-side shadow sits outside the visible rectangle.
        assert_eq!(
            shelf_origin((960, 540), (320, 200), (61, 55), area),
            (960 - 160 - 61, 540 - 100 - 55)
        );
        // Pointer in the top-left corner: the visible shelf stays on screen.
        assert_eq!(
            shelf_origin((10, 10), (320, 200), (61, 55), area),
            (-61, 40 - 55)
        );
        // Pointer in the bottom-right corner (under the panel edge).
        assert_eq!(
            shelf_origin((1919, 1079), (320, 200), (0, 0), area),
            (1600, 880)
        );
    }

    #[test]
    fn work_area_is_limited_to_the_pointer_monitor() {
        let monitor = (1920, 0, 3840, 1080);
        assert_eq!(
            intersect_areas(monitor, (0, 0, 3840, 1040)),
            Some((1920, 0, 3840, 1040))
        );
        assert_eq!(intersect_areas(monitor, (0, 0, 1920, 1080)), None);
    }
}
