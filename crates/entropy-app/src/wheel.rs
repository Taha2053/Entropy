// Radial action wheel for Entropy.
//
// Draws contextual wedges and the center cancel zone with Cairo, while
// GTK widgets provide bundled icons, shaped labels, and accessible actions.
// Animation uses frame-clock tick callbacks; no polling occurs while closed.

#![allow(clippy::needless_pass_by_value)] // GTK signal signatures

use std::cell::{Cell, RefCell};
use std::f64::consts::{FRAC_PI_2, TAU};
use std::rc::Rc;
use std::sync::Once;
use std::time::Duration;

use entropy_core::capabilities::{
    FileManagementAction, LossClass, OperationId, WheelAction, WheelCategory, WheelItem,
};
use entropy_core::config::{HexColor, WheelMode};
use entropy_core::jobs::ConvertFormat;
use gtk::gdk;
use gtk::gio;
use gtk::glib;
use gtk::prelude::*;

// ── Geometry constants ──────────────────────────────────────────────

/// Minimum wheel diameter in logical pixels.
pub const MIN_DIAMETER: f64 = 240.0;
/// Maximum wheel diameter in logical pixels.
pub const MAX_DIAMETER: f64 = 440.0;
/// Default wheel diameter in logical pixels.
pub const DEFAULT_WHEEL_SIZE: i32 = 320;
/// Top padding above the wheel circle to allow comfortable clearance for the category buttons.
pub const WHEEL_TOP_PADDING: f64 = 62.0;
/// Extra vertical space in the widget allocation for top buttons and bottom badge.
pub const WHEEL_EXTRA_HEIGHT: f64 = 96.0;

/// Format byte count into human-readable representation (e.g. "310 KB", "1.4 MB").
pub fn format_file_size(bytes: u64) -> String {
    if bytes == 0 {
        return String::new();
    }
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.0} KB", (bytes as f64) / 1024.0)
    } else if bytes < 1024 * 1024 * 1024 {
        format!("{:.1} MB", (bytes as f64) / (1024.0 * 1024.0))
    } else {
        format!("{:.2} GB", (bytes as f64) / (1024.0 * 1024.0 * 1024.0))
    }
}
/// Wheel outer ring radius as a fraction of widget diameter.
const RING_DIAMETER_RATIO: f64 = 0.74;
/// Center dead-zone radius as a fraction of the outer radius. Large enough
/// for the hub to show the selected short label inside the cancel zone.
const DEAD_ZONE_FRACTION: f64 = 0.38;
const SELECTED_EXPAND_PX: f64 = 3.0;
/// Visual gap between neighbouring petals and between petals and hub.
const PETAL_GAP_PX: f64 = 5.0;
/// Minimum clearance between a petal label box and its petal outline.
const LABEL_MARGIN_PX: f64 = 3.0;
/// Ten 36° wedges remain readable at the minimum supported size.
const MAX_WEDGES: usize = 10;

// ── Animation durations ─────────────────────────────────────────────

const OPEN_DURATION: Duration = Duration::from_millis(120);
const SELECT_DURATION: Duration = Duration::from_millis(80);

// ── Design tokens ───────────────────────────────────────────────────

struct Palette {
    /// Soft backing disc behind the petals.
    ring: (f64, f64, f64),
    /// Hub fill.
    hub: (f64, f64, f64),
    /// Petal fill (top and bottom of the subtle vertical gradient).
    petal_top: (f64, f64, f64),
    petal_bottom: (f64, f64, f64),
    /// Hairline outline for petals, hub, and ring.
    edge: (f64, f64, f64, f64),
}

const PALETTE_LIGHT: Palette = Palette {
    ring: (0.925, 0.929, 0.937),         // #ECEDEF
    hub: (1.0, 1.0, 1.0),                // #FFFFFF
    petal_top: (0.976, 0.976, 0.980),    // #F9F9FA
    petal_bottom: (0.937, 0.941, 0.949), // #EFF0F2
    edge: (0.0, 0.0, 0.0, 0.07),
};

const PALETTE_DARK: Palette = Palette {
    ring: (0.110, 0.118, 0.137),         // #1C1E23
    hub: (0.153, 0.165, 0.192),          // #272A31
    petal_top: (0.204, 0.216, 0.247),    // #34373F
    petal_bottom: (0.173, 0.184, 0.212), // #2C2F36
    edge: (1.0, 1.0, 1.0, 0.07),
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
/// number of displayed wedges (1..=MAX_WEDGES).
///
/// Wedges are laid out starting from −π/2 (top of screen), proceeding
/// clockwise. Each wedge spans `TAU / wedge_count` radians.
pub fn hit_test(
    point: (f64, f64),
    outer_radius: f64,
    inner_radius: f64,
    wedge_count: usize,
) -> HitZone {
    if wedge_count == 0
        || wedge_count > MAX_WEDGES
        || !point.0.is_finite()
        || !point.1.is_finite()
        || !outer_radius.is_finite()
        || !inner_radius.is_finite()
        || outer_radius <= 0.0
        || inner_radius < 0.0
        || inner_radius >= outer_radius
    {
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
    MoreActions,
}

impl WheelEntry {
    fn label(&self) -> &str {
        match self {
            Self::Item(item) => item.label,
            Self::MoreActions => "More actions",
        }
    }

    fn icon_name(&self) -> &'static str {
        match self.action() {
            Some(WheelAction::Convert(format)) => format_icon_name(format),
            Some(WheelAction::Tool(operation)) => operation_icon_name(operation),
            Some(WheelAction::FileAction(action)) => file_action_icon_name(action),
            Some(WheelAction::More) | None => "entropy-more-symbolic",
        }
    }

    fn action(&self) -> Option<WheelAction> {
        match self {
            Self::Item(item) => Some(item.action),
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
            Self::MoreActions => "Show additional operations".to_string(),
        }
    }

    /// Conversion targets render as bold format text only, like a format
    /// picker; tools, file actions, and overflow keep their bundled icons.
    fn is_format(&self) -> bool {
        matches!(self.action(), Some(WheelAction::Convert(_)))
    }

    /// Plain-language caption shown below the wheel for the selection.
    fn caption(&self) -> String {
        match self {
            Self::Item(item) if matches!(item.action, WheelAction::Convert(_)) => {
                format!("Convert to {}", item.label)
            }
            Self::Item(item) => item.label.to_owned(),
            Self::MoreActions => "Show more actions".to_owned(),
        }
    }
}

type ActionActivateCallback = Box<dyn Fn(WheelAction)>;

// ── Internal state ──────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WheelState {
    Closed,
    Opening,
    Open,
    Closing,
}
struct CategoryChipWidgets {
    unit: gtk::Box,
    keycap: gtk::Label,
    desc: gtk::Label,
}

struct WheelInner {
    root: gtk::Overlay,
    area: gtk::DrawingArea,
    content: gtk::Fixed,
    entry_buttons: RefCell<Vec<gtk::Button>>,
    hub: gtk::Box,
    hub_label: gtk::Label,
    hub_size: gtk::Label,
    action_caption: gtk::Label,
    category_chip_box: gtk::Box,
    category_chips: Vec<CategoryChipWidgets>,
    selection_badge: gtk::Label,
    entries: RefCell<Vec<WheelEntry>>,
    overflow_entries: RefCell<Vec<WheelEntry>>,
    state: Cell<WheelState>,
    category: Cell<WheelCategory>,
    mode: Cell<WheelMode>,
    /// Currently highlighted wedge index, or `None` for no selection.
    selected: Cell<Option<usize>>,
    /// Open/close animation progress: 0.0 = closed, 1.0 = fully open.
    anim_progress: Cell<f64>,
    /// Selection highlight animation progress: 0.0 → 1.0.
    select_anim: Cell<f64>,
    /// Whether reduced-motion is active (system setting or app preference).
    reduce_motion: Cell<bool>,
    animations_enabled: Cell<bool>,
    /// Active tick-callback ID for the open/close animation.
    open_tick: RefCell<Option<gtk::TickCallbackId>>,
    /// Active tick-callback ID for the selection animation.
    select_tick: RefCell<Option<gtk::TickCallbackId>>,
    /// Whether the pointer button is currently held (hold mode).
    pointer_held: Cell<bool>,
    /// Current dark-mode state for palette selection.
    is_dark: Cell<bool>,
    /// User-selected accent used for the active wedge and focus ring.
    accent: Cell<(f64, f64, f64)>,
    on_action_activate: RefCell<Option<ActionActivateCallback>>,
    /// Cancellation callback.
    on_cancel: RefCell<Option<Box<dyn Fn() + 'static>>>,
    /// Whether keyboard focus ring should render.
    focus_visible: Cell<bool>,
    wheel_size: Cell<i32>,
}

