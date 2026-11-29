// Accent shades computed in JS so no surface depends on CSS color-mix
// (the wheel's selected slice rendered black on WebKitGTK with it).

export const DEFAULT_ACCENT = "#2447F5";

type Rgb = [number, number, number];

function parse(hex: string): Rgb {
  const m = /^#?([0-9a-f]{6})$/i.exec(hex.trim());
  const v = parseInt(m ? m[1] : DEFAULT_ACCENT.slice(1), 16);
  return [(v >> 16) & 255, (v >> 8) & 255, v & 255];
}

function hex([r, g, b]: Rgb): string {
  return "#" + [r, g, b].map((c) => Math.round(Math.min(255, Math.max(0, c))).toString(16).padStart(2, "0")).join("").toUpperCase();
}

function mix(a: Rgb, b: Rgb, t: number): Rgb {
  return [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t];
}

function rgba([r, g, b]: Rgb, alpha: number): string {
  return `rgba(${Math.round(r)}, ${Math.round(g)}, ${Math.round(b)}, ${alpha})`;
}

function luminance([r, g, b]: Rgb): number {
  const lin = (c: number) => {
    const s = c / 255;
    return s <= 0.03928 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4;
  };
  return 0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b);
}

export interface AccentShades {
  accent: string;
  hover: string;
  pressed: string;
  soft: string;
  ring: string;
  glow: string;
  shadow: string;
  onAccent: string;
}

export function accentShades(input: string): AccentShades {
  const base = parse(input);
  return {
    accent: hex(base),
    hover: hex(mix(base, [255, 255, 255], 0.08)),
    pressed: hex(mix(base, [0, 0, 0], 0.12)),
    soft: rgba(base, 0.14),
    ring: rgba(base, 0.45),
    glow: rgba(base, 0.55),
    shadow: rgba(base, 0.3),
    onAccent: luminance(base) > 0.6 ? "#111318" : "#FFFFFF",
  };
}

/** Writes the accent custom properties on `el` (default: the root element). */
export function applyAccent(input: string, el: HTMLElement = document.documentElement): void {
  const s = accentShades(input);
  el.style.setProperty("--accent", s.accent);
  el.style.setProperty("--accent-hover", s.hover);
  el.style.setProperty("--accent-pressed", s.pressed);
  el.style.setProperty("--accent-soft", s.soft);
  el.style.setProperty("--accent-ring", s.ring);
  el.style.setProperty("--accent-glow", s.glow);
  el.style.setProperty("--accent-shadow", s.shadow);
  el.style.setProperty("--on-accent", s.onAccent);
}
