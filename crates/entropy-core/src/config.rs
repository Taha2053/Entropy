// SPDX-License-Identifier: AGPL-3.0-or-later
//! Persistent local TOML configuration for Entropy.
//!
//! [`Settings`] captures every user-visible preference. [`ConfigStore`] owns
//! atomic read/write against a single TOML file with parent-directory creation,
//! same-directory temporary write, `fsync`, atomic rename, and restrictive Unix
//! permissions.

use std::collections::HashMap;
use std::fmt;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::capabilities::HiddenWheelAction;

const MIN_WHEEL_SIZE: u32 = 240;
pub const DEFAULT_WHEEL_SIZE: u32 = 300;
const MAX_WHEEL_SIZE: u32 = 400;

// ---------------------------------------------------------------------------
// Domain enums
// ---------------------------------------------------------------------------

/// Appearance mode selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    System,
    Light,
    Dark,
}

/// Bundled typeface for headings. Serialises as the stable alias name.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HeadingFont {
    /// Instrument Serif (default).
    #[default]
    Serif,
    /// Instrument Sans.
    Sans,
    /// DM Mono.
    Mono,
}

/// Bundled typeface for body text, controls, the selector and the wheel.
/// Serif is intentionally absent: the wheel, selector and buttons never use it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BodyFont {
    /// Instrument Sans (default).
    #[default]
    Sans,
    /// DM Mono.
    Mono,
}

/// Wheel activation style.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WheelMode {
    /// Press-hold to open, release to commit.
    Hold,
    /// Click or shortcut to toggle; click/Enter commits.
    Toggle,
}

/// Modifier assigned to an in-app wheel category.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ModifierKey {
    Shift,
    Control,
    Alt,
}

/// What to do when an output file already exists at the destination.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CollisionPolicy {
    /// Append a numeric suffix: `photo (1).jpg`.
    #[serde(alias = "ask")]
    Rename,
    /// Skip files that would collide.
    Skip,
}

/// Compression effort preset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CompressionPreset {
    Fast,
    Balanced,
    Max,
}

// ---------------------------------------------------------------------------
// Color helpers
// ---------------------------------------------------------------------------

/// An sRGB hex colour validated at parse time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HexColor {
    /// Red channel 0–255.
    pub r: u8,
    /// Green channel 0–255.
    pub g: u8,
    /// Blue channel 0–255.
    pub b: u8,
}

impl HexColor {
    /// Parse a `#RRGGBB` hex string. Returns `None` on any other format.
    pub fn parse(s: &str) -> Option<Self> {
        let s = s.strip_prefix('#')?;
        if s.len() != 6 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let r = u8::from_str_radix(&s[0..2], 16).ok()?;
        let g = u8::from_str_radix(&s[2..4], 16).ok()?;
        let b = u8::from_str_radix(&s[4..6], 16).ok()?;
        Some(Self { r, g, b })
    }

    /// Relative luminance per WCAG 2.x (sRGB linear).
    pub fn relative_luminance(&self) -> f64 {
        fn linearise(c: u8) -> f64 {
            let s = f64::from(c) / 255.0;
            if s <= 0.04045 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            }
        }
        0.2126 * linearise(self.r) + 0.7152 * linearise(self.g) + 0.0722 * linearise(self.b)
    }

    /// WCAG 2.x contrast ratio between two colours, always ≥ 1.
    pub fn contrast_ratio(&self, other: &Self) -> f64 {
        let l1 = self.relative_luminance();
        let l2 = other.relative_luminance();
        let (lighter, darker) = if l1 > l2 { (l1, l2) } else { (l2, l1) };
        (lighter + 0.05) / (darker + 0.05)
    }

    fn to_hex_string(&self) -> String {
        format!("#{:02X}{:02X}{:02X}", self.r, self.g, self.b)
    }
}

impl fmt::Display for HexColor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex_string())
    }
}

impl Serialize for HexColor {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_hex_string())
    }
}

impl<'de> Deserialize<'de> for HexColor {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        Self::parse(&s).ok_or_else(|| serde::de::Error::custom(format!("invalid hex color: {s}")))
    }
}

// ---------------------------------------------------------------------------
// Settings
// ---------------------------------------------------------------------------

/// Complete application configuration.
///
/// Every field has a meaningful default that satisfies accessibility constraints
/// out of the box.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    // -- Appearance --
    pub theme: ThemeMode,
    pub accent_color: HexColor,
    pub text_color: HexColor,
    pub heading_font: HeadingFont,
    pub body_font: BodyFont,

    // -- Wheel --
    pub wheel_mode: WheelMode,
    pub conversion_modifier: ModifierKey,
    pub tools_modifier: ModifierKey,
    pub actions_modifier: ModifierKey,
    /// Wheel diameter in logical pixels (240–400).
    pub wheel_size: u32,
    /// Composite wheel opacity (0.65–1.0).
    pub wheel_opacity: f64,
    /// Hold delay retained for sticky/toggle and future supported integrations.
    pub hold_delay_ms: u32,
    pub sticky_keys_mode: bool,
    pub conversion_enabled: bool,
    pub tools_enabled: bool,
    pub actions_enabled: bool,
    pub autostart_enabled: bool,
    pub onboarding_completed: bool,
    // -- Desktop triggers --
    pub select_hold_enabled: bool,
    pub drag_trigger_enabled: bool,
    pub drag_distance_threshold_px: u32,
    pub drag_hover_delay_ms: u32,
    pub triggers_paused: bool,
    // -- Shortcuts --
    /// Maps logical action names to GTK accelerator strings (e.g. `"<Ctrl>o"`).
    pub shortcuts: HashMap<String, String>,

    // -- Output --
    /// Default output directory. Empty means "beside input".
    pub output_directory: String,
    pub collision_policy: CollisionPolicy,

    // -- Processing --
    pub compression_preset: CompressionPreset,
    /// Maximum parallel jobs (1–64).
    pub concurrency: u32,
    /// Whether to animate wheel transitions.
    pub animations_enabled: bool,

    // -- History & notifications --
    pub history_enabled: bool,
    /// Maximum number of history entries to retain (1–100_000).
    pub history_limit: u32,
    pub notifications_enabled: bool,

    // -- Wheel customization --
    /// Wheel actions hidden per file kind.
    #[serde(deserialize_with = "deserialize_hidden_actions")]
    pub hidden_wheel_actions: Vec<HiddenWheelAction>,
}

