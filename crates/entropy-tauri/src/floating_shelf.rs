// SPDX-License-Identifier: AGPL-3.0-or-later
//! Floating shelf: a persistent utility window that collects file paths and
//! hands them to other applications as native Copy-only file drags.
//!
//! Port of the GTK shelf (`entropy-app/src/floating_shelf.rs`). Rust owns the
//! model: absolute paths never reach the dedicated `shelf` WebView, which gets
//! opaque row ids plus display text and can only name a row id.
//!
//! * **Entry**: [`show`] validates the selection as one transaction, merges it
//!   (deduplicated, at most [`MAX_ITEMS`], atomically) and presents the window.
//! * **Presentation**: the window is built on the first show, then reused. It
//!   is revealed only after the renderer reports that it rendered the themed
//!   payload ([`shelf_rendered`]); a hidden WebView never has to run
//!   `requestAnimationFrame`. The first reveal is centred on the pointer inside
//!   the monitor work area. The window stays above others, on every desktop,
//!   out of the taskbar, and never takes focus until the user clicks it.
//! * **Drag out**: row and "Drag all" gestures call [`shelf_begin_drag`]; the
//!   platform backend starts a real OS drag (GTK `text/uri-list` on X11, OLE
//!   `CF_HDROP` on Windows) that offers Copy only.
//! * **Drop in**: dropped files are validated exactly like shelf entries.
//! * **Edge pin**: left, right or free, inside the monitor work area (X11 and
//!   Windows; hidden on Wayland where clients cannot position windows).
//! * **Close**: closing hides the window and empties the shelf; the WebView is
//!   reused by the next show.

mod geometry;
mod item;

pub(crate) use item::decode_thumbnail;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(windows)]
mod win32;

#[cfg(target_os = "linux")]
use linux as native;
#[cfg(windows)]
use win32 as native;

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};
use std::thread;
use std::time::Duration;

use entropy_desktop::desktop_trigger::paths::{MAX_DROPPED_PATHS, validate_local_paths};
use serde::{Deserialize, Serialize};
use tauri::{
    AppHandle, DragDropEvent, Emitter, LogicalSize, Manager, PhysicalPosition, WebviewUrl,
    WebviewWindow, WebviewWindowBuilder, WindowEvent,
};

use geometry::Edge;

/// Label of the dedicated shelf window; every command is scoped to it.
pub const LABEL: &str = "shelf";
/// Page the shelf window loads (a Vite entry next to `index.html`).
const URL: &str = "shelf.html";
/// Title of the shelf window.
const TITLE: &str = "Entropy Shelf";

/// Maximum number of items the shelf holds to bound memory.
pub const MAX_ITEMS: usize = 500;
/// Shelf window width in logical pixels.
const WIDTH: f64 = 320.0;
/// Shelf window minimum height in logical pixels.
const MIN_HEIGHT: f64 = 200.0;
/// Shelf window maximum height in logical pixels.
const MAX_HEIGHT: f64 = 800.0;
/// Logical height one row adds to the initial window height.
const ROW_HEIGHT: f64 = 48.0;
/// Logical height of the header and padding in the initial window height.
const CHROME_HEIGHT: f64 = 80.0;

/// Thumbnail decodes allowed at once.
const THUMBNAILS_IN_FLIGHT: usize = 4;
/// The renderer must acknowledge a themed render within this time.
const RENDER_TIMEOUT: Duration = Duration::from_secs(10);
/// Polling step and count while the window manager sizes the new window.
const SETTLE_STEP: Duration = Duration::from_millis(25);
const SETTLE_STEPS: u32 = 40;

/// `shelf_begin_drag` rejection: a drag is already running.
const DRAG_BUSY: &str = "shelf-drag-busy";
/// `shelf_thumbnail` rejection: too many decodes at once; retry later.
const THUMBNAIL_BUSY: &str = "shelf-thumbnail-busy";
/// `shelf_thumbnail` rejection: no preview for this row; keep the icon.
const THUMBNAIL_UNAVAILABLE: &str = "shelf-thumbnail-unavailable";

// ── Model ──────────────────────────────────────────────────

/// Which screen edge the shelf is pinned to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Pin {
    None,
    Left,
    Right,
}