// ── Public API ──────────────────────────────────────────────────────

/// Radial action wheel widget.
///
/// An overlay combines Cairo geometry with real GTK buttons so icon, text,
/// focus, screen-reader, text-scaling, and RTL behavior remain native.
pub struct RadialWheel {
    inner: Rc<WheelInner>,
}

impl RadialWheel {
    /// Create a new radial wheel. The widget starts closed and empty.
    pub fn new() -> Self {
        register_icon_resources();

        let w = DEFAULT_WHEEL_SIZE;
        let h = DEFAULT_WHEEL_SIZE + WHEEL_EXTRA_HEIGHT as i32;

        let area = gtk::DrawingArea::new();
        area.set_can_focus(true);
        area.set_focusable(true);
        area.set_content_width(w);
        area.set_content_height(h);
        // Renderer, button layer, and pointer controllers (on `root`) share
        // the root origin; geometry derives only from the configured size.
        area.set_halign(gtk::Align::Start);
        area.set_valign(gtk::Align::Start);
        area.update_property(&[gtk::accessible::Property::Label("Action wheel")]);

        let content = gtk::Fixed::new();
        content.set_halign(gtk::Align::Start);
        content.set_valign(gtk::Align::Start);
        content.set_size_request(w, h);
        content.set_opacity(0.0);

        // Hub: the selected short label (like a format pill) with the file
        // size underneath when it fits inside the cancel zone.
        let hub_label = gtk::Label::builder()
            .css_classes(["wheel-hub-label"])
            .halign(gtk::Align::Center)
            .justify(gtk::Justification::Center)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .single_line_mode(true)
            .build();
        let hub_size = gtk::Label::builder()
            .css_classes(["wheel-hub-size"])
            .halign(gtk::Align::Center)
            .justify(gtk::Justification::Center)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .single_line_mode(true)
            .visible(false)
            .build();
        let hub = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(0)
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .css_classes(["wheel-hub"])
            .build();
        hub.append(&hub_label);
        hub.append(&hub_size);
        hub.set_can_target(false);
        content.put(&hub, 0.0, 0.0);

        // Small caption under the wheel naming what release/drop will do.
        let action_caption = gtk::Label::builder()
            .css_classes(["wheel-action-caption"])
            .halign(gtk::Align::Center)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .single_line_mode(true)
            .build();
        action_caption.set_can_target(false);
        content.put(&action_caption, 0.0, 0.0);

        let selection_badge = gtk::Label::builder()
            .css_classes(["wheel-selection-badge"])
            .ellipsize(gtk::pango::EllipsizeMode::Middle)
            .single_line_mode(true)
            .halign(gtk::Align::Center)
            .visible(false)
            .build();
        selection_badge.set_can_target(false);
        content.put(&selection_badge, 0.0, 0.0);

        // Modifier hints above the wheel: one compact row of
        // "Shift Convert · Ctrl Tools · Alt Actions" pills.
        let category_chip_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(4)
            .halign(gtk::Align::Center)
            .css_classes(["wheel-category-chips"])
            .build();
        let chip_data = [("Shift", "Convert"), ("Ctrl", "Tools"), ("Alt", "Actions")];
        let mut category_chips = Vec::new();
        for (key, desc_text) in chip_data {
            let unit = gtk::Box::builder()
                .orientation(gtk::Orientation::Horizontal)
                .spacing(5)
                .valign(gtk::Align::Center)
                .css_classes(["wheel-category-unit"])
                .build();
            let keycap = gtk::Label::builder()
                .label(key)
                .css_classes(["wheel-keycap"])
                .valign(gtk::Align::Center)
                .build();
            let desc = gtk::Label::builder()
                .label(desc_text)
                .css_classes(["wheel-keycap-desc"])
                .valign(gtk::Align::Center)
                .build();
            unit.append(&keycap);
            unit.append(&desc);
            unit.update_property(&[gtk::accessible::Property::Label(&format!(
                "Hold {key} for {desc_text}"
            ))]);
            category_chip_box.append(&unit);
            category_chips.push(CategoryChipWidgets { unit, keycap, desc });
        }
        category_chip_box.set_can_target(false);
        content.put(&category_chip_box, 0.0, 0.0);

        let root = gtk::Overlay::new();
        root.set_child(Some(&area));
        root.add_overlay(&content);
        root.set_halign(gtk::Align::Center);
        root.set_valign(gtk::Align::Center);
        root.set_size_request(w, h);

        let inner = Rc::new(WheelInner {
            root,
            area: area.clone(),
            content,
            entry_buttons: RefCell::new(Vec::new()),
            hub,
            hub_label,
            hub_size,
            action_caption,
            selection_badge,
            category_chip_box,
            category_chips,
            entries: RefCell::new(Vec::new()),
            overflow_entries: RefCell::new(Vec::new()),
            state: Cell::new(WheelState::Closed),
            category: Cell::new(WheelCategory::ProcessingTools),
            mode: Cell::new(WheelMode::Toggle),
            selected: Cell::new(None),
            anim_progress: Cell::new(0.0),
            select_anim: Cell::new(1.0),
            reduce_motion: Cell::new(false),
            animations_enabled: Cell::new(true),
            open_tick: RefCell::new(None),
            select_tick: RefCell::new(None),
            pointer_held: Cell::new(false),
            is_dark: Cell::new(false),
            accent: Cell::new((0.192, 0.341, 0.835)), // #3157D5
            focus_visible: Cell::new(false),
            on_action_activate: RefCell::new(None),
            on_cancel: RefCell::new(None),
            wheel_size: Cell::new(DEFAULT_WHEEL_SIZE),
        });
        update_hub(&inner);

        if let Some(settings) = gtk::Settings::default() {
            inner
                .reduce_motion
                .set(!settings.is_gtk_enable_animations());
            let weak = Rc::downgrade(&inner);
            settings.connect_gtk_enable_animations_notify(move |settings| {
                if let Some(inner) = weak.upgrade() {
                    inner.reduce_motion.set(
                        !settings.is_gtk_enable_animations() || !inner.animations_enabled.get(),
                    );
                }
            });
            // Petal labels are measured, so re-fit them whenever the font
            // family/size or text scaling (DPI) changes.
            let weak = Rc::downgrade(&inner);
            settings.connect_gtk_font_name_notify(move |_| {
                if let Some(inner) = weak.upgrade() {
                    rebuild_entry_widgets(&inner);
                }
            });
            let weak = Rc::downgrade(&inner);
            settings.connect_gtk_xft_dpi_notify(move |_| {
                if let Some(inner) = weak.upgrade() {
                    rebuild_entry_widgets(&inner);
                }
            });
        }
        {
            // Re-measure once styled in a real window (theme CSS applied).
            let weak = Rc::downgrade(&inner);
            inner.root.connect_map(move |_| {
                if let Some(inner) = weak.upgrade() {
                    rebuild_entry_widgets(&inner);
                }
            });
        }

        {
            let mgr = adw::StyleManager::default();
            inner.is_dark.set(mgr.is_dark());
            let weak = Rc::downgrade(&inner);
            mgr.connect_dark_notify(move |mgr| {
                if let Some(inner) = weak.upgrade() {
                    inner.is_dark.set(mgr.is_dark());
                    inner.area.queue_draw();
                }
            });
        }

        {
            let weak = Rc::downgrade(&inner);
            area.set_draw_func(move |_area, cr, width, height| {
                if let Some(inner) = weak.upgrade() {
                    draw_wheel(&inner, cr, width as f64, height as f64);
                }
            });
        }

        {
            let motion = gtk::EventControllerMotion::new();
            let weak = Rc::downgrade(&inner);
            motion.connect_motion(move |_ctrl, x, y| {
                let Some(inner) = weak.upgrade() else {
                    return;
                };
                if !is_interactable(&inner) {
                    return;
                }
                let (cx, cy) = widget_center(&inner);
                let (outer, dead) = effective_radii(&inner);
                let count = inner.entries.borrow().len();
                match hit_test((x - cx, y - cy), outer, dead, count) {
                    HitZone::Wedge(idx) => set_selected(&inner, Some(idx)),
                    HitZone::Center | HitZone::Outside => set_selected(&inner, None),
                }
            });
            // The `content` Fixed overlays `area` and wins picking, so pointer
            // controllers live on the shared Overlay parent to see every event.
            inner.root.add_controller(motion);
        }

        {
            let click = gtk::GestureClick::new();
            click.set_button(1);
            let weak = Rc::downgrade(&inner);
            click.connect_released(move |_gesture, _n, x, y| {
                let Some(inner) = weak.upgrade() else {
                    return;
                };
                if !is_interactable(&inner) {
                    return;
                }
                let (cx, cy) = widget_center(&inner);
                let (outer, dead) = effective_radii(&inner);
                let count = inner.entries.borrow().len();
                match hit_test((x - cx, y - cy), outer, dead, count) {
                    HitZone::Wedge(idx) => commit_selection(&inner, Some(idx)),
                    HitZone::Center | HitZone::Outside => cancel_wheel(&inner),
                }
            });
            inner.root.add_controller(click);
        }

        {
            let key_ctrl = gtk::EventControllerKey::new();
            let weak = Rc::downgrade(&inner);
            key_ctrl.connect_key_pressed(move |_ctrl, keyval, _code, _mods| {
                let Some(inner) = weak.upgrade() else {
                    return glib::Propagation::Proceed;
                };
                if !is_interactable(&inner) {
                    return glib::Propagation::Proceed;
                }
                let count = inner.entries.borrow().len();
                if count == 0 {
                    return glib::Propagation::Proceed;
                }
                if let Some(digit) = keyval.to_unicode().and_then(|c| c.to_digit(10)) {
                    let idx = if digit == 0 { 9 } else { digit as usize - 1 };
                    if idx < count {
                        set_selected(&inner, Some(idx));
                        commit_selection(&inner, Some(idx));
                        return glib::Propagation::Stop;
                    }
                }
                let rtl = inner.area.direction() == gtk::TextDirection::Rtl;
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
                    v if v == gdk::Key::Down
                        || (v == gdk::Key::Right && !rtl)
                        || (v == gdk::Key::Left && rtl) =>
                    {
                        let next = inner.selected.get().map_or(0, |i| (i + 1) % count);
                        set_selected(&inner, Some(next));
                        glib::Propagation::Stop
                    }
                    v if v == gdk::Key::Up
                        || (v == gdk::Key::Left && !rtl)
                        || (v == gdk::Key::Right && rtl) =>
                    {
                        let previous = match inner.selected.get() {
                            None | Some(0) => count - 1,
                            Some(i) => i - 1,
                        };
                        set_selected(&inner, Some(previous));
                        glib::Propagation::Stop
                    }
                    _ => glib::Propagation::Proceed,
                }
            });
            area.add_controller(key_ctrl);
        }