/// Cobalt accessible defaults matching the bundled icon and wheel identity.
impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: ThemeMode::System,
            // Cobalt accent with AA contrast on the light surface.
            accent_color: HexColor {
                r: 0x24,
                g: 0x47,
                b: 0xF5,
            },
            // Near-black text on light surfaces.
            text_color: HexColor {
                r: 0x17,
                g: 0x1A,
                b: 0x23,
            },
            heading_font: HeadingFont::Serif,
            body_font: BodyFont::Sans,
            wheel_mode: WheelMode::Hold,
            conversion_modifier: ModifierKey::Shift,
            tools_modifier: ModifierKey::Control,
            actions_modifier: ModifierKey::Alt,
            wheel_size: DEFAULT_WHEEL_SIZE,
            wheel_opacity: 0.96,
            hold_delay_ms: 350,
            sticky_keys_mode: false,
            conversion_enabled: true,
            tools_enabled: true,
            actions_enabled: true,
            autostart_enabled: false,
            onboarding_completed: false,
            select_hold_enabled: true,
            drag_trigger_enabled: true,
            drag_distance_threshold_px: 16,
            drag_hover_delay_ms: 250,
            triggers_paused: false,
            shortcuts: default_shortcuts(),
            output_directory: String::new(),
            collision_policy: CollisionPolicy::Rename,
            compression_preset: CompressionPreset::Balanced,
            concurrency: 4,
            animations_enabled: true,
            history_enabled: true,
            history_limit: 1000,
            notifications_enabled: true,
            hidden_wheel_actions: Vec::new(),
        }
    }
}

fn default_shortcuts() -> HashMap<String, String> {
    let mut m = HashMap::new();
    m.insert("open_files".into(), "<Ctrl>o".into());
    m.insert("settings".into(), "<Ctrl>comma".into());
    m.insert("quit".into(), "<Ctrl>q".into());
    m.insert("wheel_toggle".into(), "space".into());
    m.insert("history".into(), "<Ctrl>h".into());
    m
}

/// Keep valid hidden-action entries; drop any an older or newer build cannot
/// recognize instead of rejecting the whole settings file.
fn deserialize_hidden_actions<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<HiddenWheelAction>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Entry {
        Valid(HiddenWheelAction),
        Unknown(serde::de::IgnoredAny),
    }
    let entries = Vec::<Entry>::deserialize(deserializer)?;
    let mut hidden: Vec<HiddenWheelAction> = Vec::new();
    for entry in entries {
        if let Entry::Valid(h) = entry
            && !hidden.contains(&h)
        {
            hidden.push(h);
        }
    }
    Ok(hidden)
}

// ---------------------------------------------------------------------------
// Validation
// ---------------------------------------------------------------------------

/// Minimum WCAG AA contrast ratio for normal text.
const MIN_CONTRAST_NORMAL: f64 = 4.5;

/// Minimum WCAG AA contrast ratio for large text and UI components.
const MIN_CONTRAST_LARGE: f64 = 3.0;

/// Light theme background surface hex.
pub const LIGHT_SURFACE_HEX: &str = "#F7F8FC";

/// Dark theme background surface hex.
pub const DARK_SURFACE_HEX: &str = "#17191F";

/// A single validation failure.
#[derive(Debug, Clone, PartialEq)]
pub enum ValidationError {
    /// Accent/text contrast ratio is below WCAG AA for normal text.
    InsufficientContrast {
        ratio: f64,
        minimum: f64,
    },
    /// Contrast ratio for a color against the theme surface is insufficient.
    InsufficientSurfaceContrast {
        target: String,
        ratio: f64,
        minimum: f64,
    },
    DuplicateShortcut {
        accelerator: String,
        action_a: String,
        action_b: String,
    },
    /// Concurrency is out of the allowed 1–64 range.
    ConcurrencyOutOfRange {
        value: u32,
    },
    /// History limit is out of the allowed 1–100 000 range.
    HistoryLimitOutOfRange {
        value: u32,
    },
    /// A color string could not be parsed as `#RRGGBB`.
    InvalidColor {
        field: String,
        value: String,
    },
    DuplicateWheelModifier,
    WheelSizeOutOfRange {
        value: u32,
    },
    WheelOpacityOutOfRange {
        value: f64,
    },
    HoldDelayOutOfRange {
        value: u32,
    },
    DragDistanceThresholdOutOfRange {
        value: u32,
    },
    DragHoverDelayOutOfRange {
        value: u32,
    },
}

impl fmt::Display for ValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InsufficientContrast { ratio, minimum } => {
                write!(
                    f,
                    "contrast ratio {ratio:.2}:1 is below required {minimum:.1}:1"
                )
            }
            Self::InsufficientSurfaceContrast {
                target,
                ratio,
                minimum,
            } => {
                write!(
                    f,
                    "{target} contrast ratio {ratio:.2}:1 is below required {minimum:.1}:1"
                )
            }
            Self::DuplicateShortcut {
                accelerator,
                action_a,
                action_b,
            } => {
                write!(
                    f,
                    "shortcut \"{accelerator}\" is bound to both \"{action_a}\" and \"{action_b}\""
                )
            }
            Self::ConcurrencyOutOfRange { value } => {
                write!(f, "concurrency {value} is outside 1–64")
            }
            Self::HistoryLimitOutOfRange { value } => {
                write!(f, "history_limit {value} is outside 1–100000")
            }
            Self::InvalidColor { field, value } => {
                write!(
                    f,
                    "{field} color {value:?} is not a valid #RRGGBB hex string"
                )
            }
            Self::DuplicateWheelModifier => {
                write!(f, "conversion, tools, and actions modifiers must be unique")
            }
            Self::WheelSizeOutOfRange { value } => {
                write!(
                    f,
                    "wheel size {value} is outside {MIN_WHEEL_SIZE}–{MAX_WHEEL_SIZE} logical pixels"
                )
            }
            Self::WheelOpacityOutOfRange { value } => {
                write!(f, "wheel opacity {value} is outside 0.65–1.0")
            }
            Self::HoldDelayOutOfRange { value } => {
                write!(f, "hold delay {value}ms is outside 150–1000ms")
            }
            Self::DragDistanceThresholdOutOfRange { value } => {
                write!(f, "drag distance threshold {value}px is outside 4–64px")
            }
            Self::DragHoverDelayOutOfRange { value } => {
                write!(f, "drag hover delay {value}ms is outside 100–1000ms")
            }
        }
    }
}

