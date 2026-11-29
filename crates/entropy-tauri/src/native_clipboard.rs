// SPDX-License-Identifier: AGPL-3.0-or-later
//! Native clipboard for the wheel's Copy and Copy path actions.
//!
//! Semantics mirror the GTK frontend (`entropy-app/src/file_actions.rs`): the
//! selection is revalidated as one local transaction, files are offered as a
//! Copy only (never Cut/Move), and path bytes are published verbatim. Nothing
//! here resolves symlinks, normalizes paths, or substitutes U+FFFD.
//!
//! * Ubuntu: the GTK 3 clipboard Wry already links, used purely as the X11
//!   selection adapter. Ownership lives in GTK's per-display clipboard widget,
//!   so it outlives the (hidden) wheel window. Offered targets:
//!   `text/uri-list`, `x-special/gnome-copied-files` (`copy\n…`) and
//!   `application/x-kde-cutselection` (`0`).
//! * Windows: immediate-rendered `CF_HDROP` plus `Preferred DropEffect` =
//!   `DROPEFFECT_COPY`, or `CF_UNICODETEXT`, owned by the pre-created wheel
//!   window (a non-NULL owner is mandatory for `SetClipboardData`).

use std::path::PathBuf;

use entropy_desktop::desktop_trigger::paths::validate_local_paths;
use tauri::AppHandle;

/// Largest selection a copy transaction accepts.
const MAX_ITEMS: usize = 500;

fn validate(paths: &[PathBuf]) -> Result<(), String> {
    if paths.is_empty() || paths.len() > MAX_ITEMS {
        return Err("Select between 1 and 500 local items".into());
    }
    validate_local_paths(paths).map_err(|error| error.to_string())?;
    Ok(())
}

/// Put the files on the clipboard as a Copy, ready to paste in a file manager.
pub fn copy_files(app: &AppHandle, paths: &[PathBuf]) -> Result<(), String> {
    validate(paths)?;
    platform::copy_files(app, paths)
}

/// Put the newline-separated absolute paths on the clipboard as text.
pub fn copy_paths(app: &AppHandle, paths: &[PathBuf]) -> Result<(), String> {
    validate(paths)?;
    platform::copy_paths(app, paths)
}

#[cfg(target_os = "linux")]
mod platform {
    use std::os::unix::ffi::OsStrExt as _;
    use std::path::PathBuf;
    use std::sync::mpsc;

    use entropy_desktop::desktop_trigger::paths::{
        MAX_SELECTION_PAYLOAD_BYTES, MAX_URI_LINE_BYTES,
    };
    use gtk::gdk;
    use gtk::gio::{self, prelude::FileExt as _};
    use tauri::AppHandle;

    enum Payload {
        Files { uris: Vec<u8>, gnome: Vec<u8> },
        Paths { bytes: Vec<u8>, utf8: bool },
    }

    pub fn copy_files(app: &AppHandle, paths: &[PathBuf]) -> Result<(), String> {
        let mut uris = Vec::with_capacity(paths.len());
        let mut payload = 0;
        for path in paths {
            let uri = gio::File::for_path(path).uri();
            if uri.len() > MAX_URI_LINE_BYTES {
                return Err("A selected path is too long to copy".into());
            }
            payload += uri.len() + 2;
            if payload > MAX_SELECTION_PAYLOAD_BYTES {
                return Err("The selection is too large to copy".into());
            }
            uris.push(uri);
        }
        let mut uri_list = Vec::with_capacity(payload);
        let mut gnome = Vec::with_capacity(5 + payload - paths.len() - 1);
        gnome.extend_from_slice(b"copy\n");
        for (index, uri) in uris.iter().enumerate() {
            uri_list.extend_from_slice(uri.as_bytes());
            uri_list.extend_from_slice(b"\r\n");
            if index != 0 {
                gnome.push(b'\n');
            }
            gnome.extend_from_slice(uri.as_bytes());
        }
        publish_on_main_thread(
            app,
            Payload::Files {
                uris: uri_list,
                gnome,
            },
        )
    }

    pub fn copy_paths(app: &AppHandle, paths: &[PathBuf]) -> Result<(), String> {
        let length = paths
            .iter()
            .map(|path| path.as_os_str().as_bytes().len())
            .sum::<usize>()
            + paths.len().saturating_sub(1);
        if length > MAX_SELECTION_PAYLOAD_BYTES {
            return Err("The selection is too large to copy".into());
        }
        let mut bytes = Vec::with_capacity(length);
        for (index, path) in paths.iter().enumerate() {
            if index != 0 {
                bytes.push(b'\n');
            }
            bytes.extend_from_slice(path.as_os_str().as_bytes());
        }
        let utf8 = std::str::from_utf8(&bytes).is_ok();
        publish_on_main_thread(app, Payload::Paths { bytes, utf8 })
    }

