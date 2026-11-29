import type { CSSProperties } from "react";

/**
 * Real-pixel layout of the wheel window. Design values live in tokens.css (laid out at the 300 px
 * diameter); here they are multiplied by `unit = size / 300` and rounded to whole px, so text and
 * icons are never zoomed or scaled and every text container sits on a pixel boundary.
 */
const TOKENS = {
  width: "--wl-width", height: "--wl-height", centerY: "--wl-center-y", barGap: "--wl-bar-gap",
  chipGap: "--wl-chip-gap", chipHeight: "--wl-chip-height", chipMax: "--wl-chip-max",
  chipPad: "--wl-chip-pad", chipFont: "--wl-chip-font-size", fontMin: "--wl-font-min",
  badgeFontMin: "--wl-badge-font-min", tooltipPadY: "--wl-tooltip-pad-y", tooltipPadX: "--wl-tooltip-pad-x",
  tooltipRadius: "--wl-tooltip-radius", tooltipGap: "--wl-tooltip-gap", diameter: "--wheel-diameter",
  thumb: "--wl-thumb-size", thumbRadius: "--wl-thumb-radius", thumbY: "--wl-thumb-y",
  hubIcon: "--wl-hub-icon-size", hubTextY: "--wl-hub-text-y", hubTextMax: "--wl-hub-text-max",
  hubFont: "--wl-hub-font-size", hubLine: "--wl-hub-line", hairline: "--wl-hairline-width",
  barWidth: "--wbar-width", barHeight: "--wbar-height", barPad: "--wbar-pad", barFont: "--wbar-font-size",
  tabPad: "--wbar-tab-pad", tabGap: "--wbar-gap", badgeGap: "--wbar-badge-gap", barIcon: "--wbar-icon-size",
  badgeFont: "--wbar-badge-font-size", badgeHeight: "--wbar-badge-height", badgePad: "--wbar-badge-pad",
  badgeRadius: "--wbar-badge-radius",
} as const;
type Tokens = Record<keyof typeof TOKENS, number>;
let tokens: Tokens | undefined;

function read(): Tokens {
  if (!tokens) {
    const style = getComputedStyle(document.documentElement);
    tokens = Object.fromEntries(Object.entries(TOKENS).map(([key, name]) =>
      [key, parseFloat(style.getPropertyValue(name))])) as Tokens;
  }
  return tokens;
}

export type WheelLayout = {
  /** Window content box. */
  width: number; height: number;
  /** Window-space centre of the wheel. */
  cx: number; cy: number;
  /** Diameter of the (square) wheel SVG and its top-left. */
  diameter: number; wheelLeft: number; wheelTop: number;
  /** Bar track box (outer, border included). */
  barLeft: number; barTop: number; barWidth: number; barHeight: number;
  chipTop: number; chipHeight: number; chipMax: number; chipPad: number; chipFont: number;
  hairline: number;
  /** Scaled CSS variables, `--wls-*`, consumed by wheel.css. */
  vars: CSSProperties;
};

/** `tabCount` sizes the bar: one equal slot per tab, so fewer categories give a narrower bar. */
export function wheelLayout(unit: number, tabCount: number): WheelLayout {
  const t = read();
  const r = (value: number) => Math.round(value * unit);
  const even = (value: number) => 2 * Math.round(value * unit / 2);
  const width = even(t.width), height = r(t.height);
  const cx = width / 2, cy = r(t.centerY);
  const diameter = even(t.diameter);
  const pad = Math.max(2, r(t.barPad));
  const hairline = t.hairline;
  const slot = Math.round((t.barWidth * unit - 2 * pad - 2 * hairline) / 3);
  const barWidth = Math.max(1, tabCount) * slot + 2 * pad + 2 * hairline;
  const barHeight = even(t.barHeight);
  const barTop = cy - diameter / 2 - r(t.barGap) - barHeight;
  const thumb = even(t.thumb), hubIcon = even(t.hubIcon), hubTextW = even(t.hubTextMax);
  const hubCy = cy + r(t.thumbY);
  const font = (design: number, min: number) => Math.max(min, r(design));
  const px = (value: number) => `${value}px`;
  const vars = {
    "--wls-width": px(width), "--wls-height": px(height),
    "--wls-wheel-left": px(cx - diameter / 2), "--wls-wheel-top": px(cy - diameter / 2),
    "--wls-wheel-size": px(diameter),
    "--wls-bar-left": px(Math.round(cx - barWidth / 2)), "--wls-bar-top": px(barTop),
    "--wls-bar-width": px(barWidth), "--wls-bar-height": px(barHeight),
    "--wls-bar-pad": px(pad),
    "--wls-bar-font": px(font(t.barFont, t.fontMin)),
    "--wls-tab-pad": px(r(t.tabPad)), "--wls-tab-gap": px(r(t.tabGap)), "--wls-badge-gap": px(r(t.badgeGap)),
    "--wls-bar-icon": px(even(t.barIcon)),
    "--wls-badge-font": px(font(t.badgeFont, t.badgeFontMin)), "--wls-badge-height": px(r(t.badgeHeight)),
    "--wls-badge-pad": px(r(t.badgePad)), "--wls-badge-radius": px(r(t.badgeRadius)),
    "--wls-chip-top": px(cy + diameter / 2 + r(t.chipGap)), "--wls-chip-height": px(even(t.chipHeight)),
    "--wls-chip-pad": px(r(t.chipPad)), "--wls-chip-font": px(font(t.chipFont, t.fontMin)),
    "--wls-tooltip-pad": `${r(t.tooltipPadY)}px ${r(t.tooltipPadX)}px`, "--wls-tooltip-radius": px(r(t.tooltipRadius)),
    "--wls-tooltip-gap": px(r(t.tooltipGap)),
    "--wls-tooltip-font": px(font(t.chipFont, t.fontMin)),
    "--wls-thumb-size": px(thumb), "--wls-thumb-left": px(cx - thumb / 2), "--wls-thumb-top": px(hubCy - thumb / 2),
    "--wls-thumb-radius": px(r(t.thumbRadius)),
    "--wls-hub-icon": px(hubIcon), "--wls-hub-icon-left": px(cx - hubIcon / 2), "--wls-hub-icon-top": px(hubCy - hubIcon / 2),
    "--wls-hub-text-left": px(cx - hubTextW / 2), "--wls-hub-text-top": px(cy + r(t.hubTextY)),
    "--wls-hub-text-width": px(hubTextW), "--wls-hub-font": px(font(t.hubFont, t.fontMin)),
    "--wls-hub-line": px(r(t.hubLine)),
  } as CSSProperties;
  return {
    width, height, cx, cy, diameter, wheelLeft: cx - diameter / 2, wheelTop: cy - diameter / 2,
    barLeft: Math.round(cx - barWidth / 2), barTop, barWidth, barHeight,
    chipTop: cy + diameter / 2 + r(t.chipGap), chipHeight: even(t.chipHeight),
    chipMax: r(t.chipMax), chipPad: r(t.chipPad), chipFont: font(t.chipFont, t.fontMin),
    hairline, vars,
  };
}
