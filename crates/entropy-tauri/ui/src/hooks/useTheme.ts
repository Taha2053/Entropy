import { useEffect, useLayoutEffect, useState } from "react";
import type { Settings, ThemeMode } from "@/lib/types";
import "@/styles/preferences.css";

const STORAGE_KEY = "entropy-theme";
const DARK_QUERY = "(prefers-color-scheme: dark)";

/**
 * Remember the saved mode for the pre-paint script in index.html. Only an explicit
 * light/dark is stored; "system" clears it so the script follows the OS.
 */
export function cacheThemeMode(mode: ThemeMode) {
  try {
    if (mode === "system") localStorage.removeItem(STORAGE_KEY);
    else localStorage.setItem(STORAGE_KEY, mode);
  } catch {
    /* storage unavailable: the pre-paint script falls back to the OS preference */
  }
}

/**
 * Apply the effective settings (saved, or the unsaved draft being previewed) to the document:
 * light/dark (following the OS live when the mode is "system"), accent and text colour, and the
 * heading/body typeface (data attributes resolved by tokens.css).
 * The text colour applies in both themes; the core's contrast validation decides what can be saved.
 */
export function useAppearance(settings: Settings) {
  const [systemDark, setSystemDark] = useState(() => matchMedia(DARK_QUERY).matches);
  useEffect(() => {
    const query = matchMedia(DARK_QUERY);
    const sync = () => setSystemDark(query.matches);
    query.addEventListener("change", sync);
    return () => query.removeEventListener("change", sync);
  }, []);

  const dark = settings.theme === "dark" || (settings.theme === "system" && systemDark);

  useLayoutEffect(() => {
    document.documentElement.dataset.theme = dark ? "dark" : "light";
  }, [dark]);

  useLayoutEffect(() => {
    const root = document.documentElement.style;
    root.setProperty("--blue", settings.accent_color);
    root.setProperty("--btn-accent", settings.accent_color);
    root.setProperty("--glow-color", settings.accent_color);
    root.setProperty("--glass-accent", settings.accent_color);
    root.setProperty("--focus", settings.accent_color);
    root.setProperty("--ink", settings.text_color);
  }, [settings.accent_color, settings.text_color]);

  useLayoutEffect(() => {
    const root = document.documentElement.dataset;
    root.headingFont = settings.heading_font;
    root.bodyFont = settings.body_font;
  }, [settings.heading_font, settings.body_font]);

  useLayoutEffect(() => {
    document.documentElement.dataset.motion = settings.animations_enabled ? "full" : "reduced";
  }, [settings.animations_enabled]);
}
