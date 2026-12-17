// SPDX-License-Identifier: AGPL-3.0-or-later
//! Pre-created radial wheel window and its session state.
//!
//! The window is built once at startup and kept hidden. A hold or drag only
//! positions, shows, and feeds it after the frontend has registered its event
//! listeners. A loading or reloading frontend must never execute unseen actions.
//!
//! Two session kinds share the window but never each other's input. A native
//! hold or drag is fed only by the trigger daemon's gesture messages. An
//! explicit launch or a More page opened on release is fed only by renderer
//! input that carries the session's opaque token; daemon update, release,
//! category and cancel messages are ignored while it is on screen.

use std::path::PathBuf;

use entropy_core::capabilities::{
    WheelAction, WheelCategory, WheelItem, selection_formats_compatible, wheel_items_for_category,
};
use entropy_core::config::{ModifierKey, Settings};
use entropy_core::detection::DetectedFile;
use entropy_core::wheel::{HitZone, MAX_WEDGES, format_file_size, hit_test};
use entropy_desktop::desktop_trigger::state_machine::Point;
use entropy_desktop::desktop_trigger::trigger::{overlay_physical_geometry, root_to_widget_local};
use serde::{Deserialize, Serialize};
use tauri::{Emitter, Manager, PhysicalPosition, PhysicalSize, WebviewUrl, WebviewWindowBuilder};

use crate::state::AppState;

/// Wheel window in logical design units at the default size setting.
/// Mirrored by `--wl-*` and `--wheel-*` in `ui/src/styles/tokens.css`.
const DESIGN_WIDTH: f64 = 400.0;
const DESIGN_HEIGHT: f64 = 480.0;
const DESIGN_CENTER: (f64, f64) = (200.0, 225.0);
const DESIGN_WHEEL_DIAMETER: f64 = entropy_core::config::DEFAULT_WHEEL_SIZE as f64;
/// The ring starts here; the entire interior cancels.
const DESIGN_INNER_RADIUS: f64 = 60.0;
/// Outer rim plus the selected slice's radial pop.
const DESIGN_HIT_RADIUS: f64 = DESIGN_WHEEL_DIAMETER / 2.0 + 7.0;
/// Longest decoded edge for the 64-unit hub thumbnail.
const THUMBNAIL_EDGE: u32 = 256;
const WAYLAND_WINDOW: &str = "wheel-wayland";

/// Window pixels per design unit for a wheel size setting.
fn layout_unit(size: u32) -> f64 {
    f64::from(size) / DESIGN_WHEEL_DIAMETER
}

/// Logical window size for a wheel size setting.
fn window_size(size: u32) -> (u32, u32) {
    let unit = layout_unit(size);
    (
        (DESIGN_WIDTH * unit).ceil() as u32,
        (DESIGN_HEIGHT * unit).ceil() as u32,
    )
}

/// One displayed wedge: a real capability or the overflow affordance.
#[derive(Clone)]
pub enum WheelEntry {
    Item(WheelItem),
    MoreActions,
}

impl WheelEntry {
    pub fn action(&self) -> Option<WheelAction> {
        match self {
            Self::Item(item) => Some(item.action),
            Self::MoreActions => Some(WheelAction::More),
        }
    }

    pub fn item(&self) -> Option<&WheelItem> {
        match self {
            Self::Item(item) => Some(item),
            Self::MoreActions => None,
        }
    }
}

/// Who currently owns the visible wheel.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum SessionKind {
    /// Trigger-daemon hold or drag; only native gesture messages feed it.
    #[default]
    Native,
    /// Explicit launch or overflow page; only token-checked renderer input feeds it.
    Standalone(StandaloneToken),
}

impl SessionKind {
    pub fn is_standalone(&self) -> bool {
        matches!(self, Self::Standalone(_))
    }

    fn token(&self) -> Option<&str> {
        match self {
            Self::Native => None,
            Self::Standalone(token) => Some(&token.0),
        }
    }
}

/// Opaque capability given to the renderer of exactly one standalone session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StandaloneToken(String);

impl StandaloneToken {
    fn generate() -> Self {
        Self(entropy_core::jobs::JobId::new().to_string())
    }

    fn matches(&self, candidate: &str) -> bool {
        self.0 == candidate
    }
}

/// Typed renderer intent for a standalone session. Coordinates are CSS pixels
/// relative to the wheel window; the native session owns hit-testing,
/// selection, and which action runs. The renderer never names an operation or a
/// path.
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StandaloneInput {
    /// Listeners and the themed standalone DOM have committed; reveal the window.
    Ready,
    /// Pointer moved: highlight the wedge under it.
    Move {
        x: f64,
        y: f64,
    },
    /// Primary button released: a wedge runs, the center or outside cancels.
    Release {
        x: f64,
        y: f64,
    },
    Next,
    Previous,
    Activate,
    Cancel,
    /// Number key: 1-9 pick wedges 0-8, 0 picks wedge 9.
    Digit {
        value: u8,
    },
    /// A category modifier key was pressed.
    Modifier {
        modifier: ModifierKey,
    },
    /// A category pill was chosen.
    Category {
        category: WheelCategory,
    },
}

/// What the caller does after the wheel lock is released.
#[derive(Debug, Clone, Copy, PartialEq)]
enum StandaloneEffect {
    None,
    Present,
    Select(usize),
    /// Page or category changed: send the renderer a fresh payload.
    Redraw,
    Execute(WheelAction),
    Cancel,
}

fn category_enabled(settings: &Settings, category: WheelCategory) -> bool {
    match category {
        WheelCategory::Conversion => settings.conversion_enabled,
        WheelCategory::ProcessingTools => settings.tools_enabled,
        WheelCategory::FileActions => settings.actions_enabled,
    }
}

fn category_for_modifier(settings: &Settings, modifier: ModifierKey) -> Option<WheelCategory> {
    if settings.conversion_modifier == modifier {
        Some(WheelCategory::Conversion)
    } else if settings.tools_modifier == modifier {
        Some(WheelCategory::ProcessingTools)
    } else if settings.actions_modifier == modifier {
        Some(WheelCategory::FileActions)
    } else {
        None
    }
}

fn available_items(
    category: WheelCategory,
    detected: &[DetectedFile],
    settings: &Settings,
) -> Vec<WheelItem> {
    let mut items = wheel_items_for_category(category, detected, &settings.hidden_wheel_actions);
    items.retain(|item| crate::actions::is_available(item.action));
    items
}

/// The requested category if it is enabled and has actions, else the first
/// enabled category that does. Never opens an empty or disabled wheel.
fn resolve_standalone_category(
    requested: WheelCategory,
    detected: &[DetectedFile],
    settings: &Settings,
) -> Option<(WheelCategory, Vec<WheelItem>)> {
    let mut order = vec![requested];
    order.extend(
        [
            WheelCategory::Conversion,
            WheelCategory::ProcessingTools,
            WheelCategory::FileActions,
        ]
        .into_iter()
        .filter(|category| *category != requested),
    );
    order
        .into_iter()
        .filter(|category| category_enabled(settings, *category))
        .find_map(|category| {
            let items = available_items(category, detected, settings);
            (!items.is_empty()).then_some((category, items))
        })
}

/// Live wheel session: what is displayed, where, and what the pointer is over.
pub struct WheelState {
    pub category: WheelCategory,
    pub paths: Vec<PathBuf>,
    pub detected: Vec<DetectedFile>,
    pub entries: Vec<WheelEntry>,
    pub overflow: Vec<WheelEntry>,
    pub selected: usize,
    pub hover: i32,
    pub drag_active: bool,
    pub paths_ready: bool,
    pub pointer: (i32, i32),
    pub anchor: (i32, i32),
    pub origin: (i32, i32),
    pub size: u32,
    pub opacity: f64,
    pub shown: bool,
    pub frontend_ready: bool,
    pub kind: SessionKind,
    wayland_anchor: Option<WheelAnchor>,
    wayland_extent: (f64, f64),
    wayland_tabs: Vec<WheelTabRect>,
    #[cfg(target_os = "linux")]
    wayland_frontend_ready: bool,
}

