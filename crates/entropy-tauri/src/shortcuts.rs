// SPDX-License-Identifier: AGPL-3.0-or-later
//! Local (main-window) application shortcuts.
//!
//! The settings schema is five fixed slots in `Settings::shortcuts`, with the
//! legacy aliases `wheel_toggle` and `open_files`. Accelerators are GTK-style
//! strings (`<Ctrl>o`, `space`, `Escape`). This module is the single parser:
//! it validates edits exactly like the retained GTK settings window, and turns
//! saved accelerators into DOM key tokens the renderer matches synchronously.
//!
//! The renderer never names a path or an operation. `run_local_shortcut` takes a
//! closed intent enum; the files and the repeatable operation are native-owned
//! snapshots, and every use is revalidated against the live filesystem,
//! settings and wheel catalog. Global Shift/Ctrl/Alt hold gestures live in the
//! desktop trigger daemon and are untouched.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use entropy_core::capabilities::{WheelAction, WheelCategory, wheel_items_for_category};
use entropy_core::config::Settings;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager, WebviewWindow};
use tauri_plugin_dialog::DialogExt;

use crate::state::AppState;

// ── Schema ───────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Slot {
    Wheel,
    Open,
    Repeat,
    Settings,
    Cancel,
}

struct SlotSpec {
    slot: Slot,
    /// Label used in validation messages (as in the GTK settings window).
    label: &'static str,
    /// Storage keys in read-priority order; the first is canonical.
    keys: &'static [&'static str],
    default: &'static str,
}

static SLOTS: [SlotSpec; 5] = [
    SlotSpec {
        slot: Slot::Wheel,
        label: "Open wheel",
        keys: &["wheel", "wheel_toggle"],
        default: "space",
    },
    SlotSpec {
        slot: Slot::Open,
        label: "Open files",
        keys: &["open", "open_files"],
        default: "<Ctrl>o",
    },
    SlotSpec {
        slot: Slot::Repeat,
        label: "Repeat last action",
        keys: &["repeat"],
        default: "<Ctrl>r",
    },
    SlotSpec {
        slot: Slot::Settings,
        label: "Settings",
        keys: &["settings"],
        default: "<Ctrl>comma",
    },
    SlotSpec {
        slot: Slot::Cancel,
        label: "Cancel",
        keys: &["cancel"],
        default: "Escape",
    },
];

/// The configured text for a slot: the first stored alias, else the default.
fn slot_text(shortcuts: &HashMap<String, String>, spec: &SlotSpec) -> String {
    spec.keys
        .iter()
        .find_map(|key| shortcuts.get(*key))
        .cloned()
        .unwrap_or_else(|| spec.default.to_owned())
}

/// Stored entries that are not one of the five slots (quit, history, unknown).
fn other_entries(shortcuts: &HashMap<String, String>) -> Vec<(&String, &String)> {
    let mut others: Vec<_> = shortcuts
        .iter()
        .filter(|(key, _)| !SLOTS.iter().any(|spec| spec.keys.contains(&key.as_str())))
        .collect();
    others.sort_by_key(|(key, _)| *key);
    others
}

// ── Accelerator parsing ──────────────────────────────────────────────

const OTHER_HYPER: u8 = 1;
const OTHER_MOD2: u8 = 2;
const OTHER_MOD5: u8 = 4;

/// A parsed accelerator. `Super` and `Meta` are one modifier here: the DOM
/// reports both as `metaKey`, so two bindings differing only in that choice
/// would fire on the same keystroke.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Accel {
    ctrl: bool,
    alt: bool,
    shift: bool,
    meta: bool,
    /// Hyper/Mod2/Mod3/Mod5: valid GTK modifiers a browser cannot observe.
    other: u8,
    /// Alias-normalized key text (lowercase, `comma` becomes `,`).
    key: String,
    /// `KeyboardEvent.key` values (lowercase) this key produces; empty if unknown.
    keys: Vec<String>,
    /// `KeyboardEvent.code` values, a fallback for shifted/non-Latin layouts.
    codes: Vec<String>,
}