impl Pin {
    /// The pin button cycles none, left, right, none.
    fn next(self) -> Self {
        match self {
            Pin::None => Pin::Left,
            Pin::Left => Pin::Right,
            Pin::Right => Pin::None,
        }
    }
}

struct Item {
    id: String,
    path: PathBuf,
    display: item::Display,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WindowState {
    Absent,
    Building,
    Built,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Visibility {
    Hidden,
    /// Waiting for the renderer to confirm it rendered `revision` (or later).
    Pending {
        anchor: Option<(i32, i32)>,
        revision: u64,
    },
    Visible,
}

struct Shelf {
    items: Vec<Item>,
    next_id: u64,
    /// Bumped on every change the renderer displays.
    revision: u64,
    /// Bumped each time the shelf starts waiting for a render.
    episode: u64,
    pin: Pin,
    pin_available: bool,
    window: WindowState,
    visibility: Visibility,
    drag_active: bool,
    /// The window currently accepts focus (the user clicked it).
    interacting: bool,
    hover: bool,
    thumbnails: usize,
}

impl Default for Shelf {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            next_id: 1,
            revision: 0,
            episode: 0,
            pin: Pin::None,
            pin_available: false,
            window: WindowState::Absent,
            visibility: Visibility::Hidden,
            drag_active: false,
            interacting: false,
            hover: false,
            thumbnails: 0,
        }
    }
}

/// One displayed row; never contains a path.
#[derive(Debug, Clone, Serialize)]
pub struct ItemView {
    id: String,
    #[serde(flatten)]
    display: item::Display,
}

/// Everything the renderer displays.
#[derive(Debug, Clone, Serialize)]
pub struct ShelfPayload {
    revision: u64,
    items: Vec<ItemView>,
    max: usize,
    pin: Pin,
    pin_available: bool,
}

impl Shelf {
    /// A change the renderer must display. A pending reveal now waits for it.
    fn touch(&mut self) {
        self.revision += 1;
        if let Visibility::Pending { anchor, .. } = self.visibility {
            self.visibility = Visibility::Pending {
                anchor,
                revision: self.revision,
            };
        }
    }

    fn payload(&self) -> ShelfPayload {
        ShelfPayload {
            revision: self.revision,
            items: self
                .items
                .iter()
                .map(|item| ItemView {
                    id: item.id.clone(),
                    display: item.display.clone(),
                })
                .collect(),
            max: MAX_ITEMS,
            pin: self.pin,
            pin_available: self.pin_available,
        }
    }

    /// Paths of `incoming` that are not on the shelf yet. The whole selection
    /// is rejected, and nothing is added, when it would exceed the quota.
    fn additions(&self, incoming: &[PathBuf]) -> Result<Vec<PathBuf>, String> {
        let mut seen: HashSet<&PathBuf> = self.items.iter().map(|item| &item.path).collect();
        let additions: Vec<PathBuf> = incoming
            .iter()
            .filter(|path| seen.insert(path))
            .cloned()
            .collect();
        if self.items.len() + additions.len() > MAX_ITEMS {
            return Err(format!(
                "The shelf holds at most {MAX_ITEMS} items; remove items first"
            ));
        }
        Ok(additions)
    }

    /// Append already checked [`Self::additions`]. Returns whether anything changed.
    fn add(&mut self, additions: Vec<PathBuf>) -> bool {
        if additions.is_empty() {
            return false;
        }
        for path in additions {
            let id = format!("{:x}", self.next_id);
            self.next_id += 1;
            let display = item::Display::of(&path);
            self.items.push(Item { id, path, display });
        }
        self.touch();
        true
    }

    fn find(&self, id: &str) -> Option<&Item> {
        self.items.iter().find(|item| item.id == id)
    }

    fn remove(&mut self, id: &str) -> bool {
        let Some(index) = self.items.iter().position(|item| item.id == id) else {
            return false;
        };
        self.items.remove(index);
        self.touch();
        true
    }

    fn clear(&mut self) -> bool {
        if self.items.is_empty() {
            return false;
        }
        self.items.clear();
        self.touch();
        true
    }

    fn paths(&self) -> Vec<PathBuf> {
        self.items.iter().map(|item| item.path.clone()).collect()
    }
}

