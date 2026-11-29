// SPDX-License-Identifier: AGPL-3.0-or-later
//! Pre-created radial wheel window and its session state.
//!
//! The window is built once at startup and kept hidden. A hold or drag only
//! positions, shows, and feeds it after the frontend has registered its event
//! listeners. A loading or reloading frontend must never execute unseen actions.
//!
//! Two session kinds share the window but never each other's input. A native
//! hold or drag is fed only by the trigger daemon's gesture messages. An
//! explicit standalone launch (CLI file arguments) is fed only by renderer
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
    /// Explicit CLI launch; only token-checked renderer input feeds it.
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
        }
    }
}

impl WheelState {
    fn set_entries(&mut self, items: Vec<WheelItem>) {
        let mut entries = items
            .iter()
            .cloned()
            .map(WheelEntry::Item)
            .collect::<Vec<_>>();
        self.overflow.clear();
        if entries.len() > MAX_WEDGES {
            entries.truncate(MAX_WEDGES - 1);
            entries.push(WheelEntry::MoreActions);
            self.overflow = items
                .into_iter()
                .skip(MAX_WEDGES - 1)
                .map(WheelEntry::Item)
                .collect();
        }
        self.entries = entries;
        self.selected = usize::from(!self.entries.is_empty());
        self.hover = -1;
    }

    /// Replace the displayed page with the overflow actions (the "More" wedge).
    fn show_overflow_page(&mut self) {
        let remaining = std::mem::take(&mut self.overflow);
        self.entries = remaining;
        self.selected = usize::from(!self.entries.is_empty());
        self.hover = -1;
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
        let (x, y) = self.local(root_x, root_y, scale);
        self.zone_at_local(x, y)
    }

    /// Wedge under a wheel-window logical point (CSS pixels from its top-left).
    ///
    /// Slice 0 is drawn centred on twelve o'clock; the shared hit-test starts
    /// wedge 0 there, so the point is turned clockwise by half a slice first.
    fn zone_at_local(&self, x: f64, y: f64) -> HitZone {
        if self.entries.is_empty() {
            return HitZone::Outside;
        }
        let unit = layout_unit(self.size);
        let (dx, dy) = (x - DESIGN_CENTER.0 * unit, y - DESIGN_CENTER.1 * unit);
        let half = std::f64::consts::PI / self.entries.len() as f64;
        let (sin, cos) = half.sin_cos();
        hit_test(
            (dx * cos - dy * sin, dx * sin + dy * cos),
            DESIGN_HIT_RADIUS * unit,
            DESIGN_INNER_RADIUS * unit,
            self.entries.len(),
        )
    }

    /// End the current session; true if it was a standalone one.
    fn reset_session(&mut self) -> bool {
        self.drag_active = false;
        self.paths_ready = false;
        self.shown = false;
        std::mem::take(&mut self.kind).is_standalone()
    }

    fn clamp_selected(&mut self) {
        self.selected = self.selected.min(self.entries.len().saturating_sub(1));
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
                self.clamp_selected();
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
        self.clamp_selected();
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
    /// Present only for a standalone session: the renderer echoes it on input.
    pub standalone_token: Option<String>,
}

/// Build the single wheel window at startup and keep it hidden.
pub fn create_window(app: &tauri::AppHandle, settings: &Settings) -> tauri::Result<()> {
    let (width, height) = window_size(settings.wheel_size);
    let builder = WebviewWindowBuilder::new(app, "wheel", WebviewUrl::App("wheel.html".into()))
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
        use gtk::prelude::WidgetExt as _;
        // GTK otherwise defers the X11 surface until first show. Realization
        // allocates native resources without mapping or focusing the wheel.
        window.gtk_window()?.realize();
    }
    crate::wheel_blur::register_window(&window);
    // Keep the surface a plain helper: never a taskbar entry, never activated.
    let _ = window.set_focusable(false);
    let _ = window.set_always_on_top(true);
    Ok(())
}

