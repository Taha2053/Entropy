// Radial action wheel for Entropy.
//
// Draws 1–8 contextual wedges plus a center cancel zone on a GTK4
// `DrawingArea`, with Cairo drawing, keyboard, pointer, and gesture
// support. Animation uses frame-clock tick callbacks that hold
// `Rc<WheelInner>` clones; no polling occurs while the wheel is closed.

#![allow(clippy::needless_pass_by_value)] // GTK signal signatures

use std::cell::{Cell, RefCell};
use std::f64::consts::{FRAC_PI_2, TAU};
use std::rc::Rc;
use std::time::Duration;

use entropy_core::capabilities::{
    Capability, LossClass, OperationId, WheelAction, WheelCategory, WheelItem,
};
use entropy_core::config::WheelMode;
use gtk::gdk;
use gtk::glib;
use gtk::prelude::*;

// ── Geometry constants ──────────────────────────────────────────────

/// Minimum wheel diameter in logical pixels.
const MIN_DIAMETER: f64 = 280.0;
/// Maximum wheel diameter in logical pixels.
const MAX_DIAMETER: f64 = 440.0;
/// Center dead-zone radius as a fraction of the outer radius.
const DEAD_ZONE_FRACTION: f64 = 0.22;
/// Extra radial expansion of the selected wedge, in logical pixels.
const SELECTED_EXPAND_PX: f64 = 4.0;
/// Maximum primary wedges before a "More actions" overflow is added.
const MAX_WEDGES: usize = 8;

// ── Animation durations ─────────────────────────────────────────────

const OPEN_DURATION: Duration = Duration::from_millis(120);
const SELECT_DURATION: Duration = Duration::from_millis(80);

// ── Design tokens ───────────────────────────────────────────────────

struct Palette {
    accent: (f64, f64, f64),
    #[allow(dead_code)]
    accent_strong: (f64, f64, f64),
    surface: (f64, f64, f64),
    panel: (f64, f64, f64),
    text: (f64, f64, f64),
    muted: (f64, f64, f64),
}

const PALETTE_LIGHT: Palette = Palette {
    accent: (0.192, 0.341, 0.835),        // #3157D5
    accent_strong: (0.094, 0.224, 0.663), // #1839A9
    surface: (0.969, 0.973, 0.988),       // #F7F8FC
    panel: (1.0, 1.0, 1.0),               // #FFFFFF
    text: (0.090, 0.102, 0.137),          // #171A23
    muted: (0.392, 0.420, 0.478),         // #646B7A
};

const PALETTE_DARK: Palette = Palette {
    accent: (0.427, 0.545, 1.0),        // #6D8BFF
    accent_strong: (0.604, 0.682, 1.0), // #9AAEFF
    surface: (0.090, 0.098, 0.122),     // #17191F
    panel: (0.133, 0.145, 0.176),       // #22252D
    text: (0.961, 0.965, 0.980),        // #F5F6FA
    muted: (0.682, 0.710, 0.765),       // #AEB5C3
};

// ── Hit testing ─────────────────────────────────────────────────────

/// Result of polar hit-testing a point against the wheel geometry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HitZone {
    /// Inside the center dead zone – cancels the selection.
    Center,
    /// Inside wedge at the given zero-based index.
    Wedge(usize),
    /// Outside the wheel entirely.
    Outside,
}

/// Pure, deterministic hit-test against wheel geometry.
///
/// `point` is relative to the wheel centre (positive-x right,
/// positive-y down in screen coordinates). `outer_radius` and
/// `inner_radius` define the ring boundaries. `wedge_count` is the
/// number of displayed wedges (1..=9).
///
/// Wedges are laid out starting from −π/2 (top of screen), proceeding
/// clockwise. Each wedge spans `TAU / wedge_count` radians.
pub fn hit_test(
    point: (f64, f64),
    outer_radius: f64,
    inner_radius: f64,
    wedge_count: usize,
) -> HitZone {
    if wedge_count == 0 {
        return HitZone::Outside;
    }
    let (x, y) = point;
    let dist_sq = x * x + y * y;

    // Inner boundary: centre dead zone (inclusive).
    if dist_sq <= inner_radius * inner_radius {
        return HitZone::Center;
    }
    // Outer boundary: outside (exclusive on the boundary → inside).
    if dist_sq > outer_radius * outer_radius {
        return HitZone::Outside;
    }

    // Direct polar angle clockwise from 12 o'clock (top = -y).
    // `x.atan2(-y)` gives 0 at top, π/2 at right (+x), π at bottom (+y),
    // and -π/2 at left (-x), increasing clockwise.
    let mut angle = x.atan2(-y);
    if angle < 0.0 {
        angle += TAU;
    }
    if angle >= TAU || angle <= 0.0 {
        angle = 0.0;
    }
    let wedge_angle = TAU / wedge_count as f64;
    let mut val = angle / wedge_angle;
    // Snap to nearest integer if within floating-point error of a boundary
    // to preserve deterministic clockwise boundary assignment.
    let nearest = val.round();
    if (val - nearest).abs() < 1e-9 {
        val = nearest;
    }
    let idx = (val as usize) % wedge_count;
    HitZone::Wedge(idx)
}

