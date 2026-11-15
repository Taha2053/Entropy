// SPDX-License-Identifier: AGPL-3.0-or-later
//! Windows notification-area icon: a hidden message-only window on the GTK
//! main thread (GTK's Win32 backend already pumps messages there), a
//! `Shell_NotifyIconW` icon and a native popup menu.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};

use adw::prelude::*;
use gtk::glib;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::UI::Shell::{
    ExtractIconExW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIM_ADD, NIM_DELETE,
    NIM_MODIFY, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyMenu,
    DestroyWindow, GetCursorPos, HICON, HMENU, HWND_MESSAGE, IDI_APPLICATION, LoadIconW,
    MF_CHECKED, MF_SEPARATOR, MF_STRING, PostMessageW, RegisterClassW, RegisterWindowMessageW,
    SetForegroundWindow, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu, WINDOW_EX_STYLE,
    WINDOW_STYLE, WM_APP, WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP, WNDCLASSW,
};
use windows::core::{PCWSTR, w};

static TRIGGERS_PAUSED: AtomicBool = AtomicBool::new(false);
static TRAY_HWND: AtomicIsize = AtomicIsize::new(0);
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);

const WM_TRAY: u32 = WM_APP + 1;
const TRAY_UID: u32 = 1;

const ID_OPEN: u32 = 1;
const ID_TOGGLE: u32 = 2;
const ID_HISTORY: u32 = 3;
const ID_SETTINGS: u32 = 4;
const ID_QUIT: u32 = 5;

thread_local! {
    static TRAY_APP: RefCell<Option<adw::Application>> = const { RefCell::new(None) };
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TriggerStatus {
    Active,
    Paused,
    #[allow(dead_code)]
    WaylandUnavailable,
}

pub fn trigger_status() -> TriggerStatus {
    if TRIGGERS_PAUSED.load(Ordering::Relaxed) {
        TriggerStatus::Paused
    } else {
        TriggerStatus::Active
    }
}

pub fn set_triggers_paused(paused: bool) {
    TRIGGERS_PAUSED.store(paused, Ordering::Relaxed);
    if tray_hwnd().is_some() {
        notify_icon(NIM_MODIFY, None);
    }
}

pub fn triggers_paused() -> bool {
    TRIGGERS_PAUSED.load(Ordering::Relaxed)
}

fn tray_hwnd() -> Option<HWND> {
    match TRAY_HWND.load(Ordering::Acquire) {
        0 => None,
        raw => Some(HWND(raw as *mut _)),
    }
}

fn copy_wide(dst: &mut [u16], text: &str) {
    let capacity = dst.len().saturating_sub(1);
    let mut len = 0;
    for unit in text.encode_utf16().take(capacity) {
        dst[len] = unit;
        len += 1;
    }
    dst[len] = 0;
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn tooltip() -> &'static str {
    match trigger_status() {
        TriggerStatus::Paused => "Entropy - wheel triggers paused",
        TriggerStatus::Active | TriggerStatus::WaylandUnavailable => {
            "Entropy - wheel triggers active"
        }
    }
}

/// Small icon from the executable's first icon resource; stock icon fallback.
fn load_icon() -> HICON {
    if let Ok(exe) = std::env::current_exe() {
        let wpath = wide(&exe.to_string_lossy());
        let mut small = HICON::default();
        // SAFETY: `wpath` is NUL-terminated and outlives the call; `small` is a valid out slot.
        let count = unsafe { ExtractIconExW(PCWSTR(wpath.as_ptr()), 0, None, Some(&mut small), 1) };
        if count > 0 && !small.is_invalid() {
            return small;
        }
    }
    // SAFETY: stock icon id with null module handle is valid.
    unsafe { LoadIconW(None, IDI_APPLICATION) }.unwrap_or_default()
}

fn notify_icon(
    message: windows::Win32::UI::Shell::NOTIFY_ICON_MESSAGE,
    balloon: Option<(&str, &str)>,
) {
    let Some(hwnd) = tray_hwnd() else { return };
    let mut data = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_UID,
        uFlags: NIF_MESSAGE | NIF_TIP,
        uCallbackMessage: WM_TRAY,
        ..Default::default()
    };
    copy_wide(&mut data.szTip, tooltip());
    let mut owned_icon = None;
    if message == NIM_ADD {
        let icon = load_icon();
        data.hIcon = icon;
        data.uFlags |= NIF_ICON;
        owned_icon = Some(icon);
    }
    if let Some((title, body)) = balloon {
        data.uFlags |= NIF_INFO;
        data.dwInfoFlags = NIIF_INFO;
        copy_wide(&mut data.szInfoTitle, title);
        copy_wide(&mut data.szInfo, body);
    }
    // SAFETY: `data` is fully initialised and valid for the call.
    let ok = unsafe { Shell_NotifyIconW(message, &data) }.as_bool();
    if let Some(icon) = owned_icon {
        // Shell copies the icon; releasing our handle is safe (stock icons ignore this).
        // SAFETY: handle came from ExtractIconExW/LoadIconW above.
        let _ = unsafe { DestroyIcon(icon) };
    }
    if !ok && message == NIM_ADD {
        eprintln!("entropy: could not add the notification-area icon");
    }
}

