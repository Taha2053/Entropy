// SPDX-License-Identifier: AGPL-3.0-or-later
//! Preferences window implementation using Libadwaita.
//!
//! Provides [`present_settings`], an accessible preferences dialog that presents
//! all persisted settings with live theme/color preview, inline validation for
//! WCAG AA contrast and shortcut conflicts, and atomic commit on save.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use adw::prelude::*;

use entropy_core::capabilities::{HiddenWheelAction, WheelCategory, configurable_wheel_items};
use entropy_core::config::{
    CollisionPolicy, CompressionPreset, HexColor, ModifierKey, Settings, ThemeMode, WheelMode,
};
use entropy_core::detection::FileKind;

// ── WCAG Contrast Constants ──────────────────────────────────────────

/// Minimum WCAG AA contrast ratio for normal text.
pub const MIN_CONTRAST_NORMAL: f64 = 4.5;

/// Minimum WCAG AA contrast ratio for large text and UI components.
pub const MIN_CONTRAST_LARGE: f64 = 3.0;

// ── Accelerator Parsing ──────────────────────────────────────────────

const MOD_SHIFT: u32 = 1 << 0;
const MOD_CTRL: u32 = 1 << 1;
const MOD_ALT: u32 = 1 << 2;
const MOD_SUPER: u32 = 1 << 3;
const MOD_HYPER: u32 = 1 << 4;
const MOD_META: u32 = 1 << 5;
const MOD_MOD2: u32 = 1 << 6;
const MOD_MOD5: u32 = 1 << 9;

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedAccelerator {
    modifiers: u32,
    key: String,
}

fn parse_modifier(name: &str) -> Option<u32> {
    match name.to_ascii_lowercase().as_str() {
        "shift" => Some(MOD_SHIFT),
        "ctrl" | "control" | "primary" => Some(MOD_CTRL),
        "alt" | "mod1" => Some(MOD_ALT),
        "super" | "mod4" => Some(MOD_SUPER),
        "hyper" | "mod3" => Some(MOD_HYPER),
        "meta" => Some(MOD_META),
        "mod2" => Some(MOD_MOD2),
        "mod5" => Some(MOD_MOD5),
        _ => None,
    }
}

fn normalize_key(key: &str) -> String {
    let lower = key.to_ascii_lowercase();
    match lower.as_str() {
        "comma" => ",".to_string(),
        "period" => ".".to_string(),
        "slash" => "/".to_string(),
        "semicolon" => ";".to_string(),
        "colon" => ":".to_string(),
        "minus" => "-".to_string(),
        "plus" => "+".to_string(),
        "equal" => "=".to_string(),
        "esc" => "escape".to_string(),
        _ => lower,
    }
}

/// Deterministically parses and validates a GTK-style shortcut string without requiring GTK initialization.
///
/// Supports modifiers in angle brackets (e.g. `<Ctrl>`, `<Control>`, `<Alt>`, `<Shift>`, `<Super>`)
/// followed by a nonempty key, or plain keys like `space` or `Escape`.
fn parse_accelerator(s: &str) -> Option<ParsedAccelerator> {
    let s = s.trim();
    let mut remainder = s;
    let mut modifiers = 0u32;

    while remainder.starts_with('<') {
        let close_pos = remainder.find('>')?;
        let mod_name = &remainder[1..close_pos];
        let flag = parse_modifier(mod_name)?;
        modifiers |= flag;
        remainder = &remainder[close_pos + 1..];
    }

    if remainder.is_empty()
        || remainder.contains('<')
        || remainder.contains('>')
        || remainder.chars().any(|c| c.is_whitespace())
    {
        return None;
    }

    let char_count = remainder.chars().count();
    if char_count == 1 {
        let c = remainder.chars().next().unwrap();
        if c.is_control() {
            return None;
        }
    } else if !remainder
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return None;
    }

    Some(ParsedAccelerator {
        modifiers,
        key: normalize_key(remainder),
    })
}

// ── SettingsState ───────────────────────────────────────────────────

/// Internal mutable state backing the preferences UI.
///
/// Keeps user inputs as editable strings/values, performs inline validation,
/// and converts back to a validated [`Settings`] upon save.
#[derive(Debug, Clone)]
pub struct SettingsState {
    // Appearance
    pub theme: ThemeMode,
    pub accent_color: String,
    pub text_color: String,
    pub animations_enabled: bool,

    // Wheel
    pub wheel_mode: WheelMode,
    pub conversion_modifier: ModifierKey,
    pub tools_modifier: ModifierKey,
    pub actions_modifier: ModifierKey,
    pub wheel_size: u32,
    pub wheel_opacity: f64,
    pub hold_delay_ms: u32,
    pub sticky_keys_mode: bool,
    pub conversion_enabled: bool,
    pub tools_enabled: bool,
    pub actions_enabled: bool,
    pub autostart_enabled: bool,
    pub onboarding_completed: bool,
    pub select_hold_enabled: bool,
    pub drag_trigger_enabled: bool,
    pub drag_distance_threshold_px: u32,
    pub drag_hover_delay_ms: u32,
    pub triggers_paused: bool,

    // Shortcuts
    pub shortcut_wheel: String,
    pub shortcut_open: String,
    pub shortcut_repeat: String,
    pub shortcut_settings: String,
    pub shortcut_cancel: String,
    pub had_wheel_toggle: bool,
    pub had_open_files: bool,
    pub other_shortcuts: HashMap<String, String>,

    // Output
    pub output_directory: String,
    pub collision_policy: CollisionPolicy,

    // Processing
    pub compression_preset: CompressionPreset,
    pub concurrency: u32,

    // History & Notifications
    pub history_enabled: bool,
    pub history_limit: u32,
    pub notifications_enabled: bool,

    // Wheel customization
    pub hidden_wheel_actions: Vec<HiddenWheelAction>,

    // Validation state
    pub accent_error: Option<String>,
    pub text_error: Option<String>,
    pub shortcut_errors: Vec<String>,
    pub wheel_error: Option<String>,
    pub concurrency_error: Option<String>,
    pub history_limit_error: Option<String>,
    pub is_valid: bool,
}

impl SettingsState {
    /// Populate state from existing settings.
    pub fn from_settings(s: &Settings) -> Self {
        let had_wheel_toggle = s.shortcuts.contains_key("wheel_toggle");
        let had_open_files = s.shortcuts.contains_key("open_files");

        let shortcut_wheel = s
            .shortcuts
            .get("wheel")
            .or_else(|| s.shortcuts.get("wheel_toggle"))
            .cloned()
            .unwrap_or_else(|| "space".into());

        let shortcut_open = s
            .shortcuts
            .get("open")
            .or_else(|| s.shortcuts.get("open_files"))
            .cloned()
            .unwrap_or_else(|| "<Ctrl>o".into());

        let shortcut_repeat = s
            .shortcuts
            .get("repeat")
            .cloned()
            .unwrap_or_else(|| "<Ctrl>r".into());

        let shortcut_settings = s
            .shortcuts
            .get("settings")
            .cloned()
            .unwrap_or_else(|| "<Ctrl>comma".into());

        let shortcut_cancel = s
            .shortcuts
            .get("cancel")
            .cloned()
            .unwrap_or_else(|| "Escape".into());

        let mut other_shortcuts = s.shortcuts.clone();
        other_shortcuts.remove("wheel");
        other_shortcuts.remove("wheel_toggle");
        other_shortcuts.remove("open");
        other_shortcuts.remove("open_files");
        other_shortcuts.remove("repeat");
        other_shortcuts.remove("settings");
        other_shortcuts.remove("cancel");

        Self {
            theme: s.theme,
            accent_color: s.accent_color.to_string(),
            text_color: s.text_color.to_string(),
            animations_enabled: s.animations_enabled,
            wheel_mode: s.wheel_mode,
            conversion_modifier: s.conversion_modifier,
            tools_modifier: s.tools_modifier,
            actions_modifier: s.actions_modifier,
            wheel_size: s.wheel_size,
            wheel_opacity: s.wheel_opacity,
            hold_delay_ms: s.hold_delay_ms,
            sticky_keys_mode: s.sticky_keys_mode,
            conversion_enabled: s.conversion_enabled,
            tools_enabled: s.tools_enabled,
            actions_enabled: s.actions_enabled,
            autostart_enabled: s.autostart_enabled,
            onboarding_completed: s.onboarding_completed,
            select_hold_enabled: s.select_hold_enabled,
            drag_trigger_enabled: s.drag_trigger_enabled,
            drag_distance_threshold_px: s.drag_distance_threshold_px,
            drag_hover_delay_ms: s.drag_hover_delay_ms,
            triggers_paused: s.triggers_paused,
            shortcut_wheel,
            shortcut_open,
            shortcut_repeat,
            shortcut_settings,
            shortcut_cancel,
            had_wheel_toggle,
            had_open_files,
            other_shortcuts,
            output_directory: s.output_directory.clone(),
            collision_policy: s.collision_policy,
            compression_preset: s.compression_preset,
            concurrency: s.concurrency,
            history_enabled: s.history_enabled,
            history_limit: s.history_limit,
            notifications_enabled: s.notifications_enabled,
            hidden_wheel_actions: s.hidden_wheel_actions.clone(),
            accent_error: None,
            text_error: None,
            shortcut_errors: Vec::new(),
            concurrency_error: None,
            wheel_error: None,
            history_limit_error: None,
            is_valid: true,
        }
    }