impl Settings {
    /// Validate all constraints. Returns the full list of violations so the
    /// settings UI can highlight every problem at once.
    pub fn validate(&self) -> Vec<ValidationError> {
        let mut errs = Vec::new();

        // -- Contrast --
        let surface_hex = match self.theme {
            ThemeMode::Light => Some(LIGHT_SURFACE_HEX),
            ThemeMode::Dark => Some(DARK_SURFACE_HEX),
            ThemeMode::System => None,
        };
        if let Some(surf_hex) = surface_hex
            && let Some(surface) = HexColor::parse(surf_hex)
        {
            let accent_ratio = self.accent_color.contrast_ratio(&surface);
            if accent_ratio < MIN_CONTRAST_LARGE {
                errs.push(ValidationError::InsufficientSurfaceContrast {
                    target: "accent".to_owned(),
                    ratio: accent_ratio,
                    minimum: MIN_CONTRAST_LARGE,
                });
            }
            let text_ratio = self.text_color.contrast_ratio(&surface);
            if text_ratio < MIN_CONTRAST_NORMAL {
                errs.push(ValidationError::InsufficientSurfaceContrast {
                    target: "text".to_owned(),
                    ratio: text_ratio,
                    minimum: MIN_CONTRAST_NORMAL,
                });
            }
        }
        // -- Duplicate shortcuts --
        // Build accelerator → action map, report first collision per key.
        let mut accel_to_action: HashMap<&str, &str> = HashMap::new();
        for (action, accel) in &self.shortcuts {
            if let Some(&prev_action) = accel_to_action.get(accel.as_str()) {
                errs.push(ValidationError::DuplicateShortcut {
                    accelerator: accel.clone(),
                    action_a: prev_action.to_owned(),
                    action_b: action.clone(),
                });
            } else {
                accel_to_action.insert(accel.as_str(), action.as_str());
            }
        }

        // -- Concurrency --
        if self.concurrency < 1 || self.concurrency > 64 {
            errs.push(ValidationError::ConcurrencyOutOfRange {
                value: self.concurrency,
            });
        }

        // -- History limit --
        if self.history_limit < 1 || self.history_limit > 100_000 {
            errs.push(ValidationError::HistoryLimitOutOfRange {
                value: self.history_limit,
            });
        }

        // -- Desktop triggers --
        if !(4..=64).contains(&self.drag_distance_threshold_px) {
            errs.push(ValidationError::DragDistanceThresholdOutOfRange {
                value: self.drag_distance_threshold_px,
            });
        }
        if !(100..=1_000).contains(&self.drag_hover_delay_ms) {
            errs.push(ValidationError::DragHoverDelayOutOfRange {
                value: self.drag_hover_delay_ms,
            });
        }
        if self.conversion_modifier == self.tools_modifier
            || self.conversion_modifier == self.actions_modifier
            || self.tools_modifier == self.actions_modifier
        {
            errs.push(ValidationError::DuplicateWheelModifier);
        }
        if !(MIN_WHEEL_SIZE..=MAX_WHEEL_SIZE).contains(&self.wheel_size) {
            errs.push(ValidationError::WheelSizeOutOfRange {
                value: self.wheel_size,
            });
        }
        if !self.wheel_opacity.is_finite() || !(0.65..=1.0).contains(&self.wheel_opacity) {
            errs.push(ValidationError::WheelOpacityOutOfRange {
                value: self.wheel_opacity,
            });
        }
        if !(150..=1_000).contains(&self.hold_delay_ms) {
            errs.push(ValidationError::HoldDelayOutOfRange {
                value: self.hold_delay_ms,
            });
        }

        errs
    }
}

impl Settings {
    fn reset_invalid_fields(&mut self, reset_fields: &mut Vec<String>) {
        let mut errors = self.validate();
        if errors.is_empty() {
            return;
        }
        let defaults = Self::default();
        macro_rules! reset {
            ($field:ident) => {
                if self.$field != defaults.$field {
                    self.$field.clone_from(&defaults.$field);
                    reset_fields.push(stringify!($field).into());
                }
            };
        }
        while !errors.is_empty() {
            for error in errors {
                match error {
                    ValidationError::InsufficientSurfaceContrast { ref target, .. }
                        if target == "accent" =>
                    {
                        if self.accent_color == defaults.accent_color {
                            reset!(theme);
                        } else {
                            reset!(accent_color);
                        }
                    }
                    ValidationError::InsufficientSurfaceContrast { .. } => {
                        if self.text_color == defaults.text_color {
                            reset!(theme);
                        } else {
                            reset!(text_color);
                        }
                    }
                    ValidationError::DuplicateShortcut { .. } => reset!(shortcuts),
                    ValidationError::ConcurrencyOutOfRange { .. } => reset!(concurrency),
                    ValidationError::HistoryLimitOutOfRange { .. } => reset!(history_limit),
                    ValidationError::WheelSizeOutOfRange { .. } => reset!(wheel_size),
                    ValidationError::WheelOpacityOutOfRange { .. } => reset!(wheel_opacity),
                    ValidationError::HoldDelayOutOfRange { .. } => reset!(hold_delay_ms),
                    ValidationError::DragDistanceThresholdOutOfRange { .. } => {
                        reset!(drag_distance_threshold_px);
                    }
                    ValidationError::DragHoverDelayOutOfRange { .. } => reset!(drag_hover_delay_ms),
                    ValidationError::DuplicateWheelModifier => {
                        self.reset_duplicate_modifiers(&defaults, reset_fields);
                    }
                    ValidationError::InsufficientContrast { .. }
                    | ValidationError::InvalidColor { .. } => unreachable!(),
                }
            }
            errors = self.validate();
        }
    }

    fn reset_duplicate_modifiers(&mut self, defaults: &Self, reset_fields: &mut Vec<String>) {
        let fields = [
            (
                "conversion_modifier",
                &mut self.conversion_modifier,
                defaults.conversion_modifier,
            ),
            (
                "tools_modifier",
                &mut self.tools_modifier,
                defaults.tools_modifier,
            ),
            (
                "actions_modifier",
                &mut self.actions_modifier,
                defaults.actions_modifier,
            ),
        ];
        // A valid rotation may use defaults belonging to other categories.
        // Try each subset so recovery keeps as many custom modifiers as possible.
        let (_, chosen) = (0u8..8)
            .filter_map(|mask| {
                let values = std::array::from_fn(|i| {
                    let (_, current, default) = &fields[i];
                    if mask & (1 << i) == 0 {
                        **current
                    } else {
                        *default
                    }
                });
                let [conversion, tools, actions] = values;
                (conversion != tools && conversion != actions && tools != actions)
                    .then_some((mask.count_ones(), values))
            })
            .min_by_key(|(count, _)| *count)
            .expect("default modifiers are unique");
        for ((name, current, _), value) in fields.into_iter().zip(chosen) {
            if *current != value {
                *current = value;
                reset_fields.push(name.into());
            }
        }
    }
}

/// A settings load, including recovery details only when a file was damaged.
pub struct LoadedSettings {
    pub settings: Settings,
    pub recovery: Option<SettingsRecovery>,
}

/// Details of recovered settings and the attempt to preserve the original bytes.
pub struct SettingsRecovery {
    /// Empty when the file could not be parsed at all.
    pub reset_fields: Vec<String>,
    pub backup: io::Result<PathBuf>,
}