/// Shows a balloon, rendered as a toast on Windows 10/11.
pub fn notify(title: &str, body: &str) {
    notify_icon(NIM_MODIFY, Some((title, body)));
}

fn open_settings(app: &adw::Application) {
    app.activate();
    if let Some(window) = app.active_window() {
        let _ = window.activate_action("settings", None);
    }
}

fn run_command(app: &adw::Application, id: u32) {
    match id {
        ID_OPEN => app.activate(),
        ID_TOGGLE => {
            let paused = !TRIGGERS_PAUSED.load(Ordering::Relaxed);
            set_triggers_paused(paused);
        }
        ID_HISTORY => crate::app::open_history_window(app),
        ID_SETTINGS => open_settings(app),
        ID_QUIT => app.quit(),
        _ => {}
    }
}

fn show_menu(hwnd: HWND, app: &adw::Application) {
    // SAFETY: plain Win32 menu calls on the owning thread; the menu is destroyed before return.
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        let toggle_flags = if TRIGGERS_PAUSED.load(Ordering::Relaxed) {
            MF_STRING | MF_CHECKED
        } else {
            MF_STRING
        };
        let _ = AppendMenuW(menu, MF_STRING, ID_OPEN as usize, w!("Open Entropy"));
        let _ = AppendMenuW(
            menu,
            toggle_flags,
            ID_TOGGLE as usize,
            w!("Pause wheel triggers"),
        );
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            ID_HISTORY as usize,
            w!("Processing History"),
        );
        let _ = AppendMenuW(menu, MF_STRING, ID_SETTINGS as usize, w!("Settings"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, ID_QUIT as usize, w!("Quit"));
        let mut point = POINT::default();
        let _ = GetCursorPos(&mut point);
        // Required so the menu dismisses when the user clicks elsewhere.
        let _ = SetForegroundWindow(hwnd);
        let chosen = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON,
            point.x,
            point.y,
            Some(0),
            hwnd,
            None,
        );
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
        if chosen.0 > 0 {
            run_command(app, chosen.0 as u32);
        }
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_TRAY {
        let event = (lparam.0 as u32) & 0xFFFF;
        let app = TRAY_APP.with(|slot| slot.borrow().clone());
        if let Some(app) = app {
            match event {
                WM_LBUTTONUP => open_settings(&app),
                WM_RBUTTONUP => show_menu(hwnd, &app),
                _ => {}
            }
        }
        return LRESULT(0);
    }
    let taskbar_created = TASKBAR_CREATED.load(Ordering::Relaxed);
    if taskbar_created != 0 && msg == taskbar_created {
        notify_icon(NIM_ADD, None);
        return LRESULT(0);
    }
    // SAFETY: forwarding unhandled messages with the original arguments.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

fn win_error(context: &str, error: windows::core::Error) -> glib::Error {
    glib::Error::new(glib::FileError::Failed, &format!("{context}: {error}"))
}

pub fn install(app: &adw::Application) -> Result<(), glib::Error> {
    if tray_hwnd().is_some() {
        return Ok(());
    }
    let class_name = w!("EntropyTrayWindow");
    let class = WNDCLASSW {
        lpfnWndProc: Some(wnd_proc),
        lpszClassName: class_name,
        ..Default::default()
    };
    // SAFETY: class data is valid; the window is created and used on this (GTK main) thread only.
    let hwnd = unsafe {
        if RegisterClassW(&class) == 0 {
            return Err(win_error(
                "RegisterClassW",
                windows::core::Error::from_thread(),
            ));
        }
        TASKBAR_CREATED.store(
            RegisterWindowMessageW(w!("TaskbarCreated")),
            Ordering::Relaxed,
        );
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class_name,
            w!("Entropy"),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None::<HMENU>,
            None,
            None,
        )
        .map_err(|error| win_error("CreateWindowExW", error))?
    };
    TRAY_HWND.store(hwnd.0 as isize, Ordering::Release);
    TRAY_APP.with(|slot| *slot.borrow_mut() = Some(app.clone()));
    notify_icon(NIM_ADD, None);

    app.connect_shutdown(|_| {
        if let Some(hwnd) = tray_hwnd() {
            let data = NOTIFYICONDATAW {
                cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: hwnd,
                uID: TRAY_UID,
                ..Default::default()
            };
            // SAFETY: removing our own icon, then destroying our own window on its thread.
            unsafe {
                let _ = Shell_NotifyIconW(NIM_DELETE, &data);
                let _ = DestroyWindow(hwnd);
            }
            TRAY_HWND.store(0, Ordering::Release);
        }
        TRAY_APP.with(|slot| slot.borrow_mut().take());
    });
    Ok(())
}