    /// Convert state into a validated complete [`Settings`].
    pub fn to_settings(&self) -> Result<Settings, Vec<String>> {
        let mut errs = Vec::new();

        let accent = match HexColor::parse(self.accent_color.trim()) {
            Some(c) => c,
            None => {
                errs.push("Accent color must be a valid hex string like #3157D5".into());
                HexColor { r: 0, g: 0, b: 0 }
            }
        };

        let text = match HexColor::parse(self.text_color.trim()) {
            Some(c) => c,
            None => {
                errs.push("Text color must be a valid hex string like #171A23".into());
                HexColor { r: 0, g: 0, b: 0 }
            }
        };

        if self.concurrency < 1 || self.concurrency > 64 {
            errs.push(format!("Concurrency {} is outside 1–64", self.concurrency));
        }

        if self.history_limit < 1 || self.history_limit > 100_000 {
            errs.push(format!(
                "History limit {} is outside 1–100000",
                self.history_limit
            ));
        }

        if !errs.is_empty() {
            return Err(errs);
        }

        let mut shortcuts = self.other_shortcuts.clone();
        let wheel_key = if self.had_wheel_toggle {
            "wheel_toggle"
        } else {
            "wheel"
        };
        let open_key = if self.had_open_files {
            "open_files"
        } else {
            "open"
        };

        shortcuts.insert(wheel_key.into(), self.shortcut_wheel.trim().into());
        shortcuts.insert(open_key.into(), self.shortcut_open.trim().into());
        shortcuts.insert("repeat".into(), self.shortcut_repeat.trim().into());
        shortcuts.insert("settings".into(), self.shortcut_settings.trim().into());
        shortcuts.insert("cancel".into(), self.shortcut_cancel.trim().into());

        Ok(Settings {
            theme: self.theme,
            accent_color: accent,
            text_color: text,
            wheel_mode: self.wheel_mode,
            conversion_modifier: self.conversion_modifier,
            tools_modifier: self.tools_modifier,
            actions_modifier: self.actions_modifier,
            wheel_size: self.wheel_size,
            wheel_opacity: self.wheel_opacity,
            hold_delay_ms: self.hold_delay_ms,
            sticky_keys_mode: self.sticky_keys_mode,
            conversion_enabled: self.conversion_enabled,
            tools_enabled: self.tools_enabled,
            actions_enabled: self.actions_enabled,
            autostart_enabled: self.autostart_enabled,
            onboarding_completed: self.onboarding_completed,
            select_hold_enabled: self.select_hold_enabled,
            drag_trigger_enabled: self.drag_trigger_enabled,
            drag_distance_threshold_px: self.drag_distance_threshold_px,
            drag_hover_delay_ms: self.drag_hover_delay_ms,
            triggers_paused: self.triggers_paused,
            shortcuts,
            output_directory: self.output_directory.trim().into(),
            collision_policy: self.collision_policy,
            compression_preset: self.compression_preset,
            concurrency: self.concurrency,
            animations_enabled: self.animations_enabled,
            history_enabled: self.history_enabled,
            history_limit: self.history_limit,
            notifications_enabled: self.notifications_enabled,
            hidden_wheel_actions: self.hidden_wheel_actions.clone(),
        })
    }

    /// Re-validate all fields inline. Updates error states and returns `true` if valid.
    pub fn validate(&mut self) -> bool {
        self.accent_error = None;
        self.text_error = None;
        self.shortcut_errors.clear();
        self.concurrency_error = None;
        self.wheel_error = None;
        self.history_limit_error = None;
        self.is_valid = true;

        // Accent color format
        let parsed_accent = HexColor::parse(self.accent_color.trim());
        if parsed_accent.is_none() {
            self.accent_error = Some("Accent color must be a valid hex code like #3157D5".into());
            self.is_valid = false;
        }

        // Text color format
        let parsed_text = HexColor::parse(self.text_color.trim());
        if parsed_text.is_none() {
            self.text_error = Some("Text color must be a valid hex code like #171A23".into());
            self.is_valid = false;
        }

        // Contrast validation when both colors parse (for explicit Light or Dark themes)
        if let (Some(accent), Some(text)) = (&parsed_accent, &parsed_text) {
            let surface_hex = match self.theme {
                ThemeMode::Light => Some("#F7F8FC"),
                ThemeMode::Dark => Some("#17191F"),
                ThemeMode::System => None,
            };
            if let Some(surf_hex) = surface_hex
                && let Some(surface) = HexColor::parse(surf_hex)
            {
                let accent_surface_ratio = accent.contrast_ratio(&surface);
                let text_surface_ratio = text.contrast_ratio(&surface);

                if accent_surface_ratio < MIN_CONTRAST_LARGE {
                    self.accent_error = Some(format!(
                        "Accent contrast {accent_surface_ratio:.1}:1 on surface is below 3.0:1 minimum for controls"
                    ));
                    self.is_valid = false;
                }

                if text_surface_ratio < MIN_CONTRAST_NORMAL {
                    self.text_error = Some(format!(
                        "Text contrast {text_surface_ratio:.1}:1 on surface is below 4.5:1 minimum for normal text"
                    ));
                    self.is_valid = false;
                }
            }
        }

        if self.conversion_modifier == self.tools_modifier
            || self.conversion_modifier == self.actions_modifier
            || self.tools_modifier == self.actions_modifier
        {
            self.wheel_error =
                Some("Conversion, tools, and file actions need different modifiers".into());
            self.is_valid = false;
        } else if !(240..=440).contains(&self.wheel_size) {
            self.wheel_error = Some("Wheel size must be between 240 and 440 pixels".into());
            self.is_valid = false;
        } else if !self.wheel_opacity.is_finite() || !(0.65..=1.0).contains(&self.wheel_opacity) {
            self.wheel_error = Some("Wheel opacity must be between 65% and 100%".into());
            self.is_valid = false;
        } else if !(150..=1_000).contains(&self.hold_delay_ms) {
            self.wheel_error = Some("Hold delay must be between 150 and 1000 ms".into());
            self.is_valid = false;
        } else if !self.conversion_enabled && !self.tools_enabled && !self.actions_enabled {
            self.wheel_error = Some("Enable at least one wheel category".into());
            self.is_valid = false;
        }
        if !(4..=64).contains(&self.drag_distance_threshold_px) {
            self.wheel_error =
                Some("Drag distance threshold must be between 4 and 64 pixels".into());
            self.is_valid = false;
        } else if !(100..=1_000).contains(&self.drag_hover_delay_ms) {
            self.wheel_error = Some("Drag hover delay must be between 100 and 1000 ms".into());
            self.is_valid = false;
        }

        // Shortcut accelerator format and non-empty check
        let shortcuts_to_check = [
            ("Open wheel", &self.shortcut_wheel),
            ("Open files", &self.shortcut_open),
            ("Repeat last action", &self.shortcut_repeat),
            ("Settings", &self.shortcut_settings),
            ("Cancel", &self.shortcut_cancel),
        ];

        let mut parsed_shortcuts: Vec<Option<ParsedAccelerator>> =
            Vec::with_capacity(shortcuts_to_check.len());

        for (name, accel) in &shortcuts_to_check {
            let trimmed = accel.trim();
            if trimmed.is_empty() {
                self.shortcut_errors
                    .push(format!("{name}: shortcut cannot be empty"));
                self.is_valid = false;
                parsed_shortcuts.push(None);
            } else if let Some(parsed) = parse_accelerator(trimmed) {
                parsed_shortcuts.push(Some(parsed));
            } else {
                self.shortcut_errors.push(format!(
                    "{name}: \"{trimmed}\" is not a valid accelerator (use format like <Ctrl>o, <Alt>w, Space, Escape)"
                ));
                self.is_valid = false;
                parsed_shortcuts.push(None);
            }
        }

        // Conflict check among the 5 shortcuts
        for i in 0..shortcuts_to_check.len() {
            for j in (i + 1)..shortcuts_to_check.len() {
                let (name_a, accel_a) = shortcuts_to_check[i];
                let (name_b, accel_b) = shortcuts_to_check[j];
                let t_a = accel_a.trim();
                let t_b = accel_b.trim();
                if t_a.is_empty() || t_b.is_empty() {
                    continue;
                }

                let is_duplicate = match (&parsed_shortcuts[i], &parsed_shortcuts[j]) {
                    (Some(p_a), Some(p_b)) => p_a == p_b,
                    _ => t_a.eq_ignore_ascii_case(t_b),
                };

                if is_duplicate {
                    self.shortcut_errors.push(format!(
                        "Shortcut \"{t_a}\" is bound to both \"{name_a}\" and \"{name_b}\""
                    ));
                    self.is_valid = false;
                }
            }
        }

        // Conflict check against other shortcuts in the map
        let mut other_shortcuts_sorted: Vec<_> = self.other_shortcuts.iter().collect();
        other_shortcuts_sorted.sort_by_key(|(k, _)| *k);

        for (i, (name, accel)) in shortcuts_to_check.iter().enumerate() {
            let t = accel.trim();
            if t.is_empty() {
                continue;
            }
            let parsed_a = &parsed_shortcuts[i];
            for (other_name, other_accel) in &other_shortcuts_sorted {
                let other_t = other_accel.trim();
                if other_t.is_empty() {
                    continue;
                }
                let is_duplicate = match (parsed_a, parse_accelerator(other_t)) {
                    (Some(p_a), Some(p_b)) => *p_a == p_b,
                    _ => t.eq_ignore_ascii_case(other_t),
                };
                if is_duplicate {
                    self.shortcut_errors.push(format!(
                        "Shortcut \"{t}\" is bound to both \"{name}\" and \"{other_name}\""
                    ));
                    self.is_valid = false;
                }
            }
        }

        // Concurrency validation
        if self.concurrency < 1 || self.concurrency > 64 {
            self.concurrency_error =
                Some(format!("Concurrency {} is outside 1–64", self.concurrency));
            self.is_valid = false;
        }

        // History limit validation
        if self.history_limit < 1 || self.history_limit > 100_000 {
            self.history_limit_error = Some(format!(
                "History limit {} is outside 1–100,000",
                self.history_limit
            ));
            self.is_valid = false;
        }

        self.is_valid
    }
}

// ── Live Preview Helpers ────────────────────────────────────────────