impl Accel {
    /// Equality of what the user would have to press.
    fn same_chord(&self, other: &Self) -> bool {
        (self.ctrl, self.alt, self.shift, self.meta, self.other)
            == (other.ctrl, other.alt, other.shift, other.meta, other.other)
            && self.canonical() == other.canonical()
    }

    fn canonical(&self) -> &str {
        self.keys.first().map_or(self.key.as_str(), String::as_str)
    }

    fn matchable(&self) -> bool {
        self.other == 0 && !self.keys.is_empty()
    }
}

fn normalize_key(key: &str) -> String {
    let lower = key.to_ascii_lowercase();
    match lower.as_str() {
        "comma" => ",".to_owned(),
        "period" => ".".to_owned(),
        "slash" => "/".to_owned(),
        "semicolon" => ";".to_owned(),
        "colon" => ":".to_owned(),
        "minus" => "-".to_owned(),
        "plus" => "+".to_owned(),
        "equal" => "=".to_owned(),
        "esc" => "escape".to_owned(),
        _ => lower,
    }
}

/// `KeyboardEvent.key` tokens for a normalized key.
fn dom_keys(key: &str) -> Vec<String> {
    let mut chars = key.chars();
    if let (Some(only), None) = (chars.next(), chars.next()) {
        return vec![only.to_lowercase().collect()];
    }
    let named: &[&str] = match key {
        "space" => &[" "],
        "escape" => &["escape"],
        "return" | "enter" => &["enter"],
        "tab" => &["tab"],
        "backspace" => &["backspace"],
        "delete" | "del" => &["delete"],
        "insert" => &["insert"],
        "home" => &["home"],
        "end" => &["end"],
        "page_up" | "pageup" | "prior" => &["pageup"],
        "page_down" | "pagedown" | "next" => &["pagedown"],
        "up" => &["arrowup"],
        "down" => &["arrowdown"],
        "left" => &["arrowleft"],
        "right" => &["arrowright"],
        "bracketleft" => &["["],
        "bracketright" => &["]"],
        "backslash" => &["\\"],
        "apostrophe" => &["'"],
        "quotedbl" => &["\""],
        "grave" => &["`"],
        "underscore" => &["_"],
        "asterisk" => &["*"],
        "at" => &["@"],
        "numbersign" => &["#"],
        "dollar" => &["$"],
        "percent" => &["%"],
        "ampersand" => &["&"],
        "parenleft" => &["("],
        "parenright" => &[")"],
        "exclam" => &["!"],
        "question" => &["?"],
        "less" => &["<"],
        "greater" => &[">"],
        "bar" => &["|"],
        "braceleft" => &["{"],
        "braceright" => &["}"],
        "asciitilde" => &["~"],
        "asciicircum" => &["^"],
        _ => {
            // F1..F24
            return match key.strip_prefix('f').and_then(|n| n.parse::<u8>().ok()) {
                Some(n) if (1..=24).contains(&n) && !key[1..].starts_with('0') => {
                    vec![key.to_owned()]
                }
                _ => Vec::new(),
            };
        }
    };
    named.iter().map(|token| (*token).to_owned()).collect()
}

/// `KeyboardEvent.code` tokens for single-character keys.
fn dom_codes(key: &str) -> Vec<String> {
    let mut chars = key.chars();
    let (Some(c), None) = (chars.next(), chars.next()) else {
        return Vec::new();
    };
    let code = match c {
        'a'..='z' => format!("Key{}", c.to_ascii_uppercase()),
        '0'..='9' => format!("Digit{c}"),
        ',' => "Comma".to_owned(),
        '.' => "Period".to_owned(),
        '/' => "Slash".to_owned(),
        ';' => "Semicolon".to_owned(),
        '\'' => "Quote".to_owned(),
        '[' => "BracketLeft".to_owned(),
        ']' => "BracketRight".to_owned(),
        '\\' => "Backslash".to_owned(),
        '`' => "Backquote".to_owned(),
        '-' => "Minus".to_owned(),
        '=' => "Equal".to_owned(),
        _ => return Vec::new(),
    };
    vec![code]
}