        {
            let focus = gtk::EventControllerFocus::new();
            let weak = Rc::downgrade(&inner);
            focus.connect_enter(move |_| {
                if let Some(inner) = weak.upgrade() {
                    inner.focus_visible.set(true);
                    inner.area.queue_draw();
                }
            });
            let weak = Rc::downgrade(&inner);
            focus.connect_leave(move |_| {
                if let Some(inner) = weak.upgrade() {
                    inner.focus_visible.set(false);
                    inner.area.queue_draw();
                }
            });
            area.add_controller(focus);
        }

        Self { inner }
    }

    /// Return the composite wheel widget.
    pub fn widget(&self) -> &gtk::Overlay {
        &self.inner.root
    }

    /// Open the wheel in the given interaction mode.
    pub fn open(&self, mode: WheelMode) {
        self.inner.mode.set(mode);
        let state = self.inner.state.get();
        if matches!(state, WheelState::Open | WheelState::Opening) {
            return;
        }
        if self.inner.selected.get().is_none() && !self.inner.entries.borrow().is_empty() {
            set_selected(&self.inner, Some(0));
        }
        self.inner.state.set(WheelState::Opening);
        start_open_animation(&self.inner, true);
    }

    /// Close the wheel without emitting any action.
    pub fn close(&self) {
        cancel_wheel(&self.inner);
    }

    /// Set category and contextual wheel items. The first item is the
    /// file-kind-specific quick action selected by default.
    pub fn set_wheel_items(&self, category: WheelCategory, items: Vec<WheelItem>) {
        if self.inner.state.get() == WheelState::Open {
            crate::sound::play_wheel_switch_sound();
        }
        self.inner.category.set(category);
        install_entries(
            &self.inner,
            items
                .into_iter()
                .filter(|item| match item.action {
                    WheelAction::FileAction(FileManagementAction::Share) => {
                        crate::file_actions::share_available()
                    }
                    WheelAction::FileAction(FileManagementAction::Terminal) => {
                        crate::file_actions::terminal_available()
                    }
                    _ => true,
                })
                .map(WheelEntry::Item)
                .collect(),
        );
    }

    /// Apply persisted size, opacity, animation, and accent preferences.
    pub fn set_visual_options(
        &self,
        size: u32,
        opacity: f64,
        animations_enabled: bool,
        accent: &HexColor,
    ) {
        let size = size.clamp(MIN_DIAMETER as u32, MAX_DIAMETER as u32) as i32;
        self.inner.wheel_size.set(size);
        self.inner.animations_enabled.set(animations_enabled);
        self.inner.accent.set((
            f64::from(accent.r) / 255.0,
            f64::from(accent.g) / 255.0,
            f64::from(accent.b) / 255.0,
        ));
        let system_reduced =
            gtk::Settings::default().is_some_and(|settings| !settings.is_gtk_enable_animations());
        self.inner
            .reduce_motion
            .set(system_reduced || !animations_enabled);
        let w = size;
        let h = size + WHEEL_EXTRA_HEIGHT as i32;
        self.inner.root.set_size_request(w, h);
        self.inner.area.set_content_width(w);
        self.inner.area.set_content_height(h);
        self.inner.content.set_size_request(w, h);
        self.inner.root.set_opacity(opacity.clamp(0.65, 1.0));
        rebuild_entry_widgets(&self.inner);
        self.inner.area.queue_draw();
    }

    /// Show concise selection context near the wheel without exposing full paths.
    pub fn set_selection_context(
        &self,
        file_name: Option<&str>,
        count: usize,
        file_size: Option<&str>,
    ) {
        let text = match (file_name, count) {
            (_, 0) => String::new(),
            (Some(name), 1) => name.to_owned(),
            (Some(name), n) => format!("{name}  +{}", n - 1),
            (None, n) => format!("{n} files"),
        };
        // Visibility of both labels is decided by measured layout.
        self.inner.selection_badge.set_label(&text);
        self.inner.hub_size.set_label(file_size.unwrap_or_default());
        position_static_widgets(&self.inner);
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
        if !is_interactable(&self.inner) {
            return None;
        }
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

pub(crate) fn register_icon_resources() {
    static REGISTER: Once = Once::new();
    REGISTER.call_once(|| {
        let bytes = glib::Bytes::from_static(include_bytes!(concat!(
            env!("OUT_DIR"),
            "/entropy.gresource"
        )));
        let resource = gio::Resource::from_data(&bytes).expect("valid Entropy icon resource");
        gio::resources_register(&resource);
        if let Some(display) = gdk::Display::default() {
            let theme = gtk::IconTheme::for_display(&display);
            theme.add_resource_path("/io/entropy/Entropy/icons");
            theme.add_resource_path("/io/entropy/Entropy/icons/scalable/actions");
            theme.add_resource_path("/io/entropy/Entropy/icons/scalable/apps");
        }
    });
}

fn format_icon_name(format: ConvertFormat) -> &'static str {
    match format {
        ConvertFormat::WebP => "entropy-format-webp-symbolic",
        ConvertFormat::Png => "entropy-format-png-symbolic",
        ConvertFormat::Jpeg => "entropy-format-jpeg-symbolic",
        ConvertFormat::Heic => "entropy-format-heic-symbolic",
        ConvertFormat::Avif => "entropy-format-avif-symbolic",
        ConvertFormat::Tiff => "entropy-format-tiff-symbolic",
        ConvertFormat::Bmp => "entropy-format-bmp-symbolic",
        ConvertFormat::Pdf => "entropy-format-pdf-symbolic",
        ConvertFormat::Mp4 => "entropy-format-mp4-symbolic",
        ConvertFormat::Mov => "entropy-format-mov-symbolic",
        ConvertFormat::Mkv => "entropy-format-mkv-symbolic",
        ConvertFormat::Webm => "entropy-format-webm-symbolic",
        ConvertFormat::Avi => "entropy-format-avi-symbolic",
        ConvertFormat::Wmv => "entropy-format-wmv-symbolic",
        ConvertFormat::Gif => "entropy-format-gif-symbolic",
        ConvertFormat::Mp3 => "entropy-format-mp3-symbolic",
        ConvertFormat::Flac => "entropy-format-flac-symbolic",
        ConvertFormat::Wav => "entropy-format-wav-symbolic",
        ConvertFormat::Ogg => "entropy-format-ogg-symbolic",
        ConvertFormat::Opus => "entropy-format-opus-symbolic",
        ConvertFormat::Aac => "entropy-format-m4a-symbolic",
        ConvertFormat::Aiff => "entropy-format-aiff-symbolic",
        ConvertFormat::Wma => "entropy-format-wma-symbolic",
        ConvertFormat::Docx => "entropy-format-docx-symbolic",
        ConvertFormat::Pages => "entropy-format-pages-symbolic",
        ConvertFormat::Pptx => "entropy-format-pptx-symbolic",
        ConvertFormat::Xlsx => "entropy-format-xlsx-symbolic",
        ConvertFormat::Epub => "entropy-format-epub-symbolic",
        ConvertFormat::Txt => "entropy-format-txt-symbolic",
        ConvertFormat::Md => "entropy-format-md-symbolic",
        ConvertFormat::Html => "entropy-format-html-symbolic",
        ConvertFormat::Ods => "entropy-format-ods-symbolic",
        ConvertFormat::Csv => "entropy-format-csv-symbolic",
        ConvertFormat::Tsv => "entropy-format-tsv-symbolic",
        ConvertFormat::Srt => "entropy-format-srt-symbolic",
        ConvertFormat::Vtt => "entropy-format-vtt-symbolic",
        ConvertFormat::Zip => "entropy-format-zip-symbolic",
        ConvertFormat::Tar => "entropy-format-tar-symbolic",
        ConvertFormat::TarGz => "entropy-format-targz-symbolic",
    }
}