// ── Wheel entry ─────────────────────────────────────────────────────

/// A resolved item on the wheel — either a real capability or the
/// synthetic "More actions" overflow wedge.
#[derive(Clone)]
enum WheelEntry {
    Item(WheelItem),
    Action(Capability),
    MoreActions,
}

impl WheelEntry {
    fn label(&self) -> &str {
        match self {
            Self::Item(item) => item.label,
            Self::Action(cap) => cap.label,
            Self::MoreActions => "More actions",
        }
    }

    fn icon_name(&self) -> &str {
        match self {
            Self::Item(item) => item.icon,
            Self::Action(cap) => cap.icon,
            Self::MoreActions => "view-more-symbolic",
        }
    }

    #[allow(dead_code)]
    fn loss(&self) -> LossClass {
        match self {
            Self::Item(item) => item.loss,
            Self::Action(cap) => cap.loss,
            Self::MoreActions => LossClass::Lossless,
        }
    }

    fn action(&self) -> Option<WheelAction> {
        match self {
            Self::Item(item) => Some(item.action),
            Self::Action(cap) => Some(WheelAction::Tool(cap.operation)),
            Self::MoreActions => Some(WheelAction::More),
        }
    }

    fn accessible_description(&self) -> String {
        match self {
            Self::Item(item) => {
                let loss = match item.loss {
                    LossClass::Lossless => "lossless",
                    LossClass::Lossy => "lossy",
                    LossClass::Configurable => "configurable quality",
                };
                format!("{} ({}) - {}", item.label, loss, item.description)
            }
            Self::Action(cap) => {
                let loss = match cap.loss {
                    LossClass::Lossless => "lossless",
                    LossClass::Lossy => "lossy",
                    LossClass::Configurable => "configurable quality",
                };
                format!("{} ({})", cap.label, loss)
            }
            Self::MoreActions => "Show additional operations".to_string(),
        }
    }
}

type ActivateCallback = Box<dyn Fn(OperationId)>;
type ActionActivateCallback = Box<dyn Fn(WheelAction)>;

// ── Internal state ──────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WheelState {
    Closed,
    Opening,
    Open,
    Closing,
}

struct WheelInner {
    area: gtk::DrawingArea,
    entries: RefCell<Vec<WheelEntry>>,
    state: Cell<WheelState>,
    category: Cell<WheelCategory>,
    mode: Cell<WheelMode>,
    /// Currently highlighted wedge index, or `None` for no selection.
    selected: Cell<Option<usize>>,
    /// Open/close animation progress: 0.0 = closed, 1.0 = fully open.
    anim_progress: Cell<f64>,
    /// Selection highlight animation progress: 0.0 → 1.0.
    select_anim: Cell<f64>,
    /// Whether reduced-motion is active (bypass interpolation).
    reduce_motion: Cell<bool>,
    /// Active tick-callback ID for the open/close animation.
    open_tick: RefCell<Option<gtk::TickCallbackId>>,
    /// Active tick-callback ID for the selection animation.
    select_tick: RefCell<Option<gtk::TickCallbackId>>,
    /// Whether the pointer button is currently held (hold mode).
    pointer_held: Cell<bool>,
    /// Activation callback.
    on_activate: RefCell<Option<ActivateCallback>>,
    /// Current dark-mode state for palette selection.
    is_dark: Cell<bool>,
    on_action_activate: RefCell<Option<ActionActivateCallback>>,
    /// Cancellation callback.
    on_cancel: RefCell<Option<Box<dyn Fn() + 'static>>>,
    /// Whether keyboard focus ring should render.
    focus_visible: Cell<bool>,
}

// ── Public API ──────────────────────────────────────────────────────

/// Radial action wheel widget.
///
/// Wraps a GTK4 `DrawingArea` drawing contextual operation wedges
/// around a center cancel zone, with full keyboard and pointer input.
pub struct RadialWheel {
    inner: Rc<WheelInner>,
}

