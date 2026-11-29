// SPDX-License-Identifier: AGPL-3.0-or-later
//! Native hit target over the custom maximize button. WebView2 renders in child
//! HWNDs that can intercept hit-testing before the Tauri window. Those children
//! are not ours to subclass; a non-painting sibling above them receives the
//! non-client messages instead (tauri-apps/tauri#4531).

use std::cell::Cell;
use std::sync::LazyLock;

use tauri::{Emitter, EventTarget, WebviewWindow};
use windows::Win32::Foundation::{
    ERROR_CLASS_ALREADY_EXISTS, GetLastError, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetCapture, ReleaseCapture, SetCapture, TME_LEAVE, TME_NONCLIENT, TRACKMOUSEEVENT,
    TrackMouseEvent,
};
use windows::Win32::UI::Shell::{
    DefSubclassProc, GetWindowSubclass, RemoveWindowSubclass, SetWindowSubclass,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GWL_STYLE, GWLP_HINSTANCE, GetClientRect,
    GetCursorPos, GetDlgItem, GetWindowLongPtrW, GetWindowLongW, GetWindowRect, HMENU, HTMAXBUTTON,
    HWND_TOP, IDC_ARROW, IsWindowVisible, IsZoomed, LoadCursorW, PostMessageW, RegisterClassW,
    SC_MAXIMIZE, SC_RESTORE, SWP_NOACTIVATE, SWP_SHOWWINDOW, SetWindowPos, WINDOW_EX_STYLE,
    WM_CANCELMODE, WM_CAPTURECHANGED, WM_DPICHANGED, WM_LBUTTONUP, WM_NCDESTROY, WM_NCHITTEST,
    WM_NCLBUTTONDBLCLK, WM_NCLBUTTONDOWN, WM_NCLBUTTONUP, WM_NCMOUSELEAVE, WM_NCMOUSEMOVE, WM_SIZE,
    WM_SYSCOMMAND, WNDCLASSW, WS_CHILD, WS_CLIPSIBLINGS, WS_MAXIMIZEBOX,
};
use windows::core::{PCWSTR, w};

const OVERLAY_CLASS: PCWSTR = w!("EntropySnapMaximizeButton");
const OVERLAY_ID: i32 = 0x534E;
const SUBCLASS_ID: usize = 0;
const HOVER_EVENT: &str = "titlebar:max-hover";
static WINDOWS_11: LazyLock<bool> =
    LazyLock::new(|| windows_version::OsVersion::current().build >= 22000);

#[derive(Clone, Copy)]
struct Layout {
    right: f64,
    top: f64,
    width: f64,
    height: f64,
}

struct Overlay {
    window: WebviewWindow,
    layout: Cell<Layout>,
    hovered: Cell<bool>,
    pressed: Cell<bool>,
}

pub(super) fn set_rect(window: WebviewWindow, rect: [f64; 4]) -> Result<(), String> {
    if !*WINDOWS_11 {
        return Ok(());
    }
    if !rect.iter().all(|value| value.is_finite()) {
        return Err("maximize button rectangle must be finite".into());
    }
    let dispatch = window.clone();
    dispatch
        .run_on_main_thread(move || {
            if let Err(error) = update_rect(window, rect) {
                eprintln!("Could not update the native maximize button: {error}");
            }
        })
        .map_err(|error| error.to_string())
}

fn update_rect(window: WebviewWindow, [x, y, width, height]: [f64; 4]) -> Result<(), String> {
    // The callback and all subclass state are confined to the HWND's UI thread.
    unsafe {
        let parent = window.hwnd().map_err(|error| error.to_string())?;
        let existing = GetDlgItem(Some(parent), OVERLAY_ID).ok();
        if width <= 0.0
            || height <= 0.0
            || GetWindowLongW(parent, GWL_STYLE) as u32 & WS_MAXIMIZEBOX.0 == 0
        {
            if let Some(child) = existing {
                let _ = DestroyWindow(child);
            }
            return Ok(());
        }
        let mut client = RECT::default();
        GetClientRect(parent, &mut client).map_err(|error| error.to_string())?;
        let scale = dpi_scale(parent);
        let layout = Layout {
            // Every Entropy maximize button is right-aligned. Preserve its
            // right inset during a resize until the webview reports fresh bounds.
            right: f64::from(client.right) / scale - x - width,
            top: y,
            width,
            height,
        };
        let child = if let Some(child) = existing {
            if let Some(state) = overlay_ptr(child) {
                (*state).layout.set(layout);
            }
            child
        } else {
            create_overlay(window, parent, layout)?
        };
        place_overlay(parent, child, layout);
        Ok(())
    }
}