/// Apply theme color scheme and CSS overrides for accent and text colors.
fn apply_preview(
    theme: ThemeMode,
    accent: Option<&HexColor>,
    text: Option<&HexColor>,
    provider: &gtk::CssProvider,
) {
    let manager = adw::StyleManager::default();
    match theme {
        ThemeMode::Light => {
            manager.set_color_scheme(adw::ColorScheme::ForceLight);
            if let (Some(a), Some(t)) = (accent, text) {
                let css = format!(
                    "@define-color accent_color #{:02X}{:02X}{:02X};\n\
                     @define-color accent_bg_color #{:02X}{:02X}{:02X};\n\
                     @define-color window_fg_color #{:02X}{:02X}{:02X};",
                    a.r, a.g, a.b, a.r, a.g, a.b, t.r, t.g, t.b,
                );
                provider.load_from_string(&css);
            }
        }
        ThemeMode::Dark => {
            manager.set_color_scheme(adw::ColorScheme::ForceDark);
            if let (Some(a), Some(t)) = (accent, text) {
                let css = format!(
                    "@define-color accent_color #{:02X}{:02X}{:02X};\n\
                     @define-color accent_bg_color #{:02X}{:02X}{:02X};\n\
                     @define-color window_fg_color #{:02X}{:02X}{:02X};",
                    a.r, a.g, a.b, a.r, a.g, a.b, t.r, t.g, t.b,
                );
                provider.load_from_string(&css);
            }
        }
        ThemeMode::System => {
            manager.set_color_scheme(adw::ColorScheme::Default);
            provider.load_from_string("");
        }
    }
}

/// Restore original theme and color preview state.
fn restore_preview(original: &Settings, provider: &gtk::CssProvider) {
    apply_preview(
        original.theme,
        Some(&original.accent_color),
        Some(&original.text_color),
        provider,
    );
}

/// Recursively find an [`adw::HeaderBar`] inside a widget hierarchy.
fn find_header_bar(widget: &gtk::Widget) -> Option<adw::HeaderBar> {
    if let Ok(hb) = widget.clone().downcast::<adw::HeaderBar>() {
        return Some(hb);
    }
    let mut child = widget.first_child();
    while let Some(c) = child {
        if let Some(hb) = find_header_bar(&c) {
            return Some(hb);
        }
        child = c.next_sibling();
    }
    None
}

/// First descendant of type `T` in a widget hierarchy.
fn find_descendant<T: IsA<gtk::Widget>>(widget: &gtk::Widget) -> Option<T> {
    let mut child = widget.first_child();
    while let Some(c) = child {
        if let Ok(found) = c.clone().downcast::<T>() {
            return Some(found);
        }
        if let Some(found) = find_descendant::<T>(&c) {
            return Some(found);
        }
        child = c.next_sibling();
    }
    None
}

fn hex_to_rgba(color: HexColor) -> gtk::gdk::RGBA {
    gtk::gdk::RGBA::new(
        f32::from(color.r) / 255.0,
        f32::from(color.g) / 255.0,
        f32::from(color.b) / 255.0,
        1.0,
    )
}

fn rgba_to_hex(rgba: &gtk::gdk::RGBA) -> HexColor {
    let channel = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    HexColor {
        r: channel(rgba.red()),
        g: channel(rgba.green()),
        b: channel(rgba.blue()),
    }
}

// ── Public API ──────────────────────────────────────────────────────

