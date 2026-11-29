// SPDX-License-Identifier: AGPL-3.0-or-later
//! Windows File Explorer / desktop integration for the trigger daemon.
//!
//! Everything here is local-only and read-only:
//!
//! * window classification (`CabinetWClass`, `ExploreWClass`, desktop) by class name,
//! * the selected items of the active Explorer tab (or the desktop) through the
//!   Shell automation objects (`ShellWindows` -> `IWebBrowser2` -> `Document`),
//! * a UI Automation probe confirming that a mouse press landed on an already
//!   selected list item (never on empty space, i.e. rubber-band selection).
//!
//! All COM work runs on one dedicated STA thread so that a hung Explorer can only
//! cost a request timeout: callers wait with a deadline and fail safe (no wheel).

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
    IDispatch, IServiceProvider,
};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationSelectionItemPattern, UIA_DataItemControlTypeId,
    UIA_ListItemControlTypeId, UIA_SelectionItemPatternId,
};
use windows::Win32::UI::Shell::{
    CSIDL_DESKTOP, IShellBrowser, IShellFolderViewDual, IShellWindows, IWebBrowser2,
    SID_STopLevelBrowser, SVGIO_BACKGROUND, SWC_DESKTOP, SWFO_NEEDDISPATCH, ShellWindows,
};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, GA_ROOT, GetAncestor, GetClassNameW, GetForegroundWindow, IsWindowVisible,
    WindowFromPoint,
};
use windows::core::{Interface, w};

use crate::desktop_trigger::paths::{MAX_DROPPED_PATHS, validate_local_paths};

/// Which kind of shell surface a window is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShellSurface {
    /// A File Explorer window (`CabinetWClass` / `ExploreWClass`).
    Explorer,
    /// The desktop (`Progman` / `WorkerW` hosting `SHELLDLL_DefView`).
    Desktop,
}

/// Classify a window class name. Pure; the desktop additionally needs a
/// `SHELLDLL_DefView` child (checked by [`window_surface`]).
pub fn classify_window_class(class: &str) -> Option<ShellSurface> {
    match class {
        "CabinetWClass" | "ExploreWClass" => Some(ShellSurface::Explorer),
        "Progman" | "WorkerW" => Some(ShellSurface::Desktop),
        _ => None,
    }
}

fn class_name(hwnd: HWND) -> Option<String> {
    let mut buffer = [0u16; 64];
    // SAFETY: the buffer outlives the call and the length is derived from it.
    let len = unsafe { GetClassNameW(hwnd, &mut buffer) };
    if len <= 0 {
        return None;
    }
    Some(String::from_utf16_lossy(&buffer[..len as usize]))
}

/// Surface kind of `hwnd`, or None when it is not Explorer or the desktop.
pub fn window_surface(hwnd: HWND) -> Option<ShellSurface> {
    if hwnd.0.is_null() {
        return None;
    }
    let surface = classify_window_class(&class_name(hwnd)?)?;
    if surface == ShellSurface::Desktop {
        // Many unrelated top-level windows are called WorkerW; only the one
        // hosting the desktop icon view counts.
        // SAFETY: plain window lookup with static, NUL-terminated class text.
        let view = unsafe { FindWindowExW(Some(hwnd), None, w!("SHELLDLL_DefView"), None) };
        if view.is_err() {
            return None;
        }
    }
    Some(surface)
}

/// Foreground window as `(hwnd, surface)` when it is Explorer or the desktop.
pub fn foreground_surface() -> Option<(isize, ShellSurface)> {
    // SAFETY: no preconditions.
    let hwnd = unsafe { GetForegroundWindow() };
    window_surface(hwnd).map(|surface| (hwnd.0 as isize, surface))
}

/// Top-level window under the physical screen point, when it is Explorer or the desktop.
pub fn surface_at_point(x: i32, y: i32) -> Option<(isize, ShellSurface)> {
    // SAFETY: no preconditions.
    let root = unsafe {
        let hit = WindowFromPoint(POINT { x, y });
        if hit.0.is_null() {
            return None;
        }
        GetAncestor(hit, GA_ROOT)
    };
    window_surface(root).map(|surface| (root.0 as isize, surface))
}

