// SPDX-License-Identifier: AGPL-3.0-or-later
//! Windows backend of the floating shelf: an OLE file drag (`CF_HDROP` from
//! the Shell data object, Copy only) and the monitor work area.
//!
//! * **Drag out**: `SHCreateDataObject` over the revalidated absolute paths
//!   gives the same data object Explorer offers (`CF_HDROP`, Shell IDList
//!   array), `DoDragDrop` runs on the event-loop thread with `DROPEFFECT_COPY`
//!   as the only allowed effect, and Escape or the right button cancels.
//! * **Drop in**: WebView2's native drop events reach the shared handler in
//!   `floating_shelf.rs`; paths arrive as exact UTF-16 `CF_HDROP` names.
//! * **Window flags**: always-on-top, tool window and no-activate come from
//!   the builder and `set_focusable`; the shelf only takes focus after a click.

use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt as _;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;

use tauri::{AppHandle, WebviewWindow};
use windows::Win32::Foundation::{
    DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS, POINT, S_OK,
};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
};
use windows::Win32::System::Com::{CoTaskMemFree, IBindCtx, IDataObject};
use windows::Win32::System::Ole::{
    DROPEFFECT, DROPEFFECT_COPY, DoDragDrop, IDropSource, IDropSource_Impl, OleInitialize,
};
use windows::Win32::System::SystemServices::{MK_LBUTTON, MK_RBUTTON, MODIFIERKEYS_FLAGS};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{SHCreateDataObject, SHParseDisplayName};
use windows::core::{BOOL, HRESULT, PCWSTR, implement};

use super::geometry::Area;

/// The event-loop thread must answer within this time.
const MAIN_THREAD_TIMEOUT: Duration = Duration::from_secs(5);

/// Run `work` on the event-loop thread and wait for its result.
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

/// OLE drag and drop needs an initialized apartment on the event-loop thread.
/// Edge pinning is always available on Windows.
pub fn prepare(app: &AppHandle, _window: &WebviewWindow) -> Result<bool, String> {
    on_main_thread(app, || {
        // S_FALSE (already initialized) is success; a conflicting apartment
        // mode is the toolkit's choice and DoDragDrop reports its own error.
        let _ = unsafe { OleInitialize(None) };
    })?;
    Ok(true)
}

// ── Drag out ───────────────────────────────────────────────

/// Drag source: the left button drops, Escape or the right button cancels.
#[implement(IDropSource)]
struct DropSource;

impl IDropSource_Impl for DropSource_Impl {
    fn QueryContinueDrag(&self, escape_pressed: BOOL, keys: MODIFIERKEYS_FLAGS) -> HRESULT {
        if escape_pressed.as_bool() || keys.0 & MK_RBUTTON.0 != 0 {
            DRAGDROP_S_CANCEL
        } else if keys.0 & MK_LBUTTON.0 == 0 {
            DRAGDROP_S_DROP
        } else {
            S_OK
        }
    }

    fn GiveFeedback(&self, _effect: DROPEFFECT) -> HRESULT {
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}

/// Absolute item ID lists, freed with `CoTaskMemFree`.
struct Pidls(Vec<*mut ITEMIDLIST>);

impl Drop for Pidls {
    fn drop(&mut self) {
        for pidl in self.0.drain(..) {
            // SAFETY: each pointer came from `SHParseDisplayName` and is freed once.
            unsafe { CoTaskMemFree(Some(pidl as *const c_void)) };
        }
    }
}

/// Shell data object offering `paths` exactly as Explorer does.
fn data_object(paths: &[PathBuf]) -> Result<IDataObject, String> {
    let mut pidls = Pidls(Vec::with_capacity(paths.len()));
    for path in paths {
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
        // SAFETY: `wide` is NUL-terminated and outlives the call.
        unsafe { SHParseDisplayName(PCWSTR(wide.as_ptr()), None::<&IBindCtx>, &mut pidl, 0, None) }
            .map_err(|error| {
                format!("The shelf could not describe a file to the system: {error}")
            })?;
        pidls.0.push(pidl);
    }
    let absolute: Vec<*const ITEMIDLIST> = pidls.0.iter().map(|pidl| *pidl as *const _).collect();
    // SAFETY: every pointer is a valid absolute ITEMIDLIST until `pidls` drops.
    unsafe { SHCreateDataObject(None, Some(&absolute), None::<&IDataObject>) }
        .map_err(|error| format!("The shelf could not prepare the drag: {error}"))
}

/// Start a Copy-only OLE drag of `paths`. Returns once the drag has begun
/// (or failed to); the modal loop then runs on the event-loop thread.
pub fn begin_drag(
    app: &AppHandle,
    _window: &WebviewWindow,
    paths: Vec<PathBuf>,
) -> Result<(), String> {
    let (started_tx, started_rx) = mpsc::sync_channel::<Result<(), String>>(1);
    let handle = app.clone();
    app.run_on_main_thread(move || {
        let data = match data_object(&paths) {
            Ok(data) => data,
            Err(error) => {
                let _ = started_tx.send(Err(error));
                return;
            }
        };
        let _ = started_tx.send(Ok(()));
        let source: IDropSource = DropSource.into();
        let mut effect = DROPEFFECT(0);
        // SAFETY: both interfaces are alive for the whole modal call, on the
        // thread that owns the windows.
        let result = unsafe { DoDragDrop(&data, &source, DROPEFFECT_COPY, &mut effect) };
        super::drag_finished(&handle);
        if result.is_err() {
            crate::actions::status_error(
                &handle,
                &format!("The shelf drag failed: {}", result.message()),
            );
        }
    })
    .map_err(|error| error.to_string())?;
    started_rx
        .recv_timeout(MAIN_THREAD_TIMEOUT)
        .map_err(|_| "The desktop did not respond".to_string())?
}

// ── Placement ──────────────────────────────────────────────

/// Work area `(left, top, right, bottom)` of the monitor nearest `point`.
pub fn work_area(_window: &WebviewWindow, point: (i32, i32)) -> Option<Area> {
    // SAFETY: plain Win32 queries with valid arguments.
    let monitor = unsafe {
        MonitorFromPoint(
            POINT {
                x: point.0,
                y: point.1,
            },
            MONITOR_DEFAULTTONEAREST,
        )
    };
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

/// Windows raises a topmost, non-activating window through the builder flags;
/// re-asserting them is enough.
pub fn pin_utility(_app: &AppHandle, window: &WebviewWindow) {
    let _ = window.set_always_on_top(true);
}