/// Present a preferences window with every persisted setting editable.
///
/// * Live previews theme and color changes on the running application.
/// * Validates accent/text contrast and shortcut conflicts inline.
/// * Disables save when any validation error exists, showing a corrective message.
/// * Restores the original preview state on cancel or window close without save.
/// * Invokes `on_save` only with a complete, validated [`Settings`].
pub fn present_settings(
    parent: &adw::ApplicationWindow,
    current: Settings,
    on_save: impl Fn(Settings) + 'static,
) {
    let state = Rc::new(RefCell::new(SettingsState::from_settings(&current)));
    let original_for_cancel = current.clone();
    let saved = Rc::new(Cell::new(false));
    let on_save = Rc::new(on_save);

    // CSS provider for live color preview
    let css_provider = gtk::CssProvider::new();
    if let Some(display) = gtk::gdk::Display::default() {
        gtk::style_context_add_provider_for_display(
            &display,
            &css_provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION + 1,
        );
    }

    // ── Window ──────────────────────────────────────────────────────
    let window = adw::PreferencesWindow::builder()
        .title("Settings")
        .transient_for(parent)
        .modal(true)
        .search_enabled(true)
        .default_width(720)
        .default_height(760)
        .build();
    window.add_css_class("entropy-preferences");

    // ── Action Buttons ──────────────────────────────────────────────
    let save_btn = gtk::Button::builder()
        .label("Save")
        .tooltip_text("Save settings")
        .css_classes(["suggested-action"])
        .can_focus(true)
        .build();

    let reset_btn = gtk::Button::builder()
        .label("Reset All Settings")
        .tooltip_text("Restore every preference to its default")
        .css_classes(["flat", "destructive-action", "entropy-preferences-reset"])
        .halign(gtk::Align::Center)
        .can_focus(true)
        .build();

    // ── Page 1: General ─────────────────────────────────────────────
    let appearance_page = adw::PreferencesPage::builder()
        .title("General")
        .icon_name("entropy-general-symbolic")
        .build();

    // Validation summary banner
    let validation_group = adw::PreferencesGroup::new();
    let validation_label = gtk::Label::builder()
        .css_classes(["error"])
        .xalign(0.0)
        .wrap(true)
        .visible(false)
        .build();
    validation_group.add(&validation_label);
    appearance_page.add(&validation_group);

    // Theme mode group
    let theme_group = adw::PreferencesGroup::builder().title("Theme").build();

    let theme_row = adw::ComboRow::builder()
        .title("Color scheme")
        .subtitle("Select system, light, or dark appearance")
        .can_focus(true)
        .build();
    let theme_model = gtk::StringList::new(&["System", "Light", "Dark"]);
    theme_row.set_model(Some(&theme_model));
    theme_row.set_selected(match current.theme {
        ThemeMode::System => 0,
        ThemeMode::Light => 1,
        ThemeMode::Dark => 2,
    });
    theme_group.add(&theme_row);
    appearance_page.add(&theme_group);

    // Colors group
    let color_group = adw::PreferencesGroup::builder()
        .title("Colors")
        .description("Validated for WCAG AA contrast.")
        .build();

    let color_picker = |title: &str, color: HexColor| {
        let dialog = gtk::ColorDialog::builder()
            .title(title)
            .with_alpha(false)
            .modal(true)
            .build();
        let button = gtk::ColorDialogButton::builder()
            .dialog(&dialog)
            .rgba(&hex_to_rgba(color))
            .valign(gtk::Align::Center)
            .tooltip_text(format!("Choose {}", title.to_lowercase()))
            .build();
        let row = adw::ActionRow::builder()
            .title(title)
            .activatable_widget(&button)
            .build();
        row.add_suffix(&button);
        (row, button)
    };

    let (accent_action_row, accent_row) = color_picker("Accent color", current.accent_color);
    color_group.add(&accent_action_row);

    let accent_error_label = gtk::Label::builder()
        .css_classes(["error"])
        .xalign(0.0)
        .wrap(true)
        .visible(false)
        .build();
    color_group.add(&accent_error_label);

    let (text_action_row, text_color_row) = color_picker("Text color", current.text_color);
    color_group.add(&text_action_row);

    let text_error_label = gtk::Label::builder()
        .css_classes(["error"])
        .xalign(0.0)
        .wrap(true)
        .visible(false)
        .build();
    color_group.add(&text_error_label);

    let contrast_info_label = gtk::Label::builder()
        .css_classes(["caption", "dim-label"])
        .xalign(0.0)
        .wrap(true)
        .build();
    color_group.add(&contrast_info_label);
    appearance_page.add(&color_group);

    // Motion group
    let motion_group = adw::PreferencesGroup::builder().title("Motion").build();

    let animations_row = adw::SwitchRow::builder()
        .title("Animations")
        .subtitle("Enable smooth transitions and wheel motion")
        .active(current.animations_enabled)
        .can_focus(true)
        .build();
    motion_group.add(&animations_row);
    appearance_page.add(&motion_group);

    // ── Page 2: Wheel ───────────────────────────────────────────────
    let input_page = adw::PreferencesPage::builder()
        .title("Wheel")
        .icon_name("entropy-wheel-symbolic")
        .build();

    // Wheel mode group
    let wheel_group = adw::PreferencesGroup::builder()
        .title("Wheel Activation")
        .build();

    let wheel_mode_row = adw::ComboRow::builder()
        .title("Activation mode")
        .subtitle("Hold commits on shortcut release; Toggle commits on click or Enter")
        .can_focus(true)
        .build();
    let wheel_mode_model = gtk::StringList::new(&["Hold", "Toggle"]);
    wheel_mode_row.set_model(Some(&wheel_mode_model));
    wheel_mode_row.set_selected(match current.wheel_mode {
        WheelMode::Hold => 0,
        WheelMode::Toggle => 1,
    });
    wheel_group.add(&wheel_mode_row);

    let modifier_model = gtk::StringList::new(&["Shift", "Ctrl", "Alt"]);
    let modifier_index = |modifier| match modifier {
        ModifierKey::Shift => 0,
        ModifierKey::Control => 1,
        ModifierKey::Alt => 2,
    };
    let conversion_modifier_row = adw::ComboRow::builder()
        .title("Conversion modifier")
        .subtitle("Switches to format conversion during an in-app drag")
        .model(&modifier_model)
        .selected(modifier_index(current.conversion_modifier))
        .build();
    let tools_modifier_row = adw::ComboRow::builder()
        .title("Tools modifier")
        .subtitle("Switches to processing tools during an in-app drag")
        .model(&modifier_model)
        .selected(modifier_index(current.tools_modifier))
        .build();
    let actions_modifier_row = adw::ComboRow::builder()
        .title("File actions modifier")
        .subtitle("Switches to file actions during an in-app drag")
        .model(&modifier_model)
        .selected(modifier_index(current.actions_modifier))
        .build();
    wheel_group.add(&conversion_modifier_row);
    wheel_group.add(&tools_modifier_row);
    wheel_group.add(&actions_modifier_row);

    let wheel_size_row = adw::SpinRow::builder()
        .title("Wheel size")
        .subtitle("Diameter in logical pixels")
        .adjustment(&gtk::Adjustment::new(
            current.wheel_size as f64,
            240.0,
            440.0,
            10.0,
            20.0,
            0.0,
        ))
        .build();
    let wheel_opacity_row = adw::SpinRow::builder()
        .title("Wheel opacity")
        .subtitle("Keeps labels readable over busy files")
        .digits(2)
        .adjustment(&gtk::Adjustment::new(
            current.wheel_opacity,
            0.65,
            1.0,
            0.05,
            0.1,
            0.0,
        ))
        .build();
    let hold_delay_row = adw::SpinRow::builder()
        .title("Hold delay")
        .subtitle("Delay in milliseconds for supported hold interactions")
        .adjustment(&gtk::Adjustment::new(
            current.hold_delay_ms as f64,
            150.0,
            1_000.0,
            25.0,
            100.0,
            0.0,
        ))
        .build();
    let sticky_keys_row = adw::SwitchRow::builder()
        .title("Toggle-friendly controls")
        .subtitle("Keep the wheel open until click or Enter")
        .active(current.sticky_keys_mode)
        .build();
    wheel_group.add(&wheel_size_row);
    wheel_group.add(&wheel_opacity_row);
    wheel_group.add(&hold_delay_row);
    wheel_group.add(&sticky_keys_row);

    let categories_group = adw::PreferencesGroup::builder()
        .title("Categories")
        .description("Disabled categories are omitted from in-app drag switching")
        .build();
    let conversion_enabled_row = adw::SwitchRow::builder()
        .title("Conversion")
        .active(current.conversion_enabled)
        .build();
    let tools_enabled_row = adw::SwitchRow::builder()
        .title("Tools")
        .active(current.tools_enabled)
        .build();
    let actions_enabled_row = adw::SwitchRow::builder()
        .title("File actions")
        .active(current.actions_enabled)
        .build();
    categories_group.add(&conversion_enabled_row);
    categories_group.add(&tools_enabled_row);
    categories_group.add(&actions_enabled_row);
    let wheel_error_label = gtk::Label::builder()
        .css_classes(["error"])
        .xalign(0.0)
        .wrap(true)
        .visible(false)
        .build();
    categories_group.add(&wheel_error_label);
    input_page.add(&categories_group);
    let triggers_group = adw::PreferencesGroup::builder()
        .title("Desktop Triggers (KDE Dolphin / X11)")
        .description("Global triggers active when KDE Dolphin is focused on X11")
        .build();

    let select_hold_row = adw::SwitchRow::builder()
        .title("Select-hold trigger")
        .subtitle("Hold a modifier key to display the wheel at the cursor")
        .active(current.select_hold_enabled)
        .build();
    let drag_trigger_row = adw::SwitchRow::builder()
        .title("Drag &amp; drop trigger")
        .subtitle("Drag files to display wheel drop destination under cursor")
        .active(current.drag_trigger_enabled)
        .build();
    let drag_distance_row = adw::SpinRow::builder()
        .title("Drag distance threshold")
        .subtitle("Movement in pixels to trigger drag target")
        .adjustment(&gtk::Adjustment::new(
            current.drag_distance_threshold_px as f64,
            4.0,
            64.0,
            2.0,
            8.0,
            0.0,
        ))
        .build();
    let drag_hover_row = adw::SpinRow::builder()
        .title("Drag hover delay")
        .subtitle("Dwell time in milliseconds before opening drag target")
        .adjustment(&gtk::Adjustment::new(
            current.drag_hover_delay_ms as f64,
            100.0,
            1000.0,
            25.0,
            100.0,
            0.0,
        ))
        .build();
    #[cfg(unix)]
    let (a11y_title, a11y_subtitle, a11y_active) = (
        "Dolphin AT-SPI accessibility",
        "Required for selection reading without clipboard interference",
        crate::desktop_trigger::atspi::DolphinResolver::probe_available(),
    );
    #[cfg(windows)]
    let (a11y_title, a11y_subtitle, a11y_active) = (
        "Global triggers",
        "Modifier-hold and drag triggers over File Explorer selections",
        crate::desktop_trigger::window::global_triggers_available(),
    );
    let a11y_status_row = adw::ActionRow::builder()
        .title(a11y_title)
        .subtitle(a11y_subtitle)
        .build();
    let a11y_status_label = gtk::Label::builder().valign(gtk::Align::Center).build();
    if a11y_active {
        a11y_status_label.set_text("Active");
        a11y_status_label.add_css_class("success");
    } else {
        a11y_status_label.set_text("Unavailable / Disabled");
        a11y_status_label.add_css_class("warning");
    }
    a11y_status_row.add_suffix(&a11y_status_label);

    let tray_pause_row = adw::SwitchRow::builder()
        .title("Pause wheel triggers")
        .subtitle("Temporarily suspend global triggers (mirrors tray)")
        .active(crate::tray::triggers_paused())
        .build();

    triggers_group.add(&select_hold_row);
    triggers_group.add(&drag_trigger_row);
    triggers_group.add(&drag_distance_row);
    triggers_group.add(&drag_hover_row);
    triggers_group.add(&a11y_status_row);
    triggers_group.add(&tray_pause_row);
    input_page.add(&triggers_group);

    let shortcuts_page = adw::PreferencesPage::builder()
        .title("Shortcuts")
        .icon_name("entropy-shortcuts-symbolic")
        .build();
    input_page.add(&wheel_group);

    // Shortcuts group
    let shortcut_group = adw::PreferencesGroup::builder()
        .title("Keyboard Shortcuts")
        .description("GTK accelerator format (e.g. &lt;Ctrl&gt;o, &lt;Alt&gt;w, Space, Escape)")
        .build();

    let state_borrow = state.borrow();
    let shortcut_wheel_row = adw::EntryRow::builder()
        .title("Open wheel")
        .text(&state_borrow.shortcut_wheel)
        .can_focus(true)
        .build();
    shortcut_group.add(&shortcut_wheel_row);

    let shortcut_open_row = adw::EntryRow::builder()
        .title("Open files")
        .text(&state_borrow.shortcut_open)
        .can_focus(true)
        .build();
    shortcut_group.add(&shortcut_open_row);

    let shortcut_repeat_row = adw::EntryRow::builder()
        .title("Repeat last action")
        .text(&state_borrow.shortcut_repeat)
        .can_focus(true)
        .build();
    shortcut_group.add(&shortcut_repeat_row);

    let shortcut_settings_row = adw::EntryRow::builder()
        .title("Settings")
        .text(&state_borrow.shortcut_settings)
        .can_focus(true)
        .build();
    shortcut_group.add(&shortcut_settings_row);

    let shortcut_cancel_row = adw::EntryRow::builder()
        .title("Cancel")
        .text(&state_borrow.shortcut_cancel)
        .can_focus(true)
        .build();
    shortcut_group.add(&shortcut_cancel_row);
    drop(state_borrow);

    let shortcut_error_label = gtk::Label::builder()
        .css_classes(["error"])
        .xalign(0.0)
        .wrap(true)
        .visible(false)
        .build();
    shortcut_group.add(&shortcut_error_label);
    shortcuts_page.add(&shortcut_group);

    // ── Page 4: Output ──────────────────────────────────────────────
    let output_page = adw::PreferencesPage::builder()
        .title("Output")
        .icon_name("entropy-output-symbolic")
        .build();

    // Output files group
    let output_group = adw::PreferencesGroup::builder()
        .title("Output Files")
        .description("Leave output directory empty to write beside original files; naming template must contain {name}")
        .build();

    let output_dir_row = adw::EntryRow::builder()
        .title("Output directory")
        .tooltip_text("Leave empty to write beside original files")
        .text(&current.output_directory)
        .can_focus(true)
        .build();
    output_group.add(&output_dir_row);

    let collision_row = adw::ComboRow::builder()
        .title("File collision policy")
        .subtitle("What to do when an output file already exists")
        .can_focus(true)
        .build();
    let collision_model = gtk::StringList::new(&["Rename (append number)", "Skip file"]);
    collision_row.set_model(Some(&collision_model));
    collision_row.set_selected(match current.collision_policy {
        CollisionPolicy::Skip => 1,
        CollisionPolicy::Rename | CollisionPolicy::Ask => 0,
    });
    output_group.add(&collision_row);
    output_page.add(&output_group);

    // Processing group
    let processing_group = adw::PreferencesGroup::builder().title("Processing").build();

    let compression_row = adw::ComboRow::builder()
        .title("Compression strength")
        .subtitle("Light keeps the most detail; Strong saves the most space")
        .can_focus(true)
        .build();
    let compression_model = gtk::StringList::new(&["Light", "Balanced", "Strong"]);
    compression_row.set_model(Some(&compression_model));
    compression_row.set_selected(match current.compression_preset {
        CompressionPreset::Fast => 0,
        CompressionPreset::Balanced => 1,
        CompressionPreset::Max => 2,
    });
    processing_group.add(&compression_row);

    let concurrency_row = adw::SpinRow::builder()
        .title("Concurrency")
        .subtitle("Maximum parallel worker tasks (1–64)")
        .can_focus(true)
        .build();
    let concurrency_adj =
        gtk::Adjustment::new(current.concurrency as f64, 1.0, 64.0, 1.0, 4.0, 0.0);
    concurrency_row.set_adjustment(Some(&concurrency_adj));
    processing_group.add(&concurrency_row);
    let advanced_page = adw::PreferencesPage::builder()
        .title("Advanced")
        .icon_name("entropy-advanced-symbolic")
        .build();
    advanced_page.add(&processing_group);

    // History and notifications group
    let data_group = adw::PreferencesGroup::builder()
        .title("History &amp; Notifications")
        .build();

    let history_row = adw::SwitchRow::builder()
        .title("Keep operation history")
        .subtitle("Record completed operations locally for audit and repeat")
        .active(current.history_enabled)
        .can_focus(true)
        .build();
    data_group.add(&history_row);

    let history_limit_row = adw::SpinRow::builder()
        .title("History limit")
        .subtitle("Maximum history entries to retain (1–100,000)")
        .can_focus(true)
        .build();
    let history_limit_adj = gtk::Adjustment::new(
        current.history_limit as f64,
        1.0,
        100_000.0,
        100.0,
        1_000.0,
        0.0,
    );
    history_limit_row.set_adjustment(Some(&history_limit_adj));
    data_group.add(&history_limit_row);

    let notifications_row = adw::SwitchRow::builder()
        .title("Desktop notifications")
        .subtitle("Notify when background tasks complete")
        .active(current.notifications_enabled)
        .can_focus(true)
        .build();
    data_group.add(&notifications_row);
    let autostart_row = adw::SwitchRow::builder()
        .title("Start Entropy when signing in")
        .subtitle("Creates a removable user autostart entry")
        .active(current.autostart_enabled)
        .build();
    data_group.add(&autostart_row);
    advanced_page.add(&data_group);

    // ── Page: Wheel actions (hide wedges per file type) ─────────────
    let hidden_actions = Rc::new(RefCell::new(current.hidden_wheel_actions.clone()));
    let actions_page = adw::PreferencesPage::builder()
        .title("Actions")
        .icon_name("entropy-convert-symbolic")
        .build();
    let actions_group = adw::PreferencesGroup::builder()
        .title("Wheel actions")
        .description("Choose which actions appear on the wheel for each file type.")
        .build();
    let mut action_switches: Vec<(HiddenWheelAction, adw::SwitchRow)> = Vec::new();
    for (kind, kind_label) in [
        (FileKind::Image, "Images"),
        (FileKind::Video, "Video"),
        (FileKind::Audio, "Audio"),
        (FileKind::Pdf, "PDF"),
        (FileKind::Document, "Documents"),
        (FileKind::Slide, "Presentations"),
        (FileKind::Spreadsheet, "Spreadsheets"),
        (FileKind::Subtitle, "Subtitles"),
        (FileKind::Archive, "Archives"),
        (FileKind::Directory, "Folders"),
    ] {
        let expander = adw::ExpanderRow::builder().title(kind_label).build();
        let mut any = false;
        for (category, category_label) in [
            (WheelCategory::Conversion, "Convert"),
            (WheelCategory::ProcessingTools, "Tools"),
            (WheelCategory::FileActions, "Actions"),
        ] {
            for item in configurable_wheel_items(kind, category) {
                any = true;
                let entry = HiddenWheelAction {
                    kind,
                    action: item.action,
                };
                let row = adw::SwitchRow::builder()
                    .title(item.label)
                    .subtitle(category_label)
                    .active(!hidden_actions.borrow().contains(&entry))
                    .build();
                expander.add_row(&row);
                action_switches.push((entry, row));
            }
        }
        if any {
            actions_group.add(&expander);
        }
    }
    actions_page.add(&actions_group);

    // ── Add pages ───────────────────────────────────────────────────
    window.add(&appearance_page);
    window.add(&input_page);
    window.add(&actions_page);
    window.add(&output_page);
    window.add(&shortcuts_page);
    window.add(&advanced_page);

    // ── Header bar: title (start), search + Save (end); Reset lives in a
    // content footer so it never competes with the header.
    let reset_group = adw::PreferencesGroup::builder()
        .title("Reset")
        .description("Restore every preference to its default value. Changes still require Save.")
        .build();
    reset_group.add(&reset_btn);
    advanced_page.add(&reset_group);

    if let Some(header) = find_header_bar(window.upcast_ref()) {
        // "Entropy" on the left; search and Save together on the right. The
        // centered title slot also hosts the search entry, so keep it shown
        // and only blank the centered title text.
        if let Some(centered) = find_descendant::<adw::WindowTitle>(header.upcast_ref()) {
            centered.set_title("");
        }
        let title = gtk::Label::builder()
            .label("Entropy")
            .css_classes(["title"])
            .margin_start(6)
            .build();
        header.pack_start(&title);
        header.pack_end(&save_btn);
        if let Some(search) = find_descendant::<gtk::ToggleButton>(header.upcast_ref()) {
            search.unparent();
            header.pack_end(&search);
        }
    } else {
        let save_group = adw::PreferencesGroup::new();
        let save_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .halign(gtk::Align::End)
            .margin_top(12)
            .margin_bottom(12)
            .build();
        save_box.append(&save_btn);
        save_group.add(&save_box);
        appearance_page.add(&save_group);
    }

    // ── Struct for UI callbacks ─────────────────────────────────────
    struct Widgets {
        theme_row: adw::ComboRow,
        accent_row: gtk::ColorDialogButton,
        accent_error_label: gtk::Label,
        text_color_row: gtk::ColorDialogButton,
        text_error_label: gtk::Label,
        contrast_info_label: gtk::Label,
        animations_row: adw::SwitchRow,
        wheel_mode_row: adw::ComboRow,
        conversion_modifier_row: adw::ComboRow,
        tools_modifier_row: adw::ComboRow,
        actions_modifier_row: adw::ComboRow,
        wheel_size_row: adw::SpinRow,
        wheel_opacity_row: adw::SpinRow,
        hold_delay_row: adw::SpinRow,
        sticky_keys_row: adw::SwitchRow,
        conversion_enabled_row: adw::SwitchRow,
        tools_enabled_row: adw::SwitchRow,
        actions_enabled_row: adw::SwitchRow,
        wheel_error_label: gtk::Label,
        shortcut_wheel_row: adw::EntryRow,
        shortcut_open_row: adw::EntryRow,
        shortcut_repeat_row: adw::EntryRow,
        shortcut_settings_row: adw::EntryRow,
        shortcut_cancel_row: adw::EntryRow,
        shortcut_error_label: gtk::Label,
        output_dir_row: adw::EntryRow,
        collision_row: adw::ComboRow,
        compression_row: adw::ComboRow,
        concurrency_row: adw::SpinRow,
        history_row: adw::SwitchRow,
        history_limit_row: adw::SpinRow,
        notifications_row: adw::SwitchRow,
        autostart_row: adw::SwitchRow,
        select_hold_row: adw::SwitchRow,
        drag_trigger_row: adw::SwitchRow,
        drag_distance_row: adw::SpinRow,
        drag_hover_row: adw::SpinRow,
        tray_pause_row: adw::SwitchRow,
        save_btn: gtk::Button,
        validation_label: gtk::Label,
    }

    let widgets = Rc::new(Widgets {
        theme_row: theme_row.clone(),
        accent_row: accent_row.clone(),
        accent_error_label: accent_error_label.clone(),
        text_color_row: text_color_row.clone(),
        text_error_label: text_error_label.clone(),
        contrast_info_label: contrast_info_label.clone(),
        animations_row: animations_row.clone(),
        wheel_mode_row: wheel_mode_row.clone(),
        conversion_modifier_row: conversion_modifier_row.clone(),
        tools_modifier_row: tools_modifier_row.clone(),
        actions_modifier_row: actions_modifier_row.clone(),
        wheel_size_row: wheel_size_row.clone(),
        wheel_opacity_row: wheel_opacity_row.clone(),
        hold_delay_row: hold_delay_row.clone(),
        sticky_keys_row: sticky_keys_row.clone(),
        conversion_enabled_row: conversion_enabled_row.clone(),
        tools_enabled_row: tools_enabled_row.clone(),
        actions_enabled_row: actions_enabled_row.clone(),
        wheel_error_label: wheel_error_label.clone(),
        shortcut_wheel_row: shortcut_wheel_row.clone(),
        shortcut_open_row: shortcut_open_row.clone(),
        shortcut_repeat_row: shortcut_repeat_row.clone(),
        shortcut_settings_row: shortcut_settings_row.clone(),
        shortcut_cancel_row: shortcut_cancel_row.clone(),
        shortcut_error_label: shortcut_error_label.clone(),
        output_dir_row: output_dir_row.clone(),
        collision_row: collision_row.clone(),
        compression_row: compression_row.clone(),
        concurrency_row: concurrency_row.clone(),
        history_row: history_row.clone(),
        history_limit_row: history_limit_row.clone(),
        notifications_row: notifications_row.clone(),
        autostart_row: autostart_row.clone(),
        select_hold_row: select_hold_row.clone(),
        drag_trigger_row: drag_trigger_row.clone(),
        drag_distance_row: drag_distance_row.clone(),
        drag_hover_row: drag_hover_row.clone(),
        tray_pause_row: tray_pause_row.clone(),
        save_btn: save_btn.clone(),
        validation_label: validation_label.clone(),
    });

    // ── Sync & Validate ─────────────────────────────────────────────
    let sync_and_validate = {
        let state = Rc::clone(&state);
        let widgets = Rc::clone(&widgets);
        let hidden_actions = Rc::clone(&hidden_actions);
        let provider = css_provider.clone();

        move || {
            let mut s = state.borrow_mut();

            // Pull values from widgets
            s.theme = match widgets.theme_row.selected() {
                0 => ThemeMode::System,
                1 => ThemeMode::Light,
                2 => ThemeMode::Dark,
                _ => ThemeMode::System,
            };
            s.accent_color = rgba_to_hex(&widgets.accent_row.rgba()).to_string();
            s.text_color = rgba_to_hex(&widgets.text_color_row.rgba()).to_string();
            s.animations_enabled = widgets.animations_row.is_active();

            s.wheel_mode = match widgets.wheel_mode_row.selected() {
                0 => WheelMode::Hold,
                1 => WheelMode::Toggle,
                _ => WheelMode::Hold,
            };
            let selected_modifier = |selected| match selected {
                0 => ModifierKey::Shift,
                1 => ModifierKey::Control,
                2 => ModifierKey::Alt,
                _ => ModifierKey::Shift,
            };
            s.conversion_modifier = selected_modifier(widgets.conversion_modifier_row.selected());
            s.tools_modifier = selected_modifier(widgets.tools_modifier_row.selected());
            s.actions_modifier = selected_modifier(widgets.actions_modifier_row.selected());
            s.wheel_size = widgets.wheel_size_row.value() as u32;
            s.wheel_opacity = widgets.wheel_opacity_row.value();
            s.hold_delay_ms = widgets.hold_delay_row.value() as u32;
            s.sticky_keys_mode = widgets.sticky_keys_row.is_active();
            s.conversion_enabled = widgets.conversion_enabled_row.is_active();
            s.tools_enabled = widgets.tools_enabled_row.is_active();
            s.actions_enabled = widgets.actions_enabled_row.is_active();

            s.shortcut_wheel = widgets.shortcut_wheel_row.text().to_string();
            s.shortcut_open = widgets.shortcut_open_row.text().to_string();
            s.shortcut_repeat = widgets.shortcut_repeat_row.text().to_string();
            s.shortcut_settings = widgets.shortcut_settings_row.text().to_string();
            s.shortcut_cancel = widgets.shortcut_cancel_row.text().to_string();

            s.output_directory = widgets.output_dir_row.text().to_string();
            s.hidden_wheel_actions = hidden_actions.borrow().clone();

            s.collision_policy = match widgets.collision_row.selected() {
                1 => CollisionPolicy::Skip,
                _ => CollisionPolicy::Rename,
            };

            s.compression_preset = match widgets.compression_row.selected() {
                0 => CompressionPreset::Fast,
                1 => CompressionPreset::Balanced,
                2 => CompressionPreset::Max,
                _ => CompressionPreset::Balanced,
            };

            s.concurrency = widgets.concurrency_row.value() as u32;
            s.history_enabled = widgets.history_row.is_active();
            s.history_limit = widgets.history_limit_row.value() as u32;
            s.notifications_enabled = widgets.notifications_row.is_active();
            s.autostart_enabled = widgets.autostart_row.is_active();
            s.select_hold_enabled = widgets.select_hold_row.is_active();
            s.drag_trigger_enabled = widgets.drag_trigger_row.is_active();
            s.drag_distance_threshold_px = widgets.drag_distance_row.value() as u32;
            s.drag_hover_delay_ms = widgets.drag_hover_row.value() as u32;
            s.triggers_paused = widgets.tray_pause_row.is_active();
            crate::tray::set_triggers_paused(s.triggers_paused);

            // Validate
            let valid = s.validate();

            // Inline error display: Accent
            if let Some(msg) = &s.accent_error {
                widgets.accent_error_label.set_text(msg);
                widgets.accent_error_label.set_visible(true);
                widgets.accent_row.add_css_class("error");
            } else {
                widgets.accent_error_label.set_visible(false);
                widgets.accent_row.remove_css_class("error");
            }

            // Inline error display: Text
            if let Some(msg) = &s.text_error {
                widgets.text_error_label.set_text(msg);
                widgets.text_error_label.set_visible(true);
                widgets.text_color_row.add_css_class("error");
            } else {
                widgets.text_error_label.set_visible(false);
                widgets.text_color_row.remove_css_class("error");
            }

            // Contrast info display
            let parsed_accent = HexColor::parse(s.accent_color.trim());
            let parsed_text = HexColor::parse(s.text_color.trim());
            if let ThemeMode::System = s.theme {
                widgets
                    .contrast_info_label
                    .set_text("System theme uses native platform colors; custom colors apply only to Light or Dark modes.");
            } else if let (Some(a), Some(t)) = (&parsed_accent, &parsed_text) {
                let surface_hex = match s.theme {
                    ThemeMode::Light => "#F7F8FC",
                    ThemeMode::Dark => "#17191F",
                    ThemeMode::System => "#17191F",
                };
                if let Some(surf) = HexColor::parse(surface_hex) {
                    let a_ratio = a.contrast_ratio(&surf);
                    let t_ratio = t.contrast_ratio(&surf);
                    widgets.contrast_info_label.set_text(&format!(
                        "Contrast on surface: Accent {a_ratio:.1}:1 (min 3:1), Text {t_ratio:.1}:1 (min 4.5:1)"
                    ));
                }
            } else {
                widgets.contrast_info_label.set_text("");
            }

            if let Some(message) = &s.wheel_error {
                widgets.wheel_error_label.set_label(message);
                widgets.wheel_error_label.set_visible(true);
            } else {
                widgets.wheel_error_label.set_visible(false);
            }

            // Inline error display: Shortcuts
            if s.shortcut_errors.is_empty() {
                widgets.shortcut_error_label.set_visible(false);
                widgets.shortcut_wheel_row.remove_css_class("error");
                widgets.shortcut_open_row.remove_css_class("error");
                widgets.shortcut_repeat_row.remove_css_class("error");
                widgets.shortcut_settings_row.remove_css_class("error");
                widgets.shortcut_cancel_row.remove_css_class("error");
            } else {
                widgets
                    .shortcut_error_label
                    .set_text(&s.shortcut_errors.join("\n"));
                widgets.shortcut_error_label.set_visible(true);
            }

            // Summary banner & Save sensitivity
            if valid {
                widgets.validation_label.set_visible(false);
                widgets.save_btn.set_sensitive(true);
            } else {
                let mut msgs: Vec<String> = Vec::new();
                if let Some(msg) = &s.accent_error {
                    msgs.push(msg.clone());
                }
                if let Some(msg) = &s.text_error {
                    msgs.push(msg.clone());
                }
                if !s.shortcut_errors.is_empty() {
                    msgs.push(s.shortcut_errors.join("; "));
                }
                if let Some(msg) = &s.wheel_error {
                    msgs.push(msg.clone());
                }
                if let Some(msg) = &s.concurrency_error {
                    msgs.push(msg.clone());
                }
                if let Some(msg) = &s.history_limit_error {
                    msgs.push(msg.clone());
                }
                widgets
                    .validation_label
                    .set_text(&format!("Cannot save: {}", msgs.join(" • ")));
                widgets.validation_label.set_visible(true);
                widgets.save_btn.set_sensitive(false);
            }

            // Live preview
            apply_preview(
                s.theme,
                parsed_accent.as_ref(),
                parsed_text.as_ref(),
                &provider,
            );
        }
    };

    let sync_fn = Rc::new(sync_and_validate);

    // ── Signal Connections ──────────────────────────────────────────
    for (entry, row) in &action_switches {
        let f = Rc::clone(&sync_fn);
        let hidden = Rc::clone(&hidden_actions);
        let entry = *entry;
        row.connect_active_notify(move |row| {
            {
                let mut hidden = hidden.borrow_mut();
                hidden.retain(|h| *h != entry);
                if !row.is_active() {
                    hidden.push(entry);
                }
            }
            f();
        });
    }
    {
        let f = Rc::clone(&sync_fn);
        theme_row.connect_selected_notify(move |_| f());
    }
    {
        let f = Rc::clone(&sync_fn);
        accent_row.connect_rgba_notify(move |_| f());
    }
    {
        let f = Rc::clone(&sync_fn);
        text_color_row.connect_rgba_notify(move |_| f());
    }
    {
        let f = Rc::clone(&sync_fn);
        animations_row.connect_active_notify(move |_| f());
    }
    {
        let f = Rc::clone(&sync_fn);
        wheel_mode_row.connect_selected_notify(move |_| f());
    }
    for row in [
        conversion_modifier_row.clone(),
        tools_modifier_row.clone(),
        actions_modifier_row.clone(),
    ] {
        let f = Rc::clone(&sync_fn);
        row.connect_selected_notify(move |_| f());
    }
    for row in [
        wheel_size_row.clone(),
        wheel_opacity_row.clone(),
        hold_delay_row.clone(),
    ] {
        let f = Rc::clone(&sync_fn);
        row.connect_value_notify(move |_| f());
    }
    for row in [
        sticky_keys_row.clone(),
        conversion_enabled_row.clone(),
        tools_enabled_row.clone(),
        actions_enabled_row.clone(),
    ] {
        let f = Rc::clone(&sync_fn);
        row.connect_active_notify(move |_| f());
    }
    {
        let f = Rc::clone(&sync_fn);
        shortcut_wheel_row.connect_changed(move |_| f());
    }
    {
        let f = Rc::clone(&sync_fn);
        shortcut_open_row.connect_changed(move |_| f());
    }
    {
        let f = Rc::clone(&sync_fn);
        shortcut_repeat_row.connect_changed(move |_| f());
    }
    {
        let f = Rc::clone(&sync_fn);
        shortcut_settings_row.connect_changed(move |_| f());
    }
    {
        let f = Rc::clone(&sync_fn);
        shortcut_cancel_row.connect_changed(move |_| f());
    }
    {
        let f = Rc::clone(&sync_fn);
        output_dir_row.connect_changed(move |_| f());
    }
    {
        let f = Rc::clone(&sync_fn);
        collision_row.connect_selected_notify(move |_| f());
    }
    {
        let f = Rc::clone(&sync_fn);
        compression_row.connect_selected_notify(move |_| f());
    }
    {
        let f = Rc::clone(&sync_fn);
        concurrency_adj.connect_value_changed(move |_| f());
    }
    {
        let f = Rc::clone(&sync_fn);
        history_row.connect_active_notify(move |_| f());
    }
    {
        let f = Rc::clone(&sync_fn);
        history_limit_adj.connect_value_changed(move |_| f());
    }
    {
        let f = Rc::clone(&sync_fn);
        notifications_row.connect_active_notify(move |_| f());
    }
    {
        let f = Rc::clone(&sync_fn);
        autostart_row.connect_active_notify(move |_| f());
    }
    {
        let f = Rc::clone(&sync_fn);
        select_hold_row.connect_active_notify(move |_| f());
    }
    {
        let f = Rc::clone(&sync_fn);
        drag_trigger_row.connect_active_notify(move |_| f());
    }
    {
        let f = Rc::clone(&sync_fn);
        drag_distance_row.connect_value_notify(move |_| f());
    }
    {
        let f = Rc::clone(&sync_fn);
        drag_hover_row.connect_value_notify(move |_| f());
    }
    {
        let f = Rc::clone(&sync_fn);
        tray_pause_row.connect_active_notify(move |_| f());
    }

    {
        let widgets = Rc::clone(&widgets);
        let f = Rc::clone(&sync_fn);
        let reset_switches = action_switches.clone();
        reset_btn.connect_clicked(move |_| {
            let defaults = Settings::default();
            widgets.theme_row.set_selected(0);
            widgets
                .accent_row
                .set_rgba(&hex_to_rgba(defaults.accent_color));
            widgets
                .text_color_row
                .set_rgba(&hex_to_rgba(defaults.text_color));
            widgets
                .animations_row
                .set_active(defaults.animations_enabled);
            widgets.wheel_mode_row.set_selected(0);
            widgets.conversion_modifier_row.set_selected(0);
            widgets.tools_modifier_row.set_selected(1);
            widgets.actions_modifier_row.set_selected(2);
            widgets.wheel_size_row.set_value(defaults.wheel_size as f64);
            widgets.wheel_opacity_row.set_value(defaults.wheel_opacity);
            widgets
                .hold_delay_row
                .set_value(defaults.hold_delay_ms as f64);
            widgets
                .sticky_keys_row
                .set_active(defaults.sticky_keys_mode);
            widgets
                .conversion_enabled_row
                .set_active(defaults.conversion_enabled);
            widgets.tools_enabled_row.set_active(defaults.tools_enabled);
            widgets
                .actions_enabled_row
                .set_active(defaults.actions_enabled);
            widgets.shortcut_wheel_row.set_text("space");
            widgets.shortcut_open_row.set_text("<Ctrl>o");
            widgets.shortcut_repeat_row.set_text("<Ctrl>r");
            widgets.shortcut_settings_row.set_text("<Ctrl>comma");
            widgets.shortcut_cancel_row.set_text("Escape");
            widgets.output_dir_row.set_text("");
            for (_, row) in &reset_switches {
                row.set_active(true);
            }
            widgets.collision_row.set_selected(0);
            widgets.compression_row.set_selected(1);
            widgets
                .concurrency_row
                .set_value(defaults.concurrency as f64);
            widgets.history_row.set_active(defaults.history_enabled);
            widgets
                .history_limit_row
                .set_value(defaults.history_limit as f64);
            widgets
                .notifications_row
                .set_active(defaults.notifications_enabled);
            widgets.autostart_row.set_active(defaults.autostart_enabled);
            widgets
                .select_hold_row
                .set_active(defaults.select_hold_enabled);
            widgets
                .drag_trigger_row
                .set_active(defaults.drag_trigger_enabled);
            widgets
                .drag_distance_row
                .set_value(defaults.drag_distance_threshold_px as f64);
            widgets
                .drag_hover_row
                .set_value(defaults.drag_hover_delay_ms as f64);
            widgets.tray_pause_row.set_active(defaults.triggers_paused);
            f();
        });
    }

    // ── Save Button ─────────────────────────────────────────────────
    {
        let state = Rc::clone(&state);
        let saved = Rc::clone(&saved);
        let on_save = Rc::clone(&on_save);
        let win = window.clone();
        save_btn.connect_clicked(move |_| {
            let s = state.borrow();
            if s.is_valid
                && let Ok(settings) = s.to_settings()
            {
                saved.set(true);
                on_save(settings);
                win.close();
            }
        });
    }

    // ── Close Request (Escape / WM close) ───────────────────────────
    {
        let original = original_for_cancel;
        let provider = css_provider.clone();
        let saved = Rc::clone(&saved);
        window.connect_close_request(move |_| {
            if !saved.get() {
                restore_preview(&original, &provider);
            }
            gtk::glib::Propagation::Proceed
        });
    }

    // Initial validation and preview application
    (sync_fn)();

    // Present preferences dialog
    window.present();
}