impl Default for WheelState {
    fn default() -> Self {
        Self {
            category: WheelCategory::Conversion,
            paths: Vec::new(),
            detected: Vec::new(),
            entries: Vec::new(),
            overflow: Vec::new(),
            selected: 0,
            hover: -1,
            drag_active: false,
            paths_ready: false,
            pointer: (0, 0),
            anchor: (0, 0),
            origin: (0, 0),
            size: entropy_core::config::DEFAULT_WHEEL_SIZE,
            opacity: 0.96,
            shown: false,
            frontend_ready: false,
            kind: SessionKind::Native,
            wayland_anchor: None,
            wayland_extent: (0.0, 0.0),
            wayland_tabs: Vec::new(),
            #[cfg(target_os = "linux")]
            wayland_frontend_ready: false,
        }
    }
}

impl WheelState {
    fn window_label(&self) -> &'static str {
        if self.wayland_anchor.is_some() {
            WAYLAND_WINDOW
        } else {
            "wheel"
        }
    }

    fn set_entries(&mut self, items: Vec<WheelItem>) {
        self.set_page(items.into_iter().map(WheelEntry::Item).collect());
    }

    fn set_page(&mut self, mut entries: Vec<WheelEntry>) {
        self.overflow = if entries.len() > MAX_WEDGES {
            let remaining = entries.split_off(MAX_WEDGES - 1);
            entries.push(WheelEntry::MoreActions);
            remaining
        } else {
            Vec::new()
        };
        self.entries = entries;
        self.selected = usize::from(self.entries.len() > 1);
        self.hover = -1;
    }

    fn show_overflow_page(&mut self) {
        let remaining = std::mem::take(&mut self.overflow);
        self.set_page(remaining);
    }

    fn displayed_items(&self) -> Vec<WheelItem> {
        self.entries
            .iter()
            .map(|entry| {
                entry.item().cloned().unwrap_or(WheelItem {
                    action: WheelAction::More,
                    label: "More actions",
                    icon: "view-more-symbolic",
                    loss: entropy_core::capabilities::LossClass::Lossless,
                    description: "Show additional actions",
                })
            })
            .collect()
    }

    fn action_at(&self, index: usize) -> Option<WheelAction> {
        self.entries.get(index).and_then(WheelEntry::action)
    }

    fn thumbnail_path(&self, label: &str) -> Option<PathBuf> {
        if self.window_label() != label {
            return None;
        }
        self.paths.first().cloned()
    }

    /// Wheel-local point for a physical root point.
    fn local(&self, root_x: i32, root_y: i32, scale: f64) -> (f64, f64) {
        root_to_widget_local(
            Point::new(root_x, root_y),
            Point::new(self.origin.0, self.origin.1),
            scale,
            (0.0, 0.0),
        )
    }

    /// Keep native placement and release hit-testing in the same coordinate space.
    fn place_at(&mut self, root_x: i32, root_y: i32, scale: f64) -> (i32, i32, u32, u32) {
        let unit = layout_unit(self.size);
        let (width, height) = window_size(self.size);
        let geometry = overlay_physical_geometry(
            Point::new(root_x, root_y),
            (
                i32::try_from(width).unwrap_or(i32::MAX),
                i32::try_from(height).unwrap_or(i32::MAX),
            ),
            (DESIGN_CENTER.0 * unit, DESIGN_CENTER.1 * unit),
            scale,
        );
        self.origin = (geometry.0, geometry.1);
        geometry
    }

    /// Wedge under a physical root point, using the shared polar hit-test.
    fn zone_at(&self, root_x: i32, root_y: i32, scale: f64) -> HitZone {
        if let Some(anchor) = self.wayland_anchor {
            let (x, y) = self.logical_local(root_x, root_y);
            if x < 0.0 || y < 0.0 || x >= self.wayland_extent.0 || y >= self.wayland_extent.1 {
                return HitZone::Outside;
            }
            return zone_from_delta(x - anchor.x, y - anchor.y, self.size, self.entries.len());
        }
        let (x, y) = self.local(root_x, root_y, scale);
        self.zone_at_local(x, y)
    }

    /// Wedge under a wheel-window logical point (CSS pixels from its top-left).
    ///
    /// Slice 0 is drawn centred on twelve o'clock; the shared hit-test starts
    /// wedge 0 there, so the point is turned clockwise by half a slice first.
    fn zone_at_local(&self, x: f64, y: f64) -> HitZone {
        let unit = layout_unit(self.size);
        zone_from_delta(
            x - DESIGN_CENTER.0 * unit,
            y - DESIGN_CENTER.1 * unit,
            self.size,
            self.entries.len(),
        )
    }

    fn logical_local(&self, x: i32, y: i32) -> (f64, f64) {
        (
            f64::from(x) - f64::from(self.origin.0),
            f64::from(y) - f64::from(self.origin.1),
        )
    }

    /// End the current session; true if it was a standalone one.
    fn reset_session(&mut self) -> bool {
        self.drag_active = false;
        self.paths_ready = false;
        self.shown = false;
        self.wayland_anchor = None;
        self.wayland_tabs.clear();
        std::mem::take(&mut self.kind).is_standalone()
    }

    /// Keep the selection, but detach from the gesture and wait for the normal
    /// wheel's renderer to acknowledge its new input token before taking focus.
    fn begin_standalone(&mut self) {
        self.reset_session();
        self.kind = SessionKind::Standalone(StandaloneToken::generate());
        self.paths_ready = true;
    }

    fn release_native(&mut self, root_x: i32, root_y: i32, scale: f64) -> Option<WheelAction> {
        let HitZone::Wedge(index) = self.zone_at(root_x, root_y, scale) else {
            return None;
        };
        let action = self.action_at(index)?;
        if action == WheelAction::More {
            // A Wayland drag may have only the passive monitor surface ready.
            if !self.frontend_ready {
                return None;
            }
            self.begin_standalone();
            self.show_overflow_page();
        }
        Some(action)
    }

    fn select_standalone(&mut self, index: usize) -> StandaloneEffect {
        if index == self.selected {
            return StandaloneEffect::None;
        }
        self.selected = index;
        self.hover = i32::try_from(index).unwrap_or(-1);
        StandaloneEffect::Select(index)
    }

    fn commit_standalone(&mut self, index: usize) -> StandaloneEffect {
        match self.action_at(index) {
            Some(WheelAction::More) => {
                self.show_overflow_page();
                StandaloneEffect::Redraw
            }
            Some(action) => {
                self.selected = index;
                StandaloneEffect::Execute(action)
            }
            None => StandaloneEffect::Cancel,
        }
    }

    fn step_standalone(&mut self, forward: bool) -> StandaloneEffect {
        let count = self.entries.len();
        if count == 0 {
            return StandaloneEffect::None;
        }
        let current = self.selected.min(count - 1);
        let next = if forward {
            (current + 1) % count
        } else {
            (current + count - 1) % count
        };
        self.select_standalone(next)
    }

    fn retarget_standalone(
        &mut self,
        category: WheelCategory,
        settings: &Settings,
    ) -> StandaloneEffect {
        if category == self.category || !category_enabled(settings, category) {
            return StandaloneEffect::None;
        }
        let items = available_items(category, &self.detected, settings);
        self.category = category;
        self.set_entries(items);
        StandaloneEffect::Redraw
    }

    /// Apply one renderer intent. Selection is decided here, immediately and
    /// independently of any renderer animation.
    fn apply_standalone(
        &mut self,
        input: StandaloneInput,
        settings: &Settings,
    ) -> StandaloneEffect {
        match input {
            StandaloneInput::Ready if !self.shown => {
                self.shown = true;
                StandaloneEffect::Present
            }
            StandaloneInput::Ready => StandaloneEffect::None,
            StandaloneInput::Move { x, y } => match self.zone_at_local(x, y) {
                HitZone::Wedge(index) => self.select_standalone(index),
                HitZone::Center | HitZone::Outside => StandaloneEffect::None,
            },
            StandaloneInput::Release { x, y } => match self.zone_at_local(x, y) {
                HitZone::Wedge(index) => self.commit_standalone(index),
                HitZone::Center | HitZone::Outside => StandaloneEffect::Cancel,
            },
            StandaloneInput::Next => self.step_standalone(true),
            StandaloneInput::Previous => self.step_standalone(false),
            StandaloneInput::Activate => {
                if self.entries.is_empty() {
                    StandaloneEffect::Cancel
                } else {
                    self.commit_standalone(self.selected.min(self.entries.len() - 1))
                }
            }
            StandaloneInput::Cancel => StandaloneEffect::Cancel,
            StandaloneInput::Digit { value } => {
                let index = if value == 0 {
                    9
                } else {
                    usize::from(value) - 1
                };
                if value > 9 || index >= self.entries.len() {
                    StandaloneEffect::None
                } else {
                    self.commit_standalone(index)
                }
            }
            StandaloneInput::Modifier { modifier } => category_for_modifier(settings, modifier)
                .map_or(StandaloneEffect::None, |category| {
                    self.retarget_standalone(category, settings)
                }),
            StandaloneInput::Category { category } => self.retarget_standalone(category, settings),
        }
    }
}