fn operation_icon_name(operation: OperationId) -> &'static str {
    match operation {
        OperationId::Convert | OperationId::ChangeBitrate => "entropy-convert-symbolic",
        OperationId::Compress => "entropy-compress-symbolic",
        OperationId::Resize => "entropy-resize-symbolic",
        OperationId::Crop => "entropy-crop-symbolic",
        OperationId::Rotate => "entropy-rotate-symbolic",
        OperationId::RemoveMetadata => "entropy-metadata-symbolic",
        OperationId::RemoveAudio => "entropy-mute-symbolic",
        OperationId::Trim | OperationId::Split | OperationId::ExtractPages => {
            "entropy-trim-symbolic"
        }
        OperationId::ExtractAudio => "entropy-format-mp3-symbolic",
        OperationId::ExtractFrames => "entropy-format-png-symbolic",
        OperationId::Inspect => "entropy-inspect-symbolic",
        OperationId::Merge | OperationId::OrganizePdf => "entropy-pdf-symbolic",
        OperationId::CreateArchive | OperationId::ExtractArchive => "entropy-archive-symbolic",
        OperationId::Rename => "entropy-rename-symbolic",
        OperationId::FindDuplicates => "entropy-search-symbolic",
    }
}

fn file_action_icon_name(action: FileManagementAction) -> &'static str {
    match action {
        FileManagementAction::Share => "entropy-share-symbolic",
        FileManagementAction::Float => "entropy-shelf-symbolic",
        FileManagementAction::Terminal => "entropy-terminal-symbolic",
        FileManagementAction::Copy => "entropy-copy-symbolic",
        FileManagementAction::Move => "entropy-move-symbolic",
        FileManagementAction::Duplicate => "entropy-duplicate-symbolic",
        FileManagementAction::CopyPath => "entropy-path-symbolic",
        FileManagementAction::Inspect => "entropy-inspect-symbolic",
        FileManagementAction::FindDuplicates => "entropy-search-symbolic",
        FileManagementAction::Rename => "entropy-rename-symbolic",
    }
}

fn install_entries(inner: &Rc<WheelInner>, all_entries: Vec<WheelEntry>) {
    let mut displayed = all_entries.clone();
    if displayed.len() > MAX_WEDGES {
        displayed.truncate(MAX_WEDGES - 1);
        displayed.push(WheelEntry::MoreActions);
        *inner.overflow_entries.borrow_mut() = all_entries;
    } else {
        inner.overflow_entries.borrow_mut().clear();
    }
    *inner.entries.borrow_mut() = displayed;
    inner
        .selected
        .set((!inner.entries.borrow().is_empty()).then_some(0));
    rebuild_entry_widgets(inner);
    update_hub(inner);
    inner.area.queue_draw();
}

/// Natural (allocated-by-`GtkFixed`) size of a widget in logical pixels.
fn natural_size(widget: &impl IsA<gtk::Widget>) -> (f64, f64) {
    let (_, width, _, _) = widget.measure(gtk::Orientation::Horizontal, -1);
    let (_, height, _, _) = widget.measure(gtk::Orientation::Vertical, width);
    (f64::from(width), f64::from(height))
}

/// Shrink `label` (ellipsizing) until `widget`'s measured natural size
/// satisfies `fits`, keeping at least `min_chars` characters. Returns the
/// final size and whether it fits.
///
/// `GtkFixed` allocates children at their *minimum* size, and an ellipsizing
/// label's minimum is just "…". The fitted label's natural width is therefore
/// pinned as its minimum so the allocation shows the measured text.
fn fit_label(
    widget: &impl IsA<gtk::Widget>,
    label: &gtk::Label,
    min_chars: i32,
    fits: impl Fn(f64, f64) -> bool,
) -> ((f64, f64), bool) {
    label.set_size_request(-1, -1);
    label.set_max_width_chars(-1);
    let mut chars = label.text().chars().count() as i32;
    let result = loop {
        let size = natural_size(widget);
        if fits(size.0, size.1) {
            break (size, true);
        }
        if chars <= min_chars.max(1) {
            break (size, false);
        }
        chars -= 1;
        label.set_max_width_chars(chars);
    };
    let (_, label_width, _, _) = label.measure(gtk::Orientation::Horizontal, -1);
    label.set_size_request(label_width, -1);
    result
}

/// Whether a `w`×`h` label box centred at `(px, py)` (relative to the wheel
/// centre) lies inside one petal: between `r_in` and `r_out`, and at least
/// half a petal gap plus margin away from both petal edges. Centered icon and
/// text content leaves the box corners empty, so corners are rounded by a
/// third of the shorter side before testing.
#[allow(clippy::too_many_arguments)]
fn box_fits_petal(
    (px, py): (f64, f64),
    w: f64,
    h: f64,
    mid_angle: f64,
    half_angle: f64,
    r_in: f64,
    r_out: f64,
    count: usize,
) -> bool {
    const STEPS: i32 = 8;
    let side_clearance = PETAL_GAP_PX / 2.0 + LABEL_MARGIN_PX;
    let (l, t) = (px - w / 2.0, py - h / 2.0);
    let point_ok = |x: f64, y: f64| {
        let r = x.hypot(y);
        if r < r_in + LABEL_MARGIN_PX || r > r_out - LABEL_MARGIN_PX {
            return false;
        }
        if count < 2 {
            return true;
        }
        let d =
            (y.atan2(x) - mid_angle + std::f64::consts::PI).rem_euclid(TAU) - std::f64::consts::PI;
        let slack = half_angle - d.abs();
        slack >= 0.0 && (slack >= FRAC_PI_2 || r * slack.sin() >= side_clearance)
    };
    let corner = w.min(h) / 3.0;
    let (hw, hh) = (w / 2.0 - corner, h / 2.0 - corner);
    let straight_edges_ok = (0..=STEPS).all(|i| {
        let f = f64::from(i) / f64::from(STEPS) * 2.0 - 1.0;
        point_ok(px + hw * f, t)
            && point_ok(px + hw * f, t + h)
            && point_ok(l, py + hh * f)
            && point_ok(l + w, py + hh * f)
    });
    straight_edges_ok
        && (0..4).all(|quadrant| {
            let (sx, sy) = [(1.0, 1.0), (-1.0, 1.0), (-1.0, -1.0), (1.0, -1.0)][quadrant];
            (0..=STEPS).all(|i| {
                let a = f64::from(i) / f64::from(STEPS) * FRAC_PI_2;
                point_ok(
                    px + sx * (hw + corner * a.cos()),
                    py + sy * (hh + corner * a.sin()),
                )
            })
        })
}