/// Acknowledge listener registration before accepting a native wheel session.
#[tauri::command]
pub fn wheel_ready(window: tauri::WebviewWindow) -> Result<(), String> {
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
    crate::wheel_blur::announce(&window);
    Ok(())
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
    let _ = window.emit("wheel:show", payload);
}
fn place_and_show_window(
    window: &tauri::WebviewWindow,
    state: &mut WheelState,
    root_x: i32,
    root_y: i32,
    scale: f64,
) {
    let geometry = state.place_at(root_x, root_y, scale);
    let _ = window.set_size(PhysicalSize::new(geometry.2, geometry.3));
    let _ = window.set_position(PhysicalPosition::new(geometry.0, geometry.1));
    let _ = window.show();
    crate::wheel_blur::on_show(window);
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

/// Populate and reveal the drag wheel once detection succeeds.
pub fn set_drag_paths(app: &tauri::AppHandle, paths: Vec<PathBuf>, detected: Vec<DetectedFile>) {
    let Some(window) = app.get_webview_window("wheel") else {
        return;
    };
    let settings = app.state::<AppState>().settings();
    let scale = window.scale_factor().unwrap_or(1.0).max(1.0);
    let app_state = app.state::<AppState>();
    let mut state = app_state.wheel.lock().expect("wheel lock");
    if !state.frontend_ready
        || !state.drag_active
        || detected.is_empty()
        || detected.len() != paths.len()
    {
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
    let mut items = wheel_items_for_category(
        state.category,
        &state.detected,
        &settings.hidden_wheel_actions,
    );
    items.retain(|item| crate::actions::is_available(item.action));
    state.set_entries(items);
    if state.entries.is_empty() {
        return;
    }
    let anchor = state.anchor;
    place_and_show_window(&window, &mut state, anchor.0, anchor.1, scale);
    let payload = payload_for(&state, true, true);
    state.shown = true;
    drop(state);
    let _ = window.emit("wheel:show", payload);
}

/// Stream pointer updates and highlight the wedge under the cursor.
pub fn update_pointer(app: &tauri::AppHandle, root_x: i32, root_y: i32) {
    let Some(window) = app.get_webview_window("wheel") else {
        return;
    };
    let scale = window.scale_factor().unwrap_or(1.0).max(1.0);
    let app_state = app.state::<AppState>();
    let mut state = app_state.wheel.lock().expect("wheel lock");
    // A standalone session takes pointer input only from its own renderer.
    if state.kind.is_standalone() {
        return;
    }
    state.pointer = (root_x, root_y);
    let index = match state.zone_at(root_x, root_y, scale) {
        HitZone::Wedge(index) => i32::try_from(index).unwrap_or(-1),
        HitZone::Center | HitZone::Outside => -1,
    };
    if index != state.hover {
        state.hover = index;
        let _ = window.emit("wheel:hover", index);
        if index >= 0 && state.shown {
            crate::sound::play_wheel_switch_sound();
        }
    }
}

/// Switch the wheel category while it stays on screen.
pub fn switch_category(app: &tauri::AppHandle, category: WheelCategory) {
    let Some(window) = app.get_webview_window("wheel") else {
        return;
    };
    let settings = app.state::<AppState>().settings();
    let app_state = app.state::<AppState>();
    let mut state = app_state.wheel.lock().expect("wheel lock");
    if state.kind.is_standalone() {
        return;
    }
    if category == state.category {
        return;
    }
    state.category = category;
    let mut items = if state.paths_ready {
        wheel_items_for_category(category, &state.detected, &settings.hidden_wheel_actions)
    } else {
        Vec::new()
    };
    items.retain(|item| crate::actions::is_available(item.action));
    state.set_entries(items);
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
    let _ = window.emit("wheel:show", payload);
    if state.shown {
        crate::sound::play_wheel_switch_sound();
    }
}

/// Release over a wedge: execute its action. Center or outside cancels.
pub fn release(app: &tauri::AppHandle, root_x: i32, root_y: i32) -> Option<WheelAction> {
    let window = app.get_webview_window("wheel")?;
    let scale = window.scale_factor().unwrap_or(1.0).max(1.0);
    let app_state = app.state::<AppState>();
    let mut state = app_state.wheel.lock().expect("wheel lock");
    if state.kind.is_standalone() {
        return None;
    }
    if !state.shown || !state.paths_ready {
        return None;
    }
    let index = match state.zone_at(root_x, root_y, scale) {
        HitZone::Wedge(index) => index,
        HitZone::Center | HitZone::Outside => {
            state.drag_active = false;
            state.paths_ready = false;
            state.shown = false;
            drop(state);
            hide(app);
            return None;
        }
    };
    let action = state.action_at(index);
    if action == Some(WheelAction::More) {
        state.show_overflow_page();
        let payload = payload_for(&state, true, state.drag_active);
        let _ = window.emit("wheel:show", payload);
        crate::sound::play_wheel_switch_sound();
        return Some(WheelAction::More);
    }
    let paths = state.paths.clone();
    state.drag_active = false;
    state.paths_ready = false;
    state.shown = false;
    drop(state);
    hide(app);
    if let Some(action) = action {
        crate::actions::execute(app, action, &paths);
        Some(action)
    } else {
        None
    }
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
    let Some(window) = app.get_webview_window("wheel") else {
        return;
    };
    let was_standalone = {
        let state = app.state::<AppState>();
        let mut state = state.wheel.lock().expect("wheel lock");
        if !include_standalone && state.kind.is_standalone() {
            return;
        }
        state.reset_session()
    };
    hide_window(&window, was_standalone);
}

fn hide_window(window: &tauri::WebviewWindow, was_standalone: bool) {
    let _ = window.emit("wheel:hide", ());
    let _ = window.hide();
    if was_standalone {
        // Back to a passive helper: never focusable for hold or drag.
        let _ = window.set_focusable(false);
    }
}

/// Show an explicitly requested wheel (CLI file arguments) centered on a
/// physical root point, focused like the GTK standalone overlay.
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
    let scale = window.scale_factor().unwrap_or(1.0).max(1.0);
    window.hide().map_err(|error| error.to_string())?;
    let payload = {
        let app_state = app.state::<AppState>();
        let mut state = app_state.wheel.lock().expect("wheel lock");
        if !state.frontend_ready {
            return Err("The wheel is still loading".into());
        }
        state.reset_session();
        state.kind = SessionKind::Standalone(StandaloneToken::generate());
        state.paths_ready = true;
        state.category = category;
        state.size = settings.wheel_size;
        state.opacity = settings.wheel_opacity;
        state.anchor = (root_x, root_y);
        state.pointer = (root_x, root_y);
        state.detected = detected;
        state.paths = paths;
        state.set_entries(items);
        state.clamp_selected();
        // Only this explicit launch may take keyboard focus.
        let _ = window.set_focusable(true);
        let geometry = state.place_at(root_x, root_y, scale);
        if let Err(error) = window
            .set_size(PhysicalSize::new(geometry.2, geometry.3))
            .and_then(|()| window.set_position(PhysicalPosition::new(geometry.0, geometry.1)))
        {
            state.reset_session();
            return Err(error.to_string());
        }
        // Mapping waits for the renderer's committed input listeners, not a RAF.
        state.shown = false;
        payload_for(&state, true, false)
    };
    let _ = window.emit("wheel:show", payload);
    Ok(())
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
    if matches!(input, StandaloneInput::Ready) {
        if state.shown {
            return Ok(());
        }
        state.shown = true;
        drop(state);
        if let Err(error) = crate::native_window::present(&window) {
            dismiss(app);
            return Err(error);
        }
        return Ok(());
    }
    if !state.shown {
        return Err("The wheel input listeners are still loading".into());
    }
    match state.apply_standalone(input, &settings) {
        StandaloneEffect::None => Ok(()),
        StandaloneEffect::Select(index) => {
            drop(state);
            let index = i32::try_from(index).unwrap_or(-1);
            let _ = window.emit("wheel:hover", index);
            if index >= 0 {
                crate::sound::play_wheel_switch_sound();
            }
            Ok(())
        }
        StandaloneEffect::Redraw => {
            let payload = payload_for(&state, true, false);
            drop(state);
            let _ = window.emit("wheel:show", payload);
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
            let paths = state.paths.clone();
            let was_standalone = state.reset_session();
            drop(state);
            hide_window(&window, was_standalone);
            crate::actions::execute(app, action, &paths);
            Ok(())
        }
    }
}

#[cfg(any(windows, test))]
fn client_to_root(
    origin: tauri::PhysicalPosition<i32>,
    position: tauri::PhysicalPosition<f64>,
) -> Option<(i32, i32)> {
    let x = (f64::from(origin.x) + position.x).round();
    let y = (f64::from(origin.y) + position.y).round();
    let bounds = f64::from(i32::MIN)..=f64::from(i32::MAX);
    if !x.is_finite() || !y.is_finite() || !bounds.contains(&x) || !bounds.contains(&y) {
        return None;
    }
    Some((x as i32, y as i32))
}

/// WebView2 negotiates Copy only. The native session still validates the payload
/// and chooses the action at the physical drop point, never from animation state.
#[cfg(windows)]
pub fn handle_windows_drop(window: &tauri::Window, event: &tauri::DragDropEvent) {
    let tauri::DragDropEvent::Drop { paths, position } = event else {
        // The unchanged native tracker owns hover, category changes and cancellation.
        return;
    };
    let app = window.app_handle();
    let Ok(origin) = window.inner_position() else {
        hide(app);
        return;
    };
    let Some((root_x, root_y)) = client_to_root(origin, *position) else {
        hide(app);
        return;
    };
    app.state::<AppState>()
        .wheel
        .lock()
        .expect("wheel lock")
        .origin = (origin.x, origin.y);
    drop_paths(app, root_x, root_y, paths);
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

/// Same place as the GTK overlay: physical size follows the display scale.
pub fn configured_size(settings: &Settings) -> (u32, u32) {
    window_size(settings.wheel_size)
}

/// Preview of the current session's first file for the hub, in the shelf's
/// `width: u32 LE, height: u32 LE, RGBA bytes` layout. The path comes from
/// the native session, never from the renderer.
#[tauri::command]
pub async fn wheel_thumbnail(window: tauri::WebviewWindow) -> Result<tauri::ipc::Response, String> {
    if window.label() != "wheel" {
        return Err("Only the wheel window can request its preview".into());
    }
    // One decode at a time: a burst of wheel openings never queues large decodes.
    static DECODING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let path = window
        .state::<AppState>()
        .wheel
        .lock()
        .expect("wheel lock")
        .paths
        .first()
        .cloned()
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
    fn drop_coordinates_preserve_negative_monitor_origins_and_reject_invalid_points() {
        assert_eq!(
            client_to_root(
                PhysicalPosition::new(-1920, -120),
                PhysicalPosition::new(640.0, 80.0),
            ),
            Some((-1280, -40)),
        );
        for position in [
            PhysicalPosition::new(f64::NAN, 0.0),
            PhysicalPosition::new(0.0, f64::INFINITY),
            PhysicalPosition::new(f64::from(i32::MAX) + 1.0, 0.0),
        ] {
            assert_eq!(client_to_root(PhysicalPosition::new(0, 0), position), None);
        }
        assert_eq!(
            client_to_root(
                PhysicalPosition::new(i32::MAX, 0),
                PhysicalPosition::new(1.0, 0.0),
            ),
            None,
        );
    }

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

    fn standalone_state(count: usize) -> WheelState {
        let item = WheelItem {
            action: WheelAction::Tool(entropy_core::capabilities::OperationId::Compress),
            label: "Compress",
            icon: "compress-symbolic",
            loss: entropy_core::capabilities::LossClass::Configurable,
            description: "Compress",
        };
        let mut state = WheelState {
            kind: SessionKind::Standalone(StandaloneToken::generate()),
            paths_ready: true,
            shown: true,
            ..WheelState::default()
        };
        state.set_entries(vec![item; count]);
        state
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
