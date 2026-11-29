import type { HiddenWheelAction } from "./wheelTypes";

/** Wire types mirroring the Rust commands in crates/entropy-tauri/src/commands.rs (serde output). */

export type ThemeMode = "system" | "light" | "dark";
export type ModifierKey = "shift" | "control" | "alt";
export type WheelMode = "hold" | "toggle";
export type CollisionPolicy = "rename" | "ask" | "skip";
export type CompressionPreset = "fast" | "balanced" | "max";
/** Bundled typefaces: serif is heading-only; body text, controls and the wheel never use serif. */
export type HeadingFont = "serif" | "sans" | "mono";
export type BodyFont = "sans" | "mono";

/** entropy_core::config::Settings. Fields the UI does not edit are carried through untouched. */
export type Settings = {
  theme: ThemeMode;
  accent_color: string;
  text_color: string;
  heading_font: HeadingFont;
  body_font: BodyFont;
  wheel_mode: WheelMode;
  conversion_modifier: ModifierKey;
  tools_modifier: ModifierKey;
  actions_modifier: ModifierKey;
  wheel_size: number;
  wheel_opacity: number;
  hold_delay_ms: number;
  sticky_keys_mode: boolean;
  conversion_enabled: boolean;
  tools_enabled: boolean;
  actions_enabled: boolean;
  autostart_enabled: boolean;
  onboarding_completed: boolean;
  select_hold_enabled: boolean;
  drag_trigger_enabled: boolean;
  drag_distance_threshold_px: number;
  drag_hover_delay_ms: number;
  triggers_paused: boolean;
  shortcuts: Record<string, string>;
  output_directory: string;
  collision_policy: CollisionPolicy;
  compression_preset: CompressionPreset;
  concurrency: number;
  animations_enabled: boolean;
  history_enabled: boolean;
  history_limit: number;
  notifications_enabled: boolean;
  hidden_wheel_actions: HiddenWheelAction[];
};

export type AppInfo = {
  version: string;
  engine_ready: boolean;
  engine_error: string | null;
  paused: boolean;
  platform: string;
  wheel_size: number;
};

/** Mirrors settings_commands::DesktopTriggerStatus (serde snake_case). */
export type DesktopTriggerStatus =
  | "x11_available"
  | "x11_accessibility_unavailable"
  | "windows_available"
  | "windows_unavailable"
  | "unsupported_session";

export type JobStatus = "Pending" | "Running" | "Completed" | "Failed" | "Cancelled";

export type JobProgress = {
  completed_items: number;
  total_items: number;
  fraction: number;
  current_item: string | null;
};

/** Externally tagged serde enum: `{ Variant: payload }`. */
export type JobError = Record<string, unknown>;

export type JobResult = {
  id: string;
  status: JobStatus;
  outputs: string[];
  errors: JobError[];
  duration_ms: number;
  size_delta: number | null;
};

/** Native display-safe events; output strings are labels, never file-opening authority. */
export type ProcessingEvent =
  | { Queued: string }
  | { Progress: [string, JobProgress] }
  | { Finished: JobResult }
  | { History: JobResult[] }
  | { Fatal: string };

/** The five local shortcut slots of `Settings.shortcuts` (crates/entropy-tauri/src/shortcuts.rs). */
export type ShortcutSlot = "wheel" | "open" | "repeat" | "settings" | "cancel";

/** A valid, unambiguous accelerator, pre-parsed natively into DOM key tokens. */
export type ResolvedShortcut = {
  slot: ShortcutSlot;
  accelerator: string;
  ctrl: boolean;
  alt: boolean;
  shift: boolean;
  meta: boolean;
  /** Lowercase `KeyboardEvent.key` values. */
  keys: string[];
  /** `KeyboardEvent.code` values, a fallback for shifted and non-Latin layouts. */
  codes: string[];
};

export type ShortcutIssue = { message: string; slots: ShortcutSlot[] };

export type ShortcutResolution = {
  bound: ResolvedShortcut[];
  errors: ShortcutIssue[];
  notes: ShortcutIssue[];
};

/** Closed set of native intents for a matched shortcut. Settings navigation is in-window only. */
export type LocalShortcut = "open_files" | "open_wheel" | "repeat_last" | "cancel";