impl RadialWheel {
    /// Create a new radial wheel. The widget starts closed and empty.
    pub fn new() -> Self {
        let area = gtk::DrawingArea::new();
        area.set_can_focus(true);
        area.set_focusable(true);
        // Request a usable minimum while allowing GTK to allocate the monitor's
        // logical-pixel workspace. Cairo receives scale-correct coordinates
        // when a window moves between monitors with different scale factors.
        area.set_content_width(MIN_DIAMETER as i32);
        area.set_content_height(MIN_DIAMETER as i32);
        area.set_hexpand(true);
        area.set_vexpand(true);
        area.set_halign(gtk::Align::Fill);
        area.set_valign(gtk::Align::Fill);

        // Accessible label.
        area.update_property(&[gtk::accessible::Property::Label("Action wheel")]);

        let inner = Rc::new(WheelInner {
            area: area.clone(),
            entries: RefCell::new(Vec::new()),
            state: Cell::new(WheelState::Closed),
            category: Cell::new(WheelCategory::ProcessingTools),
            mode: Cell::new(WheelMode::Toggle),
            selected: Cell::new(None),
            anim_progress: Cell::new(0.0),
            select_anim: Cell::new(1.0),
            reduce_motion: Cell::new(false),
            open_tick: RefCell::new(None),
            select_tick: RefCell::new(None),
            pointer_held: Cell::new(false),
            on_activate: RefCell::new(None),
            is_dark: Cell::new(false),
            focus_visible: Cell::new(false),
            on_action_activate: RefCell::new(None),
            on_cancel: RefCell::new(None),
        });

        // Track the desktop and in-app reduced-motion preference live.
        if let Some(settings) = gtk::Settings::default() {
            inner
                .reduce_motion
                .set(!settings.is_gtk_enable_animations());
            let weak = Rc::downgrade(&inner);
            settings.connect_gtk_enable_animations_notify(move |settings| {
                if let Some(inner) = weak.upgrade() {
                    inner
                        .reduce_motion
                        .set(!settings.is_gtk_enable_animations());
                }
            });
        }

        // Track dark-mode changes via adw::StyleManager.
        {
            let mgr = adw::StyleManager::default();
            inner.is_dark.set(mgr.is_dark());
            let w = Rc::downgrade(&inner);
            mgr.connect_dark_notify(move |mgr| {
                if let Some(inner) = w.upgrade() {
                    inner.is_dark.set(mgr.is_dark());
                    inner.area.queue_draw();
                }
            });
        }

        // ── Draw function ───────────────────────────────────────
        {
            let w = Rc::downgrade(&inner);
            area.set_draw_func(move |_area, cr, width, height| {
                if let Some(inner) = w.upgrade() {
                    draw_wheel(&inner, cr, width as f64, height as f64);
                }
            });
        }

        // ── Pointer motion ──────────────────────────────────────
        {
            let motion = gtk::EventControllerMotion::new();
            let w = Rc::downgrade(&inner);
            motion.connect_motion(move |_ctrl, x, y| {
                if let Some(inner) = w.upgrade() {
                    if !is_interactable(&inner) {
                        return;
                    }
                    let (cx, cy) = widget_center(&inner);
                    let (outer, dead) = effective_radii(&inner);
                    let count = inner.entries.borrow().len();
                    match hit_test((x - cx, y - cy), outer, dead, count) {
                        HitZone::Wedge(idx) => set_selected(&inner, Some(idx)),
                        HitZone::Center | HitZone::Outside => {
                            set_selected(&inner, None);
                        }
                    }
                }
            });
            area.add_controller(motion);
        }

        // ── Click gesture ───────────────────────────────────────
        {
            let click = gtk::GestureClick::new();
            click.set_button(1);

            let w = Rc::downgrade(&inner);
            click.connect_pressed(move |_gesture, _n, x, y| {
                if let Some(inner) = w.upgrade() {
                    if inner.mode.get() == WheelMode::Hold {
                        inner.pointer_held.set(true);
                    }
                    if is_interactable(&inner) {
                        let (cx, cy) = widget_center(&inner);
                        let (outer, dead) = effective_radii(&inner);
                        let count = inner.entries.borrow().len();
                        match hit_test((x - cx, y - cy), outer, dead, count) {
                            HitZone::Wedge(idx) => set_selected(&inner, Some(idx)),
                            _ => set_selected(&inner, None),
                        }
                    }
                }
            });

            let w2 = Rc::downgrade(&inner);
            click.connect_released(move |_gesture, _n, x, y| {
                if let Some(inner) = w2.upgrade() {
                    if !is_interactable(&inner) {
                        return;
                    }
                    let (cx, cy) = widget_center(&inner);
                    let (outer, dead) = effective_radii(&inner);
                    let count = inner.entries.borrow().len();
                    let zone = hit_test((x - cx, y - cy), outer, dead, count);

                    if inner.mode.get() == WheelMode::Hold {
                        inner.pointer_held.set(false);
                        match zone {
                            HitZone::Wedge(idx) => commit_selection(&inner, Some(idx)),
                            _ => cancel_wheel(&inner),
                        }
                    } else {
                        // Toggle mode: click on wedge confirms, center cancels.
                        match zone {
                            HitZone::Wedge(idx) => commit_selection(&inner, Some(idx)),
                            HitZone::Center => cancel_wheel(&inner),
                            HitZone::Outside => {}
                        }
                    }
                }
            });
            area.add_controller(click);
        }

        // ── Key controller ──────────────────────────────────────
        {
            let key_ctrl = gtk::EventControllerKey::new();
            let w = Rc::downgrade(&inner);
            key_ctrl.connect_key_pressed(move |_ctrl, keyval, _code, _mods| {
                let Some(inner) = w.upgrade() else {
                    return glib::Propagation::Proceed;
                };
                if !is_interactable(&inner) {
                    return glib::Propagation::Proceed;
                }
                let count = inner.entries.borrow().len();
                if count == 0 {
                    return glib::Propagation::Proceed;
                }
                match keyval {
                    v if v == gdk::Key::Escape => {
                        cancel_wheel(&inner);
                        glib::Propagation::Stop
                    }
                    v if v == gdk::Key::Return || v == gdk::Key::KP_Enter => {
                        commit_selection(&inner, inner.selected.get());
                        glib::Propagation::Stop
                    }
                    v if v == gdk::Key::Home => {
                        set_selected(&inner, None);
                        glib::Propagation::Stop
                    }
                    v if v == gdk::Key::Right || v == gdk::Key::Down => {
                        let next = match inner.selected.get() {
                            None => 0,
                            Some(i) => (i + 1) % count,
                        };
                        set_selected(&inner, Some(next));
                        glib::Propagation::Stop
                    }
                    v if v == gdk::Key::Left || v == gdk::Key::Up => {
                        let prev = match inner.selected.get() {
                            None => count - 1,
                            Some(0) => count - 1,
                            Some(i) => i - 1,
                        };
                        set_selected(&inner, Some(prev));
                        glib::Propagation::Stop
                    }
                    _ => glib::Propagation::Proceed,
                }
            });
            area.add_controller(key_ctrl);
        }

        // ── Focus controller ────────────────────────────────────
        {
            let focus_ctrl = gtk::EventControllerFocus::new();
            let w = Rc::downgrade(&inner);
            focus_ctrl.connect_enter(move |_ctrl| {
                if let Some(inner) = w.upgrade() {
                    inner.focus_visible.set(true);
                    inner.area.queue_draw();
                }
            });
            let w2 = Rc::downgrade(&inner);
            focus_ctrl.connect_leave(move |_ctrl| {
                if let Some(inner) = w2.upgrade() {
                    inner.focus_visible.set(false);
                    inner.area.queue_draw();
                }
            });
            area.add_controller(focus_ctrl);
        }

        RadialWheel { inner }
    }