/// Percent-decode an ASCII URL component into UTF-8 text.
fn percent_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let hex = bytes.get(index + 1..index + 3)?;
            let hex = std::str::from_utf8(hex).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn is_drive_prefix(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

/// Convert an Explorer `LocationURL` (`file:///C:/Users/x`) to `C:\Users\x`.
/// Rejects UNC hosts, shell namespace locations (`::{GUID}`), queries and any
/// scheme other than `file`.
pub fn location_url_to_path(url: &str) -> Option<String> {
    let rest = url.strip_prefix("file:///")?;
    if rest.contains(['?', '#']) {
        return None;
    }
    let decoded = percent_decode(rest)?;
    if decoded.contains('\0') || decoded.contains("::") || !is_drive_prefix(&decoded) {
        return None;
    }
    let path = decoded.replace('/', "\\");
    match path.as_bytes().get(2) {
        None | Some(b'\\') => Some(path),
        Some(_) => None,
    }
}

/// Accept only absolute drive-letter filesystem paths as reported by
/// `FolderItem::Path`. Everything virtual is rejected: `::{GUID}` shell
/// folders (This PC, Recycle Bin, libraries), `search-ms:` results, `shell:`
/// locations, UNC / device paths and alternate data streams.
pub fn explorer_item_path(raw: &str) -> Option<PathBuf> {
    let bytes = raw.as_bytes();
    if bytes.len() < 3 || !is_drive_prefix(raw) || bytes[2] != b'\\' {
        return None;
    }
    if raw.contains('\0') || raw[2..].contains(':') {
        return None;
    }
    Some(PathBuf::from(raw))
}

fn trim_trailing_separators(text: &str) -> &str {
    text.trim_end_matches(['\\', '/'])
}

/// True when the parent directory of `item` is `folder` (case-insensitive).
fn is_direct_child(item: &Path, folder: &str) -> bool {
    let Some(item) = item.to_str() else {
        return false;
    };
    let Some(split) = item.rfind('\\') else {
        return false;
    };
    trim_trailing_separators(&item[..split]).eq_ignore_ascii_case(trim_trailing_separators(folder))
}

/// Turn the raw strings read from Explorer into candidate paths.
///
/// All-or-nothing: if any selected item is not a plain filesystem path the
/// whole selection is rejected. File Explorer windows additionally require
/// the view's `LocationURL` to be a real folder that is the parent of every
/// item (this rejects search results and library/virtual views); the desktop
/// merges two folders, so only the per-item filter applies there.
pub fn selection_from_raw(
    items: &[String],
    folder_url: Option<&str>,
    surface: ShellSurface,
) -> Option<Vec<PathBuf>> {
    if items.is_empty() || items.len() > MAX_DROPPED_PATHS {
        return None;
    }
    let folder = match surface {
        ShellSurface::Explorer => Some(location_url_to_path(folder_url?)?),
        ShellSurface::Desktop => None,
    };
    let mut paths = Vec::with_capacity(items.len());
    for raw in items {
        let path = explorer_item_path(raw)?;
        if let Some(folder) = folder.as_deref()
            && !is_direct_child(&path, folder)
        {
            return None;
        }
        paths.push(path);
    }
    Some(paths)
}

/// Outcome of a press probe.
#[derive(Debug)]
pub enum PressOutcome {
    /// The press was not on a currently selected list item (yet).
    NotSelectedItem,
    /// The press was on a selected item; these are the validated selected paths.
    Selection(Vec<PathBuf>),
    /// UI Automation or the shell objects were unavailable or invalid.
    Failed,
}

/// Pending press probe; poll without blocking.
pub struct PressProbe {
    receiver: Receiver<PressOutcome>,
}

impl PressProbe {
    /// `None` while the worker has not answered yet.
    pub fn poll(&self) -> Option<PressOutcome> {
        match self.receiver.try_recv() {
            Ok(outcome) => Some(outcome),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(PressOutcome::Failed),
        }
    }
}

enum Request {
    Selection {
        window: isize,
        surface: ShellSurface,
        deadline: Instant,
        reply: Sender<Option<Vec<PathBuf>>>,
    },
    Press {
        window: isize,
        surface: ShellSurface,
        point: (i32, i32),
        deadline: Instant,
        reply: Sender<PressOutcome>,
    },
}

/// Handle to the dedicated COM thread. Dropping it lets the thread exit; it is
/// never joined so a stuck Explorer cannot block shutdown.
pub struct ExplorerWorker {
    requests: Sender<Request>,
}

impl ExplorerWorker {
    /// Start the COM thread. None when COM could not be initialised.
    pub fn spawn() -> Option<Self> {
        let (requests, receiver) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::channel();
        thread::Builder::new()
            .name("entropy-explorer-sta".to_string())
            .spawn(move || worker_main(receiver, ready_tx))
            .ok()?;
        match ready_rx.recv_timeout(Duration::from_secs(2)) {
            Ok(true) => Some(Self { requests }),
            _ => None,
        }
    }

    /// Selected paths of `window` (the active tab, or the desktop), waiting at
    /// most `timeout`. None on any failure, timeout or non-filesystem view.
    pub fn resolve_selection(
        &self,
        window: isize,
        surface: ShellSurface,
        timeout: Duration,
    ) -> Option<Vec<PathBuf>> {
        let (reply, receiver) = mpsc::channel();
        let deadline = Instant::now() + timeout;
        self.requests
            .send(Request::Selection {
                window,
                surface,
                deadline,
                reply,
            })
            .ok()?;
        receiver.recv_timeout(timeout).ok().flatten()
    }

    /// Start confirming that a press at the physical screen `point` is on a
    /// selected item of `window`; the answer arrives through the returned probe.
    pub fn begin_press_probe(
        &self,
        window: isize,
        surface: ShellSurface,
        point: (i32, i32),
        timeout: Duration,
    ) -> Option<PressProbe> {
        let (reply, receiver) = mpsc::channel();
        self.requests
            .send(Request::Press {
                window,
                surface,
                point,
                deadline: Instant::now() + timeout,
                reply,
            })
            .ok()?;
        Some(PressProbe { receiver })
    }
}

struct ComContext {
    shell_windows: Option<IShellWindows>,
    automation: Option<IUIAutomation>,
}

impl ComContext {
    fn shell_windows(&mut self) -> windows::core::Result<IShellWindows> {
        if let Some(existing) = &self.shell_windows {
            return Ok(existing.clone());
        }
        // SAFETY: COM is initialised on this thread; the CLSID is the documented ShellWindows class.
        let created: IShellWindows = unsafe {
            CoCreateInstance(&ShellWindows, None::<&windows::core::IUnknown>, CLSCTX_ALL)?
        };
        self.shell_windows = Some(created.clone());
        Ok(created)
    }

    fn automation(&mut self) -> windows::core::Result<IUIAutomation> {
        if let Some(existing) = &self.automation {
            return Ok(existing.clone());
        }
        // SAFETY: COM is initialised on this thread; the CLSID is the documented CUIAutomation class.
        let created: IUIAutomation = unsafe {
            CoCreateInstance(&CUIAutomation, None::<&windows::core::IUnknown>, CLSCTX_ALL)?
        };
        self.automation = Some(created.clone());
        Ok(created)
    }

    /// Drop cached interfaces after a failure so the next request reconnects
    /// (Explorer restarts invalidate them).
    fn invalidate(&mut self) {
        self.shell_windows = None;
        self.automation = None;
    }
}

fn worker_main(requests: Receiver<Request>, ready: Sender<bool>) {
    // SAFETY: balanced with CoUninitialize below; this thread owns every COM pointer it creates.
    let init = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    if init.is_err() {
        let _ = ready.send(false);
        return;
    }
    let _ = ready.send(true);
    let mut context = ComContext {
        shell_windows: None,
        automation: None,
    };
    while let Ok(request) = requests.recv() {
        match request {
            Request::Selection {
                window,
                surface,
                deadline,
                reply,
            } => {
                let result = if Instant::now() >= deadline {
                    None
                } else {
                    selection_for(&mut context, window, surface, deadline)
                };
                let _ = reply.send(result);
            }
            Request::Press {
                window,
                surface,
                point,
                deadline,
                reply,
            } => {
                let outcome = if Instant::now() >= deadline {
                    PressOutcome::Failed
                } else {
                    press_outcome(&mut context, window, surface, point, deadline)
                };
                let _ = reply.send(outcome);
            }
        }
    }
    drop(context);
    // SAFETY: matches the successful CoInitializeEx above.
    unsafe { CoUninitialize() };
}

struct RawSelection {
    items: Vec<String>,
    folder_url: Option<String>,
}

fn selection_for(
    context: &mut ComContext,
    window: isize,
    surface: ShellSurface,
    deadline: Instant,
) -> Option<Vec<PathBuf>> {
    let shell_windows = context.shell_windows().ok()?;
    let raw = match read_raw_selection(&shell_windows, window, surface, deadline) {
        Ok(raw) => raw?,
        Err(_) => {
            context.invalidate();
            return None;
        }
    };
    let candidates = selection_from_raw(&raw.items, raw.folder_url.as_deref(), surface)?;
    validate_local_paths(&candidates).ok()
}

fn press_outcome(
    context: &mut ComContext,
    window: isize,
    surface: ShellSurface,
    point: (i32, i32),
    deadline: Instant,
) -> PressOutcome {
    let Ok(automation) = context.automation() else {
        return PressOutcome::Failed;
    };
    // SAFETY: COM calls on the owning STA thread.
    match unsafe { press_is_selected_item(&automation, point) } {
        Ok(true) => {}
        Ok(false) => return PressOutcome::NotSelectedItem,
        Err(_) => {
            context.invalidate();
            return PressOutcome::Failed;
        }
    }
    match selection_for(context, window, surface, deadline) {
        Some(paths) => PressOutcome::Selection(paths),
        None => PressOutcome::Failed,
    }
}

/// True when the element under `point` (or one of its closest ancestors) is a
/// list item whose `SelectionItemPattern.IsSelected` is set.
///
/// # Safety
/// Must run on the thread that created `automation`.
unsafe fn press_is_selected_item(
    automation: &IUIAutomation,
    point: (i32, i32),
) -> windows::core::Result<bool> {
    unsafe {
        let mut element = automation.ElementFromPoint(POINT {
            x: point.0,
            y: point.1,
        })?;
        let walker = automation.ControlViewWalker()?;
        // Detail views answer with a cell inside the row, so look a few levels up.
        for _ in 0..4 {
            let control_type = element.CurrentControlType()?;
            if control_type == UIA_ListItemControlTypeId
                || control_type == UIA_DataItemControlTypeId
            {
                let pattern: IUIAutomationSelectionItemPattern =
                    element.GetCurrentPatternAs(UIA_SelectionItemPatternId)?;
                return Ok(pattern.CurrentIsSelected()?.as_bool());
            }
            element = match walker.GetParentElement(&element) {
                Ok(parent) => parent,
                Err(_) => return Ok(false),
            };
        }
        Ok(false)
    }
}

fn read_raw_selection(
    shell_windows: &IShellWindows,
    window: isize,
    surface: ShellSurface,
    deadline: Instant,
) -> windows::core::Result<Option<RawSelection>> {
    // SAFETY: COM calls on the owning STA thread with interfaces created there.
    unsafe {
        match surface {
            ShellSurface::Explorer => {
                let Some(browser) = active_explorer_tab(shell_windows, window, deadline)? else {
                    return Ok(None);
                };
                let folder_url = browser.LocationURL().ok().map(|url| url.to_string());
                let view: IShellFolderViewDual = browser.Document()?.cast()?;
                Ok(read_items(&view, deadline)?.map(|items| RawSelection { items, folder_url }))
            }
            ShellSurface::Desktop => {
                let mut found = 0i32;
                let dispatch = shell_windows.FindWindowSW(
                    &VARIANT::from(CSIDL_DESKTOP as i32),
                    &VARIANT::default(),
                    SWC_DESKTOP,
                    &mut found,
                    SWFO_NEEDDISPATCH,
                )?;
                let provider: IServiceProvider = dispatch.cast()?;
                let browser: IShellBrowser = provider.QueryService(&SID_STopLevelBrowser)?;
                let shell_view = browser.QueryActiveShellView()?;
                let background: IDispatch = shell_view.GetItemObject(SVGIO_BACKGROUND)?;
                let view: IShellFolderViewDual = background.cast()?;
                Ok(read_items(&view, deadline)?.map(|items| RawSelection {
                    items,
                    folder_url: None,
                }))
            }
        }
    }
}

/// `FolderItem.Path` of every selected item; None when nothing or too much is selected.
///
/// # Safety
/// Must run on the STA thread that owns `view`.
unsafe fn read_items(
    view: &IShellFolderViewDual,
    deadline: Instant,
) -> windows::core::Result<Option<Vec<String>>> {
    unsafe {
        let selected = view.SelectedItems()?;
        let count = selected.Count()?;
        if count <= 0 || count as usize > MAX_DROPPED_PATHS {
            return Ok(None);
        }
        let mut items = Vec::with_capacity(count as usize);
        for index in 0..count {
            if Instant::now() >= deadline {
                return Ok(None);
            }
            let item = selected.Item(&VARIANT::from(index))?;
            items.push(item.Path()?.to_string());
        }
        Ok(Some(items))
    }
}

/// The browser of the visible tab of the Explorer window `window`.
///
/// Every tab of a Windows 11 Explorer window reports the same frame `HWND`;
/// the active one is the browser whose `ShellTabWindowClass` window is visible.
///
/// # Safety
/// Must run on the STA thread that owns `shell_windows`.
unsafe fn active_explorer_tab(
    shell_windows: &IShellWindows,
    window: isize,
    deadline: Instant,
) -> windows::core::Result<Option<IWebBrowser2>> {
    unsafe {
        let count = shell_windows.Count()?;
        let mut candidates = Vec::new();
        for index in 0..count {
            if Instant::now() >= deadline {
                return Ok(None);
            }
            let Ok(dispatch) = shell_windows.Item(&VARIANT::from(index)) else {
                continue;
            };
            let Ok(browser) = dispatch.cast::<IWebBrowser2>() else {
                continue;
            };
            if browser.HWND().is_ok_and(|frame| frame.0 == window) {
                candidates.push(browser);
            }
        }
        if candidates.len() <= 1 {
            return Ok(candidates.pop());
        }
        let mut visible = candidates.into_iter().filter(|browser| {
            let tab = browser
                .cast::<IServiceProvider>()
                .and_then(|provider| provider.QueryService::<IShellBrowser>(&SID_STopLevelBrowser))
                .and_then(|shell_browser| shell_browser.GetWindow());
            tab.is_ok_and(|tab| IsWindowVisible(tab).as_bool())
        });
        let first = visible.next();
        // Ambiguous (several visible tabs): fail safe rather than guess.
        Ok(if visible.next().is_some() {
            None
        } else {
            first
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn foreground_classes_are_gated() {
        assert_eq!(
            classify_window_class("CabinetWClass"),
            Some(ShellSurface::Explorer)
        );
        assert_eq!(
            classify_window_class("ExploreWClass"),
            Some(ShellSurface::Explorer)
        );
        assert_eq!(
            classify_window_class("Progman"),
            Some(ShellSurface::Desktop)
        );
        assert_eq!(
            classify_window_class("WorkerW"),
            Some(ShellSurface::Desktop)
        );
        for other in [
            "",
            "Chrome_WidgetWin_1",
            "Shell_TrayWnd",
            "cabinetwclass",
            "CabinetWClassX",
            "GtkWindow",
        ] {
            assert_eq!(classify_window_class(other), None, "{other}");
        }
    }

    #[test]
    fn item_filter_rejects_virtual_and_remote_paths() {
        for rejected in [
            "",
            "C:",
            "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}",
            "::{645FF040-5081-101B-9F08-00AA002F954E}",
            "C:\\dir\\::{645FF040-5081-101B-9F08-00AA002F954E}",
            "search-ms:displayname=x&crumb=location:C%3A%5C",
            "shell:Downloads",
            "\\\\server\\share\\a.txt",
            "\\\\?\\C:\\a.txt",
            "\\\\?\\UNC\\server\\share\\a.txt",
            "\\\\.\\PhysicalDrive0",
            "C:/dir/a.txt",
            "C:a.txt",
            "C:\\dir\\a.txt:stream",
            "https://example.com/a.txt",
        ] {
            assert_eq!(explorer_item_path(rejected), None, "{rejected}");
        }
        assert_eq!(
            explorer_item_path("C:\\Users\\a b\\x.png"),
            Some(PathBuf::from("C:\\Users\\a b\\x.png"))
        );
        assert!(explorer_item_path("d:\\x.txt").is_some());
    }

    #[test]
    fn location_urls_must_be_local_folders() {
        assert_eq!(
            location_url_to_path("file:///C:/Users/a%20b/Pictures").as_deref(),
            Some("C:\\Users\\a b\\Pictures")
        );
        assert_eq!(location_url_to_path("file:///D:/").as_deref(), Some("D:\\"));
        assert_eq!(
            location_url_to_path("file:///C:/caf%C3%A9").as_deref(),
            Some("C:\\café")
        );
        for rejected in [
            "",
            "file://server/share/dir",
            "file:///::{20D04FE0-3AEA-1069-A2D8-08002B30309D}",
            "search-ms:query=x",
            "shell:RecycleBinFolder",
            "https://example.com/",
            "file:///C:/bad%zz",
            "file:///C:/dir?x=1",
            "file:///relative/dir",
        ] {
            assert_eq!(location_url_to_path(rejected), None, "{rejected}");
        }
    }

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| (*item).to_string()).collect()
    }

    #[test]
    fn explorer_selection_requires_real_parent_folder() {
        let ok = selection_from_raw(
            &strings(&["C:\\Users\\a\\x.png", "c:\\users\\A\\y.png"]),
            Some("file:///C:/Users/a"),
            ShellSurface::Explorer,
        );
        assert_eq!(ok.map(|paths| paths.len()), Some(2));

        // Search results: real file paths, but the view is a search folder.
        assert_eq!(
            selection_from_raw(
                &strings(&["C:\\Users\\a\\x.png"]),
                Some("search-ms:query=x"),
                ShellSurface::Explorer
            ),
            None
        );
        // Item outside the folder shown (virtual/grouped views).
        assert_eq!(
            selection_from_raw(
                &strings(&["C:\\Other\\x.png"]),
                Some("file:///C:/Users/a"),
                ShellSurface::Explorer
            ),
            None
        );
        // Missing location fails closed.
        assert_eq!(
            selection_from_raw(&strings(&["C:\\a\\x.png"]), None, ShellSurface::Explorer),
            None
        );
        // Drive root folder.
        assert!(
            selection_from_raw(
                &strings(&["D:\\x.png"]),
                Some("file:///D:/"),
                ShellSurface::Explorer
            )
            .is_some()
        );
    }

    #[test]
    fn selection_is_all_or_nothing() {
        assert_eq!(
            selection_from_raw(
                &strings(&[
                    "C:\\Users\\a\\Desktop\\x.png",
                    "::{645FF040-5081-101B-9F08-00AA002F954E}"
                ]),
                None,
                ShellSurface::Desktop
            ),
            None
        );
        assert_eq!(
            selection_from_raw(
                &strings(&["\\\\server\\share\\x"]),
                None,
                ShellSurface::Desktop
            ),
            None
        );
        assert_eq!(selection_from_raw(&[], None, ShellSurface::Desktop), None);
        assert!(
            selection_from_raw(
                &strings(&[
                    "C:\\Users\\Public\\Desktop\\x.png",
                    "C:\\Users\\a\\Desktop\\y.png"
                ]),
                None,
                ShellSurface::Desktop
            )
            .is_some()
        );
        let too_many = vec!["C:\\x\\a.png".to_string(); MAX_DROPPED_PATHS + 1];
        assert_eq!(
            selection_from_raw(&too_many, Some("file:///C:/x"), ShellSurface::Explorer),
            None
        );
    }
}