    fn publish_on_main_thread(app: &AppHandle, payload: Payload) -> Result<(), String> {
        if gtk::is_initialized_main_thread() {
            return publish(payload);
        }
        let (tx, rx) = mpsc::sync_channel(1);
        app.run_on_main_thread(move || {
            let _ = tx.send(publish(payload));
        })
        .map_err(|error| format!("The desktop clipboard is not reachable: {error}"))?;
        rx.recv()
            .map_err(|_| "The application is shutting down".to_string())?
    }

    fn publish(payload: Payload) -> Result<(), String> {
        let formats: &[(&str, u32)] = match &payload {
            Payload::Files { .. } => &[
                ("text/uri-list", 0),
                ("x-special/gnome-copied-files", 1),
                ("application/x-kde-cutselection", 2),
            ],
            Payload::Paths { utf8: true, .. } => &[
                ("UTF8_STRING", 0),
                ("text/plain;charset=utf-8", 0),
                ("text/plain", 0),
            ],
            Payload::Paths { utf8: false, .. } => &[("text/plain", 0)],
        };
        let targets = formats
            .iter()
            .map(|(target, info)| gtk::TargetEntry::new(target, gtk::TargetFlags::empty(), *info))
            .collect::<Vec<_>>();
        let clipboard = gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD);
        // GTK owns the callback until another client replaces the selection;
        // neither hiding the wheel nor closing settings drops these bytes.
        if clipboard.set_with_data(&targets, move |_, selection, info| {
            let bytes = match (&payload, info) {
                (Payload::Files { uris, .. }, 0) => Some(uris.as_slice()),
                (Payload::Files { gnome, .. }, 1) => Some(gnome.as_slice()),
                (Payload::Files { .. }, 2) => Some(&b"0"[..]),
                (Payload::Paths { bytes, .. }, 0) => Some(bytes.as_slice()),
                _ => None,
            };
            if let Some(bytes) = bytes {
                selection.set(&selection.target(), 8, bytes);
            }
        }) {
            Ok(())
        } else {
            Err("The desktop did not accept clipboard ownership".into())
        }
    }
}

#[cfg(windows)]
mod platform {
    use std::os::windows::ffi::OsStrExt as _;
    use std::path::PathBuf;