impl fmt::Display for SettingsRecovery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.reset_fields.is_empty() {
            write!(
                f,
                "The settings file could not be read. Defaults are in use."
            )?;
        } else {
            write!(
                f,
                "Some settings could not be read and were reset: {}.",
                self.reset_fields.join(", ")
            )?;
        }
        match &self.backup {
            Ok(path) => write!(f, " A backup was saved as {}.", path.display()),
            Err(error) => write!(
                f,
                " A backup could not be saved: {error}. Saving settings is disabled to protect the original file."
            ),
        }
    }
}

// ---------------------------------------------------------------------------
// Config errors
// ---------------------------------------------------------------------------

/// Errors raised by [`ConfigStore`] operations.
#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("IO error: {0}")]
    Io(#[from] io::Error),

    #[error("Could not read {}: {source}. Defaults are in use, and saving settings is disabled to protect the original file.", path.display())]
    Read {
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    #[error(
        "saving settings is disabled because the original settings file could not be read or backed up"
    )]
    OriginalNotProtected,

    #[error("TOML serialization error: {0}")]
    Serialize(#[from] toml::ser::Error),

    #[error("settings validation failed: {errors:?}")]
    Validation { errors: Vec<ValidationError> },
}

// ---------------------------------------------------------------------------
// ConfigStore
// ---------------------------------------------------------------------------

/// Atomic TOML configuration backed by a single file.
///
/// # File safety
///
/// * Missing file → returns [`Settings::default()`] without a recovery notice.
/// * Malformed settings are recovered only after attempting an owner-only backup
///   of the original. If reading or backing up fails, this store cannot save.
/// * Writes go through a temporary file in the same directory, `fsync`, then
///   atomic rename. On Unix the file is created with mode `0o600`.
pub struct ConfigStore {
    path: PathBuf,
    can_save: Mutex<bool>,
}

impl ConfigStore {
    /// Create a store targeting the given path. The file need not exist yet.
    pub fn at(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            can_save: Mutex::new(true),
        }
    }

    /// Create a store at the platform-conventional location.
    ///
    /// Uses `$XDG_CONFIG_HOME/entropy/settings.toml` via the `directories`
    /// crate, falling back to `~/.config/entropy/settings.toml`.
    pub fn default_location() -> Self {
        let dir = directories::ProjectDirs::from("", "", "entropy")
            .map(|p| p.config_dir().to_owned())
            .unwrap_or_else(|| {
                let mut p = PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/tmp".into()));
                p.push(".config");
                p.push("entropy");
                p
            });
        Self::at(dir.join("settings.toml"))
    }

    /// Path that this store reads and writes.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Read valid settings and reset only unreadable or invalid values.
    /// Recovery never edits the original file.
    pub fn load(&self) -> Result<LoadedSettings, ConfigError> {
        let mut can_save = self.can_save.lock().expect("settings store lock");
        let bytes = match std::fs::read(&self.path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Ok(LoadedSettings {
                    settings: Settings::default(),
                    recovery: None,
                });
            }
            Err(e) => {
                *can_save = false;
                return Err(ConfigError::Read {
                    path: self.path.clone(),
                    source: e,
                });
            }
        };
        let mut reset_fields = Vec::new();
        let decoded = decode_settings(&bytes, &mut reset_fields);
        let malformed = decoded.is_none();
        let mut settings = decoded.unwrap_or_default();
        settings.reset_invalid_fields(&mut reset_fields);
        let recovery = if malformed || !reset_fields.is_empty() {
            reset_fields.sort_unstable();
            reset_fields.dedup();
            let backup = self.backup(&bytes);
            if backup.is_err() {
                *can_save = false;
            }
            Some(SettingsRecovery {
                reset_fields,
                backup,
            })
        } else {
            None
        };
        Ok(LoadedSettings { settings, recovery })
    }

    fn backup(&self, bytes: &[u8]) -> io::Result<PathBuf> {
        let parent = self
            .path
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let mut temporary = TemporaryConfig::create(parent)?;
        temporary.file.write_all(bytes)?;
        temporary.file.sync_all()?;
        let seconds = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        for index in 0..128 {
            let mut name = self.path.as_os_str().to_owned();
            name.push(format!(".bad-{seconds}"));
            if index != 0 {
                name.push(format!("-{index}"));
            }
            let path = PathBuf::from(name);
            // Publish only the complete backup, without replacing a previous backup.
            match std::fs::hard_link(&temporary.path, &path) {
                Ok(()) => {
                    #[cfg(unix)]
                    std::fs::File::open(parent)?.sync_all()?;
                    return Ok(path);
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "could not create a unique settings backup",
        ))
    }

    /// Validate and persist settings atomically.
    ///
    /// 1. Validates all constraints; returns `ConfigError::Validation` on
    ///    failure without writing anything.
    /// 2. Creates parent directories if missing.
    /// 3. Exclusively creates a unique owner-only temporary file beside the target.
    /// 4. Writes and calls `fsync` on that same file descriptor.
    /// 5. Renames the temporary file over the target path.
    pub fn save(&self, settings: &Settings) -> Result<(), ConfigError> {
        let can_save = self.can_save.lock().expect("settings store lock");
        if !*can_save {
            return Err(ConfigError::OriginalNotProtected);
        }
        let errors = settings.validate();
        if !errors.is_empty() {
            return Err(ConfigError::Validation { errors });
        }

        let serialized = toml::to_string_pretty(settings)?;

        // Ensure parent directory exists.
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }

        // Keep the exclusively created descriptor through writing and syncing.
        let parent = self.path.parent().unwrap_or_else(|| Path::new("."));
        let mut temporary = TemporaryConfig::create(parent)?;
        temporary.file.write_all(serialized.as_bytes())?;
        temporary.file.sync_all()?;
        std::fs::rename(&temporary.path, &self.path)?;

        Ok(())
    }
}

fn decode_settings(bytes: &[u8], reset_fields: &mut Vec<String>) -> Option<Settings> {
    let contents = std::str::from_utf8(bytes).ok()?;
    if let Ok(settings) = toml::from_str(contents) {
        return Some(settings);
    }
    let mut table = contents.parse::<toml::Table>().ok()?;
    // Use the same serde attributes and types as a normal load, with the default
    // values for other fields. Validate the merged result to honor interactions.
    table.retain(|key, value| {
        let field = toml::Table::from_iter([(key.to_owned(), value.clone())]);
        let valid = toml::Value::Table(field).try_into::<Settings>().is_ok();
        if !valid {
            reset_fields.push(key.to_owned());
        }
        valid
    });
    Some(
        toml::Value::Table(table)
            .try_into()
            .expect("individually readable settings"),
    )
}

/// A same-directory, exclusively created staging file, removed on failure.
struct TemporaryConfig {
    path: PathBuf,
    file: std::fs::File,
}

impl TemporaryConfig {
    fn create(parent: &Path) -> io::Result<Self> {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        for _ in 0..128 {
            let path = parent.join(format!(".settings.{}.tmp", uuid::Uuid::new_v4()));
            match options.open(&path) {
                Ok(file) => return Ok(Self { path, file }),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "could not create a unique configuration temporary file",
        ))
    }
}

