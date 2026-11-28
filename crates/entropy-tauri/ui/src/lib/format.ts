import type { ModifierKey } from "./types";

export function basename(path: string): string {
  const parts = path.split(/[\\/]/).filter(Boolean);
  return parts[parts.length - 1] ?? path;
}

export function formatBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  const units = ["KB", "MB", "GB", "TB"];
  let value = bytes / 1024;
  let unit = 0;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit += 1;
  }
  return `${value.toFixed(value < 10 ? 1 : 0)} ${units[unit]}`;
}

export function formatDelta(bytes: number): string {
  return bytes < 0 ? `Saved ${formatBytes(-bytes)}` : bytes > 0 ? `Grew by ${formatBytes(bytes)}` : "No size change";
}

export function formatDuration(ms: number): string {
  return ms < 1000 ? `${ms} ms` : `${(ms / 1000).toFixed(1)} s`;
}

export const MODIFIER_LABEL: Record<ModifierKey, string> = {
  shift: "Shift",
  control: "Ctrl",
  alt: "Alt",
};