fn position_static_widgets(inner: &WheelInner) {
    let size = f64::from(inner.wheel_size.get());
    let height = size + WHEEL_EXTRA_HEIGHT;
    let (cx, cy) = widget_center(inner);
    let (outer, dead) = effective_radii(inner);
    let ring_top = cy - outer - SELECTED_EXPAND_PX - 6.0;
    let ring_bottom = cy + outer + SELECTED_EXPAND_PX + 6.0;
    let side_width = size - 12.0;

    // Modifier hints: every hint shows its word when the row fits; otherwise
    // inactive hints collapse to their key so the row never exceeds the wheel.
    for chip in &inner.category_chips {
        chip.desc.set_visible(true);
    }
    let (mut cw, mut ch) = natural_size(&inner.category_chip_box);
    if cw > side_width {
        for chip in &inner.category_chips {
            chip.desc.set_visible(chip.unit.has_css_class("active"));
        }
        (cw, ch) = natural_size(&inner.category_chip_box);
    }
    inner.content.move_(
        &inner.category_chip_box,
        (cx - cw / 2.0).max(0.0),
        (ring_top - ch - 6.0).max(2.0),
    );

    // Hub content stays inside the cancel circle.
    let text_radius = (dead - 3.0).max(8.0);
    let in_hub = |w: f64, h: f64| {
        let half_h = h / 2.0;
        half_h <= text_radius && w / 2.0 <= (text_radius * text_radius - half_h * half_h).sqrt()
    };
    inner.hub_size.set_visible(false);
    inner.hub_label.remove_css_class("compact");
    let full = inner.hub_label.text().chars().count() as i32;
    if !fit_label(&inner.hub, &inner.hub_label, full, in_hub).1 {
        inner.hub_label.add_css_class("compact");
        fit_label(&inner.hub, &inner.hub_label, 1, in_hub);
    }
    if !inner.hub_size.text().is_empty() {
        inner.hub_size.set_visible(true);
        let (w, h) = natural_size(&inner.hub);
        if !in_hub(w, h) {
            inner.hub_size.set_visible(false);
        }
    }
    let (hw, hh) = natural_size(&inner.hub);
    inner
        .content
        .move_(&inner.hub, cx - hw / 2.0, cy - hh / 2.0);

    // Caption, then the file-context badge, below the wheel.
    let fits_width = |w: f64, _h: f64| w <= side_width;
    let ((aw, ah), _) = fit_label(&inner.action_caption, &inner.action_caption, 1, fits_width);
    inner
        .content
        .move_(&inner.action_caption, cx - aw / 2.0, ring_bottom);
    let badge_wanted = !inner.selection_badge.text().is_empty();
    inner.selection_badge.set_visible(badge_wanted);
    if badge_wanted {
        let ((bw, bh), _) = fit_label(
            &inner.selection_badge,
            &inner.selection_badge,
            1,
            fits_width,
        );
        let by = ring_bottom + ah + 4.0;
        inner.selection_badge.set_visible(by + bh <= height);
        inner
            .content
            .move_(&inner.selection_badge, cx - bw / 2.0, by);
    }
}

/// Presentation variants tried from richest to most compact until the
/// measured button fits inside its petal.
#[derive(Clone, Copy)]
struct PetalVariant {
    icon_px: Option<i32>,
    /// Label lines; 0 hides the label (icon only, name in tooltip/caption).
    lines: i32,
    compact: bool,
    min_chars: i32,
}

const FORMAT_VARIANTS: [PetalVariant; 4] = [
    PetalVariant {
        icon_px: Some(20),
        lines: 1,
        compact: false,
        min_chars: 3,
    },
    PetalVariant {
        icon_px: Some(16),
        lines: 1,
        compact: true,
        min_chars: 3,
    },
    PetalVariant {
        icon_px: None,
        lines: 1,
        compact: false,
        min_chars: 3,
    },
    PetalVariant {
        icon_px: None,
        lines: 1,
        compact: true,
        min_chars: 1,
    },
];

const ICON_VARIANTS: [PetalVariant; 5] = [
    PetalVariant {
        icon_px: Some(20),
        lines: 2,
        compact: false,
        min_chars: 5,
    },
    PetalVariant {
        icon_px: Some(18),
        lines: 1,
        compact: false,
        min_chars: 5,
    },
    PetalVariant {
        icon_px: Some(16),
        lines: 1,
        compact: true,
        min_chars: 4,
    },
    PetalVariant {
        icon_px: Some(14),
        lines: 2,
        compact: true,
        min_chars: 4,
    },
    PetalVariant {
        icon_px: Some(16),
        lines: 0,
        compact: true,
        min_chars: 0,
    },
];

fn apply_variant(button: &gtk::Button, image: &gtk::Image, label: &gtk::Label, v: PetalVariant) {
    image.set_visible(v.icon_px.is_some());
    if let Some(px) = v.icon_px {
        image.set_pixel_size(px);
    }
    label.set_visible(v.lines > 0);
    label.set_wrap(v.lines > 1);
    label.set_lines(v.lines.max(1));
    label.set_max_width_chars(-1);
    if v.compact {
        button.add_css_class("compact");
    } else {
        button.remove_css_class("compact");
    }
}

fn rebuild_entry_widgets(inner: &Rc<WheelInner>) {
    for button in inner.entry_buttons.borrow_mut().drain(..) {
        inner.content.remove(&button);
    }

    let entries = inner.entries.borrow();
    let count = entries.len();
    let (cx, cy) = widget_center(inner);
    let (outer, dead) = effective_radii(inner);
    let r_in = dead + PETAL_GAP_PX;
    let label_radius = (outer + r_in) / 2.0;
    let wedge_angle = TAU / count.max(1) as f64;
    let mut buttons = Vec::with_capacity(count);

    for (index, entry) in entries.iter().enumerate() {
        let image = gtk::Image::from_icon_name(entry.icon_name());
        let label = gtk::Label::builder()
            .label(entry.label())
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .wrap_mode(gtk::pango::WrapMode::Word)
            .justify(gtk::Justification::Center)
            .css_classes(["wheel-wedge-label"])
            .build();
        let content = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(2)
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .build();
        content.append(&image);
        content.append(&label);
        let button = gtk::Button::builder()
            .child(&content)
            .css_classes(["flat", "wheel-wedge-content"])
            .tooltip_text(entry.accessible_description())
            // Pointer hover/click resolve through polar `hit_test` on the
            // root; buttons stay focusable and keyboard/AT activatable.
            .can_target(false)
            .build();
        if entry.is_format() {
            button.add_css_class("format");
        }
        if matches!(entry.action(), Some(WheelAction::FileAction(_))) {
            button.add_css_class("file-action");
        }
        button.update_property(&[
            gtk::accessible::Property::Label(entry.label()),
            gtk::accessible::Property::Description(&entry.accessible_description()),
        ]);
        if inner.selected.get() == Some(index) {
            button.add_css_class("selected");
        }

        let weak = Rc::downgrade(inner);
        button.connect_clicked(move |_| {
            if let Some(inner) = weak.upgrade() {
                commit_selection(&inner, Some(index));
            }
        });

        let mid_angle = -FRAC_PI_2 + (index as f64 + 0.5) * wedge_angle;
        // Axis-aligned label boxes fit diagonal petals best slightly off the
        // radial midpoint, so search radii outward from the midpoint.
        let place = |w: f64, h: f64| -> Option<(f64, f64)> {
            (0..40).find_map(|step| {
                let offset = f64::from((step + 1) / 2) * if step % 2 == 0 { 2.0 } else { -2.0 };
                let radius = label_radius + offset;
                let center = (radius * mid_angle.cos(), radius * mid_angle.sin());
                box_fits_petal(
                    center,
                    w,
                    h,
                    mid_angle,
                    wedge_angle / 2.0,
                    r_in,
                    outer,
                    count,
                )
                .then_some(center)
            })
        };
        let fits = |w: f64, h: f64| place(w, h).is_some();
        // Measure inside the styled tree so theme CSS and fonts apply.
        inner.content.put(&button, 0.0, 0.0);
        let variants: &[PetalVariant] = if entry.is_format() {
            &FORMAT_VARIANTS
        } else {
            &ICON_VARIANTS
        };
        // Prefer any variant that shows the full name; ellipsize only when
        // no variant fits untruncated.
        let full_chars = entry.label().chars().count() as i32;
        // Narrowing a wrapped label breaks it at spaces rather than cutting
        // text, as long as every word still fits on its own line.
        let words: Vec<i32> = entry
            .label()
            .split_whitespace()
            .map(|w| w.chars().count() as i32)
            .collect();
        let longest_word = words.iter().copied().max().unwrap_or(full_chars);
        let mut size = (0.0, 0.0);
        'fit: for truncate in [false, true] {
            for &variant in variants {
                apply_variant(&button, &image, &label, variant);
                let (measured, ok) = if variant.lines > 0 {
                    let min_chars = if truncate {
                        variant.min_chars
                    } else if variant.lines as usize >= words.len() {
                        // `max-width-chars` counts average glyphs; leave
                        // headroom so wide letters are not ellipsized.
                        (longest_word + 2).min(full_chars)
                    } else {
                        full_chars
                    };
                    fit_label(&button, &label, min_chars, fits)
                } else if truncate {
                    let measured = natural_size(&button);
                    (measured, fits(measured.0, measured.1))
                } else {
                    continue;
                };
                size = measured;
                if ok {
                    break 'fit;
                }
            }
        }
        let center = place(size.0, size.1).unwrap_or((
            label_radius * mid_angle.cos(),
            label_radius * mid_angle.sin(),
        ));
        inner.content.move_(
            &button,
            cx + center.0 - size.0 / 2.0,
            cy + center.1 - size.1 / 2.0,
        );
        buttons.push(button);
    }
    drop(entries);
    *inner.entry_buttons.borrow_mut() = buttons;
    update_hub(inner);
}