impl Drop for TemporaryConfig {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    // -- HexColor --

    #[test]
    fn hex_parse_valid() {
        let c = HexColor::parse("#2447F5").unwrap();
        assert_eq!(c.r, 0x24);
        assert_eq!(c.g, 0x47);
        assert_eq!(c.b, 0xF5);
    }

    #[test]
    fn hex_parse_lowercase() {
        let c = HexColor::parse("#aabbcc").unwrap();
        assert_eq!(c.r, 0xAA);
        assert_eq!(c.g, 0xBB);
        assert_eq!(c.b, 0xCC);
    }

    #[test]
    fn hex_parse_rejects_short() {
        assert!(HexColor::parse("#FFF").is_none());
    }

    #[test]
    fn hex_parse_rejects_no_hash() {
        assert!(HexColor::parse("3157D5").is_none());
    }

    #[test]
    fn hex_parse_rejects_invalid_chars() {
        assert!(HexColor::parse("#GGHHII").is_none());
    }

    #[test]
    fn hex_display_uppercase() {
        let c = HexColor {
            r: 0x24,
            g: 0x47,
            b: 0xF5,
        };
        assert_eq!(c.to_string(), "#2447F5");
    }

    // -- Contrast --

    #[test]
    fn black_white_contrast() {
        let black = HexColor { r: 0, g: 0, b: 0 };
        let white = HexColor {
            r: 255,
            g: 255,
            b: 255,
        };
        let ratio = black.contrast_ratio(&white);
        // WCAG defines 21:1 for pure black/white.
        assert!((ratio - 21.0).abs() < 0.05, "got {ratio}");
    }

    #[test]
    fn same_color_contrast_is_one() {
        let c = HexColor {
            r: 0x80,
            g: 0x80,
            b: 0x80,
        };
        let ratio = c.contrast_ratio(&c);
        assert!((ratio - 1.0).abs() < 0.001);
    }

    #[test]
    fn default_colors_meet_contrast() {
        let s = Settings::default();
        assert_eq!(s.theme, ThemeMode::System);
        // Default system mode does not validate stored custom colors since system manages colors.
        let errs = s.validate();
        assert!(errs.is_empty(), "default settings must validate: {errs:?}");

        // When applied to Light theme, royal-blue accent (#2447F5) and dark text (#171A23)
        // both meet the contrast requirements on #F7F8FC.
        let light_surf = HexColor::parse(LIGHT_SURFACE_HEX).unwrap();
        assert!(s.accent_color.contrast_ratio(&light_surf) >= MIN_CONTRAST_LARGE);
        assert!(s.text_color.contrast_ratio(&light_surf) >= MIN_CONTRAST_NORMAL);
    }

    // -- Validation: defaults --

    #[test]
    fn defaults_are_valid() {
        assert!(Settings::default().validate().is_empty());
    }

    // -- Validation: contrast --

    #[test]
    fn low_contrast_fails() {
        // Low contrast against Light theme surface (#F7F8FC).
        let light_settings = Settings {
            theme: ThemeMode::Light,
            accent_color: HexColor::parse("#F6F7FB").unwrap(),
            text_color: HexColor::parse("#E0E0E0").unwrap(),
            ..Settings::default()
        };
        let errs = light_settings.validate();
        assert!(errs.iter().any(|e| matches!(
            e,
            ValidationError::InsufficientSurfaceContrast { target, .. } if target == "accent"
        )));
        assert!(errs.iter().any(|e| matches!(
            e,
            ValidationError::InsufficientSurfaceContrast { target, .. } if target == "text"
        )));

        // Low contrast against Dark theme surface (#17191F).
        let dark_settings = Settings {
            theme: ThemeMode::Dark,
            accent_color: HexColor::parse("#181A21").unwrap(),
            text_color: HexColor::parse("#20232A").unwrap(),
            ..Settings::default()
        };
        let dark_errs = dark_settings.validate();
        assert!(dark_errs.iter().any(|e| matches!(
            e,
            ValidationError::InsufficientSurfaceContrast { target, .. } if target == "accent"
        )));
        assert!(dark_errs.iter().any(|e| matches!(
            e,
            ValidationError::InsufficientSurfaceContrast { target, .. } if target == "text"
        )));

        // In System mode, stored custom colors are not applied and thus not rejected.
        let system_settings = Settings {
            theme: ThemeMode::System,
            accent_color: HexColor::parse("#F6F7FB").unwrap(),
            text_color: HexColor::parse("#E0E0E0").unwrap(),
            ..Settings::default()
        };
        assert!(system_settings.validate().is_empty());
    }
    // -- Validation: shortcuts --

    #[test]
    fn duplicate_shortcut_fails() {
        let mut s = Settings::default();
        s.shortcuts.insert("action_a".into(), "<Ctrl>x".into());
        s.shortcuts.insert("action_b".into(), "<Ctrl>x".into());
        let errs = s.validate();
        assert!(
            errs.iter()
                .any(|e| matches!(e, ValidationError::DuplicateShortcut { .. }))
        );
    }

    // -- Validation: concurrency --

    #[test]
    fn concurrency_zero_fails() {
        let s = Settings {
            concurrency: 0,
            ..Settings::default()
        };
        let errs = s.validate();
        assert!(
            errs.iter()
                .any(|e| matches!(e, ValidationError::ConcurrencyOutOfRange { value: 0 }))
        );
    }

    #[test]
    fn concurrency_65_fails() {
        let s = Settings {
            concurrency: 65,
            ..Settings::default()
        };
        let errs = s.validate();
        assert!(
            errs.iter()
                .any(|e| matches!(e, ValidationError::ConcurrencyOutOfRange { value: 65 }))
        );
    }

    #[test]
    fn concurrency_boundary_valid() {
        let mut s = Settings {
            concurrency: 1,
            ..Settings::default()
        };
        assert!(
            !s.validate()
                .iter()
                .any(|e| matches!(e, ValidationError::ConcurrencyOutOfRange { .. }))
        );
        s.concurrency = 64;
        assert!(
            !s.validate()
                .iter()
                .any(|e| matches!(e, ValidationError::ConcurrencyOutOfRange { .. }))
        );
    }

    // -- Validation: history limit --

    #[test]
    fn history_limit_zero_fails() {
        let s = Settings {
            history_limit: 0,
            ..Settings::default()
        };
        let errs = s.validate();
        assert!(
            errs.iter()
                .any(|e| matches!(e, ValidationError::HistoryLimitOutOfRange { .. }))
        );
    }

    #[test]
    fn history_limit_above_max_fails() {
        let s = Settings {
            history_limit: 100_001,
            ..Settings::default()
        };
        let errs = s.validate();
        assert!(
            errs.iter()
                .any(|e| matches!(e, ValidationError::HistoryLimitOutOfRange { .. }))
        );
    }

