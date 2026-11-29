import { useLayoutEffect, useRef, useState } from "react";
import { api } from "@/lib/api";
import { effectiveTheme, friendlyError, isAutostartPartialFailure, settingsError } from "@/lib/errors";
import type { Settings } from "@/lib/types";

type Patch = Partial<Settings> | ((current: Settings) => Partial<Settings>);
type SaveOptions = { pause?: boolean; replaceable?: boolean; onDone?: (ok: boolean) => void };
type Save = SaveOptions & { row: string; patch: Patch };

export type InstantSettings = {
  saved: Settings;
  settings: Settings;
  errors: Partial<Record<string, string>>;
  showError: (row: string, message?: string) => void;
  save: (row: string, patch: Patch, options?: SaveOptions) => void;
  set: <K extends keyof Settings>(field: K, value: Settings[K]) => void;
};

const LIGHT_TEXT = "#171A23";
const DARK_TEXT = "#ECEEF5";

/** Text colour is not user-selectable: every write stores the ink of the effective theme, so a
 * colour left over from older versions can never fail the backend's contrast check. */
function apply(current: Settings, patch: Patch): Settings {
  const fields = typeof patch === "function" ? patch(current) : patch;
  const next = { ...current, ...fields };
  next.text_color = effectiveTheme(next.theme) === "dark" ? DARK_TEXT : LIGHT_TEXT;
  return next;
}

/** Settings writes send a complete record. Queue field patches so a rejected write cannot
 * roll back other rows, and fast changes cannot overwrite a newer set of saved values. */
export function useInstantSettings(backend: Settings): InstantSettings {
  const [saved, setSaved] = useState(backend);
  const [settings, setSettings] = useState(backend);
  const [errors, setErrors] = useState<Partial<Record<string, string>>>({});
  const committed = useRef(backend);
  const pending = useRef<Save[]>([]);
  const running = useRef(false);

  const preview = () => setSettings(pending.current.reduce((value, entry) => apply(value, entry.patch), committed.current));

  useLayoutEffect(() => {
    committed.current = backend;
    setSaved(backend);
    preview();
  }, [backend]);

  const showError = (row: string, message?: string) => setErrors((previous) => {
    if (message === previous[row]) return previous;
    const next = { ...previous };
    if (message === undefined) delete next[row];
    else next[row] = message;
    return next;
  });

  async function drain() {
    running.current = true;
    while (pending.current.length) {
      const entry = pending.current[0];
      const fields = typeof entry.patch === "function" ? entry.patch(committed.current) : entry.patch;
      const next = apply(committed.current, fields);
      let written = false;
      let failure: string | undefined;
      try {
        if (entry.pause) await api.setTriggersPaused(next.triggers_paused);
        else await api.saveSettings(next);
        written = true;
      } catch (reason) {
        written = !entry.pause && isAutostartPartialFailure(reason);
        failure = entry.pause
          ? friendlyError(reason, "Entropy could not change the trigger pause setting.")
          : settingsError(reason, next.theme);
      }
      if (written) {
        committed.current = { ...next, triggers_paused: fields.triggers_paused ?? committed.current.triggers_paused };
        setSaved(committed.current);
      }
      pending.current.shift();
      if (!pending.current.some((later) => later.row === entry.row)) showError(entry.row, failure);
      preview();
      entry.onDone?.(written);
    }
    running.current = false;
  }

  function save(row: string, patch: Patch, options?: SaveOptions) {
    showError(row);
    const queue = pending.current;
    const last = queue.at(-1);
    if (options?.replaceable && last?.replaceable && last.row === row && queue.length > 1) queue.pop();
    queue.push({ row, patch, ...options });
    preview();
    if (!running.current) void drain();
  }

  function set<K extends keyof Settings>(field: K, value: Settings[K]) {
    save(field, { [field]: value }, {
      pause: field === "triggers_paused",
      replaceable: field === "wheel_size" || field === "wheel_opacity" || field === "accent_color" || field === "text_color",
    });
  }

  return { saved, settings, errors, showError, save, set };
}