// ── Tests ───────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    fn descendants(root: &gtk::Widget, out: &mut Vec<gtk::Widget>) {
        let mut child = root.first_child();
        while let Some(c) = child {
            out.push(c.clone());
            descendants(&c, out);
            child = c.next_sibling();
        }
    }

    fn find<W: IsA<gtk::Widget>>(root: &gtk::Widget, pred: impl Fn(&W) -> bool) -> W {
        let mut all = Vec::new();
        descendants(root, &mut all);
        all.into_iter()
            .filter_map(|w| w.downcast::<W>().ok())
            .find(|w| pred(w))
            .expect("widget present")
    }

    #[test]
    #[ignore = "requires an isolated X11 display (Xvfb)"]
    fn preferences_window_gtk_behavior() {
        use std::time::{Duration, Instant};
        adw::init().expect("GTK/X11 display");
        let app = adw::Application::new(
            Some("dev.entropy.SettingsSmoke"),
            gtk::gio::ApplicationFlags::NON_UNIQUE,
        );
        app.register(None::<&gtk::gio::Cancellable>)
            .expect("register");
        let parent = adw::ApplicationWindow::builder().application(&app).build();
        let settle = |ms: u64| {
            let ctx = gtk::glib::MainContext::default();
            let end = Instant::now() + Duration::from_millis(ms);
            while Instant::now() < end {
                while ctx.iteration(false) {}
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        let saved: Rc<RefCell<Vec<Settings>>> = Rc::default();
        let open = |current: Settings| -> adw::PreferencesWindow {
            let sink = Rc::clone(&saved);
            present_settings(&parent, current, move |s| sink.borrow_mut().push(s));
            settle(800);
            gtk::Window::list_toplevels()
                .into_iter()
                .filter_map(|w| w.downcast::<adw::PreferencesWindow>().ok())
                .find(|w| w.is_visible())
                .expect("preferences window")
        };
        let button = |win: &adw::PreferencesWindow, label: &str| -> gtk::Button {
            find(win.upcast_ref(), |b: &gtk::Button| {
                b.label().as_deref() == Some(label)
            })
        };
        let wheel_size = |win: &adw::PreferencesWindow| -> adw::SpinRow {
            find(win.upcast_ref(), |r: &adw::SpinRow| {
                r.title() == "Wheel size"
            })
        };

        let custom = Settings {
            wheel_size: Settings::default().wheel_size + 40,
            ..Settings::default()
        };

        // Header layout: labels untruncated, interactive controls non-overlapping.
        let win = open(custom.clone());
        let header: adw::HeaderBar = find(win.upcast_ref(), |_: &adw::HeaderBar| true);
        let hw: &gtk::Widget = header.upcast_ref();
        let mut items = Vec::new();
        descendants(hw, &mut items);
        settle(300);
        for label in items.iter().filter_map(|w| w.downcast_ref::<gtk::Label>()) {
            if label.is_mapped() && !label.text().is_empty() {
                // Allocation excludes CSS padding; compare the text itself.
                let (text_width, _) = label.layout().pixel_size();
                assert!(
                    label.width() >= text_width,
                    "header label {:?} truncated: {} < {text_width}",
                    label.text(),
                    label.width()
                );
            }
        }
        let rects: Vec<gtk::graphene::Rect> = items
            .iter()
            .filter(|w| w.is_mapped() && (w.is::<gtk::Button>() || w.is::<gtk::ToggleButton>()))
            .filter_map(|w| w.compute_bounds(hw))
            .collect();
        assert!(rects.len() >= 2, "header controls mapped");
        for (i, a) in rects.iter().enumerate() {
            for b in &rects[i + 1..] {
                let overlap = a
                    .intersection(b)
                    .is_some_and(|r| r.width() > 0.5 && r.height() > 0.5);
                let nested = a.contains_rect(b) || b.contains_rect(a);
                assert!(!overlap || nested, "header controls overlap: {a:?} {b:?}");
            }
        }

        // Change a value, then close without saving: no callback.
        wheel_size(&win).set_value(f64::from(custom.wheel_size + 20));
        settle(100);
        win.close();
        settle(300);
        assert!(!win.is_visible());
        assert!(saved.borrow().is_empty(), "cancel must not save");

        // Low-contrast colors on a Light surface block Save.
        let win = open(Settings {
            theme: ThemeMode::Light,
            ..custom.clone()
        });
        let white = gtk::gdk::RGBA::new(1.0, 1.0, 1.0, 1.0);
        let mut pickers = Vec::new();
        descendants(win.upcast_ref(), &mut pickers);
        for picker in pickers
            .iter()
            .filter_map(|w| w.downcast_ref::<gtk::ColorDialogButton>())
        {
            picker.set_rgba(&white);
        }
        settle(100);
        let save = button(&win, "Save");
        assert!(!save.is_sensitive(), "invalid input must disable Save");
        save.emit_clicked();
        settle(100);
        assert!(saved.borrow().is_empty());

        // Reset + Save yields valid defaults exactly once.
        button(&win, "Reset All Settings").emit_clicked();
        settle(100);
        assert!(save.is_sensitive());
        save.emit_clicked();
        settle(300);
        assert!(!win.is_visible());
        {
            let saved = saved.borrow();
            assert_eq!(saved.len(), 1, "exactly one save callback");
            let defaults = Settings::default();
            assert_eq!(saved[0].wheel_size, defaults.wheel_size);
            assert_eq!(saved[0].accent_color, defaults.accent_color);
            assert!(
                saved[0].validate().is_empty(),
                "saved settings must validate"
            );
        }

        // Turning off an action for Images saves it as hidden for Images only.
        let win = open(custom.clone());
        let row: adw::SwitchRow = find(win.upcast_ref(), |r: &adw::SwitchRow| {
            r.title() == "Copy" && r.subtitle().is_some_and(|s| s == "Actions")
        });
        row.set_active(false);
        settle(100);
        button(&win, "Save").emit_clicked();
        settle(300);
        let saved = saved.borrow();
        assert_eq!(saved.len(), 2);
        assert_eq!(
            saved[1].hidden_wheel_actions,
            vec![HiddenWheelAction {
                kind: FileKind::Image,
                action: entropy_core::capabilities::WheelAction::FileAction(
                    entropy_core::capabilities::FileManagementAction::Copy
                ),
            }]
        );
    }

    #[test]
    fn parse_hex_colors() {
        assert_eq!(
            HexColor::parse("#FFFFFF"),
            Some(HexColor {
                r: 255,
                g: 255,
                b: 255
            })
        );
        assert_eq!(
            HexColor::parse("#3157D5"),
            Some(HexColor {
                r: 0x31,
                g: 0x57,
                b: 0xD5
            })
        );
        assert_eq!(
            HexColor::parse("#171A23"),
            Some(HexColor {
                r: 0x17,
                g: 0x1A,
                b: 0x23
            })
        );
        assert!(HexColor::parse("").is_none());
        assert!(HexColor::parse("nothex").is_none());
        assert!(HexColor::parse("#12345").is_none());
    }

    #[test]
    fn contrast_calculation() {
        let white = HexColor {
            r: 255,
            g: 255,
            b: 255,
        };
        let black = HexColor { r: 0, g: 0, b: 0 };
        let ratio = white.contrast_ratio(&black);
        assert!((ratio - 21.0).abs() < 0.1);

        let same = HexColor {
            r: 0x31,
            g: 0x57,
            b: 0xD5,
        };
        assert!((same.contrast_ratio(&same) - 1.0).abs() < 0.01);
    }

    #[test]
    fn roundtrip_settings_through_state() {
        let mut shortcuts: HashMap<String, String> = HashMap::new();
        shortcuts.insert("wheel".into(), "<Alt>w".into());
        shortcuts.insert("open".into(), "<Control>o".into());
        shortcuts.insert("repeat".into(), "<Control>r".into());
        shortcuts.insert("settings".into(), "<Control>comma".into());
        shortcuts.insert("cancel".into(), "Escape".into());
        shortcuts.insert("quit".into(), "<Control>q".into());

        let original = Settings {
            theme: ThemeMode::Dark,
            accent_color: HexColor {
                r: 0x6D,
                g: 0x8B,
                b: 0xFF,
            },
            text_color: HexColor {
                r: 0xF5,
                g: 0xF6,
                b: 0xFA,
            },
            wheel_mode: WheelMode::Toggle,
            shortcuts,
            output_directory: "/tmp/processed".into(),
            collision_policy: CollisionPolicy::Skip,
            compression_preset: CompressionPreset::Max,
            concurrency: 8,
            animations_enabled: false,
            history_enabled: false,
            history_limit: 50_000,
            notifications_enabled: false,
            ..Settings::default()
        };

        let state = SettingsState::from_settings(&original);
        let recovered = state.to_settings().expect("conversion to Settings");

        assert_eq!(recovered.theme, original.theme);
        assert_eq!(recovered.accent_color, original.accent_color);
        assert_eq!(recovered.text_color, original.text_color);
        assert_eq!(recovered.wheel_mode, original.wheel_mode);
        assert_eq!(recovered.shortcuts, original.shortcuts);
        assert_eq!(recovered.output_directory, original.output_directory);
        assert_eq!(recovered.collision_policy, original.collision_policy);
        assert_eq!(recovered.compression_preset, original.compression_preset);
        assert_eq!(recovered.concurrency, original.concurrency);
        assert_eq!(recovered.animations_enabled, original.animations_enabled);
        assert_eq!(recovered.history_enabled, original.history_enabled);
        assert_eq!(recovered.history_limit, original.history_limit);
        assert_eq!(
            recovered.notifications_enabled,
            original.notifications_enabled
        );
    }

    #[test]
    fn validation_accepts_valid_settings() {
        let mut shortcuts: HashMap<String, String> = HashMap::new();
        shortcuts.insert("wheel".into(), "<Alt>w".into());
        shortcuts.insert("open".into(), "<Control>o".into());
        shortcuts.insert("repeat".into(), "<Control>r".into());
        shortcuts.insert("settings".into(), "<Control>comma".into());
        shortcuts.insert("cancel".into(), "Escape".into());

        let valid = Settings {
            theme: ThemeMode::Dark,
            accent_color: HexColor {
                r: 0x6D,
                g: 0x8B,
                b: 0xFF,
            },
            text_color: HexColor {
                r: 0xF5,
                g: 0xF6,
                b: 0xFA,
            },
            wheel_mode: WheelMode::Hold,
            shortcuts,
            output_directory: String::new(),
            collision_policy: CollisionPolicy::Rename,
            compression_preset: CompressionPreset::Balanced,
            concurrency: 4,
            animations_enabled: true,
            history_enabled: true,
            history_limit: 1000,
            notifications_enabled: true,
            ..Settings::default()
        };

        let mut state = SettingsState::from_settings(&valid);
        assert!(state.validate());
        assert!(state.is_valid);
        assert!(state.accent_error.is_none());
        assert!(state.text_error.is_none());
        assert!(state.shortcut_errors.is_empty());
        assert!(state.concurrency_error.is_none());
        assert!(state.history_limit_error.is_none());
    }

    #[test]
    fn validation_rejects_invalid_hex() {
        let mut shortcuts: HashMap<String, String> = HashMap::new();
        shortcuts.insert("wheel".into(), "space".into());

        let mut state = SettingsState::from_settings(&Settings::default());
        state.accent_color = "not-a-color".into();
        assert!(!state.validate());
        assert!(state.accent_error.is_some());
        assert!(
            state
                .accent_error
                .as_ref()
                .unwrap()
                .contains("valid hex code")
        );
    }

    #[test]
    fn validation_rejects_low_contrast_accent() {
        let mut state = SettingsState::from_settings(&Settings::default());
        state.theme = ThemeMode::Light;
        // Near-surface color (#F7F8FC) → contrast near 1.0 < 3.0
        state.accent_color = "#F6F7FB".into();
        assert!(!state.validate());
        assert!(state.accent_error.is_some());
        assert!(state.accent_error.as_ref().unwrap().contains("below 3.0:1"));
    }

    #[test]
    fn validation_rejects_low_contrast_text() {
        let mut state = SettingsState::from_settings(&Settings::default());
        state.theme = ThemeMode::Light;
        // Very light text on light surface → contrast < 4.5
        state.text_color = "#E0E0E0".into();
        assert!(!state.validate());
        assert!(state.text_error.is_some());
        assert!(state.text_error.as_ref().unwrap().contains("below 4.5:1"));
    }

    #[test]
    fn validation_system_theme_ignores_stored_custom_colors() {
        let mut state = SettingsState::from_settings(&Settings::default());
        assert_eq!(state.theme, ThemeMode::System);
        state.accent_color = "#F6F7FB".into();
        state.text_color = "#E0E0E0".into();
        assert!(state.validate());
        assert!(state.accent_error.is_none());
        assert!(state.text_error.is_none());
    }

    #[test]
    fn validation_rejects_duplicate_shortcuts() {
        let mut state = SettingsState::from_settings(&Settings::default());
        state.shortcut_wheel = "<Control>o".into();
        state.shortcut_open = "<Control>o".into();
        assert!(!state.validate());
        assert!(!state.shortcut_errors.is_empty());
        assert!(state.shortcut_errors[0].contains("Open wheel"));
        assert!(state.shortcut_errors[0].contains("Open files"));
    }

    #[test]
    fn validation_rejects_invalid_accelerator() {
        let mut state = SettingsState::from_settings(&Settings::default());
        state.shortcut_wheel = "<InvalidModifiers>xyz".into();
        assert!(!state.validate());
        assert!(!state.shortcut_errors.is_empty());
        assert!(state.shortcut_errors[0].contains("not a valid accelerator"));
    }

    #[test]
    fn validation_rejects_empty_shortcut() {
        let mut state = SettingsState::from_settings(&Settings::default());
        state.shortcut_settings = "".into();
        assert!(!state.validate());
        assert!(!state.shortcut_errors.is_empty());
        assert!(state.shortcut_errors[0].contains("cannot be empty"));
    }

    #[test]
    fn validation_rejects_concurrency_bounds() {
        let mut state = SettingsState::from_settings(&Settings::default());
        state.concurrency = 0;
        assert!(!state.validate());
        assert!(state.concurrency_error.is_some());

        state.concurrency = 65;
        assert!(!state.validate());
        assert!(state.concurrency_error.is_some());
    }

    #[test]
    fn validation_rejects_history_limit_bounds() {
        let mut state = SettingsState::from_settings(&Settings::default());
        state.history_limit = 0;
        assert!(!state.validate());
        assert!(state.history_limit_error.is_some());

        state.history_limit = 100_001;
        assert!(!state.validate());
        assert!(state.history_limit_error.is_some());
    }

    #[test]
    fn deterministic_accelerator_parser() {
        assert!(parse_accelerator("<Ctrl>o").is_some());
        assert!(parse_accelerator("<Control>o").is_some());
        assert_eq!(
            parse_accelerator("<Ctrl>o"),
            parse_accelerator("<Control>o")
        );
        assert_eq!(
            parse_accelerator("<Ctrl><Alt>w"),
            parse_accelerator("<Alt><Ctrl>w")
        );
        assert_eq!(
            parse_accelerator("<Control>comma"),
            parse_accelerator("<Ctrl>,")
        );
        assert!(parse_accelerator("space").is_some());
        assert!(parse_accelerator("Escape").is_some());
        assert_eq!(parse_accelerator("escape"), parse_accelerator("Escape"));
        assert!(parse_accelerator("<Shift><Control>Delete").is_some());

        assert!(parse_accelerator("").is_none());
        assert!(parse_accelerator("<>").is_none());
        assert!(parse_accelerator("<Ctrl>").is_none());
        assert!(parse_accelerator("<InvalidModifier>x").is_none());
        assert!(parse_accelerator("<Ctrl>o<Alt>").is_none());
        assert!(parse_accelerator("Ctrl+O").is_none());
        assert!(parse_accelerator("<Ctrl> o").is_none());
    }
}