/// Native managed state: the one shelf.
#[derive(Default)]
pub struct ShelfState {
    shelf: Mutex<Shelf>,
}

impl ShelfState {
    fn lock(&self) -> MutexGuard<'_, Shelf> {
        self.shelf.lock().expect("shelf lock")
    }
}

fn state(app: &AppHandle) -> &ShelfState {
    app.state::<ShelfState>().inner()
}

/// Reject the whole selection on an unsafe path or quota violation.
fn validated_paths(paths: &[PathBuf]) -> Result<Vec<PathBuf>, String> {
    if paths.len() > MAX_ITEMS {
        return Err(format!("The shelf holds at most {MAX_ITEMS} items"));
    }
    validate_local_paths(paths).map_err(|error| error.to_string())
}

/// Cached paths may have changed since collection. Single-item and Drag All
/// recheck every ancestor immediately before exporting and never omit failed
/// items. One transaction validates at most [`MAX_DROPPED_PATHS`] paths, so a
/// full shelf is checked in chunks.
fn export_paths(paths: &[PathBuf]) -> Result<Vec<PathBuf>, String> {
    if paths.is_empty() {
        return Err("The shelf is empty".into());
    }
    let mut validated = Vec::with_capacity(paths.len());
    for chunk in paths.chunks(MAX_DROPPED_PATHS) {
        validated.extend(validate_local_paths(chunk).map_err(|error| error.to_string())?);
    }
    Ok(validated)
}

/// Initial logical height for `count` rows.
fn default_height(count: usize) -> f64 {
    (count.min(MAX_ITEMS) as f64 * ROW_HEIGHT + CHROME_HEIGHT).clamp(MIN_HEIGHT, MAX_HEIGHT)
}

fn error_text(error: impl std::fmt::Display) -> String {
    error.to_string()
}

// ── Events to the renderer ─────────────────────────────────

fn emit_items(app: &AppHandle, payload: &ShelfPayload) {
    let _ = app.emit_to(LABEL, "shelf:items", payload);
}

fn notice(app: &AppHandle, message: &str) {
    let _ = app.emit_to(LABEL, "shelf:notice", message);
}

/// Tell the renderer whether a file drag is over the shelf (changes only).
pub(crate) fn set_hover(app: &AppHandle, hover: bool) {
    {
        let mut shelf = state(app).lock();
        if shelf.hover == hover {
            return;
        }
        shelf.hover = hover;
    }
    let _ = app.emit_to(LABEL, "shelf:drop-hover", hover);
}

// ── Public entry points ────────────────────────────────────

/// Show the shelf with `paths`. If the shelf already exists, appends new
/// (non-duplicate) paths and presents the window again.
pub fn show(app: &AppHandle, paths: &[PathBuf]) -> Result<(), String> {
    let paths = validated_paths(paths)?;
    let hidden = matches!(state(app).lock().visibility, Visibility::Hidden);
    // Where the wheel was: the first show centres on the pointer.
    let anchor = if hidden {
        crate::cursor::position().ok()
    } else {
        None
    };

    let mut shelf = state(app).lock();
    let additions = shelf.additions(&paths)?;
    shelf.add(additions);
    let visibility = shelf.visibility;
    match visibility {
        Visibility::Visible => {
            let payload = shelf.payload();
            drop(shelf);
            emit_items(app, &payload);
            raise(app);
        }
        Visibility::Pending { .. } => {
            let payload = shelf.payload();
            drop(shelf);
            emit_items(app, &payload);
        }
        Visibility::Hidden => {
            // A reveal always waits for a render that includes this show.
            shelf.touch();
            shelf.episode += 1;
            let (episode, revision) = (shelf.episode, shelf.revision);
            shelf.visibility = Visibility::Pending { anchor, revision };
            let build = shelf.window == WindowState::Absent;
            if build {
                shelf.window = WindowState::Building;
            }
            let payload = shelf.payload();
            drop(shelf);
            if build {
                spawn_create(app.clone());
            } else {
                emit_items(app, &payload);
            }
            arm_watchdog(app.clone(), episode);
        }
    }
    Ok(())
}