    /// Return a reference to the underlying GTK widget.
    pub fn widget(&self) -> &gtk::DrawingArea {
        &self.inner.area
    }

    /// Replace the displayed actions. If `actions` contains more than
    /// eight entries the list is truncated and an explicit "More
    /// actions" wedge is appended. An empty list is valid (nothing
    /// to draw).
    pub fn set_actions(&self, actions: Vec<Capability>) {
        let mut entries: Vec<WheelEntry> = actions.into_iter().map(WheelEntry::Action).collect();
        if entries.len() > MAX_WEDGES {
            entries.truncate(MAX_WEDGES - 1);
            entries.push(WheelEntry::MoreActions);
        }
        *self.inner.entries.borrow_mut() = entries;
        self.inner.selected.set(None);
        self.inner.area.queue_draw();
    }

    /// Open the wheel in the given interaction mode.
    pub fn open(&self, mode: WheelMode) {
        self.inner.mode.set(mode);
        let st = self.inner.state.get();
        if st == WheelState::Open || st == WheelState::Opening {
            return;
        }
        self.inner.state.set(WheelState::Opening);
        start_open_animation(&self.inner, true);
    }

    /// Close the wheel without emitting any action.
    pub fn close(&self) {
        cancel_wheel(&self.inner);
    }

    /// Commit the highlighted action when a hold-mode activation is released.
    /// Releasing with no highlighted wedge cancels.
    pub fn release_hold(&self) {
        if self.inner.mode.get() == WheelMode::Hold && self.is_open() {
            commit_selection(&self.inner, self.inner.selected.get());
        }
    }

    /// Whether the wheel is currently visible (opening or fully open).
    pub fn is_open(&self) -> bool {
        matches!(
            self.inner.state.get(),
            WheelState::Open | WheelState::Opening
        )
    }

    /// Register a callback invoked when the user confirms an action.
    /// The callback receives only the selected `OperationId`.
    ///
    /// The synthetic "More actions" wedge is not emitted via this
    /// callback; a host would handle the overflow expansion separately.
    #[allow(dead_code)]
    pub fn connect_activate(&self, f: impl Fn(OperationId) + 'static) {
        *self.inner.on_activate.borrow_mut() = Some(Box::new(f));
    }
    /// Set category and wheel items directly for one of the three modifier wheels.
    pub fn set_wheel_items(&self, category: WheelCategory, items: Vec<WheelItem>) {
        self.inner.category.set(category);
        let mut entries: Vec<WheelEntry> = items.into_iter().map(WheelEntry::Item).collect();
        if entries.len() > MAX_WEDGES {
            entries.truncate(MAX_WEDGES - 1);
            entries.push(WheelEntry::MoreActions);
        }
        *self.inner.entries.borrow_mut() = entries;
        self.inner.selected.set(None);
        self.inner.area.queue_draw();
    }

    /// Return the active wheel category.
    #[allow(dead_code)]
    pub fn category(&self) -> WheelCategory {
        self.inner.category.get()
    }

    /// Update category without changing items.
    #[allow(dead_code)]
    pub fn set_category(&self, category: WheelCategory) {
        if self.inner.category.get() != category {
            self.inner.category.set(category);
            self.inner.area.queue_draw();
        }
    }

    /// Update hover selection during a drag operation.
    /// Returns `Some(idx)` if pointer is inside a valid wedge, or `None` if center/outside.
    pub fn update_drag_hover(&self, x: f64, y: f64) -> Option<usize> {
        if !is_interactable(&self.inner) {
            return None;
        }
        let (cx, cy) = widget_center(&self.inner);
        let (outer, dead) = effective_radii(&self.inner);
        let count = self.inner.entries.borrow().len();
        match hit_test((x - cx, y - cy), outer, dead, count) {
            HitZone::Wedge(idx) => {
                set_selected(&self.inner, Some(idx));
                Some(idx)
            }
            HitZone::Center | HitZone::Outside => {
                set_selected(&self.inner, None);
                None
            }
        }
    }