    // -- Output naming --

    #[test]
    fn legacy_naming_template_key_still_loads() {
        // Outputs are always named `<original>_<action>`; older files that
        // still carry the removed template key must keep loading.
        let loaded: Settings =
            toml::from_str("naming_template = \"{name}_change\"\n").expect("old config");
        assert_eq!(loaded, Settings::default());
    }

    // -- Serde round-trip --

    #[test]
    fn serde_round_trip() {
        let original = Settings::default();
        let toml_str = toml::to_string_pretty(&original).expect("serialize");
        let loaded: Settings = toml::from_str(&toml_str).expect("deserialize");
        assert_eq!(original, loaded);
    }

    #[test]
    fn hidden_wheel_actions_round_trip_and_skip_unknown_entries() {
        use crate::capabilities::{FileManagementAction, WheelAction};
        use crate::detection::FileKind;
        let s = Settings {
            hidden_wheel_actions: vec![HiddenWheelAction {
                kind: FileKind::Image,
                action: WheelAction::FileAction(FileManagementAction::Copy),
            }],
            ..Settings::default()
        };
        let text = toml::to_string_pretty(&s).expect("serialize");
        let loaded: Settings = toml::from_str(&text).expect("deserialize");
        assert_eq!(loaded, s);

        // An entry from another build must not invalidate the whole file.
        let mixed = format!(
            "{text}\n[[hidden_wheel_actions]]\nkind = \"Hologram\"\naction = {{ FileAction = \"Copy\" }}\n"
        );
        let loaded: Settings = toml::from_str(&mixed).expect("tolerant load");
        assert_eq!(loaded.hidden_wheel_actions, s.hidden_wheel_actions);
    }

    #[test]
    fn serde_custom_values_round_trip() {
        let s = Settings {
            theme: ThemeMode::Dark,
            accent_color: HexColor {
                r: 0x00,
                g: 0x00,
                b: 0x00,
            },
            text_color: HexColor {
                r: 0xFF,
                g: 0xFF,
                b: 0xFF,
            },
            wheel_mode: WheelMode::Toggle,
            collision_policy: CollisionPolicy::Skip,
            compression_preset: CompressionPreset::Max,
            concurrency: 8,
            animations_enabled: false,
            history_enabled: false,
            history_limit: 500,
            notifications_enabled: false,
            output_directory: "/tmp/entropy-out".into(),
            ..Settings::default()
        };

        let toml_str = toml::to_string_pretty(&s).expect("serialize");
        let loaded: Settings = toml::from_str(&toml_str).expect("deserialize");
        assert_eq!(s, loaded);
    }

    #[test]
    fn deserialize_missing_fields_uses_defaults() {
        let partial = r#"
theme = "dark"
concurrency = 2
"#;
        let s: Settings = toml::from_str(partial).expect("deserialize partial");
        assert_eq!(s.theme, ThemeMode::Dark);
        assert_eq!(s.concurrency, 2);
        // All other fields should be defaults.
        assert_eq!(s.wheel_mode, WheelMode::Hold);
        assert_eq!(s.collision_policy, CollisionPolicy::Rename);
        assert_eq!(s.compression_preset, CompressionPreset::Balanced);
    }

    #[test]
    fn malformed_toml_returns_parse_error() {
        let bad = "this is not [ valid toml";
        let result = toml::from_str::<Settings>(bad);
        assert!(result.is_err());
    }

    // -- ConfigStore persistence --

    #[test]
    fn store_round_trip() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("settings.toml");
        let store = ConfigStore::at(&path);

        // No file → defaults.
        let loaded = store.load().expect("load missing");
        assert_eq!(loaded.settings, Settings::default());
        assert!(loaded.recovery.is_none());

        // Save and reload.
        store.save(&loaded.settings).expect("save");
        let reloaded = store.load().expect("reload");
        assert_eq!(loaded.settings, reloaded.settings);
        assert!(reloaded.recovery.is_none());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn store_creates_parent_dirs() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("a").join("b").join("settings.toml");
        let store = ConfigStore::at(&path);