fn update_hub(inner: &WheelInner) {
    let category = inner.category.get();
    let active_chip = match category {
        WheelCategory::Conversion => 0,
        WheelCategory::ProcessingTools => 1,
        WheelCategory::FileActions => 2,
    };
    for (index, chip) in inner.category_chips.iter().enumerate() {
        let active = index == active_chip;
        for widget in [
            chip.unit.upcast_ref::<gtk::Widget>(),
            chip.keycap.upcast_ref(),
            chip.desc.upcast_ref(),
        ] {
            if active {
                widget.add_css_class("active");
            } else {
                widget.remove_css_class("active");
            }
        }
        chip.unit
            .update_state(&[gtk::accessible::State::Selected(Some(active))]);
    }

    let selected = inner
        .selected
        .get()
        .and_then(|idx| inner.entries.borrow().get(idx).cloned());
    let (hub_text, caption) = match &selected {
        Some(entry) => (entry.label().to_owned(), entry.caption()),
        None => (
            match category {
                WheelCategory::Conversion => "Convert",
                WheelCategory::ProcessingTools => "Tools",
                WheelCategory::FileActions => "Actions",
            }
            .to_owned(),
            "Release in the center to cancel".to_owned(),
        ),
    };
    inner.hub_label.set_label(&hub_text);
    inner.action_caption.set_label(&caption);
    position_static_widgets(inner);
}

// ── Internal helpers ────────────────────────────────────────────────

/// Whether the wheel is in a state that accepts user input.
fn is_interactable(inner: &WheelInner) -> bool {
    matches!(inner.state.get(), WheelState::Open | WheelState::Opening)
}

fn widget_center(inner: &WheelInner) -> (f64, f64) {
    wheel_center(inner.wheel_size.get())
}

fn effective_radii(inner: &WheelInner) -> (f64, f64) {
    wheel_radii(inner.wheel_size.get())
}

/// Wheel centre in root-widget logical coordinates for a configured size.
/// Derived from the size, never from a possibly stale allocation, so
/// placement right after a resize matches drawing and hit-testing.
fn wheel_center(size: i32) -> (f64, f64) {
    let size = f64::from(size);
    (size / 2.0, WHEEL_TOP_PADDING + size / 2.0)
}

/// Outer and dead-zone radii for a configured size.
fn wheel_radii(size: i32) -> (f64, f64) {
    let diameter = f64::from(size).clamp(MIN_DIAMETER, MAX_DIAMETER);
    let outer = (diameter * RING_DIAMETER_RATIO) / 2.0;
    (outer, outer * DEAD_ZONE_FRACTION)
}

fn set_selected(inner: &Rc<WheelInner>, idx: Option<usize>) {
    if inner.selected.get() == idx {
        return;
    }
    if idx.is_some() && inner.state.get() == WheelState::Open {
        crate::sound::play_wheel_switch_sound();
    }
    inner.selected.set(idx);
    inner.select_anim.set(0.0);
    if inner.reduce_motion.get() {
        inner.select_anim.set(1.0);
    } else {
        start_select_animation(inner);
    }
    let desc = match idx {
        Some(i) => inner
            .entries
            .borrow()
            .get(i)
            .map(|entry| entry.accessible_description())
            .unwrap_or_else(|| "Action wheel".to_owned()),
        None => "Action wheel".to_owned(),
    };
    inner
        .area
        .update_property(&[gtk::accessible::Property::Description(&desc)]);
    for (index, button) in inner.entry_buttons.borrow().iter().enumerate() {
        if idx == Some(index) {
            button.add_css_class("selected");
        } else {
            button.remove_css_class("selected");
        }
    }
    update_hub(inner);
    inner.area.queue_draw();
}