    /// Retrieve the action at coordinates (x, y). Returns `None` if dropped outside/center.
    pub fn get_action_at(&self, x: f64, y: f64) -> Option<WheelAction> {
        let (cx, cy) = widget_center(&self.inner);
        let (outer, dead) = effective_radii(&self.inner);
        let count = self.inner.entries.borrow().len();
        match hit_test((x - cx, y - cy), outer, dead, count) {
            HitZone::Wedge(idx) => {
                let entries = self.inner.entries.borrow();
                entries.get(idx).and_then(|e| e.action())
            }
            _ => None,
        }
    }

    /// Connect an activation callback for any WheelAction (Convert, Tool, FileAction).
    pub fn connect_action_activate(&self, f: impl Fn(WheelAction) + 'static) {
        *self.inner.on_action_activate.borrow_mut() = Some(Box::new(f));
    }

    /// Connect a cancellation callback invoked when the wheel cancels (e.g. center click or Escape).
    pub fn connect_cancel(&self, f: impl Fn() + 'static) {
        *self.inner.on_cancel.borrow_mut() = Some(Box::new(f));
    }
}

// ── Internal helpers ────────────────────────────────────────────────

/// Whether the wheel is in a state that accepts user input.
fn is_interactable(inner: &WheelInner) -> bool {
    matches!(inner.state.get(), WheelState::Open | WheelState::Opening)
}

/// Centre of the drawing area widget in logical coordinates.
fn widget_center(inner: &WheelInner) -> (f64, f64) {
    let w = inner.area.width() as f64;
    let h = inner.area.height() as f64;
    (w / 2.0, h / 2.0)
}

/// Compute outer and dead-zone radii from the current logical-pixel
/// allocation. The natural request is the usable minimum, but constrained
/// monitors may allocate less; never draw outside that allocation.
fn effective_radii(inner: &WheelInner) -> (f64, f64) {
    let width = inner.area.width().max(0) as f64;
    let height = inner.area.height().max(0) as f64;
    let diameter = width.min(height).min(MAX_DIAMETER);
    let outer = diameter / 2.0;
    let dead = outer * DEAD_ZONE_FRACTION;
    (outer, dead)
}

fn set_selected(inner: &Rc<WheelInner>, idx: Option<usize>) {
    if inner.selected.get() == idx {
        return;
    }
    inner.selected.set(idx);
    inner.select_anim.set(0.0);
    if inner.reduce_motion.get() {
        inner.select_anim.set(1.0);
    } else {
        start_select_animation(inner);
    }
    // Update accessible description reflecting current selection.
    let desc = match idx {
        Some(i) => inner
            .entries
            .borrow()
            .get(i)
            .map(|e| e.accessible_description())
            .unwrap_or_else(|| "Action wheel".to_string()),
        None => "Action wheel".to_string(),
    };
    inner
        .area
        .update_property(&[gtk::accessible::Property::Description(&desc)]);
    inner.area.queue_draw();
}

fn commit_selection(inner: &Rc<WheelInner>, idx: Option<usize>) {
    let action = idx.and_then(|i| {
        let entries = inner.entries.borrow();
        entries.get(i).and_then(|e| e.action())
    });
    close_wheel_internal(inner);
    if let Some(act) = action {
        let action_cb = inner.on_action_activate.borrow();
        if let Some(f) = action_cb.as_ref() {
            f(act);
        }
        if let WheelAction::Tool(op) = act {
            let cb = inner.on_activate.borrow();
            if let Some(f) = cb.as_ref() {
                f(op);
            }
        }
    }
}

fn cancel_wheel(inner: &Rc<WheelInner>) {
    close_wheel_internal(inner);
    let cb = inner.on_cancel.borrow();
    if let Some(f) = cb.as_ref() {
        f();
    }
}

fn close_wheel_internal(inner: &Rc<WheelInner>) {
    let st = inner.state.get();
    if st == WheelState::Closed || st == WheelState::Closing {
        return;
    }
    inner.state.set(WheelState::Closing);
    inner.selected.set(None);
    inner.pointer_held.set(false);
    start_open_animation(inner, false);
}

// ── Animation ───────────────────────────────────────────────────────

fn ease_out_cubic(t: f64) -> f64 {
    let u = 1.0 - t;
    1.0 - u * u * u
}

/// Start or restart the open/close animation via a frame-clock tick.
fn start_open_animation(inner: &Rc<WheelInner>, opening: bool) {
    // Cancel any running open/close tick.
    if let Some(id) = inner.open_tick.borrow_mut().take() {
        id.remove();
    }

    let target_state = if opening {
        WheelState::Open
    } else {
        WheelState::Closed
    };

    if inner.reduce_motion.get() {
        inner.anim_progress.set(if opening { 1.0 } else { 0.0 });
        inner.state.set(target_state);
        inner.area.queue_draw();
        return;
    }

    let target_val: f64 = if opening { 1.0 } else { 0.0 };
    let start_val = inner.anim_progress.get();
    let dur_us = OPEN_DURATION.as_micros() as f64;
    let first_frame = Cell::new(0i64);
    let w = inner.clone();

    let id = inner.area.add_tick_callback(move |_widget, clock| {
        let now = clock.frame_time();
        let t0 = if first_frame.get() == 0 {
            first_frame.set(now);
            now
        } else {
            first_frame.get()
        };
        let elapsed = (now - t0) as f64;
        let t = (elapsed / dur_us).clamp(0.0, 1.0);
        let eased = ease_out_cubic(t);
        let val = start_val + (target_val - start_val) * eased;
        w.anim_progress.set(val);

        if t >= 1.0 {
            w.state.set(target_state);
            w.area.queue_draw();
            glib::ControlFlow::Break
        } else {
            w.area.queue_draw();
            glib::ControlFlow::Continue
        }
    });

    *inner.open_tick.borrow_mut() = Some(id);
}

