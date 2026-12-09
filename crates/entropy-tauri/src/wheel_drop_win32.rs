// SPDX-License-Identifier: AGPL-3.0-or-later
//! Windows OLE drop target for the drag wheel.
//!
//! The wheel is built hidden at startup. WebView2 creates or replaces its
//! input child windows later, so a drop target registered once at build time
//! can sit on a window that no longer receives the drag; Explorer then shows
//! the "no drop" cursor over the wheel and the drop is never delivered.
//! Every show registers this target on the wheel's top-level window and all
//! its descendants. It offers Copy only, accepts only `CF_HDROP` payloads and
//! hands the drop's screen point and paths to the native wheel session, which
//! validates them against the armed drag before anything runs.

use std::path::PathBuf;

use entropy_desktop::desktop_trigger::paths::MAX_DROPPED_PATHS;
use tauri::{AppHandle, WebviewWindow};
use windows::Win32::Foundation::{HWND, LPARAM, POINTL, S_OK};
use windows::Win32::System::Com::{
    DVASPECT_CONTENT, FORMATETC, IDataObject, STGMEDIUM, TYMED_HGLOBAL,
};
use windows::Win32::System::Ole::{
    CF_HDROP, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_NONE, IDropTarget, IDropTarget_Impl,
    OleInitialize, RegisterDragDrop, ReleaseStgMedium, RevokeDragDrop,
};
use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};
use windows::Win32::UI::WindowsAndMessaging::EnumChildWindows;
use windows::core::{BOOL, Ref, implement};

const MAX_PATH_UNITS: usize = 32_767;
const MAX_PATH_BYTES: usize = 1024 * 1024;

struct DropMedium(STGMEDIUM);

impl Drop for DropMedium {
    fn drop(&mut self) {
        unsafe { ReleaseStgMedium(&mut self.0) };
    }
}

fn hdrop_format() -> FORMATETC {
    FORMATETC {
        cfFormat: CF_HDROP.0,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    }
}

fn has_files(data: &IDataObject) -> bool {
    unsafe { data.QueryGetData(&hdrop_format()) == S_OK }
}

/// Exact UTF-16 names from the payload's `CF_HDROP`.
fn file_paths(data: &IDataObject) -> Option<Vec<PathBuf>> {
    use std::os::windows::ffi::OsStringExt as _;
    let medium = DropMedium(unsafe { data.GetData(&hdrop_format()) }.ok()?);
    if medium.0.tymed != TYMED_HGLOBAL.0 as u32 {
        return None;
    }
    let hdrop = HDROP(unsafe { medium.0.u.hGlobal }.0);
    if hdrop.is_invalid() {
        return None;
    }
    let count = unsafe { DragQueryFileW(hdrop, u32::MAX, None) };
    if count == 0 || count as usize > MAX_DROPPED_PATHS {
        return None;
    }
    let mut paths = Vec::with_capacity(count as usize);
    let mut total_bytes = 0;
    let mut buffer = Vec::new();
    for index in 0..count {
        let len = unsafe { DragQueryFileW(hdrop, index, None) } as usize;
        if len == 0 || len > MAX_PATH_UNITS {
            return None;
        }
        total_bytes += (len + 1) * size_of::<u16>();
        if total_bytes > MAX_PATH_BYTES {
            return None;
        }
        buffer.resize(len + 1, 0);
        let written = unsafe { DragQueryFileW(hdrop, index, Some(&mut buffer)) } as usize;
        if written != len {
            return None;
        }
        paths.push(PathBuf::from(std::ffi::OsString::from_wide(&buffer[..len])));
    }
    Some(paths)
}

#[implement(IDropTarget)]
struct WheelDropTarget {
    app: AppHandle,
}

#[allow(non_snake_case)]
impl IDropTarget_Impl for WheelDropTarget_Impl {
    fn DragEnter(
        &self,
        data: Ref<'_, IDataObject>,
        _keys: MODIFIERKEYS_FLAGS,
        _point: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        unsafe { *effect &= DROPEFFECT_COPY };
        if unsafe { *effect } != DROPEFFECT_NONE && !data.as_ref().is_some_and(has_files) {
            unsafe { *effect = DROPEFFECT_NONE };
        }
        Ok(())
    }

    fn DragOver(
        &self,
        _keys: MODIFIERKEYS_FLAGS,
        _point: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        // Hover, category changes and cancellation stay with the native tracker.
        unsafe { *effect &= DROPEFFECT_COPY };
        Ok(())
    }

    fn DragLeave(&self) -> windows::core::Result<()> {
        Ok(())
    }

    fn Drop(
        &self,
        data: Ref<'_, IDataObject>,
        _keys: MODIFIERKEYS_FLAGS,
        point: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        unsafe { *effect &= DROPEFFECT_COPY };
        if unsafe { *effect } == DROPEFFECT_NONE {
            crate::wheel::cancel_pending_drag(&self.app);
            return Ok(());
        }
        let paths = data.as_ref().and_then(file_paths).unwrap_or_default();
        if !crate::wheel::handle_windows_drop(&self.app, point.x, point.y, &paths) {
            unsafe { *effect = DROPEFFECT_NONE };
        }
        Ok(())
    }
}

unsafe extern "system" fn collect_child(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let children = unsafe { &mut *(lparam.0 as *mut Vec<HWND>) };
    children.push(hwnd);
    BOOL(1)
}

/// Point the wheel window and every current descendant at the wheel target.
/// Runs on the event-loop thread, which owns the OLE apartment.
pub fn register(app: &AppHandle, window: &WebviewWindow) {
    let Ok(top) = window.hwnd() else {
        return;
    };
    // S_FALSE (already initialized by the toolkit) is success.
    let _ = unsafe { OleInitialize(None) };
    let mut windows = vec![top];
    let _ = unsafe {
        EnumChildWindows(
            Some(top),
            Some(collect_child),
            LPARAM(&mut windows as *mut Vec<HWND> as isize),
        )
    };
    let target: IDropTarget = WheelDropTarget { app: app.clone() }.into();
    for hwnd in windows {
        let _ = unsafe { RevokeDragDrop(hwnd) };
        let _ = unsafe { RegisterDragDrop(hwnd, &target) };
    }
}