/// Accept a native file drop. Validation is the same as for [`show`]; a
/// rejected drop adds nothing and tells the renderer why.
pub(crate) fn accept_drop(app: &AppHandle, paths: Vec<PathBuf>) -> bool {
    match merge_visible(app, &paths) {
        Ok(()) => true,
        Err(message) => {
            notice(app, &message);
            false
        }
    }
}

fn merge_visible(app: &AppHandle, paths: &[PathBuf]) -> Result<(), String> {
    let paths = validated_paths(paths)?;
    let mut shelf = state(app).lock();
    if shelf.visibility != Visibility::Visible {
        return Err("The shelf is not open".into());
    }
    let additions = shelf.additions(&paths)?;
    if !shelf.add(additions) {
        return Ok(());
    }
    let payload = shelf.payload();
    drop(shelf);
    emit_items(app, &payload);
    Ok(())
}

/// A native drag ended (dropped, cancelled or failed).
pub(crate) fn drag_finished(app: &AppHandle) {
    state(app).lock().drag_active = false;
}

// ── Window lifecycle ───────────────────────────────────────

/// Build the window off the event loop thread: creating a WebView from an
/// event handler can deadlock, and the runtime marshals native work back.
fn spawn_create(app: AppHandle) {
    let worker = app.clone();
    let spawned = thread::Builder::new()
        .name("entropy-shelf-window".into())
        .spawn(move || match create_window(&worker) {
            Ok(()) => {
                // The page may have fetched its payload before the backend
                // reported pin support; send it again.
                let payload = {
                    let mut shelf = state(&worker).lock();
                    shelf.window = WindowState::Built;
                    shelf.touch();
                    shelf.payload()
                };
                emit_items(&worker, &payload);
            }
            Err(error) => fail_create(&worker, &error),
        });
    if let Err(error) = spawned {
        fail_create(&app, &error.to_string());
    }
}

/// The window could not be built: a later show builds it again.
fn fail_create(app: &AppHandle, error: &str) {
    state(app).lock().window = WindowState::Absent;
    abort_show(app, &format!("Could not open the shelf: {error}"));
}

fn create_window(app: &AppHandle) -> Result<(), String> {
    let height = default_height(state(app).lock().items.len());
    let window = WebviewWindowBuilder::new(app, LABEL, WebviewUrl::App(URL.into()))
        .title(TITLE)
        .inner_size(WIDTH, height)
        .min_inner_size(WIDTH, MIN_HEIGHT)
        .decorations(false)
        .transparent(true)
        .resizable(true)
        .minimizable(false)
        .always_on_top(true)
        .skip_taskbar(true)
        .visible_on_all_workspaces(true)
        .visible(false)
        .focused(false)
        .focusable(false)
        .build()
        .inspect(crate::native_window::initialize_material)
        .map_err(error_text)?;
    let pin_available = match native::prepare(app, &window) {
        Ok(available) => available,
        Err(error) => {
            let _ = window.destroy();
            return Err(error);
        }
    };
    state(app).lock().pin_available = pin_available;
    let handle = app.clone();
    window.on_window_event(move |event| on_window_event(&handle, event));
    Ok(())
}

fn on_window_event(app: &AppHandle, event: &WindowEvent) {
    match event {
        // The WebView is reused: closing hides the window and empties the shelf.
        WindowEvent::CloseRequested { api, .. } => {
            api.prevent_close();
            close(app);
        }
        WindowEvent::Destroyed => {
            let mut shelf = state(app).lock();
            shelf.window = WindowState::Absent;
            shelf.visibility = Visibility::Hidden;
            shelf.items.clear();
            shelf.pin = Pin::None;
            shelf.hover = false;
            shelf.touch();
        }
        WindowEvent::DragDrop(event) => drag_drop(app, event),
        _ => {}
    }
}

/// Tauri's native drop events: the only drop path on Windows, and on X11 the
/// fallback when WebKit still owns the drop destination (`linux.rs`).
fn drag_drop(app: &AppHandle, event: &DragDropEvent) {
    match event {
        DragDropEvent::Enter { paths, .. } => set_hover(app, !paths.is_empty()),
        DragDropEvent::Drop { paths, .. } => {
            set_hover(app, false);
            accept_drop(app, paths.clone());
        }
        DragDropEvent::Leave => set_hover(app, false),
        _ => {}
    }
}