/// Parse a GTK-style accelerator with the same accept/reject rules as the
/// retained GTK settings window: optional `<Modifier>` prefixes, then one
/// non-empty key that is a single non-control character or `[A-Za-z0-9_]+`.
fn parse_accelerator(text: &str) -> Option<Accel> {
    let mut remainder = text.trim();
    let (mut ctrl, mut alt, mut shift, mut meta, mut other) = (false, false, false, false, 0u8);
    while remainder.starts_with('<') {
        let close = remainder.find('>')?;
        match remainder[1..close].to_ascii_lowercase().as_str() {
            "shift" => shift = true,
            "ctrl" | "control" | "primary" => ctrl = true,
            "alt" | "mod1" => alt = true,
            "super" | "mod4" | "meta" => meta = true,
            "hyper" | "mod3" => other |= OTHER_HYPER,
            "mod2" => other |= OTHER_MOD2,
            "mod5" => other |= OTHER_MOD5,
            _ => return None,
        }
        remainder = &remainder[close + 1..];
    }
    if remainder.is_empty()
        || remainder.contains('<')
        || remainder.contains('>')
        || remainder.chars().any(char::is_whitespace)
    {
        return None;
    }
    if remainder.chars().count() == 1 {
        if remainder.chars().next()?.is_control() {
            return None;
        }
    } else if !remainder
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return None;
    }
    let key = normalize_key(remainder);
    Some(Accel {
        ctrl,
        alt,
        shift,
        meta,
        other,
        keys: dom_keys(&key),
        codes: dom_codes(&key),
        key,
    })
}

// ── Validation ───────────────────────────────────────────────────────

/// One validation message and the slots it concerns.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Issue {
    pub message: String,
    pub slots: Vec<Slot>,
}

struct Entry<'a> {
    spec: &'a SlotSpec,
    text: String,
    parsed: Option<Accel>,
}

struct Analysis<'a> {
    entries: Vec<Entry<'a>>,
    errors: Vec<Issue>,
    conflicted: HashSet<Slot>,
}

fn analyze(shortcuts: &HashMap<String, String>) -> Analysis<'static> {
    let mut errors = Vec::new();
    let mut conflicted = HashSet::new();
    let entries: Vec<Entry<'static>> = SLOTS
        .iter()
        .map(|spec| {
            let text = slot_text(shortcuts, spec).trim().to_owned();
            let parsed = if text.is_empty() {
                errors.push(Issue {
                    message: format!("{}: shortcut cannot be empty", spec.label),
                    slots: vec![spec.slot],
                });
                None
            } else if let Some(parsed) = parse_accelerator(&text) {
                Some(parsed)
            } else {
                errors.push(Issue {
                    message: format!(
                        "{}: \"{text}\" is not a valid accelerator (use format like <Ctrl>o, <Alt>w, Space, Escape)",
                        spec.label
                    ),
                    slots: vec![spec.slot],
                });
                None
            };
            Entry { spec, text, parsed }
        })
        .collect();

    // A pair collides when both parse to the same chord, or, if either does
    // not parse, when the text is identical ignoring ASCII case.
    let collide = |a_text: &str, a: Option<&Accel>, b_text: &str, b: Option<&Accel>| match (a, b) {
        (Some(a), Some(b)) => a.same_chord(b),
        _ => a_text.eq_ignore_ascii_case(b_text),
    };
    for (i, a) in entries.iter().enumerate() {
        for b in &entries[i + 1..] {
            if a.text.is_empty() || b.text.is_empty() {
                continue;
            }
            if collide(&a.text, a.parsed.as_ref(), &b.text, b.parsed.as_ref()) {
                errors.push(Issue {
                    message: format!(
                        "Shortcut \"{}\" is bound to both \"{}\" and \"{}\"",
                        a.text, a.spec.label, b.spec.label
                    ),
                    slots: vec![a.spec.slot, b.spec.slot],
                });
                conflicted.insert(a.spec.slot);
                conflicted.insert(b.spec.slot);
            }
        }
    }
    for entry in &entries {
        if entry.text.is_empty() {
            continue;
        }
        for (name, text) in other_entries(shortcuts) {
            let other_text = text.trim();
            if other_text.is_empty() {
                continue;
            }
            let other = parse_accelerator(other_text);
            if collide(
                &entry.text,
                entry.parsed.as_ref(),
                other_text,
                other.as_ref(),
            ) {
                errors.push(Issue {
                    message: format!(
                        "Shortcut \"{}\" is bound to both \"{}\" and \"{name}\"",
                        entry.text, entry.spec.label
                    ),
                    slots: vec![entry.spec.slot],
                });
                conflicted.insert(entry.spec.slot);
            }
        }
    }
    Analysis {
        entries,
        errors,
        conflicted,
    }
}

