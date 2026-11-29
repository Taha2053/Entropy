import { useEffect, useMemo, useRef, useState } from "react";
import { api } from "@/lib/api";
import { friendlyError } from "@/lib/errors";
import type { Notify } from "./useToasts";
import { matchesShortcut, targetKind } from "@/lib/shortcuts";
import type { LocalShortcut, ResolvedShortcut, Settings, ShortcutResolution, ShortcutSlot } from "@/lib/types";

const INTENT: Record<Exclude<ShortcutSlot, "settings">, LocalShortcut> = {
  wheel: "open_wheel",
  open: "open_files",
  repeat: "repeat_last",
  cancel: "cancel",
};

/**
 * Resolve a shortcut map natively, so the parser and aliases have one owner. Stale answers are
 * dropped. `null` until the first answer, or if the backend refuses.
 */
function useShortcutResolution(shortcuts: Settings["shortcuts"]) {
  const [resolution, setResolution] = useState<{ key: string; value: ShortcutResolution } | null>(null);
  const latest = useRef(shortcuts);
  latest.current = shortcuts;
  // Content, not identity: a new object with the same entries must not re-resolve.
  const key = useMemo(() => JSON.stringify(Object.entries(shortcuts).sort(([a], [b]) => (a < b ? -1 : 1))), [shortcuts]);
  useEffect(() => {
    let current = true;
    void api.resolveShortcuts(latest.current).then(
      (next) => current && setResolution({ key, value: next }),
      (reason) => { if (current) console.error("Could not resolve local shortcuts", reason); },
    );
    return () => {
      current = false;
    };
  }, [key]);
  return resolution?.key === key ? resolution.value : null;
}

/**
 * Local application shortcuts for the main window, from the saved settings. Only the main
 * window's own key events are observed; the global Shift/Ctrl/Alt hold gestures stay native.
 *
 * Plain keys never take over typing or a focused control's own keys (Space on a switch, arrows
 * on tabs): text fields receive nothing except that the Cancel key leaves the field first.
 * Native code owns the files and the operation; this only sends a closed intent.
 */
export function useLocalShortcuts(
  saved: Settings["shortcuts"],
  onSettings: () => void,
  notify: Notify,
) {
  const resolution = useShortcutResolution(saved);
  const bound = resolution?.bound;
  const handlers = useRef({ onSettings, notify });
  handlers.current = { onSettings, notify };

  // Physical keys already acted on and not yet released. WebKit can mark a fresh first press as
  // `repeat` when the previous keyup landed in another window, so the flag itself is not trusted:
  // a held key's autorepeat is recognised by this set, which keyup and losing focus both clear.
  const handled = useRef(new Set<string>());

  useEffect(() => {
    const release = (event: KeyboardEvent) => handled.current.delete(event.code || event.key);
    const releaseAll = () => handled.current.clear();
    const onVisibility = () => document.hidden && releaseAll();
    window.addEventListener("keyup", release);
    window.addEventListener("blur", releaseAll);
    document.addEventListener("visibilitychange", onVisibility);
    return () => {
      window.removeEventListener("keyup", release);
      window.removeEventListener("blur", releaseAll);
      document.removeEventListener("visibilitychange", onVisibility);
    };
  }, []);

  useEffect(() => {
    if (!bound || bound.length === 0) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.defaultPrevented || event.isComposing) return;
      const match: ResolvedShortcut | undefined = bound.find((shortcut) => matchesShortcut(event, shortcut));
      if (!match) return;
      const kind = targetKind(event.target);
      const plain = !event.ctrlKey && !event.altKey && !event.metaKey;
      const id = event.code || event.key;
      if (kind === "text") {
        // Escape-style Cancel steps out of the field first, once; it never closes the window mid-edit.
        if (match.slot === "cancel" && plain && event.target instanceof HTMLElement && !handled.current.has(id)) {
          handled.current.add(id);
          event.target.blur();
        }
        return;
      }
      if (kind === "control" && plain && !match.keys.includes("escape")) return;
      // A held key keeps its default suppressed (Ctrl+R reload, Space scroll) but acts only once.
      event.preventDefault();
      if (handled.current.has(id)) return;
      handled.current.add(id);
      if (match.slot === "settings") {
        handlers.current.onSettings();
        return;
      }
      void api.runLocalShortcut(INTENT[match.slot]).catch((reason) => {
        handlers.current.notify(friendlyError(reason, "Entropy could not run this shortcut."), "error");
      });
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [bound]);
  return resolution;
}