fn close(app: &AppHandle) {
    let payload = {
        let mut shelf = state(app).lock();
        shelf.items.clear();
        shelf.pin = Pin::None;
        shelf.visibility = Visibility::Hidden;
        shelf.hover = false;
        shelf.touch();
        shelf.payload()
    };
    if let Some(window) = app.get_webview_window(LABEL) {
        let _ = window.hide();
    }
    emit_items(app, &payload);
}

/// Give up on a show that can never be presented: report it and leave an
/// empty, hidden shelf instead of items nobody can see.
fn abort_show(app: &AppHandle, message: &str) {
    {
        let mut shelf = state(app).lock();
        shelf.visibility = Visibility::Hidden;
        shelf.items.clear();
        shelf.touch();
    }
    crate::actions::status_error(app, message);
}

/// One-shot guard: a renderer that never acknowledges must not leave the user
/// with a shelf action that silently does nothing.
fn arm_watchdog(app: AppHandle, episode: u64) {
    let _ = thread::Builder::new()
        .name("entropy-shelf-watchdog".into())
        .spawn(move || {
            thread::sleep(RENDER_TIMEOUT);
            let waiting = {
                let shelf = state(&app).lock();
                shelf.episode == episode && matches!(shelf.visibility, Visibility::Pending { .. })
            };
            if waiting {
                abort_show(&app, "The shelf did not finish loading");
            }
        });
}

/// Present again without moving: visible, unminimized, above everything.
fn raise(app: &AppHandle) {
    let handle = app.clone();
    let _ = thread::Builder::new()
        .name("entropy-shelf-raise".into())
        .spawn(move || {
            let Some(window) = handle.get_webview_window(LABEL) else {
                return;
            };
            let _ = window.show();
            let _ = window.unminimize();
            let _ = window.set_always_on_top(true);
            native::pin_utility(&handle, &window);
        });
}

/// Show the rendered window: sized for its items, centred on `anchor` (the
/// pointer where the wheel was) inside the monitor work area, never focused.
fn reveal(app: &AppHandle, anchor: Option<(i32, i32)>) -> Result<(), String> {
    let window = app
        .get_webview_window(LABEL)
        .ok_or("The shelf window is not available")?;
    let height = {
        let mut shelf = state(app).lock();
        shelf.interacting = false;
        default_height(shelf.items.len())
    };
    window.set_focusable(false).map_err(error_text)?;
    window
        .set_size(LogicalSize::new(WIDTH, height))
        .map_err(error_text)?;
    window.set_always_on_top(true).map_err(error_text)?;
    if let Some(anchor) = anchor {
        let scale = window.scale_factor().unwrap_or(1.0).max(1.0);
        let size = (
            (WIDTH * scale).round() as u32,
            (height * scale).round() as u32,
        );
        if let Some(area) = native::work_area(&window, anchor) {
            let (x, y) = geometry::centered_origin(anchor, size, area);
            window
                .set_position(PhysicalPosition::new(x, y))
                .map_err(error_text)?;
        }
    }
    window.show().map_err(error_text)?;
    settle(app, &window, anchor);
    Ok(())
}

/// Once the window manager has framed the window, centre it with its real
/// outer size and keep it above everything on every desktop. Bounded.
fn settle(app: &AppHandle, window: &WebviewWindow, anchor: Option<(i32, i32)>) {
    let mut last = None;
    for _ in 0..SETTLE_STEPS {
        thread::sleep(SETTLE_STEP);
        if state(app).lock().visibility != Visibility::Visible {
            return;
        }
        let Ok(size) = window.outer_size() else {
            continue;
        };
        if size.width == 0 || size.height == 0 || last != Some(size) {
            last = Some(size);
            continue;
        }
        if let Some(anchor) = anchor
            && let Some(area) = native::work_area(window, anchor)
        {
            let origin = geometry::centered_origin(anchor, (size.width, size.height), area);
            let current = window.outer_position().ok().map(|p| (p.x, p.y));
            if current != Some(origin) {
                let _ = window.set_position(PhysicalPosition::new(origin.0, origin.1));
            }
        }
        break;
    }
    native::pin_utility(app, window);
}