/// Edits that change the shortcut map must pass the same checks as the GTK
/// settings window. Returns the joined messages on failure.
pub fn validate(shortcuts: &HashMap<String, String>) -> Result<(), String> {
    let analysis = analyze(shortcuts);
    if analysis.errors.is_empty() {
        Ok(())
    } else {
        Err(analysis
            .errors
            .iter()
            .map(|issue| issue.message.as_str())
            .collect::<Vec<_>>()
            .join("; "))
    }
}

// ── Resolution for the renderer ─────────────────────────────────────

#[derive(Debug, Clone, Serialize)]
pub struct ResolvedShortcut {
    pub slot: Slot,
    /// Trimmed accelerator text, for display.
    pub accelerator: String,
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub meta: bool,
    pub keys: Vec<String>,
    pub codes: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ShortcutResolution {
    /// Slots that are valid, observable in a browser and unambiguous. Nothing
    /// else may fire: an empty, malformed or conflicting binding fails safe.
    pub bound: Vec<ResolvedShortcut>,
    pub errors: Vec<Issue>,
    /// Accepted by the settings schema but not matchable by the local keyboard layer.
    pub notes: Vec<Issue>,
}

pub fn resolve(shortcuts: &HashMap<String, String>) -> ShortcutResolution {
    let analysis = analyze(shortcuts);
    let mut bound = Vec::new();
    let mut notes = Vec::new();
    for entry in &analysis.entries {
        let Some(accel) = &entry.parsed else { continue };
        if !accel.matchable() {
            notes.push(Issue {
                message: format!(
                    "{}: \"{}\" is valid but cannot be detected by the in-app keyboard layer",
                    entry.spec.label, entry.text
                ),
                slots: vec![entry.spec.slot],
            });
            continue;
        }
        if analysis.conflicted.contains(&entry.spec.slot) {
            continue;
        }
        bound.push(ResolvedShortcut {
            slot: entry.spec.slot,
            accelerator: entry.text.clone(),
            ctrl: accel.ctrl,
            alt: accel.alt,
            shift: accel.shift,
            meta: accel.meta,
            keys: accel.keys.clone(),
            codes: accel.codes.clone(),
        });
    }
    ShortcutResolution {
        bound,
        errors: analysis.errors,
        notes,
    }
}

// ── Native-owned snapshots ───────────────────────────────────────────

#[derive(Default)]
struct Last {
    /// Files most recently put on the wheel or executed, with the wheel they belong to.
    selection: Option<(WheelCategory, Arc<[PathBuf]>)>,
    /// Most recently requested operation and exactly the files it was requested for.
    operation: Option<(WheelAction, Arc<[PathBuf]>)>,
}

#[derive(Default)]
pub struct ShortcutState {
    last: Mutex<Last>,
    picking: AtomicBool,
}

impl ShortcutState {
    /// Claim the single native picker slot; `None` while any picker owns it.
    pub(crate) fn claim_picker(&self) -> Option<PickerGuard<'_>> {
        (!self.picking.swap(true, Ordering::AcqRel)).then(|| PickerGuard(&self.picking))
    }

    fn picker_open(&self) -> bool {
        self.picking.load(Ordering::Acquire)
    }
}

fn category_of(action: WheelAction) -> Option<WheelCategory> {
    match action {
        WheelAction::Convert(_) => Some(WheelCategory::Conversion),
        WheelAction::Tool(_) => Some(WheelCategory::ProcessingTools),
        WheelAction::FileAction(_) => Some(WheelCategory::FileActions),
        WheelAction::More => None,
    }
}

fn category_enabled(settings: &Settings, category: WheelCategory) -> bool {
    match category {
        WheelCategory::Conversion => settings.conversion_enabled,
        WheelCategory::ProcessingTools => settings.tools_enabled,
        WheelCategory::FileActions => settings.actions_enabled,
    }
}