fn commit_selection(inner: &Rc<WheelInner>, idx: Option<usize>) {
    let action = idx.and_then(|i| {
        let entries = inner.entries.borrow();
        entries.get(i).and_then(WheelEntry::action)
    });
    if action == Some(WheelAction::More) {
        let overflow = std::mem::take(&mut *inner.overflow_entries.borrow_mut());
        let remaining = overflow
            .into_iter()
            .skip(MAX_WEDGES - 1)
            .collect::<Vec<_>>();
        *inner.entries.borrow_mut() = remaining;
        inner
            .selected
            .set((!inner.entries.borrow().is_empty()).then_some(0));
        rebuild_entry_widgets(inner);
        update_hub(inner);
        inner.area.queue_draw();
        return;
    }

    close_wheel_internal(inner);
    if let Some(action) = action
        && let Some(callback) = inner.on_action_activate.borrow().as_ref()
    {
        callback(action);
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
    update_hub(inner);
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
        let value = if opening { 1.0 } else { 0.0 };
        inner.anim_progress.set(value);
        inner.content.set_opacity(value);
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
        w.content.set_opacity(val);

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

/// Trace one rounded annular petal between radii `r0..r1` and angles
/// `start..end`, inset by a constant-width `gap` along both side edges.
#[allow(clippy::too_many_arguments)]
fn petal_path(
    cr: &gtk::cairo::Context,
    (cx, cy): (f64, f64),
    r0: f64,
    r1: f64,
    start: f64,
    end: f64,
    gap: f64,
    corner: f64,
) {
    let pt = |r: f64, a: f64| (cx + r * a.cos(), cy + r * a.sin());
    let toward = |from: (f64, f64), to: (f64, f64), d: f64| {
        let (dx, dy) = (to.0 - from.0, to.1 - from.1);
        let len = dx.hypot(dy).max(f64::EPSILON);
        (from.0 + dx / len * d, from.1 + dy / len * d)
    };
    let half_gap = gap / 2.0;
    let (a0o, a1o) = (start + half_gap / r1, end - half_gap / r1);
    let (a0i, a1i) = (start + half_gap / r0, end - half_gap / r0);
    let rc = corner
        .min((r1 - r0) / 2.5)
        .min((a1i - a0i).max(0.0) * r0 / 2.5)
        .max(0.0);
    let (p_os, p_oe, p_ie, p_is) = (pt(r1, a0o), pt(r1, a1o), pt(r0, a1i), pt(r0, a0i));

    cr.new_path();
    cr.arc(cx, cy, r1, a0o + rc / r1, a1o - rc / r1);
    let c = toward(p_oe, p_ie, rc);
    cr.curve_to(p_oe.0, p_oe.1, p_oe.0, p_oe.1, c.0, c.1);
    let c = toward(p_ie, p_oe, rc);
    cr.line_to(c.0, c.1);
    let c = pt(r0, a1i - rc / r0);
    cr.curve_to(p_ie.0, p_ie.1, p_ie.0, p_ie.1, c.0, c.1);
    cr.arc_negative(cx, cy, r0, a1i - rc / r0, a0i + rc / r0);
    let c = toward(p_is, p_os, rc);
    cr.curve_to(p_is.0, p_is.1, p_is.0, p_is.1, c.0, c.1);
    let c = toward(p_os, p_is, rc);
    cr.line_to(c.0, c.1);
    let c = pt(r1, a0o + rc / r1);
    cr.curve_to(p_os.0, p_os.1, p_os.0, p_os.1, c.0, c.1);
    cr.close_path();
}

fn draw_wheel(inner: &WheelInner, cr: &gtk::cairo::Context, _width: f64, _height: f64) {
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
    let accent = inner.accent.get();

    let (cx, cy) = widget_center(inner);
    let (full_outer, _) = effective_radii(inner);
    // Scale the outer radius by animation progress so the wheel
    // expands/contracts smoothly.
    let outer = full_outer * progress;
    let dead = outer * DEAD_ZONE_FRACTION;
    if outer - dead < 4.0 {
        return;
    }
    let gap = PETAL_GAP_PX * progress;
    let r_in = dead + gap;
    let selected = inner.selected.get();
    let sel_anim = inner.select_anim.get();
    let wedge_angle = TAU / count as f64;
    let edge = |cr: &gtk::cairo::Context| {
        let (r, g, b, a) = palette.edge;
        cr.set_source_rgba(r, g, b, a);
        cr.set_line_width(1.0);
        let _ = cr.stroke();
    };

    let _ = cr.save();

    // ── Soft backing disc ───────────────────────────────────────
    cr.new_path();
    cr.arc(cx, cy, outer + 6.0 * progress, 0.0, TAU);
    {
        let (r, g, b) = palette.ring;
        cr.set_source_rgba(r, g, b, 0.96);
    }
    let _ = cr.fill_preserve();
    edge(cr);

    // ── Separated rounded petals ────────────────────────────────
    let petal_fill = gtk::cairo::LinearGradient::new(0.0, cy - outer, 0.0, cy + outer);
    {
        let (r, g, b) = palette.petal_top;
        petal_fill.add_color_stop_rgb(0.0, r, g, b);
        let (r, g, b) = palette.petal_bottom;
        petal_fill.add_color_stop_rgb(1.0, r, g, b);
    }
    let corner = (outer - dead) * 0.16;
    for i in 0..count {
        let is_selected = selected == Some(i);
        let r_outer = outer
            + if is_selected {
                SELECTED_EXPAND_PX * sel_anim
            } else {
                0.0
            };
        let start = -FRAC_PI_2 + i as f64 * wedge_angle;
        let end = start + wedge_angle;
        if count == 1 {
            // One full ring: no side edges to separate.
            cr.new_path();
            cr.arc(cx, cy, r_outer, 0.0, TAU);
            cr.new_sub_path();
            cr.arc_negative(cx, cy, r_in, TAU, 0.0);
        } else {
            petal_path(cr, (cx, cy), r_in, r_outer, start, end, gap, corner);
        }

        if is_selected {
            let (r, g, b) = accent;
            cr.set_source_rgb(r, g, b);
            let _ = cr.fill_preserve();
            cr.set_source_rgba(0.0, 0.0, 0.0, 0.10);
            cr.set_line_width(1.0);
            let _ = cr.stroke();
        } else {
            let _ = cr.set_source(&petal_fill);
            let _ = cr.fill_preserve();
            edge(cr);
        }
    }

    // ── Center hub (cancel zone) ────────────────────────────────
    cr.new_path();
    cr.arc(cx, cy + 1.0, dead - 1.0, 0.0, TAU);
    cr.set_source_rgba(0.0, 0.0, 0.0, 0.06);
    let _ = cr.fill();
    cr.new_path();
    cr.arc(cx, cy, dead - 1.0, 0.0, TAU);
    {
        let (r, g, b) = palette.hub;
        cr.set_source_rgb(r, g, b);
    }
    let _ = cr.fill_preserve();
    edge(cr);

    // ── Focus ring ──────────────────────────────────────────────
    if inner.focus_visible.get() {
        cr.new_path();
        cr.arc(cx, cy, outer + 9.0, 0.0, TAU);
        let (r, g, b) = accent;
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

    #[test]
    fn configured_size_alone_defines_wheel_geometry() {
        for size in [240, 280, 320, 360, 440] {
            let (cx, cy) = wheel_center(size);
            let (outer, dead) = wheel_radii(size);
            assert_eq!(cx, f64::from(size) / 2.0);
            assert_eq!(cy, WHEEL_TOP_PADDING + f64::from(size) / 2.0);
            assert_eq!(outer, f64::from(size) * RING_DIAMETER_RATIO / 2.0);
            let zone_at = |x: f64, y: f64, count| hit_test((x - cx, y - cy), outer, dead, count);
            assert_eq!(zone_at(cx, cy, 4), HitZone::Center);
            assert_eq!(zone_at(cx, cy - (outer + dead) / 2.0, 4), HitZone::Wedge(0));
            assert_eq!(zone_at(cx, cy - (outer + dead) / 2.0, 0), HitZone::Outside);
            assert_eq!(zone_at(cx + outer.ceil() + 1.0, cy, 4), HitZone::Outside);
        }
    }

    #[test]
    fn non_finite_or_invalid_geometry_cannot_choose_an_action() {
        assert_eq!(hit_test((f64::NAN, 0.0), 100.0, 20.0, 4), HitZone::Outside);
        assert_eq!(
            hit_test((0.0, f64::INFINITY), 100.0, 20.0, 4),
            HitZone::Outside
        );
        assert_eq!(hit_test((50.0, 0.0), f64::NAN, 20.0, 4), HitZone::Outside);
        assert_eq!(hit_test((50.0, 0.0), 20.0, 100.0, 4), HitZone::Outside);
    }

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

    /// Real GTK + X11 regression: mounts the wheel, resizes it, and drives
    /// the pointer through XTest. Run on an isolated Xvfb only, e.g.
    /// `DISPLAY=:99 GDK_BACKEND=x11 GDK_SCALE=2 cargo test -p entropy-app
    /// wheel_gtk_pointer_matches_rendered_wedges -- --ignored --test-threads=1`.
    #[test]
    #[ignore = "needs an isolated X11 display (Xvfb) without a window manager"]
    fn wheel_gtk_pointer_matches_rendered_wedges() {
        use std::time::{Duration, Instant};
        use x11rb::connection::Connection;
        use x11rb::protocol::xproto::{self, ConnectionExt as _};
        use x11rb::protocol::xtest::ConnectionExt as _;

        const TITLE: &str = "entropy-wheel-geometry-test";
        gtk::init().expect("GTK init");
        let pump = |ms: u64| {
            let ctx = glib::MainContext::default();
            let end = Instant::now() + Duration::from_millis(ms);
            while Instant::now() < end {
                while ctx.iteration(false) {}
                std::thread::sleep(Duration::from_millis(5));
            }
        };

        let wheel = RadialWheel::new();
        let committed = Rc::new(RefCell::new(Vec::<WheelAction>::new()));
        {
            let committed = committed.clone();
            wheel.connect_action_activate(move |a| committed.borrow_mut().push(a));
        }
        let window = gtk::Window::builder()
            .title(TITLE)
            .decorated(false)
            .child(wheel.widget())
            .build();
        window.present();
        pump(300);

        let (conn, screen) = x11rb::connect(None).expect("X11 connection");
        let root_win = conn.setup().roots[screen].root;
        let net_wm_name = conn
            .intern_atom(false, b"_NET_WM_NAME")
            .unwrap()
            .reply()
            .unwrap()
            .atom;
        let toplevel = conn
            .query_tree(root_win)
            .unwrap()
            .reply()
            .unwrap()
            .children
            .into_iter()
            .find(|&w| {
                conn.get_property(false, w, net_wm_name, xproto::AtomEnum::ANY, 0, 64)
                    .ok()
                    .and_then(|c| c.reply().ok())
                    .is_some_and(|p| p.value == TITLE.as_bytes())
            })
            .expect("test toplevel on X root");
        let move_to = |x: f64, y: f64| {
            // Wheel coordinates are logical root-widget coordinates; X11 root
            // coordinates are physical pixels.
            let scale = f64::from(window.scale_factor());
            let origin = wheel
                .widget()
                .compute_point(&window, &gtk::graphene::Point::new(0.0, 0.0))
                .expect("wheel inside window");
            let (sx, sy) = window.surface_transform();
            let lx = f64::from(origin.x()) + sx + x;
            let ly = f64::from(origin.y()) + sy + y;
            let t = conn
                .translate_coordinates(toplevel, root_win, 0, 0)
                .unwrap()
                .reply()
                .unwrap();
            let px = (f64::from(t.dst_x) + lx * scale).round() as i16;
            let py = (f64::from(t.dst_y) + ly * scale).round() as i16;
            conn.xtest_fake_input(xproto::MOTION_NOTIFY_EVENT, 0, 0, root_win, px, py, 0)
                .unwrap();
            conn.flush().unwrap();
        };
        let click = || {
            for kind in [xproto::BUTTON_PRESS_EVENT, xproto::BUTTON_RELEASE_EVENT] {
                conn.xtest_fake_input(kind, 1, 0, root_win, 0, 0, 0)
                    .unwrap();
            }
            conn.flush().unwrap();
        };

        // Real catalog names, short formats and long tool names.
        let tools = [
            (OperationId::Convert, "Convert"),
            (OperationId::RemoveMetadata, "Remove Metadata"),
            (OperationId::ExtractFrames, "Extract Frames"),
            (OperationId::OrganizePdf, "Organize Pages"),
            (OperationId::ChangeBitrate, "Change Bitrate"),
            (OperationId::ExtractAudio, "Extract Audio"),
            (OperationId::Compress, "Compress"),
            (OperationId::Rotate, "Rotate Pages"),
            (OperationId::Inspect, "Inspect"),
            (OperationId::Rename, "Rename"),
        ];
        let formats = [
            (ConvertFormat::WebP, "WebP"),
            (ConvertFormat::Png, "PNG"),
            (ConvertFormat::Jpeg, "JPG"),
            (ConvertFormat::Heic, "HEIC"),
            (ConvertFormat::Tiff, "TIFF"),
            (ConvertFormat::Avif, "AVIF"),
            (ConvertFormat::Bmp, "BMP"),
            (ConvertFormat::Pdf, "PDF"),
            (ConvertFormat::Pages, "PAGES"),
            (ConvertFormat::Md, "Markdown"),
        ];
        let catalogs: [(WheelCategory, Vec<(WheelAction, &'static str)>); 2] = [
            (
                WheelCategory::ProcessingTools,
                tools
                    .iter()
                    .map(|&(o, l)| (WheelAction::Tool(o), l))
                    .collect(),
            ),
            (
                WheelCategory::Conversion,
                formats
                    .iter()
                    .map(|&(f, l)| (WheelAction::Convert(f), l))
                    .collect(),
            ),
        ];
        let accent = HexColor {
            r: 0x31,
            g: 0x57,
            b: 0xD5,
        };
        type Rect = (f64, f64, f64, f64);
        for size in [240_u32, 440, 320] {
            for (category, catalog) in &catalogs {
                for count in [6_usize, 8, 10] {
                    let items = catalog[..count]
                        .iter()
                        .map(|&(action, label)| WheelItem {
                            action,
                            label,
                            icon: "",
                            loss: LossClass::Lossless,
                            description: "",
                        })
                        .collect();
                    wheel.set_visual_options(size, 1.0, false, &accent);
                    wheel.set_wheel_items(*category, items);
                    wheel.set_selection_context(Some("holiday-photo.heic"), 3, Some("4.2 MB"));
                    wheel.open(WheelMode::Toggle);
                    pump(250);
                    let case = format!("{category:?} {size}/{count}");

                    let inner = &wheel.inner;
                    let root = inner.root.clone();
                    let rect = |w: &gtk::Widget| -> Rect {
                        let p = w
                            .compute_point(&root, &gtk::graphene::Point::new(0.0, 0.0))
                            .expect("descendant of wheel root");
                        (
                            f64::from(p.x()),
                            f64::from(p.y()),
                            f64::from(w.width()),
                            f64::from(w.height()),
                        )
                    };
                    // Renderer (area), button layer (content), and pointer
                    // controllers (root) must share one coordinate origin.
                    let (ax, ay, _, _) = rect(inner.area.upcast_ref());
                    assert_eq!((ax, ay), (0.0, 0.0), "area origin @ {case}");
                    let (fx, fy, _, _) = rect(inner.content.upcast_ref());
                    assert_eq!((fx, fy), (0.0, 0.0), "content origin @ {case}");
                    let (cx, cy) = widget_center(inner);
                    let (outer, dead) = effective_radii(inner);
                    assert!((cx - f64::from(size) / 2.0).abs() < 0.5, "cx @ {case}");
                    assert!(
                        (outer - f64::from(size) * RING_DIAMETER_RATIO / 2.0).abs() < 0.5,
                        "outer radius follows configured size @ {case}"
                    );

                    // Every petal button sits wholly inside its own petal:
                    // no overlap with neighbours, the hub, or the outside.
                    let buttons = inner.entry_buttons.borrow().clone();
                    assert_eq!(buttons.len(), count);
                    for (i, button) in buttons.iter().enumerate() {
                        let (bx, by, bw, bh) = rect(button.upcast_ref());
                        assert!(bw > 0.0 && bh > 0.0, "button {i} allocated @ {case}");
                        // GtkFixed allocates minimum size; an ellipsizing
                        // label must still get its fitted natural width.
                        let mut child = button.first_child();
                        while let Some(w) = child {
                            if let Some(label) = w.downcast_ref::<gtk::Label>()
                                && label.is_visible()
                            {
                                let (_, nat, _, _) =
                                    label.measure(gtk::Orientation::Horizontal, -1);
                                assert!(
                                    label.width() >= nat,
                                    "label {i} squeezed to {} < {nat} @ {case}",
                                    label.width()
                                );
                            }
                            child = w.first_child().or_else(|| w.next_sibling());
                        }
                        for (px, py) in [
                            (bx, by),
                            (bx + bw, by),
                            (bx, by + bh),
                            (bx + bw, by + bh),
                            (bx + bw / 2.0, by),
                            (bx + bw / 2.0, by + bh),
                            (bx, by + bh / 2.0),
                            (bx + bw, by + bh / 2.0),
                        ] {
                            assert_eq!(
                                hit_test((px - cx, py - cy), outer, dead, count),
                                HitZone::Wedge(i),
                                "button {i} ({}) box escapes its petal @ {case}",
                                catalog[i].1
                            );
                        }
                    }

                    // Hub inside the cancel circle; hints above and caption
                    // below the ring, all within the wheel's width/height.
                    let (hx, hy, hw, hh) = rect(inner.hub.upcast_ref());
                    for (px, py) in [(hx, hy), (hx + hw, hy), (hx, hy + hh), (hx + hw, hy + hh)] {
                        assert!(
                            (px - cx).hypot(py - cy) <= dead,
                            "hub escapes cancel zone @ {case}"
                        );
                    }
                    let width = f64::from(size);
                    let height = width + WHEEL_EXTRA_HEIGHT;
                    let (kx, ky, kw, kh) = rect(inner.category_chip_box.upcast_ref());
                    assert!(
                        kx >= 0.0 && kx + kw <= width && ky >= 0.0 && ky + kh < cy - outer,
                        "modifier hints overlap wheel @ {case}"
                    );
                    let (qx, qy, qw, qh) = rect(inner.action_caption.upcast_ref());
                    assert!(
                        qx >= 0.0 && qx + qw <= width && qy > cy + outer && qy + qh <= height,
                        "caption placement @ {case}"
                    );
                    if inner.selection_badge.is_visible() {
                        let (sx, sy, sw, sh) = rect(inner.selection_badge.upcast_ref());
                        assert!(
                            sx >= 0.0 && sx + sw <= width && sy >= qy + qh && sy + sh <= height,
                            "badge placement @ {case}"
                        );
                    }

                    // Hover just inside wedge 1's leading edge (polar-only),
                    // then click: highlight, hub, caption, and commit follow.
                    let radius = (outer + dead) / 2.0;
                    let angle = -FRAC_PI_2 + TAU / count as f64 + 0.03;
                    move_to(cx + radius * angle.cos(), cy + radius * angle.sin());
                    pump(150);
                    assert_eq!(inner.selected.get(), Some(1), "polar hover @ {case}");
                    for (k, b) in buttons.iter().enumerate() {
                        assert_eq!(
                            b.has_css_class("selected"),
                            k == 1,
                            "highlight {k} @ {case}"
                        );
                    }
                    assert_eq!(inner.hub_label.text(), catalog[1].1, "hub label @ {case}");
                    let caption = match catalog[1].0 {
                        WheelAction::Convert(_) => format!("Convert to {}", catalog[1].1),
                        _ => catalog[1].1.to_owned(),
                    };
                    assert_eq!(inner.action_caption.text(), caption, "caption @ {case}");
                    committed.borrow_mut().clear();
                    click();
                    pump(200);
                    assert_eq!(
                        committed.borrow().as_slice(),
                        &[catalog[1].0],
                        "click commits polar wedge @ {case}"
                    );
                    pump(100);
                }
            }
        }
        window.close();
        pump(50);
    }
}