/// Position the shelf at a screen edge of the monitor work area it is on.
fn apply_pin(window: &WebviewWindow, pin: Pin) -> Result<(), String> {
    let edge = match pin {
        Pin::None => return Ok(()),
        Pin::Left => Edge::Left,
        Pin::Right => Edge::Right,
    };
    let size = window.outer_size().map_err(error_text)?;
    let position = window.outer_position().map_err(error_text)?;
    let centre = (
        position.x.saturating_add((size.width / 2) as i32),
        position.y.saturating_add((size.height / 2) as i32),
    );
    let area = native::work_area(window, centre).ok_or("Monitor work area is unavailable")?;
    let (x, y) = geometry::edge_pinned_origin(edge, area, (size.width, size.height));
    window
        .set_position(PhysicalPosition::new(x, y))
        .map_err(error_text)
}

// ── Commands (shelf window only) ───────────────────────────

fn require_shelf(window: &WebviewWindow) -> Result<(), String> {
    if window.label() == LABEL {
        Ok(())
    } else {
        Err("Shelf commands require the shelf window".into())
    }
}

/// Current rows for a freshly loaded page.
#[tauri::command]
pub fn shelf_state(window: WebviewWindow) -> Result<ShelfPayload, String> {
    require_shelf(&window)?;
    Ok(state(window.app_handle()).lock().payload())
}

/// The renderer committed the themed payload `revision`. A pending reveal
/// proceeds once the rendered revision covers every merged change.
#[tauri::command]
pub fn shelf_rendered(window: WebviewWindow, revision: u64) -> Result<(), String> {
    require_shelf(&window)?;
    let app = window.app_handle().clone();
    let anchor = {
        let mut shelf = state(&app).lock();
        let visibility = shelf.visibility;
        match visibility {
            Visibility::Pending {
                anchor,
                revision: needed,
            } if revision >= needed => {
                shelf.visibility = Visibility::Visible;
                anchor
            }
            _ => return Ok(()),
        }
    };
    let worker = app.clone();
    let spawned = thread::Builder::new()
        .name("entropy-shelf-reveal".into())
        .spawn(move || {
            if let Err(error) = reveal(&worker, anchor) {
                abort_show(&worker, &format!("Could not show the shelf: {error}"));
            }
        });
    if let Err(error) = spawned {
        abort_show(&app, &format!("Could not show the shelf: {error}"));
    }
    Ok(())
}

/// The user pressed inside the window: from now on it may take keyboard focus.
#[tauri::command]
pub fn shelf_interact(window: WebviewWindow) -> Result<(), String> {
    require_shelf(&window)?;
    {
        let mut shelf = state(window.app_handle()).lock();
        if shelf.interacting || shelf.visibility != Visibility::Visible {
            return Ok(());
        }
        shelf.interacting = true;
    }
    window.set_focusable(true).map_err(error_text)
}

/// Remove one row.
#[tauri::command]
pub fn shelf_remove(window: WebviewWindow, id: String) -> Result<(), String> {
    require_shelf(&window)?;
    let app = window.app_handle();
    let payload = {
        let mut shelf = state(app).lock();
        if !shelf.remove(&id) {
            return Ok(());
        }
        shelf.payload()
    };
    emit_items(app, &payload);
    Ok(())
}

/// Remove every row.
#[tauri::command]
pub fn shelf_clear(window: WebviewWindow) -> Result<(), String> {
    require_shelf(&window)?;
    let app = window.app_handle();
    let payload = {
        let mut shelf = state(app).lock();
        if !shelf.clear() {
            return Ok(());
        }
        shelf.payload()
    };
    emit_items(app, &payload);
    Ok(())
}

/// Cycle the edge pin (none, left, right, none). A failed placement leaves the
/// shelf unpinned and reports why.
#[tauri::command]
pub async fn shelf_cycle_pin(window: WebviewWindow) -> Result<(), String> {
    require_shelf(&window)?;
    let app = window.app_handle().clone();
    let next = {
        let shelf = state(&app).lock();
        if !shelf.pin_available {
            return Err("Edge pinning requires X11".into());
        }
        if shelf.visibility != Visibility::Visible {
            return Err("The shelf is not open".into());
        }
        shelf.pin.next()
    };
    let placed = apply_pin(&window, next);
    let payload = {
        let mut shelf = state(&app).lock();
        shelf.pin = if placed.is_ok() { next } else { Pin::None };
        shelf.touch();
        shelf.payload()
    };
    emit_items(&app, &payload);
    placed
}