/// Remember an explicit launch's files for "Open wheel".
pub fn remember_selection(app: &AppHandle, category: WheelCategory, paths: &[PathBuf]) {
    if paths.is_empty() {
        return;
    }
    if let Some(state) = app.try_state::<ShortcutState>() {
        let mut last = state.last.lock().expect("shortcut snapshot lock");
        let shared = share(&last, paths);
        last.selection = Some((category, shared));
    }
}

/// Remember an executed or requested wheel operation for "Repeat last action".
pub fn remember_operation(app: &AppHandle, action: WheelAction, paths: &[PathBuf]) {
    let Some(category) = category_of(action) else {
        return;
    };
    if paths.is_empty() {
        return;
    }
    if let Some(state) = app.try_state::<ShortcutState>() {
        let mut last = state.last.lock().expect("shortcut snapshot lock");
        let shared = share(&last, paths);
        last.selection = Some((category, Arc::clone(&shared)));
        last.operation = Some((action, shared));
    }
}

/// The remembered allocation when it holds exactly these paths, else the only copy made.
fn share(last: &Last, paths: &[PathBuf]) -> Arc<[PathBuf]> {
    [
        last.selection.as_ref().map(|(_, shared)| shared),
        last.operation.as_ref().map(|(_, shared)| shared),
    ]
    .into_iter()
    .flatten()
    .find(|shared| ***shared == *paths)
    .map_or_else(|| Arc::from(paths), Arc::clone)
}

// ── Commands ─────────────────────────────────────────────────────────

fn require_main(window: &WebviewWindow) -> Result<(), String> {
    if window.label() == "main" {
        Ok(())
    } else {
        Err("shortcut commands require the main window".into())
    }
}

/// Resolve a shortcut map (saved settings to bind keys, or an unsaved draft for
/// inline validation). Pure; reads and changes nothing.
#[tauri::command]
pub fn resolve_shortcuts(
    window: WebviewWindow,
    shortcuts: HashMap<String, String>,
) -> Result<ShortcutResolution, String> {
    require_main(&window)?;
    Ok(resolve(&shortcuts))
}

/// Closed set of intents the renderer may request for a matched local shortcut.
/// "Settings" is plain in-window navigation and needs no native help.
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LocalShortcut {
    OpenFiles,
    OpenWheel,
    RepeatLast,
    Cancel,
}

/// Run blocking picker or filesystem work off the async workers.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(work)
        .await
        .map_err(|error| error.to_string())?
}

#[tauri::command]
pub async fn run_local_shortcut(
    window: WebviewWindow,
    shortcut: LocalShortcut,
) -> Result<(), String> {
    require_main(&window)?;
    let app = window.app_handle().clone();
    // A native picker (files or the settings output folder) is modal: every
    // other shortcut does nothing until it is answered. Open files re-checks
    // atomically when it claims the slot.
    if !matches!(shortcut, LocalShortcut::OpenFiles) && app.state::<ShortcutState>().picker_open() {
        return Ok(());
    }
    match shortcut {
        LocalShortcut::OpenFiles => blocking(move || open_files(&window)).await,
        LocalShortcut::OpenWheel => {
            let snapshot = app
                .state::<ShortcutState>()
                .last
                .lock()
                .expect("shortcut snapshot lock")
                .selection
                .clone();
            match snapshot {
                // Only the launch needs an owned Vec; the remembered allocation stays shared.
                Some((category, paths)) => {
                    crate::startup::queue_overlay(&app, category, paths.to_vec())
                }
                None => blocking(move || open_files(&window)).await,
            }
        }
        LocalShortcut::RepeatLast => blocking(move || repeat_last(&app)).await,
        LocalShortcut::Cancel => {
            crate::discard_and_hide_main(&app);
            Ok(())
        }
    }
}

/// Clears the single-flight flag even if the picker thread unwinds.
pub(crate) struct PickerGuard<'a>(&'a AtomicBool);