    use tauri::{AppHandle, Manager as _};
    use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND};
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
    };
    use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
    use windows::core::w;

    /// Standard clipboard formats (`winuser.h`).
    const CF_UNICODETEXT: u32 = 13;
    const CF_HDROP: u32 = 15;
    /// `DROPEFFECT_COPY`: the only drop effect ever published.
    const DROPEFFECT_COPY: u32 = 1;
    /// `sizeof(DROPFILES)`.
    const DROPFILES_HEADER_BYTES: u32 = 20;

    pub fn copy_files(app: &AppHandle, paths: &[PathBuf]) -> Result<(), String> {
        // Validation bounds this: at most 256 paths of at most 32 767 UTF-16
        // units each (about 16 MiB), so no extra cap can truncate or overflow.
        let mut hdrop = Vec::with_capacity(
            DROPFILES_HEADER_BYTES as usize
                + paths
                    .iter()
                    .map(|path| path.as_os_str().len().saturating_mul(2) + 2)
                    .sum::<usize>()
                + 2,
        );
        hdrop.extend_from_slice(&DROPFILES_HEADER_BYTES.to_le_bytes()); // pFiles
        hdrop.extend_from_slice(&0_i32.to_le_bytes()); // pt.x
        hdrop.extend_from_slice(&0_i32.to_le_bytes()); // pt.y
        hdrop.extend_from_slice(&0_i32.to_le_bytes()); // fNC
        hdrop.extend_from_slice(&1_i32.to_le_bytes()); // fWide: UTF-16 names
        for path in paths {
            for unit in path.as_os_str().encode_wide() {
                hdrop.extend_from_slice(&unit.to_le_bytes());
            }
            hdrop.extend_from_slice(&0_u16.to_le_bytes());
        }
        hdrop.extend_from_slice(&0_u16.to_le_bytes()); // list terminator

        // SAFETY: plain string registration with a static NUL-terminated name.
        let drop_effect = unsafe { RegisterClipboardFormatW(w!("Preferred DropEffect")) };
        if drop_effect == 0 {
            return Err("Could not register the clipboard drop-effect format".into());
        }

        let hdrop = Global::new(&hdrop)?;
        let effect = Global::new(&DROPEFFECT_COPY.to_le_bytes())?;
        let owner = owner_window(app)?;
        let clipboard = OpenedClipboard::open(owner)?;
        clipboard.empty()?;
        let published = clipboard
            .set(CF_HDROP, hdrop)
            .and_then(|()| clipboard.set(drop_effect, effect));
        if published.is_err() {
            // Never leave a half-published transaction behind.
            let _ = clipboard.empty();
        }
        published
    }

    pub fn copy_paths(app: &AppHandle, paths: &[PathBuf]) -> Result<(), String> {
        // The Windows clipboard carries UTF-16 text only. A path holding unpaired
        // surrogates (not valid UTF-8) cannot be represented without changing it,
        // which GTK rejects identically.
        let mut text = String::new();
        for (index, path) in paths.iter().enumerate() {
            let part = path.to_str().ok_or_else(|| {
                "A selected path cannot be copied as text without changing it".to_string()
            })?;
            if index != 0 {
                text.push('\n');
            }
            text.push_str(part);
        }
        // Match transmute_utf8_string_to_cf_unicodetext in GTK 4.14.2:
        // https://github.com/GNOME/gtk/blob/4.14.2/gdk/win32/gdkclipdrop-win32.c
        let extra_cr = text
            .bytes()
            .enumerate()
            .filter(|(index, byte)| {
                *byte == b'\n' && (*index == 0 || text.as_bytes()[index - 1] != b'\r')
            })
            .count();
        let mut bytes = Vec::with_capacity((text.encode_utf16().count() + extra_cr + 1) * 2);
        let mut previous = 0;
        for unit in text.encode_utf16() {
            if unit == u16::from(b'\n') && previous != u16::from(b'\r') {
                bytes.extend_from_slice(&u16::from(b'\r').to_le_bytes());
            }
            bytes.extend_from_slice(&unit.to_le_bytes());
            previous = unit;
        }
        bytes.extend_from_slice(&0_u16.to_le_bytes());

        let unicode = Global::new(&bytes)?;
        let owner = owner_window(app)?;
        let clipboard = OpenedClipboard::open(owner)?;
        clipboard.empty()?;
        let published = clipboard.set(CF_UNICODETEXT, unicode);
        if published.is_err() {
            let _ = clipboard.empty();
        }
        published
    }

    /// The pre-created wheel window owns the clipboard data. It exists for the
    /// whole session, so the main window may be absent.
    fn owner_window(app: &AppHandle) -> Result<HWND, String> {
        app.get_webview_window("wheel")
            .ok_or_else(|| "The clipboard owner window is not available".to_string())?
            .hwnd()
            .map(|window| HWND(window.0))
            .map_err(|error| format!("The clipboard owner window is not available: {error}"))
    }

    /// A movable global-memory block that is freed unless the clipboard took it.
    struct Global(HGLOBAL);

    impl Global {
        fn new(bytes: &[u8]) -> Result<Self, String> {
            // SAFETY: a fresh allocation is owned by the guard until released.
            let handle = unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes.len()) }
                .map_err(|error| format!("Could not allocate clipboard memory: {error}"))?;
            let block = Self(handle);
            // SAFETY: `handle` is a live movable block of `bytes.len()` bytes;
            // it stays locked only for the copy.
            unsafe {
                let target = GlobalLock(handle);
                if target.is_null() {
                    return Err("Could not lock clipboard memory".into());
                }
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), target.cast::<u8>(), bytes.len());
                // Reports "unlocked" as an error value; there is nothing to act on.
                let _ = GlobalUnlock(handle);
            }
            Ok(block)
        }

        /// The clipboard now owns the block: it must not be freed here.
        fn release_to_system(self) {
            std::mem::forget(self);
        }
    }

    impl Drop for Global {
        fn drop(&mut self) {
            // SAFETY: the block was never handed to the clipboard.
            let _ = unsafe { GlobalFree(Some(self.0)) };
        }
    }

    /// The open clipboard, closed on drop.
    struct OpenedClipboard;

    impl OpenedClipboard {
        fn open(owner: HWND) -> Result<Self, String> {
            // SAFETY: `owner` is the live wheel window; do not block the UI
            // retrying while another application owns an open transaction.
            unsafe { OpenClipboard(Some(owner)) }
                .map(|()| Self)
                .map_err(|error| format!("The clipboard is in use by another application: {error}"))
        }

        /// Clear the clipboard and take ownership for the opened window.
        fn empty(&self) -> Result<(), String> {
            // SAFETY: the clipboard is open on this thread.
            unsafe { EmptyClipboard() }
                .map_err(|error| format!("Could not take the clipboard: {error}"))
        }

        /// Immediate rendering: on success the system owns `block`.
        fn set(&self, format: u32, block: Global) -> Result<(), String> {
            // SAFETY: the clipboard is open; `block` is a movable global block
            // that is only released to the system when the call succeeds.
            match unsafe { SetClipboardData(format, Some(HANDLE(block.0.0))) } {
                Ok(_) => {
                    block.release_to_system();
                    Ok(())
                }
                Err(error) => Err(format!("Could not publish clipboard data: {error}")),
            }
        }
    }

    impl Drop for OpenedClipboard {
        fn drop(&mut self) {
            // SAFETY: closes the clipboard this guard opened.
            let _ = unsafe { CloseClipboard() };
        }
    }
}