fn zone_from_delta(dx: f64, dy: f64, size: u32, count: usize) -> HitZone {
    if count == 0 {
        return HitZone::Outside;
    }
    let unit = layout_unit(size);
    let half = std::f64::consts::PI / count as f64;
    let (sin, cos) = half.sin_cos();
    hit_test(
        (dx * cos - dy * sin, dx * sin + dy * cos),
        DESIGN_HIT_RADIUS * unit,
        DESIGN_INNER_RADIUS * unit,
        count,
    )
}

/// CSS-pixel position of the ring center inside a Wayland monitor surface.
#[derive(Serialize, Clone, Copy, Debug)]
pub struct WheelAnchor {
    pub x: f64,
    pub y: f64,
}

#[derive(Deserialize)]
pub struct WheelTabRect {
    category: WheelCategory,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

/// Payload sent to the wheel webview when it becomes visible.
#[derive(Debug, Clone, Serialize)]
pub struct WheelPayload {
    pub category: WheelCategory,
    pub items: Vec<WheelItem>,
    pub selected: usize,
    pub hub_title: String,
    pub hub_sub: Option<String>,
    pub size: u32,
    /// Window pixels per design unit; the renderer scales its layout by it.
    pub unit: f64,
    pub opacity: f64,
    pub animate: bool,
    pub drag: bool,
    pub anchor: Option<WheelAnchor>,
    /// Present only for a standalone session: the renderer echoes it on input.
    pub standalone_token: Option<String>,
}

/// Pre-create the wheel hidden; Wayland drag uses a separate passive surface
/// so the normal toplevel can still take focus for explicit launches.
pub fn create_window(app: &tauri::AppHandle, settings: &Settings) -> tauri::Result<()> {
    create_wheel_window(app, settings, "wheel")?;
    #[cfg(target_os = "linux")]
    if crate::wayland::is_session() {
        create_wheel_window(app, settings, WAYLAND_WINDOW)?;
    }
    Ok(())
}

fn create_wheel_window(
    app: &tauri::AppHandle,
    settings: &Settings,
    label: &str,
) -> tauri::Result<()> {
    let (width, height) = window_size(settings.wheel_size);
    let builder = WebviewWindowBuilder::new(app, label, WebviewUrl::App("wheel.html".into()))
        .title("Entropy Wheel")
        .inner_size(f64::from(width), f64::from(height))
        .resizable(false)
        .decorations(false)
        .transparent(true)
        .shadow(false)
        .always_on_top(true)
        .skip_taskbar(true)
        .visible(false)
        .focused(false)
        .focusable(false)
        .accept_first_mouse(true)
        .on_page_load(|window, payload| {
            if payload.event() == tauri::webview::PageLoadEvent::Started {
                #[cfg(target_os = "linux")]
                if window.label() == WAYLAND_WINDOW {
                    window
                        .state::<AppState>()
                        .wheel
                        .lock()
                        .expect("wheel lock")
                        .wayland_frontend_ready = false;
                    crate::wayland::cancel_active("wheel navigation");
                    return;
                }
                window
                    .state::<AppState>()
                    .wheel
                    .lock()
                    .expect("wheel lock")
                    .frontend_ready = false;
                dismiss(window.app_handle());
            }
        });
    #[cfg(feature = "frame-diagnostics")]
    let builder = if crate::frame_diagnostics::enabled() {
        builder.initialization_script(crate::frame_diagnostics::SCRIPT)
    } else {
        builder
    };
    let window = builder.build()?;
    #[cfg(target_os = "linux")]
    {
        if label == WAYLAND_WINDOW {
            crate::wayland::configure_wheel(&window.gtk_window()?);
        } else {
            use gtk::prelude::WidgetExt as _;
            // Allocate the hidden X11 surface once instead of at first show.
            window.gtk_window()?.realize();
        }
    }
    // Keep the surface a plain helper: never a taskbar entry, never activated.
    let _ = window.set_focusable(false);
    let _ = window.set_always_on_top(true);
    Ok(())
}

/// Acknowledge listener registration before accepting a native wheel session.
#[tauri::command]
pub fn wheel_ready(window: tauri::WebviewWindow) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    if window.label() == WAYLAND_WINDOW {
        window
            .state::<AppState>()
            .wheel
            .lock()
            .expect("wheel lock")
            .wayland_frontend_ready = true;
        return Ok(());
    }
    if window.label() != "wheel" {
        return Err("Only the wheel window can acknowledge readiness".into());
    }
    window
        .state::<AppState>()
        .wheel
        .lock()
        .expect("wheel lock")
        .frontend_ready = true;
    crate::startup::wheel_ready(window.app_handle());
    Ok(())
}

/// The Wayland drop destination uses these renderer-measured CSS-pixel bounds
/// only for dwell-based category switching, never for action hit-testing.
#[tauri::command]
pub fn wheel_report_tabs(
    window: tauri::WebviewWindow,
    rects: Vec<WheelTabRect>,
) -> Result<(), String> {
    if window.label() != WAYLAND_WINDOW {
        return Err("Only the Wayland drag wheel can report tab bounds".into());
    }
    if rects.len() > 3
        || rects.iter().enumerate().any(|(index, rect)| {
            rects[..index]
                .iter()
                .any(|previous| previous.category == rect.category)
        })
        || rects.iter().any(|rect| {
            ![rect.x, rect.y, rect.width, rect.height]
                .into_iter()
                .all(f64::is_finite)
                || rect.width <= 0.0
                || rect.height <= 0.0
        })
    {
        return Err("Invalid wheel tab bounds".into());
    }
    let app = window.app_handle();
    {
        let app = app.state::<AppState>();
        let mut state = app.wheel.lock().expect("wheel lock");
        if state.wayland_anchor.is_none() || !state.shown {
            return Ok(());
        }
        state.wayland_tabs = rects;
    }
    #[cfg(target_os = "linux")]
    crate::wayland::tabs_changed(app);
    Ok(())
}

#[cfg(target_os = "linux")]
pub(crate) fn wayland_pointer_outside(app: &tauri::AppHandle, point: (i32, i32)) -> bool {
    let app_state = app.state::<AppState>();
    let state = app_state.wheel.lock().expect("wheel lock");
    wayland_motion_cancels(&state, point)
}

#[cfg(target_os = "linux")]
fn wayland_motion_cancels(state: &WheelState, point: (i32, i32)) -> bool {
    let Some(anchor) = state.wayland_anchor.filter(|_| state.shown) else {
        return false;
    };
    if state.zone_at(point.0, point.1, 1.0) != HitZone::Outside {
        return false;
    }
    // Keep the category bar reachable across the gap above the wheel.
    let (x, y) = state.logical_local(point.0, point.1);
    let (left, top, right) = state.wayland_tabs.iter().fold(
        (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY),
        |(left, top, right), rect| {
            (
                left.min(rect.x),
                top.min(rect.y),
                right.max(rect.x + rect.width),
            )
        },
    );
    !(x >= left && x < right && y >= top && y <= anchor.y)
}