impl Drop for PickerGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// Native file picker, then the same explicit standalone wheel queue the CLI uses.
/// Blocks until the user answers; call from a blocking-pool thread only.
fn open_files(window: &WebviewWindow) -> Result<(), String> {
    let app = window.app_handle();
    let state = app.state::<ShortcutState>();
    // One picker at a time; further presses while it is open do nothing.
    let Some(_guard) = state.claim_picker() else {
        return Ok(());
    };
    let picked = window
        .dialog()
        .file()
        .set_title("Select files")
        .blocking_pick_files();
    let Some(picked) = picked else {
        return Ok(());
    };
    let paths = picked
        .into_iter()
        .map(|path| path.into_path().map_err(|error| error.to_string()))
        .collect::<Result<Vec<_>, _>>()?;
    if paths.is_empty() {
        return Ok(());
    }
    crate::startup::queue_overlay(app, WheelCategory::Conversion, paths)
}

/// Whether `action` is offered for `detected` by an enabled wheel under the
/// current settings, i.e. whether the wheel itself would let the user pick it.
fn offered(
    action: WheelAction,
    detected: &[entropy_core::detection::DetectedFile],
    settings: &Settings,
) -> bool {
    [
        WheelCategory::Conversion,
        WheelCategory::ProcessingTools,
        WheelCategory::FileActions,
    ]
    .into_iter()
    .filter(|category| category_enabled(settings, *category))
    .any(|category| {
        wheel_items_for_category(category, detected, &settings.hidden_wheel_actions)
            .iter()
            .any(|item| item.action == action && crate::actions::is_available(item.action))
    })
}