/// Start or restart the selection-highlight animation.
fn start_select_animation(inner: &Rc<WheelInner>) {
    if let Some(id) = inner.select_tick.borrow_mut().take() {
        id.remove();
    }

    let dur_us = SELECT_DURATION.as_micros() as f64;
    let first_frame = Cell::new(0i64);
    let w = inner.clone();

    let id = inner.area.add_tick_callback(move |_widget, clock| {
        let now = clock.frame_time();
        let t0 = if first_frame.get() == 0 {
            first_frame.set(now);
            now
        } else {
            first_frame.get()
        };
        let elapsed = (now - t0) as f64;
        let t = (elapsed / dur_us).clamp(0.0, 1.0);
        w.select_anim.set(ease_out_cubic(t));
        w.area.queue_draw();

        if t >= 1.0 {
            glib::ControlFlow::Break
        } else {
            glib::ControlFlow::Continue
        }
    });

    *inner.select_tick.borrow_mut() = Some(id);
}

// ── Drawing ─────────────────────────────────────────────────────────

fn draw_wheel(inner: &WheelInner, cr: &gtk::cairo::Context, width: f64, height: f64) {
    let progress = inner.anim_progress.get();

    // Nothing to render while fully closed.
    if inner.state.get() == WheelState::Closed && progress <= 0.0 {
        return;
    }

    let entries = inner.entries.borrow();
    let count = entries.len();
    if count == 0 {
        return;
    }

    let palette = if inner.is_dark.get() {
        &PALETTE_DARK
    } else {
        &PALETTE_LIGHT
    };

    let cx = width / 2.0;
    let cy = height / 2.0;
    let diameter = width.max(0.0).min(height.max(0.0)).min(MAX_DIAMETER);
    let full_outer = diameter / 2.0;
    // Scale the outer radius by animation progress so the wheel
    // expands/contracts smoothly.
    let outer = full_outer * progress;
    let dead = outer * DEAD_ZONE_FRACTION;
    let selected = inner.selected.get();
    let sel_anim = inner.select_anim.get();
    let wedge_angle = TAU / count as f64;

    let _ = cr.save();

    // ── Wedges ──────────────────────────────────────────────────
    for i in 0..count {
        let start_angle = -FRAC_PI_2 + (i as f64) * wedge_angle;
        let end_angle = start_angle + wedge_angle;

        let is_selected = selected == Some(i);
        let expand = if is_selected {
            SELECTED_EXPAND_PX * sel_anim
        } else {
            0.0
        };
        let r_outer = outer + expand;
        let r_inner = dead;

        // Build wedge path.
        cr.new_path();
        cr.arc(cx, cy, r_outer, start_angle, end_angle);
        cr.arc_negative(cx, cy, r_inner, end_angle, start_angle);
        cr.close_path();

        // Fill colour.
        if is_selected {
            let (r, g, b) = palette.accent;
            cr.set_source_rgb(r, g, b);
        } else {
            let (r, g, b) = palette.panel;
            cr.set_source_rgb(r, g, b);
        }
        let _ = cr.fill_preserve();

        // Separator stroke.
        {
            let (r, g, b) = palette.muted;
            cr.set_source_rgba(r, g, b, 0.25);
        }
        cr.set_line_width(1.0);
        let _ = cr.stroke();

        // ── Icon glyph (symbolic placeholder) ───────────────
        let mid_angle = start_angle + wedge_angle / 2.0;
        let label_r = (r_inner + r_outer) / 2.0;
        let lx = cx + label_r * mid_angle.cos();
        let ly = cy + label_r * mid_angle.sin();

        let label_text = entries[i].label();
        let icon_name = entries[i].icon_name();
        let icon_char: char = icon_name.chars().find(|c| c.is_alphabetic()).unwrap_or('?');

        // Text colour: contrasting against fill.
        let text_rgb = if is_selected {
            palette.panel
        } else {
            palette.text
        };

        // Icon character above label.
        {
            let _ = cr.save();
            cr.set_font_size(14.0);
            let (r, g, b) = text_rgb;
            cr.set_source_rgb(r, g, b);
            let glyph = icon_char.to_string();
            if let Ok(ext) = cr.text_extents(&glyph) {
                cr.move_to(lx - ext.width() / 2.0, ly - 4.0 + ext.height() / 2.0);
                let _ = cr.show_text(&glyph);
            }
            let _ = cr.restore();
        }

        // Horizontal label.
        {
            let _ = cr.save();
            cr.set_font_size(11.0);
            let (r, g, b) = text_rgb;
            cr.set_source_rgb(r, g, b);
            if let Ok(ext) = cr.text_extents(label_text) {
                cr.move_to(lx - ext.width() / 2.0, ly + 10.0 + ext.height() / 2.0);
                let _ = cr.show_text(label_text);
            }
            let _ = cr.restore();
        }
    }

    // ── Center dead zone ────────────────────────────────────────
    cr.new_path();
    cr.arc(cx, cy, dead, 0.0, TAU);
    cr.close_path();
    {
        let (r, g, b) = palette.surface;
        cr.set_source_rgb(r, g, b);
    }
    let _ = cr.fill_preserve();
    {
        let (r, g, b) = palette.muted;
        cr.set_source_rgba(r, g, b, 0.3);
    }
    cr.set_line_width(1.0);
    let _ = cr.stroke();

    // Category title and action or cancel label
    {
        let _ = cr.save();
        let cat = inner.category.get();
        let title = cat.title();

        // Category heading (e.g. CONVERT (Shift), TOOLS (Ctrl), FILE ACTIONS (Alt))
        cr.set_font_size(9.0);
        let (r, g, b) = palette.accent;
        cr.set_source_rgb(r, g, b);
        if let Ok(ext) = cr.text_extents(title) {
            cr.move_to(cx - ext.width() / 2.0, cy - 8.0);
            let _ = cr.show_text(title);
        }

        // Subtitle: selected item or cancel cross
        if let Some(idx) = selected {
            let label = entries.get(idx).map(|e| e.label()).unwrap_or("");
            cr.set_font_size(11.0);
            let (r, g, b) = palette.text;
            cr.set_source_rgb(r, g, b);
            if let Ok(ext) = cr.text_extents(label) {
                cr.move_to(cx - ext.width() / 2.0, cy + 10.0);
                let _ = cr.show_text(label);
            }
        } else {
            cr.set_font_size(12.0);
            let (r, g, b) = palette.muted;
            cr.set_source_rgb(r, g, b);
            if let Ok(ext) = cr.text_extents("\u{2715} Cancel") {
                cr.move_to(cx - ext.width() / 2.0, cy + 10.0);
                let _ = cr.show_text("\u{2715} Cancel");
            }
        }
        let _ = cr.restore();
    }

    // ── Focus ring ──────────────────────────────────────────────
    if inner.focus_visible.get() {
        cr.new_path();
        cr.arc(cx, cy, outer + 3.0, 0.0, TAU);
        let (r, g, b) = palette.accent;
        cr.set_source_rgba(r, g, b, 0.6);
        cr.set_line_width(2.0);
        let _ = cr.stroke();
    }

    let _ = cr.restore();
}

