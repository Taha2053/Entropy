import { invoke } from "@tauri-apps/api/core";
import type { AppInfo, DesktopTriggerStatus, LocalShortcut, Settings, ShortcutResolution } from "./types";
import type { ConfigurableWheelItem, FileKind, WheelCategory } from "./wheelTypes";

/** One typed wrapper per Rust command. No fallbacks: a failed call rejects with the backend message. */
export const api = {
  appInfo: () => invoke<AppInfo>("app_info"),
  getSettings: () => invoke<Settings>("get_settings"),
  defaultSettings: () => invoke<Settings>("default_settings"),
  resolveShortcuts: (shortcuts: Settings["shortcuts"]) =>
    invoke<ShortcutResolution>("resolve_shortcuts", { shortcuts }),
  runLocalShortcut: (shortcut: LocalShortcut) => invoke<void>("run_local_shortcut", { shortcut }),
  requestedMainSection: () => invoke<"welcome" | "settings" | null>("requested_main_section"),
  chooseOutputDirectory: () => invoke<string | null>("choose_output_directory"),
  desktopTriggerStatus: () => invoke<DesktopTriggerStatus>("desktop_trigger_status"),
  configurableActions: (kind: FileKind, category: WheelCategory) =>
    invoke<ConfigurableWheelItem[]>("configurable_actions", { kind, category }),
  saveSettings: (settings: Settings) => invoke<void>("save_settings", { settings }),
  setTriggersPaused: (paused: boolean) => invoke<void>("set_triggers_paused", { paused }),
  cancelJob: (id: string) => invoke<void>("cancel_job", { id }),
  cancelAllJobs: () => invoke<void>("cancel_all_jobs"),
  requestHistory: () => invoke<void>("job_history"),
  clearHistory: () => invoke<void>("clear_history"),
  openJobOutput: (id: string, index: number) => invoke<void>("open_job_output", { id, index }),
};

export function errorMessage(error: unknown): string {
  return typeof error === "string" ? error : error instanceof Error ? error.message : String(error);
}