/// Re-run the last operation on its original files through the normal
/// execution path, after revalidating files, settings and availability.
fn repeat_last(app: &AppHandle) -> Result<(), String> {
    let (action, paths) = app
        .state::<ShortcutState>()
        .last
        .lock()
        .expect("shortcut snapshot lock")
        .operation
        .clone()
        .ok_or("There is no previous action to repeat yet")?;
    let detected = entropy_desktop::selection::detect_selection(&paths).map_err(|errors| {
        format!(
            "The files from the last action are no longer readable: {}",
            errors
                .first()
                .map(ToString::to_string)
                .unwrap_or_else(|| "unknown error".into())
        )
    })?;
    if detected.len() != paths.len() {
        return Err("The files from the last action are no longer all readable".into());
    }
    let settings = app.state::<AppState>().settings();
    if !offered(action, &detected, &settings) {
        return Err(
            "The last action is no longer available for these files; check the wheel settings"
                .into(),
        );
    }
    let handle = app.clone();
    app.run_on_main_thread(move || crate::actions::execute(&handle, action, &paths))
        .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(entries: &[(&str, &str)]) -> HashMap<String, String> {
        entries
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    #[test]
    fn picker_slot_is_shared_single_flight_and_released_on_drop() {
        let state = ShortcutState::default();
        assert!(!state.picker_open());
        let first = state.claim_picker().expect("free slot");
        assert!(state.picker_open());
        assert!(state.claim_picker().is_none());
        drop(first);
        assert!(!state.picker_open());
        drop(state.claim_picker().expect("slot released"));
    }

    fn bound(shortcuts: &HashMap<String, String>, slot: Slot) -> Option<ResolvedShortcut> {
        resolve(shortcuts)
            .bound
            .into_iter()
            .find(|entry| entry.slot == slot)
    }

    #[test]
    fn defaults_bind_all_five_slots() {
        let resolution = resolve(&HashMap::new());
        assert!(resolution.errors.is_empty());
        assert_eq!(resolution.bound.len(), 5);
        let open = bound(&HashMap::new(), Slot::Open).unwrap();
        assert!(open.ctrl && !open.alt && !open.shift && !open.meta);
        assert_eq!(open.keys, ["o"]);
        let wheel = bound(&HashMap::new(), Slot::Wheel).unwrap();
        assert_eq!(wheel.keys, [" "]);
        assert!(!wheel.ctrl);
        let settings = bound(&HashMap::new(), Slot::Settings).unwrap();
        assert_eq!(settings.keys, [","]);
        let cancel = bound(&HashMap::new(), Slot::Cancel).unwrap();
        assert_eq!(cancel.keys, ["escape"]);
    }

    #[test]
    fn core_defaults_with_legacy_aliases_are_valid() {
        // entropy_core's own default map uses open_files / wheel_toggle and
        // reserves quit and history.
        let shortcuts = Settings::default().shortcuts;
        assert!(shortcuts.contains_key("wheel_toggle"));
        assert!(validate(&shortcuts).is_ok());
        assert_eq!(bound(&shortcuts, Slot::Wheel).unwrap().accelerator, "space");
        assert_eq!(
            bound(&shortcuts, Slot::Open).unwrap().accelerator,
            "<Ctrl>o"
        );
    }

    #[test]
    fn canonical_key_wins_over_legacy_alias() {
        let shortcuts = map(&[("wheel", "<Alt>w"), ("wheel_toggle", "space")]);
        assert_eq!(
            bound(&shortcuts, Slot::Wheel).unwrap().accelerator,
            "<Alt>w"
        );
    }

    #[test]
    fn modifier_and_key_aliases_conflict() {
        for (a, b) in [
            ("<Ctrl>o", "<Control>O"),
            ("<Primary>comma", "<Ctrl>,"),
            ("<Alt>x", "<Mod1>x"),
            ("<Super>x", "<Meta>x"),
            ("Escape", "esc"),
            ("Return", "Enter"),
        ] {
            let shortcuts = map(&[("open", a), ("repeat", b)]);
            let error = validate(&shortcuts).expect_err(&format!("{a} vs {b}"));
            assert!(error.contains("Open files") && error.contains("Repeat last action"));
            // Ambiguous bindings fail safe: neither fires.
            assert!(bound(&shortcuts, Slot::Open).is_none());
            assert!(bound(&shortcuts, Slot::Repeat).is_none());
        }
    }

    #[test]
    fn distinct_modifiers_do_not_conflict() {
        let shortcuts = map(&[("open", "<Ctrl>o"), ("repeat", "<Ctrl><Shift>o")]);
        assert!(validate(&shortcuts).is_ok());
    }

    #[test]
    fn conflict_with_reserved_or_unknown_entries_is_rejected() {
        let shortcuts = map(&[("open", "<Ctrl>q"), ("quit", "<Control>q")]);
        let error = validate(&shortcuts).unwrap_err();
        assert!(error.contains("\"Open files\" and \"quit\""));
        assert!(bound(&shortcuts, Slot::Open).is_none());
        // Unknown entries are never interpreted, only protected.
        let shortcuts = map(&[("cancel", "F5"), ("future_feature", "f5")]);
        assert!(validate(&shortcuts).is_err());
    }

    #[test]
    fn invalid_and_empty_entries_fail_safe() {
        let shortcuts = map(&[
            ("wheel", "<Bogus>x"),
            ("open", "  "),
            ("repeat", "<Ctrl> r"),
        ]);
        let resolution = resolve(&shortcuts);
        assert_eq!(resolution.errors.len(), 3);
        assert!(
            resolution
                .bound
                .iter()
                .all(|entry| { !matches!(entry.slot, Slot::Wheel | Slot::Open | Slot::Repeat) })
        );
        assert!(validate(&map(&[("wheel", "a-b")])).is_err());
        assert!(validate(&map(&[("wheel", "<Ctrl>")])).is_err());
    }

    #[test]
    fn unobservable_modifiers_are_valid_but_never_bound() {
        let shortcuts = map(&[("open", "<Hyper>o"), ("repeat", "<Ctrl>unknownkey")]);
        let resolution = resolve(&shortcuts);
        assert!(resolution.errors.is_empty());
        assert_eq!(resolution.notes.len(), 2);
        assert!(bound(&shortcuts, Slot::Open).is_none());
        assert!(bound(&shortcuts, Slot::Repeat).is_none());
    }

    #[test]
    fn dom_tokens_cover_named_keys() {
        let resolved = |text: &str| parse_accelerator(text).unwrap();
        assert_eq!(resolved("Page_Up").keys, ["pageup"]);
        assert_eq!(resolved("Left").keys, ["arrowleft"]);
        assert_eq!(resolved("F12").keys, ["f12"]);
        assert!(resolved("F25").keys.is_empty());
        assert!(resolved("F05").keys.is_empty());
        assert_eq!(resolved("bracketleft").keys, ["["]);
        assert_eq!(resolved("<Shift>comma").codes, ["Comma"]);
        assert_eq!(resolved("<Ctrl>É").keys, ["é"]);
    }
}
