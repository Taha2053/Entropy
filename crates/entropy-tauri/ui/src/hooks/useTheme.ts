import { invoke, isTauri } from "@tauri-apps/api/core";
import { useEffect, useLayoutEffect, useState } from "react";
import { applyAccent } from "@/lib/accent";
import { isWindows } from "@/lib/platform";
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
 * Preserve custom text colours; the stock light and dark values follow the effective theme.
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
    applyAccent(settings.accent_color);
  }, [settings.accent_color]);

  useLayoutEffect(() => {
    const root = document.documentElement.style;
    const text = settings.text_color.toUpperCase();
    root.setProperty("--ink", text === "#171A23" || text === "#ECEEF5" ? (dark ? "#ECEEF5" : "#171A23") : settings.text_color);
  }, [dark, settings.text_color]);

  useLayoutEffect(() => {
    const root = document.documentElement.dataset;
    root.headingFont = settings.heading_font;
    root.bodyFont = settings.body_font;
  }, [settings.heading_font, settings.body_font]);

  useLayoutEffect(() => {
    document.documentElement.dataset.motion = settings.animations_enabled ? "full" : "reduced";
  }, [settings.animations_enabled]);
}

type WindowMaterial = "mica" | "none";
let materialRequest: Promise<WindowMaterial> | undefined;

export function useWindowMaterial() {
  useEffect(() => {
    if (!isWindows() || !isTauri()) return;
    materialRequest ??= invoke<string>("window_material").then<WindowMaterial, WindowMaterial>(
      (material) => material === "mica" ? "mica" : "none",
      () => "none",
    );
    let active = true;
    void materialRequest.then((material) => {
      if (active) document.documentElement.dataset.material = material;
    });
    return () => { active = false; };
  }, []);
}