/// What a drag gesture carries.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DragTarget {
    Item { id: String },
    All,
}

/// Start a real OS file drag (Copy only) for one row or the whole shelf. The
/// paths are rechecked immediately before the drag; any failure aborts it.
#[tauri::command]
pub async fn shelf_begin_drag(window: WebviewWindow, target: DragTarget) -> Result<(), String> {
    require_shelf(&window)?;
    let app = window.app_handle().clone();
    let cached = {
        let mut shelf = state(&app).lock();
        if shelf.visibility != Visibility::Visible {
            return Err("The shelf is not open".into());
        }
        if shelf.drag_active {
            return Err(DRAG_BUSY.into());
        }
        let cached = match &target {
            DragTarget::Item { id } => {
                vec![
                    shelf
                        .find(id)
                        .ok_or("That item is no longer on the shelf")?
                        .path
                        .clone(),
                ]
            }
            DragTarget::All => shelf.paths(),
        };
        shelf.drag_active = true;
        cached
    };
    let started = match export_paths(&cached) {
        Ok(paths) => {
            let handle = app.clone();
            tauri::async_runtime::spawn_blocking(move || {
                native::begin_drag(&handle, &window, paths)
            })
            .await
            .map_err(error_text)
            .and_then(|result| result)
        }
        Err(error) => Err(error),
    };
    if started.is_err() {
        drag_finished(&app);
    }
    started
}

