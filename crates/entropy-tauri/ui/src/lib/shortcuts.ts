import type { ResolvedShortcut, Settings, ShortcutSlot } from "./types";

type Shortcuts = Settings["shortcuts"];

type SlotSpec = {
  slot: ShortcutSlot;
  label: string;
  /** Storage keys, canonical first. A legacy alias already in the file is kept when the slot is edited. */
  keys: readonly [string, ...string[]];
  default: string;
};

/** Mirrors the schema and defaults of the GTK settings window (crates/entropy-tauri/src/shortcuts.rs). */
export const SHORTCUT_SLOTS: readonly SlotSpec[] = [
  { slot: "wheel", label: "Open wheel", keys: ["wheel", "wheel_toggle"], default: "space" },
  { slot: "open", label: "Open files", keys: ["open", "open_files"], default: "<Ctrl>o" },
  { slot: "repeat", label: "Repeat last action", keys: ["repeat"], default: "<Ctrl>r" },
  { slot: "settings", label: "Settings", keys: ["settings"], default: "<Ctrl>comma" },
  { slot: "cancel", label: "Cancel", keys: ["cancel"], default: "Escape" },
];

const specOf = (slot: ShortcutSlot) => SHORTCUT_SLOTS.find((spec) => spec.slot === slot)!;

const has = (map: Shortcuts, key: string) => Object.prototype.hasOwnProperty.call(map, key);

/** The configured text of a slot: the first stored alias, else the default. */
export function shortcutText(map: Shortcuts, slot: ShortcutSlot): string {
  const spec = specOf(slot);
  const key = spec.keys.find((candidate) => has(map, candidate));
  return key === undefined ? spec.default : map[key];
}

/**
 * Set one slot, leaving every other entry (quit, history, unknown) untouched. As in the GTK
 * window, a stored legacy alias (`wheel_toggle`, `open_files`) stays the storage key, and the
 * text is trimmed.
 */
export function withShortcut(map: Shortcuts, slot: ShortcutSlot, text: string): Shortcuts {
  const spec = specOf(slot);
  const [canonical, ...aliases] = spec.keys;
  const key = aliases.find((alias) => has(map, alias)) ?? canonical;
  const next: Shortcuts = {};
  for (const [name, value] of Object.entries(map)) {
    if (!spec.keys.includes(name)) next[name] = value;
  }
  next[key] = text.trim();
  return next;
}

/** GTK "Reset All Settings": the five slots return to their defaults; other entries stay. */
export function withDefaultShortcuts(map: Shortcuts): Shortcuts {
  let next = map;
  for (const spec of SHORTCUT_SLOTS) {
    if (shortcutText(next, spec.slot) !== spec.default) next = withShortcut(next, spec.slot, spec.default);
  }
  return next;
}

export function sameShortcuts(a: Shortcuts, b: Shortcuts): boolean {
  const left = Object.keys(a);
  return left.length === Object.keys(b).length && left.every((key) => has(b, key) && a[key] === b[key]);
}

/**
 * Whether a keydown is exactly this accelerator. Modifiers must match exactly. Matching is on
 * `event.key`; `event.code` is used only where the layout hides the key: a shifted symbol
 * accelerator, or a non-Latin layout.
 */
export function matchesShortcut(event: KeyboardEvent, shortcut: ResolvedShortcut): boolean {
  // AltGr reports Ctrl+Alt on Windows; it types a character and is not a chord.
  if (event.getModifierState("AltGraph")) return false;
  if (event.ctrlKey !== shortcut.ctrl || event.altKey !== shortcut.alt || event.metaKey !== shortcut.meta) return false;
  const key = event.key.toLowerCase();
  // A symbol such as "+" or "?" already consumed Shift to be produced.
  const symbol = key.length === 1 && !/[a-z0-9]/.test(key);
  if (event.shiftKey !== shortcut.shift && !(event.shiftKey && symbol && !shortcut.shift)) return false;
  if (shortcut.keys.includes(key)) return true;
  const latin = /^[\x00-\x7f]*$/.test(event.key);
  const codeFallback = latin ? shortcut.shift && !event.code.startsWith("Key") : true;
  return codeFallback && shortcut.codes.includes(event.code);
}

export type TargetKind = "text" | "control" | "plain";

const NON_TEXT_INPUTS: Record<string, true | undefined> = {
  checkbox: true, radio: true, button: true, submit: true, reset: true, color: true, range: true, file: true, image: true,
};
const TEXT_ROLES: Record<string, true | undefined> = { textbox: true, searchbox: true, combobox: true, spinbutton: true };
const CONTROL_SELECTOR =
  "button, a[href], summary, input, [role=button], [role=tab], [role=switch], [role=checkbox], [role=radio], [role=menuitem], [role=slider], [role=option]";

/**
 * What the focused element does with keys itself: `text` takes typing (and Escape/chords for
 * editing), `control` acts on Space/Enter/arrows, `plain` is the page.
 */
export function targetKind(target: EventTarget | null): TargetKind {
  if (!(target instanceof HTMLElement)) return "plain";
  if (
    target.isContentEditable ||
    target instanceof HTMLTextAreaElement ||
    target instanceof HTMLSelectElement ||
    (target instanceof HTMLInputElement && !NON_TEXT_INPUTS[target.type]) ||
    TEXT_ROLES[target.getAttribute("role") ?? ""]
  ) {
    return "text";
  }
  return target.closest(CONTROL_SELECTOR) ? "control" : "plain";
}