unsafe fn create_overlay(
    window: WebviewWindow,
    parent: HWND,
    layout: Layout,
) -> Result<HWND, String> {
    unsafe {
        let instance = HINSTANCE(GetWindowLongPtrW(parent, GWLP_HINSTANCE) as _);
        let class = WNDCLASSW {
            lpfnWndProc: Some(default_overlay_proc),
            hInstance: instance,
            hCursor: LoadCursorW(None, IDC_ARROW).map_err(|error| error.to_string())?,
            lpszClassName: OVERLAY_CLASS,
            ..Default::default()
        };
        // No background brush or layered style: the child owns hit-testing,
        // but leaves all painting to the webview. WS_CLIPSIBLINGS is needed
        // for the new top sibling to win the hit-test over WebView2.
        if RegisterClassW(&class) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
            return Err(windows::core::Error::from_thread().to_string());
        }
        let child = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            OVERLAY_CLASS,
            PCWSTR::null(),
            WS_CHILD | WS_CLIPSIBLINGS,
            0,
            0,
            0,
            0,
            Some(parent),
            Some(HMENU(OVERLAY_ID as usize as _)),
            Some(instance),
            None,
        )
        .map_err(|error| error.to_string())?;
        let state = Box::into_raw(Box::new(Overlay {
            window,
            layout: Cell::new(layout),
            hovered: Cell::new(false),
            pressed: Cell::new(false),
        }));
        if !SetWindowSubclass(child, Some(overlay_proc), SUBCLASS_ID, state as usize).as_bool() {
            drop(Box::from_raw(state));
            let _ = DestroyWindow(child);
            return Err("could not subclass the maximize overlay".into());
        }
        if !SetWindowSubclass(parent, Some(parent_proc), SUBCLASS_ID, 0).as_bool() {
            let _ = DestroyWindow(child);
            return Err("could not subclass the titlebar window".into());
        }
        Ok(child)
    }
}

unsafe extern "system" fn default_overlay_proc(
    child: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe { DefWindowProcW(child, message, wparam, lparam) }
}

unsafe fn overlay_ptr(child: HWND) -> Option<*mut Overlay> {
    let mut data = 0;
    unsafe { GetWindowSubclass(child, Some(overlay_proc), SUBCLASS_ID, Some(&mut data)) }
        .as_bool()
        .then_some(data as *mut Overlay)
}

fn dpi_scale(parent: HWND) -> f64 {
    match unsafe { GetDpiForWindow(parent) } {
        0 => 1.0,
        dpi => f64::from(dpi) / 96.0,
    }
}