/// Decoded thumbnail for a row: `width: u32 LE, height: u32 LE, RGBA bytes`.
#[tauri::command]
pub async fn shelf_thumbnail(
    window: WebviewWindow,
    id: String,
) -> Result<tauri::ipc::Response, String> {
    require_shelf(&window)?;
    let app = window.app_handle().clone();
    let path = {
        let mut shelf = state(&app).lock();
        let item = shelf
            .find(&id)
            .ok_or("That item is no longer on the shelf")?;
        if !item.display.thumbnail {
            return Err(THUMBNAIL_UNAVAILABLE.into());
        }
        let path = item.path.clone();
        if shelf.thumbnails >= THUMBNAILS_IN_FLIGHT {
            return Err(THUMBNAIL_BUSY.into());
        }
        shelf.thumbnails += 1;
        path
    };
    let decoded = tauri::async_runtime::spawn_blocking(move || {
        item::decode_thumbnail(&path, item::TILE_PX * 2)
    })
    .await;
    {
        let mut shelf = state(&app).lock();
        shelf.thumbnails = shelf.thumbnails.saturating_sub(1);
    }
    match decoded {
        Ok(Some(bytes)) => Ok(tauri::ipc::Response::new(bytes)),
        Ok(None) => Err(THUMBNAIL_UNAVAILABLE.into()),
        Err(error) => Err(error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(dir: &std::path::Path, count: usize) -> Vec<PathBuf> {
        (0..count)
            .map(|index| {
                let path = dir.join(format!("f{index}.txt"));
                std::fs::write(&path, b"x").unwrap();
                path
            })
            .collect()
    }

    #[test]
    fn duplicates_are_ignored_within_and_across_selections() {
        let dir = tempfile::tempdir().unwrap();
        let paths = files(dir.path(), 3);
        let mut shelf = Shelf::default();
        let first = shelf
            .additions(&[paths[0].clone(), paths[0].clone(), paths[1].clone()])
            .unwrap();
        assert_eq!(first, vec![paths[0].clone(), paths[1].clone()]);
        assert!(shelf.add(first));
        let second = shelf
            .additions(&[paths[1].clone(), paths[2].clone()])
            .unwrap();
        assert_eq!(second, vec![paths[2].clone()]);
        assert!(!shelf.add(shelf.additions(&paths[..2]).unwrap()));
        assert_eq!(shelf.items.len(), 2);
    }

    #[test]
    fn quota_rejects_the_whole_selection_without_adding() {
        let mut shelf = Shelf::default();
        let seed: Vec<PathBuf> = (0..MAX_ITEMS - 1)
            .map(|index| PathBuf::from(format!("/nonexistent/{index}")))
            .collect();
        shelf.add(seed);
        assert_eq!(shelf.items.len(), MAX_ITEMS - 1);
        let incoming = vec![PathBuf::from("/x/a"), PathBuf::from("/x/b")];
        assert!(shelf.additions(&incoming).is_err());
        assert_eq!(shelf.items.len(), MAX_ITEMS - 1);
        // One more fits exactly; a duplicate of an existing item costs nothing.
        let fits = vec![PathBuf::from("/x/a"), PathBuf::from("/nonexistent/0")];
        assert_eq!(shelf.additions(&fits).unwrap(), vec![PathBuf::from("/x/a")]);
    }

    #[test]
    fn remove_and_clear_bump_the_revision_only_when_something_changed() {
        let mut shelf = Shelf::default();
        shelf.add(vec![PathBuf::from("/x/a"), PathBuf::from("/x/b")]);
        let revision = shelf.revision;
        let id = shelf.items[0].id.clone();
        assert!(shelf.find(&id).is_some());
        assert!(shelf.remove(&id));
        assert!(!shelf.remove(&id));
        assert_eq!(shelf.items.len(), 1);
        assert_eq!(shelf.revision, revision + 1);
        assert!(shelf.clear());
        assert!(!shelf.clear());
        assert_eq!(shelf.revision, revision + 2);
        assert!(shelf.paths().is_empty());
    }

    #[test]
    fn row_ids_are_unique_and_never_reused() {
        let mut shelf = Shelf::default();
        shelf.add(vec![PathBuf::from("/x/a")]);
        let first = shelf.items[0].id.clone();
        shelf.clear();
        shelf.add(vec![PathBuf::from("/x/a")]);
        assert_ne!(shelf.items[0].id, first);
    }

    #[test]
    fn a_pending_reveal_waits_for_the_latest_change() {
        let mut shelf = Shelf {
            visibility: Visibility::Pending {
                anchor: Some((1, 2)),
                revision: 0,
            },
            ..Shelf::default()
        };
        shelf.add(vec![PathBuf::from("/x/a")]);
        assert_eq!(
            shelf.visibility,
            Visibility::Pending {
                anchor: Some((1, 2)),
                revision: shelf.revision
            }
        );
    }

    #[test]
    fn payload_never_contains_the_absolute_path_as_an_identifier() {
        let mut shelf = Shelf::default();
        shelf.add(vec![PathBuf::from("/secret/dir/photo.png")]);
        let payload = shelf.payload();
        assert_eq!(payload.items[0].id, "1");
        assert_eq!(payload.items[0].display.name, "photo.png");
    }

    #[test]
    fn pin_cycles_through_all_states() {
        assert_eq!(Pin::None.next(), Pin::Left);
        assert_eq!(Pin::Left.next(), Pin::Right);
        assert_eq!(Pin::Right.next(), Pin::None);
    }

    #[test]
    fn initial_height_follows_the_rows_within_bounds() {
        assert_eq!(default_height(0), MIN_HEIGHT);
        assert_eq!(default_height(5), 5.0 * ROW_HEIGHT + CHROME_HEIGHT);
        assert_eq!(default_height(10_000), MAX_HEIGHT);
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_and_relative_paths_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let target = files(dir.path(), 1).remove(0);
        let link = dir.path().join("link.txt");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(validated_paths(&[link]).is_err());
        assert!(validated_paths(&[PathBuf::from("relative.txt")]).is_err());
        assert!(validated_paths(&[target]).is_ok());
    }

    #[test]
    fn export_validates_a_full_shelf_in_chunks() {
        let dir = tempfile::tempdir().unwrap();
        let paths = files(dir.path(), MAX_DROPPED_PATHS + 5);
        assert_eq!(export_paths(&paths).unwrap().len(), paths.len());
        assert!(export_paths(&[]).is_err());
        let mut broken = paths;
        std::fs::remove_file(&broken[MAX_DROPPED_PATHS + 1]).unwrap();
        assert!(export_paths(&broken).is_err());
        broken.truncate(1);
        assert!(export_paths(&broken).is_ok());
    }
}
