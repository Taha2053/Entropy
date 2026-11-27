import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { api, errorMessage } from "@/lib/api";
import { sameShortcuts, withDefaultShortcuts } from "@/lib/shortcuts";
import type { Settings } from "@/lib/types";

/** Pause changes live; shortcut maps are compared by entries, not Rust HashMap wire order. */
const live = (s: Settings): Omit<Settings, "triggers_paused" | "shortcuts"> => {
  const { triggers_paused: _paused, shortcuts: _shortcuts, ...rest } = s;
  return rest;
};
const same = (a: Settings, b: Settings) =>
  sameShortcuts(a.shortcuts, b.shortcuts) && JSON.stringify(live(a)) === JSON.stringify(live(b));

/**
 * Explicit Save / Cancel / Reset over a draft, as in the GTK settings window.
 * Edits never persist on their own; `onPreview` receives the draft so theme and
 * colours can be previewed live, and `null` when the draft is discarded.
 */
export function useSettingsDraft(backend: Settings, onPreview: (draft: Settings | null) => void) {
  const [draft, setDraft] = useState(backend);
  const [error, setError] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  const backendRef = useRef(backend);
  const draftRef = useRef(draft);
  const previewRef = useRef(onPreview);
  previewRef.current = onPreview;
  backendRef.current = backend;
  draftRef.current = draft;

  // A backend change (our own save, or the live pause toggle) replaces the draft unless the
  // user has unsaved edits; those are kept and only the live pause flag follows.
  const previous = useRef(backend);
  useEffect(() => {
    const prior = previous.current;
    previous.current = backend;
    setDraft((d) => (same(d, prior) ? backend : { ...d, triggers_paused: backend.triggers_paused }));
  }, [backend]);

  const dirty = useMemo(() => !same(draft, backend), [draft, backend]);

  useEffect(() => {
    previewRef.current(dirty ? draft : null);
  }, [draft, dirty]);
  // Leaving the window discards the draft, exactly like closing GTK settings without Save.
  useEffect(() => () => previewRef.current(null), []);

  const set = useCallback((patch: Partial<Settings>) => {
    setError(null);
    setDraft((d) => ({ ...d, ...patch }));
  }, []);

  const cancel = useCallback(() => {
    setError(null);
    setDraft(backendRef.current);
  }, []);

  useEffect(() => {
    let disposed = false;
    const subscription = listen("settings:discard", cancel);
    void subscription.catch((reason) => {
      if (!disposed) setError(errorMessage(reason));
    });
    return () => {
      disposed = true;
      void subscription.then((off) => off(), () => undefined);
    };
  }, [cancel]);

  const reset = useCallback(async () => {
    setError(null);
    try {
      const defaults = await api.defaultSettings();
      // As in GTK, Reset restores the five shortcut slots but keeps quit, history and unknown entries.
      setDraft((d) => ({
        ...defaults,
        onboarding_completed: d.onboarding_completed,
        triggers_paused: d.triggers_paused,
        shortcuts: withDefaultShortcuts(d.shortcuts),
      }));
    } catch (e) {
      setError(errorMessage(e));
    }
  }, []);

  const save = useCallback(async () => {
    setSaving(true);
    setError(null);
    try {
      await api.saveSettings({ ...draftRef.current, triggers_paused: backendRef.current.triggers_paused });
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setSaving(false);
    }
  }, []);

  return { draft, dirty, error, saving, set, cancel, reset, save };
}
