"use client";

import { useEffect, useState } from "react";

type Theme = "light" | "dark";

/** Explicit choice is stored in localStorage (no cookie); without one the system preference applies. */
export function ThemeToggle() {
  const [theme, setTheme] = useState<Theme | null>(null);

  useEffect(() => {
    const set = document.documentElement.dataset.theme;
    setTheme(set === "light" || set === "dark" ? set : matchMedia("(prefers-color-scheme: light)").matches ? "light" : "dark");
  }, []);

  const next: Theme = theme === "light" ? "dark" : "light";
  return (
    <button
      type="button"
      onClick={() => {
        document.documentElement.dataset.theme = next;
        localStorage.setItem("theme", next);
        setTheme(next);
      }}
      aria-label={`Switch to ${next} theme`}
      className="rounded border border-[var(--line)] px-2 py-1 font-mono text-xs hover:text-[var(--text)]"
    >
      {theme === null ? "theme" : next}
    </button>
  );
}