#[cfg(target_os = "linux")]
pub(crate) fn wayland_tab_at(app: &tauri::AppHandle, point: (i32, i32)) -> Option<WheelCategory> {
    let app_state = app.state::<AppState>();
    let state = app_state.wheel.lock().expect("wheel lock");
    if state.wayland_anchor.is_none() || !state.shown {
        return None;
    }
    let (x, y) = state.logical_local(point.0, point.1);
    state.wayland_tabs.iter().find_map(|rect| {
        (rect.category != state.category
            && x >= rect.x
            && x < rect.x + rect.width
            && y >= rect.y
            && y < rect.y + rect.height)
            .then_some(rect.category)
    })
}

fn emit_wheel(window: &tauri::WebviewWindow, event: &str, payload: impl Serialize + Clone) {
    let _ = window.emit_to(window.label(), event, payload);
}

/// Show the wheel centered on a physical root point.
pub fn show_at(
    app: &tauri::AppHandle,
    root_x: i32,
    root_y: i32,
    category: WheelCategory,
    paths: Vec<PathBuf>,
    detected: Vec<DetectedFile>,
) {
    let Some(window) = app.get_webview_window("wheel") else {
        return;
    };
    let settings = app.state::<AppState>().settings();
    let scale = window.scale_factor().unwrap_or(1.0).max(1.0);
    let app_state = app.state::<AppState>();
    let mut state = app_state.wheel.lock().expect("wheel lock");
    if !state.frontend_ready {
        return;
    }

    if state.reset_session() {
        let _ = window.set_focusable(false);
    }
    // A mixed-format selection gets no wheel in any category: leave nothing mapped.
    if !selection_formats_compatible(&detected) {
        drop(state);
        hide(app);
        return;
    }
    state.paths_ready = true;
    state.category = category;
    state.size = settings.wheel_size;
    state.opacity = settings.wheel_opacity;
    state.anchor = (root_x, root_y);
    state.pointer = (root_x, root_y);
    state.detected = detected;
    state.paths = paths;
    let mut items =
        wheel_items_for_category(category, &state.detected, &settings.hidden_wheel_actions);
    items.retain(|item| crate::actions::is_available(item.action));
    state.set_entries(items);

    place_and_show_window(&window, &mut state, root_x, root_y, scale);

    let payload = payload_for(&state, true, false);
    state.shown = true;
    drop(state);
    emit_wheel(&window, "wheel:show", payload);
}
fn place_and_show_window(
    window: &tauri::WebviewWindow,
    state: &mut WheelState,
    root_x: i32,
    root_y: i32,
    scale: f64,
) {
    if state.wayland_anchor.is_some() {
        let _ = window.show();
        return;
    }
    let geometry = state.place_at(root_x, root_y, scale);
    let _ = window.set_size(PhysicalSize::new(geometry.2, geometry.3));
    let _ = window.set_position(PhysicalPosition::new(geometry.0, geometry.1));
    let _ = window.show();
    #[cfg(windows)]
    crate::wheel_drop_win32::register(window.app_handle(), window);
}

fn payload_for(state: &WheelState, animate: bool, drag: bool) -> WheelPayload {
    let hub_title = state
        .paths
        .first()
        .and_then(|path| path.file_name())
        .and_then(|name| name.to_str())
        .unwrap_or("Selection")
        .to_string();
    let total: u64 = state
        .paths
        .iter()
        .filter_map(|path| std::fs::metadata(path).ok().map(|m| m.len()))
        .sum();
    let mut hub_sub = format_file_size(total);
    if state.paths.len() > 1 {
        hub_sub = format!("{} files · {hub_sub}", state.paths.len());
    }
    WheelPayload {
        category: state.category,
        items: state.displayed_items(),
        selected: state.selected,
        hub_title,
        hub_sub: (!hub_sub.is_empty()).then_some(hub_sub),
        size: state.size,
        unit: layout_unit(state.size),
        opacity: state.opacity,
        animate,
        drag,
        anchor: state.wayland_anchor,
        standalone_token: state.kind.token().map(str::to_owned),
    }
}

