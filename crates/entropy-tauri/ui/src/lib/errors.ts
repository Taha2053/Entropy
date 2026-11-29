import type { JobError, ThemeMode } from "./types";

function messageOf(reason: unknown): string {
  return reason instanceof Error ? reason.message : typeof reason === "string" ? reason : "";
}

export function friendlyError(reason: unknown, fallback: string): string {
  console.error(fallback, reason);
  const message = messageOf(reason);
  if (/another file picker is already open/i.test(message)) return "Close the other file picker and try again.";
  if (/valid UTF-8/i.test(message)) return "Choose a folder with a different name.";
  if (/permission denied|access is denied/i.test(message)) return "Entropy does not have permission to do that.";
  return fallback;
}

export const DUPLICATE_MODIFIER = "Choose a different modifier for each category.";
export const isAutostartPartialFailure = (reason: unknown) =>
  messageOf(reason).startsWith("Settings were saved, but launch at login could not be updated:");

const validationMessages = {
  DuplicateWheelModifier: DUPLICATE_MODIFIER,
  ConcurrencyOutOfRange: "Enter a number from 1 to 64.",
  HistoryLimitOutOfRange: "Enter a number from 1 to 100000.",
  WheelSizeOutOfRange: "Enter a size from 240 to 400 px.",
  WheelOpacityOutOfRange: "Enter an opacity from 65 to 100%.",
  HoldDelayOutOfRange: "Enter a delay from 150 to 1000 ms.",
  DragDistanceThresholdOutOfRange: "Enter a distance from 4 to 64 px.",
  DragHoverDelayOutOfRange: "Enter a delay from 100 to 1000 ms.",
  InvalidColor: "Enter a six-digit hex colour.",
};

export function effectiveTheme(mode: ThemeMode): "light" | "dark" {
  return mode === "system" ? (matchMedia("(prefers-color-scheme: dark)").matches ? "dark" : "light") : mode;
}

export function shortcutIssue(message: string, fallback = "This shortcut could not be applied."): string {
  if (message.includes("shortcut cannot be empty")) return "Enter a shortcut.";
  if (message.includes("not a valid accelerator")) return "Use a shortcut such as Ctrl+O, Alt+W, Space, or Escape (for example, <Ctrl>o).";
  if (message.includes("is bound to both") || message.includes("DuplicateShortcut")) return "This key combination is already used by another shortcut.";
  if (message.includes("cannot be detected by the in-app keyboard layer")) return "Entropy cannot detect this shortcut in the app window.";
  console.error(fallback, message);
  return fallback;
}

export function settingsError(reason: unknown, mode: ThemeMode): string {
  console.error("Could not fully apply settings", reason);
  const message = messageOf(reason);
  if (isAutostartPartialFailure(reason)) return "Settings were saved, but Entropy could not update launch at login.";
  if (message.includes("InsufficientSurfaceContrast") || message.includes("InsufficientContrast")) {
    const theme = effectiveTheme(mode);
    const colour = message.includes('target: "accent"') ? "accent" : "text";
    return `This ${colour} colour is hard to read on the ${theme} theme. Pick a ${theme === "dark" ? "lighter" : "darker"} colour.`;
  }
  for (const [variant, friendly] of Object.entries(validationMessages)) {
    if (message.includes(variant)) return friendly;
  }
  return shortcutIssue(message, "Entropy could not save this setting. Try again.");
}

export type JobIssue = { reason: string; path?: string };

export function jobIssue(error: JobError): JobIssue {
  const [variant, payload] = Object.entries(error)[0] ?? [];
  const fields = payload && typeof payload === "object" ? payload as Record<string, unknown> : {};
  const message = messageOf(fields.message);
  const path = typeof fields.path === "string" ? fields.path : undefined;
  const known: [string, RegExp, string][] = [
    ["InputNotFound", /^input not found: (.+)$/is, "The original file could not be found."],
    ["PermissionDenied", /^permission denied: (.+)$/is, "Entropy does not have permission to access the file."],
    ["OutputCollision", /^output collision at (.+)$/is, "A file with this name already exists in the output folder."],
    ["UnsupportedOperation", /^unsupported operation .*? for (.+)$/is, "This operation does not support the file."],
    ["EngineNotAvailable", /^engine not available/i, "The required processing engine is unavailable."],
    ["EngineFailed", /^engine execution failed/i, "The processing engine could not finish the job."],
    ["ValidationFailed", /^output validation failed/i, "The output file did not pass validation."],
    ["Cancelled", /^operation cancelled/i, "The job was cancelled."],
    ["InvalidRequest", /^invalid request/i, "The job settings could not be used with this file."],
    ["AlreadyCompact", /^(.+) is already well compressed$/is, "This file is already well compressed."],
  ];
  for (const [code, pattern, reason] of known) {
    const match = pattern.exec(message);
    if (variant === code || match) return { reason, path: path ?? match?.[1] };
  }
  return { reason: friendlyError(error, "Entropy could not finish processing this file.") };
}
