// SPDX-License-Identifier: AGPL-3.0-or-later
//! Windows share sheet (Nearby Sharing, Bluetooth, Mail, ...) through the WinRT
//! `DataTransferManager`, attached to a frontend-supplied owner window.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex, mpsc};

use ::windows::ApplicationModel::DataTransfer::{DataRequestedEventArgs, DataTransferManager};
use ::windows::Foundation::TypedEventHandler;
use ::windows::Storage::{IStorageItem, StorageFile};
use ::windows::Win32::Foundation::{E_FAIL, HWND};
use ::windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use ::windows::Win32::UI::Shell::IDataTransferManagerInterop;
use ::windows::core::{HSTRING, Interface as _};
use ::windows_collections::IIterable;

use super::{
    ActiveGuard, ShareHost, ensure_running, prepare_share, private_share_directory, validate,
};

/// Private ZIP staging for the share currently open in the share sheet. The
/// sheet reads its files after `ShowShareUIForWindow` returns, so the archive
/// lives until the next share or application shutdown.
static SHARE_STAGING: Mutex<Option<tempfile::TempDir>> = Mutex::new(None);

fn replace_share_staging(staging: Option<tempfile::TempDir>) {
    let mut slot = SHARE_STAGING
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *slot = staging;
}

/// Deletes any private ZIP staging left for the share sheet.
pub(super) fn release_share_staging() {
    replace_share_staging(None);
}

/// Archive creation and file resolution run off the UI thread; showing the
/// sheet happens on the thread that owns the window. The receiver reports
/// when the sheet was shown (or why it could not be).
pub(super) fn share(
    paths: &[PathBuf],
    host: Arc<dyn ShareHost>,
) -> Result<mpsc::Receiver<Result<(), String>>, String> {
    ensure_running()?;
    validate(paths)?;
    let window = host.owner_window().ok_or(
        "The Windows share sheet needs an open Entropy window to attach to; open Entropy settings and try again",
    )?;
    static ACTIVE: AtomicBool = AtomicBool::new(false);
    let active = ActiveGuard::acquire(&ACTIVE).ok_or("A share is already being prepared")?;
    let paths = paths.to_vec();
    let (sender, receiver) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let prepared = (|| {
            let temporary = private_share_directory()?;
            let files = prepare_share(&paths, temporary.path())?;
            validate(&files)?;
            let items = resolve_items(&files)?;
            ensure_running()?;
            Ok::<_, String>((temporary, files, items))
        })();
        match prepared {
            Err(error) => {
                drop(active);
                let _ = sender.send(Err(error));
            }
            Ok((temporary, files, items)) => {
                host.run_on_ui_thread(Box::new(move || {
                    let result =
                        ensure_running().and_then(|()| show(window, items, &share_title(&files)));
                    if result.is_ok() {
                        replace_share_staging(Some(temporary));
                    }
                    drop(active);
                    let _ = sender.send(result);
                }));
            }
        }
    });
    Ok(receiver)
}

fn share_title(files: &[PathBuf]) -> String {
    match files {
        [only] => only.file_name().map_or_else(
            || "Entropy".to_string(),
            |name| name.to_string_lossy().into_owned(),
        ),
        files => format!("{} files", files.len()),
    }
}

/// `StorageFile` is a free-threaded (agile) WinRT class, so the resolved
/// items may be created on a worker thread and consumed on the UI thread.
struct StorageItems(Vec<IStorageItem>);

// SAFETY: every element is a `StorageFile` cast to `IStorageItem`;
// `StorageFile` is marked agile, which permits use from any apartment.
unsafe impl Send for StorageItems {}

pub(super) struct ComApartment(bool);

impl ComApartment {
    pub(super) fn enter() -> Self {
        // SAFETY: balanced by `CoUninitialize` in `Drop` when this succeeded.
        // A thread already in another apartment mode is left as it is.
        Self(unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok())
    }
}

impl Drop for ComApartment {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: pairs the successful `CoInitializeEx` above.
            unsafe { CoUninitialize() };
        }
    }
}

/// Opens each local file as a WinRT `StorageFile` (blocks; worker thread only).
fn resolve_items(files: &[PathBuf]) -> Result<StorageItems, String> {
    let _apartment = ComApartment::enter();
    let mut items = Vec::with_capacity(files.len());
    for path in files {
        let describe = |error: ::windows::core::Error| {
            format!("Could not prepare {} for sharing: {error}", path.display())
        };
        let file = StorageFile::GetFileFromPathAsync(&HSTRING::from(path.as_path()))
            .and_then(|operation| operation.join())
            .map_err(describe)?;
        items.push(file.cast::<IStorageItem>().map_err(describe)?);
    }
    Ok(StorageItems(items))
}

/// Shows the system share sheet for `items` on the window `hwnd` (UI thread only).
fn show(hwnd: isize, items: StorageItems, title: &str) -> Result<(), String> {
    let hwnd = HWND(hwnd as *mut core::ffi::c_void);
    let interop = ::windows::core::factory::<DataTransferManager, IDataTransferManagerInterop>()
        .map_err(|e| format!("Windows share sheet is unavailable: {e}"))?;
    // SAFETY: `hwnd` is a live top-level window owned by this thread.
    let manager: DataTransferManager = unsafe { interop.GetForWindow(hwnd) }
        .map_err(|e| format!("Could not attach the share sheet to the window: {e}"))?;

    let pending = Arc::new(Mutex::new(Some(items)));
    let token = Arc::new(AtomicI64::new(0));
    let title = HSTRING::from(title);
    let handler = {
        let token = Arc::clone(&token);
        TypedEventHandler::<DataTransferManager, DataRequestedEventArgs>::new(
            move |sender, args| {
                // One-shot: later shares register their own handler.
                if let Ok(sender) = sender.ok() {
                    let _ = sender.RemoveDataRequested(token.load(Ordering::Acquire));
                }
                let items = pending
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .take()
                    .ok_or_else(|| ::windows::core::Error::from(E_FAIL))?;
                let data = args.ok()?.Request()?.Data()?;
                data.Properties()?.SetTitle(&title)?;
                let items: Vec<Option<IStorageItem>> = items.0.into_iter().map(Some).collect();
                data.SetStorageItems(&IIterable::<IStorageItem>::from(items), true)
            },
        )
    };
    let registered = manager
        .DataRequested(&handler)
        .map_err(|e| format!("Could not register the share data provider: {e}"))?;
    token.store(registered, Ordering::Release);
    // SAFETY: as above.
    if let Err(error) = unsafe { interop.ShowShareUIForWindow(hwnd) } {
        let _ = manager.RemoveDataRequested(registered);
        return Err(format!("Could not show the Windows share sheet: {error}"));
    }
    Ok(())
}