/// Arm a drag wheel; nothing is shown until the payload is validated.
pub fn begin_drag_at(app: &tauri::AppHandle, root_x: i32, root_y: i32, category: WheelCategory) {
    let app_state = app.state::<AppState>();
    let mut state = app_state.wheel.lock().expect("wheel lock");
    if state.reset_session()
        && let Some(window) = app.get_webview_window("wheel")
    {
        let _ = window.set_focusable(false);
    }
    state.drag_active = true;
    state.paths_ready = false;
    state.category = category;
    state.anchor = (root_x, root_y);
    state.pointer = (root_x, root_y);
    state.paths.clear();
    state.detected.clear();
    state.set_entries(Vec::new());
    state.shown = false;
    if let Some(window) = app.get_webview_window("wheel") {
        let _ = window.hide();
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn begin_wayland_drag(
    app: &tauri::AppHandle,
    point: (i32, i32),
    category: WheelCategory,
    monitor: &crate::wayland::Monitor,
) -> bool {
    let Some(window) = app.get_webview_window(WAYLAND_WINDOW) else {
        return false;
    };
    let Ok(gtk_window) = window.gtk_window() else {
        return false;
    };
    let app_state = app.state::<AppState>();
    let mut state = app_state.wheel.lock().expect("wheel lock");
    if !state.wayland_frontend_ready || state.kind.is_standalone() {
        return false;
    }
    state.reset_session();
    state.drag_active = true;
    state.category = category;
    state.anchor = point;
    state.pointer = point;
    state.origin = (monitor.layout.x as i32, monitor.layout.y as i32);
    state.wayland_extent = (monitor.layout.width, monitor.layout.height);
    let (x, y) = state.logical_local(point.0, point.1);
    state.wayland_anchor = Some(WheelAnchor { x, y });
    state.paths.clear();
    state.detected.clear();
    state.set_entries(Vec::new());
    crate::wayland::position_wheel(&gtk_window, monitor);
    true
}

#[cfg(target_os = "linux")]
pub(crate) fn wayland_drag_shown(app: &tauri::AppHandle) -> bool {
    let app_state = app.state::<AppState>();
    let state = app_state.wheel.lock().expect("wheel lock");
    state.wayland_anchor.is_some() && state.shown
}

#[cfg(target_os = "linux")]
pub(crate) fn cancel_wayland_drag(app: &tauri::AppHandle) {
    let app_state = app.state::<AppState>();
    let mut state = app_state.wheel.lock().expect("wheel lock");
    if state.wayland_anchor.is_some() {
        state.reset_session();
        drop(state);
        if let Some(window) = app.get_webview_window(WAYLAND_WINDOW) {
            hide_window(&window, false);
        }
    }
}

/// Populate and reveal the drag wheel once detection succeeds.
pub fn set_drag_paths(app: &tauri::AppHandle, paths: Vec<PathBuf>, detected: Vec<DetectedFile>) {
    let app_state = app.state::<AppState>();
    let settings = app_state.settings();
    let mut state = app_state.wheel.lock().expect("wheel lock");
    let Some(window) = app.get_webview_window(state.window_label()) else {
        return;
    };
    let scale = window.scale_factor().unwrap_or(1.0).max(1.0);
    let ready = if state.wayland_anchor.is_some() {
        #[cfg(target_os = "linux")]
        {
            state.wayland_frontend_ready
        }
        #[cfg(not(target_os = "linux"))]
        {
            false
        }
    } else {
        state.frontend_ready
    };
    if !ready || !state.drag_active || detected.is_empty() || detected.len() != paths.len() {
        return;
    }
    // A mixed-format payload gets no wheel: never leave a previously
    // previewed wheel mapped for a selection that no longer qualifies.
    if !selection_formats_compatible(&detected) {
        drop(state);
        hide(app);
        return;
    }
    state.paths = paths;
    state.detected = detected;
    state.paths_ready = true;
    state.size = settings.wheel_size;
    state.opacity = settings.wheel_opacity;
    let items = if state.wayland_anchor.is_some() {
        if let Some((category, items)) =
            resolve_standalone_category(state.category, &state.detected, &settings)
        {
            state.category = category;
            items
        } else {
            Vec::new()
        }
    } else {
        available_items(state.category, &state.detected, &settings)
    };
    state.set_entries(items);
    if state.entries.is_empty() {
        return;
    }
    let anchor = state.anchor;
    place_and_show_window(&window, &mut state, anchor.0, anchor.1, scale);
    let payload = payload_for(&state, true, true);
    state.shown = true;
    drop(state);
    emit_wheel(&window, "wheel:show", payload);
}

/// Stream pointer updates and highlight the wedge under the cursor.
pub fn update_pointer(app: &tauri::AppHandle, root_x: i32, root_y: i32) {
    let app_state = app.state::<AppState>();
    let mut state = app_state.wheel.lock().expect("wheel lock");
    // A standalone session takes pointer input only from its own renderer.
    if state.kind.is_standalone() {
        return;
    }
    let Some(window) = app.get_webview_window(state.window_label()) else {
        return;
    };
    let scale = window.scale_factor().unwrap_or(1.0).max(1.0);
    state.pointer = (root_x, root_y);
    let index = match state.zone_at(root_x, root_y, scale) {
        HitZone::Wedge(index) => i32::try_from(index).unwrap_or(-1),
        HitZone::Center | HitZone::Outside => -1,
    };
    if index != state.hover {
        state.hover = index;
        emit_wheel(&window, "wheel:hover", index);
        if index >= 0 && state.shown {
            crate::sound::play_wheel_switch_sound();
        }
    }
}

/// Switch the wheel category while it stays on screen.
pub fn switch_category(app: &tauri::AppHandle, category: WheelCategory) {
    let app_state = app.state::<AppState>();
    let settings = app_state.settings();
    let mut state = app_state.wheel.lock().expect("wheel lock");
    if state.kind.is_standalone() {
        return;
    }
    if category == state.category {
        return;
    }
    let Some(window) = app.get_webview_window(state.window_label()) else {
        return;
    };
    let mut items = if state.paths_ready {
        wheel_items_for_category(category, &state.detected, &settings.hidden_wheel_actions)
    } else {
        Vec::new()
    };
    items.retain(|item| crate::actions::is_available(item.action));
    // Keep a visible Wayland wheel usable for another tab/modifier when the
    // requested category has no actions for these files.
    if state.wayland_anchor.is_some() && state.shown && items.is_empty() {
        return;
    }
    state.category = category;
    state.set_entries(items);
    if state.wayland_anchor.is_some()
        && state.paths_ready
        && !state.shown
        && !state.entries.is_empty()
    {
        let _ = window.show();
        state.shown = true;
    }
    if state.drag_active && state.entries.is_empty() {
        drop(state);
        hide(app);
        return;
    }
    // Without an on-screen hold or armed drag there is nothing to switch.
    if !state.shown && !state.drag_active {
        return;
    }
    let payload = payload_for(&state, true, state.drag_active);
    emit_wheel(&window, "wheel:show", payload);
    if state.shown {
        crate::sound::play_wheel_switch_sound();
    }
}

/// A release executes an action or accepts the drop into a clickable More
/// page. Center or outside cancels.
pub fn release(app: &tauri::AppHandle, root_x: i32, root_y: i32) -> Option<WheelAction> {
    let app_state = app.state::<AppState>();
    let mut state = app_state.wheel.lock().expect("wheel lock");
    let window = app.get_webview_window(state.window_label())?;
    let scale = window.scale_factor().unwrap_or(1.0).max(1.0);
    if state.kind.is_standalone() {
        return None;
    }
    if !state.shown || !state.paths_ready {
        return None;
    }
    let action = state.release_native(root_x, root_y, scale);
    if action == Some(WheelAction::More) {
        let payload = payload_for(&state, true, false);
        drop(state);
        // The Wayland monitor surface is permanently input-transparent. Retire
        // it before the drop adapter tears down its targets, and use the same
        // focusable toplevel as an explicit launch.
        let target = if window.label() == WAYLAND_WINDOW {
            hide_window(&window, false);
            let Some(target) = app.get_webview_window("wheel") else {
                dismiss(app);
                return None;
            };
            let (width, height) = window_size(payload.size);
            if target
                .set_size(tauri::LogicalSize::new(width, height))
                .is_err()
            {
                dismiss(app);
                return None;
            }
            target
        } else {
            window
        };
        start_standalone_input(&target, payload).ok()?;
        crate::sound::play_wheel_switch_sound();
        return action;
    }
    let paths = std::mem::take(&mut state.paths);
    state.reset_session();
    drop(state);
    hide_window(&window, false);
    if let Some(action) = action {
        crate::actions::execute(app, action, &paths);
    }
    action
}

/// Hide the native hold/drag wheel without executing anything. A standalone
/// session ignores this: daemon cancellation must not tear it down. Use
/// [`dismiss`] for an unconditional close.
pub fn hide(app: &tauri::AppHandle) {
    hide_session(app, false);
}

/// Hide the wheel and revoke any session, standalone included: window-manager
/// close, frontend reload, and explicit hide requests.
pub fn dismiss(app: &tauri::AppHandle) {
    hide_session(app, true);
}

fn hide_session(app: &tauri::AppHandle, include_standalone: bool) {
    let (label, was_standalone) = {
        let state = app.state::<AppState>();
        let mut state = state.wheel.lock().expect("wheel lock");
        if !include_standalone && state.kind.is_standalone() {
            return;
        }
        (state.window_label(), state.reset_session())
    };
    if let Some(window) = app.get_webview_window(label) {
        hide_window(&window, was_standalone);
    }
}

fn hide_window(window: &tauri::WebviewWindow, was_standalone: bool) {
    emit_wheel(window, "wheel:hide", ());
    let _ = window.hide();
    if was_standalone {
        // Back to a passive helper: never focusable for hold or drag.
        let _ = window.set_focusable(false);
    }
}

fn start_standalone_input(
    window: &tauri::WebviewWindow,
    payload: WheelPayload,
) -> Result<(), String> {
    window
        .set_focusable(true)
        .and_then(|()| window.emit_to(window.label(), "wheel:show", payload))
        .map_err(|error| {
            dismiss(window.app_handle());
            error.to_string()
        })
}

/// Show an explicitly requested wheel (CLI file arguments) centered on a
/// physical root point, focused for explicit sessions.
///
/// The session is separate from daemon hold and drag: it needs the renderer's
/// listeners ([`wheel_ready`]), a complete readable selection, and at least one
/// enabled category with actions. Input arrives only through
/// [`wheel_standalone_input`] with this session's token.
pub fn show_standalone_at(
    app: &tauri::AppHandle,
    root_x: i32,
    root_y: i32,
    category: WheelCategory,
    paths: Vec<PathBuf>,
    detected: Vec<DetectedFile>,
) -> Result<(), String> {
    let window = app
        .get_webview_window("wheel")
        .ok_or("The wheel window is unavailable")?;
    if paths.is_empty() || detected.len() != paths.len() {
        return Err("The complete file selection is not readable".into());
    }
    let settings = app.state::<AppState>().settings();
    if !selection_formats_compatible(&detected) {
        return Err(
            "The selected files are in different formats; select files of one format".into(),
        );
    }
    let (category, items) = resolve_standalone_category(category, &detected, &settings)
        .ok_or("No enabled wheel category has actions for this selection")?;
    #[cfg(target_os = "linux")]
    crate::wayland::cancel_active("standalone wheel requested");
    let scale = window.scale_factor().unwrap_or(1.0).max(1.0);
    window.hide().map_err(|error| error.to_string())?;
    let payload = {
        let app_state = app.state::<AppState>();
        let mut state = app_state.wheel.lock().expect("wheel lock");
        if !state.frontend_ready {
            return Err("The wheel is still loading".into());
        }
        state.begin_standalone();
        state.category = category;
        state.size = settings.wheel_size;
        state.opacity = settings.wheel_opacity;
        state.anchor = (root_x, root_y);
        state.pointer = (root_x, root_y);
        state.detected = detected;
        state.paths = paths;
        state.set_entries(items);
        let geometry = state.place_at(root_x, root_y, scale);
        if let Err(error) = window
            .set_size(PhysicalSize::new(geometry.2, geometry.3))
            .and_then(|()| window.set_position(PhysicalPosition::new(geometry.0, geometry.1)))
        {
            state.reset_session();
            return Err(error.to_string());
        }
        payload_for(&state, true, false)
    };
    start_standalone_input(&window, payload)
}

/// Renderer input for the current standalone session.
///
/// Rejected unless it comes from the wheel window, carries the live session's
/// token, and the session is on screen; a stale renderer can never act on a
/// later standalone or native session.
#[tauri::command]
pub fn wheel_standalone_input(
    window: tauri::WebviewWindow,
    token: String,
    input: StandaloneInput,
) -> Result<(), String> {
    if window.label() != "wheel" {
        return Err("Wheel input requires the wheel window".into());
    }
    let app = window.app_handle();
    let settings = app.state::<AppState>().settings();
    let app_state = app.state::<AppState>();
    let mut state = app_state.wheel.lock().expect("wheel lock");
    let live = matches!(&state.kind, SessionKind::Standalone(live) if live.matches(&token));
    if !live || !state.paths_ready {
        return Err("The wheel session has ended".into());
    }
    if !state.shown && !matches!(input, StandaloneInput::Ready) {
        return Err("The wheel input listeners are still loading".into());
    }
    match state.apply_standalone(input, &settings) {
        StandaloneEffect::None => Ok(()),
        StandaloneEffect::Present => {
            drop(state);
            crate::native_window::present(&window).inspect_err(|_| dismiss(app))
        }
        StandaloneEffect::Select(index) => {
            drop(state);
            let index = i32::try_from(index).unwrap_or(-1);
            emit_wheel(&window, "wheel:hover", index);
            if index >= 0 {
                crate::sound::play_wheel_switch_sound();
            }
            Ok(())
        }
        StandaloneEffect::Redraw => {
            let payload = payload_for(&state, true, false);
            drop(state);
            emit_wheel(&window, "wheel:show", payload);
            crate::sound::play_wheel_switch_sound();
            Ok(())
        }
        StandaloneEffect::Cancel => {
            let was_standalone = state.reset_session();
            drop(state);
            hide_window(&window, was_standalone);
            Ok(())
        }
        StandaloneEffect::Execute(action) => {
            let paths = std::mem::take(&mut state.paths);
            let was_standalone = state.reset_session();
            drop(state);
            hide_window(&window, was_standalone);
            crate::actions::execute(app, action, &paths);
            Ok(())
        }
    }
}

/// The wheel's OLE drop target delivers the drop's screen point and paths. The
/// native session validates them and chooses the action at the physical drop
/// point, never from animation state.
#[cfg(windows)]
pub fn handle_windows_drop(
    app: &tauri::AppHandle,
    root_x: i32,
    root_y: i32,
    paths: &[PathBuf],
) -> bool {
    if let Some(origin) = app
        .get_webview_window("wheel")
        .and_then(|window| window.inner_position().ok())
    {
        app.state::<AppState>()
            .wheel
            .lock()
            .expect("wheel lock")
            .origin = (origin.x, origin.y);
    }
    drop_paths(app, root_x, root_y, paths)
}

/// Execute a native drop only if its validated paths match the armed session.
pub fn drop_paths(app: &tauri::AppHandle, root_x: i32, root_y: i32, paths: &[PathBuf]) -> bool {
    let Ok(paths) = entropy_desktop::desktop_trigger::paths::validate_local_paths(paths) else {
        hide(app);
        return false;
    };
    {
        let app_state = app.state::<AppState>();
        let state = app_state.wheel.lock().expect("wheel lock");
        if !state.drag_active || !state.paths_ready || paths != state.paths {
            drop(state);
            hide(app);
            return false;
        }
    }
    let selected = release(app, root_x, root_y);
    selected.is_some()
}

#[cfg(windows)]
/// Hide only if a drag is still armed and nothing was accepted.
pub fn cancel_pending_drag(app: &tauri::AppHandle) {
    let armed = {
        let state = app.state::<AppState>();
        let state = state.wheel.lock().expect("wheel lock");
        state.drag_active
    };
    if armed {
        hide(app);
    }
}

/// Physical size follows the display scale.
pub fn configured_size(settings: &Settings) -> (u32, u32) {
    window_size(settings.wheel_size)
}

/// Preview of the current session's first file for the hub, in the shelf's
/// `width: u32 LE, height: u32 LE, RGBA bytes` layout. The path comes from
/// the native session, never from the renderer.
#[tauri::command]
pub async fn wheel_thumbnail(window: tauri::WebviewWindow) -> Result<tauri::ipc::Response, String> {
    if window.label() != "wheel" && window.label() != WAYLAND_WINDOW {
        return Err("Only the wheel window can request its preview".into());
    }
    // One decode at a time: a burst of wheel openings never queues large decodes.
    static DECODING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let path = window
        .state::<AppState>()
        .wheel
        .lock()
        .expect("wheel lock")
        .thumbnail_path(window.label())
        .ok_or("No file on the wheel")?;
    if DECODING.swap(true, std::sync::atomic::Ordering::AcqRel) {
        return Err("A preview is already being decoded".into());
    }
    let decoded = tauri::async_runtime::spawn_blocking(move || {
        crate::floating_shelf::decode_thumbnail(&path, THUMBNAIL_EDGE)
    })
    .await;
    DECODING.store(false, std::sync::atomic::Ordering::Release);
    decoded
        .map_err(|error| error.to_string())?
        .map(tauri::ipc::Response::new)
        .ok_or_else(|| "No preview for this file".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn displayed_wedge_centers_match_native_release_indices() {
        let anchor = (840, 620);
        for count in 1..=MAX_WEDGES {
            let mut state = WheelState {
                entries: vec![WheelEntry::MoreActions; count],
                ..WheelState::default()
            };
            state.place_at(anchor.0, anchor.1, 1.0);
            for index in 0..count {
                // Slice `index` is drawn centred on twelve o'clock plus `index`
                // slices; its whole drawn span releases that wedge.
                let slice = std::f64::consts::TAU / count as f64;
                for offset in [-0.45, 0.0, 0.45] {
                    let angle = -std::f64::consts::FRAC_PI_2 + (index as f64 + offset) * slice;
                    let point = (
                        anchor.0 + (105.0 * angle.cos()).round() as i32,
                        anchor.1 + (105.0 * angle.sin()).round() as i32,
                    );
                    assert_eq!(state.zone_at(point.0, point.1, 1.0), HitZone::Wedge(index));
                }
            }
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn wayland_drop_uses_logical_points_across_different_monitor_scales() {
        use entropy_core::wayland_input::{MonitorLayout, surface_to_layout};

        let left = MonitorLayout {
            x: -1600.0,
            y: -100.0,
            width: 1600.0,
            height: 900.0,
            scale: 1.0,
        };
        let mut right = MonitorLayout {
            x: 0.0,
            y: 0.0,
            width: 1280.0,
            height: 800.0,
            scale: 1.25,
        };
        for scale in [1.25, 2.0] {
            right.scale = scale;
            for (monitor, other, anchor_x, other_x) in
                [(&left, &right, 1560.0, 20.0), (&right, &left, 40.0, 1580.0)]
            {
                let state = WheelState {
                    entries: vec![WheelEntry::MoreActions; 4],
                    shown: true,
                    origin: (monitor.x as i32, monitor.y as i32),
                    wayland_anchor: Some(WheelAnchor {
                        x: anchor_x,
                        y: 400.0,
                    }),
                    wayland_extent: (monitor.width, monitor.height),
                    wayland_tabs: vec![WheelTabRect {
                        category: WheelCategory::ProcessingTools,
                        x: anchor_x - 10.0,
                        y: 180.0,
                        width: 20.0,
                        height: 30.0,
                    }],
                    ..WheelState::default()
                };
                let on_other = (other_x, monitor.y + 490.0 - other.y);
                for (output, point, expected) in [
                    (monitor, (anchor_x, 280.0), HitZone::Wedge(0)),
                    (monitor, (anchor_x, 450.0), HitZone::Center),
                    (monitor, (anchor_x, 620.0), HitZone::Outside),
                    (other, on_other, HitZone::Outside),
                ] {
                    let (x, y) = surface_to_layout(output, point.0, point.1);
                    assert_eq!(state.zone_at(x as i32, y as i32, output.scale), expected);
                    assert_eq!(
                        wayland_motion_cancels(&state, (x as i32, y as i32)),
                        expected == HitZone::Outside
                    );
                }
                for y in [195.0, 225.0] {
                    let (x, y) = surface_to_layout(monitor, anchor_x, y);
                    assert!(!wayland_motion_cancels(&state, (x as i32, y as i32)));
                }
            }
        }
    }

    #[test]
    fn overflow_keeps_rendered_and_native_wedge_actions_aligned() {
        let item = WheelItem {
            action: WheelAction::Tool(entropy_core::capabilities::OperationId::Compress),
            label: "Compress",
            icon: "compress-symbolic",
            loss: entropy_core::capabilities::LossClass::Configurable,
            description: "Compress",
        };
        let mut state = WheelState::default();
        state.set_entries(vec![item; MAX_WEDGES + 1]);
        let rendered = state.displayed_items();
        assert_eq!(rendered[MAX_WEDGES - 1].action, WheelAction::More);
        for (index, item) in rendered.iter().enumerate() {
            assert_eq!(state.action_at(index), Some(item.action));
        }
        state.show_overflow_page();
        assert!(
            state
                .displayed_items()
                .iter()
                .all(|item| item.action != WheelAction::More)
        );
    }

    fn detected_file(
        kind: entropy_core::detection::FileKind,
        name: &str,
        mime: &str,
    ) -> DetectedFile {
        DetectedFile {
            path: PathBuf::from(name),
            kind,
            mime: mime.to_owned(),
            size: 1024,
        }
    }

    const ALL_CATEGORIES: [WheelCategory; 3] = [
        WheelCategory::Conversion,
        WheelCategory::ProcessingTools,
        WheelCategory::FileActions,
    ];

    #[test]
    fn mixed_format_selection_offers_no_native_wheel_in_any_category() {
        use entropy_core::detection::FileKind;
        let settings = Settings::default();
        let png = detected_file(FileKind::Image, "a.png", "image/png");
        let jpeg = detected_file(FileKind::Image, "b.jpg", "image/jpeg");
        let mp4 = detected_file(FileKind::Video, "c.mp4", "video/mp4");
        let wav = detected_file(FileKind::Audio, "d.wav", "audio/wav");
        for files in [
            vec![png.clone(), jpeg.clone()],
            vec![jpeg, png],
            vec![mp4, wav],
        ] {
            for category in ALL_CATEGORIES {
                assert!(
                    available_items(category, &files, &settings).is_empty(),
                    "{category:?} {files:?}"
                );
                assert!(
                    resolve_standalone_category(category, &files, &settings).is_none(),
                    "{category:?} {files:?}"
                );
            }
        }
    }

    #[test]
    fn single_format_selection_keeps_every_category_and_item_order() {
        use entropy_core::detection::FileKind;
        let settings = Settings::default();
        for (pair, batch_has_metadata) in [
            (
                [
                    detected_file(FileKind::Image, "a.png", "image/png"),
                    detected_file(FileKind::Image, "misnamed.jpg", "image/png"),
                ],
                true,
            ),
            (
                [
                    detected_file(FileKind::Image, "a.jpg", "image/jpeg"),
                    detected_file(FileKind::Image, "b.jpeg", "image/jpg"),
                ],
                false,
            ),
        ] {
            for category in ALL_CATEGORIES {
                let single = available_items(category, &pair[..1], &settings);
                let multi = available_items(category, &pair, &settings);
                assert!(!multi.is_empty(), "{category:?}");
                // Edit Metadata is decided per exact MIME and so may differ
                // between a single file and a batch; every other action and
                // the order of the remaining ones must be identical.
                let edit_metadata =
                    WheelAction::Tool(entropy_core::capabilities::OperationId::EditMetadata);
                assert_eq!(
                    single.iter().any(|item| item.action == edit_metadata),
                    category == WheelCategory::ProcessingTools
                );
                assert_eq!(
                    multi.iter().any(|item| item.action == edit_metadata),
                    category == WheelCategory::ProcessingTools && batch_has_metadata
                );
                let comparable = |items: &[WheelItem]| {
                    items
                        .iter()
                        .map(|item| item.action)
                        .filter(|action| *action != edit_metadata)
                        .collect::<Vec<_>>()
                };
                assert_eq!(comparable(&single), comparable(&multi), "{category:?}");
                assert_eq!(
                    resolve_standalone_category(category, &pair, &settings)
                        .map(|(resolved, _)| resolved),
                    Some(category)
                );
            }
        }
    }

    #[test]
    fn release_hit_testing_follows_cursor_centered_placement() {
        for (scale, physical_size, physical_diameter) in [
            (1.0, (400, 480), 300.0),
            (1.25, (500, 600), 375.0),
            (1.5, (600, 720), 450.0),
            (1.75, (700, 840), 525.0),
            (2.0, (800, 960), 600.0),
        ] {
            for anchor in [(840, 620), (-420, 380)] {
                let mut state = WheelState {
                    entries: vec![WheelEntry::MoreActions; 4],
                    ..WheelState::default()
                };
                let geometry = state.place_at(anchor.0, anchor.1, scale);
                assert_eq!((geometry.2, geometry.3), physical_size);
                assert_eq!(
                    DESIGN_WHEEL_DIAMETER * layout_unit(state.size) * scale,
                    physical_diameter
                );
                assert_eq!(state.zone_at(anchor.0, anchor.1, scale), HitZone::Center);
                // Straight up is the middle of slice 0; the hub cancels.
                assert_eq!(
                    state.zone_at(anchor.0, anchor.1 - (105.0 * scale).round() as i32, scale),
                    HitZone::Wedge(0)
                );
                assert_eq!(
                    state.zone_at(anchor.0, anchor.1 - (58.0 * scale).round() as i32, scale),
                    HitZone::Center
                );
                assert_eq!(
                    state.zone_at(anchor.0 + (159.0 * scale).round() as i32, anchor.1, scale),
                    HitZone::Outside
                );
            }
        }
    }

    #[test]
    fn wheel_layout_scales_with_size_and_includes_the_selected_pop() {
        for (size, width, height) in [(240, 320, 384), (300, 400, 480), (400, 534, 640)] {
            let unit = layout_unit(size);
            assert!((DESIGN_WHEEL_DIAMETER * unit - f64::from(size)).abs() < f64::EPSILON);
            assert_eq!(window_size(size), (width, height));
            let state = WheelState {
                entries: vec![WheelEntry::MoreActions; 8],
                size,
                ..WheelState::default()
            };
            let (x, y) = DESIGN_CENTER;
            for (radius, expected) in [
                (59.0, HitZone::Center),
                (61.0, HitZone::Wedge(0)),
                (156.0, HitZone::Wedge(0)),
                (158.0, HitZone::Outside),
            ] {
                assert_eq!(state.zone_at_local(x * unit, (y - radius) * unit), expected);
            }
        }
    }

    fn wheel_with_items(count: usize) -> WheelState {
        let item = WheelItem {
            action: WheelAction::Tool(entropy_core::capabilities::OperationId::Compress),
            label: "Compress",
            icon: "compress-symbolic",
            loss: entropy_core::capabilities::LossClass::Configurable,
            description: "Compress",
        };
        let mut state = WheelState {
            frontend_ready: true,
            paths_ready: true,
            shown: true,
            ..WheelState::default()
        };
        let mut items = vec![item; count];
        if count > MAX_WEDGES {
            items[MAX_WEDGES - 1].action =
                WheelAction::Tool(entropy_core::capabilities::OperationId::Resize);
        }
        state.set_entries(items);
        state
    }

    fn standalone_state(count: usize) -> WheelState {
        let mut state = wheel_with_items(count);
        state.kind = SessionKind::Standalone(StandaloneToken::generate());
        state
    }

    fn release_more(drag: bool, wayland: bool) -> WheelState {
        use entropy_core::detection::FileKind;
        let mut state = wheel_with_items(MAX_WEDGES + 1);
        state.detected = vec![
            detected_file(FileKind::Image, "first.png", "image/png"),
            detected_file(FileKind::Image, "second.png", "image/png"),
        ];
        state.paths = state.detected.iter().map(|f| f.path.clone()).collect();
        state.drag_active = drag;
        let (x, y) = (600, 400);
        if wayland {
            state.origin = (300, 0);
            state.wayland_anchor = Some(WheelAnchor { x: 300.0, y: 400.0 });
            state.wayland_extent = (1280.0, 720.0);
        } else {
            state.place_at(x, y, 1.0);
        }
        // Last slice, one step counterclockwise from twelve o'clock.
        assert_eq!(
            state.release_native(x - 62, y - 85, 1.0),
            Some(WheelAction::More)
        );
        assert!(!state.drag_active && state.paths_ready && !state.shown);
        assert_eq!(state.window_label(), "wheel");
        let payload = payload_for(&state, true, false);
        assert!(payload.anchor.is_none());
        assert!(payload.standalone_token.is_some());
        assert_eq!(
            state.apply_standalone(StandaloneInput::Ready, &Settings::default()),
            StandaloneEffect::Present
        );
        state
    }

    #[test]
    fn hold_and_drop_more_hand_off_the_selection_to_a_click() {
        for (drag, wayland) in [(false, false), (true, false), (true, true)] {
            let mut state = release_more(drag, wayland);
            let settings = Settings::default();
            let (x, y) = (DESIGN_CENTER.0, DESIGN_CENTER.1 - 105.0);
            assert_eq!(
                state.apply_standalone(StandaloneInput::Move { x, y }, &settings),
                StandaloneEffect::Select(0)
            );
            assert_eq!(
                state.apply_standalone(StandaloneInput::Release { x, y }, &settings),
                StandaloneEffect::Execute(WheelAction::Tool(
                    entropy_core::capabilities::OperationId::Resize
                ))
            );
            assert_eq!(
                state.paths,
                [PathBuf::from("first.png"), PathBuf::from("second.png")]
            );
        }
    }

    #[test]
    fn escape_or_outside_click_cancels_more_and_revokes_input() {
        for input in [
            StandaloneInput::Cancel,
            StandaloneInput::Release { x: 0.0, y: 0.0 },
        ] {
            let mut state = release_more(true, true);
            assert_eq!(
                state.apply_standalone(input, &Settings::default()),
                StandaloneEffect::Cancel
            );
            assert!(state.reset_session());
            assert!(!state.shown && !state.paths_ready && state.kind.token().is_none());
        }
    }

    #[test]
    fn overflow_larger_than_a_ring_remains_clickable() {
        let mut state = standalone_state(MAX_WEDGES * 2);
        let settings = Settings::default();
        for _ in 0..2 {
            assert_eq!(
                state.apply_standalone(StandaloneInput::Digit { value: 0 }, &settings),
                StandaloneEffect::Redraw
            );
        }
        assert_eq!(
            state.apply_standalone(
                StandaloneInput::Release {
                    x: DESIGN_CENTER.0,
                    y: DESIGN_CENTER.1 - 105.0
                },
                &settings
            ),
            StandaloneEffect::Execute(WheelAction::Tool(
                entropy_core::capabilities::OperationId::Compress
            ))
        );
    }

    #[test]
    fn standalone_tokens_are_unique_and_only_match_themselves() {
        let first = StandaloneToken::generate();
        let second = StandaloneToken::generate();
        assert_ne!(first, second);
        assert!(!first.matches(&second.0));
        assert!(!first.matches(""));
    }

    #[test]
    fn standalone_pointer_selects_and_commits_by_wedge_and_cancels_outside() {
        let settings = Settings::default();
        let mut state = standalone_state(4);
        // Slice `index` is the quarter centred on twelve o'clock plus `index`
        // quarters, clockwise, around the design centre.
        let unit = layout_unit(state.size);
        let center = (DESIGN_CENTER.0 * unit, DESIGN_CENTER.1 * unit);
        let in_wedge = |index: usize| {
            let angle = index as f64 * std::f64::consts::FRAC_PI_2;
            (
                center.0 + 105.0 * unit * angle.sin(),
                center.1 - 105.0 * unit * angle.cos(),
            )
        };
        let (x, y) = in_wedge(2);
        assert_eq!(
            state.apply_standalone(StandaloneInput::Move { x, y }, &settings),
            StandaloneEffect::Select(2)
        );
        assert_eq!(state.selected, 2);
        // Moving over the center or outside never clears the highlight.
        for (x, y) in [center, (center.0 + 300.0, center.1)] {
            assert_eq!(
                state.apply_standalone(StandaloneInput::Move { x, y }, &settings),
                StandaloneEffect::None
            );
            assert_eq!(state.selected, 2);
            assert_eq!(
                state.apply_standalone(StandaloneInput::Release { x, y }, &settings),
                StandaloneEffect::Cancel
            );
        }
        let (x, y) = in_wedge(3);
        let expected = state.action_at(3).expect("wedge action");
        assert_eq!(
            state.apply_standalone(StandaloneInput::Release { x, y }, &settings),
            StandaloneEffect::Execute(expected)
        );
    }

    #[test]
    fn standalone_keys_navigate_wrap_and_commit_selection() {
        let settings = Settings::default();
        let mut state = standalone_state(3);
        state.selected = 2;
        assert_eq!(
            state.apply_standalone(StandaloneInput::Next, &settings),
            StandaloneEffect::Select(0)
        );
        assert_eq!(
            state.apply_standalone(StandaloneInput::Previous, &settings),
            StandaloneEffect::Select(2)
        );
        for value in [4, 10] {
            assert_eq!(
                state.apply_standalone(StandaloneInput::Digit { value }, &settings),
                StandaloneEffect::None
            );
        }
        assert!(matches!(
            state.apply_standalone(StandaloneInput::Digit { value: 1 }, &settings),
            StandaloneEffect::Execute(_)
        ));
        assert!(matches!(
            state.apply_standalone(StandaloneInput::Activate, &settings),
            StandaloneEffect::Execute(_)
        ));
        assert_eq!(
            state.apply_standalone(StandaloneInput::Cancel, &settings),
            StandaloneEffect::Cancel
        );
        let mut empty = standalone_state(0);
        assert_eq!(
            empty.apply_standalone(StandaloneInput::Activate, &settings),
            StandaloneEffect::Cancel
        );
    }

    #[test]
    fn standalone_more_wedge_opens_overflow_page_instead_of_running() {
        let settings = Settings::default();
        let mut state = standalone_state(MAX_WEDGES + 2);
        // Digit 0 addresses the tenth wedge, which is the More affordance.
        assert_eq!(
            state.apply_standalone(StandaloneInput::Digit { value: 0 }, &settings),
            StandaloneEffect::Redraw
        );
        assert_eq!(state.entries.len(), 3);
        assert!(state.selected < state.entries.len());
    }

    #[test]
    fn standalone_modifier_and_category_follow_enabled_settings() {
        let settings = Settings {
            tools_enabled: false,
            ..Settings::default()
        };
        let mut state = standalone_state(2);
        state.category = WheelCategory::Conversion;
        for (modifier, category) in [
            (ModifierKey::Shift, WheelCategory::Conversion),
            (ModifierKey::Control, WheelCategory::ProcessingTools),
            (ModifierKey::Alt, WheelCategory::FileActions),
        ] {
            assert_eq!(category_for_modifier(&settings, modifier), Some(category));
        }
        // A disabled category is never entered, by modifier or by pill.
        assert_eq!(
            state.apply_standalone(
                StandaloneInput::Modifier {
                    modifier: ModifierKey::Control,
                },
                &settings,
            ),
            StandaloneEffect::None
        );
        for category in [WheelCategory::ProcessingTools, WheelCategory::Conversion] {
            assert_eq!(
                state.apply_standalone(StandaloneInput::Category { category }, &settings),
                StandaloneEffect::None
            );
        }
        assert_eq!(state.category, WheelCategory::Conversion);
    }

    #[test]
    fn session_reset_reports_standalone_and_returns_to_native() {
        let mut state = standalone_state(2);
        assert!(state.reset_session());
        assert!(!state.kind.is_standalone());
        assert!(!state.shown && !state.paths_ready);
        assert!(!state.reset_session());
    }
}