        store
            .save(&Settings::default())
            .expect("save with parent creation");
        assert!(path.exists());
    }

    #[test]
    fn store_rejects_invalid_settings() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = ConfigStore::at(dir.path().join("settings.toml"));

        let s = Settings {
            concurrency: 0, // invalid
            ..Settings::default()
        };
        let err = store.save(&s);
        assert!(matches!(err, Err(ConfigError::Validation { .. })));
        // File must not have been created.
        assert!(!store.path().exists());
    }

    #[test]
    fn store_keeps_a_backup_of_malformed_toml() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = ConfigStore::at(dir.path().join("settings.toml"));
        let original = b"not valid [[[ toml";
        std::fs::write(store.path(), original).unwrap();

        let loaded = store.load().unwrap();
        assert_eq!(loaded.settings, Settings::default());
        let recovery = loaded.recovery.unwrap();
        assert!(recovery.reset_fields.is_empty());
        let backup = recovery.backup.unwrap();
        assert_eq!(std::fs::read(store.path()).unwrap(), original);
        assert_eq!(std::fs::read(&backup).unwrap(), original);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);

        store.save(&loaded.settings).unwrap();
        assert!(store.load().unwrap().recovery.is_none());
        assert_eq!(std::fs::read(backup).unwrap(), original);
    }

    #[test]
    fn store_keeps_valid_fields_and_backs_up_invalid_values_once() {
        let dir = tempfile::tempdir().unwrap();
        let store = ConfigStore::at(dir.path().join("settings.toml"));
        let original = br##"
            compression_preset = "future-option"
            concurrency = 64
            accent_color = "#008000"
            text_color = "#FFFFFF"
            theme = "dark"
            future_setting = true
            conversion_modifier = "control"
            tools_modifier = "shift"
        "##;
        std::fs::write(store.path(), original).unwrap();
        let loaded = store.load().unwrap();
        assert_eq!(
            loaded.settings.compression_preset,
            Settings::default().compression_preset
        );
        assert_eq!(loaded.settings.concurrency, 64);
        assert_eq!(
            loaded.settings.accent_color,
            HexColor::parse("#008000").unwrap()
        );
        assert_eq!(loaded.settings.theme, ThemeMode::Dark);
        assert_eq!(loaded.settings.conversion_modifier, ModifierKey::Control);
        assert_eq!(loaded.settings.tools_modifier, ModifierKey::Shift);
        assert!(loaded.settings.validate().is_empty());
        let recovery = loaded.recovery.unwrap();
        assert_eq!(recovery.reset_fields, ["compression_preset"]);
        let backup = recovery.backup.unwrap();
        assert_eq!(backup.parent(), Some(dir.path()));
        assert!(
            backup
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("settings.toml.bad-")
        );
        assert_eq!(std::fs::read(&backup).unwrap(), original);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(backup).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }

    #[test]
    fn store_loads_legacy_ask_as_rename_without_recovery() {
        let dir = tempfile::tempdir().unwrap();
        let store = ConfigStore::at(dir.path().join("settings.toml"));
        std::fs::write(store.path(), r#"collision_policy = "ask""#).unwrap();
        let loaded = store.load().unwrap();
        assert_eq!(loaded.settings.collision_policy, CollisionPolicy::Rename);
        assert!(loaded.recovery.is_none());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
        store.save(&loaded.settings).unwrap();
        let serialized: toml::Table = std::fs::read_to_string(store.path())
            .unwrap()
            .parse()
            .unwrap();
        assert_eq!(serialized["collision_policy"].as_str(), Some("rename"));
    }

    #[test]
    fn store_resets_bad_hex_and_out_of_range_values_individually() {
        let dir = tempfile::tempdir().unwrap();
        let store = ConfigStore::at(dir.path().join("settings.toml"));
        std::fs::write(
            store.path(),
            "accent_color = 'blue'\nconcurrency = 65\nhistory_limit = 10000\nwheel_size = 440\n",
        )
        .unwrap();
        let loaded = store.load().unwrap();
        assert_eq!(
            loaded.settings,
            Settings {
                history_limit: 10_000,
                ..Settings::default()
            }
        );
        assert_eq!(
            loaded.recovery.unwrap().reset_fields,
            ["accent_color", "concurrency", "wheel_size"]
        );
    }

    #[test]
    fn store_refuses_to_save_after_read_failure() {
        let dir = tempfile::tempdir().unwrap();
        let store = ConfigStore::at(dir.path().join("settings.toml"));
        std::fs::create_dir(store.path()).unwrap();
        assert!(matches!(store.load(), Err(ConfigError::Read { .. })));
        assert!(matches!(
            store.save(&Settings::default()),
            Err(ConfigError::OriginalNotProtected)
        ));
    }

    #[test]
    fn store_keeps_previous_backups_and_copies_non_utf8_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let store = ConfigStore::at(dir.path().join("settings.toml"));
        std::fs::write(store.path(), b"theme = 'unknown'").unwrap();
        let first = store.load().unwrap().recovery.unwrap().backup.unwrap();
        let invalid_utf8 = b"\xffnot UTF-8";
        std::fs::write(store.path(), invalid_utf8).unwrap();
        let loaded = store.load().unwrap();
        assert_eq!(loaded.settings, Settings::default());
        let second = loaded.recovery.unwrap().backup.unwrap();
        assert_ne!(first, second);
        assert_eq!(std::fs::read(first).unwrap(), b"theme = 'unknown'");
        assert_eq!(std::fs::read(second).unwrap(), invalid_utf8);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn store_preserves_settings_when_backup_cannot_be_created() {
        let dir = tempfile::tempdir().unwrap();
        // The source name fits, but appending the backup suffix exceeds NAME_MAX.
        let store = ConfigStore::at(dir.path().join("x".repeat(255)));
        let original = b"concurrency = 8\ncompression_preset = 'unknown'\n";
        std::fs::write(store.path(), original).unwrap();
        let loaded = store.load().unwrap();
        assert_eq!(loaded.settings.concurrency, 8);
        assert!(loaded.recovery.unwrap().backup.is_err());
        assert!(matches!(
            store.save(&loaded.settings),
            Err(ConfigError::OriginalNotProtected)
        ));
        assert_eq!(std::fs::read(store.path()).unwrap(), original);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn store_preserves_custom_settings() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = ConfigStore::at(dir.path().join("settings.toml"));

        let s = Settings {
            theme: ThemeMode::Light,
            accent_color: HexColor {
                r: 0x24,
                g: 0x47,
                b: 0xF5,
            },
            text_color: HexColor {
                r: 0x17,
                g: 0x1A,
                b: 0x23,
            },
            wheel_mode: WheelMode::Toggle,
            concurrency: 16,
            history_limit: 50_000,
            ..Settings::default()
        };
        store.save(&s).expect("save custom");
        let loaded = store.load().expect("load custom");
        assert_eq!(s, loaded.settings);
        assert!(loaded.recovery.is_none());
    }

    #[cfg(unix)]
    #[test]
    fn store_sets_restrictive_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("settings.toml");
        let store = ConfigStore::at(&path);

        store.save(&Settings::default()).expect("save");
        let mode = std::fs::metadata(&path).expect("meta").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "file should be owner-only: {mode:o}");
    }

    #[cfg(unix)]
    #[test]
    fn temporary_files_are_private_and_independent_from_creation() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let mut first = TemporaryConfig::create(dir.path()).unwrap();
        let mut second = TemporaryConfig::create(dir.path()).unwrap();
        assert_ne!(first.path, second.path);
        for temporary in [&first, &second] {
            assert_eq!(
                temporary.file.metadata().unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        first.file.write_all(b"first").unwrap();
        second.file.write_all(b"second").unwrap();
        assert_eq!(std::fs::read(&first.path).unwrap(), b"first");
        assert_eq!(std::fs::read(&second.path).unwrap(), b"second");
    }

    #[cfg(unix)]
    #[test]
    fn save_does_not_follow_predictable_temporary_symlinks() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let dir = tempfile::tempdir().unwrap();
        let victim = dir.path().join("unrelated");
        std::fs::write(&victim, b"untouched").unwrap();
        std::fs::set_permissions(&victim, std::fs::Permissions::from_mode(0o640)).unwrap();
        let old_temporary = dir
            .path()
            .join(format!(".settings.{}.tmp", std::process::id()));
        symlink(&victim, &old_temporary).unwrap();
        let store = ConfigStore::at(dir.path().join("settings.toml"));
        store.save(&Settings::default()).unwrap();
        assert_eq!(store.load().unwrap().settings, Settings::default());
        assert_eq!(std::fs::read(&victim).unwrap(), b"untouched");
        assert_eq!(
            std::fs::metadata(&victim).unwrap().permissions().mode() & 0o777,
            0o640
        );
        assert!(
            std::fs::symlink_metadata(old_temporary)
                .unwrap()
                .is_symlink()
        );
    }

    #[test]
    fn concurrent_saves_publish_complete_settings_and_remove_staging() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        let barrier = std::sync::Barrier::new(8);
        std::thread::scope(|scope| {
            for concurrency in 1..=8 {
                let path = &path;
                let barrier = &barrier;
                scope.spawn(move || {
                    let settings = Settings {
                        concurrency,
                        ..Settings::default()
                    };
                    barrier.wait();
                    ConfigStore::at(path).save(&settings).unwrap();
                });
            }
        });
        let loaded = ConfigStore::at(path).load().unwrap().settings;
        assert!((1..=8).contains(&loaded.concurrency));
        assert!(loaded.validate().is_empty());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn failed_save_removes_temporary_file() {
        let dir = tempfile::tempdir().unwrap();
        let destination = dir.path().join("settings.toml");
        std::fs::create_dir(&destination).unwrap();
        assert!(
            ConfigStore::at(destination)
                .save(&Settings::default())
                .is_err()
        );
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn default_location_has_expected_filename() {
        let store = ConfigStore::default_location();
        assert_eq!(
            store.path().file_name().and_then(|n| n.to_str()),
            Some("settings.toml")
        );
    }

    // -- Multiple validation errors --

    #[test]
    fn multiple_errors_reported() {
        let s = Settings {
            theme: ThemeMode::Light,
            concurrency: 0,
            history_limit: 0,
            // Low contrast on light surface (#F7F8FC).
            accent_color: HexColor::parse("#F6F7FB").unwrap(),
            text_color: HexColor::parse("#E0E0E0").unwrap(),
            ..Settings::default()
        };
        let errs = s.validate();
        assert!(
            errs.len() >= 4,
            "expected at least 4 errors, got {}",
            errs.len()
        );
    }

    #[test]
    fn phase_three_wheel_defaults_are_backward_compatible() {
        let loaded: Settings = toml::from_str("wheel_mode = \"toggle\"\n").expect("old config");
        assert_eq!(loaded.conversion_modifier, ModifierKey::Shift);
        assert_eq!(loaded.tools_modifier, ModifierKey::Control);
        assert_eq!(loaded.actions_modifier, ModifierKey::Alt);
        assert_eq!(loaded.wheel_size, 300);
        let explicit: Settings = toml::from_str("wheel_size = 280\n").expect("saved size");
        assert_eq!(explicit.wheel_size, 280, "explicit preference is preserved");
        assert!((loaded.wheel_opacity - 0.96).abs() < f64::EPSILON);
        assert_eq!(loaded.hold_delay_ms, 350);
        assert!(loaded.conversion_enabled);
        assert!(loaded.tools_enabled);
        assert!(loaded.actions_enabled);
        assert!(!loaded.autostart_enabled);
        assert!(!loaded.onboarding_completed);
    }

    #[test]
    fn wheel_preferences_round_trip() {
        let settings = Settings {
            conversion_modifier: ModifierKey::Alt,
            tools_modifier: ModifierKey::Shift,
            actions_modifier: ModifierKey::Control,
            wheel_size: 400,
            wheel_opacity: 0.8,
            hold_delay_ms: 700,
            sticky_keys_mode: true,
            conversion_enabled: false,
            tools_enabled: true,
            actions_enabled: false,
            autostart_enabled: true,
            onboarding_completed: true,
            ..Settings::default()
        };
        let encoded = toml::to_string(&settings).expect("encode");
        let decoded: Settings = toml::from_str(&encoded).expect("decode");
        assert_eq!(decoded, settings);
        assert!(decoded.validate().is_empty());
    }

    #[test]
    fn store_rejects_out_of_range_wheel_edits() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = ConfigStore::at(dir.path().join("settings.toml"));

        let edited = Settings {
            wheel_size: 401,
            ..Settings::default()
        };
        assert!(matches!(
            store.save(&edited),
            Err(ConfigError::Validation { errors })
                if errors == [ValidationError::WheelSizeOutOfRange { value: 401 }]
        ));
    }

    #[test]
    fn desktop_triggers_backward_compatibility_and_round_trip() {
        let legacy = "theme = \"dark\"\nconcurrency = 8\n";
        let loaded: Settings = toml::from_str(legacy).expect("legacy config deserializes");
        assert!(loaded.select_hold_enabled);
        assert!(loaded.drag_trigger_enabled);
        assert_eq!(loaded.drag_distance_threshold_px, 16);
        assert_eq!(loaded.drag_hover_delay_ms, 250);
        assert!(!loaded.triggers_paused);

        let customized = Settings {
            select_hold_enabled: false,
            drag_trigger_enabled: true,
            drag_distance_threshold_px: 32,
            drag_hover_delay_ms: 500,
            triggers_paused: true,
            ..Settings::default()
        };
        let serialized = toml::to_string(&customized).expect("serialize");
        let round_trip: Settings = toml::from_str(&serialized).expect("deserialize");
        assert!(!round_trip.select_hold_enabled);
        assert!(round_trip.drag_trigger_enabled);
        assert_eq!(round_trip.drag_distance_threshold_px, 32);
        assert_eq!(round_trip.drag_hover_delay_ms, 500);
        assert!(round_trip.triggers_paused);
    }

    #[test]
    fn desktop_triggers_validation_bounds() {
        let s = Settings {
            drag_distance_threshold_px: 3,
            drag_hover_delay_ms: 99,
            ..Settings::default()
        };
        let errs = s.validate();
        assert!(errs.contains(&ValidationError::DragDistanceThresholdOutOfRange { value: 3 }));
        assert!(errs.contains(&ValidationError::DragHoverDelayOutOfRange { value: 99 }));

        let s2 = Settings {
            drag_distance_threshold_px: 65,
            drag_hover_delay_ms: 1_001,
            ..Settings::default()
        };
        let errs2 = s2.validate();
        assert!(errs2.contains(&ValidationError::DragDistanceThresholdOutOfRange { value: 65 }));
        assert!(errs2.contains(&ValidationError::DragHoverDelayOutOfRange { value: 1_001 }));
    }

    #[test]
    fn invalid_wheel_preferences_report_each_boundary() {
        let settings = Settings {
            conversion_modifier: ModifierKey::Shift,
            tools_modifier: ModifierKey::Shift,
            wheel_size: 239,
            wheel_opacity: f64::NAN,
            hold_delay_ms: 1_001,
            ..Settings::default()
        };
        let errors = settings.validate();
        assert!(errors.contains(&ValidationError::DuplicateWheelModifier));
        assert!(errors.contains(&ValidationError::WheelSizeOutOfRange { value: 239 }));
        assert!(errors.iter().any(
            |error| matches!(error, ValidationError::WheelOpacityOutOfRange { value } if value.is_nan())
        ));
        assert!(errors.contains(&ValidationError::HoldDelayOutOfRange { value: 1_001 }));
    }

    #[test]
    fn fonts_default_when_absent_and_round_trip() {
        let old: Settings = toml::from_str("theme = \"dark\"\n").unwrap();
        assert_eq!(old.heading_font, HeadingFont::Serif);
        assert_eq!(old.body_font, BodyFont::Sans);
        let custom: Settings =
            toml::from_str("heading_font = \"mono\"\nbody_font = \"mono\"\n").unwrap();
        assert_eq!(custom.heading_font, HeadingFont::Mono);
        assert_eq!(custom.body_font, BodyFont::Mono);
        assert!(toml::from_str::<Settings>("body_font = \"serif\"\n").is_err());
    }
}