// ── Tests ───────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    // ── Deterministic pure hit-test boundary tests ──────────────

    #[test]
    fn center_dead_zone() {
        assert_eq!(hit_test((0.0, 0.0), 200.0, 44.0, 4), HitZone::Center);
        assert_eq!(hit_test((10.0, 0.0), 200.0, 44.0, 4), HitZone::Center);
        // Just inside the dead zone boundary.
        assert_eq!(hit_test((43.9, 0.0), 200.0, 44.0, 4), HitZone::Center);
    }

    #[test]
    fn exact_inner_boundary_is_center() {
        // Point exactly on the dead-zone radius: dist² ≤ r² → Center.
        assert_eq!(hit_test((44.0, 0.0), 200.0, 44.0, 4), HitZone::Center);
    }

    #[test]
    fn just_past_inner_boundary_is_wedge() {
        assert_eq!(hit_test((44.01, 0.0), 200.0, 44.0, 4), HitZone::Wedge(1));
    }

    #[test]
    fn outside_wheel() {
        assert_eq!(hit_test((201.0, 0.0), 200.0, 44.0, 4), HitZone::Outside);
        assert_eq!(hit_test((150.0, 150.0), 200.0, 44.0, 4), HitZone::Outside);
    }

    #[test]
    fn exact_outer_boundary_is_wedge() {
        // dist² = r² → not outside (strict >), so it's a wedge.
        assert_eq!(hit_test((200.0, 0.0), 200.0, 44.0, 4), HitZone::Wedge(1));
    }

    #[test]
    fn zero_wedges_always_outside() {
        assert_eq!(hit_test((50.0, 0.0), 200.0, 44.0, 0), HitZone::Outside);
        assert_eq!(hit_test((0.0, 0.0), 200.0, 44.0, 0), HitZone::Outside);
    }

    #[test]
    fn single_wedge_covers_entire_ring() {
        assert_eq!(hit_test((100.0, 0.0), 200.0, 44.0, 1), HitZone::Wedge(0));
        assert_eq!(hit_test((-100.0, 0.0), 200.0, 44.0, 1), HitZone::Wedge(0));
        assert_eq!(hit_test((0.0, -100.0), 200.0, 44.0, 1), HitZone::Wedge(0));
        assert_eq!(hit_test((0.0, 100.0), 200.0, 44.0, 1), HitZone::Wedge(0));
    }

    #[test]
    fn four_wedge_cardinal_directions() {
        let r = 100.0;
        let dead = 20.0;
        // 4 wedges of 90° each starting from top.
        // Up (−y) → wedge 0.
        assert_eq!(hit_test((0.0, -50.0), r, dead, 4), HitZone::Wedge(0));
        // Right (+x) → wedge 1.
        assert_eq!(hit_test((50.0, 0.0), r, dead, 4), HitZone::Wedge(1));
        // Down (+y) → wedge 2.
        assert_eq!(hit_test((0.0, 50.0), r, dead, 4), HitZone::Wedge(2));
        // Left (−x) → wedge 3.
        assert_eq!(hit_test((-50.0, 0.0), r, dead, 4), HitZone::Wedge(3));
    }

    #[test]
    fn four_wedge_diagonals() {
        let r = 100.0;
        let dead = 20.0;
        // Top-right → wedge 0 (within first 90° from top).
        assert_eq!(hit_test((30.0, -50.0), r, dead, 4), HitZone::Wedge(0));
        // Bottom-right → wedge 1.
        assert_eq!(hit_test((50.0, 30.0), r, dead, 4), HitZone::Wedge(1));
        // Bottom-left → wedge 2.
        assert_eq!(hit_test((-30.0, 50.0), r, dead, 4), HitZone::Wedge(2));
        // Top-left → wedge 3.
        assert_eq!(hit_test((-50.0, -30.0), r, dead, 4), HitZone::Wedge(3));
    }

    #[test]
    fn eight_wedge_all_octants() {
        let r = 200.0;
        let dead = 44.0;
        // 8 wedges of 45° each.
        assert_eq!(hit_test((0.0, -100.0), r, dead, 8), HitZone::Wedge(0));
        assert_eq!(hit_test((70.0, -70.0), r, dead, 8), HitZone::Wedge(1));
        assert_eq!(hit_test((100.0, 0.0), r, dead, 8), HitZone::Wedge(2));
        assert_eq!(hit_test((70.0, 70.0), r, dead, 8), HitZone::Wedge(3));
        assert_eq!(hit_test((0.0, 100.0), r, dead, 8), HitZone::Wedge(4));
        assert_eq!(hit_test((-70.0, 70.0), r, dead, 8), HitZone::Wedge(5));
        assert_eq!(hit_test((-100.0, 0.0), r, dead, 8), HitZone::Wedge(6));
        assert_eq!(hit_test((-70.0, -70.0), r, dead, 8), HitZone::Wedge(7));
    }

    #[test]
    fn three_wedge_boundaries() {
        let r = 150.0;
        let dead = 30.0;
        // 3 wedges of 120° each starting from top (-π/2).
        // Top start boundary (0°) → wedge 0.
        assert_eq!(hit_test((0.0, -80.0), r, dead, 3), HitZone::Wedge(0));
        // Lower-right: (80.0, 50.0) is at ~122° (past the 120° boundary) → wedge 1.
        assert_eq!(hit_test((80.0, 50.0), r, dead, 3), HitZone::Wedge(1));
        // Lower-left: (-80.0, 50.0) is at ~238° (before the 240° boundary) → wedge 1.
        assert_eq!(hit_test((-80.0, 50.0), r, dead, 3), HitZone::Wedge(1));
        // Past the 240° boundary into wedge 2.
        assert_eq!(hit_test((-80.0, 40.0), r, dead, 3), HitZone::Wedge(2));
    }

    #[test]
    fn five_wedge_layout() {
        let r = 200.0;
        let dead = 40.0;
        // 5 wedges of 72° each. Top → wedge 0.
        assert_eq!(hit_test((0.0, -100.0), r, dead, 5), HitZone::Wedge(0));
    }

    #[test]
    fn ease_out_cubic_endpoints() {
        assert!((ease_out_cubic(0.0) - 0.0).abs() < f64::EPSILON);
        assert!((ease_out_cubic(1.0) - 1.0).abs() < f64::EPSILON);
    }

    #[test]
    fn ease_out_cubic_midpoint() {
        let mid = ease_out_cubic(0.5);
        // Should be > 0.5 (starts fast, decelerates).
        assert!(mid > 0.5);
        assert!(mid < 1.0);
    }
    #[test]
    fn category_titles_and_hints_match_modifiers() {
        assert_eq!(WheelCategory::Conversion.shortcut_hint(), "Shift + Drag");
        assert_eq!(
            WheelCategory::ProcessingTools.shortcut_hint(),
            "Ctrl + Drag"
        );
        assert_eq!(WheelCategory::FileActions.shortcut_hint(), "Alt + Drag");
    }

    #[test]
    fn wheel_entry_item_mapping() {
        let item = WheelItem {
            action: WheelAction::Convert(entropy_core::jobs::ConvertFormat::WebP),
            label: "WebP",
            icon: "image-x-generic-symbolic",
            loss: LossClass::Configurable,
            description: "Convert to WebP",
        };
        let entry = WheelEntry::Item(item.clone());
        assert_eq!(entry.label(), "WebP");
        assert_eq!(entry.icon_name(), "image-x-generic-symbolic");
        assert_eq!(entry.loss(), LossClass::Configurable);
        assert_eq!(
            entry.action(),
            Some(WheelAction::Convert(
                entropy_core::jobs::ConvertFormat::WebP
            ))
        );
    }
}