fn place_overlay(parent: HWND, child: HWND, layout: Layout) {
    unsafe {
        let mut client = RECT::default();
        if GetClientRect(parent, &mut client).is_err() {
            return;
        }
        let scale = dpi_scale(parent);
        let right = (f64::from(client.right) - layout.right * scale).round() as i32;
        let left = (f64::from(client.right) - (layout.right + layout.width) * scale).round() as i32;
        let top = (layout.top * scale).round() as i32;
        let bottom = ((layout.top + layout.height) * scale).round() as i32;
        let _ = SetWindowPos(
            child,
            Some(HWND_TOP),
            left,
            top,
            right.saturating_sub(left),
            bottom.saturating_sub(top),
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
    }
}

fn contains_screen_point(hwnd: HWND, point: POINT) -> bool {
    let mut rect = RECT::default();
    unsafe { GetWindowRect(hwnd, &mut rect) }.is_ok()
        && point.x >= rect.left
        && point.x < rect.right
        && point.y >= rect.top
        && point.y < rect.bottom
}

unsafe extern "system" fn parent_proc(
    parent: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    _data: usize,
) -> LRESULT {
    unsafe {
        match message {
            WM_SIZE | WM_DPICHANGED => {
                let result = DefSubclassProc(parent, message, wparam, lparam);
                if let Ok(child) = GetDlgItem(Some(parent), OVERLAY_ID)
                    && let Some(state) = overlay_ptr(child)
                {
                    place_overlay(parent, child, (*state).layout.get());
                }
                return result;
            }
            WM_NCHITTEST => {
                let point = POINT {
                    x: i32::from(lparam.0 as i16),
                    y: i32::from((lparam.0 >> 16) as i16),
                };
                if let Ok(child) = GetDlgItem(Some(parent), OVERLAY_ID)
                    && IsWindowVisible(child).as_bool()
                    && contains_screen_point(child, point)
                {
                    return LRESULT(HTMAXBUTTON as isize);
                }
            }
            WM_NCMOUSEMOVE | WM_NCMOUSELEAVE | WM_NCLBUTTONDOWN | WM_NCLBUTTONUP
            | WM_NCLBUTTONDBLCLK => {
                if let Ok(child) = GetDlgItem(Some(parent), OVERLAY_ID)
                    && let Some(state) = overlay_ptr(child)
                    && let Some(result) = handle_caption(child, parent, state, message, wparam)
                {
                    return result;
                }
            }
            WM_NCDESTROY => {
                let _ = RemoveWindowSubclass(parent, Some(parent_proc), id);
            }
            _ => {}
        }
        DefSubclassProc(parent, message, wparam, lparam)
    }
}

unsafe extern "system" fn overlay_proc(
    child: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    data: usize,
) -> LRESULT {
    let state = data as *mut Overlay;
    unsafe {
        match message {
            WM_NCHITTEST => return LRESULT(HTMAXBUTTON as isize),
            WM_NCDESTROY => {
                let _ = RemoveWindowSubclass(child, Some(overlay_proc), id);
                let state = Box::from_raw(state);
                if state.hovered.get() {
                    emit_hover(&state.window, false);
                }
            }
            _ => {
                if let Some(result) = handle_caption(child, child, state, message, wparam) {
                    return result;
                }
            }
        }
        DefSubclassProc(child, message, wparam, lparam)
    }
}

fn emit_hover(window: &WebviewWindow, hovered: bool) {
    let _ = window.emit_to(EventTarget::window(window.label()), HOVER_EVENT, hovered);
}

unsafe fn handle_caption(
    child: HWND,
    target: HWND,
    state: *mut Overlay,
    message: u32,
    wparam: WPARAM,
) -> Option<LRESULT> {
    let is_max_button = wparam.0 == HTMAXBUTTON as usize;
    unsafe {
        match message {
            WM_NCMOUSEMOVE if is_max_button => {
                if !(*state).hovered.replace(true) {
                    let _ = TrackMouseEvent(&mut TRACKMOUSEEVENT {
                        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE | TME_NONCLIENT,
                        hwndTrack: target,
                        dwHoverTime: 0,
                    });
                    emit_hover(&(*state).window, true);
                }
                // Leave normal non-client processing in place for the shell.
                None
            }
            WM_NCMOUSELEAVE | WM_NCMOUSEMOVE => {
                if (*state).hovered.replace(false) {
                    emit_hover(&(*state).window, false);
                }
                None
            }
            WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK if is_max_button => {
                (*state).pressed.set(true);
                // A captured release usually arrives as WM_LBUTTONUP (client),
                // even though the initial button press was non-client.
                SetCapture(child);
                Some(LRESULT(0))
            }
            WM_NCLBUTTONUP | WM_LBUTTONUP => {
                if !(*state).pressed.replace(false) {
                    return None;
                }
                let parent = (*state).window.hwnd().ok();
                if GetCapture() == child {
                    let _ = ReleaseCapture();
                }
                let mut point = POINT::default();
                if let Some(parent) = parent
                    && GetCursorPos(&mut point).is_ok()
                    && contains_screen_point(child, point)
                {
                    let command = if IsZoomed(parent).as_bool() {
                        SC_RESTORE
                    } else {
                        SC_MAXIMIZE
                    };
                    let _ = PostMessageW(
                        Some(parent),
                        WM_SYSCOMMAND,
                        WPARAM(command as usize),
                        LPARAM(0),
                    );
                }
                Some(LRESULT(0))
            }
            WM_CANCELMODE | WM_CAPTURECHANGED => {
                (*state).pressed.set(false);
                None
            }
            _ => None,
        }
    }
}
